use std::sync::Arc;

use tokio::sync::broadcast;
use wrenkey_core::{
    AsrEngine, AudioCapture, FocusedTextObserver, HotkeyMonitor, PipelineState, PipelineUIUpdate,
    SelfEvolutionStore, TextInjector, TextRefiner, WrenKeyConfig,
};

/// Voice dictation & self-evolution pipeline coordinator stub (full implementation owned by `worker-platform-builder`).
pub struct VoicePipelineCoordinator {
    config: WrenKeyConfig,
    _asr: Arc<dyn AsrEngine>,
    _refiner: Arc<dyn TextRefiner>,
    _evolution: Arc<dyn SelfEvolutionStore>,
    _hotkey: Arc<dyn HotkeyMonitor>,
    _audio: Arc<dyn AudioCapture>,
    _injector: Arc<dyn TextInjector>,
    _observer: Arc<dyn FocusedTextObserver>,
    ui_tx: broadcast::Sender<PipelineUIUpdate>,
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
        let (ui_tx, _) = broadcast::channel(64);
        Self {
            config,
            _asr: asr,
            _refiner: refiner,
            _evolution: evolution,
            _hotkey: hotkey,
            _audio: audio,
            _injector: injector,
            _observer: observer,
            ui_tx,
        }
    }

    pub fn config(&self) -> &WrenKeyConfig {
        &self.config
    }

    pub fn current_state(&self) -> PipelineState {
        PipelineState::Idle
    }

    pub fn subscribe_ui_updates(&self) -> broadcast::Receiver<PipelineUIUpdate> {
        self.ui_tx.subscribe()
    }
}
