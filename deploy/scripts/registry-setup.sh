#!/bin/bash
# One-time: run the dev registry on store and point every k3s node at it.
#   deploy/scripts/registry-setup.sh
set -euo pipefail
D=/data/liguchan/Lean/DistriLake
export KUBECONFIG=${KUBECONFIG:-$HOME/.kube/dl-k3s.yaml}
export PATH=$HOME/.local/bin:$PATH
lx() { sg lxd -c "lxc $*"; }

kubectl apply -f $D/deploy/k8s/registry.yaml
kubectl -n distrilake rollout status deploy/registry --timeout=180s
curl -sf http://10.209.224.63:5000/v2/ >/dev/null && echo "registry: http://10.209.224.63:5000 ok"

for vm in store n1 n2 n3 n4 n5 n6 n7 n8; do
  lx file push --create-dirs $D/deploy/k8s/registries.yaml $vm/etc/rancher/k3s/registries.yaml
done
lx exec store -- systemctl restart k3s
for i in 1 2 3 4 5 6 7 8; do lx exec n$i -- systemctl restart k3s-agent & done; wait
for t in $(seq 60); do
  [ "$(kubectl get nodes --no-headers 2>/dev/null | grep -c ' Ready ')" -ge 9 ] && break; sleep 3
done
kubectl get nodes --no-headers | awk '{print $1, $2}' | tr '\n' ' '; echo
