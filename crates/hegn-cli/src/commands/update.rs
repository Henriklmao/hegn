//! `hegn update` handlers: local status, online checks, apply and rollback,
//! plus the stderr-only attach hint printed when guest updates are pending.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use hegn_agent::update::{ApplyOutcome as StoredApplyOutcome, CheckSource, UpdateState};
use hegn_config::Config;
use hegn_config::updates::EffectiveUpdates;
use hegn_config::vm::VmStore;
use hegn_diagnostics::host_tools::{self, HostToolStatus, HostToolsReport};
use hegn_images::BaseImageFreshness;
use hegn_vm::manager::VmManager;
use hegn_vm::manager::update::{UpdateCheckOutcome, UpdateStatus};

use crate::args::UpdateCommands;
use crate::output::human_size;

/// Dispatch `hegn update` subcommands.
pub(crate) fn update_command(command: UpdateCommands, config: Config, json: bool) -> Result<i32> {
    match command {
        UpdateCommands::Status { vm } => update_status_command(vm.as_deref(), config, json),
        UpdateCommands::Check { vm, all: _ } => update_check_command(vm.as_deref(), config, json),
        UpdateCommands::Apply {
            vm,
            category,
            security_only,
            major,
            dry_run,
            yes,
        } => {
            let _ = (vm, category, security_only, major, dry_run, yes);
            bail!("hegn update apply is not implemented yet")
        }
        UpdateCommands::Rollback { vm, yes } => {
            let _ = (vm, yes);
            bail!("hegn update rollback is not implemented yet")
        }
    }
}

fn policy_json(effective: &EffectiveUpdates) -> Value {
    json!({
        "mode": effective.mode,
        "check_interval_hours": effective.check_interval_hours,
        "prompt_on_attach": effective.prompt_on_attach,
        "backup": effective.backup,
        "backup_keep": effective.backup_keep,
        "allow_major": effective.allow_major,
    })
}

fn policy_label(effective: &EffectiveUpdates) -> String {
    format!(
        "mode={} check_interval={}h prompt_on_attach={} backup={} keep={} allow_major={}",
        effective.mode.as_str(),
        effective.check_interval_hours,
        if effective.prompt_on_attach {
            "yes"
        } else {
            "no"
        },
        effective.backup.as_str(),
        effective.backup_keep,
        if effective.allow_major { "yes" } else { "no" },
    )
}

fn base_image_label(freshness: BaseImageFreshness) -> &'static str {
    match freshness {
        BaseImageFreshness::Current => "current",
        BaseImageFreshness::Outdated => "outdated (Rebuild empfohlen)",
        BaseImageFreshness::Unknown => "unbekannt",
    }
}

fn source_label(source: CheckSource) -> &'static str {
    match source {
        CheckSource::Start => "start",
        CheckSource::Idle => "idle",
        CheckSource::Manual => "manual",
    }
}

fn stored_result_label(result: StoredApplyOutcome) -> &'static str {
    match result {
        StoredApplyOutcome::Failed => "failed",
        StoredApplyOutcome::Ok => "ok",
        StoredApplyOutcome::RolledBack => "rolled-back",
    }
}

