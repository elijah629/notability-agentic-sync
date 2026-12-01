#!/bin/sh
# Install a reviewed binary under a stable executable path for launchd.
set -eu
if [ "$#" -ne 1 ]; then
    printf 'Usage: %s /path/to/notability-agentic-sync\n' "$0" >&2
    exit 2
fi
binary=$1
version=$("$binary" --version | awk '{print $2}')
case "$version" in
    ""|*[!A-Za-z0-9._-]*) printf 'Invalid binary version\n' >&2; exit 2 ;;
esac
digest=$(shasum -a 256 "$binary" | cut -c 1-16)
bin_dir="$HOME/.local/bin"
release_dir="$HOME/.local/opt/notability-agentic-sync/releases/$version-$digest"
install -d "$bin_dir" "$release_dir"
installed="$release_dir/notability-agentic-sync"
if [ -e "$installed" ]; then
    cmp -s "$binary" "$installed"
else
    install -m 755 "$binary" "$installed"
fi
stable="$bin_dir/notability-agentic-sync"
if [ -e "$stable" ] && [ ! -L "$stable" ]; then
    printf 'Refusing to replace a non-symlink at %s\n' "$stable" >&2
    exit 1
fi
temporary=$(mktemp -d "$bin_dir/.notability-install.XXXXXXXX")
trap 'rm -f "$temporary/current"; rmdir "$temporary"' EXIT
ln -s "$installed" "$temporary/current"
mv -fh "$temporary/current" "$stable"
printf '%s\n' "$stable"
