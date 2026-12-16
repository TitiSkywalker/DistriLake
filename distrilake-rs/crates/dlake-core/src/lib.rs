//! The project side of DistriLake: the Lean workspace and its DAG, w(v), the `.dlake` input,
//! the node configuration, run traces, and the readiness helper.

pub mod cache;
pub mod common;
pub mod config;
pub mod costs;
pub mod dag;
pub mod dlake;
pub mod lean_imports;
pub mod trace;
pub mod workspace;
