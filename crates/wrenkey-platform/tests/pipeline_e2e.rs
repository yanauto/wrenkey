use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::{broadcast, mpsc};
use wrenkey_core::{
    now_epoch_ms, ASREvent, ASRSessionOptions, ApplyMode, AsrEngine, AudioCapture,
    AudioChunkCallback, CorrectionHint, CorrectionPair, EditEndReason, EditEventRecord,
    EvolutionDecision, EvolutionOutcome, HotkeyEvent, HotkeyMonitor, InsertionAnchor, LexiconRule,
    MatchKind, ObservedEditSession, PipelineState, RefinerInput, RefinerResult, Result, RuleStatus,
    SelfEvolutionStore, TermKind, TextRefiner, UtteranceRecord, WorkerRuntimeState, WrenKeyConfig,
};
use wrenkey_platform::{SimulatedFocusedEditor, VoicePipelineCoordinator};

struct MockHotkeyMonitor {
    tx: broadcast::Sender<HotkeyEvent>,
    active: AtomicBool,
}

impl MockHotkeyMonitor {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(32);
        Self {
            tx,
            active: AtomicBool::new(false),
        }
    }
}

impl HotkeyMonitor for MockHotkeyMonitor {
    fn start(&self) -> Result<()> {
        self.active.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self) {
        self.active.store(false, Ordering::SeqCst);
    }
    fn subscribe(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }
    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

struct MockAudioCapture {
    capturing: AtomicBool,
}

impl MockAudioCapture {
    fn new() -> Self {
        Self {
            capturing: AtomicBool::new(false),
        }
    }
}

impl AudioCapture for MockAudioCapture {
    fn start_capture(&self, on_chunk: AudioChunkCallback) -> Result<()> {
        self.capturing.store(true, Ordering::SeqCst);
        on_chunk(vec![0.1; 1600], 0.4);
        Ok(())
    }
    fn stop_capture(&self) {
        self.capturing.store(false, Ordering::SeqCst);
    }
    fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }
}

struct ScriptedUtterance {
    partials: Vec<(String, String)>,
    final_text: String,
}

struct ScriptedAsrEngine {
    queue: Mutex<VecDeque<ScriptedUtterance>>,
    seen_options: Mutex<Vec<ASRSessionOptions>>,
    active_tx: Mutex<Option<(mpsc::Sender<ASREvent>, String)>>,
    warmed_up: AtomicUsize,
    unloaded: AtomicUsize,
}

impl ScriptedAsrEngine {
    fn new(utterances: Vec<ScriptedUtterance>) -> Self {
        Self {
            queue: Mutex::new(utterances.into()),
            seen_options: Mutex::new(Vec::new()),
            active_tx: Mutex::new(None),
            warmed_up: AtomicUsize::new(0),
            unloaded: AtomicUsize::new(0),
        }
    }

    fn seen_options(&self) -> Vec<ASRSessionOptions> {
        self.seen_options.lock().unwrap().clone()
    }
}

#[async_trait]
impl AsrEngine for ScriptedAsrEngine {
    async fn start_utterance(
        &self,
        options: ASRSessionOptions,
    ) -> Result<mpsc::Receiver<ASREvent>> {
        self.seen_options.lock().unwrap().push(options);
        let script = self
            .queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(ScriptedUtterance {
                partials: Vec::new(),
                final_text: String::new(),
            });
        let (tx, rx) = mpsc::channel(32);
        let _ = tx.send(ASREvent::Ready).await;
        for (c, v) in script.partials {
            let _ = tx
                .send(ASREvent::Partial {
                    committed: c,
                    volatile: v,
                })
                .await;
        }
        *self.active_tx.lock().unwrap() = Some((tx, script.final_text));
        Ok(rx)
    }

    async fn feed_audio(&self, _pcm_16k_f32: &[f32]) -> Result<()> {
        Ok(())
    }

    async fn finish_utterance(&self) -> Result<()> {
        let taken = self.active_tx.lock().unwrap().take();
        if let Some((tx, final_text)) = taken {
            let _ = tx
                .send(ASREvent::Final {
                    text: final_text,
                    latency_ms: 42,
                })
                .await;
        }
        Ok(())
    }

