//! The P2P protocol and the trace merge, built on `dlake-net`'s primitives and `dlake-core`'s
//! inputs.

pub mod merge_trace;
pub mod p2p;

// the modules of the crate below refer to their inputs by these names
pub use dlake_core::{common, config, dag, trace, workspace};
pub use dlake_net::{comm, proto};
