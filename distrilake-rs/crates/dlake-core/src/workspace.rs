//! A node's view of the Lean project: where sources and outputs live, how to call `lean`.
//!
//! Outputs follow Lake's layout, so a finished workspace is a normal Lake build directory:
//!   <root>/.lake/build/lib/lean/A/B.olean (+ .olean.private / .olean.server), .ilean, .trace
//!   <root>/.lake/build/ir/A/B.c
//! Imports of dependency packages such as Mathlib are found through LEAN_PATH, built
//! from <root>/.lake/packages/*/.lake/build/lib/lean (prebuilt on every node).

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};

/// One `lean_lib` declaration of the lakefile: the modules it contributes to a build.
#[derive(Clone, Debug)]
pub struct LeanLib {
    pub name: String,
    /// Lake `globs`; empty means one single-module glob per root (`effective_globs`).
    pub globs: Vec<String>,
    /// Lake `roots`; empty means `[name]` (`effective_roots`).
    pub roots: Vec<String>,
    /// `-D` options for this library.
    pub options: Vec<String>,
}

impl LeanLib {
    /// The library's roots as Lake evaluates them: `roots`, or the library's own name.
    pub fn effective_roots(&self) -> Vec<String> {
        if self.roots.is_empty() {
            vec![self.name.clone()]
        } else {
            self.roots.clone()
        }
    }

    /// The library's globs as Lake evaluates them: `globs`, or one single-module glob per root.
    pub fn effective_globs(&self) -> Vec<String> {
        if self.globs.is_empty() {
            self.effective_roots()
        } else {
            self.globs.clone()
        }
    }
}

/// Does a Lake glob match this module? `X.+` selects the proper submodules of X, `X.*` selects X
/// and all of its submodules, and anything else selects that module itself.
pub(crate) fn glob_matches(glob: &str, module: &str) -> bool {
    if let Some(pre) = glob.strip_suffix(".+") {
        module.starts_with(&format!("{pre}."))
    } else if let Some(pre) = glob.strip_suffix(".*") {
        module == pre || module.starts_with(&format!("{pre}."))
    } else {
        glob == module
    }
}

#[derive(Clone)]
pub struct Workspace {
    pub root: PathBuf,
    pub lean: PathBuf,
    /// The Lake of the same toolchain: module builds go through it so they produce the `.trace`
    /// files later `lake build` and `lake comparator` use to see the outputs as up to date.
    pub lake: PathBuf,
    pub build: PathBuf,
    /// where the project's sources live: <root>, or <root>/<srcDir> when lakefile.toml sets one
    pub src_root: PathBuf,
    lean_path: String,
    /// the lakefile's libraries, with roots, globs and `-D` options
    pub libraries: Vec<LeanLib>,
    /// lakefile.toml `moreLeanArgs`, passed to every compile
    more_args: Vec<String>,
    /// lakefile.toml `defaultTargets`; None builds every library
    pub default_targets: Option<Vec<String>>,
    /// library names, hashed into the project fingerprint
    pub libs: Vec<String>,
}

pub struct Compiled {
    pub rc: i32,
    pub log: Vec<u8>,
    pub seconds: f64,
    pub files: Vec<PathBuf>,
}

impl Workspace {
    pub fn open(root: &Path, lean: &Path) -> Result<Workspace> {
        let root = root
            .canonicalize()
            .with_context(|| format!("workspace {}", root.display()))?;
        let build = root.join(".lake/build");
        let lake = {
            let name = format!("lake{}", std::env::consts::EXE_SUFFIX);
            let sibling = lean.with_file_name(&name);
            if sibling.is_file() {
                sibling
            } else {
                PathBuf::from(name)
            }
        };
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
        let Lakefile {
            libraries,
            src_root,
            more_args,
            default_targets,
        } = lakefile_specs(&root)?;
        let libs = libraries.iter().map(|l| l.name.clone()).collect();
        Ok(Workspace {
            src_root,
            lean: lean.to_path_buf(),
            lake,
            lean_path: paths.join(":"),
            build,
            libs,
            libraries,
            default_targets,
            more_args,
            root,
        })
    }

    /// The project DAG Lake builds: the target libraries' roots/globs and the project-local
    /// import closure of their modules. Sources are resolved against `src_root` (`srcDir`).
    pub fn dag(&self, lean: Option<&Path>) -> Result<crate::dag::Dag> {
        crate::dag::Dag::from_sources(
            &self.src_root,
            &self.libraries,
            self.default_targets.as_deref(),
            lean,
        )
    }

