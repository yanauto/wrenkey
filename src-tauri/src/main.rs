#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use wrenkey_core::{detect_hardware_profile, HardwareProfile, WrenKeyConfig};

#[tauri::command]
fn get_hardware_profile() -> HardwareProfile {
    detect_hardware_profile()
}

#[tauri::command]
fn get_default_config() -> WrenKeyConfig {
    WrenKeyConfig::default()
}

/// Tauri 2 desktop shell skeleton (full tray, lazy HUD/Settings/Inspector/Setup UI owned by `tauri-ui-builder`).
fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|_app, _args, _cwd| {}))
        .invoke_handler(tauri::generate_handler![
            get_hardware_profile,
            get_default_config
        ])
        .run(tauri::generate_context!())
        .expect("error while running WrenKey application");
}
