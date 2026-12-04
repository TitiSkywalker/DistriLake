//! Wire format shared by every protocol: a message is a JSON header frame, optionally followed
//! by one bundle frame. A frame is [u64 little-endian length][bytes].
//!
//! Every connection starts with a hello from the dialing node, checked by the listener:
//!   {"op":"hello","node":i,"dag":FP,"costs":FP|null,"token":T|null}
//! `dag` and `costs` are fingerprints of the inputs (every node must build the same G with the
//! same w(v)); `token` is the optional shared secret (--token / DISTRILAKE_TOKEN). The token is
//! sent in clear: it keeps stray or misconfigured processes out, it is not encryption.
//!
//! Protocols 1-3, worker <-> manager:
//!   worker  -> manager  {"op":"request","m":v[,"workload":W]}  worker holds every bundle v imports
//!   manager -> worker   {"op":"build","m":v}                 v is assigned to this worker
//!   manager -> worker   {"op":"refuse","m":v}                v is assigned to another worker
//!   worker  -> manager  {"op":"done","m":v,"rc","instr_u","instr_k","seconds","log"} + b(v)
//!   manager -> worker   {"op":"bundle","m":v} + b(v)         pushed to every other worker
//!   manager -> worker   {"op":"finish","ok":bool}            every module is built (or one failed)
//! Protocol 4, worker <-> worker: see protocol4.rs (vote, bundle, complete).
//!
//! A bundle is a sequence of [u32 name length][name][u64 data length][data] entries. Names are
//! paths relative to the build directory (e.g. "lib/lean/A/B.olean", "ir/A/B.c"), so every
//! node installs them under its own workspace.

use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};

/// Largest header frame accepted (a `done` header carries the compile log).
pub const MAX_HEADER: u64 = 64 << 20;
/// Largest bundle frame accepted.
pub const MAX_BUNDLE: u64 = 4 << 30;

pub fn write_frame(w: &mut impl Write, data: &[u8]) -> io::Result<()> {
    w.write_all(&(data.len() as u64).to_le_bytes())?;
    w.write_all(data)
}

/// Read one frame of at most `max` bytes; a larger declared length is an error, so a corrupt
/// or hostile peer cannot make this node allocate arbitrary memory.
pub fn read_frame(r: &mut impl Read, max: u64) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 8];
    r.read_exact(&mut len)?;
    let len = u64::from_le_bytes(len);
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("frame of {len} bytes exceeds the limit of {max}"),
        ));
    }
    let mut buf = vec![0u8; len as usize];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn read_bundle(r: &mut impl Read) -> io::Result<Vec<u8>> {
    read_frame(r, MAX_BUNDLE)
}

pub fn send<T: serde::Serialize>(
    w: &mut impl Write,
    header: &T,
    bundle: Option<&[u8]>,
) -> io::Result<()> {
    write_frame(w, &serde_json::to_vec(header).expect("json"))?;
    if let Some(b) = bundle {
        write_frame(w, b)?;
    }
    w.flush()
}

pub fn recv_header(r: &mut impl Read) -> Result<Value> {
    Ok(serde_json::from_slice(&read_frame(r, MAX_HEADER)?)?)
}

/// Read one header frame as a typed message. The frame's size limit is the one [`recv_header`]
/// uses, so a typed reader keeps the same bound on what a peer can make this node allocate.
pub fn recv_msg<T: serde::de::DeserializeOwned>(r: &mut impl Read) -> Result<T> {
    Ok(serde_json::from_slice(&read_frame(r, MAX_HEADER)?)?)
}

/// What a node presents in its hello, and what it expects from the nodes that dial it.
#[derive(Clone)]
pub struct Hello {
    pub dag: String,
    pub costs: Option<String>,
    /// fingerprint of the whole project (`dlake::fingerprint`). A node that sends one requires
    /// the same one; the legacy `worker`/`peer` links send none and are not compared.
    pub project: Option<String>,
    /// the supernode partition (`config::Supernodes::fingerprint`): nodes that disagree on who
    /// shares a disk must not build together. Optional for the legacy subcommands.
    pub supernodes: Option<String>,
    pub token: Option<String>,
}

impl Hello {
    pub fn header(&self, node: usize) -> Value {
        json!({"op": "hello", "node": node, "dag": self.dag, "costs": self.costs,
               "project": self.project, "supernodes": self.supernodes, "token": self.token})
    }

    /// Check a received hello; returns the sender's node index.
    pub fn check(&self, h: &Value) -> Result<usize> {
        ensure!(h["op"] == "hello", "expected hello, got {}", h["op"]);
        let node = h["node"].as_u64().context("hello without node")? as usize;
        ensure!(
            h["token"].as_str() == self.token.as_deref(),
            "node {node}: wrong or missing token"
        );
        ensure!(
            h["dag"].as_str() == Some(self.dag.as_str()),
            "node {node} has a different DAG (fingerprint {} here, {} there)",
            self.dag,
            h["dag"]
        );
        ensure!(
            h["costs"].as_str() == self.costs.as_deref(),
            "node {node} has different costs w(v)"
        );
        if let Some(project) = &self.project {
            ensure!(
                h["project"].as_str() == Some(project.as_str()),
                "node {node} has a different Lean project (fingerprint {project} here, {} there)",
                h["project"]
            );
        }
        if let Some(supers) = &self.supernodes {
            ensure!(
                h["supernodes"].as_str() == Some(supers.as_str()),
                "node {node} has a different supernode partition ({supers} here, {} there)",
                h["supernodes"]
            );
        }
        Ok(node)
    }
}

