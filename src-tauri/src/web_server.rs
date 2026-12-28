//! 面向浏览器/OBS 的 Web 服务器。
//!
//! 负责 `/api/now` 媒体状态接口（带序列化缓存）、`/api/now/stream` 媒体状态
//! SSE 推送、`/__reload` 热重载 SSE 通道、`/__focus` 单实例唤起端点，以及
//! 主题静态文件托管。服务器的生命周期由 [`crate::AppState`] 持有，保存配置
//! 时可整体重载。

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::{BroadcastStream, ReceiverStream};
use warp::{Filter, Reply};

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
type NowPayload = Arc<Vec<u8>>;
type NowCache = std::sync::LazyLock<std::sync::Mutex<Option<(String, NowPayload)>>>;
static NOW_CACHE: NowCache = std::sync::LazyLock::new(|| Mutex::new(None));

/// `/api/now/stream` 媒体状态 SSE 广播通道。
///
/// 发布的是已序列化并缓存的 `Song` JSON，SSE 客户端之间共享同一份 `Arc`
/// 负载，避免每个连接重复 clone 大封面或重新序列化。
static NOW_TX: std::sync::LazyLock<broadcast::Sender<NowPayload>> =
    std::sync::LazyLock::new(|| broadcast::channel::<NowPayload>(16).0);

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

// Build the serialized `Song` payload from cache. The full Song clone + JSON
// (re)serialization happens at most once per content change, not once per
// browser poll or SSE broadcast.
fn build_now_payload(s: &Shared) -> NowPayload {
    let mut cache = NOW_CACHE.lock().unwrap();
    let song_guard = s.read().unwrap();

    let font_family = APP_STATE
        .lock()
        .ok()
        .and_then(|app| app.config.lock().ok().map(|c| c.font_family.clone()))
        .unwrap_or_default();

    let fp = now_fingerprint(&song_guard, &font_family);
    if let Some((cached_fp, bytes)) = &*cache
        && cached_fp == &fp
    {
        return bytes.clone();
    }

    let mut song = song_guard.clone();
    song.font_family = font_family;
    let bytes: NowPayload = Arc::new(serde_json::to_vec(&song).unwrap_or_default());
    *cache = Some((fp, bytes.clone()));
    bytes
}

// Serve /api/now from a cached serialized payload. On a cache hit we only memcpy
// the already-serialized bytes and wrap them into a response; the full Song
// clone + JSON (re)serialization happens only when content changes.
fn handle_now(s: &Shared) -> warp::reply::Response {
    let body = build_now_payload(s);
    let mut resp = warp::reply::Response::new((*body).clone().into());
    resp.headers_mut().insert(
        "content-type",
        "application/json".parse().expect("content-type header"),
    );
    resp
}

/// 媒体状态变化后调用，向 `/api/now/stream` 订阅者广播最新负载。
///
/// 没有订阅者时直接返回，避免无意义的指纹计算与序列化。
pub(crate) fn publish_now(s: &Shared) {
    if NOW_TX.receiver_count() == 0 {
        return;
    }
    let payload = build_now_payload(s);
    let _ = NOW_TX.send(payload);
}

/// 配置变化（如 `font_family`）后刷新并广播当前媒体状态。
pub(crate) fn notify_now_changed() {
    if NOW_TX.receiver_count() == 0 {
        return;
    }
    let state = APP_STATE
        .lock()
        .ok()
        .and_then(|app| app.shared_state.clone());
    if let Some(state) = state {
        publish_now(&state);
    }
}

async fn send_now_event(
    tx: &mpsc::Sender<Result<warp::sse::Event, warp::Error>>,
    payload: NowPayload,
) -> bool {
    let data = String::from_utf8_lossy(&payload);
    let event = warp::sse::Event::default().event("now").data(data.as_ref());
    tx.send(Ok(event)).await.is_ok()
}

