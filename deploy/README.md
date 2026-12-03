# Running DistriLake on the local k3s cluster

Nine LXD VMs: k3s server on `store` (`distrilake/role=manager`, 10.209.224.63),
agents on `n1`–`n8` (`distrilake/role=worker`). Everything for the project runs in
namespace `distrilake`.

## Image

`deploy/image/Dockerfile` builds a small image (182 MB): Ubuntu 24.04, `perf`
(linux-tools 6.8.0-151), the `distrilake` binary, the project sources at `/project`
and their DAG at `/project/dag.json`.
The big read-only inputs stay on the node and are mounted:

| Node path | In the pod | Mode |
|---|---|---|
| `/opt/elan` | `/opt/elan` | ro — the Lean toolchain (`.../bin/lean`) |
| `/work/ns/.lake/packages` | `/opt/dl/packages` | ro — prebuilt dependency oleans (13 GB) |

Inputs every node of a run must share (the hello rejects a mismatch):

| Input | Where | Source |
|---|---|---|
| DAG | `/project/dag.json` | generated at image build (`distrilake dag`), 2,659 modules |
| w(v) | `/inputs/costs.json` | mounted per run, e.g. a ConfigMap; no canonical file yet (a `distrilake costs` run will make it) |
| token | `$DISTRILAKE_TOKEN` | optional, from a Secret |

Node indices: workers are 2..N+1, peers 1..N, so an Indexed Job maps
`--node $((JOB_COMPLETION_INDEX + 2))` (worker) or `+ 1` (peer).

A pod copies `/project` into its writable workspace and symlinks
`.lake/packages -> /opt/dl/packages` before starting a build. Build outputs land in
an `emptyDir`, so every run starts cold.

## Build and push

```bash
deploy/scripts/registry-setup.sh          # once: registry + registries.yaml on all nodes
deploy/scripts/build-image.sh [REF]       # binary from REF (default HEAD), pushed as :<short sha>
```

`build-image.sh` builds in a throwaway worktree with its own target dir, so it never
touches a checkout another session is editing. Tag the image explicitly with
`TAG=dev build-image.sh` to avoid accumulating sha tags.

Registry: `10.209.224.63:5000`, plain HTTP, storage on `store:/var/lib/registry`.

## Note on measurements

Workers use the static CPU manager with `reserved-cpus=0`: a pod with integer CPU
requests equal to limits gets exclusive cores 1–7. `kernel.perf_event_paranoid=-1`
is persisted on all VMs. Bandwidth is not capped (`B` in the theory is unenforced).
