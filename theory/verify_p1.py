"""Check paradigm-1 runs (results/p1/*) against the paradigm-1 simulator.

For each run: builders per worker, makespan, median compile slowdown against the idle-node
profile, and a replay through theory/paradigm1.py with the run's own measured compile
durations (which already include all CPU sharing and host load) and the run's own
configuration (slots, taken reply). The replay tests the protocol model: FCFS, push,
slots, release. The idle prediction (prediction_p1.json) is the full model, which on this
shared host is off by the contention factor.

usage: verify_p1.py RUNDIR [RUNDIR ...]
"""
import collections
import glob
import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from paradigm1 import simulate_p1  # noqa: E402
from simulate import Dag  # noqa: E402

D = Path("/data/liguchan/Lean/DistriLake")
BASE = json.load(open(D / "work/ns/dag_instr.json"))
PRED = json.load(open(D / "theory/prediction_p1.json"))


def profile_wall():
    by = {}
    for f in glob.glob(str(D / "results/profile/profile_*.jsonl")):
        for line in open(f):
            r = json.loads(line)
            by.setdefault(r["m"], []).append(r["wall_s"])
    return {m: min(v) for m, v in by.items()}


def main():
    prof = profile_wall()
    print(f"{'run':14s} {'N':>2s} {'slots':>5s} {'taken':>5s} {'builders':24s} {'meas s':>7s} "
          f"{'replay s':>8s} {'err':>6s} {'slowdown':>8s} {'idle pred s':>11s}")
    for d in map(Path, sys.argv[1:]):
        cfg = dict(kv.split("=", 1) for kv in (d / "config").read_text().split() if "=" in kv)
        ev = [json.loads(l) for l in open(d / "manager.jsonl")]
        start = next(e for e in ev if e["ev"] == "start")
        done = {e["m"]: e for e in ev if e["ev"] == "done"}
        N = start["workers"] + 1
        # config written by run_p1.sh: plan=1 (one request + refusal) or the older variants
        if cfg.get("plan") == "1":
            slots, taken = 1, True
        else:
            slots = None if cfg.get("slots", "none") == "none" else int(cfg["slots"])
            taken = cfg.get("reply_taken", "0") == "1"
        T = max(e["t"] for e in done.values())
        c = sorted(collections.Counter(e["node"] for e in done.values()).values(), reverse=True)
        spec = {m: {"deps": [x for x in BASE.get(m, {"deps": []})["deps"] if x in done],
                    "instr": done[m]["seconds"], "par": 1} for m in done}
        f = tempfile.NamedTemporaryFile("w", suffix=".json", delete=False)
        json.dump(spec, f)
        f.close()
        g = Dag(f.name, {m: done[m]["bytes"] for m in done})
        # measured durations already include sharing: give every compile its own core
        Tr, sim, _ = simulate_p1(g, N, cores=100_000, i=1e9, bandwidth=None, lat=0.25e-3, use_par=False,
                                 slots=slots, release="reply" if taken else "push")
        cr = sorted(collections.Counter(b for b, _, _ in sim.values()).values(), reverse=True)
        slow = sorted(done[m]["seconds"] / prof[m] for m in done if m in prof)
        key = ("paradigm1" if slots is None else "plan1" if slots == 1 else
               ("remedy3" if taken else "slots8_push")) + f"_N{N}"
        idle = PRED.get(key, {}).get("T_idle_s", float("nan"))
        print(f"{d.name:14s} {N:2d} {str(slots):>5s} {str(taken):>5s} {str(c[:4]):24s} {T:7.0f} "
              f"{Tr:8.0f} {T/Tr-1:+6.1%} {slow[len(slow)//2]:8.2f} {idle:11.0f}")
        print(f"{'':14s} replay builders {cr[:4]}")


if __name__ == "__main__":
    main()