/// `/api/now/stream`：先推送一份当前状态快照，再在内容变化时推送 `now` 事件。
fn handle_now_stream(s: Shared) -> warp::reply::Response {
    let mut live_rx = LIVE_TX.subscribe();
    let mut now_rx = NOW_TX.subscribe();
    let (tx, rx) = mpsc::channel::<Result<warp::sse::Event, warp::Error>>(8);

    tokio::spawn(async move {
        // 在订阅之后读取快照，确保订阅瞬间发生的变化不会漏掉（最多重复一次）。
        let initial = build_now_payload(&s);
        if !send_now_event(&tx, initial).await {
            return;
        }

        loop {
            tokio::select! {
                live = live_rx.recv() => match live {
                    Ok(LiveMsg::Shutdown) | Err(broadcast::error::RecvError::Closed) => break,
                    // Reload 由 /__reload 通道触发页面刷新，这里保持连接等待服务器重载。
                    Ok(LiveMsg::Reload) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                },
                payload = now_rx.recv() => match payload {
                    Ok(payload) => {
                        if !send_now_event(&tx, payload).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        // 慢客户端错过中间事件时，用最新状态重新对齐。
                        let latest = build_now_payload(&s);
                        if !send_now_event(&tx, latest).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
            }
        }
    });

    let mut response = warp::sse::reply(warp::sse::keep_alive().stream(ReceiverStream::new(rx)))
        .into_response();
    // warp 默认只写 `text/event-stream`；显式声明 UTF-8，避免部分客户端
    // （或直接在浏览器打开端点）按本地编码解析中文导致乱码。
    response.headers_mut().insert(
        "content-type",
        "text/event-stream; charset=utf-8"
            .parse()
            .expect("content-type header"),
    );
    response
}

/// `/__focus`：第二个实例启动时调用，唤起运行中实例的主窗口。
///
/// 仅接受本机请求（回环地址或服务器自身绑定的地址），避免局域网远端
/// 任意弹出窗口。
fn handle_focus(remote: Option<SocketAddr>) -> warp::reply::Response {
    let allowed = remote.is_some_and(|addr| {
        addr.ip().is_loopback()
            || APP_STATE
                .lock()
                .ok()
                .and_then(|state| state.server_address)
                .is_some_and(|bound| bound == addr.ip())
    });

    if !allowed {
        log_warn!("/__focus rejected: request from non-local address");
        return warp::reply::with_status("forbidden", warp::http::StatusCode::FORBIDDEN)
            .into_response();
    }

    match crate::window::main_app_handle() {
        Some(handle) => {
            log_info!("Second instance requested focus; showing main window");
            crate::window::show_main_window(&handle);
        }
        // 测试环境或 Tauri 尚未完成启动：返回成功但不唤起窗口。
        None => log_warn!("/__focus: app handle not registered yet"),
    }

    warp::reply::with_status("ok", warp::http::StatusCode::OK).into_response()
}

/// 根据主题名得到服务器使用的磁盘路径（spotify 表示使用内嵌主题）。
fn theme_server_path(theme_name: &str) -> PathBuf {
    if theme_name.is_empty() || theme_name == "spotify" {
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

    let now_stream = warp::path!("api" / "now" / "stream")
        .and(warp::get())
        .and(with_state(state.clone()))
        .map(handle_now_stream);

    let api = warp::path!("api" / "now")
        .and(warp::get())
        .and(with_state(state.clone()))
        .map(|s: Shared| handle_now(&s));

    // 主题/服务器热重载 SSE 端点。
    let reload = warp::path!("__reload").and(warp::get()).map(|| {
        log_info!("Theme page connected to hot-reload channel (/__reload)");
        let rx = LIVE_TX.subscribe();
        let stream = BroadcastStream::new(rx)
            // 收到 Shutdown 时结束流，主动断开连接以便旧监听端口尽快释放。
            .take_while(|res| !matches!(res, Ok(LiveMsg::Shutdown)))
            .map(|_| {
                Ok::<_, warp::Error>(warp::sse::Event::default().event("reload").data("reload"))
            });
        warp::sse::reply(warp::sse::keep_alive().stream(stream))
    });

    // 第二个实例通过该端点唤起运行实例的主窗口（仅本机请求生效）。
    let focus = warp::path("__focus")
        .and(warp::post())
        .and(warp::filters::addr::remote())
        .map(handle_focus);

    let theme_files = warp::path("theme")
        .and(warp::get())
        .and(warp::path::tail())
        .and_then(theme::serve_theme_file);

    let static_files = warp::get()
        .and(warp::path::tail())
        .and_then(theme::serve_theme_file);

    let routes = now_stream
        .or(api)
        .or(reload)
        .or(focus)
        .or(theme_files)
        .or(static_files);
    let addr = SocketAddr::new(address, port);

    if !address.is_loopback() {
        log_warn!(
            "Web server bound to non-loopback address {}; media info and theme files are accessible on the LAN without authentication",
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
        log_info!("Web server started: http://{}:{}", address, port);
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

    /// 验证 `/api/now/stream` 的首帧快照、变化推送，以及旧 `/api/now` 保持兼容。
    #[test]
    fn streams_now_events_without_breaking_json_api() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let state: Shared = Arc::new(RwLock::new(Song::default()));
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
            let mut response = client
                .get(format!("{base}/api/now/stream"))
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());
            let content_type = response
                .headers()
                .get("content-type")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default();
            assert!(
                content_type.starts_with("text/event-stream"),
                "content-type: {content_type}"
            );
            assert!(
                content_type.to_ascii_lowercase().contains("charset=utf-8"),
                "content-type: {content_type}"
            );

            async fn read_until(response: &mut reqwest::Response, needle: &str) -> String {
                let mut acc = String::new();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !acc.contains(needle) {
                        let chunk = response.chunk().await.unwrap().expect("SSE 流提前结束");
                        acc.push_str(&String::from_utf8_lossy(&chunk));
                    }
                })
                .await
                .expect("等待 SSE 事件超时");
                acc
            }

            // 新连接应立即收到当前状态快照。
            let first = read_until(&mut response, "\"title\":\"\"").await;
            assert!(first.contains("event:now"), "首帧: {first}");

            // 状态变化并通过广播发布后应推送新事件。
            {
                let mut song = state.write().unwrap();
                song.title = "新歌".into();
            }
            publish_now(&state);
            let update = read_until(&mut response, "新歌").await;
            assert!(update.contains("event:now"), "更新事件: {update}");

            // 旧 JSON 端点仍返回相同的当前状态。
            let body = client
                .get(format!("{base}/api/now"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap();
            let song: serde_json::Value = serde_json::from_str(&body).unwrap();
            assert_eq!(song["title"], "新歌");

            drop(response);
            handle.abort();
        });
    }

    /// `/__focus` 接受本机请求：即使 AppHandle 未登记（测试环境），
    /// 也应返回成功且不 panic。
    #[test]
    fn focus_endpoint_accepts_local_requests() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let state: Shared = Arc::new(RwLock::new(Song::default()));
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();

        runtime.block_on(async {
            let (_tx, handle) = start_server(
                state,
                IpAddr::from([127, 0, 0, 1]),
                port,
                String::new(),
            )
            .await
            .expect("服务器应能绑定到空闲端口");

            let client = reqwest::Client::new();
            let response = client
                .post(format!("http://127.0.0.1:{port}/__focus"))
                .send()
                .await
                .unwrap();
            assert!(response.status().is_success());

            handle.abort();
        });
    }
}
