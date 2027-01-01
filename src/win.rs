//! Windows 原生集成：单实例、托盘图标与菜单、DWM 圆角。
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
    Quit,
}

#[cfg(windows)]
mod imp {
    use super::TrayEvent;
    use std::sync::OnceLock;
    use std::sync::mpsc::Sender;

    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, POINT,
        WPARAM,
    };
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{
        CreateEventW, CreateMutexW, EVENT_MODIFY_STATE, GetCurrentProcessId, OpenEventW, SetEvent,
        WaitForSingleObject,
    };
    use windows_sys::Win32::UI::Shell::{
        NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
        DispatchMessageW, EnumWindows, GetCursorPos, GetMessageW, GetWindowThreadProcessId,
        GetWindowTextLengthW, GetWindowTextW, IMAGE_ICON, LoadImageW, MF_GRAYED, MF_SEPARATOR,
        MF_STRING, PostMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_LBUTTONUP, WM_QUIT,
        WM_RBUTTONUP, WM_USER, WNDCLASSW,
    };

    const MUTEX_NAME: &str = "Local\\DMusic.CPUI.SingleInstance\0";
    const WAKE_EVENT: &str = "Local\\DMusic.CPUI.Wake\0";
    const WM_TRAY: u32 = WM_USER + 201;
    const TRAY_UID: u32 = 1;

    static TRAY_TX: OnceLock<Sender<TrayEvent>> = OnceLock::new();
    static WAKE_FN: OnceLock<cpui::Waker> = OnceLock::new();
    static TASKBAR_CREATED_MSG: OnceLock<u32> = OnceLock::new();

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

            let tc_name = wide_z("TaskbarCreated");
            let _ = TASKBAR_CREATED_MSG.set(RegisterWindowMessageW(tc_name.as_ptr()));
            let nid = add_tray_icon(hwnd, hinst);
            let _ = hwnd_tx.send(hwnd as usize);

            let mut msg = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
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
        let tip: Vec<u16> = format!("DMusic v{} · 音乐播放器", env!("CARGO_PKG_VERSION"))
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
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn emit(ev: TrayEvent) {
        if let Some(tx) = TRAY_TX.get() {
            let _ = tx.send(ev);
        }
        if let Some(w) = WAKE_FN.get() {
            w.wake();
        }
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
        append(5, "设置", MF_STRING);
        append(7, "检查更新", MF_STRING);
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null()) };
        append(
            0,
            &format!("DMusic v{}", env!("CARGO_PKG_VERSION")),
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
            _ => {}
        }
    }

    fn find_main_window() -> Option<HWND> {
        struct FindCtx {
            pid: u32,
            hwnd: HWND,
        }

        unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
            let ctx = unsafe { &mut *(lparam as *mut FindCtx) };
            let mut pid: u32 = 0;
            unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
            if pid != ctx.pid {
                return 1;
            }
            let len = unsafe { GetWindowTextLengthW(hwnd) };
            if len <= 0 {
                return 1;
            }
            let mut buf = vec![0u16; (len as usize) + 1];
            let copied = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
            if copied <= 0 {
                return 1;
            }
            let title = String::from_utf16_lossy(&buf[..copied as usize]);
            if title == "DMusic" {
                ctx.hwnd = hwnd;
                return 0;
            }
            1
        }

        let mut ctx = FindCtx {
            pid: unsafe { GetCurrentProcessId() },
            hwnd: std::ptr::null_mut(),
        };
        unsafe {
            EnumWindows(Some(enum_proc), &mut ctx as *mut FindCtx as LPARAM);
        }
        if ctx.hwnd.is_null() {
            None
        } else {
            Some(ctx.hwnd)
        }
    }

    /// 给无边框主窗口套用 Windows 11 原生圆角（Win10 上自动忽略）。
    pub fn apply_main_window_corners() {
        if let Some(hwnd) = find_main_window() {
            let pref: u32 = DWMWCP_ROUND as u32;
            let _ = unsafe {
                DwmSetWindowAttribute(
                    hwnd,
                    DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                    &pref as *const u32 as *const core::ffi::c_void,
                    std::mem::size_of::<u32>() as u32,
                )
            };
        }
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

    pub fn apply_main_window_corners() {}
}

pub use imp::{TrayHandle, apply_main_window_corners, claim_single_instance, init_tray_and_wake};
