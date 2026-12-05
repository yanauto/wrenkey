use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::sync::{broadcast, mpsc};
use wrenkey_core::{
    current_process_memory, detect_hardware_profile, ASREvent, ASRSessionOptions, AsrEngine,
    AsrWorkerManager, AudioCapture, AudioChunkCallback, EvolutionDecision, HotkeyEvent,
    HotkeyMonitor, Result, RuleOnlyRefiner, SelfEvolutionStore, SpokenTextRefiner,
    SqliteEvolutionEngine, TextRefiner, WorkerRuntimeState, WrenKeyConfig, WrenKeyError,
};
use wrenkey_platform::{SimulatedFocusedEditor, VoicePipelineCoordinator};

use crate::runtime::{
    build_effective_runtime_config, collect_model_statuses, current_permissions,
    current_platform_name, resolve_data_dir, AppRuntime,
};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    LaunchGui,
    Help,
    Version,
    Status,
    SelftestE2e { mock: bool },
    BenchIdle { secs: u64 },
}

pub fn parse_cli_args<I, S>(args: I) -> std::result::Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args
        .into_iter()
        .skip(1)
        .map(|s| s.as_ref().to_string())
        .collect();
    if items.is_empty() {
        return Ok(CliAction::LaunchGui);
    }

    let mut i = 0;
    let mut action: Option<CliAction> = None;
    let mut mock_flag = false;

    while i < items.len() {
        let arg = items[i].as_str();
        match arg {
            "-h" | "--help" => return Ok(CliAction::Help),
            "-V" | "--version" => return Ok(CliAction::Version),
            "--status" => {
                action = Some(CliAction::Status);
            }
            "--selftest-e2e" => {
                action = Some(CliAction::SelftestE2e { mock: mock_flag });
            }
            "--mock" => {
                mock_flag = true;
                if let Some(CliAction::SelftestE2e { ref mut mock }) = action {
                    *mock = true;
                }
            }
            "--bench-idle" => {
                let secs = if i + 1 < items.len() && !items[i + 1].starts_with('-') {
                    i += 1;
                    items[i]
                        .parse::<u64>()
                        .map_err(|_| format!("invalid --bench-idle seconds: {}", items[i]))?
                } else {
                    3
                };
                action = Some(CliAction::BenchIdle { secs: secs.max(1) });
            }
            other if other.starts_with("--bench-idle=") => {
                let raw = other.trim_start_matches("--bench-idle=");
                let secs = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --bench-idle seconds: {raw}"))?;
                action = Some(CliAction::BenchIdle { secs: secs.max(1) });
            }
            // Ignore macOS LaunchServices process serial number flag (`-psn_0_...`).
            other if other.starts_with("-psn_") => {}
            other => {
                return Err(format!("unknown argument: {other} (try --help)"));
            }
        }
        i += 1;
    }

    Ok(action.unwrap_or(CliAction::LaunchGui))
}

pub fn print_help() {
    println!(
        "\
WrenKey {APP_VERSION} — Local Offline Self-Evolving Voice Input

USAGE:
  wrenkey-app [OPTIONS]

OPTIONS:
  --status                  Print JSON status report (hardware, models, permissions, memory)
  --selftest-e2e [--mock]   Run end-to-end pipeline + self-evolution + SQLite WAL persistence test
  --bench-idle <SECS>       Measure headless idle memory for <SECS> seconds and print JSON
  -V, --version             Print version information
  -h, --help                Print this help message"
    );
}

pub fn run_cli_action(action: CliAction) -> i32 {
    match action {
        CliAction::LaunchGui => 0,
        CliAction::Help => {
            print_help();
            0
        }
        CliAction::Version => {
            println!("wrenkey-app {APP_VERSION}");
            0
        }
        CliAction::Status => run_status_cmd(),
        CliAction::BenchIdle { secs } => run_bench_idle_cmd(secs),
        CliAction::SelftestE2e { mock } => run_selftest_e2e_cmd(mock),
    }
}

fn build_cli_tokio_runtime() -> std::result::Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("failed to initialize async runtime: {e}"))
}

