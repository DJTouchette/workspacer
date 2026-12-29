# Inert local Codex app-server fixture. No model or external network access.
import base64
import hashlib
import http.server
import json
import os
import socket
import socketserver
from pathlib import Path
import struct
import sys
import threading
import time
import urllib.parse
import uuid

root = Path(os.environ["WKS_LOCAL_SPAWN_FIXTURE"])
if "--version" in sys.argv:
    print("codex-fixture 1.0")
    sys.exit(0)
endpoint = urllib.parse.urlparse(sys.argv[sys.argv.index("--listen") + 1])
assert endpoint.hostname == "127.0.0.1"
assert "HUB_TOKEN" not in os.environ
assert "WKS_MCP_TOKEN" not in os.environ
parent = "fixture-codex-parent"
child = "fixture-codex-child"
with (root / "codex-processes.jsonl").open("a") as output:
    output.write(json.dumps({"pid": os.getpid()}) + "\n")


def rollout(thread):
    sessions = Path(os.environ["HOME"]) / ".codex" / "sessions"
    return next(sessions.glob(f"*/*/*/rollout-*-{thread}.jsonl"), None) if thread else None


class Server(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def do_GET(self):
        if self.path == "/readyz":
            self.send_response(200)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        key = self.headers["Sec-WebSocket-Key"]
        digest = hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
        self.send_response(101)
        self.send_header("Upgrade", "websocket")
        self.send_header("Connection", "Upgrade")
        self.send_header("Sec-WebSocket-Accept", base64.b64encode(digest).decode())
        self.end_headers()
        writing = threading.Lock()
        stopped = threading.Event()

        def send(value):
            body = json.dumps(value).encode()
            length = bytes([len(body)]) if len(body) < 126 else b"\x7e" + struct.pack("!H", len(body))
            with writing:
                self.connection.sendall(b"\x81" + length + body)

        def exact(count):
            data = b""
            while len(data) < count:
                chunk = self.rfile.read(count - len(data))
                if not chunk:
                    raise EOFError()
                data += chunk
            return data

        def expose():
            deadline = time.monotonic() + 30
            while not stopped.is_set() and time.monotonic() < deadline:
                if (root / "expose-codex-child").exists():
                    try:
                        send({"method": "thread/started", "params": {"thread": {"id": child, "parentThreadId": parent}}})
                    except OSError:
                        pass
                    return
                stopped.wait(0.01)

        exposing = None
        try:
            while True:
                first, second = exact(2)
                opcode = first & 15
                length = second & 127
                if length == 126:
                    length = struct.unpack("!H", exact(2))[0]
                elif length == 127:
                    length = struct.unpack("!Q", exact(8))[0]
                assert length <= 1024 * 1024
                mask = exact(4) if second & 128 else b""
                payload = exact(length)
                if mask:
                    payload = bytes(value ^ mask[index % 4] for index, value in enumerate(payload))
                if opcode == 8:
                    return
                if opcode != 1:
                    continue
                request = json.loads(payload)
                method = request.get("method")
                if method == "turn/start":
                    with (root / "codex-turns.jsonl").open("a") as output:
                        output.write(json.dumps(request["params"]) + "\n")
                if method == "skills/extraRoots/set":
                    # Replaced whole: every connection sends it, and the test
                    # may be reading the last one.
                    partial = root / f"codex-skill-roots.{os.getpid()}.{threading.get_ident()}"
                    partial.write_text(json.dumps(request))
                    partial.replace(root / "codex-skill-roots.json")
                if "id" not in request:
                    continue
                params = request.get("params") or {}
                if method == "thread/fork":
                    # As the real one does: the source is read, and the copy
                    # is a rollout of its own.
                    source = rollout(params["threadId"])
                    with (root / "codex-forks.jsonl").open("a") as output:
                        output.write(json.dumps(params) + "\n")
                    if (root / "codex-cannot-fork").exists() or source is None:
                        send({"jsonrpc": "2.0", "id": request["id"], "error": {
                            "code": -32600, "message": "Invalid request: unknown variant `thread/fork`"}})
                        continue
                    if (root / "codex-names-source").exists():
                        send({"jsonrpc": "2.0", "id": request["id"], "result": {}})
                        send({"method": "thread/started", "params": {"thread": {"id": params["threadId"]}}})
                        continue
                    copy = str(uuid.uuid4())
                    rows = [json.loads(row) for row in source.read_text().splitlines()]
                    rows[0]["payload"].update(id=copy, forked_from_id=params["threadId"], originator="workspacer")
                    (source.parent / f"rollout-2026-01-03T00-00-00-{copy}.jsonl").write_text(
                        "".join(json.dumps(row) + "\n" for row in rows))
                    send({"jsonrpc": "2.0", "id": request["id"], "result": {"thread": {"id": copy}}})
                    continue
                # A resume and a turn write to the thread they name.
                if method in ("thread/resume", "turn/start") and rollout(params.get("threadId", "")):
                    with rollout(params["threadId"]).open("a") as output:
                        output.write(json.dumps({"type": "event_msg", "payload": {"type": method}}) + "\n")
                result = {"thread": {"id": parent}} if method in ("thread/start", "thread/resume") else {}
                send({"jsonrpc": "2.0", "id": request["id"], "result": result})
                if method == "turn/start":
                    thread = params.get("threadId", parent)
                    send({"method": "turn/started", "params": {"threadId": thread}})
                    send({"method": "turn/completed", "params": {"threadId": thread, "turn": {"status": "completed"}}})
                    if exposing is None:
                        exposing = threading.Thread(target=expose, daemon=True)
                        exposing.start()
        except (EOFError, OSError):
            pass
        finally:
            stopped.set()
            if exposing is not None:
                exposing.join(timeout=1)
            threading.Thread(target=self.server.shutdown, daemon=True).start()


def refuse_hostname_lookup(*args, **kwargs):
    raise AssertionError("loopback fixture must not resolve hostnames")


socket.getfqdn = refuse_hostname_lookup


class LoopbackServer(http.server.ThreadingHTTPServer):
    def server_bind(self):
        # HTTPServer normally calls getfqdn after binding, which can stall on
        # macOS DNS. This numeric-loopback fixture needs no hostname lookup.
        socketserver.TCPServer.server_bind(self)
        self.server_name = "localhost"
        self.server_port = self.server_address[1]


server = LoopbackServer(("127.0.0.1", endpoint.port), Server)
parent_pid = os.getppid()
finished = threading.Event()


def parent_watch():
    while not finished.wait(0.1):
        if os.getppid() != parent_pid:
            server.shutdown()
            return


threading.Thread(target=parent_watch, daemon=True).start()
try:
    server.serve_forever()
finally:
    finished.set()
    server.server_close()
