//! 单实例 + 进程间通信
//!
//! `CreateMutexW` **只能判断**另一个实例是否在运行，**不会唤起/显示/聚焦**它。
//! 因此第二实例必须通过**命名管道**请求现有实例做事，然后退出。
//!
//! 协议：一行一条命令，服务端回一行结果
//!   toggle  → 切换显示/隐藏
//!   detach  → 退出嵌入并恢复桌面图标
//!   status  → attached=true|false
//!
//! `--restore-icons` 在 GUI 创建之前独立执行；若整理器仍在运行（尤其仍在嵌入态），
//! 会**先请求现有实例 detach 并等待结果**，拿不到结果就明确报错，不假装恢复完成。

use std::sync::Mutex;

use windows::core::w;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::CreateMutexW;

const PIPE_NAME: &str = r"\\.\pipe\DesktopOrganizer.ipc";

static MUTEX: Mutex<Option<isize>> = Mutex::new(None);

/// 取得单实例互斥体。返回 false 表示已有实例在运行。
pub fn try_acquire() -> bool {
    unsafe {
        match CreateMutexW(None, windows::Win32::Foundation::BOOL(1), w!("Global\\DesktopOrganizer.SingleInstance")) {
            Ok(h) => {
                if GetLastError() == ERROR_ALREADY_EXISTS {
                    let _ = CloseHandle(h);
                    false
                } else {
                    *MUTEX.lock().unwrap() = Some(h.0 as isize);
                    true
                }
            }
            Err(_) => true, // 拿不到互斥体也不阻塞启动
        }
    }
}

/// 客户端：给现有实例发一条命令，返回它的回应
pub fn send_command(cmd: &str) -> Option<String> {
    unsafe {
        let name: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
        let h = CreateFileW(
            windows::core::PCWSTR(name.as_ptr()),
            0x4000_0000 | 0x8000_0000, // GENERIC_READ | GENERIC_WRITE
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            HANDLE::default(),
        )
        .ok()?;
        let line = format!("{cmd}\n");
        let mut written = 0u32;
        let _ = WriteFile(h, Some(line.as_bytes()), Some(&mut written), None);
        let mut buf = [0u8; 256];
        let mut read = 0u32;
        let ok = ReadFile(h, Some(&mut buf), Some(&mut read), None).is_ok();
        let _ = CloseHandle(h);
        if !ok || read == 0 {
            return None;
        }
        Some(String::from_utf8_lossy(&buf[..read as usize]).trim().to_string())
    }
}

/// 服务端：起一个线程循环接受命令
pub fn start_server<F>(handler: F)
where
    F: Fn(&str) -> String + Send + 'static,
{
    std::thread::Builder::new()
        .name("ipc-server".into())
        .spawn(move || unsafe {
            let name: Vec<u16> = PIPE_NAME.encode_utf16().chain(std::iter::once(0)).collect();
            loop {
                let h = match CreateNamedPipeW(
                    windows::core::PCWSTR(name.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    4096,
                    4096,
                    0,
                    None,
                ) {
                    h if h.0 as isize == -1 => {
                        std::thread::sleep(std::time::Duration::from_millis(500));
                        continue;
                    }
                    h => h,
                };
                if ConnectNamedPipe(h, None).is_err() && GetLastError().0 != 535 {
                    // 535 = ERROR_PIPE_CONNECTED（已连上）
                    let _ = CloseHandle(h);
                    continue;
                }
                let mut buf = [0u8; 256];
                let mut read = 0u32;
                let resp = if ReadFile(h, Some(&mut buf), Some(&mut read), None).is_ok() && read > 0 {
                    let cmd = String::from_utf8_lossy(&buf[..read as usize])
                        .trim()
                        .to_string();
                    handler(&cmd)
                } else {
                    "err".to_string()
                };
                let out = format!("{resp}\n");
                let mut written = 0u32;
                let _ = WriteFile(h, Some(out.as_bytes()), Some(&mut written), None);
                let _ = DisconnectNamedPipe(h);
                let _ = CloseHandle(h);
            }
        })
        .ok();
}

/// 进程是否已在运行
pub fn is_running() -> bool {
    send_command("status").is_some()
}

/// 让运行中的实例先退出嵌入（返回是否成功确认）
pub fn ask_detach(timeout_ms: u64) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms);
    while std::time::Instant::now() < deadline {
        if let Some(r) = send_command("detach") {
            return r.starts_with("ok");
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    false
}

#[allow(dead_code)]
fn _unused(_: HWND) {}

