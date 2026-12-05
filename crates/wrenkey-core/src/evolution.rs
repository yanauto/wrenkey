use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row, TransactionBehavior};
use serde::Serialize;

use crate::models::{
    now_epoch_ms, ApplyMode, CorrectionHint, CorrectionPair, EditEndReason, EditEventRecord,
    EvolutionDecision, EvolutionOutcome, InsertionAnchor, LexiconRule, MatchKind,
    ObservedEditSession, Result, RuleStatus, TermKind, UtteranceRecord, WrenKeyError,
};
use crate::phonetics::{
    candidate_fuzzy_keys, char_kind, classify_term_kind, evaluate_pair, is_cjk, is_latin_or_digit,
    is_mutable_number_or_time_diff, normalize_wrong_surface, phonetic_skeleton, string_similarity,
    trigram_jaccard, DefaultMultilingualPhoneticMatcher, ScriptKind,
};
use crate::traits::{PhoneticMatcher, SelfEvolutionStore};

pub const CANDIDATE_EXPIRY_MS: i64 = 30 * 24 * 3600 * 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSpan {
    pub text: String,
    pub start: usize,
    pub end: usize,
    pub kind: ScriptKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedTermEdit {
    pub wrong_surface: String,
    pub correct_surface: String,
    pub phonetic_score: f64,
    pub match_kind: MatchKind,
    pub is_instant_active: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EditAnalysisResult {
    pub observed_span: String,
    pub anchor_status: String,
    pub lcs_ratio: f64,
    pub reject_reason: Option<String>,
    pub extracted_edits: Vec<ExtractedTermEdit>,
}

pub struct EditAnchorAndFilter;

impl EditAnchorAndFilter {
    /// Chat apps clear the input box immediately on Return. Preserve the last non-empty
    /// rolling snapshot captured before submit so real pre-send edits are not misread as deletions.
    pub fn effective_observed_text(session: &ObservedEditSession) -> &str {
        if session.end_reason == EditEndReason::ReturnPressed
            && session.final_observed_text.trim().is_empty()
            && !session.last_non_empty_observed_text.trim().is_empty()
        {
            return &session.last_non_empty_observed_text;
        }
        &session.final_observed_text
    }

    /// Splits mixed CJK/Latin/Punct/Space text into script-homogeneous runs, applying
    /// deterministic offline max-match segmentation on CJK runs so common words stay intact.
    pub fn script_safe_tokenize(s: &str) -> Vec<TokenSpan> {
        let chars: Vec<char> = s.chars().collect();
        let mut tokens = Vec::new();
        let mut i = 0usize;

        while i < chars.len() {
            let kind = char_kind(chars[i]);
            match kind {
                ScriptKind::Space | ScriptKind::Punct => {
                    tokens.push(TokenSpan {
                        text: chars[i].to_string(),
                        start: i,
                        end: i + 1,
                        kind,
                    });
                    i += 1;
                }
                ScriptKind::Latin => {
                    let mut j = i;
                    while j < chars.len() {
                        let ch = chars[j];
                        let k = char_kind(ch);
                        let is_joiner = matches!(ch, '.' | '-' | '+')
                            && j + 1 < chars.len()
                            && char_kind(chars[j + 1]) == ScriptKind::Latin;
                        if k == ScriptKind::Latin || is_joiner {
                            j += 1;
                        } else {
                            break;
                        }
                    }
                    tokens.push(TokenSpan {
                        text: chars[i..j].iter().collect(),
                        start: i,
                        end: j,
                        kind: ScriptKind::Latin,
                    });
                    i = j;
                }
                ScriptKind::Cjk => {
                    let mut j = i;
                    while j < chars.len() && char_kind(chars[j]) == ScriptKind::Cjk {
                        j += 1;
                    }
                    segment_cjk_run(&chars[i..j], i, &mut tokens);
                    i = j;
                }
            }
        }
        tokens
    }

    /// 3-tier anchor extraction:
    /// Tier 1: Progressive `ctx_before` suffix / `ctx_after` prefix matching near `insert_offset`.
    /// Tier 2: Gotoh affine-gap fitting alignment continuation stripping when `ctx_after` is empty.
    /// Tier 3: Fuzzy sliding-window trigram/LCS fallback within `insert_offset ± 500` (else `ANCHOR_LOST`).
    pub fn extract_aligned_span(
        inserted: &str,
        ctx_before: &str,
        ctx_after: &str,
        insert_offset: usize,
        observed: &str,
    ) -> (String, String) {
        if observed.is_empty() {
            return (String::new(), "EMPTY_OBSERVED".to_string());
        }
        let obs_chars: Vec<char> = observed.chars().collect();
        let ins_chars: Vec<char> = inserted.chars().collect();
        if ins_chars.is_empty() {
            return (observed.to_string(), "EMPTY_INSERTED".to_string());
        }

        let approx_char_offset = approximate_char_index(insert_offset, observed);

        // Tier 1A: Progressive suffixes of ctx_before (64 -> 32 -> 16 -> 8 -> 4).
        let mut start_idx = 0usize;
        let mut anchored_start = false;
        if ctx_before.is_empty() {
            anchored_start = true;
        } else {
            let cb_chars: Vec<char> = ctx_before.chars().collect();
            let mut tried = HashSet::new();
            for &target_len in &[64usize, 32, 16, 8, 4] {
                let suffix_len = target_len.min(cb_chars.len());
                if suffix_len == 0 || !tried.insert(suffix_len) {
                    continue;
                }
                let needle = &cb_chars[cb_chars.len() - suffix_len..];
                if let Some(match_end) =
                    closest_occurrence_end(needle, &obs_chars, approx_char_offset)
                {
                    start_idx = match_end;
                    anchored_start = true;
                    break;
                }
            }
        }

        // Tier 1B: Progressive prefixes of ctx_after (64 -> 32 -> 16 -> 8 -> 4).
        let mut end_idx = obs_chars.len();
        let mut anchored_end = false;
        if !ctx_after.is_empty() {
            let ca_chars: Vec<char> = ctx_after.chars().collect();
            let mut tried = HashSet::new();
            let search_min_start = if anchored_start { start_idx } else { 0 };
            for &target_len in &[64usize, 32, 16, 8, 4] {
                let pref_len = target_len.min(ca_chars.len());
                if pref_len == 0 || !tried.insert(pref_len) {
                    continue;
                }
                let needle = &ca_chars[..pref_len];
                if let Some(match_start) =
                    first_occurrence_start(needle, &obs_chars, search_min_start)
                {
                    end_idx = match_start;
                    anchored_end = true;
                    break;
                }
            }
        }

        // Tier 3: Fuzzy re-anchoring when ctx_before failed or boundaries inverted.
        if (!ctx_before.is_empty() && !anchored_start) || end_idx < start_idx {
            let Some((window_chars, _sim)) =
                locate_fuzzy_window(inserted, &ins_chars, &obs_chars, approx_char_offset)
            else {
                return (String::new(), "ANCHOR_LOST".to_string());
            };
            let aligned = strip_trailing_continuation(&ins_chars, &window_chars, false);
            return (
                aligned.into_iter().collect(),
                "FUZZY_REANCHORED".to_string(),
            );
        }

        let candidate = &obs_chars[start_idx..end_idx];
        if !anchored_end {
            let stripped = strip_trailing_continuation(&ins_chars, candidate, anchored_start);
            let status = if anchored_start { "ANCHORED" } else { "FUZZY" };
            return (stripped.into_iter().collect(), status.to_string());
        }

        (candidate.iter().collect(), "ANCHORED".to_string())
    }

    pub fn analyze(
        inserted: &str,
        ctx_before: &str,
        ctx_after: &str,
        insert_offset: usize,
        observed: &str,
    ) -> EditAnalysisResult {
        let default_matcher = DefaultMultilingualPhoneticMatcher::new();
        Self::analyze_with_matcher(
            inserted,
            ctx_before,
            ctx_after,
            insert_offset,
            observed,
            &default_matcher,
        )
    }

    pub fn analyze_with_matcher(
        inserted: &str,
        ctx_before: &str,
        ctx_after: &str,
        insert_offset: usize,
        observed: &str,
        matcher: &dyn PhoneticMatcher,
    ) -> EditAnalysisResult {
        let (s1_raw, anchor_status) =
            Self::extract_aligned_span(inserted, ctx_before, ctx_after, insert_offset, observed);

        if anchor_status == "ANCHOR_LOST" {
            return EditAnalysisResult {
                observed_span: String::new(),
                anchor_status,
                lcs_ratio: 0.0,
                reject_reason: Some("ANCHOR_LOST".to_string()),
                extracted_edits: Vec::new(),
            };
        }
        if s1_raw.is_empty() {
            return EditAnalysisResult {
                observed_span: String::new(),
                anchor_status,
                lcs_ratio: 0.0,
                reject_reason: Some("TOTAL_DELETION".to_string()),
                extracted_edits: Vec::new(),
            };
        }

        let norm0 = inserted.trim();
        let norm1 = s1_raw.trim();

        // Gate 1: NO_CHANGE
        if norm0 == norm1 {
            return EditAnalysisResult {
                observed_span: norm1.to_string(),
                anchor_status,
                lcs_ratio: 1.0,
                reject_reason: Some("NO_CHANGE".to_string()),
                extracted_edits: Vec::new(),
            };
        }

        let c0: Vec<char> = norm0.chars().collect();
        let c1: Vec<char> = norm1.chars().collect();
        let l0 = c0.len();
        let l1 = c1.len();

        // Gate 2: TOTAL_DELETION / NEAR_TOTAL_DELETION
        if l1 == 0 {
            return EditAnalysisResult {
                observed_span: norm1.to_string(),
                anchor_status,
                lcs_ratio: 0.0,
                reject_reason: Some("TOTAL_DELETION".to_string()),
                extracted_edits: Vec::new(),
            };
        }
        if l0 >= 4 && (l1 as f64) < (l0 as f64) * 0.35 {
            return EditAnalysisResult {
                observed_span: norm1.to_string(),
                anchor_status,
                lcs_ratio: compute_lcs_ratio(&c0, &c1),
                reject_reason: Some("NEAR_TOTAL_DELETION".to_string()),
                extracted_edits: Vec::new(),
            };
        }

        // Gate 3: LARGE_PASTE_OR_EXPANSION
        if l0 >= 4 && l1 > (l0 + 25).max((l0 as f64 * 2.2) as usize) {
            return EditAnalysisResult {
                observed_span: norm1.to_string(),
                anchor_status,
                lcs_ratio: compute_lcs_ratio(&c0, &c1),
                reject_reason: Some("LARGE_PASTE_OR_EXPANSION".to_string()),
                extracted_edits: Vec::new(),
            };
        }

        // Gate 4: PUNCT_ONLY (strip punctuation WITHOUT folding ASCII case or internal spaces!)
        let no_punct0: String = norm0
            .chars()
            .filter(|&c| char_kind(c) != ScriptKind::Punct)
            .collect();
        let no_punct1: String = norm1
            .chars()
            .filter(|&c| char_kind(c) != ScriptKind::Punct)
            .collect();
        if no_punct0 == no_punct1 {
            return EditAnalysisResult {
                observed_span: norm1.to_string(),
                anchor_status,
                lcs_ratio: compute_lcs_ratio(&c0, &c1),
                reject_reason: Some("PUNCT_ONLY".to_string()),
                extracted_edits: Vec::new(),
            };
        }

        // Character-level LCS table & ratio
        let mut dp = vec![vec![0usize; l1 + 1]; l0 + 1];
        for i in (0..l0).rev() {
            for j in (0..l1).rev() {
                dp[i][j] = if c0[i] == c1[j] {
                    1 + dp[i + 1][j + 1]
                } else {
                    dp[i + 1][j].max(dp[i][j + 1])
                };
            }
        }
        let lcs_len = dp[0][0];
        let lcs_ratio = (2 * lcs_len) as f64 / (l0 + l1) as f64;

        #[derive(Debug, Clone, Copy)]
        struct DiffChunk {
            w_start: usize,
            w_end: usize,
            r_start: usize,
            r_end: usize,
        }

        let mut raw_chunks = Vec::new();
        let mut i = 0usize;
        let mut j = 0usize;
        while i < l0 || j < l1 {
            if i < l0 && j < l1 && c0[i] == c1[j] {
                i += 1;
                j += 1;
            } else {
                let ws = i;
                let rs = j;
                while i < l0 || j < l1 {
                    if i < l0 && j < l1 && c0[i] == c1[j] {
                        break;
                    }
                    if i < l0 && (j == l1 || dp[i + 1][j] >= dp[i][j + 1]) {
                        i += 1;
                    } else {
                        j += 1;
                    }
                }
                raw_chunks.push(DiffChunk {
                    w_start: ws,
                    w_end: i,
                    r_start: rs,
                    r_end: j,
                });
            }
        }

        // Merge diff chunks inside the same Latin/spacing expression (e.g. `swift ui` -> `SwiftUI`).
        let mut merged: Vec<DiffChunk> = Vec::new();
        for ch in raw_chunks {
            if let Some(last) = merged.last_mut() {
                let gap0 = ch.w_start.saturating_sub(last.w_end);
                let gap1 = ch.r_start.saturating_sub(last.r_end);
                if ch.w_start >= last.w_end && ch.r_start >= last.r_end && gap0 <= 6 && gap1 <= 6 {
                    let is_inside_latin_term = c0[last.w_end..ch.w_start]
                        .iter()
                        .all(|&c| matches!(char_kind(c), ScriptKind::Latin | ScriptKind::Space));
                    if is_inside_latin_term {
                        last.w_end = ch.w_end;
                        last.r_end = ch.r_end;
                        continue;
                    }
                }
            }
            merged.push(ch);
        }

        // Drop pure punctuation diff chunks.
        let meaningful_chunks: Vec<DiffChunk> = merged
            .into_iter()
            .filter(|ch| {
                let w: String = c0[ch.w_start..ch.w_end].iter().collect();
                let r: String = c1[ch.r_start..ch.r_end].iter().collect();
                let w_all_punct = w.trim().chars().all(|c| char_kind(c) == ScriptKind::Punct);
                let r_all_punct = r.trim().chars().all(|c| char_kind(c) == ScriptKind::Punct);
                !(w_all_punct && r_all_punct)
            })
            .collect();

        if meaningful_chunks.is_empty() {
            return EditAnalysisResult {
                observed_span: norm1.to_string(),
                anchor_status,
                lcs_ratio,
                reject_reason: Some("PUNCT_ONLY".to_string()),
                extracted_edits: Vec::new(),
            };
        }

        // Gate 5: SCATTERED_REWRITE & Gate 6: WHOLE_SENTENCE_REWRITE
        if l0 >= 6 {
            let max_spans = (l0 / 10).max(2);
            if meaningful_chunks.len() > max_spans {
                return EditAnalysisResult {
                    observed_span: norm1.to_string(),
                    anchor_status,
                    lcs_ratio,
                    reject_reason: Some("SCATTERED_REWRITE".to_string()),
                    extracted_edits: Vec::new(),
                };
            }
            if lcs_ratio < 0.45 && meaningful_chunks.len() != 1 {
                return EditAnalysisResult {
                    observed_span: norm1.to_string(),
                    anchor_status,
                    lcs_ratio,
                    reject_reason: Some("WHOLE_SENTENCE_REWRITE".to_string()),
                    extracted_edits: Vec::new(),
                };
            }
        }

        // Gate 8: Script-safe tokenization for word boundary expansion.
        let toks0 = Self::script_safe_tokenize(norm0);
        let toks1 = Self::script_safe_tokenize(norm1);

        let mut edits = Vec::new();
        let mut saw_blocked_mutable = false;
        let mut saw_clause_only = false;

        for ch in meaningful_chunks {
            let mut ws = ch.w_start;
            let mut we = ch.w_end;
            let mut rs = ch.r_start;
            let mut re = ch.r_end;

            // Gate 7: PURE_CLAUSE_INSERT_DELETE (preserving Latin token repair like Swift -> SwiftUI).
            if ws == we || rs == re {
                let touches_latin = (ws > 0 && char_kind(c0[ws - 1]) == ScriptKind::Latin)
                    || (we < l0 && char_kind(c0[we]) == ScriptKind::Latin)
                    || (rs > 0 && char_kind(c1[rs - 1]) == ScriptKind::Latin)
                    || (re < l1 && char_kind(c1[re]) == ScriptKind::Latin);
                if !touches_latin {
                    saw_clause_only = true;
                    continue;
                }
                if ws > 0 && char_kind(c0[ws - 1]) == ScriptKind::Latin {
                    ws -= 1;
                    rs = rs.saturating_sub(1);
                } else if we < l0 && char_kind(c0[we]) == ScriptKind::Latin {
                    we += 1;
                    re = (re + 1).min(l1);
                }
            }

            // Expand to enclosing word tokens symmetrically across S0 and S1.
            let (ws1, we1) = expand_to_token_bounds(ws, we, &toks0);
            let (rs1, re1) = expand_to_token_bounds(rs, re, &toks1);
            let left_delta = (ws.saturating_sub(ws1)).max(rs.saturating_sub(rs1));
            let right_delta = (we1.saturating_sub(we)).max(re1.saturating_sub(re));
            ws = ws.saturating_sub(left_delta);
            rs = rs.saturating_sub(left_delta);
            we = (we + right_delta).min(l0);
            re = (re + right_delta).min(l1);

            // Gate 8B: Never learn bare 1-char CJK global rules; expand to 1 adjacent non-stop CJK char.
            let mut w_str: String = c0[ws..we].iter().collect::<String>().trim().to_string();
            let mut r_str: String = c1[rs..re].iter().collect::<String>().trim().to_string();
            if w_str.chars().count() == 1 && r_str.chars().count() == 1 {
                let wc = w_str.chars().next().unwrap();
                let rc = r_str.chars().next().unwrap();
                if is_cjk(wc) && is_cjk(rc) {
                    let can_right = we < l0
                        && re < l1
                        && c0[we] == c1[re]
                        && is_cjk(c0[we])
                        && !is_cjk_stop_char(c0[we]);
                    let can_left = ws > 0
                        && rs > 0
                        && c0[ws - 1] == c1[rs - 1]
                        && is_cjk(c0[ws - 1])
                        && !is_cjk_stop_char(c0[ws - 1]);

                    // Prefer merging with an orphan 1-char token or surname rather than slicing a multi-char word.
                    if can_left && can_right {
                        let left_standalone = is_standalone_single_char_token(ws - 1, &toks0);
                        let right_standalone = is_standalone_single_char_token(we, &toks0);
                        if left_standalone && !right_standalone {
                            ws -= 1;
                            rs -= 1;
                        } else if right_standalone && !left_standalone {
                            we += 1;
                            re += 1;
                        } else if is_common_chinese_surname(c0[ws - 1]) {
                            ws -= 1;
                            rs -= 1;
                        } else {
                            we += 1;
                            re += 1;
                        }
                    } else if can_right {
                        we += 1;
                        re += 1;
                    } else if can_left {
                        ws -= 1;
                        rs -= 1;
                    } else {
                        continue;
                    }
                    w_str = c0[ws..we].iter().collect::<String>().trim().to_string();
                    r_str = c1[rs..re].iter().collect::<String>().trim().to_string();
                }
            }

            w_str = trim_edge_punctuation(&w_str).to_string();
            r_str = trim_edge_punctuation(&r_str).to_string();
            if w_str.is_empty() || r_str.is_empty() || w_str == r_str {
                continue;
            }

            // Gate 10: Span length cap
            if w_str.chars().count() > 16 || r_str.chars().count() > 32 {
                continue;
            }

            // Gate 9: Mutable numeral/time/weekday blacklist + offline phonetic scoring
            if is_mutable_number_or_time_diff(&w_str, &r_str) {
                saw_blocked_mutable = true;
                continue;
            }

            let eval = evaluate_pair(&w_str, &r_str);
            if eval.blocked {
                saw_blocked_mutable = true;
                continue;
            }
            let score = if matcher.id() == "default_multilingual" {
                eval.score
            } else {
                matcher.similarity_score(&w_str, &r_str)
            };

            // Short or low-LCS utterances MUST pass strong phonetic/orthographic evidence gate.
            if (l0 <= 6 || lcs_ratio < 0.45) && score < 0.55 {
                let reason = if l0 >= 6 {
                    "WHOLE_SENTENCE_REWRITE"
                } else {
                    "LOW_PHONETIC_REWRITE"
                };
                return EditAnalysisResult {
                    observed_span: norm1.to_string(),
                    anchor_status,
                    lcs_ratio,
                    reject_reason: Some(reason.to_string()),
                    extracted_edits: Vec::new(),
                };
            }

            if score >= 0.55 {
                edits.push(ExtractedTermEdit {
                    wrong_surface: w_str,
                    correct_surface: r_str,
                    phonetic_score: score,
                    match_kind: eval.match_kind,
                    is_instant_active: true,
                });
            } else if lcs_ratio >= 0.60 && w_str.chars().count() <= 6 && r_str.chars().count() <= 12
            {
                edits.push(ExtractedTermEdit {
                    wrong_surface: w_str,
                    correct_surface: r_str,
                    phonetic_score: score,
                    match_kind: MatchKind::Contextual,
                    is_instant_active: false,
                });
            }
        }

        if edits.is_empty() {
            let reason = if saw_blocked_mutable {
                "MUTABLE_ENTITY_BLOCKED"
            } else if saw_clause_only {
                "PURE_CLAUSE_INSERT_DELETE"
            } else {
                "NO_VALID_TERM_PAIR"
            };
            return EditAnalysisResult {
                observed_span: norm1.to_string(),
                anchor_status,
                lcs_ratio,
                reject_reason: Some(reason.to_string()),
                extracted_edits: Vec::new(),
            };
        }

        EditAnalysisResult {
            observed_span: norm1.to_string(),
            anchor_status,
            lcs_ratio,
            reject_reason: None,
            extracted_edits: edits,
        }
    }
}

/// Complete cross-platform SQLite WAL self-evolution engine.
pub struct SqliteEvolutionEngine {
    conn: Mutex<Connection>,
    db_path: Option<PathBuf>,
    matcher: Arc<dyn PhoneticMatcher>,
}

pub type SqliteEvolutionStore = SqliteEvolutionEngine;

impl std::fmt::Debug for SqliteEvolutionEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteEvolutionEngine")
            .field("db_path", &self.db_path)
            .field("matcher", &self.matcher.id())
            .finish()
    }
}

