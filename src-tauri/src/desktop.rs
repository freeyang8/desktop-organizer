//! 桌面嵌入（P0-1 / P0-2，按代码评审重做）
//!
//! ## 形态
//! 窗口成为「桌面层」的一部分：壁纸之上、普通窗口之下，覆盖桌面图标层，并能接收鼠标事件。
//!
//! ## 关键结论（实测得出，勿轻易回退）
//! 1. **不能用 `SetParent` 挂到 Progman** —— 实测窗口收到 0 条鼠标消息（保持顶层窗口则正常）。
//!    改用「顶层窗口 + `WM_WINDOWPOSCHANGING` 里强制 `HWND_BOTTOM`」。
//!    `HWND_BOTTOM` 是 `HWND(1)`，**不是 `HWND::default()`（那是 `HWND_TOP`）**。
//! 2. **必须隐藏 `SHELLDLL_DefView`**（不只是 `SysListView32`），否则它铺满全屏吞掉鼠标事件。
//! 3. 宿主客户区 ≠ 屏幕坐标系；子窗口坐标相对父客户区而 `GetWindowRect` 返回屏幕坐标。
//! 4. 外框/客户区差值随系统而异 → 迭代拟合，以实测客户区为准。
//! 5. 图标层是**全局**的（覆盖整个虚拟桌面），所以窗口必须覆盖**虚拟桌面范围**，
//!    否则副屏图标被隐藏却没有整理器覆盖。
//!
//! ## 安全约束（评审 P0）
//! - **嵌入态隐藏窗口前，必须先无条件恢复系统桌面图标**；显示后再重新抑制。
//! - Shell 失效（Explorer 重启）时**原子废弃旧状态**：卸子类、清状态、递增 generation，
//!   并通知前端重新附着；不能只返回 false 让前端与后端状态不一致。
//! - 子类化统一用 `SetWindowSubclass`（每 HWND 独立上下文），不用 `static mut` 裸函数指针。
//! - 恢复标记**先落盘**再执行隐藏，宁可重复 `ShowWindow` 也不能漏恢复。
//! - 看门狗用**单调时钟**（`GetTickCount64`），常驻运行；只在「Shell 身份失败」或
//!   「窗口可见且长时间无前端心跳」时才恢复，休眠/显示变化后有宽限期。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};

use tauri::Manager;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, FindWindowW, GetClassNameW, GetClientRect,
    GetParent, GetWindow, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    RegisterWindowMessageW, SendMessageTimeoutW, SetWindowPos, ShowWindow, WindowFromPoint,
    GET_WINDOW_CMD, GWL_EXSTYLE, GWL_STYLE, HWND_BOTTOM,
    SMTO_NORMAL, SW_HIDE, SW_SHOW, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEMOVE, WM_NCDESTROY, WM_POWERBROADCAST, WM_RBUTTONDOWN, WM_SETTINGCHANGE,
    WM_WINDOWPOSCHANGING, WINDOWPOS, WS_VISIBLE,
};

use crate::recovery::{self, Target};

pub const TOL_PX: i32 = 2;

/// 嵌入后允许前端无心跳的时长（ms）。低于此值不判定卡死。
const STUCK_MS: u64 = 90_000;
/// 刚附着 / 显示变化的宽限期（ms），期间不做卡死判定。
const GRACE_MS: u64 = 45_000;
/// **休眠/睡眠恢复后**的宽限期。WebView2 从挂起恢复可能长时间不跑计时器，
/// 而且用户往往不会立刻碰鼠标，所以给得比普通宽限期长得多。
const RESUME_GRACE_MS: u64 = 180_000;
/// 唤醒后**主动探测**前端的时限。超过它前端还没心跳，就直接重载页面。
///
/// 不能只靠 `RESUME_GRACE_MS` 兜着：日志实测每次唤醒后前端都没能自己恢复，
/// 而按「180s 宽限 + 90s 判定 + 90s 判定」要等约 4.5 分钟才会走到重载，
/// 这段时间界面**看得见但点不动**，用户只会以为程序死了。
const RESUME_PROBE_MS: u64 = 20_000;
/// 看门狗轮询间隔（ms）
const WATCHDOG_TICK_MS: u64 = 3_000;

/// `SWP_ASYNCWINDOWPOS`：跨线程 SetWindowPos 时**必须**带上。
///
/// 不带这个标志时，`SetWindowPos` 会同步 `SendMessage` 到窗口所属的 UI 线程等它处理完
/// `WM_WINDOWPOSCHANGING` / `WM_SIZE` 才返回。而 DPI 切换那一刻 UI 线程正卡在 WebView2
/// 的重排里，于是调用方（reconcile / watchdog 线程）被一起拖死：
/// 日志实测 15:28 那次看门狗打了「① 抖动唤醒」之后就再没有任何输出 ——
/// 连兜底路径都跟着挂了，所以永远等不到自愈。
///
/// 带上它之后，调用只入队立即返回；若调用方本身就是窗口线程，系统会自动忽略该标志。
const SWP_ASYNCWINDOWPOS: u32 = 0x4000;

/* ================= 单调时钟 ================= */

/// 单调毫秒（不受系统时间调整 / 休眠影响）
fn tick_ms() -> u64 {
    unsafe { GetTickCount64() }
}

/* ================= 状态 ================= */

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Phase {
    #[default]
    Detached,
    Attached,
    /// 正在重挂（Shell 重建）
    Reconciling,
}

#[derive(Clone, Debug, Default)]
pub struct AttachState {
    pub phase: Phase,
    /// 每次成功附着递增；旧 generation 的异步结果必须丢弃
    pub generation: u64,
    pub subject: isize,
    pub host: isize,
    pub defview: isize,
    pub listview: isize,
    pub orig_rect: (i32, i32, i32, i32),
    pub dv_was_visible: bool,
    pub lv_was_visible: bool,
    /// 当前是否处于「已隐藏系统图标层」状态
    pub icons_suppressed: bool,
    /// 因为窗口被隐藏而临时恢复过图标（显示时要重新抑制）
    pub restored_for_hide: bool,
    /// 卡死判定的宽限期截止（单调 ms）
    pub grace_until: u64,
    pub hit_test: Vec<(i32, i32, bool, String)>,
    pub client: (i32, i32),
    pub fit_iters: u32,
}

static STATE: Mutex<Option<AttachState>> = Mutex::new(None);
/// 串行化 attach / detach / reconcile / hide / show —— 评审要求单一 actor 语义
static OP_LOCK: Mutex<()> = Mutex::new(());
/// 前端最近一次心跳（单调 ms）
static HEARTBEAT: AtomicU64 = AtomicU64::new(0);
/// 窗口当前是否被用户隐藏（隐藏时 WebView 会被冻结，不能据此判卡死）
static WINDOW_HIDDEN: AtomicBool = AtomicBool::new(false);

fn log(m: &str) {
    crate::persistence::log_app(m);
}

/// 取全局串行锁，并记录**等锁**耗时。
///
/// `OP_LOCK` 串行化了 attach / detach / reconcile / hide / show。只要某次操作在持锁期间
/// 被 Shell / COM 调用拖住，其它操作（含托盘点击、热键唤出）就得排队 ——
/// 用户看到的现象正是「点了没反应」。所以等锁超过 1s 必须留痕。
fn lock_op(what: &'static str) -> std::sync::MutexGuard<'static, ()> {
    let t0 = crate::diag::tick_ms();
    // 与原先 `OP_LOCK.lock()` 行为一致：忽略中毒，照常取锁
    let g = OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let waited = crate::diag::tick_ms().saturating_sub(t0);
    if waited >= 1000 {
        log(&format!(
            "OP_LOCK 等待 {waited}ms（本次调用方 {what}）—— 上一个操作持锁过久，界面会表现为无响应"
        ));
    }
    g
}

pub fn is_attached() -> bool {
    STATE
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.phase == Phase::Attached)
        .unwrap_or(false)
}

pub fn current_state() -> Option<AttachState> {
    STATE.lock().unwrap().clone()
}

/* ================= 桌面窗口发现与身份校验 ================= */

#[derive(Clone, Copy, Debug, Default)]
pub struct DesktopWindows {
    pub host: isize,
    pub defview: isize,
    pub listview: isize,
}

/// 找到**拥有 SHELLDLL_DefView 子窗口**的那个顶层窗口（Progman 或某个 WorkerW）。
/// 常见拓扑里 WorkerW 是 Progman 的**顶层兄弟**，所以只能这样反查，不能靠父子链。
unsafe extern "system" fn enum_defview_owner(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = lparam.0 as *mut isize;
    if let Ok(dv) = FindWindowExW(hwnd, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null()) {
        if !dv.0.is_null() {
            *out = hwnd.0 as isize;
            return BOOL(0);
        }
    }
    BOOL(1)
}

