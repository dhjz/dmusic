//! 配置与缓存文件的读写：全部放在 exe 同目录的 `data/` 目录下
//! （`data/config.json`、`data/list.json.gz`、`data/cache.json.gz`、`data/cache/`、`data/update/`、`data/logs/`）。
//! `config.json` 只放设置；播放数据（播放列表 / 当前歌曲 / 播放模式）独立存 `list.json.gz`；
//! 列表与缓存都是 gzip 压缩的 JSON（L3），外部压缩软件可直接解压查看或重新压缩，旧版未压缩的
//! `list.json` / `cache.json` 读取时自动兼容并转成 `.gz`。

use crate::theme::ThemeMode;
use crate::visualizer::VisualizerStyle;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlayMode {
    Sequential,
    ListLoop,
    SingleLoop,
    Shuffle,
}

impl Default for PlayMode {
    fn default() -> Self {
        PlayMode::ListLoop
    }
}

impl PlayMode {
    pub const ALL: [PlayMode; 4] = [
        PlayMode::ListLoop,
        PlayMode::SingleLoop,
        PlayMode::Shuffle,
        PlayMode::Sequential,
    ];

    pub fn label(self) -> &'static str {
        match self {
            PlayMode::ListLoop => "列表循环",
            PlayMode::SingleLoop => "单曲循环",
            PlayMode::Shuffle => "随机播放",
            PlayMode::Sequential => "顺序播放",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|m| *m == self).unwrap_or(0)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebdavConfig {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

impl WebdavConfig {
    pub fn label(&self) -> String {
        let name = self.name.trim();
        if !name.is_empty() {
            name.to_string()
        } else {
            self.url.trim().to_string()
        }
    }
}

/// 播放列表持久化条目：按数据源标识与文件路径定位歌曲。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub source: String,
    pub path: String,
}

/// 用户自定义歌单：名称 + 按添加顺序保存的曲目条目（原始条目原样保留，显示时再解析到曲库）。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistDef {
    pub name: String,
    pub tracks: Vec<PlaylistEntry>,
}

/// 播放数据文件（`data/list.json.gz`，gzip 压缩的 JSON）：与设置分离，存播放列表、当前播放歌曲与播放模式。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PlaylistFile {
    pub playlist: Vec<PlaylistEntry>,
    pub current: Option<PlaylistEntry>,
    pub play_mode: PlayMode,
    /// 当前播放歌曲的播放进度（秒），退出/定时保存，启动恢复当前歌曲时续播。
    pub position: f64,
    /// 用户自定义歌单；内置固定歌单「全部」不在此列。
    pub playlists: Vec<PlaylistDef>,
    /// 当前选中的歌单名称；空字符串表示内置「全部」。
    pub active_playlist: String,
    /// 手动添加（拖入）的外部单文件曲目：文件绝对路径（不复制原文件，仅引用）。
    /// 曲库扫描完成后合并；文件已不存在时静默移除（同时从歌单与播放队列清理）。
    pub imports: Vec<String>,
}

