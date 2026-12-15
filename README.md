# DistriLake: Distributed Lean 4 Compiler Framework

DistriLake compiles large Lean 4 projects across a peer-to-peer cluster. Every node compiles modules, shares artifacts, and participates in scheduling; no manager node is needed. A peer runs up to n Lean jobs at once and coordinates with the others using measured module costs.

As an example, [NavierStokesAndEuler](https://github.com/openai/NavierStokesAndEuler) has 2,659 modules and 78.89 T instructions. Measured with the P2P protocol on an Alibaba Cloud ACK spot cluster, build time falls from 2,514 s to 565 s as cluster size grows. Against the estimated serial baseline of 9,886 s, this is a 17.5× speedup.

![Speedup and efficiency](doc/figures/ns-speedup-efficiency.png)

The timeline below follows the same 16 pods × 4 slots run through 565 s: completed modules, cluster-wide compile concurrency, and per-pod activity. Concurrency averages about 19 of the 64 available slots, and the tail reflects the shrinking set of modules that are ready as the DAG narrows. All 16 pods contribute until late in the build.

![Timeline](doc/figures/ns-timeline.png)

## Installation

Software requirements:

- Linux and a Lean 4 toolchain
- Rust
- The perf tool for measuring module costs (optional; passing --no-cost to profile skips measurement)

Build the tool:

```bash
cargo build --release --manifest-path distrilake-rs/Cargo.toml
export PATH="$PWD/distrilake-rs/target/release:$PATH"
```

The distrilake CLI is now on your PATH.

## Quick start

Profile the project once on a machine that has it. This writes /path/to/project.dlake, containing the Lean module DAG, module costs, and a project fingerprint. For the two projects below, use a [precomputed .dlake file](#precomputed-dlake-files) instead.

```bash
distrilake profile /path/to/project
```

Put an identical copy of the project, its prebuilt .lake/packages, and the .dlake on every peer, and create a config.toml with a distinct id on each peer:

```toml
id = 1  # unique per peer
worker_addr = ["10.0.0.1:8765", "10.0.0.2:8765"]
n = 8
lean_project = "/path/to/project"
lean_dag = "/path/to/project.dlake"
```

Run on all peers at the same time:

```bash
distrilake check config.toml
distrilake build config.toml
```

The check command verifies connectivity and that every peer has the same inputs, and serves as a dry run of the mesh build will use. Optional keys include supernode, secret_key, save_trace, and lean; see the [interface documentation](doc/interface.md).

## Precomputed .dlake files

We provide precomputed .dlake files for NavierStokesAndEuler and Fermat's Last Theorem. Each contains the module DAG, per-module instruction costs, and the project fingerprint, and can be used directly with distrilake check and distrilake build; no profiling is required.

| Project | Snapshot | Modules | Download |
|---|---|---:|---|
| [NavierStokesAndEuler](https://github.com/openai/NavierStokesAndEuler) | f9e8bc5 | 2,659 | [NavierStokesAndEuler.dlake](benchmarks/NavierStokesAndEuler.dlake) |
| [Fermat's Last Theorem](https://github.com/anthropics/fermats-last-theorem) | 6e837e75 | 60,475 | [fermats-last-theorem.dlake](benchmarks/fermats-last-theorem.dlake) |

The NavierStokesAndEuler input uses the upstream toolchain. The Fermat's Last Theorem input pins lean-toolchain to v4.33.0 (the upstream commit pins v4.33.1). A .dlake is bound to its project sources, dependency manifests, and toolchain; DistriLake verifies the fingerprint before building and rejects a mismatched checkout.

## How it works

Peers form a full mesh. A peer with a ready module broadcasts a request with its current workload. Every peer votes once per round, and the least-loaded requester wins, ties going to the lower peer index. The winner compiles the module and broadcasts its .olean. Each peer has up to n compile slots and at most one active request. Peers that share a disk can be grouped into a supernode, so each bundle is sent once per group and read locally by its members. See the [protocol](doc/protocol.md) for details.

## Kubernetes

The NavierStokesAndEuler example above ran on an Alibaba Cloud ACK Kubernetes cluster: its 565 s result used 16 peer pods with 4 compile slots each. It demonstrates DistriLake as a working Kubernetes application.

A Job-based deployment recipe is in [example/](example/README.md).

## License

DistriLake is licensed under the Apache License, Version 2.0. Copyright 2026 Guchan Li.

See [LICENSE](LICENSE) and [NOTICE](NOTICE).
