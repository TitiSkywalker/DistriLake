#!/bin/bash
# Test of the J prediction: 2 nodes, Lake job pool 256, all three policies, one at a time.
set -u
D=/data/liguchan/Lean/DistriLake
cp $D/distrilake/run_experiment.sh $D/distrilake/.run_experiment.frozen.sh
for policy in fcfs descendants critical-path; do
  out=$D/results/matrix/2nodes_J256_$policy
  [ -f $out/t_end ] && continue
  rm -rf $out
  echo "=== $(date +%T) 2 nodes, J=256, $policy  ($(uptime | sed 's/.*load/load/'))"
  IMPL=rust POLICY=$policy DAG=$D/work/ns/dag_instr.json SOLO=0 NODES="n1 n2" LAKE_JOBS=256 \
    bash $D/distrilake/.run_experiment.frozen.sh $out NavierStokes Euler > $out.log 2>&1
  tail -3 $out.log
done
