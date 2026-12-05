use std::sync::Mutex;

use async_trait::async_trait;
use unicode_segmentation::UnicodeSegmentation;
use wrenkey_core::{
    now_epoch_ms, EditEndReason, EditFinalizedCallback, FocusedTextObserver, InsertionAnchor,
    ObservedEditSession, PreInsertionContext, StreamingEditDelta, TextInjector,
};

const CONTEXT_WINDOW_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedDeltaRecord {
    pub delta: StreamingEditDelta,
    pub is_final: bool,
}

struct ActiveObservation {
    anchor: InsertionAnchor,
    on_finalized: EditFinalizedCallback,
    last_non_empty_observed_text: String,
}

struct EditorState {
    text: String,
    cursor_grapheme_offset: usize,
    app_bundle_id: String,
    is_secure_field: bool,
    ax_supported: bool,
    utterance_count: usize,
    active_utterance_depth: usize,
    applied_deltas: Vec<AppliedDeltaRecord>,
    active_observation: Option<ActiveObservation>,
}

/// Zero-permission in-memory focused editor simulator implementing both `TextInjector` and
/// `FocusedTextObserver` for deterministic cross-platform end-to-end tests.
pub struct SimulatedFocusedEditor {
    state: Mutex<EditorState>,
}

impl std::fmt::Debug for SimulatedFocusedEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self.state.lock().ok();
        f.debug_struct("SimulatedFocusedEditor")
            .field("text", &guard.as_ref().map(|s| s.text.as_str()))
            .field(
                "app_bundle_id",
                &guard.as_ref().map(|s| s.app_bundle_id.as_str()),
            )
            .field(
                "is_observing",
                &guard.as_ref().map(|s| s.active_observation.is_some()),
            )
            .finish()
    }
}

impl Default for SimulatedFocusedEditor {
    fn default() -> Self {
        Self::new("")
    }
}

impl SimulatedFocusedEditor {
    pub fn new(initial_text: impl Into<String>) -> Self {
        let initial = initial_text.into();
        let cursor = initial.graphemes(true).count();
        Self {
            state: Mutex::new(EditorState {
                text: initial,
                cursor_grapheme_offset: cursor,
                app_bundle_id: "io.wrenkey.simulator".to_string(),
                is_secure_field: false,
                ax_supported: true,
                utterance_count: 0,
                active_utterance_depth: 0,
                applied_deltas: Vec::new(),
                active_observation: None,
            }),
        }
    }

    pub fn with_options(
        initial_text: impl Into<String>,
        cursor_grapheme_offset: Option<usize>,
        app_bundle_id: impl Into<String>,
        is_secure_field: bool,
        ax_supported: bool,
    ) -> Self {
        let initial = initial_text.into();
        let total = initial.graphemes(true).count();
        let cursor = cursor_grapheme_offset.unwrap_or(total).min(total);
        Self {
            state: Mutex::new(EditorState {
                text: initial,
                cursor_grapheme_offset: cursor,
                app_bundle_id: app_bundle_id.into(),
                is_secure_field,
                ax_supported,
                utterance_count: 0,
                active_utterance_depth: 0,
                applied_deltas: Vec::new(),
                active_observation: None,
            }),
        }
    }

    pub fn text(&self) -> String {
        self.state
            .lock()
            .map(|g| g.text.clone())
            .unwrap_or_default()
    }

    pub fn cursor_grapheme_offset(&self) -> usize {
        self.state
            .lock()
            .map(|g| g.cursor_grapheme_offset)
            .unwrap_or(0)
    }

    pub fn applied_deltas(&self) -> Vec<AppliedDeltaRecord> {
        self.state
            .lock()
            .map(|g| g.applied_deltas.clone())
            .unwrap_or_default()
    }

    pub fn utterance_count(&self) -> usize {
        self.state.lock().map(|g| g.utterance_count).unwrap_or(0)
    }

