#!/usr/bin/env python3
"""`lean` stand-in for DistriLake nodes (installed as <fake sysroot>/bin/lean).

Compilations (`lean FILE.lean -o ...`) take a local slot, then claim the module at the
coordinator: the winner runs the real lean and uploads outputs + stdout/stderr + exit
code; losers download them and replay.  Every other invocation passes straight through.
Env: DL_REAL_LEAN, DL_URL, DL_NODE, DL_SLOTS (local concurrent compiles), DL_SLOT_DIR.
"""
import fcntl
import io
import json
import os
import sys
import tarfile
import time
import urllib.request

REAL = os.environ["DL_REAL_LEAN"]
args = sys.argv[1:]
src = next((a for a in args if a.endswith(".lean")), None)
if src is None or "-o" not in args:
    os.execv(REAL, [REAL, *args])

URL, NODE = os.environ.get("DL_URL"), os.environ["DL_NODE"]
SOLO = URL is None   # solo node: compile everything locally, only count instructions
olean = args[args.index("-o") + 1]
module = os.path.splitext(olean.split("/lib/lean/", 1)[1])[0].replace("/", ".")


def outputs():
    """Output files lean was asked to write (+ module-system siblings of the .olean)."""
    files = [args[i + 1] for i, a in enumerate(args) if a in ("-o", "-i", "-c", "-b")]
    files += [olean + ext for ext in (".private", ".server")]
    return [f for f in files if os.path.exists(f)]


def http(method, path, data=None, timeout=None):
    req = urllib.request.Request(URL + path, data=data, method=method)
    for attempt in range(30):
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.read()
        except OSError:
            time.sleep(min(2 ** attempt * 0.05, 2))
    raise SystemExit(f"distrilake: coordinator unreachable for {path}")


def acquire_slot():
    n = int(os.environ.get("DL_SLOTS", os.cpu_count()))
    slot_dir = os.environ.get("DL_SLOT_DIR", "/tmp/dl-slots")
    os.makedirs(slot_dir, exist_ok=True)
    while True:
        for i in range(n):
            fd = os.open(f"{slot_dir}/{i}", os.O_CREAT | os.O_RDWR)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return fd
            except BlockingIOError:
                os.close(fd)
        time.sleep(0.05)


q = f"m={module}&node={NODE}"
slot = acquire_slot()
if SOLO or http("POST", f"/claim?{q}") == b"build":
    import subprocess
    import tempfile
    t = time.time()
    with tempfile.NamedTemporaryFile(suffix=".perf") as pf:
        # count the real compile in instructions (user + kernel) -- the cost metric
        p = subprocess.run(["perf", "stat", "-x,", "-e", "instructions:u,instructions:k",
                            "-o", pf.name, "--", REAL, *args], capture_output=True)
        counts = {}
        for line in open(pf.name):
            f = line.split(",")
            if len(f) > 2 and f[0].strip().isdigit():
                counts[f[2].strip()] = int(f[0])
    secs = time.time() - t
    instr_u, instr_k = counts.get("instructions:u", 0), counts.get("instructions:k", 0)
    os.close(slot)
    with open(os.environ.get("DL_COMPILE_LOG", "/work/logs/compiles.jsonl"), "a") as f:
        f.write(json.dumps({"m": module, "node": NODE, "rc": p.returncode, "seconds": secs,
                            "instr_u": instr_u, "instr_k": instr_k}) + "\n")
    if SOLO:
        sys.stdout.buffer.write(p.stdout)
        sys.stderr.buffer.write(p.stderr)
        sys.exit(p.returncode)
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as tar:
        for f in outputs():
            tar.add(f, arcname=os.path.relpath(f, "/"))
        meta = json.dumps({"rc": p.returncode, "seconds": secs,
                           "instr_u": instr_u, "instr_k": instr_k}).encode()
        for name, blob in (("meta.json", meta), ("stdout", p.stdout), ("stderr", p.stderr)):
            info = tarfile.TarInfo(f"dl/{name}")
            info.size = len(blob)
            tar.addfile(info, io.BytesIO(blob))
    http("PUT", f"/put?{q}&s={secs:.3f}&iu={instr_u}&ik={instr_k}", buf.getvalue())
    sys.stdout.buffer.write(p.stdout)
    sys.stderr.buffer.write(p.stderr)
    sys.exit(p.returncode)

os.close(slot)
data = http("GET", f"/get?{q}")
blobs = {}
with tarfile.open(fileobj=io.BytesIO(data)) as tar:
    for member in tar.getmembers():
        if member.name.startswith("dl/"):
            blobs[member.name[3:]] = tar.extractfile(member).read()
        else:
            tar.extract(member, "/", filter="data")
sys.stdout.buffer.write(blobs["stdout"])
sys.stderr.buffer.write(blobs["stderr"])
sys.exit(json.loads(blobs["meta.json"])["rc"])
