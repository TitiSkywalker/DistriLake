//! The all-reduce after a build: every node ends with the whole run's trace.
//!
//! Each node wrote its own records with `trace::Trace`. When the build ends, the nodes exchange
//! those records over the same addressing the build used, so every node writes the merged
//! trace to `save_trace`:
//!
//! * v1-v3: each worker sends its records to the manager; the manager merges them with its own
//!   and sends the result back to every worker.
//! * v4: every peer sends its records to every other peer and merges the N-1 answers.
//!
//! The exchange has its own first message (`"op":"trace"`, carrying node, input fingerprints
//! and token) instead of the build's hello, so a late merge connection can never be mistaken
//! for a build link. A node that has died is an error: the run is fail-fast, and a partial
//! merge would be silently wrong.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::comm::{connect, Reader, Writer};
use crate::proto::{recv_msg, send, Hello};

/// How long the merge waits for the slowest node.
const WAIT: Duration = Duration::from_secs(300);
/// How long a connection may take to present its trace message.
const HELLO: Duration = Duration::from_secs(30);

pub enum Role {
    /// v1-v3, node 1: listen and collect from `workers` workers
    Manager { listen: String, workers: usize },
    /// v1-v3, node 2..N+1
    Worker { manager: String, id: usize },
    /// v4: every node, all addresses in index order (own entry = bind address)
    Peer { addrs: Vec<String>, id: usize },
}

/// The two messages of the trace exchange. `records` is a list of JSON values: these are the
/// nodes' own trace lines, deliberately unstructured.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
enum TraceWire {
    Trace {
        node: usize,
        dag: String,
        #[serde(default)]
        costs: Option<String>,
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        supernodes: Option<String>,
        #[serde(default)]
        token: Option<String>,
        #[serde(default)]
        records: Vec<Value>,
    },
    TraceAll {
        #[serde(default)]
        records: Vec<Value>,
    },
}

fn trace_msg(node: usize, hello: &Hello, records: &[Value]) -> TraceWire {
    TraceWire::Trace {
        node,
        dag: hello.dag.clone(),
        costs: hello.costs.clone(),
        project: hello.project.clone(),
        supernodes: hello.supernodes.clone(),
        token: hello.token.clone(),
        records: records.to_vec(),
    }
}

/// Check a `trace` message against our hello; returns its node and records.
fn check_msg(msg: TraceWire, hello: &Hello) -> Result<(usize, Vec<Value>)> {
    let TraceWire::Trace {
        node,
        dag,
        costs,
        project,
        supernodes,
        token,
        records,
    } = msg
    else {
        bail!("expected a trace message");
    };
    ensure!(token == hello.token, "node {node}: wrong or missing token");
    ensure!(dag == hello.dag, "node {node} has a different DAG");
    ensure!(costs == hello.costs, "node {node} has different costs w(v)");
    if let Some(p) = &hello.project {
        ensure!(
            project.as_deref() == Some(p.as_str()),
            "node {node} has a different Lean project"
        );
    }
    if let Some(s) = &hello.supernodes {
        ensure!(
            supernodes.as_deref() == Some(s.as_str()),
            "node {node} has a different supernode partition"
        );
    }
    Ok((node, records))
}

/// The records of a reply: a `trace` from a peer, a `trace-all` from a manager.
fn records_of(msg: TraceWire) -> Vec<Value> {
    match msg {
        TraceWire::Trace { records, .. } | TraceWire::TraceAll { records } => records,
    }
}