impl SqliteEvolutionEngine {
    pub fn open(db_path: &Path) -> Result<Self> {
        Self::open_with_matcher(db_path, Arc::new(DefaultMultilingualPhoneticMatcher::new()))
    }

    pub fn open_with_matcher(db_path: &Path, matcher: Arc<dyn PhoneticMatcher>) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent)?;
                set_private_permissions(parent, true)?;
            }
        }

        let conn = Connection::open(db_path)?;
        set_private_permissions(db_path, false)?;
        configure_connection(&conn, true)?;
        create_schema(&conn)?;
        set_private_permissions(db_path, false)?;

        Ok(Self {
            conn: Mutex::new(conn),
            db_path: Some(db_path.to_path_buf()),
            matcher,
        })
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::open_in_memory_with_matcher(Arc::new(DefaultMultilingualPhoneticMatcher::new()))
    }

    pub fn open_in_memory_with_matcher(matcher: Arc<dyn PhoneticMatcher>) -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        configure_connection(&conn, false)?;
        create_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
            db_path: None,
            matcher,
        })
    }

    pub fn db_path(&self) -> Option<&Path> {
        self.db_path.as_deref()
    }

    pub fn purge_expired_candidates(&self, now_ms: i64) -> Result<usize> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let deleted = expire_stale_candidates(&tx, now_ms - CANDIDATE_EXPIRY_MS)?;
        tx.commit()?;
        Ok(deleted)
    }

    fn lock_conn(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|_| WrenKeyError::InvalidState("SQLite connection mutex poisoned".to_string()))
    }
}

