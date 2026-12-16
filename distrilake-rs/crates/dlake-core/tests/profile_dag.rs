//! Profile-level checks for the DAG Lake's library declarations select.

#[cfg(unix)]
#[test]
fn profile_carries_roots_and_their_imports_into_the_dag() {
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt;

    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    std::fs::write(
        root.join("lakefile.toml"),
        "name = \"p\"\n\
         [[lean_lib]]\n\
         name = \"WilsonPublic\"\n\
         roots = [\"PublicTheory\", \"ChallengeSpec\"]\n",
    )
    .unwrap();
    std::fs::write(root.join("PublicTheory.lean"), "import Helper\n").unwrap();
    std::fs::write(root.join("ChallengeSpec.lean"), "").unwrap();
    std::fs::write(root.join("Helper.lean"), "import Helper.Deep\n").unwrap();
    std::fs::create_dir_all(root.join("Helper")).unwrap();
    std::fs::write(root.join("Helper/Deep.lean"), "").unwrap();
    std::fs::write(root.join("Unused.lean"), "").unwrap();
    // A fake lean keeps this independent of a Lean installation: the import parser returns an
    // empty map, and profile falls back to the header scanner.
    let lean = root.join("lean");
    std::fs::write(&lean, "#!/bin/sh\ncat >/dev/null\nprintf '{}'\n").unwrap();
    std::fs::set_permissions(&lean, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = root.join("project.dlake");
    dlake_core::dlake::profile(dlake_core::dlake::Profile {
        root: root.to_path_buf(),
        lean,
        costs: false,
        jobs: 1,
        events: None,
        out: out.clone(),
        resume: false,
        resume_from: None,
    })
    .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(&out).unwrap()).unwrap();
    let modules: BTreeSet<String> = v["modules"].as_object().unwrap().keys().cloned().collect();
    let want: BTreeSet<String> = ["ChallengeSpec", "Helper", "Helper.Deep", "PublicTheory"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(modules, want);
}

#[cfg(unix)]
#[test]
fn profile_keeps_bundle_records_for_current_modules() {
    use std::os::unix::fs::PermissionsExt;

    use dlake_core::dlake::{BundleEntry, Dlake};

    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    std::fs::write(
        root.join("lakefile.toml"),
        "name = \"p\"\n[[lean_lib]]\nname = \"P\"\n",
    )
    .unwrap();
    std::fs::write(root.join("lean-toolchain"), "leanprover/lean4:v4.34.0\n").unwrap();
    std::fs::write(root.join("P.lean"), "import P.Sub\n").unwrap();
    std::fs::create_dir_all(root.join("P")).unwrap();
    std::fs::write(root.join("P/Sub.lean"), "theorem s : True := trivial\n").unwrap();
    let lean = root.join("lean");
    std::fs::write(&lean, "#!/bin/sh\ncat >/dev/null\nprintf '{}'\n").unwrap();
    std::fs::set_permissions(&lean, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = root.join("project.dlake");
    let make = || dlake_core::dlake::Profile {
        root: root.to_path_buf(),
        lean: lean.clone(),
        costs: false,
        jobs: 1,
        events: None,
        out: out.clone(),
        resume: false,
        resume_from: None,
    };
    dlake_core::dlake::profile(make()).unwrap();
    let mut dl = Dlake::load_unchecked(&out).unwrap();
    for m in ["P", "P.Sub", "P.Gone"] {
        dl.bundles.insert(
            m.to_string(),
            BundleEntry {
                hash: format!("hash-{m}"),
                files: vec![format!("lib/lean/{}.olean", m.replace('.', "/"))],
            },
        );
    }
    dl.save(&out).unwrap();

    dlake_core::dlake::profile(make()).unwrap();
    let after = Dlake::load_unchecked(&out).unwrap();
    assert_eq!(after.bundles["P"].hash, "hash-P");
    assert!(after.bundles.contains_key("P.Sub"));
    assert!(!after.bundles.contains_key("P.Gone"));
}
