// Learn more about Tauri commands at https://tauri.app/develop/calling-rust/

use serde::{Deserialize, Serialize};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{Emitter, Manager, Runtime, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::{broadcast, oneshot};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use warp::Filter;

mod config;
mod font;
mod i18n;
#[cfg(target_os = "linux")]
mod linux_desktop;
mod logger;
mod media;
mod theme;
mod theme_manager;
mod tray;
mod updater;

#[derive(Default, Clone, Serialize, PartialEq)]
pub struct Song {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub album_art: Option<String>,
    pub position: Option<String>,
    pub duration: Option<String>,
    pub pct: Option<f64>,
    pub is_playing: bool,
    pub last_update: u64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub font_family: String,
}

pub fn format_duration(seconds: u64) -> String {
    let minutes = seconds / 60;
    let secs = seconds % 60;
    format!("{:02}:{:02}", minutes, secs)
}

pub type Shared = Arc<RwLock<Song>>;

struct AppState {
    config: Arc<Mutex<config::Config>>,
    /// 用于关闭当前 Web 服务器的 oneshot 发送端
    server_tx: Option<oneshot::Sender<()>>,
    /// 当前 Web 服务器任务句柄（重载时先终止再重建）
    server_handle: Option<tokio::task::JoinHandle<()>>,
    /// 与服务器共享的媒体状态（重载时复用）
    shared_state: Option<Shared>,
    /// 当前服务器实际监听的地址与端口
    server_address: Option<IpAddr>,
    server_port: u16,
}

/// 窗口刚创建、等待前端静态启动外壳绘制完成后再显示。
///
/// WebView 在窗口隐藏时不会提交帧，如果创建后立刻 `show()`，用户先看到的
/// 是一片尚未渲染的空白表面。由 index.html 中的启动脚本在 DOM 就绪后调用
/// `boot_shell_ready`，此时再显示，第一帧就是标题栏外壳。
static PENDING_BOOT_SHOW: AtomicBool = AtomicBool::new(false);

static CURRENT_APP_ID: std::sync::LazyLock<Mutex<String>> =
    std::sync::LazyLock::new(|| Mutex::new(String::new()));

static CURRENT_APP_DISPLAY_NAME: std::sync::LazyLock<Mutex<String>> =
    std::sync::LazyLock::new(|| Mutex::new(String::new()));

static APP_STATE: std::sync::LazyLock<Mutex<AppState>> = std::sync::LazyLock::new(|| {
    Mutex::new(AppState {
        config: Arc::new(Mutex::new(config::Config::default())),
        server_tx: None,
        server_handle: None,
        shared_state: None,
        server_address: None,
        server_port: 3030,
    })
});

// Cached serialized /api/now payload so browser polls don't re-clone the Song
// (deep-copying a large base64 album-art String) nor re-serialize the JSON on
// every request. The fingerprint deliberately excludes `last_update` and only
// uses the album-art *length* (O(1)), so a position tick within a second reuses
// the cached response instead of re-rendering the whole cover each poll.
type NowCache = std::sync::LazyLock<std::sync::Mutex<Option<(String, Vec<u8>)>>>;
static NOW_CACHE: NowCache = std::sync::LazyLock::new(|| Mutex::new(None));

/// 主题/服务器实时通道消息。
///
/// - `Reload`：主题切换，通知已连接页面刷新。
/// - `Shutdown`：服务器即将重载，SSE 连接应主动结束以释放端口。
#[derive(Clone, Copy)]
pub enum LiveMsg {
    Reload,
    Shutdown,
}

/// 主题热重载 / 服务器重载广播通道。
pub static LIVE_TX: std::sync::LazyLock<broadcast::Sender<LiveMsg>> =
    std::sync::LazyLock::new(|| broadcast::channel::<LiveMsg>(16).0);

/* ---------- 主题文件托管由 theme.rs 提供 ---------- */

fn with_state(
    s: Shared,
) -> impl Filter<Extract = (Shared,), Error = std::convert::Infallible> + Clone {
    warp::any().map(move || s.clone())
}

// Cheap content fingerprint — small strings plus the album-art *length*, never
// touching (or copying) the big base64 payload itself.
fn now_fingerprint(song: &Song, font_family: &str) -> String {
    let mut fp = String::new();
    fp.push_str(&song.title);
    fp.push('\u{1}');
    fp.push_str(&song.artist);
    fp.push('\u{1}');
    fp.push_str(&song.album);
    fp.push('\u{1}');
    fp.push_str(if song.is_playing { "1" } else { "0" });
    fp.push('\u{1}');
    if let Some(p) = &song.position {
        fp.push_str(p);
    }
    fp.push('\u{1}');
    if let Some(d) = &song.duration {
        fp.push_str(d);
    }
    fp.push('\u{1}');
    if let Some(pct) = song.pct {
        fp.push_str(&format!("{}", pct));
    }
    fp.push('\u{1}');
    fp.push_str(font_family);
    fp.push('\u{1}');
    if let Some(art) = &song.album_art {
        fp.push_str("art-len:");
        fp.push_str(&art.len().to_string());
    }
    fp
}

// Serve /api/now from a cached serialized payload. On a cache hit we only memcpy
// the already-serialized bytes and wrap them into a response; the full Song
// clone + JSON (re)serialization happens at most once per content change, not
// once per browser poll (the default theme polls every 100–200 ms).
fn handle_now(s: &Shared) -> warp::reply::Response {
    let mut cache = NOW_CACHE.lock().unwrap();
    let song_guard = s.read().unwrap();

    let font_family = APP_STATE
        .lock()
        .ok()
        .and_then(|app| app.config.lock().ok().map(|c| c.font_family.clone()))
        .unwrap_or_default();

    let fp = now_fingerprint(&song_guard, &font_family);
    let hit = match &*cache {
        Some((cached_fp, bytes)) if cached_fp == &fp => Some(bytes.clone()),
        _ => None,
    };

    let body: Vec<u8> = match hit {
        Some(bytes) => bytes,
        None => {
            let mut song = song_guard.clone();
            song.font_family = font_family;
            let bytes = serde_json::to_vec(&song).unwrap_or_default();
            *cache = Some((fp, bytes.clone()));
            bytes
        }
    };

    let mut resp = warp::reply::Response::new(body.into());
    resp.headers_mut().insert(
        "content-type",
        "application/json".parse().expect("content-type header"),
    );
    resp
}

// 单进程检测 - 跨平台实现
use open::that;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::GetLastError;
#[cfg(target_os = "windows")]
use windows::Win32::Foundation::{CloseHandle, HANDLE, WIN32_ERROR};
#[cfg(target_os = "windows")]
use windows::Win32::System::Threading::CreateMutexW;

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
                Err(_) => return Err("创建互斥锁失败".to_string()),
            };

            if handle.is_invalid() {
                return Err("创建互斥锁失败".to_string());
            }

            let error = GetLastError();
            if error == WIN32_ERROR(183) {
                let _ = CloseHandle(handle);

                let config = config::Config::load().unwrap_or_default();
                let port = config.server_port;
                let url = format!("http://localhost:{}", port);
                if let Err(e) = that(&url) {
                    log_error!("打开浏览器失败: {}", e);
                }

                return Err("程序已在运行".to_string());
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
            NamedLock::create(name).map_err(|e| format!("创建互斥锁失败: {}", e))?,
        ));
        match lock.try_lock() {
            Ok(guard) => Ok(SingleInstance { _guard: guard }),
            Err(_) => {
                let config = config::Config::load().unwrap_or_default();
                let port = config.server_port;
                let url = format!("http://localhost:{}", port);
                if let Err(e) = that(&url) {
                    log_error!("打开浏览器失败: {}", e);
                }

                Err("程序已在运行".to_string())
            }
        }
    }
}

