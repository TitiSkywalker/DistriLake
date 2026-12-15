//! dlake-sim — deterministic load-balancing simulator for the DistriLake protocols.
//!
//! One assumption, no calibration: **a module compiles on one core and takes w(v) work
//! units**. There is no instruction rate, bandwidth, latency, bundle size or per-module
//! core measurement — the simulator exists to compare how the four protocols spread work
//! over nodes, and everything that does not change the schedule is left out.
//!
//! No network cost either: every node sees a module as soon as it is built, and a request
//! is answered in the same instant. The protocols are then pure load-balancing rules:
//!
//! ```text
//! v1  manager + workers, one slot each: a worker compiles what it asks for (FCFS)
//! v2  as v1 with n slots per worker
//! v3  as v2, but the manager waits `--window` and gives the module to the least loaded
//!     requester in that window
//! v4  peers with n slots and one active request: the least loaded free peer compiles the module
//! ```
//!
//! Usage:
//! ```text
//! dlake-sim project.dlake --protocol 4 --pods 16 --slots 4
//! dlake-sim project.dlake --protocol 4 --pods 8 --slots 4 --sweep 2,4,8,16,32
//! dlake-sim dag.json --protocol 2 --pods 8 --slots 2 --per-node
//! ```

use clap::Parser;
use serde_json::Value;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
use std::fs;
use std::path::PathBuf;

// ---------------------------------------------------------------------------------------------
// Input

#[derive(Parser)]
#[command(about = "Load-balancing simulator: one core per module, no network cost")]
struct Args {
    /// DAG: a .dlake (v1/v2) or a legacy dag.json ({module: {deps, seconds|instr}})
    dag: Option<PathBuf>,
    /// Protocol: 1 (manager, 1 slot), 2 (manager, n slots), 3 (manager window), 4 (peers)
    #[arg(short, long, default_value_t = 4)]
    protocol: u8,
    /// Nodes that compile: peers for v4, workers for v1-v3
    #[arg(short = 'P', long, default_value_t = 8)]
    pods: usize,
    /// Compile slots per node (v1 always uses 1)
    #[arg(short, long, default_value_t = 4)]
    slots: usize,
    /// v3: time the manager waits before picking the least loaded requester
    #[arg(long, default_value_t = 0.0)]
    window: f64,
    /// Sweep node counts, e.g. 2,4,8,16,32
    #[arg(long)]
    sweep: Option<String>,
    /// Print each node's busy time
    #[arg(long)]
    per_node: bool,
    /// One JSON object per configuration
    #[arg(long)]
    json: bool,
    /// Run the model's invariant checks and exit
    #[arg(long)]
    selftest: bool,
}

struct Dag {
    deps: Vec<Vec<usize>>,
    kids: Vec<Vec<usize>>,
    /// w(v): work units of one module, compiled on one core
    w: Vec<f64>,
}

impl Dag {
    fn new(deps: Vec<Vec<usize>>, w: Vec<f64>) -> Dag {
        let mut kids = vec![Vec::new(); deps.len()];
        for (i, ds) in deps.iter().enumerate() {
            for &d in ds {
                kids[d].push(i);
            }
        }
        Dag { deps, kids, w }
    }

    fn work(&self) -> f64 {
        self.w.iter().sum()
    }

    /// Longest chain of compiles: a lower bound on any schedule.
    fn critical_path(&self) -> f64 {
        let n = self.w.len();
        let mut indeg: Vec<usize> = self.deps.iter().map(|d| d.len()).collect();
        let mut queue: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
        let mut order = Vec::with_capacity(n);
        while let Some(m) = queue.pop() {
            order.push(m);
            for &k in &self.kids[m] {
                indeg[k] -= 1;
                if indeg[k] == 0 {
                    queue.push(k);
                }
            }
        }
        let mut end = vec![0.0_f64; n];
        for &m in &order {
            let start = self.deps[m].iter().map(|&d| end[d]).fold(0.0, f64::max);
            end[m] = start + self.w[m];
        }
        order.iter().map(|&m| end[m]).fold(0.0, f64::max)
    }
}

