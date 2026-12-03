#!/usr/bin/env python3
"""Build a `.dlake` for a project from a Treant build report's graph.dot.

Treant's `graph.dot` carries, per module, the measured build time (node label / tooltip)
and one edge per project import, written `A -> B` meaning *B imports A*. That is exactly
the DAG and w(v) that `dlake profile` would produce, so this converts one into the other:

    dot_to_dlake.py --dot graph.dot --project /path/to/Project --out Project.dlake

Costs are stored as integer nanoseconds (`time_s * 1e9`), i.e. the `.dlake` is in the unit
"one core at 1e9 units/s", which is what the simulator's `--i 1e9` assumes; for scheduling
only the ratios matter.

The dependencies are re-derived from the project's own import headers and checked against
the graph (Treant's run may predate the current sources); `--deps graph` uses the graph's
edges instead. Modules without a measured time, or without a source, are reported and left
out (the `.dlake` loader requires both).

The fingerprint is computed with the algorithm of `distrilake-rs/src/dlake.rs` (FNV-1a over
the toolchain/lakefile/manifest, every project source, and each package's manifest and
toolchain). `dlake` itself currently reads only lakefile.toml; for a lakefile.lean project
the library names are taken from `lean_lib` lines, and the fingerprint should be recomputed
once `dlake` supports that build file.
"""

import argparse
import json
import os
import re
import sys

# ---- FNV-1a, the same function as dag::fingerprint -------------------------------------

class Fnv:
    def __init__(self):
        self.h = 0xCBF29CE484222325

    def add(self, b: bytes):
        h = self.h
        for x in b:
            h ^= x
            h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
        self.h = h

    def field(self, name: str, data: bytes):
        self.add(name.encode())
        self.add(len(data).to_bytes(8, "little"))
        self.add(data)

    def hex(self):
        return f"{self.h:016x}"


def fingerprint(root: str, libs):
    h = Fnv()
    h.field("libs", ",".join(libs).encode())
    for name in ("lean-toolchain", "lakefile.toml", "lake-manifest.json"):
        p = os.path.join(root, name)
        if os.path.isfile(p):
            h.field(name, open(p, "rb").read())
    srcs = []
    for d, dirs, files in os.walk(root):
        dirs[:] = [x for x in dirs if x not in (".lake", ".git")]
        for f in files:
            if f.endswith(".lean"):
                srcs.append(os.path.join(d, f))
    for p in sorted(srcs):
        rel = os.path.relpath(p, root)
        h.field(rel, open(p, "rb").read())
    pkgs = os.path.join(root, ".lake", "packages")
    if os.path.isdir(pkgs):
        for name in sorted(os.listdir(pkgs)):
            h.field(f"pkg/{name}", b"")
            for f in ("lake-manifest.json", "lean-toolchain"):
                p = os.path.join(pkgs, name, f)
                if os.path.isfile(p):
                    h.field(f"pkg/{name}/{f}", open(p, "rb").read())
    return h.hex()


# ---- the two sources of truth ----------------------------------------------------------

NODE = re.compile(r'^\s*"([^"]+)"\s*\[(.*)\];\s*$')
EDGE = re.compile(r'^\s*"([^"]+)"\s*->\s*"([^"]+)";\s*$')
TIME = re.compile(r"(\d+(?:\.\d+)?)s")


def parse_dot(path):
    times, edges = {}, []
    for line in open(path):
        m = EDGE.match(line)
        if m:
            edges.append((m.group(1), m.group(2)))
            continue
        m = NODE.match(line)
        if not m:
            continue
        name, attrs = m.groups()
        if name in ("graph", "node", "edge"):
            continue
        label = re.search(r'label="([^"]*)"', attrs)
        tool = re.search(r'tooltip="([^"]*)"', attrs)
        text = label.group(1) if label else (tool.group(1) if tool else "")
        t = TIME.search(text.replace("\\n", " ")) if text else None
        if t:
            times[name] = float(t.group(1))
    return times, edges


def module_name(root, path):
    return os.path.relpath(path, root)[:-5].replace(os.sep, ".")


def header_imports(path):
    """The `import` lines before the first command, ignoring block comments."""
    out, block = [], False
    for line in open(path, encoding="utf-8", errors="replace"):
        s = line.strip()
        if block:
            if "-/" in s:
                block = False
            continue
        if s.startswith("/-"):
            block = not s.endswith("-/")
            continue
        if s.startswith("import ") or s.startswith("public import "):
            out.append(s.split()[-1])
        elif s and not s.startswith(("--", "prelude")):
            break
    return out


