pub mod asr;
pub mod config;
pub mod evolution;
pub mod memory;
pub mod model_hub;
pub mod models;
pub mod phonetics;
pub mod refiner;
pub mod streaming;
pub mod traits;

pub use asr::AsrWorkerManager;
pub use config::{
    HardwareTier, HotkeyBinding, RefinerBackendPreference, WrenKeyConfig, WrenKeyConstants,
};
pub use evolution::{EditAnchorAndFilter, SqliteEvolutionEngine, SqliteEvolutionStore};
pub use memory::{
    current_process_memory, detect_hardware_profile, process_memory, recommend_hardware_tier,
    resolve_hardware_tier, total_phys_footprint_bytes,
};
pub use model_hub::{
    default_model_catalog, detect_installed_models, detect_local_model, download_model,
    recommended_models, recommended_models_for_tier, verify_file_sha256, verify_gguf_header,
    ModelDownloader,
};
pub use models::*;
pub use phonetics::{DefaultMultilingualPhoneticMatcher, DefaultPhoneticMatcher};
pub use refiner::{
    HybridTextRefiner, LlamaServerBackend, OllamaLoopbackBackend, RefinerLLMBackend,
    RuleOnlyFallbackRefiner, RuleOnlyRefiner, SpokenTextRefiner,
};
pub use streaming::{
    split_utf16_safe_chunks, LookbackSegmenter, LookbackSegmenterConfig, StreamingTextSession,
};
pub use traits::*;

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn config_defaults_and_serde_roundtrip() {
        let cfg = WrenKeyConfig::default();
        assert_eq!(cfg.language, "auto");
        assert_eq!(cfg.primary_language, "zh");
        assert!(cfg.code_switch_lock);
        assert_eq!(cfg.effective_asr_language(), "zh");
        assert_eq!(cfg.asr_idle_unload_secs, 60);
        assert_eq!(cfg.llm_idle_unload_secs, 90);
        assert_eq!(cfg.fn_hold_debounce_ms, 180);
        assert_eq!(cfg.edit_watch_timeout_secs, 25);
        assert_eq!(cfg.edit_quiet_finalize_ms, 2500);
        assert_eq!(cfg.max_asr_hotwords, 50);
        assert_eq!(cfg.max_llm_hints, 12);
        assert!(!cfg.setup_completed);

        #[cfg(target_os = "macos")]
        assert_eq!(cfg.hotkey, HotkeyBinding::Fn);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(cfg.hotkey, HotkeyBinding::RightAlt);

        let dir = TempDir::new().expect("tempdir");
        cfg.ensure_directories(dir.path()).expect("ensure dirs");
        let path = WrenKeyConfig::config_path_in(dir.path());
        cfg.save_to(&path).expect("save config");

        let loaded = WrenKeyConfig::load_from(&path).expect("load config");
        assert_eq!(loaded, cfg);
        assert!(loaded.validate().is_ok());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn config_language_and_backend_resolution() {
        let mut cfg = WrenKeyConfig {
            code_switch_lock: false,
            ..Default::default()
        };
        assert_eq!(cfg.effective_asr_language(), "auto");

        cfg.language = "en".to_string();
        assert_eq!(cfg.effective_asr_language(), "en");

        assert_eq!(
            cfg.resolved_backend_order(),
            vec![
                RefinerBackendPreference::LlamaServer,
                RefinerBackendPreference::OllamaLoopback,
                RefinerBackendPreference::RuleOnly,
            ]
        );

        cfg.enable_llm_refiner = false;
        assert_eq!(
            cfg.resolved_backend_order(),
            vec![RefinerBackendPreference::RuleOnly]
        );
    }

    #[test]
    fn pcm_base64_and_ndjson_roundtrip() {
        let samples = vec![0.0_f32, 0.25, -0.5, f32::NAN, f32::INFINITY, 1.0];
        let encoded = encode_pcm_f32_base64(&samples);
        let decoded = decode_pcm_f32_base64(&encoded).expect("valid pcm base64");
        assert_eq!(decoded, vec![0.0, 0.25, -0.5, 0.0, 0.0, 1.0]);

        let opts = ASRSessionOptions {
            language: "zh".to_string(),
            vocabulary: vec!["WrenKey".to_string(), "Kubernetes".to_string()],
            prompt: None,
        };
        let cmd = ASRWorkerCommand::start_utterance("utt-1", &opts);
        let line = cmd.encode_ndjson_line().expect("ndjson encode");
        assert!(line.ends_with('\n'));
        let parsed: ASRWorkerCommand = serde_json::from_str(line.trim()).expect("parse cmd");
        assert_eq!(parsed, cmd);
    }

    #[test]
    fn evolution_models_roundtrip_json() {
        let anchor =
            InsertionAnchor::new("io.wrenkey.editor", "hello ", "", 6, "都包", "都包", "都包");
        let session = ObservedEditSession {
            anchor,
            final_observed_text: "hello 豆包".to_string(),
            last_non_empty_observed_text: "hello 豆包".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: now_epoch_ms(),
        };
        let json = serde_json::to_string(&session).expect("serialize session");
        let parsed: ObservedEditSession = serde_json::from_str(&json).expect("deserialize session");
        assert_eq!(parsed, session);

        let delta = StreamingEditDelta::new(0, "");
        assert!(delta.is_empty());
        assert!(!StreamingEditDelta::new(1, "Kube").is_empty());
    }

    #[test]
    fn process_memory_and_hardware_tiering() {
        let mem = current_process_memory();
        assert_eq!(mem.pid, std::process::id());
        assert!(mem.phys_footprint_bytes > 0);
        assert!(mem.resident_bytes > 0);

        let profile = detect_hardware_profile();
        assert!(!profile.os.is_empty());
        assert!(!profile.arch.is_empty());
        assert!(profile.cpu_cores >= 1);
        assert!(profile.total_ram_bytes > 0);

        let gib = 1024_u64 * 1024 * 1024;
        assert_eq!(
            recommend_hardware_tier(32 * gib, GpuBackend::Metal),
            HardwareTier::Full
        );
        assert_eq!(
            recommend_hardware_tier(12 * gib, GpuBackend::Cuda),
            HardwareTier::Balanced
        );
        assert_eq!(
            recommend_hardware_tier(8 * gib, GpuBackend::CpuOnly),
            HardwareTier::Lite
        );
        assert_eq!(
            resolve_hardware_tier(HardwareTier::Auto, &profile),
            profile.recommended_tier
        );
        assert_eq!(
            resolve_hardware_tier(HardwareTier::Lite, &profile),
            HardwareTier::Lite
        );
    }
}
