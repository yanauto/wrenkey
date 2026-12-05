use std::collections::HashSet;
use tempfile::TempDir;
use wrenkey_core::evolution::{EditAnchorAndFilter, SqliteEvolutionEngine};
use wrenkey_core::models::{
    now_epoch_ms, ApplyMode, EditEndReason, EvolutionDecision, InsertionAnchor,
    ObservedEditSession, RuleStatus,
};
use wrenkey_core::phonetics::{
    cjk_diff_phonetic_score, cross_script_score, evaluate_pair, fuzzy_mandarin_syllable,
    DefaultMultilingualPhoneticMatcher, ScriptKind,
};
use wrenkey_core::traits::{PhoneticMatcher, SelfEvolutionStore};

#[test]
fn phonetic_polyphones_fuzzy_mandarin_cross_script_and_multilingual_guards() {
    let matcher = DefaultMultilingualPhoneticMatcher::new();
    assert_eq!(matcher.id(), "default_multilingual");
    assert!(matcher.supports_language("zh"));
    assert!(matcher.supports_language("en"));

    // Curated polyphones (offline via `pinyin` crate + polyphone table).
    for (wrong, right) in [
        ("本第", "本地"),
        ("音悦", "音乐"),
        ("音航", "银行"),
        ("虫复", "重复"),
        ("航业", "行业"),
        ("常度", "长度"),
        ("条整", "调整"),
        ("除理", "处理"),
        ("偏宜", "便宜"),
        ("申么", "什么"),
        ("软建", "软件"),
        ("都包", "豆包"),
        ("齐伟", "企微"),
    ] {
        let score = cjk_diff_phonetic_score(wrong, right);
        assert!(
            (score - 1.0).abs() < 0.01,
            "expected homophone score 1.0 for {wrong}->{right}, got {score}"
        );
    }

    // Southern Mandarin fuzzy accent normalization.
    assert!(cjk_diff_phonetic_score("自胡", "知乎") >= 0.85);
    assert_eq!(fuzzy_mandarin_syllable("zhang"), "zan");
    assert_eq!(fuzzy_mandarin_syllable("lin"), "nin");
    assert_eq!(fuzzy_mandarin_syllable("feng"), "hen");

    // Cross-script ZH <-> EN skeletons.
    assert!(cross_script_score("酷伯内提斯", "Kubernetes") >= 0.70);
    assert!(cross_script_score("派森", "Python") >= 0.75);
    assert!(cross_script_score("布洛克", "Broco") >= 0.75);
    assert!(cross_script_score("斯威夫特", "Swift") >= 0.70);
    assert!(cross_script_score("克劳德", "Claude") >= 0.70);
    assert!(cross_script_score("安特罗匹克", "Anthropic") >= 0.70);
    assert!(cross_script_score("你好", "Tomorrow") < 0.30);

    // English & European Latin matching.
    let casing = evaluate_pair("swift ui", "SwiftUI");
    assert!(!casing.blocked);
    assert_eq!(casing.score, 1.0);
    let accent = evaluate_pair("cafe", "café");
    assert!(!accent.blocked);
    assert!(accent.score >= 0.99);
    let typo = evaluate_pair("Kubernets", "Kubernetes");
    assert!(!typo.blocked);
    assert!(typo.score >= 0.85);

    // Multilingual mutable numeral/time/weekday guard (ZH + EN).
    for (wrong, right) in [
        ("10", "20"),
        ("三点", "四点"),
        ("3pm", "4pm"),
        ("周二", "周四"),
        ("今天", "明天"),
        ("上午", "下午"),
        ("Monday", "Tuesday"),
        ("next Monday", "next Tuesday"),
        ("today", "tomorrow"),
        ("January", "February"),
        ("one", "two"),
    ] {
        let ev = evaluate_pair(wrong, right);
        assert!(
            ev.blocked,
            "expected mutable guard to block {wrong}->{right}"
        );
        assert_eq!(matcher.similarity_score(wrong, right), 0.0);
    }
}

#[test]
fn script_safe_tokenizer_preserves_mixed_cjk_and_latin() {
    let input = "帮我用swift ui写一个WrenKey的demo";
    let tokens = EditAnchorAndFilter::script_safe_tokenize(input);
    let reconstructed: String = tokens.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(reconstructed, input);
    assert!(tokens
        .iter()
        .any(|t| t.text == "swift" && t.kind == ScriptKind::Latin));
    assert!(tokens
        .iter()
        .any(|t| t.text == "WrenKey" && t.kind == ScriptKind::Latin));
}

