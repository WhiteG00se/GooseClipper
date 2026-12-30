use std::cell::RefCell;
use std::ffi::OsString;
use std::mem::size_of;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient, ValidateRect};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
    VK_CONTROL, VK_SHIFT,
};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

use super::dialogs::{pick_files, pick_target, sort_by_name};
use super::dwm::{apply_frosted_glass, maximized_area, window_dpi, work_area};
use super::paint::{HEADER_H, PAD, paint};
use super::renderer::Renderer;
use super::state::{Action, App, WM_APP_EVENT};
use super::widgets::Hit;
use crate::start_menu;

const CLASS_NAME: PCWSTR = w!("GooseClipperWindow");
const SIZE_DIP: (f32, f32) = (1100.0, 760.0);
const MIN_SIZE_DIP: (f32, f32) = (840.0, 600.0);
const RESIZE_BORDER_DIP: f32 = 6.0;

struct Window {
    app: App,
    /// `None` after the graphics device was lost.
    renderer: Option<Renderer>,
    tracking_mouse: bool,
}

thread_local! {
    static WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
}

/// Opens the window and `files`. `offscreen` keeps it out of sight for tests.
pub fn run(files: Vec<PathBuf>, offscreen: bool) -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let hwnd = create_window().map_err(|e| format!("Failed to create the window: {e}"))?;
        apply_frosted_glass(hwnd);
        DragAcceptFiles(hwnd, true);

        let area = work_area(hwnd);
        let scale = window_dpi(hwnd) / 96.0;
        let w = ((SIZE_DIP.0 * scale) as i32).min(area.right - area.left);
        let h = ((SIZE_DIP.1 * scale) as i32).min(area.bottom - area.top);
        let (x, y) = if offscreen {
            (-32000, -32000)
        } else {
            (area.left + (area.right - area.left - w) / 2, area.top + (area.bottom - area.top - h) / 2)
        };
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED;
        let _ = SetWindowPos(hwnd, None, x, y, w, h, flags);

        let mut window = Window { app: App::new(hwnd)?, renderer: None, tracking_mouse: false };
        window.app.add_files(files);
        if !offscreen && let Err(e) = start_menu::refresh_shortcut() {
            window.app.show_error(e);
        }
        window.update_size(hwnd);
        window.redraw(hwnd)?;
        WINDOW.set(Some(window));
        let _ = ShowWindow(hwnd, if offscreen { SW_SHOWNOACTIVATE } else { SW_SHOW });

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).into() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Dropping it stops FFmpeg and deletes temporary files.
        if let Some(mut window) = WINDOW.take() {
            window.app.export.cancel_and_wait();
        }
    }
    Ok(())
}

unsafe fn create_window() -> windows::core::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            hIcon: LoadIconW(instance, PCWSTR(1 as *const u16)).unwrap_or_default(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassW(&class);
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP,
            CLASS_NAME,
            w!("Goose Clipper"),
            // Without WS_CAPTION it would maximize over the taskbar.
            WS_OVERLAPPEDWINDOW,
            0,
            0,
            800,
            600,
            None,
            None,
            instance,
            None,
        )
    }
}

