//! Cross-cutting constants shared by several domain crates.
//!
//! They live in `hegn-config` so lower crates can validate and compute with
//! them without depending on the domains that consume them.

/// virtio-fs tag of the profile share. Reserved in `share_tag_prefix`.
pub const PROFILE_SHARE_TAG: &str = "hegn-profile";

/// TAP devices created by `hegn network setup`.
pub const TAP_POOL: u8 = 16;
/// Number of control TAP slots. It mirrors [`TAP_POOL`] so a slot index is
/// stable across every network mode.
pub const CONTROL_TAP_POOL: u8 = TAP_POOL;

/// Default guest directory that holds one mount per exported project.
pub const DEFAULT_GUEST_PROJECTS_BASE: &str = "/projects";
