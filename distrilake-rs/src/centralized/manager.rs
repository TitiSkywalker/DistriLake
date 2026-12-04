//! The manager node shared by protocols 1–3 (theory/protocol.md); the protocol files
//! (protocol1.rs .. protocol3.rs) choose its `Policy`.
//!
//! Keeps the global build state and decides who builds each module:
//! * protocols 1 and 2 (FCFS): the first request for v gets it; every later request for v is
//!   explicitly refused.
//! * protocol 3 (weighted): after the first request for v arrives, wait at most `t` for other
//!   requests, then assign v to the requester with the least attached workload `sum(w(v))`
//!   and explicitly refuse the others. Requests for v after that are refused too.
//!   Not fixed by the doc: ties go to the smaller node index (as in protocol 4), and the
//!   manager decides before `t` if every worker has already requested v.
//!
//! When a worker returns b(v), the manager pushes it to every other worker, so every node ends
//! with the full build. It stops (and tells every worker) once all modules are built, or as
//! soon as one compile fails.
//!
//! Only workers 2..N+1 presenting the same DAG, costs and token are admitted. A message that
//! breaks the protocol (a `done` for a module not assigned to the sender, a request for a
//! module outside the DAG, a second request for the same module) stops the build with an error.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{LineWriter, Write};
use std::net::TcpListener;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::common::{accept, Reader, Writer};
use crate::config::Supernodes;
use crate::proto::{read_bundle, recv_header, send, Hello};
use crate::trace::{now, Trace};

enum Msg {
    Request {
        node: usize,
        m: String,
        workload: Option<u64>,
    },
    Done {
        node: usize,
        m: String,
        rc: i64,
        header: Value,
        bundle: Vec<u8>,
        /// Unix times: done header read, bundle read (the upload as the manager saw it)
        up: (f64, f64),
    },
    Gone {
        node: usize,
        err: String,
    },
}

#[derive(Clone, Copy, PartialEq)]
pub enum Policy {
    /// protocols 1 and 2
    Fcfs,
    /// protocol 3, with timeout t
    Weighted(Duration),
}

pub struct Config {
    pub listen: String,
    pub workers: usize,
    /// V: every module of the DAG
    pub modules: BTreeSet<String>,
    pub events: String,
    pub policy: Policy,
    pub hello: Hello,
    /// who shares a disk with whom (theory/protocol.md): one transfer per other supernode
    pub supers: Supernodes,
    /// protocol number, for the trace
    pub protocol: u32,
    pub trace: Option<String>,
}

type Out = BTreeMap<usize, Writer>;

/// Assign m to `node` and explicitly refuse the other candidates.
fn assign(
    m: &str,
    node: usize,
    losers: &[usize],
    owner: &mut BTreeMap<String, usize>,
    out: &mut Out,
    log: &mut dyn FnMut(Value),
) -> Result<()> {
    owner.insert(m.to_string(), node);
    log(json!({"ev": "assign", "m": m, "node": node, "refused": losers}));
    send(
        out.get_mut(&node).unwrap(),
        &json!({"op": "build", "m": m}),
        None,
    )?;
    for &l in losers {
        send(
            out.get_mut(&l).unwrap(),
            &json!({"op": "refuse", "m": m}),
            None,
        )?;
    }
    Ok(())
}

/// Protocol 3: the candidate with the least attached workload wins, ties to the smaller index.
fn decide(
    m: &str,
    cands: &[(usize, u64)],
    owner: &mut BTreeMap<String, usize>,
    out: &mut Out,
    log: &mut dyn FnMut(Value),
) -> Result<()> {
    let &(winner, _) = cands
        .iter()
        .min_by_key(|(n, wl)| (*wl, *n))
        .expect("a window has a candidate");
    let losers: Vec<usize> = cands
        .iter()
        .map(|(n, _)| *n)
        .filter(|&n| n != winner)
        .collect();
    assign(m, winner, &losers, owner, out, log)
}

/// Candidates for one module while the protocol-3 timeout runs.
struct Window {
    deadline: Instant,
    cands: Vec<(usize, u64)>, // (node, attached workload)
}

