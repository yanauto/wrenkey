use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc};

use crate::models::{
    ASREvent, ASRSessionOptions, ApplyMode, CorrectionHint, CorrectionPair, EditEventRecord,
    EvolutionOutcome, HotkeyEvent, InsertionAnchor, LexiconRule, ObservedEditSession, PhoneticKeys,
    PreInsertionContext, RefinerInput, RefinerResult, Result, StreamingEditDelta, UtteranceRecord,
    WorkerRuntimeState,
};

#[async_trait]
pub trait AsrEngine: Send + Sync {
    async fn start_utterance(&self, options: ASRSessionOptions)
        -> Result<mpsc::Receiver<ASREvent>>;
    async fn feed_audio(&self, pcm_16k_f32: &[f32]) -> Result<()>;
    async fn finish_utterance(&self) -> Result<()>;
    async fn cancel_utterance(&self);
    async fn warmup(&self) -> Result<()>;
    async fn unload(&self);
    async fn runtime_state(&self) -> WorkerRuntimeState;
}

#[async_trait]
pub trait TextRefiner: Send + Sync {
    async fn refine(&self, input: RefinerInput) -> RefinerResult;
    async fn warmup(&self) -> Result<()>;
    async fn unload(&self);
    async fn runtime_state(&self) -> WorkerRuntimeState;
}

pub trait SelfEvolutionStore: Send + Sync {
    fn record_utterance(&self, anchor: &InsertionAnchor) -> Result<()>;
    fn process_observed_edit(&self, session: &ObservedEditSession) -> Result<EvolutionOutcome>;
    fn export_asr_hotwords(&self, limit: usize) -> Result<Vec<String>>;
    fn apply_deterministic_prematch(
        &self,
        text: &str,
        app_bundle_id: Option<&str>,
    ) -> Result<(String, Vec<i64>)>;
    fn retrieve_llm_hints(
        &self,
        text: &str,
        app_bundle_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CorrectionHint>>;
    fn list_rules(&self) -> Result<Vec<LexiconRule>>;
    fn list_correction_pairs(&self) -> Result<Vec<CorrectionPair>>;
    fn list_recent_utterances(&self, limit: usize) -> Result<Vec<UtteranceRecord>>;
    fn list_recent_edit_events(&self, limit: usize) -> Result<Vec<EditEventRecord>>;
    fn add_manual_rule(&self, wrong: &str, correct: &str, pinned: bool) -> Result<()>;
    fn set_pair_status(&self, id: i64, mode: ApplyMode) -> Result<()>;
    fn delete_pair(&self, id: i64) -> Result<()>;
    fn checkpoint(&self) -> Result<()>;
}

pub trait PhoneticMatcher: Send + Sync {
    fn id(&self) -> &'static str;
    fn supports_language(&self, language: &str) -> bool;
    fn index_keys(&self, surface: &str) -> PhoneticKeys;
    fn similarity_score(&self, wrong: &str, correct: &str) -> f64;
}

pub trait HotkeyMonitor: Send + Sync {
    fn start(&self) -> Result<()>;
    fn stop(&self);
    fn subscribe(&self) -> broadcast::Receiver<HotkeyEvent>;
    fn is_active(&self) -> bool;
}

pub type AudioChunkCallback = Box<dyn Fn(Vec<f32>, f32) + Send + Sync>;

pub trait AudioCapture: Send + Sync {
    fn start_capture(&self, on_chunk: AudioChunkCallback) -> Result<()>;
    fn stop_capture(&self);
    fn is_capturing(&self) -> bool;
}

#[async_trait]
pub trait TextInjector: Send + Sync {
    fn begin_utterance(&self);
    async fn apply_delta(&self, delta: &StreamingEditDelta, is_final: bool);
    fn end_utterance(&self);
}

pub type EditFinalizedCallback = Box<dyn Fn(ObservedEditSession) + Send + Sync>;

pub trait FocusedTextObserver: Send + Sync {
    fn capture_pre_insertion_context(&self) -> Option<PreInsertionContext>;
    fn start_observing(&self, anchor: InsertionAnchor, on_finalized: EditFinalizedCallback);
    fn notify_non_synthetic_return(&self);
    fn notify_next_hotkey_pressed(&self);
    fn stop_observing(&self);
}
