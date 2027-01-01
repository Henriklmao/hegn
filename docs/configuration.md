# Configuration

hegn uses four configuration layers. Unknown keys are always rejected immediately so typos never fail
silently.

| File | Scope | How to edit |
| --- | --- | --- |
| `~/.config/hegn/config.toml` | Global defaults & launch settings | TUI `,` or `hegn config init` |
| `<vms_dir>/<vm>/vm.toml` | One VM's harness, shell, resources, network slot & policy | TUI `e` (VM pane/screen) or `hegn vm config <vm> --edit` |
| `~/.config/hegn/profiles/<harness>.toml` | API keys, files & skills per harness | TUI `,` → **Profiles** or `hegn profile path <h> --edit` |
| `~/.config/hegn/profiles/configs/<slug>.toml` | Extra or overridden toolchain configs | Hand-edited TOML (`hegn vm profiles`) |
| `hegn.toml` in a project | Presentation preferences (`launch`, `integration`, `auto_start`) | TUI `P` or hand-edited |

Project membership and read-only flags live separately in `~/.local/state/hegn/projects.toml`
(`0600`), never inside a project directory.

---

## TUI settings editor

Edit settings interactively without touching TOML:

- **Global settings:** `,` (pages: **General**, **Profiles**, **Local LLM**, **Updates**)
- **VM settings (`vm.toml`):** `e` from the VM section or VM screen
- **Project settings (`hegn.toml` + read-only flag):** `P`
- Or open any of them via `Space` (action palette).

| Key | Action |
| --- | --- |
| `↑`/`↓`, `j`/`k`, `Tab`/`Shift-Tab` | Move between rows (mouse wheel/click supported) |
| `←`/`→`, `h`/`l`, `Space` | Cycle choice, step number, or toggle switch |
| `Enter` | Toggle, edit text value, or open profile template in `$EDITOR` |
| `Home`/`End`, `PgUp`/`PgDn` | Jump / page through rows |
| `[` / `]` or `1`–`4` | Switch pages (General / Profiles / Local LLM / Updates) |
| `s` / `Ctrl-S` | Validate and save |
| `r` | Reload from disk (discard unsaved edits) |
| `e` | Open raw TOML in `$EDITOR` (requires no unsaved draft) |
| `Esc` / `q` | Close (press twice to discard unsaved edits) |

> [!NOTE]
> Saving in the TUI settings editor rewrites the file from the schema and **drops TOML comments**.
> Press `e` inside the editor (or `hegn vm config <name> --edit`) if you want to keep comments.

On the **Profiles** page, pressing `Enter` on a `(missing)` harness creates a `0600` template and
opens it in `$EDITOR`. The **Updates** page (`4`) edits the global `[updates]` policy; the VM
editor shows the same update fields as optional overrides with an explicit **inherit** value.
The **General** page's **Integration** group edits `file_manager`, `file_manager_mode` and
`launch.herdr_agent_bridge` (global config only). The **General** page also edits the optional
`harness`, the default `shell` and `shell_dir`; the VM editor edits the VM's `harness` and
`shell`.

---

## Global config (`config.toml`)

`hegn config init` (or TUI Doctor `s`) writes `~/.config/hegn/config.toml` with these defaults:

```toml
projects_root   = "~/Projects/hegn"
state_dir       = "~/.local/state/hegn"
snapshots_dir   = "~/.local/share/hegn/snapshots"
vms_dir         = "~/.local/share/hegn/vms"
templates_dir   = "~/.config/hegn/templates"
profiles_dir    = "~/.config/hegn/profiles"
shell_dir       = "~/.config/hegn/shell"    # host dotfiles: bashrc, zshrc, config.fish

cloud_hypervisor_bin = "cloud-hypervisor"   # or cloud-hypervisor-static
virtiofsd_bin        = "virtiofsd"          # falls back to distro libexec paths
kernel_image         = "~/.local/share/hegn/images/vmlinux-x86_64"
rootfs_image         = "~/.local/share/hegn/images/jammy-server-cloudimg-amd64-custom-20241017-0.qcow2"
rootfs_format        = "qcow2"              # "raw" | "qcow2"
root_device          = "/dev/vda1"          # "/dev/vda" for whole-disk ext4
kernel_url           = "https://github.com/cloud-hypervisor/linux/releases/download/ch-release-v7.2.8-20261009/vmlinux-x86_64"
kernel_sha256        = "edfeb8a8a6c04ff2979e9f1c700feaa29b8f564f952261834ef0b7d2e673a853"
rootfs_url           = "https://ch-images.azureedge.net/jammy-server-cloudimg-amd64-custom-20241017-0.qcow2"
rootfs_sha256        = "e05cb642d633e20e8e1390be23856744d3867744764bf3000ad0a9c22dd794e8"

vcpus                     = 2               # 1–32 (seeded into new VMs)
memory_mib                = 2048            # 128–262144 (seeded into new VMs)
max_rootfs_gib            = 64              # 16–1024 growth ceiling
disk_usage_warn_percent   = 80              # doctor warning threshold
share_tag_prefix          = "hegn-prj"      # <= 36-byte tag limit with -<index>; cannot be "hegn-profile"
guest_projects_base       = "/projects"     # absolute guest mount base
max_projects_per_vm       = 16              # 1–32 exports per VM
virtiofs_sandbox          = "namespace"     # "namespace" (recommended) | "chroot"
backend                   = "auto"          # "auto" | "cloud-hypervisor"
cloud_init                = true            # NoCloud seed for cloud images
guest_credential_hardening = false          # true: non-root console & ssh_user default = "hegn"
harness                   = "none"          # optional default for new VMs ("none" or an agent)
shell                     = "bash"          # default login shell: "bash" | "zsh" | "fish"
file_manager              = "auto"          # "auto" = xdg-open; or program + args (e.g. "yazi")
file_manager_mode         = "auto"          # "auto" | "gui" | "tui"
network                   = "guarded"       # "guarded" (web+DNS) | "off" (SSH control TAP only)
extra_packages            = []              # seeded into new VMs (additive to harness/profile)
auto_branch               = false           # true: create agent/hegn-session-* branch on `open`

periodic_snapshots        = true
snapshot_interval_secs    = 300             # 30–86400
snapshot_keep             = 2               # 1–32 autosaves per VM
auto_resume               = true
suspend_on_idle           = false           # true: suspend idle VMs with a checkpoint
idle_timeout_secs         = 900             # 300–86400 idle seconds before suspending
idle_cpu_percent          = 5               # 1–99 CPU% at or below which a VM is idle
quit_action               = "ask"           # "ask" | "leave" | "suspend"
security                  = "enforce"       # "off" | "warn" | "enforce"

[launch]
default     = "harness"                     # "harness" | "shell" | command name
integration = "auto"                        # "auto" | "embedded" | "external" | "tmux" | "herdr"
auto_start  = true
herdr_agent_bridge = true                   # report guest agents to Herdr on attach

[updates]
mode                 = "prompt"             # "off" | "prompt" | "security"
check_interval_hours = 24                   # 1–720 hours between checks
prompt_on_attach     = true                 # ask before applying updates on attach
backup               = "reflink"            # "reflink" | "none"
backup_keep          = 1                    # 1–5 pre-update backups per VM
allow_major          = false                # true: allow major guest upgrades

# [[launch.commands]]
# name        = "review"
# command     = "opencode"
# integration = "tmux"
# bar         = false

# [[local_endpoints]]
# name = "ollama"                           # guest env: HEGN_ENDPOINT_OLLAMA + OLLAMA_HOST
# port = 11434                              # host must listen on 127.0.0.1:11434
```

