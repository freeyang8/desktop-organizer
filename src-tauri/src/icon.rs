// 图标提取 · 三级降级 + 磁盘缓存
//
// 1. IShellItemImageFactory::GetImage(size, SIIGBF_THUMBNAILONLY) → 真实内容缩略图
// 2. 失败 → GetImage(size, SIIGBF_ICONONLY)                      → 系统图标
// 3. 失败 → 返回 None（前端用内置图标兜底）
//
// 注意：SIIGBF_THUMBNAILONLY 与 SIIGBF_ICONONLY 互斥，不可组合。
// 缩略图提取可能耗时，本函数在 Tauri 的异步线程池中执行，绝不阻塞 UI。
//
// 缓存键按资源类型设计：普通文件用「路径 + size + mtime + 文件大小」；
// 快捷方式额外纳入「解析出的图标资源路径 + 索引」（目标程序更新后图标会变）。

use serde::Serialize;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender, TrySendError};
use std::sync::OnceLock;

use crate::persistence;

const CACHE_MAX_FILES: usize = 5000;
/// 图标提取工作线程数（每个线程一个 STA 公寓）
const WORKERS: usize = 4;

#[derive(Serialize)]
pub struct IconPayload {
    /// "thumbnail" | "icon"
    pub source: String,
    pub width: u32,
    pub height: u32,
    pub png_base64: String,
    /// 是否命中磁盘缓存
    pub cached: bool,
}

/* ---------------- 专用 STA 线程池 ----------------
 *
 * Shell 的 COM 对象（IShellItemImageFactory / IShellLink）必须在 STA 公寓中使用。
 * 直接在 tokio 的阻塞线程里调用会出现挂起（线程公寓状态被复用/需要向主 STA 封送）。
 * 这里为每个工作线程单独 CoInitializeEx(APARTMENTTHREADED)，COM 调用全程留在该线程内。
 */

struct Job {
    path: String,
    size: u32,
    reply: Sender<Option<IconPayload>>,
}

struct Pool {
    senders: Vec<SyncSender<Job>>,
    rr: AtomicUsize,
}

/// COM 初始化守卫：正确检查 `CoInitializeEx` 返回值，并在离开作用域时配对 `CoUninitialize`。
/// `RPC_E_CHANGED_MODE`(0x80010106) 表示本线程已是其它套间模型，此时**不能**调用 CoUninitialize。
#[cfg(windows)]
struct ComGuard {
    should_uninit: bool,
}

#[cfg(windows)]
impl ComGuard {
    fn init() -> Self {
        use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
        use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Self {
                should_uninit: true,
            }
        } else {
            if hr == RPC_E_CHANGED_MODE {
                // 已是其它套间：可用，但不归我们释放
                persistence::log_app("icon: CoInitializeEx = RPC_E_CHANGED_MODE（沿用既有套间）");
            } else {
                persistence::log_app(&format!("icon: CoInitializeEx 失败 hr=0x{:08X}", hr.0));
            }
            Self {
                should_uninit: false,
            }
        }
    }
}

#[cfg(windows)]
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// 每个 worker 的队列上限。超出的**预热**任务直接丢弃（前台请求会阻塞等待，不丢）。
const QUEUE_BOUND: usize = 64;

fn pool() -> &'static Pool {
    static P: OnceLock<Pool> = OnceLock::new();
    P.get_or_init(|| {
        let mut senders = Vec::with_capacity(WORKERS);
        for i in 0..WORKERS {
            // ★ 有界队列：避免大桌面（1000+ 文件）时任务无限堆积、内存暴涨
            let (tx, rx) = sync_channel::<Job>(QUEUE_BOUND);
            std::thread::Builder::new()
                .name(format!("icon-worker-{i}"))
                .spawn(move || {
                    #[cfg(windows)]
                    let _com = ComGuard::init();
                    while let Ok(job) = rx.recv() {
                        let r = extract_cached(&job.path, job.size);
                        let _ = job.reply.send(r);
                    }
                    // ComGuard 在此 Drop → CoUninitialize
                })
                .expect("spawn icon worker");
            senders.push(tx);
        }
        Pool {
            senders,
            rr: AtomicUsize::new(0),
        }
    })
}

/// 图标预热：扫描后由后端把整批图标写进磁盘缓存（不依赖前端 JS 的活跃度）。
/// 这样即使前端渲染慢或被系统节流，缓存也会被填满，下次启动即秒开。
pub fn prewarm(paths: Vec<String>, size: u32) {
    let p = pool();
    let mut skipped = 0usize;
    let mut queued = 0usize;
    for path in paths {
        let key = cache_key(&path, size);
        // ★ 已有缓存（含负缓存）就不用再排队 —— 原来会对每个文件重复入队，
        //   与前端的前台请求叠加后任务量翻倍（1000 文件 → 2000 任务）
        if cache_get(&key).is_some() || cache_is_negative(&key) {
            skipped += 1;
            continue;
        }
        let idx = p.rr.fetch_add(1, Ordering::Relaxed) % p.senders.len();
        let (tx, _rx) = channel();
        match p.senders[idx].try_send(Job {
            path,
            size,
            reply: tx,
        }) {
            Ok(()) => queued += 1,
            // 队列满：预热是尽力而为，直接丢弃，等前台请求时再取
            Err(TrySendError::Full(_)) => skipped += 1,
            Err(TrySendError::Disconnected(_)) => break,
        }
    }
    persistence::log_app(&format!(
        "icon: prewarm 排队 {queued} / 跳过（已缓存或队列满）{skipped} / 共 {}",
        queued + skipped
    ));
}

