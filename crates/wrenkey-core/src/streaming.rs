use unicode_segmentation::UnicodeSegmentation;

use crate::config::WrenKeyConstants;
use crate::models::StreamingEditDelta;

/// Incremental grapheme-cluster streaming text session with monotone `committed_prefix` freeze.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StreamingTextSession {
    committed_prefix: String,
    live_suffix: String,
    rendered_text: String,
}

impl StreamingTextSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_initial(
        committed_prefix: impl Into<String>,
        live_suffix: impl Into<String>,
    ) -> Self {
        let committed_prefix = committed_prefix.into();
        let live_suffix = live_suffix.into();
        let rendered_text = format!("{committed_prefix}{live_suffix}");
        Self {
            committed_prefix,
            live_suffix,
            rendered_text,
        }
    }

    pub fn committed_prefix(&self) -> &str {
        &self.committed_prefix
    }

    pub fn live_suffix(&self) -> &str {
        &self.live_suffix
    }

    pub fn displayed_text(&self) -> &str {
        &self.rendered_text
    }

    pub fn current_text(&self) -> &str {
        &self.rendered_text
    }

    pub fn total_displayed_graphemes(&self) -> usize {
        self.rendered_text.graphemes(true).count()
    }

    pub fn reset(&mut self) {
        self.committed_prefix.clear();
        self.live_suffix.clear();
        self.rendered_text.clear();
    }

    /// Computes a grapheme-safe incremental edit delta from the current rendered buffer to
    /// `(committed, volatile)`. When `committed` monotonically extends `committed_prefix`,
    /// already-committed graphemes are frozen so partial updates never backspace into them.
    pub fn update_partial(&mut self, committed: &str, volatile: &str) -> StreamingEditDelta {
        let delta = if let Some(newly_committed) = committed.strip_prefix(&self.committed_prefix) {
            let mut target_tail = String::with_capacity(newly_committed.len() + volatile.len());
            target_tail.push_str(newly_committed);
            target_tail.push_str(volatile);
            Self::grapheme_diff(&self.live_suffix, &target_tail)
        } else {
            let mut target_full = String::with_capacity(committed.len() + volatile.len());
            target_full.push_str(committed);
            target_full.push_str(volatile);
            Self::grapheme_diff(&self.rendered_text, &target_full)
        };

        self.committed_prefix.clear();
        self.committed_prefix.push_str(committed);
        self.live_suffix.clear();
        self.live_suffix.push_str(volatile);
        self.rebuild_rendered();
        delta
    }

    pub fn apply_partial(&mut self, committed: &str, volatile: &str) -> StreamingEditDelta {
        self.update_partial(committed, volatile)
    }

    pub fn finalize(&mut self, polished: &str) -> StreamingEditDelta {
        let delta = Self::grapheme_diff(&self.rendered_text, polished);
        self.committed_prefix.clear();
        self.committed_prefix.push_str(polished);
        self.live_suffix.clear();
        self.rebuild_rendered();
        delta
    }

    pub fn apply_final(&mut self, final_text: &str) -> StreamingEditDelta {
        self.finalize(final_text)
    }

    pub fn rollback_uncommitted(&mut self) -> StreamingEditDelta {
        let delete_count = self.live_suffix.graphemes(true).count();
        self.live_suffix.clear();
        self.rebuild_rendered();
        StreamingEditDelta::new(delete_count, "")
    }

    pub fn rollback_all(&mut self) -> StreamingEditDelta {
        let delete_count = self.rendered_text.graphemes(true).count();
        self.reset();
        StreamingEditDelta::new(delete_count, "")
    }

    /// Computes LCP edit delta in Extended Grapheme Clusters so a single Backspace keystroke
    /// aligns with how macOS and Windows delete emoji, ZWJ sequences, and combining marks.
    pub fn grapheme_diff(current: &str, target: &str) -> StreamingEditDelta {
        let current_g: Vec<&str> = current.graphemes(true).collect();
        let target_g: Vec<&str> = target.graphemes(true).collect();

        let lcp = current_g
            .iter()
            .zip(target_g.iter())
            .take_while(|(a, b)| a == b)
            .count();

        let delete_count = current_g.len().saturating_sub(lcp);
        let mut insert_text = String::new();
        for g in &target_g[lcp..] {
            insert_text.push_str(g);
        }
        StreamingEditDelta::new(delete_count, insert_text)
    }

    /// Splits `text` into chunks bounded by `max_utf16_units` (default 16) without ever
    /// splitting a UTF-16 surrogate pair or Extended Grapheme Cluster.
    pub fn split_utf16_safe_chunks(text: &str, max_utf16_units: usize) -> Vec<String> {
        split_utf16_safe_chunks(text, max_utf16_units)
    }

    fn rebuild_rendered(&mut self) {
        self.rendered_text.clear();
        self.rendered_text
            .reserve(self.committed_prefix.len() + self.live_suffix.len());
        self.rendered_text.push_str(&self.committed_prefix);
        self.rendered_text.push_str(&self.live_suffix);
    }
}

