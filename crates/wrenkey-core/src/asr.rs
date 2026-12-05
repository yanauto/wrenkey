use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::config::WrenKeyConfig;
use crate::models::{ASREvent, ASRSessionOptions, Result, WorkerRuntimeState, WrenKeyError};
use crate::traits::AsrEngine;

/// Placeholder ephemeral ASR child-worker manager (implemented by `core-builder`).
#[derive(Debug, Clone)]
pub struct AsrWorkerManager {
    _config: WrenKeyConfig,
}

impl AsrWorkerManager {
    pub fn new(config: WrenKeyConfig) -> Self {
        Self { _config: config }
    }
}

#[async_trait]
impl AsrEngine for AsrWorkerManager {
    async fn start_utterance(
        &self,
        _options: ASRSessionOptions,
    ) -> Result<mpsc::Receiver<ASREvent>> {
        Err(WrenKeyError::Asr("ASR worker manager not yet implemented".to_string()))
    }

    async fn feed_audio(&self, _pcm_16k_f32: &[f32]) -> Result<()> {
        Ok(())
    }

    async fn finish_utterance(&self) -> Result<()> {
        Ok(())
    }

    async fn cancel_utterance(&self) {}

    async fn warmup(&self) -> Result<()> {
        Ok(())
    }

    async fn unload(&self) {}

    async fn runtime_state(&self) -> WorkerRuntimeState {
        WorkerRuntimeState::Unloaded
    }
}
