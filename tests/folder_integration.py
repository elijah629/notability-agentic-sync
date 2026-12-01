"""Run with python3 tests/folder_integration.py after cargo build."""
import io
import json
import os
import plistlib
import re
import shutil
import struct
import subprocess
import tempfile
import unittest
import wave
import zipfile
from pathlib import Path
from urllib.parse import unquote

REPO = Path(__file__).resolve().parent.parent
BIN = Path(os.environ.get("NOTABILITY_AGENTIC_SYNC_BINARY", REPO / "target/debug/notability-agentic-sync"))


def archive(path, revision=1, audio=1, include_audio=True):
    spatial = {
        "curvesnumpoints": struct.pack("<I", 2),
        "curvespoints": struct.pack("<ffff", 30.0, 40.0, 50.0 + revision, 60.0),
        "curvescolors": bytes([208, 23, 35, 255]),
        "curveswidth": struct.pack("<f", 3.0),
        "curvesstyles": bytes([3]),
    }
    note = {
        "sessionFormatVersion": 9,
        "richText": {
            "Handwriting Overlay": {"SpatialHash": spatial},
            "pageLayoutArray": [{
                "kPageLayoutDocumentPageNumberKey": 1,
                "kPageLayoutPDFPageNumberKey": 1,
                "kPageLayoutPDFFileNameKey": "original.pdf",
            }],
        },
    }
    contents = b"BT /F1 18 Tf 30 650 Td (Synthetic imported page) Tj ET"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length " + str(len(contents)).encode() + b" >>\nstream\n" + contents + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    pdf = bytearray(b"%PDF-1.4\n")
    offsets = []
    for i, obj in enumerate(objects, 1):
        offsets.append(len(pdf))
        pdf += f"{i} 0 obj\n".encode() + obj + b"\nendobj\n"
    xref = len(pdf)
    pdf += b"xref\n0 6\n0000000000 65535 f \n"
    for offset in offsets:
        pdf += f"{offset:010} 00000 n \n".encode()
    pdf += f"trailer\n<< /Root 1 0 R /Size 6 >>\nstartxref\n{xref}\n%%EOF\n".encode()
    path.parent.mkdir(parents=True, exist_ok=True)
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as bundle:
        bundle.writestr("Example/Session.plist", plistlib.dumps(note, fmt=plistlib.FMT_BINARY))
        bundle.writestr("Example/PDFs/original.pdf", pdf)
        if include_audio:
            sound = io.BytesIO()
            with wave.open(sound, "wb") as recording:
                recording.setparams((1, 2, 16000, 0, "NONE", "not compressed"))
                recording.writeframes(struct.pack("<h", audio) * 8000)
            bundle.writestr("Example/Recordings/Local recording.wav", sound.getvalue())


class TestArchive(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.raw = self.root / "Raw"
        self.raw.mkdir()
        self.processed = self.root / "Processed"
        self.calls = self.root / "calls"
        self.config = self.root / "config.toml"
        ffmpeg = self.root / "ffmpeg"
        ffmpeg.write_text('#!/bin/sh\nif [ "$1" = "-version" ]; then exit 0; fi\nfor target do :; done\ntouch "$target"\n')
        ffmpeg.chmod(0o700)
        whisper = self.root / "whisper"
        model = self.root / "model"
        model.write_bytes(b"test stub")
        result = json.dumps({
            "result": {"language": "en"},
            "transcription": [{"offsets": {"from": 1000, "to": 1500}, "text": "Decoded [test] speech."}],
        })
        whisper.write_text(f'''#!/bin/sh
if [ "$1" = "--help" ]; then echo output-json; exit 0; fi
for target do :; done
echo hit >> "{self.calls}"
cat > "$target.json" <<'JSON'
{result}
JSON
''')
        whisper.chmod(0o700)
        self.config.write_text('''root_dir = "."
state_dir = "state"
whisper_model = "model"
ffmpeg = "ffmpeg"
whisper_cli = "whisper"
reconcile_seconds = 120
settle_seconds = 1
''')

    def arguments(self, *args):
        return [BIN, "--config", self.config, *args]

    def cli(self, *args, ok=True):
        completed = subprocess.run(self.arguments(*args), text=True, capture_output=True, timeout=30)
        if ok:
            self.assertEqual(completed.returncode, 0, completed.stderr + "\n" + completed.stdout)
        else:
            self.assertNotEqual(completed.returncode, 0)
        return completed.stdout

    def test_backfill_revisions_and_failures(self):
        original = self.raw / "Course space" / "Day (1) #a.note"
        archive(original)
        archive(self.raw / "Second.note", include_audio=False)
        (self.raw / "Linked.note").symlink_to(original)
        self.cli("run", "--once")
        entry = self.processed / original.relative_to(self.raw) / "note.md"
        markdown = entry.read_text()
        self.assertIn("00:00:01.000", markdown)
        self.assertIn(r"Decoded \[test\] speech.", markdown)
        original_href = re.search(r"Native backup\]\(([^)]+)\)", markdown)[1]
        self.assertEqual((entry.parent / unquote(original_href)).resolve(), original)
        pdf_name = re.search(r"Rendered PDF\]\(([^)]+)\)", markdown)[1]
        pdf = entry.parent / pdf_name
        self.assertTrue(pdf.read_bytes().startswith(b"%PDF"))
        if shutil.which("pdftotext"):
            self.assertIn("Synthetic imported page", subprocess.check_output(["pdftotext", pdf, "-"], text=True))
        self.assertIn("2 in source, 2 published, 0 with errors, 0 pending", self.cli("status"))
        self.assertIn("contains no embedded recordings.", (self.processed / "Second.note/note.md").read_text())
        index = self.processed / "index.md"
        self.assertIn("Course%20space/Day%20%281%29%20%23a.note/note.md", index.read_text())

        reference_mtime = entry.stat().st_mtime_ns
        self.cli("run", "--once")
        self.assertEqual(entry.stat().st_mtime_ns, reference_mtime)

        archive(original, revision=2)
        self.cli("run", "--once")
        self.assertEqual(self.calls.read_text().count("hit"), 1)
        second = entry.read_bytes()
        self.assertNotEqual(second, markdown.encode())

        original.write_bytes(b"Incomplete ZIP upload")
        self.cli("run", "--once", ok=False)
        self.assertEqual(entry.read_bytes(), second)
        self.assertTrue(pdf.is_file())
        self.assertIn("1 with errors", self.cli("status"))

        archive(original, revision=3, audio=2)
        self.cli("run", "--once")
        self.assertNotEqual(entry.read_bytes(), second)
        self.assertEqual(self.calls.read_text().count("hit"), 2)
        self.assertIn("0 with errors, 0 pending", self.cli("status"))


if __name__ == "__main__":
    unittest.main()
