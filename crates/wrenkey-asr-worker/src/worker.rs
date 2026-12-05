use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::Instant;

use wrenkey_core::{decode_pcm_f32_base64, ASRWorkerCommand, ASRWorkerEventEnvelope};

use crate::audio_preprocess::{trim_speech_edges, EdgeTrimConfig, HighPassFilter};
use crate::lookback::LookbackWindowState;
use crate::transcribe_abi::TranscribeEngine;

#[derive(Debug, Clone)]
pub struct DecodeOutcome {
    pub text: String,
    #[allow(dead_code)]
    pub wall_ms: f64,
}

pub trait WorkerAsrBackend {
    fn backend_name(&self) -> &str;
    fn library_version(&self) -> &str;
    fn ensure_loaded(&mut self) -> Result<f64, String>;
    fn decode(
        &mut self,
        samples: &[f32],
        language: &str,
        vocabulary: &[String],
        prompt: Option<&str>,
    ) -> Result<DecodeOutcome, String>;
    fn close(&mut self);
}

pub struct TranscribeCppBackend {
    model_path: PathBuf,
    search_dirs: Vec<PathBuf>,
    n_ctx: i32,
    prefer_gpu: bool,
    no_mmap: bool,
    engine: Option<TranscribeEngine>,
    backend_name: String,
    library_version: String,
}

impl TranscribeCppBackend {
    pub fn new(
        model_path: PathBuf,
        search_dirs: Vec<PathBuf>,
        n_ctx: i32,
        prefer_gpu: bool,
        no_mmap: bool,
    ) -> Self {
        Self {
            model_path,
            search_dirs,
            n_ctx,
            prefer_gpu,
            no_mmap,
            engine: None,
            backend_name: "unloaded".to_string(),
            library_version: String::new(),
        }
    }
}

impl WorkerAsrBackend for TranscribeCppBackend {
    fn backend_name(&self) -> &str {
        &self.backend_name
    }

    fn library_version(&self) -> &str {
        &self.library_version
    }

    fn ensure_loaded(&mut self) -> Result<f64, String> {
        if self.engine.is_some() {
            return Ok(0.0);
        }
        let (engine, load_ms) = TranscribeEngine::open(
            &self.model_path,
            &self.search_dirs,
            self.n_ctx,
            self.prefer_gpu,
            self.no_mmap,
        )?;
        self.backend_name = engine.backend_name().to_string();
        self.library_version = engine.library_version().to_string();
        self.engine = Some(engine);
        Ok(load_ms)
    }

    fn decode(
        &mut self,
        samples: &[f32],
        language: &str,
        vocabulary: &[String],
        prompt: Option<&str>,
    ) -> Result<DecodeOutcome, String> {
        if self.engine.is_none() {
            let _ = self.ensure_loaded()?;
        }
        let engine = self
            .engine
            .as_ref()
            .ok_or_else(|| "ASR engine unavailable".to_string())?;
        let out = engine.run(samples, language, vocabulary, prompt)?;
        Ok(DecodeOutcome {
            text: out.text,
            wall_ms: out.wall_ms,
        })
    }

    fn close(&mut self) {
        self.engine = None;
    }
}

#[derive(Debug, Default)]
pub struct MockAsrBackend {
    loaded: bool,
}

impl MockAsrBackend {
    pub fn new() -> Self {
        Self { loaded: false }
    }
}

impl WorkerAsrBackend for MockAsrBackend {
    fn backend_name(&self) -> &str {
        "mock"
    }

    fn library_version(&self) -> &str {
        "mock-1.0"
    }

    fn ensure_loaded(&mut self) -> Result<f64, String> {
        if self.loaded {
            return Ok(0.0);
        }
        self.loaded = true;
        Ok(1.0)
    }