    /// The library that owns `module`: an explicit root, else the most specific glob. Without
    /// globs, a library owns its roots and the modules under them (Lake's default).
    fn lib_of(&self, module: &str) -> Option<&LeanLib> {
        let mut best: Option<(&LeanLib, usize)> = None;
        for lib in &self.libraries {
            if lib.roots.iter().any(|r| r == module) {
                best = Some((lib, usize::MAX)); // an explicit root beats any glob
                continue;
            }
            for g in &lib.globs {
                if glob_matches(g, module) && best.is_none_or(|(_, b)| g.len() > b) {
                    best = Some((lib, g.len()));
                }
            }
        }
        if let Some((lib, _)) = best {
            return Some(lib);
        }
        self.libraries
            .iter()
            .filter(|l| l.globs.is_empty())
            .filter(|l| {
                l.effective_roots()
                    .iter()
                    .any(|r| module == r || module.starts_with(&format!("{r}.")))
            })
            .max_by_key(|l| {
                l.effective_roots()
                    .iter()
                    .map(String::len)
                    .max()
                    .unwrap_or(0)
            })
    }

    fn rel(module: &str) -> String {
        module.replace('.', "/")
    }

    /// Everything besides a module's own source that changes what compiling it produces or
    /// measures: the compiler invocation, the lakefile's settings, the toolchain, and the
    /// dependency packages' manifests (which pin what those packages are).
    pub fn settings(&self) -> String {
        let mut s = String::new();
        for lib in &self.libraries {
            s.push_str(&lib.name);
            s.push('=');
            s.push_str(&lib.options.join(","));
            s.push(';');
        }
        s.push_str(&self.more_args.join(","));
        // the toolchain decides how the same source elaborates
        s.push_str(&self.lean.to_string_lossy());
        if let Ok(t) = std::fs::read_to_string(self.root.join("lean-toolchain")) {
            s.push_str(t.trim());
        }
        for name in ["lakefile.toml", "lakefile.lean", "lake-manifest.json"] {
            if let Ok(t) = std::fs::read_to_string(self.root.join(name)) {
                s.push(';');
                s.push_str(name);
                s.push('=');
                s.push_str(&t);
            }
        }
        let pkgs = self.root.join(".lake/packages");
        if let Ok(rd) = std::fs::read_dir(&pkgs) {
            let mut names: Vec<String> = rd
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            for name in names {
                for f in ["lake-manifest.json", "lean-toolchain"] {
                    if let Ok(t) = std::fs::read_to_string(pkgs.join(&name).join(f)) {
                        s.push_str(&format!(";pkg/{name}/{f}={t}"));
                    }
                }
            }
        }
        s
    }

    pub fn source(&self, module: &str) -> PathBuf {
        self.src_root.join(format!("{}.lean", Self::rel(module)))
    }

    /// Is the module's olean here — built on this node, or written to a disk it shares?
    /// Used when a supernode companion is told that a bundle is available without a transfer.
    /// The main olean is installed last in a bundle, after every other file, so its presence
    /// also means the whole bundle is there.
    pub fn has_module(&self, module: &str) -> bool {
        self.build
            .join(format!("lib/lean/{}.olean", Self::rel(module)))
            .is_file()
    }

    /// The paths that make up a module's bundle, the main olean last. Whether a path exists is
    /// left to the caller: sidecars exist only for module-system files.
    ///
    /// The `.hash` files are Lake's cached artifact hashes. Lake trusts them by default, so a
    /// bundle must carry them just like the artifacts themselves: leaving a stale hash from an
    /// older build beside a newly installed `.olean` makes Lake recompute a different input
    /// trace and rebuild dependencies that are already current. The `.olean` itself is installed
    /// last so it remains the completion marker for the whole bundle.
    fn bundle_paths(&self, module: &str) -> Vec<PathBuf> {
        let rel = Self::rel(module);
        let with_hash = |p: PathBuf| {
            let mut name = p.into_os_string();
            name.push(".hash");
            PathBuf::from(name)
        };
        let server = self.build.join(format!("lib/lean/{rel}.olean.server"));
        let private = self.build.join(format!("lib/lean/{rel}.olean.private"));
        let ilean = self.build.join(format!("lib/lean/{rel}.ilean"));
        let c = self.build.join(format!("ir/{rel}.c"));
        let trace = self.build.join(format!("lib/lean/{rel}.trace"));
        let olean = self.build.join(format!("lib/lean/{rel}.olean"));
        vec![
            server.clone(),
            with_hash(server),
            private.clone(),
            with_hash(private),
            ilean.clone(),
            with_hash(ilean),
            c.clone(),
            with_hash(c),
            trace,
            with_hash(olean.clone()),
            olean,
        ]
    }

