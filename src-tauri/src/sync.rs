// 真实桌面同步（可选功能，**默认关闭**）
//
// 目标：把「应用里的虚拟分类」映射到「真实桌面的分类文件夹」，并让两者保持一致。
//
// 与设计文档硬约束的关系：
//   原第一版承诺「绝不移动真实文件」。本模块是用户后来追加的**显式可选**功能：
//   - 默认关闭；关闭时本模块除一个 `managed.is_empty()` 判断外不产生任何行为
//   - 必须由用户在设置里点「预览 → 确认整理」或主动打开自动同步开关才生效
//   - 只 **移动**，绝不删除任何文件；撤销把文件移回桌面，仅清理空的、本功能创建的文件夹
//   - 目标重名绝不覆盖（自动改名）；隐藏/系统/过滤名单文件不动；公共桌面不动
//   - 每一项都写 logs\fileops.log（源 / 目标 / 结果 / 失败原因）
//
// 两个方向：
//   桌面 → 分类文件夹：手动「预览 → 确认整理」，或 `sync_enabled` 打开后每 5 秒自动搬新文件
//   分类文件夹 → 桌面：应用里拖拽改了分类后，`rebalance_paths` 把真实文件挪到新分类文件夹
//                      （仅在已执行过整理、即 `managed` 非空时生效）
//
// 为什么需要 `expand_managed`：
//   scan.rs 原本只看桌面**顶层**。文件一旦物理归档，应用磁贴就只剩几个分类文件夹，
//   等于功能把程序本身弄坏了。所以在扫描收尾处补一层：只展开「本功能接管的文件夹」，
//   把里面的文件还原成 Item。没有接管文件夹时直接返回，原逻辑逐字节不变。

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::classify::{self, CategoryInfo, LOOSE_ID};
use crate::persistence::{self, Overrides};
use crate::scan::{self, Item, ScanResult};

const STATE_FILE: &str = "sync-state.json";
const WATCH_INTERVAL: Duration = Duration::from_secs(5);
/// 自动同步只处理「静置 15 秒以上」的文件，避免移动正在下载/写入中的文件
const WATCH_MIN_AGE_MS: u64 = 15_000;
/// 手动执行、自动同步、撤销三者互斥，避免并发把文件搬乱
static BUSY: AtomicBool = AtomicBool::new(false);
/// 自动同步的「首次见到时间」表：规范化路径 → 首次观察到的毫秒时间戳
static SEEN: OnceLock<Mutex<HashMap<String, u64>>> = OnceLock::new();

/* ---------------- 数据结构 ---------------- */

#[derive(Serialize, Deserialize, Clone)]
pub struct MoveRecord {
    pub from: String,
    pub to: String,
}

#[derive(Serialize, Deserialize, Clone)]
pub struct SyncBatch {
    pub at_ms: u64,
    pub moves: Vec<MoveRecord>,
}

/// 独立状态文件，不和 settings.json / categories.json 混写
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct SyncState {
    /// 本功能接管的分类文件夹：规范化路径 → 分类 id
    /// 只认这份名单，不靠文件夹名字猜，避免误往用户自己的同名目录里塞文件
    #[serde(default)]
    pub managed: HashMap<String, String>,
    /// 最近若干批移动记录，用于「撤销上一批」
    #[serde(default)]
    pub history: Vec<SyncBatch>,
    #[serde(default)]
    pub last_run_ms: u64,
}

#[derive(Deserialize, Clone, Default)]
pub struct SyncOptions {
    #[serde(default)]
    pub include_shortcuts: bool,
    #[serde(default)]
    pub include_folders: bool,
    /// 0 = 不限（手动执行）；>0 = 只处理静置超过该毫秒数的文件（自动同步）
    #[serde(default)]
    pub min_age_ms: u64,
}

#[derive(Serialize, Clone)]
pub struct PlanItem {
    pub name: String,
    pub path: String,
    pub category: String,
    pub category_name: String,
    pub dest_folder: String,
    pub dest_name: String,
}

#[derive(Serialize, Clone)]
pub struct SkipItem {
    pub name: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct SyncPlan {
    pub desktop: String,
    pub items: Vec<PlanItem>,
    pub skipped: Vec<SkipItem>,
    pub new_folders: Vec<String>,
}

#[derive(Serialize)]
pub struct FailItem {
    pub path: String,
    pub reason: String,
}

#[derive(Serialize)]
pub struct SyncReport {
    pub moved: usize,
    pub failed: Vec<FailItem>,
    pub folders_created: Vec<String>,
    pub undone: usize,
    pub skipped_conflict: usize,
}

#[derive(Serialize)]
pub struct RealignReport {
    /// 接管文件夹里一共扫到多少个文件
    pub candidates: usize,
    /// 实际挪了位置的有多少个
    pub moved: usize,
}

#[derive(Serialize)]
pub struct ManagedFolder {
    pub name: String,
    pub path: String,
    pub count: usize,
}

/// `managed` 的键是规范化（全小写）路径，直接取 `file_name()` 会把「PDF文档」显示成
/// 「pdf文档」。这里回磁盘读一次真实目录名 —— 只有 6 个文件夹，代价可忽略。
fn real_dir_name(key: &str) -> String {
    let p = PathBuf::from(key);
    let fallback = p
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| key.to_string());
    let parent = match p.parent() {
        Some(x) => x,
        None => return fallback,
    };
    let want = persistence::normalize_key(key);
    if let Ok(rd) = std::fs::read_dir(parent) {
        for e in rd.flatten() {
            if persistence::normalize_key(&e.path().to_string_lossy()) == want {
                return e.file_name().to_string_lossy().to_string();
            }
        }
    }
    fallback
}

