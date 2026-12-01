#!/usr/bin/env python3
"""Copy Notability's published library to a private, mounted Google Drive folder."""
import argparse
import fnmatch
import hashlib
import json
import re
import fcntl
import stat
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
from urllib.parse import unquote

LABEL = "local.homelab.notability-drive-sync"
SUPPORT = Path.home() / "Library/Application Support/Notability Drive Sync"
INDEX_LINK = re.compile(r"\]\(([^()\n]+/note\.md)\)(?: · |$)")
PDF_LINK = re.compile(r"^\[Rendered PDF\]\((note-[0-9a-f]{64}\.pdf)\)(?: · (\[Native backup\]\(.+\)))?$")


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
    source = root / kind
    count = 0

    def walk_error(error):
        raise error

    for directory, dirs, names in os.walk(source, followlinks=False, onerror=walk_error):
        directory = Path(directory)
        dirs[:] = [name for name in dirs if not name.startswith(".")
                   and not (directory / name).is_symlink()]
        output = target / directory.relative_to(source)
        # Reject symlinks at every destination component before writing.
        current = dest
        for part in output.relative_to(dest).parts:
            current = current / part
            if current.is_symlink():
                raise ValueError(f"Unsafe destination: {current}")
        if not inside(output.resolve(), target.resolve()):
            raise ValueError(f"Destination escapes its root: {output}")
        for name in names:
            if name.startswith(".") or not any(fnmatch.fnmatchcase(name, ext) for ext in extensions):
                continue
            item = directory / name
            before = item.lstat()
            if not stat.S_ISREG(before.st_mode):
                continue
            dst = output / name
            try:
                existing = dst.lstat()
                if not stat.S_ISREG(existing.st_mode):
                    raise ValueError(f"Unsafe destination: {dst}")
                if existing.st_size == before.st_size and existing.st_mtime_ns // 1000000000 == before.st_mtime_ns // 1000000000:
                    continue
            except FileNotFoundError:
                pass
            count += 1
            if dry_run:
                print(f"Would copy {kind}/{item.relative_to(source)}")
                continue
            output.mkdir(parents=True, exist_ok=True)
            # Native file operations avoid launching a separate rsync process,
            # and unfinished copies never replace a published destination.
            with tempfile.NamedTemporaryFile(prefix=".notability-sync-", dir=output, delete=False) as tmp:
                temporary = Path(tmp.name)
                try:
                    fd = os.open(item, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                    with os.fdopen(fd, "rb") as src:
                        opened = os.fstat(src.fileno())
                        if not stat.S_ISREG(opened.st_mode) or opened.st_ino != before.st_ino or opened.st_dev != before.st_dev:
                            raise ValueError(f"Source changed: {item}")
                        shutil.copyfileobj(src, tmp, length=1024 * 1024)
                        after = os.fstat(src.fileno())
                        if (after.st_size, after.st_mtime_ns, after.st_ctime_ns) != (before.st_size, before.st_mtime_ns, before.st_ctime_ns):
                            raise ValueError(f"Source changed during copy: {item}")
                    tmp.flush()
                    os.fsync(tmp.fileno())
                    os.utime(temporary, ns=(before.st_atime_ns, before.st_mtime_ns))
                    replace_drive_export(temporary, dst)
                finally:
                    temporary.unlink(missing_ok=True)
    print(f"{kind}: {count} files {'would be copied' if dry_run else 'copied'}")


def processed_plan(source, include_raw):
    index = (source / "index.md").read_text(encoding="utf-8")
    seen = set()
    for line in index.splitlines():
        if not line.startswith("- ["):
            continue
        link = INDEX_LINK.search(line)
        if not link:
            raise ValueError("Unrecognised link in the published index")
        parts = unquote(link[1], errors="strict").split("/")
        if any(part in ("", ".", "..") for part in parts):
            raise ValueError("Unsafe link in the published index")
        relative = Path(*parts)
        entry = source / relative
        if entry.resolve(strict=True) != entry or not entry.is_file() or relative in seen:
            raise ValueError("Invalid or duplicate note entry in the published index")
        seen.add(relative)
        markdown = entry.read_text(encoding="utf-8")
        lines = markdown.splitlines(keepends=True)
        reference = PDF_LINK.fullmatch(lines[2].rstrip("\n")) if len(lines) > 2 else None
        if not reference:
            raise ValueError("A published note does not reference a current PDF")
        pdf = entry.parent / reference[1]
        if pdf.is_symlink() or not pdf.is_file():
            raise ValueError("A published PDF is unavailable")
        native_link = " · " + reference[2] if include_raw and reference[2] else ""
        lines[2] = f"[Rendered PDF](note.pdf){native_link}\n"
        yield relative, "".join(lines).encode("utf-8"), pdf
    if not include_raw:
        index = index.replace("its rendered PDF, native backup, and any timestamped recordings",
                              "its rendered PDF and any timestamped recordings")
    yield Path("index.md"), index.encode("utf-8"), None


def replace_drive_export(temporary, destination):
    try:
        os.replace(temporary, destination)
    except PermissionError:
        # File Provider can permit editing an existing document while rejecting
        # a background rename over it. The staged bytes are complete here.
        original = destination.lstat()
        if not stat.S_ISREG(original.st_mode):
            raise
        flags = os.O_WRONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        with temporary.open("rb") as staged, os.fdopen(os.open(destination, flags), "wb") as output:
            opened = os.fstat(output.fileno())
            if (opened.st_dev, opened.st_ino) != (original.st_dev, original.st_ino):
                raise ValueError("Drive destination changed before its contents could be updated")
            shutil.copyfileobj(staged, output, length=1024 * 1024)
            output.truncate()
            output.flush()
            os.fsync(output.fileno())


def write_pdf(path, source, expected):
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".notability-sync-", delete=False) as out:
        temporary = Path(out.name)
        try:
            with os.fdopen(os.open(source, os.O_RDONLY | os.O_NOFOLLOW), "rb") as pdf:
                digest = hashlib.sha256()
                for data in iter(lambda: pdf.read(1024 * 1024), b""):
                    digest.update(data)
                    out.write(data)
            if digest.hexdigest() != expected:
                raise ValueError("A published PDF changed while being copied")
            out.flush()
            os.fsync(out.fileno())
            replace_drive_export(temporary, path)
        finally:
            temporary.unlink(missing_ok=True)


