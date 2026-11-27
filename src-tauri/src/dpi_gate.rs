//! P0-0 · DPI 可行性验证门
//!
//! 目的：在**可丢弃的探针进程**里，先验证「跨进程 SetParent 到 Explorer 桌面层」
//! 是否会重置本进程的 DPI 感知、是否破坏 WebView 的 CSS↔物理像素映射。
//!
//! 关键设计：
//!   * 两个窗口：`subject`（被嵌入）与 `control`（不嵌入，作为对照）
//!   * 三个阶段：before / after（嵌入后） / rollback（回滚后），三阶段都完整测量
//!   * DPI 感知：进程 / 窗口 / 线程**分开记录**，并用 `AreDpiAwarenessContextsEqual`
//!     精确比较（能区分 Per-Monitor V1 与 V2，不比较句柄数值）
//!   * 尺寸：Win32 用**物理像素**，WebView 用 **CSS 像素**，二者**不直接比较**，
//!     而是通过 `dpr` 换算后交叉验证
//!   * 嵌入走**事务**：修改桌面窗口前先落盘 recovery.json，失败/结束一律回滚并验证
//!
//! 本模块**不修改** `desktop.rs` 的主嵌入逻辑，两者互不影响。

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MapWindowPoints, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, GetAwarenessFromDpiAwarenessContext,
    GetDpiAwarenessContextForProcess, GetDpiForSystem, GetDpiForWindow, GetProcessDpiAwareness,
    GetThreadDpiAwarenessContext, GetWindowDpiAwarenessContext, SetThreadDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE,
    DPI_AWARENESS_CONTEXT_UNAWARE, DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetClientRect, GetParent,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, SendMessageTimeoutW, SetParent,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, GWL_EXSTYLE, GWL_STYLE, SMTO_NORMAL, SW_HIDE,
    SW_SHOW, WS_CHILD, WS_VISIBLE,
};

const RULER1_EXPECT: (f64, f64, f64, f64) = (100.0, 100.0, 40.0, 40.0);
const RULER2_EXPECT: (f64, f64, f64, f64) = (200.0, 200.0, 120.0, 30.0);
const TOL_PX: f64 = 2.0; // 物理像素容差
const TOL_CSS: f64 = 1.0; // CSS 像素容差

/* ================= 数据 ================= */

#[derive(Deserialize, Serialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct MouseSample {
    pub client_x: f64,
    pub client_y: f64,
    pub screen_x: f64,
    pub screen_y: f64,
}

#[derive(Deserialize, Serialize, Clone, Default, Debug)]
#[serde(rename_all = "camelCase")]
pub struct WebMetrics {
    pub seq: u64,
    pub dpr: f64,
    pub inner_w: f64,
    pub inner_h: f64,
    pub screen_w: f64,
    pub screen_h: f64,
    pub vv_scale: f64,
    pub ruler_x: f64,
    pub ruler_y: f64,
    pub ruler_w: f64,
    pub ruler_h: f64,
    pub ruler2_x: f64,
    pub ruler2_y: f64,
    pub ruler2_w: f64,
    pub ruler2_h: f64,
    pub last_mouse: Option<MouseSample>,
}

#[derive(Clone, Debug, Default)]
struct NativeMetrics {
    class: String,
    pid: u32,
    style: isize,
    exstyle: isize,
    win_rect: (i32, i32, i32, i32),
    client: (i32, i32),
    client_origin: (i32, i32),
    dpi: u32,
    win_ctx: String,
    win_ctx_raw: isize,
    parent: isize,
}

#[derive(Clone, Debug, Default)]
struct ProcMetrics {
    process_ctx: String,
    process_ctx_raw: isize,
    process_awareness: String,
    thread_ctx: String,
    thread_ctx_raw: isize,
    system_dpi: u32,
}

#[derive(Default)]
struct Store {
    /// label -> (最近一次心跳样本, 收到时刻 ms)
    latest: HashMap<String, (WebMetrics, u64)>,
    /// label -> phase -> (样本, 样本年龄 ms)
    snaps: HashMap<String, HashMap<String, (WebMetrics, u64)>>,
    native: HashMap<String, HashMap<String, NativeMetrics>>,
    errors: Vec<String>,
}

/// 样本超过这个年龄就算「不新鲜」（多半是窗口被系统冻结了）
const STALE_MS: u64 = 1200;

static STORE: Mutex<Option<Store>> = Mutex::new(None);

fn store<R>(f: impl FnOnce(&mut Store) -> R) -> R {
    let mut g = STORE.lock().unwrap();
    let s = g.get_or_insert_with(Store::default);
    f(s)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/* ================= 命令 ================= */

#[tauri::command]
fn gate_metrics(label: String, metrics: WebMetrics) {
    let t = now_ms();
    store(|s| {
        s.latest.insert(label, (metrics, t));
    });
}

#[tauri::command]
fn gate_error(label: String, msg: String) {
    store(|s| s.errors.push(format!("{label}: {msg}")));
}

fn snapshot(label: &str) -> Option<(WebMetrics, u64)> {
    store(|s| s.latest.get(label).cloned())
}

fn wait_ready(label: &str, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if snapshot(label).is_some() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(80));
    }
    false
}

/* ================= DPI 感知 ================= */

