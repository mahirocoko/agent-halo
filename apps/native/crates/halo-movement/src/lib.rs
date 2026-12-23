//! Native Movement Break tracking and macOS camera ownership.

mod tracker;

pub use tracker::{Exercise, Landmark, Pose, Tracker, TrackerEvent, TrackerUpdate};

#[cfg(target_os = "macos")]
mod controller;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use controller::{AttemptId, CameraError, CameraStatus, MovementSnapshot};
#[cfg(target_os = "macos")]
pub use macos::{MovementCamera, PreviewRect};