def copy_processed(root, dest, include_raw, dry_run):
    target = dest / "Processed"
    key = hashlib.sha256(str(target).encode("utf-8")).hexdigest()[:16]
    ledger = SUPPORT / f"revisions-{key}.json"
    before = json.loads(ledger.read_text(encoding="utf-8")) if ledger.is_file() else {}
    current = {}
    copied = 0

    def publish(relative, revision, size, put):
        nonlocal copied
        path = target / relative
        if path.resolve() != path or (path.exists() and not path.is_file()):
            raise ValueError("Unsafe processed destination")
        name = relative.as_posix()
        if before.get(name) != revision or not path.is_file() or path.stat().st_size != size:
            if not dry_run:
                path.parent.mkdir(parents=True, exist_ok=True)
                put(path)
            copied += 1
        current[name] = revision

    plan = list(processed_plan(root / "Processed", include_raw))
    for path, markdown, pdf in plan:
        if pdf is not None:
            digest = pdf.stem[5:]
            publish(path.with_name("note.pdf"), digest, pdf.stat().st_size,
                    lambda output: write_pdf(output, pdf, digest))
        digest = hashlib.sha256(markdown).hexdigest()
        publish(path, digest, len(markdown), lambda output: atomic_write(output, markdown, 0o600, drive_export=True))
    if not dry_run and current != before:
        atomic_write(ledger, json.dumps(current, sort_keys=True).encode("utf-8"), 0o600)
    print(f"Processed: {copied} current files {'would be copied' if dry_run else 'copied'}")


def run(args):
    root, drive, dest = locations(args)
    SUPPORT.mkdir(parents=True, exist_ok=True)
    with open(SUPPORT / "drive-sync.lock", "a") as lock:
        # Serialize manual sync with the scheduled LaunchAgent.
        fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
        if args.include_raw:
            copy(root, dest, "Raw", ["*.[nN][oO][tT][eE]", "*.[nN][tT][bB]"], args.dry_run)
        copy_processed(root, dest, args.include_raw, args.dry_run)


def atomic_write(path, data, mode, drive_export=False):
    path.parent.mkdir(parents=True, exist_ok=True)
    # A visible temporary filename can be published immediately by Drive for
    # desktop, before its replacement of the destination is complete.
    with tempfile.NamedTemporaryFile(dir=path.parent, prefix=".notability-sync-", delete=False) as tmp:
        temporary = Path(tmp.name)
        try:
            tmp.write(data)
            tmp.flush()
            os.fchmod(tmp.fileno(), mode)
            os.fsync(tmp.fileno())
            if drive_export:
                replace_drive_export(temporary, path)
            else:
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
        "StandardOutPath": str(SUPPORT / "sync.log"),
        "StandardErrorPath": str(SUPPORT / "sync-error.log"),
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