pub fn find_desktop_windows() -> DesktopWindows {
    unsafe {
        let progman = FindWindowW(w!("Progman"), PCWSTR::null()).unwrap_or_default();
        if progman.0.is_null() {
            return DesktopWindows::default();
        }
        // 触发 Explorer 生成 WorkerW（0x052C / wParam=0xD / lParam=1）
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

        let mut host = progman;
        let mut defview =
            FindWindowExW(progman, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
                .unwrap_or_default();

        if defview.0.is_null() {
            let mut found: isize = 0;
            let _ = EnumWindows(
                Some(enum_defview_owner),
                LPARAM(&mut found as *mut isize as isize),
            );
            if found != 0 {
                host = HWND(found as *mut _);
                defview =
                    FindWindowExW(host, HWND::default(), w!("SHELLDLL_DefView"), PCWSTR::null())
                        .unwrap_or_default();
            }
        }

        let listview = if defview.0.is_null() {
            HWND::default()
        } else {
            FindWindowExW(defview, HWND::default(), w!("SysListView32"), PCWSTR::null())
                .unwrap_or_default()
        };
        DesktopWindows {
            host: host.0 as isize,
            defview: defview.0 as isize,
            listview: listview.0 as isize,
        }
    }
}

unsafe fn class_of(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = GetClassNameW(hwnd, &mut buf);
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

unsafe fn pid_of(h: HWND) -> u32 {
    let mut p = 0u32;
    GetWindowThreadProcessId(h, Some(&mut p));
    p
}

/// 取进程映像名（小写，不含路径）
unsafe fn image_name_of_pid(pid: u32) -> Option<String> {
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
    let mut buf = [0u16; 512];
    let mut len = buf.len() as u32;
    let ok = QueryFullProcessImageNameW(
        h,
        PROCESS_NAME_WIN32,
        windows::core::PWSTR(buf.as_mut_ptr()),
        &mut len,
    )
    .is_ok();
    let _ = windows::Win32::Foundation::CloseHandle(h);
    if !ok {
        return None;
    }
    let full = String::from_utf16_lossy(&buf[..len as usize]);
    Some(
        full.rsplit(['\\', '/'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase(),
    )
}

/// 身份校验：类名 + 所属进程必须是 explorer.exe。
///
/// 关键修正：**WorkerW 是 Progman 的顶层兄弟**，不是它的子窗口，
/// 所以不能要求祖先链里出现 Progman —— 否则看门狗会在常见机器上恒判失败、每 10 秒误报。
pub fn verify_desktop_window(hwnd: isize, expect_class: &str) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let h = HWND(hwnd as *mut _);
        let cls = class_of(h);
        if !cls.eq_ignore_ascii_case(expect_class) {
            log(&format!("verify: 类名不符 期望={expect_class} 实际={cls}"));
            return false;
        }
        match image_name_of_pid(pid_of(h)) {
            Some(n) if n == "explorer.exe" => {}
            other => {
                log(&format!("verify: 进程不符 image={other:?}"));
                return false;
            }
        }
        if cls.eq_ignore_ascii_case("Progman") || cls.eq_ignore_ascii_case("WorkerW") {
            return true;
        }
        let mut cur = h;
        let mut guard = 0;
        while !cur.0.is_null() && guard < 64 {
            let c = class_of(cur);
            if c.eq_ignore_ascii_case("Progman") || c.eq_ignore_ascii_case("WorkerW") {
                return true;
            }
            cur = GetParent(cur).unwrap_or_default();
            guard += 1;
        }
        log("verify: 不在 Shell 桌面层级内");
        false
    }
}

/// Shell 是否仍然健康（宿主存在 + 身份正确 + 图标层窗口仍在）
fn shell_alive(st: &AttachState) -> bool {
    if st.host == 0 {
        return false;
    }
    let cls = unsafe { class_of(HWND(st.host as *mut _)) };
    if !verify_desktop_window(st.host, &cls) {
        return false;
    }
    if st.defview != 0 && !verify_desktop_window(st.defview, "SHELLDLL_DefView") {
        return false;
    }
    true
}

/* ================= 可见性（显式位） ================= */

/// 显式 WS_VISIBLE 位 —— 不能用 IsWindowVisible（父窗口隐藏时子窗口会误报 false）
pub fn explicit_visible(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { (GetWindowLongPtrW(HWND(hwnd as *mut _), GWL_STYLE) & (WS_VISIBLE.0 as isize)) != 0 }
}

pub fn show_window_explicit(hwnd: isize, visible: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = ShowWindow(
            HWND(hwnd as *mut _),
            if visible { SW_SHOW } else { SW_HIDE },
        );
    }
}

/// 抑制 / 恢复系统桌面图标层（DefView + ListView）。
/// 图标层是**全局**的，覆盖整个虚拟桌面，所以与窗口覆盖范围无关。
fn suppress_icons(st: &AttachState, suppress: bool) {
    if st.defview != 0 {
        show_window_explicit(st.defview, !suppress);
    }
    if st.listview != 0 {
        show_window_explicit(st.listview, !suppress);
    }
}

/// 无条件恢复系统图标（幂等，可重复调用）
fn restore_icons_now(st: &AttachState) {
    if st.defview != 0 {
        show_window_explicit(st.defview, true);
    }
    if st.listview != 0 {
        show_window_explicit(st.listview, true);
    }
}

/* ================= 几何 ================= */

/// 虚拟桌面范围（所有显示器并集）。保留作诊断用途，**不再用于窗口布局**。
pub fn virtual_bounds() -> (i32, i32, i32, i32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
        SM_YVIRTUALSCREEN,
    };
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w <= 0 || h <= 0 {
            (0, 0, 1920, 1080)
        } else {
            (x, y, w, h)
        }
    }
}

/// 主显示器的工作区（物理像素）。
///
/// ★ 嵌入窗口只覆盖**主屏**：
/// 界面是按单屏设计的，把一个窗口拉到整个虚拟桌面（双屏 4480×1600）会让
/// 坞/磁贴/状态栏横跨两块屏 → 用户看到的就是「全部错位」。
/// 多屏的正确做法是**每块屏一个窗口**（尚未实现），在那之前只覆盖主屏。
pub fn primary_work_area() -> (i32, i32, i32, i32) {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let r = mi.rcWork;
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        } else {
            virtual_bounds()
        }
    }
}

/// 当前显示器数量（用于判断多屏场景）
pub fn monitor_count() -> usize {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
    unsafe extern "system" fn cb(
        _h: HMONITOR,
        _hdc: HDC,
        _r: *mut RECT,
        data: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::BOOL {
        let n = data.0 as *mut usize;
        *n += 1;
        windows::Win32::Foundation::BOOL(1)
    }
    let mut n: usize = 0;
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), windows::Win32::Foundation::LPARAM(&mut n as *mut usize as isize));
    }
    n.max(1)
}

/// 兼容旧接口：返回窗口所在显示器的 rcWork
pub fn work_area(hwnd: isize) -> (i32, i32, i32, i32) {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    unsafe {
        let h = HWND(hwnd as *mut _);
        let hmon = MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST);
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

unsafe fn win_rect(hwnd: HWND) -> (i32, i32, i32, i32) {
    let mut r = RECT::default();
    let _ = GetWindowRect(hwnd, &mut r);
    (r.left, r.top, r.right - r.left, r.bottom - r.top)
}

unsafe fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut r = RECT::default();
    let _ = GetClientRect(hwnd, &mut r);
    (r.right - r.left, r.bottom - r.top)
}

unsafe fn client_origin_screen(hwnd: HWND) -> (i32, i32) {
    let mut p = [POINT { x: 0, y: 0 }];
    MapWindowPoints(hwnd, HWND::default(), &mut p);
    (p[0].x, p[0].y)
}

/* ================= 子类化（钉底 + Shell 生命周期 + 输入探针） ================= */

const SUBCLASS_ID: usize = 0x4F52_4741; // 'ORGA'

static PROBE_ON: AtomicBool = AtomicBool::new(false);
static PROBE_MOUSE: AtomicU64 = AtomicU64::new(0);
static PROBE_HITTEST: AtomicU64 = AtomicU64::new(0);
static PROBE_LAST: AtomicU64 = AtomicU64::new(0);
static PIN_ON: AtomicBool = AtomicBool::new(false);

/// 注册的 TaskbarCreated 消息 id（Explorer 重启后广播）
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
/// reconcile 任务投递通道
static RECONCILE_TX: OnceLock<mpsc::Sender<&'static str>> = OnceLock::new();

