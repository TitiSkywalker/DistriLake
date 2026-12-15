//! The module DAG G = (V, E), an input of the system (`--dag DAG.json`).
//!
//! An edge (u, v) means v imports u. Only modules of the project's own libraries are
//! vertices; imports from dependency packages such as Mathlib are prebuilt on every node.
//!
//! DAG.json maps every module to its imports: `{"A.B": ["A.C"], "A.C": []}`; the form
//! `{"A.B": {"deps": ["A.C"]}}` (other keys ignored) is accepted too. `distrilake dag`
//! writes this file from the sources' `import` headers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use walkdir::WalkDir;

pub struct Dag {
    pub modules: Vec<String>,
    /// imports of each module, restricted to project modules
    pub deps: BTreeMap<String, Vec<String>>,
    /// modules importing each module
    pub kids: BTreeMap<String, Vec<String>>,
}

/// Header imports: the `import` lines before the first other command.
fn header_imports(src: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32; // nested /- -/ comments
    let mut pending = false; // an `import` whose names continue on the next lines
    for line in src.lines() {
        let s = line.trim();
        if depth > 0 || s.starts_with("/-") {
            depth += s.matches("/-").count() as i32 - s.matches("-/").count() as i32;
            continue;
        }
        // `module  -- comment`, `prelude`, blank and comment lines are not commands
        let first = s.split_whitespace().next().unwrap_or("");
        if s.is_empty() || s.starts_with("--") || first == "module" || first == "prelude" {
            continue;
        }
        let mut words = s.split_whitespace().peekable();
        while matches!(words.peek(), Some(&("public" | "private" | "meta"))) {
            words.next();
        }
        if words.next() != Some("import") {
            // a multi-line import list: `public import` then the names on following lines
            if pending && is_module_name(s) {
                out.push(s.to_string());
                continue;
            }
            break;
        }
        let mut name = words.next();
        if name == Some("all") {
            name = words.next();
        }
        match name {
            Some(n) => {
                out.push(n.to_string());
                pending = false;
            }
            None => pending = true,
        }
    }
    out
}

/// A bare qualified module name, as the continuation lines of an `import` block.
fn is_module_name(s: &str) -> bool {
    !s.is_empty()
        && !s.chars().any(char::is_whitespace)
        && s.chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '«')
        && s.chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '.' | '_' | '\'' | '«' | '»'))
}

impl Dag {
    /// Read DAG.json (see the module doc) and check that it is a DAG over `modules` whose
    /// sources exist under `root`.
    pub fn load(path: &Path, root: &Path) -> Result<Dag> {
        let text =
            std::fs::read(path).with_context(|| format!("reading DAG {}", path.display()))?;
        let v: serde_json::Value = serde_json::from_slice(&text)
            .with_context(|| format!("{}: not JSON", path.display()))?;
        let obj = v.as_object().with_context(|| {
            format!(
                "{}: must be an object {{module: [imports]}}",
                path.display()
            )
        })?;
        let mut deps = BTreeMap::new();
        for (m, d) in obj {
            let list = match d {
                serde_json::Value::Object(o) => o.get("deps").unwrap_or(&serde_json::Value::Null),
                other => other,
            };
            let list = list
                .as_array()
                .with_context(|| format!("{}: imports of {m} must be a list", path.display()))?;
            let mut ds = BTreeSet::new();
            for x in list {
                let x = x.as_str().with_context(|| {
                    format!("{}: import of {m} is not a string", path.display())
                })?;
                ensure!(x != m, "{}: {m} imports itself", path.display());
                ds.insert(x.to_string());
            }
            deps.insert(m.clone(), ds.into_iter().collect());
        }
        ensure!(!deps.is_empty(), "{}: no modules", path.display());
        let dag = Dag::new(deps)?;
        for m in &dag.modules {
            let src = root.join(format!("{}.lean", m.replace('.', "/")));
            ensure!(
                src.is_file(),
                "{m} is in the DAG but {} is missing",
                src.display()
            );
        }
        Ok(dag)
    }

