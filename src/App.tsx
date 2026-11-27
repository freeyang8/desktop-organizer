import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { listen } from "@tauri-apps/api/event";
import { api } from "./api";
import { beginInternalDrag, endInternalDrag, readDragPaths } from "./dnd";
import type {
  CategoryInfo,
  EnvInfo,
  Group,
  Item,
  ScanResult,
  Settings,
  SortBy,
  ViewMode,
  WallpaperInfo,
  CustomCategory,
  RecycleBinInfo,
} from "./types";
import { LOOSE_ID } from "./types";
import { matches, normalizeKey } from "./ui";
import { setExternalFileDrag } from "./drag";
import FolderTile from "./components/FolderTile";
import FolderPanel from "./components/FolderPanel";
import PopupMenu, { type MenuNode } from "./components/PopupMenu";
import SettingsPanel from "./components/SettingsPanel";
import CategoryDialog from "./components/CategoryDialog";
import { report } from "./boot";
import { diagSet } from "./diag";
import "./App.css";

const DEFAULT_SETTINGS: Settings = {
  theme: "auto",
  hotkey: "Ctrl+Alt+D",
  autostart: false,
  hide_on_blur: false,
  icon_size: 64,
  include_public_desktop: true,
  // 真实桌面同步默认全关：不勾选就绝不动磁盘上的真实文件
  sync_enabled: false,
  sync_include_shortcuts: false,
  sync_include_folders: false,
};

type ExpandState = { id: string; rect: DOMRect } | null;
type MenuState =
  | { kind: "desktop"; x: number; y: number }
  | { kind: "item"; x: number; y: number; item: Item }
  | { kind: "recycle"; x: number; y: number }
  | null;
type DialogState =
  | { kind: "rename"; item: Item; text: string; err?: string }
  | { kind: "confirm"; title: string; message: string; ok: string; danger?: boolean; run: () => void }
  | { kind: "new"; isDir: boolean; text: string; err?: string }
  | null;

function withTimeout<T>(p: Promise<T>, ms: number): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const t = window.setTimeout(() => reject(new Error("timeout")), ms);
    p.then(
      (v) => {
        window.clearTimeout(t);
        resolve(v);
      },
      (e) => {
        window.clearTimeout(t);
        reject(e);
      },
    );
  });
}

const SORT_LABEL: Record<SortBy, string> = {
  name: "名称",
  size: "大小",
  type: "类型",
  mtime: "修改日期",
};

