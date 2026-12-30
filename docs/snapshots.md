# Snapshots

A snapshot saves a running VM's complete **RAM, CPU, and device state** so you can resume where
you left off. Snapshots belong to a **VM** and cover all its exported projects.

- **Manual snapshots:** Created on demand (`n` in TUI). Never pruned automatically.
- **Automatic checkpoints:** Created periodically in the background (`autosave`) for fast resume
  after a stop or crash.

`hegn vm stop` checkpoints a running guest before terminating it, so the next start can resume
instead of cold-booting. Pass `--no-snapshot` for a plain stop (for example before deleting or
restarting the VM). A checkpoint that cannot be taken, such as when the VMM API is already gone,
is logged in `run/hegn.log` and never blocks the stop.

> [!IMPORTANT]
> Snapshots save **RAM and CPU state**, not the writable disk (`rootfs`). They speed up resuming
> an active session, but are **not** crash-consistent disk backups.

---

## Using snapshots

In the TUI, open a project or VM screen (`v`) and focus the **Snapshots** section (`2`):

| Action | TUI | CLI |
| --- | --- | --- |
| List snapshots | visible in **Snapshots** (`2`) | `hegn snapshot list [--vm <vm>]` |
| Create snapshot | `n` | `hegn snapshot create [name] --vm <vm>` |
| Restore snapshot | `Enter` → `y` | `hegn snapshot restore <name> [--vm <vm>]` |
| Show metadata | — | `hegn snapshot show <name>` |
| Delete snapshot | `d` → `y` | `hegn snapshot delete <name>` |

- `--vm` also accepts a project name or path belonging to that VM.
- Creating a snapshot briefly pauses Cloud Hypervisor while writing `config.json`, `state.json`, and
  `memory-ranges`, then resumes.
- Restoring runs in the background; the TUI console reconnects automatically when ready.
- Because Cloud Hypervisor stores absolute socket/rootfs/Landlock paths in snapshots, `state_dir`
  and `snapshots_dir` must stay at the same paths.

---

## Automatic resume

When `periodic_snapshots = true`, a detached worker (`run/autosave.pid`) checkpoints the running VM
every `snapshot_interval_secs` and keeps the newest `snapshot_keep` `autosave` snapshots per VM.

On VM start with `auto_resume = true`, hegn restores the newest `autosave` checkpoint whose **boot
fingerprint** matches. If none matches (or restore fails), hegn cold-boots and logs the reason in
`run/hegn.log`. Paused VMs are skipped by the autosave loop.

While a guest update is running, the host holds `run/update.lock`. The autosave worker skips a
checkpoint and logs `autosnapshot: skipped while an update is running` instead of snapshotting
mid-update.

---

## Idle suspend

A VM can opt into automatic suspension with `suspend_on_idle = true` (defaults and ranges live in
[Configuration](configuration.md)). A detached worker (`run/idle.pid`, stderr in `run/idle.log`)
probes every 30 seconds and counts the VM idle only while **all** of these hold:

- the VMM is alive and in the `running` state (paused and stopped guests never accumulate idle time),
- the host has no established SSH connection to the guest's control IP on port 22,
- the VMM's host CPU is at or below `idle_cpu_percent`.

After `idle_timeout_secs` of continuous idle the worker checkpoints the guest, stops it, and writes
`suspended.json` next to `vm.toml` with `reason = "idle"` and the checkpoint name. Any SSH
connection, a CPU reading above the threshold, a paused/stopped VMM, an unreadable `/proc` probe or
a missing guest IP resets the timer; uncertainty always counts as activity. The checkpoint and
marker let a later start or attach resume the guest instead of cold-booting. Idle workers skip
their action and reset the idle timer while `run/update.lock` is held, so a VM is never suspended
during an update or rollback.

## Checkpoint on host shutdown

`hegn doctor --fix` can install a **systemd user unit**
(`~/.config/systemd/user/hegn-checkpoint.service`) that checkpoints every running VM when the host
shuts down or reboots. systemd runs `hegn __shutdown-checkpoint` from the unit's `ExecStop`; the VM
itself still dies with the host.

- The hook is optional. `hegn doctor` reports it as `shutdown hook` and never fails the report when
  it is missing.
- systemd stops user units when the last user session ends. To keep the unit reachable while logged
  out, enable lingering once: `loginctl enable-linger "$USER"` (may require admin). Without linger,
  doctor still installs the unit and prints a warning; shutdowns during an active session are
  covered.
- `TimeoutStopSec=180` gives the checkpoint time to finish.
- A successful checkpoint also writes a `suspended.json` marker with reason `shutdown`, so
  `hegn attach` after the reboot restores the guest instead of failing with "no running VM". If the
  checkpoint no longer matches the current fingerprint, the guest cold-boots as usual.
