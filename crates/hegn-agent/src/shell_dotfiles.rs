//! Host shell dotfiles and their per-VM apply/skip state.
//!
//! The host source lives at `config.shell_dir.join(shell.dotfile())`
//! (`bashrc`, `zshrc`, `config.fish`). Only the currently selected shell of a
//! VM is considered. Each VM remembers the hash, target user and target path of
//! the last decision (`applied` or `skipped`) in
//! `<vms_dir>/<vm>/shell-dotfiles.json`, so unchanged content is never prompted
//! again until the file, shell, user or target changes.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use hegn_config::vm::{SshUser, VmConfig};
use hegn_config::{Config, Shell};
use hegn_session::ssh::SshTarget;
use hegn_shared::fs::{create_private_dir, read_to_string_bounded, write_private_atomic};

/// Largest host dotfile hegn will read and upload (1 MiB).
pub const MAX_DOTFILE_BYTES: usize = 1024 * 1024;

/// Per-VM state file name inside the VM directory.
pub const STATE_FILE: &str = "shell-dotfiles.json";

/// Largest state file hegn will parse; anything larger is treated as corrupt.
const MAX_STATE_BYTES: u64 = 256 * 1024;

/// Last decision recorded for one shell/target combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DotfileDecision {
    Applied,
    Skipped,
}

/// Last decision for one shell, keyed by [`Shell::slug`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DotfileEntry {
    pub hash: String,
    pub decision: DotfileDecision,
    pub user: String,
    pub path: String,
}

/// Persisted per-VM shell dotfile decisions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellDotfilesState {
    pub version: u32,
    #[serde(default)]
    pub entries: BTreeMap<String, DotfileEntry>,
}

impl Default for ShellDotfilesState {
    fn default() -> Self {
        Self {
            version: 1,
            entries: BTreeMap::new(),
        }
    }
}

/// A validated host dotfile read from `shell_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellDotfile {
    pub shell: Shell,
    pub source: PathBuf,
    pub bytes: Vec<u8>,
    /// Full lowercase SHA-256 hex digest of [`Self::bytes`].
    pub hash: String,
}

/// A source change that has not yet been applied or skipped for this VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingShellDotfile {
    pub shell: Shell,
    pub source: PathBuf,
    pub hash: String,
    pub user: SshUser,
    /// Full guest path, e.g. `/root/.bashrc`.
    pub target: String,
}

/// Path of the per-VM state file: `<vms_dir>/<vm>/shell-dotfiles.json`.
pub fn state_path(config: &Config, vm: &VmConfig) -> PathBuf {
    vm.dir(&config.vms_dir).join(STATE_FILE)
}

/// Remove the per-VM state file; a missing file is fine.
///
/// Mirrors the registry's state cleanup: directories are refused, but files
/// and symlinks are removed without following the link.
pub fn reset_state(config: &Config, vm: &VmConfig) -> Result<()> {
    let path = state_path(config, vm);
    match fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
            bail!(
                "refusing to delete shell dotfiles state directory {}; expected a regular file",
                path.display()
            );
        }
        Ok(_) => fs::remove_file(&path)
            .with_context(|| format!("failed to delete shell dotfiles state {}", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("failed to inspect {}", path.display())),
    }
}

/// Read the host dotfile for `shell`.
///
/// A missing file yields `Ok(None)`. Symlinks to regular files are allowed;
/// directories, FIFOs, devices and files larger than [`MAX_DOTFILE_BYTES`] are
/// rejected. The open descriptor's metadata is re-checked before the bounded
/// read so a swap between the initial inspection and the open is caught.
pub fn load_source(config: &Config, shell: Shell) -> Result<Option<ShellDotfile>> {
    let source = config.shell_dir.join(shell.dotfile());
    let metadata = match fs::metadata(&source) {
        Ok(metadata) => metadata,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("failed to inspect shell dotfile {}", source.display()));
        }
    };
    if !metadata.is_file() {
        bail!("shell dotfile {} is not a regular file", source.display());
    }
    if metadata.len() > MAX_DOTFILE_BYTES as u64 {
        bail!(
            "shell dotfile {} exceeds maximum size ({MAX_DOTFILE_BYTES} bytes)",
            source.display()
        );
    }

    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(&source)
        .with_context(|| format!("failed to open shell dotfile {}", source.display()))?;
    let open_metadata = file
        .metadata()
        .with_context(|| format!("failed to inspect shell dotfile {}", source.display()))?;
    if !open_metadata.is_file() {
        bail!("shell dotfile {} is not a regular file", source.display());
    }
    if open_metadata.len() > MAX_DOTFILE_BYTES as u64 {
        bail!(
            "shell dotfile {} exceeds maximum size ({MAX_DOTFILE_BYTES} bytes)",
            source.display()
        );
    }
    let mut bytes = Vec::with_capacity((open_metadata.len() as usize).min(64 * 1024));
    file.take(MAX_DOTFILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("failed to read shell dotfile {}", source.display()))?;
    if bytes.len() > MAX_DOTFILE_BYTES {
        bail!(
            "shell dotfile {} exceeds maximum size ({MAX_DOTFILE_BYTES} bytes)",
            source.display()
        );
    }
    let hash = hash_bytes(&bytes);
    Ok(Some(ShellDotfile {
        shell,
        source,
        bytes,
        hash,
    }))
}

