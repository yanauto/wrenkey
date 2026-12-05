use std::collections::HashSet;

use pinyin::ToPinyin;

use crate::models::{MatchKind, PhoneticKeys, TermKind};
use crate::traits::PhoneticMatcher;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScriptKind {
    Cjk,
    Latin,
    Punct,
    Space,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PairPhoneticEvaluation {
    pub score: f64,
    pub match_kind: MatchKind,
    pub blocked: bool,
}

impl PairPhoneticEvaluation {
    pub fn new(score: f64, match_kind: MatchKind, blocked: bool) -> Self {
        Self {
            score,
            match_kind,
            blocked,
        }
    }
}

/// Cross-platform, 100% offline multilingual phonetic matcher covering Mandarin Pinyin
/// (with polyphones and fuzzy southern-accent normalization), ZH↔EN cross-script phonetic
/// skeletons, European Latin orthographic/phonetic similarity, and mutable numeral/time guards.
#[derive(Debug, Default, Clone)]
pub struct DefaultMultilingualPhoneticMatcher;

pub type DefaultPhoneticMatcher = DefaultMultilingualPhoneticMatcher;

impl DefaultMultilingualPhoneticMatcher {
    pub fn new() -> Self {
        Self
    }
}

impl PhoneticMatcher for DefaultMultilingualPhoneticMatcher {
    fn id(&self) -> &'static str {
        "default_multilingual"
    }

    fn supports_language(&self, _language: &str) -> bool {
        true
    }

    fn index_keys(&self, surface: &str) -> PhoneticKeys {
        PhoneticKeys {
            pinyin_key: to_pinyin_key(surface),
            fuzzy_key: to_fuzzy_pinyin_key(surface),
            skeleton: phonetic_skeleton(surface),
        }
    }

    fn similarity_score(&self, wrong: &str, correct: &str) -> f64 {
        let eval = evaluate_pair(wrong, correct);
        if eval.blocked {
            0.0
        } else {
            eval.score
        }
    }
}

