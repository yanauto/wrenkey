use std::collections::HashMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use directories::BaseDirs;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use uuid::Uuid;

use crate::config::{HardwareTier, RefinerBackendPreference, WrenKeyConfig};
use crate::memory::{detect_hardware_profile, process_memory};
use crate::models::{
    CorrectionHint, RefinerInput, RefinerResult, Result, WorkerRuntimeState, WrenKeyError,
};
use crate::phonetics::is_cjk;
use crate::traits::TextRefiner;

const PROXY_ENV_VARS: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
];

/// Pluggable local LLM completion backend used by `SpokenTextRefiner`.
#[async_trait]
pub trait RefinerLLMBackend: Send + Sync {
    fn backend_name(&self) -> &str;
    fn is_available(&self) -> bool;
    async fn complete(
        &self,
        system_prompt: &str,
        user_message: &str,
        max_tokens: usize,
    ) -> Result<String>;
    async fn warmup(&self) -> Result<()>;
    async fn unload(&self);
    async fn runtime_state(&self) -> WorkerRuntimeState;
}

// ---------------------------------------------------------------------------
// Zero-dependency Rule-Only Fallback Refiner
// ---------------------------------------------------------------------------

pub struct RuleOnlyFallbackRefiner;

impl RuleOnlyFallbackRefiner {
    const LEADING_CHINESE_FILLERS: &'static [&'static str] = &[
        "嗯那个就是说",
        "呃那个就是说",
        "嗯那个",
        "呃那个",
        "啊那个",
        "就是说",
        "然后呢",
        "嗯，",
        "啊，",
        "呃，",
        "嗯,",
        "啊,",
        "呃,",
        "嗯",
        "呃",
    ];

    const LEADING_ENGLISH_FILLERS: &'static [&'static str] = &[
        "uh, ", "um, ", "er, ", "Uh, ", "Um, ", "Er, ", "uh ", "um ", "er ", "Uh ", "Um ", "Er ",
    ];

    pub fn refine(text: &str, hints: &[CorrectionHint]) -> (String, Vec<i64>) {
        let mut current = text.trim().to_string();
        if current.is_empty() {
            return (String::new(), Vec::new());
        }

        // Preserve standalone 1-2 char interjections ("嗯。", "啊？", "ok", "好啊", "行吧") verbatim.
        if core_char_count(&current) > 2 {
            let mut stripped = true;
            while stripped {
                stripped = false;
                for &filler in Self::LEADING_CHINESE_FILLERS {
                    let Some(raw_remainder) = current.strip_prefix(filler) else {
                        continue;
                    };
                    if let Some(first_ch) = raw_remainder.chars().next() {
                        if is_sentence_boundary_punct(first_ch) {
                            continue;
                        }
                    }
                    let candidate = raw_remainder.trim_start_matches(['，', ',', '、', ' ']);
                    if core_char_count(candidate) < 2 {
                        continue;
                    }
                    current = candidate.to_string();
                    stripped = true;
                    break;
                }
            }

            let mut stripped_en = true;
            while stripped_en {
                stripped_en = false;
                for &en_filler in Self::LEADING_ENGLISH_FILLERS {
                    if let Some(candidate) = current.strip_prefix(en_filler) {
                        if core_char_count(candidate) >= 2 {
                            current = candidate.trim_start().to_string();
                            stripped_en = true;
                            break;
                        }
                    }
                }
            }
        }

        while current.contains("  ") {
            current = current.replace("  ", " ");
        }

        let mut applied_ids = Vec::new();
        for hint in hints {
            if hint.confidence >= 0.85
                && !hint.wrong_surface.is_empty()
                && current.contains(&hint.wrong_surface)
            {
                current = current.replace(&hint.wrong_surface, &hint.correct_surface);
                applied_ids.push(hint.pair_id);
            }
        }

        (current.trim().to_string(), applied_ids)
    }
}

#[derive(Debug, Default, Clone)]
pub struct RuleOnlyRefiner;

impl RuleOnlyRefiner {
    pub fn new() -> Self {
        Self
    }
}

#[async_trait]
impl TextRefiner for RuleOnlyRefiner {
    async fn refine(&self, input: RefinerInput) -> RefinerResult {
        let start = Instant::now();
        let working = if input.prematched_text.is_empty() {
            input.raw_text.trim()
        } else {
            input.prematched_text.trim()
        };
        let (final_text, applied_hint_ids) = RuleOnlyFallbackRefiner::refine(working, &input.hints);
        RefinerResult {
            final_text: if final_text.is_empty() {
                working.to_string()
            } else {
                final_text
            },
            applied_hint_ids,
            latency_ms: start.elapsed().as_millis() as u64,
            used_llm: false,
            backend_name: "rule_only".to_string(),
            fallback_reason: None,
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

// ---------------------------------------------------------------------------
// Local-Only Raw HTTP/1.1 Client (AF_UNIX on Unix, 127.0.0.1 loopback fallback)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalHttpTransport {
    #[cfg(unix)]
    UnixSocket(PathBuf),
    /// Strictly pinned to `127.0.0.1:<port>`; never dials external addresses.
    LoopbackTcp(u16),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalHttpResponse {
    pub status_code: u16,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

pub fn pick_ephemeral_loopback_port() -> Result<u16> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
    Ok(listener.local_addr()?.port())
}

pub async fn local_http_request(
    transport: &LocalHttpTransport,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    content_type: Option<&str>,
    timeout: Duration,
) -> Result<LocalHttpResponse> {
    let fut = async {
        match transport {
            #[cfg(unix)]
            LocalHttpTransport::UnixSocket(sock_path) => {
                let mut stream = UnixStream::connect(sock_path).await.map_err(|e| {
                    WrenKeyError::Refiner(format!(
                        "AF_UNIX connect({}) failed: {e}",
                        sock_path.display()
                    ))
                })?;
                exchange_http(&mut stream, method, path, body, content_type).await
            }
            LocalHttpTransport::LoopbackTcp(port) => {
                let addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, *port);
                let mut stream = TcpStream::connect(addr).await.map_err(|e| {
                    WrenKeyError::Refiner(format!("loopback connect({addr}) failed: {e}"))
                })?;
                exchange_http(&mut stream, method, path, body, content_type).await
            }
        }
    };

    tokio::time::timeout(timeout, fut).await.map_err(|_| {
        WrenKeyError::Refiner(format!(
            "local HTTP request {method} {path} timed out after {}ms",
            timeout.as_millis()
        ))
    })?
}

async fn exchange_http<S>(
    stream: &mut S,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    content_type: Option<&str>,
) -> Result<LocalHttpResponse>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut header =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if let Some(payload) = body {
        if let Some(ct) = content_type {
            header.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        header.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    } else {
        header.push_str("Content-Length: 0\r\n");
    }
    header.push_str("\r\n");

    stream.write_all(header.as_bytes()).await?;
    if let Some(payload) = body {
        stream.write_all(payload).await?;
    }
    stream.flush().await?;

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<LocalHttpResponse> {
    let sep = b"\r\n\r\n";
    let header_end = raw
        .windows(sep.len())
        .position(|w| w == sep)
        .ok_or_else(|| {
            WrenKeyError::Refiner("malformed local HTTP response: missing CRLFCRLF".to_string())
        })?;

    let header_str = std::str::from_utf8(&raw[..header_end]).map_err(|_| {
        WrenKeyError::Refiner("malformed local HTTP response: non-UTF8 headers".to_string())
    })?;
    let mut body = raw[header_end + sep.len()..].to_vec();

    let mut lines = header_str.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        WrenKeyError::Refiner("malformed local HTTP response: empty status line".to_string())
    })?;
    let mut parts = status_line.split_whitespace();
    let _proto = parts.next();
    let status_code: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| WrenKeyError::Refiner(format!("invalid HTTP status line: {status_line}")))?;

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    if headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"))
    {
        body = decode_chunked_body(&body)?;
    }

