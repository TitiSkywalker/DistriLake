# DistriLake interface

DistriLake compiles a Lean project across a cluster using its P2P protocol. The protocol model is in [protocol.md](protocol.md); this document covers the commands and configuration used to profile a project, configure peers, run a build, and reuse cached bundles.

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
 "costs":   {"A": 123456, "A.B": 78901},     # w(v), instructions
 "bundles": {                                # optional: modules cached by the last build
   "A": {"hash": "<blake3 hex>", "files": ["lib/lean/A.olean", "lib/lean/A.olean.hash",
                                          "lib/lean/A.olean.server", "lib/lean/A.olean.server.hash",
                                          "lib/lean/A.ilean", "lib/lean/A.ilean.hash", "ir/A.c",
                                          "ir/A.c.hash", "lib/lean/A.trace"]}}}
```

If measuring module costs is too expensive, pass --no-cost to store only the DAG. All costs $w(v)$ then default to 1, and peers warn at startup that weighted scheduling has no cost information.

`bundles` is the optional incremental cache; `distrilake build` records each module's bundle
after a successful run, while `profile` keeps entries for modules still in the DAG. A `.dlake`
without the `bundles` field simply has no cache. Its contents and validation rules are described
in [Module cache](#module-cache).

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

`lean` (optional) selects the Lean binary. Modules are compiled through the `lake` of the same
toolchain, next to that binary (or `lake` on `PATH`), so every bundle carries the module's `.trace`
and a later `lake build` or `lake comparator` sees the outputs as up to date. The prebuilt
`.lake/packages` on each peer must include the dependency packages' Lake build records (`.trace`
files) as well.

## Check and build

Every peer must have an identical copy of the project, its prebuilt .lake/packages, and the .dlake file. For an incremental build every peer must also start from the same `.lake/build` bundle snapshot; see [Module cache](#module-cache). Run the check on every peer to verify connectivity and matching inputs:

```bash
distrilake check config.toml
```

The check fails if:

- A peer is unreachable.
- Two peers share an id, or their secret keys differ.
- The project fingerprints differ.
- Their current DAGs or w(v) differ.

When the check passes, start the build on every peer:

```bash
distrilake build config.toml
```

Before connecting, every peer evaluates the `.dlake` cache against the current project and uses
the valid bundles as already held modules. The [Module cache](#module-cache) section describes
the plan and what `build` deletes or reuses. When the build finishes, every peer has a fully
built project locally and the merged trace in save_trace.

A Lean compile error is a build result, not a connection failure: the peer that compiled the failing module broadcasts the module name and its full compiler output, every peer prints the same `failed to compile` message with that output, and every peer then stops with a non-zero status. Once a peer learns of a failure it starts no further work. No peer stops before the others have the feedback, so no peer reports only a disconnect. As with any failed build, no merged trace is written.

Other failures are fail-fast: if a peer disconnects, the build aborts and reports the error. There is no crash recovery or rejoin.

## Kubernetes

On Kubernetes, run each peer as a pod. A typical workflow is:

1. Prepare the project and its .dlake file locally, including the Mathlib cache and any other dependencies the build needs.
2. Build the Lean toolchain and the distrilake binary into an image, start the peer pods, and copy the prepared data into each pod.
3. Write config.toml on each pod, then run check and build across the cluster.
4. When the build finishes, fetch the project (including `.lake/build`), its refreshed `.dlake`, and the merged trace from any pod; keep them to seed the next incremental run.

The full Job-based recipe is in [example/](../example/README.md). The merged trace can be rendered as a timeline with [timeline.py](../distrilake-rs/viz/timeline.py).

## Module cache

A successful `distrilake build` records a bundle for every module in the `.dlake`. A bundle
entry holds the hash of the module's inputs and the paths, relative to `.lake/build`, of the
files that form the module's bundle: the main `.olean`, the `.olean.server` and
`.olean.private` sidecars when Lean produces them, the `.ilean`, the generated `.c`, and the
`.trace` Lake wrote, plus the `.hash` files Lake caches beside its artifacts. Every record must
include the main `.olean`, `.ilean`, `.c` and `.trace`; the sidecars and `.hash` files are
optional. Because the bundle includes Lake's `.trace`, a later `lake build` or `lake comparator`
in that project sees the cached module as up to date.

Lake trusts a `.hash` file when it recomputes a module's input trace, so a stale hash beside a
replaced `.olean` makes Lake rebuild dependencies that are already current. DistriLake therefore
transfers the `.hash` files with the module and removes a module's `.hash` files whenever it
deletes or replaces that module's outputs. A cache record written before hashes were tracked is
still accepted; on the next `build`, its existing `.hash` files are removed once so Lake
recomputes them from the artifacts.

The input hash covers the module's source, its compile settings (library Lean options,
`moreLeanArgs`, the selected Lean/toolchain, lakefile and manifest), the dependency packages'
manifests and toolchains, and the recursive hashes of its project imports. Editing a module
therefore changes the hashes of all its transitive importers, even when their own sources are
unchanged.

A recorded bundle is reusable only when all of these hold:

- Its hash equals the current module hash.
- The record includes the main `.olean`, `.ilean`, `.c` and `.trace`.
- Every file in the recorded bundle exists under `.lake/build`.
- Every project import of the module is reusable.

A miss makes every module that imports it a miss as well. `distrilake build` deletes the
bundle files of every miss and of modules that are no longer in the current DAG before
connecting to peers. The remaining valid modules are treated as already held: they are never
scheduled, voted on, compiled, or transferred by the P2P protocol. The DAG is recalculated from
the current sources for both `check` and `build`, so an edit does not require re-running
`profile`.

`check` evaluates the same current plan as `build` without deleting bundle files or rewriting
the `.dlake`; a `.dlake` whose DAG or costs predate an edit is accepted and refreshed by the
following build. `profile` refreshes the DAG and costs and preserves bundle records for
modules still present, but it does not validate them; the next `check` or `build` does. When
the project fingerprint changed, an invalid module's cost is reset to 1; if the project itself
is unchanged, its previous cost is kept. Cached modules keep their previous cost.

Every peer must start from the same `.lake/build` snapshot and the same `.dlake`: each peer
evaluates the cache locally, and the P2P handshake pins the resulting DAG and costs rather
than the bundle files. Starting without a snapshot is valid; every module is then a miss and
compiles normally. The `lean_dag` path and its directory must be writable because every peer
writes an updated `.dlake` after a successful build; a failed build does not rewrite it.

After a successful build each peer atomically writes its `.dlake` with the current DAG, costs,
fingerprint and every module's final bundle. Fetch `.lake/build` and this refreshed `.dlake`
from any completed peer to seed the next run. Peers exchange trace records, so each also ends
with the merged trace in save_trace; cached modules have no compile or transfer events, and the
trace's `run` record reports the cached count. The [Kubernetes example](../example/README.md#module-cache)
shows how to place a snapshot on the PVC for the next run.
