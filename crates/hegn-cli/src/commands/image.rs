//! `hegn images` handlers for printing, downloading and verifying the pinned
//! upstream VM assets.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use serde_json::{Value, json};

use hegn_config::Config;
use hegn_images as images;
use hegn_images::AssetStatus;
use hegn_images::{ImagePinUpdate, ImageUpdatePlan, PinState};

use crate::args::ImageCommands;
use crate::output::human_size;

pub(crate) fn image_command(command: ImageCommands, config: Config, json: bool) -> Result<i32> {
    match command {
        ImageCommands::Download {
            force,
            allow_unverified,
        } => {
            let assets = images::download_all(&config, force, allow_unverified)?;
            print_assets(&assets, json)?;
            Ok(0)
        }
        ImageCommands::Status => {
            print_assets(&images::status(&config), json)?;
            Ok(0)
        }
        ImageCommands::Verify => {
            let mut results = Vec::new();
            let mut failed = false;
            for asset in images::status(&config) {
                let result = if !asset.exists {
                    Err("missing".to_string())
                } else {
                    images::verify_file(&asset.path, &asset.sha256)
                        .map(|_| ())
                        .map_err(|err| err.to_string())
                };
                if result.is_err() {
                    failed = true;
                }
                results.push(serde_json::json!({
                    "name": asset.name,
                    "path": asset.path,
                    "sha256": asset.sha256,
                    "ok": result.is_ok(),
                    "error": result.err(),
                }));
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&results)?);
            } else {
                for result in &results {
                    let ok = result["ok"].as_bool().unwrap_or(false);
                    println!(
                        "{} {:<8} {}",
                        if ok { "✓" } else { "✗" },
                        result["name"].as_str().unwrap_or("asset"),
                        result["path"].as_str().unwrap_or("")
                    );
                    if let Some(error) = result["error"].as_str() {
                        println!("  {error}");
                    }
                }
            }
            Ok(if failed { 1 } else { 0 })
        }
        ImageCommands::Update {
            check,
            no_download,
            yes,
        } => update_image_pins(config, Config::config_path(), check, no_download, yes, json),
    }
}

fn short_text(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        value.to_string()
    } else {
        let mut out: String = value.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn short_sha(sha256: &str) -> String {
    sha256.chars().take(12).collect()
}

fn current_pin_label(item: &ImagePinUpdate) -> String {
    format!(
        "{} (sha {})",
        short_text(&item.current_url, 44),
        short_sha(&item.current_sha256)
    )
}

fn target_pin_label(item: &ImagePinUpdate) -> String {
    let Some(url) = &item.target_url else {
        return "-".to_string();
    };
    let sha = item
        .target_sha256
        .as_deref()
        .map(short_sha)
        .unwrap_or_default();
    let mut out = format!("{} (sha {sha}", short_text(url, 44));
    if let Some(path) = &item.target_path {
        out.push_str(&format!("; {}", path.display()));
    }
    if let Some(format) = item.target_format {
        out.push_str(&format!("; {}", format.as_str()));
    }
    out.push(')');
    out
}

fn pin_state_label(state: PinState) -> &'static str {
    match state {
        PinState::Current => "current",
        PinState::Outdated => "outdated",
        PinState::Customized => "customized",
    }
}

fn image_plan_table(plan: &ImageUpdatePlan) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "{:<8} {:<10} {:<49} TARGET",
        "ASSET", "STATE", "CURRENT"
    );
    for item in &plan.items {
        let _ = writeln!(
            out,
            "{:<8} {:<10} {:<49} {}",
            item.asset,
            pin_state_label(item.state),
            current_pin_label(item),
            target_pin_label(item)
        );
        if let Some(target_path) = &item.target_path
            && target_path != &item.current_path
        {
            let _ = writeln!(
                out,
                "  changed path: {} -> {}",
                item.current_path.display(),
                target_path.display()
            );
        }
    }
    out
}

fn plan_json(
    plan: &ImageUpdatePlan,
    written: bool,
    backup: Option<&Path>,
    path: &Path,
    assets: Option<&[AssetStatus]>,
) -> Value {
    json!({
        "changed": plan.changed,
        "written": written,
        "backup": backup,
        "path": path,
        "items": &plan.items,
        "assets": assets,
    })
}

fn update_image_pins(
    config: Config,
    config_path: PathBuf,
    check: bool,
    no_download: bool,
    yes: bool,
    json: bool,
) -> Result<i32> {
    let plan = images::plan(&config);
    if !json {
        print!("{}", image_plan_table(&plan));
    }
    if check {
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&plan_json(&plan, false, None, &config_path, None))?
            );
        }
        return Ok(0);
    }

    let mut written = false;
    let mut backup = None;
    let outcome_config;
    if plan.changed {
        if !yes {
            if json || !std::io::stdin().is_terminal() {
                bail!("confirmation required; pass --yes to update image pins non-interactively");
            }
            eprintln!("note: rewriting config.toml may drop comments; a backup is created first.");
            if !super::vm::confirm(json, "Update image pins in config.toml?", "--yes")? {
                println!("Cancelled.");
                return Ok(0);
            }
        } else {
            eprintln!("note: rewriting config.toml may drop comments; a backup is created first.");
        }
        let outcome = images::update::write_plan(&plan, &config_path)?;
        written = outcome.written;
        backup = outcome.backup;
        if !json {
            if let Some(path) = &backup {
                println!("Backup: {}", path.display());
            }
            println!("Updated {}", outcome.path.display());
        }
        outcome_config = outcome.config;
    } else {
        outcome_config = plan.updated_config.clone();
        if !json {
            println!("image pins are up to date");
        }
    }

    let assets = if no_download {
        None
    } else {
        let assets = images::download_all(&outcome_config, false, false)?;
        if !json {
            print_assets(&assets, false)?;
        }
        Some(assets)
    };

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&plan_json(
                &plan,
                written,
                backup.as_deref(),
                &config_path,
                assets.as_deref()
            ))?
        );
    }
    Ok(0)
}

