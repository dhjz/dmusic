//! DMusic 主界面：顶栏 + 歌单/曲库与中栏歌词控制区 + 右侧播放列表 sheet（按需弹出）+ 各弹窗。

use crate::batch_match::{self, Event as BatchEvent, Session as BatchSession, Worker as BatchWorker};
use crate::config::{self, AppConfig, PlayMode, WebdavConfig};
use crate::hotkeys;
use crate::library::{self, LyricsSource, MetaCache, ScanMsg, SourceRef, Track};
use crate::lrclib::{self, LyricCandidate};
use crate::log;
use crate::lyrics::Lyrics;
use crate::player::{
    Player, ST_ENDED, ST_ERROR, ST_OPENING, ST_PAUSED, ST_PLAYING,
};
use crate::theme::{self, Tokens};
use crate::updater::{self, CheckResult, UpdateInfo, UpdateProgress};
use crate::visualizer::{self, Visualizer, VisualizerStyle};
use crate::webdav;
use crate::desklyrics::{
    desk_height, desk_options, desk_target_width, desk_ui, desk_window,
    reset_desk_window_state, DeskAction, DeskInfo, DL_MODES, DL_OUTLINE_SCHEMES, DL_SCHEMES,
    DESK_MIN_WIDTH,
};
use crate::win::{self, TrayEvent, TrayHandle};
use cpui::{
    Align, App, AppControl, Color, Gradient, IconName, Key, Side, Style, Ui, Waker, Window,
};
#[cfg(not(windows))]
use cpui::FileDialog;
#[cfg(not(windows))]
use cpui::KeyCode;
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

/// 频谱样式选项：第一项「关闭」对应 `visualizer_show = false`，其余选中即开启并切到该样式。
const VISUALIZER_STYLE_OPTS: [(Option<VisualizerStyle>, &str); 6] = [
    (None, "关闭"),
    (Some(VisualizerStyle::RainbowBars), VisualizerStyle::RainbowBars.label()),
    (Some(VisualizerStyle::AccentBars), VisualizerStyle::AccentBars.label()),
    (Some(VisualizerStyle::GradientBars), VisualizerStyle::GradientBars.label()),
    (Some(VisualizerStyle::PillGradient), VisualizerStyle::PillGradient.label()),
    (Some(VisualizerStyle::Wave), VisualizerStyle::Wave.label()),
];

const DIALOG_SETTINGS: &str = "settings";
#[cfg(not(windows))]
const DIALOG_PICK_ROOT: &str = "pick_root";
const DIALOG_LYRIC_SEARCH: &str = "lyric_search";
const DIALOG_EDIT_META: &str = "edit_meta";
const DIALOG_DELETE_PLAYLIST: &str = "delete_playlist";
/// 右侧弹出的播放列表 sheet（cpui 的 sheet 即从窗口边缘滑出的模态面板）。
const DIALOG_PLAYLIST: &str = "playlist";
/// 歌曲详情弹窗（完整参数）。
const DIALOG_DETAILS: &str = "details";
/// 拖入歌曲后的汇总确认弹窗（立即播放 / 仅添加 / 取消）。
const DIALOG_DROP_ADD: &str = "drop_add";
/// 拖入文件夹时「是否添加为音源目录」确认弹窗。
const DIALOG_DROP_FOLDER: &str = "drop_folder";
/// 歌单名称最大字符数（中文/字母/数字都按 1 个字符计）。
const PLAYLIST_NAME_MAX: usize = 10;
/// 内置固定歌单「全部」的显示名（同样作为 `list.json.gz` 中 `active_playlist` 的空串语义）。
const ALL_PLAYLIST_LABEL: &str = "全部";
/// 中栏歌曲列表每行高度（逻辑像素），与 `ui.list(..).row_height(..)` 保持一致，用于拖入时计算插入位置。
const SONG_ROW_H: f32 = 58.0;

/// 左栏歌曲行菜单（「⋯」）里的一项动作；`li` 为该曲在 `library` 中的下标。
enum SongMenuAction {
    AddToPlaylist { id: u64, pl: String },
    RemoveFromPlaylist { id: u64, pl: String },
    NewPlaylist { id: u64 },
    LyricSearch { id: u64 },
    OpenDir { id: u64 },
    Details { id: u64 },
    EditMeta { id: u64 },
}

/// 在线歌词搜索后台结果。
enum LyricSearchMsg {
    Done {
        token: u64,
        /// 曲库曲目 id；批量匹配触发的单独搜索不写入曲库缓存，传 `None`。
        cache_key: Option<u64>,
        query: String,
        result: Result<Vec<LyricCandidate>, String>,
    },
}

#[derive(Clone, Debug)]
enum LyricSearchStatus {
    Idle,
    Searching,
    Done { cached: bool },
    Error(String),
}

/// 搜索结果内存缓存：同一首歌重复打开可直接复用，并记住上次选择的条目。
#[derive(Clone)]
struct LyricSearchCache {
    query: String,
    results: Vec<LyricCandidate>,
    selected: Option<usize>,
}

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

/// 拖入文件时，与曲库已有曲目「歌名 + 歌手相同但格式 / 音质不同」的冲突项，等待用户确认。
struct DropConflict {
    track: Track,
    /// 曲库已有（或本批先到）同歌名歌手曲目的 `格式 · 音质` 说明，用于弹窗展示。
    existing: String,
    /// 是否仍要添加（默认勾选；不会覆盖已有曲目）。
    checked: bool,
}

/// 一次拖入的汇总结果，批量汇总成一次弹窗确认。
struct DropPrompt {
    /// `Some(歌单名)`：加入该歌单（无播放询问）；`None`：加入「全部」（询问是否立即播放）。
    playlist: Option<String>,
    /// 目标歌单内的原始条目插入下标（`None` = 追加到末尾，或目标不是歌单）。
    insert_at: Option<usize>,
    /// 曲库中不存在、可直接新增的曲目（按拖入顺序）。
    new_tracks: Vec<Track>,
    /// 同名不同质的冲突项，逐项勾选是否仍要添加。
    conflicts: Vec<DropConflict>,
    /// 已存在（同文件，或歌名 / 歌手 / 格式 / 音质全同）而跳过的曲目展示名。
    dups: Vec<String>,
    /// 目标为歌单时：曲库已有但不在该歌单中的曲目 id，直接补入歌单。
    existing_ids: Vec<u64>,
}

/// 拖入文件夹的确认状态：确认或取消后再处理同批拖入的音频文件。
struct DropFolderPrompt {
    /// 待确认添加为音源目录的文件夹（已归一化路径）。
    dirs: Vec<String>,
    /// 同批拖入的音频文件，目录确认 / 取消后再按原目标处理。
    files: Vec<PathBuf>,
    /// 拖入时的目标歌单（`None` = 全部）。
    target_pl: Option<String>,
    /// 目标歌单内的原始条目插入下标（`None` = 末尾）。
    insert_at: Option<usize>,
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
    /// WASAPI 环回频谱采集线程（主窗口 / 满屏歌词共用）。
    visualizer: Visualizer,
    /// 暂停后频谱平滑落回基线所需的剩余重绘帧数。
    viz_decay_frames: u8,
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
    // ---- 歌曲详情弹窗 ----
    /// 当前查看详情的曲目 id（关闭后置空）。
    details_track: Option<u64>,
    /// 本地曲目打开详情时现场读取的 lofty 技术参数（仅本地曲目读取一次）。
    details_tech: Option<Result<library::TechInfo, String>>,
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
    /// 用户手动滚动歌词后的自动跟随暂停截止时间（期间不把视图拉回当前行）。
    lyric_manual_until: Option<Instant>,
    // ---- 歌词搜索（lrclib.net） ----
    lyric_search_track: Option<u64>,
    /// 搜索目标来自批量匹配时的 (文件下标, 音频路径)；`Some` 时不走曲库曲目路径。
    lyric_search_batch: Option<(usize, PathBuf)>,
    lyric_search_query: String,
    lyric_search_results: Vec<LyricCandidate>,
    lyric_search_selected: Option<usize>,
    lyric_search_status: LyricSearchStatus,
    lyric_search_cache: HashMap<u64, LyricSearchCache>,
    lyric_search_tx: Sender<LyricSearchMsg>,
    lyric_search_rx: Receiver<LyricSearchMsg>,
    lyric_search_token: u64,
    // ---- 输入焦点 / 无边框守卫 ----
    search_focused: bool,
    /// 左栏曲库列表「定位正在播放」待执行（点击后在本帧或下一帧把当前歌曲滚到视口正中）。
    lib_locate_pending: bool,
    /// 右栏播放列表「定位正在播放」待执行。
    pl_locate_pending: bool,
    /// 左栏曲库列表最近一次单击：(曲目 id, 点击时间)。用于区分单击（不播放）与双击（播放）。
    last_lib_click: Option<(u64, Instant)>,
    /// 右栏播放列表最近一次单击：(曲目 id, 点击时间)。同样双击才播放。
    last_pl_click: Option<(u64, Instant)>,
    // ---- 桌面歌词 ----
    /// 桌面歌词尺寸缓存（固定目标尺寸，避免随文字宽度改窗口大小触发黑块）。
    desk_measured: (f32, f32),
    /// 桌面歌词原生 HWND（Windows 下缓存，供 `App::update` 维护扩展样式与置顶）。
    desk_hwnd: isize,
    /// 正在录制全局快捷键的项索引（0..4；None 表示未在录制）。
    hk_recording: Option<usize>,
    /// 录制轮询上一帧按下的候选 VK（含 Esc）快照，用于物理边沿检测。
    hk_prev_vks: Vec<u32>,
    /// 录制期间是否已临时注销全局快捷键（防止录入已有快捷键时误触发全局动作）。
    hk_suspended: bool,
    /// 已成功下发给系统注册的全局快捷键字符串（避免每帧重复 RegisterHotKey）。
    hk_applied: Option<[String; 5]>,
    /// 已下发给播放引擎的系统媒体键开关（避免每帧重复发送）。
    smtc_applied: Option<bool>,
    // ---- 设置弹窗编辑态 ----
    edit_close_to_tray: bool,
    edit_update_mirror: String,
    edit_lyric_search_proxy: String,
    // ---- 歌曲标签编辑 ----
    edit_meta_track: Option<u64>,
    edit_meta_title: String,
    edit_meta_artist: String,
    edit_meta_album: String,
    edit_meta_error: Option<String>,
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
    /// 上次把播放进度写入 `list.json.gz` 的时间（节流：播放中每 5 秒保存一次）。
    last_pos_save: Instant,
    /// 播放数据（独立文件 `data/list.json.gz`）：播放列表、当前歌曲、播放模式，与设置分离。
    list: config::PlaylistFile,
    // ---- 歌单 ----
    /// 歌单栏「新建」内联输入是否展开。
    pl_new_active: bool,
    pl_new_name: String,
    /// 从歌曲菜单「新建歌单…」创建后需要自动加入的曲目 id。
    pl_new_add_track: Option<u64>,
    /// 新建输入是否曾获得焦点（用于失焦取消）。
    pl_new_had_focus: bool,
    /// 歌单栏新建输入本帧是否持有键盘焦点（用于屏蔽 Space 播放/暂停快捷键）。
    pl_input_focused: bool,
    /// 待确认删除的歌单名称（删除确认弹窗）。
    pl_delete: Option<String>,
    /// 歌单栏上一帧悬停的歌单键（用于显示删除按钮）；空串表示「全部」。
    pl_hover: Option<String>,
    /// 歌单栏最近一次单击：(歌单键, 时间)，用于区分单击选中与双击播放。
    last_pl_row_click: Option<(String, Instant)>,
    /// 右栏播放队列最近一次由哪个歌单载入（空串=全部；None=未标记来源）。
    queue_source: Option<String>,
    // ---- 文件拖入 ----
    /// 歌单栏（左栏歌单列表外框）最近一帧的矩形 (x, y, w, h)，用于判断投放点是否落在歌单栏内。
    pl_rail_rect: Option<(f32, f32, f32, f32)>,
    /// 歌曲列表栏（中栏外框）最近一帧的矩形 (x, y, w, h)，用于判断投放点是否落在歌单歌曲列表内。
    pl_list_rect: Option<(f32, f32, f32, f32)>,
    /// 歌曲列表滚动视口几何 (视口顶 y, 滚动偏移, 可见行数)，用于把投放纵坐标换算成插入行下标。
    drop_list_geom: Option<(f32, f32, usize)>,
    /// 是否有文件正悬停在主窗口上方（用于显示投放目标提示与高亮）。
    drop_hovering: bool,
    /// 悬停时松开会加入的目标歌单（`Some(名称)`）；`None` 表示会加入「全部」。
    drop_hover_pl: Option<String>,
    /// 悬停时投放点是否在歌曲列表栏内（用于高亮该栏并绘制插入指示线）。
    drop_hover_on_list: bool,
    /// 悬停时预计插入的可见行下标（`None` = 追加末尾或目标不是歌单）。
    drop_hover_insert_vis: Option<usize>,
    /// 拖入歌曲后的汇总确认弹窗状态。
    drop_prompt: Option<DropPrompt>,
    /// 拖入文件夹后的音源确认弹窗状态。
    drop_folder: Option<DropFolderPrompt>,
    /// 添加音源目录触发重扫后，待扫描完成再处理的同批音频文件 (文件列表, 目标歌单, 插入下标)。
    drop_after_scan: Vec<(Vec<PathBuf>, Option<String>, Option<usize>)>,
    // ---- 歌词批量匹配（仅 lrclib.net）----
    batch: BatchSession,
    batch_worker: BatchWorker,
}

