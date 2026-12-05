use crate::lookback::LookbackWindowState;

/// Default 1st-order RC high-pass filter coefficient for ~80 Hz cutoff at 16 kHz:
/// `alpha = RC / (RC + dt)` where `RC = 1 / (2 * pi * 80)` and `dt = 1 / 16000` (~0.9695).
pub const HIGH_PASS_80HZ_16K_ALPHA: f32 = 0.969;

/// Stateful 1st-order high-pass filter (`y[n] = alpha * (y[n-1] + x[n] - x[n-1])`)
/// attenuating DC offset and low-frequency mechanical keycap/chassis thumps without
/// disturbing human voice frequencies.
#[derive(Debug, Clone, Copy)]
pub struct HighPassFilter {
    alpha: f32,
    prev_x: f32,
    prev_y: f32,
}

impl Default for HighPassFilter {
    fn default() -> Self {
        Self::new_80hz_16k()
    }
}

impl HighPassFilter {
    pub const fn new_80hz_16k() -> Self {
        Self::with_alpha(HIGH_PASS_80HZ_16K_ALPHA)
    }

    pub const fn with_alpha(alpha: f32) -> Self {
        Self {
            alpha,
            prev_x: 0.0,
            prev_y: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.prev_x = 0.0;
        self.prev_y = 0.0;
    }

    pub fn process_sample(&mut self, sample: f32) -> f32 {
        let x = if sample.is_finite() { sample } else { 0.0 };
        let y = self.alpha * (self.prev_y + x - self.prev_x);
        self.prev_x = x;
        self.prev_y = y;
        y
    }

    pub fn process_in_place(&mut self, samples: &mut [f32]) {
        for s in samples.iter_mut() {
            *s = self.process_sample(*s);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeTrimConfig {
    pub sample_rate: usize,
    pub frame_ms: usize,
    pub speech_rms_threshold: f32,
    /// Minimum contiguous active frames required to count as sustained human speech (3 * 20ms = 60ms).
    pub min_sustained_speech_frames: usize,
    /// Minimum silent gap separating an isolated leading/trailing mechanical click (4 * 20ms = 80ms).
    pub min_click_separation_frames: usize,
    /// Natural silence padding preserved on each side of detected speech (4 * 20ms = 80ms).
    pub pad_frames: usize,
}

impl Default for EdgeTrimConfig {
    fn default() -> Self {
        Self::standard()
    }
}

impl EdgeTrimConfig {
    pub const fn standard() -> Self {
        Self {
            sample_rate: 16_000,
            frame_ms: 20,
            speech_rms_threshold: 0.015,
            min_sustained_speech_frames: 3,
            min_click_separation_frames: 4,
            pad_frames: 4,
        }
    }

    pub fn frame_samples(&self) -> usize {
        ((self.sample_rate * self.frame_ms) / 1000).max(1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ActiveRun {
    start: usize,
    end: usize,
}

impl ActiveRun {
    fn len(self) -> usize {
        self.end.saturating_sub(self.start)
    }
}

/// Trims leading/trailing silence and isolated mechanical key-click impulses (`< 60 ms` separated
/// by `>= 80 ms` of silence), keeping `60-80 ms` of clean natural padding around real speech.
///
/// Returns an empty slice when no sustained speech burst (`>= 60 ms`) is present so upstream
/// decoding is skipped completely (preventing phantom `"嗯"` hallucinations on silence/key thumps).
pub fn trim_speech_edges<'a>(samples: &'a [f32], config: &EdgeTrimConfig) -> &'a [f32] {
    if samples.is_empty() {
        return &[];
    }
    let frame_len = config.frame_samples();
    let min_tail_frame = frame_len / 4;

    let mut active_flags: Vec<bool> = Vec::with_capacity(samples.len() / frame_len + 1);
    let mut offset = 0usize;
    while offset < samples.len() {
        let end = (offset + frame_len).min(samples.len());
        if end - offset < min_tail_frame && !active_flags.is_empty() {
            break;
        }
        let rms = LookbackWindowState::rms_energy(&samples[offset..end]);
        active_flags.push(rms >= config.speech_rms_threshold);
        offset = end;
    }

    let num_frames = active_flags.len();
    if num_frames == 0 {
        return &[];
    }

    let mut runs: Vec<ActiveRun> = Vec::new();
    let mut i = 0usize;
    while i < num_frames {
        if active_flags[i] {
            let start = i;
            while i < num_frames && active_flags[i] {
                i += 1;
            }
            runs.push(ActiveRun { start, end: i });
        } else {
            i += 1;
        }
    }

    // Zero-speech gate: require at least one sustained speech burst (>= 60 ms).
    let Some(first_sustained_idx) = runs
        .iter()
        .position(|r| r.len() >= config.min_sustained_speech_frames)
    else {
        return &[];
    };
    let last_sustained_idx = runs
        .iter()
        .rposition(|r| r.len() >= config.min_sustained_speech_frames)
        .unwrap_or(first_sustained_idx);

    // Keep short consonant bursts adjacent to speech (< 80 ms gap), but reject isolated leading clicks.
    let mut start_run_idx = first_sustained_idx;
    while start_run_idx > 0 {
        let prev = runs[start_run_idx - 1];
        let curr = runs[start_run_idx];
        let gap = curr.start.saturating_sub(prev.end);
        if gap < config.min_click_separation_frames {
            start_run_idx -= 1;
        } else {
            break;
        }
    }

    // Keep short trailing bursts adjacent to speech (< 80 ms gap), but reject isolated trailing clicks.
    let mut end_run_idx = last_sustained_idx;
    while end_run_idx + 1 < runs.len() {
        let curr = runs[end_run_idx];
        let next = runs[end_run_idx + 1];
        let gap = next.start.saturating_sub(curr.end);
        if gap < config.min_click_separation_frames {
            end_run_idx += 1;
        } else {
            break;
        }
    }

    let speech_start_frame = runs[start_run_idx].start;
    let speech_end_frame = runs[end_run_idx].end;

    // Pad 60-80ms on each side while never encroaching into a rejected leading/trailing click run.
    let min_safe_start_frame = if start_run_idx > 0 {
        runs[start_run_idx - 1]
            .end
            .saturating_add(1)
            .min(speech_start_frame)
    } else {
        0
    };
    let max_safe_end_frame = if end_run_idx + 1 < runs.len() {
        runs[end_run_idx + 1]
            .start
            .saturating_sub(1)
            .max(speech_end_frame)
    } else {
        num_frames
    };

    let trim_start_frame = speech_start_frame
        .saturating_sub(config.pad_frames)
        .max(min_safe_start_frame);
    let trim_end_frame = speech_end_frame
        .saturating_add(config.pad_frames)
        .min(max_safe_end_frame);

    let start_sample = (trim_start_frame * frame_len).min(samples.len());
    let end_sample = (trim_end_frame * frame_len).min(samples.len());
    if start_sample >= end_sample {
        return &[];
    }
    &samples[start_sample..end_sample]
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;

    fn sine_wave(freq_hz: f32, duration_ms: usize, amplitude: f32) -> Vec<f32> {
        let n = 16_000 * duration_ms / 1000;
        (0..n)
            .map(|i| (TAU * freq_hz * i as f32 / 16_000.0).sin() * amplitude)
            .collect()
    }

    #[test]
    fn high_pass_filter_attenuates_low_freq_thump_while_preserving_voice() {
        let mut thump_hpf = HighPassFilter::new_80hz_16k();
        let mut thump = sine_wave(25.0, 500, 0.5);
        let raw_thump_rms = LookbackWindowState::rms_energy(&thump);
        thump_hpf.process_in_place(&mut thump);
        let filtered_thump_rms = LookbackWindowState::rms_energy(&thump[1_600..]);
        assert!(
            filtered_thump_rms < raw_thump_rms * 0.45,
            "25Hz mechanical thump should be strongly attenuated (raw={raw_thump_rms}, filtered={filtered_thump_rms})"
        );

        let mut voice_hpf = HighPassFilter::new_80hz_16k();
        let mut voice = sine_wave(440.0, 500, 0.25);
        let raw_voice_rms = LookbackWindowState::rms_energy(&voice);
        voice_hpf.process_in_place(&mut voice);
        let filtered_voice_rms = LookbackWindowState::rms_energy(&voice[1_600..]);
        assert!(
            filtered_voice_rms > raw_voice_rms * 0.92,
            "440Hz voice energy must be preserved (raw={raw_voice_rms}, filtered={filtered_voice_rms})"
        );
    }

    #[test]
    fn pure_silence_with_leading_and_trailing_25ms_key_clicks_trims_to_empty() {
        let cfg = EdgeTrimConfig::standard();
        let mut buf = Vec::new();
        // 25ms high-amplitude leading key click
        buf.extend(sine_wave(350.0, 25, 0.6));
        // 600ms silence
        buf.extend(vec![0.0_f32; 16_000 * 600 / 1000]);
        // 25ms high-amplitude trailing key click
        buf.extend(sine_wave(350.0, 25, 0.6));

        let mut hpf = HighPassFilter::new_80hz_16k();
        hpf.process_in_place(&mut buf);

        let trimmed = trim_speech_edges(&buf, &cfg);
        assert!(
            trimmed.is_empty(),
            "silence + isolated 25ms key clicks must trim to empty, got {} samples",
            trimmed.len()
        );
    }

    #[test]
    fn strips_both_key_clicks_while_preserving_500ms_speech_and_natural_padding() {
        let cfg = EdgeTrimConfig::standard();
        let lead_click = sine_wave(350.0, 25, 0.6); // 400 samples (25ms)
        let sil_before = vec![0.0_f32; 16_000 * 150 / 1000]; // 2400 samples (150ms)
        let speech = sine_wave(440.0, 500, 0.2); // 8000 samples (500ms)
        let sil_after = vec![0.0_f32; 16_000 * 150 / 1000]; // 2400 samples (150ms)
        let trail_click = sine_wave(350.0, 25, 0.6); // 400 samples (25ms)

        let speech_start_sample = lead_click.len() + sil_before.len();
        let speech_end_sample = speech_start_sample + speech.len();

        let mut buf = Vec::new();
        buf.extend(&lead_click);
        buf.extend(&sil_before);
        buf.extend(&speech);
        buf.extend(&sil_after);
        buf.extend(&trail_click);

        let mut hpf = HighPassFilter::new_80hz_16k();
        hpf.process_in_place(&mut buf);

        let trimmed = trim_speech_edges(&buf, &cfg);
        assert!(!trimmed.is_empty());

        // Compute exact trimmed slice offset within `buf`.
        let trim_start = unsafe { trimmed.as_ptr().offset_from(buf.as_ptr()) } as usize;
        let trim_end = trim_start + trimmed.len();

        // Both 25ms key clicks must be completely excluded.
        assert!(
            trim_start >= lead_click.len() + 320,
            "leading key click must be stripped (trim_start={trim_start})"
        );
        assert!(
            trim_end <= buf.len() - trail_click.len() - 320,
            "trailing key click must be stripped (trim_end={trim_end}, total={})",
            buf.len()
        );

        // Full 500ms speech must be preserved intact with ~60-80ms padding on each side.
        assert!(trim_start < speech_start_sample);
        assert!(trim_end > speech_end_sample);
        let pad_before_ms = (speech_start_sample - trim_start) * 1000 / 16_000;
        let pad_after_ms = (trim_end - speech_end_sample) * 1000 / 16_000;
        assert!(
            (60..=100).contains(&pad_before_ms),
            "expected ~60-80ms leading pad, got {pad_before_ms}ms"
        );
        assert!(
            (60..=100).contains(&pad_after_ms),
            "expected ~60-80ms trailing pad, got {pad_after_ms}ms"
        );
        // Trimmed region must have clean speech energy (~0.14 RMS) and zero click spikes (>0.35).
        let max_abs = trimmed.iter().fold(0.0_f32, |acc, &s| acc.max(s.abs()));
        assert!(
            max_abs < 0.30,
            "key click amplitude leaked into trimmed speech (max_abs={max_abs})"
        );
    }
}
