//! The module DAG G = (V, E), an input of the system (`--dag DAG.json`).
//!
//! An edge (u, v) means v imports u. The vertices are the modules Lake would build: the target
//! libraries' roots/globs (see `Workspace::dag` and `Dag::from_sources`) and their project-local
//! import closure. Imports from dependency packages such as Mathlib are prebuilt on every node.
//!
//! DAG.json maps every module to its imports: `{"A.B": ["A.C"], "A.C": []}`; the form
//! `{"A.B": {"deps": ["A.C"]}}` (other keys ignored) is accepted too. `distrilake dag`
//! writes this file from the sources' `import` headers.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use walkdir::WalkDir;

use crate::workspace::{glob_matches, LeanLib};

#[derive(Clone)]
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

    /// The modules Lake would build: each target library's globs as Lake resolves them (the
    /// library's roots when no globs are written, the library name when no roots are either),
    /// closed under project-local imports. `src_root` is the source root (`srcDir`), and
    /// `default_targets` names the libraries to build (`None` builds every library). With
    /// `lean`, the edges come from Lean's own parser (`lean_imports`); without it, or for a file
    /// the parser rejects, from the header scanner below. Quoting Lake: unimported files of a
    /// library directory are not selected by a single-module glob.
    pub fn from_sources(
        src_root: &Path,
        libs: &[LeanLib],
        default_targets: Option<&[String]>,
        lean: Option<&Path>,
    ) -> Result<Dag> {
        // Every project module is a .lean file under the source root; the file path relative to
        // the root is its module name. Build output and VCS metadata are not sources.
        let mut files: BTreeMap<String, PathBuf> = BTreeMap::new();
        walk(src_root, &mut |p| {
            if p.extension().is_some_and(|e| e == "lean") {
                let rel = p
                    .strip_prefix(src_root)
                    .expect("walk only yields paths under the source root");
                let name = rel
                    .with_extension("")
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(".");
                files.insert(name, p.to_path_buf());
            }
        })?;
        if files.is_empty() {
            bail!("no Lean sources under {}", src_root.display());
        }

        // Which libraries a bare build compiles: defaultTargets, or every library.
        let selected: Vec<&LeanLib> = match default_targets {
            None => libs.iter().collect(),
            Some(targets) => {
                let selected: Vec<&LeanLib> = libs
                    .iter()
                    .filter(|lib| targets.iter().any(|t| t == &lib.name))
                    .collect();
                ensure!(
                    !selected.is_empty(),
                    "defaultTargets {targets:?} names no lean_lib in this lakefile"
                );
                selected
            }
        };

        // The modules of the selected libraries: the union of their globs.
        let mut initial: BTreeSet<String> = BTreeSet::new();
        for lib in &selected {
            for glob in lib.effective_globs() {
                for module in files.keys() {
                    if glob_matches(&glob, module) {
                        initial.insert(module.clone());
                    }
                }
            }
        }
        if initial.is_empty() {
            bail!(
                "no modules match the roots/globs of libraries {:?} under {}",
                selected.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
                src_root.display()
            );
        }

        let rel_of = |p: &Path| -> String {
            p.strip_prefix(src_root)
                .unwrap_or(p)
                .to_string_lossy()
                .into_owned()
        };
        let mut parsed: Option<BTreeMap<String, Vec<String>>> = None;
        if let Some(lean) = lean {
            let rels: Vec<String> = files.values().map(|p| rel_of(p)).collect();
            match crate::lean_imports::imports(lean, src_root, &rels) {
                Ok(map) => parsed = Some(map),
                Err(e) => eprintln!(
                    "dag: the Lean import parser failed ({e:#}); scanning headers instead"
                ),
            }
        }
        // Direct project-local imports of every project module.
        let mut imports: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (m, p) in &files {
            let list: Vec<String> = match parsed.as_ref().and_then(|map| map.get(&rel_of(p))) {
                Some(list) => list.clone(),
                None => {
                    let src = std::fs::read_to_string(p)
                        .with_context(|| format!("reading {}", p.display()))?;
                    header_imports(&src)
                }
            };
            imports.insert(
                m.clone(),
                list.into_iter().filter(|d| files.contains_key(d)).collect(),
            );
        }

        // Follow imports from the selected modules; project modules reachable this way are part
        // of the build even when no glob names them (e.g. an import from another library).
        let mut keep = initial;
        let mut stack: Vec<String> = keep.iter().cloned().collect();
        while let Some(m) = stack.pop() {
            for d in imports.get(&m).into_iter().flatten() {
                if keep.insert(d.clone()) {
                    stack.push(d.clone());
                }
            }
        }
        let mut deps = BTreeMap::new();
        for m in &keep {
            let ds: BTreeSet<String> = imports
                .get(m)
                .into_iter()
                .flatten()
                .filter(|d| keep.contains(*d))
                .cloned()
                .collect();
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

/// Every regular file under `dir`, recursively, skipping `.lake` and `.git` (build output and
/// VCS metadata are not project sources). Symlinks, directories and other special files are not
/// yielded; callers do not rely on the order. Errors carry the path walkdir tried.
fn walk(dir: &Path, f: &mut impl FnMut(&Path)) -> Result<()> {
    let entries = WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let skip = matches!(e.file_name().to_str(), Some(".lake") | Some(".git"));
            !(e.depth() > 0 && e.file_type().is_dir() && skip)
        });
    for entry in entries {
        let entry = entry.with_context(|| format!("walking {}", dir.display()))?;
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
    use crate::workspace::LeanLib;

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
    fn every_source_depth_is_walked_and_work_dirs_are_skipped() {
        let d = std::env::temp_dir().join(format!("dl-walk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("P/Sub/Deep")).unwrap();
        std::fs::create_dir_all(d.join("P/.lake")).unwrap();
        std::fs::create_dir_all(d.join("P/.git")).unwrap();
        std::fs::write(d.join("P.lean"), "").unwrap();
        std::fs::write(d.join("P/A.lean"), "").unwrap();
        std::fs::write(d.join("P/Sub/B.lean"), "").unwrap();
        std::fs::write(d.join("P/Sub/Deep/C.lean"), "").unwrap();
        // build output and VCS metadata are not project sources
        std::fs::write(d.join("P/.lake/Gen.lean"), "").unwrap();
        std::fs::write(d.join("P/.git/Hook.lean"), "").unwrap();
        std::fs::write(d.join("P/notes.txt"), "").unwrap();
        // only regular files are modules
        #[cfg(unix)]
        std::os::unix::fs::symlink(d.join("P/A.lean"), d.join("P/Link.lean")).unwrap();
        let libs = [LeanLib {
            name: "P".into(),
            roots: vec![],
            globs: vec!["P.*".into()],
            options: vec![],
        }];
        let dag = Dag::from_sources(&d, &libs, None, None).unwrap();
        assert_eq!(dag.modules, vec!["P", "P.A", "P.Sub.B", "P.Sub.Deep.C"]);
        // the same tree fingerprints the same way twice
        let again = Dag::from_sources(&d, &libs, None, None).unwrap();
        assert_eq!(dag.fingerprint(), again.fingerprint());
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod lib_path_tests {
    use crate::dag::Dag;
    use crate::workspace::LeanLib;

    #[test]
    fn dotted_library_names_map_to_directories() {
        let d = std::env::temp_dir().join(format!("dl-dagname-{}", std::process::id()));
        std::fs::create_dir_all(d.join("Certificates/Data/X/Nested")).unwrap();
        std::fs::write(
            d.join("Certificates/Data/X.lean"),
            "import Certificates.Data.X.A",
        )
        .unwrap();
        std::fs::write(
            d.join("Certificates/Data/X/A.lean"),
            "import Certificates.Data.X.Nested.B\n",
        )
        .unwrap();
        std::fs::write(d.join("Certificates/Data/X/Nested/B.lean"), "").unwrap();
        let libs = [LeanLib {
            name: "Certificates.Data.X".into(),
            roots: vec![],
            globs: vec![],
            options: vec![],
        }];
        let dag = Dag::from_sources(&d, &libs, None, None).unwrap();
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

#[cfg(test)]
mod selection_tests {
    use super::*;
    use crate::workspace::LeanLib;

    fn lib(name: &str, roots: &[&str], globs: &[&str]) -> LeanLib {
        LeanLib {
            name: name.to_string(),
            roots: roots.iter().map(|s| s.to_string()).collect(),
            globs: globs.iter().map(|s| s.to_string()).collect(),
            options: vec![],
        }
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for (path, src) in files {
            let p = d.path().join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, src).unwrap();
        }
        d
    }

    #[test]
    fn roots_are_selected_and_their_imports_followed() {
        let d = project(&[
            ("PublicTheory.lean", "import Helper\n"),
            ("ChallengeSpec.lean", ""),
            ("Helper.lean", "import Helper.Deep\n"),
            ("Helper/Deep.lean", ""),
            ("Unused.lean", ""),
        ]);
        let libs = [lib("WilsonPublic", &["PublicTheory", "ChallengeSpec"], &[])];
        let dag = Dag::from_sources(d.path(), &libs, None, None).unwrap();
        assert_eq!(
            dag.modules,
            names(&["ChallengeSpec", "Helper", "Helper.Deep", "PublicTheory"])
        );
    }

    #[test]
    fn an_unimported_file_of_a_library_is_not_in_the_dag() {
        let d = project(&[
            ("P.lean", "import P.Used\n"),
            ("P/Used.lean", ""),
            ("P/Unused.lean", ""),
        ]);
        let libs = [lib("P", &[], &[])];
        let dag = Dag::from_sources(d.path(), &libs, None, None).unwrap();
        assert_eq!(dag.modules, names(&["P", "P.Used"]));
    }

    #[test]
    fn globs_follow_lake() {
        let d = project(&[
            ("X.lean", ""),
            ("X/A.lean", ""),
            ("X/Sub/B.lean", ""),
            ("Y.lean", ""),
        ]);
        let all = [lib("L", &[], &["X.*"])];
        let dag = Dag::from_sources(d.path(), &all, None, None).unwrap();
        assert_eq!(dag.modules, names(&["X", "X.A", "X.Sub.B"]));
        let proper = [lib("L", &[], &["X.+"])];
        let dag = Dag::from_sources(d.path(), &proper, None, None).unwrap();
        assert_eq!(dag.modules, names(&["X.A", "X.Sub.B"]));
    }

    #[test]
    fn default_targets_select_the_libraries() {
        let d = project(&[("A.lean", "import C\n"), ("B.lean", ""), ("C.lean", "")]);
        let libs = [lib("A", &[], &[]), lib("B", &[], &[]), lib("C", &[], &[])];
        let targets = ["A".to_string()];
        let dag = Dag::from_sources(d.path(), &libs, Some(&targets), None).unwrap();
        assert_eq!(dag.modules, names(&["A", "C"]));
        let dag = Dag::from_sources(d.path(), &libs, None, None).unwrap();
        assert_eq!(dag.modules, names(&["A", "B", "C"]));
        let missing = ["Z".to_string()];
        assert!(Dag::from_sources(d.path(), &libs, Some(&missing), None).is_err());
    }
}
