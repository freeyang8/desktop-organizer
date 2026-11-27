// 桌面管理大师 · 后端
//
//   - 桌面扫描（用户桌面 + 公共桌面）/ 分类规则引擎
//   - Shell 缩略图与图标三级降级 + 磁盘缓存
//   - .lnk 目标与图标来源解析
//   - 壁纸亮度只读采样（绝不写入）
//   - 设置与手动归类持久化（原子写，落 %LOCALAPPDATA%）
//   - 托盘 + 全局热键唤出
//
// 硬约束：不修改系统壁纸、不写脏注册表、不移动/删除真实文件（重命名需二次确认）。

mod actions;
mod classify;
mod desktop;
mod diag;
mod dpi_gate;
mod fsops;
mod icon;
mod lnk;
mod persistence;
mod recovery;
mod scan;
mod single_instance;
mod sync;
mod wallpaper;
mod window;

use serde::Serialize;
use tauri::{Emitter, Manager};

#[derive(Serialize)]
pub struct EnvInfo {
    pub os: String,
    pub arch: String,
    pub cpu_threads: usize,
    pub mem_total_mb: u64,
    pub app_version: String,
    pub is_windows: bool,
}

#[tauri::command]
fn env_info() -> EnvInfo {
    EnvInfo {
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_threads: std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0),
        mem_total_mb: platform_mem_total_mb(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        is_windows: cfg!(windows),
    }
}

