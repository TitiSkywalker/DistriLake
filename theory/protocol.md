# The DistriLake P2P protocol

## Setup and Notations
The goal is to make Lean compilation distributed among the nodes. There are `N` peer nodes with no manager. Each node has `k` CPU cores and enough memory/disk size for a full compilation. Each core executes `i` instructions per second. Nodes are connected via network with bandwidth `B`.

Lean project is modeled as a DAG `G = (V, E)`, where each graph node `v` is a Lean module. Edge `(u, v) ∈ E` means `v` imports `u`. Let `w(v)` denote the total instructions used to compile module `v`, end to end (one `lean` process, all threads). Compilation process generates `.olean*` files that are crucial to our design, which we define as bundle `b(v)`. Let `s(v)` denote the size of `b(v)`.

**How it works**

Lean's compiler `lean` can compile module `v` given `b(u)` for every module `u` that `v` imports, directly or transitively. Lean loads the whole import closure. We therefore split work among nodes, collect the bundles, and sync bundles among all nodes.

The DAG itself can be parsed from the `import` header of each module.
If we have a full build or profile beforehand, then the costs `w(v)` and `s(v)` are known.

Earlier centralized protocols (the manager-and-worker designs called v1, v2 and v3) are no longer part of the system. Their implementation and a description of their rules are kept in [`../archive/centralized-v1-v3/ARCHIVE.md`](../archive/centralized-v1-v3/ARCHIVE.md).

## The P2P protocol: Distributed Weighted Scheduling
Every peer can communicate with every other peer over the network. Each peer has `n` slots for running jobs plus open requests and maintains its own workload `sum(w(v))`. At most one of those slots may be an open request (`q = 1`). Whenever it has no open request and wants to compile module `v`, it broadcasts a request to all other peers with its `sum(w(v))` attached. While that request is open, it starts no further request of its own. A module `v` is ready on a peer once it holds `b(u)` for every import `u` of `v`; ready modules wait in a local FIFO.

When a peer receives a request from another peer, it must decide whether to compete for the job or give it up. It competes only if it holds the bundles of all of `v`'s imports, it has no open request, and its running jobs plus its open requests number fewer than `n`; it then broadcasts its own request with its `sum(w(v))`. Otherwise it broadcasts "give up". In particular, a peer waiting on its own request gives up on every other module. Each peer sends exactly one message per module: either a request or a give-up. Limiting each peer to one open request keeps the attached workload fresh: after it wins a module, its next vote includes that newly running job instead of reusing the old workload for several simultaneous requests.

Each peer waits until it has received every other peer's message for `v`. Then the winner is determined the same way on every peer: the peer with the least `sum(w(v))` gets the job, and if peers `i` and `j` have the same workload, the one with the smaller index wins. All peers compare the `sum(w(v))` attached to the requests, not the current workload, which may change at any time. A peer's request is open from when it is sent until the round is decided; a losing request is then closed. When the winner finishes the job, it broadcasts the bundle to all other peers. Since the peer that starts a round is itself a requester, with `q = 1` no round can be all give-ups. We assume no peer fails; a crashed peer would block every round it has not answered.

At the start every peer reports `sum(w(v))=0`, so ties are broken by index and the lowest-index peer wins the first module. Because it cannot open another request before that round is decided, its next vote carries the newly running job, so the next contested module goes to a lighter peer. A peer still counts its open request against `n`, so running jobs plus open requests never exceed `n` (at most `n - 1` jobs run while it waits on a request), and the rest of the work goes to other peers. After the first rounds the workloads differ and the load balances.

The build ends when every peer holds every bundle: each peer announces this to all others once it does, and stops when it has received the same announcement from every other peer.

### Experiment
Run with `N=8`, `k=8`, `n=8`, `B=1GB/s` on NavierStokes and Euler:

TODO

## One Shortcut: Shared Disk
Data transmission cost is not negligible: at least `(N-1)*b(w)` data is transmitted across the network. Usually in cloud service platforms, multiple nodes can share one high-bandwidth disk. In this case, we can use the disk to transmit data instead of network.

This introduces the notion of supernode: a supernode is a group of nodes that share one disk. In this case, the data transmission protocol becomes:
- when a node finishes its job, broadcast `b(v)` to all other supernodes. To make this deterministic, it chooses the node with the smallest index as transmission target. Also, it updates the shared disk and notices all its companions inside the same supernode.
- when a node in another supernode receives `b(v)`, it writes it into the shared disk and notices all its companions within the same supernode.

Each node still has a local disk for compilation, and copies bundles from the shared disk. This saves communication cost without changing the protocol.
