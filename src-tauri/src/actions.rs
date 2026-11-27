// 文件与系统动作
//
// 安全边界（第一版）：
//   - 不提供删除入口
//   - 重命名是唯一会改动文件系统的操作，前端必须二次确认
//   - 开机自启只写 HKCU\...\Run 下本应用自己的一项

use serde::Serialize;

#[derive(Serialize)]
pub struct RenameResult {
    pub old_path: String,
    pub new_path: String,
    pub name: String,
}

fn invalid_name(name: &str) -> Option<&'static str> {
    if name.trim().is_empty() {
        return Some("名称不能为空");
    }
    if name == "." || name == ".." {
        return Some("名称非法");
    }
    if name.contains(['\\', '/']) {
        return Some("名称不能包含路径分隔符");
    }
    if name.contains(['<', '>', ':', '"', '|', '?', '*']) {
        return Some("名称不能包含 < > : \" | ? * 等字符");
    }
    if name.ends_with([' ', '.']) {
        return Some("名称不能以空格或点结尾");
    }
    None
}

/// 重命名真实文件（第一版唯一会改动文件系统的操作）。调用方必须二次确认。
#[tauri::command]
pub fn rename_file(path: String, new_name: String) -> Result<RenameResult, String> {
    let new_name = new_name.trim().to_string();
    if let Some(msg) = invalid_name(&new_name) {
        return Err(msg.to_string());
    }
    let src = std::path::PathBuf::from(&path);
    if !src.exists() {
        return Err("文件不存在（可能已被移动或删除）".to_string());
    }
    let parent = src
        .parent()
        .ok_or_else(|| "无法定位父目录".to_string())?
        .to_path_buf();

    let old_name = src
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    // 保留原扩展名（除非用户显式改了扩展名）
    let final_name = if std::path::Path::new(&new_name).extension().is_some()
        || src.extension().is_none()
    {
        new_name.clone()
    } else {
        match src.extension() {
            Some(ext) => format!("{new_name}.{}", ext.to_string_lossy()),
            None => new_name.clone(),
        }
    };

    if final_name.eq_ignore_ascii_case(&old_name) {
        return Err("新名称与原名称相同".to_string());
    }

    let dst = parent.join(&final_name);
    if dst.exists() {
        return Err("目标名称已存在，禁止覆盖".to_string());
    }

    std::fs::rename(&src, &dst).map_err(|e| {
        // 常见原因：文件被占用 / 无权限
        format!("重命名失败（可能被占用或无权限）：{e}")
    })?;

    Ok(RenameResult {
        old_path: path,
        new_path: dst.to_string_lossy().to_string(),
        name: final_name,
    })
}

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

/// 启动项名。
///
/// 2026-10-28 从 `DesktopOrganizer` 改名而来。原因：旧名字那条在
/// `Explorer\StartupApproved\Run` 里被写成了 `01 00 00 00 …` 状态，
/// Windows 从此静默跳过它 —— 注册表值本身完全正常（路径对、文件也在），
/// 日志里也没有任何错误，属于最难查的一类失效。换新名字等于重新注册一条干净项。
const RUN_VALUE: &str = "桌面管理大师";
/// 旧名字，启动时顺手清掉，避免两条自启项并存
const RUN_VALUE_LEGACY: &str = "DesktopOrganizer";

/// 注册表里那条自启值的**目标路径**（去掉外层引号）。
#[cfg(windows)]
fn run_value_path() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let raw = hkcu
        .open_subkey(RUN_KEY)
        .and_then(|k| k.get_value::<String, _>(RUN_VALUE))
        .ok()?;
    Some(raw.trim().trim_matches('"').to_string())
}

/// 注册表里的自启项是否**真的**能拉起本应用。
///
/// 只判断「值存在」是不够的：exe 改名或换目录后，值还在、文件却没了，
/// 开机时系统会静默跳过（日志里看不到任何报错），设置面板却一直显示已开启。
/// 实测就是这么丢的：10-15 写入的是 `desktop-organizer.exe`，
/// 10-16 改名成 `桌面管理大师.exe` 重新编译后，那条自启就彻底失效了。
#[cfg(windows)]
fn autostart_effective() -> bool {
    let Some(p) = run_value_path() else {
        return false;
    };
    // 关键：**校验文件真的在**。只看「值存在」会把已经失效的自启报成已开启。
    std::path::Path::new(&p).is_file()
}

/// 开机自启：仅写/删 HKCU\...\Run 下本应用自己的一项。
#[tauri::command]
pub fn set_autostart(enabled: bool) -> Result<bool, String> {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu
            .create_subkey(RUN_KEY)
            .map_err(|e| format!("打开自启注册表项失败：{e}"))?;
        if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            key.set_value(RUN_VALUE, &format!("\"{}\"", exe.to_string_lossy()))
                .map_err(|e| format!("写入自启失败：{e}"))?;
        } else {
            // 新旧两个名字都清掉（迁移期可能同时存在）
            for name in [RUN_VALUE, RUN_VALUE_LEGACY] {
                match key.delete_value(name) {
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("移除自启失败：{e}")),
                }
            }
        }
        Ok(enabled)
    }
    #[cfg(not(windows))]
    {
        let _ = enabled;
        Err("仅支持 Windows".to_string())
    }
}

/// 启动自愈：
///  1. 把旧名字 `DesktopOrganizer` 的残留清掉（改名后避免两条自启项并存）；
///  2. 用户开过自启、但新条目缺失或指向的文件已不存在 → 用当前 exe 重写；
///  3. **没开过就绝不擅自添加**，避免偷偷给用户加启动项。
///
/// 返回 Some(说明) 表示做了改动，供调用方写进日志。
pub fn heal_autostart() -> Option<String> {
    #[cfg(windows)]
    {
        use winreg::enums::HKEY_CURRENT_USER;
        use winreg::RegKey;
        let hkcu = RegKey::predef(HKEY_CURRENT_USER);
        let (key, _) = hkcu.create_subkey(RUN_KEY).ok()?;
        let cur = std::env::current_exe().ok()?.to_string_lossy().to_string();

        let new_val: Option<String> = key.get_value(RUN_VALUE).ok();
        let legacy: Option<String> = key.get_value(RUN_VALUE_LEGACY).ok();

        // 1) 清理旧名字
        let cleaned_legacy = if legacy.is_some() {
            let _ = key.delete_value(RUN_VALUE_LEGACY);
            true
        } else {
            false
        };

        // 2) 用户从没开过（新旧都不存在）→ 什么都不做
        if new_val.is_none() && !cleaned_legacy {
            return None;
        }

        // 3) 新条目指向的文件还在 → 不动它（尊重用户可能手工改过的路径）
        let existing = new_val
            .as_ref()
            .map(|raw| raw.trim().trim_matches('"').to_string());
        let valid = existing
            .as_ref()
            .map(|p| std::path::Path::new(p).is_file())
            .unwrap_or(false);

        if valid {
            return cleaned_legacy
                .then(|| "autostart: 已清理旧启动项名 DesktopOrganizer".to_string());
        }

        key.set_value(RUN_VALUE, &format!("\"{cur}\"")).ok()?;
        Some(format!(
            "autostart: 已写入启动项「{RUN_VALUE}」→ {cur}{}",
            if cleaned_legacy { "（并清理旧条目）" } else { "" }
        ))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[tauri::command]
pub fn autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        autostart_effective()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

