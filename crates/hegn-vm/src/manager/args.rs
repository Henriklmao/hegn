//! Command-line construction and process spawning for the VM stack.
//!
//! Cloud Hypervisor, virtiofsd and the console relay are all started from here
//! so the hardened arguments (seccomp, Landlock, private log files) stay in one
//! place and can be unit-tested without booting a VM.

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::hypervisor::CloudHypervisorClient;
use crate::virtiofs::{VirtiofsConfig, VirtiofsProcess};
use hegn_cloud_init as cloud_init;
use hegn_config::PROFILE_SHARE_TAG;
use hegn_config::vm::VmConfig;
use hegn_config::{Config, VIRTIOFSD_FALLBACKS};
use hegn_network as network;
use hegn_session::relay::{self, RelayArgs};
use hegn_session::snapshot::{SnapshotMeta, SnapshotStore};

use super::BootPlan;
use super::paths::VmPaths;
use super::process::{hegn_binary, is_socket, process_alive, remove_socket, terminate_relay};
use super::util::log_tail;

pub(super) const API_START_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const RELAY_START_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(target_arch = "x86_64")]
const SERIAL_CONSOLE: &str = "ttyS0";
#[cfg(target_arch = "x86_64")]
const MASKED_SERIAL_GETTY: &str = "systemd.mask=serial-getty@ttyAMA0.service";
#[cfg(target_arch = "aarch64")]
const SERIAL_CONSOLE: &str = "ttyAMA0";
#[cfg(target_arch = "aarch64")]
const MASKED_SERIAL_GETTY: &str = "systemd.mask=serial-getty@ttyS0.service";

pub(super) fn boot_args(root_device: &str) -> String {
    format!("console={SERIAL_CONSOLE} reboot=k panic=1 root={root_device} rw {MASKED_SERIAL_GETTY}")
}

pub(super) fn virtiofs_config_at(
    config: &Config,
    shared_dir: &Path,
    socket_path: &Path,
    read_only: bool,
) -> Result<VirtiofsConfig> {
    let binary = config.resolved_virtiofsd().with_context(|| {
        format!(
            "virtiofsd binary {} was not found on PATH or in {}; install virtiofsd or set \
             `virtiofsd_bin`",
            config.virtiofsd_bin.display(),
            VIRTIOFSD_FALLBACKS.join(", ")
        )
    })?;
    let mut virtiofs = VirtiofsConfig::new(binary, shared_dir, socket_path);
    // Honour the configured sandbox mode. The default is namespace; chroot is
    // available for hosts where user namespaces are restricted.
    virtiofs.sandbox = config.virtiofs_sandbox;
    virtiofs.read_only = read_only;
    Ok(virtiofs)
}

/// Spawn one sandboxed virtiofsd for an exported directory.
pub(super) fn spawn_virtiofsd_at(
    config: &Config,
    shared_dir: &Path,
    socket_path: &Path,
    read_only: bool,
) -> Result<VirtiofsProcess> {
    let virtiofs = virtiofs_config_at(config, shared_dir, socket_path, read_only)?;
    let mut process = virtiofs.spawn().context("failed to start virtiofsd")?;
    if let Err(err) = process.wait_for_socket(Duration::from_secs(5)) {
        process.kill();
        return Err(err);
    }
    Ok(process)
}