fn run_status_cmd() -> i32 {
    let base_dir = resolve_data_dir();
    let config_path = WrenKeyConfig::config_path_in(&base_dir);
    let saved_cfg = if config_path.is_file() {
        WrenKeyConfig::load_from(&config_path).unwrap_or_default()
    } else {
        WrenKeyConfig::default()
    };
    let effective_cfg = build_effective_runtime_config(&saved_cfg, &base_dir);
    let hardware_profile = detect_hardware_profile();
    let models = collect_model_statuses(&effective_cfg, &base_dir);
    let permissions = current_permissions();
    let mem = current_process_memory();

    let payload = json!({
        "version": APP_VERSION,
        "platform": current_platform_name(),
        "setup_completed": saved_cfg.setup_completed,
        "hardware_profile": hardware_profile,
        "recommended_tier": hardware_profile.recommended_tier,
        "models": models,
        "permissions": permissions,
        "memory": {
            "pid": mem.pid,
            "host_memory_mb": round1(mem.phys_footprint_mb()),
            "host_resident_mb": round1(mem.resident_mb()),
        },
        "paths": {
            "data_dir": base_dir.display().to_string(),
            "config_path": config_path.display().to_string(),
            "database_path": WrenKeyConfig::database_path_in(&base_dir).display().to_string(),
            "asr_worker_path": effective_cfg.asr_worker_path.as_ref().map(|p| p.display().to_string()),
            "llama_server_path": effective_cfg.llama_server_path.as_ref().map(|p| p.display().to_string()),
        }
    });

    match serde_json::to_string_pretty(&payload) {
        Ok(text) => {
            println!("{text}");
            0
        }
        Err(err) => {
            eprintln!("failed to serialize status JSON: {err}");
            1
        }
    }
}

fn run_bench_idle_cmd(secs: u64) -> i32 {
    let rt = match build_cli_tokio_runtime() {
        Ok(r) => r,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    rt.block_on(async move {
        let temp_dir = match TempDir::new() {
            Ok(d) => d,
            Err(err) => {
                eprintln!("failed to create temp bench dir: {err}");
                return 1;
            }
        };

        let runtime = match AppRuntime::initialize_in(temp_dir.path().to_path_buf()) {
            Ok(r) => r,
            Err(err) => {
                eprintln!("failed to initialize headless AppRuntime: {err}");
                return 1;
            }
        };

        tokio::time::sleep(Duration::from_secs(secs)).await;

        let mem = current_process_memory();
        let asr_state = runtime.asr_manager().runtime_state().await;
        let llm_state = runtime.refiner().runtime_state().await;
        runtime.shutdown_cleanly().await;

        let payload = json!({
            "pid": mem.pid,
            "duration_secs": secs,
            "host_memory_mb": round1(mem.phys_footprint_mb()),
            "host_resident_mb": round1(mem.resident_mb()),
            "asr_state": asr_state,
            "llm_state": llm_state,
        });

        match serde_json::to_string_pretty(&payload) {
            Ok(text) => {
                println!("{text}");
                0
            }
            Err(err) => {
                eprintln!("failed to serialize bench JSON: {err}");
                1
            }
        }
    })
}

fn run_selftest_e2e_cmd(mock: bool) -> i32 {
    let rt = match build_cli_tokio_runtime() {
        Ok(r) => r,
        Err(err) => {
            eprintln!("{err}");
            return 1;
        }
    };

    match rt.block_on(execute_selftest_e2e(mock)) {
        Ok(report) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string())
            );
            0
        }
        Err(err) => {
            eprintln!("WrenKey E2E self-test failed: {err}");
            1
        }
    }
}

