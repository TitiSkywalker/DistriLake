//! The module DAG G = (V, E), read from each file's `import` header (no build needed).
//!
//! An edge (u, v) means v imports u. Only modules of the project's own libraries are
//! vertices; imports of dependencies (Mathlib, ...) are prebuilt on every node.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{bail, Context, Result};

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
    for line in src.lines() {
        let s = line.trim();
        if depth > 0 || s.starts_with("/-") {
            depth += s.matches("/-").count() as i32 - s.matches("-/").count() as i32;
            continue;
        }
        if s.is_empty() || s.starts_with("--") || s == "module" || s.starts_with("prelude") {
            continue;
        }
        let mut words = s.split_whitespace().peekable();
        while matches!(words.peek(), Some(&("public" | "private" | "meta"))) {
            words.next();
        }
        if words.next() != Some("import") {
            break;
        }
        let mut name = words.next();
        if name == Some("all") {
            name = words.next();
        }
        if let Some(n) = name {
            out.push(n.to_string());
        }
    }
    out
}

impl Dag {
    /// Modules = `<lib>.lean` and every `.lean` under `<lib>/`, for each library.
    pub fn from_sources(root: &Path, libs: &[String]) -> Result<Dag> {
        let mut files = BTreeMap::new();
        for lib in libs {
            let top = root.join(format!("{lib}.lean"));
            if top.exists() {
                files.insert(lib.clone(), top);
            }
            let dir = root.join(lib);
            if dir.is_dir() {
                walk(&dir, &mut |p| {
                    if p.extension().is_some_and(|e| e == "lean") {
                        let rel = p.strip_prefix(root).unwrap().with_extension("");
                        let name = rel.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join(".");
                        files.insert(name, p.to_path_buf());
                    }
                })?;
            }
        }
        if files.is_empty() {
            bail!("no modules found for libraries {libs:?} under {}", root.display());
        }
        let mut deps = BTreeMap::new();
        for (m, p) in &files {
            let src = std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))?;
            let ds: BTreeSet<String> = header_imports(&src).into_iter().filter(|d| files.contains_key(d)).collect();
            deps.insert(m.clone(), ds.into_iter().collect());
        }
        Dag::new(deps)
    }

    pub fn new(deps: BTreeMap<String, Vec<String>>) -> Result<Dag> {
        let mut kids: BTreeMap<String, Vec<String>> = deps.keys().map(|m| (m.clone(), vec![])).collect();
        for (m, ds) in &deps {
            for d in ds {
                kids.get_mut(d).with_context(|| format!("{m} imports unknown module {d}"))?.push(m.clone());
            }
        }
        let dag = Dag { modules: deps.keys().cloned().collect(), deps, kids };
        dag.check_acyclic()?;
        Ok(dag)
    }

    fn check_acyclic(&self) -> Result<()> {
        let mut left: BTreeMap<&str, usize> = self.deps.iter().map(|(m, d)| (m.as_str(), d.len())).collect();
        let mut stack: Vec<&str> = left.iter().filter(|(_, n)| **n == 0).map(|(m, _)| *m).collect();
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

fn walk(dir: &Path, f: &mut impl FnMut(&Path)) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let p = e?.path();
        if p.is_dir() {
            walk(&p, f)?;
        } else {
            f(&p);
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
    fn cycle_is_rejected() {
        let mut deps = BTreeMap::new();
        deps.insert("A".to_string(), vec!["B".to_string()]);
        deps.insert("B".to_string(), vec!["A".to_string()]);
        assert!(Dag::new(deps).is_err());
    }
}
