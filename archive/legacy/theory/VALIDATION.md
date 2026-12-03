# Validating the model against 11 runs

Runs: run 2 (Python, FCFS, 8 nodes), run 3b (Rust, FCFS, 8 nodes), and the Rust policy matrix
{fcfs, descendants, critical-path} × {2, 3, 8 nodes}. All have complete instruction counts and
every node up to date afterwards. Module profile: Lake's exact compile command replayed alone, 3 repeats
(`results/profile/`). Instructions match the builds' counts to 0.000 % (median).

The model has two parts, checked separately.

## Part 1: dataflow and scheduling, verified within 4 %

Input: each run's *measured* per-compile durations, its N and its policy. Output: makespan.
This checks dependencies, request latency `δ = 0.1 s`, the store relay, coordinator dispatch
and Lake's job pool `J = 64`, independently of how fast compiles run.

| run | measured s | predicted s | error |
|---|---|---|---|
| run2 (Python, 8n, fcfs) | 636 | 611 | +4.0 % |
| run3b (Rust, 8n, fcfs) | 595 | 579 | +2.7 % |
| 2n fcfs | 1208 | 1193 | +1.2 % |
| 2n descendants | 1033 | 1022 | +1.1 % |
| 2n critical-path | 1012 | 998 | +1.3 % |
| 3n fcfs | 800 | 779 | +2.7 % |
| 3n descendants | 1098 | 1070 | +2.6 % |
| 3n critical-path | 929 | 914 | +1.6 % |
| 8n fcfs | 736 | 717 | +2.7 % |
| 8n descendants | 740 | 719 | +2.9 % |
| 8n critical-path | 745 | 727 | +2.5 % |

Median |error| 2.6 %, max 4.0 %, always positive: a small per-module overhead remains
unmodelled. Without `J` the 2- and 3-node runs with informed policies were off by up to
9.3 %.

## Part 2: compile speed, not verified on this machine

Input: profiled work `w(v)`, parallelism `a(v)` (CPU / wall), 8 cores shared by water-filling.
Replaying each run's actual start times, measured compile durations are 1.07–1.96× the model's,
and the factor depends on the run:

* It grows with **host load** (another session kept the host at load 240–730 on 256 threads):
  the 3-node descendants and critical-path runs at load 665–727 are the slowest (1.96, 1.80).
* At equal load it grows with **node CPU demand**: 2-node critical-path, 1.01 below 2 busy cores up to
  1.74 above 10.
* Part of it is CPU time itself: in the 2-node runs the same instructions took 17 % more
  CPU seconds than in the profile (lower IPC, shared caches and memory bandwidth).

Instruction counts are unaffected by any of this (0.02 %). The model's predictions in
core-instructions are deterministic, but turning them into wall time on a host shared with
other jobs needs an extra contention factor the model doesn't have. Testing part 2 needs an idle
host, or dedicated machines.

## Predictions of the corrected model (idle host, `results/profile`, `J = 64`)

`W` = 11,797 core-s, span chain `L` = 508 s, parallelism 23.2 (the single-threaded model said 14.4).

| N | bound s | fcfs | descendants | critical-path |
|---|---|---|---|---|
| 1 | 1475 | 1542 s (+4.6%) | 1516 s (+2.8%) | 1526 s (+3.5%) |
| 2 | 737 | 859 s (+16.5%) | 809 s (+9.7%) | 821 s (+11.3%) |
| 3 | 508 | 656 s (+29.2%) | 643 s (+26.6%) | 686 s (+35.0%) |
| 4 | 508 | 594 s (+17.1%) | 607 s (+19.6%) | 624 s (+22.8%) |
| 8 | 508 | 605 s (+19.2%) | 605 s (+19.2%) | 605 s (+19.2%) |

(Makespan and percent over `max(W/(N·c), L)`; `simulate.py --jobs 64`.)

**Policy order, measured against predicted:**
* 8 nodes: predicted an exact tie (605 s for all three); measured a tie (736 / 740 / 745 s). ✔
* 2 nodes: predicted fcfs worst (859 s), with descendants 809 and critical-path 821; measured fcfs worst
  (1208 s), with critical-path 1012 and descendants 1033. Who is worst matches; the order of
  the two informed policies is within noise both in prediction (1.5 %) and in measurement (2 %).
* 3 nodes: predicted critical-path worst (686 s against 643–656); measured order set by host load
  (fcfs ran at load 254, the others at 665–727), so this run can't decide it.

**Open question the model raised.** With `J = 64` the coordinator only sees modules Lake has
already requested. Once Lake's pool is full, Lake decides which ready modules get requested
next, and the model assumes oldest first. That is why critical-path loses its edge at 2–4
nodes: its priorities can't reach modules that are still queued inside Lake. Two follow-ups:
measure Lake's real queue order, and raise `J` (e.g. 256), which the model predicts gives
the scheduler back its choice.

## The J test (2 nodes, Lake job pool 256 vs 64)

Prediction saved before the runs (`prediction_2nodes_J.json`): raising `J` from 64 to 256
leaves fcfs unchanged and makes critical-path the best policy (782 s against 825 descendants,
862 fcfs). All three J = 256 runs passed (instruction counts complete, both nodes up to date)
and ran at the same host load (257–261), so they compare with each other directly.

| policy | J = 64 measured | J = 256 measured | part-1 check (J = 256) |
|---|---|---|---|
| fcfs | 1208 s | 1015 s | +0.4 % |
| descendants | 1033 s | 949 s | +1.0 % |
| critical-path | 1012 s | **934 s** | +1.2 % |

* **Ranking at J = 256 matches the prediction:** critical-path < descendants < fcfs. ✔
* **Margins:** predicted 5.2 % (cp vs descendants) and 9.3 % (cp vs fcfs); measured 1.6 % and
  8.0 %. The order is right but the cp/descendants gap is smaller than predicted, and both
  are within noise of each other.
* **Part 1 (dataflow + scheduling with measured durations) stays within 1.2 % on all three.**
  Over 14 runs: max error 4.0 %.
* **Not predicted:** fcfs also got faster with J = 256 (1208 → 1015 s), while the model said J
  doesn't affect it. Most of this is host load: the J = 64 fcfs run had load 415 against ~260, and
  its compile slowdown was 1.84 against 1.58. After dividing by each run's median slowdown, fcfs is
  658 against 643 s (−2 %).