#[derive(Serialize)]
pub struct SyncStatus {
    pub enabled: bool,
    pub desktop: String,
    pub managed: Vec<ManagedFolder>,
    pub batches: usize,
    pub last_run_ms: u64,
    pub can_undo: bool,
    /// 最后一批的逐项记录，供前端在「撤销」确认框里列全受影响文件
    pub last_batch: Vec<MoveRecord>,
}

impl SyncReport {
    fn empty() -> Self {
        SyncReport {
            moved: 0,
            failed: Vec::new(),
            folders_created: Vec::new(),
            undone: 0,
            skipped_conflict: 0,
        }
    }
}

/* ---------------- 本地读写（原子写，与 persistence.rs 同策略） ---------------- */

fn state_path() -> PathBuf {
    persistence::data_dir().join(STATE_FILE)
}

fn state_load() -> SyncState {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn state_save(st: &SyncState) -> Result<(), String> {
    let p = state_path();
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let data = serde_json::to_vec_pretty(st).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
    Ok(())
}

fn overrides_load() -> Overrides {
    std::fs::read_to_string(persistence::data_dir().join("categories.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn overrides_save(ov: &Overrides) -> Result<(), String> {
    let p = persistence::data_dir().join("categories.json");
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let data = serde_json::to_vec_pretty(ov).map_err(|e| e.to_string())?;
    let tmp = p.with_extension("json.tmp");
    std::fs::write(&tmp, data).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())?;
    Ok(())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn guard_enter() -> bool {
    BUSY
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
}

fn guard_leave() {
    BUSY.store(false, Ordering::SeqCst);
}

fn current_opts(min_age_ms: u64) -> SyncOptions {
    let s = persistence::load_settings();
    SyncOptions {
        include_shortcuts: s.sync_include_shortcuts,
        include_folders: s.sync_include_folders,
        min_age_ms,
    }
}

/// 自动同步的「稳定」判据：一个文件必须**连续被观察到** 15 秒才动它。
///
/// 为什么不用文件 mtime：从别处复制到桌面的文件会保留原 mtime（往往是几天前），
/// 只看 mtime 会在下一轮 5 秒扫描里就把刚拖到桌面、还想用的文件搬走。
fn stable_set(plan: &[PlanItem]) -> HashSet<String> {
    fn seen() -> &'static Mutex<HashMap<String, u64>> {
        SEEN.get_or_init(|| Mutex::new(HashMap::new()))
    }
    let now = now_ms();
    let current: HashSet<String> = plan
        .iter()
        .map(|it| persistence::normalize_key(&it.path))
        .collect();
    let mut map = match seen().lock() {
        Ok(g) => g,
        Err(_) => return HashSet::new(),
    };
    map.retain(|k, _| current.contains(k));
    for k in &current {
        map.entry(k.clone()).or_insert(now);
    }
    current
        .into_iter()
        .filter(|k| {
            now.saturating_sub(*map.get(k).unwrap_or(&now)) >= WATCH_MIN_AGE_MS
        })
        .collect()
}

/* ---------------- 工具 ---------------- */

fn safe_folder_name(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            out.push('_');
        } else {
            out.push(c);
        }
    }
    let t = out.trim().trim_end_matches('.').to_string();
    if t.is_empty() {
        "未命名分类".into()
    } else {
        t
    }
}

/// 分类 id → 目标文件夹路径。只算路径，不创建。
/// 同名目录若不是本功能接管的，一律改名避开 —— 绝不往用户自己的目录里塞文件。
fn folder_for(
    cat_id: &str,
    cat_name: &str,
    desktop: &Path,
    state: &SyncState,
    cache: &mut HashMap<String, PathBuf>,
) -> PathBuf {
    if let Some(p) = cache.get(cat_id) {
        return p.clone();
    }
    for (k, v) in &state.managed {
        if v == cat_id {
            let p = PathBuf::from(k);
            if p.is_dir() {
                cache.insert(cat_id.into(), p.clone());
                return p;
            }
        }
    }
    let base = safe_folder_name(cat_name);
    let mut candidate = desktop.join(&base);
    let mut n = 0usize;
    while candidate.exists() {
        n += 1;
        let name = if n == 1 {
            format!("{base}（整理）")
        } else {
            format!("{base}（整理 {n}）")
        };
        candidate = desktop.join(name);
    }
    cache.insert(cat_id.into(), candidate.clone());
    candidate
}