    /// The DAG as canonical JSON (sorted modules, sorted imports).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::Value::Object(
            self.deps
                .iter()
                .map(|(m, d)| (m.clone(), serde_json::json!(d)))
                .collect(),
        )
    }

    /// Fingerprint of G: every node must use the same DAG (checked in the hello).
    pub fn fingerprint(&self) -> String {
        fingerprint(self.to_json().to_string().as_bytes())
    }

    /// Modules = `<lib>.lean` and every `.lean` under `<lib>/` (dots are path separators), per
    /// library. With `lean`, the edges come from Lean's own parser (`lean_imports`); without it,
    /// or for a file the parser rejects, from the header scanner below.
    pub fn from_sources(root: &Path, libs: &[String], lean: Option<&Path>) -> Result<Dag> {
        let mut files = BTreeMap::new();
        for lib in libs {
            // a library is a module path: Certificates.Data.X lives in Certificates/Data/X/
            let path = lib.replace('.', "/");
            let top = root.join(format!("{path}.lean"));
            if top.exists() {
                files.insert(lib.clone(), top);
            }
            let dir = root.join(&path);
            if dir.is_dir() {
                walk(&dir, &mut |p| {
                    if p.extension().is_some_and(|e| e == "lean") {
                        let rel = p.strip_prefix(root).unwrap().with_extension("");
                        let name = rel
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy())
                            .collect::<Vec<_>>()
                            .join(".");
                        files.insert(name, p.to_path_buf());
                    }
                })?;
            }
        }
        if files.is_empty() {
            bail!(
                "no modules found for libraries {libs:?} under {}",
                root.display()
            );
        }
        let rel_of = |p: &Path| -> String {
            p.strip_prefix(root)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
        };
        let mut parsed: Option<BTreeMap<String, Vec<String>>> = None;
        if let Some(lean) = lean {
            let rels: Vec<String> = files.values().map(|p| rel_of(p)).collect();
            match crate::lean_imports::imports(lean, root, &rels) {
                Ok(map) => parsed = Some(map),
                Err(e) => eprintln!(
                    "dag: the Lean import parser failed ({e:#}); scanning headers instead"
                ),
            }
        }
        let mut deps = BTreeMap::new();
        for (m, p) in &files {
            let ds: BTreeSet<String> = match parsed.as_ref().and_then(|map| map.get(&rel_of(p))) {
                Some(list) => list
                    .iter()
                    .filter(|d| files.contains_key(*d))
                    .cloned()
                    .collect(),
                None => {
                    let src = std::fs::read_to_string(p)
                        .with_context(|| format!("reading {}", p.display()))?;
                    header_imports(&src)
                        .into_iter()
                        .filter(|d| files.contains_key(d))
                        .collect()
                }
            };
            deps.insert(m.clone(), ds.into_iter().collect());
        }
        Dag::new(deps)
    }

    pub fn new(deps: BTreeMap<String, Vec<String>>) -> Result<Dag> {
        let mut kids: BTreeMap<String, Vec<String>> =
            deps.keys().map(|m| (m.clone(), vec![])).collect();
        for (m, ds) in &deps {
            for d in ds {
                kids.get_mut(d)
                    .with_context(|| format!("{m} imports unknown module {d}"))?
                    .push(m.clone());
            }
        }
        let dag = Dag {
            modules: deps.keys().cloned().collect(),
            deps,
            kids,
        };
        dag.check_acyclic()?;
        Ok(dag)
    }

    fn check_acyclic(&self) -> Result<()> {
        let mut left: BTreeMap<&str, usize> = self
            .deps
            .iter()
            .map(|(m, d)| (m.as_str(), d.len()))
            .collect();
        let mut stack: Vec<&str> = left
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(m, _)| *m)
            .collect();
        let mut seen = 0;
        while let Some(m) = stack.pop() {
            seen += 1;
            for k in &self.kids[m] {
                let n = left.get_mut(k.as_str()).unwrap();
                *n -= 1;
                if *n == 0 {
                    stack.push(k);
                }
            }
        }
        if seen != self.modules.len() {
            bail!("import graph has a cycle");
        }
        Ok(())
    }
}

