//! distrilake: distributed Lean builds, protocols 1-4 of theory/protocol.md.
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
//! Protocols 1-3 (one manager + N workers):
//!   distrilake manager --protocol P --root DIR --dag DAG.json --costs W.json --workers N
//!                      [--listen ADDR] [--t SECONDS] [--events E.jsonl] [--token T]
//!   distrilake worker  --protocol P --root DIR --dag DAG.json --costs W.json --node I
//!                      --manager ADDR [--n JOBS] [--lean PATH] [--events E.jsonl]
//!                      [--token T]
//!     P = 1: single FCFS (n = 1)
//!     P = 2: multiple FCFS (--n, default 8)
//!     P = 3: weighted scheduling (--n, manager --t, default 0.1 s)
//!   Worker indices I are 2..N+1 (node 1 is the manager).
//!
//! Protocol 4 (N workers, no manager):
//!   distrilake peer --root DIR --dag DAG.json --costs W.json --node I
//!                   --peers ADDR1,ADDR2,... [--n JOBS] [--lean PATH] [--events E.jsonl]
//!                   [--token T]
//!   I is 1..N; --peers lists every worker's address in index order (own entry = listen address).
//!
//! DAG.json maps each module of the project's own libraries to its imports:
//!   {"P": ["P.A", "P.B"], "P.A": [], "P.B": []}
//! (the form {"P": {"deps": [...]}} is accepted too; `distrilake dag` writes the first form).
//! Traces (any node): --trace FILE writes that node's trace; merge one run's node traces with
//!   distrilake trace OUT.jsonl MANAGER_TRACE WORKER_TRACE...     (protocols 1-3)
//!   distrilake trace OUT.jsonl PEER_TRACE...                     (protocol 4)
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
//! Every node needs the project sources at --root with its dependencies prebuilt under
//! .lake/packages.

use dlake_core::{config, costs, dag, dlake, trace, workspace};
use dlake_net::comm;
use dlake_protocols::{centralized, merge_trace, protocol1, protocol2, protocol3, protocol4};

use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};