/// 目标重名不覆盖：自动加 " (2)" 后缀
fn unique_dest(folder: &Path, name: &str) -> String {
    let mut candidate = name.to_string();
    let mut n = 1usize;
    while folder.join(&candidate).exists() {
        let p = Path::new(name);
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or(name);
        let ext = p
            .extension()
            .and_then(|s| s.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        n += 1;
        candidate = format!("{stem} ({n}){ext}");
    }
    candidate
}

/// 与前端 App.tsx 的 `effectiveCategory` 保持一致：手动归类 > 自动分类
fn effective_category(
    path: &Path,
    name_lower: &str,
    ext: &str,
    is_dir: bool,
    target_is_dir: bool,
    ov: &Overrides,
    cats: &[CategoryInfo],
) -> (String, String, String) {
    let key = persistence::normalize_key(&path.to_string_lossy());
    if let Some(cid) = ov.map.get(&key) {
        if let Some(c) = cats.iter().find(|c| &c.id == cid) {
            return (c.id.clone(), c.name.clone(), c.color.clone());
        }
    }
    classify::classify(name_lower, ext, is_dir, target_is_dir)
}

fn ext_of(path: &Path, is_dir: bool) -> String {
    if is_dir {
        String::new()
    } else {
        path.extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
            .unwrap_or_default()
    }
}

fn target_is_folder(path: &Path, is_dir: bool, ext: &str) -> bool {
    if is_dir || (ext != ".lnk" && ext != ".url") {
        return false;
    }
    match crate::lnk::resolve(&path.to_string_lossy()) {
        Some(info) => info
            .target
            .as_ref()
            .map(|t| Path::new(t).is_dir())
            .unwrap_or(false),
        None => false,
    }
}

fn is_filtered(path: &Path, name_lower: &str, filters: &[String]) -> bool {
    // 0x2 = FILE_ATTRIBUTE_HIDDEN, 0x4 = FILE_ATTRIBUTE_SYSTEM（与 scan.rs 一致）
    let attrs = scan::file_attrs(path);
    attrs & 0x2 != 0 || attrs & 0x4 != 0 || filters.iter().any(|f| f == name_lower)
}

/* ---------------- 预览：纯只读，不创建任何东西 ---------------- */

fn build_plan(opts: &SyncOptions) -> Result<(PathBuf, Vec<PlanItem>, Vec<SkipItem>), String> {
    let desktop = PathBuf::from(
        scan::known_folder_desktop().ok_or_else(|| "无法获取用户桌面路径".to_string())?,
    );
    // 只管用户桌面。公共桌面属于所有用户、常需管理员权限，保持只读。
    let state = state_load();
    let ov = overrides_load();
    let cats = classify::list_categories();
    let filters = classify::filter_names();
    let mut cache: HashMap<String, PathBuf> = HashMap::new();
    let now = now_ms();
    let mut items: Vec<PlanItem> = Vec::new();
    let mut skipped: Vec<SkipItem> = Vec::new();

    let rd = std::fs::read_dir(&desktop).map_err(|e| format!("读取桌面失败：{e}"))?;
    for e in rd.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let name_lower = name.to_lowercase();

        if is_filtered(&path, &name_lower, &filters) {
            skipped.push(SkipItem {
                name,
                reason: "隐藏 / 系统 / 过滤名单".into(),
            });
            continue;
        }
        if state
            .managed
            .contains_key(&persistence::normalize_key(&path.to_string_lossy()))
        {
            skipped.push(SkipItem {
                name,
                reason: "分类文件夹（由同步接管）".into(),
            });
            continue;
        }

        let is_dir = path.is_dir();
        let ext = ext_of(&path, is_dir);
        let (_, modified_ms) = scan::meta_of(&path);
        if opts.min_age_ms > 0 && now.saturating_sub(modified_ms) < opts.min_age_ms {
            skipped.push(SkipItem {
                name,
                reason: "文件刚写入，等待稳定".into(),
            });
            continue;
        }

        let key = persistence::normalize_key(&path.to_string_lossy());
        if ov.map.get(&key).map(|c| c.as_str()) == Some(LOOSE_ID) {
            skipped.push(SkipItem {
                name,
                reason: "已标记为「不分类」".into(),
            });
            continue;
        }

        let is_shortcut = ext == ".lnk" || ext == ".url";
        // 两个选项都关时快捷方式一律不动。此时**不解析 .lnk 目标**，
        // 省掉自动同步每轮几十次 IShellLink COM 调用。
        if is_shortcut && !opts.include_shortcuts && !opts.include_folders {
            skipped.push(SkipItem {
                name,
                reason: "快捷方式（默认留在桌面）".into(),
            });
            continue;
        }
        let target_is_dir = target_is_folder(&path, is_dir, &ext);

        // 默认最保守：快捷方式和已有文件夹都留在桌面原位。
        // 40 个常用软件快捷方式全收进一个文件夹，桌面是干净了，但每次开软件多一次点击。
        if (is_dir || target_is_dir) && !opts.include_folders {
            skipped.push(SkipItem {
                name,
                reason: "已有文件夹 / 指向文件夹的快捷方式（默认原位保留）".into(),
            });
            continue;
        }
        if is_shortcut && !target_is_dir && !opts.include_shortcuts {
            skipped.push(SkipItem {
                name,
                reason: "快捷方式（默认留在桌面）".into(),
            });
            continue;
        }

        let (cid, cname, _) =
            effective_category(&path, &name_lower, &ext, is_dir, target_is_dir, &ov, &cats);
        let folder = folder_for(&cid, &cname, &desktop, &state, &mut cache);
        let dest_name = unique_dest(&folder, &name);
        items.push(PlanItem {
            name,
            path: path.to_string_lossy().to_string(),
            category: cid,
            category_name: cname,
            dest_folder: folder.to_string_lossy().to_string(),
            dest_name,
        });
    }
    Ok((desktop, items, skipped))
}

