use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use wrenkey_core::config::{HardwareTier, WrenKeyConfig};
use wrenkey_core::models::{
    CorrectionHint, RefinerInput, Result, WorkerRuntimeState, WrenKeyError,
};
use wrenkey_core::refiner::{
    local_http_request, LocalHttpTransport, RefinerLLMBackend, RuleOnlyFallbackRefiner,
    SpokenTextRefiner,
};
use wrenkey_core::traits::TextRefiner;

#[derive(Debug, Clone)]
struct RecordedCall {
    system_prompt: String,
    user_message: String,
    max_tokens: usize,
}

type MockHandler = Box<dyn Fn(&str, &str, usize) -> Result<String> + Send + Sync>;

struct MockRefinerBackend {
    handler: MockHandler,
    calls: Mutex<Vec<RecordedCall>>,
    unloaded_count: Mutex<usize>,
}

impl MockRefinerBackend {
    fn new<F>(handler: F) -> Arc<Self>
    where
        F: Fn(&str, &str, usize) -> Result<String> + Send + Sync + 'static,
    {
        Arc::new(Self {
            handler: Box::new(handler),
            calls: Mutex::new(Vec::new()),
            unloaded_count: Mutex::new(0),
        })
    }

    async fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl RefinerLLMBackend for MockRefinerBackend {
    fn backend_name(&self) -> &str {
        "mock_llm"
    }

    fn is_available(&self) -> bool {
        true
    }

    async fn complete(
        &self,
        system_prompt: &str,
        user_message: &str,
        max_tokens: usize,
    ) -> Result<String> {
        self.calls.lock().await.push(RecordedCall {
            system_prompt: system_prompt.to_string(),
            user_message: user_message.to_string(),
            max_tokens,
        });
        (self.handler)(system_prompt, user_message, max_tokens)
    }

    async fn warmup(&self) -> Result<()> {
        Ok(())
    }

    async fn unload(&self) {
        *self.unloaded_count.lock().await += 1;
    }

    async fn runtime_state(&self) -> WorkerRuntimeState {
        WorkerRuntimeState::Ready {
            pid: std::process::id(),
            memory_bytes: Some(1024),
        }
    }
}

fn make_hint(pair_id: i64, wrong: &str, right: &str) -> CorrectionHint {
    CorrectionHint {
        pair_id,
        rule_id: pair_id,
        wrong_surface: wrong.to_string(),
        correct_surface: right.to_string(),
        confidence: 0.9,
        match_score: 0.95,
        app_scope: String::new(),
    }
}

#[tokio::test]
async fn fast_path_skips_short_clean_utterances_and_keeps_fillers_on_llm() {
    let mock = MockRefinerBackend::new(|_, _, _| {
        panic!("fast-path utterance must NOT invoke LLM backend");
    });
    let refiner = SpokenTextRefiner::with_custom_backend(WrenKeyConfig::default(), mock);

    for short_text in [
        "嗯。",
        "啊？",
        "ok",
        "好的",
        "收到",
        "好啊",
        "不错呀",
        "真好啊",
        "行吧",
        "不错呀！",
        "sounds good",
    ] {
        let res = refiner
            .refine(RefinerInput::new(short_text, short_text))
            .await;
        assert_eq!(res.final_text, short_text);
        assert!(!res.used_llm);
        assert_eq!(res.backend_name, "fast_path");
        assert!(res.latency_ms < 50);
    }

    // Must NOT skip when hesitation fillers, leading 啊, self-correction cues, longer phrases, or hints appear.
    for non_skip in [
        "嗯好的",
        "不是的",
        "啊，好的",
        "啊不是",
        "呃明天开会",
        "嗯那个帮我改一下",
        "uh ok",
        "不错呀，还挺快",
        "I think we should benchmark latency first",
    ] {
        assert!(
            !SpokenTextRefiner::should_skip_llm(non_skip, &[]),
            "expected LLM invocation for {non_skip}"
        );
    }

    let hint = vec![make_hint(1, "都包", "豆包")];
    assert!(!SpokenTextRefiner::should_skip_llm("都包", &hint));
    assert!(!SpokenTextRefiner::should_skip_llm("嗯。", &hint));
}

#[test]
fn rule_only_fallback_preserves_modal_particles_and_short_interjections() {
    assert_eq!(RuleOnlyFallbackRefiner::refine("嗯。", &[]).0, "嗯。");
    assert_eq!(RuleOnlyFallbackRefiner::refine("嗯...", &[]).0, "嗯...");
    assert_eq!(RuleOnlyFallbackRefiner::refine("啊？", &[]).0, "啊？");
    assert_eq!(RuleOnlyFallbackRefiner::refine("好啊", &[]).0, "好啊");
    assert_eq!(
        RuleOnlyFallbackRefiner::refine("不错呀，还挺快。", &[]).0,
        "不错呀，还挺快。"
    );
    assert_eq!(
        RuleOnlyFallbackRefiner::refine("你好呀，你在干嘛呢？", &[]).0,
        "你好呀，你在干嘛呢？"
    );
    assert_eq!(
        RuleOnlyFallbackRefiner::refine("嗯？真的吗", &[]).0,
        "嗯？真的吗"
    );
    assert_eq!(
        RuleOnlyFallbackRefiner::refine("啊？你说什么", &[]).0,
        "啊？你说什么"
    );
    assert_eq!(
        RuleOnlyFallbackRefiner::refine("啊，明天见哦", &[]).0,
        "明天见哦"
    );
    assert_eq!(
        RuleOnlyFallbackRefiner::refine("嗯那个明天去公司", &[]).0,
        "明天去公司"
    );
    assert_eq!(
        RuleOnlyFallbackRefiner::refine("uh let us ship this", &[]).0,
        "let us ship this"
    );
}

#[tokio::test]
async fn static_system_prompt_invariance_hint_cap_and_applied_hint_tracking() {
    let mock = MockRefinerBackend::new(|_, user, _| {
        if user.contains("都包") {
            Ok("我想用豆包输入法。".to_string())
        } else {
            Ok("明天下午四点半开会。".to_string())
        }
    });

    let cfg = WrenKeyConfig {
        max_llm_hints: 12,
        ..Default::default()
    };
    let refiner = SpokenTextRefiner::with_custom_backend(cfg, mock.clone());

    let many_hints: Vec<CorrectionHint> = (1..=20)
        .map(|i| make_hint(i, &format!("错词{i}"), &format!("正词{i}")))
        .collect();
    let single_hint = vec![make_hint(42, "都包", "豆包")];

    let _ = refiner
        .refine(RefinerInput::new(
            "明天下午三点不对改成四点半开会",
            "明天下午三点不对改成四点半开会",
        ))
        .await;

    let mut inp2 = RefinerInput::new("我想用都包输入法", "我想用都包输入法");
    inp2.hints = single_hint;
    let r2 = refiner.refine(inp2).await;

    let mut inp3 = RefinerInput::new(
        "测试超长词表截断逻辑是否正常",
        "测试超长词表截断逻辑是否正常",
    );
    inp3.hints = many_hints;
    let _ = refiner.refine(inp3).await;

    let calls = mock.calls().await;
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[0].system_prompt,
        SpokenTextRefiner::STATIC_SYSTEM_PROMPT
    );
    assert_eq!(calls[1].system_prompt, calls[0].system_prompt);
    assert_eq!(calls[2].system_prompt, calls[0].system_prompt);
    assert!(calls[0].max_tokens >= 64);

