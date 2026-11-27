/**
 * 应用内部拖拽的「旁路通道」。
 *
 * 为什么不能只靠 `dataTransfer`：
 *
 * dragstart 里为了让拖拽在浏览器 / 资源管理器里表现为**真实文件**，会额外写入
 * `DownloadURL`（见 drag.ts）。Chromium 见到这个格式会把拖拽升级成**系统级文件拖拽**，
 * 此后页面内 drop 拿到的 `DataTransfer` 来自 OS 拖放对象 —— 系统只认 CF_HDROP /
 * text/uri-list / 纯文本这几种，我们自己塞的那串 JSON 不保证还在。
 * 结果就是：drop 事件触发了，`getData("text/plain")` 却返回空，
 * `JSON.parse` 抛异常被吞掉，界面毫无反应（日志里一条 MOVE 都没有）。
 *
 * 所以内部拖拽不再依赖 dataTransfer 搬运数据：dragstart 时把路径存进模块变量，
 * drop 时优先读它；读不到（比如拖拽来自应用外部）再退回 dataTransfer。
 *
 * 生命周期：dragstart → set，drop / dragend → clear。
 * drop 先于 dragend 触发，所以 drop 时一定能读到。
 */

let current: string[] | null = null;

/** dragstart 时调用：登记本次内部拖拽携带的路径 */
export function beginInternalDrag(paths: string[]): void {
  current = paths.length ? paths : null;
}

/** dragend 时调用：无论成功与否都要清掉，避免残留到下一次拖拽 */
export function endInternalDrag(): void {
  current = null;
}

/**
 * drop 时调用：取本次拖拽的路径列表。
 *
 * 优先用内部旁路；旁路为空说明拖拽不是从本应用发起的，
 * 再尝试从 dataTransfer 里解析（兼容外部拖入的场景）。
 */
export function readDragPaths(dt: DataTransfer | null): string[] {
  if (current) return current;
  if (!dt) return [];
  try {
    const raw = dt.getData("text/plain");
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((p): p is string => typeof p === "string");
  } catch {
    return [];
  }
}

