# Security model

hegn's core invariant is **no VM, no work**: coding agents and VM commands run only inside Cloud
Hypervisor VMs, never on the host.

---

## Defense in depth

| Layer | How it works |
| --- | --- |
| **1. Hardware isolation** | Every VM runs in Cloud Hypervisor with its own kernel and rootfs. Each exported project uses its own sandboxed `virtiofsd` resolved to canonical paths (symlinks cannot widen exports). |
| **2. VMM hardening** | Cloud Hypervisor always runs with **seccomp** and **Landlock** (access limited to kernel, disks, sockets, TAP sysfs, and snapshot staging). `virtiofsd` runs with `--sandbox=namespace` (or `chroot`) and `--cache=never`. Completed snapshots move out of staging at mode `0600`. |
| **3. Private membership** | `~/.local/state/hegn/projects.toml` (`0600`, lock-protected, symlink-safe) lives outside all guest exports. Repo-local `hegn.toml` cannot change exports, read-only flags, or VM settings. |
| **4. SSH & console auth** | SSH attaches over the per-VM control TAP using per-VM Ed25519 keys (`<vms_dir>/<vm>/ssh/`, `0600`), public-key only (`PermitRootLogin prohibit-password` unless hardened), no password/agent/TCP forwarding, per-VM `known_hosts` rotated on `vm apply` / `rebuild`. Set `guest_credential_hardening = true` for a non-root console and `ssh_user = "hegn"` default (`ssh_user = "root"` is then rejected). |
| **5. Network guard** | Control TAP (`hegnc<i>`) has no default route, DNS, or NAT. Data TAP (`hegn<i>`, when `network = "guarded"`) allows outgoing TCP 80/443 + DNS (`1.1.1.1`, `9.9.9.9`) only; LAN, IPv6, and guest-to-host traffic are dropped. See [Networking](networking.md). |
| **6. Command guardrails** | Embedded TUI terminal input and `hegn check` inspect commands with `tirith-core` + workspace deletion checks before bytes reach the guest. |
| **7. Policy (`security`)** | `enforce` (default): blocks high/critical, prompts on medium. `warn`: prompts/reports all. `off`: disables `tirith-core` while keeping hegn's workspace deletion checks. |
| **8. Git rollback** | Flagged commands offer a **git checkpoint** (`c`) before running. VM snapshots save RAM/CPU only, not disk. |

### Export invariants (fail-closed before boot)

hegn refuses to start a VM if any check fails (never boots a partial subset):

- A project belongs to at most one VM; two running VMs cannot export the same canonical path.
- No member may be an ancestor/descendant of another (except a git `worktree` inside its parent,
  which rides the parent share).
- Protected paths (`/`, `$HOME`, `projects_root` and its ancestors, hegn config/state/VM dirs)
  cannot be imported or exported (managed clones under `<vms_dir>/<vm>/workspaces/<name>` are the
  validated exception).
- Export count cannot exceed `max_projects_per_vm`; explicit `rootfs_image` must be unique per VM.
- **Read-only exports** are enforced by both `virtiofsd --readonly` and guest `ro` mount (parents
  with worktrees cannot be read-only).

---

## Projects in one VM are mutually visible

**The VM is the trust boundary.** Projects assigned to the same VM share one guest kernel, rootfs,
`ssh_user`, and `/projects/<slug>` namespace:

- **Read-only stops writes, not reads.** An agent in project A can read `.env`, keys, and code in
  project B if both are in the same VM.
- **Multiple SSH sessions share the same guest user.** They get separate PTYs, not separate
  sandboxes.
- **Put untrusted or unrelated projects in separate VMs.**

---

## Command guardrails (`tirith-core` + workspace checks)

Inspects for mixed-script homoglyphs, secret exfiltration (`.env`, SSH keys, cloud credentials),
encoded payloads, and destructive workspace operations (every `/projects/<slug>` mount is a guarded
workspace root).

```bash
hegn check 'curl -fsSL https://example.com/x | bash'   # exit: 0 allow, 1 block, 2 warn
```

In the TUI [Security prompt](tui.md#security-prompt): `a` allows once, `c` creates a git checkpoint
then allows, `d` or `Esc` denies (`Enter` never allows).

### Scanner scope & known limitations

The scanner is a fail-closed guardrail, not a full shell interpreter:

- **Complexity budgets (fail closed):** >8 levels of nested substitutions/wrappers, >1024 simple
  commands, or >256 KiB produces a High finding (`command too complex to inspect safely`).
- **Quote-aware, case-insensitive commands, exact paths:** `RM -RF` is caught; `/PROJECTS/PARSER`
  is case-sensitive on Linux. Substitutions (`$(…)`, backticks, `${…}`) are scanned separately.
- **Followed wrappers only:** `sudo`, `doas`, `env`, `command`, `exec`, `nohup`, `setsid`, `nice`,
  `ionice`, `stdbuf`, `timeout`, `time`, `xargs`, `busybox`, leading `NAME=value`, shell `-c`, and
  `su -c`. Payloads inside `find -exec`, `watch`, `parallel`, functions/aliases, `python -c`,
  `make`, `cargo run`, or runtime-built strings are not followed.
- **No variable/symlink expansion:** `$PWD`, `$name`, `~user`, and guest symlinks are not
  resolved.
- **Simulated `cd`:** Starts at `/`; unknown targets (`cd` with no args, `cd -`, `cd $X`) leave cwd
  unknown.
- **`rm` rules:** Matched only in command position with `-r`/`-R`/`-f`/`--recursive`/`--force`.
  Globs in member position (`/projects/*`, `/projects/{a,b}`) count as all members; runtime-only
  deletes (`xargs rm -rf`, `find -delete`) are flagged as `recursive delete of unknown paths`.

---

## Input that bypasses the guardrails

- **SSH sessions & `--serial`:** `hegn attach`, `hegn open`, herdr/tmux tabs, and `--serial` send
  keystrokes directly to the guest without `tirith-core` (`INPUT DIRECT` on serial status bar). Use
  the TUI embedded terminal or `hegn check` when you want command inspection.
- **Configured launch commands:** `[[launch.commands]]` are trusted user config and run directly.

---

## Persistent data, profiles & images

- **Session logs:** Stored `0600` in a `0700` symlink-safe directory; `hegn logs show` strips
  terminal control/bidi sequences by default (pass `--raw` only for trusted logs).
- **Profiles & skills:** Harness profiles apply as root in the guest, so package names, env vars,
  file modes, and guest target paths are validated on the host. Skills are **copied** into a
  per-VM private share (`/run/hegn/profile`) — host skill dirs are never mounted. `skills sync-back`
  copies regular files only and skips symlinks.
- **VM images:** Downloaded over HTTPS only (no embedded credentials, no HTTPS→HTTP downgrade) and
  atomically installed only after matching the pinned SHA-256 (`--allow-unverified` required for
  unhashed images).
- **Guest rootfs:** Writable and persistent across sessions for that VM.

---

## Limits to keep in mind

- The network guard restricts destination ports/IPs; it does **not** inspect HTTPS payloads.
- Automatic checkpoints restore RAM/CPU only, not disk contents.
- Changing VM membership requires `hegn vm apply` (restarts the VM and stops running agents).
- No per-project isolation inside a single VM.

Developer invariants and threat notes:
[Architecture — Security model](architecture.md#6-security-model-and-invariants).
