//! Detached idle-suspend worker and its pure host probes.
//!
//! A VM with `suspend_on_idle` is checkpointed and stopped once it has been
//! idle for `idle_timeout_secs`: no established SSH connection to the guest and
//! host CPU at or below `idle_cpu_percent`. The worker is a small
//! `hegn __idlewatch --vm <name>` process, like the console relay and the
//! automatic snapshot worker.
//!
//! Host probes must never *create* activity on their own, and every unknown
//! reading counts as active. A failed `/proc` read, a missing guest IP or a
//! paused VMM therefore delays a suspend instead of triggering one.
//!
//! The `run_worker` loop lives below the pure parsers so the sampling and
//! state-machine decisions stay testable without sleeping or touching `/proc`.

use std::fs::OpenOptions;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::hypervisor::VmState;
use crate::registry::VmRegistry;
use hegn_config::Config;
use hegn_config::vm::{VmConfig, VmStore};
use hegn_shared::fs::read_to_string_bounded;
use hegn_shared::process::executable_matches;

use super::paths::VmPaths;
use super::process::read_pid;
use super::suspended::SuspendReason;
use super::util::{append_event_log, write_private};

/// Hidden first argument used to start the worker from [`spawn`].
pub const INTERNAL_ARG: &str = "__idlewatch";

/// How often the worker probes SSH, guest CPU and the VMM state.
const SAMPLE_INTERVAL: Duration = Duration::from_secs(30);

/// TCP connection state `ESTABLISHED` in `/proc/net/tcp*`.
const TCP_ESTABLISHED: &str = "01";

/// Guest SSH port. The host connects out, so the *remote* side is the guest.
const SSH_PORT: u16 = 22;

/// One established TCP connection as seen from the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpPeer {
    pub address: IpAddr,
    pub port: u16,
}

/// Parse the established connections out of `/proc/net/tcp` or `tcp6`.
///
/// Malformed lines are ignored; only state `01` (ESTABLISHED) is returned.
pub fn established_peers(raw: &str) -> Vec<TcpPeer> {
    raw.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            let _slot = fields.next()?;
            let _local = fields.next()?;
            let remote = fields.next()?;
            if fields.next()? != TCP_ESTABLISHED {
                return None;
            }
            parse_peer(remote)
        })
        .collect()
}

/// Is there an established SSH connection to `guest_ip`?
///
/// The remote address in the host's table is the guest, so both the address
/// and port 22 have to match one row. An IPv6 guest would need a different
/// address family; the control TAP is always IPv4 today.
pub fn has_ssh_session(tcp4: &str, tcp6: &str, guest_ip: Ipv4Addr) -> bool {
    let guest = IpAddr::V4(guest_ip);
    established_peers(tcp4)
        .into_iter()
        .chain(established_peers(tcp6))
        .any(|peer| peer_matches_guest(peer.address, guest) && peer.port == SSH_PORT)
}

fn peer_matches_guest(peer: IpAddr, guest: IpAddr) -> bool {
    peer == guest
        || match peer {
            IpAddr::V6(address) => address
                .to_ipv4_mapped()
                .is_some_and(|mapped| IpAddr::V4(mapped) == guest),
            IpAddr::V4(_) => false,
        }
}

fn parse_peer(field: &str) -> Option<TcpPeer> {
    let (address, port) = field.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let address = match address.len() {
        8 => IpAddr::V4(parse_ipv4(address)?),
        32 => IpAddr::V6(parse_ipv6(address)?),
        _ => return None,
    };
    Some(TcpPeer { address, port })
}

/// `/proc/net/tcp` prints IPv4 addresses as four little-endian bytes:
/// `0100007F` is 127.0.0.1.
fn parse_ipv4(hex: &str) -> Option<Ipv4Addr> {
    let value = u32::from_str_radix(hex, 16).ok()?;
    let octets = value.to_be_bytes();
    Some(Ipv4Addr::new(octets[3], octets[2], octets[1], octets[0]))
}

