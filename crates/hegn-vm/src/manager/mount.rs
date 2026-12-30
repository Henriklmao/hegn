//! SSHFS mounts of a running guest's filesystem.
//!
//! The guest is mounted read-write over the same per-VM control TAP and SSH
//! identity used by `hegn attach`: only the per-VM Ed25519 key is offered, the
//! host's `ssh_config` is ignored (`-F /dev/null`) and agent/port forwarding are
//! disabled. Mountpoints live in the private per-user runtime directory when
//! available and fall back to `<vms_dir>/<vm>/run/mnt`.
//!
//! Mount state is read from `/proc/self/mountinfo`; a `fuse.sshfs` entry whose
//! mountpoint cannot be stat'ed (for example `ENOTCONN` after the guest died)
//! is reported as [`MountState::Stale`] and lazily unmounted before a remount.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

use hegn_config::Config;
use hegn_config::vm::{SshUser, VmConfig};
use hegn_session::ssh::{SshIdentity, SshTarget};

use super::paths::VmPaths;
use super::session::SessionRecord;

/// Default OpenSSH-compatible mount options for `sshfs`.
const MOUNTINFO_PATH: &str = "/proc/self/mountinfo";
const SSHFS_FS_TYPE: &str = "fuse.sshfs";
const RUNTIME_MOUNT_SUBDIR: &str = "hegn/mnt";

/// Whether a mountpoint currently has a live, dead or no SSHFS mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MountState {
    NotMounted,
    Mounted,
    Stale,
}

/// Program paths used by the mount engine.
///
/// Tests inject fake executables here instead of relying on FUSE or SSH.
#[derive(Debug, Clone)]
struct MountTools {
    ssh: PathBuf,
    sshfs: PathBuf,
    fusermount3: PathBuf,
    fusermount: PathBuf,
    umount: PathBuf,
}

impl Default for MountTools {
    fn default() -> Self {
        Self {
            ssh: PathBuf::from("ssh"),
            sshfs: PathBuf::from("sshfs"),
            fusermount3: PathBuf::from("fusermount3"),
            fusermount: PathBuf::from("fusermount"),
            umount: PathBuf::from("umount"),
        }
    }
}

/// Injectable system inputs for the mount engine.
#[derive(Debug, Clone)]
struct MountBackend {
    tools: MountTools,
    mountinfo: PathBuf,
    runtime_dir: Option<PathBuf>,
}

impl MountBackend {
    fn system() -> Self {
        Self {
            tools: MountTools::default(),
            mountinfo: PathBuf::from(MOUNTINFO_PATH),
            runtime_dir: runtime_dir_from_env(),
        }
    }
}

fn runtime_dir_from_env() -> Option<PathBuf> {
    let value = std::env::var_os("XDG_RUNTIME_DIR")?;
    if value.is_empty() {
        return None;
    }
    validated_runtime_dir(Path::new(&value))
}

/// Accept `path` as `XDG_RUNTIME_DIR` only when it is an absolute real
/// directory owned by the current user with mode `0700`.
fn validated_runtime_dir(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let metadata = fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if metadata.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        if metadata.permissions().mode() & 0o7777 != 0o700 {
            return None;
        }
    }
    Some(path.to_path_buf())
}

/// Resolve the mountpoint for `vm`.
///
/// The primary location is `$XDG_RUNTIME_DIR/hegn/mnt/<vm>`; without an
/// absolute runtime directory the fallback `<vms_dir>/<vm>/run/mnt` is used.
/// The VM name is validated as a single safe path component, but no directory
/// is created here.
pub fn mountpoint(config: &Config, vm: &str) -> Result<PathBuf> {
    let runtime = runtime_dir_from_env();
    resolve_mountpoint(config, vm, runtime.as_deref())
}

fn resolve_mountpoint(config: &Config, vm: &str, runtime_dir: Option<&Path>) -> Result<PathBuf> {
    hegn_config::vm::validate_name(vm)
        .with_context(|| format!("invalid VM name {vm:?} for SSHFS mountpoint"))?;
    if let Some(runtime) = runtime_dir.filter(|path| path.is_absolute()) {
        return Ok(runtime.join(RUNTIME_MOUNT_SUBDIR).join(vm));
    }
    Ok(config.vms_dir.join(vm).join("run").join("mnt"))
}

/// Ensure `mountpoint` exists as a private (`0700`) real directory.
///
/// A symlinked or non-directory mountpoint is refused instead of followed. The
/// parent prefix (`.../hegn/mnt` or `.../run`) is created privately after
/// checking its parent and grandparent for symlinks, so a pre-created
/// symlinked `hegn` directory cannot be followed.
fn ensure_mountpoint(mountpoint: &Path) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(mountpoint) {
        if metadata.file_type().is_symlink() {
            bail!(
                "refusing symlinked SSHFS mountpoint {}",
                mountpoint.display()
            );
        }
        if !metadata.is_dir() {
            bail!(
                "refusing SSHFS mountpoint {}: not a directory",
                mountpoint.display()
            );
        }
    }
    if let Some(parent) = mountpoint
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
    {
        reject_symlinked_ancestors(parent)?;
        hegn_shared::fs::create_private_dir(parent).with_context(|| {
            format!(
                "failed to create SSHFS mountpoint directory {}",
                parent.display()
            )
        })?;
    }
    hegn_shared::fs::create_private_dir(mountpoint)
        .with_context(|| format!("failed to create SSHFS mountpoint {}", mountpoint.display()))
}

/// Reject symlinked or non-directory ancestors at `parent` and
/// `parent.parent()`, before any private parent directory is created.
fn reject_symlinked_ancestors(parent: &Path) -> Result<()> {
    let mut current = Some(parent);
    for _ in 0..2 {
        let Some(path) = current.filter(|path| !path.as_os_str().is_empty()) else {
            break;
        };
        match fs::symlink_metadata(path) {
            Ok(metadata) if metadata.file_type().is_symlink() => bail!(
                "refusing symlinked SSHFS mountpoint parent {}",
                path.display()
            ),
            Ok(metadata) if !metadata.is_dir() => bail!(
                "refusing SSHFS mountpoint parent {}: not a directory",
                path.display()
            ),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!(
                        "failed to inspect SSHFS mountpoint parent {}",
                        path.display()
                    )
                });
            }
        }
        current = path.parent();
    }
    Ok(())
}

/// Refuse a symlinked leaf mountpoint before reading mount state.
///
/// Errors from probing a stale FUSE mount (`ENOTCONN`/`EIO`/`ESTALE`) pass
/// through because those paths are not symlinks and `mount_state_from` must
/// classify them as [`MountState::Stale`].
fn reject_symlinked_mountpoint(mountpoint: &Path) -> Result<()> {
    match fs::symlink_metadata(mountpoint) {
        Ok(metadata) if metadata.file_type().is_symlink() => bail!(
            "refusing symlinked SSHFS mountpoint {}",
            mountpoint.display()
        ),
        Ok(_) => Ok(()),
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                || matches!(
                    error.raw_os_error(),
                    Some(libc::ENOTCONN) | Some(libc::EIO) | Some(libc::ESTALE)
                ) =>
        {
            Ok(())
        }
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to inspect SSHFS mountpoint {}",
                mountpoint.display()
            )
        }),
    }
}

/// Current mount state of `mountpoint` from `/proc/self/mountinfo`.
pub fn mount_state(mountpoint: &Path) -> MountState {
    mount_state_from(mountpoint, Path::new(MOUNTINFO_PATH))
}

fn mount_state_from(mountpoint: &Path, mountinfo: &Path) -> MountState {
    let listed = is_sshfs_mounted_in(mountpoint, mountinfo);
    classify_mount_state(listed, fs::metadata(mountpoint).map(|_| ()))
}

fn classify_mount_state(listed: bool, probe: io::Result<()>) -> MountState {
    if !listed {
        MountState::NotMounted
    } else if probe.is_ok() {
        MountState::Mounted
    } else {
        // `ENOTCONN`/`EIO`/`ESTALE` (or a vanished mountpoint) all mean the
        // fuse entry is still in mountinfo but the filesystem is dead.
        MountState::Stale
    }
}