#[test]
fn matrix_34_cases_must_learn_quarantine_and_reject() {
    struct MatrixCase {
        name: &'static str,
        inserted: &'static str,
        before: &'static str,
        after: &'static str,
        observed: &'static str,
        expect_learn: bool,
        expect_pair: Option<(&'static str, &'static str)>,
        expect_instant: Option<bool>,
    }

    let cases = [
        // MUST LEARN (Instant 1-Shot Active)
        MatrixCase {
            name: "01_homophone_1char_right_expand",
            inserted: "我想用都包做测试",
            before: "",
            after: "",
            observed: "我想用豆包做测试",
            expect_learn: true,
            expect_pair: Some(("都包", "豆包")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "02_person_title_expand",
            inserted: "待会儿给陈总发个消息",
            before: "",
            after: "",
            observed: "待会儿给程总发个消息",
            expect_learn: true,
            expect_pair: Some(("陈总", "程总")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "03_app_name_both_chars",
            inserted: "帮我打开齐伟看看",
            before: "",
            after: "",
            observed: "帮我打开企微看看",
            expect_learn: true,
            expect_pair: Some(("齐伟", "企微")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "04_app_name_1char_left_expand",
            inserted: "帮我打开企为看看",
            before: "",
            after: "",
            observed: "帮我打开企微看看",
            expect_learn: true,
            expect_pair: Some(("企为", "企微")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "05_zh_en_translit_k8s",
            inserted: "下周把服务迁移到酷伯内提斯上面",
            before: "",
            after: "",
            observed: "下周把服务迁移到Kubernetes上面",
            expect_learn: true,
            expect_pair: Some(("酷伯内提斯", "Kubernetes")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "06_zh_en_translit_python",
            inserted: "顺便用派森写个脚本",
            before: "",
            after: "",
            observed: "顺便用Python写个脚本",
            expect_learn: true,
            expect_pair: Some(("派森", "Python")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "07_casing_spacing_swiftui",
            inserted: "帮我用 swift ui 写个界面",
            before: "",
            after: "",
            observed: "帮我用 SwiftUI 写个界面",
            expect_learn: true,
            expect_pair: Some(("swift ui", "SwiftUI")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "08_casing_spacing_wrenkey",
            inserted: "我们正在开发 wren key 项目",
            before: "",
            after: "",
            observed: "我们正在开发 WrenKey 项目",
            expect_learn: true,
            expect_pair: Some(("wren key", "WrenKey")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "09_edit_plus_continuation",
            inserted: "我想用都包测试一下",
            before: "",
            after: "",
            observed: "我想用豆包测试一下，顺便看看延迟和内存占用情况",
            expect_learn: true,
            expect_pair: Some(("都包", "豆包")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "10_trailing_translit_plus_continuation",
            inserted: "打开派森",
            before: "",
            after: "",
            observed: "打开Python，然后跑一下测试脚本",
            expect_learn: true,
            expect_pair: Some(("派森", "Python")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "11_middle_of_doc_anchored",
            inserted: "布洛克发版准备好了",
            before: "项目更新：",
            after: "\n请大家确认。",
            observed: "前面有很多历史内容。\n项目更新：Broco发版准备好了\n请大家确认。",
            expect_learn: true,
            expect_pair: Some(("布洛克", "Broco")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "12_single_word_homophone",
            inserted: "都包",
            before: "",
            after: "",
            observed: "豆包",
            expect_learn: true,
            expect_pair: Some(("都包", "豆包")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "13_single_word_translit",
            inserted: "酷伯内提斯",
            before: "",
            after: "",
            observed: "Kubernetes",
            expect_learn: true,
            expect_pair: Some(("酷伯内提斯", "Kubernetes")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "14_en_prefix_extension_swiftui",
            inserted: "用 Swift 写个界面",
            before: "",
            after: "",
            observed: "用 SwiftUI 写个界面",
            expect_learn: true,
            expect_pair: Some(("Swift", "SwiftUI")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "15_k8s_translit_plus_continuation",
            inserted: "下周把服务迁移到酷伯内提斯上面",
            before: "",
            after: "",
            observed: "下周把服务迁移到Kubernetes上面，顺便把CI流水线也一起迁移掉",
            expect_learn: true,
            expect_pair: Some(("酷伯内提斯", "Kubernetes")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "16_polyphone_bendi",
            inserted: "这是一个本第运行的服务",
            before: "",
            after: "",
            observed: "这是一个本地运行的服务",
            expect_learn: true,
            expect_pair: Some(("本第", "本地")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "17_orphan_surname_over_word_slice",
            inserted: "把张岩提交的脚本整理好",
            before: "",
            after: "",
            observed: "把张研提交的脚本整理好",
            expect_learn: true,
            expect_pair: Some(("张岩", "张研")),
            expect_instant: Some(true),
        },
        MatrixCase {
            name: "18_english_orthographic_term",
            inserted: "Deploy the service to Kubernets cluster",
            before: "",
            after: "",
            observed: "Deploy the service to Kubernetes cluster",
            expect_learn: true,
            expect_pair: Some(("Kubernets", "Kubernetes")),
            expect_instant: Some(true),
        },
        // MUST QUARANTINE AS 2-SHOT CANDIDATE
        MatrixCase {
            name: "19_semantic_city_quarantine",
            inserted: "帮我订一张明天去上海的高铁票",
            before: "",
            after: "",
            observed: "帮我订一张明天去北京的高铁票",
            expect_learn: true,
            expect_pair: Some(("上海", "北京")),
            expect_instant: Some(false),
        },
        // MUST REJECT (All 10 noise gates across ZH & EN)
        MatrixCase {
            name: "20_reject_whole_sentence_rewrite",
            inserted: "今天下午三点在会议室讨论架构方案",
            before: "",
            after: "",
            observed: "我突然有急事，先把本周的排期表发给大家看",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "21_reject_total_deletion",
            inserted: "我想用都包做测试",
            before: "",
            after: "",
            observed: "",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "22_reject_near_total_deletion",
            inserted: "今天下午我们讨论一下本地语音输入法的架构设计",
            before: "",
            after: "",
            observed: "本地语音",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "23_reject_trailing_large_paste",
            inserted: "测试一下",
            before: "",
            after: "",
            observed: "测试一下这是一段用户从网页复制粘贴进来的非常非常长的日志文本内容包含大量无关信息和报错堆栈",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "24_reject_middle_large_paste",
            inserted: "请看下面的日志分析",
            before: "",
            after: "",
            observed: "请看下面[ERROR 2026-12-05T19:00:00Z] Fatal crash in worker pool thread 42 stack trace line 1 line 2 line 3的日志分析",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "25_reject_punct_only",
            inserted: "今天天气不错，我们去散步吧",
            before: "",
            after: "",
            observed: "今天天气不错！我们去散步吧。",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "26_reject_zh_mutable_time",
            inserted: "明天下午三点开会",
            before: "",
            after: "",
            observed: "明天下午四点开会",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "27_reject_mutable_digits",
            inserted: "把超时时间改成 10 秒吧",
            before: "",
            after: "",
            observed: "把超时时间改成 20 秒吧",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "28_reject_zh_weekday",
            inserted: "我们周二一起评审方案",
            before: "",
            after: "",
            observed: "我们周四一起评审方案",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "29_reject_en_weekday",
            inserted: "Let's review the architecture on Monday",
            before: "",
            after: "",
            observed: "Let's review the architecture on Tuesday",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "30_reject_en_clock_time",
            inserted: "The deploy starts at 3pm today",
            before: "",
            after: "",
            observed: "The deploy starts at 4pm today",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "31_reject_en_month",
            inserted: "The release ships in January next year",
            before: "",
            after: "",
            observed: "The release ships in February next year",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "32_reject_short_unrelated_rewrite",
            inserted: "你好",
            before: "",
            after: "",
            observed: "明天见",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "33_reject_pure_clause_addition",
            inserted: "我们明天开会讨论架构",
            before: "",
            after: "",
            observed: "我们明天开会顺便买杯咖啡讨论架构",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
        MatrixCase {
            name: "34_reject_scattered_rewrite",
            inserted: "我们在周会讨论语音架构与性能基准和内存回收策略",
            before: "",
            after: "",
            observed: "你们在例会评估文本方案与速度测试和缓存清理机制",
            expect_learn: false,
            expect_pair: None,
            expect_instant: None,
        },
    ];

    for tc in &cases {
        let res = EditAnchorAndFilter::analyze(tc.inserted, tc.before, tc.after, 0, tc.observed);
        if tc.expect_learn {
            assert!(
                res.reject_reason.is_none(),
                "case {} unexpectedly rejected: {:?}",
                tc.name,
                res.reject_reason
            );
            if let Some((w, r)) = tc.expect_pair {
                let matched = res.extracted_edits.iter().find(|e| {
                    e.wrong_surface == w
                        && e.correct_surface == r
                        && tc
                            .expect_instant
                            .is_none_or(|inst| e.is_instant_active == inst)
                });
                assert!(
                    matched.is_some(),
                    "case {} expected ({w}->{r}, instant={:?}), got {:?}",
                    tc.name,
                    tc.expect_instant,
                    res.extracted_edits
                );
            }
        } else {
            assert!(
                res.extracted_edits.is_empty(),
                "case {} should reject but learned {:?}",
                tc.name,
                res.extracted_edits
            );
            assert!(
                res.reject_reason.is_some(),
                "case {} missing reject_reason",
                tc.name
            );
        }
    }
}

#[test]
fn tier3_fuzzy_reanchoring_and_anchor_lost() {
    let edited_doc = "顶部完全重写。\n我们正在测试豆包本地语音功能，目前延迟很低。";
    let res = EditAnchorAndFilter::analyze(
        "我们正在测试都包本地语音功能，目前延迟很低。",
        "旧的不存在的上文前缀12345678",
        "",
        10,
        edited_doc,
    );
    assert_eq!(res.anchor_status, "FUZZY_REANCHORED");
    assert_eq!(res.extracted_edits[0].wrong_surface, "都包");
    assert_eq!(res.extracted_edits[0].correct_surface, "豆包");

    let lost = EditAnchorAndFilter::analyze(
        "我们正在测试都包本地语音功能",
        "旧的不存在的上文前缀12345678",
        "",
        10,
        "这里是一段完全无关的英文日志 stack trace 0xdeadbeef",
    );
    assert_eq!(lost.reject_reason.as_deref(), Some("ANCHOR_LOST"));
    assert!(lost.extracted_edits.is_empty());
}

#[test]
fn chat_enter_submit_rolling_snapshot_protection() {
    let engine = SqliteEvolutionEngine::open_in_memory().expect("in-memory sqlite");
    let anchor = InsertionAnchor::new(
        "io.example.chat",
        "",
        "",
        0,
        "我想用都包测试一下",
        "我想用都包测试一下",
        "我想用都包测试一下",
    );
    engine.record_utterance(&anchor).expect("record");

    let chat_session = ObservedEditSession {
        anchor,
        final_observed_text: String::new(),
        last_non_empty_observed_text: "我想用豆包测试一下".to_string(),
        end_reason: EditEndReason::ReturnPressed,
        observed_at_ms: now_epoch_ms(),
    };
    let out = engine
        .process_observed_edit(&chat_session)
        .expect("process chat edit");
    assert_eq!(out.decision, EvolutionDecision::Learned);
    assert_eq!(out.learned_pairs[0].wrong_surface, "都包");
    assert_eq!(out.learned_pairs[0].correct_surface, "豆包");

    // Contrast: manual total deletion (not ReturnPressed) MUST reject as TOTAL_DELETION.
    let anchor2 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "我想用齐伟测试",
        "我想用齐伟测试",
        "我想用齐伟测试",
    );
    let del_session = ObservedEditSession {
        anchor: anchor2,
        final_observed_text: String::new(),
        last_non_empty_observed_text: "我想用企微测试".to_string(),
        end_reason: EditEndReason::QuietAfterEdit,
        observed_at_ms: now_epoch_ms(),
    };
    let del_out = engine.process_observed_edit(&del_session).expect("delete");
    assert_eq!(del_out.decision, EvolutionDecision::Rejected);
    assert_eq!(del_out.reject_reason.as_deref(), Some("TOTAL_DELETION"));
}

#[test]
fn one_shot_modes_two_shot_quarantine_expiry_and_dual_source() {
    let engine = SqliteEvolutionEngine::open_in_memory().expect("sqlite");
    let t0: i64 = 1_764_933_600_000;

    // 1-shot cross-script -> Deterministic
    let mut a1 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "把服务迁到酷伯内提斯上面",
        "把服务迁到酷伯内提斯上面",
        "把服务迁到酷伯内提斯上面",
    );
    a1.created_at_ms = t0;
    let o1 = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a1,
            final_observed_text: "把服务迁到Kubernetes上面".to_string(),
            last_non_empty_observed_text: "把服务迁到Kubernetes上面".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: t0 + 1000,
        })
        .expect("o1");
    assert_eq!(o1.decision, EvolutionDecision::Learned);
    assert_eq!(o1.learned_pairs[0].apply_mode, ApplyMode::Deterministic);

    // 1-shot ZH homophone -> LlmHint (protects "全部都包起来")
    let mut a2 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "我要替换都包输入法",
        "我要替换都包输入法",
        "我要替换都包输入法",
    );
    a2.created_at_ms = t0 + 2000;
    let o2 = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a2,
            final_observed_text: "我要替换豆包输入法".to_string(),
            last_non_empty_observed_text: "我要替换豆包输入法".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: t0 + 3000,
        })
        .expect("o2");
    assert_eq!(o2.learned_pairs[0].apply_mode, ApplyMode::LlmHint);

    let (pre_text, pre_ids) = engine
        .apply_deterministic_prematch("全部都包起来再部署到酷伯内提斯", Some("io.example.notes"))
        .expect("prematch");
    assert_eq!(pre_text, "全部都包起来再部署到Kubernetes");
    assert_eq!(pre_ids.len(), 1);

    // 2-shot quarantine: 1st edit of 上海 -> 北京 stays Candidate.
    let mut a3 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "帮我订一张明天去上海的高铁票",
        "帮我订一张明天去上海的高铁票",
        "帮我订一张明天去上海的高铁票",
    );
    a3.created_at_ms = t0 + 4000;
    let o3 = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a3,
            final_observed_text: "帮我订一张明天去北京的高铁票".to_string(),
            last_non_empty_observed_text: "帮我订一张明天去北京的高铁票".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: t0 + 5000,
        })
        .expect("o3");
    assert_eq!(o3.learned_pairs[0].apply_mode, ApplyMode::Candidate);
    assert!(!engine
        .export_asr_hotwords(50)
        .unwrap()
        .contains(&"北京".to_string()));
    assert!(engine
        .retrieve_llm_hints("去上海出差", None, 12)
        .unwrap()
        .is_empty());

    // 2nd identical edit promotes 上海 -> 北京 to LlmHint & active hotword.
    let mut a4 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "下周我要去上海参加会议",
        "下周我要去上海参加会议",
        "下周我要去上海参加会议",
    );
    a4.created_at_ms = t0 + 6000;
    let o4 = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a4,
            final_observed_text: "下周我要去北京参加会议".to_string(),
            last_non_empty_observed_text: "下周我要去北京参加会议".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: t0 + 7000,
        })
        .expect("o4");
    assert_eq!(o4.learned_pairs[0].apply_mode, ApplyMode::LlmHint);
    assert_eq!(o4.learned_pairs[0].confirm_count, 2);
    assert!(engine
        .export_asr_hotwords(50)
        .unwrap()
        .contains(&"北京".to_string()));

    // 30-day expiry removes stale unconfirmed candidates.
    let mut a5 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "我今天午饭想吃两个苹果和面条",
        "我今天午饭想吃两个苹果和面条",
        "我今天午饭想吃两个苹果和面条",
    );
    a5.created_at_ms = t0 + 8000;
    let o5 = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a5,
            final_observed_text: "我今天午饭想吃两个香蕉和面条".to_string(),
            last_non_empty_observed_text: "我今天午饭想吃两个香蕉和面条".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: t0 + 9000,
        })
        .expect("o5");
    assert_eq!(o5.learned_pairs[0].apply_mode, ApplyMode::Candidate);

    let expired = engine
        .purge_expired_candidates(t0 + 31 * 24 * 3600 * 1000)
        .expect("purge");
    assert_eq!(expired, 1);
    assert!(!engine
        .list_correction_pairs()
        .unwrap()
        .iter()
        .any(|p| p.correct_surface == "香蕉"));

    // Dual-source learning captures both LLM intermediate AND raw ASR surface.
    let dual_anchor = InsertionAnchor::new(
        "io.example.ide",
        "",
        "",
        0,
        "下周迁移到酷伯内提斯集群",
        "下周迁移到酷伯内提斯集群",
        "下周迁移到库伯内提斯集群",
    );
    let dual_out = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: dual_anchor,
            final_observed_text: "下周迁移到Kubernetes集群".to_string(),
            last_non_empty_observed_text: "下周迁移到Kubernetes集群".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: t0 + 10_000,
        })
        .expect("dual");
    let wrongs: HashSet<String> = dual_out
        .learned_pairs
        .into_iter()
        .map(|p| p.wrong_surface)
        .collect();
    assert!(wrongs.contains("库伯内提斯"));
    assert!(wrongs.contains("酷伯内提斯"));
}