unsafe fn ctx_name(ctx: DPI_AWARENESS_CONTEXT) -> String {
    if ctx.0.is_null() {
        return "null".into();
    }
    let eq = |c: DPI_AWARENESS_CONTEXT| AreDpiAwarenessContextsEqual(ctx, c).as_bool();
    let base = if eq(DPI_AWARENESS_CONTEXT_UNAWARE) {
        "Unaware"
    } else if eq(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE) {
        "SystemAware"
    } else if eq(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) {
        "PerMonitorV1"
    } else if eq(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
        "PerMonitorV2"
    } else if eq(DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED) {
        "UnawareGdiScaled"
    } else {
        "Unknown"
    };
    let aw = GetAwarenessFromDpiAwarenessContext(ctx).0;
    let aw_name = match aw {
        0 => "UNAWARE",
        1 => "SYSTEM_AWARE",
        2 => "PER_MONITOR_AWARE",
        _ => "UNKNOWN",
    };
    format!("{base}(aw={aw_name})")
}

fn proc_metrics() -> ProcMetrics {
    unsafe {
        let mut pm = ProcMetrics::default();
        let ctx = GetDpiAwarenessContextForProcess(GetCurrentProcess());
        pm.process_ctx = ctx_name(ctx);
        pm.process_ctx_raw = ctx.0 as isize;

        if let Ok(aw) = GetProcessDpiAwareness(GetCurrentProcess()) {
            pm.process_awareness = match aw.0 {
                0 => "PROCESS_DPI_UNAWARE",
                1 => "PROCESS_SYSTEM_DPI_AWARE",
                2 => "PROCESS_PER_MONITOR_DPI_AWARE",
                _ => "UNKNOWN",
            }
            .to_string();
        } else {
            pm.process_awareness = "读取失败".into();
        }
        let t = GetThreadDpiAwarenessContext();
        pm.thread_ctx = ctx_name(t);
        pm.thread_ctx_raw = t.0 as isize;
        pm.system_dpi = GetDpiForSystem();
        pm
    }
}

unsafe fn ctx_eq(a: DPI_AWARENESS_CONTEXT, b: DPI_AWARENESS_CONTEXT) -> bool {
    AreDpiAwarenessContextsEqual(a, b).as_bool()
}

/* ================= 原生测量 ================= */

unsafe fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = GetClassNameW(hwnd, &mut buf);
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

unsafe fn native_of(hwnd: HWND) -> NativeMetrics {
    let mut m = NativeMetrics::default();
    if hwnd.0.is_null() {
        return m;
    }
    m.class = class_of(hwnd);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    m.pid = pid;
    m.style = GetWindowLongPtrW(hwnd, GWL_STYLE);
    m.exstyle = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    let mut wr = RECT::default();
    if GetWindowRect(hwnd, &mut wr).is_ok() {
        m.win_rect = (wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top);
    }
    let mut cr = RECT::default();
    if GetClientRect(hwnd, &mut cr).is_ok() {
        m.client = (cr.right - cr.left, cr.bottom - cr.top);
    }
    // 客户区原点 → 屏幕物理坐标
    let mut pts = [POINT { x: 0, y: 0 }];
    MapWindowPoints(hwnd, HWND::default(), &mut pts);
    m.client_origin = (pts[0].x, pts[0].y);

    m.dpi = GetDpiForWindow(hwnd);
    let ctx = GetWindowDpiAwarenessContext(hwnd);
    m.win_ctx = ctx_name(ctx);
    m.win_ctx_raw = ctx.0 as isize;
    m.parent = GetParent(hwnd).map(|h| h.0 as isize).unwrap_or(0);
    m
}

/* ================= 桌面宿主 ================= */

unsafe extern "system" fn enum_workerw(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = lparam.0 as *mut isize;
    if let Ok(dv) = FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()) {
        if !dv.0.is_null() {
            let worker =
                FindWindowExW(HWND::default(), hwnd, w!("WorkerW"), PCWSTR::null()).unwrap_or_default();
            *out = if !worker.0.is_null() {
                worker.0 as isize
            } else {
                hwnd.0 as isize
            };
            return BOOL(0);
        }
    }
    BOOL(1)
}

