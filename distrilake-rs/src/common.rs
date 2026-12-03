//! Helpers shared by every paradigm: local readiness tracking, and opening connections with
//! the hello handshake (see proto.rs).

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufReader, BufWriter};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::json;

use crate::dag::Dag;
use crate::proto::{recv_header, send, Hello};

pub type Reader = BufReader<TcpStream>;
pub type Writer = BufWriter<TcpStream>;

/// How long an accepted connection may take to present its hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// b(m) is now present locally: return the modules whose imports are now all present.
pub fn arrived(
    m: &str,
    dag: &Dag,
    have: &mut BTreeSet<String>,
    missing: &mut BTreeMap<&str, usize>,
) -> Vec<String> {
    let mut ready = Vec::new();
    if !have.insert(m.to_string()) {
        return ready;
    }
    let Some(kids) = dag.kids.get(m) else {
        return ready; // callers check membership; never index with an unknown name
    };
    for k in kids {
        let n = missing.get_mut(k.as_str()).unwrap();
        *n -= 1;
        if *n == 0 {
            ready.push(k.clone());
        }
    }
    ready
}

/// Dial `addr` as node `me`, present our hello and check the listener's; returns the listener's
/// node index and the connection.
pub fn dial(addr: &str, me: usize, hello: &Hello) -> Result<(usize, Reader, Writer)> {
    let s = connect(addr)?;
    let mut w = BufWriter::with_capacity(1 << 20, s.try_clone()?);
    let mut r = BufReader::with_capacity(1 << 20, s);
    send(&mut w, &hello.header(me), None)?;
    let h = recv_header(&mut r).with_context(|| format!("{addr}: no answer to hello"))?;
    if h["op"] == "reject" {
        bail!(
            "{addr} rejected this node: {}",
            h["why"].as_str().unwrap_or("?")
        );
    }
    let peer = hello.check(&h).with_context(|| addr.to_string())?;
    Ok((peer, r, w))
}

/// Accept connections until one presents a valid hello that `admit` accepts (e.g. an expected,
/// not yet connected node index); answer it with our hello. Any other connection gets a
/// `reject` with the reason and is closed; the listener keeps going.
pub fn accept(
    listener: &TcpListener,
    me: usize,
    hello: &Hello,
    admit: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<(usize, Reader, Writer)> {
    loop {
        let (s, addr) = listener.accept()?;
        match handshake(s, me, hello, admit) {
            Ok(c) => return Ok(c),
            Err(e) => eprintln!("node {me}: rejected a connection from {addr}: {e:#}"),
        }
    }
}

/// Like `accept`, but give up after `wait` instead of waiting forever. Used where a missing
/// node must become an error (`dlake check`, the trace merge). `accept` itself is unchanged:
/// the build loops legitimately wait for the nodes they were told about.
pub fn accept_deadline(
    listener: &TcpListener,
    me: usize,
    hello: &Hello,
    admit: &mut dyn FnMut(usize) -> Result<()>,
    wait: Duration,
) -> Result<(usize, Reader, Writer)> {
    let deadline = Instant::now() + wait;
    listener.set_nonblocking(true)?;
    let out = loop {
        match listener.accept() {
            Ok((s, addr)) => {
                s.set_nonblocking(false)?;
                match handshake(s, me, hello, admit) {
                    Ok(c) => break Ok(c),
                    Err(e) => eprintln!("node {me}: rejected a connection from {addr}: {e:#}"),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    break Err(anyhow::anyhow!(
                        "node {me}: no connection within {} s",
                        wait.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => break Err(e.into()),
        }
    };
    listener.set_nonblocking(false)?;
    out
}

fn handshake(
    s: TcpStream,
    me: usize,
    hello: &Hello,
    admit: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<(usize, Reader, Writer)> {
    s.set_nodelay(true)?;
    s.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let mut w = BufWriter::with_capacity(1 << 20, s.try_clone()?);
    let mut r = BufReader::with_capacity(1 << 20, s.try_clone()?);
    let checked = recv_header(&mut r).and_then(|h| {
        let node = hello.check(&h)?;
        admit(node)?;
        Ok(node)
    });
    match checked {
        Ok(node) => {
            send(&mut w, &hello.header(me), None)?;
            s.set_read_timeout(None)?;
            Ok((node, r, w))
        }
        Err(e) => {
            let _ = send(
                &mut w,
                &json!({"op": "reject", "why": format!("{e:#}")}),
                None,
            );
            Err(e)
        }
    }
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
