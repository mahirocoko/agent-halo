//! Embeddable AppKit boards for Agent Halo's local system data.
//!
//! Keep one controller per shell. Mount the view from `view(panel)` in the
//! shell's content area, call `layout` with its frame, and call `set_active`
//! when the visible board changes. The controller keeps the panel state across
//! view detaches. Runtime and Services poll their selected boards. The production
//! constructor also enables periodic Usage refresh across the life of the shell.
//! Persist preference and cache events at the app layer.
#![cfg(target_os = "macos")]

mod backend;
mod cache;
mod controller;
mod model;
mod monitor;
mod native;
mod usage_view;

pub use backend::{NativeBackend, SystemBackend};
pub use cache::encode_usage_cache;
pub use controller::{PanelEvent, SystemPanels};
pub use halo_system::{local_services, runtime_usage, usage};
pub use model::{
    AgentHost, Panel, PanelPreferences, QuotaMode, ResetMode, SessionTarget, TimeFormat,
    USAGE_PROVIDERS, UsageRefresh, UsageSettings,
};
