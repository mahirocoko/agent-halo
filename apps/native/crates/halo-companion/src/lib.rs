//! Main-thread AppKit ownership for Focus, Pet and Movement Break.

#![cfg(target_os = "macos")]

mod camera;
mod coordinator;
mod panel;
mod storage;

pub use coordinator::{CompanionCoordinator, CompanionError};
pub use panel::CompanionDisplay;

#[cfg(feature = "smoke")]
#[doc(hidden)]
pub mod smoke;
