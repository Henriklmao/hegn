//! Session transport, persistent logs and snapshot metadata.
//!
//! - [`relay`] — detached serial-console relay
//! - [`attach_bar`] — bottom status bar and sequence-safe output gate
//! - [`terminal`] — ANSI-aware scrollback buffer
//! - [`logs`] — private, persistent serial-console logs
//! - [`snapshot`] — on-disk snapshot metadata
//! - [`ssh`] — per-VM SSH identity and OpenSSH client wrapper
//! - [`herdr_bridge`] — host-side Herdr agent sideband bridge for `hegn attach`
//! - [`shell`] — shell-neutral guest command helpers

pub mod attach_bar;
pub mod herdr_bridge;
pub mod logs;
pub mod relay;
pub mod shell;
pub mod snapshot;
pub mod ssh;
pub mod terminal;

#[cfg(test)]
mod test_support;
