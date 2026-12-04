#!/bin/bash
# Supernodes (theory/protocol.md, "One Shortcut: Shared Disk") on tests/fixture: four
# workers in two groups that each share one project directory. Per module the manager must
# push the bundle once (to the other group's smallest index) and only notify the two
# companions; every worker must still end with every module. A node with a different
# partition is refused by the hello.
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
# group 1 (workers 2,3) shares $T/g1; group 2 (workers 4,5) shares $T/g2; the manager its own
mkdir -p $T/g1 $T/g2 $T/m
cp -r $FIX/. $T/g1/; cp -r $FIX/. $T/g2/; cp -r $FIX/. $T/m/
SUP='[[2, 3], [4, 5]]'

cfg() { # cfg file id root addr-keys...
  local f=$1 id=$2 root=$3; shift 3
  { printf 'protocol = "v2"\nid = %s\n' "$id"
    [ "$id" = 1 ] && printf 'workers = 4\nlisten = "127.0.0.1:%s"\n' "$PORT"
    [ "$id" = 1 ] || printf 'manager_addr = "127.0.0.1:%s"\n' "$PORT"
    printf 'n = 2\nsupernode = %s\nlean_project = "%s"\nlean_dag = "%s/toy.dlake"\n' "$SUP" "$root" "$T"
    printf 'save_trace = "%s/n%s.dtrace"\n' "$T" "$id"
  } > $f
}
PORT=$((32000 + RANDOM % 500)); CHECKPORT=$((PORT + 600))
cfg $T/m/cfg.toml 1 $T/m
cfg $T/g1/w2.toml 2 $T/g1
cfg $T/g1/w3.toml 3 $T/g1
cfg $T/g2/w4.toml 4 $T/g2
cfg $T/g2/w5.toml 5 $T/g2

all() { # all SUB PORT-OVERRIDE? -- run every node
  local sub=$1; shift
  local pids=() rc=0
  ( cd $T/m && timeout 120 $BIN $sub cfg.toml > $T/n1.$sub.log 2>&1 ) & pids+=($!)
  ( cd $T/g1 && timeout 120 $BIN $sub w2.toml > $T/n2.$sub.log 2>&1 ) & pids+=($!)
  ( cd $T/g1 && timeout 120 $BIN $sub w3.toml > $T/n3.$sub.log 2>&1 ) & pids+=($!)
  ( cd $T/g2 && timeout 120 $BIN $sub w4.toml > $T/n4.$sub.log 2>&1 ) & pids+=($!)
  ( cd $T/g2 && timeout 120 $BIN $sub w5.toml > $T/n5.$sub.log 2>&1 ) & pids+=($!)
  for p in "${pids[@]}"; do wait $p || rc=1; done
  return $rc
}

all check || fail "check with supernodes"
all build || fail "build with supernodes"

for m in $MODS; do
  f=".lake/build/lib/lean/${m//.//}.olean"
  [ -f "$T/g1/$f" ] || fail "group 1 has no $f"
  [ -f "$T/g2/$f" ] || fail "group 2 has no $f"
done
# one push per module (the other group's representative), two notices (both companions)
push=$(grep -c '"ev":"push"' $T/n1.events || true)
ready=$(grep -c '"ev":"ready"' $T/n1.events || true)
[ "$push" = 7 ] || fail "expected 7 pushes for 7 modules, got $push"
[ "$ready" = 14 ] || fail "expected 14 ready notices, got $ready"
echo "supernodes: 7 modules, $push push + $ready notices, both groups complete"

# a different (but internally valid) partition is refused by the hello; the same port and
# configs are reused, only worker 5's partition changes
sed 's/\[\[2, 3\], \[4, 5\]\]/[[2, 5], [3, 4]]/' $T/g2/w5.toml > $T/g2/w5.bad.toml
grep -q '\[\[2, 5\], \[3, 4\]\]' $T/g2/w5.bad.toml || fail "sed did not change the partition"
( cd $T/m && timeout 30 $BIN check cfg.toml > $T/bad.m.log 2>&1 ) & mgr=$!
sleep 1
if ( cd $T/g2 && timeout 20 $BIN check w5.bad.toml > $T/bad.w.log 2>&1 ); then
  fail "the manager accepted a node with a different supernode partition"
fi
kill $mgr 2>/dev/null || true; wait $mgr 2>/dev/null || true
grep -qi "supernode" $T/bad.w.log || fail "the refusal does not mention the partition"
echo "mismatched partition: refused"
echo "supernode_e2e: ok"
