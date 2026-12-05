use std::fs;
use std::path::{Path, PathBuf};

use directories::{BaseDirs, ProjectDirs};
use serde::{Deserialize, Serialize};

use crate::models::{Result, WrenKeyError};

pub struct WrenKeyConstants;

impl WrenKeyConstants {
    /// Tagged onto every synthetic OS input event ("WRKY") so passive hotkey hooks
    /// never mistake WrenKey's own injected keystrokes for physical user input.
    pub const SYNTHETIC_EVENT_USER_DATA: i64 = 0x5752_4B59;
    /// macOS WindowServer/Electron silently truncate `CGEventKeyboardSetUnicodeString`
    /// beyond 20 UTF-16 code units; keep chunks <= 16 without splitting surrogate pairs.
    pub const MAX_UTF16_CHUNK_SIZE: usize = 16;
    pub const APP_BUNDLE_ID: &'static str = "io.wrenkey.app";
    pub const ASR_SAMPLE_RATE_HZ: u32 = 16_000;
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HotkeyBinding {
    Fn,
    RightAlt,
    RightCtrl,
    RightCommand,
    CapsLock,
    F13,
    Custom { code: String },
}

impl HotkeyBinding {
    pub fn platform_default() -> Self {
        #[cfg(target_os = "macos")]
        {
            Self::Fn
        }
        #[cfg(not(target_os = "macos"))]
        {
            Self::RightAlt
        }
    }
}

impl Default for HotkeyBinding {
    fn default() -> Self {
        Self::platform_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareTier {
    Auto,
    Full,
    Balanced,
    Lite,
}

impl Default for HardwareTier {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefinerBackendPreference {
    LlamaServer,
    OllamaLoopback,
    RuleOnly,
}

impl Default for RefinerBackendPreference {
    fn default() -> Self {
        Self::LlamaServer
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WrenKeyConfig {
    /// Recognition language mode: `"auto"` or an ISO-639-1 language code (e.g. `"zh"`, `"en"`, `"ja"`).
    pub language: String,
    /// Primary user language used when `code_switch_lock` is enabled to keep short mixed-script
    /// utterances from mis-triggering cross-language translation in Qwen3-ASR.
    pub primary_language: String,
    pub code_switch_lock: bool,
    pub hotkey: HotkeyBinding,
    pub hardware_tier: HardwareTier,
    pub enable_llm_refiner: bool,
    pub refiner_backend_preference: RefinerBackendPreference,
    pub allow_refiner_fallback: bool,

    pub asr_idle_unload_secs: u64,
    pub llm_idle_unload_secs: u64,
    pub fn_hold_debounce_ms: u64,
    pub edit_watch_timeout_secs: u64,
    pub edit_quiet_finalize_ms: u64,
    pub edit_fallback_poll_interval_ms: u64,
    pub max_asr_hotwords: usize,
    pub max_llm_hints: usize,

    pub custom_models_dir: Option<PathBuf>,
    pub setup_completed: bool,

    pub asr_model_path: Option<PathBuf>,
    pub asr_worker_path: Option<PathBuf>,
    pub asr_library_search_paths: Vec<PathBuf>,
    pub llm_model_path: Option<PathBuf>,
    pub llama_server_path: Option<PathBuf>,
    pub ollama_path: Option<PathBuf>,
    pub ollama_model_name: String,
}

impl Default for WrenKeyConfig {
    fn default() -> Self {
        Self {
            language: "auto".to_string(),
            primary_language: "zh".to_string(),
            code_switch_lock: true,
            hotkey: HotkeyBinding::platform_default(),
            hardware_tier: HardwareTier::Auto,
            enable_llm_refiner: true,
            refiner_backend_preference: RefinerBackendPreference::LlamaServer,
            allow_refiner_fallback: true,
            asr_idle_unload_secs: 60,
            llm_idle_unload_secs: 90,
            fn_hold_debounce_ms: 180,
            edit_watch_timeout_secs: 25,
            edit_quiet_finalize_ms: 2500,
            edit_fallback_poll_interval_ms: 500,
            max_asr_hotwords: 50,
            max_llm_hints: 12,
            custom_models_dir: None,
            setup_completed: false,
            asr_model_path: None,
            asr_worker_path: None,
            asr_library_search_paths: Vec::new(),
            llm_model_path: None,
            llama_server_path: None,
            ollama_path: None,
            ollama_model_name: "qwen3.5:4b-mlx".to_string(),
        }
    }
}

impl WrenKeyConfig {
    pub fn default_data_dir() -> PathBuf {
        if let Some(proj) = ProjectDirs::from("io", "wrenkey", "WrenKey") {
            return proj.data_local_dir().to_path_buf();
        }
        if let Some(base) = BaseDirs::new() {
            return base.data_local_dir().join("WrenKey");
        }
        std::env::temp_dir().join("wrenkey")
    }

    pub fn config_path_in(base_dir: &Path) -> PathBuf {
        base_dir.join("config.json")
    }

    pub fn run_dir_in(base_dir: &Path) -> PathBuf {
        base_dir.join("run")
    }

    pub fn logs_dir_in(base_dir: &Path) -> PathBuf {
        base_dir.join("logs")
    }

    pub fn database_path_in(base_dir: &Path) -> PathBuf {
        base_dir.join("wrenkey.db")
    }

    pub fn llm_socket_path_in(base_dir: &Path) -> PathBuf {
        Self::run_dir_in(base_dir).join("llm.sock")
    }

    pub fn models_dir(&self, base_dir: &Path) -> PathBuf {
        self.custom_models_dir
            .clone()
            .unwrap_or_else(|| base_dir.join("models"))
    }

    pub fn effective_asr_language(&self) -> String {
        if self.language.eq_ignore_ascii_case("auto") {
            if self.code_switch_lock && !self.primary_language.trim().is_empty() {
                self.primary_language.trim().to_string()
            } else {
                "auto".to_string()
            }
        } else {
            self.language.trim().to_string()
        }
    }

    pub fn resolved_backend_order(&self) -> Vec<RefinerBackendPreference> {
        if !self.enable_llm_refiner {
            return vec![RefinerBackendPreference::RuleOnly];
        }
        if !self.allow_refiner_fallback {
            return vec![self.refiner_backend_preference];
        }
        match self.refiner_backend_preference {
            RefinerBackendPreference::LlamaServer => vec![
                RefinerBackendPreference::LlamaServer,
                RefinerBackendPreference::OllamaLoopback,
                RefinerBackendPreference::RuleOnly,
            ],
            RefinerBackendPreference::OllamaLoopback => vec![
                RefinerBackendPreference::OllamaLoopback,
                RefinerBackendPreference::RuleOnly,
            ],
            RefinerBackendPreference::RuleOnly => vec![RefinerBackendPreference::RuleOnly],
        }
    }

    pub fn ensure_directories(&self, base_dir: &Path) -> Result<()> {
        let dirs = [
            base_dir.to_path_buf(),
            Self::run_dir_in(base_dir),
            Self::logs_dir_in(base_dir),
            self.models_dir(base_dir),
        ];
        for dir in &dirs {
            fs::create_dir_all(dir)?;
            set_private_permissions(dir, true)?;
        }
        Ok(())
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        let content = fs::read_to_string(path)?;
        let cfg: Self = serde_json::from_str(&content)?;
        Ok(cfg)
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        let tmp_path = path.with_extension("json.tmp");
        fs::write(&tmp_path, json)?;
        set_private_permissions(&tmp_path, false)?;
        fs::rename(&tmp_path, path)?;
        Ok(())
    }

    /// Discovers existing local ASR/LLM GGUF files and optional binaries from `models_dir`
    /// and standard user caches without making any network requests.
    pub fn discover_local_assets(&mut self, base_dir: &Path) {
        let models_dir = self.models_dir(base_dir);
        let hf_hub = BaseDirs::new().map(|b| b.home_dir().join(".cache/huggingface/hub"));

        if self.asr_model_path.is_none() {
            self.asr_model_path = find_model_file(
                &models_dir,
                hf_hub.as_deref(),
                &["Qwen3-ASR-1.7B-Q8_0.gguf", "Qwen3-ASR-0.6B-Q8_0.gguf"],
                "qwen3-asr",
                50_000_000,
            );
        }
        if self.llm_model_path.is_none() {
            self.llm_model_path = find_model_file(
                &models_dir,
                hf_hub.as_deref(),
                &[
                    "Qwen3.5-4B-Q4_K_M.gguf",
                    "Qwen3.5-4B-Instruct-Q4_K_M.gguf",
                ],
                "qwen3.5-4b",
                100_000_000,
            );
        }
        if self.llama_server_path.is_none() {
            self.llama_server_path = discover_executable("llama-server");
        }
        if self.ollama_path.is_none() {
            self.ollama_path = discover_executable("ollama");
        }
    }

    pub fn validate(&self) -> Result<()> {
        if self.asr_idle_unload_secs == 0 {
            return Err(WrenKeyError::Config(
                "asr_idle_unload_secs must be greater than 0".to_string(),
            ));
        }
        if self.llm_idle_unload_secs == 0 {
            return Err(WrenKeyError::Config(
                "llm_idle_unload_secs must be greater than 0".to_string(),
            ));
        }
        if self.max_asr_hotwords == 0 {
            return Err(WrenKeyError::Config(
                "max_asr_hotwords must be greater than 0".to_string(),
            ));
        }
        Ok(())
    }
}

fn find_model_file(
    models_dir: &Path,
    hf_hub: Option<&Path>,
    preferred_names: &[&str],
    substring_hint: &str,
    min_bytes: u64,
) -> Option<PathBuf> {
    for name in preferred_names {
        let candidate = models_dir.join(name);
        if is_usable_file(&candidate, min_bytes) {
            return Some(candidate);
        }
    }

    if let Ok(entries) = fs::read_dir(models_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
                let lower = fname.to_ascii_lowercase();
                if lower.contains(substring_hint)
                    && lower.ends_with(".gguf")
                    && is_usable_file(&path, min_bytes)
                {
                    return Some(path);
                }
            }
        }
    }

    if let Some(hub) = hf_hub {
        if let Ok(repos) = fs::read_dir(hub) {
            for repo in repos.flatten() {
                let repo_path = repo.path();
                let repo_name = repo_path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                if !repo_name.contains(substring_hint) {
                    continue;
                }
                let snapshots = repo_path.join("snapshots");
                if let Ok(snaps) = fs::read_dir(&snapshots) {
                    let mut snap_paths: Vec<PathBuf> = snaps.flatten().map(|e| e.path()).collect();
                    snap_paths.sort();
                    snap_paths.reverse();
                    for snap in snap_paths {
                        for name in preferred_names {
                            let candidate = snap.join(name);
                            if is_usable_file(&candidate, min_bytes) {
                                return Some(candidate);
                            }
                        }
                    }
                }
            }
        }
    }

    None
}

fn is_usable_file(path: &Path, min_bytes: u64) -> bool {
    fs::metadata(path)
        .map(|meta| meta.is_file() && meta.len() >= min_bytes)
        .unwrap_or(false)
}

fn discover_executable(binary_name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let exe_name = format!("{binary_name}.exe");
    #[cfg(not(windows))]
    let exe_name = binary_name.to_string();

    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(base) = BaseDirs::new() {
        candidates.push(base.home_dir().join(".local/bin").join(&exe_name));
    }
    #[cfg(not(windows))]
    {
        candidates.push(PathBuf::from("/opt/homebrew/bin").join(&exe_name));
        candidates.push(PathBuf::from("/usr/local/bin").join(&exe_name));
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            candidates.push(dir.join(&exe_name));
        }
    }

    candidates.into_iter().find(|p| is_executable_file(p))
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

fn set_private_permissions(path: &Path, is_dir: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o700 } else { 0o600 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, is_dir);
    }
    Ok(())
}