    Ok(LocalHttpResponse {
        status_code,
        headers,
        body,
    })
}

fn decode_chunked_body(data: &[u8]) -> Result<Vec<u8>> {
    let crlf = b"\r\n";
    let mut out = Vec::new();
    let mut cursor = 0usize;

    while cursor < data.len() {
        let Some(rel_end) = data[cursor..].windows(2).position(|w| w == crlf) else {
            break;
        };
        let line_end = cursor + rel_end;
        let size_line = std::str::from_utf8(&data[cursor..line_end]).unwrap_or("");
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| WrenKeyError::Refiner(format!("invalid HTTP chunk size: {size_line}")))?;
        cursor = line_end + 2;
        if chunk_size == 0 {
            break;
        }
        if cursor + chunk_size > data.len() {
            return Err(WrenKeyError::Refiner(
                "truncated HTTP chunk body".to_string(),
            ));
        }
        out.extend_from_slice(&data[cursor..cursor + chunk_size]);
        cursor += chunk_size;
        if cursor + 2 <= data.len() && &data[cursor..cursor + 2] == crlf {
            cursor += 2;
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Local `llama-server` Backend (AF_UNIX on Unix, 127.0.0.1 loopback on Windows)
// ---------------------------------------------------------------------------

struct LlamaServerState {
    child: Option<Child>,
    pid: Option<u32>,
    transport: Option<LocalHttpTransport>,
    runtime_state: WorkerRuntimeState,
    generation: u64,
    idle_task: Option<JoinHandle<()>>,
}

struct LlamaServerInner {
    model_path: Option<PathBuf>,
    llama_server_path: Option<PathBuf>,
    #[cfg(unix)]
    socket_path: PathBuf,
    idle_unload: Duration,
    state: Mutex<LlamaServerState>,
}

impl Drop for LlamaServerInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.try_lock() {
            if let Some(task) = guard.idle_task.take() {
                task.abort();
            }
            if let Some(mut child) = guard.child.take() {
                let _ = child.start_kill();
            }
        }
        #[cfg(unix)]
        {
            let _ = fs::remove_file(&self.socket_path);
        }
    }
}

/// Manages an ephemeral local `llama-server` child process with `--offline`, `--reasoning off`,
/// zero TCP ports on Unix (`AF_UNIX` `0600`), and idle auto-unload back to 0.0 MB resident.
#[derive(Clone)]
pub struct LlamaServerBackend {
    inner: Arc<LlamaServerInner>,
}

impl std::fmt::Debug for LlamaServerBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlamaServerBackend")
            .field("model_path", &self.inner.model_path)
            .field("llama_server_path", &self.inner.llama_server_path)
            .field("idle_unload", &self.inner.idle_unload)
            .finish()
    }
}

impl LlamaServerBackend {
    pub fn new(config: &WrenKeyConfig) -> Self {
        let base_dir = WrenKeyConfig::default_data_dir();
        Self::new_in(config, &base_dir)
    }

    pub fn new_in(config: &WrenKeyConfig, base_dir: &Path) -> Self {
        let socket_path = resolve_unix_socket_path(&WrenKeyConfig::llm_socket_path_in(base_dir));
        Self::with_overrides(
            config.llm_model_path.clone(),
            config.llama_server_path.clone(),
            Some(socket_path),
            Duration::from_secs(config.llm_idle_unload_secs),
        )
    }

    pub fn with_overrides(
        model_path: Option<PathBuf>,
        llama_server_path: Option<PathBuf>,
        socket_path: Option<PathBuf>,
        idle_unload: Duration,
    ) -> Self {
        #[cfg(unix)]
        let resolved_socket = {
            let requested = socket_path.unwrap_or_else(|| {
                let short_id = &Uuid::new_v4().simple().to_string()[..8];
                std::env::temp_dir().join(format!("wk-llm-{short_id}.sock"))
            });
            resolve_unix_socket_path(&requested)
        };
        #[cfg(not(unix))]
        let _ = socket_path;

        Self {
            inner: Arc::new(LlamaServerInner {
                model_path,
                llama_server_path,
                #[cfg(unix)]
                socket_path: resolved_socket,
                idle_unload,
                state: Mutex::new(LlamaServerState {
                    child: None,
                    pid: None,
                    transport: None,
                    runtime_state: WorkerRuntimeState::Unloaded,
                    generation: 0,
                    idle_task: None,
                }),
            }),
        }
    }

    pub fn model_path(&self) -> Option<&Path> {
        self.inner.model_path.as_deref()
    }

    pub fn llama_server_path(&self) -> Option<&Path> {
        self.inner.llama_server_path.as_deref()
    }

