//! 本地文件夹歌词批量匹配（仅 lrclib.net）。
//!
//! 移植自 lyrics-rust 的「本地搜索 / 批量匹配」页，按单平台简化：
//! - 目录扫描（标签优先、文件名兜底），同名 `.lrc` 才视为已有歌词；
//! - 搜索词支持「歌曲」/「歌手 - 歌曲」/「原始文件名」，歌手自动去掉数字序号前缀；
//!   命中「歌名归一化相等 + 歌手不冲突 + 时长在容差内」
//!   即精确匹配并自动写同目录同名 `.lrc`，其余进待确认台人工挑选；
//! - 统一限流（随机间隔、每 N 次长歇、连续失败冷却、任务预算），支持暂停 / 继续 / 取消；
//! - 编码、已有歌词策略、断点续跑与配置全部落盘到 `data/config.json`。
//!
//! 本文件承载批量匹配的全部逻辑与弹窗绘制，`app.rs` 只负责投递事件与保存配置。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(not(windows))]
use cpui::FileDialog;
use cpui::{TableColumn, Ui, Waker};
use serde::{Deserialize, Serialize};

use crate::config::AppConfig;
use crate::lrclib::{self, LrclibRecord};
use crate::theme::Tokens;

pub const DIALOG: &str = "batch_match";
#[cfg(not(windows))]
const PICK_DIR: &str = "batch_pick_dir";

/// 支持的音频扩展名（含 lyrics-rust 的 12 种）。
pub const AUDIO_EXTS: [&str; 12] = [
    "mp3", "flac", "m4a", "ogg", "wav", "wma", "ape", "dsf", "dff", "aac", "opus", "mp4",
];

// ---------------------------------------------------------------------------
// 设置项枚举与默认值
// ---------------------------------------------------------------------------

/// 批量匹配时的搜索词形式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeywordMode {
    /// 只搜歌名
    Song,
    /// 搜 `歌手 - 歌曲`（默认）
    #[default]
    SingerSong,
    /// 直接按原始文件名（不含扩展名）搜索
    OriginalFile,
}

impl KeywordMode {
    pub const ALL: [KeywordMode; 3] = [
        KeywordMode::Song,
        KeywordMode::SingerSong,
        KeywordMode::OriginalFile,
    ];

    pub fn label(self) -> &'static str {
        match self {
            KeywordMode::Song => "歌曲",
            KeywordMode::SingerSong => "歌手 - 歌曲",
            KeywordMode::OriginalFile => "原始文件名",
        }
    }

    pub fn keyword(self, name: &str, singer: &str, stem: &str) -> String {
        let name = name.trim();
        let singer = singer.trim();
        match self {
            KeywordMode::OriginalFile => stem.trim().to_string(),
            KeywordMode::SingerSong if !singer.is_empty() => format!("{singer} - {name}"),
            _ => name.to_string(),
        }
    }
}

/// 已有同名歌词时的处理方式。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Existing {
    #[default]
    Skip,
    Overwrite,
    Backup,
}

impl Existing {
    pub const ALL: [Existing; 3] = [Existing::Skip, Existing::Overwrite, Existing::Backup];

    pub fn label(self) -> &'static str {
        match self {
            Existing::Skip => "跳过",
            Existing::Overwrite => "覆盖",
            Existing::Backup => "备份后覆盖",
        }
    }
}

/// 写出的 `.lrc` 文本编码。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextEncoding {
    #[default]
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf32Le,
}

impl TextEncoding {
    pub const ALL: [TextEncoding; 4] = [
        TextEncoding::Utf8,
        TextEncoding::Utf8Bom,
        TextEncoding::Utf16Le,
        TextEncoding::Utf32Le,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TextEncoding::Utf8 => "UTF-8",
            TextEncoding::Utf8Bom => "UTF-8 BOM",
            TextEncoding::Utf16Le => "UTF-16 LE",
            TextEncoding::Utf32Le => "UTF-32 LE",
        }
    }
}

/// 把文本按指定编码转成字节（含 BOM）。
pub fn encode(text: &str, encoding: TextEncoding) -> Vec<u8> {
    match encoding {
        TextEncoding::Utf8 => text.as_bytes().to_vec(),
        TextEncoding::Utf8Bom => {
            let mut out = vec![0xEF, 0xBB, 0xBF];
            out.extend_from_slice(text.as_bytes());
            out
        }
        TextEncoding::Utf16Le => {
            let mut out = vec![0xFF, 0xFE];
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
            out
        }
        TextEncoding::Utf32Le => {
            let mut out = vec![0xFF, 0xFE, 0x00, 0x00];
            for ch in text.chars() {
                out.extend_from_slice(&(ch as u32).to_le_bytes());
            }
            out
        }
    }
}

/// 限流参数（默认间隔 1000–2000ms）。
#[derive(Clone, Copy, Debug)]
pub struct RateConfig {
    pub min_ms: u64,
    pub max_ms: u64,
    pub rest_every: usize,
    pub rest_ms: u64,
    pub budget_secs: u64,
    pub fail_limit: usize,
    pub cooldown_secs: u64,
}

impl Default for RateConfig {
    fn default() -> Self {
        Self {
            min_ms: 1000,
            max_ms: 2000,
            rest_every: 20,
            rest_ms: 3000,
            budget_secs: 600,
            fail_limit: 5,
            cooldown_secs: 60,
        }
    }
}

/// 一次匹配任务的完整参数。
#[derive(Clone, Debug)]
pub struct Options {
    pub keyword_mode: KeywordMode,
    pub tolerance_ms: i64,
    pub rate: RateConfig,
    pub existing: Existing,
    pub top_n: usize,
    pub encoding: TextEncoding,
    pub proxy: String,
    pub t2s: bool,
}

impl Options {
    pub fn from_config(cfg: &AppConfig) -> Self {
        Self {
            keyword_mode: cfg.batch_keyword_mode,
            tolerance_ms: cfg.batch_tolerance_ms,
            rate: RateConfig {
                min_ms: cfg.batch_min_interval_ms,
                max_ms: cfg.batch_max_interval_ms,
                rest_every: cfg.batch_rest_every,
                rest_ms: cfg.batch_rest_ms,
                budget_secs: cfg.batch_budget_secs,
                fail_limit: cfg.batch_fail_limit,
                cooldown_secs: cfg.batch_cooldown_secs,
            },
            existing: cfg.batch_existing,
            top_n: cfg.batch_top_n.max(1),
            encoding: cfg.batch_encoding,
            proxy: cfg.lyric_search_proxy.clone(),
            t2s: cfg.lyric_t2s,
        }
    }
}

