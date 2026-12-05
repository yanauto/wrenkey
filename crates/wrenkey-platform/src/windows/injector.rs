use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::task::JoinHandle;
use tracing::{debug, warn};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_V,
};
use wrenkey_core::{StreamingEditDelta, TextInjector, WrenKeyConstants};

use crate::router::{InjectionRoute, TextInjectionRouter};
use crate::windows::util::{as_pcwstr, frontmost_app_id, to_wide_nul};

const CF_UNICODETEXT: u32 = 13;
const EXCLUDE_MONITOR_FORMAT: &str = "ExcludeClipboardContentFromMonitorProcessing";
const CAN_INCLUDE_HISTORY_FORMAT: &str = "CanIncludeInClipboardHistory";

#[derive(Default)]
struct WinClipboardState {
    is_utterance_active: bool,
    saved_text: Option<Option<String>>,
    did_use_clipboard: bool,
    last_written_seq: Option<u32>,
    pending_restore_task: Option<JoinHandle<()>>,
}

/// Windows text injector using `SendInput(KEYEVENTF_UNICODE)` + bounded `VK_BACK` backspaces,
/// with clipboard-preserving `Ctrl+V` (marking Windows 11 Clipboard History exclusion flags)
/// for long deltas and Electron/Chromium applications.
pub struct WindowsTextInjector {
    clipboard_restore_delay_ms: u64,
    clipboard: Arc<Mutex<WinClipboardState>>,
    generation: Arc<AtomicU64>,
    cancelled: Arc<AtomicBool>,
}

impl Default for WindowsTextInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsTextInjector {
    pub const MAX_DELETE_COUNT_PER_DELTA: usize = 256;
    pub const MAX_CLIPBOARD_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;
    pub const DEFAULT_CLIPBOARD_RESTORE_DELAY_MS: u64 = 350;

    pub fn new() -> Self {
        Self::with_restore_delay_ms(Self::DEFAULT_CLIPBOARD_RESTORE_DELAY_MS)
    }

