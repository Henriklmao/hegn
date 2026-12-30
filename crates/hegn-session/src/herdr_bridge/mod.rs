//! Host-side Herdr agent sideband bridge for interactive SSH sessions.
//!
//! - [`protocol`] — streaming OSC filter and strict message schema
//! - [`reporter`] — asynchronous `herdr pane report-agent` / `release-agent`
//!   worker

pub mod protocol;
pub mod reporter;

pub use protocol::{
    AgentState, BridgeMessage, KnownHerdrAgent, MAX_SEQUENCE_BYTES, OSC_PREFIX, OscFilter,
};
pub use reporter::{HerdrPaneContext, HerdrReporter, herdr_pane_context};
