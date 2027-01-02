//! 应用主题：深色（默认）与白色（网易云式浅灰白）两套 token。
//! 选择持久化在 `config.json` 的 `theme` 字段；主窗口通过 `ui.set_theme(...)` 即时切换。
//!
//! 对比度约定（WCAG AA）：
//! - `accent`（实心主按钮底）：`#C93838`，配白字 5.11:1；
//! - `accent_text`（浅底/深底上的强调文字）：浅色 `#C93838`、深色 `#FF8A8A`，均 ≥ 4.5:1；
//! - `brand`：珊瑚红原色 `#FF6B6B`，只用于图标、描边、装饰点（不承载文字）。

use cpui::{Color, MotionEffect, MotionEffects, Theme};
use serde::{Deserialize, Serialize};

/// 品牌色（珊瑚红原色）：图标 / 描边 / 装饰点。不用于承载文字的底色。
pub const BRAND: u32 = 0xff6b6b;
/// 实心主按钮底色：深珊瑚，配白字 5.11:1（原色 `#FF6B6B` 配白字仅 2.78:1）。
pub const ACCENT_FILL: u32 = 0xc93838;
/// 主按钮悬停底色。
pub const ACCENT_HOVER: u32 = 0xb3302f;
/// 主按钮按下底色。
pub const ACCENT_ACTIVE: u32 = 0x9e2a29;
/// 浅底（白/卡片）上的强调文字色，白底 5.11:1。
pub const ACCENT_TEXT_LIGHT: u32 = 0xc93838;
/// 深底上的强调文字色，在 `#18181D` 上约 7.5:1。
pub const ACCENT_TEXT_DARK: u32 = 0xff8a8a;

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

/// 语义令牌扩展：在 cpui `Theme` 之外补充 DMusic 需要的角色色。
/// 实现挂在 `Theme` 上，界面代码直接 `t.accent_text()` / `t.brand()` 即可。
pub trait Tokens {
    /// 品牌色（珊瑚红原色），仅用于图标 / 描边 / 装饰。
    fn brand(&self) -> Color;
    /// 实心主按钮底色（配白字 ≥ 4.5:1）。
    fn accent_fill(&self) -> Color;
    /// 浅底 / 深底上的强调文字色。
    fn accent_text(&self) -> Color;
    /// 强调色淡底（选中胶囊、开机态按钮底色）。
    fn accent_soft(&self) -> Color;
    /// 成功状态文字色。
    fn ok_text(&self) -> Color;
    /// 警告状态文字色。
    fn warn_text(&self) -> Color;
    /// 危险状态文字色。
    fn danger_text(&self) -> Color;
    /// 危险色淡底（悬停关闭按钮等）。
    fn danger_soft(&self) -> Color;
    /// 次级文字（正文辅助）。
    fn text_secondary(&self) -> Color;
    /// 三级文字（说明、占位、时间戳）。
    fn text_tertiary(&self) -> Color;
}

impl Tokens for Theme {
    fn brand(&self) -> Color {
        Color::hex(BRAND)
    }

    fn accent_fill(&self) -> Color {
        Color::hex(ACCENT_FILL)
    }

    fn accent_text(&self) -> Color {
        if self.is_dark() {
            Color::hex(ACCENT_TEXT_DARK)
        } else {
            Color::hex(ACCENT_TEXT_LIGHT)
        }
    }

    fn accent_soft(&self) -> Color {
        if self.is_dark() {
            Color::hex(BRAND).alpha(0.18)
        } else {
            Color::hex(BRAND).alpha(0.14)
        }
    }

    fn ok_text(&self) -> Color {
        if self.is_dark() {
            Color::hex(0x4ce073)
        } else {
            Color::hex(0x177531)
        }
    }

    fn warn_text(&self) -> Color {
        if self.is_dark() {
            Color::hex(0xffb340)
        } else {
            Color::hex(0x9a5400)
        }
    }

    fn danger_text(&self) -> Color {
        if self.is_dark() {
            Color::hex(0xff6961)
        } else {
            Color::hex(0xc4241c)
        }
    }

    fn danger_soft(&self) -> Color {
        if self.is_dark() {
            Color::hex(0xff453a).alpha(0.16)
        } else {
            Color::hex(0xff3b30).alpha(0.11)
        }
    }

    fn text_secondary(&self) -> Color {
        if self.is_dark() {
            Color::hex(0xb0b0b8)
        } else {
            Color::hex(0x525258)
        }
    }

    fn text_tertiary(&self) -> Color {
        if self.is_dark() {
            Color::hex(0x9c9caa)
        } else {
            Color::hex(0x636369)
        }
    }
}

/// 按模式取对应 `Theme`。
pub fn theme(mode: ThemeMode) -> Theme {
    match mode {
        ThemeMode::Dark => dark(),
        ThemeMode::Light => light(),
    }
}

