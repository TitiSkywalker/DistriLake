//! Paradigm 4: Distributed Weighted Scheduling (theory/formalization.md). No manager; all of
//! this paradigm is in this file.
//!
//! N workers, indices 1..N, fully connected (worker i dials every j < i). Each worker:
//! * tracks the bundles it holds; v is ready once it holds b(u) for every import u of v;
//!   ready modules wait in a local FIFO;
//! * when it has a ready module v and its running jobs plus open requests number fewer than
//!   `n`, and v's round hasn't started, it broadcasts request(v, sum(w)) and opens a request;
//! * when it receives the first message about v from another worker and hasn't sent its own,
//!   it answers once: request(v, sum(w)) if v is ready here and it has a free place
//!   (running + open < n), otherwise give-up;
//! * when it holds one message per worker for v (its own included), it decides: the request
//!   with the least attached sum(w) wins, ties to the smaller index. Every worker applies the
//!   same rule to the same messages, so all agree. The winner builds v at once; every other
//!   request for v is closed;
//! * after building v, it broadcasts b(v) to all other workers.
//!
//! The doc assumes no worker fails; a silent worker blocks every round it hasn't answered.
//! Not fixed by the doc: if every worker gives up on v (possible when no one has a free place
//! at that moment), the round decides nothing; v is then requested again by the first worker
//! that has it ready and a free place (a new round for v). A worker exits once it holds every
//! module and has announced that to every peer, and every peer has announced the same.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{BufReader, BufWriter, LineWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::common::{arrived, connect};
use crate::dag::Dag;
use crate::proto::{bundle, read_frame, recv_header, send, unbundle};
use crate::workspace::Workspace;

pub struct Config {
    /// this worker's index, 1..=N
    pub node: usize,
    /// address of every worker, index 1..=N (own entry is the listen address)
    pub peers: Vec<String>,
    pub n: usize,
    pub costs: BTreeMap<String, u64>,
    pub events: Option<String>,
}

enum Msg {
    /// from peer: request(v, workload) or give-up (workload = None); round = attempt number
    Vote { from: usize, m: String, round: u64, workload: Option<u64> },
    Bundle { from: usize, m: String, b: Vec<u8> },
    Complete { from: usize },
    Closed { from: usize, err: String },
    Built(String, crate::workspace::Compiled),
    Lost(String),
}

/// One competition for module v (a module may need a second round if everyone gave up).
#[derive(Default)]
struct Round {
    votes: BTreeMap<usize, Option<u64>>, // worker -> Some(workload) = request, None = give-up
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
    let mut out: BTreeMap<usize, BufWriter<TcpStream>> = BTreeMap::new();

    // full mesh: listen for higher indices, dial lower ones
    let listener = TcpListener::bind(&cfg.peers[me - 1]).with_context(|| format!("bind {}", cfg.peers[me - 1]))?;
    for j in 1..me {
        let s = connect(&cfg.peers[j - 1])?;
        let mut w = BufWriter::with_capacity(1 << 20, s.try_clone()?);
        send(&mut w, &json!({"op": "hello", "node": me}), None)?;
        let r = BufReader::with_capacity(1 << 20, s);
        let tx = tx.clone();
        std::thread::spawn(move || reader(j, r, tx));
        out.insert(j, w);
    }
    while out.len() < n_peers - 1 {
        let (s, _) = listener.accept()?;
        s.set_nodelay(true)?;
        let mut r = BufReader::with_capacity(1 << 20, s.try_clone()?);
        let hello = recv_header(&mut r)?;
        let j = hello["node"].as_u64().context("hello without node")? as usize;
        if hello["op"] != "hello" || j <= me || j > n_peers || out.contains_key(&j) {
            bail!("bad hello {hello}");
        }
        out.insert(j, BufWriter::with_capacity(1 << 20, s));
        let tx = tx.clone();
        std::thread::spawn(move || reader(j, r, tx));
    }