fn is_sshfs_mounted_in(mountpoint: &Path, mountinfo: &Path) -> bool {
    let Ok(contents) = fs::read(mountinfo) else {
        return false;
    };
    path_matches_sshfs_mount(&contents, mountpoint)
}

fn path_matches_sshfs_mount(contents: &[u8], mountpoint: &Path) -> bool {
    let mut candidates = Vec::with_capacity(2);
    candidates.push(os_bytes(mountpoint.as_os_str()).into_owned());
    let leaf_is_symlink = fs::symlink_metadata(mountpoint)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false);
    if !leaf_is_symlink && let Ok(canonical) = fs::canonicalize(mountpoint) {
        let canonical = os_bytes(canonical.as_os_str()).into_owned();
        if !candidates.contains(&canonical) {
            candidates.push(canonical);
        }
    } else if let (Some(parent), Some(name)) = (mountpoint.parent(), mountpoint.file_name())
        && let Ok(canonical_parent) = fs::canonicalize(parent)
    {
        // A dead mountpoint cannot be canonicalized itself; resolve its parent
        // so a symlinked state/runtime prefix still matches mountinfo. Never
        // canonicalize a symlinked leaf: that would follow the symlink target.
        let candidate = canonical_parent.join(name);
        let candidate = os_bytes(candidate.as_os_str()).into_owned();
        if !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    }
    contents
        .split(|byte| *byte == b'\n')
        .filter_map(parse_mountinfo_line)
        .any(|entry| {
            entry.fs_type == SSHFS_FS_TYPE.as_bytes()
                && candidates
                    .iter()
                    .any(|candidate| candidate.as_slice() == entry.mountpoint.as_slice())
        })
}

fn os_bytes(value: &OsStr) -> std::borrow::Cow<'_, [u8]> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::borrow::Cow::Borrowed(value.as_bytes())
    }
    #[cfg(not(unix))]
    {
        std::borrow::Cow::Owned(value.to_string_lossy().into_owned().into_bytes())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct MountInfoEntry {
    mountpoint: Vec<u8>,
    fs_type: Vec<u8>,
}

/// Parse one `/proc/self/mountinfo` line.
///
/// Fields 1-5 are ids, device, root and mountpoint; optional fields follow
/// until `-`, then the filesystem type and source. Only field 5 needs octal
/// unescaping (`\040` space, `\011` tab, `\012` newline, `\134` backslash).
fn parse_mountinfo_line(line: &[u8]) -> Option<MountInfoEntry> {
    let mut fields = line
        .split(|byte| *byte == b' ')
        .filter(|field| !field.is_empty());
    let _mount_id = fields.next()?;
    let _parent_id = fields.next()?;
    let _major_minor = fields.next()?;
    let _root = fields.next()?;
    let mountpoint = fields.next()?;
    let mut separator = false;
    for field in fields.by_ref() {
        if field == b"-" {
            separator = true;
            break;
        }
    }
    if !separator {
        return None;
    }
    let fs_type = fields.next()?;
    Some(MountInfoEntry {
        mountpoint: unescape_mountinfo_path(mountpoint),
        fs_type: fs_type.to_vec(),
    })
}

fn unescape_mountinfo_path(input: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len());
    let mut index = 0;
    while index < input.len() {
        let rest = &input[index..];
        if rest.len() >= 4
            && rest[0] == b'\\'
            && rest[1..4].iter().all(|byte| (b'0'..=b'7').contains(byte))
            && let Ok(value) = u8::try_from(
                u16::from(rest[1] - b'0') * 64
                    + u16::from(rest[2] - b'0') * 8
                    + u16::from(rest[3] - b'0'),
            )
        {
            output.push(value);
            index += 4;
        } else {
            output.push(input[index]);
            index += 1;
        }
    }
    output
}

/// Mount the running `vm`'s guest filesystem and return the mountpoint.
///
/// The identity is loaded, never regenerated. The session endpoint is
/// validated against the current VM config before any SSH connection, and a
/// readiness probe surfaces boot/auth failures as [`hegn_session::ssh::SshError`].
pub fn mount_vm(config: &Config, vm: &VmConfig) -> Result<PathBuf> {
    mount_vm_with(config, vm, &MountBackend::system())
}

fn mount_vm_with(config: &Config, vm: &VmConfig, backend: &MountBackend) -> Result<PathBuf> {
    let mountpoint = resolve_mountpoint(config, &vm.name, backend.runtime_dir.as_deref())?;
    reject_symlinked_mountpoint(&mountpoint)?;

    match mount_state_from(&mountpoint, &backend.mountinfo) {
        MountState::Mounted => return Ok(mountpoint),
        MountState::Stale => {
            unmount_mountpoint(&mountpoint, true, backend)?;
            if mount_state_from(&mountpoint, &backend.mountinfo) != MountState::NotMounted {
                bail!(
                    "stale SSHFS mount at {} could not be removed",
                    mountpoint.display()
                );
            }
        }
        MountState::NotMounted => {}
    }

    // `load` never regenerates a key: a missing identity means the guest does
    // not know any replacement key and the user must re-provision the VM.
    let identity = SshIdentity::new(&config.vms_dir, &vm.name);
    identity.load()?;

    let session = load_session(config, vm)?;
    let (guest_ip, ssh_user) = validated_session_endpoint(config, vm, &session)?;
    let target = SshTarget::new(
        &vm.name,
        guest_ip,
        &ssh_user,
        identity.key().to_path_buf(),
        identity.known_hosts().to_path_buf(),
    )?;

    // Surface boot/auth problems before spawning the FUSE daemon.
    target.probe_with_program(&backend.tools.ssh)?;

    ensure_mountpoint(&mountpoint)?;
    let mut command = Command::new(&backend.tools.sshfs);
    command.args(sshfs_args(&target, &mountpoint));
    command.stdin(Stdio::null());
    let output = run_tool(&mut command)
        .with_context(|| format!("failed to run {}", backend.tools.sshfs.display()))?;
    if !output.status.success() {
        bail!(
            "sshfs failed to mount {}: {}",
            mountpoint.display(),
            stderr_detail(&output.stderr, output.status.to_string())
        );
    }
    Ok(mountpoint)
}

/// Unmount the guest filesystem for `vm`.
///
/// Prefers `fusermount3`, then `fusermount`, then `umount`; with `lazy`, the
/// detached variants (`-z` for fusermount, `-l` for umount) are used. A stale
/// mount is always lazily unmounted. A VM that is not mounted is a cheap no-op
/// that never creates a mountpoint directory.
pub fn unmount_vm(config: &Config, vm: &str, lazy: bool) -> Result<()> {
    unmount_vm_with(config, vm, lazy, &MountBackend::system())
}

fn unmount_vm_with(config: &Config, vm: &str, lazy: bool, backend: &MountBackend) -> Result<()> {
    let mountpoint = resolve_mountpoint(config, vm, backend.runtime_dir.as_deref())?;
    reject_symlinked_mountpoint(&mountpoint)?;
    let state = mount_state_from(&mountpoint, &backend.mountinfo);
    if state == MountState::NotMounted {
        remove_mountpoint_dir_if_empty(&mountpoint)?;
        return Ok(());
    }
    let lazy = lazy || state == MountState::Stale;
    unmount_mountpoint(&mountpoint, lazy, backend)?;
    let after = mount_state_from(&mountpoint, &backend.mountinfo);
    if after != MountState::NotMounted {
        bail!(
            "SSHFS mount at {} is still present after unmount",
            mountpoint.display()
        );
    }
    remove_mountpoint_dir_if_empty(&mountpoint)?;
    Ok(())
}

