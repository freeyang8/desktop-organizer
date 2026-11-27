// 文件操作：让整理器具备「桌面」的完整能力
//
// 安全设计（对应方案 §5.5 的物理操作前置条件）：
//   - 删除一律走**回收站**（SHFileOperationW + FOF_ALLOWUNDO），不做永久删除
//   - 每个操作逐项执行并记录 **源路径 / 目标路径 / 结果 / 失败原因** 到 logs\fileops.log
//   - 目标重名默认**禁止覆盖**（FOF_RENAMEONCOLLISION 自动改名，不覆盖原文件）
//   - 所有 Shell 调用在专用 STA 线程执行，避免阻塞 UI 线程

use serde::Serialize;
use std::sync::mpsc::channel;

#[derive(Serialize)]
pub struct FailedOp {
    pub path: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct OpReport {
    pub op: String,
    pub ok: Vec<String>,
    pub failed: Vec<FailedOp>,
}

impl OpReport {
    fn new(op: &str) -> Self {
        OpReport {
            op: op.to_string(),
            ok: Vec::new(),
            failed: Vec::new(),
        }
    }
    fn finish(self, dest: Option<&str>) -> Self {
        for p in &self.ok {
            crate::persistence::log_op(&format!(
                "{} OK  src={} dst={}",
                self.op,
                p,
                dest.unwrap_or("-")
            ));
        }
        for f in &self.failed {
            crate::persistence::log_op(&format!(
                "{} FAIL src={} dst={} reason={}",
                self.op,
                f.path,
                dest.unwrap_or("-"),
                f.reason
            ));
        }
        self
    }
}

/// 在专用 STA 线程上执行一段 Shell 操作
fn on_shell_thread<F, T>(f: F) -> Result<T, String>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let (tx, rx) = channel();
    std::thread::Builder::new()
        .name("shell-op".into())
        .spawn(move || {
            #[cfg(windows)]
            let _com = {
                use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
                use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
                let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
                // RPC_E_CHANGED_MODE = 本线程已是其它套间，可用但不能由我们释放
                Some(hr.is_ok() && hr != RPC_E_CHANGED_MODE)
            };
            let _ = tx.send(f());
            #[cfg(windows)]
            if _com == Some(true) {
                unsafe { windows::Win32::System::Com::CoUninitialize() };
            }
        })
        .map_err(|e| e.to_string())?;
    rx.recv().map_err(|e| e.to_string())
}

/* ---------------- SHFileOperation ---------------- */

#[cfg(windows)]
fn sh_op(wfunc: u32, from: &[String], to: Option<&str>, extra_flags: u16) -> Result<(), String> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{BOOL, HWND};
    use windows::Win32::UI::Shell::{SHFileOperationW, SHFILEOPSTRUCTW};

    let mut from_buf: Vec<u16> = Vec::new();
    for p in from {
        from_buf.extend(p.encode_utf16());
        from_buf.push(0);
    }
    from_buf.push(0);

    let to_buf: Option<Vec<u16>> = to.map(|t| {
        let mut v: Vec<u16> = t.encode_utf16().collect();
        v.push(0);
        v.push(0);
        v
    });

    // FOF_SILENT(4) | FOF_NOCONFIRMATION(16) | FOF_NOERRORUI(1024) | FOF_NOCONFIRMMKDIR(512) + 传入项
    let mut flags: u16 = 0x0004 | 0x0010 | 0x0400 | 0x0200 | extra_flags;
    if wfunc == 3 {
        // 删除：允许撤销（进回收站）
        flags |= 0x0040;
    }

    let mut op = SHFILEOPSTRUCTW {
        hwnd: HWND::default(),
        wFunc: wfunc,
        pFrom: PCWSTR(from_buf.as_ptr()),
        pTo: match &to_buf {
            Some(v) => PCWSTR(v.as_ptr()),
            None => PCWSTR::null(),
        },
        fFlags: flags,
        fAnyOperationsAborted: BOOL(0),
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: PCWSTR::null(),
    };

    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(format!("Shell 操作失败（code {rc}）"));
    }
    if op.fAnyOperationsAborted.as_bool() {
        return Err("操作被中止".to_string());
    }
    Ok(())
}

#[cfg(not(windows))]
fn sh_op(_w: u32, _f: &[String], _t: Option<&str>, _e: u16) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

