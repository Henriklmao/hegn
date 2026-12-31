# Projects, VMs and workspaces

hegn separates three concepts:

| Concept | Role | Multiplicity |
| --- | --- | --- |
| **Project** | A host directory you work in (primary navigation item in the TUI) | Many |
| **VM** | A named runtime & tool profile (optional harness, login shell, packages, CPU/RAM, rootfs, snapshots, SSH) | Many |
| **Workspace** | Concrete checkout exported to a VM (direct directory, clone, or git worktree) | One per member |

- A project belongs to **at most one VM**. A VM hosts **zero or more projects**.
- Each exported project gets its own sandboxed `virtiofsd` and guest mount (`/projects/<slug>`).
- **The VM is the trust boundary:** projects in the same VM share a rootfs, toolchain, guest user,
  and can read each other's files. Use separate VMs for hard isolation. See
  [Security](security.md#projects-in-one-vm-are-mutually-visible).

---

## Managing projects & VMs

In the TUI (`hegn`), everything starts from the **Dashboard** or the **VM screen** (`v`).

| Task | TUI | CLI |
| --- | --- | --- |
| New project | `c` (or `→`) → **New** tab | `hegn project create <name> --vm <vm>` (or `--solo`) |
| Link existing dir | `h` (or `←`) → **Link** tab | `hegn project import <path> --vm <vm>` (or `--solo`) |
| Clone git repo | `c` → **Clone** tab | `hegn project clone <url> --vm <vm>` |
| New VM | `n` (or `V`) | `hegn vm create <name> --harness opencode --shell zsh --profile rust` |
| Assign to VM | `a` on dashboard or VM screen | `hegn project assign <project> --vm <vm>` |
| Set primary member | `p` on VM screen | `hegn vm primary <vm> <project>` |
| Fork (clone/worktree) | `f` (or `M` on project screen) | `hegn project fork <parent> [--mode clone\|worktree]` |
| Detach from VM | `D` on dashboard, `d` on project/VM screen | `hegn project unassign <project>` |
| Apply changes to running VM | `A` | `hegn vm apply <vm>` |
| Stop VM | `S` | `hegn vm stop <vm>` |
| Delete project | `d` (choose keep/delete files) | `hegn project delete <project> --keep-files\|--delete-files` |
| Delete VM | `D` on VMs pane / VM screen | `hegn vm delete <vm> [--delete-files]` |

### Key rules

- **Creating vs booting:** Creating a VM writes `<vms_dir>/<vm>/vm.toml`; it cannot boot until at
  least one project is assigned.
- **First assignment:** Assigning the first project to an empty VM makes it `primary`
  automatically. In the TUI, that first assignment also applies/boots the VM right away.
- **Applying changes:** Assigning, detaching, changing `primary`, or editing `vm.toml` (including
  `harness` and `shell`) does not affect a running VM until you restart it (`A` or
  `hegn vm apply <vm>`). `apply` stops running agents and SSH sessions; an attach started during
  the restart waits for it and reuses the new boot instead of failing. Re-provisioning on the
  existing rootfs is idempotent.
- **Rebuilding rootfs:** Changing `harness`, `shell` or `extra_packages` does not rewrite an
  existing rootfs. Install tools manually in the guest or run `hegn vm rebuild <vm>` to reset from
  the base image. Rebuild removes the private rootfs and also deletes `<vm>/backups/`,
  `<vm>/updates.json`, `<vm>/base-image.json` and `<vm>/shell-dotfiles.json` so the new guest
  starts with a fresh update, provenance and shell-dotfile state (directories at those state paths
  are refused, never deleted).
- **Worktrees inherit VM:** A git worktree always shares its parent's VM and cannot be assigned,
  detached, or set as `primary` on its own.

A project's local `hegn.toml` only stores presentation preferences (`launch`, `integration`,
`auto_start`). Membership and read-only flags live in `~/.local/state/hegn/projects.toml` and cannot
be altered from inside a project.

---

## Linking (importing) existing repositories

Linking creates a symlink under `projects_root` (default `~/Projects/hegn`) and registers the
canonical target path. The original directory is never moved or copied.

For safety, hegn refuses to import or export:

- `/` or `$HOME`
- Anything already inside `projects_root` or an ancestor of `projects_root`
- Anything overlapping hegn's `state_dir`, `snapshots_dir`, `vms_dir`, `templates_dir`,
  `profiles_dir`, or config
- Non-plain directory names; existing picker entries are never overwritten

---

## Guest layout & boot checks

For exported member index `i`, the host uses:

```text
tag        = "hegn-prj-<i>"                         # configurable prefix
socket     = "<vms_dir>/<vm>/run/virtiofs-<i>.sock"
guest path = "/projects/<slug>"                     # sanitized name (<= 24 bytes; -2, -3 on collision)
```

Inside the guest:

```text
/projects/<primary>   -> host primary project (default working directory for SSH sessions)
/projects/<other>     -> other assigned projects (canonical-path sorted, stable device order)
/run/hegn/profile     -> always attached: private profile/skills plus the update control channel
```

