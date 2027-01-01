//! DMusic 主界面：顶栏 + 三栏（曲库 / 播放器 / 播放列表+歌词）+ 设置弹窗。

use crate::config::{self, AppConfig, PlayMode, WebdavConfig};
use crate::library::{self, LyricsSource, MetaCache, ScanMsg, SourceRef, Track};
use crate::lyrics::Lyrics;
use crate::player::{
    Player, ST_ENDED, ST_ERROR, ST_OPENING, ST_PAUSED, ST_PLAYING,
};
use crate::updater::{self, CheckResult, UpdateInfo, UpdateProgress};
use crate::webdav;
use crate::win::{self, TrayEvent, TrayHandle};
use cpui::{
    Align, App, AppControl, Bitmap, Color, ColorStop, FileDialog, Gradient, GradientShape, IconName,
    Key, Rect, Style, Ui, Waker, Window,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 远程曲目缓冲池上限（超过后按最久未使用清理）。
const AUDIO_CACHE_MAX: u64 = 3 * 1024 * 1024 * 1024;

/// 后台缓冲（下载远程曲目到本地缓存）的消息。
enum DlMsg {
    Progress {
        token: u64,
        id: u64,
        got: u64,
        total: Option<u64>,
    },
    Done {
        token: u64,
        id: u64,
        path: String,
    },
    Failed {
        token: u64,
        id: u64,
        msg: String,
    },
}

/// 当前正在缓冲的远程曲目。
struct DlState {
    token: u64,
    id: u64,
    got: u64,
    total: Option<u64>,
}

const MODE_OPTS: [(usize, &str); 4] = [
    (0, "列表循环"),
    (1, "单曲循环"),
    (2, "随机播放"),
    (3, "顺序播放"),
];

const DIALOG_SETTINGS: &str = "settings";
const DIALOG_PICK_ROOT: &str = "pick_root";

/// 在线升级界面状态。
#[derive(Clone, Debug)]
enum UpdateState {
    Idle,
    Checking,
    UpToDate(String),
    Available(UpdateInfo),
    Downloading { downloaded: u64, total: u64 },
    Extracting,
    Applying,
    Error(String),
}

pub struct DMusic {
    cfg: AppConfig,
    // ---- 曲库 ----
    library: Vec<Track>,
    lib_index: HashMap<u64, usize>,
    scan_token: u64,
    scanning: bool,
    scan_progress: (usize, usize, String),
    scan_tx: Sender<ScanMsg>,
    scan_rx: Receiver<ScanMsg>,
    // ---- 筛选 ----
    query: String,
    source_filter: usize,
    source_opts: Vec<(usize, String)>,
    // ---- 播放列表 ----
    playlist: Vec<u64>,
    current: Option<u64>,
    // ---- 播放器 ----
    player: Player,
    volume: f32,
    last_volume: f32,
    play_mode_idx: usize,
    slider_pos: f64,
    slider_dur: f64,
    seek_pending: Option<(f64, Instant)>,
    last_play_state: u8,
    rng: u64,
    // ---- 歌词 ----
    lyrics: Option<Lyrics>,
    lyric_idx: Option<usize>,
    lyric_scroll_to: Option<usize>,
    lyrics_pending: Option<u64>,
    lyrics_tx: Sender<(u64, Option<String>)>,
    lyrics_rx: Receiver<(u64, Option<String>)>,
    // ---- 封面 ----
    cover: Option<Bitmap>,
    covers: HashMap<u64, Option<Bitmap>>,
    cover_pending: Option<u64>,
    cover_tx: Sender<(u64, Option<Bitmap>)>,
    cover_rx: Receiver<(u64, Option<Bitmap>)>,
    // ---- 远程曲目缓冲 ----
    dl_token: u64,
    dl: Option<DlState>,
    dl_tx: Sender<DlMsg>,
    dl_rx: Receiver<DlMsg>,
    // ---- 设置弹窗 ----
    edit_roots: Vec<String>,
    edit_webdav: Vec<WebdavConfig>,
    new_root: String,
    pending_open_settings: bool,
    // ---- 满屏歌词 ----
    lyric_full: bool,
    fullscreen_applied: bool,
    lyric_font_size: f32,
    lyric_pad_h: f32,
    lyric_pad_full: f32,
    // ---- 设置弹窗编辑态 ----
    edit_close_to_tray: bool,
    edit_update_mirror: String,
    // ---- 托盘 / 窗口 ----
    tray: Option<TrayHandle>,
    tray_rx: Option<Receiver<TrayEvent>>,
    ui_waker: Option<Waker>,
    allow_quit: bool,
    hide_requested: bool,
    // ---- 在线升级 ----
    update_state: UpdateState,
    update_tx: Sender<UpdateProgress>,
    update_rx: Receiver<UpdateProgress>,
    // ---- 杂项 ----
    toasts: Vec<String>,
    cfg_dirty: bool,
    last_cfg_save: Instant,
}

impl DMusic {
    pub fn new() -> Self {
        let (cfg, existed) = config::load();
        let (scan_tx, scan_rx) = channel();
        let (cover_tx, cover_rx) = channel();
        let (lyrics_tx, lyrics_rx) = channel();
        let (dl_tx, dl_rx) = channel();
        let (update_tx, update_rx) = channel();
        let volume = cfg.volume.clamp(0.0, 1.0);
        let lyric_font_size = cfg.lyric_font_size.clamp(24.0, 120.0);
        let play_mode_idx = cfg.play_mode.index();
        let first_run = !existed
            && cfg.roots.iter().all(|r| r.trim().is_empty())
            && cfg.webdav.iter().all(|w| w.url.trim().is_empty());
        let mut app = Self {
            edit_roots: cfg.roots.clone(),
            edit_webdav: cfg.webdav.clone(),
            edit_close_to_tray: cfg.close_to_tray,
            edit_update_mirror: cfg.update_mirror.clone(),
            new_root: String::new(),
            lyric_full: false,
            fullscreen_applied: false,
            lyric_font_size,
            lyric_pad_h: 0.0,
            lyric_pad_full: 0.0,
            tray: None,
            tray_rx: None,
            ui_waker: None,
            allow_quit: false,
            hide_requested: false,
            update_state: UpdateState::Idle,
            update_tx,
            update_rx,
            pending_open_settings: first_run,
            volume,
            last_volume: if volume > 0.001 { volume } else { 0.8 },
            player: Player::new(volume),
            play_mode_idx,
            rng: seed(),
            scan_tx,
            scan_rx,
            cover_tx,
            cover_rx,
            lyrics_tx,
            lyrics_rx,
            dl_token: 0,
            dl: None,
            dl_tx,
            dl_rx,
            cfg,
            library: Vec::new(),
            lib_index: HashMap::new(),
            scan_token: 0,
            scanning: false,
            scan_progress: (0, 0, String::new()),
            query: String::new(),
            source_filter: 0,
            source_opts: Vec::new(),
            playlist: Vec::new(),
            current: None,
            slider_pos: 0.0,
            slider_dur: 0.1,
            seek_pending: None,
            last_play_state: 0,
            lyrics: None,
            lyric_idx: None,
            lyric_scroll_to: None,
            lyrics_pending: None,
            cover: None,
            covers: HashMap::new(),
            cover_pending: None,
            toasts: Vec::new(),
            cfg_dirty: false,
            last_cfg_save: Instant::now(),
        };
        app.rebuild_sources();
        config::prune_audio_cache(&config::audio_cache_dir(), AUDIO_CACHE_MAX);
        app.start_scan();
        app
    }

    // -----------------------------------------------------------------------
    // 数据与状态

    fn rebuild_sources(&mut self) {
        let mut opts: Vec<(usize, String)> = vec![(0, "全部音源".to_string())];
        for (i, root) in self.cfg.roots.iter().enumerate() {
            let name = Path::new(root)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| root.clone());
            opts.push((1 + i, format!("本地 · {name}")));
        }
        let base = 1 + self.cfg.roots.len();
        for (i, lib) in self.cfg.webdav.iter().enumerate() {
            opts.push((base + i, format!("WebDAV · {}", lib.label())));
        }
        if self.source_filter >= opts.len() {
            self.source_filter = 0;
        }
        self.source_opts = opts;
    }

    fn track_source_id(&self, t: &Track) -> usize {
        match t.source {
            SourceRef::Local(i) => 1 + i,
            SourceRef::WebDav(i) => 1 + self.cfg.roots.len() + i,
        }
    }

    fn track_source_label(&self, t: &Track) -> String {
        match t.source {
            SourceRef::Local(i) => {
                let name = self
                    .cfg
                    .roots
                    .get(i)
                    .map(|r| {
                        Path::new(r)
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| r.clone())
                    })
                    .unwrap_or_default();
                format!("本地 · {name}")
            }
            SourceRef::WebDav(i) => {
                let name = self
                    .cfg
                    .webdav
                    .get(i)
                    .map(|w| w.label())
                    .unwrap_or_default();
                format!("WebDAV · {name}")
            }
        }
    }

    fn filtered(&self) -> Vec<usize> {
        let terms: Vec<String> = self
            .query
            .split_whitespace()
            .map(|s| s.to_lowercase())
            .collect();
        let src = self.source_filter;
        self.library
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                if src != 0 && self.track_source_id(t) != src {
                    return false;
                }
                if terms.is_empty() {
                    return true;
                }
                let hay = format!(
                    "{} {} {} {} {}",
                    t.title, t.artist, t.album, t.file_name, t.dir_name
                )
                .to_lowercase();
                terms.iter().all(|w| hay.contains(w))
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn start_scan(&mut self) {
        self.persist_playlist();
        self.scan_token += 1;
        self.scanning = true;
        self.scan_progress = (0, 0, "准备扫描".into());
        self.library.clear();
        self.lib_index.clear();
        self.playlist.clear();
        let cache = MetaCache::load(&config::cache_path());
        let roots = self.cfg.roots.clone();
        let webdav = self.cfg.webdav.clone();
        let tx = self.scan_tx.clone();
        library::spawn_scan(self.scan_token, roots, webdav, cache, tx);
    }

    fn resolve_playlist(&mut self) {
        let mut list: Vec<u64> = Vec::new();
        for e in &self.cfg.playlist {
            if let Some(t) = self
                .library
                .iter()
                .find(|t| t.source_key == e.source && t.path == e.path)
                && !list.contains(&t.id)
            {
                list.push(t.id);
            }
        }
        self.playlist = list;
    }

    fn persist_playlist(&mut self) {
        let mut entries = Vec::new();
        for id in &self.playlist {
            if let Some(&i) = self.lib_index.get(id) {
                entries.push(self.library[i].playlist_entry());
            }
        }
        if entries != self.cfg.playlist {
            self.cfg.playlist = entries;
            self.cfg_dirty = true;
        }
    }

    fn finish_scan(&mut self) {
        self.library.sort_by(|a, b| {
            let ka = (
                a.artist.to_lowercase(),
                a.album.to_lowercase(),
                a.title.to_lowercase(),
                a.path.to_lowercase(),
            );
            let kb = (
                b.artist.to_lowercase(),
                b.album.to_lowercase(),
                b.title.to_lowercase(),
                b.path.to_lowercase(),
            );
            ka.cmp(&kb)
        });
        self.lib_index.clear();
        for (i, t) in self.library.iter().enumerate() {
            self.lib_index.insert(t.id, i);
        }
        self.resolve_playlist();
        if let Some(cur) = self.current
            && !self.lib_index.contains_key(&cur)
        {
            self.current = None;
            self.player.stop();
            self.lyrics = None;
            self.lyric_idx = None;
            self.cover = None;
        }
        self.persist_playlist();
    }

    fn save_cfg(&mut self) {
        self.cfg.volume = self.volume;
        if let Err(e) = config::save(&self.cfg) {
            self.toasts.push(e);
        }
        self.cfg_dirty = false;
        self.last_cfg_save = Instant::now();
    }

    fn reset_edit_fields(&mut self) {
        self.edit_roots = self.cfg.roots.clone();
        self.edit_webdav = self.cfg.webdav.clone();
        self.edit_close_to_tray = self.cfg.close_to_tray;
        self.edit_update_mirror = self.cfg.update_mirror.clone();
        self.new_root.clear();
    }

    fn open_settings(&mut self, ui: &mut Ui<'_>) {
        self.set_lyric_full(false);
        self.reset_edit_fields();
        ui.open_dialog(DIALOG_SETTINGS);
    }

    fn cfg_save_now(&mut self) {
        self.cfg.volume = self.volume;
        self.cfg.lyric_font_size = self.lyric_font_size;
        if let Err(e) = config::save(&self.cfg) {
            self.toasts.push(e);
        }
        self.cfg_dirty = false;
        self.last_cfg_save = Instant::now();
    }

    // -----------------------------------------------------------------------
    // 满屏歌词

    fn set_lyric_full(&mut self, on: bool) {
        if self.lyric_full == on {
            return;
        }
        self.lyric_full = on;
        self.lyric_scroll_to = self.lyric_idx.or(Some(0));
    }

    fn toggle_lyric_full(&mut self) {
        self.set_lyric_full(!self.lyric_full);
    }

    fn adjust_lyric_font(&mut self, delta: f32) {
        let v = (self.lyric_font_size + delta).clamp(24.0, 120.0);
        if (v - self.lyric_font_size).abs() > 0.01 {
            self.lyric_font_size = v;
            self.cfg.lyric_font_size = v;
            self.cfg_dirty = true;
            self.lyric_scroll_to = self.lyric_idx.or(Some(0));
        }
    }

    // -----------------------------------------------------------------------
    // 在线升级

    fn wake_cb(&self) -> Option<Box<dyn Fn() + Send + Sync>> {
        self.ui_waker
            .clone()
            .map(|w| Box::new(move || w.wake()) as Box<dyn Fn() + Send + Sync>)
    }

    fn start_check_update(&mut self) {
        self.update_state = UpdateState::Checking;
        let tx = self.update_tx.clone();
        updater::spawn_check(self.cfg.update_mirror.clone(), tx, self.wake_cb());
    }

    fn start_download_update(&mut self, info: UpdateInfo) {
        self.update_state = UpdateState::Downloading {
            downloaded: 0,
            total: info.size,
        };
        let tx = self.update_tx.clone();
        updater::spawn_download_and_extract(info, tx, self.wake_cb());
    }

    fn drain_update_events(&mut self) {
        while let Ok(msg) = self.update_rx.try_recv() {
            match msg {
                UpdateProgress::Checking => self.update_state = UpdateState::Checking,
                UpdateProgress::CheckDone(Ok(CheckResult::UpToDate { current })) => {
                    self.update_state = UpdateState::UpToDate(current);
                }
                UpdateProgress::CheckDone(Ok(CheckResult::Available(info))) => {
                    self.update_state = UpdateState::Available(info);
                }
                UpdateProgress::CheckDone(Err(e)) | UpdateProgress::Error(e) => {
                    self.update_state = UpdateState::Error(e);
                }
                UpdateProgress::Downloading { downloaded, total } => {
                    self.update_state = UpdateState::Downloading { downloaded, total };
                }
                UpdateProgress::Extracting => self.update_state = UpdateState::Extracting,
                UpdateProgress::ReadyToApply(staging) => {
                    self.update_state = UpdateState::Applying;
                    match updater::launch_apply_and_restart(&staging) {
                        Ok(()) => self.allow_quit = true,
                        Err(e) => self.update_state = UpdateState::Error(e),
                    }
                }
            }
        }
    }

    fn seek_to(&mut self, target: f64) {
        if self.current.is_none() {
            return;
        }
        let dur = self.slider_dur.max(0.1);
        let target = target.clamp(0.0, dur);
        self.slider_pos = target;
        self.seek_pending = Some((target, Instant::now()));
        self.player.seek(target);
    }

    fn seek_rel(&mut self, delta: f64) {
        if self.current.is_none() {
            return;
        }
        let pos = self.player.snapshot().position;
        self.seek_to(pos + delta);
    }

    fn rand(&mut self) -> u64 {
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.rng = x;
        x
    }

    // -----------------------------------------------------------------------
    // 播放控制

    fn add_to_playlist(&mut self, li: usize) {
        let Some(track) = self.library.get(li) else {
            return;
        };
        let id = track.id;
        let title = track.title.clone();
        if self.playlist.contains(&id) {
            self.toasts.push(format!("已在播放列表中：{title}"));
            return;
        }
        self.playlist.push(id);
        self.persist_playlist();
        self.toasts.push(format!("已加入播放列表：{title}"));
    }

    fn play_now(&mut self, li: usize) {
        let Some(track) = self.library.get(li) else {
            return;
        };
        let id = track.id;
        if !self.playlist.contains(&id) {
            let pos = self
                .current
                .and_then(|c| self.playlist.iter().position(|x| *x == c))
                .map(|p| p + 1)
                .unwrap_or(self.playlist.len());
            let pos = pos.min(self.playlist.len());
            self.playlist.insert(pos, id);
            self.persist_playlist();
        }
        self.start_track(id);
    }

    fn start_track(&mut self, id: u64) {
        let Some(&idx) = self.lib_index.get(&id) else {
            return;
        };
        let track = self.library[idx].clone();
        self.current = Some(id);
        self.lyrics = None;
        self.lyric_idx = None;
        self.lyric_scroll_to = None;
        self.slider_pos = 0.0;
        self.slider_dur = track.duration.max(0.1);
        self.seek_pending = None;

        // 歌词
        self.lyrics_pending = None;
        match &track.lyrics {
            LyricsSource::Text(text) => {
                self.lyrics = Some(crate::lyrics::parse(text));
            }
            LyricsSource::Remote { url, auth } => {
                let url = url.clone();
                let auth = auth.clone();
                let tx = self.lyrics_tx.clone();
                self.lyrics_pending = Some(id);
                std::thread::spawn(move || {
                    let text = webdav::fetch_text(&url, auth.as_deref());
                    let _ = tx.send((id, text));
                });
            }
            LyricsSource::None => {}
        }

        // 封面
        self.cover_pending = None;
        if let Some(cached) = self.covers.get(&id).cloned() {
            self.cover = cached;
        } else if track.has_cover && matches!(track.source, SourceRef::Local(_)) {
            self.cover = None;
            self.cover_pending = Some(id);
            let tx = self.cover_tx.clone();
            let t = track.clone();
            std::thread::spawn(move || {
                let bmp = library::load_cover(&t);
                let _ = tx.send((id, bmp));
            });
        } else {
            self.cover = None;
        }

        // 播放目标：
        // - 本地文件：直接播放；
        // - WebDAV 曲目：先流式下载到本地缓存再播放（缓存命中则直接播放）。
        //   Media Foundation 的 HTTP 流在 FLAC 上拖动进度会报 DecodingError，本地文件则完全正常。
        match track.source {
            SourceRef::Local(_) => {
                self.dl_token += 1;
                self.dl = None;
                self.player.open(&track.path);
            }
            SourceRef::WebDav(wi) => {
                let cache_file = audio_cache_file(&track);
                let hit = std::fs::metadata(&cache_file)
                    .map(|m| m.is_file() && (track.size == 0 || m.len() == track.size))
                    .unwrap_or(false);
                if hit {
                    self.dl_token += 1;
                    self.dl = None;
                    touch_cache(&cache_file);
                    self.player.open(&cache_file.to_string_lossy());
                } else {
                    self.dl_token += 1;
                    let token = self.dl_token;
                    self.dl = Some(DlState {
                        token,
                        id,
                        got: 0,
                        total: (track.size > 0).then_some(track.size),
                    });
                    self.player.stop();
                    let auth = self
                        .cfg
                        .webdav
                        .get(wi)
                        .and_then(|w| webdav::auth_header(&w.username, &w.password));
                    let tx = self.dl_tx.clone();
                    let url = track.path.clone();
                    std::thread::spawn(move || {
                        let r = webdav::download_to_file(
                            &url,
                            auth.as_deref(),
                            &cache_file,
                            |got, total| {
                                let _ = tx.send(DlMsg::Progress {
                                    token,
                                    id,
                                    got,
                                    total,
                                });
                            },
                        );
                        let msg = match r {
                            Ok(()) => DlMsg::Done {
                                token,
                                id,
                                path: cache_file.to_string_lossy().to_string(),
                            },
                            Err(msg) => DlMsg::Failed { token, id, msg },
                        };
                        let _ = tx.send(msg);
                    });
                }
            }
        }
    }

    fn next_pos(&mut self, dir: i32) -> Option<usize> {
        let n = self.playlist.len();
        if n == 0 {
            return None;
        }
        let cur = self
            .current
            .and_then(|c| self.playlist.iter().position(|x| *x == c));
        match self.cfg.play_mode {
            PlayMode::Shuffle => {
                let mut r = (self.rand() % n as u64) as usize;
                if n > 1 && Some(r) == cur {
                    r = (r + 1) % n;
                }
                Some(r)
            }
            PlayMode::Sequential => match cur {
                Some(p) if dir > 0 => (p + 1 < n).then_some(p + 1),
                Some(p) => p.checked_sub(1),
                None => Some(if dir > 0 { 0 } else { n - 1 }),
            },
            // 列表循环 / 单曲循环的手动切歌都按列表循环处理
            _ => match cur {
                Some(p) => Some((p as i32 + dir).rem_euclid(n as i32) as usize),
                None => Some(if dir > 0 { 0 } else { n - 1 }),
            },
        }
    }

    fn handle_track_end(&mut self) {
        if self.cfg.play_mode == PlayMode::SingleLoop {
            if self.current.is_some() {
                self.seek_pending = None;
                self.slider_pos = 0.0;
                self.player.seek(0.0);
                self.player.play();
            }
            return;
        }
        if let Some(p) = self.next_pos(1)
            && let Some(&id) = self.playlist.get(p)
        {
            self.start_track(id);
        }
    }

    fn toggle_play(&mut self) {
        if self.current.is_none() {
            let id = self.playlist.first().copied().or_else(|| {
                self.filtered()
                    .first()
                    .and_then(|&i| self.library.get(i).map(|t| t.id))
            });
            if let Some(id) = id {
                if !self.playlist.contains(&id) {
                    self.playlist.push(id);
                    self.persist_playlist();
                }
                self.start_track(id);
            }
            return;
        }
        match self.player.snapshot().state {
            ST_PLAYING | ST_OPENING => self.player.pause(),
            ST_PAUSED => self.player.play(),
            ST_ENDED => {
                self.seek_pending = None;
                self.slider_pos = 0.0;
                self.player.seek(0.0);
                self.player.play();
            }
            _ => self.player.play(),
        }
    }

    fn prev_track(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        if self.current.is_some() && self.player.snapshot().position > 3.0 {
            self.seek_pending = Some((0.0, Instant::now()));
            self.slider_pos = 0.0;
            self.player.seek(0.0);
            return;
        }
        if let Some(p) = self.next_pos(-1)
            && let Some(&id) = self.playlist.get(p)
        {
            self.start_track(id);
        }
    }

    /// 直接切换到上一曲（不重启当前曲目）：满屏歌词、托盘菜单等“上一曲”语义更明确。
    fn prev_track_switch(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        if let Some(p) = self.next_pos(-1)
            && let Some(&id) = self.playlist.get(p)
        {
            self.start_track(id);
        }
    }

    fn next_track(&mut self) {
        if self.playlist.is_empty() {
            return;
        }
        if let Some(p) = self.next_pos(1)
            && let Some(&id) = self.playlist.get(p)
        {
            self.start_track(id);
        }
    }

    fn set_play_mode(&mut self, idx: usize) {
        if let Some(m) = PlayMode::ALL.get(idx).copied() {
            self.cfg.play_mode = m;
            self.play_mode_idx = idx;
            self.cfg_dirty = true;
        }
    }

    fn toggle_mute(&mut self) {
        if self.volume > 0.001 {
            self.last_volume = self.volume;
            self.volume = 0.0;
        } else {
            self.volume = if self.last_volume > 0.001 {
                self.last_volume
            } else {
                0.8
            };
        }
        self.player.set_volume(self.volume);
        self.cfg.volume = self.volume;
        self.cfg_dirty = true;
    }

    fn remove_from_playlist(&mut self, pos: usize) {
        if pos >= self.playlist.len() {
            return;
        }
        let removed = self.playlist.remove(pos);
        self.persist_playlist();
        if self.current == Some(removed) {
            self.player.stop();
            self.current = None;
            self.lyrics = None;
            self.lyric_idx = None;
            self.cover = None;
        }
    }

    fn clear_playlist(&mut self) {
        self.playlist.clear();
        self.persist_playlist();
    }

    // -----------------------------------------------------------------------
    // 每帧轮询后台结果与播放状态

    fn poll(&mut self, ui: &mut Ui<'_>) {
        // 扫描消息
        while let Ok(msg) = self.scan_rx.try_recv() {
            match msg {
                ScanMsg::Batch { generation, tracks } if generation == self.scan_token => {
                    for t in tracks {
                        let id = t.id;
                        if let Some(&old) = self.lib_index.get(&id) {
                            self.library[old] = t;
                        } else {
                            self.lib_index.insert(id, self.library.len());
                            self.library.push(t);
                        }
                    }
                    self.resolve_playlist();
                }
                ScanMsg::Progress {
                    generation,
                    done,
                    total,
                    label,
                } if generation == self.scan_token => {
                    self.scan_progress = (done, total, label);
                }
                ScanMsg::Note { generation, msg } if generation == self.scan_token => {
                    self.toasts.push(msg);
                }
                ScanMsg::Done { generation } if generation == self.scan_token => {
                    self.scanning = false;
                    self.finish_scan();
                }
                _ => {}
            }
        }

        // 封面结果
        while let Ok((id, bmp)) = self.cover_rx.try_recv() {
            if self.covers.len() > 60 {
                self.covers.clear();
            }
            if self.cover_pending == Some(id) {
                self.cover_pending = None;
                if self.current == Some(id) {
                    self.cover = bmp.clone();
                }
            }
            self.covers.insert(id, bmp);
        }

        // 远程歌词结果
        while let Ok((id, text)) = self.lyrics_rx.try_recv() {
            if self.lyrics_pending == Some(id) {
                self.lyrics_pending = None;
                if self.current == Some(id) {
                    self.lyrics = text.as_deref().map(crate::lyrics::parse);
                    self.lyric_idx = None;
                }
            }
        }

        // 远程曲目缓冲结果
        while let Ok(msg) = self.dl_rx.try_recv() {
            match msg {
                DlMsg::Progress {
                    token,
                    id,
                    got,
                    total,
                } => {
                    if let Some(dl) = &mut self.dl
                        && dl.token == token
                        && dl.id == id
                    {
                        dl.got = got;
                        dl.total = total;
                    }
                }
                DlMsg::Done { token, id, path } => {
                    if self.dl.as_ref().map(|d| (d.token, d.id)) == Some((token, id)) {
                        self.dl = None;
                        if self.current == Some(id) {
                            self.seek_pending = None;
                            self.player.open(&path);
                        }
                    }
                }
                DlMsg::Failed { token, id, msg } => {
                    if self.dl.as_ref().map(|d| (d.token, d.id)) == Some((token, id)) {
                        self.dl = None;
                        if self.current == Some(id) {
                            self.toasts.push(format!("远程曲目缓冲失败：{msg}"));
                        }
                    }
                }
            }
        }

        // 播放引擎
        let snap = self.player.snapshot();
        if let Some(err) = self.player.take_error() {
            self.toasts.push(format!("播放失败：{err}"));
        }
        if snap.state == ST_ENDED && self.last_play_state != ST_ENDED {
            self.handle_track_end();
        }
        self.last_play_state = snap.state;
        let snap = self.player.snapshot();

        if let Some((target, at)) = self.seek_pending {
            if at.elapsed() >= Duration::from_millis(900)
                || (snap.position - target).abs() < 0.9
                || snap.state == ST_ENDED
                || snap.state == ST_ERROR
            {
                self.seek_pending = None;
            }
        }
        if let Some(cur) = self.current
            && let Some(&i) = self.lib_index.get(&cur)
            && snap.duration > 0.5
            && (self.library[i].duration - snap.duration).abs() > 0.5
        {
            self.library[i].duration = snap.duration;
        }
        if snap.duration > 0.0 {
            self.slider_dur = snap.duration;
        }
        if self.seek_pending.is_none() && self.current.is_some() {
            let dur = self.slider_dur.max(0.1);
            self.slider_pos = snap.position.clamp(0.0, dur);
        }

        // 歌词当前行
        if let Some(ly) = &self.lyrics {
            let playing = matches!(snap.state, ST_PLAYING | ST_PAUSED | ST_OPENING | ST_ENDED);
            let idx = if ly.synced && self.current.is_some() && playing {
                ly.index_at(snap.position)
            } else {
                None
            };
            if idx != self.lyric_idx {
                self.lyric_idx = idx;
                if let Some(i) = idx {
                    self.lyric_scroll_to = Some(i);
                }
            }
        }

        // 防抖保存配置
        if self.cfg_dirty && self.last_cfg_save.elapsed() >= Duration::from_millis(800) {
            self.save_cfg();
        }

        // 定时重绘
        let active = self.scanning
            || matches!(snap.state, ST_OPENING | ST_PLAYING)
            || self.cover_pending.is_some()
            || self.lyrics_pending.is_some()
            || self.dl.is_some()
            || matches!(
                self.update_state,
                UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Extracting
            );
        if active {
            ui.request_repaint_after(Duration::from_millis(50));
        }
    }

    // -----------------------------------------------------------------------
    // 顶栏

    fn top_bar(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let is_max = ui.window_maximized();
        ui.row()
            .w_fill()
            .h(62)
            .pl(18)
            .pr(10)
            .gap(12)
            .items_center()
            .bg(t.surface)
            .border_b(1, t.border)
            .drag_window()
            .children(|ui| {
                ui.container(Style::row().gap(8).items_center()).children(|ui| {
                    ui.icon(IconName::Music).size(22).text_color(t.accent);
                    ui.text("DMusic").text_size(19).font_semibold();
                });
                ui.container(Style::row().w_fill().max_w(430)).children(|ui| {
                    ui.text_input(&mut self.query)
                        .w_fill()
                        .icon(IconName::Search)
                        .clearable()
                        .placeholder("搜索歌曲、歌手、专辑或文件名");
                });
                ui.select(&mut self.source_filter, &self.source_opts)
                    .w(196)
                    .tooltip("数据源");
                let count = self.filtered().len();
                ui.text(format!("{count} 首")).muted().text_sm();
                ui.spacer();
                if self.scanning {
                    ui.spinner();
                    let (done, total, label) = &self.scan_progress;
                    let txt = if *total > 0 {
                        format!("{label} {done}/{total}")
                    } else {
                        format!("{label} …")
                    };
                    ui.text(txt).muted().text_sm();
                }
                if ui
                    .button("刷新曲库")
                    .icon(IconName::Refresh)
                    .icon_only()
                    .ghost()
                    .tooltip("重新扫描本地文件夹与 WebDAV 库")
                    .clicked()
                {
                    self.start_scan();
                }
                if ui
                    .button("设置")
                    .icon(IconName::Settings)
                    .icon_only()
                    .ghost()
                    .tooltip("设置（本地文件夹 / WebDAV 库 / 更新）")
                    .clicked()
                {
                    self.open_settings(ui);
                }

                // 无边框窗口的自绘标题栏按钮
                ui.container(Style::row().w(1).h(20).bg(t.border)).children(|_| {});
                ui.row().gap(2).items_center().children(|ui| {
                    let (_, min_resp) = ui
                        .row()
                        .w(34)
                        .h(28)
                        .rounded(6.0)
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(t.background.mix(t.foreground, 0.09)))
                        .children_with_response(|ui| {
                            ui.icon(IconName::Minus).size(13).text_color(t.muted_foreground);
                        });
                    if min_resp.clicked() {
                        ui.minimize_window();
                    }

                    let (_, max_resp) = ui
                        .row()
                        .w(34)
                        .h(28)
                        .rounded(6.0)
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(t.background.mix(t.foreground, 0.09)))
                        .children_with_response(|ui| {
                            if is_max {
                                ui.icon(IconName::WindowRestore)
                                    .size(13)
                                    .text_color(t.muted_foreground);
                            } else {
                                ui.icon(IconName::WindowMaximize)
                                    .size(13)
                                    .text_color(t.muted_foreground);
                            }
                        });
                    if max_resp.clicked() {
                        ui.set_window_maximized(!is_max);
                    }

                    let (_, cls_resp) = ui
                        .row()
                        .w(36)
                        .h(28)
                        .rounded(6.0)
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(Color::hex(0xe81123)))
                        .children_with_response(|ui| {
                            ui.icon(IconName::Close).size(14).text_color(t.muted_foreground);
                        });
                    if cls_resp.clicked() {
                        ui.request_close();
                    }
                });
            });
    }

    // -----------------------------------------------------------------------
    // 左栏：曲库 / 搜索结果

    fn left_panel(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let visible = self.filtered();
        let stripe = t.background.mix(t.foreground, 0.03);
        let src_label = self
            .source_opts
            .iter()
            .find(|(v, _)| *v == self.source_filter)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| "曲库".into());

        ui.column()
            .w(348)
            .h_fill()
            .bg(t.surface)
            .border_r(1, t.border)
            .children(|ui| {
                ui.row()
                    .w_fill()
                    .px(16)
                    .py(10)
                    .gap(8)
                    .items_center()
                    .children(|ui| {
                        ui.text("曲库").font_semibold();
                        ui.text(format!("{} 首 · {}", visible.len(), src_label))
                            .muted()
                            .text_sm()
                            .truncate();
                    });

                if self.library.is_empty() {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .gap(10)
                        .px(24)
                        .children(|ui| {
                            if self.scanning {
                                ui.spinner();
                                ui.text("正在扫描曲库…").muted();
                                let (done, total, label) = &self.scan_progress;
                                if *total > 0 {
                                    ui.text(format!("{label} {done}/{total}")).muted().text_sm();
                                }
                            } else {
                                ui.icon(IconName::FolderOpen)
                                    .size(36)
                                    .text_color(t.muted_foreground);
                                ui.text("曲库是空的").muted();
                                ui.text("在设置中添加本地文件夹或 WebDAV 库")
                                    .muted()
                                    .text_sm()
                                    .text_align(Align::Center);
                                if ui.button("打开设置").primary().clicked() {
                                    self.open_settings(ui);
                                }
                            }
                        });
                } else if visible.is_empty() {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .gap(8)
                        .children(|ui| {
                            ui.icon(IconName::Search)
                                .size(30)
                                .text_color(t.muted_foreground);
                            ui.text("没有匹配的歌曲").muted();
                            if !self.query.is_empty() && ui.button("清空搜索").small().outline().clicked() {
                                self.query.clear();
                            }
                        });
                } else {
                    let mut click_play: Option<usize> = None;
                    let mut click_add: Option<usize> = None;
                    let current = self.current;
                    ui.list(visible.len()).row_height(58).fill().show(|ui, row| {
                        let li = visible[row];
                        let track = &self.library[li];
                        let is_cur = current == Some(track.id);
                        let bg = if is_cur {
                            t.background.mix(t.accent, 0.16)
                        } else if row % 2 == 1 {
                            stripe
                        } else {
                            t.surface
                        };
                        let num = format!("{}", row + 1);
                        let title = track.title.clone();
                        let sub = track.subtitle();
                        let fmt = track.format.clone();
                        let has_lyrics = !matches!(track.lyrics, LyricsSource::None);
                        let (plus_clicked, resp) = ui
                            .row()
                            .w_fill()
                            .h_fill()
                            .px(12)
                            .gap(10)
                            .items_center()
                            .bg(bg)
                            .hover(|s| s.bg(t.background.mix(t.foreground, 0.06)))
                            .children_with_response(|ui| {
                                ui.container(
                                    Style::row()
                                        .size(34, 34)
                                        .rounded(999.0)
                                        .items_center()
                                        .justify_center()
                                        .bg(if is_cur {
                                            t.accent
                                        } else {
                                            t.background.mix(t.foreground, 0.08)
                                        }),
                                )
                                .children(|ui| {
                                    if is_cur {
                                        ui.icon(IconName::Music)
                                            .size(16)
                                            .text_color(t.accent_foreground);
                                    } else {
                                        ui.text(num).text_sm().muted();
                                    }
                                });
                                ui.column()
                                    .fill()
                                    .gap(2)
                                    .justify_center()
                                    .children(|ui| {
                                        ui.text(title)
                                            .font_medium()
                                            .text_color(if is_cur { t.accent } else { t.foreground })
                                            .truncate()
                                            .w_fill();
                                        if !sub.is_empty() || has_lyrics {
                                            ui.row()
                                                .w_fill()
                                                .gap(5)
                                                .items_center()
                                                .children(|ui| {
                                                    if !sub.is_empty() {
                                                        ui.text(sub)
                                                            .text_sm()
                                                            .muted()
                                                            .truncate()
                                                            .w_fill();
                                                    }
                                                    if has_lyrics {
                                                        ui.container(
                                                            Style::row()
                                                                .px(4)
                                                                .py(0)
                                                                .rounded(3.0)
                                                                .bg(t.accent.alpha(0.18)),
                                                        )
                                                        .children(|ui| {
                                                            ui.text("词")
                                                                .text_size(9.5)
                                                                .font_medium()
                                                                .text_color(t.accent);
                                                        });
                                                    }
                                                });
                                        }
                                    });
                                ui.container(
                                    Style::row()
                                        .px(6)
                                        .py(2)
                                        .rounded(4.0)
                                        .bg(t.background.mix(t.foreground, 0.07)),
                                )
                                .children(|ui| {
                                    ui.text(fmt).text_sm().muted();
                                });
                                ui.button("加入播放列表")
                                    .icon(IconName::Plus)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("加入播放列表")
                                    .clicked()
                            });
                        if plus_clicked {
                            click_add = Some(li);
                        } else if resp.clicked() {
                            click_play = Some(li);
                        }
                    });
                    if let Some(li) = click_add {
                        self.add_to_playlist(li);
                    }
                    if let Some(li) = click_play {
                        self.play_now(li);
                    }
                }
            });
    }

    // -----------------------------------------------------------------------
    // 中栏：播放器

    fn center_panel(&mut self, ui: &mut Ui<'_>, h: f32) {
        let t = ui.theme();
        let bg_grad = Gradient::linear(160.0, Color::hex(0x1a1522), Color::hex(0x101014))
            .via(Color::hex(0x15131b));
        let cur: Option<Track> = self
            .current
            .and_then(|id| self.lib_index.get(&id))
            .and_then(|&i| self.library.get(i))
            .cloned();
        let src_label = cur.as_ref().map(|t| self.track_source_label(t)).unwrap_or_default();

        ui.column()
            .fill()
            .h_fill()
            .items_center()
            .px(28)
            .py(22)
            .gap(10)
            .bg_gradient(bg_grad)
            .children(|ui| {
                let cover_px = ((h - 470.0).clamp(140.0, 250.0)).floor();
                // 封面框
                let frame = Style::row()
                    .size(cover_px + 16.0, cover_px + 16.0)
                    .p(8.0)
                    .rounded(20)
                    .bg(t.background.mix(t.foreground, 0.05))
                    .border(1, t.border)
                    .shadow(24, 8, Color::hex(0).alpha(0.45));
                ui.container(frame)
                    .items_center()
                    .justify_center()
                    .children(|ui| {
                        let inner = Style::row().size(cover_px, cover_px).rounded(14);
                        ui.container(inner).overflow_hidden().children(|ui| {
                            if let Some(bmp) = &self.cover {
                                let (bw, bh) = bmp.size();
                                let (dw, dh) = fit_size(bw as f32, bh as f32, cover_px, cover_px);
                                ui.image(bmp).size(dw, dh);
                            } else {
                                ui.canvas(cover_px, cover_px).paint(|p| {
                                    let (w, hh) = p.size();
                                    let full = Rect::new(0.0, 0.0, w, hh);
                                    let accent = p.theme().accent;
                                    p.fill_gradient(
                                        full,
                                        0.0,
                                        GradientShape::Linear(140.0),
                                        &[
                                            ColorStop::new(
                                                accent.mix(Color::hex(0x2b1c2e), 0.55),
                                                0.0,
                                            ),
                                            ColorStop::new(Color::hex(0x1c1a2b), 0.55),
                                            ColorStop::new(Color::hex(0x16161f), 1.0),
                                        ],
                                    );
                                    let s = w * 0.30;
                                    p.icon(
                                        IconName::Music,
                                        Rect::new((w - s) / 2.0, (hh - s) / 2.0, s, s),
                                        t.foreground.alpha(0.55),
                                    );
                                });
                            }
                        });
                    });

                // 曲目信息
                match &cur {
                    Some(track) => {
                        ui.text(&track.title)
                            .text_size(23.0)
                            .font_semibold()
                            .truncate()
                            .w_fill()
                            .text_align(Align::Center);
                        let sub = track.subtitle();
                        if !sub.is_empty() {
                            ui.text(sub)
                                .muted()
                                .truncate()
                                .w_fill()
                                .text_align(Align::Center);
                        }
                        ui.row().gap(8).items_center().children(|ui| {
                            if !track.quality.is_empty() {
                                ui.container(
                                    Style::row()
                                        .px(9)
                                        .py(3)
                                        .rounded(999.0)
                                        .bg(t.background.mix(t.accent, 0.2)),
                                )
                                .children(|ui| {
                                    ui.text(&track.quality).text_sm().text_color(t.accent);
                                });
                            }
                            ui.container(
                                Style::row()
                                    .px(9)
                                    .py(3)
                                    .rounded(999.0)
                                    .bg(t.background.mix(t.foreground, 0.08)),
                            )
                            .children(|ui| {
                                ui.text(format!("{} · {}", track.format, src_label))
                                    .text_sm()
                                    .muted();
                            });
                        });
                        if let Some(dl) = &self.dl
                            && Some(dl.id) == self.current
                        {
                            let txt = match dl.total {
                                Some(t) if t > 0 => format!(
                                    "正在缓冲 {:.0}% · {} / {}",
                                    dl.got as f64 * 100.0 / t as f64,
                                    fmt_bytes(dl.got),
                                    fmt_bytes(t)
                                ),
                                _ => format!("正在缓冲 {}", fmt_bytes(dl.got)),
                            };
                            ui.text(txt).text_sm().text_color(t.accent);
                        }
                    }
                    None => {
                        ui.text("未在播放")
                            .text_size(23.0)
                            .font_semibold()
                            .muted();
                        ui.text("从左侧选择一首歌曲开始播放")
                            .muted()
                            .text_sm();
                    }
                }

                ui.spacer();

                // 进度条
                let dur = self.slider_dur.max(0.1);
                if self.slider_pos > dur {
                    self.slider_pos = dur;
                }
                let snap = self.player.snapshot();
                let total = if snap.duration > 0.0 {
                    snap.duration
                } else {
                    cur.as_ref().map(|t| t.duration).unwrap_or(0.0)
                };
                let has_track = self.current.is_some();
                ui.container(Style::row().w_fill().max_w(580).gap(10).items_center()).children(|ui| {
                    ui.text(fmt_time(self.slider_pos))
                        .text_sm()
                        .muted()
                        .mono()
                        .w(46)
                        .tabular_nums(true);
                    let s = ui
                        .slider(&mut self.slider_pos, 0.0..=dur)
                        .w_fill()
                        .tooltip("拖动调整进度");
                    if s.changed() && self.current.is_some() {
                        let target = self.slider_pos;
                        self.seek_pending = Some((target, Instant::now()));
                        self.player.seek(target);
                    }
                    ui.text(fmt_time(total))
                        .text_sm()
                        .muted()
                        .mono()
                        .w(46)
                        .tabular_nums(true);
                });

                // 控制区
                let state = snap.state;
                let is_playing = matches!(state, ST_PLAYING | ST_OPENING);
                ui.row().gap(14).items_center().children(|ui| {
                    let sel = ui
                        .select(&mut self.play_mode_idx, &MODE_OPTS)
                        .small()
                        .w(108)
                        .tooltip("播放模式");
                    if sel.changed() {
                        self.set_play_mode(self.play_mode_idx);
                    }
                    if ui
                        .button("上一曲")
                        .icon(IconName::SkipBack)
                        .icon_only()
                        .ghost()
                        .large()
                        .tooltip("上一曲")
                        .disabled(!has_track)
                        .clicked()
                    {
                        self.prev_track();
                    }

                    let (_, play_resp) = ui
                        .container(
                            Style::row()
                                .size(58, 58)
                                .rounded(999.0)
                                .bg(t.accent)
                                .items_center()
                                .justify_center()
                                .shadow(18, 6, t.accent.alpha(0.35)),
                        )
                        .hover(|s| s.bg(t.accent_hover))
                        .children_with_response(|ui| {
                            let icon = if is_playing {
                                IconName::Pause
                            } else {
                                IconName::Play
                            };
                            ui.icon(icon).size(26).text_color(t.accent_foreground);
                        });
                    if play_resp.clicked() {
                        self.toggle_play();
                    }

                    if ui
                        .button("下一曲")
                        .icon(IconName::SkipForward)
                        .icon_only()
                        .ghost()
                        .large()
                        .tooltip("下一曲")
                        .disabled(!has_track)
                        .clicked()
                    {
                        self.next_track();
                    }

                    let muted = self.volume <= 0.001;
                    let vol_icon = if muted {
                        IconName::VolumeOff
                    } else if self.volume > 0.55 {
                        IconName::VolumeHigh
                    } else {
                        IconName::Volume
                    };
                    if ui
                        .button("静音")
                        .icon(vol_icon)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip(if muted { "取消静音" } else { "静音" })
                        .clicked()
                    {
                        self.toggle_mute();
                    }
                    let v = ui.slider(&mut self.volume, 0.0..=1.0).w(100);
                    if v.changed() {
                        if self.volume > 0.0 {
                            self.last_volume = self.volume;
                        }
                        self.player.set_volume(self.volume);
                        self.cfg.volume = self.volume;
                        self.cfg_dirty = true;
                    }
                });

                if let Some(track) = &cur {
                    ui.text(format!("{src_label} · {}", track.file_name))
                        .text_sm()
                        .muted()
                        .truncate()
                        .w_fill()
                        .text_align(Align::Center);
                }
            });
    }

    // -----------------------------------------------------------------------
    // 右栏：播放列表 + 歌词

    fn right_panel(&mut self, ui: &mut Ui<'_>, h: f32) {
        let t = ui.theme();
        let stripe = t.background.mix(t.foreground, 0.03);
        let pl_h = (h * 0.36).clamp(150.0, 320.0);

        ui.column()
            .w(348)
            .h_fill()
            .bg(t.surface)
            .border_l(1, t.border)
            .children(|ui| {
                // 播放列表头
                let mut clear_clicked = false;
                ui.row()
                    .w_fill()
                    .px(16)
                    .py(10)
                    .gap(8)
                    .items_center()
                    .children(|ui| {
                        ui.text("播放列表").font_semibold();
                        ui.text(format!("{} 首", self.playlist.len()))
                            .muted()
                            .text_sm();
                        ui.spacer();
                        clear_clicked = ui
                            .button("清空播放列表")
                            .icon(IconName::Trash)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("清空播放列表")
                            .disabled(self.playlist.is_empty())
                            .clicked();
                    });
                if clear_clicked {
                    self.clear_playlist();
                }

                if self.playlist.is_empty() {
                    ui.container(
                        Style::row()
                            .w_fill()
                            .h(pl_h)
                            .items_center()
                            .justify_center(),
                    )
                    .children(|ui| {
                        ui.text("播放列表是空的 · 点击左侧歌曲开始播放")
                            .muted()
                            .text_sm();
                    });
                } else {
                    let mut play_pos: Option<usize> = None;
                    let mut remove_pos: Option<usize> = None;
                    let current = self.current;
                    let pl_len = self.playlist.len();
                    ui.list(pl_len).row_height(50).h(pl_h).show(|ui, pos| {
                        let id = self.playlist[pos];
                        let Some(&li) = self.lib_index.get(&id) else {
                            return;
                        };
                        let track = &self.library[li];
                        let is_cur = current == Some(id);
                        let bg = if is_cur {
                            t.background.mix(t.accent, 0.16)
                        } else if pos % 2 == 1 {
                            stripe
                        } else {
                            t.surface
                        };
                        let title = track.title.clone();
                        let sub = track.artist.clone();
                        let (rm, resp) = ui
                            .row()
                            .w_fill()
                            .h_fill()
                            .px(12)
                            .gap(8)
                            .items_center()
                            .bg(bg)
                            .hover(|s| s.bg(t.background.mix(t.foreground, 0.06)))
                            .children_with_response(|ui| {
                                if is_cur {
                                    ui.icon(IconName::Music).size(16).text_color(t.accent);
                                } else {
                                    ui.text(format!("{}", pos + 1)).muted().text_sm().w(18);
                                }
                                ui.column().fill().gap(0).justify_center().children(|ui| {
                                    ui.text(title)
                                        .text_sm()
                                        .font_medium()
                                        .text_color(if is_cur { t.accent } else { t.foreground })
                                        .truncate()
                                        .w_fill();
                                    if !sub.is_empty() {
                                        ui.text(sub).text_sm().muted().truncate().w_fill();
                                    }
                                });
                                ui.button("从播放列表移除")
                                    .icon(IconName::Close)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .clicked()
                            });
                        if rm {
                            remove_pos = Some(pos);
                        } else if resp.clicked() {
                            play_pos = Some(pos);
                        }
                    });
                    if let Some(p) = remove_pos {
                        self.remove_from_playlist(p);
                    } else if let Some(p) = play_pos {
                        if let Some(&id) = self.playlist.get(p) {
                            self.start_track(id);
                        }
                    }
                }

                ui.separator();

                // 歌词头
                let mut open_full = false;
                ui.row()
                    .w_fill()
                    .px(16)
                    .py(8)
                    .gap(8)
                    .items_center()
                    .children(|ui| {
                        ui.text("歌词").font_semibold();
                        if self.lyrics_pending.is_some() {
                            ui.spinner();
                            ui.text("正在加载歌词…").muted().text_sm();
                        } else if let Some(l) = &self.lyrics
                            && !l.synced
                            && !l.lines.is_empty()
                        {
                            ui.text("未同步").muted().text_sm();
                        }
                        ui.spacer();
                        open_full = ui
                            .button("满屏歌词")
                            .icon(IconName::Expand)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("满屏歌词（F11）")
                            .clicked();
                    });
                if open_full {
                    self.set_lyric_full(true);
                }

                // 歌词体（上下等量留白，使高亮行始终居中）
                let n = self.lyrics.as_ref().map(|l| l.lines.len()).unwrap_or(0);
                if n == 0 {
                    ui.column()
                        .fill()
                        .items_center()
                        .justify_center()
                        .gap(6)
                        .children(|ui| {
                            if self.current.is_none() {
                                ui.text("选择歌曲后在这里显示歌词").muted().text_sm();
                            } else if self.lyrics_pending.is_none() {
                                ui.icon(IconName::MusicNote)
                                    .size(26)
                                    .text_color(t.muted_foreground);
                                ui.text("暂无歌词").muted();
                                ui.text("将同名 .lrc 文件放在歌曲旁边即可显示")
                                    .muted()
                                    .text_sm();
                            }
                        });
                } else {
                    let cur = self.lyric_idx;
                    let synced = self.lyrics.as_ref().map(|l| l.synced).unwrap_or(false);
                    let row_h = 36.0_f32;
                    let pad = self.lyric_pad_h;
                    let mut seek_to: Option<f64> = None;
                    let (_, resp) = ui
                        .scroll()
                        .w_fill()
                        .h_fill()
                        .children_with_response(|ui| {
                            if pad > 0.0 {
                                ui.container(Style::column().w_fill().h(pad))
                                    .children(|_| {});
                            }
                            for i in 0..n {
                                let (text, time) = {
                                    let l = &self.lyrics.as_ref().unwrap().lines[i];
                                    (l.text.clone(), l.time)
                                };
                                let active = cur == Some(i);
                                let color = if active {
                                    t.accent
                                } else if synced {
                                    t.muted_foreground
                                } else {
                                    t.foreground.alpha(0.85)
                                };
                                let (_, row_resp) = ui
                                    .row()
                                    .w_fill()
                                    .h(row_h)
                                    .px(16)
                                    .items_center()
                                    .justify_center()
                                    .children_with_response(|ui| {
                                        let el = ui
                                            .text(text)
                                            .text_align(Align::Center)
                                            .truncate()
                                            .text_color(color)
                                            .w_fill();
                                        if active {
                                            el.font_semibold();
                                        } else {
                                            el.text_size(13.0);
                                        }
                                    });
                                if row_resp.clicked() && synced {
                                    seek_to = Some(time);
                                }
                            }
                            if pad > 0.0 {
                                ui.container(Style::column().w_fill().h(pad))
                                    .children(|_| {});
                            }
                        });
                    if let Some(m) = ui.scroll_metrics(&resp) {
                        self.lyric_pad_h = ((m.viewport - row_h) / 2.0).max(0.0);
                        if synced
                            && let Some(i) = cur
                        {
                            ui.set_scroll_offset(&resp, i as f32 * row_h);
                        }
                    }
                    if let Some(t) = seek_to {
                        self.seek_to(t);
                    }
                }
            });
    }

    // -----------------------------------------------------------------------
    // 满屏歌词

    fn fullscreen_lyrics(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let font = self.lyric_font_size;
        let row_h = (font * 1.55).max(56.0);
        let snap = self.player.snapshot();
        let is_playing = matches!(snap.state, ST_PLAYING | ST_OPENING);
        let cur_track: Option<Track> = self
            .current
            .and_then(|id| self.lib_index.get(&id))
            .and_then(|&i| self.library.get(i))
            .cloned();
        let has_track = self.current.is_some();
        let dur = self.slider_dur.max(0.1);
        let total = if snap.duration > 0.0 {
            snap.duration
        } else {
            cur_track.as_ref().map(|t| t.duration).unwrap_or(0.0)
        };

        let bg = Gradient::linear(180.0, Color::hex(0x1b1426), Color::hex(0x0b0a10))
            .via(Color::hex(0x120f1b));

        let mut seek_to: Option<f64> = None;
        let mut do_prev = false;
        let mut do_next = false;
        let mut do_toggle = false;
        let mut do_exit = false;
        let mut font_delta = 0.0_f32;

        ui.column().fill().bg_gradient(bg).children(|ui| {
            // 顶栏（可拖动窗口）
            ui.row()
                .w_fill()
                .h(68)
                .px(36)
                .gap(14)
                .items_center()
                .drag_window()
                .children(|ui| {
                    ui.container(
                        Style::row()
                            .size(36, 36)
                            .rounded(10.0)
                            .bg(t.background.mix(t.accent, 0.22))
                            .items_center()
                            .justify_center(),
                    )
                    .children(|ui| {
                        ui.icon(IconName::Music).size(18).text_color(t.accent);
                    });
                    ui.column().min_w(0).gap(1).children(|ui| {
                        if let Some(tr) = &cur_track {
                            ui.text(&tr.title).text_size(19.0).font_semibold().truncate();
                            let sub = tr.subtitle();
                            if !sub.is_empty() {
                                ui.text(sub).text_sm().muted().truncate();
                            }
                        } else {
                            ui.text("未在播放").text_size(19.0).font_semibold().muted();
                        }
                    });
                    ui.spacer();
                    if ui
                        .button("减小字号")
                        .icon(IconName::Minus)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("减小歌词字号")
                        .clicked()
                    {
                        font_delta -= 4.0;
                    }
                    ui.text(format!("{:.0}", font))
                        .text_sm()
                        .muted()
                        .w(34)
                        .text_align(Align::Center)
                        .tabular_nums(true);
                    if ui
                        .button("增大字号")
                        .icon(IconName::Plus)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("增大歌词字号")
                        .clicked()
                    {
                        font_delta += 4.0;
                    }
                    if ui
                        .button("退出满屏")
                        .icon(IconName::Shrink)
                        .outline()
                        .small()
                        .tooltip("退出满屏歌词（Esc / F11）")
                        .clicked()
                    {
                        do_exit = true;
                    }
                });

            // 歌词区（高亮行居中）
            let n = self.lyrics.as_ref().map(|l| l.lines.len()).unwrap_or(0);
            if n == 0 {
                ui.column()
                    .fill()
                    .items_center()
                    .justify_center()
                    .gap(12)
                    .children(|ui| {
                        ui.icon(IconName::MusicNote)
                            .size(46)
                            .text_color(t.muted_foreground);
                        ui.text(if self.current.is_none() {
                            "选择歌曲后在这里显示歌词"
                        } else if self.lyrics_pending.is_some() {
                            "正在加载歌词…"
                        } else {
                            "暂无歌词"
                        })
                        .text_size(20.0)
                        .muted();
                    });
            } else {
                let synced = self.lyrics.as_ref().map(|l| l.synced).unwrap_or(false);
                let cur_idx = self.lyric_idx;
                let pad = self.lyric_pad_full;
                let active_font = font;
                let other_font = (font * 0.72).max(18.0);
                let (_, resp) = ui
                    .scroll()
                    .w_fill()
                    .h_fill()
                    .children_with_response(|ui| {
                        if pad > 0.0 {
                            ui.container(Style::column().w_fill().h(pad))
                                .children(|_| {});
                        }
                        for i in 0..n {
                            let (text, time) = {
                                let l = &self.lyrics.as_ref().unwrap().lines[i];
                                (l.text.clone(), l.time)
                            };
                            let active = cur_idx == Some(i);
                            let color = if active {
                                t.accent
                            } else if synced {
                                t.muted_foreground.alpha(0.62)
                            } else {
                                t.foreground.alpha(0.8)
                            };
                            let (_, row_resp) = ui
                                .row()
                                .w_fill()
                                .h(row_h)
                                .px(70)
                                .items_center()
                                .justify_center()
                                .children_with_response(|ui| {
                                    let el = ui
                                        .text(text)
                                        .text_align(Align::Center)
                                        .truncate()
                                        .text_color(color)
                                        .w_fill()
                                        .text_size(if active {
                                            active_font
                                        } else {
                                            other_font
                                        });
                                    if active {
                                        el.font_semibold();
                                    }
                                });
                            if row_resp.clicked() && synced {
                                seek_to = Some(time);
                            }
                        }
                        if pad > 0.0 {
                            ui.container(Style::column().w_fill().h(pad))
                                .children(|_| {});
                        }
                    });
                if let Some(m) = ui.scroll_metrics(&resp) {
                    self.lyric_pad_full = ((m.viewport - row_h) / 2.0).max(0.0);
                    if synced
                        && let Some(i) = cur_idx
                    {
                        ui.set_scroll_offset(&resp, i as f32 * row_h);
                    }
                }
            }

            // 底部进度与控制
            ui.column()
                .w_fill()
                .px(70)
                .pt(6)
                .pb(24)
                .gap(14)
                .items_center()
                .children(|ui| {
                    ui.row()
                        .w_fill()
                        .max_w(860)
                        .gap(12)
                        .items_center()
                        .children(|ui| {
                            ui.text(fmt_time(self.slider_pos))
                                .text_sm()
                                .muted()
                                .mono()
                                .w(50)
                                .tabular_nums(true);
                            let s = ui
                                .slider(&mut self.slider_pos, 0.0..=dur)
                                .w_fill()
                                .tooltip("拖动调整进度");
                            if s.changed() && self.current.is_some() {
                                let target = self.slider_pos;
                                self.seek_pending = Some((target, Instant::now()));
                                self.player.seek(target);
                            }
                            ui.text(fmt_time(total))
                                .text_sm()
                                .muted()
                                .mono()
                                .w(50)
                                .tabular_nums(true);
                        });
                    ui.row().gap(26).items_center().children(|ui| {
                        if ui
                            .button("上一曲")
                            .icon(IconName::SkipBack)
                            .icon_only()
                            .ghost()
                            .large()
                            .tooltip("上一曲（↑）")
                            .disabled(!has_track)
                            .clicked()
                        {
                            do_prev = true;
                        }
                        let (_, play_resp) = ui
                            .container(
                                Style::row()
                                    .size(60, 60)
                                    .rounded(999.0)
                                    .bg(t.accent)
                                    .items_center()
                                    .justify_center()
                                    .shadow(18, 6, t.accent.alpha(0.35)),
                            )
                            .hover(|s| s.bg(t.accent_hover))
                            .children_with_response(|ui| {
                                let icon = if is_playing {
                                    IconName::Pause
                                } else {
                                    IconName::Play
                                };
                                ui.icon(icon).size(26).text_color(t.accent_foreground);
                            });
                        if play_resp.clicked() {
                            do_toggle = true;
                        }
                        if ui
                            .button("下一曲")
                            .icon(IconName::SkipForward)
                            .icon_only()
                            .ghost()
                            .large()
                            .tooltip("下一曲（↓）")
                            .disabled(!has_track)
                            .clicked()
                        {
                            do_next = true;
                        }
                    });
                    ui.text(
                        "点击歌词跳转 · Space 播放/暂停 · ←/→ 快退/快进 5 秒 · ↑/↓ 切歌 · Esc 退出满屏",
                    )
                    .text_sm()
                    .text_color(t.muted_foreground.alpha(0.7));
                });
        });

        if do_exit {
            self.set_lyric_full(false);
        }
        if do_prev {
            self.prev_track_switch();
        }
        if do_next {
            self.next_track();
        }
        if do_toggle {
            self.toggle_play();
        }
        if font_delta != 0.0 {
            self.adjust_lyric_font(font_delta);
        }
        if let Some(t) = seek_to {
            self.seek_to(t);
        }
    }

    // -----------------------------------------------------------------------
    // 设置弹窗

    fn settings_dialog(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let card_bg = t.background.mix(t.foreground, 0.04);
        let muted_fg = t.muted_foreground;
        let mut save = false;
        let mut cancel = false;
        let mut pick_folder = false;
        let mut add_root: Option<String> = None;
        let mut remove_root: Option<usize> = None;
        let mut add_webdav = false;
        let mut remove_webdav: Option<usize> = None;
        let mut do_check = false;
        let mut do_download: Option<UpdateInfo> = None;

        ui.dialog(DIALOG_SETTINGS)
            .title("设置")
            .w(620)
            .children(|ui| {
                // 本地文件夹
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("本地文件夹").font_semibold();
                    ui.spacer();
                    if ui
                        .button("选择文件夹…")
                        .icon(IconName::FolderOpen)
                        .outline()
                        .small()
                        .clicked()
                    {
                        pick_folder = true;
                    }
                });
                if self.edit_roots.is_empty() {
                    ui.text("尚未添加本地文件夹").muted().text_sm();
                } else {
                    ui.scroll().w_fill().max_h(128).gap(4).children(|ui| {
                        for (i, root) in self.edit_roots.iter().enumerate() {
                            ui.row()
                                .w_fill()
                                .gap(8)
                                .items_center()
                                .px(10)
                                .py(6)
                                .rounded(8.0)
                                .bg(card_bg)
                                .children(|ui| {
                                    ui.icon(IconName::Folder)
                                        .size(16)
                                        .text_color(muted_fg);
                                    ui.text(root.clone()).text_sm().truncate().w_fill();
                                    if ui
                                        .button("移除文件夹")
                                        .icon(IconName::Close)
                                        .icon_only()
                                        .ghost()
                                        .small()
                                        .tooltip("移除")
                                        .clicked()
                                    {
                                        remove_root = Some(i);
                                    }
                                });
                        }
                    });
                }
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text_input(&mut self.new_root)
                        .placeholder("或直接粘贴文件夹路径，如 D:\\Music")
                        .w_fill();
                    if ui
                        .button("添加")
                        .icon(IconName::Plus)
                        .outline()
                        .small()
                        .disabled(self.new_root.trim().is_empty())
                        .clicked()
                    {
                        add_root = Some(self.new_root.trim().to_string());
                    }
                });

                ui.separator();

                // WebDAV
                ui.row().w_fill().items_center().children(|ui| {
                    ui.text("WebDAV 库").font_semibold();
                    ui.spacer();
                    add_webdav = ui
                        .button("添加 WebDAV")
                        .icon(IconName::Plus)
                        .outline()
                        .small()
                        .clicked();
                });
                if self.edit_webdav.is_empty() {
                    ui.text("尚未添加 WebDAV 库（如 AList 的 /dav 地址）")
                        .muted()
                        .text_sm();
                }
                ui.scroll().w_fill().max_h(170).gap(8).children(|ui| {
                    for i in 0..self.edit_webdav.len() {
                        let w = &mut self.edit_webdav[i];
                        ui.container(
                            Style::column()
                                .w_fill()
                                .gap(6)
                                .p(10)
                                .rounded(8.0)
                                .bg(card_bg),
                        )
                        .children(|ui| {
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                ui.text(format!("库 {}", i + 1)).text_sm().muted();
                                ui.spacer();
                                if ui
                                    .button("删除此库")
                                    .icon(IconName::Trash)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("删除此库")
                                    .clicked()
                                {
                                    remove_webdav = Some(i);
                                }
                            });
                            ui.text_input(&mut w.name)
                                .placeholder("名称（显示用，可留空）")
                                .w_fill();
                            ui.text_input(&mut w.url)
                                .placeholder("地址，例如 http://192.168.1.10:5244/dav/")
                                .w_fill();
                            ui.row().w_fill().gap(8).children(|ui| {
                                ui.text_input(&mut w.username)
                                    .placeholder("用户名")
                                    .w_fill();
                                ui.text_input(&mut w.password)
                                    .placeholder("密码")
                                    .password()
                                    .revealable()
                                    .w_fill();
                            });
                        });
                    }
                });
                ui.text("配置保存在程序同目录的 config.json 中（密码为明文）。")
                    .muted()
                    .text_sm();

                ui.separator();

                // 行为
                ui.checkbox(
                    &mut self.edit_close_to_tray,
                    "关闭主窗口时最小化到托盘（音乐继续播放）",
                );

                ui.separator();

                // 版本与更新
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("版本与更新").font_semibold();
                    ui.text(format!("DMusic v{}", updater::current_version()))
                        .muted()
                        .text_sm();
                    ui.spacer();
                    let mirror_opts: Vec<(String, &'static str)> = updater::MIRROR_PRESETS
                        .iter()
                        .map(|(v, l)| (v.to_string(), *l))
                        .collect();
                    ui.select(&mut self.edit_update_mirror, &mirror_opts)
                        .small()
                        .w(190)
                        .tooltip("更新下载镜像源");
                });

                let has_update = matches!(self.update_state, UpdateState::Available(_));
                let busy = matches!(
                    self.update_state,
                    UpdateState::Checking
                        | UpdateState::Downloading { .. }
                        | UpdateState::Extracting
                        | UpdateState::Applying
                );
                let status = match &self.update_state {
                    UpdateState::Idle => "尚未检查更新".to_string(),
                    UpdateState::Checking => "正在检查更新…".to_string(),
                    UpdateState::UpToDate(v) => format!("已是最新版本（v{v}）"),
                    UpdateState::Available(info) => {
                        let notes = info.notes.trim();
                        if notes.is_empty() {
                            format!("发现新版本 v{}", info.latest)
                        } else {
                            format!("发现新版本 v{}：{}", info.latest, notes)
                        }
                    }
                    UpdateState::Downloading { downloaded, total } => {
                        if *total > 0 {
                            format!(
                                "正在下载更新 {:.0}% · {} / {}",
                                *downloaded as f64 * 100.0 / *total as f64,
                                fmt_bytes(*downloaded),
                                fmt_bytes(*total)
                            )
                        } else {
                            format!("正在下载更新 {}", fmt_bytes(*downloaded))
                        }
                    }
                    UpdateState::Extracting => "正在解压并校验更新包…".to_string(),
                    UpdateState::Applying => "正在应用更新并重启…".to_string(),
                    UpdateState::Error(e) => e.clone(),
                };
                let is_err = matches!(self.update_state, UpdateState::Error(_));
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(status)
                        .text_sm()
                        .truncate()
                        .w_fill()
                        .text_color(if is_err { t.accent } else { t.muted_foreground });
                    if has_update
                        && ui
                            .button("下载并更新")
                            .icon(IconName::Download)
                            .primary()
                            .small()
                            .clicked()
                        && let UpdateState::Available(info) = &self.update_state
                    {
                        do_download = Some(info.clone());
                    }
                    if ui
                        .button("检查更新")
                        .icon(IconName::Refresh)
                        .outline()
                        .small()
                        .disabled(busy)
                        .clicked()
                    {
                        do_check = true;
                    }
                });

                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        cancel = true;
                    }
                    if ui.button("保存并重新扫描").primary().clicked() {
                        save = true;
                    }
                });
            });

        if pick_folder {
            ui.show_file_dialog(DIALOG_PICK_ROOT, FileDialog::open_folder().title("选择音乐文件夹"));
        }
        if let Some(picked) = ui
            .file_dialog_result(DIALOG_PICK_ROOT)
            .and_then(|p| p.first().cloned())
        {
            let s = picked.to_string_lossy().to_string();
            if !self.edit_roots.contains(&s) {
                self.edit_roots.push(s);
            }
        }
        if let Some(s) = add_root {
            let s = s.trim().trim_matches('"').to_string();
            if !s.is_empty() && !self.edit_roots.contains(&s) {
                self.edit_roots.push(s);
            }
            self.new_root.clear();
        }
        if let Some(i) = remove_root
            && i < self.edit_roots.len()
        {
            self.edit_roots.remove(i);
        }
        if add_webdav {
            self.edit_webdav.push(WebdavConfig::default());
        }
        if let Some(i) = remove_webdav
            && i < self.edit_webdav.len()
        {
            self.edit_webdav.remove(i);
        }

        if do_check {
            self.cfg.update_mirror = self.edit_update_mirror.trim().to_string();
            self.cfg_dirty = true;
            self.start_check_update();
        }
        if let Some(info) = do_download {
            self.start_download_update(info);
        }

        if cancel {
            ui.close_dialog(DIALOG_SETTINGS);
        }
        if save {
            let mut roots: Vec<String> = Vec::new();
            for r in &self.edit_roots {
                let r = config::normalize_local_path(r);
                if !r.is_empty() && !roots.contains(&r) {
                    roots.push(r);
                }
            }
            let mut webdav: Vec<WebdavConfig> = Vec::new();
            for w in &self.edit_webdav {
                let url = w.url.trim().to_string();
                if url.is_empty() {
                    continue;
                }
                let entry = WebdavConfig {
                    name: w.name.trim().to_string(),
                    url,
                    username: w.username.trim().to_string(),
                    password: w.password.clone(),
                };
                if !webdav.contains(&entry) {
                    webdav.push(entry);
                }
            }
            self.persist_playlist();
            let changed = roots != self.cfg.roots || webdav != self.cfg.webdav;
            self.cfg.roots = roots;
            self.cfg.webdav = webdav;
            self.cfg.close_to_tray = self.edit_close_to_tray;
            self.cfg.update_mirror = self.edit_update_mirror.trim().to_string();
            self.cfg.lyric_font_size = self.lyric_font_size;
            self.save_cfg();
            self.rebuild_sources();
            ui.close_dialog(DIALOG_SETTINGS);
            if changed {
                self.start_scan();
                self.toasts.push("设置已保存，正在重新扫描曲库".into());
            } else {
                self.toasts.push("设置已保存".into());
            }
        }
    }
}