impl SelfEvolutionStore for SqliteEvolutionEngine {
    fn record_utterance(&self, anchor: &InsertionAnchor) -> Result<()> {
        let conn = self.lock_conn()?;
        upsert_utterance(&conn, anchor, false)
    }

    fn process_observed_edit(&self, session: &ObservedEditSession) -> Result<EvolutionOutcome> {
        let now_ms = session.observed_at_ms;
        let effective_observed = EditAnchorAndFilter::effective_observed_text(session);

        let primary = EditAnchorAndFilter::analyze_with_matcher(
            &session.anchor.inserted_text,
            &session.anchor.context_before,
            &session.anchor.context_after,
            session.anchor.insert_offset,
            effective_observed,
            self.matcher.as_ref(),
        );

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        // Ensure FK integrity even when process_observed_edit is invoked directly in tests.
        upsert_utterance(&tx, &session.anchor, true)?;

        // Expire unconfirmed 2-shot candidates older than 30 days.
        let _ = expire_stale_candidates(&tx, now_ms - CANDIDATE_EXPIRY_MS)?;

        // Step 1: Detect reversions against rules applied in this utterance (prevents ping-pong).
        let mut reverted_pair_ids = Vec::new();
        let mut reverted_keys = HashSet::new();
        if !session.anchor.applied_rule_ids.is_empty() && !primary.observed_span.is_empty() {
            let applied_pairs =
                fetch_pairs_matching_ids_or_rule_ids(&tx, &session.anchor.applied_rule_ids)?;
            for pair in applied_pairs {
                if is_reversion(&pair, &session.anchor.inserted_text, &primary.observed_span) {
                    record_pair_reversion(&tx, pair.id, now_ms)?;
                    reverted_pair_ids.push(pair.id);
                    reverted_keys.insert(format!(
                        "{}=>{}",
                        normalize_wrong_surface(&pair.correct_surface),
                        normalize_wrong_surface(&pair.wrong_surface)
                    ));
                }
            }
        }

        let mut candidate_edits: Vec<ExtractedTermEdit> = primary
            .extracted_edits
            .iter()
            .filter(|edit| {
                let key = format!(
                    "{}=>{}",
                    normalize_wrong_surface(&edit.wrong_surface),
                    normalize_wrong_surface(&edit.correct_surface)
                );
                !reverted_keys.contains(&key)
            })
            .cloned()
            .collect();

        // Step 2: Dual-source learning against raw_asr_text when ASR differed from LLM-polished text.
        if !primary.observed_span.is_empty()
            && !session.anchor.raw_asr_text.is_empty()
            && session.anchor.raw_asr_text != session.anchor.inserted_text
            && !candidate_edits.is_empty()
        {
            let allowed_rights: HashSet<String> = candidate_edits
                .iter()
                .map(|e| e.correct_surface.clone())
                .collect();
            let raw_analysis = EditAnchorAndFilter::analyze_with_matcher(
                &session.anchor.raw_asr_text,
                "",
                "",
                0,
                &primary.observed_span,
                self.matcher.as_ref(),
            );
            let mut existing_keys: HashSet<String> = candidate_edits
                .iter()
                .map(|e| {
                    format!(
                        "{}=>{}",
                        normalize_wrong_surface(&e.wrong_surface),
                        e.correct_surface
                    )
                })
                .collect();
            for raw_edit in raw_analysis.extracted_edits {
                if !allowed_rights.contains(&raw_edit.correct_surface) {
                    continue;
                }
                let key = format!(
                    "{}=>{}",
                    normalize_wrong_surface(&raw_edit.wrong_surface),
                    raw_edit.correct_surface
                );
                let rev_key = format!(
                    "{}=>{}",
                    normalize_wrong_surface(&raw_edit.wrong_surface),
                    normalize_wrong_surface(&raw_edit.correct_surface)
                );
                if !existing_keys.contains(&key) && !reverted_keys.contains(&rev_key) {
                    existing_keys.insert(key);
                    candidate_edits.push(raw_edit);
                }
            }
        }

        // Step 3: Persist learned rules & correction pairs atomically.
        let mut learned_pairs = Vec::new();
        for edit in candidate_edits {
            let rule_status = if edit.is_instant_active {
                RuleStatus::Active
            } else {
                RuleStatus::Candidate
            };
            let (initial_mode, initial_conf) = if edit.is_instant_active {
                if should_use_deterministic_mode(&edit) {
                    (ApplyMode::Deterministic, 0.90)
                } else {
                    (ApplyMode::LlmHint, 0.80)
                }
            } else {
                (ApplyMode::Candidate, 0.35)
            };

            let rule = upsert_lexicon_rule(
                &tx,
                self.matcher.as_ref(),
                &edit.correct_surface,
                rule_status,
                false,
                if edit.is_instant_active { 1.2 } else { 0.8 },
                now_ms,
            )?;
            let pair = upsert_correction_pair(
                &tx,
                self.matcher.as_ref(),
                rule.id,
                &edit.wrong_surface,
                &edit.correct_surface,
                edit.match_kind,
                edit.phonetic_score,
                initial_mode,
                initial_conf,
                "",
                false,
                now_ms,
            )?;
            learned_pairs.push(pair);
        }

        let (decision, reject_reason) = if !learned_pairs.is_empty() {
            (EvolutionDecision::Learned, None)
        } else if !reverted_pair_ids.is_empty() {
            (EvolutionDecision::Reverted, None)
        } else {
            (
                EvolutionDecision::Rejected,
                Some(
                    primary
                        .reject_reason
                        .clone()
                        .unwrap_or_else(|| "NO_VALID_TERM_PAIR".to_string()),
                ),
            )
        };

        let pairs_json = encode_extracted_pairs_json(&learned_pairs);
        insert_edit_event(
            &tx,
            &EditEventRecord {
                id: 0,
                utterance_id: session.anchor.utterance_id.clone(),
                observed_at_ms: now_ms,
                end_reason: session.end_reason,
                observed_span: primary.observed_span.clone(),
                lcs_ratio: primary.lcs_ratio,
                decision,
                reject_reason: reject_reason.clone(),
                extracted_pairs_json: pairs_json,
            },
        )?;

        tx.commit()?;

        Ok(EvolutionOutcome {
            decision,
            reject_reason,
            learned_pairs,
            reverted_pair_ids,
            lcs_ratio: primary.lcs_ratio,
            observed_span: primary.observed_span,
        })
    }

