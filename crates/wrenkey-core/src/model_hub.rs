use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use directories::BaseDirs;
use sha2::{Digest, Sha256};

use crate::config::HardwareTier;
use crate::memory::{detect_hardware_profile, resolve_hardware_tier};
use crate::models::{
    DownloadPhase, DownloadProgress, GpuBackend, HardwareProfile, ModelKind, ModelSpec, Result,
    WrenKeyError,
};

pub const GGUF_MAGIC: &[u8; 4] = b"GGUF";

pub const MODEL_ID_ASR_1_7B_Q8: &str = "qwen3-asr-1.7b-q8";
pub const MODEL_ID_ASR_0_6B_Q8: &str = "qwen3-asr-0.6b-q8";
pub const MODEL_ID_REFINER_4B_Q4KM: &str = "qwen3.5-4b-q4km";

/// Curated offline model catalog used exclusively during explicit first-run setup.
pub fn default_model_catalog() -> Vec<ModelSpec> {
    vec![
        ModelSpec {
            id: MODEL_ID_ASR_1_7B_Q8.to_string(),
            name: "Qwen3-ASR 1.7B (Q8_0)".to_string(),
            kind: ModelKind::Asr,
            filename: "Qwen3-ASR-1.7B-Q8_0.gguf".to_string(),
            download_url: "https://huggingface.co/handy-computer/Qwen3-ASR-1.7B-gguf/resolve/main/Qwen3-ASR-1.7B-Q8_0.gguf".to_string(),
            sha256: String::new(),
            size_bytes: 2_010_000_000,
            min_tier: HardwareTier::Balanced,
            description: "High-accuracy 30-language local ASR model (~2.0 GB, Full/Balanced GPU default).".to_string(),
        },
        ModelSpec {
            id: MODEL_ID_ASR_0_6B_Q8.to_string(),
            name: "Qwen3-ASR 0.6B (Q8_0)".to_string(),
            kind: ModelKind::Asr,
            filename: "Qwen3-ASR-0.6B-Q8_0.gguf".to_string(),
            download_url: "https://huggingface.co/handy-computer/Qwen3-ASR-0.6B-gguf/resolve/main/Qwen3-ASR-0.6B-Q8_0.gguf".to_string(),
            sha256: String::new(),
            size_bytes: 710_000_000,
            min_tier: HardwareTier::Lite,
            description: "Lightweight 30-language local ASR model (~0.7 GB, Lite & CPU-only tier).".to_string(),
        },
        ModelSpec {
            id: MODEL_ID_REFINER_4B_Q4KM.to_string(),
            name: "Qwen3.5 4B Refiner (Q4_K_M)".to_string(),
            kind: ModelKind::Refiner,
            filename: "Qwen3.5-4B-Q4_K_M.gguf".to_string(),
            download_url: "https://huggingface.co/unsloth/Qwen3.5-4B-GGUF/resolve/main/Qwen3.5-4B-Q4_K_M.gguf".to_string(),
            sha256: String::new(),
            size_bytes: 2_740_000_000,
            min_tier: HardwareTier::Balanced,
            description: "Local spoken-text disfluency, punctuation, and lexicon refiner (~2.6 GB, reasoning disabled).".to_string(),
        },
    ]
}

/// Returns the recommended 1-2 setup models for the given hardware profile and tier preference.
pub fn recommended_models(profile: &HardwareProfile, tier: HardwareTier) -> Vec<ModelSpec> {
    let resolved = resolve_hardware_tier(tier, profile);
    let catalog = default_model_catalog();
    let find = |id: &str| catalog.iter().find(|m| m.id == id).cloned();

    let mut out = Vec::new();
    match resolved {
        HardwareTier::Full => {
            if let Some(m) = find(MODEL_ID_ASR_1_7B_Q8) {
                out.push(m);
            }
            if let Some(m) = find(MODEL_ID_REFINER_4B_Q4KM) {
                out.push(m);
            }
        }
        HardwareTier::Balanced => {
            let asr_id = if profile.gpu_backend != GpuBackend::CpuOnly {
                MODEL_ID_ASR_1_7B_Q8
            } else {
                MODEL_ID_ASR_0_6B_Q8
            };
            if let Some(m) = find(asr_id) {
                out.push(m);
            }
            if let Some(m) = find(MODEL_ID_REFINER_4B_Q4KM) {
                out.push(m);
            }
        }
        HardwareTier::Lite => {
            if let Some(m) = find(MODEL_ID_ASR_0_6B_Q8) {
                out.push(m);
            }
        }
        HardwareTier::Auto => {}
    }
    out
}

pub fn recommended_models_for_tier(tier: HardwareTier) -> Vec<ModelSpec> {
    let profile = detect_hardware_profile();
    recommended_models(&profile, tier)
}

