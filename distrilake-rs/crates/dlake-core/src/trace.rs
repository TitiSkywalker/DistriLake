//! Run traces for visualization.
//!
//! Every node can write its own trace (`--trace FILE`): one JSON line per fact it observes
//! first-hand, stamped `ts` = Unix time in seconds and `by` = its node index. `distrilake trace`
//! merges the files of one run into the event file the visualizers read (`viz/timeline.py`,
//! `viz/video.py`), in the vocabulary of the earlier prototype:
//!
//!   {"ev":"run","protocol":"p2p","nodes":["n1","n2"],"slots":{"n1":8,"n2":8},"modules":2,"t":0}
//!   {"ev":"claim","m":"A","node":"n1","t":0.5}       compile of A starts on its builder
//!   {"ev":"put","m":"A","node":"n1","bytes":1234,"build_s":0.4,"rc":0,
//!    "t_up0":0.9,"t":0.9}                            b(A) leaves the builder
//!   {"ev":"get","m":"A","node":"n2","bytes":1234,"t":1.0,"t_end":2.2}
//!                                                   b(A) sent to n2 (t), installed there (t_end)
//!   {"ev":"finish","ok":true,"t":3.0}
//!
//! `t` is seconds since the earliest `run` record. There is no store: put = b(v) is ready on
//! the builder, get = the builder's send to that peer.
//!
//! Per-node records (what each node writes):
//!   run      {role: peer, protocol: "p2p", n, workers, modules}
//!   compile  {m}                                   builder: lean starts
//!   built    {m, rc, seconds, bytes}               builder: lean finished, b(v) packed
//!   send     {m, to, bytes, t0, t1}                 peer broadcast, per recipient
//!   recv     {m, from, bytes}                       receiver: b(v) installed
//!   finish   {ok}
//! Clocks: the nodes' wall clocks are compared directly, so across hosts the merge is as good
//! as their clock synchronisation (NTP: milliseconds); on one host it is exact.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, LineWriter, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

/// Unix time in seconds.
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// One node's trace writer; a no-op without `--trace`.
pub struct Trace {
    file: Option<LineWriter<File>>,
    by: usize,
}

impl Trace {
    pub fn open(path: Option<&str>, by: usize) -> Result<Trace> {
        let file = path
            .map(|p| File::create(p).with_context(|| format!("creating trace {p}")))
            .transpose()?
            .map(LineWriter::new);
        Ok(Trace { file, by })
    }

    /// Write `rec`, stamped with `by` and with `ts` = now unless it carries its own.
    pub fn write(&mut self, mut rec: Value) {
        if let Some(f) = self.file.as_mut() {
            if rec.get("ts").is_none() {
                rec["ts"] = json!(now());
            }
            rec["by"] = json!(self.by);
            let _ = writeln!(f, "{rec}");
        }
    }
}

fn node(i: u64) -> String {
    format!("n{i}")
}

fn round6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

