//! distrilake: distributed Lean builds, protocols 1-4 of theory/protocol.md.
//!
//! The command line is declared with clap: `distrilake <SUBCOMMAND> --help` documents every
//! subcommand and option, and this comment is the overview.
//!
//! The inputs of every node are the Lean project (`--root`), its DAG (`--dag DAG.json`) and
//! w(v), the instructions to compile each module (`--costs COSTS.json`).
//!
//!   distrilake dag   --root DIR [--out DAG.json] [--scan-imports]
//!       DAG.json from the sources' import headers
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
use clap::{Args, Parser, Subcommand};

use dlake_net::proto::Hello;

// ---- the command line ----------------------------------------------------------------------

/// distrilake: distributed Lean builds, protocols 1-4 of theory/protocol.md.
#[derive(Parser)]
#[command(name = "distrilake", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// DAG.json from the sources' import headers
    Dag(DagArgs),
    /// w(v) of every module, one `lean` per module under `perf stat`
    Costs(CostsArgs),
    /// protocols 1-3: hand the modules of the DAG to N workers
    Manager(ManagerArgs),
    /// protocols 1-3: build the modules the manager hands out
    Worker(WorkerArgs),
    /// protocol 4: N workers in one full mesh, no manager
    Peer(PeerArgs),
    /// merge one run's per-node traces into one file
    Trace(TraceArgs),
    /// profile a project into a .dlake: DAG, w(v) and the project fingerprint
    Profile(ProfileArgs),
    /// check that this node's inputs agree with every node it talks to
    Check(CheckArgs),
    /// run the protocol of a config file
    Build(BuildArgs),
}

/// The Lean project and the `lean` binary every subcommand starts from.
#[derive(Args)]
struct ProjectArgs {
    /// the Lean project
    #[arg(long, value_name = "DIR")]
    root: PathBuf,
    /// the `lean` binary [$LEAN, else `lean` on PATH]
    #[arg(long, value_name = "PATH")]
    lean: Option<PathBuf>,
}

impl ProjectArgs {
    fn lean(&self) -> PathBuf {
        self.lean.clone().unwrap_or_else(default_lean)
    }
}

/// What a manager, worker or peer reads besides its own role: the inputs and the run's logs.
#[derive(Args)]
struct ClusterArgs {
    #[command(flatten)]
    project: ProjectArgs,
    /// DAG.json (required)
    #[arg(long, value_name = "DAG.json")]
    dag: Option<PathBuf>,
    /// COSTS.json: w(v) of every module (required)
    #[arg(long, value_name = "COSTS.json")]
    costs: Option<PathBuf>,
    /// this node's event log
    #[arg(long, value_name = "E.jsonl")]
    events: Option<String>,
    /// this node's trace, for `distrilake trace`
    #[arg(long, value_name = "FILE")]
    trace: Option<String>,
    /// optional shared secret, sent in clear
    #[arg(long, env = "DISTRILAKE_TOKEN", hide_env_values = true)]
    token: Option<String>,
}

impl ClusterArgs {
    /// --token, else $DISTRILAKE_TOKEN; an empty secret means none.
    fn secret(&self) -> Option<String> {
        self.token.clone().filter(|t| !t.is_empty())
    }
}

#[derive(Args)]
struct DagArgs {
    #[command(flatten)]
    project: ProjectArgs,
    /// write DAG.json here instead of stdout
    #[arg(long, value_name = "DAG.json")]
    out: Option<PathBuf>,
    /// read the import headers ourselves instead of asking `lean`
    #[arg(long)]
    scan_imports: bool,
}

#[derive(Args)]
struct CostsArgs {
    #[command(flatten)]
    project: ProjectArgs,
    /// DAG.json (required)
    #[arg(long, value_name = "DAG.json")]
    dag: Option<PathBuf>,
    /// COSTS.json to write
    #[arg(long, value_name = "COSTS.json")]
    out: PathBuf,
    /// `lean` compiles at a time
    #[arg(long, value_name = "J", default_value_t = 1)]
    jobs: usize,
    /// per-compile event log
    #[arg(long, value_name = "E.jsonl")]
    events: Option<String>,
}

