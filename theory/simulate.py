"""Deterministic simulator of DistriLake (theory/MODEL.md §2).

Event-driven, exact for the model: N nodes x k slots, a global ready set ordered by the
policy, compile time p(v) = w(v)/r, a store relaying every bundle to every other node over
a star of equal full-duplex links of bandwidth B (fair sharing), and a request latency
delta before a module becomes eligible on a node.  With equal links the store's ingress and
egress are every flow's bottleneck, so the network is two processor-sharing queues.

Units: instructions are the clock.  With r = 1 instruction/instruction the time axis IS
instructions: compile p(v) = w(v), and transfer/latency terms are converted with r.

usage: simulate.py DAG.json [--nodes 1,2,3,8] [--policies fcfs,descendants,critical-path]
                   [--r 5.5e9] [--delta 0.1] [--bandwidth 100e9] [--sizes EVENTS.jsonl]
"""
import argparse
import heapq
import json
from collections import defaultdict, deque


class Dag:
    def __init__(self, path, sizes=None):
        d = json.load(open(path))
        self.mods = sorted(d)
        self.w = {m: d[m]["instr"] * 1e9 for m in self.mods}          # instructions
        # a(v): cores a compile can use at most (Lean elaborates proofs in parallel);
        # span = w / a is its compile time on an idle node.  Default 1 = single-threaded.
        self.a = {m: max(1.0, float(d[m].get("par", 1.0))) for m in self.mods}
        self.deps = {m: [x for x in d[m]["deps"] if x in d] for m in self.mods}
        self.kids = defaultdict(list)
        for m, ds in self.deps.items():
            for x in ds:
                self.kids[x].append(m)
        self.size = sizes or {m: 0 for m in self.mods}
        self.order = self._topo()

    def _topo(self):
        left = {m: len(self.deps[m]) for m in self.mods}
        stack = [m for m in self.mods if not left[m]]
        out = []
        while stack:
            m = stack.pop()
            out.append(m)
            for k in self.kids[m]:
                left[k] -= 1
                if not left[k]:
                    stack.append(k)
        assert len(out) == len(self.mods), "cycle"
        return out

    def bottom_level(self, extra, span=True):
        """Longest remaining path; with span=True each module costs w/a (idle-node time)."""
        b = {}
        for m in reversed(self.order):
            c = self.w[m] / self.a[m] if span else self.w[m]
            b[m] = c + extra + max((b[k] for k in self.kids[m]), default=0.0)
        return b

    def descendants(self):
        idx = {m: i for i, m in enumerate(self.order)}
        reach = {}
        for m in reversed(self.order):
            s = 0
            for k in self.kids[m]:
                s |= reach[k] | (1 << idx[k])
            reach[m] = s
        return {m: bin(reach[m]).count("1") for m in self.mods}


class Node:
    """k cores shared by the compiles running on the node: water-filling, each compile gets
    an equal share capped at its parallelism a(v), leftovers go to the uncapped ones (how the
    OS spreads Lean's elaboration threads).  Exact: rates change only when the job set does."""

    def __init__(self, cores):
        self.cores, self.jobs, self.t = cores, {}, 0.0   # jobs: module -> [remaining, cap, rate]
        self.version = 0

    def advance(self, t):
        for j in self.jobs.values():
            j[0] -= j[2] * (t - self.t)
        self.t = t

    def _rates(self):
        left, todo = self.cores, sorted(self.jobs.values(), key=lambda j: j[1])
        for i, j in enumerate(todo):
            j[2] = min(j[1], left / (len(todo) - i))
            left -= j[2]

    def add(self, t, m, work, cap):
        self.advance(t)
        self.jobs[m] = [work, cap, 0.0]
        self._rates()
        self.version += 1

    def next_done(self):
        if not self.jobs:
            return None, None
        m, j = min(self.jobs.items(), key=lambda kv: kv[1][0] / kv[1][2])
        return self.t + max(0.0, j[0]) / j[2], m

    def remove(self, t, m):
        self.advance(t)
        del self.jobs[m]
        self._rates()
        self.version += 1


