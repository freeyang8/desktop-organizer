# Phase 0 技术验证记录

> 本文件按《执行方案》Phase 0 的 D 组要求，强制记录**测试环境 / 步骤 / 结果**（含失败与降级决定）。
> 记录时间：2026-10-09 · 机器：本机（见 §1）

---

## 1. 测试环境

| 项 | 值 |
| --- | --- |
| 系统 | Windows 10.0.26200 x64 |
| CPU | 12th Gen Intel Core i5-12500H（16 线程） |
| 内存 | 16088 MB（约 15.7 GB） |
| DPI | 100%（96 DPI） |
| Node / npm | v22.22.2 / 10.9.7 |
| Rust | **1.99.0**（本次安装；方案要求 ≥ 1.90 ✅） |
| WebView2 | 已安装（运行时依赖满足） |
| MSVC / Windows SDK | 已安装 |

## 2. 本次交付物

```
Desktop_Organizer/
├─ src/                         React 19 + TS 前端（Phase 0 验证控制台）
├─ src-tauri/                   Tauri 2 后端
│  ├─ src/{lib,scan,classify,icon,lnk,wallpaper,window,persistence}.rs
│  ├─ tauri.conf.json           透明无边框窗口
│  └─ capabilities/default.json
├─ rules/default-rules.json     分类规则表（编译期内嵌）
├─ .cargo/config.toml           indexmap/Rust 1.99 兼容修复（见 §5）
├─ docs/phase0-verification.md  本文件
└─ tools/scan_probe.py          桌面扫描基线探测（已有）
```

后端模块与方案 §4.2 一致（`scan / classify / icon / lnk / wallpaper / window / persistence`）。

## 3. 复现步骤

```bash
# 1) 依赖
npm install

# 2) 无界面自检（核对扫描 / 图标 / lnk / 壁纸，输出文本）
cd src-tauri && cargo build
./target/debug/desktop-organizer.exe --selftest

# 3) 图形界面验证控制台
cd .. && npm run tauri dev        # 或 npm run tauri build 出安装包
```

界面内按钮：`点击穿透 开/关`、`窗口置顶 开/关`、`A4 · 连续切换穿透 20 次`、`扫描桌面`、
`保存验证结果 JSON`、`试透明背景`。右侧日志区（D 组）实时记录每一步。

## 4. 验证结果

### 4.1 已完成（有可复现的自动化证据）

| 项 | 结果 | 证据 |
| --- | --- | --- |
| 桌面扫描（用户 + 公共） | 原始 **43** / 过滤 **2** / 可展示 **41** / 文件夹 **13** / 文件 28 / `.lnk` **16** | 自检输出，与 `tools/scan_probe.py` 及方案基线**完全一致** |
| 公共桌面纳入 | `user 39 + public 4`，公共桌面 3 个快捷方式未漏 | 自检输出 `roots` |
| 属性过滤 | `desktop.ini` 被过滤；过滤名单 `desktop.ini / .ds_store / thumbs.db` | 自检输出 |
| 图标三级降级 | **缩略图 13 / 系统图标 28 / 失败 0**（41 项全部拿到真实图标，无需回退 SVG） | 自检输出 |
| `.lnk` 解析 | 16 个快捷方式全部解析出目标；`GetIconLocation` 命中时优先于 `GetPath`（如 Docker / PyCharm / 豆包 `icon.ico`） | 自检输出 |
| 壁纸只读采样 | 读到当前壁纸路径，亮度 **0.75 → tone=light**，全程只读 | 自检输出 |
| 应用数据目录不落桌面 | `%LOCALAPPDATA%\DesktopOrganizer`，判定 `数据目录是否落在桌面内: false` | 自检输出 |
| 透明无边框窗口创建 | 窗口标题 `桌面管理大师 · Phase 0 验证`，`Responding=true` | 进程查询 |
| 空载内存（初步） | **38.2 MB**（刚启动、未跑扫描；方案口径为「空闲 60s 后」） | 进程查询 |

### 4.2 待人工目视确认（Phase 0 的 A / B 组，本质是视觉现象，无法自动判定）