/// Pack the given files (absolute paths) under names relative to `root`.
pub fn bundle(root: &Path, files: &[std::path::PathBuf]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for f in files {
        let name = f
            .strip_prefix(root)
            .with_context(|| format!("{} not under {}", f.display(), root.display()))?;
        let name = name.to_str().context("non-utf8 path")?;
        let data = std::fs::read(f).with_context(|| format!("reading {}", f.display()))?;
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(&data);
    }
    Ok(out)
}

/// Install a bundle under `root` (each file written to a temp name, then renamed). A malformed
/// bundle is an error, never a panic.
pub fn unbundle(root: &Path, mut b: &[u8]) -> Result<()> {
    fn take<'a>(b: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
        if b.len() < n {
            bail!("truncated bundle");
        }
        let (head, rest) = b.split_at(n);
        *b = rest;
        Ok(head)
    }
    while !b.is_empty() {
        let n = u32::from_le_bytes(take(&mut b, 4)?.try_into()?) as usize;
        let name = std::str::from_utf8(take(&mut b, n)?).context("non-utf8 bundle entry")?;
        let d = u64::from_le_bytes(take(&mut b, 8)?.try_into()?);
        let data = take(
            &mut b,
            usize::try_from(d).context("bundle entry too large")?,
        )?;
        if name.starts_with('/')
            || name
                .split('/')
                .any(|c| c == ".." || c == "." || c.is_empty())
        {
            bail!("unsafe bundle entry {name:?}");
        }
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().context("bundle entry without parent")?)?;
        let tmp = path.with_extension("dl-tmp");
        std::fs::write(&tmp, data)?;
        std::fs::rename(&tmp, &path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_round_trip() {
        let src = std::env::temp_dir().join(format!("dl-src-{}", std::process::id()));
        let dst = std::env::temp_dir().join(format!("dl-dst-{}", std::process::id()));
        std::fs::create_dir_all(src.join("lib/lean/A")).unwrap();
        std::fs::write(src.join("lib/lean/A/B.olean"), b"olean").unwrap();
        std::fs::write(src.join("lib/lean/A/B.ilean"), b"").unwrap();
        let files = vec![
            src.join("lib/lean/A/B.olean"),
            src.join("lib/lean/A/B.ilean"),
        ];
        let b = bundle(&src, &files).unwrap();
        unbundle(&dst, &b).unwrap();
        assert_eq!(
            std::fs::read(dst.join("lib/lean/A/B.olean")).unwrap(),
            b"olean"
        );
        assert_eq!(std::fs::read(dst.join("lib/lean/A/B.ilean")).unwrap(), b"");
        std::fs::remove_dir_all(&src).unwrap();
        std::fs::remove_dir_all(&dst).unwrap();
    }

    #[test]
    fn rejects_escaping_names() {
        let mut b = Vec::new();
        let name = b"../evil";
        b.extend_from_slice(&(name.len() as u32).to_le_bytes());
        b.extend_from_slice(name);
        b.extend_from_slice(&0u64.to_le_bytes());
        assert!(unbundle(Path::new("/tmp/x"), &b).is_err());
    }

    #[test]
    fn truncated_bundles_are_errors() {
        let src = std::env::temp_dir().join(format!("dl-trunc-{}", std::process::id()));
        std::fs::create_dir_all(src.join("lib")).unwrap();
        std::fs::write(src.join("lib/X.olean"), b"0123456789").unwrap();
        let b = bundle(&src, &[src.join("lib/X.olean")]).unwrap();
        let dst = std::env::temp_dir().join(format!("dl-trunc-dst-{}", std::process::id()));
        for cut in 1..b.len() {
            assert!(unbundle(&dst, &b[..cut]).is_err(), "cut at {cut}");
        }
        // a huge declared data length must not panic either
        let mut h = Vec::new();
        h.extend_from_slice(&1u32.to_le_bytes());
        h.extend_from_slice(b"x");
        h.extend_from_slice(&u64::MAX.to_le_bytes());
        assert!(unbundle(&dst, &h).is_err());
        std::fs::remove_dir_all(&src).unwrap();
        let _ = std::fs::remove_dir_all(&dst);
    }

    #[test]
    fn oversized_frames_are_refused() {
        let mut f = Vec::new();
        write_frame(&mut f, &[7u8; 100]).unwrap();
        assert!(read_frame(&mut &f[..], 99).is_err());
        assert_eq!(read_frame(&mut &f[..], 100).unwrap(), vec![7u8; 100]);
    }

    #[test]
    fn hello_checks_inputs_and_token() {
        let me = Hello {
            dag: "a".into(),
            costs: Some("c".into()),
            project: Some("p".into()),
            supernodes: Some("singletons".into()),
            token: Some("t".into()),
        };
        assert_eq!(me.check(&me.header(3)).unwrap(), 3);
        let other_dag = Hello {
            dag: "b".into(),
            ..me.clone()
        };
        assert!(me.check(&other_dag.header(3)).is_err());
        let no_token = Hello {
            token: None,
            ..me.clone()
        };
        assert!(me.check(&no_token.header(3)).is_err());
        let other_costs = Hello {
            costs: None,
            ..me.clone()
        };
        assert!(me.check(&other_costs.header(3)).is_err());
    }
}