/// Curated modern Chinese polyphone readings. Using a curated list rather than every archaic
/// heteronym prevents rare classical readings from inflating unrelated homophone scores.
pub fn polyphone_readings(c: char) -> &'static [&'static str] {
    match c {
        '地' => &["di", "de"],
        '行' => &["xing", "hang"],
        '乐' => &["le", "yue"],
        '长' => &["chang", "zhang"],
        '重' => &["chong", "zhong"],
        '为' => &["wei"],
        '调' => &["tiao", "diao"],
        '数' => &["shu", "shuo"],
        '发' => &["fa"],
        '差' => &["cha", "chai", "ci"],
        '传' => &["chuan", "zhuan"],
        '还' => &["hai", "huan"],
        '得' => &["de", "dei"],
        '着' => &["zhe", "zhao", "zhuo"],
        '和' => &["he", "huo", "hu"],
        '都' => &["dou", "du"],
        '会' => &["hui", "kuai"],
        '弹' => &["tan", "dan"],
        '参' => &["can", "shen"],
        '藏' => &["cang", "zang"],
        '曾' => &["ceng", "zeng"],
        '朝' => &["chao", "zhao"],
        '称' => &["cheng", "chen"],
        '乘' => &["cheng", "sheng"],
        '单' => &["dan", "shan"],
        '度' => &["du", "duo"],
        '恶' => &["e", "wu"],
        '给' => &["gei", "ji"],
        '系' => &["xi", "ji"],
        '降' => &["jiang", "xiang"],
        '觉' => &["jue", "jiao"],
        '解' => &["jie", "xie"],
        '卡' => &["ka", "qia"],
        '落' => &["luo", "la", "lao"],
        '露' => &["lu", "lou"],
        '率' => &["lv", "lu", "shuai"],
        '绿' => &["lv", "lu"],
        '没' => &["mei", "mo"],
        '模' => &["mo", "mu"],
        '便' => &["bian", "pian"],
        '奇' => &["qi", "ji"],
        '强' => &["qiang", "jiang"],
        '色' => &["se", "shai"],
        '塞' => &["sai", "se"],
        '省' => &["sheng", "xing"],
        '盛' => &["sheng", "cheng"],
        '识' => &["shi", "zhi"],
        '似' => &["si", "shi"],
        '宿' => &["su", "xiu"],
        '提' => &["ti", "di"],
        '校' => &["xiao", "jiao"],
        '血' => &["xue", "xie"],
        '咽' => &["yan", "ye"],
        '择' => &["ze", "zhai"],
        '扎' => &["zha", "za"],
        '折' => &["zhe", "she"],
        '处' => &["chu"],
        '什' => &["shen", "shi"],
        '软' => &["ruan"],
        '件' => &["jian"],
        '薄' => &["bao", "bo"],
        '背' => &["bei"],
        '辟' => &["pi", "bi"],
        '屏' => &["ping", "bing"],
        '泊' => &["bo", "po"],
        '伯' => &["bo", "bai"],
        '剥' => &["bo", "bao"],
        '畜' => &["chu", "xu"],
        '大' => &["da", "dai"],
        '的' => &["de", "di"],
        '囤' => &["tun", "dun"],
        '佛' => &["fo", "fu"],
        '龟' => &["gui", "jun"],
        '核' => &["he", "hu"],
        '角' => &["jiao", "jue"],
        '脚' => &["jiao", "jue"],
        '劲' => &["jin", "jing"],
        '壳' => &["ke", "qiao"],
        '埋' => &["mai", "man"],
        '脉' => &["mai", "mo"],
        '蔓' => &["man", "wan"],
        '秘' => &["mi", "bi"],
        '抹' => &["mo", "ma"],
        '弄' => &["nong", "long"],
        '胖' => &["pang", "pan"],
        '刨' => &["pao", "bao"],
        '炮' => &["pao", "bao"],
        '朴' => &["pu", "piao"],
        '栖' => &["qi", "xi"],
        '亲' => &["qin", "qing"],
        '圈' => &["quan", "juan"],
        '刹' => &["cha", "sha"],
        '厦' => &["sha", "xia"],
        '匙' => &["shi", "chi"],
        '说' => &["shuo", "shui"],
        '尾' => &["wei", "yi"],
        '吓' => &["xia", "he"],
        '纤' => &["xian", "qian"],
        '削' => &["xiao", "xue"],
        '殷' => &["yin", "yan"],
        '吁' => &["xu", "yu"],
        '员' => &["yuan", "yun"],
        '轧' => &["ya", "zha"],
        '爪' => &["zhua", "zhao"],
        '幢' => &["zhuang", "chuang"],
        '阿' => &["a", "e"],
        '艾' => &["ai", "yi"],
        _ => &[],
    }
}

pub fn is_cjk(c: char) -> bool {
    let v = c as u32;
    (0x4E00..=0x9FFF).contains(&v) || (0x3400..=0x4DBF).contains(&v)
}

pub fn is_latin_or_digit(c: char) -> bool {
    c.is_ascii_alphanumeric() || (('\u{00C0}'..='\u{024F}').contains(&c) && c.is_alphabetic())
}

pub fn char_kind(c: char) -> ScriptKind {
    if c.is_whitespace() {
        return ScriptKind::Space;
    }
    if is_cjk(c) {
        return ScriptKind::Cjk;
    }
    if is_latin_or_digit(c) || c == '_' {
        return ScriptKind::Latin;
    }
    ScriptKind::Punct
}

pub fn normalize_wrong_surface(s: &str) -> String {
    s.split_whitespace()
        .map(|part| part.to_lowercase())
        .collect::<Vec<_>>()
        .join(" ")
}

