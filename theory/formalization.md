# The Math Behind DistriLake

## Setup and Notations
The goal is to make Lean compilation distributed among the nodes. Suppose we have `N` nodes in a cluster. Each node has `k` CPU cores and enough memory/disk size for a full compilation. Each core executes `i` instructions per second. Nodes are connected via network with bandwidth `B`.

Lean project is modeled as a DAG `G = (V, E)`, where each graph node `v` is a Lean module. Edge `(u, v) ∈ E` means `v` imports `u`. Let `w(v)` denote the total instructions used to compile module `v`. Compilation process generates `.olean*`, `.ilean`, `.c` files that are crutial to our design, which we define as bundle `b(v)`. Let `s(v)` denote the size of `b(v)`.

**How it works**

Lean's compiler `lake` can compile module `v` given `b(u)`, where `u` is `v`'s dependency. We therefore split work among nodes, collect the bundles, and sync bundles among all nodes.

> Note: we need one full build to extract the DAG. This is done using Treant Lean Analyzer. Then, the DAG can be distributed and shared across machines.

## Paradigm 1: Centualized FCFS
This paradigm is centualized: node 1 (manager node) keeps global build results, and node 2-N (worker nodes) compile the modules. Initially, each worker is assigned with the DAG. Worker constantly monitor what bundle they have locally, and compare it with each module's dependencies. Whenever a worker discovers that it has all module `v`'s dependency bundles, it sends a request to the manager node. 

The manager node has a coordinator with all global information. When multiple requests arrive from different worker nodes for module `v`, it assigns the job to the first node with the request. This is the first-come-first-serve (FCFS) policy.

After a node gains permission from manager node, it starts building module `v` immediately. When it finishes, it sends `b(v)` to manager node using internet. The manager then sends `b(v)` to all other nodes, so that each node has a full copy of the built project.

### Experiment
Run with `2/4/8/16`, `k=8`, `B=1GB/s` on NavierStokes and Euler project:

TODO

### Analysis
This paradigm is simple but provides real performance gains compared to single-node. The total running time depends on the work to compile each module, and transmitting all result bundles.

There's no extra compilation work wasted, so efficiency is good. The main disadvantage is communication cost: the total transmitted data is `N*s(v)` for each module.

## Paradigm 2: Centualized Weighted FCFS

