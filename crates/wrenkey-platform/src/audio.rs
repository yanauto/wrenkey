use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{Sample, SampleFormat, StreamConfig};
use tracing::{debug, warn};
use wrenkey_core::{AudioCapture, AudioChunkCallback, Result, WrenKeyConstants, WrenKeyError};

/// 1st-order high-pass filter coefficient for ~80 Hz cutoff at 16 kHz (`RC / (RC + dt)`).
pub const HIGH_PASS_80HZ_16K_ALPHA: f32 = 0.969;

/// Stateful 80 Hz high-pass rumble/keycap-thump filter (`y[n] = alpha * (y[n-1] + x[n] - x[n-1])`)
/// applied to 16 kHz mono PCM before HUD metering and ASR streaming.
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
        let x = sanitize_sample(sample);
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

/// Stateful linear resampler + multi-channel downmixer targeting 16 kHz mono Float32 PCM.
#[derive(Debug, Clone)]
pub struct LinearResampler {
    input_rate: u32,
    target_rate: u32,
    step: f64,
    phase: f64,
    prev_sample: Option<f32>,
}

impl LinearResampler {
    pub fn new(input_rate: u32, target_rate: u32) -> Self {
        let safe_in = input_rate.max(1);
        let safe_out = target_rate.max(1);
        Self {
            input_rate: safe_in,
            target_rate: safe_out,
            step: f64::from(safe_in) / f64::from(safe_out),
            phase: 0.0,
            prev_sample: None,
        }
    }

    pub fn push_mono(&mut self, mono: &[f32], out: &mut Vec<f32>) {
        if mono.is_empty() {
            return;
        }
        if self.input_rate == self.target_rate {
            out.extend(mono.iter().map(|&s| sanitize_sample(s)));
            self.prev_sample = mono.last().copied().map(sanitize_sample);
            return;
        }

        let n = mono.len();
        let prev = self.prev_sample.unwrap_or_else(|| sanitize_sample(mono[0]));

        // Map virtual index: -1 => prev, 0..n-1 => mono[i].
        let mut pos = self.phase;
        let max_pos = (n - 1) as f64;
        while pos <= max_pos {
            let sample = if pos < 0.0 {
                let frac = (pos + 1.0) as f32;
                let s0 = prev;
                let s1 = sanitize_sample(mono[0]);
                s0 + (s1 - s0) * frac
            } else {
                let idx = pos.floor() as usize;
                let frac = (pos - idx as f64) as f32;
                let s0 = sanitize_sample(mono[idx]);
                let s1 = if idx + 1 < n {
                    sanitize_sample(mono[idx + 1])
                } else {
                    s0
                };
                s0 + (s1 - s0) * frac
            };
            out.push(sample);
            pos += self.step;
        }

        // Carry fractional phase across callback boundaries without discontinuities.
        self.phase = pos - n as f64;
        self.prev_sample = Some(sanitize_sample(mono[n - 1]));
    }
}

pub fn downmix_interleaved_f32(input: &[f32], channels: usize) -> Vec<f32> {
    let ch = channels.max(1);
    if ch == 1 {
        return input.iter().map(|&s| sanitize_sample(s)).collect();
    }
    let frames = input.len() / ch;
    let inv = 1.0 / ch as f32;
    let mut out = Vec::with_capacity(frames);
    for frame in input.chunks_exact(ch) {
        let sum: f32 = frame.iter().map(|&s| sanitize_sample(s)).sum();
        out.push(sum * inv);
    }
    out
}

pub fn downmix_interleaved_i16(input: &[i16], channels: usize) -> Vec<f32> {
    let ch = channels.max(1);
    let frames = input.len() / ch;
    let inv = 1.0 / ch as f32;
    let mut out = Vec::with_capacity(frames);
    for frame in input.chunks_exact(ch) {
        let sum: f32 = frame.iter().map(|&s| s.to_sample::<f32>()).sum();
        out.push(sum * inv);
    }
    out
}

pub fn downmix_interleaved_u16(input: &[u16], channels: usize) -> Vec<f32> {
    let ch = channels.max(1);
    let frames = input.len() / ch;
    let inv = 1.0 / ch as f32;
    let mut out = Vec::with_capacity(frames);
    for frame in input.chunks_exact(ch) {
        let sum: f32 = frame.iter().map(|&s| s.to_sample::<f32>()).sum();
        out.push(sum * inv);
    }
    out
}

