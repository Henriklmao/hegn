//! Profile templates, default skill locations and the guest apply script.

use std::path::PathBuf;

use hegn_config::Harness;
use hegn_config::vm::SshUser;

use super::PROFILE_GUEST_MOUNT;
use super::PROFILE_VERSION;
use super::model::ProfileSkill;

/// The shell script installed in the guest to apply the profile bundle.
///
/// The installed environment snippets can contain API keys from the profile,
/// so they are readable only by root and the interactive login accounts: the
/// effective SSH user and, when it differs, the serial-console login.
pub fn apply_script(ssh_user: SshUser, serial_user: SshUser) -> String {
    let (mode, group) = match (ssh_user, serial_user) {
        (SshUser::Root, _) => ("0600", "root"),
        (SshUser::Hegn, SshUser::Hegn | SshUser::Root) => ("0640", "hegn"),
        (SshUser::Ubuntu, SshUser::Ubuntu | SshUser::Root) => ("0640", "ubuntu"),
        // Hardening with `ssh_user = ubuntu` keeps the serial login on `hegn`;
        // both admin accounts are members of the image's `sudo` group.
        (SshUser::Hegn, SshUser::Ubuntu) | (SshUser::Ubuntu, SshUser::Hegn) => ("0640", "sudo"),
    };
    format!(
        r#"#!/bin/bash
set -euo pipefail
PROFILE={mount}
[ -f "$PROFILE/manifest" ] || exit 0
# This script runs as guest root, but the guest may have planted a symlink at a
# path such as /root/.config on an earlier boot. `install` and `ln` follow a
# symlinked parent, which would redirect the copy outside the allowed roots.
# Report and skip the entry instead of writing through the link. The target
# string itself was already validated on the host.
refuse_symlinked_parent() {{
  p=$(dirname -- "$1")
  while [ "$p" != "/" ] && [ -n "$p" ] && [ "$p" != "." ]; do
    if [ -L "$p" ]; then
      echo "hegn: refusing to install $1 through symlinked $p" >&2
      return 1
    fi
    p=$(dirname -- "$p")
  done
  return 0
}}
copy_dir_safe() {{
  local src_dir="$1" dst_dir="$2" dir_mode="$3"
  if [ -L "$dst_dir" ]; then rm -f -- "$dst_dir"; fi
  install -d -m "$dir_mode" -- "$dst_dir"
  local rel src_item dst_item
  while IFS= read -r -d '' src_item; do
    rel="${{src_item#"$src_dir"/}}"
    dst_item="$dst_dir/$rel"
    if [ -L "$dst_item" ]; then rm -f -- "$dst_item"; fi
    if [ -d "$src_item" ]; then
      refuse_symlinked_parent "$dst_item" || continue
      install -d -m 0700 -- "$dst_item"
    elif [ -f "$src_item" ]; then
      refuse_symlinked_parent "$dst_item" || continue
      install -m 0600 -- "$src_item" "$dst_item"
    fi
  done < <(find "$src_dir" -mindepth 1 -print0)
}}
while IFS=$'\t' read -r kind bundle target mode; do
  [ -n "$kind" ] || continue
  case "$kind" in
    f)
      src="$PROFILE/files/$bundle"
      [ -f "$src" ] || continue
      refuse_symlinked_parent "$target" || continue
      if [ -L "$target" ]; then rm -f -- "$target"; fi
      mkdir -p -- "$(dirname -- "$target")"
      install -m "${{mode:-0600}}" -- "$src" "$target"
      ;;
    d)
      src="$PROFILE/files/$bundle"
      [ -d "$src" ] || continue
      refuse_symlinked_parent "$target" || continue
      copy_dir_safe "$src" "$target" "${{mode:-0700}}"
      ;;
    s)
      src="$PROFILE/skills/$bundle"
      [ -d "$src" ] || continue
      refuse_symlinked_parent "$target" || continue
      mkdir -p -- "$(dirname -- "$target")"
      if [ -L "$target" ] || [ -f "$target" ]; then rm -f -- "$target"; fi
      if [ -d "$target" ]; then rm -rf -- "$target"; fi
      ln -s -- "$src" "$target"
      ;;
  esac
done < "$PROFILE/manifest"
if [ -f "$PROFILE/env.sh" ]; then
  if refuse_symlinked_parent /etc/profile.d/hegn-profile.sh; then
    if [ -L /etc/profile.d/hegn-profile.sh ]; then rm -f -- /etc/profile.d/hegn-profile.sh; fi
    install -d -m 0755 -- /etc/profile.d
    install -m {mode} -o root -g {group} "$PROFILE/env.sh" /etc/profile.d/hegn-profile.sh
  fi