/* ---------------- 执行 ---------------- */

fn apply_core(
    opts: &SyncOptions,
    allowed: Option<&HashSet<String>>,
) -> Result<SyncReport, String> {
    let (_, plan, _) = build_plan(opts)?;
    let plan: Vec<PlanItem> = match allowed {
        Some(set) => plan
            .into_iter()
            .filter(|it| set.contains(&persistence::normalize_key(&it.path)))
            .collect(),
        None => plan,
    };
    execute_plan(plan)
}

fn execute_plan(plan: Vec<PlanItem>) -> Result<SyncReport, String> {
    let mut state = state_load();
    let mut ov = overrides_load();
    let mut ov_dirty = false;
    let mut report = SyncReport::empty();
    if plan.is_empty() {
        return Ok(report);
    }

    // ① 先创建并登记分类文件夹。**先落盘再动文件**：中途崩溃也能找回记录、能撤销。
    let mut ready: HashMap<String, String> = HashMap::new();
    for it in &plan {
        if ready.contains_key(&it.dest_folder) {
            continue;
        }
        let p = PathBuf::from(&it.dest_folder);
        if !p.exists() {
            if let Err(e) = std::fs::create_dir(&p) {
                report.failed.push(FailItem {
                    path: it.path.clone(),
                    reason: format!("创建分类文件夹失败（已跳过该项）：{e}"),
                });
                continue;
            }
            report.folders_created.push(it.dest_folder.clone());
        }
        state.managed.insert(
            persistence::normalize_key(&it.dest_folder),
            it.category.clone(),
        );
        ready.insert(it.dest_folder.clone(), it.category.clone());
    }
    state_save(&state)?;

    // ② 逐项移动。同盘 rename 即可；绝不覆盖、绝不删除。
    let mut batch = SyncBatch {
        at_ms: now_ms(),
        moves: Vec::new(),
    };
    for it in &plan {
        if !ready.contains_key(&it.dest_folder) {
            continue;
        }
        let src = PathBuf::from(&it.path);
        if !src.exists() {
            report.skipped_conflict += 1;
            continue;
        }
        let folder = PathBuf::from(&it.dest_folder);
        // 移动前再查一次重名：预览之后到执行之间可能有新文件落进目标文件夹
        let dst = folder.join(unique_dest(&folder, &it.name));
        match std::fs::rename(&src, &dst) {
            Ok(()) => {
                report.moved += 1;
                persistence::log_op(&format!(
                    "SYNC MOVE OK src={} dst={}",
                    it.path,
                    dst.to_string_lossy()
                ));
                // 路径变了，手动归类记录必须跟着迁移，否则重启后会丢
                let old_key = persistence::normalize_key(&it.path);
                if let Some(cid) = ov.map.remove(&old_key) {
                    ov.map
                        .insert(persistence::normalize_key(&dst.to_string_lossy()), cid);
                    ov_dirty = true;
                }
                batch.moves.push(MoveRecord {
                    from: it.path.clone(),
                    to: dst.to_string_lossy().to_string(),
                });
            }
            Err(e) => {
                let why = format!("移动失败（源文件未改动）：{e}");
                persistence::log_op(&format!(
                    "SYNC MOVE FAIL src={} dst={} reason={}",
                    it.path,
                    dst.to_string_lossy(),
                    why
                ));
                report.failed.push(FailItem {
                    path: it.path.clone(),
                    reason: why,
                });
            }
        }
    }

    if !batch.moves.is_empty() {
        state.history.push(batch);
        if state.history.len() > 20 {
            state.history.remove(0);
        }
    }
    state.last_run_ms = now_ms();
    state_save(&state)?;
    if ov_dirty {
        overrides_save(&ov)?;
    }
    Ok(report)
}

/* ---------------- 撤销上一批 ---------------- */