/// Computes normalized RMS energy in `[0.0, 1.0]` suitable for speech level meters.
pub fn compute_normalized_rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let v = f64::from(sanitize_sample(s));
            v * v
        })
        .sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    if !rms.is_finite() || rms <= 0.0 {
        return 0.0;
    }
    // Scale typical speech RMS (~0.02..0.25) into a responsive [0, 1] HUD range.
    (rms * 4.0).clamp(0.0, 1.0) as f32
}

fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

struct ActiveCapture {
    stop_tx: mpsc::SyncSender<()>,
    stream_thread: JoinHandle<()>,
    proc_thread: JoinHandle<()>,
}

/// Cross-platform `cpal` audio capture (CoreAudio on macOS, WASAPI on Windows).
/// Lazily opens the default input device inside `start_capture()` and drops the
/// `cpal::Stream` completely inside `stop_capture()` for zero idle mic/CPU usage.
pub struct CpalAudioCapture {
    target_sample_rate: u32,
    target_chunk_samples: usize,
    capturing: AtomicBool,
    active: Mutex<Option<ActiveCapture>>,
}

impl Default for CpalAudioCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl CpalAudioCapture {
    pub fn new() -> Self {
        Self::with_chunk_ms(WrenKeyConstants::ASR_SAMPLE_RATE_HZ, 100)
    }

    pub fn with_chunk_ms(target_sample_rate: u32, chunk_duration_ms: u32) -> Self {
        let clamped_ms = chunk_duration_ms.clamp(40, 200);
        let chunk_samples = ((f64::from(target_sample_rate) * f64::from(clamped_ms) / 1000.0)
            .round() as usize)
            .max(320);
        Self {
            target_sample_rate,
            target_chunk_samples: chunk_samples,
            capturing: AtomicBool::new(false),
            active: Mutex::new(None),
        }
    }
}

impl Drop for CpalAudioCapture {
    fn drop(&mut self) {
        self.stop_capture();
    }
}

impl AudioCapture for CpalAudioCapture {
    fn start_capture(&self, on_chunk: AudioChunkCallback) -> Result<()> {
        let mut guard = self
            .active
            .lock()
            .map_err(|_| WrenKeyError::Platform("audio capture mutex poisoned".to_string()))?;
        if guard.is_some() {
            return Err(WrenKeyError::InvalidState(
                "audio capture is already active".to_string(),
            ));
        }

        #[cfg(target_os = "macos")]
        {
            // Never silently trigger a modal TCC microphone prompt mid-hold.
            if !crate::macos::is_microphone_authorized() {
                return Err(WrenKeyError::Platform(
                    "microphone permission is not authorized".to_string(),
                ));
            }
        }

        let (pcm_tx, pcm_rx) = mpsc::sync_channel::<Vec<f32>>(64);
        let (stop_tx, stop_rx) = mpsc::sync_channel::<()>(1);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(u32, usize)>>(1);

        let stream_thread = thread::Builder::new()
            .name("wrenkey-audio-stream".to_string())
            .spawn(move || {
                run_cpal_stream_thread(pcm_tx, stop_rx, ready_tx);
            })
            .map_err(|e| {
                WrenKeyError::Platform(format!("failed to spawn audio stream thread: {e}"))
            })?;

        let (input_rate, channels) = match ready_rx.recv() {
            Ok(Ok(meta)) => meta,
            Ok(Err(err)) => {
                let _ = stream_thread.join();
                return Err(err);
            }
            Err(_) => {
                let _ = stream_thread.join();
                return Err(WrenKeyError::Platform(
                    "audio stream thread exited before initialization".to_string(),
                ));
            }
        };

        let target_rate = self.target_sample_rate;
        let chunk_samples = self.target_chunk_samples;
        let proc_thread = match thread::Builder::new()
            .name("wrenkey-audio-proc".to_string())
            .spawn(move || {
                run_audio_processing_thread(
                    pcm_rx,
                    input_rate,
                    target_rate,
                    chunk_samples,
                    on_chunk,
                );
            }) {
            Ok(handle) => handle,
            Err(e) => {
                let _ = stop_tx.try_send(());
                drop(stop_tx);
                let _ = stream_thread.join();
                return Err(WrenKeyError::Platform(format!(
                    "failed to spawn audio processing thread: {e}"
                )));
            }
        };

        debug!(
            input_rate,
            channels, target_rate, chunk_samples, "cpal audio capture started"
        );
        self.capturing.store(true, Ordering::SeqCst);
        *guard = Some(ActiveCapture {
            stop_tx,
            stream_thread,
            proc_thread,
        });
        Ok(())
    }

