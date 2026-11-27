// 通过 WebView2 的远程调试端口验证倒计时的真实 DOM 与交互
const CDP = "http://127.0.0.1:9222";
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function main() {
  let list;
  for (let i = 0; i < 20; i++) {
    try {
      list = await (await fetch(`${CDP}/json/list`)).json();
      if (list.length) break;
    } catch {
      /* 还没起来 */
    }
    await sleep(500);
  }
  if (!list || !list.length) {
    console.log("FAIL: 拿不到调试目标");
    return;
  }
  const page = list.find((t) => t.type === "page") || list[0];
  console.log("target:", page.url);

  const ws = new WebSocket(page.webSocketDebuggerUrl);
  let seq = 0;
  const pending = new Map();
  ws.addEventListener("message", (e) => {
    const msg = JSON.parse(e.data);
    if (msg.id && pending.has(msg.id)) {
      pending.get(msg.id)(msg);
      pending.delete(msg.id);
    }
  });
  await new Promise((r) => ws.addEventListener("open", r));

  const evalJs = (expr) =>
    new Promise((resolve) => {
      const id = ++seq;
      pending.set(id, (msg) => resolve(msg.result?.result?.value ?? msg.result?.exceptionDetails?.text));
      ws.send(
        JSON.stringify({
          id,
          method: "Runtime.evaluate",
          params: { expression: expr, returnByValue: true, awaitPromise: true },
        }),
      );
    });

  const show = async (name, expr, wait = 350) => {
    const v = await evalJs(expr);
    console.log(`${name}: ${JSON.stringify(v)}`);
    await sleep(wait);
    return v;
  };

  await show("页面就绪", `document.readyState`);
  await show("倒计时按钮存在", `!!document.querySelector('.timer-btn')`);
  await show("按钮初始文字", `document.querySelector('.timer-btn')?.innerText.trim()`);
  await show("点开面板", `document.querySelector('.timer-btn').click(); 1`);
  await show("面板出现", `!!document.querySelector('.timer-panel')`);
  await show("预设按钮数量", `document.querySelectorAll('.tp-presets button').length`);
  await show("自定义输入框", `!!document.querySelector('.tp-custom input')`);
  await show("面板打开时 dock 透明度", `getComputedStyle(document.querySelector('.dock')).opacity`);
  await show("点「1 分」", `document.querySelectorAll('.tp-presets button')[0].click(); 1`);
  await show("开始后自动收起", `!document.querySelector('.timer-panel')`);
  await show("按钮变成剩余时间", `document.querySelector('.timer-btn')?.innerText.trim()`, 1200);
  await show("倒计时在走", `document.querySelector('.timer-btn')?.innerText.trim()`, 1600);
  await show("运行中 dock 保持可见", `getComputedStyle(document.querySelector('.dock')).opacity`);
  await show("运行中再点开", `document.querySelector('.timer-btn').click(); 1`);
  await show("显示暂停按钮", `document.querySelector('.tp-row button')?.innerText.trim()`);
  await show("点暂停", `document.querySelector('.tp-row button').click(); 1`);
  await show("暂停后状态", `document.querySelector('.tp-sub')?.innerText.trim()`);
  await show("点重新设置", `document.querySelectorAll('.tp-row button')[1].click(); 1`);
  await show("回到预设列表", `document.querySelectorAll('.tp-presets button').length`);
  await show("重置后按钮文字", `document.querySelector('.timer-btn')?.innerText.trim()`);
  await show("控制台错误数", `window.__errCount ?? 0`);

  ws.close();
}

main().catch((e) => console.log("ERR", e.message));

