//! The incremental build cache: the `.dlake` records, for each module, the hash of its inputs
//! and the files that form its bundle under `.lake/build` (`.olean*`, `.ilean`, `.c`, `.trace`).
//! At build start the bundles are validated against the current sources; invalid bundles (and
//! every module that depends on one) are deleted so the P2P build only compiles what is missing.
//! `dlake check` evaluates the same plan without touching the files. After a successful build
//! the final bundles are recorded for the next run.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::Path;

use anyhow::{ensure, Context, Result};

use crate::costs;
use crate::dag::Dag;
use crate::dlake::{BundleEntry, Dlake};
use crate::workspace::Workspace;

/// The state an incremental build or check starts from, after evaluating the cache in the old
/// `.dlake` against the current project.
pub struct Prepared {
    pub dag: Dag,
    pub costs: BTreeMap<String, u64>,
    /// Current input hash of every DAG module.
    pub keys: BTreeMap<String, String>,
    /// Modules whose cached bundles are current and remain installed in `.lake/build`.
    pub valid: BTreeSet<String>,
    pub fingerprint: String,
    pub has_costs: bool,
}

impl Prepared {
    /// The `.dlake` to write back after a successful build: the current DAG and costs, and the
    /// bundle files actually present for every module.
    pub fn finish(&self, ws: &Workspace) -> Result<Dlake> {
        let mut bundles = BTreeMap::new();
        for m in &self.dag.modules {
            let hash = self
                .keys
                .get(m)
                .with_context(|| format!("no input hash for {m}"))?
                .clone();
            let files = ws.bundle_relative_files(m);
            ensure!(!files.is_empty(), "{m} has no bundle after the build");
            for required in ws.required_bundle_files(m) {
                ensure!(
                    files.iter().any(|f| f == &required),
                    "{m} has no {required} after the build"
                );
            }
            bundles.insert(m.clone(), BundleEntry { hash, files });
        }
        Ok(Dlake {
            fingerprint: self.fingerprint.clone(),
            has_costs: self.has_costs,
            deps: self.dag.deps.clone(),
            costs: self.costs.clone(),
            bundles,
        })
    }
}

/// Recompute the project's DAG and hashes, validate the cached bundles recorded in `old`, and
/// return what an incremental run would use. A module keeps its cached bundle only when its
/// input hash matches, the bundle records the main olean, `.ilean`, `.c` and `.trace`, every
/// file of the recorded bundle is present, and all of its project dependencies are valid too.
/// When the project fingerprint changed, costs of invalidated modules are reset to 1; otherwise
/// their previous costs are kept. This does not modify the build directory, so `dlake check`
/// can use it without side effects.
pub fn plan(ws: &Workspace, old: &Dlake, lean: Option<&Path>) -> Result<Prepared> {
    let dag = ws.dag(lean)?;
    let fingerprint = crate::dlake::fingerprint(&ws.root, &ws.src_root, &ws.libs)?;
    let keys = costs::module_keys(ws, &dag)?;
    for m in &dag.modules {
        ensure!(keys.contains_key(m), "cannot hash the source of {m}");
    }
    let project_unchanged = old.fingerprint == fingerprint;

    let mut valid: BTreeSet<String> = BTreeSet::new();
    let mut left: BTreeMap<&str, usize> = dag
        .deps
        .iter()
        .map(|(m, d)| (m.as_str(), d.len()))
        .collect();
    let mut ready: VecDeque<&str> = left
        .iter()
        .filter(|(_, n)| **n == 0)
        .map(|(m, _)| *m)
        .collect();
    while let Some(m) = ready.pop_front() {
        let required = ws.required_bundle_files(m);
        let entry = old.bundles.get(m);
        let entry_ok = entry.is_some_and(|e| {
            keys.get(m).is_some_and(|k| e.hash == k.as_str())
                && required
                    .iter()
                    .all(|need| e.files.iter().any(|have| have == need))
                && ws.has_module(m)
                && ws.has_bundle_files(&e.files)
        });
        let deps_ok = dag.deps[m].iter().all(|d| valid.contains(d));
        if entry_ok && deps_ok {
            valid.insert(m.to_string());
        }
        for kid in &dag.kids[m] {
            let n = left
                .get_mut(kid.as_str())
                .context("module without a missing-import counter")?;
            *n -= 1;
            if *n == 0 {
                ready.push_back(kid);
            }
        }
    }

    let mut costs = BTreeMap::new();
    for m in &dag.modules {
        let old_cost = old.costs.get(m).copied();
        let cost = if project_unchanged || valid.contains(m) {
            old_cost.unwrap_or(1)
        } else {
            1
        };
        costs.insert(m.clone(), cost);
    }

    Ok(Prepared {
        dag,
        costs,
        keys,
        valid,
        fingerprint,
        has_costs: old.has_costs,
    })
}

