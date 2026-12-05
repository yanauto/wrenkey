use std::io::{Read, Write};
use std::net::TcpListener;
use std::thread;
#[cfg(unix)]
use std::time::Duration;

use tempfile::TempDir;
#[cfg(unix)]
use wrenkey_core::asr::AsrWorkerManager;
use wrenkey_core::config::HardwareTier;
#[cfg(unix)]
use wrenkey_core::config::WrenKeyConfig;
use wrenkey_core::model_hub::{
    compute_file_sha256, default_model_catalog, detect_installed_models, detect_local_model,
    download_model, recommended_models, verify_file_sha256, verify_gguf_header, GGUF_MAGIC,
    MODEL_ID_ASR_0_6B_Q8, MODEL_ID_ASR_1_7B_Q8, MODEL_ID_REFINER_4B_Q4KM,
};
#[cfg(unix)]
use wrenkey_core::models::{ASREvent, ASRSessionOptions, WorkerRuntimeState};
use wrenkey_core::models::{
    DownloadPhase, DownloadProgress, GpuBackend, HardwareProfile, ModelKind, ModelSpec,
};
#[cfg(unix)]
use wrenkey_core::traits::AsrEngine;

fn fake_profile(
    total_ram_gib: u64,
    gpu_backend: GpuBackend,
    tier: HardwareTier,
) -> HardwareProfile {
    let gib = 1024_u64 * 1024 * 1024;
    HardwareProfile {
        os: "test".to_string(),
        arch: "arm64".to_string(),
        cpu_brand: "Test CPU".to_string(),
        cpu_cores: 8,
        total_ram_bytes: total_ram_gib * gib,
        available_ram_bytes: (total_ram_gib / 2) * gib,
        gpu_backend,
        gpu_name: (gpu_backend != GpuBackend::CpuOnly).then(|| "Test GPU".to_string()),
        recommended_tier: tier,
    }
}

#[test]
fn model_hub_catalog_and_hardware_tier_recommendations() {
    let catalog = default_model_catalog();
    assert_eq!(catalog.len(), 3);
    assert!(catalog
        .iter()
        .all(|m| m.download_url.starts_with("https://")));
    assert!(catalog.iter().all(|m| m.size_bytes > 500_000_000));

    let full_prof = fake_profile(32, GpuBackend::Metal, HardwareTier::Full);
    let full_recs: Vec<String> = recommended_models(&full_prof, HardwareTier::Auto)
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(
        full_recs,
        vec![MODEL_ID_ASR_1_7B_Q8, MODEL_ID_REFINER_4B_Q4KM]
    );

    let bal_gpu = fake_profile(12, GpuBackend::Cuda, HardwareTier::Balanced);
    let bal_gpu_recs: Vec<String> = recommended_models(&bal_gpu, HardwareTier::Auto)
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(
        bal_gpu_recs,
        vec![MODEL_ID_ASR_1_7B_Q8, MODEL_ID_REFINER_4B_Q4KM]
    );

    let bal_cpu = fake_profile(16, GpuBackend::CpuOnly, HardwareTier::Balanced);
    let bal_cpu_recs: Vec<String> = recommended_models(&bal_cpu, HardwareTier::Balanced)
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(
        bal_cpu_recs,
        vec![MODEL_ID_ASR_0_6B_Q8, MODEL_ID_REFINER_4B_Q4KM]
    );

    let lite_prof = fake_profile(8, GpuBackend::CpuOnly, HardwareTier::Lite);
    let lite_recs: Vec<String> = recommended_models(&lite_prof, HardwareTier::Auto)
        .into_iter()
        .map(|m| m.id)
        .collect();
    assert_eq!(lite_recs, vec![MODEL_ID_ASR_0_6B_Q8]);
}

