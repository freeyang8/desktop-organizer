import { invoke } from "@tauri-apps/api/core";
import type {
  AppState,
  CategoryInfo,
  EnvInfo,
  IconPayload,
  LnkInfo,
  OpReport,
  RenameResult,
  ScanResult,
  Settings,
  SyncOptions,
  SyncPlan,
  SyncRealignReport,
  SyncReport,
  SyncStatus,
  WallpaperInfo,
} from "./types";

export const api = {
  envInfo: () => invoke<EnvInfo>("env_info"),
  appPaths: () =>
    invoke<{
      data_dir: string;
      settings: string;
      categories: string;
      icon_cache: string;
      logs: string;
    }>("app_paths"),
  scanDesktop: () => invoke<ScanResult>("scan_desktop"),
  listCategories: () => invoke<CategoryInfo[]>("list_categories"),
  getIcon: (path: string, size = 64) =>
    invoke<IconPayload | null>("get_icon", { path, size }),
  prewarmIcons: (paths: string[], size = 64) =>
    invoke<number>("prewarm_icons", { paths, size }),
  lnkInfo: (path: string) => invoke<LnkInfo | null>("lnk_info", { path }),
  wallpaperInfo: () => invoke<WallpaperInfo>("wallpaper_info"),

  loadState: () => invoke<AppState>("load_state"),
  saveSettings: (settings: Settings) =>
    invoke<void>("save_settings", { settings }),
  recycleBinInfo: () => invoke<import("./types").RecycleBinInfo>("recycle_bin_info"),
  openRecycleBin: () => invoke<void>("open_recycle_bin"),
  saveCategory: (cat: import("./types").CustomCategory) =>
    invoke<import("./types").CustomCategory[]>("save_category", { cat }),
  deleteCategory: (id: string) =>
    invoke<import("./types").CustomCategory[]>("delete_category", { id }),
  setOverride: (path: string, category: string | null) =>
    invoke<number>("set_override", { path, category }),
  setOverrides: (paths: string[], category: string | null) =>
    invoke<number>("set_overrides", { paths, category }),
  dropOverride: (path: string) => invoke<void>("drop_override", { path }),

  /* ---- 真实桌面同步 ---- */
  syncStatus: () => invoke<SyncStatus>("sync_status"),
  syncPreview: (opts: SyncOptions) => invoke<SyncPlan>("sync_preview", { opts }),
  syncApply: (opts: SyncOptions, confirmed: boolean) =>
    invoke<SyncReport>("sync_apply", { opts, confirmed }),
  syncUndo: () => invoke<SyncReport>("sync_undo"),
  syncRealign: () => invoke<SyncRealignReport>("sync_realign"),

  clearIconCache: () => invoke<number>("clear_icon_cache"),
  iconCacheStats: () => invoke<[number, number]>("icon_cache_stats"),

  renameFile: (path: string, newName: string) =>
    invoke<RenameResult>("rename_file", { path, newName }),
  setAutostart: (enabled: boolean) =>
    invoke<boolean>("set_autostart", { enabled }),
  autostartEnabled: () => invoke<boolean>("autostart_enabled"),

  hideWindow: () => invoke<void>("hide_window"),
  showWindow: () => invoke<void>("show_window"),

  // 走后端 ShellExecuteW：opener 插件有路径白名单，会拒掉桌面上的任意路径
  openFile: (path: string) => invoke<void>("fs_open_path", { path }),
  revealFile: (path: string) => invoke<void>("fs_reveal_path", { path }),

  /* ---- 桌面嵌入 ---- */
  attachToDesktop: () =>
    invoke<{
      attached: boolean;
      host: string;
      icons_hidden: boolean;
      hit_test: [number, number, boolean][];
      client: [number, number];
      fit_iters: number;
      note: string;
    }>("attach_to_desktop"),
  detachFromDesktop: () => invoke<void>("detach_from_desktop"),
  refitDesktop: () =>
    invoke<{
      changed: boolean;
      client: [number, number];
      expected: [number, number];
      hit_test: [number, number, boolean][];
    }>("refit_desktop"),
  desktopWatchdog: () => invoke<boolean>("desktop_watchdog"),
  desktopHeartbeat: () => invoke<void>("desktop_heartbeat"),
  desktopWorkArea: () =>
    invoke<[number, number, number, number]>("desktop_work_area"),
  setDesktopIconsVisible: (visible: boolean) =>
    invoke<boolean>("set_desktop_icons_visible", { visible }),
  openWindowsSettings: (page: string) =>
    invoke<void>("open_windows_settings", { page }),
  refreshDesktop: () => invoke<void>("refresh_desktop"),

  /* ---- 文件操作 ---- */
  fsMove: (paths: string[], destDir: string) =>
    invoke<OpReport>("fs_move", { paths, destDir }),
  fsCopy: (paths: string[], destDir: string) =>
    invoke<OpReport>("fs_copy", { paths, destDir }),
  fsDelete: (paths: string[]) => invoke<OpReport>("fs_delete", { paths }),
  fsNewFolder: (dir: string, name?: string) =>
    invoke<string>("fs_new_folder", { dir, name: name ?? null }),
  fsNewTextFile: (dir: string, name?: string) =>
    invoke<string>("fs_new_text_file", { dir, name: name ?? null }),
  fsProperties: (path: string) => invoke<void>("fs_properties", { path }),
  fsOpenWith: (path: string) => invoke<void>("fs_open_with", { path }),

  clipboardSetFiles: (paths: string[], cut: boolean) =>
    invoke<number>("clipboard_set_files", { paths, cut }),
  clipboardGetFiles: () =>
    invoke<{ paths: string[]; cut: boolean } | null>("clipboard_get_files"),
};

