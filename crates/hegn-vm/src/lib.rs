//! Cloud Hypervisor virtual-machine domain.
//!
//! Everything that knows about VMM processes, disk images, virtio-fs exports
//! and per-VM state lives here.
//!
//! - [`hypervisor`] — typed Cloud Hypervisor REST client
//! - [`virtiofs`] — hardened `virtiofsd` process construction
//! - [`console`] — serial-console transport and attach loop
//! - [`registry`] — VM summaries, resolution and project-to-VM selection
//! - [`manager`] — VM lifecycle, indexed multi-project shares and session records
//!
//! Image pins, downloads and rootfs growth live in `hegn-images`; NoCloud seed
//! generation lives in `hegn-cloud-init`; `vm.toml` lives in `hegn-config::vm`.

pub mod console;
pub mod file_manager;
pub mod hypervisor;
pub mod manager;
pub mod registry;
pub mod virtiofs;

pub use manager::{
    BootPlan, SessionRecord, VmManager, VmPaths, VmReport, acquire_network_lease, process_alive,
    process_matches, vm_is_running,
};
pub use registry::{DeleteOutcome, VmRegistry, VmSummary, same_project};