/// Build the hardened command line for a normal boot.
///
/// One `--fs` device per exported member in plan order, then the optional
/// profile share. The tags and sockets belong to the plan, so the VMM device
/// tree always matches the membership manifest.
pub(super) fn cloud_hypervisor_args(
    config: &Config,
    vm: &VmConfig,
    plan: &BootPlan,
    paths: &VmPaths,
    rootfs: &Path,
    network: Option<&network::NetworkLease>,
    profile_socket: Option<&Path>,
) -> Result<Vec<OsString>> {
    let mut args = common_args(config, paths)?;
    // Cloud Hypervisor applies Landlock at VM create. Grant only this VM's
    // isolated staging directory so one VMM can never inspect or tamper with
    // another VM's in-flight memory snapshot.
    args.push("--landlock-rules".into());
    args.push(staging_landlock_rule(config, paths)?);
    args.push("--kernel".into());
    args.push(config.kernel_image.clone().into_os_string());
    args.push("--cmdline".into());
    args.push(boot_args(&config.root_device).into());

    args.push("--disk".into());
    args.push(
        format!(
            "path={},image_type={}",
            rootfs.display(),
            config.rootfs_format.as_str()
        )
        .into(),
    );
    if config.cloud_init {
        args.push(cloud_init::disk_arg(&paths.cloud_init).into());
    }

    args.push("--cpus".into());
    args.push(format!("boot={},max={}", vm.vcpus, vm.vcpus).into());
    args.push("--memory".into());
    args.push(format!("size={}M,shared=on", vm.memory_mib).into());
    // The host is the entropy source. A restored guest keeps its virtio-rng
    // device and receives fresh bytes from /dev/urandom instead of reusing the
    // CRNG state captured in the snapshot.
    args.push("--rng".into());
    args.push("src=/dev/urandom".into());
    for member in &plan.members {
        args.push("--fs".into());
        args.push(
            format!(
                "tag={},socket={},num_queues=1,queue_size=1024",
                member.tag,
                member.socket.display()
            )
            .into(),
        );
    }
    if let Some(socket) = profile_socket {
        args.push("--fs".into());
        args.push(
            format!(
                "tag={},socket={},num_queues=1,queue_size=1024",
                PROFILE_SHARE_TAG,
                socket.display()
            )
            .into(),
        );
    }
    if let Some(lease) = network {
        // Data first, control last: the guest sees the guarded data NIC as
        // eth0-equivalent and the control NIC as the extra host-only link.
        if let Some(data) = &lease.data {
            args.push("--net".into());
            args.push(data.cloud_hypervisor_arg().into());
        }
        args.push("--net".into());
        args.push(lease.control.cloud_hypervisor_arg().into());
        // Cloud Hypervisor checks an existing TAP's multiqueue support by
        // reading `/sys/class/net/<tap>/tun_flags`, which sysfs resolves to
        // `/sys/devices/virtual/net/<tap>/tun_flags`. Its own Landlock ruleset
        // only grants `/dev/net/tun`, so that read fails with EACCES and the VM
        // dies while creating the virtio-net device. Grant exactly this VM's
        // TAP directories, read-only: other interfaces and the rest of /sys
        // stay invisible to the VMM.
        for tap in lease.taps() {
            args.push("--landlock-rules".into());
            args.push(format!("path=/sys/devices/virtual/net/{},access=r", tap.tap).into());
        }
    }
    args.push("--serial".into());
    args.push(format!("socket={}", paths.serial_socket.display()).into());
    args.push("--console".into());
    args.push("off".into());
    Ok(args)
}

/// Build the command line for a restore. The VM configuration comes from the
/// snapshot itself, but the VMM process is new, so seccomp and Landlock must be
/// requested again — otherwise a restored VM would run unsandboxed.
///
/// No `vm-config` flag from Cloud Hypervisor's `vm-config` clap group may be
/// passed here. That group requires a payload (`--kernel` or `--firmware`), and
/// passing one makes Cloud Hypervisor ignore `--restore` and cold boot the
/// kernel instead. In particular the per-TAP and staging Landlock rules live in
/// the snapshot's embedded `config.json`; `restore_snapshot_locked` verifies
/// them before stopping the current VM.
pub(super) fn restore_args(
    config: &Config,
    paths: &VmPaths,
    snapshot: &SnapshotMeta,
) -> Result<Vec<OsString>> {
    let mut args = common_args(config, paths)?;
    args.push("--restore".into());
    args.push(format!("source_url={},resume=true", snapshot.source_url()).into());
    Ok(args)
}

/// Build the base arguments shared by a cold boot and a restore.
///
/// Neither Landlock rules nor any other `vm-config` flag may be added here:
/// Cloud Hypervisor's clap group requires a kernel/firmware payload for those,
/// and that makes a `--restore` invocation cold boot instead. Cold boot adds
/// its own rules in [`cloud_hypervisor_args`]; restore uses the rules embedded
/// in the snapshot config.
pub(super) fn common_args(_config: &Config, paths: &VmPaths) -> Result<Vec<OsString>> {
    let args: Vec<OsString> = vec![
        "--api-socket".into(),
        paths.api_socket.clone().into_os_string(),
        "--log-file".into(),
        paths.log.clone().into_os_string(),
        // Cloud Hypervisor's seccomp filter is a hard requirement; hegn never
        // exposes a way to turn it off.
        "--seccomp".into(),
        "true".into(),
        // Landlock is applied per process, so both a cold boot and a restore
        // ask for it explicitly.
        "--landlock".into(),
    ];
    Ok(args)
}

