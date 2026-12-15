#!/usr/bin/env bash
# Render a manifest template: replace every __PLACEHOLDER__ with the value of the same
# environment variable, and fail if any placeholder is left. Prints the rendered YAML.
#
#   NAME=myrun IMAGE=registry.example.com/dlake:v1 PEERS=16 SLOTS=4 \
#   PVC=shared-storage DATA_DIR=/stage/proj SECRET_KEY=shared-secret \
#   scripts/render.sh k8s/run-v4.yaml | kubectl apply -f -
set -euo pipefail
T="${1:?usage: render.sh TEMPLATE}"
OUT=$(cat "$T")
for v in NAME NAMESPACE IMAGE PEERS SLOTS PVC NODEPOOL DATA_DIR SECRET_KEY SCRATCH \
         EPHEMERAL_REQ EPHEMERAL_LIM; do
  val="${!v:-}"
  [ -n "$val" ] || continue
  OUT="${OUT//__${v}__/$val}"
done
if printf '%s\n' "$OUT" | grep -qE '__[A-Z_]+__'; then
  printf '%s\n' "$OUT" | grep -oE '__[A-Z_]+__' | sort -u | while read -r miss; do
    echo "render: $miss is not set" >&2
  done
  exit 1
fi
printf '%s\n' "$OUT"
