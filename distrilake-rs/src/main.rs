//! distrilake: distributed Lean builds, paradigm 1 of theory/formalization.md (centralized FCFS).
//!
//!   distrilake manager --listen ADDR --nodes N --root DIR [--events E.jsonl] [--reply-taken]
//!   distrilake worker  --manager ADDR --node I --root DIR [--lean PATH] [--events E.jsonl] [--slots S]
//!
//! --slots and --reply-taken are not part of paradigm 1 (default: off, as the doc specifies);
//! together they are remedy 3 of theory/paradigm1_analysis.md.
//!
//! N nodes in total: node 1 is the manager, nodes 2..N are workers (I in 2..N). Every node
//! needs the project sources at --root with its dependencies prebuilt under
//! .lake/packages; the manager reads the DAG from the same sources.

mod dag;
mod manager;
mod proto;
mod workspace;
mod worker;

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

fn need(args: &[String], name: &str) -> Result<String> {
    arg(args, name).with_context(|| format!("missing {name}"))
}

fn default_lean() -> PathBuf {
    std::env::var_os("LEAN").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("lean"))
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let root = PathBuf::from(need(&args, "--root")?);
    let lean = arg(&args, "--lean").map(PathBuf::from).unwrap_or_else(default_lean);
    let ws = workspace::Workspace::open(&root, &lean)?;
    let dag = dag::Dag::from_sources(Path::new(&ws.root), &ws.libs)?;
    match args.get(1).map(String::as_str) {
        Some("manager") => {
            let n: usize = need(&args, "--nodes")?.parse()?;
            if n < 2 {
                bail!("--nodes counts the manager too: need N >= 2");
            }
            manager::run(manager::Config {
                reply_taken: args.iter().any(|a| a == "--reply-taken"),
                listen: arg(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8765".into()),
                workers: n - 1,
                modules: dag.modules.len(),
                events: arg(&args, "--events").unwrap_or_else(|| "manager.jsonl".into()),
            })
        }
        Some("worker") => {
            let node: usize = need(&args, "--node")?.parse()?;
            if node < 2 {
                bail!("worker ids are 2..N (node 1 is the manager)");
            }
            let slots = arg(&args, "--slots").map(|s| s.parse()).transpose()?;
            worker::run(worker::Config { manager: need(&args, "--manager")?, node, events: arg(&args, "--events"), slots }, dag, ws)
        }
        _ => bail!("usage: distrilake manager|worker ... (see src/main.rs)"),
    }
}
