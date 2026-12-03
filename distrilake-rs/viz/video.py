"""Render a DistriLake run (merged trace, `distrilake trace`) as an MP4.

Per worker: its n compile slots (lit while compiling) and its Lake cache, drawn as a
fixed-size area that fills pixel by pixel in arrival order. One pixel is the same number
of bytes everywhere, so a chunk's area is its artifact's real size. A chunk is coloured
by the worker that compiled it, so own work vs fetched work is visible. Uploads fly
worker -> store, downloads store -> worker, as squares of the same byte scale.
Every event sits at its logged time; flights take FLIGHT build-seconds on screen
(the real transfers took milliseconds and would be invisible).

Transfers are drawn worker -> store -> worker. Paradigms 1-3: the store is the manager. Paradigm 4
has no store; there the square stands for the network between peers.

usage: video.py TRACE.jsonl OUT.mp4 [--speed 10] [--fps 30] [--start 0]
"""

import argparse
import json
import math
import subprocess
from pathlib import Path

import imageio_ffmpeg
import matplotlib
import numpy as np
from PIL import Image, ImageDraw, ImageFont

W, H = 1920, 1080
SURFACE = (26, 26, 25)
PANEL = (36, 36, 34)
INK = (240, 239, 236)
INK2 = (195, 194, 183)
MUTED = (120, 119, 112)
# reference palette, dark-mode categorical steps, fixed order (slot k = worker n{k+1})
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
FLIGHT = 3.0  # build-seconds a transfer is drawn in flight

CACHE_X, CACHE_W, CACHE_H = 330, 1130, 76
ROW_Y0, ROW_DY = 178, 104
STORE_X, STORE_Y, STORE_W = 1580, 300, 300


def rgb(h):
    return tuple(int(h[i : i + 2], 16) for i in (1, 3, 5))


def font(size, bold=False):
    name = "DejaVuSans-Bold.ttf" if bold else "DejaVuSans.ttf"
    return ImageFont.truetype(
        str(Path(matplotlib.get_data_path()) / "fonts/ttf" / name), size
    )


CELL = 2  # px per cell side; every chunk is its compiling worker's exact colour


