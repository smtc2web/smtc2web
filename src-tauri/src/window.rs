//! 主窗口的自定义标题栏控制。
//!
//! 窗口使用无边框外观，最小化/最大化/关闭与自定义最大化动画都由前端
//! 命令驱动；轻量模式下窗口会被销毁，再由托盘按需重建。

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tauri::{Manager, Runtime, WebviewWindow, WebviewWindowBuilder};

use crate::{APP_STATE, log_error};

/// 自定义窗口最大化动画使用的物理像素边界。
#[derive(Clone, Copy)]
struct WindowBounds {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

impl WindowBounds {
    fn from_window<R: Runtime>(window: &WebviewWindow<R>) -> Result<Self, String> {
        let position = window.outer_position().map_err(|e| e.to_string())?;
        let size = window.inner_size().map_err(|e| e.to_string())?;
        Ok(Self {
            x: position.x,
            y: position.y,
            width: size.width.max(1),
            height: size.height.max(1),
        })
    }
}

/// 自定义最大化前的窗口边界；Some 表示当前处于自定义最大化状态。
static WINDOW_RESTORE_BOUNDS: std::sync::LazyLock<Mutex<Option<WindowBounds>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

/// 防止连续点击最大化按钮时叠加多段动画。
static WINDOW_MAXIMIZE_ANIMATING: AtomicBool = AtomicBool::new(false);

const WINDOW_ANIM_MS: u64 = 220;
const WINDOW_ANIM_FRAME_MS: u64 = 16;

fn ease_out_cubic(t: f64) -> f64 {
    1.0 - (1.0 - t).powi(3)
}

fn lerp_i32(from: i32, to: i32, t: f64) -> i32 {
    (from as f64 + (to as f64 - from as f64) * t).round() as i32
}

fn lerp_u32(from: u32, to: u32, t: f64) -> u32 {
    (from as f64 + (to as f64 - from as f64) * t)
        .round()
        .max(1.0) as u32
}

async fn animate_window_bounds<R: Runtime>(
    window: &WebviewWindow<R>,
    from: WindowBounds,
    to: WindowBounds,
) -> Result<(), String> {
    let frames = (WINDOW_ANIM_MS / WINDOW_ANIM_FRAME_MS).max(1);
    for frame in 1..=frames {
        let progress = ease_out_cubic(frame as f64 / frames as f64);
        let bounds = WindowBounds {
            x: lerp_i32(from.x, to.x, progress),
            y: lerp_i32(from.y, to.y, progress),
            width: lerp_u32(from.width, to.width, progress),
            height: lerp_u32(from.height, to.height, progress),
        };
        let _ = window.set_position(tauri::PhysicalPosition::new(bounds.x, bounds.y));
        let _ = window.set_size(tauri::PhysicalSize::new(bounds.width, bounds.height));
        if frame < frames {
            tokio::time::sleep(Duration::from_millis(WINDOW_ANIM_FRAME_MS)).await;
        }
    }

    window
        .set_position(tauri::PhysicalPosition::new(to.x, to.y))
        .map_err(|e| e.to_string())?;
    window
        .set_size(tauri::PhysicalSize::new(to.width, to.height))
        .map_err(|e| e.to_string())
}

/// Wayland 不允许客户端设置窗口位置，最大化动画退化为系统原生行为。
fn can_animate_window_bounds() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::env::var_os("WAYLAND_DISPLAY").is_none()
    }
    #[cfg(not(target_os = "linux"))]
    {
        true
    }
}

fn maximized_window_bounds<R: Runtime>(window: &WebviewWindow<R>) -> Result<WindowBounds, String> {
    let monitor = window
        .current_monitor()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "无法获取当前显示器".to_string())?;
    let work_area = monitor.work_area();
    let outer = window.outer_size().map_err(|e| e.to_string())?;
    let inner = window.inner_size().map_err(|e| e.to_string())?;
    let inset_width = outer.width.saturating_sub(inner.width);
    let inset_height = outer.height.saturating_sub(inner.height);
    Ok(WindowBounds {
        x: work_area.position.x,
        y: work_area.position.y,
        width: work_area.size.width.saturating_sub(inset_width).max(1),
        height: work_area.size.height.saturating_sub(inset_height).max(1),
    })
}

