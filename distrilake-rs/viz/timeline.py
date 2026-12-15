"""Timeline figure of a DistriLake run (merged trace, `distrilake trace`).

Panels share the x axis (wall seconds since the run started):
  1. total progress: modules compiled (cumulative)
  2. cluster load: compiles running on all workers (out of workers x n slots)
  3+. one row per worker: compiles running on it (out of its n slots)

usage: timeline.py TRACE.jsonl OUT.png [--slots N] [--title T]
"""
import argparse
import json

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np

SERIES = [
    "#4477aa", "#ee6677", "#228833", "#ccbb44",
    "#66ccee", "#aa3377", "#bbbbbb", "#332288",
    "#88ccee", "#44aa99", "#117733", "#999933",
    "#ddcc77", "#cc6677", "#882255", "#aa4499",
]  # Tol bright and muted, 16 colors ordered for contrast between adjacent nodes
INK, INK2, MUTED, GRID, SURFACE = "#0b0b0b", "#52514e", "#8a8984", "#e4e3df", "#fcfcfb"
NEUTRAL = "#52514e"


def load(path):
    ev = [json.loads(line) for line in open(path)]
    run = next((e for e in ev if e["ev"] == "run"), {})
    claim = {e["m"]: e for e in ev if e["ev"] == "claim"}
    put = {e["m"]: e for e in ev if e["ev"] == "put"}
    # the run line lists every worker, including one that compiled nothing
    listed = run.get("nodes") or [p["node"] for p in put.values()]
    nodes = sorted(set(listed), key=lambda n: int(n[1:]))
    # compile interval: claimed (slot held) .. claim + measured compile seconds
    jobs = []
    for m, p in put.items():
        s = claim[m]["t"]
        jobs.append({"m": m, "node": p["node"], "start": s, "end": s + p["build_s"]})
    return nodes, jobs, run


def running(jobs, grid):
    """Number of jobs running at each grid time."""
    starts = np.sort([j["start"] for j in jobs])
    ends = np.sort([j["end"] for j in jobs])
    return np.searchsorted(starts, grid, "right") - np.searchsorted(ends, grid, "right")


def style(ax):
    ax.set_facecolor(SURFACE)
    for side in ("top", "right"):
        ax.spines[side].set_visible(False)
    for side in ("left", "bottom"):
        ax.spines[side].set_color(GRID)
    ax.tick_params(colors=INK2, labelsize=9, length=0)
    ax.grid(axis="y", color=GRID, linewidth=0.8)
    ax.set_axisbelow(True)


def section(ax, text):
    """A section title aligned with the axes' left edge (set_title drifts with the layout)."""
    ax.text(0.0, 1.04, text, transform=ax.transAxes, ha="left", va="bottom",
            color=INK, fontsize=12)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("events")
    ap.add_argument("out")
    ap.add_argument("--slots", type=int, default=None,
                    help="compile slots per worker (default: from the run line)")
    ap.add_argument("--title", default=None)
    a = ap.parse_args()

    nodes, jobs, run = load(a.events)
    if a.slots is None:
        per = (run.get("slots") or {}).values()
        a.slots = max(per) if per else 8
    if a.title is None:
        role = "peers" if run.get("protocol") in (4, "p2p") else "workers"
        a.title = (f"DistriLake protocol {run.get('protocol', '?')}: {len(jobs):,} modules "
                   f"on {len(nodes)} {role} x {a.slots} slots")

    t1 = max(j["end"] for j in jobs) + 5
    x = np.linspace(0.0, t1, 4000)
    done_t = np.sort([j["end"] for j in jobs])
    progress = np.searchsorted(done_t, x, "right")
    total_running = running(jobs, x)
    cap = len(nodes) * a.slots

    rows = [2.0, 1.4] + [0.75] * len(nodes)
    fig, axes = plt.subplots(
        len(rows), 1, figsize=(15, 0.8 + sum(rows) * 0.95), sharex=True,
        gridspec_kw={"height_ratios": rows, "hspace": 0.6,
                     "left": 0.075, "right": 0.92, "top": 0.90, "bottom": 0.07},
    )
    fig.patch.set_facecolor(SURFACE)
    for ax in axes:
        style(ax)

    # 1. progress
    ax = axes[0]
    ax.plot(x, progress, color=NEUTRAL, linewidth=2)
    ax.set_ylim(0, len(jobs) * 1.05)
    ax.set_yticks([0, len(jobs) // 2, len(jobs)])
    section(ax, "Modules compiled")
    for frac in (0.5, 1.0):
        i = int(np.searchsorted(progress, frac * len(jobs)))
        if i < len(x):
            ax.plot([x[i]], [progress[i]], "o", color=NEUTRAL, markersize=6,
                    markeredgecolor=SURFACE, markeredgewidth=2)
            ax.annotate(f"{frac:.0%} at {x[i]:,.0f} s", (x[i], progress[i]), xytext=(8, -14),
                        textcoords="offset points", color=INK2, fontsize=9)

    # 2. cluster load
    ax = axes[1]
    ax.fill_between(x, total_running, step="post", color=NEUTRAL, alpha=0.35, linewidth=0)
    ax.step(x, total_running, where="post", color=NEUTRAL, linewidth=1.2)
    ax.axhline(cap, color=MUTED, linewidth=1, linestyle=(0, (4, 3)))
    ax.text(x[-1], cap, f" {cap} slots", va="center", ha="left", color=MUTED, fontsize=9)
    ax.set_ylim(0, cap * 1.1)
    ax.set_yticks([0, cap // 2, cap])
    busy = np.trapezoid(total_running, x) / (cap * (x[-1] - x[0]))
    section(ax, f"Cluster load: compiles running (mean {busy:.0%} of {cap} slots)")

    # 3. one row per worker, sharing the same y scale: the axis is drawn once, on the left
    for i, n in enumerate(nodes):
        ax = axes[2 + i]
        mine = [j for j in jobs if j["node"] == n]
        r = running(mine, x)
        c = SERIES[i % len(SERIES)]
        ax.fill_between(x, r, step="post", color=c, alpha=0.85, linewidth=0)
        ax.axhline(a.slots, color=MUTED, linewidth=0.8, linestyle=(0, (4, 3)))
        ax.set_ylim(0, a.slots * 1.05)
        ax.set_yticks([])
        ax.grid(False)
        for side in ("left", "right", "top"):
            ax.spines[side].set_visible(False)
        util = np.trapezoid(r, x) / (a.slots * (x[-1] - x[0]))
        ax.text(-0.01, 0.5, n, transform=ax.transAxes, ha="right", va="center",
                color=INK, fontsize=11, fontweight="bold")
        ax.text(1.01, 0.5, f"{len(mine):,} modules  ·  {util:.0%} of slot-time",
                transform=ax.transAxes, ha="left", va="center", color=INK2, fontsize=9)
    section(axes[2], f"Per worker: compiles running (0 to {a.slots} slots each)")

    axes[-1].set_xlabel("Wall time since the run started (s)", color=INK2, fontsize=10)
    axes[-1].set_xlim(x[0], x[-1])

    left = axes[0].get_position().x0
    fig.text(left, 0.955, a.title, ha="left", va="bottom",
             color=INK, fontsize=15, fontweight="bold")
    fig.savefig(a.out, dpi=130, facecolor=SURFACE, bbox_inches="tight")
    print(a.out)


if __name__ == "__main__":
    main()
