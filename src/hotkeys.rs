//! 全局快捷键：组合键模型、与 cpui `Shortcut` / JSON 字符串互转、Win32 注册参数换算。
//!
//! JSON 中存人读字符串（如 `"Ctrl+Alt+P"`、`"Ctrl+Alt+Left"`），空字符串 `""` 表示不启用该项。
//! 为避免打字误触发：字母/数字/标点类全局快捷键必须带 `Ctrl` 或 `Alt`（可再加 `Shift`），
//! 功能键 `F1`–`F12` 允许不带修饰键单独绑定。

use cpui::{Key, KeyCode, Shortcut};

/// 全局热键 ID（`RegisterHotKey` 的 `id`，在 `WM_HOTKEY` 的 `wParam` 中原样返回）。
pub const HK_ID_PLAY_PAUSE: i32 = 1;
pub const HK_ID_DESK_LYRICS: i32 = 2;
pub const HK_ID_PREV: i32 = 3;
pub const HK_ID_NEXT: i32 = 4;
pub const HK_ID_PANEL: i32 = 5;

/// 全局快捷键 5 项的顺序与中文名称（索引 0..5 与配置字段一一对应）。
pub const HK_NAMES: [&str; 5] = [
    "播放/暂停",
    "显示/隐藏歌词",
    "上一首",
    "下一首",
    "显示/隐藏面板",
];

/// 一个全局快捷键组合（修饰键 + 虚拟键码 VK）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub vk: u32,
}

const MOD_ALT: u32 = 0x0001;
const MOD_CONTROL: u32 = 0x0002;
const MOD_SHIFT: u32 = 0x0004;
/// 忽略长按自动重复，避免按住快捷键时播放/暂停或开关歌词疯狂抖动。
const MOD_NOREPEAT: u32 = 0x4000;

impl Hotkey {
    /// 转成 `RegisterHotKey` 需要的 `(fsModifiers, vk)`（始终带 `MOD_NOREPEAT`）。
    pub fn to_register_params(&self) -> (u32, u32) {
        let mut mods = MOD_NOREPEAT;
        if self.ctrl {
            mods |= MOD_CONTROL;
        }
        if self.alt {
            mods |= MOD_ALT;
        }
        if self.shift {
            mods |= MOD_SHIFT;
        }
        (mods, self.vk)
    }

    /// 是否适合作为全局快捷键（避免裸字母/裸数字在打字时误触发）。
    pub fn is_valid_global(&self) -> bool {
        self.ctrl || self.alt || (0x70..=0x7B).contains(&self.vk)
    }

    /// 序列化为 JSON 字符串（如 `Ctrl+Alt+P`、`F8`）。
    pub fn to_text(&self) -> String {
        let mut s = String::new();
        if self.ctrl {
            s.push_str("Ctrl+");
        }
        if self.alt {
            s.push_str("Alt+");
        }
        if self.shift {
            s.push_str("Shift+");
        }
        s.push_str(vk_name(self.vk));
        s
    }
}

/// 解析 JSON / 界面中的快捷键字符串（兼容 `+` 分隔或 cpui 的 `-` 分隔如 `mod-alt-p`）。
pub fn parse_hotkey(text: &str) -> Option<Hotkey> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(p) = parse_plus(t) {
        return Some(p);
    }
    parse_dash(t)
}

fn parse_plus(t: &str) -> Option<Hotkey> {
    // 支持以 '+' 本身作为按键的结尾（如 "Ctrl++"），拆分最后一个 '+' 作为分隔
    let mut parts: Vec<&str> = Vec::new();
    let mut rest = t;
    while let Some((head, tail)) = rest.split_once('+') {
        parts.push(head);
        rest = tail;
    }
    if rest.is_empty() {
        // 结尾是 '+' 键（如 "Ctrl++"）
        if parts.is_empty() {
            return None;
        }
        parts.push("+");
    } else {
        parts.push(rest);
    }
    if parts.len() < 2 {
        return None;
    }
    build_from_names(&parts[..parts.len() - 1], parts[parts.len() - 1])
}

fn parse_dash(t: &str) -> Option<Hotkey> {
    let (mods, key) = if let Some((m, k)) = t.rsplit_once('-') {
        if m.is_empty() {
            return None;
        }
        (m, k)
    } else {
        ("", t)
    };
    let names: Vec<&str> = if mods.is_empty() {
        Vec::new()
    } else {
        mods.split('-').filter(|s| !s.is_empty()).collect()
    };
    build_from_names(&names, key)
}