unsafe extern "system" fn shell_subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _refdata: usize,
) -> windows::Win32::Foundation::LRESULT {
    // ① 钉底：任何试图改变 z 序的请求一律压到最底
    if msg == WM_WINDOWPOSCHANGING && PIN_ON.load(Ordering::Relaxed) {
        let wpos = lp.0 as *mut WINDOWPOS;
        if !wpos.is_null() {
            if (*wpos).flags.0 & windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER.0 == 0 {
                (*wpos).hwndInsertAfter = HWND_BOTTOM;
            }
        }
    }

    // ② 输入探针（仅诊断用）
    if PROBE_ON.load(Ordering::Relaxed) {
        if msg == WM_MOUSEMOVE
            || msg == WM_LBUTTONDOWN
            || msg == WM_LBUTTONUP
            || msg == WM_RBUTTONDOWN
        {
            PROBE_MOUSE.fetch_add(1, Ordering::Relaxed);
            PROBE_LAST.store(tick_ms(), Ordering::Relaxed);
        } else if msg == 0x0084 {
            // WM_NCHITTEST
            PROBE_HITTEST.fetch_add(1, Ordering::Relaxed);
        }
    }

    // ③ Shell 生命周期：只投递 reconcile 任务，**不在窗口过程内重挂**
    let is_taskbar = TASKBAR_CREATED.get().map(|m| *m == msg).unwrap_or(false);
    if is_taskbar {
        post_reconcile("taskbar-created");
    } else {
        match msg {
            WM_DISPLAYCHANGE => post_reconcile("display-change"),
            WM_DPICHANGED => post_reconcile("dpi-changed"),
            WM_SETTINGCHANGE => post_reconcile("settings-change"),
            WM_POWERBROADCAST => {
                let code = wp.0 as u32;
                let name = power_event_name(code);
                if code == 0x000A {
                    // 只是插拔电源 / 电量变化：不影响窗口层级。
                    // 这里**不**重排、**不**延长宽限期 —— 否则每次插拔电源都会
                    // 把「前端无心跳」的判定往后推 180s，反而掩盖真正的卡死。
                    log(&format!("power: {name}（wparam=0x{code:X}）→ 忽略，不重排"));
                } else {
                    log(&format!("power: {name}（wparam=0x{code:X}）→ 延长宽限期并重排"));
                    extend_resume_grace();
                    post_reconcile("power");
                }
            }
            _ => {}
        }
    }

    // ④ 窗口销毁时清理子类化，避免过程链残留
    if msg == WM_NCDESTROY {
        PIN_ON.store(false, Ordering::Relaxed);
        PROBE_ON.store(false, Ordering::Relaxed);
        let _ = RemoveWindowSubclass(hwnd, Some(shell_subclass), SUBCLASS_ID);
    }

    DefSubclassProc(hwnd, msg, wp, lp)
}

/// 安装子类化（每 HWND 独立上下文，无全局裸函数指针）
fn install_subclass(hwnd: HWND) {
    unsafe {
        // refdata 传 0：当前 proc 不需要上下文，避免任何悬垂指针
        if !SetWindowSubclass(hwnd, Some(shell_subclass), SUBCLASS_ID, 0).as_bool() {
            let err = windows::Win32::Foundation::GetLastError();
            log(&format!("desktop: SetWindowSubclass 失败 err={:?}", err));
            return;
        }
    }
    PIN_ON.store(true, Ordering::Relaxed);
    log("desktop: 已安装子类化（钉底 + Shell 生命周期）");
}

fn remove_subclass(hwnd: HWND) {
    PIN_ON.store(false, Ordering::Relaxed);
    unsafe {
        let _ = RemoveWindowSubclass(hwnd, Some(shell_subclass), SUBCLASS_ID);
    }
    log("desktop: 已卸载子类化");
}

/* ================= 输入探针（诊断用） ================= */

pub fn start_input_probe(_hwnd: isize) {
    PROBE_MOUSE.store(0, Ordering::Relaxed);
    PROBE_HITTEST.store(0, Ordering::Relaxed);
    PROBE_ON.store(true, Ordering::Relaxed);
    log("input-probe: 开始统计鼠标消息");
}

pub fn input_probe_report() -> String {
    format!(
        "鼠标消息={} 次（其中 WM_NCHITTEST={}），最近一次={}ms 前",
        PROBE_MOUSE.load(Ordering::Relaxed),
        PROBE_HITTEST.load(Ordering::Relaxed),
        tick_ms().saturating_sub(PROBE_LAST.load(Ordering::Relaxed))
    )
}

pub fn stop_input_probe() {
    PROBE_ON.store(false, Ordering::Relaxed);
}

/// 把光标移到若干点（**只移动，不点击**）
pub fn cursor_probe(points: &[(i32, i32)]) {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, SetCursorPos};
        let mut orig = POINT::default();
        let _ = GetCursorPos(&mut orig);
        for (x, y) in points {
            let _ = SetCursorPos(*x, *y);
            std::thread::sleep(std::time::Duration::from_millis(350));
        }
        let _ = SetCursorPos(orig.x, orig.y);
    }
}

/* ================= 命中自检 ================= */

/// 命中自检（顶层窗口语义）：被**桌面层**（Progman/WorkerW/DefView）命中才算失败；
/// 被普通应用窗口遮挡属正常 —— 我们本来就该在它们下面。
fn hit_test_all(
    me: HWND,
    _host: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Vec<(i32, i32, bool, String)> {
    let pts = [
        (x + w / 2, y + h / 2),
        (x + 12, y + 12),
        (x + w - 12, y + 12),
        (x + 12, y + h - 12),
        (x + w - 12, y + h - 12),
    ];
    unsafe {
        pts.iter()
            .map(|(px, py)| {
                let top = WindowFromPoint(POINT { x: *px, y: *py });
                let cls = class_of(top);
                let is_desktop = cls.eq_ignore_ascii_case("Progman")
                    || cls.eq_ignore_ascii_case("WorkerW")
                    || cls.eq_ignore_ascii_case("SHELLDLL_DefView");
                let ok = top == me || pid_of(top) == std::process::id() || !is_desktop;
                (*px, *py, ok, format!("{cls}[pid{}]", pid_of(top)))
            })
            .collect()
    }
}

/* ================= 事务：应用 ================= */

/// 应用嵌入。任一步失败 → 已做的变更**逆序回滚**后再返回 Err。
pub fn apply_attach(hwnd: isize) -> Result<AttachState, String> {
    let me = HWND(hwnd as *mut _);
    let dw = find_desktop_windows();
    if dw.host == 0 {
        return Err("未找到桌面宿主（Progman）".into());
    }
    if dw.defview == 0 {
        return Err("未找到桌面图标层（SHELLDLL_DefView）".into());
    }

    let mut st = AttachState {
        phase: Phase::Detached,
        subject: hwnd,
        host: dw.host,
        defview: dw.defview,
        listview: dw.listview,
        orig_rect: unsafe { win_rect(me) },
        dv_was_visible: explicit_visible(dw.defview),
        lv_was_visible: explicit_visible(dw.listview),
        grace_until: tick_ms() + GRACE_MS,
        ..Default::default()
    };

    // ① 修改桌面窗口**之前**先落盘恢复标记（原子写）
    let targets = vec![
        Target {
            role: "desktop_defview".into(),
            class: "SHELLDLL_DefView".into(),
            explicit_visible: st.dv_was_visible,
            hide_applied: false,
            hide_may_have_happened: false,
        },
        Target {
            role: "desktop_iconlist".into(),
            class: "SysListView32".into(),
            explicit_visible: st.lv_was_visible,
            hide_applied: false,
            hide_may_have_happened: false,
        },
    ];
    let marker = recovery::build_marker(
        unsafe { pid_of(HWND(dw.host as *mut _)) },
        "attach",
        targets,
    );
    recovery::write_atomic(&marker)?;

    // ② ★ 先把「可能已隐藏」标记落盘，**再**执行隐藏。
    //    进程若在两者之间崩溃，恢复程序仍会恢复图标（宁可重复 ShowWindow，不可漏恢复）。
    recovery::mark_may_hide(&marker)?;

    // ③ 应用
    let mut applied: Vec<&'static str> = Vec::new();
    let (vx, vy, vw, vh) = primary_work_area();
    let r = (|| -> Result<(), String> {
        unsafe {
            install_subclass(me);
            applied.push("subclass");

            suppress_icons(&st, true);
            applied.push("suppress_icons");

            // 只覆盖**主屏工作区**（见 primary_work_area 的说明）
            // ★ 这里**不能**带 SWP_NOZORDER：带上它 hwndInsertAfter=HWND_BOTTOM 会被忽略，
            //   窗口就会停在启动时的「最上层」不动 —— 用户看到的就是「悬浮在最上面」。
            let flags = windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                0x0010 | 0x0040 | 0x0020, // NOACTIVATE|SHOWWINDOW|FRAMECHANGED（不含 NOZORDER）
            );
            let _ = SetWindowPos(me, HWND_BOTTOM, vx, vy, vw, vh, flags);
            applied.push("place");

            for i in 0..4 {
                let (cw, ch) = client_size(me);
                let (cox, coy) = client_origin_screen(me);
                let (d_w, d_h, d_x, d_y) = (vw - cw, vh - ch, vx - cox, vy - coy);
                st.fit_iters = i + 1;
                if d_w.abs() <= TOL_PX
                    && d_h.abs() <= TOL_PX
                    && d_x.abs() <= TOL_PX
                    && d_y.abs() <= TOL_PX
                {
                    break;
                }
                let (rx, ry, rw, rh) = win_rect(me);
                let _ = SetWindowPos(
                    me,
                    HWND_BOTTOM,
                    rx + d_x,
                    ry + d_y,
                    rw + d_w,
                    rh + d_h,
                    flags,
                );
            }

            let (cw, ch) = client_size(me);
            if (cw - vw).abs() > TOL_PX || (ch - vh).abs() > TOL_PX {
                return Err(format!("客户区尺寸不符：client=({cw},{ch}) 期望=({vw},{vh})"));
            }

            st.hit_test = hit_test_all(me, HWND(dw.host as *mut _), vx, vy, vw, vh);
            let hits = st.hit_test.iter().filter(|(_, _, ok, _)| *ok).count();
            if hits < st.hit_test.len() {
                let detail: Vec<String> = st
                    .hit_test
                    .iter()
                    .map(|(px, py, ok, desc)| {
                        format!("({px},{py})->{}:{desc}", if *ok { "OK" } else { "桌面层" })
                    })
                    .collect();
                return Err(format!(
                    "命中自检未全通过（{hits}/{}）各点={}",
                    st.hit_test.len(),
                    detail.join(" ")
                ));
            }
            Ok(())
        }
    })();

    if let Err(e) = r {
        log(&format!("desktop: apply 失败 [{e}]，开始回滚"));
        rollback_steps(&st, &applied);
        return Err(e);
    }

    st.client = unsafe { client_size(me) };
    st.icons_suppressed = true;
    st.phase = Phase::Attached;
    st.generation = STATE
        .lock()
        .unwrap()
        .as_ref()
        .map(|s| s.generation + 1)
        .unwrap_or(1);
    let gen = st.generation;
    *STATE.lock().unwrap() = Some(st.clone());
    log(&format!(
        "desktop: attached gen={gen} host=0x{:X} defview=0x{:X} listview=0x{:X} client={:?} fit_iters={} hit={}/{} 覆盖=主屏工作区({vx},{vy},{vw},{vh}) 显示器数={}",
        st.host,
        st.defview,
        st.listview,
        st.client,
        st.fit_iters,
        st.hit_test.iter().filter(|(_, _, ok, _)| *ok).count(),
        st.hit_test.len(),
        monitor_count()
    ));
    // 钉底自检：若发现自己浮在普通窗口之上，立刻压回最底
    if !zorder_ok(&st) {
        log("desktop: z 序自检未通过（浮在普通窗口之上），重新压回最底");
        repin_bottom(&st);
        log(&format!(
            "desktop: 重新钉底后 z 序自检={}",
            if zorder_ok(&st) { "通过" } else { "仍未通过" }
        ));
    } else {
        log("desktop: z 序自检通过（在桌面之上、普通窗口之下）");
    }
    log(&format!("desktop: 输入诊断 {}", input_diag(hwnd)));
    log(&format!("desktop: z序诊断 {}", zorder_diag(hwnd)));
    Ok(st)
}

