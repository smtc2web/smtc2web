//! 应用启动流程。
//!
//! 顺序：日志 → 单实例检查 → 配置与主题目录 → 后台媒体监听 → Web 服务器
//! → Tauri 窗口/托盘。退出时收尾关闭 Web 服务器。

use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::Manager;

use crate::single_instance::check_single_instance;
use crate::web_server::{self, start_server};
#[cfg(target_os = "windows")]
use crate::window::apply_window_rounded_corners;
use crate::window::{apply_window_background, attach_close_behavior};
use crate::{
    APP_STATE, PENDING_BOOT_SHOW, Shared, commands, config, dispatch, i18n, logger, media,
    theme_manager, tray,
};
use crate::{log_error, log_info, log_warn};

/// 兜底：若页面加载失败（如 dev server 未启动），启动外壳永远不会就绪，
/// 也不能让窗口一直不可见。超时后直接显示。
///
/// 用 swap 消费标记：外壳已经就绪时不会重复显示，也不会把用户在 3 秒内
/// 主动关掉的窗口重新唤出。
pub(crate) fn show_window_if_still_hidden<R: tauri::Runtime>(app: tauri::AppHandle<R>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        if !PENDING_BOOT_SHOW.swap(false, Ordering::SeqCst) {
            return;
        }
        if let Some(window) = app.get_webview_window("main") {
            log_warn!("Boot shell not ready; showing window after timeout");
            let _ = window.show();
            let _ = window.set_focus();
        }
    });
}

/// 解析配置中的监听地址，非法时回退到 127.0.0.1。
fn resolve_address(config: &config::Config) -> IpAddr {
    config.address.trim().parse::<IpAddr>().unwrap_or_else(|_| {
        log_warn!(
            "Invalid listen address '{}' in config; falling back to 127.0.0.1",
            config.address
        );
        IpAddr::from([127, 0, 0, 1])
    })
}