    #[cfg(unix)]
    pub fn socket_path(&self) -> &Path {
        &self.inner.socket_path
    }

    async fn ensure_running(&self) -> Result<LocalHttpTransport> {
        let mut guard = self.inner.state.lock().await;
        guard.generation = guard.generation.wrapping_add(1);
        if let Some(task) = guard.idle_task.take() {
            task.abort();
        }

        if let Some(child) = guard.child.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                if let Some(transport) = guard.transport.clone() {
                    return Ok(transport);
                }
            } else {
                guard.child = None;
                guard.pid = None;
                guard.transport = None;
                #[cfg(unix)]
                let _ = fs::remove_file(&self.inner.socket_path);
            }
        }

        let (Some(model_path), Some(server_path)) =
            (&self.inner.model_path, &self.inner.llama_server_path)
        else {
            guard.runtime_state = WorkerRuntimeState::Error {
                message: "llama-server or GGUF model missing".to_string(),
            };
            return Err(WrenKeyError::Refiner(
                "llama-server binary or GGUF model path is not configured".to_string(),
            ));
        };

        if !self.is_available() {
            guard.runtime_state = WorkerRuntimeState::Error {
                message: "llama-server or GGUF model unavailable on disk".to_string(),
            };
            return Err(WrenKeyError::Refiner(format!(
                "llama-server ({}) or model ({}) unavailable",
                server_path.display(),
                model_path.display()
            )));
        }

        guard.runtime_state = WorkerRuntimeState::Starting;

        let mut cmd = Command::new(server_path);
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        for key in PROXY_ENV_VARS {
            cmd.env_remove(key);
        }
        cmd.env("LLAMA_ARG_OFFLINE", "1");

        #[cfg(unix)]
        let transport = {
            if let Some(parent) = self.inner.socket_path.parent() {
                if !parent.as_os_str().is_empty() && !parent.exists() {
                    fs::create_dir_all(parent)?;
                    set_unix_mode(parent, 0o700)?;
                }
            }
            let _ = fs::remove_file(&self.inner.socket_path);
            cmd.args([
                "-m",
                &model_path.to_string_lossy(),
                "--host",
                &self.inner.socket_path.to_string_lossy(),
                "--offline",
                "--no-webui",
                "-c",
                "1024",
                "-np",
                "1",
                "-ngl",
                "99",
                "--reasoning",
                "off",
                "--reasoning-budget",
                "0",
                "--temp",
                "0.0",
            ]);
            LocalHttpTransport::UnixSocket(self.inner.socket_path.clone())
        };

        #[cfg(windows)]
        let transport = {
            let port = pick_ephemeral_loopback_port()?;
            cmd.args([
                "-m",
                &model_path.to_string_lossy(),
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--offline",
                "--no-webui",
                "-c",
                "1024",
                "-np",
                "1",
                "-ngl",
                "99",
                "--reasoning",
                "off",
                "--reasoning-budget",
                "0",
                "--temp",
                "0.0",
            ]);
            LocalHttpTransport::LoopbackTcp(port)
        };

        let mut child = cmd.spawn().map_err(|e| {
            guard.runtime_state = WorkerRuntimeState::Error {
                message: format!("failed to spawn llama-server: {e}"),
            };
            WrenKeyError::Refiner(format!("failed to spawn llama-server: {e}"))
        })?;
        let pid = child.id().unwrap_or(0);

        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                #[cfg(unix)]
                let _ = fs::remove_file(&self.inner.socket_path);
                let msg = format!("llama-server exited early with status {status}");
                guard.runtime_state = WorkerRuntimeState::Error {
                    message: msg.clone(),
                };
                return Err(WrenKeyError::Refiner(msg));
            }

            #[cfg(unix)]
            if self.inner.socket_path.exists() {
                let _ = set_unix_mode(&self.inner.socket_path, 0o600);
            }

            if let Ok(resp) = local_http_request(
                &transport,
                "GET",
                "/health",
                None,
                None,
                Duration::from_secs(1),
            )
            .await
            {
                if resp.status_code == 200 {
                    if let Ok(val) = serde_json::from_slice::<Value>(&resp.body) {
                        if val.get("status").and_then(Value::as_str) == Some("ok") {
                            let mem = process_memory(pid).map(|m| m.phys_footprint_bytes);
                            guard.child = Some(child);
                            guard.pid = Some(pid);
                            guard.transport = Some(transport.clone());
                            guard.runtime_state = WorkerRuntimeState::Ready {
                                pid,
                                memory_bytes: mem,
                            };
                            return Ok(transport);
                        }
                    }
                }
            }

            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        terminate_child(&mut child, pid).await;
        #[cfg(unix)]
        let _ = fs::remove_file(&self.inner.socket_path);
        guard.runtime_state = WorkerRuntimeState::Error {
            message: "llama-server health timeout".to_string(),
        };
        Err(WrenKeyError::Refiner(
            "llama-server did not become healthy within 30s".to_string(),
        ))
    }

    async fn schedule_idle_unload(&self) {
        if self.inner.idle_unload.is_zero() {
            return;
        }
        let mut guard = self.inner.state.lock().await;
        if let Some(task) = guard.idle_task.take() {
            task.abort();
        }
        if guard.child.is_none() {
            return;
        }
        let expected_gen = guard.generation;
        let delay = self.inner.idle_unload;
        let weak: Weak<LlamaServerInner> = Arc::downgrade(&self.inner);
        guard.idle_task = Some(tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(inner) = weak.upgrade() else {
                return;
            };
            unload_llama_inner(&inner, Some(expected_gen)).await;
        }));
    }
}