fn fold_latin_char(c: char) -> Option<&'static str> {
    match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' | 'Á' | 'À' | 'Â' | 'Ä' | 'Ã' | 'Å' => {
            Some("a")
        }
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => Some("e"),
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => Some("i"),
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' | 'ø' | 'Ó' | 'Ò' | 'Ô' | 'Ö' | 'Õ' | 'Ø' => {
            Some("o")
        }
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => Some("u"),
        'ý' | 'ÿ' | 'Ý' | 'Ÿ' => Some("y"),
        'ñ' | 'Ñ' => Some("n"),
        'ç' | 'Ç' => Some("c"),
        'ß' => Some("ss"),
        'æ' | 'Æ' => Some("ae"),
        'œ' | 'Œ' => Some("oe"),
        'đ' | 'Đ' => Some("d"),
        'ł' | 'Ł' => Some("l"),
        'ž' | 'Ž' => Some("z"),
        'š' | 'Š' => Some("s"),
        'č' | 'Č' => Some("c"),
        _ => None,
    }
}

fn fold_latin_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else if let Some(folded) = fold_latin_char(c) {
            out.push_str(folded);
        } else {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

pub fn char_pinyin(c: char) -> String {
    if let Some(p) = c.to_pinyin() {
        return p.plain().replace('ü', "v").to_ascii_lowercase();
    }
    if let Some(folded) = fold_latin_char(c) {
        return folded.to_string();
    }
    c.to_lowercase().to_string()
}

/// Converts mixed CJK/Latin text into space-delimited toneless pinyin / folded Latin tokens.
pub fn to_pinyin_key(s: &str) -> String {
    let mut tokens: Vec<String> = Vec::new();
    let mut latin_buf = String::new();

    for c in s.chars() {
        if is_cjk(c) {
            if !latin_buf.is_empty() {
                tokens.push(std::mem::take(&mut latin_buf));
            }
            let py = char_pinyin(c);
            if !py.is_empty() {
                tokens.push(py);
            }
        } else if is_latin_or_digit(c) {
            if c.is_ascii() {
                latin_buf.push(c.to_ascii_lowercase());
            } else if let Some(folded) = fold_latin_char(c) {
                latin_buf.push_str(folded);
            } else {
                for lc in c.to_lowercase() {
                    latin_buf.push(lc);
                }
            }
        } else if !latin_buf.is_empty() {
            tokens.push(std::mem::take(&mut latin_buf));
        }
    }

    if !latin_buf.is_empty() {
        tokens.push(latin_buf);
    }
    tokens.join(" ")
}

pub fn fuzzy_mandarin_syllable(syllable: &str) -> String {
    let lower = syllable.to_ascii_lowercase();
    let mut s = if let Some(rest) = lower.strip_prefix("zh") {
        format!("z{rest}")
    } else if let Some(rest) = lower.strip_prefix("ch") {
        format!("c{rest}")
    } else if let Some(rest) = lower.strip_prefix("sh") {
        format!("s{rest}")
    } else if let Some(rest) = lower.strip_prefix('l') {
        format!("n{rest}")
    } else if let Some(rest) = lower.strip_prefix('f') {
        format!("h{rest}")
    } else {
        lower
    };

    if s.ends_with("ing") || s.ends_with("eng") || s.ends_with("ang") {
        s.pop();
    }
    s
}

pub fn to_fuzzy_pinyin_key(s: &str) -> String {
    let base = to_pinyin_key(s);
    if base.is_empty() {
        return String::new();
    }
    base.split_whitespace()
        .map(fuzzy_mandarin_syllable)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Unified cross-script consonant/vowel phonetic skeleton for matching ZH transliterations
/// against English/European terms (e.g. `酷伯内提斯` ↔ `Kubernetes`, `派森` ↔ `Python`).
pub fn phonetic_skeleton(s: &str) -> String {
    let mut t = to_pinyin_key(s).replace(' ', "").to_ascii_lowercase();
    const REPLACEMENTS: &[(&str, &str)] = &[
        ("ph", "f"),
        ("th", "s"),
        ("ch", "c"),
        ("sh", "s"),
        ("zh", "j"),
        ("ck", "k"),
        ("qu", "kw"),
        ("x", "ks"),
        ("q", "k"),
        ("c", "k"),
        ("b", "p"),
        ("d", "t"),
        ("g", "k"),
        ("v", "f"),
        ("w", "u"),
        ("y", "i"),
        ("r", "l"),
        ("z", "s"),
        ("ai", "a"),
        ("ei", "e"),
        ("ou", "o"),
        ("ao", "o"),
        ("ng", "n"),
        ("er", "e"),
        ("uo", "o"),
    ];
    for &(from, to) in REPLACEMENTS {
        t = t.replace(from, to);
    }

    let mut out = String::with_capacity(t.len());
    let mut prev: Option<char> = None;
    for ch in t.chars() {
        if ch.is_ascii_lowercase() && prev != Some(ch) {
            out.push(ch);
            prev = Some(ch);
        }
    }
    out
}

pub fn levenshtein(a: &[char], b: &[char]) -> usize {
    let m = a.len();
    let n = b.len();
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut dp: Vec<usize> = (0..=n).collect();
    for i in 1..=m {
        let mut prev = dp[0];
        dp[0] = i;
        for j in 1..=n {
            let tmp = dp[j];
            dp[j] = if a[i - 1] == b[j - 1] {
                prev
            } else {
                1 + prev.min(dp[j]).min(dp[j - 1])
            };
            prev = tmp;
        }
    }
    dp[n]
}

pub fn string_similarity(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    let denom = ca.len().max(cb.len());
    if denom == 0 {
        return 1.0;
    }
    1.0 - (levenshtein(&ca, &cb) as f64) / (denom as f64)
}

fn char_readings(c: char) -> Vec<String> {
    let mut set = HashSet::new();
    for &r in polyphone_readings(c) {
        set.insert(r.to_string());
    }
    let default_py = char_pinyin(c);
    if !default_py.is_empty() {
        set.insert(default_py);
    }
    let mut readings: Vec<String> = set.into_iter().collect();
    readings.sort();
    readings
}

/// Scores only differing character positions for same-length CJK pairs so identical affixes
/// (e.g. `点` in `三点` vs `四点`) do not falsely inflate phonetic similarity.
pub fn cjk_diff_phonetic_score(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().filter(|&c| is_cjk(c)).collect();
    let cb: Vec<char> = b.chars().filter(|&c| is_cjk(c)).collect();
    if ca.is_empty() || cb.is_empty() {
        return 0.0;
    }

    if ca.len() == cb.len() {
        let mut diff_scores = Vec::new();
        for i in 0..ca.len() {
            if ca[i] == cb[i] {
                continue;
            }
            let readings_a = char_readings(ca[i]);
            let readings_b = char_readings(cb[i]);

            let mut best = 0.0_f64;
            for pa in &readings_a {
                for pb in &readings_b {
                    if pa == pb {
                        best = 1.0;
                    } else if fuzzy_mandarin_syllable(pa) == fuzzy_mandarin_syllable(pb) {
                        best = best.max(0.88);
                    } else {
                        best = best.max(string_similarity(pa, pb) * 0.85);
                    }
                }
            }
            diff_scores.push(best);
        }
        if diff_scores.is_empty() {
            return 1.0;
        }
        diff_scores.iter().sum::<f64>() / diff_scores.len() as f64
    } else {
        let mut a_start = 0usize;
        let mut a_end = ca.len();
        let mut b_start = 0usize;
        let mut b_end = cb.len();

        while a_start < a_end && b_start < b_end && ca[a_start] == cb[b_start] {
            a_start += 1;
            b_start += 1;
        }
        while a_start < a_end && b_start < b_end && ca[a_end - 1] == cb[b_end - 1] {
            a_end -= 1;
            b_end -= 1;
        }
        if a_start >= a_end || b_start >= b_end {
            return 0.35;
        }

        let a_trim: String = ca[a_start..a_end].iter().collect();
        let b_trim: String = cb[b_start..b_end].iter().collect();
        let pa = to_pinyin_key(&a_trim).replace(' ', "");
        let pb = to_pinyin_key(&b_trim).replace(' ', "");
        let fpa = to_fuzzy_pinyin_key(&a_trim).replace(' ', "");
        let fpb = to_fuzzy_pinyin_key(&b_trim).replace(' ', "");
        string_similarity(&pa, &pb).max(string_similarity(&fpa, &fpb) * 0.92)
    }
}

pub fn cross_script_score(a: &str, b: &str) -> f64 {
    let sa = phonetic_skeleton(a);
    let sb = phonetic_skeleton(b);
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let is_vowel = |c: char| matches!(c, 'a' | 'e' | 'i' | 'o' | 'u');
    let ca: String = sa.chars().filter(|&c| !is_vowel(c)).collect();
    let cb: String = sb.chars().filter(|&c| !is_vowel(c)).collect();
    let full_sim = string_similarity(&sa, &sb);
    let cons_sim = if ca.len() >= 2 && cb.len() >= 2 {
        string_similarity(&ca, &cb)
    } else {
        0.0
    };
    full_sim.max(0.5 * full_sim + 0.5 * cons_sim)
}

fn is_mutable_numeral_char(c: char) -> bool {
    matches!(
        c,
        '零' | '〇'
            | '一'
            | '二'
            | '两'
            | '三'
            | '四'
            | '五'
            | '六'
            | '七'
            | '八'
            | '九'
            | '十'
            | '百'
            | '千'
            | '万'
            | '亿'
            | '0'..='9'
    )
}

fn is_mutable_time_or_number_word(word_lower: &str) -> bool {
    matches!(
        word_lower,
        // Chinese relative days, times, weekdays, months, durations
        "今天"
            | "明天"
            | "后天"
            | "昨天"
            | "前天"
            | "上午"
            | "下午"
            | "晚上"
            | "早上"
            | "中午"
            | "凌晨"
            | "傍晚"
            | "周一"
            | "周二"
            | "周三"
            | "周四"
            | "周五"
            | "周六"
            | "周日"
            | "周天"
            | "星期一"
            | "星期二"
            | "星期三"
            | "星期四"
            | "星期五"
            | "星期六"
            | "星期日"
            | "星期天"
            | "礼拜一"
            | "礼拜二"
            | "礼拜三"
            | "礼拜四"
            | "礼拜五"
            | "礼拜六"
            | "礼拜日"
            | "礼拜天"
            | "一月"
            | "二月"
            | "三月"
            | "四月"
            | "五月"
            | "六月"
            | "七月"
            | "八月"
            | "九月"
            | "十月"
            | "十一月"
            | "十二月"
            | "本月"
            | "下月"
            | "上月"
            | "今年"
            | "明年"
            | "去年"
            | "小时"
            | "分钟"
            | "秒"
            | "本周"
            | "下周"
            | "上周"
            | "刚才"
            | "待会儿"
            | "一会儿"
            // English weekdays, months, relative days/times, and number words
            | "monday"
            | "tuesday"
            | "wednesday"
            | "thursday"
            | "friday"
            | "saturday"
            | "sunday"
            | "mon"
            | "tue"
            | "tues"
            | "wed"
            | "thu"
            | "thur"
            | "thurs"
            | "fri"
            | "sat"
            | "sun"
            | "today"
            | "tomorrow"
            | "yesterday"
            | "tonight"
            | "morning"
            | "afternoon"
            | "evening"
            | "night"
            | "noon"
            | "midnight"
            | "am"
            | "pm"
            | "january"
            | "february"
            | "march"
            | "april"
            | "may"
            | "june"
            | "july"
            | "august"
            | "september"
            | "october"
            | "november"
            | "december"
            | "jan"
            | "feb"
            | "mar"
            | "apr"
            | "jun"
            | "jul"
            | "aug"
            | "sep"
            | "sept"
            | "oct"
            | "nov"
            | "dec"
            | "zero"
            | "one"
            | "two"
            | "three"
            | "four"
            | "five"
            | "six"
            | "seven"
            | "eight"
            | "nine"
            | "ten"
            | "eleven"
            | "twelve"
            | "first"
            | "second"
            | "third"
            | "fourth"
            | "fifth"
    )
}

/// Rejects pure numeral substitutions (`10->20`, `三点->四点`, `3pm->4pm`) and calendar/time
/// substitutions in both Chinese (`周二->周四`, `今天->明天`, `上午->下午`) and English
/// (`Monday->Tuesday`, `today->tomorrow`, `January->February`).
pub fn is_mutable_number_or_time_diff(wrong: &str, right: &str) -> bool {
    let w_trim = wrong.trim();
    let r_trim = right.trim();
    let w_lower = w_trim.to_lowercase();
    let r_lower = r_trim.to_lowercase();

    if is_mutable_time_or_number_word(&w_lower) && is_mutable_time_or_number_word(&r_lower) {
        return true;
    }

    // Check word-level trimmed diff first so phrases like "next Monday" -> "next Tuesday"
    // compare "monday" vs "tuesday" directly before char-level trimming strips "day".
    let w_words: Vec<&str> = w_lower.split_whitespace().collect();
    let r_words: Vec<&str> = r_lower.split_whitespace().collect();
    if w_words.len() > 1 || r_words.len() > 1 {
        let mut ws = 0;
        let mut we = w_words.len();
        let mut rs = 0;
        let mut re = r_words.len();
        while ws < we && rs < re && w_words[ws] == r_words[rs] {
            ws += 1;
            rs += 1;
        }
        while ws < we && rs < re && w_words[we - 1] == r_words[re - 1] {
            we -= 1;
            re -= 1;
        }
        if ws + 1 == we
            && rs + 1 == re
            && is_mutable_time_or_number_word(w_words[ws])
            && is_mutable_time_or_number_word(r_words[rs])
        {
            return true;
        }
    }

    let wa: Vec<char> = w_lower.chars().collect();
    let ra: Vec<char> = r_lower.chars().collect();
    let mut ws = 0;
    let mut we = wa.len();
    let mut rs = 0;
    let mut re = ra.len();

    while ws < we && rs < re && wa[ws] == ra[rs] {
        ws += 1;
        rs += 1;
    }
    while ws < we && rs < re && wa[we - 1] == ra[re - 1] {
        we -= 1;
        re -= 1;
    }

    if ws < we && rs < re {
        let w_rem = &wa[ws..we];
        let r_rem = &ra[rs..re];
        if w_rem.iter().all(|&c| is_mutable_numeral_char(c))
            && r_rem.iter().all(|&c| is_mutable_numeral_char(c))
        {
            return true;
        }
        let w_str: String = w_rem.iter().collect();
        let r_str: String = r_rem.iter().collect();
        if is_mutable_time_or_number_word(&w_str) && is_mutable_time_or_number_word(&r_str) {
            return true;
        }
    }

    false
}

pub fn evaluate_pair(wrong: &str, right: &str) -> PairPhoneticEvaluation {
    if is_mutable_number_or_time_diff(wrong, right) {
        return PairPhoneticEvaluation::new(0.0, MatchKind::Contextual, true);
    }

    let compact = |s: &str| -> String {
        fold_latin_str(s)
            .chars()
            .filter(|&c| !c.is_whitespace() && c != '-' && c != '_')
            .collect()
    };

    let w_compact = compact(wrong);
    let r_compact = compact(right);
    if !w_compact.is_empty() && w_compact == r_compact && wrong != right {
        return PairPhoneticEvaluation::new(1.0, MatchKind::CasingSpacing, false);
    }

    let w_has_cjk = wrong.chars().any(is_cjk);
    let r_has_cjk = right.chars().any(is_cjk);

    if w_has_cjk && r_has_cjk {
        let score = cjk_diff_phonetic_score(wrong, right);
        let kind = if score >= 0.99 {
            MatchKind::Homophone
        } else {
            MatchKind::FuzzyPhonetic
        };
        PairPhoneticEvaluation::new(score, kind, false)
    } else if w_has_cjk != r_has_cjk {
        let score = cross_script_score(wrong, right);
        PairPhoneticEvaluation::new(score, MatchKind::CrossScript, false)
    } else {
        let edit_sim = string_similarity(&w_compact, &r_compact);
        let skel_sim = cross_script_score(wrong, right);
        PairPhoneticEvaluation::new(edit_sim.max(skel_sim), MatchKind::Orthographic, false)
    }
}

pub fn classify_term_kind(term: &str) -> TermKind {
    let has_cjk = term.chars().any(is_cjk);
    let has_latin = term.chars().any(is_latin_or_digit);
    if has_cjk && has_latin {
        return TermKind::MixedTerm;
    }
    if has_latin && !has_cjk {
        return if term.contains(' ') {
            TermKind::Phrase
        } else {
            TermKind::EnglishTerm
        };
    }
    if has_cjk {
        let len = term.chars().count();
        if len <= 3 {
            if let Some(last) = term.chars().last() {
                if matches!(last, '总' | '哥' | '姐' | '师' | '博' | '董' | '工' | '导') {
                    return TermKind::PersonName;
                }
            }
        }
        return if len > 4 {
            TermKind::Phrase
        } else {
            TermKind::ChineseTerm
        };
    }
    TermKind::Other
}

pub fn trigrams(s: &str) -> HashSet<String> {
    let chars: Vec<char> = s
        .to_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let mut out = HashSet::new();
    if chars.is_empty() {
        return out;
    }
    if chars.len() < 3 {
        out.insert(chars.into_iter().collect());
        return out;
    }
    for window in chars.windows(3) {
        out.insert(window.iter().collect());
    }
    out
}

pub fn trigram_jaccard(a: &str, b: &str) -> f64 {
    let ta = trigrams(a);
    let tb = trigrams(b);
    if ta.is_empty() || tb.is_empty() {
        return 0.0;
    }
    let inter = ta.intersection(&tb).count();
    let union = ta.union(&tb).count();
    if union == 0 {
        0.0
    } else {
        inter as f64 / union as f64
    }
}

/// Returns candidate fuzzy-pinyin keys for a short Chinese span (2..=5 CJK chars) by expanding
/// polyphone readings, capped at 16 combinations to avoid combinatorial blowup.
pub fn candidate_fuzzy_keys(cjk_window: &str) -> Vec<String> {
    let chars: Vec<char> = cjk_window.chars().filter(|&c| is_cjk(c)).collect();
    if chars.is_empty() || chars.len() > 5 {
        let k = to_fuzzy_pinyin_key(cjk_window);
        return if k.is_empty() { Vec::new() } else { vec![k] };
    }

    let mut partials: Vec<Vec<String>> = vec![Vec::new()];
    for ch in chars {
        let mut fuzzy_set: Vec<String> = char_readings(ch)
            .into_iter()
            .map(|r| fuzzy_mandarin_syllable(&r))
            .collect();
        fuzzy_set.sort();
        fuzzy_set.dedup();

        let mut next: Vec<Vec<String>> = Vec::new();
        'outer: for p in &partials {
            for r in &fuzzy_set {
                let mut combined = p.clone();
                combined.push(r.clone());
                next.push(combined);
                if next.len() >= 16 {
                    break 'outer;
                }
            }
        }
        partials = next;
    }

    let mut result: Vec<String> = partials
        .into_iter()
        .map(|parts| parts.join(" "))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    result.sort();
    result
}
