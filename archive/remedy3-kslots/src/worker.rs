//! Nodes 2..N, the workers (theory/formalization.md, paradigm 1).
//!
//! A worker holds the DAG and tracks which bundles it has locally. As soon as it has the
//! bundles of all of v's imports, it requests v from the manager. When the manager grants v,
//! the worker builds it at once (no local limit on concurrent builds) and sends b(v) back.
//! Bundles of modules built elsewhere arrive pushed by the manager.
//!
//! Optional (not in paradigm 1, see theory/paradigm1_analysis.md, remedy 3): `slots = s`
//! keeps at most s modules outstanding (requested and not yet present locally); further
//! ready modules wait in a local FIFO. A request that lost the FCFS race frees its slot when
//! the module's bundle arrives by push. Without `slots` the worker requests every ready
//! module at once, exactly as the doc says.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufReader, BufWriter, LineWriter, Write};
use std::net::TcpStream;
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::dag::Dag;
use crate::proto::{bundle, read_frame, recv_header, send, unbundle};
use crate::workspace::Workspace;

enum Msg {
    Build(String),
    Taken(String),
    Bundle(String, Vec<u8>),
    Built(String, crate::workspace::Compiled),
    Finish(bool),
    Lost(String),
}

pub struct Config {
    pub manager: String,
    pub node: usize,
    pub events: Option<String>,
    /// None = paradigm 1 as written (no limit)
    pub slots: Option<usize>,
}

pub fn run(cfg: Config, dag: Dag, ws: Workspace) -> Result<()> {
    let s = connect(&cfg.manager)?;
    let mut w = BufWriter::with_capacity(1 << 20, s.try_clone()?);
    let r = BufReader::with_capacity(1 << 20, s);
    send(&mut w, &json!({"op": "hello", "node": cfg.node}), None)?;
    let (tx, rx) = mpsc::channel();
    {
        let tx = tx.clone();
        std::thread::spawn(move || reader(r, tx));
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

    // local state: bundles present, and for each module how many imports are still missing
    let mut have: BTreeSet<String> = BTreeSet::new();
    let mut missing: BTreeMap<&str, usize> = dag.deps.iter().map(|(m, d)| (m.as_str(), d.len())).collect();
    let mut requested: BTreeSet<String> = BTreeSet::new();
    // modules requested and not yet present here (only bounded when slots is set)
    let mut outstanding: BTreeSet<String> = BTreeSet::new();
    let mut queue: std::collections::VecDeque<String> = Default::default();
    let slots = cfg.slots;

    // a module became ready locally: request it now, or queue it until a slot frees
    let ready = |m: &str, w: &mut BufWriter<_>, requested: &mut BTreeSet<String>,
                     outstanding: &mut BTreeSet<String>, queue: &mut std::collections::VecDeque<String>,
                     have: &BTreeSet<String>, log: &mut dyn FnMut(Value)| -> Result<()> {
        if m.is_empty() {
            // pump only
        } else if slots.is_some() {
            queue.push_back(m.to_string());
        } else if requested.insert(m.to_string()) {
            send(w, &json!({"op": "request", "m": m}), None)?;
            log(json!({"ev": "request", "m": m}));
            return Ok(());
        }
        if let Some(s) = slots {
            while outstanding.len() < s {
                let Some(q) = queue.pop_front() else { break };
                if have.contains(&q) || !requested.insert(q.clone()) {
                    continue; // already built elsewhere and pushed here
                }
                outstanding.insert(q.clone());
                send(w, &json!({"op": "request", "m": q}), None)?;
                log(json!({"ev": "request", "m": q}));
            }
        }
        Ok(())
    };
    let roots: Vec<String> = missing.iter().filter(|(_, n)| **n == 0).map(|(m, _)| m.to_string()).collect();
    for m in &roots {
        ready(m, &mut w, &mut requested, &mut outstanding, &mut queue, &have, &mut log)?;
    }

    loop {
        match rx.recv().context("lost the manager")? {
            Msg::Build(m) => {
                log(json!({"ev": "build", "m": m}));
                let ws = ws.clone();
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let msg = match ws.compile(&m) {
                        Ok(c) => Msg::Built(m, c),
                        Err(e) => Msg::Lost(format!("compiling {m}: {e:#}")),
                    };
                    let _ = tx.send(msg);
                });
            }
            Msg::Built(m, c) => {
                let b = bundle(&ws.build, &c.files)?;
                log(json!({"ev": "built", "m": m, "rc": c.rc, "bytes": b.len(), "instr_u": c.instr_u,
                           "instr_k": c.instr_k, "seconds": c.seconds}));
                let header = json!({"op": "done", "m": m, "rc": c.rc, "instr_u": c.instr_u, "instr_k": c.instr_k,
                                    "seconds": c.seconds, "log": String::from_utf8_lossy(&c.log)});
                send(&mut w, &header, Some(&b))?;
                if c.rc == 0 {
                    let new = arrived(&m, &dag, &mut have, &mut missing);
                    outstanding.remove(&m);
                    for k in new.iter().map(String::as_str).chain([""]) {
                        ready(k, &mut w, &mut requested, &mut outstanding, &mut queue, &have, &mut log)?;
                    }
                }
            }
            Msg::Bundle(m, b) => {
                unbundle(&ws.build, &b)?;
                log(json!({"ev": "bundle", "m": m, "bytes": b.len()}));
                let new = arrived(&m, &dag, &mut have, &mut missing);
                outstanding.remove(&m); // if we had requested m, we lost the race: free the slot
                for k in new.iter().map(String::as_str).chain([""]) {
                    ready(k, &mut w, &mut requested, &mut outstanding, &mut queue, &have, &mut log)?;
                }
            }
            Msg::Taken(m) => {
                // remedy 3: another worker builds m; free the slot now (its bundle comes by push)
                log(json!({"ev": "taken", "m": m}));
                outstanding.remove(&m);
                ready("", &mut w, &mut requested, &mut outstanding, &mut queue, &have, &mut log)?;
            }
            Msg::Finish(ok) => {
                log(json!({"ev": "finish", "ok": ok, "have": have.len()}));
                if !ok {
                    bail!("manager reports a failed build");
                }
                if have.len() != dag.modules.len() {
                    bail!("manager finished but this node has {} of {} modules", have.len(), dag.modules.len());
                }
                return Ok(());
            }
            Msg::Lost(e) => bail!("{e}"),
        }
    }
}

