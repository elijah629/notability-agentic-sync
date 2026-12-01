#!/bin/sh
# Download a tested GitHub release and install it without building from source.
set -eu
repo=elijah629/notability-agentic-sync
if [ "$(uname -s)" != Darwin ] || [ "$(uname -m)" != arm64 ]; then
    echo "This release requires Apple Silicon macOS." >&2
    exit 1
fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
tag=${NOTABILITY_RELEASE_TAG:-$(gh release view --repo "$repo" --json tagName --jq .tagName)}
gh release download "$tag" --repo "$repo" --dir "$tmp" \
    --pattern notability-agentic-sync-macos-arm64.tar.gz --pattern SHA256SUMS
cd "$tmp"
shasum -a 256 -c SHA256SUMS
mkdir package
tar -xzf notability-agentic-sync-macos-arm64.tar.gz -C package
# Verify the new engine can initialize before replacing the active executable.
test -x package/notability-parakeet
package/notability-parakeet --prepare
# Exercise actual inference before installing the new release.
if [ "${NOTABILITY_WAIT_AND_SYNC:-0}" = 1 ]; then
    /usr/bin/say -o "$tmp/check.aiff" "This is a transcription test."
    /opt/homebrew/bin/ffmpeg -hide_banner -loglevel error -nostdin -i "$tmp/check.aiff" -ar 16000 -ac 1 -c:a pcm_s16le "$tmp/check.wav"
    package/notability-parakeet "$tmp/check.wav" "$tmp/check.json"
    /usr/bin/python3 -c 'import json,sys; assert any(s["text"].strip() for s in json.load(open(sys.argv[1]))["transcription"]), "Parakeet smoke test returned no speech"' "$tmp/check.json"
fi
install -d "$HOME/.local/bin"
stage=$(mktemp "$HOME/.local/bin/.notability-parakeet.XXXXXXXX")
install -m 755 package/notability-parakeet "$stage"
mv -f "$stage" "$HOME/.local/bin/notability-parakeet"
sh package/install-local.sh package/notability-agentic-sync
install -m 755 package/update-from-release.sh "$HOME/.local/bin/notability-update"
# Update the optional independent Drive helper without changing its arguments.
helper="$HOME/.local/bin/notability-drive-sync.py"
if [ -f "$helper" ]; then
    stage=$(mktemp "$HOME/.local/bin/.notability-drive-sync.XXXXXXXX")
    install -m 700 package/drive-sync.py "$stage"
    mv -f "$stage" "$helper"
fi
domain="gui/$(id -u)"
service="$domain/local.homelab.notability-agentic-sync"
if launchctl print "$service" >/dev/null 2>&1; then
    launchctl kickstart -k "$service"
else
    echo "Note service is not loaded; start it from the graphical login session." >&2
fi
"$HOME/.local/bin/notability-agentic-sync" --version

if [ "${NOTABILITY_WAIT_AND_SYNC:-0}" = 1 ]; then
    app="$HOME/.local/bin/notability-agentic-sync"
    # Allow the GUI LaunchAgent to reprocess existing notes while keeping WebDAV available.
    attempts=0
    while :; do
        status=$("$app" status)
        printf '%s\n' "$status"
        if ! printf '%s\n' "$status" | head -n 1 | grep -q '0 with errors'; then
            echo "Processing reported an error; inspect status before uploading." >&2
            exit 1
        fi
        if printf '%s\n' "$status" | head -n 1 | grep -q ', 0 pending
        attempts=$((attempts + 1))
        if [ "$attempts" -ge 1440 ]; then
            echo "Processing is still pending; the service remains active." >&2
            exit 1
        fi
        sleep 15
    done
    agent="$HOME/Library/LaunchAgents/local.homelab.notability-drive-sync.plist"
    if [ -f "$agent" ]; then
        # Invoke with saved arguments under the interactive terminal's permissions.
        # Do not read or modify the user's cloud credentials.
        /usr/bin/python3 - "$agent" <<'PY'
import plistlib, subprocess, sys
with open(sys.argv[1], "rb") as f:
    args = plistlib.load(f)["ProgramArguments"]
subprocess.run(args, check=True)
PY
        launchctl kickstart -k "$domain/local.homelab.notability-drive-sync" || true
    else
        echo "Drive synchronization agent is not installed." >&2
        exit 1
    fi
fi
; then
            break
        fi
        attempts=$((attempts + 1))
        if [ "$attempts" -ge 1440 ]; then
            echo "Processing is still pending; the service remains active." >&2
            exit 1
        fi
        sleep 15
    done
    agent="$HOME/Library/LaunchAgents/local.homelab.notability-drive-sync.plist"
    if [ -f "$agent" ]; then
        # Invoke with saved arguments under the interactive terminal's permissions.
        # Do not read or modify the user's cloud credentials.
        /usr/bin/python3 - "$agent" <<'PY'
import plistlib, subprocess, sys
with open(sys.argv[1], "rb") as f:
    args = plistlib.load(f)["ProgramArguments"]
subprocess.run(args, check=True)
PY
        launchctl kickstart -k "$domain/local.homelab.notability-drive-sync" || true
    else
        echo "Drive synchronization agent is not installed." >&2
        exit 1
    fi
fi