class PSQueue:
    """Processor-sharing queue (one link direction of the store), exact via virtual time:
    every active flow gets rate/n; a flow of size x started at virtual time V0 finishes when
    V = V0 + x, and V advances at rate/n per clock unit."""

    def __init__(self, rate):
        self.rate, self.V, self.t = rate, 0.0, 0.0
        self.heap = []               # (finish virtual time, flow id)
        self.version = 0             # bumps on every change; stale completion events are ignored

    def advance(self, t):
        if self.heap:
            self.V += (t - self.t) * self.rate / len(self.heap)
        self.t = t

    def add(self, t, size, fid):
        self.advance(t)
        heapq.heappush(self.heap, (self.V + size, fid))
        self.version += 1

    def next_done(self):
        if not self.heap:
            return None
        return self.t + max(0.0, self.heap[0][0] - self.V) * len(self.heap) / self.rate

    def pop(self, t):
        self.advance(t)
        self.version += 1
        return heapq.heappop(self.heap)[1]


def simulate(dag, N, policy, k=8, r=4.0e9, delta=0.1, bandwidth=100e9, trace=False, cores=None,
             jobs=None):
    """Return (makespan, per-module (node, start, end)).

    k = compile slots per node (how many compiles the coordinator lets run at once: a
    scheduling knob); cores = hardware cores per node (default = k, as in every run so far).
    Clock unit: core-instructions (one core executes 1 per unit), so a compile alone on an
    idle node takes w/a.  r = instructions per second per core converts delta and bandwidth.
    jobs = J, Lake's job-pool size per node (LEAN_NUM_THREADS): at most J outstanding requests
    per node, each held from its request until the module is present there (built or
    fetched).  Ready modules beyond that wait in Lake's queue, oldest first.  None = unlimited."""
    cores = k if cores is None else cores
    lat = delta * r                              # request latency, in instructions
    bw = bandwidth / 8 / r if bandwidth else float("inf")  # bytes per instruction
    if policy == "critical-path":
        prio = {m: -v for m, v in dag.bottom_level(lat).items()}
    elif policy == "descendants":
        prio = {m: -v for m, v in dag.descendants().items()}
    else:
        prio = None
    nodes = list(range(N))
    have = [set() for _ in nodes]               # modules present on each node
    missing = {(n, m): len(dag.deps[m]) for n in nodes for m in dag.mods}
    requested = defaultdict(dict)               # module -> {node: request time}
    asked = [set() for _ in nodes]              # modules with an outstanding Lake job on the node
    backlog = [deque() for _ in nodes]          # ready on node but no Lake job free
    started, done = {}, {}
    free = [k] * N                              # compile slots (Lake job / wrapper grants)
    cpu = [Node(cores) for _ in nodes]          # hardware cores, shared by the <= k compiles
    ready = []                                  # heap of (key, seq, module)
    in_ready = set()
    ev = []                                     # (time, seq, kind, payload)
    seq = 0

    def push(t, kind, payload):
        nonlocal seq
        seq += 1
        heapq.heappush(ev, (t, seq, kind, payload))

    # Star network, equal full-duplex links: every download crosses the store's egress and
    # every upload its ingress, so those two links carry a superset of the flows on any node
    # link and are each flow's max-min bottleneck.  The network is exactly two PS queues.
    ingest, egress = PSQueue(bw), PSQueue(bw)
    flows = {}                                  # flow id -> (stage, module, node)
    fid = 0
    def request(n, m, t):
        requested[m][n] = t
        if m not in started and m not in in_ready:
            key = prio[m] if prio else t
            heapq.heappush(ready, (key, t, m))
            in_ready.add(m)

    def present(n, m, t):
        have[n].add(m)
        if m in asked[n]:
            asked[n].discard(m)                 # this node's Lake job for m completes
            while backlog[n] and (jobs is None or len(asked[n]) < jobs):
                b = backlog[n].popleft()
                asked[n].add(b)
                request(n, b, t)
        for c in dag.kids[m]:
            missing[(n, c)] -= 1
            if missing[(n, c)] == 0:
                push(t + lat, "request", (n, c))

    def dispatch(t):
        skipped = []
        while ready and any(free):
            key, rt, m = heapq.heappop(ready)
            cand = [n for n in requested[m] if free[n] > 0]
            if not cand:
                skipped.append((key, rt, m))
                continue
            if policy == "fcfs":
                n = min(cand, key=lambda x: requested[m][x])
            else:
                n = max(cand, key=lambda x: (free[x], -requested[m][x]))
            in_ready.discard(m)
            free[n] -= 1
            started[m] = (n, t)
            cpu[n].add(t, m, dag.w[m], dag.a[m])
            wake_cpu(n)
        for s in skipped:
            heapq.heappush(ready, s)

    def start_transfer(t, stage, m, n):
        nonlocal fid
        fid += 1
        flows[fid] = (stage, m, n)
        size = dag.size.get(m, 0)
        if size <= 0 or bw == float("inf"):
            push(t, "xfer_done", fid)
            return
        q = ingest if stage == "up" else egress
        q.add(t, size, fid)
        wake(q)

    def wake_cpu(n):
        when, m = cpu[n].next_done()
        if m is not None:
            push(when, "cpu", (n, cpu[n].version))

    def wake(q):
        when = q.next_done()
        if when is not None:
            push(when, "link", (q, q.version))

    for m in dag.mods:
        if not dag.deps[m]:
            for n in nodes:
                push(lat, "request", (n, m))
    t = 0.0
    while ev:
        t, _, kind, payload = heapq.heappop(ev)
        if kind == "request":
            n, m = payload
            if m in have[n]:
                continue
            if jobs is not None and len(asked[n]) >= jobs:
                backlog[n].append(m)            # Lake's pool is full of waiting jobs
                continue
            asked[n].add(m)
            request(n, m, t)
            dispatch(t)
        elif kind == "cpu":
            n, version = payload
            if version != cpu[n].version:
                continue                        # job set changed since this was scheduled
            _, m = cpu[n].next_done()
            cpu[n].remove(t, m)
            wake_cpu(n)
            push(t, "compiled", (n, m))
        elif kind == "compiled":
            n, m = payload
            free[n] += 1
            done[m] = (n, started[m][1], t)
            present(n, m, t)
            start_transfer(t, "up", m, n)
            dispatch(t)
        elif kind == "link":
            q, version = payload
            if version != q.version:
                continue                        # superseded by a later change on q
            push(t, "xfer_done", q.pop(t))
            wake(q)
        elif kind == "xfer_done":
            stage, m, n = flows.pop(payload)
            if stage == "up":
                for o in nodes:
                    if o != n:
                        start_transfer(t, "down", m, o)
            else:
                present(n, m, t)
    makespan = max(e for _, _, e in done.values())
    assert len(done) == len(dag.mods), f"only {len(done)} of {len(dag.mods)} built"
    return makespan, done


