//! VM boot: preflight checks, one virtiofsd per member, and session recording.
//!
//! `start_inner` is written as a sequence of fallible steps with an explicit
//! rollback guard so a partial start never leaks a virtiofsd, a VMM or a
//! network lease.

use std::path::{Path, PathBuf};
use std::process::Child;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;

use crate::manager::autosave;
use crate::manager::idle;
use crate::manager::update_worker;
use crate::virtiofs::VirtiofsProcess;
use hegn_agent::profile::{self, ProfilePlan};
use hegn_agent::provision::ProvisionPlan;
use hegn_agent::update::UpdatePlan;
use hegn_cloud_init as cloud_init;
#[cfg(test)]
use hegn_config::vm::VmStore;
use hegn_config::vm::{SshUser, VmConfig};
use hegn_config::{Config, Harness, VIRTIOFSD_FALLBACKS};
use hegn_images::rootfs::prepare_rootfs;
use hegn_network as network;
use hegn_project::ProjectRegistry;
use hegn_session::logs::{DEFAULT_KEEP, LogStore};
use hegn_session::snapshot::{SnapshotMeta, SnapshotStore};
use hegn_session::ssh::SshIdentity;

use super::BootPlan;
use super::VmManager;
use super::args::{
    API_START_TIMEOUT, boot_args, spawn_cloud_hypervisor, spawn_virtiofsd_at, start_relay,
    wait_for_vm,
};
use super::cleanup::{cleanup_files, terminate_indexed_members};
use super::membership::MembershipManifest;
use super::paths::VmPaths;
use super::process::{hegn_binary, terminate_relay};
use super::session::{SessionRecord, VmReport};
use super::util::{append_event_log, endpoint_urls, write_private};

/// Resolve the guest SSH account and materialize the per-VM keypair.
///
/// The key is created once per VM under `<vms_dir>/<vm>/ssh/` and never leaves
/// the host; only the public half goes into the cloud-init seed. A corrupt
/// identity is repaired here because this runs on the boot path, before any
/// guest exists.
pub(super) fn prepare_guest_ssh(config: &Config, vm: &VmConfig) -> Result<(SshUser, String)> {
    let user = vm.effective_ssh_user(config.guest_credential_hardening)?;
    let identity = SshIdentity::new(&config.vms_dir, &vm.name);
    identity
        .ensure()
        .with_context(|| format!("failed to prepare the SSH identity for VM '{}'", vm.name))?;
    let public_key = identity
        .public_key()
        .with_context(|| format!("failed to read the SSH public key for VM '{}'", vm.name))?;
    Ok((user, public_key))
}

/// Result of a start attempt that also records whether it resumed a snapshot.
///
/// A restored guest already passed cloud-init and harness provisioning, so
/// callers waiting for SSH must not look for those markers in the new serial
/// log: they will never appear.
pub(super) struct StartOutcome {
    pub report: VmReport,
    pub resumed: bool,
}

/// How long `apply` and attach wait for a competing lifecycle operation (for
/// example `hegn vm apply`) to release the VM lock.
pub(super) const START_LOCK_TIMEOUT: Duration = Duration::from_secs(120);

/// How a start treats a lifecycle lock already held by another operation.
enum StartLock {
    /// Fail immediately with the lifecycle-lock error.
    FailFast,
    /// Wait for the competing operation; reuse its boot if it started the VM.
    Wait(Duration),
}

/// A validated boot plan resolved before taking the lifecycle lock.
pub(super) struct StartPreflight {
    pub(super) paths: VmPaths,
    plan: BootPlan,
    primary_path: PathBuf,
    vm_binary: PathBuf,
}

impl VmManager {
    /// Boot every exported project, Cloud Hypervisor and the console relay.
    ///
    /// Lifecycle errors are appended to `run/hegn.log` so a failed start can
    /// be diagnosed even when the guest never reached userspace.
    pub fn start(&self) -> Result<VmReport> {
        self.start_with_auto_resume(true)
            .map(|outcome| outcome.report)
    }

    /// Start for an attach that may race with another lifecycle operation.
    ///
    /// Waits for the competing operation's lifecycle lock instead of failing
    /// immediately. If that operation started the VM, the existing boot is
    /// reused so the attach proceeds as soon as SSH accepts connections.
    pub(super) fn start_for_attach(&self) -> Result<StartOutcome> {
        self.start_inner(true, StartLock::Wait(START_LOCK_TIMEOUT))
    }

    fn start_with_auto_resume(&self, auto_resume: bool) -> Result<StartOutcome> {
        self.start_inner(auto_resume, StartLock::FailFast)
    }

    fn start_inner(&self, auto_resume: bool, lock: StartLock) -> Result<StartOutcome> {
        let result = (|| {
            let preflight = self.start_preflight()?;
            let _lock = match lock {
                StartLock::FailFast => self.lock(&preflight.paths)?,
                StartLock::Wait(timeout) => {
                    let guard = self.lock_wait(&preflight.paths, timeout)?;
                    if self.is_running() {
                        return Ok(StartOutcome {
                            report: self.status()?,
                            resumed: true,
                        });
                    }
                    guard
                }
            };
            self.start_locked(auto_resume, preflight)
        })();
        self.log_start_result(result)
    }

