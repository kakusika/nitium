//! IPC command/event protocol and Linux Unix-socket transport.

mod protocol;
#[cfg(target_os = "linux")]
mod transport;

pub(crate) use protocol::*;
#[cfg(target_os = "linux")]
pub(crate) use transport::*;
