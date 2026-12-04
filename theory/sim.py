#!/usr/bin/env python3
"""Deterministic simulator of the DistriLake protocols (theory/protocol.md).

Why: on a shared machine wall-clock time is not reproducible, but the schedule is. The
simulator takes the same inputs a run takes (a `.dlake` with the DAG and w(v), or a node's
`config.toml`) and computes the makespan the protocol would give, with no timing at all.
It is the deterministic half of an evaluation: the curve comes from here, a real run
validates a few points.

Model (the one of protocol.md):
  * a compile of v on an otherwise idle node takes w(v)/i seconds (one core per compile);
  * a transfer of b(v) takes L + s(v)/B seconds and occupies the sender's link; sizes are
    optional (--sizes), and without them the network costs only the latency L;
  * nodes are identical, the manager does not compile (v1-v3), a node holds all sources.

Protocols (node ids 1-based, as in design.md):
  v1  manager + N workers, one job each, FCFS
  v2  manager + N workers, n jobs each, FCFS
  v3  as v2, manager waits t after the first request and picks the least loaded requester
  v4  N peers, n jobs each, every module decided by a vote of all peers

Usage:
  sim.py PROJECT.dlake --protocol 1 --workers 8 [--n 1] [--t 0.1]
  sim.py --config config.toml                # protocol/workers/n/t from the run's config
  sim.py --dag dag.json --costs costs.json   # the legacy separate inputs
  sim.py PROJECT.dlake --sweep 1,2,4,8,16    # makespan and speedup against N
  sim.py --selftest

Supernodes: `--supernode '2-3,4-5'  (a-b is the inclusive range)` (or `supernode` in the config) groups nodes that share a
disk; a bundle then crosses the network once per other group, and its companions are only
notified.

Options:
  --i I            instructions per second of one core (default 6.45e9)
  --bandwidth B    bytes per second of one link (default 1e9; 0 = no network cost)
  --latency L      seconds per message (default 0.00025)
  --sizes FILE     bundle sizes: JSON {module: bytes} or a run's events JSONL (put lines)
  --trace FILE     the last configuration's trace, in the visualizers' merged format
  --json           one JSON line per configuration instead of the table
"""

import argparse
import heapq
import json
import sys

INF = float("inf")


def deps_of(d):
    """A module's imports: a list, or the legacy DAG.json form {"deps": [...]}."""
    if isinstance(d, dict):
        return d.get("deps", [])
    return d


class Graph:
    def __init__(self, deps, costs, sizes=None):
        self.deps = {m: list(deps_of(d)) for m, d in deps.items()}
        self.mods = sorted(self.deps)
        missing = [m for m in self.mods if m not in costs]
        if missing:
            sys.exit(f"no cost for {len(missing)} modules, e.g. {missing[0]}")
        self.w = {m: float(costs[m]) for m in self.mods}
        self.kids = {m: [] for m in self.mods}
        for m, ds in self.deps.items():
            for d in ds:
                if d in self.kids:
                    self.kids[d].append(m)
        self.sizes = {m: float((sizes or {}).get(m, 0)) for m in self.mods}

    def work(self, i):
        return sum(w / i for w in self.w.values())

    def critical_path(self, i):
        """Longest chain of compiles, in seconds."""
        memo = {}

        def go(m):
            if m not in memo:
                memo[m] = self.w[m] / i + max((go(d) for d in self.deps[m] if d in self.w),
                                              default=0.0)
            return memo[m]

        return max((go(m) for m in self.mods), default=0.0)


def load_dlake(path):
    d = json.load(open(path))
    if d.get("version") != 1:
        sys.exit(f"{path}: unsupported .dlake version {d.get('version')} (this tool reads 1)")
    return d["modules"], d["costs"], not d["has_costs"]


def load_sizes(path):
    """{module: bytes} from a JSON map or from run events (the last `put` of a module)."""
    text = open(path).read()
    try:
        d = json.loads(text)
        if isinstance(d, dict):
            return {m: float(b) for m, b in d.items()}
    except json.JSONDecodeError:
        pass
    out = {}
    for line in text.splitlines():
        try:
            e = json.loads(line)
        except json.JSONDecodeError:
            continue
        if e.get("ev") == "put" and "m" in e and "bytes" in e:
            out[e["m"]] = float(e["bytes"])
    return out


