use std::{
    fs::{self, File},
    io::{Read, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use reqwest::blocking::Body;

use crate::{
    audio::{self, ModelIdentity, hash_bytes, hash_file},
    config::Config,
    dav::{Dav, Remote, Resource},
    state::{State, now},
};

const PIPELINE_REVISION: &str = "1";

pub struct Worker<'a> {
    config: &'a Config,
    dav: Dav,
    state: State,
    originals: Remote,
    model: Option<ModelIdentity>,
}

impl<'a> Worker<'a> {
    pub fn open(config: &'a Config, state: State) -> Result<Self> {
        Ok(Self {
            config,
            dav: config.dav()?,
            state,
            originals: config.originals()?,
            model: None,
        })
    }

    pub fn scan(&mut self) -> Result<usize> {
        let files = discover(&self.dav, &self.originals)?;
        let observations: Vec<_> = files
            .iter()
            .map(|entry| {
                (
                    entry.path.display(),
                    stamp(entry).unwrap_or_else(|| format!("unvalidated:{:?}", entry.revision)),
                )
            })
            .collect();
        let scan_at = now();
        self.state.observe(&observations, scan_at)?;
        let mut errors = 0;
        for entry in &files {
            let path = entry.path.display();
            let note = self.state.note(&path)?;
            let stamp = stamp(entry);
            if scan_at.saturating_sub(note.observed_since) < self.config.settle_seconds as i64
                || scan_at < note.retry_at
                || (note.published.is_some() && stamp.is_some() && stamp == note.observed)
            {
                continue;
            }
            if let Err(error) = self.process(entry, note.source.as_deref(), stamp.as_deref()) {
                let report = format!("{error:#}");
                // Keep the full failure in local status. The daemon log contains no note titles or speech.
                self.state
                    .failure(&path, note.failures.saturating_add(1), &report)?;
                eprintln!("A note job failed. See status for details.");
                errors += 1;
            }
        }
        self.publish_index()?;
        Ok(errors)
    }

    fn process(
        &mut self,
        entry: &Resource,
        previous: Option<&str>,
        stamp: Option<&str>,
    ) -> Result<()> {
        let scratch = tempfile::Builder::new()
            .prefix("note-")
            .tempdir_in(&self.config.state_dir)?;
        let input = scratch.path().join("bundle");
        let mut file = File::create_new(&input)?;
        let resource = &entry.path;
        self.dav.download(
            resource,
            &entry.revision,
            self.config.download_limit(),
            &mut file,
        )?;
        file.flush()?;
        drop(file);
        let source_hash = hash_file(&input)?;
        let source_version = format!("{PIPELINE_REVISION}:{source_hash}");
        if Some(source_version.as_str()) == previous {
            return self.state.unchanged(&resource.display(), stamp);
        }

        let pdf = scratch.path().join("note.pdf");
        let recordings = notability_render::convert(&input, scratch.path(), &pdf)
            .context("Reconstruct native note")?;
        let (directory, title) = library_note(resource, self.originals.0.len());
        let pdf_name = format!("note-{}.pdf", hash_file(&pdf)?);
        let note_md = directory.child("note.md");
        let mut markdown = format!(
            "# {}\n\n[Rendered PDF]({}) · [Native {} backup]({}{})\n\n",
            markdown_text(&title),
            pdf_name,
            resource
                .name()
                .rsplit_once('.')
                .map(|(_, ext)| ext.to_ascii_lowercase())
                .unwrap_or_default(),
            "../".repeat(directory.0.len()),
            resource.link()
        );
        if recordings.is_empty() {
            markdown.push_str("This note contains no embedded recordings.\n");
        }
        for (index, recording) in recordings.iter().enumerate() {
            use std::fmt::Write as _;
            writeln!(
                markdown,
                "## Recording {} · {}\n",
                index + 1,
                markdown_text(&recording.name)
            )?;
            markdown.push_str(
                &audio::transcribe(
                    self.config,
                    &self.state,
                    &mut self.model,
                    recording,
                    scratch.path(),
                )
                .with_context(|| format!("Transcribe recording {}", index + 1))?
                .markdown(),
            );
            markdown.push('\n');
        }
        ensure!(
            self.dav.stat(resource, false)?.revision == entry.revision,
            "Backup changed during processing"
        );
        if stamp.is_none() {
            let mut verification = tempfile::tempfile_in(scratch.path())?;
            self.dav.download(
                resource,
                &entry.revision,
                self.config.download_limit(),
                &mut verification,
            )?;
            use std::io::{Seek, SeekFrom};
            verification.seek(SeekFrom::Start(0))?;
            ensure!(
                digest_reader(verification)? == source_hash,
                "Backup changed during processing"
            );
        }

        self.dav.ensure_folder(&directory)?;
        let file = File::open(&pdf)?;
        self.dav.publish(
            &directory.child(&pdf_name),
            Body::sized(file, fs::metadata(pdf)?.len()),
            "application/pdf",
        )?;
        self.dav
            .publish(&note_md, markdown, "text/markdown; charset=utf-8")?;
        self.state.complete(
            &resource.display(),
            &source_version,
            &pdf_name,
            stamp,
            &note_md.link(),
            &title,
        )?;
        println!("Published one note with {} recording(s).", recordings.len());
        Ok(())
    }

    fn publish_index(&self) -> Result<()> {
        let mut markdown = String::from(
            "# Notability library\n\nEach note entry links to its rendered PDF, native backup, and any timestamped recordings.\n\n",
        );
        for row in self.state.index_rows()? {
            use std::fmt::Write as _;
            let folder = row
                .source
                .rsplit_once('/')
                .map(|(folder, _)| folder)
                .unwrap_or("");
            let original = self.originals.display();
            let folder = folder
                .strip_prefix(&original)
                .unwrap_or(folder)
                .trim_start_matches('/');
            let entry = row
                .entry
                .strip_prefix("Library/")
                .context("Invalid index entry")?;
            let location = if folder.is_empty() {
                String::new()
            } else {
                format!(" · {}", markdown_text(folder))
            };
            writeln!(
                markdown,
                "- [{}]({entry}){location}",
                markdown_text(&row.title)
            )?;
        }
        let digest = hash_bytes(markdown.as_bytes());
        if self.state.index_digest()?.as_deref() != Some(digest.as_str()) {
            let library = Remote::root("Library");
            self.dav.ensure_folder(&library)?;
            self.dav.publish(
                &library.child("index.md"),
                markdown,
                "text/markdown; charset=utf-8",
            )?;
            self.state.set_index_digest(&digest)?;
        }
        Ok(())
    }
}

fn digest_reader(mut reader: impl Read) -> Result<String> {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    std::io::copy(&mut reader, &mut digest)?;
    Ok(format!("{:x}", digest.finalize()))
}

fn stamp(entry: &Resource) -> Option<String> {
    entry
        .revision
        .validator()
        .map(|stamp| format!("{PIPELINE_REVISION}:{stamp}"))
}

fn discover(dav: &Dav, base: &Remote) -> Result<Vec<Resource>> {
    let mut folders = vec![base.clone()];
    let mut notes = Vec::new();
    let mut resources = 0;
    while let Some(folder) = folders.pop() {
        ensure!(
            folder.0.len() - base.0.len() <= 40,
            "WebDAV backup is nested more than 40 levels"
        );
        for entry in dav.list(&folder)? {
            resources += 1;
            ensure!(
                resources <= 100_000,
                "WebDAV backup exceeds 100,000 resources"
            );
            if entry.path.name().starts_with('.') {
                continue;
            }
            if entry.folder {
                folders.push(entry.path);
            } else if entry.path.name().rsplit_once('.').is_some_and(|(_, ext)| {
                ext.eq_ignore_ascii_case("note") || ext.eq_ignore_ascii_case("ntb")
            }) {
                notes.push(entry);
            }
        }
    }
    notes.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(notes)
}

fn display_segment(prefix: &str, label: &str, identity: &str) -> String {
    let digest = hash_bytes(identity.as_bytes());
    let label = label
        .char_indices()
        .take_while(|(index, character)| index + character.len_utf8() <= 160)
        .last()
        .map(|(index, character)| &label[..index + character.len_utf8()])
        .unwrap_or("");
    format!("{prefix}-{label}-{}", &digest[..16])
}

fn library_note(resource: &Remote, base_depth: usize) -> (Remote, String) {
    let mut directory = Remote::root("Library");
    let parents = &resource.0[base_depth..resource.0.len() - 1];
    for part in parents {
        directory = directory.child(&display_segment("folder", part, part));
    }
    let name = resource.name();
    let title = name
        .rsplit_once('.')
        .map_or(name, |(title, _)| title)
        .to_owned();
    (
        directory.child(&display_segment("note", &title, name)),
        title,
    )
}

pub fn markdown_text(input: &str) -> String {
    let mut text = String::new();
    for character in input.chars() {
        match character {
            '\n' | '\r' | '\t' => text.push(' '),
            ch if ch.is_control() => {}
            ch if "\\`*_{}[]<>()!|#&~".contains(ch) => {
                text.push('\\');
                text.push(ch);
            }
            ch => text.push(ch),
        }
    }
    text
}

pub fn render(input: &Path, output: &Path) -> Result<usize> {
    ensure!(!output.exists(), "Render output already exists");
    let directory = output
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let work = tempfile::tempdir_in(directory)?;
    let pdf = work.path().join("render.pdf");
    let count = notability_render::convert(input, work.path(), &pdf)?.len();
    // A hard link installs the finished file only if the destination is still free.
    fs::hard_link(&pdf, output).context("Install finished PDF")?;
    Ok(count)
}
