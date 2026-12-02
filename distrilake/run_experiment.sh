#!/bin/bash
# Concurrent A/B: 8 distributed nodes (n1..n8) vs one solo node (base), same targets, same
# moment, cold caches (actual behaviour, no warm-up).  Each VM is pinned to its own 8
# physical cores / L3 slice; the coordinator + artifact store run in their own VM (store).
#
# Cost metric = instructions (perf stat, user + kernel):
#   per compile  -> wrapper.py, /work/logs/compiles.jsonl on every node (solo too)
#   per node     -> node_build.sh around the whole `lake build`
#   coordinator  -> perf stat around coordinator.py in the store VM
# The run is rejected if any of these counts is missing.
#
# usage: [IMPL=rust|python] [POLICY=fcfs|descendants|critical-path] [DAG=dag.json]
#        [NODES="n1 .. n8"] [SOLO=1|0] run_experiment.sh OUTDIR TARGETS...
#   IMPL=rust (default): dl-coordinator in the store VM, dl-lean as every node's lean.
#   POLICY/DAG choose the scheduler (rust only; DAG is copied to the store VM).
#   SOLO=0 skips the solo baseline VM.
set -u
OUT=$1; shift; mkdir -p "$OUT"
lx() { sg lxd -c "lxc $*"; }
fail() { echo "FAIL: $*" | tee -a "$OUT/FAILED"; exit 1; }
D=/data/liguchan/Lean/DistriLake
IMPL=${IMPL:-rust}; POLICY=${POLICY:-fcfs}; DAG=${DAG:-}; SOLO=${SOLO:-1}; LAKE_JOBS=${LAKE_JOBS:-64}
NODES=${NODES:-"n1 n2 n3 n4 n5 n6 n7 n8"}
if [ "$SOLO" = 1 ]; then ALL="base $NODES"; else ALL="$NODES"; fi
echo "impl=$IMPL policy=$POLICY dag=${DAG:-none} nodes=[$NODES] solo=$SOLO lake_jobs=$LAKE_JOBS targets=[$*]" > "$OUT/config"
if [ "$IMPL" = rust ]; then
  RS=$D/distrilake-rs/target/release
  cp $RS/dl-coordinator $RS/dl-lean $D/work/xfer/ || fail "rust binaries missing (cargo build --release)"
  [ "$POLICY" = fcfs ] || { [ -f "$DAG" ] || fail "POLICY=$POLICY needs DAG"; cp "$DAG" $D/work/xfer/dag.json; }
fi

if sg lxd -c 'lxc operation list -f csv' | grep -q 'RUNNING'; then fail "LXD busy"; fi
for vm in $ALL store; do lx info $vm >/dev/null || fail "missing $vm"; done

# pin: node k gets physical cores 8k..8k+7 (base = 0, store = 72); SMT siblings unused
pin() { lx config set "$1" limits.cpu="$2-$(( $2 + 7 ))"; }
pin base 0; for i in 1 2 3 4 5 6 7 8; do pin n$i $(( 8 * i )); done; pin store 72
# only this run's VMs (and the store) are up, so idle VMs cannot disturb it
for vm in base n1 n2 n3 n4 n5 n6 n7 n8; do
  case " $ALL " in *" $vm "*) ;; *) lx stop --force $vm 2>/dev/null ;; esac
done
for vm in $ALL store; do lx stop --force $vm 2>/dev/null; done
for vm in $ALL store; do lx start $vm || fail "start $vm"; done
for vm in $ALL store; do
  for t in $(seq 120); do sg lxd -c "lxc exec $vm -- true" 2>/dev/null && break; sleep 2; done
  sg lxd -c "lxc exec $vm -- true" || fail "$vm agent never came up"
done

# every VM must count instructions before anything runs
for vm in $ALL store; do
  lx exec $vm -- sysctl -qw kernel.perf_event_paranoid=-1
  n=$(lx exec $vm -- su ubuntu -c "'perf stat -x, -e instructions:u,instructions:k -- true 2>&1'" \
      | awk -F, '/instructions/ && $1 ~ /^[0-9]+$/ {c++} END {print c+0}')
  [ "$n" = 2 ] || fail "$vm: perf cannot count instructions:u/k"
done

# coordinator + store in the store VM, under perf
STORE_IP=$(lx list store -f csv -c 4 | cut -d' ' -f1)
if [ "$IMPL" = rust ]; then
  DAGARG=""; [ "$POLICY" = fcfs ] || DAGARG="--dag /xfer/dag.json --cost-key instr"
  COORD="/xfer/dl-coordinator --listen 0.0.0.0:8765 --events /srv/dl/events.jsonl --slots 8 --policy $POLICY $DAGARG"
  COORD_PAT="^/xfer/dl-coordinator"
