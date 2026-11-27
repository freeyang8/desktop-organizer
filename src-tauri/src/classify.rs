// 分类规则引擎：内置规则表 → 扩展名 / 文件名关键词 / 正则 三种匹配
// 优先级：用户自定义 > 内置映射 > 其他（第一版规则表编译期内嵌，运行时可编辑留待 Phase 1）

use serde::{Deserialize, Serialize};
use std::sync::{OnceLock, RwLock};

const RULES_JSON: &str = include_str!("../../rules/default-rules.json");

#[derive(Deserialize)]
struct RulesFile {
    categories: Vec<Category>,
    fallback: Fallback,
    filter: FilterSection,
}

#[derive(Deserialize)]
struct Category {
    id: String,
    name: String,
    color: String,
    #[serde(rename = "match")]
    m: MatchRule,
}

#[derive(Deserialize, Default)]
struct MatchRule {
    #[serde(default)]
    ext: Vec<String>,
    #[serde(default)]
    keyword: Vec<String>,
    /// 正则匹配规则（Phase 0 仅解析并保留，实际匹配在 Phase 1 接入）
    #[serde(default)]
    #[allow(dead_code)]
    regex: Vec<String>,
    #[serde(default, rename = "isDir")]
    is_dir: bool,
}

#[derive(Deserialize)]
struct Fallback {
    id: String,
    name: String,
    color: String,
}

#[derive(Deserialize)]
struct FilterSection {
    #[serde(default)]
    names: Vec<String>,
}

#[derive(Serialize, Clone)]
pub struct CategoryInfo {
    pub id: String,
    pub name: String,
    pub color: String,
    pub ext: Vec<String>,
    /// builtin | custom | loose —— 前端据此决定能否编辑/删除
    pub kind: String,
    /// 自定义分类的关键词规则（前端回显用）
    pub keyword: Vec<String>,
    /// 自定义分类是否匹配文件夹
    pub is_dir: bool,
}

/// 用户自定义分类（持久化在 categories.json 的 custom 字段）
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct CustomCategory {
    pub id: String,
    pub name: String,
    #[serde(default = "default_custom_color")]
    pub color: String,
    /// 扩展名（含点，小写），如 ".pdf"
    #[serde(default)]
    pub ext: Vec<String>,
    /// 文件名关键词（不区分大小写）
    #[serde(default)]
    pub keyword: Vec<String>,
    #[serde(default)]
    pub is_dir: bool,
}

fn default_custom_color() -> String {
    "#6366f1".into()
}

/// 「不分类」伪分类：**不参与自动分类**，只作为手动归类的目标。
///
/// 语义：归到它的文件 = 用户明确要求「**不分类**」→ 以独立图标留在桌面上，
/// 并且**豁免自动分类**（否则下次扫描又被规则收走了）。
/// 把它放进任一分类 = 重新纳入分类（「需要分类」）。
///
/// id 保持 `__loose__` 不变，保证已有用户数据（categories.json 里的 override）继续有效。
pub const LOOSE_ID: &str = "__loose__";
pub const LOOSE_NAME: &str = "不分类";
pub const LOOSE_COLOR: &str = "#64748b";

static CUSTOM: OnceLock<RwLock<Vec<CustomCategory>>> = OnceLock::new();

fn custom_store() -> &'static RwLock<Vec<CustomCategory>> {
    CUSTOM.get_or_init(|| RwLock::new(Vec::new()))
}

/// 由持久化层在启动 / 保存后调用，把自定义分类灌进分类器
pub fn set_custom(list: Vec<CustomCategory>) {
    if let Ok(mut g) = custom_store().write() {
        *g = list;
    }
}

