# distrilake

Distributed Lean builds, implementing the four protocols of `../theory/protocol.md`.
The binary is `distrilake`; the crates are named `dlake-*`, and a few module comments still
write `dlake` for the binary.

**Inputs** (the same on every node): the Lean project, and either a `.dlake` file — its DAG,
`w(v)` and project fingerprint, made once by `distrilake profile` — or, for the legacy
subcommands, the DAG `G = (V, E)` (`--dag DAG.json`) and `w(v)` (`--costs COSTS.json`).

## The `.dlake` API

```
# once, on a machine that has the project: DAG from the sources, w(v) under perf, fingerprint
distrilake profile DIR [--out FILE] [--no-cost] [--jobs J] [--events E.jsonl]
                        [--resume-from FILE] [--no-resume] [--lean PATH]

# on every node: CONFIG.toml pins the role, the addresses and the inputs
distrilake check CONFIG.toml    # the inputs agree with the .dlake and with every peer
distrilake build CONFIG.toml    # run the protocol of the config
```

* `.dlake` is JSON: `{"version": 2, "fingerprint": "<blake3 hex>", "has_costs": true,
  "modules": {"P": ["P.A", ...], ...}, "costs": {"P": 123456, ...}}`. `modules` is the DAG,
  `costs` is `w(v)` in instructions (a positive integer for every module, and no other
  module), and `fingerprint` covers the project's sources, `lean-toolchain`, `lakefile.toml`,
  `lake-manifest.json` and the dependency packages' manifests. `profile` writes `<DIR>.dlake`
  beside the project by default, and resumes an interrupted run from its journal unless
  `--no-resume`. `--no-cost` writes `w(v) = 1` everywhere and `has_costs: false`; protocols
  3 and 4 then warn that weighted scheduling has nothing to weigh.
* `check` and `build` recompute the fingerprint and refuse a `.dlake` made from a different
  project, listing the DAG differences they can name. Version 2 fingerprints with blake3;
  version 1 used FNV-1a, so an old `.dlake` is refused on purpose — regenerate it with
  `distrilake profile`.
* `check` binds and dials exactly as `build` will; it prints `check ok` once every node it
  must talk to has the same project, DAG, `w(v)` and supernode partition.
* `build` runs the protocol of the config. With `save_trace` set, every node ends with the
  whole run's merged trace (see "Traces and the visualizers" below).

### `CONFIG.toml`

An unknown key is an error. Role-specific keys are checked where they matter — `worker_addr`
only for v4, `manager_addr` and `listen` only for v1-v3 — but a key the protocol does not use
(`t` on v1/v2, `listen` on a worker) is accepted and ignored.

| key | meaning |
|---|---|
| `protocol` | `"v1"`..`"v4"` |
| `id` | 1-based: v1-v3 node 1 is the manager, workers are 2..N+1; v4 nodes are 1..N |
| `manager_addr` | v1-v3 workers: the manager's address (the manager must not set it) |
| `worker_addr` | v4 only: every node's address in index order; own entry = bind address |
| `supernode` | groups of node ids that share one disk (see below) |
| `secret_key` | optional shared secret, sent in clear (not encryption) |
| `lean_project` | the Lean project |
| `lean_dag` | the `.dlake` |
| `save_trace` | optional: where this node writes the whole run's merged trace |
| `workers` | v1-v3 manager: how many workers to wait for; a worker may carry it to bound its id |
| `listen` | v1-v3 manager: bind address (default `0.0.0.0:8765`) |
| `n` | v2-v4: jobs per node (default 8; v1 is fixed at 1) |
| `t` | v3: scheduling window, seconds (default 0.1) |
| `lean` | the `lean` binary (default `$LEAN`, else `lean` on PATH) |

`protocol`, `id`, `lean_project` and `lean_dag` are always required, plus `workers` for a
v1-v3 manager, `manager_addr` for a v1-v3 worker, and `worker_addr` for v4; the rest default
as shown.

**Supernodes share a disk.** `supernode = [[2, 3], [4, 5]]` partitions the compiling nodes
into groups that each hold one copy of the project. The bundle is sent once per other group,
to that group's smallest index, and a `ready` notice (no bytes) goes to every companion that
shares a disk with the builder or with the receiving representative; those members read
`b(v)` from the shared disk. The v1-v3 manager does not compile, so it must stay out of the
partition, and the groups must list every worker 2..N+1 (v4: every peer 1..N) exactly once.
Omitting `supernode`, or listing every node alone, means no sharing.

## Legacy subcommands

These take the project and its DAG and costs as explicit flags; `profile|check|build` above
is the config-driven path. Unlike `build`, they do not check the project fingerprint and do
not merge traces into `save_trace`.

