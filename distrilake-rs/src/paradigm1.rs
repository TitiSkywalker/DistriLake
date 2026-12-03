//! Paradigm 1: Centralized Single FCFS (theory/formalization.md).
//!
//! * Worker: at most one request outstanding (n = 1); it requests its oldest ready module and
//!   sends the next request only once the previous one is resolved (refused, or granted and
//!   built).
//! * Manager: the first request for v gets the job (FCFS); every later request for v is
//!   explicitly refused.
//! * The builder returns b(v) to the manager, which pushes it to every other worker.

use anyhow::Result;

use crate::centralized::{manager, worker};
use crate::dag::Dag;
use crate::workspace::Workspace;

pub fn manager(listen: String, workers: usize, modules: usize, events: String) -> Result<()> {
    manager::run(manager::Config { listen, workers, modules, events, policy: manager::Policy::Fcfs })
}

pub fn worker(manager: String, node: usize, events: Option<String>, dag: Dag, ws: Workspace) -> Result<()> {
    worker::run(worker::Config { manager, node, events, n: 1, costs: None }, dag, ws)
}
