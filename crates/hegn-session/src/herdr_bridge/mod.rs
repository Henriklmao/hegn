//! Host-side Herdr agent sideband bridge for interactive SSH sessions.
//!
//! - [`protocol`] — streaming OSC filter and strict message schema
//! - [`reporter`] — asynchronous `herdr pane report-agent` / `release-agent` /
//!   `report-metadata` worker
//! - [`pty_proxy`] — transparent local PTY wrapper for the `ssh` child

pub mod protocol;
pub mod pty_proxy;
pub mod reporter;

pub use protocol::{
    AgentState, BridgeMessage, KnownHerdrAgent, MAX_SEQUENCE_BYTES, OSC_PREFIX, OscFilter,
};
pub use pty_proxy::run_pty_proxy;
pub use reporter::{HerdrPaneContext, HerdrReporter, herdr_pane_context};
