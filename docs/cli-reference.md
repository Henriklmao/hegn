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
| `hegn vm list` | List VMs with state, shell and member count. Alias: `ls`. |
| `hegn vm create NAME` | Create a VM profile. Does not boot it. |
| `hegn vm show NAME` | Show one VM, its harness, shell and project members. |
| `hegn vm profiles` | List built-in and user toolchain configs. |
| `hegn vm config NAME` | Print the VM's `vm.toml`. |
| `hegn vm start NAME` | Boot the VM and every exported project. |
| `hegn vm stop NAME` | Stop the VM, its serial relay and every member's virtiofsd. |
| `hegn vm restart NAME` | Stop if running, then start. |
| `hegn vm apply NAME` | Restart so config or membership changes take effect. Waits for SSH. |
| `hegn vm rebuild NAME` | Delete the private rootfs. The next start copies a fresh one. |
| `hegn vm primary NAME PROJECT` | Set the member that attaches enter by default. |
| `hegn vm projects NAME` | List members, read-only flags and guest paths. |
| `hegn vm shell NAME` | Open the VM's harness, or a maintenance shell when no harness is configured, in a member project. Boots the VM if needed. |
| `hegn vm files NAME` | Open a running VM's filesystem in the configured file manager via SSHFS. Alias: `fm`. |
| `hegn vm unmount NAME` | Unmount the VM's SSHFS guest filesystem. |
| `hegn vm delete NAME` | Unassign the projects and remove the VM. |

Flags:

| Command | Flags |
| --- | --- |
| `vm create` | `--harness H` (`none` or an agent; default: global `harness`), `--shell bash\|zsh\|fish` (default: global `shell`), `--vcpus N` (1-32), `--memory MIB` (128-262144), `--package PKG` (repeatable or comma-separated apt package), `--profile SLUG` (repeatable or comma-separated toolchain config) |
| `vm config` | `--path` (print only the path), `--edit` (open in `$EDITOR`) |
| `vm rebuild` | `--yes` |
| `vm shell` | `--project PROJECT` (default: primary member), `--serial` |
| `vm files` | `--path GUEST_PATH` (guest path to open; default: `/projects` when present, else `/`), `--start` (boot a stopped VM first), `--mount-only` (mount and print the host path without launching a file manager) |
| `vm unmount` | `--lazy` (lazy unmount via `fusermount -z` / `umount -l`) |
| `vm delete` | `--yes`, `--delete-files` (also removes the VM directory and its clone and worktree workspaces) |

Harness values for `--harness`: `none` (default), `opencode`, `claude-code`,
`codex`, `pi`, `prime-agent`, `aider`, `gemini-cli`. `shell` is not a harness
value; the legacy spelling `--harness shell` is accepted as an alias for `none`
and prints a hint. The shell is selected separately with `--shell bash|zsh|fish`;
when omitted, `--harness` and `--shell` fall back to the global `harness` (default
`none`) and `shell` (default `bash`).

```bash
hegn vm create my-app --harness opencode --shell zsh
hegn vm create scratch --harness none
```

Notes:

- `vm list` and `vm show` include the VM's `shell`. With `--json`, a VM without
  a harness has `"harness": "none"` and `"shell"` is `"bash"`, `"zsh"` or
  `"fish"`; human output prints `harness none` and the configured shell.
- Changing a VM's `shell`, or picking up a newer cloud-init seed (currently seed
  version 21), requires `hegn vm apply <vm>` or a restart on an existing VM.
  Provisioning installs `zsh`/`fish` via apt and updates the login shell; a
  rebuild is not required for a shell change.
- `vm list` and `vm show` report `suspended` for a VM stopped by idle-suspend or
  quit-with-snapshot; `vm show` also prints the reason and suspend time.
- `vm rebuild` stops a running VM first and loses tools installed in the guest.
  It refuses VMs that use an explicit `rootfs_image`.
- `vm delete` and `vm rebuild` ask for confirmation in a terminal. `--yes` skips
  the prompt. With `--json`, pass `--yes`.
