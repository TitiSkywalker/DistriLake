#!/bin/bash
# End-to-end with real lean on tests/fixture (7 modules, no dependencies), one host:
# manager + workers in separate workspace copies, for N = 2, 3, 5 (N counts the manager).
# Checks: every module built exactly once (FCFS), every worker ends with byte-identical
# outputs for every module, instruction counts recorded, and a failing module stops the build.
set -eu
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$HERE/../target/release/distrilake
LEAN=${LEAN:-/data/liguchan/.elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean}
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; [ -n "${KEEP:-}" ] || rm -rf $T' EXIT; echo "tmp $T"
MODS=$(cd $HERE/fixture && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
NMODS=$(echo "$MODS" | wc -l)

run() {   # run N label [worker args...] -> 0 if the build succeeded (MGR_ARGS: manager flags)
  local N=$1 label=$2 port=$((23000 + RANDOM % 5000)); shift 2
  for i in $(seq 1 $N); do rm -rf $T/$label/n$i; mkdir -p $T/$label; cp -r $HERE/fixture $T/$label/n$i; done
  $BIN manager --root $T/$label/n1 --nodes $N --listen 127.0.0.1:$port --events $T/$label/manager.jsonl ${MGR_ARGS:-} \
    2> $T/$label/manager.err &
  local mp=$!
  local ws=()
  for i in $(seq 2 $N); do
    $BIN worker --root $T/$label/n$i --node $i --manager 127.0.0.1:$port --lean $LEAN \
      --events $T/$label/n$i.jsonl "$@" 2> $T/$label/n$i.err &
    ws+=($!)
  done
  local rc=0
  wait $mp || rc=$?
  for p in "${ws[@]}"; do wait $p || true; done
  return $rc
}

for N in 2 3 5; do
  run $N ok$N || { cat $T/ok$N/*.err; echo "N=$N: build failed"; exit 1; }
  dones=$(grep -c '"ev":"done"' $T/ok$N/manager.jsonl)
  [ "$dones" = "$NMODS" ] || { echo "N=$N: $dones builds, want $NMODS (each exactly once)"; exit 1; }
  [ "$(grep '"ev":"done"' $T/ok$N/manager.jsonl | grep -o '"m":"[^"]*"' | sort -u | wc -l)" = "$NMODS" ] \
    || { echo "N=$N: a module was built twice"; exit 1; }
  grep '"ev":"done"' $T/ok$N/manager.jsonl | grep -q '"instr_u":0' && { echo "N=$N: missing instruction count"; exit 1; }
  for m in $MODS; do
    f=.lake/build/lib/lean/${m//.//}.olean
    for i in $(seq 3 $N); do
      cmp -s $T/ok$N/n2/$f $T/ok$N/n$i/$f || { echo "N=$N: $m differs between n2 and n$i"; exit 1; }
    done
  done
  pushes=$(grep -c '"ev":"push"' $T/ok$N/manager.jsonl || true)
  [ "$pushes" = $(( NMODS * (N - 2) )) ] || { echo "N=$N: $pushes pushes, want $(( NMODS * (N - 2) ))"; exit 1; }
  echo "N=$N ok: $NMODS modules built once, pushed to $((N - 2)) other workers each; builders: $(grep '"granted":true' $T/ok$N/manager.jsonl | grep -o '"node":[0-9]*' | sort | uniq -c | tr -s ' ' | tr '\n' ' ')"
done

# remedy 3 (--slots 1, not paradigm 1): still every module built exactly once, and with one
# slot per worker the second worker must get some modules
run 3 slots --slots 1 || { cat $T/slots/*.err; echo "slots: build failed"; exit 1; }
[ "$(grep -c '"ev":"done"' $T/slots/manager.jsonl)" = "$NMODS" ] || { echo "slots: wrong build count"; exit 1; }
nb=$(grep '"granted":true' $T/slots/manager.jsonl | grep -o '"node":[0-9]*' | sort -u | wc -l)
echo "slots=1, N=3 ok: $NMODS modules built once, by $nb distinct workers"
MGR_ARGS=--reply-taken run 3 taken --slots 1 || { cat $T/taken/*.err; echo "taken: build failed"; exit 1; }
[ "$(grep -c '"ev":"done"' $T/taken/manager.jsonl)" = "$NMODS" ] || { echo "taken: wrong build count"; exit 1; }
nt=$(cat $T/taken/n*.jsonl | grep -c '"ev":"taken"' || true)
[ "$nt" -gt 0 ] || { echo "taken: no worker received a taken reply"; exit 1; }
echo "slots=1 + reply-taken, N=3 ok: $NMODS built once, $nt taken replies, builders $(grep '"granted":true' $T/taken/manager.jsonl | grep -o '"node":[0-9]*' | sort | uniq -c | tr -s ' ' | tr '\n' ' ')"

# the outputs are a valid Lake build: lake accepts them without rebuilding (needs lake)
LAKE=$(dirname $LEAN)/lake
if [ -x "$LAKE" ]; then
  (cd $T/ok3/n2 && $LAKE build --no-build Toy > $T/lake.out 2>&1) && echo "lake --no-build on a worker: ok" \
    || echo "note: lake --no-build rejects the outputs (no Lake traces were written): $(tail -1 $T/lake.out)"
fi

# a module that fails to compile stops the build with an error
cp -r $HERE/fixture $T/broken
echo 'theorem bad : (1 : Nat) = 2 := rfl' >> $T/broken/Toy/C.lean
HERE_SAVE=$HERE; HERE=$T/broken_parent; mkdir -p $HERE; mv $T/broken $HERE/fixture
if run 3 bad; then echo "broken build reported success"; exit 1; fi
grep -q 'Toy.C failed' $T/bad/manager.err || { cat $T/bad/manager.err; echo "failure not reported"; exit 1; }
echo "failing module: build stops with an error naming Toy.C"
echo "e2e: ok"