use dlake_net::proto::Hello;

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
    // dlake profile|check|build CONFIG ... (theory/design.md); config.toml carries every input
    match args.get(1).map(String::as_str) {
        Some("profile") => return profile(&args),
        Some("check") => return check(&args),
        Some("build") => return build(&args),
        _ => {}
    }
    let root = PathBuf::from(need(&args, "--root")?);
    let lean = arg(&args, "--lean")
        .map(PathBuf::from)
        .unwrap_or_else(default_lean);

    // distrilake dag: write DAG.json from the sources' import headers (see `distrilake dag --help`)
    if args.get(1).map(String::as_str) == Some("dag") {
        let ws = workspace::Workspace::open(&root, &lean)?;
        let scan = flag(&args, "--scan-imports");
        let d = dag::Dag::from_sources(
            Path::new(&ws.src_root),
            &ws.libs,
            if scan { None } else { Some(lean.as_path()) },
        )?;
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
        let ws = workspace::Workspace::open(&root, &lean)?;
        let dag = dag::Dag::load(Path::new(&need(&args, "--dag")?), Path::new(&ws.root))?;
        let jobs = arg(&args, "--jobs")
            .map(|j| j.parse())
            .transpose()?
            .unwrap_or(1);
        costs::run(
            ws,
            &dag,
            costs::Config {
                jobs,
                out: Some(need(&args, "--out")?),
                events: arg(&args, "--events"),
                resume: None,
                resume_from: None,
                resume_key: None,
            },
        )?;
        return Ok(());
    }

    let ws = workspace::Workspace::open(&root, &lean)?;
    let dag_path = need(&args, "--dag")?;
    let dag = dag::Dag::load(Path::new(&dag_path), Path::new(&ws.src_root))?;
    let costs = load_costs(&need(&args, "--costs")?, &dag)?;
    let hello = Hello {
        dag: dag.fingerprint(),
        costs: Some(dag::fingerprint(serde_json::to_string(&costs)?.as_bytes())),
        project: None, // the legacy subcommands do not fingerprint the project; `dlake build` does
        supernodes: None, // legacy runs have no shared disks: every node alone
        token: token(&args),
    };
    let protocol = |args: &[String]| -> Result<u32> {
        let p: u32 = need(args, "--protocol")?.parse()?;
        if !(1..=3).contains(&p) {
            bail!("--protocol must be 1, 2 or 3 here (protocol 4 is `distrilake peer`)");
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
            let p = protocol(&args)?;
            let workers: usize = need(&args, "--workers")?.parse()?;
            if workers == 0 {
                bail!("--workers must be at least 1");
            }
            let listen = arg(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8765".into());
            let modules = dag.modules.iter().cloned().collect();
            let events = events.unwrap_or_else(|| "manager.jsonl".into());
            match p {
                1 => protocol1::manager(
                    listen,
                    workers,
                    modules,
                    events,
                    hello,
                    trace,
                    config::Supernodes::implicit(),
                ),
                2 => protocol2::manager(
                    listen,
                    workers,
                    modules,
                    events,
                    hello,
                    trace,
                    config::Supernodes::implicit(),
                ),
                _ => {
                    // the doc's t = 0.1 s unless overridden
                    let t =
                        Duration::from_secs_f64(arg(&args, "--t").map_or(Ok(0.1), |t| t.parse())?);
                    protocol3::manager(
                        listen,
                        workers,
                        modules,
                        events,
                        t,
                        hello,
                        trace,
                        config::Supernodes::implicit(),
                    )
                }
            }
        }
        Some("worker") => {
            let p = protocol(&args)?;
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
                        bail!("protocol 1 has n = 1");
                    }
                    protocol1::worker(inputs)
                }
                2 => protocol2::worker(inputs, n()?),
                _ => protocol3::worker(inputs, n()?, costs),
            }
        }
        Some("peer") => {
            let peers: Vec<String> = need(&args, "--peers")?
                .split(',')
                .map(str::to_string)
                .collect();
            let node = need(&args, "--node")?.parse()?;
            protocol4::run(
                protocol4::Config {
                    node,
                    peers,
                    supers: config::Supernodes::implicit(),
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
            "usage: dlake profile|check|build, or distrilake dag|costs|trace|manager|worker|peer \
             (see the module doc in src/main.rs)"
        ),
    }
}

// ---- dlake: the user-facing API of theory/design.md --------------------------------------

/// First argument after the subcommand, if it is not an option (`dlake profile PROJECT`).
fn positional(args: &[String], i: usize) -> Option<String> {
    args.get(i).cloned().filter(|a| !a.starts_with('-'))
}

struct Inputs {
    ws: workspace::Workspace,
    dl: dlake::Dlake,
    dag: dag::Dag,
    costs: BTreeMap<String, u64>,
    hello: Hello,
}

/// Everything `check` and `build` need: the project, its `.dlake`, and the hello that pins what
/// this node is about to build.
fn inputs(cfg: &config::Config) -> Result<Inputs> {
    let lean = cfg.lean.clone().unwrap_or_else(default_lean);
    let ws = workspace::Workspace::open(&cfg.project, &lean)?;
    let dl = dlake::Dlake::load(&cfg.dlake, &ws.root)?;
    let now = dlake::fingerprint(&ws.root, &ws.src_root, &ws.libs)?;
    if now != dl.fingerprint {
        let dag_mismatch = dl
            .dag()
            .ok()
            .map(|d| dlake::dag_mismatch(&d, &ws.root, &ws.libs));
        let detail = match dag_mismatch {
            Some(Ok(m)) if !m.is_empty() => format!("; DAG differs: {}", m.join(", ")),
            _ => String::new(),
        };
        bail!(
            "{} was made from a different project (fingerprint {} there, {} now){detail}: \
             re-run `dlake profile`",
            cfg.dlake.display(),
            dl.fingerprint,
            now
        );
    }
    let dag = dl.dag()?;
    let hello = Hello {
        dag: dag.fingerprint(),
        costs: Some(dag::fingerprint(
            serde_json::to_string(&dl.costs)?.as_bytes(),
        )),
        project: Some(now),
        supernodes: Some(cfg.supernodes.fingerprint()),
        token: cfg.secret.clone(),
    };
    let costs = dl.costs.clone();
    Ok(Inputs {
        ws,
        dl,
        dag,
        costs,
        hello,
    })
}