/// `/proc/net/tcp6` prints four little-endian 32-bit words; each 8-hex-digit
/// chunk has to be byte-swapped before it becomes an address word.
fn parse_ipv6(hex: &str) -> Option<Ipv6Addr> {
    if hex.len() != 32 {
        return None;
    }
    let mut octets = [0u8; 16];
    for (index, chunk) in hex.as_bytes().chunks(8).enumerate() {
        let word = u32::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
        octets[index * 4..index * 4 + 4].copy_from_slice(&word.swap_bytes().to_be_bytes());
    }
    Some(Ipv6Addr::from(octets))
}

/// The CPU counters of one `/proc/<pid>/stat` line that matter here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcStat {
    pub utime: u64,
    pub stime: u64,
    pub starttime: u64,
}

impl ProcStat {
    pub fn total_ticks(self) -> u64 {
        self.utime.saturating_add(self.stime)
    }
}

/// Parse utime (field 14), stime (15) and starttime (22).
///
/// The command name is wrapped in parentheses and may itself contain spaces
/// and parentheses, so everything before the *last* `)` is ignored. Field
/// numbers are 1-based, and the field after the closing parenthesis is field 3,
/// which makes field `n` index `n - 3` in the split remainder.
pub fn parse_proc_stat(raw: &str) -> Option<ProcStat> {
    let rest = raw.rsplit_once(')')?.1;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Some(ProcStat {
        utime: fields.get(11)?.parse().ok()?,
        stime: fields.get(12)?.parse().ok()?,
        starttime: fields.get(19)?.parse().ok()?,
    })
}

/// CPU percent of one core from a tick delta over an interval.
///
/// A multi-vCPU guest can exceed 100, which is intentional: the threshold is
/// compared against the same scale.
pub fn cpu_percent(ticks: u64, elapsed: Duration, hertz: u64) -> f64 {
    if hertz == 0 || elapsed.is_zero() {
        return 0.0;
    }
    ticks as f64 / hertz as f64 / elapsed.as_secs_f64() * 100.0
}

/// `_SC_CLK_TCK` with a conservative fallback for exotic hosts.
pub fn clock_ticks_per_second() -> u64 {
    // Safety: `sysconf` has no Rust-side preconditions and is safe to call
    // from any thread.
    let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
    if ticks > 0 { ticks as u64 } else { 100 }
}

/// Two-sample CPU meter for one VMM process.
///
/// The first sample only establishes a baseline. A different `starttime` means
/// the pid was recycled, so the sample is also reduced to a new baseline
/// instead of reporting a bogus percentage.
#[derive(Debug, Default)]
pub struct CpuMeter {
    previous: Option<(Instant, ProcStat)>,
}

impl CpuMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, now: Instant, stat: ProcStat) -> Option<f64> {
        self.observe_with_hertz(now, stat, clock_ticks_per_second())
    }

    /// Testable form with an explicit clock tick rate.
    pub fn observe_with_hertz(&mut self, now: Instant, stat: ProcStat, hertz: u64) -> Option<f64> {
        let previous = self.previous.replace((now, stat));
        let (previous_at, previous) = previous?;
        if previous.starttime != stat.starttime {
            return None;
        }
        let elapsed = now.saturating_duration_since(previous_at);
        if elapsed.is_zero() {
            return None;
        }
        let ticks = stat.total_ticks().saturating_sub(previous.total_ticks());
        Some(cpu_percent(ticks, elapsed, hertz))
    }
}

/// Continuous-idle state machine.
///
/// Any active probe resets the window. `cpu_percent == None` (unknown or not
/// sampled yet) is treated as active, so the timer cannot start from a single
/// CPU reading and never runs without a baseline.
#[derive(Debug, Clone)]
pub struct IdleTracker {
    timeout: Duration,
    cpu_threshold: f64,
    idle_since: Option<Instant>,
}

impl IdleTracker {
    pub fn new(timeout: Duration, cpu_threshold: f64) -> Self {
        Self {
            timeout,
            cpu_threshold,
            idle_since: None,
        }
    }

