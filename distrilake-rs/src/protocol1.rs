//! Protocol 1: Centralized Single FCFS (theory/protocol.md).
//!
//! * Worker: at most one request outstanding (n = 1); it requests its oldest ready module and
//!   sends the next request only once the previous one is resolved (refused, or granted and
//!   built).
//! * Manager: the first request for v gets the job (FCFS); every later request for v is
//!   explicitly refused.
//! * The builder returns b(v) to the manager, which pushes it to every other worker.

use std::collections::BTreeSet;

use anyhow::Result;

use crate::centralized::{manager, worker, Inputs};
use crate::config::Supernodes;
use crate::proto::Hello;

pub fn manager(
    listen: String,
    workers: usize,
    modules: BTreeSet<String>,
    events: String,
    hello: Hello,
    trace: Option<String>,
    supers: Supernodes,
) -> Result<()> {
    manager::run(manager::Config {
        listen,
        workers,
        modules,
        events,
        policy: manager::Policy::Fcfs,
        hello,
        supers,
        protocol: 1,
        trace,
    })
}

pub fn worker(inputs: Inputs) -> Result<()> {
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
            n: 1,
            costs: None,
            hello,
            protocol: 1,
            trace,
        },
        dag,
        ws,
    )
}