    async fn cancel_utterance(&self) {
        let _ = self.active_tx.lock().unwrap().take();
    }

    async fn warmup(&self) -> Result<()> {
        self.warmed_up.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn unload(&self) {
        self.unloaded.fetch_add(1, Ordering::SeqCst);
    }

    async fn runtime_state(&self) -> WorkerRuntimeState {
        if self.warmed_up.load(Ordering::SeqCst) > self.unloaded.load(Ordering::SeqCst) {
            WorkerRuntimeState::Ready {
                pid: std::process::id(),
                memory_bytes: Some(128 * 1024 * 1024),
            }
        } else {
            WorkerRuntimeState::Unloaded
        }
    }
}

struct ScriptedRefiner {
    delay_ms: u64,
    strip_filler: bool,
    seen_inputs: Mutex<Vec<RefinerInput>>,
    warmed_up: AtomicUsize,
    unloaded: AtomicUsize,
}

impl ScriptedRefiner {
    fn new(delay_ms: u64) -> Self {
        Self {
            delay_ms,
            strip_filler: true,
            seen_inputs: Mutex::new(Vec::new()),
            warmed_up: AtomicUsize::new(0),
            unloaded: AtomicUsize::new(0),
        }
    }

    fn seen_inputs(&self) -> Vec<RefinerInput> {
        self.seen_inputs.lock().unwrap().clone()
    }
}

#[async_trait]
impl TextRefiner for ScriptedRefiner {
    async fn refine(&self, input: RefinerInput) -> RefinerResult {
        self.seen_inputs.lock().unwrap().push(input.clone());
        if self.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.delay_ms)).await;
        }
        let mut out = input.prematched_text.clone();
        if self.strip_filler {
            out = out.replace("嗯，", "");
        }
        let mut applied_hint_ids = Vec::new();
        for hint in &input.hints {
            if out.contains(&hint.wrong_surface) {
                out = out.replace(&hint.wrong_surface, &hint.correct_surface);
                applied_hint_ids.push(hint.pair_id);
            }
        }
        if !out.ends_with('。') && !out.is_empty() {
            out.push('。');
        }
        RefinerResult {
            final_text: out,
            applied_hint_ids,
            latency_ms: self.delay_ms.max(10),
            used_llm: true,
            backend_name: "scripted-refiner".to_string(),
            fallback_reason: None,
        }
    }

    async fn warmup(&self) -> Result<()> {
        self.warmed_up.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    async fn unload(&self) {
        self.unloaded.fetch_add(1, Ordering::SeqCst);
    }

    async fn runtime_state(&self) -> WorkerRuntimeState {
        if self.warmed_up.load(Ordering::SeqCst) > self.unloaded.load(Ordering::SeqCst) {
            WorkerRuntimeState::Ready {
                pid: std::process::id(),
                memory_bytes: Some(256 * 1024 * 1024),
            }
        } else {
            WorkerRuntimeState::Unloaded
        }
    }
}

/// Minimal in-memory SelfEvolutionStore double implementing real learn -> hotword/hint feedback
/// for platform E2E testing without relying on `wrenkey-core`'s SQLite implementation.
struct InMemoryEvolutionDouble {
    utterances: Mutex<Vec<InsertionAnchor>>,
    sessions: Mutex<Vec<ObservedEditSession>>,
    pairs: Mutex<Vec<CorrectionPair>>,
    expected_learning: Mutex<Option<(String, String)>>,
}

impl InMemoryEvolutionDouble {
    fn new(expected_wrong: &str, expected_right: &str) -> Self {
        Self {
            utterances: Mutex::new(Vec::new()),
            sessions: Mutex::new(Vec::new()),
            pairs: Mutex::new(Vec::new()),
            expected_learning: Mutex::new(Some((
                expected_wrong.to_string(),
                expected_right.to_string(),
            ))),
        }
    }

    fn utterance_count(&self) -> usize {
        self.utterances.lock().unwrap().len()
    }

    fn observed_sessions(&self) -> Vec<ObservedEditSession> {
        self.sessions.lock().unwrap().clone()
    }
}