impl DMusic {
    pub fn new() -> Self {
        let (cfg, existed) = config::load();
        let (list, _list_existed) = config::load_list();
        let (scan_tx, scan_rx) = channel();
        let (lyrics_tx, lyrics_rx) = channel();
        let (dl_tx, dl_rx) = channel();
        let (update_tx, update_rx) = channel();
        let (lyric_search_tx, lyric_search_rx) = channel();
        let volume = cfg.volume.clamp(0.0, 1.0);
        let lyric_font_size = cfg.lyric_font_size.clamp(24.0, 120.0);
        let play_mode_idx = list.play_mode.index();
        let first_run = !existed
            && cfg.roots.iter().all(|r| r.trim().is_empty())
            && cfg.webdav.iter().all(|w| w.url.trim().is_empty());
        let mut app = Self {
            edit_roots: cfg.roots.clone(),
            edit_webdav: cfg.webdav.clone(),
            edit_close_to_tray: cfg.close_to_tray,
            edit_update_mirror: cfg.update_mirror.clone(),
            edit_lyric_search_proxy: cfg.lyric_search_proxy.clone(),
            edit_meta_track: None,
            edit_meta_title: String::new(),
            edit_meta_artist: String::new(),
            edit_meta_album: String::new(),
            edit_meta_error: None,
            new_root: String::new(),
            lyric_full: false,
            fullscreen_applied: false,
            lyric_font_size,
            lyric_pad_h: 0.0,
            lyric_pad_full: 0.0,
            lyric_manual_until: None,
            tray: None,
            tray_rx: None,
            ui_waker: None,
            allow_quit: false,
            hide_requested: false,
            update_state: UpdateState::Idle,
            update_tx,
            update_rx,
            lyric_search_track: None,
            lyric_search_batch: None,
            lyric_search_query: String::new(),
            lyric_search_results: Vec::new(),
            lyric_search_selected: None,
            lyric_search_status: LyricSearchStatus::Idle,
            lyric_search_cache: HashMap::new(),
            lyric_search_tx,
            lyric_search_rx,
            lyric_search_token: 0,
            search_focused: false,
            lib_locate_pending: false,
            pl_locate_pending: false,
            last_lib_click: None,
            last_pl_click: None,
            desk_measured: (0.0, 0.0),
            desk_hwnd: 0,
            hk_recording: None,
            hk_prev_vks: Vec::new(),
            hk_suspended: false,
            hk_applied: None,
            smtc_applied: None,
            pending_open_settings: first_run,
            volume,
            last_volume: if volume > 0.001 { volume } else { 0.8 },
            player: Player::new(volume, cfg.media_keys),
            visualizer: Visualizer::new(),
            viz_decay_frames: 0,
            play_mode_idx,
            rng: seed(),
            scan_tx,
            scan_rx,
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
            details_track: None,
            details_tech: None,
            toasts: Vec::new(),
            cfg_dirty: false,
            last_cfg_save: Instant::now(),
            last_pos_save: Instant::now(),
            list,
            pl_new_active: false,
            pl_new_name: String::new(),
            pl_new_add_track: None,
            pl_new_had_focus: false,
            pl_input_focused: false,
            pl_delete: None,
            pl_hover: None,
            last_pl_row_click: None,
            queue_source: None,
            pl_rail_rect: None,
            pl_list_rect: None,
            drop_list_geom: None,
            drop_hovering: false,
            drop_hover_pl: None,
            drop_hover_on_list: false,
            drop_hover_insert_vis: None,
            drop_prompt: None,
            drop_folder: None,
            drop_after_scan: Vec::new(),
            batch: BatchSession::default(),
            batch_worker: BatchWorker::new(),
        };
        app.rebuild_sources();
        config::prune_audio_cache(&config::audio_cache_dir(), AUDIO_CACHE_MAX);
        log::info(format!(
            "配置已加载：数据目录 {}，本地文件夹 {} 个，WebDAV 库 {} 个",
            config::data_dir().display(),
            app.cfg.roots.len(),
            app.cfg.webdav.len()
        ));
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
            // 外部单文件不属于任何音源选项：仅在「全部音源」下可见
            SourceRef::External => usize::MAX,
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
            SourceRef::External => "手动添加".to_string(),
        }
    }

    fn filtered(&self) -> Vec<usize> {
        let terms = self.query_terms();
        let src = self.source_filter;
        (0..self.library.len())
            .filter(|&i| self.track_visible(i, &terms, src))
            .collect()
    }

    fn start_scan(&mut self) {
        self.scan_token += 1;
        self.scanning = true;
        self.scan_progress = (0, 0, "准备扫描".into());
        self.library.clear();
        self.lib_index.clear();
        self.playlist.clear();
        let cache = MetaCache::load(&config::cache_path());
        let roots = self.cfg.roots.clone();
        let webdav = self.cfg.webdav.clone();
        log::info(format!(
            "开始扫描曲库：本地文件夹 {} 个，WebDAV 库 {} 个",
            roots.len(),
            webdav.len()
        ));
        let tx = self.scan_tx.clone();
        library::spawn_scan(self.scan_token, roots, webdav, cache, tx);
    }

    fn resolve_playlist(&mut self) {
        let mut list: Vec<u64> = Vec::new();
        for e in &self.list.playlist {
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
        if entries != self.list.playlist {
            self.list.playlist = entries;
            self.save_list_data();
        }
    }

    /// 把 `list.json.gz` 写盘（仅播放数据变化时调用，不动 `config.json`）。
    fn save_list_data(&mut self) {
        if let Err(e) = config::save_list(&self.list) {
            log::error(format!("保存播放数据失败：{e}"));
            self.toasts.push(e);
        }
    }

    /// 同步 `list.json.gz` 里的当前播放歌曲条目。
    fn sync_list_current(&mut self) {
        let entry = self
            .current
            .and_then(|id| self.lib_index.get(&id))
            .and_then(|&i| self.library.get(i))
            .map(|t| t.playlist_entry());
        if self.list.current != entry {
            self.list.current = entry;
            self.save_list_data();
        }
    }

    fn finish_scan(&mut self) {
        // 启动（或重扫）后静默清理已失效的本地条目，并合并手动添加的外部单文件（外挂引用，不复制文件）。
        let mut list_changed = self.prune_missing_local();
        if self.merge_imports() {
            list_changed = true;
        }
        self.resort_library();
        self.resolve_playlist();
        if let Some(cur) = self.current
            && !self.lib_index.contains_key(&cur)
        {
            self.current = None;
            self.player.stop();
            self.lyrics = None;
            self.lyric_idx = None;
        }
        // 注意：这里绝不能无条件 persist——扫描完成时 `playlist` 是刚从 `list.playlist`
        // 解析出来的；若扫描结果为空（曲库暂时不可访问/尚未扫描），无条件 persist 会把
        // `list.json.gz` 里保存的播放列表清空并写盘（重启后列表丢失的根因）。
        if !self.library.is_empty() {
            self.persist_playlist();
        }
        // 启动后恢复上次的当前歌曲（只加载为暂停态，不自动播放）。
        if self.current.is_none() {
            if let Some(entry) = self.list.current.clone() {
                if let Some(id) = self
                    .library
                    .iter()
                    .find(|t| t.source_key == entry.source && t.path == entry.path)
                    .map(|t| t.id)
                {
                    self.restore_track(id);
                } else {
                    self.list.current = None;
                    list_changed = true;
                }
            }
        }
        self.sync_list_current();
        if list_changed {
            self.save_list_data();
        }
    }

    /// 按 歌手 / 专辑 / 歌名 / 路径 排序曲库并重建 `lib_index`。
    fn resort_library(&mut self) {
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
    }

    /// 静默清理已失效的本地条目：本地音源下的文件、外部导入文件已不存在时，
    /// 从歌单 / 播放队列 / 当前歌曲 / 导入记录里直接删除（不提示）。
    /// 返回 `list.json.gz` 是否有变化。保守策略：本地音源根目录本身不可用（如移动硬盘未挂载）时
    /// 保留该音源下的条目；WebDAV 等远程条目一律不动（可能只是暂时离线）。
    fn prune_missing_local(&mut self) -> bool {
        let keeps = |e: &config::PlaylistEntry| -> bool {
            if let Some(root) = e.source.strip_prefix("local:") {
                let root = root.trim();
                if root.is_empty() || !Path::new(root).is_dir() {
                    return true;
                }
                return Path::new(&e.path).is_file();
            }
            if e.source == library::EXTERNAL_SOURCE_KEY {
                return Path::new(&e.path).is_file();
            }
            true
        };
        let mut changed = false;
        let before = self.list.playlist.len();
        self.list.playlist.retain(|e| keeps(e));
        if self.list.playlist.len() != before {
            changed = true;
        }
        if self.list.current.as_ref().is_some_and(|e| !keeps(e)) {
            self.list.current = None;
            changed = true;
        }
        for p in &mut self.list.playlists {
            let before = p.tracks.len();
            p.tracks.retain(|e| keeps(e));
            if p.tracks.len() != before {
                changed = true;
            }
        }
        let before = self.list.imports.len();
        self.list.imports.retain(|p| Path::new(p).is_file());
        if self.list.imports.len() != before {
            changed = true;
        }
        changed
    }

    /// 把 `imports` 里的外部单文件合并进曲库：不存在的静默剔除，已被本地音源扫描收录的
    /// 移出 `imports`（避免重复条目）。返回 `list.json.gz` 是否有变化。
    fn merge_imports(&mut self) -> bool {
        if self.list.imports.is_empty() {
            return false;
        }
        let mut changed = false;
        let existing_keys: Vec<String> = self.library.iter().map(|t| path_key(&t.path)).collect();
        let mut cache = MetaCache::load(&config::cache_path());
        let mut cache_dirty = false;
        let mut kept: Vec<String> = Vec::new();
        let mut seen: Vec<String> = Vec::new();
        for raw in std::mem::take(&mut self.list.imports) {
            let norm = config::normalize_local_path(&raw);
            if norm.is_empty() {
                changed = true;
                continue;
            }
            let key = norm.to_lowercase();
            if seen.contains(&key) {
                changed = true;
                continue;
            }
            seen.push(key.clone());
            if existing_keys.contains(&key) {
                // 已被本地音源扫描收录，无需再作为外部条目保留
                changed = true;
                continue;
            }
            if !Path::new(&norm).is_file() {
                changed = true;
                continue;
            }
            let parsed = library::parse_single_track(
                SourceRef::External,
                library::EXTERNAL_SOURCE_KEY,
                Path::new(&norm),
                &mut cache,
            );
            let Some(track) = parsed else {
                changed = true;
                continue;
            };
            cache_dirty = true;
            self.library.push(track);
            if norm != raw {
                changed = true;
            }
            kept.push(norm);
        }
        self.list.imports = kept;
        if !self.list.imports.is_empty() {
            changed = true;
        }
        if cache_dirty {
            let _ = cache.save(&config::cache_path());
        }
        changed
    }

    /// 文件是否位于某个已配置的本地音源目录内：返回最长匹配的音源下标。
    fn root_index_for_path(&self, path_key: &str) -> Option<usize> {
        let mut best: Option<(usize, usize)> = None;
        for (i, r) in self.cfg.roots.iter().enumerate() {
            let root = config::normalize_local_path(r).to_lowercase();
            if root.is_empty() {
                continue;
            }
            let prefix = if root.ends_with('\\') {
                root.clone()
            } else {
                format!("{root}\\")
            };
            if path_key.starts_with(&prefix)
                && best.is_none_or(|(_, len)| prefix.len() > len)
            {
                best = Some((i, prefix.len()));
            }
        }
        best.map(|(i, _)| i)
    }

    /// 投放点是否落在歌单栏外框内。
    fn point_in_rail(&self, px: f32, py: f32) -> bool {
        self.pl_rail_rect
            .is_some_and(|(x, y, w, h)| px >= x && px <= x + w && py >= y && py <= y + h)
    }

    /// 投放点是否落在中栏歌曲列表外框内。
    fn point_in_list(&self, px: f32, py: f32) -> bool {
        self.pl_list_rect
            .is_some_and(|(x, y, w, h)| px >= x && px <= x + w && py >= y && py <= y + h)
    }

    /// 歌曲列表内投放纵坐标换算为可见行插入下标（0..=可见行数）：落在某行上半 → 插到该行前，下半 → 该行后。
    fn drop_insert_visible(&self, py: f32) -> Option<usize> {
        let (vp_top, offset, count) = self.drop_list_geom?;
        Some(insert_index_for_y(py, vp_top, offset, SONG_ROW_H, count))
    }

    /// 投放点命中的目标：`(目标歌单 None=全部, 歌单内原始条目插入下标 None=末尾)`。
    /// 当前选中自定义歌单且落点在歌单栏或歌曲列表栏内 → 加入该歌单；其余位置（选中「全部」、右侧歌词 / 队列区）→「全部」。
    fn drop_target_at(&self, px: f32, py: f32) -> (Option<String>, Option<usize>) {
        let active = self.active_playlist_key().to_string();
        if active.is_empty() {
            return (None, None);
        }
        let in_list = self.point_in_list(px, py);
        if !in_list && !self.point_in_rail(px, py) {
            return (None, None);
        }
        let raw = if in_list {
            self.drop_insert_visible(py)
                .map(|vis| self.playlist_raw_insert_index(&active, vis))
        } else {
            None
        };
        (Some(active), raw)
    }

    /// 把歌曲列表中的可见行插入下标换算为目标歌单 `tracks` 数组里的原始下标（跳过被搜索 / 音源筛选隐藏的条目）。
    fn playlist_raw_insert_index(&self, pl: &str, vis_idx: usize) -> usize {
        let Some(p) = self.list.playlists.iter().find(|p| p.name == pl) else {
            return 0;
        };
        let visible = self.active_visible();
        if vis_idx >= visible.len() {
            return p.tracks.len();
        }
        let tid = self.library[visible[vis_idx]].id;
        p.tracks
            .iter()
            .position(|e| library::track_id(&e.source, &e.path) == tid)
            .unwrap_or(p.tracks.len())
    }

    /// 处理框架投递的拖入文件：当前选中自定义歌单且落点在歌单栏 / 歌曲列表栏 → 加进该歌单（可指定插入位置）；
    /// 其余位置（选中「全部」、拖到歌词界面等）→ 加入「全部」并弹框询问是否立即播放。
    fn handle_dropped_files(&mut self, ui: &mut Ui<'_>) {
        let dropped: Vec<PathBuf> = ui.input().dropped.clone();
        if dropped.is_empty() {
            return;
        }
        // 已有弹窗打开时不叠加弹窗
        let busy = self.drop_prompt.is_some()
            || self.drop_folder.is_some()
            || ui.is_dialog_open(DIALOG_SETTINGS)
            || ui.is_dialog_open(DIALOG_LYRIC_SEARCH)
            || ui.is_dialog_open(DIALOG_EDIT_META)
            || ui.is_dialog_open(DIALOG_DELETE_PLAYLIST)
            || ui.is_dialog_open(DIALOG_DETAILS)
            || ui.is_dialog_open(DIALOG_PLAYLIST)
            || ui.is_dialog_open(DIALOG_DROP_ADD)
            || ui.is_dialog_open(DIALOG_DROP_FOLDER)
            || ui.is_dialog_open(batch_match::DIALOG);
        if busy {
            self.toasts.push("请先关闭当前弹窗后再拖入文件".into());
            return;
        }
        let (target_pl, insert_at) = match ui.input().pointer {
            Some((px, py)) => self.drop_target_at(px, py),
            None => (None, None),
        };
        let (dirs, files): (Vec<PathBuf>, Vec<PathBuf>) =
            dropped.into_iter().partition(|p| p.is_dir());
        if !dirs.is_empty() {
            let mut norm_dirs: Vec<String> = Vec::new();
            for d in &dirs {
                let norm = config::normalize_local_path(&d.to_string_lossy());
                if !norm.is_empty() && !norm_dirs.iter().any(|x| x.eq_ignore_ascii_case(&norm)) {
                    norm_dirs.push(norm);
                }
            }
            if !norm_dirs.is_empty() {
                self.drop_folder = Some(DropFolderPrompt {
                    dirs: norm_dirs,
                    files,
                    target_pl,
                    insert_at,
                });
                ui.open_dialog(DIALOG_DROP_FOLDER);
                return;
            }
        }
        self.process_drop_files(ui, files, target_pl, insert_at);
    }

    /// 处理拖入的音频文件：分类（新增 / 重复跳过 / 同名不同质待确认）后落库或弹汇总确认框。
    fn process_drop_files(
        &mut self,
        ui: &mut Ui<'_>,
        files: Vec<PathBuf>,
        target_pl: Option<String>,
        insert_at: Option<usize>,
    ) {
        if files.is_empty() {
            return;
        }
        let mut audio: Vec<PathBuf> = Vec::new();
        let mut ignored = 0usize;
        for f in files {
            if library::is_audio_ext(&library::ext_lower(&f)) {
                audio.push(f);
            } else {
                ignored += 1;
            }
        }
        if ignored > 0 {
            self.toasts.push(format!("已忽略 {ignored} 个非音频文件"));
        }
        if audio.is_empty() {
            return;
        }

        let mut cache = MetaCache::load(&config::cache_path());
        let mut cache_dirty = false;
        let mut new_tracks: Vec<Track> = Vec::new();
        let mut conflicts: Vec<DropConflict> = Vec::new();
        let mut dups: Vec<String> = Vec::new();
        let mut existing_ids: Vec<u64> = Vec::new();

        for raw in &audio {
            let norm = config::normalize_local_path(&raw.to_string_lossy());
            if norm.is_empty() {
                continue;
            }
            let key = norm.to_lowercase();
            if !Path::new(&norm).is_file() {
                continue;
            }
            // 1) 曲库已有同一文件（同路径）→ 已添加，跳过；歌单目标下补入歌单
            if let Some(li) = self.library.iter().position(|t| path_key(&t.path) == key) {
                let (tid, title) = (self.library[li].id, self.library[li].title.clone());
                if let Some(pl) = &target_pl {
                    if self.playlist_has_track(pl, tid) {
                        dups.push(title);
                    } else {
                        existing_ids.push(tid);
                    }
                } else {
                    dups.push(title);
                }
                continue;
            }

            // 2) 解析标签：在已配置音源目录内则归该音源，否则作为外部单文件（外挂引用）
            let (source, source_key) = match self.root_index_for_path(&key) {
                Some(ri) => (
                    SourceRef::Local(ri),
                    format!("local:{}", self.cfg.roots[ri].trim()),
                ),
                None => (
                    SourceRef::External,
                    library::EXTERNAL_SOURCE_KEY.to_string(),
                ),
            };
            let Some(track) =
                library::parse_single_track(source, &source_key, Path::new(&norm), &mut cache)
            else {
                continue;
            };
            cache_dirty = true;

            // 3) 歌名 + 歌手相同：格式 / 音质全同视为重复，格式或音质不同则询问是否仍要添加
            let (ti, ai) = song_key(&track);
            let library_same = self.library.iter().find(|t| {
                let (tj, aj) = song_key(t);
                tj == ti && aj == ai && same_quality_key(t, &track)
            });
            if let Some(t) = library_same {
                let (tid, title) = (t.id, t.title.clone());
                if let Some(pl) = &target_pl {
                    if self.playlist_has_track(pl, tid) {
                        dups.push(title);
                    } else {
                        existing_ids.push(tid);
                    }
                } else {
                    dups.push(title);
                }
                continue;
            }
            let batch_same = new_tracks.iter().any(|t| {
                let (tj, aj) = song_key(t);
                tj == ti && aj == ai && same_quality_key(t, &track)
            });
            if batch_same {
                dups.push(track.title.clone());
                continue;
            }
            let conflict_existing = self.library.iter().chain(new_tracks.iter()).find_map(|t| {
                let (tj, aj) = song_key(t);
                (tj == ti && aj == ai).then(|| quality_desc(t))
            });
            if let Some(existing) = conflict_existing {
                conflicts.push(DropConflict {
                    track,
                    existing,
                    checked: true,
                });
                continue;
            }
            new_tracks.push(track);
        }
        if cache_dirty {
            let _ = cache.save(&config::cache_path());
        }

        // 目标为歌单：无同名冲突时直接落库并入歌单（不弹播放询问）
        if let Some(pl) = target_pl.clone() {
            if conflicts.is_empty() {
                if new_tracks.is_empty() && existing_ids.is_empty() {
                    let msg = if dups.is_empty() {
                        "已添加，请勿重复添加".to_string()
                    } else {
                        format!("已添加，请勿重复添加（重复 {} 首）", dups.len())
                    };
                    self.toasts.push(msg);
                    return;
                }
                let skipped = !dups.is_empty();
                let added =
                    self.commit_drop_items(Some(&pl), insert_at, new_tracks, existing_ids);
                let mut msg = format!("已添加到歌单「{pl}」：{} 首", added.len());
                if skipped {
                    msg.push_str(&format!("（重复的已跳过 {} 首）", dups.len()));
                }
                self.toasts.push(msg);
                return;
            }
            self.drop_prompt = Some(DropPrompt {
                playlist: Some(pl),
                insert_at,
                new_tracks,
                conflicts,
                dups,
                existing_ids,
            });
            ui.open_dialog(DIALOG_DROP_ADD);
            return;
        }

        // 目标是「全部」：只要有可添加内容就弹批量汇总确认（立即播放 / 仅添加 / 取消）
        if new_tracks.is_empty() && conflicts.is_empty() {
            let msg = if dups.is_empty() {
                "没有可添加的音频文件".to_string()
            } else {
                "已添加，请勿重复添加".to_string()
            };
            self.toasts.push(msg);
            return;
        }
        self.drop_prompt = Some(DropPrompt {
            playlist: None,
            insert_at: None,
            new_tracks,
            conflicts,
            dups,
            existing_ids: Vec::new(),
        });
        ui.open_dialog(DIALOG_DROP_ADD);
    }

    /// 把拖入结果落库：`new_tracks` 加入曲库（外部文件记入 `imports`），`existing_ids` 为曲库已有曲目；
    /// 若 `target_pl` 为 Some 则一并写入该歌单（`insert_at` 为原始条目插入下标，`None` = 末尾）。
    /// 返回本次新加入曲库 / 歌单的曲目 id 列表。
    fn commit_drop_items(
        &mut self,
        target_pl: Option<&str>,
        insert_at: Option<usize>,
        new_tracks: Vec<Track>,
        existing_ids: Vec<u64>,
    ) -> Vec<u64> {
        let mut added_lib_ids: Vec<u64> = Vec::new();
        let mut list_changed = false;
        let mut lib_added = false;
        for t in new_tracks {
            let key = path_key(&t.path);
            if self.library.iter().any(|x| path_key(&x.path) == key) {
                continue;
            }
            if matches!(t.source, SourceRef::External)
                && !self.list.imports.iter().any(|p| path_key(p) == key)
            {
                self.list.imports.push(t.path.clone());
                list_changed = true;
            }
            let id = t.id;
            self.library.push(t);
            lib_added = true;
            added_lib_ids.push(id);
        }
        if lib_added {
            self.resort_library();
        }
        let Some(pl) = target_pl else {
            if list_changed {
                self.save_list_data();
            }
            return added_lib_ids;
        };
        let mut pl_ids: Vec<u64> = Vec::new();
        let mut at = insert_at;
        for id in existing_ids.into_iter().chain(added_lib_ids.iter().copied()) {
            if self.playlist_has_track(pl, id) {
                continue;
            }
            let Some(&li) = self.lib_index.get(&id) else {
                continue;
            };
            let entry = self.library[li].playlist_entry();
            let Some(p) = self.list.playlists.iter_mut().find(|p| p.name == pl) else {
                self.toasts.push(format!("歌单不存在：{pl}"));
                break;
            };
            match at {
                Some(k) => {
                    let k = k.min(p.tracks.len());
                    p.tracks.insert(k, entry);
                    at = Some(k + 1);
                }
                None => p.tracks.push(entry),
            }
            list_changed = true;
            pl_ids.push(id);
        }
        if list_changed {
            self.save_list_data();
        }
        pl_ids
    }

    /// 拖入歌曲后的汇总确认弹窗：新增 / 重复跳过 / 同名不同质（逐个勾选是否仍要添加），
    /// 目标为「全部」时提供「立即播放 / 仅添加 / 取消」。
    fn drop_add_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(mut p) = self.drop_prompt.take() else {
            return;
        };
        // 0 未选择，1 取消，2 仅添加 / 添加，3 立即播放
        let mut act: u8 = 0;
        let title = match &p.playlist {
            Some(pl) => format!("添加到歌单「{pl}」"),
            None => format!("添加到「{ALL_PLAYLIST_LABEL}」"),
        };
        let has_play_option = p.playlist.is_none();
        let res = ui.dialog(DIALOG_DROP_ADD).title(title).w(460.0).children(|ui| {
            let t = ui.theme();
            if !p.new_tracks.is_empty() {
                ui.text(format!("新增 {} 首", p.new_tracks.len()))
                    .font_semibold()
                    .text_sm();
                let max_show = 8usize;
                for tk in p.new_tracks.iter().take(max_show) {
                    ui.text(format!("· {}", track_display_name(tk)))
                        .text_sm()
                        .muted()
                        .truncate()
                        .w_fill();
                }
                if p.new_tracks.len() > max_show {
                    ui.text(format!("… 等共 {} 首", p.new_tracks.len()))
                        .text_sm()
                        .muted();
                }
            }
            if !p.dups.is_empty() {
                ui.text(format!(
                    "已添加，请勿重复添加（已跳过 {} 首）：{}",
                    p.dups.len(),
                    sample_names(&p.dups, 3)
                ))
                .text_sm()
                .muted()
                .w_fill();
            }
            if !p.conflicts.is_empty() {
                ui.separator();
                ui.text("已有相同歌曲，是否仍要添加？（不会覆盖已有曲目）")
                    .text_sm()
                    .font_semibold()
                    .text_color(t.brand())
                    .w_fill();
                for c in p.conflicts.iter_mut() {
                    let label = format!(
                        "{}（已有 {}，本次 {}）",
                        track_display_name(&c.track),
                        c.existing,
                        quality_desc(&c.track)
                    );
                    ui.checkbox(&mut c.checked, label).w_fill();
                }
            }
            ui.separator();
            let will_add = !p.new_tracks.is_empty()
                || !p.existing_ids.is_empty()
                || p.conflicts.iter().any(|c| c.checked);
            ui.row().w_fill().justify_end().gap(6).children(|ui| {
                if ui.button("取消").outline().clicked() {
                    act = 1;
                    ui.close_dialog(DIALOG_DROP_ADD);
                }
                if has_play_option {
                    if ui.button("仅添加").disabled(!will_add).clicked() {
                        act = 2;
                        ui.close_dialog(DIALOG_DROP_ADD);
                    }
                    if ui
                        .button("立即播放")
                        .primary()
                        .disabled(!will_add)
                        .clicked()
                    {
                        act = 3;
                        ui.close_dialog(DIALOG_DROP_ADD);
                    }
                } else if ui
                    .button("添加")
                    .primary()
                    .disabled(!will_add)
                    .clicked()
                {
                    act = 2;
                    ui.close_dialog(DIALOG_DROP_ADD);
                }
            });
        });
        // 弹窗仍打开（含本帧未操作）则保留状态；被 Esc / 点遮罩关闭则丢弃
        if res.is_some() && act == 0 && ui.is_dialog_open(DIALOG_DROP_ADD) {
            self.drop_prompt = Some(p);
            return;
        }
        // 取消 / 被关闭：不做任何改动
        if act == 0 || act == 1 {
            return;
        }
        let chosen: Vec<Track> = p
            .conflicts
            .into_iter()
            .filter(|c| c.checked)
            .map(|c| c.track)
            .collect();
        let mut all_new = p.new_tracks;
        all_new.extend(chosen);
        let added_ids =
            self.commit_drop_items(p.playlist.as_deref(), p.insert_at, all_new, p.existing_ids);
        if let Some(pl) = p.playlist {
            if !added_ids.is_empty() {
                self.toasts
                    .push(format!("已添加到歌单「{pl}」：{} 首", added_ids.len()));
            } else {
                self.toasts.push("已添加，请勿重复添加".into());
            }
            return;
        }
        if added_ids.is_empty() {
            self.toasts.push("已添加，请勿重复添加".into());
            return;
        }
        if act == 3 {
            // 立即播放：追加到当前播放队列，并播放本次新增的第一首
            let mut appended = false;
            for id in &added_ids {
                if !self.playlist.contains(id) {
                    self.playlist.push(*id);
                    appended = true;
                }
            }
            if appended {
                self.persist_playlist();
                self.queue_source = None;
            }
            // 队列里已补入后立刻开播第一首
            if let Some(&first) = added_ids.first() {
                self.start_track(first);
            }
        } else {
            self.toasts.push(format!("已添加 {} 首歌曲", added_ids.len()));
        }
    }

    /// 拖入文件夹时的确认弹窗：确认则把目录加为本地音源并重扫，取消则继续处理同批音频文件。
    fn drop_folder_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(mut fp) = self.drop_folder.take() else {
            return;
        };
        // 0 未选择，1 取消，2 确认添加
        let mut act: u8 = 0;
        let res = ui
            .dialog(DIALOG_DROP_FOLDER)
            .title("添加音源目录")
            .w(460.0)
            .children(|ui| {
                ui.text(format!(
                    "检测到拖入了 {} 个文件夹，是否添加为音源目录？",
                    fp.dirs.len()
                ))
                .text_sm()
                .w_fill();
                ui.text("添加后会扫描其中的音频文件，可在设置中移除音源目录。")
                    .text_sm()
                    .muted()
                    .w_fill();
                for d in &fp.dirs {
                    ui.text(d.clone())
                        .text_sm()
                        .selectable()
                        .truncate()
                        .w_fill();
                }
                ui.separator();
                ui.row().w_fill().justify_end().gap(6).children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        act = 1;
                        ui.close_dialog(DIALOG_DROP_FOLDER);
                    }
                    if ui.button("添加为音源目录").primary().clicked() {
                        act = 2;
                        ui.close_dialog(DIALOG_DROP_FOLDER);
                    }
                });
            });
        if res.is_some() && act == 0 && ui.is_dialog_open(DIALOG_DROP_FOLDER) {
            self.drop_folder = Some(fp);
            return;
        }
        if act == 0 {
            return;
        }
        let files = std::mem::take(&mut fp.files);
        let target_pl = fp.target_pl.take();
        let insert_at = fp.insert_at.take();
        if act == 2 {
            let mut added = 0usize;
            for d in &fp.dirs {
                let key = d.to_lowercase();
                if !self
                    .cfg
                    .roots
                    .iter()
                    .any(|r| config::normalize_local_path(r).to_lowercase() == key)
                {
                    self.cfg.roots.push(d.clone());
                    added += 1;
                }
            }
            if added > 0 {
                self.rebuild_sources();
                self.save_cfg();
                if !files.is_empty() {
                    self.drop_after_scan.push((files, target_pl, insert_at));
                }
                self.start_scan();
                self.toasts
                    .push(format!("已添加 {added} 个音源目录，正在扫描"));
                return;
            }
            self.toasts.push("该文件夹已在音源目录中".into());
        }
        if !files.is_empty() {
            self.process_drop_files(ui, files, target_pl, insert_at);
        }
    }

    fn save_cfg(&mut self) {
        self.cfg.volume = self.volume;
        if let Err(e) = config::save(&self.cfg) {
            log::error(format!("保存配置失败：{e}"));
            self.toasts.push(e);
        }
        self.cfg_dirty = false;
        self.last_cfg_save = Instant::now();
    }

    /// 文件夹选择器的初始目录：优先上次所在目录；没有时回退到第一个本地曲库目录的父目录。
    fn initial_pick_dir(&self) -> String {
        let last = self.cfg.last_pick_dir.trim();
        if !last.is_empty() && Path::new(last).is_dir() {
            return last.to_string();
        }
        if let Some(root) = self.cfg.roots.first() {
            let p = Path::new(root);
            if p.is_dir() {
                if let Some(parent) = p.parent().filter(|par| !par.as_os_str().is_empty()) {
                    if parent.is_dir() {
                        return parent.to_string_lossy().into_owned();
                    }
                }
                return root.clone();
            }
        }
        String::new()
    }

    fn reset_edit_fields(&mut self) {
        self.edit_roots = self.cfg.roots.clone();
        self.edit_webdav = self.cfg.webdav.clone();
        self.edit_close_to_tray = self.cfg.close_to_tray;
        self.edit_update_mirror = self.cfg.update_mirror.clone();
        self.edit_lyric_search_proxy = self.cfg.lyric_search_proxy.clone();
        self.new_root.clear();
    }

    fn open_settings(&mut self, ui: &mut Ui<'_>) {
        self.set_lyric_full(false);
        self.reset_edit_fields();
        ui.open_dialog(DIALOG_SETTINGS);
    }

    /// 主窗口 / 满屏歌词共用的频谱显隐开关。
    fn toggle_visualizer(&mut self) {
        self.cfg.visualizer_show = !self.cfg.visualizer_show;
        self.viz_decay_frames = 10;
        self.cfg_dirty = true;
        self.save_cfg();
    }

    /// 把当前播放进度（秒）写入 `list.json.gz`，供下次启动恢复当前歌曲后续播。
    /// 仅在有当前歌曲且播放器状态有效、进度变化超过 0.05 秒时写盘。
    fn save_playback_position(&mut self) {
        if self.current.is_none() {
            return;
        }
        let snap = self.player.snapshot();
        let pos = if self.seek_pending.is_some() {
            self.slider_pos
        } else {
            snap.position
        };
        let valid = matches!(snap.state, ST_PLAYING | ST_PAUSED | ST_OPENING);
        if valid
            && pos.is_finite()
            && pos >= 0.0
            && (pos - self.list.position).abs() > 0.05
        {
            self.list.position = pos;
            self.save_list_data();
        }
        self.last_pos_save = Instant::now();
    }

    fn cfg_save_now(&mut self) {
        self.save_playback_position();
        self.cfg.volume = self.volume;
        self.cfg.lyric_font_size = self.lyric_font_size;
        if let Err(e) = config::save(&self.cfg) {
            log::error(format!("保存配置失败：{e}"));
            self.toasts.push(e);
        }
        self.cfg_dirty = false;
        self.last_cfg_save = Instant::now();
    }

    /// 开关桌面歌词（顶栏按钮、F12、托盘菜单、全局快捷键共用同一入口）。
    fn toggle_desktop_lyrics(&mut self) {
        self.cfg.desktop_lyrics = !self.cfg.desktop_lyrics;
        self.cfg_dirty = true;
        let on = self.cfg.desktop_lyrics;
        self.save_cfg();
        self.toasts.push(if on {
            "桌面歌词已开启".into()
        } else {
            "桌面歌词已关闭".into()
        });
        if let Some(w) = &self.ui_waker {
            w.wake();
        }
    }

    fn hk_strings(&self) -> [String; 5] {
        [
            self.cfg.hk_play_pause.clone(),
            self.cfg.hk_desk_lyrics.clone(),
            self.cfg.hk_prev.clone(),
            self.cfg.hk_next.clone(),
            self.cfg.hk_panel.clone(),
        ]
    }

    fn set_hk_string(&mut self, idx: usize, val: String) {
        match idx {
            0 => self.cfg.hk_play_pause = val,
            1 => self.cfg.hk_desk_lyrics = val,
            2 => self.cfg.hk_prev = val,
            3 => self.cfg.hk_next = val,
            4 => self.cfg.hk_panel = val,
            _ => {}
        }
    }

    fn default_hk_string(idx: usize) -> &'static str {
        match idx {
            0 => "Ctrl+Alt+Space",
            1 => "Ctrl+Alt+L",
            2 => "Ctrl+Alt+Left",
            3 => "Ctrl+Alt+Right",
            4 => "Ctrl+Alt+M",
            _ => "",
        }
    }

    fn save_hotkeys_now(&mut self) {
        self.cfg_dirty = true;
        self.save_cfg();
        if let Some(w) = &self.ui_waker {
            w.wake();
        }
    }

    fn push_toast_once(&mut self, msg: String) {
        if !self.toasts.contains(&msg) {
            self.toasts.push(msg);
        }
    }

    /// 录制全局快捷键时读取按键：Esc 取消、Backspace/Delete 清除、其余组合键校验后保存。
    /// Windows 下直接轮询物理按键状态做边沿检测——cpui/winit 会把 Ctrl+Alt 当作 AltGr，
    /// 使 `Ctrl+Alt+字母` 的 `logical_key` 不是普通字符而不产生 `Shortcut` 事件。
    /// 同时消费掉所有命名按键，防止录制过程触发 Space 播放、F11 满屏或 Esc 关弹窗。
    fn capture_hotkey_input(&mut self, ui: &mut Ui<'_>) {
        const CONSUME_KEYS: [Key; 27] = [
            Key::Backspace, Key::Delete, Key::Insert, Key::Left, Key::Right, Key::Up, Key::Down,
            Key::Home, Key::End, Key::Enter, Key::Tab, Key::Space, Key::Escape,
            Key::PageUp, Key::PageDown, Key::F1, Key::F2, Key::F3, Key::F4, Key::F5, Key::F6,
            Key::F7, Key::F8, Key::F9, Key::F10, Key::F11, Key::F12,
        ];
        for k in CONSUME_KEYS {
            ui.take_key(k);
        }
        let Some(idx) = self.hk_recording else {
            return;
        };

        #[cfg(windows)]
        {
            // 保持高频重绘轮询，按住期间不漏边沿；结果或取消都会主动 wake。
            ui.request_repaint_after(Duration::from_millis(20));
            let down_now = hotkeys::currently_down_vks();
            let rising: Vec<u32> = down_now
                .iter()
                .copied()
                .filter(|vk| !self.hk_prev_vks.contains(vk))
                .collect();
            self.hk_prev_vks = down_now;
            let Some(&vk) = rising.first() else {
                return;
            };
            if vk == 0x1B {
                self.hk_recording = None;
                self.save_hotkeys_now();
                return;
            }
            if matches!(vk, 0x08 | 0x2E) {
                self.set_hk_string(idx, String::new());
                self.hk_recording = None;
                self.save_hotkeys_now();
                return;
            }
            let (ctrl, alt, shift) = hotkeys::modifier_states();
            let hk = hotkeys::Hotkey { ctrl, alt, shift, vk };
            if !hk.is_valid_global() {
                self.push_toast_once(
                    "为避免打字误触发，字母/数字键请搭配 Ctrl 或 Alt；也可直接按 F1–F12".into(),
                );
                return;
            }
            let text = hk.to_text();
            let cur = self.hk_strings();
            if let Some((other_idx, _)) = cur
                .iter()
                .enumerate()
                .find(|(j, s)| *j != idx && !s.is_empty() && s.as_str() == text)
            {
                self.push_toast_once(format!(
                    "组合键 {text} 已被「{}」占用，请换一个",
                    hotkeys::HK_NAMES[other_idx]
                ));
                return;
            }
            self.set_hk_string(idx, text);
            self.hk_recording = None;
            self.save_hotkeys_now();
        }

        #[cfg(not(windows))]
        {
            let shortcuts = ui.input().shortcuts.clone();
            for sc in &shortcuts {
                if sc.key == KeyCode::Named(Key::Escape) {
                    self.hk_recording = None;
                    return;
                }
                if matches!(sc.key, KeyCode::Named(Key::Backspace) | KeyCode::Named(Key::Delete)) {
                    self.set_hk_string(idx, String::new());
                    self.hk_recording = None;
                    self.save_hotkeys_now();
                    return;
                }
            }

            for sc in &shortcuts {
                let Some(hk) = hotkeys::from_cpui_shortcut(sc) else {
                    continue;
                };
                if !hk.is_valid_global() {
                    self.push_toast_once(
                        "为避免打字误触发，字母/数字键请搭配 Ctrl 或 Alt；也可直接按 F1–F12".into(),
                    );
                    return;
                }
                let text = hk.to_text();
                let cur = self.hk_strings();
                if let Some((other_idx, _)) = cur
                    .iter()
                    .enumerate()
                    .find(|(j, s)| *j != idx && !s.is_empty() && s.as_str() == text)
                {
                    self.push_toast_once(format!(
                        "组合键 {text} 已被「{}」占用，请换一个",
                        hotkeys::HK_NAMES[other_idx]
                    ));
                    return;
                }
                self.set_hk_string(idx, text);
                self.hk_recording = None;
                self.save_hotkeys_now();
                return;
            }
        }
    }

    // -----------------------------------------------------------------------
    // 在线歌词搜索（lrclib.net）

    /// 打开当前歌曲的歌词搜索弹窗：已有内存缓存时直接展示缓存结果（可再次选择），
    /// 否则用默认关键词“歌手 - 歌名”自动搜索一次。
    fn open_lyric_search(&mut self, ui: &mut Ui<'_>) {
        let Some(cur) = self.current else {
            return;
        };
        self.open_lyric_search_for(ui, cur);
    }

    /// 对指定曲目打开歌词搜索弹窗（不要求它是当前播放曲；保存后若正在播放该曲会同步刷新歌词）。
    fn open_lyric_search_for(&mut self, ui: &mut Ui<'_>, tid: u64) {
        let Some(&li) = self.lib_index.get(&tid) else {
            return;
        };
        if self.lyric_full {
            self.set_lyric_full(false);
        }
        let track = self.library[li].clone();
        self.lyric_search_track = Some(tid);
        self.lyric_search_token = self.lyric_search_token.wrapping_add(1);
        if let Some(cached) = self.lyric_search_cache.get(&tid).cloned() {
            self.lyric_search_query = cached.query;
            self.lyric_search_results = cached.results;
            self.lyric_search_selected = cached.selected;
            self.lyric_search_status = LyricSearchStatus::Done { cached: true };
            log::info(format!(
                "歌词搜索：复用内存缓存 {} 条 · {} - {}",
                self.lyric_search_results.len(),
                track.artist,
                track.title
            ));
            ui.open_dialog(DIALOG_LYRIC_SEARCH);
        } else {
            self.lyric_search_query = lrclib::default_query(&track.artist, &track.title);
            self.lyric_search_results.clear();
            self.lyric_search_selected = None;
            self.lyric_search_status = LyricSearchStatus::Idle;
            ui.open_dialog(DIALOG_LYRIC_SEARCH);
            self.start_lyric_search();
        }
    }

    /// 对批量匹配中选中的本地音频打开单曲搜索弹窗（默认关键词跟随批量搜索模式）。
    fn open_lyric_search_for_file(&mut self, ui: &mut Ui<'_>, index: usize) {
        let Some((path, query)) = self.batch.files.get(index).map(|f| {
            (
                f.path.clone(),
                self.cfg
                    .batch_keyword_mode
                    .keyword(&f.name, &f.singer, &f.stem),
            )
        }) else {
            return;
        };
        if self.lyric_full {
            self.set_lyric_full(false);
        }
        self.lyric_search_batch = Some((index, path));
        self.lyric_search_track = None;
        self.lyric_search_token = self.lyric_search_token.wrapping_add(1);
        self.lyric_search_query = query;
        self.lyric_search_results.clear();
        self.lyric_search_selected = None;
        self.lyric_search_status = LyricSearchStatus::Idle;
        ui.open_dialog(DIALOG_LYRIC_SEARCH);
        self.start_lyric_search();
    }

    fn start_lyric_search(&mut self) {
        let (duration, cache_key, desc) = if let Some((i, _)) = self.lyric_search_batch {
            let Some(f) = self.batch.files.get(i) else {
                return;
            };
            (
                f.duration_ms as f64 / 1000.0,
                None,
                format!("{} - {}", f.singer, f.name),
            )
        } else {
            let Some(tid) = self.lyric_search_track else {
                return;
            };
            let Some(&li) = self.lib_index.get(&tid) else {
                return;
            };
            let track = self.library[li].clone();
            (track.duration, Some(tid), format!("{} - {}", track.artist, track.title))
        };
        let query = self.lyric_search_query.trim().to_string();
        let (artist, title) = lrclib::parse_query(&query);
        let proxy = self.cfg.lyric_search_proxy.trim().to_string();
        let proxy_desc = if proxy.is_empty() {
            "直连".to_string()
        } else {
            format!("代理 {proxy}")
        };
        self.lyric_search_token = self.lyric_search_token.wrapping_add(1);
        let token = self.lyric_search_token;
        self.lyric_search_status = LyricSearchStatus::Searching;
        self.lyric_search_results.clear();
        self.lyric_search_selected = None;
        log::info(format!(
            "歌词搜索开始：{}（{} · {:.0}s，{}）",
            query, desc, duration, proxy_desc
        ));
        let tx = self.lyric_search_tx.clone();
        let wake = self.wake_cb();
        std::thread::spawn(move || {
            let result = lrclib::search(&artist, &title, &query, duration, &proxy);
            let _ = tx.send(LyricSearchMsg::Done {
                token,
                cache_key,
                query,
                result,
            });
            if let Some(w) = wake {
                w();
            }
        });
    }

    fn sync_lyric_search_cache_selection(&mut self) {
        if let Some(tid) = self.lyric_search_track
            && let Some(c) = self.lyric_search_cache.get_mut(&tid)
        {
            c.selected = self.lyric_search_selected;
        }
    }

    /// 把选中的歌词写入歌曲同目录同名 `.lrc`（WebDAV 曲目写入 data/lyrics 缓存）并刷新界面歌词。
    fn apply_lyric_candidate(&mut self, track_id: u64, cand: &LyricCandidate) -> Result<(), String> {
        let Some(&li) = self.lib_index.get(&track_id) else {
            return Err("歌曲已不在曲库中".into());
        };
        let track = self.library[li].clone();
        let t2s = self.cfg.lyric_t2s;
        let text = if t2s {
            lrclib::convert_t2s(&cand.lyrics)
        } else {
            cand.lyrics.clone()
        };
        let path = lrclib::save_lyrics_file(&track, &text)?;
        self.library[li].lyrics = LyricsSource::Text(text.clone());
        if self.current == Some(track_id) {
            self.lyrics = Some(crate::lyrics::parse(&text));
            self.lyric_idx = None;
            self.lyric_scroll_to = None;
            self.lyric_pad_h = 0.0;
            self.lyric_pad_full = 0.0;
        }
        log::info(format!(
            "歌词已保存：{}（{} - {}，{}{}）",
            path.display(),
            cand.artist_name,
            cand.track_name,
            if cand.synced { "同步" } else { "纯文本" },
            if t2s { "，繁转简" } else { "" }
        ));
        Ok(())
    }

    // -----------------------------------------------------------------------
    // 满屏歌词

    fn set_lyric_full(&mut self, on: bool) {
        if self.lyric_full == on {
            return;
        }
        self.lyric_full = on;
        self.lyric_scroll_to = self.lyric_idx.or(Some(0));
        self.lyric_manual_until = None;
        if let Some(w) = &self.ui_waker {
            w.wake();
        }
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

    /// 调节主界面（中栏）歌词字号并记录到 config.json；字号变化后把当前行重新对齐到居中。
    fn adjust_mid_lyric_font(&mut self, delta: f32) {
        let v = (self.cfg.mid_lyric_font_size + delta).clamp(10.0, 40.0);
        if (v - self.cfg.mid_lyric_font_size).abs() > 0.01 {
            self.cfg.mid_lyric_font_size = v;
            self.cfg_dirty = true;
            self.lyric_scroll_to = self.lyric_idx.or(Some(0));
            self.lyric_manual_until = None;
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
        log::info(format!("开始检查更新：镜像 {}", self.cfg.update_mirror));
        let tx = self.update_tx.clone();
        updater::spawn_check(self.cfg.update_mirror.clone(), tx, self.wake_cb());
    }

    fn start_download_update(&mut self, info: UpdateInfo) {
        log::info(format!("开始下载更新 v{}：{}", info.latest, info.download_url));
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
                    log::info(format!("已是最新版本 v{current}"));
                    self.update_state = UpdateState::UpToDate(current);
                }
                UpdateProgress::CheckDone(Ok(CheckResult::Available(info))) => {
                    log::info(format!("发现新版本 v{}", info.latest));
                    self.update_state = UpdateState::Available(info);
                }
                UpdateProgress::CheckDone(Err(e)) | UpdateProgress::Error(e) => {
                    log::warn(format!("更新失败：{e}"));
                    self.update_state = UpdateState::Error(e);
                }
                UpdateProgress::Downloading { downloaded, total } => {
                    self.update_state = UpdateState::Downloading { downloaded, total };
                }
                UpdateProgress::Extracting => self.update_state = UpdateState::Extracting,
                UpdateProgress::ReadyToApply(staging) => {
                    log::info(format!("更新包已就绪：{}", staging.display()));
                    self.update_state = UpdateState::Applying;
                    match updater::launch_apply_and_restart(&staging) {
                        Ok(()) => {
                            log::info("已启动更新脚本，即将退出并重启");
                            self.allow_quit = true;
                        }
                        Err(e) => {
                            log::error(format!("启动更新失败：{e}"));
                            self.update_state = UpdateState::Error(e);
                        }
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
    // 歌单

    /// 歌单键：空串 = 内置固定歌单「全部」，其余 = 自定义歌单名。
    fn playlist_display_name(key: &str) -> &str {
        if key.is_empty() {
            ALL_PLAYLIST_LABEL
        } else {
            key
        }
    }

    /// 把歌曲原始条目解析为曲库下标（条目不在曲库中时返回 None；原始条目本身不动）。
    fn entry_track_idx(&self, e: &config::PlaylistEntry) -> Option<usize> {
        let id = library::track_id(&e.source, &e.path);
        self.lib_index.get(&id).copied().filter(|&i| {
            let t = &self.library[i];
            t.source_key == e.source && t.path == e.path
        })
    }

    /// 判断曲目是否已在指定自定义歌单中。
    fn playlist_has_track(&self, pl: &str, track_id: u64) -> bool {
        self.list
            .playlists
            .iter()
            .find(|p| p.name == pl)
            .is_some_and(|p| {
                p.tracks
                    .iter()
                    .any(|e| library::track_id(&e.source, &e.path) == track_id)
            })
    }

    fn query_terms(&self) -> Vec<String> {
        self.query
            .split_whitespace()
            .map(|s| s.to_lowercase())
            .collect()
    }

    /// 单曲是否通过顶部搜索词与音源筛选。
    fn track_visible(&self, i: usize, terms: &[String], src: usize) -> bool {
        let Some(t) = self.library.get(i) else {
            return false;
        };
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
    }

    /// 当前选中歌单在左侧列表里的可见曲目（曲库下标），已应用顶部搜索词与音源筛选。
    fn active_visible(&self) -> Vec<usize> {
        let key = self.active_playlist_key();
        if key.is_empty() {
            return self.filtered();
        }
        let terms = self.query_terms();
        let src = self.source_filter;
        let Some(p) = self.list.playlists.iter().find(|p| p.name == key) else {
            return Vec::new();
        };
        let mut out: Vec<usize> = Vec::new();
        for e in &p.tracks {
            if let Some(i) = self.entry_track_idx(e)
                && self.track_visible(i, &terms, src)
                && !out.contains(&i)
            {
                out.push(i);
            }
        }
        out
    }

    fn active_playlist_key(&self) -> &str {
        &self.list.active_playlist
    }

    /// 某歌单在曲库中能解析到的完整曲目 id 列表（按歌单顺序；「全部」= 整个曲库顺序）。
    /// 不受顶部搜索词 / 音源筛选影响，用于「双击歌单 / 歌单内歌曲」时整体替换播放队列。
    fn playlist_track_ids(&self, key: &str) -> Vec<u64> {
        if key.is_empty() {
            return self.library.iter().map(|t| t.id).collect();
        }
        let Some(p) = self.list.playlists.iter().find(|p| p.name == key) else {
            return Vec::new();
        };
        let mut out: Vec<u64> = Vec::new();
        for e in &p.tracks {
            if let Some(i) = self.entry_track_idx(e) {
                let id = self.library[i].id;
                if !out.contains(&id) {
                    out.push(id);
                }
            }
        }
        out
    }

    /// 单击歌单栏条目：只切换左侧歌曲列表，不影响正在播放的队列。
    fn select_playlist(&mut self, key: &str) {
        if self.list.active_playlist != key {
            self.list.active_playlist = key.to_string();
            self.last_pl_row_click = None;
            self.save_list_data();
        }
    }

    /// 双击歌单或双击歌单内歌曲：用该歌单完整曲目替换播放队列并从 `start_id`（缺省第一首）开播；
    /// 右侧「播放列表」随之变成该歌单列表。
    fn play_from_playlist(&mut self, key: &str, start_id: Option<u64>) {
        let ids = self.playlist_track_ids(key);
        let label = Self::playlist_display_name(key).to_string();
        if ids.is_empty() {
            let msg = if key.is_empty() {
                "曲库是空的，无法播放".to_string()
            } else {
                format!("歌单「{label}」里没有可播放的歌曲")
            };
            self.toasts.push(msg);
            return;
        }
        self.playlist = ids;
        self.persist_playlist();
        self.queue_source = Some(key.to_string());
        let start = start_id
            .filter(|id| self.playlist.contains(id))
            .unwrap_or(self.playlist[0]);
        self.start_track(start);
    }

    /// 新建自定义歌单（校验空名 / 10 字上限 / 保留名「全部」/ 重名）。
    fn create_playlist(&mut self, raw: &str, add_track: Option<u64>) -> bool {
        let name = raw.trim();
        if name.is_empty() {
            self.toasts.push("歌单名称不能为空".into());
            return false;
        }
        if name.chars().count() > PLAYLIST_NAME_MAX {
            self.toasts
                .push(format!("歌单名称最多 {PLAYLIST_NAME_MAX} 个字"));
            return false;
        }
        if name == ALL_PLAYLIST_LABEL {
            self.toasts
                .push(format!("「{ALL_PLAYLIST_LABEL}」是固定歌单，不能作为自定义歌单名称"));
            return false;
        }
        if self.list.playlists.iter().any(|p| p.name == name) {
            self.toasts.push(format!("已存在同名歌单：{name}"));
            return false;
        }
        let mut tracks = Vec::new();
        if let Some(tid) = add_track
            && let Some(&i) = self.lib_index.get(&tid)
        {
            tracks.push(self.library[i].playlist_entry());
        }
        self.list.playlists.push(config::PlaylistDef {
            name: name.to_string(),
            tracks,
        });
        self.save_list_data();
        self.toasts.push(format!("已新建歌单：{name}"));
        true
    }

    /// 删除自定义歌单：只删歌单本身，不动曲库和当前播放队列。
    fn delete_playlist(&mut self, name: &str) {
        let Some(pos) = self.list.playlists.iter().position(|p| p.name == name) else {
            return;
        };
        self.list.playlists.remove(pos);
        if self.list.active_playlist == name {
            self.list.active_playlist.clear();
        }
        if self.queue_source.as_deref() == Some(name) {
            self.queue_source = None;
        }
        if self.pl_hover.as_deref() == Some(name) {
            self.pl_hover = None;
        }
        self.last_pl_row_click = None;
        self.save_list_data();
        self.toasts.push(format!("已删除歌单：{name}"));
    }

    fn add_track_to_playlist(&mut self, pl: &str, track_id: u64) {
        let Some(&i) = self.lib_index.get(&track_id) else {
            return;
        };
        let title = self.library[i].title.clone();
        if self.playlist_has_track(pl, track_id) {
            self.toasts.push(format!("已在歌单「{pl}」中：{title}"));
            return;
        }
        let entry = self.library[i].playlist_entry();
        let Some(p) = self.list.playlists.iter_mut().find(|p| p.name == pl) else {
            self.toasts.push(format!("歌单不存在：{pl}"));
            return;
        };
        p.tracks.push(entry);
        self.save_list_data();
        self.toasts.push(format!("已添加到歌单「{pl}」：{title}"));
    }

    fn remove_track_from_playlist(&mut self, pl: &str, track_id: u64) {
        let Some(&i) = self.lib_index.get(&track_id) else {
            return;
        };
        let title = self.library[i].title.clone();
        let Some(p) = self.list.playlists.iter_mut().find(|p| p.name == pl) else {
            return;
        };
        let before = p.tracks.len();
        p.tracks
            .retain(|e| library::track_id(&e.source, &e.path) != track_id);
        if p.tracks.len() != before {
            self.save_list_data();
            self.toasts.push(format!("已从歌单「{pl}」移除：{title}"));
        }
    }

    fn run_song_menu_action(&mut self, act: SongMenuAction, ui: &mut Ui<'_>) {
        match act {
            SongMenuAction::AddToPlaylist { id, pl } => {
                self.add_track_to_playlist(&pl, id);
            }
            SongMenuAction::RemoveFromPlaylist { id, pl } => {
                self.remove_track_from_playlist(&pl, id);
            }
            SongMenuAction::NewPlaylist { id } => {
                if self.lib_index.contains_key(&id) {
                    self.pl_new_add_track = Some(id);
                    self.pl_new_name.clear();
                    self.pl_new_active = true;
                    self.pl_new_had_focus = false;
                    self.toasts.push("请输入新歌单名称（≤10字）".into());
                }
            }
            SongMenuAction::LyricSearch { id } => {
                self.open_lyric_search_for(ui, id);
            }
            SongMenuAction::OpenDir { id } => {
                if let Some(&li) = self.lib_index.get(&id)
                    && let Some(t) = self.library.get(li)
                    && t.source.is_local_file()
                {
                    win::reveal_in_explorer(&t.path);
                }
            }
            SongMenuAction::Details { id } => {
                self.open_details(id, ui);
            }
            SongMenuAction::EditMeta { id } => {
                if let Some(tr) = self
                    .lib_index
                    .get(&id)
                    .and_then(|&i| self.library.get(i))
                    .cloned()
                {
                    self.open_edit_meta(&tr, ui);
                }
            }
        }
    }

    /// 打开歌曲「详情」弹窗：本地曲目当场用 lofty 读一次文件技术参数，WebDAV 仅展示曲库字段。
    fn open_details(&mut self, id: u64, ui: &mut Ui<'_>) {
        let Some(tr) = self
            .lib_index
            .get(&id)
            .and_then(|&i| self.library.get(i))
            .cloned()
        else {
            return;
        };
        self.details_track = Some(id);
        self.details_tech = if tr.source.is_local_file() {
            Some(library::read_tech_info(Path::new(&tr.path)))
        } else {
            None
        };
        ui.open_dialog(DIALOG_DETAILS);
    }

    fn start_track(&mut self, id: u64) {
        self.begin_track(id, true);
    }

    /// 启动时恢复上次当前歌曲：加载歌词/封面/媒体但不自动播放。
    fn restore_track(&mut self, id: u64) {
        self.begin_track(id, false);
    }

    fn begin_track(&mut self, id: u64, autoplay: bool) {
        let Some(&idx) = self.lib_index.get(&id) else {
            return;
        };
        let track = self.library[idx].clone();
        self.current = Some(id);
        // 切歌/重播从头开始：清掉 list.json.gz 里上一首的进度（切换后立即落盘）；
        // 启动恢复（autoplay=false）保留 `list.position` 用于续播。
        let had_saved_pos = self.list.position > 0.001;
        if autoplay {
            self.list.position = 0.0;
        }
        self.sync_list_current();
        if autoplay && had_saved_pos {
            self.save_list_data();
        }
        self.lyrics = None;
        self.lyric_idx = None;
        self.lyric_scroll_to = None;
        self.lyric_manual_until = None;
        self.slider_dur = track.duration.max(0.1);
        // 启动恢复时续播到上次进度；若记录已超出时长（文件被替换等）则从头开始。
        let resume_pos = if autoplay {
            0.0
        } else {
            let p = self.list.position.max(0.0);
            if self.slider_dur > 1.0 && p >= self.slider_dur - 1.0 {
                0.0
            } else {
                p
            }
        };
        self.slider_pos = resume_pos;
        self.seek_pending = None;
        log::info(format!(
            "{}：{} - {}（{}）",
            if autoplay { "开始播放" } else { "恢复当前歌曲" },
            track.artist,
            track.title,
            track.file_name
        ));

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

        if !autoplay {
            // 恢复上次当前歌曲：本地文件加载为暂停态，等用户点播放；WebDAV 仅缓存命中时加载。
            match track.source {
                SourceRef::Local(_) | SourceRef::External => {
                    self.dl_token += 1;
                    self.dl = None;
                    self.player.load_paused(&track.path, resume_pos);
                }
                SourceRef::WebDav(_) => {
                    let cache_file = audio_cache_file(&track);
                    let hit = std::fs::metadata(&cache_file)
                        .map(|m| m.is_file() && (track.size == 0 || m.len() == track.size))
                        .unwrap_or(false);
                    self.dl_token += 1;
                    self.dl = None;
                    if hit {
                        touch_cache(&cache_file);
                        self.player.load_paused(&cache_file.to_string_lossy(), resume_pos);
                    }
                }
            }
            return;
        }

        // 播放目标：
        // - 本地文件：直接播放；
        // - WebDAV 曲目：先流式下载到本地缓存再播放（缓存命中则直接播放）。
        //   Media Foundation 的 HTTP 流在 FLAC 上拖动进度会报 DecodingError，本地文件则完全正常。
        match track.source {
            SourceRef::Local(_) | SourceRef::External => {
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
        match self.list.play_mode {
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
        if self.list.play_mode == PlayMode::SingleLoop {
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
            _ => {
                // 媒体尚未打开（例如恢复的 WebDAV 当前歌曲未缓存、或上次打开失败）：按当前曲目重新起播。
                if let Some(id) = self.current {
                    self.start_track(id);
                    return;
                }
                self.player.play();
            }
        }
        if let Some(w) = &self.ui_waker {
            w.wake();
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
            if self.list.play_mode != m {
                self.list.play_mode = m;
                self.save_list_data();
            }
            self.play_mode_idx = idx;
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
            self.list.position = 0.0;
            self.lyrics = None;
            self.lyric_idx = None;
            self.sync_list_current();
        }
    }

    fn clear_playlist(&mut self) {
        self.playlist.clear();
        self.queue_source = None;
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
                    log::warn(format!("扫描提示：{msg}"));
                    self.toasts.push(msg);
                }
                ScanMsg::Done { generation } if generation == self.scan_token => {
                    self.scanning = false;
                    log::info(format!("曲库扫描完成：{} 首", self.library.len()));
                    self.finish_scan();
                }
                _ => {}
            }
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
                            log::warn(format!("远程曲目缓冲失败：{msg}"));
                            self.toasts.push(format!("远程曲目缓冲失败：{msg}"));
                        }
                    }
                }
            }
        }

        // 歌词批量匹配后台事件
        while let Ok(ev) = self.batch_worker.rx.try_recv() {
            match ev {
                BatchEvent::Scanned(res) => self.batch.apply_scanned(res),
                BatchEvent::Progress(p) => self.batch.apply_progress(p),
                BatchEvent::Batch(batch) => {
                    if let Some(note) = self.batch.apply_batch(batch) {
                        self.toasts.push(note);
                    }
                }
                BatchEvent::Confirmed(index, res) => {
                    let note = self.batch.apply_confirmed(index, res);
                    self.toasts.push(note);
                }
            }
        }

        // 在线歌词搜索结果
        while let Ok(LyricSearchMsg::Done {
            token,
            cache_key,
            query,
            result,
        }) = self.lyric_search_rx.try_recv()
        {
            if token != self.lyric_search_token {
                continue;
            }
            match result {
                Ok(list) => {
                    let n = list.len();
                    let selected = if list.is_empty() { None } else { Some(0) };
                    self.lyric_search_status = LyricSearchStatus::Done { cached: false };
                    self.lyric_search_results = list.clone();
                    self.lyric_search_selected = selected;
                    if let Some(tid) = cache_key {
                        self.lyric_search_cache.insert(
                            tid,
                            LyricSearchCache {
                                query,
                                results: list,
                                selected,
                            },
                        );
                    }
                    log::info(format!("歌词搜索完成：{n} 条结果"));
                }
                Err(e) => {
                    log::warn(format!("歌词搜索失败：{e}"));
                    self.lyric_search_status = LyricSearchStatus::Error(e);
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

        // 定时保存播放进度（秒）到 list.json.gz（每 5 秒一次，仅进度有变化时写盘）：
        // 正常退出时由 `cfg_save_now` 再强制保存一次；播完则归零，下次从头播放。
        if self.last_pos_save.elapsed() >= Duration::from_secs(5) {
            if snap.state == ST_ENDED {
                if self.current.is_some() && self.list.position > 0.05 {
                    self.list.position = 0.0;
                    self.save_list_data();
                }
                self.last_pos_save = Instant::now();
            } else if matches!(snap.state, ST_PLAYING | ST_PAUSED | ST_OPENING) {
                self.save_playback_position();
            }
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

        // 桌面歌词：托盘菜单勾选状态（窗口本体由 update 按配置开关）
        win::set_desktop_lyrics_on(self.cfg.desktop_lyrics);
        win::set_desktop_lyrics_locked(self.cfg.dl_locked);

        // 频谱：环回采集的是系统混音，仅在 DMusic 播放时启用，暂停时平滑落回基线。
        let viz_active = self.cfg.visualizer_show && matches!(snap.state, ST_PLAYING | ST_OPENING);
        self.visualizer.set_active(viz_active);
        if viz_active {
            self.viz_decay_frames = 10;
        }

        // 防抖保存配置
        if self.cfg_dirty && self.last_cfg_save.elapsed() >= Duration::from_millis(800) {
            self.save_cfg();
        }

        // 定时重绘
        let active = self.scanning
            || matches!(snap.state, ST_OPENING | ST_PLAYING)
            || viz_active
            || (self.cfg.visualizer_show && self.viz_decay_frames > 0)
            || self.lyrics_pending.is_some()
            || self.dl.is_some()
            || self.batch.busy
            || matches!(self.lyric_search_status, LyricSearchStatus::Searching)
            || matches!(
                self.update_state,
                UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Extracting
            );
        if active {
            let interval = if viz_active {
                // 频谱播放中按 60fps 重绘；采集线程已把系统定时器精度拉到 1ms。
                Duration::from_millis(16)
            } else {
                if self.viz_decay_frames > 0 {
                    self.viz_decay_frames -= 1;
                }
                Duration::from_millis(50)
            };
            ui.request_repaint_after(interval);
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
            .bg(t.background)
            .drag_window()
            .children(|ui| {
                ui.container(Style::row().gap(8).items_center()).children(|ui| {
                    ui.icon(IconName::Music).size(22).text_color(t.brand());
                    ui.text("音界").text_size(19).font_semibold();
                });
                ui.container(Style::row().w_fill().max_w(430)).children(|ui| {
                    let resp = ui
                        .text_input(&mut self.query)
                        .small()
                        .w_fill()
                        .icon(IconName::Search)
                        .clearable()
                        .placeholder("搜索歌曲、歌手、专辑或文件名")
                        .response();
                    self.search_focused = resp.focused();
                });
                ui.select(&mut self.source_filter, &self.source_opts)
                    .small()
                    .w(196)
                    .tooltip("数据源");
                let count = self.active_visible().len();
                ui.text(format!("{count} 首")).muted().text_sm();
                ui.spacer();
                if self.drop_hovering {
                    let hint = match (&self.drop_hover_pl, self.drop_hover_insert_vis) {
                        (Some(pl), Some(ins)) => {
                            format!("松开插入到歌单「{pl}」第 {} 位", ins + 1)
                        }
                        (Some(pl), None) => format!("松开加入歌单「{pl}」"),
                        (None, _) => format!("松开添加到「{ALL_PLAYLIST_LABEL}」"),
                    };
                    ui.text(hint).text_sm().text_color(t.brand());
                }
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
                let dl_on = self.cfg.desktop_lyrics;
                // 开启：主题色淡底 + 主题色描边 + 主题色图标；关闭：透明底 + 灰图标，状态一眼可见
                let (_, dl_btn_resp) = if dl_on {
                    ui.container(
                        Style::row()
                            .w(30)
                            .h(28)
                            .rounded(6.0)
                            .items_center()
                            .justify_center()
                            .bg(t.accent_soft())
                            .border(1.0, t.brand().alpha(0.60)),
                    )
                    .hover(|s| s.bg(t.brand().alpha(0.30)))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Type).size(14).text_color(t.brand());
                    })
                } else {
                    ui.container(
                        Style::row()
                            .w(30)
                            .h(28)
                            .rounded(6.0)
                            .items_center()
                            .justify_center(),
                    )
                    .hover(|s| s.bg(t.background.mix(t.foreground, 0.09)))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Type).size(14).text_color(t.muted_foreground);
                    })
                };
                ui.tooltip(
                    &dl_btn_resp,
                    if dl_on {
                        "桌面歌词：已开启（红框高亮，点击或按 F12 关闭）"
                    } else {
                        "桌面歌词：已关闭（灰色图标，点击或按 F12 开启）"
                    },
                );
                if dl_btn_resp.clicked() {
                    self.toggle_desktop_lyrics();
                }
                let dl_locked = self.cfg.dl_locked;
                // 锁定状态用高亮底色 + 主题色描边表示（始终同一个锁图标，不再靠图标切换，避免看不懂）
                let (_, lock_resp) = if dl_locked {
                    ui.container(
                        Style::row()
                            .w(30)
                            .h(28)
                            .rounded(6.0)
                            .items_center()
                            .justify_center()
                            .bg(t.accent_soft())
                            .border(1.0, t.brand().alpha(0.60)),
                    )
                    .hover(|s| s.bg(t.brand().alpha(0.30)))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Lock).size(14).text_color(t.brand());
                    })
                } else {
                    ui.container(
                        Style::row()
                            .w(30)
                            .h(28)
                            .rounded(6.0)
                            .items_center()
                            .justify_center(),
                    )
                    .hover(|s| s.bg(t.background.mix(t.foreground, 0.09)))
                    .children_with_response(|ui| {
                        ui.icon(IconName::Lock).size(14).text_color(t.muted_foreground);
                    })
                };
                ui.tooltip(
                    &lock_resp,
                    if dl_locked {
                        "桌面歌词已锁定（高亮，点击穿透），点击解锁"
                    } else {
                        "锁定桌面歌词（锁定后鼠标穿透，不能拖动）"
                    },
                );
                if lock_resp.clicked() {
                    self.cfg.dl_locked = !self.cfg.dl_locked;
                    self.cfg_dirty = true;
                    self.toasts.push(if self.cfg.dl_locked {
                        "桌面歌词已锁定（鼠标穿透）".into()
                    } else {
                        "桌面歌词已解锁（可拖动位置）".into()
                    });
                    if let Some(w) = &self.ui_waker {
                        w.wake();
                    }
                }
                if ui
                    .button("批量匹配歌词")
                    .icon(IconName::Download)
                    .icon_only()
                    .ghost()
                    .tooltip("批量匹配本地文件夹歌词（lrclib.net）")
                    .clicked()
                {
                    ui.open_dialog(batch_match::DIALOG);
                }
                // 主题切换：深色时显示太阳（点击变白），白色时显示月亮（点击变深）
                let light = self.cfg.theme.is_light();
                let theme_icon = if light { IconName::Moon } else { IconName::Sun };
                let theme_tip = if light {
                    "切换为深色主题"
                } else {
                    "切换为白色主题"
                };
                if ui
                    .button("切换主题")
                    .icon(theme_icon)
                    .icon_only()
                    .ghost()
                    .tooltip(theme_tip)
                    .clicked()
                {
                    self.cfg.theme = self.cfg.theme.toggled();
                    self.cfg_dirty = true;
                    ui.set_theme(theme::theme(self.cfg.theme));
                    // 淡入结束后再补一帧，让 800ms 防抖保存把 theme 落盘（空闲时也能存住）。
                    ui.request_repaint_after(Duration::from_millis(900));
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
                        .hover(|s| s.bg(t.danger_soft()))
                        .children_with_response(|ui| {
                            ui.icon(IconName::Close).size(14).text_color(t.danger_text());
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
        // 150（歌单栏）+ 10（间距）+ 300（歌曲列表），两块各自独立成悬浮卡片。
        ui.row().w(460).h_fill().gap(10).children(|ui| {
            self.playlist_rail(ui);
            self.song_list_pane(ui);
        });
    }

    /// 左栏歌单栏（宽 150）：固定「全部」+ 自定义歌单 + 内联新建输入。
    /// 单击只切换左侧歌曲列表，不影响播放队列；双击歌单才用整单替换右侧播放队列并播放。
    fn playlist_rail(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let mut select: Option<String> = None;
        let mut play: Option<String> = None;
        let mut del: Option<String> = None;
        let mut create = false;
        let mut cancel_new = false;
        let mut hovered_now: Option<String> = None;
        self.pl_input_focused = false;
        // 拖入高亮：有文件悬停在歌单栏且松开会加入当前选中的自定义歌单时高亮整个歌单栏
        let drop_target =
            self.drop_hovering && self.drop_hover_pl.is_some() && !self.drop_hover_on_list;

        let rail = ui
            .column()
            .w(150)
            .h_fill()
            .rounded(12.0)
            .bg(if drop_target { t.accent_soft() } else { t.surface })
            .shadow(14, 3, t.shadow)
            .overflow_hidden();
        let rail = if drop_target {
            rail.border(1.5, t.brand())
        } else {
            rail
        };
        let (_, rail_resp) = rail.children_with_response(|ui| {
                if drop_target {
                    ui.container(Style::row().w_fill().px(10).pt(8)).children(|ui| {
                        ui.text("松开加入此歌单")
                            .text_sm()
                            .text_color(t.brand());
                    });
                }
                ui.row()
                    .w_fill()
                    .px(10)
                    .pt(10)
                    .pb(6)
                    .gap(4)
                    .items_center()
                    .children(|ui| {
                        ui.text("歌单").font_semibold();
                        ui.spacer();
                        if ui
                            .button("新建歌单")
                            .icon(IconName::Plus)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("新建歌单（最多 10 个字）")
                            .clicked()
                        {
                            self.pl_new_active = true;
                            self.pl_new_name.clear();
                            self.pl_new_add_track = None;
                            self.pl_new_had_focus = false;
                        }
                    });

                // 新建歌单：内联输入（Enter 确认，失焦取消）
                if self.pl_new_active {
                    ui.container(Style::column().w_fill().px(8).pb(6)).children(|ui| {
                        let resp = ui
                            .text_input(&mut self.pl_new_name)
                            .placeholder("歌单名称")
                            .max_length(PLAYLIST_NAME_MAX)
                            .counter()
                            .small()
                            .autofocus()
                            .w_fill()
                            .response();
                        if resp.focused() {
                            self.pl_new_had_focus = true;
                            self.pl_input_focused = true;
                        }
                        if resp.submitted() {
                            create = true;
                        } else if self.pl_new_had_focus && resp.lost_focus() {
                            cancel_new = true;
                        }
                    });
                }

                let active = self.list.active_playlist.clone();
                let hover = self.pl_hover.clone();
                let rows: Vec<(String, String)> = {
                    let mut v = Vec::with_capacity(self.list.playlists.len() + 1);
                    v.push((String::new(), ALL_PLAYLIST_LABEL.to_string()));
                    for p in &self.list.playlists {
                        v.push((p.name.clone(), p.name.clone()));
                    }
                    v
                };

                ui.scroll().w_fill().h_fill().children(|ui| {
                    ui.column().w_fill().gap(2).px(6).children(|ui| {
                        for (key, label) in &rows {
                            let is_sel = active == *key;
                            let is_hover = hover.as_deref() == Some(key.as_str());
                            let row = ui
                                .row()
                                .w_fill()
                                .h(34)
                                .px(8)
                                .gap(6)
                                .rounded(6.0)
                                .items_center()
                                .hover(|s| s.bg(t.background.mix(t.foreground, 0.07)));
                            let row = if is_sel { row.bg(t.accent_soft()) } else { row };
                            let (del_clicked, resp) = row.children_with_response(|ui| {
                                ui.icon(IconName::List)
                                    .size(14)
                                    .text_color(if is_sel { t.brand() } else { t.muted_foreground });
                                ui.text(label.clone())
                                    .text_sm()
                                    .truncate()
                                    .w_fill()
                                    .text_color(if is_sel { t.accent_text() } else { t.foreground });
                                // 删除按钮仅在鼠标悬停（上一帧）时显示，避免长期占用 150px 宽度。
                                if is_hover && !key.is_empty() {
                                    ui.button("删除歌单")
                                        .icon(IconName::Close)
                                        .icon_only()
                                        .ghost()
                                        .small()
                                        .tooltip("删除歌单")
                                        .clicked()
                                } else {
                                    false
                                }
                            });
                            if resp.hovered() {
                                hovered_now = Some(key.clone());
                            }
                            if del_clicked {
                                del = Some(key.clone());
                            } else if resp.clicked() {
                                let now = Instant::now();
                                let is_double = self
                                    .last_pl_row_click
                                    .as_ref()
                                    .map(|(k, at)| {
                                        k == key
                                            && now.duration_since(*at) <= Duration::from_millis(500)
                                    })
                                    .unwrap_or(false);
                                if is_double {
                                    self.last_pl_row_click = None;
                                    play = Some(key.clone());
                                } else {
                                    self.last_pl_row_click = Some((key.clone(), now));
                                }
                                select = Some(key.clone());
                            }
                        }
                    });
                });
            });
        // 记录歌单栏外框矩形，供拖入命中判断（下一帧使用）
        let rail_rect = rail_resp.rect();
        self.pl_rail_rect = Some((rail_rect.x, rail_rect.y, rail_rect.w, rail_rect.h));

        // 新建输入：确认 / 取消
        if create {
            let name = self.pl_new_name.trim().to_string();
            let add = self.pl_new_add_track;
            if self.create_playlist(&name, add) {
                self.pl_new_add_track = None;
                self.pl_new_active = false;
                self.pl_new_name.clear();
                self.pl_new_had_focus = false;
                self.select_playlist(&name);
            }
        } else if cancel_new {
            self.pl_new_active = false;
            self.pl_new_name.clear();
            self.pl_new_add_track = None;
            self.pl_new_had_focus = false;
        }
        // 单击选中 / 双击播放该歌单
        if let Some(name) = select {
            let from_double = play.as_deref() == Some(name.as_str());
            self.select_playlist(&name);
            if from_double {
                self.play_from_playlist(&name, None);
            }
        }
        if let Some(name) = del {
            self.pl_delete = Some(name);
            ui.open_dialog(DIALOG_DELETE_PLAYLIST);
        }
        if hovered_now != self.pl_hover {
            self.pl_hover = hovered_now;
            ui.request_repaint();
        }
    }

    /// 删除歌单确认框（危险操作，需二次确认）。
    fn delete_playlist_dialog(&mut self, ui: &mut Ui<'_>) {
        let Some(name) = self.pl_delete.clone() else {
            return;
        };
        let confirmed = ui
            .alert_dialog(DIALOG_DELETE_PLAYLIST, format!("删除歌单「{name}」？"))
            .description("仅删除歌单本身，不会删除歌曲文件，也不影响正在播放的列表。")
            .confirm("删除")
            .cancel("取消")
            .danger()
            .confirmed();
        if confirmed {
            self.delete_playlist(&name);
            self.pl_delete = None;
        } else if !ui.is_dialog_open(DIALOG_DELETE_PLAYLIST) {
            self.pl_delete = None;
        }
    }

    /// 左栏歌曲列表（宽 300）：显示当前选中歌单（或「全部」）的曲目。
    fn song_list_pane(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let visible = self.active_visible();
        let stripe = t.background.mix(t.foreground, 0.03);
        // 白色主题：歌曲行不用隔行底色（白底上灰条过重），统一白底、不加分隔线，保持简约。
        let light_flat = self.cfg.theme.is_light();
        let active_key = self.list.active_playlist.clone();
        let active_name = Self::playlist_display_name(&active_key).to_string();
        let in_custom_pl = !active_key.is_empty();
        let pl_entries = if in_custom_pl {
            self.list
                .playlists
                .iter()
                .find(|p| p.name == active_key)
                .map(|p| p.tracks.len())
                .unwrap_or(0)
        } else {
            0
        };
        let src_label = self
            .source_opts
            .iter()
            .find(|(v, _)| *v == self.source_filter)
            .map(|(_, l)| l.clone())
            .unwrap_or_else(|| "曲库".into());
        let can_locate = self
            .current
            .is_some_and(|id| visible.iter().any(|&li| self.library[li].id == id));

        // 拖入高亮：文件悬停在歌曲列表栏内且会加入当前自定义歌单时，高亮整个歌曲列表栏
        let drop_here = self.drop_hovering
            && self.drop_hover_on_list
            && self.drop_hover_pl.is_some();
        let pane = ui
            .column()
            .w(300)
            .h_fill()
            .rounded(12.0)
            .bg(if drop_here { t.accent_soft() } else { t.surface })
            .shadow(14, 3, t.shadow)
            .overflow_hidden();
        let pane = if drop_here {
            pane.border(1.5, t.brand())
        } else {
            pane
        };
        let (_, pane_resp) = pane.children_with_response(|ui| {
                ui.row()
                    .w_fill()
                    .px(14)
                    .py(10)
                    .gap(8)
                    .items_center()
                    .children(|ui| {
                        ui.text(active_name).font_semibold().truncate();
                        let sub = if in_custom_pl {
                            format!("{} 首", visible.len())
                        } else {
                            format!("{} 首 · {}", visible.len(), src_label)
                        };
                        ui.text(sub).muted().text_sm().truncate();
                        ui.spacer();
                        if ui
                            .button("定位正在播放")
                            .icon(IconName::Locate)
                            .icon_only()
                            .ghost()
                            .small()
                            .disabled(!can_locate)
                            .tooltip("定位正在播放的歌曲")
                            .clicked()
                        {
                            self.lib_locate_pending = true;
                            ui.request_repaint();
                        }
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
                    if in_custom_pl && pl_entries == 0 {
                        // 自定义歌单还没有任何歌曲
                        ui.column()
                            .fill()
                            .items_center()
                            .justify_center()
                            .gap(8)
                            .px(20)
                            .children(|ui| {
                                ui.icon(IconName::List)
                                    .size(30)
                                    .text_color(t.muted_foreground);
                                ui.text("这个歌单还是空的")
                                    .muted()
                                    .text_align(Align::Center);
                                ui.text("在「全部」里点歌曲右侧的 ⋯，选择「添加到歌单」")
                                    .muted()
                                    .text_sm()
                                    .text_align(Align::Center);
                            });
                    } else if in_custom_pl
                        && self.query.trim().is_empty()
                        && self.source_filter == 0
                    {
                        // 歌单有记录，但歌曲当前都不在曲库（文件被移走 / 数据源离线）
                        ui.column()
                            .fill()
                            .items_center()
                            .justify_center()
                            .gap(8)
                            .px(20)
                            .children(|ui| {
                                ui.icon(IconName::MusicNote)
                                    .size(30)
                                    .text_color(t.muted_foreground);
                                ui.text("歌单里的歌曲暂不可用").muted();
                                ui.text("可能文件被移动，或对应的数据源尚未扫描完成")
                                    .muted()
                                    .text_sm()
                                    .text_align(Align::Center);
                            });
                    } else {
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
                    }
                } else {
                    let mut click_play: Option<usize> = None;
                    let mut menu_act: Option<SongMenuAction> = None;
                    let current = self.current;
                    // 拖入悬停时在列表中显示插入位置指示线（仅自定义歌单目标）
                    let hover_insert = if drop_here && in_custom_pl {
                        self.drop_hover_insert_vis
                    } else {
                        None
                    };
                    let row_count = visible.len();
                    let list_resp = ui.list(visible.len()).row_height(SONG_ROW_H).fill().show(|ui, row| {
                        if let Some(ins) = hover_insert {
                            if row == ins && ins < row_count {
                                ui.container(
                                    Style::row()
                                        .absolute()
                                        .top(0.0)
                                        .inset_x(0.0)
                                        .h(2.0)
                                        .bg(t.brand()),
                                )
                                .children(|_| {});
                            } else if ins == row_count && row + 1 == row_count {
                                ui.container(
                                    Style::row()
                                        .absolute()
                                        .bottom(0.0)
                                        .inset_x(0.0)
                                        .h(2.0)
                                        .bg(t.brand()),
                                )
                                .children(|_| {});
                            }
                        }
                        let li = visible[row];
                        let (track_id, title, sub, fmt, has_lyrics, is_local, dur_txt, size) = {
                            let track = &self.library[li];
                            (
                                track.id,
                                track.title.clone(),
                                track.subtitle(),
                                track.format.clone(),
                                !matches!(track.lyrics, LyricsSource::None),
                                track.source.is_local_file(),
                                if track.duration > 0.0 {
                                    fmt_time(track.duration)
                                } else {
                                    String::new()
                                },
                                track.size,
                            )
                        };
                        let is_cur = current == Some(track_id);
                        let bg = if is_cur {
                            t.accent_soft()
                        } else if !light_flat && row % 2 == 1 {
                            stripe
                        } else {
                            t.surface
                        };
                        let num = format!("{}", row + 1);
                        let added: Vec<(String, bool)> = self
                            .list
                            .playlists
                            .iter()
                            .map(|p| (p.name.clone(), self.playlist_has_track(&p.name, track_id)))
                            .collect();
                        let (more_pressed, resp) = ui
                            .row()
                            .w_fill()
                            .h_fill()
                            .px(10)
                            .gap(8)
                            .items_center()
                            .bg(bg)
                            .hover(|s| s.bg(t.background.mix(t.foreground, 0.06)))
                            .children_with_response(|ui| {
                                // 序号去掉圆形底、缩小并靠左，给歌名腾出宽度。
                                ui.container(Style::row().w(20).items_center().justify_center())
                                    .children(|ui| {
                                        if is_cur {
                                            ui.icon(IconName::Music)
                                                .size(14)
                                                .text_color(t.brand());
                                        } else {
                                            ui.text(num)
                                                .text_size(12.0)
                                                .text_color(t.muted_foreground);
                                        }
                                    });
                                ui.column()
                                    .fill()
                                    .gap(2)
                                    .justify_center()
                                    .children(|ui| {
                                        ui.row()
                                            .w_fill()
                                            .gap(6)
                                            .items_center()
                                            .children(|ui| {
                                                ui.text(title)
                                                    .font_medium()
                                                    .text_color(if is_cur {
                                                        t.accent_text()
                                                    } else {
                                                        t.foreground
                                                    })
                                                    .truncate()
                                                    .w_fill();
                                                if !dur_txt.is_empty() {
                                                    ui.text(dur_txt)
                                                        .text_size(12.0)
                                                        .text_color(t.muted_foreground);
                                                }
                                            });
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
                                                } else {
                                                    ui.spacer();
                                                }
                                                // 品质徽标（FLAC / MP3 等）放在第二排，紧挨「词」徽标。
                                                // 白色主题：灰底胶囊在白底上过重，改为纯淡灰文字（无底色 / 内边距）。
                                                if !fmt.is_empty() {
                                                    // 原右栏「文件大小」胶囊挪到格式徽标的悬停提示里。
                                                    let badge_resp = if light_flat {
                                                        ui.text(fmt.clone())
                                                            .text_sm()
                                                            .muted()
                                                            .response()
                                                    } else {
                                                        let (_, r) = ui
                                                            .container(
                                                                Style::row()
                                                                    .px(6)
                                                                    .py(2)
                                                                    .rounded(6.0)
                                                                    .bg(t.background
                                                                        .mix(t.foreground, 0.07)),
                                                            )
                                                            .children_with_response(|ui| {
                                                                ui.text(fmt.clone())
                                                                    .text_sm()
                                                                    .muted();
                                                            });
                                                        r
                                                    };
                                                    if size > 0 {
                                                        ui.tooltip(
                                                            &badge_resp,
                                                            format!(
                                                                "文件大小：{}（{} 字节）",
                                                                fmt_bytes(size),
                                                                fmt_thousands(size)
                                                            ),
                                                        );
                                                    }
                                                }
                                                if has_lyrics {
                                                    ui.container(
                                                        Style::row()
                                                            .px(4)
                                                            .py(0)
                                                            .rounded(6.0)
                                                            .bg(t.accent_soft()),
                                                    )
                                                    .children(|ui| {
                                                        ui.text("词")
                                                            .text_size(12.0)
                                                            .font_medium()
                                                            .text_color(t.accent_text());
                                                    });
                                                }
                                            });
                                    });
                                // 原「+」改为菜单按钮：添加到歌单 / 从歌单移除 / 搜索替换歌词 / 打开所在目录
                                let more_resp = ui
                                    .button("歌曲菜单")
                                    .icon(IconName::More)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("歌曲详情、添加到歌单、编辑歌曲信息、搜索替换歌词、打开所在目录")
                                    .response();
                                let more_pressed = more_resp.clicked() || more_resp.pressed();
                                ui.dropdown_menu(&more_resp)
                                    .align(Align::End)
                                    .children(|ui| {
                                        if let Some(a) = song_menu_add_to_playlist(
                                            ui,
                                            track_id,
                                            &added,
                                        ) {
                                            menu_act = Some(a);
                                        }
                                        if in_custom_pl
                                            && ui
                                                .menu_item("从歌单移除")
                                                .icon(IconName::MinusCircle)
                                                .clicked()
                                        {
                                            menu_act =
                                                Some(SongMenuAction::RemoveFromPlaylist {
                                                    id: track_id,
                                                    pl: active_key.clone(),
                                                });
                                        }
                                        ui.menu_separator();
                                        if let Some(a) =
                                            song_menu_track_tools(ui, track_id, is_local)
                                        {
                                            menu_act = Some(a);
                                        }
                                    });
                                more_pressed
                            });
                        if !more_pressed && resp.clicked() {
                            click_play = Some(li);
                        }
                    });
                    // 记录列表滚动视口几何，供拖入时把投放纵坐标换算成插入行下标（下一帧使用）
                    if let (Some(m), Some(vp)) =
                        (ui.scroll_metrics(&list_resp), ui.scroll_viewport(&list_resp))
                    {
                        self.drop_list_geom = Some((vp.y, m.offset, row_count));
                    }
                    if self.lib_locate_pending {
                        if let Some(_row) = current.and_then(|id| {
                            visible.iter().position(|&li| self.library[li].id == id)
                        }) {
                            if let Some(m) = ui.scroll_metrics(&list_resp) {
                                // 让当前播放行中心对准视口中心；首尾附近由 offset 夹取限制。
                                let n = visible.len().max(1) as f32;
                                let row_h = if m.extent > 0.0 { m.extent / n } else { 58.0 };
                                let target = (_row as f32 * row_h + row_h * 0.5
                                    - m.viewport * 0.5)
                                    .clamp(0.0, m.max_offset());
                                ui.set_scroll_offset(&list_resp, target);
                                self.lib_locate_pending = false;
                                ui.request_repaint();
                            } else {
                                // 列表还没完成首次布局：下一帧再试。
                                ui.request_repaint();
                            }
                        } else {
                            self.lib_locate_pending = false;
                        }
                    }
                    if let Some(act) = menu_act {
                        self.run_song_menu_action(act, ui);
                    }
                    if let Some(li) = click_play {
                        // 左栏歌曲：单击不播放（仅记下点击时间），短时间内再次单击同一首（双击）才播放。
                        // 双击后右侧播放列表变成当前歌单（或「全部」）的完整曲目列表，并从该曲开播。
                        let id = self.library[li].id;
                        let now = Instant::now();
                        let is_double = self
                            .last_lib_click
                            .map(|(lid, at)| {
                                lid == id
                                    && now.duration_since(at) <= Duration::from_millis(500)
                            })
                            .unwrap_or(false);
                        if is_double {
                            self.last_lib_click = None;
                            let key = self.list.active_playlist.clone();
                            self.play_from_playlist(&key, Some(id));
                        } else {
                            self.last_lib_click = Some((id, now));
                        }
                    }
                }
            });
        // 记录歌曲列表栏外框矩形，供拖入命中判断（下一帧使用）
        let pane_rect = pane_resp.rect();
        self.pl_list_rect = Some((pane_rect.x, pane_rect.y, pane_rect.w, pane_rect.h));
    }

    // -----------------------------------------------------------------------
    // 中栏：播放器

    fn center_panel(&mut self, ui: &mut Ui<'_>, h: f32) {
        let t = ui.theme();
        let (grad_from, grad_mid, grad_to) = theme::panel_gradient(self.cfg.theme);
        let bg_grad = Gradient::linear(160.0, grad_from, grad_to).via(grad_mid);
        let cur: Option<Track> = self
            .current
            .and_then(|id| self.lib_index.get(&id))
            .and_then(|&i| self.library.get(i))
            .cloned();
        let src_label = cur.as_ref().map(|t| self.track_source_label(t)).unwrap_or_default();
        let mut trigger_lyric_search = false;
        let _ = h;

        ui.column()
            .fill()
            .h_fill()
            .rounded(12.0)
            .bg_gradient(bg_grad)
            .shadow(14, 3, t.shadow)
            .overflow_hidden()
            .px(28)
            .py(18)
            .gap(8)
            .children(|ui| {
                // 歌词头：左「歌手 - 歌名」/ 右 字号加减 + 各开关（原「歌词」标题与字号数字已移除）
                let mut open_full = false;
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        if let Some(tr) = &cur {
                            // 歌手最多显示 15 个字（超出加省略号），把宽度留给歌名。
                            let artist = tr.artist.trim();
                            let artist_disp = if artist.chars().count() > 15 {
                                format!("{}…", artist.chars().take(15).collect::<String>())
                            } else {
                                artist.to_string()
                            };
                            let name = if artist_disp.is_empty() {
                                tr.title.clone()
                            } else {
                                format!("{artist_disp} - {}", tr.title)
                            };
                            ui.text(name).font_semibold().truncate();
                        }
                        if self.lyrics_pending.is_some() {
                            ui.spinner();
                            ui.text("正在加载歌词…").muted().text_sm();
                        } else if let Some(l) = &self.lyrics
                            && !l.synced
                            && !l.lines.is_empty()
                        {
                            ui.text("未同步").muted().text_sm();
                        }
                    });
                    if ui
                        .button("缩小歌词字号")
                        .icon(IconName::Minus)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("缩小歌词字号（记录到 config.json）")
                        .clicked()
                    {
                        self.adjust_mid_lyric_font(-1.0);
                    }
                    if ui
                        .button("放大歌词字号")
                        .icon(IconName::Plus)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("放大歌词字号（记录到 config.json）")
                        .clicked()
                    {
                        self.adjust_mid_lyric_font(1.0);
                    }
                    if icon_toggle(
                        ui,
                        IconName::Mouse,
                        self.cfg.lyric_click_seek,
                        if self.cfg.lyric_click_seek {
                            "歌词点击跳转：已开启（点击歌词行跳到对应时间，点击关闭）"
                        } else {
                            "歌词点击跳转：已关闭（点击开启）"
                        },
                    ) {
                        self.cfg.lyric_click_seek = !self.cfg.lyric_click_seek;
                        self.cfg_dirty = true;
                        self.save_cfg();
                    }
                    if icon_toggle(
                        ui,
                        IconName::ChevronUpDown,
                        self.cfg.lyric_auto_scroll,
                        if self.cfg.lyric_auto_scroll {
                            "歌词自动滚动：已开启（跟随当前行，点击关闭）"
                        } else {
                            "歌词自动滚动：已关闭（点击开启）"
                        },
                    ) {
                        self.cfg.lyric_auto_scroll = !self.cfg.lyric_auto_scroll;
                        if self.cfg.lyric_auto_scroll {
                            self.lyric_scroll_to = self.lyric_idx.or(Some(0));
                            self.lyric_manual_until = None;
                        }
                        self.cfg_dirty = true;
                        self.save_cfg();
                    }
                    if icon_toggle(
                        ui,
                        IconName::VolumeHigh,
                        self.cfg.visualizer_show,
                        if self.cfg.visualizer_show {
                            "频谱显示：已开启（点击关闭；样式可在设置里切换或选「关闭」）"
                        } else {
                            "频谱显示：已关闭（点击开启）"
                        },
                    ) {
                        self.toggle_visualizer();
                    }
                    if ui
                        .button("搜索歌词")
                        .icon(IconName::Search)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("搜索歌词（lrclib.net）")
                        .disabled(self.current.is_none())
                        .clicked()
                    {
                        trigger_lyric_search = true;
                    }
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

                // 歌词体（占满中栏；上下等量留白，使高亮行始终居中）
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
                                if ui
                                    .button("搜索歌词")
                                    .icon(IconName::Search)
                                    .outline()
                                    .small()
                                    .tooltip("在 lrclib.net 搜索歌词并保存为同目录同名 .lrc")
                                    .clicked()
                                {
                                    trigger_lyric_search = true;
                                }
                                ui.text("从 lrclib.net 搜索，选中后保存为同目录同名 .lrc")
                                    .muted()
                                    .text_sm();
                            }
                        });
                } else {
                    let cur = self.lyric_idx;
                    let synced = self.lyrics.as_ref().map(|l| l.synced).unwrap_or(false);
                    let click_seek = self.cfg.lyric_click_seek;
                    // 主界面歌词字号（config.json 的 mid_lyric_font_size）：非当前行用基准字号，
                    // 当前行略大且加粗，行高随字号同比放大，保持自动滚动居中计算一致。
                    let fs = self.cfg.mid_lyric_font_size.clamp(10.0, 40.0);
                    let row_h = (fs * 2.2 + 8.0).max(26.0);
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
                                    t.accent_text()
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
                                            el.text_size(fs + 3.0).font_semibold();
                                        } else {
                                            el.text_size(fs);
                                        }
                                    });
                                if row_resp.clicked() && synced && click_seek {
                                    seek_to = Some(time);
                                }
                            }
                            if pad > 0.0 {
                                ui.container(Style::column().w_fill().h(pad))
                                    .children(|_| {});
                            }
                        });
                    if let Some(m) = ui.scroll_metrics(&resp) {
                        let new_pad = ((m.viewport - row_h) / 2.0).max(0.0);
                        let pad_changed = (new_pad - self.lyric_pad_h).abs() > 0.5;
                        self.lyric_pad_h = new_pad;
                        follow_lyric_scroll(
                            ui,
                            &resp,
                            &mut self.lyric_manual_until,
                            &mut self.lyric_scroll_to,
                            synced,
                            cur,
                            row_h,
                            pad_changed,
                            self.cfg.lyric_auto_scroll,
                        );
                    }
                    if let Some(t) = seek_to {
                        self.lyric_manual_until = None;
                        self.seek_to(t);
                    }
                }

                // 实时频谱带（歌词区底部、进度条上方；左右各让出 46px 时间标签 + 10px 间距，与进度条等宽）
                if self.cfg.visualizer_show {
                    let bands = self.visualizer.bands();
                    ui.container(Style::row().w_fill().px(56)).children(|ui| {
                        visualizer::paint(ui, &bands, self.cfg.visualizer_style, 104.0);
                    });
                }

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
                ui.container(Style::row().w_fill().gap(10).items_center()).children(|ui| {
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

                // 控制区：左占位 / 中间控制组（保持居中）/ 最右侧播放列表按钮
                let state = snap.state;
                let is_playing = matches!(state, ST_PLAYING | ST_OPENING);
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.container(Style::row().w_fill()).children(|_| {});
                    ui.row().gap(8).items_center().children(|ui| {
                    let sel = ui
                        .select(&mut self.play_mode_idx, &MODE_OPTS)
                        .small()
                        .w(100)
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
                                .size(46, 46)
                                .rounded(999.0)
                                .bg(t.accent_fill())
                                .items_center()
                                .justify_center()
                                .shadow(14, 5, t.brand().alpha(0.35)),
                        )
                        .hover(|s| s.bg(t.accent_hover))
                        .children_with_response(|ui| {
                            let icon = if is_playing {
                                IconName::Pause
                            } else {
                                IconName::Play
                            };
                            ui.icon(icon).size(20).text_color(t.accent_foreground);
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
                    let v = ui.slider(&mut self.volume, 0.0..=1.0).w(76);
                    if v.changed() {
                        if self.volume > 0.0 {
                            self.last_volume = self.volume;
                        }
                        self.player.set_volume(self.volume);
                        self.cfg.volume = self.volume;
                        self.cfg_dirty = true;
                    }
                    // 当前播放曲目的「⋯」菜单：与左栏歌曲菜单一致（添加到歌单 / 搜索替换歌词 / 打开所在目录）。
                    if let Some(track) = cur.clone() {
                        let track_id = track.id;
                        let is_local = track.source.is_local_file();
                        let added: Vec<(String, bool)> = self
                            .list
                            .playlists
                            .iter()
                            .map(|p| (p.name.clone(), self.playlist_has_track(&p.name, track_id)))
                            .collect();
                        let more_resp = ui
                            .button("歌曲菜单")
                            .icon(IconName::More)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("歌曲详情、添加到歌单、编辑歌曲信息、搜索替换歌词、打开所在目录")
                            .response();
                        let mut act: Option<SongMenuAction> = None;
                        ui.dropdown_menu(&more_resp)
                            .align(Align::End)
                            .children(|ui| {
                                if let Some(a) =
                                    song_menu_add_to_playlist(ui, track_id, &added)
                                {
                                    act = Some(a);
                                }
                                ui.menu_separator();
                                if let Some(a) = song_menu_track_tools(ui, track_id, is_local)
                                {
                                    act = Some(a);
                                }
                            });
                        if let Some(a) = act {
                            self.run_song_menu_action(a, ui);
                        }
                    } else {
                        ui.button("歌曲菜单")
                            .icon(IconName::More)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("歌曲详情、添加到歌单、编辑歌曲信息、搜索替换歌词、打开所在目录")
                            .disabled(true);
                    }
                    });
                    // 最右侧：播放列表按钮，点击从窗口右侧弹出播放列表 sheet。
                    ui.container(Style::row().w_fill().justify_end()).children(|ui| {
                        if ui
                            .button("播放列表")
                            .icon(IconName::List)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("播放列表")
                            .clicked()
                        {
                            ui.open_dialog(DIALOG_PLAYLIST);
                        }
                    });
                });

                if let Some(track) = &cur {
                    // 底行固定显示：格式 · 音质 · 大小 · 来源 · 文件名（缺项省略）；
                    // 当前远程曲目正在缓冲时改为显示缓冲进度（强调色）。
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
                        ui.text(txt)
                            .text_sm()
                            .text_color(t.accent_text())
                            .truncate()
                            .w_fill()
                            .text_align(Align::Center);
                    } else {
                        let mut parts: Vec<String> = Vec::new();
                        if !track.format.is_empty() {
                            parts.push(track.format.clone());
                        }
                        if !track.quality.is_empty() {
                            parts.push(track.quality.clone());
                        }
                        if track.size > 0 {
                            parts.push(fmt_bytes(track.size));
                        }
                        if !src_label.is_empty() {
                            parts.push(src_label.clone());
                        }
                        if !track.file_name.is_empty() {
                            parts.push(track.file_name.clone());
                        }
                        ui.text(parts.join(" · "))
                            .text_sm()
                            .muted()
                            .truncate()
                            .w_fill()
                            .text_align(Align::Center);
                    }
                }
            });
        if trigger_lyric_search {
            self.open_lyric_search(ui);
        }
    }

    // -----------------------------------------------------------------------
    // 播放列表 sheet（从窗口右侧滑出，模态；原右栏的队列整体搬到这里）

    fn playlist_sheet(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let stripe = t.background.mix(t.foreground, 0.03);
        let light_flat = self.cfg.theme.is_light();
        let src_txt = match &self.queue_source {
            Some(k) if k.is_empty() => format!(
                "来自「{}」 · {} 首",
                ALL_PLAYLIST_LABEL,
                self.playlist.len()
            ),
            Some(k) => format!("来自歌单「{k}」 · {} 首", self.playlist.len()),
            None => format!("{} 首", self.playlist.len()),
        };
        let can_locate = self
            .current
            .is_some_and(|id| self.playlist.contains(&id));
        let mut clear_clicked = false;
        let _ = ui
            .sheet(DIALOG_PLAYLIST)
            .title("播放列表")
            .side(Side::Right)
            .size(384.0)
            .children(|ui| {
                // 队列来源与首数 + 定位正在播放 / 清空播放列表 / 收起
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    ui.text(src_txt.clone())
                        .muted()
                        .text_sm()
                        .truncate()
                        .w_fill();
                    if ui
                        .button("定位正在播放")
                        .icon(IconName::Locate)
                        .icon_only()
                        .ghost()
                        .small()
                        .disabled(!can_locate)
                        .tooltip("定位正在播放的歌曲")
                        .clicked()
                    {
                        self.pl_locate_pending = true;
                        ui.request_repaint();
                    }
                    clear_clicked = ui
                        .button("清空播放列表")
                        .icon(IconName::Trash)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("清空播放列表")
                        .disabled(self.playlist.is_empty())
                        .clicked();
                    if ui
                        .button("收起播放列表")
                        .icon(IconName::Close)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("收起播放列表（Esc）")
                        .clicked()
                    {
                        ui.close_dialog(DIALOG_PLAYLIST);
                    }
                });
                ui.separator();

                if self.playlist.is_empty() {
                    ui.container(
                        Style::row()
                            .w_fill()
                            .fill()
                            .items_center()
                            .justify_center(),
                    )
                    .children(|ui| {
                        ui.text("播放列表是空的 · 双击左侧歌单或歌曲开始播放")
                            .muted()
                            .text_sm();
                    });
                } else {
                    let mut play_pos: Option<usize> = None;
                    let mut remove_pos: Option<usize> = None;
                    let mut pl_menu_act: Option<SongMenuAction> = None;
                    let current = self.current;
                    let pl_len = self.playlist.len();
                    let pl_list_resp = ui.list(pl_len).row_height(50).fill().show(|ui, pos| {
                        let id = self.playlist[pos];
                        let Some(&li) = self.lib_index.get(&id) else {
                            return;
                        };
                        let track = &self.library[li];
                        let is_cur = current == Some(id);
                        let bg = if is_cur {
                            t.accent_soft()
                        } else if !light_flat && pos % 2 == 1 {
                            stripe
                        } else {
                            t.surface
                        };
                        let title = track.title.clone();
                        let sub = track.artist.clone();
                        let added: Vec<(String, bool)> = self
                            .list
                            .playlists
                            .iter()
                            .map(|p| (p.name.clone(), self.playlist_has_track(&p.name, id)))
                            .collect();
                        let ((rm, more_pressed, row_act), resp) = ui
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
                                    ui.icon(IconName::Music).size(16).text_color(t.brand());
                                } else {
                                    ui.text(format!("{}", pos + 1)).muted().text_sm().w(18);
                                }
                                ui.column().fill().gap(0).justify_center().children(|ui| {
                                    ui.text(title)
                                        .text_sm()
                                        .font_medium()
                                        .text_color(if is_cur { t.accent_text() } else { t.foreground })
                                        .truncate()
                                        .w_fill();
                                    if !sub.is_empty() {
                                        ui.text(sub).text_sm().muted().truncate().w_fill();
                                    }
                                });
                                // 「⋯」菜单：添加到歌单 / 从播放列表移除。
                                let more_resp = ui
                                    .button("歌曲菜单")
                                    .icon(IconName::More)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("歌曲详情、添加到歌单、从播放列表移除")
                                    .response();
                                let more_pressed =
                                    more_resp.clicked() || more_resp.pressed();
                                let mut rm_menu = false;
                                let mut act: Option<SongMenuAction> = None;
                                ui.dropdown_menu(&more_resp)
                                    .align(Align::End)
                                    .children(|ui| {
                                        if let Some(a) =
                                            song_menu_add_to_playlist(ui, id, &added)
                                        {
                                            act = Some(a);
                                        }
                                        ui.menu_separator();
                                        if ui
                                            .menu_item("从播放列表移除")
                                            .icon(IconName::Close)
                                            .clicked()
                                        {
                                            rm_menu = true;
                                        }
                                    });
                                (rm_menu, more_pressed, act)
                            });
                        if let Some(a) = row_act {
                            pl_menu_act = Some(a);
                        }
                        if rm {
                            remove_pos = Some(pos);
                        } else if !more_pressed && resp.clicked() {
                            play_pos = Some(pos);
                        }
                    });
                    if self.pl_locate_pending {
                        if let Some(row) = current
                            .and_then(|id| self.playlist.iter().position(|&x| x == id))
                        {
                            if let Some(m) = ui.scroll_metrics(&pl_list_resp) {
                                // 让当前播放行中心对准视口中心；首尾附近由 offset 夹取限制。
                                let n = pl_len.max(1) as f32;
                                let row_h = if m.extent > 0.0 { m.extent / n } else { 50.0 };
                                let target = (row as f32 * row_h + row_h * 0.5
                                    - m.viewport * 0.5)
                                    .clamp(0.0, m.max_offset());
                                ui.set_scroll_offset(&pl_list_resp, target);
                                self.pl_locate_pending = false;
                                ui.request_repaint();
                            } else {
                                // 列表还没完成首次布局：下一帧再试。
                                ui.request_repaint();
                            }
                        } else {
                            self.pl_locate_pending = false;
                        }
                    }
                    if let Some(act) = pl_menu_act {
                        self.run_song_menu_action(act, ui);
                    }
                    if let Some(p) = remove_pos {
                        self.remove_from_playlist(p);
                    } else if let Some(p) = play_pos {
                        if let Some(&id) = self.playlist.get(p) {
                            // 右侧播放列表同样单击不播放，500ms 内再次单击同一首（双击）才播放。
                            let now = Instant::now();
                            let is_double = self
                                .last_pl_click
                                .map(|(lid, at)| {
                                    lid == id
                                        && now.duration_since(at) <= Duration::from_millis(500)
                                })
                                .unwrap_or(false);
                            if is_double {
                                self.last_pl_click = None;
                                self.start_track(id);
                            } else {
                                self.last_pl_click = Some((id, now));
                            }
                        }
                    }
                }

            });
        if clear_clicked {
            self.clear_playlist();
        }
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

        let (grad_from, grad_mid, grad_to) = theme::fullscreen_gradient(self.cfg.theme);
        let bg = Gradient::linear(180.0, grad_from, grad_to).via(grad_mid);

        let mut seek_to: Option<f64> = None;
        let mut do_prev = false;
        let mut do_next = false;
        let mut do_toggle = false;
        let mut do_exit = false;
        let mut open_search = false;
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
                            .bg(t.accent_soft())
                            .items_center()
                            .justify_center(),
                    )
                    .children(|ui| {
                        ui.icon(IconName::Music).size(18).text_color(t.brand());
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
                    if icon_toggle(
                        ui,
                        IconName::Mouse,
                        self.cfg.lyric_click_seek,
                        if self.cfg.lyric_click_seek {
                            "歌词点击跳转：已开启（点击歌词行跳到对应时间，点击关闭）"
                        } else {
                            "歌词点击跳转：已关闭（点击开启）"
                        },
                    ) {
                        self.cfg.lyric_click_seek = !self.cfg.lyric_click_seek;
                        self.cfg_dirty = true;
                        self.save_cfg();
                    }
                    if icon_toggle(
                        ui,
                        IconName::ChevronUpDown,
                        self.cfg.lyric_auto_scroll,
                        if self.cfg.lyric_auto_scroll {
                            "歌词自动滚动：已开启（跟随当前行，点击关闭）"
                        } else {
                            "歌词自动滚动：已关闭（点击开启）"
                        },
                    ) {
                        self.cfg.lyric_auto_scroll = !self.cfg.lyric_auto_scroll;
                        if self.cfg.lyric_auto_scroll {
                            self.lyric_scroll_to = self.lyric_idx.or(Some(0));
                            self.lyric_manual_until = None;
                        }
                        self.cfg_dirty = true;
                        self.save_cfg();
                    }
                    if icon_toggle(
                        ui,
                        IconName::VolumeHigh,
                        self.cfg.visualizer_show,
                        if self.cfg.visualizer_show {
                            "频谱显示：已开启（点击关闭；样式可在设置里切换或选「关闭」）"
                        } else {
                            "频谱显示：已关闭（点击开启）"
                        },
                    ) {
                        self.toggle_visualizer();
                    }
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
                        if self.current.is_some()
                            && self.lyrics_pending.is_none()
                            && ui
                                .button("搜索歌词")
                                .icon(IconName::Search)
                                .outline()
                                .small()
                                .tooltip("在 lrclib.net 搜索歌词并保存为歌曲同目录同名 .lrc")
                                .clicked()
                        {
                            open_search = true;
                        }
                    });
            } else {
                let synced = self.lyrics.as_ref().map(|l| l.synced).unwrap_or(false);
                let click_seek = self.cfg.lyric_click_seek;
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
                                t.accent_text()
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
                            if row_resp.clicked() && synced && click_seek {
                                seek_to = Some(time);
                            }
                        }
                        if pad > 0.0 {
                            ui.container(Style::column().w_fill().h(pad))
                                .children(|_| {});
                        }
                    });
                if let Some(m) = ui.scroll_metrics(&resp) {
                    let new_pad = ((m.viewport - row_h) / 2.0).max(0.0);
                    let pad_changed = (new_pad - self.lyric_pad_full).abs() > 0.5;
                    self.lyric_pad_full = new_pad;
                    follow_lyric_scroll(
                        ui,
                        &resp,
                        &mut self.lyric_manual_until,
                        &mut self.lyric_scroll_to,
                        synced,
                        cur_idx,
                        row_h,
                        pad_changed,
                        self.cfg.lyric_auto_scroll,
                    );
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
                    // 实时频谱带（歌词区底部、进度条上方；与进度条等宽：860 - 左右各 50px 时间标签 - 12px 间距）
                    if self.cfg.visualizer_show {
                        let bands = self.visualizer.bands();
                        ui.container(Style::row().w_fill().max_w(860).px(62)).children(|ui| {
                            visualizer::paint(ui, &bands, self.cfg.visualizer_style, 200.0);
                        });
                    }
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
                                    .size(48, 48)
                                    .rounded(999.0)
                                    .bg(t.accent_fill())
                                    .items_center()
                                    .justify_center()
                                    .shadow(14, 5, t.brand().alpha(0.35)),
                            )
                            .hover(|s| s.bg(t.accent_hover))
                            .children_with_response(|ui| {
                                let icon = if is_playing {
                                    IconName::Pause
                                } else {
                                    IconName::Play
                                };
                                ui.icon(icon).size(21).text_color(t.accent_foreground);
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
        if open_search {
            self.open_lyric_search(ui);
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
            self.lyric_manual_until = None;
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
        let media_keys_before = self.cfg.media_keys;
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
                                .rounded(10.0)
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
                                .rounded(10.0)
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
                ui.text("配置保存在程序同目录的 data\\config.json 中（密码为明文）。")
                    .muted()
                    .text_sm();

                ui.separator();

                // 频谱样式（第一项「关闭」；直接改配置，立即生效；显隐开关也在歌词头 / 满屏顶栏）
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("频谱样式").font_semibold();
                    ui.spacer();
                    let mut shown = if self.cfg.visualizer_show {
                        Some(self.cfg.visualizer_style)
                    } else {
                        None
                    };
                    let sel = ui
                        .select(&mut shown, &VISUALIZER_STYLE_OPTS)
                        .small()
                        .w(160)
                        .tooltip("第一项「关闭」隐藏频谱；其余为主窗口与满屏歌词共用的实时频谱样式");
                    if sel.changed() {
                        match shown {
                            Some(style) => {
                                self.cfg.visualizer_style = style;
                                self.cfg.visualizer_show = true;
                                self.viz_decay_frames = 10;
                            }
                            None => {
                                self.cfg.visualizer_show = false;
                                self.viz_decay_frames = 0;
                            }
                        }
                        self.cfg_dirty = true;
                        self.save_cfg();
                    }
                });

                ui.separator();

                // 行为
                ui.checkbox(
                    &mut self.edit_close_to_tray,
                    "关闭主窗口时最小化到托盘（音乐继续播放）",
                );

                ui.separator();

                // 歌词搜索
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("歌词搜索代理").font_semibold();
                    ui.text("lrclib.net")
                        .muted()
                        .text_sm();
                    ui.spacer();
                    ui.text_input(&mut self.edit_lyric_search_proxy)
                        .placeholder("http://127.0.0.1:10809")
                        .w(300)
                        .tooltip("访问 lrclib.net 使用的 HTTP 代理；留空则直连");
                });
                ui.text("默认 http://127.0.0.1:10809（本地代理端口），留空表示直连。")
                    .muted()
                    .text_sm();

                ui.separator();

                // 桌面歌词（直接改配置，立即生效）
                let dl_before = (
                    self.cfg.desktop_lyrics,
                    self.cfg.dl_locked,
                    self.cfg.dl_font_size,
                    self.cfg.dl_scheme,
                    self.cfg.dl_bold,
                    self.cfg.dl_mode,
                    self.cfg.dl_outline,
                    self.cfg.dl_outline_scheme,
                    self.cfg.dl_col_gap,
                    self.cfg.dl_hide_on_pause,
                );
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("桌面歌词").font_semibold();
                    ui.text("纯文字悬浮").muted().text_sm();
                    ui.spacer();
                    ui.checkbox(&mut self.cfg.desktop_lyrics, "启用");
                    ui.checkbox(&mut self.cfg.dl_hide_on_pause, "暂停隐藏")
                        .tooltip("勾选后暂停播放时直接隐藏桌面歌词窗口，继续播放自动恢复");
                    ui.checkbox(&mut self.cfg.dl_locked, "锁定（穿透）");
                });
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("排版").muted().text_sm();
                    ui.select(&mut self.cfg.dl_mode, DL_MODES)
                        .small()
                        .w(110)
                        .tooltip("双行 / 单行 / 单行两列（左当前行、右下一句）");
                    ui.text("字号").muted().text_sm();
                    if ui
                        .button("缩小字号")
                        .icon(IconName::Minus)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("缩小桌面歌词字号")
                        .clicked()
                    {
                        self.cfg.dl_font_size = (self.cfg.dl_font_size - 2.0).max(16.0);
                    }
                    ui.text(format!("{:.0}", self.cfg.dl_font_size)).text_sm();
                    if ui
                        .button("放大字号")
                        .icon(IconName::Plus)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("放大桌面歌词字号")
                        .clicked()
                    {
                        self.cfg.dl_font_size = (self.cfg.dl_font_size + 2.0).min(96.0);
                    }
                    ui.checkbox(&mut self.cfg.dl_bold, "加粗");
                    ui.spacer();
                    ui.text("配色").muted().text_sm();
                    let scheme_opts: Vec<(usize, &str)> = DL_SCHEMES
                        .iter()
                        .enumerate()
                        .map(|(i, (name, _, _))| (i, *name))
                        .collect();
                    ui.select(&mut self.cfg.dl_scheme, &scheme_opts)
                        .small()
                        .w(120)
                        .tooltip("桌面歌词配色方案");
                });
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.checkbox(&mut self.cfg.dl_outline, "描边");
                    let outline_opts: Vec<(usize, &str)> = DL_OUTLINE_SCHEMES
                        .iter()
                        .enumerate()
                        .map(|(i, (name, _, _))| (i, *name))
                        .collect();
                    ui.select(&mut self.cfg.dl_outline_scheme, &outline_opts)
                        .small()
                        .w(120)
                        .tooltip("描边颜色（默认柔和灰半透明；白色光下浅色下一行自动改用灰色描边）")
                        .disabled(!self.cfg.dl_outline);
                    ui.spacer();
                    ui.text("列间距").muted().text_sm();
                    ui.slider(&mut self.cfg.dl_col_gap, 0..=240)
                        .step(2)
                        .w(130)
                        .tooltip("「单行两列」时左右两列文字的间距（默认 48，拖动实时生效）");
                    ui.text(format!("{}", self.cfg.dl_col_gap))
                        .muted()
                        .text_sm();
                });
                ui.text("主窗口顶栏或托盘菜单可控制显示与锁定；未锁定时按住歌词区域拖动位置。")
                    .muted()
                    .text_sm();
                if dl_before
                    != (
                        self.cfg.desktop_lyrics,
                        self.cfg.dl_locked,
                        self.cfg.dl_font_size,
                        self.cfg.dl_scheme,
                        self.cfg.dl_bold,
                        self.cfg.dl_mode,
                        self.cfg.dl_outline,
                        self.cfg.dl_outline_scheme,
                        self.cfg.dl_col_gap,
                        self.cfg.dl_hide_on_pause,
                    )
                {
                    self.cfg_dirty = true;
                    // 唤醒 update：开关时打开 / 关闭桌面歌词窗口
                    if let Some(w) = &self.ui_waker {
                        w.wake();
                    }
                }

                ui.separator();

                // 全局快捷键（点击按钮后按下组合键；窗口内快捷键 Space/方向键/F11/F12 不变）
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("全局快捷键").font_semibold();
                    ui.text("全局生效，不受窗口焦点限制").muted().text_sm();
                    ui.spacer();
                    if ui
                        .button("恢复默认快捷键")
                        .outline()
                        .small()
                        .tooltip("恢复为 Ctrl+Alt+Space（暂停）、Ctrl+Alt+L（歌词）、Ctrl+Alt+←/→（切歌）、Ctrl+Alt+M（面板）")
                        .clicked()
                    {
                        for i in 0..hotkeys::HK_NAMES.len() {
                            self.set_hk_string(i, Self::default_hk_string(i).to_string());
                        }
                        self.hk_recording = None;
                        self.save_hotkeys_now();
                    }
                });
                let cur_hk = self.hk_strings();
                let hk_rows = hotkeys::HK_NAMES.len().div_ceil(2);
                for row in 0..hk_rows {
                    ui.row().w_fill().gap(14).items_center().children(|ui| {
                        for col in 0..2 {
                            let idx = row * 2 + col;
                            if idx >= hotkeys::HK_NAMES.len() {
                                break;
                            }
                            let recording = self.hk_recording == Some(idx);
                            ui.row()
                                .w_fill()
                                .gap(6)
                                .items_center()
                                .children(|ui| {
                                    ui.text(hotkeys::HK_NAMES[idx]).text_sm().w(88);
                                    let btn_label = if recording {
                                        "请按键…".to_string()
                                    } else {
                                        hotkeys::label(&cur_hk[idx])
                                    };
                                    let mut b = ui.button(btn_label).small().w(146);
                                    b = if recording { b.primary() } else { b.outline() };
                                    if b
                                        .tooltip(if recording {
                                            "按下新的组合键（Esc 取消，Backspace 清除）；再点一次取消"
                                        } else {
                                            "点击后按下新的全局组合键（支持 Ctrl/Alt/Shift、F1–F12 与数字小键盘 Num0–Num9 等）"
                                        })
                                        .clicked()
                                    {
                                        self.hk_recording = if recording { None } else { Some(idx) };
                                        self.hk_prev_vks = hotkeys::currently_down_vks();
                                    }
                                    if ui
                                        .button("清除快捷键")
                                        .icon(IconName::Close)
                                        .icon_only()
                                        .ghost()
                                        .small()
                                        .tooltip("清除此项全局快捷键")
                                        .clicked()
                                    {
                                        self.set_hk_string(idx, String::new());
                                        if recording {
                                            self.hk_recording = None;
                                        }
                                        self.save_hotkeys_now();
                                    }
                                });
                        }
                    });
                }
                ui.text("点击按钮后按键录入：Esc 取消、Backspace 清除；留空的项不启用。小键盘键需开启 NumLock。窗口内快捷键不变，另加 F12 开关桌面歌词。")
                    .muted()
                    .text_sm();
                ui.checkbox(
                    &mut self.cfg.media_keys,
                    "响应系统媒体键（键盘/耳机上的播放/暂停、上一首、下一首）",
                )
                .tooltip("通过 Windows 系统媒体控制响应；关闭后媒体键交给其他播放器");

                ui.separator();

                // 版本与更新
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("版本与更新").font_semibold();
                    ui.text(format!("音界 v{}", updater::current_version()))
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
                        .text_color(if is_err { t.danger_text() } else { t.muted_foreground });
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

        if self.cfg.media_keys != media_keys_before {
            self.cfg_dirty = true;
            if let Some(w) = &self.ui_waker {
                w.wake();
            }
        }

        if !ui.is_dialog_open(DIALOG_SETTINGS) {
            self.hk_recording = None;
        }

        if pick_folder {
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
                let initial = self.initial_pick_dir();
                win::pick_folder_dialog(hwnd, "选择音乐目录", &initial, win::FolderPickTarget::Root);
            }
            #[cfg(not(windows))]
            {
                let initial = self.initial_pick_dir();
                ui.show_file_dialog(
                    DIALOG_PICK_ROOT,
                    FileDialog::open_folder()
                        .title("选择音乐目录")
                        .directory(initial),
                );
            }
        }
        #[cfg(not(windows))]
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
            self.cfg.lyric_search_proxy = self.edit_lyric_search_proxy.trim().to_string();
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

    // -----------------------------------------------------------------------
    // 编辑歌曲标签（写回原文件）

    fn open_edit_meta(&mut self, track: &Track, ui: &mut Ui<'_>) {
        self.edit_meta_track = Some(track.id);
        self.edit_meta_title = track.title.clone();
        self.edit_meta_artist = track.artist.clone();
        self.edit_meta_album = track.album.clone();
        self.edit_meta_error = None;
        ui.open_dialog(DIALOG_EDIT_META);
    }

    fn edit_meta_dialog(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let mut do_close = false;
        let mut do_save = false;
        let track: Option<Track> = self
            .edit_meta_track
            .and_then(|id| self.lib_index.get(&id).copied())
            .and_then(|i| self.library.get(i).cloned());
        ui.dialog(DIALOG_EDIT_META)
            .title("编辑歌曲信息")
            .w(520)
            .children(|ui| {
                if let Some(tr) = &track {
                    ui.text(tr.file_name.clone())
                        .muted()
                        .text_sm()
                        .truncate_middle()
                        .selectable()
                        .w_fill();
                    ui.text("修改后写回音频文件原始标签（不改文件名与音频内容）；播放中的文件若被占用写回会失败。")
                        .muted()
                        .text_sm();
                    ui.separator();
                    ui.text("标题").text_sm().muted();
                    let r1 = ui
                        .text_input(&mut self.edit_meta_title)
                        .placeholder("歌曲标题")
                        .w_fill()
                        .response();
                    if r1.submitted() {
                        do_save = true;
                    }
                    ui.text("歌手").text_sm().muted();
                    ui.text_input(&mut self.edit_meta_artist)
                        .placeholder("歌手")
                        .w_fill();
                    ui.text("专辑").text_sm().muted();
                    ui.text_input(&mut self.edit_meta_album)
                        .placeholder("专辑（可留空）")
                        .w_fill();
                    if let Some(err) = &self.edit_meta_error {
                        ui.text(err.clone()).text_sm().text_color(t.danger_text());
                    }
                } else {
                    ui.text("歌曲已不在曲库中").muted();
                }
                ui.row().w_fill().gap(8).justify_end().children(|ui| {
                    if ui.button("取消").outline().clicked() {
                        do_close = true;
                    }
                    if ui
                        .button("写回文件")
                        .icon(IconName::Check)
                        .primary()
                        .disabled(track.is_none() || self.edit_meta_title.trim().is_empty())
                        .clicked()
                    {
                        do_save = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(DIALOG_EDIT_META);
        if do_close {
            ui.close_dialog(DIALOG_EDIT_META);
        }
        if dismissed {
            self.edit_meta_track = None;
        }
        if do_save && let Some(tr) = &track {
            let title = self.edit_meta_title.trim().to_string();
            let artist = self.edit_meta_artist.trim().to_string();
            let album = self.edit_meta_album.trim().to_string();
            match library::write_tags(Path::new(&tr.path), &title, &artist, &album) {
                Ok(meta) => {
                    if let Some(&i) = self.lib_index.get(&tr.id) {
                        let entry = &mut self.library[i];
                        entry.title = meta.title.clone();
                        entry.artist = meta.artist.clone();
                        entry.album = meta.album.clone();
                        entry.size = meta.size;
                        entry.duration = meta.duration;
                    }
                    self.edit_meta_track = None;
                    self.edit_meta_error = None;
                    self.toasts.push(format!(
                        "已写回歌曲标签：{} - {}",
                        meta.artist, meta.title
                    ));
                    log::info(format!(
                        "歌曲标签已写回：{} -> {} / {}",
                        tr.path, meta.title, meta.artist
                    ));
                    ui.close_dialog(DIALOG_EDIT_META);
                    if let Some(w) = &self.ui_waker {
                        w.wake();
                    }
                }
                Err(e) => {
                    log::error(format!("写回歌曲标签失败：{e}"));
                    self.edit_meta_error = Some(e);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // 歌曲「详情」弹窗：分组只读展示曲库字段 + 本地曲目现场 lofty 技术参数

    fn details_dialog(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let mut do_close = false;
        let track: Option<Track> = self
            .details_track
            .and_then(|id| self.lib_index.get(&id).copied())
            .and_then(|i| self.library.get(i).cloned());
        let tech = self.details_tech.clone();
        ui.dialog(DIALOG_DETAILS)
            .title("歌曲详情")
            .w(560)
            .children(|ui| {
                let Some(tr) = &track else {
                    ui.text("歌曲已不在曲库中").muted();
                    return;
                };
                ui.text("只读信息，所有值可拖选复制")
                    .muted()
                    .text_sm();
                ui.separator();

                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("基本信息").font_semibold().text_sm();
                    detail_row(ui, "标题", or_dash(&tr.title));
                    detail_row(ui, "歌手", or_dash(&tr.artist));
                    detail_row(ui, "专辑", or_dash(&tr.album));
                    let dur_txt = if tr.duration > 0.0 {
                        format!("{}（{:.2} 秒）", fmt_time(tr.duration), tr.duration)
                    } else {
                        "—".to_string()
                    };
                    detail_row(ui, "时长", &dur_txt);
                    detail_row(ui, "格式", or_dash(&tr.format));
                    detail_row(ui, "音质", or_dash(&tr.quality));
                });

                ui.separator();
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("音频参数").font_semibold().text_sm();
                    match (tr.source.is_local_file(), &tech) {
                        (true, Some(Ok(ti))) => {
                            detail_row(ui, "编码/类型", or_dash(&ti.codec));
                            let bd = ti
                                .bit_depth
                                .map(|v| format!("{v} bit"))
                                .unwrap_or_else(|| "—".into());
                            detail_row(ui, "位深", &bd);
                            let sr = ti
                                .sample_rate
                                .map(|v| format!("{v} Hz（{:.1} kHz）", v as f64 / 1000.0))
                                .unwrap_or_else(|| "—".into());
                            detail_row(ui, "采样率", &sr);
                            let br = match (ti.audio_bitrate, ti.overall_bitrate) {
                                (Some(a), Some(o)) if a != o => {
                                    format!("音频 {a} kbps · 整体 {o} kbps")
                                }
                                (Some(a), _) => format!("{a} kbps"),
                                (None, Some(o)) => format!("{o} kbps（整体）"),
                                _ => "—".into(),
                            };
                            detail_row(ui, "比特率", &br);
                            let ch = ti
                                .channels
                                .map(|v| match v {
                                    1 => "1（单声道）".to_string(),
                                    2 => "2（立体声）".to_string(),
                                    n => format!("{n} 声道"),
                                })
                                .unwrap_or_else(|| "—".into());
                            detail_row(ui, "声道", &ch);
                            let ldur = if ti.duration > 0.0 {
                                format!("{}（{:.2} 秒）", fmt_time(ti.duration), ti.duration)
                            } else {
                                "—".into()
                            };
                            detail_row(ui, "文件时长", &ldur);
                        }
                        (true, Some(Err(e))) => {
                            ui.text(format!("读取本地文件技术参数失败：{e}"))
                                .text_sm()
                                .text_color(t.danger_text())
                                .selectable()
                                .w_fill();
                        }
                        (true, None) => {
                            ui.text("未读取到技术参数").muted().text_sm();
                        }
                        (false, _) => {
                            ui.text("远程（WebDAV）曲目仅显示曲库记录信息，不现场读取文件技术参数")
                                .muted()
                                .text_sm()
                                .w_fill();
                        }
                    }
                });

                ui.separator();
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("文件与来源").font_semibold().text_sm();
                    let size_txt = if tr.size > 0 {
                        format!("{}（{} 字节）", fmt_bytes(tr.size), fmt_thousands(tr.size))
                    } else {
                        "—".into()
                    };
                    detail_row(ui, "文件大小", &size_txt);
                    detail_row(ui, "文件名", or_dash(&tr.file_name));
                    detail_row(ui, "所在目录", or_dash(&tr.dir_name));
                    detail_row(ui, "路径", or_dash(&tr.path));
                    let src_txt = self.track_source_label(tr);
                    detail_row(ui, "数据源", or_dash(&src_txt));
                    let lyric_txt = match &tr.lyrics {
                        LyricsSource::None => "无".to_string(),
                        LyricsSource::Text(txt) => {
                            format!("文本歌词（{} 行）", txt.lines().count())
                        }
                        LyricsSource::Remote { url, .. } => format!("远程歌词：{url}"),
                    };
                    detail_row(ui, "歌词来源", &lyric_txt);
                    detail_row(
                        ui,
                        "内嵌封面",
                        if tr.has_cover { "有" } else { "无" },
                    );
                });

                ui.row().w_fill().justify_end().children(|ui| {
                    if ui.button("关闭").primary().clicked() {
                        do_close = true;
                    }
                });
            });
        let dismissed = ui.dialog_dismissed(DIALOG_DETAILS);
        if do_close {
            ui.close_dialog(DIALOG_DETAILS);
        }
        if do_close || dismissed {
            self.details_track = None;
            self.details_tech = None;
        }
    }

    // -----------------------------------------------------------------------
    // 在线歌词搜索弹窗（lrclib.net）

    fn lyric_search_dialog(&mut self, ui: &mut Ui<'_>) {
        let t = ui.theme();
        let card_bg = t.background.mix(t.foreground, 0.04);
        let mut do_search = false;
        let mut do_close = false;
        let mut do_apply = false;
        let mut pick: Option<usize> = None;

        let is_batch = self.lyric_search_batch.is_some();
        let track: Option<Track> = if is_batch {
            None
        } else {
            self.lyric_search_track
                .or(self.current)
                .and_then(|id| self.lib_index.get(&id).copied())
                .and_then(|i| self.library.get(i).cloned())
        };
        let (head, duration): (Option<String>, f64) = if let Some((i, _)) = self.lyric_search_batch
            && let Some(f) = self.batch.files.get(i)
        {
            let head = if f.singer.trim().is_empty() {
                f.name.clone()
            } else {
                format!("{} - {}", f.singer.trim(), f.name.trim())
            };
            (Some(head), f.duration_ms as f64 / 1000.0)
        } else if let Some(tr) = &track {
            let head = if tr.artist.trim().is_empty() {
                tr.title.clone()
            } else {
                format!("{} - {}", tr.artist.trim(), tr.title.trim())
            };
            (Some(head), tr.duration)
        } else {
            (None, 0.0)
        };
        let selected = self.lyric_search_selected;
        let results_len = self.lyric_search_results.len();
        let searching = matches!(self.lyric_search_status, LyricSearchStatus::Searching);
        let status_err = matches!(self.lyric_search_status, LyricSearchStatus::Error(_));
        let status_text = match &self.lyric_search_status {
            LyricSearchStatus::Idle => "输入“歌手 - 歌名”后点击搜索".to_string(),
            LyricSearchStatus::Searching => "正在搜索 lrclib.net…".to_string(),
            LyricSearchStatus::Done { cached } => {
                if *cached {
                    format!("已载入内存缓存：{results_len} 条结果（可重新选择或重新搜索）")
                } else {
                    format!("找到 {results_len} 条结果（已缓存，可重复选择）")
                }
            }
            LyricSearchStatus::Error(e) => format!("搜索失败：{e}"),
        };

        ui.dialog(DIALOG_LYRIC_SEARCH)
            .title("搜索歌词 · lrclib.net")
            .w(680)
            .children(|ui| {
                if let Some(head) = head {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.icon(IconName::MusicNote)
                            .size(16)
                            .text_color(t.brand());
                        ui.text(head).font_medium().truncate().w_fill();
                        if duration > 0.0 {
                            ui.text(fmt_time(duration))
                                .muted()
                                .text_sm()
                                .tabular_nums(true);
                        }
                    });
                    ui.text(if is_batch {
                        "在 lrclib.net 搜索歌词，选中后按批量匹配策略保存到音频同目录的同名 .lrc"
                    } else {
                        "在 lrclib.net 搜索歌词，选中后保存到歌曲同目录的同名 .lrc 文件"
                    })
                    .muted()
                    .text_sm();
                    ui.separator();
                }

                // 搜索框
                let mut enter = false;
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    let resp = ui
                        .text_input(&mut self.lyric_search_query)
                        .placeholder("歌手 - 歌名")
                        .icon(IconName::Search)
                        .w_fill()
                        .response();
                    if resp.submitted() {
                        enter = true;
                    }
                    if ui
                        .button("搜索")
                        .icon(IconName::Search)
                        .primary()
                        .small()
                        .disabled(searching)
                        .clicked()
                    {
                        do_search = true;
                    }
                });
                if enter && !searching {
                    do_search = true;
                }

                // 状态
                ui.row().w_fill().gap(6).items_center().children(|ui| {
                    if searching {
                        ui.spinner();
                    }
                    ui.text(status_text.clone())
                        .text_sm()
                        .truncate()
                        .w_fill()
                        .text_color(if status_err {
                            t.danger_text()
                        } else {
                            t.muted_foreground
                        });
                });

                // 结果列表
                if results_len == 0 {
                    ui.container(
                        Style::column()
                            .w_fill()
                            .h(190)
                            .items_center()
                            .justify_center()
                            .gap(8),
                    )
                    .children(|ui| {
                        if !searching {
                            ui.icon(IconName::MusicNote)
                                .size(30)
                                .text_color(t.muted_foreground);
                            ui.text(if status_err {
                                "搜索失败，请检查网络后重试"
                            } else if matches!(self.lyric_search_status, LyricSearchStatus::Done { .. }) {
                                "没有找到可用歌词，可修改关键词后重试"
                            } else {
                                "输入“歌手 - 歌名”后点击搜索"
                            })
                            .muted();
                        }
                    });
                } else {
                    ui.scroll().w_fill().max_h(360).gap(6).children(|ui| {
                        for i in 0..results_len {
                            let c = &self.lyric_search_results[i];
                            let is_sel = selected == Some(i);
                            let bg = if is_sel {
                                t.accent_soft()
                            } else {
                                card_bg
                            };
                            let title = c.track_name.clone();
                            let artist = c.artist_name.clone();
                            let album = c.album_name.clone();
                            let dur = c.duration;
                            let diff = c.duration_diff;
                            let synced = c.synced;
                            let same = c.same_duration;
                            let rec = c.recommended;
                            let (_, row_resp) = ui
                                .row()
                                .w_fill()
                                .gap(10)
                                .items_center()
                                .px(10)
                                .py(8)
                                .rounded(10.0)
                                .bg(bg)
                                .hover(|s| s.bg(t.background.mix(t.foreground, 0.07)))
                                .children_with_response(|ui| {
                                    ui.column().fill().gap(3).children(|ui| {
                                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                                            ui.text(title).font_medium().truncate().w_fill();
                                            if rec {
                                                tag(ui, "推荐", t.accent_text());
                                            }
                                            if synced {
                                                tag(ui, "同步", theme::sync_tag_color(self.cfg.theme));
                                            } else {
                                                tag(ui, "纯文本", t.muted_foreground);
                                            }
                                        });
                                        ui.row().w_fill().gap(6).items_center().children(|ui| {
                                            ui.text(artist)
                                                .text_sm()
                                                .muted()
                                                .truncate();
                                            if !album.is_empty() {
                                                ui.text(format!("· {album}"))
                                                    .text_sm()
                                                    .muted()
                                                    .truncate();
                                            }
                                            ui.spacer();
                                            if dur > 0.0 {
                                                ui.text(fmt_time(dur))
                                                    .text_sm()
                                                    .muted()
                                                    .tabular_nums(true);
                                            }
                                            if let Some(d) = diff {
                                                let txt = if d < 0.05 {
                                                    "时长一致".to_string()
                                                } else {
                                                    format!("差 {d:.1}s")
                                                };
                                                ui.text(txt).text_sm().text_color(if same {
                                                    t.accent_text()
                                                } else {
                                                    t.muted_foreground
                                                });
                                            }
                                        });
                                    });
                                    if is_sel {
                                        ui.icon(IconName::Check)
                                            .size(16)
                                            .text_color(t.brand());
                                    }
                                });
                            if row_resp.clicked() {
                                pick = Some(i);
                            }
                        }
                    });
                }

                // 底部操作
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    if is_batch {
                        let opts = batch_match::Options::from_config(&self.cfg);
                        ui.text(format!(
                            "按批量策略保存：已有歌词{} · {} · 繁转简{}",
                            opts.existing.label(),
                            opts.encoding.label(),
                            if opts.t2s { "开" } else { "关" }
                        ))
                        .muted()
                        .text_sm()
                        .truncate()
                        .w_fill();
                    } else {
                        if ui
                            .checkbox(&mut self.cfg.lyric_t2s, "繁转简")
                            .tooltip("保存歌词时将繁体中文转换为简体中文（不影响搜索结果缓存）")
                            .changed()
                        {
                            self.cfg_save_now();
                        }
                        ui.text("结果缓存在内存中，可重复打开更换")
                            .muted()
                            .text_sm()
                            .truncate()
                            .w_fill();
                    }
                    if ui.button("取消").outline().clicked() {
                        do_close = true;
                    }
                    if ui
                        .button("保存所选歌词")
                        .icon(IconName::Download)
                        .primary()
                        .disabled(selected.is_none() || searching)
                        .clicked()
                    {
                        do_apply = true;
                    }
                });
            });

        let dismissed = ui.dialog_dismissed(DIALOG_LYRIC_SEARCH);
        if let Some(i) = pick {
            self.lyric_search_selected = Some(i);
            self.sync_lyric_search_cache_selection();
        }
        if do_search {
            self.start_lyric_search();
        }
        if do_apply {
            if let Some(i) = self.lyric_search_selected
                && let Some(cand) = self.lyric_search_results.get(i).cloned()
            {
                if let Some((index, path)) = self.lyric_search_batch.clone() {
                    let opts = batch_match::Options::from_config(&self.cfg);
                    match batch_match::save_lyric_beside(&path, &cand.lyrics, &opts) {
                        Ok(Some(saved)) => {
                            if self.batch.matches.len() <= index {
                                self.batch.matches.resize(index + 1, None);
                            }
                            self.batch.matches[index] = Some(batch_match::Match {
                                message: format!("已确认 · {}", saved.display()),
                                pending: false,
                                candidates: Vec::new(),
                                saved_path: Some(saved.display().to_string()),
                            });
                            if let Some(f) = self.batch.files.get_mut(index) {
                                f.has_lyric = true;
                            }
                            self.toasts.push(format!(
                                "歌词已保存：{}（{}{}）",
                                saved.display(),
                                if cand.synced { "同步歌词" } else { "纯文本歌词" },
                                if opts.t2s { "，繁转简" } else { "" }
                            ));
                            self.lyric_search_batch = None;
                            ui.close_dialog(DIALOG_LYRIC_SEARCH);
                        }
                        Ok(None) => {
                            self.toasts
                                .push("已有同名歌词，按当前批量策略跳过".into());
                            self.lyric_search_batch = None;
                            ui.close_dialog(DIALOG_LYRIC_SEARCH);
                        }
                        Err(e) => {
                            log::error(format!("保存歌词失败：{e}"));
                            self.lyric_search_status = LyricSearchStatus::Error(e);
                        }
                    }
                } else if let Some(tid) = self.lyric_search_track {
                    match self.apply_lyric_candidate(tid, &cand) {
                        Ok(()) => {
                            self.sync_lyric_search_cache_selection();
                            self.toasts.push(format!(
                                "歌词已保存：{}（{}{}）",
                                cand.track_name,
                                if cand.synced { "同步歌词" } else { "纯文本歌词" },
                                if self.cfg.lyric_t2s { "，繁转简" } else { "" }
                            ));
                            ui.close_dialog(DIALOG_LYRIC_SEARCH);
                        }
                        Err(e) => {
                            log::error(format!("保存歌词失败：{e}"));
                            self.lyric_search_status = LyricSearchStatus::Error(e);
                        }
                    }
                }
            }
        }
        if do_close {
            self.sync_lyric_search_cache_selection();
            self.lyric_search_batch = None;
            ui.close_dialog(DIALOG_LYRIC_SEARCH);
        }
        if dismissed {
            self.sync_lyric_search_cache_selection();
            self.lyric_search_track = None;
            self.lyric_search_batch = None;
        }
    }

    // 歌词批量匹配宽弹窗（逻辑全部在 batch_match.rs）
    fn batch_match_dialog(&mut self, ui: &mut Ui<'_>) {
        match batch_match::dialog(ui, &mut self.cfg, &mut self.batch, &self.batch_worker) {
            batch_match::DialogAction::SaveCfg => self.cfg_save_now(),
            batch_match::DialogAction::OpenSingleSearch(index) => {
                self.open_lyric_search_for_file(ui, index);
            }
            batch_match::DialogAction::None => {}
        }
    }
}

