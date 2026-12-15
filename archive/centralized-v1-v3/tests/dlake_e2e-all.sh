#!/bin/bash
# End-to-end of the `dlake profile|check|build` API (theory/design.md) on tests/fixture,
# one host, real lean: protocol v1 (manager + 3 workers) and v4 (3 peers), the trace merge
# (every node ends with all nodes' records), a stale .dlake, and the --no-cost warning of v3.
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
all() { # all SUB DIR...
  local sub=$1; shift
  local pids=() rc=0
  for d in "$@"; do
    ( cd $d && timeout 180 $BIN $sub cfg.toml > $d.$sub.log 2>&1 ) &
    pids+=($!)
  done
  for p in "${pids[@]}"; do wait $p || rc=1; done
  return $rc
}

# ---- v1: manager + 3 workers
A=$T/v1; PA=$((28000 + RANDOM % 500))
mkdir -p $A
for i in 1 2 3 4; do cp -r $FIX $A/n$i; done
cat > $A/n1/cfg.toml <<EOF
protocol = "v1"
id = 1
workers = 3
listen = "127.0.0.1:$PA"
lean_project = "$A/n1"
lean_dag = "$T/toy.dlake"
save_trace = "$A/n1.dtrace"
EOF
for i in 2 3 4; do
cat > $A/n$i/cfg.toml <<EOF
protocol = "v1"
id = $i
manager_addr = "127.0.0.1:$PA"
lean_project = "$A/n$i"
lean_dag = "$T/toy.dlake"
save_trace = "$A/n$i.dtrace"
EOF
done
all check $A/n1 $A/n2 $A/n3 $A/n4 || fail "v1 check"
grep -q "check ok" $A/n1.check.log || fail "v1 check printed nothing"
all build $A/n1 $A/n2 $A/n3 $A/n4 || fail "v1 build"
for m in $MODS; do
  f=.lake/build/lib/lean/${m//.//}.olean
  # the manager only coordinates (protocol.md V1); every worker ends with a full copy
  for i in 2 3 4; do [ -f $A/n$i/$f ] || fail "v1: n$i has no $f"; done
done
for i in 1 2 3 4; do
  n=$(grep -o '"by":[0-9]*' $A/n$i.dtrace | sort -u | wc -l)
  [ "$n" = 4 ] || fail "v1: n$i trace has records of $n nodes, expected 4"
done
echo "v1: 4 nodes built, every node has every module and the whole trace"

# ---- v4: 3 peers
B=$T/v4; PB=$((29000 + RANDOM % 500))
mkdir -p $B
ADDRS="127.0.0.1:$PB,127.0.0.1:$((PB + 1)),127.0.0.1:$((PB + 2))"
for i in 1 2 3; do cp -r $FIX $B/n$i; done
for i in 1 2 3; do
cat > $B/n$i/cfg.toml <<EOF
protocol = "v4"
id = $i
worker_addr = [$(echo $ADDRS | sed 's/,/", "/g; s/^/"/; s/$/"/')]
n = 2
lean_project = "$B/n$i"
lean_dag = "$T/toy.dlake"
save_trace = "$B/n$i.dtrace"
EOF
done
all check $B/n1 $B/n2 $B/n3 || fail "v4 check"
all build $B/n1 $B/n2 $B/n3 || fail "v4 build"
for i in 1 2 3; do
  n=$(grep -o '"by":[0-9]*' $B/n$i.dtrace | sort -u | wc -l)
  [ "$n" = 3 ] || fail "v4: n$i trace has records of $n nodes, expected 3"
done
echo "v4: 3 peers built, every peer has the whole trace"

# ---- a stale .dlake is refused, and says why
C=$T/stale; mkdir -p $C; cp -r $FIX $C/n1; cp $T/toy.dlake $C/old.dlake
echo '-- a changed source' >> $C/n1/Toy/A.lean
cat > $C/n1/cfg.toml <<EOF
protocol = "v1"
id = 1
workers = 1
listen = "127.0.0.1:$((PB + 3))"
lean_project = "$C/n1"
lean_dag = "$C/old.dlake"
EOF
if ( cd $C/n1 && timeout 30 $BIN check cfg.toml > $C/check.log 2>&1 ); then
  fail "check accepted a stale .dlake"
fi
grep -q "different project" $C/check.log || fail "stale .dlake not explained"
echo "stale .dlake: refused with the reason"

# ---- v3 without measured costs warns
D=$T/nocost; PD=$((30000 + RANDOM % 500))
mkdir -p $D
for i in 1 2; do cp -r $FIX $D/n$i; done
cat > $D/n1/cfg.toml <<EOF
protocol = "v3"
id = 1
workers = 1
listen = "127.0.0.1:$PD"
lean_project = "$D/n1"
lean_dag = "$T/toy.dlake"
EOF
cat > $D/n2/cfg.toml <<EOF
protocol = "v3"
id = 2
manager_addr = "127.0.0.1:$PD"
n = 2
lean_project = "$D/n2"
lean_dag = "$T/toy.dlake"
EOF
all build $D/n1 $D/n2 || fail "v3 build"
grep -q "no-cost" $D/n1.build.log || fail "v3 did not warn about missing costs"
echo "v3 with --no-cost: warned and still built"

echo "dlake_e2e: ok"
