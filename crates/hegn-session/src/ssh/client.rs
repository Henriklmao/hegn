//! OpenSSH client wrapper for the guest control TAP.
//!
//! The argument list is fixed: the host's own `ssh_config` is ignored
//! (`-F /dev/null`), only the per-VM identity is offered, agent and forwarding
//! are disabled, and host keys are accepted on first use. The guest receives
//! the session context through the `HEGN_*` environment variables.
//!
//! Errors are classified from SSH's stderr so callers can tell a VM that has
//! not booted sshd yet from a stale guest key or a changed host key.

use std::ffi::OsString;
use std::io::{IsTerminal, Read, Write};
use std::net::Ipv4Addr;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use hegn_config::vm::SshUser;
use hegn_config::{Harness, Shell};

use super::SshError;
use crate::herdr_bridge::{HerdrReporter, herdr_pane_context, run_pty_proxy};
use crate::shell::dotfile_upload_command;

/// Guest-side session context forwarded through `SendEnv`.
#[derive(Debug, Clone, Default)]
pub struct GuestEnv {
    pub vm: String,
    pub project: String,
    pub harness: Option<Harness>,
    pub workspace: String,
    pub herdr_bridge: bool,
}

/// One resolved SSH destination for a running VM.
#[derive(Debug, Clone)]
pub struct SshTarget {
    pub vm: String,
    pub host: Ipv4Addr,
    pub user: String,
    pub key: PathBuf,
    pub known_hosts: PathBuf,
    pub port: u16,
    pub env: GuestEnv,
    pub herdr_agent: Option<String>,
}

/// A stderr signature that maps to a user-facing SSH failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClassifiedError {
    ConnectionRefused,
    PermissionDenied,
    HostKeyVerification,
    Unreachable,
}

const DEFAULT_PORT: u16 = 22;
const PROBE_INTERVAL: Duration = Duration::from_millis(250);
const MAX_SSH_STDERR_BYTES: usize = 8 * 1024;

impl SshTarget {
    /// Build a target for `user@host`, validating the user name.
    ///
    /// The port starts at [`DEFAULT_PORT`]; a `0` assigned later is treated as
    /// [`DEFAULT_PORT`] as well.
    pub fn new(
        vm: impl Into<String>,
        host: Ipv4Addr,
        user: impl Into<String>,
        key: PathBuf,
        known_hosts: PathBuf,
    ) -> Result<Self, SshError> {
        let user = user.into();
        validate_user(&user)?;
        Ok(Self {
            vm: vm.into(),
            host,
            user,
            key,
            known_hosts,
            port: DEFAULT_PORT,
            env: GuestEnv::default(),
            herdr_agent: None,
        })
    }

    /// Attach the guest session context forwarded to the remote command.
    pub fn with_env(mut self, env: GuestEnv) -> Self {
        self.env = env;
        self
    }

    /// Set the Herdr agent hint forwarded on direct interactive launches.
    pub fn with_herdr_agent(mut self, agent: impl Into<String>) -> Self {
        self.herdr_agent = Some(agent.into());
        self
    }

    /// Run a one-shot `true` on the guest without allocating a TTY.
    pub fn probe(&self) -> Result<(), SshError> {
        self.probe_with_program(Path::new("ssh"))
    }

    /// [`Self::probe`] with an explicit client binary, for tests.
    pub fn probe_with_program(&self, program: &Path) -> Result<(), SshError> {
        let mut command = Command::new(program);
        command.args(self.base_args(false, Some("true")));
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        self.apply_env(&mut command);

        let child = command
            .spawn()
            .map_err(|error| client_error(program, error))?;
        let run = run_client(program, child, None)?;
        if !run.status.success() {
            let raw = String::from_utf8_lossy(&run.stderr.bytes);
            return Err(self.stderr_error(raw.trim()));
        }
        if let Some(error) = run.stderr.error {
            return Err(client_error(program, error));
        }
        Ok(())
    }

    /// Probe until the guest accepts the key or `timeout` expires.
    ///
    /// The first probe runs immediately; retries are spaced by 250 ms. A zero
    /// timeout returns immediately without starting a client.
    pub fn wait_ready(&self, timeout: Duration) -> Result<(), SshError> {
        if timeout.is_zero() {
            return Err(self.timeout_error(timeout, "no probe was attempted"));
        }

        let started = Instant::now();
        let mut last = None;
        while started.elapsed() < timeout {
            match self.probe() {
                Ok(()) => return Ok(()),
                Err(error) => last = Some(error),
            }
            let elapsed = started.elapsed();
            if elapsed >= timeout {
                break;
            }
            std::thread::sleep((timeout - elapsed).min(PROBE_INTERVAL));
        }
        let last = last
            .map(|error| error.to_string())
            .unwrap_or_else(|| "no probe was attempted".to_string());
        Err(self.timeout_error(timeout, &last))
    }

