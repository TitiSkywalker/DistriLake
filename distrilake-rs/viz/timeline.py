"""Timeline figure of a DistriLake run (merged trace, `distrilake trace`).

Panels share the x axis:
  1. total progress: modules compiled (cumulative)
  2. cluster load: compiles running on all workers (out of workers x n slots)
  3+. one row per worker: compiles running on it (out of its n slots)

x axis: --x time  -> wall seconds since the run started (logistics only)
        --x instr -> cluster instructions executed by compiles so far (G); each compile's
                     instructions (instr_u + instr_k from perf) are spread evenly over
                     its compile interval.  Needs a run recorded with instruction counts.

usage: timeline.py TRACE.jsonl OUT.png [--x time|instr] [--slots N]
"""
import argparse
import json

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np

SERIES = ["#2a78d6", "#eb6834", "#1baf7a", "#eda100",
          "#e87ba4", "#008300", "#6250d6", "#e34948"]   # reference palette, light mode, fixed order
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
        jobs.append({"m": m, "node": p["node"], "start": s, "end": s + p["build_s"],
                     "instr": (p.get("instr_u") or 0) + (p.get("instr_k") or 0)})
    return nodes, jobs, run


def running(jobs, grid):
    """Number of jobs running at each grid time."""
    starts = np.sort([j["start"] for j in jobs])
    ends = np.sort([j["end"] for j in jobs])
    return np.searchsorted(starts, grid, "right") - np.searchsorted(ends, grid, "right")


def instr_clock(jobs, grid):
    """Cumulative compile instructions (G) executed by each grid time."""
    rate = np.zeros_like(grid)
    for j in jobs:
        a, b = np.searchsorted(grid, [j["start"], j["end"]])
        if b > a:
            rate[a:b] += j["instr"] / 1e9 / (b - a)
        else:
            rate[min(a, len(grid) - 1)] += j["instr"] / 1e9
    return np.cumsum(rate)


def style(ax):
    ax.set_facecolor(SURFACE)
    for side in ("top", "right"):
        ax.spines[side].set_visible(False)
    for side in ("left", "bottom"):
        ax.spines[side].set_color(GRID)
    ax.tick_params(colors=INK2, labelsize=9, length=0)
    ax.grid(axis="y", color=GRID, linewidth=0.8)
    ax.set_axisbelow(True)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("events")
    ap.add_argument("out")
    ap.add_argument("--x", choices=("time", "instr"), default="time")
    ap.add_argument("--slots", type=int, default=None, help="compile slots per worker (default: from the run line)")
    ap.add_argument("--title", default=None)
    a = ap.parse_args()

    nodes, jobs, run = load(a.events)
    if a.slots is None:
        per = (run.get("slots") or {}).values()
        a.slots = max(per) if per else 8
    if a.title is None:
        a.title = (f"DistriLake paradigm {run.get('paradigm', '?')}: {len(jobs):,} modules "
                   f"on {len(nodes)} workers x {a.slots} slots")
    t0 = 0.0
    t1 = max(j["end"] for j in jobs) + 5
    grid = np.linspace(t0, t1, 4000)
    if a.x == "instr":
        if not any(j["instr"] for j in jobs):
            raise SystemExit("this run has no instruction counts (recorded before perf was wired in); "
                             "use --x time")
        x = instr_clock(jobs, grid)
        xlabel = "Compile instructions executed by the cluster (G, user + kernel)"
    else:
        x = grid
        xlabel = "Wall time since the run started (s)"

    done_t = np.sort([j["end"] for j in jobs])
    progress = np.searchsorted(done_t, grid, "right")
    total_running = running(jobs, grid)
    cap = len(nodes) * a.slots

    rows = [2.2, 1.6] + [0.9] * len(nodes)
    fig, axes = plt.subplots(len(rows), 1, figsize=(15, 0.6 + sum(rows) * 1.05), sharex=True,
                             gridspec_kw={"height_ratios": rows, "hspace": 0.35, "top": 0.95})
    fig.patch.set_facecolor(SURFACE)
    for ax in axes:
        style(ax)

    ax = axes[0]
    ax.plot(x, progress, color=NEUTRAL, linewidth=2)
    ax.set_ylim(0, len(jobs) * 1.05)
    ax.set_yticks([0, len(jobs) // 2, len(jobs)])
    ax.set_title("Total progress: modules compiled", loc="left", color=INK, fontsize=12, pad=6)
    for frac in (0.5, 1.0):
        i = int(np.searchsorted(progress, frac * len(jobs)))
        if i < len(x):
            ax.plot([x[i]], [progress[i]], "o", color=NEUTRAL, markersize=6,
                    markeredgecolor=SURFACE, markeredgewidth=2)
            ax.annotate(f"{frac:.0%} at {x[i]:,.0f}", (x[i], progress[i]), xytext=(8, -14),
                        textcoords="offset points", color=INK2, fontsize=9)

    ax = axes[1]
    ax.fill_between(x, total_running, step="post", color=NEUTRAL, alpha=0.35, linewidth=0)
    ax.step(x, total_running, where="post", color=NEUTRAL, linewidth=1.2)
    ax.axhline(cap, color=MUTED, linewidth=1, linestyle=(0, (4, 3)))
    ax.text(x[-1], cap, f" {cap} slots", va="center", ha="left", color=MUTED, fontsize=9)
    ax.set_ylim(0, cap * 1.1)
    ax.set_yticks([0, cap // 2, cap])
    busy = np.trapezoid(total_running, grid) / (cap * (grid[-1] - grid[0]))
    ax.set_title(f"Cluster load: compiles running (mean {busy:.0%} of {cap} slots)",
                 loc="left", color=INK, fontsize=12, pad=6)

    for i, n in enumerate(nodes):
        ax = axes[2 + i]
        mine = [j for j in jobs if j["node"] == n]
        r = running(mine, grid)
        c = SERIES[i % len(SERIES)]
        ax.fill_between(x, r, step="post", color=c, alpha=0.85, linewidth=0)
        ax.axhline(a.slots, color=MUTED, linewidth=1, linestyle=(0, (4, 3)))
        ax.set_ylim(0, a.slots * 1.15)
        ax.set_yticks([0, a.slots])
        util = np.trapezoid(r, grid) / (a.slots * (grid[-1] - grid[0]))
        ax.text(-0.005, 0.5, n, transform=ax.transAxes, ha="right", va="center",
                color=INK, fontsize=11, fontweight="bold")
        ax.text(1.005, 0.5, f"{len(mine)} modules\n{util:.0%} of slot-time", transform=ax.transAxes,
                ha="left", va="center", color=INK2, fontsize=9)
        ax.yaxis.set_label_position("right")
        ax.tick_params(axis="y", pad=28)
    axes[2].set_title(f"Per worker: compiles running (out of {a.slots} slots)",
                      loc="left", color=INK, fontsize=12, pad=6)
    axes[-1].set_xlabel(xlabel, color=INK2, fontsize=10)
    axes[-1].set_xlim(x[0], x[-1])

    fig.suptitle(a.title, x=0.06, y=0.995, ha="left", color=INK, fontsize=15, fontweight="bold")
    fig.savefig(a.out, dpi=130, facecolor=SURFACE, bbox_inches="tight")
    print(a.out)


if __name__ == "__main__":
    main()