/// 逆序回滚 + 验证
fn rollback_steps(st: &AttachState, applied: &[&str]) {
    unsafe {
        let me = HWND(st.subject as *mut _);
        for name in applied.iter().rev() {
            match *name {
                "subclass" => remove_subclass(me),
                "suppress_icons" => restore_icons_now(st),
                "place" => {
                    let (x, y, w, h) = st.orig_rect;
                    let _ = SetWindowPos(
                        me,
                        HWND_BOTTOM,
                        x,
                        y,
                        w,
                        h,
                        windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                            0x0010 | 0x0040 | 0x0020, // 不含 NOZORDER
                        ),
                    );
                }
                _ => {}
            }
        }
        // 验证：图标层必须回到「可见」（宁可多显示，不可漏恢复）
        let dv_back = explicit_visible(st.defview);
        let lv_back = explicit_visible(st.listview);
        log(&format!(
            "desktop: rollback defview_visible={dv_back} listview_visible={lv_back} => {}",
            if dv_back && lv_back {
                "已还原"
            } else {
                "未完全还原"
            }
        ));
        if dv_back && lv_back {
            recovery::clear();
        } else {
            log("desktop: 回滚未完全验证通过 —— 保留 recovery.json，可运行 --restore-icons");
        }
    }
}

/* ================= Shell 回来后自动重新附着 ================= */

static REATTACH_RUNNING: AtomicBool = AtomicBool::new(false);
/// 「软恢复」是否已尝试过（避免反复抖动；心跳恢复后复位）
static NUDGE_TRIED: AtomicBool = AtomicBool::new(false);
/// 第二级恢复（重载页面）是否已尝试过（心跳恢复后复位）
static RELOAD_TRIED: AtomicBool = AtomicBool::new(false);
/// 最近一次电源恢复事件的时刻（0 = 无待探测的唤醒）
static RESUME_AT: AtomicU64 = AtomicU64::new(0);

/// Shell 失效后启动重试：等 Explorer 把 Progman/DefView 重建出来再自动附着。
/// 最多约 60 秒，超时则放弃并交给用户手动操作。
fn spawn_reattach_retry(app: tauri::AppHandle) {
    if REATTACH_RUNNING.swap(true, Ordering::AcqRel) {
        return; // 已有重试在跑
    }
    std::thread::Builder::new()
        .name("shell-reattach".into())
        .spawn(move || {
            for attempt in 1..=20u32 {
                std::thread::sleep(std::time::Duration::from_secs(3));
                let dw = find_desktop_windows();
                if dw.host == 0 || dw.defview == 0 {
                    continue;
                }
                log(&format!(
                    "reattach: 第 {attempt} 次尝试，Shell 已回来 host=0x{:X}",
                    dw.host
                ));
                let Some(w) = app.get_webview_window("main") else {
                    break;
                };
                match attach_to_desktop(w) {
                    Ok(_) => {
                        log("reattach: 重新附着成功");
                        use tauri::Emitter;
                        let _ = app.emit("embed-restored", "shell-back".to_string());
                        REATTACH_RUNNING.store(false, Ordering::Release);
                        return;
                    }
                    Err(e) => log(&format!("reattach: 第 {attempt} 次失败 {e}")),
                }
            }
            log("reattach: 超时放弃，等待用户手动嵌入");
            REATTACH_RUNNING.store(false, Ordering::Release);
        })
        .ok();
}

/* ================= 状态失效（Shell 失效 / 卡死） ================= */

/// 原子废弃当前嵌入状态：卸子类、恢复图标、清状态，并通知前端重新附着。
fn invalidate(app: &tauri::AppHandle, reason: &str) {
    let st = { STATE.lock().unwrap().take() };
    if let Some(st) = st {
        remove_subclass(HWND(st.subject as *mut _));
        restore_icons_now(&st);
        recovery::clear();
    }
    WINDOW_HIDDEN.store(false, Ordering::Relaxed);
    log(&format!("desktop: 状态已废弃（{reason}），已恢复系统桌面图标"));
    use tauri::Emitter;
    let _ = app.emit("embed-lost", reason.to_string());

    // ★ 前端已经死了（WebView2 进程被外部杀掉、或主线程永久阻塞）时，窗口还保持着
    //   「铺满整个工作区」的尺寸，却再也不处理任何鼠标消息 —— 它会吞掉桌面上的
    //   每一次点击，用户连图标都点不到。前端不可能自己恢复，只能在这里兜底：
    //   缩回普通窗口尺寸并收起，让桌面立刻可用（托盘 / Ctrl+Alt+D 可再唤出）。
    if reason == "embed-stuck" {
        if let Some(w) = app.get_webview_window("main") {
            let _ = w.set_size(tauri::LogicalSize::new(1180.0, 820.0));
            let _ = w.center();
            if hide_window_safely(app).is_ok() {
                log("desktop: 前端已死 → 窗口已缩回普通尺寸并隐藏（避免死窗口吞掉桌面点击）");
            }
        }
    }

    // Shell 只是临时没了（Explorer 重启）→ 等它回来自动重新附着
    if reason == "shell-lost" {
        spawn_reattach_retry(app.clone());
    }
}

/* ================= reconcile（Shell 生命周期） ================= */

fn post_reconcile(why: &'static str) {
    if let Some(tx) = RECONCILE_TX.get() {
        let _ = tx.send(why);
    }
}

