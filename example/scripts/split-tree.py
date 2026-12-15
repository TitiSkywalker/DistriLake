#!/usr/bin/env python3
"""Split a directory tree into size-bounded chunks that mirror their paths.

Used to turn a toolchain or a project tree into a handful of image layers: registry
mirrors and relays sometimes corrupt or drop layers above ~400 MB compressed.  Each chunk
is a directory laid out like `/`, and the Dockerfile copies them with
`COPY chunks/chunkNN/ /` so every chunk becomes one layer.

Files are hard-linked, so staging a multi-GB tree costs no extra disk.

usage: split-tree.py SRC DEST PREFIX [MAX_MB] [--exclude PATTERN]
  SRC     tree to split
  DEST    output directory (wiped), gets numbered chunk directories
  PREFIX  path prefix inside the image, e.g. opt/lean
  MAX_MB  target chunk size in MB (default 700)
  --exclude PATTERN   skip paths containing PATTERN (repeatable, e.g. .lake/build)
"""
import os
import shutil
import sys

args = sys.argv[1:]
excludes, suffixes = [], []
while "--exclude" in args:
    i = args.index("--exclude")
    excludes.append(args[i + 1])
    del args[i:i + 2]
while "--exclude-suffix" in args:
    i = args.index("--exclude-suffix")
    suffixes.append(args[i + 1])
    del args[i:i + 2]
COPY = "--copy" in args
if COPY:
    args.remove("--copy")
src, dest, prefix = args[0], args[1], args[2]
max_bytes = float(args[3] if len(args) > 3 else 700) * 1e6

shutil.rmtree(dest, ignore_errors=True)
os.makedirs(dest)

def excluded(rel):
    """A path is excluded when it *is* the pattern or lives under it.

    Prefix, not substring: `.lake/build` must drop the project's own build output while
    keeping `.lake/packages/mathlib/.lake/build`, the prebuilt package oleans pods need.
    """
    rel = rel.replace(os.sep, "/")
    return any(rel == ex or rel.startswith(ex + "/") for ex in excludes)


files = []
skipped = 0
for root, dirs, names in os.walk(src):
    rel_root = os.path.relpath(root, src)
    dirs[:] = [d for d in dirs
               if not excluded(os.path.normpath(os.path.join(rel_root, d)))]
    for n in names:
        p = os.path.join(root, n)
        rel = os.path.relpath(p, src)
        if excluded(rel) or any(rel.endswith(suf) for suf in suffixes):
            skipped += 1
            continue
        real = os.path.realpath(p)
        if os.path.isfile(real):
            files.append((rel, os.path.getsize(real)))

files.sort(key=lambda f: -f[1])

chunks = []
for rel, size in files:
    if not chunks or chunks[-1][0] + size > max_bytes:
        chunks.append([0, len(chunks)])
    chunks[-1][0] += size
    c = chunks[-1][1]
    out = os.path.join(dest, f"chunk{c:02d}", prefix, rel)
    os.makedirs(os.path.dirname(out), exist_ok=True)
    if COPY:
        # normalise modes: project files are often 0600 (umask 077), and a pod runs as
        # uid 1000 on files the image owns as root, so 0600 would be unreadable
        shutil.copyfile(os.path.join(src, rel), out)
        os.chmod(out, 0o644)
    else:
        os.link(os.path.join(src, rel), out)

for total, c in chunks:
    print(f"chunk{c:02d}  {total/1e6:8.1f} MB")
print(f"{len(chunks)} chunks, {sum(c[0] for c in chunks)/1e9:.2f} GB"
      + (f", skipped {skipped} excluded files" if skipped else ""))
