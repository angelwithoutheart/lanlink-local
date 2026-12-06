use std::mem::size_of;
use std::path::{Path, PathBuf};
use windows::core::{w, GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS,
    FALSE, HANDLE, HGLOBAL, HWND,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    ShellExecuteW, Shell_NotifyIconW, NIF_GUID, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_MODIFY,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, MESSAGEBOX_STYLE, SW_SHOWNORMAL,
};

/// Stable identity for the LanLink tray icon. It lets the balloon reference the
/// existing icon without a second `Shell_NotifyIconW(NIM_ADD)`.
pub const TRAY_GUID: u128 = 0x4c616e4c_696e_4b00_8a2f_1d3c5e7f9a01;

pub fn set_dpi_awareness() -> windows::core::Result<()> {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) }
}

/// Holds a process-wide named mutex for the lifetime of the app.
pub struct SingleInstance {
    handle: HANDLE,
}

impl SingleInstance {
    pub fn acquire(name: &str) -> windows::core::Result<Option<Self>> {
        let name = HSTRING::from(name);
        unsafe { SetLastError(ERROR_SUCCESS) };
        let handle = unsafe { CreateMutexW(None, false, &name)? };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe {
                let _ = CloseHandle(handle);
            }
            Ok(None)
        } else {
            Ok(Some(Self { handle }))
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

pub fn fatal_message(message: &str) {
    let text = HSTRING::from(message);
    unsafe {
        MessageBoxW(
            None,
            &text,
            w!("LanLink"),
            MESSAGEBOX_STYLE(MB_OK.0 | MB_ICONERROR.0),
        );
    }
}

/// `tray-icon` 0.28 updates only `uID` and forgets `NIF_GUID` when the icon
/// was registered with a stable GUID, so its `set_tooltip` silently misses the
/// icon. Update the tooltip by GUID ourselves.
pub fn set_tray_tooltip(tooltip: &str) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        uFlags: NIF_GUID | NIF_TIP,
        guidItem: GUID::from_u128(TRAY_GUID),
        ..Default::default()
    };
    copy_wide(&mut data.szTip, tooltip);
    let updated = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    if updated == FALSE {
        crate::logging::error(&format!(
            "tray tooltip update failed: {}",
            std::io::Error::last_os_error()
        ));
    }
}

pub fn notify_low_battery(phone_name: &str, level: u8) {
    notify_tray(
        "LanLink — низкий заряд",
        &format!("{phone_name}: {level}%. Подключите телефон к зарядке."),
    );
}

/// Non-modal tray balloon. Used for low battery and file transfer results.
pub fn notify_tray(title: &str, body: &str) {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        uFlags: NIF_GUID | NIF_INFO,
        dwInfoFlags: NIIF_INFO,
        guidItem: GUID::from_u128(TRAY_GUID),
        ..Default::default()
    };
    copy_wide(&mut data.szInfoTitle, title);
    copy_wide(&mut data.szInfo, body);
    let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    if shown == FALSE {
        crate::logging::error(&format!(
            "tray balloon failed: {}",
            std::io::Error::last_os_error()
        ));
    }
}

pub fn open_path(path: &Path) -> Result<(), String> {
    let path = wide_path(path);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if result.0 as isize <= 32 {
        Err(format!("ShellExecuteW failed: {}", result.0 as isize))
    } else {
        Ok(())
    }
}

/// Reads CF_UNICODETEXT from the Windows clipboard.
pub fn get_clipboard_text() -> Result<Option<String>, String> {
    with_clipboard(|| {
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32) }.is_err() {
            return Ok(None);
        }
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT.0 as u32) }
            .map_err(|error| format!("GetClipboardData: {error}"))?;
        if handle.0.is_null() {
            return Ok(None);
        }
        let memory = HGLOBAL(handle.0);
        let pointer = unsafe { GlobalLock(memory) } as *const u16;
        if pointer.is_null() {
            return Err("GlobalLock(CF_UNICODETEXT) returned null".to_string());
        }
        let mut len = 0usize;
        // 8 MiB of UTF-16 is far beyond the 64 KiB clipboard contract and
        // protects against a malformed owner without a terminator.
        while len < 4 * 1024 * 1024 && unsafe { *pointer.add(len) } != 0 {
            len += 1;
        }
        let text = unsafe { std::slice::from_raw_parts(pointer, len) };
        let text = String::from_utf16_lossy(text);
        let _ = unsafe { GlobalUnlock(memory) };
        Ok(Some(text))
    })
}

