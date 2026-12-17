//! The P2P protocol: Distributed Weighted Scheduling (doc/protocol.md). No manager; all of
//! this protocol is in this file.
//!
//! N workers, indices 1..N, fully connected (worker i dials every j < i). Each worker:
//! * tracks the bundles it holds; v is ready once it holds b(u) for every import u of v. A
//!   bundle can overtake the bundles of its own imports: it is then present but not held until
//!   they arrive, so a peer never starts a compile whose transitive imports are absent and
//!   makes Lake rebuild dependencies another peer is still building. Ready modules wait in a
//!   local FIFO;
//! * it has `n` slots for (running jobs + open requests), but at most `q = 1` active request:
//!   when it has no active request, it broadcasts request(v, sum(w)) for its next ready
//!   module while running jobs plus open requests number fewer than `n`;
//! * while it has an active request it answers every other module's round with give-up, even
//!   if it is ready and has a free place. Only when it has no active request does it answer
//!   the first message about v with a request (if v is ready here and running + open < n),
//!   or otherwise give-up;
//! * when it holds one message per worker for v (its own included), it decides: the request
//!   with the least attached sum(w) wins, ties to the smaller index. Every worker applies the
//!   same rule to the same messages, so all agree. The winner builds v at once; every other
//!   request for v is closed;
//! * after building v, it broadcasts b(v) to all other workers.
//!
//! Links are independent TCP connections, so b(v) from the winner can reach a worker before
//! the last vote of v's round does. The worker still completes the round when that vote
//! arrives, which closes its own open request for v; a bundle is only accepted from the winner
//! of v (checked when the round is decided, if it arrives first).
//! A supernode companion's Ready notice is polled without blocking the protocol loop until its
//! olean is visible on the shared disk, so votes and compile-failure notices are still handled
//! while it waits.
//!
//! Only peers 1..N presenting the same DAG, costs and token join the mesh (proto.rs hello).
//! The doc assumes no worker fails; a silent worker blocks every round it hasn't answered.
//! With q = 1 a round cannot be all give-ups: whoever starts it has requested v, so the
//! all-give-up branch in `try_decide` is only defensive. A worker exits once it holds every
//! module and has announced that to every peer, and every peer has announced the same.
//! A module Lean rejects makes its builder broadcast the module and compiler output; every peer
//! prints it and exchanges a "failure seen" notice with all peers, exiting with the same error
//! only after every peer has seen it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{LineWriter, Write};
use std::net::TcpListener;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::comm::{accept, broadcast, dial, Reader, Sender};
use crate::common::arrived;
use crate::config::Supernodes;
use crate::dag::Dag;
use crate::proto::{bundle, read_bundle, recv_msg, unbundle, Hello};
use crate::trace::Trace;
use crate::workspace::Workspace;

pub struct Config {
    /// this worker's index, 1..=N
    pub node: usize,
    /// address of every worker, index 1..=N (own entry is the listen address)
    pub peers: Vec<String>,
    pub n: usize,
    pub costs: BTreeMap<String, u64>,
    pub events: Option<String>,
    pub hello: Hello,
    pub trace: Option<String>,
    /// who shares a disk with whom: one transfer per other supernode
    pub supers: Supernodes,
    /// modules whose valid bundles are already installed from the build cache
    pub initial_have: BTreeSet<String>,
}

/// The messages peers exchange. `workload: None` is a give-up; it is
/// serialized as `null`, as the previous `json!` did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PeerMsg {
    Vote {
        m: String,
        #[serde(default)]
        round: u64,
        #[serde(default)]
        workload: Option<u64>,
    },
    Bundle {
        m: String,
    },
    Ready {
        m: String,
    },
    /// A module failed to compile: every peer stops, prints the compiler output and exits.
    Failed {
        m: String,
        rc: i32,
        log: String,
    },
    /// Sent to every peer once a peer knows the build failed, so that nobody exits before
    /// every other peer has the compiler feedback.
    FailureSeen,
    Complete,
}

/// Active (open) requests one worker may hold: `q = 1`, independent of its `n` compile slots.
const MAX_OPEN_REQUESTS: usize = 1;

