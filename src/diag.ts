// 前端持久化诊断 —— 落 `%LOCALAPPDATA%\DesktopOrganizer\logs\frontend.log`
//
// 这个模块要回答的核心问题是：**「无响应」到底卡在哪一步、卡了多久**。
// 因此它做四件事：
//
//   1. **主线程卡顿检测**：定时器漂移 + rAF 停顿 + longtask 观察。
//      前端卡死的绝大多数原因是主线程被某个长任务占住 —— 这三个信号能抓到，
//      哪怕它后来自己恢复了（「偶发」卡顿最需要这种记录）。
//   2. **IPC 全量埋点**：每条后端调用记录 begin/耗时/失败原因。
//      卡死时日志会停在 `ipc> #123 get_icon` 而没有对应的 `<`，直接定位到那一条。
//   3. **探活上报**：每 2s 给后端一次 `diag_ping`，并捎带当前状态。
//      主线程一卡，ping 就停，后端心跳里的 `front_idle` 会持续增长 —— 卡死现场。
//   4. **生命周期标记**：可见性 / 焦点 / 卸载。能区分「卡死」与「被系统冻结」。
//
// 落盘走**批量**通道（300ms 或攒够 40 行触发一次），避免日志本身把 IPC 打爆；
// 但 warn/error 立即落盘，保证崩溃前最后那条一定在文件里。

import { invoke } from "@tauri-apps/api/core";

/* ---------------- 可调参数 ---------------- */

/** 定时器漂移超过这个值就记一次主线程卡顿（ms） */
const LAG_WARN_MS = 1500;
/** rAF 帧间隔超过这个值就记一次渲染停顿（ms） */
const RAF_WARN_MS = 2000;
/** IPC 耗时超过这个值记 warn（ms） */
const SLOW_IPC_MS = 1000;
/** 定时器检测周期（ms） */
const LAG_TICK_MS = 500;
/** 探活周期（ms） */
const PING_MS = 2000;
/** 批量落盘节流（ms） */
const FLUSH_MS = 300;
/** 批量缓冲上限，防止 IPC 断了以后无限堆积 */
const MAX_BUFFER = 400;

/** 高频调用只记「开始」，不记成功（否则日志被刷屏） */
const HIGH_FREQ = new Set(["get_icon", "prewarm_icons", "desktop_heartbeat", "diag_ping"]);

/* ---------------- 内部状态 ---------------- */

let seq = 0;
let buffer: string[] = [];
let flushTimer: number | null = null;
let uiLagMs = 0;
let lastIpc = "-";
let flushFails = 0;
const inflight = new Map<number, string>();
const extraState: Record<string, string | number> = {};
/**
 * 连续失败多少次后停止尝试落盘。
 * 不设成「失败一次就永久关闭」：偶发一次失败不该让整个诊断链路哑掉。
 */
const MAX_FLUSH_FAILS = 8;

/* ---------------- 落盘 ---------------- */

function scheduleFlush() {
  if (flushTimer !== null) return;
  flushTimer = window.setTimeout(flush, FLUSH_MS);
}

function flush() {
  flushTimer = null;
  if (!buffer.length) return;
  if (flushFails >= MAX_FLUSH_FAILS) {
    buffer = [];
    return;
  }
  const lines = buffer;
  buffer = [];
  try {
    // 刻意用原始 invoke：走 tracedInvoke 会自己记录自己，无限递归
    void invoke("log_frontend_batch", { lines }).then(
      () => {
        flushFails = 0;
      },
      () => {
        flushFails += 1;
      },
    );
  } catch {
    flushFails += 1;
  }
}

function push(level: string, msg: string) {
  // 时间戳由后端统一加（本地时间 + 毫秒 + 线程），这里只带级别，避免重复
  buffer.push(`${level} ${msg}`);
  if (buffer.length >= MAX_BUFFER) flush();
  else scheduleFlush();
}

/** 立即落盘（不排队）—— 崩溃/卡死前必须保证这条已经在磁盘上 */
function pushNow(level: string, msg: string) {
  push(level, msg);
  // 把 push 里刚排上的定时器撤掉，否则会留下一个空跑的定时器
  if (flushTimer !== null) {
    window.clearTimeout(flushTimer);
    flushTimer = null;
  }
  flush();
}