impl App for DMusic {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        self.poll(ui);

        // 全局快捷键：F11 切换满屏歌词；满屏下支持快捷控制。
        // 用 take_key 先于控件消费，避免焦点按钮/输入框抢走 Space、方向键等。
        if ui.take_key(Key::F11) {
            self.toggle_lyric_full();
        }
        if self.lyric_full {
            if ui.take_key(Key::Escape) {
                self.set_lyric_full(false);
            }
            if ui.take_key(Key::Space) {
                self.toggle_play();
            }
            if ui.take_key(Key::Left) {
                self.seek_rel(-5.0);
            }
            if ui.take_key(Key::Right) {
                self.seek_rel(5.0);
            }
            if ui.take_key(Key::Up) {
                self.prev_track_switch();
            }
            if ui.take_key(Key::Down) {
                self.next_track();
            }
        }

        if self.pending_open_settings {
            self.pending_open_settings = false;
            self.set_lyric_full(false);
            self.reset_edit_fields();
            ui.open_dialog(DIALOG_SETTINGS);
        }

        // 仅在状态变化时切换窗口全屏
        if self.lyric_full != self.fullscreen_applied {
            ui.set_fullscreen(self.lyric_full);
            self.fullscreen_applied = self.lyric_full;
            ui.request_repaint();
        }

