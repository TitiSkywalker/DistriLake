"""Check a finished e2e run against the rules of theory/protocol.md, from its event logs.

usage: check_rules.py p1|p2|p3 RUNDIR NMODS N [COSTS.json]   (manager.jsonl + n<i>.jsonl)
       check_rules.py p4       RUNDIR NMODS N COSTS.json      (n<i>.jsonl only)
"""
import glob
import json
import sys
from pathlib import Path


def events(path):
    return [json.loads(line) for line in open(path)]


def slots_never_exceed(evs, n, who):
    """running jobs + open requests <= n at every point of a worker's log."""
    open_, running, peak = set(), set(), 0
    for e in evs:
        ev, m = e["ev"], e.get("m")
        if ev == "request":
            open_.add(m)
        elif ev in ("refused", "giveup_closed"):
            open_.discard(m)
        elif ev == "build":
            open_.discard(m)
            running.add(m)
        elif ev == "built":
            running.discard(m)
        elif ev == "decide":
            open_.discard(m)
            if e.get("winner") == e.get("_me"):
                running.add(m)
        peak = max(peak, len(open_) + len(running))
        assert len(open_) + len(running) <= n, f"{who}: {len(running)} running + {len(open_)} open > n = {n} at {e}"
    return peak


def one_active_request(evs, who):
    """Protocol 4: a worker has at most one open request (its own request in a round)."""
    active = set()
    peak = 0
    for e in evs:
        ev, m = e["ev"], e.get("m")
        if ev == "request":
            active.add(m)
            assert len(active) <= 1, f"{who}: open requests {active}, want at most one at {e}"
            peak = max(peak, len(active))
        elif ev == "decide":
            active.discard(m)
    return peak


def central(kind, d, nmods, n, costs):
    man = events(d / "manager.jsonl")
    assigns = [e for e in man if e["ev"] == "assign"]
    built = [e for e in man if e["ev"] == "done"]
    assert len(built) == nmods == len({e["m"] for e in built}), f"{len(built)} builds, want {nmods} once each"
    assert len(assigns) == nmods, f"{len(assigns)} assignments, want {nmods}"
    workers = sorted(glob.glob(str(d / "n*.jsonl")))
    peaks = [slots_never_exceed(events(w), n, Path(w).name) for w in workers]
    reqs = [e for e in man if e["ev"] == "request"]
    if kind in ("p1", "p2"):
        # FCFS: each module goes to the first request for it; every later request is refused
        first = {}
        for e in reqs:
            first.setdefault(e["m"], e["node"])
        for a in assigns:
            assert a["node"] == first[a["m"]], f"{a['m']}: assigned to {a['node']}, first requester {first[a['m']]}"
    else:
        # weighted: winner = least attached workload among the candidates, ties to smaller index
        for a in assigns:
            cands = {e["node"]: e["workload"] for e in reqs if e["m"] == a["m"] and e["t"] <= a["t"]}
            best = min(cands.items(), key=lambda kv: (kv[1], kv[0]))[0]
            assert a["node"] == best, f"{a['m']}: assigned {a['node']}, least-workload candidate {best} of {cands}"
            assert sorted(a["refused"]) == sorted(set(cands) - {a["node"]}), f"{a['m']}: refused {a['refused']} of {cands}"
        assert all(e.get("workload") is not None for e in reqs), "protocol 3 request without workload"
    builders = sorted({e["node"] for e in built})
    print(f"{kind} {d.name}: {nmods} built once, assignments follow the rule, "
          f"running+open <= n={n} (peaks {peaks}), builders {builders}")


def p4(d, nmods, n, costs):
    logs = {int(Path(p).stem[1:]): events(p) for p in glob.glob(str(d / "n*.jsonl"))}
    N = len(logs)
    # every worker decided every round the same way
    decisions = {}
    for i, evs in logs.items():
        for e in evs:
            if e["ev"] == "decide":
                key = (e["m"], e["round"])
                decisions.setdefault(key, {})[i] = e["winner"]
    for key, by in decisions.items():
        assert len(by) == N, f"round {key} decided on {sorted(by)} only"
        assert len(set(by.values())) == 1, f"round {key}: workers disagree {by}"
    winners = {m: w for (m, r), by in decisions.items() for w in set(by.values())}
    assert len(winners) == nmods, f"{len(winners)} modules decided, want {nmods}"
    # each module built exactly once, by its winner
    built = [(i, e["m"]) for i, evs in logs.items() for e in evs if e["ev"] == "built"]
    assert len(built) == nmods == len({m for _, m in built}), f"{len(built)} builds, want {nmods} once each"
    for i, m in built:
        assert winners[m] == i, f"{m} built by {i}, winner {winners[m]}"
    # exactly one message per worker per round: own vote (request/giveup) logged once
    for i, evs in logs.items():
        own = [(e["m"], e["round"]) for e in evs if e["ev"] in ("request", "giveup")]
        assert len(own) == len(set(own)), f"worker {i} voted twice in a round"
    # winner = least workload among requests (ties smaller index): recompute from received votes
    for i, evs in logs.items():
        votes = {}
        for e in evs:
            if e["ev"] in ("request", "giveup"):
                votes.setdefault((e["m"], e["round"]), {})[i] = e.get("workload")
            elif e["ev"] == "vote_in":
                votes.setdefault((e["m"], e["round"]), {})[e["from"]] = e.get("workload")
        for e in evs:
            if e["ev"] == "decide":
                v = votes[(e["m"], e["round"])]
                assert len(v) == N, f"worker {i} decided {e['m']} with {len(v)} of {N} votes"
                best = min(((w, j) for j, w in v.items() if w is not None))[1]
                assert e["winner"] == best, f"worker {i}: {e['m']} winner {e['winner']}, rule gives {best} from {v}"
    # running + open <= n on every worker
    for i, evs in logs.items():
        for e in evs:
            e["_me"] = i
    peaks = [slots_never_exceed(evs, n, f"worker {i}") for i, evs in sorted(logs.items())]
    active_peaks = [one_active_request(evs, f"worker {i}") for i, evs in sorted(logs.items())]
    print(f"p4 {d.name}: {nmods} decided identically on all {N} workers, each built once by its winner, "
          f"one vote per worker per round, running+open <= n={n} (peaks {peaks}), "
          f"open requests <= 1 (peaks {active_peaks}), "
          f"builders {sorted(set(winners.values()))}")


if __name__ == "__main__":
    kind, d, nmods, n = sys.argv[1], Path(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
    costs = json.load(open(sys.argv[5])) if len(sys.argv) > 5 else None
    try:
        p4(d, nmods, n, costs) if kind == "p4" else central(kind, d, nmods, n, costs)
    except AssertionError as e:
        print(f"RULE VIOLATED ({kind} {d.name}): {e}")
        sys.exit(1)
