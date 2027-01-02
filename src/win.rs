//! Windows 原生集成：单实例、托盘图标与菜单、无边框守卫、桌面歌词菜单项。
//! 非 Windows 平台提供空实现，保持库可编译。

/// 托盘 / 全局唤醒事件（由托盘线程或第二实例发送，界面线程的 `App::update` 消费）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    Show,
    Toggle,
    PlayPause,
    Prev,
    Next,
    Fullscreen,
    Settings,
    CheckUpdate,
    DesktopLyrics,
    DesktopLyricsLock,
    Panel,
    Quit,
}

/// 文件夹选择结果的用途（避免批量匹配选目录时误加进音源目录列表）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FolderPickTarget {
    /// 添加音源目录。
    #[default]
    Root,
    /// 歌词批量匹配的目标目录。
    Batch,
}

/// 系统文件夹选择器的异步结果（由对话框线程写入，界面线程在 `App::update` 里取走）。
#[derive(Debug, Clone, Default)]
pub struct FolderPickResult {
    /// 本次选择的用途。
    pub target: FolderPickTarget,
    /// 用户确认选中的文件夹（取消时为 `None`）。
    pub picked: Option<String>,
    /// 下次打开对话框时应使用的初始目录（记住上次所在位置）。
    pub last_dir: Option<String>,
}

