use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use tokio::sync::broadcast;
use tracing::info;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_CAPITAL, VK_CONTROL, VK_F13, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MENU, VK_RCONTROL, VK_RETURN, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PostThreadMessageW, SetWindowsHookExW,
    TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, MSG, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};
use wrenkey_core::{now_epoch_ms, HotkeyBinding, HotkeyEvent, HotkeyMonitor, Result, WrenKeyError};

use crate::hotkey_state::{
    is_synthetic_event_user_data, HotkeyModifiers, HotkeyPhase, HotkeyRawInput, HotkeyRawKind,
    HotkeyStateMachine, LogicalKey,
};

#[derive(Debug, Clone, Copy)]
enum WinHookSignal {
    Key {
        msg: u32,
        vk_code: u32,
        extra_info: usize,
        timestamp_ms: i64,
    },
    Shutdown,
}

thread_local! {
    static HOOK_TX: RefCell<Option<SyncSender<WinHookSignal>>> = const { RefCell::new(None) };
}

/// Low-level Win32 keyboard hook callback. Strictly non-blocking: copies scalar fields into
/// a bounded channel via `try_send` and immediately chains `CallNextHookEx`.
unsafe extern "system" fn low_level_keyboard_proc(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code >= 0 && lparam.0 != 0 {
        let kbd = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
        let msg = wparam.0 as u32;
        if matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP) {
            let extra = kbd.dwExtraInfo;
            if !is_synthetic_event_user_data(extra as i64) {
                let sig = WinHookSignal::Key {
                    msg,
                    vk_code: kbd.vkCode,
                    extra_info: extra,
                    timestamp_ms: now_epoch_ms(),
                };
                HOOK_TX.with(|cell| {
                    if let Ok(borrow) = cell.try_borrow() {
                        if let Some(ref tx) = *borrow {
                            let _ = tx.try_send(sig);
                        }
                    }
                });
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

struct RunningWinSession {
    hook_thread_id: u32,
    signal_tx: SyncSender<WinHookSignal>,
    hook_thread: Option<JoinHandle<()>>,
    worker_thread: Option<JoinHandle<()>>,
}

/// Windows push-to-talk hotkey monitor using a dedicated Win32 `WH_KEYBOARD_LL` message-loop thread
/// (`RightAlt` / `VK_RMENU` default; supports `RightCtrl`, `CapsLock`, `F13`, `RightCommand`).
pub struct WindowsHotkeyMonitor {
    binding: HotkeyBinding,
    hold_debounce_ms: u64,
    tx: broadcast::Sender<HotkeyEvent>,
    active_flag: Arc<AtomicBool>,
    session: Mutex<Option<RunningWinSession>>,
}

impl std::fmt::Debug for WindowsHotkeyMonitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowsHotkeyMonitor")
            .field("binding", &self.binding)
            .field("hold_debounce_ms", &self.hold_debounce_ms)
            .field("active", &self.active_flag.load(Ordering::SeqCst))
            .finish()
    }
}

impl Default for WindowsHotkeyMonitor {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsHotkeyMonitor {
    pub fn new() -> Self {
        Self::with_config(HotkeyBinding::RightAlt, 180)
    }

    pub fn with_config(binding: HotkeyBinding, hold_debounce_ms: u64) -> Self {
        let (tx, _) = broadcast::channel(64);
        Self {
            binding,
            hold_debounce_ms,
            tx,
            active_flag: Arc::new(AtomicBool::new(false)),
            session: Mutex::new(None),
        }
    }
}

impl Drop for WindowsHotkeyMonitor {
    fn drop(&mut self) {
        self.stop();
    }
}

impl HotkeyMonitor for WindowsHotkeyMonitor {
    fn start(&self) -> Result<()> {
        let mut guard = self
            .session
            .lock()
            .map_err(|_| WrenKeyError::Platform("hotkey monitor mutex poisoned".to_string()))?;
        if guard.is_some() && self.active_flag.load(Ordering::SeqCst) {
            return Ok(());
        }

        let (signal_tx, signal_rx) = mpsc::sync_channel::<WinHookSignal>(256);
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<u32>>(1);
        let signal_tx_hook = signal_tx.clone();
        let active_hook = Arc::clone(&self.active_flag);

        let hook_thread = thread::Builder::new()
            .name("wrenkey-win-ll-hook".to_string())
            .spawn(move || {
                let tid = unsafe { GetCurrentThreadId() };
                HOOK_TX.with(|cell| {
                    *cell.borrow_mut() = Some(signal_tx_hook);
                });

                let hook = match unsafe {
                    SetWindowsHookExW(WH_KEYBOARD_LL, Some(low_level_keyboard_proc), None, 0)
                } {
                    Ok(h) => h,
                    Err(e) => {
                        HOOK_TX.with(|cell| {
                            *cell.borrow_mut() = None;
                        });
                        let _ = ready_tx.send(Err(WrenKeyError::Platform(format!(
                            "SetWindowsHookExW(WH_KEYBOARD_LL) failed: {e}"
                        ))));
                        return;
                    }
                };

                active_hook.store(true, Ordering::SeqCst);
                let _ = ready_tx.send(Ok(tid));

                let mut msg = MSG::default();
                loop {
                    let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
                    if ret.0 <= 0 {
                        break;
                    }
                    unsafe {
                        let _ = TranslateMessage(&msg);
                        let _ = DispatchMessageW(&msg);
                    }
                }

                unsafe {
                    let _ = UnhookWindowsHookEx(hook);
                }
                HOOK_TX.with(|cell| {
                    *cell.borrow_mut() = None;
                });
                active_hook.store(false, Ordering::SeqCst);
            })
            .map_err(|e| {
                WrenKeyError::Platform(format!("failed to spawn Win32 hook thread: {e}"))
            })?;

        let hook_thread_id = match ready_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Ok(tid)) => tid,
            Ok(Err(err)) => {
                let _ = hook_thread.join();
                return Err(err);
            }
            Err(_) => {
                let _ = hook_thread.join();
                return Err(WrenKeyError::Platform(
                    "timed out starting Windows WH_KEYBOARD_LL hook".to_string(),
                ));
            }
        };

        let binding = self.binding.clone();
        let hold_debounce_ms = self.hold_debounce_ms;
        let tx = self.tx.clone();
        let worker_thread = match thread::Builder::new()
            .name("wrenkey-win-hotkey-worker".to_string())
            .spawn(move || {
                run_win_hotkey_worker(binding, hold_debounce_ms, signal_rx, tx);
            }) {
            Ok(handle) => handle,
            Err(e) => {
                unsafe {
                    let _ = PostThreadMessageW(hook_thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
                let _ = hook_thread.join();
                return Err(WrenKeyError::Platform(format!(
                    "failed to spawn Windows hotkey worker: {e}"
                )));
            }
        };

        info!(
            binding = ?self.binding,
            "WindowsHotkeyMonitor started (WH_KEYBOARD_LL passive hook)"
        );
        *guard = Some(RunningWinSession {
            hook_thread_id,
            signal_tx,
            hook_thread: Some(hook_thread),
            worker_thread: Some(worker_thread),
        });
        Ok(())
    }

    fn stop(&self) {
        let taken = match self.session.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => None,
        };
        self.active_flag.store(false, Ordering::SeqCst);

        if let Some(mut sess) = taken {
            unsafe {
                let _ = PostThreadMessageW(sess.hook_thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
            }
            let _ = sess.signal_tx.try_send(WinHookSignal::Shutdown);
            if let Some(h) = sess.hook_thread.take() {
                let _ = h.join();
            }
            if let Some(w) = sess.worker_thread.take() {
                let _ = w.join();
            }
        }
    }

    fn subscribe(&self) -> broadcast::Receiver<HotkeyEvent> {
        self.tx.subscribe()
    }

    fn is_active(&self) -> bool {
        self.active_flag.load(Ordering::SeqCst)
    }
}

fn run_win_hotkey_worker(
    binding: HotkeyBinding,
    hold_debounce_ms: u64,
    signal_rx: mpsc::Receiver<WinHookSignal>,
    tx: broadcast::Sender<HotkeyEvent>,
) {
    let mut sm = HotkeyStateMachine::new(binding, hold_debounce_ms);

    loop {
        let wait = match sm.phase() {
            HotkeyPhase::PendingHold { started_at_ms } => {
                let elapsed = now_epoch_ms().saturating_sub(started_at_ms).max(0) as u64;
                Duration::from_millis(hold_debounce_ms.saturating_sub(elapsed).max(1))
            }
            _ => Duration::from_millis(500),
        };

        match signal_rx.recv_timeout(wait) {
            Ok(WinHookSignal::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(WinHookSignal::Key {
                msg,
                vk_code,
                extra_info,
                timestamp_ms,
            }) => {
                let kind = match msg {
                    WM_KEYDOWN | WM_SYSKEYDOWN => HotkeyRawKind::KeyDown,
                    WM_KEYUP | WM_SYSKEYUP => HotkeyRawKind::KeyUp,
                    _ => continue,
                };
                let key = map_win_vk(vk_code);
                let modifiers = query_win_modifiers(vk_code);
                let raw =
                    HotkeyRawInput::new(kind, key, modifiers, extra_info as i64, timestamp_ms);
                if let Some(ev) = sm.handle(raw) {
                    let _ = tx.send(ev);
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }

        if let Some(ev) = sm.poll_hold_threshold(now_epoch_ms()) {
            let _ = tx.send(ev);
        }
    }
}

fn key_down(vk: u16) -> bool {
    (unsafe { GetAsyncKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
}

fn query_win_modifiers(current_vk: u32) -> HotkeyModifiers {
    let shift = key_down(VK_SHIFT.0) || key_down(VK_LSHIFT.0) || key_down(VK_RSHIFT.0);
    let control = key_down(VK_CONTROL.0) || key_down(VK_LCONTROL.0) || key_down(VK_RCONTROL.0);
    let option = key_down(VK_MENU.0) || key_down(VK_LMENU.0) || key_down(VK_RMENU.0);
    let command = key_down(VK_LWIN.0) || key_down(VK_RWIN.0);
    let caps_lock = current_vk == u32::from(VK_CAPITAL.0) || key_down(VK_CAPITAL.0);
    HotkeyModifiers {
        secondary_fn: false,
        command,
        control,
        option,
        shift,
        caps_lock,
    }
}

pub fn map_win_vk(vk_code: u32) -> LogicalKey {
    let vk = vk_code as u16;
    if vk == VK_RMENU.0 {
        LogicalKey::RightAlt
    } else if vk == VK_RCONTROL.0 {
        LogicalKey::RightCtrl
    } else if vk == VK_RWIN.0 {
        LogicalKey::RightCommand
    } else if vk == VK_CAPITAL.0 {
        LogicalKey::CapsLock
    } else if vk == VK_F13.0 {
        LogicalKey::F13
    } else if vk == VK_RETURN.0 {
        LogicalKey::Return
    } else {
        LogicalKey::Other(vk)
    }
}
