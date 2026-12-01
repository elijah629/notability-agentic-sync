import hashlib
import importlib.util
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

SCRIPTS = Path(__file__).resolve().parents[1] / "scripts"
spec = importlib.util.spec_from_file_location("drive_sync", SCRIPTS / "drive-sync.py")
drive_sync = importlib.util.module_from_spec(spec)
spec.loader.exec_module(drive_sync)


class Mirror(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.box = Path(temp.name).resolve()
        drive_sync.SUPPORT = self.box / "state"
        self.root = self.box / "nas"
        self.dest = self.box / "drive"
        self.note = self.root / "Processed/Course space/Example.note"
        self.note.mkdir(parents=True)
        (self.root / "Processed/index.md").write_text(
            "# Notability library\n\n"
            "Each note links to its rendered PDF, native backup, and any timestamped recordings.\n\n"
            "- [Example](Course%20space/Example.note/note.md) · Course space\n"
        )
        self.set_revision(b"%PDF first\n")

    def set_revision(self, contents):
        digest = hashlib.sha256(contents).hexdigest()
        pdf = f"note-{digest}.pdf"
        (self.note / pdf).write_bytes(contents)
        (self.note / "note.md").write_text(
            f"# Example\n\n[Rendered PDF]({pdf}) · [Native backup](../../../Raw/Example.note)\n\n"
            "Timestamped speech goes here.\n"
        )

    def test_stable_current_files_without_raw(self):
        drive_sync.copy_processed(self.root, self.dest, False, False)
        note = self.dest / self.note.relative_to(self.root)
        pdf = note / "note.pdf"
        transcript = note / "note.md"
        self.assertEqual(pdf.read_bytes(), b"%PDF first\n")
        self.assertIn("[Rendered PDF](note.pdf)", transcript.read_text())
        self.assertNotIn("Native backup", transcript.read_text())
        self.assertNotIn("native backup", (self.dest / "Processed/index.md").read_text())
        original_mtime = pdf.stat().st_mtime_ns
        drive_sync.copy_processed(self.root, self.dest, False, False)
        self.assertEqual(pdf.stat().st_mtime_ns, original_mtime)
        self.set_revision(b"%PDF replacement\n")
        drive_sync.copy_processed(self.root, self.dest, False, False)
        self.assertEqual(pdf.read_bytes(), b"%PDF replacement\n")
        self.assertEqual(list(note.glob("*.pdf")), [pdf])

    def test_preserves_native_link_when_raw_is_enabled(self):
        drive_sync.copy_processed(self.root, self.dest, True, False)
        transcript = self.dest / self.note.relative_to(self.root) / "note.md"
        self.assertIn("[Native backup]", transcript.read_text())

    def test_uses_hidden_staging_for_file_provider_replacement(self):
        output = self.box / "note.md"
        output.write_bytes(b"old")
        real_replace = drive_sync.os.replace
        with patch.object(drive_sync.os, "replace", wraps=real_replace) as replace:
            drive_sync.atomic_write(output, b"new", 0o600)
        staged, destination = replace.call_args.args
        self.assertTrue(staged.name.startswith(".notability-sync-"))
        self.assertEqual(destination, output)
        self.assertEqual(output.read_bytes(), b"new")

    def test_updates_existing_drive_file_if_provider_denies_rename(self):
        output = self.box / "note.md"
        output.write_bytes(b"previous longer content")
        inode = output.stat().st_ino
        with patch.object(drive_sync.os, "replace", side_effect=PermissionError):
            drive_sync.atomic_write(output, b"new", 0o600, drive_export=True)
        self.assertEqual(output.stat().st_ino, inode)
        self.assertEqual(output.read_bytes(), b"new")

    def test_rejects_index_escape_before_writing_drive(self):
        with (self.root / "Processed/index.md").open("a") as index:
            index.write("- [Other](../Private/note.md)\n")
        with self.assertRaises(ValueError):
            drive_sync.copy_processed(self.root, self.dest, False, False)
        self.assertFalse(self.dest.exists())


if __name__ == "__main__":
    unittest.main()
