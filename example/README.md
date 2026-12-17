# Running DistriLake builds on Kubernetes

This directory is the Kubernetes recipe the ACK runs use. A run is a single Indexed Job of peers (the P2P protocol of `doc/protocol.md`): there is no manager Job and no per-node staging script.

The namespace these runs live in allows no Services, no ConfigMaps and no Secrets. That shapes everything here:

* **Peer discovery is a file rendezvous on the PVC.** Each pod writes its pod IP to `<stage>/rendezvous/<name>/addr-<peer>` and waits until all peers have written one, then builds its `worker_addr` list from those files.
* **Configuration travels in the pod spec and the image**; the per-run `config.toml` is written to `/tmp` inside the container by the Job itself.
* **Run inputs sit on the PVC**, not in the image: sources, the prebuilt dependency packages, and the `.dlake` DAG, unpacked into each pod's scratch by an init container.

## Layout

```
example/
  image/Dockerfile                  Lean toolchain + dlake image (blocks of it)
  k8s/verify.yaml                   smoke test for an image (lean/dlake/gcc/python3/zstd)
  k8s/migrate.yaml                  data image -> sources.tar + packages.tar + project.dlake on the PVC
  k8s/run.yaml                      one P2P build: N peers, n slots each
  scripts/build-toolchain-image.sh  BASE + Lean toolchain + dlake, chunked into layers
  scripts/build-data-image.sh       project + .lake/packages + .dlake  ->  data image
  scripts/split-tree.py             directory -> size-bounded layer chunks
  scripts/push-image.sh             Docker Hub (or mirror) -> private registry
  scripts/relay-supervisor.sh       retries push-image.sh; kills and retries stalled pulls
  scripts/render.sh                 fills the __PLACEHOLDER__s in a manifest from env vars
  scripts/driver.sh                 runs a Job template, retries failed attempts under new names
  scripts/monitor.sh                prints job/pod state on change, exits when the job ends
```

The manifests are templates: every `__NAME__`-style token is replaced from the environment by `scripts/render.sh`, which refuses to emit a manifest with a token left.

## Reproduce on another machine

What you need:

* a Linux machine with podman (or docker), ~10 GB free disk, and access to `releases.lean-lang.org` (or a cached toolchain tarball) and to a registry your cluster can pull from;
* `kubectl` with a context that may create Jobs in the target namespace;
* a shared (ReadWriteMany) PVC all peers mount, because inputs and traces are exchanged through it;
* a Lean project with `lean-toolchain` naming the toolchain version, its dependency packages under `.lake/packages`, and a `.dlake` (built with `dlake profile PROJECT`; it carries the DAG and the per-module costs);
* optionally a relay host with docker for pushing images to a registry the build machine cannot reach quickly.

Follow these steps in order. Every command is meant to be run from this directory; the `__PLACEHOLDER__` templates are rendered from the environment by `scripts/render.sh`.

**1. Build dlake.** The Job images run both, but the machine that builds images needs it:

```bash
cargo build --release -p dlake-cli   # produces target/release/distrilake
export DLAKE_BIN=$PWD/../distrilake-rs/target/release/distrilake
```

