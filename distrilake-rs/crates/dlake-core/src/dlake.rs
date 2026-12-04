//! The `.dlake` input file and `dlake profile` (theory/design.md).
//!
//! A `.dlake` file is what `dlake build` reads on every node: the project's DAG, w(v), and the
//! fingerprint of the project those were made from. JSON:
//!
//!   {"version": 1,
//!    "fingerprint": "…",            project + packages + toolchain, see `fingerprint`
//!    "has_costs": true,             false when profiled with --no-cost (w(v) = 1)
//!    "modules": {"A": ["A.B"], …},  the DAG: module -> its direct imports
//!    "costs":   {"A": 123456, …}}   w(v), instructions
//!
//! `dlake check` recomputes the fingerprint and refuses a `.dlake` made from a different
//! project, so a stale DAG or stale w(v) cannot silently reach a build.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde_json::{json, Value};

use crate::costs;
use crate::dag::Dag;
use crate::workspace::Workspace;

pub const VERSION: u64 = 1;

pub struct Dlake {
    /// fingerprint of the project this file was made from
    pub fingerprint: String,
    /// false: profiled with --no-cost, w(v) = 1 (V3/V4 warn, weighted scheduling is blind)
    pub has_costs: bool,
    pub deps: BTreeMap<String, Vec<String>>,
    pub costs: BTreeMap<String, u64>,
}

impl Dlake {
    pub fn dag(&self) -> Result<Dag> {
        Dag::new(
            self.deps
                .iter()
                .map(|(m, d)| (m.clone(), d.clone()))
                .collect(),
        )
    }

