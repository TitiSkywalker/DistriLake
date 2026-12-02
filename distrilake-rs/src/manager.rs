//! Node 1, the manager (theory/formalization.md, paradigm 1).
//!
//! Keeps the global build state. For each module it hands the build to the first worker
//! whose request arrives (FCFS); later requests for it are ignored. When a worker returns
//! b(v), the manager stores it and pushes it to every other worker, so every node ends
//! with the full build. It stops (and tells every worker) once all modules are built, or
//! as soon as one compile fails.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, BufWriter, LineWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::time::Instant;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::proto::{read_frame, recv_header, send};

enum Msg {
    Request { node: usize, m: String },
    Done { node: usize, m: String, rc: i64, header: Value, bundle: Vec<u8> },
    Gone { node: usize, err: String },
}

pub struct Config {
    /// remedy 3 (not paradigm 1): answer a losing request with {"op":"taken","m"} so the
    /// worker can free its slot at once; paradigm 1 ignores losing requests
    pub reply_taken: bool,
    pub listen: String,
    pub workers: usize,
    pub modules: usize,
    pub events: String,
}

/// Run the manager until every module is built. Returns Err if a compile failed or a worker
/// disconnected early.
pub fn run(cfg: Config) -> Result<()> {
    let listener = TcpListener::bind(&cfg.listen).with_context(|| format!("bind {}", cfg.listen))?;
    eprintln!("manager: listening on {}, waiting for {} workers", cfg.listen, cfg.workers);
    let mut events = LineWriter::new(File::create(&cfg.events)?);
    let (tx, rx) = mpsc::channel();
    let mut out: BTreeMap<usize, BufWriter<TcpStream>> = BTreeMap::new();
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
    log(json!({"ev": "start", "workers": cfg.workers, "modules": cfg.modules}));
    eprintln!("manager: {} workers connected, building {} modules", cfg.workers, cfg.modules);

    let mut owner: BTreeMap<String, usize> = BTreeMap::new(); // FCFS: first requester builds
    let mut built = 0;
    let result = loop {
        if built == cfg.modules {
            break Ok(());
        }
        match rx.recv() {
            Err(_) => break Err(anyhow::anyhow!("all workers disconnected before the build finished")),
            Ok(Msg::Request { node, m }) => {
                if owner.contains_key(&m) {
                    log(json!({"ev": "request", "m": m, "node": node, "granted": false}));
                    if cfg.reply_taken {
                        send(out.get_mut(&node).unwrap(), &json!({"op": "taken", "m": m}), None)?;
                    }
                    continue;
                }
                owner.insert(m.clone(), node);
                log(json!({"ev": "request", "m": m, "node": node, "granted": true}));
                send(out.get_mut(&node).unwrap(), &json!({"op": "build", "m": m}), None)?;
            }
            Ok(Msg::Done { node, m, rc, header, bundle }) => {
                log(json!({"ev": "done", "m": m, "node": node, "rc": rc, "bytes": bundle.len(),
                           "instr_u": header["instr_u"], "instr_k": header["instr_k"], "seconds": header["seconds"]}));
                if rc != 0 {
                    break Err(anyhow::anyhow!("{m} failed on node {node} (rc {rc}):\n{}",
                                              header["log"].as_str().unwrap_or("")));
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
            Ok(Msg::Gone { node, err }) => break Err(anyhow::anyhow!("worker {node} disconnected: {err}")),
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
                Some("request") => tx.send(Msg::Request { node, m })?,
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
