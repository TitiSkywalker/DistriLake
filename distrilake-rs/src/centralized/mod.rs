//! Machinery shared by the centralized paradigms 1–3: one manager node, N worker nodes.
//!
//! The paradigms differ only in the manager's decision rule (`Policy`) and in the worker's
//! number of places `n` and whether requests carry a workload. Each paradigm's file
//! (`paradigm1.rs`, `paradigm2.rs`, `paradigm3.rs`) states its rule and fixes these settings.

pub mod manager;
pub mod worker;

use crate::dag::Dag;
use crate::proto::Hello;
use crate::workspace::Workspace;

/// What every worker of paradigms 1-3 needs besides its paradigm settings (`n`, costs).
pub struct Inputs {
    pub manager: String,
    pub node: usize,
    pub events: Option<String>,
    pub dag: Dag,
    pub ws: Workspace,
    pub hello: Hello,
    pub trace: Option<String>,
}
