# distrilake

Distributed Lean builds, exactly as specified in `../theory/formalization.md`, **paradigm 1:
centralized FCFS**.

```
distrilake manager --root DIR --nodes N [--listen ADDR] [--events manager.jsonl]
distrilake worker  --root DIR --node I --manager ADDR [--lean PATH] [--events worker.jsonl]
```

* `N` nodes in total: node 1 is the manager, nodes 2..N are workers (`I` in 2..N).
* Every node has the project sources at `--root`, with dependencies prebuilt under
  `.lake/packages` (e.g. `lake exe cache get`). The DAG comes from the `import` headers; no
  build is needed to get it.
* A module `v` is ready on a worker once it holds `b(u)` for every import `u` of `v`. Ready
  modules wait in a local FIFO; a worker has **at most one request outstanding**.
* The manager grants `v` to the first request it receives (FCFS) and **explicitly refuses**
  every later request for `v`, so the refused worker asks for its next ready module.
* The granted worker builds `v` immediately (`lean`) and sends `b(v)` to the manager, which
  pushes it to every other worker. Its request is resolved when the build finishes; then it
  asks for the next one. At the end every worker holds the full build.
* `w(v)` is recorded for every build: end-to-end instructions of the `lean` process
  (`perf stat`, user + kernel, all threads), in the manager's events.

| module | role |
|---|---|
| `dag.rs` | `G = (V, E)` from import headers; lakefile.toml libraries |
| `workspace.rs` | how a worker calls `lean` (LEAN_PATH, per-library `leanOptions`, Lake's output layout) |
| `manager.rs` | node 1: FCFS grants, stores and pushes bundles |
| `worker.rs` | nodes 2..N: local bundle state, requests, builds |
| `proto.rs` | wire format, bundle packing |

Not part of paradigm 1 (deliberately absent): multi-core parallelism per module, Lake's job
pool, request latency. An experimental variant with `k` outstanding requests per worker is
archived in `../archive/remedy3-kslots/`.

**Note:** workers call `lean` directly, not Lake, so no Lake `.trace` files are written and
`lake build` would not treat the outputs as up to date. The `.olean`/`.ilean`/`.c` files are
complete and identical on every node.

Tests: `cargo test` (bundle format, import header parsing) and `tests/e2e.sh` (real `lean` on
`tests/fixture`, N = 2/3/5 on one host: each module built once, at most one outstanding request
per worker, refusals spread the work, identical outputs everywhere, instruction counts, a
failing module stops the build).

The earlier Lake-wrapper prototype (`dl-coordinator`/`dl-lean`, policies, slots) is in git
history at commit 7f04541.
