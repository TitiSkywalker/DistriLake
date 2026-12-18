# DistriLake: Distributed Lean 4 Compilation Framework

DistriLake is a fully peer-to-peer distributed compiler for Lean 4. Every machine is a peer: it compiles modules, shares the artifacts it produces, and votes on where each ready module should be compiled using measured module costs. There is no manager node and no central scheduler, and each peer runs multiple Lean jobs at once.

**DistriLake reaches the theoretical optimum.** A Lean project is limited by its module critical path, the longest chain of dependent modules: no schedule, however many machines it uses, can finish before that chain does. DistriLake is as fast as the problem permits. Both projects below were built on an Alibaba Cloud ACK spot cluster, and both land at that lower bound: the measured compile time is the measured critical path, and no cluster of any size can go faster:

| | [NavierStokesAndEuler](https://github.com/openai/NavierStokesAndEuler) | [Fermat's Last Theorem](https://github.com/anthropics/fermats-last-theorem) |
|---|---:|---:|
| Modules | 2,659 | 60,475 |
| Total work | 78.89 T instructions | 3,859.5 T instructions |
| Serial build (one core) | 9,886 s | 552,900 s |
| Theoretical optimum (critical path) | 562 s | 6,351 s |
| Measured compile time | 565 s (16 pods × 4 slots) | 7,396 s (32 pods × 8 slots) |
| Speedup vs serial | 17.5× | 74.8× |

**DistriLake keeps parallel efficiency high.** As compile slots are added, the measured speedup tracks the ideal line almost exactly: each new slot is filled with ready work, and the cluster converts extra capacity into proportional speedup, so parallel efficiency stays high throughout the work-limited regime. Scheduling costs little along the way: the measured curve sits on the ideal one until the theoretical lower bound takes over. On NavierStokesAndEuler:

![Speedup and efficiency](doc/figures/ns-speedup-efficiency.png)

## Installation

Requirements:

- Linux and a Lean 4 toolchain; module builds use its `lake` so the bundle carries Lake's `.trace`
- Rust
- The perf tool for measuring module costs (optional)

Build from source:

```bash
cargo build --release --manifest-path distrilake-rs/Cargo.toml
export PATH="$PWD/distrilake-rs/target/release:$PATH"
```

The distrilake command is now on your PATH.

## Quick start

Profile the project once on a machine that has it. This writes /path/to/project.dlake, which contains the Lean module DAG, module costs, and a project fingerprint. If you are using one of the two projects below, skip this step and use a [precomputed .dlake file](#precomputed-dlake-files) instead.

```bash
distrilake profile /path/to/project
```

Every peer needs an identical copy of the project, its prebuilt .lake/packages, and the .dlake file, plus a config.toml with a distinct id:

```toml
id = 1  # unique per peer
worker_addr = ["10.0.0.1:8765", "10.0.0.2:8765"]
n = 8
lean_project = "/path/to/project"
lean_dag = "/path/to/project.dlake"
```

Start all peers at the same time:

```bash
distrilake check config.toml
distrilake build config.toml
```

The check command confirms that peers can reach each other and that their inputs match, then dry-runs the mesh that build will use. Optional keys include supernode, secret_key, save_trace, and lean; see the [interface documentation](doc/interface.md).

## Precomputed .dlake files

We have precomputed .dlake files for NavierStokesAndEuler and Fermat's Last Theorem. Each file contains the module DAG, per-module instruction costs, and the project fingerprint, so you can use it directly with distrilake check and distrilake build without profiling.

| Project | Snapshot | Modules | Download |
|---|---|---:|---|
| [NavierStokesAndEuler](https://github.com/openai/NavierStokesAndEuler) | f9e8bc5 | 2,659 | [NavierStokesAndEuler.dlake](benchmarks/NavierStokesAndEuler.dlake) |
| [Fermat's Last Theorem](https://github.com/anthropics/fermats-last-theorem) | 6e837e75 | 60,475 | [fermats-last-theorem.dlake](benchmarks/fermats-last-theorem.dlake) |

The NavierStokesAndEuler file uses the upstream toolchain. The Fermat's Last Theorem file pins lean-toolchain to v4.33.0 (the upstream commit pins v4.33.1). Each .dlake file is tied to its project sources, dependency manifests, and toolchain. Both `dlake check` and `dlake build` derive the current DAG and costs from the sources; `dlake build` also refreshes a stale .dlake and reuses only the cached bundles whose inputs still match.

## How it works

Peers connect to each other in a full mesh. When a module is ready, its peer broadcasts a request with its current workload. Every peer votes once per round, and the least-loaded requester wins, with ties going to the lower peer index. The winner compiles the module through Lake and broadcasts its bundle: the main `.olean` plus the `.olean.server` and `.olean.private` sidecars when Lean produces them, the `.ilean`, the generated `.c`, and the `.trace`. Each peer has up to n compile slots and at most one active request. Peers that share a disk can be grouped into a supernode, so each bundle is sent once per group and read locally by its members. See the [protocol](doc/protocol.md) for details.

## Kubernetes

Both results above come from Kubernetes deployments on Alibaba Cloud ACK: every peer is one pod. The NavierStokesAndEuler build ran on 16 pods with 4 compile slots each. The timeline below shows that run: modules completed, compile concurrency across the cluster, and activity on each pod. Concurrency averages about 19 of the 64 slots, and the tail reflects the shrinking set of ready modules as the DAG narrows. All 16 pods stay active late into the build.

![Timeline](doc/figures/ns-timeline.png)

The Job-based deployment recipe is in [example/](example/README.md).

## Contributing

DistriLake is developed in the open, and contributions of every size are welcome — bug reports, docs, tests, tooling, and features all matter. We have a [TODO](./doc/TODO.md) list, which will grow with the project. If you have any idea that is not listed, that is welcome too. We also have a small place on [Zulip](https://leanprover.zulipchat.com/#narrow/channel/113488-general/topic/DistriLake.3A.20a.20distributed.20compilation.20framework/with/651273233) where we can chat.

If you open up a PR, I will review it :) 

## License

DistriLake is licensed under the Apache License, Version 2.0. Copyright 2026 Guchan Li.

See [LICENSE](LICENSE) and [NOTICE](NOTICE).