    pub fn active_utterance_depth(&self) -> usize {
        self.state
            .lock()
            .map(|g| g.active_utterance_depth)
            .unwrap_or(0)
    }

    pub fn is_observing(&self) -> bool {
        self.state
            .lock()
            .map(|g| g.active_observation.is_some())
            .unwrap_or(false)
    }

    pub fn configure_field(
        &self,
        text: Option<&str>,
        cursor_grapheme_offset: Option<usize>,
        app_bundle_id: Option<&str>,
        is_secure_field: Option<bool>,
        ax_supported: Option<bool>,
    ) {
        if let Ok(mut s) = self.state.lock() {
            if let Some(t) = text {
                s.text = t.to_string();
                let total = s.text.graphemes(true).count();
                s.cursor_grapheme_offset = cursor_grapheme_offset.unwrap_or(total).min(total);
            } else if let Some(c) = cursor_grapheme_offset {
                let total = s.text.graphemes(true).count();
                s.cursor_grapheme_offset = c.min(total);
            }
            if let Some(id) = app_bundle_id {
                s.app_bundle_id = id.to_string();
            }
            if let Some(sec) = is_secure_field {
                s.is_secure_field = sec;
            }
            if let Some(ax) = ax_supported {
                s.ax_supported = ax;
            }
        }
    }

    /// Simulates the user manually replacing the first occurrence of `target` with `replacement`.
    pub fn simulate_user_replace(&self, target: &str, replacement: &str) -> bool {
        let Ok(mut s) = self.state.lock() else {
            return false;
        };
        let Some(pos) = s.text.find(target) else {
            return false;
        };
        s.text.replace_range(pos..pos + target.len(), replacement);
        s.cursor_grapheme_offset = s.text.graphemes(true).count();
        if !s.text.trim().is_empty() {
            let text_clone = s.text.clone();
            if let Some(ref mut obs) = s.active_observation {
                obs.last_non_empty_observed_text = text_clone;
            }
        }
        true
    }

    /// Simulates the user setting the entire editor content directly.
    pub fn simulate_user_set_text(&self, new_text: &str, cursor_grapheme_offset: Option<usize>) {
        if let Ok(mut s) = self.state.lock() {
            s.text = new_text.to_string();
            let total = s.text.graphemes(true).count();
            s.cursor_grapheme_offset = cursor_grapheme_offset.unwrap_or(total).min(total);
            if !s.text.trim().is_empty() {
                let text_clone = s.text.clone();
                if let Some(ref mut obs) = s.active_observation {
                    obs.last_non_empty_observed_text = text_clone;
                }
            }
        }
    }

    /// Simulates pressing Enter in a chat application that clears the input box upon send.
    /// Rolling `last_non_empty_observed_text` preserves the pre-send edited content.
    pub fn simulate_chat_enter_submit(&self) {
        if let Ok(mut s) = self.state.lock() {
            if !s.text.trim().is_empty() {
                let text_clone = s.text.clone();
                if let Some(ref mut obs) = s.active_observation {
                    obs.last_non_empty_observed_text = text_clone;
                }
            }
            s.text.clear();
            s.cursor_grapheme_offset = 0;
        }
        self.finalize_observation(EditEndReason::ReturnPressed);
    }

    pub fn simulate_focus_loss(&self) {
        self.finalize_observation(EditEndReason::FocusChanged);
    }

    pub fn simulate_quiet_finalize(&self) {
        self.finalize_observation(EditEndReason::QuietAfterEdit);
    }

    pub fn simulate_timeout(&self) {
        self.finalize_observation(EditEndReason::Timeout);
    }

    fn finalize_observation(&self, end_reason: EditEndReason) {
        let payload = {
            let Ok(mut s) = self.state.lock() else {
                return;
            };
            let Some(obs) = s.active_observation.take() else {
                return;
            };
            (obs, s.text.clone())
        };

        let (obs, final_text) = payload;
        let session = ObservedEditSession {
            anchor: obs.anchor,
            final_observed_text: final_text,
            last_non_empty_observed_text: obs.last_non_empty_observed_text,
            end_reason,
            observed_at_ms: now_epoch_ms(),
        };
        (obs.on_finalized)(session);
    }
}

