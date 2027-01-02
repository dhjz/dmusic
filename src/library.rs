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
    /// 手动添加（拖入）的外部单文件：不在任何配置的本地音源目录内，按绝对路径引用、不复制原文件。
    External,
}

/// 外部单文件曲目的 `source_key`（同时作为其歌单条目的 `source` 字段）。
pub const EXTERNAL_SOURCE_KEY: &str = "file:";

impl SourceRef {
    /// 是否本地磁盘文件：可直接读写标签 / 内嵌封面 / 同目录歌词，并直接交给播放器打开。
    pub fn is_local_file(self) -> bool {
        matches!(self, SourceRef::Local(_) | SourceRef::External)
    }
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

fn quality_label(ext: &str, bit_depth: Option<u8>, sample_rate: Option<u32>, bitrate_kbps: Option<u32>) -> String {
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
    // lofty 的 FileProperties::audio_bitrate / overall_bitrate 单位本身就是 kbps，直接显示，不能再除以 1000。
    if let Some(br) = bitrate_kbps
        && br > 0
    {
        return format!("{br}kbps");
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

/// 元数据解析规则版本。v2：修正 MP3 / AAC 等有损格式的音质显示（lofty 码率单位是 kbps，旧版误当 bps 除 1000 得到 0kbps）。
const META_CACHE_VERSION: u8 = 2;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct CachedMeta {
    pub mtime_ms: u64,
    pub size: u64,
    /// 元数据解析规则版本：低于 [`META_CACHE_VERSION`] 的缓存条目视为过期，重新解析后回写。
    #[serde(default)]
    pub qv: u8,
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
        if let Some(c) = crate::config::read_json_text(path)
            .and_then(|s| serde_json::from_str::<Self>(&s).ok())
        {
            return c;
        }
        // 兼容旧版未压缩 cache.json：读入后随下一次保存转成 .gz。
        if let Some(legacy) = crate::config::legacy_of_gz(path)
            && let Some(c) = crate::config::read_json_text(&legacy)
                .and_then(|s| serde_json::from_str::<Self>(&s).ok())
        {
            return c;
        }
        Self::default()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let s = serde_json::to_string(self).map_err(|e| e.to_string())?;
        crate::config::write_json_gz_atomic(path, &s)?;
        // 迁移完成：清掉旧的未压缩缓存（可重建，无需保留）。
        if let Some(legacy) = crate::config::legacy_of_gz(path)
            && legacy.is_file()
        {
            let _ = fs::remove_file(&legacy);
        }
        Ok(())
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
    let source_key = format!("local:{}", root.trim());
    parse_single_track(SourceRef::Local(root_idx), &source_key, path, cache)
}

/// 解析单个本地音频文件为曲目（扫描本地音源与手动添加外部单文件共用）。
/// `source` / `source_key` 决定曲目归属：音源目录内的用 `SourceRef::Local(i)` + `local:<根目录>`，
/// 拖入的外部单文件用 `SourceRef::External` + [`EXTERNAL_SOURCE_KEY`]。
pub fn parse_single_track(
    source: SourceRef,
    source_key: &str,
    path: &Path,
    cache: &mut MetaCache,
) -> Option<Track> {
    let meta_fs = fs::metadata(path).ok()?;
    if !meta_fs.is_file() {
        return None;
    }
    let size = meta_fs.len();
    let mtime_ms = meta_fs
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let path_str = path.to_string_lossy().to_string();

    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let dir_name = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();

    let cached = cache
        .entries
        .get(&path_str)
        .filter(|c| c.mtime_ms == mtime_ms && c.size == size && c.qv >= META_CACHE_VERSION)
        .cloned();

    let meta = match cached {
        Some(mut m) => {
            // 历史缓存里可能已存有脏标签（如 artist/title 均为 kuwo），读缓存时同样校验回退。
            sanitize_meta_names(&mut m, &stem, &dir_name);
            m
        }
        None => {
            let m = parse_audio_meta(path, mtime_ms, size);
            cache.entries.insert(path_str.clone(), m.clone());
            m
        }
    };

    let id = track_id(source_key, &path_str);

    let lyrics = if let Some(text) = find_lrc_text(path) {
        LyricsSource::Text(text)
    } else if let Some(text) = meta.embedded_lyrics.clone().filter(|s| !s.trim().is_empty()) {
        LyricsSource::Text(text)
    } else {
        LyricsSource::None
    };

    Some(Track {
        id,
        source,
        source_key: source_key.to_string(),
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
        qv: META_CACHE_VERSION,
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
    sanitize_meta_names(&mut m, &stem, &dir_name);
    m
}

/// 标签字段是否为明显无效的占位/来源名（例如酷我下载的文件把 title、artist 都写成 `kuwo`）。
fn is_bogus_tag_value(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_lowercase();
    const JUNK: &[&str] = &[
        "kuwo", "kugou", "kw", "qqmusic", "qq music", "netease", "music",
        "酷我", "酷我音乐", "酷狗", "酷狗音乐", "qq音乐", "网易云音乐", "百度音乐", "咪咕音乐",
        "未知", "未知歌手", "未知艺术家", "unknown", "unknown artist", "unknown title",
        "网络歌手", "网络歌曲", "歌手", "歌名", "artist", "title", "various artists", "va",
        "n/a", "null", "none", "untitled", "no title",
    ];
    if JUNK.contains(&lower.as_str()) {
        return true;
    }
    if lower.contains("http://") || lower.contains("https://") || lower.contains("www.") {
        return true;
    }
    // 整个字段只有标点/空白/符号（如 "---"、"..."）
    if !t.chars().any(|c| c.is_alphanumeric()) {
        return true;
    }
    false
}

/// 校验并修正标签里的标题/歌手/专辑：无效值回退到文件名解析（`歌手 - 歌名`）或留空。
fn sanitize_meta_names(m: &mut CachedMeta, stem: &str, dir: &str) {
    let (guess_artist, guess_title) = split_name(stem, dir);
    let mut title = m.title.trim().to_string();
    let mut artist = m.artist.trim().to_string();
    let mut title_bad = is_bogus_tag_value(&title);
    let mut artist_bad = is_bogus_tag_value(&artist);
    // 标题与歌手完全相同（典型：下载器把两个字段写成同一个来源名）视为脏数据
    if !title.is_empty() && title.eq_ignore_ascii_case(&artist) {
        title_bad = true;
        artist_bad = true;
    }
    if title_bad {
        title = guess_title;
    }
    if artist_bad {
        artist = guess_artist;
    }
    m.title = title;
    m.artist = artist;
    let album = m.album.trim().to_string();
    m.album = if is_bogus_tag_value(&album) {
        String::new()
    } else {
        album
    };
}

/// 把标题/歌手/专辑写回本地音频文件的原始标签（lofty 重写标签区，不改音频数据）。
/// 返回写回后重新解析的元数据；失败返回可直接展示给用户的错误文本。
pub fn write_tags(path: &Path, title: &str, artist: &str, album: &str) -> Result<CachedMeta, String> {
    let mut tf = read_tagged(path)
        .ok_or_else(|| "无法读取该音频文件（可能格式不受支持）".to_string())?;
    let primary = tf.file_type().primary_tag_type();
    if tf.tag(primary).is_none() {
        tf.insert_tag(lofty::tag::Tag::new(primary));
    }
    let tag = tf.tag_mut(primary).ok_or_else(|| "无法创建标签".to_string())?;
    tag.set_title(title.trim().to_string());
    tag.set_artist(artist.trim().to_string());
    tag.set_album(album.trim().to_string());
    tf.save_to_path(path, lofty::config::WriteOptions::default())
        .map_err(|e| format!("写入标签失败：{e}"))?;
    let meta_fs = fs::metadata(path).map_err(|e| format!("读取文件信息失败：{e}"))?;
    let mtime_ms = meta_fs
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Ok(parse_audio_meta(path, mtime_ms, meta_fs.len()))
}

/// 「详情」弹窗用的音频技术参数（由 lofty 现场读取本地文件头部得到）。
#[derive(Clone, Debug, Default)]
pub struct TechInfo {
    pub bit_depth: Option<u8>,
    pub sample_rate: Option<u32>,
    pub audio_bitrate: Option<u32>,
    pub overall_bitrate: Option<u32>,
    pub channels: Option<u8>,
    pub codec: String,
    pub duration: f64,
}

fn codec_label(ft: lofty::file::FileType) -> String {
    use lofty::file::FileType;
    match ft {
        FileType::Aac => "AAC (ADTS)",
        FileType::Aiff => "AIFF",
        FileType::Ape => "Monkey's Audio (APE)",
        FileType::Dff => "DSD (DFF)",
        FileType::Dsf => "DSD (DSF)",
        FileType::Flac => "FLAC",
        FileType::Mpeg => "MPEG Audio (MP3)",
        FileType::Mp4 => "MPEG-4 Audio (M4A)",
        FileType::Mpc => "Musepack",
        FileType::Opus => "Opus",
        FileType::Vorbis => "Ogg Vorbis",
        FileType::Speex => "Speex",
        FileType::Wav => "PCM (WAV)",
        FileType::WavPack => "WavPack",
        FileType::Custom(name) => name,
        _ => "未知",
    }
    .to_string()
}

/// 现场读取本地音频文件的技术参数（只读文件头，同步阻塞调用，应在打开详情弹窗时调用）。
pub fn read_tech_info(path: &Path) -> Result<TechInfo, String> {
    let probe = Probe::open(path).map_err(|e| format!("无法打开文件：{e}"))?;
    let probe = probe
        .guess_file_type()
        .map_err(|e| format!("无法识别音频格式：{e}"))?;
    let tf = probe.read().map_err(|e| format!("解析音频文件失败：{e}"))?;
    let p = tf.properties();
    Ok(TechInfo {
        bit_depth: p.bit_depth(),
        sample_rate: p.sample_rate(),
        audio_bitrate: p.audio_bitrate(),
        overall_bitrate: p.overall_bitrate(),
        channels: p.channels(),
        codec: codec_label(tf.file_type()),
        duration: p.duration().as_secs_f64(),
    })
}

// ---------------------------------------------------------------------------
// 封面

/// 读取内嵌封面并解码为位图（本地歌曲）。只应在后台线程调用。
pub fn load_cover(track: &Track) -> Option<Bitmap> {
    if !track.has_cover || !track.source.is_local_file() {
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
    fn sanitize_bogus_tags_falls_back_to_filename() {
        let mut m = CachedMeta {
            title: "kuwo".into(),
            artist: "kuwo".into(),
            album: "kuwo".into(),
            ..Default::default()
        };
        sanitize_meta_names(&mut m, "周杰伦 - 七里香", "周杰伦");
        assert_eq!(m.title, "七里香");
        assert_eq!(m.artist, "周杰伦");
        assert_eq!(m.album, "");

        let mut ok = CachedMeta {
            title: "七里香".into(),
            artist: "周杰伦".into(),
            album: "七里香".into(),
            ..Default::default()
        };
        sanitize_meta_names(&mut ok, "track01", "unknown dir");
        assert_eq!(ok.title, "七里香");
        assert_eq!(ok.artist, "周杰伦");
        assert_eq!(ok.album, "七里香");
    }

    #[test]
    fn decode_gbk() {
        let (bytes, _, _) = encoding_rs::GB18030.encode("周杰伦");
        assert_eq!(decode_text(&bytes), "周杰伦");
    }

    #[test]
    fn quality_label_kbps_and_lossless() {
        // lofty 的码率字段单位就是 kbps，不能再除以 1000
        assert_eq!(quality_label("mp3", None, Some(44100), Some(263)), "263kbps");
        assert_eq!(quality_label("mp3", None, Some(44100), Some(320)), "320kbps");
        assert_eq!(quality_label("m4a", None, Some(44100), Some(128)), "128kbps");
        // MP3 码率为 0 时回退位深/采样率，不显示 0kbps
        assert_eq!(quality_label("mp3", Some(16), Some(44100), Some(0)), "16bit/44.1kHz");
        // 无损格式优先显示位深 / 采样率
        assert_eq!(quality_label("flac", Some(24), Some(96000), Some(900)), "24bit/96kHz");
        assert_eq!(quality_label("flac", Some(16), Some(44100), Some(1000)), "16bit/44.1kHz");
        assert_eq!(quality_label("mp3", None, None, None), "");
    }
}