        if self.lyric_full {
            self.fullscreen_lyrics(ui);
        } else {
            let (_, h) = ui.window_size();
            let t = ui.theme();
            let bg = t.background;
            ui.column().fill().bg(bg).children(|ui| {
                self.top_bar(ui);
                ui.row().w_fill().h_fill().children(|ui| {
                    self.left_panel(ui);
                    self.center_panel(ui, h);
                    self.right_panel(ui, h);
                });
            });
        }
        self.settings_dialog(ui);

        let toasts = std::mem::take(&mut self.toasts);
        for msg in toasts {
            ui.toast(msg);
        }

        // 本帧内由快捷键/托盘触发的状态变化（如恢复播放、切歌）也保证下一帧刷新。
        let snap = self.player.snapshot();
        if matches!(snap.state, ST_OPENING | ST_PLAYING) {
            ui.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.ui_waker.is_none() {
            let w = app.waker();
            self.player.set_waker(w.clone());
            self.ui_waker = Some(w);
        }
        #[cfg(windows)]
        if self.tray.is_none() {
            let (tx, rx) = channel();
            self.tray = Some(win::init_tray_and_wake(tx, app.waker()));
            self.tray_rx = Some(rx);
            win::apply_main_window_corners();
        }

        self.drain_update_events();

        if self.hide_requested {
            self.hide_requested = false;
            app.hide_window(Window::MAIN);
        }

        #[cfg(windows)]
        {
            let mut events = Vec::new();
            if let Some(rx) = &self.tray_rx {
                while let Ok(ev) = rx.try_recv() {
                    events.push(ev);
                }
            }
            for ev in events {
                match ev {
                    TrayEvent::Show => app.focus_window(Window::MAIN),
                    TrayEvent::Toggle => {
                        if app.is_window_visible(Window::MAIN)
                            && !app.is_window_minimized(Window::MAIN)
                        {
                            app.hide_window(Window::MAIN);
                        } else {
                            app.focus_window(Window::MAIN);
                        }
                    }
                    TrayEvent::PlayPause => self.toggle_play(),
                    TrayEvent::Prev => self.prev_track_switch(),
                    TrayEvent::Next => self.next_track(),
                    TrayEvent::Fullscreen => {
                        app.focus_window(Window::MAIN);
                        self.set_lyric_full(true);
                    }
                    TrayEvent::Settings => {
                        app.focus_window(Window::MAIN);
                        self.pending_open_settings = true;
                    }
                    TrayEvent::CheckUpdate => {
                        app.focus_window(Window::MAIN);
                        self.pending_open_settings = true;
                        self.start_check_update();
                    }
                    TrayEvent::Quit => self.allow_quit = true,
                }
            }
        }

        // 主窗口真正关闭（非隐藏到托盘）或托盘菜单“退出”后结束进程。
        if self.allow_quit || app.windows().is_empty() {
            self.allow_quit = true;
            self.cfg_save_now();
            self.tray.take();
            app.quit();
        }
    }