/// Merge the per-node traces of one run into the visualizers' event file.
pub fn merge(inputs: &[String], out: &str) -> Result<()> {
    ensure!(!inputs.is_empty(), "no trace files given");
    let mut recs: Vec<Value> = Vec::new();
    for p in inputs {
        let f = File::open(p).with_context(|| format!("reading {p}"))?;
        for (i, line) in BufReader::new(f).lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let v: Value =
                serde_json::from_str(&line).with_context(|| format!("{p}:{}: not JSON", i + 1))?;
            ensure!(
                v["ts"].is_f64() && v["by"].is_u64() && v["ev"].is_string(),
                "{p}:{}: not a distrilake trace record",
                i + 1
            );
            recs.push(v);
        }
    }
    let runs: Vec<&Value> = recs.iter().filter(|r| r["ev"] == "run").collect();
    ensure!(
        !runs.is_empty(),
        "no `run` record: were the traces written with --trace?"
    );
    let origin = runs
        .iter()
        .map(|r| r["ts"].as_f64().unwrap())
        .fold(f64::INFINITY, f64::min);
    let rel = |ts: f64| round6(ts - origin);
    let protocols: BTreeSet<&str> = runs.iter().filter_map(|r| r["protocol"].as_str()).collect();
    ensure!(
        protocols.len() == 1,
        "traces from different runs (protocols {protocols:?})"
    );
    let protocol = *protocols.iter().next().unwrap();
    // builders: peers, with their n
    let mut slots: BTreeMap<u64, u64> = BTreeMap::new();
    let mut modules = 0;
    let mut cached = 0;
    for r in &runs {
        modules = modules.max(r["modules"].as_u64().unwrap_or(0));
        cached = cached.max(r["cached"].as_u64().unwrap_or(0));
        if r["role"] == "peer" {
            slots.insert(r["by"].as_u64().unwrap(), r["n"].as_u64().unwrap_or(0));
        }
    }
    let expected = runs
        .iter()
        .find_map(|r| r["workers"].as_u64())
        .unwrap_or(slots.len() as u64);
    ensure!(
        slots.len() as u64 == expected,
        "traces of {} builders given, the run had {expected}: pass every node's trace",
        slots.len()
    );

    fn by_ev<'a>(recs: &'a [Value], ev: &'a str) -> impl Iterator<Item = &'a Value> + 'a {
        recs.iter().filter(move |r| r["ev"] == ev)
    }
    let mut compile: BTreeMap<String, (u64, f64)> = BTreeMap::new();
    for r in by_ev(&recs, "compile") {
        compile.insert(
            str_of(r, "m")?,
            (r["by"].as_u64().unwrap(), r["ts"].as_f64().unwrap()),
        );
    }
    let mut built: BTreeMap<String, &Value> = BTreeMap::new();
    for r in by_ev(&recs, "built") {
        built.insert(str_of(r, "m")?, r);
    }
    let mut send: BTreeMap<(String, u64), &Value> = BTreeMap::new();
    for r in by_ev(&recs, "send") {
        send.insert(
            (
                str_of(r, "m")?,
                r["to"].as_u64().context("send without to")?,
            ),
            r,
        );
    }

    let mut lines: Vec<Value> = Vec::new();
    for (m, b) in &built {
        let who = b["by"].as_u64().unwrap();
        let Some(&(cby, cts)) = compile.get(m) else {
            bail!("{m}: built on n{who} but its compile start is missing");
        };
        ensure!(
            cby == who,
            "{m}: compile started on n{cby} but built on n{who}"
        );
        lines.push(json!({"ev": "claim", "m": m, "node": node(who), "t": rel(cts)}));
        let built_ts = b["ts"].as_f64().unwrap();
        lines.push(json!({
            "ev": "put", "m": m, "node": node(who), "bytes": b["bytes"],
            "build_s": b["seconds"], "rc": b["rc"],
            "t_up0": rel(built_ts), "t": rel(built_ts),
        }));
    }
    for r in by_ev(&recs, "recv") {
        let m = str_of(r, "m")?;
        let to = r["by"].as_u64().unwrap();
        let t_end = r["ts"].as_f64().unwrap();
        let t0 = send
            .get(&(m.clone(), to))
            .and_then(|s| s["t0"].as_f64())
            .unwrap_or(t_end);
        let mut get = json!({"ev": "get", "m": m, "node": node(to), "bytes": r["bytes"],
                             "t": rel(t0), "t_end": rel(t_end)});
        if r["shared"].as_bool() == Some(true) {
            // a supernode notice: readiness without a transfer, which the video draws as
            // nothing and counts separately from a real (possibly unmeasured) transfer
            get["shared"] = json!(true);
        }
        lines.push(get);
    }
    let finish = by_ev(&recs, "finish")
        .filter_map(|r| r["ts"].as_f64())
        .fold(f64::NEG_INFINITY, f64::max);
    let ok = by_ev(&recs, "finish").all(|r| r["ok"] == true);
    lines.sort_by(|a, b| {
        a["t"]
            .as_f64()
            .unwrap()
            .total_cmp(&b["t"].as_f64().unwrap())
    });

    let mut w = LineWriter::new(File::create(out).with_context(|| format!("creating {out}"))?);
    let run = json!({
        "ev": "run", "protocol": protocol,
        "nodes": slots.keys().map(|&i| node(i)).collect::<Vec<_>>(),
        "slots": slots.iter().map(|(&i, &n)| (node(i), json!(n))).collect::<serde_json::Map<_, _>>(),
        "modules": modules, "cached": cached, "t0_unix": origin, "t": 0.0,
    });
    writeln!(w, "{run}")?;
    for l in &lines {
        writeln!(w, "{l}")?;
    }
    if finish.is_finite() {
        writeln!(w, "{}", json!({"ev": "finish", "ok": ok, "t": rel(finish)}))?;
    }
    let puts = built.len();
    eprintln!(
        "trace: {} modules built ({} cached, {} in the DAG), {} transfers -> {out}",
        puts,
        cached,
        modules,
        lines.len() - 2 * puts
    );
    if (puts as u64) + cached < modules {
        eprintln!("trace: warning: the run did not build every module (failed or cut short)");
    }
    Ok(())
}