impl SelfEvolutionStore for InMemoryEvolutionDouble {
    fn record_utterance(&self, anchor: &InsertionAnchor) -> Result<()> {
        self.utterances.lock().unwrap().push(anchor.clone());
        Ok(())
    }

    fn process_observed_edit(&self, session: &ObservedEditSession) -> Result<EvolutionOutcome> {
        self.sessions.lock().unwrap().push(session.clone());
        // Chat Enter-submit protection: inspect `last_non_empty_observed_text` when `final_observed_text` cleared.
        let effective = if session.final_observed_text.trim().is_empty() {
            &session.last_non_empty_observed_text
        } else {
            &session.final_observed_text
        };

        let target = self.expected_learning.lock().unwrap().clone();
        if let Some((wrong, right)) = target {
            if session.anchor.inserted_text.contains(&wrong) && effective.contains(&right) {
                let pair = CorrectionPair {
                    id: 1,
                    rule_id: 1,
                    wrong_surface: wrong.clone(),
                    wrong_surface_norm: wrong.to_lowercase(),
                    wrong_pinyin_key: String::new(),
                    wrong_fuzzy_key: String::new(),
                    wrong_skeleton: String::new(),
                    correct_surface: right.clone(),
                    match_kind: MatchKind::Homophone,
                    phonetic_score: 0.95,
                    apply_mode: ApplyMode::LlmHint,
                    confidence: 0.9,
                    confirm_count: 1,
                    applied_count: 0,
                    revert_count: 0,
                    app_scope: "*".to_string(),
                    created_at_ms: now_epoch_ms(),
                    updated_at_ms: now_epoch_ms(),
                    last_applied_at_ms: None,
                };
                self.pairs.lock().unwrap().push(pair.clone());
                return Ok(EvolutionOutcome {
                    decision: EvolutionDecision::Learned,
                    reject_reason: None,
                    learned_pairs: vec![pair],
                    reverted_pair_ids: Vec::new(),
                    lcs_ratio: 0.85,
                    observed_span: effective.clone(),
                });
            }
        }

        Ok(EvolutionOutcome {
            decision: EvolutionDecision::Rejected,
            reject_reason: Some("NO_CHANGE".to_string()),
            learned_pairs: Vec::new(),
            reverted_pair_ids: Vec::new(),
            lcs_ratio: 1.0,
            observed_span: effective.clone(),
        })
    }

    fn export_asr_hotwords(&self, limit: usize) -> Result<Vec<String>> {
        Ok(self
            .pairs
            .lock()
            .unwrap()
            .iter()
            .take(limit)
            .map(|p| p.correct_surface.clone())
            .collect())
    }

    fn apply_deterministic_prematch(
        &self,
        text: &str,
        _app_bundle_id: Option<&str>,
    ) -> Result<(String, Vec<i64>)> {
        Ok((text.to_string(), Vec::new()))
    }