    /// Adopt a timeout/threshold from a re-read `vm.toml`.
    pub fn set_policy(&mut self, timeout: Duration, cpu_threshold: f64) {
        self.timeout = timeout;
        self.cpu_threshold = cpu_threshold;
    }

    pub fn reset(&mut self) {
        self.idle_since = None;
    }

    pub fn idle_since(&self) -> Option<Instant> {
        self.idle_since
    }

    /// Record one probe and return the idle duration once the timeout elapsed.
    ///
    /// `ssh_active` must be `true` when detection failed; callers treat
    /// uncertainty as activity.
    pub fn observe(
        &mut self,
        now: Instant,
        ssh_active: bool,
        cpu_percent: Option<f64>,
    ) -> Option<Duration> {
        // "Idle" means at or below the threshold; only a CPU reading *above*
        // it resets the window.
        let idle = !ssh_active && cpu_percent.is_some_and(|percent| percent <= self.cpu_threshold);
        if !idle {
            self.idle_since = None;
            return None;
        }
        let since = *self.idle_since.get_or_insert(now);
        let elapsed = now.saturating_duration_since(since);
        (elapsed >= self.timeout).then_some(elapsed)
    }
}

/// Is this process the internal idle worker?
pub fn requested() -> bool {
    requested_in(std::env::args_os())
}

fn requested_in(args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    args.into_iter()
        .nth(1)
        .is_some_and(|arg| arg == INTERNAL_ARG)
}

/// Entry point for the detached worker, called from `main`.
pub fn run_from_current_args() -> Result<()> {
    let vm = parse_args(std::env::args_os().skip(2)).context("invalid idle-suspend arguments")?;
    let config = Config::load()?;
    run_worker(&config, &vm)
}

fn parse_args(args: impl Iterator<Item = std::ffi::OsString>) -> Result<String> {
    let mut vm = None;
    let mut args = args.peekable();
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--vm") => {
                vm = Some(
                    args.next()
                        .context("missing value for --vm")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("VM name is not valid UTF-8"))?,
                );
            }
            _ => bail!("unknown idle-suspend argument {flag:?}"),
        }
    }
    let vm = vm.context("missing --vm")?;
    if vm.is_empty() {
        bail!("VM name must not be empty");
    }
    Ok(vm)
}

/// Does `pid` still run an idle-suspend worker?
pub fn process_matches(pid: u32, binary: &Path) -> bool {
    if !executable_matches(pid, binary) {
        return false;
    }
    let Ok(cmdline) = std::fs::read(format!("/proc/{pid}/cmdline")) else {
        return false;
    };
    cmdline
        .split(|byte| *byte == 0)
        .any(|arg| arg == INTERNAL_ARG.as_bytes())
}

/// Start the worker for a VM that is already running.
///
/// Returns the existing pid when a matching worker is still alive, `0` when
/// idle suspension is disabled, and otherwise the new pid. A stale pid file is
/// replaced. The child is left detached; a reaper thread avoids a zombie while
/// the parent (usually the TUI) is alive.
pub(crate) fn spawn(_config: &Config, vm: &VmConfig, paths: &VmPaths) -> Result<u32> {
    if !vm.suspend_on_idle {
        return Ok(0);
    }
    let exe =
        hegn_shared::process::current_exe().context("failed to locate the hegn executable")?;
    spawn_with(&exe, vm, paths)
}

/// Spawn the worker executable. Split out so tests can inject a short-lived
/// process instead of launching the real hegn binary.
fn spawn_with(exe: &Path, vm: &VmConfig, paths: &VmPaths) -> Result<u32> {
    if let Some(pid) = read_pid(&paths.idle_pid)
        && process_matches(pid, exe)
    {
        return Ok(pid);
    }
    let stderr = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&paths.idle_log)
        .with_context(|| format!("failed to open {}", paths.idle_log.display()))?;
    let mut child = Command::new(exe)
        .arg(INTERNAL_ARG)
        .arg("--vm")
        .arg(&vm.name)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::from(stderr))
        .spawn()
        .context("failed to spawn the idle-suspend worker")?;
    let pid = child.id();
    if let Err(err) = write_private(&paths.idle_pid, pid.to_string()) {
        // Without the pid file the worker cannot be stopped or replaced by
        // identity, so do not leak it.
        let _ = child.kill();
        let _ = child.wait();
        return Err(err).context("failed to record the idle-suspend pid");
    }
    reaper(child);
    Ok(pid)
}

