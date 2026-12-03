#!/bin/bash
# Setup: build the DistriLake image (Lean toolchain + distrilake binary) and push it to the
# in-cluster dev registry (10.209.224.63:5000).
#   usage: build-image.sh [REF]      REF = git ref the binary is built from (default HEAD)
# The binary is built in a throwaway worktree with its own target dir, so a checkout another
# session is editing is never touched. Run deploy/scripts/registry-setup.sh once first.
# No project, DAG or costs go into the image: those are staged per run (stage.sh).
set -euo pipefail
D=/data/liguchan/Lean/DistriLake
REG=10.209.224.63:5000
REF=${1:-HEAD}
lx() { sg lxd -c "lxc $*"; }
TAG=${TAG:-$(git -C $D rev-parse --short $REF)}
W=$(mktemp -d)
trap 'git -C $D worktree remove --force $W 2>/dev/null || true; rm -rf $W' EXIT

echo "building distrilake from $REF ($TAG)"
git -C $D worktree add -q --detach $W $REF
(cd $W/distrilake-rs && CARGO_TARGET_DIR=$W/target cargo build --release --quiet)

# build context on store; the 2.9 GB toolchain comes from the /xfer mount, not over lxc
cat > $W/prepare.sh <<'EOF'
set -e
rm -rf /tmp/dl-image && mkdir -p /tmp/dl-image/toolchain
tar -x -C /tmp/dl-image/toolchain -f /xfer/toolchain.tar
mv /tmp/dl-distrilake /tmp/dl-image/distrilake
mv /tmp/dl-Dockerfile /tmp/dl-image/Dockerfile
EOF
lx exec store -- rm -f /tmp/dl-distrilake /tmp/dl-Dockerfile /tmp/dl-prepare.sh
lx file push $W/target/release/distrilake store/tmp/dl-distrilake
lx file push $D/deploy/image/Dockerfile store/tmp/dl-Dockerfile
lx file push $W/prepare.sh store/tmp/dl-prepare.sh
lx exec store -- bash /tmp/dl-prepare.sh

lx exec store -- podman build -q -t $REG/distrilake:$TAG /tmp/dl-image
lx exec store -- podman push -q --tls-verify=false $REG/distrilake:$TAG
lx exec store -- rm -rf /tmp/dl-image /tmp/dl-prepare.sh
lx exec store -- podman image prune -f >/dev/null
echo "pushed $REG/distrilake:$TAG"
