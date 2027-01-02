//! 播放引擎：在独立线程中驱动 Windows Media Foundation 的 MediaPlayer，UI 线程通过原子量读取状态。

use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub const ST_IDLE: u8 = 0;
pub const ST_OPENING: u8 = 1;
pub const ST_PLAYING: u8 = 2;
pub const ST_PAUSED: u8 = 3;
pub const ST_ENDED: u8 = 4;
pub const ST_ERROR: u8 = 5;

struct Shared {
    state: AtomicU8,
    pos_ms: AtomicU64,
    dur_ms: AtomicU64,
    error: Mutex<Option<String>>,
    /// 界面唤醒器：引擎线程在状态/进度变化时主动唤醒界面重绘（暂停后恢复播放等场景）。
    wake: Mutex<Option<cpui::Waker>>,
}

/// 状态或进度变化时唤醒界面线程。
fn signal(shared: &Shared, last: &mut (u8, u64)) {
    let now = (
        shared.state.load(Ordering::Relaxed),
        shared.pos_ms.load(Ordering::Relaxed),
    );
    if now != *last {
        *last = now;
        if let Some(w) = shared.wake.lock().unwrap().clone() {
            w.wake();
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct PlayerState {
    pub state: u8,
    pub position: f64,
    pub duration: f64,
}

enum Cmd {
    Open(String),
    /// 打开音频但不自动播放（用于启动时恢复上次的当前歌曲），并跳到 `position` 秒处。
    LoadPaused(String, f64),
    Play,
    Pause,
    Seek(f64),
    Volume(f64),
    /// 开关 Windows 系统媒体键响应（SMTC CommandManager）。
    MediaKeys(bool),
    Stop,
    Quit,
}

pub struct Player {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    pub fn new(volume: f32, media_keys: bool) -> Self {
        let shared = Arc::new(Shared {
            state: AtomicU8::new(ST_IDLE),
            pos_ms: AtomicU64::new(0),
            dur_ms: AtomicU64::new(0),
            error: Mutex::new(None),
            wake: Mutex::new(None),
        });
        let (tx, rx) = channel::<Cmd>();
        let shared2 = shared.clone();
        let thread = thread::spawn(move || {
            engine_thread(rx, shared2, volume.clamp(0.0, 1.0) as f64, media_keys)
        });
        Self {
            shared,
            tx,
            thread: Some(thread),
        }
    }

    pub fn open(&self, target: &str) {
        let _ = self.tx.send(Cmd::Open(target.to_string()));
    }

    pub fn load_paused(&self, target: &str, position: f64) {
        let _ = self
            .tx
            .send(Cmd::LoadPaused(target.to_string(), position.max(0.0)));
    }

    pub fn play(&self) {
        let _ = self.tx.send(Cmd::Play);
    }

    pub fn pause(&self) {
        let _ = self.tx.send(Cmd::Pause);
    }

    pub fn seek(&self, secs: f64) {
        let _ = self.tx.send(Cmd::Seek(secs));
    }

    pub fn set_volume(&self, volume: f32) {
        let _ = self.tx.send(Cmd::Volume(volume.clamp(0.0, 1.0) as f64));
    }

    pub fn set_media_keys_enabled(&self, enabled: bool) {
        let _ = self.tx.send(Cmd::MediaKeys(enabled));
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    pub fn set_waker(&self, waker: cpui::Waker) {
        *self.shared.wake.lock().unwrap() = Some(waker);
    }

    pub fn snapshot(&self) -> PlayerState {
        PlayerState {
            state: self.shared.state.load(Ordering::Relaxed),
            position: self.shared.pos_ms.load(Ordering::Relaxed) as f64 / 1000.0,
            duration: self.shared.dur_ms.load(Ordering::Relaxed) as f64 / 1000.0,
        }
    }

    pub fn take_error(&self) -> Option<String> {
        self.shared.error.lock().unwrap().take()
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.tx.send(Cmd::Stop);
        let _ = self.tx.send(Cmd::Quit);
        // 不 join：避免退出时被阻塞在音频/网络调用上；进程退出会回收线程与音频设备。
        self.thread.take();
    }
}

/// 绑定一条 SMTC 命令到界面事件；`Handled=true` 阻止 MediaPlayer 的默认单源行为（如切歌无列表可切）。
#[cfg(windows)]
macro_rules! bind_smtc {
    ($cm:expr, $event:ident, $args:ty, $ev:expr, $label:literal) => {{
        let _ = $cm.$event(&TypedEventHandler::new(
            move |_, args: windows::core::Ref<$args>| {
                if let Ok(args) = args.ok()
                    && !args.Handled().unwrap_or(false)
                {
                    let _ = args.SetHandled(true);
                    crate::log::info(format!("系统媒体键触发: {}", $label));
                    crate::win::emit_tray_event($ev);
                }
                Ok(())
            },
        ));
    }};
}

/// 切换 MediaPlayer 自带的 SMTC 命令管理器：关闭时系统媒体键完全不落到本程序。
#[cfg(windows)]
fn apply_media_keys(cm: &windows::Media::Playback::MediaPlaybackCommandManager, enabled: bool) {
    use windows::Media::Playback::MediaCommandEnablingRule;
    if enabled {
        // 本程序不使用 MediaPlaybackList，Auto 规则下上一首/下一首会被系统禁用，需显式启用。
        if let Ok(b) = cm.PlayBehavior() {
            let _ = b.SetEnablingRule(MediaCommandEnablingRule::Always);
        }
        if let Ok(b) = cm.PauseBehavior() {
            let _ = b.SetEnablingRule(MediaCommandEnablingRule::Always);
        }
        if let Ok(b) = cm.PreviousBehavior() {
            let _ = b.SetEnablingRule(MediaCommandEnablingRule::Always);
        }
        if let Ok(b) = cm.NextBehavior() {
            let _ = b.SetEnablingRule(MediaCommandEnablingRule::Always);
        }
    }
    let _ = cm.SetIsEnabled(enabled);
}

#[cfg(windows)]
fn engine_thread(rx: Receiver<Cmd>, shared: Arc<Shared>, volume: f64, media_keys: bool) {
    use crate::win::TrayEvent;
    use windows::core::HSTRING;
    use windows::Foundation::{TimeSpan, TypedEventHandler, Uri};
    use windows::Media::Core::MediaSource;
    use windows::Media::Playback::{
        MediaPlaybackCommandManagerNextReceivedEventArgs,
        MediaPlaybackCommandManagerPauseReceivedEventArgs,
        MediaPlaybackCommandManagerPlayReceivedEventArgs,
        MediaPlaybackCommandManagerPreviousReceivedEventArgs, MediaPlaybackState, MediaPlayer,
        MediaPlayerFailedEventArgs,
    };
    use windows::Storage::StorageFile;
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};

    unsafe {
        let _ = RoInitialize(RO_INIT_MULTITHREADED);
    }

    let player = match MediaPlayer::new() {
        Ok(p) => p,
        Err(e) => {
            *shared.error.lock().unwrap() = Some(format!("初始化音频引擎失败：{e}"));
            shared.state.store(ST_ERROR, Ordering::Relaxed);
            return;
        }
    };
    let _ = player.SetVolume(volume);

    // Windows 系统媒体键（SMTC）：MediaPlayer 自带 CommandManager（自动同步播放状态与按钮可用状态）。
    // 事件转发到托盘/热键的 TrayEvent 通道，由界面线程执行切歌与播放/暂停。
    let cmd_mgr = player.CommandManager().ok();
    if let Some(cm) = &cmd_mgr {
        bind_smtc!(
            cm,
            PlayReceived,
            MediaPlaybackCommandManagerPlayReceivedEventArgs,
            TrayEvent::PlayPause,
            "播放"
        );
        bind_smtc!(
            cm,
            PauseReceived,
            MediaPlaybackCommandManagerPauseReceivedEventArgs,
            TrayEvent::PlayPause,
            "暂停"
        );
        bind_smtc!(
            cm,
            PreviousReceived,
            MediaPlaybackCommandManagerPreviousReceivedEventArgs,
            TrayEvent::Prev,
            "上一首"
        );
        bind_smtc!(
            cm,
            NextReceived,
            MediaPlaybackCommandManagerNextReceivedEventArgs,
            TrayEvent::Next,
            "下一首"
        );
        apply_media_keys(cm, media_keys);
    }

    let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let failed: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    {
        let ended = ended.clone();
        let _ = player.MediaEnded(&TypedEventHandler::new(move |_, _| {
            ended.store(true, Ordering::SeqCst);
            Ok(())
        }));
    }
    {
        let failed = failed.clone();
        let _ = player.MediaFailed(&TypedEventHandler::new(
            move |_, args: windows::core::Ref<MediaPlayerFailedEventArgs>| {
                if let Ok(a) = args.ok() {
                    let err = a.Error().map(|e| format!("{e:?}")).unwrap_or_default();
                    let msg = a
                        .ErrorMessage()
                        .map(|s| s.to_string_lossy())
                        .unwrap_or_default();
                    *failed.lock().unwrap() = Some(format!("{err} {msg}").trim().to_string());
                }
                Ok(())
            },
        ));
    }

    let open_source = |target: &str| -> windows::core::Result<()> {
        let source = if target.starts_with("http://") || target.starts_with("https://") {
            let uri = Uri::CreateUri(&HSTRING::from(target))?;
            MediaSource::CreateFromUri(&uri)?
        } else {
            let norm = crate::config::normalize_local_path(target);
            let file =
                StorageFile::GetFileFromPathAsync(&HSTRING::from(norm.as_str()))?.join()?;
            MediaSource::CreateFromStorageFile(&file)?
        };
        player.SetSource(&source)
    };

    let mut opened = false;
    let mut signal_last: (u8, u64) = (ST_IDLE, 0);
    // 恢复当前歌曲时待应用的续播位置（秒）：媒体就绪（NaturalDuration > 0）后才 SetPosition，
    // 否则 MediaPlayer 会忽略过早的设置。
    let mut pending_restore: Option<f64> = None;
    loop {
        let mut cmds: Vec<Cmd> = Vec::new();
        match rx.recv_timeout(Duration::from_millis(40)) {
            Ok(c) => cmds.push(c),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        while let Ok(c) = rx.try_recv() {
            cmds.push(c);
        }
        let mut quit = false;
        for cmd in cmds {
            match cmd {
                Cmd::Open(target) => {
                    *failed.lock().unwrap() = None;
                    ended.store(false, Ordering::SeqCst);
                    pending_restore = None;
                    shared.pos_ms.store(0, Ordering::Relaxed);
                    shared.dur_ms.store(0, Ordering::Relaxed);
                    shared.state.store(ST_OPENING, Ordering::Relaxed);
                    match open_source(&target) {
                        Ok(()) => {
                            opened = true;
                            let _ = player.Play();
                        }
                        Err(e) => {
                            *failed.lock().unwrap() = Some(format!("打开音频失败：{e}"));
                        }
                    }
                }
                Cmd::LoadPaused(target, position) => {
                    *failed.lock().unwrap() = None;
                    ended.store(false, Ordering::SeqCst);
                    shared.pos_ms.store(0, Ordering::Relaxed);
                    shared.dur_ms.store(0, Ordering::Relaxed);
                    shared.state.store(ST_OPENING, Ordering::Relaxed);
                    let pos = position.clamp(0.0, 86400.0);
                    pending_restore = if pos > 0.5 { Some(pos) } else { None };
                    // 先把共享位置设为恢复值，界面立即显示上次进度（媒体就绪后再真正 SetPosition）。
                    shared
                        .pos_ms
                        .store((pos * 1000.0) as u64, Ordering::Relaxed);
                    match open_source(&target) {
                        Ok(()) => {
                            opened = true;
                            let _ = player.Pause();
                            shared.state.store(ST_PAUSED, Ordering::Relaxed);
                        }
                        Err(e) => {
                            pending_restore = None;
                            shared.pos_ms.store(0, Ordering::Relaxed);
                            *failed.lock().unwrap() = Some(format!("打开音频失败：{e}"));
                        }
                    }
                }
                Cmd::Play => {
                    if opened {
                        // 恢复的续播位置若还没应用，播放前先尝试设置一次（不可用则等 tick 就绪后再设）。
                        if let Some(want) = pending_restore
                            && let Ok(s) = player.PlaybackSession()
                        {
                            let _ = s.SetPosition(TimeSpan {
                                Duration: (want * 1e7) as i64,
                            });
                        }
                        if shared.state.load(Ordering::Relaxed) == ST_ENDED {
                            if let Ok(s) = player.PlaybackSession() {
                                let _ = s.SetPosition(TimeSpan { Duration: 0 });
                            }
                            shared.state.store(ST_OPENING, Ordering::Relaxed);
                        }
                        let _ = player.Play();
                    }
                }
                Cmd::Pause => {
                    if opened {
                        let _ = player.Pause();
                    }
                }
                Cmd::Seek(secs) => {
                    pending_restore = None;
                    if opened {
                        if let Ok(s) = player.PlaybackSession() {
                            let _ = s.SetPosition(TimeSpan {
                                Duration: (secs.max(0.0) * 1e7) as i64,
                            });
                        }
                        if shared.state.load(Ordering::Relaxed) == ST_ENDED {
                            shared.state.store(ST_PAUSED, Ordering::Relaxed);
                        }
                    }
                }
                Cmd::Volume(v) => {
                    let _ = player.SetVolume(v);
                }
                Cmd::MediaKeys(enabled) => {
                    if let Some(cm) = &cmd_mgr {
                        apply_media_keys(cm, enabled);
                        crate::log::info(format!("系统媒体键响应: {}", if enabled { "开启" } else { "关闭" }));
                    }
                }
                Cmd::Stop => {
                    pending_restore = None;
                    if opened {
                        let _ = player.Pause();
                        if let Ok(s) = player.PlaybackSession() {
                            let _ = s.SetPosition(TimeSpan { Duration: 0 });
                        }
                        shared.pos_ms.store(0, Ordering::Relaxed);
                        shared.state.store(ST_PAUSED, Ordering::Relaxed);
                    }
                }
                Cmd::Quit => quit = true,
            }
        }
        if quit {
            break;
        }

        'tick: {
        if !opened {
            break 'tick;
        }
        if let Some(err) = failed.lock().unwrap().take() {
            pending_restore = None;
            *shared.error.lock().unwrap() = Some(err);
            shared.state.store(ST_ERROR, Ordering::Relaxed);
            break 'tick;
        }
        // 续播：等媒体就绪后把位置设到恢复点；设置当轮跳过位置写回，下一轮读回真实值。
        if pending_restore.is_some() {
            let ready = player
                .PlaybackSession()
                .map(|s| s.NaturalDuration().map(|t| t.Duration > 0).unwrap_or(false))
                .unwrap_or(false);
            if ready {
                if let Some(want) = pending_restore.take()
                    && let Ok(s) = player.PlaybackSession()
                {
                    let _ = s.SetPosition(TimeSpan {
                        Duration: (want * 1e7) as i64,
                    });
                    shared
                        .pos_ms
                        .store((want * 1000.0) as u64, Ordering::Relaxed);
                }
                break 'tick;
            }
            // 未就绪：保持共享位置为恢复值，等下一轮再试。
            break 'tick;
        }
        let Ok(session) = player.PlaybackSession() else {
            break 'tick;
        };
        let dur = session
            .NaturalDuration()
            .map(|t| t.Duration as f64 / 1e7)
            .unwrap_or(0.0);
        let pos = session
            .Position()
            .map(|t| t.Duration as f64 / 1e7)
            .unwrap_or(0.0);
        if dur > 0.0 {
            shared.dur_ms.store((dur * 1000.0) as u64, Ordering::Relaxed);
        }
        let cur = shared.state.load(Ordering::Relaxed);
        if ended.swap(false, Ordering::SeqCst) {
            shared.state.store(ST_ENDED, Ordering::Relaxed);
            if dur > 0.0 {
                shared
                    .pos_ms
                    .store((dur * 1000.0) as u64, Ordering::Relaxed);
            }
            break 'tick;
        }
        if cur == ST_ERROR {
            break 'tick;
        }
        let st = session
            .PlaybackState()
            .unwrap_or(MediaPlaybackState::None);
        let mapped = if st == MediaPlaybackState::Opening || st == MediaPlaybackState::Buffering {
            ST_OPENING
        } else if st == MediaPlaybackState::Playing {
            ST_PLAYING
        } else if st == MediaPlaybackState::Paused {
            ST_PAUSED
        } else {
            cur
        };
        // 兜底：部分文件播完没有 MediaEnded 事件，位置到末尾且状态回落为 None 时按结束处理。
        if st == MediaPlaybackState::None
            && (cur == ST_PLAYING || cur == ST_OPENING)
            && dur > 0.0
            && pos >= dur - 0.4
        {
            shared.state.store(ST_ENDED, Ordering::Relaxed);
            shared
                .pos_ms
                .store((dur * 1000.0) as u64, Ordering::Relaxed);
            break 'tick;
        }
        if cur != ST_ENDED {
            shared.state.store(mapped, Ordering::Relaxed);
            shared.pos_ms.store((pos * 1000.0) as u64, Ordering::Relaxed);
        }
        }
        signal(&shared, &mut signal_last);
    }
    if let Some(cm) = &cmd_mgr {
        let _ = cm.SetIsEnabled(false);
    }
    let _ = player.Pause();
}

#[cfg(not(windows))]
fn engine_thread(_rx: Receiver<Cmd>, shared: Arc<Shared>, _volume: f64, _media_keys: bool) {
    *shared.error.lock().unwrap() = Some("当前平台不支持 Media Foundation 播放".into());
    shared.state.store(ST_ERROR, Ordering::Relaxed);
}
