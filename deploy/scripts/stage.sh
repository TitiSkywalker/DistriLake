#!/bin/bash
# Run step 1: put a Lean project and its `.dlake` on every node, under
#   /srv/distrilake/<RUN>/project/          sources; .lake/packages -> /srv/distrilake/packages
#   /srv/distrilake/<RUN>/inputs/project.dlake
# The `.dlake` is made beforehand with `dlake profile` (theory/design.md), on any machine with a
# strong CPU; this script only checks it and ships one identical copy to every node, so the
# hello fingerprints agree.
#
#   usage: stage.sh RUN PROJECT_DIR PROJECT.dlake [NODES...]
#     NODES default: store n1 n2 n3 n4 n5 n6 n7 n8
#
# Only the sources travel (tens of MB). The prebuilt dependency packages (13 GB), if the project
# has any, are shared,
# not copied per run: the first staging links them once into /srv/distrilake/packages, using
# hard links from the node's /work/ns copy (or /xfer/packages.tar when a node has none).
set -euo pipefail
D=/data/liguchan/Lean/DistriLake
RUN=$1 PROJ=$(realpath "$2") DLAKE=$(realpath "$3"); shift 3
NODES=${*:-store n1 n2 n3 n4 n5 n6 n7 n8}
lx() { sg lxd -c "lxc $*"; }
[[ $RUN =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ && $RUN != packages ]] || {
  echo "RUN must be [A-Za-z0-9._-]+ and not 'packages'"; exit 1; }
[ -f "$PROJ/lakefile.toml" ] || { echo "$PROJ has no lakefile.toml"; exit 1; }

# the .dlake must be self-consistent: one cost per module, all positive, a schema version
python3 - "$DLAKE" <<'EOF'
import json, sys
d = json.load(open(sys.argv[1]))
assert d.get("version") == 2, f"unsupported .dlake version {d.get('version')}"
mods, costs = d["modules"], d["costs"]
assert set(mods) == set(costs), (
    f"{len(set(mods) - set(costs))} modules without cost, {len(set(costs) - set(mods))} costs "
    f"not in the DAG")
bad = [m for m, w in costs.items() if not isinstance(w, int) or w <= 0]
assert not bad, f"{len(bad)} non-positive costs"
print(f".dlake: {len(mods)} modules, costs {'measured' if d['has_costs'] else 'absent (--no-cost)'}, "
      f"fingerprint {d['fingerprint']}")
EOF

# the .dlake fingerprint covers .lake/packages, so link the shared packages only for a project
# that has them (and was profiled with them)
LINK=0; [ -d "$PROJ/.lake/packages" ] && LINK=1
TAR=$D/work/xfer/stage-$RUN.tar
echo "packing sources of $PROJ"
tar -C "$PROJ" --exclude=./.lake/packages --exclude=./.lake/build --exclude=./.git -cf $TAR .
du -sh $TAR | awk '{print "sources " $1}'
mkdir -p $D/work/xfer/stage-$RUN.inputs
cp "$DLAKE" $D/work/xfer/stage-$RUN.inputs/project.dlake

cat > $D/work/xfer/stage-$RUN.sh <<EOF
set -e
R=/srv/distrilake/$RUN
rm -rf \$R && mkdir -p \$R/project \$R/inputs \$R/results
tar -C \$R/project -xf /xfer/stage-$RUN.tar
cp /xfer/stage-$RUN.inputs/project.dlake \$R/inputs/
if [ $LINK = 1 ]; then
  if [ ! -d /srv/distrilake/packages ]; then
    if [ -d /work/ns/.lake/packages ]; then
      cp -al /work/ns/.lake/packages /srv/distrilake/packages
    else
      mkdir -p /srv/distrilake/packages
      tar -C /srv/distrilake/packages -xf /xfer/packages.tar --strip-components=1
    fi
  fi
  mkdir -p \$R/project/.lake
  ln -sfn /srv/distrilake/packages \$R/project/.lake/packages
fi
printf '%s ' \$(sha256sum \$R/inputs/project.dlake | cut -c1-12)
df -h / | tail -1 | awk '{print \$4 " free"}'
EOF
for n in $NODES; do lx exec $n -- bash /xfer/stage-$RUN.sh > /tmp/stage-$RUN-$n.log 2>&1 & done
fail=0
for job in $(jobs -p); do wait $job || fail=1; done
for n in $NODES; do echo "$n: $(tr '\n' ' ' < /tmp/stage-$RUN-$n.log)"; rm -f /tmp/stage-$RUN-$n.log; done
rm -rf $TAR $D/work/xfer/stage-$RUN.inputs $D/work/xfer/stage-$RUN.sh
[ $fail = 0 ] || { echo "staging failed on some node"; exit 1; }
echo "staged run '$RUN' on: $NODES"