/// `WM_POWERBROADCAST` 的 wParam 事件名。
///
/// 单独记这个是为了让日志能**自己解释时间上的大段空白**：
/// 出现「PBT_APMSUSPEND 系统即将睡眠」之后接一段几小时的空档，
/// 再接「PBT_APMRESUMEAUTOMATIC 系统自动唤醒」，那就是机器睡了，
/// 不是应用卡死 —— 两者在事后看现象一模一样，只有这个标记能区分。
fn power_event_name(wp: u32) -> &'static str {
    match wp {
        0x0000 => "PBT_APMQUERYSUSPEND 请求允许睡眠",
        0x0002 => "PBT_APMQUERYSUSPENDFAILED 睡眠请求被拒",
        0x0004 => "PBT_APMSUSPEND 系统即将睡眠",
        0x0007 => "PBT_APMRESUMESUSPEND 用户操作唤醒",
        0x000A => "PBT_APMPOWERSTATUSCHANGE 电源状态变化",
        0x0012 => "PBT_APMRESUMEAUTOMATIC 系统自动唤醒",
        _ => "PBT_APM* 其它电源事件",
    }
}

fn extend_grace() {
    if let Some(s) = STATE.lock().unwrap().as_mut() {
        s.grace_until = tick_ms() + GRACE_MS;
    }
}

/// 休眠/睡眠恢复：给足宽限期，并复位「软恢复已尝试」标志
fn extend_resume_grace() {
    if let Some(s) = STATE.lock().unwrap().as_mut() {
        s.grace_until = tick_ms() + RESUME_GRACE_MS;
    }
    NUDGE_TRIED.store(false, Ordering::Release);
    RELOAD_TRIED.store(false, Ordering::Release);
    // 记下唤醒时刻，交给看门狗做一次「快速探测」（见 RESUME_PROBE_MS）
    RESUME_AT.store(tick_ms(), Ordering::Relaxed);
    // 恢复瞬间前端通常还没来得及发心跳，先把计时重置，避免立刻被判「无心跳」
    HEARTBEAT.store(tick_ms(), Ordering::Relaxed);
}

/// 启动 reconcile 工作线程：所有 Shell 生命周期事件都在这里串行处理
fn spawn_reconcile_worker(app: tauri::AppHandle) {
    let (tx, rx) = mpsc::channel::<&'static str>();
    let _ = RECONCILE_TX.set(tx);
    std::thread::Builder::new()
        .name("shell-reconcile".into())
        .spawn(move || {
            while let Ok(mut why) = rx.recv() {
                // 合并短时间内的重复事件。
                //
                // DPI 变化要比其它事件多等一会儿：亮屏 / 换缩放比之后 WebView2 自己也在
                // 重排，这时候插手改窗口尺寸会两边互等、直接死锁 —— 日志里 10-21 13:23、
                // 10-21 16:36、10-22 15:28 三次卡死全部落在 dpi-changed 这一刻，
                // 且之后再也没有 refit 完成日志。等它先安顿好，我们只做一次收尾重排。
                let settle = if why == "dpi-changed" { 900 } else { 400 };
                std::thread::sleep(std::time::Duration::from_millis(settle));
                while let Ok(more) = rx.try_recv() {
                    // 后到的 dpi-changed 优先级最高：它才是真正会同时改尺寸+缩放的那个
                    if more == "dpi-changed" {
                        why = more;
                    }
                }
                reconcile(&app, why);
            }
        })
        .ok();
}

/// 处理 Shell 变化：重枚举 → 判断是否需要重挂
fn reconcile(app: &tauri::AppHandle, why: &str) {
    let _g = lock_op("reconcile");
    let Some(st) = current_state() else {
        return;
    };
    if st.phase != Phase::Attached {
        return;
    }
    let dw = find_desktop_windows();
    if dw.host == 0 || dw.defview == 0 {
        log(&format!("reconcile({why}): Shell 尚不可用，稍后重试"));
        return;
    }
    if dw.host == st.host && dw.defview == st.defview && dw.listview == st.listview {
        log(&format!("reconcile({why}): Shell 未变，仅重排"));
        // 显示/DPI 变化后给一段宽限期，避免前端还在重排就被判「无心跳」
        if why != "power" {
            extend_grace();
        }
        let _ = refit_inner(&st);
        // 睡眠恢复：顺手唤醒一次 WebView（常见假死），并刷新宽限期
        if why == "power" {
            nudge_webview(&st);
            extend_resume_grace();
            if let Some(w) = app.get_webview_window("main") {
                use tauri::Emitter;
                let _ = w.emit("system-resumed", ());
            }
        }
        return;
    }
    log(&format!(
        "reconcile({why}): Shell 已重建 host 0x{:X}→0x{:X}，重新附着",
        st.host, dw.host
    ));
    if let Some(s) = STATE.lock().unwrap().as_mut() {
        s.phase = Phase::Reconciling; // 明确进入重挂态，期间拒绝新的 attach
    }
    restore_icons_now(&st);
    remove_subclass(HWND(st.subject as *mut _));
    *STATE.lock().unwrap() = None;
    if let Some(w) = app.get_webview_window("main") {
        match attach_to_desktop(w) {
            Ok(_) => log("reconcile: 重新附着成功"),
            Err(e) => log(&format!("reconcile: 重新附着失败 {e}")),
        }
    }
}

/* ================= 图标抑制自检 ================= */

/// 重新抑制图标层（幂等）。返回是否真的做了动作。
///
/// 为什么需要它：**睡眠/亮屏/显示变化后 Explorer 会把 `SHELLDLL_DefView`
/// 重新显示出来**（这是「显示桌面图标」开关的底层实现），
/// 于是真实桌面图标会从我们窗口的透明背景里透出来 —— 用户看到的就是
/// 「磁贴还在，但下面又冒出原生图标」。
fn resuppress_if_needed(st: &AttachState) -> bool {
    if st.defview == 0 && st.listview == 0 {
        return false;
    }
    if !explicit_visible(st.defview) && !explicit_visible(st.listview) {
        return false; // 已经是隐藏的
    }
    suppress_icons(st, true);
    true
}

/// 唤醒 WebView：先做一次 1px 尺寸抖动逼 WebView2 重排/重绘，再重排回正确尺寸。
/// 睡眠恢复后 WebView2 常出现「窗口在但画面不更新」的假死。
fn nudge_webview(st: &AttachState) {
    unsafe {
        let h = HWND(st.subject as *mut _);
        let (x, y, w, hh) = win_rect(h);
        // NOACTIVATE | NOZORDER | ASYNCWINDOWPOS —— 不要干扰钉底，也不要同步等 UI 线程
        let flags =
            windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(0x0010 | 0x0004 | SWP_ASYNCWINDOWPOS);
        log("desktop: 抖动唤醒 begin");
        let _ = SetWindowPos(h, HWND_BOTTOM, x, y, w, hh + 1, flags);
        std::thread::sleep(std::time::Duration::from_millis(80));
        let _ = SetWindowPos(h, HWND_BOTTOM, x, y, w, hh, flags);
    }
    log("desktop: 已唤醒 WebView（尺寸抖动 + 重绘）");
}

/* ================= 钉底自检 ================= */

/// 把窗口重新压到 z 序最底（幂等）
fn repin_bottom(st: &AttachState) {
    unsafe {
        let _ = SetWindowPos(
            HWND(st.subject as *mut _),
            HWND_BOTTOM,
            0,
            0,
            0,
            0,
            windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
                0x0002 | 0x0001 | 0x0010 | SWP_ASYNCWINDOWPOS, // NOMOVE|NOSIZE|NOACTIVATE|异步
            ),
        );
    }
}

/// z 序自检：从我们往下走，**在任何可见的普通窗口之前**必须先遇到桌面层
/// （Progman / WorkerW）。否则说明我们浮在普通窗口之上了。
fn zorder_ok(st: &AttachState) -> bool {
    unsafe {
        let mut cur = HWND(st.subject as *mut _);
        let mut guard = 0;
        while guard < 128 {
            // ★ 往**下**走（GW_HWNDNEXT=2），直到遇到桌面层；反了会一路走到最顶层，
            //   必然先撞见可见的普通窗口 → 误判「浮在最上面」
            cur = GetWindow(cur, GET_WINDOW_CMD(2)).unwrap_or_default();
            if cur.0.is_null() {
                return true; // 到底了
            }
            let cls = class_of(cur);
            if cls.eq_ignore_ascii_case("Progman") || cls.eq_ignore_ascii_case("WorkerW") {
                return true; // 桌面层在下面，说明我们在最底
            }
            // 遇到可见的普通窗口 → 我们浮在它上面了
            let style = GetWindowLongPtrW(cur, GWL_STYLE);
            let visible = (style & (WS_VISIBLE.0 as isize)) != 0;
            if visible && !cls.eq_ignore_ascii_case("IME") {
                return false;
            }
            guard += 1;
        }
        true
    }
}

