//! 跨平台媒体监听。
//!
//! 使用 `mediacollector` 统一读取 Windows SMTC 与 Linux MPRIS 的媒体会话，
//! 再按用户配置的进程过滤器选出当前会话，转换成 [`crate::Song`] 写入共享状态。
//!
//! `mediacollector` 在后台按 500 ms（播放中）/ 1 s（空闲）校准进度锚点，
//! 但不会为纯进度变化派发事件，因此这里按自己的节奏调用
//! [`SessionInfo::position_at`] 做插值，只在展示内容真正变化时才写回状态。

use super::{generate_song_id, get_cached_album_art, set_cached_album_art};
use crate::{CURRENT_APP_DISPLAY_NAME, CURRENT_APP_ID, Shared, Song, format_duration};
use base64::{Engine, engine::general_purpose::STANDARD};
use mediacollector::{Artwork, Manager, ManagerOptions, Selection, SessionInfo};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use url::Url;

/// 播放中重新插值进度的间隔。
const TICK_PLAYING: Duration = Duration::from_millis(200);
/// 暂停或无会话时的轮询间隔。
const TICK_IDLE: Duration = Duration::from_millis(500);
/// 后端初始化失败后的首次重试间隔。
const RETRY_INTERVAL: Duration = Duration::from_secs(2);
/// 后端初始化失败后的最大重试间隔。
const MAX_RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// 单张封面允许的最大字节数，与 `mediacollector` 的默认上限一致。
const MAX_ARTWORK_BYTES: u64 = 10 * 1024 * 1024;
/// 下载远程封面的超时时间。
const ARTWORK_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
/// 远程封面下载失败后的重试间隔，避免每次轮询都重复请求。
const REMOTE_ARTWORK_RETRY_INTERVAL: Duration = Duration::from_secs(30);

/// 最近下载失败的远程封面地址及失败时间。
static FAILED_REMOTE_ARTWORK: LazyLock<Mutex<HashMap<String, Instant>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 保存配置后请求媒体监听线程重新评估当前会话（进程过滤器热更新）。
static FILTER_REFRESH_REQUESTED: AtomicBool = AtomicBool::new(false);

/// 媒体监听线程句柄，用于保存配置后唤醒它重新读取过滤器。
static MEDIA_THREAD: Mutex<Option<std::thread::Thread>> = Mutex::new(None);

/// 请求立即按最新配置重新评估当前媒体会话。
///
/// 过滤器本身在每轮循环中实时读取，这里只需唤醒处于 park 状态的监听线程，
/// 使其立刻执行下一次会话匹配。
pub fn refresh_process_filter() {
    FILTER_REFRESH_REQUESTED.store(true, Ordering::SeqCst);
    if let Some(thread) = MEDIA_THREAD.lock().ok().and_then(|guard| guard.clone()) {
        thread.unpark();
    }
}

/// 启动媒体监听循环，直到线程被意外终止才会返回。
pub fn run(state: Shared) -> Result<(), String> {
    let manager = create_manager()?;

    // 登记线程句柄，供保存配置后唤醒以热更新进程过滤器。
    *MEDIA_THREAD.lock().unwrap() = Some(std::thread::current());

    let mut last_song = Song::default();
    let mut had_session = false;
    let mut app_id = String::new();
    let mut app_name = String::new();

    loop {
        if FILTER_REFRESH_REQUESTED.swap(false, Ordering::SeqCst) {
            crate::log_debug!("Process filter updated; re-evaluating current media session");
        }

        // 每轮实时读取过滤器，使保存配置后无需重启即可生效。
        let selection = Selection::with_app_filter(crate::current_process_filter());
        let session = manager.current(&selection);
        let now = Instant::now();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();

        match session {
            Some(info) => {
                had_session = true;

                if info.app.id != app_id {
                    app_id = info.app.id.clone();
                    *CURRENT_APP_ID.lock().unwrap() = app_id.clone();
                }

                let display_name = info.app.display_name().to_string();
                if display_name != app_name {
                    app_name = display_name;
                    *CURRENT_APP_DISPLAY_NAME.lock().unwrap() = app_name.clone();
                }

                let song = build_song(&info, now, timestamp);
                if !same_content(&song, &last_song) {
                    *state.write().unwrap() = song.clone();
                    last_song = song;
                    crate::web_server::publish_now(&state);
                }
            }
            None => {
                if had_session {
                    had_session = false;
                    last_song = Song::default();
                    *state.write().unwrap() = Song::default();
                    crate::web_server::publish_now(&state);
                }
                if !app_id.is_empty() || !app_name.is_empty() {
                    app_id.clear();
                    app_name.clear();
                    *CURRENT_APP_ID.lock().unwrap() = String::new();
                    *CURRENT_APP_DISPLAY_NAME.lock().unwrap() = String::new();
                }
            }
        }

        let interval = if last_song.is_playing {
            TICK_PLAYING
        } else {
            TICK_IDLE
        };
        std::thread::park_timeout(interval);
    }
}

