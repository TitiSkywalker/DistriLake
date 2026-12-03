# distrilake

Distributed Lean builds, implementing the four paradigms of `../theory/formalization.md`.

```
# paradigms 1-3: one manager + N workers (worker indices 2..N+1)
distrilake manager --paradigm P --root DIR --workers N [--listen ADDR] [--t SECONDS] [--events E.jsonl]
distrilake worker  --paradigm P --root DIR --node I --manager ADDR [--n JOBS] [--costs COSTS.json]
                   [--lean PATH] [--events E.jsonl]

# paradigm 4: N workers, no manager (indices 1..N)
distrilake peer --root DIR --node I --peers ADDR1,...,ADDRN --costs COSTS.json [--n JOBS]
                [--lean PATH] [--events E.jsonl]
```

| paradigm | manager | worker |
|---|---|---|
| 1 Centralized Single FCFS | first request wins, later ones refused | at most 1 running job + open request |
| 2 Centralized Multiple FCFS | same | at most `n` running jobs + open requests |
| 3 Centralized Weighted | waits ≤ `t` after the first request, least attached workload wins, others refused | as 2; each request carries `sum(w(v))` of running jobs |
| 4 Distributed Weighted | — | broadcasts request/give-up once per module; least workload wins on every worker (ties: smaller index); builder broadcasts `b(v)` |

* Every node has the project sources at `--root`, with dependencies prebuilt under
  `.lake/packages`. The DAG comes from the `import` headers.
* A module is ready on a worker once it holds `b(u)` for every import `u`; ready modules wait
  in a FIFO. A worker builds a granted module at once (`lean`) and returns or broadcasts `b(v)`.
* `COSTS.json` maps every module to `w(v)` (instructions), e.g. from an earlier build.
* Every build records its end-to-end instructions (`perf stat`, user + kernel, all threads).

**Choices the doc leaves open** (marked in the code):
* paradigm 3: ties go to the smaller node index (as in paradigm 4); the manager decides before
  `t` if every worker has already requested the module;
* paradigm 4: if every worker gives up on a module (nobody had a free place), the round decides
  nothing and the module is requested again in a new round; a worker exits once every worker
  has announced that it holds every module. The doc assumes no worker fails, and a silent
  worker blocks the rounds it hasn't answered.

| file | role |
|---|---|
| `dag.rs` | `G = (V, E)` from import headers; lakefile.toml libraries |
| `workspace.rs` | how a node calls `lean` (LEAN_PATH, per-library `leanOptions`, Lake's output layout) |
| `manager.rs` | paradigms 1–3: FCFS or weighted grants, refusals, pushes |
| `worker.rs` | paradigms 1–3: local bundle state, `n` places, requests with workload, builds |
| `peer.rs` | paradigm 4: full mesh, one vote per worker per module, decisions, broadcasts |
| `proto.rs` | wire format, bundle packing |

**Note:** nodes call `lean` directly, not Lake, so no Lake `.trace` files are written and
`lake build` would not treat the outputs as up to date. The `.olean`/`.ilean`/`.c` files are
complete and identical on every node.

**Tests:** `cargo test` (bundle format, import header parsing) and `tests/e2e.sh` (real `lean`, one
host). Every paradigm runs on `tests/fixture` (7 modules) and paradigms 2–4 also on `tests/wide` (18
modules); `tests/check_rules.py` checks each run against the doc from its event logs:
* each module built exactly once, and identical outputs everywhere;
* running jobs + open requests ≤ `n` at every moment;
* paradigms 1–2: each module assigned to its first requester;
* paradigm 3: assigned to the least-workload candidate, others refused;
* paradigm 4: every round decided identically on every worker, by the least-workload rule, with
  exactly one vote per worker per round.

The suite also checks that work spreads over several workers on the wide DAG, and that a failing
module stops the build.

An earlier experimental variant (k slots + "taken" reply, before paradigm 2 was specified) is
archived in `../archive/remedy3-kslots/`.
