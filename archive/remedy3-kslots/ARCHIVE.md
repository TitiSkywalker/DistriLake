# Archived: k slots + "taken" reply (experimental)

Snapshot of distrilake-rs as of commit 8821c3a (before the switch to the author's plan).
Kept as an experiment, not the main implementation.

* Worker `--slots k`: at most k modules requested-and-not-yet-present; ready modules beyond that
  wait in a local FIFO.
* Manager `--reply-taken`: a request for a module already assigned elsewhere is answered with
  `{"op":"taken"}`, which frees the requester's slot at once.
* Without either flag it behaves exactly like paradigm 1 as first written (no limit, losing
  requests ignored).

Result (NS + Euler, N = 3, k = 8): modules split 1,403 / 1,256, makespan 1,175 s against
2,466 s for unmodified paradigm 1 (results/p1/N3_remedy3, theory/paradigm1_analysis.md).
Simulator (idle host): 828 / 607 / 545 s at N = 3 / 5 / 9.

The main crate (../../distrilake-rs) implements the author's plan instead: one request per
worker at a time, explicit refusal.

Build: `cargo build --release` here produces `distrilake-kslots`.
