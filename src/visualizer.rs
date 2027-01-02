//! 实时音频频谱：WASAPI 环回采集 + 手写 2048 点 radix-2 FFT + CPUI 绘制。
//!
//! Media Foundation 的 `MediaPlayer` 不暴露 PCM / FFT 数据，因此独立起一个采集线程
//! 通过 WASAPI loopback 抓取默认播放设备的混音，再按对数频段聚合成 [`BANDS`] 条能量值。
//! 界面侧只读取共享的 `Vec<f32>`，由 [`paint`] 按选定样式画到 CPUI canvas 上。

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

use crate::theme::Tokens;
use cpui::{
    Color, ColorStop, FillRule, GradientShape, Painter, Path, Rect, Sizing, StrokeStyle, Ui,
};
use serde::{Deserialize, Serialize};

/// 聚合后的频段数量（绘制时按目标柱数重采样）。
pub const BANDS: usize = 96;
const FFT_N: usize = 2048;
const MIN_FREQ: f32 = 40.0;
const MAX_FREQ: f32 = 14_000.0;
/// 包络时间常数（毫秒）：起音快、回落慢；按实际帧间隔换算系数，帧率波动也不影响手感。
/// 数值对齐参考录屏逐帧拟合结果（上升 tau≈50ms、下降 tau≈115ms），
/// 起音不弹、回落不拖，运动节奏才一致。
const ENV_ATTACK_MS: f32 = 50.0;
const ENV_RELEASE_MS: f32 = 115.0;
/// 播放中每根柱子的最低高度（占满幅的比例）：保证至少亮 1 格、不出空档；
/// 停播后 target 归零，包络衰减到 0 以下由绘制端跳过整根柱子（无格）。
const MIN_BAR: f32 = 0.012;
/// 低于该值视为无柱（绘制端跳过）；对应停播衰减的收尾。
const BAR_EPS: f32 = 0.005;
/// 逐频段自适应增益（AGC）：把「当前电平相对该频段自身慢平均电平的偏离」映射到 0..1。
/// 固定 dB 刻度下音乐各频段稳态电平长期高于 50% 高度、只有小幅抖动；改按偏离量
/// 映射后稳态响度落在低位、鼓点等瞬态能打满高度，每根柱子都会从低到高完整跳动。
/// 慢平均时间常数（毫秒）。
const AGC_AVG_MS: f32 = 1400.0;
/// 偏离低于此值（dB，相对慢平均）→ 0 高度。
const AGC_BOTTOM_DB: f32 = -5.0;
/// 偏离高于此值（dB，相对慢平均）→ 满高度。
const AGC_TOP_DB: f32 = 9.0;
/// 高度曲线指数：把中低段压低，让「静下来贴底、打一下冲顶」的对比更明显。
const AGC_GAMMA: f32 = 1.5;
/// 绝对静音门限：低于该电平的频段直接视为无内容（避免底噪被 AGC 放大后抖动）。
const GATE_DB: f32 = -74.0;
const GATE_FADE_DB: f32 = 12.0;

/// 频谱样式，持久化在 `config.json` 的 `visualizer_style` 字段。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualizerStyle {
    /// 彩虹分段柱（粉紫 → 蓝 → 青 → 绿 → 黄，无倒影）。
    #[default]
    RainbowBars,
    /// 主题色圆角柱。
    AccentBars,
    /// 暖色渐变分段柱（珊瑚红 → 金黄）。
    GradientBars,
    /// 渐变胶囊柱（圆头柱 + 自上而下渐隐，按列彩虹配色）。
    PillGradient,
    /// 平滑波形曲线 + 面积渐变填充。
    Wave,
}

impl VisualizerStyle {
    pub const ALL: [VisualizerStyle; 5] = [
        VisualizerStyle::RainbowBars,
        VisualizerStyle::AccentBars,
        VisualizerStyle::GradientBars,
        VisualizerStyle::PillGradient,
        VisualizerStyle::Wave,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            VisualizerStyle::RainbowBars => "彩虹分段柱",
            VisualizerStyle::AccentBars => "主题色圆角柱",
            VisualizerStyle::GradientBars => "暖色渐变柱",
            VisualizerStyle::PillGradient => "渐变胶囊柱",
            VisualizerStyle::Wave => "波浪曲线",
        }
    }
}

struct Shared {
    bands: Mutex<Vec<f32>>,
    /// 播放器是否处于播放态：暂停时频谱平滑落回基线，避免被别的程序声音带偏。
    active: AtomicBool,
    quit: AtomicBool,
}

/// 频谱采集句柄；`Drop` 时停止后台线程。
pub struct Visualizer {
    shared: Arc<Shared>,
    #[cfg(windows)]
    thread: Option<JoinHandle<()>>,
}

impl Visualizer {
    pub fn new() -> Self {
        let shared = Arc::new(Shared {
            bands: Mutex::new(vec![0.0; BANDS]),
            active: AtomicBool::new(false),
            quit: AtomicBool::new(false),
        });
        #[cfg(windows)]
        let thread = {
            let s = shared.clone();
            Some(thread::spawn(move || capture_loop(s)))
        };
        Self {
            shared,
            #[cfg(windows)]
            thread,
        }
    }

