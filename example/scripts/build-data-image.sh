#!/usr/bin/env bash
# Pack a Lean project into an image a cluster Job can unpack onto the shared PVC
# (k8s/migrate.yaml). Sources and .lake/packages go in; the project's own .lake/build and
# .git stay out.
#
# usage: build-data-image.sh <project-dir> <dlake-file> <out-tag> [extra split-tree args]
#   e.g. build-data-image.sh ~/projects/myproj ~/projects/myproj.dlake myproj-data:v1
#        extra args are passed to split-tree.py; do not drop files under .lake/packages
#        (.c and .trace included): Lake needs them to see dependencies as up to date.
# environment: WORK = scratch dir (default ./.build/data), MAX_MB = chunk size (700)
set -euo pipefail
PROJ="${1:?project dir}"
DLAKE="${2:?dlake file}"
OUT="${3:?output tag}"
shift 3
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="${WORK:-$HERE/../.build/data}"
MAX_MB="${MAX_MB:-700}"

rm -rf "$WORK"; mkdir -p "$WORK"
echo "== split $PROJ"
python3 "$HERE/split-tree.py" "$PROJ" "$WORK/chunks" opt/flt/project "$MAX_MB" \
  --exclude .lake/build --exclude .git "$@"
cp "$DLAKE" "$WORK/project.dlake"
{
  echo "# $OUT — project sources + .lake/packages for k8s/migrate.yaml"
  echo "FROM ubuntu:24.04"
  for c in "$WORK"/chunks/chunk*; do echo "COPY chunks/$(basename "$c")/ /"; done
  echo "COPY project.dlake /opt/flt/project.dlake"
} > "$WORK/Dockerfile"
echo "== build $OUT"
podman build -t "$OUT" -f "$WORK/Dockerfile" "$WORK"
echo "OK: $OUT ($(podman images "$OUT" --format '{{.Size}}'))"
