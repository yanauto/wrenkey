use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
#[cfg(target_os = "macos")]
use tauri::ActivationPolicy;
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, Position, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent, Wry,
};
use tokio::sync::broadcast;
use tracing::{debug, warn};
use wrenkey_core::{PipelineState, PipelineUIUpdate};

use crate::runtime::{AppRuntime, AppStatus};

pub const TRAY_ID: &str = "wrenkey-tray";
pub const MAIN_WINDOW_LABEL: &str = "main";
pub const HUD_WINDOW_LABEL: &str = "hud";

const MENU_ID_STATUS: &str = "status";
const MENU_ID_MEMORY: &str = "memory";
const MENU_ID_TOGGLE: &str = "toggle_enabled";
const MENU_ID_OPEN: &str = "open_main";
const MENU_ID_UNLOAD: &str = "unload_models";
const MENU_ID_QUIT: &str = "quit";

const HUD_LOGICAL_WIDTH: f64 = 380.0;
const HUD_LOGICAL_HEIGHT: f64 = 56.0;
const HUD_BOTTOM_MARGIN_LOGICAL: f64 = 68.0;

#[derive(Clone)]
pub struct TrayController {
    status_item: MenuItem<Wry>,
    memory_item: MenuItem<Wry>,
    toggle_item: MenuItem<Wry>,
}

impl TrayController {
    pub fn refresh_from_status(&self, status: &AppStatus, pipeline_state: &PipelineState) {
        let status_label = if !status.setup_completed {
            "WrenKey · Setup Required".to_string()
        } else if !status.enabled {
            "WrenKey · Paused".to_string()
        } else {
            match pipeline_state {
                PipelineState::Recording => "WrenKey · Recording…".to_string(),
                PipelineState::Refining => "WrenKey · Refining…".to_string(),
                PipelineState::LearnedToast { .. } => "WrenKey · Learned New Term".to_string(),
                PipelineState::Error { .. } => "WrenKey · Attention Needed".to_string(),
                PipelineState::Idle => {
                    if status.platform == "macos"
                        && (!status.permissions.accessibility || !status.permissions.microphone)
                    {
                        "WrenKey · Permissions Needed".to_string()
                    } else {
                        "WrenKey · Ready".to_string()
                    }
                }
            }
        };

        let memory_label = format!(
            "Host {:.1} MB · ASR {:.1} MB · LLM {:.1} MB",
            status.diagnostics.host_memory_mb,
            status.diagnostics.asr_memory_mb,
            status.diagnostics.llm_memory_mb,
        );

        let toggle_label = if status.enabled {
            "Pause Dictation"
        } else {
            "Resume Dictation"
        };

        let _ = self.status_item.set_text(status_label);
        let _ = self.memory_item.set_text(memory_label);
        let _ = self.toggle_item.set_text(toggle_label);
    }
}

pub async fn refresh_tray_now(app: &AppHandle, runtime: &AppRuntime) {
    if let Some(tray) = app.try_state::<TrayController>() {
        let status = runtime.build_status().await;
        let state = runtime.pipeline_state().await;
        tray.refresh_from_status(&status, &state);
    }
}

