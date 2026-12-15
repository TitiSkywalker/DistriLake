# DistriLake: Distributed Lean 4 Compilation Framework

DistriLake lets you compile Lean 4 projects across multiple machines in a cluster. Every machine is a peer: it compiles modules, shares artifacts, and participates in scheduling using measured module costs. There is no manager node, and each peer can run up to n Lean jobs at once.

On [NavierStokesAndEuler](https://github.com/openai/NavierStokesAndEuler), a 2,659-module project with 78.89 T instructions, build time falls from 2,514 s to 565 s on an Alibaba Cloud ACK spot cluster as cluster size grows. That is a 17.5× speedup over the estimated 9,886 s serial build.

![Speedup and efficiency](doc/figures/ns-speedup-efficiency.png)

The timeline below shows the 565 s run on 16 pods × 4 slots: modules completed, compile concurrency across the cluster, and activity on each pod. Concurrency averages about 19 of the 64 slots, and the tail reflects the shrinking set of ready modules as the DAG narrows. All 16 pods stay active late into the build.

![Timeline](doc/figures/ns-timeline.png)

## Installation

Requirements:

- Linux and a Lean 4 toolchain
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

The NavierStokesAndEuler file uses the upstream toolchain. The Fermat's Last Theorem file pins lean-toolchain to v4.33.0 (the upstream commit pins v4.33.1). Each .dlake file is tied to its project sources, dependency manifests, and toolchain; DistriLake checks the fingerprint before building and refuses to run on a mismatched checkout.

## How it works

Peers connect to each other in a full mesh. When a module is ready, its peer broadcasts a request with its current workload. Every peer votes once per round, and the least-loaded requester wins, with ties going to the lower peer index. The winner compiles the module and broadcasts its .olean. Each peer has up to n compile slots and at most one active request. Peers that share a disk can be grouped into a supernode, so each bundle is sent once per group and read locally by its members. See the [protocol](doc/protocol.md) for details.

## Kubernetes

The NavierStokesAndEuler results above come from a Kubernetes deployment on Alibaba Cloud ACK: the 565 s build ran on 16 peer pods with 4 compile slots each. It shows DistriLake running end to end on Kubernetes.

The Job-based deployment recipe is in [example/](example/README.md).

## License

DistriLake is licensed under the Apache License, Version 2.0. Copyright 2026 Guchan Li.

See [LICENSE](LICENSE) and [NOTICE](NOTICE).
