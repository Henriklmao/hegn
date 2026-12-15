# CLI reference

Every TUI action has a command-line equivalent, for scripts, SSH and CI. Run
`hegn <command> --help` for the full option list of any command.

```bash
hegn [--config PATH] [--json] [COMMAND] [ARGS]
```

Running `hegn` without a command opens the [TUI](tui.md).

## Global options

| Option | Meaning |
| --- | --- |
| `--config PATH` | Use this `config.toml`. Also exported as `HEGN_CONFIG` for child processes. Default: `~/.config/hegn/config.toml`. |
| `--json` | Print machine-readable JSON where the command supports it. See [JSON output](#json-output). |

## Projects

| Command | What it does |
| --- | --- |
| `hegn projects [QUERY]` | List projects under `projects_root`, optionally filtered. Alias: `ls`. |
| `hegn project create NAME` | Create a project directory with `AGENTS.md`, `README.md` and a git repository. |
| `hegn project import PATH` | Register an existing directory as a symlink. Nothing is moved or copied. |
| `hegn project clone URL` | Clone an HTTPS, `ssh://` or `user@host:path` repository, then scan it. |
| `hegn project info PROJECT` | Show metadata, VM membership and git status. |
| `hegn project assign PROJECT --vm VM` | Assign a project to a VM. |
| `hegn project unassign PROJECT` | Remove a project from its VM. The VM stays. |
| `hegn project fork PARENT` | Create an isolated clone or a nested git worktree of a project. |
| `hegn project delete PROJECT` | Remove a project from hegn, and optionally its files. |
| `hegn project restore PROJECT` | Show a project that `delete --keep-files` hid. |
| `hegn project checkpoint PROJECT` | Create a `hegn/checkpoint-*` git branch. |

Flags:

| Command | Flags |
| --- | --- |
| `project create` | `--template PATH` (AGENTS.md template; default: the templates directory's `AGENTS.md`, if present), `--vm VM` or `--solo` |
| `project import` | `--name NAME` (picker name; default: directory name), `--vm VM` or `--solo` |
| `project clone` | `--name NAME` (default: last URL segment without `.git`), `--vm VM` or `--solo`, `--strict` or `--yes` |
| `project assign` | `--vm VM` (required), `--read-only` (export read-only to the guest) |
| `project fork` | `--name NAME`, `--mode clone` (default) or `worktree`, `--target PATH` (worktree mode only; inside the parent project) |
| `project delete` | `--delete-files` or `--keep-files`, `--yes` |
| `project checkpoint` | `--label LABEL` (default: `manual`) |

Notes:

- `project create`, `import` and `clone` need a VM choice. In a terminal, hegn
  asks whether to create a one-member VM. Without a terminal (or with `--json`)
  you must pass `--vm VM` or `--solo`.
- `project import` refuses the filesystem root, your home directory, an ancestor
  of `projects_root`, and paths that overlap hegn state.
- `project clone --strict` (for CI) aborts before cloning on a security warning.
  It deletes the clone when the scan finds high-severity issues or stops at its
  entry limit. `--yes` keeps the clone without asking. In a terminal without
  either flag, hegn shows the findings and asks whether to keep, delete or show
  the full report.
- `project fork` always creates the fork in the parent's VM. A clone lives under
  the VM's `workspaces/` directory, so `--target` is only valid with
  `--mode worktree`.
- `project delete` never deletes a VM. For an imported project, `--delete-files`
  removes only the symlink; the original directory is never touched. Clones and
  worktrees are hegn-managed: `--keep-files` is refused, and deleting them removes
  the workspace.
- `project assign` and `project unassign` do not start, stop or restart a VM. A
  running VM keeps its current shares until `hegn vm apply <vm>`.

## VMs

| Command | What it does |
| --- | --- |
| `hegn vm list` | List VMs with state and member count. Alias: `ls`. |
| `hegn vm create NAME` | Create a VM profile. Does not boot it. |
| `hegn vm show NAME` | Show one VM and its project members. |
| `hegn vm profiles` | List built-in and user toolchain configs. |
| `hegn vm config NAME` | Print the VM's `vm.toml`. |
| `hegn vm start NAME` | Boot the VM and every exported project. |
| `hegn vm stop NAME` | Stop the VM, its serial relay and every member's virtiofsd. |
| `hegn vm restart NAME` | Stop if running, then start. |
| `hegn vm apply NAME` | Restart so config or membership changes take effect. Waits for SSH. |
| `hegn vm rebuild NAME` | Delete the private rootfs. The next start copies a fresh one. |
| `hegn vm primary NAME PROJECT` | Set the member that attaches enter by default. |
| `hegn vm projects NAME` | List members, read-only flags and guest paths. |
| `hegn vm shell NAME` | Open the VM's harness, or a shell, in a member project. Boots the VM if needed. |
| `hegn vm delete NAME` | Unassign the projects and remove the VM. |

Flags:

| Command | Flags |
| --- | --- |
| `vm create` | `--harness H`, `--vcpus N` (1-32), `--memory MIB` (128-262144), `--package PKG` (repeatable or comma-separated apt package), `--profile SLUG` (repeatable or comma-separated toolchain config) |
| `vm config` | `--path` (print only the path), `--edit` (open in `$EDITOR`) |
| `vm rebuild` | `--yes` |
| `vm shell` | `--project PROJECT` (default: primary member), `--serial` |
| `vm delete` | `--yes`, `--delete-files` (also removes the VM directory and its clone and worktree workspaces) |

Harness values for `--harness`: `shell` (default), `opencode`, `claude-code`,
`codex`, `pi`, `prime-agent`, `aider`, `gemini-cli`.

Notes:

- `vm list` and `vm show` report `suspended` for a VM stopped by idle-suspend or
  quit-with-snapshot; `vm show` also prints the reason and suspend time.
- `vm rebuild` stops a running VM first and loses tools installed in the guest.
  It refuses VMs that use an explicit `rootfs_image`.
- `vm delete` and `vm rebuild` ask for confirmation in a terminal. `--yes` skips
  the prompt. With `--json`, pass `--yes`.

## Sessions

| Command | What it does |
| --- | --- |
| `hegn open PROJECT` | Boot the project's VM if needed, wait for SSH, and open a session in the project. |
| `hegn attach [PROJECT]` | Open a session in a running VM, restoring it first if it was suspended. Never boots an ordinary stopped VM. Alias: `a`. |
| `hegn launch [SELECTOR]` | Start the configured agent or maintenance command in a VM. |
| `hegn logs [list\|path\|show\|prune]` | Manage persistent serial logs. Alias: `log`. |

Flags:

| Command | Flags |
| --- | --- |
| `open` | `--editor` (open the project in `$EDITOR` on the host), `--lazygit` (open lazygit on the host), `--no-branch` (skip the session branch), `--serial`, `--no-bar`, `--command CMD` |
| `attach` | `--vm VM` (instead of a project), `--serial`, `--no-bar`, `--command CMD` |
| `launch` | `--command NAME` (named entry from `[launch]`), `--integration auto\|embedded\|external\|tmux\|herdr`, `--serial`, `--no-bar` |

Common rules:

- `SELECTOR` for `launch` is a VM name, project name or project path. Without
  one, hegn uses the only running or suspended VM and fails if there are none or
  several.
- `attach` without a project uses the only running or suspended VM, or `--vm VM`.
- `attach` restores a VM that was suspended by idle-suspend or quit-with-snapshot,
  then connects. A VM stopped without a `suspended.json` marker stays a hard
  error; attach never guesses or cold-boots one.
- `--serial` uses the serial console instead of SSH. It is an explicit choice:
  hegn never falls back to serial when SSH fails. The serial console starts at
  `/`. Detach with `Ctrl-B` or `Ctrl-]`; the VM keeps running.
- `--no-bar` removes the status line in the serial console. It has no effect on
  SSH sessions.
- `--command CMD` runs `CMD` in the project directory over SSH and returns its
  exit code. On the serial console, it is typed into the shell instead.
- `open --editor` and `open --lazygit` run on the host in the project directory
  and do not boot a VM.
- `open` creates a `agent/hegn-session-*` branch only when `auto_branch` is
  enabled in the config. `--no-branch` skips it for one run.
- Sessions over SSH run in parallel. Leave with `exit` or `Ctrl-D`.
- An SSH transport failure is reported as an error with a hint to use
  `--serial` or `hegn vm apply`.

### Serial logs

| Command | What it does |
| --- | --- |
| `hegn logs` / `hegn logs list` | List logs, newest first. |
| `hegn logs path [NAME]` | Print a log's path. Defaults to the newest. |
| `hegn logs show [NAME]` | Print the end of a log, sanitized. Defaults to the newest. |
| `hegn logs prune` | Delete all but the newest logs. |

Flags:

| Command | Flags |
| --- | --- |
| `list`, `path`, `show` | `--vm VM` (only logs from that VM's members) |
| `show` | `--lines N` (default 80), `--raw` (keep ANSI escape sequences; only for logs you trust) |
| `prune` | `--keep N` (default 50, minimum 1) |

`logs prune` never deletes a log that a running VM is still writing.

## Snapshots

| Command | What it does |
| --- | --- |
| `hegn snapshot list` | List snapshots, newest first. Alias: `ls`. |
| `hegn snapshot create [NAME] --vm VM` | Pause the VM, save RAM and CPU state, resume. |
| `hegn snapshot restore NAME` | Restore a snapshot into the VM that owns it. |
| `hegn snapshot show NAME` | Show snapshot metadata. |
| `hegn snapshot delete NAME` | Delete a snapshot. |

Flags: `--vm VM` on `list` (filter), `create` (required), `restore`, `show` and
`delete` (verify the owner). `create` defaults the name to `<vm>-<timestamp>`.

Notes:

- `snapshot create` needs `--vm`, which also accepts a project name or path
  that belongs to a VM.
- `--instance` is a hidden, deprecated alias for `--vm`. It prints a warning.
- Legacy snapshots without a VM owner are listed and can be deleted, but cannot
  be restored.

## Checks

| Command | What it does |
| --- | --- |
| `hegn check [--cwd PATH] COMMAND...` | Inspect a command with the tirith-core guardrails. Does not run it. |

Output is `ALLOW`, `WARN` or `BLOCK`, followed by the findings.

```bash
hegn check rm -rf build/
hegn check --json curl http://example.com
```

Exit codes: `0` allow, `1` block, `2` warn. `--cwd` sets the directory used to
find policy files.

## Configuration, profiles and skills

| Command | What it does |
| --- | --- |
| `hegn config show` | Print the effective configuration as TOML. |
| `hegn config path` | Print the config file path. |
| `hegn config init` | Write a default config and profile templates if missing. Creates the data directories. |
| `hegn profile list` | List harness profiles and their state. |
| `hegn profile show HARNESS` | Print the effective profile as TOML. |
| `hegn profile path HARNESS` | Print the profile file path. `--edit` opens it in `$EDITOR`. |
| `hegn profile init` | Write missing profile templates. |
| `hegn profile sync VM` | Refresh a VM's profile files, environment and skills. |
| `hegn skills sync VM` | Copy host skills into the VM's private copy. |
| `hegn skills sync-back VM` | Copy skill changes from the VM back to the host. |

`VM` in these commands can be a VM name, a project name or a project path.

`skills sync-back` flags:

| Flag | Meaning |
| --- | --- |
| `--dry-run` | Report what would be copied. Writes nothing. |
| `--force` | Allow the copy while the VM is running. Files may be half-written. |

Without `--force`, `sync-back` refuses while the VM is running. Stop the VM or
use `--dry-run` first.

## Images and network

### VM images

| Command | What it does |
| --- | --- |
| `hegn images status` | Show image paths, presence and sizes. |
| `hegn images download` | Download missing kernel and rootfs images. Checksums are pinned. |
| `hegn images verify` | Hash the installed images and compare them with the pinned SHA-256. |

`images download` flags:

| Flag | Meaning |
| --- | --- |
| `--force` | Replace existing files. The old file is kept until the new download verifies. |
| `--allow-unverified` | Download even when no SHA-256 is configured. Unsafe. |

`images verify` exits `1` if an image is missing or does not match its hash.

### Guest network guard

| Command | What it does |
| --- | --- |
| `hegn network status` | Show whether the guard is ready, the TAP pool and the boot service. |
| `hegn network setup` | Create the TAP pool and install the nftables rules. |
| `hegn network reload` | Reinstall the rules and endpoint rules without touching the TAP pool. |
| `hegn network teardown` | Remove the TAP pool, the nftables table and the boot service. |

`network setup` flags: `--user NAME` (owner of the TAP devices; default:
`$SUDO_USER`, then `$USER`), `--dry-run` (print the script, change nothing),
`--persist` (install and enable `hegn-network.service`, which reapplies the guard
at boot).

`network reload` also accepts `--dry-run`.

`setup`, `reload` and `teardown` need root. hegn elevates itself with `pkexec`
or `sudo` when needed; do not run hegn itself under sudo. `--dry-run` prints the
script without privileges. See [Networking](networking.md).

## Host checks and benchmarks

| Command | What it does |
| --- | --- |
| `hegn doctor` | Check host prerequisites and print one line per check. |
| `hegn doctor --fix` | Also create directories, write the default config and profile templates, download missing images, set up the network guard and install the shutdown checkpoint unit. |
| `hegn doctor --remove-shutdown-hook` | Remove the systemd user unit that checkpoints VMs on host shutdown. |
| `hegn benchmark [PROJECT]` | Boot a VM, measure its host cost and report it. |

`doctor --fix` may prompt for privileges for the network step. It also repairs
the permissions of hegn-owned state. Requirements are listed in
[Installation](installation.md#requirements).

The shutdown checkpoint is an optional systemd **user** unit
(`~/.config/systemd/user/hegn-checkpoint.service`), shown as `shutdown hook` in
the report. Without lingering it only runs while a user session exists; see
[Snapshots](snapshots.md#checkpoint-on-host-shutdown).

`benchmark` flags: `--clean` creates a throwaway project, measures it and
removes it again. It cannot be combined with `PROJECT`.

## Shell completions

Generate or install CLI completions for `bash`, `zsh`, and `fish`:

| Command | What it does |
| --- | --- |
| `hegn completions` | Show status (and offer to install when `$SHELL` is `bash`, `zsh`, or `fish` in a terminal). |
| `hegn completions bash\|zsh\|fish` | Print the completion script to stdout. |
| `hegn completions bash\|zsh\|fish --install` | Install the completion script to the user's shell completion directory. |
| `hegn completions install [SHELL]` | Install completions for `SHELL` (or the shell detected from `$SHELL`). |
| `hegn completions --install` | Install completions for the shell detected from `$SHELL`. |
| `hegn completions status` | Show the detected shell and installation status. |

`--install` is accepted by the bare form and by the `bash`, `zsh`, and `fish`
script commands. It is not accepted by `install` or `status`.

The generated scripts complete project names, VM names, snapshot names,
harnesses and toolchain profiles dynamically by calling the hidden
`hegn __complete` command, so values are never stale. Keep `hegn` on `PATH` for
dynamic values; the static commands and flags still complete without it.

Default user install paths (`$XDG_DATA_HOME`/`$XDG_CONFIG_HOME` are honored):

- **bash:** `$BASH_COMPLETION_USER_DIR/completions/hegn`, else `$XDG_DATA_HOME/bash-completion/completions/hegn` (default `~/.local/share/bash-completion/completions/hegn`)
- **zsh:** `$XDG_DATA_HOME/zsh/site-functions/_hegn` (default `~/.local/share/zsh/site-functions/_hegn`)
- **fish:** `$XDG_CONFIG_HOME/fish/completions/hegn.fish` (default `~/.config/fish/completions/hegn.fish`)

## Other commands

| Command | What it does |
| --- | --- |
| `hegn tui` | Open the TUI. Same as running `hegn` with no command. |
| `hegn help [COMMAND]` | Show help. |

The `instance` and `sandbox` commands from hegn v1 are removed. They print the
v2 equivalents and exit with `1`. See [Migrating to v2](migration-v2.md).

## JSON output

`--json` prints JSON to stdout. Prompts and progress go to stderr, so stdout
stays parseable. With `--json`, hegn never prompts: commands that would ask
require the explicit flag (`--vm`/`--solo`, `--yes`, `--delete-files` or
`--keep-files`) and fail with a message naming it.

`hegn project clone --json` uses the same keys for every outcome:

| Key | Meaning |
| --- | --- |
| `ok` | `false` when the clone failed. |
| `error` | Error message, or `null`. |
| `name`, `path`, `vm` | Project name, clone path and VM, when known; otherwise `null`. |
| `kept` | `true` when the clone was registered. |
| `findings` | Scan findings: `severity`, `rule`, `title`, `detail`. |
| `large_files` | `[path, bytes]` pairs, largest first (at most five). |
| `truncated` | `true` when the scan stopped at its entry limit. |
| `entries_scanned` | Number of working-tree entries scanned. |

## Exit codes

| Code | Meaning |
| --- | --- |
| `0` | Success. |
| `1` | Error. Also `check` blocked a command, `doctor` found a failed required check, or `images verify` found a missing or mismatched image. |
| `2` | `check` warned about a command. |
| remote code | `open --command`, `attach --command` and `vm shell` return the remote command's exit code. |

Errors such as a missing VM or SSH target always fail. There is no fallback to
a host process.