fn unmount_mountpoint(mountpoint: &Path, lazy: bool, backend: &MountBackend) -> Result<()> {
    let fusermount_args: Vec<OsString> = if lazy {
        vec!["-u".into(), "-z".into(), mountpoint.into()]
    } else {
        vec!["-u".into(), mountpoint.into()]
    };
    let umount_args: Vec<OsString> = if lazy {
        vec!["-l".into(), mountpoint.into()]
    } else {
        vec![mountpoint.into()]
    };
    let attempts: [(&Path, Vec<OsString>); 3] = [
        (backend.tools.fusermount3.as_path(), fusermount_args.clone()),
        (backend.tools.fusermount.as_path(), fusermount_args),
        (backend.tools.umount.as_path(), umount_args),
    ];

    let mut failures = Vec::new();
    for (program, args) in attempts {
        let mut command = Command::new(program);
        command.args(&args).stdin(Stdio::null());
        match run_tool(&mut command) {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => failures.push(format!(
                "{}: {}",
                program.display(),
                stderr_detail(&output.stderr, output.status.to_string())
            )),
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    || error.raw_os_error() == Some(libc::ENOENT) =>
            {
                failures.push(format!("{}: not found", program.display()));
            }
            Err(error) => failures.push(format!("{}: {error}", program.display())),
        }
    }
    bail!(
        "could not unmount {} (tried fusermount3, fusermount, umount): {}",
        mountpoint.display(),
        failures.join("; ")
    )
}

fn remove_mountpoint_dir_if_empty(mountpoint: &Path) -> Result<()> {
    let metadata = match fs::symlink_metadata(mountpoint) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| {
                format!(
                    "failed to inspect SSHFS mountpoint {}",
                    mountpoint.display()
                )
            });
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Ok(());
    }
    let mut entries = fs::read_dir(mountpoint)
        .with_context(|| format!("failed to read mountpoint {}", mountpoint.display()))?;
    if entries.next().is_some() {
        return Ok(());
    }
    match fs::remove_dir(mountpoint) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error)
            .with_context(|| format!("failed to remove mountpoint {}", mountpoint.display())),
    }
}

/// Resolve the path to open inside a mounted guest filesystem.
///
/// An explicit `guest_subpath` has leading slashes stripped and any `..`
/// component rejected. Symlinks at the mountpoint leaf or in any path component
/// below it are refused because the guest controls the remote filesystem and
/// could point them at host paths. Without an explicit path (or for an empty
/// one), the mounted `/projects` directory is preferred when it is a real
/// directory, otherwise the filesystem root at `mountpoint`.
pub fn resolve_open_path(mountpoint: &Path, guest_subpath: Option<&str>) -> Result<PathBuf> {
    refuse_symlinked_mountpoint(mountpoint)?;
    let canonical_mountpoint = fs::canonicalize(mountpoint).ok();

    if let Some(subpath) = guest_subpath.map(str::trim).filter(|path| !path.is_empty()) {
        if subpath.contains('\0') {
            bail!("guest path contains a NUL byte");
        }
        let trimmed = subpath.trim_start_matches('/');
        let mut relative = PathBuf::new();
        for component in Path::new(trimmed).components() {
            match component {
                Component::Normal(part) => relative.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    bail!("refusing guest path with '..' component: {subpath}");
                }
                Component::RootDir | Component::Prefix(_) => {
                    bail!("refusing escaping absolute guest path: {subpath}");
                }
            }
        }
        if relative.as_os_str().is_empty() {
            return Ok(mountpoint.to_path_buf());
        }
        reject_symlinked_guest_components(mountpoint, &relative, subpath)?;
        let candidate = mountpoint.join(relative);
        verify_inside_mountpoint(
            mountpoint,
            canonical_mountpoint.as_deref(),
            &candidate,
            subpath,
        )?;
        return Ok(candidate);
    }

    let projects = mountpoint.join("projects");
    match fs::symlink_metadata(&projects) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!(
                "refusing symlinked guest path /projects: {} is a symlink",
                projects.display()
            );
        }
        Ok(metadata) if metadata.is_dir() => {
            verify_inside_mountpoint(
                mountpoint,
                canonical_mountpoint.as_deref(),
                &projects,
                "/projects",
            )?;
            Ok(projects)
        }
        Ok(_) => Ok(mountpoint.to_path_buf()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(mountpoint.to_path_buf()),
        Err(error) => Err(error)
            .with_context(|| format!("failed to inspect guest path {}", projects.display())),
    }
}

/// Refuse a symlinked leaf mountpoint and any non-directory mountpoint.
fn refuse_symlinked_mountpoint(mountpoint: &Path) -> Result<()> {
    match fs::symlink_metadata(mountpoint) {
        Ok(metadata) if metadata.file_type().is_symlink() => bail!(
            "refusing symlinked SSHFS mountpoint {}",
            mountpoint.display()
        ),
        Ok(metadata) if !metadata.is_dir() => bail!(
            "refusing SSHFS mountpoint {}: not a directory",
            mountpoint.display()
        ),
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| {
            format!(
                "failed to inspect SSHFS mountpoint {}",
                mountpoint.display()
            )
        }),
    }
}

/// Reject any existing component of `relative` below `mountpoint` that is a
/// symlink. Missing components end the walk because nothing deeper can exist.
fn reject_symlinked_guest_components(
    mountpoint: &Path,
    relative: &Path,
    display: &str,
) -> Result<()> {
    let mut prefix = mountpoint.to_path_buf();
    for component in relative.components() {
        let Component::Normal(part) = component else {
            continue;
        };
        prefix.push(part);
        match fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                bail!(
                    "refusing symlinked guest path {display}: {} is a symlink",
                    prefix.display()
                );
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("failed to inspect guest path {}", prefix.display()));
            }
        }
    }
    Ok(())
}

/// Defense in depth: if `candidate` resolves, its canonical path must stay
/// inside the canonical mountpoint.
fn verify_inside_mountpoint(
    mountpoint: &Path,
    canonical_mountpoint: Option<&Path>,
    candidate: &Path,
    display: &str,
) -> Result<()> {
    let Some(canonical_mountpoint) = canonical_mountpoint else {
        return Ok(());
    };
    if let Ok(canonical_candidate) = fs::canonicalize(candidate)
        && !canonical_candidate.starts_with(canonical_mountpoint)
    {
        bail!(
            "refusing guest path {display} that escapes the SSHFS mountpoint {}",
            mountpoint.display()
        );
    }
    Ok(())
}

fn load_session(config: &Config, vm: &VmConfig) -> Result<SessionRecord> {
    let path = VmPaths::from_vm(config, vm).session;
    let raw = fs::read_to_string(&path).with_context(|| {
        format!(
            "VM '{}' is not running: no session record at {}",
            vm.name,
            path.display()
        )
    })?;
    serde_json::from_str(&raw)
        .with_context(|| format!("failed to parse session record {}", path.display()))
}

/// Validate the recorded SSH endpoint against the VM's current config.
///
/// This mirrors the CLI and TUI checks: the control address must belong to the
/// VM's TAP slot and the recorded account must match `effective_ssh_user`.
fn validated_session_endpoint(
    config: &Config,
    vm: &VmConfig,
    session: &SessionRecord,
) -> Result<(std::net::Ipv4Addr, String)> {
    let name = vm.name.as_str();
    let guest_ip = session.guest_ip.with_context(|| {
        format!(
            "VM '{name}' has no SSH address in its session record; {}",
            ssh_record_hint(name)
        )
    })?;
    let ssh_user = session
        .ssh_user
        .as_deref()
        .map(str::trim)
        .filter(|user| !user.is_empty())
        .with_context(|| {
            format!(
                "VM '{name}' has no SSH user in its session record; {}",
                ssh_record_hint(name)
            )
        })?;

    let recorded_user = SshUser::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == ssh_user)
        .with_context(|| {
            format!(
                "VM '{name}' records SSH user '{ssh_user}', which is not a hegn guest account; {}",
                ssh_record_hint(name)
            )
        })?;
    let expected_user = vm
        .effective_ssh_user(config.guest_credential_hardening)
        .with_context(|| {
            format!(
                "cannot resolve the SSH user for VM '{name}'; {}",
                ssh_record_hint(name)
            )
        })?;
    if recorded_user != expected_user {
        bail!(
            "VM '{name}' records SSH user '{ssh_user}', but its config selects '{}'; {}",
            expected_user.as_str(),
            ssh_record_hint(name)
        );
    }

    let index = vm.network_index.with_context(|| {
        format!(
            "VM '{name}' has no control network slot in its config (network_index is unset); {}",
            ssh_record_hint(name)
        )
    })?;
    if index >= hegn_network::TAP_POOL {
        bail!(
            "VM '{name}' has control network slot {index}, outside the {} slot pool; {}",
            hegn_network::TAP_POOL,
            ssh_record_hint(name)
        );
    }
    let expected_ip = hegn_network::control_guest_ip(index);
    if guest_ip != expected_ip {
        bail!(
            "VM '{name}' records SSH address {guest_ip}, but control slot {index} owns \
             {expected_ip}; {}",
            ssh_record_hint(name)
        );
    }
    Ok((guest_ip, ssh_user.to_string()))
}