/// 清理历史遗留的开机自启动注册表项（开机自启动功能已移除）
fn cleanup_autostart_registry() {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::System::Registry::{
            HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW,
            RegDeleteValueW,
        };
        use windows::core::PCWSTR;

        let subkey = windows::core::w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
        let value_name = windows::core::w!("smtc2web");

        unsafe {
            let mut hkey = std::mem::zeroed();
            let result = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                subkey,
                Some(0u32),
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_WRITE,
                None,
                &mut hkey,
                None,
            );
            if result.is_err() {
                return;
            }
            // 删除历史遗留的 smtc2web 自启动值
            let _ = RegDeleteValueW(hkey, value_name);
            let _ = RegCloseKey(hkey);
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logger::init();
    log_info!("Application started");

    // Wayland 任务栏按 app_id 查找同名 .desktop 解析图标，未安装时需要自行登记。
    #[cfg(target_os = "linux")]
    crate::linux_desktop::ensure_desktop_entry();

    let _single_instance = match check_single_instance() {
        Ok(instance) => instance,
        Err(e) => {
            log_error!("{}", e);
            std::process::exit(1);
        }
    };

    let args: Vec<String> = std::env::args().collect();
    let is_restarted = args.contains(&"--restarted".to_string());

    if is_restarted {
        log_info!("Application restarted");
        std::thread::sleep(Duration::from_millis(500));
    }

    theme_manager::ThemeManager::ensure_themes_dir().expect("Failed to create themes directory");

    let config = Arc::new(Mutex::new(config::Config::load().unwrap_or_default()));

    config::Config::start_monitoring(config.clone());

    let runtime = tokio::runtime::Runtime::new().expect("Failed to create Tokio runtime");

    // 先登记配置，确保媒体监听启动后能读取到真实的过滤器（而非默认值），
    // 后续窗口命令也能立即使用已加载的配置。
    {
        let mut app_state = APP_STATE.lock().unwrap();
        app_state.config = config.clone();
    }

    let state: Shared = Arc::default();
    let st = state.clone();

    std::thread::spawn(move || media::media_worker(st));

    let (port, current_theme, address) = {
        let config_guard = config.lock().unwrap();
        (
            config_guard.server_port,
            config_guard.current_theme.clone(),
            resolve_address(&config_guard),
        )
    };

    let (server_tx, server_handle) = match runtime
        .block_on(async { start_server(state.clone(), address, port, current_theme).await })
    {
        Ok(server) => server,
        Err(e) => {
            log_error!("Failed to start web server: {}", e);
            std::process::exit(1);
        }
    };

    // 保存服务器句柄，供保存配置后的自动重载使用。
    {
        let mut app_state = APP_STATE.lock().unwrap();
        app_state.server_tx = Some(server_tx);
        app_state.server_handle = Some(server_handle);
        app_state.shared_state = Some(state);
        app_state.server_address = Some(address);
        app_state.server_port = port;
    }

    // 清理历史遗留的开机自启动注册表项（该功能已移除）
    cleanup_autostart_registry();

    let port_clone = port;
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        // 命令分散在多个模块，各模块自报命令名与处理器，这里统一按名分发。
        .invoke_handler(dispatch::handler([
            ("commands", commands::COMMANDS, commands::command_routes),
            (
                "updater",
                crate::updater::COMMANDS,
                crate::updater::command_routes,
            ),
            (
                "window",
                crate::window::COMMANDS,
                crate::window::command_routes,
            ),
        ]))
        .setup(move |app| {
            app.manage(crate::updater::PendingUpdate::default());

            // 登记 AppHandle：第二个实例启动时通过 Web 服务器的 /__focus 端点
            // 请求显示主窗口（见 single_instance 与 web_server）。
            crate::window::set_main_app_handle(app.handle());

            {
                let app_state = APP_STATE.lock().unwrap();
                let config_guard = app_state.config.lock().unwrap();
                let locale = config_guard.locale.clone();
                let _ = i18n::set_locale(&locale);
                log_info!("Applied locale from config: {}", locale);
            }

            tray::create_tray_icon(app.handle(), port_clone)?;

            let window = app.get_webview_window("main").unwrap();

            // 标题栏：使用前端自定义标题栏（tauri.conf.json 已配置 decorations: false）。

            // 预置与系统主题一致的底色，避免 WebView 首帧前白闪。
            apply_window_background(&window);

            // Windows 11 圆角适配：窗口圆角完全交给 DWM 绘制，避免与 CSS 圆角叠加。
            #[cfg(target_os = "windows")]
            apply_window_rounded_corners(&window);

            let (minimize_to_tray, lightweight_mode) = {
                let app_state = APP_STATE.lock().unwrap();
                let config_guard = app_state.config.lock().unwrap();
                (config_guard.minimize_to_tray, config_guard.lightweight_mode)
            };

            if minimize_to_tray && lightweight_mode {
                // 轻量模式：启动即销毁窗口，不保留 WebView 内存，仅驻留托盘
                log_info!("Lightweight mode: destroying window on startup, keeping background process only");
                let _ = window.destroy();
                // 销毁刚发生时的 Destroyed 事件可能早于事件循环启动，这里直接补一次回收（issue #51）。
                #[cfg(target_os = "linux")]
                crate::window::schedule_webkit_process_cleanup(app.handle());
            } else {
                attach_close_behavior(&window);

                // 启动时最小化至托盘（由配置 minimize_to_tray 控制）
                if minimize_to_tray {
                    log_info!("Minimizing to system tray on startup");
                    let _ = window.hide();
                } else {
                    // 不立即显示：等前端启动外壳绘制完成后再显示，
                    // 避免露出 WebView 的空白表面。
                    PENDING_BOOT_SHOW.store(true, Ordering::SeqCst);
                    show_window_if_still_hidden(app.handle().clone());
                }
            }

            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application")
        .run(|app_handle, event| {
            // 轻量模式（issue #51）：Linux 上窗口销毁后 WebKitGTK 的辅助进程
            // 可能滞留内存，统一在 Destroyed 事件里做兜底回收（内部会校验
            // 轻量模式与「无存活 WebView 窗口」，其余平台为空实现）。
            #[cfg(target_os = "linux")]
            if let tauri::RunEvent::WindowEvent {
                event: tauri::WindowEvent::Destroyed,
                ..
            } = &event
            {
                crate::window::schedule_webkit_process_cleanup(app_handle);
            }
            #[cfg(not(target_os = "linux"))]
            let _ = &app_handle;

            // 轻量模式销毁最后一个窗口时会请求退出；拦截以继续驻留托盘。
            // code 为 Some 的是 app.exit()/restart() 等主动退出，需放行。
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
        });

    // 主循环退出后收尾：停止 Web 服务器并释放监听端口。
    runtime.block_on(web_server::stop_server());
}