/* ---------------- 命令 ---------------- */

#[tauri::command]
pub async fn fs_move(paths: Vec<String>, dest_dir: String) -> Result<OpReport, String> {
    on_shell_thread(move || {
        let mut rep = OpReport::new("MOVE");
        for p in paths {
            // 已在目标目录内则跳过
            if let Some(parent) = std::path::Path::new(&p).parent() {
                if parent.to_string_lossy().eq_ignore_ascii_case(&dest_dir) {
                    continue;
                }
            }
            match sh_op(1, std::slice::from_ref(&p), Some(&dest_dir), 0x0008) {
                Ok(_) => rep.ok.push(p),
                Err(e) => rep.failed.push(FailedOp { path: p, reason: e }),
            }
        }
        rep.finish(Some(&dest_dir))
    })
}

#[tauri::command]
pub async fn fs_copy(paths: Vec<String>, dest_dir: String) -> Result<OpReport, String> {
    on_shell_thread(move || {
        let mut rep = OpReport::new("COPY");
        for p in paths {
            match sh_op(2, std::slice::from_ref(&p), Some(&dest_dir), 0x0008) {
                Ok(_) => rep.ok.push(p),
                Err(e) => rep.failed.push(FailedOp { path: p, reason: e }),
            }
        }
        rep.finish(Some(&dest_dir))
    })
}

/// 删除 → 回收站（可撤销），绝不永久删除
#[tauri::command]
/// 删除：走 **`IFileOperation` + `FOFX_RECYCLEONDELETE`**。
///
/// 为什么不继续用 `SHFileOperationW + FOF_ALLOWUNDO`：
/// `FOF_ALLOWUNDO` 只是「**允许**回收」，网络盘 / 回收站不可用的卷上
/// Windows 会**永久删除**；而 `FOFX_RECYCLEONDELETE` 是「**必须**回收」，
/// 做不到就整条操作失败 —— 这样我们才敢承诺「绝不永久删除」。
#[cfg(windows)]
fn recycle_items(paths: &[String]) -> (Vec<String>, Vec<FailedOp>) {
    use windows::core::{GUID, HSTRING};
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
    use windows::Win32::UI::Shell::{
        IFileOperation, IShellItem, SHCreateItemFromParsingName, FILEOPERATION_FLAGS,
    };

    // FileOperation 的 CLSID（本版本 crate 未生成，自己声明）
    const CLSID_FILE_OPERATION: GUID = GUID::from_u128(0x3ad05575_8857_4850_9277_11b85bdb8e09);
    const FOF_SILENT: u32 = 0x0000_0004;
    const FOF_NOCONFIRMATION: u32 = 0x0000_0010;
    const FOFX_RECYCLEONDELETE: u32 = 0x0008_0000;

    let mut ok: Vec<String> = Vec::new();
    let mut failed: Vec<FailedOp> = Vec::new();

    let fail_all = |paths: &[String], why: String| -> (Vec<String>, Vec<FailedOp>) {
        (
            Vec::new(),
            paths
                .iter()
                .map(|p| FailedOp {
                    path: p.clone(),
                    reason: why.clone(),
                })
                .collect(),
        )
    };

    unsafe {
        let fo: IFileOperation = match CoCreateInstance(&CLSID_FILE_OPERATION, None, CLSCTX_ALL) {
            Ok(f) => f,
            Err(e) => {
                return fail_all(
                    paths,
                    format!("无法创建 IFileOperation（已拒绝操作，不做永久删除）：{e}"),
                )
            }
        };
        if let Err(e) = fo.SetOperationFlags(FILEOPERATION_FLAGS(
            FOF_SILENT | FOF_NOCONFIRMATION | FOFX_RECYCLEONDELETE,
        )) {
            return fail_all(paths, format!("设置回收站标志失败（已拒绝操作）：{e}"));
        }
        for p in paths {
            let item: windows::core::Result<IShellItem> =
                SHCreateItemFromParsingName(&HSTRING::from(p.as_str()), None);
            match item {
                Ok(it) => match fo.DeleteItem(&it, None) {
                    Ok(()) => ok.push(p.clone()),
                    Err(e) => failed.push(FailedOp {
                        path: p.clone(),
                        reason: format!("加入删除队列失败：{e}"),
                    }),
                },
                Err(e) => failed.push(FailedOp {
                    path: p.clone(),
                    reason: format!("无法解析路径：{e}"),
                }),
            }
        }
        if ok.is_empty() {
            return (ok, failed);
        }
        if let Err(e) = fo.PerformOperations() {
            // 整体失败：不能声称删掉了
            let mut moved: Vec<FailedOp> = ok
                .drain(..)
                .map(|p| FailedOp {
                    path: p,
                    reason: format!("回收站操作失败（未做永久删除）：{e}"),
                })
                .collect();
            failed.append(&mut moved);
            return (ok, failed);
        }
        let aborted = fo.GetAnyOperationsAborted().unwrap_or_default();
        if aborted.as_bool() {
            let mut moved: Vec<FailedOp> = ok
                .drain(..)
                .map(|p| FailedOp {
                    path: p,
                    reason: "用户取消了回收站操作".into(),
                })
                .collect();
            failed.append(&mut moved);
        }
    }
    (ok, failed)
}

