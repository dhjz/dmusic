//! 桌面歌词：cpui 第二窗口（透明、置顶、无装饰、可锁定鼠标穿透）。
//!
//! 关键稳定性约束（避免透明分层窗口黑块 / 卡死）：
//! - **窗口尺寸固定**，只随字号 / 排版模式 / 屏幕宽度变化，绝不随每句歌词宽度改变
//!   （cpui 的 `UpdateLayeredWindow` 要求窗口 rect 与位图尺寸完全一致，频繁改尺寸会导致
//!   位图提交被丢弃，窗口退化为纯黑底块）。
//! - **不每帧调用 `set_window_position`**：只在打开摆放一次，之后位置由拖动改变、
//!   由主程序通过 `Moved` 持久化。
//! - 点击穿透只直改窗口自身的 `WS_EX_TRANSPARENT`（`win::set_desk_click_through`），
//!   绝不走 winit 的 `set_click_through`——后者会重写整份扩展样式并 `SWP_FRAMECHANGED`，
//!   无边框窗口重算非客户区后位置会漂移。
//!
//! 交互：歌词本身不响应点击；未锁定时按住可拖动位置，锁定后鼠标穿透。
//! 显示与锁定由主窗口顶栏、托盘菜单或设置弹窗控制。

use cpui::{Color, Font, Options, Painter, Sizing, Ui, Window};
use std::cell::{Cell, RefCell};
use std::time::Instant;
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LBUTTON,
};

/// 桌面歌词窗口名（同一名字即同一窗口）。
pub const DESK_KEY: &str = "desk-lyrics";

/// 桌面歌词窗口标题（`win::maintain_desk_window` 依此精确查找）。
pub const DESK_TITLE: &str = "桌面歌词";

/// 桌面歌词配色方案：（名称，当前行 RGB，下一行 RGB）。
pub const DL_SCHEMES: &[(&str, u32, u32)] = &[
    ("网易红", 0xFC3B5B, 0xF2F2F2),
    ("天际蓝", 0x3D9BE9, 0xF2F2F2),
    ("活力紫", 0x9B6BF2, 0xF2F2F2),
    ("清新绿", 0x31C27C, 0xF2F2F2),
    ("暖阳橙", 0xFF8A3C, 0xF2F2F2),
];

/// 排版模式：（索引，名称）——0 双行、1 单行、2 单行两列。
pub const DL_MODES: &[(usize, &str)] = &[(0, "双行"), (1, "单行"), (2, "单行两列")];

/// 描边配色：（名称，颜色 RGB，不透明度）——不用死黑，默认柔和灰半透明。
pub const DL_OUTLINE_SCHEMES: &[(&str, u32, f32)] = &[
    ("柔和灰", 0x2E2E2E, 0.55),
    ("浅灰光", 0x6E6E6E, 0.50),
    ("深黑影", 0x141414, 0.62),
    ("白色光", 0xFFFFFF, 0.70),
];

/// 没内容时的默认宽度（逻辑 px）。
pub const DESK_MIN_WIDTH: f32 = 420.0;

thread_local! {
    static LAST_CLICK_THROUGH: Cell<Option<bool>> = const { Cell::new(None) };
    static LAST_WANT_SIZE: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    static LAST_SIZE_REQ: RefCell<Option<Instant>> = const { RefCell::new(None) };
    static POS_PLACED: Cell<bool> = const { Cell::new(false) };
    /// 上一帧观测到的窗口位置（整数逻辑像素）
    static LAST_SEEN_POS: Cell<(i32, i32)> = const { Cell::new((i32::MIN, i32::MIN)) };
    /// 最近一次观测到位置发生变化的时间（用于停稳判定）
    static LAST_POS_CHANGE: RefCell<Option<Instant>> = const { RefCell::new(None) };
    /// 最近一次已上报给主程序的位置
    static LAST_REPORTED_POS: Cell<(i32, i32)> = const { Cell::new((i32::MIN, i32::MIN)) };
    /// 手动拖拽状态（Windows 下用光标屏幕增量驱动 set_window_position，不进系统模态移动循环）
    static MANUAL_DRAG: Cell<Option<ManualDrag>> = const { Cell::new(None) };
}