fn check_single_instance() -> Result<SingleInstance, String> {
    SingleInstance::new("smtc2web_single_instance_mutex")
}

// -------------------- 后台媒体事件 (Windows: 事件驱动, Linux: 轮询) --------------------

/// 读取当前配置中的进程过滤器。
///
/// 每次调用都实时读取共享配置，因此保存配置后无需重启媒体监听线程即可生效。
pub(crate) fn current_process_filter() -> String {
    APP_STATE
        .lock()
        .ok()
        .and_then(|state| state.config.lock().ok().map(|c| c.process_filter.clone()))
        .unwrap_or_else(|| "*".to_string())
}

fn media_worker(state: Shared) {
    #[cfg(target_os = "windows")]
    {
        if let Err(e) = media::smtc::run_event_driven(state) {
            log_error!("Media event worker failed: {}", e);
        }
    }

    #[cfg(target_os = "linux")]
    {
        use media::{MediaSession, PlatformSession};

        let session = match PlatformSession::new() {
            Ok(s) => s,
            Err(e) => {
                log_error!("Failed to create media session: {}", e);
                return;
            }
        };

        media::poll_media_loop(&session, &state, &CURRENT_APP_ID, &CURRENT_APP_DISPLAY_NAME);
    }
}

/// 解析配置中的监听地址，非法时回退到 127.0.0.1。
fn resolve_address(config: &config::Config) -> IpAddr {
    config.address.trim().parse::<IpAddr>().unwrap_or_else(|_| {
        log_warn!(
            "配置中的监听地址 '{}' 无效，已回退到 127.0.0.1",
            config.address
        );
        IpAddr::from([127, 0, 0, 1])
    })
}