/// How long a supernode companion waits for an announced bundle to become visible on its
/// shared disk. The wait does not block the protocol loop: votes, bundles and a compile
/// failure continue to be handled while the file is polled. A peer that is alive but never
/// installs the bundle is the only case this timeout bounds.
const READY_VISIBILITY_TIMEOUT: Duration = Duration::from_secs(300);
/// How often the event loop wakes to look for a notified bundle on the shared disk.
const READY_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// May this worker open another active request? It needs a free compile slot and no active
/// request of its own; its `n` slots still bound running jobs plus open requests.
fn may_open_request(open: usize, running: usize, n: usize) -> bool {
    open < MAX_OPEN_REQUESTS && open + running < n
}

/// Tell every connected peer about the stop; a peer that has already gone must not keep the
/// others from hearing it.
fn notify_every_peer<T: Serialize>(out: &mut BTreeMap<usize, Sender>, msg: &T) {
    for s in out.values_mut() {
        let _ = s.send(msg, None);
    }
}

/// Stop the whole cluster after a compile failure. The peer that ran the failing compile also
/// announces the module and its compiler output; every peer then announces that it has seen the
/// failure and waits until all peers have. No peer leaves before the others know, so no peer is
/// left with only a "peer disconnected" report instead of the compiler feedback. Returns the
/// error every peer exits with.
fn stop_on_failure(
    out: &mut BTreeMap<usize, Sender>,
    rx: &mpsc::Receiver<Msg>,
    me: usize,
    n_peers: usize,
    failure: (String, i32, String),
    mut seen: BTreeSet<usize>,
    announce: bool,
) -> anyhow::Error {
    let (m, rc, log) = failure;
    if announce {
        notify_every_peer(
            out,
            &PeerMsg::Failed {
                m: m.clone(),
                rc,
                log: log.clone(),
            },
        );
    }
    seen.insert(me);
    notify_every_peer(out, &PeerMsg::FailureSeen);
    while seen.len() < n_peers {
        match rx.recv() {
            Ok(Msg::FailureSeen { from }) => {
                seen.insert(from);
            }
            // A peer that is already gone cannot answer; everyone still running has the
            // feedback (or is about to enter this same loop), so stop waiting.
            Ok(Msg::Closed { .. }) | Err(_) => break,
            Ok(_) => {}
        }
    }
    anyhow!("{m} failed to compile (rc {rc}):\n{log}")
}

enum Msg {
    /// from peer: request(v, workload) or give-up (workload = None); round = attempt number
    Vote {
        from: usize,
        m: String,
        round: u64,
        workload: Option<u64>,
    },
    Bundle {
        from: usize,
        m: String,
        b: Vec<u8>,
    },
    /// b(v) is on the shared disk: install readiness, transfer nothing
    Ready {
        from: usize,
        m: String,
    },
    Failed {
        from: usize,
        m: String,
        rc: i32,
        log: String,
    },
    FailureSeen {
        from: usize,
    },
    Complete {
        from: usize,
    },
    Closed {
        from: usize,
        err: String,
    },
    Built(String, crate::workspace::Compiled),
    Lost(String),
}

/// One competition for module v (a module may need a second round if everyone gave up).
#[derive(Default)]
struct Round {
    votes: BTreeMap<usize, Option<u64>>, // worker -> Some(workload) = request, None = give-up
}

/// A supernode notification whose bundle has not become visible on the shared disk yet.
struct PendingReady {
    from: usize,
    deadline: Instant,
}