#[derive(Args)]
struct ManagerArgs {
    #[command(flatten)]
    cluster: ClusterArgs,
    /// protocol version: 1 single FCFS, 2 multiple FCFS, 3 weighted
    #[arg(long, value_name = "P")]
    protocol: u32,
    /// number of workers (at least 1)
    #[arg(long, value_name = "N")]
    workers: usize,
    /// address to listen on
    #[arg(long, value_name = "ADDR", default_value = "0.0.0.0:8765")]
    listen: String,
    /// protocol 3 only: scheduling interval, seconds (finite, >= 0)
    #[arg(
        long,
        value_name = "SECONDS",
        default_value_t = 0.1,
        allow_hyphen_values = true
    )]
    t: f64,
}

#[derive(Args)]
struct WorkerArgs {
    #[command(flatten)]
    cluster: ClusterArgs,
    /// protocol version: 1, 2 or 3
    #[arg(long, value_name = "P")]
    protocol: u32,
    /// this worker's index, 2..N+1 (node 1 is the manager)
    #[arg(long, value_name = "I")]
    node: usize,
    /// the manager's address
    #[arg(long, value_name = "ADDR")]
    manager: String,
    /// places this worker may hold (default 8; protocol 1 needs n = 1)
    #[arg(long, value_name = "JOBS")]
    n: Option<usize>,
}

#[derive(Args)]
struct PeerArgs {
    #[command(flatten)]
    cluster: ClusterArgs,
    /// this node's index, 1..N
    #[arg(long, value_name = "I")]
    node: usize,
    /// every worker's address, in index order
    #[arg(
        long,
        value_name = "ADDR1,ADDR2,...",
        value_delimiter = ',',
        required = true
    )]
    peers: Vec<String>,
    /// places this worker may hold (default 8)
    #[arg(long, value_name = "JOBS")]
    n: Option<usize>,
}

#[derive(Args)]
struct TraceArgs {
    /// the merged trace to write
    #[arg(value_name = "OUT.jsonl")]
    out: String,
    /// one run's node traces
    #[arg(value_name = "NODE_TRACE.jsonl", required = true)]
    inputs: Vec<String>,
}

#[derive(Args)]
struct ProfileArgs {
    /// the project (default: --root)
    #[arg(value_name = "PROJECT")]
    project: Option<PathBuf>,
    /// the project, when not given as PROJECT
    #[arg(long, value_name = "DIR")]
    root: Option<PathBuf>,
    /// the .dlake to write (default: next to the project, <PROJECT>.dlake)
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
    /// do not measure w(v): every module gets cost 1
    #[arg(long)]
    no_cost: bool,
    /// `lean` compiles at a time
    #[arg(long, value_name = "J", default_value_t = 1)]
    jobs: usize,
    /// per-compile event log
    #[arg(long, value_name = "E.jsonl")]
    events: Option<String>,
    /// rows of an earlier run (its events file) to resume from
    #[arg(long, value_name = "FILE")]
    resume_from: Option<PathBuf>,
    /// start over instead of resuming
    #[arg(long)]
    no_resume: bool,
    /// the `lean` binary [$LEAN, else `lean` on PATH]
    #[arg(long, value_name = "PATH")]
    lean: Option<PathBuf>,
}

#[derive(Args)]
struct CheckArgs {
    /// this node's config (theory/design.md)
    #[arg(value_name = "CONFIG.toml")]
    config: PathBuf,
}

#[derive(Args)]
struct BuildArgs {
    /// this node's config (theory/design.md)
    #[arg(value_name = "CONFIG.toml")]
    config: PathBuf,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Dag(a) => dag_cmd(a),
        Cmd::Costs(a) => costs_cmd(a),
        Cmd::Manager(a) => manager_cmd(a),
        Cmd::Worker(a) => worker_cmd(a),
        Cmd::Peer(a) => peer_cmd(a),
        Cmd::Trace(a) => trace::merge(&a.inputs, &a.out),
        Cmd::Profile(a) => profile_cmd(a),
        Cmd::Check(a) => check(&a.config),
        Cmd::Build(a) => build(&a.config),
    }
}