    /// The module's existing bundle files, the main olean last. Empty if the module has no
    /// main olean, so a bundle is never installed without its completion marker.
    pub fn bundle_files(&self, module: &str) -> Vec<PathBuf> {
        let paths = self.bundle_paths(module);
        if !paths.last().is_some_and(|p| p.is_file()) {
            return Vec::new();
        }
        paths.into_iter().filter(|p| p.is_file()).collect()
    }

    /// The files a successful DistriLake compile produces and every complete bundle contains:
    /// the main olean, its editor metadata (`.ilean`), generated C (`.c`) and the `.trace` that
    /// Lake writes for the module. Sidecars exist only for module-system files.
    pub fn required_bundle_files(&self, module: &str) -> Vec<String> {
        let rel = Self::rel(module);
        vec![
            format!("lib/lean/{rel}.olean"),
            format!("lib/lean/{rel}.ilean"),
            format!("ir/{rel}.c"),
            format!("lib/lean/{rel}.trace"),
        ]
    }

    /// The module's bundle files relative to the build directory, sorted (the cache-mapping form).
    pub fn bundle_relative_files(&self, module: &str) -> Vec<String> {
        let mut files: Vec<String> = self
            .bundle_files(module)
            .into_iter()
            .filter_map(|p| {
                p.strip_prefix(&self.build)
                    .ok()
                    .map(|p| p.to_string_lossy().into_owned())
            })
            .collect();
        files.sort();
        files
    }

    /// Are all files of a recorded bundle present and safe relative paths under the build dir?
    pub fn has_bundle_files(&self, files: &[String]) -> bool {
        files.iter().all(|f| {
            let p = Path::new(f);
            !p.is_absolute()
                && p.components()
                    .all(|c| matches!(c, std::path::Component::Normal(_)))
                && self.build.join(p).is_file()
        })
    }