/// 动效策略：保留弹窗 / 歌单面板 / Toast 的进出场动画（Popup），
/// 关掉滚轮平滑（Scroll）、重排（Reorder）与控件状态过渡（Feedback）。
fn popup_only_motion(theme: Theme) -> Theme {
    theme.with_motion_effects(MotionEffects {
        scroll: false,
        reorder: false,
        popup: true,
        feedback: false,
    })
}

/// 几何令牌：圆角阶梯 6 / 10 / 14，行高 34，小控件高 26。
fn geometry(theme: Theme) -> Theme {
    Theme {
        radius_sm: 6.0,
        radius: 10.0,
        radius_lg: 14.0,
        control_height_sm: 26.0,
        control_height: 32.0,
        control_height_lg: 40.0,
        row_height: 34.0,
        ..theme
    }
}

/// 深色主题：底色沿用旧版 `#101014 / #18181D / #202027`，只补对比度相关的角色色。
pub fn dark() -> Theme {
    let mut theme = Theme::dark();
    theme.background = Color::hex(0x101014);
    theme.foreground = Color::hex(0xf5f5f7);
    theme.surface = Color::hex(0x18181d);
    theme.muted = Color::hex(0x202027);
    theme.border = Color::hex(0x2b2b34);
    theme.muted_foreground = Color::hex(0x9c9caa);
    theme.accent = Color::hex(ACCENT_FILL);
    theme.accent_hover = Color::hex(ACCENT_HOVER);
    theme.accent_active = Color::hex(ACCENT_ACTIVE);
    theme.accent_foreground = Color::hex(0xffffff);
    theme.danger = Color::hex(0xd93026);
    theme.danger_hover = Color::hex(0xe8443a);
    theme.danger_active = Color::hex(0xbd241b);
    theme.danger_foreground = Color::hex(0xffffff);
    theme.selection = Color::hex(BRAND).alpha(0.28);
    theme.ring = Color::hex(BRAND).alpha(0.45);
    // 悬浮卡片投影：深色底上重一些才有投影感。
    theme.shadow = Color::hex(0x000000).alpha(0.45);
    let theme = geometry(popup_only_motion(theme));
    theme.with_motion_effect(MotionEffect::Feedback, false)
}

