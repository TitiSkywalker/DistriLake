# distrilake

Distributed Lean builds with the P2P protocol of `../theory/protocol.md`. The binary is
`distrilake`; the crates are named `dlake-*`. The former centralized protocols are archived in
[`../archive/centralized-v1-v3/ARCHIVE.md`](../archive/centralized-v1-v3/ARCHIVE.md).

**Inputs** (the same on every node): the Lean project, and either a `.dlake` file — its DAG,
`w(v)` and project fingerprint, made once by `distrilake profile` — or, for the lower-level
P2P commands, the DAG `G = (V, E)` (`--dag DAG.json`) and `w(v)` (`--costs COSTS.json`).

## The `.dlake` API

```
# once, on a machine that has the project: DAG from the sources, w(v) under perf, fingerprint
distrilake profile DIR [--out FILE] [--no-cost] [--jobs J] [--events E.jsonl]
                        [--resume-from FILE] [--no-resume] [--lean PATH]

# on every node: CONFIG.toml pins the node id, the addresses and the inputs
distrilake check CONFIG.toml    # the inputs agree with the .dlake and with every peer
distrilake build CONFIG.toml    # run the P2P protocol
```

* `.dlake` is JSON: `{"version": 2, "fingerprint": "<blake3 hex>", "has_costs": true,
  "modules": {"P": ["P.A", ...], ...}, "costs": {"P": 123456, ...}}`. `modules` is the DAG,
  `costs` is `w(v)` in instructions (a positive integer for every module, and no other
  module), and `fingerprint` covers the project's sources, `lean-toolchain`, `lakefile.toml`,
  `lake-manifest.json` and the dependency packages' manifests. `profile`
  writes `<DIR>.dlake` beside the project by default, and resumes an interrupted run from its
  journal unless `--no-resume`. `--no-cost` writes `w(v) = 1` everywhere and
  `has_costs: false`; the P2P build then warns that weighted scheduling has nothing to weigh.
* `check` and `build` recompute the fingerprint and refuse a `.dlake` made from a different
  project, listing the DAG differences they can name. Version 2 fingerprints with blake3;
  version 1 used FNV-1a, so an old `.dlake` is refused on purpose — regenerate it with
  `distrilake profile`.
* `check` binds and dials exactly as `build` will; it prints `check ok` once every peer it
  must talk to has the same project, DAG, `w(v)` and supernode partition.
* `build` runs the P2P protocol. With `save_trace` set, every node ends with the whole run's
  merged trace (see "Traces and the visualizers" below).

### `CONFIG.toml`

An unknown key is an error, including the keys of the archived centralized protocols
(`protocol`, `manager_addr`, `workers`, `listen`, `t`). The file describes a P2P peer only.

| key | meaning |
|---|---|
| `id` | required; 1-based peer index, 1..N |
| `worker_addr` | required; every peer's address in index order, own entry = bind address |
| `supernode` | groups of peer ids that share one disk (see below) |
| `secret_key` | optional shared secret, sent in clear (not encryption) |
| `lean_project` | required; the Lean project |
| `lean_dag` | required; the `.dlake` |
| `save_trace` | optional: where this node writes the whole run's merged trace |
| `n` | jobs per peer (default 8) |
| `lean` | the `lean` binary (default `$LEAN`, else `lean` on PATH) |

**Supernodes share a disk.** `supernode = [[2, 3], [4, 5]]` partitions the nodes into groups
that each hold one copy of the project. The bundle is sent once per other group, to that
group's smallest index, and a `ready` notice (no bytes) goes to every companion that shares a
disk with the builder or with the receiving representative; those members read `b(v)` from the
shared disk. The groups must list every peer 1..N exactly once. Omitting `supernode`, or
listing every peer alone, means no sharing.

## Lower-level P2P commands

These take the project and its DAG and costs as explicit flags; `profile|check|build` above is
the config-driven path. Unlike `build`, they do not check the project fingerprint and do not
merge traces into `save_trace`.