#[tauri::command]
pub fn prewarm_icons(paths: Vec<String>, size: Option<u32>) -> usize {
    let size = size.unwrap_or(64).clamp(16, 256);
    let n = paths.len();
    prewarm(paths, size);
    n
}

#[tauri::command]
pub async fn get_icon(path: String, size: Option<u32>) -> Option<IconPayload> {
    let size = size.unwrap_or(64).clamp(16, 256);
    let p = pool();
    let idx = p.rr.fetch_add(1, Ordering::Relaxed) % p.senders.len();
    let (tx, rx) = channel();
    // 有界队列下 send 可能阻塞 → 放到阻塞线程里等，避免卡住 async 运行时。
    // 前台请求**不丢弃**（只有预热会丢）。
    let tx2: SyncSender<Job> = p.senders[idx].clone();
    tauri::async_runtime::spawn_blocking(move || {
        if tx2
            .send(Job {
                path,
                size,
                reply: tx,
            })
            .is_err()
        {
            return None;
        }
        rx.recv().ok().flatten()
    })
    .await
    .ok()
    .flatten()
}

/* ---------------- 缓存 ---------------- */

fn cache_key(path: &str, size: u32) -> String {
    let mut h = DefaultHasher::new();
    persistence::normalize_key(path).hash(&mut h);
    size.hash(&mut h);
    if let Ok(m) = std::fs::metadata(path) {
        m.len().hash(&mut h);
        if let Ok(t) = m.modified() {
            if let Ok(d) = t.duration_since(std::time::UNIX_EPOCH) {
                d.as_millis().hash(&mut h);
            }
        }
    }
    // 快捷方式：图标资源可能随目标程序更新而变
    let lower = path.to_lowercase();
    if lower.ends_with(".lnk") || lower.ends_with(".url") {
        if let Some(info) = crate::lnk::resolve(path) {
            info.icon_source.hash(&mut h);
            info.icon_index.hash(&mut h);
        }
    }
    format!("{:016x}", h.finish())
}

fn cache_get(key: &str) -> Option<(String, Vec<u8>)> {
    let dir = persistence::icon_cache_dir();
    for (suffix, source) in [(".thumb.png", "thumbnail"), (".icon.png", "icon")] {
        let p = dir.join(format!("{key}{suffix}"));
        if let Ok(bytes) = std::fs::read(&p) {
            return Some((source.to_string(), bytes));
        }
    }
    None
}

fn cache_is_negative(key: &str) -> bool {
    persistence::icon_cache_dir()
        .join(format!("{key}.none"))
        .exists()
}

fn cache_put(key: &str, source: &str, png: &[u8]) {
    let dir = persistence::icon_cache_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let suffix = if source == "thumbnail" {
        ".thumb.png"
    } else {
        ".icon.png"
    };
    let _ = std::fs::write(dir.join(format!("{key}{suffix}")), png);
    // ★ 正常缓存也要修剪：否则 PNG 缓存会无限增长（原来只在写负缓存时才修剪）
    maybe_prune();
}

fn cache_put_negative(key: &str) {
    let dir = persistence::icon_cache_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let _ = std::fs::write(dir.join(format!("{key}.none")), b"");
    maybe_prune();
}

/// 节流版修剪。
///
/// `prune_cache` 要遍历整个缓存目录（上限 5000 个文件）。原来**每写一个图标**
/// 就全量扫一遍，5000 项时等于 5000×5000 次目录项 stat —— 缓存越大越慢。
/// 改成每 128 次写入才真正检查一次，容量控制的效果不变。
fn maybe_prune() {
    static WRITES: AtomicUsize = AtomicUsize::new(0);
    if WRITES.fetch_add(1, Ordering::Relaxed) % 128 != 0 {
        return;
    }
    prune_cache();
}

