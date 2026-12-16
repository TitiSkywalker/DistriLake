//! The `.dlake` input file and `distrilake profile` (doc/interface.md).
//!
//! A `.dlake` file is what `distrilake build` reads on every node: the project's DAG, w(v), the
//! fingerprint of the project those were made from, and optionally the last build's module
//! bundles for incremental reuse. JSON:
//!
//!   {"version": 2,
//!    "fingerprint": "<blake3 hex>",  project + packages + toolchain, see `fingerprint`
//!    "has_costs": true,             false when profiled with --no-cost (w(v) = 1)
//!    "modules": {"A": ["A.B"], "A.B": []},   the DAG: module -> its direct imports
//!    "costs":   {"A": 123456, "A.B": 78901}, w(v), instructions
//!    "bundles": {"A": {"hash": "<blake3 hex>", "files": ["lib/lean/A.olean", "ir/A.c", ...]}}}
//!
//! `distrilake check` evaluates the same current plan as `build` without touching the files, so
//! a stale `.dlake` after a source edit is usable. `distrilake build` recomputes the current DAG,
//! reuses the recorded bundles whose inputs and files still match, deletes the rest (and their
//! dependents), resets the costs of misses to 1 when the project fingerprint changed, and writes
//! the refreshed DAG/costs/bundles back after a successful build. Re-running `profile` refreshes
//! the DAG/costs and keeps the bundle records for modules that are still in the DAG.
//!
//! The project fingerprint is blake3; version 1 files were fingerprinted with FNV-1a and are
//! refused at load, so an old `.dlake` fails explicitly instead of being later mistaken for a
//! stale-but-refreshable file.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use blake3::Hasher;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use walkdir::WalkDir;

use crate::costs;
use crate::dag::Dag;
use crate::workspace::Workspace;

pub const VERSION: u64 = 2;

/// A cached module bundle recorded in the `.dlake`: the hash of the module's inputs and the
/// `.olean*`, `.ilean`, `.c` and `.trace` files (relative to `.lake/build`) that form its bundle.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BundleEntry {
    pub hash: String,
    pub files: Vec<String>,
}

pub struct Dlake {
    /// fingerprint of the project this file was made from
    pub fingerprint: String,
    /// false: profiled with --no-cost, w(v) = 1 (V3/V4 warn, weighted scheduling is blind)
    pub has_costs: bool,
    pub deps: BTreeMap<String, Vec<String>>,
    pub costs: BTreeMap<String, u64>,
    /// module -> cached bundle; absent in older `.dlake` files, which have no cache
    pub bundles: BTreeMap<String, BundleEntry>,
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
            "bundles": self.bundles,
        })
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(&self.to_json())?;
        let dir = match path.parent() {
            Some(p) if !p.as_os_str().is_empty() => p,
            _ => Path::new("."),
        };
        let mut tmp = tempfile::Builder::new()
            .prefix(".dlake-")
            .tempfile_in(dir)
            .with_context(|| format!("creating a temp file next to {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path)
                .map(|m| m.permissions().mode())
                .unwrap_or(0o644);
            tmp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(mode))?;
        }
        tmp.write_all(text.as_bytes())?;
        tmp.write_all(b"\n")?;
        tmp.persist(path)
            .map_err(|e| e.error)
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// Load and check against the project at `root`: every module has a source and every
    /// module has a cost. The incremental `check` command uses [`Self::load_unchecked`] instead
    /// because the `.dlake` may be stale and will be refreshed by the following build.
    pub fn load(path: &Path, root: &Path) -> Result<Dlake> {
        let dl = Self::read(path)?;
        let dag = dl.dag()?;
        for m in &dag.modules {
            let src = root.join(format!("{}.lean", m.replace('.', "/")));
            ensure!(
                src.is_file(),
                "{m} is in {} but {} is missing (stale DAG?)",
                path.display(),
                src.display()
            );
        }
        // the set, not its size: a missing cost would otherwise surface only on a node
        for m in &dag.modules {
            ensure!(
                dl.costs.contains_key(m),
                "{}: no cost for {m} (stale .dlake?)",
                path.display()
            );
        }
        let modules: BTreeSet<&str> = dag.modules.iter().map(String::as_str).collect();
        for m in dl.costs.keys() {
            ensure!(
                modules.contains(m.as_str()),
                "{}: cost of {m}, which is not a module of the DAG",
                path.display()
            );
        }
        Ok(dl)
    }

    /// Load a `.dlake` for an incremental build. Its DAG, costs and bundles may be stale; the
    /// build recomputes the project state from the sources and refreshes the file on success.
    pub fn load_unchecked(path: &Path) -> Result<Dlake> {
        Self::read(path)
    }

    fn read(path: &Path) -> Result<Dlake> {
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
        let mut bundles = BTreeMap::new();
        if let Some(b) = v.get("bundles") {
            for (m, e) in b
                .as_object()
                .with_context(|| format!("{}: bundles must be an object", path.display()))?
            {
                let hash = e["hash"]
                    .as_str()
                    .with_context(|| format!("{}: bundle of {m} has no hash", path.display()))?;
                let files: Vec<String> = serde_json::from_value(e["files"].clone())
                    .with_context(|| format!("{}: files of bundle {m}", path.display()))?;
                bundles.insert(
                    m.clone(),
                    BundleEntry {
                        hash: hash.to_string(),
                        files,
                    },
                );
            }
        }
        let dl = Dlake {
            fingerprint,
            has_costs,
            deps,
            costs,
            bundles,
        };
        Ok(dl)
    }
}

