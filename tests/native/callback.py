"""Capture Mattermost's actual HTTPS callback inside the test network."""
import http.server
import json
import os
from pathlib import Path
import ssl


class Handler(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        path = Path("/events") / ("slash" if self.path == "/slash" else "choice")
        temp = path.with_suffix(".tmp")
        temp.write_text(json.dumps({
            "content": self.headers.get("Content-Type"),
            "authorization": self.headers.get("Authorization", ""),
            "body": body.decode(),
        }))
        temp.replace(path)
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(b"{}")


os.umask(0o077)
server = http.server.HTTPServer(("", 9443), Handler)
context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.load_cert_chain("/hook/ca.pem", "/hook/key.pem")
server.socket = context.wrap_socket(server.socket, server_side=True)
server.serve_forever()
