use wrenkey_core::{HotkeyBinding, HotkeyEvent, WrenKeyConstants};

/// Synthetic event tag defined in `wrenkey-core` (`"WRKY"`).
pub const SYNTHETIC_USER_DATA_WRKY: i64 = WrenKeyConstants::SYNTHETIC_EVENT_USER_DATA;
/// Alternate synthetic event tag (`"WREN"`).
pub const SYNTHETIC_USER_DATA_WREN: i64 = 0x5752_454E;

/// Returns `true` when `user_data` matches WrenKey's synthetic event loop guard.
pub fn is_synthetic_event_user_data(user_data: i64) -> bool {
    user_data == SYNTHETIC_USER_DATA_WRKY || user_data == SYNTHETIC_USER_DATA_WREN
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HotkeyModifiers {
    pub secondary_fn: bool,
    pub command: bool,
    pub control: bool,
    pub option: bool,
    pub shift: bool,
    pub caps_lock: bool,
}

impl HotkeyModifiers {
    pub fn has_return_chord_modifier(self) -> bool {
        self.command || self.control || self.option || self.shift
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalKey {
    Fn,
    RightAlt,
    RightCtrl,
    RightCommand,
    CapsLock,
    F13,
    Return,
    KeypadEnter,
    Other(u16),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyRawKind {
    /// Modifier state change (macOS `kCGEventFlagsChanged`).
    FlagsChanged,
    /// Physical key press (`WM_KEYDOWN`/`WM_SYSKEYDOWN` on Windows, `kCGEventKeyDown` on macOS).
    KeyDown,
    /// Physical key release (`WM_KEYUP`/`WM_SYSKEYUP` on Windows).
    KeyUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyRawInput {
    pub kind: HotkeyRawKind,
    pub key: LogicalKey,
    pub modifiers: HotkeyModifiers,
    pub event_source_user_data: i64,
    pub timestamp_ms: i64,
}

impl HotkeyRawInput {
    pub fn new(
        kind: HotkeyRawKind,
        key: LogicalKey,
        modifiers: HotkeyModifiers,
        event_source_user_data: i64,
        timestamp_ms: i64,
    ) -> Self {
        Self {
            kind,
            key,
            modifiers,
            event_source_user_data,
            timestamp_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyPhase {
    Idle,
    PendingHold { started_at_ms: i64 },
    Recording,
    ChordCancelled,
}

/// Pure, cross-platform push-to-talk hotkey state machine shared by macOS and Windows hooks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotkeyStateMachine {
    binding: HotkeyBinding,
    hold_debounce_ms: u64,
    phase: HotkeyPhase,
}

impl HotkeyStateMachine {
    pub fn new(binding: HotkeyBinding, hold_debounce_ms: u64) -> Self {
        Self {
            binding,
            hold_debounce_ms,
            phase: HotkeyPhase::Idle,
        }
    }

    pub fn binding(&self) -> &HotkeyBinding {
        &self.binding
    }

    pub fn hold_debounce_ms(&self) -> u64 {
        self.hold_debounce_ms
    }

    pub fn phase(&self) -> HotkeyPhase {
        self.phase
    }

    pub fn reset(&mut self) {
        self.phase = HotkeyPhase::Idle;
    }

    pub fn set_binding(&mut self, binding: HotkeyBinding) {
        self.binding = binding;
        self.phase = HotkeyPhase::Idle;
    }

    pub fn handle(&mut self, input: HotkeyRawInput) -> Option<HotkeyEvent> {
        if is_synthetic_event_user_data(input.event_source_user_data) {
            return None;
        }

        let is_trigger = self.matches_binding_key(input.key);
        let has_other_modifiers = self.has_conflicting_modifiers(input.modifiers);

        match input.kind {
            HotkeyRawKind::FlagsChanged => {
                let trigger_active = self.is_binding_modifier_active(input.modifiers);
                self.handle_flags_changed(
                    is_trigger,
                    trigger_active,
                    has_other_modifiers,
                    input.timestamp_ms,
                )
            }
            HotkeyRawKind::KeyDown => {
                if is_trigger {
                    return self.handle_trigger_down(has_other_modifiers, input.timestamp_ms);
                }
                match self.phase {
                    HotkeyPhase::PendingHold { .. } | HotkeyPhase::Recording => {
                        self.phase = HotkeyPhase::ChordCancelled;
                        Some(HotkeyEvent::ChordCancelled)
                    }
                    HotkeyPhase::ChordCancelled => None,
                    HotkeyPhase::Idle => {
                        let is_return =
                            matches!(input.key, LogicalKey::Return | LogicalKey::KeypadEnter);
                        if is_return && !input.modifiers.has_return_chord_modifier() {
                            Some(HotkeyEvent::ReturnPressed)
                        } else {
                            None
                        }
                    }
                }
            }
            HotkeyRawKind::KeyUp => {
                if is_trigger {
                    self.handle_trigger_up()
                } else {
                    None
                }
            }
        }
    }

    pub fn poll_hold_threshold(&mut self, now_ms: i64) -> Option<HotkeyEvent> {
        let HotkeyPhase::PendingHold { started_at_ms } = self.phase else {
            return None;
        };
        if now_ms.saturating_sub(started_at_ms) >= self.hold_debounce_ms as i64 {
            self.phase = HotkeyPhase::Recording;
            return Some(HotkeyEvent::HoldStarted);
        }
        None
    }

    fn handle_trigger_down(
        &mut self,
        has_other_modifiers: bool,
        timestamp_ms: i64,
    ) -> Option<HotkeyEvent> {
        if has_other_modifiers {
            return match self.phase {
                HotkeyPhase::PendingHold { .. } | HotkeyPhase::Recording => {
                    self.phase = HotkeyPhase::ChordCancelled;
                    Some(HotkeyEvent::ChordCancelled)
                }
                HotkeyPhase::Idle | HotkeyPhase::ChordCancelled => None,
            };
        }
        if matches!(self.phase, HotkeyPhase::Idle) {
            if self.hold_debounce_ms == 0 {
                self.phase = HotkeyPhase::Recording;
                return Some(HotkeyEvent::HoldStarted);
            }
            self.phase = HotkeyPhase::PendingHold {
                started_at_ms: timestamp_ms,
            };
        }
        None
    }

    fn handle_trigger_up(&mut self) -> Option<HotkeyEvent> {
        match self.phase {
            HotkeyPhase::Idle => None,
            HotkeyPhase::PendingHold { .. } | HotkeyPhase::ChordCancelled => {
                self.phase = HotkeyPhase::Idle;
                None
            }
            HotkeyPhase::Recording => {
                self.phase = HotkeyPhase::Idle;
                Some(HotkeyEvent::Released)
            }
        }
    }

    fn handle_flags_changed(
        &mut self,
        is_trigger: bool,
        trigger_active: Option<bool>,
        has_other_modifiers: bool,
        timestamp_ms: i64,
    ) -> Option<HotkeyEvent> {
        if is_trigger {
            let pressed = match trigger_active {
                Some(active) => active,
                None => matches!(self.phase, HotkeyPhase::Idle),
            };
            return if pressed {
                self.handle_trigger_down(has_other_modifiers, timestamp_ms)
            } else {
                self.handle_trigger_up()
            };
        }

        if has_other_modifiers
            && matches!(
                self.phase,
                HotkeyPhase::PendingHold { .. } | HotkeyPhase::Recording
            )
        {
            self.phase = HotkeyPhase::ChordCancelled;
            return Some(HotkeyEvent::ChordCancelled);
        }

        // Defensive recovery when the OS drops the dedicated trigger key-up event.
        if trigger_active == Some(false) {
            return self.handle_trigger_up();
        }

        None
    }

    fn matches_binding_key(&self, key: LogicalKey) -> bool {
        match &self.binding {
            HotkeyBinding::Fn => key == LogicalKey::Fn,
            HotkeyBinding::RightAlt => key == LogicalKey::RightAlt,
            HotkeyBinding::RightCtrl => key == LogicalKey::RightCtrl,
            HotkeyBinding::RightCommand => key == LogicalKey::RightCommand,
            HotkeyBinding::CapsLock => key == LogicalKey::CapsLock,
            HotkeyBinding::F13 => key == LogicalKey::F13,
            HotkeyBinding::Custom { code } => matches_custom_code(code, key),
        }
    }

    fn is_binding_modifier_active(&self, m: HotkeyModifiers) -> Option<bool> {
        match &self.binding {
            HotkeyBinding::Fn => Some(m.secondary_fn),
            HotkeyBinding::RightAlt => Some(m.option),
            HotkeyBinding::RightCtrl => Some(m.control),
            HotkeyBinding::RightCommand => Some(m.command),
            HotkeyBinding::CapsLock => Some(m.caps_lock),
            HotkeyBinding::F13 | HotkeyBinding::Custom { .. } => None,
        }
    }

    fn has_conflicting_modifiers(&self, m: HotkeyModifiers) -> bool {
        match &self.binding {
            HotkeyBinding::Fn => m.command || m.control || m.option || m.shift,
            HotkeyBinding::RightAlt => m.command || m.control || m.shift || m.secondary_fn,
            HotkeyBinding::RightCtrl => m.command || m.option || m.shift || m.secondary_fn,
            HotkeyBinding::RightCommand => m.control || m.option || m.shift || m.secondary_fn,
            HotkeyBinding::CapsLock | HotkeyBinding::F13 | HotkeyBinding::Custom { .. } => {
                m.command || m.control || m.option || m.shift || m.secondary_fn
            }
        }
    }
}

fn matches_custom_code(code: &str, key: LogicalKey) -> bool {
    let trimmed = code.trim();
    if trimmed.eq_ignore_ascii_case("fn") {
        return key == LogicalKey::Fn;
    }
    if trimmed.eq_ignore_ascii_case("right_alt") || trimmed.eq_ignore_ascii_case("ralt") {
        return key == LogicalKey::RightAlt;
    }
    if trimmed.eq_ignore_ascii_case("right_ctrl") || trimmed.eq_ignore_ascii_case("rctrl") {
        return key == LogicalKey::RightCtrl;
    }
    if trimmed.eq_ignore_ascii_case("caps_lock") || trimmed.eq_ignore_ascii_case("capslock") {
        return key == LogicalKey::CapsLock;
    }
    if trimmed.eq_ignore_ascii_case("f13") {
        return key == LogicalKey::F13;
    }
    let parsed = if let Some(hex) = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
    {
        u16::from_str_radix(hex, 16).ok()
    } else {
        trimmed.parse::<u16>().ok()
    };
    matches!((parsed, key), (Some(expected), LogicalKey::Other(actual)) if expected == actual)
}