    fn export_asr_hotwords(&self, limit: usize) -> Result<Vec<String>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = self.lock_conn()?;
        let mut active_rules = fetch_active_rules(&conn)?;
        active_rules.sort_by(|lhs, rhs| {
            let sl = asr_hotword_score(lhs);
            let sr = asr_hotword_score(rhs);
            if (sl - sr).abs() > 1e-9 {
                sr.total_cmp(&sl)
            } else if lhs.updated_at_ms != rhs.updated_at_ms {
                rhs.updated_at_ms.cmp(&lhs.updated_at_ms)
            } else {
                lhs.id.cmp(&rhs.id)
            }
        });
        Ok(active_rules
            .into_iter()
            .take(limit)
            .map(|r| r.canonical_term)
            .collect())
    }

    fn apply_deterministic_prematch(
        &self,
        text: &str,
        app_bundle_id: Option<&str>,
    ) -> Result<(String, Vec<i64>)> {
        if text.is_empty() {
            return Ok((String::new(), Vec::new()));
        }
        let now_ms = now_epoch_ms();
        let conn = self.lock_conn()?;
        let mut pairs = fetch_pairs(&conn, &[ApplyMode::Deterministic], app_bundle_id)?;
        if pairs.is_empty() {
            return Ok((text.to_string(), Vec::new()));
        }

        // Longest wrong_surface first (app-scoped before global on ties) so longer terms win.
        pairs.sort_by(|a, b| {
            let len_a = a.wrong_surface.chars().count();
            let len_b = b.wrong_surface.chars().count();
            if len_a != len_b {
                return len_b.cmp(&len_a);
            }
            if a.app_scope.is_empty() != b.app_scope.is_empty() {
                return a.app_scope.is_empty().cmp(&b.app_scope.is_empty());
            }
            b.confidence.total_cmp(&a.confidence)
        });

        let mut current = text.to_string();
        let mut applied_ids = Vec::new();
        for pair in pairs {
            if pair.wrong_surface.is_empty() {
                continue;
            }
            let (replaced, did_replace) =
                replace_deterministic(&current, &pair.wrong_surface, &pair.correct_surface);
            if did_replace {
                current = replaced;
                applied_ids.push(pair.id);
                record_pair_applied(&conn, pair.id, pair.rule_id, now_ms)?;
            }
        }
        Ok((current, applied_ids))
    }

    fn retrieve_llm_hints(
        &self,
        text: &str,
        app_bundle_id: Option<&str>,
        limit: usize,
    ) -> Result<Vec<CorrectionHint>> {
        if text.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }

        let (pairs, rules_by_id) = {
            let conn = self.lock_conn()?;
            let ps = fetch_pairs(
                &conn,
                &[ApplyMode::LlmHint, ApplyMode::Deterministic],
                app_bundle_id,
            )?;
            let rs = fetch_active_rules(&conn)?;
            let map: HashMap<i64, LexiconRule> = rs.into_iter().map(|r| (r.id, r)).collect();
            (ps, map)
        };
        if pairs.is_empty() {
            return Ok(Vec::new());
        }

        let text_lower = text.to_lowercase();
        let text_compact = text_lower.replace(' ', "");
        let tokens = EditAnchorAndFilter::script_safe_tokenize(text);

        // Precompute 2..=5 CJK sliding-window fuzzy-pinyin keys and 2..=6 skeletons.
        let chars: Vec<char> = text.chars().collect();
        let mut window_fuzzy_keys = HashSet::new();
        let mut window_skeletons = Vec::new();

        let mut i = 0usize;
        while i < chars.len() {
            if is_cjk(chars[i]) {
                let mut j = i;
                while j < chars.len() && is_cjk(chars[j]) {
                    j += 1;
                }
                let run = &chars[i..j];
                let max_win = run.len().min(6);
                if max_win >= 2 {
                    for win_len in 2..=max_win {
                        for start in 0..=(run.len() - win_len) {
                            let seg: String = run[start..start + win_len].iter().collect();
                            if win_len <= 5 {
                                for key in candidate_fuzzy_keys(&seg) {
                                    window_fuzzy_keys.insert(key);
                                }
                            }
                            let sk = phonetic_skeleton(&seg);
                            if sk.len() >= 3 {
                                window_skeletons.push(sk);
                            }
                        }
                    }
                }
                i = j;
            } else {
                i += 1;
            }
        }

        let latin_skeletons: Vec<String> = tokens
            .iter()
            .filter(|t| t.kind == ScriptKind::Latin && t.text.chars().count() >= 2)
            .map(|t| phonetic_skeleton(&t.text))
            .filter(|sk| sk.len() >= 2)
            .collect();

        let mut matched = Vec::new();
        let mut seen_keys = HashSet::new();

        for pair in pairs {
            let Some(rule) = rules_by_id.get(&pair.rule_id) else {
                continue;
            };
            if rule.status != RuleStatus::Active {
                continue;
            }

            let score = compute_hint_match_score(
                &pair,
                rule,
                &text_lower,
                &text_compact,
                &window_fuzzy_keys,
                &window_skeletons,
                &latin_skeletons,
            );
            if score < 0.65 {
                continue;
            }

            let dedup = format!("{}=>{}", pair.wrong_surface_norm, pair.correct_surface);
            if !seen_keys.insert(dedup) {
                continue;
            }

            matched.push(CorrectionHint {
                pair_id: pair.id,
                rule_id: pair.rule_id,
                wrong_surface: pair.wrong_surface,
                correct_surface: pair.correct_surface,
                confidence: pair.confidence,
                match_score: score,
                app_scope: pair.app_scope,
            });
        }

        matched.sort_by(|lhs, rhs| {
            let sl = lhs.match_score * lhs.confidence;
            let sr = rhs.match_score * rhs.confidence;
            if (sl - sr).abs() > 1e-9 {
                sr.total_cmp(&sl)
            } else {
                lhs.pair_id.cmp(&rhs.pair_id)
            }
        });
        matched.truncate(limit);
        Ok(matched)
    }

    fn list_rules(&self) -> Result<Vec<LexiconRule>> {
        let conn = self.lock_conn()?;
        list_rules_sql(&conn)
    }

    fn list_correction_pairs(&self) -> Result<Vec<CorrectionPair>> {
        let conn = self.lock_conn()?;
        list_correction_pairs_sql(&conn)
    }

    fn list_recent_utterances(&self, limit: usize) -> Result<Vec<UtteranceRecord>> {
        let conn = self.lock_conn()?;
        list_recent_utterances_sql(&conn, limit)
    }

    fn list_recent_edit_events(&self, limit: usize) -> Result<Vec<EditEventRecord>> {
        let conn = self.lock_conn()?;
        list_recent_edit_events_sql(&conn, limit)
    }

    fn add_manual_rule(&self, wrong: &str, correct: &str, pinned: bool) -> Result<()> {
        let w = wrong.trim();
        let r = correct.trim();
        if r.is_empty() {
            return Ok(());
        }

        let now_ms = now_epoch_ms();
        let eval = if w.is_empty() {
            crate::phonetics::PairPhoneticEvaluation::new(1.0, MatchKind::Manual, false)
        } else {
            evaluate_pair(w, r)
        };

        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let rule = upsert_lexicon_rule(
            &tx,
            self.matcher.as_ref(),
            r,
            RuleStatus::Active,
            pinned,
            if pinned { 2.5 } else { 1.5 },
            now_ms,
        )?;

        if !w.is_empty() && w != r {
            let mode = if pinned
                || matches!(
                    eval.match_kind,
                    MatchKind::CasingSpacing | MatchKind::CrossScript
                ) {
                ApplyMode::Deterministic
            } else {
                ApplyMode::LlmHint
            };
            let _ = upsert_correction_pair(
                &tx,
                self.matcher.as_ref(),
                rule.id,
                w,
                r,
                MatchKind::Manual,
                eval.score.max(0.8),
                mode,
                if pinned { 1.0 } else { 0.9 },
                "",
                pinned,
                now_ms,
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    fn set_pair_status(&self, id: i64, mode: ApplyMode) -> Result<()> {
        let now_ms = now_epoch_ms();
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        set_pair_status_sql(&tx, id, mode, now_ms)?;
        tx.commit()?;
        Ok(())
    }

    fn delete_pair(&self, id: i64) -> Result<()> {
        let mut conn = self.lock_conn()?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        delete_pair_sql(&tx, id)?;
        tx.commit()?;
        Ok(())
    }

    fn checkpoint(&self) -> Result<()> {
        let conn = self.lock_conn()?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Alignment, Tokenization & Filtering Helpers
// ---------------------------------------------------------------------------

fn common_cjk_words() -> &'static HashSet<&'static str> {
    static WORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    WORDS.get_or_init(|| {
        const LEXICON: &[&str] = &[
            // Core verbs, nouns, adverbs, and frequent 2-4 char words for deterministic CJK boundaries
            "一个",
            "一下",
            "一起",
            "一致",
            "一样",
            "一直",
            "一般",
            "一会儿",
            "上面",
            "下面",
            "里面",
            "外面",
            "前面",
            "后面",
            "中间",
            "旁边",
            "今天",
            "明天",
            "昨天",
            "后天",
            "前天",
            "上午",
            "下午",
            "晚上",
            "早上",
            "中午",
            "凌晨",
            "傍晚",
            "周一",
            "周二",
            "周三",
            "周四",
            "周五",
            "周六",
            "周日",
            "周天",
            "星期一",
            "星期二",
            "星期三",
            "星期四",
            "星期五",
            "星期六",
            "星期日",
            "星期天",
            "礼拜一",
            "礼拜二",
            "礼拜三",
            "礼拜四",
            "礼拜五",
            "礼拜六",
            "礼拜日",
            "礼拜天",
            "本周",
            "下周",
            "上周",
            "本月",
            "下月",
            "上月",
            "今年",
            "明年",
            "去年",
            "我们",
            "你们",
            "他们",
            "她们",
            "咱们",
            "大家",
            "自己",
            "别人",
            "这个",
            "那个",
            "这些",
            "那些",
            "什么",
            "怎么",
            "为什么",
            "这里",
            "那里",
            "没有",
            "不是",
            "就是",
            "还是",
            "或者",
            "因为",
            "所以",
            "但是",
            "如果",
            "虽然",
            "然后",
            "不过",
            "正在",
            "已经",
            "可以",
            "需要",
            "应该",
            "能够",
            "想要",
            "希望",
            "必须",
            "可能",
            "大概",
            "其实",
            "非常",
            "很多",
            "大量",
            "全部",
            "所有",
            "部分",
            "主要",
            "核心",
            "基础",
            "高级",
            "默认",
            "自动",
            "手动",
            "开始",
            "结束",
            "完成",
            "准备",
            "确认",
            "继续",
            "保持",
            "保留",
            "删除",
            "新增",
            "修改",
            "更新",
            "打开",
            "关闭",
            "启动",
            "停止",
            "重启",
            "安装",
            "卸载",
            "部署",
            "迁移",
            "发布",
            "上线",
            "发版",
            "看看",
            "检查",
            "验证",
            "测试",
            "评审",
            "讨论",
            "评估",
            "分析",
            "整理",
            "清理",
            "回收",
            "优化",
            "修复",
            "重构",
            "实现",
            "支持",
            "兼容",
            "替换",
            "转换",
            "同步",
            "异步",
            "搜索",
            "过滤",
            "排序",
            "查看",
            "编辑",
            "记录",
            "统计",
            "监控",
            "告警",
            "提交",
            "运行",
            "执行",
            "调用",
            "编译",
            "构建",
            "打包",
            "复制",
            "粘贴",
            "进来",
            "起来",
            "下去",
            "出来",
            "过来",
            "过去",
            "回来",
            "回去",
            "本地",
            "银行",
            "音乐",
            "重复",
            "行业",
            "长度",
            "调整",
            "处理",
            "便宜",
            "软件",
            "硬件",
            "服务",
            "服务端",
            "客户端",
            "功能",
            "系统",
            "平台",
            "应用",
            "工具",
            "项目",
            "产品",
            "方案",
            "设计",
            "架构",
            "代码",
            "脚本",
            "程序",
            "接口",
            "模块",
            "组件",
            "文档",
            "文件",
            "目录",
            "路径",
            "配置",
            "环境",
            "版本",
            "数据",
            "数据库",
            "缓存",
            "内存",
            "磁盘",
            "网络",
            "进程",
            "线程",
            "协程",
            "后台",
            "前台",
            "桌面",
            "窗口",
            "语音",
            "文本",
            "输入",
            "输入法",
            "语音输入",
            "识别",
            "模型",
            "推理",
            "词库",
            "热词",
            "规则",
            "纠正",
            "自进化",
            "延迟",
            "性能",
            "基准",
            "速度",
            "占用",
            "策略",
            "机制",
            "集群",
            "流水线",
            "日志",
            "堆栈",
            "报错",
            "异常",
            "错误",
            "超时",
            "时间",
            "小时",
            "分钟",
            "待会儿",
            "刚才",
            "顺便",
            "目前",
            "现在",
            "以前",
            "以后",
            "之后",
            "之前",
            "安全",
            "权限",
            "隐私",
            "离线",
            "本地语音",
            "实时",
            "流式",
            "局部",
            "全局",
            "焦点",
            "光标",
            "键盘",
            "快捷键",
            "剪贴板",
            "麦克风",
            "音频",
            "录音",
            "消息",
            "通知",
            "会议",
            "会议室",
            "周会",
            "例会",
            "排期",
            "排期表",
            "急事",
            "报销",
            "报销单",
            "公司",
            "出差",
            "笔记",
            "界面",
            "页面",
            "网页",
            "历史",
            "历史记录",
            "内容",
            "信息",
            "情况",
            "问题",
            "结果",
            "效果",
            "体验",
            "状态",
            "天气",
            "不错",
            "公园",
            "散步",
            "咖啡",
            "午饭",
            "苹果",
            "香蕉",
            "面条",
            "火锅",
            "高铁",
            "高铁票",
            "机票",
            "火车",
            "地铁",
            "酒店",
            "上海",
            "北京",
            "杭州",
            "深圳",
            "广州",
            "成都",
            "南京",
            "武汉",
            "西安",
            "苏州",
            "重庆",
            "天津",
            "品牌",
            "旗舰",
            "旗舰店",
            "工作",
            "学习",
            "生活",
            "朋友",
            "同事",
            "老师",
            "同学",
            "工程",
            "工程师",
            "技术",
            "参加",
            "正常",
            "失败",
            "成功",
            "通过",
            "拒绝",
            "忽略",
            "无关",
            "简单",
            "复杂",
            "自定义",
        ];
        LEXICON.iter().copied().collect()
    })
}

fn segment_cjk_run(run: &[char], base_offset: usize, tokens: &mut Vec<TokenSpan>) {
    let dict = common_cjk_words();
    let mut idx = 0usize;
    while idx < run.len() {
        let max_len = (run.len() - idx).min(4);
        let mut matched_len = 0usize;
        for len in (2..=max_len).rev() {
            let candidate: String = run[idx..idx + len].iter().collect();
            if dict.contains(candidate.as_str()) {
                tokens.push(TokenSpan {
                    text: candidate,
                    start: base_offset + idx,
                    end: base_offset + idx + len,
                    kind: ScriptKind::Cjk,
                });
                matched_len = len;
                break;
            }
        }
        if matched_len > 0 {
            idx += matched_len;
        } else {
            tokens.push(TokenSpan {
                text: run[idx].to_string(),
                start: base_offset + idx,
                end: base_offset + idx + 1,
                kind: ScriptKind::Cjk,
            });
            idx += 1;
        }
    }
}

fn is_cjk_stop_char(c: char) -> bool {
    const STOPS: &str =
        "的了在是我你他她它这那一个个把被给用去来说看想要会能都很也就要和与或但而因所上下里中前后到从对向于着过吗呢吧啊嗯呃哦";
    STOPS.contains(c)
}

fn is_common_chinese_surname(c: char) -> bool {
    const SURNAMES: &str =
        "李王张刘陈杨赵黄周吴徐孙胡朱高林何郭马罗梁宋郑谢韩唐冯于董萧程曹袁邓许傅沈曾彭吕苏卢蒋蔡贾丁魏薛叶阎余潘杜戴夏钟汪田任姜范方石姚谭廖邹熊金陆郝孔白崔康毛邱秦江史顾侯邵孟龙万段雷钱汤尹黎易常武乔贺赖龚文";
    SURNAMES.contains(c)
}

fn is_clause_delimiter(c: char) -> bool {
    matches!(
        c,
        '，' | '。' | '！' | '？' | '；' | ',' | '.' | '!' | '?' | ';' | ':' | '\n' | '\r'
    )
}

fn trim_edge_punctuation(s: &str) -> &str {
    const EDGE_PUNCT: &[char] = &[
        '，', '。', '！', '？', '；', ',', '.', '!', '?', ';', ':', '、', '（', '）', '(', ')',
        '【', '】', '[', ']', '"', '\'', '“', '”', '‘', '’', ' ', '\t', '\n', '\r',
    ];
    s.trim_matches(EDGE_PUNCT)
}

fn is_standalone_single_char_token(index: usize, tokens: &[TokenSpan]) -> bool {
    for tok in tokens {
        if tok.start <= index && index < tok.end {
            return (tok.end - tok.start) == 1;
        }
    }
    false
}

fn expand_to_token_bounds(start: usize, end: usize, tokens: &[TokenSpan]) -> (usize, usize) {
    let mut s = start;
    let mut e = end;
    for tok in tokens {
        if matches!(tok.kind, ScriptKind::Latin | ScriptKind::Cjk)
            && tok.start < e
            && tok.end > s
            && (tok.kind == ScriptKind::Latin || (tok.end - tok.start) <= 4)
        {
            s = s.min(tok.start);
            e = e.max(tok.end);
        }
    }
    (s, e)
}

/// Gotoh affine-gap semi-global fitting alignment (`+2.5 / +2.0 / -0.8 / -1.5 / -0.25`) to strip
/// trailing continuation typing after `inserted` while snapping to ASCII/Latin word boundaries.
fn strip_trailing_continuation(
    ins_chars: &[char],
    candidate: &[char],
    anchored_start: bool,
) -> Vec<char> {
    if candidate.len() <= ins_chars.len() {
        return candidate.to_vec();
    }

    if ins_chars.len() >= 2
        && candidate.len() >= 2
        && ins_chars[ins_chars.len() - 2..] == candidate[candidate.len() - 2..]
    {
        return candidate.to_vec();
    }

    let m = ins_chars.len();
    let n = candidate.len();
    let search_n = n.min((m * 3 + 64).max(256));
    let neg = -1e9_f64;

    let mut match_dp = vec![vec![neg; search_n + 1]; m + 1];
    let mut ix_dp = vec![vec![neg; search_n + 1]; m + 1];
    let mut iy_dp = vec![vec![neg; search_n + 1]; m + 1];

    match_dp[0][0] = 0.0;
    for j in 1..=search_n {
        iy_dp[0][j] = if anchored_start {
            -1.5 - 0.25 * (j - 1) as f64
        } else {
            0.0
        };
        match_dp[0][j] = if anchored_start { neg } else { 0.0 };
    }
    for (i, row) in ix_dp.iter_mut().enumerate().take(m + 1).skip(1) {
        row[0] = -1.5 - 0.25 * (i - 1) as f64;
    }

    for i in 1..=m {
        for j in 1..=search_n {
            let sub = if ins_chars[i - 1] == candidate[j - 1] {
                2.5
            } else if ins_chars[i - 1].eq_ignore_ascii_case(&candidate[j - 1]) {
                2.0
            } else {
                -0.8
            };
            match_dp[i][j] = match_dp[i - 1][j - 1]
                .max(ix_dp[i - 1][j - 1])
                .max(iy_dp[i - 1][j - 1])
                + sub;
            ix_dp[i][j] = (match_dp[i - 1][j] - 1.5)
                .max(ix_dp[i - 1][j] - 0.35)
                .max(iy_dp[i - 1][j] - 1.5);
            iy_dp[i][j] = (match_dp[i][j - 1] - 1.5)
                .max(iy_dp[i][j - 1] - 0.25)
                .max(ix_dp[i][j - 1] - 1.5);
        }
    }

    let mut best_j = search_n;
    let mut best_score = neg;
    for j in 1..=search_n {
        let score = match_dp[m][j].max(ix_dp[m][j]).max(iy_dp[m][j]);
        if score >= best_score {
            best_score = score;
            best_j = j;
        }
    }

    // Snap best_j to complete ASCII/Latin token boundary so words like Python/Kubernetes stay intact.
    while best_j < n
        && best_j > 0
        && char_kind(candidate[best_j - 1]) == ScriptKind::Latin
        && char_kind(candidate[best_j]) == ScriptKind::Latin
    {
        best_j += 1;
    }
    if best_j < n
        && best_j > 0
        && char_kind(candidate[best_j]) == ScriptKind::Latin
        && char_kind(candidate[best_j - 1]) != ScriptKind::Space
    {
        let mut ext = best_j;
        while ext < n && char_kind(candidate[ext]) == ScriptKind::Latin {
            ext += 1;
        }
        if m > 0 && ins_chars[m - 1] != candidate[best_j - 1] {
            best_j = ext;
        }
    }

    if best_j < n && (is_clause_delimiter(candidate[best_j]) || (n - best_j) >= 2) {
        if is_clause_delimiter(candidate[best_j])
            && ins_chars.last().copied().is_some_and(is_clause_delimiter)
        {
            best_j += 1;
        }
        return candidate[..best_j].to_vec();
    }

    candidate.to_vec()
}

fn locate_fuzzy_window(
    inserted: &str,
    ins_chars: &[char],
    obs_chars: &[char],
    center_offset: usize,
) -> Option<(Vec<char>, f64)> {
    let n = obs_chars.len();
    if n == 0 || ins_chars.is_empty() {
        return None;
    }

    let low = center_offset.saturating_sub(500);
    let high = n.min(
        center_offset
            .saturating_add(ins_chars.len())
            .saturating_add(500),
    );
    if high <= low {
        return None;
    }

    let min_win = ((ins_chars.len() as f64 * 0.6) as usize).max(1);
    let max_win =
        (high - low).min((ins_chars.len() + 24).max((ins_chars.len() as f64 * 1.8) as usize));
    let step = (ins_chars.len() / 6).max(1);

    let mut best_sim = 0.0_f64;
    let mut best_range: Option<(usize, usize)> = None;

    let mut start = low;
    while start < high {
        let win_len = max_win.min(high - start);
        if win_len >= min_win {
            let slice = &obs_chars[start..start + win_len];
            let slice_str: String = slice.iter().collect();
            let jac = trigram_jaccard(inserted, &slice_str);
            if jac >= 0.20 || ins_chars.len() <= 6 {
                let lcs = compute_lcs_ratio(ins_chars, slice);
                let score = lcs.max(0.5 * jac + 0.5 * lcs);
                if score > best_sim {
                    best_sim = score;
                    best_range = Some((start, start + win_len));
                }
            }
        }
        start += step;
    }

    if best_sim >= 0.45 {
        let (s, e) = best_range?;
        return Some((obs_chars[s..e].to_vec(), best_sim));
    }
    None
}

fn compute_lcs_ratio(a: &[char], b: &[char]) -> f64 {
    let m = a.len();
    let n = b.len();
    if m + n == 0 {
        return 1.0;
    }
    let mut prev = vec![0usize; n + 1];
    let mut curr = vec![0usize; n + 1];
    for i in 1..=m {
        for j in 1..=n {
            curr[j] = if a[i - 1] == b[j - 1] {
                prev[j - 1] + 1
            } else {
                prev[j].max(curr[j - 1])
            };
        }
        std::mem::swap(&mut prev, &mut curr);
        curr.fill(0);
    }
    (2 * prev[n]) as f64 / (m + n) as f64
}

fn approximate_char_index(utf16_offset: usize, s: &str) -> usize {
    if utf16_offset == 0 {
        return 0;
    }
    let mut u16_acc = 0usize;
    let mut char_idx = 0usize;
    for ch in s.chars() {
        if u16_acc >= utf16_offset {
            break;
        }
        u16_acc += ch.len_utf16();
        char_idx += 1;
    }
    char_idx
}

fn closest_occurrence_end(
    needle: &[char],
    haystack: &[char],
    preferred_char_pos: usize,
) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let mut best_end = None;
    let mut best_dist = usize::MAX;
    for start in 0..=(haystack.len() - needle.len()) {
        if &haystack[start..start + needle.len()] == needle {
            let end_pos = start + needle.len();
            let dist = end_pos.abs_diff(preferred_char_pos);
            if dist < best_dist {
                best_dist = dist;
                best_end = Some(end_pos);
            }
        }
    }
    best_end
}

fn first_occurrence_start(needle: &[char], haystack: &[char], starting_at: usize) -> Option<usize> {
    if needle.is_empty()
        || starting_at >= haystack.len()
        || starting_at + needle.len() > haystack.len()
    {
        return None;
    }
    for start in starting_at..=(haystack.len() - needle.len()) {
        if &haystack[start..start + needle.len()] == needle {
            return Some(start);
        }
    }
    None
}

fn should_use_deterministic_mode(edit: &ExtractedTermEdit) -> bool {
    match edit.match_kind {
        MatchKind::CasingSpacing | MatchKind::Manual => true,
        MatchKind::CrossScript => {
            let w_cjk_count = edit.wrong_surface.chars().filter(|&c| is_cjk(c)).count();
            let r_has_latin = edit.correct_surface.chars().any(is_latin_or_digit);
            w_cjk_count >= 2 && r_has_latin
        }
        MatchKind::Homophone
        | MatchKind::FuzzyPhonetic
        | MatchKind::Orthographic
        | MatchKind::Contextual => false,
    }
}

fn asr_hotword_score(rule: &LexiconRule) -> f64 {
    let freq_boost = 1.0 + (1.0 + (rule.confirm_count + rule.hit_count).max(0) as f64).ln();
    let pin_boost = if rule.pinned_by_user { 1.5 } else { 1.0 };
    rule.priority_weight * freq_boost * pin_boost
}

fn is_reversion(pair: &CorrectionPair, inserted: &str, observed_span: &str) -> bool {
    let ins_lower = inserted.to_lowercase();
    let obs_lower = observed_span.to_lowercase();
    let correct_lower = pair.correct_surface.to_lowercase();
    let wrong_lower = pair.wrong_surface.to_lowercase();
    if correct_lower.is_empty() || wrong_lower.is_empty() || correct_lower == wrong_lower {
        return false;
    }
    let ins_correct = occurrence_count(&correct_lower, &ins_lower);
    let obs_correct = occurrence_count(&correct_lower, &obs_lower);
    let ins_wrong = occurrence_count(&wrong_lower, &ins_lower);
    let obs_wrong = occurrence_count(&wrong_lower, &obs_lower);
    ins_correct > obs_correct && obs_wrong > ins_wrong
}

fn occurrence_count(needle: &str, haystack: &str) -> usize {
    if needle.is_empty() {
        return 0;
    }
    haystack.matches(needle).count()
}

fn replace_deterministic(text: &str, wrong_surface: &str, correct_surface: &str) -> (String, bool) {
    let wrong_chars: Vec<char> = wrong_surface.chars().collect();
    if wrong_chars.is_empty() {
        return (text.to_string(), false);
    }

    let wrong_is_ascii = wrong_chars.iter().all(|&c| {
        if c.is_whitespace() {
            true
        } else {
            is_latin_or_digit(c) || matches!(c, '-' | '_' | '.')
        }
    });

    let text_chars: Vec<char> = text.chars().collect();
    if text_chars.len() < wrong_chars.len() {
        return (text.to_string(), false);
    }

    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut did_replace = false;

    while i < text_chars.len() {
        if i + wrong_chars.len() <= text_chars.len() {
            let matches = if wrong_is_ascii {
                text_chars[i..i + wrong_chars.len()]
                    .iter()
                    .zip(wrong_chars.iter())
                    .all(|(a, b)| a.eq_ignore_ascii_case(b))
            } else {
                text_chars[i..i + wrong_chars.len()] == wrong_chars[..]
            };

            if matches {
                let boundary_ok = if wrong_is_ascii {
                    let left_ok = i == 0 || !is_latin_or_digit(text_chars[i - 1]);
                    let right_ok = i + wrong_chars.len() == text_chars.len()
                        || !is_latin_or_digit(text_chars[i + wrong_chars.len()]);
                    left_ok && right_ok
                } else {
                    true
                };

                if boundary_ok {
                    let matched_slice: String =
                        text_chars[i..i + wrong_chars.len()].iter().collect();
                    if matched_slice != correct_surface {
                        out.push_str(correct_surface);
                        did_replace = true;
                        i += wrong_chars.len();
                        continue;
                    }
                }
            }
        }
        out.push(text_chars[i]);
        i += 1;
    }

    if did_replace {
        (out, true)
    } else {
        (text.to_string(), false)
    }
}

fn compute_hint_match_score(
    pair: &CorrectionPair,
    rule: &LexiconRule,
    text_lower: &str,
    text_compact: &str,
    window_fuzzy_keys: &HashSet<String>,
    window_skeletons: &[String],
    latin_skeletons: &[String],
) -> f64 {
    // 1. Exact surface substring match (case-insensitive).
    if !pair.wrong_surface_norm.is_empty() && text_lower.contains(&pair.wrong_surface_norm) {
        return 1.0;
    }

    // 2. Compact casing/spacing match (e.g. "wrenkey" matching "wren key -> WrenKey").
    let wrong_compact = pair.wrong_surface_norm.replace(' ', "");
    if wrong_compact.chars().count() >= 4
        && !wrong_compact.chars().any(is_cjk)
        && text_compact.contains(&wrong_compact)
    {
        return 0.95;
    }

    // 3. 2..=5 CJK sliding-window fuzzy pinyin match (catches new homophones like 斗包 -> 豆包).
    if !pair.wrong_fuzzy_key.is_empty() && window_fuzzy_keys.contains(&pair.wrong_fuzzy_key) {
        return 0.90;
    }
    if !rule.fuzzy_pinyin_key.is_empty()
        && window_fuzzy_keys.contains(&rule.fuzzy_pinyin_key)
        && !text_lower.contains(&pair.correct_surface.to_lowercase())
    {
        return 0.88;
    }

    // 4. Cross-script phonetic skeleton similarity >= 0.65 against CJK windows or Latin tokens.
    let mut best_skel = 0.0_f64;
    for target in [&pair.wrong_skeleton, &rule.phonetic_skeleton] {
        if target.len() < 3 {
            continue;
        }
        for win_sk in window_skeletons {
            let s = string_similarity(target, win_sk);
            if s > best_skel {
                best_skel = s;
            }
        }
        for lat_sk in latin_skeletons {
            let s = string_similarity(target, lat_sk);
            if s > best_skel {
                best_skel = s;
            }
        }
    }
    if best_skel >= 0.65 {
        return best_skel;
    }

    0.0
}

fn encode_extracted_pairs_json(pairs: &[CorrectionPair]) -> String {
    #[derive(Serialize)]
    struct Summary<'a> {
        id: i64,
        wrong: &'a str,
        right: &'a str,
        mode: &'static str,
        score: f64,
    }
    let items: Vec<Summary<'_>> = pairs
        .iter()
        .map(|p| Summary {
            id: p.id,
            wrong: &p.wrong_surface,
            right: &p.correct_surface,
            mode: apply_mode_to_str(p.apply_mode),
            score: p.phonetic_score,
        })
        .collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
}

// ---------------------------------------------------------------------------
// SQLite Schema, PRAGMAs & Queries
// ---------------------------------------------------------------------------

fn configure_connection(conn: &Connection, use_wal: bool) -> Result<()> {
    let pragmas = if use_wal {
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;"
    } else {
        "PRAGMA synchronous = NORMAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;"
    };
    conn.execute_batch(pragmas)?;
    Ok(())
}

fn create_schema(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS utterances (
            id                  TEXT PRIMARY KEY,
            created_at_ms       INTEGER NOT NULL,
            app_bundle_id       TEXT NOT NULL DEFAULT '',
            raw_asr_text        TEXT NOT NULL,
            prematched_text     TEXT NOT NULL,
            inserted_text       TEXT NOT NULL,
            context_before      TEXT NOT NULL DEFAULT '',
            context_after       TEXT NOT NULL DEFAULT '',
            insert_offset       INTEGER NOT NULL DEFAULT 0,
            applied_rule_ids    TEXT NOT NULL DEFAULT '[]',
            asr_latency_ms      INTEGER NOT NULL DEFAULT 0,
            llm_latency_ms      INTEGER NOT NULL DEFAULT 0
        );
        CREATE INDEX IF NOT EXISTS idx_utterances_created ON utterances(created_at_ms DESC);

        CREATE TABLE IF NOT EXISTS edit_events (
            id                   INTEGER PRIMARY KEY AUTOINCREMENT,
            utterance_id         TEXT NOT NULL REFERENCES utterances(id) ON DELETE CASCADE,
            observed_at_ms       INTEGER NOT NULL,
            end_reason           TEXT NOT NULL,
            observed_span        TEXT NOT NULL,
            lcs_ratio            REAL NOT NULL,
            decision             TEXT NOT NULL,
            reject_reason        TEXT,
            extracted_pairs_json TEXT NOT NULL DEFAULT '[]'
        );
        CREATE INDEX IF NOT EXISTS idx_edit_events_utt ON edit_events(utterance_id);
        CREATE INDEX IF NOT EXISTS idx_edit_events_observed ON edit_events(observed_at_ms DESC);

        CREATE TABLE IF NOT EXISTS lexicon_rules (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            canonical_term      TEXT NOT NULL UNIQUE,
            pinyin_key          TEXT NOT NULL,
            fuzzy_pinyin_key    TEXT NOT NULL,
            phonetic_skeleton   TEXT NOT NULL,
            term_kind           TEXT NOT NULL,
            status              TEXT NOT NULL DEFAULT 'active',
            priority_weight     REAL NOT NULL DEFAULT 1.0,
            confirm_count       INTEGER NOT NULL DEFAULT 1,
            hit_count           INTEGER NOT NULL DEFAULT 0,
            reject_count        INTEGER NOT NULL DEFAULT 0,
            pinned_by_user      INTEGER NOT NULL DEFAULT 0,
            created_at_ms       INTEGER NOT NULL,
            updated_at_ms       INTEGER NOT NULL,
            last_used_at_ms     INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_lexicon_status_weight ON lexicon_rules(status, priority_weight DESC);
        CREATE INDEX IF NOT EXISTS idx_lexicon_pinyin ON lexicon_rules(pinyin_key);
        CREATE INDEX IF NOT EXISTS idx_lexicon_fuzzy ON lexicon_rules(fuzzy_pinyin_key);
        CREATE INDEX IF NOT EXISTS idx_lexicon_skeleton ON lexicon_rules(phonetic_skeleton);

        CREATE TABLE IF NOT EXISTS correction_pairs (
            id                  INTEGER PRIMARY KEY AUTOINCREMENT,
            rule_id             INTEGER NOT NULL REFERENCES lexicon_rules(id) ON DELETE CASCADE,
            wrong_surface       TEXT NOT NULL,
            wrong_surface_norm  TEXT NOT NULL,
            wrong_pinyin_key    TEXT NOT NULL,
            wrong_fuzzy_key     TEXT NOT NULL,
            wrong_skeleton      TEXT NOT NULL,
            correct_surface     TEXT NOT NULL,
            match_kind          TEXT NOT NULL,
            phonetic_score      REAL NOT NULL,
            apply_mode          TEXT NOT NULL DEFAULT 'llm_hint',
            confidence          REAL NOT NULL DEFAULT 0.75,
            confirm_count       INTEGER NOT NULL DEFAULT 1,
            applied_count       INTEGER NOT NULL DEFAULT 0,
            revert_count        INTEGER NOT NULL DEFAULT 0,
            app_scope           TEXT NOT NULL DEFAULT '',
            created_at_ms       INTEGER NOT NULL,
            updated_at_ms       INTEGER NOT NULL,
            last_applied_at_ms  INTEGER,
            UNIQUE(wrong_surface_norm, correct_surface, app_scope)
        );
        CREATE INDEX IF NOT EXISTS idx_pairs_wrong_norm ON correction_pairs(wrong_surface_norm);
        CREATE INDEX IF NOT EXISTS idx_pairs_apply_mode ON correction_pairs(apply_mode, confidence DESC);
        CREATE INDEX IF NOT EXISTS idx_pairs_wrong_fuzzy ON correction_pairs(wrong_fuzzy_key);
        CREATE INDEX IF NOT EXISTS idx_pairs_rule_id ON correction_pairs(rule_id);",
    )?;
    Ok(())
}

fn upsert_utterance(
    conn: &Connection,
    anchor: &InsertionAnchor,
    ignore_existing: bool,
) -> Result<()> {
    let sql = if ignore_existing {
        "INSERT OR IGNORE INTO utterances (
            id, created_at_ms, app_bundle_id, raw_asr_text, prematched_text, inserted_text,
            context_before, context_after, insert_offset, applied_rule_ids, asr_latency_ms, llm_latency_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12);"
    } else {
        "INSERT OR REPLACE INTO utterances (
            id, created_at_ms, app_bundle_id, raw_asr_text, prematched_text, inserted_text,
            context_before, context_after, insert_offset, applied_rule_ids, asr_latency_ms, llm_latency_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12);"
    };
    let applied_json =
        serde_json::to_string(&anchor.applied_rule_ids).unwrap_or_else(|_| "[]".to_string());
    conn.execute(
        sql,
        params![
            anchor.utterance_id,
            anchor.created_at_ms,
            anchor.app_bundle_id,
            anchor.raw_asr_text,
            anchor.prematched_text,
            anchor.inserted_text,
            anchor.context_before,
            anchor.context_after,
            anchor.insert_offset as i64,
            applied_json,
            anchor.asr_latency_ms as i64,
            anchor.llm_latency_ms as i64,
        ],
    )?;
    Ok(())
}

