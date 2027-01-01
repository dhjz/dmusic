#![cfg_attr(windows, windows_subsystem = "windows")]

use cpui::{Bitmap, Locale, Options};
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

    // 初始主题取自已保存的 config.json（缺省深色），避免启动后再切换闪一下。
    let (cfg, _) = dmusic::config::load();
    let theme = dmusic::theme::theme(cfg.theme);

    let mut options = Options::new("DMusic")
        .size(1280.0, 800.0)
        .min_size(1180.0, 680.0)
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
