//! Local Focus tools. The shell owns storage, timing, and Pet presentation.

mod pomodoro;
mod stopwatch;

pub use pomodoro::*;
pub use stopwatch::*;

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

mod controller;
pub use controller::*;

mod persistence;
pub use persistence::*;

mod notification;
pub use notification::*;