    fn decode(
        &mut self,
        samples: &[f32],
        _language: &str,
        vocabulary: &[String],
        _prompt: Option<&str>,
    ) -> Result<DecodeOutcome, String> {
        if !self.loaded {
            let _ = self.ensure_loaded()?;
        }
        let rms = LookbackWindowState::rms_energy(samples);
        if samples.is_empty() || rms < 0.0001 {
            return Ok(DecodeOutcome {
                text: String::new(),
                wall_ms: 1.0,
            });
        }

        let dur_sec = samples.len() as f64 / 16_000.0;
        let token_count = ((dur_sec / 0.8).ceil() as usize).max(1);
        let vocab_lead = vocabulary
            .first()
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("WrenKey");

        let mut parts: Vec<String> = Vec::new();
        if token_count >= 1 {
            parts.push("测试".to_string());
        }
        if token_count >= 2 {
            parts.push(vocab_lead.to_string());
        }
        if token_count >= 3 {
            parts.push("流式识别".to_string());
        }
        if token_count >= 4 {
            parts.push("效果验证".to_string());
        }
        if token_count > 4 {
            for idx in 5..=token_count {
                parts.push(format!("片段{idx}"));
            }
        }
        Ok(DecodeOutcome {
            text: format!("{}。", parts.concat()),
            wall_ms: 2.0,
        })
    }

    fn close(&mut self) {
        self.loaded = false;
    }
}

pub struct WorkerLoop<B: WorkerAsrBackend> {
    backend: B,
    window: LookbackWindowState,
    hpf: HighPassFilter,
    trim_config: EdgeTrimConfig,
    active_utterance_id: Option<String>,
    utterance_seq: u64,
    language: String,
    vocabulary: Vec<String>,
    prompt: Option<String>,
}

impl<B: WorkerAsrBackend> WorkerLoop<B> {
    pub fn new(backend: B) -> Self {
        Self {
            backend,
            window: LookbackWindowState::default(),
            hpf: HighPassFilter::new_80hz_16k(),
            trim_config: EdgeTrimConfig::standard(),
            active_utterance_id: None,
            utterance_seq: 0,
            language: "zh".to_string(),
            vocabulary: Vec::new(),
            prompt: None,
        }
    }

    pub fn run<R: BufRead, W: Write>(&mut self, reader: R, mut writer: W) {
        for line in reader.lines() {
            let Ok(line) = line else {
                break;
            };
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cmd = match serde_json::from_str::<ASRWorkerCommand>(trimmed) {
                Ok(cmd) => cmd,
                Err(e) => {
                    emit_envelope(
                        &mut writer,
                        &error_envelope(
                            self.active_utterance_id.clone(),
                            format!("malformed command JSON: {e}"),
                        ),
                    );
                    continue;
                }
            };
            if !self.handle_command(cmd, &mut writer) {
                break;
            }
        }
        self.backend.close();
    }

    fn handle_command<W: Write>(&mut self, cmd: ASRWorkerCommand, writer: &mut W) -> bool {
        match cmd.cmd.as_str() {
            "warmup" => {
                match self.backend.ensure_loaded() {
                    Ok(load_ms) => {
                        let rounded = (load_ms * 10.0).round() / 10.0;
                        emit_envelope(
                            writer,
                            &ready_envelope(
                                rounded,
                                std::process::id(),
                                self.backend.backend_name(),
                                self.backend.library_version(),
                            ),
                        );
                    }
                    Err(e) => {
                        emit_envelope(writer, &error_envelope(None, format!("warmup failed: {e}")));
                    }
                }
                true
            }

            "start_utterance" => {
                self.utterance_seq += 1;
                let utt_id = cmd
                    .id
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("utt-{}", self.utterance_seq));
                self.active_utterance_id = Some(utt_id.clone());
                self.language = cmd
                    .language
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "zh".to_string());
                self.vocabulary = cmd.vocabulary.unwrap_or_default();
                self.prompt = cmd.prompt.filter(|s| !s.trim().is_empty());
                self.window.reset();
                self.hpf.reset();

                match self.backend.ensure_loaded() {
                    Ok(load_ms) => {
                        if load_ms > 0.0 {
                            let rounded = (load_ms * 10.0).round() / 10.0;
                            emit_envelope(
                                writer,
                                &ready_envelope(
                                    rounded,
                                    std::process::id(),
                                    self.backend.backend_name(),
                                    self.backend.library_version(),
                                ),
                            );
                        }
                    }
                    Err(e) => {
                        emit_envelope(
                            writer,
                            &error_envelope(Some(utt_id), format!("model load failed: {e}")),
                        );
                        self.active_utterance_id = None;
                    }
                }
                true
            }

