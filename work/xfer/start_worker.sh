#!/bin/bash
# run one paradigm-1 worker to completion (foreground), under perf:
#   start_worker.sh NODE MANAGER_ADDR [SLOTS]     (SLOTS = remedy 3, not paradigm 1)
setsid nohup /xfer/memsample.sh > /work/logs/mem.txt 2>&1 < /dev/null &
cd /work/ns
perf stat -x, -e instructions:u,instructions:k -o /work/logs/worker.perf -- \
  /xfer/distrilake worker --root /work/ns --node "$1" --manager "$2" \
  --lean /opt/elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean --events /work/logs/worker.jsonl \
  ${3:+--slots $3} \
  > /work/logs/worker.log 2>&1
rc=$?
pkill -f memsample.sh
echo "rc=$rc"