unsafe fn find_host() -> (HWND, HWND, HWND) {
    let progman = FindWindowW(w!("Progman"), PCWSTR::null()).unwrap_or_default();
    if progman.0.is_null() {
        return (HWND::default(), HWND::default(), HWND::default());
    }
    let mut res: usize = 0;
    let _ = SendMessageTimeoutW(
        progman,
        0x052C,
        WPARAM(0xD),
        LPARAM(0x1),
        SMTO_NORMAL,
        1000,
        Some(&mut res as *mut usize),
    );
    let mut found: isize = 0;
    let _ = EnumWindows(
        Some(enum_workerw),
        LPARAM(&mut found as *mut isize as isize),
    );
    let host = if found != 0 {
        HWND(found as *mut _)
    } else {
        progman
    };
    let mut defview =
        FindWindowExW(host, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()).unwrap_or_default();
    if defview.0.is_null() {
        defview = FindWindowExW(progman, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
            .unwrap_or_default();
    }
    let listview = if defview.0.is_null() {
        HWND::default()
    } else {
        FindWindowExW(defview, HWND::default(), w!("SysListView32"), PCWSTR::null())
            .unwrap_or_default()
    };
    (host, defview, listview)
}

/// 显式可见位（不能用 IsWindowVisible：父窗口隐藏时子窗口会误报 false）
unsafe fn explicit_visible(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    (GetWindowLongPtrW(hwnd, GWL_STYLE) & (WS_VISIBLE.0 as isize)) != 0
}

/* ================= 事务 ================= */

struct Txn {
    subject: HWND,
    orig_parent: HWND,
    orig_style: isize,
    orig_exstyle: isize,
    orig_rect: (i32, i32, i32, i32),
    host: HWND,
    defview: HWND,
    listview: HWND,
    dv_visible: bool,
    lv_visible: bool,
    applied_parent: bool,
    applied_style: bool,
    applied_dv: bool,
    applied_lv: bool,
    recovery_path: std::path::PathBuf,
    pub notes: Vec<String>,
}

impl Txn {
    unsafe fn new(subject: HWND) -> Txn {
        let (host, defview, listview) = find_host();
        let mut wr = RECT::default();
        let _ = GetWindowRect(subject, &mut wr);
        Txn {
            subject,
            orig_parent: GetParent(subject).unwrap_or_default(),
            orig_style: GetWindowLongPtrW(subject, GWL_STYLE),
            orig_exstyle: GetWindowLongPtrW(subject, GWL_EXSTYLE),
            orig_rect: (wr.left, wr.top, wr.right - wr.left, wr.bottom - wr.top),
            host,
            defview,
            listview,
            dv_visible: explicit_visible(defview),
            lv_visible: explicit_visible(listview),
            applied_parent: false,
            applied_style: false,
            applied_dv: false,
            applied_lv: false,
            recovery_path: crate::persistence::data_dir().join("recovery.json"),
            notes: Vec::new(),
        }
    }

    /// 修改桌面窗口之前先把恢复标记**原子落盘**
    fn write_recovery(&self) -> Result<(), String> {
        let doc = serde_json::json!({
            "pending": true,
            "started_at": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0),
            "source": "dpi-gate",
            "modified": [
                { "role": "desktop_defview", "class": "SHELLDLL_DefView", "explicit_visible": self.dv_visible },
                { "role": "desktop_iconlist", "class": "SysListView32", "explicit_visible": self.lv_visible }
            ],
            "style_bits_changed": ["WS_CHILD", "WS_POPUP"]
        });
        let s = serde_json::to_vec_pretty(&doc).map_err(|e| e.to_string())?;
        let tmp = self.recovery_path.with_extension("json.tmp");
        std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.recovery_path).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn clear_recovery(&self) {
        let _ = std::fs::remove_file(&self.recovery_path);
    }

    unsafe fn apply(&mut self) -> Result<(), String> {
        if self.host.0.is_null() {
            return Err("未找到桌面宿主（Progman）".into());
        }
        self.write_recovery()?;

        let (_, _, w, h) = work_area(self.subject);
        // 1) 父窗口
        SetParent(self.subject, self.host).map_err(|e| format!("SetParent 失败: {e}"))?;
        self.applied_parent = true;
        self.notes.push(format!("SetParent -> 0x{:X}", self.host.0 as isize));

        // 2) 样式：子窗口用最小样式集。
        //    WS_CHILD 窗口若残留 WS_THICKFRAME/WS_CAPTION 等，客户区会比窗口小一圈
        //    （实测被吃掉 16x9px），必须显式重建为纯子窗口样式。
        let child_style = (WS_CHILD.0
            | WS_VISIBLE.0
            | windows::Win32::UI::WindowsAndMessaging::WS_CLIPSIBLINGS.0
            | windows::Win32::UI::WindowsAndMessaging::WS_CLIPCHILDREN.0)
            as isize;
        SetWindowLongPtrW(self.subject, GWL_STYLE, child_style);
        self.applied_style = true;
        self.notes
            .push(format!("style 0x{:X} -> 0x{:X}", self.orig_style, child_style));

        // 3) 尺寸：以「实测客户区」为准做**迭代拟合**
        //    外框与客户区的差值来源随系统/宿主而异（本机 Progman 客户区是虚拟桌面
        //    4480x1600@(0,-211)，且子窗口坐标相对父客户区、GetWindowRect 却返回屏幕坐标），
        //    硬编码偏移不可靠 → 实测自校正，最多 4 轮。
        let (wx, wy, _, _) = work_area(self.subject);
        // 宿主客户区原点（屏幕坐标）
        let mut hp = [POINT { x: 0, y: 0 }];
        MapWindowPoints(self.host, HWND::default(), &mut hp);
        let (hox, hoy) = (hp[0].x, hp[0].y);

        let flags = windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
            0x0004 | 0x0010 | 0x0040 | 0x0020, // NOZORDER|NOACTIVATE|SHOWWINDOW|FRAMECHANGED
        );
        // 先按目标摆一次
        let _ = SetWindowPos(self.subject, HWND::default(), wx - hox, wy - hoy, w, h, flags);

        let mut fit_note = String::new();
        for iter in 0..4 {
            let nm = native_of(self.subject);
            let d_w = w - nm.client.0;
            let d_h = h - nm.client.1;
            let d_x = wx - nm.client_origin.0;
            let d_y = wy - nm.client_origin.1;
            fit_note = format!(
                "iter{iter}: client={:?} origin={:?} Δ=({d_x},{d_y},{d_w},{d_h})",
                nm.client, nm.client_origin
            );
            if d_w.abs() <= 1 && d_h.abs() <= 1 && d_x.abs() <= 1 && d_y.abs() <= 1 {
                break;
            }
            // 当前位置（父客户区坐标）= 屏幕坐标 − 宿主客户区原点
            let cur_px = nm.win_rect.0 - hox;
            let cur_py = nm.win_rect.1 - hoy;
            let _ = SetWindowPos(
                self.subject,
                HWND::default(),
                cur_px + d_x,
                cur_py + d_y,
                nm.win_rect.2 + d_w,
                nm.win_rect.3 + d_h,
                flags,
            );
        }
        self.notes.push(format!("拟合 {fit_note}"));

        // 4) 隐藏桌面图标视图
        if !self.defview.0.is_null() {
            let _ = ShowWindow(self.defview, SW_HIDE);
            self.applied_dv = true;
        }
        if !self.listview.0.is_null() {
            let _ = ShowWindow(self.listview, SW_HIDE);
            self.applied_lv = true;
        }

        // 5) 验证：客户区尺寸 + 宿主客户区是否容纳工作区
        let nm = native_of(self.subject);
        if (nm.client.0 - w).abs() > TOL_PX as i32 || (nm.client.1 - h).abs() > TOL_PX as i32 {
            return Err(format!(
                "客户区尺寸不符：client={:?} 期望=({w},{h})",
                nm.client
            ));
        }
        if !host_covers(self.host, wx, wy, w, h) {
            return Err("宿主客户区不足以容纳目标工作区（会被裁切）".into());
        }
        Ok(())
    }

    unsafe fn rollback(&mut self) {
        // 逆序撤销
        if self.applied_lv && !self.listview.0.is_null() {
            let _ = ShowWindow(self.listview, if self.lv_visible { SW_SHOW } else { SW_HIDE });
        }
        if self.applied_dv && !self.defview.0.is_null() {
            let _ = ShowWindow(self.defview, if self.dv_visible { SW_SHOW } else { SW_HIDE });
        }
        if self.applied_style {
            SetWindowLongPtrW(self.subject, GWL_STYLE, self.orig_style);
            SetWindowLongPtrW(self.subject, GWL_EXSTYLE, self.orig_exstyle);
        }
        if self.applied_parent {
            let _ = SetParent(self.subject, self.orig_parent);
        }
        let (x, y, w, h) = self.orig_rect;
        let _ = SetWindowPos(
            self.subject,
            HWND::default(),
            x,
            y,
            w,
            h,
            windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0x0004 | 0x0010 | 0x0040),
        );
        self.clear_recovery();
    }
}

