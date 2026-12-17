# The DistriLake P2P protocol

DistriLake compiles a Lean project across $N$ peers with no manager. Each peer has $k$ CPU cores and enough memory and disk to hold a full build; each core executes $i$ instructions per second, and peers communicate over a network with bandwidth $B$. The commands used to run the protocol are in [interface.md](interface.md).

## Model

A Lean project is modeled as a DAG $G = (V, E)$. Each node $v \in V$ is a Lean module, and an edge $(u, v) \in E$ means that $v$ imports $u$. Let $w(v)$ be the total instructions needed to compile module $v$ end to end (one Lean process, all threads). Compiling $v$ produces the .olean* files, the `.ilean`, the generated `.c`, the `.trace`, and the `.hash` sidecars Lake caches beside the artifacts, which together form bundle $b(v)$; let $s(v)$ be its size.

Lean compiles module $v$ from its import closure: a peer must hold $b(u)$ for every module $u$ that $v$ imports, directly or transitively. DistriLake therefore splits work among peers, collects the bundles, and syncs them. The DAG is parsed from each module's import header, and a full build or profile supplies $w(v)$ and $s(v)$.

## Distributed weighted scheduling

Every peer can communicate with every other peer. Each peer has $n$ slots for running jobs plus open requests, and keeps at most one open request ($q = 1$). It maintains its workload as the sum of $w(v)$ over its running modules, and includes that workload in every request. When it has no open request and wants to compile module $v$, it broadcasts a request for $v$ to all other peers; while that request is open, it starts no further request of its own. Module $v$ is ready on a peer when the peer holds $b(u)$ for every import $u$ of $v$, and ready modules wait in a local FIFO. Holding is transitive: a bundle that arrives before the bundles of its own imports is kept locally but not held until they arrive, because a compiler started on $v$ would otherwise find a missing transitive import and rebuild it, racing another peer's compile.

When a peer receives a request for module $v$, it either competes for the job or gives up. It competes only if it holds $b(u)$ for every import $u$ of $v$, has no open request, and the total number of running jobs and open requests is less than $n$. It then broadcasts a request for $v$ with its own workload. Otherwise it broadcasts a give-up. A peer that already has an open request therefore declines every other module. Each peer sends exactly one message per module: either a request or a give-up.

Limiting each peer to one open request keeps the reported workloads fresh: after a peer wins a module, its next vote includes that newly running job instead of reusing an outdated workload for several simultaneous requests.

Each peer waits until it has every other peer's message for $v$, then computes the winner the same way. The requester with the least reported workload wins; ties go to the lower peer index. Peers compare the workloads attached to requests, not current workloads, which can change before the round ends. A request stays open from when it is sent until the round is decided; a losing request is then closed. When the winner finishes, it broadcasts the bundle to all other peers. Because the peer that starts a round is itself a requester, with $q = 1$ a round can never consist only of give-ups. No peer is assumed to fail; a crashed peer would block every round it has not answered.

At startup every peer reports workload $\sum w(v) = 0$, so ties go by index and the lowest-index peer wins the first module. Once that round is decided, that peer's next vote includes the newly running job, so the next contested module goes to a lighter peer. An open request still counts against $n$, so running jobs and open requests never exceed $n$. While a peer waits on a request, at most $n-1$ jobs run on it, and the rest of the work goes to other peers. Workloads diverge after the first rounds and the load balances.

The build ends when every peer holds every bundle. Each peer announces completion to all others once it has all bundles, and stops after receiving the same announcement from every other peer.

## Compile errors

A module that Lean rejects is a build failure, not a peer failure. The peer that compiled it broadcasts the module name and the full compiler output to every other peer. Once a peer learns of a failure it starts no further work, announces that it has seen the failure to every peer, and waits until every peer has announced the same; only then does each peer exit with a non-zero status. The barrier keeps a peer from exiting (and closing its connections) while another peer still needs the feedback, so every peer prints the same module and compiler output instead of a disconnect.

## Measurements

In the Kubernetes run on NavierStokesAndEuler, $N = 16$ peers with $n = 4$ slots each completed the build in 565 s. Against an estimated serial build of 9,886 s, this is a 17.5× speedup. The [README](../README.md) reports the full results and timeline.

## Shared disk and supernodes

Sending every bundle over the network is costly: broadcasting one bundle to all peers sends at least $(N-1)$ copies across the network. In many cloud environments, several peers can mount the same high-bandwidth shared disk, so bundles can travel through that disk instead of the network.

A supernode is a group of peers that share one disk. With supernodes, bundles are distributed as follows:

- When a peer finishes module $v$, it sends $b(v)$ to the lowest-index peer in every other supernode and writes $b(v)$ to its own shared disk. It then notifies every other peer that did not receive $b(v)$ directly: the other members of its own supernode and the remaining members of every other supernode. A notification is a small message with no bundle bytes.
- When a peer receives $b(v)$, it writes the bundle to its build directory on the shared disk. A peer that receives only a notification treats $b(v)$ as arrived once it is visible on its own shared disk, and reads it from there. While it waits for the file, it keeps servicing votes, bundles and compile-failure notices, so a failed build is reported instead of a notification timeout.

Each peer compiles in its supernode's project directory and reads bundles from the shared disk, so a bundle is installed once per supernode and then serves every member. This reduces network traffic without changing the scheduling protocol: per module, the bundle crosses the network once per other supernode, while all other peers receive only a notification.

## Module cache

A `.dlake` file may carry a cached bundle for each module. Before opening any connections, each
peer recomputes the DAG and the input hashes from its copies of the sources, settings,
toolchain and packages, then validates the recorded bundles. A module is held from the start
only when its recorded hash matches the current hash, the record lists the bundle's required
files (the main `.olean`, `.ilean`, `.c` and `.trace`), every listed file is present, and all
of its project imports are held too. A changed source, compile setting, dependency or missing
file therefore makes that module and every module that depends on it a cache miss. `build`
deletes the stale bundle files of those misses before the protocol starts. Lake's cached
`.hash` files are replaced with the artifacts; a hash left beside a newer artifact would make
Lake disagree with DistriLake about which modules are current.

The protocol starts from the resulting set as already-held modules. Cached modules are never
requested, voted on, compiled or transferred; missing modules go through the scheduling
protocol exactly as in a cold build. Cache evaluation is local: the P2P handshake does not
compare bundle snapshots or fetch a cached bundle from another peer. Every peer must therefore
start from the same `.dlake` and `.lake/build` snapshot to derive the same held set and costs.
With no valid bundles the held set is empty and nothing changes.

At the end of a successful build each peer records the final bundle of every module in its
`.dlake`, together with the current DAG, costs and fingerprint. The next run starts from that
state. Cached modules do not appear as compile or transfer events in the merged trace; the
`run` record reports their count. The interface's [Module cache](interface.md#module-cache)
section describes the commands, validation rules and how to seed a cluster.