fi
if [ -f "$PROFILE/env.fish" ]; then
  if refuse_symlinked_parent /etc/fish/conf.d/hegn-profile.fish; then
    if [ -L /etc/fish/conf.d/hegn-profile.fish ]; then rm -f -- /etc/fish/conf.d/hegn-profile.fish; fi
    install -d -m 0755 -- /etc/fish/conf.d
    install -m {mode} -o root -g {group} "$PROFILE/env.fish" /etc/fish/conf.d/hegn-profile.fish
  fi
fi
"#,
        mount = PROFILE_GUEST_MOUNT,
        mode = mode,
        group = group,
    )
}

pub(super) fn default_skills(harness: Harness) -> Vec<ProfileSkill> {
    let pairs: &[(&str, &str)] = match harness {
        Harness::Opencode => &[
            ("~/.config/opencode/skills", "/root/.config/opencode/skills"),
            ("~/.agents/skills", "/root/.agents/skills"),
        ],
        Harness::ClaudeCode => &[
            ("~/.claude/skills", "/root/.claude/skills"),
            ("~/.agents/skills", "/root/.agents/skills"),
        ],
        Harness::Codex => &[
            ("~/.codex/skills", "/root/.codex/skills"),
            ("~/.agents/skills", "/root/.agents/skills"),
        ],
        Harness::Pi => &[
            ("~/.pi/agent/skills", "/root/.pi/agent/skills"),
            ("~/.agents/skills", "/root/.agents/skills"),
        ],
        Harness::PrimeAgent => &[
            ("~/.prime/agent/skills", "/root/.prime/agent/skills"),
            ("~/.agents/skills", "/root/.agents/skills"),
        ],
        Harness::Aider => &[],
        Harness::GeminiCli => &[
            ("~/.gemini/skills", "/root/.gemini/skills"),
            ("~/.agents/skills", "/root/.agents/skills"),
        ],
    };
    pairs
        .iter()
        .map(|(source, target)| ProfileSkill {
            source: PathBuf::from(source),
            target: (*target).to_string(),
            sync_back: true,
        })
        .collect()
}

