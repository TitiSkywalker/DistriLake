//! Paradigm 2: Centralized Multiple FCFS (theory/formalization.md).
//!
//! * Worker: compiles up to `n` modules at a time; it sends a request only while its running
//!   jobs plus its open (unresolved) requests number fewer than `n`.
//! * Manager: as in paradigm 1, FCFS with explicit refusal of later requests for the same module.
//! * The builder returns b(v) to the manager, which pushes it to every other worker.

use std::collections::BTreeSet;

use anyhow::Result;

use crate::centralized::{manager, worker, Inputs};
use crate::proto::Hello;

pub fn manager(
    listen: String,
    workers: usize,
    modules: BTreeSet<String>,
    events: String,
    hello: Hello,
) -> Result<()> {
    manager::run(manager::Config {
        listen,
        workers,
        modules,
        events,
        policy: manager::Policy::Fcfs,
        hello,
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
    } = inputs;
    worker::run(
        worker::Config {
            manager,
            node,
            events,
            n,
            costs: None,
            hello,
        },
        dag,
        ws,
    )
}