    pub fn with_restore_delay_ms(clipboard_restore_delay_ms: u64) -> Self {
        Self {
            clipboard_restore_delay_ms,
            clipboard: Arc::new(Mutex::new(WinClipboardState::default())),
            generation: Arc::new(AtomicU64::new(1)),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel_in_flight(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    fn is_aborted(&self, expected_gen: u64) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.generation.load(Ordering::SeqCst) != expected_gen
    }

    fn capture_clipboard_snapshot_if_needed(&self) {
        let already = self
            .clipboard
            .lock()
            .map(|s| s.saved_text.is_some())
            .unwrap_or(true);
        if already {
            return;
        }
        let snapshot = read_clipboard_unicode_text(Self::MAX_CLIPBOARD_SNAPSHOT_BYTES);
        if let Ok(mut s) = self.clipboard.lock() {
            if s.saved_text.is_none() {
                s.saved_text = Some(snapshot);
            }
        }
    }

    fn write_transient_clipboard(&self, text: &str) {
        self.capture_clipboard_snapshot_if_needed();
        if let Some(seq) = write_clipboard_unicode_transient(text) {
            if let Ok(mut s) = self.clipboard.lock() {
                s.did_use_clipboard = true;
                s.last_written_seq = Some(seq);
            }
        }
    }
}

#[async_trait]
impl TextInjector for WindowsTextInjector {
    fn begin_utterance(&self) {
        self.cancelled.store(false, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);

        let pending = if let Ok(mut s) = self.clipboard.lock() {
            s.is_utterance_active = true;
            s.pending_restore_task.take()
        } else {
            None
        };
        if let Some(handle) = pending {
            handle.abort();
        }
    }

    async fn apply_delta(&self, delta: &StreamingEditDelta, is_final: bool) {
        if delta.is_empty() {
            return;
        }
        let expected_gen = self.generation.load(Ordering::SeqCst);
        if self.is_aborted(expected_gen) {
            return;
        }

        let app_id = frontmost_app_id();
        let profile = TextInjectionRouter::profile_for(app_id.as_deref());

        if delta.delete_count > 0 {
            let safe_delete_count = delta.delete_count.min(Self::MAX_DELETE_COUNT_PER_DELTA);
            if delta.delete_count > Self::MAX_DELETE_COUNT_PER_DELTA {
                warn!(
                    requested = delta.delete_count,
                    clamped = safe_delete_count,
                    "Clamping oversized Windows backspace delta"
                );
            }
            let delay = Duration::from_millis(TextInjectionRouter::backspace_delay_ms(profile));
            for idx in 0..safe_delete_count {
                if self.is_aborted(expected_gen) {
                    return;
                }
                send_vk_tap(VK_BACK);
                if idx + 1 < safe_delete_count || !delta.insert_text.is_empty() {
                    tokio::time::sleep(delay).await;
                    if self.is_aborted(expected_gen) {
                        return;
                    }
                }
            }
        }

        if delta.insert_text.is_empty() || self.is_aborted(expected_gen) {
            return;
        }

        let route = TextInjectionRouter::select_route(&delta.insert_text, is_final, profile, false);

        match route {
            InjectionRoute::UnicodeChunks => {
                let delay =
                    Duration::from_millis(TextInjectionRouter::unicode_chunk_delay_ms(profile));
                let units: Vec<u16> = delta.insert_text.encode_utf16().collect();
                for chunk in units.chunks(WrenKeyConstants::MAX_UTF16_CHUNK_SIZE) {
                    if self.is_aborted(expected_gen) {
                        return;
                    }
                    send_unicode_units(chunk);
                    if units.len() > WrenKeyConstants::MAX_UTF16_CHUNK_SIZE {
                        tokio::time::sleep(delay).await;
                    }
                }
            }
            InjectionRoute::TransientPaste => {
                if self.is_aborted(expected_gen) {
                    return;
                }
                self.write_transient_clipboard(&delta.insert_text);
                let pre_paste =
                    Duration::from_millis(TextInjectionRouter::pre_paste_delay_ms(profile));
                tokio::time::sleep(pre_paste).await;
                if self.is_aborted(expected_gen) {
                    return;
                }
                send_ctrl_v();
            }
        }
    }

    fn end_utterance(&self) {
        let should_restore = if let Ok(mut s) = self.clipboard.lock() {
            s.is_utterance_active = false;
            if s.did_use_clipboard && s.saved_text.is_some() {
                true
            } else {
                s.saved_text = None;
                s.did_use_clipboard = false;
                s.last_written_seq = None;
                false
            }
        } else {
            false
        };

        if !should_restore {
            return;
        }

        let cb_state = Arc::clone(&self.clipboard);
        let delay = Duration::from_millis(self.clipboard_restore_delay_ms);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let task = handle.spawn(async move {
                tokio::time::sleep(delay).await;
                restore_clipboard_if_unchanged(&cb_state);
            });
            if let Ok(mut s) = self.clipboard.lock() {
                if let Some(prev) = s.pending_restore_task.replace(task) {
                    prev.abort();
                }
            }
        } else {
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                restore_clipboard_if_unchanged(&cb_state);
            });
        }
    }
}

fn synthetic_extra_info() -> usize {
    WrenKeyConstants::SYNTHETIC_EVENT_USER_DATA as usize
}

fn keyboard_input(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: synthetic_extra_info(),
            },
        },
    }
}

