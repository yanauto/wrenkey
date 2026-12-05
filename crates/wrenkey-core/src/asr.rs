use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::config::{WrenKeyConfig, WrenKeyConstants};
use crate::memory::process_memory;
use crate::models::{
    ASREvent, ASRSessionOptions, ASRWorkerCommand, ASRWorkerEventEnvelope, Result,
    WorkerRuntimeState, WrenKeyError,
};
use crate::traits::AsrEngine;

const PROXY_ENV_VARS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

struct ActiveWorker {
    child: Child,
    stdin: Option<ChildStdin>,
    pid: u32,
    is_ready: bool,
    reader_task: Option<JoinHandle<()>>,
    stderr_task: Option<JoinHandle<()>>,
}

struct AsrState {
    worker: Option<ActiveWorker>,
    is_starting: bool,
    last_error: Option<String>,
    active_utterance_id: Option<String>,
    active_event_tx: Option<mpsc::Sender<ASREvent>>,
    warmup_waiters: Vec<oneshot::Sender<Result<()>>>,
    generation: u64,
    idle_task: Option<JoinHandle<()>>,
}

struct AsrWorkerInner {
    config: WrenKeyConfig,
    explicit_worker_path: Option<PathBuf>,
    explicit_model_path: Option<PathBuf>,
    mock_mode: bool,
    idle_unload: Duration,
    state: Mutex<AsrState>,
}

impl Drop for AsrWorkerInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.try_lock() {
            if let Some(task) = guard.idle_task.take() {
                task.abort();
            }
            if let Some(mut worker) = guard.worker.take() {
                if let Some(t) = worker.reader_task.take() {
                    t.abort();
                }
                if let Some(t) = worker.stderr_task.take() {
                    t.abort();
                }
                let _ = worker.child.start_kill();
            }
        }
    }
}

/// Manages the ephemeral `wrenkey-asr-worker` child process over anonymous `stdin`/`stdout`
/// NDJSON pipes (zero TCP sockets), with crash auto-recovery and idle auto-unload to 0.0 MB.
#[derive(Clone)]
pub struct AsrWorkerManager {
    inner: Arc<AsrWorkerInner>,
}

impl std::fmt::Debug for AsrWorkerManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsrWorkerManager")
            .field("mock_mode", &self.inner.mock_mode)
            .field("idle_unload", &self.inner.idle_unload)
            .field("explicit_worker_path", &self.inner.explicit_worker_path)
            .finish()
    }
}

impl AsrWorkerManager {
    pub fn new(config: WrenKeyConfig) -> Self {
        let idle = Duration::from_secs(config.asr_idle_unload_secs);
        Self::with_options(config, None, None, false, Some(idle))
    }

    pub fn with_options(
        config: WrenKeyConfig,
        explicit_worker_path: Option<PathBuf>,
        explicit_model_path: Option<PathBuf>,
        mock_mode: bool,
        idle_unload: Option<Duration>,
    ) -> Self {
        let resolved_idle =
            idle_unload.unwrap_or_else(|| Duration::from_secs(config.asr_idle_unload_secs));
        Self {
            inner: Arc::new(AsrWorkerInner {
                config,
                explicit_worker_path,
                explicit_model_path,
                mock_mode,
                idle_unload: resolved_idle,
                state: Mutex::new(AsrState {
                    worker: None,
                    is_starting: false,
                    last_error: None,
                    active_utterance_id: None,
                    active_event_tx: None,
                    warmup_waiters: Vec::new(),
                    generation: 0,
                    idle_task: None,
                }),
            }),
        }
    }

    pub fn discover_worker_path(
        config: &WrenKeyConfig,
        explicit_path: Option<&Path>,
    ) -> Option<PathBuf> {
        candidate_worker_paths(config, explicit_path)
            .into_iter()
            .find(|p| is_executable_file(p))
    }

