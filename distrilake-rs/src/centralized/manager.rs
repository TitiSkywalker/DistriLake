//! The manager node shared by paradigms 1–3 (theory/formalization.md); the paradigm files
//! (paradigm1.rs .. paradigm3.rs) choose its `Policy`.
//!
//! Keeps the global build state and decides who builds each module:
//! * paradigms 1 and 2 (FCFS): the first request for v gets it; every later request for v is
//!   explicitly refused.
//! * paradigm 3 (weighted): after the first request for v arrives, wait at most `t` for other
//!   requests, then assign v to the requester with the least attached workload `sum(w(v))`
//!   and explicitly refuse the others. Requests for v after that are refused too.
//!   Not fixed by the doc: ties go to the smaller node index (as in paradigm 4), and the
//!   manager decides before `t` if every worker has already requested v.
//! When a worker returns b(v), the manager pushes it to every other worker, so every node ends
//! with the full build. It stops (and tells every worker) once all modules are built, or as
//! soon as one compile fails.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, LineWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::proto::{read_frame, recv_header, send};

enum Msg {
    Request { node: usize, m: String, workload: Option<u64> },
    Done { node: usize, m: String, rc: i64, header: Value, bundle: Vec<u8> },
    Gone { node: usize, err: String },
}

#[derive(Clone, Copy, PartialEq)]
pub enum Policy {
    /// paradigms 1 and 2
    Fcfs,
    /// paradigm 3, with timeout t
    Weighted(Duration),
}

pub struct Config {
    pub listen: String,
    pub workers: usize,
    pub modules: usize,
    pub events: String,
    pub policy: Policy,
}

type Out = BTreeMap<usize, BufWriter<TcpStream>>;

/// Assign m to `node` and explicitly refuse the other candidates.
fn assign(m: &str, node: usize, losers: &[usize], owner: &mut BTreeMap<String, usize>, out: &mut Out,
          log: &mut dyn FnMut(Value)) -> Result<()> {
    owner.insert(m.to_string(), node);
    log(json!({"ev": "assign", "m": m, "node": node, "refused": losers}));
    send(out.get_mut(&node).unwrap(), &json!({"op": "build", "m": m}), None)?;
    for &l in losers {
        send(out.get_mut(&l).unwrap(), &json!({"op": "refuse", "m": m}), None)?;
    }
    Ok(())
}

/// Paradigm 3: the candidate with the least attached workload wins, ties to the smaller index.
fn decide(m: &str, cands: &[(usize, u64)], owner: &mut BTreeMap<String, usize>, out: &mut Out,
          log: &mut dyn FnMut(Value)) -> Result<()> {
    let &(winner, _) = cands.iter().min_by_key(|(n, wl)| (*wl, *n)).expect("a window has a candidate");
    let losers: Vec<usize> = cands.iter().map(|(n, _)| *n).filter(|&n| n != winner).collect();
    assign(m, winner, &losers, owner, out, log)
}

/// Candidates for one module while the paradigm-3 timeout runs.
struct Window {
    deadline: Instant,
    cands: Vec<(usize, u64)>, // (node, attached workload)
}

