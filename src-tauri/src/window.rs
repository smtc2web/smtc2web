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

/// 统一窗口关闭行为：轻量模式销毁窗口以释放 WebView 内存，否则隐藏到托盘。
pub(crate) fn attach_close_behavior<R: Runtime>(window: &WebviewWindow<R>) {
    let window_clone = window.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            let lightweight = APP_STATE
                .lock()
                .ok()
                .and_then(|state| state.config.lock().ok().map(|c| c.lightweight_mode))
                .unwrap_or(false);

            if !lightweight {
                api.prevent_close();
                let _ = window_clone.hide();
            } else {
                clear_window_restore_bounds();
            }
        }
    });
}

/// 显示主窗口；若轻量模式下窗口已被销毁，则按 tauri.conf 配置重建。
pub fn show_main_window<R: Runtime>(app: &tauri::AppHandle<R>) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
        return;
    }

    let Some(config) = app.config().app.windows.first().cloned() else {
        log_error!("找不到主窗口配置，无法重建窗口");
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
        Err(e) => log_error!("重建主窗口失败: {}", e),
    }
}
