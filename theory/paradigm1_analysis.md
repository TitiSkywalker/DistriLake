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
3. **Real implementation, NS + Euler, N = 3 (2 workers) on the VMs** (`results/p1/N3`): every
   grant so far went to node 3 (VM n2), with up to 75 concurrent `lean` processes on it, while
   node 2 sat idle. The final numbers are below.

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

## Result of the real run (N = 3)

(filled in below when the run finishes)
