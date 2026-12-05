use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationTextPattern,
    IUIAutomationValuePattern, UIA_TextPatternId, UIA_ValuePatternId,
};
use wrenkey_core::{
    now_epoch_ms, EditEndReason, EditFinalizedCallback, FocusedTextObserver, InsertionAnchor,
    ObservedEditSession, PreInsertionContext, WrenKeyConfig,
};

use crate::router::TextInjectionRouter;
use crate::windows::util::{frontmost_process_info, process_name_for_pid};

const MAX_UIA_TEXT_CHARS: i32 = 20_000;
const CONTEXT_WINDOW_CHARS: usize = 64;

const DISALLOWED_SHELL_PROCESSES: &[&str] = &[
    "explorer.exe",
    "searchhost.exe",
    "startmenuexperiencehost.exe",
    "shellexperiencehost.exe",
    "textinputhost.exe",
    "lockapp.exe",
];

enum WinObserverCmd {
    ReturnPressed,
    NextHotkeyPressed,
    Stop,
}

struct ActiveWinSession {
    cmd_tx: SyncSender<WinObserverCmd>,
    worker_thread: Option<JoinHandle<()>>,
}

/// Background MTA COM `IUIAutomation` focused-text observer for Windows.
/// Skips own PID, password fields (`CurrentIsPassword`), and Windows shell/IME overlays.
pub struct WindowsEditObserver {
    config: WrenKeyConfig,
    active: Mutex<Option<ActiveWinSession>>,
}

impl Default for WindowsEditObserver {
    fn default() -> Self {
        Self::new(WrenKeyConfig::default())
    }
}

impl WindowsEditObserver {
    pub fn new(config: WrenKeyConfig) -> Self {
        Self {
            config,
            active: Mutex::new(None),
        }
    }

    pub fn is_disallowed_target(pid: u32, exe_name: Option<&str>) -> bool {
        let own_pid = unsafe { GetCurrentProcessId() };
        Self::is_disallowed_target_with_current_pid(pid, exe_name, own_pid)
    }

    pub fn is_disallowed_target_with_current_pid(
        pid: u32,
        exe_name: Option<&str>,
        current_pid: u32,
    ) -> bool {
        if pid == 0 || pid == current_pid {
            return true;
        }
        let Some(name) = exe_name.map(str::trim).filter(|s| !s.is_empty()) else {
            return false;
        };
        let lower = name.to_ascii_lowercase();
        DISALLOWED_SHELL_PROCESSES.contains(&lower.as_str())
    }
}

impl Drop for WindowsEditObserver {
    fn drop(&mut self) {
        self.stop_observing();
    }
}

impl FocusedTextObserver for WindowsEditObserver {
    fn capture_pre_insertion_context(&self) -> Option<PreInsertionContext> {
        let (tx, rx) = mpsc::sync_channel::<Option<PreInsertionContext>>(1);
        let handle = thread::Builder::new()
            .name("wrenkey-uia-snapshot".to_string())
            .spawn(move || {
                let _com = MtaComGuard::init();
                let ctx = capture_uia_pre_insertion_context();
                let _ = tx.send(ctx);
            })
            .ok()?;

        let res = rx.recv_timeout(Duration::from_millis(300)).ok().flatten();
        if res.is_some() {
            let _ = handle.join();
        }
        res
    }

    fn start_observing(&self, anchor: InsertionAnchor, on_finalized: EditFinalizedCallback) {
        self.stop_observing();

        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<WinObserverCmd>(32);
        let poll_interval =
            Duration::from_millis(self.config.edit_fallback_poll_interval_ms.max(100));
        let quiet_duration = Duration::from_millis(self.config.edit_quiet_finalize_ms.max(100));
        let hard_timeout = Duration::from_secs(self.config.edit_watch_timeout_secs.max(1));

        let worker_thread = thread::Builder::new()
            .name("wrenkey-uia-observer".to_string())
            .spawn(move || {
                let _com = MtaComGuard::init();
                run_uia_observation_loop(
                    anchor,
                    poll_interval,
                    quiet_duration,
                    hard_timeout,
                    cmd_rx,
                    on_finalized,
                );
            })
            .ok();

        if let Ok(mut guard) = self.active.lock() {
            *guard = Some(ActiveWinSession {
                cmd_tx,
                worker_thread,
            });
        }
    }