/// Like [`plan`], then delete every bundle that cannot be reused: invalid modules and modules
/// that are no longer in the current DAG. This is what `dlake build` uses before starting P2P.
pub fn prepare(ws: &Workspace, old: &Dlake, lean: Option<&Path>) -> Result<Prepared> {
    let prepared = plan(ws, old, lean)?;
    for m in old.deps.keys().chain(old.bundles.keys()) {
        if !prepared.dag.deps.contains_key(m) {
            ws.remove_module_bundle(m)
                .with_context(|| format!("removing the stale bundle of {m}"))?;
        }
    }
    for m in &prepared.dag.modules {
        if prepared.valid.contains(m) {
            // Old `.dlake` files (and caches adopted before DistriLake carried `.hash` sidecars)
            // do not list those hashes. Lake trusts them if they are left on disk, and a hash
            // left beside an artifact that was replaced by an earlier run is stale. Drop them
            // once so Lake recomputes the hashes from the actual artifacts.
            let hashes_recorded = old.bundles.get(m).is_some_and(|e| {
                e.files
                    .iter()
                    .any(|f| Path::new(f).extension().is_some_and(|x| x == "hash"))
            });
            if !hashes_recorded {
                ws.remove_module_hashes(m)
                    .with_context(|| format!("removing stale hash sidecars of {m}"))?;
            }
        } else {
            ws.remove_module_bundle(m)
                .with_context(|| format!("removing the stale bundle of {m}"))?;
        }
    }
    Ok(prepared)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    use crate::workspace::Workspace;

    /// A workspace with P importing P.A and P.C.
    fn project() -> (tempfile::TempDir, Workspace, Dag) {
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
        std::fs::write(d.path().join("P.lean"), "import P.A\nimport P.C\n").unwrap();
        std::fs::create_dir_all(d.path().join("P")).unwrap();
        std::fs::write(d.path().join("P/A.lean"), "theorem a : True := trivial\n").unwrap();
        std::fs::write(d.path().join("P/C.lean"), "theorem c : True := trivial\n").unwrap();
        let ws = Workspace::open(d.path(), Path::new("lean")).unwrap();
        let dag = ws.dag(None).unwrap();
        (d, ws, dag)
    }

    /// Install a fake bundle for `module`; P.A also gets both module-system sidecars.
    fn install(ws: &Workspace, module: &str) {
        let rel = module.replace('.', "/");
        let olean = ws.build.join(format!("lib/lean/{rel}.olean"));
        std::fs::create_dir_all(olean.parent().unwrap()).unwrap();
        std::fs::write(&olean, b"olean").unwrap();
        std::fs::write(ws.build.join(format!("lib/lean/{rel}.ilean")), b"ilean").unwrap();
        let c = ws.build.join(format!("ir/{rel}.c"));
        std::fs::create_dir_all(c.parent().unwrap()).unwrap();
        std::fs::write(&c, b"c").unwrap();
        std::fs::write(ws.build.join(format!("lib/lean/{rel}.trace")), b"trace").unwrap();
        if module == "P.A" {
            std::fs::write(
                ws.build.join(format!("lib/lean/{rel}.olean.server")),
                b"server",
            )
            .unwrap();
            std::fs::write(
                ws.build.join(format!("lib/lean/{rel}.olean.private")),
                b"private",
            )
            .unwrap();
        }
    }

    fn old_dlake(
        ws: &Workspace,
        dag: &Dag,
        fingerprint: String,
        costs: BTreeMap<String, u64>,
    ) -> Dlake {
        let keys = module_hashes(ws, dag);
        let bundles = dag
            .modules
            .iter()
            .map(|m| {
                (
                    m.clone(),
                    BundleEntry {
                        hash: keys[m].clone(),
                        files: ws.bundle_relative_files(m),
                    },
                )
            })
            .collect();
        Dlake {
            fingerprint,
            has_costs: true,
            deps: dag.deps.clone(),
            costs,
            bundles,
        }
    }

    fn module_hashes(ws: &Workspace, dag: &Dag) -> BTreeMap<String, String> {
        crate::costs::module_keys(ws, dag).unwrap()
    }

    fn fingerprint(ws: &Workspace) -> String {
        crate::dlake::fingerprint(&ws.root, &ws.src_root, &ws.libs).unwrap()
    }

    fn costs() -> BTreeMap<String, u64> {
        BTreeMap::from([
            ("P".to_string(), 10),
            ("P.A".to_string(), 4),
            ("P.C".to_string(), 7),
        ])
    }

    fn prepared_project() -> (tempfile::TempDir, Workspace, Dag, Dlake) {
        let (d, ws, dag) = project();
        for m in &dag.modules {
            install(&ws, m);
        }
        let old = old_dlake(&ws, &dag, fingerprint(&ws), costs());
        (d, ws, dag, old)
    }

    #[test]
    fn unchanged_bundles_are_reused_with_their_costs() {
        let (_d, ws, dag, old) = prepared_project();
        let p = prepare(&ws, &old, None).unwrap();
        let all: BTreeSet<String> = dag.modules.iter().cloned().collect();
        assert_eq!(p.valid, all);
        assert_eq!(p.costs, costs());
        assert!(ws.has_module("P.A"));
        assert_eq!(ws.bundle_files("P.A").len(), 6);
    }

    #[test]
    fn a_bundle_without_its_ilean_or_c_is_not_reused() {
        let (_d, ws, _dag, old) = prepared_project();
        std::fs::remove_file(ws.build.join("lib/lean/P/A.ilean")).unwrap();
        let p = plan(&ws, &old, None).unwrap();
        let valid: BTreeSet<String> = ["P.C".to_string()].into_iter().collect();
        assert_eq!(p.valid, valid);
        assert!(!p.valid.contains("P.A"));
        assert!(!p.valid.contains("P"));
    }

    #[test]
    fn a_bundle_without_its_trace_is_not_reused() {
        let (_d, ws, _dag, old) = prepared_project();
        std::fs::remove_file(ws.build.join("lib/lean/P/A.trace")).unwrap();
        let p = plan(&ws, &old, None).unwrap();
        let valid: BTreeSet<String> = ["P.C".to_string()].into_iter().collect();
        assert_eq!(p.valid, valid);
        assert!(!p.valid.contains("P.A"));
        assert!(!p.valid.contains("P"));
    }

    #[test]
    fn a_bundle_record_without_ilean_and_c_is_not_reused() {
        let (_d, ws, _dag, mut old) = prepared_project();
        for entry in old.bundles.values_mut() {
            entry.files.retain(|f| f.contains(".olean"));
        }
        let p = plan(&ws, &old, None).unwrap();
        assert!(p.valid.is_empty());
    }

    #[test]
    fn planning_does_not_touch_the_bundles() {
        let (_d, ws, _dag, old) = prepared_project();
        std::fs::write(ws.source("P.A"), "theorem a : True := trivial -- edited\n").unwrap();
        let planned = plan(&ws, &old, None).unwrap();
        assert!(!planned.valid.contains("P.A"));
        assert!(!planned.valid.contains("P"));
        assert!(ws.has_module("P.A"));
        assert!(ws.has_module("P"));
        assert_eq!(planned.costs["P.A"], 1);

        let prepared = prepare(&ws, &old, None).unwrap();
        assert_eq!(prepared.valid, planned.valid);
        assert!(!ws.has_module("P.A"));
        assert!(!ws.has_module("P"));
    }

    #[test]
    fn an_old_cache_drops_hash_sidecars_it_did_not_record() {
        let (_d, ws, _dag, old) = prepared_project();
        for m in ["P", "P.A", "P.C"] {
            let rel = m.replace('.', "/");
            for f in [
                format!("lib/lean/{rel}.olean.hash"),
                format!("lib/lean/{rel}.ilean.hash"),
                format!("ir/{rel}.c.hash"),
            ] {
                std::fs::write(ws.build.join(f), b"stale").unwrap();
            }
        }
        let p = prepare(&ws, &old, None).unwrap();
        assert_eq!(p.valid.len(), 3);
        assert!(
            ws.has_module("P.A"),
            "outputs stay; only the hashes are dropped"
        );
        assert!(!ws.build.join("lib/lean/P/A.olean.hash").is_file());
        assert!(!ws.build.join("lib/lean/P/A.ilean.hash").is_file());
        assert!(!ws.build.join("ir/P/A.c.hash").is_file());
    }

    #[test]
    fn a_cache_that_records_hash_sidecars_keeps_them() {
        let (_d, ws, dag, _old) = prepared_project();
        for m in &dag.modules {
            let rel = m.replace('.', "/");
            for f in [
                format!("lib/lean/{rel}.olean.hash"),
                format!("lib/lean/{rel}.ilean.hash"),
                format!("ir/{rel}.c.hash"),
            ] {
                std::fs::write(ws.build.join(f), b"hash").unwrap();
            }
        }
        let old = old_dlake(&ws, &dag, fingerprint(&ws), costs());
        assert!(old.bundles["P.A"]
            .files
            .iter()
            .any(|f| f.ends_with(".olean.hash")));
        let p = prepare(&ws, &old, None).unwrap();
        assert_eq!(p.valid.len(), 3);
        assert!(ws.build.join("lib/lean/P/A.olean.hash").is_file());
        assert!(ws.build.join("lib/lean/P/A.ilean.hash").is_file());
        assert!(ws.build.join("ir/P/A.c.hash").is_file());
    }

    #[test]
    fn an_edited_module_and_its_importer_lose_their_bundles() {
        let (_d, ws, dag, old) = prepared_project();
        std::fs::write(ws.source("P.A"), "theorem a : True := trivial -- edited\n").unwrap();
        let p = prepare(&ws, &old, None).unwrap();
        let valid: BTreeSet<String> = ["P.C".to_string()].into_iter().collect();
        assert_eq!(p.valid, valid);
        assert!(!ws.has_module("P"));
        assert!(!ws.has_module("P.A"));
        assert!(ws.has_module("P.C"));
        assert!(
            !ws.build.join("lib/lean/P/A.olean.server").is_file(),
            "the sidecars must be removed with the bundle"
        );
        assert!(!ws.build.join("lib/lean/P/A.ilean").is_file());
        assert!(!ws.build.join("lib/lean/P/A.trace").is_file());
        assert!(!ws.build.join("ir/P/A.c").is_file());
        assert_eq!(p.costs["P"], 1);
        assert_eq!(p.costs["P.A"], 1);
        assert_eq!(p.costs["P.C"], 7);
        assert_eq!(dag.modules.len(), 3);
    }

    #[test]
    fn a_missing_bundle_invalidates_its_importers() {
        let (_d, ws, _dag, old) = prepared_project();
        std::fs::remove_file(ws.build.join("lib/lean/P/A.olean")).unwrap();
        let p = prepare(&ws, &old, None).unwrap();
        let valid: BTreeSet<String> = ["P.C".to_string()].into_iter().collect();
        assert_eq!(p.valid, valid);
        assert!(!ws.has_module("P.A"));
        assert!(!ws.has_module("P"));
        assert!(ws.has_module("P.C"));
    }

    #[test]
    fn an_environment_change_invalidates_every_bundle_and_resets_every_cost() {
        let (_d, ws, _dag, old) = prepared_project();
        std::fs::write(ws.root.join("lean-toolchain"), "leanprover/lean4:v4.35.0\n").unwrap();
        let p = prepare(&ws, &old, None).unwrap();
        assert!(p.valid.is_empty());
        assert!(p.costs.values().all(|w| *w == 1));
        assert!(!ws.has_module("P"));
        assert!(!ws.has_module("P.A"));
        assert!(!ws.has_module("P.C"));
    }

    #[test]
    fn a_new_import_comes_from_the_current_sources_not_the_old_dag() {
        let (_d, ws, _dag, old) = prepared_project();
        std::fs::write(
            ws.root.join("P.lean"),
            "import P.A\nimport P.C\nimport P.N\n",
        )
        .unwrap();
        std::fs::write(ws.root.join("P/N.lean"), "theorem n : True := trivial\n").unwrap();
        let p = prepare(&ws, &old, None).unwrap();
        assert!(p.dag.deps["P"].contains(&"P.N".to_string()));
        let valid: BTreeSet<String> = ["P.A", "P.C"].into_iter().map(String::from).collect();
        assert_eq!(p.valid, valid);
        assert_eq!(p.costs["P"], 1);
        assert_eq!(p.costs["P.N"], 1);
        assert_eq!(p.costs["P.A"], 4);
        assert_eq!(p.costs["P.C"], 7);
    }

    #[test]
    fn a_legacy_dlake_without_bundles_keeps_costs_when_the_project_is_unchanged() {
        let (_d, ws, dag) = project();
        for m in &dag.modules {
            install(&ws, m);
        }
        let mut old = old_dlake(&ws, &dag, fingerprint(&ws), costs());
        old.bundles.clear();
        let p = prepare(&ws, &old, None).unwrap();
        assert!(p.valid.is_empty());
        assert_eq!(p.costs, costs());
        assert!(!ws.has_module("P.A"));
    }

    #[test]
    fn finish_records_every_bundle_and_its_current_hash() {
        let (_d, ws, _dag, old) = prepared_project();
        let p = prepare(&ws, &old, None).unwrap();
        let finished = p.finish(&ws).unwrap();
        for m in &p.dag.modules {
            let entry = &finished.bundles[m];
            assert_eq!(entry.hash, p.keys[m]);
            assert_eq!(entry.files, ws.bundle_relative_files(m));
            assert!(entry.files.iter().any(|f| f.ends_with(".olean")));
            assert!(entry.files.iter().any(|f| f.ends_with(".ilean")));
            assert!(entry.files.iter().any(|f| f.ends_with(".c")));
            assert!(entry.files.iter().any(|f| f.ends_with(".trace")));
        }
        assert_eq!(finished.fingerprint, fingerprint(&ws));
        assert_eq!(finished.deps, p.dag.deps);
    }
}