    /// 由界面每帧同步播放状态；环回采集的是系统混音，暂停时不能跟着别的软件跳。
    pub fn set_active(&self, active: bool) {
        self.shared.active.store(active, Ordering::Relaxed);
    }

    /// 读取当前频段能量（0..=1），供 CPUI canvas 绘制。
    pub fn bands(&self) -> Vec<f32> {
        self.shared.bands.lock().unwrap().clone()
    }
}

impl Default for Visualizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Visualizer {
    fn drop(&mut self) {
        self.shared.quit.store(true, Ordering::Relaxed);
        #[cfg(windows)]
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------------------
// WASAPI 环回采集（仅 Windows）
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod capture {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::Media::Audio::{
        AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK,
        IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
        WAVEFORMATEXTENSIBLE, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
        CoUninitialize,
    };
    use windows::core::GUID;

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
    const KSDATAFORMAT_SUBTYPE_PCM: GUID =
        GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID =
        GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);

    // 把系统定时器精度提到 1ms：采集线程的小步 sleep 与界面 16ms 重绘在默认 ~15.6ms
    // 粒度下都会错拍成 16/31ms 的抖动，只有拉起精度才能稳定 60fps、看起来丝滑。
    #[link(name = "winmm")]
    unsafe extern "system" {
        fn timeBeginPeriod(u_period: u32) -> u32;
        fn timeEndPeriod(u_period: u32) -> u32;
    }

    #[derive(Clone, Copy)]
    enum SampleFormat {
        F32,
        I16,
        I32,
        U8,
    }

    struct Session {
        client: IAudioClient,
        capture: IAudioCaptureClient,
        format: SampleFormat,
        channels: u16,
        block_align: u16,
        plan: BandPlan,
    }

    fn parse_mix_format(fmt: *const WAVEFORMATEX) -> Option<(SampleFormat, u16, u32, u16)> {
        if fmt.is_null() {
            return None;
        }
        let f = unsafe { &*fmt };
        let tag = f.wFormatTag;
        let channels = f.nChannels.max(1);
        let sample_rate = f.nSamplesPerSec.max(8000);
        let bits = f.wBitsPerSample;
        let block_align = f.nBlockAlign.max(1);
        let format = if tag == WAVE_FORMAT_IEEE_FLOAT && bits == 32 {
            SampleFormat::F32
        } else if tag == WAVE_FORMAT_EXTENSIBLE {
            let ext = unsafe { &*(fmt as *const WAVEFORMATEXTENSIBLE) };
            let sub = ext.SubFormat;
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT && bits == 32 {
                SampleFormat::F32
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                match bits {
                    16 => SampleFormat::I16,
                    32 => SampleFormat::I32,
                    8 => SampleFormat::U8,
                    _ => return None,
                }
            } else {
                return None;
            }
        } else if tag == WAVE_FORMAT_PCM {
            match bits {
                16 => SampleFormat::I16,
                32 => SampleFormat::I32,
                8 => SampleFormat::U8,
                _ => return None,
            }
        } else {
            return None;
        };
        Some((format, channels, sample_rate, block_align))
    }

    fn open_session() -> Option<Session> {
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eRender, eConsole)
                .ok()?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).ok()?;
            let mix = client.GetMixFormat().ok()?;
            let (format, channels, sample_rate, block_align) = parse_mix_format(mix)?;
            // 100ms 缓冲（100ns 单位）；环回 + 共享模式，hnsPeriodicity 必须为 0。
            // 注意：Initialize 期间 mix 必须有效，释放要放在 Initialize 之后。
            let init = client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                1_000_000,
                0,
                mix,
                None,
            );
            CoTaskMemFree(Some(mix as *const c_void));
            init.ok()?;
            let capture: IAudioCaptureClient = client.GetService().ok()?;
            client.Start().ok()?;
            Some(Session {
                client,
                capture,
                format,
                channels,
                block_align,
                plan: BandPlan::new(sample_rate),
            })
        }
    }

    /// 把交错的 WASAPI 包解成单声道 f32 样本；用 from_le_bytes 避免对齐假设。
    fn push_mono(out: &mut Vec<f32>, bytes: &[u8], format: SampleFormat, channels: u16) {
        let ch = channels as usize;
        match format {
            SampleFormat::F32 => {
                let step = 4 * ch;
                for frame in bytes.chunks_exact(step) {
                    let mut sum = 0.0;
                    for c in 0..ch {
                        let v = f32::from_le_bytes(frame[c * 4..c * 4 + 4].try_into().unwrap());
                        sum += v;
                    }
                    out.push(sum / ch as f32);
                }
            }
            SampleFormat::I16 => {
                let step = 2 * ch;
                for frame in bytes.chunks_exact(step) {
                    let mut sum = 0.0;
                    for c in 0..ch {
                        let v = i16::from_le_bytes(frame[c * 2..c * 2 + 2].try_into().unwrap());
                        sum += v as f32 / 32768.0;
                    }
                    out.push(sum / ch as f32);
                }
            }
            SampleFormat::I32 => {
                let step = 4 * ch;
                for frame in bytes.chunks_exact(step) {
                    let mut sum = 0.0;
                    for c in 0..ch {
                        let v = i32::from_le_bytes(frame[c * 4..c * 4 + 4].try_into().unwrap());
                        sum += v as f32 / 2147483648.0;
                    }
                    out.push(sum / ch as f32);
                }
            }
            SampleFormat::U8 => {
                for frame in bytes.chunks_exact(ch) {
                    let mut sum = 0.0;
                    for &v in frame {
                        sum += v as f32 / 128.0 - 1.0;
                    }
                    out.push(sum / ch as f32);
                }
            }
        }
    }

    impl Session {
        fn drain(&self, out: &mut Vec<f32>) -> windows::core::Result<()> {
            loop {
                let packets = unsafe { self.capture.GetNextPacketSize()? };
                if packets == 0 {
                    break;
                }
                let mut data: *mut u8 = std::ptr::null_mut();
                let mut frames: u32 = 0;
                let mut flags: u32 = 0;
                unsafe {
                    self.capture
                        .GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                }
                if frames > 0 {
                    if flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) == 0 && !data.is_null() {
                        let bytes = unsafe {
                            std::slice::from_raw_parts(
                                data,
                                frames as usize * self.block_align as usize,
                            )
                        };
                        push_mono(out, bytes, self.format, self.channels);
                    } else {
                        out.resize(out.len() + frames as usize, 0.0);
                    }
                }
                unsafe { self.capture.ReleaseBuffer(frames)? };
            }
            Ok(())
        }
    }

    pub(super) fn run(shared: Arc<Shared>) {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            timeBeginPeriod(1);
        }
        let mut scratch: Vec<f32> = Vec::with_capacity(FFT_N);
        // 环回包每个约 10ms（44.1k 下 441 帧），单次 drain 常常不足一个 FFT 窗口；
        // 必须跨迭代累积样本，凑满窗口再计算，否则触发不了 FFT。
        let mut pending: Vec<f32> = Vec::with_capacity(FFT_N * 3);
        let mut analyzer = Analyzer::new();
        while !shared.quit.load(Ordering::Relaxed) {
            match open_session() {
                Some(session) => {
                    pending.clear();
                    analyzer.reset();
                    let mut last_compute = Instant::now();
                    while !shared.quit.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(4));
                        scratch.clear();
                        if session.drain(&mut scratch).is_err() {
                            break; // 设备切换 / 采样率变化：重建会话
                        }
                        let active = shared.active.load(Ordering::Relaxed);
                        if !active {
                            pending.clear();
                            analyzer.reset();
                            decay(&shared, 0.97);
                            last_compute = Instant::now();
                            continue;
                        }
                        if !scratch.is_empty() {
                            pending.extend_from_slice(&scratch);
                            // 只保留最近两个 FFT 窗口，避免暂停恢复后旧样本堆积。
                            if pending.len() > FFT_N * 2 {
                                let drop_n = pending.len() - FFT_N * 2;
                                pending.drain(..drop_n);
                            }
                        }
                        let dt_ms = last_compute.elapsed().as_secs_f32() * 1000.0;
                        if pending.len() >= FFT_N && dt_ms >= 8.0 {
                            last_compute = Instant::now();
                            let mut smoothed = shared.bands.lock().unwrap();
                            compute_bands(
                                &pending,
                                &session.plan,
                                &mut analyzer,
                                &mut smoothed,
                                dt_ms.min(80.0),
                            );
                        } else if pending.len() < FFT_N {
                            // 起播头一两帧样本还不够，先轻衰减，避免瞬间全亮。
                            decay(&shared, 0.98);
                        }
                    }
                    let _ = unsafe { session.client.Stop() };
                }
                None => {
                    decay(&shared, 0.78);
                    thread::sleep(Duration::from_millis(600));
                }
            }
        }
        unsafe {
            timeEndPeriod(1);
            CoUninitialize();
        };
    }

}