async fn unload_llama_inner(inner: &LlamaServerInner, expected_generation: Option<u64>) {
    let mut guard = inner.state.lock().await;
    if let Some(exp) = expected_generation {
        if guard.generation != exp {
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
    let pid = guard.pid.take().unwrap_or(0);
    if let Some(mut child) = guard.child.take() {
        terminate_child(&mut child, pid).await;
    }
    guard.transport = None;
    #[cfg(unix)]
    let _ = fs::remove_file(&inner.socket_path);
    guard.runtime_state = WorkerRuntimeState::Unloaded;
}

#[async_trait]
impl RefinerLLMBackend for LlamaServerBackend {
    fn backend_name(&self) -> &str {
        #[cfg(unix)]
        {
            "llama_server_unix"
        }
        #[cfg(not(unix))]
        {
            "llama_server_loopback"
        }
    }

    fn is_available(&self) -> bool {
        let (Some(model), Some(server)) = (&self.inner.model_path, &self.inner.llama_server_path)
        else {
            return false;
        };
        is_readable_file(model) && is_executable_file(server)
    }

    async fn complete(
        &self,
        system_prompt: &str,
        user_message: &str,
        max_tokens: usize,
    ) -> Result<String> {
        let transport = self.ensure_running().await?;

        let payload = json!({
            "model": "local-refiner",
            "temperature": 0.0,
            "max_tokens": max_tokens,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_message }
            ]
        });
        let body = serde_json::to_vec(&payload)?;
        let resp = local_http_request(
            &transport,
            "POST",
            "/v1/chat/completions",
            Some(&body),
            Some("application/json"),
            Duration::from_secs(45),
        )
        .await;

        self.schedule_idle_unload().await;

        let resp = resp?;
        if resp.status_code != 200 {
            let snippet = String::from_utf8_lossy(&resp.body);
            return Err(WrenKeyError::Refiner(format!(
                "llama-server returned HTTP {}: {}",
                resp.status_code,
                snippet.chars().take(240).collect::<String>()
            )));
        }

        let root: Value = serde_json::from_slice(&resp.body)?;
        let content = root
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|choice| choice.get("message"))
            .and_then(|msg| msg.get("content"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                WrenKeyError::Refiner(
                    "invalid llama-server response JSON: missing choices[0].message.content"
                        .to_string(),
                )
            })?;
        Ok(content.to_string())
    }

    async fn warmup(&self) -> Result<()> {
        let _ = self.ensure_running().await?;
        self.schedule_idle_unload().await;
        Ok(())
    }

    async fn unload(&self) {
        unload_llama_inner(&self.inner, None).await;
    }

    async fn runtime_state(&self) -> WorkerRuntimeState {
        let mut guard = self.inner.state.lock().await;
        if let Some(child) = guard.child.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                let pid = guard.pid.unwrap_or(0);
                let mem = process_memory(pid).map(|m| m.phys_footprint_bytes);
                guard.runtime_state = WorkerRuntimeState::Ready {
                    pid,
                    memory_bytes: mem,
                };
                return guard.runtime_state.clone();
            }
            guard.child = None;
            guard.pid = None;
            guard.transport = None;
            #[cfg(unix)]
            let _ = fs::remove_file(&self.inner.socket_path);
            guard.runtime_state = WorkerRuntimeState::Unloaded;
        }
        guard.runtime_state.clone()
    }
}

// ---------------------------------------------------------------------------
// Optional Ephemeral Local Ollama Loopback Fallback Backend
// ---------------------------------------------------------------------------

struct OllamaState {
    child: Option<Child>,
    pid: Option<u32>,
    port: Option<u16>,
    runtime_state: WorkerRuntimeState,
    generation: u64,
    idle_task: Option<JoinHandle<()>>,
}

struct OllamaInner {
    ollama_path: Option<PathBuf>,
    model_name: String,
    idle_unload: Duration,
    state: Mutex<OllamaState>,
}

impl Drop for OllamaInner {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.state.try_lock() {
            if let Some(task) = guard.idle_task.take() {
                task.abort();
            }
            if let Some(mut child) = guard.child.take() {
                let _ = child.start_kill();
            }
        }
    }
}

#[derive(Clone)]
pub struct OllamaLoopbackBackend {
    inner: Arc<OllamaInner>,
}

impl std::fmt::Debug for OllamaLoopbackBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OllamaLoopbackBackend")
            .field("ollama_path", &self.inner.ollama_path)
            .field("model_name", &self.inner.model_name)
            .finish()
    }
}

impl OllamaLoopbackBackend {
    pub fn new(config: &WrenKeyConfig) -> Self {
        Self {
            inner: Arc::new(OllamaInner {
                ollama_path: config.ollama_path.clone(),
                model_name: config.ollama_model_name.clone(),
                idle_unload: Duration::from_secs(config.llm_idle_unload_secs),
                state: Mutex::new(OllamaState {
                    child: None,
                    pid: None,
                    port: None,
                    runtime_state: WorkerRuntimeState::Unloaded,
                    generation: 0,
                    idle_task: None,
                }),
            }),
        }
    }

    async fn ensure_running(&self) -> Result<u16> {
        let mut guard = self.inner.state.lock().await;
        guard.generation = guard.generation.wrapping_add(1);
        if let Some(task) = guard.idle_task.take() {
            task.abort();
        }

        if let Some(child) = guard.child.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                if let Some(port) = guard.port {
                    return Ok(port);
                }
            } else {
                guard.child = None;
                guard.pid = None;
                guard.port = None;
            }
        }

        let Some(ollama_path) = &self.inner.ollama_path else {
            return Err(WrenKeyError::Refiner(
                "ollama binary not configured".to_string(),
            ));
        };
        if !self.is_available() {
            return Err(WrenKeyError::Refiner(format!(
                "local ollama binary or manifest for {} unavailable",
                self.inner.model_name
            )));
        }

        guard.runtime_state = WorkerRuntimeState::Starting;
        let port = pick_ephemeral_loopback_port()?;

        let mut cmd = Command::new(ollama_path);
        cmd.arg("serve")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for key in PROXY_ENV_VARS {
            cmd.env_remove(key);
        }
        cmd.env("OLLAMA_HOST", format!("127.0.0.1:{port}"))
            .env("OLLAMA_NO_CLOUD", "1")
            .env("OLLAMA_NUM_PARALLEL", "1")
            .env("OLLAMA_CONTEXT_LENGTH", "1024")
            .env("OLLAMA_FLASH_ATTENTION", "1");

        let mut child = cmd.spawn().map_err(|e| {
            guard.runtime_state = WorkerRuntimeState::Error {
                message: format!("failed to spawn ollama serve: {e}"),
            };
            WrenKeyError::Refiner(format!("failed to spawn ollama serve: {e}"))
        })?;
        let pid = child.id().unwrap_or(0);

        let transport = LocalHttpTransport::LoopbackTcp(port);
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Ok(Some(status)) = child.try_wait() {
                let msg = format!("ollama serve exited early with status {status}");
                guard.runtime_state = WorkerRuntimeState::Error {
                    message: msg.clone(),
                };
                return Err(WrenKeyError::Refiner(msg));
            }
            if let Ok(resp) = local_http_request(
                &transport,
                "GET",
                "/api/tags",
                None,
                None,
                Duration::from_secs(1),
            )
            .await
            {
                if resp.status_code == 200 {
                    let mem = process_memory(pid).map(|m| m.phys_footprint_bytes);
                    guard.child = Some(child);
                    guard.pid = Some(pid);
                    guard.port = Some(port);
                    guard.runtime_state = WorkerRuntimeState::Ready {
                        pid,
                        memory_bytes: mem,
                    };
                    return Ok(port);
                }
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        terminate_child(&mut child, pid).await;
        guard.runtime_state = WorkerRuntimeState::Error {
            message: "ollama serve startup timeout".to_string(),
        };
        Err(WrenKeyError::Refiner(
            "ollama serve did not respond within 15s".to_string(),
        ))
    }

    async fn schedule_idle_unload(&self) {
        if self.inner.idle_unload.is_zero() {
            return;
        }
        let mut guard = self.inner.state.lock().await;
        if let Some(task) = guard.idle_task.take() {
            task.abort();
        }
        if guard.child.is_none() {
            return;
        }
        let expected_gen = guard.generation;
        let delay = self.inner.idle_unload;
        let weak: Weak<OllamaInner> = Arc::downgrade(&self.inner);
        guard.idle_task = Some(tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if let Some(inner) = weak.upgrade() {
                unload_ollama_inner(&inner, Some(expected_gen)).await;
            }
        }));
    }
}