    fn notify_non_synthetic_return(&self) {
        if let Ok(guard) = self.active.lock() {
            if let Some(ref sess) = *guard {
                let _ = sess.cmd_tx.try_send(WinObserverCmd::ReturnPressed);
            }
        }
    }

    fn notify_next_hotkey_pressed(&self) {
        if let Ok(guard) = self.active.lock() {
            if let Some(ref sess) = *guard {
                let _ = sess.cmd_tx.try_send(WinObserverCmd::NextHotkeyPressed);
            }
        }
    }

    fn stop_observing(&self) {
        let taken = match self.active.lock() {
            Ok(mut guard) => guard.take(),
            Err(_) => None,
        };
        if let Some(mut sess) = taken {
            let _ = sess.cmd_tx.try_send(WinObserverCmd::Stop);
            if let Some(t) = sess.worker_thread.take() {
                let _ = t.join();
            }
        }
    }
}

struct MtaComGuard {
    should_uninit: bool,
}

impl MtaComGuard {
    fn init() -> Self {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            should_uninit: hr.is_ok(),
        }
    }
}

impl Drop for MtaComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

fn create_uia() -> Option<IUIAutomation> {
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }.ok()
}

fn read_element_text(element: &IUIAutomationElement) -> Option<String> {
    if let Ok(val_pattern) =
        unsafe { element.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) }
    {
        if let Ok(bstr) = unsafe { val_pattern.CurrentValue() } {
            return Some(bstr.to_string());
        }
    }

    if let Ok(text_pattern) =
        unsafe { element.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId) }
    {
        if let Ok(range) = unsafe { text_pattern.DocumentRange() } {
            if let Ok(bstr) = unsafe { range.GetText(MAX_UIA_TEXT_CHARS) } {
                return Some(bstr.to_string());
            }
        }
    }

    None
}

