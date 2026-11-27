import { useEffect, useState } from "react";
import type { CustomCategory } from "../types";

type Props = {
  /** null = 新建；否则为编辑 */
  initial: CustomCategory | null;
  onSave: (cat: CustomCategory) => void;
  onDelete?: (id: string) => void;
  onClose: () => void;
};

const COLORS = [
  "#6366f1",
  "#f59e0b",
  "#10b981",
  "#ef4444",
  "#8b5cf6",
  "#06b6d4",
  "#ec4899",
  "#84cc16",
  "#f97316",
  "#64748b",
];

const split = (s: string) =>
  s
    .split(/[\s,，、;；|/]+/)
    .map((x) => x.trim())
    .filter(Boolean);

export default function CategoryDialog({ initial, onSave, onDelete, onClose }: Props) {
  const [name, setName] = useState(initial?.name ?? "");
  const [color, setColor] = useState(initial?.color ?? COLORS[0]);
  const [extText, setExtText] = useState((initial?.ext ?? []).join(" "));
  const [kwText, setKwText] = useState((initial?.keyword ?? []).join(" "));
  const [isDir, setIsDir] = useState(initial?.is_dir ?? false);
  const [err, setErr] = useState<string | null>(null);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);

  const submit = () => {
    const n = name.trim();
    if (!n) {
      setErr("请填写分类名称");
      return;
    }
    // 扩展名统一成 ".xxx" 小写
    const ext = split(extText)
      .map((s) => s.toLowerCase())
      .map((s) => (s.startsWith(".") ? s : `.${s}`));
    const keyword = split(kwText);
    if (ext.length === 0 && keyword.length === 0 && !isDir) {
      setErr("至少要有一个匹配条件：扩展名 / 关键词 / 匹配文件夹");
      return;
    }
    onSave({
      id: initial?.id ?? `custom_${Date.now().toString(36)}`,
      name: n,
      color,
      ext,
      keyword,
      is_dir: isDir,
    });
  };

  return (
    <div className="modal-layer">
      <div className="modal-backdrop" onClick={onClose} />
      <div className="modal cat-modal">
        <h3>{initial ? "编辑分类" : "新建分类"}</h3>
        <p className="old-name">
          分类只改变应用内的归类方式，不会移动或改动任何真实文件。
        </p>

        <label className="cat-field">
          <span>名称</span>
          <input
            autoFocus
            value={name}
            placeholder="例如：课程资料"
            onChange={(e) => {
              setName(e.target.value);
              setErr(null);
            }}
            onKeyDown={(e) => {
              if (e.key === "Enter") submit();
            }}
          />
        </label>

        <label className="cat-field">
          <span>颜色</span>
          <div className="cat-colors">
            {COLORS.map((c) => (
              <button
                key={c}
                type="button"
                className={`cat-swatch ${color === c ? "on" : ""}`}
                style={{ background: c }}
                onClick={() => setColor(c)}
                aria-label={c}
              />
            ))}
          </div>
        </label>

        <label className="cat-field">
          <span>扩展名</span>
          <input
            value={extText}
            placeholder="空格分隔，例如：pdf docx pptx（可不填 .）"
            onChange={(e) => {
              setExtText(e.target.value);
              setErr(null);
            }}
          />
        </label>

        <label className="cat-field">
          <span>文件名关键词</span>
          <input
            value={kwText}
            placeholder="空格分隔，例如：报告 论文 实验"
            onChange={(e) => {
              setKwText(e.target.value);
              setErr(null);
            }}
          />
        </label>

        <label className="cat-check">
          <input
            type="checkbox"
            checked={isDir}
            onChange={(e) => {
              setIsDir(e.target.checked);
              setErr(null);
            }}
          />
          <span>把文件夹也归入这个分类</span>
        </label>

        <p className="cat-hint">
          优先级：自定义分类 &gt; 内置规则。命中的文件会自动进这个分类；
          你仍可在文件上右键「移到分类」手动调整。
        </p>

        {err && <p className="err">{err}</p>}

        <div className="modal-actions">
          {initial && onDelete && (
            <button
              className="danger-solid"
              onClick={() => onDelete(initial.id)}
              style={{ marginRight: "auto" }}
            >
              删除分类
            </button>
          )}
          <button onClick={onClose}>取消</button>
          <button className="primary" onClick={submit}>
            {initial ? "保存" : "创建"}
          </button>
        </div>
      </div>
    </div>
  );
}

