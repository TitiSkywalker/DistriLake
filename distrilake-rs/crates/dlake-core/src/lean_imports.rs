//! Import edges read by Lean's own parser (`Parser.parseHeader` + `headerToImports`), the
//! method Treant uses in `treant/lean/DumpImports.lean`. One process handles a whole batch:
//! the file list goes in on stdin, a JSON object `{path: [module, module]}` comes out, and a file
//! whose header does not parse maps to `null` (the caller still has its scanner for that file).
//!
//! This accepts every header form Lean accepts — `public import` lists continued on the next
//! lines, `module` with a trailing comment, `meta`/`all` modifiers — where a scanner has to be
//! taught each one.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use rayon::prelude::*;

const SCRIPT: &str = r#"import Lean
open Lean Elab System

def directImportsOf (path : FilePath) : IO (Array String) := do
  let src ← IO.FS.readFile path
  let ctx := Parser.mkInputContext src path.toString
  let (stx, _, _) ← Parser.parseHeader ctx
  return ((headerToImports stx).map (fun i => i.module.toString))
    |>.filter (fun s => s != "Init" && !s.startsWith "Init.")

def main (_args : List String) : IO Unit := do
  let input ← (← IO.getStdin).readToEnd
  let files := (input.splitOn "\n").filter (fun l => l != "")
  let mut fields : Array (String × Json) := #[]
  for f in files do
    let j ← try
      let imps ← directImportsOf f
      pure (Json.arr (imps.map Json.str))
    catch _ =>
      pure Json.null
    fields := fields.push (f, j)
  IO.println (Json.mkObj fields.toList).compress
"#;

/// How many `lean --run` processes: one per ~2000 files, capped by the machine and at 32.
fn workers_for(n: usize) -> usize {
    let cpus = std::thread::available_parallelism()
        .map(|c| c.get())
        .unwrap_or(1);
    cpus.min(32).min(n.div_ceil(2000)).max(1)
}

/// The direct imports of each file, by project-relative path as given in `files`.
/// A file whose header does not parse is absent from the result. Files are split over several
/// `lean --run` processes (each compiles the script once), which is what makes a 200k-module
/// project take seconds rather than minutes.
pub fn imports(
    lean: &Path,
    root: &Path,
    files: &[String],
) -> Result<BTreeMap<String, Vec<String>>> {
    if files.is_empty() {
        return Ok(BTreeMap::new());
    }
    let workers = workers_for(files.len());
    if workers == 1 {
        return batch(lean, root, files);
    }
    let per = files.len().div_ceil(workers);
    let parts: Vec<&[String]> = files.chunks(per).collect();
    // the pool is sized like the thread count this used to spawn, so the number of `lean`
    // processes stays bounded; rayon only replaces the spawn-and-join bookkeeping
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build()
        .context("creating the import parser pool")?;
    let results: Vec<Result<BTreeMap<String, Vec<String>>>> = pool.install(|| {
        parts
            .par_iter()
            .map(|part| batch(lean, root, part))
            .collect()
    });
    let mut out = BTreeMap::new();
    for r in results {
        out.extend(r?);
    }
    Ok(out)
}

fn batch(lean: &Path, root: &Path, files: &[String]) -> Result<BTreeMap<String, Vec<String>>> {
    // a unique directory per batch, removed by Drop on every path out of here, errors included
    let dir = tempfile::Builder::new()
        .prefix("dl-imports-")
        .tempdir()
        .context("creating a temp dir for the import parser")?;
    let script = dir.path().join("DumpImports.lean");
    std::fs::write(&script, SCRIPT).with_context(|| format!("writing {}", script.display()))?;
    let run = || -> Result<std::process::Output> {
        let mut child = Command::new(lean)
            .arg("--run")
            .arg(&script)
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .with_context(|| format!("running {} --run DumpImports.lean", lean.display()))?;
        {
            let mut stdin = child
                .stdin
                .take()
                .context("the import parser has no stdin")?;
            for f in files {
                writeln!(stdin, "{f}")?;
            }
        }
        Ok(child.wait_with_output()?)
    };
    let out = run()?;
    if !out.status.success() {
        bail!(
            "the Lean import parser failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("the Lean import parser wrote no JSON")?;
    let obj = v
        .as_object()
        .context("the Lean import parser wrote something other than an object")?;
    let mut out = BTreeMap::new();
    for (path, v) in obj {
        if let Some(list) = v.as_array() {
            out.insert(
                path.clone(),
                list.iter()
                    .filter_map(|x| x.as_str().map(str::to_string))
                    .collect(),
            );
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{batch, imports};
    use std::path::Path;

    /// The temp-dir check and the parallel-batch test must not observe each other's
    /// `dl-imports-*` directories, so they take turns.
    static TEMP_DIRS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// The `dl-imports-*` entries of the system temp dir, to check that none is left behind.
    fn import_dirs() -> Vec<std::ffi::OsString> {
        let mut names: Vec<_> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name())
            .filter(|n| n.to_string_lossy().starts_with("dl-imports-"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn no_files_spawns_nothing() {
        let out = imports(Path::new("/nonexistent/lean"), Path::new("."), &[]).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn a_failed_batch_removes_its_temp_dir() {
        let _temp = TEMP_DIRS.lock().unwrap();
        let before = import_dirs();
        let files = vec!["A.lean".to_string()];
        let err = batch(Path::new("/nonexistent/lean"), Path::new("."), &files).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("running /nonexistent/lean --run DumpImports.lean"),
            "{msg}"
        );
        assert_eq!(import_dirs(), before, "the batch left a temp dir behind");
    }

    /// More files than one batch holds take the rayon path; a fake `lean` keeps it cheap.
    #[cfg(unix)]
    #[test]
    fn many_files_are_split_over_parallel_batches() {
        use std::os::unix::fs::PermissionsExt;
        let _temp = TEMP_DIRS.lock().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("lean");
        std::fs::write(&fake, "#!/bin/sh\ncat >/dev/null\nprintf '{}'\n").unwrap();
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let files: Vec<String> = (0..2001).map(|i| format!("M{i}.lean")).collect();
        let out = imports(&fake, dir.path(), &files).unwrap();
        assert!(out.is_empty());
    }
}