pub fn setup_tray(app: &AppHandle, runtime: Arc<AppRuntime>) -> tauri::Result<TrayController> {
    let status_item = MenuItem::with_id(
        app,
        MENU_ID_STATUS,
        "WrenKey · Starting…",
        false,
        None::<&str>,
    )?;
    let memory_item = MenuItem::with_id(
        app,
        MENU_ID_MEMORY,
        "Host 0.0 MB · ASR 0.0 MB · LLM 0.0 MB",
        false,
        None::<&str>,
    )?;
    let sep_top = PredefinedMenuItem::separator(app)?;
    let toggle_item = MenuItem::with_id(
        app,
        MENU_ID_TOGGLE,
        if runtime.is_enabled() {
            "Pause Dictation"
        } else {
            "Resume Dictation"
        },
        true,
        None::<&str>,
    )?;
    let open_item = MenuItem::with_id(app, MENU_ID_OPEN, "Open WrenKey…", true, None::<&str>)?;
    let unload_item =
        MenuItem::with_id(app, MENU_ID_UNLOAD, "Unload Models Now", true, None::<&str>)?;
    let sep_bottom = PredefinedMenuItem::separator(app)?;
    let quit_item = MenuItem::with_id(app, MENU_ID_QUIT, "Quit WrenKey", true, None::<&str>)?;

    let menu = Menu::with_items(
        app,
        &[
            &status_item,
            &memory_item,
            &sep_top,
            &toggle_item,
            &open_item,
            &unload_item,
            &sep_bottom,
            &quit_item,
        ],
    )?;

    let tray_icon = load_tray_icon()?;
    let runtime_for_menu = Arc::clone(&runtime);

    let builder = TrayIconBuilder::with_id(TRAY_ID)
        .menu(&menu)
        .tooltip("WrenKey — Local Offline Voice Input")
        .show_menu_on_left_click(true)
        .on_menu_event(move |app_handle, event| {
            let id = event.id().as_ref();
            match id {
                MENU_ID_OPEN => {
                    open_or_focus_main_window(app_handle, None);
                }
                MENU_ID_TOGGLE => {
                    let app_clone = app_handle.clone();
                    let rt = Arc::clone(&runtime_for_menu);
                    tauri::async_runtime::spawn(async move {
                        let next = !rt.is_enabled();
                        if let Err(err) = rt.set_enabled(next).await {
                            warn!(error = %err, "Failed to toggle dictation state from tray");
                        }
                        refresh_tray_now(&app_clone, &rt).await;
                    });
                }
                MENU_ID_UNLOAD => {
                    let app_clone = app_handle.clone();
                    let rt = Arc::clone(&runtime_for_menu);
                    tauri::async_runtime::spawn(async move {
                        rt.unload_models_now().await;
                        refresh_tray_now(&app_clone, &rt).await;
                    });
                }
                MENU_ID_QUIT => {
                    let app_clone = app_handle.clone();
                    let rt = Arc::clone(&runtime_for_menu);
                    tauri::async_runtime::spawn(async move {
                        rt.shutdown_cleanly().await;
                        app_clone.exit(0);
                    });
                }
                _ => {}
            }
        });

    #[cfg(target_os = "macos")]
    let builder = builder.icon_templated(tray_icon);
    #[cfg(not(target_os = "macos"))]
    let builder = builder.icon(tray_icon);

    builder.build(app)?;

    let controller = TrayController {
        status_item,
        memory_item,
        toggle_item,
    };
    app.manage(controller.clone());

    let app_for_init = app.clone();
    let rt_for_init = Arc::clone(&runtime);
    tauri::async_runtime::spawn(async move {
        refresh_tray_now(&app_for_init, &rt_for_init).await;
        let mut ticker = tokio::time::interval(Duration::from_secs(5));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            refresh_tray_now(&app_for_init, &rt_for_init).await;
        }
    });

    Ok(controller)
}

fn load_tray_icon() -> tauri::Result<Image<'static>> {
    #[cfg(target_os = "macos")]
    {
        Image::from_bytes(include_bytes!("../icons/tray-template.png"))
    }
    #[cfg(not(target_os = "macos"))]
    {
        Image::from_bytes(include_bytes!("../icons/32x32.png"))
    }
}

/// Lazily opens the main WebView window (`index.html`) or focuses it if already open.
/// Closing the window destroys the WebView cleanly so RAM returns to idle baseline.
pub fn open_or_focus_main_window(app: &AppHandle, navigate_view: Option<&str>) {
    if let Some(existing) = app.get_webview_window(MAIN_WINDOW_LABEL) {
        let _ = existing.unminimize();
        let _ = existing.show();
        let _ = existing.set_focus();
        if let Some(view) = navigate_view {
            let _ = app.emit_to(MAIN_WINDOW_LABEL, "navigate", view);
        }
        return;
    }

    #[cfg(target_os = "macos")]
    {
        let _ = app.set_activation_policy(ActivationPolicy::Regular);
    }

    let url_path = match navigate_view {
        Some(view) => PathBuf::from(format!("index.html#/{view}")),
        None => PathBuf::from("index.html"),
    };

    match WebviewWindowBuilder::new(app, MAIN_WINDOW_LABEL, WebviewUrl::App(url_path))
        .title("WrenKey")
        .inner_size(860.0, 680.0)
        .min_inner_size(680.0, 520.0)
        .resizable(true)
        .center()
        .build()
    {
        Ok(win) => {
            let app_clone = app.clone();
            win.on_window_event(move |event| {
                if let WindowEvent::Destroyed = event {
                    #[cfg(target_os = "macos")]
                    {
                        let _ = app_clone.set_activation_policy(ActivationPolicy::Accessory);
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = &app_clone;
                    }
                    debug!("Main WebView window destroyed; memory reclaimed");
                }
            });
            let _ = win.show();
            let _ = win.set_focus();
        }
        Err(err) => {
            warn!(error = %err, "Failed to create main WrenKey window");
        }
    }
}

/// Starts listening to `AppRuntime` pipeline updates, driving the lazily created floating
/// HUD overlay (`hud.html`) and forwarding live events to `"hud"` and `"main"` when open.
pub fn spawn_hud_and_event_bridge(app: AppHandle, runtime: Arc<AppRuntime>) {
    let mut rx = runtime.subscribe_ui_updates();
    let toast_generation = Arc::new(AtomicU64::new(0));

    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(update) => {
                    handle_pipeline_ui_update(&app, &runtime, &toast_generation, update).await;
                }
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });
}

