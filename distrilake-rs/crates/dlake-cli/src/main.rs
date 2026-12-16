//! distrilake: distributed Lean builds with the P2P protocol of doc/protocol.md.
//!
//! The command line is declared with clap: `distrilake <SUBCOMMAND> --help` documents every
//! subcommand and option, and this comment is the overview.
//!
//! The inputs of every node are the Lean project (`--root`), its DAG (`--dag DAG.json`) and
//! w(v), the instructions to compile each module (`--costs COSTS.json`).
//!
//! User-facing API:
//!   distrilake profile PROJECT [OPTIONS]
//!   distrilake check CONFIG.toml
//!   distrilake build CONFIG.toml
//!
//! Lower-level P2P commands:
//!   distrilake dag   --root DIR [--out DAG.json] [--scan-imports]
//!       DAG.json for the modules Lake builds (lakefile roots/globs + project import closure)
//!   distrilake costs --root DIR --dag DAG.json --out COSTS.json [--jobs J] [--lean PATH]
//!                    [--events E.jsonl]
//!     w(v) of every module: one `lean` per module under `perf stat` (instructions:u + :k),
//!     in dependency order, J compiles at a time (default 1), into the workspace's .lake/build.
//!
//!   distrilake peer --root DIR --dag DAG.json --costs W.json --node I
//!                   --peers ADDR1,ADDR2 [--n JOBS] [--lean PATH] [--events E.jsonl]
//!                   [--token T]
//!   I is 1..N; --peers lists every peer's address in index order (own entry = listen address).
//!
//! DAG.json maps each module of the project's own libraries to its imports:
//!   {"P": ["P.A", "P.B"], "P.A": [], "P.B": []}
//! (the form {"P": {"deps": ["P.A", "P.B"]}} is accepted too; `distrilake dag` writes the first form).
//! Traces: --trace FILE writes that node's trace; merge one run's node traces with
//!   distrilake trace OUT.jsonl PEER_TRACES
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

use dlake_core::{cache, config, costs, dag, dlake, trace, workspace};
use dlake_net::comm;
use dlake_protocols::{merge_trace, p2p};

use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpListener;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use clap::{Args, Parser, Subcommand};

use dlake_net::proto::Hello;

// ---- the command line ----------------------------------------------------------------------

/// distrilake: distributed Lean builds with the P2P protocol.
#[derive(Parser)]
#[command(name = "distrilake", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// DAG.json for the modules Lake builds (lakefile roots/globs + import closure)
    Dag(DagArgs),
    /// w(v) of every module, one `lean` per module under `perf stat`
    Costs(CostsArgs),
    /// N peers in one full mesh (the P2P protocol)
    Peer(PeerArgs),
    /// merge one run's per-node traces into one file
    Trace(TraceArgs),
    /// profile a project into a .dlake: DAG, w(v) and the project fingerprint
    Profile(ProfileArgs),
    /// check that this node's inputs agree with every node it talks to
    Check(CheckArgs),
    /// run the P2P protocol from a config file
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

/// What a peer reads besides its own role: the inputs and the run's logs.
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
struct PeerArgs {
    #[command(flatten)]
    cluster: ClusterArgs,
    /// this node's index, 1..N
    #[arg(long, value_name = "I")]
    node: usize,
    /// every peer's address, in index order
    #[arg(long, value_name = "ADDRS", value_delimiter = ',', required = true)]
    peers: Vec<String>,
    /// places this peer may hold (default 8)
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
    /// this node's config (doc/interface.md)
    #[arg(value_name = "CONFIG.toml")]
    config: PathBuf,
}