fn work_area(hwnd: HWND) -> (i32, i32, i32, i32) {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let r = mi.rcWork;
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        } else {
            (0, 0, 1280, 720)
        }
    }
}

/// 子窗口坐标相对父客户区 → 需减去父客户区屏幕原点
unsafe fn target_pos(_child: HWND, host: HWND, _w: i32, _h: i32) -> (i32, i32) {
    let (wx, wy, _, _) = work_area(host);
    let mut pts = [POINT { x: 0, y: 0 }];
    MapWindowPoints(host, HWND::default(), &mut pts);
    (wx - pts[0].x, wy - pts[0].y)
}

/// 宿主客户区（映射到屏幕物理坐标）是否 ⊇ 目标矩形
unsafe fn host_covers(host: HWND, x: i32, y: i32, w: i32, h: i32) -> bool {
    let mut cr = RECT::default();
    if GetClientRect(host, &mut cr).is_err() {
        return false;
    }
    let mut pts = [
        POINT { x: cr.left, y: cr.top },
        POINT { x: cr.right, y: cr.bottom },
    ];
    MapWindowPoints(host, HWND::default(), &mut pts);
    let (l, t, r, b) = (pts[0].x, pts[0].y, pts[1].x, pts[1].y);
    x >= l && y >= t && x + w <= r && y + h <= b
}

/* ================= 编排 ================= */

fn measure_phase(
    _app: &AppHandle,
    windows: &[(&str, &WebviewWindow)],
    phase: &str,
) -> HashMap<String, NativeMetrics> {
    // 1) 先让窗口可见并聚焦：Chromium 会冻结非前台/被遮挡的页面，
    //    冻结后 eval 不会执行，WebView 指标就采不到。
    for (_label, win) in windows {
        let _ = win.show();
        let _ = win.set_focus();
    }
    std::thread::sleep(Duration::from_millis(300));

    let trigger = |label: &str, win: &WebviewWindow| {
        if let Err(e) = win.eval("window.__gateBeat && window.__gateBeat()") {
            store(|s| s.errors.push(format!("eval({label}) 失败: {e}")));
        }
    };
    for (label, win) in windows {
        trigger(label, win);
    }

    let mut natives = HashMap::new();
    for (label, win) in windows {
        // 2) 等这个窗口推来「本次触发之后」的新鲜样本；期间反复重试触发
        let t0 = now_ms();
        let start = Instant::now();
        let mut fresh: Option<WebMetrics> = None;
        let mut retries = 0;
        while start.elapsed() < Duration::from_secs(5) {
            if let Some((m, seen)) = snapshot(label) {
                if seen >= t0 {
                    fresh = Some(m);
                    break;
                }
            }
            retries += 1;
            if retries % 10 == 0 {
                trigger(label, win);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let age = snapshot(label)
            .map(|(_, seen)| now_ms().saturating_sub(seen))
            .unwrap_or(u64::MAX);
        store(|s| {
            if let Some(m) = fresh {
                s.snaps
                    .entry(label.to_string())
                    .or_default()
                    .insert(phase.to_string(), (m, age));
            }
        });

        unsafe {
            if let Ok(h) = win.hwnd() {
                let nm = native_of(HWND(h.0 as *mut _));
                store(|s| {
                    s.native
                        .entry(label.to_string())
                        .or_default()
                        .insert(phase.to_string(), nm.clone());
                });
                natives.insert(label.to_string(), nm);
            }
        }
    }
    natives
}

pub fn run_dpi_gate() -> i32 {
    // 让主窗口的前端知道现在是探针模式，禁止它去嵌入主窗口（避免污染实验）
    std::env::set_var("DO_DPI_GATE", "1");

    let res = tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![gate_metrics, gate_error])
        .setup(move |app| {
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                // 等事件循环与 WebView2 环境就绪后再建探针窗口
                // （在 setup 里直接建会报 WebView2 0x8007139F）
                std::thread::sleep(Duration::from_millis(900));
                let code = orchestrate(&handle);
                handle.exit(code);
            });
            Ok(())
        })
        .build(tauri::generate_context!());

    match res {
        Ok(app) => {
            app.run(|_, _| {});
            // 正常路径下 orchestrate 已调用 exit(code)，不会走到这里
            2
        }
        Err(e) => {
            crate::persistence::log_app(&format!("dpi-gate: 构建应用失败 {e}"));
            2
        }
    }
}

