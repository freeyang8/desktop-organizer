import { useCallback, useEffect, useState } from "react";
import type {
  EnvInfo,
  Settings,
  SyncOptions,
  SyncPlan,
  SyncReport,
  SyncStatus,
  WallpaperInfo,
} from "../types";
import { api } from "../api";

type Props = {
  settings: Settings;
  env: EnvInfo | null;
  wallpaper: WallpaperInfo | null;
  dataDir: string;
  filterNames: string[];
  cacheStats: [number, number];
  embed: { attached: boolean; note: string } | null;
  onChange: (patch: Partial<Settings>) => void;
  onClearCache: () => void;
  onAttach: () => void;
  onDetach: () => void;
  onClose: () => void;
};

function reportText(title: string, r: SyncReport): string {
  const bits = [`${title}完成：移动 ${r.moved} 项`];
  if (r.undone) bits.push(`撤销 ${r.undone} 项`);
  if (r.folders_created.length) bits.push(`新建分类文件夹 ${r.folders_created.length} 个`);
  if (r.skipped_conflict) bits.push(`源文件已不存在，跳过 ${r.skipped_conflict} 项`);
  if (r.failed.length) bits.push(`失败 ${r.failed.length} 项（原因见 logs\\fileops.log）`);
  return bits.join("，") + "。";
}