impl Window {
    fn update_size(&mut self, hwnd: HWND) {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rect);
        }
        if rect.right <= 0 || rect.bottom <= 0 {
            return;
        }
        let dpi = window_dpi(hwnd);
        self.app.scale = dpi / 96.0;
        self.app.size = (rect.right as f32 / self.app.scale, rect.bottom as f32 / self.app.scale);
        self.app.maximized = unsafe { IsZoomed(hwnd) }.as_bool();
        if let Some(renderer) = &mut self.renderer
            && renderer.resize(rect.right as u32, rect.bottom as u32, dpi).is_err()
        {
            self.renderer = None;
        }
    }

    fn redraw(&mut self, hwnd: HWND) -> Result<(), String> {
        let (w, h) = self.app.size;
        if w <= 0.0 {
            return Ok(());
        }
        if self.renderer.is_none() {
            let scale = self.app.scale;
            let px = |v: f32| (v * scale).round() as u32;
            self.renderer = Some(Renderer::new(hwnd, px(w), px(h), scale * 96.0)?);
        }
        if let Some(renderer) = &mut self.renderer {
            let result = paint(renderer, &mut self.app);
            if result.is_err() {
                self.renderer = None;
                return result;
            }
        }
        Ok(())
    }

    /// Handles input. The bool says whether the message is done.
    fn handle(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> (Action, bool) {
        let app = &mut self.app;
        let (x, y) = (low(lparam.0) as f32 / app.scale, high(lparam.0) as f32 / app.scale);
        let mut action = Action::None;
        match msg {
            WM_APP_EVENT => app.handle_events(),
            WM_SIZE => self.update_size(hwnd),
            // The next row moves under the mouse, a double-click must not remove it too.
            WM_LBUTTONDBLCLK if matches!(app.hit_test(x, y), Some(Hit::Delete(_))) => {}
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                action = app.click(x, y);
                if app.drag.is_some() {
                    unsafe { SetCapture(hwnd) };
                }
            }
            WM_RBUTTONDOWN if app.drag.is_none() => app.right_click(x, y),
            WM_LBUTTONUP | WM_CAPTURECHANGED => {
                if app.drag.is_some() {
                    app.end_drag();
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                }
            }
            WM_MOUSEMOVE => {
                if !self.tracking_mouse {
                    let mut track = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    self.tracking_mouse = unsafe { TrackMouseEvent(&mut track) }.is_ok();
                }
                if app.drag.is_some() {
                    app.drag_to(x, y);
                } else {
                    let hovered = app.hit_test(x, y);
                    if hovered == app.hovered {
                        return (action, true);
                    }
                    app.hovered = hovered;
                }
            }
            WM_MOUSELEAVE => {
                self.tracking_mouse = false;
                app.hovered = None;
            }
            WM_MOUSEWHEEL => {
                let mut point = POINT { x: low(lparam.0), y: high(lparam.0) };
                unsafe {
                    let _ = ScreenToClient(hwnd, &mut point);
                }
                let notches = high(wparam.0 as isize) as f32 / WHEEL_DELTA as f32;
                let (x, y) = (point.x as f32 / app.scale, point.y as f32 / app.scale);
                app.wheel(x, y, notches, is_down(VK_CONTROL.0), is_down(VK_SHIFT.0));
            }
            WM_KEYDOWN => action = app.key(wparam.0 as u16, is_down(VK_CONTROL.0)),
            WM_DROPFILES => {
                let mut files = dropped_files(HDROP(wparam.0 as *mut _));
                sort_by_name(&mut files);
                if !app.export.open {
                    app.add_files(files);
                }
            }
            _ => return (action, false),
        }
        self.app.clamp_view();
        self.app.refresh_frame();
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
        (action, true)
    }

    fn hit_frame(&self, hwnd: HWND, lparam: LPARAM) -> u32 {
        let mut point = POINT { x: low(lparam.0), y: high(lparam.0) };
        unsafe {
            let _ = ScreenToClient(hwnd, &mut point);
        }
        let app = &self.app;
        let (x, y) = (point.x as f32 / app.scale, point.y as f32 / app.scale);
        let (w, h) = app.size;
        if !app.maximized {
            let edge = RESIZE_BORDER_DIP;
            match (x < edge, x >= w - edge, y < edge, y >= h - edge) {
                (true, _, true, _) => return HTTOPLEFT,
                (_, true, true, _) => return HTTOPRIGHT,
                (true, _, _, true) => return HTBOTTOMLEFT,
                (_, true, _, true) => return HTBOTTOMRIGHT,
                (true, ..) => return HTLEFT,
                (_, true, ..) => return HTRIGHT,
                (_, _, true, _) => return HTTOP,
                (.., true) => return HTBOTTOM,
                _ => {}
            }
        }
        if y < PAD + HEADER_H && matches!(app.hit_test(x, y), None | Some(Hit::Blocker)) {
            return HTCAPTION;
        }
        HTCLIENT
    }

    fn cursor(&self) -> PCWSTR {
        match self.app.hovered {
            Some(Hit::TrimStart(_) | Hit::TrimEnd(_)) => IDC_SIZEWE,
            None | Some(Hit::Blocker) => IDC_ARROW,
            _ => IDC_HAND,
        }
    }
}