#[cfg(windows)]
fn capture_loop(shared: Arc<Shared>) {
    capture::run(shared);
}

fn decay(shared: &Shared, factor: f32) {
    let mut bands = shared.bands.lock().unwrap();
    for v in bands.iter_mut() {
        *v *= factor;
        if *v < 0.002 {
            *v = 0.0;
        }
    }
}

/// 每个频段在 FFT 幅度谱上的分数 bin 区间与几何中心频率（Hz）。///
/// 用浮点 bin 位置而不是整数 `edges`：在 2048 点 FFT 下低频段比一个 bin 还窄，
/// 取整会让十几个相邻频段落到同一个 bin 上，左半边变成一整块等高的平台。
struct BandPlan {
    lo: Vec<f32>,
    hi: Vec<f32>,
    center_hz: Vec<f32>,
}

impl BandPlan {
    fn new(sample_rate: u32) -> Self {
        let bin_hz = sample_rate as f32 / FFT_N as f32;
        let ratio = (MAX_FREQ / MIN_FREQ).powf(1.0 / BANDS as f32);
        let max_bin = (FFT_N / 2 - 2) as f32;
        let mut lo = Vec::with_capacity(BANDS);
        let mut hi = Vec::with_capacity(BANDS);
        let mut center_hz = Vec::with_capacity(BANDS);
        for i in 0..BANDS {
            let f0 = MIN_FREQ * ratio.powi(i as i32);
            let f1 = f0 * ratio;
            lo.push((f0 / bin_hz).clamp(1.0, max_bin));
            hi.push((f1 / bin_hz).clamp(1.0, max_bin));
            center_hz.push((f0 * f1).sqrt());
        }
        Self { lo, hi, center_hz }
    }
}

