import { useEffect, useRef, useState } from "react";

export type MenuNode =
  | { type: "sep" }
  | { type: "label"; text: string }
  | {
      type: "item";
      text: string;
      hint?: string;
      danger?: boolean;
      checked?: boolean;
      disabled?: boolean;
      onClick: () => void;
    }
  | { type: "sub"; text: string; children: MenuNode[] };

type Props = {
  x: number;
  y: number;
  nodes: MenuNode[];
  onClose: () => void;
};

export default function PopupMenu({ x, y, nodes, onClose }: Props) {
  const ref = useRef<HTMLDivElement>(null);
  const [stack, setStack] = useState<number[]>([]); // 展开的子菜单索引链
  const [pos, setPos] = useState({ left: x, top: y });

  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const r = el.getBoundingClientRect();
    setPos({
      left: Math.max(4, Math.min(x, window.innerWidth - r.width - 6)),
      top: Math.max(4, Math.min(y, window.innerHeight - r.height - 6)),
    });
  }, [x, y, stack.length]);

  useEffect(() => {
    const down = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        onClose();
      }
    };
    window.addEventListener("mousedown", down);
    window.addEventListener("keydown", key);
    return () => {
      window.removeEventListener("mousedown", down);
      window.removeEventListener("keydown", key);
    };
  }, [onClose]);

  const render = (list: MenuNode[], depth: number): React.ReactNode => (
    <div className="pm-list">
      {list.map((n, i) => {
        if (n.type === "sep") return <div className="pm-sep" key={i} />;
        if (n.type === "label")
          return (
            <div className="pm-label" key={i}>
              {n.text}
            </div>
          );
        if (n.type === "sub") {
          const open = stack[depth] === i;
          return (
            <div className="pm-sub-wrap" key={i}>
              <button
                className={`pm-item ${open ? "open" : ""}`}
                onMouseEnter={() => setStack((s) => [...s.slice(0, depth), i])}
                onClick={() => setStack((s) => (s[depth] === i ? s.slice(0, depth) : [...s.slice(0, depth), i]))}
              >
                <span className="pm-text">{n.text}</span>
                <span className="pm-arrow">▸</span>
              </button>
              {open && (
                <div className="pm-sub">{render(n.children, depth + 1)}</div>
              )}
            </div>
          );
        }
        return (
          <button
            key={i}
            className={`pm-item ${n.danger ? "danger" : ""}`}
            disabled={n.disabled}
            onMouseEnter={() => setStack((s) => s.slice(0, depth))}
            onClick={() => {
              if (n.disabled) return;
              n.onClick();
              onClose();
            }}
          >
            <span className="pm-check">{n.checked ? "✓" : ""}</span>
            <span className="pm-text">{n.text}</span>
            {n.hint && <span className="pm-hint">{n.hint}</span>}
          </button>
        );
      })}
    </div>
  );

  return (
    <div className="pm" ref={ref} style={{ left: pos.left, top: pos.top }}>
      {render(nodes, 0)}
    </div>
  );
}

