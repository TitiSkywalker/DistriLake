# Running DistriLake on the local k3s cluster

Nine LXD VMs: k3s server on `store` (`distrilake/role=manager`, 10.209.224.63),
agents on `n1`–`n8` (`distrilake/role=worker`). Everything for the project runs in
namespace `distrilake`.

## Image

`deploy/image/Dockerfile` builds a small image (182 MB): Ubuntu 24.04, `perf`
(linux-tools 6.8.0-151), the `distrilake` binary and the project sources at `/project`.
The big read-only inputs stay on the node and are mounted:

| Node path | In the pod | Mode |
|---|---|---|
| `/opt/elan` | `/opt/elan` | ro — the Lean toolchain (`.../bin/lean`) |
| `/work/ns/.lake/packages` | `/opt/dl/packages` | ro — prebuilt dependency oleans (13 GB) |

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
