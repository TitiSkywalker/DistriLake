//! Protocol 2: Centralized Multiple FCFS (theory/protocol.md).
//!
//! * Worker: compiles up to `n` modules at a time; it sends a request only while its running
//!   jobs plus its open (unresolved) requests number fewer than `n`.
//! * Manager: as in protocol 1, FCFS with explicit refusal of later requests for the same module.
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
        protocol: 2,
        trace,
    })
}

pub fn worker(inputs: Inputs, n: usize) -> Result<()> {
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
            costs: None,
            hello,
            protocol: 2,
            trace,
        },
        dag,
        ws,
    )
}
