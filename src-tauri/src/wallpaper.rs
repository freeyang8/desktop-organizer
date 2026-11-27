// 壁纸明暗自适应 · 只读
//
// 硬约束：绝不修改系统壁纸。
// 本模块只调用 IDesktopWallpaper::GetWallpaper 读取当前显示器壁纸路径，
// 不调用 SPI_SETDESKWALLPAPER，不写 HKCU\Control Panel\Desktop，不生成壁纸文件。
//
// 兜底（方案 §6.2）：路径为空 / 解码失败 / 采样超时 → 退回系统主题，绝不阻塞启动。
// 实现上把「读路径 + 解码」整体放进工作线程并设超时，命令本身为 async，
// 避免任何 COM 或解码异常拖住 UI。

use serde::Serialize;
use std::sync::mpsc;
use std::time::Duration;

const TIMEOUT_MS: u64 = 4000;

#[derive(Serialize)]
pub struct WallpaperInfo {
    pub path: Option<String>,
    pub brightness: Option<f32>,
    /// "light" | "dark"
    pub tone: String,
    /// "wallpaper" | "system-theme"
    pub source: String,
    pub error: Option<String>,
}

#[tauri::command]
pub fn wallpaper_info() -> WallpaperInfo {
    crate::persistence::log_app("wallpaper: cmd enter (sync)");
    let v = wallpaper_info_with_timeout();
    crate::persistence::log_app("wallpaper: cmd exit (sync)");
    v
}

pub fn wallpaper_info_with_timeout() -> WallpaperInfo {
    crate::persistence::log_app("wallpaper: worker enter");
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(probe());
    });
    match rx.recv_timeout(Duration::from_millis(TIMEOUT_MS)) {
        Ok(v) => {
            crate::persistence::log_app("wallpaper: worker got value");
            v
        }
        Err(_) => {
            crate::persistence::log_app("wallpaper: worker TIMEOUT");
            fallback("壁纸读取超时，已降级为系统主题")
        }
    }
}

fn probe() -> WallpaperInfo {
    match read_wallpaper_path() {
        Some(p) if !p.is_empty() => match sample_brightness(&p) {
            Some(b) => WallpaperInfo {
                path: Some(p),
                brightness: Some(b),
                tone: if b > 0.5 { "light" } else { "dark" }.to_string(),
                source: "wallpaper".to_string(),
                error: None,
            },
            None => {
                let (tone, err) = system_theme();
                WallpaperInfo {
                    path: Some(p),
                    brightness: None,
                    tone,
                    source: "system-theme".to_string(),
                    error: Some(err),
                }
            }
        },
        _ => {
            let (tone, err) = system_theme();
            WallpaperInfo {
                path: None,
                brightness: None,
                tone,
                source: "system-theme".to_string(),
                error: Some(err),
            }
        }
    }
}

fn fallback(msg: &str) -> WallpaperInfo {
    let (tone, _) = system_theme();
    WallpaperInfo {
        path: None,
        brightness: None,
        tone,
        source: "system-theme".to_string(),
        error: Some(msg.to_string()),
    }
}

#[cfg(windows)]
fn read_wallpaper_path() -> Option<String> {
    use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
    use windows::Win32::UI::Shell::{IDesktopWallpaper, DesktopWallpaper};
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        let dw: IDesktopWallpaper = CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL).ok()?;
        let p = dw.GetWallpaper(None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

#[cfg(not(windows))]
fn read_wallpaper_path() -> Option<String> {
    None
}

/// 平均亮度（0.0–1.0），失败返回 None
fn sample_brightness(path: &str) -> Option<f32> {
    let img = image::open(path).ok()?;
    let small = img.thumbnail(64, 64).to_rgb8();
    let mut sum = 0f64;
    let mut n = 0f64;
    for px in small.pixels() {
        let r = px[0] as f64 / 255.0;
        let g = px[1] as f64 / 255.0;
        let b = px[2] as f64 / 255.0;
        sum += 0.2126 * r + 0.7152 * g + 0.0722 * b;
        n += 1.0;
    }
    if n == 0.0 {
        None
    } else {
        Some((sum / n) as f32)
    }
}

#[cfg(windows)]
fn system_theme() -> (String, String) {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    match hkcu
        .open_subkey("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize")
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
    {
        Ok(v) => (
            if v == 1 { "light" } else { "dark" }.to_string(),
            "壁纸不可用，已退回系统主题".to_string(),
        ),
        Err(e) => ("dark".to_string(), format!("系统主题读取失败: {e}")),
    }
}

#[cfg(not(windows))]
fn system_theme() -> (String, String) {
    ("dark".to_string(), "非 Windows 平台".to_string())
}

