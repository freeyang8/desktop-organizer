import { useEffect, useRef, useState } from "react";
import type { CategoryInfo, Item } from "../types";

type Props = {
  x: number;
  y: number;
  item: Item;
  categories: CategoryInfo[];
  currentCategory: string;
  onClose: () => void;
  onOpen: (item: Item) => void;
  onReveal: (item: Item) => void;
  onRename: (item: Item) => void;
  onMove: (item: Item, categoryId: string) => void;
  onReset: (item: Item) => void;
};

export default function ContextMenu({
  x,
  y,
  item,
  categories,
  currentCategory,
  onClose,
  onOpen,
  onReveal,
  onRename,
  onMove,
  onReset,
}: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const [sub, setSub] = useState(false);
  const [pos, setPos] = useState({ left: x, top: y });

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    const left = Math.min(x, window.innerWidth - r.width - 8);
    const top = Math.min(y, window.innerHeight - r.height - 8);
    setPos({ left: Math.max(8, left), top: Math.max(8, top) });
  }, [x, y, sub]);

  useEffect(() => {
    const close = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const esc = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("mousedown", close);
    window.addEventListener("keydown", esc);
    return () => {
      window.removeEventListener("mousedown", close);
      window.removeEventListener("keydown", esc);
    };
  }, [onClose]);

  return (
    <div className="ctx" ref={ref} style={{ left: pos.left, top: pos.top }}>
      {!sub ? (
        <>
          <div className="ctx-title">{item.name}</div>
          <button onClick={() => { onOpen(item); onClose(); }}>打开</button>
          <button onClick={() => { onReveal(item); onClose(); }}>打开所在位置</button>
          <button onClick={() => { onRename(item); onClose(); }}>重命名…</button>
          <div className="ctx-sep" />
          <button onClick={() => setSub(true)}>移到分类 ▸</button>
          {currentCategory !== item.category && (
            <button onClick={() => { onReset(item); onClose(); }}>恢复自动分类</button>
          )}
        </>
      ) : (
        <>
          <div className="ctx-title">移到分类</div>
          {categories.map((c) => (
            <button
              key={c.id}
              className={c.id === currentCategory ? "active" : ""}
              onClick={() => {
                onMove(item, c.id);
                onClose();
              }}
            >
              <span className="dot" style={{ background: c.color }} />
              {c.name}
              {c.id === currentCategory ? " ✓" : ""}
            </button>
          ))}
          <div className="ctx-sep" />
          <button onClick={() => setSub(false)}>◂ 返回</button>
        </>
      )}
    </div>
  );
}

