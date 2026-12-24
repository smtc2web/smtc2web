//! 前端通过 `invoke` 调用的 Tauri 命令。
//!
//! 窗口相关命令见 [`crate::window`]，更新相关命令见 [`crate::updater`]。
//!
//! 本模块的命令名见 [`COMMANDS`]，处理器由文件末尾的 `command_routes` 提供，
//! 最终由 [`crate::dispatch`] 与其他模块合并成一个 `invoke` 处理器。

use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager};
use tokio_stream::StreamExt;

use crate::web_server::{LIVE_TX, LiveMsg, start_server, store_server};
use crate::{APP_STATE, config, font, logger, media, theme_manager, tray, web_server};
use crate::{log_error, log_info, log_warn};

/// 本模块注册的命令名，用于按命令名路由到对应模块（见 [`crate::dispatch`]）。
///
/// 必须与文件末尾 `command_routes_inner!` 中的列表保持一致。
pub(crate) static COMMANDS: &[&str] = &[
    "get_themes",
    "get_current_theme",
    "set_theme",
    "upload_theme",
    "upload_theme_from_bytes",
    "delete_theme",
    "install_theme_from_git",
    "update_git_theme",
    "check_git_theme_update",
    "get_git_themes",
    "get_config",
    "save_config",
    "set_locale",
    "get_current_app_id",
    "take_pending_update_check",
    "boot_shell_ready",
    "open_url",
    "get_app_paths",
    "open_themes_dir",
    "open_logs_dir",
    "open_third_party_licenses",
    "list_system_fonts",
    "download_theme_from_store",
    "get_release_codename",
];

// -------------------- 主题 --------------------

#[tauri::command]
pub(crate) async fn get_themes() -> Result<Vec<theme_manager::ThemeInfo>, String> {
    theme_manager::ThemeManager::scan_themes().map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn get_current_theme() -> Result<String, String> {
    let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
    let config = app_state.config.lock().map_err(|e| e.to_string())?;
    Ok(config.current_theme.clone())
}

#[tauri::command]
pub(crate) async fn set_theme(theme_name: String) -> Result<(), String> {
    // 更新配置中的当前主题
    {
        let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
        let mut config = app_state.config.lock().map_err(|e| e.to_string())?;
        config.current_theme = theme_name.clone();
        config.save().map_err(|e| e.to_string())?;
    }

    // 更新全局活动主题路径：服务器无需重启即可提供新主题文件。
    web_server::activate_theme(&theme_name);

    // 通知所有已打开的主题页面刷新，加载新主题。
    match LIVE_TX.send(LiveMsg::Reload) {
        Ok(receivers) => {
            log_info!(
                "Theme switched to {}; broadcast reload to {} theme page(s)",
                theme_name,
                receivers
            );
        }
        Err(_) => {
            log_info!("Theme switched to {}; no connected theme pages", theme_name);
        }
    }

    Ok(())
}

#[tauri::command]
pub(crate) async fn upload_theme(file_path: String) -> Result<String, String> {
    let path = std::path::Path::new(&file_path);
    theme_manager::ThemeManager::extract_theme(path).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn upload_theme_from_bytes(
    file_name: String,
    file_data: Vec<u8>,
) -> Result<String, String> {
    use std::io::Write;

    // 只取文件名部分，防止前端传入 "../.." 等路径在临时目录外写文件。
    let file_name = std::path::Path::new(&file_name)
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "无效的文件名".to_string())?;
    if !file_name.to_ascii_lowercase().ends_with(".zip") {
        return Err("只支持 .zip 主题压缩包".to_string());
    }
    let theme_name = std::path::Path::new(file_name)
        .file_stem()
        .and_then(|name| name.to_str())
        .ok_or_else(|| "无效的文件名".to_string())?;

    // 使用不可预测且 create_new 的临时文件，避免覆盖已有文件或符号链接。
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_file_path = std::env::temp_dir().join(format!(
        "smtc2web-theme-{}-{}.zip",
        std::process::id(),
        nanos
    ));

    let mut temp_file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp_file_path)
        .map_err(|e| format!("创建临时文件失败: {}", e))?;
    if let Err(e) = temp_file.write_all(&file_data) {
        let _ = std::fs::remove_file(&temp_file_path);
        return Err(format!("写入临时文件失败: {}", e));
    }
    drop(temp_file);

    let result = theme_manager::ThemeManager::extract_theme_as(&temp_file_path, theme_name);
    let _ = std::fs::remove_file(&temp_file_path);

    result.map_err(|e| format!("解压主题失败: {}", e))
}

