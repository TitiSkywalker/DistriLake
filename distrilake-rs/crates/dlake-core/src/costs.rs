//! `distrilake costs`: measure w(v), the instructions each module's compile retires, and write
//! COSTS.json for `--costs`.
//!
//! One `lean` per module under `perf stat -x, -e instructions:u,instructions:k` (the method of
//! Treant's profiling: user + kernel instructions, all threads, one run — instruction counts do
//! not depend on load, and Treant measured repeats agreeing to 0.02 %). w(v) = instr_u + instr_k,
//! as in doc/protocol.md.
//!
//! Modules are compiled in dependency order, `--jobs` at a time, into the workspace's own
//! `.lake/build`, so every module's imports are present when it is compiled. Per-compile
//! measurements can be logged with --events (one JSON line per module).
//! Missing counters are an error, never a silent 0.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::File;
use std::io::{IsTerminal, LineWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc};
use std::time::Instant;

use anyhow::{bail, ensure, Context, Result};
use indicatif::{HumanDuration, ProgressBar, ProgressStyle};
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

/// A bar with position/length, rate and ETA on a terminal. indicatif hides it when stderr is not
/// a terminal, so `progress_line` is what a pipe gets instead.
fn progress_bar(total: usize, done: usize) -> ProgressBar {
    let bar = ProgressBar::new(total as u64);
    bar.set_style(
        ProgressStyle::with_template("[{bar:30}] {pos}/{len} ({percent}%) {per_sec} ETA {eta}")
            .expect("valid progress template")
            .progress_chars("##-"),
    );
    bar.set_position(done as u64);
    bar
}

/// The non-terminal form: a plain line, roughly every 500 modules.
fn progress_line(bar: &ProgressBar, done: usize, total: usize) {
    let pct = 100.0 * done as f64 / total.max(1) as f64;
    eprintln!(
        "costs: {done}/{total} ({pct:.1}%) {:.1} modules/s, ETA {:#}",
        bar.per_sec(),
        HumanDuration(bar.eta())
    );
}

/// One measured module, as written to the resume/events file.
fn row(m: &str, c: &Compiled, u: u64, k: u64, start: f64, h: &str) -> String {
    json!({"m": m, "rc": c.rc, "start": start, "seconds": c.seconds, "instr_u": u,
           "instr_k": k, "h": h})
    .to_string()
}

