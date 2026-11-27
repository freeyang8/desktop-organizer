// .lnk 解析：IShellLinkW
//
// 关键：GetIconLocation 优先于 GetPath。
// 快捷方式本身没变、目标程序图标变了（如 Code.exe 更新）时，
// 仅凭目标路径无法判断缓存是否失效，必须把「图标资源路径 + 索引」纳入缓存键。

use serde::Serialize;

#[derive(Serialize)]
pub struct LnkInfo {
    pub target: Option<String>,
    pub args: Option<String>,
    pub working_dir: Option<String>,
    pub icon_path: Option<String>,
    pub icon_index: i32,
    /// 优先使用的图标来源（icon_path 优先，其次 target）
    pub icon_source: Option<String>,
}

#[tauri::command]
pub fn lnk_info(path: String) -> Option<LnkInfo> {
    resolve(&path)
}

#[cfg(windows)]
pub fn resolve(path: &str) -> Option<LnkInfo> {
    use windows::core::{HSTRING, Interface};
    use windows::Win32::System::Com::{
        CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM_READ,
    };
    use windows::Win32::Storage::FileSystem::WIN32_FIND_DATAW;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let pf: IPersistFile = link.cast().ok()?;
        pf.Load(&HSTRING::from(path), STGM_READ).ok()?;

        let mut tbuf = [0u16; 1024];
        let mut fd = WIN32_FIND_DATAW::default();
        let target = if link.GetPath(&mut tbuf, &mut fd, 0).is_ok() {
            let s = wide_to_string(&tbuf);
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        } else {
            None
        };

        let mut abuf = [0u16; 1024];
        let args = if link.GetArguments(&mut abuf).is_ok() {
            let s = wide_to_string(&abuf);
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        } else {
            None
        };

        let mut wbuf = [0u16; 1024];
        let working_dir = if link.GetWorkingDirectory(&mut wbuf).is_ok() {
            let s = wide_to_string(&wbuf);
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        } else {
            None
        };

        let mut ibuf = [0u16; 1024];
        let mut idx: i32 = 0;
        let icon_path = if link.GetIconLocation(&mut ibuf, &mut idx).is_ok() {
            let s = wide_to_string(&ibuf);
            if s.is_empty() {
                None
            } else {
                Some(s)
            }
        } else {
            None
        };

        let icon_source = icon_path.clone().or_else(|| target.clone());

        Some(LnkInfo {
            target,
            args,
            working_dir,
            icon_path,
            icon_index: idx,
            icon_source,
        })
    }
}

#[cfg(not(windows))]
pub fn resolve(_path: &str) -> Option<LnkInfo> {
    None
}

#[cfg(windows)]
fn wide_to_string(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

