#!/bin/bash
# End-to-end with real lean on tests/fixture (7 modules) and tests/wide (18), one host, for the
# P2P protocol of doc/protocol.md. Inputs per run: the project, its DAG (`distrilake dag`)
# and w(v). Each run is checked against the doc's rules from its event logs
# (tests/check_rules.py), not just "it finished".
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$HERE/../target/release/distrilake
LEAN=${LEAN:-/data/liguchan/.elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean}
PY=${PY:-python3}
FIXTURE=$HERE/fixture
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; [ -n "${KEEP:-}" ] || rm -rf $T' EXIT; echo "tmp $T"
MODS=$(cd $FIXTURE && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
# w(v) for the P2P scheduling: any positive numbers work; make Toy.D heavy
DAG=$T/dag.json; $BIN dag --root $FIXTURE --out $DAG
COSTS=$T/costs.json
echo "$MODS" | $PY -c 'import json,sys; print(json.dumps({m: (50 if m=="Toy.D" else 10) for m in sys.stdin.read().split()}))' > $COSTS

copies() {   # copies label count
  for i in $(seq 1 $2); do mkdir -p $T/$1; cp -r $FIXTURE $T/$1/n$i; done
}

peers() {   # peers label W n  -> 0 if the build succeeded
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
    for f in .lake/build/lib/lean/${m//.//}.olean \
             .lake/build/lib/lean/${m//.//}.ilean \
             .lake/build/lib/lean/${m//.//}.trace \
             .lake/build/ir/${m//.//}.c; do
      for i in $(seq $(($2 + 1)) $3); do
        cmp -s $T/$1/n$2/$f $T/$1/n$i/$f || { echo "$1: $f differs between n$2 and n$i"; exit 1; }
      done
    done
  done
}

check() { $PY $HERE/check_rules.py "$@"; }

for W in 1 2 4; do ok_or_die peers p2p_w$W $W 3; same_outputs p2p_w$W 1 $W; check $T/p2p_w$W $NMODS 3; done

# wide DAG (1 root + 16 independent modules + 1 top): with n = 3 and 4 peers no single peer can
# hold all the ready work, so the P2P protocol must use more than one builder
FIX=$FIXTURE
FIXTURE=$HERE/wide
MODS=$(cd $FIXTURE && find Wide Wide.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
DAG=$T/wdag.json; $BIN dag --root $FIXTURE --out $DAG
COSTS=$T/wcosts.json
echo "$MODS" | $PY -c 'import json,sys; ms=sys.stdin.read().split(); print(json.dumps({m: 10 + 7 * i for i, m in enumerate(ms)}))' > $COSTS
spread() {   # spread label -> at least 2 distinct builders
  local nb=0
  for f in $T/$1/n*.jsonl; do grep -q '"ev":"built"' $f && nb=$((nb + 1)); done
  [ "$nb" -ge 2 ] || { echo "$1: all $NMODS modules built by one peer"; exit 1; }
  echo "  $1: $nb peers built modules"
}
ok_or_die peers w4 4 3; same_outputs w4 1 4; check $T/w4 $NMODS 3; spread w4

# a module that fails to compile stops every peer, and every peer reports the module and its
# full compiler output instead of a peer-disconnect error
mkdir -p $T/broken; cp -r $FIX $T/broken/fixture
echo 'theorem bad : (1 : Nat) = 2 := rfl' >> $T/broken/fixture/Toy/C.lean
FIXTURE=$T/broken/fixture
MODS=$(cd $FIXTURE && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
DAG=$T/dag.json; COSTS=$T/costs.json
if peers bad 2 2; then echo "broken build reported success"; exit 1; fi
for i in 1 2; do
  f=$T/bad/n$i.err
  if ! grep -qs 'Toy.C failed to compile' $f; then
    tail -5 $f; echo "n$i has no compile feedback"; exit 1
  fi
  if ! grep -qs 'Type mismatch' $f; then
    tail -5 $f; echo "n$i has no compiler output"; exit 1
  fi
  if grep -qs 'disconnected before finishing' $f; then
    tail -5 $f; echo "n$i saw a disconnect instead of the compiler feedback"; exit 1
  fi
done
echo "failing module: every peer prints the module and the compiler output"

# inputs: the DAG is required, and a peer with a different DAG or token is refused while a
# correct peer can still join the listener
FIXTURE=$FIX; MODS=$(cd $FIXTURE && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
DAG=$T/dag.json; COSTS=$T/costs.json
if $BIN peer --root $FIXTURE --node 1 --peers 127.0.0.1:1 --costs $COSTS 2> $T/nodag.err; then
  echo "peer ran without --dag"; exit 1; fi
grep -q 'missing --dag' $T/nodag.err || { cat $T/nodag.err; echo "missing --dag not reported"; exit 1; }
python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); d["Toy.F"]=[]; json.dump(d,open(sys.argv[2],"w"))' $DAG $T/otherdag.json
mkdir -p $T/auth; cp -r $FIXTURE $T/auth/n1; cp -r $FIXTURE $T/auth/n2
port=$((23000 + RANDOM % 2000)); pair="127.0.0.1:$port,127.0.0.1:$((port + 1))"
timeout 180 $BIN peer --root $T/auth/n1 --dag $DAG --costs $COSTS --node 1 --peers $pair \
  --lean $LEAN --token s3cret --events $T/auth/n1.jsonl 2> $T/auth/n1.err &
p1=$!
sleep 1
if timeout 60 $BIN peer --root $T/auth/n2 --dag $T/otherdag.json --costs $COSTS --node 2 --peers $pair \
     --lean $LEAN --token s3cret 2> $T/auth/bad_dag.err; then
  echo "peer with a different DAG was admitted"; exit 1; fi
grep -q 'different DAG' $T/auth/bad_dag.err || { cat $T/auth/bad_dag.err; echo "DAG mismatch not reported"; exit 1; }
if timeout 60 $BIN peer --root $T/auth/n2 --dag $DAG --costs $COSTS --node 2 --peers $pair \
     --lean $LEAN --token wrong 2> $T/auth/bad_tok.err; then
  echo "peer with a wrong token was admitted"; exit 1; fi
grep -q 'token' $T/auth/bad_tok.err || { cat $T/auth/bad_tok.err; echo "wrong token not reported"; exit 1; }
timeout 120 $BIN peer --root $T/auth/n2 --dag $DAG --costs $COSTS --node 2 --peers $pair \
  --lean $LEAN --token s3cret --events $T/auth/n2.jsonl 2> $T/auth/n2.err || {
    cat $T/auth/n2.err; echo "right peer failed"; exit 1; }
wait $p1 || { cat $T/auth/n1.err; echo "listener failed after rejections"; exit 1; }
echo "inputs: missing --dag, a different DAG and a wrong token are refused; the build then completes"

# traces: every peer writes its own trace, and `distrilake trace` merges them into the single
# file the visualizers read (viz/timeline.py, viz/video.py)
FIXTURE=$FIX; MODS=$(cd $FIXTURE && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)
TRACE=1
ok_or_die peers t4 3 3
check_tr() { $PY $HERE/check_trace.py "$@"; }
$BIN trace $T/t4/run.jsonl $T/t4/*.trace
check_tr $T/t4/run.jsonl $NMODS 3
unset TRACE
echo "traces: the P2P peers merge into one sorted trace per run (claims, puts, transfers)"

echo "e2e: ok"