/// 创建媒体管理器；后端暂时不可用时按指数退避重试。
fn create_manager() -> Result<Manager, String> {
    let mut delay = RETRY_INTERVAL;
    loop {
        match Manager::with_options(ManagerOptions::default()) {
            Ok(manager) => return Ok(manager),
            Err(mediacollector::Error::UnsupportedPlatform) => {
                return Err("当前平台不支持媒体会话采集".to_string());
            }
            Err(error) => {
                crate::log_warn!(
                    "Failed to initialize media listener; retrying in {}s: {}",
                    delay.as_secs(),
                    error
                );
                std::thread::sleep(delay);
                delay = (delay * 2).min(MAX_RETRY_INTERVAL);
            }
        }
    }
}

/// 把一次会话快照转换成前端使用的 [`Song`]。
fn build_song(info: &SessionInfo, now: Instant, timestamp: u64) -> Song {
    let mut song = Song {
        is_playing: info.status.is_playing(),
        last_update: timestamp,
        ..Song::default()
    };

    let Some(track) = info.track.as_ref() else {
        return song;
    };

    song.title = track.title.clone().unwrap_or_default();
    song.artist = track.artists.join(", ");
    song.album = track.album.clone().unwrap_or_default();

    // 与旧实现一致：只有已知总时长时才展示进度，未知进度按 0 处理。
    if let Some(duration) = track.duration.filter(|duration| !duration.is_zero()) {
        let position_secs = info.position_at(now).unwrap_or_default().as_secs();
        let duration_secs = duration.as_secs();
        if duration_secs > 0 {
            song.position = Some(format_duration(position_secs));
            song.duration = Some(format_duration(duration_secs));
            let pct = (position_secs as f64 * 100.0) / duration_secs as f64;
            song.pct = Some((pct * 10.0).round() / 10.0);
        }
    }

    song.album_art = album_art_data_uri(
        &song.title,
        &song.artist,
        &song.album,
        track.artwork.as_ref(),
    );

    song
}

/// 返回封面图的 `data:` URI，按歌曲 ID 复用缓存。
///
/// 后端已经读到本地图片字节时直接编码；对于后端未能读取的本地
/// `file://` 路径、`data:` URI 或 `http(s)` 地址，在这里补做解析。
/// Flatpak 沙盒中宿主播放器的封面通常是本地路径，或者（沙盒不可读时）
/// 远程图片地址，这两类都通过这里兜底。
fn album_art_data_uri(
    title: &str,
    artist: &str,
    album: &str,
    artwork: Option<&Artwork>,
) -> Option<String> {
    let song_id = generate_song_id(title, artist, album);

    if let Some(cached) = get_cached_album_art(&song_id) {
        return Some(cached);
    }

    let artwork = artwork?;
    let (bytes, mime) = resolve_artwork(artwork)?;
    let mime = mime.as_deref().unwrap_or("image/jpeg");
    let data_uri = format!("data:{};base64,{}", mime, STANDARD.encode(bytes.as_ref()));
    set_cached_album_art(&song_id, data_uri.clone());
    Some(data_uri)
}

/// 从 [`Artwork`] 中取出图片字节及其 MIME 类型。
fn resolve_artwork(artwork: &Artwork) -> Option<(Cow<'_, [u8]>, Option<String>)> {
    if let Some(bytes) = artwork.bytes() {
        return Some((Cow::Borrowed(bytes), artwork.mime().map(str::to_owned)));
    }

    let url = artwork.url()?.trim();
    if url.is_empty() {
        return None;
    }

    let resolved = resolve_artwork_url(url)?;
    let mime = resolved.mime.or_else(|| artwork.mime().map(str::to_owned));
    Some((Cow::Owned(resolved.bytes), mime))
}

/// `resolve_artwork_url` 解析出的图片数据。
struct ResolvedArtwork {
    bytes: Vec<u8>,
    mime: Option<String>,
}

/// 解析 MPRIS `artUrl`：支持本地路径、`file://`、`data:` 与 `http(s)://`。
fn resolve_artwork_url(raw: &str) -> Option<ResolvedArtwork> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }

    if let Some(payload) = raw.strip_prefix("data:") {
        return decode_data_uri(payload);
    }

    // 少数播放器直接给出绝对路径（Windows 盘符路径也在这里处理）。
    if Path::new(raw).is_absolute() {
        return read_local_artwork(Path::new(raw));
    }

    let parsed = Url::parse(raw).ok()?;
    match parsed.scheme() {
        "file" => {
            let path = parsed.to_file_path().ok()?;
            read_local_artwork(&path)
        }
        "http" | "https" => fetch_remote_artwork(&parsed),
        _ => None,
    }
}