    /// Open an interactive session, optionally running `command`.
    ///
    /// Allocates a TTY only when stdin is a terminal. The returned value is the
    /// remote exit code (or `128 + signal` when the client was signalled).
    pub fn interactive(&self, command: Option<&str>) -> Result<i32, SshError> {
        self.interactive_with_program(Path::new("ssh"), command)
    }

    /// [`Self::interactive`] with an explicit client binary, for tests.
    pub fn interactive_with_program(
        &self,
        program: &Path,
        command: Option<&str>,
    ) -> Result<i32, SshError> {
        self.interactive_with_options(program, command, false)
    }

    /// Open an interactive session, optionally routing it through the Herdr
    /// PTY/OSC sideband bridge.
    ///
    /// The proxy is used only when `herdr_agent_bridge` is requested, both
    /// stdin and stdout are terminals, and the host runs inside a Herdr pane.
    /// Otherwise the session uses inherited stdio exactly as before.
    pub fn interactive_with_options(
        &self,
        program: &Path,
        command: Option<&str>,
        herdr_agent_bridge: bool,
    ) -> Result<i32, SshError> {
        // A readiness probe turns auth/transport failures into targeted errors
        // before the terminal is handed over to the client.
        self.probe_with_program(program)?;

        let tty = std::io::stdin().is_terminal();
        let bridge = herdr_agent_bridge
            && tty
            && std::io::stdout().is_terminal()
            && herdr_pane_context().is_some();

        let mut client = Command::new(program);
        client.args(self.base_args(tty, command));
        // Only advertise the guest bridge when the host proxy is actually
        // active; guest hooks would otherwise emit unstripped OSC sequences.
        self.apply_env_with_bridge(&mut client, bridge);
        self.apply_herdr_agent_hint(&mut client);

        if bridge {
            let reporter = HerdrReporter::from_env_for_vm(&self.vm);
            let status = run_pty_proxy(
                client,
                self.herdr_agent.as_deref(),
                reporter,
                libc::STDIN_FILENO,
                libc::STDOUT_FILENO,
            )
            .map_err(|error| client_error(program, error))?;
            return self.exit_code(status);
        }

        client
            .stdin(Stdio::inherit())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit());
        let status = client
            .status()
            .map_err(|error| client_error(program, error))?;
        self.exit_code(status)
    }

    /// Install a shell rc dotfile into the guest home over a one-shot SSH
    /// connection, writing stdin to a temp file and atomically replacing the
    /// target with mode 0600.
    pub fn upload_shell_dotfile(&self, shell: Shell, contents: &[u8]) -> Result<(), SshError> {
        self.upload_shell_dotfile_with_program(Path::new("ssh"), shell, contents)
    }

    /// [`Self::upload_shell_dotfile`] with an explicit client binary, for tests.
    pub fn upload_shell_dotfile_with_program(
        &self,
        program: &Path,
        shell: Shell,
        contents: &[u8],
    ) -> Result<(), SshError> {
        let user = SshUser::from_name(&self.user).ok_or_else(|| SshError::InvalidUser {
            user: self.user.clone(),
        })?;
        let remote = dotfile_upload_command(user, shell);
        let mut command = Command::new(program);
        command.args(self.base_args(false, Some(&remote)));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        self.apply_env(&mut command);

        let child = command
            .spawn()
            .map_err(|error| client_error(program, error))?;
        let run = run_client(program, child, Some(contents))?;
        if !run.status.success() {
            let raw = String::from_utf8_lossy(&run.stderr.bytes);
            return Err(self.stderr_error(raw.trim()));
        }
        if let Some(error) = run.stderr.error {
            return Err(client_error(program, error));
        }
        if let Err(error) = run.write_result {
            return Err(SshError::Io {
                path: program.to_path_buf(),
                source: error,
            });
        }
        Ok(())
    }

    /// Build the user-facing failure for a non-zero client exit.
    fn stderr_error(&self, raw_stderr: &str) -> SshError {
        match self.classified_error(classify_stderr(raw_stderr)) {
            Some(error) => error,
            None => SshError::Transport {
                stderr: sanitize_guest_stderr(raw_stderr),
            },
        }
    }

    /// Translate the client's exit status into the remote session result.
    fn exit_code(&self, status: ExitStatus) -> Result<i32, SshError> {
        if let Some(code) = status.code() {
            if code == 255 {
                return Err(SshError::TransportAfterConnect {
                    vm: self.vm.clone(),
                    user: self.user.clone(),
                    host: self.host,
                });
            }
            return Ok(code);
        }
        if let Some(signal) = status.signal() {
            return Ok(128 + signal);
        }
        Ok(1)
    }

    /// The exact argument list passed to `ssh`.
    ///
    /// `tty` selects `-t` (allocate a remote TTY) versus `-T`; `command` is
    /// passed as a single argument after the destination.
    pub fn base_args(&self, tty: bool, command: Option<&str>) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::with_capacity(40);
        args.push("-F".into());
        args.push("/dev/null".into());
        args.push("-i".into());
        args.push(self.key.clone().into_os_string());

        let known_hosts = format_ssh_known_hosts_option(&self.known_hosts);
        let options: [OsString; 19] = [
            "IdentitiesOnly=yes".into(),
            known_hosts,
            "GlobalKnownHostsFile=/dev/null".into(),
            "StrictHostKeyChecking=accept-new".into(),
            "PasswordAuthentication=no".into(),
            "KbdInteractiveAuthentication=no".into(),
            "PreferredAuthentications=publickey".into(),
            "BatchMode=yes".into(),
            "ConnectTimeout=5".into(),
            "ServerAliveInterval=30".into(),
            "ServerAliveCountMax=3".into(),
            "ForwardAgent=no".into(),
            "ClearAllForwardings=yes".into(),
            "LogLevel=ERROR".into(),
            "SendEnv=HEGN_VM".into(),
            "SendEnv=HEGN_PROJECT".into(),
            "SendEnv=HEGN_HARNESS".into(),
            "SendEnv=HEGN_WORKSPACE".into(),
            "SendEnv=HEGN_HERDR_BRIDGE".into(),
        ];
        for option in options {
            args.push("-o".into());
            args.push(option);
        }

        let port = self.effective_port();
        if port != DEFAULT_PORT {
            args.push("-p".into());
            args.push(port.to_string().into());
        }

        args.push(if tty { "-t" } else { "-T" }.into());
        args.push("--".into());
        args.push(format!("{}@{}", self.user, self.host).into());
        if let Some(command) = command {
            args.push(command.into());
        }
        args
    }

    fn effective_port(&self) -> u16 {
        if self.port == 0 {
            DEFAULT_PORT
        } else {
            self.port
        }
    }

    /// Forward only non-empty context and scrub inherited `HEGN_*` variables
    /// from the host environment so stale values never leak into the guest.
    /// `HEGN_HARNESS` is always forwarded, using `"none"` when no harness is
    /// configured.
    fn apply_env(&self, command: &mut Command) {
        self.apply_env_with_bridge(command, self.env.herdr_bridge);
    }

    fn apply_env_with_bridge(&self, command: &mut Command, herdr_bridge: bool) {
        for (name, value) in [
            ("HEGN_VM", &self.env.vm),
            ("HEGN_PROJECT", &self.env.project),
            ("HEGN_WORKSPACE", &self.env.workspace),
        ] {
            if !value.is_empty() {
                command.env(name, value);
            } else {
                command.env_remove(name);
            }
        }
        let harness = self.env.harness.map(Harness::label).unwrap_or("none");
        command.env("HEGN_HARNESS", harness);
        if herdr_bridge {
            command.env("HEGN_HERDR_BRIDGE", "1");
        } else {
            command.env_remove("HEGN_HERDR_BRIDGE");
        }
    }

    /// Forward `HERDR_AGENT` to the ssh child so Herdr can detect direct
    /// launches, unless the user already provided a non-empty value.
    fn apply_herdr_agent_hint(&self, command: &mut Command) {
        let herdr_env = std::env::var("HERDR_ENV").ok();
        let existing_agent = std::env::var("HERDR_AGENT").ok();
        self.apply_herdr_agent_hint_from(command, herdr_env.as_deref(), existing_agent.as_deref());
    }

    fn apply_herdr_agent_hint_from(
        &self,
        command: &mut Command,
        herdr_env: Option<&str>,
        existing_agent: Option<&str>,
    ) {
        if herdr_env != Some("1") || existing_agent.is_some_and(|value| !value.is_empty()) {
            return;
        }
        let Some(agent) = self
            .herdr_agent
            .as_deref()
            .filter(|agent| !agent.is_empty())
        else {
            return;
        };
        command.env("HERDR_AGENT", agent);
    }

    fn classified_error(&self, classified: Option<ClassifiedError>) -> Option<SshError> {
        let classified = classified?;
        Some(match classified {
            ClassifiedError::ConnectionRefused => SshError::ConnectionRefused {
                vm: self.vm.clone(),
                user: self.user.clone(),
                host: self.host,
            },
            ClassifiedError::PermissionDenied => SshError::PermissionDenied {
                vm: self.vm.clone(),
                user: self.user.clone(),
                host: self.host,
            },
            ClassifiedError::HostKeyVerification => SshError::HostKeyVerification {
                vm: self.vm.clone(),
                host: self.host,
                known_hosts: self.known_hosts.clone(),
            },
            ClassifiedError::Unreachable => SshError::Unreachable {
                vm: self.vm.clone(),
                user: self.user.clone(),
                host: self.host,
            },
        })
    }

    fn timeout_error(&self, timeout: Duration, last: &str) -> SshError {
        SshError::Timeout {
            vm: self.vm.clone(),
            user: self.user.clone(),
            host: self.host,
            timeout,
            last: last.to_string(),
        }
    }
}

