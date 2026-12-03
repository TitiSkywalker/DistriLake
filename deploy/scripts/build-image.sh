#!/bin/bash
# Build the DistriLake image and push it to the in-cluster dev registry (10.209.224.63:5000).
#   usage: build-image.sh [REF]      REF = git ref the binary is built from (default HEAD)
# Builds in a throwaway worktree with its own target dir, so a check-out that another
# session is editing is never touched. Run deploy/scripts/registry-setup.sh once first.
set -euo pipefail
D=/data/liguchan/Lean/DistriLake
REG=10.209.224.63:5000
REF=${1:-HEAD}
lx() { sg lxd -c "lxc $*"; }
TAG=${TAG:-$(git -C $D rev-parse --short $REF)}
W=$(mktemp -d); CTX=$(mktemp -d)
trap 'git -C $D worktree remove --force $W 2>/dev/null || true; rm -rf $W $CTX' EXIT

echo "building distrilake from $REF ($TAG)"
git -C $D worktree add -q --detach $W $REF
(cd $W/distrilake-rs && CARGO_TARGET_DIR=$W/target cargo build --release --quiet)

cp $D/deploy/image/Dockerfile $CTX/
cp $W/target/release/distrilake $CTX/
mkdir $CTX/project
tar -x -C $CTX/project -f $D/work/xfer/src.tar
tar -czf $CTX/../dl-ctx.tgz -C $CTX .
cat > $CTX/../unpack.sh <<'EOF'
set -e
rm -rf /tmp/dl-image && mkdir -p /tmp/dl-image
tar xzf /tmp/dl-ctx.tgz -C /tmp/dl-image
rm -f /tmp/dl-ctx.tgz
EOF
lx exec store -- rm -f /tmp/dl-ctx.tgz /tmp/unpack.sh /tmp/dl-remote.sh
lx file push $CTX/../dl-ctx.tgz store/tmp/dl-ctx.tgz
lx file push $CTX/../unpack.sh store/tmp/unpack.sh
lx exec store -- bash /tmp/unpack.sh
rm -f $CTX/../dl-ctx.tgz $CTX/../unpack.sh

lx exec store -- podman build -q -t $REG/distrilake:$TAG /tmp/dl-image
lx exec store -- podman push -q --tls-verify=false $REG/distrilake:$TAG
echo "pushed $REG/distrilake:$TAG"
