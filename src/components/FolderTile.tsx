import { useRef, useState } from "react";
import type { Group } from "../types";
import { fallbackGlyph } from "../ui";

type Props = {
  group: Group;
  icons: Record<string, string>;
  size: number;
  onOpen: (id: string, rect: DOMRect) => void;
  onDropPaths: (paths: string[], categoryId: string) => void;
};

export default function FolderTile({ group, icons, size, onOpen, onDropPaths }: Props) {
  const ref = useRef<HTMLButtonElement>(null);
  const [over, setOver] = useState(false);

  const isSmall = group.items.length <= 4;
  const cols = isSmall ? 2 : 3;
  const limit = isSmall ? 4 : 9;
  const preview = group.items.slice(0, limit);

  return (
    <button
      ref={ref}
      className={`tile-card ${over ? "over" : ""}`}
      style={{ ["--accent" as string]: group.color, ["--mini" as string]: `${size}px` }}
      onClick={() => {
        const r = ref.current?.getBoundingClientRect();
        if (r) onOpen(group.id, r);
      }}
      onDragOver={(e) => {
        e.preventDefault();
        e.stopPropagation();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={(e) => {
        e.preventDefault();
        e.stopPropagation();
        setOver(false);
        try {
          const paths = JSON.parse(e.dataTransfer.getData("text/plain")) as string[];
          if (paths.length) onDropPaths(paths, group.id);
        } catch {
          /* ignore */
        }
      }}
    >
      <div className="mini-grid" style={{ gridTemplateColumns: `repeat(${cols}, 1fr)` }}>
        {preview.map((it) => (
          <div className="mini" key={it.path} title={it.name}>
            {icons[it.path] ? (
              <img src={icons[it.path]} alt="" draggable={false} />
            ) : (
              <span className="glyph">{fallbackGlyph(it)}</span>
            )}
          </div>
        ))}
        {Array.from({ length: Math.max(0, limit - preview.length) }).map((_, i) => (
          <div className="mini empty" key={`e${i}`} />
        ))}
      </div>

      <div className="tile-foot">
        <span className="tile-name">{group.name}</span>
        <span className="tile-count">{group.items.length}</span>
      </div>
    </button>
  );
}

