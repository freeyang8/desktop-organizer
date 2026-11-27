// 窗口层：透明 / 点击穿透 / 置顶时机 / 环境诊断
//
// 核心认知：Tauri 的 set_ignore_cursor_events() 是「窗口级」开关，
// 不会依据每个 React 元素的透明度自动穿透。第一版默认不做全屏常驻窗口，
// 仅在唤出期间置顶；穿透失败则降级为「唤出期间独占」。

use serde::Serialize;
use tauri::WebviewWindow;

#[derive(Serialize)]
pub struct WindowDiag {
    pub hwnd: String,
    pub dpi: u32,
    pub scale: f32,
    pub monitor_count: i32,
    pub monitor_rect: Option<[i32; 4]>,
    pub work_rect: Option<[i32; 4]>,
    pub is_always_on_top: bool,
}

#[tauri::command]
pub fn window_diag(window: WebviewWindow) -> Result<WindowDiag, String> {
    let h = window.hwnd().map_err(|e| e.to_string())?;
    let raw = h.0 as *mut core::ffi::c_void;
    let hwnd = windows::Win32::Foundation::HWND(raw);

    let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) };
    let scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };

    let (monitor_count, monitor_rect, work_rect) = unsafe {
        use windows::Win32::Graphics::Gdi::{
            GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};
        let count = GetSystemMetrics(SM_CMONITORS);
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let m = mi.rcMonitor;
            let w = mi.rcWork;
            (
                count,
                Some([m.left, m.top, m.right, m.bottom]),
                Some([w.left, w.top, w.right, w.bottom]),
            )
        } else {
            (count, None, None)
        }
    };

    Ok(WindowDiag {
        hwnd: format!("0x{:X}", raw as usize),
        dpi,
        scale,
        monitor_count,
        monitor_rect,
        work_rect,
        is_always_on_top: window.is_always_on_top().unwrap_or(false),
    })
}

#[tauri::command]
pub fn set_click_through(window: WebviewWindow, enabled: bool) -> Result<bool, String> {
    window
        .set_ignore_cursor_events(enabled)
        .map_err(|e| e.to_string())?;
    Ok(enabled)
}

#[tauri::command]
pub fn set_always_on_top(window: WebviewWindow, enabled: bool) -> Result<bool, String> {
    window
        .set_always_on_top(enabled)
        .map_err(|e| e.to_string())?;
    Ok(enabled)
}

#[derive(Serialize)]
pub struct StressReport {
    pub times: u32,
    pub elapsed_ms: u128,
    pub toggles_ok: u32,
    pub final_state: bool,
    pub note: String,
}

/// A4：连续切换穿透状态，用于目视确认是否出现「透明区域/桌面背景变黑」。
#[tauri::command]
pub fn clickthrough_stress(window: WebviewWindow, times: u32) -> Result<StressReport, String> {
    let times = times.clamp(2, 200);
    let start = std::time::Instant::now();
    let mut ok = 0u32;
    let mut state = false;
    for _ in 0..times {
        state = !state;
        if window.set_ignore_cursor_events(state).is_ok() {
            ok += 1;
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    // 收尾：恢复为不穿透
    let _ = window.set_ignore_cursor_events(false);
    Ok(StressReport {
        times,
        elapsed_ms: start.elapsed().as_millis(),
        toggles_ok: ok,
        final_state: false,
        note: "黑屏/残影为视觉现象，需人工目视确认；此处仅记录 API 调用成功率".to_string(),
    })
}