/// 图标开关按钮：开启时主题色高亮底 + 描边，关闭时灰色图标。返回本帧是否被点击。
fn icon_toggle(ui: &mut Ui<'_>, icon: IconName, active: bool, tip: &str) -> bool {
    let t = ui.theme();
    let (_, resp) = if active {
        ui.container(
            Style::row()
                .size(28, 26)
                .rounded(6.0)
                .items_center()
                .justify_center()
                .bg(t.accent_soft())
                .border(1.0, t.brand().alpha(0.60)),
        )
        .hover(|s| s.bg(t.brand().alpha(0.30)))
        .children_with_response(|ui| {
            ui.icon(icon).size(14).text_color(t.brand());
        })
    } else {
        ui.container(
            Style::row()
                .size(28, 26)
                .rounded(6.0)
                .items_center()
                .justify_center(),
        )
        .hover(|s| s.bg(t.background.mix(t.foreground, 0.09)))
        .children_with_response(|ui| {
            ui.icon(icon).size(14).text_color(t.muted_foreground);
        })
    };
    ui.tooltip(&resp, tip);
    resp.clicked()
}

/// 歌词滚动跟随：仅在切行 / 切视图 / 视口变化时对齐一次当前行，
/// 其余帧不写滚动偏移，让滚轮可自由滚动；检测到用户手动滚动后暂停自动跟随 6 秒再回到当前行。
#[allow(clippy::too_many_arguments)]
fn follow_lyric_scroll(
    ui: &mut Ui<'_>,
    area: &cpui::Response,
    manual_until: &mut Option<Instant>,
    scroll_to: &mut Option<usize>,
    synced: bool,
    cur: Option<usize>,
    row_h: f32,
    pad_changed: bool,
    auto_scroll: bool,
) {
    let jump = scroll_to.take().is_some() || pad_changed;
    if !synced || !auto_scroll {
        return;
    }
    let now = Instant::now();
    match *manual_until {
        Some(until) if now < until => {
            // 用户正在滚动查看，不打扰
        }
        Some(_) => {
            *manual_until = None;
            if let Some(i) = cur {
                ui.set_scroll_offset(area, i as f32 * row_h);
            }
        }
        None => {
            if jump {
                if let Some(i) = cur {
                    ui.set_scroll_offset(area, i as f32 * row_h);
                }
            } else if let Some(i) = cur {
                let expect = i as f32 * row_h;
                let off = ui.scroll_offset(area);
                if (off - expect).abs() > 2.0 {
                    *manual_until = Some(now + Duration::from_secs(6));
                }
            }
        }
    }
}

