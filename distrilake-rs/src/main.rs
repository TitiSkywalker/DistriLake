//! distrilake: distributed Lean builds, paradigms 1-4 of theory/formalization.md.
//!
//! The inputs of every node are the Lean project (`--root`), its DAG (`--dag DAG.json`) and
//! w(v), the instructions to compile each module (`--costs COSTS.json`).
//!
//!   distrilake dag   --root DIR [--out DAG.json]    DAG.json from the sources' import headers
//!   distrilake costs --root DIR --dag DAG.json --out COSTS.json [--jobs J] [--lean PATH]
//!                    [--events E.jsonl]
//!     w(v) of every module: one `lean` per module under `perf stat` (instructions:u + :k),
//!     in dependency order, J compiles at a time (default 1), into the workspace's .lake/build.
//!
//! Paradigms 1-3 (one manager + N workers):
//!   distrilake manager --paradigm P --root DIR --dag DAG.json --costs W.json --workers N
//!                      [--listen ADDR] [--t SECONDS] [--events E.jsonl] [--token T]
//!   distrilake worker  --paradigm P --root DIR --dag DAG.json --costs W.json --node I
//!                      --manager ADDR [--n JOBS] [--lean PATH] [--events E.jsonl]
//!                      [--measure] [--token T]
//!     P = 1: single FCFS (n = 1)
//!     P = 2: multiple FCFS (--n, default 8)
//!     P = 3: weighted scheduling (--n, manager --t, default 0.1 s)
//!   Worker indices I are 2..N+1 (node 1 is the manager).
//!
//! Paradigm 4 (N workers, no manager):
//!   distrilake peer --root DIR --dag DAG.json --costs W.json --node I
//!                   --peers ADDR1,ADDR2,... [--n JOBS] [--lean PATH] [--events E.jsonl]
//!                   [--measure] [--token T]
//!   I is 1..N; --peers lists every worker's address in index order (own entry = listen address).
//!
//! DAG.json maps each module of the project's own libraries to its imports:
//!   {"P": ["P.A", "P.B"], "P.A": [], "P.B": []}
//! (the form {"P": {"deps": [...]}} is accepted too; `distrilake dag` writes the first form).
//! Traces (any node): --trace FILE writes that node's trace; merge one run's node traces with
//!   distrilake trace OUT.jsonl MANAGER_TRACE WORKER_TRACE...     (paradigms 1-3)
//!   distrilake trace OUT.jsonl PEER_TRACE...                     (paradigm 4)
//! and render OUT.jsonl with viz/timeline.py and viz/video.py (see src/trace.rs).
//!
//! COSTS.json maps the same modules to w(v) (instructions), e.g. from an earlier build; every
//! module of the DAG must have a positive cost.
//!
//! Every node checks that the nodes it talks to use the same DAG and the same w(v) (a
//! fingerprint of each is exchanged in the hello), so a node built from different inputs is
//! refused instead of silently corrupting the build. --token (or $DISTRILAKE_TOKEN) adds an
//! optional shared secret: it keeps stray or misconfigured processes out, sent in clear (it is
//! not encryption), so nodes still belong on a trusted network.
//!
//! --measure (worker, peer): run each compile under `perf stat` and log its instructions
//! (instr_u, instr_k) in the events; off by default, then they are null and `perf` is not needed.
//! With --measure, a compile whose counters are unavailable is an error, never a silent 0.
//! Every node needs the project sources at --root with its dependencies prebuilt under
//! .lake/packages.

mod centralized;
mod common;
mod costs;
mod dag;
mod paradigm1;
mod paradigm2;
mod paradigm3;
mod paradigm4;
mod proto;
mod trace;
mod workspace;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};

use crate::proto::Hello;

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