pub fn run(role: Role, hello: Hello, local: &Path, out: Option<&Path>) -> Result<()> {
    let mine = read(local)?;
    let merged = match role {
        Role::Worker { manager, id } => retry(|| {
            let s = connect(&manager)?;
            let (mut r, mut w) = split(s);
            send(&mut w, &trace_msg(id, &hello, &mine), None)?;
            Ok(records_of(recv_msg::<TraceWire>(&mut r)?))
        })
        .with_context(|| {
            format!("trace merge: exchanging records with the manager at {manager}")
        })?,
        Role::Manager { listen, workers } => {
            let listener = TcpListener::bind(&listen)
                .with_context(|| format!("trace merge: bind {listen}"))?;
            let mut seen: BTreeMap<usize, (Vec<Value>, Writer)> = BTreeMap::new();
            while seen.len() < workers {
                let (node, recs, (_r, w)) = accept_trace(&listener, &hello, WAIT, &mut |node| {
                    ensure!(
                        (2..=workers + 1).contains(&node),
                        "node {node} outside 2..={}",
                        workers + 1
                    );
                    ensure!(!seen.contains_key(&node), "node {node} connected twice");
                    Ok(())
                })?;
                seen.insert(node, (recs, w));
            }
            let mut all = mine.clone();
            for (recs, _) in seen.values() {
                all.extend(recs.iter().cloned());
            }
            sort(&mut all);
            for (node, (_, w)) in seen.iter_mut() {
                send(
                    w,
                    &TraceWire::TraceAll {
                        records: all.clone(),
                    },
                    None,
                )
                .with_context(|| format!("trace merge: sending the merged trace to node {node}"))?;
            }
            all
        }
        Role::Peer { addrs, id } => {
            ensure!(
                id >= 1 && id <= addrs.len(),
                "peer id {id} of {} addresses",
                addrs.len()
            );
            let listener = TcpListener::bind(&addrs[id - 1])
                .with_context(|| format!("trace merge: bind {}", addrs[id - 1]))?;
            let mut all = mine.clone();
            for j in 1..id {
                let mut theirs = retry(|| {
                    let s = connect(&addrs[j - 1])?;
                    let (mut r, mut w) = split(s);
                    send(&mut w, &trace_msg(id, &hello, &mine), None)?;
                    Ok(records_of(recv_msg::<TraceWire>(&mut r)?))
                })
                .with_context(|| format!("trace merge: exchanging records with peer {j}"))?;
                all.append(&mut theirs);
            }
            let mut admitted = BTreeSet::new();
            let mut accepted: Vec<(usize, Vec<Value>, Writer)> = Vec::new();
            while admitted.len() < addrs.len() - id {
                let (node, recs, (_r, w)) = accept_trace(&listener, &hello, WAIT, &mut |node| {
                    ensure!(
                        (id + 1..=addrs.len()).contains(&node),
                        "node {node} outside {}..={}",
                        id + 1,
                        addrs.len()
                    );
                    ensure!(admitted.insert(node), "node {node} connected twice");
                    Ok(())
                })?;
                accepted.push((node, recs, w));
            }
            for (_, recs, mut w) in accepted {
                all.extend(recs);
                send(&mut w, &trace_msg(id, &hello, &mine), None)?;
            }
            sort(&mut all);
            all
        }
    };
    if let Some(p) = out {
        write(p, &merged)?;
        eprintln!("trace: {} records -> {}", merged.len(), p.display());
    }
    Ok(())
}

fn split(s: TcpStream) -> (Reader, Writer) {
    (
        BufReader::with_capacity(1 << 20, s.try_clone().expect("clone socket")),
        Writer::with_capacity(1 << 20, s),
    )
}

/// Retry an exchange with backoff. The dialing side can reach a node whose *build* listener is
/// still open: the connection is reset when that listener closes, so the exchange is repeated
/// until the node's merge listener answers.
fn retry<T>(mut f: impl FnMut() -> Result<T>) -> Result<T> {
    let mut last = None;
    for attempt in 0..60u32 {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis((100u64 << attempt.min(4)).min(1000)));
    }
    Err(last.unwrap())
}

fn sort(all: &mut [Value]) {
    all.sort_by(|a, b| {
        a["ts"]
            .as_f64()
            .unwrap_or(0.0)
            .partial_cmp(&b["ts"].as_f64().unwrap_or(0.0))
            .unwrap()
    });
}