fn print_assets(assets: &[AssetStatus], json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(assets)?);
        return Ok(());
    }
    println!("{:<8} {:<8} {:>12}  PATH", "NAME", "STATE", "SIZE");
    for asset in assets {
        println!(
            "{:<8} {:<8} {:>12}  {}",
            asset.name,
            if asset.exists { "present" } else { "missing" },
            asset
                .size_bytes
                .map(human_size)
                .unwrap_or_else(|| "-".into()),
            asset.path.display()
        );
    }
    if assets.iter().any(AssetStatus::missing) {
        println!("\nDownload with: hegn images download");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::config;

    #[test]
    fn image_status_and_missing_verify() {
        let (dir, mut config) = config();
        config.kernel_image = dir.path().join("missing-kernel");
        config.rootfs_image = dir.path().join("missing-rootfs");
        assert_eq!(
            image_command(ImageCommands::Status, config.clone(), true).unwrap(),
            0
        );
        // Missing images are a verification failure, not a pass.
        assert_eq!(
            image_command(ImageCommands::Verify, config, true).unwrap(),
            1
        );
    }
    #[test]
    fn image_update_check_reports_current_pins_without_writing() {
        let (dir, config) = config();
        let plan = images::plan(&config);
        assert!(!plan.changed);
        assert!(
            plan.items
                .iter()
                .all(|item| item.state == PinState::Current)
        );
        let value = plan_json(&plan, false, None, &dir.path().join("config.toml"), None);
        assert_eq!(value["changed"], false);
        assert_eq!(value["written"], false);
        assert_eq!(value["items"].as_array().unwrap().len(), 2);

        let config_path = dir.path().join("hegn/config.toml");
        assert_eq!(
            update_image_pins(config, config_path.clone(), true, true, false, true).unwrap(),
            0
        );
        assert!(!config_path.exists(), "--check must not write config.toml");
        assert!(
            !config_path.parent().unwrap().exists(),
            "--check must not create the config directory"
        );
    }

    #[test]
    fn customized_pins_are_reported_and_left_untouched_by_check() {
        let (dir, mut config) = config();
        config.rootfs_url = "https://example.invalid/custom-rootfs".into();
        config.rootfs_sha256 = "a".repeat(64);
        let plan = images::plan(&config);
        assert!(!plan.changed);
        let rootfs = plan
            .items
            .iter()
            .find(|item| item.asset == "rootfs")
            .unwrap();
        assert_eq!(rootfs.state, PinState::Customized);
        let kernel = plan
            .items
            .iter()
            .find(|item| item.asset == "kernel")
            .unwrap();
        assert_eq!(kernel.state, PinState::Current);

        let config_path = dir.path().join("config.toml");
        let original = b"# hand-written config\n";
        std::fs::write(&config_path, original).unwrap();
        assert_eq!(
            update_image_pins(config, config_path.clone(), true, true, false, true).unwrap(),
            0
        );
        assert_eq!(std::fs::read(&config_path).unwrap(), original);
    }

    #[test]
    fn outdated_plan_table_renders_targets_and_changed_paths() {
        let current = hegn_config::pins::current_pin();
        const OLD_SHA: &str = "1111111111111111111111111111111111111111111111111111111111111111";
        let old = hegn_config::pins::PinRecord {
            arch: current.arch,
            kernel_version: "old",
            kernel_artifact: "vmlinux-old",
            kernel_url: "https://example.invalid/old-kernel",
            kernel_sha256: OLD_SHA,
            rootfs_version: "old",
            rootfs_artifact: "rootfs-old.raw",
            rootfs_url: "https://example.invalid/old-rootfs.raw",
            rootfs_sha256: OLD_SHA,
            rootfs_format: hegn_config::RootfsFormat::Raw,
        };
        let images_dir = Path::new("/images");
        let config = Config {
            kernel_url: old.kernel_url.into(),
            kernel_sha256: old.kernel_sha256.into(),
            kernel_image: images_dir.join(old.kernel_artifact),
            rootfs_url: old.rootfs_url.into(),
            rootfs_sha256: old.rootfs_sha256.into(),
            rootfs_image: images_dir.join(old.rootfs_artifact),
            rootfs_format: old.rootfs_format,
            ..Config::default()
        };

        let plan =
            images::update::plan_with(&config, &current, std::slice::from_ref(&old), images_dir);
        assert!(plan.changed);
        let table = image_plan_table(&plan);
        assert!(table.contains("outdated"), "{table}");
        assert!(table.contains("rootfs"), "{table}");
        assert!(
            table.contains("changed path: /images/rootfs-old.raw -> /images/"),
            "{table}"
        );
        assert!(table.contains("qcow2"), "{table}");
    }
}