/// 详情弹窗的一行：左侧固定宽标签、右侧可选中的值（长路径自动折行）。
fn detail_row(ui: &mut Ui<'_>, label: &str, value: &str) {
    ui.row().w_fill().gap(12).items_start().children(|ui| {
        ui.text(label).muted().text_sm().w(88);
        ui.text(value).text_sm().selectable().w_fill();
    });
}

fn or_dash(s: &str) -> &str {
    if s.trim().is_empty() { "—" } else { s }
}

/// 文件路径比较键：路径归一化后转小写（Windows 文件系统大小写不敏感）。
fn path_key(path: &str) -> String {
    config::normalize_local_path(path).to_lowercase()
}

/// 把投放纵坐标换算成歌曲列表的插入行下标（`0..=count`）。
/// `pointer_y` 为窗口逻辑像素纵坐标，`vp_top` 为列表滚动视口顶边，`scroll_offset` 为已滚动距离。
/// 落在某行上半 → 插到该行之前；下半 → 插到该行之后。
fn insert_index_for_y(
    pointer_y: f32,
    vp_top: f32,
    scroll_offset: f32,
    row_h: f32,
    count: usize,
) -> usize {
    if row_h <= 0.0 {
        return count;
    }
    let rel = pointer_y - vp_top + scroll_offset;
    let idx = ((rel / row_h) + 0.5).floor();
    if idx <= 0.0 {
        0
    } else {
        (idx as usize).min(count)
    }
}