fn undo_core() -> Result<SyncReport, String> {
    let mut state = state_load();
    let batch = state
        .history
        .pop()
        .ok_or_else(|| "没有可撤销的整理批次".to_string())?;
    let desktop = PathBuf::from(
        scan::known_folder_desktop().ok_or_else(|| "无法获取用户桌面路径".to_string())?,
    );
    let mut ov = overrides_load();
    let mut ov_dirty = false;
    let mut report = SyncReport::empty();

    for m in &batch.moves {
        let src = PathBuf::from(&m.to);
        if !src.exists() {
            report.failed.push(FailItem {
                path: m.to.clone(),
                reason: "文件已不在记录位置（可能被手动移走）".into(),
            });
            continue;
        }
        let base = Path::new(&m.from)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        if base.is_empty() {
            continue;
        }
        let dst = desktop.join(unique_dest(&desktop, &base));
        match std::fs::rename(&src, &dst) {
            Ok(()) => {
                report.undone += 1;
                persistence::log_op(&format!(
                    "SYNC UNDO OK src={} dst={}",
                    m.to,
                    dst.to_string_lossy()
                ));
                let old_key = persistence::normalize_key(&m.to);
                if let Some(cid) = ov.map.remove(&old_key) {
                    ov.map
                        .insert(persistence::normalize_key(&dst.to_string_lossy()), cid);
                    ov_dirty = true;
                }
            }
            Err(e) => {
                let why = format!("移回桌面失败：{e}");
                persistence::log_op(&format!(
                    "SYNC UNDO FAIL src={} dst={} reason={}",
                    m.to,
                    dst.to_string_lossy(),
                    why
                ));
                report.failed.push(FailItem {
                    path: m.to.clone(),
                    reason: why,
                });
            }
        }
    }

    // 只删「本功能接管且已经空了」的分类文件夹；非空的一律保留，绝不递归删除
    let mut emptied: Vec<String> = Vec::new();
    for k in state.managed.keys() {
        let p = PathBuf::from(k);
        let is_empty = p
            .is_dir()
            && std::fs::read_dir(&p)
                .map(|mut r| r.next().is_none())
                .unwrap_or(false);
        if is_empty && std::fs::remove_dir(&p).is_ok() {
            emptied.push(k.clone());
        }
    }
    for k in emptied {
        state.managed.remove(&k);
    }
    state_save(&state)?;
    if ov_dirty {
        overrides_save(&ov)?;
    }
    Ok(report)
}

/* ---------------- 扫描收尾：把归档后的文件还原成 Item ---------------- */

/// 由 scan::scan_desktop() 在返回前调用。
/// 没有任何接管文件夹时立刻返回 —— 默认状态下对原扫描结果零影响。
pub fn expand_managed(result: &mut ScanResult) {
    let state = state_load();
    if state.managed.is_empty() {
        return;
    }
    let ov = overrides_load();
    let cats = classify::list_categories();
    let filters = classify::filter_names();
    let mut extra: Vec<Item> = Vec::new();

    result.items.retain(|it| {
        let key = persistence::normalize_key(&it.path);
        if !state.managed.contains_key(&key) {
            return true;
        }
        // 分类文件夹本身不再作为「文件夹」项出现在磁贴里，展开它的一层内容
        if let Ok(rd) = std::fs::read_dir(&it.path) {
            for e in rd.flatten() {
                let p = e.path();
                let name = e.file_name().to_string_lossy().to_string();
                let name_lower = name.to_lowercase();
                if is_filtered(&p, &name_lower, &filters) {
                    continue;
                }
                let is_dir = p.is_dir();
                let ext = ext_of(&p, is_dir);
                let (size, modified_ms) = scan::meta_of(&p);
                let target_is_dir = target_is_folder(&p, is_dir, &ext);
                let (cid, cname, ccolor) = effective_category(
                    &p,
                    &name_lower,
                    &ext,
                    is_dir,
                    target_is_dir,
                    &ov,
                    &cats,
                );
                extra.push(Item {
                    name,
                    path: p.to_string_lossy().to_string(),
                    is_dir,
                    ext,
                    size,
                    modified_ms,
                    source_root: "user".into(),
                    category: cid,
                    category_name: cname,
                    category_color: ccolor,
                });
            }
        }
        false
    });
    result.items.extend(extra);

    // 统计跟着 items 走，否则界面上的数量会对不上
    result.stats.shown = result.items.len();
    result.stats.folders = result.items.iter().filter(|i| i.is_dir).count();
    result.stats.files = result.items.len() - result.stats.folders;
    result.stats.lnk = result
        .items
        .iter()
        .filter(|i| i.category == "shortcut")
        .count();
}

/* ---------------- 命令 ---------------- */

#[tauri::command]
pub fn sync_status() -> SyncStatus {
    let state = state_load();
    let desktop = scan::known_folder_desktop().unwrap_or_default();
    let mut managed: Vec<ManagedFolder> = state
        .managed
        .keys()
        .map(|k| {
            let p = PathBuf::from(k);
            ManagedFolder {
                name: real_dir_name(k),
                path: k.clone(),
                count: std::fs::read_dir(&p).map(|r| r.count()).unwrap_or(0),
            }
        })
        .collect();
    managed.sort_by(|a, b| a.name.cmp(&b.name));
    SyncStatus {
        enabled: persistence::load_settings().sync_enabled,
        desktop,
        managed,
        batches: state.history.len(),
        last_run_ms: state.last_run_ms,
        can_undo: !state.history.is_empty(),
        last_batch: state
            .history
            .last()
            .map(|b| b.moves.clone())
            .unwrap_or_default(),
    }
}

/// 预览计划的唯一实现：GUI 的 `sync_preview` 与 CLI 的 `--sync-preview` 共用，
/// 避免两条入口对「会新建哪些文件夹」给出不同答案。
fn make_plan(opts: &SyncOptions) -> Result<SyncPlan, String> {
    let (desktop, items, skipped) = build_plan(opts)?;
    let mut new_folders: Vec<String> = Vec::new();
    for it in &items {
        if !Path::new(&it.dest_folder).exists() && !new_folders.contains(&it.dest_folder) {
            new_folders.push(it.dest_folder.clone());
        }
    }
    new_folders.sort();
    Ok(SyncPlan {
        desktop: desktop.to_string_lossy().to_string(),
        items,
        skipped,
        new_folders,
    })
}