class Sim:
    """Discrete-event run of one protocol. Every event is typed; ties break by module name."""

    def __init__(self, g, protocol, workers, n, i, bandwidth, latency, t_window, groups=None,
                 keep_trace=True):
        assert protocol in (1, 2, 3, 4)
        self.g = g
        self.protocol = protocol
        self.workers = workers
        self.n = 1 if protocol == 1 else n
        self.i = i
        self.B = bandwidth
        self.L = latency
        self.t_window = t_window
        # supernodes: groups of nodes on one disk (None = every node alone)
        self.groups = groups
        self.keep_trace = keep_trace
        self.c = {m: g.w[m] / i for m in g.mods}
        # v1-v3: manager id 1, workers 2..N+1. v4: peers 1..N.
        self.ids = list(range(2, workers + 2)) if protocol <= 3 else list(range(1, workers + 1))
        self.ev = []
        self.seq = 0
        self.trace = []
        self.link_free = {node: 0.0 for node in self.ids + ([1] if protocol <= 3 else [])}
        self.have = {v: set() for v in self.ids}
        self.missing = {v: {m: sum(1 for d in g.deps[m] if d in g.w) for m in g.mods}
                        for v in self.ids}
        self.ready = {v: [] for v in self.ids}       # heap of (ready_time, module)
        self.ready_in = {v: set() for v in self.ids}
        self.running = {v: {} for v in self.ids}     # module -> finish time
        self.open = {v: set() for v in self.ids}     # requested, not yet decided
        self.owner = {}
        self.built = set()
        self.started = {}
        self.windows = {}                            # v3: module -> {t0, cands}
        self.rounds = {}                             # v4: module -> {t0, cands}
        self.busy = {v: 0.0 for v in self.ids}
        self.makespan = None
        for v in self.ids:
            for m in g.mods:
                if self.missing[v][m] == 0:
                    self.push_ready(v, m, 0.0)
            self.request_more(v, 0.0)
        if not self.ev:
            sys.exit("no module is ready: the DAG has a cycle, or an unrecognised format")

    # ---- primitives ------------------------------------------------------------------
    def push(self, t, kind, *payload):
        self.seq += 1
        heapq.heappush(self.ev, (t, self.seq, kind, payload))

    def push_ready(self, v, m, t):
        if m not in self.have[v] and m not in self.ready_in[v]:
            self.ready_in[v].add(m)
            heapq.heappush(self.ready[v], (t, m))

    def pop_ready(self, v):
        while self.ready[v]:
            _, m = heapq.heappop(self.ready[v])
            self.ready_in[v].discard(m)
            if m in self.have[v] or m in self.running[v] or m in self.owner:
                continue
            if any(d not in self.have[v] for d in self.g.deps[m]):
                continue
            return m
        return None

    def load_of(self, v):
        return sum(self.g.w[m] for m in self.running[v])

    def slots_used(self, v):
        return len(self.running[v]) + len(self.open[v])

    def xfer(self, src, size, t):
        """Occupy src's link; return (send start, arrival)."""
        dur = self.L + (size / self.B if self.B else 0.0)
        t0 = max(t, self.link_free[src])
        self.link_free[src] = t0 + dur
        return t0, t0 + dur

    def note(self, **rec):
        if self.keep_trace:
            self.trace.append(rec)

    # ---- actions ---------------------------------------------------------------------
    def start(self, v, m, t):
        self.open[v].discard(m)
        self.owner[m] = v
        self.started[m] = t
        self.note(ev="claim", m=m, node=f"n{v}", t=round(t, 6))
        end = t + self.c[m]
        self.running[v][m] = end
        self.push(end, "compile_done", v, m)

    def compile_done(self, v, m, t):
        self.running[v].pop(m, None)
        self.busy[v] += self.c[m]
        self.built.add(m)
        size = int(self.g.sizes.get(m, 0))
        self.note(ev="put", m=m, node=f"n{v}", bytes=size, build_s=round(self.c[m], 6),
                  instr_u=None, instr_k=None, rc=0, t_up0=round(t, 6), t=round(t, 6))
        self.install(v, m, t)
        if self.protocol <= 3:
            self.push(t, "upload", v, m)      # b(v) goes to the manager
        else:
            self.broadcast(v, m, t)
        self.request_more(v, t)

    def install(self, v, m, t):
        if m in self.have[v]:
            return
        self.have[v].add(m)
        for k in self.g.kids[m]:
            if k in self.missing[v]:
                self.missing[v][k] -= 1
                if self.missing[v][k] == 0:
                    self.push_ready(v, k, t)

    def targets(self, builder):
        """(representatives to send b(v) to, companions told it is on the shared disk)."""
        if not self.groups:
            return [d for d in self.ids if d != builder], []
        mine = next((g for g in self.groups if builder in g), [builder])
        reps, ready = [], []
        for g in self.groups:
            if g == mine:
                continue
            reps.append(g[0])
            ready.extend(g[1:])
        ready.extend(n for n in mine if n != builder)
        return sorted(reps), sorted(ready)

    def upload(self, v, m, t):
        t0, t1 = self.xfer(v, self.g.sizes.get(m, 0.0), t)
        self.push(t1, "push", v, m)

    def manager_push(self, v, m, t):
        size = self.g.sizes.get(m, 0.0)
        reps, ready = self.targets(v)
        for dst in reps:
            t0, t1 = self.xfer(1, size, t)
            self.note(ev="get", m=m, node=f"n{dst}", bytes=int(size),
                      t=round(t0, 6), t_end=round(t1, 6))
            self.push(t1, "deliver", dst, m)
        for dst in ready:                      # a notice, no bytes
            t0, t1 = self.xfer(1, 0.0, t)
            self.note(ev="get", m=m, node=f"n{dst}", bytes=0, shared=True,
                      t=round(t0, 6), t_end=round(t1, 6))
            self.push(t1, "deliver", dst, m)

    def broadcast(self, v, m, t):
        size = self.g.sizes.get(m, 0.0)
        reps, ready = self.targets(v)
        for dst in reps:
            t0, t1 = self.xfer(v, size, t)
            self.note(ev="get", m=m, node=f"n{dst}", bytes=int(size),
                      t=round(t0, 6), t_end=round(t1, 6))
            self.push(t1, "deliver", dst, m)
        for dst in ready:                      # a notice over the same link, no bytes
            t0, t1 = self.xfer(v, 0.0, t)
            self.note(ev="get", m=m, node=f"n{dst}", bytes=0, shared=True,
                      t=round(t0, 6), t_end=round(t1, 6))
            self.push(t1, "deliver", dst, m)

    def deliver(self, v, m, t):
        self.install(v, m, t)
        self.request_more(v, t)

    def request_more(self, v, t):
        while self.slots_used(v) < self.n:
            m = self.pop_ready(v)
            if m is None:
                return
            if m in self.owner:
                continue
            self.open[v].add(m)
            if self.protocol <= 3:
                self.push(t + self.L, "request", v, m)
            else:
                self.vote(v, m, t)

    # ---- v1-v3: the manager ------------------------------------------------------------
    def request(self, v, m, t):
        if m in self.owner or m in self.built:
            self.open[v].discard(m)
            self.request_more(v, t)
            return
        if self.protocol <= 2:
            self.queue_assign(v, m, t)
            return
        w = self.windows.get(m)
        if w is None:
            w = self.windows[m] = {"t0": t, "cands": []}
            self.push(t + self.t_window, "window", m)   # the manager's timeout
        w["cands"].append((self.load_of(v), v))
        if len(w["cands"]) == self.workers:
            self.close_window(m, t)

    def queue_assign(self, v, m, t):
        self.owner[m] = v                      # decided now, lands back after one hop
        self.push(t + self.L, "assign", v, m)

    def close_window(self, m, t):
        w = self.windows.pop(m, None)
        if w is None or m in self.built or (m in self.owner and self.owner[m] not in
                                            [v for _, v in w["cands"]]):
            return
        wl, v = min(w["cands"])
        self.owner.setdefault(m, v)
        self.open[v].discard(m)
        self.start(v, m, t)
        for _, other in w["cands"]:
            if other != v:
                self.open[other].discard(m)
                self.request_more(other, t)

    def assign(self, v, m, t):
        if m in self.built or m in self.running[v]:
            return
        self.start(v, m, t)

    # ---- v4: the peers ----------------------------------------------------------------
    def vote(self, v, m, t):
        r = self.rounds.get(m)
        if r is None:
            cands = []
            for u in self.ids:
                ready = all(d in self.have[u] for d in self.g.deps[m])
                if ready and (u == v or self.slots_used(u) < self.n):
                    cands.append((self.load_of(u), u))
            self.rounds[m] = {"cands": cands}
            self.push(t + 2 * self.L, "round", m)
        elif all(d in self.have[v] for d in self.g.deps[m]):
            r["cands"].append((self.load_of(v), v))

    def decide_round(self, m, t):
        r = self.rounds.pop(m, None)
        if r is None or m in self.built or m in self.owner:
            return
        if not r["cands"]:
            for v in self.ids:
                self.open[v].discard(m)
                self.request_more(v, t)
            return
        wl, v = min(r["cands"])
        self.owner[m] = v
        self.open[v].discard(m)
        self.start(v, m, t)
        for u in self.ids:
            if u != v and m in self.open[u]:
                self.open[u].discard(m)
                self.request_more(u, t)

    # ---- loop -------------------------------------------------------------------------
    def run(self):
        last = 0.0
        while self.ev:
            t, _, kind, payload = heapq.heappop(self.ev)
            a, b = payload[0], (payload[1] if len(payload) > 1 else None)
            last = t
            if kind == "compile_done":
                if b in self.running[a]:
                    self.compile_done(a, b, t)
            elif kind == "request":
                self.request(a, b, t)
            elif kind == "assign":
                self.assign(a, b, t)
            elif kind == "upload":
                self.upload(a, b, t)
            elif kind == "push":
                self.manager_push(a, b, t)
            elif kind == "deliver":
                self.deliver(a, b, t)
            elif kind == "round":
                self.decide_round(a, t)
            elif kind == "window":
                self.close_window(a, t)
            if self.done(t):
                self.makespan = t
                for v in self.ids:                 # stop requesting once the run is over
                    self.open[v].clear()
                break
        end = self.makespan if self.makespan is not None else last
        self.note(ev="finish", ok=True, t=round(end, 6))
        return end

    def done(self, t):
        """The run ends when every node holds every bundle (protocol.md: every node has a full
        copy), not when the last module is compiled: the pushes still have to land."""
        if len(self.built) < len(self.g.mods):
            return False
        return all(len(self.have[v]) == len(self.g.mods) for v in self.ids)


