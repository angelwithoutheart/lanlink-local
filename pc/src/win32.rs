use std::mem::size_of;
use windows::core::{w, GUID, HSTRING};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, SetLastError, ERROR_ALREADY_EXISTS, ERROR_SUCCESS, FALSE, HANDLE,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_GUID, NIF_INFO, NIF_TIP, NIIF_INFO, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, MESSAGEBOX_STYLE};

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
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        uFlags: NIF_GUID | NIF_INFO,
        dwInfoFlags: NIIF_INFO,
        guidItem: GUID::from_u128(TRAY_GUID),
        ..Default::default()
    };
    copy_wide(&mut data.szInfoTitle, "LanLink — низкий заряд");
    copy_wide(
        &mut data.szInfo,
        &format!("{phone_name}: {level}%. Подключите телефон к зарядке."),
    );
    let shown = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
    if shown == FALSE {
        crate::logging::error(&format!(
            "low battery balloon failed: {}",
            std::io::Error::last_os_error()
        ));
    }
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
