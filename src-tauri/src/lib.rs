pub mod cli;
pub mod commands;
pub mod runtime;
pub mod tray;

use std::sync::Arc;

#[cfg(target_os = "macos")]
use tauri::ActivationPolicy;
use tauri::{Manager, RunEvent};
use tracing::info;

use crate::runtime::AppRuntime;

pub fn run_gui() {
    let runtime = AppRuntime::initialize().expect("failed to initialize WrenKey runtime");
    let runtime_for_setup = Arc::clone(&runtime);
    let runtime_for_exit = Arc::clone(&runtime);

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::open_or_focus_main_window(app, None);
        }))
        .invoke_handler(tauri::generate_handler![
            commands::get_status,
            commands::start_model_download,
            commands::complete_setup,
            commands::get_evolution_data,
            commands::add_manual_rule,
            commands::set_pair_mode,
            commands::delete_pair,
            commands::save_config,
            commands::toggle_enabled,
            commands::unload_models_now,
            commands::open_permission_settings,
        ])
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            {
                app.set_activation_policy(ActivationPolicy::Accessory);
            }

            let rt = Arc::clone(&runtime_for_setup);
            app.manage(Arc::clone(&rt));

            tray::setup_tray(app.handle(), Arc::clone(&rt))?;
            tray::spawn_hud_and_event_bridge(app.handle().clone(), Arc::clone(&rt));

            let rt_bg = Arc::clone(&rt);
            tauri::async_runtime::spawn(async move {
                rt_bg.start_background_services();
            });

            if !rt.current_config().setup_completed {
                info!("First-run setup incomplete; opening Setup Wizard window");
                tray::open_or_focus_main_window(app.handle(), Some("setup"));
            } else {
                info!("WrenKey started in low-memory lazy tray mode (0 WebViews at launch)");
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building WrenKey desktop application");

    app.run(move |_app_handle, event| match event {
        RunEvent::ExitRequested { api, code, .. } => {
            // Keep the menu-bar/tray daemon alive when the user closes the lazily created main window.
            if code.is_none() {
                api.prevent_exit();
            }
        }
        RunEvent::Exit => {
            tauri::async_runtime::block_on(runtime_for_exit.shutdown_cleanly());
        }
        _ => {}
    });
}
