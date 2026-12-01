mod archive;
mod legacy;
mod math;
mod modern;
mod scene;

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use archive::Bundle;

#[derive(Debug)]
pub struct Recording {
    pub name: String,
    pub path: PathBuf,
}

/// Read a native bundle, reconstruct visible pages and extract its recordings.
/// The caller owns the private scratch directory and the destination PDF.
pub fn convert(input: &Path, scratch: &Path, output: &Path) -> Result<Vec<Recording>> {
    let mut bundle = Bundle::open(input, scratch)?;
    let scene = match (bundle.session()?, bundle.has("noteBundle")) {
        (Some(session), false) => legacy::decode(&mut bundle, &session)?,
        (None, true) => modern::decode(&mut bundle)?,
        _ => bail!("Expected one native Notability document in the archive"),
    };
    let recordings = bundle.recordings()?;
    scene.write(output)?;
    Ok(recordings)
}
