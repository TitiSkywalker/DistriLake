"""Compare distributed runs in instructions.  usage: compare.py RUNDIR [RUNDIR ...]

Per run: total compile work, node totals (compile + Lake + fetch/install + wrapper), the
makespan in instructions (the cluster-instruction clock at the last compile's end, the same
clock as timeline.py --x instr) and slot utilisation.  Wall time is logistics only.
"""
import json, sys
from pathlib import Path

G = 1e9
DAG = json.load(open('/data/liguchan/Lean/DistriLake/work/ns/dag_instr.json'))

def perf(f):
    d = {}
    for l in open(f):
        p = l.split(",")
        if len(p) > 2 and p[0].strip().isdigit():
            d[p[2]] = int(p[0])
    return d["instructions:u"] + d["instructions:k"]

def crit_instr(events, claim, put):
    """Instructions on the realised critical chain: walk back from the last module through
    the import whose bundle arrived last.  Compile cost of the chain = what a perfect cluster
    would still have to do serially."""
    end = {m: claim[m]["t"] + put[m]["build_s"] for m in put}
    m = max(end, key=end.get)
    chain = [m]
    while DAG[m]["deps"]:
        m = max(DAG[m]["deps"], key=lambda d: end[d])
        chain.append(m)
    return sum(put[x]["instr_u"] + put[x]["instr_k"] for x in chain) / G, len(chain)

rows = []
for d in map(Path, sys.argv[1:]):
    cfg = (d / "config").read_text().strip() if (d / "config").exists() else "python fcfs, 8 nodes"
    ev = [json.loads(l) for l in open(d / "events.jsonl")]
    put = {e["m"]: e for e in ev if e["ev"] == "put"}
    claim = {e["m"]: e for e in ev if e["ev"] == "claim"}
    nodes = sorted({p["node"] for p in put.values()})
    work = sum(p["instr_u"] + p["instr_k"] for p in put.values()) / G
    node_tot = {n: perf(d / f"{n}.perf") / G for n in nodes}
    comp = {n: sum(p["instr_u"] + p["instr_k"] for p in put.values() if p["node"] == n) / G for n in nodes}
    overhead = sum(node_tot[n] - comp[n] for n in nodes) / len(nodes)
    # makespan on the cluster-instruction clock = total compile instructions executed by the time
    # the last compile ends (identical to timeline.py's x axis end) -> equals work by construction;
    # so report the realised critical chain and idle share instead.
    cp, depth = crit_instr(ev, claim, put)
    t_first = min(e["t"] for e in claim.values()); t_last = max(claim[m]["t"] + put[m]["build_s"] for m in put)
    busy = sum(p["build_s"] for p in put.values())
    util = busy / (len(nodes) * 8 * (t_last - t_first))
    rows.append((d.name, cfg, len(nodes), work, overhead, cp, depth, util, t_last))
print(f"{'run':24s} {'nodes':>5s} {'compile work G':>15s} {'overhead/node G':>16s} {'realised chain G':>17s} {'depth':>5s} {'slot util':>9s} {'wall s*':>8s}")
for r in rows:
    print(f"{r[0]:24s} {r[2]:5d} {r[3]:15,.0f} {r[4]:16,.0f} {r[5]:17,.0f} {r[6]:5d} {r[7]:9.0%} {r[8]:8.0f}")
print("* wall seconds: logistics only (host load differs between runs)")