#[derive(Clone, Copy)]
struct ManualDrag {
    last_cx: i32,
    last_cy: i32,
    win_x: f32,
    win_y: f32,
}

#[cfg(windows)]
fn cursor_phys_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut p: windows_sys::Win32::Foundation::POINT = std::mem::zeroed();
        if windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) != 0 {
            Some((p.x, p.y))
        } else {
            None
        }
    }
}

/// 桌面歌词窗口。
pub fn desk_window() -> Window {
    Window::named(DESK_KEY)
}

/// 桌面歌词一帧的数据（主程序填充）。
#[derive(Clone, Debug)]
pub struct DeskInfo {
    pub visible: bool,
    pub locked: bool,
    pub line: String,
    pub next: String,
    pub font_size: f32,
    pub bold: bool,
    /// 排版模式：0 双行、1 单行、2 单行两列。
    pub mode: usize,
    /// 是否描边。
    pub outline: bool,
    /// 描边配色索引（见 `DL_OUTLINE_SCHEMES`）。
    pub outline_scheme: usize,
    /// 单行两列时左右两列文字的间距（逻辑 px）。
    pub col_gap: f32,
    pub color: u32,
    pub color2: u32,
}

impl Default for DeskInfo {
    fn default() -> Self {
        Self {
            visible: false,
            locked: false,
            line: String::new(),
            next: String::new(),
            font_size: 34.0,
            bold: false,
            mode: 0,
            outline: true,
            outline_scheme: 0,
            col_gap: 48.0,
            color: DL_SCHEMES[0].1,
            color2: DL_SCHEMES[0].2,
        }
    }
}

/// 桌面歌词窗口里的用户操作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeskAction {
    /// 拖动 / 自动摆放后的实际位置（逻辑像素，取整）。
    Moved { x: i32, y: i32 },
}

/// 桌面歌词窗口高度（逻辑 px）。单行与单行两列都只画一行，高度相同。
pub fn desk_height(mode: usize, font_size: f32) -> f32 {
    let fs = font_size.max(12.0);
    match mode {
        0 => (fs * 1.2 * 2.0 + fs * 0.14 + fs * 0.45).round(),
        _ => (fs * 1.2 + fs * 0.5).round(),
    }
}

/// 固定目标宽度（逻辑 px）：只取决于模式、字号与列间距，不随屏幕宽度或歌词文字变化，
/// 保证 `App::update` 开窗时的初始宽度与窗口内计算出的宽度完全一致（避免首帧再改尺寸导致位移）。
pub fn desk_target_width(mode: usize, font_size: f32, col_gap: f32) -> f32 {
    let fs = font_size.max(12.0);
    match mode {
        2 => (fs * 28.0 + col_gap.max(0.0)).clamp(520.0, 1280.0),
        _ => (fs * 26.0).clamp(640.0, 1100.0),
    }
}

/// 将窗口左上角约束在工作区内（不越界、不压任务栏）；若窗口比工作区还宽则以工作区左上角为准。
pub fn clamp_pos_to_work_area(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    wa: (f32, f32, f32, f32),
) -> (f32, f32) {
    let (wx, wy, ww, wh) = wa;
    let max_x = (wx + ww - w).max(wx);
    let max_y = (wy + wh - h - 4.0).max(wy);
    (x.clamp(wx, max_x), y.clamp(wy, max_y))
}

/// 打开桌面歌词窗口前重置线程内的状态缓存（避免沿用上次的穿透/尺寸/位置标记而漏设新窗口）。
pub fn reset_desk_window_state() {
    LAST_CLICK_THROUGH.with(|c| c.set(None));
    LAST_WANT_SIZE.with(|c| c.set((0, 0)));
    POS_PLACED.with(|c| c.set(false));
    LAST_SEEN_POS.with(|c| c.set((i32::MIN, i32::MIN)));
    LAST_REPORTED_POS.with(|c| c.set((i32::MIN, i32::MIN)));
    LAST_POS_CHANGE.with(|t| *t.borrow_mut() = None);
    MANUAL_DRAG.with(|c| c.set(None));
    #[cfg(windows)]
    crate::win::reset_desk_placement();
}

