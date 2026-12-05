use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::config::{HardwareTier, WrenKeyConstants};

pub type Result<T> = std::result::Result<T, WrenKeyError>;

#[derive(Debug, Error)]
pub enum WrenKeyError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("SQLite storage error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("ASR engine error: {0}")]
    Asr(String),
    #[error("refiner error: {0}")]
    Refiner(String),
    #[error("platform error: {0}")]
    Platform(String),
    #[error("model setup error: {0}")]
    ModelHub(String),
    #[error("invalid state: {0}")]
    InvalidState(String),
}

pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Utf16Range {
    pub location: usize,
    pub length: usize,
}

impl Utf16Range {
    pub fn new(location: usize, length: usize) -> Self {
        Self { location, length }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioChunk {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub rms_level: f32,
    pub captured_at_ms: i64,
}

impl AudioChunk {
    pub fn new(samples: Vec<f32>, rms_level: f32) -> Self {
        Self {
            samples,
            sample_rate: WrenKeyConstants::ASR_SAMPLE_RATE_HZ,
            rms_level,
            captured_at_ms: now_epoch_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ASREvent {
    Ready,
    Partial { committed: String, volatile: String },
    Final { text: String, latency_ms: u64 },
    Error { message: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ASRSessionOptions {
    pub language: String,
    pub vocabulary: Vec<String>,
    pub prompt: Option<String>,
}

impl Default for ASRSessionOptions {
    fn default() -> Self {
        Self {
            language: "zh".to_string(),
            vocabulary: Vec::new(),
            prompt: None,
        }
    }
}

/// NDJSON command sent to `wrenkey-asr-worker` over stdin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ASRWorkerCommand {
    pub cmd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pcm_f32_b64: Option<String>,
}

impl ASRWorkerCommand {
    pub fn warmup() -> Self {
        Self {
            cmd: "warmup".to_string(),
            id: None,
            language: None,
            vocabulary: None,
            prompt: None,
            pcm_f32_b64: None,
        }
    }

    pub fn start_utterance(id: impl Into<String>, options: &ASRSessionOptions) -> Self {
        Self {
            cmd: "start_utterance".to_string(),
            id: Some(id.into()),
            language: Some(options.language.clone()),
            vocabulary: Some(options.vocabulary.clone()),
            prompt: options.prompt.clone(),
            pcm_f32_b64: None,
        }
    }

    pub fn audio_chunk(samples: &[f32]) -> Self {
        Self {
            cmd: "audio_chunk".to_string(),
            id: None,
            language: None,
            vocabulary: None,
            prompt: None,
            pcm_f32_b64: Some(encode_pcm_f32_base64(samples)),
        }
    }

    pub fn end_utterance() -> Self {
        Self {
            cmd: "end_utterance".to_string(),
            id: None,
            language: None,
            vocabulary: None,
            prompt: None,
            pcm_f32_b64: None,
        }
    }

    pub fn cancel_utterance() -> Self {
        Self {
            cmd: "cancel_utterance".to_string(),
            id: None,
            language: None,
            vocabulary: None,
            prompt: None,
            pcm_f32_b64: None,
        }
    }

    pub fn shutdown() -> Self {
        Self {
            cmd: "shutdown".to_string(),
            id: None,
            language: None,
            vocabulary: None,
            prompt: None,
            pcm_f32_b64: None,
        }
    }

    pub fn encode_ndjson_line(&self) -> Result<String> {
        let mut line = serde_json::to_string(self)?;
        line.push('\n');
        Ok(line)
    }
}

/// NDJSON event emitted by `wrenkey-asr-worker` over stdout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ASRWorkerEventEnvelope {
    pub event: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volatile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub load_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

pub fn encode_pcm_f32_base64(samples: &[f32]) -> String {
    if samples.is_empty() {
        return String::new();
    }
    let mut bytes = Vec::with_capacity(samples.len() * 4);
    for &sample in samples {
        let safe = if sample.is_finite() { sample } else { 0.0 };
        bytes.extend_from_slice(&safe.to_le_bytes());
    }
    BASE64_STANDARD.encode(bytes)
}

pub fn decode_pcm_f32_base64(encoded: &str) -> Option<Vec<f32>> {
    if encoded.is_empty() {
        return Some(Vec::new());
    }
    let bytes = BASE64_STANDARD.decode(encoded).ok()?;
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4);
    for chunk in bytes.chunks_exact(4) {
        let val = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        out.push(if val.is_finite() { val } else { 0.0 });
    }
    Some(out)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorrectionHint {
    pub pair_id: i64,
    pub rule_id: i64,
    pub wrong_surface: String,
    pub correct_surface: String,
    pub confidence: f64,
    pub match_score: f64,
    pub app_scope: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RefinerInput {
    pub raw_text: String,
    pub prematched_text: String,
    pub hints: Vec<CorrectionHint>,
    pub app_bundle_id: Option<String>,
    pub language: Option<String>,
}

impl RefinerInput {
    pub fn new(raw_text: impl Into<String>, prematched_text: impl Into<String>) -> Self {
        Self {
            raw_text: raw_text.into(),
            prematched_text: prematched_text.into(),
            hints: Vec::new(),
            app_bundle_id: None,
            language: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefinerResult {
    pub final_text: String,
    pub applied_hint_ids: Vec<i64>,
    pub latency_ms: u64,
    pub used_llm: bool,
    pub backend_name: String,
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreInsertionContext {
    pub app_bundle_id: String,
    pub context_before: String,
    pub context_after: String,
    pub insert_offset: usize,
    pub is_secure_field: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InsertionAnchor {
    pub utterance_id: String,
    pub app_bundle_id: String,
    pub context_before: String,
    pub context_after: String,
    pub insert_offset: usize,
    pub raw_asr_text: String,
    pub prematched_text: String,
    pub inserted_text: String,
    pub applied_rule_ids: Vec<i64>,
    pub created_at_ms: i64,
    pub asr_latency_ms: u64,
    pub llm_latency_ms: u64,
}

impl InsertionAnchor {
    pub fn new(
        app_bundle_id: impl Into<String>,
        context_before: impl Into<String>,
        context_after: impl Into<String>,
        insert_offset: usize,
        raw_asr_text: impl Into<String>,
        prematched_text: impl Into<String>,
        inserted_text: impl Into<String>,
    ) -> Self {
        Self {
            utterance_id: Uuid::new_v4().to_string(),
            app_bundle_id: app_bundle_id.into(),
            context_before: context_before.into(),
            context_after: context_after.into(),
            insert_offset,
            raw_asr_text: raw_asr_text.into(),
            prematched_text: prematched_text.into(),
            inserted_text: inserted_text.into(),
            applied_rule_ids: Vec::new(),
            created_at_ms: now_epoch_ms(),
            asr_latency_ms: 0,
            llm_latency_ms: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditEndReason {
    QuietAfterEdit,
    FocusChanged,
    ReturnPressed,
    NextHotkeyPressed,
    Timeout,
    ManualFlush,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObservedEditSession {
    pub anchor: InsertionAnchor,
    pub final_observed_text: String,
    pub last_non_empty_observed_text: String,
    pub end_reason: EditEndReason,
    pub observed_at_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TermKind {
    ChineseTerm,
    EnglishTerm,
    MixedTerm,
    PersonName,
    ProductName,
    Phrase,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleStatus {
    Active,
    Candidate,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplyMode {
    Deterministic,
    LlmHint,
    Candidate,
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchKind {
    Homophone,
    FuzzyPhonetic,
    CrossScript,
    CasingSpacing,
    Orthographic,
    Manual,
    Contextual,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhoneticKeys {
    pub pinyin_key: String,
    pub fuzzy_key: String,
    pub skeleton: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LexiconRule {
    pub id: i64,
    pub canonical_term: String,
    pub pinyin_key: String,
    pub fuzzy_pinyin_key: String,
    pub phonetic_skeleton: String,
    pub term_kind: TermKind,
    pub status: RuleStatus,
    pub priority_weight: f64,
    pub confirm_count: i64,
    pub hit_count: i64,
    pub reject_count: i64,
    pub pinned_by_user: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub last_used_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CorrectionPair {
    pub id: i64,
    pub rule_id: i64,
    pub wrong_surface: String,
    pub wrong_surface_norm: String,
    pub wrong_pinyin_key: String,
    pub wrong_fuzzy_key: String,
    pub wrong_skeleton: String,
    pub correct_surface: String,
    pub match_kind: MatchKind,
    pub phonetic_score: f64,
    pub apply_mode: ApplyMode,
    pub confidence: f64,
    pub confirm_count: i64,
    pub applied_count: i64,
    pub revert_count: i64,
    pub app_scope: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub last_applied_at_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UtteranceRecord {
    pub id: String,
    pub created_at_ms: i64,
    pub app_bundle_id: String,
    pub raw_asr_text: String,
    pub prematched_text: String,
    pub inserted_text: String,
    pub context_before: String,
    pub context_after: String,
    pub insert_offset: usize,
    pub applied_rule_ids: Vec<i64>,
    pub asr_latency_ms: u64,
    pub llm_latency_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvolutionDecision {
    Learned,
    Reverted,
    Rejected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditEventRecord {
    pub id: i64,
    pub utterance_id: String,
    pub observed_at_ms: i64,
    pub end_reason: EditEndReason,
    pub observed_span: String,
    pub lcs_ratio: f64,
    pub decision: EvolutionDecision,
    pub reject_reason: Option<String>,
    pub extracted_pairs_json: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvolutionOutcome {
    pub decision: EvolutionDecision,
    pub reject_reason: Option<String>,
    pub learned_pairs: Vec<CorrectionPair>,
    pub reverted_pair_ids: Vec<i64>,
    pub lcs_ratio: f64,
    pub observed_span: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamingEditDelta {
    pub delete_count: usize,
    pub insert_text: String,
}

impl StreamingEditDelta {
    pub fn new(delete_count: usize, insert_text: impl Into<String>) -> Self {
        Self {
            delete_count,
            insert_text: insert_text.into(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.delete_count == 0 && self.insert_text.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyEvent {
    HoldStarted,
    Released,
    ChordCancelled,
    ReturnPressed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum WorkerRuntimeState {
    Unloaded,
    Starting,
    Ready {
        pid: u32,
        memory_bytes: Option<u64>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PipelineState {
    Idle,
    Recording,
    Refining,
    LearnedToast { message: String },
    Error { message: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipelineUIUpdate {
    pub state: PipelineState,
    pub audio_level: f32,
    pub committed_text: String,
    pub volatile_text: String,
    pub last_final_text: Option<String>,
    pub timestamp_ms: i64,
}

impl PipelineUIUpdate {
    pub fn idle() -> Self {
        Self {
            state: PipelineState::Idle,
            audio_level: 0.0,
            committed_text: String::new(),
            volatile_text: String::new(),
            last_final_text: None,
            timestamp_ms: now_epoch_ms(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessMemorySnapshot {
    pub pid: u32,
    pub phys_footprint_bytes: u64,
    pub resident_bytes: u64,
}

impl ProcessMemorySnapshot {
    pub fn phys_footprint_mb(&self) -> f64 {
        self.phys_footprint_bytes as f64 / (1024.0 * 1024.0)
    }

    pub fn resident_mb(&self) -> f64 {
        self.resident_bytes as f64 / (1024.0 * 1024.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuBackend {
    Metal,
    Cuda,
    Vulkan,
    CpuOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub os: String,
    pub arch: String,
    pub cpu_brand: String,
    pub cpu_cores: usize,
    pub total_ram_bytes: u64,
    pub available_ram_bytes: u64,
    pub gpu_backend: GpuBackend,
    pub gpu_name: Option<String>,
    pub recommended_tier: HardwareTier,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PipelineDiagnostics {
    pub pipeline_state: PipelineState,
    pub host_memory: ProcessMemorySnapshot,
    pub asr_state: WorkerRuntimeState,
    pub llm_state: WorkerRuntimeState,
    pub active_rule_count: usize,
    pub total_utterance_count: usize,
    pub hardware_profile: HardwareProfile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelKind {
    Asr,
    Refiner,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpec {
    pub id: String,
    pub name: String,
    pub kind: ModelKind,
    pub filename: String,
    pub download_url: String,
    pub sha256: String,
    pub size_bytes: u64,
    pub min_tier: HardwareTier,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadPhase {
    Pending,
    Downloading,
    Verifying,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub model_id: String,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub percent: f64,
    pub phase: DownloadPhase,
    pub error: Option<String>,
}
