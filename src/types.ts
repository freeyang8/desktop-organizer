export type Item = {
  name: string;
  path: string;
  is_dir: boolean;
  ext: string;
  size: number;
  modified_ms: number;
  source_root: string;
  category: string;
  category_name: string;
  category_color: string;
};

export type RootInfo = { tag: string; path: string; raw: number };

/**
 * 回收站入口（嵌入桌面时整个图标层被隐藏，回收站也随之消失，必须自带入口）。
 * 刻意不含项目数：`SHQueryRecycleBinW` 实测会长时间卡死。
 */
export type RecycleBinInfo = {
  name: string;
  shell_path: string;
};

export type ScanStats = {
  raw: number;
  filtered: number;
  shown: number;
  folders: number;
  files: number;
  lnk: number;
};

export type ScanResult = {
  roots: RootInfo[];
  items: Item[];
  stats: ScanStats;
  filter_names: string[];
};

export type CategoryKind = "builtin" | "custom" | "loose";

export type CategoryInfo = {
  id: string;
  name: string;
  color: string;
  ext: string[];
  kind: CategoryKind;
  keyword: string[];
  is_dir: boolean;
};

/** 用户自定义分类（可新建 / 编辑 / 删除） */
export type CustomCategory = {
  id: string;
  name: string;
  color: string;
  ext: string[];
  keyword: string[];
  is_dir: boolean;
};

/** 「单独放置」伪分类：归到它的文件以独立图标显示，不收进分类 */
export const LOOSE_ID = "__loose__";

export type IconPayload = {
  source: string;
  width: number;
  height: number;
  png_base64: string;
  cached: boolean;
};

export type ThemeMode = "auto" | "light" | "dark";

export type Settings = {
  theme: ThemeMode;
  hotkey: string;
  autostart: boolean;
  hide_on_blur: boolean;
  icon_size: number;
  include_public_desktop: boolean;
  /** 真实桌面同步（可选功能，默认全部关闭） */
  sync_enabled: boolean;
  sync_include_shortcuts: boolean;
  sync_include_folders: boolean;
};

export type AppState = {
  settings: Settings;
  overrides: Record<string, string>;
  custom_categories: CustomCategory[];
};

export type WallpaperInfo = {
  path: string | null;
  brightness: number | null;
  tone: "light" | "dark";
  source: string;
  error: string | null;
};

export type LnkInfo = {
  target: string | null;
  args: string | null;
  working_dir: string | null;
  icon_path: string | null;
  icon_index: number;
  icon_source: string | null;
};

export type RenameResult = {
  old_path: string;
  new_path: string;
  name: string;
};

export type EnvInfo = {
  os: string;
  arch: string;
  cpu_threads: number;
  mem_total_mb: number;
  app_version: string;
  is_windows: boolean;
};

/** 一个「可视化大文件夹」磁贴的数据 */
export type Group = {
  id: string;
  name: string;
  color: string;
  items: Item[];
};

export type OpReport = {
  op: string;
  ok: string[];
  failed: { path: string; reason: string }[];
};

/* ---- 真实桌面同步（可选功能） ---- */

export type SyncOptions = {
  include_shortcuts: boolean;
  include_folders: boolean;
  min_age_ms: number;
};

export type SyncPlanItem = {
  name: string;
  path: string;
  category: string;
  category_name: string;
  dest_folder: string;
  dest_name: string;
};

export type SyncSkipItem = { name: string; reason: string };

export type SyncPlan = {
  desktop: string;
  items: SyncPlanItem[];
  skipped: SyncSkipItem[];
  new_folders: string[];
};

export type SyncFailItem = { path: string; reason: string };

export type SyncReport = {
  moved: number;
  failed: SyncFailItem[];
  folders_created: string[];
  undone: number;
  skipped_conflict: number;
};

export type SyncManagedFolder = { name: string; path: string; count: number };
export type SyncStatus = {
  enabled: boolean;
  desktop: string;
  managed: SyncManagedFolder[];
  batches: number;
  last_run_ms: number;
  can_undo: boolean;
  last_batch: { from: string; to: string }[];
};

/** 「重新归位」结果：接管文件夹里共扫到 candidates 个，实际挪动 moved 个 */
export type SyncRealignReport = { candidates: number; moved: number };

export type ViewMode = "tiles" | "flat";
export type SortBy = "name" | "size" | "type" | "mtime";
