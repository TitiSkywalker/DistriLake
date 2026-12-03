//! distrilake: distributed Lean builds, paradigms 1–4 of theory/formalization.md.
//!
//! Paradigms 1–3 (one manager + N workers):
//!   distrilake manager --paradigm P --root DIR --workers N [--listen ADDR] [--t SECONDS] [--events E.jsonl]
//!   distrilake worker  --paradigm P --root DIR --node I --manager ADDR [--n JOBS] [--costs COSTS.json]
//!                      [--lean PATH] [--events E.jsonl] [--measure]
//!     P = 1: single FCFS (n = 1)
//!     P = 2: multiple FCFS (--n, default 8)
//!     P = 3: weighted scheduling (--n, manager --t, worker --costs)
//!   Worker indices I are 2..N+1 (node 1 is the manager).
//!
//! Paradigm 4 (N workers, no manager):
//!   distrilake peer --root DIR --node I --peers ADDR1,ADDR2,... --costs COSTS.json [--n JOBS]
//!                   [--lean PATH] [--events E.jsonl] [--measure]
//!   I is 1..N; --peers lists every worker's address in index order (own entry = listen address).
//!
//! COSTS.json maps module name -> w(v) (instructions), e.g. from an earlier build.
//! --measure (worker, peer): run each compile under `perf stat` and log its instructions
//! (instr_u, instr_k) in the events; off by default, then they are null and `perf` is not needed.
//! With --measure, a compile whose counters are unavailable is an error, never a silent 0.
//! Every node needs the project sources at --root with its dependencies prebuilt under
//! .lake/packages; the DAG is read from the sources' import headers.

mod centralized;
mod common;
mod dag;
mod paradigm1;
mod paradigm2;
mod paradigm3;
mod paradigm4;
mod proto;
mod workspace;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1).cloned())
}

fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn need(args: &[String], name: &str) -> Result<String> {
    arg(args, name).with_context(|| format!("missing {name}"))
}

fn default_lean() -> PathBuf {
    std::env::var_os("LEAN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("lean"))
}

/// w(v) per module from a JSON object {module: instructions}; every module must have one.
fn load_costs(path: &str, dag: &dag::Dag) -> Result<BTreeMap<String, u64>> {
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).with_context(|| format!("reading {path}"))?)?;
    let obj = v
        .as_object()
        .context("costs file must be a JSON object {module: w(v)}")?;
    let mut out = BTreeMap::new();
    for m in &dag.modules {
        let w = obj
            .get(m)
            .and_then(|x| x.as_f64())
            .with_context(|| format!("{path}: no cost for {m}"))?;
        out.insert(m.clone(), w.round() as u64);
    }
    Ok(out)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(need(&args, "--root")?);
    let lean = arg(&args, "--lean")
        .map(PathBuf::from)
        .unwrap_or_else(default_lean);
    let ws = workspace::Workspace::open(&root, &lean, flag(&args, "--measure"))?;
    let dag = dag::Dag::from_sources(Path::new(&ws.root), &ws.libs)?;
    let paradigm = |args: &[String]| -> Result<u32> {
        let p: u32 = need(args, "--paradigm")?.parse()?;
        if !(1..=3).contains(&p) {
            bail!("--paradigm must be 1, 2 or 3 here (paradigm 4 is `distrilake peer`)");
        }
        Ok(p)
    };
    let events = arg(&args, "--events");
    let n = || -> Result<usize> { Ok(arg(&args, "--n").map(|n| n.parse()).transpose()?.unwrap_or(8)) };
    match args.get(1).map(String::as_str) {
        Some("manager") => {
            let p = paradigm(&args)?;
            let workers: usize = need(&args, "--workers")?.parse()?;
            if workers == 0 {
                bail!("--workers must be at least 1");
            }
            let listen = arg(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8765".into());
            let modules = dag.modules.len();
            let events = events.unwrap_or_else(|| "manager.jsonl".into());
            match p {
                1 => paradigm1::manager(listen, workers, modules, events),
                2 => paradigm2::manager(listen, workers, modules, events),
                _ => {
                    let t = Duration::from_secs_f64(need(&args, "--t")?.parse()?);
                    paradigm3::manager(listen, workers, modules, events, t)
                }
            }
        }
        Some("worker") => {
            let p = paradigm(&args)?;
            let node: usize = need(&args, "--node")?.parse()?;
            if node < 2 {
                bail!("worker indices are 2..N+1 (node 1 is the manager)");
            }
            let manager = need(&args, "--manager")?;
            match p {
                1 => {
                    if arg(&args, "--n").is_some_and(|n| n != "1") {
                        bail!("paradigm 1 has n = 1");
                    }
                    paradigm1::worker(manager, node, events, dag, ws)
                }
                2 => paradigm2::worker(manager, node, n()?, events, dag, ws),
                _ => {
                    let costs = load_costs(&need(&args, "--costs")?, &dag)?;
                    paradigm3::worker(manager, node, n()?, costs, events, dag, ws)
                }
            }
        }
        Some("peer") => {
            let peers: Vec<String> = need(&args, "--peers")?.split(',').map(str::to_string).collect();
            let costs = load_costs(&need(&args, "--costs")?, &dag)?;
            let node = need(&args, "--node")?.parse()?;
            paradigm4::run(paradigm4::Config { node, peers, n: n()?, costs, events }, dag, ws)
        }
        _ => bail!("usage: distrilake manager|worker|peer ... (see src/main.rs)"),
    }
}