    fn retrieve_llm_hints(
        &self,
        text: &str,
        _app_bundle_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CorrectionHint>> {
        Ok(self
            .pairs
            .lock()
            .unwrap()
            .iter()
            .filter(|p| text.contains(&p.wrong_surface))
            .take(limit)
            .map(|p| CorrectionHint {
                pair_id: p.id,
                rule_id: p.rule_id,
                wrong_surface: p.wrong_surface.clone(),
                correct_surface: p.correct_surface.clone(),
                confidence: p.confidence,
                match_score: p.phonetic_score,
                app_scope: p.app_scope.clone(),
            })
            .collect())
    }

    fn list_rules(&self) -> Result<Vec<LexiconRule>> {
        Ok(self
            .pairs
            .lock()
            .unwrap()
            .iter()
            .map(|p| LexiconRule {
                id: p.rule_id,
                canonical_term: p.correct_surface.clone(),
                pinyin_key: String::new(),
                fuzzy_pinyin_key: String::new(),
                phonetic_skeleton: String::new(),
                term_kind: TermKind::ChineseTerm,
                status: RuleStatus::Active,
                priority_weight: 1.0,
                confirm_count: 1,
                hit_count: 0,
                reject_count: 0,
                pinned_by_user: false,
                created_at_ms: p.created_at_ms,
                updated_at_ms: p.updated_at_ms,
                last_used_at_ms: None,
            })
            .collect())
    }

    fn list_correction_pairs(&self) -> Result<Vec<CorrectionPair>> {
        Ok(self.pairs.lock().unwrap().clone())
    }

    fn list_recent_utterances(&self, limit: usize) -> Result<Vec<UtteranceRecord>> {
        Ok(self
            .utterances
            .lock()
            .unwrap()
            .iter()
            .take(limit)
            .map(|a| UtteranceRecord {
                id: a.utterance_id.clone(),
                created_at_ms: a.created_at_ms,
                app_bundle_id: a.app_bundle_id.clone(),
                raw_asr_text: a.raw_asr_text.clone(),
                prematched_text: a.prematched_text.clone(),
                inserted_text: a.inserted_text.clone(),
                context_before: a.context_before.clone(),
                context_after: a.context_after.clone(),
                insert_offset: a.insert_offset,
                applied_rule_ids: a.applied_rule_ids.clone(),
                asr_latency_ms: a.asr_latency_ms,
                llm_latency_ms: a.llm_latency_ms,
            })
            .collect())
    }

    fn list_recent_edit_events(&self, _limit: usize) -> Result<Vec<EditEventRecord>> {
        Ok(Vec::new())
    }

    fn add_manual_rule(&self, _wrong: &str, _correct: &str, _pinned: bool) -> Result<()> {
        Ok(())
    }
    fn set_pair_status(&self, _id: i64, _mode: ApplyMode) -> Result<()> {
        Ok(())
    }
    fn delete_pair(&self, _id: i64) -> Result<()> {
        Ok(())
    }
    fn checkpoint(&self) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn e2e_streaming_polish_manual_edit_and_second_utterance_feedback() {
    let editor = Arc::new(SimulatedFocusedEditor::with_options(
        "笔记：",
        None,
        "com.example.Notes",
        false,
        true,
    ));
    let asr = Arc::new(ScriptedAsrEngine::new(vec![
        ScriptedUtterance {
            partials: vec![
                ("".to_string(), "我用都包".to_string()),
                ("".to_string(), "我用都包测试".to_string()),
            ],
            final_text: "嗯，我用都包测试".to_string(),
        },
        ScriptedUtterance {
            partials: vec![("".to_string(), "再次打开都包".to_string())],
            final_text: "再次打开都包".to_string(),
        },
    ]));
    let refiner = Arc::new(ScriptedRefiner::new(5));
    let evolution = Arc::new(InMemoryEvolutionDouble::new("都包", "豆包"));
    let hotkey = Arc::new(MockHotkeyMonitor::new());
    let audio = Arc::new(MockAudioCapture::new());

    let coordinator = VoicePipelineCoordinator::new(
        WrenKeyConfig::default(),
        asr.clone(),
        refiner.clone(),
        evolution.clone(),
        hotkey,
        audio,
        editor.clone(),
        editor.clone(),
    );
    let mut ui_rx = coordinator.subscribe_ui_updates();

    // Utterance 1: stream partials -> polish -> manual edit -> learn.
    coordinator
        .handle_hotkey_event(HotkeyEvent::HoldStarted)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(editor.text(), "笔记：我用都包测试");

    coordinator.handle_hotkey_event(HotkeyEvent::Released).await;
    assert_eq!(editor.text(), "笔记：我用都包测试。");
    assert_eq!(evolution.utterance_count(), 1);
    assert!(editor.is_observing());

    // User manually fixes 都包 -> 豆包 and stops editing.
    assert!(editor.simulate_user_replace("都包", "豆包"));
    editor.simulate_quiet_finalize();

    let outcome = coordinator
        .latest_evolution_outcome()
        .expect("evolution outcome");
    assert_eq!(outcome.decision, EvolutionDecision::Learned);

    // Learned toast emitted on UI broadcast channel.
    let mut saw_toast = false;
    while let Ok(upd) = ui_rx.try_recv() {
        if let PipelineState::LearnedToast { message } = upd.state {
            assert!(message.contains("都包") && message.contains("豆包"));
            saw_toast = true;
        }
    }
    assert!(saw_toast, "expected LearnedToast UI update");

    // Utterance 2: receives hotwords in ASR AND correction hints in Refiner!
    editor.configure_field(Some(""), None, None, None, None);
    coordinator
        .handle_hotkey_event(HotkeyEvent::HoldStarted)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    coordinator.handle_hotkey_event(HotkeyEvent::Released).await;

    let asr_opts = asr.seen_options();
    assert_eq!(asr_opts.len(), 2);
    assert!(asr_opts[0].vocabulary.is_empty());
    assert_eq!(asr_opts[1].vocabulary, vec!["豆包".to_string()]);

    let refiner_inputs = refiner.seen_inputs();
    assert_eq!(refiner_inputs.len(), 2);
    assert_eq!(refiner_inputs[1].hints.len(), 1);
    assert_eq!(refiner_inputs[1].hints[0].correct_surface, "豆包");
    assert_eq!(editor.text(), "再次打开豆包。");

    // Verify warmup, unload, and diagnostics APIs.
    coordinator.warmup_models().await.expect("warmup");
    let diag_warm = coordinator.diagnostics().await;
    assert!(matches!(
        diag_warm.asr_state,
        WorkerRuntimeState::Ready { .. }
    ));
    assert!(matches!(
        diag_warm.llm_state,
        WorkerRuntimeState::Ready { .. }
    ));
    assert_eq!(diag_warm.active_rule_count, 1);
    assert_eq!(diag_warm.total_utterance_count, 2);

    coordinator.unload_models_now().await;
    let diag_cold = coordinator.diagnostics().await;
    assert_eq!(diag_cold.asr_state, WorkerRuntimeState::Unloaded);
    assert_eq!(diag_cold.llm_state, WorkerRuntimeState::Unloaded);
}

#[tokio::test]
async fn e2e_chat_enter_submit_preserves_last_non_empty_text() {
    let editor = Arc::new(SimulatedFocusedEditor::with_options(
        "",
        None,
        "com.example.Chat",
        false,
        true,
    ));
    let asr = Arc::new(ScriptedAsrEngine::new(vec![ScriptedUtterance {
        partials: vec![("".to_string(), "使用酷伯测试".to_string())],
        final_text: "使用酷伯测试".to_string(),
    }]));
    let refiner = Arc::new(ScriptedRefiner::new(0));
    let evolution = Arc::new(InMemoryEvolutionDouble::new("酷伯", "Kube"));

    let coordinator = VoicePipelineCoordinator::new(
        WrenKeyConfig::default(),
        asr,
        refiner,
        evolution.clone(),
        Arc::new(MockHotkeyMonitor::new()),
        Arc::new(MockAudioCapture::new()),
        editor.clone(),
        editor.clone(),
    );

    coordinator
        .handle_hotkey_event(HotkeyEvent::HoldStarted)
        .await;
    tokio::time::sleep(Duration::from_millis(15)).await;
    coordinator.handle_hotkey_event(HotkeyEvent::Released).await;
    assert_eq!(editor.text(), "使用酷伯测试。");

    // User fixes 酷伯 -> Kube, then presses Enter in chat (clearing input box to "").
    assert!(editor.simulate_user_replace("酷伯", "Kube"));
    editor.simulate_chat_enter_submit();
    assert_eq!(editor.text(), "");

    let sessions = evolution.observed_sessions();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].final_observed_text, "");
    assert_eq!(sessions[0].last_non_empty_observed_text, "使用Kube测试。");
    assert_eq!(sessions[0].end_reason, EditEndReason::ReturnPressed);
    assert_eq!(
        coordinator.latest_evolution_outcome().unwrap().decision,
        EvolutionDecision::Learned
    );
}