/// 简单容量控制：超过上限时按修改时间删除最旧的文件。
fn prune_cache() {
    let dir = persistence::icon_cache_dir();
    let Ok(rd) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut files: Vec<(PathBuf, std::time::SystemTime)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            if m.is_file() {
                Some((e.path(), m.modified().unwrap_or(std::time::UNIX_EPOCH)))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= CACHE_MAX_FILES {
        return;
    }
    files.sort_by_key(|(_, t)| *t);
    let excess = files.len() - CACHE_MAX_FILES;
    for (p, _) in files.into_iter().take(excess) {
        let _ = std::fs::remove_file(p);
    }
}

/* ---------------- 提取 ---------------- */

pub fn extract_cached(path: &str, size: u32) -> Option<IconPayload> {
    let key = cache_key(path, size);
    if let Some((source, png)) = cache_get(&key) {
        use base64::Engine;
        return Some(IconPayload {
            source,
            width: size,
            height: size,
            png_base64: base64::engine::general_purpose::STANDARD.encode(png),
            cached: true,
        });
    }
    if cache_is_negative(&key) {
        return None;
    }
    match extract(path, size) {
        Some(p) => {
            cache_put(&key, &p.source, &base64_png_bytes(&p));
            Some(p)
        }
        None => {
            cache_put_negative(&key);
            None
        }
    }
}

fn base64_png_bytes(p: &IconPayload) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(p.png_base64.as_bytes())
        .unwrap_or_default()
}

#[cfg(windows)]
pub fn extract(path: &str, size: u32) -> Option<IconPayload> {
    // 用配对的 ComGuard：原来这里裸调 CoInitializeEx 且从不 CoUninitialize，
    // 每提取一个图标就把本线程的 COM 初始化计数 +1（只增不减）。
    let _com = ComGuard::init();
    if let Some(p) = get_image(path, size, true) {
        return Some(p);
    }
    get_image(path, size, false)
}

#[cfg(not(windows))]
pub fn extract(_path: &str, _size: u32) -> Option<IconPayload> {
    None
}

#[cfg(windows)]
fn get_image(path: &str, size: u32, thumbnail: bool) -> Option<IconPayload> {
    use windows::core::HSTRING;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_ICONONLY, SIIGBF_THUMBNAILONLY,
    };

    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let flags = if thumbnail {
            SIIGBF_THUMBNAILONLY
        } else {
            SIIGBF_ICONONLY
        };
        let hbmp = factory
            .GetImage(
                SIZE {
                    cx: size as i32,
                    cy: size as i32,
                },
                flags,
            )
            .ok()?;
        let converted = hbitmap_to_rgba(hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let (w, h, rgba) = converted?;
        let png = encode_png(w, h, &rgba)?;
        use base64::Engine;
        Some(IconPayload {
            source: if thumbnail { "thumbnail" } else { "icon" }.to_string(),
            width: w,
            height: h,
            png_base64: base64::engine::general_purpose::STANDARD.encode(png),
            cached: false,
        })
    }
}

/// HBITMAP(32bpp BGRA) → RGBA8；Shell 返回的位图为预乘 alpha，这里反预乘。
#[cfg(windows)]
unsafe fn hbitmap_to_rgba(
    hbmp: windows::Win32::Graphics::Gdi::HBITMAP,
) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Gdi::{
        GetDC, GetDIBits, GetObjectW, ReleaseDC, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HGDIOBJ,
    };

    let mut bm = BITMAP::default();
    let got = GetObjectW(
        HGDIOBJ(hbmp.0),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut _ as *mut _),
    );
    if got == 0 {
        return None;
    }
    // 尺寸校验：异常 Shell 扩展可能返回负数或超大尺寸 → 直接拒绝，避免溢出/内存耗尽
    const MAX_DIM: i32 = 4096;
    if bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > MAX_DIM || bm.bmHeight > MAX_DIM {
        return None;
    }
    let w = bm.bmWidth as u32;
    let h = bm.bmHeight as u32;
    let Some(buf_len) = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return None;
    };

    let hdc = GetDC(None);
    if hdc.0.is_null() {
        return None;
    }
    let mut bi = BITMAPINFO::default();
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = w as i32;
    bi.bmiHeader.biHeight = -(h as i32); // 自顶向下
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB.0;

    let mut buf = vec![0u8; buf_len];
    let lines = GetDIBits(
        hdc,
        hbmp,
        0,
        h,
        Some(buf.as_mut_ptr() as *mut _),
        &mut bi,
        DIB_RGB_COLORS,
    );
    ReleaseDC(None, hdc);
    if lines == 0 {
        return None;
    }

    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2); // BGRA -> RGBA
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            px[0] = ((px[0] as u32 * 255) / a).min(255) as u8;
            px[1] = ((px[1] as u32 * 255) / a).min(255) as u8;
            px[2] = ((px[2] as u32 * 255) / a).min(255) as u8;
        }
    }
    Some((w, h, buf))
}

#[cfg(windows)]
fn encode_png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let img = image::RgbaImage::from_raw(w, h, rgba.to_vec())?;
    let dynimg = image::DynamicImage::ImageRgba8(img);
    let mut cur = std::io::Cursor::new(Vec::new());
    dynimg.write_to(&mut cur, image::ImageFormat::Png).ok()?;
    Some(cur.into_inner())
}

