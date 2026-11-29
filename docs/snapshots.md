# Snapshots

A snapshot saves the complete state of a running VM: RAM, CPU and devices. You
can restore it later and continue exactly where you stopped. hegn has two kinds
of snapshots:

- **manual snapshots** that you create on purpose,
- **automatic checkpoints** that hegn creates in the background and uses to resume
  quickly.

Snapshots belong to a **VM**, not to a project. A snapshot covers every exported
member of that VM.

- [Manual snapshots](#manual-snapshots)
- [Automatic resume](#automatic-resume)
- [Boot fingerprints](#boot-fingerprints)
- [Legacy snapshots](#legacy-snapshots)
- [Guest safeguards](#guest-safeguards)
- [What a snapshot does not cover](#what-a-snapshot-does-not-cover)
- [Configuration](#configuration)

---

## Manual snapshots

```bash
hegn snapshot list
hegn snapshot create before-refactor --vm dev
hegn snapshot restore before-refactor --vm dev
hegn snapshot delete before-refactor
hegn snapshot show before-refactor
```

`hegn snapshot create` requires `--vm <vm>`. The value can also be a project name
or path that resolves to its VM. Without it the command fails with
`snapshot create needs a VM: pass --vm <vm> (or a project assigned to a VM)`.

`hegn snapshot list` shows the owning VM and whether each snapshot is `v2` or
`legacy`. Without `--vm` it lists the snapshots of every VM.
`hegn snapshot restore` defaults to the VM recorded in the snapshot metadata. It
refuses legacy and ownerless snapshots. `delete` and `show` work without `--vm`;
with `--vm` they first check that the snapshot belongs to that VM.

The old `--instance` spelling is accepted as a hidden deprecated alias and
prints a warning. Use `--vm`.

`hegn snapshot create` pauses the VM. Cloud Hypervisor writes `config.json`,
`state.json` and `memory-ranges` into a private directory. Then the VM resumes.

Cloud Hypervisor stores device paths in the snapshot: the rootfs, the serial and
virtio-fs sockets, the network devices and the Landlock rules, including the
sysfs rule for each TAP. Restore therefore needs the same `state_dir` and
`snapshots_dir`. If those paths have moved, the restore fails safely instead of
starting an inconsistent VM.

---

## Automatic resume

While a VM runs, a detached worker process (`run/autosave.pid`):

1. pauses the VM every `snapshot_interval_secs`,
2. writes a checkpoint tagged `autosave`,
3. keeps only the newest `snapshot_keep` checkpoints per VM.

When you start the VM again, hegn restores the newest automatic checkpoint whose
boot fingerprint matches. If none matches, or the restore fails, hegn cold boots
and writes the reason to `run/hegn.log`. A normal stop or a crash therefore costs
seconds instead of a full boot.

- Manual snapshots are never loaded automatically and never pruned.
- Legacy snapshots are never selected for automatic resume.
- A paused VM is not resumed just to take an automatic checkpoint.

---

## Boot fingerprints

A snapshot records:

```text
vm: "dev"
boot_fingerprint: "sha256:..."
membership: [ { name, path, tag, guest_path, read_only, kind } ... ]
```

`membership` lists the members that were actually exported. Worktrees are not
listed: they ride their parent's share and do not change the device tree, so
adding a worktree does not invalidate a snapshot.

`boot_fingerprint` hashes everything that changes the VMM device tree:

- ordered membership (name, canonical path, tag, guest mount, read-only, kind),
- `vcpus`, `memory_mib`, rootfs path and format,
- `network_index`, profile-share presence,
- `seed_version`, `network_mode` (control-only vs control+data) and
  `seed_generation` (advanced by `hegn vm apply`),
- `ssh_user` and a SHA-256 hash of the VM's client public key, because the
  seed authorizes exactly that account and key,
- the `primary` member that sets the default attach directory.

The fingerprint domain is `hegn-snapshot-boot-v3`. The `network_mode` input is
what distinguishes `network = "off"` (control TAP only) from `guarded`
(control + data TAP).

Semantics:

- **Automatic resume:** a checkpoint whose fingerprint or fingerprint domain
  differs is skipped with a logged reason, and the VM cold boots. This includes
  a different `seed_version`, `network_mode`, `ssh_user` or client public key.
  hegn never restores a VM whose
  embedded mounts no longer exist or whose device tree predates the control NIC.
- **Manual restore:** a fingerprint mismatch is refused with a message naming the
  changed fields and suggesting `hegn vm apply`. A snapshot from an older
  domain, or one without the control NIC, is refused as well. There is no
  `--force` option. A restored VM cannot be reconciled with shares or a network
  mode that changed after the snapshot was taken.
- **Restore flow:** hegn reserves the control TAP and, when recorded, the data
  TAP; checks both TAP MACs against the snapshot; re-spawns one `virtiofsd` per
  recorded member on the same indexed sockets; regenerates the seed from the
  recorded membership and network mode; restores the VMM with the Landlock rules
  for both TAPs; and rewrites the session record.

Assigning or unassigning a project, changing the primary, changing VM resources,
the seed version, the network mode or the SSH identity (account or client
public key) therefore makes older snapshots non-resumable. Take a new snapshot
after `hegn vm apply` if you need a restorable checkpoint of the new layout.

Snapshots written before the SSH/control-TAP release use an older fingerprint
domain and are invalidated once. The next start cold boots, then new automatic
checkpoints use the v3 domain. A restore needs the current network setup marker
(version 3) because the control TAP is part of the restored device tree.

---

## Legacy snapshots

Snapshots written by hegn v1 have no fingerprint and no membership list. They
still appear in `hegn snapshot list`, marked `legacy`, with the label
`legacy v1 snapshot (no boot fingerprint; not restorable)`.

hegn never restores them and never deletes them automatically. Delete one
explicitly with `hegn snapshot delete <name>` if you no longer need the files.

---

## Guest safeguards

A restored VM would normally carry old state into the new session. Two safeguards
prevent that:

- **Random numbers.** Cloud Hypervisor gets a `virtio-rng` device backed by the
  host's `/dev/urandom`. A restored VM therefore does not replay the random
  generator state that was saved in the snapshot.
- **Clock and entropy daemon.** The guest runs `hegn-maintenance`. Every 15
  seconds it reads the host time from the guest RTC (`hwclock --hctosys`) and mixes
  fresh bytes from `/dev/hwrng` into `/dev/urandom`. This works with
  `network = "off"` and with the guarded network, which does not allow NTP.

Images that are booted with `cloud_init = false` must provide an equivalent guest
unit. The host-backed random number device still applies.

---

## What a snapshot does not cover

Automatic checkpoints restore the guest's RAM and CPU state. They do **not**
restore the writable rootfs. They make resuming fast, but they are not a
crash-consistent backup of the disk.

Stop the VM cleanly before you upgrade the kernel or do anything that must
survive a rollback. A snapshot also does not capture host-side project files:
those are the same directories the VM exported before and after the restore.

---

## Configuration

These are VM settings in `vm.toml`. Global defaults in `config.toml` seed them
when a VM is created:

```toml
periodic_snapshots      = true
snapshot_interval_secs  = 300  # 30–86400
snapshot_keep           = 2    # 1–32 per VM
auto_resume             = true
```

With the defaults, each running VM keeps two checkpoints. Budget about twice the
guest RAM per running VM for them. See [Resource usage](resources.md) for the
numbers.
