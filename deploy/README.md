# Running DistriLake on the local k3s cluster

Nine LXD VMs: k3s server on `store` (`distrilake/role=manager`, 10.209.224.63),
agents on `n1`–`n8` (`distrilake/role=worker`). Project pods run in namespace `distrilake`.
Setting up the environment and running a build are separate steps (theory/design.md).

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

**3. Start the run** — `deploy/scripts/run.sh RUN PROTOCOL WORKERS [--n J] [--t T] [--measure] [--keep]`
(PROTOCOL 1–4; WORKERS is the number of workers, or of peers for v4):

Each pod copies the staged project into its scratch space, writes its `config.toml`
(protocol, id, addresses, `lean_project`, `lean_dag`, `save_trace`) and runs
`dlake build config.toml`. The merged trace of the whole run ends up on every node, and
`run.sh` collects it into `results/k8s/<RUN>/` (the directory is recreated per run).

Protocols v1–v4. v4 (`run-v4.yaml`) has no manager: an Indexed Job with a headless Service
and `subdomain` gives each peer the name `dl-<RUN>-peers-i.dl-<RUN>`, which is what every
`worker_addr` entry is, so peers dial each other directly.

Node indices: v1–v3 workers are `id = JOB_COMPLETION_INDEX + 2` (2..N+1); v4 peers are
`id = JOB_COMPLETION_INDEX + 1` (1..N).

**Predict first.** `theory/sim.py` runs the same `.dlake` through the protocol model with no
timing at all, so its numbers are reproducible on a shared machine:

```bash
python3 theory/sim.py PROJECT.dlake --protocol 1 --workers 8 --sweep 1,2,4,8
python3 theory/sim.py --config config.toml          # protocol/workers/n/t from a real config
python3 theory/sim.py PROJECT.dlake --protocol 4 --workers 8 --sizes run.jsonl --trace plan.jsonl
```

`--sizes` takes bundle sizes from a previous run's events, `--trace` writes the plan in the
visualizer's merged format. Use it as the deterministic curve and check a few points against
real runs.

## Measurements

Workers use the static CPU manager with `reserved-cpus=0`: a pod with integer CPU
requests equal to limits gets exclusive cores 1–7. `kernel.perf_event_paranoid=-1` is
persisted on all VMs, but the image does not ship `perf` — `measure = true` runs need a
node-level `perf` or a separate measuring image. Bandwidth is not capped (`B` in
protocol.md is unenforced).
