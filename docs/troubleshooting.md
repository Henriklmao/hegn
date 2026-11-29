# Troubleshooting

Start with `hegn doctor`. It checks the host and tells you what is missing. Most
problems are solved by `hegn doctor --fix`.

- [A VM does not start](#a-vm-does-not-start)
- [Permission denied after a sudo run](#permission-denied-after-a-sudo-run)
- [A project is not mounted](#a-project-is-not-mounted)
- [SSH cannot connect](#ssh-cannot-connect)
- [Landlock is not active](#landlock-is-not-active)
- [The guest has no network](#the-guest-has-no-network)
- [Legacy v1 checks](#legacy-v1-checks)
- [Where to find logs](#where-to-find-logs)

---

## A VM does not start

1. Run `hegn doctor` and fix what it reports.
2. Read the start log:

   ```bash
   cat ~/.local/share/hegn/vms/<vm>/run/hegn.log
   ```

3. Check the VMM log and the relay log. See
   [Start diagnostics](sessions-and-logs.md#start-diagnostics).

The TUI doctor opens automatically after a start failure. That way the other host
checks and the image state are visible too.

Common membership errors:

| Message | Fix |
| --- | --- |
| `VM '<vm>' has no projects` | `hegn project assign <project> --vm <vm>` |
| `member directory ... missing` | Restore the directory or `hegn project unassign <project>`. A read-only `hegn attach --vm <vm>` to a running VM does not fail on a gone member: it prints `hegn: skipping member '<name>': host path <path> is gone` and enters the primary or the first present member. |
| `duplicate project path` / `nested inside` | Assign only one of the overlapping projects |
| `already exported by running VM` | Stop the other VM first |
| `above max_projects_per_vm` | Unassign projects or raise the limit (hard ceiling 32) |
| `primary project ... is not an exported member` | `hegn vm primary <vm> <project>` |
| `network marker ... older` / `network setup` missing | `sudo hegn network setup --user "$USER" --persist` |
| guard missing after every reboot | The setup ran without `--persist`, so no boot unit exists. Run `sudo hegn network setup --user "$USER" --persist`; `hegn network status` shows whether the boot service is enabled. |
| `ssh`/`ssh-keygen` missing | Install the OpenSSH client |
| `session metadata ... unreadable or from an older hegn version` | Run `hegn vm start <vm>`, `hegn vm stop <vm>` or restore again. hegn archives the stale run files under `run/stale-<timestamp>/` automatically and continues; no manual directory removal is needed. |
| `failed to remove .../profile/bundle/files: Permission denied` | A root-run (for example `sudo hegn vm apply`) left a root-owned bundle directory. The next start replaces an empty leftover automatically; for a non-empty one the error prints the exact `sudo rm -rf` command. Root-run hegn hands the bundle back to `SUDO_UID`, and the next start rewrites root-owned `manifest`/`env.sh`/`local.json` in the user-owned directory. |
| `Permission denied (os error 13)` with no further context | A sudo run left root-owned files in the user's state. `hegn doctor --fix` audits and repairs them; an unreadable `network/hegnN.owner` or `vms/<vm>/seed-generation` now fails with a hint instead of a bare error. See [Permission denied after a sudo run](#permission-denied-after-a-sudo-run). |

If you changed membership while the VM was running, run `hegn vm apply <vm>`.
That restarts the VM and kills running agents and SSH sessions.

The guard is intentionally volatile: TAPs, nftables rules and the `/run` marker
all disappear on reboot. Without the boot service, every reboot needs a manual
`hegn network setup`. Install the service once with `--persist` (see
[Networking](networking.md#one-time-setup)); `systemctl status
hegn-network.service` and `journalctl -u hegn-network.service` show whether the
last boot succeeded.

---

## Permission denied after a sudo run

`hegn` keeps its state in the user's XDG directories. A command that ran through
`sudo` (for example `sudo hegn network setup` or `sudo hegn doctor --fix`) can
still leave individual files owned by root. The next user run owns the parent
directory, so it can unlink a leftover file, but cannot read it first — the
result was often a bare `Permission denied (os error 13)`.

`hegn doctor` now reports this as the `permissions` check. Press `s` in the
doctor modal or run:

```bash
hegn doctor --fix
```

The repair widens a same-owner mode that is missing owner access. Root-owned
trees are handed to `SUDO_UID`/`SUDO_GID`; from an unprivileged run this prints
a short description and the `chown -R` command with the ownership operand
redacted, then asks pkexec (preferred
when installed) or sudo before running it.

Two hot spots fail with a targeted hint instead of a bare error. Never delete
these files: their content proves which slot or seed is current, and the doctor
hands them back without losing it:

| Leftover | Behaviour |
| --- | --- |
| `~/.local/state/hegn/network/hegnN.owner` | The start refuses with `unreadable owner file` and points at `hegn doctor --fix`. Deleting it could let two guests share one TAP, so hegn never unlinks it. |
| `~/.local/share/hegn/vms/<vm>/seed-generation` | The start refuses with `unreadable seed generation`; resetting the counter to `0` could repeat a cloud-init instance id, so hegn keeps the value and asks for the doctor. |

Everything else — snapshots, serial logs, the run directory, `vm.toml`,
`rootfs.qcow2`, profiles and the TAP marker — is covered by the doctor audit.
The audit never follows symlinks; foreign symlinks are left untouched. The
repair escalates `chown -R -h -P --preserve-root`, so a symlink planted inside a
guest-writable tree cannot redirect the root write.

If you prefer to fix it by hand, the `permissions` check names the first affected
paths. A broad repair that covers every hegn root is:

```bash
sudo chown -R -h -P --preserve-root "$(id -u):$(id -g)" -- \
  ~/.local/state/hegn ~/.local/share/hegn ~/.config/hegn
```

Run hegn as your normal user afterwards; only `hegn network setup` and its
`--fix` escalation need root. Check any custom `state_dir`, `vms_dir`,
`snapshots_dir` or `profiles_dir` in `config.toml` first: the doctor only touches
the roots configured there.

---

## A project is not mounted

A VM boots with the membership recorded at start. Assigning or unassigning a
project while it runs only changes the registry; attach prints a warning.

```bash
hegn vm projects <vm>
hegn vm apply <vm>
```

Inside the guest, check `/projects` and each member's mount. The mounts are kept
in one marked `/etc/fstab` block (`# >>> hegn mounts` … `# <<< hegn mounts`) and
recreated by `hegn-mounts.service` on every boot; a member that was detached
loses its row and its stale mount is unmounted. A failed `mkdir` or `mount` is no
longer silent: `/usr/local/sbin/hegn-mounts` prints a `hegn:` line on stderr with
the tag and target, finishes the remaining mounts, and exits non-zero. Search the
boot log for `hegn:` lines. If the latest `hegn-health` line reports
`mounts=<ok>/<total>` with `<ok>` below `<total>`, a share failed to mount.

A login shell prints `hegn: /projects/<slug> is not mounted; staying in $HOME`
when the primary mount is missing, and an SSH session prints
`hegn: /projects/<slug> is not available` before running your command from the
current directory. Both mean the mount is gone; the session stays usable, but
work happens outside the project until you fix the mount.

---

## SSH cannot connect

`hegn attach` defaults to SSH over the VM's control TAP. Check these in order:

| Message | Cause and fix |
| --- | --- |
| `SSH ... Connection refused` | The VM predates SSH support, sshd is not ready, or the control TAP is missing. Wait for boot, or run `hegn vm apply <vm>` and start the VM again; `apply` now waits for cloud-init, SSH readiness and the harness provisioner, and the VM stays running on failure. |
| `Permission denied (publickey)` | The seed does not authorize the current key for `ssh_user`. `hegn vm apply <vm>` regenerates the seed; `hegn vm rebuild <vm>` also creates a new client key. |
| `Host key verification failed` | The guest host key changed. The per-VM `known_hosts` is never overwritten silently. `hegn vm apply <vm>` clears it, waits for cloud-init's host-key rotation, and clears it again after SSH is ready. |
| `Permission denied` on `ssh/known_hosts` | A root-run (for example `sudo hegn vm apply`) left a root-owned cache in the user-owned `ssh/` directory. The next start/apply unlinks and recreates it automatically; root-run hegn also hands new identity files back to `SUDO_UID`. |
| `missing guest_ip` / `missing ssh_user` | The session record predates this release. Use `hegn attach --vm <vm> --serial` until `hegn vm apply <vm>` has refreshed it. |
| `ssh: command not found` | Install the host OpenSSH client; `hegn doctor` checks `ssh` and `ssh-keygen`. |
| SSH fails but the data network works | Check `hegn doctor` for marker version 3, control TAPs and control nftables rules; run `sudo hegn network setup --user "$USER" --persist` if needed. |

There is no automatic serial fallback. The recovery paths are explicit:

```bash
hegn attach --vm <vm> --serial     # boot / provisioning / recovery console
hegn vm apply <vm>                 # regenerate seed, rotate host keys, restart
```

A host firewall should not block established SSH replies, because hegn accepts
them in its own control input rule. If in doubt, inspect
`sudo nft list table inet hegn`. More detail is in
[Networking](networking.md#ssh-cannot-connect).

---

## Landlock is not active

hegn always enables Cloud Hypervisor's Landlock sandbox. If the host kernel was
built without Landlock, or securityfs is not available, the VMM refuses to start.

Run `hegn doctor`. It reports the `landlock` check. Install a kernel with Landlock
enabled. There is no configuration switch to run without it.

---

## The guest has no network

Messages such as `Temporary failure in name resolution` usually come from a host
firewall that was set up after hegn's network. Run the network setup again:

```bash
sudo hegn network setup --user "$USER" --persist
```

The full explanation is in [Networking](networking.md#the-guest-has-no-network).

---

## Legacy v1 checks

`hegn doctor` has four optional legacy findings:

| Check | What it reports |
| --- | --- |
| `legacy instance dirs` | v1 instance directories that v2 ignores |
| `legacy snapshots` | snapshots without a boot fingerprint; not restorable |
| `legacy project keys` | `harness`, `packages` or `template` in a repo `hegn.toml` |
| `deprecated config keys` | `instances_dir`, `shared_tag`, `guest_mount` and old aliases |

These checks are marked `!` when they find something. They never make
`hegn doctor` fail and never delete anything. Read the remediation line, verify
the old state is unused, then remove it or rewrite the keys yourself. `hegn vm
list` shows only active v2 VMs; `hegn snapshot list` marks legacy entries as
`legacy`.

---

## Where to find logs

| What | Command or path |
| --- | --- |
| Lifecycle and start errors | `run/hegn.log` in the VM directory |
| Cloud Hypervisor (VMM) log | `run/cloud-hypervisor.log` |
| Console relay log | `run/console-relay.log` |
| SSH client errors | printed by `hegn attach`/`hegn open`; the VM's `run/hegn.log` has start context |
| Automatic checkpoint errors | `run/autosave.log` |
| Serial output of all sessions | `hegn logs list`, then `hegn logs show <name>` |
| Serial output for one VM | `hegn logs list --vm <vm>` |
| Guest provisioning | the serial console and the journal. Look for `hegn: preset ready`. |

The VM directory defaults to `~/.local/share/hegn/vms/<vm>/`. See
[Sessions, attach and logs](sessions-and-logs.md#session-logs).

Legacy v1 instance directories under `~/.local/share/hegn/instances` are not
used by v2. `hegn doctor` reports them. Their files are never deleted
automatically; remove them yourself after you no longer need the diagnostics.
