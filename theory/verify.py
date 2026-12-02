"""Check the model against measured runs.

Inputs per module come from the profile (results/profile/*.jsonl: Lake's exact compile
command replayed alone, 3 repeats, fastest kept):
  w(v)  = instructions (user + kernel), a(v) = cpu / wall  (cores one compile keeps busy).
r = instructions per CPU-second, from the same profile (Σ w / Σ cpu).

For each run, simulate the run's own N, slots k = 8, cores c = 8 and policy, then compare the
predicted makespan with the measured one.  Both are put on the wall-clock axis via r:
  predicted wall = C (core-instructions) / r,   measured wall = last compile end - first start.
The comparison that matters is the ratio, and especially the ORDER of policies at fixed N.

usage: verify.py [--profile DIR] RUNDIR [RUNDIR ...]
"""
import argparse
import json
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from simulate import Dag, simulate  # noqa: E402

D = Path("/data/liguchan/Lean/DistriLake")
BASE = json.load(open(D / "work/ns/dag_instr.json"))


def load_profile(d):
    """Per module: the fastest repeat (contention only slows a compile, so min wall ~ idle span)
    with that repeat's CPU time; instructions are near-identical across repeats."""
    reps = {}
    for f in sorted(Path(d).glob("profile_*.jsonl")):
        for line in open(f):
            p = json.loads(line)
            if p["rc"] == 0 and p["instr_u"]:
                reps.setdefault(p["m"], []).append(p)
    return {m: min(rs, key=lambda p: p["wall_s"]) for m, rs in reps.items()}


def run_info(d):
    cfg = (d / "config").read_text() if (d / "config").exists() else "impl=python policy=fcfs"
    policy = next((x.split("=")[1] for x in cfg.split() if x.startswith("policy=")), "fcfs")
    ev = [json.loads(l) for l in open(d / "events.jsonl")]
    put = {e["m"]: e for e in ev if e["ev"] == "put"}
    claim = {e["m"]: e for e in ev if e["ev"] == "claim"}
    nodes = {p["node"] for p in put.values()}
    t0 = min(c["t"] for c in claim.values())
    t1 = max(claim[m]["t"] + put[m]["build_s"] for m in put)
    return dict(policy=policy, N=len(nodes), sizes={m: p["bytes"] for m, p in put.items()},
                wall=t1 - t0, instr={m: p["instr_u"] + p["instr_k"] for m, p in put.items()})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--profile", default=str(D / "results/profile"))
    ap.add_argument("--delta", type=float, default=0.1)
    ap.add_argument("runs", nargs="+")
    a = ap.parse_args()
    prof = load_profile(a.profile)
    missing = [m for m in BASE if m not in prof]
    if missing:
        sys.exit(f"profile lacks {len(missing)} modules, e.g. {missing[:3]}")
    r = sum(p["instr_u"] + p["instr_k"] for p in prof.values()) / (sum(p["cpu_ms"] for p in prof.values()) / 1e3)
    par = {m: max(1.0, prof[m]["cpu_ms"] / 1e3 / prof[m]["wall_s"]) for m in BASE}
    print(f"profile: {len(prof)} modules, r = {r/1e9:.2f} G instr per CPU-second, "
          f"a(v) median {sorted(par.values())[len(par)//2]:.2f}, max {max(par.values()):.1f}")
    print(f"{'run':24s} {'N':>2s} {'policy':>14s} {'measured s':>10s} {'predicted s':>11s} {'ratio':>6s}")
    for d in map(Path, a.runs):
        if not (d / "events.jsonl").exists():
            continue
        i = run_info(d)
        # the run's own instruction counts (they repeat to 0.02 %), profiled parallelism
        spec = {m: {"deps": BASE[m]["deps"], "instr": i["instr"][m] / 1e9, "par": par[m]} for m in BASE}
        f = tempfile.NamedTemporaryFile("w", suffix=".json", delete=False)
        json.dump(spec, f)
        f.close()
        dag = Dag(f.name, i["sizes"])
        C, _ = simulate(dag, i["N"], i["policy"], k=8, cores=8, r=r, delta=a.delta, bandwidth=100e9)
        pred = C / r
        print(f"{d.name:24s} {i['N']:2d} {i['policy']:>14s} {i['wall']:10.0f} {pred:11.0f} {i['wall']/pred:6.2f}")


if __name__ == "__main__":
    main()
