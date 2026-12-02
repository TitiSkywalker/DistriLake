"""List-schedule the import DAG under policies that use no / partial / full information.

weights = run 1's measured compile seconds; P identical slots; a policy only orders the ready set.
"""
import heapq, json, random, sys
from pathlib import Path
import numpy as np

D = Path('/data/liguchan/Lean/DistriLake')
dag = json.load(open(D / 'work/ns/dag.json'))
put = {e['m']: e for e in map(json.loads, open(D / 'results/run1/events.jsonl')) if e['ev'] == 'put'}
w = {m: put[m]['build_s'] for m in dag}
deps = {m: v['deps'] for m, v in dag.items()}
kids = {m: [] for m in dag}
for m, ds in deps.items():
    for d in ds:
        kids[d].append(m)
src = {m: (D / 'work/ns/host' / (m.replace('.', '/') + '.lean')).stat().st_size for m in dag}

def topo():
    n = {m: len(d) for m, d in deps.items()}; q = [m for m in dag if not n[m]]; out = []
    while q:
        m = q.pop(); out.append(m)
        for k in kids[m]:
            n[k] -= 1
            if not n[k]: q.append(k)
    return out
ORDER = topo()

def tail(weight):           # longest weighted path from m to a sink, m included
    t = {}
    for m in reversed(ORDER):
        t[m] = weight[m] + max((t[k] for k in kids[m]), default=0)
    return t

def descendants():
    reach = {}
    for m in reversed(ORDER):
        s = set()
        for k in kids[m]:
            s |= reach[k]; s.add(k)
        reach[m] = s
    return {m: len(s) for m, s in reach.items()}

def schedule(prio, P, seed=0):
    """prio(m) -> sort key (smaller first) or None for FIFO by ready time."""
    rng = random.Random(seed)
    left = {m: len(d) for m, d in deps.items()}
    ready, seq = [], 0
    def push(m, now):
        nonlocal seq
        key = prio(m, rng) if prio else ()
        heapq.heappush(ready, (key, now, seq, m)); seq += 1
    for m in sorted(dag):
        if not left[m]: push(m, 0.0)
    run, now, end = [], 0.0, 0.0
    while ready or run:
        while ready and len(run) < P:
            m = heapq.heappop(ready)[3]
            heapq.heappush(run, (now + w[m], m))
        now, m = heapq.heappop(run); end = now
        for k in kids[m]:
            left[k] -= 1
            if not left[k]: push(k, now)
    return end

W = sum(w.values()); T = tail(w)
CP = max(T.values())
unit = tail({m: 1 for m in dag}); desc = descendants()
tsrc = tail(src)
rs = np.random.default_rng(1)
noisy = {s: {m: w[m] * float(np.exp(rs.normal(0, s))) for m in dag} for s in (0.5, 1.0)}
tnoisy = {s: tail(v) for s, v in noisy.items()}

POLICIES = [
    ("none",    "FIFO (= FCFS, ready order)",             None),
    ("none",    "random ready module",                     lambda m, r: r.random()),
    ("partial", "DAG only: height in modules (Hu)",        lambda m, r: -unit[m]),
    ("partial", "DAG only: most descendants",              lambda m, r: -desc[m]),
    ("partial", "DAG + source bytes as weight",           lambda m, r: -tsrc[m]),
    ("partial", "DAG + weights with x1.6 noise (σ=0.5)",  lambda m, r: -tnoisy[0.5][m]),
    ("partial", "DAG + weights with x2.7 noise (σ=1.0)",  lambda m, r: -tnoisy[1.0][m]),
    ("full",    "exact weights: longest tail (CP-first)", lambda m, r: -T[m]),
]
print(f"work {W:.0f}s, critical path {CP:.0f}s, depth {max(unit.values())}")
for P in [int(x) for x in sys.argv[1:]] or [8, 16, 24, 32, 64]:
    lb = max(W / P, CP)
    print(f"\nP={P} slots  lower bound max(W/P, CP) = {lb:.0f}s")
    for info, name, f in POLICIES:
        ms = [schedule(f, P, s) for s in range(5 if name.startswith('random') else 1)]
        ms = float(np.mean(ms))
        print(f"  {info:8s} {name:42s} {ms:6.0f}s  ({ms / lb - 1:+.1%} over bound)")
