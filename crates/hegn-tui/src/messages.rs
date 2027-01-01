//! Worker messages sent from the background threads back to the event loop.
//!
//! The TUI never blocks on long-running host work. Each job in [`super::jobs`]
//! owns one channel sender and reports progress by sending these messages, which
//! [`super::event_loop`] drains once per iteration.

use hegn_agent::provision::ProvisionProgress;
use hegn_config::Harness;
use hegn_diagnostics::doctor::DoctorReport;
use hegn_project as project;
use hegn_tui_app::app::ToastLevel;
use hegn_vm::console::TerminalConsole;

use std::path::PathBuf;

pub(super) enum ScanMessage {
    Projects(Vec<project::Project>),
    Started {
        console: Box<dyn TerminalConsole>,
        branch: Option<Result<String, String>>,
        harness: Option<Harness>,
        /// True when this action booted the VM instead of only attaching.
        started: bool,
    },
    StartFailed(String),
    /// The VM is running and SSH accepts connections; open the external
    /// session from the event loop.
    SshReady {
        vm: String,
        project: Option<PathBuf>,
        request: u64,
    },
    SshFailed {
        vm: String,
        error: String,
        request: u64,
    },
    VmsChanged {
        note: String,
        level: ToastLevel,
    },
    /// A project was assigned to `vm`; its change needs `hegn vm apply`.
    ProjectAssigned {
        vm: String,
        note: String,
        /// True when the VM had no projects before this assignment.
        first: bool,
    },
    /// `hegn vm apply` finished and `vm` is running the current config.
    VmApplied {
        vm: String,
        note: String,
    },
    /// `hegn vm apply` failed. When `restarted` is true the VM is already
    /// running the new config and only the post-boot readiness check failed.
    VmApplyFailed {
        vm: String,
        error: String,
        restarted: bool,
    },
    /// `vm` stopped; any first-boot provisioning progress is stale now.
    VmStopped {
        vm: String,
        note: String,
    },
    /// Stopping `vm` failed; a pending quit is cancelled so the TUI stays open.
    VmStopFailed {
        vm: String,
        error: String,
    },
    Doctor {
        report: DoctorReport,
        note: Option<String>,
    },
    /// A background clone finished and its repository scan is ready.
    CloneReady {
        path: std::path::PathBuf,
        report: project::RepoReport,
    },
    CloneFailed(String),
    /// A snapshot restore finished; the reattached serial console follows.
    SnapshotRestored {
        console: Box<dyn TerminalConsole>,
        snapshot: String,
    },
    SnapshotRestoreFailed(String),
    /// Byte progress for an in-flight image download.
    DownloadProgress(hegn_images::DownloadProgress),
    /// Live first-boot harness provisioning progress.
    Provision(ProvisionProgress),
    ProvisionReady,
    ProvisionFailed(String),
    /// A tracked background worker finished (or failed to start).
    JobFinished(u64),
    /// A manual update check for `vm` finished (or failed to start).
    UpdateCheckFinished {
        vm: String,
        result: Result<hegn_vm::manager::update::UpdateCheckOutcome, String>,
    },
    /// An update apply run for `vm` finished (or failed to start).
    UpdateApplyFinished {
        vm: String,
        result: Result<hegn_vm::manager::update::ApplyOutcome, String>,
    },
    /// Live progress line from a running update check or apply.
    UpdateProgress {
        vm: String,
        line: String,
    },
    /// A shell dotfile upload for `vm` finished (or failed to start).
    ShellDotfileFinished {
        vm: String,
        result: Result<String, String>,
    },
    /// The SSHFS mount is ready; the event loop opens the configured file manager.
    FileManagerReady {
        vm: String,
        mountpoint: PathBuf,
        target_path: PathBuf,
    },
    FileManagerFailed {
        vm: String,
        error: String,
    },
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use hegn_agent::provision::ProvisionPlan;
    use std::path::{Path, PathBuf};

    struct FakeConsole {
        project: PathBuf,
    }

    impl TerminalConsole for FakeConsole {
        fn send(&mut self, _bytes: &[u8]) -> anyhow::Result<()> {
            Ok(())
        }

        fn drain(&mut self) -> Vec<Vec<u8>> {
            Vec::new()
        }

        fn is_exited(&mut self) -> bool {
            false
        }

        fn project(&self) -> &Path {
            &self.project
        }

        fn label(&self) -> &str {
            "fake · serial"
        }

        fn vm_name(&self) -> &str {
            "fake"
        }
    }