pub(super) fn template(harness: Harness) -> String {
    let label = harness.label();
    let home = harness_home(harness);
    let file_examples = file_examples(harness);
    let skill_blocks = default_skills(harness)
        .into_iter()
        .map(|skill| {
            format!(
                "[[skills]]\nsource = {:?}\ntarget = {:?}\nsync_back = true\n",
                skill.source.to_string_lossy(),
                skill.target
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        r#"# hegn harness profile: {label}
#
# Written by `hegn config init`. Edit freely; this file may contain API keys.
# Host paths may start with `~`. Guest targets must be absolute and stay under
# /root, /home, /etc, /usr/local, /opt or /projects.
#
# `hegn skills sync <vm>` copies host skill changes into the VM copy.
# `hegn skills sync-back <vm>` copies guest changes back to the host.
version = {PROFILE_VERSION}

# Extra apt packages installed on first boot, on top of the harness preset.
packages = []

# Environment variables exported to login shells and the agent process.
[environment]
# OPENAI_API_KEY = "sk-..."
# ANTHROPIC_API_KEY = "sk-..."

# Configuration files copied into the guest on every start. Add entries by
# removing the `#` markers. API keys belong in files such as auth.json or in
# the [environment] table above.
{file_examples}
# Copy skills from this machine into the guest. Skills are copied, never
# linked; the guest target points at the per-VM copy. Missing source
# directories are skipped.
{skill_blocks}
# Guest home for {label}: {home}
"#
    )
}

fn harness_home(harness: Harness) -> &'static str {
    match harness {
        Harness::Opencode | Harness::GeminiCli => "~/.config",
        Harness::ClaudeCode => "~/.claude",
        Harness::Codex => "~/.codex",
        Harness::Pi => "~/.pi/agent",
        Harness::PrimeAgent => "~/.prime/agent",
        Harness::Aider => "~/.aider.conf.yml",
    }
}

fn file_examples(harness: Harness) -> String {
    let examples: &[(&str, &str)] = match harness {
        Harness::Opencode => &[
            (
                "~/.config/opencode/opencode.json",
                "/root/.config/opencode/opencode.json",
            ),
            (
                "~/.config/opencode/auth.json",
                "/root/.config/opencode/auth.json",
            ),
        ],
        Harness::ClaudeCode => &[
            ("~/.claude/settings.json", "/root/.claude/settings.json"),
            ("~/.claude.json", "/root/.claude.json"),
        ],
        Harness::Codex => &[
            ("~/.codex/config.toml", "/root/.codex/config.toml"),
            ("~/.codex/auth.json", "/root/.codex/auth.json"),
        ],
        Harness::Pi => &[
            ("~/.pi/agent/models.json", "/root/.pi/agent/models.json"),
            ("~/.pi/agent/auth.json", "/root/.pi/agent/auth.json"),
        ],
        Harness::PrimeAgent => &[
            (
                "~/.prime/agent/models.json",
                "/root/.prime/agent/models.json",
            ),
            (
                "~/.prime/agent/settings.json",
                "/root/.prime/agent/settings.json",
            ),
        ],
        Harness::Aider => &[("~/.aider.conf.yml", "/root/.aider.conf.yml")],
        Harness::GeminiCli => &[
            ("~/.gemini/settings.json", "/root/.gemini/settings.json"),
            (
                "~/.gemini/oauth_creds.json",
                "/root/.gemini/oauth_creds.json",
            ),
        ],
    };
    let mut out = String::new();
    for (source, target) in examples {
        out.push_str(&format!(
            "# [[files]]\n# source = {source:?}\n# target = {target:?}\n# mode = \"0600\"\n"
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::model::Profile;

    #[test]
    fn templates_are_valid_and_contain_no_missing_files() {
        for harness in Harness::ALL {
            let raw = template(harness);
            let profile: Profile = toml::from_str(&raw).unwrap();
            profile.validate().unwrap();
            assert!(profile.files.is_empty(), "{raw}");
            assert!(!raw.contains("[[files]]\nsource"), "{raw}");
        }
    }

    #[test]
    fn apply_script_is_valid_bash() {
        for (ssh_user, serial_user, mode, group) in [
            (SshUser::Root, SshUser::Root, "0600", "root"),
            (SshUser::Root, SshUser::Hegn, "0600", "root"),
            (SshUser::Hegn, SshUser::Hegn, "0640", "hegn"),
            (SshUser::Hegn, SshUser::Root, "0640", "hegn"),
            (SshUser::Ubuntu, SshUser::Root, "0640", "ubuntu"),
            (SshUser::Ubuntu, SshUser::Ubuntu, "0640", "ubuntu"),
            (SshUser::Ubuntu, SshUser::Hegn, "0640", "sudo"),
            (SshUser::Hegn, SshUser::Ubuntu, "0640", "sudo"),
        ] {
            let script = apply_script(ssh_user, serial_user);
            let output = std::process::Command::new("bash")
                .arg("-n")
                .arg("-c")
                .arg(&script)
                .output()
                .expect("bash is required for the profile apply script");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            // Defence in depth: every parent component is inspected before an
            // install, and a planted link is reported rather than followed.
            assert!(script.contains("refusing to install"), "{script}");
            assert!(script.contains("[ -L \"$p\" ]"), "{script}");
            assert!(script.contains("mkdir -p --"), "{script}");
            assert_eq!(
                script
                    .matches("refuse_symlinked_parent \"$target\"")
                    .count(),
                3,
                "file, directory and skill entries are all guarded: {script}"
            );
            for target in [
                "/etc/profile.d/hegn-profile.sh",
                "/etc/fish/conf.d/hegn-profile.fish",
            ] {
                assert!(
                    script.contains(&format!(
                        "if refuse_symlinked_parent {target}; then\n    if [ -L {target} ]; then rm -f -- {target}; fi"
                    )),
                    "the {target} environment snippet must guard its parent and unlink a planted target link: {script}"
                );
            }
            assert!(
                !script.lines().any(|line| {
                    line.trim_start().starts_with("install -m 0644 ")
                        && (line.contains("hegn-profile.sh") || line.contains("hegn-profile.fish"))
                }),
                "a 0644 environment snippet would expose secrets to every guest account: {script}"
            );
            for (source, target) in [
                ("$PROFILE/env.sh", "/etc/profile.d/hegn-profile.sh"),
                ("$PROFILE/env.fish", "/etc/fish/conf.d/hegn-profile.fish"),
            ] {
                let install = format!("install -m {mode} -o root -g {group} \"{source}\" {target}");
                assert!(
                    script.lines().any(|line| line.trim() == install),
                    "{ssh_user:?}/{serial_user:?} must install {target} as {mode} root:{group}: {script}"
                );
            }
        }
    }
}
