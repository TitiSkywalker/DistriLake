"""Exact simulator of paradigm 1 in formalization.md (centralized FCFS, push), as implemented
in distrilake-rs: by default one outstanding request per worker, refused requests answered
at once (slots=1, release="reply").  slots=None reproduces the first version of the doc
(no limit, losing requests ignored); slots=k with release="reply" is the archived variant
(archive/remedy3-kslots).

Nodes: N in total; node 1 is the manager (stores and pushes), nodes 2..N are W = N-1 workers.
* A worker requests v as soon as it holds b(u) for every import u of v.  Requests reach the
  manager after one-way latency `lat`; the first one to arrive wins (FCFS), the rest are
  ignored.  The winner starts `lean` at once: no limit on concurrent builds per worker.
* A worker has k cores shared by its running compiles.  Default (the doc's model): every
  compile runs on one core, so it takes w(v)/i seconds when it has the core to itself.
  use_par=True caps each compile at a measured parallelism a(v) instead; that needs CPU
  time per module, which the paradigm-1 analysis does not use.
* When v finishes: the builder holds b(v) at once; it uploads b(v) to the manager (worker
  uplink -> manager downlink), then the manager pushes b(v) to the other W-1 workers (manager
  uplink, shared by all pushes, then each worker's downlink).  Every link has bandwidth B and
  is shared fairly; on a star the manager's links are each flow's bottleneck, so the network
  is two processor-sharing queues: manager ingress (uploads) and manager egress (pushes).

usage: paradigm1.py DAG.json [--nodes 2,4,8,16] [--cores 8] [--bandwidth-GBps 1]
                     [--sizes EVENTS.jsonl] [--par] [--latency-ms 0.25]
DAG.json: {module: {"deps": [...], "instr": G-instructions, "par": a(v)}}
"""
import argparse
import heapq
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from simulate import Dag, Node, PSQueue  # noqa: E402