async fn handle_pipeline_ui_update(
    app: &AppHandle,
    runtime: &Arc<AppRuntime>,
    toast_generation: &Arc<AtomicU64>,
    update: PipelineUIUpdate,
) {
    if app.get_webview_window(MAIN_WINDOW_LABEL).is_some() {
        let _ = app.emit_to(MAIN_WINDOW_LABEL, "pipeline-update", &update);
    }

    match &update.state {
        PipelineState::Idle => {
            toast_generation.fetch_add(1, Ordering::SeqCst);
            if let Some(hud) = app.get_webview_window(HUD_WINDOW_LABEL) {
                let _ = app.emit_to(HUD_WINDOW_LABEL, "pipeline-update", &update);
                let _ = hud.hide();
            }
            refresh_tray_now(app, runtime).await;
        }
        PipelineState::Recording | PipelineState::Refining => {
            toast_generation.fetch_add(1, Ordering::SeqCst);
            show_hud_with_update(app, &update);
            refresh_tray_now(app, runtime).await;
        }
        PipelineState::LearnedToast { .. } | PipelineState::Error { .. } => {
            let gen = toast_generation.fetch_add(1, Ordering::SeqCst) + 1;
            show_hud_with_update(app, &update);
            refresh_tray_now(app, runtime).await;

            // LearnedToast / Error have no automatic follow-up Idle from the pipeline; hide cleanly after 2.8s.
            let app_clone = app.clone();
            let rt_clone = Arc::clone(runtime);
            let gen_arc = Arc::clone(toast_generation);
            tauri::async_runtime::spawn(async move {
                tokio::time::sleep(Duration::from_millis(2800)).await;
                if gen_arc.load(Ordering::SeqCst) != gen {
                    return;
                }
                let idle = PipelineUIUpdate::idle();
                if let Some(hud) = app_clone.get_webview_window(HUD_WINDOW_LABEL) {
                    let _ = app_clone.emit_to(HUD_WINDOW_LABEL, "pipeline-update", &idle);
                    let _ = hud.hide();
                }
                refresh_tray_now(&app_clone, &rt_clone).await;
            });
        }
    }
}

fn show_hud_with_update(app: &AppHandle, update: &PipelineUIUpdate) {
    let (hud, just_created) = match ensure_hud_window(app) {
        Some(pair) => pair,
        None => return,
    };

    position_hud_bottom_center(app, &hud);
    let _ = hud.show();
    let _ = app.emit_to(HUD_WINDOW_LABEL, "pipeline-update", update);

    if just_created {
        // Re-emit once after initial WebView bootstrap so the first frame never drops.
        let app_clone = app.clone();
        let update_clone = update.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_millis(140)).await;
            if app_clone.get_webview_window(HUD_WINDOW_LABEL).is_some() {
                let _ = app_clone.emit_to(HUD_WINDOW_LABEL, "pipeline-update", &update_clone);
            }
        });
    }
}

fn ensure_hud_window(app: &AppHandle) -> Option<(WebviewWindow, bool)> {
    if let Some(existing) = app.get_webview_window(HUD_WINDOW_LABEL) {
        return Some((existing, false));
    }

    match WebviewWindowBuilder::new(
        app,
        HUD_WINDOW_LABEL,
        WebviewUrl::App(PathBuf::from("hud.html")),
    )
    .title("WrenKey HUD")
    .inner_size(HUD_LOGICAL_WIDTH, HUD_LOGICAL_HEIGHT)
    .always_on_top(true)
    .skip_taskbar(true)
    .focused(false)
    .decorations(false)
    .transparent(true)
    .shadow(false)
    .resizable(false)
    .visible(false)
    .build()
    {
        Ok(win) => {
            let _ = win.set_ignore_cursor_events(true);
            Some((win, true))
        }
        Err(err) => {
            warn!(error = %err, "Failed to lazily create floating HUD window");
            None
        }
    }
}

fn position_hud_bottom_center(app: &AppHandle, hud: &WebviewWindow) {
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|cursor| {
            app.available_monitors().ok().and_then(|monitors| {
                monitors.into_iter().find(|m| {
                    let pos = m.position();
                    let size = m.size();
                    let x0 = f64::from(pos.x);
                    let y0 = f64::from(pos.y);
                    let x1 = x0 + f64::from(size.width);
                    let y1 = y0 + f64::from(size.height);
                    cursor.x >= x0 && cursor.x <= x1 && cursor.y >= y0 && cursor.y <= y1
                })
            })
        })
        .or_else(|| app.primary_monitor().ok().flatten());

    let Some(mon) = monitor else {
        return;
    };

    let scale = mon.scale_factor().max(1.0);
    let mon_pos = mon.position();
    let mon_size = mon.size();

    let hud_w = (HUD_LOGICAL_WIDTH * scale).round() as i32;
    let hud_h = (HUD_LOGICAL_HEIGHT * scale).round() as i32;
    let margin = (HUD_BOTTOM_MARGIN_LOGICAL * scale).round() as i32;

    let x = mon_pos.x + ((mon_size.width as i32 - hud_w) / 2);
    let y = mon_pos.y + mon_size.height as i32 - hud_h - margin;
    let _ = hud.set_position(Position::Physical(PhysicalPosition::new(x, y)));
}