#[cfg(windows)]
fn platform_mem_total_mb() -> u64 {
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut ms = MEMORYSTATUSEX {
        dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    unsafe {
        if GlobalMemoryStatusEx(&mut ms).is_ok() {
            ms.ullTotalPhys / 1024 / 1024
        } else {
            0
        }
    }
}

#[cfg(not(windows))]
fn platform_mem_total_mb() -> u64 {
    0
}

/* ---------------- 窗口唤出 ---------------- */

/// 切换显示/隐藏。
/// **嵌入态隐藏前必须先恢复系统桌面图标**（否则用户会得到空桌面），
/// 所以这里一律走 `desktop::hide_window_safely` / `show_window_safely`。
fn toggle_window(app: &tauri::AppHandle) {
    if desktop::is_window_hidden() {
        desktop::show_window_safely(app);
    } else {
        let _ = desktop::hide_window_safely(app);
    }
}

#[tauri::command]
fn hide_window(app: tauri::AppHandle) {
    let _ = desktop::hide_window_safely(&app);
}

#[tauri::command]
fn show_window(app: tauri::AppHandle) {
    desktop::show_window_safely(&app);
}

/// 供 `--restore-icons` 使用
pub fn restore_desktop_icons() -> bool {
    desktop::force_restore_icons()
}

/// P0-0：DPI 可行性验证门（一次性探针进程）
pub fn run_dpi_gate() -> i32 {
    dpi_gate::run_dpi_gate()
}

/// 是否已有实例在运行（供 `--restore-icons` 判断）
pub fn is_instance_running() -> bool {
    single_instance::is_running()
}

/// 请求运行中的实例先退出嵌入（供 `--restore-icons`）
pub fn ask_running_instance_detach(ms: u64) -> bool {
    single_instance::ask_detach(ms)
}

/// 用 Shell 关联打开路径（供 `--open` 验证）
pub fn open_path(p: String) -> Result<(), String> {
    fsops::open_path_sync(&p)
}

/// 直接显示/隐藏系统桌面图标（供 `--set-icons` 排障）
pub fn set_desktop_icons_visible(visible: bool) -> bool {
    desktop::set_desktop_icons_visible(visible).unwrap_or(false)
}

/// 请求运行中的实例优雅退出（供 `--quit`）
pub fn request_quit() -> Option<String> {
    crate::single_instance::send_command("quit")
}

/// 桌面图标层诊断（供 `--desktop-icons` 排障）
pub fn desktop_icons_string() -> String {
    desktop::desktop_icons_string()
}

/// 显示器布局（供 `--monitors` 排障）
pub fn monitors_string() -> String {
    desktop::monitors_string()
}

/// Shell 探测（供 `--shell-probe` 排障）
pub fn shell_probe() -> String {
    desktop::shell_probe()
}

/// 桌面窗口状态（供 `--desktop-state` 排障）
pub fn desktop_state_string() -> String {
    desktop::desktop_state_string()
}

/// 打印各日志文件尾部（供 `--logs [n]` 排障）
pub fn dump_logs(n: usize) -> String {
    diag::dump_recent(n)
}

/// 真实桌面同步的无界面入口（供 `--sync-*` 使用）。
/// 与设置面板按钮共用 sync.rs 里的同一套实现，不存在「两套逻辑」。
pub fn sync_cli_status() -> i32 {
    sync::cli_status()
}
pub fn sync_cli_preview(with_shortcuts: Option<bool>, with_folders: Option<bool>) -> i32 {
    sync::cli_preview(with_shortcuts, with_folders)
}
pub fn sync_cli_apply(
    with_shortcuts: Option<bool>,
    with_folders: Option<bool>,
    confirmed: bool,
) -> i32 {
    sync::cli_apply(with_shortcuts, with_folders, confirmed)
}
pub fn sync_cli_undo() -> i32 {
    sync::cli_undo()
}
pub fn sync_cli_realign() -> i32 {
    sync::cli_realign()
}

/// 导出「真实数据 + 真实图标」的预览 JSON，用于生成设计预览页
pub fn dump_preview_json(out: &str) -> Result<(), String> {
    // 这条是独立入口，不走 run()，必须自己把自定义分类灌进分类器
    persistence::init_categories();
    let r = scan::scan_desktop();
    let cats = classify::list_categories();

    let mut items = Vec::new();
    for it in &r.items {
        let icon = icon::extract_cached(&it.path, 64)
            .map(|p| format!("data:image/png;base64,{}", p.png_base64))
            .unwrap_or_default();
        items.push(serde_json::json!({
            "name": it.name,
            "path": it.path,
            "is_dir": it.is_dir,
            "ext": it.ext,
            "size": it.size,
            "modified_ms": it.modified_ms,
            "source_root": it.source_root,
            "category": it.category,
            "category_name": it.category_name,
            "category_color": it.category_color,
            "icon": icon,
        }));
    }

    let doc = serde_json::json!({
        "stats": r.stats,
        "roots": r.roots,
        "filter_names": r.filter_names,
        "categories": cats,
        "items": items,
        "data_dir": persistence::app_paths().data_dir,
    });

    std::fs::write(out, serde_json::to_vec(&doc).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    Ok(())
}

/* ---------------- 自检 ---------------- */

pub fn run_selftest() {
    println!("===== 桌面管理大师 · 自检 =====");
    println!(
        "os={} arch={} cpu_threads={} mem_total_mb={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(0),
        platform_mem_total_mb()
    );

    let paths = persistence::app_paths();
    println!("\n[应用数据目录] {}", paths.data_dir);

    let r = scan::scan_desktop();
    println!("\n[桌面扫描]");
    for root in &r.roots {
        println!("  {} -> {} (原始 {})", root.tag, root.path, root.raw);
    }
    println!(
        "  原始 {} / 过滤 {} / 可展示 {} / 文件夹 {} / 文件 {} / .lnk {}",
        r.stats.raw, r.stats.filtered, r.stats.shown, r.stats.folders, r.stats.files, r.stats.lnk
    );

    println!("\n[图标提取 · 三级降级 + 缓存]");
    let (mut thumb, mut icon_only, mut none, mut cached) = (0, 0, 0, 0);
    for it in &r.items {
        match icon::extract_cached(&it.path, 64) {
            Some(p) => {
                if p.cached {
                    cached += 1;
                }
                if p.source == "thumbnail" {
                    thumb += 1;
                } else {
                    icon_only += 1;
                }
            }
            None => none += 1,
        }
    }
    println!(
        "  缩略图 {} / 系统图标 {} / 失败 {} / 命中缓存 {} （共 {}）",
        thumb,
        icon_only,
        none,
        cached,
        r.items.len()
    );

    println!("\n[壁纸只读采样]");
    let w = wallpaper::wallpaper_info_with_timeout();
    println!(
        "  brightness={:?} tone={} source={} err={:?}",
        w.brightness, w.tone, w.source, w.error
    );

    println!("\n[桌面图标层]");
    println!("  {}", desktop::desktop_icons_string());

    println!("\n[回收站]");
    let rb = desktop::recycle_bin_info();
    println!("  入口 {} → {}", rb.name, rb.shell_path);

    println!("\n[状态]");
    let st = persistence::load_state();
    println!(
        "  theme={} hotkey={} 手动归类 {} 条",
        st.settings.theme,
        st.settings.hotkey,
        st.overrides.len()
    );
    println!("===== 自检结束 =====");
}

/* ---------------- 启动 ---------------- */

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // 持久化诊断：写会话标记、检查上次是否异常终止、装硬崩溃兜底
    diag::session_start();

    // 启动期日志 + panic 兜底（release 下 panic=abort 且无控制台，只能落文件）
    persistence::log_app("run: enter");
    std::panic::set_hook(Box::new(|info| {
        // 带上线程名与位置：能直接看出是主线程还是某个 worker 炸的
        persistence::log_err(&format!(
            "PANIC thread={:?} location={:?} :: {info}",
            std::thread::current().name(),
            info.location()
        ));
        // panic 前尽力恢复桌面图标
        desktop::restore_icons_on_exit();
    }));

    // 常驻心跳：进程整体卡死或被强杀时心跳会停，最后一行即「卡死现场」
    diag::spawn_heartbeat();

    // 先把自定义分类灌进分类器（扫描前必须就绪）
    persistence::init_categories();

    // 单实例：已有实例在运行 → 请求它切换显示，然后本实例退出
    if !single_instance::try_acquire() {
        persistence::log_app("run: 已有实例在运行，请求切换显示后退出");
        let _ = single_instance::send_command("toggle");
        // 这里是**正常**退出，必须写结束标记，否则会被下次启动误判成「异常终止」
        diag::session_end("second-instance");
        return;
    }

    // 启动自愈：上次异常退出若残留了「桌面被隐藏」，**先恢复 Explorer 桌面**再继续
    match recovery::recover_on_startup() {
        recovery::Outcome::Recovered => persistence::log_app("run: 已恢复上次残留的桌面状态"),
        recovery::Outcome::Failed(e) => persistence::log_warn(&format!(
            "run: 恢复失败，请运行「桌面管理大师.exe --restore-icons」：{e}"
        )),
        recovery::Outcome::NothingToDo => {}
    }

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_global_shortcut::Builder::new().build())
        .invoke_handler(tauri::generate_handler![
            env_info,
            hide_window,
            show_window,
            scan::scan_desktop,
            classify::list_categories,
            icon::get_icon,
            icon::prewarm_icons,
            lnk::lnk_info,
            wallpaper::wallpaper_info,
            window::window_diag,
            window::set_click_through,
            window::set_always_on_top,
            window::clickthrough_stress,
            persistence::app_paths,
            persistence::load_state,
            persistence::save_category,
            persistence::delete_category,
            persistence::save_settings,
            persistence::set_override,
            persistence::set_overrides,
            persistence::drop_override,
            persistence::clear_icon_cache,
            persistence::icon_cache_stats,
            persistence::log_frontend,
            persistence::log_frontend_batch,
            persistence::diag_ping,
            actions::rename_file,
            actions::set_autostart,
            actions::autostart_enabled,
            desktop::attach_to_desktop,
            desktop::detach_from_desktop,
            desktop::desktop_work_area,
            desktop::set_desktop_icons_visible,
            desktop::open_windows_settings,
            desktop::refresh_desktop,
            desktop::refit_desktop,
            desktop::desktop_watchdog,
            desktop::desktop_virtual_bounds,
            desktop::desktop_all_monitors_bounds,
            desktop::recycle_bin_info,
            desktop::open_recycle_bin,
            desktop::desktop_heartbeat,
            fsops::fs_move,
            fsops::fs_copy,
            fsops::fs_delete,
            fsops::fs_new_folder,
            fsops::fs_new_text_file,
            fsops::fs_properties,
            fsops::fs_open_with,
            fsops::fs_open_path,
            fsops::fs_reveal_path,
            fsops::clipboard_set_files,
            fsops::clipboard_get_files,
            sync::sync_status,
            sync::sync_preview,
            sync::sync_apply,
            sync::sync_undo,
            sync::sync_realign,
        ])
        .setup(|app| {
            // ★ 主窗口在这里手动创建，不用 Tauri 的自动创建（config 里 create:false）。
            //
            // 原因：Tauri 为了让 `onDragDropEvent`（OS 级拖放回调）生效，会给窗口
            // 注册一个 OLE 拖放目标，并把 WebView2 的 `AllowExternalDrop` 置为 false。
            // 这个开关在 MS 文档里的语义是「不接受任何拖放，**包括 webview 内部发起的**」，
            // 于是页面里的 dragstart / dragover / drop 全部哑火 —— 表现就是
            // 「拖不动、放不进文件夹」。官方文档也写明：Windows 上必须禁用这个回调
            // 才能使用前端 HTML5 拖拽。
            //
            // 而 `tauri.conf.json` 里的 `dragDropEnabled: false` 在 Tauri 2.12 里
            // **不生效**：该字段只被序列化进配置，主 crate 运行时零引用
            // （`WindowConfig::drag_drop_enabled` 没有任何读取点），窗口照样被注册成
            // 拖放目标 —— 实测 `GetPropW(hwnd, "OleDropTargetInterface")` 仍然有值。
            //
            // 要干净地关掉得同时掐两处：
            //   · `disable_drag_drop_handler()` —— webview 层，阻止 wry 调
            //     `SetAllowExternalDrop(false)`
            //   · `drag_and_drop(false)`        —— 窗口层，tao 默认会自己注册一个
            //     OLE 拖放目标，只关 webview 那个照样会被它吃掉
            //
            // 代价：外部文件不再经本应用中转，直接穿透到下面的真实桌面由 Explorer 处理。
            if let Some(cfg) = app.config().app.windows.iter().find(|w| w.label == "main") {
                match tauri::WebviewWindowBuilder::from_config(app.handle(), cfg).and_then(|b| {
                    b
                        // webview 层：不接管拖放，也就不会把 WebView2 的
                        // AllowExternalDrop 置 false（那会连页面内拖拽一起废掉）
                        .disable_drag_drop_handler()
                        // 窗口层：tao 的 IDropTarget 默认是开的，会另外注册一个
                        // OLE 拖放目标把事件吃掉，必须一起关
                        .drag_and_drop(false)
                        .build()
                }) {
                    Ok(_) => persistence::log_app("setup: 主窗口已创建（Tauri 拖放接管已关闭）"),
                    Err(e) => persistence::log_err(&format!("setup: 主窗口创建失败 {e}")),
                }
            } else {
                persistence::log_err("setup: 配置里找不到 label=main 的窗口");
            }

            // 缓存主窗口句柄，供诊断心跳用裸 Win32 读窗口可见性/最小化状态。
            //
            // 这里**不能**直接调 `w.hwnd()`：`setup` 跑在事件循环启动之前，
            // 而 hwnd() 要走主线程消息回执，会当场死锁。用 run_on_main_thread
            // 排到事件循环起来之后再取。
            let h = app.handle().clone();
            if let Err(e) = app.run_on_main_thread(move || {
                if let Some(w) = h.get_webview_window("main") {
                    match w.hwnd() {
                        Ok(hwnd) => diag::set_main_hwnd(hwnd.0 as isize),
                        Err(e) => persistence::log_warn(&format!("setup: 取主窗口句柄失败 {e}")),
                    }
                }
            }) {
                persistence::log_warn(&format!("setup: 排期取窗口句柄失败 {e}"));
            }
            persistence::log_app("setup: enter");
            persistence::log_app(&format!("setup: is_dev = {}", tauri::is_dev()));

            // ★ 自启自愈：exe 改名 / 换目录后注册表那条会指向不存在的文件，
            //   开机时被系统静默跳过，用户完全看不出原因。每次启动校验一次。
            if let Some(msg) = actions::heal_autostart() {
                persistence::log_app(&msg);
            } else {
                persistence::log_app(&format!(
                    "setup: autostart 生效={}",
                    actions::autostart_enabled()
                ));
            }

            setup_tray(app.handle())?;
            persistence::log_app("setup: tray ok");
            setup_hotkey(app.handle());
            persistence::log_app("setup: hotkey ok");

            // IPC 服务端：让第二实例能请求本实例做事
            let h = app.handle().clone();
            single_instance::start_server(move |cmd| match cmd {
                "toggle" => {
                    toggle_window(&h);
                    "ok".into()
                }
                "detach" => {
                    if let Some(w) = h.get_webview_window("main") {
                        match desktop::detach_from_desktop(w) {
                            Ok(_) => "ok".into(),
                            Err(e) => format!("err {e}"),
                        }
                    } else {
                        "err 无主窗口".into()
                    }
                }
                "status" => format!("attached={}", desktop::is_attached()),
                "quit" => {
                    diag::session_end("ipc-quit");
                    desktop::restore_icons_on_exit();
                    h.exit(0);
                    "ok".into()
                }
                _ => "unknown".into(),
            });
            persistence::log_app("setup: ipc server started");

            // Shell 生命周期（TaskbarCreated / 显示变化 / DPI / 电源）+ 常驻看门狗
            desktop::init_shell_lifecycle(app.handle().clone());
            persistence::log_app("setup: shell lifecycle ok");

            // 可选功能：真实桌面自动同步。默认关闭，开关关闭时该线程每 5s 只做一次空检查。
            sync::spawn_watcher(app.handle().clone());
            persistence::log_app("setup: sync watcher ok");

            // 诊断用：由后端直接触发一次嵌入（不依赖前端，便于稳定复现）
            if std::env::var("DO_AUTO_ATTACH").is_ok() {
                let h2 = app.handle().clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_secs(4));
                    if let Some(w) = h2.get_webview_window("main") {
                        match desktop::attach_to_desktop(w) {
                            Ok(r) => persistence::log_app(&format!(
                                "setup: DO_AUTO_ATTACH ok hit={}/{}",
                                r.hit_test.iter().filter(|p| p.2).count(),
                                r.hit_test.len()
                            )),
                            Err(e) => persistence::log_app(&format!("setup: DO_AUTO_ATTACH 失败 {e}")),
                        }
                    }
                    // 输入探针：把光标移到若干点（只移动不点击），看鼠标消息是否到达本窗口
                    if std::env::var("DO_INPUT_PROBE").is_ok() {
                        if let Some(w) = h2.get_webview_window("main") {
                            if let Ok(hwnd) = w.hwnd() {
                                desktop::start_input_probe(hwnd.0 as isize);
                                std::thread::sleep(std::time::Duration::from_millis(500));
                                desktop::cursor_probe(&[
                                    (200, 300),
                                    (400, 300),
                                    (960, 516),
                                    (200, 150),
                                    (120, 180),
                                ]);
                                persistence::log_app(&format!(
                                    "input-probe: 光标探测后 {}",
                                    desktop::input_probe_report()
                                ));
                                desktop::stop_input_probe();
                            }
                        }
                    }
                });
            }
            Ok(())
        })
        .run(tauri::generate_context!());

    if let Err(e) = result {
        persistence::log_err(&format!("run: FAILED {e}"));
    }
    diag::session_end("run-exit");
    // 兜底：无论如何退出都要把原桌面图标恢复回来
    desktop::restore_icons_on_exit();
}

