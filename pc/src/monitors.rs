use crate::model::MonitorInfo;
use std::mem::size_of;
use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, RECT, TRUE};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};

const MONITORINFOF_PRIMARY: u32 = 0x0000_0001;

pub fn enumerate() -> Vec<MonitorInfo> {
    let mut monitors = Vec::<MonitorInfo>::new();
    let pointer = &mut monitors as *mut Vec<MonitorInfo> as isize;
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(enum_callback), LPARAM(pointer));
    }
    monitors.sort_by_key(|monitor| (monitor.x, monitor.y));
    for (index, monitor) in monitors.iter_mut().enumerate() {
        monitor.index = index as u32 + 1;
        let suffix = if monitor.primary {
            " · основной"
        } else {
            ""
        };
        monitor.label = format!(
            "Монитор {} — {}×{}{}",
            monitor.index, monitor.width, monitor.height, suffix
        );
    }
    monitors
}

unsafe extern "system" fn enum_callback(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let monitors = &mut *(data.0 as *mut Vec<MonitorInfo>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if !GetMonitorInfoW(
        hmonitor,
        &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
    )
    .as_bool()
    {
        return TRUE;
    }

    let device_len = info
        .szDevice
        .iter()
        .position(|character| *character == 0)
        .unwrap_or(info.szDevice.len());
    let id = String::from_utf16_lossy(&info.szDevice[..device_len]);
    if id.is_empty() {
        return TRUE;
    }
    let rect = info.monitorInfo.rcMonitor;
    monitors.push(MonitorInfo {
        id,
        index: 0,
        label: String::new(),
        width: rect.right - rect.left,
        height: rect.bottom - rect.top,
        x: rect.left,
        y: rect.top,
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    });
    TRUE
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitor_enumeration_returns_at_least_primary() {
        let monitors = enumerate();
        assert!(monitors.iter().any(|monitor| monitor.primary));
        assert!(monitors.iter().all(|monitor| !monitor.id.is_empty()));
    }
}
