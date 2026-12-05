use std::sync::Mutex;

use async_trait::async_trait;
use wrenkey_core::{
    EditFinalizedCallback, FocusedTextObserver, InsertionAnchor, PreInsertionContext,
    StreamingEditDelta, TextInjector,
};

/// Zero-permission in-memory focused editor simulator for automated end-to-end tests
/// (full implementation owned by `worker-platform-builder`).
#[derive(Debug, Default)]
pub struct SimulatedFocusedEditor {
    text: Mutex<String>,
}

impl SimulatedFocusedEditor {
    pub fn new(initial_text: impl Into<String>) -> Self {
        Self {
            text: Mutex::new(initial_text.into()),
        }
    }

    pub fn text(&self) -> String {
        self.text.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

#[async_trait]
impl TextInjector for SimulatedFocusedEditor {
    fn begin_utterance(&self) {}

    async fn apply_delta(&self, delta: &StreamingEditDelta, _is_final: bool) {
        if let Ok(mut buf) = self.text.lock() {
            for _ in 0..delta.delete_count {
                buf.pop();
            }
            buf.push_str(&delta.insert_text);
        }
    }

    fn end_utterance(&self) {}
}

impl FocusedTextObserver for SimulatedFocusedEditor {
    fn capture_pre_insertion_context(&self) -> Option<PreInsertionContext> {
        let content = self.text();
        let len = content.chars().count();
        Some(PreInsertionContext {
            app_bundle_id: "io.wrenkey.simulator".to_string(),
            context_before: content,
            context_after: String::new(),
            insert_offset: len,
            is_secure_field: false,
        })
    }

    fn start_observing(&self, _anchor: InsertionAnchor, _on_finalized: EditFinalizedCallback) {}

    fn notify_non_synthetic_return(&self) {}

    fn notify_next_hotkey_pressed(&self) {}

    fn stop_observing(&self) {}
}
