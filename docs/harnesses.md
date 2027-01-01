# Harnesses, profiles and launch commands

A **harness** is the optional coding agent that runs inside a VM, such as OpenCode
or Claude Code. A **shell** is the login shell used for SSH, serial and launch
sessions (`bash`, `zsh` or `fish`). A **profile** gives a harness your API keys,
config files and skills. A **launch command** starts it in a terminal.

- [Harness presets](#harness-presets)
- [Shell and dotfiles](#shell-and-dotfiles)
- [Updating harnesses and toolchains](#updating-harnesses-and-toolchains)
- [Profiles and API keys](#profiles-and-api-keys)
- [Skill sync](#skill-sync)
- [Launch commands](#launch-commands)

---

## Harness presets

Harnesses are optional: a VM can run with no coding agent (`none`). In the TUI,
press `n` to create a VM and pick its harness, shell and toolchain configs. From the
CLI:

```bash
hegn vm create my-app --harness opencode --shell zsh
hegn vm create my-app --harness claude-code --profile rust,python
hegn vm create scratch --harness none
```

| `--harness` | Installs | Command started |
| --- | --- | --- |
| `none` (default) | Base tools only. No agent. | maintenance shell |
| `opencode` | Node.js 22, `@opencode/cli` | `opencode` |
| `claude-code` | Node.js 22, `@anthropic-ai/claude-code` | `claude` |
| `codex` | Node.js 22, `@openai/codex` | `codex` |
| `pi` | Node.js 22, `@earendil-works/pi-coding-agent` | `pi` |
| `prime-agent` | Python 3, pip, venv, Prime Agent install script | `prime-agent` |
| `aider` | Python 3, pip, `aider-chat` | `aider` |
| `gemini-cli` | Node.js 22, `@google/gemini-cli` | `gemini` |

Every VM includes the base tools `git`, `curl`, `ca-certificates`, `ripgrep`,
`fd-find`, `less` and `jq`, whether or not it has a harness. Harness presets add
their runtime; presets for Node.js also install `build-essential`. Node.js 22 comes
from NodeSource when the guest has no Node.js or an older one.

The shell is a separate setting: `--shell bash|zsh|fish` (or global `shell`, which
defaults to `bash`). `shell` is not a harness value; legacy `--harness shell` is
accepted as an alias for `none` with a hint, and `harness = "shell"` in config reads
as no harness. `zsh` and `fish` are installed via apt during provisioning.

`--profile` adds toolchain configs on top of the optional harness preset. Built-in
configs are `rust`, `python`, `node`, `svelte`, `go`, `cpp`, `java` and `ml`.
Separate several with commas. `hegn vm profiles` lists the built-in and your own.

### First boot

- Provisioning runs on every boot. `open`, `launch` and `vm shell` wait for it to
  finish. The TUI waits before an auto-launch.
- The harness installer runs again only when the package list, the toolchain
  configs, the install commands or the shell change. A package-only change does
  not re-download the toolchains.
- Selecting `zsh` or `fish` installs the shell and sets it as the login shell for
  the effective SSH user, `root` and the serial-autologin user (`hegn` under
  credential hardening, otherwise `root`). Cloud-init starts `hegn` on `/bin/bash`
  until the package is installed, then provisioning switches it.
- Existing VMs need `hegn vm apply <vm>` or a restart after changing the shell or
  picking up a new cloud-init seed (current seed version: 21). A rebuild is not
  required for a shell change.
- Provisioning needs working DNS and the guarded network.

---

## Shell and dotfiles

The shell is configured globally with `shell` in `config.toml` and per VM with
`shell` in `vm.toml` (`bash`, `zsh` or `fish`; default `bash`).

- Guest snippets exist in POSIX form (loaded by bash and zsh) and as fish files
  under `/etc/fish/conf.d/`. SSH and serial commands are generated for all three
  shells, so `attach`, `open`, `launch`, `vm shell` and typed serial lines work
  under any selected shell.
- A VM without a harness reports `HEGN_HARNESS=none` (or empty) in the guest.

Host dotfiles live in `shell_dir` (default `~/.config/hegn/shell`; override with
`HEGN_SHELL_DIR`):

| Shell | Host file | Guest target |
| --- | --- | --- |
| `bash` | `<shell_dir>/bashrc` | `~/.bashrc` |
| `zsh` | `<shell_dir>/zshrc` | `~/.zshrc` |
| `fish` | `<shell_dir>/config.fish` | `~/.config/fish/config.fish` |

Only the file for the VM's selected shell is considered, and it is copied into the
home directory of the effective SSH user. When it is missing, nothing is uploaded
and no prompt appears.

Before an interactive `attach`, `open`, `launch` or `vm shell` (SSH or `--serial`),
hegn checks whether the dotfile changed since the last decision for that VM:

- The prompt defaults to **No** (`y/N`).
- Declining remembers that content hash for the VM; hegn asks again only after the
  file changes again.
- Non-interactive invocations do not block: they print a hint and leave the change
  pending.
- Serial sessions upload over the SSH control TAP. If SSH is unreachable, hegn
  warns and continues the serial session.

To copy the current shell dotfile immediately without attaching:

```bash
hegn shell sync my-app
```

`hegn shell sync <vm>` requires a running VM reachable over SSH and records the
uploaded content as applied. Changing `shell` in `vm.toml` selects a different
dotfile; the next attach prompts for the new shell's file. `hegn vm rebuild` and
`hegn vm delete` reset the recorded dotfile state.

---

## Updating harnesses and toolchains

The guest update helper checks and updates installed harnesses and declared
toolchains. Checks and applies happen only on request (`hegn update` or the TUI
update modal) unless `[updates] mode = "security"` enables automatic security
updates while the VM is idle; see [Configuration](configuration.md#automatic-updates).
A missing helper (for example after upgrading hegn) requires a VM restart or
`hegn vm apply <vm>` to install the new seed.

### Harnesses

| Harness | Update mechanism | Notes |
| --- | --- | --- |
| `opencode` | npm `@opencode/cli` | Version read from `npm list -g` (falling back to the legacy `opencode-ai` package while migrating), latest from npm, applied with `npm install --global` and verified with `--version`. |
| `claude-code` | npm `@anthropic-ai/claude-code` | Same npm path. |
| `codex` | npm `@openai/codex` | Same npm path. |
| `pi` | npm `@earendil-works/pi-coding-agent` | Same npm path. |
| `gemini-cli` | npm `@google/gemini-cli` | Same npm path. |
| `aider` | pip `aider-chat` | Version from `pip show`, latest from PyPI, applied with `pip install --upgrade`, verified with `--version`. |
| `prime-agent` | Installer script (manual) | Reported with `manual_only = true` and `available = "installer"`; never applied automatically. A manual harness apply reruns the installer. |

For npm and pip harnesses, a failed verification reinstalls the previous
version and reports `rolled_back` instead of claiming success. A VM with
`harness = "none"` has no harness updates; apt package updates still cover the
base tools and the selected shell package.

### Semver and major gating

Versions are parsed as `major.minor.patch` (optional leading `v`; `-pre`/`+build`
suffixes are ignored). Upgrades that change the major version, and versions that
cannot be parsed, require an explicit opt-in: `--major` on `hegn update apply`,
`allow_major = true` in `[updates]`, or the modal's major toggle (`m`). Major
upgrades are **never** applied automatically. In `mode = "security"` only
harness **patch** updates (same major.minor, higher patch) are eligible, in
addition to apt security packages; minor/major harness updates wait for a
manual apply.

### Toolchains

Built-in toolchain configs carry fixed update commands:

| Config | Update command |
| --- | --- |
| `rust` | `RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo rustup update stable` |
| `python`, `ml` | `uv self update` |
| `svelte` | `npm install --global --force --no-fund --no-audit sv` |
| `node`, `go`, `cpp`, `java` | — (their packages are covered by apt package updates) |

The helper checks Rust via `rustup check`, `uv` against the latest GitHub
release, and Svelte via `sv --version`/npm. Toolchains are never applied by
automatic security updates; they are applied only by a manual update.

Custom or overridden toolchain configs in `~/.config/hegn/profiles/configs/<slug>.toml`
can opt in with the same optional `update = [...]` field:

```toml
version = 1
update  = ["cargo install-update -a"]
```

Each entry must be one static shell command: non-empty, no leading/trailing
whitespace, at most 1024 bytes, no newlines, and no control characters except
tabs. There are at most 64 commands. Commands are validated on the host when the
profile is loaded and inserted verbatim into the root-run helper script; runtime
requests never contribute command text. When a user config extends a built-in
preset, its commands are appended to the preset's commands (deduplicated).

A custom config **without** `update` (and no built-in commands) is not updated by
the helper and never appears as an available toolchain update or automatic
prompt. A custom config with `update` is included in the plan; its version check
is generic (the helper reports it as available) and applies the declared
commands.

---

## Profiles and API keys

A profile is one TOML file per agent harness (the seven presets above). A VM with
no harness (`harness = "none"` or absent) has no harness profile layer; toolchain
configs still apply. A profile describes what the VM receives on each start. In
the TUI, press `,` and open the **Profiles** page (`2` or `]`) to create or edit any
template in `$EDITOR`. From the CLI:

```bash
hegn profile init                  # write missing templates
hegn profile list                  # template paths and whether they exist
hegn profile show opencode         # effective profile as TOML
hegn profile path opencode --edit  # open the template in $EDITOR
hegn profile sync my-app           # re-copy files and env (restart to apply)
```

Templates live in `~/.config/hegn/profiles/` (`opencode.toml`, `claude-code.toml`,
and so on). They are created private (`0600`) because they may hold API keys.
hegn never overwrites an existing profile. `hegn config init` also writes missing
templates. Profiles exist only for the seven agent harnesses.

```toml
# ~/.config/hegn/profiles/opencode.toml
version  = 1
packages = ["tmux", "gh"]            # extra apt packages

[environment]
OPENAI_API_KEY = "sk-..."            # exported in guest login shells

[[files]]                            # copied on every start
source = "~/.config/opencode/opencode.json"
target = "/root/.config/opencode/opencode.json"
mode   = "0600"

[[skills]]                           # copied, never linked
source = "~/.config/opencode/skills"
target = "/root/.config/opencode/skills"
sync_back = true
```

| Key | Meaning |
| --- | --- |
| `packages` | Extra apt packages, installed on the next boot. |
| `[environment]` | Environment variables for guest login shells, exported for POSIX shells and fish. |
| `[[files]]` | A file or directory copied into the guest on every start. `mode` is optional. |
| `[[skills]]` | A skill directory copied into the guest. `sync_back` allows `skills sync-back`. |
| `update` | Optional list of static, one-line update commands for this profile's toolchain (max 64, at most 1024 bytes each); without it there is no automatic update or prompt for that config. |

- Host `source` paths may start with `~`.
- Guest `target` paths must be absolute and under `/root`, `/home`, `/etc`,
  `/usr/local`, `/opt` or `/projects`.
- A missing `[[files]]` source is logged as a warning in the VM's `run/hegn.log`.
  It does not stop the start. A missing default skill directory is skipped.

### What the guest receives

- Config files and environment variables are refreshed from the host on every
  start. The profile bundle includes `env.sh` and `env.fish`; provisioning
  installs them as `/etc/profile.d/hegn-profile.sh` and
  `/etc/fish/conf.d/hegn-profile.fish`, so both POSIX shells and fish receive the
  environment. The files are readable only by root and the active login
  accounts (`0600` for `root`, `0640 root:<ssh_user>` otherwise, or `0640
  root:sudo` when the serial login `hegn` differs from `ssh_user = "ubuntu"`)
  because they can hold API keys.
- Skills are copied once, on first start. After that the VM keeps its own copy, so
  guest-created skills survive restarts. Use [`skills sync`](#skill-sync) to pull
  host changes in.
- The guest's skill directory points at that per-VM copy, never at your host
  directory. A compromised guest can change only the copy.

---

## Skill sync

Skills are always copied. Nothing is linked to the host.

Default skill sources:

| Harness | Host skill directories |
| --- | --- |
| `opencode` | `~/.config/opencode/skills`, `~/.agents/skills` |
| `claude-code` | `~/.claude/skills`, `~/.agents/skills` |
| `codex` | `~/.codex/skills`, `~/.agents/skills` |
| `pi` | `~/.pi/agent/skills`, `~/.agents/skills` |
| `prime-agent` | `~/.prime/agent/skills`, `~/.agents/skills` |
| `gemini-cli` | `~/.gemini/skills`, `~/.agents/skills` |

`aider` has no default skill directories, and a VM without a harness has no
harness profile or default skills.

```bash
hegn skills sync my-app                  # host -> VM: merge host skill changes
hegn skills sync-back my-app --dry-run   # show what would come back
hegn skills sync-back my-app             # VM -> host
```

| Command | Behavior |
| --- | --- |
| `skills sync <vm>` | Copies host files into the VM's copy. Same-named host files win. Guest-only files are kept. |
| `skills sync-back <vm>` | Copies guest changes back to the host, only for skills with `sync_back = true`. |

`sync-back` is copy-only:

- It copies regular files only. Symlinks and special files are skipped.
- It never deletes files on the host.
- It refuses to run while the VM is running, unless you pass `--force` (live files
  may be mid-write). `--dry-run` works on a running VM.

---

## Launch commands

When a VM starts, hegn can start an agent in a terminal. The `[launch]` table in
`config.toml` controls this. Launch commands are interpreted by the VM's selected
shell.

```toml
[launch]
default     = "harness"   # what starts: "harness", "shell", or a command name
integration = "auto"      # where it appears; see sessions-and-logs.md
auto_start  = true        # start `default` after the TUI boots a VM

[[launch.commands]]
name        = "review"
command     = "opencode --model my-model"
integration = "tmux"      # optional, overrides [launch] integration
bar         = true        # serial sessions only: show the status bar
```

| `default` value | Starts |
| --- | --- |
| `harness` | The VM's harness command (table above). With no harness configured, opens a maintenance shell with the status bar. |
| `shell` | A maintenance shell only. |
| any `name` | The matching `[[launch.commands]]` entry. |

Rules for `[[launch.commands]]`:

- `name` is 1–64 letters, digits, `-` or `_`. `harness` and `shell` are reserved.
- `command` is at most 4096 characters and must not contain control characters or
  newlines.
- An empty `command` opens a maintenance shell.

Launch commands are trusted, user-owned configuration. They are sent straight to
the guest shell. Run `hegn check <command>` first to inspect anything you do not
trust.

### Starting a command

```bash
hegn launch my-app                        # configured default
hegn launch my-app --command review       # a named command
hegn launch my-app --integration tmux     # override the integration for this run
hegn launch my-app --serial               # serial console instead of SSH
```

The integration decides where the terminal appears. The modes, the priority order,
and the herdr and tmux behavior are described in
[Terminal integrations](sessions-and-logs.md#terminal-integrations-herdr-and-tmux).

### Project overrides

A project's `hegn.toml` can override the launch settings for that project:

```toml
launch      = "review"    # a command name, "harness" or "shell"
integration = "herdr"
auto_start  = false       # do not auto-launch this project's VM
```

In the TUI, press `P` to edit these values. Use `←`/`→` to change a value and
`↑`/`↓` to select a row. `Enter` saves. `r` saves and launches. Harness, shell and
package choices belong to the VM, so change them with `e` or
`hegn vm config <vm> --edit`.