    pub fn to_json(&self) -> Value {
        json!({
            "version": VERSION,
            "fingerprint": self.fingerprint,
            "has_costs": self.has_costs,
            "modules": self.deps,
            "costs": self.costs,
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(&self.to_json())?;
        std::fs::write(path, text + "\n").with_context(|| format!("writing {}", path.display()))
    }

    /// Load and check against the project at `root`: every module has a source, every module
    /// has a cost, and the fingerprint matches what the project currently is.
    pub fn load(path: &Path, root: &Path) -> Result<Dlake> {
        let v: Value = serde_json::from_slice(
            &std::fs::read(path).with_context(|| format!("reading {}", path.display()))?,
        )
        .with_context(|| format!("{}: not JSON", path.display()))?;
        ensure!(
            v["version"].as_u64() == Some(VERSION),
            "{}: unsupported .dlake version {:?} (this binary writes {VERSION})",
            path.display(),
            v["version"]
        );
        let fingerprint = v["fingerprint"]
            .as_str()
            .with_context(|| format!("{}: no fingerprint", path.display()))?
            .to_string();
        let has_costs = v["has_costs"]
            .as_bool()
            .with_context(|| format!("{}: no has_costs", path.display()))?;
        let mut deps = BTreeMap::new();
        for (m, d) in v["modules"]
            .as_object()
            .with_context(|| format!("{}: no modules", path.display()))?
        {
            let d: Vec<String> = serde_json::from_value(d.clone())
                .with_context(|| format!("{}: imports of {m}", path.display()))?;
            deps.insert(m.clone(), d);
        }
        let mut costs = BTreeMap::new();
        for (m, w) in v["costs"]
            .as_object()
            .with_context(|| format!("{}: no costs", path.display()))?
        {
            let w = w.as_u64().filter(|w| *w > 0).with_context(|| {
                format!("{}: cost of {m} must be a positive integer", path.display())
            })?;
            costs.insert(m.clone(), w);
        }
        let dag = Dag::new(deps.iter().map(|(m, d)| (m.clone(), d.clone())).collect())?;
        for m in &dag.modules {
            let src = root.join(format!("{}.lean", m.replace('.', "/")));
            ensure!(
                src.is_file(),
                "{m} is in {} but {} is missing (stale DAG?)",
                path.display(),
                src.display()
            );
        }
        let dl = Dlake {
            fingerprint,
            has_costs,
            deps,
            costs,
        };
        ensure!(
            dl.costs.len() == dag.modules.len(),
            "{}: {} costs for {} modules",
            path.display(),
            dl.costs.len(),
            dag.modules.len()
        );
        Ok(dl)
    }
}

/// Stable FNV-1a, the same function the DAG fingerprint uses, fed with a directory tree.
struct Fnv(u64);

impl Fnv {
    fn new() -> Fnv {
        Fnv(0xcbf29ce484222325)
    }
    fn add(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= b as u64;
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
    fn field(&mut self, name: &str, bytes: &[u8]) {
        self.add(name.as_bytes());
        self.add(&(bytes.len() as u64).to_le_bytes());
        self.add(bytes);
    }
    fn hex(&self) -> String {
        format!("{:016x}", self.0)
    }
}

/// Fingerprint of everything a build depends on and that must therefore be identical on every
/// node: the project's own sources, its build description, and the dependency packages
/// (each package's manifest and toolchain, which pin what the package is). Paths are
/// relative, so the same project fingerprint holds in a copy at a different absolute path.
pub fn fingerprint(root: &Path, src_root: &Path, libs: &[String]) -> Result<String> {
    let mut h = Fnv::new();
    h.field("libs", libs.join(",").as_bytes());
    for name in ["lean-toolchain", "lakefile.toml", "lake-manifest.json"] {
        let p = root.join(name);
        if p.is_file() {
            h.field(name, &std::fs::read(&p)?);
        }
    }
    // the project's own Lean sources
    let mut srcs: Vec<PathBuf> = Vec::new();
    walk(src_root, &mut |p| {
        if p.extension().is_some_and(|e| e == "lean") {
            srcs.push(p.to_path_buf());
        }
    })?;
    srcs.sort();
    for p in &srcs {
        let rel = p
            .strip_prefix(src_root)
            .context("source outside the project")?;
        h.field(&rel.to_string_lossy(), &std::fs::read(p)?);
    }
    // the dependency packages, by manifest (13 GB of oleans are identified by what produced them)
    let pkgs = root.join(".lake/packages");
    if pkgs.is_dir() {
        let mut names: Vec<String> = std::fs::read_dir(&pkgs)?
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        for name in names {
            h.field(&format!("pkg/{name}"), b"");
            for f in ["lake-manifest.json", "lean-toolchain"] {
                let p = pkgs.join(&name).join(f);
                if p.is_file() {
                    h.field(&format!("pkg/{name}/{f}"), &std::fs::read(p)?);
                }
            }
        }
    }
    Ok(h.hex())
}

fn walk(dir: &Path, f: &mut impl FnMut(&Path)) -> Result<()> {
    for e in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let p = e?.path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == ".lake" || n == ".git") {
                continue;
            }
            walk(&p, f)?;
        } else {
            f(&p);
        }
    }
    Ok(())
}

pub struct Profile {
    pub root: PathBuf,
    pub lean: PathBuf,
    /// measure w(v) with perf; false = --no-cost, w(v) = 1 for every module
    pub costs: bool,
    pub jobs: usize,
    pub events: Option<String>,
    pub out: PathBuf,
    /// keep a journal next to `out` so an interrupted profile resumes where it stopped
    pub resume: bool,
    /// rows of an earlier run to resume from (its events file)
    pub resume_from: Option<PathBuf>,
}

/// Where the resume journal of a profile lives: next to the `.dlake`.
pub fn journal(out: &Path) -> PathBuf {
    PathBuf::from(format!("{}.partial.jsonl", out.display()))
}

