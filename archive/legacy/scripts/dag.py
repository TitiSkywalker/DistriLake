"""Import DAG + per-module build seconds of a Lake workspace (project modules only).

usage: dag.py ROOT BUILD_LOG OUT.json LIB [LIB ...]
"""
import json
import re
import sys
from pathlib import Path

IMPORT = re.compile(r"^(?:public\s+|private\s+|meta\s+)*import\s+(?:all\s+)?([\w.']+)")


def module_files(root: Path, libs):
    mods = {}
    for lib in libs:
        for p in [root / f"{lib}.lean", *(root / lib).rglob("*.lean")]:
            if p.exists():
                mods[".".join(p.relative_to(root).with_suffix("").parts)] = p
    return mods


def header_imports(path: Path):
    """Imports of the header: everything before the first non-import command."""
    out, depth = [], 0
    for line in path.read_text().splitlines():
        s = line.strip()
        if depth or s.startswith("/-"):
            depth += s.count("/-") - s.count("-/")
            continue
        if not s or s.startswith("--") or s == "module" or s.startswith("prelude"):
            continue
        m = IMPORT.match(s)
        if not m:
            break
        out.append(m.group(1))
    return out


def parse_times(log: Path):
    unit = {"ms": 1e-3, "s": 1.0}
    return {m.group(1): float(m.group(2)) * unit[m.group(3)]
            for m in re.finditer(r"Built (\S+) \(([\d.]+)(ms|s)\)", log.read_text())}


if __name__ == "__main__":
    root, log, out, libs = Path(sys.argv[1]), Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4:]
    mods = module_files(root, libs)
    times = parse_times(log)
    dag = {m: {"deps": sorted({d for d in header_imports(p) if d in mods}),
               "seconds": times.get(m, 0.0)} for m, p in mods.items()}
    missing = [m for m in mods if m not in times]
    out.write_text(json.dumps(dag, indent=1, sort_keys=True))
    edges = sum(len(v["deps"]) for v in dag.values())
    print(f"{len(dag)} modules, {edges} edges, {len(missing)} without a time: {missing[:5]}")