```
# DAG.json from the project's import headers, and w(v) of every module, measured with perf
distrilake dag   --root DIR --out DAG.json
distrilake costs --root DIR --dag DAG.json --out COSTS.json [--jobs J] [--events E.jsonl]

# N peers, no manager (indices 1..N)
distrilake peer --root DIR --dag DAG.json --costs COSTS.json --node I --peers ADDR1,...,ADDRN
                [--n JOBS] [--lean PATH] [--events E.jsonl] [--token T] [--trace FILE]

# traces -> the visualizers' input (every peer's trace of one run, then render)
distrilake trace RUN.jsonl PEER_TRACE...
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

### The P2P protocol

* Every peer has `n` slots for running jobs plus open requests and keeps its workload
  `sum(w(v))` over running jobs. It may hold **at most one active request** (`q = 1`).
* A module `v` is ready on a peer once it holds `b(u)` for every import `u`; ready modules wait
  in a FIFO. With no active request and a free slot, a peer broadcasts a request for its next
  ready module, attaching its workload.
* Every peer sends exactly one message per module per round: a request or a give-up. A peer
  that already has an active request gives up on all other modules, even if it has a free
  slot; this keeps its next vote from reusing a stale workload snapshot.
* When all peers have answered, the request with the least attached workload wins; ties go to
  the smaller index. The winner builds at once, every loser closes its request, and the
  winner broadcasts `b(v)` when it finishes.
* The build ends when every peer holds every module and has received the same `complete`
  announcement from every other peer. `q = 1` means the peer that starts a round is always a
  requester, so an all-give-up round cannot occur; the receiver still keeps that branch as a
  defensive path.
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
  directory, and protocol violations stop the build with a message (a vote or bundle for a
  module outside the DAG, a second vote in a round, a bundle from a peer that didn't win the
  module).
* Build runs do not measure instructions: the events and the trace carry times and sizes only.
  `perf` is used only by `distrilake costs` and by `distrilake profile` (the same measurement),
  which produce the `w(v)` a `.dlake` carries.

**Choices the doc leaves open** (marked in the code):
* P2P: while a peer has an active request it gives up on every other module; its `n` slots still
  bound running jobs plus open requests. A round always has its initiator's request, so the
  all-give-up branch is defensive.
* P2P: links are independent, so `b(v)` can arrive before the last vote of `v`'s round; the
  peer still completes that round (closing its own open request for `v`), and checks the
  bundle's sender against the round's winner.
* The protocol assumes no peer fails, and a silent peer blocks the rounds it hasn't answered.

Sources live in `crates/dlake-core` (project, `.dlake`, config, traces), `crates/dlake-net`
(transport, wire format), `crates/dlake-protocols` (the P2P protocol, trace merge) and
`crates/dlake-cli` (the binary); each row names a file inside its crate.

| file | role |
|---|---|
| `p2p.rs` | the P2P protocol: full mesh, votes, decisions, bundles, completion |
| `common.rs` | readiness tracking, and connections with the checked hello |
| `dlake.rs` | the `.dlake`: `distrilake profile`, loading and checking it, the project fingerprint |
| `config.rs` | `CONFIG.toml`, and supernode partitions |
| `merge_trace.rs` | the trace all-reduce that fills every peer's `save_trace` |
| `costs.rs` | `distrilake costs`: `w(v)` of every module with `perf stat`, in dependency order |
| `trace.rs` | `--trace`: each peer records what it sees first-hand; `distrilake trace` merges one run |
| `dag.rs` | `G = (V, E)`: loading `DAG.json`, its fingerprint; writing it from import headers (`distrilake dag`) |
| `workspace.rs` | how a node calls `lean` (LEAN_PATH, per-library `leanOptions`, Lake's output layout) |
| `proto.rs` | wire format, bundle packing |
| `main.rs` | command line, loading `w(v)`; dispatches to the P2P protocol |
| `dlake-sim/src/main.rs` | deterministic load-balancing model; keeps historical protocols 1–4 for comparison, `--protocol 4` models P2P |
| `viz/timeline.py` | figure of a run from its trace (progress, cluster load, per-peer load) |
| `viz/video.py` | MP4 of a run: slots, caches filling by bytes, upload/download flights |
| `viz/topology.py` | topology of the module DAG from a trace |

**Note:** nodes call `lean` directly, not Lake, so no Lake `.trace` files are written and
`lake build` would not treat the outputs as up to date. A node has an `.olean` for every
module; the `.ilean` and `.c` files exist only for modules that node compiled itself.

**Traces and the visualizers.** With `CONFIG.toml`, `save_trace = FILE` makes every node end
with the whole run's trace: when the build ends, every peer sends its records to every other
peer over the same addressing the build used and merges the received records, then writes the
result to its `save_trace`. A node that dies is an error: a partial merge would be silently
wrong. The lower-level commands instead take `--trace FILE` per node and merge by hand with
`distrilake trace`.

Each node records its own trace — `run`, `compile`, `built`, `send`, `recv`, `finish`, each
with a `ts` (Unix seconds) and `by` (node) — and `distrilake trace RUN.jsonl ...` merges one
run's files into the single sorted event file the visualizers read: `run`, one `claim` and one
`put` per module, one `get` per transfer, `finish`. There is no store, so `put` is `b(v)`
ready on its builder and `get` is the builder's send to that peer. Across hosts the merge
compares wall clocks, so it is as good as their clock synchronisation. The run record names the
protocol `"p2p"`. Older archived traces that say `4` still render in `viz/video.py`.

```
python viz/timeline.py RUN.jsonl run.png [--slots N]
python viz/video.py RUN.jsonl run.mp4 [--speed 10] [--fps 30]
```

The scripts need `matplotlib`, `numpy`, `Pillow` and `imageio-ffmpeg` (on this machine:
`/data/liguchan/miniconda/envs/normal/bin/python`). The trace carries times and sizes only, so
the figure is wall time against modules and running compiles.

**Tests:** `cargo test` (bundle format and malformed bundles/frames, the hello check, DAG
loading, import header parsing, `.dlake` validation, config validation, trace merging) and the
shell suites (real `lean`, one host): `tests/e2e.sh` for the lower-level P2P commands,
`tests/dlake_e2e.sh` for `profile|check|build` and `tests/supernode_e2e.sh` for shared disks.
The P2P protocol runs on `tests/fixture` (7 modules) and `tests/wide` (18 modules);
`tests/check_rules.py` checks each run against the doc from its event logs:
* each module built exactly once, and identical `.olean` outputs everywhere;
* running jobs + open requests ≤ `n` at every moment, and at most one open request per peer;
* every round decided identically on every peer, by the least-workload rule, with exactly one
  vote per peer per round.

The suite also checks that work spreads over several peers on the wide DAG, that a failing
module stops the build, that a missing `--dag`, a peer with a different DAG and a wrong token
are refused while a listening peer keeps serving, and that traced runs merge into one trace
that `tests/check_trace.py` accepts (one claim and put per module, one transfer per
(module, receiver), sorted, every node accounted for).

`tests/dlake_e2e.sh` covers the `profile|check|build` API: a stale `.dlake` is refused with the
reason, the P2P trace all-reduce leaves every peer with every node's records, and a `--no-cost`
`.dlake` warns. `tests/supernode_e2e.sh` covers two shared-disk groups: one bundle transfer per
other group, a `ready` notice per companion, both groups complete, and a node with a different
partition refused.

Earlier work is archived: the centralized v1–v3 implementation and its history are in
[`../archive/centralized-v1-v3/`](../archive/centralized-v1-v3/), the k slots + "taken" variant in
`../archive/remedy3-kslots/`, and the Python prototype, VM scripts and the earlier model and
simulators in `../archive/legacy/`.
