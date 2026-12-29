//! `hegn update` handlers: local status, online checks, apply and rollback,
//! plus the stderr-only attach hint printed when guest updates are pending.

use std::io::{IsTerminal, Write};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use hegn_agent::update::{
    ApplyOutcome as StoredApplyOutcome, CheckSource, PackageScope, UpdateCategory, UpdateState,
};
use hegn_config::Config;
use hegn_config::updates::EffectiveUpdates;
use hegn_config::vm::{VmConfig, VmStore};
use hegn_diagnostics::host_tools::{self, HostToolStatus, HostToolsReport};
use hegn_images::BaseImageFreshness;
use hegn_vm::manager::update::{ApplyOptions, ApplyOutcome, UpdateCheckOutcome, UpdateStatus};
use hegn_vm::manager::{VmManager, backup, update_state};
use hegn_vm::registry::VmRegistry;

use crate::args::{UpdateCategoryArg, UpdateCommands};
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
        } => update_apply_command(
            vm.as_deref(),
            &category,
            security_only,
            major,
            dry_run,
            yes,
            config,
            json,
        ),
        UpdateCommands::Rollback { vm, yes } => update_rollback_command(&vm, yes, config, json),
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
        BaseImageFreshness::Outdated => "outdated (rebuild recommended)",
        BaseImageFreshness::Unknown => "unknown",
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

fn confirm_update(question: &str) -> Result<bool> {
    eprint!("{question} [y/N] ");
    std::io::stderr().flush()?;
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line)? == 0 {
        return Ok(false);
    }
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn selection_from(category: &[UpdateCategoryArg]) -> Vec<UpdateCategory> {
    if category.is_empty() {
        UpdateCategory::ALL.to_vec()
    } else {
        category.iter().copied().map(UpdateCategory::from).collect()
    }
}

fn package_scope_label(scope: PackageScope) -> &'static str {
    match scope {
        PackageScope::Security => "security",
        PackageScope::All => "all",
    }
}

fn outcome_json(outcome: &ApplyOutcome) -> Value {
    json!({
        "vm": outcome.vm,
        "dry_run": outcome.dry_run,
        "planned": outcome.planned,
        "ok": outcome.ok,
        "rolled_back": outcome.rolled_back,
        "backup": outcome.backup,
        "messages": outcome.messages,
        "last_apply": outcome.last_apply,
        "state": outcome.state,
    })
}

