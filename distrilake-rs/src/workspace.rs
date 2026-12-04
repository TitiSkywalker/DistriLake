//! A worker's view of the Lean project: where sources and outputs live, how to call `lean`.
//!
//! Outputs follow Lake's layout, so a finished workspace is a normal Lake build directory:
//!   <root>/.lake/build/lib/lean/A/B.olean (+ .olean.private / .olean.server), .ilean
//!   <root>/.lake/build/ir/A/B.c
//! Imports of the project's dependencies (Mathlib, ...) are found through LEAN_PATH, built
//! from <root>/.lake/packages/*/.lake/build/lib/lean (prebuilt on every node).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

/// Library names, and for each its `-D` options.
type LibOptions = (Vec<String>, BTreeMap<String, Vec<String>>);

pub struct Workspace {
    pub root: PathBuf,
    pub lean: PathBuf,
    pub build: PathBuf,
    /// run each compile under `perf stat` and record its instructions (`--measure`)
    measure: bool,
    lean_path: String,
    /// `-D` options per library (lakefile.toml `leanOptions`)
    options: BTreeMap<String, Vec<String>>,
    pub libs: Vec<String>,
}

pub struct Compiled {
    pub rc: i32,
    pub log: Vec<u8>,
    /// end-to-end instructions of the `lean` process, all threads: w(v) = instr_u + instr_k.
    /// None unless the workspace measures (scheduling takes w(v) from COSTS.json, not from here).
    pub instr_u: Option<u64>,
    pub instr_k: Option<u64>,
    pub seconds: f64,
    pub files: Vec<PathBuf>,
}

impl Workspace {
    pub fn open(root: &Path, lean: &Path, measure: bool) -> Result<Workspace> {
        let root = root
            .canonicalize()
            .with_context(|| format!("workspace {}", root.display()))?;
        let build = root.join(".lake/build");
        let mut paths = Vec::new();
        if let Ok(rd) = std::fs::read_dir(root.join(".lake/packages")) {
            let mut pkgs: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
            pkgs.sort();
            for p in pkgs {
                let lib = p.join(".lake/build/lib/lean");
                if lib.is_dir() {
                    paths.push(lib.to_string_lossy().into_owned());
                }
            }
        }
        paths.push(build.join("lib/lean").to_string_lossy().into_owned());
        let (libs, options) = lakefile_libs(&root)?;
        Ok(Workspace {
            lean: lean.to_path_buf(),
            lean_path: paths.join(":"),
            build,
            measure,
            options,
            libs,
            root,
        })
    }

    fn lib_of(&self, module: &str) -> Option<&String> {
        self.libs
            .iter()
            .filter(|l| module == l.as_str() || module.starts_with(&format!("{l}.")))
            .max_by_key(|l| l.len())
    }

    fn rel(module: &str) -> String {
        module.replace('.', "/")
    }

    pub fn source(&self, module: &str) -> PathBuf {
        self.root.join(format!("{}.lean", Self::rel(module)))
    }

    /// Is the module's olean here — built on this node, or written to a disk it shares?
    /// Used when a supernode companion is told that a bundle is available without a transfer.
    pub fn has_module(&self, module: &str) -> bool {
        self.build
            .join(format!("lib/lean/{}.olean", Self::rel(module)))
            .is_file()
    }