def bounds(dag, N, cores=8, r=4.0e9, delta=0.1):
    """Work bound W/(N c) (hardware cores, not slots) and chain bound L = longest path of
    spans w/a + delta.  Slots k don't appear: they only limit how the cores can be filled."""
    W = sum(dag.w.values())
    L = max(dag.bottom_level(delta * r).values())
    return W, L, max(W / (N * cores), L)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dag")
    ap.add_argument("--nodes", default="1,2,3,4,8")
    ap.add_argument("--policies", default="fcfs,descendants,critical-path")
    ap.add_argument("--r", type=float, default=4.0e9, help="instructions/s per core")
    ap.add_argument("--delta", type=float, default=0.1)
    ap.add_argument("--bandwidth", type=float, default=100e9, help="bits/s per link; 0 = infinite")
    ap.add_argument("--sizes", help="events.jsonl whose put events give s(v)")
    ap.add_argument("--slots", type=int, default=8, help="k: concurrent compiles per node")
    ap.add_argument("--cores", type=int, default=8, help="c: hardware cores per node")
    ap.add_argument("--jobs", type=int, default=64, help="J: Lake job pool per node (0 = unlimited)")
    a = ap.parse_args()
    sizes = None
    if a.sizes:
        sizes = {e["m"]: e["bytes"] for e in map(json.loads, open(a.sizes)) if e["ev"] == "put"}
    dag = Dag(a.dag, sizes)
    pols = a.policies.split(",")
    W, L, _ = bounds(dag, 1, r=a.r, delta=a.delta)
    print(f"W = {W/1e9:,.0f} G   L = {L/1e9:,.0f} G (span chain, delta = {a.delta*1e3:.0f} ms)   "
          f"parallelism W/L = {W/L:.1f}  (makespans in core-G; speedup = W / C)")
    print(f"k = {a.slots} slots, c = {a.cores} cores per node")
    print(f"{'N':>3s} {'cores':>5s} {'C_LB G':>9s}  " + "  ".join(f"{p:>22s}" for p in pols))
    for N in map(int, a.nodes.split(",")):
        lb = max(W / (N * a.cores), L)
        cells = []
        for p in pols:
            C, _ = simulate(dag, N, p, k=a.slots, cores=a.cores, r=a.r, delta=a.delta, bandwidth=a.bandwidth,
                            jobs=a.jobs or None)
            cells.append(f"{C/1e9:9,.0f} ({C/lb-1:+6.1%}) x{W/C:4.1f}")
        print(f"{N:3d} {N*a.cores:5d} {lb/1e9:9,.0f}  " + "  ".join(f"{c:>22s}" for c in cells))


if __name__ == "__main__":
    main()