fn insert_edit_event(conn: &Connection, event: &EditEventRecord) -> Result<()> {
    conn.execute(
        "INSERT INTO edit_events (
            utterance_id, observed_at_ms, end_reason, observed_span, lcs_ratio,
            decision, reject_reason, extracted_pairs_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8);",
        params![
            event.utterance_id,
            event.observed_at_ms,
            edit_end_reason_to_str(event.end_reason),
            event.observed_span,
            event.lcs_ratio,
            decision_to_str(event.decision),
            event.reject_reason,
            event.extracted_pairs_json,
        ],
    )?;
    Ok(())
}

fn list_recent_utterances_sql(conn: &Connection, limit: usize) -> Result<Vec<UtteranceRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, created_at_ms, app_bundle_id, raw_asr_text, prematched_text, inserted_text,
                context_before, context_after, insert_offset, applied_rule_ids, asr_latency_ms, llm_latency_ms
         FROM utterances
         ORDER BY created_at_ms DESC
         LIMIT ?1;",
    )?;
    let rows = stmt.query_map(params![limit as i64], |row| {
        let applied_raw: String = row.get(9)?;
        let applied_rule_ids: Vec<i64> = serde_json::from_str(&applied_raw).unwrap_or_default();
        Ok(UtteranceRecord {
            id: row.get(0)?,
            created_at_ms: row.get(1)?,
            app_bundle_id: row.get(2)?,
            raw_asr_text: row.get(3)?,
            prematched_text: row.get(4)?,
            inserted_text: row.get(5)?,
            context_before: row.get(6)?,
            context_after: row.get(7)?,
            insert_offset: row.get::<_, i64>(8)?.max(0) as usize,
            applied_rule_ids,
            asr_latency_ms: row.get::<_, i64>(10)?.max(0) as u64,
            llm_latency_ms: row.get::<_, i64>(11)?.max(0) as u64,
        })
    })?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn list_recent_edit_events_sql(conn: &Connection, limit: usize) -> Result<Vec<EditEventRecord>> {
    let mut stmt = conn.prepare(
        "SELECT id, utterance_id, observed_at_ms, end_reason, observed_span, lcs_ratio,
                decision, reject_reason, extracted_pairs_json
         FROM edit_events
         ORDER BY observed_at_ms DESC, id DESC
         LIMIT ?1;",
    )?;
    let rows = stmt.query_map(params![limit as i64], |row| {
        let reason_str: String = row.get(3)?;
        let decision_str: String = row.get(6)?;
        Ok(EditEventRecord {
            id: row.get(0)?,
            utterance_id: row.get(1)?,
            observed_at_ms: row.get(2)?,
            end_reason: edit_end_reason_from_str(&reason_str),
            observed_span: row.get(4)?,
            lcs_ratio: row.get(5)?,
            decision: decision_from_str(&decision_str),
            reject_reason: row.get(7)?,
            extracted_pairs_json: row.get(8)?,
        })
    })?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn read_lexicon_rule(row: &Row<'_>) -> rusqlite::Result<LexiconRule> {
    let kind_str: String = row.get(5)?;
    let status_str: String = row.get(6)?;
    let pinned_int: i64 = row.get(11)?;
    Ok(LexiconRule {
        id: row.get(0)?,
        canonical_term: row.get(1)?,
        pinyin_key: row.get(2)?,
        fuzzy_pinyin_key: row.get(3)?,
        phonetic_skeleton: row.get(4)?,
        term_kind: term_kind_from_str(&kind_str),
        status: rule_status_from_str(&status_str),
        priority_weight: row.get(7)?,
        confirm_count: row.get(8)?,
        hit_count: row.get(9)?,
        reject_count: row.get(10)?,
        pinned_by_user: pinned_int != 0,
        created_at_ms: row.get(12)?,
        updated_at_ms: row.get(13)?,
        last_used_at_ms: row.get(14)?,
    })
}

fn fetch_rule_by_term(conn: &Connection, canonical_term: &str) -> Result<Option<LexiconRule>> {
    let rule = conn
        .query_row(
            "SELECT id, canonical_term, pinyin_key, fuzzy_pinyin_key, phonetic_skeleton, term_kind,
                    status, priority_weight, confirm_count, hit_count, reject_count, pinned_by_user,
                    created_at_ms, updated_at_ms, last_used_at_ms
             FROM lexicon_rules
             WHERE canonical_term = ?1;",
            params![canonical_term],
            read_lexicon_rule,
        )
        .optional()?;
    Ok(rule)
}

fn fetch_rule_by_id(conn: &Connection, id: i64) -> Result<Option<LexiconRule>> {
    let rule = conn
        .query_row(
            "SELECT id, canonical_term, pinyin_key, fuzzy_pinyin_key, phonetic_skeleton, term_kind,
                    status, priority_weight, confirm_count, hit_count, reject_count, pinned_by_user,
                    created_at_ms, updated_at_ms, last_used_at_ms
             FROM lexicon_rules
             WHERE id = ?1;",
            params![id],
            read_lexicon_rule,
        )
        .optional()?;
    Ok(rule)
}

fn upsert_lexicon_rule(
    conn: &Connection,
    matcher: &dyn PhoneticMatcher,
    canonical_term: &str,
    status: RuleStatus,
    pinned_by_user: bool,
    priority_boost: f64,
    now_ms: i64,
) -> Result<LexiconRule> {
    let keys = matcher.index_keys(canonical_term);
    let kind = classify_term_kind(canonical_term);

    if let Some(existing) = fetch_rule_by_term(conn, canonical_term)? {
        let next_confirm = existing.confirm_count + 1;
        let next_pinned = existing.pinned_by_user || pinned_by_user;
        let next_status = if next_pinned
            || status == RuleStatus::Active
            || existing.status == RuleStatus::Active
            || next_confirm >= 2
        {
            RuleStatus::Active
        } else {
            existing.status
        };
        let next_weight =
            existing.priority_weight.max(priority_boost) + if next_pinned { 0.5 } else { 0.15 };

        conn.execute(
            "UPDATE lexicon_rules
             SET status = ?1, priority_weight = ?2, confirm_count = ?3, pinned_by_user = ?4,
                 updated_at_ms = ?5
             WHERE id = ?6;",
            params![
                rule_status_to_str(next_status),
                next_weight,
                next_confirm,
                if next_pinned { 1i64 } else { 0i64 },
                now_ms,
                existing.id,
            ],
        )?;
        return Ok(fetch_rule_by_id(conn, existing.id)?.unwrap_or(existing));
    }

    let initial_status = if pinned_by_user {
        RuleStatus::Active
    } else {
        status
    };
    let initial_weight = if pinned_by_user {
        priority_boost.max(2.0)
    } else {
        priority_boost
    };

    conn.execute(
        "INSERT INTO lexicon_rules (
            canonical_term, pinyin_key, fuzzy_pinyin_key, phonetic_skeleton, term_kind,
            status, priority_weight, confirm_count, hit_count, reject_count, pinned_by_user,
            created_at_ms, updated_at_ms, last_used_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, 0, 0, ?8, ?9, ?10, NULL);",
        params![
            canonical_term,
            keys.pinyin_key,
            keys.fuzzy_key,
            keys.skeleton,
            term_kind_to_str(kind),
            rule_status_to_str(initial_status),
            initial_weight,
            if pinned_by_user { 1i64 } else { 0i64 },
            now_ms,
            now_ms,
        ],
    )?;
    let inserted_id = conn.last_insert_rowid();
    fetch_rule_by_id(conn, inserted_id)?
        .ok_or_else(|| WrenKeyError::InvalidState("inserted lexicon_rule missing".to_string()))
}

