# DistriLake: a deterministic model of distributed Lean builds

Given each module's instruction count, the size of its build outputs, and the network
bandwidth, the build becomes deterministic. Every schedule's makespan, and so the
speedup of every policy, can be computed without running anything. Experiments check the
model; they are not needed to get the numbers.

## 1. Input

| symbol | meaning | source |
|---|---|---|
| `G = (V, E)` | module import DAG; `(u, v) ∈ E` means `v` imports `u` | file headers (`work/ns/dag_instr.json`) |
| `w(v)` | instructions to compile `v` (user + kernel) | `perf stat` per compile; repeats to 0.02 % (user) |
| `a(v)` | parallelism of `v`'s compile: cores it can keep busy (Lean elaborates proofs in parallel) | CPU time ÷ wall time of `v` compiled alone on an idle node |
| `s(v)` | bytes of `v`'s build outputs (`.olean*`, `.ilean`, `.c`) | the bundle size in the store |
| `N`, `k` | number of nodes, compile slots per node (`k = 8`) | cluster |
| `r` | instructions per second of one core | calibrated, see §5 |
| `B` | link bandwidth per node, bytes/s, full duplex | network |
| `δ` | per-module latency: Lake noticing a module is ready + request round trip | calibrated, see §5 |
| `J` | Lake's job pool per node (`LEAN_NUM_THREADS`, 64 in every run) | configuration |

Derived quantities:

* span `p(v) = w(v) / (a(v)·r)`: compile time on an otherwise idle node
* transfer time `c(v) = s(v) / B`
* total work `W = Σ_v w(v)`; it uses `W / r` core-seconds wherever and however it runs
* critical path `L = max over chains P of Σ_{v∈P} (p(v) + δ)`. Communication isn't
  included, because a chain kept on one node never transfers.

> **Correction (found by experiment).** The first version of this model treated a
> compile as single-threaded (`a = 1`). The measured runs then finished up to 40 % *below*
> that model's lower bound, which is impossible if the model is right. A Lean compile alone
> on a node runs at up to ~8 cores (fastest observed rate 31.5 G/s, median 6.6 G/s, against
> ~4 G/s per core). The chain bound must use spans, not work.

## 2. Execution semantics (what DistriLake does)

1. Every node runs a full `lake build`. Lake on node `n` *requests* `v` as soon as every
   import of `v` is present **on `n`**. A module is present on `n` if `n` compiled it, or
   once its bundle has arrived at `n`. A request occupies one of Lake's `J` jobs on `n` until
   `v` is present there, whether `n` builds it or waits for it. When all `J` are occupied,
   newly ready modules queue inside Lake (found by experiment: on 2 nodes the pool was full
   13 % of the time, adding 10–13 s gaps on the critical chain).
2. The coordinator keeps a global ready set: modules that someone requested, nobody has
   started, and whose imports are present on at least one requester. A **policy** picks
   both the next module and a node with a free slot that has requested it.
3. The chosen node compiles `v` in one of its `k` slots. The node's `k` cores are shared
   by its running compiles by **water-filling**: each gets an equal share, capped at
   its `a(v)`, and capacity left by capped compiles goes to the others. Rates change only
   when a node's set of compiles changes, so the schedule is exact and event-driven.
4. When the compile ends, the bundle goes builder → store → every other node. Each step takes
   `s(v) / B` on the sending and on the receiving link, shared fairly with other transfers on
   the same link.
5. Every node must end with every module, so in total `(N - 1)·s(v)` bytes leave the store
   for each module.

The start time of `v` on its builder `π(v)`:

```
ready(v) = max over imports u of  avail(u, π(v)) + δ
avail(u, n) = finish(u)                 if π(u) = n
            = finish(u) + 2·c(u) + q    otherwise   (store hop; q = link queueing)
start(v) ≥ ready(v),  and at most k compiles run on a node at any time
makespan C = max_v finish(v)
```

## 3. Bounds (valid for every policy)