pub fn custom_list() -> Vec<CustomCategory> {
    custom_store()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

struct Engine {
    cats: Vec<Category>,
    fallback: (String, String, String),
    filter: Vec<String>,
}

fn engine() -> &'static Engine {
    static E: OnceLock<Engine> = OnceLock::new();
    E.get_or_init(|| {
        let parsed: RulesFile =
            serde_json::from_str(RULES_JSON).expect("default-rules.json 解析失败");
        Engine {
            cats: parsed.categories,
            fallback: (
                parsed.fallback.id,
                parsed.fallback.name,
                parsed.fallback.color,
            ),
            filter: parsed
                .filter
                .names
                .into_iter()
                .map(|s| s.to_lowercase())
                .collect(),
        }
    })
}

pub fn filter_names() -> Vec<String> {
    engine().filter.clone()
}

/// 返回 (id, 名称, 颜色)
///
/// `target_is_dir`：`.lnk` / `.url` 指向的是**文件夹**时，用户视角它就是文件夹，
/// 应当归入「文件夹」而不是「快捷方式」。
/// 注意：规则表里 `shortcut` 排在第一位且按扩展名命中，所以这个判断必须**在循环之前**做。
pub fn classify(
    name_lower: &str,
    ext: &str,
    is_dir: bool,
    target_is_dir: bool,
) -> (String, String, String) {
    let e = engine();

    // ① 用户自定义分类优先级最高
    if let Ok(custom) = custom_store().read() {
        for c in custom.iter() {
            if c.is_dir && is_dir {
                return (c.id.clone(), c.name.clone(), c.color.clone());
            }
            if !c.ext.is_empty()
                && !ext.is_empty()
                && c.ext.iter().any(|x| x.eq_ignore_ascii_case(ext))
            {
                return (c.id.clone(), c.name.clone(), c.color.clone());
            }
            if c.keyword
                .iter()
                .any(|k| !k.is_empty() && name_lower.contains(&k.to_lowercase()))
            {
                return (c.id.clone(), c.name.clone(), c.color.clone());
            }
        }
    }

    // ② 指向文件夹的快捷方式按文件夹处理
    if target_is_dir {
        if let Some(c) = e.cats.iter().find(|c| c.m.is_dir) {
            return (c.id.clone(), c.name.clone(), c.color.clone());
        }
    }

    // ③ 内置规则表（先到先得）
    for c in &e.cats {
        if c.m.is_dir && is_dir {
            return (c.id.clone(), c.name.clone(), c.color.clone());
        }
        if !c.m.ext.is_empty() && !ext.is_empty() && c.m.ext.iter().any(|x| x == ext) {
            return (c.id.clone(), c.name.clone(), c.color.clone());
        }
        if c
            .m
            .keyword
            .iter()
            .any(|k| !k.is_empty() && name_lower.contains(&k.to_lowercase()))
        {
            return (c.id.clone(), c.name.clone(), c.color.clone());
        }
    }
    (
        e.fallback.0.clone(),
        e.fallback.1.clone(),
        e.fallback.2.clone(),
    )
}

#[tauri::command]
pub fn list_categories() -> Vec<CategoryInfo> {
    let mut out: Vec<CategoryInfo> = engine()
        .cats
        .iter()
        .map(|c| CategoryInfo {
            id: c.id.clone(),
            name: c.name.clone(),
            color: c.color.clone(),
            ext: c.m.ext.clone(),
            kind: "builtin".into(),
            keyword: c.m.keyword.clone(),
            is_dir: c.m.is_dir,
        })
        .collect();
    // 自定义分类（可编辑/删除）
    for c in custom_list() {
        out.push(CategoryInfo {
            id: c.id,
            name: c.name,
            color: c.color,
            ext: c.ext,
            kind: "custom".into(),
            keyword: c.keyword,
            is_dir: c.is_dir,
        });
    }
    // 「单独放置」伪分类：只作为手动归类目标，不参与自动分类
    out.push(CategoryInfo {
        id: LOOSE_ID.into(),
        name: LOOSE_NAME.into(),
        color: LOOSE_COLOR.into(),
        ext: vec![],
        kind: "loose".into(),
        keyword: vec![],
        is_dir: false,
    });
    out
}

