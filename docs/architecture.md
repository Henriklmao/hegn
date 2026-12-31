# hegn architecture

This is the developer document: how hegn is built, which invariants the code
must keep, and how it fails. User documentation starts at
[`../README.md`](../README.md). Measured host cost is in
[`resources.md`](resources.md). The multi-project design record is in
[`design/multi-project-vms.md`](design/multi-project-vms.md).

## At a glance

- **What it is:** a Linux-only Rust CLI and TUI that runs coding agents inside
  Cloud Hypervisor VMs. Project work never runs on the host.
- **Trust boundary:** the KVM guest. The host owns membership, network rules,
  SSH keys, snapshots and logs. The guest sees only its project mounts, its
  profile copy and its network interfaces.
- **Processes:** `hegn` (UI and orchestration, may exit while the VM keeps
  running), `cloud-hypervisor` (one per VM), `virtiofsd` (one per exported
  project), `hegn __console-relay` (one per VM, owns the serial log),
  optional checkpoint/idle/shutdown/update workers (`__autosnapshot`,
  `__idlewatch`, `__shutdown-checkpoint`, `__updatewatch`) and `ssh` (one per
  interactive session).
- **State:** config, profiles and shell dotfiles in `~/.config/hegn/`; private
  project registry and serial logs in `~/.local/state/hegn/`; VMs, snapshots and
  images in `~/.local/share/hegn/`. Runtime sockets live in `<vm>/run/` (mode
  `0700`). Details in [§3](#3-runtime-topology).
- **Access:** `hegn attach` (and `hegn open`) use SSH over a per-VM control
  TAP. `--serial` selects the serial console, which is the boot, provisioning
  and recovery channel. There is no automatic fallback between the two.

## Where to start reading the code

| Concern | Start here |
| --- | --- |
| Binary entry point and facade | `crates/hegn/src/main.rs`, `crates/hegn/src/lib.rs` |
| CLI commands, flags, output | `crates/hegn-cli/src/args.rs`, `crates/hegn-cli/src/commands/` |
| Shell completion helpers | `crates/hegn-completions/src/lib.rs` |
| VM start, stop, plan, VMM argv | `crates/hegn-vm/src/manager/` (`start.rs`, `stop.rs`, `plan.rs`, `args.rs`) |
| VM config (`vm.toml`) | `crates/hegn-config/src/vm/` |
| Project membership registry | `crates/hegn-project/src/registry.rs`, `crates/hegn-project/src/assign.rs` |
| Create, import, clone, fork | `crates/hegn-project/src/create.rs`, `crates/hegn-project/src/import.rs`, `crates/hegn-project/src/clone.rs`, `crates/hegn-project/src/workspace.rs` |
| Guest first boot (NoCloud, fstab, sshd) | `crates/hegn-cloud-init/src/` |
| Cloud Hypervisor REST client | `crates/hegn-vm/src/hypervisor/` |
| One sandboxed virtiofsd per project | `crates/hegn-vm/src/virtiofs/` |
| Host network guard (TAPs, nftables) | `crates/hegn-network/src/` |
| Snapshot metadata and boot fingerprint | `crates/hegn-session/src/snapshot/`, `crates/hegn-vm/src/manager/snapshot.rs` |
| SSH attach and shell dotfile upload | `crates/hegn-session/src/ssh/` (`SshTarget::upload_shell_dotfile`) |
| Shell-neutral guest commands | `crates/hegn-session/src/shell.rs` |
| Serial relay, logs, attach bar, console | `crates/hegn-session/src/relay/`, `crates/hegn-session/src/logs/`, `crates/hegn-session/src/attach_bar/`, `crates/hegn-vm/src/console/` |
| Shell selection, dotfile state and sync | `crates/hegn-config/src/types.rs` (`Shell`), `crates/hegn-agent/src/shell_dotfiles.rs` |
| Harness profiles and skills | `crates/hegn-agent/src/profile/` |
| Guest provisioning script | `crates/hegn-agent/src/provision/` |
| Guest update plan, protocol, helper script | `crates/hegn-agent/src/update/` (`model.rs`, `protocol.rs`, `control.rs`, `plan.rs`, `script.rs`) |
| Update policy schema | `crates/hegn-config/src/updates.rs` |
| Host update orchestration, state, backups, lock, worker | `crates/hegn-vm/src/manager/` (`update.rs`, `update_state.rs`, `backup.rs`, `update_lock.rs`, `update_worker.rs`) |
| Base image provenance and pin updates | `crates/hegn-images/src/provenance.rs`, `crates/hegn-images/src/update.rs` |
| Host tool update inspection | `crates/hegn-diagnostics/src/host_tools.rs` |
| TUI update state and modal | `crates/hegn-tui-app/src/app/updates.rs` |
| Launch commands, tmux/herdr | `crates/hegn-agent/src/launch/` |
| Command guardrails (tirith-core) | `crates/hegn-security/src/` |
| Image pins, downloads, rootfs growth | `crates/hegn-config/src/pins.rs`, `crates/hegn-images/src/`, `crates/hegn-images/src/rootfs/` |
| Doctor and automatic setup | `crates/hegn-diagnostics/src/doctor/` |
| TUI state, effects, background jobs | `crates/hegn-tui-app/src/app/`, `crates/hegn-tui/src/effects.rs`, `crates/hegn-tui/src/jobs.rs` |
| TUI rendering | `crates/hegn-tui-ui/src/` |
| Settings editor | `crates/hegn-tui-app/src/form/` |
| Config schema and validation | `crates/hegn-config/src/` |
| Dependency-free helpers | `crates/hegn-shared/src/` |

---

## 1. Design goals

1. **Hardware isolation first.** A missing VM is a hard error. There is no host
   shell, local PTY, container or "temporary" fallback.
2. **Fail closed.** Binaries, images, the VM profile, the registry and every
   member directory are checked before any child process starts. Partial
   failures are cleaned up.
3. **No silent bypasses.** Input that skips `tirith-core` is labelled
   (`INPUT DIRECT`). Unverified image downloads need an explicit flag.
4. **Predictable state.** Runtime files live in one private directory per VM.
   Snapshots and logs are separate and survive restarts.
5. **Operator control.** Every TUI action has a non-interactive CLI
   counterpart (see [§9](#9-cli--tui-parity)).

---

## 2. System context

```text
HOST (Linux, KVM)
  hegn CLI / TUI (hegn-cli, hegn-tui)
    ├─ crates/hegn-security/       tirith-core inspection + workspace guardrails
    ├─ crates/hegn-project/        picker, registry, create/import/clone/fork
    ├─ crates/hegn-vm/src/manager/ lifecycle, lock, membership, session record
    │    ├─ crates/hegn-config/src/vm/       vm.toml, VmStore
    │    ├─ crates/hegn-vm/src/hypervisor/   REST over the API unix socket
    │    ├─ crates/hegn-vm/src/virtiofs/     argv for one virtiofsd per project
    │    ├─ crates/hegn-cloud-init/          NoCloud seed (mounts, netplan, sshd)
    │    ├─ crates/hegn-config/src/pins.rs   pinned kernel/rootfs, SHA-256
    │    ├─ crates/hegn-images/              asset status, download, verify, rootfs growth
    │    ├─ crates/hegn-session/src/relay/   detached serial relay + log
    │    ├─ crates/hegn-session/src/ssh/     per-VM key, known_hosts, OpenSSH argv, dotfile upload
    │    ├─ crates/hegn-session/src/shell.rs shell-neutral guest commands
    │    ├─ crates/hegn-session/src/snapshot/ metadata, fingerprint, restore selection
    │    ├─ crates/hegn-agent/src/profile/   harness profiles, skill copies (env.sh, env.fish)
    │    ├─ crates/hegn-agent/src/shell_dotfiles.rs  host shell dotfiles + per-VM state
    │    └─ crates/hegn-network/             control and data TAP pools, nftables
    └─ crates/hegn-diagnostics/src/doctor/   shared prerequisite checks and setup plan

  virtiofsd (sandboxed, one per project) ◄── project directory on host
  cloud-hypervisor ── /dev/kvm, API + serial sockets, control TAP (+ data TAP),
        │             seccomp + Landlock
        ├─ serial console      boot, provisioning, recovery
        └─ guest sshd on the control TAP ── SSH PTYs ── agent / shell
```

**Guest view.** One virtio-fs mount per exported project below `/projects`
(`guest_projects_base`), one of them the VM's primary. The share at
`/run/hegn/profile` is always attached and carries the VM's private profile and
skill copy plus the `control/` directory for the guest update helper.

**Network.** Every VM has a control TAP `hegnc<i>` (SSH only). It has no default
route, DNS, forwarding or masquerade. With `network = "guarded"` the guest also
gets a data TAP `hegn<i>` that allows public HTTP(S) and public DNS only. With
`network = "off"` the data NIC is removed and the guest has no egress.

**Native virtio-fs.** Cloud Hypervisor implements virtio-fs itself, so no patched
VMM is needed. hegn passes one `--fs tag=<prefix>-<i>,socket=…` per project and
`--memory size=…M,shared=on`. Tags are index-based, so renaming a project does
not reorder devices.

**VMM hardening.** Cloud Hypervisor always runs with `--seccomp true` and
`--landlock`; there is no switch to disable either. On cold boot hegn adds a
read-only Landlock rule for `/sys/devices/virtual/net/<tap>` per TAP. Without it
the VMM fails with `EACCES` while creating virtio-net, because its own ruleset
grants only `/dev/net/tun`. Cloud Hypervisor stores those rules in the snapshot
`config.json`; restore verifies them there and applies the embedded config,
because passing `--landlock-rules` on the restore command line trips a clap
group that demands `--kernel`, which would silently turn the restore into a
cold boot. Each `virtiofsd` runs with `--sandbox namespace` (or
`chroot`) and `--cache never`. A finished snapshot is moved out of
`snapshots_dir/.staging/` and its files are tightened to `0600`, so the VMM
never gets write access to completed checkpoints.

---

## 3. Runtime topology

### 3.1 Processes

| Process | Purpose | Lifetime |
| --- | --- | --- |
| `hegn` CLI/TUI | UI, orchestration, guardrails, API calls | Foreground; may exit while the VM runs |
| `ssh` (OpenSSH) | One interactive guest PTY or `--command` | One per attached session |
| `virtiofsd` | Exports exactly one canonical project directory | Until stop, restore or VM exit |
| `cloud-hypervisor` | KVM VMM | Until stop, restore or guest exit |
| `hegn __console-relay` | Sole client of the serial socket; appends the log; serves attach | Until VMM exit or stop |
| `hegn __autosnapshot` | Periodic checkpoint worker | Until stop or VMM exit |
| `hegn __idlewatch` | Idle-VM detector that checkpoints and stops the VM | Until stopped or disabled |
| `hegn __updatewatch` | Detached per-VM update checker and idle security updater | Until VM stops/exits or updates disabled |
| `hegn __shutdown-checkpoint` | Host-shutdown hook that checkpoints running VMs | One-shot at host shutdown |

One `virtiofsd` per exported member, one VMM and one relay per VM. Worktrees
are members but are not exported, so they add no daemon. The CLI deliberately
lets the children outlive it. It forgets the `Child` handles only after
`session.json` is written; on any earlier error it kills every child it started.

### 3.2 Run directory

`<vms_dir>/<vm>/run/` (created `0700`; the relay socket is `0600`):

| File | Contents |
| --- | --- |
| `cloud-hypervisor.sock`, `serial.sock` | VMM REST API and guest serial sockets |
| `console.sock` | Relay socket used by the TUI and `--serial` attach |
| `virtiofs-<i>.sock`, `profile-virtiofs.sock` | vhost-user sockets per member and for the profile |
| `*.pid` | Last known pids: VMM, relay, each virtiofsd, profile daemon, autosave, idle, update worker (`updatewatch.pid`) |
| `session.json` | Session record (`guest_ip`, `ssh_user`, pids, start time, `resumed` for snapshot restores) |
| `membership.json` | Members exported by this boot (tag, path, guest path, read-only, kind) |
| `cloud-init.img` | NoCloud seed; public boot configuration only |
| `cloud-hypervisor.log`, `console-relay.log`, `autosave.log`, `updatewatch.log` | Process stderr and VMM log |
| `hegn.log` | Timestamped lifecycle diagnostics (`0600`) |
| `hegn.lock` | `flock` for lifecycle operations |
| `update.lock` | `flock` serializing host update operations (`0600`); held across apply/rollback and kept across a rollback stop/start |
| `stale-<timestamp>/` | Archived runtime files from an unreadable or older session |

`membership.json` is written atomically. `stop` kills daemons from that manifest,
and `attach` compares it with the registry.

### 3.3 Serial logs

`<state>/logs/session-<timestamp>-<project>-<pid>.log`, created before the VMM
starts (`0600`, `O_NOFOLLOW | O_CREAT | O_EXCL`). The relay appends every byte.
Attach replays the tail, then streams live output, so the log stays complete
after `vm stop`.

- Logs can contain secrets printed by an agent. They are never uploaded.
- `hegn logs show` strips terminal control and bidi-override characters unless
  `--raw` is given.
- Pruning deletes only hegn's own `session-*.log` files and never the active one.

### 3.4 Data directories

| Path | Contents | Mode |
| --- | --- | --- |
| `~/.config/hegn/config.toml` | User config | user default |
| `~/.config/hegn/profiles/` | Per-harness profile templates and `configs/<slug>.toml` | files `0600` |
| `~/.config/hegn/shell/` | Host shell dotfiles: `bashrc`, `zshrc`, `config.fish` | dir `0700`; files user default |
| `~/.config/hegn/templates/` | `AGENTS.md` templates | user default |
| `~/.local/state/hegn/projects.toml` | Private project registry (membership, read-only, kind, lineage) | `0600`, lock beside it |
| `~/.local/state/hegn/logs/` | Serial logs | `0700`, files `0600` |
| `~/.local/state/hegn/state.json` | Recent and hidden projects | user default |
| `~/.local/state/hegn/host-tools.json` | Cached read-only host tool update report | `0600`, read up to 256 KiB |
| `~/.local/share/hegn/snapshots/` | Completed snapshots; `.staging/` is the only VMM write path | `0700`, files `0600` |
| `~/.local/share/hegn/vms/<vm>/` | `vm.toml`, `run/`, `ssh/`, private rootfs, `backups/`, `updates.json`, `base-image.json`, `shell-dotfiles.json`, `profile/bundle/`, `workspaces/` | `0700` |
| `~/.local/share/hegn/vms/<vm>/backups/` | Pre-update reflink rootfs backups | dir `0700`, files `0600` |
| `~/.local/share/hegn/vms/<vm>/updates.json` | Persisted update state, fingerprint, epoch and last apply | `0600`, read up to 256 KiB |
| `~/.local/share/hegn/vms/<vm>/base-image.json` | Base image provenance record | `0600`, read up to 32 KiB |
| `~/.local/share/hegn/vms/<vm>/shell-dotfiles.json` | Per-shell shell-dotfile decision state (hash, applied/skipped, user, target) | `0600`, atomic, symlink-safe |
| `~/.local/share/hegn/vms/<vm>/profile/bundle/control/` | Guest update control files | dir `0700` |
| `~/.local/share/hegn/vms/<vm>/ssh/` | Client key, public key, `known_hosts`; never exported | dir `0700`, key `0600` |
| `~/.local/share/hegn/images/` | Kernel and rootfs | files `0600` |
| `~/Projects/hegn/` | Projects and import symlinks | user default |

Every path can be overridden in `config.toml` or by environment variables
([`configuration.md`](configuration.md)).

---

## 4. Modules

| Crate / module | Responsibility | Notable invariants |
| --- | --- | --- |
| `crates/hegn/` | Binary entry point and thin facade over the domain crates | Keeps the `hegn` binary and historic facade re-exports stable |
| `crates/hegn-cli/` | Clap surface, per-command handlers, text/JSON output, completion script generation | Every TUI operation has a CLI form; hidden `instance` only prints the v2 mapping |
| `crates/hegn-completions/` | Shell detection, install paths and completion install helpers | Script generation stays in `hegn-cli`; `hegn-tui` does not depend on the CLI |
| `crates/hegn-config/` | Schema, defaults, env overrides, validation, presets, launch schema, update policy (`updates.rs`), pins + `PIN_HISTORY`, constants; `Shell` enum with package/login-path/dotfile/guest-rc-path helpers; `harness_serde` for `Option<Harness>`; the settings editor lives in `hegn-tui-app` | Unknown keys rejected; HTTPS URLs and 64-hex SHA-256 only; legacy `harness = "shell"` and empty strings deserialize as `None`; `updates.rs` validates `1..=720` intervals and `1..=5` backup retention; per-VM overrides inherit global values |
| `crates/hegn-project/` | Discovery, create, import, clone, fork, assign, delete, resolve, git summaries, session state | Registry is authoritative; import only creates a symlink; dangerous targets refused |
| `crates/hegn-project/src/registry.rs` | Private `projects.toml` (version 2) | `0600`, `O_NOFOLLOW`, atomic writes, `flock`; unique names and paths; no nesting except a named worktree |
| `crates/hegn-project/src/workspace.rs` | Clone and worktree forks | Clone is `git clone --local` under `vms/<vm>/workspaces/`; worktree must be a real member of its writable parent |
| `crates/hegn-security/` | `tirith-core` integration and workspace guardrails | Every exported member mount is a workspace root; scanner fails closed beyond its depth and size budget |
| `crates/hegn-network/` | Control and data TAP pools, nftables, marker, boot unit | Root-owned marker v3; anti-spoof; control TAP has no egress; data TAP is public HTTP(S)/DNS only |
| `crates/hegn-config/src/vm/` | `vm.toml` model (version 2) and `VmStore` | Name becomes a path component and is validated; `0600`, `O_NOFOLLOW`, atomic writes |
| `crates/hegn-vm/src/manager/` | Lifecycle, lock, boot plan, membership manifest, session record, autosave, idle, repair, update orchestration/state/backups/worker | One lifecycle lock per VM plus separate `run/update.lock`; preflight before spawn; every error path kills all daemons; backups are reflink-only and private |
| `crates/hegn-vm/src/hypervisor/` | Typed REST client over `/api/v1` | Frames by `Content-Length` or chunked encoding; bounded responses; pause, resume, info, snapshot only |
| `crates/hegn-cloud-init/` | NoCloud seed, user-data, netplan, sshd drop-in, mount block, guest update helper install, POSIX and fish guest snippets | FAT volume `CIDATA`; public-key-only sshd; no private keys in the seed; mount failures are loud; `SEED_VERSION` 21 binds update plan/helper, selected shell and fish snippets into seed identity |
| `crates/hegn-vm/src/virtiofs/` | virtiofsd argv and process construction | One daemon per member; directory canonicalized; always sandboxed; `--cache never` |
| `crates/hegn-images/src/rootfs/` | Per-VM disk growth and provenance recording | Sparse raw growth; qcow2 virtual size grown in place; floor of 16 GiB; new copy writes `base-image.json` |
| `crates/hegn-images/` | Streaming download, SHA-256 verify, install, asset status, provenance and pin-update planning | Pins live in `hegn-config`; HTTPS only; checksum before rename; 4 GiB cap; no overwrite without `--force`; pin update never touches customized values; config backups `0600` |
| `crates/hegn-session/src/ssh/` | Per-VM OpenSSH identity, fixed client argv and one-shot shell dotfile upload | `-F /dev/null`, `IdentitiesOnly`, per-VM `known_hosts`, `BatchMode`, no agent or TCP forwarding; no serial fallback; upload writes stdin through a static `/bin/sh` wrapper |
| `crates/hegn-session/src/shell.rs` | Shell-neutral guest command helpers (`guarded_cd`, `cwd_command`, `session_command`, `dotfile_upload_command`) | POSIX syntax for bash/zsh, fish syntax for fish; paths quoted with `hegn-shared` helpers; upload wrapper contains no single quotes or backslashes |
| `crates/hegn-vm/src/console/` | Serial transport over the relay socket, attach bar wiring | Verifies VMM and relay before attaching; `--no-bar` for full-screen guests |
| `crates/hegn-session/src/attach_bar/` | Status-bar overlay and output gate | Clamps DECSTBM; never splits an escape sequence or UTF-8 character |
| `crates/hegn-session/src/relay/` | Detached serial relay | Sole VMM serial client; append-only log; bounded buffers; refuses to replace non-socket paths |
| `crates/hegn-session/src/logs/` | Log naming, listing, tail, prune | `O_NOFOLLOW`; regular files only; active log protected; foreign files kept |
| `crates/hegn-session/src/snapshot/` | Snapshot metadata, boot fingerprint, restore selection | Sanitized names; atomic metadata; legacy snapshots never restored or pruned |
| `crates/hegn-project/src/state/` | Recent and hidden-project persistence | Atomic tmp + rename |
| `crates/hegn-session/src/terminal/` | ANSI-aware scrollback for the embedded view | Strips CSI/OSC; caps line bytes and scrollback |
| `crates/hegn-agent/src/profile/` | Optional harness profiles, toolchain configs, `update` command lists, always-attached bundle (`env.sh`, `env.fish`), skill sync | Source, target, mode, env and update commands validated (`<=64`, single line, `<=1024` bytes); `None` harness resolves `Profile::default()` without a harness layer; skills seeded once per VM; sync-back skips symlinks; bundle always has real `0700` `control/` |
| `crates/hegn-agent/src/shell_dotfiles.rs` | Host shell dotfile selection, bounded read, SHA-256 hash, per-VM decision state and prompt eligibility | Only the selected shell's dotfile; 1 MiB cap; symlink to regular file allowed, non-regular rejected; state `0600` atomic symlink-safe; skipped hash remembered until content changes |
| `crates/hegn-agent/src/update/` | Guest update model, wire protocol, host `DirFd` control channel, deterministic plan and generated helper script/unit | Only static plan values enter the script; requests carry enums/ids only; results bounded to 64 KiB and strictly deserialized; stale ids ignored |
| `crates/hegn-agent/src/provision/` | First-boot install plan, script, shared apt helpers (`helpers.rs`), `base_packages()`, login-shell setup | Static install commands; package names validated; base packages independent of harness/shell; shell package and shell slug in fingerprints; `PROVISION_STATE_VERSION` 4; versioned fingerprints gate re-provisioning; provisioning and update helper share DNS/apt/IPv4/lock functions |
| `crates/hegn-agent/src/launch/` | Named agent commands and terminal integrations | External commands run in the guest over SSH; `auto` prefers herdr, then tmux |
| `crates/hegn-diagnostics/src/doctor/` | Host checks and automatic setup plan (CLI and TUI) | Required vs optional checks; setup is idempotent and touches only hegn-owned state |
| `crates/hegn-diagnostics/src/host_tools.rs` | Read-only local host tool version/package update inspection and cache (`host-tools.json`) | No root, no network sync, no installs; doctor reports cached updates as informational only |
| `crates/hegn-diagnostics/src/benchmark/` | Measured host cost (RSS, disk, snapshot estimate) | Deletes only its own `hegn-benchmark-*` projects |
| `crates/hegn-tui-app/src/app/` | State machine, modals (updates, `ShellDotfile`), keys, mouse, effects, update modal/badges (`updates.rs`); `form/` is the settings editor | Pure state transitions; side effects returned as `Effect`; update modal closes record `prompted_fingerprint`; shell-dotfile choice resumes the held attach |
| `crates/hegn-tui-ui/` | Ratatui renderer | Pure; returns hit rectangles; modals tested with `TestBackend` |
| `crates/hegn-tui/` | Terminal guard, event loop, background jobs | Restores the terminal on every exit path; scans and downloads run off the UI thread |
| `crates/hegn-shared/` | fs, process, path, text and numeric helpers | No domain imports, so there are no cycles |

---

## 5. Lifecycle flows

### 5.1 Boot (`hegn vm start`, `hegn open`, TUI start)

1. Resolve the selector (a project's VM, or `--vm`). Load `config.toml`,
   `vm.toml` and the registry.
2. Build the ordered member list from the registry, sorted by canonical path.
   Validate names, paths, nesting, worktree parents, `primary`,
   `max_projects_per_vm` and each export's safety. An empty VM, a missing member
   or a duplicate export is a hard error.
3. Preflight every binary, image **and member directory**; check KVM and
   Landlock; refuse a path already exported by another running VM; refuse a
   non-unique explicit `rootfs_image`.
4. Take `run/hegn.lock` (`LOCK_EX | LOCK_NB`). A second operation on the same VM
   fails fast; `apply` and attach paths wait for a competing operation and reuse
   the boot it started instead.
5. Clean up a stale session: kill only verified children. An unreadable or
   older `session.json` is archived to `run/stale-<timestamp>/`. Processes that
   reference the run directory and are not ours are never killed; the repair
   stops and reports their pid.
6. Create the session log, then give the VM a private rootfs (reflink or copy),
   grown to the 16 GiB floor.
7. Materialize the profile bundle (`Profile::default()` without a harness layer
   when `vm.harness` is `None`) into `<vm>/profile/bundle/`, including `env.sh`,
   `env.fish` and a real `0700` `control/` directory; the profile share is always
   attached (see §5.6).
8. If the newest autosave's boot fingerprint matches, restore it; otherwise log
   why and cold boot.
9. Ensure the per-VM SSH identity (`ssh/id_ed25519`, regenerated if corrupt).
10. Require the root-owned marker `/run/hegn/network.json` (version 3). Reserve
    the slot's control TAP, and its data TAP with `network = "guarded"`. The
    slot index `network_index` is stored so restores keep the same devices.
11. Write the NoCloud seed (`cloud_init = true`): serial autologin for
    recovery, one mount per member below `guest_projects_base`, the profile mount,
    the harness preset oneshot, the generated `/usr/local/sbin/hegn-update`
    helper and `hegn-update.service` unit, control and data netplan (static, by
    MAC), the public-key-only sshd drop-in, and the authorized key for
    `ssh_user`. The seed also renders the POSIX `/etc/profile.d` and fish
    `/etc/fish/conf.d` snippets (workspace, identity, endpoints) and embeds the
    provisioner with the selected login shell. The update plan id, helper script,
    selected shell and fish snippets are part of the seed identity
    (`SEED_VERSION` 21). Member mounts live in one marked `/etc/fstab`
    block that `hegn-mounts.service` rewrites on every boot; it also drops any
    other virtiofs row below the guest projects base and remounts every member
    from the current plan so stale tags or modes cannot survive.
12. Spawn one sandboxed `virtiofsd` per member plus the optional profile daemon,
    and wait for each socket.
13. Spawn Cloud Hypervisor with an explicit argv: API and serial sockets, kernel,
    disks, `--cpus`, `--memory … shared=on`, one `--fs` per member (plus the
    profile share), `--net` for the control TAP (and data TAP first when
    guarded), `--rng src=/dev/urandom`, `--seccomp true`, `--landlock` with one
    sysfs rule per TAP.
14. Start the detached relay. Its stderr goes to `run/console-relay.log`.
15. Wait until `vm.info` reports `Running`. Write pid files, `membership.json`
    and `session.json` (with `guest_ip` and `ssh_user`), spawn the autosave,
    idle and update workers, release the lock. The update worker performs the
    first due check asynchronously; `vm start` never waits for it.

On any failure every daemon and the VMM are killed and run links removed. The
serial log is **kept** and `run/hegn.log` gets a diagnostic line. If the session
record cannot be written, the VM is torn down rather than left unmanageable.

### 5.2 Attach (`hegn attach`, `hegn a`, `hegn open`)

- `hegn attach <project>` names the VM and the guest working directory.
  `hegn attach --vm <vm>` starts in the primary member, or in `$HOME` when none is
  present. A gone member is skipped with a warning, because a VM-level attach is
  read-only. `create`, `start` and `apply` remain strict.
- `hegn open <project>` boots the VM if needed, waits for SSH readiness, then
  attaches. `hegn attach` restores a VM suspended by idle-suspend or
  quit-with-snapshot, but never boots, restarts or repairs an ordinary stopped
  VM without a `suspended.json` marker. An attach that races a lifecycle
  operation (for example `hegn vm apply`) waits for `run/hegn.lock` and reuses
  the boot that operation started instead of failing with the lock error.
- **Shell dotfile check.** Before any interactive attach (`attach`, `open`,
  `launch`, `vm shell`; SSH and `--serial`; CLI and TUI), hegn compares the host
  dotfile for the VM's current shell in `shell_dir` with
  `<vm>/shell-dotfiles.json`. A first-seen or changed file prompts (`y/N` default
  No in the CLI; `Modal::ShellDotfile` with Apply/Skip in the TUI). Apply uploads
  over SSH via `SshTarget::upload_shell_dotfile`; Skip records the hash as
  skipped. Non-interactive runs print a hint and leave it pending. On `--serial`,
  the upload uses the control-TAP SSH channel; an unreachable SSH warns and lets
  the serial session continue. `hegn shell sync <vm>` applies manually.
- **SSH (default).** Requires a running VM, `guest_ip` and `ssh_user` in
  `session.json`, the `ssh` binary and the per-VM key. The target is
  `<ssh_user>@<guest_ip>:22` with a fixed argv: `-F /dev/null`,
  `IdentitiesOnly=yes`, the per-VM `known_hosts`, `StrictHostKeyChecking=accept-new`,
  `BatchMode=yes`, `ForwardAgent=no`, public-key only. `--command` runs through
  SSH exec in the guest project directory. The remote `cd` guard and interactive
  login handoff are generated for the VM's shell (POSIX for bash/zsh, fish
  syntax for fish); command text is passed through unchanged. A missing mount
  prints one `hegn: <path> is not available` line and the session continues from
  the current directory. Each attach gets its own PTY. The remote exit status is
  propagated; SSH's own failure (255) is reported as a hegn error with a hint.
- **Serial (`--serial`).** Verifies the relay pid and its command line, warns on
  membership drift (until `hegn vm apply`), and connects to `console.sock`. The
  relay replays the log tail, then forwards input and live output. The bottom
  row is reserved with DECSTBM. `Ctrl-B` or `Ctrl-]` detaches; the VM keeps
  running. `--no-bar` gives the full terminal to the guest.
- An SSH refusal, an authentication failure or a missing `guest_ip`/`ssh_user`
  is a hard error that names `--serial` and `hegn vm apply`. It never drops to
  the serial relay.
- On a TTY without `--json`, `open`/`attach`/`launch`/`vm shell` print one
  stderr hint line when stored state has pending guest updates and the effective
  mode is not `"off"`. It is local only and never triggers a check or boot.
- In the TUI, attach paths are gated by the update modal (§8) when the policy
  allows prompting and a new guest update fingerprint is pending.

### 5.3 Stop (`hegn vm stop`)

1. Take `hegn.lock`.
2. Collect the VMM, relay, autosave worker, each member `virtiofsd` (from
   `membership.json`) and the profile daemon.
3. Send `SIGTERM` only when the pid still matches the expected binary or relay
   command; wait up to two seconds; then `SIGKILL` under the same check.
4. Remove run files. The log and every workspace stay. SSH sessions end with
   the VMM.

### 5.4 Snapshots

**Manual create:** require a running VM with an API socket, pause, call
`vm.snapshot` into `.staging/<name>`, tighten permissions, rename into
`snapshots_dir`, and record `SnapshotMeta` (membership, `boot_fingerprint`).
Resume is always attempted. If saving metadata fails, the snapshot directory is
removed and the VM resumes.

**Autosave:** `start` and `restore` spawn `hegn __autosnapshot --vm <vm>`. Every
`snapshot_interval_secs` it checks that the VM is `Running` (it never resumes a
deliberately paused VM), takes a checkpoint tagged `autosave`, and prunes
automatic checkpoints beyond `snapshot_keep`. It exits when the VMM disappears.

**Boot fingerprint** (domain `hegn-snapshot-boot-v3`) covers everything that
changes the VMM device tree: ordered membership (tag, canonical path, slug,
read-only, kind), vCPUs, memory, rootfs path and format, `network_index`, profile
share presence, `seed_version`, `network_mode`, `seed_generation`, `ssh_user`,
a hash of the client public key, and `update_epoch` from `updates.json` **only
when greater than zero** (epoch `0` stays bit-identical to legacy snapshots).
The profile share is always present, and `SEED_VERSION` 21 changes seed identity,
so upgrades may invalidate pre-update snapshots once (cold boot).

**Automatic resume** selects the newest autosave whose fingerprint matches. Any
mismatch, a missing member, a changed resource or identity, or an older domain
is logged and the VM cold boots. Manual and legacy snapshots are never selected.
A manual restore refuses with changed fields (including `update epoch`).
Autosave and idle workers skip their action while `run/update.lock` is held, so
no snapshot is taken during an update or rollback.

**Restore** (`hegn snapshot restore`):

1. Validate the directory (`config.json`, `state.json`, `memory-ranges`). Refuse
   a legacy snapshot, an older domain, a snapshot without a control NIC, a
   snapshot whose embedded config disables Landlock or lacks the staging/TAP
   rules, and a manual restore whose fingerprint differs. The error names the
   changed fields. There is no `--force`.
2. Validate every recorded member path with the boot rules.
3. Preflight Cloud Hypervisor and virtiofsd **before** stopping the current VM.
4. Take the lock. Terminate the old VMM, relay and filesystem daemons. Reserve
   the same slot's TAPs.
5. Re-spawn the recorded daemons on the same sockets, regenerate the seed from
   the recorded membership and network mode, and start the VMM with
   `--seccomp true --landlock --restore source_url=file://<dir>,resume=true`.
   The restored VMM applies the Landlock rules embedded in the snapshot's
   `config.json`; no `vm-config` flag is passed, because Cloud Hypervisor
   requires a kernel/firmware payload for those and then ignores `--restore`.
   Both TAP MACs are checked against the snapshot first.
6. On success, write the new session record and manifest and restart autosave.
   On failure, kill the children and remove the new log.

Cloud Hypervisor restores the device tree embedded in the snapshot, so a
restore cannot add or remove a share. Changing membership or resources therefore
requires a cold boot or `hegn vm apply`.

The guest `hegn-maintenance.service` reads the RTC and mixes `/dev/hwrng` into the
CRNG every 15 seconds, so a restored guest corrects its clock and reseeds without
NTP.

### 5.5 Projects: create, import, assign, clone, fork

- **Create** writes into `projects_root` (default `~/Projects/hegn`), seeds
  `AGENTS.md` and `README.md`, runs `git init`, and registers the entry. With
  `--vm` it assigns immediately; with `--solo` it creates a one-member VM named
  after the project.
- **Import** creates a symlink `projects_root/<name> -> <canonical source>` and
  never moves, copies or rewrites the project. It refuses `/`, `$HOME`, the
  projects root, an ancestor of it, a path already inside it, and anything that
  overlaps hegn state, snapshots, VMs, templates, profiles or config.
- **Discovery** resolves symlinks and skips any link into those dangerous
  targets, so a planted link cannot export the host filesystem or runtime state.
- **Assign** upserts the entry, sets `vm` and `read_only`, and sets the VM's
  `primary` when it had none. The registry is validated before returning and is
  rolled back on failure. Unassigning hands `primary` to the next member. A
  running VM is not modified; it warns until `hegn vm apply`.
- **Clone** (`hegn project clone <URL>`, TUI add-project tab 3) is a
  security-sensitive pipeline:
  1. Accept only `https://`, `ssh://` and scp-style `user@host:path`. Reject
     `file://`, `http://`, `git://`, local paths, leading dashes, control
     characters and inputs over 2048 bytes.
  2. Run `tirith-core` on the original URL (`git clone -- <url> <target>`), then
     redact the findings. `Block` is a hard error. `Warn` goes to the CLI
     (continue unless `--strict`) or the TUI security modal (start only on `a`).
  3. Clone with hooks, fsmonitor, LFS smudge and local transports disabled
     (`core.hooksPath=/dev/null`, `protocol.file.allow=never`,
     `--no-recurse-submodules`, `GIT_TERMINAL_PROMPT=0`), into a private
     `.clone-<name>-<random>` sibling (mode `0700`, create-only), so the final
     rename is atomic and a planted entry is never reused. Any failure removes
     the temporary directory.
  4. Scan the finished tree without modifying it
     (`crates/hegn-project/src/scan.rs`). The scan reports hooks,
     `core.hooksPath`/fsmonitor/filters, credential helpers, `url.*.insteadOf`,
     escaping symlinks, package install scripts, large files and existing
     `AGENTS.md`/`README.md`. Existing files are never overwritten.
     The walk stops at 100 000 entries and reports `truncated`.
  5. Register only after the report is accepted. `--strict` aborts on warnings or
     High findings; `--yes` keeps the clone non-interactively; `--json` always
     prints one object (`ok`, `error`, `name`, `path`, `vm`, `kept`, `findings`,
     `large_files`, `truncated`, `entries_scanned`).
  The scan is heuristic. Deletion is always an explicit action.
- **Fork** (`hegn project fork`) defaults to **clone**: `git clone --local` into
  `vms/<vm>/workspaces/<name>`, verified as a real `.git` at the parent's HEAD,
  registered as `kind = clone, managed = true`, and exported like any project.
  **Worktree** (`--mode worktree`) runs `git worktree add` inside the parent at
  `<parent>/.hegn/worktrees/<name>`, verifies it with `git worktree list`, and
  registers `kind = worktree` with no export of its own. It inherits the parent's
  VM. Deletion uses `git worktree remove` or a checked managed path only.

### 5.6 Harness profiles and skills

1. `hegn config init` and `hegn doctor --fix` write one `0600` template per
   agent harness into `profiles/`. Existing files are never overwritten.
2. On start, `crates/hegn-agent/src/profile/` loads `profiles/<harness>.toml`
   when `vm.harness` is `Some`, or `Profile::default()` without a harness layer
   when it is `None`, resolves `vm.profiles` (built-in presets plus
   `profiles/configs/<slug>.toml`, with `requires` ordered topologically),
   validates every package, source, target, mode, env and `update` command, and
   materializes `<vm>/profile/bundle/`.
   Packages union; environment keys override; update commands append deduplicated;
   file and skill targets that conflict keep the earlier source and warn. The
   bundle always carries a real `0700` `control/` directory.
3. Config files are copied fresh on every start. A skill directory is seeded only
   when its per-VM copy does not exist, so guest-created skills survive reboots.
   A root-owned leftover bundle from `sudo` is replaced when empty; otherwise the
   error names the exact `sudo rm -rf` to run.
4. The bundle has a tab-separated `manifest`, an `env.sh`, an `env.fish` and the
   copies. The host-side mapping stays outside the exported directory.
5. A second `virtiofsd` exports only `bundle/` at `/run/hegn/profile` and is
   always started, even for an empty profile, so the update control channel is
   reachable. The guest script `/usr/local/sbin/hegn-apply-profile` runs on
   every boot, before the install marker check; it installs `env.sh` as
   `/etc/profile.d/hegn-profile.sh` and `env.fish` as
   `/etc/fish/conf.d/hegn-profile.fish` behind the symlinked-parent guard and a
   final-symlink unlink, with `0600 root:root` for a root SSH user and `0640
   root:<ssh_user>` otherwise, or `0640 root:sudo` when hardening makes the
   serial login `hegn` differ from `ssh_user = "ubuntu"` (both admin accounts
   are in the image's `sudo` group; directories are created `0755`).
6. The provisioner (`crates/hegn-agent/src/provision/`) grows the root
   filesystem, waits for DNS, retries `apt-get`, installs toolchain configs in a
   `toolchains` stage, and emits `hegn-progress:` JSON lines on the serial
   console. Base packages (`git`, `curl`, `ca-certificates`, `ripgrep`,
   `fd-find`, `less`, `jq`) come from `base_packages()` independent of harness
   and shell; selecting `zsh` or `fish` adds its apt package. Two versioned
   markers gate re-provisioning (`PROVISION_STATE_VERSION` is 4). The package
   marker covers the package list, config slugs, install command bodies, the
   harness, the selected shell and `PROVISION_STATE_VERSION`. The toolchain
   marker covers the toolchain inputs and the shell slug alone, so a package-only
   change does not re-download rustup, uv or npm. A marker-only upgrade from an
   older hegn without a package marker takes the offline shortcut only for
   `bash`, and only when every requested package is installed (`dpkg-query`)
   and the requested harness binary exists; it runs before the seed-identity
   cleanup and refreshes the provision marker with the current id. Plans with
   toolchain configs, and VMs using `zsh` or `fish`, run the normal package
   install and `usermod` steps first so the shell and requested plan are
   actually installed. A changed seed
   identity (for example after `hegn vm apply`) re-runs the harness installer on
   the existing rootfs; the npm harness commands pass `--force` so replacing an
   existing global binary succeeds instead of failing with `EEXIST`.
7. `hegn skills sync` merges host changes into the VM copy. `hegn skills
   sync-back` copies changed regular files to the host source. It refuses
   symlinks, special files and a live VM (unless `--force`).

### 5.7 Login shell, fish snippets and shell dotfiles

- **Login shell.** `Config` has `harness: Option<Harness>`, `shell: Shell` and
  `shell_dir: PathBuf`; `VmConfig` has `harness: Option<Harness>` and
  `shell: Shell`, and `VmConfig::from_config` persists the resolved shell
  explicitly in `vm.toml`. `vm.shell` is `bash` (default), `zsh` or `fish`,
  independent of the optional `vm.harness`. `Shell` in `hegn-config` centralizes
  the apt package, login path, host dotfile name and guest rc path; `shell_dir`
  is wired through `paths.rs`, `env.rs` (`HEGN_SHELL_DIR`), `validate.rs`
  (absolute), `protected_paths()`, `ensure_dirs()` (`0700`) and `doctor`. After
  `apt_install` and before the early "already provisioned" exit, the provisioner runs
  one `usermod -s <login_path> <user>` invocation per deduplicated login user:
  `root`, the effective SSH user and the serial autologin user (`hegn` with
  credential hardening, otherwise `root`), so the serial console does not fall
  back to bash. Cloud-init keeps the `hegn` user at `/bin/bash` until
  provisioning has installed the package. The selected shell slug is part of
  both package and profile hashes, so switching shells re-runs the provisioner
  and toolchain stage.
- **Guest snippets.** POSIX snippets remain in `/etc/profile.d` for bash and zsh
  (Ubuntu/Debian zsh loads `/etc/profile.d/*.sh` via `/etc/zsh/zprofile`). Fish
  variants live under `/etc/fish/conf.d/`: `hegn-workspace.fish` (enter the
  primary mount only in interactive fish, only from `$HOME`, and only when
  `mountpoint -q` succeeds, so non-interactive `fish -c` commands never change
  directory), `99-hegn-identity.fish`
  (`HEGN_VM`/`HEGN_PROJECT`/`HEGN_HARNESS`/`HEGN_WORKSPACE` plus a guarded
  `fish_prompt` wrapper that calls the original prompt first to preserve its
  exit status and keeps the default prompt), `hegn-endpoints.fish`
  (`HEGN_ENDPOINT_*` and `OLLAMA_HOST`, quoted with `fish_quote_always`) and
  `hegn-path.fish` (`/root/.local/bin` and `/usr/local/bin` prepended). The
  provisioner writes `hegn-path.fish` before the early exit so existing VMs gain
  it on seed upgrade. `env.fish` is written beside `env.sh` in the profile bundle
  using fish-safe quoting and installed as `/etc/fish/conf.d/hegn-profile.fish`.
  POSIX and fish quoting helpers live in `hegn-shared::text` and are tested for
  quotes, backslashes, whitespace, `$` and fish `%` process expansion.
- **Shell dotfiles.** `hegn-agent::shell_dotfiles` reads the selected shell's
  source from `shell_dir` (`~/.config/hegn/shell/` by default): `bashrc`,
  `zshrc` or `config.fish`, bounded to 1 MiB, with a SHA-256 content hash. The
  target is relative to the effective SSH user's home (`~/.bashrc`, `~/.zshrc`,
  `~/.config/fish/config.fish`). Per-VM state lives in
  `<vm>/shell-dotfiles.json` (`0600`, atomic, symlink-safe) per shell and target
  with the last decided hash, `applied`/`skipped` and target user/path; rebuild
  and delete reset it. `pending_change` is true when the source exists and its
  hash or target differs from the last decision, including the first attach.
  CLI attach paths prompt `y/N` (default No), record Skip, leave non-interactive
  calls pending with a hint, and upload with `SshTarget::upload_shell_dotfile`
  (stdin over one-shot SSH through the static `/bin/sh -c` wrapper with the
  absolute `SshUser::home()` target embedded, never guest `$HOME`; `mktemp`
  creates an exclusive `0600` temp file in the target directory, `chmod 600`
  precedes the write, failures remove it and success uses atomic `mv -fT`; a
  directory target fails cleanly and a symlink is replaced itself). Captured
  SSH stderr (readiness probes and uploads) is bounded to 8 KiB, fully drained,
  capped again after lossy decoding and sanitized before it reaches the host
  terminal. A confirmed upload checks that the re-read source hash, shell, user
  and target still match the approved pending change (reloading `vm.toml` after
  the wait), failing closed without uploading or writing state. The TUI uses the
  `Modal::ShellDotfile` confirmation modal (Apply/Skip, scrollable on small
  terminals) and resumes the held attach immediately on decision while a
  background upload job waits for the attach-started VM to accept SSH without
  booting a VM itself. SSH readiness waits preserve pinned host keys for an
  already-running or snapshot-restored VM (`session.json` `resumed`) and when
  the bounded, symlink-safe 3 MiB boot-marker scan of the current session log is
  indeterminate (missing, non-regular, unreadable or marker outside the
  window); only a cold boot whose log proves cloud-init has not finished waits
  for its host-key rotation before refreshing `known_hosts`. A failed upload is
  not recorded as `applied`.
  Serial attach uses the same prompt and uploads over the control-TAP SSH
  channel, warning and continuing serial if SSH is unreachable.
  `hegn shell sync <vm>` applies the current shell's dotfile immediately.

### 5.8 Images

`hegn images download`: read the pinned URL and SHA-256; skip existing files
unless `--force`; stream into a private `.<name>.part-<pid>-<nanos>` sibling while
hashing it, with a 4 GiB cap and connect/overall timeouts; delete the temporary
on mismatch or I/O error; fsync, rename over the destination, and set `0600`.
`hegn images verify` re-hashes installed files and exits 1 on mismatch.

When `prepare_rootfs` creates a VM's private rootfs copy, it writes
`<vm>/base-image.json` (`0600`, atomic, symlink-safe) with the source rootfs and
kernel URLs/SHA-256 values, artifact names, format and timestamp. Freshness
compares rootfs/kernel URL+SHA-256 and rootfs format with current config; a
missing record is `unknown`, not outdated.

`hegn images update` classifies configured kernel/rootfs pairs against the
compiled-in pin and `PIN_HISTORY`: current, outdated (matches a historical
default, advanced to the current URL/SHA-256/format and default artifact path),
or customized (never rewritten). A changing plan writes a `0600`
`config.toml.bak-<timestamp>` (counter on collision), refuses symlinked or
non-regular configs, rewrites atomically, and prints that comments may be lost;
`--check` writes nothing. Missing images are downloaded/verified unless
`--no-download`. It never rebuilds VMs; provenance makes them report outdated.

### 5.9 Doctor

`doctor::run` performs cheap, blocking checks and returns required and optional
results. Required checks include Cloud Hypervisor, virtiofsd, `ssh`,
`ssh-keygen`, `/dev/kvm`, Landlock, the kernel and rootfs images, and the
projects root. Optional checks include lazygit, the logs directory, an editor and
the legacy-state reports. Other checks:

- **permissions:** walks the private roots and flags foreign-owned or
  unusable entries. Symlinks are never followed.
- **network:** requires marker version 3, the control TAP family and the control
  nftables rules.
- **VMs:** for each running VM, checks `guest_ip`, `ssh_user` and the per-VM key.
- **guest health:** parses the newest `hegn-health` line from the five newest
  session logs (see the known gap in [§14](#14-known-limitations-and-future-work)).
- **legacy:** `legacy instance dirs`, `legacy snapshots`, `legacy project keys`
  and `deprecated config keys` are informational (`!`). They never change the
  exit code and never delete anything.
- **host tool updates:** reads the cached `state_dir/host-tools.json` from the
  last `hegn update check` and reports available updates as informational (`!`)
  only; it never fails doctor and never installs anything. Host tool probing is
  read-only and local (binary `--version`, package owner, local upgrade list)
  for `cloud-hypervisor`, `virtiofsd` and `hegn` across pacman/apt/dnf.

The TUI opens the doctor on first launch when a required check fails, on VM
start or attach failure, and from `!`. `s` (setup) runs `hegn doctor --fix`
logic after confirmation: create directories, write the default config,
download and verify images, and configure the network through `pkexec` (or
`sudo`). Setup also installs `hegn-network.service` so the guard returns after
reboot. Repairs refuse system trees (`/etc`, `/usr`, `/var/lib`, `/root`, …) and
any ancestor that is not owned by the user or root.

### 5.10 Automatic updates

**Policy and state.** `hegn-config/src/updates.rs` defines the global
`[updates]` table (`mode`, `check_interval_hours`, `prompt_on_attach`, `backup`,
`backup_keep`, `allow_major`) and `VmUpdates` overrides (`mode`,
`check_interval_hours`) stored in `vm.toml`. `hegn-vm/src/manager/update_state.rs`
persists `<vm>/updates.json` (`0600`, atomic, 256 KiB read cap) with the check
result, guest-only `fingerprint` (hash of harness/package/toolchain updates;
base image and host tools excluded), `prompted_fingerprint`,
`auto_blocked_fingerprint`, `last_apply`, `update_epoch` and `reason`. The host
merges guest-returned entries with base-image freshness and cached host tools
at check time.

**Plan and guest helper.** `hegn-agent/src/update/plan.rs` builds a
deterministic plan for the VM's harness and every resolved profile with
non-empty `update` commands; a stable `plan_id` hashes the plan. `plan.rs` /
`script.rs` render static `/usr/local/sbin/hegn-update` (`0700`) and
`hegn-update.service` (`0644`, enabled after provisioning, poll every 2 s,
`Restart=always`). Only validated plan values are interpolated. Cloud-init
installs them and binds the plan id/script into the seed identity
(`SEED_VERSION` 21), so changing the plan or updating hegn makes the next cold
boot / `vm apply` re-provision the helper. `hegn-agent/src/provision/helpers.rs`
shares DNS/IPv4/apt lock/retry helpers between provisioning and updates. The
helper keeps volatile state (lock, freeze watchdog pid, recent request ids) in
tmpfs `/run/hegn-update/` and uses `/var/lib/hegn/` only for the installer
workspace, guards requests with `flock`, suppresses replayed ids, and emits
`hegn-update:` JSON progress lines on the serial console. `fsfreeze
--freeze` / `--unfreeze` and the watchdog avoid writing to the frozen root
filesystem; thawing is the first filesystem write after a freeze.

**Control channel.** The profile bundle's `control/` directory
(`/run/hegn/profile/control`, `0700`) is always created and repaired through
descriptor-relative helpers. Host writes `request.json` atomically via `DirFd`
and `O_NOFOLLOW`: version, random 32-hex `id`, operation enum
(`check|apply|sync|thaw`), category enums, package scope and `allow_major` —
never package names or shell fragments. The guest writes `helper.json`
(helper implementation version + `plan_id`) and `result.json` with the same
id. The host reads results via `DirFd`/`O_NOFOLLOW`, bounded to 64 KiB (helper
4 KiB), strictly deserialized, ignores stale ids/versions, and removes
request/result only on a fresh matching result. Older helper versions are
rejected so a VM with a stale helper must be restarted to reprovision it.
Guest text is displayed, never executed. A missing or mismatched helper
reports `helper_ready: false` with a restart / `hegn vm apply` hint; a running
VM upgraded from an older seed must be restarted once.

**Apply, backups and rollback.** `hegn-vm/src/manager/update.rs` requires a
running VM, takes `run/update.lock`, verifies the helper plan id, and for
`backup = "reflink"` sends `sync`/`fsfreeze --freeze /` (with a 60 s auto-thaw
watchdog), `FICLONE`s the rootfs to `<vm>/backups/rootfs-<timestamp>-<id>.<ext>`
(`0600`, `0700` dir), then sends `thaw` before applying. A reflink failure
aborts before any change; there is no full-copy fallback. `backup = "none"` is
the explicit opt-out. Apply sends the selected categories in fixed order
(harness → packages → toolchains), with apt `--only-upgrade`, kernel/grub/shim
exclusions, no `autoremove`, and harness verification; a failed npm/pip harness
verification reinstalls the previous version and reports `rolled_back`.
Successful apply prunes backups to `backup_keep` and increments `update_epoch`.
On a non-rolled-back failure or timeout with a backup, the host stops the VM
without a snapshot, restores the backup atomically, increments the epoch,
restarts it, and records `update_epoch`/`last_apply`; the lock stays held across
that stop/restart. A
failed/rolled-back attempt sets `auto_blocked_fingerprint` so the worker does
not retry the same fingerprint automatically. `hegn update rollback <vm>`
restores the newest backup (stopping/restarting a running VM), keeps the
backup, increments the epoch, clears the error and blocks that fingerprint.
`backup.rs` only lists regular `rootfs-*.{qcow2,raw}` files and refuses paths
outside `<vm>/backups/`.

**Triggers and workers.** `start` spawns `hegn __updatewatch --vm <name>`
unless the effective mode is `off` or cloud-init is disabled; the worker runs
detached, with `run/updatewatch.pid`/`updatewatch.log`, and exits when the VM
is stopped/deleted or updates are disabled. It performs the first due check
asynchronously (start never waits for it), wakes every 15 s, checks periodically
when `check_interval_hours` has elapsed, and uses exponential backoff starting
at 10 minutes, capped at 30 minutes, after failures; a missing/stale helper is
deferred rather than retried tightly. In `mode = "security"` it auto-applies
only apt security packages and non-major, non-manual harness patch updates, and
only while the VM is idle: no established SSH connection to the guest IP on
port 22 and VMM CPU at or below `idle_cpu_percent` for a 30 s grace period
(probe errors count as activity). Toolchains and major upgrades are never
auto-applied, and a completed auto-apply (including rollback) waits 30 minutes.
Stopped VMs are never booted for checks or updates; CLI and TUI report them
from local state. `start.rs`/`stop.rs`/`cleanup.rs` terminate verified worker
pids so leftovers never affect the next boot. `autosave.rs`/`idle.rs` skip
while `update.lock` is held; the lock file is deliberately kept across runtime
cleanup during rollback.

**CLI, TUI and reporting.** `hegn update status` is local-only (policy, state,
backups, base image, cached host tools); `check` refreshes host tools and asks
running VMs via the helper; `apply` / `rollback` implement the flows above;
`hegn images update` advances old default pins and records provenance freshness;
CLI attach paths print one stderr hint on a TTY (not with `--json`, not when
mode is `off`). The TUI loads persisted state for badges (`↑N` pending, `↻`
applying), gates attach on a new fingerprint when `prompt_on_attach` is enabled,
runs due checks with a spinner, and opens the `Updates` modal (category toggles,
`m` major, `a` apply, `Esc`/`n` closes and records `prompted_fingerprint`);
successful apply resumes a held attach. Settings gains the global **Updates**
page (`4`) and per-VM override fields with `inherit`. Rebuild removes
`backups/`, `updates.json` and `base-image.json` (refusing directories at those
paths); delete always removes backups, even when it keeps the VM directory for
workspaces.

---

## 6. Security model and invariants

These are product requirements, not implementation details.

1. **No host work, ever.** No fallback shell, local PTY, container or host command
   for project work. `doctor` and `logs` inspect the host and run no project code.
2. **Preflight, then spawn; clean up on failure.** Nothing starts until assets and
   binaries are known good. Partial starts are torn down; the serial log is kept.
3. **One lifecycle writer per VM.** `start`, `stop` and restore hold an exclusive
   `flock` on `run/hegn.lock`.
4. **One sandboxed daemon per export.** Each project has its own `virtiofsd` on a
   canonical directory. Multiplicity never comes from exporting a parent. A path
   appears at most once per VM, and two running VMs may not export the same path.
5. **Membership is host-owned.** The registry is private, `O_NOFOLLOW`, atomic
   and locked for writers, and never inside an exported directory. A repo-local
   `hegn.toml` cannot change membership, read-only status, resources or the tool
   profile.
6. **Nesting is rejected.** No member may contain another, except a worktree in
   its named parent. A worktree inherits the parent's VM and has no share of its
   own.
7. **Read-only is enforced twice.** `virtiofsd --readonly` plus a guest `ro` mount.
   It blocks writes, not reads.
8. **Attach verifies; it does not recover.** It checks the recorded VMM pid and
   binary, then the SSH target or (with `--serial`) the relay and membership.
   Membership drift only warns.
9. **Least privilege on disk.** Run and log directories `0700`; locks, logs,
   sessions, the registry, `vm.toml`, snapshots and images `0600`; `O_NOFOLLOW`
   wherever an untrusted name is opened.
10. **Untrusted output stays untrusted.** Names, log names and log contents are
    sanitized before rendering. `logs show --raw` is an explicit opt-in.
11. **Logs are private but may contain secrets.** They are never transmitted. Only
    hegn's own session logs are pruned, and never the active one.
12. **Direct input is visible.** `NORMAL`/`INSERT` and `INPUT DIRECT` labels are
    mandatory. Insert mode is inspected by `tirith-core`. External attach (the
    palette entry, `hegn attach`) hands the terminal to the guest as a deliberate
    action.
13. **Images are pinned, not trusted blindly.** HTTPS URL plus SHA-256.
    Unverified downloads need `--allow-unverified`; replacing a file needs
    `--force`; temporary files never become final images.
14. **Import never widens the export.** A symlink only; dangerous ancestors and
    state paths refused; discovery filters dangerous links.
15. **No hegn-built guest image.** Kernel and rootfs come from upstream Cloud
    Hypervisor releases. CI refreshes the pins and opens a reviewable PR.
16. **Deletion is bounded.** `project delete` removes one registry entry, never a
    VM or a sibling. `vm delete` unassigns members first and asks. Source
    directories are deleted only with an explicit file policy.
17. **Explicit rootfs images are unique per VM,** checked before boot.
18. **Projects in one VM are mutually visible.** This is documented, not hidden.
    The VM is the trust boundary; read-only does not provide secrecy.
19. **SSH is management-only.** It terminates on the control NIC, which has no
    default route, DNS, forwarding or masquerade. Only replies to host-initiated
    SSH are accepted. All egress goes through the guarded data TAP, which exists
    only with `network = "guarded"`.
20. **Serial is recovery, not a fallback.** `--serial` is always explicit.
21. **SSH identity is per VM and private.** Client key in `vms/<vm>/ssh/` (dir
    `0700`, key `0600`) with its own `known_hosts`. sshd accepts public keys only,
    for `ssh_user` only, with agent, TCP and X11 forwarding disabled and
    `MaxSessions` bounded.
22. **Updates cross the guest boundary only through a fixed channel.** Requests
    carry enums/ids only; the root helper is a static script built from
    validated plan values; host reads results bounded (64 KiB) via `DirFd`/
    `O_NOFOLLOW` with strict deserialization and stale-id rejection; guest text
    is display-only. Pre-update backups are reflink-only (no full-copy fallback)
    and major upgrades are never automatic.
23. **Update workers and snapshots respect each other.** `run/update.lock` is
    held for the whole apply/rollback (including stop/restart) and idle/autosave
    workers skip while it is held; `update_epoch` invalidates pre-update
    snapshots without changing epoch-0 fingerprints.
24. **Shell dotfiles cross the guest boundary as bounded data only.** The host
    source must be a regular file under `shell_dir` (a symlink to a regular file
    is followed; non-regular files are rejected), read with a 1 MiB cap and
    SHA-256 hashed. Prompts default to No; skipped hashes are remembered in
    `0600` atomic symlink-safe `<vm>/shell-dotfiles.json`, reset on rebuild and
    delete (before membership and network mutation). Upload uses a static
    shell-independent `/bin/sh -c` wrapper with no single quotes or backslashes,
    creating an exclusive `0600` temp file with `umask 077`/`mktemp`, setting
    `chmod 0600` before writing, cleaning up on failure and atomically replacing
    the target with `mv -fT` in the effective SSH user's home over the existing
    per-VM control-TAP SSH identity; the target user must match the effective
    SSH user. No sandbox, seccomp, Landlock, SSH argv or virtiofsd rule is
    weakened.
25. **Legacy harness values migrate without widening.** `harness = "shell"` and
    empty harness values deserialize as `None` in `config.toml`, `vm.toml`,
    project metadata and session records; the login shell is a separate `Shell`
    enum (`bash`/`zsh`/`fish`). The CLI keeps `--harness shell` as an alias for
    `none` with a hint.

### 6.1 Network guard

- **Egress allow-list (data TAP).** nftables accepts outbound TCP 80/443 and DNS to
  public resolvers, and drops RFC 1918, CGNAT, link-local, multicast and IPv6
  destinations and every packet addressed to the host. Guest root cannot remove
  host rules.
- **Host firewalls.** netfilter ANDs every base chain on `forward`, so
  `table inet hegn` can only allow packets. ufw and firewalld routed drop
  policies would discard accepted traffic. Setup therefore exempts the **data**
  TAP pool in whichever firewall is active. The exemption cannot widen what a
  guest reaches, because hegn's table must still accept the packet. Control TAPs
  get no such exemption.
- **Marker and rules.** Setup writes a root-owned marker. Privileged readers also
  list the live `inet hegn` table and refuse a marker whose rules are missing or
  partly flushed. `hegn network reload` rewrites only the table (including the
  endpoint DNAT set); TAPs and host exemptions stay.
- **Boot unit.** `hegn network setup --persist` installs `hegn-network.service`,
  which reruns the same fail-closed setup at boot. The unit is root-only, refuses
  an executable or ancestor that is not root-owned or is group/world-writable, and
  is removed by `teardown`.
- **Local endpoints.** Only the configured `local_endpoints` TCP ports are DNATed
  from the data TAP host address to `127.0.0.1`. Ports below 1024 are rejected.
  Control TAPs never get DNAT, and `route_localnet` is set only on data TAPs.
- **Known limits.** The guard is an allow-list, not a TLS-inspecting proxy. DNS
  tunnelling to an attacker-controlled domain is still possible.

### 6.2 Threat notes

- A malicious agent is constrained by KVM plus the VM's virtiofs exports. Every
  member is readable; read-only members are not writable.
- Imported symlinks are trusted only as far as the host user's permissions go. A
  same-user process can still rewrite the picker; hegn filters the most dangerous
  targets.
- Attach input (SSH and serial) bypasses `tirith-core` exactly like raw serial
  input. It is labelled, not hidden. Commands run with the guest user's rights
  inside the VM.

---

## 7. Image pinning and the weekly CI job

- `crates/hegn-config/src/pins.rs` holds per-architecture pins: version, artifact,
  URL and SHA-256 for the kernel and the rootfs, plus `PIN_HISTORY` of
  superseded defaults. Defaults are the official Cloud Hypervisor kernel and
  cloud image (qcow2 on x86_64, raw on aarch64). `hegn images update` uses the
  current pin and history to advance old default configs without touching
  customized values; `scripts/update_vm_images.py` appends the replaced pair to
  the history whenever it refreshes pins.
- `config.toml` may override URLs and digests (for a mirror). URLs must be
  `https://`, and digests must be 64 hex characters.
- `.github/workflows/vm-images.yml` runs on a weekly cron (`17 4 * * 1`) and on
  `workflow_dispatch`. It runs `scripts/update_vm_images.py --arch x86_64` and
  `--arch aarch64`. The script downloads the artifacts, hashes the real bytes and
  rewrites only the matching architecture block in
  `crates/hegn-config/src/pins.rs`.
- If the file changed, the job force-pushes `chore/vm-images` and creates or
  updates a PR with `gh`. A human reviews the artifacts before merging. Normal Rust
  CI then re-runs.
- `update_vm_images.py --check` fails when the pins are stale.
- The job needs `contents: write` and `pull-requests: write`. It publishes no
  release and caches no hegn-owned image.

Manual refresh:

```bash
python3 scripts/update_vm_images.py --arch x86_64
python3 scripts/update_vm_images.py --arch aarch64
cargo fmt --all --check && cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings
hegn images verify
```

Check the pinned rootfs against `rootfs_format` and `root_device` (the upstream
qcow2 image uses `/dev/vda1`).

---

## 8. TUI architecture

- **State.** `crates/hegn-tui-app/src/app/` owns all state: projects, VMs,
  membership, selection, focus, modal, VM status, snapshots, scrollback, input
  mode, toasts and hit rectangles. Submodules cover actions, keys, mouse, modals,
  config, project, snapshots, launch, doctor, security, provisioning and the
  terminal.
- **Rendering.** `crates/hegn-tui-ui/src/` is a pure renderer split into
  `screens/`, `modals/` and `widgets/`. It returns hit rectangles for tabs,
  chips, rows and the settings steppers. `header.rs` draws the breadcrumb line,
  `footer.rs` the pane tabs and global keys.
- **Event loop.** `crates/hegn-tui/src/event_loop.rs` owns the terminal, a 50 ms
  tick, crossterm events and effects. `effects.rs`, `messages.rs` and `jobs.rs`
  define effects, messages and background work. Effects that need the terminal
  (editor, lazygit) are returned to the loop.
- **Background work.** Project scans, image downloads, VM start (`hegn-start-vm`),
  snapshot restore (`hegn-restore-snapshot`), clone and fork run on named threads
  and report through an `mpsc` channel. Mutating jobs are tracked as busy entries
  and drawn as bottom-right wait boxes with a spinner and elapsed time until
  their `JobFinished` message arrives. `JobGuard` and `CompletionGuard` emit the
  terminal message when a worker panics, and `JobGuard` also covers spawn
  failures for tracked jobs, so no indicator or half-started state is left
  behind.
- **Cached paths.** Guest mount paths come from the VM config and membership
  manifest and are cached when the VM or assignment changes. The renderer never
  builds a boot plan or reads the disk while drawing.
- **Updates.** `crates/hegn-tui-app/src/app/updates.rs` holds the `Updates`
  modal state (category toggles, major opt-in, busy/checking/error), loads
  persisted `UpdateState` for badges (`↑N` pending, `↻` applying), and emits
  `Effect::CheckUpdates` / `Effect::ApplyUpdates` so checks/applies run off the
  UI thread. Attach paths gate on a new fingerprint when `prompt_on_attach` is
  on: stale state opens the modal with a spinner and requests a check; no new
  fingerprint (or helper missing/error) resumes the attach; closing marks
  `prompted_fingerprint`. Palette entries: **Check for updates** (`u` on the VM
  screen), **Apply updates…**, **Update status**. The VM Tools/Health views and
  dashboard show update status/badges and base-image rebuild hints; the settings
  editor adds the **Updates** page and VM override rows.
- **Background workers.** Besides autosave and idle, start spawns the detached
  `hegn __updatewatch --vm <name>` worker for non-`off` modes when cloud-init is
  enabled; it exits on stop/delete/off and uses the serial `hegn-update:`
  progress lines for the modal/toasts.
- **Shell dotfiles.** Attach paths check the pending shell dotfile before
  opening a session. A changed host file opens the `Modal::ShellDotfile` modal
  (source, shell, target; **Apply** / **Skip**); the choice is recorded and the
  held attach resumes immediately. Apply runs the upload as a background
  effect/job while the resumed attach owns any VM boot, provisioning progress and
  auto-launch; a failure surfaces as a toast/error dialog and does not record
  `applied`, so the next attach asks again.
- **Generation guards.** Only one SSH attach runs at a time. A repeated `Enter` for
  the same VM reports that one is in progress. A result for a superseded target is
  dropped. Moving to another project or VM cancels the queued attach.
- **Destructive actions** (delete VM, delete project, delete or restore snapshot,
  allow a flagged command) accept only their explicit key. `Enter` does not
  confirm them.
- **Scope.** VM actions that cannot be tied to a project (delete, VM settings)
  use the VM whose console is attached or the VM screen's open VM. The
  dashboard never acts on "the first" VM in a filtered list.
- **Terminal guard.** Raw mode, alternate screen, cursor and scroll region are
  restored on normal exit and on panic.
- **Theming.** Terminal default colors plus ANSI named colors only, so light and
  dark terminals both work.
- **Attach bar.** Reserves the bottom row with DECSTBM, repaints after every
  output burst and clamps the guest's own DECSTBM so the bar stays pinned. An
  `OutputGate` injects the bar only at a UTF-8 and escape-sequence boundary.

---

## 9. CLI / TUI parity

| Capability | TUI | CLI |
| --- | --- | --- |
| List projects | dashboard | `hegn projects` |
| Create project | add modal, tab 1 | `hegn project create` |
| Link existing directory | add modal, tab 2 | `hegn project import` |
| Clone repository | add modal, tab 3 | `hegn project clone` |
| Delete project | `d` | `hegn project delete` |
| Restore a hidden project | — | `hegn project restore` |
| Attach to a project's VM | `Enter` (SSH; serial in the embedded view) | `hegn attach`, `hegn open` (SSH; `--serial`) |
| Launch agent or command | `L` | `hegn launch`, `hegn open --command` |
| Assign / unassign project | assign modal, VM screen | `hegn project assign` / `unassign` |
| Set VM primary | VM screen | `hegn vm primary` |
| Start / stop / apply VM | `s` / `S` / VM screen | `hegn vm start` / `stop` / `apply` |
| VM members and shell | VM screen | `hegn vm projects`, `hegn vm shell` |
| Sync shell dotfile | shell dotfile prompt (Apply / Skip) | `hegn shell sync <vm>` |
| Create / edit VM | create and edit VM modals | `hegn vm create`, `hegn vm config` |
| Toolchain configs | create-VM form; VM tools pane | `hegn vm create --profile`, `hegn vm profiles` |
| Snapshots | snapshot panel | `hegn snapshot list/create/restore/delete/show` |
| Fork workspace | fork modal | `hegn project fork` |
| Git checkpoint | `c` in the git section | `hegn project checkpoint` |
| Command check | modal and insert-mode input | `hegn check` |
| Logs | — | `hegn logs list/path/show/prune` |
| Doctor and setup | `!`; setup `s` | `hegn doctor`, `hegn doctor --fix` |
| Image download and verify | doctor `d` | `hegn images download`, `hegn images verify` |
| Update check / apply / status | VM screen `u`, modal/palette | `hegn update check`, `hegn update apply`, `hegn update status` |
| Update rollback | — | `hegn update rollback <vm>` |
| Image pin update | — | `hegn images update` |
| Network guard | doctor setup | `hegn network setup/reload/teardown/status` |
| Benchmark | — | `hegn benchmark` |

Automation never depends on the TUI. Anything needed to recover or audit a
session has a CLI form.

---

## 10. Failure handling

| Failure | Behaviour |
| --- | --- |
| Missing kernel, rootfs, Cloud Hypervisor or virtiofsd | Hard error before any child starts; doctor and `hegn images download` named |
| Missing `/dev/kvm` or Landlock | Hard error; no bypass |
| VM has no members, or a member directory is missing | Hard error before spawn; every missing member listed; no partial boot |
| Duplicate or nested members, or more than `max_projects_per_vm` | Validation error before spawn |
| Two running VMs export the same path | Boot fails and names both VMs |
| One member `virtiofsd` fails during start | Kill all daemons, VMM and relay; keep the serial log |
| Start fails before guest boot | `run/hegn.log` gets the error; `hegn logs show` shows VMM output |
| Session record cannot be written | VM and daemons killed; run files and new log removed |
| Second lifecycle call on the same VM | Fails on `flock` with a retry hint; `apply` and attach wait and reuse the boot |
| Membership changed while running | Attach warns; `hegn vm apply` restarts |
| Pending shell dotfile on a non-interactive attach | Prints one hint line; nothing uploaded; remains pending |
| Shell dotfile upload fails | Error/toast; not recorded as `applied`; next attach asks again |
| Serial attach and SSH unreachable during dotfile upload | Warning; serial session continues; dotfile remains pending |
| Legacy `harness = "shell"` | Loads as no harness (`none`); CLI `--harness shell` is an alias with a hint |
| Provisioning cannot install zsh/fish | Provision fails like other apt errors; `network = "guarded"` with DNS is required |
| Auto-resume fingerprint mismatch | Skip the checkpoint; cold boot; log the reason |
| Manual restore fingerprint mismatch | Refused; changed fields named; no `--force` |
| Snapshot from an older domain, or without the control NIC | Not resumed; manual restore refused |
| Snapshot restore fails | Restored process dies; cleanup; the old VM is already stopped (preflight prevents config errors) |
| SSH refused, timed out or denied | Hard error naming `--serial` and `hegn vm apply`; VM keeps running; no password fallback |
| Host key mismatch | Hard error; `known_hosts` not overwritten; `hegn vm apply` or `rebuild` rotates guest host keys |
| Session record lacks `guest_ip` or `ssh_user` | Attach refused with a `--serial` hint; no guessing |
| Download checksum mismatch | Temporary file removed; no final image |
| Empty checksum, or existing image | Refused unless `--allow-unverified` or `--force` |
| Update helper missing or stale | `check` returns `helper_ready: false` with restart / `hegn vm apply` hint; `apply` fails before changing anything; worker defers with backoff |
| Reflink unavailable for pre-update backup | Apply aborts before any change; message names `[updates] backup = "none"`; no full-copy fallback |
| Concurrent update operation | Second operation fails with "an update is already in progress"; idle/autosave workers skip snapshots while locked |
| Guest update fails | npm/pip harness verification failure rolls back that harness; hard failure or timeout restores reflink backup, restarts VM, increments `update_epoch`; without backup records failed and auto-blocks fingerprint |
| Manual rollback without backup | Fails with `no update backup available` |
| `network = "off"` update check | Records reason `network is off`, no guest entries/fingerprint, no helper contact |
| Update applied or rolled back | `update_epoch` advances; older snapshots skip on auto-resume and are refused on manual restore (`update epoch` change) |
| Rebuild/delete with update state | Rebuild removes backups, `updates.json`, `base-image.json`; delete always removes backups; directories at state-file paths are refused |
| Import target unsafe | Error; no symlink created |
| Log symlink | Listing skips it; resolving or reading refuses it |
| Terminal too small for attach bar | Refuse before raw mode; suggest `--no-bar` or resize |

---

## 11. Testing strategy

- Unit tests live next to the code in `#[cfg(test)] mod tests`.
- Cloud Hypervisor client tests use a local Unix socket server. No `/dev/kvm`.
- Console and relay tests use socket pairs with a session record whose pid is the
  test binary.
- Cloud-init tests open the generated FAT image and check its label and files.
- Lifecycle tests assert preflight order and cleanup using missing binaries.
- Registry, workspace, membership and snapshot tests cover uniqueness, nesting,
  clone and worktree rules, deterministic ordering, fingerprint sensitivity
  (`seed_version`, `network_mode`, SSH identity) and mismatch handling.
- SSH tests check the exact argv, key permissions, readiness and exit-status
  propagation.
- Image tests cover checksum success and mismatch, no-overwrite, the unverified
  opt-in and temporary cleanup. No network.
- UI tests render with ratatui's `TestBackend` and assert text and hit rectangles.
- CI (`.github/workflows/rust.yml`, on push and PR) installs `mold`, enables
  `sccache` (`mozilla-actions/sccache-action`, `SCCACHE_GHA_ENABLED=true`) and a
  workspace Cargo cache (`Swatinem/rust-cache`), sets `CARGO_INCREMENTAL=0`, and
  runs `cargo fmt --all --check`,
  `cargo clippy --workspace --all-targets -- -D warnings` and
  `cargo test --workspace --verbose` on Rust `1.99.1`, then
  `cargo build --release --workspace --locked`. A tag additionally uploads the
  binary to a GitHub release.

Only the weekly image job downloads from upstream. Normal CI must stay offline
and reproducible.

### Workspace and build tooling

- The repository is a Cargo virtual workspace: the root `Cargo.toml` declares
  `members = ["crates/*"]` and excludes `vendor/tirith-core` (which is wired in
  through `[patch.crates-io]`). The 17 crates live under `crates/`; the `hegn`
  package in `crates/hegn/` still produces the binary at `target/release/hegn`.
  Workspace dependencies, shared package metadata and the release profile live
  in the root manifest.
- `.cargo/config.toml` sets `rustc-wrapper = "sccache"` globally and links Linux
  GNU targets with `mold`. The mold flags are target-specific so the MUSL release
  build is unaffected. Building locally therefore requires `sccache` and `mold`
  on `PATH` (Arch: `pacman -S sccache mold`; Debian/Ubuntu:
  `apt install sccache mold`).
- It also defines aliases: `cargo check-all` (`check --workspace --all-targets`),
  `cargo test-all` (`test --workspace`), `cargo clippy-all`
  (`clippy --workspace --all-targets -- -D warnings`), and targeted checks
  `cargo check-tui-ui`, `check-tui-app`, `check-vm`, `check-cli`
  (`cargo check -p hegn-tui-ui`, `-p hegn-tui-app`, `-p hegn-vm`,
  `-p hegn-cli`). Prefer targeted `cargo check -p <crate>` while iterating; core
  crates such as `hegn-config` and `hegn-shared` still rebuild most downstream
  crates. Run the binary with `cargo run -p hegn -- <args>`.
- The AppImage release workflow (`.github/workflows/release.yml`) also enables
  `sccache` for its MUSL build. `scripts/coverage.sh` sets `SCCACHE_DISABLE=1`,
  runs every workspace test binary and merges the profiles.

---

## 12. Contributor workflow

- Run `cargo fmt --all`, then `cargo clippy --workspace --all-targets -- -D warnings`
  and `cargo test --workspace` before pushing (or the `check-all`, `test-all`
  and `clippy-all` aliases). The repository's `AGENTS.md` has the full rules.
- Config fields change in three places: the struct, validation, and
  [`configuration.md`](configuration.md). Behaviour changes update
  [`../README.md`](../README.md) and the relevant `docs/` page.
- For operator procedures (first install, recovering from SSH failures, pruning
  logs and snapshots, auditing image pins) use [`getting-started.md`](getting-started.md)
  and [`troubleshooting.md`](troubleshooting.md). They are not repeated here.

---

## 13. Decisions and trade-offs

Each decision is short. Superseded decisions are kept with their consequences so
the history stays readable.

### ADR-001: No hegn-owned guest image

- **Decision:** use upstream Cloud Hypervisor artifacts, pinned by URL and
  SHA-256 and refreshed weekly through a reviewed PR.
- **Why:** no rootfs build, signing or large release artifact to maintain.
- **Consequence:** harness packages are installed inside the guest on first boot
  by the NoCloud provisioner, and re-applied each boot from the per-VM profile
  copy. A custom rootfs stays an explicit opt-in via `rootfs_image`.

### ADR-002: Import by symlink, never copy

- **Decision:** `project import` creates a symlink under `projects_root`.
- **Why:** copying duplicates secrets and diverges; moving user data is worse.
  virtiofsd canonicalizes the target, so the export is still exactly one
  directory.
- **Consequence:** the project depends on its original path. Broken links are
  ignored by discovery.

### ADR-003: Default projects root `~/Projects/hegn`

- **Decision:** new installs put projects under `~/Projects/hegn`.
- **Why:** keeps hegn projects apart from unrelated directories.
- **Consequence:** an existing `config.toml` keeps its configured root. Users who
  want the new default must change `projects_root`.

### ADR-004: Persistent log via a detached relay

- **Decision:** a detached `__console-relay` process is the only client of the
  VMM serial socket. It appends to `logs/session-*.log`. Attach clients connect to
  a second socket.
- **Why:** the serial socket accepts one client. The relay keeps the log complete
  while detached and replays its tail to the next attach.
- **Consequence:** one small process per VM with no project access and no network,
  only its two sockets and the log.

### ADR-005: Attach bar is an overlay, not a terminal emulator

- **Decision:** reserve one row with DECSTBM and paint a status line on the serial
  path.
- **Why:** a VT emulator and a resize protocol are disproportionate, and the
  serial console cannot pass window-size changes to the guest.
- **Consequence:** full-screen guests lose one row (use `--no-bar`). SSH attach
  does not use the bar; it gets a real PTY.

### ADR-006: Multiple projects per VM

- **Decision:** a VM hosts many projects. Each is exported by its own sandboxed
  `virtiofsd` at `/projects/<slug>`. One member is `primary`. Membership changes
  need a restart.
- **Why:** toolchains and harness installs are costly to duplicate. Multiplicity
  must not come from exporting a parent: one wide export would expose every
  sibling and lose per-project read-only.
- **Consequence:** N daemons per VM, bounded by `max_projects_per_vm`. Snapshots
  must re-spawn all recorded daemons. Guardrails treat every member as a workspace
  root. Projects in one VM share a guest user and can read each other. The VM is
  the trust boundary. Design record: [`design/multi-project-vms.md`](design/multi-project-vms.md).

### ADR-007: Project-first membership in private state

- **Decision:** the project is the primary object. The project → VM assignment,
  read-only flag and clone lineage live in a private registry under `state_dir`.
  A repo-local `hegn.toml` holds presentation preferences only (`launch`,
  `integration`, `auto_start`).
- **Why:** the registry decides what is exported and whether it is writable. An
  agent that can write inside a project must not be able to widen its own export.
- **Consequence:** the TUI picker stays home and shows a VM badge. `hegn vm` and
  `hegn project assign` are the control surface. The registry needs atomic writes
  and locking.

### ADR-008: Clones by default, worktrees opt-in

- **Decision:** parallel workspaces default to self-contained `git clone` members.
  A nested worktree is an explicit `--mode worktree` and must sit inside its
  parent's exported tree.
- **Why:** a worktree's `.git` points outside the exported directory, and exporting
  the main repository would let one agent change another's refs and hooks.
- **Consequence:** clones cost a checkout and an object store, but no rootfs or
  tool install. Worktrees share mutable git state, and hegn never deletes one
  implicitly.

### ADR-009: Hard cut to v2

- **Decision:** v2 reads `vms_dir` and the private registry. Legacy
  `instances_dir` entries and v1 snapshots are ignored, reported by doctor and
  never deleted.
- **Why:** the one-project-per-VM fields have no faithful equivalent without a
  migration policy for clones, snapshots and live sessions. Keeping two execution
  paths would double the lifecycle and security surface.
- **Consequence:** upgrading means recreating VMs. Global config still accepts
  `instances_dir`, `sandboxes_dir`, `shared_tag` and `guest_mount` as deprecated
  aliases with warnings, so startup does not fail.

### ADR-010: Snapshot boot fingerprint

- **Decision:** every snapshot stores the VM name, the ordered membership and a
  `boot_fingerprint` over everything that shapes the VMM device tree. Automatic
  resume skips a mismatch. Manual restore refuses it.
- **Why:** a restore reuses the embedded device tree. A share added after the
  snapshot would otherwise be silently missing, or a removed one still exported.
- **Consequence:** changing membership, resources or network mode makes older
  snapshots non-resumable. Legacy snapshots are listed as non-restorable.

### ADR-011: SSH over the control TAP instead of a vsock broker

- **Decision:** `hegn attach` uses OpenSSH to the guest's sshd on the control TAP
  (`10.214.0.<4i+2>`). The serial console stays the boot, provisioning and
  recovery channel, selected with `--serial`.
- **Why:** SSH gives each session a real PTY with resize, so several sessions can
  run in parallel. A vsock broker would need a guest agent, a protocol, PTY
  allocation and its own security review. The control TAP keeps the no-egress
  guarantee.
- **Consequence:** the host needs `ssh` and `ssh-keygen`. Each VM has its own key
  and `known_hosts`. Existing VMs need `hegn vm apply` before SSH attach, and
  snapshots from before seed version 16 or the v3 domain cold boot. SSH bypasses
  `tirith-core`, exactly like serial input.

---

## 14. Known limitations and future work

- **Guest health and mounts (defect).** The guest writes
  `hegn-health v3 … mounts=<ok>/<total>`, but the doctor parser reads only the v2
  `mount=` key. A missing project mount therefore reads as `unknown` and does not
  make the guest health check fail. Fix the parser (or the emitted key) to
  restore this check.
- **External SSH sessions only.** There is no hegn-side multiplexer, tab bar, VT
  emulator or SSH status bar. The embedded TUI terminal shows the serial console.
  Guest `tmux` keeps a session alive across disconnects.
- **Membership changes need a restart.** There is no virtio-fs hot-plug.
- **No guest manifest reconciler.** Tool changes after first boot are manual in
  the guest, or need `hegn vm rebuild`.
- **Reflink requirement.** Default pre-update backups need a reflink-capable
  filesystem; there is no full-copy fallback, so ext4 users must opt out with
  `backup = "none"` or move `vms_dir` to btrfs/XFS.
- **Update helper upgrade.** Existing running VMs have the old seed and no
  current helper; they need a restart or `hegn vm apply <vm>` once after
  upgrading hegn. Status/check reports the missing/stale helper.
- **No auto-boot for updates.** Stopped VMs are reported from stored state only;
  automatic checks and security updates run only in running VMs.
- **Update limits.** Major harness upgrades are never automatic; `prime-agent`
  is manual-only; custom toolchains without `update` commands are not updated
  (and custom configs with `update` have only a generic availability check, not
  a version comparison). Host tool updates are report-only from local package
  metadata.
- **Worktrees share mutable git state** with their parent. This is documented and
  opt-in.
- **N daemons cost N processes.** `max_projects_per_vm` bounds it.
- **No per-project snapshots.** A snapshot covers the VM and every member.
- **No isolation between projects in one VM.** Use separate VMs for a hard
  boundary.
- **Network guard is an allow-list.** It does not inspect TLS or filter DNS
  answers. A resolver proxy and optional CONNECT proxy are future work.
- **Attach input bypasses `tirith-core` by design.** It is labelled. A guarded
  raw proxy would need a full terminal emulator.
- **Logs are not truncated while the relay owns them.** Retention is by count and
  explicit `logs prune`.
- **Snapshot restore stops the current VM.** There is no live migration.
- **Snapshots embed absolute paths** (rootfs, serial, virtio-fs sockets). Restore
  assumes the same `state_dir` and `snapshots_dir` and fails closed otherwise.
- **Writable shared rootfs.** Guest changes persist and are shared by every project
  in that VM. Use a per-VM `rootfs_image` when projects need different toolchains.
- **Shell packages need first-boot network.** `zsh` and `fish` are installed by
  apt during provisioning, so `network = "guarded"` with working DNS is required
  until provisioning completes; `network = "off"` cannot install them.
- **Shell dotfile upload needs SSH.** On a serial attach with unreachable SSH,
  hegn warns and continues serial without uploading; retry once SSH works or run
  `hegn shell sync <vm>`.
- **CI image refresh opens a PR.** It does not auto-merge.

---

## 15. Repository map

```text
Cargo.toml            virtual workspace: crates/* members, workspace deps, patch, profiles
.cargo/config.toml    sccache wrapper, mold linker (GNU targets), cargo aliases
crates/
  hegn/               thin binary (main.rs; dispatches hidden __console-relay, __autosnapshot,
                      __idlewatch, __updatewatch and __shutdown-checkpoint)
                      plus a facade library (lib.rs) re-exporting the domain crates
  hegn-shared/        lightweight fs, process, path, text and numeric helpers (std, dirs, libc)
  hegn-config/        schema, defaults, env, validate, presets (toolchains), deprecated keys,
                      launch schema (launch.rs), updates.rs (update policy), pins.rs (current
                      pins + PIN_HISTORY), constants.rs, types.rs (Shell, Option<Harness>,
                      harness_serde), shell_dir in paths/validate
                      vm/ vm.toml model and store (harness Option, shell, optional [updates])
  hegn-security/      tirith-core integration, workspace guardrails, shell scanner
  hegn-project/       create, import, clone, discovery, scan, assign, delete, fork, resolve
                      registry.rs (private membership), workspace.rs (clone/worktree)
                      state/ recent and hidden-project persistence
  hegn-session/       logs/ store, tail, sanitize, prune
                      relay/ detached serial relay (server, args)
                      ssh/ per-VM identity, known_hosts, client argv, title, dotfile upload
                      shell.rs shell-neutral guest commands and upload wrapper
                      snapshot/ snapshot metadata store and model
                      attach_bar/ status bar and output gate
                      terminal/ ANSI-aware scrollback and key encoding
  hegn-agent/         launch/ named commands and integrations (tmux, herdr)
                      profile/ optional harness profiles, toolchain configs (incl. update),
                               bundle (env.sh, env.fish), skill sync, control dir
                      provision/ install plans, first-boot script, login shell setup,
                                 helpers.rs (shared apt), base_packages()
                      shell_dotfiles.rs host shell dotfiles, hash and per-VM state
                      update/ model, protocol, control (DirFd), plan, generated helper script
  hegn-network/       control and data TAP pools, addressing, firewall, marker,
                      privilege, script, service (boot unit)
  hegn-images/        asset status, download, verify; provenance.rs (base-image.json),
                      update.rs (pin planning/rewrite); rootfs/ sparse raw and qcow2 growth
  hegn-cloud-init/    NoCloud seed (SEED_VERSION 21, update helper + plan + shell binding),
                      user-data, fish snippets, netplan, network config
  hegn-vm/            manager/ lifecycle: start, stop, plan, args, session, membership,
                      snapshot, autosave, idle, repair, cleanup, paths, process,
                      update, update_state, backup, update_lock, update_worker
                      registry.rs VM listing and lookup, rebuild/delete cleanup
                      hypervisor/ Cloud Hypervisor REST client
                      virtiofs/ virtiofsd argv and process construction
                      console/ serial transport and attach
  hegn-diagnostics/   doctor/ host checks (incl. cached host tool updates), permissions,
                      setup plan; host_tools.rs read-only local inspection
                      benchmark/ measured host cost
  hegn-completions/   shell detection, install paths and completion install helpers
  hegn-tui-app/       app/ state machine, keys, mouse, modals, effects handlers, updates.rs
                      form/ settings editor model (Updates page, VM overrides)
  hegn-tui-ui/        ratatui renderer (screens, modals, widgets)
  hegn-tui/           terminal loop; effects.rs, messages.rs, jobs.rs, launch.rs, terminal.rs
  hegn-cli/           clap surface (args.rs), commands/ (update.rs, image.rs), output,
                      completion script generation
scripts/
  update_vm_images.py   refresh upstream pins (used by CI)
.github/workflows/
  rust.yml              fmt, clippy, tests, release build; tag uploads binary
  vm-images.yml         weekly pin refresh PR
  release.yml           tagged AppImage release
  aur-publish.yml       tagged AUR publish
  aur-publish-git.yml   daily AUR publish of the git package
vendor/
  tirith-core/          vendored tirith-core
docs/
  architecture.md       this document
  design/multi-project-vms.md   multi-project design record
  projects-and-vms.md, migration-v2.md, resources.md, llm-setup.md, …
```
