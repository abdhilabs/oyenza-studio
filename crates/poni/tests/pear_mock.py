"""Loopback Pear API fixture; Python stdlib only. Never contacts Pear or YouTube."""
import base64
import hashlib
import json
import struct
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit, parse_qs

lock = threading.Lock()
sockets = []

def log(kind, **data):
    print(json.dumps(dict(kind=kind, **data)), flush=True)

def song(title="First song"):
    return dict(title=title, artist="Test artist", album="Test album", songDuration=180,
                elapsedSeconds=12, isPaused="empty-paused" in sys.argv)

def send(ws, data):
    payload = json.dumps(data).encode()
    header = bytes([0x81, len(payload)]) if len(payload) < 126 else bytes([0x81, 126]) + struct.pack("!H", len(payload))
    ws.sendall(header + payload)

class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    def log_message(self, *_): pass
    def response(self, code, body=b""):
        self.send_response(code)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def do_POST(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        if self.path == "/auth/oyenza-studio":
            log("auth")
            self.response(403 if "deny" in sys.argv else 200, b'{"accessToken":"test.jwt.token"}')
            return
        assert self.headers.get("Authorization") == "Bearer test.jwt.token"
        data = json.loads(body) if body else None
        log("command", path=self.path, body=data)
        update = None
        if self.path == "/api/v1/seek-to":
            update = dict(type="POSITION_CHANGED", position=data["seconds"])
        elif self.path == "/api/v1/toggle-play":
            update = dict(type="PLAYER_STATE_CHANGED", isPlaying=False, position=42)
        elif self.path == "/api/v1/next":
            update = dict(type="VIDEO_CHANGED", song=song("Next song"), position=0)
        if update:
            with lock:
                for ws in sockets:
                    send(ws, update)
        self.response(204)
    def do_GET(self):
        url = urlsplit(self.path)
        if url.path in ["/api/v1/song", "/api/v1/song-info"]:
            assert self.headers.get("Authorization") == "Bearer test.jwt.token"
            if url.path == "/api/v1/song" and "old-endpoint" in sys.argv:
                self.response(404)
                return
            self.response(200, json.dumps(song()).encode())
            # Position-only events must not cause repeated metadata requests.
            with lock:
                for position in [13, 14, 15]:
                    for ws in sockets:
                        send(ws, dict(type="POSITION_CHANGED", position=position))
            log("snapshot")
            return
        assert url.path == "/api/v1/ws"
        assert parse_qs(url.query).get("token") == ["test.jwt.token"]
        key = self.headers["Sec-WebSocket-Key"] + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
        accept = base64.b64encode(hashlib.sha1(key.encode()).digest()).decode()
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", accept)
        self.end_headers()
        with lock:
            sockets.append(self.connection)
            log("socket")
            empty = any(mode in sys.argv for mode in ["empty-initial", "empty-paused", "old-endpoint"])
            if "stale-initial" in sys.argv:
                send(self.connection, dict(type="PLAYER_INFO", song=song("Old song"), isPlaying=False, position=0))
            elif empty:
                send(self.connection, dict(type="PLAYER_INFO", isPlaying=False, position=0))
            else:
                send(self.connection, dict(type="PLAYER_INFO", song=song(), isPlaying=True, position=12))
        try:
            self.rfile.read(2)
        finally:
            with lock:
                sockets.remove(self.connection)
            log("closed")
            self.close_connection = True

server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
log("ready", port=server.server_port)
server.serve_forever()