#[async_trait]
impl TextInjector for SimulatedFocusedEditor {
    fn begin_utterance(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.utterance_count += 1;
            s.active_utterance_depth += 1;
        }
    }

    async fn apply_delta(&self, delta: &StreamingEditDelta, is_final: bool) {
        if delta.is_empty() {
            return;
        }
        if let Ok(mut s) = self.state.lock() {
            s.applied_deltas.push(AppliedDeltaRecord {
                delta: delta.clone(),
                is_final,
            });
            let mut graphemes: Vec<String> =
                s.text.graphemes(true).map(ToOwned::to_owned).collect();
            let cursor = s.cursor_grapheme_offset.min(graphemes.len());
            let del = delta.delete_count.min(cursor);
            let del_start = cursor - del;
            if del > 0 {
                graphemes.drain(del_start..cursor);
            }
            let inserted: Vec<String> = delta
                .insert_text
                .graphemes(true)
                .map(ToOwned::to_owned)
                .collect();
            let inserted_len = inserted.len();
            graphemes.splice(del_start..del_start, inserted);
            s.text = graphemes.concat();
            s.cursor_grapheme_offset = del_start + inserted_len;
        }
    }

    fn end_utterance(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.active_utterance_depth = s.active_utterance_depth.saturating_sub(1);
        }
    }
}

impl FocusedTextObserver for SimulatedFocusedEditor {
    fn capture_pre_insertion_context(&self) -> Option<PreInsertionContext> {
        let s = self.state.lock().ok()?;
        if s.is_secure_field {
            return Some(PreInsertionContext {
                app_bundle_id: s.app_bundle_id.clone(),
                context_before: String::new(),
                context_after: String::new(),
                insert_offset: 0,
                is_secure_field: true,
            });
        }
        if !s.ax_supported {
            return Some(PreInsertionContext {
                app_bundle_id: s.app_bundle_id.clone(),
                context_before: String::new(),
                context_after: String::new(),
                insert_offset: 0,
                is_secure_field: false,
            });
        }

        let graphemes: Vec<&str> = s.text.graphemes(true).collect();
        let cursor = s.cursor_grapheme_offset.min(graphemes.len());
        let prefix: String = graphemes[..cursor].concat();
        let suffix: String = graphemes[cursor..].concat();
        let insert_offset = prefix.encode_utf16().count();

        let context_before: String = prefix
            .chars()
            .rev()
            .take(CONTEXT_WINDOW_CHARS)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let context_after: String = suffix.chars().take(CONTEXT_WINDOW_CHARS).collect();

        Some(PreInsertionContext {
            app_bundle_id: s.app_bundle_id.clone(),
            context_before,
            context_after,
            insert_offset,
            is_secure_field: false,
        })
    }

    fn start_observing(&self, anchor: InsertionAnchor, on_finalized: EditFinalizedCallback) {
        if let Ok(mut s) = self.state.lock() {
            if s.is_secure_field || !s.ax_supported {
                s.active_observation = None;
                return;
            }
            let non_empty = if s.text.trim().is_empty() {
                anchor.inserted_text.clone()
            } else {
                s.text.clone()
            };
            s.active_observation = Some(ActiveObservation {
                anchor,
                on_finalized,
                last_non_empty_observed_text: non_empty,
            });
        }
    }

    fn notify_non_synthetic_return(&self) {
        self.finalize_observation(EditEndReason::ReturnPressed);
    }

    fn notify_next_hotkey_pressed(&self) {
        self.finalize_observation(EditEndReason::NextHotkeyPressed);
    }

    fn stop_observing(&self) {
        if let Ok(mut s) = self.state.lock() {
            s.active_observation = None;
        }
    }
}