    /// Remove every file of the module's bundle so it is compiled or fetched again.
    pub fn remove_module_bundle(&self, module: &str) -> Result<()> {
        for p in self.bundle_paths(module) {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("removing {}", p.display())),
            }
        }
        Ok(())
    }

    /// Remove only Lake's cached artifact hashes of the module, keeping its outputs. Used when an
    /// old cache record did not carry these hashes: deleting them makes Lake recompute them from
    /// the actual artifacts instead of trusting a hash left beside a replaced output.
    pub fn remove_module_hashes(&self, module: &str) -> Result<()> {
        for p in self
            .bundle_paths(module)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "hash"))
        {
            match std::fs::remove_file(&p) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e).with_context(|| format!("removing {}", p.display())),
            }
        }
        Ok(())
    }

    /// Compile one module through Lake. Lake writes the module's `.trace`, so a later
    /// `lake build` (including the one inside `lake comparator`) sees the outputs as current.
    pub fn compile(&self, module: &str) -> Result<Compiled> {
        let target = format!("+{module}");
        let t = std::time::Instant::now();
        let out = Command::new(&self.lake)
            .arg("build")
            .arg(&target)
            .env("LEAN", &self.lean)
            .env("LAKE_OVERRIDE_LEAN", "true")
            .env_remove("LEAN_PATH")
            .current_dir(&self.root)
            .output()
            .with_context(|| {
                format!(
                    "running {} build {target} (Lake must be in the Lean toolchain next to {} \
                     or on PATH)",
                    self.lake.display(),
                    self.lean.display()
                )
            })?;
        let seconds = t.elapsed().as_secs_f64();
        let mut log = out.stdout;
        log.extend_from_slice(&out.stderr);
        let rc = out.status.code().unwrap_or(1);
        let files = self.bundle_files(module);
        Ok(Compiled {
            rc,
            log,
            seconds,
            files,
        })
    }

    /// Compile one module under `perf stat`, for `dlake costs` only: returns the result and
    /// the instruction counts (instructions:u, instructions:k) of that one run. Build runs
    /// never measure; scheduling takes w(v) from the `.dlake`, not from here.
    pub fn compile_measured(&self, module: &str) -> Result<(Compiled, u64, u64)> {
        // one uniquely named file per compile, so several compiles in flight cannot collide
        let perf = tempfile::Builder::new()
            .prefix("dl-perf-")
            .suffix(".perf")
            .tempfile()
            .context("creating a temp file for perf")?;
        let c = self.compile_lean(module, Some(perf.path()))?;
        let text = std::fs::read_to_string(perf.path()).unwrap_or_default();
        drop(perf);
        match parse_perf(&text) {
            (Some(u), Some(k)) => Ok((c, u, k)),
            _ => bail!(
                "perf stat gave no instruction counts for {module} \
                 (hardware counters unavailable? check kernel.perf_event_paranoid):\n{}\
                 perf/lean said:\n{}",
                text,
                String::from_utf8_lossy(&c.log)
            ),
        }
    }

    /// Compile one module with `lean` directly, under `perf` when measuring its cost. Builds
    /// use [`Workspace::compile`] (through Lake) so that they also write the `.trace`; this
    /// path measures the compiler work itself without Lake's startup overhead.
    fn compile_lean(&self, module: &str, perf: Option<&Path>) -> Result<Compiled> {
        let rel = Self::rel(module);
        let olean = self.build.join(format!("lib/lean/{rel}.olean"));
        let ilean = self.build.join(format!("lib/lean/{rel}.ilean"));
        let c = self.build.join(format!("ir/{rel}.c"));
        for f in [&olean, &c] {
            std::fs::create_dir_all(f.parent().unwrap())?;
        }
        let mut cmd = match perf {
            Some(p) => {
                let mut c = Command::new("perf");
                c.args(["stat", "-x,", "-e", "instructions:u,instructions:k", "-o"])
                    .arg(p)
                    .arg("--");
                c.arg(&self.lean);
                c
            }
            None => Command::new(&self.lean),
        };
        if let Some(lib) = self.lib_of(module) {
            for o in &lib.options {
                cmd.arg("-D").arg(o);
            }
        }
        for a in &self.more_args {
            cmd.arg(a);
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
        let out = cmd
            .output()
            .with_context(|| format!("running {}", self.lean.display()))?;
        let seconds = t.elapsed().as_secs_f64();
        let mut log = out.stdout;
        log.extend_from_slice(&out.stderr);
        let rc = out.status.code().unwrap_or(1);
        // A bundle is what Lake emits for the module: the main olean and its `.olean.server` /
        // `.olean.private` sidecars for module-system files, the `.ilean` editor metadata, the
        // generated C file, and the `.trace`. The `lean` command above creates all but the
        // trace; [`Workspace::compile`] uses Lake so the trace is written too.
        //
        // The main olean is listed last. Supernode companions watch for it with `has_module`,
        // so installing every other file first makes it the completion marker for the bundle.
        let files = self.bundle_files(module);
        Ok(Compiled {
            rc,
            log,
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
/// Flatten one `leanOptions` entry to `(dotted key, value)` pairs, as Lake does.
fn flatten_option(prefix: &str, v: &toml::Value, out: &mut Vec<(String, String)>) -> Result<()> {
    match v {
        toml::Value::Table(t) => {
            for (k, inner) in t {
                flatten_option(&format!("{prefix}.{k}"), inner, out)?;
            }
        }
        toml::Value::Boolean(b) => out.push((prefix.to_string(), b.to_string())),
        toml::Value::Integer(i) => out.push((prefix.to_string(), i.to_string())),
        toml::Value::String(s) => out.push((prefix.to_string(), s.clone())),
        other => bail!("unsupported leanOptions value {prefix} = {other}"),
    }
    Ok(())
}

/// The parts of a lakefile that DistriLake needs: libraries, source root, more args and default
/// targets.
struct Lakefile {
    libraries: Vec<LeanLib>,
    src_root: PathBuf,
    more_args: Vec<String>,
    default_targets: Option<Vec<String>>,
}

/// The lakefile's libraries, `-D` options and `moreLeanArgs`: lakefile.toml if present, else the
/// Lean lakefile.lean (its common forms: `lean_lib X where globs := #[.submodules `X]`).
fn lakefile_specs(root: &Path) -> Result<Lakefile> {
    if root.join("lakefile.toml").is_file() {
        return lakefile_libs(root);
    }
    if root.join("lakefile.lean").is_file() {
        return lakefile_lean(root);
    }
    bail!(
        "{}: neither lakefile.toml nor lakefile.lean (only those two are supported)",
        root.display()
    )
}

/// A Lean `lakefile.lean`: the package's `leanOptions`, its `lean_lib` blocks with `globs` and
/// `roots`, `srcDir` and `moreLeanArgs`. A reader for the standard shapes, not an evaluator.
fn lakefile_lean(root: &Path) -> Result<Lakefile> {
    let text = std::fs::read_to_string(root.join("lakefile.lean"))?;
    let head = text.split("lean_lib").next().unwrap_or("");
    let mut global: Vec<(String, String)> = Vec::new();
    if let Some(opts) = head.split("leanOptions").nth(1).and_then(array_body) {
        for ent in split_entries(&opts) {
            // <`autoImplicit, false>  /  <`maxHeartbeats, (4000000 : Nat)>
            let inner = ent.trim().trim_matches(['⟨', '⟩', '<', '>']);
            if let Some((k, v)) = inner.split_once(',') {
                let k = k.trim().trim_start_matches('`').trim().to_string();
                let v = v
                    .trim()
                    .trim_start_matches('(')
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(')')
                    .trim_matches('"')
                    .to_string();
                if !k.is_empty() && !v.is_empty() {
                    global.push((k, v));
                }
            }
        }
    }
    let mut specs = Vec::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("lean_lib") {
        let after = rest[i + "lean_lib".len()..].trim_start();
        let name_end = after
            .find(|c: char| c.is_whitespace() || c == '(')
            .unwrap_or(after.len());
        let name = lean_name(&after[..name_end]);
        let body_end = after
            .find("\nlean_lib")
            .or_else(|| after.find("\n@["))
            .or_else(|| after.find("\npackage"))
            .unwrap_or(after.len());
        let body = &after[..body_end];
        let mut globs = Vec::new();
        if let Some(g) = body.find("globs").and_then(|j| array_body(&body[j..])) {
            for ent in split_entries(&g) {
                let ent = ent.trim();
                if let Some(n) = ent.strip_prefix(".submodules") {
                    globs.push(format!("{}.+", lean_name(n)));
                } else if let Some(n) = ent.strip_prefix(".andSubmodules") {
                    globs.push(format!("{}.*", lean_name(n)));
                } else if let Some(n) = ent.strip_prefix(".one") {
                    globs.push(lean_name(n));
                } else {
                    // A backticked glob, e.g. `Foo.+` (Lake's name-literal form).
                    let n = lean_name(ent);
                    if !n.is_empty() {
                        globs.push(n);
                    }
                }
            }
        }
        let mut roots = Vec::new();
        if let Some(r) = body.find("roots").and_then(|j| array_body(&body[j..])) {
            for ent in split_entries(&r) {
                let n = lean_name(ent.trim());
                if !n.is_empty() {
                    roots.push(n);
                }
            }
        }
        if !name.is_empty() {
            specs.push(LeanLib {
                name,
                globs,
                roots,
                options: global.iter().map(|(k, v)| format!("{k}={v}")).collect(),
            });
        }
        rest = &after[body_end..];
    }
    if specs.is_empty() {
        bail!("{}: no `lean_lib` found", root.display());
    }
    let src_root = match text
        .split("srcDir")
        .nth(1)
        .and_then(|t| t.split('"').nth(1))
    {
        Some(d) => root.join(d),
        None => root.to_path_buf(),
    };
    let more_args = text
        .split("moreLeanArgs")
        .nth(1)
        .and_then(array_body)
        .map(|b| {
            split_entries(&b)
                .into_iter()
                .map(|e| e.trim().trim_matches('"').to_string())
                .collect()
        })
        .unwrap_or_default();
    Ok(Lakefile {
        libraries: specs,
        src_root,
        more_args,
        default_targets: None,
    })
}

/// The text between the first `#[` at or after `at` and its matching `]`.
fn array_body(at: &str) -> Option<String> {
    let start = at.find("#[")? + 2;
    let mut depth = 1;
    for (i, c) in at[start..].char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(at[start..start + i].to_string());
                }
            }
            _ => {}
        }
    }
    None
}