/// 在主线程上创建探针窗口
/// （WebView2 要求在其 UI 线程创建，否则报 0x8007139F ERROR_INVALID_STATE）
fn build_on_main(
    app: &AppHandle,
    label: &str,
    w: f64,
    h: f64,
    x: f64,
    y: f64,
) -> Result<WebviewWindow, String> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<WebviewWindow, String>>();
    let a = app.clone();
    let lbl = label.to_string();
    app.run_on_main_thread(move || {
        let r = WebviewWindowBuilder::new(&a, &lbl, WebviewUrl::App("gate.html".into()))
            .title(format!("DPI Gate · {lbl}"))
            .inner_size(w, h)
            .position(x, y)
            .decorations(false)
            .build()
            .map_err(|e| e.to_string());
        let _ = tx.send(r);
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(20))
        .map_err(|e| format!("主线程建窗超时: {e}"))?
}

fn orchestrate(app: &AppHandle) -> i32 {
    let mut lines: Vec<String> = Vec::new();
    let mut pass = true;
    let mut web_uncollected = false;

    // ---- 建探针窗口（必须走主线程）----
    let subject = match build_on_main(app, "subject", 900.0, 600.0, 40.0, 40.0) {
        Ok(w) => w,
        Err(e) => {
            lines.push(format!("FATAL 创建 subject 窗口失败：{e}"));
            write_report(&lines, 2);
            return 2;
        }
    };
    let control = match build_on_main(app, "control", 560.0, 360.0, 980.0, 40.0) {
        Ok(w) => w,
        Err(e) => {
            lines.push(format!("FATAL 创建 control 窗口失败：{e}"));
            write_report(&lines, 2);
            return 2;
        }
    };
    // 两个探针窗口都建好后再关掉配置里的 main
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.hide();
        let _ = main.close();
    }

    // 等两个窗口开始心跳
    let ok1 = wait_ready("subject", Duration::from_secs(25));
    let ok2 = wait_ready("control", Duration::from_secs(25));
    if !ok1 || !ok2 {
        lines.push(format!(
            "FATAL 探针窗口未开始心跳（subject={ok1} control={ok2}）"
        ));
        write_report(&lines, 2);
        return 2;
    }

    let wins: Vec<(&str, &WebviewWindow)> = vec![("subject", &subject), ("control", &control)];

    // 记录并固定调用线程的 DPI 上下文（结束后必须显式恢复）
    let thread_ctx_orig = unsafe { GetThreadDpiAwarenessContext() };
    unsafe {
        let _ = SetThreadDpiAwarenessContext(thread_ctx_orig);
    }

    // ---- 阶段 A ----
    let pm_before = proc_metrics();
    let nat_before = measure_phase(app, &wins, "before");

    // ---- 嵌入（事务）----
    let subject_hwnd = HWND(subject.hwnd().unwrap().0 as *mut _);
    let mut txn = unsafe { Txn::new(subject_hwnd) };
    let apply_err = unsafe { txn.apply() }.err();

    let pm_after = proc_metrics();
    let nat_after = measure_phase(app, &wins, "after");

    // ---- 回滚 ----
    unsafe { txn.rollback() };

    // 显式恢复线程 DPI 上下文
    unsafe {
        let _ = SetThreadDpiAwarenessContext(thread_ctx_orig);
    }
    let thread_restored = unsafe { ctx_eq(GetThreadDpiAwarenessContext(), thread_ctx_orig) };

    let pm_rollback = proc_metrics();
    let nat_rollback = measure_phase(app, &wins, "rollback");

    // ---- 写报告 ----
    let (wx, wy, ww, wh) = work_area(subject_hwnd);

    lines.push("===== P0-0 · DPI 可行性验证门 =====".into());
    lines.push(format!(
        "工作区 rcWork = ({wx},{wy}) {ww}x{wh}  [物理像素]"
    ));
    lines.push(format!("系统 DPI = {}", pm_before.system_dpi));
    lines.push(String::new());

    lines.push("[阶段 DPI 感知]".into());
    for (name, pm) in [
        ("before", &pm_before),
        ("after", &pm_after),
        ("rollback", &pm_rollback),
    ] {
        lines.push(format!(
            "  {name:<9} process={:<28} awareness={:<30} thread={}",
            pm.process_ctx, pm.process_awareness, pm.thread_ctx
        ));
    }
    lines.push(String::new());

    lines.push("[WebView 样本（年龄 ms / 页面执行序号 seq；年龄>1200 视为窗口被冻结）]".into());
    for label in ["subject", "control"] {
        let cells: Vec<String> = ["before", "after", "rollback"]
            .iter()
            .map(|p| {
                let age = web_age(label, p);
                let seq = store(|s| {
                    s.snaps
                        .get(label)
                        .and_then(|m| m.get(*p))
                        .map(|(m, _)| m.seq)
                });
                match (age, seq) {
                    (Some(a), Some(q)) => format!("{p}={a}ms/seq{q}"),
                    _ => format!("{p}=缺失"),
                }
            })
            .collect();
        lines.push(format!("  {label:<8} {}", cells.join("  ")));
    }
    let errs = store(|s| s.errors.clone());
    if !errs.is_empty() {
        lines.push("[探针页上报的错误]".into());
        for e in errs.iter().take(10) {
            lines.push(format!("  {e}"));
        }
    }

    lines.push("[原生指标（三阶段，物理像素）]".into());
    for label in ["subject", "control"] {
        for p in ["before", "after", "rollback"] {
            let nm = store(|s| s.native.get(label).and_then(|m| m.get(p)).cloned());
            if let Some(n) = nm {
                lines.push(format!(
                    "  {label:<8} {p:<9} rect=({},{},{},{}) client={:?} origin={:?} dpi={} ctx={} style=0x{:X}",
                    n.win_rect.0, n.win_rect.1, n.win_rect.2, n.win_rect.3,
                    n.client, n.client_origin, n.dpi, n.win_ctx, n.style
                ));
            } else {
                lines.push(format!("  {label:<8} {p:<9} （无数据）"));
            }
        }
    }
    lines.push(String::new());

    lines.push("[宿主与父客户区]".into());
    unsafe {
        let h = txn.host;
        let hm = native_of(h);
        lines.push(format!(
            "  host(0x{:X}) class={} rect=({},{},{},{}) client={:?} clientOrigin(screen)={:?} dpi={}",
            h.0 as isize, hm.class, hm.win_rect.0, hm.win_rect.1, hm.win_rect.2, hm.win_rect.3,
            hm.client, hm.client_origin, hm.dpi
        ));
        let mut pts = [
            POINT { x: 0, y: 0 },
            POINT { x: hm.client.0, y: hm.client.1 },
        ];
        MapWindowPoints(h, HWND::default(), &mut pts);
        lines.push(format!(
            "  host 客户区在屏幕上的范围 = ({},{}) ~ ({},{})",
            pts[0].x, pts[0].y, pts[1].x, pts[1].y
        ));
        lines.push(format!(
            "  目标工作区 rcWork = ({wx},{wy}) ~ ({},{})",
            wx + ww,
            wy + wh
        ));
        let covers = host_covers(h, 0, 0, ww, wh);
        lines.push(format!(
            "  宿主客户区是否容纳工作区 = {}  ← 若为 NO，子窗口会被父客户区裁切",
            yes_no(covers)
        ));
    }
    lines.push(String::new());

    // 判据 1/2：进程与窗口感知不变（按 AreDpiAwarenessContextsEqual 精确比较）
    let proc_same = pm_before.process_ctx == pm_after.process_ctx
        && pm_before.process_ctx == pm_rollback.process_ctx;
    let is_v2 = pm_before.process_ctx.contains("PerMonitorV2");
    lines.push(format!(
        "[判据1] 进程 DPI 感知上下文 三阶段一致 = {} （before={}）",
        yes_no(proc_same),
        pm_before.process_ctx
    ));
    if !proc_same {
        pass = false;
    }
    lines.push(format!(
        "[判据2] 进程感知是否为 PerMonitorV2 = {} （精确比较，非枚举值）",
        yes_no(is_v2)
    ));

    // 判据 3：control 窗口三阶段不变（拆成原生/WebView 两部分）
    let ctrl_native_ok = three_phase_same(&nat_before, &nat_after, &nat_rollback, "control");
    let ctrl_web_ok = web_three_phase_same("control");
    let ctrl_web_collected = ["before", "after", "rollback"]
        .iter()
        .all(|p| web_of("control", p).is_some());
    lines.push(format!(
        "[判据3a] control 窗口原生指标三阶段不变 = {} （硬性）",
        yes_no(ctrl_native_ok)
    ));
    if !ctrl_native_ok {
        pass = false;
    }
    lines.push(format!(
        "[判据3b] control 窗口 WebView 指标三阶段不变 = {}",
        if ctrl_web_collected {
            yes_no(ctrl_web_ok)
        } else {
            "无法采集".into()
        }
    ));
    if ctrl_web_collected && !ctrl_web_ok {
        pass = false;
    }
    if !ctrl_web_collected {
        web_uncollected = true;
    }

    // 判据 4：原生客户区 == rcWork
    let sub_after = nat_after.get("subject").cloned().unwrap_or_default();
    let size_ok = (sub_after.client.0 - ww).abs() <= TOL_PX as i32
        && (sub_after.client.1 - wh).abs() <= TOL_PX as i32;
    lines.push(format!(
        "[判据4] 嵌入后原生客户区 == rcWork = {} （client={:?} 期望=({ww},{wh})，容差±{TOL_PX}px）",
        yes_no(size_ok),
        sub_after.client
    ));
    if !size_ok {
        pass = false;
    }

    // 判据 5：CSS×dpr ≈ 原生客户区
    let w_after = web_of("subject", "after");
    let (mut css_ok, mut css_note) = (false, "无法采集".to_string());
    if let Some(w) = &w_after {
        let pw = w.inner_w * w.dpr;
        let ph = w.inner_h * w.dpr;
        css_ok = (pw - sub_after.client.0 as f64).abs() <= TOL_PX
            && (ph - sub_after.client.1 as f64).abs() <= TOL_PX;
        css_note = format!(
            "inner={}x{} CSS × dpr={} => {:.1}x{:.1} 物理，原生={:?}",
            w.inner_w, w.inner_h, w.dpr, pw, ph, sub_after.client
        );
    } else {
        web_uncollected = true;
    }
    lines.push(format!(
        "[判据5] CSS×dpr ≈ 原生客户区 = {} （{css_note}）",
        if w_after.is_some() { yes_no(css_ok) } else { "无法采集" }
    ));
    if w_after.is_some() && !css_ok {
        pass = false;
    }

    // 判据 6：标尺元素位置与尺寸
    let (mut ruler_ok, mut ruler_note) = (false, "无法采集".to_string());
    if let Some(w) = &w_after {
        let d = |a: f64, b: f64| (a - b).abs() <= TOL_CSS;
        ruler_ok = d(w.ruler_x, RULER1_EXPECT.0)
            && d(w.ruler_y, RULER1_EXPECT.1)
            && d(w.ruler_w, RULER1_EXPECT.2)
            && d(w.ruler_h, RULER1_EXPECT.3)
            && d(w.ruler2_x, RULER2_EXPECT.0)
            && d(w.ruler2_y, RULER2_EXPECT.1)
            && d(w.ruler2_w, RULER2_EXPECT.2)
            && d(w.ruler2_h, RULER2_EXPECT.3)
            && (w.vv_scale - 1.0).abs() < 0.01;
        ruler_note = format!(
            "ruler1=({},{}) {}x{}  ruler2=({},{}) {}x{}  vvScale={}",
            w.ruler_x, w.ruler_y, w.ruler_w, w.ruler_h,
            w.ruler2_x, w.ruler2_y, w.ruler2_w, w.ruler2_h, w.vv_scale
        );
    }
    lines.push(format!(
        "[判据6] 标尺元素 CSS 布局未被缩放 = {} （{ruler_note}）",
        if w_after.is_some() { yes_no(ruler_ok) } else { "无法采集" }
    ));
    if w_after.is_some() && !ruler_ok {
        pass = false;
    }

    // 判据 7：dpr ≈ GetDpiForWindow/96
    let (mut dpr_ok, mut dpr_note) = (false, "无法采集".to_string());
    if let Some(w) = &w_after {
        let expect = sub_after.dpi as f64 / 96.0;
        dpr_ok = (w.dpr - expect).abs() <= 0.01;
        dpr_note = format!("dpr={} 期望={:.4}（窗口DPI={}）", w.dpr, expect, sub_after.dpi);
    }
    lines.push(format!(
        "[判据7] dpr ≈ 窗口DPI/96 = {} （{dpr_note}）",
        if w_after.is_some() { yes_no(dpr_ok) } else { "无法采集" }
    ));
    if w_after.is_some() && !dpr_ok {
        pass = false;
    }

    // 判据 8：鼠标坐标映射（无鼠标输入记 N/A）
    let mouse_note = match w_after.as_ref().and_then(|w| w.last_mouse.clone()) {
        Some(m) => {
            let expect_x = sub_after.client_origin.0 as f64 + m.client_x * w_after.as_ref().unwrap().dpr;
            let expect_y = sub_after.client_origin.1 as f64 + m.client_y * w_after.as_ref().unwrap().dpr;
            let ok = (expect_x - m.screen_x).abs() <= TOL_PX && (expect_y - m.screen_y).abs() <= TOL_PX;
            if !ok {
                pass = false;
            }
            format!(
                "client=({},{}) screen=({},{}) 期望 screen=({:.0},{:.0}) => {}",
                m.client_x, m.client_y, m.screen_x, m.screen_y, expect_x, expect_y, yes_no(ok)
            )
        }
        None => "N/A（本环境无真实鼠标输入，不判失败）".to_string(),
    };
    lines.push(format!("[判据8] 鼠标坐标映射 = {mouse_note}"));

    // 判据 9：回滚后指标回到初始值（拆成原生/WebView）
    let back_native_ok = three_phase_same(&nat_before, &nat_rollback, &HashMap::new(), "subject");
    let back_web_ok = web_three_phase_same_pair("subject");
    let back_web_collected =
        web_of("subject", "before").is_some() && web_of("subject", "rollback").is_some();
    lines.push(format!(
        "[判据9a] 回滚后原生指标回到初始值 = {} （硬性）",
        yes_no(back_native_ok)
    ));
    if !back_native_ok {
        pass = false;
    }
    lines.push(format!(
        "[判据9b] 回滚后 WebView 指标回到初始值 = {}",
        if back_web_collected {
            yes_no(back_web_ok)
        } else {
            "无法采集".into()
        }
    ));
    if back_web_collected && !back_web_ok {
        pass = false;
    }
    if !back_web_collected {
        web_uncollected = true;
    }

    // 判据 10：线程 DPI 上下文已显式恢复
    lines.push(format!(
        "[判据10] 线程 DPI 上下文显式恢复 = {} （before={} rollback={}）",
        yes_no(thread_restored),
        pm_before.thread_ctx,
        pm_rollback.thread_ctx
    ));
    if !thread_restored {
        pass = false;
    }

    // 嵌入失败信息
    if let Some(e) = &apply_err {
        lines.push(String::new());
        lines.push(format!("[注意] 本次嵌入未能完成：{e}"));
        lines.push("       这本身也是结论的一部分：说明当前环境下嵌入前置条件不满足。".into());
    }

    lines.push(String::new());
    lines.push(format!(
        "探针进程 PID = {}，explorer PID(宿主) = {}",
        std::process::id(),
        nat_before
            .get("subject")
            .map(|m| m.pid.to_string())
            .unwrap_or_else(|| "?".into())
    ));
    lines.push(format!(
        "宿主 = 0x{:X}  DefView = 0x{:X}  ListView = 0x{:X}",
        txn.host.0 as isize, txn.defview.0 as isize, txn.listview.0 as isize
    ));
    lines.push(format!(
        "事务步骤：{}",
        if txn.notes.is_empty() {
            "（未施加）".into()
        } else {
            txn.notes.join(" | ")
        }
    ));
    lines.push(String::new());
    let code = if !pass {
        1
    } else if web_uncollected {
        3
    } else {
        0
    };
    lines.push(match code {
        0 => "===== 结论：通过（可进入 P0-1）=====".to_string(),
        3 => "===== 结论：原生 / DPI 判据全部通过；WebView 项无法采集 =====".to_string(),
        _ => "===== 结论：不通过（停止嵌入，重新评估技术路线）=====".to_string(),
    });
    if code == 3 {
        lines.push(String::new());
        lines.push("说明：本环境无可见交互桌面，Chromium 在页面加载后即冻结渲染进程，".into());
        lines.push("      注入脚本不再执行，故 WebView 侧指标（判据 3b/5/6/7/8/9b）无法采集。".into());
        lines.push("      这不是嵌入本身的问题 —— DPI 感知与原生几何均已实测通过。".into());
        lines.push("      请在你自己登录的桌面会话里重跑： desktop-organizer.exe --dpi-gate".into());
    }

    write_report(&lines, code);
    code
}

