"""Check a finished P2P run against the rules of theory/protocol.md from its event logs.

usage: check_rules.py RUNDIR NMODS N     (n<i>.jsonl only)
"""
import glob
import json
import sys
from pathlib import Path


def events(path):
    return [json.loads(line) for line in open(path)]


def slots_never_exceed(evs, n, who):
    """running jobs + open requests <= n at every point of a peer's log."""
    open_, running, peak = set(), set(), 0
    for e in evs:
        ev, m = e["ev"], e.get("m")
        if ev == "request":
            open_.add(m)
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
    """A peer has at most one open request (its own request in a round)."""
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


def p2p(d, nmods, n):
    logs = {int(Path(p).stem[1:]): events(p) for p in glob.glob(str(d / "n*.jsonl"))}
    N = len(logs)
    # every peer decided every round the same way
    decisions = {}
    for i, evs in logs.items():
        for e in evs:
            if e["ev"] == "decide":
                key = (e["m"], e["round"])
                decisions.setdefault(key, {})[i] = e["winner"]
    for key, by in decisions.items():
        assert len(by) == N, f"round {key} decided on {sorted(by)} only"
        assert len(set(by.values())) == 1, f"round {key}: peers disagree {by}"
    winners = {m: w for (m, r), by in decisions.items() for w in set(by.values())}
    assert len(winners) == nmods, f"{len(winners)} modules decided, want {nmods}"
    # each module built exactly once, by its winner
    built = [(i, e["m"]) for i, evs in logs.items() for e in evs if e["ev"] == "built"]
    assert len(built) == nmods == len({m for _, m in built}), f"{len(built)} builds, want {nmods} once each"
    for i, m in built:
        assert winners[m] == i, f"{m} built by {i}, winner {winners[m]}"
    # exactly one message per peer per round: own vote (request/giveup) logged once
    for i, evs in logs.items():
        own = [(e["m"], e["round"]) for e in evs if e["ev"] in ("request", "giveup")]
        assert len(own) == len(set(own)), f"peer {i} voted twice in a round"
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
                assert len(v) == N, f"peer {i} decided {e['m']} with {len(v)} of {N} votes"
                best = min(((w, j) for j, w in v.items() if w is not None))[1]
                assert e["winner"] == best, f"peer {i}: {e['m']} winner {e['winner']}, rule gives {best} from {v}"
    # running + open <= n, and at most one open request on every peer
    for i, evs in logs.items():
        for e in evs:
            e["_me"] = i
    peaks = [slots_never_exceed(evs, n, f"peer {i}") for i, evs in sorted(logs.items())]
    active_peaks = [one_active_request(evs, f"peer {i}") for i, evs in sorted(logs.items())]
    print(f"p2p {d.name}: {nmods} decided identically on all {N} peers, each built once by its winner, "
          f"one vote per peer per round, running+open <= n={n} (peaks {peaks}), "
          f"open requests <= 1 (peaks {active_peaks}), builders {sorted(set(winners.values()))}")


if __name__ == "__main__":
    d, nmods, n = Path(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
    try:
        p2p(d, nmods, n)
    except AssertionError as e:
        print(f"RULE VIOLATED ({d.name}): {e}")
        sys.exit(1)
