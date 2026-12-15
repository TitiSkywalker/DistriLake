# Archived: the centralized manager/worker protocols (v1–v3)

This directory keeps the three centralized protocols that preceded the current P2P design. They
were removed from the active implementation on 2026-12-15. The project now ships a single
protocol, P2P, which was previously called protocol v4.

The active design is [`../../theory/protocol.md`](../../theory/protocol.md); the current
implementation is `distrilake-rs/crates/dlake-protocols/src/p2p.rs`. This archive is kept for
history and for the ideas in the earlier protocols. It is not part of the Cargo workspace and
is not expected to build from this directory.

## What was archived

| here | was |
|---|---|
| `protocols/protocol1.rs`, `protocol2.rs`, `protocol3.rs` | `distrilake-rs/crates/dlake-protocols/src/protocol1.rs` … `protocol3.rs` |
| `protocols/centralized/manager.rs` | the manager shared by v1–v3: FCFS or weighted policy, grants, refusals, bundle pushes |
| `protocols/centralized/worker.rs` | the worker shared by v1–v3: `n` slots, request queue, workload attachment, builds |
| `protocols/centralized/msg.rs` | the manager/worker wire messages |
| `tests/e2e-all-protocols.sh`, `check_rules-all.py`, `dlake_e2e-all.sh` | snapshots of the test suite while all four protocols were active |
| `deploy/run-manager.yaml` | the k8s Job that started a manager and worker pods |

The protocol files were moved with `git mv`, so `git log --follow` still reaches their history.
The test scripts and the deployment YAML are copies; the live harness was edited in place to
cover P2P only. The old scripts here are snapshots, not runnable from this directory: they
expect to sit in `distrilake-rs/tests/` beside its fixture and release binary, and they call
the removed subcommands.

The former active CLI, configuration and trace-merge code was edited in place rather than
copied here. Its history is in the repository. In particular, `distrilake manager` and
`distrilake worker` were removed; `distrilake peer` and the P2P `profile|check|build` path
remain. The manager-side trace all-reduce (`Role::Manager` and `Role::Worker` in
`merge_trace.rs`) was removed with it.

## The three protocols

All three used the same architecture: node 1 was a manager, nodes 2..N+1 were workers, and the
manager kept the global assignment state. A worker held a local copy of the DAG and the
bundles it had received. Module `v` was ready once the worker held `b(u)` for every import `u`.
Ready modules waited in a local FIFO. The manager pushed each finished bundle to the other
workers, so every worker ended with the full set of modules.

### v1 — Centralized Single FCFS

Each worker could have at most one running job or one open request. It requested its oldest
ready module. The manager granted a module to the first requester and explicitly refused every
later request, which freed that worker to request its next module. A granted worker compiled
`v` at once, sent `b(v)` to the manager, and the manager pushed `b(v)` to all other workers.

### v2 — Centralized Multiple FCFS

The same FCFS manager, but each worker had `n` slots and kept itself busy while
`running jobs + open requests < n`. A refused request closed and immediately freed its slot.
This used more of each node's cores than v1; it did not use the module costs.

### v3 — Centralized Weighted Scheduling

The manager no longer decided first-come. Each request carried the worker's
`sum(w(v))` over its running jobs. When the first request for `v` arrived, the manager opened a
window of at most `t` seconds and collected other requests. It decided earlier if every worker
had requested `v`. The requester with the least attached workload won; ties went to the smaller
node index; the other candidates were explicitly refused. Requests arriving after the decision
were refused too. As in v2, each worker had `n` slots and could have several open requests,
which is exactly the source of the stale-workload effect that the P2P protocol later fixed with
`q = 1`.

## Former configuration and CLI

A `config.toml` selected v1–v3 with `protocol = "v1"` … `"v3"`. The manager used `workers` and
`listen` (and `t` for v3); workers used `manager_addr` and a 1-based id in 2..N+1. The manager
did not compile and was excluded from `supernode` groups, which had to cover every worker
exactly once. Unknown and role-specific keys were errors.

The lower-level commands were:

```text
distrilake manager --protocol P --root DIR --dag DAG.json --costs COSTS.json --workers N
                   [--listen ADDR] [--t SECONDS] [--events E.jsonl] [--token T]
distrilake worker  --protocol P --root DIR --dag DAG.json --costs COSTS.json --node I
                   --manager ADDR [--n JOBS] [--lean PATH] [--events E.jsonl] [--token T]
distrilake trace RUN.jsonl MANAGER_TRACE WORKER_TRACE...
```

A configured run wrote a per-manager trace and merged traces through the manager all-reduce.
The P2P protocol in that period was selected by `protocol = "v4"` and used `worker_addr`; it is
the direct ancestor of the current P2P-only configuration.

## Why they were removed

The manager was a single point of communication and did not contribute compilation cores.
Protocols v1 and v2 ignored module weights, and v3 could keep a stale workload snapshot across
several open requests. The final design removes the manager entirely and gives every peer the
same role, with `n` compile slots, weighted voting, and at most one active request per peer
(`q = 1`).

Keeping the old protocols also kept a second configuration shape, two more CLI commands, a
manager-side trace all-reduce, a separate deployment template, and most of the rule-checking
test harness alive. Removing them makes P2P the one supported protocol and the one deployment
path. The old protocols remain useful as historical stepping stones and are still modeled in
`dlake-sim`, which keeps its `--protocol 1..4` comparison modes. The simulator is a model, not
an implementation of the removed system.
