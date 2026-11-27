//! 持久化诊断日志 —— 为「偶发无响应 / 静默退出」留下可回溯的证据。
//!
//! 为什么要单独一个模块：原来的日志只有 `[毫秒时间戳] 消息`，事后查不出三件事——
//! **什么时候卡的、卡在哪一层（Rust 还是 WebView）、进程是怎么没的**。这里逐条补齐。
//!
//! 设计要点
//!   1. 每条日志带 **本地时间（含毫秒）+ 级别 + 线程 id/名**：能把日志和用户说的
//!      「几点几分卡了」对上，也能区分是哪个线程卡住。
//!   2. 按大小轮转（`app.log` → `app.log.1` → …），不会无限膨胀。
//!   3. 独立心跳线程周期性落 `heartbeat.log`。进程若整体卡死或被强杀，心跳会**停止**，
//!      最后一行心跳就精确记录了「卡死时刻 + 当时状态（内存/是否嵌入/前端空闲多久）」。
//!   4. 会话开始 / 结束标记。下次启动若发现上次会话没有结束标记，说明是**异常终止**，
//!      直接把「最后一条活动」打印出来，不用再去猜。
//!   5. 前端通过 `diag_ping` 定期上报自身状态（当前在跑哪条 IPC、有多少在途调用、
//!      主线程卡了多久）。主线程一卡，ping 就停 —— 最后一条 ping 即「卡死现场」。
//!   6. 顶层异常过滤器兜住访问违例这类**绕过 Rust panic 机制**的硬崩溃。
//!
//! 全部写在 `%LOCALAPPDATA%\DesktopOrganizer\logs\`，**绝不落到桌面**。

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Mutex;

/// 单个日志文件的轮转阈值
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// 保留的历史文件个数
const KEEP_ROTATED: u32 = 3;
/// 心跳落盘周期
const HEARTBEAT_MS: u64 = 10_000;
/// 前端空闲多久就点名告警（秒）。低于此值不判定，避免误报。
const FRONT_STUCK_WARN_S: i64 = 45;

pub const LV_INFO: char = 'I';
pub const LV_WARN: char = 'W';
pub const LV_ERR: char = 'E';
/// 预留：Rust 侧目前没有低噪的 debug 输出，前端用得到（见 `src/diag.ts`）
#[allow(dead_code)]
pub const LV_DEBUG: char = 'D';

/// 前端最近一次探活（单调 ms）
static FRONTEND_PING: AtomicU64 = AtomicU64::new(0);
/// 前端是否**曾经**上报过。区分「WebView 从没起来」与「起来了又卡住」。
static FRONT_EVER_PINGED: AtomicBool = AtomicBool::new(false);
/// 前端上报的自身状态（原样落盘，不做解析）
static FRONT_STATE: Mutex<String> = Mutex::new(String::new());
/// 心跳线程是否已启动（防重复）
static HEARTBEAT_ON: AtomicBool = AtomicBool::new(false);
/// 主窗口句柄（由主线程写入，心跳线程只读）
static MAIN_HWND: AtomicIsize = AtomicIsize::new(0);

/// 由**主线程**调用，缓存主窗口句柄。
///
/// ⚠️ 心跳线程**绝不能**调 Tauri 的窗口 API（`is_visible()` / `is_minimized()` / `is_focused()`）：
/// 它们内部是 `window_getter!` → `rx.recv()`，把消息投给主线程事件循环后**无限期阻塞等待回执**。
/// 主线程一旦卡住（WebView 冻结、Shell/COM 调用阻塞），心跳线程就会跟着一起卡死 ——
/// 而那恰恰是最需要心跳留下记录的时刻。改用裸 Win32 读窗口状态，不依赖主线程。
pub fn set_main_hwnd(h: isize) {
    MAIN_HWND.store(h, Ordering::Release);
}

/// `(是否可见, 是否最小化, 是否前台)` —— 全部走裸 Win32，不做任何跨线程等待
fn window_flags() -> (bool, bool, bool) {
    let h = MAIN_HWND.load(Ordering::Acquire);
    if h == 0 {
        return (false, false, false);
    }
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetForegroundWindow, IsIconic, IsWindow, IsWindowVisible,
        };
        let hwnd = HWND(h as *mut _);
        // 句柄可能已失效（窗口重建），先确认有效再读状态
        if !IsWindow(hwnd).as_bool() {
            return (false, false, false);
        }
        (
            IsWindowVisible(hwnd).as_bool(),
            IsIconic(hwnd).as_bool(),
            GetForegroundWindow() == hwnd,
        )
    }
    #[cfg(not(windows))]
    {
        (false, false, false)
    }
}