pub fn run(cfg: Config, dag: Dag, ws: Workspace) -> Result<()> {
    let n_peers = cfg.peers.len();
    let me = cfg.node;
    if me == 0 || me > n_peers {
        bail!("--node must be in 1..={n_peers}");
    }
    if cfg.n == 0 {
        bail!("n must be at least 1");
    }
    let (tx, rx) = mpsc::channel::<Msg>();
    let mut out: BTreeMap<usize, Sender> = BTreeMap::new();

    // full mesh: listen for higher indices, dial lower ones; both sides check the hello
    let listener = TcpListener::bind(&cfg.peers[me - 1])
        .with_context(|| format!("bind {}", cfg.peers[me - 1]))?;
    for j in 1..me {
        let peer = dial(&cfg.peers[j - 1], me, &cfg.hello)?;
        let got = peer.node();
        if got != j {
            bail!("{} answered as node {got}, expected {j}", cfg.peers[j - 1]);
        }
        let (r, sender) = peer.split();
        let tx = tx.clone();
        std::thread::spawn(move || reader(j, r, tx));
        out.insert(j, sender);
    }
    while out.len() < n_peers - 1 {
        let peer = accept(&listener, me, &cfg.hello, &mut |j| {
            if j <= me || j > n_peers {
                bail!("node {j} must dial lower indices only (this is {me} of {n_peers})");
            }
            if out.contains_key(&j) {
                bail!("node {j} is already connected");
            }
            Ok(())
        })?;
        let (j, r, sender) = {
            let j = peer.node();
            let (r, sender) = peer.split();
            (j, r, sender)
        };
        out.insert(j, sender);
        let tx = tx.clone();
        std::thread::spawn(move || reader(j, r, tx));
    }

    let ws = Arc::new(ws);
    let mut trace = Trace::open(cfg.trace.as_deref(), me)?;
    trace.write(
        json!({"ev": "run", "role": "peer", "protocol": "p2p", "n": cfg.n,
                       "workers": n_peers, "modules": dag.modules.len(),
                       "cached": cfg.initial_have.len()}),
    );
    let mut events = cfg
        .events
        .as_ref()
        .map(|p| File::create(p).map(LineWriter::new))
        .transpose()?;
    let t0 = Instant::now();
    let mut log = |v: Value| {
        if let Some(e) = events.as_mut() {
            let mut v = v;
            v["t"] = json!((t0.elapsed().as_secs_f64() * 1e6).round() / 1e6);
            let _ = writeln!(e, "{v}");
        }
    };
    log(
        json!({"ev": "start", "node": me, "workers": n_peers, "modules": dag.modules.len(),
               "cached": cfg.initial_have.len(), "n": cfg.n}),
    );
    let cost = |m: &str| {
        cfg.costs
            .get(m)
            .copied()
            .with_context(|| format!("no cost w({m})"))
    };

    // `present` is every module whose bundle is on disk; `have` only those whose whole
    // transitive import closure is here (what Lake and a direct `lean` need before compiling).
    let mut present: BTreeSet<String> = cfg.initial_have.clone();
    let mut have: BTreeSet<String> = cfg.initial_have.clone();
    let mut missing: BTreeMap<&str, usize> = dag
        .deps
        .iter()
        .map(|(m, d)| {
            (
                m.as_str(),
                d.iter().filter(|x| !have.contains(x.as_str())).count(),
            )
        })
        .collect();
    let mut queue: VecDeque<String> = VecDeque::new();
    for (m, k) in &missing {
        if *k == 0 && !present.contains(*m) {
            queue.push_back((*m).to_string());
        }
    }
    // my open requests (at most MAX_OPEN_REQUESTS)
    let mut open: BTreeSet<String> = BTreeSet::new();
    let mut running: BTreeMap<String, u64> = BTreeMap::new(); // my running jobs -> w(v)
                                                              // rounds per (module, attempt) -> votes; the current attempt per module
    let mut rounds: BTreeMap<(String, u64), Round> = BTreeMap::new();
    let mut attempt: BTreeMap<String, u64> = BTreeMap::new();
    let mut decided: BTreeMap<String, usize> = BTreeMap::new(); // module -> builder
                                                                // b(v) that arrived before this worker decided v's round: v -> sender, checked on decision
    let mut early: BTreeMap<String, usize> = BTreeMap::new();
    // Ready notices whose bundle is not visible on the shared disk yet: module -> sender/deadline
    let mut pending_ready: BTreeMap<String, PendingReady> = BTreeMap::new();
    let mut complete: BTreeSet<usize> = BTreeSet::new(); // peers that hold every module
    let mut failure_seen: BTreeSet<usize> = BTreeSet::new(); // peers that know the build failed
    let mut announced = false;
    let total = dag.modules.len();

    // shared helpers as closures over explicit state, so borrows stay simple
    macro_rules! workload {
        () => {
            running.values().sum::<u64>()
        };
    }
    macro_rules! send_all {
        ($h:expr, $b:expr) => {{
            let targets: Vec<usize> = out.keys().copied().collect();
            broadcast(&mut out, &targets, &$h, $b)?;
        }};
    }

    loop {
        // 0. finish every notified bundle that is visible on the shared disk now
        let visible: Vec<(String, usize)> = pending_ready
            .iter()
            .filter(|(m, _)| ws.has_module(m))
            .map(|(m, p)| (m.clone(), p.from))
            .collect();
        for (m, from) in visible {
            pending_ready.remove(&m);
            log(json!({"ev": "ready", "m": m, "from": from}));
            trace.write(json!({"ev": "recv", "m": m, "from": from, "bytes": 0,
                               "shared": true}));
            queue.extend(arrived(&m, &dag, &mut present, &mut have, &mut missing)?);
        }

        // 1. start a round for my next ready module if I have a free place and no active request
        let mut deferred = VecDeque::new();
        while may_open_request(open.len(), running.len(), cfg.n) {
            let Some(m) = queue.pop_front() else { break };
            if present.contains(&m) || decided.contains_key(&m) || open.contains(&m) {
                continue; // nothing to do for m here
            }
            let a = *attempt.get(&m).unwrap_or(&0);
            if rounds
                .get(&(m.clone(), a))
                .is_some_and(|r| r.votes.contains_key(&me))
            {
                // I already voted in m's current round (gave up); wait for it to end
                deferred.push_back(m);
                continue;
            }
            let wl = workload!();
            send_all!(
                PeerMsg::Vote {
                    m: m.clone(),
                    round: a,
                    workload: Some(wl)
                },
                None
            );
            log(json!({"ev": "request", "m": m, "round": a, "workload": wl}));
            open.insert(m.clone());
            rounds
                .entry((m.clone(), a))
                .or_default()
                .votes
                .insert(me, Some(wl));
            attempt.entry(m.clone()).or_insert(a);
            try_decide(
                &m,
                a,
                n_peers,
                me,
                &mut rounds,
                &mut attempt,
                &mut decided,
                &mut early,
                &present,
                &mut open,
                &mut running,
                &mut queue,
                &cost,
                &ws,
                &tx,
                &mut log,
                &mut trace,
            )?;
        }
        queue.extend(deferred);

        // 2. done?
        if have.len() == total && !announced {
            send_all!(PeerMsg::Complete, None);
            announced = true;
            log(json!({"ev": "complete", "have": have.len()}));
        }
        if announced && complete.len() == n_peers - 1 {
            log(json!({"ev": "finish", "ok": true}));
            trace.write(json!({"ev": "finish", "ok": true}));
            return Ok(());
        }

        // 3. next event
        let msg = if pending_ready.is_empty() {
            rx.recv().context("all peers disconnected")?
        } else {
            match rx.recv_timeout(READY_POLL_INTERVAL) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if let Some((m, p)) = pending_ready.iter().min_by_key(|(_, p)| p.deadline) {
                        if Instant::now() >= p.deadline {
                            bail!(
                                "peer {} announced {m} on the shared disk, but it is still not \
                                 visible after {} s",
                                p.from,
                                READY_VISIBILITY_TIMEOUT.as_secs()
                            );
                        }
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("all peers disconnected"),
            }
        };
        match msg {
            Msg::Vote {
                from,
                m,
                round,
                workload,
            } => {
                log(
                    json!({"ev": "vote_in", "m": m, "from": from, "round": round, "workload": workload}),
                );
                if !dag.deps.contains_key(&m) {
                    bail!("peer {from} voted on {m:?}, which is not in the DAG");
                }
                if decided.contains_key(&m) {
                    // a round is decided only once every worker's vote is in, and a decided
                    // module gets no new round
                    bail!("peer {from} voted on {m} after its round was decided");
                }
                // b(v) may already be here (it can overtake the last vote): the round is still
                // completed, so that my open request for v is closed
                let cur = *attempt.entry(m.clone()).or_insert(round);
                if round > cur {
                    // a new round for m began elsewhere (the previous one decided nothing)
                    attempt.insert(m.clone(), round);
                }
                let r = rounds.entry((m.clone(), round)).or_default();
                if r.votes.insert(from, workload).is_some() {
                    bail!("peer {from} voted twice in round {round} of {m}");
                }
                if !r.votes.contains_key(&me) {
                    // my one message for this round: compete if I have no active request, have
                    // a free place and hold m's imports; otherwise give up. While I wait on my
                    // own request, every other round gets a give-up.
                    let ready = missing.get(m.as_str()) == Some(&0) && !present.contains(&m);
                    let mine = if ready && may_open_request(open.len(), running.len(), cfg.n) {
                        Some(workload!())
                    } else {
                        None
                    };
                    send_all!(
                        PeerMsg::Vote {
                            m: m.clone(),
                            round,
                            workload: mine
                        },
                        None
                    );
                    log(
                        json!({"ev": if mine.is_some() { "request" } else { "giveup" }, "m": m, "round": round,
                               "workload": mine}),
                    );
                    if mine.is_some() {
                        open.insert(m.clone());
                    }
                    rounds
                        .get_mut(&(m.clone(), round))
                        .unwrap()
                        .votes
                        .insert(me, mine);
                }
                try_decide(
                    &m,
                    round,
                    n_peers,
                    me,
                    &mut rounds,
                    &mut attempt,
                    &mut decided,
                    &mut early,
                    &present,
                    &mut open,
                    &mut running,
                    &mut queue,
                    &cost,
                    &ws,
                    &tx,
                    &mut log,
                    &mut trace,
                )?;
            }
            Msg::Built(m, c) => {
                if c.rc != 0 {
                    running.remove(&m);
                    let log_text = String::from_utf8_lossy(&c.log).into_owned();
                    trace.write(
                        json!({"ev": "built", "m": m, "rc": c.rc, "seconds": c.seconds,
                               "bytes": 0}),
                    );
                    log(json!({"ev": "built", "m": m, "rc": c.rc, "bytes": 0,
                               "seconds": c.seconds}));
                    log(json!({"ev": "failed", "m": m, "rc": c.rc}));
                    return Err(stop_on_failure(
                        &mut out,
                        &rx,
                        me,
                        n_peers,
                        (m, c.rc, log_text),
                        std::mem::take(&mut failure_seen),
                        true,
                    ));
                }
                let b = bundle(&ws.build, &c.files)?;
                trace.write(
                    json!({"ev": "built", "m": m, "rc": c.rc, "seconds": c.seconds,
                           "bytes": b.len()}),
                );
                log(json!({"ev": "built", "m": m, "rc": c.rc, "bytes": b.len(),
                           "seconds": c.seconds}));
                running.remove(&m);
                // one bundle per other supernode, and a notice to every companion that shares
                // a disk with the builder or with that supernode's representative
                let all: Vec<usize> = (1..=n_peers).collect();
                let (reps, ready) = cfg.supers.targets(me, &all);
                for (to, t0, t1) in
                    broadcast(&mut out, &reps, &PeerMsg::Bundle { m: m.clone() }, Some(&b))?
                {
                    trace.write(json!({"ev": "send", "m": m, "to": to, "bytes": b.len(),
                                       "t0": t0, "t1": t1}));
                }
                for (to, t0, t1) in
                    broadcast(&mut out, &ready, &PeerMsg::Ready { m: m.clone() }, None)?
                {
                    trace.write(json!({"ev": "send", "m": m, "to": to, "bytes": 0,
                                       "t0": t0, "t1": t1}));
                }
                log(
                    json!({"ev": "broadcast", "m": m, "bytes": b.len(), "to": reps.len(),
                           "ready": ready.len()}),
                );
                queue.extend(arrived(&m, &dag, &mut present, &mut have, &mut missing)?);
            }
            Msg::Bundle { from, m, b } => {
                if !dag.deps.contains_key(&m) || present.contains(&m) || running.contains_key(&m) {
                    bail!(
                        "peer {from} sent b({m:?}), which is unknown, already here, or built here"
                    );
                }
                match decided.get(&m) {
                    Some(&wn) if wn != from => {
                        bail!("peer {from} sent b({m}), but {wn} won its round")
                    }
                    Some(_) => {}
                    None => {
                        early.insert(m.clone(), from); // checked when the round is decided
                    }
                }
                // Remove every old artifact and cached hash of this module before installing the
                // new bundle: a stale `.hash` beside a replaced `.olean` makes Lake believe the
                // input changes and rebuild dependencies that are already current.
                ws.remove_module_bundle(&m)
                    .with_context(|| format!("removing the old bundle of {m} before installing"))?;
                unbundle(&ws.build, &b)?;
                log(json!({"ev": "bundle", "m": m, "from": from, "bytes": b.len()}));
                trace.write(json!({"ev": "recv", "m": m, "from": from, "bytes": b.len()}));
                queue.extend(arrived(&m, &dag, &mut present, &mut have, &mut missing)?);
            }
            Msg::Ready { from, m } => {
                if !dag.deps.contains_key(&m) || present.contains(&m) || running.contains_key(&m) {
                    bail!(
                        "peer {from} announced {m:?}, which is unknown, already here, or built here"
                    );
                }
                match decided.get(&m) {
                    Some(&wn) if wn != from => {
                        bail!("peer {from} announced {m}, but {wn} won its round")
                    }
                    Some(_) => {}
                    None => {
                        early.insert(m.clone(), from);
                    }
                }
                if pending_ready
                    .insert(
                        m.clone(),
                        PendingReady {
                            from,
                            deadline: Instant::now() + READY_VISIBILITY_TIMEOUT,
                        },
                    )
                    .is_some()
                {
                    bail!("peer {from} announced {m} while an earlier notice was still pending");
                }
            }
            Msg::Complete { from } => {
                complete.insert(from);
            }
            Msg::Failed {
                from,
                m,
                rc,
                log: log_text,
            } => {
                if !dag.deps.contains_key(&m) {
                    bail!("peer {from} reported {m:?} failed to compile, but it is not in the DAG");
                }
                log(json!({"ev": "failed", "m": m, "from": from, "rc": rc}));
                trace.write(json!({"ev": "failed", "m": m, "from": from, "rc": rc}));
                return Err(stop_on_failure(
                    &mut out,
                    &rx,
                    me,
                    n_peers,
                    (m, rc, log_text),
                    std::mem::take(&mut failure_seen),
                    false,
                ));
            }
            Msg::FailureSeen { from } => {
                failure_seen.insert(from);
            }
            Msg::Closed { from, err } => {
                if !complete.contains(&from) {
                    bail!("peer {from} disconnected before finishing: {err}");
                }
            }
            Msg::Lost(e) => bail!("{e}"),
        }
    }
}

