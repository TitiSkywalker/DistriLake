//! Machinery shared by the centralized paradigms 1–3: one manager node, N worker nodes.
//!
//! The paradigms differ only in the manager's decision rule (`Policy`) and in the worker's
//! number of places `n` and whether requests carry a workload. Each paradigm's file
//! (`paradigm1.rs`, `paradigm2.rs`, `paradigm3.rs`) states its rule and fixes these settings.

pub mod manager;
pub mod worker;