fn default_lean() -> PathBuf {
    std::env::var_os("LEAN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("lean"))
}

/// The protocol of a manager or worker: 1..3 (protocol 4 is `distrilake peer`).
fn protocol(p: u32) -> Result<u32> {
    ensure!(
        (1..=3).contains(&p),
        "--protocol must be 1, 2 or 3 here (protocol 4 is `distrilake peer`)"
    );
    Ok(p)
}

/// --t as a Duration. `Duration::from_secs_f64` panics on a negative or NaN value, so the
/// number is checked first.
fn seconds(t: f64) -> Result<Duration> {
    ensure!(
        t.is_finite() && t >= 0.0,
        "--t must be a finite number of seconds >= 0, got {t}"
    );
    Ok(Duration::from_secs_f64(t))
}

/// w(v) per module from a JSON object {module: instructions}; every module must have one.
fn load_costs(path: &Path, dag: &dag::Dag) -> Result<BTreeMap<String, u64>> {
    let v: serde_json::Value = serde_json::from_slice(
        &std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
    )?;
    let obj = v
        .as_object()
        .context("costs file must be a JSON object {module: w(v)}")?;
    let mut out = BTreeMap::new();
    for m in &dag.modules {
        let w = obj
            .get(m)
            .and_then(|x| x.as_f64())
            .with_context(|| format!("{}: no cost for {m}", path.display()))?;
        ensure!(w > 0.0, "{}: cost of {m} must be positive", path.display());
        out.insert(m.clone(), w.round() as u64);
    }
    Ok(out)
}

/// `distrilake dag`: write DAG.json from the sources' import headers.
fn dag_cmd(a: DagArgs) -> Result<()> {
    let lean = a.project.lean();
    let ws = workspace::Workspace::open(&a.project.root, &lean)?;
    let d = dag::Dag::from_sources(
        Path::new(&ws.src_root),
        &ws.libs,
        if a.scan_imports {
            None
        } else {
            Some(lean.as_path())
        },
    )?;
    let json = serde_json::to_string_pretty(&d.to_json())?;
    match &a.out {
        Some(p) => {
            std::fs::write(p, json + "\n").with_context(|| format!("writing {}", p.display()))?;
            eprintln!("{} modules written to {}", d.modules.len(), p.display());
        }
        None => println!("{json}"),
    }
    Ok(())
}

/// `distrilake costs`: measure w(v) of every module of the DAG, write COSTS.json.
fn costs_cmd(a: CostsArgs) -> Result<()> {
    let ws = workspace::Workspace::open(&a.project.root, &a.project.lean())?;
    let dag_path = a.dag.as_deref().context("missing --dag")?;
    let dag = dag::Dag::load(dag_path, Path::new(&ws.src_root))?;
    costs::run(
        ws,
        &dag,
        costs::Config {
            jobs: a.jobs,
            out: Some(a.out.to_string_lossy().into_owned()),
            events: a.events,
            resume: None,
            resume_from: None,
            resume_key: None,
        },
    )?;
    Ok(())
}

/// The inputs of a legacy run (manager/worker/peer), loaded against the project's sources.
struct Run {
    ws: workspace::Workspace,
    dag: dag::Dag,
    costs: BTreeMap<String, u64>,
    hello: Hello,
}

impl Run {
    fn load(c: &ClusterArgs) -> Result<Run> {
        // --dag and --costs are checked here rather than with clap's `required` so the refusal
        // keeps the "missing --dag" wording tests/e2e.sh greps for.
        let dag_path = c.dag.as_deref().context("missing --dag")?;
        let costs_path = c.costs.as_deref().context("missing --costs")?;
        let ws = workspace::Workspace::open(&c.project.root, &c.project.lean())?;
        let dag = dag::Dag::load(dag_path, Path::new(&ws.src_root))?;
        let costs = load_costs(costs_path, &dag)?;
        let hello = Hello {
            dag: dag.fingerprint(),
            costs: Some(dag::fingerprint(serde_json::to_string(&costs)?.as_bytes())),
            project: None, // the legacy subcommands do not fingerprint the project; `dlake build` does
            supernodes: None, // legacy runs have no shared disks: every node alone
            token: c.secret(),
        };
        Ok(Run {
            ws,
            dag,
            costs,
            hello,
        })
    }
}

/// `distrilake manager`: protocols 1-3, one manager that hands modules to its workers.
fn manager_cmd(a: ManagerArgs) -> Result<()> {
    let p = protocol(a.protocol)?;
    ensure!(a.workers >= 1, "--workers must be at least 1");
    let t = seconds(a.t)?;
    let run = Run::load(&a.cluster)?;
    let modules = run.dag.modules.iter().cloned().collect();
    let events = a.cluster.events.unwrap_or_else(|| "manager.jsonl".into());
    let trace = a.cluster.trace;
    let hello = run.hello;
    match p {
        1 => protocol1::manager(
            a.listen,
            a.workers,
            modules,
            events,
            hello,
            trace,
            config::Supernodes::implicit(),
        ),
        2 => protocol2::manager(
            a.listen,
            a.workers,
            modules,
            events,
            hello,
            trace,
            config::Supernodes::implicit(),
        ),
        _ => protocol3::manager(
            a.listen,
            a.workers,
            modules,
            events,
            t,
            hello,
            trace,
            config::Supernodes::implicit(),
        ),
    }
}

/// `distrilake worker`: protocols 1-3, one worker of a manager.
fn worker_cmd(a: WorkerArgs) -> Result<()> {
    let p = protocol(a.protocol)?;
    ensure!(
        a.node >= 2,
        "worker indices are 2..N+1 (node 1 is the manager)"
    );
    if p == 1 {
        ensure!(a.n.is_none_or(|n| n == 1), "protocol 1 has n = 1");
    }
    let n = a.n.unwrap_or(8);
    let Run {
        ws,
        dag,
        costs,
        hello,
    } = Run::load(&a.cluster)?;
    let inputs = centralized::Inputs {
        manager: a.manager,
        node: a.node,
        events: a.cluster.events,
        dag,
        ws,
        hello,
        trace: a.cluster.trace,
    };
    match p {
        1 => protocol1::worker(inputs),
        2 => protocol2::worker(inputs, n),
        _ => protocol3::worker(inputs, n, costs),
    }
}

/// `distrilake peer`: protocol 4, N workers in one full mesh.
fn peer_cmd(a: PeerArgs) -> Result<()> {
    ensure!(
        (1..=a.peers.len()).contains(&a.node),
        "--node must be in 1..={}",
        a.peers.len()
    );
    let n = a.n.unwrap_or(8);
    let Run {
        ws,
        dag,
        costs,
        hello,
    } = Run::load(&a.cluster)?;
    protocol4::run(
        protocol4::Config {
            node: a.node,
            peers: a.peers,
            supers: config::Supernodes::implicit(),
            n,
            costs,
            events: a.cluster.events,
            hello,
            trace: a.cluster.trace,
        },
        dag,
        ws,
    )
}

// ---- dlake: the user-facing API of theory/design.md --------------------------------------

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
    let dl = dlake::Dlake::load(&cfg.dlake, &ws.src_root)?;
    let now = dlake::fingerprint(&ws.root, &ws.src_root, &ws.libs)?;
    if now != dl.fingerprint {
        let dag_mismatch = dl
            .dag()
            .ok()
            .map(|d| dlake::dag_mismatch(&d, &ws.src_root, &ws.libs));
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

fn profile_cmd(a: ProfileArgs) -> Result<()> {
    let root = a.project.or(a.root).context(
        "usage: dlake profile PROJECT [--out FILE] [--no-cost] [--jobs J] [--events E] \
         [--resume-from FILE] [--no-resume]",
    )?;
    let out = a.out.unwrap_or_else(|| {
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
        lean: a.lean.unwrap_or_else(default_lean),
        costs: !a.no_cost,
        jobs: a.jobs,
        events: a.events,
        out,
        resume: !a.no_resume,
        resume_from: a.resume_from,
    })
}

/// `dlake check`: this node's inputs are self-consistent, and every node it must talk to agrees
/// on the project, the DAG and w(v). It binds and connects exactly as `build` will.
fn check(path: &Path) -> Result<()> {
    let cfg = config::Config::load(path)?;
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
fn build(path: &Path) -> Result<()> {
    let cfg = config::Config::load(path)?;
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
                seconds(cfg.t)?,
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

// ---- tests: the command line of the tests/ scripts ----------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse `line` as if it were typed after `distrilake` (no argument of the tests has a space).
    fn parse(line: &str) -> Result<Cmd, clap::Error> {
        Cli::try_parse_from(std::iter::once("distrilake").chain(line.split_whitespace()))
            .map(|c| c.cmd)
    }

    #[test]
    fn cli_is_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }

    /// Every shape of invocation in tests/e2e.sh and tests/dlake_e2e.sh.
    #[test]
    fn e2e_invocations_parse() {
        parse("dag --root /p --out /d.json").unwrap();
        parse("costs --root /p --dag /d.json --out /c.json --jobs 2 --events /e.jsonl --lean /l")
            .unwrap();
        parse(
            "manager --protocol 3 --root /p --dag /d --costs /c --workers 4 \
             --listen 127.0.0.1:23000 --events /e --t 0.05 --trace /t",
        )
        .unwrap();
        match parse(
            "worker --protocol 2 --root /p --dag /d --costs /c --node 2 \
             --manager 127.0.0.1:23000 --lean /l --n 3 --events /e --trace /t",
        )
        .unwrap()
        {
            Cmd::Worker(w) => {
                assert_eq!(w.protocol, 2);
                assert_eq!(w.node, 2);
                assert_eq!(w.n, Some(3));
            }
            _ => panic!("not a worker"),
        }
        match parse(
            "peer --root /p --dag /d --node 1 --peers a:1,b:2,c:3 --n 3 --costs /c \
             --lean /l --events /e --trace /t",
        )
        .unwrap()
        {
            Cmd::Peer(p) => {
                assert_eq!(p.peers, ["a:1", "b:2", "c:3"]);
                assert_eq!(p.n, Some(3));
            }
            _ => panic!("not a peer"),
        }
        parse("trace /out.jsonl /a.trace /b.trace").unwrap();
        parse("profile /p --no-cost --out /toy.dlake").unwrap();
        parse("profile --root /p --jobs 2").unwrap();
        parse("check cfg.toml").unwrap();
        parse("build cfg.toml").unwrap();
    }

    #[test]
    fn defaults_are_preserved() {
        match parse("manager --protocol 3 --root /p --dag /d --costs /c --workers 1").unwrap() {
            Cmd::Manager(m) => {
                assert_eq!(m.cluster.project.root, Path::new("/p"));
                assert_eq!(m.listen, "0.0.0.0:8765");
                assert!((m.t - 0.1).abs() < f64::EPSILON);
            }
            _ => panic!("not a manager"),
        }
        // protocol 1 with no --n: n defaults to 8 and is ignored, as before
        parse("worker --protocol 1 --root /p --dag /d --costs /c --node 2 --manager m:1").unwrap();
    }

    #[test]
    fn t_is_checked() {
        // `--t -1` must reach the check (clap would otherwise read -1 as a flag)
        match parse("manager --protocol 3 --root /p --dag /d --costs /c --workers 1 --t -1")
            .unwrap()
        {
            Cmd::Manager(m) => assert_eq!(m.t, -1.0),
            _ => panic!("not a manager"),
        }
        assert!(seconds(0.0).is_ok());
        assert!(seconds(0.1).is_ok());
        for bad in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let e = seconds(bad).unwrap_err();
            assert!(format!("{e}").contains("--t"), "{e} does not mention --t");
        }
    }

    #[test]
    fn protocol_range_is_1_to_3() {
        assert!(protocol(1).is_ok());
        assert!(protocol(3).is_ok());
        assert!(protocol(0).is_err());
        assert!(protocol(4).is_err());
    }
}