```
C ≥ C_LB = max( W / (N·k·r),  L )        (work bound, chain bound with spans)
```

* List scheduling, which never idles a slot while the ready set is non-empty, guarantees
  `C ≤ W/(N·k·r) + L` (Graham). It is never more than 2× from optimal.
* The policy only matters around the crossover `N·k ≈ W·/(r·L)`, the DAG's *parallelism*
  `W/(r·L)`. Far below it every work-conserving policy reaches `W/(N·k·r)`; far above it
  every policy reaches `L`.
* With `a = 1` (the first version): `W = 75,565 G`, chain `5,260 G` (97 modules), parallelism
  14.4, crossover at 2 nodes. With measured spans the chain is shorter, so the
  parallelism is higher and the crossover moves to more nodes. The numbers follow
  once `a(v)` is profiled (§5).

Network term. The store sends `(N - 1)·Σ s(v)` bytes in total, so
`C ≥ (N - 1)·Σ s(v) / B_store`. With `Σ s = 1.67 GB`, `N = 8` and a 100 Gbit/s store link this is 0.9 s,
next to a makespan of several hundred seconds. The network is not a bottleneck for this project at
HPC bandwidths. It becomes one when `B < (N - 1)·Σ s / (W/(N·k·r))`, about 0.15 Gbit/s at 8 nodes.

## 4. Policies

Each policy fixes (a) the **priority** of a ready module and (b) the **placement** among
requesting nodes with a free slot.

| paradigm | policy | priority | placement | uses |
|---|---|---|---|---|
| no information | `fcfs` | first request time | first requester | nothing |
| partial (graph) | `descendants` | most transitive dependents | requester with most free slots | `G` |
| full (graph + costs) | `critical-path` | largest bottom level `b(v) = w(v)/r + δ + max_{v→x} b(x)` | requester with most free slots | `G`, `w` |

`critical-path` is HLFET (highest level first, with estimated times) list scheduling. On
this DAG it reaches `C_LB` to within 0.1 % at every cluster size except the crossover (§6).

Not yet implemented: placement that keeps the predecessor on the chain local
(`π(v) = π(argmax_u finish(u))`), which removes `2·c(u)` from chain edges; and HEFT-style
static assignment. The model covers both, and the simulator can evaluate them before they
are built.

## 5. Calibration

There are only two free parameters. Both are measured once and then fixed for every prediction.

* `δ`, the latency from a dependency finishing to the next request on the same node: median 100 ms, p90 159 ms
  (run 3b, 280 same-node edges). Upload end → store: 2 ms. Fetch service: below 1 ms.
* `r`: instructions per second per core, ~4 G/s on this CPU's busy threads. It depends on
  host load; the instruction counts don't.
* `a(v)`: profiled once by compiling each module alone on an idle 8-core VM
  (`work/xfer/profile_modules.sh`: instructions, task-clock, wall). The runs also record
  `cpu_s` per compile from now on.

**The model's prediction is expressed in core-instructions.** The simulator's clock is
core-instructions, one core executing 1 per unit, so a compile alone takes `w/a`. It predicts
the makespan `C` in those units and the speedup `W / C`; neither depends on `r`. `r` only
converts δ and `B` into the clock, and converts `C` into wall seconds for orientation.

## 6. What the model predicts (`theory/simulate.py`, `δ = 0.1 s`, `B = 100 Gbit/s`)

See `theory/predictions.md`. They are generated by the simulator, not edited by hand.

## 7. How experiments test it

For every run in `results/`:

1. Replay the run's own per-module instruction counts through the simulator with the
   run's `N` and policy.
2. Compare predicted and measured: makespan in instructions, speedup, and the realised critical chain.
3. Compare the measured order of policies at each `N` with the predicted order.

Measured makespan in instructions is the run's wall makespan (first request to last
`put`) times the run's own aggregate compile rate `r_run = Σ w / Σ compile seconds`. This
converts the measurement onto the instruction axis using the same `r` the run actually had.
