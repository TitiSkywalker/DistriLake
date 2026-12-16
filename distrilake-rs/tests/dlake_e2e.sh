#!/bin/bash
# End-to-end of the `dlake profile|check|build` API (doc/interface.md) on tests/fixture, one
# host, real lean: the P2P protocol with 3 peers, the trace merge (every peer ends with all
# peers' records), a stale .dlake, and the --no-cost warning.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$HERE/../target/release/distrilake
LEAN=${LEAN:-/data/liguchan/.elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean}
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; [ -n "${KEEP:-}" ] || rm -rf $T' EXIT
FIX=$HERE/fixture
MODS=$(cd $FIX && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
fail() { echo "FAIL: $*"; tail -5 $T/*.log 2>/dev/null || true; exit 1; }

# ---- profile (no perf needed with --no-cost)
cp -r $FIX $T/prof
$BIN profile $T/prof --no-cost --out $T/toy.dlake || fail "profile"
grep -q '"has_costs": false' $T/toy.dlake || fail "profile did not record --no-cost"
echo "profile: $(python3 -c "import json;d=json.load(open('$T/toy.dlake'));print(len(d['modules']),'modules',d['fingerprint'])")"

# run the same subcommand in every node dir, concurrently; 0 iff all succeeded
all() { # all SUB DIRS
  local sub=$1; shift
  local pids=() rc=0
  for d in "$@"; do
    ( cd $d && timeout 180 $BIN $sub cfg.toml > $d.$sub.log 2>&1 ) &
    pids+=($!)
  done
  for p in "${pids[@]}"; do wait $p || rc=1; done
  return $rc
}

# ---- P2P: 3 peers
B=$T/p2p; PB=$((29000 + RANDOM % 500))
mkdir -p $B
ADDRS="127.0.0.1:$PB,127.0.0.1:$((PB + 1)),127.0.0.1:$((PB + 2))"
for i in 1 2 3; do cp -r $FIX $B/n$i; done
for i in 1 2 3; do
cat > $B/n$i/cfg.toml <<EOF
id = $i
worker_addr = [$(echo $ADDRS | sed 's/,/", "/g; s/^/"/; s/$/"/')]
n = 2
lean_project = "$B/n$i"
lean_dag = "$T/toy.dlake"
save_trace = "$B/n$i.dtrace"
EOF
done
all check $B/n1 $B/n2 $B/n3 || fail "p2p check"
grep -q "check ok" $B/n1.check.log || fail "p2p check printed nothing"
all build $B/n1 $B/n2 $B/n3 || fail "p2p build"
for m in $MODS; do
  f=.lake/build/lib/lean/${m//.//}.olean
  for i in 1 2 3; do [ -f $B/n$i/$f ] || fail "p2p: n$i has no $f"; done
done
for i in 1 2 3; do
  n=$(grep -o '"by":[0-9]*' $B/n$i.dtrace | sort -u | wc -l)
  [ "$n" = 3 ] || fail "p2p: n$i trace has records of $n nodes, expected 3"
done
echo "p2p: 3 peers built, every peer has every module and the whole trace"

# ---- a stale .dlake is refused, and says why
C=$T/stale; mkdir -p $C; cp -r $FIX $C/n1; cp $T/toy.dlake $C/old.dlake
echo '-- a changed source' >> $C/n1/Toy/A.lean
cat > $C/n1/cfg.toml <<EOF
id = 1
worker_addr = ["127.0.0.1:$((PB + 3))"]
lean_project = "$C/n1"
lean_dag = "$C/old.dlake"
EOF
if ( cd $C/n1 && timeout 30 $BIN check cfg.toml > $C/check.log 2>&1 ); then
  fail "check accepted a stale .dlake"
fi
grep -q "different project" $C/check.log || fail "stale .dlake not explained"
echo "stale .dlake: refused with the reason"

# ---- --no-cost still builds, and P2P warns that weighted scheduling is blind
D=$T/nocost; PD=$((30000 + RANDOM % 500))
mkdir -p $D
cp -r $FIX $D/n1
cat > $D/n1/cfg.toml <<EOF
id = 1
worker_addr = ["127.0.0.1:$PD"]
lean_project = "$D/n1"
lean_dag = "$T/toy.dlake"
EOF
all build $D/n1 || fail "p2p build with --no-cost"
grep -q "no-cost" $D/n1.build.log || fail "p2p did not warn about missing costs"
echo "--no-cost: warned and still built"

# ---- a broken project: every peer prints the compiler output and exits non-zero
E=$T/broken; PE=$((31000 + RANDOM % 500))
mkdir -p $E
cp -r $FIX $E/n1; cp -r $FIX $E/n2
echo 'theorem bad : (1 : Nat) = 2 := rfl' >> $E/n1/Toy/C.lean
cp $E/n1/Toy/C.lean $E/n2/Toy/C.lean
( cd $E/n1 && $BIN profile . --no-cost --out $E/toy.dlake ) || fail "profile of a broken project"
for i in 1 2; do
cat > $E/n$i/cfg.toml <<EOF
id = $i
worker_addr = ["127.0.0.1:$PE", "127.0.0.1:$((PE + 1))"]
n = 2
lean_project = "$E/n$i"
lean_dag = "$E/toy.dlake"
EOF
done
if all build $E/n1 $E/n2; then fail "a broken project build reported success"; fi
for i in 1 2; do
  log=$E/n$i.build.log
  grep -qs 'Toy.C failed to compile' $log || { tail -5 $log; fail "n$i has no compile feedback"; }
  grep -qs 'Type mismatch' $log || { tail -5 $log; fail "n$i has no compiler output"; }
  if grep -qs 'disconnected before finishing' $log; then
    tail -5 $log; fail "n$i saw a disconnect instead of the compiler feedback"
  fi
done
echo "broken project: every peer prints the module and compiler output, exits non-zero"

echo "dlake_e2e: ok"