/// 打开桌面歌词窗口的 `Options`。
pub fn desk_options(x: i32, y: i32, w: f32, h: f32) -> Options {
    let (x, y) = sanitize_pos(x, y);
    let mut opts = Options::new(DESK_TITLE)
        .size(w, h)
        .transparent(true)
        .always_on_top(true)
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .focused(false);
    if x >= 0 && y >= 0 {
        opts = opts.position(x as f32, y as f32);
    }
    opts
}

/// 打开前清理历史位置：越界则交给自动摆放。
#[cfg(windows)]
fn sanitize_pos(x: i32, y: i32) -> (i32, i32) {
    if x < 0 || y < 0 {
        return (-1, -1);
    }
    if x.abs() > 12000 || y.abs() > 12000 {
        return (-1, -1);
    }
    (x, y)
}

#[cfg(not(windows))]
fn sanitize_pos(x: i32, y: i32) -> (i32, i32) {
    (x, y)
}

/// 渲染桌面歌词窗口的一帧；返回用户操作。
pub fn desk_ui(
    ui: &mut Ui<'_>,
    info: &DeskInfo,
    pos: (i32, i32),
    _measured: &mut (f32, f32),
) -> Vec<DeskAction> {
    let mut actions = Vec::new();

    let fs = info.font_size.max(12.0);
    // 窗口完全在屏幕外时 winit 的 current_monitor() 为 None（window_monitor() 也返回 None），
    // 此时回退到 monitors() 的主屏工作区，保证脏坐标仍能首帧被拉回可见区域。
    let mon = ui.window_monitor().or_else(|| {
        let all = ui.monitors();
        all.iter()
            .find(|m| m.primary)
            .or_else(|| all.first())
            .copied()
    });
    let work = mon.map(|m| m.work_area);
    let work_t = work.map(|wa| (wa.x, wa.y, wa.w, wa.h));
    // 位置边界用「整块屏幕」而不是工作区：用户可以把歌词放在任务栏上方任意位置甚至压住任务栏；
    // 之前按工作区 clamp 且首帧把 clamp 后的坐标写回配置，拖到工作区下沿以下的位置每次重启/重开
    // 都会被拉回工作区上限并覆盖保存，表现为「位置老是变」。
    let bounds_t = mon.map(|m| (m.bounds.x, m.bounds.y, m.bounds.w, m.bounds.h));
    let want_w = desk_target_width(info.mode, fs, info.col_gap);
    let want_h = desk_height(info.mode, fs);
    // 尽早读一次位置：既拿到当前真实位置，也把 cpui 的 position_read 置为 true，
    // 保证后续拖动触发 WindowEvent::Moved 时框架一定重绘桌面歌词窗口。
    let cur_pos = ui
        .window_position()
        .map(|(x, y)| (x.round() as i32, y.round() as i32));

    // 不需要显示的场合（未点歌 / 满屏歌词 / 暂停隐藏）由 App::update 直接关闭窗口，
    // 这里窗口只在需要展示时存在。
    let show = info.visible && (!info.line.is_empty() || !info.next.is_empty());
    let want_ct = info.locked;
    LAST_CLICK_THROUGH.with(|last| {
        let prev = last.get();
        if prev != Some(want_ct) {
            #[cfg(windows)]
            {
                use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
                if let Ok(h) = ui.window_handle()
                    && let RawWindowHandle::Win32(w) = h.as_raw()
                {
                    crate::win::set_desk_click_through(w.hwnd.get() as isize, want_ct);
                }
            }
            #[cfg(not(windows))]
            let _ = (ui, want_ct);
            last.set(Some(want_ct));
        }
    });

    if show {
        ui.canvas(Sizing::FILL, Sizing::FILL)
            .track_pointer()
            .paint(|p| draw_lines(p, info));
    }

    // 尺寸：只在目标尺寸（字号 / 模式 / 屏幕宽度）变化或持续偏差超阈值时调整（带冷却）。
    let want_key = (want_w.round() as u32, want_h.round() as u32);
    let size_mismatch = {
        let (ww, wh) = ui.window_size();
        (want_w - ww).abs() > 3.0 || (want_h - wh).abs() > 3.0
    };
    let cooldown_ok = LAST_SIZE_REQ.with(|t| {
        t.borrow()
            .map(|at| at.elapsed().as_millis() >= 350)
            .unwrap_or(true)
    });
    let want_changed = LAST_WANT_SIZE.with(|c| c.get() != want_key);
    if want_changed || (size_mismatch && cooldown_ok) {
        if size_mismatch {
            // 调整字号/模式/列间距导致尺寸变化时，以窗口中心不动为原则重算左上角，歌词视觉位置不跳。
            if want_changed && POS_PLACED.with(|c| c.get()) {
                if let (Some((cx, cy)), Some(bd)) = (cur_pos, bounds_t) {
                    let (ww, wh) = ui.window_size();
                    let center_x = cx as f32 + ww / 2.0;
                    let center_y = cy as f32 + wh / 2.0;
                    let (nx, ny) = clamp_pos_to_work_area(
                        center_x - want_w / 2.0,
                        center_y - want_h / 2.0,
                        want_w,
                        want_h,
                        bd,
                    );
                    ui.set_window_position(nx, ny);
                    let (nxi, nyi) = (nx.round() as i32, ny.round() as i32);
                    LAST_SEEN_POS.with(|c| c.set((nxi, nyi)));
                    LAST_REPORTED_POS.with(|c| c.set((nxi, nyi)));
                    LAST_POS_CHANGE.with(|t| *t.borrow_mut() = None);
                    actions.push(DeskAction::Moved { x: nxi, y: nyi });
                }
            }
            ui.set_window_size(want_w, want_h);
            LAST_SIZE_REQ.with(|t| *t.borrow_mut() = Some(Instant::now()));
        }
        LAST_WANT_SIZE.with(|c| c.set(want_key));
    }

    // 手动拖拽（Windows）：用光标物理屏幕坐标增量换算成逻辑位移驱动窗口移动。
    // 不调用 winit 原生 drag_window（WM_NCLBUTTONDOWN 模态循环会吞掉主线程的 Event::Wake，
    // 导致拖拽后 App::update 不再消费全局快捷键/托盘事件）。
    let mut drag_cur: Option<(i32, i32)> = None;
    let mut flush_now = false;
    #[cfg(windows)]
    if POS_PLACED.with(|c| c.get()) {
        if !info.locked && show {
            if let Some((lcx, lcy)) = cursor_phys_pos() {
                let scale = ui
                    .window_monitor()
                    .map(|m| m.scale)
                    .unwrap_or(1.0)
                    .max(0.25);
                let btn_down = unsafe { GetAsyncKeyState(VK_LBUTTON as i32) < 0 };
                if ui.input().pressed && btn_down {
                    if let Some((cx, cy)) = cur_pos {
                        MANUAL_DRAG.with(|d| {
                            d.set(Some(ManualDrag {
                                last_cx: lcx,
                                last_cy: lcy,
                                win_x: cx as f32,
                                win_y: cy as f32,
                            }))
                        });
                    }
                }
                if btn_down {
                    MANUAL_DRAG.with(|d| {
                        if let Some(mut st) = d.get() {
                            let dx = (lcx - st.last_cx) as f32 / scale;
                            let dy = (lcy - st.last_cy) as f32 / scale;
                            st.last_cx = lcx;
                            st.last_cy = lcy;
                            if dx != 0.0 || dy != 0.0 {
                                // 用户开始拖动：立刻停掉打开后的自动位置纠偏，避免抢窗口。
                                crate::win::cancel_desk_placement();
                                st.win_x += dx;
                                st.win_y += dy;
                                // 拖动时也按整屏边界夹紧，保证「看到的」就是「保存的」
                                if let Some(bd) = bounds_t {
                                    let (cx, cy) = clamp_pos_to_work_area(
                                        st.win_x, st.win_y, want_w, want_h, bd,
                                    );
                                    st.win_x = cx;
                                    st.win_y = cy;
                                }
                                ui.set_window_position(st.win_x, st.win_y);
                                ui.request_repaint_after(std::time::Duration::from_millis(16));
                            }
                            d.set(Some(st));
                            drag_cur = Some((st.win_x.round() as i32, st.win_y.round() as i32));
                        }
                    });
                } else if let Some(st) = MANUAL_DRAG.with(|d| d.take()) {
                    // 松手帧：以手动累计的最终坐标为准立即上报落盘
                    drag_cur = Some((st.win_x.round() as i32, st.win_y.round() as i32));
                    flush_now = true;
                }
            }
        } else {
            MANUAL_DRAG.with(|d| d.set(None));
        }
    }

    // 位置摆放与持久化：
    // - 首次帧强制摆放一次（历史坐标越界则夹回工作区；pos 为负则默认底部居中偏上 32px）；
    // - 只有用户主动拖动（及尺寸变化主动居中）才上报 Moved；
    // - 不再监听/上报系统或窗口自身造成的位置变化：锁定后系统首次显示夹取、全屏恢复重开等
    //   被动位移绝不能被当成用户拖动写回 config.json，窗口位置由 win::ensure_desk_placed 纠偏。
    if !POS_PLACED.with(|c| c.get()) {
        let lim = bounds_t.or(work_t);
        if let Some(lim) = lim {
            let had_saved = pos.0 >= 0 && pos.1 >= 0;
            let (tx, ty) = if had_saved {
                clamp_pos_to_work_area(pos.0 as f32, pos.1 as f32, want_w, want_h, lim)
            } else {
                let wa = work_t.unwrap_or(lim);
                let cx = wa.0 + (wa.2 - want_w) / 2.0;
                let cy = wa.1 + (wa.3 - want_h - 32.0).max(0.0);
                clamp_pos_to_work_area(cx, cy, want_w, want_h, lim)
            };
            let (xi, yi) = (tx.round() as i32, ty.round() as i32);
            crate::log::info(format!(
                "桌面歌词首帧: 配置=({},{}) 目标=({},{}) had_saved={} bounds={:?} work={:?} 当前窗口={:?} want=({}x{})",
                pos.0, pos.1, xi, yi, had_saved, bounds_t, work_t, cur_pos, want_w, want_h
            ));
            ui.set_window_position(tx, ty);
            POS_PLACED.with(|c| c.set(true));
            LAST_SEEN_POS.with(|c| c.set((xi, yi)));
            LAST_REPORTED_POS.with(|c| c.set((xi, yi)));
            LAST_POS_CHANGE.with(|t| *t.borrow_mut() = None);
            // 原样恢复已有坐标时不要回写（避免任何舍入/夹紧把用户保存的位置改掉）；
            // 仅自动摆放（无坐标）或被夹到边界内需要修正时才上报保存。
            if !had_saved || (xi, yi) != (pos.0, pos.1) {
                actions.push(DeskAction::Moved { x: xi, y: yi });
            }
        }
    } else if let Some((cx, cy)) = drag_cur {
        // 仅处理手动拖拽（拖动中/松手帧）；非拖拽的位置漂移不监听、不上报。
        if LAST_SEEN_POS.with(|c| c.get()) != (cx, cy) {
            LAST_SEEN_POS.with(|c| c.set((cx, cy)));
            LAST_POS_CHANGE.with(|t| *t.borrow_mut() = Some(Instant::now()));
        }
        if LAST_REPORTED_POS.with(|c| c.get()) != (cx, cy) {
            let settled_ms = LAST_POS_CHANGE
                .with(|t| t.borrow().map(|at| at.elapsed().as_millis()))
                .unwrap_or(u128::MAX);
            if flush_now || settled_ms >= 400 {
                crate::log::info(format!(
                    "桌面歌词上报位置: ({},{}) 来源={}",
                    cx,
                    cy,
                    if flush_now { "松手" } else { "停稳" }
                ));
                LAST_REPORTED_POS.with(|c| c.set((cx, cy)));
                actions.push(DeskAction::Moved { x: cx, y: cy });
            } else {
                ui.request_repaint_after(std::time::Duration::from_millis(90));
            }
        }
    }

    actions
}

