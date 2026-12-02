#!/bin/bash
# After the policy matrix: the 2-node (16-slot) runs where the theory predicts the largest
# policy gap.  Waits for the matrix process to exit so runs never overlap.
set -u
D=/data/liguchan/Lean/DistriLake
while pgrep -f policy_matrix.sh >/dev/null; do sleep 30; done
cp $D/distrilake/run_experiment.sh $D/distrilake/.run_experiment.frozen.sh
for policy in fcfs descendants critical-path; do
  out=$D/results/matrix/2nodes_$policy
  [ -f $out/t_end ] && continue
  rm -rf $out
  echo "=== $(date +%T) 2 nodes, $policy"
  IMPL=rust POLICY=$policy DAG=$D/work/ns/dag_instr.json SOLO=0 NODES="n1 n2" \
    bash $D/distrilake/.run_experiment.frozen.sh $out NavierStokes Euler > $out.log 2>&1
  tail -3 $out.log
done
