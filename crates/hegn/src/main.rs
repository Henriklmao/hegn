use std::process::ExitCode;

use clap::Parser;
use hegn::cli::{Cli, run};

fn main() -> ExitCode {
    // The detached console relay re-executes this binary with a private first
    // argument. It is intentionally not part of the clap surface.
    if hegn::session::relay::requested() {
        return match hegn::session::relay::run_from_current_args() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("hegn relay: {err:#}");
                ExitCode::FAILURE
            }
        };
    }
    // The detached periodic-snapshot worker uses the same private re-exec
    // mechanism as the console relay.
    if hegn::vm::manager::autosave::requested() {
        return match hegn::vm::manager::autosave::run_from_current_args() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("hegn autosnapshot: {err:#}");
                ExitCode::FAILURE
            }
        };
    }
    // The detached idle-suspend worker checkpoints and stops an idle VM.
    if hegn::vm::manager::idle::requested() {
        return match hegn::vm::manager::idle::run_from_current_args() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("hegn idle: {err:#}");
                ExitCode::FAILURE
            }
        };
    }
    // The detached automatic update worker checks and applies guest updates.
    if hegn::vm::manager::update_worker::requested() {
        return match hegn::vm::manager::update_worker::run_from_current_args() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("hegn updatewatch: {err:#}");
                ExitCode::FAILURE
            }
        };
    }
    // The host-shutdown hook checkpoints running VMs without stopping them.
    if hegn::vm::manager::shutdown::requested() {
        return match hegn::vm::manager::shutdown::run_from_current_args() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("hegn shutdown-checkpoint: {err:#}");
                ExitCode::FAILURE
            }
        };
    }

    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(err) => {
            eprintln!("hegn: {err:#}");
            ExitCode::FAILURE
        }
    }
}