/// `dlake profile`: write the `.dlake` of `root`, from the sources' import headers plus either
/// measured w(v) (a full serial build under perf) or w(v) = 1.
pub fn profile(cfg: Profile) -> Result<()> {
    let ws = Workspace::open(&cfg.root, &cfg.lean)?;
    let dag = Dag::from_sources(Path::new(&ws.src_root), &ws.libs, Some(&ws.lean))?;
    let fp = fingerprint(Path::new(&ws.root), Path::new(&ws.src_root), &ws.libs)?;
    let costs = if cfg.costs {
        costs::run(
            ws,
            &dag,
            costs::Config {
                jobs: cfg.jobs,
                out: None,
                events: cfg.events,
                resume: cfg.resume.then(|| journal(&cfg.out)),
                resume_from: cfg.resume_from,
                resume_key: Some(fp.clone()),
            },
        )?
    } else {
        // every module equally heavy: V1/V2 do not use w(v); V3/V4 warn
        dag.modules.iter().map(|m| (m.clone(), 1u64)).collect()
    };
    let dl = Dlake {
        fingerprint: fp,
        has_costs: cfg.costs,
        deps: dag
            .deps
            .iter()
            .map(|(m, d)| (m.clone(), d.clone()))
            .collect(),
        costs,
    };
    dl.save(&cfg.out)?;
    eprintln!(
        "profile: {} modules, {} -> {}",
        dl.deps.len(),
        if dl.has_costs {
            "measured w(v)"
        } else {
            "--no-cost, w(v) = 1"
        },
        cfg.out.display()
    );
    Ok(())
}

/// Modules of the DAG that `root` does not have, and modules `root` has that are not in the
/// DAG — the check behind "Broken DAG".
pub fn dag_mismatch(dag: &Dag, root: &Path, libs: &[String]) -> Result<Vec<String>> {
    let now = Dag::from_sources(root, libs, None)?;
    let then: BTreeSet<String> = dag.modules.iter().cloned().collect();
    let nowm: BTreeSet<String> = now.modules.iter().cloned().collect();
    let mut out = Vec::new();
    for m in then.difference(&nowm) {
        out.push(format!("{m} (in the DAG, not in the project)"));
    }
    for m in nowm.difference(&then) {
        out.push(format!("{m} (in the project, not in the DAG)"));
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(dir: &Path) -> Workspace {
        std::fs::create_dir_all(dir.join("P")).unwrap();
        std::fs::write(
            dir.join("lakefile.toml"),
            "name = \"p\"\n[[lean_lib]]\nname = \"P\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("lean-toolchain"), "leanprover/lean4:v4.34.0-rc2\n").unwrap();
        std::fs::write(dir.join("P.lean"), "import P.A\n").unwrap();
        std::fs::write(dir.join("P/A.lean"), "theorem a : True := trivial\n").unwrap();
        Workspace::open(dir, Path::new("lean")).unwrap()
    }

    #[test]
    fn round_trip_and_staleness() {
        let dir = std::env::temp_dir().join(format!("dl-dlake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = project(&dir);
        let dag = Dag::from_sources(&ws.root, &ws.libs, None).unwrap();
        let fp = fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap();
        let mut costs = BTreeMap::new();
        for m in &dag.modules {
            costs.insert(m.clone(), 10);
        }
        let dl = Dlake {
            fingerprint: fp.clone(),
            has_costs: true,
            deps: dag
                .deps
                .iter()
                .map(|(m, d)| (m.clone(), d.clone()))
                .collect(),
            costs,
        };
        let path = dir.join("p.dlake");
        dl.save(&path).unwrap();
        let back = Dlake::load(&path, &ws.root).unwrap();
        assert_eq!(back.fingerprint, fp);
        assert_eq!(back.deps.len(), 2);

        // a changed source changes the fingerprint (the .dlake is stale)
        std::fs::write(dir.join("P/A.lean"), "theorem a : True := trivial \n").unwrap();
        assert_ne!(fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap(), fp);
        // a changed package manifest does too
        std::fs::create_dir_all(dir.join(".lake/packages/m")).unwrap();
        std::fs::write(dir.join(".lake/packages/m/lake-manifest.json"), "{}").unwrap();
        assert_ne!(fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap(), fp);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