#[tauri::command]
pub(crate) async fn delete_theme(theme_folder: String) -> Result<(), String> {
    let current = {
        let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
        let config = app_state.config.lock().map_err(|e| e.to_string())?;
        config.current_theme.clone()
    };

    if current == theme_folder {
        return Err("不能删除当前正在使用的主题".to_string());
    }

    // 同时清理 git_themes 记录
    {
        let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
        let mut config = app_state.config.lock().map_err(|e| e.to_string())?;
        config.git_themes.remove(&theme_folder);
        let _ = config.save();
    }

    theme_manager::ThemeManager::delete_theme(&theme_folder).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn install_theme_from_git(
    repo_url: String,
    branch: String,
) -> Result<String, String> {
    let folder_name = theme_manager::ThemeManager::install_from_git(&repo_url, &branch)
        .map_err(|e| e.to_string())?;

    // 保存到配置
    let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
    let mut config = app_state.config.lock().map_err(|e| e.to_string())?;
    config.git_themes.insert(
        folder_name.clone(),
        config::GitThemeInfo {
            repo_url,
            branch,
            folder_name: folder_name.clone(),
        },
    );
    config.save().map_err(|e| e.to_string())?;

    Ok(folder_name)
}

#[tauri::command]
pub(crate) async fn update_git_theme(folder_name: String) -> Result<(), String> {
    theme_manager::ThemeManager::update_git_theme(&folder_name).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn check_git_theme_update(folder_name: String) -> Result<bool, String> {
    theme_manager::ThemeManager::check_git_update(&folder_name).map_err(|e| e.to_string())
}

#[tauri::command]
pub(crate) async fn get_git_themes()
-> Result<std::collections::HashMap<String, config::GitThemeInfo>, String> {
    let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
    let config = app_state.config.lock().map_err(|e| e.to_string())?;
    Ok(config.git_themes.clone())
}

// -------------------- 配置 --------------------

#[derive(Serialize, Deserialize)]
pub(crate) struct ConfigDto {
    server_port: u16,
    address: String,
    current_theme: String,
    locale: String,
    process_filter: String,
    auto_check_update: bool,
    minimize_to_tray: bool,
    lightweight_mode: bool,
    font_family: String,
    /// 自定义主题商店源；旧版前端不传该字段时保持为空。
    #[serde(default)]
    store_sources: Vec<config::StoreSource>,
}

#[tauri::command]
pub(crate) async fn get_config() -> Result<ConfigDto, String> {
    let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
    let config = app_state.config.lock().map_err(|e| e.to_string())?;
    Ok(ConfigDto {
        server_port: config.server_port,
        address: config.address.clone(),
        current_theme: config.current_theme.clone(),
        locale: config.locale.clone(),
        process_filter: config.process_filter.clone(),
        auto_check_update: config.auto_check_update,
        minimize_to_tray: config.minimize_to_tray,
        lightweight_mode: config.lightweight_mode,
        font_family: config.font_family.clone(),
        store_sources: config.store_sources.clone(),
    })
}

#[tauri::command]
pub(crate) async fn save_config(config_dto: ConfigDto) -> Result<(), String> {
    // 校验监听地址：必须是合法的 IP（服务器绑定地址需要 IpAddr）。
    let address: IpAddr = config_dto.address.trim().parse().map_err(|_| {
        format!(
            "无效的监听地址 '{}'，请输入合法的 IP（例如 127.0.0.1 或 0.0.0.0）",
            config_dto.address
        )
    })?;

    let (
        old_theme,
        new_theme,
        filter_changed,
        font_changed,
        should_reload,
        old_tx,
        old_handle,
        shared,
        old_address,
        old_port,
    ) = {
        let mut app_state = APP_STATE.lock().map_err(|e| e.to_string())?;

        // 记录当前正在运行的监听信息，用于判断是否需要重载。
        let old_address = app_state.server_address;
        let old_port = app_state.server_port;

        let (old_theme, new_theme, filter_changed, font_changed) = {
            let mut config = app_state.config.lock().map_err(|e| e.to_string())?;
            let old_theme = config.current_theme.clone();
            let old_filter = config.process_filter.clone();
            let old_font = config.font_family.clone();

            config.server_port = config_dto.server_port;
            config.address = address.to_string();
            config.current_theme = config_dto.current_theme.clone();
            config.locale = config_dto.locale.clone();
            config.process_filter = config_dto.process_filter.clone();
            config.auto_check_update = config_dto.auto_check_update;
            config.minimize_to_tray = config_dto.minimize_to_tray;
            config.lightweight_mode = config_dto.lightweight_mode;
            config.font_family = config_dto.font_family.clone();
            config.store_sources = config_dto.store_sources.clone();

            config.save().map_err(|e| e.to_string())?;
            (
                old_theme,
                config.current_theme.clone(),
                old_filter != config.process_filter,
                old_font != config.font_family,
            )
        };

        let should_reload = old_address != Some(address) || old_port != config_dto.server_port;

        let (old_tx, old_handle, shared) = if should_reload {
            (
                app_state.server_tx.take(),
                app_state.server_handle.take(),
                app_state.shared_state.clone(),
            )
        } else {
            (None, None, None)
        };

        (
            old_theme,
            new_theme,
            filter_changed,
            font_changed,
            should_reload,
            old_tx,
            old_handle,
            shared,
            old_address,
            old_port,
        )
    };

    // 主题路径随时保持与配置一致（若通过保存修改了主题也一并生效）。
    web_server::activate_theme(&new_theme);

    // 字体变化会影响 /api/now 响应中的 font_family，立即推送给 SSE 订阅者。
    if font_changed {
        web_server::notify_now_changed();
    }

    // 主题发生变化时通知已连接页面刷新。
    if old_theme != new_theme {
        let _ = LIVE_TX.send(LiveMsg::Reload);
    }

    // 进程过滤器变化：立即让媒体监听重新匹配当前会话，无需重启应用。
    if filter_changed {
        log_info!("Process filter updated; reloading media monitor");
        media::refresh_process_filter();
    }

    // 监听地址或端口发生变化：重载服务器。
    if should_reload {
        // 1. 通知所有 SSE 连接主动结束，便于旧监听端口尽快释放。
        let _ = LIVE_TX.send(LiveMsg::Shutdown);
        tokio::time::sleep(Duration::from_millis(200)).await;

        // 2. 终止旧服务器任务。
        if let Some(tx) = old_tx {
            let _ = tx.send(());
        }
        if let Some(handle) = old_handle {
            // 优雅关闭可能被长连接阻塞，这里强制终止以尽快释放端口。
            handle.abort();
            let _ = handle.await;
        }

        // 3. 用新地址/端口重建服务器。
        if let Some(shared) = shared {
            match start_server(
                shared.clone(),
                address,
                config_dto.server_port,
                new_theme.clone(),
            )
            .await
            {
                Ok((tx, handle)) => {
                    store_server(tx, handle, address, config_dto.server_port)?;
                    log_info!(
                        "Config saved; web server reloaded at http://{}:{}",
                        address,
                        config_dto.server_port
                    );
                }
                Err(e) => {
                    log_error!(
                        "Config saved, but failed to reload web server at {}:{}: {}",
                        address,
                        config_dto.server_port,
                        e
                    );
                    // 回退到旧监听配置，避免完全没有可用的服务器。
                    if let Some(old_address) = old_address
                        && let Ok((tx, handle)) =
                            start_server(shared, old_address, old_port, new_theme.clone()).await
                    {
                        store_server(tx, handle, old_address, old_port)?;
                        log_warn!("Fell back to previous listen address http://{}:{}", old_address, old_port);
                    }
                    return Err(format!("Web 服务器重载失败: {}", e));
                }
            }
        }
    }

    Ok(())
}

// -------------------- 应用信息 --------------------

#[tauri::command]
pub(crate) async fn set_locale(locale: String, app: tauri::AppHandle) -> Result<(), String> {
    log_info!("Setting locale to: {}", locale);
    tray::update_tray_menu_language(&app, &locale)
}

#[tauri::command]
pub(crate) async fn get_current_app_id() -> Result<String, String> {
    let display_name = crate::CURRENT_APP_DISPLAY_NAME
        .lock()
        .map_err(|e| e.to_string())?;
    Ok(display_name.clone())
}

/// 前端挂载并注册事件监听后，取走托盘「检查更新」的待办标记。
///
/// 轻量模式下窗口可能已被销毁，重建窗口后直接 emit 事件会因监听尚未注册而丢失，
/// 因此改由前端就绪后主动查询。
#[tauri::command]
pub(crate) fn take_pending_update_check() -> bool {
    tray::PENDING_TRAY_UPDATE_CHECK.swap(false, Ordering::SeqCst)
}

/// 前端静态启动外壳已解析完成，可以显示窗口了。
///
/// 由 index.html 中的 `boot.ts` 在 Vue 启动前调用。只有在窗口是「新建出来
/// 等待显示」的状态下才会真正显示，避免误唤出启动时本应隐藏到托盘的窗口。
#[tauri::command]
pub(crate) fn boot_shell_ready(app: tauri::AppHandle) {
    if !crate::PENDING_BOOT_SHOW.swap(false, Ordering::SeqCst) {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

// -------------------- 打开本地资源 --------------------

#[tauri::command]
pub(crate) async fn open_url(url: String) -> Result<(), String> {
    let parsed = url::Url::parse(url.trim()).map_err(|_| "无效的链接".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return Err("只允许打开 http/https/mailto 链接".to_string());
    }
    open::that(parsed.as_str()).map_err(|e| e.to_string())
}

/// 「关于」页展示的本地目录路径。
#[derive(Serialize)]
pub(crate) struct AppPaths {
    themes_dir: String,
    logs_dir: String,
}

/// 用系统默认程序打开本地文件或目录。
fn open_path(path: &std::path::Path) -> Result<(), String> {
    log_info!("Opening local path: {}", path.display());
    open::that(path).map_err(|e| format!("打开路径失败: {}", e))
}

#[tauri::command]
pub(crate) async fn get_app_paths() -> Result<AppPaths, String> {
    Ok(AppPaths {
        themes_dir: theme_manager::ThemeManager::get_themes_dir()
            .to_string_lossy()
            .into_owned(),
        logs_dir: logger::Logger::get_log_dir().to_string_lossy().into_owned(),
    })
}

/// 当前发行代号（版本代号）。
///
/// 代号由 src-tauri/build.rs 从 `release-codename.json` 读取后，以编译期环境变量
/// 注入 Rust 侧；这里只做一次取值转发，不读写任何语言包。
/// 未配置代号时返回空串，前端据此隐藏。
#[tauri::command]
pub(crate) async fn get_release_codename() -> Result<String, String> {
    Ok(env!("SMTC2WEB_RELEASE_CODENAME").trim().to_string())
}

#[tauri::command]
pub(crate) async fn open_themes_dir() -> Result<(), String> {
    theme_manager::ThemeManager::ensure_themes_dir().map_err(|e| e.to_string())?;
    open_path(&theme_manager::ThemeManager::get_themes_dir())
}

#[tauri::command]
pub(crate) async fn open_logs_dir() -> Result<(), String> {
    let dir = logger::Logger::get_log_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建日志目录失败: {}", e))?;
    open_path(&dir)
}

/// 解析打包的第三方许可目录，兼容安装版、便携版与开发环境。
fn resolve_licenses_dir(app: &tauri::AppHandle) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(resource) = app.path().resource_dir() {
        candidates.push(resource.join("third-party-licenses"));
        candidates.push(resource.join("resources").join("third-party-licenses"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        candidates.push(parent.join("third-party-licenses"));
        candidates.push(parent.join("resources").join("third-party-licenses"));
    }
    #[cfg(debug_assertions)]
    candidates.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("third-party-licenses"));
    candidates
        .into_iter()
        .find(|dir| dir.join("index.html").is_file())
}

#[tauri::command]
pub(crate) async fn open_third_party_licenses(app: tauri::AppHandle) -> Result<(), String> {
    let dir = resolve_licenses_dir(&app).ok_or_else(|| "未找到第三方开源许可文件".to_string())?;
    open_path(&dir.join("index.html"))
}

#[tauri::command]
pub(crate) async fn list_system_fonts() -> Result<Vec<String>, String> {
    Ok(font::list_system_fonts())
}

// -------------------- 主题商店 --------------------

/// 从主题商店下载 ZIP 并安装到本地主题目录。
///
/// 通过 Rust 后端执行 HTTP 流式下载，并实时推送进度事件 `download-progress`
/// 到前端（含 downloaded / total / percent / slug）。下载完成后复用安全解压逻辑。
#[tauri::command]
pub(crate) async fn download_theme_from_store(
    app: tauri::AppHandle,
    download_url: String,
    slug: String,
) -> Result<String, String> {
    use std::io::Write;

    // 校验下载链接：仅允许 HTTPS
    let parsed_url =
        url::Url::parse(download_url.trim()).map_err(|_| "无效的下载链接".to_string())?;
    if parsed_url.scheme() != "https" {
        return Err("只允许 HTTPS 下载链接".to_string());
    }

    // 校验 slug：防止路径穿越
    theme_manager::ThemeManager::scan_themes().map_err(|e| e.to_string())?; // 确保主题目录存在
    if slug.is_empty() || slug.contains("..") || slug.contains('/') || slug.contains('\\') {
        return Err("无效的主题标识".to_string());
    }

    // 发起流式下载
    log_info!("Downloading theme from store: {} -> {}", slug, download_url);
    let response = reqwest::get(&download_url)
        .await
        .map_err(|e| format!("下载主题失败: {}", e))?;

    if !response.status().is_success() {
        return Err(format!("下载失败，服务器返回状态码: {}", response.status()));
    }

    // 从 Content-Length 获取总大小（可能为 None）
    let total = response.content_length().map(|v| v as usize);
    const MAX_DOWNLOAD_BYTES: usize = 20 * 1024 * 1024;

    // 流式读取，边下载边推送进度
    let mut downloaded: usize = 0;
    let mut all_bytes: Vec<u8> = Vec::new();
    let mut stream = response.bytes_stream();

    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("下载中断: {}", e))?;
        all_bytes.extend_from_slice(&chunk);
        downloaded += chunk.len();

        if downloaded > MAX_DOWNLOAD_BYTES {
            return Err(format!(
                "主题包过大 ({} bytes)，上限为 {} MB",
                downloaded,
                MAX_DOWNLOAD_BYTES / 1024 / 1024
            ));
        }

        // 向前端推送进度事件
        let percent = total
            .map(|t| {
                if t > 0 {
                    (downloaded as f64 / t as f64 * 100.0).min(100.0)
                } else {
                    0.0
                }
            })
            .unwrap_or(0.0);
        let _ = app.emit(
            "download-progress",
            serde_json::json!({
                "slug": slug,
                "downloaded": downloaded,
                "total": total.unwrap_or(0),
                "percent": percent,
            }),
        );
    }

    if downloaded == 0 {
        return Err("下载内容为空".to_string());
    }

    // 写入临时文件后复用安全解压逻辑
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp_path = std::env::temp_dir().join(format!(
        "smtc2web-store-{}-{}.zip",
        std::process::id(),
        nanos
    ));

    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|e| format!("创建临时文件失败: {}", e))?;
        if let Err(e) = f.write_all(&all_bytes) {
            let _ = std::fs::remove_file(&temp_path);
            return Err(format!("写入临时文件失败: {}", e));
        }
    }

    let result = theme_manager::ThemeManager::extract_theme_as(&temp_path, &slug);
    let _ = std::fs::remove_file(&temp_path);

    match result {
        Ok(name) => {
            log_info!("Store theme installed: {}", name);
            Ok(name)
        }
        Err(e) => {
            log_error!("Failed to install store theme: {}", e);
            Err(format!("安装主题失败: {}", e))
        }
    }
}

