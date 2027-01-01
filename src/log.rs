//! 轻量日志：写入 `data/logs/dmusic.log`（超过 2MB 时轮转为 `dmusic.log.1`）。

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

static LOGGER: OnceLock<Mutex<File>> = OnceLock::new();
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;

pub fn log_file() -> PathBuf {
    crate::config::log_dir().join("dmusic.log")
}

/// 初始化日志文件（重复调用安全）。
pub fn init() {
    if LOGGER.get().is_some() {
        return;
    }
    let dir = crate::config::log_dir();
    let _ = fs::create_dir_all(&dir);
    let path = log_file();
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() > MAX_LOG_BYTES
    {
        let _ = fs::rename(&path, dir.join("dmusic.log.1"));
    }
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = LOGGER.set(Mutex::new(file));
    }
    info(format!(
        "==== DMusic v{} 启动（pid {}） ====",
        env!("CARGO_PKG_VERSION"),
        std::process::id()
    ));
}

pub fn info(msg: impl AsRef<str>) {
    write("INFO", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    write("WARN", msg.as_ref());
}

pub fn error(msg: impl AsRef<str>) {
    write("ERROR", msg.as_ref());
}

fn write(level: &str, msg: &str) {
    let line = format!("[{}] [{}] {}\r\n", timestamp(), level, msg);
    if let Some(lock) = LOGGER.get()
        && let Ok(mut f) = lock.lock()
    {
        let _ = f.write_all(line.as_bytes());
        let _ = f.flush();
    }
    #[cfg(debug_assertions)]
    {
        eprint!("{line}");
    }
}

#[cfg(windows)]
fn timestamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
    )
}

#[cfg(not(windows))]
fn timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("unix:{secs}")
}