pub async fn execute_selftest_e2e(mock: bool) -> std::result::Result<Value, String> {
    let started = Instant::now();
    let temp_dir = TempDir::new().map_err(|e| format!("tempdir failed: {e}"))?;
    let db_path = temp_dir.path().join("selftest_evolution.db");

    let base_data_dir = resolve_data_dir();
    let cfg = WrenKeyConfig {
        asr_idle_unload_secs: 60,
        llm_idle_unload_secs: 90,
        allow_refiner_fallback: mock,
        ..Default::default()
    };
    let effective_cfg = build_effective_runtime_config(&cfg, &base_data_dir);

    let worker_path = effective_cfg
        .asr_worker_path
        .clone()
        .ok_or_else(|| "wrenkey-asr-worker binary not found (build workspace first)".to_string())?;

    if !mock {
        if effective_cfg.asr_model_path.is_none() {
            return Err(
                "live --selftest-e2e requires Qwen3-ASR GGUF model (set WRENKEY_ASR_MODEL_PATH or install in models/HF cache)"
                    .to_string(),
            );
        }
        if effective_cfg.llm_model_path.is_none() {
            return Err(
                "live --selftest-e2e requires Qwen3.5-4B GGUF model (set WRENKEY_LLM_MODEL_PATH or install in models dir)"
                    .to_string(),
            );
        }
        if effective_cfg.llama_server_path.is_none() {
            return Err(
                "live --selftest-e2e requires llama-server binary (set WRENKEY_LLAMA_SERVER_PATH or place in PATH)"
                    .to_string(),
            );
        }
    }

    // -----------------------------------------------------------------------
    // Stage 1: Real AsrWorkerManager subprocess verification (NDJSON, zero-speech
    // click gate, streaming partial/final over stdin/stdout with zero TCP sockets)
    // -----------------------------------------------------------------------
    let asr_manager = Arc::new(AsrWorkerManager::with_options(
        effective_cfg.clone(),
        Some(worker_path.clone()),
        effective_cfg.asr_model_path.clone(),
        mock,
        Some(Duration::from_secs(60)),
    ));

    asr_manager
        .warmup()
        .await
        .map_err(|e| format!("AsrWorkerManager warmup failed: {e}"))?;
    let asr_ready_state = asr_manager.runtime_state().await;
    if !matches!(asr_ready_state, WorkerRuntimeState::Ready { .. }) {
        asr_manager.unload().await;
        return Err(format!(
            "expected Ready ASR worker state after warmup, got {asr_ready_state:?}"
        ));
    }

    // 1A: Verify Zero-Speech Gate filters out silence + isolated 25ms key click (zero phantom "嗯").
    let click_gate_text = run_single_asr_worker_utterance(
        &asr_manager,
        &build_click_and_silence_pcm(),
        vec!["WrenKey".to_string()],
    )
    .await?;
    if !click_gate_text.trim().is_empty() {
        asr_manager.unload().await;
        return Err(format!(
            "Zero-Speech Gate failed: expected empty transcript for key-click+silence, got {click_gate_text:?}"
        ));
    }

    // 1B: Verify live/mock speech decode path through AsrWorkerManager.
    let probe_pcm = prepare_probe_audio_pcm(mock, temp_dir.path());
    let asr_probe_text = run_single_asr_worker_utterance(
        &asr_manager,
        &probe_pcm,
        vec!["WrenKey".to_string(), "Broco".to_string()],
    )
    .await?;
    if mock && asr_probe_text.trim().is_empty() {
        asr_manager.unload().await;
        return Err("mock ASR worker returned empty transcript for sustained audio".to_string());
    }

    // -----------------------------------------------------------------------
    // Stage 2: Full wired VoicePipelineCoordinator + SqliteEvolutionEngine +
    // SimulatedFocusedEditor + SpokenTextRefiner (real Qwen3.5-4B in live mode)
    // -----------------------------------------------------------------------
    let refiner: Arc<dyn TextRefiner> = if mock {
        Arc::new(RuleOnlyRefiner::new())
    } else {
        let live_refiner = Arc::new(SpokenTextRefiner::new_in(
            effective_cfg.clone(),
            temp_dir.path(),
        ));
        live_refiner
            .warmup()
            .await
            .map_err(|e| format!("SpokenTextRefiner warmup failed: {e}"))?;
        live_refiner
    };

    let llm_ready_state = refiner.runtime_state().await;
    if !mock && !matches!(llm_ready_state, WorkerRuntimeState::Ready { .. }) {
        asr_manager.unload().await;
        refiner.unload().await;
        return Err(format!(
            "expected Ready LLM refiner state after warmup, got {llm_ready_state:?}"
        ));
    }

    let utt1_raw = "嗯，我们下周把布洛克引擎部署到测试环境";
    let noise_rewrite_raw = "今天下午三点开项目例会";
    let noise_delete_raw = "帮我查一下明天的天气预报";

    let (utt1_inserted, learned_pair_count, rewrite_reject_reason, delete_reject_reason) = {
        let evolution = Arc::new(
            SqliteEvolutionEngine::open(&db_path)
                .map_err(|e| format!("open SQLite evolution DB failed: {e}"))?,
        );
        let editor = Arc::new(SimulatedFocusedEditor::new(""));
        let hotkey = Arc::new(ManualHotkeyMonitor::new());
        let audio = Arc::new(PulseAudioCapture::new());
        let scripted_asr = Arc::new(ScriptedPipelineAsr::new(vec![
            ScriptedUtterance {
                partials: vec![
                    ("".to_string(), "嗯，我们下周把".to_string()),
                    (
                        "嗯，我们下周把".to_string(),
                        "布洛克引擎部署到测试环境".to_string(),
                    ),
                ],
                final_text: utt1_raw.to_string(),
            },
            ScriptedUtterance {
                partials: vec![("".to_string(), noise_rewrite_raw.to_string())],
                final_text: noise_rewrite_raw.to_string(),
            },
            ScriptedUtterance {
                partials: vec![("".to_string(), noise_delete_raw.to_string())],
                final_text: noise_delete_raw.to_string(),
            },
        ]));

        let coordinator = VoicePipelineCoordinator::with_frontmost_app_provider(
            effective_cfg.clone(),
            Arc::clone(&scripted_asr) as Arc<dyn AsrEngine>,
            Arc::clone(&refiner),
            Arc::clone(&evolution) as Arc<dyn SelfEvolutionStore>,
            Arc::clone(&hotkey) as Arc<dyn HotkeyMonitor>,
            audio as Arc<dyn AudioCapture>,
            Arc::clone(&editor) as Arc<dyn wrenkey_core::TextInjector>,
            Arc::clone(&editor) as Arc<dyn wrenkey_core::FocusedTextObserver>,
            Some(Arc::new(|| Some("io.wrenkey.simulator".to_string()))),
        );

        // Utterance 1: Streaming -> Refiner -> Manual Edit ("布洛克" -> "Broco") -> Learned.
        coordinator
            .handle_hotkey_event(HotkeyEvent::HoldStarted)
            .await;
        tokio::time::sleep(Duration::from_millis(40)).await;
        coordinator.handle_hotkey_event(HotkeyEvent::Released).await;

        let inserted_after_u1 = editor.text();
        if !inserted_after_u1.contains("布洛克") {
            return Err(format!(
                "Utterance 1 expected '布洛克' before manual correction, got: {inserted_after_u1:?}"
            ));
        }
        if !editor.simulate_user_replace("布洛克", "Broco") {
            return Err("Failed to simulate user replacement 布洛克 -> Broco".to_string());
        }
        editor.simulate_quiet_finalize();

        let u1_outcome = coordinator
            .latest_evolution_outcome()
            .ok_or_else(|| "missing evolution outcome after Utterance 1 edit".to_string())?;
        if u1_outcome.decision != EvolutionDecision::Learned {
            return Err(format!(
                "expected EvolutionDecision::Learned for 布洛克 -> Broco, got: {u1_outcome:?}"
            ));
        }
        let has_broco_pair = u1_outcome
            .learned_pairs
            .iter()
            .any(|p| p.wrong_surface == "布洛克" && p.correct_surface == "Broco");
        if !has_broco_pair {
            return Err(format!(
                "expected learned pair 布洛克 -> Broco, got: {:?}",
                u1_outcome.learned_pairs
            ));
        }

        // Noise Gate 1: WHOLE_SENTENCE_REWRITE must be rejected.
        editor.configure_field(Some("【备忘】（完）"), Some(4), None, None, None);
        coordinator
            .handle_hotkey_event(HotkeyEvent::HoldStarted)
            .await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        coordinator.handle_hotkey_event(HotkeyEvent::Released).await;
        editor.simulate_user_set_text("【备忘】周末去爬山顺便买点水果回来吃（完）", None);
        editor.simulate_quiet_finalize();
        let rewrite_outcome = coordinator
            .latest_evolution_outcome()
            .ok_or_else(|| "missing evolution outcome for rewrite noise gate".to_string())?;
        if rewrite_outcome.decision != EvolutionDecision::Rejected
            || rewrite_outcome.reject_reason.as_deref() != Some("WHOLE_SENTENCE_REWRITE")
        {
            return Err(format!(
                "expected WHOLE_SENTENCE_REWRITE rejection, got: {rewrite_outcome:?}"
            ));
        }

        // Noise Gate 2: TOTAL_DELETION must be rejected.
        editor.configure_field(Some(""), None, None, None, None);
        coordinator
            .handle_hotkey_event(HotkeyEvent::HoldStarted)
            .await;
        tokio::time::sleep(Duration::from_millis(30)).await;
        coordinator.handle_hotkey_event(HotkeyEvent::Released).await;
        editor.simulate_user_set_text("", Some(0));
        editor.simulate_quiet_finalize();
        let delete_outcome = coordinator
            .latest_evolution_outcome()
            .ok_or_else(|| "missing evolution outcome for total deletion noise gate".to_string())?;
        if delete_outcome.decision != EvolutionDecision::Rejected
            || delete_outcome.reject_reason.as_deref() != Some("TOTAL_DELETION")
        {
            return Err(format!(
                "expected TOTAL_DELETION rejection, got: {delete_outcome:?}"
            ));
        }

        // Checkpoint WAL and drop coordinator + SQLite engine to simulate full process restart.
        coordinator.stop().await;
        evolution
            .checkpoint()
            .map_err(|e| format!("SQLite WAL checkpoint failed: {e}"))?;

        (
            inserted_after_u1,
            u1_outcome.learned_pairs.len(),
            rewrite_outcome.reject_reason.unwrap_or_default(),
            delete_outcome.reject_reason.unwrap_or_default(),
        )
    };

    // -----------------------------------------------------------------------
    // Stage 3: SQLite WAL reopen restart persistence + Utterance 2 auto-correct
    // -----------------------------------------------------------------------
    let reopened_evolution = Arc::new(
        SqliteEvolutionEngine::open(&db_path)
            .map_err(|e| format!("reopen SQLite evolution DB after restart failed: {e}"))?,
    );
    let persisted_hotwords = reopened_evolution
        .export_asr_hotwords(50)
        .map_err(|e| format!("export_asr_hotwords failed: {e}"))?;
    if !persisted_hotwords.iter().any(|w| w == "Broco") {
        return Err(format!(
            "SQLite WAL restart persistence failed: 'Broco' missing from hotwords {persisted_hotwords:?}"
        ));
    }

    let editor2 = Arc::new(SimulatedFocusedEditor::new(""));
    let hotkey2 = Arc::new(ManualHotkeyMonitor::new());
    let audio2 = Arc::new(PulseAudioCapture::new());
    let scripted_asr2 = Arc::new(ScriptedPipelineAsr::new(vec![ScriptedUtterance {
        partials: vec![
            ("".to_string(), "嗯，我们下周把".to_string()),
            (
                "嗯，我们下周把".to_string(),
                "布洛克引擎部署到测试环境".to_string(),
            ),
        ],
        final_text: utt1_raw.to_string(),
    }]));

    let coordinator2 = VoicePipelineCoordinator::with_frontmost_app_provider(
        effective_cfg.clone(),
        Arc::clone(&scripted_asr2) as Arc<dyn AsrEngine>,
        Arc::clone(&refiner),
        Arc::clone(&reopened_evolution) as Arc<dyn SelfEvolutionStore>,
        Arc::clone(&hotkey2) as Arc<dyn HotkeyMonitor>,
        audio2 as Arc<dyn AudioCapture>,
        Arc::clone(&editor2) as Arc<dyn wrenkey_core::TextInjector>,
        Arc::clone(&editor2) as Arc<dyn wrenkey_core::FocusedTextObserver>,
        Some(Arc::new(|| Some("io.wrenkey.simulator".to_string()))),
    );

    coordinator2
        .handle_hotkey_event(HotkeyEvent::HoldStarted)
        .await;
    tokio::time::sleep(Duration::from_millis(40)).await;
    coordinator2
        .handle_hotkey_event(HotkeyEvent::Released)
        .await;

    let seen_opts = scripted_asr2.seen_options();
    let hotword_passed = seen_opts
        .first()
        .is_some_and(|opts| opts.vocabulary.iter().any(|w| w == "Broco"));
    if !hotword_passed {
        return Err(format!(
            "Utterance 2 did not pass persisted hotword 'Broco' to ASR options: {seen_opts:?}"
        ));
    }

    let utt2_inserted = editor2.text();
    if !utt2_inserted.contains("Broco") || utt2_inserted.contains("布洛克") {
        return Err(format!(
            "Utterance 2 was not auto-corrected after restart: {utt2_inserted:?}"
        ));
    }

    // -----------------------------------------------------------------------
    // Stage 4: Unload both ASR and LLM workers cleanly to WorkerRuntimeState::Unloaded
    // -----------------------------------------------------------------------
    coordinator2.stop().await;
    coordinator2.unload_models_now().await;
    asr_manager.unload().await;
    refiner.unload().await;

    let asr_after_unload = asr_manager.runtime_state().await;
    let llm_after_unload = refiner.runtime_state().await;
    if asr_after_unload != WorkerRuntimeState::Unloaded {
        return Err(format!(
            "expected ASR worker Unloaded after unload, got {asr_after_unload:?}"
        ));
    }
    if llm_after_unload != WorkerRuntimeState::Unloaded {
        return Err(format!(
            "expected LLM refiner Unloaded after unload, got {llm_after_unload:?}"
        ));
    }

    Ok(json!({
        "passed": true,
        "mode": if mock { "mock" } else { "live" },
        "elapsed_ms": started.elapsed().as_millis() as u64,
        "asr_worker": {
            "path": worker_path.display().to_string(),
            "ready_state": asr_ready_state,
            "click_gate_transcript": click_gate_text,
            "probe_transcript": asr_probe_text,
            "after_unload_state": asr_after_unload,
        },
        "refiner": {
            "ready_state": llm_ready_state,
            "after_unload_state": llm_after_unload,
        },
        "evolution": {
            "utterance_1_inserted": utt1_inserted,
            "learned_pair_count": learned_pair_count,
            "noise_gate_rewrite": rewrite_reject_reason,
            "noise_gate_deletion": delete_reject_reason,
            "persisted_hotwords_after_reopen": persisted_hotwords,
            "utterance_2_auto_corrected": utt2_inserted,
        }
    }))
}