async fn unload_ollama_inner(inner: &OllamaInner, expected_generation: Option<u64>) {
    let mut guard = inner.state.lock().await;
    if let Some(exp) = expected_generation {
        if guard.generation != exp {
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
    if let Some(port) = guard.port.take() {
        let payload = json!({ "model": inner.model_name, "keep_alive": 0 });
        if let Ok(bytes) = serde_json::to_vec(&payload) {
            let _ = local_http_request(
                &LocalHttpTransport::LoopbackTcp(port),
                "POST",
                "/api/generate",
                Some(&bytes),
                Some("application/json"),
                Duration::from_secs(2),
            )
            .await;
        }
    }
    let pid = guard.pid.take().unwrap_or(0);
    if let Some(mut child) = guard.child.take() {
        terminate_child(&mut child, pid).await;
    }
    guard.runtime_state = WorkerRuntimeState::Unloaded;
}

#[async_trait]
impl RefinerLLMBackend for OllamaLoopbackBackend {
    fn backend_name(&self) -> &str {
        "ollama_loopback"
    }

    fn is_available(&self) -> bool {
        let Some(ollama_path) = &self.inner.ollama_path else {
            return false;
        };
        if !is_executable_file(ollama_path) {
            return false;
        }
        let Some(base) = BaseDirs::new() else {
            return false;
        };
        let (repo, tag) = self
            .inner
            .model_name
            .split_once(':')
            .unwrap_or((&self.inner.model_name, "latest"));
        let manifest = base
            .home_dir()
            .join(".ollama/models/manifests/registry.ollama.ai/library")
            .join(repo)
            .join(tag);
        is_readable_file(&manifest)
    }

    async fn complete(
        &self,
        system_prompt: &str,
        user_message: &str,
        max_tokens: usize,
    ) -> Result<String> {
        let port = self.ensure_running().await?;
        let payload = json!({
            "model": self.inner.model_name,
            "stream": false,
            "think": false,
            "keep_alive": "2m",
            "options": {
                "temperature": 0.0,
                "presence_penalty": 0.0,
                "num_ctx": 1024,
                "num_predict": max_tokens,
            },
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_message }
            ]
        });
        let body = serde_json::to_vec(&payload)?;
        let resp = local_http_request(
            &LocalHttpTransport::LoopbackTcp(port),
            "POST",
            "/api/chat",
            Some(&body),
            Some("application/json"),
            Duration::from_secs(60),
        )
        .await;

        self.schedule_idle_unload().await;

        let resp = resp?;
        if resp.status_code != 200 {
            let snippet = String::from_utf8_lossy(&resp.body);
            return Err(WrenKeyError::Refiner(format!(
                "ollama returned HTTP {}: {}",
                resp.status_code,
                snippet.chars().take(240).collect::<String>()
            )));
        }

        let root: Value = serde_json::from_slice(&resp.body)?;
        let content = root
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                WrenKeyError::Refiner(
                    "invalid ollama response JSON: missing message.content".to_string(),
                )
            })?;
        Ok(content.to_string())
    }

    async fn warmup(&self) -> Result<()> {
        let _ = self.ensure_running().await?;
        self.schedule_idle_unload().await;
        Ok(())
    }

    async fn unload(&self) {
        unload_ollama_inner(&self.inner, None).await;
    }

    async fn runtime_state(&self) -> WorkerRuntimeState {
        let mut guard = self.inner.state.lock().await;
        if let Some(child) = guard.child.as_mut() {
            if matches!(child.try_wait(), Ok(None)) {
                let pid = guard.pid.unwrap_or(0);
                let mem = process_memory(pid).map(|m| m.phys_footprint_bytes);
                guard.runtime_state = WorkerRuntimeState::Ready {
                    pid,
                    memory_bytes: mem,
                };
                return guard.runtime_state.clone();
            }
            guard.child = None;
            guard.pid = None;
            guard.port = None;
            guard.runtime_state = WorkerRuntimeState::Unloaded;
        }
        guard.runtime_state.clone()
    }
}

// ---------------------------------------------------------------------------
// 3-Stage Multilingual Spoken-Text Refiner
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct SpokenTextRefiner {
    config: WrenKeyConfig,
    effective_tier: HardwareTier,
    custom_backend: Option<Arc<dyn RefinerLLMBackend>>,
    llama_backend: LlamaServerBackend,
    ollama_backend: OllamaLoopbackBackend,
}

pub type HybridTextRefiner = SpokenTextRefiner;

