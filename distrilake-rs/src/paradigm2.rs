//! Paradigm 2: Centralized Multiple FCFS (theory/formalization.md).
//!
//! * Worker: compiles up to `n` modules at a time; it sends a request only while its running
//!   jobs plus its open (unresolved) requests number fewer than `n`.
//! * Manager: as in paradigm 1, FCFS with explicit refusal of later requests for the same module.
//! * The builder returns b(v) to the manager, which pushes it to every other worker.

use anyhow::Result;

use crate::centralized::{manager, worker};
use crate::dag::Dag;
use crate::workspace::Workspace;

pub fn manager(listen: String, workers: usize, modules: usize, events: String) -> Result<()> {
    manager::run(manager::Config { listen, workers, modules, events, policy: manager::Policy::Fcfs })
}

pub fn worker(manager: String, node: usize, n: usize, events: Option<String>, dag: Dag, ws: Workspace) -> Result<()> {
    worker::run(worker::Config { manager, node, events, n, costs: None }, dag, ws)
}