/// Return the change that still needs a decision for `vm`'s selected shell.
///
/// Returns `Ok(None)` when the source is missing or its hash, effective target
/// user and target path all match the last recorded decision (applied or
/// skipped). The very first attach with an existing source always yields a
/// change.
pub fn pending_change(config: &Config, vm: &VmConfig) -> Result<Option<PendingShellDotfile>> {
    let shell = vm.shell;
    let Some(source) = load_source(config, shell)? else {
        return Ok(None);
    };
    let user = vm.effective_ssh_user(config.guest_credential_hardening)?;
    let target = dotfile_target(user, shell);
    let state = load_state(config, vm);
    if let Some(entry) = state.entries.get(shell.slug())
        && entry.hash == source.hash
        && entry.user == user.as_str()
        && entry.path == target
    {
        return Ok(None);
    }
    Ok(Some(PendingShellDotfile {
        shell,
        source: source.source,
        hash: source.hash,
        user,
        target,
    }))
}

/// Record `change` as applied for `vm`.
pub fn mark_applied(config: &Config, vm: &VmConfig, change: &PendingShellDotfile) -> Result<()> {
    mark_decision(config, vm, change, DotfileDecision::Applied)
}

/// Record `change` as skipped for `vm`.
pub fn mark_skipped(config: &Config, vm: &VmConfig, change: &PendingShellDotfile) -> Result<()> {
    mark_decision(config, vm, change, DotfileDecision::Skipped)
}

/// Re-read the current source, upload it over `target`'s SSH channel and
/// record the uploaded hash/user/target as applied.
///
/// No state is written when reading, uploading or persisting fails.
pub fn upload_and_mark(
    config: &Config,
    vm: &VmConfig,
    target: &SshTarget,
) -> Result<PendingShellDotfile> {
    validate_target_user(config, vm, &target.user)?;
    upload_with(config, vm, |shell, bytes| {
        target.upload_shell_dotfile(shell, bytes)?;
        Ok(())
    })
}

/// Upload the bytes that were shown to the user as `approved`, then record
/// them as applied.
///
/// The source is read once and must still match every field of `approved`
/// (shell, source path, hash, effective user and target path) before any SSH
/// connection is made or state is written. A mismatch fails closed with a
/// message asking the user to review the change again.
pub fn upload_approved_and_mark(
    config: &Config,
    vm: &VmConfig,
    target: &SshTarget,
    approved: &PendingShellDotfile,
) -> Result<PendingShellDotfile> {
    upload_approved_with(config, vm, target, approved, |shell, bytes| {
        target.upload_shell_dotfile(shell, bytes)?;
        Ok(())
    })
}

/// Ensure the SSH target's user matches the guest account that receives the
/// dotfile and that `applied` state records.
fn validate_target_user(config: &Config, vm: &VmConfig, target_user: &str) -> Result<SshUser> {
    let user = vm.effective_ssh_user(config.guest_credential_hardening)?;
    let path = dotfile_target(user, vm.shell);
    if target_user != user.as_str() {
        bail!(
            "shell dotfile upload user mismatch for VM '{}': SSH target uses user '{target_user}', \
             but VM expects '{}' (target {path})",
            vm.name,
            user.as_str()
        );
    }
    Ok(user)
}