/// 取 `[lo, hi]` 区间的幅度：窄带在中心频率处插值，宽带按 bin 覆盖权重做 RMS 聚合。
fn band_amplitude(mags: &[f32], lo: f32, hi: f32) -> f32 {
    let n = mags.len();
    if n == 0 {
        return 0.0;
    }
    let last = (n - 1) as f32;
    let lo = lo.clamp(0.0, last);
    let hi = hi.clamp(0.0, last);
    if hi <= lo {
        return 0.0;
    }
    if hi - lo < 1.0 {
        // 窄带：中心频率处线性插值，让相邻频段之间连续过渡而不是重复同一个 bin。
        let c = 0.5 * (lo + hi);
        let i0 = (c.floor() as usize).min(n - 1);
        let i1 = (i0 + 1).min(n - 1);
        let t = c - i0 as f32;
        mags[i0] + (mags[i1] - mags[i0]) * t
    } else {
        // 宽带：覆盖权重下的能量均方根，比取峰值平滑、稳定。
        let k0 = lo.floor() as usize;
        let k1 = (hi.ceil() as usize).min(n - 1);
        let mut energy = 0.0f32;
        let mut weight = 0.0f32;
        for (k, &m) in mags.iter().enumerate().take(k1 + 1).skip(k0) {
            let w = ((k as f32 + 1.0).min(hi) - (k as f32).max(lo)).clamp(0.0, 1.0);
            if w > 0.0 {
                energy += m * m * w;
                weight += w;
            }
        }
        if weight > 0.0 {
            (energy / weight).sqrt()
        } else {
            0.0
        }
    }
}

/// 逐频段 AGC 状态：记录每个频段近期的慢平均功率（线性域）。
/// 用功率域（RMS 型）而不是 dB 域做平均：dB 平均会被脉冲信号的尾部主导，
/// 平均电平偏低，导致每个鼓点后的释放尾巴仍高于平均线、柱子长期挂在半空。
struct Analyzer {
    avg_p: [f32; BANDS],
    primed: bool,
}

impl Analyzer {
    fn new() -> Self {
        Self {
            avg_p: [0.0; BANDS],
            primed: false,
        }
    }

    /// 暂停/切歌后重新起算，避免用旧的慢平均电平把新一段音频映射错位。
    fn reset(&mut self) {
        self.primed = false;
    }
}

fn compute_bands(
    samples: &[f32],
    plan: &BandPlan,
    analyzer: &mut Analyzer,
    smoothed: &mut [f32],
    dt_ms: f32,
) {
    let mut window = [0.0f32; FFT_N];
    let n = samples.len().min(FFT_N);
    window[FFT_N - n..].copy_from_slice(&samples[samples.len() - n..]);
    let mags = fft_magnitudes(&window);

    let dt = dt_ms.clamp(1.0, 80.0);
    let avg_k = 1.0 - (-dt / AGC_AVG_MS).exp();
    let mut targets = [0.0f32; BANDS];
    for i in 0..BANDS {
        let amp = band_amplitude(&mags, plan.lo[i], plan.hi[i]);
        // 轻微 +3dB/oct 倾斜，只用于绝对静音门限的判断，不影响 AGC 的相对高度。
        let tilt_gain = (plan.center_hz[i] / 1000.0).sqrt();
        let amp_t = amp * tilt_gain;
        let power = amp_t * amp_t;
        if !analyzer.primed {
            analyzer.avg_p[i] = power.max(1e-12);
        } else {
            analyzer.avg_p[i] += (power - analyzer.avg_p[i]) * avg_k;
        }
        // 相对自身慢平均功率的偏离（dB）：瞬态偏正、稳态接近 0。
        let ratio_db = 10.0 * ((power + 1e-14) / (analyzer.avg_p[i] + 1e-14)).log10();
        let x = ((ratio_db - AGC_BOTTOM_DB) / (AGC_TOP_DB - AGC_BOTTOM_DB)).clamp(0.0, 1.0);
        let level_db = 20.0 * (amp_t + 1e-9).log10();
        let gate = ((level_db - GATE_DB) / GATE_FADE_DB).clamp(0.0, 1.0);
        // 播放中至少给 1 格（MIN_BAR），安静频段不留空档；停播后由 decay 衰减归零无格。
        targets[i] = (x.powf(AGC_GAMMA) * gate).max(MIN_BAR);
    }
    analyzer.primed = true;

    // 轻微空间平滑：压掉单 bin 毛刺，让相邻柱子的起伏成缓坡。
    let mut blurred = [0.0f32; BANDS];
    for i in 0..BANDS {
        let l = targets[i.saturating_sub(1)];
        let r = targets[(i + 1).min(BANDS - 1)];
        blurred[i] = 0.25 * l + 0.5 * targets[i] + 0.25 * r;
    }

    // 时间包络：一阶低通，系数由实际帧间隔换算（指数时间常数），
    // 计算线程帧率怎么抖，柱子的视觉速度都只取决于真实时间。
    let attack_k = 1.0 - (-dt / ENV_ATTACK_MS).exp();
    let release_k = 1.0 - (-dt / ENV_RELEASE_MS).exp();
    for (i, out) in smoothed.iter_mut().enumerate().take(BANDS) {
        let prev = *out;
        let target = blurred[i];
        let k = if target > prev {
            attack_k
        } else {
            release_k
        };
        let mut v = prev + (target - prev) * k;
        if v < 0.002 {
            v = 0.0;
        }
        *out = v;
    }
}

