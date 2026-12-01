mod audio;
mod config;
mod dav;
mod pipeline;
mod state;

use std::{path::PathBuf, process::ExitCode, thread};

use anyhow::{Context, Result, ensure};
use clap::{Parser, Subcommand};
use config::Config;
use state::State;

#[derive(Parser)]
#[command(
    version,
    about = "Archive Notability WebDAV backups as PDFs and local transcripts"
)]
struct Cli {
    /// Path to the TOML configuration.
    #[arg(long, global = true, default_value = "config.local.toml")]
    config: PathBuf,
    #[command(subcommand)]
    command: Action,
}

#[derive(Subcommand)]
enum Action {
    /// Store the configured WebDAV account's password in macOS Keychain.
    SetPassword,
    /// Generate a LaunchAgent plist for this binary and config.
    LaunchAgent { output: PathBuf },
    /// Check the local model, binaries, Keychain and WebDAV source.
    Doctor,
    /// Watch WebDAV or process one settled scan.
    Run {
        #[arg(long)]
        once: bool,
    },
    /// List local processing counts and failures.
    Status,
    /// Clear retry delays for failed notes or rebuild a specific note.
    Retry {
        /// Original path relative to the WebDAV root, including the backup folder.
        path: Option<String>,
    },
    /// Render a native note locally and report embedded recording count.
    Render { input: PathBuf, output: PathBuf },
}

fn run(cli: Cli) -> Result<()> {
    if let Action::Render { input, output } = &cli.command {
        let count = pipeline::render(input, output)?;
        println!("Rendered PDF. Embedded recordings: {count}.");
        return Ok(());
    }
    let config = Config::read(&cli.config)?;
    if matches!(cli.command, Action::SetPassword) {
        return config.save_password();
    }
    if matches!(cli.command, Action::Doctor) {
        audio::doctor(&config)?;
        state::private_directory(&config.state_dir)?;
        config
            .dav()?
            .stat(&config.originals()?, true)
            .context("Read WebDAV backup collection")?;
        println!("Local tools, model, private state directory, and WebDAV source are available.");
        return Ok(());
    }
    if let Action::LaunchAgent { output } = &cli.command {
        return write_launch_agent(&cli.config, &config, output);
    }
    let identity = format!(
        "{}\n{}",
        config.webdav_url.as_str().trim_end_matches('/'),
        config.originals_dir
    );
    let state = State::open(&config.state_dir, &identity)?;

    match cli.command {
        Action::Status => state.print_status(),
        Action::Retry { path } => {
            let count = state.retry(path.as_deref())?;
            println!("Queued {count} note(s) for another attempt.");
            Ok(())
        }
        Action::Run { once } => {
            let _lock = State::lock(&config.state_dir)?;
            let mut worker = pipeline::Worker::open(&config, state)?;
            if once {
                let first = worker.scan()?;
                thread::sleep(config.settle());
                let second = worker.scan()?;
                ensure!(
                    first + second == 0,
                    "{} note job(s) failed. See status for details.",
                    first + second
                );
                return Ok(());
            }
            loop {
                if let Err(error) = worker.scan() {
                    eprintln!("WebDAV scan failed: {error:#}");
                }
                thread::sleep(config.poll());
            }
        }
        Action::SetPassword
        | Action::Doctor
        | Action::Render { .. }
        | Action::LaunchAgent { .. } => unreachable!(),
    }
}

fn write_launch_agent(
    config_path: &std::path::Path,
    config: &Config,
    output: &std::path::Path,
) -> Result<()> {
    use plist::{Dictionary, Value};
    use std::io::Write;

    state::private_directory(&config.state_dir)?;
    let executable = std::env::current_exe()?;
    let config_path = config_path.canonicalize()?;
    let standard_error = config.state_dir.join("service-error.log");
    let standard_output = config.state_dir.join("service.log");
    let path = |path: &std::path::Path| -> Result<Value> {
        Ok(Value::String(
            path.to_str()
                .context("LaunchAgent paths must be UTF-8")?
                .to_owned(),
        ))
    };
    let mut definition = Dictionary::new();
    definition.insert(
        "Label".into(),
        Value::String("com.notability-webdav.worker".into()),
    );
    definition.insert(
        "ProgramArguments".into(),
        Value::Array(vec![
            path(&executable)?,
            Value::String("--config".into()),
            path(&config_path)?,
            Value::String("run".into()),
        ]),
    );
    definition.insert("RunAtLoad".into(), Value::Boolean(true));
    definition.insert("KeepAlive".into(), Value::Boolean(true));
    definition.insert("ThrottleInterval".into(), Value::Integer(30.into()));
    definition.insert("StandardErrorPath".into(), path(&standard_error)?);
    definition.insert("StandardOutPath".into(), path(&standard_output)?);
    definition.insert("ProcessType".into(), Value::String("Background".into()));
    let mut bytes = Vec::new();
    Value::Dictionary(definition).to_writer_xml(&mut bytes)?;
    std::fs::File::create_new(output)?.write_all(&bytes)?;
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