/// Dialogs and window changes send messages themselves, so the state must be free here.
fn perform(hwnd: HWND, action: Action) {
    let with_app = |f: &mut dyn FnMut(&mut App)| {
        WINDOW.with_borrow_mut(|window| {
            if let Some(window) = window {
                f(&mut window.app);
            }
        });
        unsafe {
            let _ = InvalidateRect(hwnd, None, false);
        }
    };
    unsafe {
        match action {
            Action::None => {}
            Action::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            Action::Maximize => {
                let command = if IsZoomed(hwnd).as_bool() { SW_RESTORE } else { SW_MAXIMIZE };
                let _ = ShowWindow(hwnd, command);
            }
            Action::Close => {
                let _ = DestroyWindow(hwnd);
            }
            Action::AddFiles => {
                let mut files = pick_files(hwnd);
                with_app(&mut |app| app.add_files(std::mem::take(&mut files)));
            }
            Action::SaveAs => {
                let mut suggestion = None;
                with_app(&mut |app| suggestion = Some((app.export_name(), app.export.format())));
                let target = suggestion.and_then(|(name, format)| pick_target(hwnd, &name, format));
                if let Some(target) = target {
                    with_app(&mut |app| app.start_export(target.clone()));
                }
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let default = || unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    match msg {
        // The app draws the whole window, including the title bar.
        WM_NCCALCSIZE if wparam.0 != 0 => {
            if unsafe { IsZoomed(hwnd) }.as_bool() {
                // Otherwise the edges would be outside of the screen.
                let rect = unsafe { &mut *(lparam.0 as *mut RECT) };
                *rect = maximized_area(rect);
            }
            return LRESULT(0);
        }
        // Would draw a classic title bar when the window becomes inactive.
        WM_NCACTIVATE => return unsafe { DefWindowProcW(hwnd, msg, wparam, LPARAM(-1)) },
        WM_ERASEBKGND => return LRESULT(1),
        WM_GETMINMAXINFO => {
            let scale = window_dpi(hwnd) / 96.0;
            let info = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize = POINT {
                x: (MIN_SIZE_DIP.0 * scale) as i32,
                y: (MIN_SIZE_DIP.1 * scale) as i32,
            };
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let rect = unsafe { *(lparam.0 as *const RECT) };
            let (w, h) = (rect.right - rect.left, rect.bottom - rect.top);
            unsafe {
                let _ = SetWindowPos(hwnd, None, rect.left, rect.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
                // The size in pixels can stay the same.
                let _ = PostMessageW(hwnd, WM_SIZE, WPARAM(0), LPARAM(0));
            }
            return LRESULT(0);
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }

    let (action, done) = WINDOW.with(|cell| {
        // Busy while Windows sends messages from inside another one.
        let Ok(mut guard) = cell.try_borrow_mut() else {
            if msg == WM_SIZE {
                unsafe {
                    let _ = PostMessageW(hwnd, msg, wparam, lparam);
                }
            }
            return (Action::None, None);
        };
        let Some(window) = guard.as_mut() else {
            return (Action::None, None);
        };
        match msg {
            WM_PAINT => {
                unsafe {
                    let _ = ValidateRect(hwnd, None);
                }
                let _ = window.redraw(hwnd);
                (Action::None, Some(LRESULT(0)))
            }
            WM_NCHITTEST => (Action::None, Some(LRESULT(window.hit_frame(hwnd, lparam) as isize))),
            WM_SETCURSOR if low(lparam.0) as u32 == HTCLIENT => {
                unsafe {
                    SetCursor(LoadCursorW(None, window.cursor()).unwrap_or_default());
                }
                (Action::None, Some(LRESULT(1)))
            }
            _ => {
                let (action, done) = window.handle(hwnd, msg, wparam, lparam);
                (action, done.then_some(LRESULT(0)))
            }
        }
    });
    perform(hwnd, action);
    done.unwrap_or_else(default)
}

fn dropped_files(drop: HDROP) -> Vec<PathBuf> {
    unsafe {
        let count = DragQueryFileW(drop, u32::MAX, None);
        let files = (0..count)
            .map(|i| {
                let mut name = vec![0; DragQueryFileW(drop, i, None) as usize + 1];
                let length = DragQueryFileW(drop, i, Some(&mut name)) as usize;
                PathBuf::from(OsString::from_wide(&name[..length]))
            })
            .collect();
        DragFinish(drop);
        files
    }
}

fn is_down(key: u16) -> bool {
    unsafe { GetKeyState(key as i32) < 0 }
}

fn low(value: isize) -> i32 {
    value as i16 as i32
}

fn high(value: isize) -> i32 {
    (value >> 16) as i16 as i32
}
