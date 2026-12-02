//! `lean` stand-in for DistriLake nodes (installed as <fake sysroot>/bin/lean).
//!
//! Compilations (`lean FILE.lean -o X.olean ...`) are sent to the coordinator (DL_COORD,
//! host:port): if told to build, run the real lean under `perf stat` and upload outputs +
//! stdout/stderr/exit code; otherwise install the bundle another node uploaded and replay
//! it. Without DL_COORD (solo node) every compile runs locally, at most DL_SLOTS at once.
//! Every other invocation execs the real lean unchanged.
//!
//! Env: DL_REAL_LEAN, DL_NODE, DL_COORD, DL_SLOTS, DL_SLOT_DIR, DL_COMPILE_LOG.

use std::fs::{self, OpenOptions};
use std::io::{BufReader, BufWriter, Write};
use std::net::TcpStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use distrilake::{bundle, read_frame, read_json, unbundle, write_frame, write_json};
use serde_json::{json, Value};

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok()
}

/// Output files lean was asked to write, as (bundle name, local path). Names are the output
/// flag (plus the .olean's module-system suffixes), so a receiving node installs each file
/// wherever its own Lake asked for it, whatever its workspace path.
fn outputs(args: &[String]) -> Vec<(String, String)> {
    let mut files = Vec::new();
    for p in args.windows(2) {
        if matches!(p[0].as_str(), "-o" | "-i" | "-c" | "-b") {
            files.push((p[0].clone(), p[1].clone()));
            if p[0] == "-o" {
                for ext in [".private", ".server"] {
                    files.push((format!("-o{ext}"), format!("{}{ext}", p[1])));
                }
            }
        }
    }
    files.into_iter().filter(|(_, f)| Path::new(f).exists()).collect()
}

/// Local path for a bundle entry name on this node (None for an unknown flag).
fn local_path(args: &[String], name: &str) -> Option<String> {
    let (flag, ext) = match name.strip_prefix("-o.") {
        Some(ext) => ("-o", format!(".{ext}")),
        None => (name, String::new()),
    };
    let i = args.iter().position(|a| a == flag)?;
    Some(format!("{}{ext}", args.get(i + 1)?))
}

struct Compile {
    rc: i32,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    secs: f64,
    iu: u64,
    ik: u64,
    cpu_ms: f64, // task-clock: CPU time over all threads -> parallelism = cpu / wall
}

fn compile(real: &str, args: &[String]) -> Result<Compile> {
    let perf = tempfile_path();
    let t = Instant::now();
    let out = Command::new("perf")
        .args(["stat", "-x,", "-e", "instructions:u,instructions:k,task-clock", "-o", &perf, "--", real])
        .args(args)
        .output()
        .context("running perf stat -- lean")?;
    let secs = t.elapsed().as_secs_f64();
    let (mut iu, mut ik, mut cpu_ms) = (0, 0, 0.0);
    for line in fs::read_to_string(&perf).unwrap_or_default().lines() {
        let f: Vec<&str> = line.split(',').collect();
        if f.len() > 2 {
            match f[2].trim() {
                "instructions:u" => iu = f[0].trim().parse().unwrap_or(0),
                "instructions:k" => ik = f[0].trim().parse().unwrap_or(0),
                e if e.starts_with("task-clock") => cpu_ms = f[0].trim().parse().unwrap_or(0.0),
                _ => {}
            }
        }
    }
    let _ = fs::remove_file(&perf);
    Ok(Compile { rc: out.status.code().unwrap_or(1), stdout: out.stdout, stderr: out.stderr, secs, iu, ik, cpu_ms })
}

fn tempfile_path() -> String {
    format!("{}/dl-{}-{}.perf", std::env::temp_dir().display(), std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
}

fn log_compile(module: &str, node: &str, c: &Compile) {
    let path = env("DL_COMPILE_LOG").unwrap_or_else(|| "/work/logs/compiles.jsonl".into());
    // one write(2) per record: O_APPEND makes it atomic against concurrent compiles
    let mut line = json!({"m": module, "node": node, "rc": c.rc, "seconds": c.secs,
                          "instr_u": c.iu, "instr_k": c.ik, "cpu_s": c.cpu_ms / 1e3}).to_string();
    line.push('\n');
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(line.as_bytes());
    }
}

/// Side log for wrapper events that must not pollute the replayed compiler output.
fn note(msg: &str) {
    let path = env("DL_COMPILE_LOG").map(|p| format!("{p}.notes")).unwrap_or_else(|| "/tmp/dl-notes".into());
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = f.write_all(format!("{msg}\n").as_bytes());
    }
}

fn emit(c_stdout: &[u8], c_stderr: &[u8], rc: i32) -> ExitCode {
    let _ = std::io::stdout().write_all(c_stdout);
    let _ = std::io::stderr().write_all(c_stderr);
    ExitCode::from(rc.clamp(0, 255) as u8)
}

