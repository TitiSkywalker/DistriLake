//! Worker nodes of paradigms 1–3 (theory/formalization.md), talking to the manager.
//!
//! A worker holds the DAG and tracks which bundles it has locally. A module v is ready once the
//! worker holds the bundles of all of v's imports; ready modules wait in a local FIFO. The worker
//! requests its oldest ready module only while its running jobs plus its open requests number
//! fewer than `n` (paradigm 1: n = 1). A request is open until the manager refuses it or grants
//! it; a granted module is built at once and counts as a running job until its build finishes.
//! In paradigm 3 each request carries the worker's workload: the sum of w(v) over its running
//! jobs. Bundles of modules built elsewhere arrive pushed by the manager.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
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
    Refuse(String),
    Bundle(String, Vec<u8>),
    Built(String, crate::workspace::Compiled),
    Finish(bool),
    Lost(String),
}

pub struct Config {
    pub manager: String,
    pub node: usize,
    pub events: Option<String>,
    /// at most n running jobs + open requests (paradigm 1: 1)
    pub n: usize,
    /// paradigm 3: w(v) per module, attached to requests as the running jobs' sum
    pub costs: Option<BTreeMap<String, u64>>,
}

/// Running jobs and open requests of this worker.
struct Slots {
    n: usize,
    open: BTreeSet<String>,
    running: BTreeMap<String, u64>, // module -> w(v)
}

impl Slots {
    fn full(&self) -> bool {
        self.open.len() + self.running.len() >= self.n
    }
    fn workload(&self) -> u64 {
        self.running.values().sum()
    }
}

pub fn run(cfg: Config, dag: Dag, ws: Workspace) -> Result<()> {
    if cfg.n == 0 {
        bail!("n must be at least 1");
    }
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
    let cost = |m: &str| -> Result<u64> {
        match &cfg.costs {
            None => Ok(0),
            Some(c) => c.get(m).copied().with_context(|| format!("no cost w({m})")),
        }
    };

    // local state: bundles present, and for each module how many imports are still missing
    let mut have: BTreeSet<String> = BTreeSet::new();
    let mut missing: BTreeMap<&str, usize> = dag.deps.iter().map(|(m, d)| (m.as_str(), d.len())).collect();
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut slots = Slots { n: cfg.n, open: BTreeSet::new(), running: BTreeMap::new() };
    let weighted = cfg.costs.is_some();

    for (m, k) in &missing {
        if *k == 0 {
            queue.push_back(m.to_string());
        }
    }
    request_more(&mut slots, &mut queue, &have, weighted, &mut w, &mut log)?;

    loop {
        match rx.recv().context("lost the manager")? {
            Msg::Build(m) => {
                if !slots.open.remove(&m) {
                    bail!("granted {m}, which this worker did not request");
                }
                slots.running.insert(m.clone(), cost(&m)?);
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
            Msg::Refuse(m) => {
                // another worker builds m (its bundle comes by push): the request is closed
                if !slots.open.remove(&m) {
                    bail!("refusal for {m}, which has no open request");
                }
                log(json!({"ev": "refused", "m": m}));
                request_more(&mut slots, &mut queue, &have, weighted, &mut w, &mut log)?;
            }
            Msg::Built(m, c) => {
                let b = bundle(&ws.build, &c.files)?;
                log(json!({"ev": "built", "m": m, "rc": c.rc, "bytes": b.len(), "instr_u": c.instr_u,
                           "instr_k": c.instr_k, "seconds": c.seconds}));
                let header = json!({"op": "done", "m": m, "rc": c.rc, "instr_u": c.instr_u, "instr_k": c.instr_k,
                                    "seconds": c.seconds, "log": String::from_utf8_lossy(&c.log)});
                send(&mut w, &header, Some(&b))?;
                slots.running.remove(&m);
                if c.rc == 0 {
                    queue.extend(arrived(&m, &dag, &mut have, &mut missing));
                    request_more(&mut slots, &mut queue, &have, weighted, &mut w, &mut log)?;
                }
            }
            Msg::Bundle(m, b) => {
                unbundle(&ws.build, &b)?;
                log(json!({"ev": "bundle", "m": m, "bytes": b.len()}));
                queue.extend(arrived(&m, &dag, &mut have, &mut missing));
                request_more(&mut slots, &mut queue, &have, weighted, &mut w, &mut log)?;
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

/// While running jobs + open requests < n, request the oldest ready module not present here.
fn request_more(
    slots: &mut Slots,
    queue: &mut VecDeque<String>,
    have: &BTreeSet<String>,
    weighted: bool,
    w: &mut BufWriter<TcpStream>,
    log: &mut dyn FnMut(Value),
) -> Result<()> {
    while !slots.full() {
        let Some(m) = queue.pop_front() else { break };
        if have.contains(&m) {
            continue; // built elsewhere and already pushed here
        }
        let mut req = json!({"op": "request", "m": m});
        if weighted {
            req["workload"] = json!(slots.workload());
        }
        send(w, &req, None)?;
        log(json!({"ev": "request", "m": m, "workload": req["workload"]}));
        slots.open.insert(m);
    }
    Ok(())
}

/// b(m) is now present locally: return the modules whose imports are now all present.
pub fn arrived(m: &str, dag: &Dag, have: &mut BTreeSet<String>, missing: &mut BTreeMap<&str, usize>) -> Vec<String> {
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
                Some("refuse") => tx.send(Msg::Refuse(m))?,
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

pub fn connect(addr: &str) -> Result<TcpStream> {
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
    bail!("{addr} unreachable: {}", last.unwrap())
}