/// 读取本地封面文件，限制大小并识别 MIME。
fn read_local_artwork(path: &Path) -> Option<ResolvedArtwork> {
    let metadata = std::fs::metadata(path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_ARTWORK_BYTES {
        return None;
    }

    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ARTWORK_BYTES {
        return None;
    }

    let mime = sniff_image_mime(&bytes).map(str::to_owned).or_else(|| {
        mime_guess::from_path(path)
            .first()
            .map(|mime| mime.essence_str().to_owned())
    });
    Some(ResolvedArtwork { bytes, mime })
}

/// 下载 `http(s)` 封面；失败后按间隔重试，避免轮询线程频繁发请求。
fn fetch_remote_artwork(url: &Url) -> Option<ResolvedArtwork> {
    let key = url.as_str();
    if !should_attempt_remote_artwork(key) {
        return None;
    }

    match fetch_remote_artwork_inner(url) {
        Some(artwork) => Some(artwork),
        None => {
            mark_remote_artwork_failed(key);
            None
        }
    }
}

fn should_attempt_remote_artwork(url: &str) -> bool {
    let Ok(cache) = FAILED_REMOTE_ARTWORK.lock() else {
        return true;
    };
    cache
        .get(url)
        .is_none_or(|attempted| attempted.elapsed() >= REMOTE_ARTWORK_RETRY_INTERVAL)
}

fn mark_remote_artwork_failed(url: &str) {
    let Ok(mut cache) = FAILED_REMOTE_ARTWORK.lock() else {
        return;
    };
    let now = Instant::now();
    cache.insert(url.to_owned(), now);
    cache.retain(|_, attempted| now.duration_since(*attempted) < REMOTE_ARTWORK_RETRY_INTERVAL);
    if cache.len() > 64 {
        cache.clear();
    }
}

fn fetch_remote_artwork_inner(url: &Url) -> Option<ResolvedArtwork> {
    let client = reqwest::blocking::Client::builder()
        .timeout(ARTWORK_FETCH_TIMEOUT)
        .user_agent(concat!("smtc2web/", env!("CARGO_PKG_VERSION")))
        .build()
        .ok()?;
    let response = client
        .get(url.clone())
        .send()
        .ok()?
        .error_for_status()
        .ok()?;

    if response
        .content_length()
        .is_some_and(|length| length > MAX_ARTWORK_BYTES)
    {
        return None;
    }

    let header_mime = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| value.starts_with("image/"));

    let mut bytes = Vec::new();
    response
        .take(MAX_ARTWORK_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_ARTWORK_BYTES {
        return None;
    }

    let sniffed = sniff_image_mime(&bytes).map(str::to_owned);
    let mime = sniffed.or(header_mime)?;
    Some(ResolvedArtwork {
        bytes,
        mime: Some(mime),
    })
}

/// 解析 `data:` URI 中的图片内容。
fn decode_data_uri(payload: &str) -> Option<ResolvedArtwork> {
    let (metadata, data) = payload.split_once(',')?;
    let mut parts = metadata.split(';');
    let mime = parts
        .next()
        .filter(|mime| !mime.is_empty())
        .map(|mime| mime.to_ascii_lowercase());
    let is_base64 = parts.any(|part| part.eq_ignore_ascii_case("base64"));

    let bytes = if is_base64 {
        STANDARD.decode(data.trim()).ok()?
    } else {
        percent_decode(data)?
    };
    if bytes.is_empty() || bytes.len() as u64 > MAX_ARTWORK_BYTES {
        return None;
    }

    let mime = sniff_image_mime(&bytes).map(str::to_owned).or(mime);
    Some(ResolvedArtwork { bytes, mime })
}

fn percent_decode(input: &str) -> Option<Vec<u8>> {
    let bytes = input.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            output.push((high << 4) | low);
            index += 3;
        } else {
            output.push(bytes[index]);
            index += 1;
        }
    }
    Some(output)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// 根据文件头识别常见图片 MIME，避免把 HTML 错误页缓存成封面。
fn sniff_image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some("image/gif");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    if bytes.starts_with(b"BM") {
        return Some("image/bmp");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        match &bytes[8..12] {
            b"avif" | b"avis" => return Some("image/avif"),
            b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" => {
                return Some("image/heic");
            }
            _ => {}
        }
    }
    None
}

/// 比较两份展示内容，忽略仅用于标记更新时间的 `last_update`。
fn same_content(left: &Song, right: &Song) -> bool {
    left.title == right.title
        && left.artist == right.artist
        && left.album == right.album
        && left.album_art == right.album_art
        && left.position == right.position
        && left.duration == right.duration
        && left.pct == right.pct
        && left.is_playing == right.is_playing
}

