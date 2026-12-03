# Archived: the pre-formalization stack

Everything that preceded the four-paradigm Rust implementation (`../../distrilake-rs`), moved
here unchanged on 2026-12-03 with `git mv`, so `git log --follow` still reaches its history.
Paths inside these files refer to their original locations (`distrilake/`, `scripts/`,
`theory/`, `work/xfer/`); they are kept for reference and are not expected to run from here.

| here | was | what |
|---|---|---|
| `python-prototype/` | `distrilake/` | Lake-wrapper prototype: `coordinator.py` (HTTP claims + store), `wrapper.py` (as Lake's `lean`), VM experiment driver, timeline/video plots |
| `scripts/` | `scripts/` | VM drivers (policy matrix, J = 256, paradigm-1 runs, profiling, net bench), `dag.py` (DAG + seconds from a Lake log), `policy_sim.py`, `compare.py` |
| `theory/` | `theory/` (all but `formalization.md`) | the earlier deterministic model (`MODEL.md`), its validation against 11 runs (`VALIDATION.md`), simulators (`simulate.py`, `paradigm1.py`), verifiers and saved predictions, the paradigm-1 analysis |
| `docs/IDEAS.md` | `docs/IDEAS.md` | parked idea: per-module parallelism from work/span instruction counts |
| `work-xfer/` | `work/xfer/` | helper scripts copied into the VMs (worker start, memory sampling) |

Measured data from those runs stays in the (untracked) `results/` directory.

The current design is `theory/formalization.md`; its implementation is `distrilake-rs/`.