/// Build the Landlock rule for this VM's isolated snapshot staging directory.
///
/// `staging_dir_for_vm` validates the VM name before it becomes part of the
/// rule. A failure is a state error: falling back to the shared staging root
/// would widen the VMM's write access to every VM's in-flight snapshot, so the
/// error is propagated instead.
fn staging_landlock_rule(config: &Config, paths: &VmPaths) -> Result<OsString> {
    let store = SnapshotStore::new(&config.snapshots_dir);
    let vm_name = paths
        .vm_name()
        .context("VM paths do not contain a VM name")?;
    let staging = store.staging_dir_for_vm(vm_name).context(
        "invalid VM name; refusing to grant Landlock access to the shared staging directory",
    )?;
    Ok(format!("path={},access=rw", staging.display()).into())
}

/// Spawn Cloud Hypervisor for a cold boot.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_cloud_hypervisor(
    config: &Config,
    vm: &VmConfig,
    plan: &BootPlan,
    paths: &VmPaths,
    rootfs: &Path,
    binary: &Path,
    network: Option<&network::NetworkLease>,
    profile_socket: Option<&Path>,
) -> Result<Child> {
    let args = cloud_hypervisor_args(config, vm, plan, paths, rootfs, network, profile_socket)?;
    spawn_vmm(binary, paths, args)
}

/// Spawn Cloud Hypervisor with `--restore`; the snapshot owns the device tree.
pub(super) fn spawn_restore(
    config: &Config,
    paths: &VmPaths,
    snapshot: &SnapshotMeta,
    binary: &Path,
) -> Result<Child> {
    let args = restore_args(config, paths, snapshot)?;
    spawn_vmm(binary, paths, args)
}

fn spawn_vmm(binary: &Path, paths: &VmPaths, args: Vec<OsString>) -> Result<Child> {
    // Cloud Hypervisor must create the API and serial listeners itself.
    remove_socket(&paths.api_socket)?;
    remove_socket(&paths.serial_socket)?;
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&paths.log)
        .with_context(|| format!("failed to open {}", paths.log.display()))?;
    let stderr = log.try_clone()?;
    Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
        .spawn()
        .with_context(|| {
            format!(
                "failed to spawn {} (is Cloud Hypervisor installed?)",
                binary.display()
            )
        })
}

