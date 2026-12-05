use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};
use unicode_segmentation::UnicodeSegmentation;
use wrenkey_core::{
    current_process_memory, detect_hardware_profile, now_epoch_ms, ASREvent, ASRSessionOptions,
    AsrEngine, AudioCapture, EvolutionDecision, EvolutionOutcome, FocusedTextObserver, HotkeyEvent,
    HotkeyMonitor, InsertionAnchor, PipelineDiagnostics, PipelineState, PipelineUIUpdate,
    PreInsertionContext, RefinerInput, Result, RuleStatus, SelfEvolutionStore, StreamingEditDelta,
    TextInjector, TextRefiner, WrenKeyConfig,
};

pub type FrontmostAppProvider = Arc<dyn Fn() -> Option<String> + Send + Sync>;

/// Grapheme-cluster streaming state tracking committed prefix & volatile tail without
/// backspacing into already-committed prefix during monotone partial updates.
#[derive(Debug, Default, Clone)]
struct PipelineStreamingState {
    committed_prefix: String,
    volatile_suffix: String,
}

impl PipelineStreamingState {
    fn displayed_text(&self) -> String {
        format!("{}{}", self.committed_prefix, self.volatile_suffix)
    }

    fn update_partial(&mut self, committed: &str, volatile: &str) -> StreamingEditDelta {
        if let Some(newly_committed) = committed.strip_prefix(&self.committed_prefix) {
            let target_tail = format!("{newly_committed}{volatile}");
            let delta = grapheme_diff(&self.volatile_suffix, &target_tail);
            self.committed_prefix = committed.to_string();
            self.volatile_suffix = volatile.to_string();
            return delta;
        }

        let current_full = self.displayed_text();
        let target_full = format!("{committed}{volatile}");
        let delta = grapheme_diff(&current_full, &target_full);
        self.committed_prefix = committed.to_string();
        self.volatile_suffix = volatile.to_string();
        delta
    }

    fn finalize(&mut self, polished_text: &str) -> StreamingEditDelta {
        let current_full = self.displayed_text();
        let delta = grapheme_diff(&current_full, polished_text);
        self.committed_prefix = polished_text.to_string();
        self.volatile_suffix.clear();
        delta
    }

    fn rollback_uncommitted(&mut self) -> StreamingEditDelta {
        let count = self.volatile_suffix.graphemes(true).count();
        self.volatile_suffix.clear();
        StreamingEditDelta::new(count, "")
    }

    fn rollback_all(&mut self) -> StreamingEditDelta {
        let count = self.displayed_text().graphemes(true).count();
        self.committed_prefix.clear();
        self.volatile_suffix.clear();
        StreamingEditDelta::new(count, "")
    }
}