async fn run_single_asr_worker_utterance(
    asr: &AsrWorkerManager,
    pcm: &[f32],
    vocabulary: Vec<String>,
) -> std::result::Result<String, String> {
    let mut rx = asr
        .start_utterance(ASRSessionOptions {
            language: "zh".to_string(),
            vocabulary,
            prompt: None,
        })
        .await
        .map_err(|e| format!("ASR start_utterance failed: {e}"))?;

    for chunk in pcm.chunks(3_200) {
        asr.feed_audio(chunk)
            .await
            .map_err(|e| format!("ASR feed_audio failed: {e}"))?;
    }
    asr.finish_utterance()
        .await
        .map_err(|e| format!("ASR finish_utterance failed: {e}"))?;

    let mut final_text = String::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_secs(15), rx.recv()).await {
            Ok(Some(ASREvent::Final { text, .. })) => {
                final_text = text;
                break;
            }
            Ok(Some(ASREvent::Error { message })) => {
                return Err(format!("ASR worker error event: {message}"));
            }
            Ok(Some(_)) => {}
            Ok(None) => break,
            Err(_) => return Err("timed out waiting for ASR worker Final event".to_string()),
        }
    }
    Ok(final_text)
}

fn build_click_and_silence_pcm() -> Vec<f32> {
    let mut pcm: Vec<f32> = (0..400)
        .map(|i| (std::f32::consts::TAU * 350.0 * i as f32 / 16_000.0).sin() * 0.55)
        .collect();
    pcm.resize(pcm.len() + 16_000, 0.0);
    pcm
}