```
# DAG.json from the project's import headers, and w(v) of every module, measured with perf
distrilake dag   --root DIR --out DAG.json
distrilake costs --root DIR --dag DAG.json --out COSTS.json [--jobs J] [--events E.jsonl]

# protocols 1-3: one manager + N workers (worker indices 2..N+1)
distrilake manager --protocol P --root DIR --dag DAG.json --costs COSTS.json --workers N
                   [--listen ADDR] [--t SECONDS (default 0.1)] [--events E.jsonl] [--token T]
                   [--trace FILE]
distrilake worker  --protocol P --root DIR --dag DAG.json --costs COSTS.json --node I --manager ADDR
                   [--n JOBS (default 8)] [--lean PATH] [--events E.jsonl] [--token T]
                   [--trace FILE]

# protocol 4: N workers, no manager (indices 1..N)
distrilake peer --root DIR --dag DAG.json --costs COSTS.json --node I --peers ADDR1,...,ADDRN
                [--n JOBS] [--lean PATH] [--events E.jsonl] [--token T] [--trace FILE]

# traces -> the visualizers' input (every node's trace of one run, then render)
distrilake trace RUN.jsonl MANAGER_TRACE WORKER_TRACE...   # protocols 1-3
distrilake trace RUN.jsonl PEER_TRACE...                   # protocol 4
```

* `DAG.json`: `{"P": ["P.A", "P.B"], "P.A": [], "P.B": []}` — every module of the project's own
  libraries and its imports among them (`{"P": {"deps": [...]}}` is accepted too). It must be
  acyclic and every module's source must exist under `--root`.
* `COSTS.json`: `{"P": 1.2e10, ...}` — `w(v)` in instructions, positive, for every module of
  the DAG. `distrilake costs` produces it: one `lean` per module under `perf stat`
  (`instructions:u` + `instructions:k`, all threads — Treant's measurement; counts do not depend
  on load, so `--jobs` may run several compiles at once), in dependency order, into the
  workspace's `.lake/build`. It needs `perf`; kernel counters need
  `kernel.perf_event_paranoid <= 1`, user counters `<= 2`. Without them the command says so
  instead of writing zeros.

| protocol | manager | worker |
|---|---|---|
| 1 Centralized Single FCFS | first request wins, later ones refused | at most 1 running job + open request |
| 2 Centralized Multiple FCFS | same | at most `n` running jobs + open requests |
| 3 Centralized Weighted | waits ≤ `t` after the first request, least attached workload wins, others refused | as 2; each request carries `sum(w(v))` of running jobs |
| 4 Distributed Weighted | — | broadcasts request/give-up once per module; least workload wins on every worker (ties: smaller index); builder broadcasts `b(v)` |

* Every node has the project sources at `--root` (or `lean_project`), with dependencies
  prebuilt under `.lake/packages`.
* **Every node checks its peers' inputs:** the hello carries fingerprints of the DAG and of
  `w(v)` — and, for `build`, of the project and of the supernode partition — so a node started
  with different inputs is refused (with the reason) instead of corrupting the build.
  `--token T` (or `$DISTRILAKE_TOKEN`) / `secret_key` adds a shared secret; it is sent in
  clear, so it keeps stray or misconfigured processes out but is not encryption — run the
  nodes on a trusted network. A rejected connection does not stop a listening node.
