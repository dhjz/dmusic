//! 曲库：本地文件夹扫描、标签解析、元数据缓存、嵌入式封面解码。

use crate::config::{PlaylistEntry, WebdavConfig};
use crate::lyrics::Lyrics;
use crate::webdav;
use cpui::Bitmap;
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::ItemKey;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::UNIX_EPOCH;

pub const AUDIO_EXTS: &[&str] = &["flac", "mp3", "wav", "m4a", "aac", "wma", "ogg"];
const BATCH: usize = 32;
const MAX_DEPTH: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceRef {
    Local(usize),
    WebDav(usize),
}

#[derive(Clone, Debug)]
pub enum LyricsSource {
    None,
    Text(String),
    Remote { url: String, auth: Option<String> },
}

#[derive(Clone, Debug)]
pub struct Track {
    pub id: u64,
    pub source: SourceRef,
    /// 持久化定位用：`local:<根目录>` 或 `webdav:<库地址>`。
    pub source_key: String,
    /// 本地绝对路径，或 WebDAV 文件完整 URL。
    pub path: String,
    pub file_name: String,
    pub dir_name: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
    pub format: String,
    pub quality: String,
    pub lyrics: LyricsSource,
    pub has_cover: bool,
    pub size: u64,
}

impl Track {
    pub fn playlist_entry(&self) -> PlaylistEntry {
        PlaylistEntry {
            source: self.source_key.clone(),
            path: self.path.clone(),
        }
    }

    pub fn subtitle(&self) -> String {
        let mut s = String::new();
        if !self.artist.is_empty() {
            s.push_str(&self.artist);
        }
        if !self.album.is_empty() {
            if !s.is_empty() {
                s.push_str(" · ");
            }
            s.push_str(&self.album);
        }
        if s.is_empty() {
            s.push_str(&self.dir_name);
        }
        s
    }
}

pub enum ScanMsg {
    Batch {
        generation: u64,
        tracks: Vec<Track>,
    },
    Progress {
        generation: u64,
        done: usize,
        total: usize,
        label: String,
    },
    Note {
        generation: u64,
        msg: String,
    },
    Done {
        generation: u64,
    },
}

