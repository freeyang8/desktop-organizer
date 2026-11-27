import { useCallback, useEffect, useRef, useState } from "react";

/**
 * 右上角倒计时。
 *
 * 交互：胶囊按钮 → 点开下拉面板 → 选预设 / 填分钟数 → 开始后自动收起；
 * 收起态直接在按钮上显示剩余时间，运行中再点开可以暂停 / 重置。
 *
 * 计时用「绝对结束时间 - Date.now()」算剩余，不用累加 tick 次数：
 * WebView2 在窗口最小化或失焦时会被系统节流，累加式计时会越走越慢，
 * 绝对时间只在恢复时一次性对齐，剩下的时间永远是对的。
 */

type Props = {
  /** 到点提示，复用主界面的 toast */
  onDone: (msg: string) => void;
  /** 运行中 / 到点时要让顶部栏保持不透明，否则半透明状态下读不到时间 */
  onBusyChange: (busy: boolean) => void;
};

const PRESETS = [1, 3, 5, 10, 15, 30];
const DEFAULT_MIN = 5;

/** 毫秒 → mm:ss（超过 1 小时带 h:），分钟固定两位，避免 1:00 被读成 1 小时 */
function fmt(ms: number): string {
  const total = Math.max(0, Math.ceil(ms / 1000));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const s = total % 60;
  return `${h > 0 ? `${h}:` : ""}${String(m).padStart(2, "0")}:${String(s).padStart(2, "0")}`;
}

/** 到点提示音：现场合成两声「叮」，不引入音频文件 */
function chime() {
  try {
    const Ctx = window.AudioContext;
    if (!Ctx) return;
    const ctx = new Ctx();
    [0, 0.22].forEach((offset, i) => {
      const osc = ctx.createOscillator();
      const gain = ctx.createGain();
      osc.type = "sine";
      osc.frequency.value = i === 0 ? 880 : 1180;
      osc.connect(gain);
      gain.connect(ctx.destination);
      const t = ctx.currentTime + offset;
      gain.gain.setValueAtTime(0.0001, t);
      gain.gain.exponentialRampToValueAtTime(0.22, t + 0.02);
      gain.gain.exponentialRampToValueAtTime(0.0001, t + 0.18);
      osc.start(t);
      osc.stop(t + 0.2);
    });
    window.setTimeout(() => void ctx.close().catch(() => {}), 1500);
  } catch {
    /* 没有音频设备就算了，界面提示仍然在 */
  }
}

export default function CountdownTimer({ onDone, onBusyChange }: Props) {
  const [open, setOpen] = useState(false);
  const [total, setTotal] = useState(DEFAULT_MIN * 60_000);
  const [remain, setRemain] = useState(DEFAULT_MIN * 60_000);
  const [running, setRunning] = useState(false);
  const [done, setDone] = useState(false);
  const [custom, setCustom] = useState(String(DEFAULT_MIN));

  const wrapRef = useRef<HTMLDivElement>(null);
  const endAt = useRef(0);

  const busy = running || done;
  // 面板开着也算「活跃」：dock 平时是 0.14 透明度，面板是它的子元素，
  // 不一起提亮的话鼠标一移开面板就几乎看不见了
  useEffect(() => onBusyChange(busy || open), [busy, open, onBusyChange]);

  /* 计时 */
  useEffect(() => {
    if (!running) return;
    const tick = () => {
      const left = endAt.current - Date.now();
      if (left > 0) {
        setRemain(left);
        return;
      }
      setRemain(0);
      setRunning(false);
      setDone(true);
      onDone("⏱ 倒计时结束");
      chime();
    };
    tick();
    const id = window.setInterval(tick, 200);
    return () => window.clearInterval(id);
  }, [running, onDone]);

  /* 点面板外面 / Esc 收起 */
  useEffect(() => {
    if (!open) return;
    const onDown = (e: MouseEvent) => {
      if (!wrapRef.current?.contains(e.target as Node)) setOpen(false);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== "Escape") return;
      // 抢在外层的 Esc 之前处理，否则会顺带把窗口收起来
      e.stopPropagation();
      setOpen(false);
    };
    document.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey, true);
    };
  }, [open]);

  const start = useCallback((ms: number) => {
    if (!Number.isFinite(ms) || ms < 1000) return;
    endAt.current = Date.now() + ms;
    setTotal(ms);
    setRemain(ms);
    setDone(false);
    setRunning(true);
    setOpen(false); // 开始后自动收起，把桌面让出来
  }, []);

  const resume = useCallback(() => {
    if (remain <= 0) return;
    endAt.current = Date.now() + remain;
    setDone(false);
    setRunning(true);
  }, [remain]);

  const reset = useCallback(() => {
    setRunning(false);
    setDone(false);
    setRemain(total);
  }, [total]);

  // 纯设置态：没在跑、没到点、也没被暂停过 —— 只有这时才显示预设时长
  const setting = !running && !done && remain === total;

  const label = done ? "时间到" : setting ? "倒计时" : fmt(remain);

  return (
    <div className="timer-wrap" ref={wrapRef}>
      <button
        className={`timer-btn ${running ? "running" : ""} ${done ? "done" : ""}`}
        title="倒计时"
        onClick={() => setOpen((v) => !v)}
      >
        <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2">
          <circle cx="12" cy="13" r="8" />
          <path d="M12 9.5V13l2.5 2M9 2.5h6" />
        </svg>
        <span>{label}</span>
      </button>

      {open && (
        <div className="timer-panel">
          {setting ? (
            <>
              <div className="tp-title">设置倒计时</div>
              <div className="tp-presets">
                {PRESETS.map((m) => (
                  <button key={m} onClick={() => start(m * 60_000)}>
                    {m} 分
                  </button>
                ))}
              </div>
              <div className="tp-custom">
                <input
                  type="number"
                  min={1}
                  max={180}
                  value={custom}
                  onChange={(e) => setCustom(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter") start(Number(custom) * 60_000);
                  }}
                />
                <span className="tp-unit">分钟</span>
                <button className="primary" onClick={() => start(Number(custom) * 60_000)}>
                  开始
                </button>
              </div>
            </>
          ) : (
            <>
              <div className="tp-clock">{fmt(remain)}</div>
              <div className="tp-sub">
                {done ? "时间到" : running ? `共 ${fmt(total)}` : "已暂停"}
              </div>
              <div className="tp-row">
                {running ? (
                  <button onClick={() => setRunning(false)}>暂停</button>
                ) : done ? (
                  <button className="primary" onClick={() => start(total)}>
                    再来一次
                  </button>
                ) : (
                  <button className="primary" onClick={resume}>
                    继续
                  </button>
                )}
                <button onClick={reset}>重新设置</button>
              </div>
            </>
          )}
        </div>
      )}
    </div>
  );
}