/* ================= 时间 / 线程 ================= */

/// 单调毫秒，不受系统时间调整与休眠影响
pub fn tick_ms() -> u64 {
    #[cfg(windows)]
    unsafe {
        windows::Win32::System::SystemInformation::GetTickCount64()
    }
    #[cfg(not(windows))]
    {
        use std::time::{SystemTime, UNIX_EPOCH};
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// 本地时间 `2026-10-16 09:19:25.123`。
/// 刻意用本地时间而不是 UTC/毫秒数：用户回忆「大概九点二十卡了」时能直接对上。
fn stamp() -> String {
    #[cfg(windows)]
    {
        let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
        )
    }
    #[cfg(not(windows))]
    {
        String::from("0000-00-00 00:00:00.000")
    }
}

/// `tid 线程名`。主线程通常没有名字，显示为 main。
fn thread_tag() -> String {
    #[cfg(windows)]
    let tid = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
    #[cfg(not(windows))]
    let tid = 0u32;
    let name = std::thread::current()
        .name()
        .map(|s| s.to_string())
        .unwrap_or_else(|| "main".to_string());
    format!("{tid} {name}")
}

/* ================= 写入 / 轮转 ================= */

fn logs_dir() -> PathBuf {
    crate::persistence::data_dir().join("logs")
}

fn rotated_path(path: &Path, n: u32) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(format!(".{n}"));
    PathBuf::from(s)
}

/// 超过阈值就把 `app.log` 顶成 `app.log.1`，旧文件依次后移，最多留 KEEP_ROTATED 个。
fn rotate_if_needed(path: &Path) {
    let Ok(meta) = std::fs::metadata(path) else {
        return;
    };
    if meta.len() < MAX_LOG_BYTES {
        return;
    }
    for i in (1..KEEP_ROTATED).rev() {
        let _ = std::fs::rename(rotated_path(path, i), rotated_path(path, i + 1));
    }
    let _ = std::fs::rename(path, rotated_path(path, 1));
}

/// 所有日志的唯一写入口。
///
/// 每次调用重新打开文件（O_APPEND）而不是常驻句柄：进程被强杀时数据也已交给系统，
/// 且天然避免多线程共享句柄带来的加锁与死锁风险。
pub fn write_line(file: &str, level: char, msg: &str) {
    let dir = logs_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let path = dir.join(file);
    rotate_if_needed(&path);
    let line = format!("{} [{}] [{}] {}\n", stamp(), level, thread_tag(), msg);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = f.write_all(line.as_bytes());
        // 显式 flush：万一进程紧接着被强杀，也尽量把这条送出去
        let _ = f.flush();
    }
}

pub fn info(msg: &str) {
    write_line("app.log", LV_INFO, msg);
}
pub fn warn(msg: &str) {
    write_line("app.log", LV_WARN, msg);
}
pub fn error(msg: &str) {
    write_line("app.log", LV_ERR, msg);
}

/* ================= 会话标记 + 异常终止检测 ================= */

fn read_tail(path: &Path, max_bytes: u64) -> String {
    let Ok(mut f) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    let start = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = f.read_to_end(&mut buf);
    // 从中间截断可能切坏 UTF-8，用 lossy 兜住
    String::from_utf8_lossy(&buf).to_string()
}

/// 上次会话有没有留下 SESSION-END？没有就是异常终止，返回它最后一条活动用于报错。
fn previous_session_crash() -> Option<String> {
    let tail = read_tail(&logs_dir().join("app.log"), 256 * 1024);
    let lines: Vec<&str> = tail.lines().collect();
    let start = lines.iter().rposition(|l| l.contains("SESSION-START"))?;
    let ended = lines
        .iter()
        .rposition(|l| l.contains("SESSION-END"))
        .map(|e| e > start)
        .unwrap_or(false);
    if ended {
        return None;
    }
    // 取该会话最后一条「有内容」的日志
    Some(
        lines[start..]
            .iter()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(|s| (*s).to_string())
            .unwrap_or_default(),
    )
}

