//! lrclib.net 在线歌词搜索：按“歌手 - 歌名”搜索、按歌手/歌名匹配度与时长（±2 秒）排序，
//! 选择后把歌词保存到本地歌曲同目录的同名 `.lrc`。

use crate::library::{SourceRef, Track};
use serde::Deserialize;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const API_SEARCH: &str = "https://lrclib.net/api/search";

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct LrclibRecord {
    #[serde(default)]
    pub id: i64,
    #[serde(default)]
    pub track_name: String,
    #[serde(default)]
    pub artist_name: String,
    #[serde(default)]
    pub album_name: String,
    #[serde(default)]
    pub duration: f64,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(default)]
    pub synced_lyrics: Option<String>,
    #[serde(default)]
    pub plain_lyrics: Option<String>,
}

/// 排序后的候选歌词。
#[derive(Debug, Clone)]
pub struct LyricCandidate {
    pub id: i64,
    pub track_name: String,
    pub artist_name: String,
    pub album_name: String,
    pub duration: f64,
    /// 是否为带时间轴的同步歌词。
    pub synced: bool,
    /// 最终写入 `.lrc` 的文本（有同步歌词用同步歌词，否则纯文本）。
    pub lyrics: String,
    pub score: f64,
    /// 与本地歌曲时长的差值（秒）；未知时为 None。
    pub duration_diff: Option<f64>,
    pub same_duration: bool,
    /// 匹配度最高、默认选中的条目。
    pub recommended: bool,
}

/// 默认搜索词：`歌手 - 歌名`。
pub fn default_query(artist: &str, title: &str) -> String {
    let artist = artist.trim();
    let title = title.trim();
    if artist.is_empty() {
        title.to_string()
    } else if title.is_empty() {
        artist.to_string()
    } else {
        format!("{artist} - {title}")
    }
}

/// 从搜索框文本解析出 (歌手, 歌名)。支持 `歌手 - 歌名` 与 `歌手-歌名`；
/// 没有分隔符时整串当作歌名（使用宽松的 q 搜索）。
pub fn parse_query(query: &str) -> (String, String) {
    let q = query.trim();
    if let Some((a, b)) = q.split_once(" - ") {
        let (a, b) = (a.trim(), b.trim());
        if !a.is_empty() && !b.is_empty() {
            return (a.to_string(), b.to_string());
        }
    }
    if let Some((a, b)) = q.split_once('-') {
        let (a, b) = (a.trim(), b.trim());
        if !a.is_empty() && !b.is_empty() {
            return (a.to_string(), b.to_string());
        }
    }
    (String::new(), q.to_string())
}

/// 百分号编码 UTF-8 参数值。
pub fn encode_component(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => {
                out.push('%');
                out.push_str(&format!("{b:02X}"));
            }
        }
    }
    out
}

/// 解析代理设置：空字符串表示直连；未带协议时补 `http://`。
pub fn parse_proxy(raw: &str) -> Result<Option<ureq::Proxy>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let normalized = if s.contains("://") {
        s.to_string()
    } else {
        format!("http://{s}")
    };
    ureq::Proxy::new(&normalized)
        .map(Some)
        .map_err(|e| format!("歌词搜索代理地址无效（{s}）：{e}"))
}

pub fn search(
    artist: &str,
    title: &str,
    query: &str,
    target_duration: f64,
    proxy: &str,
) -> Result<Vec<LyricCandidate>, String> {
    let artist = artist.trim();
    let title = title.trim();
    let q = query.trim();
    let mut records: Vec<LrclibRecord> = Vec::new();
    if !artist.is_empty() && !title.is_empty() {
        let url = format!(
            "{API_SEARCH}?artist_name={}&track_name={}",
            encode_component(artist),
            encode_component(title)
        );
        records = fetch_records(&url, proxy)?;
    }
    if records.is_empty() && !q.is_empty() {
        let url = format!("{API_SEARCH}?q={}", encode_component(q));
        records = fetch_records(&url, proxy)?;
    }
    Ok(rank(records, artist, title, target_duration))
}

/// 直接请求 lrclib.net 搜索接口并解析记录（批量匹配复用同一 HTTP 客户端配置）。
pub fn fetch_records(url: &str, proxy: &str) -> Result<Vec<LrclibRecord>, String> {
    let proxy = parse_proxy(proxy)?;
    let mut builder = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(Duration::from_secs(45)))
        .user_agent(format!(
            "DMusic/{} (https://github.com/dhjz/dmusic)",
            env!("CARGO_PKG_VERSION")
        ))
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .root_certs(ureq::tls::RootCerts::PlatformVerifier)
                .build(),
        );
    if let Some(p) = proxy {
        builder = builder.proxy(Some(p));
    }
    let agent: ureq::Agent = builder.build().into();
    let mut resp = agent
        .get(url)
        .call()
        .map_err(|e| format!("连接 lrclib.net 失败：{e}"))?;
    let text = resp
        .body_mut()
        .read_to_string()
        .map_err(|e| format!("读取 lrclib.net 返回失败：{e}"))?;
    let records: Vec<LrclibRecord> = serde_json::from_str(&text)
        .map_err(|e| format!("lrclib.net 返回格式异常：{e}"))?;
    Ok(records)
}