fn die(msg: &str) -> ! {
    eprintln!("dlake-sim: {msg}");
    std::process::exit(2)
}

fn load_dag(path: &PathBuf) -> Dag {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));
    let v: Value =
        serde_json::from_str(&text).unwrap_or_else(|e| die(&format!("{}: {e}", path.display())));

    let mut deps = Vec::new();
    let mut costs = Vec::new();

    if let Some(Value::Object(mods)) = v.get("modules") {
        // .dlake v1/v2: {"modules": {name: [deps]}, "costs": {name: w}}
        let costs_map = match v.get("costs").and_then(Value::as_object) {
            Some(c) if !c.is_empty() => c,
            _ => die("the .dlake has no costs (was it profiled with --no-cost?)"),
        };
        let index: BTreeMap<&str, usize> = mods
            .keys()
            .enumerate()
            .map(|(i, m)| (m.as_str(), i))
            .collect();
        for (m, d) in mods {
            deps.push(
                d.as_array()
                    .map(|l| {
                        l.iter()
                            .filter_map(|x| x.as_str().and_then(|s| index.get(s)).copied())
                            .collect()
                    })
                    .unwrap_or_default(),
            );
            costs.push(
                costs_map
                    .get(m)
                    .and_then(Value::as_f64)
                    .unwrap_or_else(|| die(&format!("no cost for {m}"))),
            );
        }
    } else if let Value::Object(mods) = &v {
        // legacy dag.json: {name: {"deps": ["A"], "seconds"|"instr": w}}
        let index: BTreeMap<&str, usize> = mods
            .keys()
            .enumerate()
            .map(|(i, m)| (m.as_str(), i))
            .collect();
        for (m, d) in mods {
            deps.push(
                d.get("deps")
                    .and_then(Value::as_array)
                    .map(|l| {
                        l.iter()
                            .filter_map(|x| x.as_str().and_then(|s| index.get(s)).copied())
                            .collect()
                    })
                    .unwrap_or_default(),
            );
            costs.push(
                ["instr", "seconds", "w"]
                    .iter()
                    .find_map(|k| d.get(k).and_then(Value::as_f64))
                    .unwrap_or_else(|| die(&format!("{m}: no instr/seconds field"))),
            );
        }
    } else {
        die("not a .dlake and not a legacy dag.json");
    }

    let dag = Dag::new(deps, costs);
    println!(
        "{}: {} modules, {:.3} G work units, critical path {:.3} G",
        path.display(),
        dag.w.len(),
        dag.work() / 1e9,
        dag.critical_path() / 1e9
    );
    dag
}

// ---------------------------------------------------------------------------------------------
// The simulator

const NONE: usize = usize::MAX;

#[derive(Clone, Copy)]
struct Ev {
    t: f64,
    seq: u64,
    kind: u8, // 0 = compile done, 1 = v3 window closed
    a: usize,
    b: usize,
}

impl PartialEq for Ev {
    fn eq(&self, other: &Self) -> bool {
        self.t == other.t && self.seq == other.seq
    }
}
impl Eq for Ev {}
impl PartialOrd for Ev {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Ev {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.t
            .total_cmp(&other.t)
            .then_with(|| self.seq.cmp(&other.seq))
    }
}

struct Sim<'a> {
    dag: &'a Dag,
    protocol: u8,
    pods: usize,
    slots: usize,
    window: f64,
    busy: Vec<f64>,
    load: Vec<f64>,
    running: Vec<Vec<usize>>,
    /// v3: a worker has at most one request waiting for a window to close
    open: Vec<BTreeSet<usize>>,
    windows: BTreeMap<usize, (f64, Vec<usize>)>,
    built: Vec<bool>,
    missing: Vec<usize>,
    ready: BinaryHeap<Reverse<usize>>,
    owner: Vec<usize>,
    n_built: usize,
    ev: BinaryHeap<Reverse<Ev>>,
    seq: u64,
}

struct Report {
    protocol: u8,
    pods: usize,
    slots: usize,
    modules: usize,
    work: f64,
    critical_path: f64,
    makespan: f64,
    busy: Vec<f64>,
}