def project_deps(root, libs):
    deps, files = {}, {}
    for lib in libs:
        top = os.path.join(root, f"{lib}.lean")
        if os.path.isfile(top):
            files[module_name(root, top)] = top
        d = os.path.join(root, lib)
        for dirpath, _, names in os.walk(d):
            for f in names:
                if f.endswith(".lean"):
                    p = os.path.join(dirpath, f)
                    files[module_name(root, p)] = p
    mods = set(files)
    for m, p in files.items():
        deps[m] = [i for i in header_imports(p) if i in mods and i != m]
    return deps


def read_libs(root):
    for name, pat in (("lakefile.toml", r'^\s*\[\[lean_lib\]\]\s*\n\s*name\s*=\s*"([^"]+)"'),
                      ("lakefile.lean", r"^\s*lean_lib\s+([A-Za-z0-9_'.]+)")):
        p = os.path.join(root, name)
        if os.path.isfile(p):
            text = open(p).read()
            if name == "lakefile.toml":
                libs = re.findall(r'\[\[lean_lib\]\]\s*\n\s*name\s*=\s*"([^"]+)"', text)
            else:
                libs = re.findall(r"^\s*lean_lib\s+([A-Za-z0-9_'.]+)", text, re.M)
            if libs:
                return libs
    sys.exit("no lean_lib entries found in lakefile.toml or lakefile.lean")


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--dot", required=True)
    ap.add_argument("--project", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--deps", choices=("source", "graph"), default="source")
    ap.add_argument("--rate", type=float, default=1e9, help="cost units per second")
    a = ap.parse_args()

    times, edges = parse_dot(a.dot)
    libs = read_libs(a.project)
    src = project_deps(a.project, libs)
    graph = {}
    for dep, mod in edges:
        graph.setdefault(mod, []).append(dep)

    # a module is usable when it has a source and a measured time; appearing in the graph's
    # edges is not required (leaves never appear as an edge target, e.g. P2M.Util)
    measured, have_src = set(times), set(src)
    mods = have_src & measured
    print(f"libs {libs}; sources {len(src)} modules; graph {len(times)} measured nodes, "
          f"{len(edges)} edges; usable {len(mods)}")
    if have_src - measured:
        print("  sources without a measured time:", len(have_src - measured))
    if measured - have_src:
        print("  measured without a source:", len(measured - have_src),
              sorted(measured - have_src)[:5])

    if a.deps == "source":
        deps = {m: sorted(src[m]) for m in mods}
        disagree = [m for m in mods if set(src[m]) & mods != set(graph.get(m, [])) & mods]
        print(f"modules where graph and source imports differ (graph is pruned): {len(disagree)}")
        if disagree:
            m = disagree[0]
            print(f"  e.g. {m}: source {sorted(src[m])} graph {sorted(graph.get(m, []))}")
    else:
        deps = {m: sorted(set(graph.get(m, [])) & mods) for m in mods}

    missing_time = [m for m in deps if m not in times]
    if missing_time:
        print(f"warning: {len(missing_time)} modules without a measured time are left out:",
              missing_time[:5])
        deps = {m: v for m, v in deps.items() if m in times}

    # a module dropped above must not stay in anyone's import list: the .dlake loader
    # requires every dependency to be a module of the DAG
    keep = set(deps)
    dropped = sum(1 for ds in deps.values() for x in ds if x not in keep)
    if dropped:
        print(f"dropping {dropped} imports of modules without a measured time")
    deps = {m: [x for x in ds if x in keep] for m, ds in deps.items()}
    costs = {}
    for m in deps:
        costs[m] = max(1, round(times[m] * a.rate))
    fp = fingerprint(a.project, libs)
    dl = {"version": 1, "fingerprint": fp, "has_costs": True,
          "modules": deps, "costs": costs}
    with open(a.out, "w") as f:
        json.dump(dl, f, separators=(",", ":"))
        f.write("\n")
    total = sum(times[m] for m in deps)
    print(f"{len(deps)} modules, {total:,.0f} s of work, "
          f"fingerprint {fp} -> {a.out}")


if __name__ == "__main__":
    main()
