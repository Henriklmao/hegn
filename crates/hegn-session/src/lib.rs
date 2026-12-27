//! Session transport, persistent logs and snapshot metadata.
//!
//! - [`relay`] — detached serial-console relay
//! - [`attach_bar`] — bottom status bar and sequence-safe output gate
//! - [`terminal`] — ANSI-aware scrollback buffer
//! - [`logs`] — private, persistent serial-console logs
//! - [`snapshot`] — on-disk snapshot metadata
//! - [`ssh`] — per-VM SSH identity and OpenSSH client wrapper

pub mod attach_bar;
pub mod logs;
pub mod relay;
pub mod snapshot;
pub mod ssh;
pub mod terminal;