/// 歌名 + 歌手的规范化比较键（去首尾空白、小写）。
fn song_key(t: &Track) -> (String, String) {
    (t.title.trim().to_lowercase(), t.artist.trim().to_lowercase())
}

/// 格式与音质是否完全一致（忽略大小写与首尾空白）。
fn same_quality_key(a: &Track, b: &Track) -> bool {
    a.format.trim().eq_ignore_ascii_case(b.format.trim())
        && a.quality.trim().eq_ignore_ascii_case(b.quality.trim())
}

/// 展示用「格式 · 音质」，缺项时回退。
fn quality_desc(t: &Track) -> String {
    let f = t.format.trim();
    let q = t.quality.trim();
    match (f.is_empty(), q.is_empty()) {
        (false, false) => format!("{f} · {q}"),
        (false, true) => f.to_string(),
        (true, false) => q.to_string(),
        (true, true) => "未知音质".to_string(),
    }
}

/// 展示用「歌手 - 歌名」，缺项时回退。
fn track_display_name(t: &Track) -> String {
    let artist = t.artist.trim();
    let title = t.title.trim();
    if artist.is_empty() {
        title.to_string()
    } else if title.is_empty() {
        artist.to_string()
    } else {
        format!("{artist} - {title}")
    }
}

/// 弹窗内展示若干名称，超出 `max` 个用省略号收尾。
fn sample_names(names: &[String], max: usize) -> String {
    let mut s = names
        .iter()
        .take(max)
        .cloned()
        .collect::<Vec<_>>()
        .join("、");
    if names.len() > max {
        s.push_str(" 等");
    }
    s
}