pub fn fnv1a64(s: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

pub fn track_id(source_key: &str, path: &str) -> u64 {
    fnv1a64(&format!("{source_key}\n{path}"))
}

pub fn is_audio_ext(ext: &str) -> bool {
    AUDIO_EXTS.iter().any(|e| e.eq_ignore_ascii_case(ext))
}

pub fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub fn format_label(ext: &str) -> String {
    let e = ext.to_ascii_lowercase();
    match e.as_str() {
        "flac" => "FLAC".into(),
        "mp3" => "MP3".into(),
        "wav" => "WAV".into(),
        "m4a" => "M4A".into(),
        "aac" => "AAC".into(),
        "ogg" => "OGG".into(),
        "wma" => "WMA".into(),
        _ => e.to_ascii_uppercase(),
    }
}

fn quality_label(ext: &str, bit_depth: Option<u8>, sample_rate: Option<u32>, bitrate: Option<u32>) -> String {
    if matches!(ext, "flac" | "wav" | "ape")
        && let (Some(bd), Some(sr)) = (bit_depth, sample_rate)
        && bd > 0
        && sr > 0
    {
        let sr_txt = if sr % 1000 == 0 {
            format!("{}kHz", sr / 1000)
        } else {
            format!("{:.1}kHz", sr as f64 / 1000.0)
        };
        return format!("{bd}bit/{sr_txt}");
    }
    if let Some(br) = bitrate
        && br > 0
    {
        return format!("{}kbps", ((br as f64) / 1000.0).round() as u32);
    }
    if let (Some(bd), Some(sr)) = (bit_depth, sample_rate)
        && bd > 0
        && sr > 0
    {
        let sr_txt = if sr % 1000 == 0 {
            format!("{}kHz", sr / 1000)
        } else {
            format!("{:.1}kHz", sr as f64 / 1000.0)
        };
        return format!("{bd}bit/{sr_txt}");
    }
    String::new()
}

/// 把 `歌手-歌名` / `歌手 - 歌名` / `歌名 - 歌手` 拆开，并结合目录名判断哪边是歌手。
pub fn split_name(stem: &str, dir: &str) -> (String, String) {
    let stem = stem.trim();
    let dir = dir.trim();
    let Some((a, b)) = split_pair(stem) else {
        return (dir.to_string(), stem.to_string());
    };
    if dir.is_empty() {
        return (a, b);
    }
    let dir_l = dir.to_lowercase();
    let (a_l, b_l) = (a.to_lowercase(), b.to_lowercase());
    let a_hit = dir_l.contains(&a_l) || a_l.contains(&dir_l);
    let b_hit = dir_l.contains(&b_l) || b_l.contains(&dir_l);
    if a_hit && !b_hit {
        (a, b)
    } else if b_hit && !a_hit {
        (b, a)
    } else {
        (a, b)
    }
}

fn split_pair(s: &str) -> Option<(String, String)> {
    if let Some((l, r)) = s.split_once(" - ") {
        let (l, r) = (l.trim(), r.trim());
        if !l.is_empty() && !r.is_empty() {
            return Some((l.to_string(), r.to_string()));
        }
    }
    if let Some((l, r)) = s.split_once('-') {
        let (l, r) = (l.trim(), r.trim());
        if !l.is_empty() && !r.is_empty() {
            return Some((l.to_string(), r.to_string()));
        }
    }
    None
}

/// 逐字节解码文本：支持 UTF-8(含 BOM)、UTF-16 LE/BE(含 BOM)，非法 UTF-8 回退 GB18030。
pub fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(&bytes[3..]).into_owned();
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let u16s: Vec<u16> = bytes[2..]
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16_lossy(&u16s);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => {
            let (cow, _, _) = encoding_rs::GB18030.decode(bytes);
            cow.into_owned()
        }
    }
}

// ---------------------------------------------------------------------------
// 元数据缓存

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CachedMeta {
    pub mtime_ms: u64,
    pub size: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
    pub format: String,
    pub quality: String,
    pub has_cover: bool,
    #[serde(default)]
    pub embedded_lyrics: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct MetaCache {
    #[serde(default)]
    pub entries: HashMap<String, CachedMeta>,
}

impl MetaCache {
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        let s = serde_json::to_string(self).map_err(|e| e.to_string())?;
        fs::write(path, s).map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------------------
// 扫描

pub fn spawn_scan(
    generation: u64,
    roots: Vec<String>,
    webdav_libs: Vec<WebdavConfig>,
    mut cache: MetaCache,
    tx: Sender<ScanMsg>,
) {
    std::thread::spawn(move || {
        // 1. 本地文件夹
        let mut files: Vec<(usize, PathBuf)> = Vec::new();
        for (ri, root) in roots.iter().enumerate() {
            let root = crate::config::normalize_local_path(root);
            if root.is_empty() {
                continue;
            }
            let p = Path::new(&root);
            if !p.is_dir() {
                let _ = tx.send(ScanMsg::Note {
                    generation,
                    msg: format!("本地文件夹不存在：{root}"),
                });
                continue;
            }
            let mut found = Vec::new();
            walk_audio(p, 0, &mut found);
            found.sort();
            for f in found {
                files.push((ri, f));
            }
        }
        let total = files.len();
        let _ = tx.send(ScanMsg::Progress {
            generation,
            done: 0,
            total,
            label: "本地".into(),
        });
        let mut batch: Vec<Track> = Vec::with_capacity(BATCH);
        for (i, (ri, path)) in files.iter().enumerate() {
            if let Some(track) = scan_local_file(*ri, &roots[*ri], path, &mut cache) {
                batch.push(track);
            }
            if batch.len() >= BATCH {
                let _ = tx.send(ScanMsg::Batch {
                    generation,
                    tracks: std::mem::take(&mut batch),
                });
            }
            if i % 12 == 0 || i + 1 == total {
                let _ = tx.send(ScanMsg::Progress {
                    generation,
                    done: i + 1,
                    total,
                    label: "本地".into(),
                });
            }
        }
        if !batch.is_empty() {
            let _ = tx.send(ScanMsg::Batch {
                generation,
                tracks: batch,
            });
        }

        // 2. WebDAV 库
        for (wi, lib) in webdav_libs.iter().enumerate() {
            if lib.url.trim().is_empty() {
                continue;
            }
            let label = format!("WebDAV · {}", lib.label());
            let _ = tx.send(ScanMsg::Progress {
                generation,
                done: 0,
                total: 0,
                label: label.clone(),
            });
            match webdav::list_library(wi, lib, generation, &tx) {
                Ok(n) => {
                    let _ = tx.send(ScanMsg::Progress {
                        generation,
                        done: n,
                        total: n,
                        label: label.clone(),
                    });
                }
                Err(e) => {
                    let _ = tx.send(ScanMsg::Note {
                        generation,
                        msg: format!("{label}：{e}"),
                    });
                }
            }
        }

        // 3. 保存缓存
        let _ = cache.save(&crate::config::cache_path());
        let _ = tx.send(ScanMsg::Done { generation });
    });
}

fn walk_audio(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk_audio(&p, depth + 1, out);
        } else if is_audio_ext(&ext_lower(&p)) {
            out.push(p);
        }
    }
}