fn build_from_names(mods: &[&str], key_name: &str) -> Option<Hotkey> {
    let mut hk = Hotkey {
        ctrl: false,
        alt: false,
        shift: false,
        vk: 0,
    };
    for m in mods {
        match m.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "mod" => hk.ctrl = true,
            "alt" => hk.alt = true,
            "shift" => hk.shift = true,
            "" => {}
            _ => return None,
        }
    }
    hk.vk = vk_from_name(key_name.trim())?;
    Some(hk)
}

/// 规范化配置中的字符串；非法字符串返回空串（禁用），合法则输出标准写法。
pub fn normalize_hotkey_str(s: &str) -> String {
    parse_hotkey(s).map(|h| h.to_text()).unwrap_or_default()
}

/// 设置界面按钮上的显示文本。
pub fn label(s: &str) -> String {
    let t = s.trim();
    if t.is_empty() {
        return "未设置".to_string();
    }
    match parse_hotkey(t) {
        Some(hk) => hk
            .to_text()
            .replace("+Left", "+←")
            .replace("+Right", "+→")
            .replace("+Up", "+↑")
            .replace("+Down", "+↓"),
        None => t.to_string(),
    }
}

/// 从 cpui 按键事件的 `Shortcut` 提取全局快捷键。
pub fn from_cpui_shortcut(sc: &Shortcut) -> Option<Hotkey> {
    // macOS 的 cmd 在 Windows 上不会出现（cpui mods() 里 cmd 恒为 false）
    if sc.mods.cmd {
        return None;
    }
    let vk = match sc.key {
        KeyCode::Char(c) => char_to_vk(c)?,
        KeyCode::Named(k) => named_key_to_vk(k)?,
    };
    Some(Hotkey {
        ctrl: sc.mods.ctrl,
        alt: sc.mods.alt,
        shift: sc.mods.shift,
        vk,
    })
}

/// 字母、数字（含 Shift 后符号）与常用标点 -> 虚拟键码。
fn char_to_vk(c: char) -> Option<u32> {
    let lower = c.to_ascii_lowercase();
    match lower {
        'a'..='z' => return Some(0x41 + (lower as u32 - 'a' as u32)),
        '0'..='9' => return Some(0x30 + (lower as u32 - '0' as u32)),
        _ => {}
    }
    let vk = match c {
        ',' | '<' => 0xBC,
        '.' | '>' => 0xBE,
        ';' | ':' => 0xBA,
        '\'' | '"' => 0xDE,
        '[' | '{' => 0xDB,
        ']' | '}' => 0xDD,
        '\\' | '|' => 0xDC,
        '-' | '_' => 0xBD,
        '=' | '+' => 0xBB,
        '/' | '?' => 0xBF,
        '`' | '~' => 0xC0,
        '!' => 0x31,
        '@' => 0x32,
        '#' => 0x33,
        '$' => 0x34,
        '%' => 0x35,
        '^' => 0x36,
        '&' => 0x37,
        '*' => 0x38,
        '(' => 0x39,
        ')' => 0x30,
        ' ' => 0x20,
        _ => return None,
    };
    Some(vk)
}

fn named_key_to_vk(k: Key) -> Option<u32> {
    let vk = match k {
        Key::Backspace => 0x08,
        Key::Tab => 0x09,
        Key::Enter => 0x0D,
        Key::Space => 0x20,
        Key::End => 0x23,
        Key::Home => 0x24,
        Key::Left => 0x25,
        Key::Up => 0x26,
        Key::Right => 0x27,
        Key::Down => 0x28,
        Key::PageUp => 0x21,
        Key::PageDown => 0x22,
        Key::Insert => 0x2D,
        Key::Delete => 0x2E,
        Key::F1 => 0x70,
        Key::F2 => 0x71,
        Key::F3 => 0x72,
        Key::F4 => 0x73,
        Key::F5 => 0x74,
        Key::F6 => 0x75,
        Key::F7 => 0x76,
        Key::F8 => 0x77,
        Key::F9 => 0x78,
        Key::F10 => 0x79,
        Key::F11 => 0x7A,
        Key::F12 => 0x7B,
        _ => return None,
    };
    Some(vk)
}

