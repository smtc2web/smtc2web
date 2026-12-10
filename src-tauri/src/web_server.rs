//! 面向浏览器/OBS 的 Web 服务器。
//!
//! 负责 `/api/now` 媒体状态接口（带序列化缓存）、`/__reload` 热重载 SSE
//! 通道，以及主题静态文件托管。服务器的生命周期由 [`crate::AppState`]
//! 持有，保存配置时可整体重载。

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tokio::sync::{broadcast, oneshot};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use warp::Filter;

use crate::{APP_STATE, Shared, Song, log_info, log_warn, theme, theme_manager};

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

// Cached serialized /api/now payload so browser polls don't re-clone the Song
// (deep-copying a large base64 album-art String) nor re-serialize the JSON on
// every request. The fingerprint deliberately excludes `last_update` and only
// uses the album-art *length* (O(1)), so a position tick within a second reuses
// the cached response instead of re-rendering the whole cover each poll.
type NowCache = std::sync::LazyLock<std::sync::Mutex<Option<(String, Vec<u8>)>>>;
static NOW_CACHE: NowCache = std::sync::LazyLock::new(|| Mutex::new(None));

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

/// 根据主题名得到服务器使用的磁盘路径（default 表示使用内嵌主题）。
fn theme_server_path(theme_name: &str) -> PathBuf {
    if theme_name.is_empty() || theme_name == "default" {
        PathBuf::new()
    } else {
        theme_manager::ThemeManager::get_theme_server_path(theme_name)
    }
}

/// 把服务器和配置中的主题保持同步，无需重启即可提供新主题文件。
pub(crate) fn activate_theme(theme_name: &str) {
    theme::set_active_theme_path(theme_server_path(theme_name));
}

/// 启动 Web 服务器，返回关闭信号与任务句柄。
pub async fn start_server(
    state: Shared,
    address: IpAddr,
    port: u16,
    current_theme: String,
) -> Result<(oneshot::Sender<()>, tokio::task::JoinHandle<()>), String> {
    // 将主题路径登记为全局活动主题，后续切换主题时无需重启服务器。
    activate_theme(&current_theme);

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
pub fn store_server(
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

/// 停止当前服务器：先通知 SSE 连接断开，再优雅关闭（超时则强制终止）。
///
/// 旧监听端口需要尽快释放，因此关闭过程有上限。
pub async fn stop_server() {
    let (tx, handle) = APP_STATE
        .lock()
        .map(|mut app| (app.server_tx.take(), app.server_handle.take()))
        .unwrap_or((None, None));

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
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::RwLock;

    #[test]
    fn now_fingerprint_ignores_last_update_and_art_payload() {
        let mut song = Song {
            title: "标题".into(),
            artist: "歌手".into(),
            album: "专辑".into(),
            position: Some("01:23".into()),
            duration: Some("03:45".into()),
            pct: Some(36.9),
            is_playing: true,
            last_update: 1,
            album_art: Some("a".repeat(1024)),
            font_family: String::new(),
        };
        let fp = now_fingerprint(&song, "Segoe UI");

        // 播放进度 tick 只更新 last_update，不应使缓存失效。
        song.last_update = 2;
        assert_eq!(fp, now_fingerprint(&song, "Segoe UI"));

        // 封面长度变化、字体变化必须使缓存失效。
        song.album_art = Some("a".repeat(2048));
        assert_ne!(fp, now_fingerprint(&song, "Segoe UI"));
        assert_ne!(fp, now_fingerprint(&Song::default(), "Segoe UI"));
    }

    /// 启动真实服务器，验证 `/api/now` 的缓存失效与主题文件托管。
    ///
    /// 当前活动主题路径是进程级全局状态，本测试固定使用内嵌默认主题，
    /// 并在结束时恢复，避免影响其他测试。
    #[test]
    fn serves_now_and_theme_files() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        // 当前活动主题是全局状态：测试结束时无论成败都恢复为空（内嵌默认主题）。
        struct RestoreDefaultTheme;
        impl Drop for RestoreDefaultTheme {
            fn drop(&mut self) {
                theme::set_active_theme_path(PathBuf::new());
            }
        }
        let _restore = RestoreDefaultTheme;
        theme::set_active_theme_path(PathBuf::new());

        let state: Shared = std::sync::Arc::new(RwLock::new(Song::default()));
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();

        runtime.block_on(async {
            let (_tx, handle) = start_server(
                state.clone(),
                IpAddr::from([127, 0, 0, 1]),
                port,
                String::new(),
            )
            .await
            .expect("服务器应能绑定到空闲端口");

            let base = format!("http://127.0.0.1:{port}");
            let client = reqwest::Client::new();

            // 空状态：/api/now 返回默认 Song（font_family 取自当前配置）。
            let body = client
                .get(format!("{base}/api/now"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            let song: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(song["title"], "");
            assert_eq!(song["is_playing"], false);

            // 内嵌默认主题的静态文件可访问。
            let toml = client
                .get(format!("{base}/theme.toml"))
                .send()
                .await
                .unwrap();
            assert!(toml.status().is_success());
            assert!(toml.text().await.unwrap().contains("[smtc2web.theme]"));

            // 更新状态后立刻拿到新内容（缓存按内容指纹失效）。
            state.write().unwrap().title = "新歌".into();
            let body = client
                .get(format!("{base}/api/now"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            assert!(body.contains("新歌"), "实际响应: {body}");

            handle.abort();
        });
    }
}
