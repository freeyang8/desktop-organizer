# 桌面管理大师 · Desktop Organizer

Windows 桌面工具：扫描桌面文件 → 按类型自动分类 → 以「可视化大文件夹」磁贴呈现（磁贴内是**真实**图标/缩略图）
→ 点击磁贴展开查看全部内容 → 可直接打开文件。

技术栈：**Tauri 2 + React 19 + TypeScript + Rust**（Windows 原生 Shell COM 提取真实图标）。

## 硬约束（贯穿实现）

- **绝不修改系统壁纸**：透明无边框窗口叠加；壁纸相关 API **只读**，不写注册表、不生成壁纸文件。
- **不写脏注册表**：仅开机自启写 `HKCU\...\Run` 下本应用自己的一项（用户显式勾选）。
- **归类不改磁盘**：拖拽归类 / 移出分类只写 `%LOCALAPPDATA%` 里的 `categories.json`，真实文件原地不动。
- **删除只进回收站**：删除走 `IFileOperation + FOFX_RECYCLEONDELETE`（「必须回收」而不是「允许回收」），
  回收站不可用就整条失败，**不存在永久删除路径**。
- **桌面目录永不新增程序文件**：应用数据一律写 `%LOCALAPPDATA%\DesktopOrganizer\`。
- **改动磁盘的操作都必须二次确认**：重命名 / 移动 / 复制 / 删除，逐项记进 `logs\fileops.log`
  （源路径、目标、结果、失败原因）。

## 功能

| 功能 | 说明 |
| --- | --- |
| 自动分类 | 12 类规则（快捷方式/图片/设计稿/文档/表格/演示/视频/音频/压缩包/安装包/代码/文件夹）+ 其他兜底 |
| 自定义分类 | 右键「分类 → 新建分类」，按扩展名 / 文件名关键词匹配，可编辑可删除（删除会一并清掉指向它的归类） |
| 单独放置 | 归到「不分类」的文件豁免自动分类，以独立图标摆在桌面上 |
| 磁贴视图 | 圆角玻璃磁贴，内嵌 2×2（≤4 项）或 3×3（>4 项）**真实**图标预览，右上角数量角标 |
| 平铺视图 | 直接铺开全部图标；右键「查看」可切视图 / 切图标尺寸，按名称/大小/类型/修改日期排序 |
| 展开 | 点击磁贴 → 从磁贴位置 **FLIP 放大**为面板，展示内部全部文件（图标 + 文件名 + 大小/来源） |
| 打开 | 双击文件用系统默认程序打开；右键「打开方式 / 打开所在位置 / 属性」 |
| 搜索 | 实时过滤文件名 / 分类名 / 扩展名 |
| 拖拽归类 | 拖动文件到分类磁贴，或拖到展开面板底部的分类标签 → 只改应用数据 |
| 拖拽到真实文件夹 | 把文件拖到桌面上的某个文件夹图标上 → **真的移动文件**（走 Shell 操作，逐项回报失败原因） |
| 拖出应用 | 拖到浏览器 / 资源管理器时是真实的文件拖拽（`CF_HDROP` + `text/uri-list`） |
| 文件操作 | 剪切 / 复制 / 粘贴 / 新建文件夹 / 新建 txt / 删除到回收站；支持多选、框选、`Ctrl+A` |
| 右键菜单 | 打开 / 打开方式 / 剪切 / 复制 / 删除到回收站 / 重命名 / 属性 / 移到分类 / 恢复自动分类 |
| 重命名 | 二次确认，保留原扩展名，重名禁止覆盖，失败回报原因 |
| 桌面嵌入 | 窗口成为桌面层的一部分（壁纸之上、普通窗口之下），接管原桌面图标；退出/切回窗口模式自动恢复 |
| 主题 | 浅色 / 深色 / 自动（自动=按壁纸平均亮度自适应，读取失败退回系统主题） |
| 图标 | 三级降级（缩略图 → 系统图标 → 内置字形）+ 磁盘缓存；扫描后由**后端预热**整批图标 |
| 唤出 | 托盘图标（左键切换显隐）+ 全局热键 `Ctrl+Alt+D`；Esc 收起；可开启失焦自动收起 |
| 持久化 | `settings.json` / `categories.json` 原子写；**手动归类优先于自动分类**，重启后恢复 |
| 诊断日志 | 本地时间戳 + 级别 + 线程；按大小轮转；心跳/会话标记/异常终止检测，见「[排障](#排障日志怎么用)」 |
| 自检 | `桌面管理大师.exe --selftest` 输出可复现的扫描/图标/缓存/壁纸结果 |
| 真实桌面同步 | 把虚拟分类**落到真实桌面**：文件移入同名分类文件夹，磁贴内容仍与桌面一致；应用里改分类，真实文件跟着挪。默认关闭，可撤销 |

## 真实桌面同步（可选，默认关闭）

> 这条是唯一会**移动磁盘上真实文件**的功能。开关不打开就一个字节都不动。

**两个方向**（`src-tauri/src/sync.rs`）：

| 方向 | 触发 | 行为 |
| --- | --- | --- |
| 桌面 → 分类文件夹 | 设置里点「① 预览 → ② 执行整理」，或打开「自动同步新文件」 | 桌面顶层的文件按分类移入 `桌面\<分类名>\`；自动同步每 5s 扫一次，只搬**连续静置 15s** 的文件 |
| 分类文件夹 → 桌面 | 在应用里拖拽改了分类 / 标记「不分类」 | 真实文件挪到新分类文件夹；「不分类」的移回桌面顶层。仅在**已执行过整理**（`managed` 非空）时生效 |

**安全边界**（代码里的硬规则，不是文案）：

- 只**移动**，绝不删除；目标重名自动改名 `xxx (2).ext`，**绝不覆盖**
- 已有文件夹、隐藏/系统文件、过滤名单、公共桌面 → 一律不动（「已有文件夹也归档」需手动勾选）
- 首次整理前先预览，确认框里逐项列出 `源路径 → 目标路径`
- 每次移动写 `logs\fileops.log`：`SYNC MOVE OK/FAIL src=... dst=... reason=...`
- 「③ 撤销上一批」把文件移回桌面顶层，只删**空的、本功能创建的**文件夹
- 整理后扫描会把接管文件夹**展开**成磁贴内容（`expand_managed`），否则功能会把自己的界面搞坏

**无界面入口**（与设置面板三个按钮同一套后端逻辑，结果写 `logs\sync-cli.json`）：

```bash
./桌面管理大师.exe --sync-status                    # 当前接管的文件夹 / 能否撤销
./桌面管理大师.exe --sync-preview [--with-shortcuts] [--with-folders]   # 只读预览
./桌面管理大师.exe --sync-apply --with-shortcuts --yes                  # 执行（缺 --yes 直接拒绝）
./桌面管理大师.exe --sync-undo                      # 撤销上一批
./桌面管理大师.exe --sync-realign                   # 按当前分类重新归位（改过规则/归类后用）
```

> release 是 `windows_subsystem = "windows"`，从命令行跑**没有控制台**，所以结果统一落
> `%LOCALAPPDATA%\DesktopOrganizer\logs\sync-cli.json`，读文件判断成败。

## 构建与运行

```bash
npm install

