# Sessions, terminals and logs

A **session** is a shell or agent running inside a VM. `hegn attach` and `hegn open`
connect over SSH, so every session has its own guest terminal and several can run
at once. The serial console is the boot, provisioning and recovery channel.

```bash
hegn open my-app                          # boot if needed, SSH into the project
hegn attach my-app                        # SSH into a running or suspended VM
hegn attach --vm dev --command 'cargo test'
hegn attach --vm dev --serial             # serial console (recovery)
hegn launch my-app                        # start the configured agent (see below)
hegn logs                                 # list serial logs
```

- [Terminal integrations (herdr and tmux)](#terminal-integrations-herdr-and-tmux)
- [Herdr agent status inside the VM](#herdr-agent-status-inside-the-vm)
- [Attaching over SSH](#attaching-over-ssh)
- [Shell dotfiles](#shell-dotfiles)
- [The serial console](#the-serial-console)
- [Session logs](#session-logs)
- [Start diagnostics](#start-diagnostics)

---

## Terminal integrations (herdr and tmux)

In the TUI, both attaching (`Enter` / `s`) and launching an agent (`L`) use the configured
**integration** to decide where the session appears — inside `herdr` or `tmux`, hegn opens a new
tab or window and keeps the TUI running. The agent always runs inside the VM, never on the host.

On the CLI, `hegn launch` uses integrations, while `hegn open` and `hegn attach` always attach in
the current terminal.

### Modes

| Mode | Where the session appears |
| --- | --- |
| `auto` (default) | herdr if `HERDR_ENV=1`, else tmux if `TMUX` is set, else `external` |
| `herdr` | A new herdr tab running `hegn attach`. Requires running inside herdr. |
| `tmux` | A new tmux window running `hegn attach`. Requires running inside tmux. |
| `external` | Suspends the TUI and runs `hegn attach` in the current terminal. |
| `embedded` | The TUI's embedded terminal, which is the serial console (scrollback, not a full terminal emulator). TUI only. |

### What happens

- **tmux:** hegn runs `tmux new-window` with the project's name, in the project
  directory on the host. The window runs `hegn attach <project>`.
- **herdr:** hegn runs `herdr tab create --focus` with the project's name, waits
  until the new tab's shell accepts input, clears the echoed bootstrap lines
  (including scrollback), then replaces that shell with
  `hegn attach <project>` (`exec`). If the command cannot start, hegn closes the
  new tab; it never leaves a host shell in the project directory. Exiting or
  failing the attach closes the tab too.
- The tab or window name is the project name. Without a project it is the VM name.
- Each window is its own SSH session with its own guest PTY. Several windows can
  point at the same VM.
- `hegn launch --serial` passes `--serial` to the new window, so it attaches the
  serial console instead of SSH.

### Choosing the integration

Each setting overrides the one below it:

| Priority | Setting | Scope |
| --- | --- | --- |
| 1 (highest) | `hegn launch --integration <mode>` | This run |
| 2 | `integration` in the project's `hegn.toml` | This project |
| 3 | `integration` in a `[[launch.commands]]` entry | This command |
| 4 (lowest) | `integration` in the `[launch]` table of `config.toml` | Everything else (default `auto`) |

```toml
# config.toml
[launch]
integration = "auto"

[[launch.commands]]
name        = "review"
command     = "opencode"
integration = "tmux"        # only this command

# hegn.toml in a project
integration = "herdr"       # only this project
```

In the TUI, press `P` (project settings) and change the **Integration** row with
`←`/`→`. `r` saves and launches. The plain attach action in the TUI uses only the
global `[launch] integration` value.

### Herdr agent status inside the VM

When a session is attached inside herdr (`HERDR_ENV=1` and `HERDR_PANE_ID` set), hegn bridges agent
state from the guest to herdr without giving the guest access to the host herdr socket:

- **Sideband over the SSH PTY.** The host starts `ssh` under a PTY proxy and forwards
  `HEGN_HERDR_BRIDGE=1` with `SendEnv`. Guest hooks write only the OSC sequence
  `\x1b]7337;hegn-herdr;v1;<json>\x07` to `/dev/tty`; the host proxy strips it from the output
  stream and reports the validated state to the session's own `HERDR_PANE_ID`.
- **VM-labelled Herdr display.** Each host report also sets pane metadata
  `--display-agent "hegn · <vm> · <agent>"` (for example `hegn · main · opencode`) guarded by the
  reported agent and the host report source. Herdr's Agent sidebar therefore marks agents that
  come from hegn and names their VM; the guard hides the metadata automatically when the agent
  exits or another source replaces it. To colour those rows, style the `agent` sidebar token in
  Herdr's `config.toml` with a `contains = "hegn"` rule.
- **Shell hook.** `/etc/profile.d/hegn-herdr.sh` watches interactive bash/zsh sessions for
  manually started agents (`opencode`, `claude`, `codex`, ...). It reports `idle` when the agent
  starts and `release` when control returns to the prompt.
- **OpenCode plugin.** The root-owned template `/usr/local/share/hegn/opencode-herdr.js` is installed
  as the SSH user into `<ssh_home>/.config/opencode/plugins/hegn-herdr.js` on first boot. It maps
  OpenCode events to `working` (`session.status` busy/retry, `permission.replied`), `blocked`
  (`permission.updated`/`permission.ask`) and `idle` (`session.status` idle, `session.idle`).
- **Claude Code hooks.** `/usr/local/libexec/hegn-install-claude-hooks` merges hooks into
  `<ssh_home>/.claude/settings.json` idempotently, preserving existing user hooks. When run as root
  against a home not owned by root, it drops privileges to the home's owner before touching
  `.claude`. It runs during provisioning and again after every profile apply, so synced user hooks
  are kept. Mapping: `UserPromptSubmit`/`PreToolUse` → `working`,
  `PermissionRequest`/`Notification` (permission/elicitation) → `blocked`, `Stop` → `idle`,
  `SessionEnd` → `release`.

The guest hooks are gated on `HEGN_HERDR_BRIDGE=1` and are no-ops without it. Set
`[launch] herdr_agent_bridge = false` in `config.toml` to disable the bridge and the guest-side
hooks; outside herdr the feature is inactive. Which home receives the OpenCode plugin and Claude
hooks follows the VM's `ssh_user` (`/root` or `/home/hegn`; `/home/ubuntu` if selected). The
feature needs no firewall, TCP-forwarding or virtiofs change and works with `network = "off"`.

### Errors and fallbacks

| Situation | Result |
| --- | --- |
| `hegn launch` with `tmux` outside tmux | Error: `tmux launch integration requires running hegn inside tmux`. The VM still starts. |
| `hegn launch` with `herdr` outside herdr | Error: `herdr launch integration requires running hegn inside herdr`. |
| `herdr` not installed when the TUI attaches | Warning `herdr not found – attaching in this terminal`, then `external`. |
| `tmux` or `herdr` fails in the TUI | Error toast. An attach failure also opens an error dialog. |
| `auto` outside tmux and herdr | `external`. |

Multiple herdr tabs or tmux windows can attach to the same VM in parallel over SSH while the TUI
stays open. Only the serial console (`--serial`) is single-client.

---

## Attaching over SSH

```bash
hegn attach                       # the only running or suspended VM
hegn a --vm dev                   # VM dev (alias: a)
hegn attach parser                # the VM that hosts project parser
hegn attach --vm dev --command 'cargo test'
```

| Flag | Effect |
| --- | --- |
| `--vm <vm>` | Target a VM directly. Conflicts with a project argument. |
| `--command <cmd>` | Run one command over SSH in the project's guest directory, then exit. The exit code is passed through. |
| `--serial` | Use the serial console instead of SSH. |
| `--no-bar` | Serial only: do not reserve the status line. |

- `attach` restores a VM suspended by idle-suspend or quit-with-snapshot. It
  never boots an ordinary stopped VM and fails if no marker exists.
- With no argument, `attach` connects only when exactly one VM is running or
  suspended.
- A project argument also sets the guest working directory.
- `exit` or `Ctrl-D` ends only that session. The VM keeps running.
- The remote `cd` guard and login-shell handoff are generated for the VM's login
  shell: POSIX syntax for `bash`/`zsh` and fish syntax (`cd …; or …`,
  `exec $SHELL -l`) for `fish`. `--command` and launch command text is passed
  through unchanged and interpreted by the selected shell.
- Connection or authentication failures are reported as errors. hegn never falls
  back to the serial console.
- If the project membership changed while the VM was running, `attach` prints a
  warning. Run `hegn vm apply <vm>` to restart with the new membership. This ends
  running agents and SSH sessions.

### Other commands

| Command | Use |
| --- | --- |
| `hegn open <project>` | Boots the VM if needed, waits for provisioning and SSH, prints the guest path. `--command` runs one command. `--serial` uses the serial console. `--editor` or `--lazygit` open the project on the host instead. |
| `hegn vm shell <vm>` | Boots the VM if needed, then opens SSH in the project directory. It runs the VM's harness command, or a maintenance login shell when the VM has no harness (or you use the `shell` launch selector). `--project <name>` picks a member, `--serial` uses the serial console. |
| `hegn shell sync <vm>` | Copies the VM's current shell dotfile to the guest over SSH immediately and records it as applied. |

### Session branches

`hegn open` can create a git branch for the agent's work. It is off by default.

- Set `auto_branch = true` in `config.toml` to create a branch named
  `agent/hegn-session-<timestamp>` in the project when the VM is ready.
- `hegn open --no-branch` skips the branch for one run.
- Without this option the agent commits to the branch you have checked out.
- `attach` never creates a branch.

---

## Shell dotfiles

Each VM has a login shell (`bash` by default, or `zsh`/`fish`) that is separate
from its optional harness. You can keep a startup dotfile on the host in
`~/.config/hegn/shell/` (change it with `shell_dir` in `config.toml` or
`HEGN_SHELL_DIR`):

| Shell | Host source | Guest target (effective SSH user's home) |
| --- | --- | --- |
| `bash` | `~/.config/hegn/shell/bashrc` | `~/.bashrc` |
| `zsh` | `~/.config/hegn/shell/zshrc` | `~/.zshrc` |
| `fish` | `~/.config/hegn/shell/config.fish` | `~/.config/fish/config.fish` |

Only the dotfile for the VM's current shell is considered. Before every
interactive attach (`hegn attach`, `hegn open`, `hegn launch`, `hegn vm shell`;
over SSH or `--serial`; CLI and TUI), hegn checks whether that source file exists
and whether its content hash or target differs from the last recorded decision:

- **CLI prompt:** `y/N`, default **No**. TUI: a shell-dotfile modal showing the
  source, shell and target with **Apply** / **Skip**.
- **Apply** uploads the file over SSH into the effective SSH user's home. The
  guest writes it through a temp file with mode `0600` and an atomic rename.
  The confirmed source hash, shell, user and target are verified again right
  before uploading; a changed file or VM config fails closed without recording
  `applied`. In the TUI the held attach resumes immediately after the decision
  while the upload runs in the background; a failed upload warns without
  recording `applied`.
- **Skip** is remembered for the current content hash. Editing the file changes
  the hash, so the next attach asks again.
- **Non-interactive calls** never block: they print a hint that the dotfile is
  pending and leave it pending.
- **Serial attach** uses the same prompt. The upload runs over SSH on the control
  TAP; if SSH is unreachable, hegn warns and continues with the serial session.
- Decisions are stored per VM in `<vms_dir>/<vm>/shell-dotfiles.json` (`0600`,
  atomic, symlink-safe), per shell and target with the last hash and
  `applied`/`skipped` state. `hegn vm rebuild` and `hegn vm delete` reset it.
- Changing `shell` in `vm.toml` makes the new shell's dotfile relevant; the next
  attach asks for that file.
- `hegn shell sync <vm>` copies the current shell's dotfile immediately (SSH
  required) and records it as `applied`.

The file is data, not a command script run on the host; its contents are applied
inside the guest by the selected login shell on the next shell start.

---

## The serial console

```bash
hegn attach --vm dev --serial
hegn open my-app --serial
```

The bottom row of the terminal is a status bar:

```
 hegn ▸ my-app · OpenCode · pid 4242 · log session-…-my-app-4242.log   INPUT DIRECT · Ctrl-B/Ctrl-] detach
```

It shows the project, harness, VM process ID, the session log, and the input mode.

- **Detach:** `Ctrl-B` or `Ctrl-]`. Detaching leaves the VM running. Inside tmux,
  `Ctrl-B` is tmux's prefix, so use `Ctrl-]`.
- **Input is not checked.** `INPUT DIRECT` means input goes straight to the guest
  and skips the `tirith-core` check. For checked input, use the TUI terminal, or
  run `hegn check` on a command first.
- **Size:** the serial port cannot resize the guest, so the bar takes one row.
  Use `--no-bar` when a full-screen guest program needs every row. SSH sessions do
  not have this limit.
- **Shell-neutral login:** the serial login uses the VM's configured login shell;
  hegn's workspace/identity snippets and generated commands have POSIX and fish
  variants. A pending shell dotfile is prompted for before serial attach as
  described above; an unreachable SSH channel only warns and does not block the
  serial session.

---

## Session logs

Each VM boot writes its serial output to:

```text
~/.local/state/hegn/logs/session-<timestamp>-<project>-<pid>.log
```

The log covers boot, cloud-init, provisioning and serial-console use. SSH session
output is not recorded.

| Command | Use |
| --- | --- |
| `hegn logs` | List logs, newest first. |
| `hegn logs path [name]` | Print a log's path. Defaults to the newest. |
| `hegn logs show [name] --lines 80` | Print the end of a log, with terminal control sequences removed. |
| `hegn logs show --raw` | Print the exact bytes. Use only for logs you trust. |
| `hegn logs list --vm dev` | Only logs from the VM's member projects. `--vm` also works with `path` and `show`. |
| `hegn logs prune --keep 20` | Delete all but the newest N logs. |

Logs can contain secrets an agent printed, so hegn:

- creates them as `0600` files in a `0700` directory,
- refuses symlinks,
- strips control and bidi-override characters in `show` unless you pass `--raw`.

Pruning keeps the newest 50 logs by default. hegn prunes automatically on each
VM start. It only deletes `session-*.log` files and never deletes a log that a
running VM is writing to.

---

## Start diagnostics

If a VM fails to start, check these files in its run directory,
`~/.local/share/hegn/vms/<vm>/run/`:

| File | Contains |
| --- | --- |
| `hegn.log` | Lifecycle and start errors. The CLI error message points here. |
| `cloud-hypervisor.log` | Cloud Hypervisor (VMM) log. |
| `console-relay.log` | Serial relay errors. |
| `autosave.log` | Automatic checkpoint errors. |

```bash
hegn logs show <name>     # serial output, including failed starts
```

If one `virtiofsd` fails, hegn stops every daemon for that VM and keeps the serial
log, so the error stays available. See [Troubleshooting](troubleshooting.md).
