use crate::models::PhoneticKeys;
use crate::traits::PhoneticMatcher;

/// Placeholder pluggable multilingual phonetic matcher (implemented by `core-builder`).
#[derive(Debug, Default, Clone)]
pub struct DefaultPhoneticMatcher;

impl DefaultPhoneticMatcher {
    pub fn new() -> Self {
        Self
    }
}

impl PhoneticMatcher for DefaultPhoneticMatcher {
    fn id(&self) -> &'static str {
        "default_multilingual"
    }

    fn supports_language(&self, _language: &str) -> bool {
        true
    }

    fn index_keys(&self, surface: &str) -> PhoneticKeys {
        let norm = surface.trim().to_ascii_lowercase();
        PhoneticKeys {
            pinyin_key: norm.clone(),
            fuzzy_key: norm.clone(),
            skeleton: norm,
        }
    }

    fn similarity_score(&self, wrong: &str, correct: &str) -> f64 {
        if wrong.trim().eq_ignore_ascii_case(correct.trim()) {
            1.0
        } else {
            0.0
        }
    }
}
