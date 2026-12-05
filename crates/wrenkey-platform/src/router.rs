use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionTargetProfile {
    Native,
    Terminal,
    ElectronChromium,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionRoute {
    UnicodeChunks,
    TransientPaste,
}

pub struct TextInjectionRouter;

impl TextInjectionRouter {
    pub const LONG_DELTA_GRAPHEME_THRESHOLD: usize = 12;

    const ELECTRON_EXACT_IDS: &'static [&'static str] = &[
        // macOS bundle IDs
        "com.microsoft.vscode",
        "com.microsoft.vscodeinsiders",
        "com.todesktop.230313mzl4w4u92",
        "com.google.chrome",
        "com.google.chrome.canary",
        "com.google.chrome.beta",
        "com.brave.browser",
        "company.thebrowser.browser",
        "com.microsoft.edgemac",
        "org.chromium.chromium",
        "md.obsidian",
        "com.tinyspeck.slackmacgap",
        "com.hnc.discord",
        "com.tencent.xinwechat",
        "com.bytedance.feishu",
        "com.electron.lark",
        "notion.id",
        "com.linear",
        "com.figma.desktop",
        "com.openai.chat",
        "com.anthropic.claudefordesktop",
        // Windows process names
        "code.exe",
        "code - insiders.exe",
        "cursor.exe",
        "chrome.exe",
        "msedge.exe",
        "brave.exe",
        "slack.exe",
        "obsidian.exe",
        "discord.exe",
        "wechat.exe",
        "feishu.exe",
        "lark.exe",
        "notion.exe",
        "figma.exe",
        "claude.exe",
        "chatgpt.exe",
    ];

    const ELECTRON_PREFIXES: &'static [&'static str] =
        &["com.electron.", "com.todesktop.", "com.microsoft.vscode"];

    const TERMINAL_EXACT_IDS: &'static [&'static str] = &[
        // macOS bundle IDs
        "com.apple.terminal",
        "com.googlecode.iterm2",
        "org.alacritty",
        "net.kovidgoyal.kitty",
        "com.github.wez.wezterm",
        "dev.warp.warp-stable",
        "com.mitchellh.ghostty",
        // Windows process names
        "windowsterminal.exe",
        "wt.exe",
        "cmd.exe",
        "powershell.exe",
        "pwsh.exe",
        "alacritty.exe",
        "wezterm-gui.exe",
    ];

    pub fn is_electron_or_chromium(app_id: Option<&str>) -> bool {
        let Some(raw) = app_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let lower = raw.to_ascii_lowercase();
        if Self::ELECTRON_EXACT_IDS.contains(&lower.as_str()) {
            return true;
        }
        Self::ELECTRON_PREFIXES.iter().any(|p| lower.starts_with(p))
    }

    pub fn is_terminal(app_id: Option<&str>) -> bool {
        let Some(raw) = app_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let lower = raw.to_ascii_lowercase();
        Self::TERMINAL_EXACT_IDS.contains(&lower.as_str())
    }

    pub fn profile_for(app_id: Option<&str>) -> InjectionTargetProfile {
        if Self::is_electron_or_chromium(app_id) {
            InjectionTargetProfile::ElectronChromium
        } else if Self::is_terminal(app_id) {
            InjectionTargetProfile::Terminal
        } else {
            InjectionTargetProfile::Native
        }
    }

    pub fn backspace_delay_ms(profile: InjectionTargetProfile) -> u64 {
        match profile {
            InjectionTargetProfile::Native => 2,
            InjectionTargetProfile::Terminal => 3,
            InjectionTargetProfile::ElectronChromium => 5,
        }
    }

    pub fn unicode_chunk_delay_ms(profile: InjectionTargetProfile) -> u64 {
        match profile {
            InjectionTargetProfile::Native => 2,
            InjectionTargetProfile::Terminal => 3,
            InjectionTargetProfile::ElectronChromium => 5,
        }
    }

    pub fn pre_paste_delay_ms(profile: InjectionTargetProfile) -> u64 {
        match profile {
            InjectionTargetProfile::ElectronChromium => 50,
            InjectionTargetProfile::Native | InjectionTargetProfile::Terminal => 25,
        }
    }

    pub fn contains_ascii_letter(text: &str) -> bool {
        text.bytes().any(|b| b.is_ascii_alphabetic())
    }

    pub fn contains_non_ascii(text: &str) -> bool {
        !text.is_ascii()
    }

    pub fn select_route(
        insert_text: &str,
        _is_final: bool,
        profile: InjectionTargetProfile,
        is_cjk_ime_active: bool,
    ) -> InjectionRoute {
        if insert_text.is_empty() {
            return InjectionRoute::UnicodeChunks;
        }
        let grapheme_count = insert_text.graphemes(true).count();
        if grapheme_count > Self::LONG_DELTA_GRAPHEME_THRESHOLD {
            return InjectionRoute::TransientPaste;
        }
        // Electron/Chromium NSTextInputClient/IME frequently drops multi-char or non-ASCII synthetic keystrokes.
        if profile == InjectionTargetProfile::ElectronChromium
            && (grapheme_count > 1 || Self::contains_non_ascii(insert_text))
        {
            return InjectionRoute::TransientPaste;
        }
        // Active CJK IMEs can hijack synthetic ASCII letters into preedit composition.
        if is_cjk_ime_active && Self::contains_ascii_letter(insert_text) {
            return InjectionRoute::TransientPaste;
        }
        InjectionRoute::UnicodeChunks
    }
}

/// Splits `text` into chunks whose UTF-16 length never exceeds `max_utf16_units` (when possible
/// without splitting a single extended grapheme cluster or UTF-16 surrogate pair).
pub fn split_utf16_safe_chunks(text: &str, max_utf16_units: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    let limit = max_utf16_units.max(2);
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut current_utf16_len = 0usize;

    for grapheme in text.graphemes(true) {
        let g_utf16 = grapheme.encode_utf16().count();
        if current_utf16_len > 0 && current_utf16_len + g_utf16 > limit {
            chunks.push(std::mem::take(&mut current));
            current_utf16_len = 0;
        }
        current.push_str(grapheme);
        current_utf16_len += g_utf16;
    }

    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}
