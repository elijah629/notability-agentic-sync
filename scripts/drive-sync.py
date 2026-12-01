#!/usr/bin/env python3
"""Copy Notability's published library to a private, mounted Google Drive folder."""
import argparse
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile

LABEL = "local.homelab.notability-drive-sync"
SUPPORT = Path.home() / "Library/Application Support/Notability Agentic Sync"


def inside(a, b):
    return a == b or b in a.parents


def locations(args):
    root = Path(args.source).expanduser().resolve(strict=True)
    drive = Path(args.drive).expanduser().resolve(strict=True)
    folder = Path(args.folder)
    if folder.is_absolute() or not folder.parts or ".." in folder.parts:
        raise ValueError("--folder must be a nonempty relative path in My Drive")
    if not drive.is_dir() or not root.is_dir():
        raise ValueError("Source and mounted Drive must be existing directories")
    processed = root / "Processed"
    raw = root / "Raw"
    for path in [processed, raw] if args.include_raw else [processed]:
        if not path.is_dir() or path.is_symlink():
            raise ValueError(f"Missing or invalid source directory: {path}")
    dest = drive / folder
    if not inside(dest.resolve(), drive):
        raise ValueError("Destination escapes Drive")
    if inside(dest.resolve(), root) or inside(root, dest.resolve()):
        raise ValueError("Source and destination must be disjoint")
    current = drive
    for part in folder.parts:
        current = current / part
        if current.is_symlink():
            raise ValueError(f"Refusing destination symlink: {current}")
    return root, drive, dest


def copy(root, dest, kind, extensions, dry_run):
    target = dest / kind
    if target.is_symlink() or not inside(target.resolve(), dest):
        raise ValueError(f"Unsafe destination: {target}")
    # Only regular published files, never credentials, state, or temporary files.
    # Do not delete remote files or follow source symlinks.
    cmd = ["/usr/bin/rsync", "-rt", "--omit-dir-times",
           "--exclude=.*", "--include=*/"]
    for ext in extensions:
        cmd.append("--include=" + ext)
    cmd += ["--exclude=*"]
    source = str(root / kind) + "/"
    if dry_run:
        cmd += ["--dry-run", "--itemize-changes"]
        if not target.is_dir():
            with tempfile.TemporaryDirectory() as empty:
                subprocess.run(cmd + [source, empty + "/"], check=True)
            return
    else:
        target.mkdir(parents=True, exist_ok=True)
    subprocess.run(cmd + [source, str(target) + "/"], check=True)


def run(args):
    root, drive, dest = locations(args)
    # Copy native backups only when the operator explicitly opts in.
    if args.include_raw:
        copy(root, dest, "Raw", ["*.[nN][oO][tT][eE]", "*.[nN][tT][bB]"], args.dry_run)
    copy(root, dest, "Processed", ["*.pdf", "*.md"], args.dry_run)


def atomic_write(path, data, mode):
    path.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        temporary = Path(tmp.name)
        try:
            tmp.write(data)
            tmp.flush()
            os.fchmod(tmp.fileno(), mode)
            os.fsync(tmp.fileno())
            os.replace(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)


def install(args):
    root, drive, dest = locations(args)
    SUPPORT.mkdir(parents=True, exist_ok=True)
    executable = Path.home() / ".local/bin/notability-drive-sync.py"
    atomic_write(executable, Path(__file__).read_bytes(), 0o700)
    plist = Path.home() / "Library/LaunchAgents" / (LABEL + ".plist")
    argv = [sys.executable, str(executable), "run", "--source", str(root),
            "--drive", str(drive), "--folder", args.folder]
    if args.include_raw:
        argv.append("--include-raw")
    definition = {
        "Label": LABEL,
        "ProgramArguments": argv,
        "RunAtLoad": True,
        "StartInterval": args.interval,
        "ProcessType": "Background",
        "StandardOutPath": str(SUPPORT / "drive-sync.log"),
        "StandardErrorPath": str(SUPPORT / "drive-sync-error.log"),
    }
    atomic_write(plist, plistlib.dumps(definition), 0o600)
    print(f"Installed {plist}")
    print(f"Destination: {dest}")
    print('Load with: launchctl bootstrap "gui/$(id -u)" "' + str(plist) + '"')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    for action in ("run", "install"):
        sub = commands.add_parser(action)
        sub.add_argument("--source", required=True, help="Local Notability root containing Processed")
        sub.add_argument("--drive", required=True, help="Existing mounted My Drive directory")
        sub.add_argument("--folder", default="School/Notability", help="Relative destination within My Drive")
        sub.add_argument("--include-raw", action="store_true", help="Also copy native .note and .ntb backups")
        if action == "run":
            sub.add_argument("--dry-run", action="store_true")
        else:
            sub.add_argument("--interval", type=int, default=300)
    args = parser.parse_args()
    if args.action == "install" and args.interval < 60:
        parser.error("--interval must be at least 60 seconds")
    try:
        (install if args.action == "install" else run)(args)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Drive sync failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
