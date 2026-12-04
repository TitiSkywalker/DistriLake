//! `distrilake costs`: measure w(v), the instructions each module's compile retires, and write
//! COSTS.json for `--costs`.
//!
//! One `lean` per module under `perf stat -x, -e instructions:u,instructions:k` (the method of
//! Treant's profiling: user + kernel instructions, all threads, one run — instruction counts do
//! not depend on load, and Treant measured repeats agreeing to 0.02 %). w(v) = instr_u + instr_k,
//! as in theory/protocol.md.
//!
//! Modules are compiled in dependency order, `--jobs` at a time, into the workspace's own
//! `.lake/build`, so every module's imports are present when it is compiled. Per-compile
//! measurements can be logged with --events (one JSON line per module).
//! Missing counters are an error, never a silent 0.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{LineWriter, Write};
use std::path::{Path, PathBuf};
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
    pub out: Option<String>,
    pub events: Option<String>,
    /// Append one row per measured module here and load it on start: an interrupted run resumes
    /// where it stopped. Removed when the profile completes.
    pub resume: Option<PathBuf>,
    /// Rows of an earlier run to resume from (an events file), e.g. from a killed run.
    pub resume_from: Option<PathBuf>,
    /// Identifies the inputs; a resume file written for other inputs is not used.
    pub resume_key: Option<String>,
}

/// One measured module, as written to the resume/events file.
fn row(m: &str, c: &Compiled, u: u64, k: u64, start: f64) -> String {
    json!({"m": m, "rc": c.rc, "start": start, "seconds": c.seconds, "instr_u": u, "instr_k": k})
        .to_string()
}

/// Read rows from an events or resume file, ignoring a header and any truncated last line.
fn read_rows(path: &Path) -> Result<Vec<serde_json::Value>> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("{\"dlake_resume\"") {
            continue;
        }
        match serde_json::from_str::<serde_json::Value>(line) {
            Ok(v) if v["m"].is_string() => out.push(v),
            // the last line of a killed run may be half written
            _ => eprintln!(
                "costs: ignoring unreadable line {} of {}",
                i + 1,
                path.display()
            ),
        }
    }
    Ok(out)
}

fn key_of(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let first = text.lines().next()?;
    let v: serde_json::Value = serde_json::from_str(first).ok()?;
    v.get("dlake_resume")?;
    v["key"].as_str().map(str::to_string)
}