**2. Build the toolchain image** (the Lean version must equal the project's `lean-toolchain` verbatim). Either build `image/Dockerfile` directly — the build context is a `toolchain/` directory with the extracted release plus the `dlake` binary — or let the script fetch, chunk and build it:

```bash
scripts/build-toolchain-image.sh v4.33.0 <base-with-gcc-python3-zstd-git> lean-dev:v4.33.0
```

The script splits the tarball into ~700 MB layers; use it when a registry mirror in the push path rejects multi-GB layers. Both images can be built with podman or docker.

**3. Build the data image** from the project and the `.dlake` (sources + `.lake/packages`, no project build output):

```bash
scripts/build-data-image.sh /path/to/project /path/to/project.dlake proj-data:v1
```

**4. Push both images.** If the build machine can push to the cluster's registry, use `scripts/push-image.sh`; otherwise push to Docker Hub and run the same commands (or `scripts/relay-supervisor.sh`, which retries) on the relay host. Credentials come from the environment and are never stored:

```bash
SRC=user/lean-dev:v4.33.0 DST_REGISTRY=<registry> DST_NAMESPACE=<prefix> \
  scripts/push-image.sh
```

**5. Check the image inside the cluster.** Render and apply `k8s/verify.yaml`; its log ends with `VERIFY_OK` when `lean --version`, `dlake --version` and the build tools are present:

```bash
NAME=verify IMAGE=<pushed-image> NAMESPACE=<ns> \
  scripts/render.sh k8s/verify.yaml | kubectl apply -f -
```

**6. Put the data on the PVC.** `k8s/migrate.yaml` unpacks the data image into `<DATA_DIR>/{sources.tar,packages.tar,project.dlake}`:

```bash
NAME=migrate IMAGE=<data-image> PVC=<pvc> NAMESPACE=<ns> DATA_DIR=/stage/proj \
  scripts/render.sh k8s/migrate.yaml | kubectl apply -f -
```

**7. Predict the run** with the simulator before spending cluster time:

```bash
target/release/dlake-sim /path/to/project.dlake --protocol 4 --pods 16 --slots 4
```

**8. Run it.** Export the run settings and either apply the rendered Job or let the driver retry failed attempts under fresh names:

```bash
export NAMESPACE=<ns> PVC=<pvc> IMAGE=<pushed-image> DATA_DIR=/stage/proj \
       NODEPOOL=<node-pool> SECRET_KEY=<protocol-secret> \
       PEERS=16 SLOTS=4 EPHEMERAL_REQ=60Gi EPHEMERAL_LIM=80Gi SCRATCH=80Gi
NAME=run1 scripts/render.sh k8s/run.yaml | kubectl apply -f -
# or: TEMPLATE=k8s/run.yaml RUN_PREFIX=run1 scripts/driver.sh
```

**9. Monitor.** `JOB_PREFIX=run1- scripts/monitor.sh` prints the pod states (and, with `TRACE_ROOT` pointing at a local mount of the PVC, the built-module count) whenever they change, and exits when the Job ends. Traces and logs land under `<stage>/traces/<name>/` and `<stage>/logs/<name>/`.

**Environment variables** used by the scripts and templates:

| variable | used by | meaning |
|---|---|---|
| `NAME` | render | Job name, also the rendezvous/log/trace directory name |
| `NAMESPACE` | render, driver, monitor | Kubernetes namespace |
| `IMAGE` | render | image the Job runs |
| `PEERS`, `SLOTS` | render | peers in the Job; compile slots per peer (`n` in `config.toml`) |
| `PVC` | render | shared PVC holding inputs, logs and traces |
| `DATA_DIR` | render | directory on the PVC with `sources.tar`, `packages.tar`, `project.dlake` |
| `NODEPOOL` | render | `nodeSelector` for the node pool, e.g. `spot` |
| `SECRET_KEY` | render | shared secret written into the per-peer `config.toml` |
| `SCRATCH`, `EPHEMERAL_REQ`, `EPHEMERAL_LIM` | render | scratch `emptyDir` size and the pod's ephemeral-storage request/limit |
| `TEMPLATE`, `RUN_PREFIX` | driver | manifest template and job-name prefix (attempts get fresh names) |
| `JOB_PREFIX`, `TRACE_ROOT` | monitor | job-name prefix to follow; optional local mount of the PVC |
| `SRC`, `DST_REGISTRY`, `DST_NAMESPACE`, `DST_USER`, `DST_PASSWORD`, `MIRROR` | push | image to copy, destination registry/namespace, optional credentials, Docker Hub mirror |
| `DLAKE_BIN`, `WORK`, `MAX_MB` | build scripts | dlake binary, scratch directory, layer chunk size |

## Images

Two images are involved, both built with podman on a machine that can reach the Lean release site:

| image | built by | contents |
|---|---|---|
| toolchain | `build-toolchain-image.sh <lean-version> <base> <tag>` | official Lean toolchain at `/opt/lean` + `dlake`; `<lean-version>` must equal the project's `lean-toolchain` |
| data | `build-data-image.sh <project> <dlake> <tag>` | the project tree (without `.lake/build`) and its `.lake/packages` at `/opt/flt/project`, the DAG at `/opt/flt/project.dlake` |

The toolchain tarball is split into ~700 MB chunks and the data image into chunks of the same size: each becomes one layer, so a mirror or relay that cannot carry a multi-GB layer never has to. The data image excludes the project's own `.lake/build` and `.git`; the dependency packages keep their Lake build output, including `.olean`, `.olean.server`, `.olean.private`, `.ilean`, `.ir`, `.c` and `.trace`. Lake checks that output and its records before it agrees a dependency or module is current.

Pushing an image to a private registry, optionally with a relay in between:

```bash
# on a host with docker, a fast path to the destination registry, and credentials in env
SRC=user/repo:tag DST_REGISTRY=registry.example.com DST_NAMESPACE=team/lean \
scripts/push-image.sh

# same, with retries and a stall watchdog
SRC=user/repo:tag DST_REGISTRY=registry.example.com DST_NAMESPACE=team/lean \
scripts/relay-supervisor.sh
```

`MIRROR` selects the Docker Hub mirror to pull through (default `docker.1ms.run`; set `docker.io` when the host reaches Docker Hub directly). Credentials are never written to disk by these scripts.

## Staging data on the PVC

`k8s/migrate.yaml` unpacks the data image to the shared PVC in one pass:

```
<DATA_DIR>/sources.tar     project tree without .lake/packages
<DATA_DIR>/packages.tar    .lake/packages with its build output
<DATA_DIR>/project.dlake   the DAG
```

Building the tars inside the cluster, from an image, avoids copying gigabytes over the network path from the machine that holds the project. Pods then only read two sequential tars from the PVC instead of walking tens of thousands of files over NFS.

```bash
NAME=migrate-image IMAGE=<data-image> PVC=<pvc> NAMESPACE=<ns> DATA_DIR=/stage/proj \
  scripts/render.sh k8s/migrate.yaml | kubectl apply -f -
```

The example unpacks `packages.tar` into a real `.lake/packages` directory. Keep that tree identical on every peer: the `.dlake` fingerprint includes each dependency package's `lake-manifest.json` and `lean-toolchain`, and the packages must keep their Lake build records (including `.trace` files) so Lake treats them as current.

## Running a build

```bash
export NAMESPACE=lean-executors PVC=<pvc> IMAGE=<toolchain-image> \
       DATA_DIR=/stage/proj NODEPOOL=spot SECRET_KEY=<protocol-secret> \
       PEERS=16 SLOTS=4 EPHEMERAL_REQ=60Gi EPHEMERAL_LIM=80Gi SCRATCH=80Gi

# one shot
NAME=run1 scripts/render.sh k8s/run.yaml | kubectl apply -f -

# or let the driver try several attempts, each under a fresh name
TEMPLATE=k8s/run.yaml RUN_PREFIX=run1 scripts/driver.sh
```

Each pod's scratch holds the unpacked sources and packages plus every module artifact the peer accumulates: for the largest project tested (60,475 modules) a peer reached **~60 GiB** of scratch, so the pod asks for `ephemeral-storage` and its `emptyDir` is sized to match. Two peers on one node die from the kubelet's ephemeral-storage eviction, which is why the Job sets a required `podAntiAffinity` across nodes. The `goatscaler.kubernetes.io/safe-to-evict: "false"` annotation keeps the cluster autoscaler from reclaiming a node under a running peer; it does not protect against the cloud provider reclaiming spot instances, nor against kubelet evicting a pod for real disk or memory pressure.

## Monitoring

`scripts/monitor.sh` polls the latest job of a prefix and prints a line when the pod states or (if the PVC is mounted at `TRACE_ROOT`) the built-module count changes; it exits when the job completes or fails.

## Simulator

Before a real run, the scale can be checked with the simulator, which models protocol v4 as one core per module and no network cost:

```bash
cargo build --release -p dlake-sim
target/release/dlake-sim PROJECT.dlake --protocol 4 --pods 16 --slots 4
target/release/dlake-sim PROJECT.dlake --protocol 4 --slots 4 --sweep 8,16,32,64
```

For the 60,475-module project the simulator predicted 46.65 busy cores of 64 at 16 pods x 4 slots, and the cluster run measured 46.02; makespan 11.9 ks predicted against 12.1 ks measured when it was told the measured 6.98 G/s per slot.

## Module cache

A successful `distrilake build` records, in the `.dlake`, each module's input hash and the files
that form its bundle under `.lake/build`: the main `.olean` and its `.olean.server` /
`.olean.private` sidecars when Lean produced them, the `.ilean`, the generated `.c`, and the
`.trace` Lake wrote, as well as the `.hash` files Lake caches next to those artifacts. The
`run.yaml` Job uses `<DATA_DIR>/project.dlake` as its `lean_dag`, so after a successful run that
file on the PVC already contains the current cache entries. The project's `.lake/build` stays in
each peer's scratch; the data image above deliberately excludes it.

A module is reusable only when its input hash (source, compile settings, toolchain, lakefile,
manifest, dependency packages and recursive project imports) still matches, its recorded
bundle has the required files present, and all of its project dependencies are reusable; see
the [interface documentation](../doc/interface.md#module-cache). An edited module therefore
makes itself and its transitive importers misses.

To warm-start a later run, every pod must start with the same copy of the project's
`.lake/build` snapshot together with the refreshed `.dlake`. The example's source and package
tars do not carry the project build, so add a snapshot step before the peers start: either make
a custom data image that includes the project's `.lake/build`, or put a tar of the bundle files
on the PVC and extract it in the localize init container, for example:

```bash
mkdir -p /scratch/project/.lake/build
tar -C /scratch/project/.lake/build -xf <cache-snapshot>.tar
```

The snapshot needs the project's module bundles (the main `.olean`, the optional
`.olean.server`/`.olean.private` sidecars, `.ilean`, `.c`, `.trace`, and the `.hash` files Lake
caches beside those artifacts); dependency packages still come from `packages.tar` with their
own Lake build records. Use the snapshot and `.dlake` from the same successful run, and give
every peer the same files. The snapshot can be produced from the bundle files listed in the
refreshed `.dlake`; no `.setup.json` or other intermediate files are needed.

The shipped Job writes the refreshed `.dlake` to the PVC but does not save the project's
`.lake/build` snapshot. Add a save step to the peer container (or build the snapshot from a
completed project tree outside the cluster) to make the next run warm-start.

With a matching snapshot, `dlake build` compiles only cache misses: changed modules and their
transitive importers, plus any module whose files are missing. Cached modules are not
scheduled, voted on, or transferred. Without a snapshot the run is a normal cold build, in
which every module is a miss. The cache is optional: remove the project build (or start from a
`.dlake` without bundles) to force a full build.

The trace's `run` record reports how many modules were cached, and a later `lake build` or
`lake comparator` in the project sees the `.trace` in each bundle as up to date.