    /// Record the lifecycle outcome in `run/hegn.log` and attach the log path
    /// to start errors.
    pub(super) fn log_start_result(&self, result: Result<StartOutcome>) -> Result<StartOutcome> {
        let paths = self.paths();
        // A preflight failure happens before the run directory is created.
        let _ = paths.ensure();
        let message = match &result {
            Ok(outcome) => format!(
                "started vm={} members={} harness={} vm_pid={}",
                outcome.report.vm,
                outcome.report.members,
                self.vm.harness.map(Harness::label).unwrap_or("none"),
                outcome.report.vm_pid.unwrap_or(0)
            ),
            Err(err) => format!(
                "start failed vm={} members={}: {err:#}",
                self.vm.name,
                self.membership()
                    .map(|manifest| manifest.members.len())
                    .unwrap_or(0)
            ),
        };
        append_event_log(&paths.event_log, &message);
        result.map_err(|err| anyhow::anyhow!("{err:#} (VM log: {})", paths.event_log.display()))
    }

    /// Validate VM assets, membership and binaries before taking the lifecycle
    /// lock. A missing asset therefore never leaves a stray process behind.
    pub(super) fn start_preflight(&self) -> Result<StartPreflight> {
        let paths = self.paths();
        // A missing VM is always a hard error: there is no host-process fallback.
        self.config.require_vm_assets()?;
        // The snapshot staging directory must exist before Cloud Hypervisor
        // starts: it is a Landlock rule, and Landlock rules are validated at
        // create time.
        self.config.ensure_dirs()?;
        SnapshotStore::new(&self.config.snapshots_dir).ensure_staging_for_vm(&self.vm.name)?;

        // Membership is resolved from the private registry, not `vm.toml`.
        let registry = ProjectRegistry::load(&self.config.state_dir)?;
        let plan = BootPlan::build(&self.config, &self.vm, &self.store, &registry, &paths)?;
        let primary_path = plan
            .members
            .iter()
            .find(|member| member.name == plan.primary)
            .map(|member| member.path.clone())
            .context("the boot plan lost its primary project")?;

        // Preflight every binary before spawning anything, so a typo in the
        // configuration cannot leave a stray virtiofsd (or a VM without a
        // console) behind.
        let vm_binary = self.config.resolved_cloud_hypervisor().with_context(|| {
            format!(
                "cloud-hypervisor binary {} was not found; hegn also accepts `{}`; run `hegn doctor`",
                self.config.cloud_hypervisor_bin.display(),
                hegn_config::CLOUD_HYPERVISOR_STATIC
            )
        })?;
        if self.config.resolved_virtiofsd().is_none() {
            bail!(
                "virtiofsd binary {} was not found on PATH or in {}; install virtiofsd or set \
                 `virtiofsd_bin` (run `hegn doctor`)",
                self.config.virtiofsd_bin.display(),
                VIRTIOFSD_FALLBACKS.join(", ")
            );
        }
        let _hegn = hegn_binary()?;
        Ok(StartPreflight {
            paths,
            plan,
            primary_path,
            vm_binary,
        })
    }