/// Decide round (m, a) once every worker has voted. The least attached workload wins, ties
/// to the smaller index. If everyone gave up, the next attempt for m may start.
#[allow(clippy::too_many_arguments)]
fn try_decide(
    m: &str,
    a: u64,
    n_peers: usize,
    me: usize,
    rounds: &mut BTreeMap<(String, u64), Round>,
    attempt: &mut BTreeMap<String, u64>,
    decided: &mut BTreeMap<String, usize>,
    early: &mut BTreeMap<String, usize>,
    present: &BTreeSet<String>,
    open: &mut BTreeSet<String>,
    running: &mut BTreeMap<String, u64>,
    queue: &mut VecDeque<String>,
    cost: &dyn Fn(&str) -> Result<u64>,
    ws: &Arc<Workspace>,
    tx: &mpsc::Sender<Msg>,
    log: &mut dyn FnMut(Value),
    trace: &mut Trace,
) -> Result<()> {
    let key = (m.to_string(), a);
    let Some(r) = rounds.get(&key) else {
        return Ok(());
    };
    if r.votes.len() < n_peers {
        return Ok(());
    }
    let r = rounds.remove(&key).unwrap();
    let winner = r
        .votes
        .iter()
        .filter_map(|(&n, wl)| wl.map(|w| (w, n)))
        .min()
        .map(|(_, n)| n);
    open.remove(m); // my request (if any) is closed by the decision
    match winner {
        Some(wn) => {
            decided.insert(m.to_string(), wn);
            if let Some(from) = early.remove(m) {
                if from != wn {
                    bail!("peer {from} sent b({m}) before its round was decided, but {wn} won it");
                }
            }
            if wn == me && present.contains(m) {
                bail!("won {m}, but its bundle is already here");
            }
            log(json!({"ev": "decide", "m": m, "round": a, "winner": wn,
                       "requests": r.votes.values().filter(|w| w.is_some()).count()}));
            if wn == me {
                running.insert(m.to_string(), cost(m)?);
                log(json!({"ev": "build", "m": m}));
                trace.write(json!({"ev": "compile", "m": m}));
                let ws = ws.clone();
                let tx = tx.clone();
                let m = m.to_string();
                std::thread::spawn(move || {
                    let msg = match ws.compile(&m) {
                        Ok(c) => Msg::Built(m, c),
                        Err(e) => Msg::Lost(format!("compiling {m}: {e:#}")),
                    };
                    let _ = tx.send(msg);
                });
            }
        }
        None => {
            // everyone gave up: nothing decided. Every worker sees the same votes, so all move
            // to attempt a + 1; any worker with m ready re-queues it and may start that round.
            log(json!({"ev": "nobody", "m": m, "round": a}));
            attempt.insert(m.to_string(), a + 1);
            queue.push_back(m.to_string());
        }
    }
    Ok(())
}