#[cfg(windows)]
mod imp {
    use super::TrayEvent;
    use crate::log;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
    use std::sync::mpsc::Sender;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT,
        RECT, WPARAM,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
        ScreenToClient,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, OpenEventW, SetEvent,
        WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        EnableWindow, RegisterHotKey, ReleaseCapture, SetCapture, UnregisterHotKey,
    };
    use windows_sys::Win32::UI::Shell::{
        DefSubclassProc, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
        QUNS_RUNNING_D3D_FULL_SCREEN, RemoveWindowSubclass, SHQueryUserNotificationState,
        SetWindowSubclass, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCLIENT, HTLEFT, HTRIGHT,
        DestroyWindow, DispatchMessageW, GWL_STYLE, GetClassNameW, GetClientRect,
        GetCursorPos, GetForegroundWindow, GetMessageW, GetWindowLongW, GetWindowRect,
        GetWindowThreadProcessId, GWL_EXSTYLE, HWND_TOPMOST, IDC_SIZENESW, IDC_SIZENWSE,
        IDC_SIZENS, IDC_SIZEWE, IMAGE_ICON, IsIconic, IsWindow,
        IsWindowVisible, IsZoomed, LoadCursorW, LoadImageW, MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
        MF_STRING, MINMAXINFO, PostMessageW, RegisterClassW, RegisterWindowMessageW,
        SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SendMessageTimeoutW,
        SendMessageW, SetCursor, SetForegroundWindow, SetTimer, SetWindowLongW, SetWindowPos,
        SMTO_ABORTIFHUNG, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        WM_APP, TrackPopupMenu, TranslateMessage, WM_CAPTURECHANGED, WM_EXITSIZEMOVE,
        WM_GETMINMAXINFO, WM_HOTKEY, WM_LBUTTONUP,
        WM_MOUSEMOVE, WM_NCDESTROY, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_QUIT,
        WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WM_USER, WNDCLASSW, WS_CAPTION, WS_EX_APPWINDOW,
        WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_THICKFRAME,
        HTTOP, HTTOPLEFT, HTTOPRIGHT,
    };

    const MUTEX_NAME: &str = "Local\\DMusic.CPUI.SingleInstance\0";
    const WAKE_EVENT: &str = "Local\\DMusic.CPUI.Wake\0";
    const WM_TRAY: u32 = WM_USER + 201;
    /// 主线程请求托盘线程在自有上下文执行 RegisterHotKey 的同步消息。
    const WM_HOTKEYS_SYNC: u32 = WM_APP + 202;
    static PENDING_HK: std::sync::Mutex<Vec<Option<(u32, u32)>>> =
        std::sync::Mutex::new(Vec::new());
    const TRAY_UID: u32 = 1;

    static TRAY_TX: OnceLock<Sender<TrayEvent>> = OnceLock::new();
    static WAKE_FN: OnceLock<cpui::Waker> = OnceLock::new();
    /// 托盘隐藏窗口句柄：全局快捷键以它为宿主注册，`WM_HOTKEY` 在其所属线程消息循环中接收。
    static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
    static TASKBAR_CREATED_MSG: OnceLock<u32> = OnceLock::new();
    /// 桌面歌词当前开关（用于托盘菜单勾选状态）。
    static DESK_LYRICS_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// 更新托盘菜单“桌面歌词”的勾选状态；关闭时复位全屏隐藏标记。
    pub fn set_desktop_lyrics_on(on: bool) {
        DESK_LYRICS_ON.store(on, Ordering::Relaxed);
        if !on {
            DESK_FS_HIDDEN.store(false, Ordering::Relaxed);
        }
    }

    /// 桌面歌词锁定状态（用于托盘菜单勾选状态）。
    static DESK_LYRICS_LOCKED: AtomicBool = AtomicBool::new(false);

    /// 更新托盘菜单“锁定桌面歌词”的勾选状态。
    pub fn set_desktop_lyrics_locked(locked: bool) {
        DESK_LYRICS_LOCKED.store(locked, Ordering::Relaxed);
    }

    // ---- 全屏检测（抄自 QuickFile 悬浮球）：前台全屏时临时隐藏桌面歌词，退出全屏恢复 ----
    static DESK_FS_HIDDEN: AtomicBool = AtomicBool::new(false);
    /// 当前桌面歌词窗口句柄（由 `maintain_desk_window` 每帧更新；窗口关闭时为 0）。
    static DESK_FS_HWND: AtomicIsize = AtomicIsize::new(0);
    static DESK_FS_PENDING: AtomicBool = AtomicBool::new(false);
    /// 桌面歌词所在显示器的 `rcMonitor` 缓存：窗口被全屏隐藏（句柄失效）后仍据此判断是否退出全屏。
    static DESK_MON_RECT: std::sync::Mutex<Option<(i32, i32, i32, i32)>> =
        std::sync::Mutex::new(None);
    const DESK_FS_TIMER_ID: usize = 11;
    const DESK_FS_TIMER_MS: u32 = 500;
    const WM_DESK_FS_SYNC: u32 = WM_APP + 203;
    const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
    const EVENT_SYSTEM_CAPTURESTART: u32 = 0x0008;
    const EVENT_SYSTEM_CAPTUREEND: u32 = 0x0009;
    const EVENT_SYSTEM_MINIMIZESTART: u32 = 0x0016;
    const EVENT_SYSTEM_MINIMIZEEND: u32 = 0x0017;
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    /// 抄自 QuickFile 的 `BOTTOM_VOL_GAME_EXES`：部分游戏（窗口化无边框/非标准全屏）窗口矩形
    /// 不一定盖满 `rcMonitor`，按进程名兜底也视为游戏全屏，隐藏桌面歌词。
    const GAME_EXES: &[&str] = &[
        "league of legends.exe",
        "cs2.exe",
        "dota2.exe",
        "valorant-win64-shipping.exe",
        "overwatch.exe",
        "tslgame.exe",
        "genshinimpact.exe",
        "yuanshen.exe",
    ];

    type DeskWinEventProc = Option<
        unsafe extern "system" fn(
            h_win_event_hook: isize,
            event: u32,
            hwnd: HWND,
            id_object: i32,
            id_child: i32,
            id_event_thread: u32,
            dwms_event_time: u32,
        ),
    >;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWinEventHook(
            event_min: u32,
            event_max: u32,
            hmod_win_event_proc: isize,
            pfn_win_event_proc: DeskWinEventProc,
            id_process: u32,
            id_thread: u32,
            dw_flags: u32,
        ) -> isize;
    }

    fn post_desk_fs_sync() {
        if DESK_FS_PENDING.swap(true, Ordering::AcqRel) {
            return;
        }
        let h = TRAY_HWND.load(Ordering::SeqCst) as HWND;
        if h.is_null() {
            DESK_FS_PENDING.store(false, Ordering::Release);
            return;
        }
        let ok = unsafe { PostMessageW(h, WM_DESK_FS_SYNC, 0, 0) };
        if ok == 0 {
            DESK_FS_PENDING.store(false, Ordering::Release);
        }
    }

    unsafe extern "system" fn desk_fs_win_event_proc(
        _hook: isize,
        _event: u32,
        _hwnd: HWND,
        _id_object: i32,
        _id_child: i32,
        _id_event_thread: u32,
        _dwms_event_time: u32,
    ) {
        post_desk_fs_sync();
    }

    fn install_desk_fs_hooks() {
        unsafe {
            let h1 = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                0,
                Some(desk_fs_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            let h2 = SetWinEventHook(
                EVENT_SYSTEM_MINIMIZESTART,
                EVENT_SYSTEM_MINIMIZEEND,
                0,
                Some(desk_fs_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            let h3 = SetWinEventHook(
                EVENT_SYSTEM_CAPTURESTART,
                EVENT_SYSTEM_CAPTUREEND,
                0,
                Some(desk_fs_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            );
            let _ = (h1, h2, h3);
        }
    }

    fn wide_eq_ascii(buf: &[u16], s: &str) -> bool {
        buf.len() == s.len() && buf.iter().zip(s.bytes()).all(|(&w, b)| w == b as u16)
    }

    fn is_desktop_or_taskbar_class_wide(buf: &[u16]) -> bool {
        wide_eq_ascii(buf, "Progman")
            || wide_eq_ascii(buf, "WorkerW")
            || wide_eq_ascii(buf, "Shell_TrayWnd")
            || wide_eq_ascii(buf, "Shell_SecondaryTrayWnd")
            || wide_eq_ascii(buf, "Windows.UI.Core.CoreWindow")
            || wide_eq_ascii(buf, "TopLevelWindowForOverflowXamlIsland")
            || wide_eq_ascii(buf, "NotifyIconOverflowWindow")
            || wide_eq_ascii(buf, "Xaml_WindowedPopupClass")
    }

    fn window_covers_monitor(win: RECT, mon: RECT) -> bool {
        win.left <= mon.left
            && win.top <= mon.top
            && win.right >= mon.right
            && win.bottom >= mon.bottom
    }

    /// 前台窗口进程名是否在已知游戏列表里（等价 QuickFile `is_bottom_bar_blocked` 的后半段判定）。
    unsafe fn foreground_is_game_exe() -> bool {
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        };
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(fg, &mut pid);
            if pid == 0 {
                return false;
            }
            let proc_handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if proc_handle.is_null() {
                return false;
            }
            let mut buf = [0u16; 260];
            let mut len = buf.len() as u32;
            let ok = QueryFullProcessImageNameW(proc_handle, 0, buf.as_mut_ptr(), &mut len);
            let _ = CloseHandle(proc_handle);
            if ok == 0 || len == 0 {
                return false;
            }
            let path = String::from_utf16_lossy(&buf[..len as usize]);
            let exe = path.rsplit('\\').next().unwrap_or(&path).to_ascii_lowercase();
            GAME_EXES.contains(&exe.as_str())
        }
    }

    /// 判断桌面歌词所在显示器上是否存在全屏前台窗口（其他显示器全屏不影响本屏桌面歌词）：
    /// 独占全屏用 `SHQueryUserNotificationState`，无边框全屏（含浏览器 F11）用前台窗口矩形
    /// 覆盖桌面歌词所在显示器的 `rcMonitor` 判定。桌面歌词窗口关闭后沿用缓存的显示器范围。
    unsafe fn is_foreground_fullscreen_for_desk(desk_hwnd: HWND) -> bool {
        unsafe {
            let fg = GetForegroundWindow();
            if fg.is_null() || fg == desk_hwnd || IsWindowVisible(fg) == 0 {
                return false;
            }
            // 本进程自己的窗口（主窗口/满屏歌词/弹窗）不算需要隐藏桌面歌词的全屏窗口。
            let mut fg_pid = 0u32;
            GetWindowThreadProcessId(fg, &mut fg_pid);
            if fg_pid == std::process::id() {
                return false;
            }

            let desk_mon_rect: Option<RECT> = if !desk_hwnd.is_null() && IsWindow(desk_hwnd) != 0 {
                let mon = MonitorFromWindow(desk_hwnd, MONITOR_DEFAULTTONEAREST);
                if mon.is_null() {
                    None
                } else {
                    let mut mi: MONITORINFO = std::mem::zeroed();
                    mi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                    if GetMonitorInfoW(mon, &mut mi) == 0 {
                        None
                    } else {
                        if let Ok(mut g) = DESK_MON_RECT.lock() {
                            *g = Some((
                                mi.rcMonitor.left,
                                mi.rcMonitor.top,
                                mi.rcMonitor.right,
                                mi.rcMonitor.bottom,
                            ));
                        }
                        Some(mi.rcMonitor)
                    }
                }
            } else {
                DESK_MON_RECT.lock().ok().and_then(|g| {
                    g.map(|(l, t, r, b)| RECT {
                        left: l,
                        top: t,
                        right: r,
                        bottom: b,
                    })
                })
            };
            let Some(desk_rect) = desk_mon_rect else {
                return false;
            };

            let fg_mon = MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST);
            if fg_mon.is_null() {
                return false;
            }
            let mut fi: MONITORINFO = std::mem::zeroed();
            fi.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
            if GetMonitorInfoW(fg_mon, &mut fi) == 0 {
                return false;
            }
            if fi.rcMonitor.left != desk_rect.left
                || fi.rcMonitor.top != desk_rect.top
                || fi.rcMonitor.right != desk_rect.right
                || fi.rcMonitor.bottom != desk_rect.bottom
            {
                return false;
            }

            let mut state = 0;
            if SHQueryUserNotificationState(&mut state) == 0
                && state == QUNS_RUNNING_D3D_FULL_SCREEN
            {
                return true;
            }

            // 游戏进程名兜底（对应 QuickFile 的 BOTTOM_VOL_GAME_EXES）。
            if foreground_is_game_exe() {
                return true;
            }

            let mut class_buf = [0u16; 64];
            let len = GetClassNameW(fg, class_buf.as_mut_ptr(), class_buf.len() as i32);
            if len > 0 && is_desktop_or_taskbar_class_wide(&class_buf[..len as usize]) {
                return false;
            }

            let mut win_rect: RECT = std::mem::zeroed();
            if GetWindowRect(fg, &mut win_rect) == 0 {
                return false;
            }
            window_covers_monitor(win_rect, desk_rect)
        }
    }

    /// 托盘线程内同步全屏状态（事件钩子 + 500ms 兜底定时器触发）；状态变化时唤醒界面线程。
    fn sync_desk_fullscreen() {
        if !DESK_LYRICS_ON.load(Ordering::Relaxed) {
            if DESK_FS_HIDDEN.swap(false, Ordering::Relaxed) {
                if let Some(w) = WAKE_FN.get() {
                    w.wake();
                }
            }
            return;
        }
        let hwnd = DESK_FS_HWND.load(Ordering::Relaxed) as HWND;
        let fullscreen = unsafe { is_foreground_fullscreen_for_desk(hwnd) };
        let was = DESK_FS_HIDDEN.swap(fullscreen, Ordering::Relaxed);
        if fullscreen != was {
            log::info(if fullscreen {
                "检测到全屏窗口，隐藏桌面歌词"
            } else {
                "退出全屏，恢复显示桌面歌词"
            });
            if let Some(w) = WAKE_FN.get() {
                w.wake();
            }
        }
    }

    /// 桌面歌词当前是否因前台全屏而临时隐藏（界面线程据此关闭/恢复桌面歌词窗口）。
    pub fn desk_fullscreen_hidden() -> bool {
        DESK_FS_HIDDEN.load(Ordering::Relaxed)
    }

    fn wide_z(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 若已是首个实例返回 `true`；否则唤醒已有实例并返回 `false`。
    pub fn claim_single_instance() -> bool {
        let name: Vec<u16> = MUTEX_NAME.encode_utf16().collect();
        unsafe {
            let handle = CreateMutexW(std::ptr::null(), 1, name.as_ptr());
            if handle.is_null() {
                return true;
            }
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let ev_name: Vec<u16> = WAKE_EVENT.encode_utf16().collect();
                let ev = OpenEventW(EVENT_MODIFY_STATE, 0, ev_name.as_ptr());
                if !ev.is_null() {
                    SetEvent(ev);
                    CloseHandle(ev);
                }
                CloseHandle(handle);
                return false;
            }
            true
        }
    }

    pub struct TrayHandle {
        hwnd: usize,
    }

    impl Drop for TrayHandle {
        fn drop(&mut self) {
            let hwnd = self.hwnd as HWND;
            if !hwnd.is_null() {
                unsafe {
                    let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
                    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
                    nid.hWnd = hwnd;
                    nid.uID = TRAY_UID;
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    PostMessageW(hwnd, WM_QUIT, 0, 0);
                }
            }
        }
    }

    /// 初始化托盘图标、第二实例唤醒监听线程。
    pub fn init_tray_and_wake(tx: Sender<TrayEvent>, waker: cpui::Waker) -> TrayHandle {
        let _ = TRAY_TX.set(tx.clone());
        let _ = WAKE_FN.set(waker.clone());

        std::thread::spawn(move || {
            let ev_name: Vec<u16> = WAKE_EVENT.encode_utf16().collect();
            let ev = unsafe { CreateEventW(std::ptr::null(), 0, 0, ev_name.as_ptr()) };
            if ev.is_null() {
                return;
            }
            loop {
                let res = unsafe { WaitForSingleObject(ev as HANDLE, u32::MAX) };
                if res == 0 {
                    let _ = tx.send(TrayEvent::Show);
                    waker.wake();
                }
            }
        });

        let (hwnd_tx, hwnd_rx) = std::sync::mpsc::channel::<usize>();
        std::thread::spawn(move || unsafe {
            let hinst = GetModuleHandleW(std::ptr::null());
            let cls_name = wide_z("DMusicCpuiTrayClass");
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(tray_wndproc);
            wc.hInstance = hinst;
            wc.lpszClassName = cls_name.as_ptr();
            RegisterClassW(&wc);

            let hwnd = CreateWindowExW(
                0,
                cls_name.as_ptr(),
                cls_name.as_ptr(),
                0,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                hinst,
                std::ptr::null(),
            );
            if hwnd.is_null() {
                let _ = hwnd_tx.send(0);
                return;
            }
            TRAY_HWND.store(hwnd as isize, Ordering::SeqCst);
            // 全屏检测：前台切换/最小化/捕获事件即时触发，500ms 定时器兜底（无边框全屏切换等无事件场景）。
            install_desk_fs_hooks();
            SetTimer(hwnd, DESK_FS_TIMER_ID, DESK_FS_TIMER_MS, None);

            let tc_name = wide_z("TaskbarCreated");
            let _ = TASKBAR_CREATED_MSG.set(RegisterWindowMessageW(tc_name.as_ptr()));
            let nid = add_tray_icon(hwnd, hinst);
            let _ = hwnd_tx.send(hwnd as usize);

            let mut msg = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                // WM_HOTKEY 若发往窗口会在 DispatchMessageW 时进入 tray_wndproc；
                // 这里在循环里统一拦截处理，兼容 hwnd 为 NULL 的情况，避免重复派发。
                if msg.message == WM_HOTKEY {
                    emit_hotkey(msg.wParam as i32);
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            Shell_NotifyIconW(NIM_DELETE, &nid);
            DestroyWindow(hwnd);
        });

        let hwnd = hwnd_rx.recv().unwrap_or(0);
        TrayHandle { hwnd }
    }

    unsafe fn add_tray_icon(hwnd: HWND, hinst: *mut core::ffi::c_void) -> NOTIFYICONDATAW {
        // 资源 ID 1 为 build.rs 嵌入的 icons/app.ico。
        let icon = unsafe { LoadImageW(hinst, 1 as *const u16, IMAGE_ICON, 32, 32, 0) };
        let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_UID;
        nid.uFlags = NIF_MESSAGE | NIF_TIP | if !icon.is_null() { NIF_ICON } else { 0 };
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = icon;
        let tip: Vec<u16> = format!("音界 v{} · 音乐播放器", env!("CARGO_PKG_VERSION"))
            .encode_utf16()
            .collect();
        let n = tip.len().min(nid.szTip.len() - 1);
        nid.szTip[..n].copy_from_slice(&tip[..n]);
        unsafe { Shell_NotifyIconW(NIM_ADD, &nid) };
        nid
    }

    unsafe extern "system" fn tray_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if TASKBAR_CREATED_MSG.get().is_some_and(|&m| m != 0 && msg == m) {
            let hinst = unsafe { GetModuleHandleW(std::ptr::null()) };
            let _ = unsafe { add_tray_icon(hwnd, hinst) };
            return 0;
        }
        match msg {
            WM_TRAY => {
                match lparam as u32 {
                    WM_LBUTTONUP => emit(TrayEvent::Toggle),
                    WM_RBUTTONUP => unsafe { show_tray_menu(hwnd) },
                    _ => {}
                }
                0
            }
            WM_HOTKEY => {
                emit_hotkey(wparam as i32);
                0
            }
            WM_DESK_FS_SYNC => {
                DESK_FS_PENDING.store(false, Ordering::Release);
                sync_desk_fullscreen();
                0
            }
            WM_TIMER if wparam == DESK_FS_TIMER_ID => {
                sync_desk_fullscreen();
                0
            }
            WM_HOTKEYS_SYNC => {
                // 必须在托盘线程内调用 RegisterHotKey（窗口属主线程），否则系统直接拒绝。
                let items = PENDING_HK.lock().map(|m| m.clone()).unwrap_or_default();
                let base = crate::hotkeys::HK_ID_PLAY_PAUSE;
                let mut mask: LRESULT = 0;
                unsafe {
                    for i in 0..5 {
                        UnregisterHotKey(hwnd, base + i as i32);
                    }
                    for (i, item) in items.iter().take(5).enumerate() {
                        if let Some((mods, vk)) = item {
                            if RegisterHotKey(hwnd, base + i as i32, *mods, *vk) == 0 {
                                mask |= 1 << i;
                            }
                        }
                    }
                }
                log::info(format!("全局快捷键已应用(托盘线程): items={items:?}, failed_mask={mask}"));
                mask
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn emit_hotkey(id: i32) {
        let ev = match id {
            x if x == crate::hotkeys::HK_ID_PLAY_PAUSE => Some(TrayEvent::PlayPause),
            x if x == crate::hotkeys::HK_ID_DESK_LYRICS => Some(TrayEvent::DesktopLyrics),
            x if x == crate::hotkeys::HK_ID_PREV => Some(TrayEvent::Prev),
            x if x == crate::hotkeys::HK_ID_NEXT => Some(TrayEvent::Next),
            x if x == crate::hotkeys::HK_ID_PANEL => Some(TrayEvent::Panel),
            _ => None,
        };
        if let Some(ev) = ev {
            log::info(format!("全局快捷键触发: id={id} -> {ev:?}"));
            emit(ev);
        }
    }

    /// 应用 5 个全局快捷键（`None` 表示该项禁用）：通知托盘线程在其消息循环里注销并重新注册。
    /// 返回 `Some(失败项索引列表)`；`None` 表示托盘窗口未就绪或消息超时（调用方应稍后重试）。
    pub fn apply_global_hotkeys(items: &[Option<(u32, u32)>]) -> Option<Vec<usize>> {
        let hwnd = TRAY_HWND.load(Ordering::SeqCst) as HWND;
        if hwnd.is_null() {
            return None;
        }
        if let Ok(mut m) = PENDING_HK.lock() {
            *m = items.iter().take(5).cloned().collect();
        } else {
            return None;
        }
        let mut result: usize = 0;
        let sent = unsafe {
            SendMessageTimeoutW(
                hwnd,
                WM_HOTKEYS_SYNC,
                0,
                0,
                SMTO_ABORTIFHUNG,
                2000,
                &mut result,
            )
        };
        if sent == 0 {
            log::info("全局快捷键同步注册消息超时");
            return None;
        }
        let mask = result as LRESULT;
        let failed: Vec<usize> = (0..5).filter(|i| mask & (1 << i) != 0).collect();
        Some(failed)
    }

    fn emit(ev: TrayEvent) {
        if let Some(tx) = TRAY_TX.get() {
            if let Err(e) = tx.send(ev) {
                log::error(format!("托盘事件发送失败: {e:?}"));
            }
        }
        if let Some(w) = WAKE_FN.get() {
            w.wake();
        }
    }

    /// 从非托盘线程（如播放引擎收到系统媒体键）投递界面事件并唤醒界面线程。
    pub fn emit_tray_event(ev: TrayEvent) {
        emit(ev);
    }

    unsafe fn show_tray_menu(hwnd: HWND) {
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() {
            return;
        }
        let append = |id: u32, label: &str, flags: u32| {
            let text = wide_z(label);
            unsafe { AppendMenuW(menu, flags, id as usize, text.as_ptr()) };
        };
        append(1, "显示 / 隐藏主窗口", MF_STRING);
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()) };
        append(2, "播放 / 暂停", MF_STRING);
        append(3, "上一曲", MF_STRING);
        append(4, "下一曲", MF_STRING);
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()) };
        append(8, "满屏歌词", MF_STRING);
        append(
            9,
            "桌面歌词",
            MF_STRING
                | if DESK_LYRICS_ON.load(std::sync::atomic::Ordering::Relaxed) {
                    MF_CHECKED
                } else {
                    0
                },
        );
        append(
            10,
            "锁定桌面歌词（点击穿透）",
            MF_STRING
                | if DESK_LYRICS_LOCKED.load(std::sync::atomic::Ordering::Relaxed) {
                    MF_CHECKED
                } else {
                    0
                },
        );
        append(5, "设置", MF_STRING);
        append(7, "检查更新", MF_STRING);
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()) };
        append(
            0,
            &format!("音界 v{}", env!("CARGO_PKG_VERSION")),
            MF_STRING | MF_GRAYED,
        );
        append(6, "退出", MF_STRING);

        unsafe { SetForegroundWindow(hwnd) };
        let mut pos = POINT { x: 0, y: 0 };
        let picked = if unsafe { GetCursorPos(&mut pos) } != 0 {
            unsafe {
                TrackPopupMenu(
                    menu,
                    TPM_RETURNCMD | TPM_RIGHTBUTTON,
                    pos.x,
                    pos.y,
                    0,
                    hwnd,
                    std::ptr::null(),
                )
            }
        } else {
            0
        };
        unsafe { DestroyMenu(menu) };

        match picked {
            1 => emit(TrayEvent::Toggle),
            2 => emit(TrayEvent::PlayPause),
            3 => emit(TrayEvent::Prev),
            4 => emit(TrayEvent::Next),
            5 => emit(TrayEvent::Settings),
            6 => emit(TrayEvent::Quit),
            7 => emit(TrayEvent::CheckUpdate),
            8 => emit(TrayEvent::Fullscreen),
            9 => emit(TrayEvent::DesktopLyrics),
            10 => emit(TrayEvent::DesktopLyricsLock),
            _ => {}
        }
    }

    // 注意：这里严禁使用 EnumWindows + GetWindowTextW / GetWindowTextLengthW 查找主窗口。
    // 后两者对非本线程窗口会同步 SendMessage(WM_GETTEXT*)，一旦同进程其它窗口线程
    // （如桌面歌词窗口）短暂未泵消息，主 UI 线程就会永久阻塞在 App::ui 内，
    // 导致 winit event_handler 不归还、全局热键/托盘/唤醒事件全部滞留不派发。
    // 主窗口句柄由 ui.window_handle() 直接传入。

    /// 无边框窗口的边缘缩放命中区（子类 id）。
    const HITTEST_SUBCLASS_ID: usize = 0x444D_4854;

    /// 手动缩放拖拽的状态（仅界面线程使用；加锁只为满足 `static` 要求）。
    struct EdgeDrag {
        hwnd: isize,
        hit: u32,
        start_x: i32,
        start_y: i32,
        rect: RECT,
        min_w: i32,
        min_h: i32,
    }

    static EDGE_DRAG: std::sync::Mutex<Option<EdgeDrag>> = std::sync::Mutex::new(None);

    /// 无边框窗口的边缘缩放命中与拖拽子类。
    ///
    /// Win10 去掉 `WS_THICKFRAME` 后系统不再提供缩放热区，也不再响应
    /// `WM_NCLBUTTONDOWN → HTLEFT…` 的原生缩放循环（DefWindowProc 需要该样式位），
    /// 所以这里：
    /// 1. `WM_NCHITTEST`：在客户区外沿（边厚 6、角落沿边 14 逻辑像素）返回缩放命中码；
    ///    光标由 `WM_SETCURSOR` 按命中码直接设系统缩放光标（winit 只认 HTCLIENT）。
    /// 2. `WM_NCLBUTTONDOWN`：命中缩放码时自己进入拖拽，记录起点与初始窗口矩形；
    /// 3. `WM_MOUSEMOVE`：按光标位移用 `SetWindowPos` 改窗口矩形，并夹住最小尺寸；
    /// 4. `WM_LBUTTONUP` / `WM_CAPTURECHANGED`：结束拖拽并释放捕获。
    /// 结束时补发 `WM_EXITSIZEMOVE`，让 winit 清掉 `dragging` 标记（顶边走的是 winit 的拖拽入口）。
    unsafe extern "system" fn resize_hittest_subclass(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if msg == WM_NCLBUTTONDOWN {
            let hit = wparam as u32;
            let resizable = matches!(
                hit,
                HTLEFT | HTRIGHT | HTTOP | HTBOTTOM | HTTOPLEFT | HTTOPRIGHT | HTBOTTOMLEFT
                    | HTBOTTOMRIGHT
            );
            // 有 WS_THICKFRAME（Win11）时交给系统原生缩放循环：它自带 WM_ENTERSIZEMOVE、
            // 逐次同步重绘与 DWM 帧同步，拖动时不会露出未重绘的横条；只有 Win10 去掉
            // WS_THICKFRAME 后的纯无边框窗口才走下面的手动缩放。
            let native_frame =
                unsafe { (GetWindowLongW(hwnd, GWL_STYLE) as u32) & WS_THICKFRAME != 0 };
            if resizable
                && !native_frame
                && unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 }
            {
                let mut pt = POINT { x: 0, y: 0 };
                let mut wr: RECT = unsafe { std::mem::zeroed() };
                if unsafe { GetCursorPos(&mut pt) != 0 && GetWindowRect(hwnd, &mut wr) != 0 } {
                    let mut mmi: MINMAXINFO = unsafe { std::mem::zeroed() };
                    unsafe {
                        SendMessageW(hwnd, WM_GETMINMAXINFO, 0, &mut mmi as *mut _ as LPARAM);
                    }
                    *EDGE_DRAG.lock().unwrap_or_else(|e| e.into_inner()) = Some(EdgeDrag {
                        hwnd: hwnd as isize,
                        hit,
                        start_x: pt.x,
                        start_y: pt.y,
                        rect: wr,
                        min_w: mmi.ptMinTrackSize.x.max(160),
                        min_h: mmi.ptMinTrackSize.y.max(120),
                    });
                    unsafe { SetCapture(hwnd) };
                    return 0;
                }
            }
        }
        if msg == WM_MOUSEMOVE {
            let target = {
                let guard = EDGE_DRAG.lock().unwrap_or_else(|e| e.into_inner());
                match guard.as_ref() {
                    Some(d) if d.hwnd == hwnd as isize => {
                        let mut pt = POINT { x: 0, y: 0 };
                        if unsafe { GetCursorPos(&mut pt) != 0 } {
                            let dx = pt.x - d.start_x;
                            let dy = pt.y - d.start_y;
                            let (mut l, mut t, mut r, mut b) =
                                (d.rect.left, d.rect.top, d.rect.right, d.rect.bottom);
                            if matches!(d.hit, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT) {
                                l += dx;
                            }
                            if matches!(d.hit, HTRIGHT | HTTOPRIGHT | HTBOTTOMRIGHT) {
                                r += dx;
                            }
                            if matches!(d.hit, HTTOP | HTTOPLEFT | HTTOPRIGHT) {
                                t += dy;
                            }
                            if matches!(d.hit, HTBOTTOM | HTBOTTOMLEFT | HTBOTTOMRIGHT) {
                                b += dy;
                            }
                            if r - l < d.min_w {
                                if matches!(d.hit, HTLEFT | HTTOPLEFT | HTBOTTOMLEFT) {
                                    l = r - d.min_w;
                                } else {
                                    r = l + d.min_w;
                                }
                            }
                            if b - t < d.min_h {
                                if matches!(d.hit, HTTOP | HTTOPLEFT | HTTOPRIGHT) {
                                    t = b - d.min_h;
                                } else {
                                    b = t + d.min_h;
                                }
                            }
                            Some((l, t, r - l, b - t))
                        } else {
                            None
                        }
                    }
                    _ => None,
                }
            };
            if let Some((l, t, w, h)) = target {
                unsafe {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        l,
                        t,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                return 0;
            }
        }
        if msg == WM_LBUTTONUP || msg == WM_CAPTURECHANGED {
            let active = {
                let mut guard = EDGE_DRAG.lock().unwrap_or_else(|e| e.into_inner());
                if guard.as_ref().is_some_and(|d| d.hwnd == hwnd as isize) {
                    *guard = None;
                    true
                } else {
                    false
                }
            };
            if active {
                unsafe {
                    if msg == WM_LBUTTONUP {
                        ReleaseCapture();
                    }
                    // 让 winit 退出它记录的拖拽状态（顶边经 drag_resize_window 进入）。
                    PostMessageW(hwnd, WM_EXITSIZEMOVE, 0, 0);
                }
                return 0;
            }
        }
        if msg == WM_SETCURSOR {
            // 无边框窗口的缩放命中码落在客户区里，Windows 不会自动给这些区域设缩放光标；
            // 而 winit 的 WM_SETCURSOR 只认 HTCLIENT，非 HTCLIENT 交给 DefWindowProc（结果是箭头）。
            // 这里按命中码直接设系统缩放光标并吞掉消息，光标才会随边缘/角落切换。
            let hit = (lparam as u32) & 0xFFFF;
            let cursor = if hit == HTLEFT || hit == HTRIGHT {
                Some(IDC_SIZEWE)
            } else if hit == HTTOP || hit == HTBOTTOM {
                Some(IDC_SIZENS)
            } else if hit == HTTOPLEFT || hit == HTBOTTOMRIGHT {
                Some(IDC_SIZENWSE)
            } else if hit == HTTOPRIGHT || hit == HTBOTTOMLEFT {
                Some(IDC_SIZENESW)
            } else {
                None
            };
            if let Some(id) = cursor {
                unsafe {
                    let hcur = LoadCursorW(std::ptr::null_mut(), id);
                    if !hcur.is_null() {
                        SetCursor(hcur);
                    }
                }
                return 1;
            }
        }
        if msg == WM_GETMINMAXINFO {
            // 真正最大化时用显示器工作区（扣掉任务栏）而不是整块屏幕：
            // 无边框窗口没有 WS_THICKFRAME，DefWindowProc 默认把最大化尺寸给成全屏，
            // 会把任务栏整个盖住。Win11 分支保留 WS_THICKFRAME，交给系统默认行为。
            let result = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            let style = unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32;
            if style & (WS_CAPTION | WS_THICKFRAME) == 0 {
                unsafe {
                    let mmi = &mut *(lparam as *mut MINMAXINFO);
                    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    if !mon.is_null() {
                        let mut info: MONITORINFO = std::mem::zeroed();
                        info.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
                        if GetMonitorInfoW(mon, &mut info) != 0 {
                            let (work, screen) = (info.rcWork, info.rcMonitor);
                            let (w, h) = (work.right - work.left, work.bottom - work.top);
                            if w > 0 && h > 0 {
                                mmi.ptMaxPosition.x = work.left - screen.left;
                                mmi.ptMaxPosition.y = work.top - screen.top;
                                mmi.ptMaxSize.x = w;
                                mmi.ptMaxSize.y = h;
                            }
                        }
                    }
                }
            }
            return result;
        }
        if msg == WM_NCHITTEST {
            let hit = unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) };
            if hit == HTCLIENT as LRESULT
                && unsafe { IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 }
            {
                let mut pt = POINT {
                    x: (lparam & 0xFFFF) as u16 as i16 as i32,
                    y: ((lparam >> 16) & 0xFFFF) as u16 as i16 as i32,
                };
                unsafe { ScreenToClient(hwnd, &mut pt) };
                let mut cr: RECT = unsafe { std::mem::zeroed() };
                if unsafe { GetClientRect(hwnd, &mut cr) } != 0 {
                    let (w, h) = (cr.right - cr.left, cr.bottom - cr.top);
                    let dpi = unsafe {
                        use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
                        GetDpiForWindow(hwnd)
                    }
                    .max(96) as f32;
                    let scale = dpi / 96.0;
                    // 与 cpui 自己的边缘判定保持一致：边厚 6 逻辑像素，角落沿边延伸 14 逻辑像素。
                    let edge = (6.0 * scale).round().max(2.0) as i32;
                    let corner = (14.0 * scale).round().max(4.0) as i32;
                    let inside = pt.x >= 0 && pt.x < w && pt.y >= 0 && pt.y < h;
                    if inside && w > edge * 2 + 4 && h > edge * 2 + 4 {
                        let left = pt.x < edge;
                        let right = pt.x >= w - edge;
                        let top = pt.y < edge;
                        let bottom = pt.y >= h - edge;
                        if left || right || top || bottom {
                            let near_l = pt.x < corner;
                            let near_r = pt.x >= w - corner;
                            let near_t = pt.y < corner;
                            let near_b = pt.y >= h - corner;
                            if (top && near_l) || (left && near_t) {
                                return HTTOPLEFT as LRESULT;
                            }
                            if (top && near_r) || (right && near_t) {
                                return HTTOPRIGHT as LRESULT;
                            }
                            if (bottom && near_l) || (left && near_b) {
                                return HTBOTTOMLEFT as LRESULT;
                            }
                            if (bottom && near_r) || (right && near_b) {
                                return HTBOTTOMRIGHT as LRESULT;
                            }
                            if left {
                                return HTLEFT as LRESULT;
                            }
                            if right {
                                return HTRIGHT as LRESULT;
                            }
                            if top {
                                return HTTOP as LRESULT;
                            }
                            return HTBOTTOM as LRESULT;
                        }
                    }
                }
            }
            return hit;
        }
        if msg == WM_NCDESTROY {
            unsafe {
                RemoveWindowSubclass(hwnd, Some(resize_hittest_subclass), HITTEST_SUBCLASS_ID);
            }
        }
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// 给主窗口挂一次缩放命中子类（按 hwnd 记录，重复调用零开销）。
    fn ensure_hittest_subclass(hwnd_raw: isize, hwnd: HWND) {
        static INSTALLED: AtomicIsize = AtomicIsize::new(0);
        if INSTALLED.load(Ordering::Relaxed) == hwnd_raw {
            return;
        }
        unsafe {
            SetWindowSubclass(hwnd, Some(resize_hittest_subclass), HITTEST_SUBCLASS_ID, 0);
        }
        INSTALLED.store(hwnd_raw, Ordering::Relaxed);
    }

    /// Win11（build 22000+）DWM 是否可用：圆角偏好设置成功即视为可用，并把边框色设为无。
    /// 只探测一次；Win10 上 `DwmSetWindowAttribute` 对这两个属性返回 `E_INVALIDARG`。
    fn win11_dwm(hwnd: HWND) -> bool {
        static TRIED: AtomicBool = AtomicBool::new(false);
        static OK: AtomicBool = AtomicBool::new(false);
        if !TRIED.load(Ordering::Relaxed) {
            unsafe {
                if IsWindow(hwnd) == 0 {
                    return false;
                }
                use windows_sys::Win32::Graphics::Dwm::{
                    DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
                    DWMWCP_ROUND, DwmSetWindowAttribute,
                };
                let pref: u32 = DWMWCP_ROUND as u32;
                let hr = DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    &pref as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                );
                if hr >= 0 {
                    // 圆角生效后 DWM 会沿外沿画 1px 边框，显式关掉只留圆角与阴影。
                    let none: u32 = DWMWA_COLOR_NONE;
                    let _ = DwmSetWindowAttribute(
                        hwnd,
                        DWMWA_BORDER_COLOR as u32,
                        &none as *const u32 as *const core::ffi::c_void,
                        std::mem::size_of::<u32>() as u32,
                    );
                }
                OK.store(hr >= 0, Ordering::Relaxed);
                TRIED.store(true, Ordering::Relaxed);
            }
        }
        OK.load(Ordering::Relaxed)
    }

    /// 无边框主窗口守卫。
    ///
    /// - Win11：只清 `WS_CAPTION`、保留 `WS_THICKFRAME`，圆角与去边线交给 DWM（`win11_dwm`）；
    /// - Win10：DWM 不支持去边线，带 `WS_THICKFRAME` 的窗口外沿必被 DWM 描一条深色线，
    ///   所以连 `WS_THICKFRAME` 一起去掉，做成纯无边框窗口，外轮廓为直角；
    ///   缩放热区由 `resize_hittest_subclass` 在客户区内沿补回。
    ///
    /// winit 在样式重算（最大化还原、全屏切换等）时会把 `WS_CAPTION` / `WS_THICKFRAME`
    /// 写回来，所以每帧检查、变化即改；`SWP_FRAMECHANGED` 只在确实改动时发一次。
    /// Win10 首次去掉 `WS_THICKFRAME` 时，窗口外侧还留着 cpui 启动时加上的 sizing frame，
    /// 这里把窗口矩形收回到客户区，保持内容尺寸不变，避免每次启动窗口越变越大。
    pub fn ensure_borderless_frame(hwnd_raw: isize, covered: bool) -> bool {
        /// Win10 分支是否已去掉过一次边框；之后的样式回写（最大化/还原等）不再收缩窗口。
        static LEGACY_LATCHED: AtomicIsize = AtomicIsize::new(0);
        if hwnd_raw == 0 {
            return false;
        }
        let hwnd = hwnd_raw as HWND;
        ensure_hittest_subclass(hwnd_raw, hwnd);
        unsafe {
            if IsWindow(hwnd) == 0 {
                return false;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let legacy = !win11_dwm(hwnd);
            let first_legacy = legacy && LEGACY_LATCHED.load(Ordering::Relaxed) != hwnd_raw;
            if legacy {
                LEGACY_LATCHED.store(hwnd_raw, Ordering::Relaxed);
            }
            let want_style = if legacy {
                style & !(WS_CAPTION | WS_THICKFRAME)
            } else {
                (style | WS_THICKFRAME) & !WS_CAPTION
            };
            if want_style == style {
                return false;
            }
            // 首次切到无边框：记下当前客户区在屏幕上的位置与大小，改完样式后把窗口收回去。
            let preserve = if first_legacy && !covered && IsZoomed(hwnd) == 0 && IsIconic(hwnd) == 0 {
                let mut cr: RECT = std::mem::zeroed();
                let mut origin = POINT { x: 0, y: 0 };
                if GetClientRect(hwnd, &mut cr) != 0 && ClientToScreen(hwnd, &mut origin) != 0 {
                    Some((origin.x, origin.y, cr.right - cr.left, cr.bottom - cr.top))
                } else {
                    None
                }
            } else {
                None
            };
            SetWindowLongW(hwnd, GWL_STYLE, want_style as i32);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                0,
                0,
                0,
                0,
                SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Some((x, y, w, h)) = preserve {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    x,
                    y,
                    w,
                    h,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            true
        }
    }

    /// 窗口外框处理：
    /// - Win11：DWM 原生圆角 + 无边框色（属性已在 `win11_dwm` 里设好）；
    /// - Win10：不用窗口区域，保持方角矩形；这里只需确保清掉可能残留的区域。
    pub fn apply_window_rounding(hwnd_raw: isize, _covered: bool) -> bool {
        static CLEARED: AtomicIsize = AtomicIsize::new(0);
        if hwnd_raw == 0 {
            return false;
        }
        let hwnd = hwnd_raw as HWND;
        if win11_dwm(hwnd) {
            return true;
        }
        if CLEARED.load(Ordering::Relaxed) == hwnd_raw {
            return true;
        }
        unsafe {
            if IsWindow(hwnd) == 0 {
                return false;
            }
            use windows_sys::Win32::Graphics::Gdi::SetWindowRgn;
            SetWindowRgn(hwnd, std::ptr::null_mut(), 1);
        }
        CLEARED.store(hwnd_raw, Ordering::Relaxed);
        true
    }

    /// 维护桌面歌词窗口的系统层属性（传入精确 HWND，直接校验，开销极小）：
    /// 1. 加 `WS_EX_TOOLWINDOW`、去 `WS_EX_APPWINDOW`、加 `WS_EX_NOACTIVATE`：不进 Alt+Tab、
    ///    不进任务栏、点击不抢焦点；
    /// 2. 保持 `HWND_TOPMOST` 置顶，避免被其他窗口盖住。
    ///
    /// 注意：winit 的 `set_cursor_hittest` 走缓存的 `WindowFlags` 全量重写 `GWL_EXSTYLE`
    /// （无 owner 时恒带 `ON_TASKBAR` → 补回 `WS_EX_APPWINDOW` 并丢掉我们加的 `TOOLWINDOW`），
    /// 且发生在 cpui 帧构建末尾。因此样式检查**不做时间节流**，每次调用发现不对立即修复；
    /// 置顶断言按 1s 节流。
    /// 不改动 `WS_EX_LAYERED` 与 `WS_EX_TRANSPARENT`（交给 cpui 的透明呈现与 click_through 管理）。
    pub fn maintain_desk_window(hwnd_raw: isize) {
        // 全屏检测用它定位桌面歌词所在显示器，并排除歌词窗口自身的 HWND。
        DESK_FS_HWND.store(hwnd_raw, Ordering::Relaxed);
        if hwnd_raw == 0 {
            return;
        }
        static LAST_TOP: std::sync::OnceLock<std::sync::Mutex<Instant>> =
            std::sync::OnceLock::new();
        let hwnd = hwnd_raw as HWND;
        unsafe {
            if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 {
                return;
            }
            let locked = DESK_LYRICS_LOCKED.load(std::sync::atomic::Ordering::Relaxed);
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let mut want_ex = (ex | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) & !WS_EX_APPWINDOW;
            if locked {
                want_ex |= WS_EX_TRANSPARENT;
            } else {
                want_ex &= !WS_EX_TRANSPARENT;
            }
            if want_ex != ex {
                let mut r0: RECT = std::mem::zeroed();
                let _ = GetWindowRect(hwnd, &mut r0);
                SetWindowLongW(hwnd, GWL_EXSTYLE, want_ex as i32);
                // 仅工具窗口/不激活等框架位变化时才重算非客户区；
                // WS_EX_TRANSPARENT 只是命中测试位，随点击穿透切换时绝不能 SWP_FRAMECHANGED，
                // 否则无边框窗口重算后会整体偏移（锁定就“飘”）。
                if ((want_ex ^ ex) & !WS_EX_TRANSPARENT) != 0 {
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_FRAMECHANGED
                            | SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOACTIVATE,
                    );
                }
                let mut r1: RECT = std::mem::zeroed();
                let _ = GetWindowRect(hwnd, &mut r1);
                crate::log::info(format!(
                    "桌面歌词 EXSTYLE {:#x}->{:#x} 物理窗口位置 ({},{})->({},{}) 尺寸 {}x{}->{}x{}",
                    ex,
                    want_ex,
                    r0.left,
                    r0.top,
                    r1.left,
                    r1.top,
                    r0.right - r0.left,
                    r0.bottom - r0.top,
                    r1.right - r1.left,
                    r1.bottom - r1.top
                ));
            }

            let now = Instant::now();
            let last = LAST_TOP.get_or_init(|| std::sync::Mutex::new(now - Duration::from_secs(10)));
            let mut guard = last.lock().unwrap_or_else(|e| e.into_inner());
            if now.duration_since(*guard) >= Duration::from_millis(1000) {
                *guard = now;
                // 重新断言置顶（不移动、不改大小、不激活、不重算非客户区）。
                SetWindowPos(
                    hwnd,
                    HWND_TOPMOST,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    /// 直接改桌面歌词窗口扩展样式的 `WS_EX_TRANSPARENT`（鼠标穿透）。
    /// 不走 cpui/winit 的 `set_click_through`：后者会按缓存标志重写整份 GWL_STYLE/GWL_EXSTYLE
    /// 并 `SetWindowPos(SWP_FRAMECHANGED)`，无边框窗口重算非客户区后位置会漂移。
    pub fn set_desk_click_through(hwnd_raw: isize, on: bool) {
        if hwnd_raw == 0 {
            return;
        }
        unsafe {
            let hwnd = hwnd_raw as HWND;
            if IsWindow(hwnd) == 0 {
                return;
            }
            let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
            let want = if on {
                ex | WS_EX_TRANSPARENT
            } else {
                ex & !WS_EX_TRANSPARENT
            };
            if want != ex {
                SetWindowLongW(hwnd, GWL_EXSTYLE, want as i32);
            }
        }
    }

    static FOLDER_RESULT: std::sync::Mutex<Option<super::FolderPickResult>> =
        std::sync::Mutex::new(None);
    static FOLDER_PICK_BUSY: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// 对话框线程上的隐藏 owner 窗口：主窗口在对话框期间被禁用，对话框宿主避开主窗口线程，
    /// 防止跨线程 owner 把两者输入队列挂在一起让事件循环空转（与 cpui 的文件对话框同一做法）。
    struct DialogOwner {
        main: HWND,
        owner: HWND,
    }

    impl DialogOwner {
        fn new(main: HWND) -> Option<Self> {
            if main.is_null() || unsafe { IsWindow(main) } == 0 {
                return None;
            }
            let mut rect: RECT = unsafe { std::mem::zeroed() };
            let class = wide_z("STATIC");
            let owner = unsafe {
                GetWindowRect(main, &mut rect);
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class.as_ptr(),
                    std::ptr::null(),
                    WS_POPUP,
                    rect.left,
                    rect.top,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            if owner.is_null() {
                return None;
            }
            unsafe { EnableWindow(main, 0) };
            Some(DialogOwner { main, owner })
        }
    }

    impl Drop for DialogOwner {
        fn drop(&mut self) {
            unsafe {
                EnableWindow(self.main, 1);
                SetForegroundWindow(self.main);
                DestroyWindow(self.owner);
            }
        }
    }

    unsafe fn shell_item_path(item: &windows::Win32::UI::Shell::IShellItem) -> Option<String> {
        use windows::Win32::UI::Shell::SIGDN_FILESYSPATH;
        let pw = unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }.ok()?;
        let text = String::from_utf16_lossy(unsafe { pw.as_wide() });
        unsafe { CoTaskMemFree(pw.0.cast()) };
        (!text.is_empty()).then_some(text)
    }

    /// 弹出系统新式文件夹选择对话框（`IFileOpenDialog` + `FOS_PICKFOLDERS`，即资源管理器样式：
    /// 地址栏面包屑、搜索框、列表视图与底部「文件夹:」输入框），而不是 cpui 使用的旧式
    /// `SHBrowseForFolderW` 目录树对话框。
    unsafe fn show_folder_dialog(
        owner: HWND,
        title: &str,
        initial_dir: &str,
    ) -> super::FolderPickResult {
        use windows::Win32::Foundation::{ERROR_CANCELLED, HWND as WHWND};
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
        use windows::Win32::UI::Shell::{
            FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, FileOpenDialog,
            IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
            SetCurrentProcessExplicitAppUserModelID,
        };
        use windows::core::{HRESULT, PCWSTR};

        let mut out = super::FolderPickResult::default();
        // 设置 AppUserModelID，使 Windows 为本程序单独记住对话框的「最近访问」位置。
        let app_id = wide_z("DMusic");
        let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(PCWSTR(app_id.as_ptr())) };
        let com = unsafe { CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32) } >= 0;
        let panel: windows::core::Result<IFileOpenDialog> = unsafe {
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)
        };
        match panel {
            Ok(panel) => {
                let title_w = wide_z(title);
                let initial = initial_dir.trim();
                let init_w = wide_z(initial);
                let flow = (|| -> windows::core::Result<()> {
                    unsafe {
                        panel.SetOptions(
                            FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST,
                        )?;
                        let _ = panel.SetTitle(PCWSTR(title_w.as_ptr()));
                        if !initial.is_empty()
                            && let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                                PCWSTR(init_w.as_ptr()),
                                None,
                            )
                        {
                            let _ = panel.SetFolder(&item);
                        }
                        panel.Show(Some(WHWND(owner)))?;
                    }
                    Ok(())
                })();
                match flow {
                    Ok(()) => {
                        if let Ok(item) = unsafe { panel.GetResult() } {
                            out.picked = unsafe { shell_item_path(&item) };
                        }
                    }
                    Err(e) => {
                        if e.code() != HRESULT::from_win32(ERROR_CANCELLED.0) {
                            log::error(format!("文件夹选择对话框失败: {e}"));
                        }
                    }
                }
                // 记住上次位置：确认选择后记所选文件夹的父目录（下次打开直接看到同级目录），
                // 取消则不改动先前记住的位置（Show 返回取消后 GetFolder 只会还原成初始目录，拿不到用户浏览到的位置）。
                if let Some(picked) = &out.picked {
                    let p = std::path::Path::new(picked);
                    out.last_dir = p
                        .parent()
                        .filter(|par| !par.as_os_str().is_empty())
                        .map(|par| par.to_string_lossy().into_owned())
                        .or_else(|| Some(picked.clone()));
                }
            }
            Err(e) => log::error(format!("创建文件夹选择对话框失败: {e}")),
        }
        if com {
            unsafe { CoUninitialize() };
        }
        out
    }

    /// 打开系统文件夹选择对话框（异步线程执行，结果由 [`take_folder_pick_result`] 取回）。
    pub fn pick_folder_dialog(
        owner_raw: isize,
        title: &str,
        initial_dir: &str,
        target: super::FolderPickTarget,
    ) {
        if FOLDER_PICK_BUSY.swap(true, Ordering::SeqCst) {
            return;
        }
        let title = title.to_string();
        let initial_dir = initial_dir.to_string();
        std::thread::spawn(move || {
            let owner = DialogOwner::new(owner_raw as HWND);
            let owner_hwnd = owner.as_ref().map_or(std::ptr::null_mut(), |o| o.owner);
            let mut result = unsafe { show_folder_dialog(owner_hwnd, &title, &initial_dir) };
            result.target = target;
            drop(owner);
            if let Ok(mut slot) = FOLDER_RESULT.lock() {
                *slot = Some(result);
            }
            FOLDER_PICK_BUSY.store(false, Ordering::SeqCst);
            if let Some(w) = WAKE_FN.get() {
                w.wake();
            }
        });
    }

    static DESK_PLACE_START: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    static DESK_PLACE_USER: AtomicBool = AtomicBool::new(false);

    /// 桌面歌词重新打开前重置位置纠偏状态。
    pub fn reset_desk_placement() {
        if let Ok(mut g) = DESK_PLACE_START.lock() {
            *g = Some(Instant::now());
        }
        DESK_PLACE_USER.store(false, Ordering::Relaxed);
    }

    /// 用户手动拖动开始时取消本次打开后的自动位置纠偏，避免和拖拽抢窗口。
    pub fn cancel_desk_placement() {
        DESK_PLACE_USER.store(true, Ordering::Relaxed);
    }

    /// 系统首次显示窗口时会把「压到任务栏区域」的窗口夹回工作区（配置存的是 1114，
    /// 首帧显示位置却变成 1074）；窗口关闭重开（全屏自动隐藏恢复等）时这个夹取有时发生在
    /// 首帧之后，之前「首次匹配即停止」会提前收工，窗口被夹走后再也拉不回，随后位置上报又把
    /// 1074 写回配置。现在：
    /// - 解锁状态：打开后 3 秒纠偏窗口期内持续核对，发现被夹/偏移就按配置逻辑坐标 × 缩放用
    ///   原生 `SetWindowPos` 摆回（用户一旦拖动立即取消纠偏）；
    /// - 锁定状态：始终强制对齐配置坐标（锁定即位置固定，用户无法拖动，窗口不应被任何系统
    ///   行为挪走）。
    pub fn ensure_desk_placed(hwnd_raw: isize, logical_x: i32, logical_y: i32, scale: f32) {
        const PLACE_WINDOW_MS: u64 = 3000;
        if hwnd_raw == 0 || logical_x < 0 || logical_y < 0 {
            return;
        }
        let locked = DESK_LYRICS_LOCKED.load(Ordering::Relaxed);
        if !locked {
            if DESK_PLACE_USER.load(Ordering::Relaxed) {
                return;
            }
            let within = DESK_PLACE_START
                .lock()
                .ok()
                .and_then(|g| *g)
                .is_some_and(|t| t.elapsed() <= Duration::from_millis(PLACE_WINDOW_MS));
            if !within {
                return;
            }
        }
        let scale = if scale.is_finite() && scale > 0.1 {
            scale
        } else {
            1.0
        };
        let px = (logical_x as f32 * scale).round() as i32;
        let py = (logical_y as f32 * scale).round() as i32;
        unsafe {
            let hwnd = hwnd_raw as HWND;
            if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 {
                return;
            }
            let mut r: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut r) == 0 {
                return;
            }
            if (r.left - px).abs() <= 1 && (r.top - py).abs() <= 1 {
                return;
            }
            crate::log::info(format!(
                "桌面歌词位置纠偏: 物理 ({},{}) -> ({},{})（配置逻辑 ({},{}) × {:.2}{}）",
                r.left,
                r.top,
                px,
                py,
                logical_x,
                logical_y,
                scale,
                if locked { "，锁定" } else { "" }
            ));
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                px,
                py,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// 在资源管理器里打开文件所在目录并选中该文件（`explorer /select,"<路径>"`）。    /// 必须用 `raw_arg` 自己拼引号：`Command::arg` 遇到含空格路径会把整个 `/select,...` 当成一个参数再包一层引号，
    /// explorer 解析失败就退回打开默认的「文档」目录。
    pub fn reveal_in_explorer(path: &str) {
        use std::os::windows::process::CommandExt;
        let p = path.replace('/', "\\");
        let _ = std::process::Command::new("explorer.exe")
            .raw_arg(format!("/select,\"{p}\""))
            .spawn();
    }

    /// 取走界面线程尚未处理的文件夹选择结果。
    pub fn take_folder_pick_result() -> Option<super::FolderPickResult> {
        FOLDER_RESULT.lock().ok().and_then(|mut g| g.take())
    }
}

#[cfg(not(windows))]
mod imp {
    use super::TrayEvent;
    use std::sync::mpsc::Sender;

    pub fn claim_single_instance() -> bool {
        true
    }

    pub struct TrayHandle;

    pub fn init_tray_and_wake(_tx: Sender<TrayEvent>, _waker: cpui::Waker) -> TrayHandle {
        TrayHandle
    }

    pub fn set_desktop_lyrics_on(_on: bool) {}

    pub fn desk_fullscreen_hidden() -> bool {
        false
    }

    pub fn set_desktop_lyrics_locked(_locked: bool) {}

    pub fn ensure_borderless_frame(_hwnd_raw: isize, _covered: bool) -> bool {
        false
    }

    pub fn apply_window_rounding(_hwnd_raw: isize, _covered: bool) -> bool {
        false
    }

    pub fn maintain_desk_window(_hwnd: isize) {}

    pub fn set_desk_click_through(_hwnd: isize, _on: bool) {}

    pub fn reset_desk_placement() {}

    pub fn cancel_desk_placement() {}

    pub fn ensure_desk_placed(_hwnd_raw: isize, _logical_x: i32, _logical_y: i32, _scale: f32) {}

    pub fn apply_global_hotkeys(_items: &[Option<(u32, u32)>]) -> Option<Vec<usize>> {
        Some(Vec::new())
    }

    pub fn emit_tray_event(_ev: super::TrayEvent) {}

    pub fn pick_folder_dialog(
        _owner_raw: isize,
        _title: &str,
        _initial_dir: &str,
        _target: super::FolderPickTarget,
    ) {
    }

    pub fn reveal_in_explorer(_path: &str) {}

    pub fn take_folder_pick_result() -> Option<super::FolderPickResult> {
        None
    }
}

pub use imp::{
    TrayHandle, apply_global_hotkeys, apply_window_rounding, cancel_desk_placement,
    claim_single_instance, desk_fullscreen_hidden, emit_tray_event, ensure_borderless_frame,
    ensure_desk_placed, init_tray_and_wake, maintain_desk_window, pick_folder_dialog,
    reset_desk_placement, reveal_in_explorer, set_desk_click_through, set_desktop_lyrics_locked,
    set_desktop_lyrics_on, take_folder_pick_result,
};