            "audio_chunk" => {
                let Some(utt_id) = self.active_utterance_id.clone() else {
                    return true;
                };
                let Some(b64) = cmd.pcm_f32_b64.as_deref() else {
                    emit_envelope(
                        writer,
                        &error_envelope(Some(utt_id), "missing pcm_f32_b64 payload".to_string()),
                    );
                    return true;
                };
                let Some(mut samples) = decode_pcm_f32_base64(b64) else {
                    emit_envelope(
                        writer,
                        &error_envelope(Some(utt_id), "invalid pcm_f32_b64 payload".to_string()),
                    );
                    return true;
                };

                self.hpf.process_in_place(&mut samples);
                self.window.append(&samples);
                if !self.window.should_decode_partial() {
                    return true;
                }

                if let Some(cut) = self.window.find_pause_commit_cut_index() {
                    let ws = self.window.window_start();
                    if cut > ws {
                        let trimmed_seg = trim_speech_edges(
                            &self.window.all_samples()[ws..cut],
                            &self.trim_config,
                        )
                        .to_vec();
                        if !trimmed_seg.is_empty() {
                            match self.backend.decode(
                                &trimmed_seg,
                                &self.language,
                                &self.vocabulary,
                                self.prompt.as_deref(),
                            ) {
                                Ok(outcome) => self.window.apply_commit(cut, &outcome.text),
                                Err(e) => {
                                    emit_envelope(
                                        writer,
                                        &error_envelope(
                                            Some(utt_id),
                                            format!("partial commit decode failed: {e}"),
                                        ),
                                    );
                                    return true;
                                }
                            }
                        } else {
                            self.window.apply_commit(cut, "");
                        }
                    } else {
                        self.window.apply_commit(cut, "");
                    }
                }

                let mut volatile_text = String::new();
                let ws = self.window.window_start();
                let total = self.window.total_samples();
                if total.saturating_sub(ws) >= self.window.config().min_volatile_tail_samples() {
                    let trimmed_active =
                        trim_speech_edges(&self.window.all_samples()[ws..total], &self.trim_config)
                            .to_vec();
                    // Zero-speech gate: skip partial decode until sustained speech (>= 60 ms) exists.
                    if !trimmed_active.is_empty() {
                        match self.backend.decode(
                            &trimmed_active,
                            &self.language,
                            &self.vocabulary,
                            self.prompt.as_deref(),
                        ) {
                            Ok(outcome) => {
                                volatile_text =
                                    LookbackWindowState::strip_unstable_trailing_punctuation(
                                        &outcome.text,
                                    );
                            }
                            Err(e) => {
                                emit_envelope(
                                    writer,
                                    &error_envelope(
                                        Some(utt_id),
                                        format!("partial decode failed: {e}"),
                                    ),
                                );
                                return true;
                            }
                        }
                    }
                }

                self.window.mark_decoded(total);
                let committed = self.window.committed_text().to_string();
                if self.window.record_emitted(&committed, &volatile_text) {
                    emit_envelope(writer, &partial_envelope(utt_id, committed, volatile_text));
                }
                true
            }

