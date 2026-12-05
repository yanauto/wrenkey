mod audio_preprocess;
mod lookback;
mod transcribe_abi;
mod worker;

use std::io;
use std::path::PathBuf;

use wrenkey_core::WrenKeyConfig;

use crate::worker::{
    emit_envelope, error_envelope, MockAsrBackend, TranscribeCppBackend, WorkerLoop,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerCliOptions {
    model_path: Option<PathBuf>,
    lib_dirs: Vec<PathBuf>,
    n_ctx: i32,
    prefer_gpu: bool,
    no_mmap: bool,
    mock_mode: bool,
}

impl Default for WorkerCliOptions {
    fn default() -> Self {
        Self {
            model_path: None,
            lib_dirs: Vec::new(),
            n_ctx: 4096,
            prefer_gpu: true,
            no_mmap: false,
            mock_mode: false,
        }
    }
}

impl WorkerCliOptions {
    fn parse<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut opts = Self::default();
        let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_string()).collect();
        let mut idx = 1;
        while idx < items.len() {
            match items[idx].as_str() {
                "--model" => {
                    if let Some(val) = items.get(idx + 1) {
                        opts.model_path = Some(PathBuf::from(val));
                        idx += 1;
                    }
                }
                "--lib-dir" => {
                    if let Some(val) = items.get(idx + 1) {
                        opts.lib_dirs.push(PathBuf::from(val));
                        idx += 1;
                    }
                }
                "--n-ctx" => {
                    if let Some(val) = items.get(idx + 1).and_then(|s| s.parse::<i32>().ok()) {
                        opts.n_ctx = val;
                        idx += 1;
                    }
                }
                "--cpu" => {
                    opts.prefer_gpu = false;
                }
                "--no-mmap" => {
                    opts.no_mmap = true;
                }
                "--mock" => {
                    opts.mock_mode = true;
                }
                _ => {}
            }
            idx += 1;
        }
        opts
    }
}

fn discover_model_path(cli_model: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(path) = cli_model {
        return Some(path);
    }
    if let Some(env_path) = std::env::var_os("WRENKEY_ASR_MODEL_PATH") {
        let path = PathBuf::from(env_path);
        if !path.as_os_str().is_empty() {
            return Some(path);
        }
    }
    let mut cfg = WrenKeyConfig::default();
    let data_dir = WrenKeyConfig::default_data_dir();
    cfg.discover_local_assets(&data_dir);
    cfg.asr_model_path
}

fn main() {
    let cli = WorkerCliOptions::parse(std::env::args());
    let stdin = io::stdin();
    let stdout = io::stdout();

    if cli.mock_mode {
        let mut runner = WorkerLoop::new(MockAsrBackend::new());
        runner.run(stdin.lock(), stdout.lock());
        return;
    }

    let Some(model_path) = discover_model_path(cli.model_path) else {
        let mut out = stdout.lock();
        emit_envelope(
            &mut out,
            &error_envelope(
                None,
                "ASR model not found; pass --model <path> or set WRENKEY_ASR_MODEL_PATH"
                    .to_string(),
            ),
        );
        std::process::exit(2);
    };

    let backend = TranscribeCppBackend::new(
        model_path,
        cli.lib_dirs,
        cli.n_ctx,
        cli.prefer_gpu,
        cli.no_mmap,
    );
    let mut runner = WorkerLoop::new(backend);
    runner.run(stdin.lock(), stdout.lock());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parser_supports_repeatable_lib_dirs_and_flags() {
        let parsed = WorkerCliOptions::parse([
            "wrenkey-asr-worker",
            "--model",
            "/opt/models/qwen3-asr.gguf",
            "--lib-dir",
            "/opt/lib1",
            "--lib-dir",
            "/opt/lib2",
            "--n-ctx",
            "8192",
            "--cpu",
            "--no-mmap",
            "--mock",
        ]);
        assert_eq!(
            parsed.model_path,
            Some(PathBuf::from("/opt/models/qwen3-asr.gguf"))
        );
        assert_eq!(
            parsed.lib_dirs,
            vec![PathBuf::from("/opt/lib1"), PathBuf::from("/opt/lib2")]
        );
        assert_eq!(parsed.n_ctx, 8192);
        assert!(!parsed.prefer_gpu);
        assert!(parsed.no_mmap);
        assert!(parsed.mock_mode);
    }
}