impl<'a> Sim<'a> {
    fn new(dag: &'a Dag, protocol: u8, pods: usize, slots: usize, window: f64) -> Sim<'a> {
        assert!((1..=4).contains(&protocol), "protocol must be 1..4");
        let slots = if protocol == 1 { 1 } else { slots.max(1) };
        let n = dag.w.len();
        let mut s = Sim {
            dag,
            protocol,
            pods,
            slots,
            window,
            busy: vec![0.0; pods],
            load: vec![0.0; pods],
            running: vec![Vec::new(); pods],
            open: vec![Default::default(); pods],
            windows: BTreeMap::new(),
            built: vec![false; n],
            missing: dag.deps.iter().map(|d| d.len()).collect(),
            ready: BinaryHeap::new(),
            owner: vec![NONE; n],
            n_built: 0,
            ev: BinaryHeap::new(),
            seq: 0,
        };
        for m in 0..n {
            if s.missing[m] == 0 {
                s.ready.push(Reverse(m));
            }
        }
        s
    }

    fn free(&self, v: usize) -> usize {
        self.slots
            .saturating_sub(self.running[v].len() + self.open[v].len())
    }

    fn push(&mut self, t: f64, kind: u8, a: usize, b: usize) {
        self.seq += 1;
        self.ev.push(Reverse(Ev {
            t,
            seq: self.seq,
            kind,
            a,
            b,
        }));
    }

    /// Pop the next module that is ready and nobody has taken.
    fn next_ready(&mut self) -> Option<usize> {
        while let Some(Reverse(m)) = self.ready.pop() {
            if self.built[m] || self.owner[m] != NONE {
                continue;
            }
            return Some(m);
        }
        None
    }

    fn start(&mut self, v: usize, m: usize, t: f64) {
        self.owner[m] = v;
        self.open[v].remove(&m);
        self.load[v] += self.dag.w[m];
        self.running[v].push(m);
        self.push(t + self.dag.w[m], 0, v, m);
    }

    fn finished(&mut self, v: usize, m: usize, t: f64) {
        self.running[v].retain(|&x| x != m);
        self.load[v] -= self.dag.w[m];
        self.busy[v] += self.dag.w[m];
        self.built[m] = true;
        self.n_built += 1;
        for &k in &self.dag.kids[m] {
            self.missing[k] -= 1;
            if self.missing[k] == 0 {
                self.ready.push(Reverse(k));
            }
        }
        self.dispatch(t, v);
    }

    /// Hand ready modules to nodes, according to the protocol. `hint` is the node that
    /// just freed up: in v1-v3 it asks the manager first, as it does in the real system.
    fn dispatch(&mut self, t: f64, hint: usize) {
        match self.protocol {
            4 => {
                while let Some(v) = (0..self.pods)
                    .filter(|&v| self.free(v) > 0)
                    .min_by(|&a, &b| {
                        self.load[a]
                            .total_cmp(&self.load[b])
                            .then_with(|| a.cmp(&b))
                    })
                {
                    match self.next_ready() {
                        Some(m) => self.start(v, m, t),
                        None => break,
                    }
                }
            }
            1 | 2 => {
                for k in 0..self.pods {
                    let v = (hint + k) % self.pods;
                    while self.free(v) > 0 {
                        match self.next_ready() {
                            Some(m) => self.start(v, m, t),
                            None => return,
                        }
                    }
                }
            }
            3 => {
                // a free worker with no pending request asks for the current head module;
                // several workers may ask for the same module inside one window
                while let Some(v) = (0..self.pods)
                    .map(|k| (hint + k) % self.pods)
                    .find(|&v| self.free(v) > 0 && self.open[v].is_empty())
                {
                    let m = match self.ready.peek() {
                        Some(&Reverse(m)) if !self.built[m] && self.owner[m] == NONE => m,
                        Some(_) => {
                            self.ready.pop();
                            continue;
                        }
                        None => break,
                    };
                    self.open[v].insert(m);
                    match self.windows.get_mut(&m) {
                        Some((_, cands)) => cands.push(v),
                        None => {
                            self.windows.insert(m, (t, vec![v]));
                            self.push(t + self.window, 1, m, 0);
                        }
                    }
                }
            }
            _ => unreachable!(),
        }
    }

    fn close_window(&mut self, m: usize, t: f64) {
        let Some((_, cands)) = self.windows.remove(&m) else {
            return;
        };
        if cands.is_empty() || self.built[m] || self.owner[m] != NONE {
            return;
        }
        let v = *cands
            .iter()
            .min_by(|&&a, &&b| {
                self.load[a]
                    .total_cmp(&self.load[b])
                    .then_with(|| a.cmp(&b))
            })
            .unwrap();
        self.start(v, m, t);
        for &u in &cands {
            if u != v {
                self.open[u].remove(&m);
            }
        }
        self.dispatch(t, v);
    }

    fn run(&mut self) -> f64 {
        self.dispatch(0.0, 0);
        let mut makespan = 0.0_f64;
        while self.n_built < self.dag.w.len() {
            let Reverse(e) = match self.ev.pop() {
                Some(e) => e,
                None => die("the DAG has a cycle, or a module can never be built"),
            };
            match e.kind {
                0 => {
                    makespan = makespan.max(e.t);
                    self.finished(e.a, e.b, e.t);
                }
                1 => self.close_window(e.a, e.t),
                _ => unreachable!(),
            }
        }
        makespan
    }
}

fn simulate(dag: &Dag, protocol: u8, pods: usize, slots: usize, window: f64) -> Report {
    let mut s = Sim::new(dag, protocol, pods, slots, window);
    let makespan = s.run();
    Report {
        protocol,
        pods,
        slots: s.slots,
        modules: dag.w.len(),
        work: dag.work(),
        critical_path: dag.critical_path(),
        makespan,
        busy: s.busy,
    }
}

// ---------------------------------------------------------------------------------------------
// Output

impl Report {
    /// mean cores busy, slot utilisation, and the load spread over nodes
    fn metrics(&self) -> (f64, f64, f64, f64, f64) {
        let mean_cores = self.work / self.makespan;
        let util = mean_cores / (self.pods * self.slots) as f64;
        let shares: Vec<f64> = self.busy.iter().map(|b| b / self.makespan).collect();
        let n = shares.len() as f64;
        let mean = shares.iter().sum::<f64>() / n;
        let var = shares.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / n;
        let cv = if mean > 0.0 { var.sqrt() / mean } else { 0.0 };
        let max = shares.iter().cloned().fold(0.0, f64::max);
        let imbalance = if mean > 0.0 { max / mean } else { 0.0 };
        (mean_cores, util, imbalance, cv, max)
    }
}

fn table(rows: &[Report]) {
    println!(
        "{:>5} {:>6} {:>4} {:>13} {:>8} {:>7} {:>7} {:>7}",
        "proto", "pods", "n", "makespan", "busy", "util", "imbal", "cv"
    );
    for r in rows {
        let (mean_cores, util, imbalance, cv, _) = r.metrics();
        println!(
            "{:>5} {:>6} {:>4} {:>13.1} {:>8.2} {:>6.1}% {:>7.2} {:>7.3}",
            r.protocol,
            r.pods,
            r.slots,
            r.makespan,
            mean_cores,
            100.0 * util,
            imbalance,
            cv
        );
    }
}

fn main() {
    let args = Args::parse();
    if args.selftest {
        selftest();
        return;
    }
    let dag = load_dag(&args.dag.unwrap_or_else(|| die("give a .dlake or dag.json")));
    let counts: Vec<usize> = match &args.sweep {
        Some(s) => s
            .split(',')
            .map(|x| {
                x.trim()
                    .parse()
                    .unwrap_or_else(|_| die(&format!("bad sweep value {x}")))
            })
            .collect(),
        None => vec![args.pods],
    };
    let mut rows = Vec::new();
    for &pods in &counts {
        let r = simulate(&dag, args.protocol, pods, args.slots, args.window);
        let (mean_cores, util, imbalance, cv, max) = r.metrics();
        if args.json {
            let busy = serde_json::to_string(
                &r.busy
                    .iter()
                    .map(|b| (b * 1000.0).round() / 1000.0)
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            println!(
                "{{\"protocol\":{},\"pods\":{},\"slots\":{},\"modules\":{},\"work\":{:.1},\
                 \"critical_path\":{:.1},\"makespan\":{:.1},\"speedup\":{:.3},\"utilization\":{:.4},\
                 \"imbalance\":{:.4},\"cv\":{:.4},\"max_node\":{:.4},\"busy\":{}}}",
                r.protocol,
                r.pods,
                r.slots,
                r.modules,
                r.work,
                r.critical_path,
                r.makespan,
                mean_cores,
                util,
                imbalance,
                cv,
                max,
                busy
            );
        } else if args.per_node {
            println!(
                "protocol {} pods {} n {}: {} modules, work {:.3} G, critical path {:.3} G",
                r.protocol,
                r.pods,
                r.slots,
                r.modules,
                r.work / 1e9,
                r.critical_path / 1e9
            );
            let mean_node = mean_cores / r.pods as f64;
            println!(
                "  makespan {:.1}, speedup {:.2}x, busy cores {:.2} of {}, slot use {:.1}%",
                r.makespan,
                mean_cores,
                mean_cores,
                (r.pods * r.slots) as f64,
                100.0 * util
            );
            println!(
                "  node load: mean {:.2} max {:.2} core(s) -> imbalance {:.3}, cv {:.3}",
                mean_node,
                max,
                if mean_node > 0.0 {
                    max / mean_node
                } else {
                    0.0
                },
                cv
            );
            for (v, b) in r.busy.iter().enumerate() {
                println!(
                    "  node {:<4} {:>12.1}  {:>5.2} cores  {:>5.1}% of its slots",
                    v + 1,
                    b,
                    b / r.makespan,
                    100.0 * b / r.makespan / r.slots as f64
                );
            }
        }
        rows.push(r);
    }
    if !args.json && !args.per_node {
        table(&rows);
    }
}

// ---------------------------------------------------------------------------------------------
// Selftest: the model's invariants, checked on tiny DAGs

fn dag_of(deps: &[&[usize]], w: &[f64]) -> Dag {
    Dag::new(deps.iter().map(|d| d.to_vec()).collect(), w.to_vec())
}

fn selftest() {
    // a chain: the makespan is the chain for every protocol
    let g = dag_of(&[&[], &[0], &[1]], &[1.0, 1.0, 1.0]);
    assert!((g.critical_path() - 3.0).abs() < 1e-9);
    for p in 1..=4 {
        let r = simulate(&g, p, 3, 2, 0.0);
        assert!((r.makespan - 3.0).abs() < 1e-9, "v{p}: {}", r.makespan);
    }

    // four independent modules
    let g = dag_of(&[&[], &[], &[], &[]], &[1.0; 4]);
    assert!((simulate(&g, 2, 2, 2, 0.0).makespan - 1.0).abs() < 1e-9);
    assert!((simulate(&g, 2, 1, 1, 0.0).makespan - 4.0).abs() < 1e-9);
    assert!((simulate(&g, 4, 4, 1, 0.0).makespan - 1.0).abs() < 1e-9);

    // v4 puts the long module on one peer and the shorts on the other
    let g = dag_of(&[&[], &[], &[], &[]], &[10.0, 1.0, 1.0, 1.0]);
    let r = simulate(&g, 4, 2, 1, 0.0);
    assert!((r.makespan - 10.0).abs() < 1e-9, "{}", r.makespan);

    // every protocol is bounded below by the critical path
    let g = dag_of(&[&[], &[0], &[0], &[1, 2]], &[1.0, 5.0, 1.0, 1.0]);
    for p in 1..=4 {
        for pods in [1, 2, 4] {
            let r = simulate(&g, p, pods, 2, 0.0);
            assert!(r.makespan >= g.critical_path() - 1e-9);
        }
    }
    println!("selftest ok");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selftest_passes() {
        selftest();
    }
}
