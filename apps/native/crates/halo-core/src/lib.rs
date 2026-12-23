//! Agent Halo's bridge protocol and clock-independent presence model.

pub mod bridge;
pub mod liveness;
pub mod presence;
pub mod protocol;
pub mod sessions;
pub mod store;

pub use bridge::{BridgeClient, BridgeOptions, BridgeUpdate};
pub use store::{PresenceProjection, PresenceStore};
