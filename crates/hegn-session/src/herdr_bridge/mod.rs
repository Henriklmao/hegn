//! Host-side Herdr agent sideband bridge for interactive SSH sessions.
//!
//! - [`protocol`] — streaming OSC filter and strict message schema

pub mod protocol;

pub use protocol::{
    AgentState, BridgeMessage, KnownHerdrAgent, MAX_SEQUENCE_BYTES, OSC_PREFIX, OscFilter,
};
