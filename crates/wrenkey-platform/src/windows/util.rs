use std::path::Path;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

pub fn to_wide_nul(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    wide
}

pub fn as_pcwstr(wide_nul: &[u16]) -> PCWSTR {
    PCWSTR(wide_nul.as_ptr())
}

/// Resolves the executable filename (e.g. `"Code.exe"`) for a Windows PID.
pub fn process_name_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = vec![0u16; 512];
    let mut len = buf.len() as u32;
    let res = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    unsafe {
        let _ = CloseHandle(handle);
    }
    res.ok()?;
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Path::new(&full)
        .file_name()
        .and_then(|s| s.to_str())
        .map(ToOwned::to_owned)
        .filter(|s| !s.is_empty())
}

/// Returns `(pid, exe_name)` for the current foreground Win32 window.
pub fn frontmost_process_info() -> Option<(u32, String)> {
    let hwnd: HWND = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return None;
    }
    let mut pid: u32 = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return None;
    }
    let name = process_name_for_pid(pid).unwrap_or_default();
    Some((pid, name))
}

pub fn frontmost_app_id() -> Option<String> {
    frontmost_process_info()
        .map(|(_, name)| name)
        .filter(|s| !s.is_empty())
}