/// 主窗口默认尺寸与允许范围（逻辑像素）：记住上次大小，启动时居中。
pub const WIN_W_DEFAULT: f32 = 1280.0;
pub const WIN_H_DEFAULT: f32 = 800.0;
pub const WIN_W_MIN: f32 = 980.0;
pub const WIN_H_MIN: f32 = 680.0;
pub const WIN_W_MAX: f32 = 3840.0;
pub const WIN_H_MAX: f32 = 2160.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub roots: Vec<String>,
    pub webdav: Vec<WebdavConfig>,
    pub volume: f32,
    /// 主窗口主题：深色（默认）或白色（网易云式浅灰白）。
    pub theme: ThemeMode,
    /// 主窗口上次的宽高（逻辑像素），退出 / 隐藏到托盘时落盘，启动时按此尺寸居中打开。
    pub win_w: f32,
    pub win_h: f32,
    /// 预留：歌词在线补取（默认关闭，后续版本启用）。
    pub lyrics_online: bool,
    /// 关闭主窗口时最小化到托盘（音乐继续播放）。
    pub close_to_tray: bool,
    /// 在线更新镜像源前缀（空字符串表示直连 GitHub）。
    pub update_mirror: String,
    /// 歌词搜索（lrclib.net）使用的 HTTP 代理，默认本地 10809；留空表示直连。
    pub lyric_search_proxy: String,
    // ---- 歌词批量匹配（仅 lrclib.net）----
    pub batch_dir: String,
    pub batch_recursive: bool,
    pub batch_keyword_mode: crate::batch_match::KeywordMode,
    pub batch_tolerance_ms: i64,
    pub batch_min_interval_ms: u64,
    pub batch_max_interval_ms: u64,
    pub batch_rest_every: usize,
    pub batch_rest_ms: u64,
    pub batch_budget_secs: u64,
    pub batch_fail_limit: usize,
    pub batch_cooldown_secs: u64,
    pub batch_existing: crate::batch_match::Existing,
    pub batch_top_n: usize,
    pub batch_encoding: crate::batch_match::TextEncoding,
    /// 满屏歌词字号（px）。
    pub lyric_font_size: f32,
    /// 主界面（中栏）歌词基准字号（px，非当前行；当前行略大），可在歌词头用 -/+ 调节。
    pub mid_lyric_font_size: f32,
    /// 桌面歌词开关。
    pub desktop_lyrics: bool,
    /// 桌面歌词锁定（鼠标穿透）。
    pub dl_locked: bool,
    /// 桌面歌词字号（逻辑 px）。
    pub dl_font_size: f32,
    /// 桌面歌词配色方案索引（见 `desklyrics::DL_SCHEMES`）。
    pub dl_scheme: usize,
    /// 桌面歌词是否加粗（默认不加粗）。
    pub dl_bold: bool,
    /// 桌面歌词排版模式：0 双行、1 单行、2 单行两列。
    pub dl_mode: usize,
    /// 桌面歌词是否描边（默认开启）。
    pub dl_outline: bool,
    /// 桌面歌词描边配色索引（见 `desklyrics::DL_OUTLINE_SCHEMES`）。
    pub dl_outline_scheme: usize,
    /// 单行两列时左右两列文字的间距（逻辑 px，默认 48，范围 0–240）。
    pub dl_col_gap: i32,
    /// 暂停时是否隐藏桌面歌词窗口（默认 false：暂停保持原色显示，不变灰）。
    pub dl_hide_on_pause: bool,
    /// 歌词搜索保存时是否将繁体中文转为简体中文。
    pub lyric_t2s: bool,
    /// 歌词是否允许点击某行跳转到对应时间（主窗口与满屏共用）。
    pub lyric_click_seek: bool,
    /// 歌词是否自动滚动跟随当前播放行（主窗口与满屏共用）。
    pub lyric_auto_scroll: bool,
    /// 桌面歌词窗口位置（逻辑像素）；`-1` 表示自动放置。
    pub dl_x: i32,
    pub dl_y: i32,
    /// 上次选择音乐文件夹时所在的目录（下次打开文件夹选择器的初始目录）。
    pub last_pick_dir: String,
    /// 全局快捷键：播放/暂停（空串表示不启用）。
    pub hk_play_pause: String,
    /// 全局快捷键：显示/隐藏桌面歌词。
    pub hk_desk_lyrics: String,
    /// 全局快捷键：上一首。
    pub hk_prev: String,
    /// 全局快捷键：下一首。
    pub hk_next: String,
    /// 全局快捷键：显示/隐藏主窗口面板。
    pub hk_panel: String,
    /// 是否响应 Windows 系统媒体键（播放/暂停、上一首、下一首，通过 SMTC）。
    pub media_keys: bool,
    /// 主窗口与满屏歌词是否显示实时频谱（默认关闭，可在设置里选「关闭」或歌词头图标开关切换）。
    pub visualizer_show: bool,
    /// 实时频谱样式（见 `visualizer::VisualizerStyle`）。
    pub visualizer_style: VisualizerStyle,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            webdav: Vec::new(),
            volume: 0.8,
            theme: ThemeMode::Dark,
            win_w: WIN_W_DEFAULT,
            win_h: WIN_H_DEFAULT,
            lyrics_online: false,
            close_to_tray: true,
            update_mirror: "https://x.199311.xyz/".to_string(),
            lyric_search_proxy: "http://127.0.0.1:10809".to_string(),
            batch_dir: String::new(),
            batch_recursive: true,
            batch_keyword_mode: crate::batch_match::KeywordMode::SingerSong,
            batch_tolerance_ms: 1500,
            batch_min_interval_ms: 1000,
            batch_max_interval_ms: 2000,
            batch_rest_every: 20,
            batch_rest_ms: 3000,
            batch_budget_secs: 600,
            batch_fail_limit: 5,
            batch_cooldown_secs: 60,
            batch_existing: crate::batch_match::Existing::Skip,
            batch_top_n: 3,
            batch_encoding: crate::batch_match::TextEncoding::Utf8,
            lyric_font_size: 48.0,
            mid_lyric_font_size: 13.0,
            desktop_lyrics: false,
            dl_locked: false,
            dl_font_size: 34.0,
            dl_scheme: 0,
            dl_bold: false,
            dl_mode: 0,
            dl_outline: true,
            dl_outline_scheme: 0,
            dl_col_gap: 48,
            dl_hide_on_pause: false,
            lyric_t2s: true,
            lyric_click_seek: true,
            lyric_auto_scroll: true,
            dl_x: -1,
            dl_y: -1,
            last_pick_dir: String::new(),
            hk_play_pause: "Ctrl+Alt+Space".to_string(),
            hk_desk_lyrics: "Ctrl+Alt+L".to_string(),
            hk_prev: "Ctrl+Alt+Left".to_string(),
            hk_next: "Ctrl+Alt+Right".to_string(),
            hk_panel: "Ctrl+Alt+M".to_string(),
            media_keys: true,
            visualizer_show: false,
            visualizer_style: VisualizerStyle::RainbowBars,
        }
    }
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 程序数据目录：exe 同目录下的 `data/`，日志、配置、缓存、更新包统一放这里。
pub fn data_dir() -> PathBuf {
    exe_dir().join("data")
}