#[tauri::command]
pub fn sync_preview(opts: SyncOptions) -> Result<SyncPlan, String> {
    make_plan(&opts)
}

#[tauri::command]
pub fn sync_apply(
    app: tauri::AppHandle,
    opts: SyncOptions,
    confirmed: bool,
) -> Result<SyncReport, String> {
    if !confirmed {
        return Err("未确认，已取消整理（真实文件未改动）".into());
    }
    if !guard_enter() {
        return Err("上一次整理尚未结束，请稍候".into());
    }
    // 后端不信任前端传来的路径清单：只收选项，自己重新算一遍计划
    let r = apply_core(&opts, None);
    guard_leave();
    if let Ok(rep) = &r {
        if rep.moved > 0 || rep.undone > 0 {
            let _ = tauri::Emitter::emit(&app, "do-rescan", ());
        }
    }
    r
}

#[tauri::command]
pub fn sync_undo(app: tauri::AppHandle) -> Result<SyncReport, String> {
    if !guard_enter() {
        return Err("上一次整理尚未结束，请稍候".into());
    }
    let r = undo_core();
    guard_leave();
    if let Ok(rep) = &r {
        if rep.moved > 0 || rep.undone > 0 {
            let _ = tauri::Emitter::emit(&app, "do-rescan", ());
        }
    }
    r
}

/// 自动同步：应用运行时每 5 秒检查一次桌面顶层。
/// 开关关闭时线程仍在但什么都不做（开销可忽略），避免频繁创建/销毁线程。
pub fn spawn_watcher(app: tauri::AppHandle) {
    let _ = std::thread::Builder::new()
        .name("desktop-sync".into())
        .spawn(move || {
            // 失败退避表：规范化路径 → (连续失败次数, 下次允许重试的时刻)。
            //
            // 原来一个被占用的文件会让本循环**每 5 秒重试一次、永不停止**：
            // 实测 fileops.log 三分钟就刷出几百条一模一样的
            // `SYNC MOVE FAIL … reason=另一个程序正在使用此文件 (os error 32)`，
            // 日志按 2MB 轮转也顶不住，而且每轮都白跑一遍文件系统调用。
            // 现在按 5s → 15s → 1min → 5min → 10min 退避（封顶 10 分钟），
            // 文件解锁后最多等 10 分钟仍会被搬走，不影响最终一致性。
            let mut backoff: HashMap<String, (u32, std::time::Instant)> = HashMap::new();

            loop {
                std::thread::sleep(WATCH_INTERVAL);
                if !persistence::load_settings().sync_enabled || !guard_enter() {
                    continue;
                }
                let now = std::time::Instant::now();
                let opts = current_opts(0);
                // 本轮真正尝试过的路径：用来判断退避记录该清还是该留
                let mut attempted: HashSet<String> = HashSet::new();
                // 只扫一次桌面：先筛出「连续静置 15 秒」的项，再执行移动
                let result = build_plan(&opts).and_then(|(_, plan, _)| {
                    let stable = stable_set(&plan);
                    let filtered: Vec<PlanItem> = plan
                        .into_iter()
                        .filter(|it| stable.contains(&persistence::normalize_key(&it.path)))
                        // 还在退避期内的先跳过
                        .filter(|it| match backoff.get(&persistence::normalize_key(&it.path)) {
                            Some((_, until)) => *until <= now,
                            None => true,
                        })
                        .collect();
                    for it in &filtered {
                        attempted.insert(persistence::normalize_key(&it.path));
                    }
                    execute_plan(filtered)
                });

                if let Ok(r) = &result {
                    let failed_keys: HashSet<String> = r
                        .failed
                        .iter()
                        .map(|f| persistence::normalize_key(&f.path))
                        .collect();
                    for f in &r.failed {
                        let key = persistence::normalize_key(&f.path);
                        let n = backoff.get(&key).map(|(n, _)| *n).unwrap_or(0) + 1;
                        backoff.insert(key, (n, now + backoff_delay(n)));
                    }
                    // 只清「本轮真试过、而且没失败」的项；被退避挡住的要原样保留
                    backoff.retain(|k, _| !attempted.contains(k) || failed_keys.contains(k));
                    // 表不能无限长
                    if backoff.len() > 200 {
                        backoff.retain(|_, (_, until)| *until > now);
                    }
                }

                match result {
                    Ok(r) if r.moved > 0 || !r.failed.is_empty() => {
                        persistence::log_app(&format!(
                            "sync: auto moved={} failed={}",
                            r.moved,
                            r.failed.len()
                        ));
                        // 前端已监听 do-rescan，同步完立刻刷新磁贴
                        let _ = tauri::Emitter::emit(&app, "do-rescan", ());
                    }
                    Ok(_) => {}
                    Err(e) => {
                        persistence::log_warn(&format!("sync: auto 失败 {e}"));
                    }
                }
                guard_leave();
            }
        });
}