fn reaper(mut child: std::process::Child) {
    let _ = std::thread::Builder::new()
        .name("hegn-idle-reaper".into())
        .spawn(move || {
            let _ = child.wait();
        });
}

/// Idle-suspend settings read from one VM's own `vm.toml`.
#[derive(Debug, Clone, Copy, PartialEq)]
struct IdlePolicy {
    enabled: bool,
    timeout: Duration,
    cpu_threshold: f64,
}

impl IdlePolicy {
    fn for_vm(vm: &VmConfig) -> Self {
        Self {
            enabled: vm.suspend_on_idle,
            timeout: Duration::from_secs(vm.idle_timeout_secs),
            cpu_threshold: f64::from(vm.idle_cpu_percent),
        }
    }
}

/// Loop until the VM is deleted, disabled, stopped or suspended.
///
/// The policy is re-read from `vm.toml` on every iteration so a worker spawned
/// by an older hegn, or one whose VM was reconfigured, obeys the current file.
/// Paused or stopped VMs never accumulate idle time; a vanished VMM ends the
/// worker instead of leaving it to probe a dead socket forever.
fn run_worker(config: &Config, name: &str) -> Result<()> {
    let store = VmStore::new(config);
    let registry = VmRegistry::new(config.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("failed to build the idle-suspend runtime")?;
    let mut meter = CpuMeter::new();
    let mut tracker = IdleTracker::new(SAMPLE_INTERVAL, 1.0);
    let mut logged_missing_ip = false;
    let mut logged_probe_error = false;

    loop {
        std::thread::sleep(SAMPLE_INTERVAL);

        let vm = match store.load(name) {
            Ok(vm) => vm,
            // The VM was deleted while it was running.
            Err(_) => return Ok(()),
        };
        let policy = IdlePolicy::for_vm(&vm);
        if !policy.enabled {
            return Ok(());
        }
        let manager = match registry.manager_by_name(name) {
            Ok(manager) => manager,
            Err(_) => return Ok(()),
        };
        if !manager.is_running() {
            return Ok(());
        }
        match runtime.block_on(manager.vm_info()) {
            Ok(info) if info.state == VmState::Running => {}
            // Paused/stopped guests must not accumulate idle time.
            Ok(_) => {
                tracker.reset();
                continue;
            }
            Err(_) => {
                if !manager.is_running() {
                    return Ok(());
                }
                tracker.reset();
                continue;
            }
        }
        tracker.set_policy(policy.timeout, policy.cpu_threshold);

        let paths = manager.paths();
        if super::update_lock::in_progress(&paths) {
            tracker.reset();
            continue;
        }
        let Some(session) = manager.session() else {
            tracker.reset();
            continue;
        };
        let Some(guest_ip) = session.guest_ip else {
            if !logged_missing_ip {
                append_event_log(
                    &paths.event_log,
                    "idle: the session records no guest IP; automatic suspension stays disabled \
                     for this boot",
                );
                logged_missing_ip = true;
            }
            tracker.reset();
            continue;
        };
        let ssh_active = match ssh_activity(guest_ip) {
            Ok(active) => active,
            Err(err) => {
                // A probe failure is uncertainty, and uncertainty is activity.
                if !logged_probe_error {
                    append_event_log(
                        &paths.event_log,
                        &format!(
                            "idle: cannot inspect host TCP connections ({err:#}); treating the VM \
                             as active"
                        ),
                    );
                    logged_probe_error = true;
                }
                true
            }
        };
        let now = Instant::now();
        let cpu = sample_cpu(session.vm_pid, &mut meter, now);
        let Some(idle) = tracker.observe(now, ssh_active, cpu) else {
            continue;
        };

        // Re-acquire the update lock as a guard for the suspend itself so an
        // update cannot start between the probe above and suspending the VM.
        let _update_guard = match super::update_lock::acquire_shared(&paths) {
            Ok(Some(guard)) => guard,
            Ok(None) => {
                tracker.reset();
                continue;
            }
            Err(err) => {
                append_event_log(
                    &paths.event_log,
                    &format!("idle: suspend skipped, cannot lock updates: {err:#}"),
                );
                tracker.reset();
                continue;
            }
        };
        let seconds = idle.as_secs();
        append_event_log(
            &paths.event_log,
            &format!(
                "idle: suspend triggered by {}s without an SSH session and host CPU at or below {}%",
                seconds, policy.cpu_threshold
            ),
        );
        match manager.suspend_blocking(SuspendReason::Idle) {
            Ok(()) => {
                remove_pid_file(&paths);
                return Ok(());
            }
            Err(err) => {
                append_event_log(
                    &paths.event_log,
                    &format!("idle: suspend failed, will retry later: {err:#}"),
                );
                tracker.reset();
            }
        }
    }
}

/// Read the established SSH sessions to `guest_ip` from the host TCP tables.
pub(super) fn ssh_activity(guest_ip: Ipv4Addr) -> std::io::Result<bool> {
    let tcp4 = read_to_string_bounded(Path::new("/proc/net/tcp"), 1024 * 1024)?;
    // IPv6 is optional: an unreadable table cannot hide a control-TAP IPv4
    // connection, so only the IPv4 failure is fatal.
    let tcp6 = read_to_string_bounded(Path::new("/proc/net/tcp6"), 1024 * 1024).unwrap_or_default();
    Ok(has_ssh_session(&tcp4, &tcp6, guest_ip))
}

pub(super) fn sample_cpu(pid: u32, meter: &mut CpuMeter, now: Instant) -> Option<f64> {
    if pid == 0 {
        return None;
    }
    let path = format!("/proc/{pid}/stat");
    let raw = read_to_string_bounded(Path::new(&path), 4096).ok()?;
    let stat = parse_proc_stat(&raw)?;
    meter.observe(now, stat)
}

/// Remove the pid file after a successful suspend.
fn remove_pid_file(paths: &VmPaths) {
    match std::fs::remove_file(&paths.idle_pid) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => append_event_log(
            &paths.event_log,
            &format!("idle: could not remove {}: {err}", paths.idle_pid.display()),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TCP_HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode";

    fn stat_line(utime: u64, stime: u64, starttime: u64) -> String {
        format!(
            "4242 (cloud hypervisor (guest)) S 1 4242 4242 0 -1 4194560 100 0 0 0 \
             {utime} {stime} 0 0 20 0 1 0 {starttime} 0 0"
        )
    }

    fn stat(utime: u64, stime: u64, starttime: u64) -> ProcStat {
        ProcStat {
            utime,
            stime,
            starttime,
        }
    }

    #[test]
    fn parses_established_ipv4_connections_only() {
        let raw = format!(
            "{TCP_HEADER}\n\
             0: 0100007F:C350 0200D60A:0016 01 00000000:00000000 02:000004E6 00000000 1000 0 4242 1\n\
             1: 0100007F:C351 0200D60A:0016 06 00000000:00000000 03:00000000 00000000 0 0 0 3\n\
             2: 0100007F:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 0 1"
        );
        let peers = established_peers(&raw);
        assert_eq!(
            peers,
            vec![TcpPeer {
                address: IpAddr::V4(Ipv4Addr::new(10, 214, 0, 2)),
                port: 22,
            }]
        );
        assert!(has_ssh_session(&raw, "", Ipv4Addr::new(10, 214, 0, 2)));
        assert!(!has_ssh_session(&raw, "", Ipv4Addr::new(10, 214, 0, 3)));
    }

    #[test]
    fn ssh_detects_ipv4_mapped_ipv6_peers() {
        let raw = format!(
            "{TCP_HEADER}\n\
             0: 00000000000000000000000001000000:C350 0000000000000000FFFF00000200D60A:0016 01 00000000:00000000 00:00000000 00000000 0 0 1 1"
        );
        assert_eq!(
            established_peers(&raw)[0].address,
            IpAddr::V6("::ffff:10.214.0.2".parse().unwrap())
        );
        assert!(has_ssh_session("", &raw, Ipv4Addr::new(10, 214, 0, 2)));
        assert!(!has_ssh_session("", &raw, Ipv4Addr::new(10, 214, 0, 3)));
    }

    #[test]
    fn non_established_connections_are_not_ssh_sessions() {
        let raw = format!(
            "{TCP_HEADER}\n\
             0: 0100007F:C350 0200D60A:0016 06 00000000:00000000 03:00000000 00000000 0 0 0 3\n\
             1: 0100007F:0016 00000000:0000 0A 00000000:00000000 00:00000000 00000000 0 0 0 1"
        );
        assert!(!has_ssh_session(&raw, "", Ipv4Addr::new(10, 214, 0, 2)));
    }

    #[test]
    fn ssh_requires_port_22_on_the_guest() {
        let raw = format!(
            "{TCP_HEADER}\n\
             0: 0100007F:C350 0200D60A:0015 01 00000000:00000000 02:00000000 00000000 0 0 1 1"
        );
        assert!(!has_ssh_session(&raw, "", Ipv4Addr::new(10, 214, 0, 2)));
    }

    #[test]
    fn parses_ipv6_little_endian_words() {
        let raw = format!(
            "{TCP_HEADER}\n\
             0: 00000000000000000000000001000000:C350 00000000000000000000000001000000:0016 01 00000000:00000000 00:00000000 00000000 0 0 1 1"
        );
        assert_eq!(
            established_peers(&raw),
            vec![TcpPeer {
                address: IpAddr::V6("::1".parse().unwrap()),
                port: 22,
            }]
        );

        let global = format!(
            "{TCP_HEADER}\n\
             0: 000000FD000000000000000001000000:C350 000000FD000000000000000001000000:0016 01 00000000:00000000 00:00000000 00000000 0 0 1 1"
        );
        assert_eq!(
            established_peers(&global)[0].address,
            IpAddr::V6("fd00::1".parse().unwrap())
        );
    }

    #[test]
    fn malformed_tcp_lines_are_ignored() {
        let raw = format!(
            "{TCP_HEADER}\n\
             \n\
             garbage\n\
             0:\n\
             0: only-one-field\n\
             0: a b ZZ\n\
             0: a b 01\n\
             0: a 0200D60A 01\n\
             0: a 0200D60A:ZZZZ 01\n\
             0: a 0200D60A:0016 01 extra\n\
             0: a 0200D60A:0016 01"
        );
        // Only the last two lines carry a well-formed remote address and the
        // ESTABLISHED state; every other line must be skipped, not panic.
        assert_eq!(established_peers(&raw).len(), 2);
        assert_eq!(established_peers(""), Vec::new());
    }

    #[test]
    fn proc_stat_handles_spaces_and_parentheses_in_the_command() {
        let raw = stat_line(1234, 567, 987_654);
        assert_eq!(parse_proc_stat(&raw), Some(stat(1234, 567, 987_654)));
        assert_eq!(parse_proc_stat(&raw).unwrap().total_ticks(), 1801);
    }

    #[test]
    fn proc_stat_rejects_malformed_lines() {
        assert_eq!(parse_proc_stat(""), None);
        assert_eq!(parse_proc_stat("garbage"), None);
        assert_eq!(parse_proc_stat("1 (no closing parent"), None);
        assert_eq!(parse_proc_stat("1 (short) S 1 2 3"), None);
        assert_eq!(
            parse_proc_stat("1 (x) S 1 2 3 4 5 6 7 8 9 10 not-a-number 12 0 0 20 0 1 0 30 0 0"),
            None
        );
    }

    #[test]
    fn cpu_percent_is_relative_to_one_core() {
        assert_eq!(cpu_percent(100, Duration::from_secs(1), 100), 100.0);
        assert_eq!(cpu_percent(50, Duration::from_secs(1), 100), 50.0);
        // A four-vCPU guest at full load reports 400%.
        assert_eq!(cpu_percent(400, Duration::from_secs(1), 100), 400.0);
        assert_eq!(cpu_percent(100, Duration::ZERO, 100), 0.0);
        assert_eq!(cpu_percent(100, Duration::from_secs(1), 0), 0.0);
    }

    #[test]
    fn the_first_cpu_sample_only_establishes_a_baseline() {
        let mut meter = CpuMeter::new();
        let start = Instant::now();
        assert_eq!(meter.observe_with_hertz(start, stat(100, 0, 7), 100), None);
        assert_eq!(
            meter.observe_with_hertz(start + Duration::from_secs(1), stat(150, 0, 7), 100),
            Some(50.0)
        );
    }

    #[test]
    fn a_recycled_pid_restarts_the_cpu_baseline() {
        let mut meter = CpuMeter::new();
        let start = Instant::now();
        assert_eq!(
            meter.observe_with_hertz(start, stat(10_000, 0, 7), 100),
            None
        );
        // Same pid number, different starttime: a different process.
        assert_eq!(
            meter.observe_with_hertz(start + Duration::from_secs(1), stat(50_000, 0, 8), 100),
            None
        );
        // The recycled process is now the baseline.
        assert_eq!(
            meter.observe_with_hertz(start + Duration::from_secs(2), stat(50_100, 0, 8), 100),
            Some(100.0)
        );
    }

    #[test]
    fn a_zero_length_interval_is_unknown() {
        let mut meter = CpuMeter::new();
        let now = Instant::now();
        meter.observe_with_hertz(now, stat(10, 0, 1), 100);
        assert_eq!(meter.observe_with_hertz(now, stat(20, 0, 1), 100), None);
    }

    #[test]
    fn the_tracker_requires_the_full_timeout() {
        let t0 = Instant::now();
        let mut tracker = IdleTracker::new(Duration::from_secs(60), 5.0);
        assert_eq!(tracker.observe(t0, false, Some(0.0)), None);
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(59), false, Some(0.0)),
            None
        );
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(60), false, Some(0.0)),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn ssh_activity_resets_the_timer() {
        let t0 = Instant::now();
        let mut tracker = IdleTracker::new(Duration::from_secs(60), 5.0);
        assert_eq!(tracker.observe(t0, false, Some(0.0)), None);
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(30), true, Some(0.0)),
            None
        );
        assert_eq!(tracker.idle_since(), None);
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(90), false, Some(0.0)),
            None,
            "the window restarts at the first idle sample after SSH"
        );
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(150), false, Some(0.0)),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn cpu_at_the_threshold_is_idle_but_above_it_resets() {
        let t0 = Instant::now();
        let mut tracker = IdleTracker::new(Duration::from_secs(60), 5.0);
        assert_eq!(tracker.observe(t0, false, Some(4.9)), None);
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(30), false, Some(5.0)),
            None,
            "the threshold itself is still idle"
        );
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(60), false, Some(5.1)),
            None,
            "a reading above the threshold is activity"
        );
        assert_eq!(tracker.idle_since(), None);
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(90), false, Some(0.0)),
            None
        );
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(150), false, Some(0.0)),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn unknown_cpu_counts_as_active_and_needs_two_samples() {
        let t0 = Instant::now();
        let mut tracker = IdleTracker::new(Duration::from_secs(60), 5.0);
        // First (baseline) sample is unknown.
        assert_eq!(tracker.observe(t0, false, None), None);
        assert_eq!(tracker.idle_since(), None);
        // A later baseline cannot backdate the window.
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(600), false, Some(0.0)),
            None
        );
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(660), false, Some(0.0)),
            Some(Duration::from_secs(60))
        );
    }

    #[test]
    fn reset_drops_a_running_window() {
        let t0 = Instant::now();
        let mut tracker = IdleTracker::new(Duration::from_secs(60), 5.0);
        tracker.observe(t0, false, Some(0.0));
        tracker.reset();
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(100), false, Some(0.0)),
            None
        );
    }

    #[test]
    fn set_policy_adopts_a_new_timeout() {
        let t0 = Instant::now();
        let mut tracker = IdleTracker::new(Duration::from_secs(600), 5.0);
        tracker.observe(t0, false, Some(0.0));
        tracker.set_policy(Duration::from_secs(30), 5.0);
        assert_eq!(
            tracker.observe(t0 + Duration::from_secs(30), false, Some(0.0)),
            Some(Duration::from_secs(30))
        );
    }

    #[test]
    fn requested_matches_only_the_internal_argument() {
        let args = |values: &[&str]| {
            values
                .iter()
                .map(std::ffi::OsString::from)
                .collect::<Vec<_>>()
                .into_iter()
        };
        assert!(requested_in(args(&["/usr/bin/hegn", INTERNAL_ARG])));
        assert!(!requested_in(args(&["/usr/bin/hegn", "__autosnapshot"])));
        assert!(!requested_in(args(&["/usr/bin/hegn"])));
        assert!(!requested_in(args(&[INTERNAL_ARG])));
    }

    fn args_from(values: &[&str]) -> Result<String> {
        parse_args(values.iter().map(std::ffi::OsString::from))
    }

    #[test]
    fn parses_the_vm_argument_and_rejects_unknown_or_missing_values() {
        assert_eq!(args_from(&["--vm", "demo"]).unwrap(), "demo");
        assert!(args_from(&[]).is_err());
        assert!(args_from(&["--vm"]).is_err());
        assert!(args_from(&["--vm", ""]).is_err());
        assert!(args_from(&["--unknown", "demo"]).is_err());
    }

    #[test]
    fn process_match_requires_the_internal_argument() {
        let exe = std::env::current_exe().unwrap();
        assert!(!process_matches(std::process::id(), &exe));
        assert!(!process_matches(4_000_000_000, &exe));
    }

    #[test]
    fn spawn_is_a_noop_when_idle_suspend_is_disabled() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let mut vm = manager.vm().clone();
        vm.suspend_on_idle = false;
        let paths = manager.paths();
        assert_eq!(spawn(manager.config(), &vm, &paths).unwrap(), 0);
        assert!(!paths.idle_pid.exists());
    }

    #[test]
    fn spawn_records_a_pid_when_idle_suspend_is_enabled() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let mut vm = manager.vm().clone();
        vm.suspend_on_idle = true;
        let paths = manager.paths();
        paths.ensure().unwrap();

        let exe = std::env::current_exe().unwrap();
        let pid = spawn_with(&exe, &vm, &paths).unwrap();
        assert!(pid > 0);
        assert_eq!(read_pid(&paths.idle_pid), Some(pid));
    }

    #[test]
    fn the_policy_comes_from_the_vm() {
        let vm = VmConfig {
            suspend_on_idle: true,
            idle_timeout_secs: 600,
            idle_cpu_percent: 7,
            ..VmConfig::default()
        };
        let policy = IdlePolicy::for_vm(&vm);
        assert!(policy.enabled);
        assert_eq!(policy.timeout, Duration::from_secs(600));
        assert_eq!(policy.cpu_threshold, 7.0);

        let disabled = VmConfig {
            suspend_on_idle: false,
            ..vm
        };
        assert!(!IdlePolicy::for_vm(&disabled).enabled);
    }

    #[test]
    fn removing_a_missing_pid_file_is_not_an_error() {
        use crate::manager::test_support::{config_with_assets, manager};

        let dir = tempfile::tempdir().unwrap();
        let manager = manager(config_with_assets(dir.path()), dir.path());
        let paths = manager.paths();
        paths.ensure().unwrap();
        remove_pid_file(&paths);
        std::fs::write(&paths.idle_pid, b"123").unwrap();
        remove_pid_file(&paths);
        assert!(!paths.idle_pid.exists());
    }
}
