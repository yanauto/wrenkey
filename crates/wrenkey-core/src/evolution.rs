use std::path::Path;

use crate::models::{
    ApplyMode, CorrectionHint, CorrectionPair, EditEventRecord, EvolutionDecision,
    EvolutionOutcome, InsertionAnchor, LexiconRule, ObservedEditSession, Result, UtteranceRecord,
};
use crate::traits::SelfEvolutionStore;

/// Placeholder SQLite WAL self-evolution store (implemented by `core-builder`).
#[derive(Debug, Default)]
pub struct SqliteEvolutionStore;

impl SqliteEvolutionStore {
    pub fn open(_db_path: &Path) -> Result<Self> {
        Ok(Self)
    }

    pub fn open_in_memory() -> Result<Self> {
        Ok(Self)
    }
}

impl SelfEvolutionStore for SqliteEvolutionStore {
    fn record_utterance(&self, _anchor: &InsertionAnchor) -> Result<()> {
        Ok(())
    }

    fn process_observed_edit(&self, session: &ObservedEditSession) -> Result<EvolutionOutcome> {
        Ok(EvolutionOutcome {
            decision: EvolutionDecision::Rejected,
            reject_reason: Some("NOT_IMPLEMENTED".to_string()),
            learned_pairs: Vec::new(),
            reverted_pair_ids: Vec::new(),
            lcs_ratio: 0.0,
            observed_span: session.final_observed_text.clone(),
        })
    }

    fn export_asr_hotwords(&self, _limit: usize) -> Result<Vec<String>> {
        Ok(Vec::new())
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
        _text: &str,
        _app_bundle_id: Option<&str>,
        _limit: usize,
    ) -> Result<Vec<CorrectionHint>> {
        Ok(Vec::new())
    }

    fn list_rules(&self) -> Result<Vec<LexiconRule>> {
        Ok(Vec::new())
    }

    fn list_correction_pairs(&self) -> Result<Vec<CorrectionPair>> {
        Ok(Vec::new())
    }

    fn list_recent_utterances(&self, _limit: usize) -> Result<Vec<UtteranceRecord>> {
        Ok(Vec::new())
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