/// 根据主题名得到服务器使用的磁盘路径（default 表示使用内嵌主题）。
fn theme_server_path(theme_name: &str) -> PathBuf {
    if theme_name.is_empty() || theme_name == "default" {
        PathBuf::new()
    } else {
        theme_manager::ThemeManager::get_theme_server_path(theme_name)
    }
}

// 启动 Web 服务器
async fn start_server(
    state: Shared,
    address: IpAddr,
    port: u16,
    current_theme: String,
) -> Result<(oneshot::Sender<()>, tokio::task::JoinHandle<()>), String> {
    // 将主题路径登记为全局活动主题，后续切换主题时无需重启服务器。
    theme::set_active_theme_path(theme_server_path(&current_theme));

    let api = warp::path!("api" / "now")
        .and(warp::get())
        .and(with_state(state.clone()))
        .map(|s: Shared| handle_now(&s));

    // 主题/服务器热重载 SSE 端点。
    let reload = warp::path!("__reload").and(warp::get()).map(|| {
        log_info!("主题页面已连接到热重载通道 (/__reload)");
        let rx = LIVE_TX.subscribe();
        let stream = BroadcastStream::new(rx)
            // 收到 Shutdown 时结束流，主动断开连接以便旧监听端口尽快释放。
            .take_while(|res| !matches!(res, Ok(LiveMsg::Shutdown)))
            .map(|_| {
                Ok::<_, warp::Error>(warp::sse::Event::default().event("reload").data("reload"))
            });
        warp::sse::reply(warp::sse::keep_alive().stream(stream))
    });

    let theme_files = warp::path("theme")
        .and(warp::get())
        .and(warp::path::tail())
        .and_then(theme::serve_theme_file);

    let static_files = warp::get()
        .and(warp::path::tail())
        .and_then(theme::serve_theme_file);

    let routes = api.or(reload).or(theme_files).or(static_files);
    let addr = SocketAddr::new(address, port);

    if !address.is_loopback() {
        log_warn!(
            "Web 服务器绑定到非回环地址 {}，局域网内可无鉴权访问媒体信息与主题文件",
            address
        );
    }

    // 绑定失败时短暂重试：重载场景下旧连接释放端口可能存在延迟。
    let mut last_err = String::new();
    for _ in 0..10 {
        let listener = match tokio::net::TcpListener::bind(addr).await {
            Ok(listener) => listener,
            Err(e) => {
                last_err = e.to_string();
                tokio::time::sleep(Duration::from_millis(150)).await;
                continue;
            }
        };

        let (tx, rx) = oneshot::channel::<()>();
        let server = warp::serve(routes.clone())
            .incoming(listener)
            .graceful(async move {
                let _ = rx.await;
            });

        let server_handle = tokio::spawn(server.run());
        log_info!("Web 服务器已启动: http://{}:{}", address, port);
        return Ok((tx, server_handle));
    }

    Err(format!("无法绑定 {}：{}", addr, last_err))
}

/// 保存当前正在运行的服务器句柄与监听信息。
fn store_server(
    tx: oneshot::Sender<()>,
    handle: tokio::task::JoinHandle<()>,
    address: IpAddr,
    port: u16,
) -> Result<(), String> {
    let mut app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
    app_state.server_tx = Some(tx);
    app_state.server_handle = Some(handle);
    app_state.server_address = Some(address);
    app_state.server_port = port;
    Ok(())
}

// -------------------- Tauri 命令 --------------------

