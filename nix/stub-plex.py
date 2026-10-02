"""A Plex server just real enough for shelfmpv to play something.

A cast session only touches four things: the reachability probe, the metadata for the
item it was told to play, the file itself, and the timeline reports that come back. This
answers those and writes every timeline report to a file so a test can assert on them.

Usage: stub-plex.py <media-file> <timeline-record> [port]
"""

import json
import os
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import final, override
from urllib.parse import parse_qs, urlparse

MEDIA = sys.argv[1]
RECORD = sys.argv[2]
PORT = int(sys.argv[3]) if len(sys.argv) > 3 else 32400

DURATION_MS = 30_000
PART_KEY = "/media/test.mp4"

IDENTITY: dict[str, object] = {
    "MediaContainer": {
        "machineIdentifier": "stub-server",
        "version": "1.43.0",
        "size": 0,
    }
}

METADATA: dict[str, object] = {
    "MediaContainer": {
        "size": 1,
        "Metadata": [
            {
                "ratingKey": "1",
                "key": "/library/metadata/1",
                "type": "movie",
                "title": "A Test Pattern",
                "year": 2026,
                "duration": DURATION_MS,
                "Media": [
                    {
                        "id": 1,
                        "duration": DURATION_MS,
                        "Part": [
                            {
                                "id": 1,
                                "key": PART_KEY,
                                "duration": DURATION_MS,
                                "Stream": [],
                            }
                        ],
                    }
                ],
            }
        ],
    }
}


@final
class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    @override
    def log_message(self, format: str, *args: object) -> None:
        sys.stderr.write("stub: " + (format % args) + "\n")
        sys.stderr.flush()

    def json(self, payload: dict[str, object]) -> None:
        body = json.dumps(payload).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def empty(self, status: int = 200) -> None:
        self.send_response(status)
        self.send_header("Content-Length", "0")
        self.end_headers()

    def media(self) -> None:
        """mpv seeks, so ranges have to work rather than just the whole file."""
        size = os.path.getsize(MEDIA)
        start, end = 0, size - 1
        requested = self.headers.get("Range")
        if requested and requested.startswith("bytes="):
            first, _, last = requested[6:].partition("-")
            start = int(first) if first else 0
            end = int(last) if last else size - 1
        end = min(end, size - 1)
        length = max(0, end - start + 1)

        self.send_response(206 if requested else 200)
        self.send_header("Content-Type", "video/mp4")
        self.send_header("Accept-Ranges", "bytes")
        self.send_header("Content-Length", str(length))
        if requested:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.end_headers()
        with open(MEDIA, "rb") as f:
            f.seek(start)
            self.wfile.write(f.read(length))

    def do_GET(self) -> None:
        parsed = urlparse(self.path)
        path = parsed.path

        if path == "/identity":
            return self.json(IDENTITY)
        if path.startswith("/library/metadata/"):
            return self.json(METADATA)
        if path == PART_KEY:
            return self.media()
        if path == "/:/timeline":
            fields = {k: v[0] for k, v in parse_qs(parsed.query).items()}
            with open(RECORD, "a") as f:
                f.write(json.dumps(fields) + "\n")
                f.flush()
            return self.empty()
        return self.empty(404)

    def do_POST(self) -> None:
        return self.do_GET()


ThreadingHTTPServer(("0.0.0.0", PORT), Handler).serve_forever()