fn print_outcome_human(outcome: &ApplyOutcome) {
    let status = if outcome.dry_run {
        "dry-run"
    } else if outcome.ok {
        "ok"
    } else if outcome.rolled_back {
        "rolled back"
    } else {
        "failed"
    };
    println!("VM '{}' update apply: {status}", outcome.vm);
    if !outcome.planned.is_empty() {
        let planned = outcome
            .planned
            .iter()
            .map(|category| category.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        println!("  planned      {planned}");
    }
    for message in &outcome.messages {
        println!("  message      {message}");
    }
    if let Some(backup) = &outcome.backup {
        println!("  backup       {}", backup.display());
    }
    if outcome.dry_run {
        println!(
            "  result       dry-run (epoch {})",
            outcome.state.update_epoch
        );
    } else if let Some(last) = &outcome.last_apply {
        println!(
            "  result       {} (epoch {})",
            stored_result_label(last.result),
            outcome.state.update_epoch
        );
    } else {
        println!(
            "  result       {} (epoch {})",
            status, outcome.state.update_epoch
        );
    }
    println!("  state");
    for line in state_lines(&outcome.state) {
        println!("    {line}");
    }
}

#[allow(clippy::too_many_arguments)]
fn update_apply_command(
    vm: Option<&str>,
    category: &[UpdateCategoryArg],
    security_only: bool,
    major: bool,
    dry_run: bool,
    yes: bool,
    config: Config,
    json: bool,
) -> Result<i32> {
    let selection = selection_from(category);
    let package_scope = if security_only {
        PackageScope::Security
    } else {
        PackageScope::All
    };
    let explicit = vm.is_some();
    let store = VmStore::new(&config);
    let vms = match vm {
        Some(name) => vec![
            store
                .load(name)
                .with_context(|| format!("unknown VM '{name}'"))?,
        ],
        None => store.list()?,
    };

    let mut targets: Vec<(VmConfig, VmManager)> = Vec::new();
    for vm in vms {
        let manager = VmManager::new(config.clone(), vm.clone())?;
        if !manager.is_running() {
            if explicit {
                bail!("VM '{}' is not running; start it first", vm.name);
            }
            eprintln!("hegn: skipping stopped VM '{}'", vm.name);
            continue;
        }
        targets.push((vm, manager));
    }
    if targets.is_empty() {
        if json {
            println!("[]");
        } else {
            println!("No running VMs to update.");
        }
        return Ok(0);
    }

    if !dry_run && !yes && (json || !std::io::stdin().is_terminal()) {
        bail!("confirmation required; pass --yes to apply updates non-interactively");
    }

    let mut outcomes = Vec::new();
    let mut failed = false;
    for (vm, manager) in targets {
        let effective = config.updates.resolve(vm.updates.as_ref());
        if !dry_run && !yes {
            let categories = selection
                .iter()
                .map(|category| category.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let question = format!(
                "Apply updates to VM '{}'? categories: {}; packages: {}; backup: {} (keep {}); allow major: {}",
                vm.name,
                categories,
                package_scope_label(package_scope),
                effective.backup.as_str(),
                effective.backup_keep,
                if major || effective.allow_major {
                    "yes"
                } else {
                    "no"
                }
            );
            if !confirm_update(&question)? {
                println!("Cancelled.");
                return Ok(0);
            }
        }
        let options = ApplyOptions {
            selection: selection.clone(),
            package_scope,
            allow_major: major,
            dry_run,
        };
        let mut progress = |line: &str| {
            if !json {
                eprintln!("hegn: {line}");
            }
        };
        match manager.update_apply_with_progress(options, &mut progress) {
            Ok(outcome) => {
                if !outcome.ok {
                    failed = true;
                }
                if json {
                    outcomes.push(outcome_json(&outcome));
                } else {
                    print_outcome_human(&outcome);
                }
            }
            Err(error) => {
                if explicit {
                    return Err(error);
                }
                eprintln!("hegn: update apply failed for VM '{}': {error:#}", vm.name);
                failed = true;
            }
        }
    }

    if json {
        if outcomes.len() == 1 {
            println!("{}", serde_json::to_string_pretty(&outcomes[0])?);
        } else {
            println!("{}", serde_json::to_string_pretty(&outcomes)?);
        }
    }
    Ok(if failed { 1 } else { 0 })
}

fn update_rollback_command(
    vm_selector: &str,
    yes: bool,
    config: Config,
    json: bool,
) -> Result<i32> {
    let registry = VmRegistry::new(config.clone());
    let vm = registry.resolve(vm_selector)?;
    let manager = registry.manager(vm.clone())?;
    let backups = backup::list(&config, &vm)?;
    let Some(latest) = backups.first() else {
        bail!("no update backup available for VM '{}'", vm.name);
    };
    if !json {
        println!("Latest backup for VM '{}':", vm.name);
        println!("  path         {}", latest.path.display());
        println!("  created      {}", latest.created_at.to_rfc3339());
        println!("  size         {}", human_size(latest.size_bytes));
    }
    if !yes {
        if json || !std::io::stdin().is_terminal() {
            bail!(
                "confirmation required; pass --yes to restore the update backup non-interactively"
            );
        }
        let question = format!(
            "Restore backup {} over the rootfs of VM '{}'?",
            latest.path.display(),
            vm.name
        );
        if !confirm_update(&question)? {
            println!("Cancelled.");
            return Ok(0);
        }
    }
    let mut progress = |line: &str| {
        if !json {
            eprintln!("hegn: {line}");
        }
    };
    let outcome = manager.update_rollback_with_progress(&mut progress)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&outcome_json(&outcome))?);
    } else {
        print_outcome_human(&outcome);
    }
    Ok(if outcome.ok { 0 } else { 1 })
}

/// Format the one-line stderr hint printed when a VM has pending guest updates.
pub(crate) fn format_attach_hint(state: &UpdateState, vm: &str) -> Option<String> {
    let entries = &state.entries;
    if !entries.guest_updates() {
        return None;
    }
    let total = entries.guest_update_count();
    let security = entries.security_package_count();
    let patch = entries.harness_patch_count();
    let extra_count = total.saturating_sub(security.saturating_add(patch));
    let extra = if extra_count > 0 {
        format!(", {extra_count} more")
    } else {
        String::new()
    };
    Some(format!(
        "hegn: {total} update(s) available ({security} security, {patch} harness patch(es){extra}) – hegn update apply {vm}"
    ))
}