/// Run the manager until every module is built. Returns Err if a compile failed or a worker
/// disconnected early.
pub fn run(cfg: Config) -> Result<()> {
    let listener = TcpListener::bind(&cfg.listen).with_context(|| format!("bind {}", cfg.listen))?;
    eprintln!("manager: listening on {}, waiting for {} workers", cfg.listen, cfg.workers);
    let mut events = LineWriter::new(File::create(&cfg.events)?);
    let (tx, rx) = mpsc::channel();
    let mut out: Out = BTreeMap::new();
    while out.len() < cfg.workers {
        let (s, _) = listener.accept()?;
        s.set_nodelay(true)?;
        let mut r = BufReader::with_capacity(1 << 20, s.try_clone()?);
        let hello = recv_header(&mut r)?;
        let node = hello["node"].as_u64().context("hello without node")? as usize;
        if hello["op"] != "hello" || out.contains_key(&node) || node < 2 {
            bail!("bad hello {hello} (worker ids are 2..N and unique)");
        }
        out.insert(node, BufWriter::with_capacity(1 << 20, s));
        let tx = tx.clone();
        std::thread::spawn(move || reader(node, r, tx));
    }
    drop(tx);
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
    log(json!({"ev": "start", "workers": cfg.workers, "modules": cfg.modules, "policy": policy_name}));
    eprintln!("manager: {} workers connected, building {} modules, policy {policy_name}", cfg.workers, cfg.modules);

    let mut owner: BTreeMap<String, usize> = BTreeMap::new(); // who builds each assigned module
    let mut windows: BTreeMap<String, Window> = BTreeMap::new(); // paradigm 3, undecided modules
    let mut built = 0;
    let result = loop {
        if built == cfg.modules {
            break Ok(());
        }
        // paradigm 3: decide every window whose timeout has passed
        let now = Instant::now();
        let due: Vec<String> = windows.iter().filter(|(_, w)| w.deadline <= now).map(|(m, _)| m.clone()).collect();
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
            Err(RecvTimeoutError::Disconnected) => break Err(anyhow!("all workers disconnected before the build finished")),
            Ok(Msg::Request { node, m, workload }) => {
                log(json!({"ev": "request", "m": m, "node": node, "workload": workload}));
                if owner.contains_key(&m) {
                    // already assigned to someone else
                    log(json!({"ev": "refuse", "m": m, "node": node}));
                    send(out.get_mut(&node).unwrap(), &json!({"op": "refuse", "m": m}), None)?;
                    continue;
                }
                match cfg.policy {
                    Policy::Fcfs => assign(&m, node, &[], &mut owner, &mut out, &mut log)?,
                    Policy::Weighted(t) => {
                        let wl = workload.with_context(|| format!("paradigm 3: request for {m} without workload"))?;
                        let w = windows.entry(m.clone()).or_insert_with(|| Window { deadline: Instant::now() + t, cands: vec![] });
                        w.cands.push((node, wl));
                        if w.cands.len() == cfg.workers {
                            // every worker has requested m: no one else can, decide now
                            let w = windows.remove(&m).unwrap();
                            decide(&m, &w.cands, &mut owner, &mut out, &mut log)?;
                        }
                    }
                }
            }
            Ok(Msg::Done { node, m, rc, header, bundle }) => {
                log(json!({"ev": "done", "m": m, "node": node, "rc": rc, "bytes": bundle.len(),
                           "instr_u": header["instr_u"], "instr_k": header["instr_k"], "seconds": header["seconds"]}));
                if rc != 0 {
                    break Err(anyhow!("{m} failed on node {node} (rc {rc}):\n{}", header["log"].as_str().unwrap_or("")));
                }
                built += 1;
                // push b(v) to every other worker
                for (&n, w) in out.iter_mut() {
                    if n != node {
                        send(w, &json!({"op": "bundle", "m": m}), Some(&bundle))?;
                        log(json!({"ev": "push", "m": m, "node": n, "bytes": bundle.len()}));
                    }
                }
            }
            Ok(Msg::Gone { node, err }) => break Err(anyhow!("worker {node} disconnected: {err}")),
        }
    };
    for w in out.values_mut() {
        let _ = send(w, &json!({"op": "finish", "ok": result.is_ok()}), None);
    }
    log(json!({"ev": "finish", "ok": result.is_ok(), "built": built}));
    result
}

fn reader(node: usize, mut r: BufReader<TcpStream>, tx: mpsc::Sender<Msg>) {
    let res = (|| -> Result<()> {
        loop {
            let h = recv_header(&mut r)?;
            let m = h["m"].as_str().unwrap_or_default().to_string();
            match h["op"].as_str() {
                Some("request") => tx.send(Msg::Request { node, m, workload: h["workload"].as_u64() })?,
                Some("done") => {
                    let bundle = read_frame(&mut r)?;
                    let rc = h["rc"].as_i64().unwrap_or(1);
                    tx.send(Msg::Done { node, m, rc, header: h, bundle })?
                }
                op => bail!("unexpected op {op:?}"),
            }
        }
    })();
    if let Err(e) = res {
        let _ = tx.send(Msg::Gone { node, err: format!("{e:#}") });
    }
}
