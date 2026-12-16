"""Check a merged trace (`distrilake trace`) against what the visualizers assume.

usage: check_trace.py TRACE.jsonl MODULES WORKERS

The renderers (viz/timeline.py, viz/video.py) take one claim and one put per built module, every
put on its claim's node, and one get per (module, peer other than the builder). Modules in the
run's `cached` count were already present at startup and have no claims, puts, or gets.
"""
import json
import sys
from collections import Counter

path, nmods, workers = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
ev = [json.loads(line) for line in open(path)]

run = [e for e in ev if e["ev"] == "run"]
assert len(run) == 1, f"{len(run)} run lines, want 1"
run = run[0]
assert run["t"] == 0, "the run line must sit at t = 0"
nodes = set(run["nodes"])
assert len(nodes) == workers == len(run["slots"]), f"{len(nodes)} nodes, {len(run['slots'])} slots, want {workers}"
assert run["modules"] == nmods, f"{run['modules']} modules in the run line, want {nmods}"
assert run["protocol"] == "p2p", f"protocol {run['protocol']}, want p2p"
cached = run.get("cached", 0)
assert 0 <= cached <= nmods, f"{cached} cached modules, {nmods} in the DAG"
built = nmods - cached

claims = {e["m"]: e for e in ev if e["ev"] == "claim"}
puts = {e["m"]: e for e in ev if e["ev"] == "put"}
gets = [e for e in ev if e["ev"] == "get"]
assert len(claims) == built == len(puts), (
    f"{len(claims)} claims and {len(puts)} puts, want {built} built "
    f"({cached} of {nmods} cached)"
)
assert set(claims) == set(puts), "a module has a put without a claim"
for m, p in puts.items():
    c = claims[m]
    assert p["node"] == c["node"], f"{m}: put on {p['node']}, claim on {c['node']}"
    assert p["node"] in nodes, f"{m}: built by {p['node']}, which is not a node of the run"
    assert p["t"] >= c["t"] >= 0, f"{m}: put at {p['t']}, claim at {c['t']}"
    assert p["build_s"] > 0, f"{m}: build_s {p['build_s']}"
    assert p["bytes"] > 0, f"{m}: {p['bytes']} bytes"
    assert p["rc"] == 0, f"{m}: rc {p['rc']}"

pairs = Counter((g["m"], g["node"]) for g in gets)
assert len(pairs) == len(gets), "a transfer is logged twice"
for m, g in pairs:
    pass
for g in gets:
    assert g["m"] in puts, f"{g['m']}: transfer of a module that was never put"
    assert g["node"] in nodes, f"{g['node']}: transfer to a node of the run"
    assert g["node"] != puts[g["m"]]["node"], f"{g['m']}: the builder receives its own bundle"
    assert g["t"] >= 0, "negative time"
want = built * (workers - 1)
assert len(gets) == want, f"{len(gets)} transfers, want {built} x {workers - 1} = {want}"

ts = [e["t"] for e in ev]
assert ts == sorted(ts), "the trace is not sorted by time"
assert any(e["ev"] == "finish" for e in ev), "no finish record"
print(f"trace {path}: {nmods} modules ({cached} cached), {len(gets)} transfers, "
      f"run sorted over {workers} nodes, "
      "protocol p2p")
