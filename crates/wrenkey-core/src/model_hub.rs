use std::path::Path;

use crate::config::HardwareTier;
use crate::models::{DownloadProgress, ModelSpec, Result, WrenKeyError};

/// Setup-only model catalog and SHA-256 verified downloader (implemented by `core-builder`).
/// Runtime crates never invoke outbound HTTP after initial setup completes.
pub fn default_model_catalog() -> Vec<ModelSpec> {
    Vec::new()
}

pub fn recommended_models_for_tier(_tier: HardwareTier) -> Vec<ModelSpec> {
    Vec::new()
}

pub fn verify_file_sha256(_path: &Path, _expected_hex: &str) -> Result<bool> {
    Err(WrenKeyError::ModelHub(
        "SHA-256 verification not yet implemented".to_string(),
    ))
}

#[derive(Debug, Default)]
pub struct ModelDownloader;

impl ModelDownloader {
    pub fn new() -> Self {
        Self
    }

    pub fn download_sync<F>(
        &self,
        _spec: &ModelSpec,
        _dest_dir: &Path,
        _on_progress: F,
    ) -> Result<std::path::PathBuf>
    where
        F: FnMut(DownloadProgress),
    {
        Err(WrenKeyError::ModelHub(
            "Model downloader not yet implemented".to_string(),
        ))
    }
}