The profile share is always exported, even for a VM with no profile files or skills, because
`/run/hegn/profile/control/` is the root-only control channel for guest updates. Inside the guest,
`/run/hegn-update/` holds the update helper's volatile lock/watchdog/replay
state (tmpfs, so freeze/thaw never blocks on the frozen root), `/var/lib/hegn/`
is the helper's installer workspace, and `/usr/local/sbin/hegn-update` plus
`hegn-update.service` are installed by cloud-init (`SEED_VERSION` 21).

- **Mount management:** Guest mounts live in one marked `/etc/fstab` block rewritten on every boot;
  every virtiofs row below the guest projects base is replaced by that block, and every existing
  virtiofs mount below the base is unmounted before the planned members are mounted afresh, so a
  stale tag or read-only flag cannot leave one project showing another project's files. Detached
  projects are unmounted. Failed mounts log `hegn:` lines and lower `mounts=<ok>/<total>` in
  `hegn-health`, which also checks the mounted tag.
- **Missing host directory:** `vm start` / `vm apply` refuse to boot if any member directory is
  missing, duplicated, nested (other than a worktree in its parent), over `max_projects_per_vm`, or
  already exported by another running VM. `hegn attach --vm <vm>` skips a vanished member with a
  warning and enters the primary or first present member.
- **Multiple sessions:** Starting any member boots the VM. SSH sessions run in parallel with their
  own guest PTY (`--serial` starts at `/` and is single-client).

---

## Parallel workspaces (forks)

Forking (`f` in TUI, `hegn project fork`) creates a parallel workspace in the same VM:

| Mode | Location | Git state | Separate virtiofsd? | Notes |
| --- | --- | --- | --- | --- |
| **Clone (default)** | `<vms_dir>/<vm>/workspaces/<name>` | Independent `.git`, refs, hooks | Yes | Requires at least one commit; uses `git clone --local` (hardlinks when possible). |
| **Worktree (opt-in)** | `<parent>/.hegn/worktrees/<name>` (or `--target`) | Shared `.git` with parent | No (rides parent share) | Instant, near-zero disk; parent cannot be read-only; no nested worktrees. |

> [!WARNING]
> Worktrees share refs, hooks, and objects with their parent repository. A destructive git command
> inside a worktree can affect the parent. Use clones when you want full git isolation.

---

## Read-only exports

Set a project read-only in the TUI with `P` → **Read-only export**, or via CLI:

```bash
hegn project assign ~/code/vendor --vm dev --read-only
```

Read-only is enforced both by `virtiofsd --readonly` and the guest `ro` mount option. A parent with
worktrees cannot be read-only. Remember: **read-only prevents writes, not reads** across members in
the same VM.

---

## Deleting projects & VMs

- **Deleting a project (`d` or `hegn project delete`):**
  - Regular project: choose whether to keep files (unregisters & hides from scans; `hegn project
    restore` unhides) or delete the directory.
  - Linked (imported) project: removes only the symlink in `projects_root`; the original directory is
    never touched.
  - Managed clone / worktree: removes the managed workspace (`--keep-files` is refused for clones;
    worktrees run `git worktree remove`).
  - Never deletes the VM or sibling projects. If the primary was deleted, the next member becomes
    primary on the next `apply`.
- **Deleting a VM (`D` or `hegn vm delete`):**
  - Stops the VM, unassigns ordinary projects in one step, and removes `vm.toml` plus clone/worktree
    registrations. Update backups under `<vms_dir>/<vm>/backups/` are always removed, even when the
    directory is kept for workspaces.
  - In the TUI, the second confirmation asks whether to also delete `<vms_dir>/<vm>/` (private
    rootfs and managed clone workspaces) or keep the files (`--delete-files` on CLI).

---

## On-disk layout

```text
<vms_dir>/<vm>/vm.toml                  VM profile (0600)
<vms_dir>/<vm>/run/                     sockets, pids, session, membership and update.lock
<vms_dir>/<vm>/rootfs.<rootfs_format>   private rootfs created on first start (.qcow2 or .raw)
<vms_dir>/<vm>/backups/                 pre-update reflink backups (0700 dir, 0600 files)
<vms_dir>/<vm>/updates.json             persisted update check/apply state and epoch (0600)
<vms_dir>/<vm>/base-image.json          base image provenance record (0600)
<vms_dir>/<vm>/profile/bundle/          always-attached profile bundle; control/ is 0700
<vms_dir>/<vm>/workspaces/<name>/       hegn-managed clone workspaces

<state_dir>/projects.toml               private project registry (0600)
<state_dir>/host-tools.json             cached read-only host tool report (0600)
<state_dir>/logs/                       persistent serial logs

<projects_root>/<name> -> <target>      linked project symlink
```

`vms_dir` defaults to `~/.local/share/hegn/vms` and `state_dir` defaults to `~/.local/state/hegn`.
On btrfs/XFS, per-VM rootfs copies use reflinks. Pre-update backups are named
`backups/rootfs-<timestamp>-<id>.<qcow2|raw>`, are pruned to the newest `backup_keep` after a
successful apply, and are removed by `hegn vm rebuild` and `hegn vm delete`. `updates.json` and `base-image.json` are
validated, symlink-safe reads; symlinked or malformed state is reported rather than followed.