/// 白色主题：网易云式浅灰白（外层 / 侧栏灰、面板与卡片白），强调色沿用珊瑚红深档。
pub fn light() -> Theme {
    let mut theme = Theme::light();
    // 画布用指南的 #F2F2F7，白卡片才能靠明度差 + 投影浮起来。
    theme.background = Color::hex(0xf2f2f7);
    theme.foreground = Color::hex(0x1d1d1f);
    theme.surface = Color::hex(0xffffff);
    theme.muted = Color::hex(0xeeeff2);
    theme.border = Color::hex(0xe5e5ea);
    theme.muted_foreground = Color::hex(0x636369);
    theme.accent = Color::hex(ACCENT_FILL);
    theme.accent_hover = Color::hex(ACCENT_HOVER);
    theme.accent_active = Color::hex(ACCENT_ACTIVE);
    theme.accent_foreground = Color::hex(0xffffff);
    theme.danger = Color::hex(0xd93026);
    theme.danger_hover = Color::hex(0xe8443a);
    theme.danger_active = Color::hex(0xbd241b);
    theme.danger_foreground = Color::hex(0xffffff);
    theme.selection = Color::hex(BRAND).alpha(0.20);
    theme.ring = Color::hex(BRAND).alpha(0.36);
    // 悬浮卡片投影：浅色底上轻一点，避免脏边。
    theme.shadow = Color::hex(0x000000).alpha(0.10);
    let theme = geometry(popup_only_motion(theme));
    theme.with_motion_effect(MotionEffect::Feedback, false)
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

/// 歌词搜索「同步」标签色：深色薄荷绿，浅色换深绿保证白底可读（`#177531` 5.17:1）。
pub fn sync_tag_color(mode: ThemeMode) -> Color {
    match mode {
        ThemeMode::Dark => Color::hex(0x4fd1a5),
        ThemeMode::Light => Color::hex(0x177531),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG 相对亮度。
    fn luminance(c: Color) -> f32 {
        let lin = |v: f32| {
            if v <= 0.03928 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
    }

    /// WCAG 对比度（把 `fg` 按自身 alpha 叠到 `bg` 上再算）。
    fn contrast(fg: Color, bg: Color) -> f32 {
        let a = fg.a;
        let over = |f: f32, b: f32| f * a + b * (1.0 - a);
        let fg = Color {
            r: over(fg.r, bg.r),
            g: over(fg.g, bg.g),
            b: over(fg.b, bg.b),
            a: 1.0,
        };
        let (l1, l2) = (luminance(fg), luminance(bg));
        let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
        (hi + 0.05) / (lo + 0.05)
    }

    fn assert_aa(name: &str, fg: Color, bg: Color) {
        let c = contrast(fg, bg);
        assert!(c >= 4.5, "{name} 对比度仅 {c:.2}:1，低于 WCAG AA 4.5:1");
    }

    #[test]
    fn dark_keeps_base_colors() {
        let t = dark();
        assert!(t.is_dark());
        assert_eq!(t.background, Color::hex(0x101014));
        assert_eq!(t.surface, Color::hex(0x18181d));
        assert_eq!(t.muted, Color::hex(0x202027));
        assert_eq!(t.border, Color::hex(0x2b2b34));
        assert_eq!(t.muted_foreground, Color::hex(0x9c9caa));
        assert_eq!(t.accent, Color::hex(ACCENT_FILL));
        assert_eq!(t.accent_foreground, Color::hex(0xffffff));
        assert_eq!(t.brand(), Color::hex(BRAND));
    }

    #[test]
    fn light_is_light_and_shares_accent() {
        let t = light();
        assert!(!t.is_dark());
        assert_eq!(t.background, Color::hex(0xf2f2f7));
        assert_eq!(t.surface, Color::hex(0xffffff));
        assert_eq!(t.muted, Color::hex(0xeeeff2));
        assert_eq!(t.border, Color::hex(0xe5e5ea));
        assert_eq!(t.muted_foreground, Color::hex(0x636369));
        assert_eq!(t.accent, Color::hex(ACCENT_FILL));
        assert_eq!(t.accent_foreground, Color::hex(0xffffff));
        assert_eq!(t.accent, dark().accent);
        assert_eq!(theme(ThemeMode::Light), t);
        assert_eq!(theme(ThemeMode::Dark), dark());
    }

    #[test]
    fn geometry_tokens_follow_beauty_guide() {
        for t in [dark(), light()] {
            assert_eq!(t.radius_sm, 6.0);
            assert_eq!(t.radius, 10.0);
            assert_eq!(t.radius_lg, 14.0);
            assert_eq!(t.control_height_sm, 26.0);
            assert_eq!(t.control_height, 32.0);
            assert_eq!(t.row_height, 34.0);
        }
    }

    #[test]
    fn motion_keeps_only_popup() {
        for t in [dark(), light()] {
            assert!(t.motion > 0.0, "弹窗级动效应保留");
            assert!(!t.motion_enabled(MotionEffect::Feedback));
            assert!(!t.motion_enabled(MotionEffect::Scroll));
            assert!(!t.motion_enabled(MotionEffect::Reorder));
            assert!(t.motion_enabled(MotionEffect::Popup));
        }
    }

    #[test]
    fn accent_fill_passes_aa_with_white_text() {
        for t in [dark(), light()] {
            assert_aa("accent_fill / 白字", t.accent_foreground, t.accent);
        }
    }

    #[test]
    fn body_text_tiers_pass_aa() {
        for t in [dark(), light()] {
            assert_aa("主文字", t.foreground, t.background);
            assert_aa("主文字 / 卡片", t.foreground, t.surface);
            assert_aa("次级文字 / 卡片", t.text_secondary(), t.surface);
            assert_aa("三级文字 / 卡片", t.text_tertiary(), t.surface);
            assert_aa("三级文字 / 画布", t.text_tertiary(), t.background);
        }
    }

    #[test]
    fn accent_text_and_status_texts_pass_aa() {
        let dark = dark();
        let light = light();
        // 强调文字：白底 / 深色卡片底，以及各自主题的主背景
        assert_aa("强调文字(浅) / 白底", light.accent_text(), Color::hex(0xffffff));
        assert_aa("强调文字(浅) / 画布", light.accent_text(), light.background);
        assert_aa("强调文字(深) / 卡片", dark.accent_text(), dark.surface);
        assert_aa("强调文字(深) / 画布", dark.accent_text(), dark.background);
        // 状态文字在各自卡片底上
        for t in [dark, light] {
            assert_aa("ok_text", t.ok_text(), t.surface);
            assert_aa("warn_text", t.warn_text(), t.surface);
            assert_aa("danger_text", t.danger_text(), t.surface);
            // 危险文字叠在危险淡底上（关闭按钮 hover 场景，淡底下面是顶栏 surface）
            let hover_bg = t.danger_soft();
            let under = t.surface;
            let solid = Color {
                r: hover_bg.r * hover_bg.a + under.r * (1.0 - hover_bg.a),
                g: hover_bg.g * hover_bg.a + under.g * (1.0 - hover_bg.a),
                b: hover_bg.b * hover_bg.a + under.b * (1.0 - hover_bg.a),
                a: 1.0,
            };
            assert_aa("danger_text / danger_soft", t.danger_text(), solid);
        }
        // 歌词同步标签
        assert_aa("同步标签(浅) / 白底", sync_tag_color(ThemeMode::Light), Color::hex(0xffffff));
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
