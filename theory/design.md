# API Interface

DistriLake runs `lake build` across multiple host machines, and coordinates them using network protocol. The mathematical model and protocols are defined inside `protocol.md`. This document describes the user API interface that actually runs the system.

## Preparation
As described in the protocol document, each Lean project is a DAG, and the DAG guides the scheduling of workers. Therefore, before works are distributed across machines, we need this DAG and `w(v)` to be pre-computed. In reality, this is first done by a volunteer with a strong machine. The volunteer runs DistriLake profiler on the whole Lean project and saves global DAG, which can be distributed and utilized for future runs.

```bash
dlake profile /path/to/project
```

This generates the `.dlake` file that the system recognizes:

```
{"version": 1,
 "fingerprint": "…",            # everything the build depends on: the project's sources,
                                #   lakefile/manifest/toolchain, and the dependency packages
                                #   (each package's manifest and toolchain)
 "has_costs": true,
 "modules": {"A": ["A.B"], …},  # the DAG: module -> direct imports
 "costs":   {"A": 123456, …}}   # w(v), instructions
```

If the project is too large to profile, we could run with `--no-cost` flag and only store DAG. In this case, `w(v)` is set to 1 for all modules by default. Protocols V3/V4 then warn at startup, because weighted scheduling has nothing to weigh.

## Cluster Compilation
Each machine runs DistriLake and communicate with other machines, forming a collaborative network. When starting DistriLake service, each node reads from a config file containing necessary information:

```toml
protocol = "v4"
id = 1                  # 1-based: v1-v3 node 1 is the manager, workers 2..N+1; v4 is 1..N

manager_addr = ...      # only for v1-v3 (workers dial it)
worker_addr = [...]     # v4 only: every node's address, index order (own entry = bind)
secret_key = "..."      # authentication (shared secret, sent in clear: trusted networks)

lean_project = "/path/to/project"
lean_dag = "/path/to/project.dlake"
save_trace = "/path/to/.dtrace"   # optional; after the build, the merged trace of the run

workers = 8             # v1-v3 manager: how many workers to wait for
listen = "0.0.0.0:8765" # v1-v3 manager: bind address
n = 8                   # v2-v4: jobs per node (v1 is 1)
t = 0.1                 # v3: scheduling window, seconds
measure = false         # run each compile under perf stat
```

A key that belongs to another protocol is an error, so a config cannot start a node in the
wrong role.

Each node must start with the identical Lean project and DAG. DistriLake will test the connectivity of networks and consistency of each worker's Lean project. Run the following command on all nodes:

```bash
dlake check config.toml
```

The check will fail for multiple reasons:
- Bad network: node cannot be accessed.
- Invalid node: node id collision, or secret key mismatch.
- Inconsistent project: the Lean project fingerprints for all nodes do not match.
- Broken DAG: the DAG information does not match current project.

After the check passes, start the compilation process:

```bash
dlake build config.toml
```

When the process finishes, each worker has a fully built project locally. The trace is
aggregated across all machines by an all-reduce after the build: every node sends its own
records to the others (v1-v3 through the manager, v4 to every peer) and writes the merged
trace to `save_trace`, so any node of the run has the whole timeline for analysis and
visualization.

The run is fail-fast: a node that disconnects aborts the build with the reason, and the
merge refuses to produce a partial trace. There is no crash recovery or rejoin.

## Application: Compilation on K8S Cluster
As an example, compiling on a K8S cluster follows the following steps:
1. Prepare the project and `.dlake` information locally. This includes fetching Mathlib cache and other necessary dependencies before normal `lake build`.
2. Build Lean and `dlake` binary into Docker image, start the containers, and copy prepared data into each pod.
3. Write `config.toml`, run checks and full compilation on the cluster.
4. When it finishes, choose arbitrarily one container to fetch results and trace (every node
   holds the merged trace, see above).

Then we have a fully built project! We could visualize the timeline and watch the dynamic compilation video.