/// One field of the fingerprint: the name, then the byte length, then the bytes, so that
/// adjacent fields cannot run together.
fn field(h: &mut Hasher, name: &str, bytes: &[u8]) {
    h.update(name.as_bytes());
    h.update(&(bytes.len() as u64).to_le_bytes());
    h.update(bytes);
}

/// Fingerprint of everything a build depends on and that must therefore be identical on every
/// node: the project's own sources, its build description, and the dependency packages
/// (each package's manifest and toolchain, which pin what the package is). Paths are
/// relative, so the same project fingerprint holds in a copy at a different absolute path.
pub fn fingerprint(root: &Path, src_root: &Path, libs: &[String]) -> Result<String> {
    let mut h = Hasher::new();
    field(&mut h, "libs", libs.join(",").as_bytes());
    for name in ["lean-toolchain", "lakefile.toml", "lake-manifest.json"] {
        let p = root.join(name);
        if p.is_file() {
            field(&mut h, name, &std::fs::read(&p)?);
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
    // A lakefile.lean at the project root is a build input. It usually lies in src_root and the
    // source walk below covers it; with srcDir it lies outside and must be hashed explicitly,
    // or two nodes whose Lean options differ could still share a fingerprint.
    let lakefile_lean = root.join("lakefile.lean");
    if lakefile_lean.is_file() && !srcs.contains(&lakefile_lean) {
        field(&mut h, "lakefile.lean", &std::fs::read(&lakefile_lean)?);
    }
    for p in &srcs {
        let rel = p
            .strip_prefix(src_root)
            .context("source outside the project")?;
        field(&mut h, &rel.to_string_lossy(), &std::fs::read(p)?);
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
            field(&mut h, &format!("pkg/{name}"), b"");
            for f in ["lake-manifest.json", "lean-toolchain"] {
                let p = pkgs.join(&name).join(f);
                if p.is_file() {
                    field(&mut h, &format!("pkg/{name}/{f}"), &std::fs::read(p)?);
                }
            }
        }
    }
    Ok(h.finalize().to_hex().to_string())
}

/// Every regular file under `dir`, recursively; directories named `.lake` and `.git` are
/// skipped (build output and VCS metadata are not inputs). Callers do not rely on the order.
fn walk(dir: &Path, f: &mut impl FnMut(&Path)) -> Result<()> {
    let it = WalkDir::new(dir)
        .sort_by_file_name()
        .into_iter()
        .filter_entry(|e| {
            let skip = matches!(e.file_name().to_str(), Some(".lake") | Some(".git"));
            // depth 0 is `dir` itself: the root is never skipped, as before
            !(e.depth() > 0 && e.file_type().is_dir() && skip)
        });
    for entry in it {
        let entry = entry.with_context(|| format!("reading {}", dir.display()))?;
        if entry.file_type().is_file() {
            f(entry.path());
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

/// `distrilake profile`: write the `.dlake` of `root`, from the sources' import headers plus either
/// measured w(v) (a full serial build under perf) or w(v) = 1.
pub fn profile(cfg: Profile) -> Result<()> {
    let ws = Workspace::open(&cfg.root, &cfg.lean)?;
    let dag = ws.dag(Some(&ws.lean))?;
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
    // Re-profiling refreshes the DAG and the costs; keep the previous build's bundle records
    // for modules that are still in the DAG. `build` validates them against the new hashes and
    // files, so this only preserves cache entries, it never trusts them blindly.
    let bundles = Dlake::load_unchecked(&cfg.out)
        .map(|old| old.bundles)
        .unwrap_or_default()
        .into_iter()
        .filter(|(m, _)| dag.deps.contains_key(m))
        .collect();
    let dl = Dlake {
        fingerprint: fp,
        has_costs: cfg.costs,
        deps: dag
            .deps
            .iter()
            .map(|(m, d)| (m.clone(), d.clone()))
            .collect(),
        costs,
        bundles,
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

/// Modules of the DAG that the project does not have, and modules the project has that are not
/// in the DAG — the check behind "Broken DAG".
pub fn dag_mismatch(dag: &Dag, ws: &Workspace) -> Result<Vec<String>> {
    let now = ws.dag(None)?;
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
        let dag = ws.dag(None).unwrap();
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
            bundles: BTreeMap::new(),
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

    #[test]
    fn bundle_mapping_round_trips_and_is_optional() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("p.dlake");
        let dl = Dlake {
            fingerprint: "fp".into(),
            has_costs: false,
            deps: BTreeMap::new(),
            costs: BTreeMap::new(),
            bundles: BTreeMap::from([(
                "P".to_string(),
                BundleEntry {
                    hash: "h".into(),
                    files: vec!["lib/lean/P.olean".into()],
                },
            )]),
        };
        dl.save(&path).unwrap();
        assert_eq!(Dlake::load_unchecked(&path).unwrap().bundles, dl.bundles);

        // version-2 files written before the bundle cache have no "bundles" field
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        v.as_object_mut().unwrap().remove("bundles");
        std::fs::write(&path, serde_json::to_string(&v).unwrap()).unwrap();
        assert!(Dlake::load_unchecked(&path).unwrap().bundles.is_empty());
    }

    /// A project with modules `P` and `P.A`, and a saved `.dlake` carrying `costs`.
    fn dlake_with_costs(tag: &str, costs: &[(&str, u64)]) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("dl-dlake-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = project(&dir);
        let dag = ws.dag(None).unwrap();
        let dl = Dlake {
            fingerprint: fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap(),
            has_costs: true,
            deps: dag
                .deps
                .iter()
                .map(|(m, d)| (m.clone(), d.clone()))
                .collect(),
            costs: costs.iter().map(|(m, w)| ((*m).to_string(), *w)).collect(),
            bundles: BTreeMap::new(),
        };
        let path = dir.join("p.dlake");
        dl.save(&path).unwrap();
        (dir, path)
    }

    #[test]
    fn a_cost_set_of_the_right_size_but_the_wrong_modules_is_refused() {
        // one module missing, one not in the DAG: the size matches, the sets do not
        let (dir, path) = dlake_with_costs("swap", &[("P", 10), ("P.B", 10)]);
        let err = match Dlake::load(&path, &dir) {
            Ok(_) => panic!("a swapped cost set must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("P.A"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_missing_cost_is_refused() {
        let (dir, path) = dlake_with_costs("missing", &[("P", 10)]);
        let err = match Dlake::load(&path, &dir) {
            Ok(_) => panic!("a missing cost must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("no cost for P.A"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_non_positive_cost_is_still_refused() {
        let (dir, path) = dlake_with_costs("zero", &[("P", 0), ("P.A", 10)]);
        let err = match Dlake::load(&path, &dir) {
            Ok(_) => panic!("a zero cost must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains("cost of P must be a positive integer"),
            "{err}"
        );
        assert!(err.contains(&path.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_extra_cost_is_refused() {
        let (dir, path) = dlake_with_costs("extra", &[("P", 10), ("P.A", 10), ("P.Z", 1)]);
        let err = match Dlake::load(&path, &dir) {
            Ok(_) => panic!("a cost for a module outside the DAG must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("P.Z"), "{err}");
        assert!(err.contains(&path.display().to_string()), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tree_fingerprints_identically_twice() {
        let dir = std::env::temp_dir().join(format!("dl-fp-stable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = project(&dir);
        let a = fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap();
        let b = fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap();
        assert_eq!(a, b);
        assert_eq!(a.len(), 64, "blake3 hex");
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_walker_skips_only_lake_and_git() {
        let dir = std::env::temp_dir().join(format!("dl-fp-skip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ws = project(&dir);
        let fp = fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap();
        // .lake/build and .git hold no fingerprint input
        std::fs::create_dir_all(dir.join(".lake/build")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::write(dir.join(".lake/build/junk.lean"), "").unwrap();
        std::fs::write(dir.join(".git/x.lean"), "").unwrap();
        assert_eq!(fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap(), fp);
        // every other directory is walked, dot-named or not
        std::fs::create_dir_all(dir.join(".hidden")).unwrap();
        std::fs::write(dir.join(".hidden/y.lean"), "").unwrap();
        assert_ne!(fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap(), fp);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lakefile_lean_outside_the_source_root_is_part_of_the_fingerprint() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(
            root.join("lakefile.lean"),
            "package p where\n  moreLeanArgs := #[\"--tstack=1\"]\n",
        )
        .unwrap();
        std::fs::write(root.join("src/P.lean"), "theorem p : True := trivial\n").unwrap();
        let src_root = root.join("src");
        let libs = ["P".to_string()];
        let before = fingerprint(root, &src_root, &libs).unwrap();
        // a changed Lake option in the lakefile must change the fingerprint, even though the
        // lakefile lies outside src_root (srcDir) and the DAG and source names are the same
        std::fs::write(
            root.join("lakefile.lean"),
            "package p where\n  moreLeanArgs := #[\"--tstack=2\"]\n",
        )
        .unwrap();
        assert_ne!(fingerprint(root, &src_root, &libs).unwrap(), before);
    }

    #[test]
    fn an_old_dlake_is_refused() {
        let dir = std::env::temp_dir().join(format!("dl-dlake-v1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("p.dlake");
        std::fs::write(&path, r#"{"version": 1}"#).unwrap();
        let err = match Dlake::load(&path, &dir) {
            Ok(_) => panic!("an old .dlake must be refused"),
            Err(e) => e.to_string(),
        };
        assert!(err.contains("unsupported .dlake version"), "{err}");
        assert_eq!(
            Dlake {
                fingerprint: "x".into(),
                has_costs: false,
                deps: BTreeMap::new(),
                costs: BTreeMap::new(),
                bundles: BTreeMap::new(),
            }
            .to_json()["version"],
            VERSION
        );
        assert_eq!(VERSION, 2);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
