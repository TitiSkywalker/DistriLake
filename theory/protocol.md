# The DistriLake protocol

## Setup and Notations
The goal is to make Lean compilation distributed among the nodes. Suppose we have `N` worker nodes in a cluster (protocols 1–3 add one manager node, written `N=8(+1)`). Each node has `k` CPU cores and enough memory/disk size for a full compilation. Each core executes `i` instructions per second. Nodes are connected via network with bandwidth `B`.

Lean project is modeled as a DAG `G = (V, E)`, where each graph node `v` is a Lean module. Edge `(u, v) ∈ E` means `v` imports `u`. Let `w(v)` denote the total instructions used to compile module `v`, end to end (one `lean` process, all threads). Compilation process generates `.olean*`, `.ilean`, `.c` files that are crucial to our design, which we define as bundle `b(v)`. Let `s(v)` denote the size of `b(v)`.

**How it works**

Lean's compiler `lean` can compile module `v` given `b(u)` for every module `u` that `v` imports, directly or transitively. Lean loads the whole import closure. We therefore split work among nodes, collect the bundles, and sync bundles among all nodes.

The DAG itself can be parsed from the `import` header of each module. 
If we have a full build or profile beforehand, then the costs `w(v)` and `s(v)` are known.

## Protocol v1: Centralized Single FCFS
This protocol is centralized: node 1 (the manager node) keeps the global build state, and nodes 2 to N+1 (the worker nodes) compile the modules. Initially, each worker is given the DAG. Workers constantly monitor which bundles they have locally, and compare them with each module's dependencies. Whenever a worker discovers that it has all module `v`'s dependency bundles, `v` becomes ready on that worker. Each worker sends at most one request to the manager at a time: it requests its oldest ready module, and only sends the next request once the previous one is resolved.

The manager node has a coordinator with all global information. When multiple requests arrive from different worker nodes for module `v`, it assigns the job to the first node with the request. This is the first-come-first-serve (FCFS) policy. Every later request for `v` is explicitly refused, so the refused worker can request its next ready module.

After a worker gains permission from the manager node, it starts building module `v` immediately; its request is resolved when the build finishes. When it finishes, it sends `b(v)` to the manager node over the network. The manager then sends `b(v)` to all other workers, so that every worker has a full copy of the built project.

### Experiment
Run with `N=8(+1)`, `k=8`, `B=1GB/s` on NavierStokes and Euler:

TODO

## Protocol v2: Centralized Multiple FCFS
In the previous protocol, each worker only compiles 1 module at a time. As a result, a fraction of `k` cores might be idle all the time. One simple fix is to allow each worker to compile `n` modules at one time. Each worker keeps itself occupied: it sends a request only while its running jobs plus its open (unresolved) requests number fewer than `n`. The manager still responds to each request in a FCFS fashion, and explicitly refuses the later requests for the same module.

### Experiment
Run with `N=8(+1)`, `k=8`, `n=8`, `B=1GB/s` on NavierStokes and Euler:

TODO

## Protocol v3: Centralized Weighted Scheduling
In the previous protocol, each worker has no idea about the compilation cost for each module. In this case, some workers might hold `n` light modules, while other workers hold `n` heavy modules. To balance the load across workers, we use `w(v)` as a proxy for compilation workload. The worker has at most `n` jobs locally, and it maintains the total cost `sum(w(v))` of all its running jobs `v`. This number is attached to each request. As in protocol 2, the worker sends a request only while its running jobs plus its open requests number fewer than `n`; a refused request is closed and frees its place.

The scheduling policy is therefore no longer FCFS. The manager has to wait for multiple candidates before deciding which one is the most suitable. A naive implementation would be waiting for all requests for module `v`, but this will get stuck if one worker runs large jobs and never sends a request for a long time.

To avoid getting stuck, we use a timeout threshold `t`: after the first request for `v` arrives, the manager waits at most `t` for other requests, and decides earlier if every worker has already requested `v`. Then it assigns the job to the requesting worker with the least workload `sum(w(v))` (if two workers have the same workload, the one with the smaller index wins), and explicitly refuses the others. Any later request for `v` is refused too.

### Experiment
Run with `N=8(+1)`, `k=8`, `n=8`, `t=0.1s`, `B=1GB/s` on NavierStokes and Euler:

TODO

## Protocol v4: Distributed Weighted Scheduling
All previous protocols depend on a manager server to coordinate, collect and distribute bundles. As the number of workers increases, this node might become the communication bottleneck. Moreover, this node does not contribute to compilation progress. In this protocol, we remove the manager node to make the system fully distributed.

The protocol works in a competing fashion. Every worker can communicate with every other worker over the network. Each worker still runs at most `n` jobs locally and maintains its own workload `sum(w(v))`. Whenever it wants to compile module `v`, instead of sending the request to a manager, it broadcasts the request to all other workers, with `sum(w(v))` attached.

When a worker receives a request from another worker, it must decide whether to compete for the job or give it up. It competes only if it holds the bundles of all of `v`'s imports and its running jobs plus its open requests number fewer than `n`; it then broadcasts its own request with its `sum(w(v))`. Otherwise it broadcasts "give up". All workers do this at the same time. Each worker sends exactly one message per module: either a request or a give-up.

Each worker waits until it has received every other worker's message for `v`. Then the winner is determined the same way on every worker: the worker with the least `sum(w(v))` gets the job, and if workers `i` and `j` have the same workload, the one with the smaller index wins. All workers compare the `sum(w(v))` attached to the requests, not the current workload, which may change at any time. A worker's request is open from when it is sent until the round is decided; a losing request is then closed. When the winner finishes the job, it broadcasts the bundle to all other workers. If every worker gives up (for example, nobody has a free place at that moment), the round decides nothing, and `v` is requested again in a new round by the first worker that has `v` ready and a free place. We assume no worker fails; a crashed worker would block every round it has not answered.

At the start every worker reports `sum(w(v))=0`, so ties are broken by index and the lowest-index workers win the first modules. This is bounded: a worker counts its open requests against `n`, so it can win at most `n` modules at once, and the rest go to other workers. After the first rounds the workloads differ and the load balances.

The build ends when every worker holds every bundle: each worker announces this to all others once it does, and stops when it has received the same announcement from every other worker.

### Experiment
Run with `N=8`, `k=8`, `n=8`, `B=1GB/s` on NavierStokes and Euler:

TODO