/// Entries of a bracketed array, split on top-level commas.
fn split_entries(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '(' | '[' | '⟨' => {
                depth += 1;
                cur.push(c);
            }
            ')' | ']' | '⟩' => {
                depth -= 1;
                cur.push(c);
            }
            ',' if depth == 0 => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur);
    }
    out
}

/// `` `Foo.Bar `` / `«Foo.Bar»` / `Foo` -> `Foo.Bar`
fn lean_name(s: &str) -> String {
    s.trim()
        .trim_start_matches('`')
        .trim()
        .trim_matches('«')
        .trim_matches('»')
        .trim()
        .to_string()
}

/// Library names, their `-D` options, and the source root (`srcDir`, else the project root).
fn lakefile_libs(root: &Path) -> Result<Lakefile> {
    let path = root.join("lakefile.toml");
    let text = std::fs::read_to_string(&path)
        .with_context(|| format!("{} (only lakefile.toml is supported)", path.display()))?;
    let v: toml::Value = toml::from_str(&text)?;
    let global = v
        .get("leanOptions")
        .and_then(|o| o.as_table())
        .cloned()
        .unwrap_or_default();
    fn strings(v: Option<&toml::Value>) -> Vec<String> {
        v.and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|s| s.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
    // Lake accepts a single string where it expects an array of globs.
    fn globs(v: Option<&toml::Value>) -> Vec<String> {
        match v {
            Some(toml::Value::String(s)) => vec![s.clone()],
            other => strings(other),
        }
    }
    let mut specs = Vec::new();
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
        // Lake flattens a nested table to dotted keys: [leanOptions] pp.unicode.fun = true
        // becomes -Dpp.unicode.fun=true
        let mut flat = Vec::new();
        for (k, val) in &o {
            flatten_option(k, val, &mut flat)?;
        }
        specs.push(LeanLib {
            name,
            globs: globs(lib.get("globs")),
            roots: strings(lib.get("roots")),
            options: flat.into_iter().map(|(k, v)| format!("{k}={v}")).collect(),
        });
    }
    let src_root = match v.get("srcDir").and_then(|d| d.as_str()) {
        Some(d) => root.join(d),
        None => root.to_path_buf(),
    };
    Ok(Lakefile {
        libraries: specs,
        src_root,
        more_args: strings(v.get("moreLeanArgs")),
        default_targets: v
            .get("defaultTargets")
            .map(|targets| strings(Some(targets))),
    })
}