/// Approved upload flow with an injectable upload step for tests.
fn upload_approved_with(
    config: &Config,
    vm: &VmConfig,
    target: &SshTarget,
    approved: &PendingShellDotfile,
    upload: impl FnOnce(Shell, &[u8]) -> Result<()>,
) -> Result<PendingShellDotfile> {
    let source = match load_source(config, vm.shell)? {
        Some(source) => source,
        None => return Err(approved_changed(approved)),
    };
    upload_loaded(
        config,
        vm,
        source,
        |current| {
            verify_approved(current, approved)?;
            validate_target_user(config, vm, &target.user)?;
            Ok(())
        },
        upload,
    )
}

fn approved_changed(approved: &PendingShellDotfile) -> anyhow::Error {
    anyhow::anyhow!(
        "shell dotfile {} changed after it was confirmed; attach again to review it",
        approved.source.display()
    )
}

fn verify_approved(current: &PendingShellDotfile, approved: &PendingShellDotfile) -> Result<()> {
    if current.shell != approved.shell
        || current.source != approved.source
        || current.hash != approved.hash
        || current.user != approved.user
        || current.target != approved.target
    {
        return Err(approved_changed(approved));
    }
    Ok(())
}

/// Shared upload flow: load source, run `upload`, then persist `applied`.
fn upload_with(
    config: &Config,
    vm: &VmConfig,
    upload: impl FnOnce(Shell, &[u8]) -> Result<()>,
) -> Result<PendingShellDotfile> {
    let shell = vm.shell;
    let source = load_source(config, shell)?.ok_or_else(|| {
        anyhow::anyhow!(
            "no shell dotfile available at {}",
            config.shell_dir.join(shell.dotfile()).display()
        )
    })?;
    upload_loaded(config, vm, source, |_| Ok(()), upload)
}

fn upload_loaded(
    config: &Config,
    vm: &VmConfig,
    source: ShellDotfile,
    verify: impl FnOnce(&PendingShellDotfile) -> Result<()>,
    upload: impl FnOnce(Shell, &[u8]) -> Result<()>,
) -> Result<PendingShellDotfile> {
    let ShellDotfile {
        shell,
        source: source_path,
        bytes,
        hash,
    } = source;
    let user = vm.effective_ssh_user(config.guest_credential_hardening)?;
    let target_path = dotfile_target(user, shell);
    let change = PendingShellDotfile {
        shell,
        source: source_path,
        hash,
        user,
        target: target_path,
    };
    verify(&change)?;
    upload(shell, &bytes)
        .with_context(|| format!("failed to upload {}", change.source.display()))?;
    mark_applied(config, vm, &change)?;
    Ok(change)
}

fn mark_decision(
    config: &Config,
    vm: &VmConfig,
    change: &PendingShellDotfile,
    decision: DotfileDecision,
) -> Result<()> {
    let mut state = load_state(config, vm);
    state.entries.insert(
        change.shell.slug().to_string(),
        DotfileEntry {
            hash: change.hash.clone(),
            decision,
            user: change.user.as_str().to_string(),
            path: change.target.clone(),
        },
    );
    write_state(config, vm, &state)
}

fn dotfile_target(user: SshUser, shell: Shell) -> String {
    format!("{}/{}", user.home(), shell.guest_rc_path())
}

fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Load the state file, treating missing, symlinked, unreadable, oversized or
/// corrupt files as an empty state so attach never fails on stale metadata.
fn load_state(config: &Config, vm: &VmConfig) -> ShellDotfilesState {
    let path = state_path(config, vm);
    match read_to_string_bounded(&path, MAX_STATE_BYTES) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_default(),
        Err(_) => ShellDotfilesState::default(),
    }
}

/// Persist the state atomically as a private (`0600`) file.
fn write_state(config: &Config, vm: &VmConfig, state: &ShellDotfilesState) -> Result<()> {
    let path = state_path(config, vm);
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("{} has no parent directory", path.display()))?;
    create_private_dir(parent).with_context(|| format!("failed to create {}", parent.display()))?;
    let raw = serde_json::to_vec_pretty(state)
        .with_context(|| format!("failed to serialize {}", path.display()))?;
    write_private_atomic(&path, raw)
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(())
}