// ---------------------------------------------------------------------------
// 扫描与数据模型
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalFile {
    pub path: PathBuf,
    /// 原始文件名（不含扩展名），用于「原始文件名」搜索模式。
    pub stem: String,
    pub name: String,
    pub singer: String,
    pub album: String,
    /// 时长（毫秒），0 = 未知
    pub duration_ms: i64,
    pub has_lyric: bool,
}

/// 打分后的候选歌词（搜索响应自带歌词，无需二次请求）。
#[derive(Clone, Debug)]
pub struct Candidate {
    pub record: LrclibRecord,
    pub lyrics: String,
    pub synced: bool,
    pub score: i32,
    pub diff_ms: Option<i64>,
    pub exact: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Match {
    pub message: String,
    pub pending: bool,
    pub candidates: Vec<Candidate>,
    pub saved_path: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
    pub current: String,
    pub message: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    Cancel,
    Budget,
}

#[derive(Clone, Debug, Default)]
pub struct MatchBatch {
    pub results: Vec<(usize, Match)>,
    pub stopped: Option<StopReason>,
}

#[derive(Debug, Default)]
pub struct Control {
    pub stop: AtomicBool,
    pub paused: AtomicBool,
}

impl Control {
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }
}

/// 找音频旁边同名的 `.lrc`（只认同名，大小写不敏感）。
pub fn find_lyric_beside(audio: &Path) -> Option<PathBuf> {
    let exact = audio.with_extension("lrc");
    if exact.is_file() {
        return Some(exact);
    }
    let stem = audio.file_stem()?.to_string_lossy().to_lowercase();
    let dir = audio.parent()?;
    for entry in fs::read_dir(dir).ok()?.flatten() {
        let p = entry.path();
        let stem_ok = p
            .file_stem()
            .is_some_and(|s| s.to_string_lossy().to_lowercase() == stem);
        let ext_ok = p
            .extension()
            .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("lrc"));
        if stem_ok && ext_ok {
            return Some(p);
        }
    }
    None
}

/// 扫描目录中的音频文件（递归时忽略 `.` 开头的隐藏目录），按路径排序。
pub fn scan_dir(dir: &Path, recursive: bool) -> Result<Vec<LocalFile>, String> {
    if !dir.is_dir() {
        return Err(format!("目录不存在：{}", dir.display()));
    }
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                let hidden = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'));
                if recursive && !hidden {
                    stack.push(path);
                }
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            if !AUDIO_EXTS.contains(&ext.as_str()) {
                continue;
            }
            out.push(read_local_file(&path));
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// 单个本地文件：标签优先，读不到时按文件名 `歌手 - 歌名` 拆分。
pub fn read_local_file(path: &Path) -> LocalFile {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_string();
    let (file_name, file_singer) = split_stem(&stem);
    let mut file = LocalFile {
        path: path.to_path_buf(),
        stem: stem.clone(),
        name: file_name,
        singer: clean_artist(&file_singer),
        album: String::new(),
        duration_ms: 0,
        has_lyric: find_lyric_beside(path).is_some(),
    };
    if let Some(tags) = read_tags(path) {
        if let Some(title) = tags.title.filter(|t| !t.trim().is_empty()) {
            file.name = title.trim().to_string();
        }
        if let Some(artist) = tags.artist.filter(|t| !t.trim().is_empty()) {
            file.singer = clean_artist(&artist);
        }
        if let Some(album) = tags.album.filter(|t| !t.trim().is_empty()) {
            file.album = album.trim().to_string();
        }
        file.duration_ms = tags.duration_ms;
    }
    file
}

struct Tags {
    title: Option<String>,
    artist: Option<String>,
    album: Option<String>,
    duration_ms: i64,
}

fn read_tags(path: &Path) -> Option<Tags> {
    use lofty::prelude::{Accessor, AudioFile, TaggedFileExt};
    let tagged = lofty::read_from_path(path).ok()?;
    let duration_ms = tagged.properties().duration().as_millis() as i64;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag());
    let (title, artist, album) = match tag {
        Some(t) => (
            t.title().map(|s| s.to_string()),
            t.artist().map(|s| s.to_string()),
            t.album().map(|s| s.to_string()),
        ),
        None => (None, None, None),
    };
    Some(Tags {
        title,
        artist,
        album,
        duration_ms,
    })
}

/// `歌手 - 歌名` / `歌名 - 歌手`（按分隔符切成两段）。
pub fn split_stem(stem: &str) -> (String, String) {
    for sep in [" - ", "-", " – ", "_"] {
        if let Some((a, b)) = stem.split_once(sep) {
            let (a, b) = (a.trim(), b.trim());
            if a.is_empty() || b.is_empty() {
                continue;
            }
            return (b.to_string(), a.to_string());
        }
    }
    (stem.trim().to_string(), String::new())
}

/// 去掉歌手字段前的数字序号前缀，如 `003.张韶涵` -> `张韶涵`。
pub fn clean_artist(s: &str) -> String {
    let mut cur = s.trim();
    for _ in 0..3 {
        let bytes = cur.as_bytes();
        let mut i = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == 0 || i > 4 {
            break;
        }
        let after = &cur[i..];
        if !matches!(
            after.chars().next(),
            Some('.' | '、' | ')' | ']' | '-' | ' ' | '\u{3000}')
        ) {
            break;
        }
        let next = after.trim_start_matches(|c: char| {
            matches!(c, '.' | '、' | ')' | ']' | '-' | ' ' | '\u{3000}')
        });
        if next.trim().is_empty() {
            break;
        }
        cur = next.trim();
    }
    cur.to_string()
}

// ---------------------------------------------------------------------------
// 归一化、打分与搜索
// ---------------------------------------------------------------------------

/// 繁转简、去括号内容、去标点、转小写。
pub fn normalize(text: &str) -> String {
    let simplified = hanconv::t2s(text);
    let mut out = String::new();
    let mut depth = 0i32;
    for ch in simplified.chars() {
        match ch {
            '(' | '（' | '[' | '【' | '「' | '《' => depth += 1,
            ')' | '）' | ']' | '】' | '」' | '》' => depth = (depth - 1).max(0),
            _ if depth > 0 => {}
            _ if ch.is_alphanumeric() => out.extend(ch.to_lowercase()),
            _ => {}
        }
    }
    out
}

