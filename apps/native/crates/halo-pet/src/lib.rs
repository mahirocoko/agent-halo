//! Projection-only Pet state and native sprite rendering.
//!
//! The app shell owns one [Companion], its monotonic clock, preferences, and
//! the panel. A natural completion supplies its existing completion ID to
//! [Summon]; the shell can call [Companion::can_show] before claiming the
//! notification handoff and [Companion::withdraw] if showing the panel fails.
//! [Snapshot::presence] stays truthful while the sprite can show a temporary
//! Done reaction or play a user-selected motion family.
//!
//! On macOS, install `PetView` as the panel's content view, size the panel with
//! [Surface::size], and feed the view snapshots on the shell's existing tick.
//! Handle a `PetViewEvent::Intent` with [Companion::dispatch], then refresh its
//! snapshot and drain [Companion::take_action]. Pass the exact typed token to
//! the capture owner on a [MovementChange::Start] and stop it on
//! [MovementChange::Stop]. While the [Surface::Movement] surface is active, the
//! shell supplies the movement content and reports the outcome with
//! [Companion::finish_movement]. The shell must revalidate a queued Pomodoro
//! action against its authoritative completion ID and phase before acting.
//!
//! A Focus Move exact-exercise click can present a manual summon with
//! `requested_exercise` and immediately dispatch [Intent::StartRequestedExercise]
//! with the new summon token. Showing a summon or a chooser alone never
//! starts capture.
mod sprite;
pub use sprite::*;
mod companion;
pub use companion::*;

#[cfg(target_os = "macos")]
mod renderer;
#[cfg(target_os = "macos")]
pub use renderer::{AssetError, SpriteRenderer};
#[cfg(target_os = "macos")]
mod view;
#[cfg(target_os = "macos")]
pub use view::{PetView, PetViewEvent};
