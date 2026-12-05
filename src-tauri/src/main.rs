#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use wrenkey_app_lib::cli::{parse_cli_args, run_cli_action, CliAction};

fn main() {
    let action = match parse_cli_args(std::env::args()) {
        Ok(action) => action,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(2);
        }
    };

    let default_log = match action {
        CliAction::LaunchGui => "info",
        _ => "warn",
    };

    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_log)),
        )
        .init();

    match action {
        CliAction::LaunchGui => wrenkey_app_lib::run_gui(),
        other => {
            let code = run_cli_action(other);
            std::process::exit(code);
        }
    }
}