#[test]
fn reversion_decay_prevents_ping_pong_and_disables_after_two_reverts() {
    let engine = SqliteEvolutionEngine::open_in_memory().expect("sqlite");
    let a0 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "用派森写脚本",
        "用派森写脚本",
        "用派森写脚本",
    );
    let learned = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a0,
            final_observed_text: "用Python写脚本".to_string(),
            last_non_empty_observed_text: "用Python写脚本".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: now_epoch_ms(),
        })
        .expect("learn");
    let pair = learned.learned_pairs[0].clone();
    assert_eq!(pair.apply_mode, ApplyMode::Deterministic);

    // 1st reversion: demote Deterministic -> LlmHint, confidence *= 0.45, zero reverse rule!
    let mut a1 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "这是一个叫派森的品牌",
        "这是一个叫Python的品牌",
        "这是一个叫Python的品牌",
    );
    a1.applied_rule_ids = vec![pair.id];
    let rev1 = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a1,
            final_observed_text: "这是一个叫派森的品牌".to_string(),
            last_non_empty_observed_text: "这是一个叫派森的品牌".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: now_epoch_ms(),
        })
        .expect("rev1");
    assert_eq!(rev1.decision, EvolutionDecision::Reverted);
    assert_eq!(rev1.reverted_pair_ids, vec![pair.id]);
    assert!(rev1.learned_pairs.is_empty());

    let pairs_after_1 = engine.list_correction_pairs().unwrap();
    assert!(!pairs_after_1
        .iter()
        .any(|p| p.wrong_surface == "Python" && p.correct_surface == "派森"));
    let updated1 = pairs_after_1.iter().find(|p| p.id == pair.id).unwrap();
    assert_eq!(updated1.revert_count, 1);
    assert_eq!(updated1.apply_mode, ApplyMode::LlmHint);
    assert!((updated1.confidence - pair.confidence * 0.45).abs() < 1e-6);

    // 2nd reversion disables pair and parent rule.
    let mut a2 = InsertionAnchor::new(
        "io.example.notes",
        "",
        "",
        0,
        "派森旗舰店",
        "派森旗舰店",
        "Python旗舰店",
    );
    a2.applied_rule_ids = vec![pair.id];
    let rev2 = engine
        .process_observed_edit(&ObservedEditSession {
            anchor: a2,
            final_observed_text: "派森旗舰店".to_string(),
            last_non_empty_observed_text: "派森旗舰店".to_string(),
            end_reason: EditEndReason::QuietAfterEdit,
            observed_at_ms: now_epoch_ms(),
        })
        .expect("rev2");
    assert_eq!(rev2.decision, EvolutionDecision::Reverted);

    let updated2 = engine
        .list_correction_pairs()
        .unwrap()
        .into_iter()
        .find(|p| p.id == pair.id)
        .unwrap();
    assert_eq!(updated2.revert_count, 2);
    assert_eq!(updated2.apply_mode, ApplyMode::Disabled);
    let rule = engine
        .list_rules()
        .unwrap()
        .into_iter()
        .find(|r| r.id == pair.rule_id)
        .unwrap();
    assert_eq!(rule.status, RuleStatus::Disabled);
}