/// 连续失败 n 次后的重试间隔（秒）。
///
/// 第一次失败仍按原节奏 5 秒后重试 —— 占用通常是一次性的（杀毒扫描、预览生成），
/// 立刻重试有较大概率成功；再往后才拉长，避免给日志和文件系统添堵。
fn backoff_delay(n: u32) -> Duration {
    match n {
        0 | 1 => Duration::from_secs(5),
        2 => Duration::from_secs(15),
        3 => Duration::from_secs(60),
        4 => Duration::from_secs(300),
        _ => Duration::from_secs(600),
    }
}

/* ---------------- 反向同步：应用里改了分类 → 真实桌面跟着走 ---------------- */

/// 由 `persistence::set_override(s)` 在落盘后调用。
///
/// 单向整理（桌面 → 分类文件夹）只能保证「整理那一刻」一致。用户在应用里把文件
/// 从一个磁贴拖到另一个磁贴后，真实文件还躺在原来的分类文件夹里，磁贴和桌面就对不上了。
/// 这里补上另一条腿：文件**已经在接管文件夹里**时，按新分类把它挪到对应文件夹；
/// 标为「不分类」的则移回桌面顶层。
///
/// 生效条件：`managed` 非空，即用户**主动执行过整理**。没整理过就一个字节都不动
/// —— 默认状态下这条分支在第一次判断就返回，与「默认关闭时零行为」一致。
pub fn rebalance_paths(paths: &[String]) -> usize {
    if paths.is_empty() {
        return 0;
    }
    let mut state = state_load();
    if state.managed.is_empty() {
        return 0;
    }
    let desktop = match scan::known_folder_desktop() {
        Some(d) => PathBuf::from(d),
        None => return 0,
    };
    // 与自动同步共用一把锁：整理 / 撤销进行中时直接放弃，避免把文件搬乱
    if !guard_enter() {
        return 0;
    }
    let ov = overrides_load();
    let mut ov2 = ov.clone();
    let mut ov_dirty = false;
    let cats = classify::list_categories();
    let mut cache: HashMap<String, PathBuf> = HashMap::new();
    let mut moved = 0usize;

    for p in paths {
        let src = PathBuf::from(p);
        if !src.exists() {
            continue;
        }
        let parent = match src.parent() {
            Some(x) => x.to_path_buf(),
            None => continue,
        };
        let parent_key = persistence::normalize_key(&parent.to_string_lossy());
        // 只处理「已经在接管文件夹里」的文件；桌面顶层的交给自动同步
        if !state.managed.contains_key(&parent_key) {
            continue;
        }
        let name = src
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        if name.is_empty() {
            continue;
        }
        let name_lower = name.to_lowercase();
        let is_dir = src.is_dir();
        let ext = ext_of(&src, is_dir);
        let target_is_dir = target_is_folder(&src, is_dir, &ext);
        let (cid, cname, _) = effective_category(
            &src, &name_lower, &ext, is_dir, target_is_dir, &ov, &cats,
        );
        // 「不分类」= 用户明确要求它单独放，移回桌面顶层，而不是建一个「不分类」文件夹
        let folder = if cid == LOOSE_ID {
            desktop.clone()
        } else {
            folder_for(&cid, &cname, &desktop, &state, &mut cache)
        };
        if persistence::normalize_key(&folder.to_string_lossy()) == parent_key {
            continue;
        }
        if !folder.exists() {
            if std::fs::create_dir(&folder).is_err() {
                continue;
            }
            state
                .managed
                .insert(persistence::normalize_key(&folder.to_string_lossy()), cid.clone());
        }
        let dst = folder.join(unique_dest(&folder, &name));
        match std::fs::rename(&src, &dst) {
            Ok(()) => {
                moved += 1;
                persistence::log_op(&format!(
                    "SYNC REBALANCE OK src={} dst={}",
                    p,
                    dst.to_string_lossy()
                ));
                let old_key = persistence::normalize_key(p);
                if let Some(c) = ov2.map.remove(&old_key) {
                    ov2.map
                        .insert(persistence::normalize_key(&dst.to_string_lossy()), c);
                    ov_dirty = true;
                }
            }
            Err(e) => persistence::log_op(&format!(
                "SYNC REBALANCE FAIL src={} dst={} reason={}",
                p,
                dst.to_string_lossy(),
                e
            )),
        }
    }

    if moved > 0 {
        let _ = state_save(&state);
        if ov_dirty {
            let _ = overrides_save(&ov2);
        }
    }
    guard_leave();
    moved
}

/* ---------------- 无界面 CLI（同一套逻辑，供脚本 / 排障驱动） ----------------
 *
 * 为什么需要：release 版是 `windows_subsystem = "windows"`，从命令行跑没有控制台，
 * println 会被丢弃。所以结果统一落到 `logs\sync-cli.json`（带 mode / ok / error），
 * 调用方读文件判断成败；有控制台时顺带打印一份。
 *
 * 三个入口与 GUI 按钮一一对应：
 *   --sync-preview  ① 预览   → 只读，不建目录、不动文件
 *   --sync-apply    ② 执行   → 必须带 --yes，否则直接拒绝
 *   --sync-undo     ③ 撤销
 */