/// A measurement stays valid only while this module's source, the compiler settings and the
/// whole import closure that is elaborated together with it do. The key of a module therefore
/// contains the keys of its direct imports, recursively: changing a dependency invalidates
/// the module even when its own source is untouched. A fix to one file costs that file and its
/// dependents, not the whole checkpoint.
pub(crate) fn module_keys(ws: &Workspace, dag: &Dag) -> Result<BTreeMap<String, String>> {
    fn field(h: &mut blake3::Hasher, bytes: &[u8]) {
        h.update(&(bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    let settings = ws.settings();
    let mut missing: BTreeMap<&str, usize> = dag
        .deps
        .iter()
        .map(|(m, d)| (m.as_str(), d.len()))
        .collect();
    let mut ready: VecDeque<&str> = missing
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(m, _)| *m)
        .collect();
    let mut keys: BTreeMap<String, String> = BTreeMap::new();
    while let Some(m) = ready.pop_front() {
        let key = std::fs::read(ws.source(m)).ok().and_then(|source| {
            let mut h = blake3::Hasher::new();
            field(&mut h, b"source");
            field(&mut h, &source);
            field(&mut h, b"settings");
            field(&mut h, settings.as_bytes());
            for d in &dag.deps[m] {
                let dep = keys.get(d)?;
                field(&mut h, b"import");
                field(&mut h, d.as_bytes());
                field(&mut h, dep.as_bytes());
            }
            Some(h.finalize().to_hex().to_string())
        });
        if let Some(key) = key {
            keys.insert(m.to_string(), key);
        }
        for kid in &dag.kids[m] {
            let n = missing
                .get_mut(kid.as_str())
                .context("module without a missing-import counter")?;
            *n -= 1;
            if *n == 0 {
                ready.push_back(kid);
            }
        }
    }
    Ok(keys)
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

/// Write COSTS.json through a temp file next to it, then rename it into place: a reader never
/// sees a half-written file, and an interrupted write leaves no `.tmp` behind.
fn write_costs(out: &Path, costs: &BTreeMap<String, u64>) -> Result<()> {
    let json = serde_json::to_string_pretty(costs)?;
    let dir = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let mut tmp = tempfile::Builder::new()
        .prefix(".dlake-costs-")
        .suffix(".tmp")
        .tempfile_in(dir)
        .with_context(|| format!("creating a temp file in {}", dir.display()))?;
    let tmp_path = tmp.path().to_path_buf();
    tmp.write_all(format!("{json}\n").as_bytes())
        .with_context(|| format!("writing {}", tmp_path.display()))?;
    tmp.persist(out)
        .with_context(|| format!("renaming {} to {}", tmp_path.display(), out.display()))?;
    Ok(())
}

/// Rows of an earlier run that can be reused for this one: the module is in `dag`, the row
/// recorded a successful compile, and the row's per-module hash still matches the module, its
/// compiler settings and its import closure. Rows written before per-module hashes existed
/// (`h` absent) are reused only when `whole_project_matches` says the file names this same
/// project (the resume journal does; an events file carries no project key).
fn reusable_rows(
    keys: &BTreeMap<String, String>,
    dag: &Dag,
    rows: &[serde_json::Value],
    whole_project_matches: bool,
    source: &Path,
) -> BTreeMap<String, (u64, u64, f64)> {
    let modules: BTreeSet<&str> = dag.modules.iter().map(String::as_str).collect();
    let mut out = BTreeMap::new();
    let mut unproven = 0usize;
    let mut foreign = 0usize;
    for v in rows {
        if v["rc"].as_i64() != Some(0) {
            continue;
        }
        let Some(m) = v["m"].as_str() else {
            continue;
        };
        if !modules.contains(m) {
            foreign += 1;
            continue;
        }
        let fresh = match v["h"].as_str() {
            Some(h) => keys.get(m).is_some_and(|k| k == h),
            // A hash-less row cannot be checked against this module, so it is reusable only
            // when the file itself proves it belongs to this project.
            None => whole_project_matches && v["h"].is_null(),
        };
        if !fresh {
            if v["h"].as_str().is_none() {
                unproven += 1;
            }
            continue;
        }
        let (u, k) = (
            v["instr_u"].as_u64().unwrap_or(0),
            v["instr_k"].as_u64().unwrap_or(0),
        );
        if u + k > 0 {
            out.insert(m.to_string(), (u, k, v["seconds"].as_f64().unwrap_or(0.0)));
        }
    }
    if unproven > 0 {
        eprintln!(
            "costs: ignoring {unproven} row(s) of {} written before per-module hashes existed: \
             their source and settings cannot be checked",
            source.display()
        );
    }
    if foreign > 0 {
        eprintln!(
            "costs: ignoring {foreign} row(s) of {} for modules outside this DAG",
            source.display()
        );
    }
    out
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
    let keys = module_keys(&ws, dag)?;

    // what an earlier, interrupted run already measured
    let mut resumed: BTreeMap<String, (u64, u64, f64)> = BTreeMap::new();
    // A resume journal names the project it was made from in its header; an events file has no
    // header, so without a matching one only rows with a per-module hash can be reused.
    let header_matches = |path: &Path| match (&cfg.resume_key, key_of(path)) {
        (Some(want), Some(have)) => *want == have,
        (None, _) => true,
        _ => false,
    };
    if let Some(path) = &cfg.resume {
        // the global key only warns now: each row is verified against its own module
        let same_inputs = header_matches(path);
        if path.exists() && !same_inputs {
            eprintln!(
                "costs: {} was written for other inputs; keeping the modules whose source, \
                 settings and import closure still match",
                path.display()
            );
        }
        if path.exists() {
            let rows = read_rows(path)?;
            for (m, v) in reusable_rows(&keys, dag, &rows, same_inputs, path) {
                resumed.insert(m, v);
            }
        }
    }
    if let Some(path) = &cfg.resume_from {
        let whole = header_matches(path);
        let rows = read_rows(path)?;
        for (m, v) in reusable_rows(&keys, dag, &rows, whole, path) {
            resumed.entry(m).or_insert(v);
        }
    }

    // a module counts as done only if its build output is still there
    let mut have: BTreeSet<String> = BTreeSet::new();
    // Every resumed module whose olean is still there is present on disk; `have` starts with
    // the same set and only grows when imports close, as in the P2P protocol.
    let mut present: BTreeSet<String> = BTreeSet::new();
    let mut costs: BTreeMap<String, u64> = BTreeMap::new();
    for (m, (u, k, _)) in &resumed {
        let olean = ws
            .build
            .join(format!("lib/lean/{}.olean", m.replace('.', "/")));
        if olean.is_file() {
            have.insert(m.clone());
            present.insert(m.clone());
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
                    let mut record = json!({"m": m, "rc": 0, "seconds": seconds,
                                            "instr_u": u, "instr_k": k});
                    if let Some(h) = keys.get(m) {
                        record["h"] = json!(h);
                    }
                    writeln!(w, "{}", record)?;
                }
            }
            Some(w)
        }
    };

    let tty = std::io::stderr().is_terminal();
    let progress = progress_bar(total, have.len());
    let mut next_line = 500;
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
        let key = keys.get(&m).cloned().unwrap_or_default();
        let line = row(&m, &c, u, k, start, &key);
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
        let done = costs.len();
        progress.set_position(done as u64);
        if !tty && (done >= next_line || done == total) {
            next_line = done + 500;
            progress_line(&progress, done, total);
        }
        ready.extend(arrived(&m, dag, &mut present, &mut have, &mut missing)?);
    }
    progress.finish();
    ensure!(
        costs.len() == total,
        "measured {} of {} modules",
        costs.len(),
        total
    );
    if let Some(out) = &cfg.out {
        write_costs(Path::new(out), &costs)?;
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
    fn the_progress_bar_has_the_length_and_position_it_is_given() {
        let bar = progress_bar(10, 3);
        assert_eq!(bar.length(), Some(10));
        assert_eq!(bar.position(), 3);
    }

    #[test]
    fn rows_ignore_the_header_and_a_truncated_last_line() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("j.jsonl");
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
    }

    #[test]
    fn costs_are_written_to_the_output_path_and_no_temp_file_is_left() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("COSTS.json");
        std::fs::write(&out, "stale").unwrap();
        let costs: BTreeMap<String, u64> = [("A".to_string(), 7), ("B.C".to_string(), 11)]
            .into_iter()
            .collect();
        write_costs(&out, &costs).unwrap();
        let text = std::fs::read_to_string(&out).unwrap();
        assert!(text.ends_with('\n'));
        assert_eq!(
            serde_json::from_str::<BTreeMap<String, u64>>(&text).unwrap(),
            costs
        );
        // the file was renamed into place: the directory holds the result and nothing else
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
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

    /// A workspace with modules P and P.A, for the row-reuse tests.
    fn workspace() -> (tempfile::TempDir, Workspace, Dag) {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("lakefile.toml"),
            "name = \"p\"\n[[lean_lib]]\nname = \"P\"\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("lean-toolchain"),
            "leanprover/lean4:v4.34.0\n",
        )
        .unwrap();
        std::fs::write(d.path().join("P.lean"), "import P.A\n").unwrap();
        std::fs::create_dir_all(d.path().join("P")).unwrap();
        std::fs::write(d.path().join("P/A.lean"), "theorem a : True := trivial\n").unwrap();
        let ws = Workspace::open(d.path(), Path::new("lean")).unwrap();
        let dag = ws.dag(None).unwrap();
        (d, ws, dag)
    }

    fn row(m: &str, u: u64, k: u64, h: Option<String>) -> serde_json::Value {
        let mut v = json!({"m": m, "rc": 0, "instr_u": u, "instr_k": k, "seconds": 0.5});
        if let Some(h) = h {
            v["h"] = json!(h);
        }
        v
    }

    #[test]
    fn a_row_is_reused_only_while_its_module_is_unchanged() {
        let (_d, ws, dag) = workspace();
        let keys = module_keys(&ws, &dag).unwrap();
        let rows = [row("P", 10, 5, keys.get("P").cloned())];
        let got = reusable_rows(&keys, &dag, &rows, false, Path::new("events.jsonl"));
        assert_eq!(got.get("P"), Some(&(10, 5, 0.5)));
        // the same row is stale once the module's source changes
        std::fs::write(ws.source("P"), "import P.A\n-- edited\n").unwrap();
        let keys = module_keys(&ws, &dag).unwrap();
        let got = reusable_rows(&keys, &dag, &rows, false, Path::new("events.jsonl"));
        assert!(got.is_empty());
    }

    #[test]
    fn a_row_is_stale_when_a_transitive_import_changes() {
        let (_d, ws, dag) = workspace();
        let keys = module_keys(&ws, &dag).unwrap();
        let rows = [
            row("P", 10, 5, keys.get("P").cloned()),
            row("P.A", 4, 2, keys.get("P.A").cloned()),
        ];
        assert!(
            reusable_rows(&keys, &dag, &rows, false, Path::new("events.jsonl")).contains_key("P")
        );
        // P's own source and settings do not change, but the module it compiles against does.
        std::fs::write(ws.source("P.A"), "theorem a : True := trivial -- edited\n").unwrap();
        let keys = module_keys(&ws, &dag).unwrap();
        let got = reusable_rows(&keys, &dag, &rows, false, Path::new("events.jsonl"));
        assert!(
            got.is_empty(),
            "both the changed module and its importer are stale"
        );
    }

    #[test]
    fn rows_without_a_hash_need_a_matching_project() {
        let (_d, ws, dag) = workspace();
        let rows = [row("P", 10, 5, None)];
        // an events file carries no project key, so a hash-less row proves nothing
        let keys = module_keys(&ws, &dag).unwrap();
        assert!(reusable_rows(&keys, &dag, &rows, false, Path::new("events.jsonl")).is_empty());
        // the resume journal's header matched this project
        let journal = Path::new("p.dlake.partial.jsonl");
        assert!(reusable_rows(&keys, &dag, &rows, true, journal).contains_key("P"));
    }

    #[test]
    fn rows_for_other_modules_or_failed_compiles_are_ignored() {
        let (_d, ws, dag) = workspace();
        let keys = module_keys(&ws, &dag).unwrap();
        let foreign = [row("P.Z", 10, 5, keys.get("P").cloned())];
        assert!(reusable_rows(&keys, &dag, &foreign, true, Path::new("events.jsonl")).is_empty());
        let mut failed = row("P", 10, 5, keys.get("P").cloned());
        failed["rc"] = json!(1);
        let failed = [failed];
        assert!(reusable_rows(&keys, &dag, &failed, true, Path::new("events.jsonl")).is_empty());
    }
}