/// 画文字（描边可选；描边色半透明柔灰等，不用纯黑死边）。
fn draw_text(
    p: &mut Painter<'_>,
    font: Font,
    x: f32,
    y: f32,
    text: &str,
    fill: Color,
    outline: Option<(Color, f32)>,
) {
    if let Some((oc, r)) = outline {
        for (dx, dy) in [
            (-r, 0.0),
            (r, 0.0),
            (0.0, -r),
            (0.0, r),
            (-r * 0.7, -r * 0.7),
            (r * 0.7, -r * 0.7),
            (-r * 0.7, r * 0.7),
            (r * 0.7, r * 0.7),
        ] {
            p.text(font, (x + dx, y + dy), text, oc);
        }
    }
    p.text(font, (x, y), text, fill);
}

fn make_font(fs: f32, bold: bool) -> Font {
    if bold { Font::ui(fs).bold() } else { Font::ui(fs) }
}

/// 按可用宽度计算字号（超宽自动缩字号完整显示，不逐字截断），返回（字体，字宽，字号）。
fn fit_font(p: &Painter<'_>, fs: f32, bold: bool, text: &str, max_w: f32) -> (Font, f32, f32) {
    let font = make_font(fs, bold);
    let w = p.measure(font, text);
    if w <= max_w || w <= 0.0 {
        return (font, w, fs);
    }
    let scale = (max_w / w).clamp(0.45, 1.0);
    let nfs = (fs * scale).max(11.0);
    let nfont = make_font(nfs, bold);
    (nfont, p.measure(nfont, text), nfs)
}