#[tokio::test]
async fn e2e_chord_rollback_reverts_uncommitted_text_cleanly() {
    let editor = Arc::new(SimulatedFocusedEditor::new("前缀 "));
    let asr = Arc::new(ScriptedAsrEngine::new(vec![ScriptedUtterance {
        partials: vec![("".to_string(), "误触草稿".to_string())],
        final_text: "误触草稿".to_string(),
    }]));
    let evolution = Arc::new(InMemoryEvolutionDouble::new("x", "y"));

    let coordinator = VoicePipelineCoordinator::new(
        WrenKeyConfig::default(),
        asr,
        Arc::new(ScriptedRefiner::new(0)),
        evolution.clone(),
        Arc::new(MockHotkeyMonitor::new()),
        Arc::new(MockAudioCapture::new()),
        editor.clone(),
        editor.clone(),
    );

    coordinator
        .handle_hotkey_event(HotkeyEvent::HoldStarted)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(editor.text(), "前缀 误触草稿");

    coordinator
        .handle_hotkey_event(HotkeyEvent::ChordCancelled)
        .await;
    assert_eq!(editor.text(), "前缀 ");
    assert_eq!(evolution.utterance_count(), 0);
    assert!(!editor.is_observing());
    assert_eq!(coordinator.current_state(), PipelineState::Idle);
}