impl std::fmt::Debug for SpokenTextRefiner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SpokenTextRefiner")
            .field("effective_tier", &self.effective_tier)
            .field("has_custom_backend", &self.custom_backend.is_some())
            .field("llama_backend", &self.llama_backend)
            .finish()
    }
}

impl SpokenTextRefiner {
    /// Kept 100% byte-for-byte static across utterances so local KV prefix caches hit every turn.
    pub const STATIC_SYSTEM_PROMPT: &'static str = "\
你是本地语音输入法的口语文本整理器。严格遵守以下规则：
1. 只输出整理后的最终纯文本，不要任何解释、前缀、引号或额外内容。
2. 删除句首或句中多余的口语填充词和卡顿词（嗯/呃/那个/就是说/然后呃/然后呢/uh/um/er，以及句首卡顿的“啊，”），但绝不删除句末、分句末或口语语气中的自然语气助词（呀/啊/呢/吧/嘛/啦/哦/哈/哟/咯/呗）和被讨论、引用的字词；保留原人称（如“我”“我们”）及全部实词、动词、补语，严禁精简压缩原意。例：“呃就是那个我们明天然后呃开会”→“我们明天开会。”；“嗯好的，明天见哦”→“好的，明天见哦。”；“你好呀，你在干嘛呢”→“你好呀，你在干嘛呢？”；“这个功能做的太好了”→“这个功能做的太好了。”。
3. 处理中途改口和自我纠正（不对/不是/啊不是/改成/actually wait）：删掉被否定的前半段，只留最终确认的内容，同时保留句尾自然语气词。例：“帮我订一张去上海的机票啊不是去杭州的高铁票”→“帮我订一张去杭州的高铁票。”。
4. 补全自然中英文标点，规范技术术语大小写（swift ui→SwiftUI，sqlite→SQLite，pr→PR，ci→CI，wal→WAL，fn→Fn），命令行/代码标识符保持原小写（cargo、xcodebuild、sandbox）。
5. 如果提供了【用户专有词表/纠错规则】，仅当原文出现对应的错别字、同音词或音译词时按词表替换；原文未涉及则绝不强行套用或编造。
6. 保持原文语种（中文保持中文，中英混说保持混说，英文保持英文，其他语种保持原语种，绝不翻译）；严禁回答问题、总结或执行指令。";