fn setup_tray(app: &tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let toggle = MenuItem::with_id(app, "toggle", "显示 / 隐藏", true, None::<&str>)?;
    let embed = MenuItem::with_id(app, "embed", "嵌入桌面 / 窗口模式", true, None::<&str>)?;
    let rescan = MenuItem::with_id(app, "rescan", "重新扫描", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "设置", true, None::<&str>)?;
    // 排障入口：无响应时先看日志，别急着杀进程
    let logs = MenuItem::with_id(app, "logs", "查看日志", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&toggle, &embed, &rescan, &settings, &logs, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("桌面管理大师")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, ev| match ev.id().as_ref() {
            "toggle" => toggle_window(app),
            "embed" => {
                if let Some(w) = app.get_webview_window("main") {
                    if desktop::is_attached() {
                        let _ = desktop::detach_from_desktop(w);
                    } else {
                        let _ = desktop::attach_to_desktop(w);
                    }
                }
            }
            "rescan" => {
                let _ = app.emit("do-rescan", ());
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            "settings" => {
                let _ = app.emit("open-settings", ());
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.show();
                    let _ = w.set_focus();
                }
            }
            "logs" => {
                // 用系统资源管理器打开日志目录，方便直接把文件发给排查方
                let dir = persistence::data_dir().join("logs");
                let _ = std::fs::create_dir_all(&dir);
                let _ = fsops::open_path_sync(&dir.to_string_lossy());
            }
            "quit" => {
                // ★ 必须先恢复桌面：`app.exit(0)` 内部走 process::exit，
                //   **不会**回到 run() 之后的兜底代码，否则会留下隐藏的桌面图标
                diag::session_end("tray-quit");
                desktop::restore_icons_on_exit();
                app.exit(0);
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_window(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }
    builder.build(app)?;
    Ok(())
}

fn setup_hotkey(app: &tauri::AppHandle) {
    use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
    let sc = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyD);
    let _ = app
        .global_shortcut()
        .on_shortcut(sc, move |app, _s, event| {
            if event.state() == ShortcutState::Pressed {
                toggle_window(app);
            }
        });
}