/// Classify an OpenSSH stderr message. Matching is case-insensitive.
pub fn classify_stderr(stderr: &str) -> Option<ClassifiedError> {
    let stderr = stderr.to_ascii_lowercase();
    if stderr.contains("connection refused") {
        Some(ClassifiedError::ConnectionRefused)
    } else if stderr.contains("permission denied") {
        Some(ClassifiedError::PermissionDenied)
    } else if stderr.contains("host key verification failed") {
        Some(ClassifiedError::HostKeyVerification)
    } else if stderr.contains("connection timed out") || stderr.contains("no route to host") {
        Some(ClassifiedError::Unreachable)
    } else {
        None
    }
}

/// Raw stderr captured from an ssh child, bounded while draining to EOF.
struct StderrCapture {
    bytes: Vec<u8>,
    error: Option<std::io::Error>,
}

/// Result of an ssh child whose stderr was captured bounded and drained.
struct ClientRun {
    status: ExitStatus,
    stderr: StderrCapture,
    write_result: std::io::Result<()>,
}

/// Run a spawned ssh client while draining its stderr to EOF.
///
/// At most [`MAX_SSH_STDERR_BYTES`] are kept, the rest is discarded without
/// closing the pipe, so verbose guest startup can never deadlock the child or
/// the stdin writer. Stderr errors are returned to the caller instead of being
/// propagated before a non-zero exit status can be classified.
fn run_client(
    program: &Path,
    mut child: Child,
    contents: Option<&[u8]>,
) -> Result<ClientRun, SshError> {
    let stdin = child.stdin.take();
    let stderr = child.stderr.take();
    let (status, stderr_capture, write_result) = std::thread::scope(|scope| {
        let writer = contents.map(|contents| {
            scope.spawn(move || -> std::io::Result<()> {
                if let Some(mut stdin) = stdin {
                    stdin.write_all(contents)?;
                }
                Ok(())
            })
        });
        let reader = scope.spawn(move || read_bounded_stderr(stderr));
        let status = child.wait();
        let write_result = writer
            .map(|handle| {
                handle
                    .join()
                    .unwrap_or_else(|_| Err(std::io::Error::other("stdin writer thread panicked")))
            })
            .unwrap_or(Ok(()));
        let stderr_capture = reader.join().unwrap_or_else(|_| StderrCapture {
            bytes: Vec::new(),
            error: Some(std::io::Error::other("stderr reader thread panicked")),
        });
        (status, stderr_capture, write_result)
    });
    let status = status.map_err(|error| client_error(program, error))?;
    Ok(ClientRun {
        status,
        stderr: stderr_capture,
        write_result,
    })
}