* Malformed input from the network is an error, never a crash: frames are size-limited
  (64 MB headers, 4 GB bundles), bundles are bounds-checked and may not escape the build
  directory, and protocol violations stop the build with a message (a `done` from a worker
  the module wasn't assigned to, a vote or bundle for a module outside the DAG, a second vote
  in a round, a bundle from a worker that didn't win the module).
* A module is ready on a worker once it holds `b(u)` for every import `u`; ready modules wait
  in a FIFO. A worker builds a granted module at once (`lean`) and returns or broadcasts `b(v)`.
* `COSTS.json` maps every module to `w(v)` (instructions), e.g. from an earlier build.
* Build runs do not measure instructions: the events and the trace carry times and sizes only.
  `perf` is used only by `distrilake costs` and by `distrilake profile` (the same measurement),
  which produce the `w(v)` a `.dlake` carries.

**Choices the doc leaves open** (marked in the code):
* protocol 3: ties go to the smaller node index (as in protocol 4); the manager decides before
  `t` if every worker has already requested the module;
* protocol 4: if every worker gives up on a module (nobody had a free place), the round decides
  nothing and the module is requested again in a new round; a worker exits once every worker
  has announced that it holds every module. The doc assumes no worker fails, and a silent
  worker blocks the rounds it hasn't answered.
* protocol 4: links are independent, so `b(v)` can arrive before the last vote of `v`'s round;
  the worker still completes that round (closing its own open request for `v`), and checks the
  bundle's sender against the round's winner.

Sources live in `crates/dlake-core` (project, `.dlake`, config, traces), `crates/dlake-net`
(transport, wire format), `crates/dlake-protocols` (protocols, trace merge) and
`crates/dlake-cli` (the binary); each row names a file inside its crate.

| file | role |
|---|---|
| `protocol1.rs` | Protocol 1: n = 1, FCFS manager |
| `protocol2.rs` | Protocol 2: `n` places, FCFS manager |
| `protocol3.rs` | Protocol 3: `n` places + workload, weighted manager with timeout `t` |
| `protocol4.rs` | Protocol 4: the whole distributed protocol (full mesh, votes, decisions, broadcasts) |
| `centralized/manager.rs` | manager shared by protocols 1–3 (FCFS or weighted `Policy`, refusals, pushes) |
| `centralized/worker.rs` | worker shared by protocols 1–3 (`n` places, requests with optional workload, builds) |
| `common.rs` | readiness tracking, and connections with the checked hello, used by every protocol |
| `dlake.rs` | the `.dlake`: `distrilake profile`, loading and checking it, the project fingerprint |
| `config.rs` | `CONFIG.toml` of `check`/`build`, and supernode partitions |
| `merge_trace.rs` | the trace all-reduce that fills every node's `save_trace` |
| `costs.rs` | `distrilake costs`: `w(v)` of every module with `perf stat`, in dependency order |
| `trace.rs` | `--trace`: each node records what it sees first-hand; `distrilake trace` merges one run |
| `dag.rs` | `G = (V, E)`: loading `DAG.json`, its fingerprint; writing it from import headers (`distrilake dag`) |
| `workspace.rs` | how a node calls `lean` (LEAN_PATH, per-library `leanOptions`, Lake's output layout) |
| `proto.rs` | wire format, bundle packing |
| `main.rs` | command line, loading `w(v)`; dispatches to the protocol files |
| `viz/timeline.py` | figure of a run from its trace (progress, cluster load, per-worker load) |
| `viz/video.py` | MP4 of a run: slots, caches filling by bytes, upload/download flights |

Each `protocolK.rs` starts with that protocol's rules from the doc. Protocols 1–3 differ only in the
settings they pass to the shared centralized manager and worker.

**Note:** nodes call `lean` directly, not Lake, so no Lake `.trace` files are written and
`lake build` would not treat the outputs as up to date. The `.olean`/`.ilean`/`.c` files are
complete and identical on every node.

**Traces and the visualizers.** With `CONFIG.toml`, `save_trace = FILE` makes every node end
with the whole run's trace: when the build ends, the nodes all-reduce their records over the
same addressing the build used (v1-v3: workers send to the manager, which merges and replies
to each worker; v4: every peer sends to every other and merges the N-1 answers), and each
writes the result to its `save_trace`. A node that dies is an error: a partial merge would be
silently wrong. The legacy subcommands instead take `--trace FILE` per node and merge by hand
with `distrilake trace`.

Each node records its own trace — `run`, `compile`, `built`, `upload`, `send`, `recv`,
`finish`, each with a `ts` (Unix seconds) and `by` (node) — and `distrilake trace RUN.jsonl ...`
merges one run's files into the single sorted event file the visualizers read: `run`, one
`claim` and one `put` per module, one `get` per transfer, `finish`. Protocols 1-3 take
`put` and `get` from the manager (upload and push); protocol 4 has no store, so `put` is b(v)
ready on its builder and `get` is the builder's send to that peer. Across hosts the merge
compares wall clocks, so it is as good as their clock synchronisation.

```
python viz/timeline.py RUN.jsonl run.png [--slots N]
python viz/video.py RUN.jsonl run.mp4 [--speed 10] [--fps 30]
```

The scripts need `matplotlib`, `numpy`, `Pillow` and `imageio-ffmpeg` (on this machine:
`/data/liguchan/miniconda/envs/normal/bin/python`). The trace carries times and sizes only, so the figure is
wall time against modules and running compiles.

**Tests:** `cargo test` (bundle format and malformed bundles/frames, the hello check, DAG
loading, import header parsing, `.dlake` validation) and the shell suites (real `lean`, one
host): `tests/e2e.sh` for the legacy subcommands, `tests/dlake_e2e.sh` for
`profile|check|build` and `tests/supernode_e2e.sh` for shared disks. Every protocol runs on
`tests/fixture` (7 modules) and protocols 2–4 also on `tests/wide` (18 modules);
`tests/check_rules.py` checks each run against the doc from its event logs:
* each module built exactly once, and identical outputs everywhere;
* running jobs + open requests ≤ `n` at every moment;
* protocols 1–2: each module assigned to its first requester;
* protocol 3: assigned to the least-workload candidate, others refused;
* protocol 4: every round decided identically on every worker, by the least-workload rule, with
  exactly one vote per worker per round.

The suite also checks that work spreads over several workers on the wide DAG, that a failing
module stops the build, that a missing `--dag`, a node with a different DAG and a wrong token
are refused while the manager keeps serving the right worker, and that traced runs of
protocols 1-4 merge into one trace that `tests/check_trace.py` accepts (one claim and put
per module, one transfer per (module, receiver), sorted, every node accounted for).

`tests/dlake_e2e.sh` covers the `profile|check|build` API: a stale `.dlake` is refused with
the reason, the v1 and v4 trace all-reduce leaves every node with every node's records, and a
`--no-cost` `.dlake` warns under v3. `tests/supernode_e2e.sh` covers two shared-disk groups:
one push per module, a `ready` notice per companion, both groups complete, and a node with a
different partition refused.

Earlier work is archived: the k slots + "taken" variant in `../archive/remedy3-kslots/`, and the
Python prototype, VM scripts and the earlier model and simulators in `../archive/legacy/`.
