# Migrating to v2

hegn v2 replaces the one-project-per-VM model with **projects + multi-project VMs** and **SSH
sessions over a control TAP**. There is no automatic migration from v1 instances.

---

## Upgrading an existing v2 install to SSH / control TAP

1. **Install OpenSSH client:** Ensure `ssh` and `ssh-keygen` are on `PATH` (`hegn doctor` checks
   both).
2. **Update the network guard to marker v3:**

   ```bash
   sudo hegn network setup --user "$USER" --persist
   ```

   Creates control TAPs (`hegnc0`–`hegnc15`) + control nftables rules (required even for
   `network = "off"`).
3. **Refresh running/stopped VMs:** `hegn vm apply <vm>` (or `hegn vm start <vm>`) regenerates the
   cloud-init seed (v15), configures `sshd`, rotates host keys, and authorizes the per-VM key.
4. **Snapshots & old sessions:** Pre-v3 snapshots (`hegn-snapshot-boot-v3`) are skipped on boot and
   refused on manual restore; take a fresh snapshot after `vm apply`. Use
   `hegn attach --vm <vm> --serial` if an already-running VM predates `guest_ip`/`ssh_user`.

---

## Migrating from v1

### What v2 keeps vs ignores

| Item | v2 behaviour |
| --- | --- |
| Deprecated `config.toml` keys | `instances_dir` / `sandboxes_dir` → `vms_dir`; `shared_tag` → `share_tag_prefix`; `guest_mount` → `guest_projects_base` (warns; v1 default migrates to `/projects`) |
| v1 `hegn.toml` keys | `harness`, `packages`, `template` are ignored (move to `vm.toml`) |
| v1 `~/.local/share/hegn/instances` | Ignored and protected from import; never auto-deleted |
| v1 snapshots | Listed as `legacy`; never restored or auto-pruned |
| v1 session logs | Remain readable with `hegn logs` |

### Recreating a v1 instance

```bash
hegn vm create my-app --harness opencode --vcpus 4 --memory 8192
hegn project import ~/code/my-app --vm my-app
hegn vm start my-app
```

For parallel checkouts of the same repo, use `hegn project fork <project>` (or `f` in the TUI).
Manually installed guest tools must be reinstalled or baked into a custom `rootfs_image`.

### Command mapping

| v1 | v2 |
| --- | --- |
| `hegn instance list` / `status <name>` | `hegn vm list` / `hegn vm show <name>` |
| `hegn instance create <project>` | `hegn vm create <vm>` + `hegn project assign <project> --vm <vm>` |
| `hegn instance start <name>` / `stop <name>` | `hegn vm start <vm>` (or `hegn open <project>`) / `hegn vm stop <vm>` |
| `hegn instance pause` / `resume` | Removed; use `hegn vm restart <vm>` or `hegn snapshot` |
| `hegn instance config <name>` / `delete <name>` | `hegn vm config <vm>` / `hegn vm delete <vm>` |
| `hegn instance clone <project>` | `hegn project fork <project> --name <name>` |

`hegn instance` remains as a hidden command that prints this mapping and exits `1`.
`hegn project create` no longer accepts `--harness` or `--package` (use `hegn vm create`).