/// Hold one of DL_SLOTS local compile slots (solo mode) for the life of the process.
fn acquire_slot() -> std::fs::File {
    let n: usize = env("DL_SLOTS").and_then(|s| s.parse().ok()).unwrap_or(8);
    let dir = env("DL_SLOT_DIR").unwrap_or_else(|| "/tmp/dl-slots".into());
    let _ = fs::create_dir_all(&dir);
    loop {
        for i in 0..n {
            let f = OpenOptions::new().create(true).truncate(false).write(true).open(format!("{dir}/{i}")).expect("slot file");
            use std::os::fd::AsRawFd;
            if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return f;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn connect(addr: &str) -> Result<TcpStream> {
    let mut last = None;
    for attempt in 0..40 {
        match TcpStream::connect(addr) {
            Ok(s) => {
                s.set_nodelay(true)?;
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis((50u64 << attempt.min(5)).min(2000)));
    }
    bail!("coordinator {addr} unreachable: {}", last.unwrap())
}

fn install(args: &[String], blob: &[u8]) -> Result<ExitCode> {
    let (mut out, mut err, mut meta) = (&[][..], &[][..], Value::Null);
    for (name, data) in unbundle(blob)? {
        match name.as_str() {
            "@stdout" => out = data,
            "@stderr" => err = data,
            "@meta" => meta = serde_json::from_slice(data)?,
            name => {
                let path = local_path(args, name).with_context(|| format!("no local path for {name}"))?;
                let p = Path::new(&path);
                if let Some(d) = p.parent() {
                    fs::create_dir_all(d)?;
                }
                let tmp = format!("{path}.dl-tmp");
                fs::write(&tmp, data)?;
                fs::rename(&tmp, p)?;
            }
        }
    }
    Ok(emit(out, err, meta["rc"].as_i64().unwrap_or(1) as i32))
}

fn run() -> Result<ExitCode> {
    let real = env("DL_REAL_LEAN").context("DL_REAL_LEAN")?;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let o = args.iter().position(|a| a == "-o");
    let is_compile = args.iter().any(|a| a.ends_with(".lean")) && o.is_some();
    if !is_compile {
        return Err(Command::new(&real).args(&args).exec().into());
    }
    let olean = args[o.unwrap() + 1].clone();
    let rel = olean.split_once("/lib/lean/").map(|x| x.1).unwrap_or(&olean);
    let module = rel.trim_end_matches(".olean").replace('/', ".");
    let node = env("DL_NODE").unwrap_or_else(|| "solo".into());

    let Some(addr) = env("DL_COORD") else {
        let _slot = acquire_slot();
        let c = compile(&real, &args)?;
        log_compile(&module, &node, &c);
        return Ok(emit(&c.stdout, &c.stderr, c.rc));
    };

    // ask until the coordinator answers build/fetch; a dropped connection before the answer
    // (coordinator overloaded, restarted) is safe to retry: nothing was decided for us
    let (mut r, mut w, reply) = {
        let mut attempt = 0u32;
        loop {
            let tried = (|| -> Result<_> {
                let s = connect(&addr)?;
                let mut r = BufReader::with_capacity(1 << 20, s.try_clone()?);
                let mut w = BufWriter::with_capacity(1 << 20, s);
                write_json(&mut w, &json!({"op": "want", "m": module, "node": node}))?;
                w.flush()?;
                let reply = read_json(&mut r)?;
                Ok((r, w, reply))
            })();
            match tried {
                Ok(x) => break x,
                Err(e) if attempt < 30 => {
                    // not on stderr: Lake records it as the module's compiler output
                    note(&format!("{module}: retrying want ({e:#})"));
                    attempt += 1;
                    std::thread::sleep(Duration::from_millis((100u64 << attempt.min(5)).min(3000)));
                }
                Err(e) => return Err(e),
            }
        }
    };
    match reply["op"].as_str() {
        Some("fetch") => install(&args, &read_frame(&mut r)?),
        Some("build") => {
            let c = compile(&real, &args)?;
            log_compile(&module, &node, &c);
            let mut entries = Vec::new();
            for (name, f) in outputs(&args) {
                entries.push((name, fs::read(&f)?));
            }
            let meta = json!({"rc": c.rc, "seconds": c.secs, "instr_u": c.iu, "instr_k": c.ik});
            entries.push(("@meta".into(), serde_json::to_vec(&meta)?));
            entries.push(("@stdout".into(), c.stdout.clone()));
            entries.push(("@stderr".into(), c.stderr.clone()));
            write_json(&mut w, &json!({"op": "put", "m": module, "node": node, "s": c.secs,
                                       "iu": c.iu, "ik": c.ik, "cpu": c.cpu_ms / 1e3, "rc": c.rc}))?;
            write_frame(&mut w, &bundle(&entries))?;
            w.flush()?;
            let ack = read_json(&mut r)?;
            if ack["op"] != "ok" {
                bail!("upload of {module} not acknowledged: {ack}");
            }
            Ok(emit(&c.stdout, &c.stderr, c.rc))
        }
        _ => bail!("unexpected reply {reply}"),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("dl-lean: {e:#}");
            ExitCode::from(1)
        }
    }
}
