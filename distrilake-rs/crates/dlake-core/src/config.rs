//! The per-node `config.toml` of `dlake check` and `dlake build` (theory/design.md).
//!
//! ```toml
//! protocol = "v4"                   # v1..v4 = the protocol numbers
//! id = 1                            # 1-based: v1-v3 node 1 is the manager, workers 2..N+1;
//!                                   #          v4 node ids are 1..N
//! manager_addr = "10.0.0.1:8765"    # v1-v3 workers: where the manager listens
//! worker_addr = ["10.0.0.2:8765"]   # v4: every node's address, index order (own entry = bind)
//! secret_key = "..."                # optional shared secret (not encryption)
//!
//! lean_project = "/path/to/project"
//! lean_dag = "/path/to/project.dlake"
//! save_trace = "/path/to/run.dtrace"   # optional; holds the merged trace of the whole run
//!
//! workers = 8                       # v1-v3 manager: how many workers to wait for;
//!                                   # a v1-v3 worker may set it too, to bound its id 2..=N+1
//! listen = "0.0.0.0:8765"           # v1-v3 manager: bind address (default 0.0.0.0:8765)
//! n = 8                             # v2-v4: jobs per node (v1 is 1)
//! t = 0.1                           # v3: scheduling window, seconds
//! lean = "/path/to/lean"            # default: $LEAN, else `lean` on PATH
//! ```
//!
//! An unknown key is an error. Role-specific keys are checked where they matter
//! (`worker_addr` only for v4; `manager_addr` and `listen` only for v1-v3); a key the
//! protocol does not use (`t` on v1/v2, `listen` on a worker) is accepted and ignored.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};
use serde::Deserialize;

pub struct Config {
    pub protocol: u32,
    pub id: usize,
    pub manager: Option<String>,
    pub peers: Vec<String>,
    pub secret: Option<String>,
    pub project: PathBuf,
    pub dlake: PathBuf,
    pub trace: Option<PathBuf>,
    pub workers: Option<usize>,
    pub listen: Option<String>,
    pub n: usize,
    pub t: f64,
    pub lean: Option<PathBuf>,
    pub supernodes: Supernodes,
}

