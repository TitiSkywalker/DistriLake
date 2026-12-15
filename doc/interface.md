# API Interface

DistriLake runs `lake build` across multiple host machines, and coordinates them using the P2P network protocol. The mathematical model and protocol are defined inside `protocol.md`. This document describes the user API interface that actually runs the system.

## Preparation
As described in the protocol document, each Lean project is a DAG, and the DAG guides the scheduling of peers. Therefore, before works are distributed across machines, we need this DAG and `w(v)` to be pre-computed. In reality, this is first done by a volunteer with a strong machine. The volunteer runs DistriLake profiler on the whole Lean project and saves global DAG, which can be distributed and utilized for future runs.

```bash
dlake profile /path/to/project
```

This generates the `.dlake` file that the system recognizes:

```
{"version": 2,
 "fingerprint": "<blake3 hex>", # everything the build depends on: the project's sources, lakefile/manifest/toolchain, and the dependency packages
 "has_costs": true,
 "modules": {"A": ["A.B"], "A.B": []},       # the DAG: module -> direct imports
 "costs":   {"A": 123456, "A.B": 78901}}     # w(v), instructions
```

If the project is too large to profile, we could run with `--no-cost` flag and only store DAG. In this case, `w(v)` is set to 1 for all modules by default. The P2P protocol then warns at startup, because weighted scheduling has nothing to weigh.

## Cluster Compilation
Each machine runs DistriLake and communicates with other machines, forming a peer-to-peer network. When starting DistriLake, each node reads from a config file containing necessary information:

```toml
id = 1                     # 1-based peer index, 1..N
n = 8                      # jobs per peer

worker_addr = ["10.0.0.1:8765", "10.0.0.2:8765"]  # every peer's address, index order
supernode = [[1, 2]]                                # supernode groups
secret_key = "shared-secret"                        # authentication

lean_project = "/path/to/project"
lean_dag = "/path/to/project.dlake"
save_trace = "/path/to/.dtrace"     # after the build, the merged trace of the run
```

An unknown key is an error, including the keys (`protocol`, `manager_addr`, `workers`, `listen`, `t`) of the archived centralized protocols.

Each node must start with the identical Lean project and DAG. DistriLake will test the connectivity of the network and the consistency of each peer's Lean project. Run the following command on all nodes:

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

When the process finishes, each peer has a fully built project locally. The trace is aggregated across all machines by an all-reduce after the build: every node sends its own records to every other peer and writes the merged trace to `save_trace`, so any peer of the run has the whole timeline for analysis and visualization.

The run is fail-fast: a node that disconnects aborts the build with the reason, and the merge refuses to produce a partial trace. Currently there is no crash recovery or rejoin.

## Application: Compilation on K8S Cluster
As an example, compiling on a K8S cluster follows the following steps:
1. Prepare the project and `.dlake` information locally. This includes fetching Mathlib cache and other necessary dependencies before normal `lake build`.
2. Build Lean and `dlake` binary into Docker image, start the containers, and copy prepared data into each pod.
3. Write `config.toml`, run checks and full compilation on the cluster.
4. When it finishes, choose arbitrarily one container to fetch results and trace (every node holds the same merged trace).

Then we have a fully built project! We could visualize the timeline and watch the dynamic compilation video.