/// 启动时调用一次。会顺带检查上次会话是否异常终止。
pub fn session_start() {
    let pid = std::process::id();
    if let Some(last) = previous_session_crash() {
        warn(&format!(
            "上次会话疑似【异常终止】（未写入 SESSION-END，可能是强杀/硬崩溃/断电）。最后一条活动：{last}"
        ));
    }
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    info(&format!(
        "===== SESSION-START pid={pid} ver={} exe={exe} args=[{}] =====",
        env!("CARGO_PKG_VERSION"),
        args.join(" ")
    ));
    install_crash_handler();
}

/// 退出时调用一次。**必须在 `process::exit` 之前**显式调用，
/// 因为 release 下 `panic=abort` 且 Tauri 退出走 `process::exit`，不会跑析构。
pub fn session_end(reason: &str) {
    info(&format!(
        "===== SESSION-END pid={} reason={reason} =====",
        std::process::id()
    ));
}

/* ================= 顶层异常过滤（硬崩溃兜底） ================= */

/// 访问违例 / 栈溢出这类 SEH 异常**不会**触发 Rust 的 panic hook，
/// 之前日志里「进程凭空消失」就是这种情况。这里兜住并把异常码落盘。
#[cfg(windows)]
fn install_crash_handler() {
    use windows::Win32::System::Diagnostics::Debug::{
        SetUnhandledExceptionFilter, EXCEPTION_POINTERS,
    };

    unsafe extern "system" fn handler(info: *const EXCEPTION_POINTERS) -> i32 {
        let (code, addr) = if info.is_null() {
            (0i32, 0usize)
        } else {
            let rec = unsafe { (*info).ExceptionRecord };
            if rec.is_null() {
                (0i32, 0usize)
            } else {
                let r = unsafe { *rec };
                (r.ExceptionCode.0, r.ExceptionAddress as usize)
            }
        };
        // 这里能安全分配：顶层过滤器跑在故障线程上，栈通常仍然可用
        write_line(
            "crash.log",
            LV_ERR,
            &format!(
                "未处理异常 exception_code=0x{:08X} address=0x{:X} pid={} —— 进程即将终止",
                code as u32,
                addr,
                std::process::id()
            ),
        );
        // 0 = EXCEPTION_CONTINUE_SEARCH，交回系统走正常崩溃流程（保留 WER 记录）
        0
    }

    unsafe {
        SetUnhandledExceptionFilter(Some(handler));
    }
}

#[cfg(not(windows))]
fn install_crash_handler() {}

/* ================= 进程内存 ================= */

/// 当前进程工作集（MB）。内存异常增长是「越用越卡」的常见原因，值得进日志。
#[cfg(windows)]
fn mem_mb() -> u64 {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut c = PROCESS_MEMORY_COUNTERS {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            ..Default::default()
        };
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb).is_ok() {
            return c.WorkingSetSize as u64 / 1024 / 1024;
        }
    }
    0
}

#[cfg(not(windows))]
fn mem_mb() -> u64 {
    0
}

/* ================= 前端探活 ================= */

/// 前端每次 `diag_ping` 都会刷新这里
pub fn note_frontend_ping() {
    FRONT_EVER_PINGED.store(true, Ordering::Relaxed);
    FRONTEND_PING.store(tick_ms(), Ordering::Relaxed);
}

/// 窗口刚显示时调用：清掉计时，避免把「隐藏期间 WebView 被冻结」误报成前端无响应。
///
/// 注意**不**置 `FRONT_EVER_PINGED` —— 那一位的含义是「前端真的活着过」，
/// 靠窗口显示来推断会把「WebView 从未起来」这个关键信号抹掉。
pub fn reset_frontend_ping() {
    FRONTEND_PING.store(tick_ms(), Ordering::Relaxed);
}

/// 前端空闲了多久（秒）。从未上报过返回 -1。
pub fn frontend_idle_secs() -> i64 {
    let last = FRONTEND_PING.load(Ordering::Relaxed);
    if last == 0 {
        return -1;
    }
    (tick_ms().saturating_sub(last) / 1000) as i64
}

/// 前端上报的自身状态（当前 IPC、在途调用数、主线程卡顿等），原样存着
pub fn set_frontend_state(s: String) {
    if let Ok(mut g) = FRONT_STATE.lock() {
        *g = s;
    }
}