#[derive(Args)]
struct BuildArgs {
    /// this node's config (doc/interface.md)
    #[arg(value_name = "CONFIG.toml")]
    config: PathBuf,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Dag(a) => dag_cmd(a),
        Cmd::Costs(a) => costs_cmd(a),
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

/// `distrilake dag`: write DAG.json for the modules Lake builds.
fn dag_cmd(a: DagArgs) -> Result<()> {
    let lean = a.project.lean();
    let ws = workspace::Workspace::open(&a.project.root, &lean)?;
    let d = ws.dag(if a.scan_imports {
        None
    } else {
        Some(lean.as_path())
    })?;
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

/// The inputs of a legacy peer run, loaded against the project's sources.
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

/// `distrilake peer`: N peers in one full mesh.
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
    p2p::run(
        p2p::Config {
            node: a.node,
            peers: a.peers,
            supers: config::Supernodes::implicit(),
            n,
            costs,
            events: a.cluster.events,
            hello,
            trace: a.cluster.trace,
            initial_have: BTreeSet::new(),
        },
        dag,
        ws,
    )
}

// ---- dlake: the user-facing API of doc/interface.md --------------------------------------

/// Everything `check` and `build` need: the project, the `.dlake` cache state refreshed
/// against the current sources, and the hello that pins the DAG and costs the run will use.
struct PreparedInputs {
    ws: workspace::Workspace,
    prepared: cache::Prepared,
    hello: Hello,
}

/// Evaluate the current project and the `.dlake` cache without writing anything. `build` passes
/// `prune = true` to also delete invalid bundles before P2P; `check` leaves them in place.
fn prepared_inputs(cfg: &config::Config, prune: bool) -> Result<PreparedInputs> {
    let lean = cfg.lean.clone().unwrap_or_else(default_lean);
    let ws = workspace::Workspace::open(&cfg.project, &lean)?;
    let old = dlake::Dlake::load_unchecked(&cfg.dlake)?;
    let prepared = if prune {
        cache::prepare(&ws, &old, Some(&ws.lean))?
    } else {
        cache::plan(&ws, &old, Some(&ws.lean))?
    };
    let hello = Hello {
        dag: prepared.dag.fingerprint(),
        costs: Some(dag::fingerprint(
            serde_json::to_string(&prepared.costs)?.as_bytes(),
        )),
        project: Some(prepared.fingerprint.clone()),
        supernodes: Some(cfg.supernodes.fingerprint()),
        token: cfg.secret.clone(),
    };
    Ok(PreparedInputs {
        ws,
        prepared,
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

/// `dlake check`: every node it must talk to agrees on the current project, the DAG the build
/// will refresh to, and w(v). The cache plan is evaluated without deleting bundles or rewriting
/// the `.dlake`; it binds and connects exactly as `build` will.
fn check(path: &Path) -> Result<()> {
    let cfg = config::Config::load(path)?;
    let i = prepared_inputs(&cfg, false)?;
    let wait = std::time::Duration::from_secs(120);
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
    println!(
        "check ok: node {}, {} modules",
        cfg.id,
        i.prepared.dag.modules.len()
    );
    Ok(())
}

/// `dlake build`: run the protocol of the config, then merge the traces so every node ends with
/// the whole run's trace in `save_trace`.
fn build(path: &Path) -> Result<()> {
    let cfg = config::Config::load(path)?;
    let i = prepared_inputs(&cfg, true)?;
    if !i.prepared.has_costs {
        eprintln!(
            "warning: {} was profiled with --no-cost (w(v) = 1 everywhere): the weighted \
             P2P scheduling has nothing to weigh",
            cfg.dlake.display()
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
    let PreparedInputs {
        ws,
        prepared,
        hello,
    } = i;
    let dag = prepared.dag.clone();
    let costs = prepared.costs.clone();

    p2p::run(
        p2p::Config {
            node: cfg.id,
            peers: cfg.peers.clone(),
            supers: supers.clone(),
            n: cfg.n,
            costs,
            events: Some(events),
            hello: hello.clone(),
            trace: trace.clone(),
            initial_have: prepared.valid.clone(),
        },
        dag,
        ws.clone(),
    )?;

    // Every peer now holds every module. Record the current bundles in the .dlake so the next
    // run can reuse them; each peer writes its own copy for the external collector to fetch.
    let updated = prepared.finish(&ws)?;
    updated.save(&cfg.dlake)?;

    if let (Some(out), Some(local)) = (&cfg.trace, &node_trace) {
        merge_trace::run(&cfg.peers, cfg.id, hello, local, Some(out))?;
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
        match parse("peer --root /p --dag /d --costs /c --node 1 --peers a:1").unwrap() {
            Cmd::Peer(p) => {
                assert_eq!(p.cluster.project.root, Path::new("/p"));
                assert_eq!(p.n, None);
            }
            _ => panic!("not a peer"),
        }
    }

    #[test]
    fn removed_centralized_commands_are_rejected() {
        assert!(parse("manager --root /p --dag /d --costs /c --workers 1").is_err());
        assert!(parse("worker --root /p --dag /d --costs /c --node 2 --manager m:1").is_err());
        assert!(
            parse("peer --root /p --dag /d --costs /c --node 1 --peers a:1 --protocol 4").is_err()
        );
    }
}