pub fn ensure_data_dir() -> PathBuf {
    let dir = data_dir();
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.json")
}

pub fn list_path() -> PathBuf {
    data_dir().join("list.json.gz")
}

pub fn cache_path() -> PathBuf {
    data_dir().join("cache.json.gz")
}

/// `xxx.json.gz` 对应的旧版未压缩文件 `xxx.json`（用于兼容旧数据）。
pub fn legacy_of_gz(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    let legacy = name.strip_suffix(".gz")?;
    Some(path.with_file_name(legacy))
}

pub fn log_dir() -> PathBuf {
    data_dir().join("logs")
}

/// 远程曲目在线搜索到的歌词缓存目录（本地歌曲仍保存到歌曲同目录同名 .lrc）。
pub fn lyrics_cache_dir() -> PathBuf {
    data_dir().join("lyrics")
}

/// 旧版布局（配置文件与 data 文件夹同级放在 exe 目录）迁移到 `data/` 下。
/// 仅在目标不存在时移动，失败时保留旧文件。
pub fn migrate_legacy_layout() {
    let exe = exe_dir();
    let data = ensure_data_dir();
    for name in ["config.json", "config.json.bak"] {
        let old = exe.join(name);
        let new = data.join(name);
        if old.is_file() && !new.exists() {
            if fs::rename(&old, &new).is_err() {
                if fs::copy(&old, &new).is_ok() {
                    let _ = fs::remove_file(&old);
                }
            }
        }
    }
    // 旧版未压缩的列表/缓存：仅当 `data/` 下旧名与新 `.gz` 都不存在时搬入（搬入后首次保存会转成 gz）。
    for (old_name, gz_name) in [("cache.json", "cache.json.gz"), ("list.json", "list.json.gz")] {
        let old = exe.join(old_name);
        let new = data.join(old_name);
        if old.is_file() && !new.exists() && !data.join(gz_name).exists() {
            if fs::rename(&old, &new).is_err() {
                if fs::copy(&old, &new).is_ok() {
                    let _ = fs::remove_file(&old);
                }
            }
        }
    }
    for name in ["cache", "update"] {
        let old = exe.join(name);
        let new = data.join(name);
        if old.is_dir() && !new.exists() && fs::rename(&old, &new).is_err() {
            // 旧缓存目录移动失败时忽略，下次运行重新下载即可。
        }
    }
}