fn read_bounded_stderr(stderr: Option<ChildStderr>) -> StderrCapture {
    let mut bytes = Vec::new();
    let Some(mut stderr) = stderr else {
        return StderrCapture { bytes, error: None };
    };
    let mut error = None;
    let mut buf = [0u8; 4096];
    loop {
        match stderr.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                let remaining = MAX_SSH_STDERR_BYTES.saturating_sub(bytes.len());
                if remaining > 0 {
                    bytes.extend_from_slice(&buf[..read.min(remaining)]);
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => {
                error = Some(err);
                break;
            }
        }
    }
    StderrCapture { bytes, error }
}

/// Sanitize guest stderr before exposing it in an error message.
///
/// Control and bidi characters are replaced line by line so line breaks from
/// the guest survive while terminal escape sequences never reach the host.
/// The final string is capped at [`MAX_SSH_STDERR_BYTES`] on a UTF-8 boundary,
/// because lossy decoding of invalid bytes can expand the raw capture.
fn sanitize_guest_stderr(stderr: &str) -> String {
    let sanitized = stderr
        .trim()
        .lines()
        .map(crate::logs::sanitize_label)
        .collect::<Vec<_>>()
        .join("\n");
    if sanitized.len() <= MAX_SSH_STDERR_BYTES {
        return sanitized;
    }
    let mut text = sanitized;
    let mut cut = MAX_SSH_STDERR_BYTES;
    while cut > 0 && !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
    text
}

/// Format `UserKnownHostsFile=<path>` safely for OpenSSH's `ssh_config`
/// option parser: escape `%` tokens (`%` -> `%%`) and quote paths containing
/// whitespace, quote characters or backslashes so OpenSSH cannot split them
/// into multiple paths or expand tokens.
fn format_ssh_known_hosts_option(path: &Path) -> OsString {
    if let Some(text) = path.to_str() {
        let escaped = text.replace('%', "%%");
        let needs_quotes = escaped
            .chars()
            .any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\');
        if needs_quotes {
            // Inside double quotes OpenSSH turns `\"` into a literal quote and
            // `\\` into a literal backslash; single quotes are literal. Escape
            // backslashes first so the quote escapes are not doubled again.
            let quoted = escaped.replace('\\', "\\\\").replace('"', "\\\"");
            return OsString::from(format!("UserKnownHostsFile=\"{quoted}\""));
        }
        return OsString::from(format!("UserKnownHostsFile={escaped}"));
    }
    let mut known_hosts = OsString::from("UserKnownHostsFile=");
    known_hosts.push(path.as_os_str());
    known_hosts
}