#[test]
fn hotword_ranking_word_boundaries_and_phonetic_hint_retrieval() {
    let engine = SqliteEvolutionEngine::open_in_memory().expect("sqlite");
    engine.add_manual_rule("wren key", "WrenKey", true).unwrap();
    engine.add_manual_rule("swift", "Swift", true).unwrap();
    engine.add_manual_rule("都包", "豆包", false).unwrap();
    engine
        .add_manual_rule("酷伯内提斯", "Kubernetes", false)
        .unwrap();

    let hotwords = engine.export_asr_hotwords(10).unwrap();
    assert!(hotwords.contains(&"WrenKey".to_string()));
    assert!(hotwords.contains(&"豆包".to_string()));
    assert!(hotwords.contains(&"Kubernetes".to_string()));
    let top2: HashSet<String> = hotwords.iter().take(2).cloned().collect();
    assert_eq!(
        top2,
        HashSet::from(["WrenKey".to_string(), "Swift".to_string()])
    );

    // Re-confirm boosts WrenKey strictly to #1.
    engine.add_manual_rule("wren key", "WrenKey", true).unwrap();
    assert_eq!(engine.export_asr_hotwords(10).unwrap()[0], "WrenKey");

    // Word-boundary deterministic prematch: `swiftly` untouched while `swift -> Swift`.
    let (pre_text, applied) = engine
        .apply_deterministic_prematch("wren key runs swiftly with swift", None)
        .unwrap();
    assert_eq!(pre_text, "WrenKey runs swiftly with Swift");
    assert_eq!(applied.len(), 2);

    // 2-5 CJK fuzzy pinyin retrieves unseen homophone `斗包 -> 豆包`.
    let hints_homophone = engine
        .retrieve_llm_hints("我想替代斗包语音输入法", None, 12)
        .unwrap();
    assert!(hints_homophone.iter().any(|h| h.correct_surface == "豆包"));

    // Cross-script skeleton >= 0.65 retrieves slightly different transliteration `酷博内提斯 -> Kubernetes`.
    let hints_skel = engine
        .retrieve_llm_hints("把服务部署到酷博内提斯上面", None, 12)
        .unwrap();
    assert!(hints_skel.iter().any(|h| h.correct_surface == "Kubernetes"));

    // Unrelated utterance retrieves 0 hints.
    assert!(engine
        .retrieve_llm_hints("今天天气不错去公园散步吧", None, 12)
        .unwrap()
        .is_empty());
}