fn tag(ui: &mut Ui<'_>, text: &str, color: Color) {
    ui.container(
        Style::row()
            .px(5)
            .py(1)
            .rounded(6.0)
            .bg(color.alpha(0.18)),
    )
    .children(|ui| {
        ui.text(text)
            .text_size(12.0)
            .font_medium()
            .text_color(color);
    });
}

impl DMusic {
    /// 桌面歌词窗口的一帧：取当前歌词行、渲染并处理窗口里的操作。
    fn desk_frame(&mut self, ui: &mut Ui<'_>) {
        let snap = self.player.snapshot();
        // 播放 / 暂停颜色保持一致（暂停不调暗），只在无曲目 / 非同步歌词时兜底显示歌手-歌名
        let active = matches!(snap.state, ST_PLAYING | ST_PAUSED | ST_OPENING | ST_ENDED);
        let idx = match &self.lyrics {
            Some(ly) if ly.synced && self.current.is_some() && active => {
                ly.index_at(snap.position)
            }
            _ => None,
        };
        let (mut line, mut next) = match (&self.lyrics, idx) {
            (Some(ly), Some(i)) => (
                ly.lines.get(i).map(|l| l.text.clone()).unwrap_or_default(),
                ly.lines
                    .get(i + 1)
                    .map(|l| l.text.clone())
                    .unwrap_or_default(),
            ),
            _ => (String::new(), String::new()),
        };
        // 歌词尚未加载 / 无同步歌词时显示「歌手 - 歌名」，绝不空白黑块
        if line.trim().is_empty() && next.trim().is_empty() {
            if let Some(cur_id) = self.current {
                if let Some(&li) = self.lib_index.get(&cur_id) {
                    let t = &self.library[li];
                    let artist = t.artist.trim();
                    let title = t.title.trim();
                    line = if artist.is_empty() {
                        title.to_string()
                    } else if title.is_empty() {
                        artist.to_string()
                    } else {
                        format!("{artist} - {title}")
                    };
                    next.clear();
                }
            }
        }
        let scheme = DL_SCHEMES
            .get(self.cfg.dl_scheme)
            .copied()
            .unwrap_or(DL_SCHEMES[0]);
        let info = DeskInfo {
            visible: !self.lyric_full && self.current.is_some(),
            locked: self.cfg.dl_locked,
            line,
            next,
            font_size: self.cfg.dl_font_size,
            bold: self.cfg.dl_bold,
            mode: self.cfg.dl_mode,
            outline: self.cfg.dl_outline,
            outline_scheme: self.cfg.dl_outline_scheme,
            col_gap: self.cfg.dl_col_gap as f32,
            color: scheme.1,
            color2: scheme.2,
        };
        let actions = desk_ui(
            ui,
            &info,
            (self.cfg.dl_x, self.cfg.dl_y),
            &mut self.desk_measured,
        );
        #[cfg(windows)]
        {
            use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = ui.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    self.desk_hwnd = w.hwnd.get() as isize;
                }
            }
        }
        win::maintain_desk_window(self.desk_hwnd);
        // 先落盘本轮主动位移（手动拖动松手 / 改字号排版后的居中重算），再按最新配置纠偏。
        for a in actions {
            match a {
                DeskAction::Moved { x, y } => {
                    // 仅在坐标真正变化时立即写入 data/config.json：不依赖主窗口可见、播放中或定时 poll。
                    if self.cfg.dl_x != x || self.cfg.dl_y != y {
                        log::info(format!(
                            "桌面歌词保存位置: ({}, {}) -> ({}, {})",
                            self.cfg.dl_x, self.cfg.dl_y, x, y
                        ));
                        self.cfg.dl_x = x;
                        self.cfg.dl_y = y;
                        self.save_cfg();
                    }
                }
            }
        }
        // 系统首次显示窗口时会把「压到任务栏区域」的窗口夹回工作区（配置 y=1114 → 显示成 1074）；
        // 全屏隐藏后重开时这个夹取有时发生在首帧之后，所以打开后一段时间内持续核对并纠偏，
        // 锁定状态下始终固定配置坐标；用户手动拖动时取消纠偏。
        #[cfg(windows)]
        {
            let scale = ui
                .window_monitor()
                .or_else(|| {
                    let all = ui.monitors();
                    all.iter()
                        .find(|m| m.primary)
                        .or_else(|| all.first())
                        .copied()
                })
                .map(|m| m.scale)
                .unwrap_or(1.0);
            win::ensure_desk_placed(self.desk_hwnd, self.cfg.dl_x, self.cfg.dl_y, scale);
        }
    }
}