export default function App() {
  const [env, setEnv] = useState<EnvInfo | null>(null);
  const [categories, setCategories] = useState<CategoryInfo[]>([]);
  const [scan, setScan] = useState<ScanResult | null>(null);
  const [settings, setSettings] = useState<Settings>(DEFAULT_SETTINGS);
  const [overrides, setOverrides] = useState<Record<string, string>>({});
  const [wallpaper, setWallpaper] = useState<WallpaperInfo | null>(null);
  const [dataDir, setDataDir] = useState("");
  const [cacheStats, setCacheStats] = useState<[number, number]>([0, 0]);

  const [icons, setIcons] = useState<Record<string, string>>({});
  const [iconProgress, setIconProgress] = useState({ done: 0, total: 0 });
  // 图标的镜像引用：rescan 要判断「哪些图标已经有了」，而 setState 是异步的，
  // 光靠 icons 读不到刚写入的那批，所以用 ref 做单一数据源
  const iconsRef = useRef<Record<string, string>>({});
  const applyIcons = useCallback((next: Record<string, string>) => {
    iconsRef.current = next;
    setIcons(next);
  }, []);
  const mergeIcons = useCallback((batch: Record<string, string>) => {
    const next = { ...iconsRef.current, ...batch };
    iconsRef.current = next;
    setIcons(next);
  }, []);

  const [viewMode, setViewMode] = useState<ViewMode>("tiles");
  const [sortBy, setSortBy] = useState<SortBy>("name");
  const [sortAsc, setSortAsc] = useState(true);

  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [marquee, setMarquee] = useState<{ x0: number; y0: number; x1: number; y1: number } | null>(null);

  const [query, setQuery] = useState("");
  const [expand, setExpand] = useState<ExpandState>(null);
  const [menu, setMenu] = useState<MenuState>(null);
  const [settingsOpen, setSettingsOpen] = useState(false);
  /** 分类编辑对话框：null=关闭；{cat:null}=新建；{cat:{...}}=编辑 */
  const [catDialog, setCatDialog] = useState<{ cat: CustomCategory | null } | null>(null);
  /** 回收站信息：嵌入桌面时图标层被隐藏，必须自带入口 */
  const [recycle, setRecycle] = useState<RecycleBinInfo | null>(null);
  const [dialog, setDialog] = useState<DialogState>(null);
  const [busy, setBusy] = useState(false);
  const [toast, setToast] = useState<string | null>(null);
  const [embed, setEmbed] = useState<{ attached: boolean; note: string } | null>(null);
  const [dockOn, setDockOn] = useState(true);

  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const selectedRef = useRef(selected);
  selectedRef.current = selected;
  const scanRef = useRef(scan);
  scanRef.current = scan;

  const surfaceRef = useRef<HTMLDivElement>(null);
  const appWindow = useMemo(() => getCurrentWindow(), []);

  const flash = useCallback((msg: string) => {
    setToast(msg);
    window.setTimeout(() => setToast((t) => (t === msg ? null : t)), 2800);
  }, []);

  /* ---------------- 初始化 ---------------- */
  useEffect(() => {
    (async () => {
      try {
        const e = await api.envInfo();
        const cats = await api.listCategories();
        const st = await api.loadState();
        const paths = await api.appPaths();
        report(`init ok: cats=${cats.length} theme=${st.settings.theme}`);
        diagSet("cats", cats.length);
        setEnv(e);
        setCategories(cats);
        setSettings({ ...DEFAULT_SETTINGS, ...st.settings });
        setOverrides(st.overrides ?? {});
        setDataDir(paths.data_dir);
        api.iconCacheStats().then(setCacheStats).catch(() => {});
      } catch (err) {
        report(`init failed: ${String(err)}`);
        flash(`初始化失败：${String(err)}`);
      }
    })();
  }, [flash]);

  /* ---------------- 壁纸（非阻塞） ---------------- */
  useEffect(() => {
    if (!env) return;
    api
      .wallpaperInfo()
      .then(setWallpaper)
      .catch(() => {});
  }, [env]);

  /* ---------------- 主题 ---------------- */
  const resolvedTheme: "light" | "dark" = useMemo(() => {
    if (settings.theme !== "auto") return settings.theme;
    return wallpaper?.tone === "light" ? "light" : "dark";
  }, [settings.theme, wallpaper]);

  useEffect(() => {
    document.body.dataset.theme = resolvedTheme;
    document.body.dataset.tone = wallpaper?.tone ?? "dark";
  }, [resolvedTheme, wallpaper]);

  /* ---------------- 嵌入桌面 ---------------- */
  const doAttach = useCallback(
    async (silent = false) => {
      try {
        const r = await api.attachToDesktop();
        const hits = r.hit_test.filter((p) => p[2]).length;
        const allHit = hits === r.hit_test.length;
        setEmbed({
          attached: r.attached,
          note: allHit
            ? r.note
            : `⚠️ 命中自检 ${hits}/${r.hit_test.length}，可能点不动 —— 建议切回窗口模式`,
        });
        report(
          `desktop: attach attached=${r.attached} host=${r.host} client=${r.client} fit=${r.fit_iters} hit=${hits}/${r.hit_test.length}`,
        );
        if (!silent) flash(allHit ? r.note : `嵌入完成但命中自检 ${hits}/${r.hit_test.length}，可能点不动`);
        // 心跳：让后端知道前端还活着（前端若被冻结，后端会自动退出嵌入）
        void api.desktopHeartbeat().catch(() => {});
        // 直接重排一次（不用定时器：后台窗口的定时器会被系统节流甚至冻结）
        if (allHit) void doRefitRef.current?.();
      } catch (err) {
        setEmbed({ attached: false, note: String(err) });
        report(`desktop: attach failed ${String(err)}`);
        if (!silent) flash(`嵌入桌面失败：${String(err)}`);
      }
    },
    [flash],
  );

  const doDetach = useCallback(async () => {
    try {
      await api.detachFromDesktop();
      setEmbed({ attached: false, note: "已切回窗口模式（桌面图标已恢复）" });
      flash("已切回窗口模式（桌面图标已恢复）");
    } catch (err) {
      flash(`切换失败：${String(err)}`);
    }
  }, [flash]);

  // 幂等重排（防重入）：resize 会触发 refit，refit 又会触发 resize，必须加守卫
  const refittingRef = useRef(false);
  const doRefitRef = useRef<() => Promise<void>>(async () => {});
  const doRefit = useCallback(async () => {
    if (refittingRef.current) return;
    refittingRef.current = true;
    try {
      const r = await api.refitDesktop();
      const hits = r.hit_test.filter((p) => p[2]).length;
      // 无条件上报：这也是「嵌入后前端是否还活着」的存活探针
      report(
        `desktop: refit ok changed=${r.changed} client=${r.client} hit=${hits}/${r.hit_test.length}`,
      );
    } catch {
      /* 未嵌入时忽略 */
    } finally {
      window.setTimeout(() => {
        refittingRef.current = false;
      }, 400);
    }
  }, []);
  doRefitRef.current = doRefit;

  // 自动嵌入（P0-1 完成后恢复）
  useEffect(() => {
    if (!env) return;
    doAttach(true);
  }, [env, doAttach]);

  // resize → 幂等重排
  useEffect(() => {
    if (!embed?.attached) return;
    const onResize = () => doRefit();
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, [embed?.attached, doRefit]);

  // 看门狗：宿主失效（Explorer 重启）时提示重新嵌入；同时持续心跳
  useEffect(() => {
    if (!embed?.attached) return;
    const beat = window.setInterval(() => {
      void api.desktopHeartbeat().catch(() => {});
    }, 5000);
    const t = window.setInterval(async () => {
      try {
        const ok = await api.desktopWatchdog();
        if (!ok) {
          setEmbed({ attached: false, note: "桌面宿主已失效（Explorer 可能已重启）" });
          flash("桌面宿主已失效，请点「嵌入桌面」重新嵌入");
        }
      } catch {
        /* ignore */
      }
    }, 10000);
    return () => {
      window.clearInterval(beat);
      window.clearInterval(t);
    };
  }, [embed?.attached, flash]);

  /* ---------------- 扫描 + 图标 ---------------- */
  const loadIcons = useCallback(
    async (items: Item[], size: number, total = items.length, baseDone = 0) => {
      setIconProgress({ done: baseDone, total });
      api.prewarmIcons(items.map((i) => i.path), size).catch(() => {});
      const queue = [...items];
      let done = 0;

      // 图标是「一张一张回来」的，原来每回来一张就
      //   setIcons(prev => ({ ...prev, [path]: uri }))
      // 74 张图标 = 74 次全量浅拷贝（O(n²)）+ 74 次整个网格重渲染 + 74 次进度条重渲染。
      // 现在先攒进本地 buffer，按帧批量提交，一帧最多合并几十张。
      const pending: Record<string, string> = {};
      let raf = 0;
      const flush = () => {
        if (raf) {
          cancelAnimationFrame(raf);
          raf = 0;
        }
        const keys = Object.keys(pending);
        if (keys.length) {
          const batch = { ...pending };
          for (const k of keys) delete pending[k];
          mergeIcons(batch);
        }
        setIconProgress({ done: baseDone + done, total });
      };
      const schedule = () => {
        if (raf) return;
        raf = requestAnimationFrame(flush);
      };

      const workers = Array.from({ length: 6 }, async () => {
        while (queue.length) {
          const it = queue.shift();
          if (!it) break;
          try {
            const p = await withTimeout(api.getIcon(it.path, size), 8000);
            if (p) pending[it.path] = `data:image/png;base64,${p.png_base64}`;
          } catch {
            /* 保留兜底字形 */
          }
          done += 1;
          schedule();
          diagSet("icons", `${baseDone + done}/${total}`);
        }
      });
      await Promise.all(workers);
      flush();
    },
    [mergeIcons],
  );

  const rescan = useCallback(
    async (silent = false) => {
      if (!silent) setBusy(true);
      report("scan: start");
      try {
        const r = await api.scanDesktop();
        setScan(r);
        setSelected(new Set());
        report(`scan ok: shown=${r.stats.shown} items=${r.items.length}`);
        diagSet("items", r.items.length);

        // 图标按路径复用。
        // 原来每次 rescan 都 `setIcons({})` 再全量重拉：一次「移动 / 删除 / 重命名」
        // 就是 74 次 IPC + 74 次磁盘读 + base64 编码 + 整屏重绘，图标还要闪一下。
        // 现在静默重扫（文件操作后触发）只补新增的图标；手动刷新（F5）仍然全量重来，
        // 保证缩略图内容真的变了时能拿到新的。
        const keep = silent ? iconsRef.current : {};
        const nextIcons: Record<string, string> = {};
        const missing: Item[] = [];
        for (const it of r.items) {
          const cached = keep[it.path];
          if (cached) nextIcons[it.path] = cached;
          else missing.push(it);
        }
        applyIcons(nextIcons);

        if (missing.length) {
          await loadIcons(
            missing,
            settingsRef.current.icon_size,
            r.items.length,
            Object.keys(nextIcons).length,
          );
        } else {
          setIconProgress({ done: r.items.length, total: r.items.length });
        }
      } catch (err) {
        report(`scan failed: ${String(err)}`);
        flash(`扫描失败：${String(err)}`);
      } finally {
        setBusy(false);
      }
    },
    [flash, loadIcons, applyIcons],
  );

  useEffect(() => {
    rescan(true);
  }, [rescan]);

  /* ---------------- 托盘 / 热键事件 ---------------- */
  useEffect(() => {
    const unsubs: Array<() => void> = [];
    listen("do-rescan", () => rescan(false)).then((u) => unsubs.push(u));
    listen("open-settings", () => setSettingsOpen(true)).then((u) => unsubs.push(u));
    // 后端判定嵌入已失效（Shell 重启 / 卡死）并已恢复系统桌面图标
    listen<string>("embed-lost", (e) => {
      setEmbed({
        attached: false,
        note: `嵌入已失效（${e.payload}），系统桌面图标已恢复`,
      });
      flash("嵌入已失效，系统桌面图标已恢复；可点「嵌入桌面」重试");
    }).then((u) => unsubs.push(u));
    // 后端在 Explorer 回来后自动重新附着成功
    listen<string>("embed-restored", () => {
      setEmbed({ attached: true, note: "Shell 已恢复，已自动重新嵌入桌面" });
      flash("Shell 已恢复，已自动重新嵌入");
      void rescan(false);
    }).then((u) => unsubs.push(u));
    // 睡眠/亮屏恢复：WebView2 常出现「窗口在但画面不更新」的假死，
    // 后端已经抖过窗口，这里再强制一次重排 + 重新扫描，确保画面是最新的。
    listen("system-resumed", () => {
      void document.body.offsetHeight; // 强制 reflow
      window.dispatchEvent(new Event("resize"));
      void rescan(false);
    }).then((u) => unsubs.push(u));
    return () => unsubs.forEach((u) => u());
  }, [rescan, flash]);

  /* ---------------- 失焦 / Esc ---------------- */
  useEffect(() => {
    let un: (() => void) | undefined;
    appWindow
      .onFocusChanged(({ payload: focused }) => {
        // ★ 必须走后端的 hide_window：它会先把系统桌面图标恢复回来。
        //   直接 appWindow.hide() 在「嵌入桌面」态下会把窗口藏起来却留着被隐藏的
        //   桌面图标 —— 用户看到的是空桌面；而且后端的 WINDOW_HIDDEN 没置位，
        //   托盘/热键的「显示」会变成再隐藏一次，窗口就再也叫不出来了。
        if (!focused && settingsRef.current.hide_on_blur) {
          void api.hideWindow().catch(() => {});
        }
      })
      .then((u) => (un = u));
    return () => un?.();
  }, [appWindow]);

  /* ---------------- 派生数据 ---------------- */
  const desktopDir = useMemo(
    () => scan?.roots.find((r) => r.tag === "user")?.path ?? "",
    [scan],
  );

  const effectiveCategory = useCallback(
    (it: Item) => overrides[normalizeKey(it.path)] ?? it.category,
    [overrides],
  );

  const catById = useMemo(() => {
    const m = new Map<string, CategoryInfo>();
    for (const c of categories) m.set(c.id, c);
    return m;
  }, [categories]);

  const orderedItems: Item[] = useMemo(() => {
    if (!scan) return [];
    const list = scan.items.filter((it) => matches(it, query));
    const dir = sortAsc ? 1 : -1;
    const catName = (it: Item) => catById.get(effectiveCategory(it))?.name ?? it.category_name;
    return [...list].sort((a, b) => {
      let r = 0;
      switch (sortBy) {
        case "size":
          r = (a.is_dir ? -1 : a.size) - (b.is_dir ? -1 : b.size);
          break;
        case "type":
          r = a.ext.localeCompare(b.ext) || a.name.localeCompare(b.name, "zh");
          break;
        case "mtime":
          r = a.modified_ms - b.modified_ms;
          break;
        default:
          r = a.name.localeCompare(b.name, "zh");
      }
      if (r === 0) r = catName(a).localeCompare(catName(b), "zh");
      return r * dir;
    });
  }, [scan, query, sortBy, sortAsc, catById, effectiveCategory]);

  const groups: Group[] = useMemo(() => {
    const m = new Map<string, Group>();
    for (const it of orderedItems) {
      const cid = effectiveCategory(it);
      // 「单独放置」不进磁贴，改为独立图标显示
      if (cid === LOOSE_ID) continue;
      const meta = catById.get(cid);
      const g =
        m.get(cid) ??
        ({
          id: cid,
          name: meta?.name ?? it.category_name,
          color: meta?.color ?? it.category_color,
          items: [],
        } as Group);
      g.items.push(it);
      m.set(cid, g);
    }
    return [...m.values()].sort((a, b) => b.items.length - a.items.length);
  }, [orderedItems, effectiveCategory, catById]);

  useEffect(() => {
    let alive = true;
    api
      .recycleBinInfo()
      .then((r) => {
        if (alive) setRecycle(r);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [scan]);

  const expandedGroup = useMemo(
    () => (expand ? groups.find((g) => g.id === expand.id) ?? null : null),
    [expand, groups],
  );

  /** 单独放置的项：以独立图标直接摆在桌面上 */
  const looseItems = useMemo(
    () => orderedItems.filter((it) => effectiveCategory(it) === LOOSE_ID),
    [orderedItems, effectiveCategory],
  );

  /** 可编辑的自定义分类 */
  const customCats = useMemo(() => categories.filter((c) => c.kind === "custom"), [categories]);


  /* ---------------- 选择 ---------------- */
  const clearSelection = useCallback(() => setSelected(new Set()), []);

  const selectItem = useCallback(
    (item: Item, e: { ctrlKey: boolean; shiftKey: boolean; metaKey: boolean }) => {
      const multi = e.ctrlKey || e.metaKey;
      if (e.shiftKey) {
        const list = orderedItems.map((i) => i.path);
        const anchor = [...selectedRef.current][0] ?? item.path;
        const a = list.indexOf(anchor);
        const b = list.indexOf(item.path);
        if (a >= 0 && b >= 0) {
          const [s, t] = a < b ? [a, b] : [b, a];
          setSelected(new Set(list.slice(s, t + 1)));
          return;
        }
      }
      if (multi) {
        setSelected((prev) => {
          const next = new Set(prev);
          if (next.has(item.path)) next.delete(item.path);
          else next.add(item.path);
          return next;
        });
        return;
      }
      setSelected(new Set([item.path]));
    },
    [orderedItems],
  );

  const selectedItems = useMemo(
    () => orderedItems.filter((i) => selected.has(i.path)),
    [orderedItems, selected],
  );

  /* ---------------- 框选 ---------------- */
  const onSurfaceMouseDown = useCallback(
    (e: React.MouseEvent) => {
      if (e.button !== 0) return;
      if ((e.target as HTMLElement).closest("[data-path]")) return;
      setMenu(null);
      if (!e.ctrlKey && !e.metaKey) clearSelection();
      const x0 = e.clientX;
      const y0 = e.clientY;
      setMarquee({ x0, y0, x1: x0, y1: y0 });

      const onMove = (ev: MouseEvent) => {
        setMarquee({ x0, y0, x1: ev.clientX, y1: ev.clientY });
        const el = surfaceRef.current;
        if (!el) return;
        const left = Math.min(x0, ev.clientX);
        const right = Math.max(x0, ev.clientX);
        const top = Math.min(y0, ev.clientY);
        const bottom = Math.max(y0, ev.clientY);
        const hits: string[] = [];
        el.querySelectorAll<HTMLElement>("[data-path]").forEach((node) => {
          const r = node.getBoundingClientRect();
          if (r.right >= left && r.left <= right && r.bottom >= top && r.top <= bottom) {
            const p = node.dataset.path;
            if (p) hits.push(p);
          }
        });
        setSelected(new Set(hits));
      };
      const onUp = () => {
        setMarquee(null);
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    },
    [clearSelection],
  );

  /* ---------------- 操作 ---------------- */
  const openItem = useCallback(
    async (item: Item) => {
      try {
        await api.openFile(item.path);
      } catch (err) {
        flash(`打开失败：${String(err)}`);
      }
    },
    [flash],
  );

  const moveItemsTo = useCallback(
    async (paths: string[], destDir: string) => {
      try {
        const r = await api.fsMove(paths, destDir);
        if (r.failed.length) {
          flash(`移动完成：成功 ${r.ok.length}，失败 ${r.failed.length}（${r.failed[0].reason}）`);
        } else {
          flash(`已移动 ${r.ok.length} 项到「${destDir.split("\\").pop()}」`);
        }
        await rescan(true);
      } catch (err) {
        flash(`移动失败：${String(err)}`);
      }
    },
    [flash, rescan],
  );

  const reloadCategories = useCallback(async () => {
    try {
      setCategories(await api.listCategories());
    } catch {
      /* ignore */
    }
  }, []);

  const onSaveCategory = useCallback(
    async (cat: CustomCategory) => {
      try {
        await api.saveCategory(cat);
        await reloadCategories();
        setCatDialog(null);
        flash(`分类「${cat.name}」已保存`);
        void rescan();
      } catch (err) {
        flash(`保存分类失败：${String(err)}`);
      }
    },
    [reloadCategories, flash, rescan],
  );

  const onDeleteCategory = useCallback(
    async (id: string) => {
      try {
        await api.deleteCategory(id);
        await reloadCategories();
        setCatDialog(null);
        flash("分类已删除（指向它的手动归类已一并清理）");
        void rescan();
      } catch (err) {
        flash(`删除分类失败：${String(err)}`);
      }
    },
    [reloadCategories, flash, rescan],
  );

  const setOverrideMany = useCallback(
    async (paths: string[], categoryId: string) => {
      if (!paths.length) return;
      try {
        // 批量：一次 IPC + 一次落盘。原来逐个 await，74 项就是 74 次全量写盘
        await api.setOverrides(paths, categoryId);
        setOverrides((prev) => {
          const next = { ...prev };
          for (const p of paths) next[normalizeKey(p)] = categoryId;
          return next;
        });
        flash(`已归类 ${paths.length} 项（只改应用数据，不动真实文件）`);
      } catch (err) {
        flash(`归类失败：${String(err)}`);
      }
    },
    [flash],
  );

  const resetOverride = useCallback(
    async (item: Item) => {
      try {
        await api.dropOverride(item.path);
        setOverrides((prev) => {
          const next = { ...prev };
          delete next[normalizeKey(item.path)];
          return next;
        });
        flash("已恢复自动分类");
      } catch (err) {
        flash(`操作失败：${String(err)}`);
      }
    },
    [flash],
  );

  const copyToClipboard = useCallback(
    async (cut: boolean) => {
      const paths = [...selectedRef.current];
      if (!paths.length) {
        flash("没有选中任何文件");
        return;
      }
      try {
        await api.clipboardSetFiles(paths, cut);
        flash(`已${cut ? "剪切" : "复制"} ${paths.length} 项`);
      } catch (err) {
        flash(`写入剪贴板失败：${String(err)}`);
      }
    },
    [flash],
  );

  const pasteHere = useCallback(async () => {
    try {
      const clip = await api.clipboardGetFiles();
      if (!clip || !clip.paths.length) {
        flash("剪贴板里没有文件");
        return;
      }
      const dest = desktopDir;
      const r = clip.cut ? await api.fsMove(clip.paths, dest) : await api.fsCopy(clip.paths, dest);
      flash(
        r.failed.length
          ? `粘贴完成：成功 ${r.ok.length}，失败 ${r.failed.length}（${r.failed[0].reason}）`
          : `已粘贴 ${r.ok.length} 项到桌面`,
      );
      await rescan(true);
    } catch (err) {
      flash(`粘贴失败：${String(err)}`);
    }
  }, [desktopDir, flash, rescan]);

  const askDelete = useCallback(() => {
    const paths = [...selectedRef.current];
    if (!paths.length) {
      flash("没有选中任何文件");
      return;
    }
    const names = paths.map((p) => p.split("\\").pop()).slice(0, 3).join("、");
    setDialog({
      kind: "confirm",
      title: "删除到回收站",
      message: `将把 ${paths.length} 项移入回收站（可还原）：${names}${paths.length > 3 ? " 等" : ""}`,
      ok: "移入回收站",
      danger: true,
      run: async () => {
        try {
          const r = await api.fsDelete(paths);
          flash(
            r.failed.length
              ? `删除完成：成功 ${r.ok.length}，失败 ${r.failed.length}（${r.failed[0].reason}）`
              : `已移入回收站 ${r.ok.length} 项`,
          );
          await rescan(true);
        } catch (err) {
          flash(`删除失败：${String(err)}`);
        }
      },
    });
  }, [flash, rescan]);

  const askRename = useCallback((item: Item) => {
    setDialog({
      kind: "rename",
      item,
      text: item.name.replace(/\.[^.]+$/, ""),
    });
  }, []);

  const doRename = useCallback(async () => {
    if (!dialog || dialog.kind !== "rename") return;
    try {
      const r = await api.renameFile(dialog.item.path, dialog.text);
      await api.dropOverride(dialog.item.path).catch(() => {});
      setDialog(null);
      flash(`已重命名为「${r.name}」`);
      rescan(true);
    } catch (err) {
      setDialog({ ...dialog, err: String(err) });
    }
  }, [dialog, flash, rescan]);

  const doNew = useCallback(async () => {
    if (!dialog || dialog.kind !== "new") return;
    try {
      const name = dialog.text.trim() || undefined;
      if (dialog.isDir) await api.fsNewFolder(desktopDir, name);
      else await api.fsNewTextFile(desktopDir, name);
      setDialog(null);
      flash(dialog.isDir ? "已新建文件夹" : "已新建 txt");
      await rescan(true);
    } catch (err) {
      setDialog({ ...dialog, err: String(err) });
    }
  }, [dialog, desktopDir, flash, rescan]);

  const doRefresh = useCallback(async () => {
    await api.refreshDesktop().catch(() => {});
    await rescan(false);
  }, [rescan]);

  const patchSettings = useCallback(
    async (patch: Partial<Settings>) => {
      const next = { ...settingsRef.current, ...patch };
      setSettings(next);
      try {
        await api.saveSettings(next);
        if (patch.autostart !== undefined) await api.setAutostart(patch.autostart);
      } catch (err) {
        flash(`设置保存失败：${String(err)}`);
      }
    },
    [flash],
  );

  const clearCache = useCallback(async () => {
    try {
      const n = await api.clearIconCache();
      setCacheStats([0, 0]);
      flash(`已清空图标缓存（${n} 个文件）`);
    } catch (err) {
      flash(`清空失败：${String(err)}`);
    }
  }, [flash]);

  /* ---------------- 图标尺寸（唯一来源：settings.icon_size） ----------------
   * 原来有两套尺寸：设置里的 icon_size 只影响「取图分辨率」，右键「查看」里的
   * tileIcon 才是真正显示尺寸 —— 两处互不相干，改设置看不出任何变化。
   * 现在统一成一个值，改了就按新尺寸重新取图（缩略图更清晰）。
   */
  const iconSizeTimer = useRef<number | null>(null);
  const changeIconSize = useCallback(
    (n: number) => {
      if (settingsRef.current.icon_size === n) return;
      void patchSettings({ icon_size: n });
      // 滑杆会连发多次，防抖后再整批重取，避免每一格都跑一遍 74 次 IPC
      if (iconSizeTimer.current) window.clearTimeout(iconSizeTimer.current);
      iconSizeTimer.current = window.setTimeout(() => {
        const items = scanRef.current?.items ?? [];
        if (items.length) void loadIcons(items, n);
      }, 250);
    },
    [patchSettings, loadIcons],
  );

  /* ---------------- 快捷键 ---------------- */
  useEffect(() => {
    const onKey = async (e: KeyboardEvent) => {
      const el = e.target as HTMLElement;
      if (el && (el.tagName === "INPUT" || el.tagName === "TEXTAREA" || el.isContentEditable)) return;
      if (dialog) {
        if (e.key === "Escape") setDialog(null);
        return;
      }
      const ctrl = e.ctrlKey || e.metaKey;
      if (ctrl && e.key.toLowerCase() === "a") {
        e.preventDefault();
        setSelected(new Set(orderedItems.map((i) => i.path)));
        return;
      }
      if (ctrl && e.key.toLowerCase() === "c") {
        e.preventDefault();
        copyToClipboard(false);
        return;
      }
      if (ctrl && e.key.toLowerCase() === "x") {
        e.preventDefault();
        copyToClipboard(true);
        return;
      }
      if (ctrl && e.key.toLowerCase() === "v") {
        e.preventDefault();
        pasteHere();
        return;
      }
      if (e.key === "Delete") {
        e.preventDefault();
        askDelete();
        return;
      }
      if (e.key === "F5") {
        e.preventDefault();
        doRefresh();
        return;
      }
      if (e.key === "F2") {
        const one = selectedItems[0];
        if (one) {
          e.preventDefault();
          askRename(one);
        }
        return;
      }
      if (e.key === "Enter") {
        const one = selectedItems[0];
        if (one) {
          e.preventDefault();
          openItem(one);
        }
        return;
      }
      if (e.key === "Escape") {
        if (menu) setMenu(null);
        else if (expand) setExpand(null);
        else if (settingsOpen) setSettingsOpen(false);
        else if (selected.size) clearSelection();
        else if (!embed?.attached) void api.hideWindow().catch(() => {});
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [
    dialog,
    orderedItems,
    selectedItems,
    selected,
    menu,
    expand,
    settingsOpen,
    embed,
    appWindow,
    copyToClipboard,
    pasteHere,
    askDelete,
    askRename,
    openItem,
    clearSelection,
    doRefresh,
  ]);

  /* ---------------- 外部拖入（资源管理器 → 桌面） ----------------
   *
   * 这里原来挂的是 Tauri 的 `onDragDropEvent`（OS 级拖放回调）。它和页面内的
   * HTML5 拖拽在 Windows 上是**互斥**的：Tauri 为了实现这个回调会把 WebView2 的
   * `SetAllowExternalDrop` 关掉（见 wry 的 drag_drop 控制器），页面里的
   * dragstart / dragover / drop 就全部哑火 —— 表现为「拖不动、放不进文件夹」。
   *
   * 官方文档原话：*Disabling it is required to use HTML5 drag and drop on the
   * frontend on Windows*。所以现在 `tauri.conf.json` 里设了
   * `dragDropEnabled: false`，让页面内的 HTML5 拖拽活过来。
   *
   * 代价与取舍：外部文件不再经过本应用中转，而是**直接穿透到下面的真实桌面**，
   * 由 Explorer 自己完成移动/复制（还顺带保留了 Ctrl/Shift 的语义）。
   * 嵌入桌面模式下窗口就铺在桌面层，拖到窗口任何位置＝拖到桌面，体验一致；
   * 只有在「窗口模式」下，拖到窗口上不会自动落到桌面，需要拖到露出的桌面区域。
   */

  /* ---------------- 菜单 ---------------- */
  const desktopMenuNodes: MenuNode[] = [
    {
      type: "sub",
      text: "查看",
      children: [
        { type: "item", text: "磁贴视图", checked: viewMode === "tiles", onClick: () => setViewMode("tiles") },
        { type: "item", text: "平铺视图", checked: viewMode === "flat", onClick: () => setViewMode("flat") },
        { type: "sep" },
        { type: "item", text: "大图标", checked: settings.icon_size === 96, onClick: () => changeIconSize(96) },
        { type: "item", text: "中图标", checked: settings.icon_size === 64, onClick: () => changeIconSize(64) },
        { type: "item", text: "小图标", checked: settings.icon_size === 40, onClick: () => changeIconSize(40) },
      ],
    },
    {
      type: "sub",
      text: "排序方式",
      children: [
        ...(["name", "size", "type", "mtime"] as SortBy[]).map<MenuNode>((s) => ({
          type: "item",
          text: SORT_LABEL[s],
          checked: sortBy === s,
          onClick: () => setSortBy(s),
        })),
        { type: "sep" },
        { type: "item", text: "升序", checked: sortAsc, onClick: () => setSortAsc(true) },
        { type: "item", text: "降序", checked: !sortAsc, onClick: () => setSortAsc(false) },
      ],
    },
    { type: "sep" },
    { type: "item", text: "刷新", hint: "F5", onClick: () => doRefresh() },
    { type: "item", text: "粘贴", hint: "Ctrl+V", onClick: () => pasteHere() },
    {
      type: "sub",
      text: "新建",
      children: [
        { type: "item", text: "文件夹", onClick: () => setDialog({ kind: "new", isDir: true, text: "新建文件夹" }) },
        {
          type: "item",
          text: "txt",
          onClick: () => setDialog({ kind: "new", isDir: false, text: "新建txt" }),
        },
      ],
    },
    {
      type: "sub",
      text: "分类",
      children: [
        { type: "item", text: "新建分类…", onClick: () => setCatDialog({ cat: null }) },
        ...(customCats.length
          ? [
              { type: "sep" as const },
              { type: "label" as const, text: "编辑自定义分类" },
              ...customCats.map<MenuNode>((c) => ({
                type: "item" as const,
                text: c.name,
                onClick: () =>
                  setCatDialog({
                    cat: {
                      id: c.id,
                      name: c.name,
                      color: c.color,
                      ext: c.ext,
                      keyword: c.keyword,
                      is_dir: c.is_dir,
                    },
                  }),
              })),
            ]
          : []),
        { type: "sep" },
        {
          type: "label" as const,
          text: "把文件移到「单独放置」即可脱离分类",
        },
      ],
    },
    { type: "sep" },
    { type: "item", text: "整理器设置", onClick: () => setSettingsOpen(true) },
    { type: "item", text: "显示设置", onClick: () => api.openWindowsSettings("display") },
    { type: "item", text: "个性化", onClick: () => api.openWindowsSettings("personalization") },
    { type: "sep" },
    {
      type: "item",
      text: embed?.attached ? "切回窗口模式" : "嵌入桌面",
      onClick: () => (embed?.attached ? doDetach() : doAttach()),
    },
  ];

  const itemMenuNodes = (item: Item): MenuNode[] => [
    { type: "label", text: item.name },
    { type: "item", text: "打开", hint: "Enter", onClick: () => openItem(item) },
    { type: "item", text: "打开方式…", onClick: () => api.fsOpenWith(item.path).catch((e) => flash(String(e))) },
    { type: "sep" },
    { type: "item", text: "剪切", hint: "Ctrl+X", onClick: () => copyToClipboard(true) },
    { type: "item", text: "复制", hint: "Ctrl+C", onClick: () => copyToClipboard(false) },
    {
      type: "item",
      text: "删除到回收站",
      hint: "Delete",
      danger: true,
      onClick: askDelete,
    },
    { type: "item", text: "重命名…", hint: "F2", onClick: () => askRename(item) },
    { type: "item", text: "属性", onClick: () => api.fsProperties(item.path).catch((e) => flash(String(e))) },
    { type: "sep" },
    {
      type: "sub",
      text: "移到分类",
      children: [
        // 「单独放置」放最前：脱离分类、以独立图标留在桌面上
        ...categories
          .filter((c) => c.kind === "loose")
          .map<MenuNode>((c) => ({
            type: "item",
            text: "不分类（放到桌面）",
            checked: effectiveCategory(item) === c.id,
            onClick: () =>
              setOverrideMany(
                [...selectedRef.current].length ? [...selectedRef.current] : [item.path],
                c.id,
              ),
          })),
        { type: "sep" },
        ...categories
          .filter((c) => c.kind !== "loose")
          .map<MenuNode>((c) => ({
            type: "item",
            text: c.kind === "custom" ? `${c.name}（自定义）` : c.name,
            checked: effectiveCategory(item) === c.id,
            onClick: () =>
              setOverrideMany(
                [...selectedRef.current].length ? [...selectedRef.current] : [item.path],
                c.id,
              ),
          })),
      ],
    },
    ...(effectiveCategory(item) !== item.category
      ? [{ type: "item" as const, text: "恢复自动分类", onClick: () => resetOverride(item) }]
      : []),
  ];

  /* ---------------- 渲染 ---------------- */

  /** 桌面上的单个图标（平铺视图与「单独放置」共用） */
  const renderIcon = (it: Item) => (
    <div
      key={it.path}
      data-path={it.path}
      className={`flat-item ${selected.has(it.path) ? "sel" : ""}`}
      title={`${it.name}\n${it.path}`}
      draggable
      onDragStart={(e) => {
        const paths = selected.has(it.path) ? [...selectedRef.current] : [it.path];
        if (!selected.has(it.path)) setSelected(new Set([it.path]));
        e.dataTransfer.setData("text/plain", JSON.stringify(paths));
        // 拖到应用外部（浏览器 / 资源管理器）时必须是真实文件拖拽
        setExternalFileDrag(e.dataTransfer, paths);
        e.dataTransfer.effectAllowed = "copyMove";
        // 内部拖拽走旁路，不依赖上面那串 JSON 能不能穿过 OS 拖放对象
        beginInternalDrag(paths);
      }}
      onDragEnd={() => endInternalDrag()}
      onDragOver={(e) => {
        if (it.is_dir) e.preventDefault();
      }}
      onDrop={(e) => {
        if (!it.is_dir) return;
        e.preventDefault();
        e.stopPropagation();
        const paths = readDragPaths(e.dataTransfer).filter((p) => p !== it.path);
        if (paths.length) moveItemsTo(paths, it.path);
      }}
      onMouseDown={(e) => {
        if (e.button === 0) selectItem(it, e);
      }}
      onDoubleClick={() => openItem(it)}
      onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
        if (!selectedRef.current.has(it.path)) setSelected(new Set([it.path]));
        setMenu({ kind: "item", x: e.clientX, y: e.clientY, item: it });
      }}
    >
      <div className="fi-thumb">
        {icons[it.path] ? (
          <img src={icons[it.path]} alt="" draggable={false} />
        ) : (
          <span className="glyph">{it.is_dir ? "📁" : "📄"}</span>
        )}
      </div>
      <div className="fi-name">{it.name}</div>
      {effectiveCategory(it) === LOOSE_ID && (
        <span className="uncat-badge" title="不分类：豁免自动分类，放在桌面上">
          不分类
        </span>
      )}
    </div>
  );

  const iconTotal = scan?.items.length ?? 0;

  return (
    <div className="desktop">
      <div
        className={`dock ${dockOn ? "on" : ""}`}
        onMouseEnter={() => setDockOn(true)}
        onMouseLeave={() => setDockOn(false)}
      >
        <div className="dock-handle" onMouseEnter={() => setDockOn(true)} />
        <div className="brand">
          <div className="logo">整</div>
          <div className="brand-txt">
            <div className="t1">桌面管理大师</div>
            <div className="t2">
              {embed?.attached ? "已嵌入桌面" : "窗口模式"} · {scan?.stats.shown ?? 0} 项 ·{" "}
              {groups.length} 类
            </div>
          </div>
        </div>

        <div className="search">
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
            <circle cx="11" cy="11" r="7" />
            <path d="M20 20l-3.5-3.5" />
          </svg>
          <input
            placeholder="搜索文件 / 分类…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
          {query && (
            <button className="clear" onClick={() => setQuery("")}>
              ✕
            </button>
          )}
        </div>

        <div className="tb-actions">
          <button onClick={() => setViewMode(viewMode === "tiles" ? "flat" : "tiles")}>
            {viewMode === "tiles" ? "平铺视图" : "磁贴视图"}
          </button>
          <button onClick={doRefresh} disabled={busy}>
            {busy ? "扫描中…" : "刷新"}
          </button>
          <button onClick={() => setSettingsOpen(true)}>设置</button>
          <button onClick={() => (embed?.attached ? doDetach() : doAttach())}>
            {embed?.attached ? "窗口模式" : "嵌入桌面"}
          </button>
        </div>
      </div>

      <div
        className="surface"
        ref={surfaceRef}
        onMouseDown={onSurfaceMouseDown}
        onContextMenu={(e) => {
          e.preventDefault();
          if ((e.target as HTMLElement).closest("[data-path]")) return;
          setMenu({ kind: "desktop", x: e.clientX, y: e.clientY });
        }}
      >
        {viewMode === "tiles" ? (
          <>
            <div className="tiles">
            <div
              className="recycle-tile"
              title={`${recycle?.name ?? "回收站"}\n双击打开`}
              onDoubleClick={() => void api.openRecycleBin()}
              onContextMenu={(e) => {
                e.preventDefault();
                e.stopPropagation();
                setMenu({ kind: "recycle", x: e.clientX, y: e.clientY });
              }}
            >
              <div className="rt-glyph">🗑</div>
              <div className="rt-name">{recycle?.name ?? "回收站"}</div>
              <div className="rt-count">双击打开</div>
            </div>
            {groups.map((g) => (
              <FolderTile
                key={g.id}
                group={g}
                icons={icons}
                size={settings.icon_size}
                onOpen={(id, rect) => setExpand({ id, rect })}
                onDropPaths={(paths, categoryId) => setOverrideMany(paths, categoryId)}
              />
            ))}
            {!scan && <div className="empty-hint">正在扫描桌面…</div>}
            </div>
            {looseItems.length > 0 && (
              <div className="loose-section">
                <div className="loose-head">
                  不分类 · {looseItems.length} 项
                  <span className="loose-hint">
                    这些文件豁免自动分类；右键「移到分类」放进分类后即重新纳入分类
                  </span>
                </div>
                <div className="flat-grid" style={{ ["--icon" as string]: `${settings.icon_size}px` }}>
                  {looseItems.map(renderIcon)}
                </div>
              </div>
            )}
          </>
        ) : (
          <div className="flat-grid" style={{ ["--icon" as string]: `${settings.icon_size}px` }}>
            <div
              className="flat-item recycle-flat"
              title={`${recycle?.name ?? "回收站"}\n双击打开`}
              onDoubleClick={() => void api.openRecycleBin()}
            >
              <div className="fi-thumb">
                <span className="glyph">🗑</span>
              </div>
              <div className="fi-name">{recycle?.name ?? "回收站"}</div>
            </div>
            {orderedItems.map(renderIcon)}
            {!scan && <div className="empty-hint">正在扫描桌面…</div>}
          </div>
        )}
      </div>

      {marquee && (
        <div
          className="marquee"
          style={{
            left: Math.min(marquee.x0, marquee.x1),
            top: Math.min(marquee.y0, marquee.y1),
            width: Math.abs(marquee.x1 - marquee.x0),
            height: Math.abs(marquee.y1 - marquee.y0),
          }}
        />
      )}

      <div className="statusbar" onMouseEnter={() => setDockOn(true)}>
        <span>
          原始 {scan?.stats.raw ?? 0} · 过滤 {scan?.stats.filtered ?? 0} · 可展示{" "}
          {scan?.stats.shown ?? 0} · 快捷方式 {scan?.stats.lnk ?? 0}
        </span>
        <span className="grow" />
        <span>
          图标 {iconProgress.done}/{iconTotal || iconProgress.total}
          {iconTotal > 0 && iconProgress.done === iconTotal ? " ✓" : " …"}
        </span>
        <span>{selected.size ? `已选 ${selected.size} 项` : ""}</span>
        <span className="mono">{dataDir}</span>
      </div>

      {expandedGroup && expand && (
        <FolderPanel
          group={expandedGroup}
          origin={expand.rect}
          icons={icons}
          categories={categories}
          selected={selected}
          onSelect={selectItem}
          onClose={() => setExpand(null)}
          onOpenItem={openItem}
          onContextMenu={(e, item) => {
            e.preventDefault();
            e.stopPropagation();
            if (!selectedRef.current.has(item.path)) setSelected(new Set([item.path]));
            setMenu({ kind: "item", x: e.clientX, y: e.clientY, item });
          }}
          onMoveItem={(paths, categoryId) => setOverrideMany(paths, categoryId)}
          onDropToFolder={(paths, folder) => moveItemsTo(paths, folder)}
        />
      )}

      {menu?.kind === "desktop" && (
        <PopupMenu x={menu.x} y={menu.y} nodes={desktopMenuNodes} onClose={() => setMenu(null)} />
      )}
      {menu?.kind === "item" && (
        <PopupMenu x={menu.x} y={menu.y} nodes={itemMenuNodes(menu.item)} onClose={() => setMenu(null)} />
      )}
      {menu?.kind === "recycle" && (
        <PopupMenu
          x={menu.x}
          y={menu.y}
          nodes={[
            { type: "item", text: "打开回收站", onClick: () => void api.openRecycleBin() },
            { type: "sep" },
            { type: "label", text: "清空 / 还原请在回收站窗口内操作" },
          ]}
          onClose={() => setMenu(null)}
        />
      )}

      {settingsOpen && (
        <SettingsPanel
          settings={settings}
          env={env}
          wallpaper={wallpaper}
          dataDir={dataDir}
          filterNames={scan?.filter_names ?? []}
          cacheStats={cacheStats}
          embed={embed}
          onChange={(patch) => {
            // 图标尺寸要走 changeIconSize：除了存设置，还要按新尺寸重新取图
            if (patch.icon_size !== undefined) changeIconSize(patch.icon_size);
            else void patchSettings(patch);
          }}
          onClearCache={clearCache}
          onAttach={() => doAttach()}
          onDetach={doDetach}
          onClose={() => setSettingsOpen(false)}
        />
      )}

      {dialog && (
        <div className="modal-layer">
          <div className="modal-backdrop" onClick={() => setDialog(null)} />
          <div className="modal">
            {dialog.kind === "rename" && (
              <>
                <h3>重命名</h3>
                <p className="warn">⚠️ 将修改磁盘上的真实文件名（唯一改动文件系统的操作）。</p>
                <p className="old-name">{dialog.item.name}</p>
                <input
                  autoFocus
                  value={dialog.text}
                  onChange={(e) => setDialog({ ...dialog, text: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") doRename();
                    if (e.key === "Escape") setDialog(null);
                  }}
                />
                {dialog.err && <p className="err">{dialog.err}</p>}
                <div className="modal-actions">
                  <button onClick={() => setDialog(null)}>取消</button>
                  <button className="primary" onClick={doRename}>
                    确认重命名
                  </button>
                </div>
              </>
            )}
            {dialog.kind === "new" && (
              <>
                <h3>{dialog.isDir ? "新建文件夹" : "新建 txt"}</h3>
                <p className="old-name">位置：{desktopDir}</p>
                <input
                  autoFocus
                  value={dialog.text}
                  onChange={(e) => setDialog({ ...dialog, text: e.target.value })}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") doNew();
                    if (e.key === "Escape") setDialog(null);
                  }}
                />
                {dialog.err && <p className="err">{dialog.err}</p>}
                <div className="modal-actions">
                  <button onClick={() => setDialog(null)}>取消</button>
                  <button className="primary" onClick={doNew}>
                    创建
                  </button>
                </div>
              </>
            )}
            {dialog.kind === "confirm" && (
              <>
                <h3>{dialog.title}</h3>
                <p className={dialog.danger ? "warn" : "old-name"}>{dialog.message}</p>
                <div className="modal-actions">
                  <button onClick={() => setDialog(null)}>取消</button>
                  <button
                    className={dialog.danger ? "danger-solid" : "primary"}
                    onClick={() => {
                      const run = dialog.run;
                      setDialog(null);
                      run();
                    }}
                  >
                    {dialog.ok}
                  </button>
                </div>
              </>
            )}
          </div>
        </div>
      )}

      {catDialog && (
        <CategoryDialog
          initial={catDialog.cat}
          onSave={onSaveCategory}
          onDelete={onDeleteCategory}
          onClose={() => setCatDialog(null)}
        />
      )}

      {toast && <div className="toast">{toast}</div>}
    </div>
  );
}