pub(crate) fn clear_window_restore_bounds() {
    if let Ok(mut bounds) = WINDOW_RESTORE_BOUNDS.lock() {
        *bounds = None;
    }
}

fn is_custom_maximized() -> bool {
    WINDOW_RESTORE_BOUNDS
        .lock()
        .map(|bounds| bounds.is_some())
        .unwrap_or(false)
}

fn window_maximized_state<R: Runtime>(window: &WebviewWindow<R>) -> Result<bool, String> {
    Ok(window.is_maximized().map_err(|e| e.to_string())? || is_custom_maximized())
}

#[tauri::command]
pub(crate) async fn window_minimize(window: tauri::WebviewWindow) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn window_toggle_maximize(window: tauri::WebviewWindow) -> Result<bool, String> {
    if WINDOW_MAXIMIZE_ANIMATING.swap(true, Ordering::SeqCst) {
        return window_maximized_state(&window);
    }

    let result = async {
        // 系统原生最大化（双击标题栏、Win+Up、任务栏菜单）直接还原，
        // 避免自定义状态和系统状态互相覆盖。
        if window.is_maximized().map_err(|e| e.to_string())? {
            window.unmaximize().map_err(|e| e.to_string())?;
            clear_window_restore_bounds();
            return Ok(false);
        }

        if let Some(restore_bounds) = WINDOW_RESTORE_BOUNDS.lock().ok().and_then(|bounds| *bounds) {
            if can_animate_window_bounds() {
                let from = WindowBounds::from_window(&window)?;
                animate_window_bounds(&window, from, restore_bounds).await?;
            }
            clear_window_restore_bounds();
            return Ok(false);
        }

        if !can_animate_window_bounds() {
            window.maximize().map_err(|e| e.to_string())?;
            return Ok(true);
        }

        let from = WindowBounds::from_window(&window)?;
        let target = maximized_window_bounds(&window)?;
        if let Ok(mut bounds) = WINDOW_RESTORE_BOUNDS.lock() {
            *bounds = Some(from);
        }
        animate_window_bounds(&window, from, target).await?;
        Ok(true)
    }
    .await;

    WINDOW_MAXIMIZE_ANIMATING.store(false, Ordering::SeqCst);
    result
}

#[tauri::command]
pub(crate) async fn window_close(window: tauri::WebviewWindow) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn window_is_maximized(window: tauri::WebviewWindow) -> Result<bool, String> {
    window_maximized_state(&window)
}

/// 本模块注册的命令名，用于路由（见 [`crate::dispatch`]），须与 [`command_routes`] 一致。
pub(crate) static COMMANDS: &[&str] = &[
    "window_minimize",
    "window_toggle_maximize",
    "window_close",
    "window_is_maximized",
];

// 本模块命令的路由表。`generate_handler!` 生成的 `__cmd__*` 宏只在本模块可见，
// 因此必须在这里展开；新增命令时与上方 COMMANDS 同步补一行。
macro_rules! command_routes_inner {
    () => {
        tauri::generate_handler![
            window_minimize,
            window_toggle_maximize,
            window_close,
            window_is_maximized,
        ]
    };
}

/// 本模块的命令处理器（在定义处展开 `generate_handler!`，见 [`crate::dispatch`]）。
pub(crate) fn command_routes(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
    let routes: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = command_routes_inner!();
    routes(invoke)
}

/// 让窗口在 WebView 提交首帧之前就呈现与系统主题一致的底色。
///
/// 前端会等首帧内容就绪后才 `show()`，但 DWM 合成可能早于 WebView 首帧，
/// 若不在暗色模式下预置底色，就会闪出一帧白色。
pub(crate) fn apply_window_background<R: Runtime>(window: &WebviewWindow<R>) {
    let color = match window.theme() {
        Ok(tauri::Theme::Dark) => tauri::window::Color(14, 16, 19, 255),
        _ => tauri::window::Color(247, 248, 250, 255),
    };
    let _ = window.set_background_color(Some(color));
}

