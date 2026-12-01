use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use url::Url;

use crate::dav::{Dav, Remote};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub webdav_url: Url,
    pub webdav_user: Option<String>,
    #[serde(default)]
    pub allow_insecure_http: bool,
    pub webdav_ca_pem: Option<PathBuf>,
    #[serde(default = "originals")]
    pub originals_dir: String,
    pub state_dir: PathBuf,
    pub whisper_model: PathBuf,
    #[serde(default = "ffmpeg")]
    pub ffmpeg: PathBuf,
    #[serde(default = "whisper")]
    pub whisper_cli: PathBuf,
    #[serde(default = "auto")]
    pub language: String,
    pub vad_model: Option<PathBuf>,
    #[serde(default = "interval")]
    pub poll_seconds: u64,
    #[serde(default = "settle")]
    pub settle_seconds: u64,
    #[serde(default = "max_note")]
    pub max_note_mib: u64,
}

fn originals() -> String {
    "Originals".to_owned()
}
fn ffmpeg() -> PathBuf {
    "/opt/homebrew/bin/ffmpeg".into()
}
fn whisper() -> PathBuf {
    "/opt/homebrew/bin/whisper-cli".into()
}
fn auto() -> String {
    "auto".into()
}
fn interval() -> u64 {
    60
}
fn settle() -> u64 {
    3
}
fn max_note() -> u64 {
    2048
}

impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        let input = fs::read_to_string(path).with_context(|| format!("Read {}", path.display()))?;
        let mut result: Self = toml::from_str(&input)
            .map_err(|error| anyhow::anyhow!("Invalid config: {}", error.message()))?;
        let base = std::path::absolute(path)?
            .parent()
            .context("Config must have a parent directory")?
            .to_path_buf();
        for item in [
            &mut result.state_dir,
            &mut result.whisper_model,
            &mut result.ffmpeg,
            &mut result.whisper_cli,
        ]
        .into_iter()
        .chain(result.vad_model.iter_mut())
        .chain(result.webdav_ca_pem.iter_mut())
        {
            if item.is_relative() {
                *item = base.join(&item);
            }
        }
        ensure!(
            (5..=86_400).contains(&result.poll_seconds),
            "poll_seconds must be 5 through 86400"
        );
        ensure!(
            (1..=result.poll_seconds).contains(&result.settle_seconds),
            "settle_seconds must be positive and no larger than poll_seconds"
        );
        ensure!(
            (1..=8192).contains(&result.max_note_mib),
            "max_note_mib must be 1 through 8192"
        );
        ensure!(
            result.language == "auto"
                || (2..=3).contains(&result.language.len())
                    && result
                        .language
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase()),
            "language must be auto or a Whisper language code"
        );
        result.originals()?;
        Ok(result)
    }

    pub fn originals(&self) -> Result<Remote> {
        let parts: Vec<_> = self.originals_dir.split('/').collect();
        ensure!(
            parts.len() <= 40
                && parts.iter().all(|part| !matches!(*part, "" | "." | "..")
                    && !part.contains(['\\', '\0'])
                    && !part.chars().any(char::is_control)),
            "Invalid originals_dir"
        );
        ensure!(
            !parts[0].eq_ignore_ascii_case("Library"),
            "originals_dir must be separate from Library"
        );
        Ok(Remote(parts.into_iter().map(str::to_owned).collect()))
    }

    fn keychain_service(&self) -> String {
        format!(
            "notability-webdav:{}",
            self.webdav_url.as_str().trim_end_matches('/')
        )
    }

    pub fn save_password(&self) -> Result<()> {
        let user = self
            .webdav_user
            .as_deref()
            .context("Set webdav_user in the config first")?;
        let status = Command::new("/usr/bin/security")
            .args([
                "add-generic-password",
                "-U",
                "-s",
                &self.keychain_service(),
                "-a",
                user,
                "-w",
            ])
            .status()
            .context("Open macOS Keychain")?;
        ensure!(
            status.success(),
            "Could not store WebDAV password in Keychain"
        );
        Ok(())
    }

    fn credentials(&self) -> Result<Option<(String, String)>> {
        let Some(user) = self.webdav_user.as_deref() else {
            return Ok(None);
        };
        let result = Command::new("/usr/bin/security")
            .args([
                "find-generic-password",
                "-s",
                &self.keychain_service(),
                "-a",
                user,
                "-w",
            ])
            .output()
            .context("Read macOS Keychain")?;
        ensure!(
            result.status.success(),
            "WebDAV credential is unavailable. Run set-password under the login account."
        );
        let password = String::from_utf8(result.stdout)?;
        let password = password.strip_suffix('\n').unwrap_or(&password).to_owned();
        Ok(Some((user.to_owned(), password)))
    }

    pub fn dav(&self) -> Result<Dav> {
        let ca = self.webdav_ca_pem.as_ref().map(fs::read).transpose()?;
        // Validate the destination before reading its credential.
        if self.webdav_url.password().is_some() || !self.webdav_url.username().is_empty() {
            bail!("Place WebDAV credentials in Keychain");
        }
        Dav::new(
            self.webdav_url.clone(),
            self.credentials()?,
            self.allow_insecure_http,
            ca.as_deref(),
        )
    }

    pub fn poll(&self) -> Duration {
        Duration::from_secs(self.poll_seconds)
    }
    pub fn settle(&self) -> Duration {
        Duration::from_secs(self.settle_seconds)
    }
    pub fn download_limit(&self) -> u64 {
        self.max_note_mib * 1024 * 1024
    }
}