fn sustained_probe_tone_pcm() -> Vec<f32> {
    // 1.0s sustained 440 Hz tone at 16 kHz triggers streaming & decode cleanly.
    (0..16_000)
        .map(|i| (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin() * 0.18)
        .collect()
}

#[cfg(target_os = "macos")]
fn prepare_probe_audio_pcm(mock: bool, temp_dir: &Path) -> Vec<f32> {
    if !mock {
        if let Some(speech) = try_synthesize_macos_speech_pcm(temp_dir) {
            return speech;
        }
    }
    sustained_probe_tone_pcm()
}

#[cfg(not(target_os = "macos"))]
fn prepare_probe_audio_pcm(_mock: bool, _temp_dir: &Path) -> Vec<f32> {
    sustained_probe_tone_pcm()
}

#[cfg(target_os = "macos")]
fn try_synthesize_macos_speech_pcm(temp_dir: &Path) -> Option<Vec<f32>> {
    let aiff_path = temp_dir.join("probe.aiff");
    let raw_path = temp_dir.join("probe_16k.raw");

    let zh_ok = std::process::Command::new("/usr/bin/say")
        .args(["-v", "Tingting", "-o"])
        .arg(&aiff_path)
        .arg("本地语音输入测试")
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let say_ok = zh_ok
        || std::process::Command::new("/usr/bin/say")
            .args(["-o"])
            .arg(&aiff_path)
            .arg("WrenKey local voice test")
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
    if !say_ok || !aiff_path.is_file() {
        return None;
    }

    let conv_ok = std::process::Command::new("/usr/bin/afconvert")
        .args(["-f", "caff", "-d", "LEF32@16000", "-c", "1"])
        .arg(&aiff_path)
        .arg(&raw_path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !conv_ok || !raw_path.is_file() {
        return None;
    }

    let bytes = std::fs::read(&raw_path).ok()?;
    let data_pos = bytes.windows(4).position(|w| w == b"data")?;
    // CAF 'data' chunk: 4-byte tag + 8-byte chunk size + 4-byte edit count + PCM samples.
    let pcm_start = data_pos + 16;
    if pcm_start >= bytes.len() {
        return None;
    }
    let pcm_bytes = &bytes[pcm_start..];
    let mut samples = Vec::with_capacity(pcm_bytes.len() / 4);
    for chunk in pcm_bytes.chunks_exact(4) {
        let s = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        samples.push(if s.is_finite() {
            s.clamp(-1.0, 1.0)
        } else {
            0.0
        });
    }
    if samples.len() >= 1_600 {
        Some(samples)
    } else {
        None
    }
}

struct ManualHotkeyMonitor {
    tx: broadcast::Sender<HotkeyEvent>,
    active: AtomicBool,
}

impl ManualHotkeyMonitor {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(16);
        Self {
            tx,
            active: AtomicBool::new(false),
        }
    }
}

impl HotkeyMonitor for ManualHotkeyMonitor {
    fn start(&self) -> Result<()> {
        self.active.store(true, Ordering::SeqCst);
        Ok(())
    }
    fn stop(&self) {
        self.active.store(false, Ordering::SeqCst);
    }
    fn subscribe(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }
    fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }
}