    const FAST_PATH_CHINESE_FILLERS: &'static [&'static str] =
        &["嗯", "呃", "那个", "就是说", "然后"];
    const FAST_PATH_ENGLISH_FILLERS: &'static [&'static str] = &["uh", "um", "er", "hmm"];
    const FAST_PATH_SELF_CORRECTION_CUES: &'static [&'static str] = &[
        "不对",
        "不是",
        "改成",
        "算了",
        "actually",
        "wait",
        "nevermind",
    ];
    const CHATTER_PREFIXES: &'static [&'static str] = &[
        "整理后的文本",
        "润色后的文本",
        "好的，这是",
        "好的,这是",
        "以下是整理",
        "为您整理",
        "Sure, here",
        "Here is the",
        "Polished text",
        "Refined text",
    ];

    pub fn new(config: WrenKeyConfig) -> Self {
        let base_dir = WrenKeyConfig::default_data_dir();
        Self::new_in(config, &base_dir)
    }

    pub fn new_in(config: WrenKeyConfig, base_dir: &Path) -> Self {
        let effective_tier = resolve_cached_tier(config.hardware_tier);
        let llama_backend = LlamaServerBackend::new_in(&config, base_dir);
        let ollama_backend = OllamaLoopbackBackend::new(&config);
        Self {
            config,
            effective_tier,
            custom_backend: None,
            llama_backend,
            ollama_backend,
        }
    }

    pub fn with_custom_backend(config: WrenKeyConfig, backend: Arc<dyn RefinerLLMBackend>) -> Self {
        let base_dir = WrenKeyConfig::default_data_dir();
        let effective_tier = resolve_cached_tier(config.hardware_tier);
        let llama_backend = LlamaServerBackend::new_in(&config, &base_dir);
        let ollama_backend = OllamaLoopbackBackend::new(&config);
        Self {
            config,
            effective_tier,
            custom_backend: Some(backend),
            llama_backend,
            ollama_backend,
        }
    }

    /// Ultra-short fast-path (<1ms): skips LLM when `hints` is empty and the utterance is either
    /// `<= 2` core chars (`"嗯。"`, `"啊？"`, `"ok"`, `"好啊"`, `"行吧"`) or a clean short phrase
    /// without hesitation fillers / self-correction cues (`<= 4` CJK chars like `"不错呀"`,
    /// `"真好啊"`, or `<= 2` clean Latin words like `"sounds good"`).
    pub fn should_skip_llm(text: &str, hints: &[CorrectionHint]) -> bool {
        if !hints.is_empty() {
            return false;
        }
        let trimmed = text.trim();
        let core_count = core_char_count(trimmed);
        if core_count <= 2 {
            return true;
        }

        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let lower = compact.to_lowercase();
        let ascii_words: Vec<String> = trimmed
            .to_lowercase()
            .split(|c: char| !c.is_ascii_alphabetic())
            .filter(|w| !w.is_empty())
            .map(ToOwned::to_owned)
            .collect();

        let has_filler_or_cue = compact.starts_with('啊')
            || Self::FAST_PATH_CHINESE_FILLERS
                .iter()
                .any(|f| lower.contains(f))
            || Self::FAST_PATH_ENGLISH_FILLERS
                .iter()
                .any(|f| ascii_words.iter().any(|w| w == f))
            || Self::FAST_PATH_SELF_CORRECTION_CUES
                .iter()
                .any(|c| lower.contains(c));

        if has_filler_or_cue {
            return false;
        }

        let has_cjk = trimmed.chars().any(is_cjk);
        if has_cjk {
            core_count <= 4
        } else {
            core_count <= 4 || (ascii_words.len() <= 2 && core_count <= 12)
        }
    }

    pub fn build_user_message(text: &str, hints: &[CorrectionHint]) -> String {
        if hints.is_empty() {
            return format!("原始识别文本：{text}");
        }
        let lines = hints
            .iter()
            .map(|h| format!("- {} -> {}", h.wrong_surface, h.correct_surface))
            .collect::<Vec<_>>()
            .join("\n");
        format!("【用户专有词表/纠错规则】\n{lines}\n\n原始识别文本：{text}")
    }

    pub fn sanitize_and_validate(
        raw_output: &str,
        input_text: &str,
    ) -> (Option<String>, Option<String>) {
        let mut text = strip_think_blocks(raw_output).trim().to_string();

        if text.chars().count() >= 2 && !input_text.starts_with('"') && !input_text.starts_with('“')
        {
            let stripped = text
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| text.strip_prefix('“').and_then(|s| s.strip_suffix('”')));
            if let Some(inner) = stripped {
                text = inner.trim().to_string();
            }
        }

        if text.is_empty() {
            return (None, Some("sanity_empty_output".to_string()));
        }

        let in_len = input_text.chars().count();
        let out_len = text.chars().count();
        let max_allowed = ((in_len as f64 * 2.2) as usize).max(in_len + 30);
        if out_len > max_allowed {
            return (
                None,
                Some(format!("sanity_length_runaway({out_len}>{max_allowed})")),
            );
        }

        for &prefix in Self::CHATTER_PREFIXES {
            if text.starts_with(prefix) {
                return (None, Some("sanity_assistant_chatter".to_string()));
            }
        }

        let in_cjk = input_text.chars().filter(|&c| is_cjk(c)).count();
        let out_cjk = text.chars().filter(|&c| is_cjk(c)).count();
        if in_cjk >= 4 && out_cjk == 0 {
            return (None, Some("sanity_language_drift_zh_to_en".to_string()));
        }
        if in_cjk == 0 && in_len >= 12 && out_cjk >= 4 {
            return (None, Some("sanity_language_drift_en_to_zh".to_string()));
        }

        (Some(text), None)
    }

    pub fn detect_applied_hints(
        input_text: &str,
        output_text: &str,
        hints: &[CorrectionHint],
    ) -> Vec<i64> {
        if hints.is_empty() {
            return Vec::new();
        }
        let in_lower = input_text.to_lowercase();
        let out_lower = output_text.to_lowercase();
        let mut applied = Vec::new();

        for hint in hints {
            let right_lower = hint.correct_surface.to_lowercase();
            let wrong_lower = hint.wrong_surface.to_lowercase();
            if right_lower.is_empty() {
                continue;
            }
            let right_appeared =
                out_lower.contains(&right_lower) && !in_lower.contains(&right_lower);
            let wrong_replaced = !wrong_lower.is_empty()
                && in_lower.contains(&wrong_lower)
                && !out_lower.contains(&wrong_lower)
                && out_lower.contains(&right_lower);
            if right_appeared || wrong_replaced {
                applied.push(hint.pair_id);
            }
        }
        applied
    }

    fn effective_backend_order(&self) -> Vec<RefinerBackendPreference> {
        if self.effective_tier == HardwareTier::Lite {
            return vec![RefinerBackendPreference::RuleOnly];
        }
        self.config.resolved_backend_order()
    }

    async fn run_with_backend(
        &self,
        backend: &dyn RefinerLLMBackend,
        working: &str,
        hints: &[CorrectionHint],
        user_message: &str,
        max_tokens: usize,
        start: Instant,
    ) -> RefinerResult {
        match backend
            .complete(Self::STATIC_SYSTEM_PROMPT, user_message, max_tokens)
            .await
        {
            Ok(raw_out) => {
                let (cleaned, reject_reason) = Self::sanitize_and_validate(&raw_out, working);
                let elapsed = start.elapsed().as_millis() as u64;
                if let Some(final_text) = cleaned {
                    let applied_hint_ids = Self::detect_applied_hints(working, &final_text, hints);
                    RefinerResult {
                        final_text,
                        applied_hint_ids,
                        latency_ms: elapsed,
                        used_llm: true,
                        backend_name: backend.backend_name().to_string(),
                        fallback_reason: None,
                    }
                } else {
                    let (fb_text, fb_ids) = RuleOnlyFallbackRefiner::refine(working, hints);
                    RefinerResult {
                        final_text: if fb_text.is_empty() {
                            working.to_string()
                        } else {
                            fb_text
                        },
                        applied_hint_ids: fb_ids,
                        latency_ms: elapsed,
                        used_llm: false,
                        backend_name: "rule_only".to_string(),
                        fallback_reason: reject_reason,
                    }
                }
            }
            Err(err) => {
                let (fb_text, fb_ids) = RuleOnlyFallbackRefiner::refine(working, hints);
                RefinerResult {
                    final_text: if fb_text.is_empty() {
                        working.to_string()
                    } else {
                        fb_text
                    },
                    applied_hint_ids: fb_ids,
                    latency_ms: start.elapsed().as_millis() as u64,
                    used_llm: false,
                    backend_name: "rule_only".to_string(),
                    fallback_reason: Some(format!("backend_error: {err}")),
                }
            }
        }
    }
}

