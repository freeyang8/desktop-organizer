// 前端诊断：把 JS 错误/未处理拒绝回传到 %LOCALAPPDATA%\DesktopOrganizer\logs\frontend.log
// 必须在其它模块之前被 import，才能捕获到后续模块的加载错误。
import { invoke } from "@tauri-apps/api/core";

export function report(msg: string) {
  try {
    invoke("log_frontend", { msg }).catch(() => {});
  } catch {
    /* ignore */
  }
}

window.addEventListener("error", (e) => {
  report(`error: ${e.message} @ ${e.filename}:${e.lineno}:${e.colno}`);
});

window.addEventListener("unhandledrejection", (e) => {
  const reason = (e as PromiseRejectionEvent).reason;
  report(`unhandledrejection: ${reason instanceof Error ? `${reason.message}\n${reason.stack}` : String(reason)}`);
});

// React 会把渲染期错误经 console.error 输出，这里一并回传
const origError = console.error.bind(console);
console.error = (...args: unknown[]) => {
  try {
    report(
      `console.error: ${args
        .map((a) =>
          a instanceof Error ? `${a.message}\n${a.stack ?? ""}` : String(a),
        )
        .join(" ")}`,
    );
  } catch {
    /* ignore */
  }
  origError(...(args as []));
};

report("boot: boot.ts loaded");