在图形界面中依次操作并观察，勾选确认：

- [ ] **A1** 窗口显示为透明（`试透明背景` 按钮 → 能看到背后的桌面/壁纸，且不出现黑块）
- [ ] **A2** `点击穿透 开` 后，鼠标可点到窗口下方的桌面图标；`关` 后恢复
- [ ] **A3** `窗口置顶 开/关` 生效；关闭时不长期遮挡其他窗口
- [ ] **A4** `连续切换穿透 20 次` 过程中/结束后，**透明区域或桌面背景是否变黑**（方案重点风险）
- [ ] **B1** 置顶状态下，任务栏 / 开始菜单 / 桌面右键**不被长期遮挡**
- [ ] **B2** 在 125% / 150% 缩放下窗口与内容显示正常（本机当前 100%）
- [ ] **B3** 双屏场景下窗口与命中正常（本机当前单屏，未验证）

> A4 的「变黑」是特定环境下的公开问题报告，**必须在真机上目视确认**；本程序只记录 API 调用成功率，不代替目视结论。

## 5. 环境问题与修复（重要）

1. **rustup 的 shim 为 0 字节**：`~/.cargo/bin/cargo.exe` 等硬链接创建失败（0 字节），`cargo` 无输出。
   修复：把 `rustup.exe` 复制为 `cargo.exe / rustc.exe / rustdoc.exe …`（rustup 的代理机制即按文件名分发）。
2. **`schemars 0.8.22` 编译失败（E0107）**：`indexmap 1.9.3` 的 `build.rs` 用 autocfg 探测 sysroot 里的
   `std`，在 Rust 1.99 下**探测失败**（build script 输出只有 `cargo:rustc-check-cfg=cfg(has_std)`，
   没有 `cargo:rustc-cfg=has_std`），于是 `IndexMap<K, V, S>` 失去默认参数 `S = RandomState`。
   修复：`.cargo/config.toml` 中 `rustflags = ["--cfg", "has_std"]`（该 cfg 仅 indexmap 使用，影响可控）。
   **待上游修复后可删除该文件。**

## 6. 与方案的偏差（需知悉）

| 偏差 | 说明 |
| --- | --- |
| React 18 → **React 19** | 官方脚手架当前版本给出 React 19 + TS 6 + Vite 8；对 Phase 0 验证无影响，按实际版本落地 |
| 规则表**编译期内嵌** | 第一版规则表用 `include_str!` 内嵌；运行时从磁盘读取并热更新留待 Phase 1 |
| 正则匹配**未接入** | 规则表已保留 `regex` 字段，实际匹配 Phase 1 实现 |
| 按区域穿透（`WM_NCHITTEST`）**未实现** | Phase 0 先验证**窗口级** `set_ignore_cursor_events` 是否可用、是否变黑；区域命中作为 A 组失败后的备选方案 |
| 持久化仅提供原子写原语 | `save_app_json / load_app_json` 已可用（原子写：临时文件 → rename），完整 settings/categories 模型留待 Phase 4 |
| 方案文档版本 | 磁盘上的 `执行方案.md` 为 **v3**；会话记忆中记录 v4 为最终版（含 Phase 0 K1–K8/O1–O5 拆分）。**两者内容不一致，建议以 v4 为准并回写磁盘** |

## 7. 结论与下一步

- Phase 0 中**可自动化验证的部分全部通过**：扫描口径、过滤、图标三级降级、`.lnk` 解析、壁纸只读、
  数据目录隔离、透明窗口创建、内存初步值。
- **A / B 组（穿透、变黑、遮挡、缩放、双屏）必须由人工在图形界面中目视确认**，见 §4.2 清单。
- 建议下一步：
  1. 运行 `npm run tauri dev`，按 §4.2 逐项打勾；
  2. 若 A4 出现变黑 → 按方案 §5.1 顺序处理：调窗口模型 → 调交互设计（降级为唤出期独占）；
  3. A / B 组全绿后再进入 Phase 1（扫描 → 分类 → 图标缓存的产品化实现）。

