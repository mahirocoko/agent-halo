//! Native AppKit view for the three Focus tools. The host owns the controller,
//! clock, persistence, notifications, and companion window.

use halo_focus::FocusAction;

/// Legacy storage key for the Pomodoro, Stopwatch, and Move width ratios.
pub const FOCUS_LAYOUT_STORAGE_KEY: &str = "agent-halo.focus-layout.v1";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MovementExercise {
    Squat,
    OverheadReach,
}

/// Launcher state reported by the shell after handling a companion request.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum MoveState {
    #[default]
    Unavailable,
    Ready,
    OpeningCompanion,
    OpeningExercise(MovementExercise),
    Opened,
    Failed(String),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum FocusIntent {
    Timer(FocusAction),
    ShowCompanion,
    StartMovement(MovementExercise),
}

#[cfg(target_os = "macos")]
mod chrome;
#[cfg(target_os = "macos")]
mod divider;
#[cfg(target_os = "macos")]
mod native;
#[cfg(target_os = "macos")]
mod pomodoro;
#[cfg(target_os = "macos")]
mod stopwatch;
#[cfg(target_os = "macos")]
mod view;

#[cfg(target_os = "macos")]
pub use view::FocusView;
