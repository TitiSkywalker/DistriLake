//! DistriLake coordinator: global scheduler + in-memory artifact store.
//!
//! Every node runs a full `lake build` whose `lean` is `dl-lean`. When Lake asks a node to
//! compile module m (all of m's imports are then on that node), the wrapper sends `want`.
//! The coordinator keeps one global ready queue of wanted-but-unassigned modules and hands
//! out each node's `--slots` build slots; the policy only decides the order and the node:
//!
//!   fcfs           no information: modules in the order they were first wanted, each to
//!                  the node that wanted it first (the baseline)
//!   descendants    partial information (import graph only): most transitive dependents first
//!   critical-path  full information (graph + per-module cost): longest remaining
//!                  cost-weighted path first; provably optimal list order for this DAG
//!
//! Non-fcfs policies place a module on the requesting node with the most free slots.
//! Other requesters of a module wait for its bundle and install it.
//!
//! usage: dl-coordinator --listen 0.0.0.0:8765 --events E.jsonl --slots 8
//!                       [--policy fcfs|descendants|critical-path] [--dag dag.json]
//!                       [--cost-key instr] [--store DIR]
//! dag.json: {"Module": {"deps": [...], "<cost-key>": number}, ...}

use std::collections::{BTreeSet, HashMap};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, LineWriter, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use anyhow::{bail, Context, Result};
use distrilake::{read_frame, read_json, write_frame, write_json};
use serde_json::{json, Value};

#[derive(Clone, Copy, PartialEq)]
enum Policy {
    Fcfs,
    Descendants,
    CriticalPath,
}

/// Total order on f64 priorities (smaller = sooner).
#[derive(Clone, Copy, PartialEq, PartialOrd)]
struct Key(f64);
impl Eq for Key {}
impl Ord for Key {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&o.0)
    }
}

struct Req {
    id: u64,
    node: String,
    t: f64,
}

enum Mod {
    Wanted,
    Building,
    Done(Arc<Vec<u8>>),
}

struct State {
    t0: Instant,
    policy: Policy,
    slots: usize,
    prio: HashMap<String, f64>, // static priority for non-fcfs policies
    modules: HashMap<String, Mod>,
    ready: BTreeSet<(Key, u64, String)>,
    reqs: HashMap<String, Vec<Req>>, // waiting requesters of a not-yet-granted module
    granted: HashMap<u64, String>,   // request id -> module it must build
    busy: HashMap<String, usize>,
    seq: u64,
    events: LineWriter<File>,
    store: Option<PathBuf>,
    done: usize,
}

impl State {
    fn now(&self) -> f64 {
        (self.t0.elapsed().as_secs_f64() * 1000.0).round() / 1000.0
    }

    fn log(&mut self, mut v: Value) {
        v["t"] = json!(self.now());
        let _ = writeln!(self.events, "{v}");
    }

    fn free(&self, node: &str) -> usize {
        self.slots - self.busy.get(node).copied().unwrap_or(0)
    }

    /// Grant slots while some ready module has a requester with a free slot.
    fn dispatch(&mut self) {
        let mut grants = Vec::new();
        let mut taken: HashMap<String, usize> = HashMap::new();
        for entry in &self.ready {
            let reqs = &self.reqs[&entry.2];
            let free = |n: &str| self.free(n) - taken.get(n).copied().unwrap_or(0);
            let pick = match self.policy {
                Policy::Fcfs => reqs.iter().filter(|r| free(&r.node) > 0).min_by(|a, b| a.t.total_cmp(&b.t)),
                _ => reqs
                    .iter()
                    .filter(|r| free(&r.node) > 0)
                    .max_by(|a, b| free(&a.node).cmp(&free(&b.node)).then(b.t.total_cmp(&a.t))),
            };
            if let Some(r) = pick {
                *taken.entry(r.node.clone()).or_default() += 1;
                grants.push((entry.clone(), r.id, r.node.clone()));
            }
        }
        for (entry, id, node) in grants {
            self.ready.remove(&entry);
            let m = entry.2;
            *self.busy.entry(node.clone()).or_default() += 1;
            self.granted.insert(id, m.clone());
            self.modules.insert(m.clone(), Mod::Building);
            // requesters other than the builder now wait for the bundle
            self.reqs.get_mut(&m).unwrap().retain(|r| r.id != id);
            self.log(json!({"ev": "claim", "m": m, "node": node}));
        }
    }
}

struct Shared {
    st: Mutex<State>,
    cv: Condvar,
}

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).map(|i| args[i + 1].clone())
}