/// Windows 11 圆角适配：通过 DWM API 为无边框窗口启用原生圆角
#[cfg(target_os = "windows")]
pub(crate) fn apply_window_rounded_corners<R: Runtime>(window: &WebviewWindow<R>) {
    // ponytail: raw FFI to avoid windows crate version conflict with Tauri's bundled windows crate
    unsafe extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            dw_attribute: u32,
            pv_attribute: *const std::ffi::c_void,
            cb_attribute: u32,
        ) -> i32;
    }

    if let Ok(hwnd) = window.hwnd() {
        // DWMWA_WINDOW_CORNER_PREFERENCE = 33
        // DWMWCP_ROUND = 2
        let corner: u32 = 2;
        unsafe {
            DwmSetWindowAttribute(
                hwnd.0 as isize,
                33,
                &corner as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }
}

/// 当前配置是否启用轻量模式。
fn lightweight_mode_enabled() -> bool {
    APP_STATE
        .lock()
        .ok()
        .and_then(|state| state.config.lock().ok().map(|c| c.lightweight_mode))
        .unwrap_or(false)
}

/// 统一窗口关闭行为：轻量模式销毁窗口以释放 WebView 内存，否则隐藏到托盘。
pub(crate) fn attach_close_behavior<R: Runtime>(window: &WebviewWindow<R>) {
    let window_clone = window.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            if !lightweight_mode_enabled() {
                api.prevent_close();
                let _ = window_clone.hide();
            } else {
                clear_window_restore_bounds();
            }
        }
    });
}

/// Linux 轻量模式窗口生命周期代数。
///
/// 每次显示/重建窗口或安排回收都会递增；延时回收线程只在自己的代数仍是最新时
/// 才动手，因此同一轮窗口销毁触发的多次回收（启动路径 + Destroyed 事件）只会
/// 执行一次，窗口重新打开后旧的回收任务也会自动作废。
#[cfg(target_os = "linux")]
static WEBKIT_CLEANUP_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// 串行化 Linux 上的窗口重建与 WebKit 辅助进程回收，避免回收线程在
/// 「确认无窗口」与「发送信号」之间刚好有新窗口被创建，误杀新界面的进程。
#[cfg(target_os = "linux")]
static WEBKIT_LIFECYCLE_LOCK: std::sync::LazyLock<Mutex<()>> =
    std::sync::LazyLock::new(|| Mutex::new(()));