/// Writes CF_UNICODETEXT to the Windows clipboard. The HGLOBAL ownership is
/// transferred to the clipboard on success.
pub fn set_clipboard_text(text: &str) -> Result<(), String> {
    let mut utf16: Vec<u16> = text.encode_utf16().collect();
    utf16.push(0);
    let bytes = utf16.len() * size_of::<u16>();
    with_clipboard(|| {
        unsafe { EmptyClipboard() }.map_err(|error| format!("EmptyClipboard: {error}"))?;
        let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }
            .map_err(|error| format!("GlobalAlloc: {error}"))?;
        let pointer = unsafe { GlobalLock(memory) } as *mut u16;
        if pointer.is_null() {
            let _ = unsafe { GlobalFree(Some(memory)) };
            return Err("GlobalLock(GlobalAlloc) returned null".to_string());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(utf16.as_ptr(), pointer, utf16.len());
            let _ = GlobalUnlock(memory);
        }
        match unsafe { SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(memory.0))) } {
            Ok(_) => Ok(()),
            Err(error) => {
                let _ = unsafe { GlobalFree(Some(memory)) };
                Err(format!("SetClipboardData: {error}"))
            }
        }
    })
}

fn with_clipboard<T>(action: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    for attempt in 0..6 {
        match unsafe { OpenClipboard(None) } {
            Ok(()) => {
                let result = action();
                let _ = unsafe { CloseClipboard() };
                return result;
            }
            Err(error) if attempt < 5 => {
                let _ = error;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            Err(error) => return Err(format!("OpenClipboard: {error}")),
        }
    }
    Err("OpenClipboard: clipboard is busy".to_string())
}

/// Native multi-select file picker. Must run off the tray message thread.
pub fn pick_files() -> Result<Vec<PathBuf>, String> {
    let mut buffer = vec![0u16; 64 * 1024];
    let filter = "Все файлы\0*.*\0\0".encode_utf16().collect::<Vec<_>>();
    let title = "Выберите файлы для отправки на телефон"
        .encode_utf16()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: HWND::default(),
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_ALLOWMULTISELECT
            | OFN_EXPLORER
            | OFN_FILEMUSTEXIST
            | OFN_PATHMUSTEXIST
            | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    let accepted = unsafe { GetOpenFileNameW(&mut dialog) };
    if accepted == FALSE {
        return Ok(Vec::new());
    }

    let end = buffer
        .iter()
        .position(|value| *value == 0)
        .unwrap_or(buffer.len());
    let first = String::from_utf16_lossy(&buffer[..end]);
    let mut segments = Vec::new();
    let mut offset = end + 1;
    while offset < buffer.len() {
        let tail_end = buffer[offset..]
            .iter()
            .position(|value| *value == 0)
            .map(|index| offset + index)
            .unwrap_or(buffer.len());
        if tail_end == offset {
            break;
        }
        segments.push(String::from_utf16_lossy(&buffer[offset..tail_end]));
        offset = tail_end + 1;
    }

    if segments.is_empty() {
        Ok(vec![PathBuf::from(first)])
    } else {
        let directory = PathBuf::from(first);
        Ok(segments
            .into_iter()
            .map(|name| directory.join(name))
            .collect())
    }
}

fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn copy_wide(dst: &mut [u16], value: &str) {
    if dst.is_empty() {
        return;
    }
    let end = dst.len() - 1;
    let mut chars = value.encode_utf16();
    for slot in dst.iter_mut().take(end) {
        match chars.next() {
            Some(character) => *slot = character,
            None => {
                *slot = 0;
                return;
            }
        }
    }
    dst[dst.len() - 1] = 0;
}

#[cfg(test)]
mod tests {
    use super::copy_wide;

    #[test]
    fn wide_copy_terminates_and_truncates() {
        let mut short = [1u16; 4];
        copy_wide(&mut short, "abc");
        assert_eq!(&short[..4], &[97, 98, 99, 0]);

        let mut long = [1u16; 4];
        copy_wide(&mut long, "abcdef");
        assert_eq!(&long[..4], &[97, 98, 99, 0]);
    }
}
