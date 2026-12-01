use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use security_framework::passwords::{
    delete_generic_password, get_generic_password, set_generic_password,
};

use crate::{audio::hash_bytes, config::Config, folders::Folders, state::private_directory};

pub struct Credentials {
    pub backup: Vec<u8>,
    pub library: Vec<u8>,
}

fn service(config: &Config) -> String {
    let digest = hash_bytes(config.root_dir.as_os_str().as_encoded_bytes());
    format!("local.homelab.notability-agentic-sync.{}", &digest[..16])
}

fn load_password(config: &Config, user: &str) -> Result<Vec<u8>> {
    get_generic_password(&service(config), user).with_context(|| {
        format!("Read Keychain credential for {user}. Run setup as the login user.")
    })
}

impl Credentials {
    pub fn load(config: &Config) -> Result<Self> {
        Ok(Self {
            backup: load_password(config, &config.backup_user)?,
            library: load_password(config, &config.library_user)?,
        })
    }
}

fn password() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow::anyhow!("Generate WebDAV password: {error}"))?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

pub fn setup(
    file: &Path,
    root: PathBuf,
    model: Option<PathBuf>,
    listen: std::net::SocketAddr,
    username: String,
) -> Result<()> {
    ensure!(
        listen.ip().is_loopback() && listen.port() > 0,
        "Use a loopback address with a fixed port"
    );
    let file = std::path::absolute(file)?;
    ensure!(
        !file.exists(),
        "Config already exists at {}",
        file.display()
    );
    let support = file.parent().context("Missing config directory")?;
    private_directory(support)?;
    std::fs::create_dir_all(&root)?;
    let root = root.canonicalize()?;
    let state = support.join("state");
    let model = match model {
        Some(model) => std::path::absolute(model)?,
        None => support.join("ggml-large-v3.bin"),
    };
    let config = Config::new(root, state, model, listen, username);
    config.validate_users()?;
    for dir in [config.source_dir(), config.processed_dir()] {
        match fs::DirBuilder::new().recursive(false).create(&dir) {
            Ok(()) => {}
            Err(error)
                if error.kind() == io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&dir)?.is_dir() => {}
            Err(error) => return Err(error.into()),
        }
    }
    Folders::open(
        &config.source_dir(),
        &config.processed_dir(),
        &config.state_dir,
    )?;
    private_directory(&config.state_dir)?;
    let mut temporary = tempfile::NamedTempFile::new_in(support)?;
    temporary.write_all(toml::to_string_pretty(&config)?.as_bytes())?;
    temporary.as_file().sync_all()?;

    let service = service(&config);
    let mut created = Vec::new();
    let result: Result<()> = (|| {
        for user in [&config.backup_user, &config.library_user] {
            let pass = password()?;
            set_generic_password(&service, user, pass.as_bytes())?;
            created.push(user);
        }
        temporary.persist_noclobber(&file)?;
        Ok(())
    })();
    if result.is_err() {
        for user in created {
            let _ = delete_generic_password(&service, user);
        }
    }
    result?;
    println!(
        "Configured {} with fresh Keychain credentials.",
        file.display()
    );
    Ok(())
}

pub fn show(config: &Config, library: bool, copy: bool) -> Result<()> {
    let user = if library {
        &config.library_user
    } else {
        &config.backup_user
    };
    let url = if library { "/library/" } else { "/" };
    let pass = load_password(config, user)?;
    println!("Local URL http://{}{url}\nUsername {user}", config.listen);
    if copy {
        let mut output = Command::new("/usr/bin/pbcopy")
            .stdin(Stdio::piped())
            .spawn()?;
        output
            .stdin
            .take()
            .context("Open clipboard")?
            .write_all(&pass)?;
        ensure!(output.wait()?.success(), "Could not copy the password");
        println!("Password copied to the clipboard.");
    } else {
        println!("Password {}", std::str::from_utf8(&pass)?);
    }
    Ok(())
}