/// Detects whether `spec` already exists locally inside `models_dir`, any `extra_search_dirs`,
/// or the standard HuggingFace hub cache (`~/.cache/huggingface/hub/`), verifying GGUF header.
pub fn detect_local_model(
    spec: &ModelSpec,
    models_dir: &Path,
    extra_search_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let min_bytes = minimum_valid_bytes(spec);

    let direct = models_dir.join(&spec.filename);
    if is_valid_gguf(&direct, min_bytes) {
        return Some(direct);
    }

    for dir in extra_search_dirs {
        let candidate = dir.join(&spec.filename);
        if is_valid_gguf(&candidate, min_bytes) {
            return Some(candidate);
        }
    }

    if let Some(base) = BaseDirs::new() {
        let hf_hub = base.home_dir().join(".cache/huggingface/hub");
        if let Some(found) = search_huggingface_hub(&hf_hub, &spec.filename, min_bytes) {
            return Some(found);
        }
    }

    None
}

pub fn detect_installed_models(
    models_dir: &Path,
    extra_search_dirs: &[PathBuf],
) -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    for spec in default_model_catalog() {
        if let Some(path) = detect_local_model(&spec, models_dir, extra_search_dirs) {
            found.insert(spec.id, path);
        }
    }
    found
}

pub fn verify_gguf_header(path: &Path, min_bytes: u64) -> Result<bool> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() < min_bytes.max(GGUF_MAGIC.len() as u64) {
        return Ok(false);
    }
    let mut file = File::open(path)?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)?;
    Ok(&magic == GGUF_MAGIC)
}

pub fn compute_file_sha256(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex_lower(&hasher.finalize()))
}

pub fn verify_file_sha256(path: &Path, expected_hex: &str) -> Result<bool> {
    let expected = expected_hex.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(WrenKeyError::ModelHub(format!(
            "invalid expected SHA-256 hex digest: {expected_hex}"
        )));
    }
    let actual = compute_file_sha256(path)?;
    Ok(actual == expected)
}

/// Explicitly downloads a single `ModelSpec` to `dest_dir` via atomic `.part` streaming,
/// reporting live `DownloadProgress`, verifying GGUF header + optional SHA-256, and enforcing
/// `0600` file permissions on Unix. Only invoked on explicit user action during Setup.
pub fn download_model<F>(spec: &ModelSpec, dest_dir: &Path, progress_cb: F) -> Result<PathBuf>
where
    F: FnMut(DownloadProgress),
{
    ModelDownloader::new().download_sync(spec, dest_dir, progress_cb)
}

#[derive(Debug, Default)]
pub struct ModelDownloader;

impl ModelDownloader {
    pub fn new() -> Self {
        Self
    }

    pub fn download_sync<F>(
        &self,
        spec: &ModelSpec,
        dest_dir: &Path,
        on_progress: F,
    ) -> Result<PathBuf>
    where
        F: FnMut(DownloadProgress),
    {
        self.download_sync_cancellable(spec, dest_dir, None, on_progress)
    }

    pub fn download_sync_cancellable<F>(
        &self,
        spec: &ModelSpec,
        dest_dir: &Path,
        cancel_flag: Option<&AtomicBool>,
        mut on_progress: F,
    ) -> Result<PathBuf>
    where
        F: FnMut(DownloadProgress),
    {
        if spec.filename.trim().is_empty()
            || spec.filename.contains('/')
            || spec.filename.contains('\\')
        {
            return Err(WrenKeyError::ModelHub(format!(
                "unsafe model filename: {}",
                spec.filename
            )));
        }
        if spec.download_url.trim().is_empty() {
            return Err(WrenKeyError::ModelHub(format!(
                "missing download_url for model {}",
                spec.id
            )));
        }

        if !dest_dir.exists() {
            fs::create_dir_all(dest_dir)?;
            set_private_permissions(dest_dir, true)?;
        }

        let final_path = dest_dir.join(&spec.filename);
        let part_path = dest_dir.join(format!("{}.part", spec.filename));

        on_progress(DownloadProgress {
            model_id: spec.id.clone(),
            downloaded_bytes: 0,
            total_bytes: spec.size_bytes,
            percent: 0.0,
            phase: DownloadPhase::Pending,
            error: None,
        });

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(30))
            .timeout_read(Duration::from_secs(60))
            .build();

        let response = agent.get(&spec.download_url).call().map_err(|e| {
            let msg = format!("download request failed for {}: {e}", spec.id);
            on_progress(DownloadProgress {
                model_id: spec.id.clone(),
                downloaded_bytes: 0,
                total_bytes: spec.size_bytes,
                percent: 0.0,
                phase: DownloadPhase::Failed,
                error: Some(msg.clone()),
            });
            WrenKeyError::ModelHub(msg)
        })?;

        let content_length = response
            .header("Content-Length")
            .and_then(|v| v.parse::<u64>().ok());
        let total_bytes = content_length.unwrap_or(spec.size_bytes);

        let mut reader = response.into_reader();
        let mut part_file = File::create(&part_path)?;
        set_private_permissions(&part_path, false)?;

        let mut hasher = Sha256::new();
        let mut buf = [0u8; 64 * 1024];
        let mut downloaded: u64 = 0;

