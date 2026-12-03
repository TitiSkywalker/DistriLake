"""Closed-form checks of simulate.py.  run: python test_simulate.py"""
import json, tempfile
from simulate import Dag, simulate

R = 1e9  # 1 G instr/s so that seconds and G-instructions coincide

def dag(spec, sizes=None, par=None):
    f = tempfile.NamedTemporaryFile("w", suffix=".json", delete=False)
    json.dump({m: {"deps": d, "instr": w, **({"par": par[m]} if par and m in par else {})}
               for m, (d, w) in spec.items()}, f); f.close()
    return Dag(f.name, sizes)

def close(a, b, eps=1e-6):
    assert abs(a - b) < eps * max(1, abs(b)), (a, b)

# 1. chain A->B->C->D, w=1G each, delta=0.1s, no network: C = 4*(1+0.1) on any N, any policy
g = dag({"A": ([], 1), "B": (["A"], 1), "C": (["B"], 1), "D": (["C"], 1)})
for N in (1, 2, 8):
    for p in ("fcfs", "descendants", "critical-path"):
        C, _ = simulate(g, N, p, r=R, delta=0.1, bandwidth=0)
        close(C, 4 * 1.1e9)

# 2. 16 independent unit jobs on 1 node x 8 slots: two waves -> 2*1 + delta
g = dag({f"M{i}": ([], 1) for i in range(16)})
C, _ = simulate(g, 1, "fcfs", r=R, delta=0.1, bandwidth=0)
close(C, 0.1e9 + 2e9)
C, _ = simulate(g, 2, "fcfs", r=R, delta=0.1, bandwidth=0)
close(C, 0.1e9 + 1e9)   # 16 slots: one wave

# 3. network on the chain: A (1G, 1 GB artifact) on n?, B imports A; 2 nodes, 8 Gbit/s = 1 GB/s.
#    B is requested by both nodes when A lands; the builder of A has it at once, so B runs
#    there with no transfer: C = (1 + .1) + (1 + .1) regardless of bandwidth.
g = dag({"A": ([], 1), "B": (["A"], 1)}, sizes={"A": 1e9, "B": 1})
C, done = simulate(g, 2, "fcfs", r=R, delta=0.1, bandwidth=8e9)
close(C, 2.2e9)
assert done["A"][0] == done["B"][0], "B should run where A is"

# 4. remote import on the critical path, k=1: A on n0, X on n1, both end at 1.1; B imports both.
#    a) only X has a 1 GB artifact: A's 1-byte artifact reaches X's node at once, so B becomes
#       eligible there at 1.2 (no 1 GB transfer) and ends at 2.2 on X's node
g = dag({"A": ([], 1), "X": ([], 1), "B": (["A", "X"], 1)}, sizes={"A": 1, "X": 1e9, "B": 1})
C, done = simulate(g, 2, "fcfs", k=1, r=R, delta=0.1, bandwidth=8e9)
close(C, 2.2e9 + 3, eps=1e-6)          # +3 instructions: 1-byte up + down at 1 GB/s = 2 ns
assert done["B"][0] == done["X"][0], "B must run where its big import is"
#    b) both 1 GB: two uploads share the store ingress (2 s), two downloads share egress (2 s)
#       -> B eligible 1.1 + 4 + .1 = 5.2, ends 6.2
g = dag({"A": ([], 1), "X": ([], 1), "B": (["A", "X"], 1)}, sizes={"A": 1e9, "X": 1e9, "B": 1})
C, done = simulate(g, 2, "fcfs", k=1, r=R, delta=0.1, bandwidth=8e9)
close(C, 6.2e9)

