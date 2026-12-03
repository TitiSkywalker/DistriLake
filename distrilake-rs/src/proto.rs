//! Wire protocol between the manager and the workers: one TCP connection per worker,
//! messages are a JSON header frame, optionally followed by one bundle frame.
//!
//!   worker  -> manager  {"op":"hello","node":n}              once, on connect
//!   worker  -> manager  {"op":"request","m":v}               worker holds every bundle v imports
//!                                                            (at most one request outstanding)
//!   manager -> worker   {"op":"build","m":v}                 FCFS: this worker was first
//!   manager -> worker   {"op":"refuse","m":v}                v is already assigned to another worker
//!   worker  -> manager  {"op":"done","m":v,"rc","instr_u","instr_k","seconds"} + b(v)   (instr_* null unless --measure)
//!   manager -> worker   {"op":"bundle","m":v} + b(v)         pushed to every other worker
//!   manager -> worker   {"op":"finish"}                      every module is built
//!
//! A bundle is a sequence of [u32 name length][name][u64 data length][data] entries. Names are
//! paths relative to the build directory (e.g. "lib/lean/A/B.olean", "ir/A/B.c"), so every
//! node installs them under its own workspace.

use std::io::{self, Read, Write};
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde_json::Value;

pub fn write_frame(w: &mut impl Write, data: &[u8]) -> io::Result<()> {
    w.write_all(&(data.len() as u64).to_le_bytes())?;
    w.write_all(data)
}

pub fn read_frame(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 8];
    r.read_exact(&mut len)?;
    let mut buf = vec![0u8; u64::from_le_bytes(len) as usize];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

pub fn send(w: &mut impl Write, header: &Value, bundle: Option<&[u8]>) -> io::Result<()> {
    write_frame(w, &serde_json::to_vec(header).expect("json"))?;
    if let Some(b) = bundle {
        write_frame(w, b)?;
    }
    w.flush()
}

pub fn recv_header(r: &mut impl Read) -> Result<Value> {
    Ok(serde_json::from_slice(&read_frame(r)?)?)
}

/// Pack the given files (absolute paths) under names relative to `root`.
pub fn bundle(root: &Path, files: &[std::path::PathBuf]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for f in files {
        let name = f.strip_prefix(root).with_context(|| format!("{} not under {}", f.display(), root.display()))?;
        let name = name.to_str().context("non-utf8 path")?;
        let data = std::fs::read(f).with_context(|| format!("reading {}", f.display()))?;
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(&data);
    }
    Ok(out)
}

/// Install a bundle under `root` (each file written to a temp name, then renamed).
pub fn unbundle(root: &Path, mut b: &[u8]) -> Result<()> {
    while !b.is_empty() {
        if b.len() < 4 {
            bail!("truncated bundle");
        }
        let n = u32::from_le_bytes(b[..4].try_into()?) as usize;
        let name = std::str::from_utf8(&b[4..4 + n])?;
        b = &b[4 + n..];
        let d = u64::from_le_bytes(b[..8].try_into()?) as usize;
        let data = &b[8..8 + d];
        b = &b[8 + d..];
        if name.split('/').any(|c| c == ".." || c.is_empty()) {
            bail!("unsafe bundle entry {name:?}");
        }
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap())?;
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
        let files = vec![src.join("lib/lean/A/B.olean"), src.join("lib/lean/A/B.ilean")];
        let b = bundle(&src, &files).unwrap();
        unbundle(&dst, &b).unwrap();
        assert_eq!(std::fs::read(dst.join("lib/lean/A/B.olean")).unwrap(), b"olean");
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
}
