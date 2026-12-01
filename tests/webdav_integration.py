"""Run with python3 tests/webdav_integration.py after cargo build."""
import hashlib
import io
import json
import os
import plistlib
import re
import shutil
import struct
import subprocess
import tempfile
import threading
import unittest
import wave
import zipfile
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import quote, unquote, urljoin, urlsplit
from xml.sax.saxutils import escape

REPO = Path(__file__).resolve().parent.parent
BIN = Path(os.environ.get("NOTABILITY_WEBDAV_BINARY", REPO / "target/debug/notability-webdav"))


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


def tag(path):
    return '"' + hashlib.sha256(path.read_bytes()).hexdigest() + '"'


class DavHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def local(self, path):
        name = unquote(urlsplit(path).path).removeprefix("/dav/").strip("/")
        assert ".." not in name.split("/")
        return self.server.files / name

    def respond(self, status, body=b"", headers=None):
        self.send_response(status)
        for key, value in (headers or {}).items():
            self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_PROPFIND(self):
        path = self.local(self.path)
        if not path.exists():
            self.respond(404)
            return
        files = [path]
        if path.is_dir() and self.headers["Depth"] == "1":
            files.extend(path.iterdir())
        resources = []
        for item in files:
            name = "/dav/" + quote(item.relative_to(self.server.files).as_posix())
            if item.is_dir():
                name += "/"
            kind = "<d:collection/>" if item.is_dir() else ""
            validator = "" if item.is_dir() else (
                f"<d:getetag>{tag(item)}</d:getetag>"
                f"<d:getcontentlength>{item.stat().st_size}</d:getcontentlength>"
            )
            resources.append(f"<d:response><d:href>{escape(name)}</d:href><d:propstat>"
                             f"<d:prop><d:resourcetype>{kind}</d:resourcetype>{validator}</d:prop>"
                             "<d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")
        body = ('<d:multistatus xmlns:d="DAV:">' + "".join(resources) + "</d:multistatus>").encode()
        self.respond(207, body, {"Content-Type": "application/xml"})

    def do_GET(self):
        path = self.local(self.path)
        if not path.is_file():
            self.respond(404)
            return
        etag = tag(path)
        if self.headers.get("If-Match") not in (None, etag):
            self.respond(412)
            return
        self.respond(200, path.read_bytes(), {"ETag": etag})

    def do_MKCOL(self):
        path = self.local(self.path)
        if path.exists():
            self.respond(405)
        else:
            path.mkdir()
            self.respond(201)

    def do_PUT(self):
        path = self.local(self.path)
        if path.exists() and self.headers.get("If-None-Match") == "*":
            self.respond(412)
            return
        path.write_bytes(self.rfile.read(int(self.headers["Content-Length"])))
        self.respond(201)

    def do_MOVE(self):
        source = self.local(self.path)
        destination = self.local(self.headers["Destination"])
        if destination.name == "note.md" and self.server.fail_publish:
            self.respond(503)
            return
        already = destination.exists()
        source.replace(destination)
        self.respond(204 if already else 201)

    def do_DELETE(self):
        self.local(self.path).unlink(missing_ok=True)
        self.respond(204)


