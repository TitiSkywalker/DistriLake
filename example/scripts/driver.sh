#!/usr/bin/env bash
# Run a Job template, and retry with a fresh run name while it fails.
#
# A retry must use a new name: the rendezvous/log/trace files a killed run leaves on the
# shared PVC belong to the pod's uid, so the account that drives the cluster cannot remove
# them, and a reused name would make the next pods rendezvous with the dead run's IPs.
#
# Environment (in addition to the placeholders render.sh needs):
#   TEMPLATE     manifest template, e.g. k8s/run-v4.yaml
#   RUN_PREFIX   job-name prefix, e.g. flt-16x4 (the attempt suffix is appended)
#   ATTEMPTS     number of attempts (default 8)
#   KUBECONFIG   standard kubectl selection, if not already in the environment
#   NAMESPACE    Kubernetes namespace (default lean-executors)
set -uo pipefail
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEMPLATE="${TEMPLATE:?set TEMPLATE, e.g. k8s/run-v4.yaml}"
RUN_PREFIX="${RUN_PREFIX:?set RUN_PREFIX, e.g. myrun}"
ATTEMPTS="${ATTEMPTS:-8}"
NAMESPACE="${NAMESPACE:-lean-executors}"
TAG="${TAG:-$(date +%m%d-%H%M)}"     # unique per driver run

for i in $(seq 1 "$ATTEMPTS"); do
  N="${RUN_PREFIX}-${TAG}a${i}"
  NAME="$N" "$HERE/render.sh" "$TEMPLATE" > "/tmp/$N.yaml"
  kubectl -n "$NAMESPACE" delete job "$N" --ignore-not-found >/dev/null 2>&1
  kubectl -n "$NAMESPACE" apply -f "/tmp/$N.yaml" >/dev/null || { echo "apply failed"; sleep 60; continue; }
  echo "$(date -Is) attempt $i: $N started"
  outcome=""
  for _ in $(seq 1 300); do
    sleep 60
    done_cond=$(kubectl -n "$NAMESPACE" get job "$N" -o jsonpath='{.status.conditions[?(@.type=="Complete")].status}' 2>/dev/null)
    failed_cond=$(kubectl -n "$NAMESPACE" get job "$N" -o jsonpath='{.status.conditions[?(@.type=="Failed")].status}' 2>/dev/null)
    [ "$done_cond" = "True" ] && { outcome=complete; break; }
    [ "$failed_cond" = "True" ] && { outcome=failed; break; }
  done
  if [ "$outcome" = complete ]; then
    echo "$(date -Is) $N COMPLETE"
    kubectl -n "$NAMESPACE" get job "$N" --no-headers 2>/dev/null
    exit 0
  fi
  echo "$(date -Is) $N ${outcome:-timeout}"
  kubectl -n "$NAMESPACE" delete job "$N" --ignore-not-found >/dev/null 2>&1
  sleep 120
done
echo "$(date -Is) all $ATTEMPTS attempts failed"
exit 1