# 1) 出独立可执行文件（推荐）
npm run build                                   # 先构建前端到 dist/
cd src-tauri
cargo build --release --features custom-protocol
#   产物：src-tauri/target/release/桌面管理大师.exe（双击即用，前端已内嵌）

# 2) 开发模式
npm run tauri dev

# 3) 无界面自检
./target/release/桌面管理大师.exe --selftest
```

> ⚠️ **必须带 `--features custom-protocol`**。
> Tauri 用 `dev = !custom-protocol` 决定「用内嵌资源」还是「用 devUrl」。不加这个 feature 时，
> 即使 `--release` 也会被当成开发构建 → 窗口空白、前端不执行（`--selftest` 不受影响）。
> `npm run tauri build` 会自动加上这个 feature。

> ⚠️ 不要用 `cargo run` / 直接跑 `target/debug/*.exe`：debug 构建同样走 devUrl，需要 Vite 在 1420 端口。

## 目录

```
src/                           React 前端
  App.tsx                      主界面（磁贴 / 搜索 / 右键 / 多选 / 设置 / 各类对话框）
  api.ts                       后端调用封装（统一走 tracedInvoke 埋点）
  diag.ts                      前端诊断：主线程卡顿 / IPC 埋点 / 探活 / 生命周期
  boot.ts                      诊断安装入口（必须在其它模块之前 import）
  drag.ts                      拖出应用：补 DownloadURL / text/uri-list，变成真实文件拖拽
  ui.ts                        格式化 / 兜底字形 / 路径规范化 / 搜索匹配
  types.ts                     与后端约定的数据结构
  components/FolderTile.tsx    可视化大文件夹磁贴
  components/FolderPanel.tsx   FLIP 展开面板 + 拖拽归类 + 拖到真实文件夹
  components/PopupMenu.tsx     右键菜单（多级 + 勾选态）
  components/CategoryDialog.tsx 自定义分类编辑
  components/SettingsPanel.tsx 设置抽屉
src-tauri/src/
  lib.rs                       命令注册 / 托盘 / 全局热键 / 启动日志 / --selftest
  diag.rs                      诊断日志核心：轮转 / 会话标记 / 心跳 / 崩溃兜底
  scan.rs                      SHGetKnownFolderPath 扫描 + 属性过滤 + 去重
  classify.rs                  分类规则引擎（内置规则 + 用户自定义）
  icon.rs                      三级降级 + 磁盘缓存 + 专用 STA 线程池 + 预热
  lnk.rs                       .lnk 解析（GetIconLocation 优先于 GetPath）
  wallpaper.rs                 壁纸亮度只读采样（带超时降级）
  window.rs                    透明 / 穿透 / 置顶 / 诊断
  persistence.rs               设置与手动归类持久化（原子写）；日志转发给 diag
  actions.rs                   重命名 / 开机自启（含启动自愈）
  fsops.rs                     移动 / 复制 / 回收站删除 / 剪贴板 / 打开与定位
  desktop.rs                   桌面嵌入：子类化 / 钉底 / 图标隐藏与恢复 / 看门狗
  recovery.rs                  崩溃恢复标记：改 Explorer 窗口前先落盘，启动自愈
  single_instance.rs           单实例互斥 + 命名管道 IPC（--quit / --restore-icons）
  dpi_gate.rs                  P0-0 DPI 可行性验证门（一次性探针）
rules/default-rules.json       分类规则表
docs/交付说明.md               交付说明与验证记录
docs/phase0-verification.md    Phase 0 技术验证记录
tools/scan_probe.py            桌面扫描基线探测
.cargo/config.toml             indexmap × Rust 1.99 兼容修复（见下）
```

## 应用数据（运行后生成，**不落桌面**）

```
%LOCALAPPDATA%\DesktopOrganizer\
├─ settings.json      用户设置
├─ categories.json    手动归类覆盖
├─ icon-cache\        图标/缩略图缓存
└─ logs\              见「排障：日志怎么用」
   ├─ app.log         主日志（会话标记 / 状态变化 / 警告 / panic）
   ├─ heartbeat.log   每 10s 一行心跳：进程还活着 + 当时内存/嵌入态/前端空闲多久
   ├─ frontend.log    前端：IPC 埋点 / 主线程卡顿 / 生命周期
   ├─ crash.log       硬崩溃（访问违例等）的异常码与地址
   └─ fileops.log     文件操作审计（源路径 / 目标 / 结果 / 失败原因）
```

> 日志按 2MB 轮转，各保留 3 个历史文件（`app.log.1` … `.3`），不会无限增长。

## 排障：日志怎么用

应用偶发「无响应」时，**先看日志，别急着杀进程**：

```bash
# 终端里直接打印各日志尾部（默认 60 行）
"src-tauri/target/release/桌面管理大师.exe" --logs 120
```

或者托盘右键 → **查看日志**，会打开日志目录。

### 关键判据

`heartbeat.log` 每行形如：

```
2026-10-16 09:33:47.409 [H] [24040 diag-heartbeat] up=20s mem=42MB thr=33 attached=0 hidden=0 vis=1 min=0 foc=1 front_idle=-1s last_ipc=scan_desktop inflight=1
```

| 现象 | 结论 |
| --- | --- |
| `heartbeat.log` **停止**更新 | 整个进程（含 Rust）卡死或被强杀。最后一行即现场（`up/mem/attached/hidden/vis/min`） |
| 心跳继续，`front_idle` 持续增长，且 `vis=1 min=0` | Rust 正常、**前端/WebView 卡住**。看 `last_ipc=` 就知道最后在跑哪条命令 |
| `front_idle=-1` 且已启动 > 30s | 前端**从未**上报过 —— WebView 没起来（加载失败 / 渲染进程没启动），与「跑着跑着卡住」是两回事 |
| `front_idle` 增长但 `vis=0` 或 `min=1` | **不是故障**：窗口不可见 / 最小化时 WebView2 本来就会被系统冻结 |
| `frontend.log` 出现 `ipc> #n xxx` 却没有对应的 `ipc< #n xxx` | 卡在那条 IPC 上，直接定位到具体命令与参数 |
| `app.log` 出现 `power: PBT_APMSUSPEND 系统即将睡眠` | 机器要睡了。**之后若有一大段时间空白，那是休眠不是卡死** —— 看 `power:` 事件即可区分 |
| `ui-stall` 的时长以**分钟/小时**计 | 大概率是休眠/挂起（消息里会直接给出时间段并提示），而非主线程卡顿 |

### 睡眠/唤醒的处理

日志实测：**每次系统唤醒后 WebView2 都可能爬不起来**，界面看得见但点不动。
恢复阶梯分三级，逐级加重：

| 级别 | 动作 | 触发时机 |
| --- | --- | --- |
| — | **唤醒后主动探测** | 唤醒后 20s 内前端没心跳 → 直接重载页面，不等宽限期 |
| ① | 抖动唤醒（改窗口尺寸触发重绘） | 前端无心跳超过 90s |
| ② | **重载前端页面**（前端重新初始化并重新嵌入） | ① 无效后 |
| ③ | 恢复桌面图标并退出嵌入 | ①② 都无效后 |

> 心跳线程**只用裸 Win32** 读窗口状态（`IsWindowVisible` / `IsIconic` / `GetForegroundWindow`）。
> 不能用 Tauri 的 `is_visible()` 等接口：它们会把消息投给主线程事件循环并阻塞等待回执，
> 主线程一卡，心跳就跟着卡死 —— 而那正是最需要它留下记录的时刻。

### 已经预置的线索

- **本地时间戳（含毫秒）**：能把日志和「大概九点二十卡了」直接对上，不用换算毫秒数。
- **线程 id + 名字**：区分是主线程还是某个 worker（`desktop-watchdog` / `diag-heartbeat` / `shell-reconcile` …）出问题。
- **`SESSION-START` / `SESSION-END`**：下次启动时若发现上次会话**没有结束标记**，会直接写一条
  `上次会话疑似【异常终止】…最后一条活动：…`，省去逐行翻日志。
- **`ui-blocked` / `ui-stall` / `ui-longtask`**：主线程被阻塞的时长与来源。**偶发卡顿但自己恢复了**的情况也能抓到。
- **`OP_LOCK 等待 …ms`**：全局串行锁排队过久。attach / detach / 托盘点击互相阻塞会表现为「点了没反应」。
- **`crash.log`**：访问违例这类**绕过 Rust panic 机制**的硬崩溃，原来日志里「进程凭空消失」多半是它。

## 已知环境问题

1. **`schemars 0.8.22` 在 Rust 1.99 下编译失败（E0107）**
   `indexmap 1.9.3` 的 `build.rs` 用 autocfg 探测 sysroot 里的 `std`，探测失败时不 emit `has_std`，
   导致 `IndexMap<K, V, S>` 失去默认类型参数。
   → 修法：`.cargo/config.toml` 里 `rustflags = ["--cfg", "has_std"]`。上游修复后可删除。
2. **rustup 的 shim 可能是 0 字节**（硬链接创建失败），`cargo` 无输出。
   → 修法：把 `rustup.exe` 复制成 `cargo.exe` / `rustc.exe` 等（rustup 按文件名分发）。
3. **系统代理会干扰 WebView2**：Tauri 在 Windows 上用 `http://tauri.localhost` 提供前端，
   若系统代理未放行该主机，页面会加载失败。
   早期曾用 `additionalBrowserArgs = "--no-proxy-server"` 绕过，**现已从 `tauri.conf.json` 移除**：
   该字段会导致同进程内创建第二个 webview 失败（WebView2 `0x8007139F` ERROR_INVALID_STATE），
   而移除后主程序一切正常，说明它本来就不必要。真遇到代理拦截时，优先在系统代理里放行
   `tauri.localhost`，不要把这个字段加回去。

## 文档

- 交付说明与验证记录：`docs/交付说明.md`
- Phase 0 技术验证记录：`docs/phase0-verification.md`

