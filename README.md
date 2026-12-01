# Notability Agentic Sync

One macOS background service accepts native Notability backups from an iPad, renders annotated PDFs, and transcribes embedded recordings locally with Parakeet TDT v3 (CoreML). It writes the finished archive to a local folder. The processor reads the local backup folder directly and wakes after uploads or filesystem changes.

```text
Notability/
├── Raw/
│   └── Subject/Example.note
└── Processed/
    ├── index.md
    └── Subject/Example.note/
        ├── note.md
        └── note-<revision>.pdf
```

## Install on Apple Silicon

Use a versioned GitHub release or build from the Git repository with stable Rust and the Xcode Command Line Tools. The service runs from its installed binary. A source checkout is optional.

```sh
brew install ffmpeg
cargo build --release --locked
swift build --package-path parakeet -c release --product notability-parakeet
install -d "$HOME/.local/bin"
install -m 755 "$(swift build --package-path parakeet -c release --show-bin-path)/notability-parakeet" "$HOME/.local/bin/notability-parakeet"
"$HOME/.local/bin/notability-parakeet" --prepare
scripts/install-local.sh ./target/release/notability-agentic-sync
app="$HOME/.local/bin/notability-agentic-sync"
```

Parakeet model files are downloaded and cached locally by the pinned FluidAudio SDK. No Whisper fallback is used.

## Upgrade from GitHub Releases

Every successful main-branch build publishes a commit-specific Apple Silicon
archive and SHA-256 checksum to [Releases](https://github.com/elijah629/notability-agentic-sync/releases).
On macOS 15 or later, with GitHub CLI installed and authenticated, run:

```sh
sh scripts/update-from-release.sh
```

The updater downloads the latest release, checks its checksum, installs the
binary using the versioned installer, refreshes the optional installed Drive
helper and restarts the note service if loaded. It preserves existing
configuration, credentials, notes and processing state. Initial setup and
runtime tools (FFmpeg and the cached Parakeet model) are still required on the Mac.

To use the updater without a source checkout, download the script once from
the repository and save it locally. Inspect it before running it.

## Configure and run

```sh
"$app" setup /path/to/NAS/Notability
"$app" doctor
"$app" credentials --copy
```

Setup creates `Raw/` and `Processed/`, generates a password for `notability`, and stores it in the login Keychain. Change paths, the listen port, the language, and timing settings in `~/Library/Application Support/Notability Agentic Sync/config.toml`. Use `--config` to choose a different configuration. The password stays out of the TOML file.

- Configure Notability's third-party backup to use its native export format and the HTTPS base URL of the server. The base URL maps to `Raw/`.
- Start at the local `Processed/index.md` for links to PDFs, native files, and timestamped Markdown. A separate tool can copy processed files to cloud storage for remote access.
- The service binds to loopback. Point an HTTPS reverse proxy at that address for iPad backups. Tailscale Serve works for devices on your tailnet and Funnel works for public HTTPS access with the backup login. Keep the strong, generated Keychain password.

```sh
mkdir -p "$HOME/Library/LaunchAgents"
agent="$HOME/Library/LaunchAgents/local.homelab.notability-agentic-sync.plist"
"$app" launch-agent "$agent" --executable "$app"
plutil -lint "$agent"
launchctl bootstrap "gui/$(id -u)" "$agent"
"$app" status
```

Run `"$app" run --once` to process a settled scan without starting the server. Use `retry "Subject/Example.note"` to queue a named note again or `retry` to clear failed jobs. The worker checks for changes after uploads and filesystem notifications. Its five-minute reconciliation interval covers missed events and reconnects. At idle, the worker waits and holds no ASR model in memory. It runs one note job at a time, reuses transcripts for identical audio, and publishes finished files atomically. Older PDF revisions are kept. The private state directory stores logs and the SQLite transcript cache.

To upgrade, verify the new release checksum, run the installer with the extracted executable, then run `launchctl kickstart -k "gui/$(id -u)/local.homelab.notability-agentic-sync"`. Installed versions live under `~/.local/opt/notability-agentic-sync/releases/`.

## Private Google Drive copy (optional)

The public WebDAV server serves only the authenticated Raw backup share.
The separate Drive helper copies finished PDFs and Markdown to Google Drive
for remote reading. It never copies the processing database, credentials,
temporary files or models. It does not delete existing Drive files.

Install Google Drive for desktop, sign in and choose Stream files. Find the
existing My Drive directory under `~/Library/CloudStorage`. Set the source to
the existing `root_dir` from your local configuration (do not run setup again).

```sh
source_dir="/path/to/existing/Notability"
drive="$HOME/Library/CloudStorage/GoogleDrive-your-account/My Drive"
python3 scripts/drive-sync.py run --source "$source_dir" --drive "$drive" --dry-run
python3 scripts/drive-sync.py run --source "$source_dir" --drive "$drive"
python3 scripts/drive-sync.py install --source "$source_dir" --drive "$drive"
agent="$HOME/Library/LaunchAgents/local.homelab.notability-drive-sync.plist"
plutil -lint "$agent"
launchctl bootstrap "gui/$(id -u)" "$agent"
```

The default destination is `School/Notability/Processed` in My Drive. Use
`--folder` to select a different relative destination and `--interval` to
change the default five-minute interval. Keep the destination private.
Pass `--include-raw` to both run and install if native .note/.ntb backups
should also be copied under the sibling Raw folder. Without that flag,
the Drive copy omits native links.
The helper follows the published index and keeps one current `note.pdf` and
`note.md` per note folder. The helper stages the complete file before publication. If
Drive for desktop disallows a rename over an existing file, it updates that
file through its existing path. Export checksums are stored locally to avoid rewriting unchanged
files. Google Drive handles the upload after the helper finishes.

To update a previously installed agent, boot it out with
`launchctl bootout "gui/$(id -u)/local.homelab.notability-drive-sync"`,
rerun install and bootstrap again. The helper ships in the Actions release and `notability-update` refreshes an
installed copy. The timed LaunchAgent runs it independently of the main app.
Use `launchctl kickstart "gui/$(id -u)/local.homelab.notability-drive-sync"`
to run the installed job now. Logs and the export ledger live in
`~/Library/Application Support/Notability Drive Sync`.

## Renderer and tests

The Rust renderer handles native `.note` and `.ntb` bundles. It composites handwritten ink, text, media, and shapes above mapped imported PDF pages. Fonts, templates, and some pen effects can differ from Notability. Unsupported visible content and ambiguous page mappings appear in `status`, with the previous published entry preserved.

```sh
cargo test --workspace --locked
cargo build --locked
python3 tests/folder_integration.py
```

Format research and dependencies are documented by [Notability](https://support.gingerlabs.com/en-us/articles/16300164-backing-up-notes-outside-of-notability-cloud), [Inkterop](https://cable729.github.io/inkterop/docs/formats/notability/), the [native converter research](https://github.com/nokcha0/Notability-notes-converter), and [FluidAudio](https://github.com/FluidInference/FluidAudio).

## Transcription vocabulary

The local Parakeet adapter groups token timings into short, sentence-like segments. It uses a separate local CTC keyword spotter for conservative acoustic vocabulary rescoring on selected academic subjects and titles; this is not a fallback transcription engine. Add optional terms, one per line (or `Canonical term: alias one, alias two`), to `vocabulary.txt` inside the configured state directory. Changes affect new transcriptions and explicit note retries. To refresh an existing note after editing the vocabulary, use `notability-agentic-sync retry --help` for the path syntax. The original audio remains unchanged.