#[tokio::test]
async fn e2e_secure_field_skips_db_write_and_observation() {
    let editor = Arc::new(SimulatedFocusedEditor::with_options(
        "",
        None,
        "com.example.PasswordDialog",
        true,
        true,
    ));
    let asr = Arc::new(ScriptedAsrEngine::new(vec![ScriptedUtterance {
        partials: vec![("".to_string(), "secret-phrase".to_string())],
        final_text: "secret-phrase".to_string(),
    }]));
    let evolution = Arc::new(InMemoryEvolutionDouble::new("secret", "public"));

    let coordinator = VoicePipelineCoordinator::new(
        WrenKeyConfig::default(),
        asr,
        Arc::new(ScriptedRefiner::new(0)),
        evolution.clone(),
        Arc::new(MockHotkeyMonitor::new()),
        Arc::new(MockAudioCapture::new()),
        editor.clone(),
        editor.clone(),
    );

    coordinator
        .handle_hotkey_event(HotkeyEvent::HoldStarted)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    coordinator.handle_hotkey_event(HotkeyEvent::Released).await;

    assert_eq!(editor.text(), "secret-phrase。");
    assert_eq!(
        evolution.utterance_count(),
        0,
        "secure field utterances must NEVER be persisted"
    );
    assert!(
        !editor.is_observing(),
        "secure field must NEVER start edit observation"
    );
}

#[tokio::test]
async fn e2e_frontmost_app_switch_during_refinement_skips_final_injection() {
    let editor = Arc::new(SimulatedFocusedEditor::with_options(
        "",
        None,
        "com.example.Notes",
        false,
        true,
    ));
    let asr = Arc::new(ScriptedAsrEngine::new(vec![ScriptedUtterance {
        partials: vec![("".to_string(), "草稿内容".to_string())],
        final_text: "嗯，草稿内容".to_string(),
    }]));
    let refiner = Arc::new(ScriptedRefiner::new(80));
    let evolution = Arc::new(InMemoryEvolutionDouble::new("草稿", "终稿"));
    let frontmost = Arc::new(Mutex::new("com.example.Notes".to_string()));

    let coordinator = Arc::new(VoicePipelineCoordinator::with_frontmost_app_provider(
        WrenKeyConfig::default(),
        asr,
        refiner,
        evolution.clone(),
        Arc::new(MockHotkeyMonitor::new()),
        Arc::new(MockAudioCapture::new()),
        editor.clone(),
        editor.clone(),
        Some(Arc::new({
            let f = Arc::clone(&frontmost);
            move || Some(f.lock().unwrap().clone())
        })),
    ));

    coordinator
        .handle_hotkey_event(HotkeyEvent::HoldStarted)
        .await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(editor.text(), "草稿内容");

    let coord_finish = Arc::clone(&coordinator);
    let finish_task = tokio::spawn(async move {
        coord_finish
            .handle_hotkey_event(HotkeyEvent::Released)
            .await;
    });

    // User switches from Notes to Terminal while LLM refinement is in flight.
    tokio::time::sleep(Duration::from_millis(25)).await;
    *frontmost.lock().unwrap() = "com.example.Terminal".to_string();

    finish_task.await.expect("finish task");

    // Must skip final backspaces/paste so Terminal is never corrupted.
    assert_eq!(editor.text(), "草稿内容");
    assert_eq!(evolution.utterance_count(), 0);
    assert!(!editor.is_observing());
    assert_eq!(coordinator.current_state(), PipelineState::Idle);
}
