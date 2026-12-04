# Troubleshooting

Start with **Doctor**: press `!` in the TUI (then `s` → `y` to auto-fix) or run `hegn doctor` /
`hegn doctor --fix` from the CLI.

---

## A VM does not start

1. Run `hegn doctor` (the TUI opens Doctor automatically on start failure).
2. Read the VM logs in `~/.local/share/hegn/vms/<vm>/run/`:
   - `hegn.log` (lifecycle & start errors)
   - `cloud-hypervisor.log` (VMM errors)
   - `console-relay.log` (serial relay errors)
   - `autosave.log` (checkpoint worker errors)
3. Check guest boot output: `hegn logs show <name>` (or `hegn logs list --vm <vm>`).

### Common start errors

| Error / symptom | Fix |
| --- | --- |
| `VM '<vm>' has no projects` | Assign one: `a` in TUI or `hegn project assign <project> --vm <vm>` |
| `member directory ... missing` | Restore the directory or unassign it (`D` / `hegn project unassign`) |
| `duplicate project path` / `nested inside` | Keep only one of the overlapping projects assigned |
| `already exported by running VM` | Stop the other VM (`S` / `hegn vm stop`) |
| `above max_projects_per_vm` | Unassign projects or raise the limit (max 32) |
| `primary project ... is not an exported member` | Set primary (`p` on VM screen or `hegn vm primary <vm> <project>`) |
| Network marker missing/outdated (or missing after reboot) | Run `hegn doctor --fix` or `sudo hegn network setup --user "$USER" --persist` |
| `ssh` / `ssh-keygen` missing | Install the OpenSSH client |
| Stale `session.json` metadata | Re-run start/stop/restore; hegn archives stale files to `run/stale-<ts>/` automatically |
| Root-owned `profile/bundle/files` | Next start replaces empty dirs automatically; non-empty prints the exact `sudo rm -rf` path |

---

## A VM cold-boots after a host reboot

A reboot stops every VM. To checkpoint running VMs during shutdown, install the systemd user unit:

1. Run `hegn doctor --fix` (or `!` → `s` → `y` in the TUI).
2. Enable lingering so the user manager still exists while you are logged out:
   `loginctl enable-linger "$USER"` (may require admin).
3. Confirm the `shutdown hook` line in `hegn doctor`; it should say the unit is installed.

A cold boot can still be expected: automatic resume only restores the newest checkpoint whose
**boot fingerprint** matches, and `snapshot_keep` may have pruned the right one. Seed invalidation
(project membership, `hegn vm apply`, network mode, SSH user, …) also forces a cold boot. See
[Snapshots](snapshots.md#checkpoint-on-host-shutdown).

## Attach after a host reboot

After a host reboot the network marker and TAP slice are gone, so a restore can
fail even though the VM itself is healthy. Run `hegn doctor --fix` (or re-run
`sudo hegn network setup --user "$USER" --persist`) before retrying.

If the VM was checkpointed on host shutdown, suspended by idle-suspend, or
suspended by quit-with-snapshot, `hegn attach` restores it from the checkpoint
named in `suspended.json` (reasons `shutdown`, `idle` and `quit`). If that
checkpoint no longer matches the current config or project membership, the guest
cold-boots; run `hegn vm apply <vm>` after membership changes to make the next
resume explicit. A VM stopped without a marker is not started by `attach`; use
`hegn vm start <vm>`.

---

## Permission denied after a `sudo` run

Running `hegn` under `sudo` can leave root-owned files inside `~/.local/state/hegn`,
`~/.local/share/hegn`, or `~/.config/hegn`.

- **Recommended fix:** Run `hegn doctor --fix` (or `!` → `s` in TUI). It detects owner/mode issues
  (`permissions` check) and hands ownership back to your user via `pkexec` or `sudo` without
  following symlinks.
- **Manual fix:**

  ```bash
  sudo chown -R -h -P --preserve-root "$(id -u):$(id -g)" -- \
    ~/.local/state/hegn ~/.local/share/hegn ~/.config/hegn
  ```

> [!CAUTION]
> Never delete `~/.local/state/hegn/network/hegnN.owner` or
> `~/.local/share/hegn/vms/<vm>/seed-generation` to silence permission errors — `hegn doctor --fix`
> restores ownership while preserving their slot/seed counters.

Always run `hegn` as your normal user; only network setup and `doctor --fix` elevate privileges.

---

## A project is not mounted

Changing membership while a VM runs does not hot-plug shares:

```bash
hegn vm apply <vm>   # or press A in the TUI (restarts VM and stops running agents)
```

Inside the guest, mounts live in a marked `/etc/fstab` block managed by `hegn-mounts.service`.
Failed mounts log `hegn:` errors to the serial boot log and lower `mounts=<ok>/<total>` in
`hegn-health`.

---

## SSH cannot connect

`hegn` attaches over SSH on the control TAP (`hegnc<i>`) and never falls back to serial silently.

| Message | Fix |
| --- | --- |
| `Connection refused` | Wait for boot/cloud-init to finish, or run `A` / `hegn vm apply <vm>` |
| `Permission denied (publickey)` | Run `A` / `hegn vm apply <vm>` (regenerates seed) or `hegn vm rebuild <vm>` (new client key) |
| `Host key verification failed` | Run `A` / `hegn vm apply <vm>` (clears `known_hosts` and rotates host keys) |
| `Permission denied` on `ssh/known_hosts` | Re-run start/`apply` as your normal user (clears root-owned cache) |
| `missing guest_ip` / `missing ssh_user` | Pre-SSH session record: attach with `hegn attach --vm <vm> --serial`, then run `hegn vm apply <vm>` |
| SSH fails while data network works | Check `hegn doctor` for marker v3 & control TAPs; inspect `sudo nft list table inet hegn` |

Recovery path: `hegn attach --vm <vm> --serial` (or embedded terminal in the TUI).

---

## Landlock is not active

Cloud Hypervisor always runs with Landlock enabled. If `hegn doctor` reports `landlock` failing,
boot a Linux 6.2+ kernel with Landlock enabled (there is no switch to turn it off).

---

## Guest has no network

`Temporary failure in name resolution` usually means a host firewall (`ufw`, `firewalld`,
`iptables`) was enabled or reset after hegn's network setup. Re-run:

```bash
sudo hegn network setup --user "$USER" --persist
```

Note: `ping` (ICMP), LAN IPs, and IPv6 are blocked by design (`hegn-egress-drop` in `dmesg`). Test
with `curl` or `apt`. See [Networking](networking.md).

---

## Legacy v1 findings in `hegn doctor`

Optional `!` findings (`legacy instance dirs`, `legacy snapshots`, `legacy project keys`,
`deprecated config keys`) never fail `hegn doctor` and never delete anything. See
[Migrating to v2](migration-v2.md).