/// Splits `text` into chunks of at most `max_utf16_units` UTF-16 code units without breaking
/// surrogate pairs or Extended Grapheme Clusters (a single grapheme larger than the limit is
/// emitted intact as its own chunk).
pub fn split_utf16_safe_chunks(text: &str, max_utf16_units: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let limit = max_utf16_units.max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_utf16 = 0usize;

    for grapheme in text.graphemes(true) {
        let g_utf16 = grapheme.encode_utf16().count();
        if current_utf16 > 0 && current_utf16 + g_utf16 > limit {
            chunks.push(std::mem::take(&mut current));
            current_utf16 = 0;
        }
        current.push_str(grapheme);
        current_utf16 += g_utf16;

        if current_utf16 >= limit {
            chunks.push(std::mem::take(&mut current));
            current_utf16 = 0;
        }
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

pub fn split_utf16_safe_chunks_default(text: &str) -> Vec<String> {
    split_utf16_safe_chunks(text, WrenKeyConstants::MAX_UTF16_CHUNK_SIZE)
}

#[derive(Debug, Clone, PartialEq)]
pub struct LookbackSegmenterConfig {
    pub sample_rate: usize,
    pub decode_interval_secs: f64,
    pub min_window_before_decode_secs: f64,
    pub pause_check_start_secs: f64,
    pub lookback_secs: f64,
    pub rms_window_secs: f64,
    pub rms_hop_secs: f64,
    pub silence_rms_threshold: f32,
    pub min_committed_segment_secs: f64,
    pub hard_cap_secs: f64,
    pub full_final_pass_max_secs: f64,
}

impl Default for LookbackSegmenterConfig {
    fn default() -> Self {
        Self {
            sample_rate: WrenKeyConstants::ASR_SAMPLE_RATE_HZ as usize,
            decode_interval_secs: 0.8,
            min_window_before_decode_secs: 0.5,
            pause_check_start_secs: 4.5,
            lookback_secs: 2.0,
            rms_window_secs: 0.12,
            rms_hop_secs: 0.02,
            silence_rms_threshold: 0.015,
            min_committed_segment_secs: 2.0,
            hard_cap_secs: 7.5,
            full_final_pass_max_secs: 15.0,
        }
    }
}

impl LookbackSegmenterConfig {
    pub fn standard() -> Self {
        Self::default()
    }

    pub fn decode_interval_samples(&self) -> usize {
        (self.decode_interval_secs * self.sample_rate as f64).round() as usize
    }

    pub fn min_window_before_decode_samples(&self) -> usize {
        (self.min_window_before_decode_secs * self.sample_rate as f64).round() as usize
    }

    pub fn pause_check_start_samples(&self) -> usize {
        (self.pause_check_start_secs * self.sample_rate as f64).round() as usize
    }

    pub fn lookback_samples(&self) -> usize {
        (self.lookback_secs * self.sample_rate as f64).round() as usize
    }

    pub fn rms_window_samples(&self) -> usize {
        ((self.rms_window_secs * self.sample_rate as f64).round() as usize).max(1)
    }

    pub fn rms_hop_samples(&self) -> usize {
        ((self.rms_hop_secs * self.sample_rate as f64).round() as usize).max(1)
    }

    pub fn min_committed_segment_samples(&self) -> usize {
        (self.min_committed_segment_secs * self.sample_rate as f64).round() as usize
    }

    pub fn hard_cap_samples(&self) -> usize {
        (self.hard_cap_secs * self.sample_rate as f64).round() as usize
    }

    pub fn full_final_pass_max_samples(&self) -> usize {
        (self.full_final_pass_max_secs * self.sample_rate as f64).round() as usize
    }
}

/// 16 kHz PCM sliding-window pause detector and committed/volatile segment merger.
#[derive(Debug, Clone)]
pub struct LookbackSegmenter {
    config: LookbackSegmenterConfig,
    all_samples: Vec<f32>,
    window_start: usize,
    last_decoded_sample_count: usize,
    committed_text: String,
    last_emitted_committed: String,
    last_emitted_volatile: String,
}

impl Default for LookbackSegmenter {
    fn default() -> Self {
        Self::new()
    }
}

impl LookbackSegmenter {
    pub fn new() -> Self {
        Self::with_config(LookbackSegmenterConfig::standard())
    }

    pub fn with_config(config: LookbackSegmenterConfig) -> Self {
        Self {
            config,
            all_samples: Vec::new(),
            window_start: 0,
            last_decoded_sample_count: 0,
            committed_text: String::new(),
            last_emitted_committed: String::new(),
            last_emitted_volatile: String::new(),
        }
    }

    pub fn config(&self) -> &LookbackSegmenterConfig {
        &self.config
    }

    pub fn all_samples(&self) -> &[f32] {
        &self.all_samples
    }

    pub fn window_start(&self) -> usize {
        self.window_start
    }

    pub fn committed_text(&self) -> &str {
        &self.committed_text
    }

    pub fn total_samples(&self) -> usize {
        self.all_samples.len()
    }

    pub fn active_window_samples(&self) -> usize {
        self.all_samples.len().saturating_sub(self.window_start)
    }

    pub fn reset(&mut self) {
        self.all_samples.clear();
        self.window_start = 0;
        self.last_decoded_sample_count = 0;
        self.committed_text.clear();
        self.last_emitted_committed.clear();
        self.last_emitted_volatile.clear();
    }

    pub fn append(&mut self, samples: &[f32]) {
        if !samples.is_empty() {
            self.all_samples.extend_from_slice(samples);
        }
    }

    pub fn should_decode_partial(&self) -> bool {
        if self.active_window_samples() < self.config.min_window_before_decode_samples() {
            return false;
        }
        self.all_samples
            .len()
            .saturating_sub(self.last_decoded_sample_count)
            >= self.config.decode_interval_samples()
    }

    pub fn should_run_full_final_pass(&self) -> bool {
        !self.all_samples.is_empty()
            && self.all_samples.len() <= self.config.full_final_pass_max_samples()
    }

    pub fn active_window_slice(&self) -> &[f32] {
        if self.window_start >= self.all_samples.len() {
            return &[];
        }
        &self.all_samples[self.window_start..]
    }

    /// Scans the trailing lookback window once active audio reaches `pause_check_start_secs`,
    /// returning the midpoint of the quietest 120ms frame below `silence_rms_threshold`, or a
    /// hard-cap split once active audio reaches `hard_cap_secs`.
    pub fn find_pause_commit_cut_index(&self) -> Option<usize> {
        let total = self.all_samples.len();
        let active = total.saturating_sub(self.window_start);
        if active < self.config.pause_check_start_samples() {
            return None;
        }

        let min_commit_end = self.window_start + self.config.min_committed_segment_samples();
        let search_start = min_commit_end.max(total.saturating_sub(self.config.lookback_samples()));
        let search_end = total;

        let mut best_pos: Option<usize> = None;
        let mut best_rms = f32::MAX;

        let win = self.config.rms_window_samples();
        let hop = self.config.rms_hop_samples();
        if search_end.saturating_sub(search_start) >= win {
            let mut pos = search_start;
            while pos + win <= search_end {
                let rms = Self::rms_energy(&self.all_samples, pos, win);
                if rms < best_rms {
                    best_rms = rms;
                    best_pos = Some(pos + win / 2);
                }
                pos += hop;
            }
        }

        if let Some(pos) = best_pos {
            if best_rms < self.config.silence_rms_threshold && pos >= min_commit_end {
                return Some(pos);
            }
        }

        if active >= self.config.hard_cap_samples() {
            if let Some(pos) = best_pos {
                if pos > self.window_start + self.config.sample_rate {
                    return Some(pos);
                }
            }
            return Some(total);
        }

        None
    }

    pub fn apply_commit(&mut self, cut_index: usize, segment_text: &str) {
        let trimmed = segment_text.trim();
        if !trimmed.is_empty() {
            self.committed_text = Self::join_segments(&self.committed_text, trimmed);
        }
        self.window_start = cut_index.max(self.window_start).min(self.all_samples.len());
    }

    pub fn mark_decoded(&mut self, sample_count: usize) {
        self.last_decoded_sample_count = sample_count;
    }

    pub fn record_emitted(&mut self, committed: &str, volatile: &str) -> bool {
        if self.last_emitted_committed == committed && self.last_emitted_volatile == volatile {
            return false;
        }
        self.last_emitted_committed.clear();
        self.last_emitted_committed.push_str(committed);
        self.last_emitted_volatile.clear();
        self.last_emitted_volatile.push_str(volatile);
        true
    }

    pub fn merge_committed_and_volatile(committed: &str, volatile: &str) -> String {
        let cleaned_volatile = Self::strip_unstable_trailing_punctuation(volatile);
        Self::join_segments(committed, &cleaned_volatile)
    }

    pub fn strip_unstable_trailing_punctuation(text: &str) -> String {
        const UNSTABLE_TRAILING: &[char] = &[
            '。', '，', '？', '！', '、', '.', ',', '?', '!', '…', ' ', '\t', '\n', '\r',
        ];
        text.trim().trim_end_matches(UNSTABLE_TRAILING).to_string()
    }

    /// Joins two decoded segments without boundary duplication and inserts a space when two
    /// ASCII words meet across a segment boundary.
    pub fn join_segments(lhs: &str, rhs: &str) -> String {
        let a = lhs.trim();
        let b = rhs.trim();
        if a.is_empty() {
            return b.to_string();
        }
        if b.is_empty() {
            return a.to_string();
        }

        // Strip overlapping suffix/prefix of >= 2 graphemes emitted across a pause boundary
        // without disturbing legitimate 1-char reduplication ("看看", "谢谢").
        let a_g: Vec<&str> = a.graphemes(true).collect();
        let b_g: Vec<&str> = b.graphemes(true).collect();
        let max_overlap = a_g.len().min(b_g.len()).min(12);
        let mut overlap = 0usize;
        for k in (2..=max_overlap).rev() {
            if a_g[a_g.len() - k..] == b_g[..k] {
                overlap = k;
                break;
            }
        }
        if overlap > 0 {
            let mut merged = String::from(a);
            for g in &b_g[overlap..] {
                merged.push_str(g);
            }
            return merged;
        }

        let needs_space = a
            .chars()
            .last()
            .zip(b.chars().next())
            .is_some_and(|(last, first)| last.is_ascii_alphabetic() && first.is_ascii_alphabetic());
        if needs_space {
            format!("{a} {b}")
        } else {
            format!("{a}{b}")
        }
    }

    pub fn rms_energy(samples: &[f32], start: usize, length: usize) -> f32 {
        if length == 0 || start >= samples.len() || start + length > samples.len() {
            return 0.0;
        }
        let mut sum = 0.0_f64;
        for &sample in &samples[start..start + length] {
            let v = if sample.is_finite() {
                sample as f64
            } else {
                0.0
            };
            sum += v * v;
        }
        (sum / length as f64).sqrt() as f32
    }
}
