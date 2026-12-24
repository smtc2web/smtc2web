use crate::{log_error, log_info};
use dirs::config_dir;
use notify::{Config as NotifyConfig, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct GitThemeInfo {
    pub repo_url: String,
    pub branch: String,
    pub folder_name: String,
}

/// 用户自定义的主题商店源。
#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct StoreSource {
    pub id: String,
    pub name: String,
    pub url: String,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
#[serde(default)]
pub struct Config {
    pub server_port: u16,
    pub address: String,
    pub current_theme: String,
    pub locale: String,
    pub process_filter: String,
    /// 是否启用自动检查更新
    pub auto_check_update: bool,
    /// 启动时最小化至系统托盘
    pub minimize_to_tray: bool,
    /// 轻量模式：关闭窗口时销毁 WebView，仅保留后台进程
    pub lightweight_mode: bool,
    /// 主题 overlay 使用的字体
    pub font_family: String,
    /// 通过 Git 安装的主题信息（key = folder_name）
    pub git_themes: HashMap<String, GitThemeInfo>,
    /// 用户自定义的主题商店源（官方源内置在前端，不写入配置）
    pub store_sources: Vec<StoreSource>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            server_port: 3030,
            address: "127.0.0.1".to_string(),
            current_theme: "spotify".to_string(),
            locale: "zh-CN".to_string(),
            process_filter: "*".to_string(),
            auto_check_update: true,
            minimize_to_tray: false,
            lightweight_mode: false,
            font_family: "-apple-system, BlinkMacSystemFont, \"Segoe UI\", \"Microsoft YaHei\", \"PingFang SC\", \"Hiragino Sans GB\", sans-serif"
                .to_string(),
            git_themes: HashMap::new(),
            store_sources: Vec::new(),
        }
    }
}

impl Config {
    pub fn get_config_path() -> PathBuf {
        let mut config_path = config_dir().unwrap_or_else(|| PathBuf::from("."));
        config_path.push("smtc2web");
        config_path.push("config.toml");
        config_path
    }

    // 已被下面的带错误处理的load方法替代

    pub fn save(&self) -> Result<(), Box<dyn std::error::Error>> {
        let config_path = Self::get_config_path();

        if let Some(parent) = config_path.parent() {
            fs::create_dir_all(parent)?;
        }

        // 使用默认的 TOML 序列化
        let content = toml::to_string_pretty(self)?;

        fs::write(&config_path, content)?;
        Ok(())
    }

    /// 启动配置文件监控
    pub fn start_monitoring(config: Arc<Mutex<Self>>) {
        let config_path = Self::get_config_path();
        let config_dir = config_path.parent().unwrap_or(config_path.as_path());

        // 创建监视器
        let (tx, rx) = std::sync::mpsc::channel();

        let mut watcher: RecommendedWatcher = Watcher::new(
            move |res| {
                let _ = tx.send(res);
            },
            NotifyConfig::default(),
        )
        .expect("Failed to create watcher");

        // 监听配置文件
        if let Err(e) = watcher.watch(config_dir, RecursiveMode::NonRecursive) {
            log_error!("Failed to watch config directory: {}", e);
            return;
        }

        // 在单独的线程中处理文件变化事件
        thread::spawn(move || {
            // 保持 watcher 存活；否则 notify 停止且 sender 被 drop，
            // 下方 recv_timeout 会立即返回 Disconnected，导致忙循环吃满一核。
            let _watcher = watcher;

            let mut last_modified = fs::metadata(&config_path)
                .ok()
                .and_then(|meta| meta.modified().ok());

            loop {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(Ok(event)) => {
                        // 检查是否是配置文件的修改事件
                        if event.paths.contains(&config_path) {
                            // 避免重复处理同一修改事件
                            let current_modified = fs::metadata(&config_path)
                                .ok()
                                .and_then(|meta| meta.modified().ok());

                            if current_modified != last_modified {
                                last_modified = current_modified;

                                // 重新加载配置
                                match Self::load() {
                                    Ok(new_config) => {
                                        log_info!("Config file updated, reloading...");
                                        // 更新共享配置
                                        let font_changed = {
                                            let mut config_guard = config.lock().unwrap();
                                            let changed =
                                                config_guard.font_family != new_config.font_family;
                                            *config_guard = new_config;
                                            changed
                                        };
                                        if font_changed {
                                            crate::web_server::notify_now_changed();
                                        }
                                        // 配置文件被外部修改：同步刷新媒体监听的进程过滤器。
                                        crate::media::refresh_process_filter();
                                    }
                                    Err(e) => {
                                        log_error!("Failed to reload config: {}", e);
                                    }
                                }
                            }
                        }
                    }
                    Ok(Err(e)) => {
                        log_error!("Watch error: {}", e);
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        // 超时，继续监听
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                        // sender 被 drop（watcher 停止）时退出，避免忙循环
                        break;
                    }
                }
            }
        });
    }

    /// 加载配置并处理错误
    pub fn load() -> Result<Self, Box<dyn std::error::Error>> {
        let config_path = Self::get_config_path();

        if !config_path.exists() {
            // 创建配置目录
            if let Some(parent) = config_path.parent() {
                fs::create_dir_all(parent)?;
            }

            // 保存默认配置并返回
            let default_config = Self::default();
            default_config.save()?;
            return Ok(default_config);
        }

        // 读取配置文件并解析
        let content = fs::read_to_string(&config_path)?;
        let mut config: Self = toml::from_str(&content)?;
        // 旧版本内置默认主题使用 `default`（或留空）作为目录名，现为内置 spotify 主题；
        // 只有磁盘上不存在同名 `default` 主题时才迁移，避免影响商店安装的 default 主题。
        if config.current_theme.is_empty()
            || (config.current_theme == "default"
                && !crate::theme_manager::ThemeManager::get_themes_dir()
                    .join("default")
                    .join("theme.toml")
                    .exists())
        {
            config.current_theme = "spotify".to_string();
        }
        Ok(config)
    }
}
