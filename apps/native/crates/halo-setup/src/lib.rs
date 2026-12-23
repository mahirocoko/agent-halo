//! The native Setup view and its typed boundary with the desktop runtime.

mod settings;
mod status;

pub use halo_pet::{BodyState, Loadout, Motion, MotionMap, PartCategory, PetIdentity, PetSize};
pub use halo_store::{ImportReport, LegacyImport, LegacyNativeFiles, NativeFileIssue, Store};
pub use settings::*;
pub use status::*;

#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
pub use native::SetupView;