/// 规范化本地路径：统一用 `\` 分隔、合并重复分隔符、去掉末尾多余分隔符（保留盘符根和 UNC 前缀）。
pub fn normalize_local_path(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return String::new();
    }
    let unc = s.starts_with("\\\\") || s.starts_with("//");
    let mut out = String::with_capacity(s.len() + 2);
    if unc {
        out.push_str("\\\\");
    }
    let mut prev_sep = unc;
    for ch in s.chars() {
        if ch == '/' || ch == '\\' {
            if !prev_sep {
                out.push('\\');
                prev_sep = true;
            }
        } else {
            out.push(ch);
            prev_sep = false;
        }
    }
    // 去掉末尾分隔符，但保留 "M:\" 这类盘符根
    while out.ends_with('\\') && !(out.len() == 3 && out.ends_with(":\\")) {
        out.pop();
    }
    out
}

/// 远程（WebDAV）曲目的本地播放缓存目录。
pub fn audio_cache_dir() -> PathBuf {
    data_dir().join("cache")
}

/// 限制缓存目录总大小：超过 `max_bytes` 时按最近修改时间删除最旧的文件（当前正在播放而无法删除的文件会被跳过）。
pub fn prune_audio_cache(dir: &Path, max_bytes: u64) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    let mut total: u64 = 0;
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let len = meta.len();
        total += len;
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        files.push((mtime, len, path));
    }
    if total <= max_bytes {
        return;
    }
    files.sort_by_key(|(t, _, _)| *t);
    for (_, len, path) in files {
        if total <= max_bytes {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// 读取 JSON 数据文件：按文件头自动识别 gzip（`1f 8b`）与旧版未压缩 JSON。
/// gzip 损坏 / 校验失败 / 非 UTF-8 时返回 None。
pub fn read_json_text(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
        let mut text = String::new();
        GzDecoder::new(&bytes[..]).read_to_string(&mut text).ok()?;
        Some(text)
    } else {
        String::from_utf8(bytes).ok()
    }
}

/// 以 gzip（L3）先写临时文件再 rename 替换，避免写到一半崩溃把文件写坏；
/// gzip 流自带 CRC32 校验，读回时可发现内容损坏。
pub fn write_json_gz_atomic(path: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = (|| -> Result<(), String> {
        let file = fs::File::create(&tmp)
            .map_err(|e| format!("写入 {} 失败：{e}", tmp.display()))?;
        let mut enc = GzEncoder::new(file, Compression::new(3));
        enc.write_all(text.as_bytes())
            .map_err(|e| format!("压缩 {} 失败：{e}", tmp.display()))?;
        enc.finish()
            .map_err(|e| format!("压缩 {} 失败：{e}", tmp.display()))?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("替换 {} 失败：{e}", path.display()));
    }
    Ok(())
}

/// 读取播放数据 `data/list.json.gz`（兼容旧版未压缩 `data/list.json`），返回 (数据, 文件是否已存在且可解析)。
pub fn load_list() -> (PlaylistFile, bool) {
    let path = list_path();
    if let Some(text) = read_json_text(&path)
        && let Ok(mut l) = serde_json::from_str::<PlaylistFile>(&text)
    {
        sanitize_list(&mut l);
        return (l, true);
    }
    // 旧版未压缩 list.json：读入后转成 gz，旧文件改名为 list.json.bak 保留。
    let Some(legacy) = legacy_of_gz(&path) else {
        return (PlaylistFile::default(), false);
    };
    let Some(text) = read_json_text(&legacy) else {
        return (PlaylistFile::default(), false);
    };
    let Ok(mut l) = serde_json::from_str::<PlaylistFile>(&text) else {
        return (PlaylistFile::default(), false);
    };
    sanitize_list(&mut l);
    if save_list(&l).is_ok() {
        let bak = data_dir().join("list.json.bak");
        let _ = fs::rename(&legacy, &bak);
    }
    (l, true)
}

/// 清洗从磁盘读入的播放数据：剔除空条目、截断/去重歌单名、修正非法进度与失效的选中歌单。
fn sanitize_list(l: &mut PlaylistFile) {
    l.playlist.retain(|e| !e.path.trim().is_empty());
    l.current = l.current.take().filter(|e| !e.path.trim().is_empty());
    if !l.position.is_finite() || l.position < 0.0 {
        l.position = 0.0;
    }
    // 歌单清洗：名称去空白并截到 10 字、跳过空名/「全部」/重名，清掉空路径条目。
    let mut cleaned: Vec<PlaylistDef> = Vec::new();
    for mut p in std::mem::take(&mut l.playlists) {
        p.name = p.name.trim().chars().take(10).collect();
        p.tracks.retain(|e| !e.path.trim().is_empty());
        if p.name.is_empty()
            || p.name == "全部"
            || cleaned.iter().any(|q| q.name == p.name)
        {
            continue;
        }
        cleaned.push(p);
    }
    l.playlists = cleaned;
    if !l.active_playlist.is_empty()
        && !l.playlists.iter().any(|p| p.name == l.active_playlist)
    {
        l.active_playlist.clear();
    }
    // 外部导入路径：去空白、路径归一、去重（大小写不敏感），丢弃空项。
    let mut imports: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for raw in std::mem::take(&mut l.imports) {
        let norm = normalize_local_path(&raw);
        if norm.is_empty() {
            continue;
        }
        let key = norm.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        imports.push(norm);
    }
    l.imports = imports;
}

pub fn save_list(list: &PlaylistFile) -> Result<(), String> {
    ensure_data_dir();
    let path = list_path();
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    write_json_gz_atomic(&path, &text)
}

/// 读取配置，返回 (配置, 文件是否已存在且可解析)。
/// 旧版把 `play_mode`/`playlist` 存在 `config.json`，首次加载时迁移到 `data/list.json.gz` 并从配置中删除。
pub fn load() -> (AppConfig, bool) {
    migrate_legacy_layout();
    let path = config_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return (AppConfig::default(), false);
    };
    let mut migrated_list = false;
    if !list_path().exists()
        && !legacy_of_gz(&list_path()).is_some_and(|p| p.exists())
        && let Ok(value) = serde_json::from_str::<serde_json::Value>(&text)
        && (value.get("playlist").is_some() || value.get("play_mode").is_some())
    {
        let mut list = PlaylistFile::default();
        if let Some(pl) = value.get("playlist")
            && let Ok(p) = serde_json::from_value::<Vec<PlaylistEntry>>(pl.clone())
        {
            list.playlist = p;
        }
        if let Some(pm) = value.get("play_mode")
            && let Ok(m) = serde_json::from_value::<PlayMode>(pm.clone())
        {
            list.play_mode = m;
        }
        match save_list(&list) {
            Ok(()) => migrated_list = true,
            Err(e) => crate::log::error(format!("迁移播放列表到 list.json.gz 失败：{e}")),
        }
    }
    match serde_json::from_str::<AppConfig>(&text) {
        Ok(mut cfg) => {
            cfg.volume = cfg.volume.clamp(0.0, 1.0);
            if !cfg.win_w.is_finite() || cfg.win_w <= 0.0 {
                cfg.win_w = WIN_W_DEFAULT;
            }
            if !cfg.win_h.is_finite() || cfg.win_h <= 0.0 {
                cfg.win_h = WIN_H_DEFAULT;
            }
            cfg.win_w = cfg.win_w.clamp(WIN_W_MIN, WIN_W_MAX);
            cfg.win_h = cfg.win_h.clamp(WIN_H_MIN, WIN_H_MAX);
            if !cfg.lyric_font_size.is_finite() {
                cfg.lyric_font_size = 48.0;
            }
            cfg.lyric_font_size = cfg.lyric_font_size.clamp(24.0, 120.0);
            if !cfg.mid_lyric_font_size.is_finite() {
                cfg.mid_lyric_font_size = 13.0;
            }
            cfg.mid_lyric_font_size = cfg.mid_lyric_font_size.clamp(10.0, 40.0);
            if !cfg.dl_font_size.is_finite() {
                cfg.dl_font_size = 34.0;
            }
            cfg.dl_font_size = cfg.dl_font_size.clamp(16.0, 96.0);
            let schemes = crate::desklyrics::DL_SCHEMES.len();
            if cfg.dl_scheme >= schemes {
                cfg.dl_scheme = 0;
            }
            if cfg.dl_mode > 2 {
                cfg.dl_mode = 0;
            }
            if cfg.dl_outline_scheme >= 4 {
                cfg.dl_outline_scheme = 0;
            }
            cfg.dl_col_gap = cfg.dl_col_gap.clamp(0, 240);
            // 全局快捷键：规范化字符串；空串保持禁用；同一组合键只保留首个绑定
            let mut seen_hk: Vec<String> = Vec::new();
            for field in [
                &mut cfg.hk_play_pause,
                &mut cfg.hk_desk_lyrics,
                &mut cfg.hk_prev,
                &mut cfg.hk_next,
                &mut cfg.hk_panel,
            ] {
                let norm = crate::hotkeys::normalize_hotkey_str(field);
                if norm.is_empty() || seen_hk.contains(&norm) {
                    *field = String::new();
                } else {
                    seen_hk.push(norm.clone());
                    *field = norm;
                }
            }
            cfg.update_mirror = cfg.update_mirror.trim().to_string();
            cfg.lyric_search_proxy = cfg.lyric_search_proxy.trim().to_string();
            cfg.last_pick_dir = normalize_local_path(&cfg.last_pick_dir);
            cfg.roots = cfg
                .roots
                .iter()
                .map(|r| normalize_local_path(r))
                .filter(|r| !r.is_empty())
                .collect();
            if migrated_list {
                // 旧字段已迁入 list.json.gz：重写 config.json 去掉它们，保持单一数据源。
                if let Err(e) = save(&cfg) {
                    crate::log::error(format!("迁移后重写 config.json 失败：{e}"));
                }
            }
            (cfg, true)
        }
        Err(_) => (AppConfig::default(), false),
    }
}

