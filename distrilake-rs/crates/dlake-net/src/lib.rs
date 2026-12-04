//! Wire format (`proto`) and the transport primitives (`comm`) every protocol builds on.

pub mod comm;
pub mod proto;

// `comm` timestamps the messages it sends on the same clock the traces use.
pub use dlake_core::trace;