#[cfg(not(windows))]
fn recycle_items(paths: &[String]) -> (Vec<String>, Vec<FailedOp>) {
    (
        Vec::new(),
        paths
            .iter()
            .map(|p| FailedOp {
                path: p.clone(),
                reason: "仅支持 Windows".into(),
            })
            .collect(),
    )
}

#[tauri::command]
pub async fn fs_delete(paths: Vec<String>) -> Result<OpReport, String> {
    on_shell_thread(move || {
        let mut rep = OpReport::new("DELETE->RECYCLE");
        let (ok, failed) = recycle_items(&paths);
        rep.ok.extend(ok);
        rep.failed.extend(failed);
        // 复核：声称删掉的必须真的不在了
        let mut still_there: Vec<FailedOp> = Vec::new();
        rep.ok.retain(|p| {
            if std::path::Path::new(p).exists() {
                still_there.push(FailedOp {
                    path: p.clone(),
                    reason: "操作报告成功但文件仍存在".into(),
                });
                false
            } else {
                true
            }
        });
        rep.failed.extend(still_there);
        rep.finish(None)
    })
}

fn unique_name(dir: &std::path::Path, base: &str, ext: &str) -> String {
    let mk = |i: u32| {
        if i == 0 {
            format!("{base}{ext}")
        } else {
            format!("{base} ({i}){ext}")
        }
    };
    for i in 0..9999 {
        let name = mk(i);
        if !dir.join(&name).exists() {
            return name;
        }
    }
    mk(9999)
}

#[tauri::command]
pub fn fs_new_folder(dir: String, name: Option<String>) -> Result<String, String> {
    let d = std::path::PathBuf::from(&dir);
    let base = name.unwrap_or_else(|| "新建文件夹".to_string());
    let final_name = unique_name(&d, &base, "");
    let path = d.join(&final_name);
    std::fs::create_dir(&path).map_err(|e| format!("创建文件夹失败：{e}"))?;
    crate::persistence::log_op(&format!("NEWDIR OK  dst={}", path.to_string_lossy()));
    Ok(path.to_string_lossy().to_string())
}

#[tauri::command]
pub fn fs_new_text_file(dir: String, name: Option<String>) -> Result<String, String> {
    let d = std::path::PathBuf::from(&dir);
    let base = name.unwrap_or_else(|| "新建txt".to_string());
    let final_name = unique_name(&d, &base, ".txt");
    let path = d.join(&final_name);
    std::fs::write(&path, b"").map_err(|e| format!("创建文件失败：{e}"))?;
    crate::persistence::log_op(&format!("NEWFILE OK  dst={}", path.to_string_lossy()));
    Ok(path.to_string_lossy().to_string())
}

/// 显示系统「属性」对话框
#[tauri::command]
pub async fn fs_properties(path: String) -> Result<(), String> {
    on_shell_thread(move || show_properties(&path))?
}

#[cfg(windows)]
fn show_properties(path: &str) -> Result<(), String> {
    use windows::core::w;
    use windows::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW, SEE_MASK_INVOKEIDLIST};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOW;

    let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: w!("properties"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        nShow: SW_SHOW.0,
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut info).map_err(|e| format!("打开属性失败：{e}"))?;
    }
    Ok(())
}

#[cfg(not(windows))]
fn show_properties(_path: &str) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

