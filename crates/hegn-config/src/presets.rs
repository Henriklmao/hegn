//! Built-in toolchain configs ("presets") that are layered on top of the
//! harness profile of a VM.
//!
//! A preset is static data: package names, install commands, environment and
//! hard dependencies. User files in `profiles_dir/configs/<slug>.toml` can
//! extend any preset (or add a new config) through the profile store; the
//! built-in list stays small and auditable.

use std::collections::HashSet;

use anyhow::{Result, bail};

/// One built-in toolchain config.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolchainPreset {
    /// Stable identifier stored in `vm.toml` and used for the user override.
    pub slug: &'static str,
    /// Human-readable name for the TUI and CLI.
    pub label: &'static str,
    /// One-line explanation shown next to the label.
    pub description: &'static str,
    /// Extra apt packages installed on first boot.
    pub packages: &'static [&'static str],
    /// Shell commands run as root after the package stage.
    pub install: &'static [&'static str],
    /// Environment variables exported to login shells and the harness.
    pub environment: &'static [(&'static str, &'static str)],
    /// Hard dependencies on other presets, resolved before this one.
    pub requires: &'static [&'static str],
    /// Shell commands that update this toolchain inside an existing VM.
    pub update: &'static [&'static str],
}

const RUST_UPDATE: &[&str] =
    &["RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo rustup update stable"];

const UV_UPDATE: &[&str] = &["uv self update"];

const SVELTE_UPDATE: &[&str] = &["npm install --global --force --no-fund --no-audit sv"];

const RUST_INSTALL: &[&str] = &[
    "if ! command -v rustc >/dev/null 2>&1 || ! command -v cargo >/dev/null 2>&1; then \
     if curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 \
     https://sh.rustup.rs -o /tmp/hegn-rustup.sh && \
     RUSTUP_HOME=/usr/local/rustup CARGO_HOME=/usr/local/cargo \
     sh /tmp/hegn-rustup.sh -y --no-modify-path --profile minimal \
     --default-toolchain stable; then :; else \
     echo \"hegn: warning: rustup install failed; falling back to apt rustc/cargo\" >&2; \
     apt_install rustc cargo; fi; fi",
    "install -d -m 0755 /usr/local/cargo/bin",
    "for tool in /usr/local/cargo/bin/*; do [ -e \"$tool\" ] || continue; \
     ln -sf \"$tool\" \"/usr/local/bin/$(basename \"$tool\")\"; done",
];

const UV_INSTALL: &[&str] = &[
    "curl -fsSL --proto '=https' --proto-redir '=https' --retry 3 \
     https://astral.sh/uv/install.sh -o /tmp/hegn-uv.sh",
    "env UV_INSTALL_DIR=/usr/local/bin sh /tmp/hegn-uv.sh",
];

const UV_ENVIRONMENT: &[(&str, &str)] =
    &[("UV_LINK_MODE", "copy"), ("PYTHONDONTWRITEBYTECODE", "1")];