/// lyrics-rust 精确命中规则：歌名归一化相等 + 歌手不冲突 + 时长在容差内。
/// 歌名对不上或时长超差直接否决；不含歌词的记录也否决。
pub fn evaluate(
    name: &str,
    singer: &str,
    duration_ms: i64,
    rec: &LrclibRecord,
    tolerance_ms: i64,
) -> Option<Candidate> {
    let want = normalize(name);
    let got = normalize(&rec.track_name);
    let name_exact = !want.is_empty() && want == got;
    let mut score = 0i32;
    if name_exact {
        score += 60;
    } else if !want.is_empty() && !got.is_empty() && (got.contains(&want) || want.contains(&got)) {
        score += 30;
    } else {
        return None;
    }

    let want_singer = normalize(singer);
    let mut singer_ok = true;
    if !want_singer.is_empty() {
        let got_singer = normalize(&rec.artist_name);
        if got_singer == want_singer {
            score += 40;
        } else if !got_singer.is_empty()
            && (got_singer.contains(&want_singer) || want_singer.contains(&got_singer))
        {
            score += 20;
        } else {
            score -= 30;
            singer_ok = false;
        }
    }

    let mut diff_ms = None;
    let mut duration_ok = false;
    if duration_ms > 0 && rec.duration > 0.0 {
        let rec_ms = (rec.duration * 1000.0).round() as i64;
        let diff = (duration_ms - rec_ms).abs();
        if diff > tolerance_ms {
            return None;
        }
        diff_ms = Some(diff);
        duration_ok = true;
        score += 30;
        if diff <= 500 {
            score += 10;
        }
    }

    let (lyrics, synced) = match (
        rec.synced_lyrics
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        rec.plain_lyrics
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
    ) {
        (Some(s), _) => (s.to_string(), true),
        (None, Some(p)) => (p.to_string(), false),
        (None, None) => return None,
    };

    Some(Candidate {
        record: rec.clone(),
        lyrics,
        synced,
        score,
        diff_ms,
        exact: name_exact && singer_ok && duration_ok,
    })
}

/// 给一批记录打分排序，去重后截取前 `limit` 条。
pub fn rank(
    name: &str,
    singer: &str,
    duration_ms: i64,
    records: &[LrclibRecord],
    tolerance_ms: i64,
    limit: usize,
) -> Vec<Candidate> {
    let mut list: Vec<Candidate> = records
        .iter()
        .filter_map(|r| evaluate(name, singer, duration_ms, r, tolerance_ms))
        .collect();
    list.sort_by(|a, b| {
        b.exact
            .cmp(&a.exact)
            .then(b.score.cmp(&a.score))
            .then(a.diff_ms.unwrap_or(i64::MAX).cmp(&b.diff_ms.unwrap_or(i64::MAX)))
            .then(b.synced.cmp(&a.synced))
    });
    list.dedup_by(|a, b| {
        a.record.track_name == b.record.track_name
            && a.record.artist_name == b.record.artist_name
            && a.record.duration == b.record.duration
    });
    list.truncate(limit.max(1));
    list
}

/// 按关键词搜 lrclib.net：含「歌手 - 歌曲」时先用精确参数查，空了再退回 `?q=`。
fn search_records(keyword: &str, proxy: &str) -> Result<Vec<LrclibRecord>, String> {
    let kw = keyword.trim();
    if kw.is_empty() {
        return Ok(Vec::new());
    }
    let mut urls = Vec::new();
    if let Some((artist, track)) = kw.split_once(" - ") {
        let (artist, track) = (artist.trim(), track.trim());
        if !artist.is_empty() && !track.is_empty() {
            urls.push(format!(
                "{}?track_name={}&artist_name={}",
                lrclib::API_SEARCH,
                lrclib::encode_component(track),
                lrclib::encode_component(artist)
            ));
        }
    }
    urls.push(format!(
        "{}?q={}",
        lrclib::API_SEARCH,
        lrclib::encode_component(kw)
    ));

    let mut last_err = String::new();
    for url in urls {
        match lrclib::fetch_records(&url, proxy) {
            Ok(records) => {
                let mut out: Vec<LrclibRecord> = Vec::new();
                for r in records {
                    if r.duration <= 0.0 || r.track_name.trim().is_empty() {
                        continue;
                    }
                    let has_synced = r
                        .synced_lyrics
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some();
                    let has_plain = r
                        .plain_lyrics
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .is_some();
                    if !has_synced && !has_plain {
                        continue;
                    }
                    let dup = out.iter().any(|x| {
                        x.track_name == r.track_name
                            && x.artist_name == r.artist_name
                            && x.duration == r.duration
                    });
                    if !dup {
                        out.push(r);
                    }
                }
                if !out.is_empty() {
                    out.truncate(40);
                    return Ok(out);
                }
            }
            Err(e) => last_err = e,
        }
    }
    if last_err.is_empty() {
        Ok(Vec::new())
    } else {
        Err(last_err)
    }
}

// ---------------------------------------------------------------------------
// 单平台限流器
// ---------------------------------------------------------------------------

pub struct RateLimiter {
    cfg: RateConfig,
    start: Instant,
    last: Option<Instant>,
    sent: usize,
    fails: usize,
    cooling_until: Option<Instant>,
    seed: u64,
}

impl RateLimiter {
    pub fn new(cfg: RateConfig) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E3779B97F4A7C15);
        Self {
            cfg,
            start: Instant::now(),
            last: None,
            sent: 0,
            fails: 0,
            cooling_until: None,
            seed: nanos | 1,
        }
    }

    fn rand(&mut self) -> u64 {
        let mut x = self.seed;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.seed = x;
        x.wrapping_mul(0x2545F4914F6CDD1D)
    }

    /// 本次请求前还要等多久（毫秒）。
    pub fn delay_ms(&mut self) -> u64 {
        let now = Instant::now();
        let cooling = self
            .cooling_until
            .filter(|until| *until > now)
            .map(|until| until.duration_since(now).as_millis() as u64)
            .unwrap_or(0);
        let Some(last) = self.last else { return cooling };
        let lo = self.cfg.min_ms.min(self.cfg.max_ms);
        let hi = self.cfg.max_ms;
        let span = hi.saturating_sub(lo) + 1;
        let mut wait = if span > 0 { lo + self.rand() % span } else { lo };
        if self.cfg.rest_every > 0 && self.sent > 0 && self.sent % self.cfg.rest_every == 0 {
            wait += self.cfg.rest_ms;
        }
        let elapsed = last.elapsed().as_millis() as u64;
        wait.saturating_sub(elapsed).max(cooling)
    }

    pub fn note_request(&mut self) {
        self.sent += 1;
        self.last = Some(Instant::now());
    }

    pub fn note_ok(&mut self) {
        self.fails = 0;
    }

    pub fn note_fail(&mut self) {
        self.fails += 1;
        if self.cfg.fail_limit > 0 && self.fails >= self.cfg.fail_limit {
            self.fails = 0;
            self.cooling_until = Some(Instant::now() + Duration::from_secs(self.cfg.cooldown_secs));
        }
    }

    pub fn exceeded(&self) -> bool {
        self.cfg.budget_secs > 0
            && self.start.elapsed() >= Duration::from_secs(self.cfg.budget_secs)
    }
}

