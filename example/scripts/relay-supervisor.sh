#!/usr/bin/env bash
# Retry push-image.sh until the image lands. Mirrors rate-limit (429), occasionally return
# corrupt blobs, and sometimes stall mid-layer for tens of minutes; a retry keeps the layers
# that already arrived.
#
#   SRC=user/repo:tag DST_REGISTRY=registry.example.com DST_NAMESPACE=team/lean \
#   ATTEMPTS=8 scripts/relay-supervisor.sh
#
# A stall is "no new output for STALL_SECS"; the supervisor then kills the pull and retries.
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ATTEMPTS="${ATTEMPTS:-8}"
STALL_SECS="${STALL_SECS:-600}"
LOG_DIR="${LOG_DIR:-${TMPDIR:-/tmp}}"

for i in $(seq 1 "$ATTEMPTS"); do
  log="$LOG_DIR/relay-$(date +%H%M%S).log"
  echo "== attempt $i: $SRC (log $log)"
  bash "$HERE/push-image.sh" > "$log" 2>&1 &
  pid=$!
  last=0; stall=0
  while kill -0 "$pid" 2>/dev/null; do
    sleep 30
    s=$(stat -c%s "$log" 2>/dev/null || echo 0)
    if [ "$s" = "$last" ]; then stall=$((stall + 30)); else stall=0; last=$s; fi
    if [ "$stall" -ge "$STALL_SECS" ]; then
      echo "   stalled for ${stall}s, killing attempt $i"
      pkill -P "$pid" 2>/dev/null; kill "$pid" 2>/dev/null
      break
    fi
  done
  wait "$pid" 2>/dev/null; rc=$?
  if [ "$rc" = 0 ]; then tail -3 "$log"; echo "== relay ok"; exit 0; fi
  echo "   attempt $i failed (rc=$rc), backing off"
  sleep 60
done
echo "== relay failed after $ATTEMPTS attempts"
exit 1