/// 录制时可绑定的非修饰键候选 VK 列表。
pub fn candidate_vks() -> &'static [u32] {
    const VKS: &[u32] = &[
        // A..Z
        0x41, 0x42, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4A, 0x4B, 0x4C, 0x4D,
        0x4E, 0x4F, 0x50, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5A,
        // 0..9
        0x30, 0x31, 0x32, 0x33, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39,
        // F1..F12
        0x70, 0x71, 0x72, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7A, 0x7B,
        // 空白 / 编辑 / 方向 / 翻页 / 导航
        0x20, 0x0D, 0x09, 0x08, 0x2E, 0x2D, 0x24, 0x23, 0x25, 0x26, 0x27, 0x28, 0x21, 0x22,
        // 标点
        0xBC, 0xBE, 0xBA, 0xDE, 0xDB, 0xDD, 0xDC, 0xBD, 0xBB, 0xBF, 0xC0,
        // 数字小键盘（0x6C 为 VK_SEPARATOR，不常用，跳过）
        0x60, 0x61, 0x62, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6A, 0x6B, 0x6D, 0x6E,
        0x6F,
    ];
    VKS
}

#[cfg(windows)]
pub fn vk_is_down(vk: u32) -> bool {
    unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

#[cfg(not(windows))]
pub fn vk_is_down(_vk: u32) -> bool {
    false
}

/// 当前 (ctrl, alt, shift) 物理修饰键状态。
pub fn modifier_states() -> (bool, bool, bool) {
    // VK_CONTROL=0x11, VK_SHIFT=0x10, VK_MENU=0x12（VK_ 通用码聚合左右两侧按键）
    (vk_is_down(0x11), vk_is_down(0x12), vk_is_down(0x10))
}

/// 当前处于按下状态的可绑定键 + Esc(0x1B) 快照。
pub fn currently_down_vks() -> Vec<u32> {
    let mut out: Vec<u32> = candidate_vks().iter().copied().filter(|&v| vk_is_down(v)).collect();
    if vk_is_down(0x1B) {
        out.push(0x1B);
    }
    out
}

fn vk_name(vk: u32) -> &'static str {
    match vk {
        0x41 => "A",
        0x42 => "B",
        0x43 => "C",
        0x44 => "D",
        0x45 => "E",
        0x46 => "F",
        0x47 => "G",
        0x48 => "H",
        0x49 => "I",
        0x4A => "J",
        0x4B => "K",
        0x4C => "L",
        0x4D => "M",
        0x4E => "N",
        0x4F => "O",
        0x50 => "P",
        0x51 => "Q",
        0x52 => "R",
        0x53 => "S",
        0x54 => "T",
        0x55 => "U",
        0x56 => "V",
        0x57 => "W",
        0x58 => "X",
        0x59 => "Y",
        0x5A => "Z",
        0x30 => "0",
        0x31 => "1",
        0x32 => "2",
        0x33 => "3",
        0x34 => "4",
        0x35 => "5",
        0x36 => "6",
        0x37 => "7",
        0x38 => "8",
        0x39 => "9",
        0x70 => "F1",
        0x71 => "F2",
        0x72 => "F3",
        0x73 => "F4",
        0x74 => "F5",
        0x75 => "F6",
        0x76 => "F7",
        0x77 => "F8",
        0x78 => "F9",
        0x79 => "F10",
        0x7A => "F11",
        0x7B => "F12",
        0x20 => "Space",
        0x0D => "Enter",
        0x09 => "Tab",
        0x08 => "Backspace",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x2D => "Insert",
        0x2E => "Delete",
        0xBC => ",",
        0xBE => ".",
        0xBA => ";",
        0xDE => "'",
        0xDB => "[",
        0xDD => "]",
        0xDC => "\\",
        0xBD => "-",
        0xBB => "=",
        0xBF => "/",
        0xC0 => "`",
        0x60 => "Num0",
        0x61 => "Num1",
        0x62 => "Num2",
        0x63 => "Num3",
        0x64 => "Num4",
        0x65 => "Num5",
        0x66 => "Num6",
        0x67 => "Num7",
        0x68 => "Num8",
        0x69 => "Num9",
        0x6A => "NumMul",
        0x6B => "NumAdd",
        0x6D => "NumSub",
        0x6E => "NumDot",
        0x6F => "NumDiv",
        _ => "",
    }
}