/// blake3, hex: a stable fingerprint to catch mismatched inputs.
pub fn fingerprint(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Every regular file under `dir`, recursively. Symlinks, directories and other special files
/// are not yielded; callers do not rely on the order. Errors carry the path walkdir tried.
fn walk(dir: &Path, f: &mut impl FnMut(&Path)) -> Result<()> {
    for entry in WalkDir::new(dir).sort_by_file_name() {
        let entry = entry?;
        if entry.file_type().is_file() {
            f(entry.path());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_stops_at_first_command() {
        let src = "/- doc\n -/\nmodule\n\npublic import A.B\nimport all C\n-- c\nimport D\nopen X\nimport E\n";
        assert_eq!(header_imports(src), vec!["A.B", "C", "D"]);
    }

    #[test]
    fn load_accepts_both_forms_and_checks_sources() {
        let d = std::env::temp_dir().join(format!("dl-dag-{}", std::process::id()));
        std::fs::create_dir_all(d.join("P")).unwrap();
        std::fs::write(d.join("P.lean"), "import P.A\n").unwrap();
        std::fs::write(d.join("P/A.lean"), "").unwrap();
        let flat = d.join("flat.json");
        std::fs::write(&flat, r#"{"P": ["P.A"], "P.A": []}"#).unwrap();
        let nested = d.join("nested.json");
        std::fs::write(
            &nested,
            r#"{"P": {"deps": ["P.A"], "seconds": 1}, "P.A": {"deps": []}}"#,
        )
        .unwrap();
        let a = Dag::load(&flat, &d).unwrap();
        let b = Dag::load(&nested, &d).unwrap();
        assert_eq!(a.fingerprint(), b.fingerprint());
        assert_eq!(a.deps["P"], vec!["P.A"]);
        let unknown = d.join("unknown.json");
        std::fs::write(&unknown, r#"{"P": ["Q"]}"#).unwrap();
        assert!(Dag::load(&unknown, &d).is_err());
        let nosrc = d.join("nosrc.json");
        std::fs::write(&nosrc, r#"{"P.Z": []}"#).unwrap();
        assert!(Dag::load(&nosrc, &d).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn module_keyword_with_a_trailing_comment() {
        let src = "module  -- shake: keep-all --deprecated_module: ignore\n\n\
                   public import A.B\n\nnamespace X\n";
        assert_eq!(header_imports(src), vec!["A.B"]);
    }

    #[test]
    fn multi_line_imports() {
        let src = "module\n\npublic import\n  A.B.C\n  A.D\npublic import E.F\nopen X\n";
        assert_eq!(header_imports(src), vec!["A.B.C", "A.D", "E.F"]);
    }

    #[test]
    fn cycle_is_rejected() {
        let mut deps = BTreeMap::new();
        deps.insert("A".to_string(), vec!["B".to_string()]);
        deps.insert("B".to_string(), vec!["A".to_string()]);
        assert!(Dag::new(deps).is_err());
    }
}

#[cfg(test)]
mod walk_tests {
    use crate::dag::{fingerprint, Dag};

    #[test]
    fn fingerprint_is_blake3_hex() {
        assert_eq!(
            fingerprint(b"abc"),
            blake3::hash(b"abc").to_hex().to_string()
        );
        assert_eq!(fingerprint(b"").len(), 64);
        assert_ne!(fingerprint(b"a"), fingerprint(b"b"));
    }

    #[test]
    fn every_regular_lean_file_is_a_module_at_any_depth() {
        let d = std::env::temp_dir().join(format!("dl-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("P/Sub/Deep")).unwrap();
        std::fs::create_dir_all(d.join("P/.lake")).unwrap();
        std::fs::create_dir_all(d.join("P/.git")).unwrap();
        std::fs::write(d.join("P.lean"), "").unwrap();
        std::fs::write(d.join("P/A.lean"), "").unwrap();
        std::fs::write(d.join("P/Sub/B.lean"), "").unwrap();
        std::fs::write(d.join("P/Sub/Deep/C.lean"), "").unwrap();
        // the DAG walker does not skip work directories: they are just nested modules here
        std::fs::write(d.join("P/.lake/Gen.lean"), "").unwrap();
        std::fs::write(d.join("P/.git/Hook.lean"), "").unwrap();
        std::fs::write(d.join("P/notes.txt"), "").unwrap();
        // only regular files are modules
        #[cfg(unix)]
        std::os::unix::fs::symlink(d.join("P/A.lean"), d.join("P/Link.lean")).unwrap();
        let dag = Dag::from_sources(&d, &["P".to_string()], None).unwrap();
        assert_eq!(
            dag.modules,
            vec![
                "P",
                "P..git.Hook",
                "P..lake.Gen",
                "P.A",
                "P.Sub.B",
                "P.Sub.Deep.C",
            ]
        );
        // the same tree fingerprints the same way twice
        let again = Dag::from_sources(&d, &["P".to_string()], None).unwrap();
        assert_eq!(dag.fingerprint(), again.fingerprint());
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod lib_path_tests {
    use crate::dag::Dag;

    #[test]
    fn dotted_library_names_map_to_directories() {
        let d = std::env::temp_dir().join(format!("dl-dagname-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Certificates/Data/X/Nested")).unwrap();
        std::fs::write(
            d.join("Certificates/Data/X.lean"),
            "import Certificates.Data.X.A",
        )
        .unwrap();
        std::fs::write(d.join("Certificates/Data/X/A.lean"), "").unwrap();
        std::fs::write(d.join("Certificates/Data/X/Nested/B.lean"), "").unwrap();
        let dag = Dag::from_sources(&d, &["Certificates.Data.X".to_string()], None).unwrap();
        assert_eq!(
            dag.modules,
            vec![
                "Certificates.Data.X".to_string(),
                "Certificates.Data.X.A".to_string(),
                "Certificates.Data.X.Nested.B".to_string(),
            ]
        );
        assert_eq!(
            dag.deps["Certificates.Data.X"],
            vec!["Certificates.Data.X.A"]
        );
        std::fs::remove_dir_all(&d).unwrap();
    }
}