pub fn save(cfg: &AppConfig) -> Result<(), String> {
    ensure_data_dir();
    let path = config_path();
    let text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    fs::write(&path, text).map_err(|e| format!("写入 {} 失败：{e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::normalize_local_path;

    #[test]
    fn normalizes_local_paths() {
        assert_eq!(
            normalize_local_path("M://阿里云盘//1alist上云"),
            "M:\\阿里云盘\\1alist上云"
        );
        assert_eq!(normalize_local_path("C:/Music/"), "C:\\Music");
        assert_eq!(normalize_local_path("C:\\"), "C:\\");
        assert_eq!(normalize_local_path("  D:\\a\\\\b  "), "D:\\a\\b");
        assert_eq!(normalize_local_path("//srv/share/a/"), "\\\\srv\\share\\a");
    }

    #[test]
    fn old_list_json_loads_without_playlists() {
        use super::PlaylistFile;
        let old = r#"{"playlist":[{"source":"local:0","path":"C:\\a.flac"}],"current":null,"play_mode":"list_loop","position":1.5}"#;
        let f: PlaylistFile = serde_json::from_str(old).unwrap();
        assert_eq!(f.playlist.len(), 1);
        assert!(f.playlists.is_empty());
        assert!(f.active_playlist.is_empty());
    }

    #[test]
    fn old_config_without_theme_loads_dark() {
        use super::AppConfig;
        use crate::theme::ThemeMode;
        // 旧版 config.json 没有 theme 字段：保持深色默认，不破坏老用户界面。
        let old = r#"{"volume":0.5,"close_to_tray":false}"#;
        let cfg: AppConfig = serde_json::from_str(old).unwrap();
        assert_eq!(cfg.theme, ThemeMode::Dark);
        assert_eq!(cfg.volume, 0.5);
        assert!(!cfg.close_to_tray);

        // 白色主题的写入/读回。
        let mut cfg = AppConfig::default();
        cfg.theme = ThemeMode::Light;
        let text = serde_json::to_string(&cfg).unwrap();
        assert!(text.contains("\"theme\":\"light\""));
        let back: AppConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back.theme, ThemeMode::Light);

        // 旧版 config.json 里的 show_right_panel 字段已废弃：读入时忽略、写回时不再出现。
        let old = r#"{"theme":"light","show_right_panel":false}"#;
        let parsed: AppConfig = serde_json::from_str(old).unwrap();
        assert_eq!(parsed.theme, ThemeMode::Light);
        let text = serde_json::to_string(&parsed).unwrap();
        assert!(!text.contains("show_right_panel"));

        // 旧版 config.json 没有 media_keys 字段：默认开启系统媒体键响应。
        assert!(cfg.media_keys);
        let mut cfg = AppConfig::default();
        cfg.media_keys = false;
        let text = serde_json::to_string(&cfg).unwrap();
        assert!(text.contains("\"media_keys\":false"));
        let back: AppConfig = serde_json::from_str(&text).unwrap();
        assert!(!back.media_keys);
    }

    #[test]
    fn visualizer_defaults_off() {
        use super::AppConfig;
        // 默认关闭频谱；旧配置缺字段时也按关闭处理。
        let cfg = AppConfig::default();
        assert!(!cfg.visualizer_show);
        let old: AppConfig = serde_json::from_str(r#"{"volume":0.5}"#).unwrap();
        assert!(!old.visualizer_show);
    }

    #[test]
    fn playlist_roundtrip_and_sanitize() {
        use super::{PlaylistDef, PlaylistEntry, PlaylistFile, sanitize_list};
        let mut f = PlaylistFile::default();
        let e = |p: &str| PlaylistEntry {
            source: "local:0".into(),
            path: p.into(),
        };
        f.playlists = vec![
            PlaylistDef { name: " 通勤 ".into(), tracks: vec![e("C:\\a.flac"), e("  ")] },
            PlaylistDef { name: "全部".into(), tracks: vec![] },
            PlaylistDef { name: "".into(), tracks: vec![] },
            PlaylistDef { name: "一二三四五六七八九十多余".into(), tracks: vec![] },
            PlaylistDef { name: "通勤".into(), tracks: vec![] },
        ];
        f.active_playlist = "不存在".into();
        sanitize_list(&mut f);
        assert_eq!(f.playlists.len(), 2);
        assert_eq!(f.playlists[0].name, "通勤");
        assert_eq!(f.playlists[0].tracks.len(), 1);
        assert_eq!(f.playlists[1].name, "一二三四五六七八九十");
        assert!(f.active_playlist.is_empty());

        // 序列化后在磁盘上保留歌单与选中项，再读回一致。
        f.active_playlist = "通勤".into();
        let text = serde_json::to_string(&f).unwrap();
        let back: PlaylistFile = serde_json::from_str(&text).unwrap();
        assert_eq!(back.playlists, f.playlists);
        assert_eq!(back.active_playlist, "通勤");
    }

    #[test]
    fn imports_sanitize_normalizes_and_dedupes() {
        use super::{PlaylistFile, sanitize_list};
        // 旧版 list.json 没有 imports 字段：默认空列表
        let old = r#"{"playlist":[],"current":null,"play_mode":"list_loop","position":0}"#;
        let f: PlaylistFile = serde_json::from_str(old).unwrap();
        assert!(f.imports.is_empty());

        let mut f = PlaylistFile::default();
        f.imports = vec![
            "  D:/Music/a.flac ".into(),
            "d:\\music\\A.FLAC".into(),
            "  ".into(),
            "C:\\b.mp3".into(),
        ];
        sanitize_list(&mut f);
        assert_eq!(f.imports, vec!["D:\\Music\\a.flac".to_string(), "C:\\b.mp3".to_string()]);
    }

    #[test]
    fn gz_json_roundtrip_and_legacy_fallback() {
        use super::{read_json_text, write_json_gz_atomic};
        let dir = std::env::temp_dir().join(format!("dm_gz_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 与真实 list.json 同构的重复路径数据，保证 gzip 显著变小。
        let mut text = String::from("{\"playlist\":[");
        for i in 0..60 {
            if i > 0 {
                text.push(',');
            }
            text.push_str(&format!(
                "{{\"source\":\"local:M:\\\\音乐库\\\\华语\",\"path\":\"M:\\\\音乐库\\\\华语\\\\歌手{i}\\\\歌曲{i}.flac\"}}"
            ));
        }
        text.push_str("],\"position\":1.5}");

        let gz = dir.join("list.json.gz");
        write_json_gz_atomic(&gz, &text).unwrap();
        let raw = std::fs::read(&gz).unwrap();
        assert_eq!(&raw[..2], &[0x1f, 0x8b]);
        assert!(raw.len() < text.len() / 2, "gzip 压缩应显著变小");
        assert_eq!(read_json_text(&gz).unwrap(), text);

        // 旧版未压缩 JSON：按文件头自动识别，照常读出。
        let legacy = dir.join("list.json");
        std::fs::write(&legacy, &text).unwrap();
        assert_eq!(read_json_text(&legacy).unwrap(), text);
        assert_eq!(super::legacy_of_gz(&gz).unwrap(), legacy);

        // 损坏的 gz 返回 None（不 panic，由调用方回退到旧文件/默认值）。
        let bad = dir.join("bad.json.gz");
        std::fs::write(&bad, b"\x1f\x8bnot really gzip").unwrap();
        assert!(read_json_text(&bad).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