/* ================= 看门狗（常驻） ================= */

pub fn spawn_watchdog(app: tauri::AppHandle) {
    std::thread::Builder::new()
        .name("desktop-watchdog".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(WATCHDOG_TICK_MS));
            watchdog_tick(&app);
        })
        .ok();
}

/// 唤醒后的快速探测。
///
/// 电源恢复事件之后 `RESUME_PROBE_MS` 内前端必须重新发出心跳；没有就说明
/// WebView2 从挂起状态没爬起来 —— 直接重载页面，而不是干等那套
/// 「180s 宽限 + 90s 判定 + 90s 判定」的慢流程（日志实测每次唤醒都要等 4 分半）。
fn resume_probe(app: &tauri::AppHandle) {
    let at = RESUME_AT.load(Ordering::Relaxed);
    if at == 0 {
        return;
    }
    if tick_ms().saturating_sub(at) < RESUME_PROBE_MS {
        return; // 还在探测窗口内
    }
    RESUME_AT.store(0, Ordering::Relaxed); // 每次唤醒只探测一次
    let idle = tick_ms().saturating_sub(HEARTBEAT.load(Ordering::Relaxed));
    if idle < RESUME_PROBE_MS {
        log(&format!("watchdog: 唤醒后前端已在 {}s 内恢复（正常）", idle / 1000));
        return;
    }
    log(&format!(
        "watchdog: 唤醒后前端 {}s 仍未恢复 → 主动重载前端页面（不等 180s 宽限期）",
        idle / 1000
    ));
    reload_webview(app);
    // 给重载后的新页面一个干净的观察窗口
    HEARTBEAT.store(tick_ms(), Ordering::Relaxed);
}

fn watchdog_tick(app: &tauri::AppHandle) {
    // ★ 放在最前面：要在「是否嵌入」判定之前跑，
    //   因为睡眠唤醒后前端半死的情况在窗口模式同样会发生。
    resume_probe(app);

    let Some(st) = current_state() else {
        return;
    };
    if st.phase != Phase::Attached {
        return;
    }

    // 判据 ①：Shell 身份必须有效（硬信号）
    if !shell_alive(&st) {
        log("watchdog: Shell 身份校验失败（Explorer 可能已重启）");
        invalidate(app, "shell-lost");
        return;
    }

    // 周期性重新钉底：任何被系统/其它程序抬起的 z 序都压回去（幂等，代价极低）
    if !WINDOW_HIDDEN.load(Ordering::Relaxed) && !zorder_ok(&st) {
        log("watchdog: z 序被抬起，重新压回最底");
        repin_bottom(&st);
    }

    // ★ 周期性重新抑制图标层：休眠/亮屏/显示变化后 Explorer 会把它显示回来，
    //   不处理的话真实图标会从我们透明背景里透出来（用户可见的「退化」）
    if !WINDOW_HIDDEN.load(Ordering::Relaxed) && st.icons_suppressed {
        if resuppress_if_needed(&st) {
            log("watchdog: 图标层被重新显示，已重新抑制");
        }
    }

    // 判据 ②：前端心跳 —— 仅在「窗口可见」且「不在宽限期」时才作为依据。
    // 隐藏 / 最小化 / 刚休眠恢复时 WebView2 会被冻结或节流，不能据此误判。
    if WINDOW_HIDDEN.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        if IsIconic(HWND(st.subject as *mut _)).as_bool() {
            return;
        }
    }
    if tick_ms() < st.grace_until {
        return;
    }
    let last = HEARTBEAT.load(Ordering::Relaxed);
    if last == 0 || tick_ms().saturating_sub(last) <= STUCK_MS {
        return;
    }

    // ★ 分三级恢复：抖动唤醒 → 重载页面 → 降级退出嵌入。
    //   直接降级对用户是打断（桌面图标回来、整理视图消失），所以要多给机会。
    //   尤其是**睡眠唤醒后 WebView2 常处于半死状态**，抖动往往救不回来，
    //   此时重载页面比重载整个嵌入态有效得多（日志里 16:22 那次就是抖动只撑了 90 秒）。
    if !st.restored_for_hide && !NUDGE_TRIED.swap(true, Ordering::AcqRel) {
        log("watchdog: 前端长时间无心跳 → ① 抖动唤醒 WebView（不直接降级）");
        nudge_webview(&st);
        if let Some(s) = STATE.lock().unwrap().as_mut() {
            s.grace_until = tick_ms() + GRACE_MS;
        }
        HEARTBEAT.store(tick_ms(), Ordering::Relaxed); // 重置计时，再观察一轮
        return;
    }

    if !RELOAD_TRIED.swap(true, Ordering::AcqRel) {
        log("watchdog: ① 抖动无效 → ② 重载前端页面（前端会重新初始化并重新嵌入）");
        reload_webview(app);
        if let Some(s) = STATE.lock().unwrap().as_mut() {
            s.grace_until = tick_ms() + GRACE_MS;
        }
        HEARTBEAT.store(tick_ms(), Ordering::Relaxed);
        return;
    }

    log(&format!(
        "watchdog: 前端 {}s 无心跳且抖动/重载均无效（窗口可见、非宽限期）→ ③ 恢复桌面并退出嵌入",
        STUCK_MS / 1000
    ));
    NUDGE_TRIED.store(false, Ordering::Release);
    RELOAD_TRIED.store(false, Ordering::Release);
    // 退出嵌入后前端本身还是死的（页面不会自己复活），这里补一次重载，
    // 至少让用户在窗口模式下还能继续用，点「嵌入桌面」也能重来一遍。
    reload_webview(app);
    invalidate(app, "embed-stuck");
}

/// 请求重载前端页面。
///
/// 走的是非阻塞的消息投递（`send_user_message` 在非主线程只入队不等待），
/// 所以即使主线程正卡着，也不会把看门狗线程一起拖住。
fn reload_webview(app: &tauri::AppHandle) {
    match app.get_webview_window("main") {
        Some(w) => match w.reload() {
            Ok(_) => log("desktop: 已请求重载前端页面"),
            Err(e) => log(&format!("desktop: 请求重载前端页面失败 {e}")),
        },
        None => log("desktop: 请求重载失败 —— 找不到主窗口"),
    }
}

/* ================= 隐藏 / 显示（安全包装） ================= */

/// **嵌入态隐藏窗口前，必须先无条件恢复系统桌面图标**。
/// 否则用户会得到一个「没有图标、也没有整理器」的空桌面。
pub fn hide_window_safely(app: &tauri::AppHandle) -> Result<(), String> {
    let _g = lock_op("hide_window");
    {
        let mut guard = STATE.lock().unwrap();
        if let Some(st) = guard.as_mut() {
            if st.phase == Phase::Attached && st.icons_suppressed {
                restore_icons_now(st);
                st.restored_for_hide = true;
                st.icons_suppressed = false;
                log("desktop: 隐藏窗口前已无条件恢复系统桌面图标");
            }
        }
    }
    WINDOW_HIDDEN.store(true, Ordering::Relaxed);
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.hide();
    }
    Ok(())
}

pub fn show_window_safely(app: &tauri::AppHandle) {
    let _g = lock_op("show_window");
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
    WINDOW_HIDDEN.store(false, Ordering::Relaxed);
    // 窗口隐藏期间 WebView2 会被系统冻结，心跳本就该停。
    // 这里把计时清零，避免刚显示就被误判成「前端无响应」。
    crate::diag::reset_frontend_ping();
    let mut guard = STATE.lock().unwrap();
    if let Some(st) = guard.as_mut() {
        if st.phase == Phase::Attached && st.restored_for_hide {
            suppress_icons(st, true);
            st.restored_for_hide = false;
            st.icons_suppressed = true;
            st.grace_until = tick_ms() + GRACE_MS;
            log("desktop: 显示窗口后重新抑制系统桌面图标");
        }
    }
}

pub fn is_window_hidden() -> bool {
    WINDOW_HIDDEN.load(Ordering::Relaxed)
}

/* ================= 对外命令 ================= */

#[derive(serde::Serialize)]
pub struct AttachResult {
    pub attached: bool,
    pub host: String,
    pub icons_hidden: bool,
    pub hit_test: Vec<(i32, i32, bool, String)>,
    pub client: (i32, i32),
    pub fit_iters: u32,
    pub generation: u64,
    pub note: String,
}

