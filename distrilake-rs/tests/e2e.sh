#!/bin/bash
# End-to-end with real lean on tests/fixture (7 modules) and tests/wide (18), one host, every paradigm of
# theory/formalization.md. Inputs per run: the project, its DAG (`distrilake dag`) and w(v). Each run
# is checked against the doc's rules from its event logs (tests/check_rules.py), not just "it finished".
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$HERE/../target/release/distrilake
LEAN=${LEAN:-/data/liguchan/.elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean}
PY=${PY:-python3}
FIXTURE=$HERE/fixture
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; [ -n "${KEEP:-}" ] || rm -rf $T' EXIT; echo "tmp $T"
MODS=$(cd $FIXTURE && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
# w(v) for paradigms 3 and 4: any positive numbers work; make Toy.D heavy
DAG=$T/dag.json; $BIN dag --root $FIXTURE --out $DAG
COSTS=$T/costs.json
echo "$MODS" | $PY -c 'import json,sys; print(json.dumps({m: (50 if m=="Toy.D" else 10) for m in sys.stdin.read().split()}))' > $COSTS

copies() {   # copies label count
  for i in $(seq 1 $2); do mkdir -p $T/$1; cp -r $FIXTURE $T/$1/n$i; done
}

central() {   # central label paradigm workers [n] [t]  -> 0 if the build succeeded
  local label=$1 p=$2 W=$3 n=${4:-} t=${5:-0.1} port=$((23000 + RANDOM % 5000))
  copies $label $((W + 1))
  local tm=(); [ -n "${TRACE:-}" ] && tm=(--trace $T/$label/manager.trace)
  $BIN manager --paradigm $p --root $T/$label/n1 --dag $DAG --costs $COSTS --workers $W \
    --listen 127.0.0.1:$port --events $T/$label/manager.jsonl --t $t "${tm[@]}" \
    2> $T/$label/manager.err &
  local mp=$! ws=()
  for i in $(seq 2 $((W + 1))); do
    local tw=(); [ -n "${TRACE:-}" ] && tw=(--trace $T/$label/n$i.trace)
    $BIN worker --paradigm $p --root $T/$label/n$i --dag $DAG --node $i --manager 127.0.0.1:$port --lean $LEAN \
      ${n:+--n $n} --costs $COSTS --events $T/$label/n$i.jsonl "${tw[@]}" 2> $T/$label/n$i.err &
    ws+=($!)
  done
  local rc=0
  wait $mp || rc=$?
  for p in "${ws[@]}"; do wait $p || rc=$?; done
  return $rc
}

peers() {   # peers label workers n  -> 0 if the build succeeded
  local label=$1 W=$2 n=$3 base=$((26000 + RANDOM % 3000)) addrs="" ps=()
  copies $label $W
  for i in $(seq 1 $W); do addrs="$addrs${addrs:+,}127.0.0.1:$((base + i))"; done
  for i in $(seq 1 $W); do
    local tp=(); [ -n "${TRACE:-}" ] && tp=(--trace $T/$label/n$i.trace)
    $BIN peer --root $T/$label/n$i --dag $DAG --node $i --peers $addrs --n $n --costs $COSTS --lean $LEAN \
      --events $T/$label/n$i.jsonl "${tp[@]}" 2> $T/$label/n$i.err &
    ps+=($!)
  done
  local rc=0
  for p in "${ps[@]}"; do wait $p || rc=$?; done
  return $rc
}

ok_or_die() { "$@" || { tail -3 $T/$2/*.err; echo "$2: build failed"; exit 1; }; }

same_outputs() {   # same_outputs label first last
  for m in $MODS; do
    f=.lake/build/lib/lean/${m//.//}.olean
    for i in $(seq $(($2 + 1)) $3); do
      cmp -s $T/$1/n$2/$f $T/$1/n$i/$f || { echo "$1: $m differs between n$2 and n$i"; exit 1; }
    done
  done
}

check() { $PY $HERE/check_rules.py "$@" || exit 1; }

for W in 1 2 4; do ok_or_die central p1_w$W 1 $W; same_outputs p1_w$W 2 $((W + 1)); check p1 $T/p1_w$W $NMODS 1; done
for W in 2 4; do ok_or_die central p2_w$W 2 $W 3; same_outputs p2_w$W 2 $((W + 1)); check p2 $T/p2_w$W $NMODS 3; done
for W in 2 4; do ok_or_die central p3_w$W 3 $W 3 0.05; same_outputs p3_w$W 2 $((W + 1)); check p3 $T/p3_w$W $NMODS 3 $COSTS; done
for W in 1 2 4; do ok_or_die peers p4_w$W $W 3; same_outputs p4_w$W 1 $W; check p4 $T/p4_w$W $NMODS 3 $COSTS; done

# wide DAG (1 root + 16 independent modules + 1 top): with n = 3 and 4 workers no single
# worker can hold all the ready work, so paradigms 2-4 must use more than one builder
FIXTURE=$HERE/wide
MODS=$(cd $FIXTURE && find Wide Wide.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
DAG=$T/wdag.json; $BIN dag --root $FIXTURE --out $DAG
COSTS=$T/wcosts.json
echo "$MODS" | $PY -c 'import json,sys; ms=sys.stdin.read().split(); print(json.dumps({m: 10 + 7 * i for i, m in enumerate(ms)}))' > $COSTS
spread() {   # spread label kind  -> at least 2 distinct builders
  local nb
  if [ "$2" = p4 ]; then nb=$(for f in $T/$1/n*.jsonl; do grep -q '"ev":"built"' $f && echo x; done | wc -l)
  else nb=$(grep '"ev":"done"' $T/$1/manager.jsonl | grep -o '"node":[0-9]*' | sort -u | wc -l); fi
  [ "$nb" -ge 2 ] || { echo "$1: all $NMODS modules built by one worker"; exit 1; }
  echo "  $1: $nb workers built modules"
}
ok_or_die central w2 2 4 3; same_outputs w2 2 5; check p2 $T/w2 $NMODS 3; spread w2 p2
ok_or_die central w3 3 4 3 0.05; same_outputs w3 2 5; check p3 $T/w3 $NMODS 3 $COSTS; spread w3 p3
ok_or_die peers w4 4 3; same_outputs w4 1 4; check p4 $T/w4 $NMODS 3 $COSTS; spread w4 p4

# a module that fails to compile stops the build with an error (paradigm 1)
mkdir -p $T/broken; cp -r $HERE/fixture $T/broken/fixture
echo 'theorem bad : (1 : Nat) = 2 := rfl' >> $T/broken/fixture/Toy/C.lean
FIXTURE=$T/broken/fixture
DAG=$T/dag.json; COSTS=$T/costs.json
if central bad 1 2; then echo "broken build reported success"; exit 1; fi
grep -q 'Toy.C failed' $T/bad/manager.err || { cat $T/bad/manager.err; echo "failure not reported"; exit 1; }
echo "failing module: build stops with an error naming Toy.C"

# inputs: the DAG is required, and nodes with a different DAG or the wrong token are refused
FIXTURE=$HERE/fixture
if $BIN worker --paradigm 1 --root $FIXTURE --node 2 --manager 127.0.0.1:1 --costs $COSTS 2> $T/nodag.err; then
  echo "worker ran without --dag"; exit 1; fi
grep -q 'missing --dag' $T/nodag.err || { cat $T/nodag.err; echo "missing --dag not reported"; exit 1; }
python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); d["Toy.F"]=[]; json.dump(d,open(sys.argv[2],"w"))' $DAG $T/otherdag.json
mkdir -p $T/auth; cp -r $FIXTURE $T/auth/n1; cp -r $FIXTURE $T/auth/n2; port=$((23000 + RANDOM % 5000))
timeout 120 $BIN manager --paradigm 1 --root $T/auth/n1 --dag $DAG --costs $COSTS --workers 1 \
  --listen 127.0.0.1:$port --events $T/auth/manager.jsonl --token s3cret 2> $T/auth/manager.err &
mp=$!
if timeout 60 $BIN worker --paradigm 1 --root $T/auth/n2 --dag $T/otherdag.json --costs $COSTS --node 2 \
     --manager 127.0.0.1:$port --lean $LEAN --token s3cret 2> $T/auth/w_dag.err; then
  echo "worker with a different DAG was admitted"; exit 1; fi
grep -q 'different DAG' $T/auth/w_dag.err || { cat $T/auth/w_dag.err; echo "DAG mismatch not reported"; exit 1; }
if timeout 60 $BIN worker --paradigm 1 --root $T/auth/n2 --dag $DAG --costs $COSTS --node 2 \
     --manager 127.0.0.1:$port --lean $LEAN --token wrong 2> $T/auth/w_tok.err; then
  echo "worker with a wrong token was admitted"; exit 1; fi
grep -q 'token' $T/auth/w_tok.err || { cat $T/auth/w_tok.err; echo "wrong token not reported"; exit 1; }
# the manager rejected both and still serves the right worker
DISTRILAKE_TOKEN=s3cret timeout 120 $BIN worker --paradigm 1 --root $T/auth/n2 --dag $DAG --costs $COSTS \
  --node 2 --manager 127.0.0.1:$port --lean $LEAN 2> $T/auth/w_ok.err || { cat $T/auth/w_ok.err; echo "right worker failed"; exit 1; }
wait $mp || { cat $T/auth/manager.err; echo "manager failed after rejections"; exit 1; }
echo "inputs: missing --dag, a different DAG and a wrong token are refused; the build then completes"

# traces: each node writes its own trace, and `distrilake trace` merges them into the single
# file the visualizers read (viz/timeline.py, viz/video.py)
FIXTURE=$HERE/fixture; DAG=$T/dag.json; COSTS=$T/costs.json
MODS=$(cd $FIXTURE && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
TRACE=1
ok_or_die central t1 1 2
check_tr() { $PY $HERE/check_trace.py "$@" || exit 1; }
merge() { $BIN trace $T/$1/run.jsonl $T/$1/*.trace; }
merge t1; check_tr $T/t1/run.jsonl $NMODS 1 2
ok_or_die central t2 2 2 3
merge t2; check_tr $T/t2/run.jsonl $NMODS 2 2
ok_or_die central t3 3 2 3 0.05
merge t3; check_tr $T/t3/run.jsonl $NMODS 3 2
ok_or_die peers t4 3 3
merge t4; check_tr $T/t4/run.jsonl $NMODS 4 3
unset TRACE
echo "traces: paradigms 1-4 merge into one sorted trace per run (claims, puts, transfers)"

echo "e2e: ok"
