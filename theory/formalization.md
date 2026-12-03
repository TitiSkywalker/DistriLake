# The Math Behind DistriLake

## Setup and Notations
The goal is to make Lean compilation distributed among the nodes. Suppose we have `N` nodes in a cluster. Each node has `k` CPU cores and enough memory/disk size for a full compilation. Each core executes `i` instructions per second. Nodes are connected via network with bandwidth `B`.

Lean project is modeled as a DAG `G = (V, E)`, where each graph node `v` is a Lean module. Edge `(u, v) ∈ E` means `v` imports `u`. Let `w(v)` denote the total instructions used to compile module `v`, end to end (one `lean` process, all threads). Compilation process generates `.olean*`, `.ilean`, `.c` files that are crucial to our design, which we define as bundle `b(v)`. Let `s(v)` denote the size of `b(v)`.

**How it works**

Lean's compiler `lean` can compile module `v` given `b(u)` for every module `u` that `v` imports, directly or transitively. Lean loads the whole import closure. We therefore split work among nodes, collect the bundles, and sync bundles among all nodes.

> Note: the DAG itself needs no build: the import graph is read from each file's `import` header. The costs `w(v)` and `s(v)` are only known from an earlier build (or profile); they are what the paradigms with more information use.

## Paradigm 1: Centralized FCFS
This paradigm is centralized: node 1 (manager node) keeps global build results, and node 2-N (worker nodes) compile the modules. Initially, each worker is assigned with the DAG. Workers constantly monitor which bundles they have locally, and compare it with each module's dependencies. Whenever a worker discovers that it has all module `v`'s dependency bundles, `v` becomes ready on that worker. Each worker sends at most one request to the manager at a time: it requests its oldest ready module, and only sends the next request once the previous one is resolved.

The manager node has a coordinator with all global information. When multiple requests arrive from different worker nodes for module `v`, it assigns the job to the first node with the request. This is the first-come-first-serve (FCFS) policy. Every later request for `v` is explicitly refused, so the refused worker can request its next ready module.

After a node gains permission from manager node, it starts building module `v` immediately; its request is resolved when the build finishes. When it finishes, it sends `b(v)` to the manager node over the network. The manager then sends `b(v)` to all other nodes, so that each node has a full copy of the built project.

### Experiment
Run with `2/4/8/16`, `k=8`, `B=1GB/s` on NavierStokes and Euler project:

TODO

### Analysis
This paradigm is simple but provides real performance gains compared to single-node. The total running time depends on the work to compile each module, and transmitting all result bundles.

There's no extra compilation work wasted, so efficiency is good. The main disadvantage is communication cost: the total transmitted data is `N*s(v)` for each module.

## Paradigm 2: Centralized Weighted FCFS

