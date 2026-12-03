//! `distrilake costs`: measure w(v), the instructions each module's compile retires, and write
//! COSTS.json for `--costs`.
//!
//! One `lean` per module under `perf stat -x, -e instructions:u,instructions:k` (the method of
//! Treant's profiling: user + kernel instructions, all threads, one run — instruction counts do
//! not depend on load, and Treant measured repeats agreeing to 0.02 %). w(v) = instr_u + instr_k,
//! as in theory/formalization.md.
//!
//! Modules are compiled in dependency order, `--jobs` at a time, into the workspace's own
//! `.lake/build`, so every module's imports are present when it is compiled. Per-compile
//! measurements can be logged with --events (one JSON line per module).
//! Missing counters are an error, never a silent 0.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{LineWriter, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{mpsc, Arc};
use std::time::Instant;

use anyhow::{bail, ensure, Context, Result};
use serde_json::json;

use crate::common::arrived;
use crate::dag::Dag;
use crate::workspace::{parse_perf, Compiled, Workspace};

/// Fail unless this user can count instructions with perf (the messages are Treant's).
pub fn check_perf() -> Result<()> {
    let out = Command::new("perf")
        .args([
            "stat",
            "-x,",
            "-e",
            "instructions:u,instructions:k",
            "--",
            "true",
        ])
        .output()
        .context(
            "running perf (is `perf` installed? `distrilake costs` measures with perf stat)",
        )?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let (user, kernel) = parse_perf(&text);
    ensure!(
        user.is_some(),
        "perf cannot count instructions:u for this user (needs sysctl kernel.perf_event_paranoid \
         <= 2):\n{}",
        text.trim()
    );
    ensure!(
        kernel.is_some(),
        "perf cannot count instructions:k for this user (needs sysctl kernel.perf_event_paranoid \
         <= 1):\n{}",
        text.trim()
    );
    Ok(())
}

pub struct Config {
    pub jobs: usize,
    /// write COSTS.json here; None leaves the map to the caller (`dlake profile` puts it in the
    /// `.dlake` file instead)
    pub out: Option<String>,
    pub events: Option<String>,
}

/// Measure every module of `dag` and write COSTS.json to `cfg.out`. A module starts as soon as
/// its imports are built, `cfg.jobs` compiles at a time (each `lean` may use several threads;
/// instruction counts do not depend on how many compiles share the host).
pub fn run(ws: Workspace, dag: &Dag, cfg: Config) -> Result<BTreeMap<String, u64>> {
    ensure!(cfg.jobs >= 1, "--jobs must be at least 1");
    check_perf()?;
    let ws = Arc::new(ws);
    let total = dag.modules.len();
    let mut events = cfg
        .events
        .as_ref()
        .map(|p| File::create(p).map(LineWriter::new))
        .transpose()?;
    let t0 = Instant::now();
    let mut have = BTreeSet::new();
    let mut missing: BTreeMap<&str, usize> = dag
        .deps
        .iter()
        .map(|(m, d)| (m.as_str(), d.len()))
        .collect();
    let mut ready: VecDeque<String> = missing
        .iter()
        .filter(|(_, k)| **k == 0)
        .map(|(m, _)| m.to_string())
        .collect();
    let (tx, rx) = mpsc::channel::<(String, f64, Result<Compiled>)>();
    let mut costs: BTreeMap<String, u64> = BTreeMap::new();
    let mut running = 0;
    loop {
        while running < cfg.jobs {
            let Some(m) = ready.pop_front() else { break };
            let (ws, tx) = (ws.clone(), tx.clone());
            let start = t0.elapsed().as_secs_f64();
            std::thread::spawn(move || {
                let c = ws.compile(&m);
                let _ = tx.send((m, start, c));
            });
            running += 1;
        }
        if running == 0 {
            break;
        }
        let (m, start, c) = rx.recv().context("compile thread lost")?;
        running -= 1;
        let c = c.with_context(|| format!("compiling {m}"))?;
        let (u, k) = (c.instr_u.unwrap_or(0), c.instr_k.unwrap_or(0));
        if let Some(ev) = events.as_mut() {
            let _ = writeln!(
                ev,
                "{}",
                json!({"m": m, "rc": c.rc, "start": start, "seconds": c.seconds,
                       "instr_u": u, "instr_k": k})
            );
        }
        if c.rc != 0 {
            bail!(
                "{m} failed to compile (rc {}); a module that does not build has no w(v):\n{}",
                c.rc,
                String::from_utf8_lossy(&c.log)
            );
        }
        ensure!(u + k > 0, "{m}: perf reported no instructions");
        costs.insert(m.clone(), u + k);
        eprintln!(
            "costs: [{}/{}] {m}: {:.1} s, {:.2} G instructions",
            costs.len(),
            total,
            c.seconds,
            (u + k) as f64 / 1e9
        );
        ready.extend(arrived(&m, dag, &mut have, &mut missing));
    }
    ensure!(
        costs.len() == total,
        "measured {} of {} modules",
        costs.len(),
        total
    );
    if let Some(out) = &cfg.out {
        let json = serde_json::to_string_pretty(&costs)?;
        std::fs::write(Path::new(out), json + "\n").with_context(|| format!("writing {out}"))?;
    }
    eprintln!(
        "costs: {} modules, {:.1} G instructions in {:.0} s{}",
        total,
        costs.values().sum::<u64>() as f64 / 1e9,
        t0.elapsed().as_secs_f64(),
        cfg.out
            .as_ref()
            .map(|o| format!(" -> {o}"))
            .unwrap_or_default()
    );
    Ok(costs)
}
