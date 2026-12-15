//! The per-node `config.toml` of `dlake check` and `dlake build` (theory/design.md). There is
//! one protocol, P2P: every node is a peer with a 1-based id and the same address list.
//!
//! ```toml
//! id = 1                            # 1-based node id, 1..=N
//! worker_addr = ["10.0.0.2:8765"]   # every node's address, index order (own entry = bind)
//! secret_key = "..."                # optional shared secret (not encryption)
//!
//! lean_project = "/path/to/project"
//! lean_dag = "/path/to/project.dlake"
//! save_trace = "/path/to/run.dtrace"   # optional; holds the merged trace of the whole run
//!
//! n = 8                             # jobs per node
//! lean = "/path/to/lean"            # default: $LEAN, else `lean` on PATH
//! ```
//!
//! An unknown key is an error, including the keys of the removed centralized protocols.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

pub struct Config {
    pub id: usize,
    pub peers: Vec<String>,
    pub secret: Option<String>,
    pub project: PathBuf,
    pub dlake: PathBuf,
    pub trace: Option<PathBuf>,
    pub n: usize,
    pub lean: Option<PathBuf>,
    pub supernodes: Supernodes,
}

/// The file as written: one field per TOML key, in the file's own types. `deny_unknown_fields`
/// turns any key the P2P config does not use into an error, and the required fields without a
/// default make a missing `id`, `lean_project` or `lean_dag` an error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    id: usize,
    #[serde(default)]
    worker_addr: Vec<String>,
    #[serde(default)]
    supernode: Option<Vec<Vec<usize>>>,
    #[serde(default)]
    secret_key: Option<String>,
    lean_project: String,
    lean_dag: String,
    #[serde(default)]
    save_trace: Option<String>,
    #[serde(default)]
    n: Option<usize>,
    #[serde(default)]
    lean: Option<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let raw: Raw = toml::from_str(&text)
            .with_context(|| format!("{}: not a valid config", path.display()))?;
        // groups of nodes that share one disk (theory/protocol.md, "One Shortcut: Shared Disk")
        let supernodes = match raw.supernode {
            None => Supernodes::implicit(),
            Some(groups) => Supernodes::new(groups).with_context(|| path.display().to_string())?,
        };
        let cfg = Config {
            id: raw.id,
            peers: raw.worker_addr,
            secret: raw.secret_key.filter(|s| !s.is_empty()),
            project: PathBuf::from(raw.lean_project),
            dlake: PathBuf::from(raw.lean_dag),
            trace: raw.save_trace.map(PathBuf::from),
            n: raw.n.unwrap_or(8),
            lean: raw.lean.map(PathBuf::from),
            supernodes,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.id >= 1, "id is 1-based");
        ensure!(
            self.project.join("lakefile.toml").is_file()
                || self.project.join("lakefile.lean").is_file(),
            "{}: neither lakefile.toml nor lakefile.lean",
            self.project.display()
        );
        ensure!(
            self.dlake.is_file(),
            "lean_dag {} does not exist",
            self.dlake.display()
        );
        ensure!(self.n >= 1, "n must be at least 1");
        ensure!(
            !self.peers.is_empty(),
            "worker_addr must list every peer's address"
        );
        ensure!(
            self.id <= self.peers.len(),
            "id {} but worker_addr lists {} nodes",
            self.id,
            self.peers.len()
        );
        if let Some(groups) = self.supernodes.explicit() {
            let ids: Vec<usize> = groups.iter().flatten().copied().collect();
            let got: std::collections::BTreeSet<usize> = ids.iter().copied().collect();
            let want: std::collections::BTreeSet<usize> = (1..=self.peers.len()).collect();
            ensure!(
                got == want,
                "supernode must list every peer 1..={} exactly once",
                self.peers.len()
            );
        }
        Ok(())
    }
}

/// Groups of nodes that share one disk (theory/protocol.md, "One Shortcut: Shared Disk").
///
/// A missing `supernode` key — or a partition into single nodes — is the implicit form: every
/// node on its own. Groups are canonicalised (members ascending, groups by first member), so
/// two configurations that describe the same partition fingerprint the same and the hello
/// accepts them, whatever order they were written in.
#[derive(Clone, Debug, PartialEq)]
pub struct Supernodes {
    groups: Option<Vec<Vec<usize>>>,
}

impl Supernodes {
    pub fn implicit() -> Supernodes {
        Supernodes { groups: None }
    }

