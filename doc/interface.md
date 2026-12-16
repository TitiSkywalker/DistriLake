# DistriLake interface

DistriLake compiles a Lean project across a cluster using its P2P protocol. The protocol model is in [protocol.md](protocol.md); this document covers the commands and configuration used to profile a project, configure peers, and run a build.

## Profile the project

DistriLake schedules work from the project's module DAG and each module's compile cost $w(v)$. Profile the project once on a machine that can build it, then distribute the resulting .dlake file:

```bash
distrilake profile /path/to/project
```

The command writes a .dlake file with this structure:

```jsonc
{"version": 2,
 "fingerprint": "<blake3 hex>", # project sources, lakefile, manifest, toolchain, and dependency packages
 "has_costs": true,
 "modules": {"A": ["A.B"], "A.B": []},       # the DAG: module -> direct imports
 "costs":   {"A": 123456, "A.B": 78901}}     # w(v), instructions
```

If measuring module costs is too expensive, pass --no-cost to store only the DAG. All costs $w(v)$ then default to 1, and peers warn at startup that weighted scheduling has no cost information.

The module set matches what Lake builds for the project: each target `lean_lib` contributes its `globs` (default: one single-module glob per root) and its `roots` (default: the library name), following Lake's glob syntax (`X` selects X, `X.+` its proper submodules, and `X.*` X and its submodules), then the project modules those import transitively. Libraries not named by `defaultTargets` are skipped; when `defaultTargets` is not set every library is used. Files under a library directory that no glob selects and no selected module imports are not in the DAG. `srcDir` is taken into account.

## Configure peers

Each peer runs DistriLake and connects to every other peer in a full mesh. On startup it reads a config.toml with these fields:

```toml
id = 1                     # 1-based peer index, 1..N
n = 8                      # compile slots per peer

worker_addr = ["10.0.0.1:8765", "10.0.0.2:8765"]  # every peer's address, index order
supernode = [[1, 2]]                                # supernode groups
secret_key = "shared-secret"                        # optional shared secret

lean_project = "/path/to/project"
lean_dag = "/path/to/project.dlake"
save_trace = "/path/to/.dtrace"     # merged trace written after the build
```

Unknown keys are rejected, including the legacy centralized-protocol keys protocol, manager_addr, workers, listen, and t.

## Check and build

Every peer must have an identical copy of the project, its prebuilt .lake/packages, and the .dlake file. Run the check on every peer to verify connectivity and matching inputs:

```bash
distrilake check config.toml
```

The check fails if:

- A peer is unreachable.
- Two peers share an id, or their secret keys differ.
- The project fingerprints differ.
- The DAG does not match the current project.

When the check passes, start the build on every peer:

```bash
distrilake build config.toml
```

When the build finishes, every peer has a fully built project locally. Peers exchange their trace records and each writes the merged trace to save_trace, so every peer ends up with the full timeline.

A Lean compile error is a build result, not a connection failure: the peer that compiled the failing module broadcasts the module name and its full compiler output, every peer prints the same `failed to compile` message with that output, and every peer then stops with a non-zero status. Once a peer learns of a failure it starts no further work. No peer stops before the others have the feedback, so no peer reports only a disconnect. As with any failed build, no merged trace is written.

Other failures are fail-fast: if a peer disconnects, the build aborts and reports the error. There is no crash recovery or rejoin.

## Kubernetes

On Kubernetes, run each peer as a pod. A typical workflow is:

1. Prepare the project and its .dlake file locally, including the Mathlib cache and any other dependencies the build needs.
2. Build the Lean toolchain and the distrilake binary into an image, start the peer pods, and copy the prepared data into each pod.
3. Write config.toml on each pod, then run check and build across the cluster.
4. When the build finishes, fetch the project and merged trace from any pod.

The full Job-based recipe is in [example/](../example/README.md). The merged trace can be rendered as a timeline with [timeline.py](../distrilake-rs/viz/timeline.py).