/// 两行 / 两列共享的字号：只根据最宽需求统一缩一次，绝不出现一行大一行小。
/// `w1`、`w2` 为在基准字号 `fs` 下量得的宽度；`max_w` 为可用总宽度。
fn shared_fit_size(fs: f32, w1: f32, w2: f32, max_w: f32) -> f32 {
    if max_w <= 0.0 {
        return fs;
    }
    let widest = w1.max(w2);
    let scale = if widest > 0.0 {
        (max_w / widest).min(1.0)
    } else {
        1.0
    };
    (fs * scale).max(11.0)
}

/// 感知亮度（0..1），用于判断浅字配浅描边是否低对比。
fn rel_lum(rgb: u32) -> f32 {
    let r = ((rgb >> 16) & 0xff) as f32 / 255.0;
    let g = ((rgb >> 8) & 0xff) as f32 / 255.0;
    let b = (rgb & 0xff) as f32 / 255.0;
    0.2126 * r + 0.7152 * g + 0.0722 * b
}

/// 按文字颜色微调描边色与不透明度，避免浅描边配浅字在白底上看不见：
/// - 浅色字（如默认下一行 #F2F2F2）+ 白色光描边：改用柔和中灰描边（#7A7A7A，88% 不透明度）；
/// - 浅色字 + 浅灰光等偏亮描边：提高描边不透明度到至少 0.80；
/// - 深色/彩色字（如当前行网易红 #FC3B5B）：保持所选描边方案不变。
fn outline_for_text(base_rgb: u32, base_alpha: f32, text_rgb: u32) -> (u32, f32) {
    if rel_lum(text_rgb) > 0.72 {
        let ol = rel_lum(base_rgb);
        if ol > 0.80 {
            return (0x7A7A7A, 0.88);
        }
        if ol > 0.35 {
            return (base_rgb, base_alpha.max(0.80));
        }
    }
    (base_rgb, base_alpha)
}