export function logDebug(msg: string) {
  push("D", msg);
}
export function logInfo(msg: string) {
  push("I", msg);
}
export function logWarn(msg: string) {
  pushNow("W", msg);
}
export function logError(msg: string) {
  pushNow("E", msg);
}

/** 兼容旧调用点（App.tsx / main.tsx 里的 report） */
export function report(msg: string) {
  push("I", msg);
}

/** 往探活上报里塞业务状态，例如 diagSet("items", 89) */
export function diagSet(key: string, value: string | number) {
  extraState[key] = value;
}

/* ---------------- IPC 埋点 ---------------- */

/** 参数摘要：值太长就截断，避免日志里全是完整路径 */
function brief(args?: Record<string, unknown>): string {
  if (!args) return "";
  return Object.entries(args)
    .map(([k, v]) => {
      if (Array.isArray(v)) return `${k}=[${v.length}]`;
      const s = String(v);
      return `${k}=${s.length > 48 ? `${s.slice(0, 45)}…` : s}`;
    })
    .join(" ");
}

/**
 * 所有后端调用的统一入口。卡死排查时**先看这里**：
 * 出现 `ipc> #n xxx` 却没有对应的 `ipc< #n xxx`，说明就卡在那条命令上。
 */
export async function tracedInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const id = ++seq;
  const t0 = performance.now();
  inflight.set(id, cmd);
  lastIpc = cmd;
  logDebug(`ipc> #${id} ${cmd} ${brief(args)}`.trimEnd());
  try {
    const r = await invoke<T>(cmd, args);
    const dt = performance.now() - t0;
    inflight.delete(id);
    if (dt >= SLOW_IPC_MS) {
      logWarn(`ipc< #${id} ${cmd} 耗时 ${dt.toFixed(0)}ms（偏慢）`);
    } else if (!HIGH_FREQ.has(cmd)) {
      logDebug(`ipc< #${id} ${cmd} ok ${dt.toFixed(0)}ms`);
    }
    return r;
  } catch (e) {
    const dt = performance.now() - t0;
    inflight.delete(id);
    logError(`ipc! #${id} ${cmd} 失败 ${dt.toFixed(0)}ms :: ${e instanceof Error ? e.message : String(e)}`);
    throw e;
  }
}

/* ---------------- 主线程卡顿检测 ---------------- */

/** 超过这个时长的「停顿」基本不可能是主线程卡顿，而是机器休眠/挂起 */
const SLEEP_LIKE_MS = 60_000;

function hhmmss(d: Date): string {
  const p = (n: number, w = 2) => String(n).padStart(w, "0");
  return `${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`;
}

/**
 * 把一段「停顿」写成可读结论。
 *
 * 关键是要区分两种成因 —— 事后看现象完全一样，但含义天差地别：
 *   * 主线程被长任务占住（应用自身的问题）
 *   * 系统休眠 / 挂起（不是故障，时间戳会大段跳空）
 * 这里给出时间段和提示，Rust 侧的电源事件日志可与之互相印证。
 */
function describeStall(kind: string, gap: number) {
  const now = Date.now();
  const from = hhmmss(new Date(now - gap));
  const to = hhmmss(new Date(now));
  const hint =
    gap >= SLEEP_LIKE_MS
      ? `疑似系统休眠/挂起（与 app.log 里的 power 事件对照），非主线程卡顿`
      : `主线程被阻塞`;
  logWarn(`${kind}: 停顿 ${gap.toFixed(0)}ms（${from} → ${to}）${hint}`);
}

