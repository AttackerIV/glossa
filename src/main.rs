//! Binary entrypoint for `glossa`.
//!
//! Dispatches `--help`, `--version`, and `--frame-stdin` immediately before
//! initializing single-instance IPC or the CPUI event loop.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod brand;
mod ui;

use cpui_desktop::{Acquired, SingleInstance};
use glossa::cli::{help_text, parse_args, CliAction};
use glossa::platform;
use glossa::state::AppState;
use std::process::ExitCode;

fn main() -> ExitCode {
    if glossa::debug::is_enabled() {
        platform::attach_parent_console();
    }

    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let request = match parse_args(&raw_args) {
        Ok(CliAction::Help) => {
            platform::attach_parent_console();
            print!("{}", help_text());
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::Version) => {
            platform::attach_parent_console();
            println!("glossa {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::FrameStdin) => {
            if let Err(err) = platform::run_frame_stdin() {
                glossa::debug_log!("frame-stdin error: {err}");
                return ExitCode::FAILURE;
            }
            return ExitCode::SUCCESS;
        }
        Ok(CliAction::Run(req)) => req,
        Err(err) => {
            platform::attach_parent_console();
            eprintln!("glossa: {err}");
            return ExitCode::from(2);
        }
    };

    let (request, forward_args) = platform::prepare_launch_request(request, raw_args);

    let instance = match SingleInstance::acquire_with(ui::APP_ID, forward_args) {
        Ok(Acquired::Held(instance)) => instance,
        Ok(Acquired::Forwarded) => return ExitCode::SUCCESS,
        Err(err) => {
            platform::attach_parent_console();
            eprintln!("glossa: single-instance error: {err}");
            return ExitCode::FAILURE;
        }
    };

    let state = AppState::load();
    let options = ui::window_options(&state);
    let app = match ui::GlossaApp::new(instance, state, request) {
        Ok(app) => app,
        Err(err) => {
            platform::attach_parent_console();
            eprintln!("glossa: startup error: {err}");
            return ExitCode::FAILURE;
        }
    };

    if let Err(err) = cpui::run(options, app) {
        platform::attach_parent_console();
        eprintln!("glossa: UI error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