    async fn ensure_worker_launched(&self) -> Result<()> {
        let mut guard = self.inner.state.lock().await;
        if let Some(worker) = guard.worker.as_mut() {
            if matches!(worker.child.try_wait(), Ok(None)) {
                return Ok(());
            }
            cleanup_dead_worker_locked(&mut guard, None, false);
        }

        let candidates = candidate_worker_paths(
            &self.inner.config,
            self.inner.explicit_worker_path.as_deref(),
        );
        let Some(worker_path) = candidates.iter().find(|p| is_executable_file(p)).cloned() else {
            let searched = candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let msg = format!("wrenkey-asr-worker executable not found (searched: {searched})");
            guard.last_error = Some(msg.clone());
            return Err(WrenKeyError::Asr(msg));
        };

        let mut args: Vec<String> = Vec::new();
        if self.inner.mock_mode {
            args.push("--mock".to_string());
        } else {
            let resolved_model = self
                .inner
                .explicit_model_path
                .clone()
                .or_else(|| self.inner.config.asr_model_path.clone())
                .or_else(|| {
                    std::env::var_os("WRENKEY_ASR_MODEL_PATH")
                        .filter(|v| !v.is_empty())
                        .map(PathBuf::from)
                });
            let Some(model_path) = resolved_model else {
                let msg =
                    "Qwen3-ASR GGUF model not configured; run First-Run Setup or set asr_model_path"
                        .to_string();
                guard.last_error = Some(msg.clone());
                return Err(WrenKeyError::Asr(msg));
            };
            args.push("--model".to_string());
            args.push(model_path.to_string_lossy().into_owned());
            for dir in &self.inner.config.asr_library_search_paths {
                if !dir.as_os_str().is_empty() {
                    args.push("--lib-dir".to_string());
                    args.push(dir.to_string_lossy().into_owned());
                }
            }
        }

        let mut cmd = Command::new(&worker_path);
        cmd.args(&args)
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        for key in PROXY_ENV_VARS {
            cmd.env_remove(key);
        }

        guard.is_starting = true;
        guard.last_error = None;

        let mut child = cmd.spawn().map_err(|e| {
            guard.is_starting = false;
            let msg = format!("failed to launch {}: {e}", worker_path.display());
            guard.last_error = Some(msg.clone());
            WrenKeyError::Asr(msg)
        })?;

        let pid = child.id().unwrap_or(0);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        info!(
            pid,
            mock = self.inner.mock_mode,
            exe = %worker_path.display(),
            "spawned wrenkey-asr-worker"
        );

        let weak_stdout = Arc::downgrade(&self.inner);
        let reader_task = stdout.map(|out| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Some(inner) = weak_stdout.upgrade() else {
                        break;
                    };
                    match serde_json::from_str::<ASRWorkerEventEnvelope>(trimmed) {
                        Ok(env) => handle_worker_envelope(&inner, pid, env).await,
                        Err(e) => {
                            warn!(error = %e, line = trimmed, "malformed ASR worker stdout line");
                        }
                    }
                }
                if let Some(inner) = weak_stdout.upgrade() {
                    handle_worker_eof(&inner, pid).await;
                }
            })
        });

        let stderr_task = stderr.map(|err| {
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        debug!(pid, stderr = trimmed, "asr-worker stderr");
                    }
                }
            })
        });

        guard.worker = Some(ActiveWorker {
            child,
            stdin,
            pid,
            is_ready: false,
            reader_task,
            stderr_task,
        });

        Ok(())
    }

    async fn send_command(&self, command: &ASRWorkerCommand) -> Result<()> {
        let line = command.encode_ndjson_line()?;
        let mut guard = self.inner.state.lock().await;
        let Some(worker) = guard.worker.as_mut() else {
            return Err(WrenKeyError::Asr("ASR worker is not running".to_string()));
        };
        let Some(stdin) = worker.stdin.as_mut() else {
            return Err(WrenKeyError::Asr("ASR worker stdin closed".to_string()));
        };
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| WrenKeyError::Asr(format!("failed writing ASR command: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| WrenKeyError::Asr(format!("failed flushing ASR stdin: {e}")))?;
        Ok(())
    }
}

#[async_trait]
impl AsrEngine for AsrWorkerManager {
    async fn start_utterance(
        &self,
        options: ASRSessionOptions,
    ) -> Result<mpsc::Receiver<ASREvent>> {
        cancel_idle_timer(&self.inner).await;

        let has_active = {
            let guard = self.inner.state.lock().await;
            guard.active_utterance_id.is_some()
        };
        if has_active {
            self.cancel_utterance().await;
            cancel_idle_timer(&self.inner).await;
        }

        self.ensure_worker_launched().await?;

        let utterance_id = Uuid::new_v4().to_string();
        let (tx, rx) = mpsc::channel(128);

        let effective_lang = resolve_utterance_language(&self.inner.config, &options.language);
        let sanitized_vocab =
            sanitize_vocabulary(&options.vocabulary, self.inner.config.max_asr_hotwords);
        let session_opts = ASRSessionOptions {
            language: effective_lang,
            vocabulary: sanitized_vocab,
            prompt: options.prompt,
        };

        let already_ready = {
            let mut guard = self.inner.state.lock().await;
            guard.generation = guard.generation.wrapping_add(1);
            guard.active_utterance_id = Some(utterance_id.clone());
            guard.active_event_tx = Some(tx.clone());
            guard.worker.as_ref().is_some_and(|w| w.is_ready)
        };

        if already_ready {
            let _ = tx.try_send(ASREvent::Ready);
        }

        let cmd = ASRWorkerCommand::start_utterance(&utterance_id, &session_opts);
        if let Err(err) = self.send_command(&cmd).await {
            let mut guard = self.inner.state.lock().await;
            guard.active_utterance_id = None;
            guard.active_event_tx = None;
            let _ = tx.try_send(ASREvent::Error {
                message: err.to_string(),
            });
            drop(guard);
            schedule_idle_timer_if_idle(&self.inner).await;
            return Err(err);
        }

        Ok(rx)
    }

    async fn feed_audio(&self, pcm_16k_f32: &[f32]) -> Result<()> {
        {
            let guard = self.inner.state.lock().await;
            if guard.active_utterance_id.is_none() {
                return Err(WrenKeyError::Asr("no active ASR utterance".to_string()));
            }
            if guard.worker.is_none() {
                return Err(WrenKeyError::Asr("ASR worker is not running".to_string()));
            }
        }

        if pcm_16k_f32.is_empty() {
            return Ok(());
        }

        let max_samples = WrenKeyConstants::ASR_SAMPLE_RATE_HZ as usize;
        for chunk in pcm_16k_f32.chunks(max_samples) {
            self.send_command(&ASRWorkerCommand::audio_chunk(chunk))
                .await?;
        }
        Ok(())
    }

    async fn finish_utterance(&self) -> Result<()> {
        {
            let mut guard = self.inner.state.lock().await;
            if guard.active_utterance_id.is_none() {
                return Ok(());
            }
            if guard.worker.is_none() {
                finish_active_stream_locked(
                    &mut guard,
                    "ASR worker terminated before finish_utterance",
                );
                return Ok(());
            }
        }
        self.send_command(&ASRWorkerCommand::end_utterance()).await
    }

    async fn cancel_utterance(&self) {
        let should_send = {
            let guard = self.inner.state.lock().await;
            guard.active_utterance_id.is_some() && guard.worker.is_some()
        };
        if should_send {
            let _ = self
                .send_command(&ASRWorkerCommand::cancel_utterance())
                .await;
        }
        {
            let mut guard = self.inner.state.lock().await;
            guard.active_utterance_id = None;
            guard.active_event_tx = None;
        }
        schedule_idle_timer_if_idle(&self.inner).await;
    }

    async fn warmup(&self) -> Result<()> {
        cancel_idle_timer(&self.inner).await;
        self.ensure_worker_launched().await?;

        let rx = {
            let mut guard = self.inner.state.lock().await;
            guard.generation = guard.generation.wrapping_add(1);
            if guard.worker.as_ref().is_some_and(|w| w.is_ready) {
                drop(guard);
                schedule_idle_timer_if_idle(&self.inner).await;
                return Ok(());
            }
            let (tx, rx) = oneshot::channel();
            guard.warmup_waiters.push(tx);
            rx
        };

        if let Err(err) = self.send_command(&ASRWorkerCommand::warmup()).await {
            let mut guard = self.inner.state.lock().await;
            for waiter in guard.warmup_waiters.drain(..) {
                let _ = waiter.send(Err(WrenKeyError::Asr(err.to_string())));
            }
            return Err(err);
        }

        let res = tokio::time::timeout(Duration::from_secs(30), rx)
            .await
            .map_err(|_| WrenKeyError::Asr("ASR worker warmup timed out".to_string()))?
            .map_err(|_| WrenKeyError::Asr("ASR worker warmup channel closed".to_string()))?;

        schedule_idle_timer_if_idle(&self.inner).await;
        res
    }

    async fn unload(&self) {
        cancel_idle_timer(&self.inner).await;
        terminate_worker_gracefully(&self.inner, "unload", None).await;
    }

    async fn runtime_state(&self) -> WorkerRuntimeState {
        let mut guard = self.inner.state.lock().await;
        if guard.is_starting {
            return WorkerRuntimeState::Starting;
        }
        if let Some(worker) = guard.worker.as_mut() {
            match worker.child.try_wait() {
                Ok(None) => {
                    if worker.is_ready {
                        let pid = worker.pid;
                        let mem = process_memory(pid).map(|m| m.phys_footprint_bytes);
                        return WorkerRuntimeState::Ready {
                            pid,
                            memory_bytes: mem,
                        };
                    }
                    return WorkerRuntimeState::Starting;
                }
                Ok(Some(status)) => {
                    let msg = format!("ASR worker exited unexpectedly ({status})");
                    cleanup_dead_worker_locked(&mut guard, Some(msg.clone()), false);
                    return WorkerRuntimeState::Error { message: msg };
                }
                Err(_) => {}
            }
        }
        if let Some(err) = &guard.last_error {
            return WorkerRuntimeState::Error {
                message: err.clone(),
            };
        }
        WorkerRuntimeState::Unloaded
    }
}

// ---------------------------------------------------------------------------
// Internal Worker Lifecycle & Event Dispatch
// ---------------------------------------------------------------------------

async fn handle_worker_envelope(
    inner: &Arc<AsrWorkerInner>,
    pid: u32,
    env: ASRWorkerEventEnvelope,
) {
    let mut should_schedule_idle = false;

    {
        let mut guard = inner.state.lock().await;
        if guard.worker.as_ref().map(|w| w.pid) != Some(pid) {
            return;
        }

        match env.event.as_str() {
            "ready" => {
                guard.is_starting = false;
                guard.last_error = None;
                if let Some(worker) = guard.worker.as_mut() {
                    worker.is_ready = true;
                }
                for waiter in guard.warmup_waiters.drain(..) {
                    let _ = waiter.send(Ok(()));
                }
                if let Some(tx) = &guard.active_event_tx {
                    let _ = tx.try_send(ASREvent::Ready);
                }
            }
            "partial" => {
                let id_matches = env.id.as_deref() == guard.active_utterance_id.as_deref()
                    || env.id.as_deref().unwrap_or_default().is_empty();
                if id_matches {
                    if let Some(tx) = &guard.active_event_tx {
                        let _ = tx.try_send(ASREvent::Partial {
                            committed: env.committed.unwrap_or_default(),
                            volatile: env.volatile.unwrap_or_default(),
                        });
                    }
                }
            }
            "final" => {
                let id_matches = env.id.as_deref() == guard.active_utterance_id.as_deref()
                    || env.id.as_deref().unwrap_or_default().is_empty();
                if id_matches {
                    if let Some(tx) = guard.active_event_tx.take() {
                        let _ = tx.try_send(ASREvent::Final {
                            text: env.text.unwrap_or_default(),
                            latency_ms: env.latency_ms.unwrap_or(0),
                        });
                    }
                    guard.active_utterance_id = None;
                    should_schedule_idle = true;
                }
            }
            "cancelled" => {
                if env.id.as_deref() == guard.active_utterance_id.as_deref() {
                    guard.active_event_tx = None;
                    guard.active_utterance_id = None;
                    should_schedule_idle = true;
                }
            }
            "error" => {
                let message = env
                    .message
                    .unwrap_or_else(|| "unknown ASR worker error".to_string());
                guard.is_starting = false;
                guard.last_error = Some(message.clone());
                for waiter in guard.warmup_waiters.drain(..) {
                    let _ = waiter.send(Err(WrenKeyError::Asr(message.clone())));
                }
                if env.id.is_none() || env.id.as_deref() == guard.active_utterance_id.as_deref() {
                    finish_active_stream_locked(&mut guard, &message);
                    should_schedule_idle = true;
                }
            }
            "bye" => {}
            other => {
                debug!(event = other, "ignored unknown ASR worker event");
            }
        }
    }

    if should_schedule_idle {
        schedule_idle_timer_if_idle(inner).await;
    }
}

async fn handle_worker_eof(inner: &Arc<AsrWorkerInner>, pid: u32) {
    let mut guard = inner.state.lock().await;
    if guard.worker.as_ref().map(|w| w.pid) != Some(pid) {
        return;
    }
    let exit_desc = if let Some(worker) = guard.worker.as_mut() {
        match worker.child.try_wait() {
            Ok(Some(status)) => format!("ASR worker exited unexpectedly ({status})"),
            _ => "ASR worker stdout closed unexpectedly".to_string(),
        }
    } else {
        "ASR worker closed".to_string()
    };
    cleanup_dead_worker_locked(&mut guard, Some(exit_desc), false);
}

fn finish_active_stream_locked(guard: &mut AsrState, message: &str) {
    if let Some(tx) = guard.active_event_tx.take() {
        let _ = tx.try_send(ASREvent::Error {
            message: message.to_string(),
        });
    }
    guard.active_utterance_id = None;
}

fn cleanup_dead_worker_locked(guard: &mut AsrState, err_message: Option<String>, expected: bool) {
    if let Some(mut worker) = guard.worker.take() {
        if let Some(t) = worker.reader_task.take() {
            t.abort();
        }
        if let Some(t) = worker.stderr_task.take() {
            t.abort();
        }
        let _ = worker.child.start_kill();
    }
    guard.is_starting = false;

    if !expected {
        let msg = err_message.unwrap_or_else(|| "ASR worker terminated unexpectedly".to_string());
        guard.last_error = Some(msg.clone());
        for waiter in guard.warmup_waiters.drain(..) {
            let _ = waiter.send(Err(WrenKeyError::Asr(msg.clone())));
        }
        if guard.active_utterance_id.is_some() {
            finish_active_stream_locked(guard, &msg);
        }
    } else {
        guard.last_error = None;
    }
}

async fn cancel_idle_timer(inner: &Arc<AsrWorkerInner>) {
    let mut guard = inner.state.lock().await;
    if let Some(task) = guard.idle_task.take() {
        task.abort();
    }
}

async fn schedule_idle_timer_if_idle(inner: &Arc<AsrWorkerInner>) {
    if inner.idle_unload.is_zero() {
        return;
    }
    let mut guard = inner.state.lock().await;
    if let Some(task) = guard.idle_task.take() {
        task.abort();
    }
    if guard.worker.is_none() || guard.active_utterance_id.is_some() {
        return;
    }
    let expected_gen = guard.generation;
    let delay = inner.idle_unload;
    let weak: Weak<AsrWorkerInner> = Arc::downgrade(inner);
    guard.idle_task = Some(tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        let Some(inner) = weak.upgrade() else {
            return;
        };
        terminate_worker_gracefully(&inner, "idle_timeout", Some(expected_gen)).await;
    }));
}