def simulate_p1(dag, N, cores=8, i=4.0e9, bandwidth=1e9, lat=0.25e-3, use_par=False, slots=1,
                release="reply"):
    """Return (makespan seconds, per-module (builder, start, end), stats).
    bandwidth in bytes/s per link (None = infinite); i = instructions/s per core.
    slots: None = the doc's paradigm 1 (no limit).  An integer s is remedy 3 of
    paradigm1_analysis.md: a worker keeps ready modules in a local queue (oldest first) and has
    at most s requests or builds outstanding; a module granted to someone else frees the slot:
      release="reply": when the manager answers "lost" (one latency; needs a protocol change)
      release="push":  when the module's bundle arrives by push (what distrilake-rs does now,
                       since the doc's manager ignores losing requests)."""
    W = N - 1
    workers = list(range(W))
    have = [set() for _ in workers]
    missing = [{m: len(dag.deps[m]) for m in dag.mods} for _ in workers]
    owner, start, done = {}, {}, {}
    cpu = [Node(cores) for _ in workers]
    ev, seq = [], 0
    peak_conc = [0] * W
    from collections import deque
    queue = [deque() for _ in workers]      # ready locally, not yet requested (slots only)
    out = [set() for _ in workers]          # requested and not yet resolved (slots only)

    def push(t, kind, payload):
        nonlocal seq
        seq += 1
        heapq.heappush(ev, (t, seq, kind, payload))

    bw = bandwidth if bandwidth else float("inf")
    ingress, egress = PSQueue(bw), PSQueue(bw)
    flows, fid = {}, 0

    def flow(t, q, size, payload):
        nonlocal fid
        fid += 1
        flows[fid] = payload
        if size <= 0 or bw == float("inf"):
            push(t, "flow_done", fid)
            return
        q.add(t, size, fid)
        when = q.next_done()
        push(when, "link", (q, q.version))

    def arrive(n, m, t):
        """b(m) is present on worker n: request every module whose imports are all present."""
        if m in have[n]:
            return
        have[n].add(m)
        for c in dag.kids[m]:
            missing[n][c] -= 1
            if missing[n][c] == 0:
                ready_local(n, c, t)

    def ready_local(n, m, t):
        if slots is None:
            push(t + lat, "request", (n, m))
            return
        queue[n].append(m)
        pump(n, t)

    def pump(n, t):
        while queue[n] and len(out[n]) < slots:
            m = queue[n].popleft()
            if m in have[n]:
                continue                       # its bundle already arrived: skip
            # (a worker can't see the manager's grants, so it may spend a slot on a module
            #  another worker already owns: exactly what distrilake-rs does)
            out[n].add(m)
            push(t + lat, "request", (n, m))

    for m in dag.mods:
        if not dag.deps[m]:
            for n in workers:
                ready_local(n, m, 0.0)
    t = 0.0
    while ev:
        t, _, kind, p = heapq.heappop(ev)
        if kind == "request":
            n, m = p
            if m in owner:
                if slots is not None and release == "reply":   # loser told at once
                    push(t + lat, "release", (n, m))
                continue                       # FCFS: someone was first
            owner[m] = n
            start[m] = t + lat                 # grant travels back
            push(t + lat, "start", (n, m))
        elif kind == "start":
            n, m = p
            a = dag.a[m] if use_par else 1.0
            cpu[n].add(t, m, dag.w[m] / i, a)  # work in core-seconds
            peak_conc[n] = max(peak_conc[n], len(cpu[n].jobs))
            when, _ = cpu[n].next_done()
            push(when, "cpu", (n, cpu[n].version))
        elif kind == "cpu":
            n, version = p
            if version != cpu[n].version:
                continue
            _, m = cpu[n].next_done()
            cpu[n].remove(t, m)
            when, nxt = cpu[n].next_done()
            if nxt is not None:
                push(when, "cpu", (n, cpu[n].version))
            done[m] = (n, start[m], t)
            if slots is not None:
                out[n].discard(m)
                pump(n, t)
            arrive(n, m, t)
            if W > 1:
                flow(t, ingress, dag.size.get(m, 0), ("up", m, n))
        elif kind == "release":
            n, m = p
            out[n].discard(m)
            pump(n, t)
        elif kind == "link":
            q, version = p
            if version != q.version:
                continue
            x = q.pop(t)
            push(t, "flow_done", x)
            when = q.next_done()
            if when is not None:
                push(when, "link", (q, q.version))
        elif kind == "flow_done":
            stage, m, n = flows.pop(p)
            if stage == "up":
                for o in workers:
                    if o != n:
                        flow(t, egress, dag.size.get(m, 0), ("push", m, o))
            else:
                if slots is not None and m in out[n]:   # lost the race: freed by the push
                    out[n].discard(m)
                    arrive(n, m, t)
                    pump(n, t)
                else:
                    arrive(n, m, t)
    assert len(done) == len(dag.mods), f"{len(done)} of {len(dag.mods)} built"
    makespan = max(e for _, _, e in done.values())
    per_worker = [sum(1 for b, _, _ in done.values() if b == n) for n in workers]
    return makespan, done, {"peak_concurrent": peak_conc, "built_per_worker": per_worker}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("dag")
    ap.add_argument("--nodes", default="2,3,5,9,17")
    ap.add_argument("--cores", type=int, default=8)
    ap.add_argument("--i", type=float, default=None, help="instructions/s per core (default: from DAG 'rate')")
    ap.add_argument("--bandwidth-GBps", type=float, default=1.0, help="0 = infinite")
    ap.add_argument("--sizes")
    ap.add_argument("--par", action="store_true", help="use per-module parallelism a(v)")
    ap.add_argument("--latency-ms", type=float, default=0.25)
    ap.add_argument("--slots", type=int, default=1,
                    help="outstanding requests per worker: 1 = paradigm 1 (default); 0 = unlimited (first version)")
    ap.add_argument("--release", choices=("reply", "push"), default="reply")
    a = ap.parse_args()
    sizes = None
    if a.sizes:
        sizes = {e["m"]: e["bytes"] for e in map(json.loads, open(a.sizes)) if e["ev"] in ("put", "done")}
    dag = Dag(a.dag, sizes)
    i = a.i or 4.0e9
    W = sum(dag.w.values()) / i
    span = {m: dag.w[m] / i / (dag.a[m] if a.par else 1.0) for m in dag.mods}
    L = max(dag.bottom_level(0, span=a.par).values()) / i
    print(f"W = {W:,.0f} core-s, L = {L:,.0f} s, W/L = {W/L:.1f}; sizes {'given' if sizes else 'zero'}, "
          f"B = {a.bandwidth_GBps or 'inf'} GB/s, par {'a(v)' if a.par else '= 1'}")
    print(f"{'N':>3s} {'workers':>7s} {'bound s':>8s} {'T s':>7s} {'speedup':>7s} {'over bound':>10s} {'peak conc':>9s}")
    for N in map(int, a.nodes.split(",")):
        T, _, st = simulate_p1(dag, N, cores=a.cores, i=i, bandwidth=a.bandwidth_GBps * 1e9 or None,
                               lat=a.latency_ms / 1e3, use_par=a.par, slots=a.slots or None,
                               release=a.release)
        lb = max(W / ((N - 1) * a.cores), L)
        print(f"{N:3d} {N-1:7d} {lb:8.0f} {T:7.0f} {W/T:7.1f} {T/lb-1:+10.1%} {max(st['peak_concurrent']):9d}")


if __name__ == "__main__":
    main()