fn frontend_state() -> String {
    FRONT_STATE
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

/* ================= 心跳线程 ================= */

/// 常驻心跳：**它本身就是「进程还活着」的证据**。
///
/// 排查时的读法：
///   * 心跳停在某时刻 → 整个进程（含 Rust）卡死或被强杀，最后一行即现场。
///   * 心跳继续但 `front_idle` 一直涨 → Rust 活着、**前端/WebView 卡住**，
///     此时看 `last=` 就知道最后在跑哪条 IPC。
pub fn spawn_heartbeat() {
    if HEARTBEAT_ON.swap(true, Ordering::AcqRel) {
        return;
    }
    let start = tick_ms();
    let mut tick: u64 = 0;
    let mut reported_never_alive = false;
    std::thread::Builder::new()
        .name("diag-heartbeat".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(HEARTBEAT_MS));
            tick += 1;
            let now = tick_ms();
            let up = now.saturating_sub(start) / 1000;
            let idle = frontend_idle_secs();
            let hidden = crate::desktop::is_window_hidden();
            let (vis, min, foc) = window_flags();
            let fs = frontend_state();
            write_line(
                "heartbeat.log",
                'H',
                &format!(
                    "up={up}s mem={}MB thr={} attached={} hidden={} vis={} min={} foc={} front_idle={}s {}",
                    mem_mb(),
                    thread_count(),
                    crate::desktop::is_attached() as u8,
                    hidden as u8,
                    vis as u8,
                    min as u8,
                    foc as u8,
                    idle,
                    fs
                ),
            );

            // 窗口可见且没最小化，WebView 才应该活着。以下判定都以此为前提。
            let webview_should_run = vis && !min && !hidden;

            // 判据 ①：前端**从来没有**上报过 —— 说明 WebView 压根没跑起来
            // （加载失败 / 渲染进程起不来），与「跑着跑着卡住」是两回事。
            if webview_should_run
                && !reported_never_alive
                && !FRONT_EVER_PINGED.load(Ordering::Relaxed)
                && up >= 30
            {
                reported_never_alive = true;
                warn(&format!(
                    "启动 {up}s 前端从未上报过心跳（窗口可见、Rust 侧正常）—— WebView 可能未成功加载或渲染进程未启动"
                ));
            }

            // 判据 ②：之前有心跳，现在长时间没有 —— 前端卡死或被冻结。
            if webview_should_run && idle >= FRONT_STUCK_WARN_S && tick % 3 == 0 {
                warn(&format!(
                    "前端已 {idle}s 无响应（窗口可见、Rust 侧正常）—— 大概率是 WebView 主线程被阻塞。最近状态：{fs}"
                ));
            }
        })
        .ok();
}

#[cfg(windows)]
fn thread_count() -> u32 {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, TH32CS_SNAPTHREAD, THREADENTRY32,
    };
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) else {
            return 0;
        };
        let mut te = THREADENTRY32 {
            dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let pid = std::process::id();
        let mut n = 0u32;
        if Thread32First(snap, &mut te).is_ok() {
            loop {
                if te.th32OwnerProcessID == pid {
                    n += 1;
                }
                if Thread32Next(snap, &mut te).is_err() {
                    break;
                }
            }
        }
        let _ = windows::Win32::Foundation::CloseHandle(snap);
        n
    }
}

#[cfg(not(windows))]
fn thread_count() -> u32 {
    0
}

/* ================= 日志读取（排障入口） ================= */

/// 列出日志目录下所有文件及其大小
pub fn list_logs() -> Vec<(String, u64)> {
    let dir = logs_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, u64)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            if !m.is_file() {
                return None;
            }
            Some((e.file_name().to_string_lossy().to_string(), m.len()))
        })
        .collect();
    out.sort();
    out
}

/// 取某个日志文件的最后 n 行
pub fn tail_lines(file: &str, n: usize) -> String {
    let text = read_tail(&logs_dir().join(file), 512 * 1024);
    let lines: Vec<&str> = text.lines().collect();
    let from = lines.len().saturating_sub(n);
    lines[from..].join("\n")
}

/// 供 `--logs` 使用：把每个日志的尾部打成一段可读文本
pub fn dump_recent(n: usize) -> String {
    let dir = logs_dir();
    let mut out = String::new();
    out.push_str(&format!("日志目录：{}\n", dir.to_string_lossy()));
    let files = list_logs();
    if files.is_empty() {
        out.push_str("（暂无日志文件）\n");
        return out;
    }
    for (name, size) in files {
        out.push_str(&format!(
            "\n---------- {name}  ({:.1} KB) 最后 {n} 行 ----------\n",
            size as f64 / 1024.0
        ));
        out.push_str(&tail_lines(&name, n));
        out.push('\n');
    }
    out
}

