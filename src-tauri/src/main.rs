// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // 无界面自检模式：`desktop-organizer.exe --selftest`
    // 用于在没有 GUI 交互的情况下核对扫描/图标/lnk/壁纸等核心逻辑。
    if std::env::args().any(|a| a == "--selftest") {
        desktop_organizer_lib::run_selftest();
        return;
    }
    // 诊断：用 Shell 关联打开一个路径（验证「打开」链路）
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--open") {
        if let Some(p) = args.get(i + 1) {
            match desktop_organizer_lib::open_path(p.clone()) {
                Ok(_) => println!("open ok: {p}"),
                Err(e) => println!("open FAILED: {e}"),
            }
        } else {
            println!("用法：--open <路径>");
        }
        return;
    }
    // 让正在运行的实例优雅退出（走应用自身的退出路径，会恢复桌面图标）
    if std::env::args().any(|a| a == "--quit") {
        match desktop_organizer_lib::request_quit() {
            Some(r) => println!("quit: {r}"),
            None => println!("quit: 没有运行中的实例（或 IPC 不通）"),
        }
        return;
    }
    // 直接显示/隐藏系统桌面图标（排障用：比如图标卡在隐藏状态）
    if let Some(i) = args.iter().position(|a| a == "--set-icons") {
        match args.get(i + 1).map(|s| s.as_str()) {
            Some("on") => {
                let ok = desktop_organizer_lib::set_desktop_icons_visible(true);
                println!("set-icons on: {}", if ok { "ok" } else { "failed" });
            }
            Some("off") => {
                let ok = desktop_organizer_lib::set_desktop_icons_visible(false);
                println!("set-icons off: {}", if ok { "ok" } else { "failed" });
            }
            _ => println!("用法：--set-icons <on|off>"),
        }
        return;
    }
    // 诊断：桌面图标层
    if std::env::args().any(|a| a == "--desktop-icons") {
        println!("{}", desktop_organizer_lib::desktop_icons_string());
        return;
    }
    // 诊断：显示器布局
    if std::env::args().any(|a| a == "--monitors") {
        println!("{}", desktop_organizer_lib::monitors_string());
        return;
    }
    // 诊断：探测 Shell 窗口
    if std::env::args().any(|a| a == "--shell-probe") {
        println!("{}", desktop_organizer_lib::shell_probe());
        return;
    }
    // 诊断：打印桌面窗口状态
    if std::env::args().any(|a| a == "--desktop-state") {
        println!("{}", desktop_organizer_lib::desktop_state_string());
        return;
    }
    // 排障：打印各日志文件尾部（`--logs [行数]`，默认 60 行）。
    // 「无响应」之后第一时间跑这个，比翻资源管理器快。
    if let Some(i) = std::env::args().position(|a| a == "--logs") {
        let n = std::env::args()
            .nth(i + 1)
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(60);
        println!("{}", desktop_organizer_lib::dump_logs(n));
        return;
    }
    // 安全兜底：恢复被隐藏的原桌面图标（进程被强杀后使用）
    // 若整理器仍在运行（尤其仍在嵌入态），先请求它 detach 并等待结果；
    // 拿不到结果就明确报错，**不直接改桌面视图后假装恢复完成**。
    if std::env::args().any(|a| a == "--restore-icons") {
        if desktop_organizer_lib::is_instance_running() {
            if !desktop_organizer_lib::ask_running_instance_detach(5000) {
                eprintln!("错误：整理器仍在运行，且未能确认它已退出嵌入。");
                eprintln!("      请先从托盘退出整理器，再重新执行 --restore-icons。");
                std::process::exit(4);
            }
            println!("已请求运行中的实例退出嵌入。");
        }
        let ok = desktop_organizer_lib::restore_desktop_icons();
        println!("restore desktop icons: {}", if ok { "ok" } else { "failed" });
        std::process::exit(if ok { 0 } else { 1 });
    }
    // P0-0：DPI 可行性验证门（一次性探针进程，不改动主窗口嵌入逻辑）
    if std::env::args().any(|a| a == "--dpi-gate") {
        let code = desktop_organizer_lib::run_dpi_gate();
        std::process::exit(code);
    }
    // 导出真实数据 + 真实图标，供生成设计预览页
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--dump-preview") {
        let out = args.get(i + 1).cloned().unwrap_or_else(|| "preview-data.json".into());
        match desktop_organizer_lib::dump_preview_json(&out) {
            Ok(_) => println!("preview data written: {out}"),
            Err(e) => println!("preview data FAILED: {e}"),
        }
        return;
    }
    // 真实桌面同步（无界面入口）：与设置面板的「① 预览 / ② 执行 / ③ 撤销」走同一套后端逻辑。
    // 结果写 logs\sync-cli.json（release 是 windows 子系统，没有控制台可打印）。
    //   --sync-status | --sync-preview | --sync-apply [--yes] | --sync-undo
    //   可选 --with-shortcuts / --with-folders 覆盖设置里的两个开关
    if let Some(mode) = ["--sync-status", "--sync-preview", "--sync-apply", "--sync-undo", "--sync-realign"]
        .iter()
        .find(|m| args.iter().any(|a| a == *m))
    {
        let ws = if args.iter().any(|a| a == "--with-shortcuts") {
            Some(true)
        } else {
            None
        };
        let wf = if args.iter().any(|a| a == "--with-folders") {
            Some(true)
        } else {
            None
        };
        let yes = args.iter().any(|a| a == "--yes");
        let code = match *mode {
            "--sync-status" => desktop_organizer_lib::sync_cli_status(),
            "--sync-preview" => desktop_organizer_lib::sync_cli_preview(ws, wf),
            "--sync-apply" => desktop_organizer_lib::sync_cli_apply(ws, wf, yes),
            "--sync-realign" => desktop_organizer_lib::sync_cli_realign(),
            _ => desktop_organizer_lib::sync_cli_undo(),
        };
        std::process::exit(code);
    }
    desktop_organizer_lib::run()
}

