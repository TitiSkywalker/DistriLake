#!/bin/bash
# Run step 1: put a Lean project and its DAG and w(v) on every node, under
#   /srv/distrilake/<RUN>/project/            sources; .lake/packages -> /srv/distrilake/packages
#   /srv/distrilake/<RUN>/inputs/dag.json
#   /srv/distrilake/<RUN>/inputs/costs.json
# The DAG and costs are made beforehand (distrilake dag / distrilake costs, on any machine);
# this script checks that they cover the same modules and ships one identical copy of both.
#
#   usage: stage.sh RUN PROJECT_DIR DAG.json COSTS.json [NODES...]
#     NODES default: store n1 n2 n3 n4 n5 n6 n7 n8
#
# Only the sources travel (tens of MB). The prebuilt dependency packages (13 GB) are shared,
# not copied per run: the first staging links them once into /srv/distrilake/packages, using
# hard links from the node's /work/ns copy (or /xfer/packages.tar when a node has none).
set -euo pipefail
D=/data/liguchan/Lean/DistriLake
RUN=$1 PROJ=$(realpath "$2") DAG=$(realpath "$3") COSTS=$(realpath "$4"); shift 4
NODES=${*:-store n1 n2 n3 n4 n5 n6 n7 n8}
lx() { sg lxd -c "lxc $*"; }
[[ $RUN =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ && $RUN != packages ]] || {
  echo "RUN must be [A-Za-z0-9._-]+ and not 'packages'"; exit 1; }
[ -f "$PROJ/lakefile.toml" ] || { echo "$PROJ has no lakefile.toml"; exit 1; }

# the DAG and the costs must name the same modules, every cost positive
python3 - "$DAG" "$COSTS" <<'EOF'
import json, sys
dag, costs = (json.load(open(p)) for p in sys.argv[1:3])
d, c = set(dag), set(costs)
bad = [m for m in c if not (isinstance(costs[m], (int, float)) and costs[m] > 0)]
if d != c or bad:
    sys.exit(f"inputs disagree: {len(d - c)} DAG modules without cost, "
             f"{len(c - d)} costs not in DAG, {len(bad)} non-positive costs")
print(f"inputs: {len(d)} modules, DAG and costs agree")
EOF

TAR=$D/work/xfer/stage-$RUN.tar
echo "packing sources of $PROJ"
tar -C "$PROJ" --exclude=./.lake/packages --exclude=./.lake/build --exclude=./.git -cf $TAR .
du -sh $TAR | awk '{print "sources " $1}'
mkdir -p $D/work/xfer/stage-$RUN.inputs
cp "$DAG" $D/work/xfer/stage-$RUN.inputs/dag.json
cp "$COSTS" $D/work/xfer/stage-$RUN.inputs/costs.json

cat > $D/work/xfer/stage-$RUN.sh <<EOF
set -e
R=/srv/distrilake/$RUN
rm -rf \$R && mkdir -p \$R/project \$R/inputs
tar -C \$R/project -xf /xfer/stage-$RUN.tar
cp /xfer/stage-$RUN.inputs/dag.json /xfer/stage-$RUN.inputs/costs.json \$R/inputs/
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
printf '%s ' \$(sha256sum \$R/inputs/dag.json \$R/inputs/costs.json | cut -c1-12)
df -h / | tail -1 | awk '{print \$4 " free"}'
EOF
for n in $NODES; do lx exec $n -- bash /xfer/stage-$RUN.sh > /tmp/stage-$RUN-$n.log 2>&1 & done
fail=0
for job in $(jobs -p); do wait $job || fail=1; done
for n in $NODES; do echo "$n: $(tr '\n' ' ' < /tmp/stage-$RUN-$n.log)"; rm -f /tmp/stage-$RUN-$n.log; done
rm -rf $TAR $D/work/xfer/stage-$RUN.inputs $D/work/xfer/stage-$RUN.sh
[ $fail = 0 ] || { echo "staging failed on some node"; exit 1; }
echo "staged run '$RUN' on: $NODES"