/// The shared secret, if any: --token, else $DISTRILAKE_TOKEN.
fn token(args: &[String]) -> Option<String> {
    arg(args, "--token")
        .or_else(|| std::env::var("DISTRILAKE_TOKEN").ok())
        .filter(|t| !t.is_empty())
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
        ensure!(w > 0.0, "{path}: cost of {m} must be positive");
        out.insert(m.clone(), w.round() as u64);
    }
    Ok(out)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    // distrilake trace OUT.jsonl NODE_TRACE...: merge the per-node traces of one run
    if args.get(1).map(String::as_str) == Some("trace") {
        let (Some(out), inputs) = (args.get(2), &args[3.min(args.len())..]) else {
            bail!("usage: distrilake trace OUT.jsonl NODE_TRACE.jsonl...");
        };
        return trace::merge(inputs, out);
    }
    let root = PathBuf::from(need(&args, "--root")?);
    let lean = arg(&args, "--lean")
        .map(PathBuf::from)
        .unwrap_or_else(default_lean);

    // distrilake dag: write DAG.json from the sources' import headers (see `distrilake dag --help`)
    if args.get(1).map(String::as_str) == Some("dag") {
        let ws = workspace::Workspace::open(&root, &lean, false)?;
        let d = dag::Dag::from_sources(Path::new(&ws.root), &ws.libs)?;
        let json = serde_json::to_string_pretty(&d.to_json())?;
        match arg(&args, "--out") {
            Some(p) => eprintln!("{} modules written to {p}", d.modules.len()),
            None => println!("{json}"),
        }
        if let Some(p) = arg(&args, "--out") {
            std::fs::write(&p, json + "\n").with_context(|| format!("writing {p}"))?;
        }
        return Ok(());
    }

    // distrilake costs: measure w(v) of every module of the DAG, write COSTS.json
    if args.get(1).map(String::as_str) == Some("costs") {
        let ws = workspace::Workspace::open(&root, &lean, true)?;
        let dag = dag::Dag::load(Path::new(&need(&args, "--dag")?), Path::new(&ws.root))?;
        let jobs = arg(&args, "--jobs")
            .map(|j| j.parse())
            .transpose()?
            .unwrap_or(1);
        return costs::run(
            ws,
            &dag,
            costs::Config {
                jobs,
                out: need(&args, "--out")?,
                events: arg(&args, "--events"),
            },
        );
    }

    let ws = workspace::Workspace::open(&root, &lean, flag(&args, "--measure"))?;
    let dag_path = need(&args, "--dag")?;
    let dag = dag::Dag::load(Path::new(&dag_path), Path::new(&ws.root))?;
    let costs = load_costs(&need(&args, "--costs")?, &dag)?;
    let hello = Hello {
        dag: dag.fingerprint(),
        costs: Some(dag::fingerprint(serde_json::to_string(&costs)?.as_bytes())),
        token: token(&args),
    };
    let paradigm = |args: &[String]| -> Result<u32> {
        let p: u32 = need(args, "--paradigm")?.parse()?;
        if !(1..=3).contains(&p) {
            bail!("--paradigm must be 1, 2 or 3 here (paradigm 4 is `distrilake peer`)");
        }
        Ok(p)
    };
    let events = arg(&args, "--events");
    let trace = arg(&args, "--trace");
    let n = || -> Result<usize> {
        Ok(arg(&args, "--n")
            .map(|n| n.parse())
            .transpose()?
            .unwrap_or(8))
    };
    match args.get(1).map(String::as_str) {
        Some("manager") => {
            let p = paradigm(&args)?;
            let workers: usize = need(&args, "--workers")?.parse()?;
            if workers == 0 {
                bail!("--workers must be at least 1");
            }
            let listen = arg(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8765".into());
            let modules = dag.modules.iter().cloned().collect();
            let events = events.unwrap_or_else(|| "manager.jsonl".into());
            match p {
                1 => paradigm1::manager(listen, workers, modules, events, hello, trace),
                2 => paradigm2::manager(listen, workers, modules, events, hello, trace),
                _ => {
                    // the doc's t = 0.1 s unless overridden
                    let t =
                        Duration::from_secs_f64(arg(&args, "--t").map_or(Ok(0.1), |t| t.parse())?);
                    paradigm3::manager(listen, workers, modules, events, t, hello, trace)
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
            let inputs = centralized::Inputs {
                manager,
                node,
                events,
                dag,
                ws,
                hello,
                trace,
            };
            match p {
                1 => {
                    if arg(&args, "--n").is_some_and(|n| n != "1") {
                        bail!("paradigm 1 has n = 1");
                    }
                    paradigm1::worker(inputs)
                }
                2 => paradigm2::worker(inputs, n()?),
                _ => paradigm3::worker(inputs, n()?, costs),
            }
        }
        Some("peer") => {
            let peers: Vec<String> = need(&args, "--peers")?
                .split(',')
                .map(str::to_string)
                .collect();
            let node = need(&args, "--node")?.parse()?;
            paradigm4::run(
                paradigm4::Config {
                    node,
                    peers,
                    n: n()?,
                    costs,
                    events,
                    hello,
                    trace,
                },
                dag,
                ws,
            )
        }
        _ => bail!(
            "usage: distrilake dag|costs|trace|manager|worker|peer ... (see the module doc in src/main.rs)"
        ),
    }
}