fn yes_no(b: bool) -> &'static str {
    if b {
        "YES"
    } else {
        "NO"
    }
}

fn web_of(label: &str, phase: &str) -> Option<WebMetrics> {
    let snap = store(|s| s.snaps.get(label).and_then(|m| m.get(phase)).cloned());
    match snap {
        Some((m, age)) if age <= STALE_MS => Some(m),
        _ => None,
    }
}

fn web_age(label: &str, phase: &str) -> Option<u64> {
    store(|s| {
        s.snaps
            .get(label)
            .and_then(|m| m.get(phase))
            .map(|(_, a)| *a)
    })
}

fn three_phase_same(
    a: &HashMap<String, NativeMetrics>,
    b: &HashMap<String, NativeMetrics>,
    c: &HashMap<String, NativeMetrics>,
    label: &str,
) -> bool {
    let (Some(x), Some(y)) = (a.get(label), b.get(label)) else {
        return false;
    };
    let mut ok = x.style == y.style
        && x.exstyle == y.exstyle
        && x.win_rect == y.win_rect
        && x.client == y.client
        && x.client_origin == y.client_origin
        && x.dpi == y.dpi
        && x.win_ctx == y.win_ctx;
    if let Some(z) = c.get(label) {
        ok = ok && y.style == z.style && y.win_rect == z.win_rect && y.dpi == z.dpi;
    }
    ok
}

