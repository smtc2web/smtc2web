//! 单进程检测。
//!
//! 第二个实例启动时不再创建窗口，而是直接用默认浏览器打开运行中实例的
//! 网页，然后退出。各平台使用系统提供的互斥机制实现。

use crate::log_error;
use open::that;

#[cfg(target_os = "windows")]
use windows::Win32::Foundation::GetLastError;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WIN32_ERROR};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::CreateMutexW;

/// 运行中实例的网页地址；第二个实例据此把用户带到已经打开的服务上。
fn running_instance_url() -> String {
    let config = crate::config::Config::load().unwrap_or_default();
    format!("http://localhost:{}", config.server_port)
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

                if let Err(e) = that(running_instance_url()) {
                    log_error!("Failed to open browser: {}", e);
                }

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
                if let Err(e) = that(running_instance_url()) {
                    log_error!("Failed to open browser: {}", e);
                }

                Err("Application is already running".to_string())
            }
        }
    }
}

pub fn check_single_instance() -> Result<SingleInstance, String> {
    SingleInstance::new("smtc2web_single_instance_mutex")
}
