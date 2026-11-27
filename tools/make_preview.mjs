// 生成「真实数据 + 真实图标」的设计预览页
//
//   1. 调用 desktop-organizer.exe --dump-preview 导出真实桌面数据（含图标 base64）
//   2. 把数据注入 preview/_template.html 的 __PREVIEW_DATA__ 占位符
//   3. 输出 preview/desktop-preview.html
//
// 用法： node tools/make_preview.mjs

import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync, existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "..");
const exe = join(root, "src-tauri", "target", "release", "desktop-organizer.exe");
const template = join(root, "preview", "_template.html");
const out = join(root, "preview", "desktop-preview.html");
const tmpJson = join(root, "preview", "_data.json");

if (!existsSync(exe)) {
  console.error("找不到可执行文件：" + exe);
  console.error("请先构建： cd src-tauri && cargo build --release --features custom-protocol");
  process.exit(1);
}

console.log("① 导出真实桌面数据（含真实图标）…");
if (process.argv.includes("--no-dump")) {
  if (!existsSync(tmpJson)) {
    console.error("缺少 " + tmpJson + "，请先运行： desktop-organizer.exe --dump-preview " + tmpJson);
    process.exit(1);
  }
  console.log("   跳过导出，复用已有的 " + tmpJson);
} else {
  const dump = execFileSync(exe, ["--dump-preview", tmpJson], { encoding: "utf8" });
  process.stdout.write("   " + dump.trim() + "\n");
}

const data = JSON.parse(readFileSync(tmpJson, "utf8"));
const withIcon = data.items.filter((i) => i.icon).length;
console.log(`   共 ${data.items.length} 项，其中 ${withIcon} 项拿到真实图标`);

console.log("② 注入模板…");
const tpl = readFileSync(template, "utf8");
// 防止文件名里出现 </script> 破坏内联 JSON
const safe = JSON.stringify(data).replace(/<\//g, "<\\/");
if (!tpl.includes("__PREVIEW_DATA__")) {
  console.error("模板缺少 __PREVIEW_DATA__ 占位符");
  process.exit(1);
}
writeFileSync(out, tpl.replace("__PREVIEW_DATA__", safe), "utf8");

const kb = (readFileSync(out).length / 1024).toFixed(0);
console.log(`③ 已生成： ${out}  (${kb} KB)`);

