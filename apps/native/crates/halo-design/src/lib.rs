//! Shared Native macOS Liquid Glass design tokens and AppKit drawing primitives
//! for Agent Halo's native UI crates.

pub mod motion;
pub mod tokens;

#[cfg(target_os = "macos")]
pub mod icons;
#[cfg(target_os = "macos")]
pub mod paint;
