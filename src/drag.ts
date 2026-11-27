/**
 * 把「拖到应用外部」变成真正的文件拖拽。
 *
 * 背景：原来 onDragStart 只写了 `text/plain`（一串 JSON 路径），
 * 那是给应用内部「拖到分类磁贴」用的。拖到浏览器时，浏览器只认
 * `CF_HDROP` / `text/uri-list`，看到纯文本就当一段文字处理，
 * 所以拖到浏览器既不能上传，也不会有文件落点。
 *
 * 做法：额外补两种格式
 *  - `DownloadURL`：Chromium 专有格式 `mime:文件名:file:///路径`，
 *    浏览器进程据此构造真实的文件拖拽数据（CF_HDROP）。
 *  - `text/uri-list`：给接受 URI 列表的程序用（多选时列出全部）。
 */

/** Windows 路径 → file:/// 形式，逐段编码避免空格/中文/特殊字符出错 */
export function toFileUrl(p: string): string {
  const norm = p.replace(/\\/g, "/").replace(/^\/+/, "");
  const encoded = norm
    .split("/")
    .map((seg) => encodeURIComponent(seg).replace(/%3A/gi, ":"))
    .join("/");
  return "file:///" + encoded;
}

/** 取文件名（DownloadURL 里必须是不含冒号的文件名） */
export function baseName(p: string): string {
  const i = Math.max(p.lastIndexOf("\\"), p.lastIndexOf("/"));
  return i >= 0 ? p.slice(i + 1) : p;
}

/**
 * 在 dragstart 里调用：保留内部用的 text/plain，同时补上外部拖拽需要的格式。
 * 注意 Chromium 只支持单文件的 DownloadURL，多选时带第一个，
 * 其余靠 text/uri-list 传递。
 */
export function setExternalFileDrag(dt: DataTransfer, paths: string[]) {
  if (!paths.length) return;
  try {
    dt.setData("text/uri-list", paths.map(toFileUrl).join("\r\n"));
  } catch {
    /* 某些环境不允许设置该格式，忽略 */
  }
  try {
    const first = paths[0];
    const name = baseName(first).replace(/:/g, "_");
    dt.setData("DownloadURL", `application/octet-stream:${name}:${toFileUrl(first)}`);
  } catch {
    /* 同上 */
  }
}
