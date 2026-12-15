"""Render a DistriLake run (merged trace, `distrilake trace`) as an MP4.

Per worker: its n compile slots (lit while compiling) and its Lake cache, drawn as a
fixed-size area that fills pixel by pixel in arrival order. One pixel is the same number
of bytes everywhere, so a chunk's area is its artifact's real size. A chunk is coloured
by the worker that compiled it, so own work vs fetched work is visible. Uploads fly
worker -> store, downloads store -> worker, as squares of the same byte scale.
Every event sits at its logged time; flights take FLIGHT build-seconds on screen
(the real transfers took milliseconds and would be invisible).

Centralized historical traces have a store (the manager): flights are drawn
worker -> store -> worker. The P2P protocol has no store: a builder broadcasts each bundle
directly, so those flights run builder -> peer network -> receiver and the store panel
becomes the peer network. A zero-byte
transfer is a supernode notice (the bytes are already on a shared disk): nothing moves and it is
counted separately.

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
NET_X = 1700  # the vertical bus every peer-to-peer flight passes through


def rgb(h):
    return tuple(int(h[i : i + 2], 16) for i in (1, 3, 5))


def font(size, bold=False):
    name = "DejaVuSans-Bold.ttf" if bold else "DejaVuSans.ttf"
    return ImageFont.truetype(
        str(Path(matplotlib.get_data_path()) / "fonts/ttf" / name), size
    )


CELL = 2  # px per cell side; every chunk is its compiling worker's exact colour


class Area:
    """A fill area made of cell x cell squares, filled column-major in arrival order. The area
    is proportional to the run: bytes when the trace has sizes (`bpc` bytes per cell), otherwise
    artifact count (`units` cells per artifact, chosen so a full cache fills the whole area)."""

    def __init__(self, x, y, w, h, bpc, cell=CELL, units=1.0):
        self.x, self.y, self.w, self.h, self.bpc = x, y, w, h, bpc
        self.cell = cell
        self.units = units  # cells per artifact when the trace has no sizes
        self.rows = h // cell
        self.img = np.zeros((h, w, 3), np.uint8)
        self.img[:] = PANEL
        self.filled = 0  # cells drawn
        self.exact = 0.0  # cells owed, kept fractional so a count-based fill ends exactly full
        self.items = 0  # artifacts received
        self.bytes = 0

    def add(self, amount, color):
        # `amount` is bytes when bpc > 0, or 1 per artifact when the run has no sizes
        if self.bpc > 0:
            self.exact += amount / self.bpc
        else:
            self.exact += self.units * amount
            self.items += 1
        n = int(self.exact + 1e-9)
        if n <= self.filled:
            return
        c = np.array(color, np.uint8)
        cap = self.rows * (self.w // self.cell)
        for i in range(self.filled, min(n, cap)):
            r, col = i % self.rows, i // self.rows
            x, y = col * self.cell, r * self.cell
            self.img[y : y + self.cell, x : x + self.cell] = c
        self.filled = min(n, cap)
        self.bytes += amount if self.bpc > 0 else 0


def polyline_upto(path, u):
    """The points of `path` from its start to fraction `u`, for drawing the trail."""
    lens = [math.dist(a, b) for a, b in zip(path, path[1:])]
    total = sum(lens)
    if total == 0.0:
        return list(path[:1])
    left = u * total
    pts = [path[0]]
    for a, b, d in zip(path, path[1:], lens):
        if left >= d:
            pts.append(b)
            left -= d
        else:
            f = left / d if d else 0.0
            pts.append((a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f))
            break
    return pts


def dim(c, f=0.55):
    """A colour faded towards the surface, for the trail behind a flight."""
    return tuple(int(v * f + SURFACE[i] * (1 - f)) for i, v in enumerate(c))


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
    p2p = run.get("protocol") in (4, "p2p")
    nslots = max((run.get("slots") or {"": 8}).values())
    if a.title is None:
        role = "peers" if p2p else "workers"
        a.title = (f"DistriLake protocol {run.get('protocol', '?')}: {len(put):,} modules "
                   f"on {len(nodes)} {role} x {nslots} slots")
    colors = {n: rgb(SERIES[i % len(SERIES)]) for i, n in enumerate(nodes)}
    total_bytes = sum(e["bytes"] for e in put.values())
    total_mods = len(put)
    # A run without sizes (a simulated trace) is drawn by count: one cell per artifact, and a
    # finer cell so the whole project still fits in one cache row.
    cell = CELL if total_bytes > 0 else 1
    capacity = (CACHE_H // cell) * (CACHE_W // cell)
    # bytes per cell: a node that ends with every module fills its whole area exactly
    # (a small artifact contributes a fraction of a cell, as in a proportional area plot)
    bpp = total_bytes / capacity if total_bytes > 0 else 0.0
    # count mode: a node that ends with every module must fill its whole area
    cache_units = capacity / total_mods if total_mods else 1.0
    store_cols = STORE_W // cell
    store_h = cell * math.ceil(total_mods / store_cols)
    store_capacity = (store_h // cell) * store_cols
    store_units = store_capacity / total_mods if total_mods else 1.0
    caches = {
        n: Area(CACHE_X, ROW_Y0 + i * ROW_DY + 18, CACHE_W, CACHE_H, bpp, cell, cache_units)
        for i, n in enumerate(nodes)
    }
    # centralized historical traces have a store (the manager); P2P has none
    store = (
        None
        if p2p
        else Area(STORE_X, STORE_Y, STORE_W, store_h, bpp, cell, store_units)
    )
    if store is not None:
        store.rows = store_h // cell
    busy = slots_for(claim, put, nodes, nslots)
    end_t = max([e["t"] for e in put.values()] + [e["t"] for e in gets]) + FLIGHT + 2

    # arrivals into an area: (time, area, bytes, colour); flights: (t0, t1, path, bytes, colour)
    arrivals, flights, notices = [], [], []
    row_mid = {n: ROW_Y0 + i * ROW_DY + 18 + CACHE_H // 2 for i, n in enumerate(nodes)}
    out_pt = {n: (CACHE_X + CACHE_W + 12, row_mid[n]) for n in nodes}
    store_pt = (STORE_X - 10, STORE_Y + store_h // 2)
    for m, p in put.items():
        n, c = p["node"], colors[p["node"]]
        # bytes when the trace has sizes, otherwise one artifact
        amount = p["bytes"] if total_bytes > 0 else 1
        # b(v) is the builder's from the moment its compile finished (in P2P, the put time)
        arrivals.append((p.get("t_up0", p["t"]), caches[n], amount, c))
        if store is not None:
            # and leaves for the manager's store at the upload
            arrivals.append((p["t"], store, amount, c))
            # the upload leaves the build node: its link starts at the node's edge
            flights.append(
                (p["t"] - FLIGHT, p["t"], [out_pt[n], store_pt], p["bytes"], c, False)
            )
    for g in gets:
        builder, to = put[g["m"]]["node"], g["node"]
        c = colors[builder]
        # a notice carries no bytes (0) but the module is the builder's artifact, so it fills
        # the receiver's cache at the artifact's size
        size = put[g["m"]]["bytes"] if total_bytes > 0 else 1
        shared = bool(g.get("shared"))
        if shared:
            # a supernode notice: the bytes are on a disk the receiver shares, so it holds the
            # module from now on, but nothing is transferred. The cache fills when the marker
            # lands, as for a transfer.
            notices.append((g["t"], to))
            arrivals.append((g["t"] + FLIGHT, caches[to], size, c))
        else:
            arrivals.append((g["t"] + FLIGHT, caches[to], size, c))
        if p2p:
            path = [
                out_pt[builder],
                (NET_X, row_mid[builder]),
                (NET_X, row_mid[to]),
                out_pt[to],
            ]
        else:
            path = [store_pt, out_pt[to]]
        flights.append((g["t"], g["t"] + FLIGHT, path, amount, c, shared))
    arrivals.sort(key=lambda x: x[0])
    flights.sort(key=lambda f: f[0])
    built_at = sorted(p.get("t_up0", p["t"]) for p in put.values())
    stats = {n: {"built": 0, "fetched": 0, "shared": 0, "sent": 0} for n in nodes}
    # "sent" is a bundle leaving its builder: one upload per module for centralized traces,
    # one copy per receiving peer for P2P
    sent = (
        [(g["t"], put[g["m"]]["node"]) for g in gets if not g.get("shared")]
        if p2p
        else [(p["t"], p["node"]) for p in put.values()]
    )
    events_for_stats = sorted(
        [(p.get("t_up0", p["t"]), p["node"], "built") for p in put.values()]
        + [(g["t"] + FLIGHT, g["node"], "fetched") for g in gets if not g.get("shared")]
        + [(t, n, "shared") for t, n in notices]
        + [(t, n, "sent") for t, n in sent]
    )
    total_shared = len(notices)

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

    ai = si = fi = 0
    active = []  # flights with t0 <= t < t1, kept across frames: a scan per frame is O(all)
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
        while fi < len(flights) and flights[fi][0] <= t:
            active.append(flights[fi])
            fi += 1
        if active:
            active = [fl for fl in active if fl[1] > t]

        frame = np.zeros((H, W, 3), np.uint8)
        frame[:] = SURFACE
        areas = [*caches.values()] + ([store] if store is not None else [])
        for area in areas:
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
        when = "simulated" if run.get("simulated") else "wall"
        d.text((40, 132), f"t = {t:6.1f} s {when}", font=f_mid, fill=INK2)
        unit = "bytes" if bpp > 0 else "artifacts"
        d.text(
            (CACHE_X, 132),
            f"Each worker's Lake cache (area = {unit}; "
            f"colour = worker that compiled the chunk)",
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
            shared = f"   shared {st['shared']:,}" if total_shared else ""
            held = (
                f"{caches[n].bytes / 1e9:4.2f} GB"
                if bpp > 0
                else f"{caches[n].items:,} chunks"
            )
            d.text(
                (CACHE_X, y),
                f"{held}   built {st['built']:,}   sent {st['sent']:,}   "
                f"fetched {st['fetched']:,}{shared}",
                font=f_small,
                fill=INK2,
            )

        if store is not None:
            d.text((STORE_X, STORE_Y - 70), "Store", font=f_big, fill=INK)
            held = (
                f"{store.bytes / 1e9:4.2f} GB" if bpp > 0 else f"{store.items:,} chunks"
            )
            d.text(
                (STORE_X, STORE_Y - 34),
                f"{held}  ·  {done:,} artifacts",
                font=f_small,
                fill=INK2,
            )
        else:
            # P2P: no store. The bus is where bundles cross between peers; a bundle's route
            # lights up while it is in flight. The label stays top right, clear of the rows
            # and of the footer.
            ys = [row_mid[n] for n in nodes]
            if len(nodes) > 1:
                d.line((NET_X, min(ys), NET_X, max(ys)), fill=PANEL, width=3)
            d.text((STORE_X, 20), "Peer network", font=f_big, fill=INK)
            d.text(
                (STORE_X, 56),
                f"no store  ·  {len(gets) - total_shared:,} transfers",
                font=f_small,
                fill=INK2,
            )

        # links only: while a bundle is in flight its whole route is lit dimly and the part
        # already travelled is drawn in the sender's colour. There is no marker of any kind,
        # so nothing can look like a block or leave the panel.
        for t0, t1, path, b, c, shared in active:
            u = (t - t0) / (t1 - t0)
            u = u * u * (3 - 2 * u)
            if len(path) > 1:
                d.line(path, fill=dim(c, 0.35 if not shared else 0.22), width=1)
            trail = polyline_upto(path, u)
            if len(trail) > 1:
                # a notice moves no bytes: the same link, drawn thin
                d.line(trail, fill=c if not shared else dim(c, 0.8),
                       width=2 if not shared else 1)

        route = (
            "Each bundle flies from its builder to every other peer; there is no store. "
            "A lit link is a bundle in flight, brightest where it has got to."
            if p2p
            else "Uploads fly worker -> store (the manager), downloads store -> worker. "
            "A lit link is a transfer in flight."
        )
        shared_note = (
            "  A thin lit link is a supernode notice: the bytes were already on the "
            "receiver's disk, so its cache fills without a transfer."
            if total_shared
            else ""
        )
        area_note = (
            f"Area: proportional to artifact count (this trace has no bundle sizes; "
            f"a full cache fills the whole row)."
            if bpp <= 0
            else f"Area: one {cell}px cell = {bpp / 1e3:.0f} KB (proportional; a full cache fills the whole row)."
        )
        d.text(
            (40, H - 68),
            f"{area_note}  Events at their logged times; video runs {a.speed:g}x; a link stays "
            f"lit for {FLIGHT:g} s (real transfers took milliseconds).",
            font=f_small,
            fill=MUTED,
        )
        d.text(
            (40, H - 42),
            f"{route}{shared_note}  Before t = {a.start:g} s Lake was loading the workspace.",
            font=f_small,
            fill=MUTED,
        )
        ffmpeg.stdin.write(im.tobytes())
    ffmpeg.stdin.close()
    ffmpeg.wait()
    print(
        f"{a.out}: {frames + a.fps * 2} frames, {total_bytes / 1e9:.2f} GB, "
        f"{len(gets) - total_shared} transfers"
        + (f", {total_shared} shared-disk notices" if total_shared else "")
    )


if __name__ == "__main__":
    main()