fn profile(args: &[String]) -> Result<()> {
    let root = positional(args, 2)
        .or_else(|| arg(args, "--root"))
        .context(
            "usage: dlake profile PROJECT [--out FILE] [--no-cost] [--jobs J] [--events E] \
             [--resume-from FILE] [--no-resume]",
        )?;
    let root = PathBuf::from(root);
    let out = arg(args, "--out").map(PathBuf::from).unwrap_or_else(|| {
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "project".into());
        root.parent()
            .unwrap_or_else(|| Path::new("."))
            .join(format!("{name}.dlake"))
    });
    dlake::profile(dlake::Profile {
        root,
        lean: arg(args, "--lean")
            .map(PathBuf::from)
            .unwrap_or_else(default_lean),
        costs: !flag(args, "--no-cost"),
        jobs: arg(args, "--jobs")
            .map(|j| j.parse())
            .transpose()?
            .unwrap_or(1),
        events: arg(args, "--events"),
        out,
        resume: !flag(args, "--no-resume"),
        resume_from: arg(args, "--resume-from").map(PathBuf::from),
    })
}

/// `dlake check`: this node's inputs are self-consistent, and every node it must talk to agrees
/// on the project, the DAG and w(v). It binds and connects exactly as `build` will.
fn check(args: &[String]) -> Result<()> {
    let path = positional(args, 2).context("usage: dlake check CONFIG.toml")?;
    let cfg = config::Config::load(Path::new(&path))?;
    let i = inputs(&cfg)?;
    let wait = std::time::Duration::from_secs(120);
    match cfg.protocol {
        1..=3 if cfg.is_manager() => {
            let w = cfg.worker_count();
            let listener = TcpListener::bind(cfg.listen_addr())
                .with_context(|| format!("check: bind {}", cfg.listen_addr()))?;
            let mut seen = BTreeSet::new();
            while seen.len() < w {
                let peer = comm::accept_deadline(
                    &listener,
                    1,
                    &i.hello,
                    &mut |node| {
                        ensure!(
                            (2..=w + 1).contains(&node),
                            "node {node} outside 2..={}",
                            w + 1
                        );
                        ensure!(seen.insert(node), "node {node} connected twice");
                        Ok(())
                    },
                    wait,
                )?;
                let node = peer.node();
                eprintln!("check: node {node} agrees on the project, the DAG and w(v)");
            }
        }
        1..=3 => {
            let manager = cfg.manager.clone().unwrap();
            let peer = comm::dial(&manager, cfg.id, &i.hello)
                .with_context(|| format!("check: connecting to the manager at {manager}"))?;
            let node = peer.node();
            ensure!(
                node == 1,
                "{manager} answered as node {node}, expected the manager (1)"
            );
        }
        _ => {
            let addrs = &cfg.peers;
            let me = cfg.id;
            let listener = TcpListener::bind(&addrs[me - 1])
                .with_context(|| format!("check: bind {}", addrs[me - 1]))?;
            for j in 1..me {
                let got = comm::dial(&addrs[j - 1], me, &i.hello)?.node();
                ensure!(
                    got == j,
                    "{} answered as node {got}, expected {j}",
                    addrs[j - 1]
                );
            }
            let mut seen = BTreeSet::new();
            while seen.len() < addrs.len() - me {
                let peer = comm::accept_deadline(
                    &listener,
                    me,
                    &i.hello,
                    &mut |node| {
                        ensure!(
                            (me + 1..=addrs.len()).contains(&node),
                            "node {node} outside {}..={}",
                            me + 1,
                            addrs.len()
                        );
                        ensure!(seen.insert(node), "node {node} connected twice");
                        Ok(())
                    },
                    wait,
                )?;
                let node = peer.node();
                eprintln!("check: peer {node} agrees on the project, the DAG and w(v)");
            }
        }
    }
    println!(
        "check ok: protocol v{} node {}, {} modules",
        cfg.protocol,
        cfg.id,
        i.dag.modules.len()
    );
    Ok(())
}