/// Built-in configs, in display order.
pub const PRESETS: &[ToolchainPreset] = &[
    ToolchainPreset {
        slug: "rust",
        label: "Rust",
        description: "rustup toolchain with an apt fallback",
        packages: &["build-essential", "pkg-config", "libssl-dev", "curl"],
        install: RUST_INSTALL,
        environment: &[
            ("CARGO_TERM_COLOR", "always"),
            ("RUSTUP_HOME", "/usr/local/rustup"),
            ("CARGO_HOME", "/usr/local/cargo"),
        ],
        requires: &[],
        update: RUST_UPDATE,
    },
    ToolchainPreset {
        slug: "python",
        label: "Python / uv",
        description: "Python toolchain with the uv package manager",
        packages: &[
            "python3",
            "python3-pip",
            "python3-venv",
            "python3-dev",
            "build-essential",
        ],
        install: UV_INSTALL,
        environment: UV_ENVIRONMENT,
        requires: &[],
        update: UV_UPDATE,
    },
    ToolchainPreset {
        slug: "node",
        label: "Node / TS",
        description: "Node.js with npm and corepack",
        packages: &["nodejs", "npm"],
        install: &["corepack enable"],
        environment: &[],
        requires: &[],
        update: &[],
    },
    ToolchainPreset {
        slug: "svelte",
        label: "Svelte",
        description: "Svelte tooling on top of Node",
        packages: &["nodejs", "npm"],
        install: &["npm i -g sv"],
        environment: &[],
        requires: &["node"],
        update: SVELTE_UPDATE,
    },
    ToolchainPreset {
        slug: "go",
        label: "Go",
        description: "Go toolchain with module defaults",
        packages: &["golang-go", "git"],
        install: &[],
        environment: &[("GOFLAGS", "-mod=mod")],
        requires: &[],
        update: &[],
    },
    ToolchainPreset {
        slug: "cpp",
        label: "C / C++",
        description: "Clang, CMake, Ninja, gdb and ccache",
        packages: &[
            "build-essential",
            "clang",
            "lld",
            "cmake",
            "ninja-build",
            "gdb",
            "ccache",
            "pkg-config",
        ],
        install: &[],
        environment: &[],
        requires: &[],
        update: &[],
    },
    ToolchainPreset {
        slug: "java",
        label: "Java / JVM",
        description: "OpenJDK 21 with Maven and Gradle",
        packages: &["openjdk-21-jdk", "maven", "gradle"],
        install: &[],
        environment: &[("JAVA_HOME", "/usr/lib/jvm/java-21-openjdk-amd64")],
        requires: &[],
        update: &[],
    },
    ToolchainPreset {
        slug: "ml",
        label: "ML / Data",
        description: "Python and uv with OpenBLAS, no frameworks preinstalled",
        packages: &[
            "python3",
            "python3-pip",
            "python3-venv",
            "python3-dev",
            "build-essential",
            "pkg-config",
            "libopenblas-dev",
        ],
        install: UV_INSTALL,
        environment: UV_ENVIRONMENT,
        requires: &[],
        update: UV_UPDATE,
    },
];

/// Find a built-in config by slug.
pub fn find(slug: &str) -> Option<&'static ToolchainPreset> {
    PRESETS.iter().find(|preset| preset.slug == slug)
}

/// Every built-in slug, in display order.
pub fn slugs() -> impl Iterator<Item = &'static str> {
    PRESETS.iter().map(|preset| preset.slug)
}

/// Resolve hard dependencies and return presets in installation order.
///
/// Missing dependencies are inserted implicitly (`svelte` pulls in `node`).
/// Independent presets keep their requested order; duplicates are collapsed.
pub fn resolve_order(slugs: &[&str]) -> Result<Vec<&'static ToolchainPreset>> {
    let ordered = resolve_slug_order(slugs, &|slug| find(slug).map(|preset| preset.requires))?;
    Ok(ordered
        .iter()
        .filter_map(|slug| find(slug))
        .collect::<Vec<_>>())
}

/// Topological resolver shared with the cycle test.
fn resolve_slug_order(
    slugs: &[&str],
    requires_of: &dyn Fn(&str) -> Option<&'static [&'static str]>,
) -> Result<Vec<String>> {
    let mut ordered = Vec::new();
    let mut visiting = HashSet::new();
    let mut done = HashSet::new();
    for slug in slugs {
        visit(slug, requires_of, &mut ordered, &mut visiting, &mut done)?;
    }
    Ok(ordered)
}

