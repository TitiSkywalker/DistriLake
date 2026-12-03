# Running DistriLake on the local k3s cluster

Nine LXD VMs: k3s server on `store` (`distrilake/role=manager`, 10.209.224.63),
agents on `n1`–`n8` (`distrilake/role=worker`). Project pods run in namespace `distrilake`.

Setting up the environment and running a build are separate steps.

## Setup

**Image** — `deploy/image/Dockerfile`, built by `deploy/scripts/build-image.sh [REF]`:
Ubuntu 24.04, the Lean toolchain (`/opt/elan/...`, `$LEAN` points at it) and the
`distrilake` binary. Nothing project-specific: no sources, DAG or costs. 3.17 GB, almost
all of it the toolchain; a Rust change rebuilds and pushes 1.6 MB.

```bash
deploy/scripts/registry-setup.sh    # once: dev registry on store + mirror on every node
deploy/scripts/build-image.sh       # binary from HEAD, pushed as :<short sha>
```

The binary is built in a throwaway worktree with its own target dir, so a checkout being
edited elsewhere is never touched.

## Run

**1. Make the inputs beforehand**, on any machine with the project and the distrilake
package (the host is fine; a stronger machine if `costs` measures a full build):

```bash
distrilake dag   --root PROJECT --out dag.json     # DAG from the import headers
distrilake costs --root PROJECT [--out costs.json] # w(v); not written yet, DL-2 is adding it
```

**2. Stage a run onto every node** — `deploy/scripts/stage.sh RUN PROJECT DAG COSTS [NODES...]`:

```
/srv/distrilake/<RUN>/project/        sources; .lake/packages -> /srv/distrilake/packages
/srv/distrilake/<RUN>/inputs/dag.json
/srv/distrilake/<RUN>/inputs/costs.json
```

It rejects inputs whose module sets differ and ships the same bytes to every node, so the
hello's DAG/cost fingerprints agree. Sources are tens of MB; the 13 GB of prebuilt
dependency packages are linked once per node (hard links from `/work/ns`, or
`/xfer/packages.tar`), not copied per run.

**3. Start the pipeline** over the staged directory (one node's copy per pod, mounted from
the node). Every node must get the same `--dag /srv/distrilake/<RUN>/inputs/dag.json` and
`--costs /srv/distrilake/<RUN>/inputs/costs.json`; the token, if used, comes from a Secret
as `$DISTRILAKE_TOKEN`.

Node indices follow `theory/formalization.md`: workers are 2..N+1, peers 1..N, so an
Indexed Job maps `--node $((JOB_COMPLETION_INDEX + 2))` (worker) or `+ 1` (peer).

## Measurements

Workers use the static CPU manager with `reserved-cpus=0`: a pod with integer CPU
requests equal to limits gets exclusive cores 1–7. `kernel.perf_event_paranoid=-1` is
persisted on all VMs, but the image does not ship `perf` — measured runs (`--measure`)
need a node-level `perf` or a separate measuring image. Bandwidth is not capped (`B` in
the theory is unenforced).