    /// Compile one module with `lean`; when measuring, under `perf stat` to count its instructions.
    pub fn compile(&self, module: &str) -> Result<Compiled> {
        let rel = Self::rel(module);
        let olean = self.build.join(format!("lib/lean/{rel}.olean"));
        let ilean = self.build.join(format!("lib/lean/{rel}.ilean"));
        let c = self.build.join(format!("ir/{rel}.c"));
        for f in [&olean, &c] {
            std::fs::create_dir_all(f.parent().unwrap())?;
        }
        let perf = std::env::temp_dir().join(format!(
            "dl-{}-{}.perf",
            std::process::id(),
            rel.replace('/', "_")
        ));
        let mut cmd = if self.measure {
            let mut c = Command::new("perf");
            c.args(["stat", "-x,", "-e", "instructions:u,instructions:k", "-o"])
                .arg(&perf)
                .arg("--");
            c.arg(&self.lean);
            c
        } else {
            Command::new(&self.lean)
        };
        if let Some(lib) = self.lib_of(module) {
            for o in &self.options[lib] {
                cmd.arg("-D").arg(o);
            }
        }
        cmd.arg(self.source(module))
            .arg("-o")
            .arg(&olean)
            .arg("-i")
            .arg(&ilean)
            .arg("-c")
            .arg(&c);
        cmd.env("LEAN_PATH", &self.lean_path)
            .current_dir(&self.root);
        let t = std::time::Instant::now();
        let out = if self.measure {
            cmd.output()
                .context("running perf stat -- lean (is perf installed?)")?
        } else {
            cmd.output()
                .with_context(|| format!("running {}", self.lean.display()))?
        };
        let seconds = t.elapsed().as_secs_f64();
        let (instr_u, instr_k) = if self.measure {
            let text = std::fs::read_to_string(&perf).unwrap_or_default();
            let _ = std::fs::remove_file(&perf);
            let (u, k) = parse_perf(&text);
            // a missing counter must not be logged as 0 instructions
            match (u, k) {
                (Some(u), Some(k)) => (Some(u), Some(k)),
                _ => bail!(
                    "--measure: perf stat gave no instruction counts for {module} \
                     (hardware counters unavailable? check kernel.perf_event_paranoid):\n{text}"
                ),
            }
        } else {
            (None, None)
        };
        let mut log = out.stdout;
        log.extend_from_slice(&out.stderr);
        let rc = out.status.code().unwrap_or(1);
        let files = [
            olean.clone(),
            olean.with_extension("olean.private"),
            olean.with_extension("olean.server"),
            ilean,
            c,
        ]
        .into_iter()
        .filter(|f| f.exists())
        .collect();
        Ok(Compiled {
            rc,
            log,
            instr_u,
            instr_k,
            seconds,
            files,
        })
    }
}

/// instructions:u and instructions:k from `perf stat -x,` output; None for a counter that is
/// absent or "<not supported>" / "<not counted>".
pub fn parse_perf(text: &str) -> (Option<u64>, Option<u64>) {
    let (mut u, mut k) = (None, None);
    for l in text.lines() {
        let f: Vec<&str> = l.split(',').collect();
        if f.len() > 2 {
            let v = f[0].trim().parse::<u64>().ok();
            match f[2].trim() {
                "instructions:u" => u = v,
                "instructions:k" => k = v,
                _ => {}
            }
        }
    }
    (u, k)
}

/// Library names and their `leanOptions`, per library. (as `name=value` for `-D`) from lakefile.toml.
fn lakefile_libs(root: &Path) -> Result<LibOptions> {
    let path = root.join("lakefile.toml");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("{} (only lakefile.toml is supported)", path.display()))?;
    let v: toml::Value = toml::from_str(&text)?;
    let global = v
        .get("leanOptions")
        .and_then(|o| o.as_table())
        .cloned()
        .unwrap_or_default();
    let mut libs = Vec::new();
    let mut opts = BTreeMap::new();
    for lib in v
        .get("lean_lib")
        .and_then(|l| l.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
    {
        let name = lib
            .get("name")
            .and_then(|n| n.as_str())
            .context("lean_lib without name")?
            .to_string();
        let mut o = global.clone();
        if let Some(t) = lib.get("leanOptions").and_then(|o| o.as_table()) {
            o.extend(t.clone());
        }
        let mut flags = Vec::new();
        for (k, val) in o {
            let s = match val {
                toml::Value::Boolean(b) => b.to_string(),
                toml::Value::Integer(i) => i.to_string(),
                toml::Value::String(s) => s,
                other => bail!("unsupported leanOptions value {k} = {other}"),
            };
            flags.push(format!("{k}={s}"));
        }
        opts.insert(name.clone(), flags);
        libs.push(name);
    }
    Ok((libs, opts))
}

#[cfg(test)]
mod tests {
    use super::parse_perf;

    #[test]
    fn perf_counts() {
        let ok = "# started on ...\n\n161871,,instructions:u,411350,100.00,,\n613888,,instructions:k,411350,100.00,,\n";
        assert_eq!(parse_perf(ok), (Some(161871), Some(613888)));
        let unsupported = "<not supported>,,instructions:u,0,100.00,,\n<not supported>,,instructions:k,0,100.00,,\n";
        assert_eq!(parse_perf(unsupported), (None, None));
        assert_eq!(parse_perf(""), (None, None));
    }
}