    /// Boot from a validated preflight; the caller holds the lifecycle lock.
    pub(super) fn start_locked(
        &self,
        auto_resume: bool,
        preflight: StartPreflight,
    ) -> Result<StartOutcome> {
        let StartPreflight {
            paths,
            plan,
            primary_path,
            vm_binary,
        } = preflight;
        if self.unreadable_session() {
            let archive =
                super::repair::repair_unreadable_session_locked(&self.config, &self.vm, &paths)?;
            if let Some(archive) = archive {
                append_event_log(
                    &paths.event_log,
                    &format!("archived unreadable session state to {}", archive.display()),
                );
            }
        }
        if self.is_running() {
            bail!(
                "VM '{}' is already running (use `hegn vm stop {}` first)",
                self.vm.name,
                self.vm.name
            );
        }
        // Fail fast on an invalid ssh_user/hardening combination and create or
        // repair the per-VM key before any child process is spawned. This runs
        // under the lifecycle lock, so two starts cannot race on the keypair.
        let (ssh_user, ssh_public_key) = prepare_guest_ssh(&self.config, &self.vm)?;
        // Save the primary the first time an empty VM gets a member: it is
        // recorded in the boot plan and the membership manifest.
        if plan.primary_changed {
            let mut vm = self.vm.clone();
            vm.primary = Some(plan.primary.clone());
            self.store.save(&vm)?;
        }
        // Clear stale sockets/pid files and any orphaned autosave worker before
        // restoring or booting. A live VM returned above via `is_running`.
        self.cleanup_stale();
        if self.config.network == hegn_config::NetworkMode::Off
            && self.config.cloud_init
            && (self.vm.harness.is_some() || self.vm.shell.package().is_some())
        {
            let what = match self.vm.harness {
                Some(harness) => format!("harness '{}'", harness.label()),
                None => format!("shell '{}'", self.vm.shell.label()),
            };
            bail!(
                "{what} needs the guarded network for its first-boot install; enable \
                 `network = \"guarded\"` or use a pre-provisioned rootfs with `cloud_init = false`"
            );
        }

        let other_vms = self.store.list()?;
        ensure_rootfs_unique_in(&self.config, &other_vms, &self.vm)?;
        let rootfs = prepare_rootfs(&self.config, &self.vm)?;
        ensure_no_running_export_in(&self.config, &other_vms, &plan)?;
        // Materialize the harness profile before the auto-resume decision: its
        // presence is part of the boot fingerprint, and a cold boot would use
        // the same plan. A bad profile must fail before any process spawns.
        let profile_plan = profile::prepare_for_start(&self.config, &self.vm)?;
        for warning in &profile_plan.warnings {
            append_event_log(&paths.event_log, &format!("profile: {warning}"));
        }

        // Build the runtime before any spawn so the auto-resume attempt and the
        // cold boot share one async runtime.
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(err) => {
                return Err(err).context("failed to build async runtime");
            }
        };
        // Try a matching automatic checkpoint first: this is what turns a
        // restart into a resume instead of a full cold boot. A checkpoint whose
        // device tree no longer matches is skipped with a logged reason, never
        // deleted, and the VM cold boots.
        if auto_resume && let Some(candidates) = auto_resume_candidates(&self.config, &self.vm) {
            match candidates {
                Ok(candidates) if !candidates.is_empty() => {
                    let current = match super::snapshot::current_boot(
                        &self.config,
                        &self.vm,
                        &plan,
                        profile_plan.share.is_some(),
                    ) {
                        Ok(current) => Some(current),
                        Err(err) => {
                            append_event_log(
                                &paths.event_log,
                                &format!(
                                    "warning: skipping auto-resume, cannot determine current \
                                     boot inputs: {err:#}"
                                ),
                            );
                            None
                        }
                    };
                    if let Some(current) = current {
                        let members = super::snapshot::current_membership(&plan);
                        match super::snapshot::select_auto_resume(candidates, &current, &members) {
                            super::snapshot::AutoResume::Resume(snapshot) => {
                                append_event_log(
                                    &paths.event_log,
                                    &format!("auto-resuming from snapshot {}", snapshot.name),
                                );
                                match runtime.block_on(
                                    self.restore_snapshot_locked(&snapshot, &profile_plan),
                                ) {
                                    Ok(()) => {
                                        append_event_log(
                                            &paths.event_log,
                                            &format!(
                                                "auto-resume from {} succeeded",
                                                snapshot.name
                                            ),
                                        );
                                        self.clear_suspended_marker(&paths);
                                        return Ok(StartOutcome {
                                            report: self.status()?,
                                            resumed: true,
                                        });
                                    }
                                    Err(err) => append_event_log(
                                        &paths.event_log,
                                        &format!(
                                            "auto-resume from {} failed, cold booting: {err:#}",
                                            snapshot.name
                                        ),
                                    ),
                                }
                            }
                            super::snapshot::AutoResume::ColdBoot(reasons) => {
                                for reason in reasons {
                                    append_event_log(
                                        &paths.event_log,
                                        &format!("auto-resume {reason}"),
                                    );
                                }
                                append_event_log(
                                    &paths.event_log,
                                    "auto-resume found no matching checkpoint; cold booting",
                                );
                            }
                        }
                    }
                }
                Ok(_) => {}
                Err(err) => append_event_log(
                    &paths.event_log,
                    &format!("warning: could not inspect automatic snapshots: {err:#}"),
                ),
            }
        }
        let provision = ProvisionPlan::for_vm(&self.config, &self.vm)?;
        let update = UpdatePlan::for_vm(&self.config, &self.vm)?;
        // Reserve the network slot before any process is spawned. `acquire`
        // also verifies that the host firewall marker is present in guarded
        // mode, so an unconfigured guard fails before virtiofsd or the VMM can
        // start. The control TAP is reserved in every mode.
        let network_lease = super::acquire_network_lease(&self.config, &self.vm)?;
        if let Err(err) = self.persist_network_index(network_lease.slot) {
            network::release(&self.config, &self.vm.name);
            return Err(err);
        }
        if let Err(err) = paths.ensure() {
            network::release(&self.config, &self.vm.name);
            return Err(err);
        }

        let started_at = Utc::now();
        let logs = LogStore::new(self.config.logs_dir());
        if let Err(err) = logs.prune(DEFAULT_KEEP) {
            append_event_log(
                &paths.event_log,
                &format!("warning: could not prune old serial logs: {err:#}"),
            );
        }
        let serial_log = match logs.create_session(&primary_path, started_at, std::process::id()) {
            Ok(path) => path,
            Err(err) => {
                network::release(&self.config, &self.vm.name);
                return Err(err);
            }
        };

        let mut rollback = BootRollback {
            manager: self,
            paths: &paths,
            members: Vec::new(),
            profile: None,
            vm: None,
            relay_pid: 0,
            armed: false,
        };

