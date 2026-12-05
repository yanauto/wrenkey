use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use tracing::{info, warn};
use wrenkey_core::{
    detect_hardware_profile, detect_local_model, ApplyMode, DownloadPhase, DownloadProgress,
    HardwareTier, ModelDownloader, ModelKind, SelfEvolutionStore, WrenKeyConfig,
};

use crate::runtime::{map_err, models_for_setup_tier, AppRuntime, AppStatus, EvolutionData};
use crate::tray::refresh_tray_now;

#[derive(Debug, Clone, Serialize)]
struct DownloadProgressPayload {
    model_id: String,
    downloaded_bytes: u64,
    total_bytes: u64,
    status: DownloadPhase,
    phase: DownloadPhase,
    percent: f64,
    error: Option<String>,
}

impl From<DownloadProgress> for DownloadProgressPayload {
    fn from(p: DownloadProgress) -> Self {
        Self {
            model_id: p.model_id,
            downloaded_bytes: p.downloaded_bytes,
            total_bytes: p.total_bytes,
            status: p.phase,
            phase: p.phase,
            percent: (p.percent * 10.0).round() / 10.0,
            error: p.error,
        }
    }
}

struct DownloadGuard {
    runtime: Arc<AppRuntime>,
}

impl Drop for DownloadGuard {
    fn drop(&mut self) {
        self.runtime.end_download();
    }
}

#[tauri::command]
pub async fn get_status(runtime: State<'_, Arc<AppRuntime>>) -> Result<AppStatus, String> {
    Ok(runtime.build_status().await)
}

#[tauri::command]
pub async fn start_model_download(
    app: AppHandle,
    runtime: State<'_, Arc<AppRuntime>>,
    tier: HardwareTier,
) -> Result<(), String> {
    let rt = Arc::clone(runtime.inner());
    if !rt.try_begin_download() {
        return Err("A model download is already in progress.".to_string());
    }
    let _guard = DownloadGuard {
        runtime: Arc::clone(&rt),
    };

    let profile = detect_hardware_profile();
    let specs = models_for_setup_tier(&profile, tier);
    if specs.is_empty() {
        return Err("No models matched the selected hardware tier.".to_string());
    }

    let mut cfg = rt.current_config();
    cfg.ensure_directories(rt.base_dir()).map_err(map_err)?;
    let models_dir = cfg.models_dir(rt.base_dir());
    let mut extra_dirs = Vec::new();
    if let Some(p) = cfg.asr_model_path.as_deref().and_then(|p| p.parent()) {
        extra_dirs.push(p.to_path_buf());
    }
    if let Some(p) = cfg.llm_model_path.as_deref().and_then(|p| p.parent()) {
        extra_dirs.push(p.to_path_buf());
    }

    let cancel_flag = rt.download_cancel_flag();
    let mut downloaded_paths: Vec<(ModelKind, PathBuf)> = Vec::new();

    for spec in specs {
        if let Some(existing) = detect_local_model(&spec, &models_dir, &extra_dirs) {
            let size = std::fs::metadata(&existing)
                .map(|m| m.len())
                .unwrap_or(spec.size_bytes);
            let payload = DownloadProgressPayload::from(DownloadProgress {
                model_id: spec.id.clone(),
                downloaded_bytes: size,
                total_bytes: size,
                percent: 100.0,
                phase: DownloadPhase::Completed,
                error: None,
            });
            let _ = app.emit("download-progress", payload);
            downloaded_paths.push((spec.kind, existing));
            continue;
        }

        info!(model_id = %spec.id, dest = %models_dir.display(), "Starting explicit user-triggered model download");
        let spec_clone = spec.clone();
        let dest_clone = models_dir.clone();
        let cancel_clone = Arc::clone(&cancel_flag);
        let app_clone = app.clone();

        let path = tokio::task::spawn_blocking(move || {
            let mut last_emit = Instant::now() - Duration::from_secs(1);
            ModelDownloader::new().download_sync_cancellable(
                &spec_clone,
                &dest_clone,
                Some(&cancel_clone),
                move |progress| {
                    let is_terminal = !matches!(progress.phase, DownloadPhase::Downloading);
                    if is_terminal || last_emit.elapsed() >= Duration::from_millis(80) {
                        last_emit = Instant::now();
                        let _ = app_clone
                            .emit("download-progress", DownloadProgressPayload::from(progress));
                    }
                },
            )
        })
        .await
        .map_err(|e| format!("Download worker task panicked: {e}"))?
        .map_err(map_err)?;

        downloaded_paths.push((spec.kind, path));
    }

    cfg.hardware_tier = tier;
    cfg.enable_llm_refiner = tier != HardwareTier::Lite;
    for (kind, path) in downloaded_paths {
        match kind {
            ModelKind::Asr => cfg.asr_model_path = Some(path),
            ModelKind::Refiner => cfg.llm_model_path = Some(path),
        }
    }
    rt.apply_and_save_config(cfg).await.map_err(map_err)?;
    refresh_tray_now(&app, &rt).await;
    Ok(())
}