fn list_rules_sql(conn: &Connection) -> Result<Vec<LexiconRule>> {
    let mut stmt = conn.prepare(
        "SELECT id, canonical_term, pinyin_key, fuzzy_pinyin_key, phonetic_skeleton, term_kind,
                status, priority_weight, confirm_count, hit_count, reject_count, pinned_by_user,
                created_at_ms, updated_at_ms, last_used_at_ms
         FROM lexicon_rules
         ORDER BY pinned_by_user DESC, priority_weight DESC, confirm_count DESC, updated_at_ms DESC;",
    )?;
    let rows = stmt.query_map([], read_lexicon_rule)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn fetch_active_rules(conn: &Connection) -> Result<Vec<LexiconRule>> {
    let mut stmt = conn.prepare(
        "SELECT id, canonical_term, pinyin_key, fuzzy_pinyin_key, phonetic_skeleton, term_kind,
                status, priority_weight, confirm_count, hit_count, reject_count, pinned_by_user,
                created_at_ms, updated_at_ms, last_used_at_ms
         FROM lexicon_rules
         WHERE status = 'active';",
    )?;
    let rows = stmt.query_map([], read_lexicon_rule)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn read_correction_pair(row: &Row<'_>) -> rusqlite::Result<CorrectionPair> {
    let match_kind_str: String = row.get(8)?;
    let apply_mode_str: String = row.get(10)?;
    Ok(CorrectionPair {
        id: row.get(0)?,
        rule_id: row.get(1)?,
        wrong_surface: row.get(2)?,
        wrong_surface_norm: row.get(3)?,
        wrong_pinyin_key: row.get(4)?,
        wrong_fuzzy_key: row.get(5)?,
        wrong_skeleton: row.get(6)?,
        correct_surface: row.get(7)?,
        match_kind: match_kind_from_str(&match_kind_str),
        phonetic_score: row.get(9)?,
        apply_mode: apply_mode_from_str(&apply_mode_str),
        confidence: row.get(11)?,
        confirm_count: row.get(12)?,
        applied_count: row.get(13)?,
        revert_count: row.get(14)?,
        app_scope: row.get(15)?,
        created_at_ms: row.get(16)?,
        updated_at_ms: row.get(17)?,
        last_applied_at_ms: row.get(18)?,
    })
}

fn fetch_pair_by_key(
    conn: &Connection,
    wrong_surface_norm: &str,
    correct_surface: &str,
    app_scope: &str,
) -> Result<Option<CorrectionPair>> {
    let pair = conn
        .query_row(
            "SELECT id, rule_id, wrong_surface, wrong_surface_norm, wrong_pinyin_key, wrong_fuzzy_key,
                    wrong_skeleton, correct_surface, match_kind, phonetic_score, apply_mode, confidence,
                    confirm_count, applied_count, revert_count, app_scope, created_at_ms, updated_at_ms,
                    last_applied_at_ms
             FROM correction_pairs
             WHERE wrong_surface_norm = ?1 AND correct_surface = ?2 AND app_scope = ?3;",
            params![wrong_surface_norm, correct_surface, app_scope],
            read_correction_pair,
        )
        .optional()?;
    Ok(pair)
}

fn fetch_pair_by_id(conn: &Connection, id: i64) -> Result<Option<CorrectionPair>> {
    let pair = conn
        .query_row(
            "SELECT id, rule_id, wrong_surface, wrong_surface_norm, wrong_pinyin_key, wrong_fuzzy_key,
                    wrong_skeleton, correct_surface, match_kind, phonetic_score, apply_mode, confidence,
                    confirm_count, applied_count, revert_count, app_scope, created_at_ms, updated_at_ms,
                    last_applied_at_ms
             FROM correction_pairs
             WHERE id = ?1;",
            params![id],
            read_correction_pair,
        )
        .optional()?;
    Ok(pair)
}

#[allow(clippy::too_many_arguments)]
fn upsert_correction_pair(
    conn: &Connection,
    matcher: &dyn PhoneticMatcher,
    rule_id: i64,
    wrong_surface: &str,
    correct_surface: &str,
    match_kind: MatchKind,
    phonetic_score: f64,
    initial_mode: ApplyMode,
    initial_confidence: f64,
    app_scope: &str,
    pinned: bool,
    now_ms: i64,
) -> Result<CorrectionPair> {
    let norm = normalize_wrong_surface(wrong_surface);
    let wrong_keys = matcher.index_keys(wrong_surface);

    if let Some(existing) = fetch_pair_by_key(conn, &norm, correct_surface, app_scope)? {
        let next_confirm = existing.confirm_count + 1;
        let mut next_mode = existing.apply_mode;
        let mut next_conf = (existing.confidence.max(initial_confidence) + 0.08).min(1.0);

        if pinned {
            next_mode = ApplyMode::Deterministic;
            next_conf = 1.0;
        } else if existing.apply_mode == ApplyMode::Candidate && next_confirm >= 2 {
            // 2-shot quarantine promotion on 2nd confirmation.
            next_mode = if initial_mode == ApplyMode::Deterministic {
                ApplyMode::Deterministic
            } else {
                ApplyMode::LlmHint
            };
            next_conf = next_conf.max(0.75);
        } else if existing.apply_mode == ApplyMode::Disabled && next_confirm > existing.revert_count
        {
            next_mode = ApplyMode::LlmHint;
            next_conf = initial_confidence.max(0.65);
        } else if existing.apply_mode == ApplyMode::LlmHint
            && initial_mode == ApplyMode::Deterministic
            && existing.revert_count == 0
        {
            next_mode = ApplyMode::Deterministic;
        }

        conn.execute(
            "UPDATE correction_pairs
             SET rule_id = ?1, wrong_surface = ?2, match_kind = ?3, phonetic_score = ?4,
                 apply_mode = ?5, confidence = ?6, confirm_count = ?7, updated_at_ms = ?8
             WHERE id = ?9;",
            params![
                rule_id,
                wrong_surface,
                match_kind_to_str(match_kind),
                existing.phonetic_score.max(phonetic_score),
                apply_mode_to_str(next_mode),
                next_conf,
                next_confirm,
                now_ms,
                existing.id,
            ],
        )?;
        return Ok(fetch_pair_by_id(conn, existing.id)?.unwrap_or(existing));
    }

    conn.execute(
        "INSERT INTO correction_pairs (
            rule_id, wrong_surface, wrong_surface_norm, wrong_pinyin_key, wrong_fuzzy_key,
            wrong_skeleton, correct_surface, match_kind, phonetic_score, apply_mode, confidence,
            confirm_count, applied_count, revert_count, app_scope, created_at_ms, updated_at_ms,
            last_applied_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, 0, 0, ?12, ?13, ?14, NULL);",
        params![
            rule_id,
            wrong_surface,
            norm,
            wrong_keys.pinyin_key,
            wrong_keys.fuzzy_key,
            wrong_keys.skeleton,
            correct_surface,
            match_kind_to_str(match_kind),
            phonetic_score,
            apply_mode_to_str(initial_mode),
            initial_confidence,
            app_scope,
            now_ms,
            now_ms,
        ],
    )?;
    let inserted_id = conn.last_insert_rowid();
    fetch_pair_by_id(conn, inserted_id)?
        .ok_or_else(|| WrenKeyError::InvalidState("inserted correction_pair missing".to_string()))
}

fn list_correction_pairs_sql(conn: &Connection) -> Result<Vec<CorrectionPair>> {
    let mut stmt = conn.prepare(
        "SELECT id, rule_id, wrong_surface, wrong_surface_norm, wrong_pinyin_key, wrong_fuzzy_key,
                wrong_skeleton, correct_surface, match_kind, phonetic_score, apply_mode, confidence,
                confirm_count, applied_count, revert_count, app_scope, created_at_ms, updated_at_ms,
                last_applied_at_ms
         FROM correction_pairs
         ORDER BY updated_at_ms DESC, confidence DESC, id DESC;",
    )?;
    let rows = stmt.query_map([], read_correction_pair)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn fetch_pairs(
    conn: &Connection,
    apply_modes: &[ApplyMode],
    app_bundle_id: Option<&str>,
) -> Result<Vec<CorrectionPair>> {
    if apply_modes.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; apply_modes.len()].join(",");
    let scope_clause = if app_bundle_id.is_some() {
        "AND (app_scope = '' OR app_scope = ?)"
    } else {
        "AND app_scope = ''"
    };
    let sql = format!(
        "SELECT id, rule_id, wrong_surface, wrong_surface_norm, wrong_pinyin_key, wrong_fuzzy_key,
                wrong_skeleton, correct_surface, match_kind, phonetic_score, apply_mode, confidence,
                confirm_count, applied_count, revert_count, app_scope, created_at_ms, updated_at_ms,
                last_applied_at_ms
         FROM correction_pairs
         WHERE apply_mode IN ({placeholders}) {scope_clause}
         ORDER BY CASE WHEN app_scope != '' THEN 0 ELSE 1 END, confidence DESC, confirm_count DESC;"
    );

    let mut values: Vec<String> = apply_modes
        .iter()
        .map(|&m| apply_mode_to_str(m).to_string())
        .collect();
    if let Some(bundle) = app_bundle_id {
        values.push(bundle.to_string());
    }

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(values.iter()), read_correction_pair)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn fetch_pairs_matching_ids_or_rule_ids(
    conn: &Connection,
    ids: &[i64],
) -> Result<Vec<CorrectionPair>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let placeholders = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT id, rule_id, wrong_surface, wrong_surface_norm, wrong_pinyin_key, wrong_fuzzy_key,
                wrong_skeleton, correct_surface, match_kind, phonetic_score, apply_mode, confidence,
                confirm_count, applied_count, revert_count, app_scope, created_at_ms, updated_at_ms,
                last_applied_at_ms
         FROM correction_pairs
         WHERE id IN ({placeholders}) OR rule_id IN ({placeholders});"
    );
    let mut doubled = Vec::with_capacity(ids.len() * 2);
    doubled.extend_from_slice(ids);
    doubled.extend_from_slice(ids);

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(doubled.iter()), read_correction_pair)?;
    let mut out = Vec::new();
    for item in rows {
        out.push(item?);
    }
    Ok(out)
}

