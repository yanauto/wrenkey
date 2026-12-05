use async_trait::async_trait;

use crate::config::WrenKeyConfig;
use crate::models::{RefinerInput, RefinerResult, Result, WorkerRuntimeState};
use crate::traits::TextRefiner;

/// Placeholder rule-only and hybrid spoken-text refiner (implemented by `core-builder`).
#[derive(Debug, Default, Clone)]
pub struct RuleOnlyRefiner;

impl RuleOnlyRefiner {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl TextRefiner for RuleOnlyRefiner {
    async fn refine(&self, input: RefinerInput) -> RefinerResult {
        RefinerResult {
            final_text: input.prematched_text,
            applied_hint_ids: Vec::new(),
            latency_ms: 0,
            used_llm: false,
            backend_name: "rule_only".to_string(),
            fallback_reason: None,
        }
    }

    async fn warmup(&self) -> Result<()> {
        Ok(())
    }

    async fn unload(&self) {}

    async fn runtime_state(&self) -> WorkerRuntimeState {
        WorkerRuntimeState::Unloaded
    }
}

#[derive(Debug, Clone)]
pub struct HybridTextRefiner {
    _config: WrenKeyConfig,
}

impl HybridTextRefiner {
    pub fn new(config: WrenKeyConfig) -> Self {
        Self { _config: config }
    }
}

#[async_trait]
impl TextRefiner for HybridTextRefiner {
    async fn refine(&self, input: RefinerInput) -> RefinerResult {
        RuleOnlyRefiner::new().refine(input).await
    }

    async fn warmup(&self) -> Result<()> {
        Ok(())
    }

    async fn unload(&self) {}

    async fn runtime_state(&self) -> WorkerRuntimeState {
        WorkerRuntimeState::Unloaded
    }
}
