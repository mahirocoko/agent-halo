//! Local protocol-v2 bridge, hook transport, and child ownership.
mod config;
pub mod hooks;
mod privacy;
mod process;
mod scope;
mod server;
mod supervisor;
mod transport;

pub use config::{BridgeConfig, DEFAULT_PORT, HOST};
pub use server::Bridge;
pub use supervisor::BridgeSupervisor;
pub use transport::{BridgeProbe, probe};