fn record_pair_applied(conn: &Connection, pair_id: i64, rule_id: i64, now_ms: i64) -> Result<()> {
    conn.execute(
        "UPDATE correction_pairs
         SET applied_count = applied_count + 1, last_applied_at_ms = ?1
         WHERE id = ?2;",
        params![now_ms, pair_id],
    )?;
    conn.execute(
        "UPDATE lexicon_rules
         SET hit_count = hit_count + 1, last_used_at_ms = ?1
         WHERE id = ?2;",
        params![now_ms, rule_id],
    )?;
    Ok(())
}

fn record_pair_reversion(conn: &Connection, pair_id: i64, now_ms: i64) -> Result<()> {
    let Some(pair) = fetch_pair_by_id(conn, pair_id)? else {
        return Ok(());
    };
    let rule = fetch_rule_by_id(conn, pair.rule_id)?;
    let is_pinned = rule.as_ref().is_some_and(|r| r.pinned_by_user);

    let next_revert = pair.revert_count + 1;
    let next_conf = (pair.confidence * 0.45).max(0.05);
    let next_mode = if next_revert >= 2 && !is_pinned {
        ApplyMode::Disabled
    } else if pair.apply_mode == ApplyMode::Deterministic {
        ApplyMode::LlmHint
    } else {
        pair.apply_mode
    };

    conn.execute(
        "UPDATE correction_pairs
         SET revert_count = ?1, confidence = ?2, apply_mode = ?3, updated_at_ms = ?4
         WHERE id = ?5;",
        params![
            next_revert,
            next_conf,
            apply_mode_to_str(next_mode),
            now_ms,
            pair_id,
        ],
    )?;

    conn.execute(
        "UPDATE lexicon_rules
         SET reject_count = reject_count + 1, updated_at_ms = ?1
         WHERE id = ?2;",
        params![now_ms, pair.rule_id],
    )?;

    if !is_pinned && next_mode == ApplyMode::Disabled {
        let remaining: i64 = conn.query_row(
            "SELECT COUNT(*) FROM correction_pairs WHERE rule_id = ?1 AND apply_mode != 'disabled';",
            params![pair.rule_id],
            |row| row.get(0),
        )?;
        if remaining == 0 {
            conn.execute(
                "UPDATE lexicon_rules SET status = 'disabled', updated_at_ms = ?1 WHERE id = ?2;",
                params![now_ms, pair.rule_id],
            )?;
        }
    }
    Ok(())
}