def simulate(g, protocol, workers, n, i, bandwidth, latency, t_window, groups=None,
             keep_trace=True):
    s = Sim(g, protocol, workers, n, i, bandwidth, latency, t_window, groups, keep_trace)
    makespan = s.run()
    W = g.work(i)
    CP = g.critical_path(i)
    return {
        "protocol": protocol,
        "nodes": workers,
        "n": s.n,
        "modules": len(g.mods),
        "supernodes": len(groups) if groups else 0,
        "work_s": W,
        "critical_path_s": CP,
        "parallelism": (W / CP) if CP else INF,
        "makespan_s": makespan,
        "speedup_vs_serial": (W / makespan) if makespan else INF,
        # compile-seconds per node per second: how many cores a node kept busy (1..n)
        "cores_per_node": (W / (makespan * workers)) if makespan else 0.0,
        # share of the nodes x n slots that were compiling
        "slot_utilization": (W / (makespan * workers * s.n)) if makespan else 0.0,
        # per-node detail only for small clusters; a 1,000-node run must not dump 1,000 lines
        "busy": (
            {f"n{v}": (s.busy[v] / makespan if makespan else 0.0) for v in s.ids}
            if len(s.ids) <= 16
            else {
                "mean": (sum(s.busy.values()) / len(s.ids) / makespan) if makespan else 0.0,
                "max": (max(s.busy.values()) / makespan) if makespan else 0.0,
            }
        ),
        "trace": s.trace,
    }


