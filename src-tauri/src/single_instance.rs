//! 单进程检测。
//!
//! 第二个实例启动时不再创建窗口，而是通过运行中实例的 Web 服务器
//! （`/__focus` 端点）通知其显示主窗口，然后退出。
//! 各平台使用系统提供的互斥机制实现。

use crate::{log_error, log_info};
use std::net::IpAddr;
use std::time::Duration;

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::GetLastError;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WIN32_ERROR};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::CreateMutexW;

/// 通知运行中的实例显示主窗口。
///
/// 复用已在运行的 Web 服务器（`/__focus` 仅接受本机请求）；第二个实例可能
/// 抢在第一个实例的服务器就绪前启动（如快速双击），因此短暂重试。
fn notify_running_instance() {
    let config = crate::config::Config::load().unwrap_or_default();
    let port = config.server_port;

    // 优先回环地址；服务器绑定在局域网地址时再用配置地址兜底。
    let mut urls = vec![format!("http://127.0.0.1:{port}/__focus")];
    if let Ok(ip) = config.address.trim().parse::<IpAddr>() {
        let host = match ip {
            IpAddr::V6(v6) => format!("[{v6}]"),
            IpAddr::V4(_) => ip.to_string(),
        };
        let candidate = format!("http://{host}:{port}/__focus");
        if !urls.contains(&candidate) {
            urls.push(candidate);
        }
    }

    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()
    else {
        log_error!("Failed to build HTTP client for focus request");
        return;
    };

    for _ in 0..5 {
        for url in &urls {
            if let Ok(response) = client.post(url).send()
                && response.status().is_success()
            {
                log_info!("Notified running instance to show main window");
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    log_error!("Running instance did not accept the focus request; cannot show its window");
}

#[cfg(target_os = "windows")]
pub struct SingleInstance {
    handle: HANDLE,
}

#[cfg(target_os = "windows")]
impl SingleInstance {
    fn new(name: &str) -> Result<Self, String> {
        let name_wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();

        // SAFETY: CreateMutexW expects a valid null-terminated UTF-16 name (we provide one).
        // The returned HANDLE is checked for validity and error code 183 (ERROR_ALREADY_EXISTS)
        // is handled. GetLastError must be called immediately after CreateMutexW per MSDN.
        unsafe {
            let handle_result = CreateMutexW(
                Some(std::ptr::null()),
                false,
                windows::core::PCWSTR(name_wide.as_ptr()),
            );

            let handle = match handle_result {
                Ok(h) => h,
                Err(_) => return Err("Failed to create mutex".to_string()),
            };

            if handle.is_invalid() {
                return Err("Failed to create mutex".to_string());
            }

            let error = GetLastError();
            if error == WIN32_ERROR(183) {
                let _ = CloseHandle(handle);

                notify_running_instance();

                return Err("Application is already running".to_string());
            }

            Ok(SingleInstance { handle })
        }
    }
}

#[cfg(target_os = "windows")]
impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: self.handle is a valid HANDLE from CreateMutexW, not yet closed (we own it).
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

#[cfg(target_os = "linux")]
pub struct SingleInstance {
    _guard: named_lock::NamedLockGuard,
}

#[cfg(target_os = "linux")]
impl SingleInstance {
    fn new(name: &str) -> Result<Self, String> {
        use named_lock::NamedLock;

        let lock: &'static NamedLock = Box::leak(Box::new(
            NamedLock::create(name).map_err(|e| format!("Failed to create mutex: {}", e))?,
        ));
        match lock.try_lock() {
            Ok(guard) => Ok(SingleInstance { _guard: guard }),
            Err(_) => {
                notify_running_instance();

                Err("Application is already running".to_string())
            }
        }
    }
}

pub fn check_single_instance() -> Result<SingleInstance, String> {
    SingleInstance::new("smtc2web_single_instance_mutex")
}