/// The file as written: one field per TOML key, in the file's own types.
///
/// `deny_unknown_fields` turns a key no protocol reads into an error, and the required
/// fields without a default make a missing `protocol`, `id`, `lean_project` or `lean_dag`
/// an error; serde reports both, and the wrong types, from here.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    protocol: String,
    id: usize,
    #[serde(default)]
    manager_addr: Option<String>,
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
    workers: Option<usize>,
    #[serde(default)]
    listen: Option<String>,
    #[serde(default)]
    n: Option<usize>,
    #[serde(default)]
    t: Option<f64>,
    #[serde(default)]
    lean: Option<String>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let raw: Raw = toml::from_str(&text)
            .with_context(|| format!("{}: not a valid config", path.display()))?;
        let protocol = raw
            .protocol
            .trim_start_matches('v')
            .parse::<u32>()
            .with_context(|| format!("{}: protocol must be \"v1\"..\"v4\"", path.display()))?;
        ensure!(
            (1..=4).contains(&protocol),
            "{}: unsupported protocol v{protocol}",
            path.display()
        );
        // groups of nodes that share one disk (theory/protocol.md, "One Shortcut: Shared Disk")
        let supernodes = match raw.supernode {
            None => Supernodes::implicit(),
            Some(groups) => Supernodes::new(groups).with_context(|| path.display().to_string())?,
        };
        let cfg = Config {
            protocol,
            id: raw.id,
            manager: raw.manager_addr,
            peers: raw.worker_addr,
            secret: raw.secret_key.filter(|s| !s.is_empty()),
            project: PathBuf::from(raw.lean_project),
            dlake: PathBuf::from(raw.lean_dag),
            trace: raw.save_trace.map(PathBuf::from),
            workers: raw.workers,
            listen: raw.listen,
            // v1 has one job per node by definition; the others default to 8
            n: raw.n.unwrap_or(if protocol == 1 { 1 } else { 8 }),
            t: raw.t.unwrap_or(0.1),
            lean: raw.lean.map(PathBuf::from),
            supernodes,
        };
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            self.id >= 1,
            "id is 1-based (v1-v3: 1 = manager, 2..N+1 = workers; v4: 1..N)"
        );
        ensure!(
            self.project.join("lakefile.toml").is_file(),
            "{}: no lakefile.toml",
            self.project.display()
        );
        ensure!(
            self.dlake.is_file(),
            "lean_dag {} does not exist",
            self.dlake.display()
        );
        ensure!(self.n >= 1, "n must be at least 1");
        ensure!(self.t >= 0.0, "t must not be negative");
        match self.protocol {
            1..=3 => {
                ensure!(self.peers.is_empty(), "worker_addr is for protocol v4 only");
                if self.id == 1 {
                    ensure!(
                        self.manager.is_none(),
                        "the manager does not dial manager_addr"
                    );
                    let w = self.workers.context("the v1-v3 manager needs `workers`")?;
                    ensure!(w >= 1, "workers must be at least 1");
                    ensure!(self.protocol != 1 || self.n == 1, "protocol v1 has n = 1");
                } else {
                    ensure!(self.manager.is_some(), "a v1-v3 worker needs manager_addr");
                    // a worker may carry the manager's count too, to check its own id
                    if let Some(w) = self.workers {
                        ensure!(
                            self.id >= 2 && self.id <= w.saturating_add(1),
                            "worker id must be 2..=N+1 (workers = {w})"
                        );
                    }
                    ensure!(self.protocol != 1 || self.n == 1, "protocol v1 has n = 1");
                }
            }
            _ => {
                ensure!(self.manager.is_none(), "protocol v4 has no manager_addr");
                ensure!(
                    self.workers.is_none() && self.listen.is_none(),
                    "workers/listen are for v1-v3"
                );
                ensure!(
                    !self.peers.is_empty(),
                    "protocol v4 needs worker_addr (every node's address)"
                );
                ensure!(
                    self.id <= self.peers.len(),
                    "id {} but worker_addr lists {} nodes",
                    self.id,
                    self.peers.len()
                );
            }
        }
        if let Some(groups) = self.supernodes.explicit() {
            let ids: Vec<usize> = groups.iter().flatten().copied().collect();
            let got: std::collections::BTreeSet<usize> = ids.iter().copied().collect();
            match self.protocol {
                1..=3 => {
                    ensure!(
                        !got.contains(&1),
                        "the v1-v3 manager does not compile: keep it out of supernode"
                    );
                    if self.id == 1 {
                        let w = self.workers.unwrap_or(0);
                        // the partition must be exactly 2..=w+1; compare by iterating, so a
                        // large `workers` cannot materialise that whole range
                        ensure!(
                            got.iter().copied().eq(2..=w + 1),
                            "supernode must list every worker 2..={} exactly once",
                            w + 1
                        );
                    } else {
                        ensure!(
                            got.contains(&self.id),
                            "this node (id {}) is not in any supernode group",
                            self.id
                        );
                    }
                }
                _ => {
                    let want: std::collections::BTreeSet<usize> = (1..=self.peers.len()).collect();
                    ensure!(
                        got == want,
                        "supernode must list every peer 1..={} exactly once",
                        self.peers.len()
                    );
                }
            }
        }
        Ok(())
    }

    pub fn is_manager(&self) -> bool {
        self.protocol <= 3 && self.id == 1
    }

    pub fn worker_count(&self) -> usize {
        self.workers.unwrap_or(self.peers.len())
    }

    pub fn listen_addr(&self) -> String {
        self.listen.clone().unwrap_or_else(|| "0.0.0.0:8765".into())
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

    #[test]
    fn v4_peer_ok_and_v1_worker_ok() {
        let dir = std::env::temp_dir().join(format!("dl-cfgproj-{}", std::process::id()));
        project(&dir);
        let p = write(&format!(
            "protocol = \"v4\"\nid = 2\nworker_addr = [\"a:1\", \"b:1\"]\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(), dir.display()
        ));
        let c = Config::load(&p).unwrap();
        assert_eq!((c.protocol, c.id, c.n), (4, 2, 8));

        let p = write(&format!(
            "protocol = \"v3\"\nid = 3\nmanager_addr = \"m:1\"\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\nn = 4\n",
            dir.display(), dir.display()
        ));
        let c = Config::load(&p).unwrap();
        assert_eq!((c.id, c.n), (3, 4));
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
    fn supernode_must_cover_the_workers() {
        let dir = std::env::temp_dir().join(format!("dl-cfgsuper-{}", std::process::id()));
        project(&dir);
        let ok = write(&format!(
            "protocol = \"v2\"\nid = 1\nworkers = 3\nsupernode = [[2, 3], [4]]\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(), dir.display()
        ));
        assert!(Config::load(&ok).is_ok());
        // a worker left out of the partition is refused
        let missing = write(&format!(
            "protocol = \"v2\"\nid = 1\nworkers = 3\nsupernode = [[2, 3]]\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(), dir.display()
        ));
        assert!(Config::load(&missing).is_err());
        // the manager does not compile, so it cannot share a disk with workers
        let manager = write(&format!(
            "protocol = \"v2\"\nid = 1\nworkers = 3\nsupernode = [[1, 2], [3], [4]]\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(), dir.display()
        ));
        assert!(Config::load(&manager).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_wrong_role_keys() {
        let dir = std::env::temp_dir().join(format!("dl-cfgproj2-{}", std::process::id()));
        project(&dir);
        // a v4 peer must not have a manager_addr
        let p = write(&format!(
            "protocol = \"v4\"\nid = 1\nmanager_addr = \"m:1\"\nworker_addr = [\"a:1\"]\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(), dir.display()
        ));
        assert!(Config::load(&p).is_err());
        // an unknown key is an error
        let p = write(&format!(
            "protocol = \"v2\"\nid = 2\nmanager_addr = \"m:1\"\nbogus = 1\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(), dir.display()
        ));
        assert!(Config::load(&p).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unknown_key_is_rejected() {
        let dir = std::env::temp_dir().join(format!("dl-cfgunk-{}", std::process::id()));
        project(&dir);
        let p = write(&format!(
            "protocol = \"v3\"\nid = 2\nmanager_addr = \"m:1\"\nbogus = 1\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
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
        // n is a count: a string must be a type error, not silently dropped
        let p = write(&format!(
            "protocol = \"v3\"\nid = 2\nmanager_addr = \"m:1\"\nn = \"eight\"\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        ));
        let err = Config::load(&p).err().expect("config should be rejected");
        let msg = format!("{err:#}");
        assert!(msg.contains(&p.display().to_string()), "{msg}");
        // the same for a scalar where worker_addr wants an array
        let p = write(&format!(
            "protocol = \"v4\"\nid = 1\nworker_addr = \"a:1\"\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        ));
        let err = Config::load(&p).err().expect("config should be rejected");
        let msg = format!("{err:#}");
        assert!(msg.contains(&p.display().to_string()), "{msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_worker_may_carry_workers_to_bound_its_id() {
        let dir = std::env::temp_dir().join(format!("dl-cfgw-{}", std::process::id()));
        project(&dir);
        // a v1-v3 worker may carry the manager's count: its id must fall in 2..=N+1
        let p = write(&format!(
            "protocol = \"v3\"\nid = 3\nmanager_addr = \"m:1\"\nworkers = 4\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        ));
        let c = Config::load(&p).unwrap();
        assert_eq!((c.id, c.worker_count()), (3, 4));
        let p = write(&format!(
            "protocol = \"v3\"\nid = 7\nmanager_addr = \"m:1\"\nworkers = 4\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        ));
        assert!(Config::load(&p).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn defaults_are_kept() {
        let dir = std::env::temp_dir().join(format!("dl-cfgdef-{}", std::process::id()));
        project(&dir);
        // v1 is one job per node by definition, and t defaults to 0.1
        let p = write(&format!(
            "protocol = \"v1\"\nid = 1\nworkers = 2\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        ));
        let c = Config::load(&p).unwrap();
        assert_eq!((c.n, c.t), (1, 0.1));
        // every other protocol defaults to 8 jobs per node
        let p = write(&format!(
            "protocol = \"v2\"\nid = 2\nmanager_addr = \"m:1\"\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        ));
        let c = Config::load(&p).unwrap();
        assert_eq!((c.n, c.t), (8, 0.1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_rules_are_kept() {
        let dir = std::env::temp_dir().join(format!("dl-cfgrules-{}", std::process::id()));
        project(&dir);
        let err = |body: String| Config::load(&write(&body)).is_err();
        let v3 = format!(
            "lean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        );
        // protocol v1..v4, id >= 1, n >= 1, t >= 0
        assert!(err(format!(
            "protocol = \"v5\"\nid = 2\nmanager_addr = \"m:1\"\n{v3}"
        )));
        assert!(err(format!(
            "protocol = \"x1\"\nid = 2\nmanager_addr = \"m:1\"\n{v3}"
        )));
        assert!(err(format!(
            "protocol = \"v3\"\nid = 0\nmanager_addr = \"m:1\"\n{v3}"
        )));
        assert!(err(format!(
            "protocol = \"v3\"\nid = 2\nmanager_addr = \"m:1\"\nn = 0\n{v3}"
        )));
        assert!(err(format!(
            "protocol = \"v3\"\nid = 2\nmanager_addr = \"m:1\"\nt = -0.5\n{v3}"
        )));
        // lakefile.toml and the .dlake must exist
        assert!(err(format!(
            "protocol = \"v3\"\nid = 2\nmanager_addr = \"m:1\"\nlean_project = \"/nonexistent-dl\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display()
        )));
        assert!(err(format!(
            "protocol = \"v3\"\nid = 2\nmanager_addr = \"m:1\"\nlean_project = \"{}\"\nlean_dag = \"{}/gone.dlake\"\n",
            dir.display(),
            dir.display()
        )));
        // a v1 manager has n = 1, and the v1-v3 manager needs `workers`
        assert!(err(format!(
            "protocol = \"v1\"\nid = 1\nworkers = 2\nn = 2\n{v3}"
        )));
        assert!(err(format!("protocol = \"v3\"\nid = 1\n{v3}")));
        // v4: addresses for every node, no manager_addr, id within them, no workers/listen
        assert!(err(format!("protocol = \"v4\"\nid = 1\n{v3}")));
        assert!(err(format!(
            "protocol = \"v4\"\nid = 3\nworker_addr = [\"a:1\", \"b:1\"]\n{v3}"
        )));
        assert!(err(format!(
            "protocol = \"v4\"\nid = 1\nworker_addr = [\"a:1\"]\nlisten = \"0.0.0.0:1\"\n{v3}"
        )));
        assert!(err(format!(
            "protocol = \"v4\"\nid = 1\nmanager_addr = \"m:1\"\nworker_addr = [\"a:1\"]\n{v3}"
        )));
        // a v1-v3 worker must be in the partition it is given
        assert!(err(format!(
            "protocol = \"v2\"\nid = 3\nmanager_addr = \"m:1\"\nsupernode = [[2, 4]]\n{v3}"
        )));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_huge_workers_count_does_not_allocate_the_partition() {
        let dir = std::env::temp_dir().join(format!("dl-cfghuge-{}", std::process::id()));
        project(&dir);
        // the manager compares the partition with 2..=w+1 without building it
        let p = write(&format!(
            "protocol = \"v2\"\nid = 1\nworkers = 9223372036854775807\nsupernode = [[2, 3]]\nlisten = \"127.0.0.1:1\"\nlean_project = \"{}\"\nlean_dag = \"{}/p.dlake\"\n",
            dir.display(),
            dir.display()
        ));
        assert!(Config::load(&p).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