    #[test]
    fn every_scan_message_variant_can_be_constructed() {
        let plan = ProvisionPlan::new(Some(Harness::Opencode), &[]).unwrap();
        let messages = vec![
            ScanMessage::Projects(vec![project::Project {
                name: "demo".into(),
                path: PathBuf::from("/projects/demo"),
                git: project::GitSummary::default(),
                last_opened: None,
            }]),
            ScanMessage::Started {
                console: Box::new(FakeConsole {
                    project: PathBuf::from("/projects/demo"),
                }),
                branch: Some(Ok("hegn/session-1".into())),
                harness: Some(Harness::Opencode),
                started: true,
            },
            ScanMessage::StartFailed("missing kernel".into()),
            ScanMessage::VmsChanged {
                note: "VMs refreshed".into(),
                level: ToastLevel::Warn,
            },
            ScanMessage::ProjectAssigned {
                vm: "rust".into(),
                note: "assigned demo to VM rust".into(),
                first: false,
            },
            ScanMessage::VmApplied {
                vm: "rust".into(),
                note: "VM rust restarted with the current config".into(),
            },
            ScanMessage::VmStopped {
                vm: "rust".into(),
                note: "VM rust stopped".into(),
            },
            ScanMessage::VmStopFailed {
                vm: "rust".into(),
                error: "snapshot failed".into(),
            },
            ScanMessage::Error("unreadable state".into()),
            ScanMessage::Doctor {
                report: DoctorReport {
                    ok: true,
                    checks: Vec::new(),
                    assets: Vec::new(),
                    setup: hegn_diagnostics::doctor::SetupActions::default(),
                },
                note: Some("all checks passed".into()),
            },
            ScanMessage::DownloadProgress(hegn_images::DownloadProgress {
                asset: "kernel",
                received: 512,
                total: Some(1024),
            }),
            ScanMessage::Provision(ProvisionProgress::new(&plan)),
            ScanMessage::ProvisionReady,
            ScanMessage::ProvisionFailed("no network".into()),
            ScanMessage::CloneReady {
                path: PathBuf::from("/projects/demo"),
                report: project::RepoReport::default(),
            },
            ScanMessage::CloneFailed("git clone failed".into()),
            ScanMessage::SnapshotRestored {
                console: Box::new(FakeConsole {
                    project: PathBuf::from("/projects/demo"),
                }),
                snapshot: "before-upgrade".into(),
            },
            ScanMessage::SnapshotRestoreFailed("missing disk".into()),
            ScanMessage::Error("scan failed".into()),
            ScanMessage::SshReady {
                vm: "rust".into(),
                project: None,
                request: 1,
            },
            ScanMessage::SshFailed {
                vm: "rust".into(),
                error: "sshd did not start".into(),
                request: 1,
            },
            ScanMessage::VmApplyFailed {
                vm: "rust".into(),
                error: "harness setup failed".into(),
                restarted: true,
            },
            ScanMessage::JobFinished(1),
            ScanMessage::UpdateCheckFinished {
                vm: "rust".into(),
                result: Err("update check worker stopped unexpectedly".into()),
            },
            ScanMessage::UpdateApplyFinished {
                vm: "rust".into(),
                result: Err("update apply worker stopped unexpectedly".into()),
            },
            ScanMessage::UpdateProgress {
                vm: "rust".into(),
                line: "hegn-update: checking packages".into(),
            },
            ScanMessage::ShellDotfileFinished {
                vm: "rust".into(),
                result: Ok("/root/.bashrc (bash)".into()),
            },
            ScanMessage::FileManagerReady {
                vm: "rust".into(),
                mountpoint: PathBuf::from("/run/user/1000/hegn/mnt/rust"),
                target_path: PathBuf::from("/run/user/1000/hegn/mnt/rust/projects"),
            },
            ScanMessage::FileManagerFailed {
                vm: "rust".into(),
                error: "sshfs failed to mount".into(),
            },
        ];
        assert_eq!(messages.len(), 29);

        if let ScanMessage::Started {
            console,
            branch,
            harness,
            started,
        } = &messages[1]
        {
            assert_eq!(console.vm_name(), "fake");
            assert_eq!(console.label(), "fake · serial");
            assert!(matches!(branch, Some(Ok(name)) if name == "hegn/session-1"));
            assert_eq!(*harness, Some(Harness::Opencode));
            assert!(*started);
        } else {
            panic!("unexpected second message");
        }

        let variants = [
            matches!(&messages[0], ScanMessage::Projects(_)),
            matches!(&messages[1], ScanMessage::Started { .. }),
            matches!(&messages[2], ScanMessage::StartFailed(_)),
            matches!(&messages[3], ScanMessage::VmsChanged { .. }),
            matches!(&messages[4], ScanMessage::ProjectAssigned { .. }),
            matches!(&messages[5], ScanMessage::VmApplied { .. }),
            matches!(&messages[6], ScanMessage::VmStopped { .. }),
            matches!(&messages[7], ScanMessage::VmStopFailed { .. }),
            matches!(&messages[8], ScanMessage::Error(_)),
            matches!(&messages[9], ScanMessage::Doctor { .. }),
            matches!(&messages[10], ScanMessage::DownloadProgress(_)),
            matches!(&messages[11], ScanMessage::Provision(_)),
            matches!(&messages[12], ScanMessage::ProvisionReady),
            matches!(&messages[13], ScanMessage::ProvisionFailed(_)),
            matches!(&messages[14], ScanMessage::CloneReady { .. }),
            matches!(&messages[15], ScanMessage::CloneFailed(_)),
            matches!(&messages[16], ScanMessage::SnapshotRestored { .. }),
            matches!(&messages[17], ScanMessage::SnapshotRestoreFailed(_)),
            matches!(&messages[18], ScanMessage::Error(_)),
            matches!(&messages[19], ScanMessage::SshReady { .. }),
            matches!(&messages[20], ScanMessage::SshFailed { .. }),
            matches!(&messages[21], ScanMessage::VmApplyFailed { .. }),
            matches!(&messages[22], ScanMessage::JobFinished(1)),
            matches!(&messages[23], ScanMessage::UpdateCheckFinished { .. }),
            matches!(&messages[24], ScanMessage::UpdateApplyFinished { .. }),
            matches!(&messages[25], ScanMessage::UpdateProgress { .. }),
            matches!(&messages[26], ScanMessage::ShellDotfileFinished { .. }),
            matches!(&messages[27], ScanMessage::FileManagerReady { .. }),
            matches!(&messages[28], ScanMessage::FileManagerFailed { .. }),
        ];
        assert!(variants.iter().all(|matched| *matched));
    }
}
