use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use wrenkey_core::{
    current_process_memory, default_model_catalog, detect_hardware_profile,
    detect_installed_models, recommended_models, resolve_hardware_tier, AsrEngine,
    AsrWorkerManager, AudioCapture, CorrectionPair, EditEventRecord, FocusedTextObserver,
    HardwareProfile, HardwareTier, HotkeyMonitor, LexiconRule, ModelKind, ModelSpec, PipelineState,
    PipelineUIUpdate, Result, RuleStatus, SelfEvolutionStore, SpokenTextRefiner,
    SqliteEvolutionEngine, TextInjector, TextRefiner, UtteranceRecord, WorkerRuntimeState,
    WrenKeyConfig, WrenKeyError,
};
use wrenkey_platform::{CpalAudioCapture, FrontmostAppProvider, VoicePipelineCoordinator};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelStatusItem {
    pub id: String,
    pub name: String,
    pub role: String,
    pub size_bytes: u64,
    pub installed: bool,
    pub path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionStatus {
    pub microphone: bool,
    pub accessibility: bool,
    pub input_monitoring: bool,
    pub fn_usage_optimal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusDiagnostics {
    pub host_memory_mb: f64,
    pub asr_state: WorkerRuntimeState,
    pub asr_memory_mb: f64,
    pub llm_state: WorkerRuntimeState,
    pub llm_memory_mb: f64,
    pub active_rules_count: usize,
    pub utterances_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStatus {
    pub setup_completed: bool,
    pub enabled: bool,
    pub platform: String,
    pub hardware_profile: HardwareProfile,
    pub recommended_tier: HardwareTier,
    pub models: Vec<ModelStatusItem>,
    pub permissions: PermissionStatus,
    pub config: WrenKeyConfig,
    pub diagnostics: StatusDiagnostics,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvolutionData {
    pub rules: Vec<LexiconRule>,
    pub pairs: Vec<CorrectionPair>,
    pub utterances: Vec<UtteranceRecord>,
    pub edit_events: Vec<EditEventRecord>,
}

pub fn current_platform_name() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        std::env::consts::OS
    }
}

pub fn current_permissions() -> PermissionStatus {
    #[cfg(target_os = "macos")]
    {
        PermissionStatus {
            microphone: wrenkey_platform::macos::is_microphone_authorized(),
            accessibility: wrenkey_platform::macos::is_accessibility_trusted(),
            input_monitoring: wrenkey_platform::macos::is_input_monitoring_granted(),
            fn_usage_optimal: wrenkey_platform::macos::read_apple_fn_usage_type() == Some(0),
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        PermissionStatus {
            microphone: true,
            accessibility: true,
            input_monitoring: true,
            fn_usage_optimal: true,
        }
    }
}

fn can_attach_hotkey_monitor() -> bool {
    #[cfg(target_os = "macos")]
    {
        wrenkey_platform::macos::is_accessibility_trusted()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

pub fn resolve_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("WRENKEY_DATA_DIR") {
        if !dir.is_empty() {
            return PathBuf::from(dir);
        }
    }
    WrenKeyConfig::default_data_dir()
}

pub fn resolve_sibling_asr_worker(config: &WrenKeyConfig) -> Option<PathBuf> {
    #[cfg(windows)]
    let exe_name = "wrenkey-asr-worker.exe";
    #[cfg(not(windows))]
    let exe_name = "wrenkey-asr-worker";

    let mut candidates = Vec::new();
    if let Some(env_path) = std::env::var_os("WRENKEY_ASR_WORKER_PATH") {
        if !env_path.is_empty() {
            candidates.push(PathBuf::from(env_path));
        }
    }
    if let Some(cfg_path) = &config.asr_worker_path {
        candidates.push(cfg_path.clone());
    }

    if let Ok(curr_exe) = std::env::current_exe() {
        if let Some(exe_dir) = curr_exe.parent() {
            candidates.push(exe_dir.join(exe_name));
            candidates.push(exe_dir.join("runtime").join(exe_name));
            candidates.push(exe_dir.join("resources").join("runtime").join(exe_name));
            if let Some(parent) = exe_dir.parent() {
                candidates.push(parent.join("Resources").join("runtime").join(exe_name));
                candidates.push(parent.join(exe_name));
            }
            for ancestor in exe_dir.ancestors().take(4) {
                candidates.push(ancestor.join("target/release").join(exe_name));
                candidates.push(ancestor.join("target/debug").join(exe_name));
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("target/release").join(exe_name));
        candidates.push(cwd.join("target/debug").join(exe_name));
        candidates.push(cwd.join("src-tauri/resources/runtime").join(exe_name));
    }

    if let Some(found) = candidates.into_iter().find(|p| is_executable_file(p)) {
        return Some(found);
    }
    AsrWorkerManager::discover_worker_path(config, None)
}

pub fn resolve_sibling_llama_server(config: &WrenKeyConfig) -> Option<PathBuf> {
    #[cfg(windows)]
    let exe_name = "llama-server.exe";
    #[cfg(not(windows))]
    let exe_name = "llama-server";

    let mut candidates = Vec::new();
    if let Some(env_path) = std::env::var_os("WRENKEY_LLAMA_SERVER_PATH") {
        if !env_path.is_empty() {
            candidates.push(PathBuf::from(env_path));
        }
    }
    if let Some(cfg_path) = &config.llama_server_path {
        candidates.push(cfg_path.clone());
    }
    if let Ok(curr_exe) = std::env::current_exe() {
        if let Some(exe_dir) = curr_exe.parent() {
            candidates.push(exe_dir.join("runtime").join("llama").join(exe_name));
            candidates.push(
                exe_dir
                    .join("resources")
                    .join("runtime")
                    .join("llama")
                    .join(exe_name),
            );
            candidates.push(exe_dir.join(exe_name));
            candidates.push(exe_dir.join("runtime").join(exe_name));
            candidates.push(exe_dir.join("resources").join("runtime").join(exe_name));
            if let Some(parent) = exe_dir.parent() {
                candidates.push(
                    parent
                        .join("Resources")
                        .join("runtime")
                        .join("llama")
                        .join(exe_name),
                );
                candidates.push(parent.join("Resources").join("runtime").join(exe_name));
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("vendor/llama").join(exe_name));
        candidates.push(cwd.join("src-tauri/resources/runtime/llama").join(exe_name));
        candidates.push(cwd.join("src-tauri/resources/runtime").join(exe_name));
    }

    candidates.into_iter().find(|p| is_executable_file(p))
}

pub fn build_effective_runtime_config(saved: &WrenKeyConfig, base_dir: &Path) -> WrenKeyConfig {
    let mut cfg = saved.clone();

    if let Some(path) = non_empty_env_path("WRENKEY_ASR_MODEL_PATH") {
        cfg.asr_model_path = Some(path);
    }
    if let Some(path) = non_empty_env_path("WRENKEY_LLM_MODEL_PATH") {
        cfg.llm_model_path = Some(path);
    }
    if let Some(path) = non_empty_env_path("WRENKEY_LLAMA_SERVER_PATH") {
        cfg.llama_server_path = Some(path);
    }
    if let Some(path) = non_empty_env_path("WRENKEY_ASR_WORKER_PATH") {
        cfg.asr_worker_path = Some(path);
    }

    if let Some(ref p) = cfg.asr_model_path {
        if !p.is_file() {
            cfg.asr_model_path = None;
        }
    }
    if let Some(ref p) = cfg.llm_model_path {
        if !p.is_file() {
            cfg.llm_model_path = None;
        }
    }

    cfg.discover_local_assets(base_dir);

    if cfg.asr_worker_path.is_none()
        || cfg
            .asr_worker_path
            .as_deref()
            .is_some_and(|p| !is_executable_file(p))
    {
        cfg.asr_worker_path = resolve_sibling_asr_worker(&cfg);
    }
    if cfg.llama_server_path.is_none()
        || cfg
            .llama_server_path
            .as_deref()
            .is_some_and(|p| !is_executable_file(p))
    {
        cfg.llama_server_path = resolve_sibling_llama_server(&cfg);
    }

    let mut lib_dirs = Vec::new();
    if let Some(raw_env) = std::env::var_os("WRENKEY_TRANSCRIBE_LIB_DIR") {
        for dir in std::env::split_paths(&raw_env) {
            if !dir.as_os_str().is_empty() {
                lib_dirs.push(dir);
            }
        }
    }
    lib_dirs.extend(cfg.asr_library_search_paths.iter().cloned());
    if let Ok(curr_exe) = std::env::current_exe() {
        if let Some(exe_dir) = curr_exe.parent() {
            if let Some(parent) = exe_dir.parent() {
                lib_dirs.push(parent.join("Resources").join("runtime").join("transcribe"));
                lib_dirs.push(parent.join("Resources").join("runtime"));
                lib_dirs.push(parent.join("Frameworks"));
            }
            lib_dirs.push(exe_dir.join("runtime").join("transcribe"));
            lib_dirs.push(exe_dir.join("resources").join("runtime").join("transcribe"));
            lib_dirs.push(exe_dir.join("resources").join("runtime"));
            lib_dirs.push(exe_dir.join("runtime"));
            lib_dirs.push(exe_dir.to_path_buf());
        }
    }
    lib_dirs.push(base_dir.join("lib"));

    let mut seen = HashSet::new();
    cfg.asr_library_search_paths = lib_dirs
        .into_iter()
        .filter(|d| d.is_dir() && seen.insert(d.clone()))
        .collect();

    cfg
}

pub fn collect_model_statuses(cfg: &WrenKeyConfig, base_dir: &Path) -> Vec<ModelStatusItem> {
    let models_dir = cfg.models_dir(base_dir);
    let mut extra_dirs = Vec::new();
    if let Some(p) = cfg.asr_model_path.as_deref().and_then(Path::parent) {
        extra_dirs.push(p.to_path_buf());
    }
    if let Some(p) = cfg.llm_model_path.as_deref().and_then(Path::parent) {
        extra_dirs.push(p.to_path_buf());
    }

    let installed_map = detect_installed_models(&models_dir, &extra_dirs);
    default_model_catalog()
        .into_iter()
        .map(|spec| {
            let mut path = installed_map.get(&spec.id).cloned();
            if path.is_none() {
                match spec.kind {
                    ModelKind::Asr => {
                        if let Some(configured) = &cfg.asr_model_path {
                            if configured.is_file() && matches_model_spec(configured, &spec) {
                                path = Some(configured.clone());
                            }
                        }
                    }
                    ModelKind::Refiner => {
                        if let Some(configured) = &cfg.llm_model_path {
                            if configured.is_file() && matches_model_spec(configured, &spec) {
                                path = Some(configured.clone());
                            }
                        }
                    }
                }
            }
            let installed = path.is_some();
            ModelStatusItem {
                id: spec.id,
                name: spec.name,
                role: match spec.kind {
                    ModelKind::Asr => "asr".to_string(),
                    ModelKind::Refiner => "refiner".to_string(),
                },
                size_bytes: spec.size_bytes,
                installed,
                path: path.map(|p| p.display().to_string()),
            }
        })
        .collect()
}

pub fn models_for_setup_tier(profile: &HardwareProfile, tier: HardwareTier) -> Vec<ModelSpec> {
    let resolved = resolve_hardware_tier(tier, profile);
    let catalog = default_model_catalog();
    match resolved {
        HardwareTier::Lite => catalog
            .into_iter()
            .filter(|m| m.id == wrenkey_core::model_hub::MODEL_ID_ASR_0_6B_Q8)
            .collect(),
        HardwareTier::Full | HardwareTier::Balanced => catalog
            .into_iter()
            .filter(|m| {
                m.id == wrenkey_core::model_hub::MODEL_ID_ASR_1_7B_Q8
                    || m.id == wrenkey_core::model_hub::MODEL_ID_REFINER_4B_Q4KM
            })
            .collect(),
        HardwareTier::Auto => recommended_models(profile, tier),
    }
}

fn matches_model_spec(path: &Path, spec: &ModelSpec) -> bool {
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if fname == spec.filename.to_ascii_lowercase() {
        return true;
    }
    match spec.kind {
        ModelKind::Asr => {
            if spec.id.contains("0.6b") {
                fname.contains("0.6b")
            } else {
                fname.contains("1.7b") || (!fname.contains("0.6b") && fname.contains("asr"))
            }
        }
        ModelKind::Refiner => fname.contains("qwen3.5") || fname.contains("4b"),
    }
}

fn worker_memory_mb(state: &WorkerRuntimeState) -> f64 {
    match state {
        WorkerRuntimeState::Ready {
            memory_bytes: Some(bytes),
            ..
        } => *bytes as f64 / (1024.0 * 1024.0),
        _ => 0.0,
    }
}

struct WiredPipeline {
    asr: Arc<AsrWorkerManager>,
    refiner: Arc<SpokenTextRefiner>,
    hotkey: Arc<dyn HotkeyMonitor>,
    coordinator: Arc<VoicePipelineCoordinator>,
}

/// Core desktop runtime owning configuration, SQLite self-evolution storage,
/// lazy ASR/LLM child workers, platform adapters, and lifecycle shutdown.
pub struct AppRuntime {
    base_dir: PathBuf,
    config_path: PathBuf,
    config: Arc<RwLock<WrenKeyConfig>>,
    evolution: Arc<SqliteEvolutionEngine>,
    pipeline: Arc<RwLock<WiredPipeline>>,
    ui_tx: broadcast::Sender<PipelineUIUpdate>,
    ui_forward_task: Mutex<Option<JoinHandle<()>>>,
    tcc_monitor_task: Mutex<Option<JoinHandle<()>>>,
    enabled: Arc<AtomicBool>,
    pipeline_attached: Arc<AtomicBool>,
    download_cancel: Arc<AtomicBool>,
    download_in_progress: Arc<AtomicBool>,
    shutting_down: Arc<AtomicBool>,
}

impl AppRuntime {
    pub fn initialize() -> Result<Arc<Self>> {
        Self::initialize_in(resolve_data_dir())
    }

    pub fn initialize_in(base_dir: PathBuf) -> Result<Arc<Self>> {
        let config_path = WrenKeyConfig::config_path_in(&base_dir);
        let mut config = if config_path.is_file() {
            match WrenKeyConfig::load_from(&config_path) {
                Ok(loaded) => loaded,
                Err(err) => {
                    warn!(error = %err, "Failed to parse existing config.json; falling back to defaults");
                    WrenKeyConfig::default()
                }
            }
        } else {
            WrenKeyConfig::default()
        };

        config.ensure_directories(&base_dir)?;
        let db_path = WrenKeyConfig::database_path_in(&base_dir);
        let evolution = Arc::new(SqliteEvolutionEngine::open(&db_path)?);

        // Discover existing local GGUF models without writing ephemeral env overrides to disk.
        config.discover_local_assets(&base_dir);
        let effective_cfg = build_effective_runtime_config(&config, &base_dir);
        let wired = build_wired_pipeline(
            &effective_cfg,
            &base_dir,
            Arc::clone(&evolution) as Arc<dyn SelfEvolutionStore>,
        );

        let (ui_tx, _) = broadcast::channel(128);

        let runtime = Arc::new(Self {
            base_dir,
            config_path,
            config: Arc::new(RwLock::new(config)),
            evolution,
            pipeline: Arc::new(RwLock::new(wired)),
            ui_tx,
            ui_forward_task: Mutex::new(None),
            tcc_monitor_task: Mutex::new(None),
            enabled: Arc::new(AtomicBool::new(true)),
            pipeline_attached: Arc::new(AtomicBool::new(false)),
            download_cancel: Arc::new(AtomicBool::new(false)),
            download_in_progress: Arc::new(AtomicBool::new(false)),
            shutting_down: Arc::new(AtomicBool::new(false)),
        });

        Ok(runtime)
    }

    pub fn base_dir(&self) -> &Path {
        &self.base_dir
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn database_path(&self) -> PathBuf {
        WrenKeyConfig::database_path_in(&self.base_dir)
    }

    pub fn evolution(&self) -> Arc<SqliteEvolutionEngine> {
        Arc::clone(&self.evolution)
    }

    pub fn current_config(&self) -> WrenKeyConfig {
        self.config.read().map(|c| c.clone()).unwrap_or_default()
    }

    pub fn effective_config(&self) -> WrenKeyConfig {
        let saved = self.current_config();
        build_effective_runtime_config(&saved, &self.base_dir)
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn is_pipeline_attached(&self) -> bool {
        self.pipeline_attached.load(Ordering::SeqCst)
    }

    pub fn download_cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.download_cancel)
    }

    pub fn try_begin_download(&self) -> bool {
        if self.download_in_progress.swap(true, Ordering::SeqCst) {
            return false;
        }
        self.download_cancel.store(false, Ordering::SeqCst);
        true
    }

    pub fn end_download(&self) {
        self.download_in_progress.store(false, Ordering::SeqCst);
    }

    pub fn subscribe_ui_updates(&self) -> broadcast::Receiver<PipelineUIUpdate> {
        self.ui_tx.subscribe()
    }

    pub fn coordinator(&self) -> Arc<VoicePipelineCoordinator> {
        self.pipeline
            .read()
            .map(|p| Arc::clone(&p.coordinator))
            .expect("pipeline lock poisoned")
    }

    pub fn asr_manager(&self) -> Arc<AsrWorkerManager> {
        self.pipeline
            .read()
            .map(|p| Arc::clone(&p.asr))
            .expect("pipeline lock poisoned")
    }

    pub fn refiner(&self) -> Arc<SpokenTextRefiner> {
        self.pipeline
            .read()
            .map(|p| Arc::clone(&p.refiner))
            .expect("pipeline lock poisoned")
    }

    fn hotkey_monitor(&self) -> Arc<dyn HotkeyMonitor> {
        self.pipeline
            .read()
            .map(|p| Arc::clone(&p.hotkey))
            .expect("pipeline lock poisoned")
    }

    /// Starts forwarding pipeline UI updates and spawns the lightweight 2s bidirectional
    /// permission/TCC health monitor. Must be called inside a Tokio runtime context.
    pub fn start_background_services(self: &Arc<Self>) {
        self.restart_ui_forwarder();

        if self.current_config().setup_completed && self.is_enabled() {
            let _ = self.try_attach_pipeline();
        }

        let mut guard = match self.tcc_monitor_task.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        if guard.is_some() {
            return;
        }

        let runtime = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(2));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                if runtime.shutting_down.load(Ordering::SeqCst) {
                    break;
                }
                runtime.reconcile_pipeline_attachment().await;
            }
        });
        *guard = Some(handle);
    }

    fn restart_ui_forwarder(&self) {
        let mut rx = self.coordinator().subscribe_ui_updates();
        let tx = self.ui_tx.clone();
        let handle = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(update) => {
                        let _ = tx.send(update);
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        if let Ok(mut guard) = self.ui_forward_task.lock() {
            if let Some(prev) = guard.replace(handle) {
                prev.abort();
            }
        }
    }

    pub fn try_attach_pipeline(&self) -> Result<bool> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Ok(false);
        }
        if self.pipeline_attached.load(Ordering::SeqCst) {
            return Ok(true);
        }
        if !can_attach_hotkey_monitor() {
            debug!("Deferring pipeline start until OS permissions are granted");
            return Ok(false);
        }

        match self.coordinator().start() {
            Ok(()) => {
                self.pipeline_attached.store(true, Ordering::SeqCst);
                info!("Voice pipeline attached and listening for push-to-talk hotkey");
                Ok(true)
            }
            Err(err) => {
                debug!(error = %err, "Unable to attach hotkey monitor yet; health monitor will retry");
                self.pipeline_attached.store(false, Ordering::SeqCst);
                Ok(false)
            }
        }
    }

    pub async fn detach_pipeline(&self) {
        let was_attached = self.pipeline_attached.swap(false, Ordering::SeqCst);
        if was_attached || self.hotkey_monitor().is_active() {
            self.coordinator().stop().await;
            info!("Voice pipeline detached");
        }
    }

    async fn reconcile_pipeline_attachment(&self) {
        let want_active = self.current_config().setup_completed
            && self.is_enabled()
            && !self.shutting_down.load(Ordering::SeqCst);
        let perms_ok = can_attach_hotkey_monitor();
        let currently_attached = self.pipeline_attached.load(Ordering::SeqCst);

        if want_active && perms_ok {
            if !currently_attached {
                let _ = self.try_attach_pipeline();
            } else if !self.hotkey_monitor().is_active() {
                warn!("Hotkey monitor became inactive (permission revoked or tap disabled); detaching cleanly");
                self.detach_pipeline().await;
            }
        } else if currently_attached {
            info!(
                want_active,
                perms_ok, "Detaching voice pipeline due to pause or revoked OS permission"
            );
            self.detach_pipeline().await;
        }
    }

    pub async fn set_enabled(&self, enabled: bool) -> Result<()> {
        self.enabled.store(enabled, Ordering::SeqCst);
        if enabled {
            if self.current_config().setup_completed {
                let _ = self.try_attach_pipeline();
            }
        } else {
            self.detach_pipeline().await;
        }
        Ok(())
    }

    pub async fn complete_setup(&self) -> Result<()> {
        let mut updated = self.current_config();
        updated.setup_completed = true;
        updated.discover_local_assets(&self.base_dir);
        self.apply_and_save_config(updated).await?;
        if self.is_enabled() {
            let _ = self.try_attach_pipeline();
        }
        Ok(())
    }

    pub async fn apply_and_save_config(&self, mut new_config: WrenKeyConfig) -> Result<()> {
        new_config.validate()?;
        new_config.ensure_directories(&self.base_dir)?;
        new_config.discover_local_assets(&self.base_dir);
        new_config.save_to(&self.config_path)?;

        let prev = self.current_config();
        let needs_rebuild = prev.hotkey != new_config.hotkey
            || prev.fn_hold_debounce_ms != new_config.fn_hold_debounce_ms
            || prev.asr_idle_unload_secs != new_config.asr_idle_unload_secs
            || prev.llm_idle_unload_secs != new_config.llm_idle_unload_secs
            || prev.hardware_tier != new_config.hardware_tier
            || prev.enable_llm_refiner != new_config.enable_llm_refiner
            || prev.refiner_backend_preference != new_config.refiner_backend_preference
            || prev.allow_refiner_fallback != new_config.allow_refiner_fallback
            || prev.asr_model_path != new_config.asr_model_path
            || prev.llm_model_path != new_config.llm_model_path
            || prev.custom_models_dir != new_config.custom_models_dir
            || prev.edit_watch_timeout_secs != new_config.edit_watch_timeout_secs
            || prev.edit_quiet_finalize_ms != new_config.edit_quiet_finalize_ms
            || prev.edit_fallback_poll_interval_ms != new_config.edit_fallback_poll_interval_ms;

        if let Ok(mut guard) = self.config.write() {
            *guard = new_config.clone();
        }

        let effective = build_effective_runtime_config(&new_config, &self.base_dir);
        if needs_rebuild {
            let was_attached = self.pipeline_attached.swap(false, Ordering::SeqCst);
            let old_coord = self.coordinator();
            let old_asr = self.asr_manager();
            let old_refiner = self.refiner();

            old_coord.stop().await;
            tokio::join!(old_asr.unload(), old_refiner.unload());

            let next_wired = build_wired_pipeline(
                &effective,
                &self.base_dir,
                Arc::clone(&self.evolution) as Arc<dyn SelfEvolutionStore>,
            );
            if let Ok(mut guard) = self.pipeline.write() {
                *guard = next_wired;
            }
            self.restart_ui_forwarder();

            if (was_attached || new_config.setup_completed) && self.is_enabled() {
                let _ = self.try_attach_pipeline();
            }
        } else {
            self.coordinator().update_config(effective);
        }

        Ok(())
    }

    pub async fn unload_models_now(&self) {
        self.coordinator().unload_models_now().await;
    }

    pub async fn build_status(&self) -> AppStatus {
        let saved_cfg = self.current_config();
        let effective_cfg = build_effective_runtime_config(&saved_cfg, &self.base_dir);
        let hardware_profile = detect_hardware_profile();
        let recommended_tier = hardware_profile.recommended_tier;
        let models = collect_model_statuses(&effective_cfg, &self.base_dir);
        let permissions = current_permissions();

        let host_mem = current_process_memory();
        let asr_state = self.asr_manager().runtime_state().await;
        let llm_state = self.refiner().runtime_state().await;

        let active_rules_count = self
            .evolution
            .list_rules()
            .map(|rules| {
                rules
                    .into_iter()
                    .filter(|r| r.status == RuleStatus::Active)
                    .count()
            })
            .unwrap_or(0);
        let utterances_count = self
            .evolution
            .list_recent_utterances(1000)
            .map(|u| u.len())
            .unwrap_or(0);

        let diagnostics = StatusDiagnostics {
            host_memory_mb: round1(host_mem.phys_footprint_mb()),
            asr_memory_mb: round1(worker_memory_mb(&asr_state)),
            llm_memory_mb: round1(worker_memory_mb(&llm_state)),
            asr_state,
            llm_state,
            active_rules_count,
            utterances_count,
        };

        AppStatus {
            setup_completed: saved_cfg.setup_completed,
            enabled: self.is_enabled(),
            platform: current_platform_name().to_string(),
            hardware_profile,
            recommended_tier,
            models,
            permissions,
            config: saved_cfg,
            diagnostics,
        }
    }

    pub fn collect_evolution_data(&self) -> Result<EvolutionData> {
        Ok(EvolutionData {
            rules: self.evolution.list_rules()?,
            pairs: self.evolution.list_correction_pairs()?,
            utterances: self.evolution.list_recent_utterances(50)?,
            edit_events: self.evolution.list_recent_edit_events(50)?,
        })
    }

    pub async fn pipeline_state(&self) -> PipelineState {
        self.coordinator().current_state()
    }

    /// Idempotent clean shutdown bounded by a 3.0s watchdog: stops hotkey/pipeline,
    /// cancels any active model download, unloads ASR & LLM child workers to 0.0 MB,
    /// and checkpoints the SQLite WAL database.
    pub async fn shutdown_cleanly(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        info!("Shutting down WrenKey cleanly (3.0s bounded watchdog)");
        self.download_cancel.store(true, Ordering::SeqCst);

        if let Ok(mut guard) = self.tcc_monitor_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        if let Ok(mut guard) = self.ui_forward_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }

        let coordinator = self.coordinator();
        let asr = self.asr_manager();
        let refiner = self.refiner();
        let evolution = Arc::clone(&self.evolution);
        self.pipeline_attached.store(false, Ordering::SeqCst);

        let shutdown_future = async move {
            coordinator.stop().await;
            tokio::join!(asr.unload(), refiner.unload());
            if let Err(err) = evolution.checkpoint() {
                warn!(error = %err, "SQLite WAL checkpoint during shutdown failed");
            }
        };

        if tokio::time::timeout(Duration::from_secs(3), shutdown_future)
            .await
            .is_err()
        {
            warn!("Shutdown watchdog reached 3.0s bound; forcing immediate exit");
        }
    }
}

