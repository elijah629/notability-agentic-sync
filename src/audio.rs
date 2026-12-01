use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    process::{Command, Stdio},
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use notability_render::Recording;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{config::Config, state::State};

const ENGINE_REVISION: &str = "whisper-json-pcm16-beam5-v1";

#[derive(Debug, Deserialize, Serialize)]
pub struct Transcript {
    #[serde(default)]
    result: Option<Language>,
    transcription: Vec<Segment>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Language {
    #[serde(default)]
    language: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
struct Segment {
    offsets: Offsets,
    text: String,
}

#[derive(Debug, Deserialize, Serialize)]
struct Offsets {
    from: u64,
    to: u64,
}

pub struct ModelIdentity {
    stamp: (u64, SystemTime, u64, SystemTime, Option<(u64, SystemTime)>),
    fingerprint: String,
}

fn stamp(path: &Path) -> Result<(u64, SystemTime)> {
    let metadata = fs::metadata(path).with_context(|| format!("Open {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.len() > 0,
        "Missing or empty {}",
        path.display()
    );
    Ok((metadata.len(), metadata.modified()?))
}

pub fn hash_file(path: &Path) -> Result<String> {
    let mut digest = Sha256::new();
    io::copy(&mut File::open(path)?, &mut DigestWriter(&mut digest))?;
    Ok(format!("{:x}", digest.finalize()))
}

pub fn hash_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct DigestWriter<'a>(&'a mut Sha256);

impl Write for DigestWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn fingerprint(config: &Config, current: &mut Option<ModelIdentity>) -> Result<String> {
    let (model_size, model_modified) = stamp(&config.whisper_model)?;
    let (exe_size, exe_modified) = stamp(&config.whisper_cli)?;
    let vad_stamp = config.vad_model.as_deref().map(stamp).transpose()?;
    let metadata = (
        model_size,
        model_modified,
        exe_size,
        exe_modified,
        vad_stamp,
    );
    if let Some(current) = current.as_ref()
        && current.stamp == metadata
    {
        return Ok(current.fingerprint.clone());
    }
    let model = hash_file(&config.whisper_model)?;
    let binary = hash_file(&config.whisper_cli)?;
    let vad = config
        .vad_model
        .as_deref()
        .map(hash_file)
        .transpose()?
        .unwrap_or_default();
    let fingerprint = hash_bytes(
        format!(
            "{ENGINE_REVISION}:{model}:{binary}:{vad}:{}",
            config.language
        )
        .as_bytes(),
    );
    *current = Some(ModelIdentity {
        stamp: metadata,
        fingerprint: fingerprint.clone(),
    });
    Ok(fingerprint)
}

fn run_local(command: &mut Command, name: &str, scratch: &Path) -> Result<()> {
    let mut log = tempfile::tempfile_in(scratch)?;
    let status = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log.try_clone()?)
        .status()
        .with_context(|| format!("Start {name}"))?;
    if !status.success() {
        use std::io::{Seek, SeekFrom};
        let offset = log.metadata()?.len().saturating_sub(3072);
        log.seek(SeekFrom::Start(offset))?;
        let mut bytes = Vec::new();
        log.take(3072).read_to_end(&mut bytes)?;
        anyhow::bail!(
            "{name} exited with {status}: {}",
            String::from_utf8_lossy(&bytes).trim()
        );
    }
    Ok(())
}

pub fn doctor(config: &Config) -> Result<()> {
    for (path, name, argument) in [
        (&config.ffmpeg, "FFmpeg", "-version"),
        (&config.whisper_cli, "whisper-cli", "--help"),
    ] {
        let output = Command::new(path)
            .arg(argument)
            .output()
            .with_context(|| format!("Start {name}"))?;
        let valid = if name == "FFmpeg" {
            output.status.success()
        } else {
            [output.stdout, output.stderr]
                .iter()
                .any(|output| String::from_utf8_lossy(output).contains("output-json"))
        };
        ensure!(valid, "{name} failed its command-line check");
    }
    stamp(&config.whisper_model)?;
    if let Some(vad) = &config.vad_model {
        stamp(vad)?;
    }
    Ok(())
}

fn decode(json: &str) -> Result<Transcript> {
    let transcript: Transcript = serde_json::from_str(json).context("Read whisper.cpp JSON")?;
    ensure!(
        transcript
            .transcription
            .iter()
            .all(|segment| segment.offsets.from <= segment.offsets.to),
        "whisper.cpp returned invalid timestamp ranges"
    );
    Ok(transcript)
}

pub fn transcribe(
    config: &Config,
    state: &State,
    model: &mut Option<ModelIdentity>,
    recording: &Recording,
    scratch: &Path,
) -> Result<Transcript> {
    let audio = hash_file(&recording.path)?;
    let fingerprint = fingerprint(config, model)?;
    let key = format!("{fingerprint}:{audio}");
    if let Some(cached) = state.lookup_transcript(&key)? {
        return decode(&cached);
    }
    let files = tempfile::tempdir_in(scratch)?;
    let wav = files.path().join("recording.wav");
    run_local(
        Command::new(&config.ffmpeg)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-protocol_whitelist",
                "file,pipe",
                "-i",
            ])
            .arg(&recording.path)
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-ar",
                "16000",
                "-ac",
                "1",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(&wav),
        "FFmpeg",
        files.path(),
    )?;
    let stem = files.path().join("transcript");
    let mut whisper = Command::new(&config.whisper_cli);
    whisper
        .arg("-m")
        .arg(&config.whisper_model)
        .arg("-f")
        .arg(&wav)
        .args(["-l", &config.language, "-bs", "5", "-oj", "-np", "-of"])
        .arg(&stem);
    if let Some(vad) = &config.vad_model {
        whisper.args(["--vad", "--vad-model"]).arg(vad);
    }
    run_local(&mut whisper, "whisper.cpp", files.path())?;
    let json = fs::read_to_string(stem.with_extension("json"))
        .context("whisper.cpp did not produce a transcript")?;
    let transcript = decode(&json)?;
    state.save_transcript(&key, &serde_json::to_string(&transcript)?)?;
    Ok(transcript)
}

fn time(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        milliseconds % 1000
    )
}

impl Transcript {
    pub fn markdown(&self) -> String {
        let mut body = String::new();
        if let Some(language) = self
            .result
            .as_ref()
            .and_then(|result| result.language.as_deref())
        {
            body.push_str(&format!(
                "Language: {}\n\n",
                crate::pipeline::markdown_text(language)
            ));
        }
        let mut any = false;
        for segment in &self.transcription {
            let text = segment
                .text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            if text.is_empty() {
                continue;
            }
            any = true;
            body.push_str(&format!(
                "- `{} – {}` {}\n",
                time(segment.offsets.from),
                time(segment.offsets.to),
                crate::pipeline::markdown_text(&text)
            ));
        }
        if !any {
            body.push_str("No speech was detected.\n");
        }
        body
    }
}