def selftest():
    # a chain a -> b -> c: the makespan is the chain, whatever the protocol
    g = Graph({"a": [], "b": ["a"], "c": ["b"]}, {"a": 1, "b": 1, "c": 1})
    for p in (1, 2, 3):
        r = simulate(g, p, 3, 2, 1.0, 0.0, 0.0, 0.1)
        assert abs(r["makespan_s"] - 3.0) < 1e-9, (p, r["makespan_s"])
    r = simulate(g, 4, 3, 2, 1.0, 0.0, 0.0, 0.1)
    assert abs(r["makespan_s"] - 3.0) < 1e-9, r["makespan_s"]
    # two independent modules, two workers, one slot each: 1 s
    g = Graph({"a": [], "b": []}, {"a": 1, "b": 1})
    r = simulate(g, 2, 2, 1, 1.0, 0.0, 0.0, 0.1)
    assert abs(r["makespan_s"] - 1.0) < 1e-9, r["makespan_s"]
    # four independent modules, two workers, two slots each: still 1 s
    g = Graph({m: [] for m in "abcd"}, {m: 1 for m in "abcd"})
    r = simulate(g, 2, 2, 2, 1.0, 0.0, 0.0, 0.1)
    assert abs(r["makespan_s"] - 1.0) < 1e-9, r["makespan_s"]
    # one worker: the whole work
    r = simulate(g, 1, 1, 1, 1.0, 0.0, 0.0, 0.1)
    assert abs(r["makespan_s"] - 4.0) < 1e-9, r["makespan_s"]
    # supernodes: one transfer per other group, a notice to the companions
    g2 = Graph({"a": [], "b": []}, {"a": 1, "b": 1})
    s = Sim(g2, 2, 4, 1, 1.0, 0.0, 0.0, 0.1, groups=[[2, 3], [4, 5]])
    assert s.targets(2) == ([4], [3, 5]), s.targets(2)
    assert s.targets(4) == ([2], [3, 5]), s.targets(4)
    r = simulate(g2, 2, 4, 1, 1.0, 0.0, 0.0, 0.1, groups=[[2, 3], [4, 5]])
    assert abs(r["makespan_s"] - 1.0) < 1e-9, r["makespan_s"]
    # v4 with one peer and one slot does everything itself; with four slots, all at once
    r = simulate(g, 4, 1, 1, 1.0, 0.0, 0.0, 0.1)
    assert abs(r["makespan_s"] - 4.0) < 1e-9, r["makespan_s"]
    r = simulate(g, 4, 1, 4, 1.0, 0.0, 0.0, 0.1)
    assert abs(r["makespan_s"] - 1.0) < 1e-9, r["makespan_s"]
    print("selftest: ok")


