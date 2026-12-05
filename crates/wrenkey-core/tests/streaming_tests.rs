use unicode_segmentation::UnicodeSegmentation;
use wrenkey_core::streaming::{
    split_utf16_safe_chunks, LookbackSegmenter, LookbackSegmenterConfig, StreamingTextSession,
};

#[test]
fn streaming_session_freezes_committed_prefix_and_diffs_graphemes() {
    let mut session = StreamingTextSession::new();

    let d1 = session.update_partial("", "今天天");
    assert_eq!(d1.delete_count, 0);
    assert_eq!(d1.insert_text, "今天天");
    assert_eq!(session.displayed_text(), "今天天");

    // Monotone commit freezes "今天" and extends volatile tail cleanly without deleting matching chars.
    let d2 = session.update_partial("今天", "天气不醋");
    assert_eq!(d2.delete_count, 0);
    assert_eq!(d2.insert_text, "气不醋");
    assert_eq!(session.committed_prefix(), "今天");
    assert_eq!(session.live_suffix(), "天气不醋");

    // Revising volatile suffix backspaces only the differing volatile grapheme.
    let d3 = session.update_partial("今天", "天气不错");
    assert_eq!(d3.delete_count, 1);
    assert_eq!(d3.insert_text, "错");
    assert_eq!(session.displayed_text(), "今天天气不错");

    // Advancing committed_prefix freezes previous committed text and only diffs live_suffix.
    let d4 = session.update_partial("今天天气", "不错呀");
    assert_eq!(d4.delete_count, 0);
    assert_eq!(d4.insert_text, "呀");
    assert_eq!(session.committed_prefix(), "今天天气");
    assert_eq!(session.displayed_text(), "今天天气不错呀");

    // Non-monotone prefix change falls back to full displayed_text diff.
    let d5 = session.update_partial("昨天", "不错呀");
    assert_eq!(d5.delete_count, 7);
    assert_eq!(d5.insert_text, "昨天不错呀");
    assert_eq!(session.displayed_text(), "昨天不错呀");

    // Emoji & combining accent grapheme-cluster LCP diffing (1 delete per grapheme!).
    let mut emoji_session = StreamingTextSession::new();
    let e1 = emoji_session.update_partial("", "hi 👋👨‍👩‍👧‍👦 e\u{0301}");
    assert_eq!(e1.delete_count, 0);
    assert_eq!(emoji_session.total_displayed_graphemes(), 7);

    // Replace trailing combining grapheme `e\u{0301}` and ZWJ family emoji with `🚀`:
    let e2 = emoji_session.finalize("hi 👋🚀");
    assert_eq!(e2.delete_count, 3); // family emoji + space + e-acute = 3 graphemes
    assert_eq!(e2.insert_text, "🚀");
    assert_eq!(emoji_session.displayed_text(), "hi 👋🚀");

    // Rollback uncommitted vs rollback all.
    let mut rb = StreamingTextSession::new();
    rb.update_partial("固定前缀", "临时尾巴");
    let rb_tail = rb.rollback_uncommitted();
    assert_eq!(rb_tail.delete_count, 4);
    assert!(rb_tail.insert_text.is_empty());
    assert_eq!(rb.displayed_text(), "固定前缀");

    let rb_all = rb.rollback_all();
    assert_eq!(rb_all.delete_count, 4);
    assert_eq!(rb.displayed_text(), "");
}

#[test]
fn utf16_safe_chunking_never_splits_surrogates_or_zwj_graphemes() {
    let text = "Hello 🌍🚀👨‍👩‍👧‍👦 你好世界 café e\u{0301} WrenKeyStreamingChunkTest1234567890";
    let chunks = split_utf16_safe_chunks(text, 16);
    assert!(chunks.len() > 1);

    let reassembled: String = chunks.concat();
    assert_eq!(reassembled, text);

    let expected_graphemes: Vec<&str> = text.graphemes(true).collect();
    let chunk_graphemes: Vec<&str> = chunks.iter().flat_map(|c| c.graphemes(true)).collect();
    assert_eq!(chunk_graphemes, expected_graphemes);

    for chunk in &chunks {
        let g_count = chunk.graphemes(true).count();
        let u16_len = chunk.encode_utf16().count();
        if g_count > 1 {
            assert!(
                u16_len <= 16,
                "multi-grapheme chunk exceeded 16 UTF-16 units: {chunk:?} ({u16_len})"
            );
        }
    }

    // Even with a tiny limit of 1 UTF-16 unit, a surrogate-pair emoji or ZWJ cluster stays intact.
    let tiny = StreamingTextSession::split_utf16_safe_chunks("a🚀👨‍👩‍👧‍👦b", 1);
    assert_eq!(tiny, vec!["a", "🚀", "👨‍👩‍👧‍👦", "b"]);
}

#[test]
fn lookback_segmenter_pause_detection_hard_cap_and_clean_merging() {
    let cfg = LookbackSegmenterConfig::standard();
    let sr = cfg.sample_rate;
    let mut seg = LookbackSegmenter::with_config(cfg);

    // 0.3s is below 0.5s min window -> no decode yet.
    seg.append(&vec![0.1_f32; sr * 3 / 10]);
    assert!(!seg.should_decode_partial());

    // Reach 0.8s -> triggers partial decode cadence.
    seg.append(&vec![0.1_f32; sr * 5 / 10]);
    assert!(seg.should_decode_partial());
    seg.mark_decoded(seg.total_samples());
    assert!(!seg.should_decode_partial());

    // Build a 5.0s utterance with a quiet pause between 3.6s and 4.0s.
    seg.reset();
    let mut audio = vec![0.12_f32; sr * 5];
    for sample in &mut audio[(sr * 36 / 10)..(sr * 40 / 10)] {
        *sample = 0.002;
    }
    seg.append(&audio);
    assert!(seg.should_run_full_final_pass());

    let cut = seg
        .find_pause_commit_cut_index()
        .expect("should detect low-energy pause inside lookback window");
    assert!(
        cut >= sr * 36 / 10 && cut <= sr * 40 / 10,
        "pause cut {cut} expected inside [3.6s, 4.0s]"
    );

    seg.apply_commit(cut, "今天天气不错");
    assert_eq!(seg.committed_text(), "今天天气不错");
    assert_eq!(seg.window_start(), cut);

    // Continuous loud speech >= 7.5s triggers hard cap split even without silence.
    seg.reset();
    seg.append(&vec![0.2_f32; sr * 76 / 10]);
    let hard_cut = seg
        .find_pause_commit_cut_index()
        .expect("should trigger 7.5s hard cap");
    assert!(hard_cut > sr);

    // > 15s disables full final pass.
    seg.append(&vec![0.2_f32; sr * 8]);
    assert!(!seg.should_run_full_final_pass());

    // Unstable trailing punctuation stripping and clean boundary deduplication.
    assert_eq!(
        LookbackSegmenter::strip_unstable_trailing_punctuation("测试一下，。？！.,?! "),
        "测试一下"
    );
    assert_eq!(
        LookbackSegmenter::merge_committed_and_volatile("今天天气", "天气不错，"),
        "今天天气不错"
    );
    assert_eq!(
        LookbackSegmenter::merge_committed_and_volatile("hello", "world."),
        "hello world"
    );
    assert_eq!(LookbackSegmenter::join_segments("看", "看"), "看看");
}