fn ssh_record_hint(vm: &str) -> String {
    format!("Run 'hegn vm apply {vm}' and restart the VM, or use 'hegn attach --vm {vm} --serial'.")
}

/// The exact argument list passed to `sshfs`.
///
/// Every SSH option is passed as its own argument (no shell), with the same
/// hardening as [`SshTarget::base_args`]: host `ssh_config` ignored via the
/// `ssh_command`, only the per-VM key offered, host keys accepted on first use,
/// and agent/forwarding disabled.
fn sshfs_args(target: &SshTarget, mountpoint: &Path) -> Vec<OsString> {
    let mut args = Vec::with_capacity(40);
    let push_option = |args: &mut Vec<OsString>, option: OsString| {
        args.push("-o".into());
        args.push(fuse_escape_option(option));
    };

    // `ForwardAgent` and `ClearAllForwardings` are not sshfs options; pass
    // them through `ssh_command` where sshfs forwards the whole command line
    // to ssh instead of rejecting them as unknown FUSE options.
    push_option(
        &mut args,
        OsString::from(
            "ssh_command=ssh -F /dev/null -o ForwardAgent=no -o ClearAllForwardings=yes",
        ),
    );
    push_option(
        &mut args,
        format_ssh_path_option("IdentityFile", &target.key),
    );
    push_option(&mut args, OsString::from("IdentitiesOnly=yes"));
    push_option(
        &mut args,
        format_ssh_path_option("UserKnownHostsFile", &target.known_hosts),
    );
    push_option(&mut args, OsString::from("GlobalKnownHostsFile=/dev/null"));
    push_option(
        &mut args,
        OsString::from("StrictHostKeyChecking=accept-new"),
    );
    push_option(&mut args, OsString::from("PasswordAuthentication=no"));
    push_option(&mut args, OsString::from("KbdInteractiveAuthentication=no"));
    push_option(
        &mut args,
        OsString::from("PreferredAuthentications=publickey"),
    );
    push_option(&mut args, OsString::from("BatchMode=yes"));
    push_option(&mut args, OsString::from("ConnectTimeout=5"));
    push_option(&mut args, OsString::from("ServerAliveInterval=15"));
    push_option(&mut args, OsString::from("ServerAliveCountMax=3"));
    push_option(&mut args, OsString::from("reconnect"));
    push_option(&mut args, OsString::from("noexec"));
    push_option(&mut args, OsString::from("nosuid"));
    push_option(&mut args, OsString::from("nodev"));

    args.push(format!("{}@{}:/", target.user, target.host).into());
    args.push(mountpoint.as_os_str().to_os_string());
    args
}

/// Format a path-valued OpenSSH option safely for OpenSSH's option parser.
///
/// This mirrors `format_ssh_known_hosts_option` in `hegn-session`: `%` tokens
/// are escaped and paths with whitespace, quote characters or backslashes are
/// double-quoted with backslashes/quotes escaped. Without the quoting OpenSSH
/// splits the value into multiple arguments.
fn format_ssh_path_option(name: &str, path: &Path) -> OsString {
    if let Some(text) = path.to_str() {
        let escaped = text.replace('%', "%%");
        let needs_quotes = escaped
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\');
        if needs_quotes {
            let quoted = escaped.replace('\\', "\\\\").replace('"', "\\\"");
            return OsString::from(format!("{name}=\"{quoted}\""));
        }
        return OsString::from(format!("{name}={escaped}"));
    }
    let mut option = OsString::from(format!("{name}="));
    option.push(path.as_os_str());
    option
}

/// Escape commas and backslashes for libfuse's comma-separated `-o` parser.
///
/// `sshfs` parses its `-o` arguments through libfuse, which splits on commas
/// and unescapes a backslash before forwarding the option value to OpenSSH.
fn fuse_escape_option(option: OsString) -> OsString {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let bytes = option.as_os_str().as_bytes();
        let mut escaped = Vec::with_capacity(bytes.len());
        for byte in bytes {
            if *byte == b'\\' || *byte == b',' {
                escaped.push(b'\\');
            }
            escaped.push(*byte);
        }
        OsString::from_vec(escaped)
    }
    #[cfg(not(unix))]
    {
        let text = option.to_string_lossy();
        OsString::from(text.replace('\\', "\\\\").replace(',', "\\,"))
    }
}

fn stderr_detail(stderr: &[u8], fallback: String) -> String {
    let detail = String::from_utf8_lossy(stderr).trim().to_string();
    if detail.is_empty() { fallback } else { detail }
}

