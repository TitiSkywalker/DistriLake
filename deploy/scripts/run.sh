#!/bin/bash
# Run step 2: start a staged run on the cluster, wait for it, collect the traces, clean up.
#   usage: run.sh RUN PROTOCOL WORKERS [--n JOBS] [--t SECONDS] [--measure] [--keep]
# RUN must already be staged on every node (stage.sh). Protocols v1-v4: v1-v3 start a manager
# plus WORKERS workers (run.yaml), v4 starts WORKERS peers (run-v4.yaml).
# Results land in results/k8s/<RUN>/; --keep leaves the pods for inspection.
set -euo pipefail
D=/data/liguchan/Lean/DistriLake
export KUBECONFIG=${KUBECONFIG:-$HOME/.kube/dl-k3s.yaml} PATH=$HOME/.local/bin:$PATH
lx() { sg lxd -c "lxc $*"; }

export RUN=$1 PROTOCOL=$2 WORKERS=$3; shift 3
export IMAGE=${IMAGE:-10.209.224.63:5000/distrilake:dev} CPU=${CPU:-6} MEMORY=${MEMORY:-24Gi}
N_SET="" T="" MEASURE="" KEEP=0
while [ $# -gt 0 ]; do
  case $1 in
    --n) N_SET=$2; shift 2 ;;
    --t) T=$2; shift 2 ;;
    --measure) MEASURE="measure = true"; shift ;;
    --keep) KEEP=1; shift ;;
    *) echo "unknown option $1"; exit 1 ;;
  esac
done
[[ $RUN =~ ^[a-z0-9]([a-z0-9-]*[a-z0-9])?$ ]] || { echo "RUN must be lowercase letters, digits, '-'"; exit 1; }
[[ $PROTOCOL =~ ^[1234]$ ]] || { echo "PROTOCOL must be 1, 2, 3 or 4"; exit 1; }
export T MEASURE
# config keys, one per line, by protocol (theory/design.md)
MANAGER_KEYS=""; [ "$PROTOCOL" = 3 ] && MANAGER_KEYS="t = ${T:-0.1}"
WORKER_KEYS=""; [ "$PROTOCOL" != 1 ] && WORKER_KEYS="n = ${N_SET:-8}"
[ -n "$MEASURE" ] && WORKER_KEYS="$WORKER_KEYS
$MEASURE"
export MANAGER_KEYS WORKER_KEYS

# fill in only our variables; shell expressions like $((JOB_COMPLETION_INDEX + 2)) stay as they are
VARS='${RUN} ${PROTOCOL} ${WORKERS} ${IMAGE} ${CPU} ${MEMORY} ${MANAGER_KEYS} ${WORKER_KEYS}'
OUT=$D/results/k8s/$RUN; rm -rf $OUT; mkdir -p $OUT   # a rerun must not mix with old results
TEMPLATE=run.yaml; [ "$PROTOCOL" = 4 ] && TEMPLATE=run-v4.yaml
envsubst "$VARS" < $D/deploy/k8s/$TEMPLATE > $OUT/run.yaml

kubectl delete -n distrilake job,svc -l run=$RUN --ignore-not-found --wait >/dev/null
echo "starting run $RUN: protocol v$PROTOCOL, $WORKERS $([ $PROTOCOL = 4 ] && echo peers || echo workers), image $IMAGE"
T0=$(date +%s)
kubectl apply -f $OUT/run.yaml

# v1-v3: the build ends when the manager's Job ends; v4: when every peer has ended (fail-fast:
# one failed peer fails the run)
if [ "$PROTOCOL" = 4 ]; then JOB=dl-$RUN-peers NEED=$WORKERS; else JOB=dl-$RUN-manager NEED=1; fi
while :; do
  ok=$(kubectl -n distrilake get job $JOB -o jsonpath='{.status.succeeded}' 2>/dev/null)
  bad=$(kubectl -n distrilake get job $JOB -o jsonpath='{.status.failed}' 2>/dev/null)
  [ "${ok:-0}" -ge $NEED ] && { STATUS=succeeded; break; }
  [ "${bad:-0}" -ge 1 ] && { STATUS=failed; break; }
  sleep 5
done
[ "$PROTOCOL" = 4 ] || kubectl -n distrilake wait --for=condition=complete job/dl-$RUN-workers \
  --timeout=120s >/dev/null 2>&1 || true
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
