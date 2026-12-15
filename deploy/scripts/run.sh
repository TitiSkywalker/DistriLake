#!/bin/bash
# Run step 2: start a staged P2P run on the cluster, wait for it, collect the traces, clean up.
#   usage: run.sh RUN PEERS [--n JOBS] [--keep]
# RUN must already be staged on every node (stage.sh). The P2P Job starts PEERS peer pods
# (run-p2p.yaml). Results land in results/k8s/<RUN>/; --keep leaves the pods for inspection.
set -euo pipefail
D=/data/liguchan/Lean/DistriLake
export KUBECONFIG=${KUBECONFIG:-$HOME/.kube/dl-k3s.yaml} PATH=$HOME/.local/bin:$PATH
lx() { sg lxd -c "lxc $*"; }

export RUN=$1 WORKERS=$2; shift 2
export IMAGE=${IMAGE:-10.209.224.63:5000/distrilake:dev} CPU=${CPU:-6} MEMORY=${MEMORY:-24Gi}
N_SET="" KEEP=0
while [ $# -gt 0 ]; do
  case $1 in
    --n) N_SET=$2; shift 2 ;;
    --keep) KEEP=1; shift ;;
    *) echo "unknown option $1"; exit 1 ;;
  esac
done
[[ $RUN =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?$ ]] || { echo "RUN must be lowercase letters, digits, '-'"; exit 1; }
WORKER_KEYS="n = ${N_SET:-8}"
export WORKER_KEYS

# fill in only our variables; shell expressions like $((JOB_COMPLETION_INDEX + 1)) stay as they are
VARS='${RUN} ${WORKERS} ${IMAGE} ${CPU} ${MEMORY} ${WORKER_KEYS}'
OUT=$D/results/k8s/$RUN; rm -rf $OUT; mkdir -p $OUT   # a rerun must not mix with old results
envsubst "$VARS" < $D/deploy/k8s/run-p2p.yaml > $OUT/run.yaml

kubectl delete -n distrilake job,svc -l run=$RUN --ignore-not-found --wait >/dev/null
echo "starting run $RUN: P2P, $WORKERS peers, image $IMAGE"
T0=$(date +%s)
kubectl apply -f $OUT/run.yaml

# The build ends when every peer has ended (fail-fast: one failed peer fails the run)
JOB=dl-$RUN-peers NEED=$WORKERS
while :; do
  ok=$(kubectl -n distrilake get job $JOB -o jsonpath='{.status.succeeded}' 2>/dev/null)
  bad=$(kubectl -n distrilake get job $JOB -o jsonpath='{.status.failed}' 2>/dev/null)
  [ "${ok:-0}" -ge $NEED ] && { STATUS=succeeded; break; }
  [ "${bad:-0}" -ge 1 ] && { STATUS=failed; break; }
  sleep 5
done
echo "run $RUN $STATUS after $(( $(date +%s) - T0 )) s"

# collect: pod logs from the API, merged traces from each node's /srv/distrilake/<RUN>/results
for p in $(kubectl -n distrilake get pods -l run=$RUN -o name); do
  kubectl -n distrilake logs $p > $OUT/$(basename $p).log 2>&1 || true
done
for n in $(kubectl -n distrilake get pods -l run=$RUN -o jsonpath='{.items[*].spec.nodeName}' | tr ' ' '\n' | sort -u); do
  lx exec $n -- tar -C /srv/distrilake/$RUN/results -cf - . | tar -C $OUT -xf -
done
kubectl -n distrilake get pods -l run=$RUN -o wide > $OUT/pods.txt
echo "results in $OUT"

[ $KEEP = 1 ] || kubectl delete -n distrilake job,svc -l run=$RUN --wait >/dev/null
[ $STATUS = succeeded ]