fn vk_from_name(name: &str) -> Option<u32> {
    let upper = name.to_ascii_uppercase();
    if upper.len() == 1 {
        let c = upper.chars().next()?;
        return char_to_vk(c);
    }
    if let Some(num) = upper.strip_prefix('F') {
        if let Ok(n) = num.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Some(0x70 + n - 1);
            }
        }
        return None;
    }
    if let Some(n) = upper.strip_prefix("NUM") {
        if let Ok(d) = n.parse::<u32>() {
            return if d <= 9 { Some(0x60 + d) } else { None };
        }
    }
    let vk = match name.to_ascii_lowercase().as_str() {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "backspace" => 0x08,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "nummul" | "num*" | "nummultiply" => 0x6A,
        "numadd" | "num+" | "numplus" => 0x6B,
        "numsub" | "num-" | "numminus" => 0x6D,
        "numdot" | "num." | "numdecimal" => 0x6E,
        "numdiv" | "num/" | "numdivide" => 0x6F,
        _ => return None,
    };
    Some(vk)
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::Mods;

    #[test]
    fn default_hotkeys_parse_and_roundtrip() {
        for s in ["Ctrl+Alt+P", "Ctrl+Alt+L", "Ctrl+Alt+Left", "Ctrl+Alt+Right"] {
            let hk = parse_hotkey(s).expect(s);
            assert_eq!(hk.to_text(), s);
            assert!(hk.is_valid_global());
            assert!(hk.to_register_params().0 & MOD_NOREPEAT != 0);
        }
        assert_eq!(normalize_hotkey_str(""), "");
        assert_eq!(normalize_hotkey_str("garbage+key"), "");
        assert_eq!(label(""), "未设置");
        assert_eq!(label("Ctrl+Alt+Left"), "Ctrl+Alt+←");
    }

    #[test]
    fn bare_letters_rejected_but_function_keys_allowed() {
        let bare_p = Hotkey { ctrl: false, alt: false, shift: false, vk: 0x50 };
        assert!(!bare_p.is_valid_global());
        let f8 = Hotkey { ctrl: false, alt: false, shift: false, vk: 0x77 };
        assert!(f8.is_valid_global());
        assert_eq!(f8.to_text(), "F8");
        assert_eq!(parse_hotkey("F8"), Some(f8));
    }

    #[test]
    fn cpui_shortcut_with_shift_digit_and_punctuation_maps_to_base_vk() {
        let sc = Shortcut {
            mods: Mods { ctrl: true, alt: true, shift: true, cmd: false },
            key: KeyCode::Char('!'),
        };
        let hk = from_cpui_shortcut(&sc).unwrap();
        assert_eq!(hk.vk, 0x31);
        assert_eq!(hk.to_text(), "Ctrl+Alt+Shift+1");
        assert_eq!(parse_hotkey(&hk.to_text()), Some(hk));

        let sc2 = Shortcut {
            mods: Mods { ctrl: true, alt: true, shift: false, cmd: false },
            key: KeyCode::Char('L'),
        };
        let hk2 = from_cpui_shortcut(&sc2).unwrap();
        assert_eq!(hk2.to_text(), "Ctrl+Alt+L");
        assert_eq!(label(&hk2.to_text()), "Ctrl+Alt+L");

        // Shift+F 与普通 F 不应混淆
        assert!((0x70..=0x7B).contains(&parse_hotkey("F12").unwrap().vk));
        assert_eq!(parse_hotkey("Ctrl+F12").unwrap().to_text(), "Ctrl+F12");
    }

    #[test]
    fn candidate_vks_all_have_names_and_ctrl_alt_roundtrip() {
        for &vk in candidate_vks() {
            assert!(!vk_name(vk).is_empty(), "vk {vk} missing name");
        }
        let hk = Hotkey { ctrl: true, alt: true, shift: false, vk: 0x4B };
        assert_eq!(hk.to_text(), "Ctrl+Alt+K");
        assert_eq!(parse_hotkey(&hk.to_text()), Some(hk));
        assert_eq!(parse_hotkey("Ctrl+Alt+Space").unwrap().to_text(), "Ctrl+Alt+Space");
    }

    #[test]
    fn numpad_keys_roundtrip() {
        for (s, vk) in [
            ("Ctrl+Alt+Num0", 0x60u32),
            ("Ctrl+Alt+Num9", 0x69),
            ("Ctrl+Alt+NumAdd", 0x6B),
            ("Ctrl+Alt+NumSub", 0x6D),
            ("Ctrl+Alt+NumMul", 0x6A),
            ("Ctrl+Alt+NumDiv", 0x6F),
            ("Ctrl+Alt+NumDot", 0x6E),
        ] {
            let hk = parse_hotkey(s).unwrap_or_else(|| panic!("{s}"));
            assert_eq!(hk.vk, vk);
            assert_eq!(hk.to_text(), s);
            assert!(hk.is_valid_global());
        }
        assert!(candidate_vks().contains(&0x61));
    }

    #[test]
    fn cpui_shortcut_to_text_compat() {
        assert_eq!(parse_hotkey("mod-alt-p").unwrap().to_text(), "Ctrl+Alt+P");
        assert_eq!(normalize_hotkey_str("ctrl+alt+left"), "Ctrl+Alt+Left");
    }
}
