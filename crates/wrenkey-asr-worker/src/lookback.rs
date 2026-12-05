use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LookbackWindowConfig {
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
    pub min_volatile_tail_secs: f64,
}

impl Default for LookbackWindowConfig {
    fn default() -> Self {
        Self::standard()
    }
}

impl LookbackWindowConfig {
    pub const fn standard() -> Self {
        Self {
            sample_rate: 16_000,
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
            min_volatile_tail_secs: 0.35,
        }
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

    pub fn min_volatile_tail_samples(&self) -> usize {
        (self.min_volatile_tail_secs * self.sample_rate as f64).round() as usize
    }
}

#[derive(Debug, Clone)]
pub struct LookbackWindowState {
    config: LookbackWindowConfig,
    all_samples: Vec<f32>,
    window_start: usize,
    last_decoded_sample_count: usize,
    committed_text: String,
    last_emitted_committed: String,
    last_emitted_volatile: String,
}

impl Default for LookbackWindowState {
    fn default() -> Self {
        Self::new(LookbackWindowConfig::standard())
    }
}

impl LookbackWindowState {
    pub fn new(config: LookbackWindowConfig) -> Self {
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

    pub fn config(&self) -> LookbackWindowConfig {
        self.config
    }

    pub fn reset(&mut self) {
        self.all_samples.clear();
        self.all_samples.shrink_to_fit();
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

    pub fn all_samples(&self) -> &[f32] {
        &self.all_samples
    }

    pub fn window_start(&self) -> usize {
        self.window_start
    }

    pub fn total_samples(&self) -> usize {
        self.all_samples.len()
    }

    pub fn active_window_samples(&self) -> usize {
        self.all_samples.len().saturating_sub(self.window_start)
    }

    pub fn committed_text(&self) -> &str {
        &self.committed_text
    }

    pub fn should_decode_partial(&self) -> bool {
        if self.active_window_samples() < self.config.min_window_before_decode_samples() {
            return false;
        }
        let delta = self
            .all_samples
            .len()
            .saturating_sub(self.last_decoded_sample_count);
        delta >= self.config.decode_interval_samples()
    }

    pub fn find_pause_commit_cut_index(&self) -> Option<usize> {
        let total = self.all_samples.len();
        let active = total.saturating_sub(self.window_start);
        if active < self.config.pause_check_start_samples() {
            return None;
        }

        let min_cut = self
            .window_start
            .saturating_add(self.config.min_committed_segment_samples());
        let lookback_start = total.saturating_sub(self.config.lookback_samples());
        let search_start = min_cut.max(lookback_start);
        let search_end = total;

        let win = self.config.rms_window_samples();
        let hop = self.config.rms_hop_samples();
        let mut best_pos: Option<usize> = None;
        let mut best_rms = f32::MAX;

        if search_end.saturating_sub(search_start) >= win {
            let mut pos = search_start;
            while pos + win <= search_end {
                let rms = Self::rms_energy(&self.all_samples[pos..pos + win]);
                if rms < best_rms {
                    best_rms = rms;
                    best_pos = Some(pos + win / 2);
                }
                pos += hop;
            }
        }

        if let Some(pos) = best_pos {
            if best_rms < self.config.silence_rms_threshold && pos >= min_cut {
                return Some(pos);
            }
        }

        if active >= self.config.hard_cap_samples() {
            if let Some(pos) = best_pos {
                if pos > self.window_start.saturating_add(self.config.sample_rate) {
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
        self.window_start = cut_index.clamp(self.window_start, self.all_samples.len());
    }

    pub fn mark_decoded(&mut self, sample_count: usize) {
        self.last_decoded_sample_count = sample_count;
    }

    pub fn record_emitted(&mut self, committed: &str, volatile: &str) -> bool {
        if committed == self.last_emitted_committed && volatile == self.last_emitted_volatile {
            return false;
        }
        self.last_emitted_committed.clear();
        self.last_emitted_committed.push_str(committed);
        self.last_emitted_volatile.clear();
        self.last_emitted_volatile.push_str(volatile);
        true
    }

    pub fn strip_unstable_trailing_punctuation(text: &str) -> String {
        let unstable: HashSet<char> = ['。', '，', '？', '！', '、', '.', ',', '?', '!', '…', ' ']
            .into_iter()
            .collect();
        let mut out = text.trim().to_string();
        while let Some(last) = out.chars().last() {
            if unstable.contains(&last) {
                out.pop();
            } else {
                break;
            }
        }
        out
    }

    pub fn join_segments(lhs: &str, rhs: &str) -> String {
        let a = lhs.trim();
        let b = rhs.trim();
        if a.is_empty() {
            return b.to_string();
        }
        if b.is_empty() {
            return a.to_string();
        }
        let needs_space = a
            .chars()
            .last()
            .zip(b.chars().next())
            .map(|(last, first)| last.is_ascii_alphabetic() && first.is_ascii_alphabetic())
            .unwrap_or(false);
        if needs_space {
            format!("{a} {b}")
        } else {
            format!("{a}{b}")
        }
    }

    pub fn rms_energy(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let sum: f64 = samples
            .iter()
            .map(|&s| {
                let v = if s.is_finite() { f64::from(s) } else { 0.0 };
                v * v
            })
            .sum();
        (sum / samples.len() as f64).sqrt() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_commit_detects_silence_valley_and_hard_cap() {
        let mut state = LookbackWindowState::default();
        // 3.5s active speech + 0.5s pause + 1.0s active speech = 5.0s (>= 4.5s)
        let speech_a = vec![0.2_f32; 16_000 * 3 + 8_000];
        let pause = vec![0.001_f32; 8_000];
        let speech_b = vec![0.2_f32; 16_000];
        state.append(&speech_a);
        state.append(&pause);
        state.append(&speech_b);

        let cut = state
            .find_pause_commit_cut_index()
            .expect("should find silence pause valley");
        assert!(cut >= 16_000 * 3 + 8_000);
        assert!(cut <= 16_000 * 4 + 1_000);

        // Continuous loud speech hits 7.5s hard cap.
        let mut loud = LookbackWindowState::default();
        loud.append(&vec![0.25_f32; 16_000 * 6]);
        assert!(loud.find_pause_commit_cut_index().is_none());
        loud.append(&vec![0.25_f32; 16_000 * 2]);
        assert!(loud.find_pause_commit_cut_index().is_some());
    }

    #[test]
    fn strips_unstable_trailing_punctuation_and_joins_segments() {
        assert_eq!(
            LookbackWindowState::strip_unstable_trailing_punctuation("测试流式识别。，… "),
            "测试流式识别"
        );
        assert_eq!(
            LookbackWindowState::join_segments("hello", "world"),
            "hello world"
        );
        assert_eq!(
            LookbackWindowState::join_segments("你好", "世界"),
            "你好世界"
        );
    }
}