async fn terminate_worker_gracefully(
    inner: &Arc<AsrWorkerInner>,
    reason: &str,
    expected_generation: Option<u64>,
) {
    let detached = {
        let mut guard = inner.state.lock().await;
        if let Some(exp) = expected_generation {
            if guard.generation != exp || guard.active_utterance_id.is_some() {
                return;
            }
        }
        guard.generation = guard.generation.wrapping_add(1);
        if let Some(task) = guard.idle_task.take() {
            // Avoid aborting our own task when invoked from the idle timer itself.
            if expected_generation.is_none() {
                task.abort();
            }
        }
        for waiter in guard.warmup_waiters.drain(..) {
            let _ = waiter.send(Err(WrenKeyError::Asr("ASR worker unloaded".to_string())));
        }
        guard.active_event_tx = None;
        guard.active_utterance_id = None;
        guard.is_starting = false;
        guard.last_error = None;
        guard.worker.take()
    };

    let Some(mut worker) = detached else {
        return;
    };

    let pid = worker.pid;
    info!(pid, reason, "unloading wrenkey-asr-worker");

    if let Some(mut stdin) = worker.stdin.take() {
        if let Ok(line) = ASRWorkerCommand::shutdown().encode_ndjson_line() {
            let _ = stdin.write_all(line.as_bytes()).await;
            let _ = stdin.flush().await;
        }
        drop(stdin);
    }

    if let Some(t) = worker.reader_task.take() {
        t.abort();
    }
    if let Some(t) = worker.stderr_task.take() {
        t.abort();
    }

    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if matches!(worker.child.try_wait(), Ok(Some(_))) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    #[cfg(unix)]
    if pid > 0 {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let term_deadline = Instant::now() + Duration::from_millis(300);
        while Instant::now() < term_deadline {
            if matches!(worker.child.try_wait(), Ok(Some(_))) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    let _ = worker.child.kill().await;
    let _ = worker.child.wait().await;
}

fn resolve_utterance_language(config: &WrenKeyConfig, requested: &str) -> String {
    let trimmed = requested.trim();
    if trimmed.is_empty() || (trimmed.eq_ignore_ascii_case("auto") && config.code_switch_lock) {
        config.effective_asr_language()
    } else {
        trimmed.to_string()
    }
}

fn sanitize_vocabulary(terms: &[String], limit: usize) -> Vec<String> {
    if limit == 0 {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(terms.len().min(limit));
    for raw in terms {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
            if out.len() >= limit {
                break;
            }
        }
    }
    out
}

fn candidate_worker_paths(config: &WrenKeyConfig, explicit_path: Option<&Path>) -> Vec<PathBuf> {
    #[cfg(windows)]
    let exe_name = "wrenkey-asr-worker.exe";
    #[cfg(not(windows))]
    let exe_name = "wrenkey-asr-worker";

    let mut raw = Vec::new();
    if let Some(p) = explicit_path {
        raw.push(p.to_path_buf());
    }
    if let Some(env_path) = std::env::var_os("WRENKEY_ASR_WORKER_PATH") {
        if !env_path.is_empty() {
            raw.push(PathBuf::from(env_path));
        }
    }
    if let Some(cfg_path) = &config.asr_worker_path {
        raw.push(cfg_path.clone());
    }

    if let Ok(curr_exe) = std::env::current_exe() {
        if let Some(dir) = curr_exe.parent() {
            raw.push(dir.join(exe_name));
            if let Some(parent) = dir.parent() {
                raw.push(parent.join(exe_name));
            }
        }
    }

    if let Ok(cwd) = std::env::current_dir() {
        raw.push(cwd.join(exe_name));
        raw.push(cwd.join("target/debug").join(exe_name));
        raw.push(cwd.join("target/release").join(exe_name));
    }

    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            raw.push(dir.join(exe_name));
        }
    }

    let mut seen = HashSet::new();
    raw.into_iter().filter(|p| seen.insert(p.clone())).collect()
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        (meta.permissions().mode() & 0o111) != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