fn send_vk_tap(vk: VIRTUAL_KEY) {
    let inputs = [
        keyboard_input(vk, 0, KEYBD_EVENT_FLAGS(0)),
        keyboard_input(vk, 0, KEYEVENTF_KEYUP),
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_unicode_units(utf16_units: &[u16]) {
    if utf16_units.is_empty() {
        return;
    }
    let mut inputs = Vec::with_capacity(utf16_units.len() * 2);
    for &unit in utf16_units {
        inputs.push(keyboard_input(VIRTUAL_KEY(0), unit, KEYEVENTF_UNICODE));
        inputs.push(keyboard_input(
            VIRTUAL_KEY(0),
            unit,
            KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
        ));
    }
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn send_ctrl_v() {
    let inputs = [
        keyboard_input(VK_CONTROL, 0, KEYBD_EVENT_FLAGS(0)),
        keyboard_input(VK_V, 0, KEYBD_EVENT_FLAGS(0)),
        keyboard_input(VK_V, 0, KEYEVENTF_KEYUP),
        keyboard_input(VK_CONTROL, 0, KEYEVENTF_KEYUP),
    ];
    unsafe {
        let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

fn open_clipboard_with_retry() -> bool {
    for _ in 0..5 {
        if unsafe { OpenClipboard(None) }.is_ok() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    false
}

fn read_clipboard_unicode_text(max_bytes: usize) -> Option<String> {
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return None;
    }
    if !open_clipboard_with_retry() {
        return None;
    }

    let result = (|| -> Option<String> {
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT) }.ok()?;
        let hglobal = HGLOBAL(handle.0);
        let size = unsafe { GlobalSize(hglobal) };
        if size == 0 || size > max_bytes {
            return None;
        }
        let ptr = unsafe { GlobalLock(hglobal) } as *const u16;
        if ptr.is_null() {
            return None;
        }
        let max_units = size / 2;
        let slice = unsafe { std::slice::from_raw_parts(ptr, max_units) };
        let nul_pos = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..nul_pos]);
        unsafe {
            let _ = GlobalUnlock(hglobal);
        }
        Some(text)
    })();

    unsafe {
        let _ = CloseClipboard();
    }
    result
}

fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> bool {
    let Ok(hglobal) = (unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) }) else {
        return false;
    };
    let dst = unsafe { GlobalLock(hglobal) } as *mut u8;
    if dst.is_null() {
        unsafe {
            let _ = GlobalFree(hglobal);
        }
        return false;
    }
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        let _ = GlobalUnlock(hglobal);
    }
    if unsafe { SetClipboardData(format, HANDLE(hglobal.0)) }.is_err() {
        unsafe {
            let _ = GlobalFree(hglobal);
        }
        return false;
    }
    true
}

fn write_clipboard_unicode_transient(text: &str) -> Option<u32> {
    if !open_clipboard_with_retry() {
        return None;
    }

    let ok = (|| -> bool {
        if unsafe { EmptyClipboard() }.is_err() {
            return false;
        }
        let wide = to_wide_nul(text);
        let byte_slice =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        if !set_clipboard_bytes(CF_UNICODETEXT, byte_slice) {
            return false;
        }

        // Prevent Windows 11 Clipboard History (Win+V) and clipboard monitors from recording transient pastes.
        let zero_dword = 0u32.to_le_bytes();
        let exclude_name = to_wide_nul(EXCLUDE_MONITOR_FORMAT);
        let exclude_fmt = unsafe { RegisterClipboardFormatW(as_pcwstr(&exclude_name)) };
        if exclude_fmt != 0 {
            let _ = set_clipboard_bytes(exclude_fmt, &zero_dword);
        }
        let history_name = to_wide_nul(CAN_INCLUDE_HISTORY_FORMAT);
        let history_fmt = unsafe { RegisterClipboardFormatW(as_pcwstr(&history_name)) };
        if history_fmt != 0 {
            let _ = set_clipboard_bytes(history_fmt, &zero_dword);
        }
        true
    })();

    unsafe {
        let _ = CloseClipboard();
    }
    if ok {
        Some(unsafe { GetClipboardSequenceNumber() })
    } else {
        None
    }
}

fn restore_clipboard_if_unchanged(cb_state: &Arc<Mutex<WinClipboardState>>) {
    let payload = {
        let Ok(mut s) = cb_state.lock() else {
            return;
        };
        if s.is_utterance_active || !s.did_use_clipboard {
            return;
        }
        let (Some(saved), Some(expected_seq)) = (s.saved_text.take(), s.last_written_seq.take())
        else {
            return;
        };
        s.did_use_clipboard = false;
        s.pending_restore_task = None;
        (saved, expected_seq)
    };

    let (saved_text, expected_seq) = payload;
    let current_seq = unsafe { GetClipboardSequenceNumber() };
    if current_seq != expected_seq {
        debug!("Skipping Windows clipboard restore because user modified clipboard");
        return;
    }

    if let Some(original) = saved_text {
        let _ = write_clipboard_unicode_transient(&original);
    } else if open_clipboard_with_retry() {
        unsafe {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}