impl App for DMusic {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        // 桌面歌词窗口：单独渲染，主界面的快捷键 / 布局不参与
        if ui.window() != Window::MAIN {
            self.desk_frame(ui);
            return;
        }

        self.poll(ui);

        // 文件拖入：读取框架投递的路径与投放坐标，按落点加入当前选中歌单或「全部」。
        self.handle_dropped_files(ui);
        // 与「添加音源目录」同批拖入的音频文件，等重扫完成后再处理。
        if !self.scanning && !self.drop_after_scan.is_empty() {
            let pending = std::mem::take(&mut self.drop_after_scan);
            for (files, target, insert_at) in pending {
                self.process_drop_files(ui, files, target, insert_at);
            }
        }
        // 悬停高亮：用上一帧记录的歌单栏 / 歌曲列表栏矩形判断投放目标，随后清空并在绘制时重新记录。
        {
            let hovering = ui.input().file_hover;
            self.drop_hovering = hovering;
            let (pl, ins) = if hovering {
                match ui.input().pointer {
                    Some((px, py)) => {
                        let in_list = self.point_in_list(px, py);
                        let (pl, _raw) = self.drop_target_at(px, py);
                        let vis = if pl.is_some() && in_list {
                            self.drop_insert_visible(py)
                        } else {
                            None
                        };
                        (pl, vis)
                    }
                    None => (None, None),
                }
            } else {
                (None, None)
            };
            self.drop_hover_on_list = hovering
                && ui
                    .input()
                    .pointer
                    .is_some_and(|(px, py)| self.point_in_list(px, py));
            self.drop_hover_pl = pl;
            self.drop_hover_insert_vis = ins;
            self.pl_rail_rect = None;
            self.pl_list_rect = None;
            self.drop_list_geom = None;
        }