/// 取消尚未执行的 Linux WebKit 辅助进程回收。
#[cfg(target_os = "linux")]
fn cancel_pending_webkit_cleanup() {
    WEBKIT_CLEANUP_EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// 持有窗口生命周期锁，并把待执行的 WebKit 回收作废。
#[cfg(target_os = "linux")]
fn lock_window_lifecycle() -> std::sync::MutexGuard<'static, ()> {
    cancel_pending_webkit_cleanup();
    WEBKIT_LIFECYCLE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// 回收辅助进程后把 glibc 缓存中的空闲堆页还给系统，避免销毁 WebView 后
/// 主进程仍保留一大块已释放但未归还的常驻内存。
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim_process_heap() {
    // SAFETY: malloc_trim 只整理当前进程的堆，参数 0 表示尽可能释放空闲页。
    unsafe {
        libc::malloc_trim(0);
    }
}

#[cfg(all(target_os = "linux", not(target_env = "gnu")))]
fn trim_process_heap() {}

/// 轻量模式 Linux 适配（issue #51）：
///
/// Linux 上 Tauri 的 WebView 由 WebKitGTK 承载，其辅助进程（`WebKitWebProcess` /
/// `WebKitNetworkProcess` / `WebKitGPUProcess` / `WebKitStorageProcess`）是本进程
/// fork 出来的子进程，窗口销毁后它们未必随之退出，导致轻量模式下的后台内存占用
/// 远高于 Windows（WebView2 在最后一个控制器关闭后会自行退出）。
///
/// 本函数在窗口销毁后被调用：稍等片刻让 WebKit 走正常的退出路径，若确认仍无任何
/// WebView 窗口存活，则把滞留的辅助进程回收掉。WebKitGTK 的多进程架构按
/// “子进程随时可能崩溃”设计，重建窗口时会按需重新拉起辅助进程，不影响再次打开。
#[cfg(target_os = "linux")]
pub(crate) fn schedule_webkit_process_cleanup<R: Runtime>(app: &tauri::AppHandle<R>) {
    // 非轻量模式下窗口只是隐藏，WebView 与其辅助进程必须继续存活，不能回收。
    if !lightweight_mode_enabled() {
        return;
    }

    // 同一轮销毁可能从启动路径与 Destroyed 事件各调用一次：递增代数后，
    // 只有最后一次调度的线程会真正执行回收。
    let epoch = WEBKIT_CLEANUP_EPOCH.fetch_add(1, Ordering::SeqCst) + 1;

    // destroy 是异步完成的，调用时窗口可能仍挂在管理器上；
    // 「无存活 WebView 窗口」的判断统一放到延时线程里做。
    let app = app.clone();
    std::thread::spawn(move || {
        // 分片等待：期间窗口被重新打开（代数变化）就立即放弃本次回收。
        const GRACE_STEPS: usize = 10;
        const GRACE_STEP_MS: u64 = 100;
        for _ in 0..GRACE_STEPS {
            std::thread::sleep(Duration::from_millis(GRACE_STEP_MS));
            if WEBKIT_CLEANUP_EPOCH.load(Ordering::SeqCst) != epoch {
                return;
            }
        }

        let _lifecycle_guard = WEBKIT_LIFECYCLE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if WEBKIT_CLEANUP_EPOCH.load(Ordering::SeqCst) != epoch
            || !lightweight_mode_enabled()
            || !app.webview_windows().is_empty()
        {
            return;
        }

        let parent = std::process::id();
        let pids = collect_webkit_child_pids(std::path::Path::new("/proc"), parent);
        for pid in pids {
            // 只向「父进程是自己、可执行文件名精确匹配 WebKit 辅助进程」的子进程发信号。
            if unsafe { libc::kill(pid, libc::SIGKILL) } == 0 {
                crate::log_info!("Lightweight mode: reaped lingering WebKit helper process pid={pid}");
            }
        }
        trim_process_heap();
    });
}

/// 非 Linux 平台无需处理：Windows 的 WebView2 浏览器进程会在最后一个
/// WebView 关闭后自行退出，macOS 不使用本应用的媒体源。
#[cfg(not(target_os = "linux"))]
#[allow(dead_code)] // 调用点在 bootstrap.rs 的 Linux 分支里，其他平台只保留空实现
pub(crate) fn schedule_webkit_process_cleanup<R: Runtime>(_app: &tauri::AppHandle<R>) {}

/// WebKitGTK 辅助进程的可执行文件名（安装目录因发行版而异，basename 固定）。
#[cfg(target_os = "linux")]
const WEBKIT_HELPER_PROCESSES: &[&str] = &[
    "WebKitWebProcess",
    "WebKitNetworkProcess",
    "WebKitGPUProcess",
    "WebKitStorageProcess",
];

/// 从 `proc_root`（通常为 `/proc`）收集属于 `parent_pid` 的 WebKit 辅助进程 pid。
///
/// 单独成函数并注入 proc 根目录，便于用伪造目录做单元测试。
#[cfg(target_os = "linux")]
fn collect_webkit_child_pids(proc_root: &std::path::Path, parent_pid: u32) -> Vec<libc::pid_t> {
    let mut pids = Vec::new();
    let Ok(entries) = std::fs::read_dir(proc_root) else {
        return pids;
    };
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<libc::pid_t>() else {
            continue;
        };
        let Ok(status) = std::fs::read_to_string(entry.path().join("status")) else {
            continue;
        };
        let Some(ppid) = status.lines().find_map(|line| line.strip_prefix("PPid:")) else {
            continue;
        };
        let Ok(ppid) = ppid.trim().parse::<u32>() else {
            continue;
        };
        if ppid != parent_pid {
            continue;
        }
        // status 里的 Name 会被 comm 截断到 15 字符，改用 exe 链接目标判断完整名称。
        let Ok(exe) = std::fs::read_link(entry.path().join("exe")) else {
            continue;
        };
        let is_webkit_helper = exe
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| WEBKIT_HELPER_PROCESSES.contains(&name));
        if is_webkit_helper {
            pids.push(pid);
        }
    }
    pids
}

#[cfg(all(test, target_os = "linux"))]
mod webkit_cleanup_tests {
    use super::collect_webkit_child_pids;

    /// 在伪造的 proc 目录下建一个进程节点：status 带 PPid，exe 是指向指定名字的符号链接。
    fn fake_process(
        root: &std::path::Path,
        pid: u32,
        ppid: u32,
        exe_basename: &str,
    ) -> std::io::Result<()> {
        let dir = root.join(pid.to_string());
        std::fs::create_dir_all(&dir)?;
        // 模拟真实 /proc：status 的 Name 会被 comm 截断，识别只能依赖 exe。
        std::fs::write(dir.join("status"), format!("Name:\tWebKitNetworkPr\nPPid:\t{ppid}\n"))?;
        // read_link 读取的是链接里记录的目标路径字符串，不要求目标真实存在。
        std::os::unix::fs::symlink(
            format!("/usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/{exe_basename}"),
            dir.join("exe"),
        )
    }