class Area:
    """A byte-proportional fill area made of CELLxCELL cells, filled column-major in
    arrival order; a chunk is a contiguous run of ceil(bytes / bpc) cells."""

    def __init__(self, x, y, w, h, bpc):
        self.x, self.y, self.w, self.h, self.bpc = x, y, w, h, bpc
        self.rows = h // CELL
        self.img = np.zeros((h, w, 3), np.uint8)
        self.img[:] = PANEL
        self.filled = 0
        self.bytes = 0

    def add(self, nbytes, color):
        n = cells(nbytes, self.bpc)
        c = np.array(color, np.uint8)
        cap = self.rows * (self.w // CELL)
        for i in range(self.filled, min(self.filled + n, cap)):
            r, col = i % self.rows, i // self.rows
            self.img[r * CELL : r * CELL + CELL, col * CELL : col * CELL + CELL] = c
        self.filled += n
        self.bytes += nbytes


def cells(nbytes, bpc):
    return max(1, math.ceil(nbytes / bpc))


def load(path):
    ev = [json.loads(line) for line in open(path)]
    run = next((e for e in ev if e["ev"] == "run"), {})
    claim = {e["m"]: e for e in ev if e["ev"] == "claim"}
    put = {e["m"]: e for e in ev if e["ev"] == "put"}
    gets = [e for e in ev if e["ev"] == "get"]
    # the run line lists every worker, including one that compiled nothing
    listed = run.get("nodes") or [e["node"] for e in claim.values()] + [g["node"] for g in gets]
    nodes = sorted(set(listed), key=lambda n: int(n[1:]))
    return nodes, claim, put, gets, run


def slots_for(claim, put, nodes, nslots):
    """Give each compile (claim..put) the lowest free slot on its node."""
    busy = {n: [] for n in nodes}  # node -> list of (start, end, slot)
    free_at = {n: [0.0] * nslots for n in nodes}
    for m in sorted(put, key=lambda m: claim[m]["t"]):
        n, s, e = claim[m]["node"], claim[m]["t"], put[m]["t"]
        k = min(range(nslots), key=lambda i: (free_at[n][i] > s, free_at[n][i]))
        free_at[n][k] = e
        busy[n].append((s, e, k))
    return busy


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("events")
    ap.add_argument("out")
    ap.add_argument(
        "--speed", type=float, default=10.0, help="build-seconds per video-second"
    )
    ap.add_argument("--fps", type=int, default=30)
    ap.add_argument("--start", type=float, default=0.0)
    ap.add_argument("--title", default=None)
    a = ap.parse_args()

    nodes, claim, put, gets, run = load(a.events)
    nslots = max((run.get("slots") or {"": 8}).values())
    if a.title is None:
        a.title = (f"DistriLake paradigm {run.get('paradigm', '?')}: {len(put):,} modules "
                   f"on {len(nodes)} workers x {nslots} slots")
    colors = {n: rgb(SERIES[i % len(SERIES)]) for i, n in enumerate(nodes)}
    total_bytes = sum(e["bytes"] for e in put.values())
    total_mods = len(put)
    # bytes per cell: the largest value at which every worker's full cache still fits
    capacity = (CACHE_H // CELL) * (CACHE_W // CELL)
    bpp = total_bytes / capacity
    while sum(cells(p["bytes"], bpp) for p in put.values()) > capacity:
        bpp *= 1.01
    store_cols = STORE_W // CELL
    store_h = CELL * math.ceil(
        sum(cells(p["bytes"], bpp) for p in put.values()) / store_cols
    )
    caches = {
        n: Area(CACHE_X, ROW_Y0 + i * ROW_DY + 18, CACHE_W, CACHE_H, bpp)
        for i, n in enumerate(nodes)
    }
    store = Area(STORE_X, STORE_Y, STORE_W, store_h, bpp)
    store.rows = store_h // CELL
    busy = slots_for(claim, put, nodes, nslots)
    end_t = max([e["t"] for e in put.values()] + [e["t"] for e in gets]) + FLIGHT + 2

    # arrivals into an area: (time, area, bytes, colour); flights: (t0, t1, from, to, bytes, colour)
    arrivals, flights = [], []
    row_mid = {n: ROW_Y0 + i * ROW_DY + 18 + CACHE_H // 2 for i, n in enumerate(nodes)}
    out_pt = {n: (CACHE_X + CACHE_W + 12, row_mid[n]) for n in nodes}
    store_pt = (STORE_X - 10, STORE_Y + store_h // 2)
    for m, p in put.items():
        n, c = p["node"], colors[p["node"]]
        arrivals.append((p["t"] - FLIGHT, caches[n], p["bytes"], c))  # compile finished
        arrivals.append((p["t"], store, p["bytes"], c))
        flights.append((p["t"] - FLIGHT, p["t"], out_pt[n], store_pt, p["bytes"], c))
    for g in gets:
        c = colors[put[g["m"]]["node"]]
        arrivals.append((g["t"] + FLIGHT, caches[g["node"]], g["bytes"], c))
        flights.append(
            (g["t"], g["t"] + FLIGHT, store_pt, out_pt[g["node"]], g["bytes"], c)
        )
    arrivals.sort(key=lambda x: x[0])
    built_at = sorted(p["t"] for p in put.values())
    stats = {n: {"built": 0, "fetched": 0} for n in nodes}
    events_for_stats = sorted(
        [(p["t"] - FLIGHT, p["node"], "built") for p in put.values()]
        + [(g["t"] + FLIGHT, g["node"], "fetched") for g in gets]
    )

    f_title, f_big, f_mid, f_small = font(34, True), font(26, True), font(20), font(16)
    ffmpeg = subprocess.Popen(
        [
            imageio_ffmpeg.get_ffmpeg_exe(),
            "-y",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-s",
            f"{W}x{H}",
            "-r",
            str(a.fps),
            "-i",
            "-",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-crf",
            "20",
            "-preset",
            "medium",
            a.out,
        ],
        stdin=subprocess.PIPE,
    )

    ai = si = 0
    frames = int((end_t - a.start) * a.fps / a.speed)
    for f in range(frames + a.fps * 2):
        t = min(a.start + f * a.speed / a.fps, end_t)
        while ai < len(arrivals) and arrivals[ai][0] <= t:
            _, area, b, c = arrivals[ai]
            area.add(b, c)
            ai += 1
        while si < len(events_for_stats) and events_for_stats[si][0] <= t:
            stats[events_for_stats[si][1]][events_for_stats[si][2]] += 1
            si += 1

        frame = np.zeros((H, W, 3), np.uint8)
        frame[:] = SURFACE
        for area in [*caches.values(), store]:
            frame[area.y : area.y + area.h, area.x : area.x + area.w] = area.img
        im = Image.fromarray(frame)
        d = ImageDraw.Draw(im)

        # header + progress
        d.text((40, 24), a.title, font=f_title, fill=INK)
        done = sum(1 for x in built_at if x <= t)
        frac = done / total_mods
        d.rounded_rectangle((CACHE_X, 92, CACHE_X + CACHE_W, 124), 4, fill=PANEL)
        if frac > 0:
            d.rounded_rectangle(
                (CACHE_X, 92, CACHE_X + max(8, int(CACHE_W * frac)), 124), 4, fill=INK2
            )
        d.text((40, 90), "Compiled", font=f_big, fill=INK)
        d.text(
            (CACHE_X + CACHE_W + 16, 92),
            f"{done:,} / {total_mods:,}  ({frac:.0%})",
            font=f_big,
            fill=INK,
        )
        d.text((40, 132), f"t = {t:6.1f} s wall", font=f_mid, fill=INK2)
        d.text(
            (CACHE_X, 132),
            "Each worker's Lake cache (area = bytes; colour = worker that compiled the chunk)",
            font=f_small,
            fill=MUTED,
        )

        # worker rows
        for i, n in enumerate(nodes):
            y = ROW_Y0 + i * ROW_DY
            c = colors[n]
            d.rounded_rectangle((40, y + 18, 64, y + 42), 4, fill=c)  # identity swatch
            d.text((72, y + 14), n, font=f_big, fill=INK)
            running = {k for s, e, k in busy[n] if s <= t < e}
            pitch = min(34, 272 // max(1, nslots))
            for k in range(nslots):
                x0 = 40 + k * pitch  # one row of n compile slots under the name
                y0 = y + 56
                d.rounded_rectangle(
                    (x0, y0, x0 + pitch - 6, y0 + 28), 4, fill=c if k in running else PANEL
                )
            st = stats[n]
            d.text(
                (CACHE_X, y),
                f"{caches[n].bytes / 1e9:4.2f} GB   built {st['built']:,}   "
                f"fetched {st['fetched']:,}",
                font=f_small,
                fill=INK2,
            )

        # store
        d.text((STORE_X, STORE_Y - 70), "Store", font=f_big, fill=INK)
        d.text(
            (STORE_X, STORE_Y - 34),
            f"{store.bytes / 1e9:4.2f} GB  ·  {done:,} artifacts",
            font=f_small,
            fill=INK2,
        )

        # flights
        for t0, t1, (x0, y0), (x1, y1), b, c in flights:
            if t0 <= t < t1:
                u = (t - t0) / (t1 - t0)
                u = u * u * (3 - 2 * u)
                side = max(3.0, CELL * math.sqrt(b / bpp))
                x, yy = x0 + (x1 - x0) * u, y0 + (y1 - y0) * u
                d.rectangle(
                    (x - side / 2, yy - side / 2, x + side / 2, yy + side / 2),
                    fill=c,
                    outline=SURFACE,
                )

        d.text(
            (40, H - 44),
            f"Area: one {CELL}px cell = {bpp / 1e3:.0f} KB (an artifact takes at least one cell).  Events at their logged times; video runs {a.speed:g}x; "
            f"in-flight squares are drawn for {FLIGHT:g} s (real transfers took milliseconds).  "
            f"Before t = {a.start:g} s Lake was loading the workspace.",
            font=f_small,
            fill=MUTED,
        )
        ffmpeg.stdin.write(im.tobytes())
    ffmpeg.stdin.close()
    ffmpeg.wait()
    print(
        f"{a.out}: {frames + a.fps * 2} frames, {total_bytes / 1e9:.2f} GB, {len(gets)} downloads"
    )


if __name__ == "__main__":
    main()