/// Which modules can start now, given what is already built.
fn plan<'a>(dag: &'a Dag, have: &BTreeSet<String>) -> (BTreeMap<&'a str, usize>, VecDeque<String>) {
    let missing: BTreeMap<&str, usize> = dag
        .deps
        .iter()
        .map(|(m, d)| (m.as_str(), d.iter().filter(|x| !have.contains(*x)).count()))
        .collect();
    let ready = dag
        .modules
        .iter()
        .filter(|m| !have.contains(*m))
        .filter(|m| missing[m.as_str()] == 0)
        .cloned()
        .collect();
    (missing, ready)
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

    // what an earlier, interrupted run already measured
    let mut resumed: BTreeMap<String, (u64, u64, f64)> = BTreeMap::new();
    if let Some(path) = &cfg.resume {
        if path.exists() {
            if let (Some(want), Some(have)) = (&cfg.resume_key, key_of(path)) {
                if *want != have {
                    eprintln!(
                        "costs: {} is for other inputs, starting fresh",
                        path.display()
                    );
                    std::fs::remove_file(path)?;
                }
            }
        }
        if path.exists() {
            for v in read_rows(path)? {
                if v["rc"].as_i64() == Some(0) {
                    let (u, k) = (
                        v["instr_u"].as_u64().unwrap_or(0),
                        v["instr_k"].as_u64().unwrap_or(0),
                    );
                    if u + k > 0 {
                        resumed.insert(
                            v["m"].as_str().unwrap().to_string(),
                            (u, k, v["seconds"].as_f64().unwrap_or(0.0)),
                        );
                    }
                }
            }
        }
    }
    if let Some(path) = &cfg.resume_from {
        for v in read_rows(path)? {
            if v["rc"].as_i64() == Some(0) {
                let (u, k) = (
                    v["instr_u"].as_u64().unwrap_or(0),
                    v["instr_k"].as_u64().unwrap_or(0),
                );
                if u + k > 0 {
                    resumed
                        .entry(v["m"].as_str().unwrap().to_string())
                        .or_insert((u, k, v["seconds"].as_f64().unwrap_or(0.0)));
                }
            }
        }
    }

    // a module counts as done only if its build output is still there
    let mut have: BTreeSet<String> = BTreeSet::new();
    let mut costs: BTreeMap<String, u64> = BTreeMap::new();
    for (m, (u, k, _)) in &resumed {
        let olean = ws
            .build
            .join(format!("lib/lean/{}.olean", m.replace('.', "/")));
        if olean.is_file() {
            have.insert(m.clone());
            costs.insert(m.clone(), u + k);
        }
    }
    let skipped = resumed.len() - have.len();
    if !have.is_empty() {
        eprintln!(
            "costs: resuming, {} modules already measured{}",
            have.len(),
            if skipped > 0 {
                format!(" ({skipped} without build output, recompiled)")
            } else {
                String::new()
            }
        );
    }

    // keep the journal, so a killed run loses at most the compiles in flight
    let mut journal = match &cfg.resume {
        None => None,
        Some(path) => {
            let fresh = !path.exists();
            let f = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .with_context(|| format!("opening the resume file {}", path.display()))?;
            let mut w = LineWriter::new(f);
            if fresh {
                writeln!(
                    w,
                    "{}",
                    json!({"dlake_resume": 1, "key": cfg.resume_key, "modules": total})
                )?;
                for (m, (u, k, seconds)) in &resumed {
                    writeln!(
                        w,
                        "{}",
                        json!({"m": m, "rc": 0, "seconds": seconds, "instr_u": u, "instr_k": k})
                    )?;
                }
            }
            Some(w)
        }
    };

    let (mut missing, mut ready) = plan(dag, &have);
    let (tx, rx) = mpsc::channel::<(String, f64, Result<(Compiled, u64, u64)>)>();
    let mut running = 0;
    loop {
        while running < cfg.jobs {
            let Some(m) = ready.pop_front() else { break };
            let (ws, tx) = (ws.clone(), tx.clone());
            let start = t0.elapsed().as_secs_f64();
            std::thread::spawn(move || {
                let r = ws.compile_measured(&m);
                let _ = tx.send((m, start, r));
            });
            running += 1;
        }
        if running == 0 {
            break;
        }
        let (m, start, c) = rx.recv().context("compile thread lost")?;
        running -= 1;
        let (c, u, k) = c.with_context(|| format!("compiling {m}"))?;
        let line = row(&m, &c, u, k, start);
        if let Some(ev) = events.as_mut() {
            let _ = writeln!(ev, "{line}");
        }
        if let Some(j) = journal.as_mut() {
            let _ = writeln!(j, "{line}");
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
            "costs: [{}/{}]{m}: {:.1} s, {:.2} G instructions",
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
        let tmp = format!("{out}.tmp");
        std::fs::write(&tmp, json + "\n").with_context(|| format!("writing {tmp}"))?;
        std::fs::rename(&tmp, out).with_context(|| format!("renaming {tmp} to {out}"))?;
    }
    if let Some(path) = &cfg.resume {
        let _ = std::fs::remove_file(path); // complete: the journal is no longer needed
    }
    drop(journal);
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

#[cfg(test)]
mod resume_tests {
    use super::*;

    #[test]
    fn rows_ignore_the_header_and_a_truncated_last_line() {
        let d = std::env::temp_dir().join(format!("dl-resume-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("j.jsonl");
        std::fs::write(
            &p,
            "{\"dlake_resume\":1,\"key\":\"k\",\"modules\":2}\n\
             {\"m\":\"A\",\"rc\":0,\"instr_u\":1,\"instr_k\":2,\"seconds\":0.1}\n\
             {\"m\":\"B\",\"rc\":0,\"instr_u\":",
        )
        .unwrap();
        let rows = read_rows(&p).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["m"], "A");
        assert_eq!(key_of(&p).as_deref(), Some("k"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn plan_does_not_recompile_what_is_already_built() {
        let mut deps = BTreeMap::new();
        deps.insert("A".to_string(), vec![]);
        deps.insert("B".to_string(), vec!["A".to_string()]);
        deps.insert("C".to_string(), vec!["B".to_string()]);
        let dag = Dag::new(deps).unwrap();
        let have: BTreeSet<String> = ["A".to_string()].into_iter().collect();
        let (missing, ready) = plan(&dag, &have);
        assert_eq!(missing["B"], 0);
        assert_eq!(missing["C"], 1);
        assert!(ready.contains(&"B".to_string()));
        assert!(!ready.contains(&"A".to_string()));
    }
}
