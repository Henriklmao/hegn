# Networking

Every VM gets an isolated **control link** for SSH (`hegnc<i>`), and optionally a **guarded data
link** (`hegn<i>`) for public web and DNS. Neither link can reach your LAN or arbitrary host
services.

| Link | Host TAP | Subnet (`slot i`) | Purpose & rules |
| --- | --- | --- | --- |
| **Control** (always present) | `hegnc<i>` | `10.214.0.0/30` | Host `10.214.0.<4i+1>`, Guest `10.214.0.<4i+2>`. SSH from host only; no default route, no DNS, no forwarding/NAT. |
| **Data** (`network = "guarded"`) | `hegn<i>` | `10.213.0.0/30` | Host `10.213.0.<4i+1>`, Guest `10.213.0.<4i+2>`. Public TCP `80`/`443` + DNS (`1.1.1.1`, `9.9.9.9`) only. |

---

## Traffic policy (`network = "guarded"` vs `"off"`)

| Traffic | `guarded` (default) | `off` |
| --- | --- | --- |
| SSH over control TAP (`hegnc<i>`) | Allowed | Allowed |
| Outgoing HTTP/HTTPS (TCP 80, 443) | Allowed (data TAP) | Blocked (no data NIC) |
| DNS (`1.1.1.1`, `9.9.9.9`) | Allowed (data TAP) | Blocked |
| LAN (RFC1918, CGNAT, link-local, multicast) | Blocked | Blocked |
| IPv6, ICMP, incoming connections, guest-to-host | Blocked | Blocked |

Because rules live in the host's `inet hegn` nftables table, root inside the guest cannot bypass
them. First-boot harness provisioning needs `network = "guarded"` and working DNS; SSH attach and
recovery work in both modes.

---

## One-time setup & persistence

The TUI Doctor (`!` → `s` → `y`) or `hegn doctor --fix` sets up the network automatically (via
`pkexec` or `sudo`) and installs the systemd boot service.

Manual CLI commands:

```bash
sudo hegn network setup --user "$USER" --persist  # create 16+16 TAPs, nftables, marker v3, boot unit
hegn network status                               # inspect marker, TAP pool, boot unit
hegn network setup --dry-run --user "$USER"       # preview the exact privileged script
sudo hegn network reload                          # reload rules/endpoints without touching running VMs
sudo hegn network teardown                        # remove TAPs, nftables table, marker, and boot unit
```

- **Fail-closed:** `hegn vm start` refuses to boot unless root-written `/run/hegn/network.json`
  exists with **marker version 3** (required for both `guarded` and `off`). `hegn doctor` also
  verifies live nftables rules when run as root.
- **Across reboots (`--persist`):** TAPs and `/run/hegn/network.json` are volatile. `--persist`
  installs `/etc/systemd/system/hegn-network.service`, pinning the `hegn` binary and active
  `--config` path to re-apply the setup at boot. Re-run `setup --persist` if you move the binary or
  change `config.toml` path.
- **Check boot unit:** `systemctl status hegn-network.service` or `journalctl -u hegn-network.service`.

---

## Local LLM endpoints (Ollama, llama.cpp, vLLM)

Services listening on host `127.0.0.1:<port>` are unreachable at `127.0.0.1` inside the guest.
Expose specific loopback ports to guests in the TUI (`,` → **Local LLM**) or in `config.toml`:

```toml
[[local_endpoints]]
name = "ollama"   # guest env: HEGN_ENDPOINT_OLLAMA (+ OLLAMA_HOST)
port = 11434      # forwards guest data TAP -> 127.0.0.1:11434
```

Then apply the nftables DNAT rules without interrupting running VMs:

```bash
sudo hegn network reload
```

Rules & limits:

- Ports below `1024` are rejected.
- Requires `network = "guarded"` (control TAPs never get endpoint DNAT).
- Host loopback is never bridged and other host interfaces/ports remain blocked.
- With `cloud_init = true`, URLs are exported in `/etc/profile.d/hegn-endpoints.sh` and printed at
  VM start.

---

## Host firewalls (ufw, firewalld, iptables)

If your host firewall runs its own `forward` rules, it can drop guest data traffic even when
`inet hegn` allows it. `hegn network setup` adds narrow forward exemptions for the **data** TAP
pool (`hegn0`–`hegn15`) while keeping `inet hegn`'s HTTP(S)/DNS allow-list intact. Control TAPs
never get forward exemptions.

**Re-run `sudo hegn network setup --user "$USER" --persist`** after enabling, installing, or
resetting ufw/firewalld/iptables.

---

## Troubleshooting

### Guest has no internet / DNS

- `Temporary failure in name resolution` after firewall changes → re-run `sudo hegn network setup
  --user "$USER" --persist`, then check `hegn doctor`.
- Check kernel logs (`dmesg` / `journalctl -k`):
  - `hegn-egress-drop`: blocked by design (e.g. `ping`/ICMP, LAN IP, IPv6). Test with `curl` or
    `apt`, not `ping`.
  - `[UFW BLOCK]` / `[UFW DOCKER BLOCK]`: host firewall missing hegn's exemption — re-run `setup`.

### SSH cannot connect

1. Run `hegn doctor` (`!` in TUI) — verifies `ssh`/`ssh-keygen`, marker v3, and control TAPs.
2. `Connection refused` — wait for boot/cloud-init, or run `A` / `hegn vm apply <vm>`.
3. `Permission denied (publickey)` / `Host key verification failed` — run `A` / `hegn vm apply
   <vm>` (regenerates seed & rotates host keys) or `hegn vm rebuild <vm>` (new client key too).
4. Legacy session record missing `guest_ip` / `ssh_user` — connect via `hegn attach --vm <vm>
   --serial` and run `hegn vm apply <vm>`.

There is no automatic serial fallback; `--serial` is always an explicit recovery choice.