/// Static priorities (smaller first) from the DAG file for the information-using policies.
fn priorities(policy: Policy, dag: &Value, cost_key: &str) -> Result<HashMap<String, f64>> {
    let obj = dag.as_object().context("dag.json must be an object")?;
    let mut kids: HashMap<&str, Vec<&str>> = obj.keys().map(|k| (k.as_str(), vec![])).collect();
    let mut indeg: HashMap<&str, usize> = HashMap::new();
    for (m, v) in obj {
        let deps: Vec<&str> = v["deps"].as_array().map(|a| a.iter().filter_map(|d| d.as_str()).filter(|d| obj.contains_key(*d)).collect()).unwrap_or_default();
        indeg.insert(m, deps.len());
        for d in deps {
            kids.get_mut(d).unwrap().push(m);
        }
    }
    // topological order
    let mut order = Vec::new();
    let mut stack: Vec<&str> = indeg.iter().filter(|(_, n)| **n == 0).map(|(m, _)| *m).collect();
    let mut left = indeg.clone();
    while let Some(m) = stack.pop() {
        order.push(m);
        for k in &kids[m] {
            let n = left.get_mut(k).unwrap();
            *n -= 1;
            if *n == 0 {
                stack.push(k);
            }
        }
    }
    if order.len() != obj.len() {
        bail!("import graph has a cycle");
    }
    let mut out = HashMap::new();
    match policy {
        Policy::Descendants => {
            // exact transitive-dependent counts with bitsets in reverse topological order
            let idx: HashMap<&str, usize> = order.iter().enumerate().map(|(i, m)| (*m, i)).collect();
            let words = order.len().div_ceil(64);
            let mut reach: Vec<Vec<u64>> = vec![Vec::new(); order.len()];
            for &m in order.iter().rev() {
                let mut s = vec![0u64; words];
                for k in &kids[m] {
                    let ki = idx[k];
                    for (a, b) in s.iter_mut().zip(&reach[ki]) {
                        *a |= b;
                    }
                    s[ki / 64] |= 1 << (ki % 64);
                }
                let n: u32 = s.iter().map(|w| w.count_ones()).sum();
                out.insert(m.to_string(), -(n as f64));
                reach[idx[m]] = s;
            }
        }
        Policy::CriticalPath => {
            let mut tail: HashMap<&str, f64> = HashMap::new();
            for &m in order.iter().rev() {
                let c = obj[m][cost_key].as_f64().with_context(|| format!("{m} has no {cost_key:?}"))?;
                let t = c + kids[m].iter().map(|k| tail[k]).fold(0.0, f64::max);
                tail.insert(m, t);
                out.insert(m.to_string(), -t);
            }
        }
        Policy::Fcfs => {}
    }
    Ok(out)
}

fn handle(sh: Arc<Shared>, stream: TcpStream) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut r = BufReader::with_capacity(1 << 20, stream.try_clone()?);
    let mut w = BufWriter::with_capacity(1 << 20, stream);
    let hdr = match read_json(&mut r) {
        Ok(h) => h,
        // a bare connect/close (liveness probe) carries no request
        Err(e) if e.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::UnexpectedEof) => return Ok(()),
        Err(e) => return Err(e),
    };
    match hdr["op"].as_str() {
        Some("stats") => {
            let st = sh.st.lock().unwrap();
            let building = st.modules.values().filter(|m| matches!(m, Mod::Building)).count();
            write_json(&mut w, &json!({"claimed": st.done + building, "done": st.done, "wanted": st.modules.len()}))?;
        }
        Some("want") => want(&sh, &hdr, &mut r, &mut w)?,
        op => bail!("unknown op {op:?}"),
    }
    w.flush()?;
    Ok(())
}