    fn stop_capture(&self) {
        let taken = match self.active.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => None,
        };
        self.capturing.store(false, Ordering::SeqCst);

        if let Some(active) = taken {
            let _ = active.stop_tx.try_send(());
            drop(active.stop_tx);
            let _ = active.stream_thread.join();
            let _ = active.proc_thread.join();
        }
    }

    fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }
}

fn run_cpal_stream_thread(
    pcm_tx: SyncSender<Vec<f32>>,
    stop_rx: mpsc::Receiver<()>,
    ready_tx: SyncSender<Result<(u32, usize)>>,
) {
    let host = cpal::default_host();
    let Some(device) = host.default_input_device() else {
        let _ = ready_tx.send(Err(WrenKeyError::Platform(
            "no default audio input device found".to_string(),
        )));
        return;
    };

    let supported = match device.default_input_config() {
        Ok(cfg) => cfg,
        Err(e) => {
            let _ = ready_tx.send(Err(WrenKeyError::Platform(format!(
                "failed to query default input config: {e}"
            ))));
            return;
        }
    };

    let sample_format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let input_rate = config.sample_rate.0;
    let channels = usize::from(config.channels.max(1));

    let err_fn = |err| {
        warn!(error = %err, "cpal input stream error");
    };

    // Audio callback strictly performs non-blocking downmix + try_send into bounded channel.
    let stream_res = match sample_format {
        SampleFormat::F32 => {
            let tx = pcm_tx;
            device.build_input_stream(
                &config,
                move |data: &[f32], _| {
                    let mono = downmix_interleaved_f32(data, channels);
                    if !mono.is_empty() {
                        let _ = tx.try_send(mono);
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::I16 => {
            let tx = pcm_tx;
            device.build_input_stream(
                &config,
                move |data: &[i16], _| {
                    let mono = downmix_interleaved_i16(data, channels);
                    if !mono.is_empty() {
                        let _ = tx.try_send(mono);
                    }
                },
                err_fn,
                None,
            )
        }
        SampleFormat::U16 => {
            let tx = pcm_tx;
            device.build_input_stream(
                &config,
                move |data: &[u16], _| {
                    let mono = downmix_interleaved_u16(data, channels);
                    if !mono.is_empty() {
                        let _ = tx.try_send(mono);
                    }
                },
                err_fn,
                None,
            )
        }
        other => {
            let _ = ready_tx.send(Err(WrenKeyError::Platform(format!(
                "unsupported cpal sample format: {other:?}"
            ))));
            return;
        }
    };

    let stream = match stream_res {
        Ok(s) => s,
        Err(e) => {
            let _ = ready_tx.send(Err(WrenKeyError::Platform(format!(
                "failed to build cpal input stream: {e}"
            ))));
            return;
        }
    };

    if let Err(e) = stream.play() {
        let _ = ready_tx.send(Err(WrenKeyError::Platform(format!(
            "failed to start cpal input stream: {e}"
        ))));
        return;
    }

    let _ = ready_tx.send(Ok((input_rate, channels)));

    // Block until stop_capture() signals shutdown, then drop `stream` on this exact thread.
    let _ = stop_rx.recv();
    drop(stream);
}

fn run_audio_processing_thread(
    pcm_rx: mpsc::Receiver<Vec<f32>>,
    input_rate: u32,
    target_rate: u32,
    chunk_samples: usize,
    on_chunk: AudioChunkCallback,
) {
    let mut resampler = LinearResampler::new(input_rate, target_rate);
    let mut hpf = HighPassFilter::new_80hz_16k();
    let mut pending: Vec<f32> = Vec::with_capacity(chunk_samples * 2);

    while let Ok(mono_block) = pcm_rx.recv() {
        let prev_len = pending.len();
        resampler.push_mono(&mono_block, &mut pending);
        hpf.process_in_place(&mut pending[prev_len..]);
        while pending.len() >= chunk_samples {
            let chunk: Vec<f32> = pending.drain(..chunk_samples).collect();
            let rms = compute_normalized_rms(&chunk);
            on_chunk(chunk, rms);
        }
    }

    // Flush any short trailing speech captured right before hotkey release.
    if !pending.is_empty() {
        let rms = compute_normalized_rms(&pending);
        on_chunk(pending, rms);
    }
}