/// Return true when `path` is a directory and not a symlink.
#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CString;
    use std::net::Ipv4Addr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::path::Path;

    fn is_real_dir(path: &Path) -> bool {
        fs::symlink_metadata(path)
            .map(|metadata| metadata.is_dir() && !metadata.file_type().is_symlink())
            .unwrap_or(false)
    }

    fn test_config(temp: &tempfile::TempDir) -> Config {
        Config {
            vms_dir: temp.path().join("vms"),
            shell_dir: temp.path().join("shell"),
            guest_credential_hardening: false,
            ..Config::default()
        }
    }

    fn test_vm(name: &str) -> VmConfig {
        VmConfig {
            name: name.to_string(),
            ..VmConfig::default()
        }
    }

    fn write_source(config: &Config, shell: Shell, contents: &[u8]) -> PathBuf {
        fs::create_dir_all(&config.shell_dir).unwrap();
        let path = config.shell_dir.join(shell.dotfile());
        fs::write(&path, contents).unwrap();
        path
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn state_path_is_inside_the_vm_directory() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        assert_eq!(
            state_path(&config, &vm),
            config.vms_dir.join("demo").join(STATE_FILE)
        );
    }

    #[test]
    fn write_creates_private_atomic_state_with_exact_fields() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        let source = write_source(&config, Shell::Bash, b"export A=1\n");
        let dotfile = load_source(&config, Shell::Bash).unwrap().unwrap();
        let change = PendingShellDotfile {
            shell: Shell::Bash,
            source,
            hash: dotfile.hash,
            user: SshUser::Root,
            target: "/root/.bashrc".to_string(),
        };

        mark_applied(&config, &vm, &change).unwrap();

        let path = state_path(&config, &vm);
        assert_eq!(mode(&path), 0o600);
        assert!(is_real_dir(&vm.dir(&config.vms_dir)));
        let raw = fs::read_to_string(&path).unwrap();
        let json: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["entries"]["bash"]["decision"], "applied");
        assert_eq!(json["entries"]["bash"]["hash"], change.hash);
        assert_eq!(json["entries"]["bash"]["user"], "root");
        assert_eq!(json["entries"]["bash"]["path"], "/root/.bashrc");

        let leftovers: Vec<_> = fs::read_dir(vm.dir(&config.vms_dir))
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .filter(|name| name.to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp file left behind: {leftovers:?}");
    }

    #[test]
    fn write_replaces_a_symlinked_state_without_following_it() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        let source = write_source(&config, Shell::Bash, b"content\n");
        let dotfile = load_source(&config, Shell::Bash).unwrap().unwrap();
        let change = PendingShellDotfile {
            shell: Shell::Bash,
            source,
            hash: dotfile.hash,
            user: SshUser::Root,
            target: "/root/.bashrc".to_string(),
        };

        let vm_dir = vm.dir(&config.vms_dir);
        fs::create_dir_all(&vm_dir).unwrap();
        let victim = temp.path().join("victim.txt");
        fs::write(&victim, b"keep").unwrap();
        let state = state_path(&config, &vm);
        symlink(&victim, &state).unwrap();

        mark_applied(&config, &vm, &change).unwrap();

        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        assert!(
            !fs::symlink_metadata(&state)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(mode(&state), 0o600);
    }

    #[test]
    fn reset_state_tolerates_missing_files_and_removes_files_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");

        reset_state(&config, &vm).unwrap();

        let vm_dir = vm.dir(&config.vms_dir);
        fs::create_dir_all(&vm_dir).unwrap();
        let state = state_path(&config, &vm);
        fs::write(&state, b"{}").unwrap();
        reset_state(&config, &vm).unwrap();
        assert!(!state.exists());

        let target = temp.path().join("target");
        fs::write(&target, b"keep").unwrap();
        symlink(&target, &state).unwrap();
        reset_state(&config, &vm).unwrap();
        assert!(!state.exists());
        assert!(target.exists(), "reset must not follow the symlink");
    }

    #[test]
    fn reset_state_refuses_a_directory() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        let state = state_path(&config, &vm);
        fs::create_dir_all(&state).unwrap();

        let err = reset_state(&config, &vm).unwrap_err().to_string();
        assert!(err.contains("refusing to delete"), "{err}");
        assert!(err.contains("directory"), "{err}");
        assert!(is_real_dir(&state));
    }

    #[test]
    fn load_source_missing_returns_none() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        assert_eq!(load_source(&config, Shell::Bash).unwrap(), None);
    }

    #[test]
    fn load_source_reads_regular_file_with_hash() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let path = write_source(&config, Shell::Zsh, b"export ZSH=1\n");

        let loaded = load_source(&config, Shell::Zsh).unwrap().unwrap();
        assert_eq!(loaded.shell, Shell::Zsh);
        assert_eq!(loaded.source, path);
        assert_eq!(loaded.bytes, b"export ZSH=1\n");
        assert_eq!(loaded.hash, hash_bytes(b"export ZSH=1\n"));
        assert_eq!(loaded.hash.len(), 64);
    }

    #[test]
    fn load_source_allows_symlink_to_regular_file() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        fs::create_dir_all(&config.shell_dir).unwrap();
        let real = temp.path().join("real-fish.fish");
        fs::write(&real, b"set -gx FOO bar\n").unwrap();
        let link = config.shell_dir.join(Shell::Fish.dotfile());
        symlink(&real, &link).unwrap();

        let loaded = load_source(&config, Shell::Fish).unwrap().unwrap();
        assert_eq!(loaded.bytes, b"set -gx FOO bar\n");
        assert_eq!(loaded.source, link);
    }

    #[test]
    fn load_source_rejects_directories() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        fs::create_dir_all(&config.shell_dir).unwrap();
        fs::create_dir(config.shell_dir.join(Shell::Bash.dotfile())).unwrap();

        let err = load_source(&config, Shell::Bash).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn load_source_rejects_oversized_files() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        write_source(&config, Shell::Bash, &vec![b'x'; MAX_DOTFILE_BYTES + 1]);

        let err = load_source(&config, Shell::Bash).unwrap_err().to_string();
        assert!(err.contains("exceeds maximum size"), "{err}");
    }

    #[test]
    fn load_source_accepts_exact_max_size_and_non_utf8_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let mut bytes = vec![0xffu8; MAX_DOTFILE_BYTES];
        bytes[0] = 0x00;
        write_source(&config, Shell::Bash, &bytes);

        let loaded = load_source(&config, Shell::Bash).unwrap().unwrap();
        assert_eq!(loaded.bytes, bytes);
    }

    #[test]
    fn load_source_rejects_fifo_without_blocking() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        fs::create_dir_all(&config.shell_dir).unwrap();
        let path = config.shell_dir.join(Shell::Bash.dotfile());
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(rc, 0, "mkfifo failed: {}", io::Error::last_os_error());

        let err = load_source(&config, Shell::Bash).unwrap_err().to_string();
        assert!(err.contains("not a regular file"), "{err}");
    }

    #[test]
    fn pending_change_prompts_on_first_attach_and_after_content_change() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");

        assert_eq!(pending_change(&config, &vm).unwrap(), None);

        let source = write_source(&config, Shell::Bash, b"first\n");
        let first = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(first.shell, Shell::Bash);
        assert_eq!(first.source, source);
        assert_eq!(first.user, SshUser::Root);
        assert_eq!(first.target, "/root/.bashrc");
        assert_eq!(first.hash, hash_bytes(b"first\n"));

        mark_applied(&config, &vm, &first).unwrap();
        assert_eq!(pending_change(&config, &vm).unwrap(), None);

        fs::write(&source, b"second\n").unwrap();
        let second = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(second.hash, hash_bytes(b"second\n"));
        assert_ne!(second.hash, first.hash);
    }

    #[test]
    fn skipped_change_still_suppresses_same_hash_until_next_change() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        let source = write_source(&config, Shell::Bash, b"initial\n");

        let change = pending_change(&config, &vm).unwrap().unwrap();
        mark_skipped(&config, &vm, &change).unwrap();
        assert_eq!(pending_change(&config, &vm).unwrap(), None);

        fs::write(&source, b"changed\n").unwrap();
        assert!(pending_change(&config, &vm).unwrap().is_some());

        let state = load_state(&config, &vm);
        assert_eq!(
            state.entries.get("bash").unwrap().decision,
            DotfileDecision::Skipped
        );
    }

    #[test]
    fn user_or_target_change_prompts_again() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let mut vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"same\n");

        let change = pending_change(&config, &vm).unwrap().unwrap();
        mark_applied(&config, &vm, &change).unwrap();
        assert_eq!(pending_change(&config, &vm).unwrap(), None);

        // A different effective SSH user changes both the user and target.
        vm.ssh_user = Some(SshUser::Ubuntu);
        let moved = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(moved.user, SshUser::Ubuntu);
        assert_eq!(moved.target, "/home/ubuntu/.bashrc");

        // Even with the same user/hash, a recorded path mismatch prompts.
        let wrong_target = PendingShellDotfile {
            target: "/root/.other".to_string(),
            ..moved.clone()
        };
        mark_applied(&config, &vm, &wrong_target).unwrap();
        let still_pending = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(still_pending.target, "/home/ubuntu/.bashrc");
    }

    #[test]
    fn shell_selection_and_state_entries_are_per_shell() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let mut vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");
        write_source(&config, Shell::Zsh, b"zsh\n");
        write_source(&config, Shell::Fish, b"fish\n");

        let bash = pending_change(&config, &vm).unwrap().unwrap();
        mark_applied(&config, &vm, &bash).unwrap();
        assert_eq!(pending_change(&config, &vm).unwrap(), None);

        vm.shell = Shell::Zsh;
        let zsh = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(zsh.shell, Shell::Zsh);
        assert_eq!(zsh.target, "/root/.zshrc");
        assert_eq!(zsh.hash, hash_bytes(b"zsh\n"));
        mark_skipped(&config, &vm, &zsh).unwrap();

        vm.shell = Shell::Fish;
        let fish = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(fish.target, "/root/.config/fish/config.fish");
        mark_applied(&config, &vm, &fish).unwrap();

        let state = load_state(&config, &vm);
        let keys: Vec<_> = state.entries.keys().cloned().collect();
        assert_eq!(keys, vec!["bash", "fish", "zsh"]);
        assert_eq!(state.entries["bash"].decision, DotfileDecision::Applied);
        assert_eq!(state.entries["zsh"].decision, DotfileDecision::Skipped);
        assert_eq!(state.entries["fish"].decision, DotfileDecision::Applied);

        // Switching back to a previously decided shell does not prompt.
        vm.shell = Shell::Bash;
        assert_eq!(pending_change(&config, &vm).unwrap(), None);
        vm.shell = Shell::Zsh;
        assert_eq!(pending_change(&config, &vm).unwrap(), None);
    }

    #[test]
    fn only_the_selected_shell_source_is_considered() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let mut vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");

        vm.shell = Shell::Zsh;
        assert_eq!(pending_change(&config, &vm).unwrap(), None);
    }

    #[test]
    fn pending_change_uses_hardened_effective_user_and_reports_config_errors() {
        let temp = tempfile::tempdir().unwrap();
        let mut config = test_config(&temp);
        config.guest_credential_hardening = true;
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");

        let change = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(change.user, SshUser::Hegn);
        assert_eq!(change.target, "/home/hegn/.bashrc");

        let mut root_vm = vm.clone();
        root_vm.ssh_user = Some(SshUser::Root);
        let err = pending_change(&config, &root_vm).unwrap_err().to_string();
        assert!(err.contains("guest credential hardening"), "{err}");
    }

    #[test]
    fn corrupt_or_symlinked_state_is_treated_as_empty() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");

        let state = state_path(&config, &vm);
        fs::create_dir_all(state.parent().unwrap()).unwrap();
        fs::write(&state, b"{not json").unwrap();
        assert!(pending_change(&config, &vm).unwrap().is_some());

        let target = temp.path().join("outside.json");
        fs::write(&target, b"{}").unwrap();
        fs::remove_file(&state).unwrap();
        symlink(&target, &state).unwrap();
        assert!(pending_change(&config, &vm).unwrap().is_some());

        // Applying replaces the symlink instead of writing through it.
        let change = pending_change(&config, &vm).unwrap().unwrap();
        mark_applied(&config, &vm, &change).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{}");
        assert!(
            !fs::symlink_metadata(&state)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn mark_decisions_preserve_other_entries_and_roundtrip() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let mut vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");
        write_source(&config, Shell::Fish, b"fish\n");

        let bash = pending_change(&config, &vm).unwrap().unwrap();
        mark_applied(&config, &vm, &bash).unwrap();
        vm.shell = Shell::Fish;
        let fish = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(fish.shell, Shell::Fish);
        mark_skipped(&config, &vm, &fish).unwrap();

        let raw = fs::read_to_string(state_path(&config, &vm)).unwrap();
        let mut parsed: ShellDotfilesState = serde_json::from_str(&raw).unwrap();
        assert_eq!(parsed.version, 1);
        assert_eq!(parsed.entries["bash"].decision, DotfileDecision::Applied);
        assert_eq!(parsed.entries["fish"].decision, DotfileDecision::Skipped);
        parsed.entries.remove("fish");
        let serialized = serde_json::to_string(&parsed).unwrap();
        assert!(serialized.contains("\"decision\":\"applied\""));
        assert!(serialized.contains("\"version\":1"));
    }

    #[test]
    fn upload_error_does_not_write_state() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");

        let err = upload_with(&config, &vm, |_, _| bail!("transport down")).unwrap_err();
        assert!(format!("{err:#}").contains("transport down"), "{err:#}");
        assert!(!state_path(&config, &vm).exists());
        assert!(pending_change(&config, &vm).unwrap().is_some());
    }

    #[test]
    fn successful_upload_records_applied_hash_of_uploaded_bytes() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"uploaded\n");
        let mut seen = Vec::new();

        let change = upload_with(&config, &vm, |shell, bytes| {
            assert_eq!(shell, Shell::Bash);
            seen.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();

        assert_eq!(seen, b"uploaded\n");
        assert_eq!(change.hash, hash_bytes(b"uploaded\n"));
        let state = load_state(&config, &vm);
        assert_eq!(state.entries["bash"].decision, DotfileDecision::Applied);
        assert_eq!(state.entries["bash"].hash, change.hash);
        assert!(pending_change(&config, &vm).unwrap().is_none());
    }

    #[test]
    fn upload_and_mark_rejects_a_missing_source_before_contacting_ssh() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        let target = SshTarget::new(
            "demo",
            Ipv4Addr::new(127, 0, 0, 1),
            "root",
            temp.path().join("missing-key"),
            temp.path().join("missing-known-hosts"),
        )
        .unwrap();

        let err = upload_and_mark(&config, &vm, &target)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no shell dotfile"), "{err}");
        assert!(!state_path(&config, &vm).exists());
    }

    #[test]
    fn upload_and_mark_rejects_target_user_mismatch_before_uploading() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");
        let target = SshTarget::new(
            "demo",
            Ipv4Addr::new(127, 0, 0, 1),
            "hegn",
            temp.path().join("key"),
            temp.path().join("known-hosts"),
        )
        .unwrap();

        // Non-hardened VM expects root, while the target authenticates as hegn.
        let err = upload_and_mark(&config, &vm, &target).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("user mismatch"), "{message}");
        assert!(message.contains("hegn"), "{message}");
        assert!(message.contains("root"), "{message}");
        assert!(!state_path(&config, &vm).exists());
        assert!(pending_change(&config, &vm).unwrap().is_some());
    }

    #[test]
    fn approved_upload_rejects_a_changed_source_before_contacting_ssh() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        let source = write_source(&config, Shell::Bash, b"first\n");
        let approved = pending_change(&config, &vm).unwrap().unwrap();
        fs::write(&source, b"second\n").unwrap();
        let target = SshTarget::new(
            "demo",
            Ipv4Addr::new(127, 0, 0, 1),
            "root",
            temp.path().join("missing-key"),
            temp.path().join("missing-known-hosts"),
        )
        .unwrap();

        let err = upload_approved_and_mark(&config, &vm, &target, &approved).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("changed after it was confirmed"),
            "{message}"
        );
        assert!(!message.contains("OpenSSH"), "{message}");
        assert!(!state_path(&config, &vm).exists());
        assert_eq!(
            pending_change(&config, &vm).unwrap().unwrap().hash,
            hash_bytes(b"second\n")
        );
    }

    #[test]
    fn approved_upload_rejects_a_shell_or_effective_user_change() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        write_source(&config, Shell::Bash, b"bash\n");
        write_source(&config, Shell::Zsh, b"zsh\n");
        let mut vm = test_vm("demo");
        let approved = pending_change(&config, &vm).unwrap().unwrap();

        vm.shell = Shell::Zsh;
        let target = SshTarget::new(
            "demo",
            Ipv4Addr::new(127, 0, 0, 1),
            "root",
            temp.path().join("missing-key"),
            temp.path().join("missing-known-hosts"),
        )
        .unwrap();
        let err = upload_approved_and_mark(&config, &vm, &target, &approved).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("changed after it was confirmed"),
            "{message}"
        );
        assert!(!state_path(&config, &vm).exists());

        // Changing hardening moves the effective SSH user from root to hegn.
        vm.shell = Shell::Bash;
        let mut hardened = config.clone();
        hardened.guest_credential_hardening = true;
        let hegn_target = SshTarget::new(
            "demo",
            Ipv4Addr::new(127, 0, 0, 1),
            "hegn",
            temp.path().join("missing-key"),
            temp.path().join("missing-known-hosts"),
        )
        .unwrap();
        let err = upload_approved_and_mark(&hardened, &vm, &hegn_target, &approved).unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("changed after it was confirmed"),
            "{message}"
        );
        assert!(!message.contains("identity"), "{message}");
        assert!(!state_path(&config, &vm).exists());
    }

    #[test]
    fn approved_upload_of_unchanged_source_uploads_exact_bytes_and_marks_applied() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"approved\n");
        let approved = pending_change(&config, &vm).unwrap().unwrap();
        let target = SshTarget::new(
            "demo",
            Ipv4Addr::LOCALHOST,
            "root",
            temp.path().join("key"),
            temp.path().join("known-hosts"),
        )
        .unwrap();
        let mut seen = Vec::new();

        let change = upload_approved_with(&config, &vm, &target, &approved, |shell, bytes| {
            assert_eq!(shell, Shell::Bash);
            seen.extend_from_slice(bytes);
            Ok(())
        })
        .unwrap();

        assert_eq!(seen, b"approved\n");
        assert_eq!(change, approved);
        let state = load_state(&config, &vm);
        assert_eq!(state.entries["bash"].decision, DotfileDecision::Applied);
        assert_eq!(state.entries["bash"].hash, approved.hash);
        assert!(pending_change(&config, &vm).unwrap().is_none());
    }

    #[test]
    fn approved_upload_still_rejects_a_target_user_mismatch_before_uploading() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"approved\n");
        let approved = pending_change(&config, &vm).unwrap().unwrap();
        let target = SshTarget::new(
            "demo",
            Ipv4Addr::LOCALHOST,
            "hegn",
            temp.path().join("key"),
            temp.path().join("known-hosts"),
        )
        .unwrap();
        let mut called = false;

        let err = upload_approved_with(&config, &vm, &target, &approved, |_, _| {
            called = true;
            Ok(())
        })
        .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("user mismatch"), "{message}");
        assert!(!called);
        assert!(!state_path(&config, &vm).exists());
    }

    #[test]
    fn validate_target_user_accepts_the_effective_user() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");

        assert_eq!(
            validate_target_user(&config, &vm, "root").unwrap(),
            SshUser::Root
        );
        let err = validate_target_user(&config, &vm, "")
            .unwrap_err()
            .to_string();
        assert!(err.contains("user mismatch"), "{err}");
        assert!(err.contains("''"), "{err}");
        assert!(err.contains("'root'"), "{err}");
    }

    #[test]
    fn failed_upload_preserves_previous_applied_entry() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        let source = write_source(&config, Shell::Bash, b"hash-a\n");

        let first = pending_change(&config, &vm).unwrap().unwrap();
        mark_applied(&config, &vm, &first).unwrap();

        fs::write(&source, b"hash-b\n").unwrap();
        let second = pending_change(&config, &vm).unwrap().unwrap();
        assert_ne!(second.hash, first.hash);

        let err = upload_with(&config, &vm, |_, _| bail!("transport down")).unwrap_err();
        assert!(format!("{err:#}").contains("transport down"), "{err:#}");

        let state = load_state(&config, &vm);
        let entry = state.entries.get("bash").unwrap();
        assert_eq!(entry.hash, first.hash);
        assert_eq!(entry.hash, hash_bytes(b"hash-a\n"));
        assert_eq!(entry.decision, DotfileDecision::Applied);

        let still_pending = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(still_pending.hash, second.hash);
        assert_eq!(still_pending.hash, hash_bytes(b"hash-b\n"));
    }

    #[test]
    fn oversized_state_file_is_treated_as_empty_and_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let config = test_config(&temp);
        let vm = test_vm("demo");
        write_source(&config, Shell::Bash, b"bash\n");

        let state_file = state_path(&config, &vm);
        fs::create_dir_all(state_file.parent().unwrap()).unwrap();
        fs::write(&state_file, vec![b'x'; MAX_STATE_BYTES as usize + 1]).unwrap();
        assert!(fs::metadata(&state_file).unwrap().len() > MAX_STATE_BYTES);

        assert_eq!(load_state(&config, &vm), ShellDotfilesState::default());
        let change = pending_change(&config, &vm).unwrap().unwrap();
        assert_eq!(change.hash, hash_bytes(b"bash\n"));

        mark_skipped(&config, &vm, &change).unwrap();
        assert!(fs::metadata(&state_file).unwrap().len() <= MAX_STATE_BYTES);
        let state = load_state(&config, &vm);
        let entry = state.entries.get("bash").unwrap();
        assert_eq!(entry.decision, DotfileDecision::Skipped);
        assert_eq!(entry.hash, change.hash);
        assert_eq!(mode(&state_file), 0o600);
        assert!(pending_change(&config, &vm).unwrap().is_none());
    }
}
