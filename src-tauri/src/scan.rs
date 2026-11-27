// 桌面扫描：SHGetKnownFolderPath(用户桌面 + 公共桌面) → 属性过滤 → 去重 → 分类
//
// 硬约束：只读。不写、不移动、不删除任何真实文件。
// 绝不把 C:\Users\<name>\Desktop 写死为生产路径——它只作验收样本。

use serde::Serialize;
use std::collections::HashSet;
use std::path::Path;

use crate::classify;

const ATTR_HIDDEN: u32 = 0x0000_0002;
const ATTR_SYSTEM: u32 = 0x0000_0004;

#[derive(Serialize, Clone)]
pub struct Item {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub ext: String,
    pub size: u64,
    pub modified_ms: u64,
    pub source_root: String,
    pub category: String,
    pub category_name: String,
    pub category_color: String,
}

#[derive(Serialize)]
pub struct RootInfo {
    pub tag: String,
    pub path: String,
    pub raw: usize,
}

#[derive(Serialize)]
pub struct ScanStats {
    pub raw: usize,
    pub filtered: usize,
    pub shown: usize,
    pub folders: usize,
    pub files: usize,
    pub lnk: usize,
}

#[derive(Serialize)]
pub struct ScanResult {
    pub roots: Vec<RootInfo>,
    pub items: Vec<Item>,
    pub stats: ScanStats,
    pub filter_names: Vec<String>,
}

#[tauri::command]
pub fn scan_desktop() -> ScanResult {
    crate::persistence::log_app("scan: enter");
    let mut roots: Vec<(String, String)> = Vec::new();
    if let Some(p) = known_folder_desktop() {
        roots.push(("user".to_string(), p));
    }
    // 设置里的「纳入公共桌面」必须真的生效：原来无条件扫描公共桌面，
    // 勾选框只是存了个值，用户关掉后仍会看到公共桌面的项目。
    if crate::persistence::load_settings().include_public_desktop {
        if let Some(p) = known_folder_public_desktop() {
            roots.push(("public".to_string(), p));
        }
    }

    let filter_names = classify::filter_names();
    let mut items: Vec<Item> = Vec::new();
    let mut root_infos: Vec<RootInfo> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut raw = 0usize;
    let mut filtered = 0usize;

    for (tag, dir) in &roots {
        let mut root_raw = 0usize;
        let entries = match std::fs::read_dir(dir) {
            Ok(e) => e,
            Err(_) => {
                root_infos.push(RootInfo {
                    tag: tag.clone(),
                    path: dir.clone(),
                    raw: 0,
                });
                continue;
            }
        };
        for entry in entries.flatten() {
            raw += 1;
            root_raw += 1;
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let name_lower = name.to_lowercase();
            let attrs = file_attrs(&path);
            let is_hidden = attrs & ATTR_HIDDEN != 0;
            let is_system = attrs & ATTR_SYSTEM != 0;
            let drop = is_hidden
                || is_system
                || filter_names.iter().any(|f| *f == name_lower);
            if drop {
                filtered += 1;
                continue;
            }

            let is_dir = path.is_dir();
            let ext = if is_dir {
                String::new()
            } else {
                path.extension()
                    .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
                    .unwrap_or_default()
            };

            let key = normalize_key(&path);
            if !seen.insert(key) {
                continue;
            }

            let (size, modified_ms) = meta_of(&path);

            // 指向文件夹的快捷方式 → 归入「文件夹」（解析 .lnk/.url 目标）
            let mut target_is_dir = false;
            if !is_dir && (ext == ".lnk" || ext == ".url") {
                if let Some(info) = crate::lnk::resolve(&path.to_string_lossy()) {
                    if let Some(t) = info.target.as_ref() {
                        if std::path::Path::new(t).is_dir() {
                            target_is_dir = true;
                        }
                    }
                }
            }

            let (cid, cname, ccolor) =
                classify::classify(&name_lower, &ext, is_dir, target_is_dir);

            items.push(Item {
                name,
                path: path.to_string_lossy().to_string(),
                is_dir,
                ext,
                size,
                modified_ms,
                source_root: tag.clone(),
                category: cid,
                category_name: cname,
                category_color: ccolor,
            });
        }
        root_infos.push(RootInfo {
            tag: tag.clone(),
            path: dir.clone(),
            raw: root_raw,
        });
    }

    let folders = items.iter().filter(|i| i.is_dir).count();
    let files = items.len() - folders;
    let lnk = items
        .iter()
        .filter(|i| i.category == "shortcut")
        .count();

    crate::persistence::log_app(&format!(
        "scan: exit raw={} shown={}",
        raw,
        items.len()
    ));

    let mut result = ScanResult {
        roots: root_infos,
        stats: ScanStats {
            raw,
            filtered,
            shown: items.len(),
            folders,
            files,
            lnk,
        },
        items,
        filter_names,
    };
    // 可选的「真实桌面同步」：物理归档后桌面顶层只剩分类文件夹，
    // 这里把本功能接管的文件夹展开一层，让磁贴内容和真实桌面保持一致。
    // 未开启过同步时 expand_managed 立即返回，原扫描结果逐字节不变。
    crate::sync::expand_managed(&mut result);
    result
}

fn normalize_key(path: &Path) -> String {
    path.to_string_lossy()
        .to_lowercase()
        .trim_end_matches(['\\', '/'])
        .to_string()
}

pub(crate) fn meta_of(path: &Path) -> (u64, u64) {
    match std::fs::metadata(path) {
        Ok(m) => {
            let modified = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0);
            (m.len(), modified)
        }
        Err(_) => (0, 0),
    }
}

#[cfg(windows)]
pub(crate) fn file_attrs(path: &Path) -> u32 {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{GetFileAttributesW, INVALID_FILE_ATTRIBUTES};
    let h = HSTRING::from(path.as_os_str());
    unsafe {
        let a = GetFileAttributesW(&h);
        if a == INVALID_FILE_ATTRIBUTES {
            0
        } else {
            a
        }
    }
}

#[cfg(not(windows))]
fn file_attrs(_path: &Path) -> u32 {
    0
}

#[cfg(windows)]
fn known_folder(folder: &windows::core::GUID) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    unsafe {
        let p = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

#[cfg(windows)]
pub(crate) fn known_folder_desktop() -> Option<String> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_Desktop)
}

#[cfg(windows)]
fn known_folder_public_desktop() -> Option<String> {
    known_folder(&windows::Win32::UI::Shell::FOLDERID_PublicDesktop)
}

#[cfg(not(windows))]
pub(crate) fn known_folder_desktop() -> Option<String> {
    None
}

#[cfg(not(windows))]
fn known_folder_public_desktop() -> Option<String> {
    None
}
