# Notability Agentic Sync

One macOS background service accepts native Notability backups from an iPad, renders annotated PDFs, and transcribes embedded recordings locally with Whisper large-v3. It serves the archive through a separate read-only WebDAV account. The processor reads the local backup folder directly and wakes after uploads or filesystem changes.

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
brew install ffmpeg whisper-cpp
cargo build --release --locked
scripts/install-local.sh ./target/release/notability-agentic-sync
app="$HOME/.local/bin/notability-agentic-sync"
```

Download and verify the full Whisper model. Place it outside the note directory so it stays private.

```sh
support="$HOME/Library/Application Support/Notability Agentic Sync"
mkdir -p -m 700 "$support"
curl --fail --location \
  https://huggingface.co/ggerganov/whisper.cpp/resolve/362722b/ggml-large-v3.bin \
  --output "$support/ggml-large-v3.bin"
printf '%s  %s\n' \
  64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2 \
  "$support/ggml-large-v3.bin" | shasum -a 256 -c
```

## Configure and run

```sh
"$app" setup /path/to/NAS/Notability
"$app" doctor
"$app" credentials --copy
"$app" credentials --library --copy
```

Setup creates `Raw/` and `Processed/`, generates independent passwords for `notability` and `notability-reader`, and stores them in the login Keychain. Change paths, the listen port, the language, and timing settings in `~/Library/Application Support/Notability Agentic Sync/config.toml`. Use `--config` to choose a different configuration. Passwords stay out of the TOML file. Only use the reader password for agents.

- Configure Notability's third-party backup to use its native export format and the HTTPS base URL of the server. The base URL maps to `Raw/`.
- Give agents the same server's `/library/` URL and the reader account. Start at `/library/Processed/index.md` for links to PDFs, native files, and timestamped Markdown.
- The service binds to loopback. Use an existing private HTTPS reverse proxy, such as Tailscale Serve, for the iPad or other devices. Forward the base URL and `/library/` paths to the app.

```sh
mkdir -p "$HOME/Library/LaunchAgents"
agent="$HOME/Library/LaunchAgents/local.homelab.notability-agentic-sync.plist"
"$app" launch-agent "$agent" --executable "$app"
plutil -lint "$agent"
launchctl bootstrap "gui/$(id -u)" "$agent"
"$app" status
```

Run `"$app" run --once` to process a settled scan without starting the server. Use `retry "Subject/Example.note"` to queue a named note again or `retry` to clear failed jobs. The worker checks for changes after uploads and filesystem notifications. Its five-minute reconciliation interval covers missed events and reconnects. At idle, the worker waits and holds no Whisper model in memory. It runs one note job at a time, reuses transcripts for identical audio, and publishes finished files atomically. Older PDF revisions are kept. The private state directory stores logs and the SQLite transcript cache.

To upgrade, verify the new release checksum, run the installer with the extracted executable, then run `launchctl kickstart -k "gui/$(id -u)/local.homelab.notability-agentic-sync"`. Installed versions live under `~/.local/opt/notability-agentic-sync/releases/`.

## Renderer and tests

The Rust renderer handles native `.note` and `.ntb` bundles. It composites handwritten ink, text, media, and shapes above mapped imported PDF pages. Fonts, templates, and some pen effects can differ from Notability. Unsupported visible content and ambiguous page mappings appear in `status`, with the previous published entry preserved.

```sh
cargo test --workspace --locked
cargo build --locked
python3 tests/folder_integration.py
```

Format research and dependencies are documented by [Notability](https://support.gingerlabs.com/en-us/articles/16300164-backing-up-notes-outside-of-notability-cloud), [Inkterop](https://cable729.github.io/inkterop/docs/formats/notability/), the [native converter research](https://github.com/nokcha0/Notability-notes-converter), and [whisper.cpp](https://github.com/ggml-org/whisper.cpp).