    pub fn new(mut groups: Vec<Vec<usize>>) -> Result<Supernodes> {
        ensure!(!groups.is_empty(), "supernode must list at least one group");
        let mut seen = std::collections::BTreeSet::new();
        for g in groups.iter_mut() {
            ensure!(!g.is_empty(), "a supernode group cannot be empty");
            g.sort_unstable();
            for &id in g.iter() {
                ensure!(seen.insert(id), "node {id} is in more than one supernode");
            }
        }
        groups.sort_by_key(|g| g[0]);
        let trivial = groups.iter().all(|g| g.len() == 1);
        Ok(Supernodes {
            groups: if trivial { None } else { Some(groups) },
        })
    }

    /// The partition as the hello compares it. All-singleton partitions have the one form.
    pub fn fingerprint(&self) -> String {
        match &self.groups {
            None => "singletons".into(),
            Some(gs) => gs
                .iter()
                .map(|g| {
                    g.iter()
                        .map(|x| x.to_string())
                        .collect::<Vec<_>>()
                        .join("-")
                })
                .collect::<Vec<_>>()
                .join(","),
        }
    }

    pub fn explicit(&self) -> Option<&[Vec<usize>]> {
        self.groups.as_deref()
    }

    /// The group `node` belongs to; a node missing from an explicit partition is alone.
    pub fn group_of(&self, node: usize) -> Vec<usize> {
        match &self.groups {
            None => vec![node],
            Some(gs) => gs
                .iter()
                .find(|g| g.contains(&node))
                .cloned()
                .unwrap_or_else(|| vec![node]),
        }
    }