fn want(sh: &Shared, hdr: &Value, r: &mut impl std::io::Read, w: &mut BufWriter<TcpStream>) -> Result<()> {
    let m = hdr["m"].as_str().context("m")?.to_string();
    let node = hdr["node"].as_str().context("node")?.to_string();
    let mut st = sh.st.lock().unwrap();
    st.seq += 1;
    let id = st.seq;
    let t = st.now();
    st.log(json!({"ev": "want", "m": m, "node": node}));
    if !st.modules.contains_key(&m) {
        let key = match st.policy {
            Policy::Fcfs => t,
            _ => st.prio.get(&m).copied().unwrap_or(0.0),
        };
        st.modules.insert(m.clone(), Mod::Wanted);
        st.ready.insert((Key(key), id, m.clone()));
    }
    if !matches!(st.modules[&m], Mod::Done(_)) {
        st.reqs.entry(m.clone()).or_default().push(Req { id, node: node.clone(), t });
        st.dispatch();
        sh.cv.notify_all();
    }
    // wait until this request is granted the build, or the bundle exists
    loop {
        if let Mod::Done(b) = &st.modules[&m] {
            let b = b.clone();
            st.reqs.get_mut(&m).map(|v| v.retain(|r| r.id != id));
            st.log(json!({"ev": "get", "m": m, "node": node, "bytes": b.len()}));
            drop(st);
            write_json(w, &json!({"op": "fetch"}))?;
            write_frame(w, &b)?;
            return Ok(());
        }
        if st.granted.remove(&id).is_some() {
            break;
        }
        st = sh.cv.wait(st).unwrap();
    }
    drop(st);

    // this request builds m: hand over, then wait for the upload on the same connection
    let upload = (|| -> Result<(Value, Vec<u8>)> {
        write_json(w, &json!({"op": "build"}))?;
        w.flush()?;
        let put = read_json(r)?;
        let blob = read_frame(r)?;
        Ok((put, blob))
    })();
    let mut st = sh.st.lock().unwrap();
    *st.busy.get_mut(&node).unwrap() -= 1;
    match upload {
        Ok((put, blob)) => {
            if let Some(dir) = &st.store {
                fs::write(dir.join(&m), &blob)?;
            }
            st.log(json!({"ev": "put", "m": m, "node": node, "bytes": blob.len(),
                          "build_s": put["s"], "instr_u": put["iu"], "instr_k": put["ik"],
                          "cpu_s": put["cpu"], "rc": put["rc"]}));
            st.modules.insert(m.clone(), Mod::Done(Arc::new(blob)));
            st.done += 1;
            st.dispatch();
            sh.cv.notify_all();
            drop(st);
            write_json(w, &json!({"op": "ok"}))?;
            Ok(())
        }
        Err(e) => {
            // builder died: put the module back so another requester can build it
            let key = match st.policy {
                Policy::Fcfs => 0.0,
                _ => st.prio.get(&m).copied().unwrap_or(0.0),
            };
            st.modules.insert(m.clone(), Mod::Wanted);
            st.ready.insert((Key(key), id, m.clone()));
            st.log(json!({"ev": "lost", "m": m, "node": node}));
            st.dispatch();
            sh.cv.notify_all();
            Err(e)
        }
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let listen = arg(&args, "--listen").unwrap_or_else(|| "0.0.0.0:8765".into());
    let events = arg(&args, "--events").context("--events")?;
    let slots: usize = arg(&args, "--slots").unwrap_or_else(|| "8".into()).parse()?;
    let policy = match arg(&args, "--policy").as_deref().unwrap_or("fcfs") {
        "fcfs" => Policy::Fcfs,
        "descendants" => Policy::Descendants,
        "critical-path" => Policy::CriticalPath,
        p => bail!("unknown policy {p}"),
    };
    let prio = match (policy, arg(&args, "--dag")) {
        (Policy::Fcfs, _) => HashMap::new(),
        (_, None) => bail!("--policy needs --dag"),
        (_, Some(p)) => {
            let dag: Value = serde_json::from_slice(&fs::read(&p)?)?;
            priorities(policy, &dag, &arg(&args, "--cost-key").unwrap_or_else(|| "instr".into()))?
        }
    };
    let store = arg(&args, "--store").map(PathBuf::from);
    if let Some(d) = &store {
        fs::create_dir_all(d)?;
    }
    let st = State {
        t0: Instant::now(),
        policy,
        slots,
        prio,
        modules: HashMap::new(),
        ready: BTreeSet::new(),
        reqs: HashMap::new(),
        granted: HashMap::new(),
        busy: HashMap::new(),
        seq: 0,
        events: LineWriter::new(File::create(&events)?),
        store,
        done: 0,
    };
    let sh = Arc::new(Shared { st: Mutex::new(st), cv: Condvar::new() });
    // one open connection per waiting request (nodes x Lake's job concurrency): lift the
    // soft fd limit to the hard one
    let fds = unsafe {
        let mut l = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::getrlimit(libc::RLIMIT_NOFILE, &mut l);
        l.rlim_cur = l.rlim_max;
        libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        l.rlim_cur
    };
    let listener = TcpListener::bind(&listen)?;
    eprintln!("dl-coordinator on {listen}, {slots} slots/node, fd limit {fds}");
    for stream in listener.incoming() {
        let stream = match stream {
            Ok(s) => s,
            Err(e) => {
                // e.g. EMFILE: keep serving, clients retry
                eprintln!("accept: {e}");
                std::thread::sleep(std::time::Duration::from_millis(100));
                continue;
            }
        };
        let sh = sh.clone();
        std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
            if let Err(e) = handle(sh, stream) {
                eprintln!("connection: {e:#}");
            }
        })?;
    }
    Ok(())
}