    assert!(calls[2].user_message.contains("- 错词12 -> 正词12"));
    assert!(!calls[2].user_message.contains("- 错词13 -> 正词13"));

    assert_eq!(r2.applied_hint_ids, vec![42]);
    assert!(r2.used_llm);
}

#[tokio::test]
async fn sanity_guardrails_think_stripping_and_lite_tier_rule_only() {
    // 1. Empty output -> fallback
    let empty = SpokenTextRefiner::with_custom_backend(
        WrenKeyConfig::default(),
        MockRefinerBackend::new(|_, _, _| Ok("   ".to_string())),
    );
    let r_empty = empty
        .refine(RefinerInput::new("嗯那个明天去公司", "嗯那个明天去公司"))
        .await;
    assert!(!r_empty.used_llm);
    assert_eq!(r_empty.backend_name, "rule_only");
    assert_eq!(r_empty.final_text, "明天去公司");
    assert_eq!(
        r_empty.fallback_reason.as_deref(),
        Some("sanity_empty_output")
    );

    // 2. Runaway length hallucination -> fallback
    let runaway = SpokenTextRefiner::with_custom_backend(
        WrenKeyConfig::default(),
        MockRefinerBackend::new(|_, _, _| Ok("这是一段模型发散生成的长篇废话。".repeat(10))),
    );
    let r_run = runaway
        .refine(RefinerInput::new(
            "帮我查一下今天的日程安排",
            "帮我查一下今天的日程安排",
        ))
        .await;
    assert!(!r_run.used_llm);
    assert_eq!(r_run.final_text, "帮我查一下今天的日程安排");
    assert!(r_run
        .fallback_reason
        .as_deref()
        .is_some_and(|r| r.starts_with("sanity_length_runaway")));

    // 3. Assistant chatter -> fallback
    let chatter = SpokenTextRefiner::with_custom_backend(
        WrenKeyConfig::default(),
        MockRefinerBackend::new(|_, _, _| {
            Ok("好的，这是为您整理后的文本：明天下午开会。".to_string())
        }),
    );
    let r_chat = chatter
        .refine(RefinerInput::new("明天下午开会", "明天下午开会"))
        .await;
    assert!(!r_chat.used_llm);
    assert_eq!(
        r_chat.fallback_reason.as_deref(),
        Some("sanity_assistant_chatter")
    );

    // 4. <think>...</think> stripped when valid text follows
    let think = SpokenTextRefiner::with_custom_backend(
        WrenKeyConfig::default(),
        MockRefinerBackend::new(|_, _, _| {
            Ok("<think>analyzing...</think>明天下午四点半开会。".to_string())
        }),
    );
    let r_think = think
        .refine(RefinerInput::new(
            "明天下午三点不对改成四点半开会",
            "明天下午三点不对改成四点半开会",
        ))
        .await;
    assert!(r_think.used_llm);
    assert_eq!(r_think.final_text, "明天下午四点半开会。");

    // 5. Cross-language drift ZH->EN & EN->ZH -> fallback
    let zh_to_en = SpokenTextRefiner::with_custom_backend(
        WrenKeyConfig::default(),
        MockRefinerBackend::new(|_, _, _| {
            Ok("This PR CI failed due to cargo sandbox issue.".to_string())
        }),
    );
    let r_d1 = zh_to_en
        .refine(RefinerInput::new(
            "这个 pr 的 ci 挂了可能是因为 cargo 的 sandbox 问题",
            "这个 pr 的 ci 挂了可能是因为 cargo 的 sandbox 问题",
        ))
        .await;
    assert!(!r_d1.used_llm);
    assert_eq!(
        r_d1.fallback_reason.as_deref(),
        Some("sanity_language_drift_zh_to_en")
    );

    let en_to_zh = SpokenTextRefiner::with_custom_backend(
        WrenKeyConfig::default(),
        MockRefinerBackend::new(|_, _, _| Ok("我们应当先做延迟基准测试。".to_string())),
    );
    let r_d2 = en_to_zh
        .refine(RefinerInput::new(
            "I think we should benchmark latency first",
            "I think we should benchmark latency first",
        ))
        .await;
    assert!(!r_d2.used_llm);
    assert_eq!(
        r_d2.fallback_reason.as_deref(),
        Some("sanity_language_drift_en_to_zh")
    );

    // 6. Backend error -> fallback
    let err_ref = SpokenTextRefiner::with_custom_backend(
        WrenKeyConfig::default(),
        MockRefinerBackend::new(|_, _, _| Err(WrenKeyError::Refiner("boom".to_string()))),
    );
    let r_err = err_ref
        .refine(RefinerInput::new(
            "嗯那个帮我看下日志",
            "嗯那个帮我看下日志",
        ))
        .await;
    assert!(!r_err.used_llm);
    assert_eq!(r_err.final_text, "帮我看下日志");
    assert!(r_err
        .fallback_reason
        .as_deref()
        .is_some_and(|r| r.starts_with("backend_error")));

    // 7. HardwareTier::Lite cleanly uses RuleOnly without needing any model.
    let lite_cfg = WrenKeyConfig {
        hardware_tier: HardwareTier::Lite,
        ..Default::default()
    };
    let lite_refiner = SpokenTextRefiner::new(lite_cfg);
    let r_lite = lite_refiner
        .refine(RefinerInput::new("嗯那个明天去公司", "嗯那个明天去公司"))
        .await;
    assert!(!r_lite.used_llm);
    assert_eq!(r_lite.backend_name, "rule_only");
    assert_eq!(r_lite.final_text, "明天去公司");
    assert_eq!(r_lite.fallback_reason, None);
}