else
  COORD="python3 /xfer/coordinator.py 0.0.0.0 8765 /srv/dl/store /srv/dl/events.jsonl"
  COORD_PAT="^python3 /xfer/coordinator.py"
fi
lx exec store -- bash -c "'rm -rf /srv/dl; mkdir -p /srv/dl; \
  nohup perf stat -x, -e instructions:u,instructions:k -o /srv/dl/coordinator.perf -- \
  $COORD > /srv/dl/coordinator.log 2>&1 &'"
up=0; for t in $(seq 30); do
  lx exec store -- bash -c "'(exec 3<>/dev/tcp/127.0.0.1/8765) 2>/dev/null'" && { up=1; break; }; sleep 1; done
[ $up = 1 ] || fail "coordinator not listening in store VM: $(lx exec store -- cat /srv/dl/coordinator.log)"

for vm in $ALL; do
  if [ "$IMPL" = rust ]; then LEANBIN=/xfer/dl-lean; else LEANBIN=/xfer/wrapper.py; fi
  lx exec $vm -- bash -c "'cp /xfer/node_build.sh /usr/local/bin/; cp $LEANBIN /opt/dl-sysroot/bin/lean; \
    rm -rf /work/ns/.lake/build /work/logs /tmp/dl-slots; sync; echo 3 > /proc/sys/vm/drop_caches'"
done

uptime > "$OUT/uptime_start"
date +%s.%N > "$OUT/t_start"
for vm in $NODES; do
  lx exec $vm -- su ubuntu -c "'LAKE_JOBS=$LAKE_JOBS DL_COORD=$STORE_IP:8765 DL_URL=http://$STORE_IP:8765 node_build.sh $vm dist $*'" \
    > "$OUT/$vm.result" 2>&1 &
done
[ "$SOLO" = 1 ] && lx exec base -- su ubuntu -c "'node_build.sh base solo $*'" > "$OUT/base.result" 2>&1 &
wait
date +%s.%N > "$OUT/t_end"
uptime > "$OUT/uptime_end"

# stop the coordinator itself (not perf, its parent), so perf writes its counts
lx exec store -- bash -c "'kill -INT \$(pgrep -f \"$COORD_PAT\"); sleep 2'"
for f in events.jsonl coordinator.perf coordinator.log; do lx file pull store/srv/dl/$f "$OUT/$f"; done
for vm in $ALL; do
  lx file pull $vm/work/logs/$vm.log "$OUT/$vm.log"
  lx file pull $vm/work/logs/$vm.perf "$OUT/$vm.perf"
  lx exec $vm -- touch /work/logs/compiles.jsonl   # absent when the node compiled nothing
  lx file pull $vm/work/logs/compiles.jsonl "$OUT/$vm.compiles.jsonl"
  lx exec $vm -- su ubuntu -c "'cd /work/ns && lake build --no-build $* 2>&1 | tail -1'" > "$OUT/$vm.verify"
done

# reject the run if any instruction count is missing
python3 - "$OUT" $ALL <<'EOF' || fail "instruction counts incomplete"
import json, sys
from pathlib import Path
out, vms = Path(sys.argv[1]), sys.argv[2:]
bad = []
for vm in vms:
    perf = (out / f"{vm}.perf").read_text()
    if "instructions:u" not in perf or "<not" in perf:
        bad.append(f"{vm}.perf")
    for line in open(out / f"{vm}.compiles.jsonl"):
        c = json.loads(line)
        if not (c["instr_u"] > 0 and c["instr_k"] > 0):
            bad.append(f"{vm}:{c['m']}")
puts = [json.loads(l) for l in open(out / "events.jsonl") if '"put"' in l]
bad += [f"put:{p['m']}" for p in puts if not p.get("instr_u")]
solo = sum(1 for _ in open(out / "base.compiles.jsonl")) if "base" in vms else -1
if solo == 0 or len(puts) == 0:
    bad.append(f"no compiles recorded (solo {solo}, distributed {len(puts)})")
if "instructions:u" not in (out / "coordinator.perf").read_text():
    bad.append("coordinator.perf")
print("instruction counts:", "complete" if not bad else f"{len(bad)} missing, e.g. {bad[:5]}")
sys.exit(1 if bad else 0)
EOF
cat "$OUT"/*.result; grep -H . "$OUT"/*.verify
