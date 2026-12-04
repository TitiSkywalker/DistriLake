//! The messages of protocols 1-3 as typed values.
//!
//! `op` is the serde tag and the field names are the ones `proto.rs` documents, so the JSON on
//! the wire is unchanged (`{"op":"build","m":"A.B"}`). Unknown fields are ignored, and every
//! field the old `Value` readers defaulted keeps that default, so a message that used to be
//! accepted is still accepted.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CentralMsg {
    /// worker -> manager: the worker holds every bundle `m` imports. `workload` is protocol 3's
    /// sum(w) over the worker's running jobs; it is omitted when the protocol does not weigh.
    Request {
        m: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workload: Option<u64>,
    },
    /// worker -> manager: `m` is built; a bundle frame follows the header.
    Done {
        m: String,
        #[serde(default = "failed")]
        rc: i64,
        #[serde(default)]
        seconds: f64,
        #[serde(default)]
        log: String,
    },
    /// manager -> worker: `m` is assigned to this worker.
    Build { m: String },
    /// manager -> worker: `m` is assigned to another worker.
    Refuse { m: String },
    /// manager -> worker: a bundle frame follows the header.
    Bundle { m: String },
    /// manager -> worker: b(m) is on a disk this node shares.
    Ready { m: String },
    /// manager -> worker: the run is over.
    Finish {
        #[serde(default)]
        ok: bool,
    },
}

/// A `done` header without `rc` used to read as failure (the old `unwrap_or(1)`).
fn failed() -> i64 {
    1
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_wire_shape_is_unchanged() {
        assert_eq!(
            serde_json::to_value(CentralMsg::Build { m: "A.B".into() }).unwrap(),
            json!({"op": "build", "m": "A.B"})
        );
        assert_eq!(
            serde_json::to_value(CentralMsg::Refuse { m: "A.B".into() }).unwrap(),
            json!({"op": "refuse", "m": "A.B"})
        );
        assert_eq!(
            serde_json::to_value(CentralMsg::Bundle { m: "A.B".into() }).unwrap(),
            json!({"op": "bundle", "m": "A.B"})
        );
        assert_eq!(
            serde_json::to_value(CentralMsg::Ready { m: "A.B".into() }).unwrap(),
            json!({"op": "ready", "m": "A.B"})
        );
        assert_eq!(
            serde_json::to_value(CentralMsg::Finish { ok: true }).unwrap(),
            json!({"op": "finish", "ok": true})
        );
        // an unweighted request omits the field, as json! did
        assert_eq!(
            serde_json::to_value(CentralMsg::Request {
                m: "A.B".into(),
                workload: None
            })
            .unwrap(),
            json!({"op": "request", "m": "A.B"})
        );
        assert_eq!(
            serde_json::to_value(CentralMsg::Request {
                m: "A.B".into(),
                workload: Some(7)
            })
            .unwrap(),
            json!({"op": "request", "m": "A.B", "workload": 7})
        );
    }

    #[test]
    fn done_defaults_match_the_old_reader() {
        let v: CentralMsg = serde_json::from_value(json!({"op": "done", "m": "A"})).unwrap();
        assert_eq!(
            v,
            CentralMsg::Done {
                m: "A".into(),
                rc: 1,
                seconds: 0.0,
                log: String::new()
            }
        );
        let v: CentralMsg = serde_json::from_value(
            json!({"op": "done", "m": "A", "rc": 0, "seconds": 1.5, "log": "l"}),
        )
        .unwrap();
        assert_eq!(
            v,
            CentralMsg::Done {
                m: "A".into(),
                rc: 0,
                seconds: 1.5,
                log: "l".into()
            }
        );
    }

    #[test]
    fn unknown_ops_and_missing_modules_are_errors() {
        assert!(serde_json::from_value::<CentralMsg>(json!({"op": "vote", "m": "A"})).is_err());
        assert!(serde_json::from_value::<CentralMsg>(json!({"op": "build"})).is_err());
    }
}