struct PlatformAdapters {
    hotkey: Arc<dyn HotkeyMonitor>,
    injector: Arc<dyn TextInjector>,
    observer: Arc<dyn FocusedTextObserver>,
    frontmost: Option<FrontmostAppProvider>,
}

fn build_wired_pipeline(
    cfg: &WrenKeyConfig,
    base_dir: &Path,
    evolution: Arc<dyn SelfEvolutionStore>,
) -> WiredPipeline {
    let asr = Arc::new(AsrWorkerManager::with_options(
        cfg.clone(),
        cfg.asr_worker_path.clone(),
        cfg.asr_model_path.clone(),
        false,
        Some(Duration::from_secs(cfg.asr_idle_unload_secs)),
    ));
    let refiner = Arc::new(SpokenTextRefiner::new_in(cfg.clone(), base_dir));
    let audio: Arc<dyn AudioCapture> = Arc::new(CpalAudioCapture::new());

    let adapters = create_platform_adapters(cfg);

    let coordinator = Arc::new(VoicePipelineCoordinator::with_frontmost_app_provider(
        cfg.clone(),
        Arc::clone(&asr) as Arc<dyn AsrEngine>,
        Arc::clone(&refiner) as Arc<dyn TextRefiner>,
        evolution,
        Arc::clone(&adapters.hotkey),
        audio,
        adapters.injector,
        adapters.observer,
        adapters.frontmost,
    ));

    WiredPipeline {
        asr,
        refiner,
        hotkey: adapters.hotkey,
        coordinator,
    }
}

