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
tag=$(gh release view --repo "$repo" --json tagName --jq .tagName)
gh release download "$tag" --repo "$repo" --dir "$tmp" \
    --pattern notability-agentic-sync-macos-arm64.tar.gz --pattern SHA256SUMS
cd "$tmp"
shasum -a 256 -c SHA256SUMS
mkdir package
tar -xzf notability-agentic-sync-macos-arm64.tar.gz -C package
sh package/install-local.sh package/notability-agentic-sync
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
