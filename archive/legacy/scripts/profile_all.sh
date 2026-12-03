#!/bin/bash
# After all builds: profile every module alone on idle 8-core VMs (n1..n8 in parallel, one
# compile per VM at a time, disjoint module shares; each VM already holds a full build).
set -u
D=/data/liguchan/Lean/DistriLake
lx() { sg lxd -c "lxc $*"; }
true
OUT=$D/results/profile; mkdir -p $OUT
python3 - <<P
import json
dag = json.load(open("$D/work/ns/dag_instr.json"))
mods = sorted(dag, key=lambda m: -dag[m]["instr"])      # largest first, round-robin
for i in range(8):
    open(f"$D/work/xfer/prof_list_{i+1}", "w").write("\n".join(mods[i::8]) + "\n")
P
for i in 1 2 3 4 5 6 7 8; do lx start n$i 2>/dev/null; done
for i in 1 2 3 4 5 6 7 8; do
  for t in $(seq 60); do lx exec n$i -- true 2>/dev/null && break; sleep 2; done
  lx exec n$i -- sysctl -qw kernel.perf_event_paranoid=-1
  lx exec n$i -- su ubuntu -c "'cd /work/ns && lake build --no-build NavierStokes Euler 2>&1 | tail -1'" 
done
uptime > $OUT/uptime_start
for i in 1 2 3 4 5 6 7 8; do
  lx exec n$i -- su ubuntu -c "'bash /xfer/profile_modules.sh /xfer/prof_list_$i /tmp/profile_$i.jsonl 3'" &
done
wait
uptime > $OUT/uptime_end
for i in 1 2 3 4 5 6 7 8; do lx file pull n$i/tmp/profile_$i.jsonl $OUT/; done
cat $OUT/profile_*.jsonl | wc -l
