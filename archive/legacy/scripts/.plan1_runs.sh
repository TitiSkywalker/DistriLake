#!/bin/bash
# paradigm 1 (one request per worker + refusal) at N = 3, 5, 9, strictly one after another
D=/data/liguchan/Lean/DistriLake
for N in 3 5 9; do
  out=$D/results/p1/N${N}_plan
  rm -rf $out
  echo "=== $(date +%T) N=$N ($(uptime | sed 's/.*load/load/'))"
  bash $D/scripts/.run_p1.frozen.sh $out $N > $out.log 2>&1
  tail -4 $out.log
done
echo "=== all done $(date +%T)"