fn grapheme_diff(current: &str, target: &str) -> StreamingEditDelta {
    let cur: Vec<&str> = current.graphemes(true).collect();
    let tgt: Vec<&str> = target.graphemes(true).collect();
    let lcp = cur
        .iter()
        .zip(tgt.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let delete_count = cur.len().saturating_sub(lcp);
    let insert_text = tgt[lcp..].concat();
    StreamingEditDelta::new(delete_count, insert_text)
}

#[derive(Default)]
struct SharedUtteranceProgress {
    streaming: PipelineStreamingState,
    final_asr_text: Option<String>,
    final_asr_latency_ms: u64,
    last_audio_level: f32,
    asr_error: Option<String>,
}

struct ActiveUtterance {
    session_id: u64,
    context: Option<PreInsertionContext>,
    initial_frontmost_app: Option<String>,
    is_starting_asr: bool,
    progress: Arc<Mutex<SharedUtteranceProgress>>,
    audio_tx: Option<mpsc::Sender<Vec<f32>>>,
    audio_feeder_task: Option<JoinHandle<()>>,
    asr_consumer_task: Option<JoinHandle<()>>,
}

struct PipelineInner {
    config: RwLock<WrenKeyConfig>,
    asr: Arc<dyn AsrEngine>,
    refiner: Arc<dyn TextRefiner>,
    evolution: Arc<dyn SelfEvolutionStore>,
    hotkey: Arc<dyn HotkeyMonitor>,
    audio: Arc<dyn AudioCapture>,
    injector: Arc<dyn TextInjector>,
    observer: Arc<dyn FocusedTextObserver>,
    frontmost_provider: Option<FrontmostAppProvider>,

    ui_tx: broadcast::Sender<PipelineUIUpdate>,
    pipeline_state: RwLock<PipelineState>,
    last_final_text: RwLock<Option<String>>,
    last_evolution_outcome: RwLock<Option<EvolutionOutcome>>,

    is_started: AtomicBool,
    next_session_id: AtomicU64,
    active_session_id: AtomicU64,
    active_utterance: AsyncMutex<Option<ActiveUtterance>>,
    hotkey_task: Mutex<Option<JoinHandle<()>>>,
}

impl PipelineInner {
    fn current_config(&self) -> WrenKeyConfig {
        self.config.read().map(|c| c.clone()).unwrap_or_default()
    }

    fn current_state(&self) -> PipelineState {
        self.pipeline_state
            .read()
            .map(|s| s.clone())
            .unwrap_or(PipelineState::Idle)
    }

    fn set_state(&self, state: PipelineState) {
        if let Ok(mut guard) = self.pipeline_state.write() {
            *guard = state;
        }
    }

    fn emit_ui_update(
        &self,
        state: PipelineState,
        audio_level: f32,
        committed_text: String,
        volatile_text: String,
        last_final_override: Option<String>,
    ) {
        let last_final = last_final_override
            .or_else(|| self.last_final_text.read().ok().and_then(|g| g.clone()));
        let update = PipelineUIUpdate {
            state,
            audio_level,
            committed_text,
            volatile_text,
            last_final_text: last_final,
            timestamp_ms: now_epoch_ms(),
        };
        let _ = self.ui_tx.send(update);
    }

    fn resolve_frontmost_app(&self) -> Option<String> {
        if let Some(ref provider) = self.frontmost_provider {
            return provider();
        }
        None
    }

    async fn capture_pre_insertion_context_bounded(
        &self,
        timeout_ms: u64,
    ) -> Option<PreInsertionContext> {
        let obs = Arc::clone(&self.observer);
        let handle = tokio::task::spawn_blocking(move || obs.capture_pre_insertion_context());
        match tokio::time::timeout(Duration::from_millis(timeout_ms), handle).await {
            Ok(Ok(ctx)) => ctx,
            _ => None,
        }
    }

    async fn handle_hotkey_event(self: &Arc<Self>, event: HotkeyEvent) {
        match event {
            HotkeyEvent::HoldStarted => self.begin_recording().await,
            HotkeyEvent::ChordCancelled => self.cancel_recording().await,
            HotkeyEvent::Released => self.finish_recording_and_refine().await,
            HotkeyEvent::ReturnPressed => {
                let obs = Arc::clone(&self.observer);
                let _ = tokio::task::spawn_blocking(move || {
                    obs.notify_non_synthetic_return();
                })
                .await;
            }
        }
    }

    async fn begin_recording(self: &Arc<Self>) {
        {
            let guard = self.active_utterance.lock().await;
            if guard.is_some() || self.current_state() == PipelineState::Refining {
                return;
            }
        }

        // Flush any previous utterance's post-insertion edit watch window.
        {
            let obs = Arc::clone(&self.observer);
            let _ = tokio::task::spawn_blocking(move || {
                obs.notify_next_hotkey_pressed();
            })
            .await;
        }

        let initial_frontmost = self.resolve_frontmost_app();
        let session_id = self.next_session_id.fetch_add(1, Ordering::SeqCst);
        self.active_session_id.store(session_id, Ordering::SeqCst);

        let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<f32>>(200);
        let progress = Arc::new(Mutex::new(SharedUtteranceProgress::default()));

        {
            let mut guard = self.active_utterance.lock().await;
            if guard.is_some() || self.current_state() == PipelineState::Refining {
                return;
            }
            *guard = Some(ActiveUtterance {
                session_id,
                context: None,
                initial_frontmost_app: initial_frontmost,
                is_starting_asr: true,
                progress: Arc::clone(&progress),
                audio_tx: Some(audio_tx.clone()),
                audio_feeder_task: None,
                asr_consumer_task: None,
            });
        }

        self.set_state(PipelineState::Recording);
        self.emit_ui_update(
            PipelineState::Recording,
            0.0,
            String::new(),
            String::new(),
            None,
        );

        let captured = self.capture_pre_insertion_context_bounded(300).await;
        if self.active_session_id.load(Ordering::SeqCst) != session_id {
            return;
        }

        {
            let mut guard = self.active_utterance.lock().await;
            let Some(ref mut utt) = *guard else { return };
            if utt.session_id != session_id {
                return;
            }
            if utt.initial_frontmost_app.is_none() {
                utt.initial_frontmost_app = captured
                    .as_ref()
                    .map(|c| c.app_bundle_id.clone())
                    .filter(|s| !s.is_empty());
            }
            utt.context = captured;
        }

        let cfg = self.current_config();
        let hotwords = match self.evolution.export_asr_hotwords(cfg.max_asr_hotwords) {
            Ok(words) => words,
            Err(err) => {
                warn!(error = %err, "Failed to export ASR hotwords");
                Vec::new()
            }
        };

        self.injector.begin_utterance();

        let options = ASRSessionOptions {
            language: cfg.effective_asr_language(),
            vocabulary: hotwords,
            prompt: None,
        };

        let mut asr_rx = match self.asr.start_utterance(options).await {
            Ok(rx) => rx,
            Err(err) => {
                if self.active_session_id.load(Ordering::SeqCst) != session_id {
                    return;
                }
                error!(error = %err, "Failed to start ASR utterance");
                self.injector.end_utterance();
                let mut guard = self.active_utterance.lock().await;
                if guard.as_ref().map(|u| u.session_id) == Some(session_id) {
                    *guard = None;
                }
                let msg = err.to_string();
                self.set_state(PipelineState::Error {
                    message: msg.clone(),
                });
                self.emit_ui_update(
                    PipelineState::Error { message: msg },
                    0.0,
                    String::new(),
                    String::new(),
                    None,
                );
                return;
            }
        };

        if self.active_session_id.load(Ordering::SeqCst) != session_id {
            self.asr.cancel_utterance().await;
            return;
        }

        let asr_for_feeder = Arc::clone(&self.asr);
        let feeder_task = tokio::spawn(async move {
            while let Some(pcm) = audio_rx.recv().await {
                if let Err(err) = asr_for_feeder.feed_audio(&pcm).await {
                    warn!(error = %err, "ASR feed_audio failed");
                    break;
                }
            }
        });

        let inner_for_consumer = Arc::clone(self);
        let progress_for_consumer = Arc::clone(&progress);
        let consumer_task = tokio::spawn(async move {
            while let Some(event) = asr_rx.recv().await {
                if inner_for_consumer.active_session_id.load(Ordering::SeqCst) != session_id {
                    break;
                }
                inner_for_consumer
                    .handle_asr_event(event, session_id, &progress_for_consumer)
                    .await;
            }
        });

        {
            let mut guard = self.active_utterance.lock().await;
            let Some(ref mut utt) = *guard else {
                feeder_task.abort();
                consumer_task.abort();
                self.asr.cancel_utterance().await;
                return;
            };
            if utt.session_id != session_id {
                feeder_task.abort();
                consumer_task.abort();
                self.asr.cancel_utterance().await;
                return;
            }
            utt.audio_feeder_task = Some(feeder_task);
            utt.asr_consumer_task = Some(consumer_task);
            utt.is_starting_asr = false;
        }

        let inner_for_audio = Arc::clone(self);
        let progress_for_audio = Arc::clone(&progress);
        let last_rms_emit_ms = Arc::new(AtomicU64::new(0));
        let start_res = self.audio.start_capture(Box::new(move |samples, rms| {
            let _ = audio_tx.try_send(samples);
            let now_ms = now_epoch_ms().max(0) as u64;
            let prev = last_rms_emit_ms.load(Ordering::Relaxed);
            if now_ms.saturating_sub(prev) >= 80
                && last_rms_emit_ms
                    .compare_exchange(prev, now_ms, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
                && inner_for_audio.active_session_id.load(Ordering::SeqCst) == session_id
                && inner_for_audio.current_state() == PipelineState::Recording
            {
                let (committed, volatile) = if let Ok(mut p) = progress_for_audio.lock() {
                    p.last_audio_level = rms;
                    (
                        p.streaming.committed_prefix.clone(),
                        p.streaming.volatile_suffix.clone(),
                    )
                } else {
                    (String::new(), String::new())
                };
                inner_for_audio.emit_ui_update(
                    PipelineState::Recording,
                    rms,
                    committed,
                    volatile,
                    None,
                );
            }
        }));

        if let Err(err) = start_res {
            error!(error = %err, "Failed to start audio capture");
            let taken = {
                let mut guard = self.active_utterance.lock().await;
                if guard.as_ref().map(|u| u.session_id) == Some(session_id) {
                    self.active_session_id.store(0, Ordering::SeqCst);
                    guard.take()
                } else {
                    None
                }
            };
            if let Some(mut utt) = taken {
                utt.audio_tx.take();
                if let Some(t) = utt.audio_feeder_task.take() {
                    t.abort();
                    let _ = t.await;
                }
                if let Some(t) = utt.asr_consumer_task.take() {
                    t.abort();
                    let _ = t.await;
                }
            }
            self.asr.cancel_utterance().await;
            self.injector.end_utterance();
            let msg = err.to_string();
            self.set_state(PipelineState::Error {
                message: msg.clone(),
            });
            self.emit_ui_update(
                PipelineState::Error { message: msg },
                0.0,
                String::new(),
                String::new(),
                None,
            );
        }
    }

    async fn cancel_recording(self: &Arc<Self>) {
        let taken = {
            let mut guard = self.active_utterance.lock().await;
            let Some(utt) = guard.take() else { return };
            self.active_session_id.store(0, Ordering::SeqCst);
            utt
        };

        self.audio.stop_capture();
        drop(taken.audio_tx);
        if let Some(feeder) = taken.audio_feeder_task {
            feeder.abort();
            let _ = feeder.await;
        }
        self.asr.cancel_utterance().await;
        // Wait for any in-flight partial injection in asr_consumer_task to finish before rolling back
        // so chord rollback is strictly serialized and never races with apply_delta.
        if let Some(consumer) = taken.asr_consumer_task {
            let _ = consumer.await;
        }

        let rollback = taken
            .progress
            .lock()
            .map(|mut p| p.streaming.rollback_uncommitted())
            .unwrap_or_else(|_| StreamingEditDelta::new(0, ""));
        if !rollback.is_empty() {
            self.injector.apply_delta(&rollback, true).await;
        }
        self.injector.end_utterance();

        self.set_state(PipelineState::Idle);
        self.emit_ui_update(PipelineState::Idle, 0.0, String::new(), String::new(), None);
        debug!("Cancelled recording due to hotkey chord");
    }

    async fn finish_recording_and_refine(self: &Arc<Self>) {
        let (session_id, is_starting, audio_feeder, asr_consumer, progress) = {
            let mut guard = self.active_utterance.lock().await;
            let Some(ref mut utt) = *guard else { return };
            if utt.is_starting_asr {
                drop(guard);
                self.cancel_recording().await;
                return;
            }
            // Close audio channel so feeder drains remaining PCM chunks in FIFO order.
            utt.audio_tx.take();
            (
                utt.session_id,
                utt.is_starting_asr,
                utt.audio_feeder_task.take(),
                utt.asr_consumer_task.take(),
                Arc::clone(&utt.progress),
            )
        };
        let _ = is_starting;

        self.audio.stop_capture();
        if let Some(feeder) = audio_feeder {
            let _ = feeder.await;
        }

        if self.active_session_id.load(Ordering::SeqCst) != session_id {
            return;
        }

        let (committed_now, volatile_now) = progress
            .lock()
            .map(|p| {
                (
                    p.streaming.committed_prefix.clone(),
                    p.streaming.volatile_suffix.clone(),
                )
            })
            .unwrap_or_default();

        self.set_state(PipelineState::Refining);
        self.emit_ui_update(
            PipelineState::Refining,
            0.0,
            committed_now,
            volatile_now,
            None,
        );

        if let Err(err) = self.asr.finish_utterance().await {
            warn!(error = %err, "ASR finish_utterance failed");
        }

        if let Some(consumer) = asr_consumer {
            let _ = consumer.await;
        }

        if self.active_session_id.load(Ordering::SeqCst) != session_id {
            return;
        }

        let (authoritative_raw, asr_latency_ms) = progress
            .lock()
            .map(|p| {
                let raw = match p.final_asr_text.as_deref() {
                    Some(t) if !t.trim().is_empty() => t.to_string(),
                    _ => p.streaming.displayed_text(),
                };
                (raw, p.final_asr_latency_ms)
            })
            .unwrap_or_default();

        if authoritative_raw.trim().is_empty() {
            let cleanup = progress
                .lock()
                .map(|mut p| p.streaming.rollback_all())
                .unwrap_or_else(|_| StreamingEditDelta::new(0, ""));
            if !cleanup.is_empty() {
                self.injector.apply_delta(&cleanup, true).await;
            }
            if self.active_session_id.load(Ordering::SeqCst) != session_id {
                return;
            }
            self.injector.end_utterance();
            self.clear_active_if_matching(session_id).await;
            self.set_state(PipelineState::Idle);
            self.emit_ui_update(PipelineState::Idle, 0.0, String::new(), String::new(), None);
            return;
        }

        let (context, initial_frontmost) = {
            let guard = self.active_utterance.lock().await;
            let Some(ref utt) = *guard else { return };
            if utt.session_id != session_id {
                return;
            }
            (utt.context.clone(), utt.initial_frontmost_app.clone())
        };

        let app_bundle_id = context
            .as_ref()
            .map(|c| c.app_bundle_id.as_str())
            .filter(|s| !s.is_empty());

        let (prematched_text, applied_prematch_ids) = match self
            .evolution
            .apply_deterministic_prematch(&authoritative_raw, app_bundle_id)
        {
            Ok(res) => res,
            Err(err) => {
                warn!(error = %err, "Deterministic pre-match failed");
                (authoritative_raw.clone(), Vec::new())
            }
        };

        let cfg = self.current_config();
        let hints = match self.evolution.retrieve_llm_hints(
            &prematched_text,
            app_bundle_id,
            cfg.max_llm_hints,
        ) {
            Ok(h) => h,
            Err(err) => {
                warn!(error = %err, "LLM hint retrieval failed");
                Vec::new()
            }
        };

        let refiner_input = RefinerInput {
            raw_text: authoritative_raw.clone(),
            prematched_text: prematched_text.clone(),
            hints,
            app_bundle_id: app_bundle_id.map(ToOwned::to_owned),
            language: Some(cfg.effective_asr_language()),
        };

        let refiner_result = self.refiner.refine(refiner_input).await;

        if self.active_session_id.load(Ordering::SeqCst) != session_id {
            return;
        }

        // Safety guard: never fire backspaces/paste into a different app if user switched focus during refinement.
        if let (Some(initial), Some(current)) =
            (initial_frontmost.as_deref(), self.resolve_frontmost_app())
        {
            if !initial.is_empty() && !current.is_empty() && current != initial {
                warn!(
                    initial,
                    current = %current,
                    "Frontmost application changed during refinement; skipping final injection"
                );
                self.injector.end_utterance();
                self.clear_active_if_matching(session_id).await;
                self.set_state(PipelineState::Idle);
                self.emit_ui_update(PipelineState::Idle, 0.0, String::new(), String::new(), None);
                return;
            }
        }

        let final_text = if refiner_result.final_text.trim().is_empty() {
            prematched_text.clone()
        } else {
            refiner_result.final_text.clone()
        };

        let final_delta = progress
            .lock()
            .map(|mut p| p.streaming.finalize(&final_text))
            .unwrap_or_else(|_| StreamingEditDelta::new(0, ""));
        if !final_delta.is_empty() {
            self.injector.apply_delta(&final_delta, true).await;
        }

        if self.active_session_id.load(Ordering::SeqCst) != session_id {
            return;
        }
        self.injector.end_utterance();

        let applied_rule_ids: Vec<i64> = applied_prematch_ids
            .into_iter()
            .chain(refiner_result.applied_hint_ids)
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let is_secure_field = context.as_ref().map(|c| c.is_secure_field).unwrap_or(false);

        // Privacy guard: never persist or observe text entered into password / secure fields.
        if !is_secure_field {
            let mut anchor = InsertionAnchor::new(
                context
                    .as_ref()
                    .map(|c| c.app_bundle_id.as_str())
                    .unwrap_or(""),
                context
                    .as_ref()
                    .map(|c| c.context_before.as_str())
                    .unwrap_or(""),
                context
                    .as_ref()
                    .map(|c| c.context_after.as_str())
                    .unwrap_or(""),
                context.as_ref().map(|c| c.insert_offset).unwrap_or(0),
                authoritative_raw,
                prematched_text,
                final_text.clone(),
            );
            anchor.applied_rule_ids = applied_rule_ids;
            anchor.asr_latency_ms = asr_latency_ms;
            anchor.llm_latency_ms = refiner_result.latency_ms;

            if let Err(err) = self.evolution.record_utterance(&anchor) {
                warn!(error = %err, "Failed to record utterance");
            }

            let obs = Arc::clone(&self.observer);
            let inner_for_edit = Arc::clone(self);
            let _ = tokio::task::spawn_blocking(move || {
                obs.start_observing(
                    anchor,
                    Box::new(move |session| {
                        inner_for_edit.handle_observed_edit(session);
                    }),
                );
            })
            .await;
        } else {
            debug!("Skipping utterance persistence and edit observation for secure field");
        }

        self.clear_active_if_matching(session_id).await;
        if let Ok(mut guard) = self.last_final_text.write() {
            *guard = Some(final_text.clone());
        }
        self.set_state(PipelineState::Idle);
        self.emit_ui_update(
            PipelineState::Idle,
            0.0,
            final_text.clone(),
            String::new(),
            Some(final_text),
        );
    }

    async fn clear_active_if_matching(&self, session_id: u64) {
        let mut guard = self.active_utterance.lock().await;
        if guard.as_ref().map(|u| u.session_id) == Some(session_id) {
            *guard = None;
            let _ = self.active_session_id.compare_exchange(
                session_id,
                0,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
    }

    async fn handle_asr_event(
        &self,
        event: ASREvent,
        session_id: u64,
        progress: &Arc<Mutex<SharedUtteranceProgress>>,
    ) {
        if self.active_session_id.load(Ordering::SeqCst) != session_id {
            return;
        }

        match event {
            ASREvent::Ready => {}
            ASREvent::Partial {
                committed,
                volatile,
            } => {
                let (delta, level, c_text, v_text) = match progress.lock() {
                    Ok(mut p) => {
                        let d = p.streaming.update_partial(&committed, &volatile);
                        (
                            d,
                            p.last_audio_level,
                            p.streaming.committed_prefix.clone(),
                            p.streaming.volatile_suffix.clone(),
                        )
                    }
                    Err(_) => return,
                };
                if !delta.is_empty() {
                    self.injector.apply_delta(&delta, false).await;
                }
                if self.active_session_id.load(Ordering::SeqCst) == session_id {
                    self.emit_ui_update(self.current_state(), level, c_text, v_text, None);
                }
            }
            ASREvent::Final { text, latency_ms } => {
                if let Ok(mut p) = progress.lock() {
                    p.final_asr_text = Some(text);
                    p.final_asr_latency_ms = latency_ms;
                }
            }
            ASREvent::Error { message } => {
                warn!(error = %message, "ASR stream emitted error");
                if let Ok(mut p) = progress.lock() {
                    p.asr_error = Some(message);
                }
            }
        }
    }

    fn handle_observed_edit(&self, session: wrenkey_core::ObservedEditSession) {
        match self.evolution.process_observed_edit(&session) {
            Ok(outcome) => {
                if let Ok(mut guard) = self.last_evolution_outcome.write() {
                    *guard = Some(outcome.clone());
                }
                if outcome.decision == EvolutionDecision::Learned {
                    let toast = if let Some(first) = outcome.learned_pairs.first() {
                        if outcome.learned_pairs.len() > 1 {
                            format!(
                                "Learned: {} → {} (+{} more)",
                                first.wrong_surface,
                                first.correct_surface,
                                outcome.learned_pairs.len() - 1
                            )
                        } else {
                            format!(
                                "Learned: {} → {}",
                                first.wrong_surface, first.correct_surface
                            )
                        }
                    } else {
                        "Learned new term".to_string()
                    };

                    if self.current_state() == PipelineState::Idle {
                        self.set_state(PipelineState::LearnedToast {
                            message: toast.clone(),
                        });
                    }
                    self.emit_ui_update(
                        PipelineState::LearnedToast { message: toast },
                        0.0,
                        String::new(),
                        String::new(),
                        None,
                    );
                }
            }
            Err(err) => {
                warn!(error = %err, "Self-evolution process_observed_edit failed");
            }
        }
    }
}

/// Cross-platform async voice dictation & self-evolution pipeline coordinator wiring
/// all 7 frozen `wrenkey-core` traits with strict safety and privacy guards.
pub struct VoicePipelineCoordinator {
    initial_config: WrenKeyConfig,
    inner: Arc<PipelineInner>,
}

impl VoicePipelineCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: WrenKeyConfig,
        asr: Arc<dyn AsrEngine>,
        refiner: Arc<dyn TextRefiner>,
        evolution: Arc<dyn SelfEvolutionStore>,
        hotkey: Arc<dyn HotkeyMonitor>,
        audio: Arc<dyn AudioCapture>,
        injector: Arc<dyn TextInjector>,
        observer: Arc<dyn FocusedTextObserver>,
    ) -> Self {
        Self::with_frontmost_app_provider(
            config, asr, refiner, evolution, hotkey, audio, injector, observer, None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn with_frontmost_app_provider(
        config: WrenKeyConfig,
        asr: Arc<dyn AsrEngine>,
        refiner: Arc<dyn TextRefiner>,
        evolution: Arc<dyn SelfEvolutionStore>,
        hotkey: Arc<dyn HotkeyMonitor>,
        audio: Arc<dyn AudioCapture>,
        injector: Arc<dyn TextInjector>,
        observer: Arc<dyn FocusedTextObserver>,
        frontmost_provider: Option<FrontmostAppProvider>,
    ) -> Self {
        let (ui_tx, _) = broadcast::channel(128);
        let initial_config = config.clone();
        let inner = Arc::new(PipelineInner {
            config: RwLock::new(config),
            asr,
            refiner,
            evolution,
            hotkey,
            audio,
            injector,
            observer,
            frontmost_provider,
            ui_tx,
            pipeline_state: RwLock::new(PipelineState::Idle),
            last_final_text: RwLock::new(None),
            last_evolution_outcome: RwLock::new(None),
            is_started: AtomicBool::new(false),
            next_session_id: AtomicU64::new(1),
            active_session_id: AtomicU64::new(0),
            active_utterance: AsyncMutex::new(None),
            hotkey_task: Mutex::new(None),
        });
        Self {
            initial_config,
            inner,
        }
    }

    pub fn config(&self) -> &WrenKeyConfig {
        &self.initial_config
    }

    pub fn current_config(&self) -> WrenKeyConfig {
        self.inner.current_config()
    }

    pub fn update_config(&self, new_config: WrenKeyConfig) {
        if let Ok(mut guard) = self.inner.config.write() {
            *guard = new_config;
        }
    }

    pub fn current_state(&self) -> PipelineState {
        self.inner.current_state()
    }

    pub fn latest_evolution_outcome(&self) -> Option<EvolutionOutcome> {
        self.inner
            .last_evolution_outcome
            .read()
            .ok()
            .and_then(|g| g.clone())
    }

    pub fn subscribe_ui_updates(&self) -> broadcast::Receiver<PipelineUIUpdate> {
        self.inner.ui_tx.subscribe()
    }

    pub fn start(&self) -> Result<()> {
        if self.inner.is_started.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if let Err(err) = self.inner.hotkey.start() {
            self.inner.is_started.store(false, Ordering::SeqCst);
            return Err(err);
        }

        let mut rx = self.inner.hotkey.subscribe();
        let inner = Arc::clone(&self.inner);
        let handle = tokio::spawn(async move {
            loop {
                match rx.recv().await {
                    Ok(event) => inner.handle_hotkey_event(event).await,
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });
        if let Ok(mut guard) = self.inner.hotkey_task.lock() {
            *guard = Some(handle);
        }
        info!("VoicePipelineCoordinator started");
        Ok(())
    }

    pub async fn stop(&self) {
        self.inner.is_started.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = self.inner.hotkey_task.lock() {
            if let Some(handle) = guard.take() {
                handle.abort();
            }
        }
        self.inner.hotkey.stop();
        self.inner.audio.stop_capture();
        self.inner.observer.stop_observing();

        let taken = {
            let mut guard = self.inner.active_utterance.lock().await;
            self.inner.active_session_id.store(0, Ordering::SeqCst);
            guard.take()
        };
        if let Some(mut utt) = taken {
            utt.audio_tx.take();
            if let Some(f) = utt.audio_feeder_task.take() {
                f.abort();
                let _ = f.await;
            }
            if let Some(c) = utt.asr_consumer_task.take() {
                c.abort();
                let _ = c.await;
            }
            self.inner.asr.cancel_utterance().await;
            self.inner.injector.end_utterance();
        }

        let _ = self.inner.evolution.checkpoint();
        self.inner.set_state(PipelineState::Idle);
        self.inner
            .emit_ui_update(PipelineState::Idle, 0.0, String::new(), String::new(), None);
        info!("VoicePipelineCoordinator stopped");
    }

    pub async fn handle_hotkey_event(&self, event: HotkeyEvent) {
        self.inner.handle_hotkey_event(event).await;
    }

    pub async fn warmup_models(&self) -> Result<()> {
        self.inner.asr.warmup().await?;
        self.inner.refiner.warmup().await?;
        info!("Warmed up ASR and Refiner workers");
        Ok(())
    }

    pub async fn unload_models_now(&self) {
        self.inner.asr.unload().await;
        self.inner.refiner.unload().await;
        info!("Unloaded ASR and Refiner workers on demand");
    }

    pub async fn diagnostics(&self) -> PipelineDiagnostics {
        let host_memory = current_process_memory();
        let asr_state = self.inner.asr.runtime_state().await;
        let llm_state = self.inner.refiner.runtime_state().await;
        let active_rule_count = self
            .inner
            .evolution
            .list_rules()
            .map(|rules| {
                rules
                    .into_iter()
                    .filter(|r| r.status == RuleStatus::Active)
                    .count()
            })
            .unwrap_or(0);
        let total_utterance_count = self
            .inner
            .evolution
            .list_recent_utterances(1000)
            .map(|u| u.len())
            .unwrap_or(0);

        PipelineDiagnostics {
            pipeline_state: self.current_state(),
            host_memory,
            asr_state,
            llm_state,
            active_rule_count,
            total_utterance_count,
            hardware_profile: detect_hardware_profile(),
        }
    }
}
