//! Paradigm 3: Centralized Weighted Scheduling (theory/formalization.md).
//!
//! * Worker: as in paradigm 2 (running jobs + open requests < `n`); each request carries the
//!   worker's workload, the sum of w(v) over its running jobs.
//! * Manager: after the first request for v, wait at most `t` for other requests (decide earlier
//!   if every worker has requested v); assign v to the requester with the least workload (ties
//!   to the smaller index) and explicitly refuse the others; later requests for v are refused.
//! * The builder returns b(v) to the manager, which pushes it to every other worker.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::Result;

use crate::centralized::{manager, worker};
use crate::dag::Dag;
use crate::workspace::Workspace;

pub fn manager(listen: String, workers: usize, modules: usize, events: String, t: Duration) -> Result<()> {
    manager::run(manager::Config { listen, workers, modules, events, policy: manager::Policy::Weighted(t) })
}

pub fn worker(
    manager: String,
    node: usize,
    n: usize,
    costs: BTreeMap<String, u64>,
    events: Option<String>,
    dag: Dag,
    ws: Workspace,
) -> Result<()> {
    worker::run(worker::Config { manager, node, events, n, costs: Some(costs) }, dag, ws)
}
