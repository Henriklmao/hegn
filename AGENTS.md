# AGENTS.md

Working agreement for agents and contributors in this repository.

## Required workflow

1. **Always run `cargo fmt --all`** after making changes, before committing. Do
   not hand-format Rust code.
2. **Always run the open-code-review delegate check after every commit.** Use
   the `open-code-review-delegate` skill (invoked as
   `@open-code-review-delegate`) to review the commit you just created.
3. **Always commit all changes.** Never leave work uncommitted; stage and commit
   every change (`git add -A`).

### Build prerequisites

The repository is a Cargo virtual workspace (17 crates under `crates/`).
`.cargo/config.toml` sets `rustc-wrapper = "sccache"` and links Linux GNU
targets with `mold`, so every Cargo build/check/test command in this shell
requires both tools on `PATH`:

```bash
# Arch Linux
pacman -S sccache mold

# Debian / Ubuntu
apt install sccache mold
```

CI installs both as well. Coverage instrumentation must bypass sccache by
running with `SCCACHE_DISABLE=1` so instrumented builds never enter the shared
cache.

### After each commit

```bash
# 1. Format (again, in case anything was generated)
cargo fmt --all

# 2. Commit
git add -A
git commit -m "<type>(<scope>): <summary>"

# 3. Review the commit with the delegate skill
ocr delegate preview --format json --commit HEAD
ocr delegate rule --format json <changed paths...>
git --no-pager show --no-ext-diff --no-textconv --no-color HEAD -- "<path>"
```

Follow the skill's workflow for diff selection, rule lookup, per-file review and
severity-grouped reporting. Fix critical/high findings before moving on; address
or consciously dismiss medium findings. Do not commit review fixes on top
without re-running the review for that commit.

If `ocr` is unavailable, ask before proceeding rather than skipping the review
step.

## Before pushing

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo build --release --workspace --locked
```

CI pins Rust `1.99.1` and treats clippy warnings as errors, so a clean local run
is the minimum bar. The release binary is still `target/release/hegn`.

Useful Cargo aliases from `.cargo/config.toml`:

- `cargo check-all` — `cargo check --workspace --all-targets`
- `cargo test-all` — `cargo test --workspace`
- `cargo clippy-all` — `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo check-tui-ui` / `check-tui-app` / `check-vm` / `check-cli` — targeted
  `cargo check -p hegn-tui-ui`, `-p hegn-tui-app`, `-p hegn-vm`,
  `-p hegn-cli`

For fast iteration, prefer targeted checks (`cargo check -p hegn-tui-ui`,
`cargo check -p hegn-tui-app`, `cargo check -p hegn-vm`, `cargo check -p hegn-cli`,
or the aliases above) over a full workspace check. Changes to core crates such as
`hegn-config` and `hegn-shared` still rebuild most downstream crates. Run the
binary from the workspace with `cargo run -p hegn -- <args>` (for example
`cargo run -p hegn -- --help`).

## Project layout

| Crate | Contents |
| --- | --- |
| `crates/hegn/` (`hegn`) | Binary entry point (`main.rs`) plus a thin library facade re-exporting the domain crates; keeps historic `hegn::config`, `hegn::session::relay` and `hegn::vm::manager::autosave` paths stable. |
| `crates/hegn-shared/` (`hegn-shared`) | Lightweight fs, process, path, text and numeric helpers (`std`, `dirs`, `libc`). |
| `crates/hegn-config/` (`hegn-config`) | Config schema, validation, paths, pins and constants, launch schema (`LaunchConfig`, `HARNESS`, `Integration`), and the per-VM `vm` schema (`vm.toml`). Unknown keys are rejected, so update the struct *and* `docs/configuration.md` when adding options. |
| `crates/hegn-security/` (`hegn-security`) | `tirith-core` integration plus hegn-specific guardrails. |
| `crates/hegn-project/` (`hegn-project`) | Project discovery, metadata (`hegn.toml`), lifecycle, git status, cloning/worktree forks, resolution, and persisted session state (`state/`) under XDG dirs. |
| `crates/hegn-session/` (`hegn-session`) | Detached serial relay, SSH client, snapshot persistence, serial logs, terminal buffer/key encoding and the attach status bar. |
| `crates/hegn-agent/` (`hegn-agent`) | Named agent commands and embedded/external/tmux/herdr launch integrations, per-harness profiles, skill sync, guest payloads and first-boot harness preset installers. |
| `crates/hegn-network/` (`hegn-network`) | Guarded TAP pool, nftables rules and privileged setup. |
| `crates/hegn-images/` (`hegn-images`) | Pinned upstream VM assets (download/verify) and sparse per-instance rootfs growth (raw and qcow2). |
| `crates/hegn-cloud-init/` (`hegn-cloud-init`) | NoCloud seed for the official cloud images. |
| `crates/hegn-vm/` (`hegn-vm`) | VM lifecycle: Cloud Hypervisor client, instance manager, registry, virtiofs, snapshots/autosave, plus the console/attach transport (`console/`). |
| `crates/hegn-diagnostics/` (`hegn-diagnostics`) | `doctor` prerequisite checks/setup and `hegn benchmark` (measured host cost and disk usage). |
| `crates/hegn-completions/` (`hegn-completions`) | Shell completion detection, install paths and install helpers (script generation from `Cli` stays in `hegn-cli`). |
| `crates/hegn-tui-app/` (`hegn-tui-app`) | TUI state machine, actions, modal logic and the `form/` settings editor. |
| `crates/hegn-tui-ui/` (`hegn-tui-ui`) | TUI rendering: screens, modals, widgets, theme and toasts. |
| `crates/hegn-tui/` (`hegn-tui`) | TUI runtime: terminal setup, event loop, effects, background jobs and launch integration. |
| `crates/hegn-cli/` (`hegn-cli`) | CLI argument parsing, non-interactive commands, output formatting and completion script generation; every TUI action needs a non-interactive CLI counterpart. |
| `docs/architecture.md` | Detailed crate/module, lifecycle, safety and CI documentation. |

`README.md` is a short overview. The user documentation lives in `docs/`
(index: `docs/README.md`). Keep both in sync when behavior changes.

## Conventions

- Keep modules small and directly unit-testable; add tests next to the code in
  `#[cfg(test)] mod tests`.
- Use `anyhow::Context` for user-facing errors and `thiserror` for typed
  library errors.
- Never weaken sandboxing (virtiofs `--sandbox`, private file modes, canonicalized
  paths) for convenience.
- A missing VM is always a hard error. Never fall back to a host process or
  local PTY. No work happens outside a Cloud Hypervisor VM.
- Keep Cloud Hypervisor's seccomp and Landlock sandboxes enabled; do not weaken
  them for convenience.
- Use `git --no-pager` in every Git invocation during reviews.
- Write commit messages as `type(scope): summary` (e.g.
  `fix(vm): preflight restore binaries`).