/// 「打开方式」对话框
///
/// **为什么不用 `ShellExecuteW("openas")`**：`openas` 不是注册在文件类型下的普通动词，
/// 而是 shell 的保留动作，`ShellExecuteW`（非 Ex）对它的支持是「尽力而为」：
///   - 类型已有默认关联时，常常被当成普通 `open` 直接打开，对话框根本不出现；
///   - 类型没有关联时，直接返回 `SE_ERR_NOASSOC`(31) —— 也就是界面上那句「打开方式失败（code 31）」。
/// 资源管理器右键的「打开方式」实际调用的是 shell32 的 `SHOpenWithDialog`（Vista+ 官方 API），
/// 这里改成同一套，失败时再用 `ShellExecuteExW + SEE_MASK_INVOKEIDLIST` 兜底。
#[tauri::command]
pub async fn fs_open_with(path: String) -> Result<(), String> {
    // 对话框是**模态**的：用户不关它，调用线程就一直不返回。
    // 交给 blocking 池，避免占住 async worker（连点几次会把 tokio 的 worker 全堵死，
    // 表现为「点了打开方式之后其它操作全没反应」）。
    tauri::async_runtime::spawn_blocking(move || on_shell_thread(move || open_with_sync(&path)))
        .await
        .map_err(|e| format!("打开方式线程异常：{e}"))?
        .map_err(|e| format!("打开方式失败：{e}"))?
}

#[cfg(windows)]
fn open_with_sync(path: &str) -> Result<(), String> {
    use windows::core::{HRESULT, PCWSTR};
    use windows::Win32::Foundation::{E_ABORT, ERROR_CANCELLED, HWND};
    use windows::Win32::UI::Shell::{
        SHOpenWithDialog, OPENASINFO, OAIF_ALLOW_REGISTRATION, OAIF_EXEC,
    };

    let p = std::path::Path::new(path);
    if !p.exists() {
        let msg = format!("路径不存在：{path}");
        crate::persistence::log_op(&format!("OPENWITH FAIL {path} :: not found"));
        return Err(msg);
    }
    // 资源管理器对文件夹同样不提供「打开方式」，这里给人话而不是错误码
    if p.is_dir() {
        crate::persistence::log_op(&format!("OPENWITH SKIP {path} :: is_dir"));
        return Err("文件夹没有「打开方式」".to_string());
    }

    let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        // NULL = 让 shell 按扩展名自行推导文件类型（Windows 10+ 支持）
        pcszClass: PCWSTR::null(),
        // ALLOW_REGISTRATION：允许勾「始终使用此应用」；EXEC：选完直接打开文件
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };

    // 无父窗口：本进程是桌面嵌入窗口，跨线程父窗口会让 shell 的模态循环行为不可预期
    let hr = unsafe { SHOpenWithDialog(HWND::default(), &info) };
    match hr {
        Ok(()) => {
            crate::persistence::log_op(&format!("OPENWITH OK {path}"));
            Ok(())
        }
        // 用户点了取消 / 直接关掉对话框 —— 不是失败，别弹红字
        Err(e)
            if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0)
                || e.code() == E_ABORT =>
        {
            crate::persistence::log_op(&format!("OPENWITH CANCEL {path}"));
            Ok(())
        }
        Err(e) => {
            let code = e.code().0 as u32;
            match open_with_fallback(path) {
                Ok(()) => {
                    crate::persistence::log_op(&format!(
                        "OPENWITH OK(fallback) {path} :: dialog 0x{code:08X}"
                    ));
                    Ok(())
                }
                Err(reason) => {
                    let msg = format!("打开方式失败（0x{code:08X}）：{reason}");
                    crate::persistence::log_op(&format!("OPENWITH FAIL {path} :: {msg}"));
                    Err(msg)
                }
            }
        }
    }
}

/// 兜底：`ShellExecuteExW` + `SEE_MASK_INVOKEIDLIST` + `openas`
///
/// 比 `ShellExecuteW` 多出的两样东西正是关键：`SEE_MASK_INVOKEIDLIST` 让 shell 走
/// 完整的 IDList 动词解析（`openas` 才能被正确识别），Ex 版本也才会回传真实错误。
#[cfg(windows)]
fn open_with_fallback(path: &str) -> Result<(), String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::{ShellExecuteExW, SHELLEXECUTEINFOW, SEE_MASK_INVOKEIDLIST};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_INVOKEIDLIST,
        lpVerb: w!("openas"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        match ShellExecuteExW(&mut info) {
            Ok(()) => Ok(()),
            // 兜底路径里的「取消」同样不算失败
            Err(e) if e.code().0 as u32 == 0x8007_04C7 => Ok(()),
            Err(e) => Err(format!("ShellExecuteEx 0x{:08X}", e.code().0 as u32)),
        }
    }
}

