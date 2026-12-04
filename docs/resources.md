# Resource usage

What hegn costs on the host: RAM, disk, CPU and start-up time. Exact numbers
depend on your hardware, guest size and projects, so measure them with
`hegn benchmark` (see [Measure](#measure)).

## Quick sizing

| Resource | Cost |
| --- | --- |
| RAM per running VM | `memory_mib` (default 2048) plus one `virtiofsd` per exported project, a small console relay, and VMM overhead |
| RAM for the TUI | extra while the TUI is open |
| Disk, shared | pinned base images: the rootfs is about 2.2 GiB, plus the kernel |
| Disk, per VM | one private rootfs copy, sparse; snapshots; session logs |
| Disk, per snapshot | about `memory_mib`, because it stores guest RAM (not disk) |

Guest RAM is mapped up front, but host RAM is used only as the guest touches
pages. An idle guest uses much less than its configured memory; a guest running
a full build approaches it.

Each extra project in a VM adds one `virtiofsd`, not another guest or rootfs.
Several VMs can run at the same time, and their costs add up.

## Processes

| Process | Role | Count |
| --- | --- | --- |
| `hegn` (TUI or CLI) | state machine, rendering, VMM control | one; CLI runs are short-lived |
| `hegn __console-relay` | keeps the serial session log | one per running VM |
| `cloud-hypervisor` (or `cloud-hypervisor-static`) | the VMM and all guest RAM | one per running VM |
| `virtiofsd` | shares one project directory into the guest | one per exported project |
| `virtiofsd` (profile share) | shares the VM's copied harness config and skills | one more, when the VM has a profile share |
| `ssh` | interactive session or `--command` | one per session |

`virtiofsd` runs sandboxed (`--sandbox=namespace`) with `--cache=never`.

## CPU

- **Compute** runs at near-native speed under KVM.
- **Idle** VMs use very little CPU.
- **Many small files** are slower than on the host, because every file operation
  is a round trip through virtio-fs (`git status` on a large tree, `npm install`,
  `node_modules`). Large sequential I/O is close to native.
- **Command checks** (`tirith-core`) run on the host once per submitted command.

## Start and stop

- `hegn vm start` waits for the VMM to come up, then starts the console relay.
- The first boot runs cloud-init, which takes longer than later boots.
  `hegn attach` waits until the guest accepts SSH.
- `hegn vm stop` signals the VMM and waits briefly before killing it. The guest
  is not shut down cleanly, so unsaved writes in the guest page cache can be
  lost. Finish or sync work before stopping.
- `hegn vm apply` restarts the VM and stops running agents.
- `hegn snapshot create` pauses the VM, saves RAM and device state, and resumes.
  Snapshots do **not** include disk contents.

## Disk

| Item | Size and notes |
| --- | --- |
| Base images | about 2.2 GiB rootfs plus the kernel, in `~/.local/share/hegn/images/`, shared by all VMs |
| VM rootfs | sparse copy per VM, grown to at least 16 GiB virtual and never beyond `max_rootfs_gib` (default 64). Only written blocks use host space |
| Snapshot | about `memory_mib`; sparse where the guest never touched memory. Keeps the newest `snapshot_keep` per VM (default 2) when automatic |
| Session logs | line-based, small for most sessions; verbose builds can be much larger. Keeps the newest 50 by default |
| Project | 0 extra; projects are shared into the guest, not copied |
| Clone workspace | one checkout, under `<vms_dir>/<vm>/workspaces/` |

Keep several GiB free for the images, a VM rootfs and snapshots. The
[installation guide](installation.md) lists the minimum.

Rootfs changes (packages, dotfiles, leftovers) persist in that VM and are shared
by its projects. They are not shared with other VMs.

## Measure

`hegn benchmark` measures the cost of a VM you are running or boot one for the
measurement:

```bash
hegn benchmark               # running VM; offers to boot one when none is running
hegn benchmark my-project    # boot (or reuse) that project's VM and measure it
hegn benchmark --clean       # throwaway project and VM; removed afterwards
hegn benchmark --json        # machine-readable output
```

| Flag | Effect |
| --- | --- |
| `--clean` | creates `hegn-benchmark-<timestamp>` under `projects_root`, boots a one-member VM, measures it, stops it, and deletes the project |
| `--json` | prints JSON and never prompts |

The report lists each hegn process with its RSS and virtual memory, disk usage
for images, snapshots, VMs and logs, and the configured guest size. Processes
that are not running and stale session data are shown in notes rather than
failing the command.

Without a running VM and without arguments, an interactive terminal is asked
whether to create a temporary project. Scripts and agents never get the prompt.

For deeper checks, use the sources the report reads:

```bash
hegn vm list --json
hegn vm show <vm> --json
hegn images status
hegn logs list
free -m
df -h ~/.local/share/hegn
```

## Reduce the footprint

- Lower `memory_mib` (minimum 128) and `vcpus` in the VM's `vm.toml`
  (`hegn vm config <vm>`). A shell-only VM does not need the default 2 GiB.
- Keep the TUI closed for long unattended runs.
- Put projects that share a toolchain in one VM instead of starting several VMs.
- Delete snapshots you no longer need: `hegn snapshot list`, then
  `hegn snapshot delete <name>`.
- Prune logs: `hegn logs prune --keep 20`.
- Reset a VM's rootfs: `hegn vm rebuild <vm>`. This discards guest changes.
- Delete a VM you no longer need:
  `hegn vm delete <vm> --yes --delete-files`. Unassign any project you want to
  keep first (see [projects-and-vms.md](projects-and-vms.md)).
