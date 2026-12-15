#!/usr/bin/env bash
# Copy an image from Docker Hub to a private registry (e.g. an ACR), optionally through a
# Docker Hub mirror. Run it on a host with docker, a fast path to the destination registry
# and, when the registry needs it, credentials in the environment; never store them.
#
#   SRC=user/repo:tag DST_REGISTRY=registry.example.com DST_NAMESPACE=team/lean \
#   DST_USER=... DST_PASSWORD=... scripts/push-image.sh
#
# environment:
#   SRC             Docker Hub image, e.g. user/repo:tag
#   DST_REGISTRY    destination registry host
#   DST_NAMESPACE   repository prefix in the destination, e.g. team/lean
#   MIRROR          Docker Hub mirror (default docker.1ms.run); use docker.io when the host
#                   can reach Docker Hub directly
#   DST_USER/DST_PASSWORD  optional; when set the script logs in for the push
set -euo pipefail
SRC="${SRC:?set SRC=user/repo:tag}"
DST_REGISTRY="${DST_REGISTRY:?set DST_REGISTRY}"
DST_NAMESPACE="${DST_NAMESPACE:?set DST_NAMESPACE}"
MIRROR="${MIRROR:-docker.1ms.run}"
TAG="${SRC##*:}"; REPO="${SRC%%:*}"
NAME="${REPO##*/}"
DST="$DST_REGISTRY/$DST_NAMESPACE/$NAME:$TAG"

echo "== pull $MIRROR/$SRC"
ok=0
for i in 1 2 3 4 5 6; do
  if docker pull "$MIRROR/$SRC"; then ok=1; break; fi
  echo "   attempt $i failed, retrying (mirror corruption is transient)"
  sleep 5
done
[ "$ok" = 1 ] || { echo "pull failed"; exit 1; }

if [ -n "${DST_USER:-}" ] && [ -n "${DST_PASSWORD:-}" ]; then
  printf '%s' "$DST_PASSWORD" | docker login -u "$DST_USER" --password-stdin "$DST_REGISTRY" >/dev/null
fi

echo "== tag + push $DST"
docker tag "$MIRROR/$SRC" "$DST"
docker push "$DST"
