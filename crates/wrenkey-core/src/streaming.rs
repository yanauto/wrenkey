use crate::models::StreamingEditDelta;

/// Incremental streaming text session (implemented by `core-builder`).
#[derive(Debug, Default, Clone)]
pub struct StreamingTextSession {
    rendered_text: String,
}

impl StreamingTextSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn current_text(&self) -> &str {
        &self.rendered_text
    }

    pub fn reset(&mut self) {
        self.rendered_text.clear();
    }

    pub fn apply_partial(&mut self, committed: &str, volatile: &str) -> StreamingEditDelta {
        let next = format!("{committed}{volatile}");
        self.apply_target(&next)
    }

    pub fn apply_final(&mut self, final_text: &str) -> StreamingEditDelta {
        self.apply_target(final_text)
    }

    fn apply_target(&mut self, target: &str) -> StreamingEditDelta {
        let old_chars: Vec<char> = self.rendered_text.chars().collect();
        let new_chars: Vec<char> = target.chars().collect();
        let lcp = old_chars
            .iter()
            .zip(new_chars.iter())
            .take_while(|(a, b)| a == b)
            .count();
        let delete_count = old_chars.len().saturating_sub(lcp);
        let insert_text: String = new_chars[lcp..].iter().collect();
        self.rendered_text = target.to_string();
        StreamingEditDelta::new(delete_count, insert_text)
    }
}