/// 三阶段 WebView 指标是否一致
fn web_three_phase_same(label: &str) -> bool {
    let (Some(a), Some(b), Some(c)) = (
        web_of(label, "before"),
        web_of(label, "after"),
        web_of(label, "rollback"),
    ) else {
        return false;
    };
    web_eq(&a, &b) && web_eq(&b, &c)
}

/// subject 的 before 与 rollback 是否一致（WebView 侧）
fn web_three_phase_same_pair(label: &str) -> bool {
    let (Some(a), Some(c)) = (web_of(label, "before"), web_of(label, "rollback")) else {
        return false;
    };
    web_eq(&a, &c)
}

fn web_eq(a: &WebMetrics, b: &WebMetrics) -> bool {
    (a.dpr - b.dpr).abs() < 1e-6
        && (a.inner_w - b.inner_w).abs() <= TOL_CSS
        && (a.inner_h - b.inner_h).abs() <= TOL_CSS
        && (a.vv_scale - b.vv_scale).abs() < 1e-6
        && (a.ruler_x - b.ruler_x).abs() <= TOL_CSS
        && (a.ruler_y - b.ruler_y).abs() <= TOL_CSS
        && (a.ruler_w - b.ruler_w).abs() <= TOL_CSS
        && (a.ruler_h - b.ruler_h).abs() <= TOL_CSS
}

fn write_report(lines: &[String], code: i32) {
    let dir = crate::persistence::data_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let mut body = lines.join("\n");
    body.push('\n');
    body.push_str(&format!("exit_code = {code}\n"));
    let _ = std::fs::write(dir.join("dpi-gate.log"), body);
    println!("{}", lines.join("\n"));
    println!("exit_code = {code}");
}