export default function SettingsPanel({
  settings,
  env,
  wallpaper,
  dataDir,
  filterNames,
  cacheStats,
  embed,
  onChange,
  onClearCache,
  onAttach,
  onDetach,
  onClose,
}: Props) {
  /* 真实桌面同步：状态全部收在这个组件内，App.tsx 不需要为它加任何回调 */
  const [status, setStatus] = useState<SyncStatus | null>(null);
  const [plan, setPlan] = useState<SyncPlan | null>(null);
  const [busy, setBusy] = useState(false);
  const [msg, setMsg] = useState<string | null>(null);
  const [confirm, setConfirm] = useState<"apply" | "undo" | "realign" | null>(null);
  const [showSkipped, setShowSkipped] = useState(false);

  const refreshStatus = useCallback(() => {
    api
      .syncStatus()
      .then(setStatus)
      .catch((e: unknown) => setMsg(`读取同步状态失败：${String(e)}`));
  }, []);

  useEffect(() => {
    refreshStatus();
  }, [refreshStatus]);

  const opts = useCallback(
    (): SyncOptions => ({
      include_shortcuts: settings.sync_include_shortcuts,
      include_folders: settings.sync_include_folders,
      min_age_ms: 0,
    }),
    [settings.sync_include_shortcuts, settings.sync_include_folders],
  );

  const doPreview = async () => {
    setBusy(true);
    setMsg(null);
    try {
      const p = await api.syncPreview(opts());
      setPlan(p);
      setMsg(
        `预览完成（未改动任何文件）：将移动 ${p.items.length} 项，需新建 ${p.new_folders.length} 个分类文件夹，跳过 ${p.skipped.length} 项。`,
      );
    } catch (e) {
      setMsg(`预览失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const requestApply = async () => {
    // 没预览过就先预览，保证确认框里列的是真实清单
    if (!plan) await doPreview();
    setConfirm("apply");
  };

  const doApply = async () => {
    setConfirm(null);
    setBusy(true);
    try {
      const r = await api.syncApply(opts(), true);
      setMsg(reportText("整理", r));
      setPlan(null);
      setShowSkipped(false);
      refreshStatus();
    } catch (e) {
      setMsg(`整理失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const doUndo = async () => {
    setConfirm(null);
    setBusy(true);
    try {
      const r = await api.syncUndo();
      setMsg(reportText("撤销", r));
      setPlan(null);
      refreshStatus();
    } catch (e) {
      setMsg(`撤销失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  /** 改过分类规则 / 手动归类之后，让真实桌面按当前分类重新对齐 */
  const doRealign = async () => {
    setConfirm(null);
    setBusy(true);
    try {
      const r = await api.syncRealign();
      setMsg(
        `重新归位完成：检查 ${r.candidates} 项，移动 ${r.moved} 项` +
          (r.moved === 0 ? "（都已经在对的文件夹里）" : "。"),
      );
      refreshStatus();
    } catch (e) {
      setMsg(`重新归位失败：${String(e)}`);
    } finally {
      setBusy(false);
    }
  };

  const planItems = plan?.items ?? [];
  const undoItems = status?.last_batch ?? [];

  return (
    <div className="settings-layer">
      <div className="settings-backdrop" onClick={onClose} />
      <aside className="settings">
        <header className="panel-head">
          <div className="panel-title">设置</div>
          <button className="icon-btn" onClick={onClose}>
            ✕
          </button>
        </header>

        <div className="settings-body">
          <section>
            <h4>桌面嵌入</h4>
            <div className="seg">
              <button className={embed?.attached ? "on" : ""} onClick={onAttach}>
                嵌入桌面
              </button>
              <button className={!embed?.attached ? "on" : ""} onClick={onDetach}>
                窗口模式
              </button>
            </div>
            <p className="note">
              {embed?.note ?? "—"}
              <br />
              嵌入后窗口成为桌面层的一部分（壁纸之上、普通窗口之下），并覆盖原桌面图标；
              切回窗口模式或退出程序时会自动恢复原图标。
            </p>
          </section>

          <section>
            <h4>真实桌面同步（可选）</h4>
            <p className="note">
              把应用里的虚拟分类落实到真实桌面：桌面文件移入同名分类文件夹，磁贴内容仍与桌面保持一致。
              <strong>默认全部关闭，不勾选就绝不动磁盘上的文件。</strong>
              只移动、不删除；目标重名自动改名不覆盖；可撤销；逐项写进 logs\fileops.log。
              整理之后在应用里拖拽改分类，真实文件也会跟着挪；改过分类规则后点「④ 重新归位」对齐。
            </p>
            <label className="row">
              <span>开启后自动同步新文件</span>
              <input
                type="checkbox"
                checked={settings.sync_enabled}
                onChange={(e) => onChange({ sync_enabled: e.target.checked })}
              />
            </label>
            <label className="row">
              <span>快捷方式也归档（默认留在桌面）</span>
              <input
                type="checkbox"
                checked={settings.sync_include_shortcuts}
                onChange={(e) => onChange({ sync_include_shortcuts: e.target.checked })}
              />
            </label>
            <label className="row">
              <span>已有文件夹也归档（默认原位保留）</span>
              <input
                type="checkbox"
                checked={settings.sync_include_folders}
                onChange={(e) => onChange({ sync_include_folders: e.target.checked })}
              />
            </label>
            <div className="row" style={{ gap: 8, flexWrap: "wrap" }}>
              <button disabled={busy} onClick={doPreview}>
                ① 预览
              </button>
              <button disabled={busy} onClick={requestApply}>
                ② 执行整理
              </button>
              <button disabled={busy || !status?.can_undo} onClick={() => setConfirm("undo")}>
                ③ 撤销上一批
              </button>
              <button
                disabled={busy || !status?.managed.length}
                onClick={() => setConfirm("realign")}
                title="改过分类规则或手动归类后，让真实桌面按当前分类重新对齐"
              >
                ④ 重新归位
              </button>
            </div>
            {msg && <p className="note">{msg}</p>}

            {plan && (
              <div
                style={{
                  marginTop: 8,
                  padding: 8,
                  borderRadius: 8,
                  border: "1px solid var(--line, #d8dee9)",
                  maxHeight: 220,
                  overflow: "auto",
                  fontSize: 12,
                }}
              >
                <div style={{ marginBottom: 6 }}>
                  将移动 <strong>{plan.items.length}</strong> 项 → 新建{" "}
                  <strong>{plan.new_folders.length}</strong> 个分类文件夹
                </div>
                {plan.new_folders.map((f) => (
                  <div key={f} className="note mono" style={{ margin: "2px 0" }}>
                    📁 {f}
                  </div>
                ))}
                {planItems.slice(0, 20).map((it) => (
                  <div key={it.path} className="note" style={{ margin: "2px 0" }}>
                    {it.name} → {it.category_name}
                    {it.dest_name !== it.name ? `（重名改为 ${it.dest_name}）` : ""}
                  </div>
                ))}
                {planItems.length > 20 && (
                  <p className="note">……还有 {planItems.length - 20} 项，确认框内可查看完整路径</p>
                )}
                <button
                  style={{ marginTop: 6 }}
                  onClick={() => setShowSkipped((v) => !v)}
                >
                  {showSkipped ? "收起" : "查看"}跳过的 {plan.skipped.length} 项
                </button>
                {showSkipped &&
                  plan.skipped.slice(0, 60).map((s, i) => (
                    <div key={`${s.name}-${i}`} className="note" style={{ margin: "2px 0" }}>
                      {s.name} — {s.reason}
                    </div>
                  ))}
              </div>
            )}

            {status && status.managed.length > 0 && (
              <p className="note">
                已接管的分类文件夹：
                {status.managed.map((m) => `${m.name}(${m.count})`).join("、")}
                。桌面路径：{status.desktop}
              </p>
            )}
            <p className="note">
              自动同步每 5 秒检查一次，只搬静置超过 15 秒的文件；公共桌面、隐藏/系统文件、
              标为「不分类」的文件一律不动。应用未运行时不同步。
            </p>
          </section>

          <section>
            <h4>外观</h4>
            <div className="seg">
              {(["auto", "light", "dark"] as const).map((m) => (
                <button
                  key={m}
                  className={settings.theme === m ? "on" : ""}
                  onClick={() => onChange({ theme: m })}
                >
                  {m === "auto" ? "自动（跟随壁纸）" : m === "light" ? "浅色" : "深色"}
                </button>
              ))}
            </div>
            <p className="note">
              当前壁纸亮度：
              {wallpaper?.brightness != null
                ? `${(wallpaper.brightness * 100).toFixed(0)}%`
                : "读取失败"}
              ，来源 {wallpaper?.source === "wallpaper" ? "壁纸采样" : "系统主题"}
              。壁纸只读，程序不会修改它。
            </p>
          </section>

          <section>
            <h4>行为</h4>
            <label className="row">
              <span>开机自启</span>
              <input
                type="checkbox"
                checked={settings.autostart}
                onChange={(e) => onChange({ autostart: e.target.checked })}
              />
            </label>
            <label className="row">
              <span>窗口失焦时自动收起</span>
              <input
                type="checkbox"
                checked={settings.hide_on_blur}
                onChange={(e) => onChange({ hide_on_blur: e.target.checked })}
              />
            </label>
            <label className="row">
              <span>纳入公共桌面</span>
              <input
                type="checkbox"
                checked={settings.include_public_desktop}
                onChange={(e) => onChange({ include_public_desktop: e.target.checked })}
              />
            </label>
            <label className="row">
              <span>图标尺寸 {settings.icon_size}px</span>
              <input
                type="range"
                min={32}
                max={128}
                step={16}
                value={settings.icon_size}
                onChange={(e) => onChange({ icon_size: Number(e.target.value) })}
              />
            </label>
            <p className="note">全局热键：{settings.hotkey}（显示 / 隐藏窗口）</p>
          </section>

          <section>
            <h4>数据</h4>
            <p className="note mono">{dataDir || "（未获取）"}</p>
            <div className="row">
              <span>
                图标缓存 {cacheStats[0]} 个 / {(cacheStats[1] / 1024 / 1024).toFixed(1)} MB
              </span>
              <button onClick={onClearCache}>清空</button>
            </div>
            <p className="note">
              默认过滤：{filterNames.join("、") || "—"}（隐藏 / 系统属性文件另按属性过滤）
            </p>
          </section>

          <section>
            <h4>关于</h4>
            <p className="note">
              桌面管理大师 v{env?.app_version ?? "—"} · {env?.os}/{env?.arch} ·{" "}
              {env?.cpu_threads ?? "—"} 线程
            </p>
            <p className="note">
              默认只做虚拟分类，不移动、不删除真实文件；「真实桌面同步」为显式开启的可选功能，
              开启后才会移动文件，且可撤销。
            </p>
          </section>
        </div>
      </aside>

      {confirm && (
        <div className="modal-layer">
          <div className="modal-backdrop" onClick={() => setConfirm(null)} />
          <div className="modal">
            <h3>
              {confirm === "apply"
                ? "确认整理真实桌面"
                : confirm === "undo"
                  ? "确认撤销上一批整理"
                  : "确认重新归位"}
            </h3>
            <p className="warn">
              <strong>⚠️ 此操作会移动磁盘上的真实文件，请逐项确认后再继续！</strong>
              <br />
              {confirm === "realign"
                ? "只移动已接管文件夹里的文件，按当前分类重新对齐；不删除、不覆盖同名文件。"
                : "不会删除任何文件、不会覆盖同名文件（自动改名），执行后可用「撤销上一批」还原。"}
            </p>
            <div
              className="note mono"
              style={{ maxHeight: "36vh", overflow: "auto", textAlign: "left", fontSize: 11 }}
            >
              {confirm === "apply" ? (
                <>
                  <div style={{ marginBottom: 6 }}>
                    共 {planItems.length} 项，桌面：{plan?.desktop ?? status?.desktop ?? "—"}
                  </div>
                  {planItems.map((it) => (
                    <div key={it.path} style={{ marginBottom: 4 }}>
                      {it.path}
                      <br />
                      → {it.dest_folder}\{it.dest_name}
                    </div>
                  ))}
                  {planItems.length === 0 && <div>当前没有需要移动的文件。</div>}
                </>
              ) : confirm === "undo" ? (
                <>
                  <div style={{ marginBottom: 6 }}>共 {undoItems.length} 项，移回桌面顶层：</div>
                  {undoItems.map((m, i) => (
                    <div key={`${m.to}-${i}`} style={{ marginBottom: 4 }}>
                      {m.to}
                      <br />
                      → {m.from}
                    </div>
                  ))}
                </>
              ) : (
                <>
                  <div style={{ marginBottom: 6 }}>
                    按当前分类重新检查下列 {status?.managed.length ?? 0} 个分类文件夹，
                    只有分类变了的文件才会移动：
                  </div>
                  {(status?.managed ?? []).map((m) => (
                    <div key={m.path} style={{ marginBottom: 2 }}>
                      {m.name}（{m.count} 项）
                    </div>
                  ))}
                </>
              )}
            </div>
            <div className="modal-actions">
              <button onClick={() => setConfirm(null)}>取消</button>
              <button
                className="danger-solid"
                disabled={
                  busy ||
                  (confirm === "apply"
                    ? planItems.length === 0
                    : confirm === "undo"
                      ? undoItems.length === 0
                      : !status?.managed.length)
                }
                onClick={
                  confirm === "apply" ? doApply : confirm === "undo" ? doUndo : doRealign
                }
              >
                {confirm === "apply" ? "确认移动" : confirm === "undo" ? "确认撤销" : "确认归位"}
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
  );
}
