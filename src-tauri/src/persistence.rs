// 持久化：应用数据一律写 %LOCALAPPDATA%\DesktopOrganizer\
//
// 硬约束：
//   - 桌面目录永不新增任何程序文件
//   - 写入采用原子写（临时文件 → rename 覆盖）
//   - 正常退出不删除用户设置；清缓存/重置须用户主动操作

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;

pub fn data_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".to_string());
    PathBuf::from(base).join("DesktopOrganizer")
}

pub fn icon_cache_dir() -> PathBuf {
    data_dir().join("icon-cache")
}

#[derive(Serialize)]
pub struct AppPaths {
    pub data_dir: String,
    pub settings: String,
    pub categories: String,
    pub icon_cache: String,
    pub logs: String,
}

/* ---------------- 设置 ---------------- */

fn default_theme() -> String {
    "auto".to_string()
}
fn default_hotkey() -> String {
    "Ctrl+Alt+D".to_string()
}
fn default_true() -> bool {
    true
}
fn default_icon_size() -> u32 {
    64
}

#[derive(Serialize, Deserialize, Clone)]
pub struct Settings {
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    #[serde(default)]
    pub autostart: bool,
    /// 窗口失焦是否自动收起
    #[serde(default)]
    pub hide_on_blur: bool,
    #[serde(default = "default_icon_size")]
    pub icon_size: u32,
    /// 扫描时是否纳入公共桌面
    #[serde(default = "default_true")]
    pub include_public_desktop: bool,
    /// 真实桌面同步：自动把桌面新文件移入分类文件夹（默认关闭）
    #[serde(default)]
    pub sync_enabled: bool,
    /// 真实桌面同步：快捷方式是否也归档（默认不动，留在桌面方便打开）
    #[serde(default)]
    pub sync_include_shortcuts: bool,
    /// 真实桌面同步：已有文件夹是否也归档（默认不动，避免套娃）
    #[serde(default)]
    pub sync_include_folders: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: default_theme(),
            hotkey: default_hotkey(),
            autostart: false,
            hide_on_blur: false,
            icon_size: default_icon_size(),
            include_public_desktop: true,
            sync_enabled: false,
            sync_include_shortcuts: false,
            sync_include_folders: false,
        }
    }
}

/* ---------------- 分类覆盖（用户手动归类） ---------------- */

#[derive(Serialize, Deserialize, Default, Clone)]
pub struct Overrides {
    #[serde(default)]
    pub version: u32,
    /// 规范化路径（小写）→ 分类 id
    #[serde(default)]
    pub map: HashMap<String, String>,
    /// 用户自定义分类
    #[serde(default)]
    pub custom: Vec<crate::classify::CustomCategory>,
}

#[derive(Serialize)]
pub struct AppState {
    pub settings: Settings,
    pub overrides: HashMap<String, String>,
    pub custom_categories: Vec<crate::classify::CustomCategory>,
}

pub fn normalize_key(path: &str) -> String {
    path.to_lowercase()
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_string()
}

/* ---------------- 原子写 ---------------- */

fn write_json_atomic<T: Serialize>(path: &PathBuf, value: &T) -> Result<(), String> {
    let dir = path.parent().ok_or_else(|| "非法路径".to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let data = serde_json::to_vec_pretty(value).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    Ok(())
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &PathBuf) -> Option<T> {
    let s = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&s).ok()
}

/* ---------------- 命令 ---------------- */

#[tauri::command]
pub fn app_paths() -> AppPaths {
    let d = data_dir();
    AppPaths {
        data_dir: d.to_string_lossy().to_string(),
        settings: d.join("settings.json").to_string_lossy().to_string(),
        categories: d.join("categories.json").to_string_lossy().to_string(),
        icon_cache: icon_cache_dir().to_string_lossy().to_string(),
        logs: d.join("logs").to_string_lossy().to_string(),
    }
}

fn categories_file() -> PathBuf {
    data_dir().join("categories.json")
}

/// 启动时把自定义分类灌进分类器（扫描前必须已就绪）
pub fn init_categories() {
    let ov = read_json::<Overrides>(&categories_file()).unwrap_or_default();
    crate::classify::set_custom(ov.custom);
}

/// 只读设置（扫描等路径要用，避免为了读一个开关就去动分类器状态）
pub fn load_settings() -> Settings {
    read_json::<Settings>(&data_dir().join("settings.json")).unwrap_or_default()
}

#[tauri::command]
pub fn load_state() -> AppState {
    let settings = load_settings();
    let overrides = read_json::<Overrides>(&categories_file()).unwrap_or_default();
    crate::classify::set_custom(overrides.custom.clone());
    AppState {
        settings,
        overrides: overrides.map,
        custom_categories: overrides.custom,
    }
}

/// 新建 / 更新一个自定义分类。返回最新列表。
#[tauri::command]
pub fn save_category(cat: crate::classify::CustomCategory) -> Result<Vec<crate::classify::CustomCategory>, String> {
    if cat.name.trim().is_empty() {
        return Err("分类名称不能为空".into());
    }
    let file = categories_file();
    let mut ov = read_json::<Overrides>(&file).unwrap_or_default();
    ov.version = 1;
    match ov.custom.iter_mut().find(|c| c.id == cat.id) {
        Some(slot) => *slot = cat,
        None => ov.custom.push(cat),
    }
    write_json_atomic(&file, &ov)?;
    crate::classify::set_custom(ov.custom.clone());
    Ok(ov.custom)
}

/// 删除一个自定义分类；同时清掉指向它的手动归类，避免留下悬空引用。
#[tauri::command]
pub fn delete_category(id: String) -> Result<Vec<crate::classify::CustomCategory>, String> {
    let file = categories_file();
    let mut ov = read_json::<Overrides>(&file).unwrap_or_default();
    ov.custom.retain(|c| c.id != id);
    ov.map.retain(|_, v| v != &id);
    write_json_atomic(&file, &ov)?;
    crate::classify::set_custom(ov.custom.clone());
    Ok(ov.custom)
}