fn validate_user(user: &str) -> Result<(), SshError> {
    let invalid = user.is_empty()
        || user.starts_with('-')
        || !user
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    if invalid {
        return Err(SshError::InvalidUser {
            user: user.to_string(),
        });
    }
    Ok(())
}

fn client_error(program: &Path, error: std::io::Error) -> SshError {
    if error.kind() == std::io::ErrorKind::NotFound {
        return SshError::MissingClient;
    }
    SshError::Io {
        path: program.to_path_buf(),
        source: error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(user: &str) -> SshTarget {
        SshTarget::new(
            "rust",
            Ipv4Addr::new(10, 0, 0, 2),
            user,
            PathBuf::from("/tmp/hegn/key"),
            PathBuf::from("/tmp/hegn/known_hosts"),
        )
        .unwrap()
    }

    fn args(target: &SshTarget, tty: bool, command: Option<&str>) -> Vec<String> {
        target
            .base_args(tty, command)
            .into_iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn known_hosts_option_quotes_and_escapes_the_path() {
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
                format_ssh_known_hosts_option(Path::new(path)),
                OsString::from(expected),
                "{path}"
            );
        }
    }

    #[test]
    fn base_args_are_exact_and_ordered() {
        let target = target("hegn");
        assert_eq!(
            args(&target, false, None),
            vec![
                "-F",
                "/dev/null",
                "-i",
                "/tmp/hegn/key",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "UserKnownHostsFile=/tmp/hegn/known_hosts",
                "-o",
                "GlobalKnownHostsFile=/dev/null",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "-o",
                "PasswordAuthentication=no",
                "-o",
                "KbdInteractiveAuthentication=no",
                "-o",
                "PreferredAuthentications=publickey",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                "-o",
                "ServerAliveInterval=30",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "ForwardAgent=no",
                "-o",
                "ClearAllForwardings=yes",
                "-o",
                "LogLevel=ERROR",
                "-o",
                "SendEnv=HEGN_VM",
                "-o",
                "SendEnv=HEGN_PROJECT",
                "-o",
                "SendEnv=HEGN_HARNESS",
                "-o",
                "SendEnv=HEGN_WORKSPACE",
                "-o",
                "SendEnv=HEGN_HERDR_BRIDGE",
                "-T",
                "--",
                "hegn@10.0.0.2",
            ]
        );
    }

    #[test]
    fn tty_flag_selects_t_and_the_command_is_one_trailing_argument() {
        let target = target("hegn");
        let with_tty = args(&target, true, Some("cargo test --all"));
        assert!(with_tty.contains(&"-t".to_string()));
        assert!(!with_tty.contains(&"-T".to_string()));
        assert_eq!(with_tty.last().unwrap(), "cargo test --all");
        assert_eq!(with_tty[with_tty.len() - 2], "hegn@10.0.0.2");
        assert_eq!(with_tty[with_tty.len() - 3], "--");
        assert_eq!(with_tty[with_tty.len() - 4], "-t");

        let without_tty = args(&target, false, None);
        assert!(without_tty.contains(&"-T".to_string()));
        assert!(!without_tty.contains(&"-t".to_string()));
    }

    #[test]
    fn ports_default_to_22_and_omit_the_flag() {
        let mut target = target("hegn");
        assert!(!args(&target, false, None).contains(&"-p".to_string()));

        target.port = 0;
        assert!(!args(&target, false, None).contains(&"-p".to_string()));

        target.port = 2222;
        let with_port = args(&target, false, None);
        let index = with_port.iter().position(|arg| arg == "-p").unwrap();
        assert_eq!(with_port[index + 1], "2222");
        let dash_index = with_port.iter().position(|arg| arg == "--").unwrap();
        assert!(index < dash_index);
    }

    #[test]
    fn users_are_validated() {
        for user in ["root", "hegn", "ubuntu", "agent_1", "user-2"] {
            assert!(
                SshTarget::new(
                    "rust",
                    Ipv4Addr::LOCALHOST,
                    user,
                    PathBuf::from("/k"),
                    PathBuf::from("/h")
                )
                .is_ok()
            );
        }
        for user in [
            "",
            "-oProxyCommand=evil",
            "root user",
            "../x",
            "ROOT",
            "a@b",
        ] {
            assert!(
                matches!(
                    SshTarget::new(
                        "rust",
                        Ipv4Addr::LOCALHOST,
                        user,
                        PathBuf::from("/k"),
                        PathBuf::from("/h")
                    ),
                    Err(SshError::InvalidUser { .. })
                ),
                "accepted {user:?}"
            );
        }
    }

    #[test]
    fn stderr_classification_covers_every_known_failure() {
        assert_eq!(
            classify_stderr("ssh: connect to host 10.0.0.2 port 22: Connection refused"),
            Some(ClassifiedError::ConnectionRefused)
        );
        assert_eq!(
            classify_stderr("hegn@10.0.0.2: Permission denied (publickey)."),
            Some(ClassifiedError::PermissionDenied)
        );
        assert_eq!(
            classify_stderr(
                "@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed."
            ),
            Some(ClassifiedError::HostKeyVerification)
        );
        assert_eq!(
            classify_stderr("ssh: connect to host 10.0.0.2 port 22: Connection timed out"),
            Some(ClassifiedError::Unreachable)
        );
        assert_eq!(
            classify_stderr("ssh: connect to host 10.0.0.2 port 22: No route to host"),
            Some(ClassifiedError::Unreachable)
        );
        assert_eq!(classify_stderr("ssh: something unexpected"), None);
        assert_eq!(classify_stderr(""), None);
    }

    #[test]
    fn missing_client_binary_is_reported() {
        let target = target("hegn");
        assert!(matches!(
            target.probe_with_program(Path::new("/nonexistent/ssh")),
            Err(SshError::MissingClient)
        ));
        assert!(matches!(
            target.interactive_with_program(Path::new("/nonexistent/ssh"), None),
            Err(SshError::MissingClient)
        ));
    }

    #[test]
    fn a_stand_in_program_can_succeed_without_a_guest() {
        let target = target("hegn");
        // `/bin/true` ignores the ssh arguments and exits 0; this exercises the
        // spawn path without opening a network connection.
        if Path::new("/bin/true").exists() {
            target.probe_with_program(Path::new("/bin/true")).unwrap();
        }
    }

    #[test]
    fn zero_timeout_fails_without_spawning_a_client() {
        let target = target("hegn");
        let error = target.wait_ready(Duration::ZERO).unwrap_err();
        match error {
            SshError::Timeout { vm, user, host, .. } => {
                assert_eq!(vm, "rust");
                assert_eq!(user, "hegn");
                assert_eq!(host, Ipv4Addr::new(10, 0, 0, 2));
            }
            other => panic!("expected a timeout, got {other:?}"),
        }
    }

    #[test]
    fn exit_status_maps_codes_and_signals() {
        let target = target("hegn");
        assert_eq!(target.exit_code(ExitStatus::from_raw(0)).unwrap(), 0);
        assert_eq!(target.exit_code(ExitStatus::from_raw(1 << 8)).unwrap(), 1);
        assert_eq!(
            target.exit_code(ExitStatus::from_raw(254 << 8)).unwrap(),
            254
        );
        assert_eq!(
            target
                .exit_code(ExitStatus::from_raw(libc::SIGTERM))
                .unwrap(),
            128 + libc::SIGTERM
        );
        assert!(matches!(
            target.exit_code(ExitStatus::from_raw(255 << 8)),
            Err(SshError::TransportAfterConnect { .. })
        ));
    }

    fn write_fake(dir: &std::path::Path, name: &str, body: &str) -> PathBuf {
        crate::test_support::write_script(dir, name, body)
    }

    fn env_value(command: &Command, key: &str) -> Option<Option<String>> {
        command
            .get_envs()
            .find(|(name, _)| name.to_str() == Some(key))
            .map(|(_, value)| value.map(|value| value.to_string_lossy().into_owned()))
    }

    #[test]
    fn herdr_agent_builder_and_env_hint_rules() {
        let hinted = target("hegn").with_herdr_agent("claude");
        assert_eq!(hinted.herdr_agent.as_deref(), Some("claude"));

        let mut command = Command::new("ssh");
        hinted.apply_herdr_agent_hint_from(&mut command, Some("1"), None);
        assert_eq!(
            env_value(&command, "HERDR_AGENT"),
            Some(Some("claude".to_string()))
        );

        let mut command = Command::new("ssh");
        hinted.apply_herdr_agent_hint_from(&mut command, Some("1"), Some(""));
        assert_eq!(
            env_value(&command, "HERDR_AGENT"),
            Some(Some("claude".to_string()))
        );

        let mut command = Command::new("ssh");
        hinted.apply_herdr_agent_hint_from(&mut command, Some("1"), Some("codex"));
        assert_eq!(env_value(&command, "HERDR_AGENT"), None);

        let mut command = Command::new("ssh");
        hinted.apply_herdr_agent_hint_from(&mut command, None, None);
        assert_eq!(env_value(&command, "HERDR_AGENT"), None);

        let mut command = Command::new("ssh");
        target("hegn").apply_herdr_agent_hint_from(&mut command, Some("1"), None);
        assert_eq!(env_value(&command, "HERDR_AGENT"), None);
    }

    #[test]
    fn probe_forwards_hegn_herdr_bridge_only_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("env");
        let program = write_fake(
            dir.path(),
            "fake-ssh",
            &format!(
                "printf '%s' \"${{HEGN_HERDR_BRIDGE-unset}}\" > '{}'\n",
                output.display()
            ),
        );

        let mut active = target("hegn");
        active.env.herdr_bridge = true;
        active.probe_with_program(&program).unwrap();
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "1");

        let mut inactive = target("hegn");
        inactive.env.herdr_bridge = false;
        inactive.probe_with_program(&program).unwrap();
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "unset");
    }

    #[test]
    fn direct_interactive_path_never_advertises_a_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("env");
        let program = write_fake(
            dir.path(),
            "fake-ssh",
            &format!(
                "for last; do :; done\n\
                 if [ \"$last\" = true ]; then exit 0; fi\n\
                 printf '%s' \"${{HEGN_HERDR_BRIDGE-unset}}\" > '{}'\n\
                 exit 0\n",
                output.display()
            ),
        );
        let mut target = target("hegn");
        target.env.herdr_bridge = true;
        assert_eq!(
            target
                .interactive_with_options(&program, None, false)
                .unwrap(),
            0
        );
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "unset");
    }

    #[test]
    fn interactive_maps_exit_255_to_transport_after_connect() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_fake(
            dir.path(),
            "fake-ssh",
            "for last; do :; done\n\
             if [ \"$last\" = true ]; then exit 0; fi\n\
             exit 255\n",
        );
        let target = target("hegn");
        assert!(matches!(
            target.interactive_with_program(&program, None),
            Err(SshError::TransportAfterConnect { .. })
        ));
    }

    #[test]
    fn probe_always_forwards_harness_label_or_none() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("env");
        let program = write_fake(
            dir.path(),
            "fake-ssh",
            &format!(
                "printf '%s' \"${{HEGN_HARNESS-unset}}\" > '{}'\n",
                output.display()
            ),
        );

        let mut unset = target("hegn");
        unset.env.vm = String::new();
        unset.probe_with_program(&program).unwrap();
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "none");

        let mut with_harness = target("hegn");
        with_harness.env.harness = Some(Harness::ClaudeCode);
        with_harness.probe_with_program(&program).unwrap();
        assert_eq!(std::fs::read_to_string(&output).unwrap(), "Claude Code");
    }

    #[test]
    fn upload_shell_dotfile_args_stdin_and_mode() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let args_file = dir.path().join("args");
        let program = write_fake(
            dir.path(),
            "fake-ssh",
            &format!(
                "printf '%s\\n' \"$@\" > '{args}'\n\
                 last=\"\"\n\
                 for arg in \"$@\"; do last=\"$arg\"; done\n\
                 HOME='{home}'\n\
                 export HOME\n\
                 rewritten=$(printf '%s' \"$last\" | sed \"s|/home/hegn|$HOME|g\")\n\
                 sh -c \"$rewritten\"\n",
                args = args_file.display(),
                home = home.display(),
            ),
        );
        let contents = b"set -gx HEGN_TEST 'ok'\n";
        let target = target("hegn");

        target
            .upload_shell_dotfile_with_program(&program, Shell::Fish, contents)
            .unwrap();

        let recorded = std::fs::read_to_string(&args_file).unwrap();
        let args: Vec<&str> = recorded.lines().collect();
        assert!(args.contains(&"-T"));
        assert!(!args.contains(&"-t"));
        assert_eq!(
            *args.last().unwrap(),
            dotfile_upload_command(SshUser::Hegn, Shell::Fish)
        );
        assert!(args.last().unwrap().starts_with("/bin/sh -c '"));
        assert!(
            args.last()
                .unwrap()
                .contains("/home/hegn/.config/fish/config.fish")
        );

        let target_path = home.join(".config/fish/config.fish");
        assert_eq!(std::fs::read(&target_path).unwrap(), contents);
        let mode = std::fs::metadata(&target_path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let leftovers: Vec<_> = std::fs::read_dir(target_path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(".hegn-dotfile."))
            .collect();
        assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
    }

    #[test]
    fn upload_shell_dotfile_reports_classified_and_transport_errors() {
        let dir = tempfile::tempdir().unwrap();
        let denied = write_fake(
            dir.path(),
            "denied-ssh",
            "cat >/dev/null\necho 'hegn@10.0.0.2: Permission denied (publickey).' >&2\nexit 255\n",
        );
        let target = target("hegn");
        let result = target.upload_shell_dotfile_with_program(&denied, Shell::Bash, b"x");
        assert!(
            matches!(&result, Err(SshError::PermissionDenied { .. })),
            "unexpected upload result: {result:?}"
        );

        let broken = write_fake(
            dir.path(),
            "broken-ssh",
            "echo 'remote write failed' >&2\nexit 1\n",
        );
        // Large contents force the stdin writer to observe a broken pipe while
        // the client still drains stderr and classifies the failure.
        let big = vec![b'x'; 1024 * 1024];
        match target.upload_shell_dotfile_with_program(&broken, Shell::Zsh, &big) {
            Err(SshError::Transport { stderr }) => {
                assert_eq!(stderr, "remote write failed");
            }
            other => panic!("expected transport error, got {other:?}"),
        }
    }

    #[test]
    fn upload_shell_dotfile_rejects_unknown_guest_user() {
        let target = target("agent_1");
        let result = target.upload_shell_dotfile_with_program(
            Path::new("/nonexistent/ssh"),
            Shell::Bash,
            b"x",
        );
        assert!(
            matches!(&result, Err(SshError::InvalidUser { user }) if user == "agent_1"),
            "unexpected upload result: {result:?}"
        );
    }

    #[test]
    fn upload_shell_dotfile_bounds_and_sanitizes_guest_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_fake(
            dir.path(),
            "noisy-ssh",
            "cat >/dev/null\n\
             printf '%s\\n' 'readable failure' >&2\n\
             printf '%s\\n' '\x1b[31mred\x1b[0m bidi \u{202e} c1 \u{009b}31m' >&2\n\
             i=0\n\
             while [ \"$i\" -lt 400 ]; do\n\
               printf '%s' '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef' >&2\n\
               i=$((i+1))\n\
             done\n\
             exit 1\n",
        );
        let target = target("hegn");

        match target.upload_shell_dotfile_with_program(&program, Shell::Bash, b"x") {
            Err(SshError::Transport { stderr }) => {
                assert!(
                    stderr.len() <= MAX_SSH_STDERR_BYTES,
                    "stderr not bounded: {} bytes",
                    stderr.len()
                );
                assert!(stderr.starts_with("readable failure\n"), "{stderr:?}");
                assert!(stderr.contains("?[31mred?[0m"), "{stderr:?}");
                assert!(
                    !stderr.chars().any(|ch| ch.is_control() && ch != '\n'),
                    "control character in {stderr:?}"
                );
                assert!(
                    !stderr.chars().any(|ch| matches!(
                        ch as u32,
                        0x061C
                            | 0x200B..=0x200F
                            | 0x2028..=0x202E
                            | 0x2066..=0x2069
                            | 0xFEFF
                    )),
                    "bidi control in {stderr:?}"
                );
            }
            other => panic!("expected transport error, got {other:?}"),
        }
    }

    #[test]
    fn upload_shell_dotfile_bounds_invalid_utf8_stderr_after_lossy_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_fake(
            dir.path(),
            "binary-ssh",
            "cat >/dev/null\n\
             i=0\n\
             while [ \"$i\" -lt 2000 ]; do\n\
               printf '\\377\\377\\377\\377\\377\\377\\377\\377' >&2\n\
               i=$((i+1))\n\
             done\n\
             exit 1\n",
        );
        let target = target("hegn");
        match target.upload_shell_dotfile_with_program(&program, Shell::Bash, b"x") {
            Err(SshError::Transport { stderr }) => {
                assert!(
                    stderr.len() <= MAX_SSH_STDERR_BYTES,
                    "stderr not bounded after lossy conversion: {} bytes",
                    stderr.len()
                );
                assert!(
                    stderr.is_char_boundary(stderr.len()),
                    "budget must cut on a UTF-8 boundary"
                );
                assert!(!stderr.chars().any(|ch| ch.is_control() && ch != '\n'));
            }
            other => panic!("expected transport error, got {other:?}"),
        }
    }

    #[test]
    fn probe_bounds_and_sanitizes_guest_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let program = write_fake(
            dir.path(),
            "noisy-probe",
            "printf '%s\\n' 'probe failure' >&2\n\
             printf '%s\\n' '\x1b[31mred\x1b[0m bidi \u{202e}' >&2\n\
             i=0\n\
             while [ \"$i\" -lt 400 ]; do\n\
               printf '%s' '0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef' >&2\n\
               i=$((i+1))\n\
             done\n\
             exit 255\n",
        );
        let target = target("hegn");
        match target.probe_with_program(&program) {
            Err(SshError::Transport { stderr }) => {
                assert!(
                    stderr.len() <= MAX_SSH_STDERR_BYTES,
                    "probe stderr not bounded: {} bytes",
                    stderr.len()
                );
                assert!(stderr.starts_with("probe failure\n"), "{stderr:?}");
                assert!(stderr.contains("?[31mred?[0m"), "{stderr:?}");
                assert!(
                    !stderr.chars().any(|ch| ch.is_control() && ch != '\n'),
                    "control character in {stderr:?}"
                );
                assert!(
                    !stderr.chars().any(|ch| matches!(
                        ch as u32,
                        0x061C
                            | 0x200B..=0x200F
                            | 0x2028..=0x202E
                            | 0x2066..=0x2069
                            | 0xFEFF
                    )),
                    "bidi control in {stderr:?}"
                );
            }
            other => panic!("expected transport error, got {other:?}"),
        }
    }

    #[test]
    fn upload_shell_dotfile_drains_verbose_stderr_while_writing_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let count_file = dir.path().join("stdin-bytes");
        let program = write_fake(
            dir.path(),
            "loud-ssh",
            &format!(
                "i=0\n\
                 while [ \"$i\" -lt 2000 ]; do\n\
                   printf '%s' 'xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx' >&2\n\
                   i=$((i+1))\n\
                 done\n\
                 cat | wc -c > '{}'\n\
                 exit 0\n",
                count_file.display()
            ),
        );
        let contents = vec![b'x'; 1024 * 1024];
        let target = target("hegn");
        target
            .upload_shell_dotfile_with_program(&program, Shell::Bash, &contents)
            .unwrap();
        let written: usize = std::fs::read_to_string(&count_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(written, contents.len());
    }
}
