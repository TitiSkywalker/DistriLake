#!/bin/bash
# The scheduling experiment, Rust stack, cold start, one run at a time (no overlap):
#   policies {fcfs, descendants, critical-path} x clusters {3 nodes, 8 nodes}.
# Costs for critical-path come from run 2's solo per-module instruction counts.
set -u
D=/data/liguchan/Lean/DistriLake
cp $D/distrilake/run_experiment.sh $D/distrilake/.run_experiment.frozen.sh
for nodes in "n1 n2 n3" "n1 n2 n3 n4 n5 n6 n7 n8"; do
  k=$(echo $nodes | wc -w)
  for policy in fcfs descendants critical-path; do
    out=$D/results/matrix/${k}nodes_$policy
    [ -f $out/t_end ] && { echo "skip $out (done)"; continue; }
    rm -rf $out
    echo "=== $(date +%T) $k nodes, $policy"
    IMPL=rust POLICY=$policy DAG=$D/work/ns/dag_instr.json SOLO=0 NODES="$nodes" \
      bash $D/distrilake/.run_experiment.frozen.sh $out NavierStokes Euler > $out.log 2>&1
    tail -3 $out.log
  done
done
