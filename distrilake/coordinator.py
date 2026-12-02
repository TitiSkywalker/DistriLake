"""DistriLake coordinator: first-come claims + artifact store over HTTP.

Every node runs a normal `lake build` whose `lean` is wrapper.py.  For each module Lake
wants compiled the wrapper asks POST /claim: the first node to ask builds it and uploads
the outputs (PUT /put); every other node long-polls GET /get and installs them.

usage: coordinator.py HOST PORT STORE_DIR EVENTS.jsonl
"""
import json
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlparse

LOCK = threading.Condition()
OWNER: dict = {}      # module -> node that claimed it
DONE: set = set()     # modules whose artifact is in the store
T0 = time.time()


def log(**event):
    event["t"] = round(time.time() - T0, 3)
    with open(EVENTS, "a") as f:
        f.write(json.dumps(event) + "\n")


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def reply(self, code, body=b"", ctype="text/plain"):
        self.send_response(code)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def params(self):
        q = parse_qs(urlparse(self.path).query)
        return {k: v[0] for k, v in q.items()}

    def do_POST(self):
        p = self.params()
        if self.path.startswith("/claim"):
            m, node = p["m"], p["node"]
            with LOCK:
                owner = OWNER.setdefault(m, node)
            if owner == node:
                log(ev="claim", m=m, node=node)
            return self.reply(200, b"build" if owner == node else b"wait")
        if self.path.startswith("/reset"):
            with LOCK:
                OWNER.clear(); DONE.clear()
            global T0
            T0 = time.time()
            for f in STORE.iterdir():
                f.unlink()
            EVENTS.write_text("")
            return self.reply(200, b"ok")
        if self.path.startswith("/mark"):   # free-form node events (start/end of a build)
            log(ev="mark", **p)
            return self.reply(200, b"ok")
        self.reply(404)

    def do_PUT(self):
        p = self.params()
        m, node = p["m"], p["node"]
        data = self.rfile.read(int(self.headers["Content-Length"]))
        tmp = STORE / f".{m}.{node}.tmp"
        tmp.write_bytes(data)
        tmp.rename(STORE / m)
        with LOCK:
            DONE.add(m)
            LOCK.notify_all()
        log(ev="put", m=m, node=node, bytes=len(data), build_s=float(p.get("s", 0)),
            instr_u=int(p.get("iu", 0)), instr_k=int(p.get("ik", 0)))
        self.reply(200, b"ok")

    def do_GET(self):
        p = self.params()
        if self.path.startswith("/get"):
            m = p["m"]
            with LOCK:
                while m not in DONE:
                    LOCK.wait(timeout=30)
            data = (STORE / m).read_bytes()
            log(ev="get", m=m, node=p.get("node"), bytes=len(data))
            return self.reply(200, data, "application/octet-stream")
        if self.path.startswith("/stats"):
            with LOCK:
                body = json.dumps({"claimed": len(OWNER), "done": len(DONE)}).encode()
            return self.reply(200, body, "application/json")
        self.reply(404)


if __name__ == "__main__":
    host, port, STORE, EVENTS = sys.argv[1], int(sys.argv[2]), Path(sys.argv[3]), Path(sys.argv[4])
    STORE.mkdir(parents=True, exist_ok=True)
    ThreadingHTTPServer.daemon_threads = True
    ThreadingHTTPServer.request_queue_size = 1024
    ThreadingHTTPServer((host, port), Handler).serve_forever()