fn scan_local_file(root_idx: usize, root: &str, path: &Path, cache: &mut MetaCache) -> Option<Track> {
    let meta_fs = fs::metadata(path).ok()?;
    let size = meta_fs.len();
    let mtime_ms = meta_fs
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let path_str = path.to_string_lossy().to_string();

    let cached = cache
        .entries
        .get(&path_str)
        .filter(|c| c.mtime_ms == mtime_ms && c.size == size)
        .cloned();

    let meta = match cached {
        Some(m) => m,
        None => {
            let m = parse_audio_meta(path, mtime_ms, size);
            cache.entries.insert(path_str.clone(), m.clone());
            m
        }
    };

    let source_key = format!("local:{}", root.trim());
    let id = track_id(&source_key, &path_str);
    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let dir_name = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let lyrics = if let Some(text) = find_lrc_text(path) {
        LyricsSource::Text(text)
    } else if let Some(text) = meta.embedded_lyrics.clone().filter(|s| !s.trim().is_empty()) {
        LyricsSource::Text(text)
    } else {
        LyricsSource::None
    };

    Some(Track {
        id,
        source: SourceRef::Local(root_idx),
        source_key,
        path: path_str,
        file_name,
        dir_name,
        title: meta.title,
        artist: meta.artist,
        album: meta.album,
        duration: meta.duration,
        format: meta.format,
        quality: meta.quality,
        lyrics,
        has_cover: meta.has_cover,
        size,
    })
}

fn find_lrc_text(audio: &Path) -> Option<String> {
    let stem = audio.file_stem()?.to_string_lossy().to_string();
    let dir = audio.parent()?;
    let mut candidates: Vec<String> = vec![stem.clone()];
    if let Some(stripped) = strip_bracket_suffix(&stem)
        && stripped != stem
    {
        candidates.push(stripped);
    }
    for c in candidates {
        if c.trim().is_empty() {
            continue;
        }
        let p = dir.join(format!("{c}.lrc"));
        if p.is_file() {
            if let Ok(bytes) = fs::read(&p) {
                return Some(decode_text(&bytes));
            }
        }
    }
    None
}

/// 去掉末尾的 ` (...)` / `（...）` 后缀。
fn strip_bracket_suffix(s: &str) -> Option<String> {
    let s = s.trim_end();
    if s.ends_with(')') || s.ends_with('）') {
        let open = s.rfind('(').or_else(|| s.rfind('（'))?;
        let head = s[..open].trim();
        if !head.is_empty() {
            return Some(head.to_string());
        }
    }
    None
}