/// `dlake build`: run the protocol of the config, then merge the traces so every node ends with
/// the whole run's trace in `save_trace`.
fn build(args: &[String]) -> Result<()> {
    let path = positional(args, 2).context("usage: dlake build CONFIG.toml")?;
    let cfg = config::Config::load(Path::new(&path))?;
    let i = inputs(&cfg)?;
    if cfg.protocol >= 3 && !i.dl.has_costs {
        eprintln!(
            "warning: {} was profiled with --no-cost (w(v) = 1 everywhere): the weighted \
             scheduling of protocol v{} has nothing to weigh",
            cfg.dlake.display(),
            cfg.protocol
        );
    }
    // the node's own records; the merged trace replaces it at the end
    let node_trace = cfg.trace.as_ref().map(|p| p.with_extension("node"));
    let trace = node_trace
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());
    let events = cfg
        .trace
        .as_ref()
        .map(|p| p.with_extension("events").to_string_lossy().into_owned())
        .unwrap_or_else(|| "build.events".to_string());
    let supers = cfg.supernodes.clone();
    let Inputs {
        ws,
        dl: _,
        dag,
        costs,
        hello,
    } = i;

    if cfg.is_manager() {
        let modules = dag.modules.iter().cloned().collect();
        let listen = cfg.listen_addr();
        let w = cfg.worker_count();
        match cfg.protocol {
            1 => protocol1::manager(
                listen,
                w,
                modules,
                events,
                hello.clone(),
                trace.clone(),
                supers.clone(),
            )?,
            2 => protocol2::manager(
                listen,
                w,
                modules,
                events,
                hello.clone(),
                trace.clone(),
                supers.clone(),
            )?,
            _ => protocol3::manager(
                listen,
                w,
                modules,
                events,
                Duration::from_secs_f64(cfg.t),
                hello.clone(),
                trace.clone(),
                supers.clone(),
            )?,
        }
    } else if cfg.protocol <= 3 {
        let inputs = centralized::Inputs {
            manager: cfg.manager.clone().unwrap(),
            node: cfg.id,
            events: Some(events),
            dag,
            ws,
            hello: hello.clone(),
            trace: trace.clone(),
        };
        match cfg.protocol {
            1 => protocol1::worker(inputs)?,
            2 => protocol2::worker(inputs, cfg.n)?,
            _ => protocol3::worker(inputs, cfg.n, costs)?,
        }
    } else {
        protocol4::run(
            protocol4::Config {
                node: cfg.id,
                peers: cfg.peers.clone(),
                supers: supers.clone(),
                n: cfg.n,
                costs,
                events: Some(events),
                hello: hello.clone(),
                trace: trace.clone(),
            },
            dag,
            ws,
        )?;
    }

    if let (Some(out), Some(local)) = (&cfg.trace, &node_trace) {
        let role = if cfg.protocol >= 4 {
            merge_trace::Role::Peer {
                addrs: cfg.peers.clone(),
                id: cfg.id,
            }
        } else if cfg.is_manager() {
            merge_trace::Role::Manager {
                listen: cfg.listen_addr(),
                workers: cfg.worker_count(),
            }
        } else {
            merge_trace::Role::Worker {
                manager: cfg.manager.clone().unwrap(),
                id: cfg.id,
            }
        };
        merge_trace::run(role, hello, local, Some(out))?;
        let _ = std::fs::remove_file(local);
    }
    Ok(())
}