/// 可打断等待：暂停期间不消耗间隔，取消立即返回。
fn wait_ms(ms: u64, ctl: &Control) {
    let mut left = ms;
    while left > 0 {
        if ctl.is_cancelled() {
            return;
        }
        if ctl.is_paused() {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let step = left.min(50);
        std::thread::sleep(Duration::from_millis(step));
        left -= step;
    }
    while ctl.is_paused() && !ctl.is_cancelled() {
        std::thread::sleep(Duration::from_millis(100));
    }
}

// ---------------------------------------------------------------------------
// 落盘
// ---------------------------------------------------------------------------

/// 把歌词写到音频同目录同名 `.lrc`，返回实际路径（`Skip` 时为 `None`）。
pub fn save_lyric_beside(
    audio: &Path,
    text: &str,
    opts: &Options,
) -> Result<Option<PathBuf>, String> {
    let target = find_lyric_beside(audio).unwrap_or_else(|| audio.with_extension("lrc"));
    if target.exists() {
        match opts.existing {
            Existing::Skip => return Ok(None),
            Existing::Backup => {
                let bak = target.with_extension("lrc.bak");
                fs::rename(&target, &bak)
                    .map_err(|e| format!("备份 {} 失败：{e}", bak.display()))?;
            }
            Existing::Overwrite => {}
        }
    }
    let text = if opts.t2s {
        hanconv::t2s(text)
    } else {
        text.to_string()
    };
    fs::write(&target, encode(&text, opts.encoding))
        .map_err(|e| format!("写入 {} 失败：{e}", target.display()))?;
    Ok(Some(target))
}

fn diff_note(diff_ms: Option<i64>) -> String {
    match diff_ms {
        Some(d) if d > 0 => format!("（时长差 {:.1}s）", d as f64 / 1000.0),
        Some(_) => "（时长一致）".into(),
        None => String::new(),
    }
}

// ---------------------------------------------------------------------------
// 匹配主流程
// ---------------------------------------------------------------------------

pub fn run_batch<P>(
    files: &[(usize, LocalFile)],
    opts: &Options,
    ctl: &Control,
    mut progress: P,
) -> MatchBatch
where
    P: FnMut(Progress),
{
    let mut limiter = RateLimiter::new(opts.rate);
    let mut batch = MatchBatch::default();
    let total = files.len();
    for (i, (_orig, file)) in files.iter().enumerate() {
        if ctl.is_cancelled() {
            batch.stopped = Some(StopReason::Cancel);
            break;
        }
        if limiter.exceeded() {
            batch.stopped = Some(StopReason::Budget);
            break;
        }
        let current = file
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut result = Match::default();

        if file.name.trim().is_empty() {
            result.message = "文件名没有歌名，跳过".into();
        } else if file.has_lyric && opts.existing == Existing::Skip {
            result.message = "已有同名歌词，跳过".into();
        } else {
            let keyword = opts
                .keyword_mode
                .keyword(&file.name, &file.singer, &file.stem);
            // 「原始文件名」模式下标签可能不可信（如 kuwo），打分与精确判定也按文件名拆出的歌名/歌手。
            let (rank_name, rank_singer) = if opts.keyword_mode == KeywordMode::OriginalFile {
                let (n, s) = split_stem(&file.stem);
                (n, clean_artist(&s))
            } else {
                (file.name.clone(), file.singer.clone())
            };
            progress(Progress {
                done: i,
                total,
                current: current.clone(),
                message: format!("搜索《{}》…", keyword),
            });
            wait_ms(limiter.delay_ms(), ctl);
            if ctl.is_cancelled() {
                batch.stopped = Some(StopReason::Cancel);
                break;
            }
            limiter.note_request();
            let (ranked, error) = match search_records(&keyword, &opts.proxy) {
                Ok(records) => {
                    limiter.note_ok();
                    (
                        rank(
                            &rank_name,
                            &rank_singer,
                            file.duration_ms,
                            &records,
                            opts.tolerance_ms,
                            opts.top_n,
                        ),
                        String::new(),
                    )
                }
                Err(e) => {
                    limiter.note_fail();
                    (Vec::new(), e)
                }
            };
            if let Some(best) = ranked.first()
                && best.exact
            {
                match save_lyric_beside(&file.path, &best.lyrics, opts) {
                    Ok(Some(path)) => {
                        result.saved_path = Some(path.display().to_string());
                        result.message = format!(
                            "精确 · {} - {}{}",
                            best.record.track_name,
                            best.record.artist_name,
                            diff_note(best.diff_ms)
                        );
                    }
                    Ok(None) => result.message = "已有同名歌词，跳过".into(),
                    Err(e) => {
                        result.pending = true;
                        result.candidates = ranked;
                        result.message = format!("待确认 · {} 个候选（{e}）", result.candidates.len());
                    }
                }
            } else if !ranked.is_empty() {
                result.pending = true;
                result.candidates = ranked;
                result.message = if error.is_empty() {
                    format!("待确认 · {} 个候选", result.candidates.len())
                } else {
                    format!("待确认 · {} 个候选（{error}）", result.candidates.len())
                };
            } else if !error.is_empty() {
                result.message = format!("未找到匹配（{error}）");
            } else {
                result.message = "未找到匹配".into();
            }
        }
        batch.results.push((i, result));
        progress(Progress {
            done: i + 1,
            total,
            current: current.clone(),
            message: String::new(),
        });
    }
    batch
}

// ---------------------------------------------------------------------------
// 后台线程与 UI 会话
// ---------------------------------------------------------------------------

pub enum Event {
    Scanned(Result<Vec<LocalFile>, String>),
    Progress(Progress),
    Batch(MatchBatch),
    Confirmed(usize, Result<Option<PathBuf>, String>),
}

enum Job {
    Waker(Waker),
    Scan { dir: PathBuf, recursive: bool },
    Match { files: Vec<(usize, LocalFile)>, opts: Options, ctl: Arc<Control> },
    Confirm { index: usize, file: LocalFile, cand: Candidate, opts: Options },
}

pub struct Worker {
    tx: Sender<Job>,
    pub rx: Receiver<Event>,
}

impl Worker {
    pub fn new() -> Self {
        let (tx, job_rx) = channel::<Job>();
        let (event_tx, rx) = channel::<Event>();
        let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
        let w = waker.clone();
        std::thread::spawn(move || {
            let send = |ev: Event| {
                let _ = event_tx.send(ev);
                if let Some(w) = w.lock().ok().and_then(|g| g.clone()) {
                    w.wake();
                }
            };
            while let Ok(job) = job_rx.recv() {
                match job {
                    Job::Waker(new_w) => {
                        if let Ok(mut g) = w.lock() {
                            *g = Some(new_w);
                        }
                    }
                    Job::Scan { dir, recursive } => {
                        send(Event::Scanned(scan_dir(&dir, recursive)));
                    }
                    Job::Match { files, opts, ctl } => {
                        let batch = run_batch(&files, &opts, &ctl, |p| send(Event::Progress(p)));
                        send(Event::Batch(batch));
                    }
                    Job::Confirm { index, file, cand, opts } => {
                        let res = save_lyric_beside(&file.path, &cand.lyrics, &opts);
                        send(Event::Confirmed(index, res));
                    }
                }
            }
        });
        Self { tx, rx }
    }

    pub fn set_waker(&self, w: Waker) {
        let _ = self.tx.send(Job::Waker(w));
    }

    pub fn scan(&self, dir: PathBuf, recursive: bool) {
        let _ = self.tx.send(Job::Scan { dir, recursive });
    }

    pub fn start_match(&self, files: Vec<(usize, LocalFile)>, opts: Options, ctl: Arc<Control>) {
        let _ = self.tx.send(Job::Match { files, opts, ctl });
    }

    pub fn confirm(&self, index: usize, file: LocalFile, cand: Candidate, opts: Options) {
        let _ = self.tx.send(Job::Confirm { index, file, cand, opts });
    }
}

/// 批量匹配弹窗的状态（由 `app.rs` 每帧消费后台事件后交给 `dialog` 绘制）。
pub struct Session {
    pub files: Vec<LocalFile>,
    pub matches: Vec<Option<Match>>,
    pub progress: Option<Progress>,
    pub selected: Option<usize>,
    pub cand_selected: Option<usize>,
    pub filter: String,
    pub pending_only: bool,
    pub show_params: bool,
    pub status: String,
    pub status_error: bool,
    pub busy: bool,
    pub paused: bool,
    ctl: Option<Arc<Control>>,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            matches: Vec::new(),
            progress: None,
            selected: None,
            cand_selected: None,
            filter: String::new(),
            pending_only: false,
            show_params: false,
            status: "选择本地音乐文件夹后点「扫描」".into(),
            status_error: false,
            busy: false,
            paused: false,
            ctl: None,
        }
    }
}