#[cfg(target_os = "macos")]
fn create_platform_adapters(cfg: &WrenKeyConfig) -> PlatformAdapters {
    let hotkey: Arc<dyn HotkeyMonitor> =
        Arc::new(wrenkey_platform::macos::MacOsHotkeyMonitor::with_config(
            cfg.hotkey.clone(),
            cfg.fn_hold_debounce_ms,
        ));
    let injector: Arc<dyn TextInjector> =
        Arc::new(wrenkey_platform::macos::MacOsTextInjector::new());
    let observer: Arc<dyn FocusedTextObserver> =
        Arc::new(wrenkey_platform::macos::MacOsEditObserver::new(cfg.clone()));
    let frontmost: FrontmostAppProvider =
        Arc::new(wrenkey_platform::macos::frontmost_app_bundle_id);
    PlatformAdapters {
        hotkey,
        injector,
        observer,
        frontmost: Some(frontmost),
    }
}

#[cfg(target_os = "windows")]
fn create_platform_adapters(cfg: &WrenKeyConfig) -> PlatformAdapters {
    let hotkey: Arc<dyn HotkeyMonitor> = Arc::new(
        wrenkey_platform::windows::WindowsHotkeyMonitor::with_config(
            cfg.hotkey.clone(),
            cfg.fn_hold_debounce_ms,
        ),
    );
    let injector: Arc<dyn TextInjector> =
        Arc::new(wrenkey_platform::windows::WindowsTextInjector::new());
    let observer: Arc<dyn FocusedTextObserver> = Arc::new(
        wrenkey_platform::windows::WindowsEditObserver::new(cfg.clone()),
    );
    let frontmost: FrontmostAppProvider = Arc::new(wrenkey_platform::windows::frontmost_app_id);
    PlatformAdapters {
        hotkey,
        injector,
        observer,
        frontmost: Some(frontmost),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn create_platform_adapters(_cfg: &WrenKeyConfig) -> PlatformAdapters {
    struct NoopHotkeyMonitor(broadcast::Sender<wrenkey_core::HotkeyEvent>);
    impl HotkeyMonitor for NoopHotkeyMonitor {
        fn start(&self) -> Result<()> {
            Ok(())
        }
        fn stop(&self) {}
        fn subscribe(&self) -> broadcast::Receiver<wrenkey_core::HotkeyEvent> {
            self.0.subscribe()
        }
        fn is_active(&self) -> bool {
            false
        }
    }

    let (tx, _) = broadcast::channel(8);
    let sim = Arc::new(wrenkey_platform::SimulatedFocusedEditor::default());
    PlatformAdapters {
        hotkey: Arc::new(NoopHotkeyMonitor(tx)),
        injector: Arc::clone(&sim) as Arc<dyn TextInjector>,
        observer: sim as Arc<dyn FocusedTextObserver>,
        frontmost: None,
    }
}

fn non_empty_env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

pub fn map_err(err: WrenKeyError) -> String {
    err.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn runtime_initializes_persists_config_and_shuts_down_cleanly() {
        let dir = TempDir::new().expect("tempdir");
        let rt = AppRuntime::initialize_in(dir.path().to_path_buf()).expect("init runtime");

        let status = rt.build_status().await;
        assert!(!status.setup_completed);
        assert!(status.enabled);
        assert!(!status.models.is_empty());
        assert_eq!(status.diagnostics.asr_state, WorkerRuntimeState::Unloaded);
        assert_eq!(status.diagnostics.llm_state, WorkerRuntimeState::Unloaded);

        let mut cfg = rt.current_config();
        cfg.language = "en".to_string();
        cfg.asr_idle_unload_secs = 45;
        rt.apply_and_save_config(cfg).await.expect("save config");

        let reloaded = WrenKeyConfig::load_from(rt.config_path()).expect("reload config");
        assert_eq!(reloaded.language, "en");
        assert_eq!(reloaded.asr_idle_unload_secs, 45);

        rt.evolution()
            .add_manual_rule("酷伯内提斯", "Kubernetes", true)
            .expect("add manual rule");
        let evo = rt.collect_evolution_data().expect("evolution data");
        assert!(evo
            .pairs
            .iter()
            .any(|p| p.wrong_surface == "酷伯内提斯" && p.correct_surface == "Kubernetes"));

        rt.shutdown_cleanly().await;
        // Shutdown must be idempotent.
        rt.shutdown_cleanly().await;
    }

    #[test]
    fn setup_tier_models_match_ui_selection_contract() {
        let profile = detect_hardware_profile();
        let lite = models_for_setup_tier(&profile, HardwareTier::Lite);
        assert_eq!(lite.len(), 1);
        assert!(lite[0].id.contains("0.6b"));

        let full = models_for_setup_tier(&profile, HardwareTier::Full);
        assert_eq!(full.len(), 2);
        assert!(full.iter().any(|m| m.kind == ModelKind::Asr));
        assert!(full.iter().any(|m| m.kind == ModelKind::Refiner));
    }
}
