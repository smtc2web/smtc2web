//! 媒体状态采集。
//!
//! Windows SMTC 与 Linux MPRIS 的差异统一交给 `mediacollector` 处理，
//! 本模块只保留封面缓存、歌曲 ID 生成，并启动跨平台的监听线程。

use crate::log_error;
use std::collections::HashMap;
use std::sync::Mutex;

static ALBUM_ART_CACHE: std::sync::LazyLock<Mutex<HashMap<String, (String, u64)>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

pub(crate) fn generate_song_id(title: &str, artist: &str, album: &str) -> String {
    format!("{}|{}|{}", title, artist, album)
}

pub(crate) fn get_cached_album_art(song_id: &str) -> Option<String> {
    let cache = ALBUM_ART_CACHE.lock().unwrap();
    cache.get(song_id).map(|(art, _)| art.clone())
}

pub(crate) fn set_cached_album_art(song_id: &str, art: String) {
    let mut cache = ALBUM_ART_CACHE.lock().unwrap();
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    cache.insert(song_id.to_string(), (art, timestamp));

    if cache.len() > 30 {
        let mut entries: Vec<_> = cache.iter().collect();
        entries.sort_by_key(|e| std::cmp::Reverse(e.1.1));
        let to_remove: Vec<String> = entries.iter().skip(30).map(|(k, _)| (*k).clone()).collect();
        for key in to_remove {
            cache.remove(key.as_str());
        }
    }
}

mod collector;

pub use collector::refresh_process_filter;

/// 启动后台媒体监听线程。
pub(crate) fn media_worker(state: crate::Shared) {
    if let Err(error) = collector::run(state) {
        log_error!("Media worker failed: {}", error);
    }
}
