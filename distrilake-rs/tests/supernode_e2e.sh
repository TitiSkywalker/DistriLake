#!/bin/bash
# Supernodes (theory/protocol.md, "One Shortcut: Shared Disk") on tests/fixture: four peers
# in two groups that each share one project directory. Per module the builder must send the
# bundle once (to the other group's smallest index) and only notify the two companions; every
# peer must still end with every module. A peer with a different partition is refused by the
# hello.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=$HERE/../target/release/distrilake
LEAN=${LEAN:-/data/liguchan/.elan/toolchains/leanprover--lean4---v4.34.0-rc2/bin/lean}
T=$(mktemp -d); trap 'kill $(jobs -p) 2>/dev/null || true; [ -n "${KEEP:-}" ] || rm -rf $T' EXIT
FIX=$HERE/fixture
MODS=$(cd $FIX && find Toy Toy.lean -name '*.lean' | sed 's/\.lean$//; s#/#.#g' | sort)
fail() { echo "FAIL: $*"; tail -4 $T/*.log 2>/dev/null || true; exit 1; }

cp -r $FIX $T/prof
$BIN profile $T/prof --no-cost --out $T/toy.dlake >/dev/null 2>&1 || fail "profile"
# group 1 (peers 1,2) shares $T/g1; group 2 (peers 3,4) shares $T/g2
mkdir -p $T/g1 $T/g2
cp -r $FIX/. $T/g1/; cp -r $FIX/. $T/g2/
PORT=$((32000 + RANDOM % 500))
ADDRS='"127.0.0.1:'$PORT'","127.0.0.1:'$((PORT+1))'","127.0.0.1:'$((PORT+2))'","127.0.0.1:'$((PORT+3))'"'

cfg() { # cfg file id root
  cat > $1 <<EOF
id = $2
worker_addr = [$ADDRS]
n = 2
supernode = [[1, 2], [3, 4]]
lean_project = "$3"
lean_dag = "$T/toy.dlake"
save_trace = "$T/n$2.dtrace"
EOF
}
cfg $T/n1.toml 1 $T/g1
cfg $T/n2.toml 2 $T/g1
cfg $T/n3.toml 3 $T/g2
cfg $T/n4.toml 4 $T/g2

all() { # all SUB -> 0 iff every peer succeeded
  local sub=$1 rc=0
  ( cd $T/g1 && timeout 120 $BIN $sub $T/n1.toml > $T/n1.$sub.log 2>&1 ) & local p1=$!
  ( cd $T/g1 && timeout 120 $BIN $sub $T/n2.toml > $T/n2.$sub.log 2>&1 ) & local p2=$!
  ( cd $T/g2 && timeout 120 $BIN $sub $T/n3.toml > $T/n3.$sub.log 2>&1 ) & local p3=$!
  ( cd $T/g2 && timeout 120 $BIN $sub $T/n4.toml > $T/n4.$sub.log 2>&1 ) & local p4=$!
  wait $p1 || rc=1
  wait $p2 || rc=1
  wait $p3 || rc=1
  wait $p4 || rc=1
  return $rc
}

all check || fail "check with supernodes"
all build || fail "build with supernodes"

for m in $MODS; do
  f=".lake/build/lib/lean/${m//.//}.olean"
  [ -f "$T/g1/$f" ] || fail "group 1 has no $f"
  [ -f "$T/g2/$f" ] || fail "group 2 has no $f"
done
# one network bundle per module (the other group's representative) and two notices per module
bundle=$(grep -h '"ev":"bundle"' $T/n*.events | wc -l)
ready=$(grep -h '"ev":"ready"' $T/n*.events | wc -l)
[ "$bundle" = 7 ] || fail "expected 7 bundle transfers for 7 modules, got $bundle"
[ "$ready" = 14 ] || fail "expected 14 ready notices, got $ready"
echo "supernodes: 7 modules, $bundle bundle transfer + $ready notices, both groups complete"

# a different (but internally valid) partition is refused by the hello; peers 1..3 keep the
# correct configs, peer 4 only changes its partition
sed 's/\[\[1, 2\], \[3, 4\]\]/[[1, 4], [2, 3]]/' $T/n4.toml > $T/n4.bad.toml
grep -q '\[\[1, 4\], \[2, 3\]\]' $T/n4.bad.toml || fail "sed did not change the partition"
( cd $T/g1 && timeout 30 $BIN check $T/n1.toml > $T/bad.n1.log 2>&1 ) & p1=$!
( cd $T/g1 && timeout 30 $BIN check $T/n2.toml > $T/bad.n2.log 2>&1 ) & p2=$!
( cd $T/g2 && timeout 30 $BIN check $T/n3.toml > $T/bad.n3.log 2>&1 ) & p3=$!
sleep 1
if ( cd $T/g2 && timeout 30 $BIN check $T/n4.bad.toml > $T/bad.log 2>&1 ); then
  fail "a peer accepted a node with a different supernode partition"
fi
for p in $p1 $p2 $p3; do kill $p 2>/dev/null || true; wait $p 2>/dev/null || true; done
grep -qi "supernode" $T/bad.log || fail "the refusal does not mention the partition"
echo "mismatched partition: refused"
echo "supernode_e2e: ok"