/// 单行两列左/右列文字的绘制 x 坐标：两列紧挨排布，间距严格等于 `gap`，整体水平居中。
fn two_col_positions(cw: f32, w1: f32, w2: f32, gap: f32, pad_x: f32) -> (f32, f32) {
    let total = w1 + gap + w2;
    let x1 = ((cw - total) / 2.0).max(pad_x * 0.5);
    (x1, x1 + w1 + gap)
}

/// 绘制歌词：支持双行 / 单行 / 单行两列三种排版，描边与加粗可选；暂停不变灰。
fn draw_lines(p: &mut Painter<'_>, info: &DeskInfo) {
    let fs = info.font_size.max(12.0);
    let (cw, ch) = p.size();
    let main_color = Color::hex(info.color);
    let next_color = Color::hex(info.color2);

    let outline_style = DL_OUTLINE_SCHEMES
        .get(info.outline_scheme)
        .copied()
        .unwrap_or(DL_OUTLINE_SCHEMES[0]);

    let make_outline = |size: f32, text_rgb: u32| -> Option<(Color, f32)> {
        if !info.outline {
            return None;
        }
        let (rgb, alpha) = outline_for_text(outline_style.1, outline_style.2, text_rgb);
        Some((Color::hex(rgb).alpha(alpha), (size * 0.042).max(1.0)))
    };

    let pad_x = (fs * 0.45).max(12.0);
    let line = info.line.trim();
    let next = info.next.trim();

    match info.mode {
        // 单行：当前行垂直居中
        1 => {
            let max_w = (cw - pad_x * 2.0).max(80.0);
            let text = if line.is_empty() { next } else { line };
            if !text.is_empty() {
                let (font, w, nfs) = fit_font(p, fs, info.bold, text, max_w);
                let x = ((cw - w) / 2.0).max(0.0);
                let y = ((ch - nfs * 1.2) / 2.0).max(2.0);
                draw_text(
                    p,
                    font,
                    x,
                    y,
                    text,
                    main_color,
                    make_outline(nfs, info.color),
                );
            }
        }
        // 单行两列：左列当前行、右列下一行，两列间距严格等于 col_gap，整体居中；
        // 两列共用同一个字号（按两列总宽计算缩放，绝不一边大一边小）。
        2 => {
            let gap = info.col_gap.clamp(0.0, 240.0);
            let avail = (cw - pad_x * 2.0).max(120.0);
            let y_of = |nfs: f32| ((ch - nfs * 1.2) / 2.0).max(2.0);
            match (line.is_empty(), next.is_empty()) {
                (false, false) => {
                    let base = make_font(fs, info.bold);
                    let rw1 = p.measure(base, line);
                    let rw2 = p.measure(base, next);
                    // 两列总宽 rw1 + gap + rw2 不超过可用宽度即可，长短句可以互补借用宽度
                    let nfs = shared_fit_size(fs, rw1 + gap + rw2, 0.0, avail);
                    let font = make_font(nfs, info.bold);
                    let w1 = p.measure(font, line);
                    let w2 = p.measure(font, next);
                    let (x1, x2) = two_col_positions(cw, w1, w2, gap, pad_x);
                    let y = y_of(nfs);
                    draw_text(
                        p,
                        font,
                        x1,
                        y,
                        line,
                        main_color,
                        make_outline(nfs, info.color),
                    );
                    draw_text(
                        p,
                        font,
                        x2,
                        y,
                        next,
                        next_color,
                        make_outline(nfs, info.color2),
                    );
                }
                (false, true) => {
                    let (font, w, nfs) = fit_font(p, fs, info.bold, line, avail);
                    draw_text(
                        p,
                        font,
                        ((cw - w) / 2.0).max(0.0),
                        y_of(nfs),
                        line,
                        main_color,
                        make_outline(nfs, info.color),
                    );
                }
                (true, false) => {
                    let (font, w, nfs) = fit_font(p, fs, info.bold, next, avail);
                    draw_text(
                        p,
                        font,
                        ((cw - w) / 2.0).max(0.0),
                        y_of(nfs),
                        next,
                        next_color,
                        make_outline(nfs, info.color2),
                    );
                }
                (true, true) => {}
            }
        }
        // 双行（默认）：两行同样共用统一字号与行距
        _ => {
            let max_w = (cw - pad_x * 2.0).max(80.0);
            let has_line = !line.is_empty();
            let has_next = !next.is_empty();
            let base = make_font(fs, info.bold);
            let rw1 = if has_line { p.measure(base, line) } else { 0.0 };
            let rw2 = if has_next { p.measure(base, next) } else { 0.0 };
            let nfs = shared_fit_size(fs, rw1, rw2, max_w);
            let font = make_font(nfs, info.bold);
            let w1 = if has_line { p.measure(font, line) } else { 0.0 };
            let w2 = if has_next { p.measure(font, next) } else { 0.0 };
            let step = nfs * 1.2 + fs * 0.14;
            let total_h = if has_next { step + nfs * 1.2 } else { nfs * 1.2 };
            let mut y = ((ch - total_h) / 2.0).max(4.0);
            if has_line {
                draw_text(
                    p,
                    font,
                    ((cw - w1) / 2.0).max(0.0),
                    y,
                    line,
                    main_color,
                    make_outline(nfs, info.color),
                );
            }
            if has_next {
                if has_line {
                    y += step;
                }
                draw_text(
                    p,
                    font,
                    ((cw - w2) / 2.0).max(0.0),
                    y,
                    next,
                    next_color,
                    make_outline(nfs, info.color2),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn white_glow_uses_gray_outline_for_light_text_only() {
        // 白色光方案索引 3
        let (_, base_rgb, base_alpha) = DL_OUTLINE_SCHEMES[3];
        assert_eq!(base_rgb, 0xFFFFFF);
        // 白色光 + 白色下一行字 -> 灰色描边，白底上可读
        let (rgb, alpha) = outline_for_text(base_rgb, base_alpha, 0xF2F2F2);
        assert_eq!(rgb, 0x7A7A7A);
        assert!(alpha >= 0.85);
        // 白色光 + 网易红当前行 -> 仍保留白色柔光
        let (rgb2, _) = outline_for_text(base_rgb, base_alpha, 0xFC3B5B);
        assert_eq!(rgb2, 0xFFFFFF);
        // 浅灰光 + 白色字 -> 不透明度自动提高
        let (rgb3, a3) = outline_for_text(0x6E6E6E, 0.50, 0xF2F2F2);
        assert_eq!(rgb3, 0x6E6E6E);
        assert!(a3 >= 0.80);
    }

    #[test]
    fn two_col_positions_keep_exact_gap_and_center() {
        let (x1, x2) = two_col_positions(1000.0, 200.0, 160.0, 48.0, 15.0);
        assert!((x2 - (x1 + 200.0) - 48.0).abs() < 1e-4);
        assert!(((x2 + 160.0) - (1000.0 - x1)).abs() < 1e-4);
    }

    #[test]
    fn shared_font_size_never_differs_between_lines() {
        // 左长右短：两列总宽超限时一起缩到同一字号
        let nfs = shared_fit_size(20.0, 480.0 + 18.0 + 60.0, 0.0, 500.0);
        assert!(nfs < 20.0 && nfs >= 11.0);
        // 总宽未超限时都保持基准字号（不再因单列超半宽而左缩右不缩）
        let full = shared_fit_size(20.0, 230.0 + 18.0 + 130.0, 0.0, 500.0);
        assert!((full - 20.0).abs() < 1e-4);
        // 双行其中一行超长：两行都按更宽的那行缩
        let row_size = shared_fit_size(24.0, 900.0, 300.0, 600.0);
        assert!((row_size - 16.0).abs() < 1e-3);
    }

    #[test]
    fn position_clamps_inside_work_area() {
        // 用户机器实际工作区：1638.4 x 889.6（物理 2048x1112，125% 缩放）
        let wa = (0.0, 0.0, 1638.4, 889.6);
        let (x, y) = clamp_pos_to_work_area(1213.0, 1074.0, 578.0, 34.0, wa);
        assert!(x >= 0.0 && x + 578.0 <= 1638.4 + 0.01);
        assert!(y >= 0.0 && y + 34.0 <= 889.6);
        // 合法位置原样保留
        let (x2, y2) = clamp_pos_to_work_area(300.0, 400.0, 578.0, 34.0, wa);
        assert_eq!((x2, y2), (300.0, 400.0));
    }

    #[test]
    fn target_width_independent_of_work_width() {
        assert!((desk_target_width(0, 20.0, 18.0) - 640.0).abs() < 1e-4);
        assert!((desk_target_width(2, 20.0, 18.0) - (20.0 * 28.0 + 18.0)).abs() < 1e-4);
    }
}
