# distrilake

Distributed Lean builds, implementing the four paradigms of `../theory/formalization.md`.

**Inputs** (the same on every node): the Lean project (`--root`), its DAG `G = (V, E)`
(`--dag DAG.json`) and `w(v)` for every module (`--costs COSTS.json`).

```
# DAG.json from the project's import headers, and w(v) of every module, measured with perf
distrilake dag   --root DIR --out DAG.json
distrilake costs --root DIR --dag DAG.json --out COSTS.json [--jobs J] [--events E.jsonl]

# paradigms 1-3: one manager + N workers (worker indices 2..N+1)
distrilake manager --paradigm P --root DIR --dag DAG.json --costs COSTS.json --workers N
                   [--listen ADDR] [--t SECONDS (default 0.1)] [--events E.jsonl] [--token T]
                   [--trace FILE]
distrilake worker  --paradigm P --root DIR --dag DAG.json --costs COSTS.json --node I --manager ADDR
                   [--n JOBS (default 8)] [--lean PATH] [--events E.jsonl] [--measure] [--token T]
                   [--trace FILE]

# paradigm 4: N workers, no manager (indices 1..N)
distrilake peer --root DIR --dag DAG.json --costs COSTS.json --node I --peers ADDR1,...,ADDRN
                [--n JOBS] [--lean PATH] [--events E.jsonl] [--measure] [--token T] [--trace FILE]

# traces -> the visualizers' input (every node's trace of one run, then render)
distrilake trace RUN.jsonl MANAGER_TRACE WORKER_TRACE...   # paradigms 1-3
distrilake trace RUN.jsonl PEER_TRACE...                   # paradigm 4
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

| paradigm | manager | worker |
|---|---|---|
| 1 Centralized Single FCFS | first request wins, later ones refused | at most 1 running job + open request |
| 2 Centralized Multiple FCFS | same | at most `n` running jobs + open requests |
| 3 Centralized Weighted | waits ≤ `t` after the first request, least attached workload wins, others refused | as 2; each request carries `sum(w(v))` of running jobs |
| 4 Distributed Weighted | — | broadcasts request/give-up once per module; least workload wins on every worker (ties: smaller index); builder broadcasts `b(v)` |

* Every node has the project sources at `--root`, with dependencies prebuilt under
  `.lake/packages`.
* **Every node checks its peers' inputs:** the hello carries fingerprints of the DAG and of
  `w(v)`, so a node started with a different DAG or costs is refused (with the reason) instead of
  corrupting the build. `--token T` (or `$DISTRILAKE_TOKEN`) adds a shared secret; it is sent in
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
* With `--measure` (worker, peer), every build records its end-to-end instructions (`perf stat`,
  user + kernel, all threads); missing counters are an error. Off by default: the events then
  log `instr_u`/`instr_k` as null and `perf` is not needed (e.g. in containers).

**Choices the doc leaves open** (marked in the code):
* paradigm 3: ties go to the smaller node index (as in paradigm 4); the manager decides before
  `t` if every worker has already requested the module;
* paradigm 4: if every worker gives up on a module (nobody had a free place), the round decides
  nothing and the module is requested again in a new round; a worker exits once every worker
  has announced that it holds every module. The doc assumes no worker fails, and a silent
  worker blocks the rounds it hasn't answered.
* paradigm 4: links are independent, so `b(v)` can arrive before the last vote of `v`'s round;
  the worker still completes that round (closing its own open request for `v`), and checks the
  bundle's sender against the round's winner.

| file | role |
|---|---|
| `paradigm1.rs` | Paradigm 1: n = 1, FCFS manager |
| `paradigm2.rs` | Paradigm 2: `n` places, FCFS manager |
| `paradigm3.rs` | Paradigm 3: `n` places + workload, weighted manager with timeout `t` |
| `paradigm4.rs` | Paradigm 4: the whole distributed protocol (full mesh, votes, decisions, broadcasts) |
| `centralized/manager.rs` | manager shared by paradigms 1–3 (FCFS or weighted `Policy`, refusals, pushes) |
| `centralized/worker.rs` | worker shared by paradigms 1–3 (`n` places, requests with optional workload, builds) |
| `common.rs` | readiness tracking, and connections with the checked hello, used by every paradigm |
| `costs.rs` | `distrilake costs`: `w(v)` of every module with `perf stat`, in dependency order |
| `trace.rs` | `--trace`: each node records what it sees first-hand; `distrilake trace` merges one run |
| `dag.rs` | `G = (V, E)`: loading `DAG.json`, its fingerprint; writing it from import headers (`distrilake dag`) |
| `workspace.rs` | how a node calls `lean` (LEAN_PATH, per-library `leanOptions`, Lake's output layout) |
| `proto.rs` | wire format, bundle packing |
| `main.rs` | command line, loading `w(v)`; dispatches to the paradigm files |
| `viz/timeline.py` | figure of a run from its trace (time or instruction axis, per-worker load) |
| `viz/video.py` | MP4 of a run: slots, caches filling by bytes, upload/download flights |

Each `paradigmK.rs` starts with that paradigm's rules from the doc. Paradigms 1–3 differ only in the
settings they pass to the shared centralized manager and worker.

**Note:** nodes call `lean` directly, not Lake, so no Lake `.trace` files are written and
`lake build` would not treat the outputs as up to date. The `.olean`/`.ilean`/`.c` files are
complete and identical on every node.

**Traces and the visualizers.** `--trace FILE` makes a node write its own trace: `run`,
`compile`, `built`, `upload`, `send`, `recv`, `finish`, each with a `ts` (Unix seconds) and
`by` (node). `distrilake trace RUN.jsonl ...` merges one run's files into the single sorted
event file the visualizers read: `run`, one `claim` and one `put` per module, one `get` per
transfer, `finish`. Paradigms 1-3 take `put` and `get` from the manager (upload and push);
paradigm 4 has no store, so `put` is b(v) ready on its builder and `get` is the builder's send
to that peer. Across hosts the merge compares wall clocks, so it is as good as their clock
synchronisation.

```
python viz/timeline.py RUN.jsonl run.png [--x instr]
python viz/video.py RUN.jsonl run.mp4 [--speed 10] [--fps 30]
```

The scripts need `matplotlib`, `numpy`, `Pillow` and `imageio-ffmpeg` (on this machine:
`/data/liguchan/miniconda/envs/normal/bin/python`). Without `--measure` on the nodes the trace
has no instruction counts and only the time axis can be drawn.

**Tests:** `cargo test` (bundle format and malformed bundles/frames, the hello check, DAG
loading, import header parsing) and `tests/e2e.sh` (real `lean`, one host). Every paradigm runs on `tests/fixture` (7 modules) and paradigms 2–4 also on `tests/wide` (18
modules); `tests/check_rules.py` checks each run against the doc from its event logs:
* each module built exactly once, and identical outputs everywhere;
* running jobs + open requests ≤ `n` at every moment;
* paradigms 1–2: each module assigned to its first requester;
* paradigm 3: assigned to the least-workload candidate, others refused;
* paradigm 4: every round decided identically on every worker, by the least-workload rule, with
  exactly one vote per worker per round.

The suite also checks that work spreads over several workers on the wide DAG, that a failing
module stops the build, that a missing `--dag`, a node with a different DAG and a wrong token
are refused while the manager keeps serving the right worker, and that traced runs of
paradigms 1-4 merge into one trace that `tests/check_trace.py` accepts (one claim and put
per module, one transfer per (module, receiver), sorted, every node accounted for).

Earlier work is archived: the k slots + "taken" variant in `../archive/remedy3-kslots/`, and the
Python prototype, VM scripts and the earlier model and simulators in `../archive/legacy/`.