// 本模块的命令处理器。`generate_handler!` 生成的 `__cmd__*` 宏只在本模块
// 可见，因此必须在这里展开；新增命令时两处（COMMANDS 与本列表）同步补齐。
macro_rules! command_routes_inner {
    () => {
        tauri::generate_handler![
            get_themes,
            get_current_theme,
            set_theme,
            upload_theme,
            upload_theme_from_bytes,
            delete_theme,
            install_theme_from_git,
            update_git_theme,
            check_git_theme_update,
            get_git_themes,
            get_config,
            save_config,
            set_locale,
            get_current_app_id,
            take_pending_update_check,
            boot_shell_ready,
            open_url,
            get_app_paths,
            open_themes_dir,
            open_logs_dir,
            open_third_party_licenses,
            list_system_fonts,
            download_theme_from_store,
            get_release_codename,
        ]
    };
}

/// 本模块的命令处理器（在定义处展开 `generate_handler!`，见 [`crate::dispatch`]）。
pub(crate) fn command_routes(invoke: tauri::ipc::Invoke<tauri::Wry>) -> bool {
    let routes: fn(tauri::ipc::Invoke<tauri::Wry>) -> bool = command_routes_inner!();
    routes(invoke)
}

#[cfg(test)]
mod tests {
    /// 代号通过 `cargo:rustc-env=` 注入，值里若含控制字符（尤其换行）会破坏
    /// build script 的逐行输出协议；build.rs 在写入前已做净化，这里锁定该契约。
    #[test]
    fn release_codename_has_no_control_chars() {
        let codename = env!("SMTC2WEB_RELEASE_CODENAME");
        assert!(
            !codename.chars().any(char::is_control),
            "代号含控制字符: {codename:?}"
        );
        assert_eq!(codename, codename.trim(), "代号首尾不应有空白: {codename:?}");
    }
}
