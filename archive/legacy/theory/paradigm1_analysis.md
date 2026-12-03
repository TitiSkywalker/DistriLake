# Paradigm 1 (centralized FCFS, push) does not parallelise: analysis

Written while exploring alone (2026-12-02 evening), to accompany `formalization.md`. It
doesn't change the doc. It reports what the paradigm as written does, and why.

## Claim

Under paradigm 1, **after the first wave of root modules, every module is built by the
worker that built one of its imports**. Unless the root wave is spread out, the whole project is
built on one worker, and adding workers gives no speedup.

## Why

Take any non-root module `v` and the worker `n` that built `v`'s last import `u` to finish.

* `n` holds `b(u)` the moment `u` finishes, and it already held the other imports (they finished
  earlier). So `n` requests `v` at once.
* Every other worker `m` gets `b(u)` only after the upload (`n → manager`) and the push
  (`manager → m`). It requests `v` at least `s(u)/B + s(u)/B` plus two network latencies later.
* FCFS gives `v` to the first request, so `n` wins. Even with infinite bandwidth, the two
  network hops (upload, push) always reach the manager after `n`'s single request does.

By induction, every module descends to the builders of the roots. The roots are requested by
every worker at t = 0, and the manager grants them in arrival order, so one worker's whole
batch of requests can arrive first and win all of them.

## Evidence

1. **Simulator** (`theory/paradigm1.py`, exact model of the doc and the code): the makespan
   is identical for N = 2, 3, 5, 9, 17 (1,551 s with measured a(v), 1,649 s with a = 1), and all
   modules land on one worker.
2. **Real implementation, toy project** (7 modules, N = 5 on one host): all 7 granted to node 2.
3. **Real implementation, NS + Euler, N = 3 (2 workers) on the VMs** (`results/p1/N3`): node 3
   (VM n2) built **2,654 of 2,659 modules**, node 2 built 5. See below.

## Consequences for the doc's analysis

* "provides real performance gains compared to single-node": not with FCFS as specified. The
  speedup over one worker is ~1.0 for any N.
* "no extra compilation work wasted": true, and it also means the other workers do nothing
  except receive pushes.
* The communication cost (`(N−1)·s(v)` pushed per module) is paid for nothing: the receiving
  workers never build anything.

## Minimal remedies (for the author to choose; not implemented)

The issue is that "first request" rewards whoever already holds the bundle. Options, from least
to most change:

1. **Grant on bundle arrival, not on request.** The manager decides who builds `v` only once
   `b(u)` has reached every worker (after the push). Then all workers' requests compete fairly,
   at the cost of the push latency on every edge.
2. **Load-aware FCFS.** Among requests arriving within a short window, grant to the worker with
   the fewest running builds. This is a small deviation from pure FCFS, and is where `k`
   (cores) re-enters the model.
3. **Bounded concurrency per worker (slots).** A worker requests only while it runs fewer than `k`
   builds. Then the owner of `u` can't take all of `u`'s dependents, and the rest spill over to
   other workers. This is what the earlier Lake-based prototype did (Lake's job pool + slots), and
   it scaled to ~22× on 8 nodes.

Option 3 is closest to "each node has `k` cores" in the setup. A worker with `k` cores asking
for its `(k+1)`-th build is the natural place for FCFS to hand work to someone else.

## Result of the real run (N = 3, `results/p1/N3`)

| | value |
|---|---|
| exit codes | manager 0, both workers 0; all 2,659 modules built, no failures |
| modules built per worker | node 3: 2,654, node 2: 5 |
| peak concurrent `lean` on node 3 | 75 (peak 21.4 GB of 32) |
| node 2 | peak 5 concurrent, 2.0 GB, otherwise idle except for receiving pushes |
| compile work `Σ w(v)` | 78,077 G instructions = 12,105 core-s (2,657 → 2,659 modules: the DAG now includes the 2 `ComparatorChallenges` modules, as the doc's "whole project" implies) |
| makespan | 2,466 s (host load 260 → 526 during the run; wall time is logistics only) |
| simulator replay, measured durations | 2,465 s (+0.0 %), and it also puts all modules on one worker |

So the paradigm-1 model (FCFS + push, no limit) reproduces the real system exactly once compile
durations are given, and the single-worker outcome is structural, not noise.

Compile slowdown against the idle-node profile: median 7.0× (75 compiles share 8 cores, plus
host load). One 8-core worker can't finish below `Σw / (8 cores)` = 1,513 s, so N = 3 gives the
same result as one worker, as predicted.

## Remedy 3 in the simulator (slots per worker)

Same simulator, same profiled `w(v)`, `a(v)`, `s(v)`, `B` = 1 GB/s; a worker keeps at most `s`
requests or builds outstanding and queues the rest locally:

| N (workers) | no limit (paradigm 1) | slots = 8 | slots = 16 | bound |
|---|---|---|---|---|
| 2 (1) | 1,551 s | 1,544 s | 1,549 s | 1,475 s |
| 3 (2) | 1,551 s | **830 s** | 971 s | 737 s |
| 5 (4) | 1,551 s | **594 s** | 699 s | 500 s |
| 9 (8) | 1,551 s | **559 s** | 700 s | 500 s |

Speedup over one worker: 1.0× for all N without a limit; 1.9× / 2.6× / 2.8× with slots = 8
(= `k`). Slots = 16 is worse than 8: a worker running more compiles than cores slows down the
critical chain. **Prediction (untested on the real system):** paradigm 1 + "a worker has at
most `k` builds outstanding" scales to within ~12–19 % of the bound.

## Paradigm 1 as revised (one request per worker + explicit refusal), N = 3 / 5 / 9

Predictions recorded before the runs (`prediction_plan1.json`, commit 71c067b; "official" =
w(v) = user instructions, one core per compile, i = 6.45 G/s, B = 1 GB/s):

| N (workers) | modules per worker | workers busy | makespan | predicted | measured / predicted |
|---|---|---|---|---|---|
| 3 (2) | 1,348 / 1,311 | 100 % | 4,237 s | 5,576 s | 0.76 |
| 5 (4) | 690 / 683 / 643 / 643 | 98 % | 2,076 s | 2,830 s | 0.73 |
| 9 (8) | 310–356 each | 94 % | 1,176 s | 1,476 s | 0.80 |

All runs: every module built exactly once, all nodes rc = 0.

**Speedups (load-independent check):** N = 3 → 5: measured 2.04×, predicted 1.97×. N = 3 → 9:
measured 3.60×, predicted 3.78×. The work splits evenly and every worker stays busy, as the model
says.

**The constant 0.73–0.80 factor** comes from the time conversion, not the protocol: a compile
uses ~1.2–1.3 cores on average (parallel proof elaboration), so it finishes faster than `w(v)/i`.
The factor is the same at every N (one compile per worker everywhere), so ratios are unaffected.
See `docs/IDEAS.md` (work/span).

**Host load** was ~265 for N = 3 and 5 and ~17 for N = 9 (the other job had stopped), yet all three
land at 0.73–0.80. With one compile per 8-core worker, a compile is barely affected by host load.