impl Session {
    pub fn view_rows(&self) -> Vec<usize> {
        let filter = self.filter.trim().to_lowercase();
        (0..self.files.len())
            .filter(|&i| {
                let f = &self.files[i];
                let ok_filter = filter.is_empty()
                    || f.path.display().to_string().to_lowercase().contains(&filter)
                    || f.name.to_lowercase().contains(&filter)
                    || f.singer.to_lowercase().contains(&filter);
                let ok_pending = !self.pending_only
                    || self.matches.get(i).and_then(|m| m.as_ref()).is_some_and(|m| m.pending);
                ok_filter && ok_pending
            })
            .collect()
    }

    /// 断点续跑：已拿到歌词、已确认或已有同名歌词（策略＝跳过）的不进队列。
    pub fn queue_files(&self, opts: &Options) -> Vec<(usize, LocalFile)> {
        let skip_existing = opts.existing == Existing::Skip;
        self.files
            .iter()
            .enumerate()
            .filter(|(i, f)| {
                !(skip_existing && f.has_lyric)
                    && !self
                        .matches
                        .get(*i)
                        .and_then(|m| m.as_ref())
                        .is_some_and(|m| m.saved_path.is_some())
            })
            .map(|(i, f)| (i, f.clone()))
            .collect()
    }

    pub fn apply_scanned(&mut self, res: Result<Vec<LocalFile>, String>) {
        self.busy = false;
        match res {
            Ok(files) => {
                let n = files.len();
                let skipped = files.iter().filter(|f| f.has_lyric).count();
                self.files = files;
                self.matches = vec![None; self.files.len()];
                self.progress = None;
                self.selected = None;
                self.cand_selected = None;
                self.status = if skipped > 0 {
                    format!("扫描到 {n} 个音频文件，{skipped} 首已有同名歌词（免搜索）")
                } else {
                    format!("扫描到 {n} 个音频文件")
                };
                self.status_error = false;
            }
            Err(e) => {
                self.status = e;
                self.status_error = true;
            }
        }
    }

    pub fn apply_progress(&mut self, p: Progress) {
        self.progress = Some(p);
    }

    pub fn apply_batch(&mut self, batch: MatchBatch) -> Option<String> {
        self.busy = false;
        self.paused = false;
        self.ctl = None;
        let mut auto = 0usize;
        let mut pending = 0usize;
        for (i, m) in batch.results {
            if m.saved_path.is_some() {
                auto += 1;
            } else if m.pending {
                pending += 1;
            }
            if let Some(slot) = self.matches.get_mut(i) {
                *slot = Some(m);
            }
        }
        self.status = format!("处理完成：自动写入 {auto} 首，待确认 {pending} 首");
        self.status_error = false;
        match batch.stopped {
            Some(StopReason::Cancel) => Some("已取消匹配".into()),
            Some(StopReason::Budget) => Some("达到任务时间预算，已自动停下；再点「匹配所选」可接着跑".into()),
            None => None,
        }
    }

    pub fn apply_confirmed(&mut self, index: usize, res: Result<Option<PathBuf>, String>) -> String {
        self.busy = false;
        match res {
            Ok(Some(path)) => {
                if let Some(slot) = self.matches.get_mut(index)
                    && let Some(m) = slot.as_mut()
                {
                    m.saved_path = Some(path.display().to_string());
                    m.pending = false;
                    m.candidates.clear();
                    m.message = format!("已确认 · {}", path.display());
                }
                if let Some(f) = self.files.get_mut(index) {
                    f.has_lyric = true;
                }
                format!("歌词已保存：{}", path.display())
            }
            Ok(None) => "已有同名歌词，未覆盖".into(),
            Err(e) => {
                self.status = e.clone();
                self.status_error = true;
                e
            }
        }
    }

    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
        if let Some(ctl) = &self.ctl {
            ctl.set_paused(paused);
        }
    }

    pub fn cancel(&mut self) {
        if let Some(ctl) = &self.ctl {
            ctl.cancel();
        }
        self.paused = false;
        self.status = "正在取消…".into();
        self.status_error = false;
    }
}