def table(rows):
    print(f"{'nodes':>6} {'proto':>6} {'n':>3} {'makespan s':>11} {'speedup':>8} "
          f"{'cores/node':>11} {'slots':>6} {'parallelism':>12}")
    for r in rows:
        print(f"{r['nodes']:>6} {'v%d' % r['protocol']:>6} {r['n']:>3} "
              f"{r['makespan_s']:>11.1f} {r['speedup_vs_serial']:>7.2f}x "
              f"{r['cores_per_node']:>11.2f} {r['slot_utilization']:>5.0%} "
              f"{r['parallelism']:>12.1f}")


def load_config(path):
    import tomllib

    c = tomllib.load(open(path, "rb"))
    proto = int(str(c["protocol"]).lstrip("v"))
    workers = c.get("workers")
    if proto == 4 and "worker_addr" in c:
        workers = len(c["worker_addr"])
    return {"protocol": proto, "lean_dag": c["lean_dag"], "n": c.get("n"),
            "t": c.get("t"), "workers": workers, "supernode": c.get("supernode")}


def parse_groups(groups, workers, protocol):
    """Canonical supernode partition; it must cover every builder exactly once."""
    first = 2 if protocol <= 3 else 1
    ids = list(range(first, workers + first))
    # from the CLI a group is "a-b" (inclusive range) or "a"; from a config it is a list of ids
    expanded = []
    for g in groups:
        if isinstance(g, str):
            a, _, b = g.partition("-")
            expanded.append(list(range(int(a), int(b) + 1)) if b else [int(a)])
        else:
            expanded.append(sorted(int(x) for x in g))
    groups = sorted(expanded, key=lambda g: g[0])
    flat = [i for g in groups for i in g]
    if sorted(flat) != ids:
        sys.exit(f"supernode must list each builder {ids[0]}..{ids[-1]} exactly once "
                 f"(got {sorted(flat)})")
    return groups


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("dlake", nargs="?")
    ap.add_argument("--config", help="a node's config.toml (protocol/workers/n/t from it)")
    ap.add_argument("--dag", help="legacy DAG.json (module -> imports)")
    ap.add_argument("--costs", help="legacy COSTS.json (module -> w(v))")
    ap.add_argument("--protocol", type=int, choices=(1, 2, 3, 4))
    ap.add_argument("--workers", "--nodes", dest="workers", type=int)
    ap.add_argument("--n", type=int)
    ap.add_argument("--t", type=float, dest="t_window", help="v3 window (default 0.1 s)")
    ap.add_argument("--i", type=float, default=6.45e9, help="instructions/s of one core")
    ap.add_argument("--bandwidth", type=float, default=1e9, help="bytes/s per link; 0 = none")
    ap.add_argument("--latency", type=float, default=0.00025, help="seconds per message")
    ap.add_argument("--sizes", help="bundle sizes: JSON {module: bytes} or run events JSONL")
    ap.add_argument("--supernode", help="shared-disk groups of node ids, e.g. '2-3,4-5'; "
                    "default: every node alone")
    ap.add_argument("--sweep", help="comma separated worker counts, e.g. 1,2,4,8")
    ap.add_argument("--trace", help="write the last configuration's trace (merged format)")
    ap.add_argument("--json", action="store_true", help="one JSON line per configuration")
    ap.add_argument("--selftest", action="store_true")
    a = ap.parse_args()
    if a.selftest:
        return selftest()

    protocol, workers, n, tw = a.protocol, a.workers, a.n, a.t_window
    groups = None
    if a.config:
        cfg = load_config(a.config)
        protocol = protocol or cfg["protocol"]
        workers = workers or cfg.get("workers")
        n = n or cfg.get("n")
        tw = tw if tw is not None else cfg.get("t")
        a.dlake = a.dlake or cfg["lean_dag"]
        groups = groups or cfg.get("supernode")
    if a.dlake:
        deps, costs, no_cost = load_dlake(a.dlake)
        if no_cost and (protocol or 1) >= 3:
            print("warning: .dlake was made with --no-cost; v3/v4 weigh nothing",
                  file=sys.stderr)
    elif a.dag and a.costs:
        deps = json.load(open(a.dag))
        costs = json.load(open(a.costs))
    else:
        sys.exit("give a .dlake, --config, or --dag/--costs")
    g = Graph(deps, costs, load_sizes(a.sizes) if a.sizes else None)
    protocol = protocol or 1
    if workers is None:
        workers = 8
    n = n or (1 if protocol == 1 else 8)
    tw = tw if tw is not None else 0.1

    if a.supernode:
        groups = [part for part in a.supernode.split(",") if part]
    counts = [int(x) for x in a.sweep.split(",")] if a.sweep else [workers]
    if groups and len(counts) > 1:
        sys.exit("--supernode needs a single node count: give --workers or one --sweep value")
    groups = parse_groups(groups, workers, protocol) if groups else None
    rows = []
    for count in counts:
        r = simulate(g, protocol, count, n, a.i, a.bandwidth, a.latency, tw, groups,
                     keep_trace=bool(a.trace))
        if a.trace and count == counts[-1]:
            with open(a.trace, "w") as f:
                f.write(json.dumps({
                    "ev": "run", "protocol": r["protocol"],
                    "nodes": [f"n{v}" for v in r["ids"]],
                    "slots": {f"n{v}": r["n"] for v in r["ids"]},
                    "modules": r["modules"], "measure": False, "t": 0, "simulated": True}) + "\n")
                for rec in r["trace"]:
                    f.write(json.dumps(rec) + "\n")
        rows.append(r)
    if a.json:
        for r in rows:
            print(json.dumps({k: v for k, v in r.items() if k != "trace"}))
    else:
        table(rows)


if __name__ == "__main__":
    main()
