# Running DistriLake on the local k3s cluster

Nine LXD VMs: k3s server on `store` (`distrilake/role=manager`, 10.209.224.63),
agents on `n1`–`n8` (`distrilake/role=worker`). Project pods run in namespace `distrilake`.
Setting up the environment and running a build are separate steps (theory/design.md).
The `manager`/`worker` labels are k3s infrastructure roles; the build itself is P2P.

## Setup

**Image** — `deploy/image/Dockerfile`, built by `deploy/scripts/build-image.sh [REF]`:
Ubuntu 24.04, the Lean toolchain (`/opt/elan/...`, `$LEAN`) and the `dlake` binary
(`distrilake`, also reachable as `dlake`). Nothing project-specific. 3.17 GB, almost all of
it the toolchain; a Rust change rebuilds and pushes 1.6 MB.

```bash
deploy/scripts/registry-setup.sh    # once: dev registry on store + mirror on every node
deploy/scripts/build-image.sh       # binary from HEAD, pushed as :<short sha>
```

The binary is built in a throwaway worktree with its own target dir, so a checkout being
edited elsewhere is never touched.

## Run

**1. Make the inputs beforehand**, on any machine with the project (a strong one if
`profile` measures a full build; `--no-cost` skips that):

```bash
dlake profile PROJECT [--out PROJECT.dlake] [--no-cost] [--jobs J]
```

**2. Stage a run onto every node** — `deploy/scripts/stage.sh RUN PROJECT PROJECT.dlake [NODES...]`:

```
/srv/distrilake/<RUN>/project/            sources; .lake/packages -> /srv/distrilake/packages
/srv/distrilake/<RUN>/inputs/project.dlake
/srv/distrilake/<RUN>/results/            what the run writes back
```

It checks the `.dlake` (one positive cost per module) and ships the same bytes to every
node, so the hello fingerprints agree. Sources are tens of MB; the 13 GB of prebuilt
dependency packages are linked once per node, not copied per run.

**3. Start the run** — `deploy/scripts/run.sh RUN PEERS [--n J] [--keep]`:

Each pod copies the staged project into its scratch space, writes its `config.toml`
(id, addresses, `lean_project`, `lean_dag`, `save_trace`) and runs
`dlake build config.toml`. The merged trace of the whole run ends up on every node, and
`run.sh` collects it into `results/k8s/<RUN>/` (the directory is recreated per run).

The active protocol is P2P (`run-p2p.yaml`): an Indexed Job with a headless Service and
`subdomain` gives each peer the name `dl-<RUN>-peers-i.dl-<RUN>`, which is what every
`worker_addr` entry is, so peers dial each other directly. There is no manager Job or manager
Service.

Node indices: peers are `id = JOB_COMPLETION_INDEX + 1` (1..N).

**Predict first.** `dlake-sim` runs the same `.dlake` through the load-balancing model. It
still models the historical protocols 1–3 for comparison; `--protocol 4` is the P2P model.
It assumes one core per module and no network cost, so the only thing it measures is how a
protocol spreads work over nodes — the deterministic curve to check a few real runs against:

```bash
cargo build --release -p dlake-sim
target/release/dlake-sim PROJECT.dlake --protocol 4 --pods 8 --slots 4
target/release/dlake-sim PROJECT.dlake --protocol 4 --slots 4 --sweep 2,4,8,16,32
target/release/dlake-sim PROJECT.dlake --protocol 2 --pods 8 --slots 2 --per-node
```

The report line gives makespan in work units, busy cores, slot utilisation and the load
spread over nodes (`imbal` = max node load / mean, `cv` = coefficient of variation).

## Measurements

Peer pods use the static CPU manager with `reserved-cpus=0`: a pod with integer CPU
requests equal to limits gets exclusive cores 1–7. Build runs no longer record
instructions, so the image needs no `perf`; only `dlake profile` does, on the machine
that measures `w(v)`. Bandwidth is not capped (`B` in protocol.md is unenforced).

The former centralized manager/worker protocols and their manager Job template are archived
in [`../archive/centralized-v1-v3/ARCHIVE.md`](../archive/centralized-v1-v3/ARCHIVE.md).
