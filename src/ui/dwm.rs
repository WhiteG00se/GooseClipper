use std::ffi::c_void;
use std::mem::size_of;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWMWINDOWATTRIBUTE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect,
    MonitorFromWindow,
};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Shell::{
    ABE_BOTTOM, ABE_LEFT, ABE_RIGHT, ABE_TOP, ABM_GETAUTOHIDEBAREX, APPBARDATA, SHAppBarMessage,
};

// COLORREF is 0x00BBGGRR: subtle dark glass rim rgb(38, 42, 50)
const GLASS_BORDER_COLORREF: u32 = 0x0032_2A26;

pub fn apply_frosted_glass(hwnd: HWND) {
    let set = |attribute: DWMWINDOWATTRIBUTE, value: u32| unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            attribute,
            (&raw const value).cast::<c_void>(),
            size_of::<u32>() as u32,
        );
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
    set(DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0 as u32);
    set(DWMWA_BORDER_COLOR, GLASS_BORDER_COLORREF);
}

pub fn window_dpi(hwnd: HWND) -> f32 {
    unsafe { GetDpiForWindow(hwnd) }.max(96) as f32
}

/// The monitor's area without the taskbar.
pub fn work_area(hwnd: HWND) -> RECT {
    monitor_info(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) }).rcWork
}

/// The visible area of a window that is about to be maximized to `target`.
pub fn maximized_area(target: &RECT) -> RECT {
    // The window itself can still be on another monitor.
    let info = monitor_info(unsafe { MonitorFromRect(target, MONITOR_DEFAULTTONEAREST) });
    let mut area = info.rcWork;
    // An auto-hidden taskbar only slides in if the window leaves a pixel free at its edge.
    let has_hidden_taskbar = |edge: u32| {
        let mut data = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            uEdge: edge,
            rc: info.rcMonitor,
            ..Default::default()
        };
        unsafe { SHAppBarMessage(ABM_GETAUTOHIDEBAREX, &mut data) != 0 }
    };
    if has_hidden_taskbar(ABE_BOTTOM) {
        area.bottom -= 1;
    } else if has_hidden_taskbar(ABE_TOP) {
        area.top += 1;
    } else if has_hidden_taskbar(ABE_LEFT) {
        area.left += 1;
    } else if has_hidden_taskbar(ABE_RIGHT) {
        area.right -= 1;
    }
    area
}

fn monitor_info(monitor: HMONITOR) -> MONITORINFO {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(monitor, &mut info);
    }
    info
}