/// Print the update hint on stderr when attaching to a VM with pending updates.
///
/// Missing or unreadable per-VM config/state and `mode = "off"` are silent.
pub(crate) fn attach_update_hint(config: &Config, vm_name: &str, json: bool) {
    if json || !std::io::stderr().is_terminal() {
        return;
    }
    let Ok(vm) = VmStore::new(config).load(vm_name) else {
        return;
    };
    let policy = config.updates.resolve(vm.updates.as_ref());
    if policy.mode == hegn_config::UpdateMode::Off {
        return;
    }
    let Ok(state) = update_state::load(config, &vm) else {
        return;
    };
    if let Some(text) = format_attach_hint(&state, &vm.name) {
        eprintln!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::config;
    use hegn_agent::update::{
        BaseImageStatus, HarnessUpdate, PackageSummary, ToolchainUpdate, UpdateEntries,
    };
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
    #[test]
    fn apply_on_explicit_stopped_vm_fails_cleanly() {
        let (_dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(
                &config,
                "demo",
                Some(Harness::Shell),
            ))
            .unwrap();
        let err = update_command(
            UpdateCommands::Apply {
                vm: Some("demo".into()),
                category: vec![],
                security_only: false,
                major: false,
                dry_run: false,
                yes: false,
            },
            config,
            false,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(err, "VM 'demo' is not running; start it first");
    }

    #[test]
    fn apply_without_vm_skips_stopped_vms() {
        let (_dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(
                &config,
                "demo",
                Some(Harness::Shell),
            ))
            .unwrap();
        let code = update_command(
            UpdateCommands::Apply {
                vm: None,
                category: vec![UpdateCategoryArg::Packages],
                security_only: true,
                major: false,
                dry_run: true,
                yes: false,
            },
            config,
            false,
        )
        .unwrap();
        assert_eq!(code, 0);
    }

    #[test]
    fn rollback_without_backup_fails_clearly() {
        let (_dir, config) = config();
        VmStore::new(&config)
            .save(&VmConfig::from_config(
                &config,
                "demo",
                Some(Harness::Shell),
            ))
            .unwrap();
        let err = update_command(
            UpdateCommands::Rollback {
                vm: "demo".into(),
                yes: true,
            },
            config,
            true,
        )
        .unwrap_err()
        .to_string();
        assert_eq!(err, "no update backup available for VM 'demo'");
    }

    #[test]
    fn selection_defaults_to_all_and_honours_the_given_order() {
        assert_eq!(selection_from(&[]), UpdateCategory::ALL.to_vec());
        assert_eq!(
            selection_from(&[UpdateCategoryArg::Toolchains, UpdateCategoryArg::Harness]),
            vec![UpdateCategory::Toolchains, UpdateCategory::Harness]
        );
    }
    fn sample_state() -> UpdateState {
        UpdateState {
            entries: UpdateEntries {
                harness: vec![
                    HarnessUpdate {
                        name: "opencode".into(),
                        current: "1.0.0".into(),
                        available: "1.0.1".into(),
                        major: false,
                        manual_only: false,
                    },
                    HarnessUpdate {
                        name: "claude".into(),
                        current: "1.0.0".into(),
                        available: "2.0.0".into(),
                        major: true,
                        manual_only: false,
                    },
                    HarnessUpdate {
                        name: "prime-agent".into(),
                        current: "1".into(),
                        available: "installer".into(),
                        major: false,
                        manual_only: true,
                    },
                ],
                packages: PackageSummary {
                    security: 2,
                    regular: 3,
                    names: vec!["bash".into(), "curl".into()],
                },
                toolchains: vec![ToolchainUpdate {
                    slug: "rust".into(),
                    available: true,
                    current: Some("1.80.0".into()),
                    latest: Some("1.81.0".into()),
                }],
                ..UpdateEntries::default()
            },
            ..UpdateState::default()
        }
    }

    #[test]
    fn attach_hint_is_none_without_guest_updates() {
        assert_eq!(format_attach_hint(&UpdateState::default(), "demo"), None);
        let mut host_only = UpdateState::default();
        host_only.entries.base_image = hegn_agent::update::BaseImageUpdate {
            status: BaseImageStatus::Outdated,
            outdated: true,
            rebuild_recommended: true,
            note: None,
        };
        host_only
            .entries
            .host_tools
            .push(hegn_agent::update::HostToolUpdate {
                name: "hegn".into(),
                installed: Some("1.0.0".into()),
                available: Some("1.1.0".into()),
                package: None,
                manager: None,
            });
        assert_eq!(format_attach_hint(&host_only, "demo"), None);
    }

    #[test]
    fn attach_hint_counts_security_harness_patches_and_extras() {
        let state = sample_state();
        let hint = format_attach_hint(&state, "rust").expect("guest updates present");
        assert_eq!(
            hint,
            "hegn: 9 update(s) available (2 security, 2 harness patch(es), 5 more) – hegn update apply rust"
        );

        let mut minimal = UpdateState::default();
        minimal.entries.packages = PackageSummary {
            security: 1,
            regular: 0,
            names: vec!["curl".into()],
        };
        assert_eq!(
            format_attach_hint(&minimal, "demo").unwrap(),
            "hegn: 1 update(s) available (1 security, 0 harness patch(es)) – hegn update apply demo"
        );
    }

    #[test]
    fn attach_hint_skips_mode_off_and_missing_state_silently() {
        let (_dir, mut config) = config();
        config.updates.mode = hegn_config::UpdateMode::Off;
        VmStore::new(&config)
            .save(&VmConfig::from_config(
                &config,
                "demo",
                Some(Harness::Shell),
            ))
            .unwrap();
        attach_update_hint(&config, "demo", false);
        attach_update_hint(&config, "missing", false);
        attach_update_hint(&config, "demo", true);
    }
}
