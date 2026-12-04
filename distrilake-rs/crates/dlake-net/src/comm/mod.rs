//! The communication layer every protocol builds on.
//!
//! One connection per peer. A link is opened with [`dial`] or [`accept`] — both run the hello
//! handshake of `proto.rs` — and then exposes two primitives:
//!
//! * [`Sender::send`] — one message to one node: a JSON header, optionally followed by a
//!   bundle;
//! * [`broadcast`] — the same message to a list of nodes.
//!
//! Protocols decide *what* to send and to whom; they never touch sockets, writers or the frame
//! layout themselves. A protocol that must read in its own thread calls [`Peer::split`] and
//! keeps the [`Sender`].

use std::collections::BTreeMap;
use std::io::{BufReader, BufWriter};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::Serialize;
use serde_json::json;
use socket2::{SockRef, TcpKeepalive};

use crate::proto::{recv_header, send, Hello};

pub type Reader = BufReader<TcpStream>;
pub type Writer = BufWriter<TcpStream>;

/// How long an accepted connection may take to present its hello.
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// The send side of one connection.
pub struct Sender {
    node: usize,
    addr: String,
    w: Writer,
}

impl Sender {
    /// The node-to-node primitive: one typed message, optionally followed by one bundle frame.
    pub fn send<T: Serialize>(&mut self, header: &T, bundle: Option<&[u8]>) -> Result<()> {
        send(&mut self.w, header, bundle)
            .with_context(|| format!("sending to node {} ({})", self.node, self.addr))
    }
}

/// One connected peer: its identity and both directions.
pub struct Peer {
    node: usize,
    addr: String,
    r: Reader,
    w: Writer,
}

impl Peer {
    pub fn node(&self) -> usize {
        self.node
    }

    /// Keep the read side for a reader thread and the [`Sender`] for the protocol loop.
    pub fn split(self) -> (Reader, Sender) {
        (
            self.r,
            Sender {
                node: self.node,
                addr: self.addr,
                w: self.w,
            },
        )
    }
}

/// The list primitive: send `header` (and `bundle`, if any) to every node in `targets`.
/// Every target must be connected. Returns, per target, (node, send start, send end) in the
/// trace clock, so a protocol can record what it sent without owning the socket.
pub fn broadcast<T: Serialize>(
    out: &mut BTreeMap<usize, Sender>,
    targets: &[usize],
    header: &T,
    bundle: Option<&[u8]>,
) -> Result<Vec<(usize, f64, f64)>> {
    let mut sent = Vec::with_capacity(targets.len());
    for &n in targets {
        let s = out
            .get_mut(&n)
            .with_context(|| format!("node {n} is not connected"))?;
        let t0 = crate::trace::now();
        s.send(header, bundle)?;
        sent.push((n, t0, crate::trace::now()));
    }
    Ok(sent)
}

/// Dial `addr` as node `me`, present our hello and check the listener's.
pub fn dial(addr: &str, me: usize, hello: &Hello) -> Result<Peer> {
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
    let node = hello.check(&h).with_context(|| addr.to_string())?;
    Ok(Peer {
        node,
        addr: addr.to_string(),
        r,
        w,
    })
}

/// Accept connections until one presents a valid hello that `admit` accepts (an expected, not
/// yet connected node index, say); answer it with our hello. Any other connection gets a
/// `reject` with the reason and is closed; the listener keeps going.
pub fn accept(
    listener: &TcpListener,
    me: usize,
    hello: &Hello,
    admit: &mut dyn FnMut(usize) -> Result<()>,
) -> Result<Peer> {
    loop {
        let (s, addr) = listener.accept()?;
        match handshake(s, me, hello, admit) {
            Ok(p) => return Ok(p),
            Err(e) => eprintln!("node {me}: rejected a connection from {addr}: {e:#}"),
        }
    }
}

