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
//! workers = 8                       # v1-v3 manager: how many workers to wait for
//! listen = "0.0.0.0:8765"           # v1-v3 manager: bind address (default 0.0.0.0:8765)
//! n = 8                             # v2-v4: jobs per node (v1 is 1)
//! t = 0.1                           # v3: scheduling window, seconds
//! measure = false                   # run each compile under perf stat
//! lean = "/path/to/lean"            # default: $LEAN, else `lean` on PATH
//! ```
//!
//! A key not used by the node's protocol is an error, so a config written for another
//! protocol cannot be started silently in the wrong role.

use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};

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
    pub measure: bool,
    pub lean: Option<PathBuf>,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let v: toml::Value =
            toml::from_str(&text).with_context(|| format!("{}: not TOML", path.display()))?;
        let table = v
            .as_table()
            .with_context(|| format!("{}: not a table", path.display()))?;
        let known = [
            "protocol",
            "id",
            "manager_addr",
            "worker_addr",
            "secret_key",
            "lean_project",
            "lean_dag",
            "save_trace",
            "workers",
            "listen",
            "n",
            "t",
            "measure",
            "lean",
        ];
        for k in table.keys() {
            ensure!(
                known.contains(&k.as_str()),
                "{}: unknown key {k:?}",
                path.display()
            );
        }
        let protocol = match v.get("protocol").and_then(|p| p.as_str()) {
            Some(s) => s.trim_start_matches('v').parse::<u32>().ok(),
            None => None,
        }
        .with_context(|| format!("{}: protocol must be \"v1\"..\"v4\"", path.display()))?;
        ensure!(
            (1..=4).contains(&protocol),
            "{}: unsupported protocol v{protocol}",
            path.display()
        );
        let int = |k: &str| -> Result<Option<usize>> {
            v.get(k)
                .map(|x| x.as_integer().map(|i| i as usize).context("integer"))
                .transpose()
        };
        let str_opt =
            |k: &str| -> Option<String> { v.get(k).and_then(|x| x.as_str()).map(str::to_string) };
        let cfg = Config {
            protocol,
            id: int("id")?.with_context(|| format!("{}: id is required", path.display()))?,
            manager: str_opt("manager_addr"),
            peers: v
                .get("worker_addr")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default(),
            secret: str_opt("secret_key").filter(|s| !s.is_empty()),
            project: PathBuf::from(
                str_opt("lean_project")
                    .with_context(|| format!("{}: lean_project is required", path.display()))?,
            ),
            dlake: PathBuf::from(
                str_opt("lean_dag")
                    .with_context(|| format!("{}: lean_dag is required", path.display()))?,
            ),
            trace: str_opt("save_trace").map(PathBuf::from),
            workers: int("workers")?,
            listen: str_opt("listen"),
            // v1 has one job per node by definition; the others default to 8
            n: int("n")?.unwrap_or(if protocol == 1 { 1 } else { 8 }),
            t: v.get("t")
                .map(|x| x.as_float().context("number"))
                .transpose()?
                .unwrap_or(0.1),
            measure: v.get("measure").and_then(|x| x.as_bool()).unwrap_or(false),
            lean: str_opt("lean").map(PathBuf::from),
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
                    ensure!(self.workers.is_none(), "`workers` is for the manager only");
                    if let Some(w) = self.workers {
                        ensure!(
                            self.id >= 2 && self.id <= w + 1,
                            "worker id must be 2..=N+1"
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
}
