//! Import edges read by Lean's own parser (`Parser.parseHeader` + `headerToImports`), the
//! method Treant uses in `treant/lean/DumpImports.lean`. One process handles a whole batch:
//! the file list goes in on stdin, a JSON object `{path: [module, ...]}` comes out, and a file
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

/// The direct imports of each file, by project-relative path as given in `files`.
/// A file whose header does not parse is absent from the result.
pub fn imports(
    lean: &Path,
    root: &Path,
    files: &[String],
) -> Result<BTreeMap<String, Vec<String>>> {
    let dir = std::env::temp_dir().join(format!("dl-imports-{}", std::process::id()));
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let script = dir.join("DumpImports.lean");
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
    let out = run();
    let _ = std::fs::remove_dir_all(&dir);
    let out = out?;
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