#[test]
fn model_hub_gguf_header_sha256_and_local_detection() {
    let dir = TempDir::new().expect("tempdir");
    let valid_path = dir.path().join("valid.gguf");
    let mut payload = GGUF_MAGIC.to_vec();
    payload.extend_from_slice(&[3u8, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8]);
    std::fs::write(&valid_path, &payload).unwrap();

    assert!(verify_gguf_header(&valid_path, 8).unwrap());
    assert!(!verify_gguf_header(&valid_path, 64).unwrap());

    let bad_path = dir.path().join("bad.gguf");
    std::fs::write(&bad_path, b"NOT_GGUF_HEADER_BYTES").unwrap();
    assert!(!verify_gguf_header(&bad_path, 4).unwrap());

    let digest = compute_file_sha256(&valid_path).unwrap();
    assert_eq!(digest.len(), 64);
    assert!(verify_file_sha256(&valid_path, &digest).unwrap());
    assert!(!verify_file_sha256(&valid_path, &"0".repeat(64)).unwrap());
    assert!(verify_file_sha256(&valid_path, "not-a-sha256").is_err());

    let spec = ModelSpec {
        id: "test-model".to_string(),
        name: "Test GGUF".to_string(),
        kind: ModelKind::Asr,
        filename: "valid.gguf".to_string(),
        download_url: "http://127.0.0.1/unused".to_string(),
        sha256: digest,
        size_bytes: payload.len() as u64,
        min_tier: HardwareTier::Lite,
        description: "Test fixture".to_string(),
    };
    assert_eq!(
        detect_local_model(&spec, dir.path(), &[]),
        Some(valid_path.clone())
    );
    let _ = detect_installed_models(dir.path(), &[]);
}

#[test]
fn model_hub_atomic_download_with_progress_sha256_and_mismatch_cleanup() {
    let dir = TempDir::new().expect("tempdir");
    let mut gguf_bytes = GGUF_MAGIC.to_vec();
    gguf_bytes.extend_from_slice(&[0x42u8; 2048]);

    let tmp_ref = dir.path().join("ref.gguf");
    std::fs::write(&tmp_ref, &gguf_bytes).unwrap();
    let expected_sha = compute_file_sha256(&tmp_ref).unwrap();
    std::fs::remove_file(&tmp_ref).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock http");
    let port = listener.local_addr().unwrap().port();
    let serve_bytes = gguf_bytes.clone();

    let handle = thread::spawn(move || {
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().expect("accept");
            let mut req = [0u8; 1024];
            let _ = stream.read(&mut req);
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                serve_bytes.len()
            );
            stream.write_all(header.as_bytes()).unwrap();
            stream.write_all(&serve_bytes).unwrap();
            let _ = stream.flush();
        }
    });

    // 1. Valid SHA-256 download succeeds cleanly with atomic .part rename & 0600 perms.
    let spec_ok = ModelSpec {
        id: "test-ok".to_string(),
        name: "Test OK".to_string(),
        kind: ModelKind::Asr,
        filename: "downloaded.gguf".to_string(),
        download_url: format!("http://127.0.0.1:{port}/downloaded.gguf"),
        sha256: expected_sha,
        size_bytes: gguf_bytes.len() as u64,
        min_tier: HardwareTier::Lite,
        description: "Test".to_string(),
    };
    let mut phases: Vec<DownloadPhase> = Vec::new();
    let dest = download_model(&spec_ok, dir.path(), |p: DownloadProgress| {
        if phases.last() != Some(&p.phase) {
            phases.push(p.phase);
        }
    })
    .expect("download ok");

    assert_eq!(dest, dir.path().join("downloaded.gguf"));
    assert!(dest.is_file());
    assert!(!dir.path().join("downloaded.gguf.part").exists());
    assert_eq!(
        phases,
        vec![
            DownloadPhase::Pending,
            DownloadPhase::Downloading,
            DownloadPhase::Verifying,
            DownloadPhase::Completed,
        ]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&dest).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // 2. SHA-256 mismatch rejects and removes .part file cleanly.
    let spec_bad = ModelSpec {
        id: "test-bad-sha".to_string(),
        name: "Test Bad SHA".to_string(),
        kind: ModelKind::Asr,
        filename: "bad-sha.gguf".to_string(),
        download_url: format!("http://127.0.0.1:{port}/bad-sha.gguf"),
        sha256: "f".repeat(64),
        size_bytes: gguf_bytes.len() as u64,
        min_tier: HardwareTier::Lite,
        description: "Test".to_string(),
    };
    let mut bad_phases = Vec::new();
    let err = download_model(&spec_bad, dir.path(), |p| bad_phases.push(p.phase));
    assert!(err.is_err());
    assert!(!dir.path().join("bad-sha.gguf").exists());
    assert!(!dir.path().join("bad-sha.gguf.part").exists());
    assert_eq!(bad_phases.last(), Some(&DownloadPhase::Failed));

    handle.join().unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn asr_worker_manager_streams_ndjson_recovers_and_idle_unloads() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("tempdir");
    let mock_script = dir.path().join("mock-asr-worker.sh");
    let script_body = r#"#!/bin/sh