/// 按歌名/歌手相似度 + 时长误差（±2 秒加分）+ 同步歌词加分排序，第一名标记为推荐。
pub fn rank(
    records: Vec<LrclibRecord>,
    artist: &str,
    title: &str,
    target_duration: f64,
) -> Vec<LyricCandidate> {
    let mut out: Vec<LyricCandidate> = records
        .into_iter()
        .filter_map(|r| {
            let synced_text = r
                .synced_lyrics
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let plain_text = r
                .plain_lyrics
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let (lyrics, synced) = match (synced_text, plain_text) {
                (Some(s), _) => (s.to_string(), true),
                (None, Some(p)) => (p.to_string(), false),
                (None, None) => return None,
            };
            let title_sim = similarity(title, &r.track_name);
            let artist_sim = if artist.trim().is_empty() {
                0.5
            } else {
                similarity(artist, &r.artist_name)
            };
            let duration_diff = if target_duration > 1.0 && r.duration > 1.0 {
                Some((r.duration - target_duration).abs())
            } else {
                None
            };
            let same_duration = duration_diff.is_some_and(|d| d <= 2.0);
            let mut score = title_sim * 0.6 + artist_sim * 0.4;
            if let Some(d) = duration_diff {
                if d <= 2.0 {
                    score += 0.25;
                } else if d <= 5.0 {
                    score += 0.08;
                } else if d > 15.0 {
                    score -= 0.15;
                }
            }
            if synced {
                score += 0.08;
            }
            if r.instrumental {
                score -= 0.05;
            }
            Some(LyricCandidate {
                id: r.id,
                track_name: r.track_name,
                artist_name: r.artist_name,
                album_name: r.album_name,
                duration: r.duration,
                synced,
                lyrics,
                score,
                duration_diff,
                same_duration,
                recommended: false,
            })
        })
        .collect();
    out.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| {
                a.duration_diff
                    .unwrap_or(999.0)
                    .total_cmp(&b.duration_diff.unwrap_or(999.0))
            })
            .then_with(|| b.synced.cmp(&a.synced))
    });
    out.truncate(40);
    if let Some(first) = out.first_mut() {
        first.recommended = true;
    }
    out
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn similarity(a: &str, b: &str) -> f64 {
    let a = normalize(a);
    let b = normalize(b);
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    if a.contains(&b) || b.contains(&a) {
        let (short, long) = if a.chars().count() <= b.chars().count() {
            (&a, &b)
        } else {
            (&b, &a)
        };
        let ratio = short.chars().count() as f64 / long.chars().count().max(1) as f64;
        return 0.55 + 0.35 * ratio;
    }
    dice(&a, &b)
}

fn dice(a: &str, b: &str) -> f64 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    if ca.len() < 2 || cb.len() < 2 {
        return if ca.iter().any(|c| cb.contains(c)) {
            0.3
        } else {
            0.0
        };
    }
    let mut counts: HashMap<(char, char), i32> = HashMap::new();
    for w in cb.windows(2) {
        *counts.entry((w[0], w[1])).or_insert(0) += 1;
    }
    let mut hits = 0usize;
    for w in ca.windows(2) {
        if let Some(c) = counts.get_mut(&(w[0], w[1]))
            && *c > 0
        {
            *c -= 1;
            hits += 1;
        }
    }
    2.0 * hits as f64 / ((ca.len() - 1 + cb.len() - 1) as f64)
}

/// 保存选中的歌词：
/// - 本地歌曲：保存到歌曲同目录的 `<同名>.lrc`；
/// - WebDAV 曲目：保存到 `data/lyrics/<id>.lrc`（下次扫描 WebDAV 时自动读取）。
pub fn save_lyrics_file(track: &Track, text: &str) -> Result<PathBuf, String> {
    match track.source {
        SourceRef::Local(_) | SourceRef::External => {
            let audio = Path::new(&track.path);
            let lrc = audio.with_extension("lrc");
            fs::write(&lrc, text.as_bytes())
                .map_err(|e| format!("写入歌词文件失败：{}（{e}）", lrc.display()))?;
            Ok(lrc)
        }
        SourceRef::WebDav(_) => {
            let dir = crate::config::lyrics_cache_dir();
            fs::create_dir_all(&dir).map_err(|e| format!("创建歌词缓存目录失败：{e}"))?;
            let lrc = dir.join(format!("{:016x}.lrc", track.id));
            fs::write(&lrc, text.as_bytes())
                .map_err(|e| format!("写入歌词缓存失败：{}（{e}）", lrc.display()))?;
            Ok(lrc)
        }
    }
}

