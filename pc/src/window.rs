use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, KillTimer,
    PostMessageW, PostQuitMessage, RegisterClassW, SetTimer, TranslateMessage, MSG, WINDOW_STYLE,
    WM_APP, WM_DESTROY, WM_DISPLAYCHANGE, WM_TIMER, WNDCLASSW, WNDCLASS_STYLES, WS_EX_TOOLWINDOW,
};

pub const WM_APP_WAKE: u32 = WM_APP + 17;
const PAIRING_TIMER_ID: usize = 1;

static WINDOW_HWND: AtomicIsize = AtomicIsize::new(0);
static DISPLAY_CHANGED: AtomicBool = AtomicBool::new(false);
static UI_WAKE: AtomicBool = AtomicBool::new(false);
static TIMER_TICK: AtomicBool = AtomicBool::new(false);
static PAIRING_TIMER_ACTIVE: AtomicBool = AtomicBool::new(false);

pub struct HiddenWindow {
    hwnd: HWND,
}

impl HiddenWindow {
    pub fn create() -> windows::core::Result<Self> {
        let class_name = wide("LanLinkHiddenWindow.v1");
        let module = unsafe { GetModuleHandleW(None)? };
        let instance = HINSTANCE(module.0);
        let class = WNDCLASSW {
            style: WNDCLASS_STYLES(0),
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: Default::default(),
            hCursor: Default::default(),
            hbrBackground: Default::default(),
            lpszMenuName: PCWSTR::null(),
            lpszClassName: PCWSTR(class_name.as_ptr()),
        };
        unsafe {
            let _ = RegisterClassW(&class);
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW,
                PCWSTR(class_name.as_ptr()),
                w!("LanLink"),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance),
                None,
            )?
        };
        WINDOW_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
        Ok(Self { hwnd })
    }

    pub fn pump_one() -> bool {
        let mut message = MSG::default();
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 == 0 || result.0 == -1 {
            return false;
        }
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        true
    }
}

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        PAIRING_TIMER_ACTIVE.store(false, Ordering::SeqCst);
        WINDOW_HWND.store(0, Ordering::SeqCst);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

pub fn wake_ui() {
    let hwnd = WINDOW_HWND.load(Ordering::SeqCst);
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut _)),
            WM_APP_WAKE,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

pub fn set_pairing_timer(enabled: bool) {
    let raw = WINDOW_HWND.load(Ordering::SeqCst);
    if raw == 0 {
        PAIRING_TIMER_ACTIVE.store(false, Ordering::SeqCst);
        return;
    }
    // Idle tray rebuilds call this with `false`; do not touch Win32 again.
    if PAIRING_TIMER_ACTIVE.swap(enabled, Ordering::SeqCst) == enabled {
        return;
    }
    let hwnd = HWND(raw as *mut _);
    unsafe {
        if enabled {
            if SetTimer(Some(hwnd), PAIRING_TIMER_ID, 1000, None) == 0 {
                PAIRING_TIMER_ACTIVE.store(false, Ordering::SeqCst);
            }
        } else {
            let _ = KillTimer(Some(hwnd), PAIRING_TIMER_ID);
        }
    }
}

pub fn take_display_changed() -> bool {
    DISPLAY_CHANGED.swap(false, Ordering::SeqCst)
}

pub fn take_ui_wake() -> bool {
    UI_WAKE.swap(false, Ordering::SeqCst)
}

pub fn take_timer_tick() -> bool {
    TIMER_TICK.swap(false, Ordering::SeqCst)
}

pub fn quit() {
    unsafe {
        PostQuitMessage(0);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_DISPLAYCHANGE => {
            DISPLAY_CHANGED.store(true, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_APP_WAKE => {
            UI_WAKE.store(true, Ordering::SeqCst);
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == PAIRING_TIMER_ID {
                TIMER_TICK.store(true, Ordering::SeqCst);
                LRESULT(0)
            } else {
                unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
            }
        }
        WM_DESTROY => {
            PAIRING_TIMER_ACTIVE.store(false, Ordering::SeqCst);
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_timer_is_not_armed_without_a_window() {
        set_pairing_timer(true);
        assert!(!PAIRING_TIMER_ACTIVE.load(Ordering::SeqCst));
    }
}