#[cfg(not(windows))]
fn open_with_sync(_path: &str) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

/// 用 Shell 关联打开文件 / 文件夹
///
/// 不用 Tauri opener 插件：它有**路径白名单**，桌面上的任意路径会被拒
/// （表现为「Not allowed to open path …」）。这里直接 `ShellExecuteW`，
/// 既能打开任意路径，也顺带把操作记进 fileops.log。
///
/// **必须 async + 专用 STA 线程**：ShellExecuteW 会做关联查询 / DDE 协商，
/// 实测单次 1.2–1.9s。原来写成同步 `fn`，Tauri 会把它放在主线程执行 ——
/// 打开一个文件整个界面就卡这么久，日志里表现为 `ipc< fs_open_path 耗时 1936ms（偏慢）`。
#[tauri::command]
pub async fn fs_open_path(path: String) -> Result<(), String> {
    on_shell_thread(move || open_path_sync(&path))?
}

/// 同步版本（供 `--open` 等非 IPC 入口直接调用）
pub fn open_path_sync(path: &str) -> Result<(), String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let p = std::path::Path::new(path);
    if !p.exists() {
        let msg = format!("路径不存在：{path}");
        crate::persistence::log_op(&format!("OPEN FAIL {path} :: {msg}"));
        return Err(msg);
    }
    let file: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let r = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        let code = r.0 as isize;
        if code <= 32 {
            let msg = format!("打开失败（ShellExecute code {code}）：{path}");
            crate::persistence::log_op(&format!("OPEN FAIL {path} :: code={code}"));
            return Err(msg);
        }
    }
    crate::persistence::log_op(&format!("OPEN OK {path}"));
    Ok(())
}

/// 在资源管理器中定位该文件（选中）
#[tauri::command]
pub async fn fs_reveal_path(path: String) -> Result<(), String> {
    on_shell_thread(move || reveal_path_sync(&path))?
}

#[cfg(windows)]
fn reveal_path_sync(path: &str) -> Result<(), String> {
    use windows::core::{w, PCWSTR};
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    if !std::path::Path::new(path).exists() {
        return Err(format!("路径不存在：{path}"));
    }
    let params: Vec<u16> = format!("/select,\"{path}\"")
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let r = ShellExecuteW(
            None,
            w!("open"),
            w!("explorer.exe"),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if r.0 as isize <= 32 {
            return Err(format!("定位失败（code {}）", r.0 as isize));
        }
    }
    crate::persistence::log_op(&format!("REVEAL OK {path}"));
    Ok(())
}

#[cfg(not(windows))]
fn reveal_path_sync(_path: &str) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

/* ---------------- 系统剪贴板（CF_HDROP） ---------------- */

const CF_HDROP: u32 = 15;
const DROPEFFECT_COPY: u32 = 1;
const DROPEFFECT_MOVE: u32 = 2;

/// 把文件列表写入系统剪贴板（cut=true 表示剪切），可与资源管理器互通
#[tauri::command]
pub async fn clipboard_set_files(paths: Vec<String>, cut: bool) -> Result<usize, String> {
    let n = paths.len();
    on_shell_thread(move || set_files(&paths, cut))??;
    crate::persistence::log_op(&format!(
        "CLIPBOARD SET {} n={}",
        if cut { "CUT" } else { "COPY" },
        n
    ));
    Ok(n)
}