- `vm files` mounts the running guest's entire filesystem read-write over SSHFS
  using the per-VM SSH identity (the host `ssh_config` is ignored). Without
  `--start` a stopped VM fails with
  `VM '<name>' is not running; start it with 'hegn vm start <name>' or pass --start`.
  With `--start` hegn boots the VM, waits for SSH readiness, then mounts and
  opens. `--path` is resolved inside the mount and `..` components are refused;
  without it `/projects` is preferred, falling back to the mount root.
  `--mount-only` skips the launcher and prints the resolved host target path;
  with `--json` it prints `{ "vm", "mountpoint", "target_path" }`.
- `vm unmount` is a no-op when the VM is not mounted. `--lazy` detaches a busy
  mount (for example while a file manager window is still open). With `--json`
  it prints `{ "vm", "unmounted", "lazy" }`; `unmounted` is `false` when nothing
  was mounted. Stopping a VM also unmounts its SSHFS filesystem automatically,
  falling back to a lazy unmount when the mount is busy.
- `vm files` uses the `file_manager` and `file_manager_mode` settings from
  `config.toml`. In `auto` mode `"auto"` means `xdg-open`, and known terminal
  file managers such as `yazi`, `ranger`, `lf` or `mc` are detected. GUI
  commands are spawned detached; terminal file managers inherit the terminal.
  The TUI binds the same flow to `F` for the selected VM or project and warns
  when the VM is not running.

```bash
hegn vm files rust
hegn vm fm rust --path /projects/demo --start
hegn vm files rust --mount-only --json
hegn vm unmount rust --lazy
```

## Updates

| Command | What it does |
| --- | --- |
| `hegn update status [--vm VM]` | Show local update policy, last check, pending updates, last apply, backups, base-image freshness and cached host-tool updates. Never uses the network or boots a VM. |
| `hegn update check [--vm VM \| --all]` | Ask running VMs for available guest updates and refresh the local host-tool cache. |
| `hegn update apply [--vm VM] [--category harness,packages,toolchains] [--security-only] [--major] [--dry-run] [--yes]` | Apply selected guest updates to running VMs. |
| `hegn update rollback VM [--yes]` | Restore the newest pre-update backup of a VM. `VM` can be a VM name, project name or project path. |

All four accept `--json`. Examples:

```bash
hegn update status --vm dev --json
hegn update check --all
hegn update apply --vm dev --category harness,packages --dry-run
hegn update apply --vm dev --security-only --yes
hegn update apply --vm dev --major
hegn update rollback dev --yes --json
```

Flags:

| Command | Flags |
| --- | --- |
| `status` | `--vm VM` (only this VM) |
| `check` | `--vm VM` (only this VM; must be running), `--all` (the default; conflicts with `--vm`) |
| `apply` | `--vm VM`, `--category LIST` (repeatable and comma-separated: `harness`, `packages`, `toolchains`; default all), `--security-only` (limit apt upgrades to security packages and skip manual-only harness installers), `--major` (allow major-version harness upgrades), `--dry-run` (show the plan, change nothing), `--yes` (skip confirmation) |
| `rollback` | `--yes` (skip confirmation) |

Behavior:

- **`status`** reads only local state (`<vms_dir>/<vm>/updates.json`, backups and
  `<vm>/base-image.json`). Without `--vm` it prints every VM; an unknown VM is an
  error. Base-image status is `current`, `outdated` (with "rebuild recommended"),
  or `unknown` for VMs without provenance. Host tools come from the cached
  read-only report; `status` never runs package-manager probes itself.
- **`check`** refreshes the local host-tool report and asks each running VM over
  the guest helper. Without `--vm`/`--all` it checks every running VM and skips
  stopped ones with a stderr note; `--vm` fails if that VM is stopped. It never
  boots a stopped VM. With `--vm`, helper or protocol errors fail the command;
  without it, individual failures are reported, other VMs continue, and the
  command exits `1` if any check failed. A missing or stale helper reports
  `helper_ready: false` with a restart/`hegn vm apply <vm>` hint. With
  `network = "off"`, the result records reason `network is off` and no guest
  updates without contacting the guest.
