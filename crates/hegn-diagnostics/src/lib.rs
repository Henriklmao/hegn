//! Host diagnostics and measured resource usage.
//!
//! - [`doctor`] — shared host prerequisite checks for CLI and TUI
//! - [`benchmark`] — measured host cost and disk usage
//! - [`host_tools`] — read-only host tool version and package update cache

pub mod benchmark;
pub mod doctor;
pub mod host_tools;