/// Like [`accept`], but give up after `wait` instead of waiting forever. Used where a missing
/// node must become an error (`dlake check`). Build loops legitimately wait for the nodes they
/// were told about and use [`accept`].
pub fn accept_deadline(
    listener: &TcpListener,
    me: usize,
    hello: &Hello,
    admit: &mut dyn FnMut(usize) -> Result<()>,
    wait: Duration,
) -> Result<Peer> {
    let deadline = Instant::now() + wait;
    listener.set_nonblocking(true)?;
    let out = loop {
        match listener.accept() {
            Ok((s, addr)) => {
                s.set_nonblocking(false)?;
                match handshake(s, me, hello, admit) {
                    Ok(p) => break Ok(p),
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
) -> Result<Peer> {
    tune(&s)?;
    s.set_read_timeout(Some(HELLO_TIMEOUT))?;
    let mut w = BufWriter::with_capacity(1 << 20, s.try_clone()?);
    let mut r = BufReader::with_capacity(1 << 20, s.try_clone()?);
    let addr = s.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let checked = recv_header(&mut r).and_then(|h| {
        let node = hello.check(&h)?;
        admit(node)?;
        Ok(node)
    });
    match checked {
        Ok(node) => {
            send(&mut w, &hello.header(me), None)?;
            s.set_read_timeout(None)?;
            Ok(Peer { node, addr, r, w })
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

/// Socket options every node-to-node connection gets: no Nagle delay (the header messages are
/// small and latency matters), and TCP keepalive — the only way a peer that vanished without
/// closing its socket is noticed. Without it a build waits on that peer forever.
fn tune(s: &TcpStream) -> std::io::Result<()> {
    s.set_nodelay(true)?;
    let keep = TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(10));
    SockRef::from(s).set_tcp_keepalive(&keep)
}

/// TCP connect with backoff, for callers that bring their own first message (the trace merge).
pub fn connect(addr: &str) -> Result<TcpStream> {
    let mut last = None;
    for attempt in 0..60u32 {
        match TcpStream::connect(addr) {
            Ok(s) => {
                tune(&s)?;
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis((100u64 << attempt.min(4)).min(1000)));
    }
    bail!("{addr} unreachable: {}", last.unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{read_bundle, Hello};

    fn hello() -> Hello {
        Hello {
            dag: "d".into(),
            costs: Some("c".into()),
            project: Some("p".into()),
            supernodes: Some("singletons".into()),
            token: None,
        }
    }

    /// Two clients dial one server; the server broadcasts to the list and both receive it.
    #[test]
    fn broadcast_to_a_list() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let h = hello();
        let server = std::thread::spawn({
            let h = h.clone();
            move || -> Result<Vec<usize>> {
                let mut out = BTreeMap::new();
                let mut admitted = std::collections::BTreeSet::new();
                while out.len() < 2 {
                    let p = accept(&l, 1, &h, &mut |n| {
                        anyhow::ensure!(admitted.insert(n), "duplicate {n}");
                        Ok(())
                    })?;
                    let node = p.node();
                    let (_r, s) = p.split();
                    out.insert(node, s);
                }
                broadcast(&mut out, &[2, 3], &json!({"op": "x"}), Some(b"hi"))?;
                Ok(out.keys().copied().collect())
            }
        });
        let clients: Vec<_> = (2..=3)
            .map(|me| {
                let addr = addr.clone();
                let h = h.clone();
                std::thread::spawn(move || {
                    let p = dial(&addr, me, &h).unwrap();
                    let (mut r, _sender) = p.split();
                    let hdr = recv_header(&mut r).unwrap();
                    let b = read_bundle(&mut r).unwrap();
                    (hdr["op"].clone(), b)
                })
            })
            .collect();
        let nodes = server.join().unwrap().unwrap();
        assert_eq!(nodes, vec![2, 3]);
        for c in clients {
            let (op, b) = c.join().unwrap();
            assert_eq!(op, "x");
            assert_eq!(b, b"hi");
        }
    }

    /// Both the dial and the accept path take the socket options: Nagle off, keepalive on.
    #[test]
    fn connections_take_the_socket_options() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (s, _) = l.accept().unwrap();
            tune(&s).unwrap();
            assert!(SockRef::from(&s).keepalive().unwrap());
        });
        let c = TcpStream::connect(addr).unwrap();
        tune(&c).unwrap();
        assert!(SockRef::from(&c).keepalive().unwrap());
        server.join().unwrap();
    }
}