        loop {
            if cancel_flag.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                drop(part_file);
                let _ = fs::remove_file(&part_path);
                on_progress(DownloadProgress {
                    model_id: spec.id.clone(),
                    downloaded_bytes: downloaded,
                    total_bytes,
                    percent: compute_percent(downloaded, total_bytes),
                    phase: DownloadPhase::Cancelled,
                    error: Some("download cancelled".to_string()),
                });
                return Err(WrenKeyError::ModelHub("download cancelled".to_string()));
            }

            let n = match reader.read(&mut buf) {
                Ok(n) => n,
                Err(e) => {
                    drop(part_file);
                    let _ = fs::remove_file(&part_path);
                    let msg = format!("stream read failed for {}: {e}", spec.id);
                    on_progress(DownloadProgress {
                        model_id: spec.id.clone(),
                        downloaded_bytes: downloaded,
                        total_bytes,
                        percent: compute_percent(downloaded, total_bytes),
                        phase: DownloadPhase::Failed,
                        error: Some(msg.clone()),
                    });
                    return Err(WrenKeyError::ModelHub(msg));
                }
            };
            if n == 0 {
                break;
            }
            part_file.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            downloaded += n as u64;

            on_progress(DownloadProgress {
                model_id: spec.id.clone(),
                downloaded_bytes: downloaded,
                total_bytes: total_bytes.max(downloaded),
                percent: compute_percent(downloaded, total_bytes.max(downloaded)),
                phase: DownloadPhase::Downloading,
                error: None,
            });
        }
        part_file.sync_all()?;
        drop(part_file);

        on_progress(DownloadProgress {
            model_id: spec.id.clone(),
            downloaded_bytes: downloaded,
            total_bytes: total_bytes.max(downloaded),
            percent: 100.0,
            phase: DownloadPhase::Verifying,
            error: None,
        });

        let verify_result = (|| -> Result<()> {
            if let Some(expected_len) = content_length {
                if downloaded != expected_len {
                    return Err(WrenKeyError::ModelHub(format!(
                        "truncated download for {}: expected {expected_len} bytes, got {downloaded}",
                        spec.id
                    )));
                }
            }

            let min_bytes = minimum_valid_bytes(spec);
            if !verify_gguf_header(&part_path, min_bytes)? {
                return Err(WrenKeyError::ModelHub(format!(
                    "downloaded file for {} failed GGUF header or minimum size verification (min {min_bytes} bytes)",
                    spec.id
                )));
            }

            if !spec.sha256.trim().is_empty() {
                let expected = spec.sha256.trim().to_ascii_lowercase();
                let actual = encode_hex_lower(&hasher.finalize());
                if actual != expected {
                    return Err(WrenKeyError::ModelHub(format!(
                        "SHA-256 mismatch for {}: expected {expected}, got {actual}",
                        spec.id
                    )));
                }
            }

            set_private_permissions(&part_path, false)?;
            fs::rename(&part_path, &final_path)?;
            set_private_permissions(&final_path, false)?;
            Ok(())
        })();

        if let Err(err) = verify_result {
            let _ = fs::remove_file(&part_path);
            on_progress(DownloadProgress {
                model_id: spec.id.clone(),
                downloaded_bytes: downloaded,
                total_bytes: total_bytes.max(downloaded),
                percent: compute_percent(downloaded, total_bytes.max(downloaded)),
                phase: DownloadPhase::Failed,
                error: Some(err.to_string()),
            });
            return Err(err);
        }

        on_progress(DownloadProgress {
            model_id: spec.id.clone(),
            downloaded_bytes: downloaded,
            total_bytes: downloaded,
            percent: 100.0,
            phase: DownloadPhase::Completed,
            error: None,
        });

        Ok(final_path)
    }
}

fn minimum_valid_bytes(spec: &ModelSpec) -> u64 {
    if spec.size_bytes >= 10_000_000 {
        spec.size_bytes / 2
    } else {
        spec.size_bytes.max(GGUF_MAGIC.len() as u64)
    }
}

fn is_valid_gguf(path: &Path, min_bytes: u64) -> bool {
    verify_gguf_header(path, min_bytes).unwrap_or(false)
}

fn search_huggingface_hub(hub_dir: &Path, filename: &str, min_bytes: u64) -> Option<PathBuf> {
    let repos = fs::read_dir(hub_dir).ok()?;
    for repo in repos.flatten() {
        let snapshots = repo.path().join("snapshots");
        let Ok(snaps) = fs::read_dir(&snapshots) else {
            continue;
        };
        let mut snap_paths: Vec<PathBuf> = snaps.flatten().map(|e| e.path()).collect();
        snap_paths.sort();
        snap_paths.reverse();
        for snap in snap_paths {
            let candidate = snap.join(filename);
            if is_valid_gguf(&candidate, min_bytes) {
                return Some(candidate);
            }
        }
    }
    None
}

fn compute_percent(downloaded: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        ((downloaded as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
    }
}

fn encode_hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn set_private_permissions(path: &Path, is_dir: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if is_dir { 0o700 } else { 0o600 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    #[cfg(not(unix))]
    {
        let _ = (path, is_dir);
    }
    Ok(())
}