fn cli_opts(with_shortcuts: Option<bool>, with_folders: Option<bool>) -> SyncOptions {
    let s = persistence::load_settings();
    SyncOptions {
        include_shortcuts: with_shortcuts.unwrap_or(s.sync_include_shortcuts),
        include_folders: with_folders.unwrap_or(s.sync_include_folders),
        min_age_ms: 0,
    }
}

fn cli_emit(v: serde_json::Value) {
    let p = persistence::data_dir().join("logs").join("sync-cli.json");
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let body = serde_json::to_string_pretty(&v).unwrap_or_default();
    let _ = std::fs::write(&p, &body);
    println!("{body}");
}

fn cli_fail(mode: &str, err: String) -> i32 {
    persistence::log_warn(&format!("sync-cli {mode} 失败：{err}"));
    cli_emit(serde_json::json!({ "ok": false, "mode": mode, "error": err }));
    2
}

pub fn cli_status() -> i32 {
    persistence::init_categories();
    let st = sync_status();
    cli_emit(serde_json::json!({
        "ok": true,
        "mode": "status",
        "status": serde_json::to_value(&st).unwrap_or_default(),
    }));
    0
}

pub fn cli_preview(with_shortcuts: Option<bool>, with_folders: Option<bool>) -> i32 {
    // CLI 不走 run()，必须自己把自定义分类灌进分类器，否则 .pdf 会被算成「文档」而不是用户建的「PDF文档」
    persistence::init_categories();
    let opts = cli_opts(with_shortcuts, with_folders);
    match make_plan(&opts) {
        Ok(plan) => {
            cli_emit(serde_json::json!({
                "ok": true,
                "mode": "preview",
                "options": {
                    "include_shortcuts": opts.include_shortcuts,
                    "include_folders": opts.include_folders,
                },
                "plan": serde_json::to_value(&plan).unwrap_or_default(),
            }));
            0
        }
        Err(e) => cli_fail("preview", e),
    }
}

pub fn cli_apply(with_shortcuts: Option<bool>, with_folders: Option<bool>, confirmed: bool) -> i32 {
    if !confirmed {
        return cli_fail("apply", "未确认，已取消整理（真实文件未改动）".into());
    }
    persistence::init_categories();
    if !guard_enter() {
        return cli_fail("apply", "上一次整理尚未结束，请稍候".into());
    }
    let opts = cli_opts(with_shortcuts, with_folders);
    let r = apply_core(&opts, None);
    guard_leave();
    match r {
        Ok(rep) => {
            persistence::log_app(&format!(
                "sync-cli apply: moved={} failed={} folders={}",
                rep.moved,
                rep.failed.len(),
                rep.folders_created.len()
            ));
            cli_emit(serde_json::json!({
                "ok": true,
                "mode": "apply",
                "report": serde_json::to_value(&rep).unwrap_or_default(),
            }));
            0
        }
        Err(e) => cli_fail("apply", e),
    }
}

pub fn cli_undo() -> i32 {
    if !guard_enter() {
        return cli_fail("undo", "上一次整理尚未结束，请稍候".into());
    }
    let r = undo_core();
    guard_leave();
    match r {
        Ok(rep) => {
            persistence::log_app(&format!(
                "sync-cli undo: undone={} failed={}",
                rep.undone,
                rep.failed.len()
            ));
            cli_emit(serde_json::json!({
                "ok": true,
                "mode": "undo",
                "report": serde_json::to_value(&rep).unwrap_or_default(),
            }));
            0
        }
        Err(e) => cli_fail("undo", e),
    }
}

/// 按**当前**分类把接管文件夹里的文件全部重新归位。
///
/// 用途：改过分类规则 / 在应用里改过手动归类之后，让真实桌面立刻对齐，
/// 等价于「重新同步一次」。只动接管文件夹内部，不碰桌面顶层和用户自己的目录。
fn realign_core() -> Result<RealignReport, String> {
    let state = state_load();
    if state.managed.is_empty() {
        return Ok(RealignReport {
            candidates: 0,
            moved: 0,
        });
    }
    let mut paths: Vec<String> = Vec::new();
    for k in state.managed.keys() {
        if let Ok(rd) = std::fs::read_dir(k) {
            for e in rd.flatten() {
                paths.push(e.path().to_string_lossy().to_string());
            }
        }
    }
    let candidates = paths.len();
    let moved = rebalance_paths(&paths);
    Ok(RealignReport { candidates, moved })
}

/// 设置面板「④ 重新归位」：改完分类后一键让真实桌面跟上
#[tauri::command]
pub fn sync_realign(app: tauri::AppHandle) -> Result<RealignReport, String> {
    let r = realign_core()?;
    if r.moved > 0 {
        let _ = tauri::Emitter::emit(&app, "do-rescan", ());
    }
    Ok(r)
}

pub fn cli_realign() -> i32 {
    persistence::init_categories();
    match realign_core() {
        Ok(r) => {
            persistence::log_app(&format!(
                "sync-cli realign: candidates={} moved={}",
                r.candidates, r.moved
            ));
            cli_emit(serde_json::json!({
                "ok": true, "mode": "realign",
                "candidates": r.candidates, "moved": r.moved,
            }));
            0
        }
        Err(e) => cli_fail("realign", e),
    }
}