    #[test]
    fn collects_only_webkit_helpers_of_the_given_parent() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path();
        let me = std::process::id();

        // 四个 WebKit 辅助进程，父进程是自己：应全部命中（Name 截断不影响）。
        fake_process(base, 1001, me, "WebKitWebProcess").unwrap();
        fake_process(base, 1002, me, "WebKitNetworkProcess").unwrap();
        fake_process(base, 1003, me, "WebKitGPUProcess").unwrap();
        fake_process(base, 1004, me, "WebKitStorageProcess").unwrap();
        // 同名但父进程不是自己：忽略。
        fake_process(base, 2001, me + 1, "WebKitWebProcess").unwrap();
        // 自己的孩子但不是 WebKit 辅助进程：忽略。
        fake_process(base, 3001, me, "smtc2web-helper").unwrap();
        // 非数字目录：忽略。
        std::fs::create_dir_all(base.join("not-a-pid")).unwrap();

        let mut pids = collect_webkit_child_pids(base, me);
        pids.sort_unstable();
        assert_eq!(pids, vec![1001, 1002, 1003, 1004]);
    }

    #[test]
    fn missing_proc_root_is_not_an_error() {
        let pids = collect_webkit_child_pids(std::path::Path::new("/nonexistent-proc"), 1);
        assert!(pids.is_empty());
    }
}

/// 主窗口的 AppHandle，Tauri 启动时登记。
///
/// 供非 Tauri 上下文（Web 服务器的 `/__focus` 端点）显示主窗口：
/// 第二个实例启动时通过 Web 服务器通知运行中的实例唤起窗口。
static MAIN_APP_HANDLE: std::sync::LazyLock<Mutex<Option<tauri::AppHandle<tauri::Wry>>>> =
    std::sync::LazyLock::new(|| Mutex::new(None));

/// 登记 AppHandle，供 `/__focus` 端点唤起主窗口。
pub(crate) fn set_main_app_handle(handle: &tauri::AppHandle<tauri::Wry>) {
    if let Ok(mut slot) = MAIN_APP_HANDLE.lock() {
        *slot = Some(handle.clone());
    }
}

/// 取已登记的 AppHandle 副本；None 表示 Tauri 尚未启动完成。
pub(crate) fn main_app_handle() -> Option<tauri::AppHandle<tauri::Wry>> {
    MAIN_APP_HANDLE.lock().ok().and_then(|slot| slot.clone())
}

/// 显示主窗口；若轻量模式下窗口已被销毁，则按 tauri.conf 配置重建。
pub fn show_main_window<R: Runtime>(app: &tauri::AppHandle<R>) {
    // Linux：显示或重建窗口会重新拉起 WebKit 辅助进程；先取消尚未执行的
    // 回收任务，并与回收线程互斥，避免新窗口刚启动就被误杀。
    #[cfg(target_os = "linux")]
    let _lifecycle_guard = lock_window_lifecycle();

    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    let Some(config) = app.config().app.windows.first().cloned() else {
        log_error!("Main window config not found; cannot rebuild window");
        return;
    };

    // 轻量模式销毁后重建的是全新窗口，旧的自定义最大化状态必须丢弃。
    clear_window_restore_bounds();
    WINDOW_MAXIMIZE_ANIMATING.store(false, Ordering::SeqCst);

    match WebviewWindowBuilder::from_config(app, &config).and_then(|b| b.build()) {
        Ok(window) => {
            apply_window_background(&window);
            #[cfg(target_os = "windows")]
            apply_window_rounded_corners(&window);
            attach_close_behavior(&window);

            // 不立即 show：等前端启动外壳绘制完成后再显示，
            // 否则会先露出 WebView 的空白表面。
            crate::PENDING_BOOT_SHOW.store(true, Ordering::SeqCst);
            crate::bootstrap::show_window_if_still_hidden(app.clone());
        }
        Err(e) => log_error!("Failed to rebuild main window: {}", e),
    }
}
