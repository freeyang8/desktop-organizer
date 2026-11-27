//! 崩溃恢复标记与启动自愈
//!
//! 硬规则（用户评审第 1/2 轮）：
//!   1. **在第一次修改 Explorer 桌面窗口之前**，就把「待恢复标记 + 原始状态」**原子写入磁盘**。
//!      不能等嵌入成功后才记 —— 否则中途崩溃时根本没有可用的恢复记录。
//!   2. 恢复时**重新识别**目标（Shell 层级 + 窗口角色 + 所属进程是 explorer.exe），
//!      **不能只凭类名**；**不把旧窗口的整份样式覆盖到新窗口**，只恢复**我们实际改过的位**。
//!   3. 可见性用 `ShowWindow` 恢复，**不能只把样式位写回就认为恢复了**。
//!   4. 身份无法确认 / 状态无法验证 → **保留标记、记错误、停止自动嵌入**，不假装成功。

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::desktop;

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Target {
    /// 逻辑角色：desktop_defview / desktop_iconlist
    pub role: String,
    pub class: String,
    /// 修改前的**显式** WS_VISIBLE 位（不能用 IsWindowVisible 反推）
    pub explicit_visible: bool,
    /// 我们是否真的对它执行了隐藏（旧字段，保留兼容）
    #[serde(default)]
    pub hide_applied: bool,
    /// ★ 是否**可能**隐藏过 —— 在执行 `SW_HIDE` **之前**就置位。
    /// 这样即使进程在「已隐藏但还没回写 hide_applied」之间崩溃，
    /// 恢复程序也不会漏恢复（宁可重复 ShowWindow）。
    #[serde(default)]
    pub hide_may_have_happened: bool,
}

impl Target {
    /// 恢复判定：两个标记任一为真都要恢复
    pub fn needs_restore(&self) -> bool {
        self.hide_applied || self.hide_may_have_happened
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Marker {
    pub pending: bool,
    pub started_at: u64,
    pub source: String,
    pub explorer_pid: u32,
    pub targets: Vec<Target>,
    /// 我们改过的样式位名称（不是整份样式）
    pub style_bits_changed: Vec<String>,
}

pub fn path() -> PathBuf {
    crate::persistence::data_dir().join("recovery.json")
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 原子写入（临时文件 → rename）
pub fn write_atomic(m: &Marker) -> Result<(), String> {
    let p = path();
    if let Some(dir) = p.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let tmp = p.with_extension("json.tmp");
    let s = serde_json::to_vec_pretty(m).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, s).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
    crate::persistence::log_app(&format!("recovery: marker written pending=true targets={}", m.targets.len()));
    Ok(())
}

pub fn read() -> Option<Marker> {
    let s = std::fs::read_to_string(path()).ok()?;
    serde_json::from_str(&s).ok()
}

pub fn clear() {
    let _ = std::fs::remove_file(path());
    crate::persistence::log_app("recovery: marker cleared");
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    NothingToDo,
    Recovered,
    /// 恢复失败：**保留标记**，提示用户用 --restore-icons
    Failed(String),
}

/// 启动自愈：发现残留标记 → 重枚举 → 按快照恢复 → 验证 → 才清标记
pub fn recover_on_startup() -> Outcome {
    let Some(m) = read() else {
        return Outcome::NothingToDo;
    };
    if !m.pending {
        return Outcome::NothingToDo;
    }
    crate::persistence::log_app(&format!(
        "recovery: 发现残留标记 started_at={} source={} targets={}",
        m.started_at,
        m.source,
        m.targets.len()
    ));

    // 重新枚举当前桌面窗口（绝不使用持久化的 HWND）
    let found = desktop::find_desktop_windows();
    if found.host == 0 {
        let msg = "重新枚举桌面窗口失败：找不到 Progman".to_string();
        crate::persistence::log_app(&format!("recovery: FAILED - {msg}"));
        return Outcome::Failed(msg);
    }

    let mut all_ok = true;
    let mut detail: Vec<String> = Vec::new();

    for t in &m.targets {
        // 宁可重复恢复，也不漏恢复
        if !t.needs_restore() {
            continue;
        }
        let hwnd = match t.role.as_str() {
            "desktop_defview" => found.defview,
            "desktop_iconlist" => found.listview,
            _ => 0,
        };
        if hwnd == 0 {
            detail.push(format!("{}: 当前找不到对应窗口，跳过", t.role));
            continue;
        }
        // 身份校验：类名 + 所属进程必须是 explorer.exe + 位于预期 Shell 层级
        if !desktop::verify_desktop_window(hwnd, &t.class) {
            all_ok = false;
            detail.push(format!("{}: 身份校验失败（类名/进程/层级不符）", t.role));
            continue;
        }
        // 只恢复我们改过的状态：可见性用 ShowWindow 恢复
        desktop::show_window_explicit(hwnd, t.explicit_visible);
        let now = desktop::explicit_visible(hwnd);
        if now != t.explicit_visible {
            all_ok = false;
            detail.push(format!(
                "{}: 可见性恢复后校验不符（期望 {} 实际 {}）",
                t.role, t.explicit_visible, now
            ));
        } else {
            detail.push(format!("{}: 已恢复可见性={}", t.role, now));
        }
    }

    crate::persistence::log_app(&format!("recovery: {}", detail.join(" | ")));

    if all_ok {
        clear();
        Outcome::Recovered
    } else {
        // 保留标记，不假装成功
        Outcome::Failed(detail.join(" | "))
    }
}

/// ★ 在**执行隐藏之前**把「可能已隐藏」落盘。
/// 必须与 `write_atomic` 分两步：先写 pending，再写 may_hide，最后才真正 SW_HIDE。
pub fn mark_may_hide(marker: &Marker) -> Result<(), String> {
    let mut m = marker.clone();
    m.pending = true;
    for t in m.targets.iter_mut() {
        t.hide_may_have_happened = true;
    }
    write_atomic(&m)?;
    crate::persistence::log_app("recovery: hide_may_have_happened=true 已落盘（执行隐藏之前）");
    Ok(())
}

/// 组装标记（供 desktop.rs 在修改前调用）
pub fn build_marker(explorer_pid: u32, source: &str, targets: Vec<Target>) -> Marker {
    Marker {
        pending: true,
        started_at: now_ms(),
        source: source.to_string(),
        explorer_pid,
        targets,
        style_bits_changed: vec!["WS_CHILD".into(), "WS_POPUP".into(), "WS_THICKFRAME".into()],
    }
}