/// Accept one trace connection within `wait`: a listener kept non-blocking, a first frame that
/// must be a `trace` message with matching inputs, and the node admitted by `admit`.
fn accept_trace(
    listener: &TcpListener,
    hello: &Hello,
    wait: Duration,
    admit: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<(usize, Vec<Value>, (Reader, Writer))> {
    let deadline = Instant::now() + wait;
    listener.set_nonblocking(true)?;
    let out = loop {
        match listener.accept() {
            Ok((s, addr)) => {
                s.set_nonblocking(false)?;
                s.set_read_timeout(Some(HELLO))?;
                let (mut r, w) = split(s);
                match recv_msg::<TraceWire>(&mut r).and_then(|msg| {
                    let (node, recs) = check_msg(msg, hello)?;
                    admit(node)?;
                    Ok((node, recs))
                }) {
                    Ok((node, recs)) => {
                        s_ref(&r)?;
                        break Ok((node, recs, (r, w)));
                    }
                    Err(e) => eprintln!("trace merge: rejected a connection from {addr}: {e:#}"),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    break Err(anyhow::anyhow!("no connection within {} s", wait.as_secs()));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => break Err(e.into()),
        }
    };
    listener.set_nonblocking(false)?;
    out
}

/// The accepted socket needs its read timeout cleared for the records that follow.
fn s_ref(r: &Reader) -> Result<()> {
    r.get_ref().set_read_timeout(None)?;
    Ok(())
}

fn read(path: &Path) -> Result<Vec<Value>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let f = File::open(path).with_context(|| format!("reading trace {}", path.display()))?;
    let mut out = Vec::new();
    for (i, line) in BufReader::new(f).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        out.push(
            serde_json::from_str(&line)
                .with_context(|| format!("{}:{}: not a trace record", path.display(), i + 1))?,
        );
    }
    Ok(out)
}

fn write(path: &Path, recs: &[Value]) -> Result<()> {
    let mut f = File::create(path).with_context(|| format!("writing {}", path.display()))?;
    for r in recs {
        writeln!(f, "{r}")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_foreign_fingerprints() {
        let hello = Hello {
            dag: "d".into(),
            costs: Some("c".into()),
            project: Some("p".into()),
            supernodes: None,
            token: None,
        };
        let ok = trace_msg(2, &hello, &[]);
        assert_eq!(check_msg(ok.clone(), &hello).unwrap().0, 2);
        // the build's hello is not a trace message
        assert!(serde_json::from_value::<TraceWire>(json!({"op": "hello", "node": 2})).is_err());
        let mut other = hello.clone();
        other.project = Some("q".into());
        assert!(check_msg(ok.clone(), &other).is_err());
        // a different supernode partition is refused too
        let mut supers = hello.clone();
        supers.supernodes = Some("2-3".into());
        assert!(check_msg(ok, &supers).is_err());
    }

    #[test]
    fn trace_messages_keep_their_wire_shape() {
        let hello = Hello {
            dag: "d".into(),
            costs: None,
            project: None,
            supernodes: None,
            token: None,
        };
        let v = serde_json::to_value(trace_msg(3, &hello, &[json!({"ev": "run"})])).unwrap();
        assert_eq!(v["op"], "trace");
        assert_eq!(v["node"], 3);
        assert_eq!(v["records"][0]["ev"], "run");
        let all = serde_json::to_value(TraceWire::TraceAll {
            records: vec![json!({"ts": 1.0})],
        })
        .unwrap();
        assert_eq!(all["op"], "trace-all");
        assert_eq!(all["records"][0]["ts"], 1.0);
    }

    #[test]
    fn sorts_by_time() {
        let mut v = vec![json!({"ts": 2.0}), json!({"ts": 1.0})];
        sort(&mut v);
        assert_eq!(v[0]["ts"], 1.0);
    }
}
