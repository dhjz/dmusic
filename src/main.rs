#![cfg_attr(windows, windows_subsystem = "windows")]

use cpui::{Bitmap, Color, Locale, Options, Theme};
use dmusic::app::DMusic;

const APP_ICON_PNG: &[u8] = include_bytes!("../icons/app-icon.png");

fn main() -> Result<(), cpui::Error> {
    // 单实例：已有实例时唤醒其主窗口并退出，避免重复启动。
    #[cfg(windows)]
    if !dmusic::win::claim_single_instance() {
        return Ok(());
    }

    dmusic::log::init();
    std::panic::set_hook(Box::new(|info| {
        dmusic::log::error(format!("panic: {info}"));
    }));

    let mut theme = Theme::dark();
    theme.background = Color::hex(0x101014);
    theme.surface = Color::hex(0x18181d);
    theme.muted = Color::hex(0x202027);
    theme.border = Color::hex(0x2b2b34);
    theme.muted_foreground = Color::hex(0x9c9caa);
    theme = theme.with_accent(Color::hex(0xff6b6b));
    theme.accent_foreground = Color::hex(0xffffff);

    let mut options = Options::new("DMusic")
        .size(1280.0, 800.0)
        .min_size(1060.0, 680.0)
        .centered()
        .decorations(false)
        .theme(theme)
        .locale(Locale::zh_cn())
        .app_id("io.dmusic.cpui");

    if let Ok(bmp) = Bitmap::from_png(APP_ICON_PNG) {
        options = options.icon(bmp);
    }

    cpui::run(options, DMusic::new())
}
