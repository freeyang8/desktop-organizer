import { useEffect, useState } from "react";
import type { CategoryInfo, Group, Item } from "../types";
import { fallbackGlyph, fmtSize } from "../ui";
import { setExternalFileDrag } from "../drag";

type Rect = { left: number; top: number; width: number; height: number; opacity: number; radius: number };

type Props = {
  group: Group;
  origin: DOMRect;
  icons: Record<string, string>;
  categories: CategoryInfo[];
  selected: Set<string>;
  onSelect: (item: Item, e: { ctrlKey: boolean; shiftKey: boolean; metaKey: boolean }) => void;
  onClose: () => void;
  onOpenItem: (item: Item) => void;
  onContextMenu: (e: React.MouseEvent, item: Item) => void;
  onMoveItem: (paths: string[], categoryId: string) => void;
  onDropToFolder: (paths: string[], folder: string) => void;
};

export default function FolderPanel({
  group,
  origin,
  icons,
  categories,
  selected,
  onSelect,
  onClose,
  onOpenItem,
  onContextMenu,
  onMoveItem,
  onDropToFolder,
}: Props) {
  const [rect, setRect] = useState<Rect>({
    left: origin.left,
    top: origin.top,
    width: origin.width,
    height: origin.height,
    opacity: 0.4,
    radius: 26,
  });
  const [closing, setClosing] = useState(false);
  const [dragOverCat, setDragOverCat] = useState<string | null>(null);
  const [dragOverFolder, setDragOverFolder] = useState<string | null>(null);

  useEffect(() => {
    const raf = requestAnimationFrame(() => {
      const w = Math.min(window.innerWidth * 0.9, 1120);
      const h = Math.min(window.innerHeight * 0.86, 740);
      setRect({
        left: (window.innerWidth - w) / 2,
        top: (window.innerHeight - h) / 2,
        width: w,
        height: h,
        opacity: 1,
        radius: 20,
      });
    });
    return () => cancelAnimationFrame(raf);
  }, []);

  const close = () => {
    if (closing) return;
    setClosing(true);
    setRect({
      left: origin.left,
      top: origin.top,
      width: origin.width,
      height: origin.height,
      opacity: 0.2,
      radius: 26,
    });
    window.setTimeout(onClose, 280);
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  });

  const readPaths = (e: React.DragEvent) => {
    try {
      const paths = JSON.parse(e.dataTransfer.getData("text/plain")) as string[];
      return Array.isArray(paths) ? paths : [];
    } catch {
      return [];
    }
  };

  return (
    <div className="panel-layer">
      <div className="panel-backdrop" onClick={close} />
      <div
        className="folder-panel"
        style={{
          left: rect.left,
          top: rect.top,
          width: rect.width,
          height: rect.height,
          opacity: rect.opacity,
          borderRadius: rect.radius,
          ["--accent" as string]: group.color,
        }}
      >
        <header className="panel-head">
          <div className="panel-title">
            <span className="dot" style={{ background: group.color }} />
            {group.name}
            <em>{group.items.length} 项</em>
          </div>
          {/* 关闭方式：Esc，或点击面板外部（.panel-backdrop） */}
        </header>

        <div className="panel-body">
          {group.items.map((it) => (
            <div
              className={`panel-item ${selected.has(it.path) ? "sel" : ""} ${
                dragOverFolder === it.path ? "over" : ""
              }`}
              key={it.path}
              title={it.path}
              data-path={it.path}
              draggable
              onDragStart={(e) => {
                const paths = selected.has(it.path) ? [...selected] : [it.path];
                e.dataTransfer.setData("text/plain", JSON.stringify(paths));
                // 拖到应用外部（浏览器 / 资源管理器）时必须是真实文件拖拽
                setExternalFileDrag(e.dataTransfer, paths);
                e.dataTransfer.effectAllowed = "copyMove";
              }}
              onDragOver={(e) => {
                if (it.is_dir) {
                  e.preventDefault();
                  e.stopPropagation();
                  setDragOverFolder(it.path);
                }
              }}
              onDragLeave={() => setDragOverFolder(null)}
              onDrop={(e) => {
                if (!it.is_dir) return;
                e.preventDefault();
                e.stopPropagation();
                setDragOverFolder(null);
                const paths = readPaths(e).filter((p) => p !== it.path);
                if (paths.length) onDropToFolder(paths, it.path);
              }}
              onMouseDown={(e) => {
                if (e.button === 0) onSelect(it, e);
              }}
              onDoubleClick={() => onOpenItem(it)}
              onContextMenu={(e) => onContextMenu(e, it)}
            >
              <div className="pi-thumb">
                {icons[it.path] ? (
                  <img src={icons[it.path]} alt="" draggable={false} />
                ) : (
                  <span className="glyph">{fallbackGlyph(it)}</span>
                )}
              </div>
              <div className="pi-name">{it.name}</div>
              <div className="pi-meta">
                {it.is_dir ? "文件夹（可拖入）" : fmtSize(it.size)}
                {it.source_root === "public" ? " · 公共桌面" : ""}
              </div>
            </div>
          ))}
        </div>

        <footer className="panel-foot">
          <span className="hint">
            拖到真实文件夹上=移动文件；拖到下方分类=只改归类
          </span>
          <div className="cat-chips">
            {categories
              .filter((c) => c.id !== group.id)
              .map((c) => (
                <span
                  key={c.id}
                  className={`cat-chip ${dragOverCat === c.id ? "over" : ""}`}
                  style={{ ["--accent" as string]: c.color }}
                  onDragOver={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    setDragOverCat(c.id);
                  }}
                  onDragLeave={() => setDragOverCat(null)}
                  onDrop={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    setDragOverCat(null);
                    const paths = readPaths(e);
                    // 多选拖过来时要全部归类，原来只处理了 paths[0]
                    if (paths.length) onMoveItem(paths, c.id);
                  }}
                >
                  {c.name}
                </span>
              ))}
          </div>
        </footer>
      </div>
    </div>
  );
}
