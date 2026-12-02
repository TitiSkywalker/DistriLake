#!/bin/bash
# End-to-end on one host: fake lean, a 6-module DAG, 3 nodes x 2 slots, each policy.
# Checks: every module built exactly once, every node installs byte-identical outputs,
# exit codes/stdout replayed, compile counts logged.
set -eu; KEEP=${KEEP:-}
B=$(cd "$(dirname "$0")/.." && pwd)/target/release
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; [ -n "$KEEP" ] || rm -rf $T' EXIT; echo "tmp $T"
cat > $T/fakelean <<'F'
#!/bin/bash
# writes deterministic outputs for `fakelean X.lean -o OUT.olean -i OUT.ilean`
o=; i=; for ((k=1;k<=$#;k++)); do a=${!k}; n=$((k+1));
  [ "$a" = -o ] && o=${!n}; [ "$a" = -i ] && i=${!n}; done
m=$(basename "$o" .olean); sleep 0.$(( ${#m} % 3 + 1 ))
mkdir -p "$(dirname "$o")"; head -c $(( 1000 * ${#m} )) /dev/urandom > "$o"; echo ilean-$m > "$i"
echo "built $m"; [ "$m" = Bad ] && { echo "boom" >&2; exit 3; }; exit 0
F
chmod +x $T/fakelean
cat > $T/dag.json <<'F'
{"A":{"deps":[],"instr":1},"B":{"deps":["A"],"instr":5},"C":{"deps":["A"],"instr":1},
 "D":{"deps":["B","C"],"instr":1},"E":{"deps":["D"],"instr":1},"Bad":{"deps":["A"],"instr":1}}
F
ORDER="A B C Bad D E"   # a topological order: each node requests in this order
for policy in fcfs descendants critical-path; do
  port=$((19000 + RANDOM % 1000))
  $B/dl-coordinator --listen 127.0.0.1:$port --events $T/ev.$policy.jsonl --slots 2 \
     --policy $policy --dag $T/dag.json 2>$T/coord.$policy.log &
  CP=$!; sleep 0.3
  for n in n1 n2 n3; do
    ( for m in $ORDER; do
        DL_REAL_LEAN=$T/fakelean DL_NODE=$n DL_COORD=127.0.0.1:$port DL_COMPILE_LOG=$T/c.$n.$policy \
          $B/dl-lean $T/src/$m.lean -o $T/$n/lib/lean/$m.olean -i $T/$n/lib/lean/$m.ilean \
          > $T/out.$n.$m.$policy 2> $T/err.$n.$m.$policy && rc=0 || rc=$?
        echo $rc > $T/rc.$n.$m.$policy
      done ) &
  done
  wait $(jobs -p | grep -v "^$CP$")
  kill $CP; wait $CP 2>/dev/null || true
  puts=$(grep -c '"put"' $T/ev.$policy.jsonl)
  [ "$puts" = 6 ] || { echo "$policy: $puts puts, want 6"; exit 1; }
  for m in $ORDER; do
    cmp -s $T/n1/lib/lean/$m.olean $T/n2/lib/lean/$m.olean && cmp -s $T/n1/lib/lean/$m.olean $T/n3/lib/lean/$m.olean \
      || { echo "$policy: $m differs across nodes"; exit 1; }
    for n in n1 n2 n3; do
      want=0; [ $m = Bad ] && want=3
      [ "$(cat $T/rc.$n.$m.$policy)" = $want ] || { echo "$policy: $n $m rc $(cat $T/rc.$n.$m.$policy)"; exit 1; }
      grep -q "built $m" $T/out.$n.$m.$policy || { echo "$policy: $n $m stdout not replayed"; exit 1; }
    done
  done
  grep -q boom $T/err.n1.Bad.$policy && grep -q boom $T/err.n3.Bad.$policy || { echo "$policy: stderr not replayed"; exit 1; }
  logged=$(cat $T/c.*.$policy 2>/dev/null | wc -l)
  [ "$logged" = 6 ] || { echo "$policy: $logged compiles logged, want 6"; exit 1; }
  echo "$policy ok: claims $(grep '"claim"' $T/ev.$policy.jsonl | python3 -c 'import sys,json;print(" ".join(json.loads(l)["m"]+"@"+json.loads(l)["node"] for l in sys.stdin))')"
done
echo "e2e: all policies ok"
