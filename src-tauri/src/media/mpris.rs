use super::{
    MediaSession, SessionInfo, generate_song_id, get_cached_album_art, matches_process_filter,
    set_cached_album_art,
};
use mpris::PlaybackStatus;
use std::path::PathBuf;
use std::sync::Mutex;

/// 最近一次轮询到的歌曲及其封面地址。
///
/// 封面地址必须和歌曲绑定：部分播放器（例如 Open Orpheus）切歌时会先
/// 发布一条不含 `mpris:artUrl` 的新元数据，随后再单独发布封面。如果只
/// 保存一个全局地址，新歌会拿到上一首的地址，把旧封面按新歌 ID 缓存，
/// 之后即使正确的封面地址到达也不会再更新。
struct ArtReference {
    song_id: String,
    url: Option<String>,
}

pub struct MprisSession {
    last_art: Mutex<Option<ArtReference>>,
}

impl MprisSession {
    fn find_player(&self) -> Result<mpris::Player, String> {
        let finder = mpris::PlayerFinder::new()
            .map_err(|e| format!("Failed to create PlayerFinder: {:?}", e))?;

        let players: Vec<_> = finder
            .iter_players()
            .map_err(|e| format!("Failed to iterate players: {:?}", e))?
            .filter_map(|p| p.ok())
            .collect();

        crate::log_info!("MPRIS2: {} players found", players.len());

        if players.is_empty() {
            return Err("No players found".to_string());
        }

        let mut sorted_players = players;
        sorted_players.sort_by(|a, b| {
            let a_status = a.get_playback_status().unwrap_or(PlaybackStatus::Stopped);
            let b_status = b.get_playback_status().unwrap_or(PlaybackStatus::Stopped);

            match (a_status, b_status) {
                (PlaybackStatus::Playing, PlaybackStatus::Playing) => std::cmp::Ordering::Equal,
                (PlaybackStatus::Playing, _) => std::cmp::Ordering::Less,
                (_, PlaybackStatus::Playing) => std::cmp::Ordering::Greater,
                (PlaybackStatus::Paused, PlaybackStatus::Paused) => std::cmp::Ordering::Equal,
                (PlaybackStatus::Paused, _) => std::cmp::Ordering::Less,
                (_, PlaybackStatus::Paused) => std::cmp::Ordering::Greater,
                _ => std::cmp::Ordering::Equal,
            }
        });

        for player in sorted_players {
            // 每次轮询实时读取过滤器，使保存配置后无需重启即可生效。
            let process_filter = crate::current_process_filter();
            if matches_process_filter(&process_filter, player.bus_name(), player.identity()) {
                crate::log_debug!("MPRIS2: Selected player: {}", player.bus_name());
                return Ok(player);
            }
        }

        Err("No matching player found".to_string())
    }

    fn format_artist_list(artists: &[&str]) -> String {
        artists.join(", ")
    }

    fn extract_display_name(player: &mpris::Player) -> String {
        player.identity().to_string()
    }
}

impl MediaSession for MprisSession {
    fn new() -> Result<Self, String>
    where
        Self: Sized,
    {
        Ok(MprisSession {
            last_art: Mutex::new(None),
        })
    }

    fn poll_current(&self) -> Option<SessionInfo> {
        let player = match self.find_player() {
            Ok(p) => p,
            Err(e) => {
                crate::log_debug!("MPRIS2: {}", e);
                return None;
            }
        };

        let metadata = match player.get_metadata() {
            Ok(m) => m,
            Err(e) => {
                crate::log_debug!("MPRIS2: Failed to get metadata: {:?}", e);
                return None;
            }
        };

        let title = metadata.title().unwrap_or_default().to_string();
        let artists = metadata.artists().unwrap_or_default();
        let artist = Self::format_artist_list(&artists);
        let album = metadata.album_name().unwrap_or_default().to_string();
        let art_url = metadata.art_url().map(str::to_string);
        let length_us = metadata.length().map(|d| d.as_micros() as i64).unwrap_or(0);

        let status = player
            .get_playback_status()
            .unwrap_or(PlaybackStatus::Stopped);
        let is_playing = status == PlaybackStatus::Playing;

        let position_us = player
            .get_position()
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0);

        let display_name = Self::extract_display_name(&player);
        let app_id = player.bus_name().to_string();

        // 每次都整体替换，包含 `art_url` 为空的情况：切歌后播放器可能
        // 先发布无封面元数据，此时不能继续沿用上一首的地址。
        if let Ok(mut last_art) = self.last_art.lock() {
            *last_art = Some(ArtReference {
                song_id: generate_song_id(&title, &artist, &album),
                url: art_url,
            });
        }

        crate::log_info!(
            "MPRIS2: {} - {} by {} [{}]",
            display_name,
            title,
            artist,
            if is_playing { "playing" } else { "paused" }
        );

        Some(SessionInfo {
            title,
            artist,
            album,
            is_playing,
            position_secs: (position_us / 1_000_000).max(0) as u64,
            duration_secs: (length_us / 1_000_000).max(0) as u64,
            app_id,
            app_name: display_name,
        })
    }

    fn get_album_art_base64(&self, artist: &str, title: &str, album: &str) -> Option<String> {
        let song_id = generate_song_id(title, artist, album);

        if let Some(cached) = get_cached_album_art(&song_id) {
            return Some(cached);
        }

        // 只使用与目标歌曲匹配的封面地址，避免把上一首的封面按新歌 ID 缓存。
        let art_url = {
            let last_art = self.last_art.lock().ok()?;
            let reference = last_art.as_ref()?;
            if reference.song_id != song_id {
                return None;
            }
            reference.url.clone()?
        };

        let file_path = file_url_to_path(&art_url)?;

        let data = std::fs::read(&file_path).ok()?;

        use base64::{Engine, engine::general_purpose::STANDARD};
        let mime = mime_guess::from_path(&file_path)
            .first_or_octet_stream()
            .to_string();
        let data_uri = format!("data:{};base64,{}", mime, STANDARD.encode(&data));

        set_cached_album_art(&song_id, data_uri.clone());

        Some(data_uri)
    }
}

/// 将 MPRIS 的 `mpris:artUrl` 转换为本地路径。
///
/// 播放器给出的通常是 `file://` URL，路径部分按 RFC 3986 做百分号编码
/// （空格、非 ASCII 字符等），必须先解码，否则 `std::fs::read` 会失败。
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    if let Ok(parsed) = url::Url::parse(url)
        && let Ok(path) = parsed.to_file_path()
    {
        return Some(path);
    }

    // 兼容少数直接提供绝对路径而非 URL 的播放器。
    let path = PathBuf::from(url);
    path.is_absolute().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::file_url_to_path;
    use std::path::PathBuf;

    #[test]
    fn decodes_percent_encoded_file_urls() {
        assert_eq!(
            file_url_to_path("file:///tmp/%E5%B0%81%E9%9D%A2/a%20b.jpg"),
            Some(PathBuf::from("/tmp/封面/a b.jpg"))
        );
    }

    #[test]
    fn accepts_plain_absolute_paths() {
        assert_eq!(
            file_url_to_path("/tmp/cover.jpg"),
            Some(PathBuf::from("/tmp/cover.jpg"))
        );
    }

    #[test]
    fn rejects_remote_urls() {
        assert_eq!(file_url_to_path("https://example.com/cover.jpg"), None);
    }
}
