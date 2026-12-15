"""Animate a run on the project's dependency topology.

Each module is one dot: x is its dependency depth (longest import chain, so a module sits one
column right of its deepest dependency) and y is its order within that layer after barycentre
untangling, the layout Treant's topology map uses. A dot is light grey while pending, dark
while its compile runs and for `--flash` build-seconds after it finishes, then the colour of
the node that built it. Edges are the imports; they are drawn once, faintly, and never move.

usage: topology.py TRACE.jsonl DAG.json OUT.mp4 [--speed 10] [--fps 30] [--flash 6] [--start 0]
"""

import argparse
import heapq
import json
import math
import subprocess
from collections import defaultdict, deque
from pathlib import Path

import imageio_ffmpeg
import matplotlib
import numpy as np
from PIL import Image, ImageDraw, ImageFont

W, H = 1920, 1080
SURFACE = (252, 252, 251)
PANEL = (233, 232, 227)
INK = (11, 11, 11)
INK2 = (82, 81, 78)
MUTED = (138, 137, 132)
PENDING = (198, 197, 191)
EDGE = (224, 223, 218)
SERIES = [
    "#3987e5",
    "#d95926",
    "#199e70",
    "#c98500",
    "#d55181",
    "#0ca30c",
    "#9085e9",
    "#e66767",
]

LEFT, RIGHT = 70, 1850
TOP, BOTTOM = 170, 985


def rgb(h):
    return tuple(int(h[i : i + 2], 16) for i in (1, 3, 5))


def font(size, bold=False):
    name = "DejaVuSans-Bold.ttf" if bold else "DejaVuSans.ttf"
    return ImageFont.truetype(
        str(Path(matplotlib.get_data_path()) / "fonts/ttf" / name), size
    )


def deps_of(d):
    """A module's imports: a list, or the DAG.json form {"deps": ["A"]}."""
    if isinstance(d, dict):
        return d.get("deps", [])
    return d


def load(path):
    ev = [json.loads(line) for line in open(path)]
    run = next((e for e in ev if e["ev"] == "run"), {})
    claim = {e["m"]: e for e in ev if e["ev"] == "claim"}
    put = {e["m"]: e for e in ev if e["ev"] == "put"}
    return run, claim, put


def layout(deps, kids, mods):
    """Depth by longest import chain, then barycentre-ordered rows (as Treant does)."""
    indeg = {m: len(deps[m]) for m in mods}
    queue = deque(sorted(m for m in mods if indeg[m] == 0))
    depth = {}
    while queue:
        m = queue.popleft()
        depth[m] = 1 + max((depth[x] for x in deps[m]), default=0)
        for k in sorted(kids[m]):
            indeg[k] -= 1
            if indeg[k] == 0:
                queue.append(k)
    if len(depth) != len(mods):
        raise SystemExit("the import graph has a cycle")

    by_depth = defaultdict(list)
    for m in mods:
        by_depth[depth[m]].append(m)
    for d in by_depth:
        by_depth[d].sort()
    widest = max(len(v) for v in by_depth.values())
    slot = (BOTTOM - TOP) / max(1, widest - 1)
    y = {}

    def place(level):
        n = len(level)
        for i, m in enumerate(level):
            y[m] = (TOP + BOTTOM) / 2 + (i - (n - 1) / 2) * slot

    for d in sorted(by_depth):
        place(by_depth[d])
    for _ in range(4):
        for d in sorted(by_depth):  # dependencies sit in earlier layers
            lvl = by_depth[d]
            lvl.sort(
                key=lambda m: (
                    sum(y[x] for x in deps[m]) / len(deps[m]) if deps[m] else y[m],
                    m,
                )
            )
            place(lvl)
        for d in sorted(by_depth, reverse=True):  # then importers, in later layers
            lvl = by_depth[d]
            lvl.sort(
                key=lambda m: (
                    sum(y[x] for x in kids[m]) / len(kids[m]) if kids[m] else y[m],
                    m,
                )
            )
            place(lvl)
    maxd = max(depth.values())
    px = (
        lambda d: LEFT + (d - 1) / (maxd - 1) * (RIGHT - LEFT)
        if maxd > 1
        else (LEFT + RIGHT) / 2
    )
    return {m: (px(depth[m]), y[m]) for m in mods}


def dot(img, x, y, r, color):
    """A square of side 2r+1 at (x, y) on the frame array."""
    x, y = int(round(x)), int(round(y))
    img[max(0, y - r) : y + r + 1, max(0, x - r) : x + r + 1] = color