pub enum DialogAction {
    None,
    /// 配置有改动，`app.rs` 需要立即落盘。
    SaveCfg,
    /// 对选中的本地文件打开单曲歌词搜索弹窗。
    OpenSingleSearch(usize),
}

/// 绘制宽弹窗；所有业务动作在 `dialog` 内完成，只把「配置需要保存」回传给 `app.rs`。
pub fn dialog(
    ui: &mut Ui<'_>,
    cfg: &mut AppConfig,
    session: &mut Session,
    worker: &Worker,
) -> DialogAction {
    let t = ui.theme();
    let mut action = DialogAction::None;
    let mut do_scan = false;
    let mut do_match = false;
    let mut do_confirm = false;
    #[cfg(not(windows))]
    let mut picked_dir: Option<String> = None;
    #[cfg(windows)]
    let picked_dir: Option<String> = None;

    ui.dialog(DIALOG)
        .title("歌词批量匹配 · lrclib.net")
        .panel(|s| s.w(1060).h(620))
        .children(|ui| {
            // 目录选择 + 扫描
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("音乐目录").text_sm().font_semibold();
                ui.text_input(&mut cfg.batch_dir)
                    .placeholder("选择本地音乐文件夹…")
                    .w_fill();
                if ui.button("选择文件夹…").small().outline().clicked() {
                    let start = if cfg.batch_dir.trim().is_empty() {
                        cfg.last_pick_dir.clone()
                    } else {
                        cfg.batch_dir.clone()
                    };
                    #[cfg(windows)]
                    {
                        use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                        let hwnd = ui
                            .window_handle()
                            .ok()
                            .and_then(|h| match h.as_raw() {
                                RawWindowHandle::Win32(w) => Some(w.hwnd.get() as isize),
                                _ => None,
                            })
                            .unwrap_or(0);
                        crate::win::pick_folder_dialog(
                            hwnd,
                            "选择音乐目录",
                            &start,
                            crate::win::FolderPickTarget::Batch,
                        );
                    }
                    #[cfg(not(windows))]
                    ui.show_file_dialog(PICK_DIR, FileDialog::open_folder().directory(start));
                }
                if ui.checkbox(&mut cfg.batch_recursive, "包含子目录").changed() {
                    action = DialogAction::SaveCfg;
                }
                if ui.button("扫描").primary().small().clicked() {
                    do_scan = true;
                }
                if ui.button("参数").small().ghost().clicked() {
                    session.show_params = !session.show_params;
                }
            });
            #[cfg(not(windows))]
            if let Some(paths) = ui.file_dialog_result(PICK_DIR)
                && let Some(first) = paths.first()
            {
                picked_dir = Some(first.display().to_string());
            }

            if session.show_params {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("容差(ms)").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_tolerance_ms, 0..=10_000)
                        .no_steppers()
                        .w(72)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("间隔(ms)").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_min_interval_ms, 0..=60_000)
                        .no_steppers()
                        .w(68)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("~").muted();
                    if ui
                        .number_input(&mut cfg.batch_max_interval_ms, 0..=60_000)
                        .no_steppers()
                        .w(68)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("每").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_rest_every, 0..=500)
                        .no_steppers()
                        .w(50)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("次歇(ms)").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_rest_ms, 0..=600_000)
                        .no_steppers()
                        .w(70)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("预算(秒)").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_budget_secs, 0..=86_400)
                        .no_steppers()
                        .w(68)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                });
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("已有歌词").text_sm().muted();
                    let existing: Vec<(Existing, &'static str)> =
                        Existing::ALL.iter().map(|e| (*e, e.label())).collect();
                    if ui.select(&mut cfg.batch_existing, &existing).w(110).changed() {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("候选数").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_top_n, 1..=10)
                        .no_steppers()
                        .w(58)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("编码").text_sm().muted();
                    let encs: Vec<(TextEncoding, &'static str)> =
                        TextEncoding::ALL.iter().map(|e| (*e, e.label())).collect();
                    if ui.select(&mut cfg.batch_encoding, &encs).w(110).changed() {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("连错").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_fail_limit, 0..=100)
                        .no_steppers()
                        .w(50)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("次冷却(秒)").text_sm().muted();
                    if ui
                        .number_input(&mut cfg.batch_cooldown_secs, 0..=3600)
                        .no_steppers()
                        .w(68)
                        .changed()
                    {
                        action = DialogAction::SaveCfg;
                    }
                    ui.text("0=不限").text_sm().muted();
                });
            }

            // 匹配操作栏
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                if ui
                    .button("匹配所选")
                    .primary()
                    .small()
                    .disabled(session.busy || session.files.is_empty())
                    .tooltip("精确命中自动写同目录同名 .lrc；其余进右侧待确认台")
                    .clicked()
                {
                    do_match = true;
                }
                if session.ctl.is_some() {
                    if ui
                        .button(if session.paused { "继续" } else { "暂停" })
                        .small()
                        .outline()
                        .clicked()
                    {
                        session.set_paused(!session.paused);
                    }
                    if ui.button("取消").small().outline().clicked() {
                        session.cancel();
                    }
                }
                ui.text("搜索").text_sm().muted();
                let modes: Vec<(KeywordMode, &'static str)> =
                    KeywordMode::ALL.iter().map(|m| (*m, m.label())).collect();
                if ui
                    .select(&mut cfg.batch_keyword_mode, &modes)
                    .w(150)
                    .small()
                    .changed()
                {
                    action = DialogAction::SaveCfg;
                }
                if ui.checkbox(&mut session.pending_only, "只看待确认").changed() {
                    action = DialogAction::SaveCfg;
                }
                ui.text_input(&mut session.filter)
                    .placeholder("筛选文件 / 歌手")
                    .w(160)
                    .small();
                ui.spacer();
                if ui.button("确认所选候选").primary().small().clicked() {
                    do_confirm = true;
                }
                if ui.button("关闭").small().ghost().clicked() {
                    ui.close_dialog(DIALOG);
                }
            });

            if let Some(p) = &session.progress {
                let frac = if p.total > 0 {
                    (p.done as f64 / p.total as f64).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.progress(frac).w_fill();
                    ui.text(format_args!("{}/{}", p.done, p.total))
                        .text_sm()
                        .muted();
                });
            }
            ui.text(&session.status)
                .text_sm()
                .truncate()
                .w_fill()
                .text_color(if session.status_error {
                    t.danger_text()
                } else {
                    t.muted_foreground
                });

            let rows: Vec<usize> = session
                .view_rows()
                .into_iter()
                .filter(|&i| {
                    !session.pending_only
                        || session
                            .matches
                            .get(i)
                            .and_then(|m| m.as_ref())
                            .is_some_and(|m| m.pending)
                })
                .collect();
            ui.row().w_fill().h_fill().gap(10).children(|ui| {
                ui.column().w_fill().h_fill().children(|ui| {
                    let columns = [
                        TableColumn::new("文件").w_fill(),
                        TableColumn::new("歌名").w(120),
                        TableColumn::new("歌手").w(90),
                        TableColumn::new("时长").w(48),
                        TableColumn::new("结果").w(190),
                    ];
                    let mut selected = session
                        .selected
                        .and_then(|cur| rows.iter().position(|&i| i == cur));
                    ui.table(&columns, rows.len())
                        .h_fill()
                        .striped()
                        .selected(&mut selected)
                        .empty("还没有扫描结果")
                        .show(|row, n| {
                            let i = rows[n];
                            let file = &session.files[i];
                            let shown = file
                                .path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| file.path.display().to_string());
                            row.text(&shown).truncate().tooltip(&file.path.display().to_string());
                            let tip = format!("歌名：{}\n歌手：{}\n专辑：{}", file.name, file.singer, file.album);
                            row.cell(|ui| {
                                ui.text(&file.name).truncate().tooltip(&tip);
                            });
                            row.cell(|ui| {
                                ui.text(if file.singer.is_empty() { "-" } else { &file.singer })
                                    .muted()
                                    .truncate()
                                    .tooltip(&tip);
                            });
                            row.text(if file.duration_ms > 0 {
                                fmt_dur_ms(file.duration_ms)
                            } else {
                                String::new()
                            })
                            .muted();
                            let text = session
                                .matches
                                .get(i)
                                .and_then(|m: &Option<Match>| m.as_ref())
                                .map(|m| m.message.clone())
                                .unwrap_or_else(|| {
                                    if file.has_lyric && cfg.batch_existing == Existing::Skip {
                                        "已有同名歌词，跳过".into()
                                    } else {
                                        "待匹配".into()
                                    }
                                });
                            let shown_text = text.clone();
                            row.cell(|ui| {
                                ui.text(shown_text).muted().truncate().tooltip(&text);
                            });
                        })
                        .response();
                    let prev = session.selected;
                    session.selected = selected.map(|n| rows[n]);
                    if session.selected.is_none() {
                        session.cand_selected = None;
                    } else if session.selected != prev {
                        let n = session.selected.unwrap_or(0);
                        let count = session
                            .matches
                            .get(n)
                            .and_then(|m| m.as_ref())
                            .map_or(0, |m| m.candidates.len());
                        session.cand_selected = (count > 0).then_some(0);
                    }
                });

                // 待确认台
                ui.column().w(380).h_fill().gap(6).children(|ui| {
                    ui.text("待确认台").text_sm().font_semibold().muted();
                    let (cands, title, note) = match session.selected {
                        Some(i) => {
                            let m = session.matches.get(i).and_then(|m| m.as_ref());
                            (
                                m.map(|m| m.candidates.clone()).unwrap_or_default(),
                                session.files[i].path.display().to_string(),
                                m.map(|m| m.message.clone())
                                    .unwrap_or_else(|| "还没匹配，点「匹配所选」开始".into()),
                            )
                        }
                        None => (
                            Vec::new(),
                            String::new(),
                            "在左边点一行文件，这里列出它的候选".into(),
                        ),
                    };
                    if !title.is_empty() {
                        ui.text(&title)
                            .text_sm()
                            .muted()
                            .truncate()
                            .tooltip(&title);
                    }
                    if cands.is_empty() {
                        ui.empty("没有待确认候选").description(note);
                    } else {
                        let columns = [
                            TableColumn::new("歌名").w_fill(),
                            TableColumn::new("歌手").w(88),
                            TableColumn::new("时长").w(50),
                            TableColumn::new("分").w(36),
                        ];
                        let mut cs = session.cand_selected.filter(|k| *k < cands.len());
                        let table = ui
                            .table(&columns, cands.len())
                            .h_fill()
                            .striped()
                            .selected(&mut cs)
                            .show(|row, k| {
                                let c = &cands[k];
                                let tip = format!(
                                    "{} - {}{}{}",
                                    c.record.track_name,
                                    c.record.artist_name,
                                    if c.exact { " · 精确" } else { "" },
                                    diff_note(c.diff_ms)
                                );
                                row.cell(|ui| {
                                    ui.text(&c.record.track_name).truncate().tooltip(&tip);
                                });
                                row.cell(|ui| {
                                    ui.text(&c.record.artist_name)
                                        .muted()
                                        .truncate()
                                        .tooltip(&tip);
                                });
                                row.text(if c.record.duration > 0.0 {
                                    crate::app::fmt_time(c.record.duration)
                                } else {
                                    String::new()
                                })
                                .muted();
                                row.text(format_args!("{}", c.score)).muted();
                            });
                        let mut activated = None;
                        if let Some(k) = table.activated()
                            && session.selected.is_some()
                            && k < cands.len()
                        {
                            activated = Some(k);
                            do_confirm = true;
                        }
                        session.cand_selected = activated.or(cs);
                    }
                    if let Some(i) = session.selected {
                        ui.spacer();
                        if ui.button("单独搜索歌词…").small().outline().clicked() {
                            action = DialogAction::OpenSingleSearch(i);
                        }
                    }
                });
            });
        });

    if let Some(dir) = picked_dir {
        cfg.batch_dir = dir;
        action = DialogAction::SaveCfg;
    }
    if do_scan {
        let dir = cfg.batch_dir.trim().to_string();
        if dir.is_empty() {
            session.status = "请选择音乐目录".into();
            session.status_error = true;
        } else {
            action = DialogAction::SaveCfg;
            session.busy = true;
            session.status = format!("扫描中：{dir}");
            session.status_error = false;
            worker.scan(PathBuf::from(dir), cfg.batch_recursive);
        }
    }
    if do_match && session.ctl.is_none() {
        let opts = Options::from_config(cfg);
        let files = session.queue_files(&opts);
        if files.is_empty() {
            session.status = "没有需要匹配的文件（已有同名歌词的已跳过）".into();
            session.status_error = true;
        } else {
            let ctl = Arc::new(Control::default());
            session.ctl = Some(ctl.clone());
            session.paused = false;
            session.busy = true;
            session.status = format!("匹配 {} 个文件…", files.len());
            session.status_error = false;
            session.progress = Some(Progress {
                done: 0,
                total: files.len(),
                current: String::new(),
                message: String::new(),
            });
            worker.start_match(files, opts, ctl);
        }
    }
    if do_confirm {
        if let (Some(i), Some(k)) = (session.selected, session.cand_selected)
            && let Some(file) = session.files.get(i).cloned()
            && let Some(cand) = session
                .matches
                .get(i)
                .and_then(|m| m.as_ref())
                .and_then(|m| m.candidates.get(k))
                .cloned()
        {
            session.busy = true;
            session.status = format!("取《{}》歌词…", cand.record.track_name);
            session.status_error = false;
            worker.confirm(i, file, cand, Options::from_config(cfg));
        } else {
            session.status = "请先在左侧选文件，再在候选里选一条".into();
            session.status_error = true;
        }
    }
    let dismissed = ui.dialog_dismissed(DIALOG);
    if dismissed {
        session.cancel();
    }
    action
}