/// Run the manager until every module is built. Returns Err if a compile failed or a worker
/// disconnected early.
pub fn run(cfg: Config) -> Result<()> {
    let listener =
        TcpListener::bind(&cfg.listen).with_context(|| format!("bind {}", cfg.listen))?;
    eprintln!(
        "manager: listening on {}, waiting for {} workers",
        cfg.listen, cfg.workers
    );
    let mut events = LineWriter::new(File::create(&cfg.events)?);
    let (tx, rx) = mpsc::channel();
    let mut out: Out = BTreeMap::new();
    let last = cfg.workers + 1;
    while out.len() < cfg.workers {
        let (node, r, w) = accept(&listener, 1, &cfg.hello, &mut |node| {
            if !(2..=last).contains(&node) {
                bail!("worker index {node} outside 2..={last}");
            }
            if out.contains_key(&node) {
                bail!("worker {node} is already connected");
            }
            Ok(())
        })?;
        out.insert(node, w);
        let tx = tx.clone();
        std::thread::spawn(move || reader(node, r, tx));
    }
    drop(tx);
    let mut trace = Trace::open(cfg.trace.as_deref(), 1)?;
    trace.write(
        json!({"ev": "run", "role": "manager", "protocol": cfg.protocol,
                       "workers": cfg.workers, "modules": cfg.modules.len()}),
    );
    let t0 = Instant::now();
    let mut log = |v: Value| {
        let mut v = v;
        v["t"] = json!((t0.elapsed().as_secs_f64() * 1e6).round() / 1e6);
        let _ = writeln!(events, "{v}");
    };
    let policy_name = match cfg.policy {
        Policy::Fcfs => "fcfs".to_string(),
        Policy::Weighted(t) => format!("weighted(t={}s)", t.as_secs_f64()),
    };
    log(
        json!({"ev": "start", "workers": cfg.workers, "modules": cfg.modules.len(), "policy": policy_name}),
    );
    eprintln!(
        "manager: {} workers connected, building {} modules, policy {policy_name}",
        cfg.workers,
        cfg.modules.len()
    );

    let mut owner: BTreeMap<String, usize> = BTreeMap::new(); // who builds each assigned module
    let mut done: BTreeSet<String> = BTreeSet::new(); // modules whose b(v) has been returned
    let mut windows: BTreeMap<String, Window> = BTreeMap::new(); // protocol 3, undecided modules
    let mut built = 0;
    let result = loop {
        if built == cfg.modules.len() {
            break Ok(());
        }
        // protocol 3: decide every window whose timeout has passed
        let now = Instant::now();
        let due: Vec<String> = windows
            .iter()
            .filter(|(_, w)| w.deadline <= now)
            .map(|(m, _)| m.clone())
            .collect();
        for m in due {
            let w = windows.remove(&m).unwrap();
            decide(&m, &w.cands, &mut owner, &mut out, &mut log)?;
        }
        let msg = match windows.values().map(|w| w.deadline).min() {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(d) => rx.recv_timeout(d.saturating_duration_since(Instant::now())),
        };
        match msg {
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => {
                break Err(anyhow!(
                    "all workers disconnected before the build finished"
                ))
            }
            Ok(Msg::Request { node, m, workload }) => {
                log(json!({"ev": "request", "m": m, "node": node, "workload": workload}));
                if !cfg.modules.contains(&m) {
                    break Err(anyhow!(
                        "worker {node} requested {m:?}, which is not in the DAG"
                    ));
                }
                if windows
                    .get(&m)
                    .is_some_and(|w| w.cands.iter().any(|&(n, _)| n == node))
                {
                    break Err(anyhow!("worker {node} requested {m} twice"));
                }
                if owner.contains_key(&m) {
                    // already assigned to someone else
                    log(json!({"ev": "refuse", "m": m, "node": node}));
                    send(
                        out.get_mut(&node).unwrap(),
                        &json!({"op": "refuse", "m": m}),
                        None,
                    )?;
                    continue;
                }
                match cfg.policy {
                    Policy::Fcfs => assign(&m, node, &[], &mut owner, &mut out, &mut log)?,
                    Policy::Weighted(t) => {
                        let wl = workload.with_context(|| {
                            format!("protocol 3: request for {m} without workload")
                        })?;
                        let w = windows.entry(m.clone()).or_insert_with(|| Window {
                            deadline: Instant::now() + t,
                            cands: vec![],
                        });
                        w.cands.push((node, wl));
                        if w.cands.len() == cfg.workers {
                            // every worker has requested m: no one else can, decide now
                            let w = windows.remove(&m).unwrap();
                            decide(&m, &w.cands, &mut owner, &mut out, &mut log)?;
                        }
                    }
                }
            }
            Ok(Msg::Done {
                node,
                m,
                rc,
                header,
                bundle,
                up,
            }) => {
                trace.write(
                    json!({"ev": "upload", "m": m, "node": node, "bytes": bundle.len(),
                                   "t0": up.0, "t1": up.1}),
                );
                log(
                    json!({"ev": "done", "m": m, "node": node, "rc": rc, "bytes": bundle.len(),
                           "instr_u": header["instr_u"], "instr_k": header["instr_k"], "seconds": header["seconds"]}),
                );
                if owner.get(&m) != Some(&node) || done.contains(&m) {
                    break Err(anyhow!(
                        "worker {node} returned {m:?}, which is not assigned to it (owner {:?}) \
                         or was already returned",
                        owner.get(&m)
                    ));
                }
                if rc != 0 {
                    break Err(anyhow!(
                        "{m} failed on node {node} (rc {rc}):\n{}",
                        header["log"].as_str().unwrap_or("")
                    ));
                }
                done.insert(m.clone());
                built += 1;
                // b(v) to one node of every other supernode, and a notice to each companion
                // (theory/protocol.md: nodes on one disk share the bundle without a transfer)
                let all: Vec<usize> = out.keys().copied().collect();
                let (reps, ready) = cfg.supers.targets(node, &all);
                for n in reps {
                    let w = out
                        .get_mut(&n)
                        .ok_or_else(|| anyhow::anyhow!("supernode target {n} is not connected"))?;
                    let s0 = crate::trace::now();
                    send(w, &json!({"op": "bundle", "m": m}), Some(&bundle))?;
                    trace.write(json!({"ev": "send", "m": m, "to": n, "bytes": bundle.len(),
                                       "t0": s0, "t1": crate::trace::now()}));
                    log(json!({"ev": "push", "m": m, "node": n, "bytes": bundle.len()}));
                }
                for n in ready {
                    let w = out.get_mut(&n).ok_or_else(|| {
                        anyhow::anyhow!("supernode companion {n} is not connected")
                    })?;
                    let s0 = crate::trace::now();
                    send(w, &json!({"op": "ready", "m": m}), None)?;
                    trace.write(json!({"ev": "send", "m": m, "to": n, "bytes": 0,
                                       "t0": s0, "t1": crate::trace::now()}));
                    log(json!({"ev": "ready", "m": m, "node": n}));
                }
            }
            Ok(Msg::Gone { node, err }) => break Err(anyhow!("worker {node} disconnected: {err}")),
        }
    };
    for w in out.values_mut() {
        let _ = send(w, &json!({"op": "finish", "ok": result.is_ok()}), None);
    }
    log(json!({"ev": "finish", "ok": result.is_ok(), "built": built}));
    trace.write(json!({"ev": "finish", "ok": result.is_ok()}));
    result
}

fn reader(node: usize, mut r: Reader, tx: mpsc::Sender<Msg>) {
    let res = (|| -> Result<()> {
        loop {
            let h = recv_header(&mut r)?;
            let m = h["m"].as_str().unwrap_or_default().to_string();
            match h["op"].as_str() {
                Some("request") => tx.send(Msg::Request {
                    node,
                    m,
                    workload: h["workload"].as_u64(),
                })?,
                Some("done") => {
                    let t_header = now();
                    let bundle = read_bundle(&mut r)?;
                    let up = (t_header, now());
                    let rc = h["rc"].as_i64().unwrap_or(1);
                    tx.send(Msg::Done {
                        node,
                        m,
                        rc,
                        header: h,
                        bundle,
                        up,
                    })?
                }
                op => bail!("unexpected op {op:?}"),
            }
        }
    })();
    if let Err(e) = res {
        let _ = tx.send(Msg::Gone {
            node,
            err: format!("{e:#}"),
        });
    }
}