pub(super) fn start_relay(paths: &VmPaths, serial_log: &Path, vm: &mut Child) -> Result<u32> {
    remove_socket(&paths.console_socket)?;
    let args = RelayArgs {
        backend: paths.serial_socket.clone(),
        frontend: paths.console_socket.clone(),
        log: serial_log.to_path_buf(),
    };
    let pid = relay::spawn(&args, &paths.relay_log)?;
    let binary = hegn_binary()?;
    let deadline = Instant::now() + RELAY_START_TIMEOUT;
    while Instant::now() < deadline {
        if is_socket(&paths.console_socket) && process_alive(pid) {
            return Ok(pid);
        }
        // The relay connects to Cloud Hypervisor's serial socket and exits as
        // soon as the backend disappears. A dead VMM therefore looks like a
        // relay failure; report the real cause (and the VMM log) instead.
        if let Ok(Some(status)) = vm.try_wait() {
            bail!(
                "Cloud Hypervisor exited during startup ({status}); last lines of {}: {}",
                paths.log.display(),
                log_tail(&paths.log)
            );
        }
        if !process_alive(pid) {
            bail!(
                "the console relay exited before creating its socket; last lines of {}: {}",
                paths.relay_log.display(),
                log_tail(&paths.relay_log)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    terminate_relay(pid, &binary);
    bail!(
        "timed out waiting for the console relay socket {}; last lines of {}: {}",
        paths.console_socket.display(),
        paths.relay_log.display(),
        log_tail(&paths.relay_log)
    )
}

pub(super) async fn wait_for_vm(socket: &Path, child: &mut Child, timeout: Duration) -> Result<()> {
    let client = CloudHypervisorClient::new(socket);
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if socket.exists()
            && let Ok(info) = client.info().await
            && info.state.is_alive()
        {
            // The API answering means the VMM has finished starting. A live VM
            // without its seccomp filter would defeat the sandbox, so treat it
            // as a hard failure. Landlock has no `/proc` probe; the argv tests
            // cover that layer.
            if !seccomp_active(child.id()) {
                let _ = child.kill();
                bail!("Cloud Hypervisor is running without its seccomp filter");
            }
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            bail!("Cloud Hypervisor exited during startup ({status}); check the log");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    bail!(
        "timed out after {timeout:?} waiting for a running Cloud Hypervisor VM at {}",
        socket.display()
    )
}

/// The kernel reports an active seccomp filter as `Seccomp: 2`.
fn seccomp_active(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/status"))
        .map(|status| status_reports_seccomp(&status))
        .unwrap_or(false)
}

fn status_reports_seccomp(status: &str) -> bool {
    status.lines().any(|line| {
        line.strip_prefix("Seccomp:")
            .is_some_and(|value| value.trim() == "2")
    })
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::manager::test_support::{config_with_assets, manager, plan_for, strings};

    /// A network lease with a control TAP and an optional guarded data TAP.
    fn network_lease(vm: &str, slot: u8, with_data: bool) -> hegn_network::NetworkLease {
        let control = hegn_network::Lease {
            index: slot,
            vm: vm.to_string(),
            tap: hegn_network::control_tap_name(slot),
            mac: hegn_network::control_mac(slot),
            host_ip: hegn_network::control_host_ip(slot),
            guest_ip: hegn_network::control_guest_ip(slot),
        };
        let data = with_data.then(|| hegn_network::Lease {
            index: slot,
            vm: vm.to_string(),
            tap: hegn_network::tap_name(slot),
            mac: hegn_network::mac(slot),
            host_ip: hegn_network::host_ip(slot),
            guest_ip: hegn_network::guest_ip(slot),
        });
        hegn_network::NetworkLease {
            slot,
            vm: vm.to_string(),
            data,
            control,
        }
    }

    fn plan_and_paths(
        dir: &Path,
    ) -> (
        Config,
        VmConfig,
        BootPlan,
        VmPaths,
        crate::manager::VmManager,
    ) {
        let config = config_with_assets(dir);
        let manager = manager(config.clone(), dir);
        let plan = plan_for(&manager);
        let paths = manager.paths();
        let vm = manager.vm().clone();
        (config, vm, plan, paths, manager)
    }

    #[test]
    fn virtiofsd_honours_the_configured_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.virtiofsd_bin = std::env::current_exe().unwrap();
        config.virtiofs_sandbox = hegn_config::VirtiofsSandbox::Chroot;
        let virtiofs = virtiofs_config_at(
            &config,
            dir.path(),
            &dir.path().join("virtiofs.sock"),
            false,
        )
        .unwrap();
        assert_eq!(virtiofs.sandbox, hegn_config::VirtiofsSandbox::Chroot);
    }

    #[test]
    fn read_only_member_sets_virtiofsd_readonly() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.virtiofsd_bin = std::env::current_exe().unwrap();
        let socket = dir.path().join("virtiofs.sock");
        let writable = virtiofs_config_at(&config, dir.path(), &socket, false).unwrap();
        assert!(
            !writable
                .build_args()
                .unwrap()
                .iter()
                .any(|arg| arg == "--readonly")
        );
        let read_only = virtiofs_config_at(&config, dir.path(), &socket, true).unwrap();
        assert!(
            read_only
                .build_args()
                .unwrap()
                .iter()
                .any(|arg| arg == "--readonly")
        );
    }

    #[test]
    fn cloud_hypervisor_args_are_hardened_and_use_native_virtiofs() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, manager) = plan_and_paths(dir.path());
        let rootfs = vm.rootfs_path(&config);
        let args = strings(
            &cloud_hypervisor_args(&config, &vm, &plan, &paths, &rootfs, None, None).unwrap(),
        );
        let joined = args.join(" ");
        assert!(joined.contains("--kernel"), "{joined}");
        assert!(joined.contains("--disk"), "{joined}");
        assert!(joined.contains("image_type=qcow2"), "{joined}");
        assert!(joined.contains("--memory size=128M,shared=on"), "{joined}");
        assert!(joined.contains("--rng src=/dev/urandom"), "{joined}");
        assert!(joined.contains("--fs tag=hegn-prj-0"), "{joined}");
        assert!(joined.contains("--serial socket="), "{joined}");
        assert!(joined.contains("--console off"), "{joined}");
        assert!(joined.contains("--seccomp true"), "{joined}");
        assert!(joined.contains("--landlock"), "{joined}");
        assert!(joined.contains("--landlock-rules"), "{joined}");
        assert!(
            joined.contains(&format!(
                "path={},access=rw",
                SnapshotStore::new(&config.snapshots_dir)
                    .staging_dir_for_vm(&vm.name)
                    .unwrap()
                    .display()
            )),
            "{joined}"
        );
        assert!(!joined.contains("--net"), "{joined}");
        assert!(
            joined.contains(&format!("root={}", config.root_device)),
            "{joined}"
        );
        let _ = manager;
    }

    #[test]
    fn guarded_network_adds_data_then_control_taps() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let lease = network_lease(&vm.name, 2, true);
        let rootfs = vm.rootfs_path(&config);
        let args = strings(
            &cloud_hypervisor_args(&config, &vm, &plan, &paths, &rootfs, Some(&lease), None)
                .unwrap(),
        );
        let joined = args.join(" ");
        assert!(
            joined.contains("--net tap=hegn2,mac=52:54:00:00:00:03"),
            "{joined}"
        );
        assert!(
            joined.contains("--net tap=hegnc2,mac=52:54:00:00:01:03"),
            "{joined}"
        );
        // Cloud Hypervisor's own Landlock ruleset only grants /dev/net/tun;
        // reading an existing TAP's sysfs flags needs only its own directory.
        assert!(
            joined.contains("--landlock-rules path=/sys/devices/virtual/net/hegn2,access=r"),
            "{joined}"
        );
        assert!(
            joined.contains("--landlock-rules path=/sys/devices/virtual/net/hegnc2,access=r"),
            "{joined}"
        );
        assert!(
            !joined.contains("--landlock-rules path=/sys/devices/virtual/net,access=r"),
            "{joined}"
        );
        let data_net = args
            .iter()
            .position(|arg| arg == "tap=hegn2,mac=52:54:00:00:00:03")
            .expect("data net");
        let control_net = args
            .iter()
            .position(|arg| arg == "tap=hegnc2,mac=52:54:00:00:01:03")
            .expect("control net");
        assert!(
            data_net < control_net,
            "data comes before control: {args:?}"
        );
        let data_rule = args
            .iter()
            .position(|arg| arg.contains("net/hegn2,access=r"))
            .expect("data landlock");
        let control_rule = args
            .iter()
            .position(|arg| arg.contains("net/hegnc2,access=r"))
            .expect("control landlock");
        assert!(
            data_rule < control_rule,
            "data rule comes before control: {args:?}"
        );
        // The host TAP addresses are owned by `hegn network setup`, not the VMM.
        for forbidden in ["ip=10.213.0.", "ip=10.214.0.", ",mask="] {
            assert!(!joined.contains(forbidden), "{forbidden} in {joined}");
        }
    }

    #[test]
    fn off_network_adds_only_the_control_tap() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let lease = network_lease(&vm.name, 2, false);
        let rootfs = vm.rootfs_path(&config);
        let args = strings(
            &cloud_hypervisor_args(&config, &vm, &plan, &paths, &rootfs, Some(&lease), None)
                .unwrap(),
        );
        assert_eq!(
            args.iter().filter(|arg| arg.as_str() == "--net").count(),
            1,
            "{args:?}"
        );
        let joined = args.join(" ");
        assert!(
            joined.contains("--net tap=hegnc2,mac=52:54:00:00:01:03"),
            "{joined}"
        );
        assert!(
            joined.contains("--landlock-rules path=/sys/devices/virtual/net/hegnc2,access=r"),
            "{joined}"
        );
        assert!(!joined.contains("net/hegn2,"), "{joined}");
    }

    #[test]
    fn profile_share_is_a_second_sandboxed_device_after_every_member() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let socket = dir.path().join("profile.sock");
        let rootfs = vm.rootfs_path(&config);
        let args = strings(
            &cloud_hypervisor_args(&config, &vm, &plan, &paths, &rootfs, None, Some(&socket))
                .unwrap(),
        );
        let joined = args.join(" ");
        assert!(joined.contains("--fs tag=hegn-prj-0"), "{joined}");
        assert!(
            joined.contains(&format!(
                "--fs tag=hegn-profile,socket={}",
                socket.display()
            )),
            "{joined}"
        );
        let member = args
            .iter()
            .position(|arg| arg.starts_with("tag=hegn-prj-0"))
            .expect("member fs");
        let profile = args
            .iter()
            .position(|arg| arg.starts_with("tag=hegn-profile,socket="))
            .expect("profile fs");
        assert!(profile > member, "the profile device comes last: {args:?}");
    }

    #[test]
    fn sysfs_tap_rule_is_absent_without_a_network_device() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let rootfs = vm.rootfs_path(&config);
        let joined = strings(
            &cloud_hypervisor_args(&config, &vm, &plan, &paths, &rootfs, None, None).unwrap(),
        )
        .join(" ");
        assert!(!joined.contains("/sys/devices/virtual/net"), "{joined}");
    }

    #[test]
    fn air_gapped_boot_has_no_network_device() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let rootfs = vm.rootfs_path(&config);
        let joined = strings(
            &cloud_hypervisor_args(&config, &vm, &plan, &paths, &rootfs, None, None).unwrap(),
        )
        .join(" ");
        assert!(!joined.contains("--net"), "{joined}");
    }

    fn snapshot(dir: &Path) -> SnapshotMeta {
        SnapshotMeta {
            name: "demo".into(),
            created_at: chrono::Utc::now(),
            vm_state: "Paused".into(),
            dir: dir.join("snap"),
            vm: Some("demo".into()),
            project: None,
            size_bytes: 0,
            note: None,
            ..SnapshotMeta::default()
        }
    }

    #[test]
    fn restore_args_come_from_the_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let (config, _vm, _plan, paths, _manager) = plan_and_paths(dir.path());
        let snapshot = snapshot(dir.path());
        let joined = strings(&restore_args(&config, &paths, &snapshot).unwrap()).join(" ");
        assert!(
            joined.contains(&format!(
                "source_url=file://{},resume=true",
                snapshot.dir.display()
            )),
            "{joined}"
        );
        assert!(!joined.contains("--kernel"), "{joined}");
        assert!(!joined.contains("--fs"), "{joined}");
        // The VMM process is new, so the sandbox must be requested again.
        assert!(joined.contains("--landlock"), "{joined}");
    }

    #[test]
    fn seccomp_status_parser_requires_filter_mode() {
        assert!(status_reports_seccomp(
            "Name:\tcloud-hypervisor\nSeccomp:\t2\n"
        ));
        assert!(!status_reports_seccomp("Seccomp:\t0\n"));
        assert!(!status_reports_seccomp("Seccomp:\t1\n"));
        assert!(!status_reports_seccomp("Name:\tcloud-hypervisor\n"));
    }

    #[test]
    fn boot_args_name_the_architecture_console() {
        let args = boot_args("/dev/vda1");
        assert!(args.contains(SERIAL_CONSOLE), "{args}");
        assert!(args.contains("root=/dev/vda1 rw"), "{args}");
    }

    #[test]
    fn boot_args_mask_the_serial_getty_for_the_other_architecture() {
        let args = boot_args("/dev/vda1");
        assert!(
            args.contains(MASKED_SERIAL_GETTY),
            "missing serial getty mask: {args}"
        );
        assert!(
            !args.contains(&format!(
                "systemd.mask=serial-getty@{SERIAL_CONSOLE}.service"
            )),
            "the active serial console must stay enabled: {args}"
        );
    }

    #[test]
    fn cloud_init_seed_can_be_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = config_with_assets(dir.path());
        config.cloud_init = false;
        let manager = manager(config.clone(), dir.path());
        let plan = plan_for(&manager);
        let vm = manager.vm().clone();
        let paths = manager.paths();
        let args = strings(
            &cloud_hypervisor_args(
                &config,
                &vm,
                &plan,
                &paths,
                &vm.rootfs_path(&config),
                None,
                None,
            )
            .unwrap(),
        );
        assert!(
            !args.iter().any(|arg| arg.contains("cloud-init.img")),
            "{args:?}"
        );
    }

    #[test]
    fn boot_command_pins_the_kernel_rootfs_and_seed_disks() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let rootfs = vm.rootfs_path(&config);
        let args = strings(
            &cloud_hypervisor_args(&config, &vm, &plan, &paths, &rootfs, None, None).unwrap(),
        );
        let index = |flag: &str| {
            args.iter()
                .position(|arg| arg == flag)
                .unwrap_or_else(|| panic!("missing {flag} in {args:?}"))
        };

        let kernel = index("--kernel");
        assert_eq!(args[kernel + 1], config.kernel_image.display().to_string());
        assert!(args[kernel + 3].contains("root=/dev/vda1 rw"), "{args:?}");
        assert!(args[kernel + 3].contains("reboot=k panic=1"), "{args:?}");

        let disk = index("--disk");
        assert_eq!(
            args[disk + 1],
            format!("path={},image_type=qcow2", rootfs.display())
        );
        assert_eq!(args[disk + 2], cloud_init::disk_arg(&paths.cloud_init));

        assert_eq!(args[index("--cpus") + 1], "boot=1,max=1");
        assert_eq!(args[index("--memory") + 1], "size=128M,shared=on");
        assert_eq!(
            args[index("--fs") + 1],
            format!(
                "tag=hegn-prj-0,socket={},num_queues=1,queue_size=1024",
                paths.virtiofs_socket(0).display()
            )
        );
        assert_eq!(
            args[index("--serial") + 1],
            format!("socket={}", paths.serial_socket.display())
        );
        assert_eq!(args[index("--console") + 1], "off");
    }

    #[test]
    fn restore_args_keep_seccomp_and_drop_boot_devices() {
        let dir = tempfile::tempdir().unwrap();
        let (config, _vm, _plan, paths, _manager) = plan_and_paths(dir.path());
        let snapshot = snapshot(dir.path());
        let args = restore_args(&config, &paths, &snapshot).unwrap();
        let joined = strings(&args).join(" ");
        assert!(joined.contains("--seccomp true"), "{joined}");
        assert!(joined.contains("--landlock"), "{joined}");
        assert!(
            joined.contains(&format!("--api-socket {}", paths.api_socket.display())),
            "{joined}"
        );
        assert!(
            joined.contains(&format!("--log-file {}", paths.log.display())),
            "{joined}"
        );
        assert!(joined.contains("--restore"), "{joined}");
        assert!(joined.contains("resume=true"), "{joined}");
        // The saved VM config owns these devices; passing them again would
        // override the snapshot.
        for forbidden in [
            "--kernel", "--disk", "--fs", "--net", "--serial", "--cpus", "--memory", "--rng",
        ] {
            assert!(!joined.contains(forbidden), "{forbidden} in {joined}");
        }
    }

    #[test]
    fn restore_args_avoid_every_flag_that_demands_a_boot_payload() {
        let dir = tempfile::tempdir().unwrap();
        let (config, _vm, _plan, paths, _manager) = plan_and_paths(dir.path());
        let snapshot = snapshot(dir.path());
        let joined = strings(&restore_args(&config, &paths, &snapshot).unwrap()).join(" ");
        // Cloud Hypervisor puts `--landlock-rules` in the `vm-config` clap
        // group, which requires `--kernel` or `--firmware`. Passing either
        // makes Cloud Hypervisor ignore `--restore` and boot cold instead, so
        // restore relies on the Landlock rules embedded in the snapshot config.
        for forbidden in [
            "--landlock-rules",
            "--kernel",
            "--firmware",
            "--cmdline",
            "--initramfs",
            "--console",
        ] {
            assert!(!joined.contains(forbidden), "{forbidden} in {joined}");
        }
        assert!(joined.contains("--landlock"), "{joined}");
        assert!(joined.contains("--restore"), "{joined}");
    }

    #[test]
    fn common_args_always_enable_the_sandbox() {
        let dir = tempfile::tempdir().unwrap();
        let (config, _vm, _plan, paths, _manager) = plan_and_paths(dir.path());

        let base = strings(&common_args(&config, &paths).unwrap()).join(" ");
        assert!(base.contains("--seccomp true"), "{base}");
        assert!(base.contains("--landlock"), "{base}");
        assert!(!base.contains("--landlock-rules"), "{base}");
    }

    #[test]
    fn cold_boot_grants_only_this_vms_staging_directory() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, _plan, paths, _manager) = plan_and_paths(dir.path());

        let rule = staging_landlock_rule(&config, &paths).unwrap();
        assert_eq!(
            rule.to_string_lossy(),
            format!(
                "path={},access=rw",
                SnapshotStore::new(&config.snapshots_dir)
                    .staging_dir_for_vm(&vm.name)
                    .unwrap()
                    .display()
            )
        );
    }

    #[test]
    fn staging_rule_fails_closed_for_an_invalid_vm_name() {
        let dir = tempfile::tempdir().unwrap();
        let (config, _vm, _plan, mut paths, _manager) = plan_and_paths(dir.path());
        // A name that `sanitize_name` rejects must never widen the Landlock
        // rule to the shared staging root.
        paths.run_dir = dir.path().join(".hidden").join("run");

        let err = format!("{:#}", staging_landlock_rule(&config, &paths).unwrap_err());
        assert!(err.contains("refusing to grant Landlock"), "{err}");
        assert!(!err.contains(".staging/"), "{err}");
    }

    #[test]
    fn missing_virtiofsd_is_reported_before_anything_is_spawned() {
        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let paths_manager = manager(config.clone(), dir.path());
        let paths = paths_manager.paths();

        let err = virtiofs_config_at(&config, dir.path(), &paths.virtiofs_socket(0), false)
            .unwrap_err()
            .to_string();
        assert!(err.contains("virtiofsd"), "{err}");
        assert!(err.contains("install virtiofsd"), "{err}");
        assert!(
            !paths.virtiofs_socket(0).exists(),
            "a failed preflight must not create a socket"
        );
        assert!(!paths.virtiofs_pid(0).exists());
    }

    #[test]
    fn tap_pool_boundary_maps_to_the_last_slice_without_overflow() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let last = hegn_network::TAP_POOL - 1;
        let lease = network_lease(&vm.name, last, true);
        let joined = strings(
            &cloud_hypervisor_args(
                &config,
                &vm,
                &plan,
                &paths,
                &vm.rootfs_path(&config),
                Some(&lease),
                None,
            )
            .unwrap(),
        )
        .join(" ");
        assert!(
            joined.contains("--net tap=hegn15,mac=52:54:00:00:00:10"),
            "{joined}"
        );
        assert!(
            joined.contains("--net tap=hegnc15,mac=52:54:00:00:01:10"),
            "{joined}"
        );
        assert!(
            joined.contains("--landlock-rules path=/sys/devices/virtual/net/hegn15,access=r"),
            "{joined}"
        );
        assert!(
            joined.contains("--landlock-rules path=/sys/devices/virtual/net/hegnc15,access=r"),
            "{joined}"
        );
        for forbidden in ["ip=", ",mask=", "gateway=", "dns="] {
            assert!(!joined.contains(forbidden), "{forbidden} in {joined}");
        }
    }

    #[test]
    fn every_member_gets_an_fs_device_in_plan_order() {
        use chrono::Utc;
        use hegn_project::{ProjectEntry, ProjectKind, ProjectRegistry};

        let dir = tempfile::tempdir().unwrap();
        let config = config_with_assets(dir.path());
        let manager = manager(config.clone(), dir.path());
        let second = dir.path().join("project-two");
        std::fs::create_dir_all(&second).unwrap();
        let mut registry = ProjectRegistry::load(&config.state_dir).unwrap();
        registry
            .upsert(ProjectEntry {
                name: "second".into(),
                path: second.canonicalize().unwrap(),
                vm: None,
                read_only: false,
                kind: ProjectKind::External,
                parent: None,
                managed: false,
                hidden: false,
                created_at: Utc::now(),
            })
            .unwrap();
        registry.assign("second", "demo", false).unwrap();
        let manager = crate::manager::VmManager::new(config.clone(), manager.vm().clone()).unwrap();
        let plan = plan_for(&manager);
        assert_eq!(plan.members.len(), 2);

        let profile_socket = dir.path().join("profile.sock");
        let args = strings(
            &cloud_hypervisor_args(
                &config,
                manager.vm(),
                &plan,
                &manager.paths(),
                &manager.vm().rootfs_path(&config),
                None,
                Some(&profile_socket),
            )
            .unwrap(),
        );
        let devices: Vec<&String> = args
            .iter()
            .enumerate()
            .filter(|(index, arg)| arg.as_str() == "--fs" && *index + 1 < args.len())
            .map(|(index, _)| &args[index + 1])
            .collect();
        assert_eq!(devices.len(), 3, "two members plus the profile: {args:?}");
        assert!(
            devices[0].starts_with("tag=hegn-prj-0,"),
            "{:?}",
            devices[0]
        );
        assert!(
            devices[1].starts_with("tag=hegn-prj-1,"),
            "{:?}",
            devices[1]
        );
        assert!(
            devices[2].starts_with("tag=hegn-profile,"),
            "the profile share must come last: {:?}",
            devices[2]
        );
    }

    #[test]
    fn hardened_args_never_name_a_host_process_backend() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, plan, paths, _manager) = plan_and_paths(dir.path());
        let joined = strings(
            &cloud_hypervisor_args(
                &config,
                &vm,
                &plan,
                &paths,
                &vm.rootfs_path(&config),
                None,
                None,
            )
            .unwrap(),
        )
        .join(" ");
        // hegn has no host-process fallback: boot always goes through the VMM.
        for forbidden in [
            "--backend",
            "host-process",
            "chroot=",
            "init=/bin/sh",
            "/bin/bash",
        ] {
            assert!(!joined.contains(forbidden), "{forbidden} in {joined}");
        }
        assert!(joined.contains("--kernel"), "{joined}");
    }
}
