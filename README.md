# Notability WebDAV

A Rust background service for Apple Silicon Macs. It reads native Notability backups over WebDAV, reconstructs annotated PDFs, and uses Whisper large-v3 to produce local timestamped transcripts. It runs under `launchd` while the Mac is logged in.

## Share layout

Use a single share with two folders. On a fresh setup, point Notability's native WebDAV backup at `Originals/`. If your backups already live in `Backups/Notability/`, use the WebDAV URL for `Backups/` and set `originals_dir = "Notability"`. The app writes `Library/` alongside that backup folder. It mirrors subjects in the library and puts each note in its own directory.

Start at `Library/index.md`. Each note entry links to its current rendered PDF and native backup. Recordings have separate sections with segment timestamps. An agent needs a WebDAV client or connector with read access to the note folders. Scope its account to the backup folder and `Library/`. The service account needs read access to the backups and write access to `Library/`. The WebDAV server must support `PROPFIND`, `MKCOL`, `PUT`, `MOVE`, and `DELETE` for staged files.

## Setup

Install the Xcode Command Line Tools, current stable Rust, Homebrew, FFmpeg, and whisper.cpp. Set aside about 3.1 GB for the full model.

```sh
brew install ffmpeg whisper-cpp
cargo build --release --locked
cp config.example.toml config.local.toml

curl --fail --location \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/362722b/ggml-large-v3.bin \
  --output ggml-large-v3.bin
printf '%s  %s\n' \
  64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2 \
  ggml-large-v3.bin | shasum -a 256 -c
```

Edit `config.local.toml` with the WebDAV share URL, backup directory, and local model path. Paths are relative to the config file unless absolute. Set `webdav_user` for HTTP Basic authentication. The password prompt stores the credential in the login Keychain. HTTPS is the default. For a private server with a custom CA, set `webdav_ca_pem` to the CA certificate.

```sh
app="$PWD/target/release/notability-webdav"
"$app" set-password              # Only if webdav_user is set
"$app" doctor
"$app" render /path/to/sample.note /path/to/preview.pdf
"$app" run --once
"$app" status
```

Compare a representative preview to a PDF exported from Notability, including notes that combine imported PDFs, handwriting and recordings. `run --once` makes two source scans to allow new uploads to settle, then processes the backlog. Nightly backups and later changes are detected on the next settled scan. Unchanged recordings reuse cached transcripts. Markdown and PDFs are published after the complete job succeeds. Previously published entries stay available when a newer revision fails.

## Run at login

Choose stable paths for the binary and config before generating the service file. A running service uses the same config when it restarts.

```sh
mkdir -p "$HOME/Library/LaunchAgents"
agent="$HOME/Library/LaunchAgents/com.notability-webdav.worker.plist"
"$app" launch-agent "$agent"
plutil -lint "$agent"
launchctl bootstrap "gui/$(id -u)" "$agent"
launchctl print "gui/$(id -u)/com.notability-webdav.worker"
```

Use `status` to see failed jobs and `retry` to clear their retry delays. `retry "Originals/Subject/Example.note"` queues a specific note for rebuilding. To stop the service, run `launchctl bootout "gui/$(id -u)/com.notability-webdav.worker"`. Service logs and the SQLite transcript cache live in the configured private state directory.

## Format coverage

The renderer uses native drawing data in legacy ZIP-based `.note` files and modern ZIP-based `.ntb` files. A bundled PDF provides the background for mapped pages. The renderer draws the overlaid ink, shapes, text, images and supported equations separately, using Quartz and Core Text. Exact font metrics, paper templates and some pen effects may differ from Notability. The app reports format and page-mapping errors in `status`. Keeping native backups makes it possible to recover the complete original.

See the [Notability backup documentation](https://support.gingerlabs.com/en-us/articles/16300164-backing-up-notes-outside-of-notability-cloud), [legacy format notes](https://github.com/lh/notability-to-pdf/blob/main/docs/NOTABILITY_FORMAT.md), [native converter format notes](https://github.com/nokcha0/Notability-notes-converter), [Inkterop's NTB format notes](https://cable729.github.io/inkterop/docs/formats/notability/), and [whisper.cpp](https://github.com/ggml-org/whisper.cpp).

## Development

```sh
cargo test --workspace --locked
cargo build --locked
python3 tests/webdav_integration.py
```

The integration test builds synthetic notes and verifies backup discovery, PDF rendering, Markdown links, revision updates, recording cache reuse, and upload recovery against a loopback WebDAV server.