def clear(img, x, y, r):
    x, y = int(round(x)), int(round(y))
    img[max(0, y - r) : y + r + 1, max(0, x - r) : x + r + 1] = SURFACE


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("events")
    ap.add_argument("dag")
    ap.add_argument("out")
    ap.add_argument("--speed", type=float, default=10.0)
    ap.add_argument("--fps", type=int, default=30)
    ap.add_argument("--flash", type=float, default=6.0, help="build-seconds a fresh dot stays white")
    ap.add_argument("--start", type=float, default=0.0)
    ap.add_argument("--title", default=None)
    a = ap.parse_args()

    run, claim, put = load(a.events)
    raw = json.load(open(a.dag))
    deps = {m: [d for d in deps_of(v) if isinstance(d, str)] for m, v in raw.items()}
    mods = sorted(deps)
    missing = [m for m in put if m not in deps]
    if missing:
        raise SystemExit(f"{a.dag} has no entry for {len(missing)} built modules, e.g. {missing[0]}")
    kids = defaultdict(list)
    for m, ds in deps.items():
        for d in ds:
            kids[d].append(m)

    pos = layout(deps, kids, mods)
    nodes = sorted(put, key=lambda m: put[m]["t"])
    names = sorted({put[m]["node"] for m in put}, key=lambda n: int(n[1:]))
    colors = {n: rgb(SERIES[i % len(SERIES)]) for i, n in enumerate(names)}
    total = len(nodes)
    end_t = max(p["t"] for p in put.values()) + 2
    when = "simulated" if run.get("simulated") else "wall"
    if a.title is None:
        a.title = (
            f"DistriLake protocol {run.get('protocol', '?')} topology: "
            f"{total:,} modules, {len(names)} nodes"
        )

    # the DAG: drawn once, faint
    base = Image.new("RGB", (W, H), SURFACE)
    d = ImageDraw.Draw(base)
    for m in mods:
        x1, y1 = pos[m]
        for dep in deps[m]:
            if dep in pos:
                x0, y0 = pos[dep]
                d.line((x0, y0, x1, y1), fill=EDGE, width=1)
    img = np.array(base)

    # every module starts pending
    for m in mods:
        dot(img, *pos[m], 2, PENDING)

    # state changes: claim -> compiling, put -> built (white, then the builder's colour)
    claims = sorted((c["t"], m) for m, c in claim.items() if m in pos)
    builds = sorted((p["t"], m) for m, p in put.items() if m in pos)
    done = {m: colors[put[m]["node"]] for m in put}

    f_title, f_big, f_mid, f_small = font(34, True), font(26, True), font(20), font(16)
    ffmpeg = subprocess.Popen(
        [
            imageio_ffmpeg.get_ffmpeg_exe(), "-y", "-loglevel", "error",
            "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", f"{W}x{H}",
            "-r", str(a.fps), "-i", "-", "-c:v", "libx264", "-pix_fmt", "yuv420p",
            "-crf", "20", "-preset", "medium", a.out,
        ],
        stdin=subprocess.PIPE,
    )

    ci = bi = 0
    recent = []  # heap of (revert_at, module)
    frames = int((end_t - a.start) * a.fps / a.speed)
    for f in range(frames + a.fps * 2):
        t = min(a.start + f * a.speed / a.fps, end_t)
        while ci < len(claims) and claims[ci][0] <= t:
            m = claims[ci][1]
            dot(img, *pos[m], 3, INK)
            ci += 1
        while bi < len(builds) and builds[bi][0] <= t:
            m = builds[bi][1]
            dot(img, *pos[m], 4, INK)
            heapq.heappush(recent, (builds[bi][0] + a.flash, m))
            bi += 1
        while recent and recent[0][0] <= t:
            _, m = heapq.heappop(recent)
            clear(img, *pos[m], 4)
            dot(img, *pos[m], 2, done[m])

        frame = img.copy()
        im = Image.fromarray(frame)
        d = ImageDraw.Draw(im)
        d.text((40, 24), a.title, font=f_title, fill=INK)
        d.text((40, 90), "Compiled", font=f_big, fill=INK)
        d.rounded_rectangle((330, 92, 1460, 124), 4, fill=PANEL)
        frac = bi / total
        if frac > 0:
            d.rounded_rectangle((330, 92, 330 + max(8, int(1130 * frac)), 124), 4, fill=INK2)
        d.text((1476, 92), f"{bi:,} / {total:,}  ({frac:.0%})", font=f_big, fill=INK)
        d.text((40, 132), f"t = {t:6.1f} s {when}", font=f_mid, fill=INK2)
        d.text(
            (330, 132),
            "x = dependency depth (longest import chain); y = barycentre order within the layer",
            font=f_small,
            fill=MUTED,
        )
        d.text(
            (40, H - 44),
            "One dot per module: light grey pending, dark active, then its builder's colour. "
            "Edges are imports, drawn from dependencies to importers.",
            font=f_small,
            fill=MUTED,
        )
        ffmpeg.stdin.write(im.tobytes())
    ffmpeg.stdin.close()
    ffmpeg.wait()
    print(f"{a.out}: {frames + a.fps * 2} frames, {total} modules, {len(names)} nodes")


if __name__ == "__main__":
    main()