/// b(m) is now present locally: return the modules whose imports are now all present.
fn arrived(m: &str, dag: &Dag, have: &mut BTreeSet<String>, missing: &mut BTreeMap<&str, usize>) -> Vec<String> {
    let mut ready = Vec::new();
    if !have.insert(m.to_string()) {
        return ready;
    }
    for k in &dag.kids[m] {
        let n = missing.get_mut(k.as_str()).unwrap();
        *n -= 1;
        if *n == 0 {
            ready.push(k.clone());
        }
    }
    ready
}

fn reader(mut r: BufReader<TcpStream>, tx: mpsc::Sender<Msg>) {
    let res = (|| -> Result<()> {
        loop {
            let h = recv_header(&mut r)?;
            let m = h["m"].as_str().unwrap_or_default().to_string();
            match h["op"].as_str() {
                Some("build") => tx.send(Msg::Build(m))?,
                Some("taken") => tx.send(Msg::Taken(m))?,
                Some("bundle") => tx.send(Msg::Bundle(m, read_frame(&mut r)?))?,
                Some("finish") => {
                    tx.send(Msg::Finish(h["ok"].as_bool().unwrap_or(false)))?;
                    return Ok(());
                }
                op => bail!("unexpected op {op:?}"),
            }
        }
    })();
    if let Err(e) = res {
        let _ = tx.send(Msg::Lost(format!("manager connection: {e:#}")));
    }
}

fn connect(addr: &str) -> Result<TcpStream> {
    let mut last = None;
    for attempt in 0..60u32 {
        match TcpStream::connect(addr) {
            Ok(s) => {
                s.set_nodelay(true)?;
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis((100u64 << attempt.min(4)).min(1000)));
    }
    bail!("manager {addr} unreachable: {}", last.unwrap())
}
