//! DistriLake wire protocol: length-prefixed frames over one TCP connection per request.
//!
//! A request is a JSON header frame, optionally followed by one blob frame:
//!   wrapper -> coordinator  {"op":"want","m","node"}                     ask for a module
//!   coordinator -> wrapper  {"op":"build"}                               you compile it
//!                           {"op":"fetch"} + blob                        here is its bundle
//!   wrapper -> coordinator  {"op":"put","m","node","s","iu","ik"} + blob  upload after build
//!   coordinator -> wrapper  {"op":"ok"}
//!   any -> coordinator      {"op":"stats"}  ->  {"claimed","done","wanted"}
//!
//! A bundle (blob) is a sequence of entries [u32 name len][name][u64 data len][data];
//! names are lean output flags ("-o", "-o.private", "-i", "-c", ...), plus "@stdout",
//! "@stderr" and "@meta" (JSON); each node installs them at its own paths.

use std::io::{self, Read, Write};

use anyhow::{bail, Result};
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

pub fn write_json(w: &mut impl Write, v: &Value) -> io::Result<()> {
    write_frame(w, &serde_json::to_vec(v).expect("json"))
}

pub fn read_json(r: &mut impl Read) -> Result<Value> {
    Ok(serde_json::from_slice(&read_frame(r)?)?)
}

pub fn bundle(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(entries.iter().map(|(n, d)| 12 + n.len() + d.len()).sum());
    for (name, data) in entries {
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&(data.len() as u64).to_le_bytes());
        out.extend_from_slice(data);
    }
    out
}

pub fn unbundle(mut b: &[u8]) -> Result<Vec<(String, &[u8])>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        if b.len() < 4 {
            bail!("truncated bundle");
        }
        let n = u32::from_le_bytes(b[..4].try_into()?) as usize;
        let name = String::from_utf8(b[4..4 + n].to_vec())?;
        b = &b[4 + n..];
        let d = u64::from_le_bytes(b[..8].try_into()?) as usize;
        out.push((name, &b[8..8 + d]));
        b = &b[8 + d..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_round_trip() {
        let e = vec![("/a/b.olean".to_string(), vec![1, 2, 3]), ("@stdout".into(), vec![])];
        let b = bundle(&e);
        let u = unbundle(&b).unwrap();
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].0, "/a/b.olean");
        assert_eq!(u[0].1, &[1, 2, 3]);
        assert_eq!(u[1].1.len(), 0);
    }

    #[test]
    fn frame_round_trip() {
        let mut buf = Vec::new();
        write_json(&mut buf, &serde_json::json!({"op": "want", "m": "A.B"})).unwrap();
        write_frame(&mut buf, b"blob").unwrap();
        let mut r = &buf[..];
        assert_eq!(read_json(&mut r).unwrap()["m"], "A.B");
        assert_eq!(read_frame(&mut r).unwrap(), b"blob");
    }
}