- The checkpoint follows the normal [automatic resume](#automatic-resume) rules: only the newest
  checkpoint whose **boot fingerprint** matches is restored, and `snapshot_keep` may prune it. A
  reboot can therefore still cold-boot a VM after seed invalidation.
- Remove the hook with `hegn doctor --remove-shutdown-hook`, or manually with
  `systemctl --user disable --now hegn-checkpoint.service` and delete the unit file. Removing an
  active hook runs one checkpoint for every running VM, because `disable --now` stops the unit and
  its `ExecStop` fires.

---

## Suspend and resume on demand

`vm stop` is not the only way to free a VM's RAM. Two opt-in paths suspend a guest
and leave a `suspended.json` marker next to its `vm.toml`:

- **Idle suspend:** with `suspend_on_idle = true`, a VM that stays idle for
  `idle_timeout_secs` (and below `idle_cpu_percent` host CPU) is checkpointed and
  stopped. The marker records reason `idle`.
- **Quit with snapshot:** `quit_action = "suspend"` does the same when you quit
  the TUI. The marker records reason `quit`.
- **Host shutdown:** the optional systemd hook checkpoints running VMs and
  records reason `shutdown`.

The marker names the checkpoint and the suspend time. `hegn attach` (SSH or
`--serial`) reads it, prints one status line, and starts the VM through the
automatic-resume path; `hegn open` and `hegn vm start` resume it the same way.
With no selector, `attach` accepts the suspended VM when it is the only running
or suspended VM. `hegn vm list` and `hegn vm show` report the state as
`suspended`.

An ordinary stopped VM has no marker and `attach` still fails instead of booting
it. An explicit `hegn vm stop` also clears any stale marker, so a VM you stop
yourself is never restarted by `attach`. If the checkpoint no longer matches the
current config or membership, the restore is skipped and the VM cold-boots;
`hegn vm apply <vm>` is the explicit way to restart with new settings.

---

## Boot fingerprints & invalidation

Each snapshot hashes the exact VMM device tree under fingerprint domain `hegn-snapshot-boot-v3`:

- Ordered exported membership (name, canonical path, tag, guest mount, read-only, kind) and
  `primary` member *(worktrees ride their parent's share, so adding one does not invalidate)*
- `vcpus`, `memory_mib`, rootfs path and format
- `network_index`, `network_mode` (`off` vs `guarded`), profile-share presence
- `seed_version`, `seed_generation` (advanced by `hegn vm apply`), `ssh_user`, and client public
  key SHA-256
- `update_epoch` from `<vm>/updates.json`, but only when greater than `0` (see below)

The profile share is now always attached at `/run/hegn/profile` (the guest update helper needs its
`control/` channel even when no profile files are configured). This flips profile-share presence
for VMs that previously had no profile payload, invalidating their snapshots once after the
upgrade. Seed version `18` also changes every VM's seed identity so existing VMs install the
corrected mount helper on their next cold boot or `hegn vm apply`; old snapshots cold-boot once.

**What happens on mismatch:**

- **Automatic resume:** Skips the mismatched checkpoint, logs why, and cold-boots.
- **Manual restore:** Refuses with the exact changed fields and suggests `hegn vm apply`. There is
  no `--force` flag.

Assigning/unassigning projects, changing `primary`, editing vCPU/RAM/network mode/SSH user, or
running `hegn vm apply` invalidates prior snapshots. Take a fresh manual snapshot after `apply` if
needed.

### Update epoch

`updates.json` carries `update_epoch` (initially `0`). It is copied into the snapshot boot metadata
and hashed into the fingerprint only when it is greater than zero. That keeps epoch `0` snapshots
bit-identical to snapshots from before update support, so the epoch field itself does not
invalidate old snapshots; the one-time profile-share and seed-version change described above is
separate. After any update or rollback the epoch is greater than zero and older snapshots no
longer match.

Every real update apply attempt and every rollback advances the epoch: a successful apply, a guest
harness rollback, a host restore of the pre-update backup (or failure without a backup), and
`hegn update rollback <vm>`. Dry runs do not. Once the epoch changes, older snapshots no longer
match the current fingerprint: automatic resume skips them and cold-boots, and manual
`hegn snapshot restore` refuses with the changed field `update epoch <old> -> <new>`. The update
lock (`run/update.lock`) is held across apply and rollback — including a stop/restore/restart
rollback — so neither the idle worker nor autosave takes a checkpoint while an update is active.

### Legacy v1 & pre-SSH snapshots

- **v1 snapshots** (no fingerprint/owner) appear as `legacy` in `hegn snapshot list`. They are never
  restored or auto-pruned; delete them with `hegn snapshot delete <name>`.
- **Pre-SSH snapshots** (without the control NIC or older fingerprint domain) cannot be restored;
  the next start cold-boots and subsequent checkpoints use v3.

---

## Guest safeguards on restore

Restored guests avoid stale RNG state and frozen clocks via two mechanisms:

1. **`virtio-rng`:** Cloud Hypervisor attaches a host-backed `/dev/urandom` RNG device.
2. **`hegn-maintenance` daemon:** Every 15 seconds inside the guest, syncs guest clock from RTC
   (`hwclock --hctosys`) and mixes `/dev/hwrng` into `/dev/urandom` (works even with
   `network = "off"`, since the guarded network blocks NTP).

Custom images with `cloud_init = false` should provide an equivalent clock/entropy sync unit.

---

## Configuration

Configured per VM in `vm.toml` (seeded from global `config.toml` defaults on VM creation; editable
in TUI via `,` or `e`):

```toml
periodic_snapshots     = true
snapshot_interval_secs = 300   # 30–86400
snapshot_keep          = 2     # 1–32 autosaves per VM
auto_resume            = true
```

Budget roughly `snapshot_keep × memory_mib` of sparse disk per running VM for automatic checkpoints.
See [Resource usage](resources.md).
