use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use wrenkey_core::{ASRSessionOptions, ASRWorkerCommand, ASRWorkerEventEnvelope, WrenKeyConfig};

fn worker_bin() -> &'static str {
    env!("CARGO_BIN_EXE_wrenkey-asr-worker")
}

#[test]
fn mock_subprocess_streams_ndjson_over_stdin_stdout() {
    let mut child = Command::new(worker_bin())
        .arg("--mock")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn mock wrenkey-asr-worker");

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);

    let mut read_event = || -> ASRWorkerEventEnvelope {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read stdout line");
        assert!(n > 0, "unexpected EOF from worker");
        serde_json::from_str(line.trim()).expect("valid NDJSON event")
    };

    stdin
        .write_all(
            ASRWorkerCommand::warmup()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();
    let ready = read_event();
    assert_eq!(ready.event, "ready");
    assert_eq!(ready.backend.as_deref(), Some("mock"));

    let opts = ASRSessionOptions {
        language: "zh".to_string(),
        vocabulary: vec!["WrenKey".to_string(), "Kubernetes".to_string()],
        prompt: Some("technical dictation".to_string()),
    };
    stdin
        .write_all(
            ASRWorkerCommand::start_utterance("subproc-1", &opts)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();

    let tone: Vec<f32> = (0..16_000).map(|i| (i as f32 * 0.05).sin() * 0.2).collect();
    stdin
        .write_all(
            ASRWorkerCommand::audio_chunk(&tone)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin
        .write_all(
            ASRWorkerCommand::audio_chunk(&tone)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin
        .write_all(
            ASRWorkerCommand::end_utterance()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();

    let mut saw_partial = false;
    let final_text;
    loop {
        let ev = read_event();
        match ev.event.as_str() {
            "partial" => {
                saw_partial = true;
                assert_eq!(ev.id.as_deref(), Some("subproc-1"));
            }
            "final" => {
                assert_eq!(ev.id.as_deref(), Some("subproc-1"));
                final_text = ev.text.unwrap_or_default();
                break;
            }
            other => panic!("unexpected event before final: {other:?}"),
        }
    }
    assert!(saw_partial);
    assert!(final_text.contains("WrenKey"));

    // Verify cancel_utterance and shutdown.
    stdin
        .write_all(
            ASRWorkerCommand::start_utterance("subproc-cancel", &opts)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin
        .write_all(
            ASRWorkerCommand::cancel_utterance()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin
        .write_all(
            ASRWorkerCommand::shutdown()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();

    let cancelled = read_event();
    assert_eq!(cancelled.event, "cancelled");
    assert_eq!(cancelled.id.as_deref(), Some("subproc-cancel"));

    let bye = read_event();
    assert_eq!(bye.event, "bye");

    let status = child.wait().expect("wait child");
    assert!(status.success());
}

#[test]
fn live_transcribe_worker_loads_real_qwen3_asr_model() {
    if std::env::var("WRENKEY_LIVE_TESTS").as_deref() != Ok("1") {
        return;
    }

    let model_path = std::env::var_os("WRENKEY_ASR_MODEL_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            let mut cfg = WrenKeyConfig::default();
            let dir = WrenKeyConfig::default_data_dir();
            cfg.discover_local_assets(&dir);
            cfg.asr_model_path
        })
        .expect("Qwen3-ASR GGUF model must be present when WRENKEY_LIVE_TESTS=1");

    let mut cmd = Command::new(worker_bin());
    cmd.arg("--model").arg(&model_path);
    if let Ok(lib_dir) = std::env::var("WRENKEY_TRANSCRIBE_LIB_DIR") {
        if !lib_dir.trim().is_empty() {
            cmd.arg("--lib-dir").arg(lib_dir);
        }
    }

    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn live wrenkey-asr-worker");

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    let mut reader = BufReader::new(stdout);

    let mut read_event = || -> ASRWorkerEventEnvelope {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read stdout line");
        assert!(n > 0, "unexpected EOF from live worker");
        serde_json::from_str(line.trim()).expect("valid NDJSON event")
    };

    stdin
        .write_all(
            ASRWorkerCommand::warmup()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();

    let ready = read_event();
    assert_eq!(ready.event, "ready", "expected ready event, got: {ready:?}");
    assert!(ready.pid.unwrap_or(0) > 0);
    assert!(
        !ready.version.as_deref().unwrap_or_default().is_empty(),
        "expected non-empty libtranscribe version"
    );

    let opts = ASRSessionOptions {
        language: "zh".to_string(),
        vocabulary: vec!["WrenKey".to_string(), "Kubernetes".to_string()],
        prompt: None,
    };

    // 1. Silence + 25ms key click must be gated out (empty final text, zero phantom "嗯").
    stdin
        .write_all(
            ASRWorkerCommand::start_utterance("live-silence", &opts)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    let mut click_and_silence: Vec<f32> = (0..400)
        .map(|i| (std::f32::consts::TAU * 350.0 * i as f32 / 16_000.0).sin() * 0.6)
        .collect();
    click_and_silence.extend(vec![0.0_f32; 16_000]);
    stdin
        .write_all(
            ASRWorkerCommand::audio_chunk(&click_and_silence)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin
        .write_all(
            ASRWorkerCommand::end_utterance()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();

    loop {
        let ev = read_event();
        if ev.event == "final" {
            assert_eq!(ev.id.as_deref(), Some("live-silence"));
            assert_eq!(ev.text.as_deref(), Some(""));
            break;
        }
        assert_ne!(ev.event, "error", "live worker returned error: {ev:?}");
    }

    // 2. Sustained AC audio exercises the full real Metal libtranscribe inference path.
    stdin
        .write_all(
            ASRWorkerCommand::start_utterance("live-1", &opts)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    let sustained: Vec<f32> = (0..12_800)
        .map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin() * 0.15)
        .collect();
    stdin
        .write_all(
            ASRWorkerCommand::audio_chunk(&sustained)
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin
        .write_all(
            ASRWorkerCommand::end_utterance()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();

    loop {
        let ev = read_event();
        if ev.event == "final" {
            assert_eq!(ev.id.as_deref(), Some("live-1"));
            break;
        }
        assert_ne!(ev.event, "error", "live worker returned error: {ev:?}");
    }

    stdin
        .write_all(
            ASRWorkerCommand::shutdown()
                .encode_ndjson_line()
                .unwrap()
                .as_bytes(),
        )
        .unwrap();
    stdin.flush().unwrap();

    let bye = read_event();
    assert_eq!(bye.event, "bye");
    assert!(child.wait().expect("wait live worker").success());
}