#[cfg(windows)]
fn set_files(paths: &[String], cut: bool) -> Result<(), String> {
    use windows::core::w;
    use windows::Win32::Foundation::{HANDLE, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
    };
    use windows::Win32::Foundation::GlobalFree;
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::UI::Shell::DROPFILES;

    unsafe {
        if OpenClipboard(HWND::default()).is_err() {
            return Err("打开剪贴板失败".into());
        }
        let _ = EmptyClipboard();

        let mut list: Vec<u16> = Vec::new();
        for p in paths {
            list.extend(p.encode_utf16());
            list.push(0);
        }
        list.push(0);

        let header = std::mem::size_of::<DROPFILES>();
        let total = header + list.len() * 2;
        let hmem = GlobalAlloc(GMEM_MOVEABLE, total).map_err(|e| e.to_string())?;
        let ptr = GlobalLock(hmem) as *mut u8;
        if ptr.is_null() {
            // ★ 失败分支必须释放 HGLOBAL，否则泄漏
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return Err("剪贴板内存锁定失败".into());
        }
        let df = DROPFILES {
            pFiles: header as u32,
            pt: Default::default(),
            fNC: Default::default(),
            fWide: windows::Win32::Foundation::BOOL(1),
        };
        std::ptr::copy_nonoverlapping(&df as *const _ as *const u8, ptr, header);
        std::ptr::copy_nonoverlapping(list.as_ptr() as *const u8, ptr.add(header), list.len() * 2);
        let _ = GlobalUnlock(hmem);
        // ★ SetClipboardData 成功后所有权归系统，失败才需要自己释放
        if let Err(e) = SetClipboardData(CF_HDROP, HANDLE(hmem.0)) {
            let _ = GlobalFree(hmem);
            let _ = CloseClipboard();
            return Err(e.to_string());
        }

        // Preferred DropEffect：区分复制/剪切，便于与资源管理器互通
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        if fmt != 0 {
            if let Ok(h2) = GlobalAlloc(GMEM_MOVEABLE, 4) {
                let p2 = GlobalLock(h2) as *mut u32;
                if p2.is_null() {
                    let _ = GlobalFree(h2);
                } else {
                    *p2 = if cut { DROPEFFECT_MOVE } else { DROPEFFECT_COPY };
                    let _ = GlobalUnlock(h2);
                    if SetClipboardData(fmt, HANDLE(h2.0)).is_err() {
                        let _ = GlobalFree(h2);
                    }
                }
            }
        }

        let _ = CloseClipboard();
        Ok(())
    }
}

#[cfg(not(windows))]
fn set_files(_p: &[String], _c: bool) -> Result<(), String> {
    Err("仅支持 Windows".into())
}

#[derive(Serialize)]
pub struct ClipboardFiles {
    pub paths: Vec<String>,
    pub cut: bool,
}

/// 读取剪贴板中的文件列表（可与资源管理器互通）
#[tauri::command]
pub async fn clipboard_get_files() -> Result<Option<ClipboardFiles>, String> {
    on_shell_thread(get_files)?
}

#[cfg(windows)]
fn get_files() -> Result<Option<ClipboardFiles>, String> {
    use windows::core::w;
    use windows::Win32::Foundation::{HGLOBAL, HWND};
    use windows::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
        RegisterClipboardFormatW,
    };
    use windows::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};

    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP).is_err() {
            return Ok(None);
        }
        if OpenClipboard(HWND::default()).is_err() {
            return Err("打开剪贴板失败".into());
        }
        let h = match GetClipboardData(CF_HDROP) {
            Ok(h) => h,
            Err(_) => {
                let _ = CloseClipboard();
                return Ok(None);
            }
        };
        let hdrop = HDROP(h.0);
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
        let mut paths = Vec::new();
        for i in 0..count {
            let mut buf = [0u16; 1024];
            let len = DragQueryFileW(hdrop, i, Some(&mut buf));
            if len > 0 {
                paths.push(String::from_utf16_lossy(&buf[..len as usize]));
            }
        }

        // 读 Preferred DropEffect 判断剪切/复制
        let mut cut = false;
        let fmt = RegisterClipboardFormatW(w!("Preferred DropEffect"));
        if fmt != 0 {
            if let Ok(he) = GetClipboardData(fmt) {
                let mem = HGLOBAL(he.0);
                let p = GlobalLock(mem) as *const u32;
                if !p.is_null() {
                    let v = *p;
                    cut = (v & DROPEFFECT_MOVE) != 0 && (v & DROPEFFECT_COPY) == 0;
                    let _ = GlobalUnlock(mem);
                }
            }
        }

        let _ = CloseClipboard();
        if paths.is_empty() {
            Ok(None)
        } else {
            Ok(Some(ClipboardFiles { paths, cut }))
        }
    }
}

#[cfg(not(windows))]
fn get_files() -> Result<Option<ClipboardFiles>, String> {
    Ok(None)
}