function startLagWatch() {
  // ① 定时器漂移：主线程被长任务占住时，回调会晚于预期触发，差值即阻塞时长
  let expected = performance.now() + LAG_TICK_MS;
  window.setInterval(() => {
    const now = performance.now();
    const lag = now - expected;
    expected = now + LAG_TICK_MS;
    uiLagMs = Math.max(0, lag);
    // 窗口不可见时浏览器会主动节流定时器，不能据此判定卡顿
    if (lag >= LAG_WARN_MS && document.visibilityState === "visible") {
      describeStall("ui-blocked", lag);
    }
  }, LAG_TICK_MS);

  // ② rAF 停顿：反映渲染是否真的在推进（定时器还能跑但渲染停了的情况）
  let rafLast = performance.now();
  const rafLoop = () => {
    const now = performance.now();
    const gap = now - rafLast;
    rafLast = now;
    if (gap >= RAF_WARN_MS && document.visibilityState === "visible") {
      describeStall("ui-stall", gap);
    }
    window.requestAnimationFrame(rafLoop);
  };
  window.requestAnimationFrame(rafLoop);

  // ③ longtask：Chromium 会直接告诉我们哪个长任务超时，附带归因
  try {
    const po = new PerformanceObserver((list) => {
      for (const e of list.getEntries()) {
        const att = (e as PerformanceEntry & { attribution?: { name?: string; containerName?: string }[] })
          .attribution;
        const who = att?.map((a) => a.name ?? a.containerName ?? "?").join(",") || "-";
        logWarn(`ui-longtask: ${e.duration.toFixed(0)}ms 来源=${who}`);
      }
    });
    po.observe({ entryTypes: ["longtask"] });
  } catch {
    /* 不支持就跳过，不影响其它检测 */
  }
}

/* ---------------- 探活 + 生命周期 ---------------- */

function startPing() {
  window.setInterval(() => {
    // 顺带把缓冲区推出去：保证「还活着」的时候日志最多滞后 2s 就落盘
    flush();
    const state = [
      `last_ipc=${lastIpc}`,
      `inflight=${inflight.size}`,
      `ui_lag=${uiLagMs.toFixed(0)}`,
      ...Object.entries(extraState).map(([k, v]) => `${k}=${v}`),
    ].join(" ");
    try {
      // 同样用原始 invoke：这条必须极快，不能有任何包装开销
      void invoke("diag_ping", { state }).catch(() => {});
    } catch {
      /* ignore */
    }
  }, PING_MS);
}

function markLifecycle() {
  document.addEventListener("visibilitychange", () => {
    logInfo(`lifecycle: visibility=${document.visibilityState}`);
    // 页面即将被冻结（隐藏后 WebView2 会停掉计时器），必须立刻把缓冲送出去，
    // 否则这些行会一直卡在内存里，直到进程被杀一起丢掉。
    if (document.visibilityState === "hidden") flush();
  });
  window.addEventListener("focus", () => logInfo("lifecycle: focus"));
  window.addEventListener("blur", () => logInfo("lifecycle: blur"));
  window.addEventListener("pagehide", () => pushNow("I", "lifecycle: pagehide"));
  window.addEventListener("unload", () => pushNow("I", "lifecycle: unload"));
}

/** 捕获全局错误 / 未处理拒绝 / React 的 console.error */
function hookErrors() {
  window.addEventListener("error", (e) => {
    logError(`error: ${e.message} @ ${e.filename}:${e.lineno}:${e.colno}`);
  });
  window.addEventListener("unhandledrejection", (e) => {
    const r = (e as PromiseRejectionEvent).reason;
    logError(`unhandledrejection: ${r instanceof Error ? `${r.message}\n${r.stack ?? ""}` : String(r)}`);
  });
  const origError = console.error.bind(console);
  console.error = (...args: unknown[]) => {
    try {
      logError(
        `console.error: ${args
          .map((a) => (a instanceof Error ? `${a.message}\n${a.stack ?? ""}` : String(a)))
          .join(" ")}`,
      );
    } catch {
      /* ignore */
    }
    origError(...(args as []));
  };
}

/** 必须在其它模块之前调用一次（boot.ts 里做） */
export function installDiag() {
  hookErrors();
  markLifecycle();
  startLagWatch();
  startPing();
  logInfo(
    `diag: 已启用 ua=${navigator.userAgent.slice(0, 80)} dpr=${window.devicePixelRatio} ` +
      `screen=${window.screen.width}x${window.screen.height}`,
  );
}