    /// For a builder: whom to send `b(v)` to, and whom to tell that it is on the shared disk.
    /// One transfer per other supernode (to its smallest index), and a notification to every
    /// companion — the builder's own group included, whose members never need the bytes.
    pub fn targets(&self, builder: usize, all: &[usize]) -> (Vec<usize>, Vec<usize>) {
        match &self.groups {
            None => (
                all.iter().copied().filter(|&n| n != builder).collect(),
                Vec::new(),
            ),
            Some(gs) => {
                let mine = self.group_of(builder);
                let mut reps = Vec::new();
                let mut ready = Vec::new();
                for g in gs {
                    if *g == mine {
                        continue;
                    }
                    reps.push(g[0]);
                    ready.extend(g.iter().copied().skip(1));
                }
                ready.extend(mine.iter().copied().filter(|&n| n != builder));
                reps.sort_unstable();
                ready.sort_unstable();
                (reps, ready)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(text: &str) -> PathBuf {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("dl-cfg-{}-{n}.toml", std::process::id()));
        std::fs::write(&p, text).unwrap();
        p
    }

    fn project(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("lakefile.toml"), "name = \"p\"\n").unwrap();
        std::fs::write(dir.join("p.dlake"), "{}").unwrap();
    }

    fn base(dir: &Path) -> String {
        format!(
            "lean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        )
    }

    #[test]
    fn peer_ok() {
        let dir = std::env::temp_dir().join(format!("dl-cfgproj-{}", std::process::id()));
        project(&dir);
        let p = write(&format!(
            "id = 2\nworker_addr = [\"a:1\", \"b:1\"]\n{}",
            base(&dir)
        ));
        let c = Config::load(&p).unwrap();
        assert_eq!((c.id, c.peers.len(), c.n), (2, 2, 8));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn supernodes_canonicalise_and_target() {
        let s = Supernodes::new(vec![vec![5, 4], vec![3, 2]]).unwrap();
        assert_eq!(s.fingerprint(), "2-3,4-5");
        let all = vec![2, 3, 4, 5];
        assert_eq!(s.targets(2, &all), (vec![4], vec![3, 5]));
        assert_eq!(s.targets(4, &all), (vec![2], vec![3, 5]));
        // single-node groups are the implicit partition, whatever the order written
        let single = Supernodes::new(vec![vec![3], vec![2]]).unwrap();
        assert_eq!(single.fingerprint(), "singletons");
        assert_eq!(single.targets(2, &all), (vec![3, 4, 5], vec![]));
        assert!(Supernodes::new(vec![vec![2, 3], vec![3, 4]]).is_err());
        assert!(Supernodes::new(vec![vec![2], vec![]]).is_err());
    }

    #[test]
    fn supernode_must_cover_the_peers() {
        let dir = std::env::temp_dir().join(format!("dl-cfgsuper-{}", std::process::id()));
        project(&dir);
        let ok = write(&format!(
            "id = 1\nworker_addr = [\"a:1\", \"b:1\", \"c:1\"]\nsupernode = [[1, 2], [3]]\n{}",
            base(&dir)
        ));
        assert!(Config::load(&ok).is_ok());
        // a peer left out of the partition is refused
        let missing = write(&format!(
            "id = 1\nworker_addr = [\"a:1\", \"b:1\", \"c:1\"]\nsupernode = [[1, 2]]\n{}",
            base(&dir)
        ));
        assert!(Config::load(&missing).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn central_keys_are_rejected() {
        let dir = std::env::temp_dir().join(format!("dl-cfgproj2-{}", std::process::id()));
        project(&dir);
        for old in [
            "protocol = \"v4\"\n",
            "protocol = \"p2p\"\n",
            "manager_addr = \"m:1\"\n",
            "workers = 2\n",
            "listen = \"0.0.0.0:1\"\n",
            "t = 0.1\n",
        ] {
            let p = write(&format!(
                "id = 1\nworker_addr = [\"a:1\"]\n{old}{}",
                base(&dir)
            ));
            assert!(Config::load(&p).is_err(), "accepted obsolete key {old:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_key_is_rejected() {
        let dir = std::env::temp_dir().join(format!("dl-cfgunk-{}", std::process::id()));
        project(&dir);
        let p = write(&format!(
            "id = 1\nworker_addr = [\"a:1\"]\nbogus = 1\n{}",
            base(&dir)
        ));
        let err = Config::load(&p).err().expect("config should be rejected");
        let msg = format!("{err:#}");
        assert!(msg.contains("bogus"), "{msg}");
        assert!(msg.contains(&p.display().to_string()), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn wrong_type_is_rejected() {
        let dir = std::env::temp_dir().join(format!("dl-cfgtype-{}", std::process::id()));
        project(&dir);
        let p = write(&format!(
            "id = 1\nworker_addr = [\"a:1\"]\nn = \"eight\"\n{}",
            base(&dir)
        ));
        let err = Config::load(&p).err().expect("config should be rejected");
        assert!(format!("{err:#}").contains(&p.display().to_string()));
        // worker_addr is a list of addresses, not a scalar
        let p = write(&format!("id = 1\nworker_addr = \"a:1\"\n{}", base(&dir)));
        let err = Config::load(&p).err().expect("config should be rejected");
        assert!(format!("{err:#}").contains(&p.display().to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_are_kept() {
        let dir = std::env::temp_dir().join(format!("dl-cfgdef-{}", std::process::id()));
        project(&dir);
        let p = write(&format!("id = 1\nworker_addr = [\"a:1\"]\n{}", base(&dir)));
        let c = Config::load(&p).unwrap();
        assert_eq!(c.n, 8);
        let p = write(&format!(
            "id = 1\nworker_addr = [\"a:1\"]\nn = 4\n{}",
            base(&dir)
        ));
        assert_eq!(Config::load(&p).unwrap().n, 4);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validation_rules_are_kept() {
        let dir = std::env::temp_dir().join(format!("dl-cfgrules-{}", std::process::id()));
        project(&dir);
        let err = |body: String| Config::load(&write(&body)).is_err();
        let b = base(&dir);
        // id >= 1, n >= 1, worker_addr for every node, id within it
        assert!(err(format!("id = 0\nworker_addr = [\"a:1\"]\n{b}")));
        assert!(err(format!("id = 1\nworker_addr = [\"a:1\"]\nn = 0\n{b}")));
        assert!(err(format!("id = 1\n{b}")));
        assert!(err(format!(
            "id = 3\nworker_addr = [\"a:1\", \"b:1\"]\n{b}"
        )));
        // lakefile.toml and the .dlake must exist
        assert!(err(
            "id = 1\nworker_addr = [\"a:1\"]\nlean_project = \"/nonexistent-dl\"\nlean_dag = \"x.dlake\"\n"
                .into()
        ));
        // every peer must be in the partition exactly once
        assert!(err(format!(
            "id = 1\nworker_addr = [\"a:1\", \"b:1\", \"c:1\"]\nsupernode = [[1, 2]]\n{b}"
        )));
        assert!(err(format!(
            "id = 1\nworker_addr = [\"a:1\"]\nsupernode = [[1, 2]]\n{b}"
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