#[tauri::command]
pub fn attach_to_desktop(window: tauri::WebviewWindow) -> Result<AttachResult, String> {
    if std::env::var("DO_DPI_GATE").is_ok() {
        return Err("DPI 探针模式：主窗口嵌入已禁用".into());
    }
    let _g = lock_op("attach_to_desktop");
    if let Some(s) = current_state() {
        if s.phase == Phase::Attached {
            return Ok(AttachResult {
                attached: true,
                host: format!("0x{:X}", s.host),
                icons_hidden: s.icons_suppressed,
                hit_test: s.hit_test,
                client: s.client,
                fit_iters: s.fit_iters,
                generation: s.generation,
                note: "已经处于嵌入状态".into(),
            });
        }
    }
    let hwnd = window.hwnd().map_err(|e| e.to_string())?;
    // 顺手刷新诊断心跳用的句柄（窗口重建后仍然正确）
    crate::diag::set_main_hwnd(hwnd.0 as isize);
    let st = apply_attach(hwnd.0 as isize)?;
    let _ = window.show();
    let _ = window.set_focus();
    WINDOW_HIDDEN.store(false, Ordering::Relaxed);
    HEARTBEAT.store(tick_ms(), Ordering::Relaxed);
    Ok(AttachResult {
        attached: true,
        host: format!("0x{:X}", st.host),
        icons_hidden: true,
        hit_test: st.hit_test.clone(),
        client: st.client,
        fit_iters: st.fit_iters,
        generation: st.generation,
        note: "已嵌入桌面（原桌面图标已隐藏，命中自检通过）".into(),
    })
}

#[tauri::command]
pub fn detach_from_desktop(window: tauri::WebviewWindow) -> Result<(), String> {
    let _g = lock_op("detach_from_desktop");
    let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
    match current_state() {
        Some(st) => {
            let all = ["place", "suppress_icons", "subclass"];
            rollback_steps(&st, &all);
        }
        None => {
            let dw = find_desktop_windows();
            show_window_explicit(dw.defview, true);
            show_window_explicit(dw.listview, true);
            recovery::clear();
        }
    }
    remove_subclass(HWND(hwnd as *mut _));
    *STATE.lock().unwrap() = None;
    WINDOW_HIDDEN.store(false, Ordering::Relaxed);
    log("desktop: detached");
    Ok(())
}

#[derive(serde::Serialize)]
pub struct RefitResult {
    pub changed: bool,
    pub client: (i32, i32),
    pub expected: (i32, i32),
    pub hit_test: Vec<(i32, i32, bool, String)>,
}

/// 幂等重排：已经正确就直接返回 changed=false（防 resize→refit→resize 死循环）
fn refit_inner(st: &AttachState) -> Result<RefitResult, String> {
    let me = HWND(st.subject as *mut _);
    // ★ 重排时顺手把图标层重新抑制回去（休眠/显示变化后它可能被 Explorer 显示回来了）
    if resuppress_if_needed(st) {
        log("desktop: refit 时发现图标层被显示，已重新抑制");
    }
    let (vx, vy, vw, vh) = primary_work_area();
    unsafe {
        let (cw, ch) = client_size(me);
        let (cox, coy) = client_origin_screen(me);
        let good = (cw - vw).abs() <= TOL_PX
            && (ch - vh).abs() <= TOL_PX
            && (cox - vx).abs() <= TOL_PX
            && (coy - vy).abs() <= TOL_PX;
        if good {
            return Ok(RefitResult {
                changed: false,
                client: (cw, ch),
                expected: (vw, vh),
                hit_test: st.hit_test.clone(),
            });
        }
        // 0x0010 NOACTIVATE | 0x0040 SHOWWINDOW | 0x0020 FRAMECHANGED
        // （不含 NOZORDER，确保 HWND_BOTTOM 生效）+ ASYNCWINDOWPOS：跨线程不等 UI 线程
        let flags = windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS(
            0x0010 | 0x0040 | 0x0020 | SWP_ASYNCWINDOWPOS,
        );
        // 异步投递后尺寸不会立刻生效，所以不能像原来那样「读一次、不对就再发一次」，
        // 否则会连发多次改尺寸（DPI 敏感期正是这样把 WebView2 顶死的）。
        // 改成：投一次 → 等它落地 → 仍不对才补投一次，全程最多 2 次。
        let t_refit = tick_ms();
        let mut posted = 0u32;
        for _round in 0..2 {
            let (cw, ch) = client_size(me);
            let (cox, coy) = client_origin_screen(me);
            let (d_x, d_y, d_w, d_h) = (vx - cox, vy - coy, vw - cw, vh - ch);
            let ok = d_w.abs() <= TOL_PX
                && d_h.abs() <= TOL_PX
                && d_x.abs() <= TOL_PX
                && d_y.abs() <= TOL_PX;
            if ok {
                break;
            }
            let (rx, ry, rw, rh) = win_rect(me);
            let _ = SetWindowPos(
                me,
                HWND_BOTTOM,
                rx + d_x,
                ry + d_y,
                rw + d_w,
                rh + d_h,
                flags,
            );
            posted += 1;
            // 等这次投递落地（最多 240ms）；落地了就没必要再补投
            let mut landed = false;
            for _ in 0..6 {
                std::thread::sleep(std::time::Duration::from_millis(40));
                let (cw, ch) = client_size(me);
                let (cox, coy) = client_origin_screen(me);
                if (vw - cw).abs() <= TOL_PX
                    && (vh - ch).abs() <= TOL_PX
                    && (vx - cox).abs() <= TOL_PX
                    && (vy - coy).abs() <= TOL_PX
                {
                    landed = true;
                    break;
                }
            }
            if landed {
                break;
            }
        }
        let cost = tick_ms().saturating_sub(t_refit);
        if cost >= 500 || posted > 1 {
            log(&format!(
                "desktop: refit 落地 {cost}ms posted={posted}（尺寸/DPI 正在变化）"
            ));
        }
        let ht = hit_test_all(me, HWND(st.host as *mut _), vx, vy, vw, vh);
        let (cw, ch) = client_size(me);
        if let Some(s) = STATE.lock().unwrap().as_mut() {
            s.hit_test = ht.clone();
            s.client = (cw, ch);
        }
        log(&format!(
            "desktop: refit changed=true client=({cw},{ch}) hit={}/{}",
            ht.iter().filter(|(_, _, o, _)| *o).count(),
            ht.len()
        ));
        Ok(RefitResult {
            changed: true,
            client: (cw, ch),
            expected: (vw, vh),
            hit_test: ht,
        })
    }
}

#[tauri::command]
pub fn refit_desktop(window: tauri::WebviewWindow) -> Result<RefitResult, String> {
    let _g = lock_op("refit_desktop");
    let _ = window;
    let Some(st) = current_state() else {
        return Err("当前未嵌入，无需重排".into());
    };
    refit_inner(&st)
}

/// 看门狗查询（保留给前端展示）
#[tauri::command]
pub fn desktop_watchdog() -> Result<bool, String> {
    let Some(st) = current_state() else {
        return Ok(false);
    };
    Ok(st.phase == Phase::Attached && shell_alive(&st))
}

/// 前端心跳（单调时钟）
#[tauri::command]
pub fn desktop_heartbeat() {
    HEARTBEAT.store(tick_ms(), Ordering::Relaxed);
    // 前端活着就把恢复阶梯复位，下次卡死重新从第一级开始
    NUDGE_TRIED.store(false, Ordering::Release);
    RELOAD_TRIED.store(false, Ordering::Release);
}

/// 显示 / 隐藏原桌面图标
#[tauri::command]
pub fn set_desktop_icons_visible(visible: bool) -> Result<bool, String> {
    let dw = find_desktop_windows();
    let lv = current_state().map(|s| s.listview).unwrap_or(dw.listview);
    if lv == 0 {
        return Ok(false);
    }
    show_window_explicit(lv, visible);
    Ok(true)
}

#[tauri::command]
pub fn desktop_work_area(window: tauri::WebviewWindow) -> Result<(i32, i32, i32, i32), String> {
    let hwnd = window.hwnd().map_err(|e| e.to_string())?;
    crate::diag::set_main_hwnd(hwnd.0 as isize);
    Ok(work_area(hwnd.0 as isize))
}

/// 主显示器工作区（前端布局用）
#[tauri::command]
pub fn desktop_virtual_bounds() -> (i32, i32, i32, i32) {
    primary_work_area()
}

/// 虚拟桌面范围（诊断用）
#[tauri::command]
pub fn desktop_all_monitors_bounds() -> (i32, i32, i32, i32) {
    virtual_bounds()
}