    let ws = Arc::new(ws);
    let mut events = cfg.events.as_ref().map(|p| File::create(p).map(LineWriter::new)).transpose()?;
    let t0 = Instant::now();
    let mut log = |v: Value| {
        if let Some(e) = events.as_mut() {
            let mut v = v;
            v["t"] = json!((t0.elapsed().as_secs_f64() * 1e6).round() / 1e6);
            let _ = writeln!(e, "{v}");
        }
    };
    log(json!({"ev": "start", "node": me, "workers": n_peers, "modules": dag.modules.len(), "n": cfg.n}));
    let cost = |m: &str| cfg.costs.get(m).copied().with_context(|| format!("no cost w({m})"));

    let mut have: BTreeSet<String> = BTreeSet::new();
    let mut missing: BTreeMap<&str, usize> = dag.deps.iter().map(|(m, d)| (m.as_str(), d.len())).collect();
    let mut queue: VecDeque<String> = missing.iter().filter(|(_, k)| **k == 0).map(|(m, _)| m.to_string()).collect();
    let mut open: BTreeSet<String> = BTreeSet::new(); // my open requests
    let mut running: BTreeMap<String, u64> = BTreeMap::new(); // my running jobs -> w(v)
    // rounds per module: attempt number -> votes; the current attempt per module
    let mut rounds: BTreeMap<(String, u64), Round> = BTreeMap::new();
    let mut attempt: BTreeMap<String, u64> = BTreeMap::new();
    let mut decided: BTreeMap<String, usize> = BTreeMap::new(); // module -> builder
    let mut complete: BTreeSet<usize> = BTreeSet::new(); // peers that hold every module
    let mut announced = false;
    let total = dag.modules.len();

    // shared helpers as closures over explicit state, so borrows stay simple
    macro_rules! free {
        () => {
            open.len() + running.len() < cfg.n
        };
    }
    macro_rules! workload {
        () => {
            running.values().sum::<u64>()
        };
    }
    macro_rules! broadcast {
        ($h:expr, $b:expr) => {
            for w in out.values_mut() {
                send(w, &$h, $b)?;
            }
        };
    }