#[tauri::command]
async fn get_themes() -> Result<Vec<theme_manager::ThemeInfo>, String> {
    theme_manager::ThemeManager::scan_themes().map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_current_theme() -> Result<String, String> {
    let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
    let config = app_state.config.lock().map_err(|e| e.to_string())?;
    Ok(config.current_theme.clone())
}

#[tauri::command]
async fn set_theme(theme_name: String) -> Result<(), String> {
    // 更新配置中的当前主题
    {
        let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
        let mut config = app_state.config.lock().map_err(|e| e.to_string())?;
        config.current_theme = theme_name.clone();
        config.save().map_err(|e| e.to_string())?;
    }

    // 更新全局活动主题路径：服务器无需重启即可提供新主题文件。
    theme::set_active_theme_path(theme_server_path(&theme_name));

    // 通知所有已打开的主题页面刷新，加载新主题。
    match LIVE_TX.send(LiveMsg::Reload) {
        Ok(receivers) => {
            log_info!(
                "主题已切换为 {}，已向 {} 个主题页面广播刷新命令",
                theme_name,
                receivers
            );
        }
        Err(_) => {
            log_info!("主题已切换为 {}，当前没有已连接的主题页面", theme_name);
        }
    }

    Ok(())
}

#[tauri::command]
async fn upload_theme(file_path: String) -> Result<String, String> {
    let path = std::path::Path::new(&file_path);
    theme_manager::ThemeManager::extract_theme(path).map_err(|e| e.to_string())
}

#[tauri::command]
async fn upload_theme_from_bytes(file_name: String, file_data: Vec<u8>) -> Result<String, String> {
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
async fn delete_theme(theme_folder: String) -> Result<(), String> {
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
async fn install_theme_from_git(repo_url: String, branch: String) -> Result<String, String> {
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
async fn update_git_theme(folder_name: String) -> Result<(), String> {
    theme_manager::ThemeManager::update_git_theme(&folder_name).map_err(|e| e.to_string())
}

#[tauri::command]
async fn check_git_theme_update(folder_name: String) -> Result<bool, String> {
    theme_manager::ThemeManager::check_git_update(&folder_name).map_err(|e| e.to_string())
}

#[tauri::command]
async fn get_git_themes() -> Result<std::collections::HashMap<String, config::GitThemeInfo>, String>
{
    let app_state = APP_STATE.lock().map_err(|e| e.to_string())?;
    let config = app_state.config.lock().map_err(|e| e.to_string())?;
    Ok(config.git_themes.clone())
}

#[derive(Serialize, Deserialize)]
struct ConfigDto {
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
async fn get_config() -> Result<ConfigDto, String> {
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
async fn save_config(config_dto: ConfigDto) -> Result<(), String> {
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

        let (old_theme, new_theme, filter_changed) = {
            let mut config = app_state.config.lock().map_err(|e| e.to_string())?;
            let old_theme = config.current_theme.clone();
            let old_filter = config.process_filter.clone();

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
            should_reload,
            old_tx,
            old_handle,
            shared,
            old_address,
            old_port,
        )
    };

    // 主题路径随时保持与配置一致（若通过保存修改了主题也一并生效）。
    theme::set_active_theme_path(theme_server_path(&new_theme));

    // 主题发生变化时通知已连接页面刷新。
    if old_theme != new_theme {
        let _ = LIVE_TX.send(LiveMsg::Reload);
    }

    // 进程过滤器变化：立即让媒体监听重新匹配当前会话，无需重启应用。
    if filter_changed {
        log_info!("进程过滤器已更新，正在重新加载媒体监听");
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
                        "配置已保存，Web 服务器已重载到 http://{}:{}",
                        address,
                        config_dto.server_port
                    );
                }
                Err(e) => {
                    log_error!(
                        "配置已保存，但 Web 服务器重载到 {}:{} 失败: {}",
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
                        log_warn!("已回退到原监听地址 http://{}:{}", old_address, old_port);
                    }
                    return Err(format!("Web 服务器重载失败: {}", e));
                }
            }
        }
    }

    Ok(())
}

#[tauri::command]
async fn set_locale(locale: String, app: tauri::AppHandle) -> Result<(), String> {
    log_info!("Setting locale to: {}", locale);
    tray::update_tray_menu_language(&app, &locale)
}

#[tauri::command]
async fn get_current_app_id() -> Result<String, String> {
    let display_name = CURRENT_APP_DISPLAY_NAME.lock().map_err(|e| e.to_string())?;
    Ok(display_name.clone())
}

/// 前端挂载并注册事件监听后，取走托盘「检查更新」的待办标记。
///
/// 轻量模式下窗口可能已被销毁，重建窗口后直接 emit 事件会因监听尚未注册而丢失，
/// 因此改由前端就绪后主动查询。
#[tauri::command]
fn take_pending_update_check() -> bool {
    tray::PENDING_TRAY_UPDATE_CHECK.swap(false, std::sync::atomic::Ordering::SeqCst)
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
                0u32,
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

#[tauri::command]
async fn window_minimize(window: tauri::WebviewWindow) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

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

fn clear_window_restore_bounds() {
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
async fn window_toggle_maximize(window: tauri::WebviewWindow) -> Result<bool, String> {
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
async fn window_close(window: tauri::WebviewWindow) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}

#[tauri::command]
async fn window_is_maximized(window: tauri::WebviewWindow) -> Result<bool, String> {
    window_maximized_state(&window)
}

#[tauri::command]
async fn open_url(url: String) -> Result<(), String> {
    let parsed = url::Url::parse(url.trim()).map_err(|_| "无效的链接".to_string())?;
    if !matches!(parsed.scheme(), "http" | "https" | "mailto") {
        return Err("只允许打开 http/https/mailto 链接".to_string());
    }
    open::that(parsed.as_str()).map_err(|e| e.to_string())
}

/// 「关于」页展示的本地目录路径。
#[derive(Serialize)]
struct AppPaths {
    themes_dir: String,
    logs_dir: String,
}

/// 用系统默认程序打开本地文件或目录。
fn open_path(path: &std::path::Path) -> Result<(), String> {
    log_info!("打开本地路径: {}", path.display());
    open::that(path).map_err(|e| format!("打开路径失败: {}", e))
}

#[tauri::command]
async fn get_app_paths() -> Result<AppPaths, String> {
    Ok(AppPaths {
        themes_dir: theme_manager::ThemeManager::get_themes_dir()
            .to_string_lossy()
            .into_owned(),
        logs_dir: logger::Logger::get_log_dir()
            .to_string_lossy()
            .into_owned(),
    })
}

#[tauri::command]
async fn open_themes_dir() -> Result<(), String> {
    theme_manager::ThemeManager::ensure_themes_dir().map_err(|e| e.to_string())?;
    open_path(&theme_manager::ThemeManager::get_themes_dir())
}

#[tauri::command]
async fn open_logs_dir() -> Result<(), String> {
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
async fn open_third_party_licenses(app: tauri::AppHandle) -> Result<(), String> {
    let dir = resolve_licenses_dir(&app)
        .ok_or_else(|| "未找到第三方开源许可文件".to_string())?;
    open_path(&dir.join("index.html"))
}

#[tauri::command]
async fn list_system_fonts() -> Result<Vec<String>, String> {
    Ok(font::list_system_fonts())
}

/// 从主题商店下载 ZIP 并安装到本地主题目录。
///
/// 通过 Rust 后端执行 HTTP 流式下载，并实时推送进度事件 `download-progress`
/// 到前端（含 downloaded / total / percent / slug）。下载完成后复用安全解压逻辑。
#[tauri::command]
async fn download_theme_from_store(
    app: tauri::AppHandle,
    download_url: String,
    slug: String,
) -> Result<String, String> {
    use std::io::Write;

    // 校验下载链接：仅允许 HTTPS
    let parsed_url = url::Url::parse(download_url.trim())
        .map_err(|_| "无效的下载链接".to_string())?;
    if parsed_url.scheme() != "https" {
        return Err("只允许 HTTPS 下载链接".to_string());
    }

    // 校验 slug：防止路径穿越
    theme_manager::ThemeManager::scan_themes()
        .map_err(|e| e.to_string())?; // 确保主题目录存在
    if slug.is_empty() || slug.contains("..") || slug.contains('/') || slug.contains('\\') {
        return Err("无效的主题标识".to_string());
    }

    // 发起流式下载
    log_info!("正在从商店下载主题: {} -> {}", slug, download_url);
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
            .map(|t| if t > 0 { (downloaded as f64 / t as f64 * 100.0).min(100.0) } else { 0.0 })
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
            log_info!("商店主题安装成功: {}", name);
            Ok(name)
        }
        Err(e) => {
            log_error!("商店主题安装失败: {}", e);
            Err(format!("安装主题失败: {}", e))
        }
    }
}

/// 让窗口在 WebView 提交首帧之前就呈现与系统主题一致的底色。
///
/// 前端会等首帧内容就绪后才 `show()`，但 DWM 合成可能早于 WebView 首帧，
/// 若不在暗色模式下预置底色，就会闪出一帧白色。
fn apply_window_background<R: Runtime>(window: &WebviewWindow<R>) {
    let color = match window.theme() {
        Ok(tauri::Theme::Dark) => tauri::window::Color(14, 16, 19, 255),
        _ => tauri::window::Color(247, 248, 250, 255),
    };
    let _ = window.set_background_color(Some(color));
}

/// Windows 11 圆角适配：通过 DWM API 为无边框窗口启用原生圆角
#[cfg(target_os = "windows")]
fn apply_window_rounded_corners<R: Runtime>(window: &WebviewWindow<R>) {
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
fn attach_close_behavior<R: Runtime>(window: &WebviewWindow<R>) {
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

/// 前端静态启动外壳已解析完成，可以显示窗口了。
///
/// 由 index.html 中的 `boot.ts` 在 Vue 启动前调用。只有在窗口是「新建出来
/// 等待显示」的状态下才会真正显示，避免误唤出启动时本应隐藏到托盘的窗口。
#[tauri::command]
fn boot_shell_ready(app: tauri::AppHandle) {
    if !PENDING_BOOT_SHOW.swap(false, Ordering::SeqCst) {
        return;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// 兜底：若页面加载失败（如 dev server 未启动），启动外壳永远不会就绪，
/// 也不能让窗口一直不可见。超时后直接显示。
///
/// 用 swap 消费标记：外壳已经就绪时不会重复显示，也不会把用户在 3 秒内
/// 主动关掉的窗口重新唤出。
fn show_window_if_still_hidden<R: Runtime>(app: tauri::AppHandle<R>) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(3));
        if !PENDING_BOOT_SHOW.swap(false, Ordering::SeqCst) {
            return;
        }
        if let Some(window) = app.get_webview_window("main") {
            log_warn!("启动外壳未就绪，超时后直接显示窗口");
            let _ = window.show();
            let _ = window.set_focus();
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
            PENDING_BOOT_SHOW.store(true, Ordering::SeqCst);
            show_window_if_still_hidden(app.clone());
        }
        Err(e) => log_error!("重建主窗口失败: {}", e),
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logger::init();
    log_info!("应用程序启动");

    // Wayland 任务栏按 app_id 查找同名 .desktop 解析图标，未安装时需要自行登记。
    #[cfg(target_os = "linux")]
    linux_desktop::ensure_desktop_entry();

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
        log_info!("应用程序已重启");
        std::thread::sleep(std::time::Duration::from_millis(500));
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

    std::thread::spawn(move || media_worker(st));

    let (port, current_theme, address) = {
        let config_guard = config.lock().unwrap();
        (
            config_guard.server_port,
            config_guard.current_theme.clone(),
            resolve_address(&config_guard),
        )
    };

    let state_for_server = state.clone();
    let (server_tx, server_handle) = match runtime
        .block_on(async { start_server(state_for_server, address, port, current_theme).await })
    {
        Ok(server) => server,
        Err(e) => {
            log_error!("启动 Web 服务器失败: {}", e);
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
        .invoke_handler(tauri::generate_handler![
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
            updater::check_update,
            updater::start_update,
            window_minimize,
            window_toggle_maximize,
            window_close,
            window_is_maximized,
            open_url,
            get_app_paths,
            open_themes_dir,
            open_logs_dir,
            open_third_party_licenses,
            list_system_fonts,
            download_theme_from_store
        ])
        .setup(move |app| {
            app.manage(updater::PendingUpdate::default());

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
                log_info!("轻量模式：启动时销毁窗口，仅保留后台进程");
                let _ = window.destroy();
            } else {
                attach_close_behavior(&window);

                // 启动时最小化至托盘（由配置 minimize_to_tray 控制）
                if minimize_to_tray {
                    log_info!("启动时最小化至系统托盘");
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
        .run(|_app_handle, event| {
            // 轻量模式销毁最后一个窗口时会请求退出；拦截以继续驻留托盘。
            // code 为 Some 的是 app.exit()/restart() 等主动退出，需放行。
            if let tauri::RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                api.prevent_exit();
            }
        });

    runtime.block_on(async {
        let (tx, handle) = APP_STATE
            .lock()
            .map(|mut app| (app.server_tx.take(), app.server_handle.take()))
            .unwrap_or((None, None));

        // 通知 SSE 连接结束，再停止服务器；超时则强制终止。
        let _ = LIVE_TX.send(LiveMsg::Shutdown);
        if let Some(tx) = tx {
            let _ = tx.send(());
        }
        if let Some(mut handle) = handle
            && tokio::time::timeout(Duration::from_millis(1000), &mut handle)
                .await
                .is_err()
        {
            handle.abort();
            let _ = handle.await;
        }
    });
}