        // 1. One sandboxed virtiofsd per exported project, in plan order.
        for member in &plan.members {
            let mut process = match spawn_virtiofsd_at(
                &self.config,
                &member.path,
                &member.socket,
                member.read_only,
            ) {
                Ok(process) => process,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("failed to export project '{}'", member.name));
                }
            };
            if let Err(err) = write_private(&member.pid_file, process.pid().to_string()) {
                process.kill();
                return Err(err).context("failed to record the virtiofsd pid");
            }
            rollback.members.push(process);
        }

        // 1b. Optional second virtiofsd for the copied profile and skills.
        if let Some(share) = &profile_plan.share {
            let process = spawn_virtiofsd_at(
                &self.config,
                &share.bundle_dir,
                &paths.profile_socket,
                false,
            )?;
            if let Err(err) = write_private(&paths.profile_virtiofs_pid, process.pid().to_string())
            {
                let mut process = process;
                process.kill();
                return Err(err).context("failed to record the profile virtiofsd pid");
            }
            rollback.profile = Some(process);
        }
        let profile_virtiofs_pid = rollback
            .profile
            .as_ref()
            .map(VirtiofsProcess::pid)
            .unwrap_or(0);

        // 2. Optional NoCloud seed for the official cloud images. It contains
        // no secrets and only enables a serial login (root unless credential
        // hardening is enabled).
        if self.config.cloud_init {
            let primary_guest = plan
                .primary_guest_path()
                .context("the boot plan lost the primary guest path")?;
            let mounts = plan.mount_specs();
            let workspace = primary_path.to_string_lossy().into_owned();
            let identity = cloud_init::SeedIdentity {
                vm: &self.vm.name,
                project: &plan.primary,
                workspace: &workspace,
                ssh_user,
                ssh_public_key: &ssh_public_key,
            };
            let seed_generation = super::seed_generation::read(&self.config, &self.vm)?;
            let instance_id = cloud_init::instance_id_with_generation(
                &mounts,
                primary_guest,
                &provision,
                &update,
                profile_plan.share.as_ref(),
                Some(&network_lease),
                &self.config.local_endpoints,
                self.config.guest_credential_hardening,
                &identity,
                seed_generation,
            );
            cloud_init::write_seed(
                &paths.cloud_init,
                &mounts,
                primary_guest,
                &instance_id,
                &provision,
                &update,
                profile_plan.share.as_ref(),
                Some(&network_lease),
                &self.config.local_endpoints,
                self.config.guest_credential_hardening,
                &identity,
            )?;
        }

        // 3. Cloud Hypervisor. Children outlive this CLI call.
        let vm = spawn_cloud_hypervisor(
            &self.config,
            &self.vm,
            &plan,
            &paths,
            &rootfs,
            &vm_binary,
            Some(&network_lease),
            profile_plan
                .share
                .as_ref()
                .map(|_| paths.profile_socket.as_path()),
        )?;
        let vm_pid = vm.id();
        rollback.vm = Some(vm);

        // 4. The relay is Cloud Hypervisor's only serial client. Start it
        // before waiting for the API so the earliest boot output is captured.
        let relay_pid = {
            let Some(vm) = rollback.vm.as_mut() else {
                bail!("internal error: the VMM child disappeared immediately after spawn");
            };
            start_relay(&paths, &serial_log, vm)?
        };
        rollback.relay_pid = relay_pid;

        {
            let Some(vm) = rollback.vm.as_mut() else {
                bail!("internal error: the VMM child disappeared immediately after spawn");
            };
            runtime
                .block_on(wait_for_vm(&paths.api_socket, vm, API_START_TIMEOUT))
                .context("failed to boot Cloud Hypervisor")?;
        }

        let membership = MembershipManifest::from_plan(&plan);
        let record = SessionRecord {
            project: primary_path.clone(),
            workspace: primary_path,
            vm: self.vm.name.clone(),
            harness: self.vm.harness,
            started_at,
            vm_pid,
            vm_binary: Some(vm_binary.clone()),
            relay_pid,
            virtiofs_pids: rollback.members.iter().map(VirtiofsProcess::pid).collect(),
            profile_virtiofs_pid,
            boot_args: boot_args(&self.config.root_device),
            serial_log: Some(serial_log.clone()),
            membership: membership.members.clone(),
            guest_ip: Some(network_lease.control_guest_ip()),
            ssh_user: Some(ssh_user.as_str().to_string()),
            resumed: false,
        };
        let recorded = (|| -> Result<()> {
            membership.save(&paths.membership)?;
            write_private(&paths.vm_pid, vm_pid.to_string())?;
            write_private(&paths.relay_pid, relay_pid.to_string())?;
            write_private(&paths.session, serde_json::to_string_pretty(&record)?)?;
            Ok(())
        })();
        if let Err(err) = recorded {
            return Err(err).context("failed to record the VM session");
        }

        let report = VmReport {
            state: "running".into(),
            backend: "cloud-hypervisor".into(),
            vm: self.vm.name.clone(),
            primary: Some(plan.primary.clone()),
            members: plan.members.len(),
            project: Some(record.project.clone()),
            vcpus: self.vm.vcpus,
            memory_mib: self.vm.memory_mib,
            api_socket: paths.api_socket.clone(),
            serial_socket: paths.serial_socket.clone(),
            console_socket: paths.console_socket.clone(),
            virtiofs_running: true,
            virtiofs_pids: record.virtiofs_pids.clone(),
            profile_share: profile_plan
                .share
                .as_ref()
                .map(|share| share.bundle_dir.clone()),
            profile_virtiofs_pid: (profile_virtiofs_pid != 0).then_some(profile_virtiofs_pid),
            profile_virtiofs_running: profile_virtiofs_pid != 0,
            relay_running: true,
            vm_pid: Some(vm_pid),
            relay_pid: Some(relay_pid),
            started_at: Some(record.started_at),
            serial_log: Some(serial_log),
            local_endpoints: network_lease
                .data_lease()
                .map(|lease| endpoint_urls(&self.config, lease.host_ip))
                .unwrap_or_default(),
            note: Some(format!(
                "{} project(s) mounted below {}; primary member is {}",
                plan.members.len(),
                self.config.guest_projects_base,
                plan.primary_guest_path().unwrap_or("unset")
            )),
        };

        // Do not kill the children when the rollback guard drops.
        rollback.commit();
        // The guest is running now, so a marker from an earlier suspend no
        // longer describes this VM.
        self.clear_suspended_marker(&paths);
        // Keep rolling checkpoints so the next start is a resume. This is a
        // helper for recovery, never a reason to fail a successful boot.
        if let Err(err) = autosave::spawn(&self.config, &self.vm, &paths) {
            append_event_log(
                &paths.event_log,
                &format!("autosnapshot: could not start worker: {err:#}"),
            );
        }
        if let Err(err) = idle::spawn(&self.config, &self.vm, &paths) {
            append_event_log(
                &paths.event_log,
                &format!("idle: could not start worker: {err:#}"),
            );
        }
        if let Err(err) = update_worker::spawn(&self.config, &self.vm, &paths) {
            append_event_log(
                &paths.event_log,
                &format!("update: could not start worker: {err:#}"),
            );
        }
        Ok(StartOutcome {
            report,
            resumed: false,
        })
    }

    /// Drop the idle-suspend marker once the VM is actually running.
    ///
    /// A failure is logged instead of failing the boot: the VM is running and a
    /// stale marker is harmless once the next suspend overwrites it.
    fn clear_suspended_marker(&self, paths: &VmPaths) {
        if let Err(err) = super::suspended::clear(&self.config, &self.vm) {
            append_event_log(
                &paths.event_log,
                &format!("warning: could not clear the suspended marker: {err:#}"),
            );
        }
    }

    async fn restore_snapshot_locked(
        &self,
        snapshot: &SnapshotMeta,
        profile_plan: &ProfilePlan,
    ) -> Result<()> {
        super::snapshot::restore_snapshot_locked(self, snapshot, profile_plan).await
    }
}