fn hann_window() -> &'static [f32; FFT_N] {
    static WINDOW: std::sync::OnceLock<[f32; FFT_N]> = std::sync::OnceLock::new();
    WINDOW.get_or_init(|| {
        const PI: f32 = std::f32::consts::PI;
        let mut w = [0.0f32; FFT_N];
        for (i, v) in w.iter_mut().enumerate() {
            *v = 0.5 - 0.5 * (2.0 * PI * i as f32 / (FFT_N - 1) as f32).cos();
        }
        w
    })
}

/// 迭代 radix-2 FFT + Hann 窗，返回 `FFT_N / 2` 个幅度谱。
fn fft_magnitudes(samples: &[f32; FFT_N]) -> [f32; FFT_N / 2] {
    const PI: f32 = std::f32::consts::PI;
    let win = hann_window();
    let mut re = [0.0f32; FFT_N];
    let mut im = [0.0f32; FFT_N];
    for i in 0..FFT_N {
        re[i] = samples[i] * win[i];
    }
    for i in 1..FFT_N {
        let j = reverse_bits(i, FFT_N.trailing_zeros() as usize);
        if j > i {
            re.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= FFT_N {
        let half = len / 2;
        let step = -2.0 * PI / len as f32;
        let sr = step.cos();
        let si = step.sin();
        for start in (0..FFT_N).step_by(len) {
            let mut wr = 1.0;
            let mut wi = 0.0;
            for k in 0..half {
                let a = start + k;
                let b = a + half;
                let tr = re[b] * wr - im[b] * wi;
                let ti = re[b] * wi + im[b] * wr;
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                let nwr = wr * sr - wi * si;
                wi = wr * si + wi * sr;
                wr = nwr;
            }
        }
        len *= 2;
    }
    let mut mags = [0.0f32; FFT_N / 2];
    for i in 0..FFT_N / 2 {
        mags[i] = (re[i] * re[i] + im[i] * im[i]).sqrt() / (FFT_N as f32 / 4.0);
    }
    mags
}

fn reverse_bits(x: usize, bits: usize) -> usize {
    let mut y = 0;
    for i in 0..bits {
        y = (y << 1) | ((x >> i) & 1);
    }
    y
}

// ---------------------------------------------------------------------------
// CPUI 绘制
// ---------------------------------------------------------------------------

/// 在歌词区底部画一条频谱带。
pub fn paint(ui: &mut Ui<'_>, bands: &[f32], style: VisualizerStyle, height: f32) {
    ui.canvas(Sizing::FILL, height)
        .paint(|p| draw(p, bands, style));
}

fn draw(p: &mut Painter<'_>, bands: &[f32], style: VisualizerStyle) {
    let (w, h) = p.size();
    if w < 8.0 || h < 8.0 || bands.is_empty() {
        return;
    }
    let dark = p.theme().is_dark();
    let base_y = h - 3.0;
    let max_h = (h - 10.0).max(4.0);
    // 按目标间距算柱数后让 pitch 铺满整个画布宽度（画布本身已与进度条等宽）。
    // 满屏高条带用更宽的间距（约 8px 一格），主窗口用更密的 6px 一格。
    let target_pitch = if h > 140.0 { 8.0 } else { 6.0 };
    let count = ((w / target_pitch).floor() as usize).clamp(12, 192);
    let pitch = w / count as f32;
    let bar_w = pitch * 0.66;
    let x0 = (pitch - bar_w) * 0.5;
    let values: Vec<f32> = (0..count).map(|i| sample_band(bands, i, count)).collect();
    // 停播衰减结束后整条归零：一个格子都不画。
    if values.iter().all(|&v| v <= BAR_EPS) {
        return;
    }

    match style {
        VisualizerStyle::RainbowBars | VisualizerStyle::GradientBars => {
            let seg_h = if h > 80.0 { 5.0 } else { 4.0 };
            let gap = 1.0;
            let step = seg_h + gap;
            for (i, &v) in values.iter().enumerate() {
                if v <= BAR_EPS {
                    continue;
                }
                // 播放中至少画满 1 格（MIN_BAR 经此处保证成整格，不会出现半格/空档）。
                let bar_h = (2.0 + v * max_h).max(step);
                let x = x0 + i as f32 * pitch;
                let segs = ((bar_h / step).ceil() as usize).max(1);
                let color = if style == VisualizerStyle::RainbowBars {
                    rainbow_color(i as f32 / count.max(1) as f32, dark)
                } else {
                    warm_color(i as f32 / count.max(1) as f32, dark)
                };
                for s in 0..segs {
                    let y = base_y - (s + 1) as f32 * seg_h - s as f32 * gap;
                    if y < 1.0 {
                        break;
                    }
                    p.rect(Rect::new(x, y, bar_w, seg_h), color.alpha(0.95));
                }
            }
        }
        VisualizerStyle::AccentBars => {
            let brand = p.theme().brand();
            let accent_fill = p.theme().accent_fill();
            let cell = if h > 80.0 { 5.0 } else { 4.0 };
            for (i, &v) in values.iter().enumerate() {
                if v <= BAR_EPS {
                    continue;
                }
                let bar_h = (2.0 + v * max_h).max(cell);
                let x = x0 + i as f32 * pitch;
                let color = brand.mix(accent_fill, 0.5 - 0.5 * v);
                p.rounded(
                    Rect::new(x, base_y - bar_h, bar_w, bar_h),
                    2.0,
                    color.alpha(0.92),
                );
            }
        }
        VisualizerStyle::PillGradient => {
            // 圆头胶囊柱：柱内自上而下透明度衰减，柱色按列沿彩虹调色板分布。
            let radius = bar_w * 0.5;
            for (i, &v) in values.iter().enumerate() {
                if v <= BAR_EPS {
                    continue;
                }
                let bar_h = (6.0 + v * max_h).max(6.0);
                let x = x0 + i as f32 * pitch;
                let y = base_y - bar_h;
                let base = rainbow_color(i as f32 / count.max(1) as f32, dark);
                let stops = [
                    ColorStop::new(base.alpha(0.95), 0.0),
                    ColorStop::new(base.alpha(0.78), 0.55),
                    ColorStop::new(base.alpha(0.18), 1.0),
                ];
                p.fill_gradient(
                    Rect::new(x, y, bar_w, bar_h),
                    radius,
                    GradientShape::Linear(90.0),
                    &stops,
                );
            }
        }
        VisualizerStyle::Wave => {
            let brand = p.theme().brand();
            let dx = w / count as f32;
            let pts: Vec<(f32, f32)> = (0..=count)
                .map(|i| {
                    let v = values.get(i).copied().unwrap_or(0.0);
                    (i as f32 * dx, base_y - (2.0 + v * max_h))
                })
                .collect();
            let mut top = Path::new();
            top.move_to(pts[0].0, pts[0].1);
            for i in 1..pts.len() {
                let (px, py) = pts[i - 1];
                let (cx, cy) = pts[i];
                top.quad_to(px, py, (px + cx) * 0.5, (py + cy) * 0.5);
            }
            if let Some(&(lx, ly)) = pts.last() {
                top.line_to(lx, ly);
            }
            let mut area = top.clone();
            area.line_to(w, base_y);
            area.line_to(0.0, base_y);
            area.close();
            let stops = [
                ColorStop::new(brand.alpha(0.42), 0.0),
                ColorStop::new(brand.alpha(0.04), 1.0),
            ];
            p.fill_path_gradient(
                &area,
                FillRule::NonZero,
                GradientShape::Linear(90.0),
                &stops,
                Rect::new(0.0, 0.0, w, h),
            );
            p.stroke_path(&top, StrokeStyle::new(2.0), brand.alpha(0.9));
        }
    }
}

/// 把 `BANDS` 条频段线性插值重采样到 `count` 根柱子。
/// 用插值而不是取区间最大值：取最大值会让相邻几根柱子等高，形成阶梯状硬块。
fn sample_band(bands: &[f32], i: usize, count: usize) -> f32 {
    let n = bands.len();
    if n == 0 {
        return 0.0;
    }
    if count <= 1 || n == 1 {
        return bands[0];
    }
    let pos = i as f32 * (n - 1) as f32 / (count - 1) as f32;
    let lo = (pos.floor() as usize).min(n - 1);
    let hi = (lo + 1).min(n - 1);
    let t = pos - lo as f32;
    bands[lo] * (1.0 - t) + bands[hi] * t
}

fn lerp_color(a: u32, b: u32, t: f32) -> Color {
    let c1 = Color::hex(a);
    let c2 = Color::hex(b);
    Color {
        r: c1.r + (c2.r - c1.r) * t,
        g: c1.g + (c2.g - c1.g) * t,
        b: c1.b + (c2.b - c1.b) * t,
        a: 1.0,
    }
}

fn palette_color(t: f32, stops: &[u32], dark: bool) -> Color {
    let n = stops.len().saturating_sub(1).max(1);
    let scaled = (t.clamp(0.0, 1.0) * n as f32).min(n as f32 - 0.0001);
    let idx = scaled as usize;
    let c = lerp_color(stops[idx], stops[idx + 1], scaled - idx as f32);
    if dark {
        c
    } else {
        // 浅色主题下压暗一点，避免黄/绿在白底上发虚。
        c.mix(Color::hex(0x000000), 0.16)
    }
}

fn rainbow_color(t: f32, dark: bool) -> Color {
    const STOPS: [u32; 8] = [
        0xff3b9a, 0xe040fb, 0x7c4dff, 0x2979ff, 0x00e5ff, 0x00e676, 0xaeea00, 0xffd600,
    ];
    palette_color(t, &STOPS, dark)
}

fn warm_color(t: f32, dark: bool) -> Color {
    const STOPS: [u32; 4] = [0xc93838, 0xff6b6b, 0xff9f43, 0xffd166];
    palette_color(t, &STOPS, dark)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reverse_bits_is_involution() {
        let bits = FFT_N.trailing_zeros() as usize;
        for x in [0, 1, 2, 3, 17, 341, 512, 1023, 2047] {
            assert_eq!(reverse_bits(reverse_bits(x, bits), bits), x);
        }
        assert_eq!(reverse_bits(1, bits), FFT_N / 2);
    }

    #[test]
    fn sample_band_resamples() {
        let bands: Vec<f32> = (0..BANDS).map(|i| i as f32 / BANDS as f32).collect();
        assert!(sample_band(&bands, 0, 4) < sample_band(&bands, 3, 4));
        assert!(sample_band(&bands, 95, 96) <= 1.0);
        // 柱数多于频段数（窄间距铺满宽画布）时也不能越界。
        assert!(sample_band(&bands, 119, 120) <= 1.0);
        // 线性插值：相邻两根柱子之间不应出现大跳变。
        let a = sample_band(&bands, 10, 120);
        let b = sample_band(&bands, 11, 120);
        assert!((a - b).abs() < 0.02);
    }

    #[test]
    fn compute_bands_lights_up_on_sine() {
        let plan = BandPlan::new(48_000);
        let pi = std::f32::consts::PI;
        // 1kHz、幅度 0.5 的正弦：稳态信号经 AGC 后应停在中低位而不是贴顶。
        let tone: Vec<f32> = (0..FFT_N)
            .map(|i| 0.5 * (2.0 * pi * 1000.0 * i as f32 / 48_000.0).sin())
            .collect();
        let mut lit = vec![0.0f32; BANDS];
        let mut analyzer = Analyzer::new();
        for _ in 0..40 {
            compute_bands(&tone, &plan, &mut analyzer, &mut lit, 16.0);
        }
        let peak = lit.iter().copied().fold(0.0f32, f32::max);
        assert!(peak > 0.1, "1kHz 正弦应可见，实际峰值 {peak}");
        assert!(peak < 0.5, "稳态正弦不应贴顶，实际峰值 {peak}");
        let loud = lit.iter().filter(|&&v| v > 0.05).count();
        assert!(loud >= 1 && loud < BANDS, "不应全部点亮：{loud}");

        for _ in 0..120 {
            compute_bands(&vec![0.0; FFT_N], &plan, &mut analyzer, &mut lit, 16.0);
        }
        assert!(lit.iter().all(|&v| v <= 0.02), "静音应回落接近 0");
    }

    #[test]
    fn steady_loud_bass_does_not_peg() {
        let plan = BandPlan::new(48_000);
        let pi = std::f32::consts::PI;
        // 持续满幅 60Hz：AGC 应把它稳在低位，且不点亮高频段。
        let bass: Vec<f32> = (0..FFT_N)
            .map(|i| (2.0 * pi * 60.0 * i as f32 / 48_000.0).sin())
            .collect();
        let mut lit = vec![0.0f32; BANDS];
        let mut analyzer = Analyzer::new();
        for _ in 0..60 {
            compute_bands(&bass, &plan, &mut analyzer, &mut lit, 16.0);
        }
        let peak = lit.iter().copied().fold(0.0f32, f32::max);
        assert!(peak < 0.5, "持续低频不应贴顶：{peak}");
        assert!(peak > 0.1, "持续低频应可见：{peak}");
        assert!(lit[80..].iter().all(|&v| v < 0.05), "高频段不应被低频带亮");
    }

    /// 造一段「像音乐」的信号（底鼓 + 军鼓 + 踩镲 + 长音铺底 + 噪声底），
    /// 验证 AGC 后每根柱子都会大幅上下跳动、没有长期停在 50% 以上的柱子。
    fn synth_music(seconds: f32) -> Vec<f32> {
        let sr = 48_000u32;
        let n = (sr as f32 * seconds) as usize;
        let pi = std::f32::consts::PI;
        let mut out = vec![0.0f32; n];
        let noise = |i: usize| -> f32 {
            let mut x = (i as u32).wrapping_mul(747796405).wrapping_add(2891336453);
            x = ((x >> ((x >> 28) + 4)) ^ x).wrapping_mul(277803737);
            x = (x >> 22) ^ x;
            (x as f32 / u32::MAX as f32) * 2.0 - 1.0
        };
        for i in 0..n {
            let t = i as f32 / sr as f32;
            let mut s = 0.0f32;
            // 底鼓 120bpm
            let kt = t % 0.5;
            s += (2.0 * pi * 55.0 * kt).sin() * (-kt / 0.08).exp() * 0.9;
            // 军鼓在反拍
            let st = (t + 0.25) % 1.0;
            s += noise(i) * (-st / 0.05).exp() * 0.35;
            // 踩镲 8 分音符
            let ht = (t + 0.125) % 0.25;
            let hat = noise(i) - noise(i.saturating_sub(1));
            s += hat * (-ht / 0.02).exp() * 0.12;
            // 铺底长音
            s += (2.0 * pi * 220.0 * t).sin() * 0.05
                + (2.0 * pi * 330.0 * t).sin() * 0.04
                + (2.0 * pi * 1320.0 * t).sin() * 0.02;
            // 噪声底
            s += noise(i) * 0.02;
            out[i] = s.clamp(-1.0, 1.0);
        }
        out
    }

    #[test]
    fn music_bars_swing_full_range() {
        let samples = synth_music(6.0);
        let plan = BandPlan::new(48_000);
        let hop = 512;
        let mut analyzer = Analyzer::new();
        let mut lit = vec![0.0f32; BANDS];
        let mut history: Vec<Vec<f32>> = Vec::new();
        let mut i = 0;
        while i + FFT_N <= samples.len() {
            let dt = hop as f32 / 48_000.0 * 1000.0;
            compute_bands(
                &samples[i..i + FFT_N],
                &plan,
                &mut analyzer,
                &mut lit,
                dt,
            );
            history.push(lit.clone());
            i += hop;
        }
        // 去掉 AGC 起始的 1 秒
        let warm = (1000.0 / (hop as f32 / 48.0)) as usize;
        let hist = &history[warm..];
        assert!(!hist.is_empty());

        // 全局高度分布：中位数应明显偏低，多数时间在 50% 以下。
        let mut all: Vec<f32> = hist.iter().flat_map(|r| r.iter().copied()).collect();
        all.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = all[all.len() / 2];
        let above_half = all.iter().filter(|&&v| v > 0.5).count() as f32 / all.len() as f32;
        assert!(median < 0.35, "中位高度应偏低：{median}");
        assert!(above_half < 0.25, "高于 50% 的时间占比过高：{above_half}");

        // 每根柱子：不应长期停在 50% 以上，并且要能冲到高位。
        let mut stuck_high = 0;
        let mut never_high = 0;
        for b in 0..BANDS {
            let series: Vec<f32> = hist.iter().map(|r| r[b]).collect();
            let mean = series.iter().sum::<f32>() / series.len() as f32;
            let max = series.iter().copied().fold(0.0f32, f32::max);
            let min = series.iter().copied().fold(1.0f32, f32::min);
            if mean > 0.5 {
                stuck_high += 1;
            }
            if max < 0.5 || min > 0.2 {
                never_high += 1;
            }
        }
        assert_eq!(stuck_high, 0, "有 {stuck_high} 根柱子均值长期高于 50%");
        assert!(
            never_high <= BANDS / 4,
            "有 {never_high} 根柱子没有完整上下摆动"
        );

        // 最低高度：播放中每根柱子都不空档（MIN_BAR 地板经包络后仍在），且至少 1 格。
        let min_all = hist
            .iter()
            .flat_map(|r| r.iter().copied())
            .fold(1.0f32, f32::min);
        assert!(
            min_all >= MIN_BAR * 0.9,
            "播放中不允许空柱，最低值 {min_all} 低于地板 {MIN_BAR}"
        );
        // 运动幅度：逐帧变化应比较克制（不会一帧跨半屏），接近参考的平滑度。
        let cells = 17.0f32; // 104px 条带的一格
        let mut deltas: Vec<f32> = Vec::new();
        for b in 0..BANDS {
            for w in hist.windows(2) {
                let d = (w[1][b] - w[0][b]).abs() * cells;
                if d > 0.05 {
                    deltas.push(d);
                }
            }
        }
        deltas.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mean_d = deltas.iter().sum::<f32>() / deltas.len() as f32;
        let p90 = deltas[deltas.len() * 9 / 10];
        assert!(mean_d < 0.6, "逐帧摆幅过大（不够平顺）：{mean_d} 格");
        assert!(p90 < 1.5, "p90 逐帧摆幅过大：{p90} 格");
    }

    #[test]
    fn styles_roundtrip() {
        for s in VisualizerStyle::ALL {
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(serde_json::from_str::<VisualizerStyle>(&json).unwrap(), s);
        }
    }
}