# 5. egress shared by fan-out: A (1 GB) built on one of 4 nodes; three remote copies share
#    the store's egress 3 ways -> they all land 1 (up) + 3 (down) s after A ends.  B imports A
#    and runs on A's node at once, so the makespan is A's last remote arrival.
g = dag({"A": ([], 1), "B": (["A"], 0.001)}, sizes={"A": 1e9, "B": 1})
C, done = simulate(g, 4, "critical-path", k=1, r=R, delta=0.0, bandwidth=8e9)
close(C, 1e9 + 0.001e9)  # makespan = last compile end; transfers after it don't count
# 6. parallel compiles (clock = core-instructions, r = 1e9 so 1 G = 1 core-second)
#    a) one module, w = 8 G, par 4, alone on a 4-core node: 8/4 = 2 after delta
g = dag({"A": ([], 8)}, par={"A": 4})
C, _ = simulate(g, 1, "fcfs", k=4, r=R, delta=0.1, bandwidth=0)
close(C, 0.1e9 + 2e9)
#    b) two such modules on one 4-core node share it: each gets 2 cores -> 8/2 = 4
g = dag({"A": ([], 8), "B": ([], 8)}, par={"A": 4, "B": 4})
C, _ = simulate(g, 1, "fcfs", k=4, r=R, delta=0.1, bandwidth=0)
close(C, 0.1e9 + 4e9)
#    c) water-filling: A capped at 1 core, B at 4, on 4 cores -> A gets 1, B gets 3.
#       A (w=1) ends at 1; then B alone gets 4 cores.  B: 3 cores x 1 s = 3 G done, 5 G left
#       at 4 cores = 1.25 s -> B ends at 2.25 (+delta)
g = dag({"A": ([], 1), "B": ([], 8)}, par={"A": 1, "B": 4})
C, done = simulate(g, 1, "fcfs", k=4, r=R, delta=0.1, bandwidth=0)
close(done["A"][2], 0.1e9 + 1e9)
close(C, 0.1e9 + 2.25e9)
#    d) span chain: chain of two par-4 modules on 2 nodes, nothing else -> sum of spans
g = dag({"A": ([], 8), "B": (["A"], 8)}, par={"A": 4, "B": 4})
C, _ = simulate(g, 2, "critical-path", k=8, r=R, delta=0.1, bandwidth=0)
close(C, 2 * (0.1e9 + 2e9))
# 7. slots vs cores are independent: 4 jobs w=4G par=4 on one node with 8 cores
#    k=1 slot: sequential, each alone on 8 cores but capped at 4 -> 4 x 1 s = 4 s
g = dag({f"M{i}": ([], 4) for i in range(4)}, par={f"M{i}": 4 for i in range(4)})
C, _ = simulate(g, 1, "fcfs", k=1, cores=8, r=R, delta=0.0, bandwidth=0)
close(C, 4e9)
#    k=2 slots: two at a time, 4 cores each (= their cap) -> 2 waves x 1 s = 2 s
C, _ = simulate(g, 1, "fcfs", k=2, cores=8, r=R, delta=0.0, bandwidth=0)
close(C, 2e9)
#    k=4 slots: all at once on 8 cores, 2 cores each -> 4G / 2 = 2 s (cores, not slots, bind)
C, _ = simulate(g, 1, "fcfs", k=4, cores=8, r=R, delta=0.0, bandwidth=0)
close(C, 2e9)
# 8. Lake job pool J: 4 independent unit jobs on 1 node, 8 slots/cores, J = 2 -> only 2 can be
#    requested at once, so two waves: 2 x 1 s (+delta at start)
g = dag({f"M{i}": ([], 1) for i in range(4)})
C, _ = simulate(g, 1, "fcfs", k=8, cores=8, r=R, delta=0.1, bandwidth=0, jobs=2)
close(C, 0.1e9 + 2e9)
C, _ = simulate(g, 1, "fcfs", k=8, cores=8, r=R, delta=0.1, bandwidth=0, jobs=None)
close(C, 0.1e9 + 1e9)
print("simulate: all closed-form checks pass")

# ---- paradigm 1 (formalization.md): FCFS, push, no slots ----
from paradigm1 import simulate_p1
I = 1e9  # 1 G instr/s per core: instr in G = seconds on one core
# P1-a. chain A->B on 2 nodes (1 worker): no network, sum of compile times + 2 latencies each
g = dag({"A": ([], 1), "B": (["A"], 2)})
T, _, _ = simulate_p1(g, 2, cores=8, i=I, bandwidth=None, lat=0.0, use_par=False, slots=None)
close(T, 3.0)
# P1-b. no slot limit: 16 independent 1-core jobs on 1 worker with 8 cores all start at once
#   and share the 8 cores -> each runs at 1/2 core -> all end at 2 s
g = dag({f"M{x}": ([], 1) for x in range(16)})
T, _, st = simulate_p1(g, 2, cores=8, i=I, bandwidth=None, lat=0.0, use_par=False, slots=None)
close(T, 2.0); assert max(st["peak_concurrent"]) == 16
# P1-b'. same with one request at a time (the doc now): 16 sequential 1 s jobs = 16 s
T, _, st = simulate_p1(g, 2, cores=8, i=I, bandwidth=None, lat=0.0, use_par=False)
close(T, 16.0); assert max(st["peak_concurrent"]) == 1
# P1-b''. two workers (N = 3), one request each: 8 s, and both build
T, done, _ = simulate_p1(g, 3, cores=8, i=I, bandwidth=None, lat=0.0, use_par=False)
close(T, 8.0); assert len({b for b, _, _ in done.values()}) == 2
# P1-c. push cost: A (1 G, 1 GB) then B imports A; 3 workers (N=4) at 1 GB/s.  B is requested
#   by A's builder at once (it holds b(A)) and by the others after the push, so FCFS gives B
#   to A's builder: no transfer on the chain.  T = 1 + 1 = 2 s.
g = dag({"A": ([], 1), "B": (["A"], 1)}, sizes={"A": 1e9, "B": 1})
T, done, _ = simulate_p1(g, 4, cores=8, i=I, bandwidth=1e9, lat=0.0, use_par=False, slots=None)
close(T, 2.0); assert done["A"][0] == done["B"][0]
# P1-d. remote import: X and Y are roots (1 G, 1 GB each), Z imports both.  2 workers (N=3).
#   FCFS at t=0: X and Y both go to the worker whose request arrives first (a tie -> worker 0
#   for both, both share 8 cores at 1 core each, end at 1 s).  Z is then requested by worker 0
#   at once: T = 2 s and nothing waits on the network.
g = dag({"X": ([], 1), "Y": ([], 1), "Z": (["X", "Y"], 1)}, sizes={"X": 1e9, "Y": 1e9, "Z": 1})
T, done, _ = simulate_p1(g, 3, cores=8, i=I, bandwidth=1e9, lat=0.0, use_par=False, slots=None)
close(T, 2.0)
print("paradigm1: closed-form checks pass")