#[tauri::command]
pub fn save_settings(settings: Settings) -> Result<(), String> {
    write_json_atomic(&data_dir().join("settings.json"), &settings)
}

/// 设置某个文件的手动分类；`category = None` 表示恢复自动分类。
#[tauri::command]
pub fn set_override(path: String, category: Option<String>) -> Result<usize, String> {
    let file = data_dir().join("categories.json");
    let mut ov = read_json::<Overrides>(&file).unwrap_or_default();
    ov.version = 1;
    let key = normalize_key(&path);
    match category {
        Some(c) if !c.is_empty() => {
            ov.map.insert(key, c);
        }
        _ => {
            ov.map.remove(&key);
        }
    }
    write_json_atomic(&file, &ov)?;
    Ok(ov.map.len())
}

/// 批量设置手动分类：**一次读、一次写**。
///
/// 前端「把选中的 N 个文件归到某分类」原来是循环调用 `set_override`，
/// 每次都要把整个 categories.json 读出来再整体写回 —— 74 项选中时就是
/// 74 次 IPC + 74 次全量落盘。这里合并成一次。
#[tauri::command]
pub fn set_overrides(paths: Vec<String>, category: Option<String>) -> Result<usize, String> {
    let file = data_dir().join("categories.json");
    let mut ov = read_json::<Overrides>(&file).unwrap_or_default();
    ov.version = 1;
    match category {
        Some(c) if !c.is_empty() => {
            for p in &paths {
                ov.map.insert(normalize_key(p), c.clone());
            }
        }
        _ => {
            for p in &paths {
                ov.map.remove(&normalize_key(p));
            }
        }
    }
    write_json_atomic(&file, &ov)?;
    Ok(ov.map.len())
}

/// 清理某个文件的覆盖记录（文件被重命名/删除后调用）
#[tauri::command]
pub fn drop_override(path: String) -> Result<(), String> {
    set_override(path, None).map(|_| ())
}

/// 清空图标缓存。返回删除的文件数。须由用户主动触发。
#[tauri::command]
pub fn clear_icon_cache() -> Result<usize, String> {
    let dir = icon_cache_dir();
    if !dir.exists() {
        return Ok(0);
    }
    let mut n = 0usize;
    for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        if e.path().is_file() && std::fs::remove_file(e.path()).is_ok() {
            n += 1;
        }
    }
    Ok(n)
}

#[tauri::command]
pub fn icon_cache_stats() -> Result<(usize, u64), String> {
    let dir = icon_cache_dir();
    if !dir.exists() {
        return Ok((0, 0));
    }
    let mut n = 0usize;
    let mut bytes = 0u64;
    for e in std::fs::read_dir(&dir).map_err(|e| e.to_string())?.flatten() {
        if let Ok(m) = e.metadata() {
            if m.is_file() {
                n += 1;
                bytes += m.len();
            }
        }
    }
    Ok((n, bytes))
}

/// 前端错误/事件回传，落 `logs\frontend.log`
///
/// 具体格式（本地时间 / 级别 / 线程）由 `diag` 统一负责，这里只做转发，
/// 好处是所有既有调用点不用改。
#[tauri::command]
pub fn log_frontend(msg: String) -> Result<(), String> {
    crate::diag::write_line("frontend.log", crate::diag::LV_INFO, &msg);
    Ok(())
}

/// 前端一次性回传多行（批量落盘，减少 IPC 往返）。
///
/// 每行格式为 `级别 正文`（级别是单个字母 I/W/E/D）。级别放在正文里而不是
/// 另开一个参数，是为了让一次 IPC 就能带多种级别的行。
#[tauri::command]
pub fn log_frontend_batch(lines: Vec<String>) {
    for l in lines {
        let (level, rest) = match l.as_bytes().first() {
            Some(b'W') => (crate::diag::LV_WARN, &l[1..]),
            Some(b'E') => (crate::diag::LV_ERR, &l[1..]),
            Some(b'D') => (crate::diag::LV_DEBUG, &l[1..]),
            // 首字节非 ASCII 或没有级别前缀时，整行按 info 处理
            _ => (crate::diag::LV_INFO, l.as_str()),
        };
        crate::diag::write_line("frontend.log", level, rest.trim_start());
    }
}

/// 前端探活 + 状态上报。
///
/// 前端每 2s 调一次；**主线程一旦被阻塞，这个调用就会停**，
/// 于是后端心跳里的 `front_idle` 会持续增长 —— 这就是「无响应」的现场证据。
/// `state` 是前端原样拼好的 `k=v` 串（当前 IPC / 在途数 / 主线程卡顿等），不做解析。
#[tauri::command]
pub fn diag_ping(state: Option<String>) {
    crate::diag::note_frontend_ping();
    if let Some(s) = state {
        if !s.is_empty() {
            crate::diag::set_frontend_state(s);
        }
    }
}

/// Rust 侧启动/运行日志，落 `logs\app.log`
pub fn log_app(msg: &str) {
    crate::diag::info(msg);
}

/// 警告级（会写进 app.log 并在排障时优先看）
pub fn log_warn(msg: &str) {
    crate::diag::warn(msg);
}

/// 错误级
pub fn log_err(msg: &str) {
    crate::diag::error(msg);
}

/// 文件操作审计日志，落 `logs\fileops.log`（源路径 / 目标路径 / 结果 / 失败原因）
pub fn log_op(msg: &str) {
    crate::diag::write_line("fileops.log", crate::diag::LV_INFO, msg);
}