#[cfg(test)]
mod tests {
    use super::{album_art_data_uri, build_song, same_content};
    use crate::Song;
    use mediacollector::{
        AppInfo, Artwork, ArtworkSource, PlaybackStatus, Position, SessionId, SessionInfo, Track,
    };
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn track(title: &str) -> Track {
        Track {
            title: Some(title.to_string()),
            artists: vec!["Artist A".into(), "Artist B".into()],
            album: Some("Album".into()),
            album_artist: None,
            track_number: None,
            duration: Some(Duration::from_secs(300)),
            position: None,
            artwork: None,
        }
    }

    fn session(status: PlaybackStatus, track: Option<Track>) -> SessionInfo {
        SessionInfo {
            id: SessionId::new("app"),
            app: AppInfo {
                id: "app".into(),
                name: Some("App".into()),
            },
            status,
            track,
        }
    }

    #[test]
    fn builds_metadata_and_freezes_position_when_paused() {
        let now = Instant::now();
        let mut info = session(PlaybackStatus::Paused, Some(track("Song")));
        info.track.as_mut().unwrap().position = Some(Position {
            position: Duration::from_secs(65),
            captured_at: now,
            rate: 1.0,
        });

        let song = build_song(&info, now + Duration::from_secs(30), 1234);

        assert_eq!(song.title, "Song");
        assert_eq!(song.artist, "Artist A, Artist B");
        assert_eq!(song.album, "Album");
        assert!(!song.is_playing);
        assert_eq!(song.position.as_deref(), Some("01:05"));
        assert_eq!(song.duration.as_deref(), Some("05:00"));
        assert_eq!(song.pct, Some(21.7));
        assert_eq!(song.last_update, 1234);
    }

    #[test]
    fn interpolates_position_while_playing() {
        let now = Instant::now();
        let mut info = session(PlaybackStatus::Playing, Some(track("Playing")));
        info.track.as_mut().unwrap().position = Some(Position {
            position: Duration::from_secs(60),
            captured_at: now,
            rate: 1.0,
        });

        let song = build_song(&info, now + Duration::from_secs(5), 0);

        assert_eq!(song.position.as_deref(), Some("01:05"));
        assert!(song.is_playing);
    }

    #[test]
    fn session_without_track_keeps_default_metadata() {
        let song = build_song(&session(PlaybackStatus::Paused, None), Instant::now(), 7);

        assert_eq!(song.title, "");
        assert_eq!(song.artist, "");
        assert_eq!(song.album, "");
        assert_eq!(song.position, None);
        assert!(!song.is_playing);
    }

    #[test]
    fn encodes_local_artwork_as_data_uri() {
        let artwork = Artwork {
            mime: Some("image/png".into()),
            source: ArtworkSource::Bytes(Arc::from(&b"hi"[..])),
        };

        let uri = album_art_data_uri("Bytes", "Artist", "Album", Some(&artwork));

        assert_eq!(uri.as_deref(), Some("data:image/png;base64,aGk="));
    }

    #[test]
    fn ignores_artwork_with_unsupported_url() {
        let artwork = Artwork {
            mime: None,
            source: ArtworkSource::Url("ftp://example.com/cover.jpg".into()),
        };

        assert_eq!(
            album_art_data_uri("Unsupported", "Artist", "Album", Some(&artwork)),
            None
        );
    }

    #[test]
    fn reads_local_file_url_artwork() {
        let path = std::env::temp_dir().join(format!(
            "smtc2web-cover-{}-{}.png",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nhi").unwrap();
        let url = url::Url::from_file_path(&path).unwrap().to_string();

        let artwork = Artwork {
            mime: None,
            source: ArtworkSource::Url(url),
        };
        let uri = album_art_data_uri("FileUrl", "Artist", "Album", Some(&artwork));

        let _ = std::fs::remove_file(&path);
        assert!(
            uri.as_deref()
                .is_some_and(|uri| uri.starts_with("data:image/png;base64,"))
        );
    }

    #[test]
    fn decodes_data_uri_artwork() {
        let artwork = Artwork {
            mime: None,
            source: ArtworkSource::Url("data:image/png;base64,aGk=".into()),
        };

        assert_eq!(
            album_art_data_uri("DataUrl", "Artist", "Album", Some(&artwork)).as_deref(),
            Some("data:image/png;base64,aGk=")
        );
    }

    #[test]
    fn content_comparison_ignores_last_update() {
        let mut left = Song::default();
        let mut right = Song {
            last_update: 99,
            ..Song::default()
        };
        assert!(same_content(&left, &right));

        right.title = "changed".into();
        assert!(!same_content(&left, &right));

        left.title = "changed".into();
        assert!(same_content(&left, &right));
    }
}
