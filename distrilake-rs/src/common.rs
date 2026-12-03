//! Helpers shared by every paradigm: local readiness tracking and connecting to a peer.

use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpStream;
use std::time::Duration;

use anyhow::{bail, Result};

use crate::dag::Dag;

/// b(m) is now present locally: return the modules whose imports are now all present.
pub fn arrived(m: &str, dag: &Dag, have: &mut BTreeSet<String>, missing: &mut BTreeMap<&str, usize>) -> Vec<String> {
    let mut ready = Vec::new();
    if !have.insert(m.to_string()) {
        return ready;
    }
    for k in &dag.kids[m] {
        let n = missing.get_mut(k.as_str()).unwrap();
        *n -= 1;
        if *n == 0 {
            ready.push(k.clone());
        }
    }
    ready
}

pub fn connect(addr: &str) -> Result<TcpStream> {
    let mut last = None;
    for attempt in 0..60u32 {
        match TcpStream::connect(addr) {
            Ok(s) => {
                s.set_nodelay(true)?;
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis((100u64 << attempt.min(4)).min(1000)));
    }
    bail!("{addr} unreachable: {}", last.unwrap())
}