fn state_lines(state: &UpdateState) -> Vec<String> {
    let mut lines = Vec::new();
    match state.checked_at {
        Some(at) => {
            let source = state.source.map(source_label).unwrap_or("unknown");
            lines.push(format!("last check   {} ({source})", at.to_rfc3339()));
        }
        None => lines.push("last check   never".into()),
    }
    if let Some(reason) = &state.reason {
        lines.push(format!("reason       {reason}"));
    }

    let entries = &state.entries;
    let mut pending = false;
    for harness in &entries.harness {
        if harness.available.is_empty() {
            continue;
        }
        pending = true;
        let mut flags = String::new();
        if harness.major {
            flags.push_str(" (major; pass --major)");
        }
        if harness.manual_only {
            flags.push_str(" (manual)");
        }
        lines.push(format!(
            "harness      {} {} -> {}{flags}",
            harness.name, harness.current, harness.available
        ));
    }
    let packages = &entries.packages;
    if packages.security > 0 || packages.regular > 0 {
        pending = true;
        let names = if packages.names.is_empty() {
            String::new()
        } else {
            format!(": {}", packages.names.join(", "))
        };
        lines.push(format!(
            "packages     {} security, {} regular{names}",
            packages.security, packages.regular
        ));
    }
    for toolchain in &entries.toolchains {
        if !toolchain.available {
            continue;
        }
        pending = true;
        let versions = match (&toolchain.current, &toolchain.latest) {
            (Some(current), Some(latest)) => format!(" {current} -> {latest}"),
            (None, Some(latest)) => format!(" -> {latest}"),
            (Some(current), None) => format!(" {current}"),
            (None, None) => String::new(),
        };
        lines.push(format!("toolchain    {}{versions}", toolchain.slug));
    }
    if !pending {
        lines.push("updates      none".into());
    }

    if let Some(last) = &state.last_apply {
        let selection = if last.selection.is_empty() {
            "-".to_string()
        } else {
            last.selection
                .iter()
                .map(|category| category.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let backup = last.backup.as_deref().unwrap_or("-");
        lines.push(format!(
            "last apply   {} {} [{selection}] backup={backup}",
            last.at.to_rfc3339(),
            stored_result_label(last.result),
        ));
    }
    lines
}

fn status_json(status: &UpdateStatus, host_report: Option<&HostToolsReport>) -> Value {
    json!({
        "vm": status.vm,
        "running": status.running,
        "policy": policy_json(&status.effective),
        "state": &status.state,
        "backups": &status.backups,
        "base_image": {
            "status": status.base_image.as_str(),
            "note": status.base_image_note,
        },
        "host_tools": host_report,
    })
}

fn print_status_human(status: &UpdateStatus) {
    println!(
        "VM '{}' ({})",
        status.vm,
        if status.running { "running" } else { "stopped" }
    );
    println!("  policy       {}", policy_label(&status.effective));
    println!("  base image   {}", base_image_label(status.base_image));
    for line in state_lines(&status.state) {
        println!("  {line}");
    }
    if status.backups.is_empty() {
        println!("  backups      none");
    } else {
        println!("  backups      {}", status.backups.len());
        for backup in &status.backups {
            println!(
                "    {}  {}  {}",
                backup.path.display(),
                backup.created_at.to_rfc3339(),
                human_size(backup.size_bytes)
            );
        }
    }
}

fn host_tool_line(tool: &HostToolStatus) -> String {
    let installed = tool.installed.as_deref().unwrap_or("unknown");
    let available = tool.available.as_deref().unwrap_or("unknown");
    let mut origin = Vec::new();
    if let Some(package) = &tool.package {
        origin.push(format!("package {package}"));
    }
    if let Some(manager) = tool.manager {
        origin.push(manager.label().to_string());
    }
    let origin = if origin.is_empty() {
        String::new()
    } else {
        format!(" ({})", origin.join(", "))
    };
    format!("{} {installed} -> {available}{origin}", tool.name)
}

fn print_host_tools(report: Option<&HostToolsReport>) {
    let Some(report) = report else {
        println!("Host tools   not checked (run `hegn update check`)");
        return;
    };
    let updates: Vec<&HostToolStatus> = report
        .tools
        .iter()
        .filter(|tool| tool.available.is_some())
        .collect();
    if updates.is_empty() {
        println!(
            "Host tools   up to date (checked {})",
            report.checked_at.to_rfc3339()
        );
        return;
    }
    println!(
        "Host tools   {} update(s) available (checked {})",
        updates.len(),
        report.checked_at.to_rfc3339()
    );
    for tool in updates {
        println!("  {}", host_tool_line(tool));
    }
}

fn update_status_command(vm: Option<&str>, config: Config, json: bool) -> Result<i32> {
    let store = VmStore::new(&config);
    let vms = match vm {
        Some(name) => vec![
            store
                .load(name)
                .with_context(|| format!("unknown VM '{name}'"))?,
        ],
        None => store.list()?,
    };
    let host_report = host_tools::load_cached(&config);

    if vms.is_empty() {
        if json {
            println!("[]");
        } else {
            println!("No VMs. Create one with: hegn vm create <name>");
            print_host_tools(host_report.as_ref());
        }
        return Ok(0);
    }

    let mut statuses = Vec::with_capacity(vms.len());
    for vm in vms {
        let manager = VmManager::new(config.clone(), vm)?;
        statuses.push(manager.update_status()?);
    }

    if json {
        if vm.is_some() && statuses.len() == 1 {
            println!(
                "{}",
                serde_json::to_string_pretty(&status_json(&statuses[0], host_report.as_ref()))?
            );
        } else {
            let values: Vec<Value> = statuses
                .iter()
                .map(|status| status_json(status, host_report.as_ref()))
                .collect();
            println!("{}", serde_json::to_string_pretty(&values)?);
        }
    } else {
        for (index, status) in statuses.iter().enumerate() {
            if index > 0 {
                println!();
            }
            print_status_human(status);
        }
        println!();
        print_host_tools(host_report.as_ref());
    }
    Ok(0)
}

fn check_json(
    vm: &str,
    outcome: &UpdateCheckOutcome,
    host_report: Option<&HostToolsReport>,
) -> Value {
    json!({
        "vm": vm,
        "helper_ready": outcome.helper_ready,
        "message": outcome.message,
        "state": &outcome.state,
        "host_tools": host_report,
    })
}

fn update_check_command(vm: Option<&str>, config: Config, json: bool) -> Result<i32> {
    let host_report = match host_tools::refresh(&config) {
        Ok(report) => Some(report),
        Err(error) => {
            eprintln!("warning: failed to refresh host tools: {error:#}");
            host_tools::load_cached(&config)
        }
    };

    let store = VmStore::new(&config);
    let explicit = vm.is_some();
    let vms = match vm {
        Some(name) => vec![
            store
                .load(name)
                .with_context(|| format!("unknown VM '{name}'"))?,
        ],
        None => store.list()?,
    };
    if vms.is_empty() && !json {
        println!("No VMs. Create one with: hegn vm create <name>");
        print_host_tools(host_report.as_ref());
        return Ok(0);
    }

    let mut values = Vec::new();
    let mut failed = false;
    let mut checked = 0usize;
    for vm in vms {
        let manager = VmManager::new(config.clone(), vm.clone())?;
        if !manager.is_running() {
            if explicit {
                bail!("VM '{}' is not running; start it first", vm.name);
            }
            eprintln!("hegn: skipping stopped VM '{}'", vm.name);
            continue;
        }
        let mut progress = |line: &str| {
            if !json {
                eprintln!("hegn: {line}");
            }
        };
        let outcome = match manager.update_check_with_progress(CheckSource::Manual, &mut progress) {
            Ok(outcome) => outcome,
            Err(error) => {
                if explicit {
                    return Err(error);
                }
                eprintln!("hegn: update check failed for VM '{}': {error:#}", vm.name);
                failed = true;
                continue;
            }
        };
        checked += 1;
        if !outcome.helper_ready
            && let Some(message) = &outcome.message
        {
            eprintln!("hegn: warning: {}: {message}", vm.name);
        }
        if json {
            values.push(check_json(&vm.name, &outcome, host_report.as_ref()));
        } else {
            println!("VM '{}' update check", vm.name);
            if let Some(message) = &outcome.message {
                println!("  message      {message}");
            }
            for line in state_lines(&outcome.state) {
                println!("  {line}");
            }
        }
    }

    if json {
        println!("{}", serde_json::to_string_pretty(&values)?);
    } else {
        if checked == 0 && !explicit {
            println!("No running VMs to check.");
        } else if checked > 0 {
            println!();
            print_host_tools(host_report.as_ref());
        }
    }
    Ok(if failed { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::config;
    use hegn_config::Harness;
    use hegn_config::vm::VmConfig;

    #[test]
    fn status_json_on_empty_config_is_empty_array() {
        let (_dir, config) = config();
        // Just verify it does not fail and touches no VM/network.
        assert_eq!(
            update_command(UpdateCommands::Status { vm: None }, config, true).unwrap(),
            0
        );
    }

    #[test]
    fn status_json_on_stopped_vm_contains_policy_state_and_host_tools() {
        let (_dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(
                &config,
                "demo",
                Some(Harness::Shell),
            ))
            .unwrap();
        let status = VmManager::new(config.clone(), VmStore::new(&config).load("demo").unwrap())
            .unwrap()
            .update_status()
            .unwrap();
        let value = status_json(&status, None);
        assert_eq!(value["vm"], "demo");
        assert_eq!(value["running"], false);
        assert_eq!(value["policy"]["mode"], "prompt");
        assert_eq!(value["policy"]["check_interval_hours"], 24);
        assert_eq!(value["policy"]["backup"], "reflink");
        assert_eq!(value["base_image"]["status"], "unknown");
        assert!(value["backups"].as_array().unwrap().is_empty());
        assert!(value["state"]["entries"].is_object());

        assert_eq!(
            update_command(
                UpdateCommands::Status {
                    vm: Some("demo".into())
                },
                config,
                true
            )
            .unwrap(),
            0
        );
    }

    #[test]
    fn status_rejects_unknown_vm() {
        let (_dir, config) = config();
        let err = update_command(
            UpdateCommands::Status {
                vm: Some("missing".into()),
            },
            config,
            true,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("unknown VM 'missing'"), "{err}");
    }

    #[test]
    fn check_on_explicit_stopped_vm_fails_cleanly() {
        let (_dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(
                &config,
                "demo",
                Some(Harness::Shell),
            ))
            .unwrap();
        let err = update_command(
            UpdateCommands::Check {
                vm: Some("demo".into()),
                all: false,
            },
            config,
            false,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(err, "VM 'demo' is not running; start it first");
    }
}