struct PulseAudioCapture {
    capturing: AtomicBool,
}

impl PulseAudioCapture {
    fn new() -> Self {
        Self {
            capturing: AtomicBool::new(false),
        }
    }
}

impl AudioCapture for PulseAudioCapture {
    fn start_capture(&self, on_chunk: AudioChunkCallback) -> Result<()> {
        self.capturing.store(true, Ordering::SeqCst);
        on_chunk(vec![0.12_f32; 1_600], 0.45);
        Ok(())
    }
    fn stop_capture(&self) {
        self.capturing.store(false, Ordering::SeqCst);
    }
    fn is_capturing(&self) -> bool {
        self.capturing.load(Ordering::SeqCst)
    }
}

struct ScriptedUtterance {
    partials: Vec<(String, String)>,
    final_text: String,
}

struct ScriptedPipelineAsr {
    queue: Mutex<VecDeque<ScriptedUtterance>>,
    seen_options: Mutex<Vec<ASRSessionOptions>>,
    active_tx: Mutex<Option<(mpsc::Sender<ASREvent>, String)>>,
}

impl ScriptedPipelineAsr {
    fn new(utterances: Vec<ScriptedUtterance>) -> Self {
        Self {
            queue: Mutex::new(utterances.into()),
            seen_options: Mutex::new(Vec::new()),
            active_tx: Mutex::new(None),
        }
    }