class TestWebDav(unittest.TestCase):
    def test_archive_updates_and_recovery(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)
            server = ThreadingHTTPServer(("127.0.0.1", 0), DavHandler)
            server.files = directory / "dav"
            server.fail_publish = False
            worker = threading.Thread(target=server.serve_forever, daemon=True)
            worker.start()
            self.addCleanup(server.server_close)
            self.addCleanup(worker.join, 5)
            self.addCleanup(server.shutdown)
            original = server.files / "Backups" / "Course space" / "Day (1) #a.note"
            no_audio = server.files / "Backups" / "Second.note"
            archive(original)
            archive(no_audio, include_audio=False)

            ffmpeg = directory / "ffmpeg"
            ffmpeg.write_text('#!/bin/sh\nif [ "$1" = "-version" ]; then exit 0; fi\nfor target do :; done\ntouch "$target"\n')
            ffmpeg.chmod(0o700)
            whisper = directory / "whisper"
            calls = directory / "calls"
            model = directory / "model"
            model.write_bytes(b"test stub")
            result = json.dumps({
                "result": {"language": "en"},
                "transcription": [{"offsets": {"from": 1000, "to": 1500}, "text": "Decoded [test] speech."}],
            })
            whisper.write_text(
                f'''#!/bin/sh
if [ "$1" = "--help" ]; then echo output-json; exit 0; fi
for target do :; done
echo hit >> "{calls}"
cat > "$target.json" <<'JSON'
{result}
JSON
'''
            )
            whisper.chmod(0o700)
            config = directory / "config.toml"
            root = f"http://127.0.0.1:{server.server_port}/dav/"
            config.write_text(
                f'webdav_url = "{root}"\nallow_insecure_http = true\noriginals_dir = "Backups"\n'
                f'state_dir = "{directory / "state"}"\nwhisper_model = "{model}"\n'
                f'ffmpeg = "{ffmpeg}"\nwhisper_cli = "{whisper}"\npoll_seconds = 5\nsettle_seconds = 1\n'
            )

            def cli(*args, ok=True):
                completed = subprocess.run([BIN, "--config", config, *args], text=True, capture_output=True, timeout=40)
                if ok:
                    self.assertEqual(completed.returncode, 0, completed.stderr + "\n" + completed.stdout)
                else:
                    self.assertNotEqual(completed.returncode, 0)
                return completed.stdout

            cli("doctor")
            cli("run", "--once")
            index = server.files / "Library" / "index.md"
            index_contents = index.read_text()
            entry = next(line for line in index_contents.splitlines() if "Day" in line)
            href = re.search(r"\]\(([^)]+)\)", entry)[1]
            entry_url = urljoin(root + "Library/index.md", href)
            note_path = server.files / unquote(urlsplit(entry_url).path.removeprefix("/dav/"))
            markdown = note_path.read_text()
            self.assertIn("00:00:01.000", markdown)
            self.assertIn(r"Decoded \[test\] speech.", markdown)
            original_href = re.search(r"Native note backup\]\(([^)]+)\)", markdown)[1]
            self.assertEqual(urljoin(entry_url, original_href), root + quote(original.relative_to(server.files).as_posix()))
            pdf_href = re.search(r"Rendered PDF\]\(([^)]+)\)", markdown)[1]
            rendered_pdf = note_path.parent / pdf_href
            self.assertTrue(rendered_pdf.read_bytes().startswith(b"%PDF"))
            if shutil.which("pdftotext"):
                pdf_text = subprocess.check_output(["pdftotext", rendered_pdf, "-"], text=True)
                self.assertIn("Synthetic imported page", pdf_text)
            self.assertIn("2 on WebDAV, 2 published, 0 with errors, 0 pending", cli("status"))
            self.assertTrue(any("contains no embedded recordings." in path.read_text()
                                for path in index.parent.rglob("note.md")))

            archive(original, revision=2)
            cli("run", "--once")
            self.assertEqual(calls.read_text().count("hit"), 1)
            second = note_path.read_bytes()
            self.assertNotEqual(second, markdown.encode())
            self.assertTrue(rendered_pdf.exists())

            server.fail_publish = True
            archive(original, revision=3, audio=2)
            cli("run", "--once", ok=False)
            self.assertEqual(note_path.read_bytes(), second)
            self.assertEqual(calls.read_text().count("hit"), 2)
            self.assertIn("1 with errors", cli("status"))
            self.assertFalse(list(note_path.parent.glob(".staging-*")))

            server.fail_publish = False
            cli("retry", original.relative_to(server.files).as_posix())
            cli("run", "--once")
            self.assertNotEqual(note_path.read_bytes(), second)
            self.assertEqual(calls.read_text().count("hit"), 2)
            self.assertIn("0 with errors, 0 pending", cli("status"))

            old = note_path.read_bytes()
            original.write_bytes(b"Incomplete ZIP upload")
            cli("run", "--once", ok=False)
            self.assertEqual(note_path.read_bytes(), old)


if __name__ == "__main__":
    unittest.main()