fn str_of(r: &Value, k: &str) -> Result<String> {
    r[k].as_str()
        .map(str::to_string)
        .with_context(|| format!("record without {k}: {r}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write(path: &std::path::Path, recs: &[Value]) {
        let mut f = File::create(path).unwrap();
        for r in recs {
            writeln!(f, "{r}").unwrap();
        }
    }

    #[test]
    fn merge_rebuilds_the_visualizer_events() {
        let d = std::env::temp_dir().join(format!("dl-trace-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (p1, p2) = (d.join("p1"), d.join("p2"));
        // one module "A" built on n1 and sent to n2; clock 100 is t = 0
        write(
            &p1,
            &[
                json!({"ev": "run", "role": "peer", "protocol": "p2p", "n": 1, "workers": 2, "modules": 1, "ts": 100.0, "by": 1}),
                json!({"ev": "compile", "m": "A", "ts": 100.5, "by": 1}),
                json!({"ev": "built", "m": "A", "rc": 0, "seconds": 0.4, "bytes": 10, "ts": 100.9, "by": 1}),
                json!({"ev": "send", "m": "A", "to": 2, "bytes": 10, "t0": 101.0, "t1": 101.1, "ts": 101.1, "by": 1}),
                json!({"ev": "finish", "ok": true, "ts": 103.0, "by": 1}),
            ],
        );
        write(
            &p2,
            &[
                json!({"ev": "run", "role": "peer", "protocol": "p2p", "n": 1, "workers": 2, "modules": 1, "ts": 100.1, "by": 2}),
                json!({"ev": "recv", "m": "A", "from": 1, "bytes": 10, "ts": 102.2, "by": 2}),
                json!({"ev": "finish", "ok": true, "ts": 103.0, "by": 2}),
            ],
        );
        let out = d.join("run.jsonl");
        merge(
            &[p1.display().to_string(), p2.display().to_string()],
            out.to_str().unwrap(),
        )
        .unwrap();
        let ev: Vec<Value> = std::fs::read_to_string(&out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(ev[0]["ev"], "run");
        assert_eq!(ev[0]["protocol"], "p2p");
        assert_eq!(ev[0]["nodes"], json!(["n1", "n2"]));
        let claim = ev.iter().find(|e| e["ev"] == "claim").unwrap();
        let put = ev.iter().find(|e| e["ev"] == "put").unwrap();
        let get = ev.iter().find(|e| e["ev"] == "get").unwrap();
        assert_eq!(claim["node"], "n1");
        assert_eq!(claim["t"], 0.5); // 100.5 - 100.0
        assert_eq!(put["t"], 0.9); // b(v) is ready on its builder
        assert_eq!(get["node"], "n2");
        assert_eq!(get["t"], 1.0); // the builder's send began
        assert_eq!(get["t_end"], 2.2); // installed on n2
        let ts: Vec<f64> = ev.iter().map(|e| e["t"].as_f64().unwrap()).collect();
        assert!(ts.windows(2).all(|w| w[0] <= w[1]), "not sorted: {ts:?}");
        // a missing peer trace is refused
        assert!(merge(&[p1.display().to_string()], "/dev/null").is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