#[tauri::command]
pub async fn complete_setup(
    app: AppHandle,
    runtime: State<'_, Arc<AppRuntime>>,
) -> Result<(), String> {
    runtime.complete_setup().await.map_err(map_err)?;
    refresh_tray_now(&app, runtime.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn get_evolution_data(
    runtime: State<'_, Arc<AppRuntime>>,
) -> Result<EvolutionData, String> {
    let rt = Arc::clone(runtime.inner());
    tokio::task::spawn_blocking(move || rt.collect_evolution_data())
        .await
        .map_err(|e| format!("Failed to read evolution data: {e}"))?
        .map_err(map_err)
}

#[tauri::command]
pub async fn add_manual_rule(
    runtime: State<'_, Arc<AppRuntime>>,
    wrong: String,
    correct: String,
    pinned: bool,
) -> Result<(), String> {
    let evo = runtime.evolution();
    tokio::task::spawn_blocking(move || evo.add_manual_rule(&wrong, &correct, pinned))
        .await
        .map_err(|e| format!("Failed to add manual rule: {e}"))?
        .map_err(map_err)
}

#[tauri::command]
pub async fn set_pair_mode(
    runtime: State<'_, Arc<AppRuntime>>,
    id: i64,
    mode: ApplyMode,
) -> Result<(), String> {
    let evo = runtime.evolution();
    tokio::task::spawn_blocking(move || evo.set_pair_status(id, mode))
        .await
        .map_err(|e| format!("Failed to update pair mode: {e}"))?
        .map_err(map_err)
}

#[tauri::command]
pub async fn delete_pair(runtime: State<'_, Arc<AppRuntime>>, id: i64) -> Result<(), String> {
    let evo = runtime.evolution();
    tokio::task::spawn_blocking(move || evo.delete_pair(id))
        .await
        .map_err(|e| format!("Failed to delete pair: {e}"))?
        .map_err(map_err)
}

#[tauri::command]
pub async fn save_config(
    app: AppHandle,
    runtime: State<'_, Arc<AppRuntime>>,
    config: WrenKeyConfig,
) -> Result<(), String> {
    runtime
        .apply_and_save_config(config)
        .await
        .map_err(map_err)?;
    refresh_tray_now(&app, runtime.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn toggle_enabled(
    app: AppHandle,
    runtime: State<'_, Arc<AppRuntime>>,
    enabled: bool,
) -> Result<(), String> {
    runtime.set_enabled(enabled).await.map_err(map_err)?;
    refresh_tray_now(&app, runtime.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn unload_models_now(
    app: AppHandle,
    runtime: State<'_, Arc<AppRuntime>>,
) -> Result<(), String> {
    runtime.unload_models_now().await;
    refresh_tray_now(&app, runtime.inner()).await;
    Ok(())
}

#[tauri::command]
pub async fn open_permission_settings(kind: String) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let url = match kind.as_str() {
            "microphone" => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
            }
            "accessibility" => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
            }
            "input_monitoring" => {
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ListenEvent"
            }
            other => {
                return Err(format!("Unknown macOS permission kind: {other}"));
            }
        };
        let status = std::process::Command::new("open")
            .arg(url)
            .status()
            .map_err(|e| format!("Failed to launch System Settings: {e}"))?;
        if !status.success() {
            warn!(kind = %kind, "open System Settings returned non-zero status");
        }
        Ok(())
    }

    #[cfg(target_os = "windows")]
    {
        match kind.as_str() {
            "microphone" => {
                let status = std::process::Command::new("cmd")
                    .args(["/C", "start", "", "ms-settings:privacy-microphone"])
                    .status()
                    .map_err(|e| format!("Failed to launch Windows privacy settings: {e}"))?;
                if !status.success() {
                    warn!(kind = %kind, "Windows privacy settings command returned non-zero status");
                }
                Ok(())
            }
            "accessibility" | "input_monitoring" => Ok(()),
            other => Err(format!("Unknown permission kind: {other}")),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = kind;
        Ok(())
    }
}
