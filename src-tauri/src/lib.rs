//! 应用程序库入口。
//!
//! 本文件只保留所有模块共享的公共类型、全局状态与模块声明，具体实现分散在：
//!
//! - `bootstrap`：启动流程（Tauri 构建、窗口与托盘初始化、退出收尾）
//! - `commands`：前端 `invoke` 的命令（主题、配置、本地资源、主题商店）
//! - `window`：自定义标题栏窗口控制（动画、最大化、关闭、轻量模式重建）
//! - `web_server`：`/api/now`、热重载 SSE 与主题文件托管
//! - `single_instance`：单进程检测
//! - `dispatch`：把分散在各模块的命令合并成一个 `invoke` 处理器
//! - `media`、`config`、`tray`、`theme_manager`、`updater` 等：各自领域的实现

use serde::Serialize;
use std::net::IpAddr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::oneshot;

mod bootstrap;
pub(crate) mod commands;
mod config;
mod dispatch;
mod font;
mod i18n;
#[cfg(target_os = "linux")]
mod linux_desktop;
mod logger;
mod media;
mod single_instance;
mod theme;
mod theme_manager;
mod tray;
pub(crate) mod updater;
mod web_server;
pub(crate) mod window;

pub use bootstrap::run;

/// 应用标识符，必须与 `tauri.conf.json` 的 `identifier` 保持一致。
///
/// Linux 上还作为 GTK Application ID 与桌面入口文件名（见 `linux_desktop`）。
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const APP_IDENTIFIER: &str = "com.smtc2web.smtc2web";

/// 当前进程是否运行在 Flatpak 沙盒中。
///
/// `FLATPAK_ID` 由 Flatpak 运行时注入，`/.flatpak-info` 是沙盒内的元数据文件，
/// 两者任一存在都视为 Flatpak 环境。
pub(crate) fn is_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some() || std::path::Path::new("/.flatpak-info").exists()
}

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

/// 应用的全局运行时状态。
pub struct AppState {
    pub(crate) config: Arc<Mutex<config::Config>>,
    /// 用于关闭当前 Web 服务器的 oneshot 发送端
    pub(crate) server_tx: Option<oneshot::Sender<()>>,
    /// 当前 Web 服务器任务句柄（重载时先终止再重建）
    pub(crate) server_handle: Option<tokio::task::JoinHandle<()>>,
    /// 与服务器共享的媒体状态（重载时复用）
    pub(crate) shared_state: Option<Shared>,
    /// 当前服务器实际监听的地址与端口
    pub(crate) server_address: Option<IpAddr>,
    pub(crate) server_port: u16,
}

pub(crate) static APP_STATE: std::sync::LazyLock<Mutex<AppState>> =
    std::sync::LazyLock::new(|| {
        Mutex::new(AppState {
            config: Arc::new(Mutex::new(config::Config::default())),
            server_tx: None,
            server_handle: None,
            shared_state: None,
            server_address: None,
            server_port: 3030,
        })
    });

/// 窗口刚创建、等待前端静态启动外壳绘制完成后再显示。
///
/// WebView 在窗口隐藏时不会提交帧，如果创建后立刻 `show()`，用户先看到的
/// 是一片尚未渲染的空白表面。由 index.html 中的启动脚本在 DOM 就绪后调用
/// `boot_shell_ready`，此时再显示，第一帧就是标题栏外壳。
pub(crate) static PENDING_BOOT_SHOW: AtomicBool = AtomicBool::new(false);

pub(crate) static CURRENT_APP_ID: std::sync::LazyLock<Mutex<String>> =
    std::sync::LazyLock::new(|| Mutex::new(String::new()));

pub(crate) static CURRENT_APP_DISPLAY_NAME: std::sync::LazyLock<Mutex<String>> =
    std::sync::LazyLock::new(|| Mutex::new(String::new()));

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_identifier_matches_tauri_config() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(conf["identifier"].as_str(), Some(APP_IDENTIFIER));
    }
}
