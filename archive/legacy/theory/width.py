"""Parallelism measures of a build DAG (see MODEL.md §3).

  depth D          longest chain, in modules
  width (Dilworth) largest antichain = fewest chains covering the DAG; computed exactly as
                   n - (maximum matching in the bipartite graph of the transitive closure)
  average n/D      modules per level on average
  W / L            weighted parallelism: total work / longest weighted chain (span)
  ASAP peak        most cores in use in the as-soon-as-possible schedule (infinite machine)

usage: width.py DAG.json        (instr = G-instructions, par = parallelism a(v))
"""
import json
import sys
from collections import deque


def load(path):
    d = json.load(open(path))
    mods = sorted(d)
    deps = {m: [x for x in d[m]["deps"] if x in d] for m in mods}
    kids = {m: [] for m in mods}
    for m in mods:
        for x in deps[m]:
            kids[x].append(m)
    left = {m: len(deps[m]) for m in mods}
    st, order = [m for m in mods if not left[m]], []
    while st:
        m = st.pop()
        order.append(m)
        for k in kids[m]:
            left[k] -= 1
            if not left[k]:
                st.append(k)
    return d, mods, deps, kids, order


def closure(mods, kids, order):
    """descendants of each module, as bitsets over module indices"""
    idx = {m: i for i, m in enumerate(mods)}
    reach = {}
    for m in reversed(order):
        s = 0
        for k in kids[m]:
            s |= reach[k] | (1 << idx[k])
        reach[m] = s
    return idx, reach


def max_matching(n, adj):
    """Hopcroft-Karp on a bipartite graph, left/right vertices 0..n-1."""
    INF = float("inf")
    mu, mv = [-1] * n, [-1] * n
    while True:
        dist, q = [INF] * n, deque()
        for u in range(n):
            if mu[u] < 0:
                dist[u] = 0
                q.append(u)
        found = False
        while q:
            u = q.popleft()
            for v in adj[u]:
                w = mv[v]
                if w < 0:
                    found = True
                elif dist[w] == INF:
                    dist[w] = dist[u] + 1
                    q.append(w)
        if not found:
            return sum(1 for x in mu if x >= 0)

        def dfs(u):
            # iterative augmenting-path search along the BFS layers
            stack = [(u, iter(adj[u]))]
            path = []
            while stack:
                x, it = stack[-1]
                for v in it:
                    w = mv[v]
                    if w < 0:
                        path.append((x, v))
                        for a, b in path:
                            mu[a], mv[b] = b, a
                        return True
                    if dist[w] == dist[x] + 1:
                        path.append((x, v))
                        stack.append((w, iter(adj[w])))
                        break
                else:
                    dist[x] = INF
                    stack.pop()
                    if path:
                        path.pop()
            return False

        for u in range(n):
            if mu[u] < 0:
                dfs(u)


def main():
    d, mods, deps, kids, order = load(sys.argv[1])
    n = len(mods)
    idx, reach = closure(mods, kids, order)
    adj = []
    for m in mods:
        s, row, j = reach[m], [], 0
        while s:
            if s & 1:
                row.append(j)
            s >>= 1
            j += 1
        adj.append(row)
    width = n - max_matching(n, adj)
    lvl = {}
    for m in order:
        lvl[m] = 1 + max((lvl[x] for x in deps[m]), default=0)
    D = max(lvl.values())
    per_level = [0] * (D + 1)
    for v in lvl.values():
        per_level[v] += 1
    w = {m: d[m]["instr"] for m in mods}
    a = {m: d[m].get("par", 1.0) for m in mods}
    span = {m: w[m] / a[m] for m in mods}
    fin = {}
    for m in order:
        fin[m] = max((fin[x] for x in deps[m]), default=0) + span[m]
    W, L = sum(w.values()), max(fin.values())
    ev = sorted([(fin[m] - span[m], a[m]) for m in mods] + [(fin[m], -a[m]) for m in mods])
    cur = peak = 0.0
    for _, da in ev:
        cur += da
        peak = max(peak, cur)
    print(f"modules {n}, import edges {sum(len(v) for v in deps.values())}, "
          f"comparable pairs {sum(len(r) for r in adj):,}")
    print(f"unweighted: depth D = {D}, n/D = {n/D:.1f}, widest ASAP level = {max(per_level)}, "
          f"Dilworth width = {width}")
    print(f"weighted:   W/L = {W/L:.1f} cores (W = {W:,.0f} G, span chain L = {L:,.1f} G/core), "
          f"ASAP peak = {peak:.0f} cores")


if __name__ == "__main__":
    main()