    fn seen_options(&self) -> Vec<ASRSessionOptions> {
        self.seen_options
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }
}

#[async_trait]
impl AsrEngine for ScriptedPipelineAsr {
    async fn start_utterance(
        &self,
        options: ASRSessionOptions,
    ) -> Result<mpsc::Receiver<ASREvent>> {
        if let Ok(mut seen) = self.seen_options.lock() {
            seen.push(options);
        }
        let script = self
            .queue
            .lock()
            .map_err(|_| WrenKeyError::Asr("scripted ASR lock poisoned".to_string()))?
            .pop_front()
            .unwrap_or(ScriptedUtterance {
                partials: Vec::new(),
                final_text: String::new(),
            });

        let (tx, rx) = mpsc::channel(32);
        let _ = tx.send(ASREvent::Ready).await;
        for (committed, volatile) in script.partials {
            let _ = tx
                .send(ASREvent::Partial {
                    committed,
                    volatile,
                })
                .await;
        }
        if let Ok(mut guard) = self.active_tx.lock() {
            *guard = Some((tx, script.final_text));
        }
        Ok(rx)
    }

    async fn feed_audio(&self, _pcm_16k_f32: &[f32]) -> Result<()> {
        Ok(())
    }

    async fn finish_utterance(&self) -> Result<()> {
        let taken = self.active_tx.lock().ok().and_then(|mut g| g.take());
        if let Some((tx, final_text)) = taken {
            let _ = tx
                .send(ASREvent::Final {
                    text: final_text,
                    latency_ms: 35,
                })
                .await;
        }
        Ok(())
    }

