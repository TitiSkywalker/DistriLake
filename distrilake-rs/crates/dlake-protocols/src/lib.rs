//! Protocols 1-4 and the trace merge, built on `dlake-net`'s primitives and `dlake-core`'s
//! inputs.

pub mod centralized;
pub mod merge_trace;
pub mod protocol1;
pub mod protocol2;
pub mod protocol3;
pub mod protocol4;

// the modules of the crate below refer to their inputs by these names
pub use dlake_core::{common, config, dag, trace, workspace};
pub use dlake_net::{comm, proto};