/// 将繁体中文歌词转换为简体中文（保留 `[mm:ss.xx]` 时间标签）。
pub fn convert_t2s(text: &str) -> String {
    hanconv::t2s(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: i64, title: &str, artist: &str, dur: f64, synced: bool) -> LrclibRecord {
        LrclibRecord {
            id,
            track_name: title.to_string(),
            artist_name: artist.to_string(),
            album_name: String::new(),
            duration: dur,
            instrumental: false,
            synced_lyrics: synced.then(|| format!("[00:01.00]{title}")),
            plain_lyrics: (!synced).then(|| title.to_string()),
        }
    }

    #[test]
    fn query_parse_and_encode() {
        assert_eq!(
            parse_query("周杰伦 - 七里香"),
            ("周杰伦".to_string(), "七里香".to_string())
        );
        assert_eq!(
            parse_query("周杰伦-七里香"),
            ("周杰伦".to_string(), "七里香".to_string())
        );
        assert_eq!(
            parse_query(" 只有歌名 "),
            (String::new(), "只有歌名".to_string())
        );
        assert_eq!(default_query("周杰伦", "七里香"), "周杰伦 - 七里香");
        assert_eq!(encode_component("周杰伦 a&b"), "%E5%91%A8%E6%9D%B0%E4%BC%A6%20a%26b");
    }

    #[test]
    fn rank_prefers_matching_artist_title_and_duration() {
        let records = vec![
            rec(1, "七里香", "其他歌手", 297.0, true),
            rec(2, "七里香", "周杰伦", 360.0, true),
            rec(3, "七里香", "周杰伦", 296.5, true),
            rec(4, "七里香 (伴奏)", "周杰伦", 297.0, false),
        ];
        let ranked = rank(records, "周杰伦", "七里香", 297.0);
        assert_eq!(ranked[0].id, 3);
        assert!(ranked[0].recommended);
        assert!(ranked[0].same_duration);
        assert!(ranked[0].synced);
        // 同歌手同歌名但时长差距过大，应排在时长匹配之后
        let pos_match = ranked.iter().position(|c| c.id == 3).unwrap();
        let pos_long = ranked.iter().position(|c| c.id == 2).unwrap();
        assert!(pos_match < pos_long);
    }

    #[test]
    fn proxy_settings_parse() {
        assert!(parse_proxy("").unwrap().is_none());
        assert!(parse_proxy("  ").unwrap().is_none());
        assert!(parse_proxy("http://127.0.0.1:10809").is_ok());
        assert!(parse_proxy("127.0.0.1:10809").is_ok());
        assert!(parse_proxy("http://127.0.0.1:10809").unwrap().is_some());
    }

    #[test]
    fn t2s_converts_traditional_keeps_timestamps() {
        let src = "[ti:七里香]\n[00:01.00]窗外的麻雀 在電線桿上多嘴\n[00:04.00]你說這一句 很有夏天的感覺";
        let out = convert_t2s(src);
        assert_eq!(
            out,
            "[ti:七里香]\n[00:01.00]窗外的麻雀 在电线杆上多嘴\n[00:04.00]你说这一句 很有夏天的感觉"
        );
    }

    #[test]
    fn save_converted_t2s_writes_simplified_lrc_file() {
        let dir = std::env::temp_dir().join(format!("dmusic_t2s_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let audio = dir.join("test_song.mp3");
        std::fs::write(&audio, b"fake audio").unwrap();
        let track = Track {
            id: 12345,
            source: SourceRef::Local(0),
            source_key: String::new(),
            path: audio.to_string_lossy().to_string(),
            file_name: "test_song.mp3".into(),
            dir_name: String::new(),
            title: "test".into(),
            artist: "artist".into(),
            album: String::new(),
            duration: 100.0,
            format: "mp3".into(),
            quality: String::new(),
            lyrics: crate::library::LyricsSource::None,
            has_cover: false,
            size: 10,
        };
        let raw = "[00:01.00]秋刀魚的滋味 貓跟你都想了解";
        let lrc_path = save_lyrics_file(&track, &convert_t2s(raw)).unwrap();
        assert_eq!(lrc_path, audio.with_extension("lrc"));
        let saved = std::fs::read_to_string(&lrc_path).unwrap();
        assert_eq!(saved, "[00:01.00]秋刀鱼的滋味 猫跟你都想了解");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rank_skips_records_without_lyrics() {
        let mut empty = rec(9, "七里香", "周杰伦", 297.0, false);
        empty.plain_lyrics = None;
        empty.synced_lyrics = None;
        let ranked = rank(vec![empty], "周杰伦", "七里香", 297.0);
        assert!(ranked.is_empty());
    }
}