fn read_tagged(path: &Path) -> Option<lofty::file::TaggedFile> {
    let probe = Probe::open(path).ok()?;
    let probe = probe.guess_file_type().ok()?;
    probe.read().ok()
}

fn parse_audio_meta(path: &Path, mtime_ms: u64, size: u64) -> CachedMeta {
    let mut m = CachedMeta {
        mtime_ms,
        size,
        ..Default::default()
    };
    let ext = ext_lower(path);
    m.format = format_label(&ext);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let dir_name = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let mut title = String::new();
    let mut artist = String::new();
    let mut album = String::new();

    if let Some(tf) = read_tagged(path) {
        let props = tf.properties();
        m.duration = props.duration().as_secs_f64();
        m.quality = quality_label(
            &ext,
            props.bit_depth(),
            props.sample_rate(),
            props.audio_bitrate().or_else(|| props.overall_bitrate()),
        );
        if let Some(tag) = tf.primary_tag().or_else(|| tf.first_tag()) {
            title = tag.title().map(|c| c.into_owned()).unwrap_or_default();
            artist = tag.artist().map(|c| c.into_owned()).unwrap_or_default();
            album = tag.album().map(|c| c.into_owned()).unwrap_or_default();
            m.has_cover = !tag.pictures().is_empty();
            m.embedded_lyrics = tag
                .get_string(ItemKey::Lyrics)
                .or_else(|| tag.get_string(ItemKey::UnsyncLyrics))
                .map(|s| s.to_string());
        }
    } else {
        m.quality = quality_label(&ext, None, None, None);
    }

    let (guess_artist, guess_title) = split_name(&stem, &dir_name);
    m.title = if title.trim().is_empty() {
        guess_title
    } else {
        title.trim().to_string()
    };
    m.artist = if artist.trim().is_empty() {
        guess_artist
    } else {
        artist.trim().to_string()
    };
    m.album = album.trim().to_string();
    m
}

// ---------------------------------------------------------------------------
// 封面

/// 读取内嵌封面并解码为位图（本地歌曲）。只应在后台线程调用。
pub fn load_cover(track: &Track) -> Option<Bitmap> {
    if !track.has_cover || !matches!(track.source, SourceRef::Local(_)) {
        return None;
    }
    let tf = read_tagged(Path::new(&track.path))?;
    let tag = tf.primary_tag().or_else(|| tf.first_tag())?;
    let pics = tag.pictures();
    if pics.is_empty() {
        return None;
    }
    let pic = pics
        .iter()
        .find(|p| p.pic_type() == lofty::picture::PictureType::CoverFront)
        .or_else(|| pics.first())?;
    let data = pic.data();
    let bmp = if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        Bitmap::from_png(data)
    } else if data.starts_with(&[0xFF, 0xD8]) {
        Bitmap::from_jpeg(data)
    } else {
        Bitmap::from_png(data).or_else(|_| Bitmap::from_jpeg(data))
    };
    bmp.ok()
}

/// 后台解析歌词文本为结构，供 UI 线程直接使用。
pub fn parse_lyrics(raw: &str) -> Lyrics {
    crate::lyrics::parse(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_name_uses_dir() {
        let (a, t) = split_name("周杰伦-七里香", "周杰伦");
        assert_eq!(a, "周杰伦");
        assert_eq!(t, "七里香");
        let (a, t) = split_name("Amani - BEYOND", "BEYOND");
        assert_eq!(a, "BEYOND");
        assert_eq!(t, "Amani");
        let (a, t) = split_name("宋冬野 - 安和桥", "民谣");
        assert_eq!(a, "宋冬野");
        assert_eq!(t, "安和桥");
    }

    #[test]
    fn strip_suffix() {
        assert_eq!(strip_bracket_suffix("夜的第七章 (Demo)").as_deref(), Some("夜的第七章"));
        assert_eq!(strip_bracket_suffix("七里香").as_deref(), None);
    }

    #[test]
    fn decode_gbk() {
        let (bytes, _, _) = encoding_rs::GB18030.encode("周杰伦");
        assert_eq!(decode_text(&bytes), "周杰伦");
    }
}