/// Rollback guard for a partial boot: kills every spawned child and cleans
/// runtime files unless the boot is committed.
struct BootRollback<'a> {
    manager: &'a VmManager,
    paths: &'a VmPaths,
    members: Vec<VirtiofsProcess>,
    profile: Option<VirtiofsProcess>,
    vm: Option<Child>,
    relay_pid: u32,
    armed: bool,
}

impl BootRollback<'_> {
    /// Keep the children alive; the caller owns the running VM now.
    /// Detached children are handed to a background reaper so long-lived TUI
    /// sessions never accumulate zombie processes.
    fn commit(&mut self) {
        self.armed = true;
        for process in self.members.drain(..) {
            super::process::reap_child(process.into_child());
        }
        if let Some(process) = self.profile.take() {
            super::process::reap_child(process.into_child());
        }
        if let Some(child) = self.vm.take() {
            super::process::reap_child(child);
        }
        self.relay_pid = 0;
    }
}

impl Drop for BootRollback<'_> {
    fn drop(&mut self) {
        if self.armed {
            return;
        }
        if let Some(mut child) = self.vm.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Ok(hegn) = hegn_binary()
            && self.relay_pid != 0
        {
            terminate_relay(self.relay_pid, &hegn);
        }
        for mut process in self.members.drain(..) {
            process.kill();
        }
        if let Some(mut process) = self.profile.take() {
            process.kill();
        }
        terminate_indexed_members(self.paths, &self.manager.config.virtiofsd_bin);
        cleanup_files(self.paths);
        network::release(&self.manager.config, &self.manager.vm.name);
    }
}

/// Reject two VMs that resolve to the same writable disk.
///
/// This compares effective paths, so an explicit `rootfs_image` that collides
/// with another VM's private disk is caught too.
#[cfg(test)]
fn ensure_rootfs_unique(config: &Config, store: &VmStore, vm: &VmConfig) -> Result<()> {
    let vms = store.list()?;
    ensure_rootfs_unique_in(config, &vms, vm)
}

fn ensure_rootfs_unique_in(config: &Config, vms: &[VmConfig], vm: &VmConfig) -> Result<()> {
    let mine = effective_rootfs(config, vm);
    for other in vms {
        if other.name == vm.name {
            continue;
        }
        if effective_rootfs(config, other) == mine {
            bail!(
                "VM '{}' and VM '{}' share rootfs {}; every VM needs its own writable disk",
                vm.name,
                other.name,
                mine.display()
            );
        }
    }
    Ok(())
}

pub(super) fn effective_rootfs(config: &Config, vm: &VmConfig) -> PathBuf {
    let path = vm.rootfs_path(config);
    path.canonicalize().unwrap_or(path)
}

