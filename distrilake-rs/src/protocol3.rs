//! Protocol 3: Centralized Weighted Scheduling (theory/protocol.md).
//!
//! * Worker: as in protocol 2 (running jobs + open requests < `n`); each request carries the
//!   worker's workload, the sum of w(v) over its running jobs.
//! * Manager: after the first request for v, wait at most `t` for other requests (decide earlier
//!   if every worker has requested v); assign v to the requester with the least workload (ties
//!   to the smaller index) and explicitly refuse the others; later requests for v are refused.
//! * The builder returns b(v) to the manager, which pushes it to every other worker.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::Result;

use crate::centralized::{manager, worker, Inputs};
use crate::config::Supernodes;
use crate::proto::Hello;

#[allow(clippy::too_many_arguments)]
pub fn manager(
    listen: String,
    workers: usize,
    modules: BTreeSet<String>,
    events: String,
    t: Duration,
    hello: Hello,
    trace: Option<String>,
    supers: Supernodes,
) -> Result<()> {
    manager::run(manager::Config {
        listen,
        workers,
        modules,
        events,
        policy: manager::Policy::Weighted(t),
        hello,
        supers,
        protocol: 3,
        trace,
    })
}

pub fn worker(inputs: Inputs, n: usize, costs: BTreeMap<String, u64>) -> Result<()> {
    let Inputs {
        manager,
        node,
        events,
        dag,
        ws,
        hello,
        trace,
    } = inputs;
    worker::run(
        worker::Config {
            manager,
            node,
            events,
            n,
            costs: Some(costs),
            hello,
            protocol: 3,
            trace,
        },
        dag,
        ws,
    )
}