fn set_pair_status_sql(conn: &Connection, id: i64, mode: ApplyMode, now_ms: i64) -> Result<()> {
    let Some(pair) = fetch_pair_by_id(conn, id)? else {
        return Ok(());
    };
    conn.execute(
        "UPDATE correction_pairs SET apply_mode = ?1, updated_at_ms = ?2 WHERE id = ?3;",
        params![apply_mode_to_str(mode), now_ms, id],
    )?;

    if matches!(mode, ApplyMode::Deterministic | ApplyMode::LlmHint) {
        conn.execute(
            "UPDATE lexicon_rules SET status = 'active', updated_at_ms = ?1 WHERE id = ?2;",
            params![now_ms, pair.rule_id],
        )?;
    } else if mode == ApplyMode::Disabled {
        let active_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM correction_pairs
             WHERE rule_id = ?1 AND apply_mode IN ('deterministic', 'llm_hint');",
            params![pair.rule_id],
            |row| row.get(0),
        )?;
        if active_count == 0 {
            conn.execute(
                "UPDATE lexicon_rules
                 SET status = 'disabled', updated_at_ms = ?1
                 WHERE id = ?2 AND pinned_by_user = 0;",
                params![now_ms, pair.rule_id],
            )?;
        }
    }
    Ok(())
}

fn delete_pair_sql(conn: &Connection, id: i64) -> Result<()> {
    let Some(pair) = fetch_pair_by_id(conn, id)? else {
        return Ok(());
    };
    conn.execute("DELETE FROM correction_pairs WHERE id = ?1;", params![id])?;

    let remaining: i64 = conn.query_row(
        "SELECT COUNT(*) FROM correction_pairs WHERE rule_id = ?1;",
        params![pair.rule_id],
        |row| row.get(0),
    )?;
    if remaining == 0 {
        conn.execute(
            "DELETE FROM lexicon_rules WHERE id = ?1 AND pinned_by_user = 0;",
            params![pair.rule_id],
        )?;
    }
    Ok(())
}

fn expire_stale_candidates(conn: &Connection, cutoff_ms: i64) -> Result<usize> {
    let deleted_pairs = conn.execute(
        "DELETE FROM correction_pairs WHERE apply_mode = 'candidate' AND updated_at_ms < ?1;",
        params![cutoff_ms],
    )?;
    conn.execute(
        "DELETE FROM lexicon_rules
         WHERE status = 'candidate' AND pinned_by_user = 0 AND updated_at_ms < ?1
           AND id NOT IN (SELECT DISTINCT rule_id FROM correction_pairs);",
        params![cutoff_ms],
    )?;
    Ok(deleted_pairs)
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

// ---------------------------------------------------------------------------
// Enum <-> SQLite string mappings
// ---------------------------------------------------------------------------

fn term_kind_to_str(k: TermKind) -> &'static str {
    match k {
        TermKind::ChineseTerm => "chinese_term",
        TermKind::EnglishTerm => "english_term",
        TermKind::MixedTerm => "mixed_term",
        TermKind::PersonName => "person_name",
        TermKind::ProductName => "product_name",
        TermKind::Phrase => "phrase",
        TermKind::Other => "other",
    }
}

fn term_kind_from_str(s: &str) -> TermKind {
    match s {
        "chinese_term" => TermKind::ChineseTerm,
        "english_term" => TermKind::EnglishTerm,
        "mixed_term" => TermKind::MixedTerm,
        "person_name" => TermKind::PersonName,
        "product_name" => TermKind::ProductName,
        "phrase" => TermKind::Phrase,
        _ => TermKind::Other,
    }
}

fn rule_status_to_str(s: RuleStatus) -> &'static str {
    match s {
        RuleStatus::Active => "active",
        RuleStatus::Candidate => "candidate",
        RuleStatus::Disabled => "disabled",
    }
}

fn rule_status_from_str(s: &str) -> RuleStatus {
    match s {
        "active" => RuleStatus::Active,
        "candidate" => RuleStatus::Candidate,
        _ => RuleStatus::Disabled,
    }
}

fn apply_mode_to_str(m: ApplyMode) -> &'static str {
    match m {
        ApplyMode::Deterministic => "deterministic",
        ApplyMode::LlmHint => "llm_hint",
        ApplyMode::Candidate => "candidate",
        ApplyMode::Disabled => "disabled",
    }
}

fn apply_mode_from_str(s: &str) -> ApplyMode {
    match s {
        "deterministic" => ApplyMode::Deterministic,
        "llm_hint" => ApplyMode::LlmHint,
        "candidate" => ApplyMode::Candidate,
        _ => ApplyMode::Disabled,
    }
}

fn match_kind_to_str(k: MatchKind) -> &'static str {
    match k {
        MatchKind::Homophone => "homophone",
        MatchKind::FuzzyPhonetic => "fuzzy_phonetic",
        MatchKind::CrossScript => "cross_script",
        MatchKind::CasingSpacing => "casing_spacing",
        MatchKind::Orthographic => "orthographic",
        MatchKind::Manual => "manual",
        MatchKind::Contextual => "contextual",
    }
}

fn match_kind_from_str(s: &str) -> MatchKind {
    match s {
        "homophone" => MatchKind::Homophone,
        "fuzzy_phonetic" => MatchKind::FuzzyPhonetic,
        "cross_script" => MatchKind::CrossScript,
        "casing_spacing" => MatchKind::CasingSpacing,
        "orthographic" => MatchKind::Orthographic,
        "manual" => MatchKind::Manual,
        _ => MatchKind::Contextual,
    }
}

fn decision_to_str(d: EvolutionDecision) -> &'static str {
    match d {
        EvolutionDecision::Learned => "learned",
        EvolutionDecision::Reverted => "reverted",
        EvolutionDecision::Rejected => "rejected",
    }
}

fn decision_from_str(s: &str) -> EvolutionDecision {
    match s {
        "learned" => EvolutionDecision::Learned,
        "reverted" => EvolutionDecision::Reverted,
        _ => EvolutionDecision::Rejected,
    }
}

fn edit_end_reason_to_str(r: EditEndReason) -> &'static str {
    match r {
        EditEndReason::QuietAfterEdit => "quiet_after_edit",
        EditEndReason::FocusChanged => "focus_changed",
        EditEndReason::ReturnPressed => "return_pressed",
        EditEndReason::NextHotkeyPressed => "next_hotkey_pressed",
        EditEndReason::Timeout => "timeout",
        EditEndReason::ManualFlush => "manual_flush",
    }
}

fn edit_end_reason_from_str(s: &str) -> EditEndReason {
    match s {
        "quiet_after_edit" => EditEndReason::QuietAfterEdit,
        "focus_changed" => EditEndReason::FocusChanged,
        "return_pressed" => EditEndReason::ReturnPressed,
        "next_hotkey_pressed" => EditEndReason::NextHotkeyPressed,
        "timeout" => EditEndReason::Timeout,
        "manual_flush" => EditEndReason::ManualFlush,
        _ => EditEndReason::QuietAfterEdit,
    }
}