/// Automatic checkpoints eligible for this start.
///
/// `None` means the VM disabled auto-resume. The global `Config::auto_resume`
/// only seeds a new [`VmConfig`]; an existing VM's `vm.toml` is authoritative.
fn auto_resume_candidates(config: &Config, vm: &VmConfig) -> Option<Result<Vec<SnapshotMeta>>> {
    if !vm.auto_resume {
        return None;
    }
    Some(SnapshotStore::new(&config.snapshots_dir).autosaves_for(&vm.name))
}

/// Reject a canonical member path already exported by a running VM.
#[cfg(test)]
fn ensure_no_running_export(config: &Config, store: &VmStore, plan: &BootPlan) -> Result<()> {
    let vms = store.list()?;
    ensure_no_running_export_in(config, &vms, plan)
}

fn ensure_no_running_export_in(config: &Config, vms: &[VmConfig], plan: &BootPlan) -> Result<()> {
    let exported = plan.exported_paths();
    let default_vm_bin = config.vm_binary();
    for other in vms {
        if other.name == plan.vm {
            continue;
        }
        let other_paths = VmPaths::from_vm(config, other);
        let session: Option<SessionRecord> =
            hegn_shared::fs::read_to_string_bounded(&other_paths.session, 1024 * 1024)
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok());
        let alive = session.as_ref().is_some_and(|session| {
            let binary = session
                .vm_binary
                .as_deref()
                .filter(|path| path.is_absolute() && path.is_file())
                .unwrap_or(&default_vm_bin);
            super::process::process_matches(session.vm_pid, binary)
        }) || super::process::read_pid(&other_paths.vm_pid)
            .is_some_and(|pid| super::process::process_matches(pid, &default_vm_bin));
        if !alive {
            continue;
        }
        let Ok(manifest) = MembershipManifest::load(&other_paths.membership) else {
            bail!(
                "cannot verify exports of running VM '{}' because its membership manifest is \
                 missing or unreadable; stop that VM first (or restore the manifest)",
                other.name
            );
        };
        for member in &manifest.members {
            if exported.iter().any(|path| paths_equal(path, &member.path)) {
                bail!(
                    "path {} is already exported by running VM '{}'; a host directory may only be \
                     exported by one running VM",
                    member.path.display(),
                    other.name
                );
            }
        }
    }
    Ok(())
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use std::fs;

    use super::*;
    use crate::manager::test_support::{config_with_assets, manager, manager_for, plan_for};
    use crate::manager::update_lock::test_support::retry_lifecycle_lock_contention;
    use chrono::Utc;
    use hegn_project::{ProjectEntry, ProjectKind, ProjectRegistry};

    fn entry(name: &str, path: &Path) -> ProjectEntry {
        ProjectEntry {
            name: name.into(),
            path: path.canonicalize().unwrap(),
            vm: None,
            read_only: false,
            kind: ProjectKind::External,
            parent: None,
            managed: false,
            hidden: false,
            created_at: Utc::now(),
        }
    }

    #[test]
    fn start_for_attach_waits_for_the_lock_and_reuses_a_running_vm() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        let exe = std::env::current_exe().unwrap();
        config.cloud_hypervisor_bin = exe.clone();
        config.virtiofsd_bin = exe.clone();
        let manager = manager(config, dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        let record = SessionRecord {
            project: dir.path().join("project"),
            workspace: dir.path().join("project"),
            vm: "demo".into(),
            harness: None,
            started_at: Utc::now(),
            vm_pid: std::process::id(),
            vm_binary: Some(exe),
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
            resumed: false,
        };
        std::fs::write(&paths.session, serde_json::to_string(&record).unwrap()).unwrap();

        // Simulate a competing lifecycle operation (for example `vm apply`).
        let held = manager.lock(&paths).unwrap();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = manager.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            let outcome = worker.start_for_attach();
            let _ = done_tx.send(started.elapsed());
            outcome
        });

        assert!(
            done_rx.recv_timeout(Duration::from_millis(100)).is_err(),
            "attach must wait for the competing lifecycle operation"
        );
        drop(held);

        let outcome = handle
            .join()
            .unwrap()
            .expect("attach reuses the boot started while it waited");
        assert!(outcome.resumed, "a reused boot has no first-boot markers");
        assert_eq!(outcome.report.vm, "demo");
        assert!(done_rx.recv_timeout(Duration::from_secs(2)).unwrap() >= Duration::from_millis(50));
    }

    #[test]
    fn start_requires_assets() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.kernel_image = dir.path().join("missing");
        let manager = manager(config, dir.path());
        let err = manager.start().unwrap_err().to_string();
        assert!(err.contains("missing VM assets"), "{err}");
    }

    #[test]
    fn auto_resume_is_decided_from_the_vm_not_the_global_config() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.auto_resume = true;
        let mut vm = VmConfig::from_config(&config, "demo", None);

        vm.auto_resume = false;
        assert!(
            auto_resume_candidates(&config, &vm).is_none(),
            "vm.toml must win over the global default"
        );

        vm.auto_resume = true;
        let candidates = auto_resume_candidates(&config, &vm).expect("auto-resume enabled");
        assert!(candidates.unwrap().is_empty(), "fixture has no snapshots");
    }

    #[test]
    fn a_vm_seeded_from_the_global_config_inherits_auto_resume() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.auto_resume = false;
        let vm = VmConfig::from_config(&config, "demo", None);

        assert!(!vm.auto_resume);
        assert!(auto_resume_candidates(&config, &vm).is_none());
    }

    #[test]
    fn start_preflights_binaries_before_spawning_anything() {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());

        let err = manager.start().unwrap_err().to_string();
        assert!(err.contains("cloud-hypervisor binary"), "{err}");
        assert!(!manager.paths().virtiofs_pid(0).exists());
        assert!(!manager.paths().api_socket.exists());
    }

    #[test]
    fn start_requires_existing_member_directories() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing-project");
        let manager = manager_for(config_with_assets(dir.path()), &missing);
        std::fs::remove_dir_all(&missing).unwrap();
        let err = manager.start().unwrap_err().to_string();
        assert!(err.contains("does not exist"), "{err}");
    }

    #[test]
    fn start_reports_missing_virtiofsd() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        // Make the Cloud Hypervisor preflight pass so this test reaches virtiofsd.
        config.cloud_hypervisor_bin = std::env::current_exe().unwrap();
        let manager = manager(config, dir.path());
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();
        let err = manager.start().unwrap_err().to_string();
        assert!(
            err.contains("virtiofsd") || err.contains("failed to start"),
            "{err}"
        );
    }

    #[test]
    fn start_repairs_an_unreadable_session() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.cloud_hypervisor_bin = std::env::current_exe().unwrap();
        let fake_virtiofsd = dir.path().join("virtiofsd");
        std::fs::write(&fake_virtiofsd, b"#!/bin/sh\n").unwrap();
        config.virtiofsd_bin = fake_virtiofsd;
        let manager = manager(config, dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        std::fs::write(&paths.session, b"{not json").unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir_all(&project).unwrap();

        // The boot may still fail on the fake assets, but the stale metadata
        // must be archived instead of blocking the start forever.
        let _ = manager.start();
        assert!(!paths.session.exists());
        let archive = std::fs::read_dir(&paths.run_dir)
            .unwrap()
            .flatten()
            .find(|entry| entry.file_name().to_string_lossy().starts_with("stale-"))
            .expect("archive directory");
        assert_eq!(
            std::fs::read(archive.path().join("session.json")).unwrap(),
            b"{not json"
        );
    }

    #[test]
    fn failed_start_leaves_a_private_lifecycle_log() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.kernel_image = dir.path().join("missing-kernel");
        let manager = manager(config, dir.path());
        let err = manager.start().unwrap_err().to_string();
        assert!(err.contains("VM log:"), "{err}");
        let log = manager.paths().event_log;
        let text = fs::read_to_string(&log).unwrap();
        assert!(text.contains("start failed"), "{text}");
        assert_eq!(
            fs::metadata(&log).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn start_refuses_a_second_boot_while_the_recorded_vm_is_alive() {
        use crate::manager::SessionRecord;

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.cloud_hypervisor_bin = std::env::current_exe().unwrap();
        config.virtiofsd_bin = std::env::current_exe().unwrap();
        let manager = manager(config, dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        let record = SessionRecord {
            project: manager.vm().dir(&manager.config().vms_dir),
            workspace: std::path::PathBuf::new(),
            vm: "demo".into(),
            harness: None,
            started_at: Utc::now(),
            vm_pid: std::process::id(),
            vm_binary: Some(std::env::current_exe().unwrap()),
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
            resumed: false,
        };
        let raw = serde_json::to_string(&record).unwrap();
        fs::write(&paths.session, &raw).unwrap();

        let err = manager.start().unwrap_err().to_string();
        assert!(err.contains("already running"), "{err}");
        assert_eq!(
            fs::read_to_string(&paths.session).unwrap(),
            raw,
            "a refused boot must not touch the live session"
        );
        assert!(!paths.virtiofs_pid(0).exists());
    }

    #[test]
    fn start_refuses_a_harness_install_without_the_guarded_network() {
        use hegn_config::Harness;
        use hegn_config::vm::VmConfig;

        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.cloud_hypervisor_bin = std::env::current_exe().unwrap();
        config.virtiofsd_bin = std::env::current_exe().unwrap();
        config.network = hegn_config::NetworkMode::Off;
        config.cloud_init = true;
        let manager = manager(config, dir.path());
        let mut vm: VmConfig = manager.vm().clone();
        vm.harness = Some(Harness::Codex);
        let manager = VmManager::new(manager.config().clone(), vm).unwrap();

        let err = retry_lifecycle_lock_contention(|| manager.start())
            .unwrap_err()
            .to_string();
        assert!(err.contains("needs the guarded network"), "{err}");
        assert!(!manager.paths().virtiofs_pid(0).exists());
        assert!(!manager.paths().api_socket.exists());

        // Selecting a non-bash shell also needs the network for its package.
        let mut vm = manager.vm().clone();
        vm.harness = None;
        vm.shell = hegn_config::Shell::Fish;
        let manager = VmManager::new(manager.config().clone(), vm).unwrap();
        let err = retry_lifecycle_lock_contention(|| manager.start())
            .unwrap_err()
            .to_string();
        assert!(err.contains("needs the guarded network"), "{err}");
    }

    #[test]
    fn start_refuses_an_empty_vm() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let vm = VmConfig::from_config(&config, "empty", None);
        store.save(&vm).unwrap();
        let manager = VmManager::new(config, vm).unwrap();
        let err = manager.start().unwrap_err().to_string();
        assert!(err.contains("has no projects"), "{err}");
        assert!(err.contains("hegn project assign"), "{err}");
    }

    #[test]
    fn a_running_vm_without_a_membership_manifest_blocks_a_new_export() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.cloud_hypervisor_bin = std::env::current_exe().unwrap();
        let store = VmStore::new(&config);

        let one_project = dir.path().join("projects/shared");
        fs::create_dir_all(&one_project).unwrap();
        let other_project = dir.path().join("projects/other");
        fs::create_dir_all(&other_project).unwrap();

        let mut one = VmConfig::from_config(&config, "one", None);
        one.primary = Some("shared".into());
        store.save(&one).unwrap();
        let mut two = VmConfig::from_config(&config, "two", None);
        two.primary = Some("other".into());
        store.save(&two).unwrap();

        let mut registry = ProjectRegistry::load(&config.state_dir).unwrap();
        registry.upsert(entry("shared", &one_project)).unwrap();
        registry.assign("shared", "one", false).unwrap();
        registry.upsert(entry("other", &other_project)).unwrap();
        registry.assign("other", "two", false).unwrap();

        // Fake a running VM without its membership manifest.
        let one_manager = VmManager::new(config.clone(), one).unwrap();
        let one_paths = one_manager.paths();
        one_paths.ensure().unwrap();
        let record = SessionRecord {
            project: one_project.canonicalize().unwrap(),
            workspace: one_project.canonicalize().unwrap(),
            vm: "one".into(),
            harness: None,
            started_at: Utc::now(),
            vm_pid: std::process::id(),
            vm_binary: Some(std::env::current_exe().unwrap()),
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
            resumed: false,
        };
        fs::write(&one_paths.session, serde_json::to_string(&record).unwrap()).unwrap();

        let two_manager = VmManager::new(config.clone(), two).unwrap();
        let plan = plan_for(&two_manager);
        let err = ensure_no_running_export(&config, &store, &plan)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("cannot verify exports of running VM 'one'"),
            "{err}"
        );
        assert!(
            err.contains("membership manifest is missing or unreadable"),
            "{err}"
        );
    }

    #[test]
    fn explicit_rootfs_images_must_be_unique() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let store = VmStore::new(&config);
        let shared = dir.path().join("shared.qcow2");
        fs::write(&shared, b"disk").unwrap();
        let mut one = VmConfig::from_config(&config, "one", None);
        one.rootfs_image = Some(shared.clone());
        let mut two = VmConfig::from_config(&config, "two", None);
        two.rootfs_image = Some(shared.clone());
        store.save(&one).unwrap();
        store.save(&two).unwrap();

        let err = ensure_rootfs_unique(&config, &store, &two)
            .unwrap_err()
            .to_string();
        assert!(err.contains("share rootfs"), "{err}");
        assert!(err.contains("VM 'one'"), "{err}");
    }

    #[test]
    fn a_running_vm_cannot_export_the_same_path_twice() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.cloud_hypervisor_bin = std::env::current_exe().unwrap();
        let store = VmStore::new(&config);

        let project = dir.path().join("projects/shared");
        fs::create_dir_all(&project).unwrap();
        let path = project.canonicalize().unwrap();

        let mut one = VmConfig::from_config(&config, "one", None);
        one.primary = Some("shared".into());
        store.save(&one).unwrap();
        let mut two = VmConfig::from_config(&config, "two", None);
        two.primary = Some("shared".into());
        store.save(&two).unwrap();

        let mut registry = ProjectRegistry::load(&config.state_dir).unwrap();
        registry.upsert(entry("shared", &path)).unwrap();
        registry.assign("shared", "one", false).unwrap();

        // Fake a running "one" VM with a membership manifest.
        let one_manager = VmManager::new(config.clone(), one.clone()).unwrap();
        let one_paths = one_manager.paths();
        one_paths.ensure().unwrap();
        let record = SessionRecord {
            project: path.clone(),
            workspace: path.clone(),
            vm: "one".into(),
            harness: None,
            started_at: Utc::now(),
            vm_pid: std::process::id(),
            vm_binary: Some(std::env::current_exe().unwrap()),
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: None,
            ssh_user: None,
            resumed: false,
        };
        fs::write(&one_paths.session, serde_json::to_string(&record).unwrap()).unwrap();
        MembershipManifest {
            version: 1,
            vm: "one".into(),
            primary: "shared".into(),
            members: vec![crate::manager::MembershipMember {
                name: "shared".into(),
                path: path.clone(),
                tag: "hegn-prj-0".into(),
                guest_path: "/projects/shared".into(),
                read_only: false,
                kind: ProjectKind::External,
            }],
        }
        .save(&one_paths.membership)
        .unwrap();

        // The project is reassigned while the first VM is still running. The
        // registry now says "two", but "one" still has the path in its
        // membership manifest.
        registry.assign("shared", "two", false).unwrap();
        let two_manager = VmManager::new(config.clone(), two.clone()).unwrap();
        let plan = plan_for(&two_manager);
        let err = ensure_no_running_export(&config, &store, &plan)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("already exported by running VM 'one'"),
            "{err}"
        );
    }
}