#[tokio::test]
async fn loopback_http_client_handles_content_length_and_chunked() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback");
    let port = listener.local_addr().unwrap().port();

    let server = tokio::spawn(async move {
        for idx in 0..2 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req_buf = [0u8; 4096];
            let _ = sock.read(&mut req_buf).await;
            let resp = if idx == 0 {
                let body = r#"{"status":"ok"}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else {
                let c1 = r#"{"choices":[{"message":{"content":"你好，"#;
                let c2 = r#"世界！"}}]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                    c1.len(),
                    c1,
                    c2.len(),
                    c2
                )
            };
            sock.write_all(resp.as_bytes()).await.expect("write");
            let _ = sock.shutdown().await;
        }
    });

    let transport = LocalHttpTransport::LoopbackTcp(port);
    let r1 = local_http_request(
        &transport,
        "GET",
        "/health",
        None,
        None,
        Duration::from_secs(5),
    )
    .await
    .expect("r1");
    assert_eq!(r1.status_code, 200);
    assert_eq!(String::from_utf8(r1.body).unwrap(), r#"{"status":"ok"}"#);

    let r2 = local_http_request(
        &transport,
        "POST",
        "/v1/chat/completions",
        Some(br#"{"test":true}"#),
        Some("application/json"),
        Duration::from_secs(5),
    )
    .await
    .expect("r2");
    assert_eq!(r2.status_code, 200);
    assert_eq!(
        String::from_utf8(r2.body).unwrap(),
        r#"{"choices":[{"message":{"content":"你好，世界！"}}]}"#
    );

    server.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn unix_domain_http_client_handles_content_length_and_chunked() {
    use tokio::net::UnixListener;

    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_path = std::env::temp_dir().join(format!("wk-ut-{short_id}.sock"));
    let _ = std::fs::remove_file(&sock_path);

    let listener = UnixListener::bind(&sock_path).expect("bind unix socket");
    let server = tokio::spawn(async move {
        for idx in 0..2 {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req_buf = [0u8; 4096];
            let _ = sock.read(&mut req_buf).await;
            let resp = if idx == 0 {
                let body = r#"{"status":"ok"}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                )
            } else {
                let c1 = r#"{"choices":[{"message":{"content":"你好，"#;
                let c2 = r#"WrenKey！"}}]}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
                    c1.len(),
                    c1,
                    c2.len(),
                    c2
                )
            };
            sock.write_all(resp.as_bytes()).await.expect("write");
            let _ = sock.shutdown().await;
        }
    });

    let transport = LocalHttpTransport::UnixSocket(sock_path.clone());
    let r1 = local_http_request(
        &transport,
        "GET",
        "/health",
        None,
        None,
        Duration::from_secs(5),
    )
    .await
    .expect("r1");
    assert_eq!(r1.status_code, 200);
    assert_eq!(String::from_utf8(r1.body).unwrap(), r#"{"status":"ok"}"#);

    let r2 = local_http_request(
        &transport,
        "POST",
        "/v1/chat/completions",
        Some(br#"{"test":true}"#),
        Some("application/json"),
        Duration::from_secs(5),
    )
    .await
    .expect("r2");
    assert_eq!(r2.status_code, 200);
    assert_eq!(
        String::from_utf8(r2.body).unwrap(),
        r#"{"choices":[{"message":{"content":"你好，WrenKey！"}}]}"#
    );

    server.await.unwrap();
    let _ = std::fs::remove_file(&sock_path);
}

// ---------------------------------------------------------------------------
// Live Real-Model Integration Tests (gated on WRENKEY_LIVE_TESTS=1)
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn discover_live_refiner_assets() -> (std::path::PathBuf, std::path::PathBuf) {
    let mut cfg = WrenKeyConfig::default();
    cfg.discover_local_assets(&WrenKeyConfig::default_data_dir());

    if let Ok(env_model) = std::env::var("WRENKEY_LLM_MODEL_PATH") {
        if !env_model.is_empty() {
            cfg.llm_model_path = Some(std::path::PathBuf::from(env_model));
        }
    }
    if cfg.llm_model_path.is_none() {
        if let Some(base) = directories::BaseDirs::new() {
            let cand = base
                .data_local_dir()
                .join("WrenKey/models/Qwen3.5-4B-Q4_K_M.gguf");
            if cand.is_file() {
                cfg.llm_model_path = Some(cand);
            }
        }
    }

    let model = cfg.llm_model_path.expect(
        "Qwen3.5-4B-Q4_K_M.gguf not found; set WRENKEY_LLM_MODEL_PATH or place in local models dir",
    );
    let server = cfg
        .llama_server_path
        .expect("llama-server binary not found in PATH or ~/.local/bin");
    (model, server)
}

#[cfg(unix)]
#[tokio::test]
#[ignore = "Set WRENKEY_LIVE_TESTS=1 and run with --ignored to execute real Qwen3.5-4B-Q4_K_M AF_UNIX tests"]
async fn live_qwen35_refiner_quality_offline_audit_and_idle_unload() {
    if std::env::var("WRENKEY_LIVE_TESTS").as_deref() != Ok("1") {
        eprintln!("Skipping live refiner test (set WRENKEY_LIVE_TESTS=1)");
        return;
    }

    use wrenkey_core::refiner::LlamaServerBackend;

    let (model_path, server_path) = discover_live_refiner_assets();
    let short_id = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let sock_path = std::env::temp_dir().join(format!("wk-live-{short_id}.sock"));

    let backend = Arc::new(LlamaServerBackend::with_overrides(
        Some(model_path),
        Some(server_path),
        Some(sock_path.clone()),
        Duration::from_secs(3),
    ));
    assert!(backend.is_available());

    let cfg = WrenKeyConfig {
        allow_refiner_fallback: false,
        ..Default::default()
    };
    let refiner = SpokenTextRefiner::with_custom_backend(cfg, backend.clone());

    // Verify fast-path "嗯。" does not cold-start llama-server.
    let fast_res = refiner.refine(RefinerInput::new("嗯。", "嗯。")).await;
    assert!(!fast_res.used_llm);
    assert_eq!(fast_res.backend_name, "fast_path");
    assert_eq!(fast_res.final_text, "嗯。");
    assert_eq!(refiner.runtime_state().await, WorkerRuntimeState::Unloaded);

    refiner.warmup().await.expect("llama-server warmup");
    let state = refiner.runtime_state().await;
    let (pid, mem_bytes) = match state {
        WorkerRuntimeState::Ready { pid, memory_bytes } => (pid, memory_bytes.unwrap_or(0)),
        other => panic!("expected Ready llama-server state, got {other:?}"),
    };
    assert!(pid > 0);
    assert!(
        mem_bytes > 100_000_000,
        "expected phys_footprint > 100MB, got {mem_bytes}"
    );

    // Offline audit: verify ZERO TCP/UDP sockets opened by llama-server (`lsof -i -a -p <pid>` empty).
    if std::path::Path::new("/usr/sbin/lsof").is_file() {
        let lsof = std::process::Command::new("/usr/sbin/lsof")
            .args(["-nP", "-i", "-a", "-p", &pid.to_string()])
            .output()
            .expect("lsof");
        let stdout = String::from_utf8_lossy(&lsof.stdout).trim().to_string();
        assert!(
            stdout.is_empty(),
            "llama-server MUST NOT open any TCP/UDP sockets, got: {stdout}"
        );
    }

    let lex_hints = vec![
        make_hint(1, "都包", "豆包"),
        make_hint(2, "酷伯内提斯", "Kubernetes"),
        make_hint(3, "派森", "Python"),
        make_hint(4, "布洛克", "Broco"),
        make_hint(5, "wren key", "WrenKey"),
    ];

    type LiveCase<'a> = (
        &'a str,
        &'a str,
        Vec<CorrectionHint>,
        Box<dyn Fn(&str) -> bool>,
    );
    let cases: Vec<LiveCase<'_>> = vec![
        (
            "modal_ya",
            "不错呀，还挺快",
            vec![],
            Box::new(|o| o.contains("不错呀") && o.contains("还挺快")),
        ),
        (
            "modal_ya_ne",
            "你好呀，你在干嘛呢",
            vec![],
            Box::new(|o| o.contains("你好呀") && o.contains("干嘛呢")),
        ),
        (
            "preserve_content_and_quoted",
            "不过他的口水词去的太多了，我说不错呀，把我啊都去掉了",
            vec![],
            Box::new(|o| {
                o.contains("去的") && o.contains("不错呀") && o.contains("把我啊都去掉了")
            }),
        ),
        (
            "disfluency_strip",
            "嗯那个就是说我明天想去趟公司把那个报销单交一下",
            vec![],
            Box::new(|o| {
                !o.contains("嗯") && !o.contains("那个") && !o.contains("就是说") && o.contains("报销单")
            }),
        ),
        (
            "self_correction",
            "帮我订一张去上海的机票啊不是去杭州的高铁票",
            vec![],
            Box::new(|o| o.contains("杭州") && o.contains("高铁票") && !o.contains("上海")),
        ),
        (
            "lexicon_translit",
            "我们下周把服务迁移到酷伯内提斯上面顺便用派森写个脚本",
            lex_hints.clone(),
            Box::new(|o| o.contains("Kubernetes") && o.contains("Python")),
        ),
        (
            "lexicon_homophone",
            "我想做一个本地工具彻底替代都包语音输入法",
            lex_hints.clone(),
            Box::new(|o| o.contains("豆包") && !o.contains("都包")),
        ),
        (
            "no_false_positive",
            "今天天气不错我们去公园散步吧",
            lex_hints.clone(),
            Box::new(|o| {
                o.contains("公园散步") && !o.contains("豆包") && !o.contains("Kubernetes")
            }),
        ),
        (
            "english_self_correction",
            "uh I think we should refactor the audio pipeline actually wait let's benchmark latency first",
            vec![],
            Box::new(|o| o.to_lowercase().contains("benchmark latency first") && !o.contains("音频")),
        ),
    ];

    for (name, raw, hints, check) in cases {
        let mut inp = RefinerInput::new(raw, raw);
        inp.hints = hints;
        let res = refiner.refine(inp).await;
        println!(
            "[LIVE {name}] {}ms | used_llm={} | {}",
            res.latency_ms, res.used_llm, res.final_text
        );
        assert!(
            res.used_llm,
            "case {name} fell back unexpectedly: {:?}",
            res.fallback_reason
        );
        assert!(
            check(&res.final_text),
            "case {name} failed assertion: output={}",
            res.final_text
        );
    }

    // Verify idle auto-unload (configured at 3s) terminates child -> 0.0 MB and removes socket.
    tokio::time::sleep(Duration::from_millis(4200)).await;
    assert_eq!(refiner.runtime_state().await, WorkerRuntimeState::Unloaded);
    assert!(
        !sock_path.exists(),
        "AF_UNIX socket must be removed after idle unload"
    );
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) };
    assert_ne!(
        alive, 0,
        "llama-server PID {pid} must be completely exited after idle unload"
    );
}
