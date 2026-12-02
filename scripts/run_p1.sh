#!/bin/bash
# Paradigm 1 (theory/formalization.md) on the VMs with the distrilake binary.
#   N nodes: node 1 = manager on the store VM, nodes 2..N = workers on VMs n1..n(N-1).
#   Cold start, clean builds; records the manager's events, each worker's events, memory
#   samples, and per-node instruction totals.  Wall time is logistics only.
# usage: [SLOTS=s] [TAKEN=1] run_p1.sh OUTDIR N
#   both unset = paradigm 1 as written; SLOTS + TAKEN = remedy 3 (theory/paradigm1_analysis.md)
set -u
OUT=$1; N=$2; W=$((N - 1)); SLOTS=${SLOTS:-}; TAKEN=${TAKEN:-}
D=/data/liguchan/Lean/DistriLake
lx() { sg lxd -c "lxc $*"; }
fail() { echo "FAIL: $*" | tee -a "$OUT/FAILED"; exit 1; }
mkdir -p "$OUT"
cp $D/distrilake-rs/target/release/distrilake $D/work/xfer/distrilake
WORKERS=$(seq -f "n%g" 1 $W | tr '\n' ' ')
echo "paradigm=1 nodes=$N workers=[$WORKERS] manager=store bandwidth=unlimited slots=${SLOTS:-none} reply_taken=${TAKEN:-0}" > $OUT/config
pin() { lx config set "$1" limits.cpu="$2-$(( $2 + 7 ))"; }
for i in 1 2 3 4 5 6 7 8; do pin n$i $(( 8 * i )); done; pin store 72
for vm in base n1 n2 n3 n4 n5 n6 n7 n8; do
  case " $WORKERS " in *" $vm "*) ;; *) lx stop --force $vm 2>/dev/null ;; esac
done
for vm in $WORKERS store; do lx start $vm 2>/dev/null; done
for vm in $WORKERS store; do
  for t in $(seq 120); do lx exec $vm -- true 2>/dev/null && break; sleep 2; done
  lx exec $vm -- sysctl -qw kernel.perf_event_paranoid=-1 || fail "$vm perf"
done
STORE_IP=$(lx list store -f csv -c 4 | cut -d' ' -f1)
# the manager reads the DAG from the project sources: give it a source-only copy
lx exec store -- bash -c "'mkdir -p /srv/p1 && rm -rf /srv/p1/* && cd /srv/p1 && tar xf /xfer/src.tar && rm -f /srv/p1/*.jsonl'"
for vm in $WORKERS; do
  lx exec $vm -- bash -c "'rm -rf /work/ns/.lake/build /work/logs; mkdir -p /work/logs; chown ubuntu /work/logs; sync; echo 3 > /proc/sys/vm/drop_caches'"
done
uptime > $OUT/uptime_start
# the manager runs in the foreground of its own lxc exec, held by a background job here
lx exec store -- su ubuntu -c "'cd /srv/p1 && perf stat -x, -e instructions:u,instructions:k -o /srv/p1/manager.perf -- \
  /xfer/distrilake manager --root /srv/p1 --nodes $N --listen 0.0.0.0:8766 --events /srv/p1/manager.jsonl ${TAKEN:+--reply-taken} \
  > /srv/p1/manager.log 2>&1; echo manager rc=\$?'" > $OUT/manager.result 2>&1 &
MGR=$!
for t in $(seq 60); do lx exec store -- grep -q listening /srv/p1/manager.log 2>/dev/null && break; sleep 1; done
i=2
for vm in $WORKERS; do
  lx exec $vm -- su ubuntu -c "'/xfer/start_worker.sh $i $STORE_IP:8766 $SLOTS'" > $OUT/$vm.result 2>&1 &
  i=$((i + 1))
done
wait
uptime > $OUT/uptime_end
for f in manager.jsonl manager.log manager.perf; do lx file pull store/srv/p1/$f $OUT/$f; done
for vm in $WORKERS; do
  for f in worker.jsonl worker.log worker.perf mem.txt; do lx file pull $vm/work/logs/$f $OUT/$vm.$f; done
done
grep -H rc= $OUT/*.result; tail -2 $OUT/manager.log