#[cfg(test)]
mod tests {
    use super::parse_perf;

    #[test]
    fn perf_counts() {
        let ok = "# started on perf\n\n161871,,instructions:u,411350,100.00,,\n613888,,instructions:k,411350,100.00,,\n";
        assert_eq!(parse_perf(ok), (Some(161871), Some(613888)));
        let unsupported = "<not supported>,,instructions:u,0,100.00,,\n<not supported>,,instructions:k,0,100.00,,\n";
        assert_eq!(parse_perf(unsupported), (None, None));
        assert_eq!(parse_perf(""), (None, None));
    }
}

#[cfg(test)]
mod option_tests {
    use super::flatten_option;

    #[test]
    fn nested_options_flatten_like_lake() {
        let v: toml::Value =
            toml::from_str("pp.unicode.fun = true\nmaxHeartbeats = 4000000\nname.x = \"y\"")
                .unwrap();
        let mut out = Vec::new();
        for (k, val) in v.as_table().unwrap() {
            flatten_option(k, val, &mut out).unwrap();
        }
        let mut flags: Vec<String> = out.into_iter().map(|(k, v)| format!("{k}={v}")).collect();
        flags.sort();
        assert_eq!(
            flags,
            vec!["maxHeartbeats=4000000", "name.x=y", "pp.unicode.fun=true"]
        );
    }
}

#[cfg(test)]
mod glob_tests {
    use super::{glob_matches, LeanLib};

    #[test]
    fn lake_globs() {
        // Lake: Foo.+ selects the proper submodules of Foo, Foo.* selects Foo and its submodules
        assert!(glob_matches(
            "GroundTheory.LocalFields.+",
            "GroundTheory.LocalFields.Interface"
        ));
        assert!(!glob_matches("A.+", "A"));
        assert!(glob_matches("A.+", "A.B"));
        assert!(glob_matches("A.+", "A.B.C"));
        assert!(!glob_matches(
            "GroundTheory.LocalFields.+",
            "GroundTheory.GlobalFields.X"
        ));
        assert!(glob_matches("A.*", "A"));
        assert!(glob_matches("A.*", "A.B"));
        assert!(glob_matches("A.*", "A.B.C"));
        assert!(glob_matches("A.B", "A.B"));
        assert!(!glob_matches("A.B", "A.B.C"));
    }

    #[test]
    fn effective_roots_and_globs() {
        let bare = LeanLib {
            name: "Lib".into(),
            roots: vec![],
            globs: vec![],
            options: vec![],
        };
        assert_eq!(bare.effective_roots(), ["Lib"]);
        assert_eq!(bare.effective_globs(), ["Lib"]);
        let rooted = LeanLib {
            name: "Lib".into(),
            roots: vec!["PublicTheory".into(), "ChallengeSpec".into()],
            globs: vec![],
            options: vec![],
        };
        assert_eq!(rooted.effective_globs(), ["PublicTheory", "ChallengeSpec"]);
        let globbed = LeanLib {
            name: "Lib".into(),
            roots: vec![],
            globs: vec!["Lib.+".into()],
            options: vec![],
        };
        assert_eq!(globbed.effective_roots(), ["Lib"]);
        assert_eq!(globbed.effective_globs(), ["Lib.+"]);
    }
}

