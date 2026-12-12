"""Loopback-only, single-repository smart Git HTTPS fixture."""

import base64
import hmac
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import ipaddress
from pathlib import Path
import ssl
import subprocess
import sys
from urllib.parse import urlsplit

ROOT = Path(sys.argv[1])
TOKEN = (ROOT / "fixture-token").read_bytes()
AUTH = "Basic " + base64.b64encode(b"fixture:" + TOKEN).decode("ascii")
ADDRESS = str(ipaddress.IPv4Address(bytes((127, 0, 0, 1))))


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_GET(self):
        self.serve_git()

    def do_POST(self):
        self.serve_git()

    def serve_git(self):
        if not hmac.compare_digest(self.headers.get("Authorization", ""), AUTH):
            self.send_response(401)
            self.send_header("WWW-Authenticate", 'Basic realm="dirt fixture"')
            self.end_headers()
            return
        uri = urlsplit(self.path)
        if uri.path not in {"/repo.git/info/refs", "/repo.git/git-upload-pack",
                            "/repo.git/git-receive-pack"}:
            self.send_error(404)
            return
        length = int(self.headers.get("Content-Length", "0"))
        if not 0 <= length <= 1_048_576:
            self.send_error(413)
            return
        env = {
            "PATH": "/usr/bin:/bin",
            "HOME": "/dev/null",
            "LC_ALL": "C",
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_CONFIG_GLOBAL": "/dev/null",
            "GIT_PROJECT_ROOT": str(ROOT),
            "GIT_HTTP_EXPORT_ALL": "1",
            "PATH_INFO": uri.path,
            "REQUEST_METHOD": self.command,
            "QUERY_STRING": uri.query,
            "REMOTE_USER": "fixture",
            "CONTENT_TYPE": self.headers.get("Content-Type", ""),
            "CONTENT_LENGTH": str(length),
            "HTTP_GIT_PROTOCOL": self.headers.get("Git-Protocol", ""),
            "DIRT_RECEIVE_FAULT_DIR": str(ROOT),
        }
        native = subprocess.run(
            ["/usr/bin/git", "http-backend"], input=self.rfile.read(length),
            capture_output=True, env=env, check=False, timeout=20,
        )
        header, sep, body = native.stdout.partition(b"\r\n\r\n")
        if not sep:
            header, sep, body = native.stdout.partition(b"\n\n")
        if not sep:
            self.send_error(500)
            return
        headers = [line.decode("ascii").split(": ", 1) for line in header.splitlines()]
        status = next((int(value.split(" ", 1)[0]) for key, value in headers
                       if key.lower() == "status"), 200)
        self.send_response(status)
        for key, value in headers:
            if key.lower() not in {"status", "content-length"}:
                self.send_header(key, value)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


with ThreadingHTTPServer((ADDRESS, 0), Handler) as server:
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(ROOT / "certificate", ROOT / "tls-key")
    server.socket = tls.wrap_socket(server.socket, server_side=True)
    (ROOT / "https-port").write_text(str(server.server_port), encoding="ascii")
    server.serve_forever()