#[async_trait]
impl TextRefiner for SpokenTextRefiner {
    async fn refine(&self, input: RefinerInput) -> RefinerResult {
        let start = Instant::now();
        let working = if input.prematched_text.is_empty() {
            input.raw_text.trim()
        } else {
            input.prematched_text.trim()
        };

        if working.is_empty() {
            return RefinerResult {
                final_text: String::new(),
                applied_hint_ids: Vec::new(),
                latency_ms: 0,
                used_llm: false,
                backend_name: "empty".to_string(),
                fallback_reason: None,
            };
        }

        let capped_hints: Vec<CorrectionHint> = input
            .hints
            .into_iter()
            .take(self.config.max_llm_hints)
            .collect();

        if Self::should_skip_llm(working, &capped_hints) {
            return RefinerResult {
                final_text: working.to_string(),
                applied_hint_ids: Vec::new(),
                latency_ms: start.elapsed().as_millis() as u64,
                used_llm: false,
                backend_name: "fast_path".to_string(),
                fallback_reason: None,
            };
        }

        let user_message = Self::build_user_message(working, &capped_hints);
        let max_tokens = (working.chars().count() * 2 + 48).clamp(64, 512);

        if let Some(custom) = &self.custom_backend {
            return self
                .run_with_backend(
                    custom.as_ref(),
                    working,
                    &capped_hints,
                    &user_message,
                    max_tokens,
                    start,
                )
                .await;
        }

        let mut last_error_reason: Option<String> = None;
        for pref in self.effective_backend_order() {
            match pref {
                RefinerBackendPreference::LlamaServer => {
                    if self.llama_backend.is_available() {
                        let res = self
                            .run_with_backend(
                                &self.llama_backend,
                                working,
                                &capped_hints,
                                &user_message,
                                max_tokens,
                                start,
                            )
                            .await;
                        if res.used_llm || !self.config.allow_refiner_fallback {
                            return res;
                        }
                        last_error_reason = res.fallback_reason;
                    }
                }
                RefinerBackendPreference::OllamaLoopback => {
                    if self.ollama_backend.is_available() {
                        let res = self
                            .run_with_backend(
                                &self.ollama_backend,
                                working,
                                &capped_hints,
                                &user_message,
                                max_tokens,
                                start,
                            )
                            .await;
                        if res.used_llm || !self.config.allow_refiner_fallback {
                            return res;
                        }
                        last_error_reason = res.fallback_reason;
                    }
                }
                RefinerBackendPreference::RuleOnly => {
                    let (fb_text, applied) =
                        RuleOnlyFallbackRefiner::refine(working, &capped_hints);
                    let default_reason = if !self.config.enable_llm_refiner
                        || self.effective_tier == HardwareTier::Lite
                        || self.config.refiner_backend_preference
                            == RefinerBackendPreference::RuleOnly
                    {
                        None
                    } else {
                        Some("no_llm_backend_available".to_string())
                    };
                    return RefinerResult {
                        final_text: if fb_text.is_empty() {
                            working.to_string()
                        } else {
                            fb_text
                        },
                        applied_hint_ids: applied,
                        latency_ms: start.elapsed().as_millis() as u64,
                        used_llm: false,
                        backend_name: "rule_only".to_string(),
                        fallback_reason: last_error_reason.or(default_reason),
                    };
                }
            }
        }

        let (fb_text, applied) = RuleOnlyFallbackRefiner::refine(working, &capped_hints);
        RefinerResult {
            final_text: if fb_text.is_empty() {
                working.to_string()
            } else {
                fb_text
            },
            applied_hint_ids: applied,
            latency_ms: start.elapsed().as_millis() as u64,
            used_llm: false,
            backend_name: "rule_only".to_string(),
            fallback_reason: last_error_reason
                .or_else(|| Some("no_llm_backend_available".to_string())),
        }
    }

    async fn warmup(&self) -> Result<()> {
        if let Some(custom) = &self.custom_backend {
            return custom.warmup().await;
        }
        for pref in self.effective_backend_order() {
            match pref {
                RefinerBackendPreference::LlamaServer if self.llama_backend.is_available() => {
                    return self.llama_backend.warmup().await;
                }
                RefinerBackendPreference::OllamaLoopback if self.ollama_backend.is_available() => {
                    return self.ollama_backend.warmup().await;
                }
                RefinerBackendPreference::RuleOnly => return Ok(()),
                _ => continue,
            }
        }
        Ok(())
    }

    async fn unload(&self) {
        if let Some(custom) = &self.custom_backend {
            custom.unload().await;
        }
        self.llama_backend.unload().await;
        self.ollama_backend.unload().await;
    }

    async fn runtime_state(&self) -> WorkerRuntimeState {
        if let Some(custom) = &self.custom_backend {
            return custom.runtime_state().await;
        }
        let llama_state = self.llama_backend.runtime_state().await;
        if matches!(
            llama_state,
            WorkerRuntimeState::Ready { .. } | WorkerRuntimeState::Starting
        ) {
            return llama_state;
        }
        let ollama_state = self.ollama_backend.runtime_state().await;
        if matches!(
            ollama_state,
            WorkerRuntimeState::Ready { .. } | WorkerRuntimeState::Starting
        ) {
            return ollama_state;
        }
        WorkerRuntimeState::Unloaded
    }
}

// ---------------------------------------------------------------------------
// Internal Helpers
// ---------------------------------------------------------------------------

fn resolve_cached_tier(requested: HardwareTier) -> HardwareTier {
    match requested {
        HardwareTier::Auto => {
            static HOST_TIER: OnceLock<HardwareTier> = OnceLock::new();
            *HOST_TIER.get_or_init(|| detect_hardware_profile().recommended_tier)
        }
        explicit => explicit,
    }
}

fn core_char_count(s: &str) -> usize {
    s.chars()
        .filter(|&c| !c.is_whitespace() && !is_punctuation_char(c))
        .count()
}

fn is_punctuation_char(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(
            c,
            '。' | '，'
                | '？'
                | '！'
                | '、'
                | '；'
                | '：'
                | '…'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '“'
                | '”'
                | '‘'
                | '’'
                | '—'
                | '·'
        )
}

fn is_sentence_boundary_punct(c: char) -> bool {
    matches!(c, '。' | '？' | '！' | '?' | '!' | '…' | '；' | ';')
}

fn strip_think_blocks(s: &str) -> String {
    let mut result = s.to_string();
    while let Some(start) = result.find("<think>") {
        if let Some(rel_end) = result[start + "<think>".len()..].find("</think>") {
            let end = start + "<think>".len() + rel_end + "</think>".len();
            result.replace_range(start..end, "");
        } else {
            // Unclosed <think> block: strip remainder so chain-of-thought never leaks into editor.
            result.truncate(start);
            break;
        }
    }
    result
}

fn resolve_unix_socket_path(requested: &Path) -> PathBuf {
    // macOS sockaddr_un.sun_path hard limit is 104 bytes; fall back to short temp socket path.
    if requested.as_os_str().len() >= 100 {
        let short_id = &Uuid::new_v4().simple().to_string()[..8];
        std::env::temp_dir().join(format!("wk-llm-{short_id}.sock"))
    } else {
        requested.to_path_buf()
    }
}

fn is_readable_file(path: &Path) -> bool {
    fs::metadata(path).map(|m| m.is_file()).unwrap_or(false)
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

#[cfg(unix)]
fn set_unix_mode(path: &Path, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

async fn terminate_child(child: &mut Child, pid: u32) {
    #[cfg(unix)]
    if pid > 0 {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_millis(600);
        while Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
    #[cfg(not(unix))]
    let _ = pid;

    let _ = child.kill().await;
    let _ = child.wait().await;
}