pid=$$
utt=""
while IFS= read -r line; do
  case "$line" in
    *'"cmd":"warmup"'*)
      printf '{"event":"ready","pid":%s,"backend":"mock","version":"0.1.0","load_ms":1.0}\n' "$pid"
      ;;
    *'"cmd":"start_utterance"'*)
      utt=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
      lang=$(printf '%s' "$line" | sed -n 's/.*"language":"\([^"]*\)".*/\1/p')
      printf '{"event":"ready","pid":%s,"backend":"mock","version":"0.1.0","load_ms":1.0}\n' "$pid"
      printf '{"event":"partial","id":"%s","committed":"","volatile":"lang:%s"}\n' "$utt" "$lang"
      ;;
    *'"cmd":"audio_chunk"'*)
      printf '{"event":"partial","id":"%s","committed":"你好","volatile":"世界"}\n' "$utt"
      ;;
    *'"cmd":"end_utterance"'*)
      printf '{"event":"final","id":"%s","text":"你好世界","latency_ms":12}\n' "$utt"
      ;;
    *'"cmd":"cancel_utterance"'*)
      printf '{"event":"cancelled","id":"%s"}\n' "$utt"
      ;;
    *'"cmd":"shutdown"'*)
      printf '{"event":"bye","pid":%s}\n' "$pid"
      exit 0
      ;;
  esac
done
"#;
    std::fs::write(&mock_script, script_body).unwrap();
    std::fs::set_permissions(&mock_script, std::fs::Permissions::from_mode(0o700)).unwrap();

    let cfg = WrenKeyConfig {
        primary_language: "zh".to_string(),
        code_switch_lock: true,
        ..Default::default()
    };

    let mgr = AsrWorkerManager::with_options(
        cfg,
        Some(mock_script),
        None,
        true,
        Some(Duration::from_millis(600)),
    );

    assert_eq!(mgr.runtime_state().await, WorkerRuntimeState::Unloaded);

    mgr.warmup().await.expect("warmup mock asr worker");
    let pid1 = match mgr.runtime_state().await {
        WorkerRuntimeState::Ready { pid, .. } => pid,
        other => panic!("expected Ready, got {other:?}"),
    };
    assert!(pid1 > 0);

    // Language "auto" respects code_switch_lock -> resolves to primary_language ("zh").
    let mut rx = mgr
        .start_utterance(ASRSessionOptions {
            language: "auto".to_string(),
            vocabulary: vec!["WrenKey".to_string(), "WrenKey".to_string()],
            prompt: None,
        })
        .await
        .expect("start utterance");

    mgr.feed_audio(&vec![0.05_f32; 1600])
        .await
        .expect("feed audio");
    mgr.finish_utterance().await.expect("finish");

    let mut events = Vec::new();
    while let Some(ev) = rx.recv().await {
        events.push(ev);
    }
    assert!(events
        .iter()
        .any(|e| matches!(e, ASREvent::Partial { volatile, .. } if volatile == "lang:zh")));
    assert!(events
        .iter()
        .any(|e| matches!(e, ASREvent::Partial { committed, volatile } if committed == "你好" && volatile == "世界")));
    assert!(events
        .iter()
        .any(|e| matches!(e, ASREvent::Final { text, latency_ms } if text == "你好世界" && *latency_ms == 12)));

    // Crash auto-recovery: kill the child externally, verify next warmup transparently spawns new PID.
    unsafe {
        libc::kill(pid1 as libc::pid_t, libc::SIGKILL);
    }
    tokio::time::sleep(Duration::from_millis(120)).await;
    mgr.warmup().await.expect("auto-recover after worker crash");
    let pid2 = match mgr.runtime_state().await {
        WorkerRuntimeState::Ready { pid, .. } => pid,
        other => panic!("expected recovered Ready state, got {other:?}"),
    };
    assert_ne!(pid1, pid2);

    // Wait past 600ms idle auto-unload -> worker terminates cleanly to 0.0 MB.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(mgr.runtime_state().await, WorkerRuntimeState::Unloaded);
    let alive = unsafe { libc::kill(pid2 as libc::pid_t, 0) };
    assert_ne!(alive, 0, "ASR worker PID {pid2} must exit on idle unload");
}