    fn close_requested(&mut self, _window: Window) -> bool {
        if self.allow_quit || !self.cfg.close_to_tray {
            self.allow_quit = true;
            self.cfg_save_now();
            self.tray.take();
            true
        } else {
            self.cfg_save_now();
            self.hide_requested = true;
            if let Some(w) = &self.ui_waker {
                w.wake();
            }
            false
        }
    }
}

fn fit_size(w: f32, h: f32, max_w: f32, max_h: f32) -> (f32, f32) {
    if w <= 0.0 || h <= 0.0 {
        return (max_w, max_h);
    }
    let scale = (max_w / w).min(max_h / h);
    ((w * scale).round().max(1.0), (h * scale).round().max(1.0))
}

fn fmt_time(secs: f64) -> String {
    let s = if secs.is_finite() && secs > 0.0 {
        secs as u64
    } else {
        0
    };
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s % 3600) / 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

fn seed() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15)
        | 1
}

fn fmt_bytes(n: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    if n as f64 >= MB {
        format!("{:.1} MB", n as f64 / MB)
    } else {
        format!("{:.0} KB", n as f64 / 1024.0)
    }
}

/// 远程曲目的本地缓存文件路径（以曲目 id + 原扩展名命名）。
fn audio_cache_file(track: &Track) -> PathBuf {
    let ext = Path::new(&track.file_name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| "audio".to_string());
    config::audio_cache_dir().join(format!("{:016x}.{}", track.id, ext))
}

/// 更新缓存文件的修改时间（作为 LRU 清理依据）。
fn touch_cache(path: &Path) {
    if let Ok(f) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}
