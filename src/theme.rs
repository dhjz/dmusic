//! 应用主题：深色（默认，沿用旧版配色）与白色（网易云式浅灰白）两套 token。
//! 选择持久化在 `config.json` 的 `theme` 字段；主窗口通过 `ui.set_theme(...)` 即时切换。
//! 各主题里写死的渐变 / 阴影 / 标签色也统一收敛在这里，避免散落在界面代码中。

use cpui::{Color, MotionEffect, Theme};
use serde::{Deserialize, Serialize};

/// 主强调色：两套主题共用同一品牌珊瑚红。
pub const ACCENT: u32 = 0xff6b6b;

/// 主窗口主题模式，持久化到 `config.json` 的 `theme` 字段（`"dark"` / `"light"`）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeMode {
    /// 深色主题（默认，老配置缺字段时也落到这里）。
    #[default]
    Dark,
    /// 白色主题（网易云式浅灰白）。
    Light,
}

impl ThemeMode {
    /// 深色 ↔ 白色 互切。
    pub fn toggled(self) -> Self {
        match self {
            ThemeMode::Dark => ThemeMode::Light,
            ThemeMode::Light => ThemeMode::Dark,
        }
    }

    /// 当前是否白色主题。
    pub fn is_light(self) -> bool {
        matches!(self, ThemeMode::Light)
    }
}

/// 按模式取对应 `Theme`。
pub fn theme(mode: ThemeMode) -> Theme {
    match mode {
        ThemeMode::Dark => dark(),
        ThemeMode::Light => light(),
    }
}

/// 关闭 hover / 焦点等状态过渡动效（cpui 的 `MotionEffect::Feedback`）：
/// 按钮悬停直接变色，右键菜单高亮不再从上一行滑过来；弹窗 / 面板滑入（Popup）与滚动不受影响。
fn no_hover_motion(theme: Theme) -> Theme {
    theme.with_motion_effect(MotionEffect::Feedback, false)
}

/// 深色主题：与引入主题切换前 `main.rs` 内联的配色逐值一致。
pub fn dark() -> Theme {
    let mut theme = Theme::dark();
    theme.background = Color::hex(0x101014);
    theme.surface = Color::hex(0x18181d);
    theme.muted = Color::hex(0x202027);
    theme.border = Color::hex(0x2b2b34);
    theme.muted_foreground = Color::hex(0x9c9caa);
    theme = theme.with_accent(Color::hex(self::ACCENT));
    theme.accent_foreground = Color::hex(0xffffff);
    no_hover_motion(theme)
}

/// 白色主题：网易云式浅灰白（外层 / 侧栏灰、面板与卡片白），强调色沿用珊瑚红。
pub fn light() -> Theme {
    let mut theme = Theme::light();
    theme.background = Color::hex(0xf5f5f7);
    theme.surface = Color::hex(0xffffff);
    theme.muted = Color::hex(0xeeeff2);
    theme.border = Color::hex(0xe5e5ea);
    theme.muted_foreground = Color::hex(0x8a8a94);
    theme = theme.with_accent(Color::hex(self::ACCENT));
    theme.accent_foreground = Color::hex(0xffffff);
    no_hover_motion(theme)
}

/// 中栏（歌词区）背景渐变色标：返回（起点、中点、终点）。
pub fn panel_gradient(mode: ThemeMode) -> (Color, Color, Color) {
    match mode {
        ThemeMode::Dark => (
            Color::hex(0x1a1522),
            Color::hex(0x15131b),
            Color::hex(0x101014),
        ),
        ThemeMode::Light => (
            Color::hex(0xffffff),
            Color::hex(0xfafafc),
            Color::hex(0xf1f1f5),
        ),
    }
}

/// 满屏歌词背景渐变色标：返回（起点、中点、终点）。
pub fn fullscreen_gradient(mode: ThemeMode) -> (Color, Color, Color) {
    match mode {
        ThemeMode::Dark => (
            Color::hex(0x1b1426),
            Color::hex(0x120f1b),
            Color::hex(0x0b0a10),
        ),
        ThemeMode::Light => (
            Color::hex(0xffffff),
            Color::hex(0xfbfbfd),
            Color::hex(0xf1f1f6),
        ),
    }
}

/// 无封面占位渐变色标：返回（起点、中点、终点）。深色沿用旧版紫黑渐变，浅色用淡化的粉白渐变。
pub fn cover_placeholder(mode: ThemeMode, accent: Color) -> (Color, Color, Color) {
    match mode {
        ThemeMode::Dark => (
            accent.mix(Color::hex(0x2b1c2e), 0.55),
            Color::hex(0x1c1a2b),
            Color::hex(0x16161f),
        ),
        ThemeMode::Light => (
            accent.mix(Color::hex(0xffffff), 0.70),
            Color::hex(0xf6f3f7),
            Color::hex(0xebe7ef),
        ),
    }
}

/// 封面框投影：深色重投影，浅色弱投影。
pub fn cover_shadow(mode: ThemeMode) -> Color {
    match mode {
        ThemeMode::Dark => Color::hex(0x000000).alpha(0.45),
        ThemeMode::Light => Color::hex(0x000000).alpha(0.12),
    }
}

/// 歌词搜索「同步」标签色：深色薄荷绿，浅色换深绿保证白底可读。
pub fn sync_tag_color(mode: ThemeMode) -> Color {
    match mode {
        ThemeMode::Dark => Color::hex(0x4fd1a5),
        ThemeMode::Light => Color::hex(0x16a34a),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_keeps_legacy_colors() {
        let t = dark();
        assert!(t.is_dark());
        assert_eq!(t.background, Color::hex(0x101014));
        assert_eq!(t.surface, Color::hex(0x18181d));
        assert_eq!(t.muted, Color::hex(0x202027));
        assert_eq!(t.border, Color::hex(0x2b2b34));
        assert_eq!(t.muted_foreground, Color::hex(0x9c9caa));
        assert_eq!(t.accent, Color::hex(0xff6b6b));
        assert_eq!(t.accent_foreground, Color::hex(0xffffff));
    }

    #[test]
    fn light_is_light_and_shares_accent() {
        let t = light();
        assert!(!t.is_dark());
        assert_eq!(t.background, Color::hex(0xf5f5f7));
        assert_eq!(t.surface, Color::hex(0xffffff));
        assert_eq!(t.muted, Color::hex(0xeeeff2));
        assert_eq!(t.border, Color::hex(0xe5e5ea));
        assert_eq!(t.muted_foreground, Color::hex(0x8a8a94));
        assert_eq!(t.accent, Color::hex(0xff6b6b));
        assert_eq!(t.accent_foreground, Color::hex(0xffffff));
        assert_eq!(t.accent, dark().accent);
        assert_eq!(theme(ThemeMode::Light), t);
        assert_eq!(theme(ThemeMode::Dark), dark());
    }

    #[test]
    fn mode_toggles_and_defaults_dark() {
        assert_eq!(ThemeMode::default(), ThemeMode::Dark);
        assert!(!ThemeMode::Dark.is_light());
        assert!(ThemeMode::Light.is_light());
        assert_eq!(ThemeMode::Dark.toggled(), ThemeMode::Light);
        assert_eq!(ThemeMode::Light.toggled(), ThemeMode::Dark);
        assert_eq!(serde_json::to_string(&ThemeMode::Light).unwrap(), "\"light\"");
        assert_eq!(serde_json::to_string(&ThemeMode::Dark).unwrap(), "\"dark\"");
        assert_eq!(
            serde_json::from_str::<ThemeMode>("\"light\"").unwrap(),
            ThemeMode::Light
        );
    }
}