            "end_utterance" => {
                let Some(utt_id) = self.active_utterance_id.take() else {
                    emit_envelope(writer, &final_envelope(String::new(), String::new(), 0));
                    return true;
                };
                let started = Instant::now();
                let total = self.window.total_samples();
                if total == 0 {
                    self.window.reset();
                    self.hpf.reset();
                    emit_envelope(writer, &final_envelope(utt_id, String::new(), 0));
                    return true;
                }

                let result = if total <= self.window.config().full_final_pass_max_samples() {
                    // Authoritative full-context re-decode for utterances <= 15s after VAD edge trim.
                    let trimmed_all =
                        trim_speech_edges(self.window.all_samples(), &self.trim_config).to_vec();
                    if trimmed_all.is_empty() {
                        // Zero-speech gate: return empty final without invoking ASR on silence/clicks.
                        Ok(String::new())
                    } else {
                        self.backend
                            .decode(
                                &trimmed_all,
                                &self.language,
                                &self.vocabulary,
                                self.prompt.as_deref(),
                            )
                            .map(|o| o.text)
                    }
                } else {
                    let mut combined = self.window.committed_text().to_string();
                    let ws = self.window.window_start();
                    if ws < total {
                        let trimmed_tail = trim_speech_edges(
                            &self.window.all_samples()[ws..total],
                            &self.trim_config,
                        )
                        .to_vec();
                        if !trimmed_tail.is_empty() {
                            self.backend
                                .decode(
                                    &trimmed_tail,
                                    &self.language,
                                    &self.vocabulary,
                                    self.prompt.as_deref(),
                                )
                                .map(|o| LookbackWindowState::join_segments(&combined, &o.text))
                        } else {
                            Ok(std::mem::take(&mut combined))
                        }
                    } else {
                        Ok(std::mem::take(&mut combined))
                    }
                };

                self.window.reset();
                self.hpf.reset();
                match result {
                    Ok(final_text) => {
                        let latency_ms = started.elapsed().as_millis() as u64;
                        emit_envelope(writer, &final_envelope(utt_id, final_text, latency_ms));
                    }
                    Err(e) => {
                        emit_envelope(
                            writer,
                            &error_envelope(Some(utt_id), format!("final decode failed: {e}")),
                        );
                    }
                }
                true
            }

            "cancel_utterance" => {
                let utt_id = self.active_utterance_id.take().unwrap_or_default();
                self.window.reset();
                self.hpf.reset();
                emit_envelope(writer, &cancelled_envelope(utt_id));
                true
            }

            "shutdown" => {
                self.window.reset();
                self.hpf.reset();
                self.active_utterance_id = None;
                emit_envelope(
                    writer,
                    &bye_envelope(
                        std::process::id(),
                        self.backend.backend_name(),
                        self.backend.library_version(),
                    ),
                );
                false
            }

            unknown => {
                emit_envelope(
                    writer,
                    &error_envelope(
                        self.active_utterance_id.clone(),
                        format!("unknown command: {unknown}"),
                    ),
                );
                true
            }
        }
    }
}

pub fn emit_envelope<W: Write>(writer: &mut W, envelope: &ASRWorkerEventEnvelope) {
    if let Ok(json) = serde_json::to_string(envelope) {
        let _ = writeln!(writer, "{json}");
        let _ = writer.flush();
    }
}

pub fn ready_envelope(
    load_ms: f64,
    pid: u32,
    backend: &str,
    version: &str,
) -> ASRWorkerEventEnvelope {
    ASRWorkerEventEnvelope {
        event: "ready".to_string(),
        id: None,
        committed: None,
        volatile: None,
        text: None,
        latency_ms: None,
        load_ms: Some(load_ms),
        pid: Some(pid),
        backend: Some(backend.to_string()),
        version: Some(version.to_string()),
        message: None,
    }
}

pub fn partial_envelope(id: String, committed: String, volatile: String) -> ASRWorkerEventEnvelope {
    ASRWorkerEventEnvelope {
        event: "partial".to_string(),
        id: Some(id),
        committed: Some(committed),
        volatile: Some(volatile),
        text: None,
        latency_ms: None,
        load_ms: None,
        pid: None,
        backend: None,
        version: None,
        message: None,
    }
}

pub fn final_envelope(id: String, text: String, latency_ms: u64) -> ASRWorkerEventEnvelope {
    ASRWorkerEventEnvelope {
        event: "final".to_string(),
        id: Some(id),
        committed: None,
        volatile: None,
        text: Some(text),
        latency_ms: Some(latency_ms),
        load_ms: None,
        pid: None,
        backend: None,
        version: None,
        message: None,
    }
}