#[test]
fn sqlite_wal_close_reopen_restart_persistence_and_permissions() {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("wrenkey.db");
    let created_pair_id: i64;

    {
        let engine = SqliteEvolutionEngine::open(&db_path).expect("open db");
        let mut anchor = InsertionAnchor::new(
            "io.example.notes",
            "笔记：",
            "",
            3,
            "待会儿给陈总在齐伟上发消息",
            "待会儿给陈总在齐伟上发消息",
            "待会儿给陈总在齐伟上发消息",
        );
        anchor.utterance_id = "utt-persist-1".to_string();
        engine.record_utterance(&anchor).unwrap();
        let out = engine
            .process_observed_edit(&ObservedEditSession {
                anchor,
                final_observed_text: "笔记：待会儿给程总在企微上发消息".to_string(),
                last_non_empty_observed_text: "笔记：待会儿给程总在企微上发消息".to_string(),
                end_reason: EditEndReason::QuietAfterEdit,
                observed_at_ms: now_epoch_ms(),
            })
            .unwrap();
        assert_eq!(out.decision, EvolutionDecision::Learned);
        assert_eq!(out.learned_pairs.len(), 2);
        created_pair_id = out.learned_pairs[0].id;

        engine.add_manual_rule("布洛克", "Broco", true).unwrap();
        engine.checkpoint().unwrap();
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    let reopened = SqliteEvolutionEngine::open(&db_path).expect("reopen db");
    let rules = reopened.list_rules().unwrap();
    let pairs = reopened.list_correction_pairs().unwrap();
    let utterances = reopened.list_recent_utterances(10).unwrap();
    let events = reopened.list_recent_edit_events(10).unwrap();

    assert_eq!(utterances.len(), 1);
    assert_eq!(utterances[0].id, "utt-persist-1");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].decision, EvolutionDecision::Learned);
    assert!(rules.iter().any(|r| r.canonical_term == "程总"));
    assert!(rules.iter().any(|r| r.canonical_term == "企微"));
    assert!(rules
        .iter()
        .any(|r| r.canonical_term == "Broco" && r.pinned_by_user));
    assert!(pairs.len() >= 3);

    reopened
        .set_pair_status(created_pair_id, ApplyMode::Disabled)
        .unwrap();
    assert_eq!(
        reopened
            .list_correction_pairs()
            .unwrap()
            .into_iter()
            .find(|p| p.id == created_pair_id)
            .unwrap()
            .apply_mode,
        ApplyMode::Disabled
    );
    reopened.delete_pair(created_pair_id).unwrap();
    assert!(reopened
        .list_correction_pairs()
        .unwrap()
        .into_iter()
        .all(|p| p.id != created_pair_id));
}