- `vms_dir` must be an absolute path without commas.
- `harness` is optional: `"none"` or an omitted key means new VMs get no coding agent. The seven
  agent presets (`opencode`, `claude-code`, `codex`, `pi`, `prime-agent`, `aider`,
  `gemini-cli`) are described in [Harnesses](harnesses.md#harness-presets). `shell` is no longer a
  harness value; legacy `harness = "shell"` still reads as `none` — rewrite it to `"none"`.
- `shell` (default `"bash"`; values `"bash"`, `"zsh"`, `"fish"`) is the login shell seeded into new
  VMs. Provisioning installs `zsh`/`fish` via apt and sets the login shell for the effective SSH
  user, `root` and the serial-autologin user. Existing VMs pick up a shell change after
  `hegn vm apply <vm>` or a restart.
- `shell_dir` (default `~/.config/hegn/shell`, must be absolute) holds host shell dotfiles:
  `bashrc` → `~/.bashrc`, `zshrc` → `~/.zshrc`, `config.fish` →
  `~/.config/fish/config.fish`. Only the file for the VM's selected shell is copied into the
  effective SSH user's home. Override with `HEGN_SHELL_DIR`; see
  [Shell and dotfiles](harnesses.md#shell-and-dotfiles).
- `suspend_on_idle` is opt-in (`false` by default). When enabled, a detached worker (`run/idle.pid`)
  suspends the VM with a restore checkpoint after `idle_timeout_secs` (default `900`, minimum `300`)
  with no established SSH connection to the guest and VMM host CPU at or below `idle_cpu_percent`
  (default `5`, range `1..=99`). Unknown probe readings always count as activity.
- `quit_action` sets the TUI's default when you quit: `"ask"` (prompt), `"leave"` (keep the VM
  running), or `"suspend"` (stop with a snapshot). The prompt targets the attached console, the
  open VM screen, or the dashboard VM selection, in that order; the *Remember for this VM*
  checkbox writes the chosen action to that VM's `vm.toml` and never to `config.toml`.
- `network = "off"` still attaches the SSH control TAP (`hegnc<i>`); only the data NIC, default
  route, and DNS are omitted.
- `file_manager` (default `"auto"`) is the host command used to open a running VM's mounted
  filesystem. `"auto"` opens the directory with `xdg-open`; any other value is a program plus
  optional arguments, analogous to `$EDITOR` (for example `"nautilus"`, `"dolphin"`, `"yazi"`,
  `"ranger --choosedir"`). The command is split on whitespace and executed without a shell, so
  shell metacharacters stay inert; empty values, control characters/newlines and values over 512
  bytes are rejected. Override with `HEGN_FILE_MANAGER`.
- `file_manager_mode` (default `"auto"`; values `"auto"` | `"gui"` | `"tui"`) controls how the
  command is launched. `"auto"` treats a command as a terminal UI (the terminal is suspended while
  it runs) when the basename of its first token is one of `yazi`, `ranger`, `lf`, `mc`, `nnn`,
  `vifm`, `broot`, `superfile`, or `joshuto`; all other commands are spawned detached as GUI
  programs. `"gui"` and `"tui"` override that detection.
- `launch.herdr_agent_bridge` (default `true`) enables the isolated SSH PTY/OSC sideband bridge
  that reports guest agent states to the host Herdr pane when `hegn attach` runs inside Herdr
  (`HERDR_ENV=1`). Set `herdr_agent_bridge = false` under `[launch]` to disable the bridge and the
  guest-side reporting hooks.
- **Deprecated v1 aliases** (`instances_dir` / `sandboxes_dir` → `vms_dir`, `shared_tag` →
  `share_tag_prefix`, `guest_mount` → `guest_projects_base`) still parse with a stderr/doctor
  warning; rewrite them to the modern names.

### Automatic updates

The `[updates]` table controls the guest update helper. All keys are optional; the defaults are
shown in the example above.

- `mode` (`"prompt"` default):
  - `"off"` disables automatic checks, the per-VM `hegn __updatewatch` worker and attach
    prompts/hints. Manual `hegn update` commands still work.
  - `"prompt"` checks automatically and prompts before applying (TUI update modal on attach,
    stderr hint on CLI attach, confirmation for `hegn update apply`).
  - `"security"` additionally applies eligible security package updates and non-major harness
    patch updates automatically, but only while the VM is idle. It never applies toolchains or
    major upgrades.
- `check_interval_hours` (default `24`, range `1..=720`) is the minimum interval between
  automatic checks.
- `prompt_on_attach` (default `true`) gates the TUI update modal when attaching; the CLI attach
  hint is controlled by `mode` alone.
- `allow_major` (default `false`) permits manual harness major upgrades without passing
  `--major`; major upgrades are never automatic.
- `backup` is `"reflink"` (default) or `"none"`. The default takes a reflink (`FICLONE`) copy of
  the rootfs before every applied update, briefly freezing the guest via the helper. It requires a
  reflink-capable filesystem (for example btrfs or XFS); there is **no full-copy fallback**. If
  reflink fails, the apply aborts before changing anything and names `backup = "none"` as the
  explicit opt-out.
- `backup_keep` (default `1`, range `1..=5`) is the number of pre-update backups kept per VM;
  older backups are pruned after a successful apply, and the newest one is restored by
  `hegn update rollback <vm>`. Backups live in `<vms_dir>/<vm>/backups/`. `hegn vm rebuild` removes
  backups, update state and base-image provenance; `hegn vm delete` removes backups even when it
  keeps the VM directory for workspaces.

Guest update state lives in `<vms_dir>/<vm>/updates.json` and base image provenance in
`<vms_dir>/<vm>/base-image.json`; see
[Projects, VMs and workspaces](projects-and-vms.md#on-disk-layout).

---

## VM config (`vm.toml`)

Stored at `<vms_dir>/<vm>/vm.toml` (`0600`). Resource, snapshot, and `security` defaults are copied
from `config.toml` at creation time and take effect per VM.

```toml
version                = 2
name                   = "dev"
harness                = "opencode"             # optional; "none" for no agent
shell                  = "bash"                 # "bash" | "zsh" | "fish"
vcpus                  = 8
memory_mib             = 16384
extra_packages         = ["rustup"]
profiles               = ["rust", "svelte"]
# rootfs_image         = "/abs/optional.qcow2"   # must be unique across VMs
primary                = "parser"
security               = "enforce"
periodic_snapshots     = true
snapshot_interval_secs = 300
snapshot_keep          = 2
auto_resume            = true
suspend_on_idle        = false                   # true: suspend this VM when idle
idle_timeout_secs      = 900                     # 300–86400 idle seconds
idle_cpu_percent       = 5                       # 1–99 CPU% counts as idle
quit_action            = "ask"                   # "ask" | "leave" | "suspend"
network_index          = 3                       # persistent TAP slot (all network modes)
ssh_user               = "root"                  # "root" | "hegn" | "ubuntu"
# [updates]                                      # optional per-VM overrides
# mode                 = "security"              # "off" | "prompt" | "security"
# check_interval_hours = 12                      # 1–720
created_at             = "2026-11-24T10:00:00Z"
```

- **Apply changes:** Editing `vm.toml` applies on the next start; press `A` (or `hegn vm apply
  <vm>`) to restart a running VM and re-run cloud-init/SSH setup. A changed `shell` or a new
  cloud-init seed also requires this apply/restart on an existing VM.
- **Harness and shell:** `harness` is optional; `"none"` or an omitted key means no coding agent,
  and legacy `harness = "shell"` is read as `"none"`. `shell` (`"bash"`, `"zsh"`, `"fish"`) is
  stored explicitly in `vm.toml` when the VM is created from the global default. Older `vm.toml`
  files without `shell` load as `"bash"`.
- **No project list here:** `vm.toml` never lists projects; membership is derived from
  `projects.toml`.
- **`ssh_user`:** Defaults to `root`, or `hegn` when `guest_credential_hardening = true`.
  Combining `ssh_user = "root"` with `guest_credential_hardening = true` is rejected.
- **Idle suspension:** `suspend_on_idle`, `idle_timeout_secs` (`300..=86400`),
  `idle_cpu_percent` (`1..=99`), and `quit_action` are copied from `config.toml` at creation and
  can be overridden per VM. Older `vm.toml` files without these keys keep loading with the defaults
  (`false`, `900`, `5`, `"ask"`).
- **Automatic updates:** an optional `[updates]` table overrides only the global `mode` (`"off"`,
  `"prompt"`, `"security"`) and `check_interval_hours` (`1..=720`, or `0` in the TUI to mean
  `inherit`). Omitted keys inherit the global `[updates]` policy; `prompt_on_attach`, `backup`,
  `backup_keep` and `allow_major` stay global-only. Unknown keys are rejected, and older
  `vm.toml` files without the table keep loading unchanged.

### Toolchain configs (`profiles`)

Additive to the VM's optional harness profile (toolchain configs also work on a VM with no harness).
Dependencies are resolved automatically (e.g. `svelte` pulls in `node`).

| Slug | Label | Installs |
| --- | --- | --- |
| `rust` | Rust | `rustup` (fallback: apt `rustc`/`cargo`) |
| `python` | Python / uv | Python packages and `uv` |
| `node` | Node / TS | Node.js, npm, `corepack enable` |
| `svelte` | Svelte | Svelte tooling (requires `node`) |
| `go` | Go | Go with `GOFLAGS=-mod=mod` |
| `cpp` | C / C++ | Clang, lld, CMake, Ninja, gdb, ccache |
| `java` | Java / JVM | OpenJDK 21, Maven, Gradle |
| `ml` | ML / Data | Python, `uv`, OpenBLAS |

Extend any built-in or define custom slugs in `~/.config/hegn/profiles/configs/<slug>.toml` (e.g.
`zig.toml`). List all configs and check for invalid files with `hegn vm profiles [--json]`.
Changing `shell` needs `hegn vm apply <vm>` or a restart, not a rebuild. Changing `harness`,
`profiles`, or `extra_packages` requires `hegn vm rebuild <vm>` (or manual guest install) to
update an existing rootfs.

---

## Project settings (`hegn.toml`)

Optional per-project file for presentation preferences only:

```toml
launch      = "review"
integration = "herdr"
auto_start  = true
```

Edit in the TUI with `P` (which also lets you toggle the registry's **Read-only export** flag for
assigned projects). Legacy `harness`, `packages`, and `template` keys are ignored.

---

## Project registry (`projects.toml`)

`<state_dir>/projects.toml` (`0600`, lock-protected) is the single source of truth for which host
directories are exported, whether they are read-only, and fork lineage (`external` | `clone` |
`worktree`). Manage it with the TUI or `hegn project` commands rather than editing by hand.

---

## `AGENTS.md` templates

Place `~/.config/hegn/templates/AGENTS.md` to seed every newly created project (`c` in TUI or
`hegn project create`). Override per command with `--template <PATH>`.

---

## Environment variables

| Variable | Overrides |
| --- | --- |
| `HEGN_CONFIG` | Path to `config.toml` |
| `HEGN_PROJECTS_ROOT` | `projects_root` |
| `HEGN_STATE_DIR` | `state_dir` |
| `HEGN_SNAPSHOTS_DIR` | `snapshots_dir` |
| `HEGN_TEMPLATES_DIR` | `templates_dir` |
| `HEGN_PROFILES_DIR` | `profiles_dir` |
| `HEGN_SHELL_DIR` | `shell_dir` |
| `HEGN_VMS_DIR` | `vms_dir` (`HEGN_INSTANCES_DIR` deprecated fallback) |
| `HEGN_CLOUD_HYPERVISOR_BIN` | `cloud_hypervisor_bin` |
| `HEGN_VIRTIOFSD_BIN` | `virtiofsd_bin` |
| `HEGN_KERNEL_IMAGE`, `HEGN_ROOTFS_IMAGE` | `kernel_image`, `rootfs_image` |
| `HEGN_ROOTFS_FORMAT`, `HEGN_ROOT_DEVICE` | `rootfs_format`, `root_device` |
| `HEGN_KERNEL_URL`, `HEGN_KERNEL_SHA256` | `kernel_url`, `kernel_sha256` |
| `HEGN_ROOTFS_URL`, `HEGN_ROOTFS_SHA256` | `rootfs_url`, `rootfs_sha256` |
| `HEGN_NETWORK` | `network` |
| `HEGN_FILE_MANAGER` | `file_manager` |