- **`apply`** requires running VMs; without `--vm` it applies to every running VM
  and skips stopped ones. With `--vm`, a stopped VM is an error. An interactive
  terminal without `--yes` asks once per VM; with `--json` or no terminal,
  non-dry-run applies require `--yes`. `--dry-run` plans from the stored state
  (running a check first if the VM was never checked), takes no update lock,
  creates no backup and does not advance `update_epoch`. A real apply takes
  `run/update.lock`, freezes/syncs the guest and creates a reflink backup when
  `backup = "reflink"`, runs categories in the order harness → packages →
  toolchains, records the result and increments `update_epoch`. If the guest
  fails and the host restores the backup, the VM is restarted and the command
  exits `1`; a successful guest harness rollback also leaves the result
  `rolled_back` and exits `1`.
- **`rollback`** restores the newest backup under `<vm>/backups/`. A running VM
  is stopped without a snapshot, restored and restarted; a stopped VM restores
  the rootfs immediately and applies it on the next start. The backup is kept
  and `update_epoch` is incremented. Without a backup the command fails.
- `open`, `attach`, `launch` and `vm shell` print one stderr hint line when
  stored state has pending guest updates and the effective mode is not `"off"`:
  `hegn: 3 update(s) available (2 security, 1 harness patch(es)) – hegn update apply <vm>`.
  It is skipped with `--json` and when stderr is not a TTY. It does not check
  online or boot a VM.

### Update JSON output

`status --vm VM` prints one object; without `--vm` it prints an array (`[]` when
there are no VMs). `check` always prints an array. `apply` prints one object
when there is one outcome, otherwise an array (`[]` when no running VMs). The
fields are:

| Key | Meaning |
| --- | --- |
| `vm`, `running` | VM name and whether it is running (`status` only). |
| `policy` | Effective policy: `mode`, `check_interval_hours`, `prompt_on_attach`, `backup`, `backup_keep`, `allow_major`. |
| `state` | Persisted update state: `version`, `checked_at`, `source` (`start`, `idle`, `manual`), `entries`, `fingerprint`, `prompted_fingerprint`, `last_apply`, `update_epoch`, `reason`, `auto_blocked_fingerprint`. |
| `entries.harness` | Array of `{name, current, available, major, manual_only}`. |
| `entries.packages` | `{security, regular, names}`. |
| `entries.toolchains` | Array of `{slug, available, current, latest}`. |
| `entries.base_image` | `{status, outdated, rebuild_recommended, note}`. |
| `entries.host_tools` | Array of `{name, installed, available, package, manager}`. |
| `last_apply` | `null` or `{at, selection, result, backup}`; `result` is `ok`, `failed` or `rolled_back`. |
| `backups` | `status` only: `[{path, created_at, size_bytes}]`, newest first. |
| `base_image` | `status` only: `{status, note}`. |
| `host_tools` | Cached/refreshed host report or `null` (`version`, `checked_at`, `package_manager`, `tools`). |
| `helper_ready`, `message` | `check` only: whether the guest helper matched the current plan and any reason/hint. |
| `dry_run`, `planned`, `ok`, `rolled_back`, `backup`, `messages` | `apply`/`rollback` result; `planned` is the category list, `backup` is a path or `null`. |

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
- Before an interactive `attach`, `open`, `launch` or `vm shell` (SSH or
  `--serial`), hegn checks the host dotfile for the VM's shell in `shell_dir`
  (`~/.config/hegn/shell` by default; override `HEGN_SHELL_DIR`). If its content
  changed since the last decision for that VM, hegn asks `y/N` before connecting;
  the default is **No**. Declining remembers that content hash until the file
  changes again. Non-interactive invocations do not prompt: they print a hint and
  leave the change pending. Serial sessions upload over the SSH control TAP and
  warn, continuing the serial session, when SSH is unreachable. See
  [Shell and dotfiles](harnesses.md#shell-and-dotfiles).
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

## Shell

| Command | What it does |
| --- | --- |
| `hegn shell sync VM` | Copy the current shell dotfile to the guest immediately over SSH and record it as applied. |

`VM` can be a VM name, a project name or a project path. The host source is
`<shell_dir>/<dotfile>` (`~/.config/hegn/shell` by default; override
`HEGN_SHELL_DIR`) and the target is the selected shell's dotfile in the effective
SSH user's home: `bashrc` → `~/.bashrc`, `zshrc` → `~/.zshrc`, `config.fish` →
`~/.config/fish/config.fish`. The VM must be running and reachable over SSH.
Interactive `attach`, `open`, `launch` and `vm shell` already offer the same
upload when the dotfile content changed; see
[Shell and dotfiles](harnesses.md#shell-and-dotfiles).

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
| `hegn images update` | Advance old default image pins in `config.toml` to the compiled-in pins and download missing images. |

`images download` flags:

| Flag | Meaning |
| --- | --- |
| `--force` | Replace existing files. The old file is kept until the new download verifies. |
| `--allow-unverified` | Download even when no SHA-256 is configured. Unsafe. |

`images verify` exits `1` if an image is missing or does not match its hash.

#### `images update`

```bash
hegn images update --check          # print the plan; write and download nothing
hegn images update --yes            # update outdated pins, then download/verify images
hegn images update --yes --no-download
```

| Flag | Meaning |
| --- | --- |
| `--check` | Print the planned pin changes as a table or JSON and exit without writing `config.toml` or creating directories. |
| `--no-download` | Rewrite outdated pins but skip downloading missing images. |
| `--yes` | Apply without the interactive confirmation. Required with `--json` or without a TTY when the config would change. |

Each configured kernel/rootfs pair is classified against the compiled-in pin and
`PIN_HISTORY` (superseded defaults appended by `scripts/update_vm_images.py`):

- `current`: already matches the compiled-in pin; unchanged.
- `outdated`: matches a superseded historical pin; advanced to the current URL,
  SHA-256, rootfs format and (when the image still lives at the default
  `<images_dir>/<old-artifact>` path) the new artifact path. A custom configured
  image path is kept.
- `customized`: matches neither; reported and **never** rewritten.

When the plan changes anything, hegn first copies `config.toml` to a private
`config.toml.bak-<YYYYMMDD-HHMMSS>` (`-N` on collision, mode `0600`), then
rewrites the config atomically (`0600`). Symlinked or non-regular configs are
refused. Rewriting drops TOML comments, and the command prints a note saying so
on stderr. A missing config is created without a backup. Afterwards (also when
the pins were already current) hegn downloads missing assets for the resulting
config unless `--no-download` is given, checking each new download against its
pinned SHA-256. Existing files are skipped. It never rebuilds existing VMs;
after a pin update their `base-image.json` compares as outdated and
`hegn update status` recommends a manual `hegn vm rebuild`.

`images update --json` prints `changed`, `written`, `backup` (path or `null`),
`path`, `items` and `assets` (asset statuses, or `null` with `--check` /
`--no-download`). Each item has `asset`, `state` (`current`, `outdated`,
`customized`), `current_url`, `current_sha256`, `current_path`, `target_url`,
`target_sha256`, `target_path` and `target_format`. Asset status entries have
`name`, `path`, `url`, `sha256`, `exists` and `size_bytes`.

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

`hegn vm show --json` and `hegn vm list --json` include `harness` (`"none"` when no
agent is configured) and `shell` (`"bash"`, `"zsh"` or `"fish"`).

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
| `1` | Error. Also `check` blocked a command, `doctor` found a failed required check, `images verify` found a missing or mismatched image, `update check` had a failed non-explicit VM check, `update apply` had a failed or rolled-back outcome, or `update rollback` failed. |
| `2` | `check` warned about a command. |
| remote code | `open --command`, `attach --command` and `vm shell` return the remote command's exit code. |

Errors such as a missing VM or SSH target always fail. There is no fallback to
a host process.