fn capture_uia_pre_insertion_context() -> Option<PreInsertionContext> {
    let uia = create_uia()?;
    let element = unsafe { uia.GetFocusedElement() }.ok()?;
    let pid = unsafe { element.CurrentProcessId() }.ok()? as u32;
    let exe_name = process_name_for_pid(pid).unwrap_or_default();
    if WindowsEditObserver::is_disallowed_target(pid, Some(&exe_name)) {
        return None;
    }

    let is_password = unsafe { element.CurrentIsPassword() }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    if is_password {
        return Some(PreInsertionContext {
            app_bundle_id: exe_name,
            context_before: String::new(),
            context_after: String::new(),
            insert_offset: 0,
            is_secure_field: true,
        });
    }

    if TextInjectionRouter::is_terminal(Some(&exe_name)) {
        return Some(PreInsertionContext {
            app_bundle_id: exe_name,
            context_before: String::new(),
            context_after: String::new(),
            insert_offset: 0,
            is_secure_field: false,
        });
    }

    let Some(text) = read_element_text(&element) else {
        return Some(PreInsertionContext {
            app_bundle_id: exe_name,
            context_before: String::new(),
            context_after: String::new(),
            insert_offset: 0,
            is_secure_field: false,
        });
    };

    let insert_offset = text.encode_utf16().count();
    let context_before: String = text
        .chars()
        .rev()
        .take(CONTEXT_WINDOW_CHARS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    Some(PreInsertionContext {
        app_bundle_id: exe_name,
        context_before,
        context_after: String::new(),
        insert_offset,
        is_secure_field: false,
    })
}

fn run_uia_observation_loop(
    anchor: InsertionAnchor,
    poll_interval: Duration,
    quiet_duration: Duration,
    hard_timeout: Duration,
    cmd_rx: mpsc::Receiver<WinObserverCmd>,
    on_finalized: EditFinalizedCallback,
) {
    let Some(uia) = create_uia() else {
        return;
    };
    let Ok(watched) = (unsafe { uia.GetFocusedElement() }) else {
        return;
    };
    let Ok(pid_raw) = (unsafe { watched.CurrentProcessId() }) else {
        return;
    };
    let target_pid = pid_raw as u32;
    let exe_name = process_name_for_pid(target_pid).unwrap_or_default();
    if WindowsEditObserver::is_disallowed_target(target_pid, Some(&exe_name)) {
        return;
    }
    let is_password = unsafe { watched.CurrentIsPassword() }
        .map(|b| b.as_bool())
        .unwrap_or(false);
    if is_password || TextInjectionRouter::is_terminal(Some(&exe_name)) {
        return;
    }

    let Some(initial_text) = read_element_text(&watched) else {
        return;
    };

    let mut last_observed = initial_text.clone();
    let mut last_non_empty = if initial_text.trim().is_empty() {
        anchor.inserted_text.clone()
    } else {
        initial_text.clone()
    };

    let hard_deadline = Instant::now() + hard_timeout;
    let mut quiet_deadline: Option<Instant> = None;
    let mut next_poll = Instant::now() + poll_interval;

    let poll_once =
        |last_obs: &mut String, last_ne: &mut String, quiet_dl: &mut Option<Instant>| {
            if let Some(text) = read_element_text(&watched) {
                if text != *last_obs {
                    *last_obs = text.clone();
                    if !text.trim().is_empty() {
                        *last_ne = text;
                    }
                    if *last_obs != initial_text {
                        *quiet_dl = Some(Instant::now() + quiet_duration);
                    }
                }
            }
        };

    let end_reason: Option<EditEndReason> = loop {
        let now = Instant::now();
        if now >= hard_deadline {
            poll_once(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
            break Some(EditEndReason::Timeout);
        }
        if let Some(qd) = quiet_deadline {
            if now >= qd {
                poll_once(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                break Some(EditEndReason::QuietAfterEdit);
            }
        }

        let mut next_wake = hard_deadline.min(next_poll);
        if let Some(qd) = quiet_deadline {
            next_wake = next_wake.min(qd);
        }
        let wait = next_wake.saturating_duration_since(now);

        match cmd_rx.recv_timeout(wait) {
            Ok(WinObserverCmd::Stop) | Err(RecvTimeoutError::Disconnected) => break None,
            Ok(WinObserverCmd::ReturnPressed) => {
                poll_once(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                break Some(EditEndReason::ReturnPressed);
            }
            Ok(WinObserverCmd::NextHotkeyPressed) => {
                poll_once(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                break Some(EditEndReason::NextHotkeyPressed);
            }
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= next_poll {
                    next_poll = Instant::now() + poll_interval;
                    let front_changed = frontmost_process_info()
                        .map(|(p, _)| p != target_pid)
                        .unwrap_or(false);
                    let focus_moved = front_changed
                        || unsafe { uia.GetFocusedElement() }
                            .ok()
                            .is_some_and(|current_el| {
                                !unsafe { uia.CompareElements(&watched, &current_el) }
                                    .map(|b| b.as_bool())
                                    .unwrap_or(true)
                            });
                    if focus_moved {
                        poll_once(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                        break Some(EditEndReason::FocusChanged);
                    }
                    poll_once(&mut last_observed, &mut last_non_empty, &mut quiet_deadline);
                }
            }
        }
    };

    if let Some(reason) = end_reason {
        let session = ObservedEditSession {
            anchor,
            final_observed_text: last_observed,
            last_non_empty_observed_text: last_non_empty,
            end_reason: reason,
            observed_at_ms: now_epoch_ms(),
        };
        on_finalized(session);
    }
}
