use std::{
    env, fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub root_dir: PathBuf,
    #[serde(default = "listen")]
    pub listen: SocketAddr,
    #[serde(default = "backup_user")]
    pub backup_user: String,
    #[serde(default = "library_user")]
    pub library_user: String,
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
    pub reconcile_seconds: u64,
    #[serde(default = "settle")]
    pub settle_seconds: u64,
    #[serde(default = "max_note")]
    pub max_note_mib: u64,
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
    300
}
fn settle() -> u64 {
    3
}
fn max_note() -> u64 {
    2048
}

pub fn default_path() -> PathBuf {
    env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default()
        .join("Library/Application Support/Notability Agentic Sync/config.toml")
}

impl Config {
    pub fn read(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .with_context(|| format!("Open config {}", path.display()))?;
        let input = fs::read_to_string(&path)?;
        let mut result: Self = toml::from_str(&input)
            .map_err(|error| anyhow::anyhow!("Invalid config: {}", error.message()))?;
        let base = path
            .parent()
            .context("Config must have a parent directory")?;
        for item in [
            &mut result.root_dir,
            &mut result.state_dir,
            &mut result.whisper_model,
            &mut result.ffmpeg,
            &mut result.whisper_cli,
        ]
        .into_iter()
        .chain(result.vad_model.iter_mut())
        {
            if item.is_relative() {
                *item = base.join(&item);
            }
        }
        ensure!(
            (15..=86_400).contains(&result.reconcile_seconds),
            "reconcile_seconds must be 15 through 86400"
        );
        ensure!(
            (1..=result.reconcile_seconds).contains(&result.settle_seconds),
            "settle_seconds must be positive and no larger than reconcile_seconds"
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
        result.validate_users()?;
        ensure!(
            result.listen.ip().is_loopback(),
            "Use a loopback listen address behind an HTTPS proxy"
        );
        Ok(result)
    }

    pub fn validate_users(&self) -> Result<()> {
        for username in [&self.backup_user, &self.library_user] {
            ensure!(
                (1..=64).contains(&username.len())
                    && username
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
                "Invalid WebDAV username"
            );
        }
        ensure!(
            self.backup_user != self.library_user,
            "Backup and library users must be different"
        );
        Ok(())
    }

    pub fn new(
        root_dir: PathBuf,
        state_dir: PathBuf,
        whisper_model: PathBuf,
        listen: SocketAddr,
        backup_user: String,
    ) -> Self {
        Self {
            root_dir,
            state_dir,
            whisper_model,
            listen,
            backup_user,
            library_user: library_user(),
            ffmpeg: ffmpeg(),
            whisper_cli: whisper(),
            language: auto(),
            vad_model: None,
            reconcile_seconds: interval(),
            settle_seconds: settle(),
            max_note_mib: max_note(),
        }
    }

    pub fn source_dir(&self) -> PathBuf {
        self.root_dir.join("Raw")
    }
    pub fn processed_dir(&self) -> PathBuf {
        self.root_dir.join("Processed")
    }

    pub fn reconcile(&self) -> Duration {
        Duration::from_secs(self.reconcile_seconds)
    }
    pub fn settle(&self) -> Duration {
        Duration::from_secs(self.settle_seconds)
    }
    pub fn size_limit(&self) -> u64 {
        self.max_note_mib * 1024 * 1024
    }

    pub fn identity(&self) -> String {
        format!(
            "folders-v1\n{}\n{}",
            self.source_dir().display(),
            self.processed_dir().display()
        )
    }
}

pub fn listen() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 18765))
}
pub fn backup_user() -> String {
    "notability".to_owned()
}
fn library_user() -> String {
    "notability-reader".to_owned()
}