fn reader(from: usize, mut r: Reader, tx: mpsc::Sender<Msg>) {
    let res = (|| -> Result<()> {
        loop {
            match recv_msg::<PeerMsg>(&mut r)? {
                PeerMsg::Vote { m, round, workload } => tx.send(Msg::Vote {
                    from,
                    m,
                    round,
                    workload,
                })?,
                PeerMsg::Bundle { m } => tx.send(Msg::Bundle {
                    from,
                    m,
                    b: read_bundle(&mut r)?,
                })?,
                PeerMsg::Ready { m } => tx.send(Msg::Ready { from, m })?,
                PeerMsg::Failed { m, rc, log } => tx.send(Msg::Failed { from, m, rc, log })?,
                PeerMsg::FailureSeen => tx.send(Msg::FailureSeen { from })?,
                PeerMsg::Complete => {
                    tx.send(Msg::Complete { from })?;
                }
            }
        }
    })();
    if let Err(e) = res {
        // a clean close after the peer announced `complete` is normal (it has nothing left to
        // send); any other close is an error
        let _ = tx.send(Msg::Closed {
            from,
            err: format!("{}", anyhow!(e)),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wire_shape_is_unchanged() {
        assert_eq!(
            serde_json::to_value(PeerMsg::Vote {
                m: "A".into(),
                round: 2,
                workload: Some(9)
            })
            .unwrap(),
            json!({"op": "vote", "m": "A", "round": 2, "workload": 9})
        );
        // a give-up keeps the explicit null the old json! produced
        assert_eq!(
            serde_json::to_value(PeerMsg::Vote {
                m: "A".into(),
                round: 2,
                workload: None
            })
            .unwrap(),
            json!({"op": "vote", "m": "A", "round": 2, "workload": null})
        );
        assert_eq!(
            serde_json::to_value(PeerMsg::Ready { m: "A".into() }).unwrap(),
            json!({"op": "ready", "m": "A"})
        );
        assert_eq!(
            serde_json::to_value(PeerMsg::Failed {
                m: "A".into(),
                rc: 1,
                log: "boom".into()
            })
            .unwrap(),
            json!({"op": "failed", "m": "A", "rc": 1, "log": "boom"})
        );
        assert_eq!(
            serde_json::to_value(PeerMsg::FailureSeen).unwrap(),
            json!({"op": "failure_seen"})
        );
        assert_eq!(
            serde_json::to_value(PeerMsg::Complete).unwrap(),
            json!({"op": "complete"})
        );
    }

    #[test]
    fn foreign_messages_are_refused() {
        for op in ["build", "refuse", "request", "done", "finish"] {
            assert!(
                serde_json::from_value::<PeerMsg>(json!({"op": op, "m": "A"})).is_err(),
                "{op}"
            );
        }
    }

    #[test]
    fn n_slots_but_one_active_request() {
        // A free slot is not enough while one request is already unresolved.
        assert!(may_open_request(0, 0, 4));
        assert!(!may_open_request(1, 0, 4));
        // The n slots still bound running jobs plus the active request.
        assert!(may_open_request(0, 3, 4));
        assert!(!may_open_request(0, 4, 4));
        assert!(!may_open_request(1, 3, 4));
    }
}