pub fn cancelled_envelope(id: String) -> ASRWorkerEventEnvelope {
    ASRWorkerEventEnvelope {
        event: "cancelled".to_string(),
        id: Some(id),
        committed: None,
        volatile: None,
        text: None,
        latency_ms: None,
        load_ms: None,
        pid: None,
        backend: None,
        version: None,
        message: None,
    }
}

pub fn error_envelope(id: Option<String>, message: String) -> ASRWorkerEventEnvelope {
    ASRWorkerEventEnvelope {
        event: "error".to_string(),
        id,
        committed: None,
        volatile: None,
        text: None,
        latency_ms: None,
        load_ms: None,
        pid: None,
        backend: None,
        version: None,
        message: Some(message),
    }
}

pub fn bye_envelope(pid: u32, backend: &str, version: &str) -> ASRWorkerEventEnvelope {
    ASRWorkerEventEnvelope {
        event: "bye".to_string(),
        id: None,
        committed: None,
        volatile: None,
        text: None,
        latency_ms: None,
        load_ms: None,
        pid: Some(pid),
        backend: Some(backend.to_string()),
        version: Some(version.to_string()),
        message: None,
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;
    use std::io::Cursor;

    use wrenkey_core::ASRSessionOptions;

    use super::*;

    fn speech_tone(samples: usize, amplitude: f32) -> Vec<f32> {
        (0..samples)
            .map(|i| (TAU * 440.0 * i as f32 / 16_000.0).sin() * amplitude)
            .collect()
    }

    struct CountingPhantomBackend {
        decode_calls: usize,
    }

    impl WorkerAsrBackend for CountingPhantomBackend {
        fn backend_name(&self) -> &str {
            "counting"
        }
        fn library_version(&self) -> &str {
            "1.0"
        }
        fn ensure_loaded(&mut self) -> Result<f64, String> {
            Ok(0.0)
        }
        fn decode(
            &mut self,
            _samples: &[f32],
            _language: &str,
            _vocabulary: &[String],
            _prompt: Option<&str>,
        ) -> Result<DecodeOutcome, String> {
            self.decode_calls += 1;
            // Simulates Qwen3-ASR hallucinating "嗯" if handed silence/key-click frames.
            Ok(DecodeOutcome {
                text: "嗯".to_string(),
                wall_ms: 1.0,
            })
        }
        fn close(&mut self) {}
    }

    #[test]
    fn zero_speech_gate_skips_decode_on_silence_and_key_clicks() {
        let mut input = String::new();
        let opts = ASRSessionOptions::default();
        input.push_str(
            &ASRWorkerCommand::start_utterance("u-click-only", &opts)
                .encode_ndjson_line()
                .unwrap(),
        );

        // Leading 25ms high-amplitude click + 1.0s silence + trailing 25ms click.
        let mut buf = speech_tone(400, 0.7);
        buf.extend(vec![0.0_f32; 16_000]);
        buf.extend(speech_tone(400, 0.7));
        input.push_str(
            &ASRWorkerCommand::audio_chunk(&buf)
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(
            &ASRWorkerCommand::end_utterance()
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(&ASRWorkerCommand::shutdown().encode_ndjson_line().unwrap());

        let mut out = Vec::new();
        let mut runner = WorkerLoop::new(CountingPhantomBackend { decode_calls: 0 });
        runner.run(Cursor::new(input.as_bytes()), &mut out);

        assert_eq!(
            runner.backend.decode_calls, 0,
            "backend decode must never be called on silence + key clicks"
        );
        let lines: Vec<ASRWorkerEventEnvelope> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert!(
            lines.iter().all(|e| e.event != "partial"),
            "no phantom partial may be emitted on silence/clicks"
        );
        let final_ev = lines
            .iter()
            .find(|e| e.event == "final")
            .expect("final event");
        assert_eq!(final_ev.text.as_deref(), Some(""));
    }

    #[test]
    fn mock_worker_loop_handles_streaming_commit_and_final() {
        let mut input = String::new();
        input.push_str(&ASRWorkerCommand::warmup().encode_ndjson_line().unwrap());
        let opts = ASRSessionOptions {
            language: "zh".to_string(),
            vocabulary: vec!["Kubernetes".to_string()],
            prompt: Some("cloud infra".to_string()),
        };
        input.push_str(
            &ASRWorkerCommand::start_utterance("u-1", &opts)
                .encode_ndjson_line()
                .unwrap(),
        );
        // Feed 1.6s of voice-band AC audio in 0.8s chunks.
        let chunk = speech_tone(12_800, 0.2);
        input.push_str(
            &ASRWorkerCommand::audio_chunk(&chunk)
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(
            &ASRWorkerCommand::audio_chunk(&chunk)
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(
            &ASRWorkerCommand::end_utterance()
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(&ASRWorkerCommand::shutdown().encode_ndjson_line().unwrap());

        let mut out = Vec::new();
        let mut loop_runner = WorkerLoop::new(MockAsrBackend::new());
        loop_runner.run(Cursor::new(input.as_bytes()), &mut out);

        let lines: Vec<ASRWorkerEventEnvelope> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        assert_eq!(lines[0].event, "ready");
        assert_eq!(lines[0].backend.as_deref(), Some("mock"));
        let partials: Vec<&ASRWorkerEventEnvelope> =
            lines.iter().filter(|e| e.event == "partial").collect();
        assert!(!partials.is_empty());
        assert!(partials.iter().all(|p| !p
            .volatile
            .as_deref()
            .unwrap_or_default()
            .ends_with('。')));

        let final_ev = lines
            .iter()
            .find(|e| e.event == "final")
            .expect("final event");
        assert_eq!(final_ev.id.as_deref(), Some("u-1"));
        assert!(final_ev
            .text
            .as_deref()
            .unwrap_or_default()
            .contains("Kubernetes"));

        assert_eq!(lines.last().unwrap().event, "bye");
    }

    #[test]
    fn mock_worker_loop_handles_long_utterance_tail_join_and_cancel() {
        let mut input = String::new();
        let opts = ASRSessionOptions {
            language: "zh".to_string(),
            vocabulary: vec!["WrenKey".to_string()],
            prompt: None,
        };
        input.push_str(
            &ASRWorkerCommand::start_utterance("u-long", &opts)
                .encode_ndjson_line()
                .unwrap(),
        );
        // 16s total (> 15s full pass threshold) with pauses every 4s.
        for _ in 0..4 {
            let speech = speech_tone(16_000 * 3, 0.25);
            let pause = vec![0.001_f32; 16_000];
            input.push_str(
                &ASRWorkerCommand::audio_chunk(&speech)
                    .encode_ndjson_line()
                    .unwrap(),
            );
            input.push_str(
                &ASRWorkerCommand::audio_chunk(&pause)
                    .encode_ndjson_line()
                    .unwrap(),
            );
        }
        input.push_str(
            &ASRWorkerCommand::end_utterance()
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(
            &ASRWorkerCommand::start_utterance("u-cancel", &opts)
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(
            &ASRWorkerCommand::cancel_utterance()
                .encode_ndjson_line()
                .unwrap(),
        );
        input.push_str(&ASRWorkerCommand::shutdown().encode_ndjson_line().unwrap());

        let mut out = Vec::new();
        let mut loop_runner = WorkerLoop::new(MockAsrBackend::new());
        loop_runner.run(Cursor::new(input.as_bytes()), &mut out);

        let lines: Vec<ASRWorkerEventEnvelope> = String::from_utf8(out)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();

        assert!(lines.iter().any(
            |e| e.event == "partial" && !e.committed.as_deref().unwrap_or_default().is_empty()
        ));
        assert!(lines
            .iter()
            .any(|e| e.event == "final" && e.id.as_deref() == Some("u-long")));
        assert!(lines
            .iter()
            .any(|e| e.event == "cancelled" && e.id.as_deref() == Some("u-cancel")));
        assert_eq!(lines.last().unwrap().event, "bye");
    }
}