        // 录制全局快捷键优先拦截本帧按键，避免触发窗口内快捷键或关闭弹窗
        if self.hk_recording.is_some() {
            self.capture_hotkey_input(ui);
        }

        // 窗口内部快捷键：F11 切换满屏歌词、F12 显示/隐藏桌面歌词；满屏下支持快捷控制；Space 播放/暂停。
        // 原有内部快捷键保持不变；用 take_key 先于控件消费，避免焦点按钮抢走 Space、方向键等；
        // 弹窗打开或正在搜索框输入时不拦截 Space。
        let dialog_open = ui.is_dialog_open(DIALOG_SETTINGS)
            || ui.is_dialog_open(DIALOG_LYRIC_SEARCH)
            || ui.is_dialog_open(DIALOG_EDIT_META)
            || ui.is_dialog_open(DIALOG_DELETE_PLAYLIST)
            || ui.is_dialog_open(DIALOG_DETAILS)
            || ui.is_dialog_open(DIALOG_PLAYLIST)
            || ui.is_dialog_open(DIALOG_DROP_ADD)
            || ui.is_dialog_open(DIALOG_DROP_FOLDER)
            || ui.is_dialog_open(batch_match::DIALOG);
        if !dialog_open && ui.take_key(Key::F11) {
            self.toggle_lyric_full();
        }
        if !dialog_open && ui.take_key(Key::F12) {
            self.toggle_desktop_lyrics();
        }
        if self.lyric_full {
            if !dialog_open {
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
        } else if !dialog_open && !self.search_focused && !self.pl_input_focused && ui.take_key(Key::Space) {
            self.toggle_play();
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
                // 主区：歌单栏 / 歌曲列表 / 歌词面板三块悬浮卡片铺在画布上，用留白 + 投影分层。
                ui.row().w_fill().h_fill().px(12).pb(12).gap(10).children(|ui| {
                    self.left_panel(ui);
                    self.center_panel(ui, h);
                });
            });
        }
        self.settings_dialog(ui);
        self.batch_match_dialog(ui);
        // 单曲搜索弹窗需盖在批量匹配弹窗之上（批量待确认台可唤起它）。
        self.lyric_search_dialog(ui);
        self.edit_meta_dialog(ui);
        self.delete_playlist_dialog(ui);
        self.details_dialog(ui);
        self.playlist_sheet(ui);
        self.drop_add_dialog(ui);
        self.drop_folder_dialog(ui);

        let toasts = std::mem::take(&mut self.toasts);
        for msg in toasts {
            ui.toast(msg);
        }

        // 远程会话改分辨率 / DPI 变更可能让系统重新画上原生标题栏，节流检测并修复。
        // 外框圆角 / 去系统边线：Win11 走 DWM，Win10 走窗口区域，满屏或最大化时清掉区域。
        #[cfg(windows)]
        {
            use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(h) = ui.window_handle() {
                if let RawWindowHandle::Win32(w) = h.as_raw() {
                    let hwnd = w.hwnd.get() as isize;
                    // 始终清掉系统标题栏样式位：留着它 Win10 会在右上角画原生三键叠在自绘按钮上。
                    // Win10 还会连缩放边框样式一起去掉（带它 DWM 必描一条深色边线），缩放热区改由自绘命中区接管。
                    let covered = self.lyric_full || ui.window_maximized();
                    win::ensure_borderless_frame(hwnd, covered);
                    win::apply_window_rounding(hwnd, covered);
                }
            }
        }
        if !self.lyric_full && !ui.window_maximized() {
            // 记住窗口大小：仅在普通窗口化状态更新内存值（不逐帧写盘），
            // 退出或隐藏到托盘时由 `cfg_save_now()` 统一落盘。
            let (ww, wh) = ui.window_size();
            if ww >= config::WIN_W_MIN && wh >= config::WIN_H_MIN {
                if (self.cfg.win_w - ww).abs() > 0.5 || (self.cfg.win_h - wh).abs() > 0.5 {
                    self.cfg.win_w = ww;
                    self.cfg.win_h = wh;
                }
            }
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
            self.batch_worker.set_waker(w.clone());
            self.ui_waker = Some(w);
        }
        #[cfg(windows)]
        if self.tray.is_none() {
            let (tx, rx) = channel();
            self.tray = Some(win::init_tray_and_wake(tx, app.waker()));
            self.tray_rx = Some(rx);
        }
        // 全局快捷键注册 / 重注册（只在配置变化时下发一次；以托盘隐藏窗口为宿主接收 WM_HOTKEY）。
        {
            // 录制期间临时注销全部全局热键，避免按下 Ctrl+Alt+L 等组合时误触发已有全局动作；
            // 结束或取消录制后立即按最新配置恢复注册。
            if self.hk_recording.is_some() && !self.hk_suspended {
                if win::apply_global_hotkeys(&[None, None, None, None, None]).is_some() {
                    self.hk_suspended = true;
                    self.hk_applied = None;
                }
            } else if self.hk_recording.is_none() && self.hk_suspended {
                self.hk_suspended = false;
                self.hk_applied = None;
            }
            let hk_now = self.hk_strings();
            if !self.hk_suspended && self.hk_applied.as_ref() != Some(&hk_now) {
                let specs: Vec<Option<(u32, u32)>> = hk_now
                    .iter()
                    .map(|s| hotkeys::parse_hotkey(s).map(|h| h.to_register_params()))
                    .collect();
                match win::apply_global_hotkeys(&specs) {
                    Some(failed) => {
                        self.hk_applied = Some(hk_now);
                        if !failed.is_empty() {
                            let names: Vec<&str> =
                                failed.iter().map(|&i| hotkeys::HK_NAMES[i]).collect();
                            self.push_toast_once(format!(
                                "部分全局快捷键被其他程序占用未能生效（{}），可在设置中修改",
                                names.join("、")
                            ));
                            if let Some(w) = &self.ui_waker {
                                w.wake();
                            }
                        }
                    }
                    None => {
                        // 托盘消息循环尚未就绪或暂时超时：稍后唤醒重试，不缓存未生效状态。
                        if let Some(w) = &self.ui_waker {
                            let w = w.clone();
                            std::thread::spawn(move || {
                                std::thread::sleep(Duration::from_millis(200));
                                w.wake();
                            });
                        }
                    }
                }
            }
        }
        // 系统媒体键（SMTC）开关：配置变化时下发给播放引擎（默认开启）
        if self.smtc_applied != Some(self.cfg.media_keys) {
            self.player.set_media_keys_enabled(self.cfg.media_keys);
            self.smtc_applied = Some(self.cfg.media_keys);
        }
        // 桌面歌词窗口开关（update 在被唤醒时运行，配置/播放状态变化处会主动 wake）。
        // 不需要展示的场合（未开启、没点歌、满屏歌词、勾选暂停隐藏后的暂停）直接关闭窗口，不留任何黑底块。
        {
            let desk = desk_window();
            let open = app.windows().contains(&desk);
            let paused = matches!(self.player.snapshot().state, ST_PAUSED);
            let show_desk = self.cfg.desktop_lyrics
                && !self.lyric_full
                && !win::desk_fullscreen_hidden()
                && self.current.is_some()
                && !(self.cfg.dl_hide_on_pause && paused);
            if show_desk {
                if !open {
                    let w = desk_target_width(
                        self.cfg.dl_mode,
                        self.cfg.dl_font_size,
                        self.cfg.dl_col_gap as f32,
                    )
                    .max(DESK_MIN_WIDTH);
                    let h = desk_height(self.cfg.dl_mode, self.cfg.dl_font_size);
                    reset_desk_window_state();
                    log::info(format!(
                        "打开桌面歌词窗口: 配置位置=({}, {}) 尺寸=({}x{})",
                        self.cfg.dl_x, self.cfg.dl_y, w, h
                    ));
                    app.open_window(desk, desk_options(self.cfg.dl_x, self.cfg.dl_y, w, h));
                }
            } else if open {
                app.close_window(desk);
                self.desk_hwnd = 0;
            }
            win::set_desktop_lyrics_on(self.cfg.desktop_lyrics);
            win::set_desktop_lyrics_locked(self.cfg.dl_locked);
            // winit 在帧末尾改 click_through 会重写 EXSTYLE（补回 APPWINDOW、丢 TOOLWINDOW），
            // 这里在每次唤醒的 update 中按精确 HWND 再修一次。
            win::maintain_desk_window(self.desk_hwnd);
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
                log::info(format!("托盘/热键事件消费: {ev:?}"));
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
                    TrayEvent::Panel => {
                        // 全局快捷键「显示/隐藏面板」：隐藏/最小化时唤出并聚焦，可见时隐藏到托盘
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
                    TrayEvent::DesktopLyrics => {
                        self.toggle_desktop_lyrics();
                    }
                    TrayEvent::DesktopLyricsLock => {
                        self.cfg.dl_locked = !self.cfg.dl_locked;
                        self.cfg_dirty = true;
                        self.toasts.push(if self.cfg.dl_locked {
                            "桌面歌词已锁定（鼠标穿透，可在托盘或主窗口解锁）".into()
                        } else {
                            "桌面歌词已解锁（可拖动位置）".into()
                        });
                        if let Some(w) = &self.ui_waker {
                            w.wake();
                        }
                    }
                    TrayEvent::Quit => self.allow_quit = true,
                }
            }
        }

        // 系统文件夹选择器结果（独立对话框线程返回）：按用途分流并记住上次所在目录。
        #[cfg(windows)]
        if let Some(res) = win::take_folder_pick_result() {
            log::info(format!(
                "选择文件夹结果: target={:?}, picked={:?}, last_dir={:?}",
                res.target, res.picked, res.last_dir
            ));
            let mut cfg_changed = false;
            match res.target {
                win::FolderPickTarget::Root => {
                    if let Some(picked) = res.picked
                        && !self.edit_roots.contains(&picked)
                    {
                        self.edit_roots.push(picked);
                    }
                }
                win::FolderPickTarget::Batch => {
                    if let Some(picked) = res.picked {
                        self.cfg.batch_dir = picked;
                        cfg_changed = true;
                    }
                }
            }
            if let Some(dir) = res.last_dir
                && self.cfg.last_pick_dir != dir
            {
                self.cfg.last_pick_dir = dir;
                cfg_changed = true;
            }
            if cfg_changed {
                self.save_cfg();
            }
            if let Some(w) = &self.ui_waker {
                w.wake();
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


pub(crate) fn fmt_time(secs: f64) -> String {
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

#[cfg(test)]
mod tests {
    use super::{fmt_thousands, path_key, sample_names, song_key, quality_desc, same_quality_key, track_display_name};
    use crate::library::{SourceRef, Track};

    fn track(title: &str, artist: &str, format: &str, quality: &str) -> Track {
        Track {
            id: 1,
            source: SourceRef::External,
            source_key: "file:".into(),
            path: "C:\\a.flac".into(),
            file_name: "a.flac".into(),
            dir_name: "Music".into(),
            title: title.into(),
            artist: artist.into(),
            album: String::new(),
            duration: 1.0,
            format: format.into(),
            quality: quality.into(),
            lyrics: crate::library::LyricsSource::None,
            has_cover: false,
            size: 1,
        }
    }

    #[test]
    fn thousands_separator() {
        assert_eq!(fmt_thousands(0), "0");
        assert_eq!(fmt_thousands(999), "999");
        assert_eq!(fmt_thousands(1000), "1,000");
        assert_eq!(fmt_thousands(47185920), "47,185,920");
    }

    #[test]
    fn drag_drop_duplicate_keys() {
        // 路径比较键：归一化 + 小写（大小写不敏感）
        assert_eq!(path_key("D:/Music//A.FLAC"), "d:\\music\\a.flac");
        // 歌名 / 歌手比较键：去空白 + 小写
        let a = track(" 晴天 ", "周杰伦", "FLAC", "24bit/96kHz");
        let b = track("晴天", "周杰伦", "flac", "24bit/96KHz");
        let c = track("晴天", "周杰伦", "MP3", "320kbps");
        assert_eq!(song_key(&a), song_key(&b));
        assert!(same_quality_key(&a, &b));
        // 同歌名歌手但格式 / 音质不同 → 视为同名冲突而非重复
        assert!(!same_quality_key(&a, &c));
        assert_eq!(quality_desc(&c), "MP3 · 320kbps");
        assert_eq!(quality_desc(&track("x", "y", "", "")), "未知音质");
        assert_eq!(track_display_name(&a), "周杰伦 - 晴天");
        assert_eq!(track_display_name(&track("只有歌名", "", "MP3", "")), "只有歌名");
        assert_eq!(sample_names(&["a".into(), "b".into(), "c".into(), "d".into()], 3), "a、b、c 等");
        assert_eq!(sample_names(&["a".into()], 3), "a");
    }

    #[test]
    fn drag_drop_insert_index() {
        use super::insert_index_for_y;
        // 第 0 行上半 → 插到最前；下半 → 插到第 0 行之后
        assert_eq!(insert_index_for_y(110.0, 100.0, 0.0, 58.0, 5), 0);
        assert_eq!(insert_index_for_y(140.0, 100.0, 0.0, 58.0, 5), 1);
        // 第 2 行顶部 → 插到第 2 行之前
        assert_eq!(insert_index_for_y(216.0, 100.0, 0.0, 58.0, 5), 2);
        // 已向下滚动 116 像素（2 行）：视口顶部对应第 2 行
        assert_eq!(insert_index_for_y(100.0, 100.0, 116.0, 58.0, 8), 2);
        assert_eq!(insert_index_for_y(129.0, 100.0, 116.0, 58.0, 8), 3);
        // 视口上方（列表表头）→ 0；超出末尾 → 夹到 count
        assert_eq!(insert_index_for_y(50.0, 100.0, 0.0, 58.0, 5), 0);
        assert_eq!(insert_index_for_y(9999.0, 100.0, 0.0, 58.0, 5), 5);
    }
}

/// 千分位格式（用于文件大小提示，如 `47,185,920`）。
fn fmt_thousands(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// 曲目菜单共用片段：「添加到歌单 ▸」（新建歌单… + 分隔线 + 各歌单，已在其中的勾选并禁用）。
/// 左栏歌曲列表、播放条菜单、右侧播放列表行菜单三处共用。
fn song_menu_add_to_playlist(
    ui: &mut Ui<'_>,
    track_id: u64,
    added: &[(String, bool)],
) -> Option<SongMenuAction> {
    let mut act = None;
    ui.submenu("添加到歌单")
        .icon(IconName::List)
        .children(|ui| {
            if ui
                .menu_item("新建歌单…")
                .icon(IconName::Plus)
                .clicked()
            {
                act = Some(SongMenuAction::NewPlaylist { id: track_id });
            }
            if !added.is_empty() {
                ui.menu_separator();
            }
            for (name, in_pl) in added {
                if ui
                    .menu_item(name.clone())
                    .checked(*in_pl)
                    .disabled(*in_pl)
                    .clicked()
                {
                    act = Some(SongMenuAction::AddToPlaylist {
                        id: track_id,
                        pl: name.clone(),
                    });
                }
            }
        });
    act
}

/// 曲目菜单共用片段：「搜索/替换歌词」与「打开文件所在目录」（仅本地曲目）。
fn song_menu_track_tools(
    ui: &mut Ui<'_>,
    track_id: u64,
    is_local: bool,
) -> Option<SongMenuAction> {
    let mut act = None;
    if ui
        .menu_item("歌曲详情")
        .icon(IconName::Info)
        .clicked()
    {
        act = Some(SongMenuAction::Details { id: track_id });
    }
    if ui
        .menu_item("搜索/替换歌词")
        .icon(IconName::Search)
        .clicked()
    {
        act = Some(SongMenuAction::LyricSearch { id: track_id });
    }
    if is_local
        && ui
            .menu_item("编辑歌曲信息")
            .icon(IconName::Edit)
            .clicked()
    {
        act = Some(SongMenuAction::EditMeta { id: track_id });
    }
    if is_local
        && ui
            .menu_item("打开文件所在目录")
            .icon(IconName::FolderOpen)
            .clicked()
    {
        act = Some(SongMenuAction::OpenDir { id: track_id });
    }
    act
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