#[tauri::command]
pub fn open_windows_settings(page: String) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let uri: Vec<u16> = format!("ms-settings:{page}\0").encode_utf16().collect();
    unsafe {
        let r = ShellExecuteW(
            HWND::default(),
            w!("open"),
            PCWSTR(uri.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if r.0 as isize <= 32 {
            return Err(format!("打开设置失败（code {}）", r.0 as isize));
        }
    }
    Ok(())
}

#[tauri::command]
pub fn refresh_desktop() -> Result<(), String> {
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
    unsafe {
        SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
    }
    Ok(())
}

/* ================= 诊断 ================= */

pub fn input_diag(hwnd: isize) -> String {
    if hwnd == 0 {
        return "hwnd=0".into();
    }
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, GetLayeredWindowAttributes, LWA_ALPHA, LWA_COLORKEY,
        };
        let h = HWND(hwnd as *mut _);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
        let decoded = [
            (0x0000_0001u32, "DLGMODALFRAME"),
            (0x0000_0008, "TOPMOST"),
            (0x0000_0080, "TOOLWINDOW"),
            (0x0000_0200, "CLIENTEDGE"),
            (0x0000_2000, "TRANSPARENT"),
            (0x0008_0000, "LAYERED"),
            (0x0800_0000, "NOACTIVATE"),
            (0x0004_0000, "APPWINDOW"),
        ]
        .iter()
        .filter(|(b, _)| ex & b != 0)
        .map(|(_, n)| *n)
        .collect::<Vec<_>>()
        .join("|");

        let mut layered = String::from("n/a");
        if ex & 0x0008_0000 != 0 {
            let mut key = windows::Win32::Foundation::COLORREF(0);
            let mut alpha = 0u8;
            let mut fl =
                windows::Win32::UI::WindowsAndMessaging::LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if GetLayeredWindowAttributes(h, Some(&mut key), Some(&mut alpha), Some(&mut fl)).is_ok()
            {
                let mut how = Vec::new();
                if fl.0 & LWA_ALPHA.0 != 0 {
                    how.push(format!("LWA_ALPHA(alpha={alpha})"));
                }
                if fl.0 & LWA_COLORKEY.0 != 0 {
                    how.push(format!("LWA_COLORKEY(key=0x{:06X})", key.0));
                }
                layered = how.join("+");
            } else {
                layered = "读取失败".into();
            }
        }
        let fg = GetForegroundWindow();
        let focus = GetWindow(h, GET_WINDOW_CMD(6)).unwrap_or_default();
        format!(
            "ex=0x{ex:X}({decoded}) layered={layered} 前台={}[pid{}] 本窗口焦点={}",
            class_of(fg),
            pid_of(fg),
            if focus == h { "是" } else { "否" }
        )
    }
}

pub fn zorder_diag(hwnd: isize) -> String {
    if hwnd == 0 {
        return "hwnd=0".into();
    }
    unsafe {
        let h = HWND(hwnd as *mut _);
        // GW_HWNDNEXT(2) = z 序更靠**下**；GW_HWNDPREV(3) = z 序更靠**上**
        let below = GetWindow(h, GET_WINDOW_CMD(2)).unwrap_or_default();
        let above = GetWindow(h, GET_WINDOW_CMD(3)).unwrap_or_default();
        let name = |x: HWND| -> String {
            if x.0.is_null() {
                "(无)".into()
            } else {
                format!("{}[pid{}]", class_of(x), pid_of(x))
            }
        };
        format!("下方={} 上方={}", name(below), name(above))
    }
}

/* ================= 回收站 ================= */

#[derive(serde::Serialize)]
pub struct RecycleBinInfo {
    pub name: String,
    /// 供图标提取用的 shell 路径
    pub shell_path: String,
}

/// 回收站入口信息。
///
/// ★ 这里**刻意不查项目数**：`SHQueryRecycleBinW` 实测会**长时间卡死**
/// （即使显式限定 `C://`，传 NULL 更是会枚举所有驱动器/网络盘），
/// 60 秒都不返回。为了一个数字让 UI 卡住不值得，所以只提供入口。
#[tauri::command]
pub fn recycle_bin_info() -> RecycleBinInfo {
    RecycleBinInfo {
        name: "回收站".into(),
        // 回收站的 shell 命名空间 CLSID
        shell_path: "::{645FF040-5081-101B-9F08-00AA002F954E}".into(),
    }
}

/// 打开回收站
#[tauri::command]
pub fn open_recycle_bin() -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    unsafe {
        let r = ShellExecuteW(
            HWND::default(),
            w!("open"),
            w!("shell:RecycleBinFolder"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if r.0 as isize <= 32 {
            return Err(format!("打开回收站失败（code {}）", r.0 as isize));
        }
    }
    Ok(())
}

/// 桌面图标层诊断（只读）：图标层可见性 + 实际图标项数
///
/// `LVM_GETITEMCOUNT` 可以跨进程查询（不需要共享内存），
/// 用来判断「桌面图标是不是真的没了」还是「只是被隐藏了」。
pub fn desktop_icons_string() -> String {
    use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
    const LVM_GETITEMCOUNT: u32 = 0x1004;
    let dw = find_desktop_windows();
    if dw.listview == 0 {
        return "未找到桌面图标层（SysListView32）—— 可能是 Explorer 尚未就绪".into();
    }
    let count = unsafe {
        SendMessageW(HWND(dw.listview as *mut _), LVM_GETITEMCOUNT, WPARAM(0), LPARAM(0)).0
    };
    format!(
        "图标层 listview=0x{:X} 项数={count} defview_visible={} listview_visible={} 宿主=0x{:X}",
        dw.listview,
        explicit_visible(dw.defview),
        explicit_visible(dw.listview),
        dw.host,
    )
}

/// 显示器布局诊断（只读）：主屏工作区 / 虚拟桌面 / 显示器数量
pub fn monitors_string() -> String {
    let (px, py, pw, ph) = primary_work_area();
    let (vx, vy, vw, vh) = virtual_bounds();
    format!(
        "显示器数={} 主屏工作区=({px},{py},{pw},{ph}) 虚拟桌面=({vx},{vy},{vw},{vh}) 布局基准=主屏工作区",
        monitor_count()
    )
}

/// Shell 探测：确认 Progman / WorkerW / 任务栏等是否真的存在
pub fn shell_probe() -> String {
    let mut parts: Vec<String> = Vec::new();
    for cls in [
        "Progman",
        "WorkerW",
        "SHELLDLL_DefView",
        "SysListView32",
        "Shell_TrayWnd",
    ] {
        let name = windows::core::HSTRING::from(cls);
        let h = unsafe { FindWindowW(&name, PCWSTR::null()) }.unwrap_or_default();
        let mut pid = 0u32;
        if !h.0.is_null() {
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        }
        parts.push(format!("{cls}=0x{:X}(pid{pid})", h.0 as isize));
    }
    // 当前进程所在窗口站 / 桌面（判断是否与交互桌面同一空间）
    parts.join(" ")
}

/// `--desktop-state`：打印当前桌面窗口状态
pub fn desktop_state_string() -> String {
    let dw = find_desktop_windows();
    let m = recovery::read();
    let st = current_state();
    format!(
        "host=0x{:X} defview=0x{:X}(explicit_visible={}) listview=0x{:X}(explicit_visible={}) recovery_pending={} explorer_pid={} phase={:?} gen={} icons_suppressed={} window_hidden={}",
        dw.host,
        dw.defview,
        explicit_visible(dw.defview),
        dw.listview,
        explicit_visible(dw.listview),
        m.as_ref().map(|x| x.pending).unwrap_or(false),
        m.as_ref().map(|x| x.explorer_pid).unwrap_or(0),
        st.as_ref().map(|s| s.phase).unwrap_or(Phase::Detached),
        st.as_ref().map(|s| s.generation).unwrap_or(0),
        st.as_ref().map(|s| s.icons_suppressed).unwrap_or(false),
        is_window_hidden(),
    )
}

/* ================= 退出兜底 ================= */

pub fn restore_icons_on_exit() {
    if let Some(st) = current_state() {
        remove_subclass(HWND(st.subject as *mut _));
        restore_icons_now(&st);
        log("desktop: icons restored on exit");
    }
    recovery::clear();
}

/// `--restore-icons`：独立、幂等、不依赖 GUI
pub fn force_restore_icons() -> bool {
    let dw = find_desktop_windows();
    if dw.defview == 0 && dw.listview == 0 {
        return false;
    }
    show_window_explicit(dw.defview, true);
    show_window_explicit(dw.listview, true);
    recovery::clear();
    explicit_visible(dw.listview) || explicit_visible(dw.defview)
}

/* ================= 启动初始化 ================= */

/// 注册 Shell 生命周期消息 + 启动 reconcile 工作线程与看门狗。
/// 由 lib.rs 在 setup 中调用。
pub fn init_shell_lifecycle(app: tauri::AppHandle) {
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        if msg != 0 {
            let _ = TASKBAR_CREATED.set(msg);
            log(&format!("desktop: 已注册 TaskbarCreated={msg}"));
        } else {
            log("desktop: TaskbarCreated 注册失败");
        }
    }
    spawn_reconcile_worker(app.clone());
    spawn_watchdog(app);
}