#[cfg(test)]
mod leanfile_tests {
    use super::{lakefile_lean, Lakefile};

    #[test]
    fn reads_a_lean_lakefile() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("P2M")).unwrap();
        std::fs::write(
            d.path().join("lakefile.lean"),
            "import Lake\nopen Lake DSL\n\npackage flt where\n  leanOptions := #[\n    \
             ⟨`autoImplicit, false⟩,\n    ⟨`maxHeartbeats, (4000000 : Nat)⟩\n  ]\n\
             moreLeanArgs := #[\"--tstack=400000\"]\n\n\
             lean_lib P2M where\n  globs := #[.submodules `P2M]\n\n\
             lean_lib FinalCheck where\n  roots := #[`FinalCheck]\n",
        )
        .unwrap();
        let lf = lakefile_lean(d.path()).unwrap();
        let Lakefile {
            libraries: specs,
            src_root,
            more_args: more,
            default_targets,
        } = lf;
        assert_eq!(src_root, d.path().to_path_buf());
        assert_eq!(more, vec!["--tstack=400000"]);
        assert!(default_targets.is_none());
        assert_eq!(specs.len(), 2);
        assert_eq!(specs[0].name, "P2M");
        assert_eq!(specs[0].globs, vec!["P2M.+"]);
        assert!(
            specs[0].options.contains(&"autoImplicit=false".to_string()),
            "{:?}",
            specs[0].options
        );
        assert!(
            specs[0]
                .options
                .contains(&"maxHeartbeats=4000000".to_string()),
            "{:?}",
            specs[0].options
        );
        assert_eq!(specs[1].roots, vec!["FinalCheck"]);
    }

    #[test]
    fn lean_glob_forms_map_to_lake_strings() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("lakefile.lean"),
            "lean_lib A where\n  globs := #[.submodules `X, .andSubmodules `Y, .one `Z, `W.+]\n",
        )
        .unwrap();
        let lf = lakefile_lean(d.path()).unwrap();
        assert_eq!(lf.libraries[0].globs, ["X.+", "Y.*", "Z", "W.+"]);
    }
}

#[cfg(all(test, unix))]
mod compile_tests {
    use super::Workspace;
    use std::os::unix::fs::PermissionsExt;