    async fn cancel_utterance(&self) {
        if let Ok(mut guard) = self.active_tx.lock() {
            let _ = guard.take();
        }
    }

    async fn warmup(&self) -> Result<()> {
        Ok(())
    }

    async fn unload(&self) {}

    async fn runtime_state(&self) -> WorkerRuntimeState {
        WorkerRuntimeState::Unloaded
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parser_handles_all_modes_and_macos_psn() {
        assert_eq!(
            parse_cli_args(["wrenkey-app"]).unwrap(),
            CliAction::LaunchGui
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "-psn_0_12345"]).unwrap(),
            CliAction::LaunchGui
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "--status"]).unwrap(),
            CliAction::Status
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "--selftest-e2e"]).unwrap(),
            CliAction::SelftestE2e { mock: false }
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "--selftest-e2e", "--mock"]).unwrap(),
            CliAction::SelftestE2e { mock: true }
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "--bench-idle", "5"]).unwrap(),
            CliAction::BenchIdle { secs: 5 }
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "--bench-idle=2"]).unwrap(),
            CliAction::BenchIdle { secs: 2 }
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "--help"]).unwrap(),
            CliAction::Help
        );
        assert_eq!(
            parse_cli_args(["wrenkey-app", "--version"]).unwrap(),
            CliAction::Version
        );
        assert!(parse_cli_args(["wrenkey-app", "--unknown-flag"]).is_err());
    }
}