fn fmt_dur_ms(ms: i64) -> String {
    let total = ms / 1000;
    format!("{}:{:02}", total / 60, total % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(title: &str, artist: &str, dur: f64) -> LrclibRecord {
        LrclibRecord {
            id: 1,
            track_name: title.into(),
            artist_name: artist.into(),
            album_name: String::new(),
            duration: dur,
            instrumental: false,
            synced_lyrics: Some("[00:01.00]词".into()),
            plain_lyrics: None,
        }
    }

    #[test]
    fn normalize_strips_brackets_dots_and_traditional() {
        assert_eq!(normalize("晴天 (Live)"), "晴天");
        assert_eq!(normalize("晴天【伴奏】"), "晴天");
        assert_eq!(normalize("說好的幸福呢"), "说好的幸福呢");
        assert_eq!(normalize("Lemon - 米津玄師"), "lemon米津玄师");
    }

    #[test]
    fn exact_requires_name_singer_and_duration() {
        let r = rec("晴天", "周杰伦", 269.0);
        let c = evaluate("晴天", "周杰伦", 268_400, &r, 1500).unwrap();
        assert!(c.exact);
        assert_eq!(c.diff_ms, Some(600));
        assert!(evaluate("晴天", "周杰伦", 240_000, &r, 1500).is_none());
        assert!(!evaluate("晴天", "别人", 269_000, &r, 1500).unwrap().exact);
        assert!(!evaluate("晴天", "周杰伦", 0, &r, 1500).unwrap().exact);
        assert!(evaluate("晴天娃娃", "", 269_000, &rec("稻香", "周杰伦", 269.0), 1500).is_none());
    }

    #[test]
    fn rank_prefers_exact_then_score() {
        let list = rank(
            "晴天",
            "周杰伦",
            269_000,
            &[
                rec("晴天", "别人", 269.0),
                rec("晴天", "周杰伦", 269.5),
                rec("晴天娃娃", "周杰伦", 269.0),
            ],
            1500,
            3,
        );
        assert_eq!(list[0].record.artist_name, "周杰伦");
        assert!(list[0].exact);
    }

    #[test]
    fn keyword_modes() {
        assert_eq!(KeywordMode::Song.keyword("晴天", "周杰伦", "周杰伦 - 晴天"), "晴天");
        assert_eq!(
            KeywordMode::SingerSong.keyword("晴天", "周杰伦", "周杰伦 - 晴天"),
            "周杰伦 - 晴天"
        );
        assert_eq!(KeywordMode::SingerSong.keyword("晴天", "", "晴天"), "晴天");
        assert_eq!(
            KeywordMode::OriginalFile.keyword("kuwo", "kuwo", "张韶涵 - 有形的翅膀"),
            "张韶涵 - 有形的翅膀"
        );
    }

    #[test]
    fn clean_artist_strips_track_numbers() {
        assert_eq!(clean_artist("003.张韶涵"), "张韶涵");
        assert_eq!(clean_artist("002. 张韶涵"), "张韶涵");
        assert_eq!(clean_artist("011、张韶涵"), "张韶涵");
        assert_eq!(clean_artist("01 张韶涵"), "张韶涵");
        assert_eq!(clean_artist("张韶涵"), "张韶涵");
        assert_eq!(clean_artist("2PM"), "2PM");
        assert_eq!(clean_artist(""), "");
    }

    #[test]
    fn encoding_bom_and_utf16() {
        assert_eq!(encode("a", TextEncoding::Utf8), b"a".to_vec());
        assert_eq!(
            encode("a", TextEncoding::Utf8Bom),
            vec![0xEF, 0xBB, 0xBF, b'a']
        );
        assert_eq!(
            encode("a", TextEncoding::Utf16Le),
            vec![0xFF, 0xFE, b'a', 0]
        );
        assert_eq!(
            encode("a", TextEncoding::Utf32Le),
            vec![0xFF, 0xFE, 0, 0, b'a', 0, 0, 0]
        );
    }

    #[test]
    fn limiter_interval_rest_and_cooldown() {
        let cfg = RateConfig {
            min_ms: 100,
            max_ms: 200,
            rest_every: 2,
            rest_ms: 1000,
            budget_secs: 0,
            fail_limit: 2,
            cooldown_secs: 60,
        };
        let mut l = RateLimiter::new(cfg);
        assert_eq!(l.delay_ms(), 0);
        l.note_request();
        assert!((1..=200).contains(&l.delay_ms()));
        l.note_request();
        assert!(l.delay_ms() > 800);
        l.note_fail();
        l.note_fail();
        assert!(l.delay_ms() > 50_000);
        l.note_ok();
        assert!(l.delay_ms() > 50_000);
    }

    #[test]
    fn save_respects_existing_policy_and_encoding() {
        let dir = std::env::temp_dir().join(format!("dmusic_batch_test_{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let audio = dir.join("song.mp3");
        let lrc = audio.with_extension("lrc");
        let _ = fs::write(&audio, b"fake");
        let _ = fs::remove_file(&lrc);
        let _ = fs::remove_file(dir.join("song.lrc.bak"));
        fs::write(&lrc, b"old lyric").unwrap();

        let mut opts = Options::from_config(&AppConfig::default());
        opts.existing = Existing::Skip;
        assert_eq!(save_lyric_beside(&audio, "[00:01.00]词", &opts).unwrap(), None);
        assert_eq!(fs::read(&lrc).unwrap(), b"old lyric");

        opts.existing = Existing::Backup;
        opts.encoding = TextEncoding::Utf16Le;
        let written = save_lyric_beside(&audio, "[00:01.00]词", &opts).unwrap().unwrap();
        assert_eq!(written, lrc);
        assert_eq!(fs::read(dir.join("song.lrc.bak")).unwrap(), b"old lyric");
        assert_eq!(fs::read(&lrc).unwrap(), encode("[00:01.00]词", TextEncoding::Utf16Le));
        let _ = fs::remove_dir_all(&dir);
    }
}