/// Run a tool, retrying a transient `ETXTBSY` from freshly written test scripts.
fn run_tool(command: &mut Command) -> io::Result<std::process::Output> {
    for attempt in 0..5 {
        match command.output() {
            Ok(output) => return Ok(output),
            Err(error) if error.raw_os_error() == Some(libc::ETXTBSY) && attempt < 4 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!("the loop returns on the last attempt")
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::os::unix::fs::PermissionsExt;

    use chrono::Utc;
    use hegn_config::Harness;
    use hegn_config::vm::VmConfig;

    use crate::manager::test_support::config_with_assets;

    fn test_config(dir: &Path) -> Config {
        let mut config = config_with_assets(dir);
        config.vms_dir = dir.join("vms");
        config
    }

    fn test_vm() -> VmConfig {
        let mut vm = VmConfig {
            name: "demo".into(),
            harness: Harness::Shell,
            ..VmConfig::default()
        };
        vm.network_index = Some(0);
        vm.ssh_user = Some(SshUser::Root);
        vm
    }

    fn test_session() -> SessionRecord {
        SessionRecord {
            project: PathBuf::from("/projects/demo"),
            workspace: PathBuf::from("/projects/demo"),
            vm: "demo".into(),
            harness: Harness::Shell,
            started_at: Utc::now(),
            vm_pid: 0,
            vm_binary: None,
            relay_pid: 0,
            virtiofs_pids: Vec::new(),
            profile_virtiofs_pid: 0,
            boot_args: String::new(),
            serial_log: None,
            membership: Vec::new(),
            guest_ip: Some(hegn_network::control_guest_ip(0)),
            ssh_user: Some("root".into()),
        }
    }

    fn write_session(config: &Config, vm: &VmConfig, session: &SessionRecord) {
        let path = VmPaths::from_vm(config, vm).session;
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_vec(session).unwrap()).unwrap();
    }

    fn write_script(path: &Path, body: &str) {
        fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn missing(dir: &Path, name: &str) -> PathBuf {
        dir.join(format!("missing-{name}"))
    }

    fn backend_with(
        _dir: &Path,
        runtime: PathBuf,
        mountinfo: PathBuf,
        sshfs: PathBuf,
        fusermount3: PathBuf,
        fusermount: PathBuf,
        umount: PathBuf,
    ) -> MountBackend {
        MountBackend {
            tools: MountTools {
                ssh: PathBuf::from("/bin/true"),
                sshfs,
                fusermount3,
                fusermount,
                umount,
            },
            mountinfo,
            runtime_dir: Some(runtime),
        }
    }

    fn mountinfo_line(mountpoint: &Path, fs_type: &str) -> String {
        let escaped = escape_mountinfo_path(mountpoint);
        format!("36 35 98:0 / {escaped} rw,noatime - {fs_type} sshfs rw\n")
    }

    fn escape_mountinfo_path(path: &Path) -> String {
        use std::os::unix::ffi::OsStrExt;
        let mut out = String::new();
        for byte in path.as_os_str().as_bytes() {
            match *byte {
                b' ' => out.push_str("\\040"),
                b'\t' => out.push_str("\\011"),
                b'\n' => out.push_str("\\012"),
                b'\\' => out.push_str("\\134"),
                other if other.is_ascii_graphic() => out.push(other as char),
                other => out.push_str(&format!("\\{other:03o}")),
            }
        }
        out
    }

    #[test]
    fn mountpoint_prefers_xdg_runtime_dir_and_falls_back_to_vm_run_dir() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        assert_eq!(
            resolve_mountpoint(&config, "demo", Some(Path::new("/run/user/1000"))).unwrap(),
            PathBuf::from("/run/user/1000/hegn/mnt/demo")
        );
        assert_eq!(
            resolve_mountpoint(&config, "demo", None).unwrap(),
            config.vms_dir.join("demo/run/mnt")
        );
        assert_eq!(
            resolve_mountpoint(&config, "demo", Some(Path::new("relative/runtime"))).unwrap(),
            config.vms_dir.join("demo/run/mnt"),
            "a relative runtime directory is ignored"
        );
    }

    #[test]
    fn mountpoint_rejects_unsafe_vm_names() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        for name in [
            "",
            ".",
            "..",
            "../escape",
            "a/b",
            "a\\b",
            ".hidden",
            "bad name",
        ] {
            assert!(
                resolve_mountpoint(&config, name, None).is_err(),
                "accepted unsafe VM name {name:?}"
            );
        }
    }

    #[test]
    fn ensure_mountpoint_is_private_and_refuses_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let mountpoint = dir.path().join("runtime/hegn/mnt/demo");
        ensure_mountpoint(&mountpoint).unwrap();
        assert_eq!(
            fs::metadata(&mountpoint).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::set_permissions(&mountpoint, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_mountpoint(&mountpoint).unwrap();
        assert_eq!(
            fs::metadata(&mountpoint).unwrap().permissions().mode() & 0o777,
            0o700,
            "an existing loose mountpoint directory must be tightened"
        );

        let target = dir.path().join("target");
        fs::create_dir_all(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let error = ensure_mountpoint(&link).unwrap_err().to_string();
        assert!(error.contains("symlinked SSHFS mountpoint"), "{error}");
    }

    #[test]
    fn ensure_mountpoint_refuses_symlinked_parent_components() {
        let dir = tempfile::tempdir().unwrap();

        // Symlinked grandparent (`runtime/hegn -> elsewhere`).
        let elsewhere = dir.path().join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        let runtime = dir.path().join("runtime");
        fs::create_dir_all(&runtime).unwrap();
        std::os::unix::fs::symlink(&elsewhere, runtime.join("hegn")).unwrap();
        let mountpoint = runtime.join("hegn/mnt/demo");
        let error = ensure_mountpoint(&mountpoint).unwrap_err().to_string();
        assert!(error.contains("symlinked SSHFS mountpoint"), "{error}");
        assert!(
            !elsewhere.join("mnt").exists() && !elsewhere.join("mnt/demo").exists(),
            "parent creation must not follow the symlinked hegn directory"
        );

        // Symlinked immediate parent (`runtime2/hegn/mnt -> elsewhere2`).
        let elsewhere2 = dir.path().join("elsewhere2");
        fs::create_dir_all(&elsewhere2).unwrap();
        let runtime2 = dir.path().join("runtime2");
        fs::create_dir_all(runtime2.join("hegn")).unwrap();
        std::os::unix::fs::symlink(&elsewhere2, runtime2.join("hegn/mnt")).unwrap();
        let mountpoint2 = runtime2.join("hegn/mnt/demo");
        let error = ensure_mountpoint(&mountpoint2).unwrap_err().to_string();
        assert!(error.contains("symlinked SSHFS mountpoint"), "{error}");
        assert!(
            !elsewhere2.join("demo").exists(),
            "parent creation must not follow the symlinked mnt directory"
        );
    }

    #[test]
    fn runtime_dir_validation_requires_a_private_real_directory() {
        let dir = tempfile::tempdir().unwrap();
        let valid = dir.path().join("runtime");
        fs::create_dir(&valid).unwrap();
        fs::set_permissions(&valid, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(validated_runtime_dir(&valid), Some(valid.clone()));

        let loose = dir.path().join("loose");
        fs::create_dir(&loose).unwrap();
        fs::set_permissions(&loose, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            validated_runtime_dir(&loose),
            None,
            "a loose runtime directory is rejected"
        );

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&valid, &link).unwrap();
        assert_eq!(
            validated_runtime_dir(&link),
            None,
            "a symlinked runtime directory is rejected"
        );

        let file = dir.path().join("file");
        fs::write(&file, b"x").unwrap();
        assert_eq!(validated_runtime_dir(&file), None);
        assert_eq!(
            validated_runtime_dir(Path::new("relative/runtime")),
            None,
            "a relative runtime directory is rejected"
        );
    }

    #[test]
    fn mountinfo_parser_unescapes_octal_mountpoints_and_filters_fuse_sshfs() {
        let cases = [
            ("/mnt/plain", "/mnt/plain"),
            ("/mnt/with\\040space", "/mnt/with space"),
            ("/mnt/tab\\011and\\012newline", "/mnt/tab\tand\nnewline"),
            ("/mnt/back\\134slash", "/mnt/back\\slash"),
        ];
        for (encoded, decoded) in cases {
            let line = format!("1 2 8:1 / {encoded} rw - fuse.sshfs host:/ rw\n");
            let entry = parse_mountinfo_line(line.as_bytes()).unwrap();
            assert_eq!(entry.mountpoint, decoded.as_bytes());
            assert_eq!(entry.fs_type, b"fuse.sshfs");
        }

        let contents = "1 2 8:1 / /run/user/1000/hegn/mnt/my\\040vm rw - fuse.sshfs user@10.0.0.2:/ rw\n\
             3 4 8:2 / /other rw - ext4 /dev/vda1 rw\n\
             5 6 8:3 / /third rw - fuse.sshfs user@10.0.0.3:/ rw\n";
        assert!(path_matches_sshfs_mount(
            contents.as_bytes(),
            Path::new("/run/user/1000/hegn/mnt/my vm")
        ));
        assert!(path_matches_sshfs_mount(
            contents.as_bytes(),
            Path::new("/third")
        ));
        assert!(!path_matches_sshfs_mount(
            contents.as_bytes(),
            Path::new("/other")
        ));
        assert!(!path_matches_sshfs_mount(
            contents.as_bytes(),
            Path::new("/missing")
        ));
        assert!(parse_mountinfo_line(b"1 2 8:1 / /mnt rw - ext4 /dev/x rw").is_some());
        assert!(parse_mountinfo_line(b"broken line").is_none());
        assert!(parse_mountinfo_line(b"1 2 8:1 / /mnt rw no-separator ext4").is_none());
        let overflow = parse_mountinfo_line(b"1 2 8:1 / /bad\\777x rw - ext4 /dev x")
            .expect("overflowing escape stays literal");
        assert_eq!(overflow.mountpoint, b"/bad\\777x");
    }

    #[test]
    fn mountinfo_parser_keeps_carriage_returns_inside_mountpoints() {
        // Linux mountinfo only escapes space/tab/newline/backslash and uses
        // single spaces as field separators, so a raw '\r' must stay intact.
        let line = b"1 2 8:1 / /mnt/cr\rpath rw - fuse.sshfs host:/ rw";
        let entry = parse_mountinfo_line(line).unwrap();
        assert_eq!(entry.mountpoint, b"/mnt/cr\rpath");
        assert_eq!(entry.fs_type, b"fuse.sshfs");
        assert!(path_matches_sshfs_mount(
            b"1 2 8:1 / /mnt/cr\rpath rw - fuse.sshfs host:/ rw\n",
            Path::new("/mnt/cr\rpath")
        ));
    }

    #[test]
    fn mount_state_classifies_listed_live_and_dead_mounts() {
        assert_eq!(classify_mount_state(false, Ok(())), MountState::NotMounted);
        assert_eq!(classify_mount_state(true, Ok(())), MountState::Mounted);
        for code in [libc::ENOTCONN, libc::EIO, libc::ESTALE, libc::ENOENT] {
            assert_eq!(
                classify_mount_state(true, Err(io::Error::from_raw_os_error(code))),
                MountState::Stale,
                "errno {code}"
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let mountpoint = dir.path().join("mnt");
        fs::create_dir_all(&mountpoint).unwrap();
        let mountinfo = dir.path().join("mountinfo");
        fs::write(&mountinfo, b"").unwrap();
        assert_eq!(
            mount_state_from(&mountpoint, &mountinfo),
            MountState::NotMounted
        );

        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        assert_eq!(
            mount_state_from(&mountpoint, &mountinfo),
            MountState::Mounted
        );

        fs::write(
            &mountinfo,
            mountinfo_line(&dir.path().join("gone"), "fuse.sshfs"),
        )
        .unwrap();
        assert_eq!(
            mount_state_from(&dir.path().join("gone"), &mountinfo),
            MountState::Stale
        );

        // A stale mountpoint below a symlinked parent still matches mountinfo
        // after resolving the parent directory.
        let real_parent = dir.path().join("real-parent");
        fs::create_dir_all(&real_parent).unwrap();
        let linked_parent = dir.path().join("linked-parent");
        std::os::unix::fs::symlink(&real_parent, &linked_parent).unwrap();
        fs::write(
            &mountinfo,
            mountinfo_line(&real_parent.join("gone"), "fuse.sshfs"),
        )
        .unwrap();
        assert_eq!(
            mount_state_from(&linked_parent.join("gone"), &mountinfo),
            MountState::Stale
        );
    }

    #[test]
    fn symlinked_mountpoint_never_matches_a_live_mount_and_mount_unmount_refuse_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let runtime = dir.path().join("runtime");
        let mountpoint = runtime.join("hegn/mnt/demo");
        fs::create_dir_all(mountpoint.parent().unwrap()).unwrap();
        let real_mount = dir.path().join("real-mount");
        fs::create_dir_all(&real_mount).unwrap();
        std::os::unix::fs::symlink(&real_mount, &mountpoint).unwrap();
        let mountinfo = dir.path().join("mountinfo");
        fs::write(&mountinfo, mountinfo_line(&real_mount, "fuse.sshfs")).unwrap();

        assert_eq!(
            mount_state_from(&mountpoint, &mountinfo),
            MountState::NotMounted,
            "a symlinked mountpoint must not match the target's live mount"
        );

        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            missing(dir.path(), "sshfs"),
            missing(dir.path(), "fusermount3"),
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );
        let vm = test_vm();
        let error = mount_vm_with(&config, &vm, &backend)
            .unwrap_err()
            .to_string();
        assert!(error.contains("symlinked SSHFS mountpoint"), "{error}");
        let error = unmount_vm_with(&config, "demo", false, &backend)
            .unwrap_err()
            .to_string();
        assert!(error.contains("symlinked SSHFS mountpoint"), "{error}");
    }

    #[test]
    fn resolve_open_path_rejects_traversal_and_uses_the_fallback_chain() {
        let dir = tempfile::tempdir().unwrap();
        let mountpoint = dir.path().join("mnt");
        fs::create_dir_all(&mountpoint).unwrap();

        assert_eq!(
            resolve_open_path(&mountpoint, Some("/projects/demo")).unwrap(),
            mountpoint.join("projects/demo")
        );
        assert_eq!(
            resolve_open_path(&mountpoint, Some("projects/demo")).unwrap(),
            mountpoint.join("projects/demo")
        );
        assert_eq!(
            resolve_open_path(&mountpoint, Some("/")).unwrap(),
            mountpoint
        );
        assert_eq!(
            resolve_open_path(&mountpoint, None).unwrap(),
            mountpoint,
            "without /projects, fall back to the guest root"
        );

        fs::create_dir_all(mountpoint.join("projects")).unwrap();
        assert_eq!(
            resolve_open_path(&mountpoint, None).unwrap(),
            mountpoint.join("projects")
        );
        assert_eq!(
            resolve_open_path(&mountpoint, Some("  ")).unwrap(),
            mountpoint.join("projects")
        );

        for traversal in [
            "../etc",
            "/projects/../etc",
            "/projects/a/../../etc",
            "/..",
            "..",
        ] {
            let error = resolve_open_path(&mountpoint, Some(traversal))
                .unwrap_err()
                .to_string();
            assert!(error.contains(".."), "{traversal}: {error}");
        }
        assert!(resolve_open_path(&mountpoint, Some("/a\0b")).is_err());
        for path in [Some("/projects/demo"), Some("projects/demo"), None] {
            let resolved = resolve_open_path(&mountpoint, path).unwrap();
            assert!(resolved.starts_with(&mountpoint));
        }
    }

    #[test]
    fn resolve_open_path_refuses_symlinked_mountpoint_and_guest_components() {
        let dir = tempfile::tempdir().unwrap();
        let mountpoint = dir.path().join("mnt");
        fs::create_dir_all(&mountpoint).unwrap();
        let outside = dir.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), b"host secret").unwrap();

        // A symlinked leaf mountpoint is refused for explicit and default paths.
        let linked_mountpoint = dir.path().join("mnt-link");
        std::os::unix::fs::symlink(&mountpoint, &linked_mountpoint).unwrap();
        for path in [Some("/projects/demo"), None] {
            let error = resolve_open_path(&linked_mountpoint, path)
                .unwrap_err()
                .to_string();
            assert!(error.contains("symlinked SSHFS mountpoint"), "{error}");
        }

        // A symlinked /projects is refused instead of followed.
        std::os::unix::fs::symlink(&outside, mountpoint.join("projects")).unwrap();
        let error = resolve_open_path(&mountpoint, None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("symlinked guest path /projects"), "{error}");
        let explicit = resolve_open_path(&mountpoint, Some("/projects/demo"));
        let error = explicit.unwrap_err().to_string();
        assert!(error.contains("refusing symlinked guest path"), "{error}");

        // A symlink in any component of an explicit subpath is refused, and
        // the target outside the mountpoint is never returned.
        std::os::unix::fs::symlink(&outside, mountpoint.join("escape")).unwrap();
        for subpath in ["/escape/secret", "escape", "/escape"] {
            let error = resolve_open_path(&mountpoint, Some(subpath))
                .unwrap_err()
                .to_string();
            assert!(
                error.contains("refusing symlinked guest path"),
                "{subpath}: {error}"
            );
        }

        // Missing explicit subpaths stay allowed when no existing component
        // is a symlink.
        assert_eq!(
            resolve_open_path(&mountpoint, Some("/missing/demo")).unwrap(),
            mountpoint.join("missing/demo")
        );
    }

    fn ssh_target(key: &Path, known_hosts: &Path) -> SshTarget {
        SshTarget::new(
            "demo",
            std::net::Ipv4Addr::new(10, 0, 0, 2),
            "hegn",
            key.to_path_buf(),
            known_hosts.to_path_buf(),
        )
        .unwrap()
    }

    #[test]
    fn known_hosts_option_matches_the_ssh_client_escaping() {
        let cases = [
            (
                "/tmp/hegn/known_hosts",
                "UserKnownHostsFile=/tmp/hegn/known_hosts",
            ),
            (
                "/tmp/known hosts",
                "UserKnownHostsFile=\"/tmp/known hosts\"",
            ),
            (
                "/tmp/it's/known_hosts",
                "UserKnownHostsFile=\"/tmp/it's/known_hosts\"",
            ),
            (
                "/tmp/known\"hosts",
                "UserKnownHostsFile=\"/tmp/known\\\"hosts\"",
            ),
            (
                "/tmp/known\\hosts",
                "UserKnownHostsFile=\"/tmp/known\\\\hosts\"",
            ),
            (
                "/tmp/50%/known_hosts",
                "UserKnownHostsFile=/tmp/50%%/known_hosts",
            ),
            (
                "/tmp/a b\"c\\d%/known_hosts",
                "UserKnownHostsFile=\"/tmp/a b\\\"c\\\\d%%/known_hosts\"",
            ),
        ];
        for (path, expected) in cases {
            assert_eq!(
                format_ssh_path_option("UserKnownHostsFile", Path::new(path)),
                OsString::from(expected),
                "{path}"
            );
        }
    }

    #[test]
    fn sshfs_args_are_hardened_and_escape_paths_without_a_shell() {
        let target = ssh_target(
            Path::new("/tmp/a b,c/key"),
            Path::new("/tmp/known hosts,50%/known_hosts"),
        );
        let mountpoint = Path::new("/run/user/1000/hegn/mnt/demo");
        let args = sshfs_args(&target, mountpoint);
        let rendered: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();

        let pairs: Vec<(&str, &str)> = rendered
            .windows(2)
            .filter_map(|pair| (pair[0] == "-o").then_some((pair[0].as_str(), pair[1].as_str())))
            .collect();
        let options: Vec<&str> = pairs.iter().map(|(_, value)| *value).collect();
        for required in [
            "ssh_command=ssh -F /dev/null -o ForwardAgent=no -o ClearAllForwardings=yes",
            "IdentityFile=\"/tmp/a b\\,c/key\"",
            "IdentitiesOnly=yes",
            "UserKnownHostsFile=\"/tmp/known hosts\\,50%%/known_hosts\"",
            "GlobalKnownHostsFile=/dev/null",
            "StrictHostKeyChecking=accept-new",
            "PasswordAuthentication=no",
            "KbdInteractiveAuthentication=no",
            "PreferredAuthentications=publickey",
            "BatchMode=yes",
            "ConnectTimeout=5",
            "ServerAliveInterval=15",
            "ServerAliveCountMax=3",
            "reconnect",
            "noexec",
            "nosuid",
            "nodev",
        ] {
            assert!(
                options.contains(&required),
                "missing hardened option {required:?} in {options:?}"
            );
        }
        assert_eq!(
            options
                .iter()
                .filter(|option| **option == "reconnect")
                .count(),
            1
        );
        assert_eq!(
            &rendered[rendered.len() - 2..],
            ["hegn@10.0.0.2:/", "/run/user/1000/hegn/mnt/demo"]
        );
    }

    #[test]
    fn fuse_option_escaping_protects_commas_and_backslashes() {
        assert_eq!(
            fuse_escape_option(OsString::from(r"IdentityFile=/tmp/a,b\c")),
            OsString::from(r"IdentityFile=/tmp/a\,b\\c")
        );
        assert_eq!(
            fuse_escape_option(OsString::from("ssh_command=ssh -F /dev/null")),
            OsString::from("ssh_command=ssh -F /dev/null")
        );
    }

    fn mount_fixture(dir: &Path) -> (Config, VmConfig, SessionRecord, PathBuf, PathBuf, PathBuf) {
        let config = test_config(dir);
        let vm = test_vm();
        let session = test_session();
        write_session(&config, &vm, &session);
        let identity = SshIdentity::new(&config.vms_dir, &vm.name);
        identity.ensure().unwrap();
        let runtime = dir.join("runtime");
        let mountpoint = runtime.join("hegn/mnt/demo");
        let mountinfo = dir.join("mountinfo");
        fs::write(&mountinfo, b"").unwrap();
        (config, vm, session, runtime, mountpoint, mountinfo)
    }

    #[test]
    fn fake_sshfs_mounts_and_remembers_its_arguments() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, _session, runtime, mountpoint, mountinfo) = mount_fixture(dir.path());
        let log = dir.path().join("sshfs.log");
        let sshfs = dir.path().join("fake-sshfs");
        write_script(
            &sshfs,
            &format!(
                "printf '%s\\n' \"$@\" > '{}'",
                log.display().to_string().replace('\'', "'\\''")
            ),
        );
        let backend = backend_with(
            dir.path(),
            runtime.clone(),
            mountinfo,
            sshfs,
            missing(dir.path(), "fusermount3"),
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );

        let returned = mount_vm_with(&config, &vm, &backend).unwrap();
        assert_eq!(returned, mountpoint);
        assert_eq!(
            fs::metadata(&mountpoint).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let logged = fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert!(
            lines.contains(
                &"ssh_command=ssh -F /dev/null -o ForwardAgent=no -o ClearAllForwardings=yes"
            ),
            "{logged}"
        );
        assert!(lines.contains(&"noexec"), "{logged}");
        assert!(lines.contains(&"nosuid"), "{logged}");
        assert!(lines.contains(&"nodev"), "{logged}");
        let source = format!("root@{}:/", hegn_network::control_guest_ip(0));
        assert_eq!(lines[lines.len() - 2], source.as_str(), "{logged}");
        assert_eq!(
            lines[lines.len() - 1],
            mountpoint.display().to_string(),
            "{logged}"
        );

        // A second mount with a recorded entry is idempotent and spawns nothing.
        fs::write(
            dir.path().join("mountinfo"),
            mountinfo_line(&mountpoint, "fuse.sshfs"),
        )
        .unwrap();
        let _ = fs::remove_file(&log);
        assert_eq!(mount_vm_with(&config, &vm, &backend).unwrap(), mountpoint);
        assert!(!log.exists(), "already mounted must not call sshfs");
    }

    #[test]
    fn stale_mounts_are_lazily_unmounted_before_remounting() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, _session, runtime, mountpoint, mountinfo) = mount_fixture(dir.path());
        // Listing a mountpoint that does not exist is a stale dead entry.
        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        let fusermount_log = dir.path().join("fusermount.log");
        let fusermount3 = dir.path().join("fake-fusermount3");
        write_script(
            &fusermount3,
            &format!(
                "printf '%s\\n' \"$@\" >> '{log}'\nprintf '' > '{mi}'",
                log = fusermount_log.display(),
                mi = mountinfo.display()
            ),
        );
        let sshfs_log = dir.path().join("sshfs.log");
        let sshfs = dir.path().join("fake-sshfs");
        write_script(
            &sshfs,
            &format!("printf '%s\\n' \"$@\" >> '{}'", sshfs_log.display()),
        );
        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            sshfs,
            fusermount3,
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );

        mount_vm_with(&config, &vm, &backend).unwrap();
        let unmount_log = fs::read_to_string(&fusermount_log).unwrap();
        let lines: Vec<&str> = unmount_log.lines().collect();
        assert_eq!(
            lines,
            vec!["-u", "-z", mountpoint.display().to_string().as_str()]
        );
        assert!(sshfs_log.exists(), "sshfs should run after stale cleanup");
    }

    #[test]
    fn mount_without_identity_reports_the_missing_key() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let vm = test_vm();
        let session = test_session();
        write_session(&config, &vm, &session);
        let log = dir.path().join("sshfs.log");
        let sshfs = dir.path().join("fake-sshfs");
        write_script(
            &sshfs,
            &format!("printf called > '{}'; exit 0", log.display()),
        );
        let runtime = dir.path().join("runtime");
        let backend = backend_with(
            dir.path(),
            runtime.clone(),
            dir.path().join("mountinfo"),
            sshfs,
            missing(dir.path(), "fusermount3"),
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );
        fs::write(&backend.mountinfo, b"").unwrap();

        let error = mount_vm_with(&config, &vm, &backend)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("SSH identity for VM 'demo' is missing"),
            "{error}"
        );
        assert!(!log.exists(), "sshfs must not run without an identity");
        assert!(
            !runtime.exists(),
            "a failed preflight must not create the runtime mountpoint"
        );
    }

    #[test]
    fn mount_rejects_a_session_endpoint_that_does_not_match_the_vm_config() {
        let dir = tempfile::tempdir().unwrap();
        let (config, vm, mut session, runtime, mountpoint, mountinfo) = mount_fixture(dir.path());
        session.ssh_user = Some("hegn".into());
        write_session(&config, &vm, &session);
        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            missing(dir.path(), "sshfs"),
            missing(dir.path(), "fusermount3"),
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );
        let error = mount_vm_with(&config, &vm, &backend)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("records SSH user 'hegn', but its config selects 'root'"),
            "{error}"
        );
        assert!(!mountpoint.exists());
    }

    #[test]
    fn fake_fusermount3_unmounts_and_removes_the_empty_mountpoint() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let runtime = dir.path().join("runtime");
        let mountpoint = runtime.join("hegn/mnt/demo");
        fs::create_dir_all(&mountpoint).unwrap();
        let mountinfo = dir.path().join("mountinfo");
        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        let log = dir.path().join("unmount.log");
        let fusermount3 = dir.path().join("fake-fusermount3");
        write_script(
            &fusermount3,
            &format!(
                "printf '%s\\n' \"$@\" > '{log}'\nprintf '' > '{mi}'",
                log = log.display(),
                mi = mountinfo.display()
            ),
        );
        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            missing(dir.path(), "sshfs"),
            fusermount3,
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );

        unmount_vm_with(&config, "demo", false, &backend).unwrap();
        let logged = fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(lines, vec!["-u", mountpoint.display().to_string().as_str()]);
        assert!(!mountpoint.exists(), "empty mountpoint must be removed");
    }

    #[test]
    fn unmount_falls_back_to_fusermount_and_then_umount() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let runtime = dir.path().join("runtime");
        let mountpoint = runtime.join("hegn/mnt/demo");
        let mountinfo = dir.path().join("mountinfo");

        // fusermount3 missing, fusermount succeeds.
        fs::create_dir_all(&mountpoint).unwrap();
        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        let log = dir.path().join("fusermount.log");
        let fusermount = dir.path().join("fake-fusermount");
        write_script(
            &fusermount,
            &format!(
                "printf '%s\\n' \"$@\" > '{log}'\nprintf '' > '{mi}'",
                log = log.display(),
                mi = mountinfo.display()
            ),
        );
        let backend = backend_with(
            dir.path(),
            runtime.clone(),
            mountinfo.clone(),
            missing(dir.path(), "sshfs"),
            missing(dir.path(), "fusermount3"),
            fusermount,
            missing(dir.path(), "umount"),
        );
        unmount_vm_with(&config, "demo", false, &backend).unwrap();
        assert_eq!(
            fs::read_to_string(&log)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            vec!["-u", mountpoint.display().to_string().as_str()]
        );

        // Both fusermount binaries missing, umount (lazy) succeeds.
        fs::create_dir_all(&mountpoint).unwrap();
        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        let umount_log = dir.path().join("umount.log");
        let umount = dir.path().join("fake-umount");
        write_script(
            &umount,
            &format!(
                "printf '%s\\n' \"$@\" > '{log}'\nprintf '' > '{mi}'",
                log = umount_log.display(),
                mi = mountinfo.display()
            ),
        );
        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            missing(dir.path(), "sshfs"),
            missing(dir.path(), "fusermount3"),
            missing(dir.path(), "fusermount"),
            umount,
        );
        unmount_vm_with(&config, "demo", true, &backend).unwrap();
        assert_eq!(
            fs::read_to_string(&umount_log)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            vec!["-l", mountpoint.display().to_string().as_str()]
        );
    }

    #[test]
    fn busy_unmount_fails_normally_and_succeeds_lazily() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let runtime = dir.path().join("runtime");
        let mountpoint = runtime.join("hegn/mnt/demo");
        fs::create_dir_all(&mountpoint).unwrap();
        let mountinfo = dir.path().join("mountinfo");
        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        let log = dir.path().join("unmount.log");
        let fusermount3 = dir.path().join("fake-fusermount3");
        write_script(
            &fusermount3,
            &format!(
                "printf '%s\\n' \"$@\" >> '{log}'\n\
                 for arg in \"$@\"; do\n\
                   if [ \"$arg\" = -z ]; then printf '' > '{mi}'; exit 0; fi\n\
                 done\n\
                 echo 'Device or resource busy' >&2\n\
                 exit 1",
                log = log.display(),
                mi = mountinfo.display()
            ),
        );
        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            missing(dir.path(), "sshfs"),
            fusermount3,
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );

        let error = unmount_vm_with(&config, "demo", false, &backend)
            .unwrap_err()
            .to_string();
        assert!(error.contains("Device or resource busy"), "{error}");
        assert!(
            mountpoint.exists(),
            "busy unmount must leave the mountpoint"
        );

        unmount_vm_with(&config, "demo", true, &backend).unwrap();
        assert!(!mountpoint.exists());
        let logged = fs::read_to_string(&log).unwrap();
        assert!(logged.contains("-z"), "{logged}");
    }

    #[test]
    fn unmount_not_mounted_is_a_no_op_without_creating_directories() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let runtime = dir.path().join("runtime");
        let marker = dir.path().join("tool-ran");
        let tool = dir.path().join("fake-tool");
        write_script(&tool, &format!("printf ran >> '{}'", marker.display()));
        let mountinfo = dir.path().join("mountinfo");
        fs::write(&mountinfo, b"").unwrap();
        let backend = backend_with(
            dir.path(),
            runtime.clone(),
            mountinfo,
            tool.clone(),
            tool.clone(),
            tool,
            missing(dir.path(), "umount"),
        );

        unmount_vm_with(&config, "demo", false, &backend).unwrap();
        assert!(!marker.exists(), "no unmount tool may run when not mounted");
        assert!(!runtime.exists(), "unmount must not create runtime dirs");
    }

    #[test]
    fn stale_unmount_uses_lazy_flags_even_without_the_lazy_argument() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let runtime = dir.path().join("runtime");
        let mountpoint = runtime.join("hegn/mnt/demo");
        let mountinfo = dir.path().join("mountinfo");
        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        let log = dir.path().join("unmount.log");
        let fusermount3 = dir.path().join("fake-fusermount3");
        write_script(
            &fusermount3,
            &format!(
                "printf '%s\\n' \"$@\" > '{log}'\nprintf '' > '{mi}'",
                log = log.display(),
                mi = mountinfo.display()
            ),
        );
        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            missing(dir.path(), "sshfs"),
            fusermount3,
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );
        unmount_vm_with(&config, "demo", false, &backend).unwrap();
        let logged = fs::read_to_string(&log).unwrap();
        let lines: Vec<&str> = logged.lines().collect();
        assert_eq!(
            lines,
            vec!["-u", "-z", mountpoint.display().to_string().as_str()]
        );
    }

    #[test]
    fn non_empty_mountpoint_is_kept_after_unmount() {
        let dir = tempfile::tempdir().unwrap();
        let config = test_config(dir.path());
        let runtime = dir.path().join("runtime");
        let mountpoint = runtime.join("hegn/mnt/demo");
        fs::create_dir_all(&mountpoint).unwrap();
        fs::write(mountpoint.join("leftover"), b"x").unwrap();
        let mountinfo = dir.path().join("mountinfo");
        fs::write(&mountinfo, mountinfo_line(&mountpoint, "fuse.sshfs")).unwrap();
        let fusermount3 = dir.path().join("fake-fusermount3");
        write_script(
            &fusermount3,
            &format!("printf '' > '{}'", mountinfo.display()),
        );
        let backend = backend_with(
            dir.path(),
            runtime,
            mountinfo,
            missing(dir.path(), "sshfs"),
            fusermount3,
            missing(dir.path(), "fusermount"),
            missing(dir.path(), "umount"),
        );
        unmount_vm_with(&config, "demo", false, &backend).unwrap();
        assert!(
            mountpoint.exists(),
            "non-empty mountpoint must not be deleted"
        );
    }
}
