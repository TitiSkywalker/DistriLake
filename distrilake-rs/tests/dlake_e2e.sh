#!/bin/bash
# End-to-end of the `dlake profile|check|build` API (doc/interface.md) on tests/fixture, one
# host, real lean/Lake: the P2P protocol with 3 peers, the trace merge (every peer ends with all
# peers' records), incremental cache reuse, check/build with a stale .dlake, `lake build` seeing
# the distributed outputs as current, and the --no-cost warning.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$HERE/../target/release/distrilake
LEAN=${LEAN:-/data/liguchan/.elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean}
LAKE=${LAKE:-$(dirname "$LEAN")/lake}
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
  for f in .lake/build/lib/lean/${m//.//}.olean \
           .lake/build/lib/lean/${m//.//}.ilean \
           .lake/build/lib/lean/${m//.//}.trace \
           .lake/build/ir/${m//.//}.c; do
    for i in 1 2 3; do [ -f $B/n$i/$f ] || fail "p2p: n$i has no $f"; done
  done
done
for i in 1 2 3; do
  out=$(cd $B/n$i && PATH="$(dirname "$LEAN"):$PATH" timeout 120 "$LAKE" build 2>&1) \
    || fail "lake build on n$i failed after DistriLake"
  if printf '%s\n' "$out" | grep -q 'Built '; then
    printf '%s\n' "$out" | tail -10
    fail "lake build recompiled on n$i after DistriLake"
  fi
done
for i in 1 2 3; do
  n=$(grep -o '"by":[0-9]*' $B/n$i.dtrace | sort -u | wc -l)
  [ "$n" = 3 ] || fail "p2p: n$i trace has records of $n nodes, expected 3"
done
echo "p2p: 3 peers built, every peer has every module and the whole trace"

# ---- incremental rebuild: the .dlake records all bundles; editing one module reuses the rest
python3 - <<PY
import json
d = json.load(open('$T/toy.dlake'))
assert len(d['bundles']) == 7, len(d['bundles'])
assert all(b['hash']
           and any(f.endswith('.olean') for f in b['files'])
           and any(f.endswith('.ilean') for f in b['files'])
           and any(f.endswith('.trace') for f in b['files'])
           and any(f.endswith('.c') for f in b['files'])
           for b in d['bundles'].values())
PY
for i in 1 2 3; do echo '-- edited' >> $B/n$i/Toy/F.lean; done
all build $B/n1 $B/n2 $B/n3 || fail "p2p incremental build"
python3 - <<PY
import json
for i in (1, 2, 3):
    ev = [json.loads(line) for line in open('$B/n%d.dtrace' % i)]
    runs = [e for e in ev if e['ev'] == 'run']
    assert runs and all(e.get('cached') == 5 for e in runs), runs
    compiled = {e['m'] for e in ev if e['ev'] == 'compile'}
    assert compiled == {'Toy.F', 'Toy'}, compiled
PY
for i in 1 2 3; do
  for m in $MODS; do
    for f in .lake/build/lib/lean/${m//.//}.olean \
             .lake/build/lib/lean/${m//.//}.ilean \
             .lake/build/lib/lean/${m//.//}.trace \
             .lake/build/ir/${m//.//}.c; do
      [ -f $B/n$i/$f ] || fail "incremental: n$i lost cached $f"
    done
  done
done
echo "incremental: edited Toy/F.lean, rebuilt only Toy.F and Toy; five modules stayed cached"

# ---- a stale .dlake is planned by check without being rewritten; build then refreshes it
C=$T/stale; mkdir -p $C; cp -r $FIX $C/n1; cp $T/toy.dlake $C/old.dlake
echo '-- a changed source' >> $C/n1/Toy/A.lean
cat > $C/n1/cfg.toml <<EOF
id = 1
worker_addr = ["127.0.0.1:$((PB + 3))"]
lean_project = "$C/n1"
lean_dag = "$C/old.dlake"
EOF
cp $C/old.dlake $C/before.dlake
( cd $C/n1 && timeout 30 $BIN check cfg.toml > $C/check.log 2>&1 ) || fail "check refused a stale .dlake"
grep -q "check ok" $C/check.log || fail "check printed nothing"
cmp -s $C/old.dlake $C/before.dlake || fail "check rewrote the .dlake"
( cd $C/n1 && timeout 180 $BIN build cfg.toml > $C/build.log 2>&1 ) || fail "build with a stale .dlake"
( cd $C/n1 && timeout 30 $BIN check cfg.toml > $C/check2.log 2>&1 ) || fail "check after the refreshed build"
python3 - <<PY
import json
d = json.load(open('$C/old.dlake'))
assert len(d['bundles']) == 7, len(d['bundles'])
PY
echo "stale .dlake: check planned it without rewriting, build refreshed it"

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
