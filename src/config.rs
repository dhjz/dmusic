//! 配置与缓存文件的读写：与 exe 同目录的 `config.json` / `cache.json`。

use serde::{Deserialize, Serialize};
use std::fs;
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

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub roots: Vec<String>,
    pub webdav: Vec<WebdavConfig>,
    pub volume: f32,
    pub play_mode: PlayMode,
    pub playlist: Vec<PlaylistEntry>,
    /// 预留：歌词在线补取（默认关闭，后续版本启用）。
    pub lyrics_online: bool,
    /// 关闭主窗口时最小化到托盘（音乐继续播放）。
    pub close_to_tray: bool,
    /// 在线更新镜像源前缀（空字符串表示直连 GitHub）。
    pub update_mirror: String,
    /// 满屏歌词字号（px）。
    pub lyric_font_size: f32,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            roots: Vec::new(),
            webdav: Vec::new(),
            volume: 0.8,
            play_mode: PlayMode::ListLoop,
            playlist: Vec::new(),
            lyrics_online: false,
            close_to_tray: true,
            update_mirror: "https://x.199311.xyz/".to_string(),
            lyric_font_size: 48.0,
        }
    }
}

pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn config_path() -> PathBuf {
    exe_dir().join("config.json")
}

pub fn cache_path() -> PathBuf {
    exe_dir().join("cache.json")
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
    exe_dir().join("cache")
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

/// 读取配置，返回 (配置, 文件是否已存在且可解析)。
pub fn load() -> (AppConfig, bool) {
    let path = config_path();
    let Ok(text) = fs::read_to_string(&path) else {
        return (AppConfig::default(), false);
    };
    match serde_json::from_str::<AppConfig>(&text) {
        Ok(mut cfg) => {
            cfg.volume = cfg.volume.clamp(0.0, 1.0);
            if !cfg.lyric_font_size.is_finite() {
                cfg.lyric_font_size = 48.0;
            }
            cfg.lyric_font_size = cfg.lyric_font_size.clamp(24.0, 120.0);
            cfg.update_mirror = cfg.update_mirror.trim().to_string();
            cfg.roots = cfg
                .roots
                .iter()
                .map(|r| normalize_local_path(r))
                .filter(|r| !r.is_empty())
                .collect();
            (cfg, true)
        }
        Err(_) => (AppConfig::default(), false),
    }
}

pub fn save(cfg: &AppConfig) -> Result<(), String> {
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
}