    /// The direct-lean path (used to measure compile costs) returns every output in the bundle,
    /// with the main olean last.
    #[test]
    fn lean_compile_collects_every_output_with_the_main_olean_last() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("P")).unwrap();
        std::fs::write(
            d.path().join("lakefile.toml"),
            "name = \"p\"\n[[lean_lib]]\nname = \"P\"\n",
        )
        .unwrap();
        std::fs::write(d.path().join("P.lean"), "module\n").unwrap();
        let lean = d.path().join("fake-lean");
        std::fs::write(
            &lean,
            "#!/bin/sh\n\
             out=\n\
             ilean=\n\
             src=\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 -o) out=$2; shift 2;;\n\
                 -i) ilean=$2; shift 2;;\n\
                 -c) src=$2; shift 2;;\n\
                 *) shift;;\n\
               esac\n\
             done\n\
             [ -n \"$out\" ] || exit 2\n\
             printf olean > \"$out\"\n\
             printf server > \"$out.server\"\n\
             printf private > \"$out.private\"\n\
             printf ilean > \"$ilean\"\n\
             printf c > \"$src\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&lean, std::fs::Permissions::from_mode(0o755)).unwrap();

        let ws = Workspace::open(d.path(), &lean).unwrap();
        let c = ws.compile_lean("P", None).unwrap();
        assert_eq!(c.rc, 0);
        let files: Vec<String> = c
            .files
            .iter()
            .map(|p| {
                p.strip_prefix(&ws.build)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            files,
            [
                "lib/lean/P.olean.server",
                "lib/lean/P.olean.private",
                "lib/lean/P.ilean",
                "ir/P.c",
                "lib/lean/P.olean",
            ]
        );
    }

    /// Builds go through Lake so the module gets the `.trace` Lake's own up-to-date checks use.
    #[test]
    fn lake_compile_runs_the_module_target_and_bundles_the_trace() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("P")).unwrap();
        std::fs::write(
            d.path().join("lakefile.toml"),
            "name = \"p\"\n[[lean_lib]]\nname = \"P\"\n",
        )
        .unwrap();
        std::fs::write(d.path().join("P.lean"), "module\n").unwrap();
        let lean = d.path().join("lean");
        let lake = d.path().join("lake");
        std::fs::write(
            &lake,
            "#!/bin/sh\n\
             [ \"$1\" = build ] || exit 2\n\
             [ \"$2\" = +P ] || exit 2\n\
             mkdir -p .lake/build/lib/lean .lake/build/ir\n\
             printf olean > .lake/build/lib/lean/P.olean\n\
             printf server > .lake/build/lib/lean/P.olean.server\n\
             printf private > .lake/build/lib/lean/P.olean.private\n\
             printf ilean > .lake/build/lib/lean/P.ilean\n\
             printf c > .lake/build/ir/P.c\n\
             printf trace > .lake/build/lib/lean/P.trace\n\
             printf hash > .lake/build/lib/lean/P.olean.hash\n\
             printf hash > .lake/build/lib/lean/P.olean.server.hash\n\
             printf hash > .lake/build/lib/lean/P.olean.private.hash\n\
             printf hash > .lake/build/lib/lean/P.ilean.hash\n\
             printf hash > .lake/build/ir/P.c.hash\n",
        )
        .unwrap();
        std::fs::set_permissions(&lake, std::fs::Permissions::from_mode(0o755)).unwrap();

        let ws = Workspace::open(d.path(), &lean).unwrap();
        let c = ws.compile("P").unwrap();
        assert_eq!(c.rc, 0);
        let files: Vec<String> = c
            .files
            .iter()
            .map(|p| {
                p.strip_prefix(&ws.build)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(
            files,
            [
                "lib/lean/P.olean.server",
                "lib/lean/P.olean.server.hash",
                "lib/lean/P.olean.private",
                "lib/lean/P.olean.private.hash",
                "lib/lean/P.ilean",
                "lib/lean/P.ilean.hash",
                "ir/P.c",
                "ir/P.c.hash",
                "lib/lean/P.trace",
                "lib/lean/P.olean.hash",
                "lib/lean/P.olean",
            ]
        );
    }

    #[test]
    fn removing_a_bundle_also_removes_its_cached_hashes() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("P")).unwrap();
        std::fs::write(
            d.path().join("lakefile.toml"),
            "name = \"p\"\n[[lean_lib]]\nname = \"P\"\n",
        )
        .unwrap();
        std::fs::write(d.path().join("P.lean"), "module\n").unwrap();
        let lean = d.path().join("lean");
        let lake = d.path().join("lake");
        std::fs::write(
            &lake,
            "#!/bin/sh\n\
             mkdir -p .lake/build/lib/lean .lake/build/ir\n\
             printf olean > .lake/build/lib/lean/P.olean\n\
             printf ilean > .lake/build/lib/lean/P.ilean\n\
             printf c > .lake/build/ir/P.c\n\
             printf trace > .lake/build/lib/lean/P.trace\n\
             printf hash > .lake/build/lib/lean/P.olean.hash\n\
             printf hash > .lake/build/lib/lean/P.ilean.hash\n\
             printf hash > .lake/build/ir/P.c.hash\n",
        )
        .unwrap();
        std::fs::set_permissions(&lake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let ws = Workspace::open(d.path(), &lean).unwrap();
        ws.compile("P").unwrap();
        assert!(ws.has_module("P"));
        assert!(ws.build.join("lib/lean/P.olean.hash").is_file());
        ws.remove_module_bundle("P").unwrap();
        assert!(!ws.has_module("P"));
        assert!(!ws.build.join("lib/lean/P.olean.hash").is_file());
        assert!(!ws.build.join("lib/lean/P.ilean.hash").is_file());
        assert!(!ws.build.join("ir/P.c.hash").is_file());
    }
}

#[cfg(test)]
mod dag_tests {
    use super::Workspace;
    use std::path::Path;

    #[test]
    fn src_dir_and_default_targets_shape_the_dag() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("lakefile.toml"),
            "name = \"p\"\nsrcDir = \"src\"\ndefaultTargets = [\"P\"]\n\
             [[lean_lib]]\nname = \"P\"\n\
             [[lean_lib]]\nname = \"Q\"\n",
        )
        .unwrap();
        std::fs::create_dir_all(d.path().join("src/P")).unwrap();
        std::fs::write(d.path().join("src/P.lean"), "import P.Dep\n").unwrap();
        std::fs::write(d.path().join("src/P/Dep.lean"), "").unwrap();
        std::fs::write(d.path().join("src/Q.lean"), "").unwrap();
        let ws = Workspace::open(d.path(), Path::new("lean")).unwrap();
        assert_eq!(ws.default_targets, Some(vec!["P".to_string()]));
        let dag = ws.dag(None).unwrap();
        assert_eq!(dag.modules, vec!["P".to_string(), "P.Dep".to_string()]);
    }
}
