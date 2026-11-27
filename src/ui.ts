import type { Item } from "./types";

export function fmtSize(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 * 1024 * 1024) return `${(n / 1024 / 1024).toFixed(1)} MB`;
  return `${(n / 1024 / 1024 / 1024).toFixed(2)} GB`;
}

/** 与 Rust 侧 persistence::normalize_key 保持一致 */
export function normalizeKey(path: string): string {
  return path.toLowerCase().replace(/\//g, "\\").replace(/\\+$/, "");
}

export function baseName(path: string): string {
  const i = Math.max(path.lastIndexOf("\\"), path.lastIndexOf("/"));
  return i >= 0 ? path.slice(i + 1) : path;
}

/** 拿不到真实图标时的兜底字形 */
export function fallbackGlyph(item: Item): string {
  if (item.is_dir) return "📁";
  const ext = item.ext.toLowerCase();
  if ([".lnk", ".url"].includes(ext)) return "🔗";
  if ([".png", ".jpg", ".jpeg", ".gif", ".bmp", ".webp", ".svg", ".tiff", ".heic"].includes(ext))
    return "🖼️";
  if ([".mp4", ".mov", ".avi", ".mkv", ".flv", ".wmv"].includes(ext)) return "🎬";
  if ([".mp3", ".wav", ".flac", ".aac", ".m4a"].includes(ext)) return "🎵";
  if ([".zip", ".rar", ".7z", ".tar", ".gz"].includes(ext)) return "🗜️";
  if ([".exe", ".msi"].includes(ext)) return "⚙️";
  if ([".pdf"].includes(ext)) return "📕";
  if ([".doc", ".docx", ".txt", ".md", ".rtf"].includes(ext)) return "📄";
  if ([".xls", ".xlsx", ".csv"].includes(ext)) return "📊";
  if ([".ppt", ".pptx"].includes(ext)) return "📽️";
  if ([".js", ".ts", ".py", ".html", ".css", ".java", ".go", ".rs", ".json", ".cpp"].includes(ext))
    return "⌨️";
  return "📄";
}

export function matches(item: Item, query: string): boolean {
  if (!query) return true;
  const q = query.trim().toLowerCase();
  if (!q) return true;
  return (
    item.name.toLowerCase().includes(q) ||
    item.category_name.toLowerCase().includes(q) ||
    item.ext.toLowerCase().includes(q)
  );
}