    loop {
        // 1. start rounds for my ready modules while I have a free place
        let mut deferred = VecDeque::new();
        while free!() {
            let Some(m) = queue.pop_front() else { break };
            if have.contains(&m) || decided.contains_key(&m) || open.contains(&m) {
                continue; // nothing to do for m here
            }
            let a = *attempt.get(&m).unwrap_or(&0);
            if rounds.get(&(m.clone(), a)).is_some_and(|r| r.votes.contains_key(&me)) {
                // I already voted in m's current round (gave up); wait for it to end
                deferred.push_back(m);
                continue;
            }
            let wl = workload!();
            broadcast!(json!({"op": "vote", "m": m, "round": a, "workload": wl}), None);
            log(json!({"ev": "request", "m": m, "round": a, "workload": wl}));
            open.insert(m.clone());
            rounds.entry((m.clone(), a)).or_default().votes.insert(me, Some(wl));
            attempt.entry(m.clone()).or_insert(a);
            try_decide(&m, a, n_peers, me, &mut rounds, &mut attempt, &mut decided, &mut open, &mut running,
                       &mut queue, &cost, &ws, &tx, &mut log)?;
        }
        queue.extend(deferred);

        // 2. done?
        if have.len() == total && !announced {
            broadcast!(json!({"op": "complete"}), None);
            announced = true;
            log(json!({"ev": "complete", "have": have.len()}));
        }
        if announced && complete.len() == n_peers - 1 {
            log(json!({"ev": "finish", "ok": true}));
            return Ok(());
        }

        // 3. next event
        match rx.recv().context("all peers disconnected")? {
            Msg::Vote { from, m, round, workload } => {
                log(json!({"ev": "vote_in", "m": m, "from": from, "round": round, "workload": workload}));
                if decided.contains_key(&m) || have.contains(&m) {
                    continue; // late vote for a decided module
                }
                let cur = *attempt.entry(m.clone()).or_insert(round);
                if round > cur {
                    // a new round for m began elsewhere (the previous one decided nothing)
                    attempt.insert(m.clone(), round);
                }
                let r = rounds.entry((m.clone(), round)).or_default();
                r.votes.insert(from, workload);
                if !r.votes.contains_key(&me) {
                    // my one message for this round: compete or give up
                    let ready = missing.get(m.as_str()) == Some(&0) && !have.contains(&m);
                    let mine = if ready && free!() { Some(workload!()) } else { None };
                    broadcast!(json!({"op": "vote", "m": m, "round": round, "workload": mine}), None);
                    log(json!({"ev": if mine.is_some() { "request" } else { "giveup" }, "m": m, "round": round,
                               "workload": mine}));
                    if mine.is_some() {
                        open.insert(m.clone());
                    }
                    rounds.get_mut(&(m.clone(), round)).unwrap().votes.insert(me, mine);
                }
                try_decide(&m, round, n_peers, me, &mut rounds, &mut attempt, &mut decided, &mut open, &mut running,
                           &mut queue, &cost, &ws, &tx, &mut log)?;
            }
            Msg::Built(m, c) => {
                let b = bundle(&ws.build, &c.files)?;
                log(json!({"ev": "built", "m": m, "rc": c.rc, "bytes": b.len(), "instr_u": c.instr_u,
                           "instr_k": c.instr_k, "seconds": c.seconds}));
                if c.rc != 0 {
                    bail!("{m} failed to compile (rc {}):\n{}", c.rc, String::from_utf8_lossy(&c.log));
                }
                running.remove(&m);
                broadcast!(json!({"op": "bundle", "m": m}), Some(&b));
                log(json!({"ev": "broadcast", "m": m, "bytes": b.len(), "to": n_peers - 1}));
                queue.extend(arrived(&m, &dag, &mut have, &mut missing));
            }
            Msg::Bundle { from, m, b } => {
                unbundle(&ws.build, &b)?;
                log(json!({"ev": "bundle", "m": m, "from": from, "bytes": b.len()}));
                queue.extend(arrived(&m, &dag, &mut have, &mut missing));
            }
            Msg::Complete { from } => {
                complete.insert(from);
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
    open: &mut BTreeSet<String>,
    running: &mut BTreeMap<String, u64>,
    queue: &mut VecDeque<String>,
    cost: &dyn Fn(&str) -> Result<u64>,
    ws: &Arc<Workspace>,
    tx: &mpsc::Sender<Msg>,
    log: &mut dyn FnMut(Value),
) -> Result<()> {
    let key = (m.to_string(), a);
    let Some(r) = rounds.get(&key) else { return Ok(()) };
    if r.votes.len() < n_peers {
        return Ok(());
    }
    let r = rounds.remove(&key).unwrap();
    let winner = r.votes.iter().filter_map(|(&n, wl)| wl.map(|w| (w, n))).min().map(|(_, n)| n);
    open.remove(m); // my request (if any) is closed by the decision
    match winner {
        Some(wn) => {
            decided.insert(m.to_string(), wn);
            log(json!({"ev": "decide", "m": m, "round": a, "winner": wn,
                       "requests": r.votes.values().filter(|w| w.is_some()).count()}));
            if wn == me {
                running.insert(m.to_string(), cost(m)?);
                log(json!({"ev": "build", "m": m}));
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

fn reader(from: usize, mut r: BufReader<TcpStream>, tx: mpsc::Sender<Msg>) {
    let res = (|| -> Result<()> {
        loop {
            let h = recv_header(&mut r)?;
            let m = h["m"].as_str().unwrap_or_default().to_string();
            match h["op"].as_str() {
                Some("vote") => tx.send(Msg::Vote {
                    from,
                    m,
                    round: h["round"].as_u64().unwrap_or(0),
                    workload: h["workload"].as_u64(),
                })?,
                Some("bundle") => tx.send(Msg::Bundle { from, m, b: read_frame(&mut r)? })?,
                Some("complete") => {
                    tx.send(Msg::Complete { from })?;
                }
                op => bail!("unexpected op {op:?}"),
            }
        }
    })();
    if let Err(e) = res {
        // a clean close after the peer announced `complete` is normal (it has nothing left to
        // send); any other close is an error
        let _ = tx.send(Msg::Closed { from, err: format!("{}", anyhow!(e)) });
    }
}