fn visit(
    slug: &str,
    requires_of: &dyn Fn(&str) -> Option<&'static [&'static str]>,
    ordered: &mut Vec<String>,
    visiting: &mut HashSet<String>,
    done: &mut HashSet<String>,
) -> Result<()> {
    if done.contains(slug) {
        return Ok(());
    }
    if !visiting.insert(slug.to_string()) {
        bail!("profile dependency cycle involving '{slug}'");
    }
    let requires = requires_of(slug).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown profile config '{slug}'; available configs: {}",
            slugs().collect::<Vec<_>>().join(", ")
        )
    })?;
    for required in requires {
        visit(required, requires_of, ordered, visiting, done)?;
    }
    visiting.remove(slug);
    done.insert(slug.to_string());
    ordered.push(slug.to_string());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Harness, safe_package_name};

    #[test]
    fn preset_slugs_are_unique_valid_and_do_not_shadow_harnesses() {
        let mut seen = HashSet::new();
        for preset in PRESETS {
            assert!(seen.insert(preset.slug), "duplicate slug {}", preset.slug);
            assert!(
                crate::safe_profile_name(preset.slug),
                "invalid slug {:?}",
                preset.slug
            );
            assert!(!preset.label.is_empty());
            assert!(!preset.description.is_empty());
            for harness in Harness::ALL {
                assert_ne!(
                    preset.slug,
                    harness.slug(),
                    "preset {} collides with a harness slug",
                    preset.slug
                );
            }
        }
    }

    #[test]
    fn preset_packages_are_valid_apt_names() {
        for preset in PRESETS {
            for package in preset.packages {
                assert!(safe_package_name(package), "{}: {package:?}", preset.slug);
            }
            for (name, value) in preset.environment {
                assert!(!name.is_empty(), "{}: empty env name", preset.slug);
                assert!(
                    name.chars()
                        .all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_'),
                    "{}: invalid env name {name:?}",
                    preset.slug
                );
                assert!(!value.is_empty(), "{}: empty value for {name}", preset.slug);
            }
        }
    }

    #[test]
    fn preset_update_commands_are_single_line_and_match_the_expected_tools() {
        for preset in PRESETS {
            for command in preset.update {
                assert!(!command.trim().is_empty(), "{}", preset.slug);
                assert!(!command.contains(['\n', '\r']), "{}", preset.slug);
            }
        }
        assert!(
            find("rust")
                .unwrap()
                .update
                .iter()
                .any(|c| c.contains("rustup update stable"))
        );
        assert_eq!(find("python").unwrap().update, &["uv self update"]);
        assert_eq!(find("ml").unwrap().update, &["uv self update"]);
        assert!(
            find("svelte")
                .unwrap()
                .update
                .iter()
                .any(|c| c.contains("npm install --global"))
        );
        for slug in ["node", "go", "cpp", "java"] {
            assert!(find(slug).unwrap().update.is_empty(), "{slug}");
        }
    }

    #[test]
    fn dependencies_are_inserted_before_their_dependents() {
        let order: Vec<_> = resolve_order(&["svelte"]).unwrap();
        let slugs: Vec<_> = order.iter().map(|preset| preset.slug).collect();
        assert_eq!(slugs, vec!["node", "svelte"]);
    }

    #[test]
    fn independent_order_is_stable_and_duplicates_collapse() {
        let slugs: Vec<_> = resolve_order(&["rust", "node", "rust"])
            .unwrap()
            .iter()
            .map(|preset| preset.slug)
            .collect();
        assert_eq!(slugs, vec!["rust", "node"]);
    }

    #[test]
    fn unknown_names_are_hard_errors_with_the_available_list() {
        let err = resolve_order(&["zig"]).unwrap_err().to_string();
        assert!(err.contains("unknown profile config 'zig'"), "{err}");
        assert!(err.contains("rust"), "{err}");
        assert!(err.contains("ml"), "{err}");
    }

    #[test]
    fn cycles_are_detected() {
        const A: &[&str] = &["b"];
        const B: &[&str] = &["a"];
        let requires = |slug: &str| -> Option<&'static [&'static str]> {
            match slug {
                "a" => Some(A),
                "b" => Some(B),
                _ => None,
            }
        };
        let err = resolve_slug_order(&["a"], &requires)
            .unwrap_err()
            .to_string();
        assert!(err.contains("cycle"), "{err}");
        assert!(err.contains('a') || err.contains('b'), "{err}");
    }
}
