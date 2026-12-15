//! Audio engine độc lập: mic → DeepFilterNet → nhiều cổng; cấu hình riêng với DPI.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig};
use crossbeam_queue::ArrayQueue;
use serde::{Deserialize, Serialize};

pub const SR: u32 = 48_000;
const FRAME: usize = 480;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicPreset {
    #[default]
    Balanced,
    Keyboard,
    Quiet,
    Noisy,
}

impl MicPreset {
    pub fn name(self) -> &'static str {
        match self {
            Self::Balanced => "Cân bằng",
            Self::Keyboard => "Bàn phím cơ",
            Self::Quiet => "Phòng yên",
            Self::Noisy => "Phòng ồn",
        }
    }

    pub fn strength(self) -> f32 {
        match self {
            Self::Balanced => 0.95,
            Self::Keyboard | Self::Noisy => 1.0,
            Self::Quiet => 0.75,
        }
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Self::Balanced => 0,
            Self::Keyboard => 1,
            Self::Quiet => 2,
            Self::Noisy => 3,
        }
    }

    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Keyboard,
            2 => Self::Quiet,
            3 => Self::Noisy,
            _ => Self::Balanced,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NoiseGate {
    Off,
    Light,
    #[default]
    Medium,
    Strong,
}

impl NoiseGate {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "Tắt",
            Self::Light => "Nhẹ",
            Self::Medium => "Vừa (Khuyên dùng)",
            Self::Strong => "Mạnh",
        }
    }

    pub fn threshold(self) -> f32 {
        match self {
            Self::Off => 0.0,
            Self::Light => 0.0025,
            Self::Medium => 0.005,
            Self::Strong => 0.010,
        }
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Light => 1,
            Self::Medium => 2,
            Self::Strong => 3,
        }
    }

    pub fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::Off,
            1 => Self::Light,
            3 => Self::Strong,
            _ => Self::Medium,
        }
    }
}

pub(crate) fn atten_lim_db(preset: MicPreset) -> f32 {
    let strength = preset.strength();
    if strength >= 0.99999 {
        100.0
    } else {
        (-20.0 * (1.0 - strength).log10()).clamp(0.01, 100.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    pub microphone: String,
    pub mic_outputs: Vec<String>,
    pub speaker_source: String,
    pub speaker_outputs: Vec<String>,
    pub preset: MicPreset,
    pub mic_gain_pct: u32,
    pub noise_gate: NoiseGate,
    pub speaker_gain_pct: u32,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            microphone: String::new(),
            mic_outputs: vec![String::new()],
            speaker_source: String::new(),
            speaker_outputs: Vec::new(),
            preset: MicPreset::Balanced,
            mic_gain_pct: 100,
            noise_gate: NoiseGate::Medium,
            speaker_gain_pct: 100,
        }
    }
}

impl AudioSettings {
    fn path() -> Option<std::path::PathBuf> {
        std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .map(|p| p.join("TRUONGPHATTOOL").join("audio.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| serde_json::from_str::<Self>(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(text) = serde_json::to_string_pretty(self) {
            let _ = std::fs::write(path, text);
        }
    }
}

pub struct AudioMeters {
    pub mic_in_db: AtomicU32,
    pub mic_out_db: AtomicU32,
    /// 0=nạp model, 1=DeepFilterNet sẵn sàng, 2=không tải được (đang passthrough).
    pub denoise_state: AtomicU32,
    pub preset_id: AtomicU32,
    pub gain_pct: AtomicU32,
    pub gate_mode: AtomicU32,
    /// 0=Healthy, 1=ReconnectingMic, 2=ReconnectingSink, 3=Failed.
    pub health: AtomicU32,
}

impl Default for AudioMeters {
    fn default() -> Self {
        Self {
            mic_in_db: AtomicU32::new((-90.0_f32).to_bits()),
            mic_out_db: AtomicU32::new((-90.0_f32).to_bits()),
            denoise_state: AtomicU32::new(0),
            preset_id: AtomicU32::new(MicPreset::Balanced.as_u32()),
            gain_pct: AtomicU32::new(100),
            gate_mode: AtomicU32::new(NoiseGate::Medium.as_u32()),
            health: AtomicU32::new(0),
        }
    }
}

impl AudioMeters {
    pub fn mic_levels(&self) -> (f32, f32) {
        (
            f32::from_bits(self.mic_in_db.load(Ordering::Relaxed)),
            f32::from_bits(self.mic_out_db.load(Ordering::Relaxed)),
        )
    }

    pub fn health_state(&self) -> u32 {
        self.health.load(Ordering::Relaxed)
    }

    pub fn set_preset(&self, preset: MicPreset) {
        self.preset_id.store(preset.as_u32(), Ordering::Relaxed);
    }

    pub fn set_gain_pct(&self, pct: u32) {
        self.gain_pct.store(pct.clamp(50, 200), Ordering::Relaxed);
    }

    pub fn set_gate(&self, gate: NoiseGate) {
        self.gate_mode.store(gate.as_u32(), Ordering::Relaxed);
    }

    fn reset_levels_to_silence(&self) {
        let floor = (-90.0_f32).to_bits();
        self.mic_in_db.store(floor, Ordering::Relaxed);
        self.mic_out_db.store(floor, Ordering::Relaxed);
    }
}

pub fn devices() -> (Vec<String>, Vec<String>, String, String) {
    let host = cpal::default_host();
    let inputs = host
        .input_devices()
        .map(|devices| devices.map(|d| d.to_string()).collect())
        .unwrap_or_default();
    let outputs = host
        .output_devices()
        .map(|devices| devices.map(|d| d.to_string()).collect())
        .unwrap_or_default();
    let default_input = host
        .default_input_device()
        .map(|d| d.to_string())
        .unwrap_or_default();
    let default_output = host
        .default_output_device()
        .map(|d| d.to_string())
        .unwrap_or_default();
    (inputs, outputs, default_input, default_output)
}

#[inline]
pub(crate) fn sanitize_sample(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn flush_denormal(x: f32) -> f32 {
    if !x.is_finite() || x.abs() < 1e-20 {
        0.0
    } else {
        x
    }
}

/// Normalizes Windows PnP numbered device names such as
/// `Microphone (2- UGREEN USB MIC-CM769)` and `Microphone (UGREEN USB MIC-CM769)`
/// to the same lowercase key while keeping distinct endpoints (e.g. `CABLE Input`
/// vs `CABLE Output`) separate.
pub(crate) fn normalize_device_key(name: &str) -> String {
    let collapsed: String = name
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    if collapsed.is_empty() {
        return collapsed;
    }

    let bytes = collapsed.as_bytes();
    let mut out = String::with_capacity(collapsed.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let can_strip_prefix = i == 0 || bytes[i - 1] == b'(';
        if can_strip_prefix {
            let mut j = i;
            if i > 0 && bytes[i - 1] == b'(' && j < bytes.len() && bytes[j] == b' ' {
                j += 1;
            }
            let digit_start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > digit_start {
                let mut k = j;
                if k < bytes.len() && bytes[k] == b' ' {
                    k += 1;
                }
                if k < bytes.len() && bytes[k] == b'-' {
                    k += 1;
                    if k < bytes.len() && bytes[k] == b' ' {
                        k += 1;
                        if k < bytes.len() && bytes[k] != b')' {
                            i = k;
                            continue;
                        }
                    }
                }
            }
        }
        let ch = collapsed[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out.trim().to_string()
}

fn cable_direction_tag(key: &str) -> Option<bool> {
    if key.contains("cable input") || key.contains("cable in ") || key.starts_with("cable in(") {
        Some(true)
    } else if key.contains("cable output")
        || key.contains("cable out ")
        || key.starts_with("cable out(")
    {
        Some(false)
    } else {
        None
    }
}

fn is_cable_like(key: &str) -> bool {
    key.contains("vb-audio")
        || key.contains("cable input")
        || key.contains("cable output")
        || key.contains("cable in")
        || key.contains("cable out")
        || key.contains("cable-")
}

fn crosses_cable_endpoints(want_key: &str, got_key: &str) -> bool {
    if !is_cable_like(want_key) && !is_cable_like(got_key) {
        return false;
    }
    match (cable_direction_tag(want_key), cable_direction_tag(got_key)) {
        (Some(a), Some(b)) if a == b => {}
        _ => return true,
    }
    for marker in ["16ch", "cable-a", "cable-b", "cable-c", "cable-d"] {
        if want_key.contains(marker) != got_key.contains(marker) {
            return true;
        }
    }
    false
}

fn pick_matching_device_index(candidates: &[&str], target: &str) -> Option<usize> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(idx) = candidates.iter().position(|c| *c == target) {
        return Some(idx);
    }
    let want_lower = trimmed.to_lowercase();
    if let Some(idx) = candidates
        .iter()
        .position(|c| c.trim().to_lowercase() == want_lower)
    {
        return Some(idx);
    }
    let want_key = normalize_device_key(trimmed);
    if want_key.is_empty() {
        return None;
    }
    if let Some(idx) = candidates
        .iter()
        .position(|c| normalize_device_key(c) == want_key)
    {
        return Some(idx);
    }
    if want_key.len() < 4 {
        return None;
    }
    candidates.iter().position(|c| {
        let got_key = normalize_device_key(c);
        !got_key.is_empty()
            && !crosses_cable_endpoints(&want_key, &got_key)
            && (got_key.contains(&want_key) || want_key.contains(&got_key))
    })
}

fn sink_max_depth(rate: u32) -> usize {
    (rate as usize * 100 / 1000).max(FRAME * 2)
}

fn sink_heal_cooldown(heal_fails: u32) -> Duration {
    if heal_fails >= 5 {
        Duration::from_millis(2500)
    } else {
        Duration::from_millis(400)
    }
}

fn reconnect_backoff_ms(fails: u32) -> u64 {
    const BACKOFFS_MS: [u64; 4] = [250, 500, 1_000, 2_000];
    BACKOFFS_MS[(fails as usize).min(BACKOFFS_MS.len() - 1)]
}

fn sleep_interruptible(stop_a: &AtomicBool, stop_b: Option<&AtomicBool>, dur: Duration) {
    let deadline = Instant::now() + dur;
    while !stop_a.load(Ordering::Relaxed) && !stop_b.is_some_and(|b| b.load(Ordering::Relaxed)) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::park_timeout((deadline - now).min(Duration::from_millis(50)));
    }
}

const RPC_E_CHANGED_MODE_HR: i32 = 0x8001_0106_u32 as i32;

/// Classifies `CoInitializeEx(COINIT_MULTITHREADED)` HRESULT:
/// `S_OK` / `S_FALSE` require `CoUninitialize` (`Ok(true)`), `RPC_E_CHANGED_MODE`
/// is usable without `CoUninitialize` (`Ok(false)`), negative others are errors.
pub(crate) fn classify_com_init(hr: i32) -> std::result::Result<bool, u32> {
    if hr >= 0 {
        Ok(true)
    } else if hr == RPC_E_CHANGED_MODE_HR {
        Ok(false)
    } else {
        Err(hr as u32)
    }
}

struct Resampler {
    base_step: f64,
    trim: f64,
    pos: f64,
    last: f32,
}

impl Resampler {
    fn new(source_rate: u32, dest_rate: u32) -> Self {
        Self {
            base_step: f64::from(source_rate.max(1)) / f64::from(dest_rate.max(1)),
            trim: 0.0,
            pos: 0.0,
            last: 0.0,
        }
    }

    fn set_trim(&mut self, trim: f64) {
        if trim.is_finite() {
            self.trim = trim.clamp(-0.002, 0.002);
        }
    }

    fn step(&self) -> f64 {
        self.base_step * (1.0 + self.trim)
    }

    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if !self.pos.is_finite() {
            self.pos = 0.0;
        }
        if !self.last.is_finite() {
            self.last = 0.0;
        }
        let step = self.step();
        if !step.is_finite() || step <= 0.0 {
            return;
        }
        if self.pos == 0.0 && (step - 1.0).abs() < 1e-12 {
            output.extend(input.iter().copied().map(sanitize_sample));
            self.last = sanitize_sample(input[input.len() - 1]);
            return;
        }
        let mut pos = self.pos;
        let first = sanitize_sample(input[0]);
        // Defer the fractional sample across a block boundary until its
        // right-hand neighbour is available, even when clock trim changes.
        while pos < 0.0 {
            output.push(sanitize_sample(
                self.last + (first - self.last) * (1.0 + pos) as f32,
            ));
            pos += step;
        }
        while pos <= (input.len() - 1) as f64 {
            let i = pos as usize;
            let frac = (pos - i as f64) as f32;
            let a = sanitize_sample(input[i]);
            let b = input.get(i + 1).copied().map(sanitize_sample).unwrap_or(a);
            output.push(sanitize_sample(a + (b - a) * frac));
            pos += step;
        }
        self.pos = pos - input.len() as f64;
        self.last = sanitize_sample(input[input.len() - 1]);
    }
}

struct OutputSink {
    name: String,
    stream: Option<Stream>,
    broken: Arc<AtomicBool>,
    last_heal: Option<Instant>,
    heal_fails: u32,
    queue: Arc<ArrayQueue<f32>>,
    resampler: Resampler,
    target_depth: usize,
    max_depth: usize,
    scratch: Vec<f32>,
}

impl OutputSink {
    fn from_opened(opened: OpenOutput) -> Self {
        let max_depth = sink_max_depth(opened.rate);
        Self {
            name: opened.name,
            stream: Some(opened.stream),
            broken: opened.broken,
            last_heal: None,
            heal_fails: 0,
            queue: opened.queue,
            resampler: Resampler::new(SR, opened.rate),
            target_depth: (opened.rate as usize * 25 / 1000).max(1),
            max_depth,
            scratch: Vec::with_capacity(1024),
        }
    }

    fn send(&mut self, frame: &[f32]) {
        // Nudge the resampling ratio to follow independent hardware clocks;
        // this keeps output queues around 25 ms rather than slowly drifting.
        let target = self.target_depth.max(1) as f32;
        let depth_error = (self.queue.len() as f32 - target) / target;
        let wanted = f64::from((depth_error * 0.0005).clamp(-0.001, 0.001));
        self.resampler.set_trim(self.resampler.trim * 0.98 + wanted * 0.02);
        self.scratch.clear();
        self.resampler.process(frame, &mut self.scratch);

        let max_depth = self.max_depth.max(1);
        let start = self.scratch.len().saturating_sub(max_depth);
        let tail = &self.scratch[start..];
        while self.queue.len().saturating_add(tail.len()) > max_depth {
            if self.queue.pop().is_none() {
                break;
            }
        }
        for &sample in tail {
            let _ = self.queue.force_push(sanitize_sample(sample));
        }
    }

    fn try_heal(&mut self) {
        let cooldown = sink_heal_cooldown(self.heal_fails);
        if !self.broken.load(Ordering::Relaxed)
            || self.last_heal.is_some_and(|t| t.elapsed() < cooldown)
        {
            return;
        }
        self.last_heal = Some(Instant::now());
        self.stream.take();
        let host = cpal::default_host();
        match open_output(&host, &self.name) {
            Ok(reopened) => {
                reopened.broken.store(false, Ordering::Relaxed);
                self.queue = reopened.queue;
                self.broken = reopened.broken;
                self.resampler = Resampler::new(SR, reopened.rate);
                self.target_depth = (reopened.rate as usize * 25 / 1000).max(1);
                self.max_depth = sink_max_depth(reopened.rate);
                self.heal_fails = 0;
                self.stream = Some(reopened.stream);
                crate::elevate::log(&format!(
                    "mic sink healed: \"{}\" @ {} Hz",
                    self.name, reopened.rate
                ));
            }
            Err(err) => {
                self.heal_fails = self.heal_fails.saturating_add(1);
                if self.heal_fails <= 5 || self.heal_fails % 10 == 0 {
                    crate::elevate::log(&format!(
                        "mic sink heal {} failed ({}): {err:#}",
                        self.heal_fails, self.name
                    ));
                }
                if self.heal_fails == 5 {
                    crate::diagnostics::OUT_ERROR.store(true, Ordering::Relaxed);
                }
            }
        }
    }
}

struct OpenOutput {
    name: String,
    stream: Stream,
    broken: Arc<AtomicBool>,
    queue: Arc<ArrayQueue<f32>>,
    rate: u32,
}

struct ComMtaGuard(bool);

impl Drop for ComMtaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

/// Ensures Windows CapabilityAccessManager, AppPrivacy policy, and camsvc allow desktop apps
/// like TRUONGPHATDPI to open the microphone cleanly without E_ACCESSDENIED (0x80070005).
pub(crate) fn ensure_windows_mic_access() {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};
    use winreg::RegKey;

    let allow_consent = |root: &RegKey, path: &str| {
        if let Ok((k, _)) = root.create_subkey(path) {
            let cur = k.get_value::<String, _>("Value").unwrap_or_default();
            if cur.trim().is_empty() || cur.eq_ignore_ascii_case("Deny") {
                let _ = k.set_value("Value", &"Allow");
            }
        }
    };

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    allow_consent(
        &hkcu,
        r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone",
    );
    allow_consent(
        &hkcu,
        r"Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged",
    );

    if crate::elevate::is_admin() {
        let hklm = RegKey::predef(HKEY_LOCAL_MACHINE);
        allow_consent(
            &hklm,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone",
        );
        allow_consent(
            &hklm,
            r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone\NonPackaged",
        );
        if let Ok(pol) = hklm.open_subkey_with_flags(
            r"SOFTWARE\Policies\Microsoft\Windows\AppPrivacy",
            KEY_READ | KEY_WRITE,
        ) {
            if let Ok(v) = pol.get_value::<u32, _>("LetAppsAccessMicrophone") {
                if v != 1 {
                    let _ = pol.delete_value("LetAppsAccessMicrophone");
                }
            }
            let _ = pol.delete_value("LetAppsAccessMicrophone_ForceDenyTheseApps");
        }
        if let Ok(svc) = hklm.open_subkey_with_flags(
            r"SYSTEM\CurrentControlSet\Services\camsvc",
            KEY_READ | KEY_WRITE,
        ) {
            if svc.get_value::<u32, _>("Start").ok() == Some(4) {
                let _ = svc.set_value("Start", &3u32);
            }
        }
    }
}

pub(crate) fn is_user_or_exclusive_audio_err(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    [
        "chưa chọn",
        "chọn ít nhất",
        "chọn mic trước",
        "trùng thiết bị",
        "trùng chính loa",
        "vòng lặp",
        "chiếm độc quyền",
        "đã bị rút",
        "không tìm thấy mic",
        "không thấy thiết bị",
        "-2147024891",
        "0x80070005",
        "access is denied",
        "0x8889000a",
        "8889000a",
        "-2004287478",
        "device_in_use",
        "0x88890004",
        "88890004",
        "-2004287484",
        "device_invalidated",
    ]
    .iter()
    .any(|pat| low.contains(pat))
}

pub(crate) fn explain_mic_open_error(mic_name: &str, raw: &str) -> String {
    let low = raw.to_ascii_lowercase();
    if [
        "-2147024891",
        "0x80070005",
        "access is denied",
        "0x8889000a",
        "8889000a",
        "-2004287478",
        "device_in_use",
    ]
    .iter()
    .any(|p| low.contains(p))
    {
        return format!(
            "Không mở được mic \"{mic_name}\": Thiết bị đang bị ứng dụng khác (như TikTok LIVE Studio / Discord / OBS) chiếm độc quyền hoặc Windows khoá quyền Micro. Hãy đổi Mic trong TikTok LIVE Studio sang \"CABLE Output\" trước (hoặc bỏ tích 'Exclusive Mode' trong Sound -> Recording -> Properties -> Advanced), rồi bấm Bắt đầu mic lại."
        );
    }
    if low.contains("0x88890004")
        || low.contains("88890004")
        || low.contains("-2004287484")
        || low.contains("device_invalidated")
        || low.contains("không thấy")
        || low.contains("devicenotavailable")
    {
        return format!(
            "Không tìm thấy mic \"{mic_name}\" (đã bị rút hoặc tắt trong Sound). Hãy cắm lại mic rồi bấm Làm mới thiết bị."
        );
    }
    if low.contains("0x88890010") || low.contains("88890010") || low.contains("-2004287472") {
        return "Dịch vụ Windows Audio (Audiosrv) chưa chạy hoặc vừa bị khởi động lại. Hãy thử bấm Bắt đầu mic lại."
            .into();
    }
    if low.contains("0x88890008")
        || low.contains("88890008")
        || low.contains("-2004287480")
        || low.contains("unsupportedconfig")
        || low.contains("chưa hỗ trợ")
    {
        return format!(
            "Định dạng âm thanh của mic \"{mic_name}\" không tương thích. Hãy mở Sound -> Recording -> Properties -> Advanced và chọn 48000 Hz (16-bit hoặc 24-bit)."
        );
    }
    format!("Mở mic \"{mic_name}\": {raw}")
}

#[allow(dead_code)]
pub(crate) fn decode_mono_frame(
    bytes: &[u8],
    channels: usize,
    bits: u16,
    is_float: bool,
) -> Option<f32> {
    decode_mono_frame_valid(bytes, channels, bits, bits, is_float)
}

pub(crate) fn decode_mono_frame_valid(
    bytes: &[u8],
    channels: usize,
    bits: u16,
    valid_bits: u16,
    is_float: bool,
) -> Option<f32> {
    let bps = usize::from(bits / 8);
    if channels == 0 || bps == 0 || bits % 8 != 0 || bytes.len() < channels * bps {
        return None;
    }
    let valid = if valid_bits == 0 || valid_bits > bits {
        bits
    } else {
        valid_bits
    };
    let mut sum = 0.0_f32;
    for ch in 0..channels {
        let chunk = &bytes[ch * bps..(ch + 1) * bps];
        let val = if is_float && bits == 32 && chunk.len() >= 4 {
            f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
        } else if is_float && bits == 64 && chunk.len() >= 8 {
            f64::from_le_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]) as f32
        } else if !is_float && bits == 16 && chunk.len() >= 2 {
            let raw = i16::from_le_bytes([chunk[0], chunk[1]]);
            if valid < 16 {
                let shift = 16 - valid;
                let scale = f32::from(1u16 << (valid - 1));
                f32::from(raw >> shift) / scale
            } else {
                f32::from(raw) / 32768.0
            }
        } else if !is_float && bits == 24 && chunk.len() >= 3 {
            let raw = ((i32::from(chunk[2] as i8)) << 16)
                | (i32::from(chunk[1]) << 8)
                | i32::from(chunk[0]);
            if valid < 24 {
                let shift = 24 - valid;
                let scale = (1u32 << (valid - 1)) as f32;
                (raw >> shift) as f32 / scale
            } else {
                raw as f32 / 8_388_608.0
            }
        } else if !is_float && bits == 32 && chunk.len() >= 4 {
            let raw = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if valid < 32 {
                // WASAPI WAVE_FORMAT_EXTENSIBLE left-justifies valid bits in 32-bit containers.
                let shift = 32 - valid;
                let scale = f64::from(1u32 << (valid - 1));
                (f64::from(raw >> shift) / scale) as f32
            } else {
                (f64::from(raw) / 2_147_483_648.0) as f32
            }
        } else if !is_float && bits == 8 {
            (f32::from(chunk[0]) - 128.0) / 128.0
        } else {
            return None;
        };
        sum += sanitize_sample(val);
    }
    Some(sanitize_sample(sum / channels as f32))
}

struct OpenedWasapiMic {
    client: wasapi::AudioClient,
    capture: wasapi::AudioCaptureClient,
    event: Option<wasapi::Handle>,
    rate: u32,
    channels: usize,
    bits: u16,
    valid_bits: u16,
    align: usize,
    is_float: bool,
    tier: u8,
}

fn find_wasapi_capture_device(
    devices: &wasapi::DeviceCollection,
    name: &str,
) -> Result<wasapi::Device, String> {
    if name.trim().is_empty() {
        return Err(format!("Không thấy thiết bị \"{name}\""));
    }
    if let Ok(dev) = devices.get_device_with_name(name) {
        return Ok(dev);
    }
    let count = devices
        .get_nbr_devices()
        .map_err(|e| format!("Không đếm được mic: {e}"))?;
    let mut indexed = Vec::new();
    for i in 0..count {
        let Ok(dev) = devices.get_device_at_index(i) else {
            continue;
        };
        let Ok(friendly) = dev.get_friendlyname() else {
            continue;
        };
        indexed.push((dev, friendly));
    }
    let names: Vec<&str> = indexed.iter().map(|(_, s)| s.as_str()).collect();
    if let Some(idx) = pick_matching_device_index(&names, name) {
        return Ok(indexed.swap_remove(idx).0);
    }
    Err(format!("Không thấy thiết bị \"{name}\""))
}

fn format_info(fmt: &wasapi::WaveFormat) -> Result<(u32, usize, u16, u16, usize, bool), String> {
    let rate = fmt.get_samplespersec();
    if rate == 0 {
        return Err("Tần số mẫu mic không hợp lệ (0 Hz)".into());
    }
    let channels = usize::from(fmt.get_nchannels()).max(1);
    let bits = fmt.get_bitspersample();
    if bits == 0 || bits % 8 != 0 {
        return Err(format!("Độ sâu bit mic không hợp lệ ({bits}-bit)"));
    }
    let raw_valid = fmt.get_validbitspersample();
    let valid_bits = if raw_valid == 0 || raw_valid > bits {
        bits
    } else {
        raw_valid
    };
    let align = (fmt.get_blockalign() as usize).max(channels * usize::from(bits / 8).max(1));
    let sub = fmt
        .get_subformat()
        .map_err(|e| format!("Đọc kiểu mẫu mic lỗi: {e}"))?;
    let is_float = match sub {
        wasapi::SampleType::Float if matches!(bits, 32 | 64) => true,
        wasapi::SampleType::Int if matches!(bits, 8 | 16 | 24 | 32) && valid_bits >= 8 => false,
        other => {
            return Err(format!(
                "Định dạng mic {other:?}/{valid_bits}({bits})-bit chưa hỗ trợ"
            ))
        }
    };
    Ok((rate, channels, bits, valid_bits, align, is_float))
}

fn try_open_wasapi_mic_once(mic_name: &str) -> Result<OpenedWasapiMic, String> {
    use wasapi::{DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

    let enumerator = DeviceEnumerator::new().map_err(|e| format!("WASAPI: {e}"))?;
    let devices = enumerator
        .get_device_collection(Direction::Capture)
        .map_err(|e| format!("Liệt kê mic WASAPI: {e}"))?;
    let device = find_wasapi_capture_device(&devices, mic_name)?;

    let probe = device
        .get_iaudioclient()
        .map_err(|e| format!("Kích hoạt IAudioClient: {e}"))?;
    let mix = probe
        .get_mixformat()
        .map_err(|e| format!("Đọc mix format mic: {e}"))?;
    let (def_period, min_period) = probe.get_device_period().unwrap_or((100_000, 100_000));
    let hns = def_period.max(min_period).max(200_000);
    drop(probe);

    let mix_channels = usize::from(mix.get_nchannels()).max(1);
    let mut last_err = String::new();
    let mut sticky_err: Option<String> = None;
    let mut record_err = |msg: String| {
        if sticky_err.is_none() && is_user_or_exclusive_audio_err(&msg) {
            sticky_err = Some(msg.clone());
        }
        last_err = msg;
    };

    // Tầng 1: MixFormat gốc + PollingShared.
    if let Ok((rate, channels, bits, valid_bits, align, is_float)) = format_info(&mix) {
        if let Ok(mut client) = device.get_iaudioclient() {
            let mode = StreamMode::PollingShared {
                autoconvert: false,
                buffer_duration_hns: hns,
            };
            match client.initialize_client(&mix, Direction::Capture, mode, None) {
                Ok(()) => {
                    if let Ok(capture) = client.get_audiocaptureclient() {
                        return Ok(OpenedWasapiMic {
                            client,
                            capture,
                            event: None,
                            rate,
                            channels,
                            bits,
                            valid_bits,
                            align,
                            is_float,
                            tier: 1,
                        });
                    }
                }
                Err(e) => record_err(format!("T1 polling native: {e}")),
            }
        }
    }

    // Tầng 2: AutoconvertPCM qua 48kHz, 44.1kHz (DAC), và 16kHz (Bluetooth HFP).
    let mut t2_specs: Vec<(u32, usize, SampleType, usize)> = Vec::new();
    let mut push_spec = |rate: u32, ch: usize, st: SampleType, bits: usize| {
        let ch = ch.max(1);
        let key_st = matches!(st, SampleType::Float);
        if !t2_specs
            .iter()
            .any(|&(r, c, s, b)| r == rate && c == ch && matches!(s, SampleType::Float) == key_st && b == bits)
        {
            t2_specs.push((rate, ch, st, bits));
        }
    };
    for rate in [SR, 44_100] {
        push_spec(rate, mix_channels, SampleType::Float, 32);
        if mix_channels > 2 {
            push_spec(rate, 2, SampleType::Float, 32);
        }
        push_spec(rate, 1, SampleType::Float, 32);
    }
    push_spec(16_000, 1, SampleType::Float, 32);
    push_spec(16_000, mix_channels, SampleType::Float, 32);
    push_spec(SR, 1, SampleType::Int, 16);
    push_spec(44_100, 1, SampleType::Int, 16);
    push_spec(16_000, 1, SampleType::Int, 16);

    for (rate, ch, st, bits) in t2_specs {
        if let Ok(mut client) = device.get_iaudioclient() {
            let fmt = WaveFormat::new(bits, bits, st, rate as usize, ch, None);
            let mode = StreamMode::PollingShared {
                autoconvert: true,
                buffer_duration_hns: 200_000,
            };
            match client.initialize_client(&fmt, Direction::Capture, mode, None) {
                Ok(()) => {
                    if let Ok((r, channels, b, valid_bits, align, is_float)) = format_info(&fmt) {
                        if let Ok(capture) = client.get_audiocaptureclient() {
                            return Ok(OpenedWasapiMic {
                                client,
                                capture,
                                event: None,
                                rate: r,
                                channels,
                                bits: b,
                                valid_bits,
                                align,
                                is_float,
                                tier: 2,
                            });
                        }
                    }
                }
                Err(e) => record_err(format!("T2 polling {st:?}/{bits}/{rate}Hz/{ch}ch: {e}")),
            }
        }
    }

    // Tầng 3: EventsShared với MixFormat gốc, sau đó EventsShared autoconvert.
    if let Ok((rate, channels, bits, valid_bits, align, is_float)) = format_info(&mix) {
        if let Ok(mut client) = device.get_iaudioclient() {
            let mode = StreamMode::EventsShared {
                autoconvert: false,
                buffer_duration_hns: 0,
            };
            match client.initialize_client(&mix, Direction::Capture, mode, None) {
                Ok(()) => {
                    if let (Ok(ev), Ok(capture)) =
                        (client.set_get_eventhandle(), client.get_audiocaptureclient())
                    {
                        return Ok(OpenedWasapiMic {
                            client,
                            capture,
                            event: Some(ev),
                            rate,
                            channels,
                            bits,
                            valid_bits,
                            align,
                            is_float,
                            tier: 3,
                        });
                    }
                }
                Err(e) => record_err(format!("T3 events native: {e}")),
            }
        }
    }
    for rate in [SR, 44_100, 16_000] {
        if let Ok(mut client) = device.get_iaudioclient() {
            let fmt = WaveFormat::new(32, 32, SampleType::Float, rate as usize, 1, None);
            let mode = StreamMode::EventsShared {
                autoconvert: true,
                buffer_duration_hns: 0,
            };
            match client.initialize_client(&fmt, Direction::Capture, mode, None) {
                Ok(()) => {
                    if let (
                        Ok((r, channels, bits, valid_bits, align, is_float)),
                        Ok(ev),
                        Ok(capture),
                    ) = (
                        format_info(&fmt),
                        client.set_get_eventhandle(),
                        client.get_audiocaptureclient(),
                    ) {
                        return Ok(OpenedWasapiMic {
                            client,
                            capture,
                            event: Some(ev),
                            rate: r,
                            channels,
                            bits,
                            valid_bits,
                            align,
                            is_float,
                            tier: 3,
                        });
                    }
                }
                Err(e) => record_err(format!("T3 events f32/{rate}Hz/1ch: {e}")),
            }
        }
    }

    Err(sticky_err.unwrap_or_else(|| {
        if last_err.is_empty() {
            "Không khởi tạo được IAudioClient cho mic".into()
        } else {
            last_err
        }
    }))
}

fn open_wasapi_with_retries(
    mic_name: &str,
    attempts: usize,
    delay: Duration,
    stop_a: &AtomicBool,
    stop_b: Option<&AtomicBool>,
) -> Result<OpenedWasapiMic, String> {
    let mut last_err = String::new();
    for i in 0..attempts {
        if stop_a.load(Ordering::Relaxed) || stop_b.is_some_and(|b| b.load(Ordering::Relaxed)) {
            return Err("Đã dừng thu mic".into());
        }
        match try_open_wasapi_mic_once(mic_name) {
            Ok(opened) => return Ok(opened),
            Err(e) => {
                last_err = e;
                if i + 1 < attempts {
                    sleep_interruptible(stop_a, stop_b, delay);
                }
            }
        }
    }
    Err(last_err)
}

struct CaptureObserver {
    meters: Arc<AudioMeters>,
    reconnecting: Arc<AtomicBool>,
    capture_dead: Arc<AtomicBool>,
    error_detail: Arc<std::sync::Mutex<Option<String>>>,
}

impl CaptureObserver {
    fn set_reconnecting(&self, reconnecting: bool) {
        self.reconnecting.store(reconnecting, Ordering::Relaxed);
        if reconnecting {
            self.meters.health.store(1, Ordering::Relaxed);
            self.meters.reset_levels_to_silence();
        } else {
            let _ = self
                .meters
                .health
                .compare_exchange(1, 0, Ordering::Relaxed, Ordering::Relaxed);
        }
    }

    fn set_error(&self, msg: String) {
        if let Ok(mut slot) = self.error_detail.lock() {
            *slot = Some(msg);
        }
    }
}

struct CaptureAliveGuard<'a> {
    stop_a: &'a AtomicBool,
    stop_b: Option<&'a AtomicBool>,
    observer: Option<&'a CaptureObserver>,
}

impl Drop for CaptureAliveGuard<'_> {
    fn drop(&mut self) {
        let stopped = self.stop_a.load(Ordering::Relaxed)
            || self.stop_b.is_some_and(|b| b.load(Ordering::Relaxed));
        if !stopped {
            if let Some(obs) = self.observer {
                obs.capture_dead.store(true, Ordering::Relaxed);
                obs.meters.health.store(3, Ordering::Relaxed);
            }
        }
    }
}

pub(crate) struct MicCaptureHandle {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    pub input_rate: u32,
}

impl MicCaptureHandle {
    pub(crate) fn stop_async(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(ref w) = self.worker {
            w.thread().unpark();
        }
        let worker = self.worker.take();
        let Some(w) = worker else {
            return;
        };
        let _ = thread::Builder::new()
            .name("tpdpi-mic-stop".into())
            .spawn(move || {
                let _ = w.join();
            });
    }
}

impl Drop for MicCaptureHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(ref w) = self.worker {
            w.thread().unpark();
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

fn try_open_cpal_mic(
    mic_name: &str,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
    fixed_rate: Option<u32>,
) -> Result<(Stream, u32)> {
    let host = cpal::default_host();
    let mic = find_device(&host, mic_name, true)?;
    let default_res = mic.default_input_config();
    let configs = collect_stream_configs(
        default_res.as_ref().ok().copied(),
        mic.supported_input_configs().ok().into_iter().flatten(),
        true,
    );
    if configs.is_empty() {
        let base_err = default_res
            .err()
            .map(|e| format!("{e}"))
            .unwrap_or_else(|| "Không có cấu hình thu âm hợp lệ".into());
        anyhow::bail!("Đọc định dạng mic \"{mic_name}\": {base_err}");
    }

    let mut last_err = String::new();
    for cfg in configs {
        let input_rate = cfg.sample_rate();
        let stream_config = StreamConfig {
            channels: cfg.channels(),
            sample_rate: input_rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let resample_to = fixed_rate.filter(|&r| r != input_rate);
        match build_input_for_format(
            &mic,
            &stream_config,
            cfg.sample_format(),
            Arc::clone(&queue),
            Arc::clone(&broken),
            resample_to,
        ) {
            Ok(stream) => match stream.play() {
                Ok(()) => return Ok((stream, fixed_rate.unwrap_or(input_rate))),
                Err(e) => last_err = format!("Bắt đầu CPAL mic: {e}"),
            },
            Err(e) => last_err = format!("{e:#}"),
        }
    }
    anyhow::bail!("{last_err}")
}

fn spawn_cpal_supervisor(
    mic_name: String,
    queue: Arc<ArrayQueue<f32>>,
    worker_stop: Arc<AtomicBool>,
    caller_stop: Arc<AtomicBool>,
    initial_stream: Stream,
    initial_broken: Arc<AtomicBool>,
    fixed_rate: u32,
    observer: Option<CaptureObserver>,
) -> Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("tpdpi-mic-cpal".into())
        .spawn(move || {
            let need_uninit = classify_com_init(wasapi::initialize_mta().0).unwrap_or(false);
            let _com = ComMtaGuard(need_uninit);
            let combined_stop = AtomicBool::new(false);
            let _guard = CaptureAliveGuard {
                stop_a: &combined_stop,
                stop_b: None,
                observer: observer.as_ref(),
            };
            let mut stream = Some(initial_stream);
            let mut broken = initial_broken;
            let mut reconnect_fails = 0u32;

            while !worker_stop.load(Ordering::Relaxed) && !caller_stop.load(Ordering::Relaxed) {
                sleep_interruptible(&worker_stop, Some(&caller_stop), Duration::from_millis(80));
                if worker_stop.load(Ordering::Relaxed) || caller_stop.load(Ordering::Relaxed) {
                    combined_stop.store(true, Ordering::Relaxed);
                    break;
                }
                if !broken.load(Ordering::Relaxed) {
                    continue;
                }

                stream.take();
                if let Some(obs) = &observer {
                    obs.set_reconnecting(true);
                    obs.set_error(format!("Mất kết nối CPAL mic \"{mic_name}\""));
                }
                crate::elevate::log(&format!(
                    "mic: CPAL stream error, auto-reconnecting \"{mic_name}\""
                ));

                while !worker_stop.load(Ordering::Relaxed) && !caller_stop.load(Ordering::Relaxed) {
                    let delay_ms = reconnect_backoff_ms(reconnect_fails);
                    sleep_interruptible(
                        &worker_stop,
                        Some(&caller_stop),
                        Duration::from_millis(delay_ms),
                    );
                    if worker_stop.load(Ordering::Relaxed) || caller_stop.load(Ordering::Relaxed) {
                        combined_stop.store(true, Ordering::Relaxed);
                        break;
                    }
                    let next_broken = Arc::new(AtomicBool::new(false));
                    match try_open_cpal_mic(
                        &mic_name,
                        Arc::clone(&queue),
                        Arc::clone(&next_broken),
                        Some(fixed_rate),
                    ) {
                        Ok((new_stream, _)) => {
                            stream = Some(new_stream);
                            broken = next_broken;
                            reconnect_fails = 0;
                            if let Some(obs) = &observer {
                                obs.set_reconnecting(false);
                            }
                            crate::elevate::log(&format!(
                                "mic: CPAL reconnected \"{mic_name}\" @ {fixed_rate} Hz"
                            ));
                            break;
                        }
                        Err(e) => {
                            reconnect_fails = reconnect_fails.saturating_add(1);
                            if reconnect_fails == 4 {
                                crate::diagnostics::MIC_ERROR.store(true, Ordering::Relaxed);
                            }
                            if reconnect_fails <= 5 || reconnect_fails % 10 == 0 {
                                crate::elevate::log(&format!(
                                    "mic: CPAL reconnect #{reconnect_fails} failed: {e:#}"
                                ));
                            }
                        }
                    }
                }
            }
            combined_stop.store(true, Ordering::Relaxed);
            stream.take();
        })
        .context("Tạo luồng giám sát CPAL mic")
}

pub(crate) fn start_mic_capture(
    mic_name: &str,
    queue: Arc<ArrayQueue<f32>>,
    stop: Arc<AtomicBool>,
) -> Result<MicCaptureHandle> {
    start_mic_capture_inner(mic_name, queue, stop, None)
}

fn start_mic_capture_inner(
    mic_name: &str,
    queue: Arc<ArrayQueue<f32>>,
    caller_stop: Arc<AtomicBool>,
    observer: Option<CaptureObserver>,
) -> Result<MicCaptureHandle> {
    ensure_windows_mic_access();

    let worker_stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(u32, u8), String>>(1);
    let wasapi_worker = {
        let name = mic_name.to_owned();
        let queue = Arc::clone(&queue);
        let worker_stop = Arc::clone(&worker_stop);
        let caller_stop = Arc::clone(&caller_stop);
        let observer = observer.as_ref().map(|obs| CaptureObserver {
            meters: Arc::clone(&obs.meters),
            reconnecting: Arc::clone(&obs.reconnecting),
            capture_dead: Arc::clone(&obs.capture_dead),
            error_detail: Arc::clone(&obs.error_detail),
        });
        thread::Builder::new()
            .name("tpdpi-mic-wasapi".into())
            .spawn(move || {
                let mut ready_tx = Some(ready_tx);
                let need_uninit = match classify_com_init(wasapi::initialize_mta().0) {
                    Ok(need) => need,
                    Err(code) => {
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(Err(format!("COM MTA: 0x{code:08x}")));
                        }
                        return;
                    }
                };
                let _com = ComMtaGuard(need_uninit);

                let is_stopped = || {
                    worker_stop.load(Ordering::Relaxed) || caller_stop.load(Ordering::Relaxed)
                };

                let mut cap = match open_wasapi_with_retries(
                    &name,
                    4,
                    Duration::from_millis(120),
                    &worker_stop,
                    Some(&caller_stop),
                ) {
                    Ok(c) => {
                        if let Err(e) = c.client.start_stream() {
                            if let Some(tx) = ready_tx.take() {
                                let _ = tx.send(Err(format!("start_stream: {e}")));
                            }
                            return;
                        }
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(Ok((c.rate, c.tier)));
                        }
                        c
                    }
                    Err(e) => {
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(Err(e));
                        }
                        return;
                    }
                };

                let _alive_guard = CaptureAliveGuard {
                    stop_a: &worker_stop,
                    stop_b: Some(&caller_stop),
                    observer: observer.as_ref(),
                };

                crate::elevate::log(&format!(
                    "mic: WASAPI T{} started name=\"{}\" rate={} ch={} bits={}/{} float={}",
                    cap.tier, name, cap.rate, cap.channels, cap.valid_bits, cap.bits, cap.is_float
                ));

                let mut bytes: VecDeque<u8> = VecDeque::with_capacity(cap.rate as usize * cap.align);
                let mut raw_frame = vec![0u8; cap.align.max(4)];
                let mut mono_in = Vec::with_capacity(2048);
                let mut mono_48k = Vec::with_capacity(2048);
                let mut resampler = Resampler::new(cap.rate, SR);
                let mut reconnect_fails = 0u32;

                while !is_stopped() {
                    if let Some(ev) = &cap.event {
                        let _ = ev.wait_for_event(50);
                    } else {
                        thread::sleep(Duration::from_millis(5));
                    }
                    if is_stopped() {
                        break;
                    }
                    match cap.capture.read_from_device_to_deque(&mut bytes) {
                        Ok(_) => {
                            reconnect_fails = 0;
                            // Keep raw byte buffer bounded (~200 ms) aligned on frame boundaries.
                            let max_bytes = ((cap.rate as usize / 5) * cap.align).max(cap.align * 64);
                            if bytes.len() > max_bytes {
                                let excess_frames = (bytes.len() - max_bytes) / cap.align;
                                bytes.drain(..excess_frames * cap.align);
                            }
                            mono_in.clear();
                            while bytes.len() >= cap.align {
                                for slot in &mut raw_frame[..cap.align] {
                                    *slot = bytes.pop_front().unwrap();
                                }
                                if let Some(s) = decode_mono_frame_valid(
                                    &raw_frame[..cap.align],
                                    cap.channels,
                                    cap.bits,
                                    cap.valid_bits,
                                    cap.is_float,
                                ) {
                                    mono_in.push(s);
                                }
                            }
                            if !mono_in.is_empty() {
                                mono_48k.clear();
                                resampler.process(&mono_in, &mut mono_48k);
                                for &s in &mono_48k {
                                    let _ = queue.force_push(sanitize_sample(s));
                                }
                            }
                        }
                        Err(read_err) => {
                            let _ = cap.client.stop_stream();
                            if let Some(obs) = &observer {
                                obs.set_reconnecting(true);
                                obs.set_error(format!("Lỗi đọc mic \"{name}\": {read_err}"));
                            }
                            crate::elevate::log(&format!(
                                "mic: read error ({read_err}), auto-reconnecting \"{name}\""
                            ));
                            bytes.clear();
                            let mut recovered = None;
                            while !is_stopped() {
                                let delay_ms = reconnect_backoff_ms(reconnect_fails);
                                sleep_interruptible(
                                    &worker_stop,
                                    Some(&caller_stop),
                                    Duration::from_millis(delay_ms),
                                );
                                if is_stopped() {
                                    break;
                                }
                                match open_wasapi_with_retries(
                                    &name,
                                    2,
                                    Duration::from_millis(120),
                                    &worker_stop,
                                    Some(&caller_stop),
                                ) {
                                    Ok(new_cap) if new_cap.client.start_stream().is_ok() => {
                                        recovered = Some(new_cap);
                                        break;
                                    }
                                    Ok(_) => {
                                        reconnect_fails = reconnect_fails.saturating_add(1);
                                        if reconnect_fails == 4 {
                                            crate::diagnostics::MIC_ERROR
                                                .store(true, Ordering::Relaxed);
                                        }
                                    }
                                    Err(e) => {
                                        reconnect_fails = reconnect_fails.saturating_add(1);
                                        if reconnect_fails == 4 {
                                            crate::diagnostics::MIC_ERROR
                                                .store(true, Ordering::Relaxed);
                                        }
                                        if reconnect_fails <= 5 || reconnect_fails % 10 == 0 {
                                            crate::elevate::log(&format!(
                                                "mic: reconnect #{reconnect_fails} failed: {e}"
                                            ));
                                        }
                                    }
                                }
                            }
                            if let Some(new_cap) = recovered {
                                crate::elevate::log(&format!(
                                    "mic: reconnected \"{name}\" T{} @ {} Hz",
                                    new_cap.tier, new_cap.rate
                                ));
                                resampler = Resampler::new(new_cap.rate, SR);
                                raw_frame.resize(new_cap.align.max(4), 0);
                                cap = new_cap;
                                reconnect_fails = 0;
                                if let Some(obs) = &observer {
                                    obs.set_reconnecting(false);
                                }
                            } else {
                                if is_stopped() {
                                    worker_stop.store(true, Ordering::Relaxed);
                                } else if let Some(obs) = &observer {
                                    obs.set_error(format!(
                                        "Thu mic \"{name}\" bị ngắt kết nối không khôi phục được"
                                    ));
                                }
                                break;
                            }
                        }
                    }
                }
                worker_stop.store(true, Ordering::Relaxed);
                let _ = cap.client.stop_stream();
            })
            .context("Tạo luồng thu mic WASAPI")?
    };

    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok((_rate, _tier))) => Ok(MicCaptureHandle {
            stop: worker_stop,
            worker: Some(wasapi_worker),
            input_rate: SR,
        }),
        Ok(Err(wasapi_err)) => {
            worker_stop.store(true, Ordering::Relaxed);
            wasapi_worker.thread().unpark();
            let _ = wasapi_worker.join();
            crate::elevate::log(&format!(
                "mic: WASAPI open failed ({wasapi_err}), trying CPAL fallback"
            ));
            let cpal_stop = Arc::new(AtomicBool::new(false));
            let cpal_broken = Arc::new(AtomicBool::new(false));
            match try_open_cpal_mic(
                mic_name,
                Arc::clone(&queue),
                Arc::clone(&cpal_broken),
                None,
            ) {
                Ok((stream, cpal_rate)) => {
                    let cpal_worker = spawn_cpal_supervisor(
                        mic_name.to_owned(),
                        queue,
                        Arc::clone(&cpal_stop),
                        caller_stop,
                        stream,
                        cpal_broken,
                        cpal_rate,
                        observer,
                    )?;
                    Ok(MicCaptureHandle {
                        stop: cpal_stop,
                        worker: Some(cpal_worker),
                        input_rate: cpal_rate,
                    })
                }
                Err(cpal_err) => {
                    let combined = format!("{wasapi_err} | {cpal_err:#}");
                    Err(anyhow!("{}", explain_mic_open_error(mic_name, &combined)))
                }
            }
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            worker_stop.store(true, Ordering::Relaxed);
            let _ = wasapi_worker.join();
            Err(anyhow!(
                "{}",
                explain_mic_open_error(mic_name, "Luồng mở mic thoát bất ngờ")
            ))
        }
        Err(mpsc::RecvTimeoutError::Timeout) => {
            worker_stop.store(true, Ordering::Relaxed);
            wasapi_worker.thread().unpark();
            let _ = thread::Builder::new()
                .name("tpdpi-mic-timeout-join".into())
                .spawn(move || {
                    let _ = wasapi_worker.join();
                });
            Err(anyhow!(
                "{}",
                explain_mic_open_error(mic_name, "Hết thời gian chờ mở thiết bị thu")
            ))
        }
    }
}

pub fn cli_mic_selftest() -> Result<String> {
    ensure_windows_mic_access();
    let (inputs, _, default_mic, _) = devices();
    anyhow::ensure!(!inputs.is_empty(), "Không có thiết bị mic nào được kết nối");
    let chosen = inputs
        .iter()
        .find(|n| !crate::cable::source(n) && n.to_ascii_uppercase().contains("UGREEN"))
        .cloned()
        .or_else(|| {
            (!default_mic.is_empty() && !crate::cable::source(&default_mic)).then_some(default_mic)
        })
        .or_else(|| inputs.iter().find(|n| !crate::cable::source(n)).cloned())
        .unwrap_or_else(|| inputs[0].clone());

    let queue = Arc::new(ArrayQueue::<f32>::new(65_536));
    let stop = Arc::new(AtomicBool::new(false));
    let handle = start_mic_capture(&chosen, Arc::clone(&queue), Arc::clone(&stop))?;

    let rate = handle.input_rate;
    let needed_raw = ((FRAME as f64 * rate as f64 / SR as f64).ceil() as usize).max(FRAME);
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut collected = Vec::with_capacity(needed_raw * 4);
    while collected.len() < needed_raw && Instant::now() < deadline {
        while let Some(s) = queue.pop() {
            collected.push(sanitize_sample(s));
            if collected.len() >= needed_raw * 4 {
                break;
            }
        }
        if collected.len() < needed_raw {
            thread::sleep(Duration::from_millis(10));
        }
    }
    drop(handle);

    let mut frame_48k = Vec::with_capacity(collected.len() * 2);
    Resampler::new(rate, SR).process(&collected, &mut frame_48k);
    anyhow::ensure!(
        frame_48k.len() >= FRAME,
        "Mở được mic \"{chosen}\" nhưng chưa nhận đủ frame PCM (nhận {} mẫu)",
        frame_48k.len()
    );

    use df::tract::{DfParams, DfTract, ReduceMask, RuntimeParams};
    let runtime = RuntimeParams::default_with_ch(1)
        .with_post_filter(0.02)
        .with_thresholds(-15.0, 1000.0, 1000.0)
        .with_mask_reduce(ReduceMask::MAX);
    let mut model = DfTract::new(DfParams::default(), &runtime)
        .map_err(|e| anyhow!("DeepFilterNet: {e:#}"))?;
    let mut gain = MicGain::new(&model);
    let frame: [f32; FRAME] = frame_48k[..FRAME].try_into().unwrap();
    let processed = gain.process_with(&mut model, &frame, 1.0, NoiseGate::Medium)?;
    let finite = processed.iter().all(|x| x.is_finite());
    anyhow::ensure!(finite, "DeepFilterNet trả về giá trị không hợp lệ");
    Ok(format!(
        "Mic=\"{chosen}\" | input_rate={rate} Hz | captured={} samples | DeepFilterNet=OK",
        collected.len()
    ))
}

pub struct MicRouter {
    stop: Arc<AtomicBool>,
    capture: Option<MicCaptureHandle>,
    worker: Option<JoinHandle<()>>,
    warnings: Vec<String>,
    errors: mpsc::Receiver<String>,
    pub meters: Arc<AudioMeters>,
}

impl MicRouter {
    pub fn start(
        microphone: &str,
        outputs: &[String],
        preset: MicPreset,
        gain_pct: u32,
        noise_gate: NoiseGate,
    ) -> Result<Self> {
        anyhow::ensure!(!microphone.trim().is_empty(), "Chưa chọn mic nguồn");
        let outputs = unique(outputs);
        anyhow::ensure!(!outputs.is_empty(), "Chọn ít nhất một cổng đích cho mic");

        let mic_key = normalize_device_key(microphone);
        let host = cpal::default_host();
        let mut sinks = Vec::new();
        let mut warnings = Vec::new();
        for name in &outputs {
            let out_key = normalize_device_key(name);
            anyhow::ensure!(
                name != microphone && (mic_key.is_empty() || out_key != mic_key),
                "Mic và cổng ra trùng thiết bị \"{name}\""
            );
            match open_output(&host, name) {
                Ok(opened) => sinks.push(OutputSink::from_opened(opened)),
                Err(err) => {
                    let msg = format!("Không mở được cổng \"{name}\": {err:#}");
                    crate::elevate::log(&format!("mic: {msg}"));
                    push_unique_msg(&mut warnings, msg);
                }
            }
        }
        if sinks.is_empty() {
            anyhow::bail!("Không mở được cổng mic nào: {}", warnings.join(" | "));
        }

        let stop = Arc::new(AtomicBool::new(false));
        let input_cap = (SR as usize * 100 / 1000).max(FRAME * 2);
        let input_queue = Arc::new(ArrayQueue::<f32>::new(input_cap));
        let meters = Arc::new(AudioMeters::default());
        meters.set_preset(preset);
        meters.set_gain_pct(gain_pct);
        meters.set_gate(noise_gate);
        let mic_reconnecting = Arc::new(AtomicBool::new(false));
        let capture_dead = Arc::new(AtomicBool::new(false));
        let capture_err_detail = Arc::new(std::sync::Mutex::new(None));
        let capture = start_mic_capture_inner(
            microphone,
            Arc::clone(&input_queue),
            Arc::clone(&stop),
            Some(CaptureObserver {
                meters: Arc::clone(&meters),
                reconnecting: Arc::clone(&mic_reconnecting),
                capture_dead: Arc::clone(&capture_dead),
                error_detail: Arc::clone(&capture_err_detail),
            }),
        )?;
        let input_rate = capture.input_rate;

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let (error_tx, errors) = mpsc::channel::<String>();
        let worker = {
            let stop = Arc::clone(&stop);
            let meters = Arc::clone(&meters);
            thread::Builder::new()
                .name("truongphatdpi-audio-mic".into())
                .spawn(move || {
                    mic_loop(
                        stop,
                        input_queue,
                        input_rate,
                        preset,
                        sinks,
                        meters,
                        mic_reconnecting,
                        capture_dead,
                        capture_err_detail,
                        ready_tx,
                        error_tx,
                    )
                })
                .context("Tạo luồng DSP mic")?
        };
        match ready_rx.recv_timeout(Duration::from_secs(45)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                stop.store(true, Ordering::Relaxed);
                worker.thread().unpark();
                capture.stop_async();
                let _ = worker.join();
                return Err(anyhow!("Nạp khử ồn DeepFilterNet: {error}"));
            }
            Err(error) => {
                stop.store(true, Ordering::Relaxed);
                worker.thread().unpark();
                capture.stop_async();
                let _ = thread::Builder::new()
                    .name("tpdpi-audio-timeout-join".into())
                    .spawn(move || {
                        let _ = worker.join();
                    });
                return Err(anyhow!("Chờ nạp model khử ồn quá lâu: {error}"));
            }
        }
        Ok(Self {
            stop,
            capture: Some(capture),
            worker: Some(worker),
            warnings,
            errors,
            meters,
        })
    }

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    pub fn take_error(&mut self) -> Option<String> {
        self.errors.try_recv().ok()
    }

    pub fn stop_async(mut self) {
        self.stop_and_detach();
    }

    fn stop_and_detach(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let capture = self.capture.take();
        let worker = self.worker.take();
        if let Some(ref w) = worker {
            w.thread().unpark();
        }
        if let Some(cap) = capture {
            cap.stop_async();
        }
        if let Some(worker) = worker {
            let _ = thread::Builder::new()
                .name("tpdpi-audio-stop".into())
                .spawn(move || {
                    let _ = worker.join();
                });
        }
    }
}

impl Drop for MicRouter {
    fn drop(&mut self) {
        self.stop_and_detach();
    }
}

/// Keep the same gain envelope for live routing and the A/B preview.
/// Undo the envelope on the matching delayed output, not the current input.
pub(crate) struct MicGain {
    gain: f32,
    history: std::collections::VecDeque<(f32, f32)>,
    hpf_x: f32,
    hpf_y: f32,
    gate_gain: f32,
    gate_hold: usize,
}

impl MicGain {
    pub(crate) fn new(model: &df::tract::DfTract) -> Self {
        let delay = model.lookahead + model.fft_size / model.hop_size - 1;
        Self {
            gain: 1.0,
            history: vec![(1.0, 1.0); delay].into(),
            hpf_x: 0.0,
            hpf_y: 0.0,
            gate_gain: 0.02,
            gate_hold: 0,
        }
    }

    fn apply_hpf(&mut self, frame: &[f32; FRAME]) -> [f32; FRAME] {
        // 1st-order ~80 Hz high-pass at 48 kHz strips DC offset, 50/60 Hz hum, and desk/fan rumble.
        const ALPHA: f32 = 0.9896;
        self.hpf_x = flush_denormal(self.hpf_x);
        self.hpf_y = flush_denormal(self.hpf_y);
        let mut out = *frame;
        for x in &mut out {
            let clean_x = sanitize_sample(*x);
            let y = flush_denormal(ALPHA * (self.hpf_y + clean_x - self.hpf_x));
            self.hpf_x = flush_denormal(clean_x);
            self.hpf_y = y;
            *x = y;
        }
        out
    }

    fn apply_gate(&mut self, frame: &mut [f32; FRAME], gate: NoiseGate) {
        if gate == NoiseGate::Off {
            self.gate_gain = 1.0;
            self.gate_hold = 0;
            return;
        }
        if !self.gate_gain.is_finite() {
            self.gate_gain = 0.02;
        }
        let mut sq = 0.0_f32;
        for &s in frame.iter() {
            let c = sanitize_sample(s);
            sq += c * c;
        }
        let rms = (sq / FRAME as f32).sqrt();
        let prev_gate = self.gate_gain;
        if rms.is_finite() && rms > gate.threshold() {
            self.gate_hold = 18;
            self.gate_gain = (self.gate_gain + 0.35).min(1.0);
        } else if self.gate_hold > 0 {
            self.gate_hold -= 1;
            self.gate_gain = 1.0;
        } else {
            self.gate_gain = (self.gate_gain * 0.80).max(0.02);
        }
        for (i, s) in frame.iter_mut().enumerate() {
            let g = prev_gate + (self.gate_gain - prev_gate) * ((i + 1) as f32 / FRAME as f32);
            *s = sanitize_sample(*s * g);
        }
    }

    fn finish_output(&self, out: &mut [f32; FRAME], out_gain: f32) {
        let gain_clamped = if out_gain.is_finite() {
            out_gain.clamp(0.5, 2.0)
        } else {
            1.0
        };
        for x in out.iter_mut() {
            let v = if x.is_finite() { *x * gain_clamped } else { 0.0 };
            let shaped = if v.abs() > 0.9 {
                v.signum() * (0.9 + 0.1 * ((v.abs() - 0.9) * 10.0).tanh())
            } else {
                v
            };
            *x = sanitize_sample(shaped);
        }
    }

    pub(crate) fn process_passthrough(
        &mut self,
        frame: &[f32; FRAME],
        out_gain: f32,
        gate: NoiseGate,
    ) -> [f32; FRAME] {
        let mut out = self.apply_hpf(frame);
        self.apply_gate(&mut out, gate);
        self.finish_output(&mut out, out_gain);
        out
    }

    pub(crate) fn process_with(
        &mut self,
        model: &mut df::tract::DfTract,
        frame: &[f32; FRAME],
        out_gain: f32,
        gate: NoiseGate,
    ) -> Result<[f32; FRAME]> {
        let filtered = self.apply_hpf(frame);
        let peak = filtered.iter().fold(0.0_f32, |p, x| p.max(x.abs()));
        // Chi kich gain cho tieng noi that; khi im lang thi giu 1.0 de khong khuay dai tieng soi nen.
        let target = if peak > 0.015 {
            (0.25 / peak).clamp(1.0, 2.0)
        } else {
            1.0
        };
        if !self.gain.is_finite() || self.gain < 1.0 {
            self.gain = 1.0;
        }
        let start = self.gain;
        self.gain += (target - start) * if target < start { 0.5 } else { 0.01 };
        let ramp = |a: f32, b: f32, i: usize| a + (b - a) * ((i + 1) as f32 / FRAME as f32);
        let mut boosted = filtered;
        for (i, x) in boosted.iter_mut().enumerate() {
            *x *= ramp(start, self.gain, i);
        }
        let mut out = [0.0; FRAME];
        self.history.push_back((start, self.gain));
        let (a, b) = self.history.pop_front().unwrap_or((start, self.gain));
        model
            .process(
                ndarray::ArrayView2::from_shape((1, FRAME), &boosted[..])?,
                ndarray::ArrayViewMut2::from_shape((1, FRAME), &mut out[..])?,
            )
            .map_err(|e| anyhow!("DeepFilterNet: {e:#}"))?;
        if out.iter().any(|x| !x.is_finite()) {
            anyhow::bail!("DeepFilterNet trả về mẫu không hợp lệ");
        }
        for (i, x) in out.iter_mut().enumerate() {
            *x /= ramp(a, b, i);
            if !x.is_finite() {
                anyhow::bail!("DeepFilterNet trả về mẫu vượt ngưỡng");
            }
        }
        self.apply_gate(&mut out, gate);
        self.finish_output(&mut out, out_gain);
        Ok(out)
    }
}

fn create_df_model(preset: MicPreset) -> Result<df::tract::DfTract, String> {
    use df::tract::{DfParams, DfTract, ReduceMask, RuntimeParams};

    let runtime = RuntimeParams::default_with_ch(1)
        .with_post_filter(0.02)
        .with_thresholds(-15.0, 1000.0, 1000.0)
        .with_mask_reduce(ReduceMask::MAX);
    let mut model = DfTract::new(DfParams::default(), &runtime).map_err(|e| format!("{e:#}"))?;
    if model.hop_size != FRAME || model.sr != SR as usize {
        return Err(format!(
            "Model trả {} Hz/hop {}, yêu cầu {} Hz/hop {}",
            model.sr, model.hop_size, SR, FRAME
        ));
    }
    model.set_atten_lim(atten_lim_db(preset));
    Ok(model)
}

fn update_router_health(
    meters: &AudioMeters,
    failed: bool,
    mic_reconnecting: &AtomicBool,
    sinks: &[OutputSink],
) {
    let code = if failed {
        3
    } else if mic_reconnecting.load(Ordering::Relaxed) {
        1
    } else if sinks.iter().any(|s| s.broken.load(Ordering::Relaxed)) {
        2
    } else {
        0
    };
    meters.health.store(code, Ordering::Relaxed);
}

#[allow(clippy::too_many_arguments)]
fn mic_loop(
    stop: Arc<AtomicBool>,
    input: Arc<ArrayQueue<f32>>,
    input_rate: u32,
    preset: MicPreset,
    mut sinks: Vec<OutputSink>,
    meters: Arc<AudioMeters>,
    mic_reconnecting: Arc<AtomicBool>,
    capture_dead: Arc<AtomicBool>,
    capture_err_detail: Arc<std::sync::Mutex<Option<String>>>,
    ready: mpsc::SyncSender<Result<(), String>>,
    error_tx: mpsc::Sender<String>,
) {
    let initial_model = match create_df_model(preset) {
        Ok(m) => m,
        Err(error) => {
            meters.denoise_state.store(2, Ordering::Relaxed);
            meters.health.store(3, Ordering::Relaxed);
            let _ = ready.send(Err(error));
            return;
        }
    };
    meters.denoise_state.store(1, Ordering::Relaxed);
    meters.health.store(0, Ordering::Relaxed);
    let mut active_preset = preset;
    let _ = ready.send(Ok(()));
    drop(ready);

    // Discard stale samples queued while DeepFilterNet weights were initializing.
    let keep_startup = (input_rate as usize * 40 / 1000).max(FRAME);
    while input.len() > keep_startup {
        if input.pop().is_none() {
            break;
        }
    }

    let mut gain = MicGain::new(&initial_model);
    let mut model = Some(initial_model);
    let mut model_failures: u32 = 0;
    let mut clean_frames: u32 = 0;

    let input_max_depth = (input_rate as usize * 100 / 1000).max(FRAME * 2);
    let mut resampler = Resampler::new(input_rate, SR);
    let mut raw = Vec::with_capacity(2048);
    let mut converted = Vec::with_capacity(2048);
    let mut pending = Vec::with_capacity(FRAME * 4);
    let batch = ((FRAME as f64 * input_rate as f64 / SR as f64).ceil() as usize + 8).max(32);
    let mut last_input_at = Instant::now();

    while !stop.load(Ordering::Relaxed) {
        if capture_dead.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
            meters.health.store(3, Ordering::Relaxed);
            meters.reset_levels_to_silence();
            let detail = capture_err_detail
                .lock()
                .ok()
                .and_then(|mut g| g.take())
                .unwrap_or_else(|| "Luồng thu mic dừng bất ngờ.".into());
            let _ = error_tx.send(detail);
            break;
        }

        while input.len() > input_max_depth {
            if input.pop().is_none() {
                break;
            }
        }
        raw.clear();
        while raw.len() < batch {
            match input.pop() {
                Some(sample) => raw.push(sanitize_sample(sample)),
                None => break,
            }
        }
        if raw.is_empty() {
            for sink in &mut sinks {
                sink.try_heal();
            }
            update_router_health(&meters, false, &mic_reconnecting, &sinks);
            if mic_reconnecting.load(Ordering::Relaxed)
                || last_input_at.elapsed() >= Duration::from_millis(150)
            {
                meters.reset_levels_to_silence();
            }
            thread::park_timeout(Duration::from_millis(3));
            continue;
        }
        last_input_at = Instant::now();
        let wanted_preset = MicPreset::from_u32(meters.preset_id.load(Ordering::Relaxed));
        if wanted_preset != active_preset {
            active_preset = wanted_preset;
            if let Some(df) = model.as_mut() {
                df.set_atten_lim(atten_lim_db(active_preset));
            }
        }
        let out_gain = (meters.gain_pct.load(Ordering::Relaxed) as f32 / 100.0).clamp(0.5, 2.0);
        let gate = NoiseGate::from_u32(meters.gate_mode.load(Ordering::Relaxed));
        converted.clear();
        resampler.process(&raw, &mut converted);
        pending.extend_from_slice(&converted);
        while pending.len() >= FRAME {
            let mut frame = [0.0f32; FRAME];
            frame.copy_from_slice(&pending[..FRAME]);
            pending.drain(..FRAME);
            let input_db = rms_db(frame.iter().copied());
            let output = if let Some(df) = model.as_mut() {
                match gain.process_with(df, &frame, out_gain, gate) {
                    Ok(out) => {
                        clean_frames = clean_frames.saturating_add(1);
                        if clean_frames >= 500 {
                            model_failures = 0;
                        }
                        out
                    }
                    Err(err) => {
                        clean_frames = 0;
                        model_failures = model_failures.saturating_add(1);
                        crate::elevate::log(&format!(
                            "mic: DeepFilterNet error #{model_failures}: {err:#}"
                        ));
                        if model_failures <= 3 {
                            match create_df_model(active_preset) {
                                Ok(mut fresh_df) => {
                                    let mut fresh_gain = MicGain::new(&fresh_df);
                                    let out = fresh_gain
                                        .process_with(&mut fresh_df, &frame, out_gain, gate)
                                        .unwrap_or_else(|_| {
                                            fresh_gain.process_passthrough(&frame, out_gain, gate)
                                        });
                                    model = Some(fresh_df);
                                    gain = fresh_gain;
                                    meters.denoise_state.store(1, Ordering::Relaxed);
                                    out
                                }
                                Err(reinit_err) => {
                                    crate::elevate::log(&format!(
                                        "mic: DeepFilterNet reinit failed: {reinit_err}"
                                    ));
                                    model = None;
                                    meters.denoise_state.store(2, Ordering::Relaxed);
                                    crate::diagnostics::MIC_ERROR.store(true, Ordering::Relaxed);
                                    gain.process_passthrough(&frame, out_gain, gate)
                                }
                            }
                        } else {
                            crate::elevate::log(
                                "mic: DeepFilterNet repeated failures, switching to passthrough",
                            );
                            model = None;
                            meters.denoise_state.store(2, Ordering::Relaxed);
                            crate::diagnostics::MIC_ERROR.store(true, Ordering::Relaxed);
                            gain.process_passthrough(&frame, out_gain, gate)
                        }
                    }
                }
            } else {
                gain.process_passthrough(&frame, out_gain, gate)
            };

            if !mic_reconnecting.load(Ordering::Relaxed) {
                meters
                    .mic_in_db
                    .store(input_db.to_bits(), Ordering::Relaxed);
                meters
                    .mic_out_db
                    .store(rms_db(output.iter().copied()).to_bits(), Ordering::Relaxed);
            }
            for sink in &mut sinks {
                sink.try_heal();
                sink.send(&output);
            }
            update_router_health(&meters, false, &mic_reconnecting, &sinks);
        }
    }
    for sink in &mut sinks {
        sink.stream.take();
    }
}

fn find_device(host: &cpal::Host, name: &str, input: bool) -> Result<cpal::Device> {
    anyhow::ensure!(!name.trim().is_empty(), "Không thấy thiết bị \"{name}\"");
    let mut devices: Vec<(cpal::Device, String)> = if input {
        host.input_devices()
            .context("Liệt kê mic")?
            .map(|d| {
                let s = d.to_string();
                (d, s)
            })
            .collect()
    } else {
        host.output_devices()
            .context("Liệt kê cổng ra")?
            .map(|d| {
                let s = d.to_string();
                (d, s)
            })
            .collect()
    };
    let names: Vec<&str> = devices.iter().map(|(_, s)| s.as_str()).collect();
    let idx = pick_matching_device_index(&names, name)
        .ok_or_else(|| anyhow!("Không thấy thiết bị \"{name}\""))?;
    Ok(devices.swap_remove(idx).0)
}

fn sample_format_rank(fmt: SampleFormat) -> Option<(u8, u8)> {
    match fmt {
        SampleFormat::F32 => Some((0, 0)),
        SampleFormat::I16 => Some((0, 1)),
        SampleFormat::I32 => Some((0, 2)),
        SampleFormat::I24 => Some((0, 3)),
        SampleFormat::U16 => Some((0, 4)),
        SampleFormat::F64 => Some((0, 5)),
        SampleFormat::I8 => Some((1, 6)),
        SampleFormat::U8 => Some((1, 7)),
        SampleFormat::U24 => Some((1, 8)),
        SampleFormat::U32 => Some((1, 9)),
        _ => None,
    }
}

fn rate_preference_key(rate: u32) -> (u8, u32) {
    match rate {
        SR => (0, 0),
        44_100 => (1, 0),
        r if r >= 44_100 => (2, r - 44_100),
        16_000 => (3, 0),
        r => (4, u32::MAX - r),
    }
}

fn rank_config_candidates(
    ranges: &[(SampleFormat, u16, u32, u32)],
    prefer_mono: bool,
) -> Vec<(SampleFormat, u16, u32)> {
    let mut scored: Vec<((u8, (u8, u32), u8, u8, u16), (SampleFormat, u16, u32))> = Vec::new();
    for &(fmt, ch, min_r, max_r) in ranges {
        let Some((quality_tier, fmt_rank)) = sample_format_rank(fmt) else {
            continue;
        };
        let mut candidate_rates = [SR, 44_100, 16_000, max_r, min_r];
        candidate_rates.sort_unstable();
        for rate in candidate_rates {
            if rate == 0 || rate < min_r || rate > max_r {
                continue;
            }
            let ch_rank = match (prefer_mono, ch) {
                (true, 1) => 0,
                (true, 2) => 1,
                (false, 2) => 0,
                (false, 1) => 1,
                _ => 2,
            };
            let key = (quality_tier, rate_preference_key(rate), fmt_rank, ch_rank, ch);
            scored.push((key, (fmt, ch, rate)));
        }
    }
    scored.sort_by_key(|item| item.0);
    let mut out = Vec::new();
    for (_, cfg) in scored {
        if !out.contains(&cfg) {
            out.push(cfg);
        }
    }
    out
}

fn collect_stream_configs(
    default_cfg: Option<SupportedStreamConfig>,
    ranges: impl Iterator<Item = cpal::SupportedStreamConfigRange>,
    prefer_mono: bool,
) -> Vec<SupportedStreamConfig> {
    let mut result = Vec::new();
    let mut push_unique_cfg = |cfg: SupportedStreamConfig| {
        if sample_format_rank(cfg.sample_format()).is_none() {
            return;
        }
        if !result.iter().any(|old: &SupportedStreamConfig| {
            old.sample_format() == cfg.sample_format()
                && old.sample_rate() == cfg.sample_rate()
                && old.channels() == cfg.channels()
        }) {
            result.push(cfg);
        }
    };

    if let Some(def) = default_cfg {
        push_unique_cfg(def);
    }

    let raw_ranges: Vec<cpal::SupportedStreamConfigRange> = ranges.collect();
    let tuples: Vec<(SampleFormat, u16, u32, u32)> = raw_ranges
        .iter()
        .map(|r| (r.sample_format(), r.channels(), r.min_sample_rate(), r.max_sample_rate()))
        .collect();
    for (fmt, ch, rate) in rank_config_candidates(&tuples, prefer_mono) {
        if let Some(cfg) = raw_ranges.iter().find_map(|r| {
            (r.sample_format() == fmt && r.channels() == ch)
                .then(|| r.try_with_sample_rate(rate))
                .flatten()
        }) {
            push_unique_cfg(cfg);
        }
    }
    result
}

fn build_input_for_format(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
    resample_to: Option<u32>,
) -> Result<Stream> {
    let stream = match format {
        SampleFormat::F32 => build_input::<f32>(device, config, queue, broken, resample_to),
        SampleFormat::I16 => build_input::<i16>(device, config, queue, broken, resample_to),
        SampleFormat::I32 => build_input::<i32>(device, config, queue, broken, resample_to),
        SampleFormat::I24 => build_input::<cpal::I24>(device, config, queue, broken, resample_to),
        SampleFormat::U16 => build_input::<u16>(device, config, queue, broken, resample_to),
        SampleFormat::F64 => build_input::<f64>(device, config, queue, broken, resample_to),
        SampleFormat::I8 => build_input::<i8>(device, config, queue, broken, resample_to),
        SampleFormat::U8 => build_input::<u8>(device, config, queue, broken, resample_to),
        SampleFormat::U24 => build_input::<cpal::U24>(device, config, queue, broken, resample_to),
        SampleFormat::U32 => build_input::<u32>(device, config, queue, broken, resample_to),
        other => anyhow::bail!("Định dạng mic chưa hỗ trợ: {other:?}"),
    }
    .map_err(|e| anyhow!("{e}"))?;
    Ok(stream)
}

fn build_output_for_format(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
) -> Result<Stream> {
    let stream = match format {
        SampleFormat::F32 => build_output::<f32>(device, config, queue, broken),
        SampleFormat::I16 => build_output::<i16>(device, config, queue, broken),
        SampleFormat::I32 => build_output::<i32>(device, config, queue, broken),
        SampleFormat::I24 => build_output::<cpal::I24>(device, config, queue, broken),
        SampleFormat::U16 => build_output::<u16>(device, config, queue, broken),
        SampleFormat::F64 => build_output::<f64>(device, config, queue, broken),
        SampleFormat::I8 => build_output::<i8>(device, config, queue, broken),
        SampleFormat::U8 => build_output::<u8>(device, config, queue, broken),
        SampleFormat::U24 => build_output::<cpal::U24>(device, config, queue, broken),
        SampleFormat::U32 => build_output::<u32>(device, config, queue, broken),
        other => anyhow::bail!("Định dạng cổng ra chưa hỗ trợ: {other:?}"),
    }
    .map_err(|e| anyhow!("{e}"))?;
    Ok(stream)
}

fn open_output(host: &cpal::Host, name: &str) -> Result<OpenOutput> {
    let device = find_device(host, name, false)?;
    let default_res = device.default_output_config();
    let configs = collect_stream_configs(
        default_res.as_ref().ok().copied(),
        device.supported_output_configs().ok().into_iter().flatten(),
        false,
    );
    if configs.is_empty() {
        let base_err = default_res
            .err()
            .map(|e| format!("{e}"))
            .unwrap_or_else(|| "Không có cấu hình phát hợp lệ".into());
        anyhow::bail!("Lấy cấu hình cổng ra \"{name}\": {base_err}");
    }

    let mut last_err = String::new();
    for format in configs {
        let rate = format.sample_rate();
        let config = StreamConfig {
            channels: format.channels(),
            sample_rate: rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let queue = Arc::new(ArrayQueue::<f32>::new(sink_max_depth(rate)));
        let broken = Arc::new(AtomicBool::new(false));
        match build_output_for_format(
            &device,
            &config,
            format.sample_format(),
            Arc::clone(&queue),
            Arc::clone(&broken),
        ) {
            Ok(stream) => match stream.play() {
                Ok(()) => {
                    return Ok(OpenOutput {
                        name: name.to_owned(),
                        stream,
                        broken,
                        queue,
                        rate,
                    });
                }
                Err(e) => last_err = format!("Khởi chạy cổng ra \"{name}\": {e}"),
            },
            Err(e) => last_err = format!("Mở cổng ra \"{name}\": {e:#}"),
        }
    }
    anyhow::bail!("{last_err}")
}

fn build_input<T: SizedSample>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
    resample_to: Option<u32>,
) -> Result<Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels).max(1);
    let mut resampler = resample_to.map(|dst| Resampler::new(config.sample_rate, dst));
    let mut mono_buf = Vec::with_capacity(512);
    let mut out_buf = Vec::with_capacity(512);
    device.build_input_stream(
        config.clone(),
        move |data: &[T], _| {
            if let Some(rs) = resampler.as_mut() {
                mono_buf.clear();
                for frame in data.chunks(channels) {
                    let mut sum = 0.0_f32;
                    for sample in frame {
                        sum += sanitize_sample(f32::from_sample_(*sample));
                    }
                    mono_buf.push(sanitize_sample(sum / channels as f32));
                }
                out_buf.clear();
                rs.process(&mono_buf, &mut out_buf);
                for &s in &out_buf {
                    let _ = queue.force_push(sanitize_sample(s));
                }
            } else {
                for frame in data.chunks(channels) {
                    let mut sum = 0.0_f32;
                    for sample in frame {
                        sum += sanitize_sample(f32::from_sample_(*sample));
                    }
                    let _ = queue.force_push(sanitize_sample(sum / channels as f32));
                }
            }
        },
        move |_error| {
            broken.store(true, Ordering::Relaxed);
            crate::diagnostics::MIC_ERROR.store(true, Ordering::Relaxed);
        },
        None,
    )
}

fn build_output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels).max(1);
    let reserve = config.sample_rate as usize * 25 / 1000;
    let fade = (config.sample_rate / 500).max(1) as f32;
    let mut playing = false;
    let mut volume = 0.0_f32;
    let mut tail = 0.0_f32;
    device.build_output_stream(
        config.clone(),
        move |data: &mut [T], _| {
            let min_ready = reserve.max(data.len() / channels).min(queue.capacity().max(1));
            if !playing && queue.len() >= min_ready {
                playing = true;
                volume = 0.0;
            }
            for frame in data.chunks_mut(channels) {
                let value = if let Some(x) = playing.then(|| queue.pop()).flatten() {
                    volume = (volume + 1.0 / fade).min(1.0);
                    tail = sanitize_sample(x) * volume;
                    tail
                } else {
                    playing = false;
                    tail *= 0.92;
                    if !tail.is_finite() || tail.abs() < 1e-7 {
                        tail = 0.0;
                    }
                    tail
                };
                let sample = T::from_sample_(sanitize_sample(value));
                for out in frame {
                    *out = sample;
                }
            }
        },
        move |_error| broken.store(true, Ordering::Relaxed),
        None,
    )
}

fn push_unique_msg(list: &mut Vec<String>, msg: String) {
    let trimmed = msg.trim();
    if !trimmed.is_empty() && !list.iter().any(|old| old == trimmed) {
        list.push(trimmed.to_owned());
    }
}

fn unique(names: &[String]) -> Vec<String> {
    let mut unique = Vec::new();
    for name in names.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        let key = normalize_device_key(name);
        if !unique.iter().any(|old: &String| {
            old == name || (!key.is_empty() && normalize_device_key(old) == key)
        }) {
            unique.push(name.to_owned());
        }
    }
    unique
}

fn rms_db(samples: impl Iterator<Item = f32>) -> f32 {
    let mut sum = 0.0f32;
    let mut n = 0usize;
    for sample in samples {
        sum += sample * sample;
        n += 1;
    }
    if n == 0 {
        return -90.0;
    }
    10.0 * (sum / n as f32).max(1e-12).log10()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_expected_simple_names_and_strengths() {
        assert_eq!(MicPreset::Balanced.name(), "Cân bằng");
        assert_eq!(MicPreset::Keyboard.strength(), 1.0);
        assert!(MicPreset::Quiet.strength() < MicPreset::Balanced.strength());
    }

    #[test]
    fn settings_default_to_three_empty_mic_outputs() {
        let settings = AudioSettings::default();
        assert_eq!(settings.mic_outputs.len(), 1);
        assert!(settings.mic_outputs.iter().all(String::is_empty));
        assert!(settings.speaker_outputs.is_empty());
    }

    #[test]
    fn streaming_tone_has_no_block_edge_clicks() {
        let tone: Vec<_> = (0..SR).map(|i| (std::f64::consts::TAU * 997.0 * i as f64 / SR as f64).sin() as f32 * 0.6).collect();
        for (src, dst, trim) in [(SR, SR, -0.0005), (SR, SR, 0.0005), (44100, SR, 0.0), (SR, 44100, 0.0)] {
            let mut resampler = Resampler::new(src,dst);
            resampler.set_trim(trim);
            let mut out = Vec::new();
            for block in tone.chunks(FRAME) {
                resampler.process(block,&mut out);
            }
            let step = resampler.step();
            let max_error = out.iter().enumerate().map(|(i,x)| {
                let pos = i as f64 * step;
                let k = pos.floor() as usize;
                let expected = tone[k] + (tone.get(k+1).unwrap_or(&tone[k]) - tone[k]) * pos.fract() as f32;
                (x-expected).abs()
            }).fold(0.0_f32,f32::max);
            println!("{src} -> {dst} trim={trim} max_error={max_error}");
            assert!(max_error < 0.00001);
            assert!((out.len() as f64 * step-tone.len() as f64).abs()<2.0);
        }
    }

    #[test]
    fn resampler_is_identity_at_48khz() {
        let input = [0.0, 0.25, -0.5, 1.0];
        let mut output = Vec::new();
        Resampler::new(SR, SR).process(&input, &mut output);
        assert_eq!(output, input);
    }

    #[test]
    fn hpf_strips_dc_and_gate_suppresses_noise_floor() {
        let mut mg = MicGain {
            gain: 1.0,
            history: std::collections::VecDeque::new(),
            hpf_x: 0.0,
            hpf_y: 0.0,
            gate_gain: 1.0,
            gate_hold: 0,
        };
        let dc_frame = [0.5_f32; FRAME];
        let mut out = dc_frame;
        for _ in 0..8 {
            out = mg.apply_hpf(&dc_frame);
        }
        assert!(out[FRAME - 1].abs() < 0.05, "DC offset should decay toward 0");

        let mut hiss = [0.002_f32; FRAME];
        for _ in 0..30 {
            hiss = [0.002_f32; FRAME];
            mg.apply_gate(&mut hiss, NoiseGate::Medium);
        }
        assert!(hiss[FRAME - 1].abs() < 0.0002, "Gate should suppress low-level hiss");

        let mut speech = [0.2_f32; FRAME];
        for _ in 0..5 {
            speech = [0.2_f32; FRAME];
            mg.apply_gate(&mut speech, NoiseGate::Medium);
        }
        assert!(speech[FRAME - 1] > 0.18, "Gate should open quickly for speech");

        let mut quiet_pass = [0.002_f32; FRAME];
        mg.apply_gate(&mut quiet_pass, NoiseGate::Off);
        assert!((quiet_pass[0] - 0.002).abs() < 1e-6, "Off gate passes untouched");
    }

    #[test]
    fn decode_mono_frame_handles_all_common_wasapi_formats() {
        let mut f32_stereo = Vec::new();
        f32_stereo.extend_from_slice(&0.5_f32.to_le_bytes());
        f32_stereo.extend_from_slice(&(-0.25_f32).to_le_bytes());
        assert_eq!(decode_mono_frame(&f32_stereo, 2, 32, true), Some(0.125));

        let i16_mono = 16_384_i16.to_le_bytes();
        let v16 = decode_mono_frame(&i16_mono, 1, 16, false).unwrap();
        assert!((v16 - 0.5).abs() < 1e-4);

        let i24_mono = [0x00u8, 0x00, 0x40]; // +0x400000 = 0.5 full-scale
        let v24 = decode_mono_frame(&i24_mono, 1, 24, false).unwrap();
        assert!((v24 - 0.5).abs() < 1e-4);

        let i32_mono = (0x4000_0000_i32).to_le_bytes();
        let v32 = decode_mono_frame(&i32_mono, 1, 32, false).unwrap();
        assert!((v32 - 0.5).abs() < 1e-4);

        assert_eq!(decode_mono_frame(&[128u8], 1, 8, false), Some(0.0));
    }

    #[test]
    fn explains_access_denied_and_marks_exclusive_errors() {
        let raw = r#"Mở mic "Microphone (UGREEN USB MIC-CM769)": Failed to initialize audio client: Access is denied. (os error -2147024891)"#;
        let friendly = explain_mic_open_error("Microphone (UGREEN USB MIC-CM769)", raw);
        assert!(friendly.contains("chiếm độc quyền"));
        assert!(friendly.contains("CABLE Output"));
        assert!(is_user_or_exclusive_audio_err(&friendly));
        assert!(is_user_or_exclusive_audio_err("Chưa chọn loa đích nào"));
        assert!(!is_user_or_exclusive_audio_err("Lỗi phân bổ bộ nhớ ngẫu nhiên"));

        let unplugged = explain_mic_open_error("Mic X", "AUDCLNT_E_DEVICE_INVALIDATED (0x88890004)");
        assert!(unplugged.contains("rút"));
        assert!(is_user_or_exclusive_audio_err(&unplugged));

        let audiosrv = explain_mic_open_error("Mic X", "0x88890010");
        assert!(audiosrv.contains("Audiosrv"));

        let bad_fmt = explain_mic_open_error("Mic X", "0x88890008");
        assert!(bad_fmt.contains("48000 Hz"));

        for text in [&friendly, &unplugged, &audiosrv, &bad_fmt] {
            assert!(!text.contains('\u{00B7}'));
            assert!(!text.contains(" \u{2014} "));
        }
    }

    #[test]
    fn normalize_device_key_handles_pnp_numbers_and_preserves_cable_roles() {
        assert_eq!(
            normalize_device_key("Microphone (2- UGREEN USB MIC-CM769)"),
            normalize_device_key("Microphone (UGREEN USB MIC-CM769)")
        );
        assert_eq!(
            normalize_device_key("  Microphone  (12-  UGREEN USB MIC-CM769) "),
            "microphone (ugreen usb mic-cm769)"
        );
        assert_eq!(
            normalize_device_key("2- Microphone (Realtek(R) Audio)"),
            "microphone (realtek(r) audio)"
        );
        assert_eq!(
            normalize_device_key("CABLE Input (2- VB-Audio Virtual Cable)"),
            normalize_device_key("CABLE Input (VB-Audio Virtual Cable)")
        );
        assert_eq!(
            normalize_device_key("CABLE Output (2- VB-Audio Virtual Cable)"),
            normalize_device_key("CABLE Output (VB-Audio Virtual Cable)")
        );
        assert_ne!(
            normalize_device_key("CABLE Input (VB-Audio Virtual Cable)"),
            normalize_device_key("CABLE Output (VB-Audio Virtual Cable)")
        );
        assert_ne!(
            normalize_device_key("CABLE In 16ch (VB-Audio Virtual Cable)"),
            normalize_device_key("CABLE Input (VB-Audio Virtual Cable)")
        );
        assert_eq!(
            normalize_device_key("Focusrite 2i2 (3- Focusrite USB Audio)"),
            "focusrite 2i2 (focusrite usb audio)"
        );
        assert_eq!(
            normalize_device_key("USB-C 2-Way Mic"),
            "usb-c 2-way mic"
        );
        assert_eq!(normalize_device_key("   "), "");
    }

    #[test]
    fn device_name_matching_supports_pnp_and_blocks_cable_cross_match() {
        let candidates = [
            "CABLE Output (VB-Audio Virtual Cable)",
            "CABLE Input (VB-Audio Virtual Cable)",
            "Microphone (UGREEN USB MIC-CM769)",
            "",
        ];
        assert_eq!(
            pick_matching_device_index(&candidates, "Microphone (2- UGREEN USB MIC-CM769)"),
            Some(2)
        );
        assert_eq!(
            pick_matching_device_index(&candidates, "CABLE Input (2- VB-Audio Virtual Cable)"),
            Some(1)
        );
        assert_eq!(
            pick_matching_device_index(&candidates, "CABLE Output (3- VB-Audio Virtual Cable)"),
            Some(0)
        );
        assert_eq!(pick_matching_device_index(&candidates, ""), None);
        assert_eq!(pick_matching_device_index(&candidates, "   "), None);
        assert_eq!(
            pick_matching_device_index(&candidates, "VB-Audio Virtual Cable"),
            None
        );
        assert_eq!(
            pick_matching_device_index(&["CABLE Output (VB-Audio Virtual Cable)"], "CABLE Input"),
            None
        );
        assert_eq!(
            pick_matching_device_index(&candidates, "UGREEN USB MIC-CM769"),
            Some(2)
        );
    }

    #[test]
    fn decode_mono_frame_valid_handles_24_in_32_extensible_and_non_finite() {
        // 24-bit in 32-bit container with non-zero junk in the low 8 padding bits.
        let i24_in_32_pos = (0x4000_00FF_i32).to_le_bytes();
        let decoded_pos = decode_mono_frame_valid(&i24_in_32_pos, 1, 32, 24, false).unwrap();
        assert!((decoded_pos - 0.5).abs() < 1e-6);

        let i24_in_32_min = i32::MIN.to_le_bytes();
        let decoded_min = decode_mono_frame_valid(&i24_in_32_min, 1, 32, 24, false).unwrap();
        assert!((decoded_min + 1.0).abs() < 1e-6);

        let i20_in_32 = (0x4000_0AAA_i32).to_le_bytes();
        let decoded_20 = decode_mono_frame_valid(&i20_in_32, 1, 32, 20, false).unwrap();
        assert!((decoded_20 - 0.5).abs() < 1e-5);

        let mut f32_bad = Vec::new();
        f32_bad.extend_from_slice(&f32::NAN.to_le_bytes());
        f32_bad.extend_from_slice(&0.5_f32.to_le_bytes());
        assert_eq!(decode_mono_frame(&f32_bad, 2, 32, true), Some(0.25));

        let f32_inf = f32::INFINITY.to_le_bytes();
        assert_eq!(decode_mono_frame(&f32_inf, 1, 32, true), Some(0.0));

        let mut f64_bad = Vec::new();
        f64_bad.extend_from_slice(&f64::NEG_INFINITY.to_le_bytes());
        f64_bad.extend_from_slice(&0.5_f64.to_le_bytes());
        assert_eq!(decode_mono_frame(&f64_bad, 2, 64, true), Some(0.25));
    }

    #[test]
    fn sanitize_and_mic_gain_flush_denormals_and_non_finite() {
        assert_eq!(sanitize_sample(f32::NAN), 0.0);
        assert_eq!(sanitize_sample(f32::INFINITY), 0.0);
        assert_eq!(sanitize_sample(f32::NEG_INFINITY), 0.0);
        assert_eq!(sanitize_sample(2.5), 1.0);
        assert_eq!(sanitize_sample(-3.0), -1.0);
        assert_eq!(sanitize_sample(0.42), 0.42);

        let mut mg = MicGain {
            gain: f32::NAN,
            history: std::collections::VecDeque::new(),
            hpf_x: 1e-25,
            hpf_y: 1e-25,
            gate_gain: f32::NAN,
            gate_hold: 0,
        };
        let mut poison = [0.0_f32; FRAME];
        poison[0] = f32::NAN;
        poison[1] = f32::INFINITY;
        poison[2] = 0.25;
        let out = mg.process_passthrough(&poison, 1.5, NoiseGate::Medium);
        assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(mg.hpf_x.is_finite() && mg.hpf_y.is_finite());

        // Feed zeros long enough to trigger denormal flush to exact 0.0.
        let zeros = [0.0_f32; FRAME];
        for _ in 0..32 {
            let _ = mg.apply_hpf(&zeros);
        }
        assert_eq!(mg.hpf_x, 0.0);
        assert_eq!(mg.hpf_y, 0.0);
    }

    #[test]
    fn bounded_output_sink_drops_oldest_samples_on_overrun() {
        let max_depth = sink_max_depth(SR);
        assert_eq!(max_depth, 4800);
        let queue = Arc::new(ArrayQueue::new(max_depth));
        let mut sink = OutputSink {
            name: "test-sink".into(),
            stream: None,
            broken: Arc::new(AtomicBool::new(false)),
            last_heal: None,
            heal_fails: 0,
            queue: Arc::clone(&queue),
            resampler: Resampler::new(SR, SR),
            target_depth: (SR as usize * 25 / 1000).max(1),
            max_depth,
            scratch: Vec::with_capacity(FRAME),
        };

        // Push 12 frames = 5760 samples > 4800 max_depth; dynamic clock trim (~0.1%)
        // shifts total resampled count by a few samples while capping depth at 4800.
        for block_idx in 0..12 {
            let mut frame = [0.0_f32; FRAME];
            for (i, slot) in frame.iter_mut().enumerate() {
                let sample_idx = block_idx * FRAME + i;
                *slot = (sample_idx as f32 + 1.0) * 1e-4;
            }
            sink.send(&frame);
        }
        assert_eq!(queue.len(), max_depth);
        let mut drained = Vec::with_capacity(max_depth);
        while let Some(s) = queue.pop() {
            drained.push(s);
        }
        assert_eq!(drained.len(), max_depth);
        assert!(drained.windows(2).all(|w| w[0] < w[1]));
        let oldest_remaining = drained[0];
        let newest_remaining = *drained.last().unwrap();
        assert!(
            (0.0945..=0.0975).contains(&oldest_remaining),
            "expected oldest remaining near ~0.0961 after overrun drop, got={oldest_remaining}"
        );
        assert!(
            newest_remaining >= 0.5750,
            "expected newest tail sample >= 0.5750, got={newest_remaining}"
        );

        // Prefill full queue with -0.5 markers and push 1 frame of +0.75 -> tail must contain +0.75 without exceeding max_depth.
        while queue.push(-0.5).is_ok() {}
        assert_eq!(queue.len(), max_depth);
        sink.send(&[0.75; FRAME]);
        assert_eq!(queue.len(), max_depth);
        let mut tail_samples = Vec::with_capacity(max_depth);
        while let Some(s) = queue.pop() {
            tail_samples.push(s);
        }
        assert_eq!(tail_samples[0], -0.5);
        assert!(tail_samples.iter().rev().take(FRAME / 2).all(|&s| (s - 0.75).abs() < 1e-4));
    }

    #[test]
    fn resampler_handles_zero_rate_empty_and_non_finite_samples() {
        let mut empty_out = Vec::new();
        Resampler::new(SR, SR).process(&[], &mut empty_out);
        assert!(empty_out.is_empty());

        let mut zero_src = Resampler::new(0, SR);
        let mut zero_dst = Resampler::new(SR, 0);
        zero_src.set_trim(f64::NAN);
        let mut out_a = Vec::new();
        let mut out_b = Vec::new();
        zero_src.process(&[0.2, 0.4], &mut out_a);
        zero_dst.process(&[0.2, 0.4], &mut out_b);
        assert!(out_a.iter().all(|s| s.is_finite()));
        assert!(out_b.iter().all(|s| s.is_finite()));

        let bad = [f32::NAN, 0.5, f32::INFINITY, -2.0, f32::NEG_INFINITY, 0.25];
        let mut fast_out = Vec::new();
        Resampler::new(SR, SR).process(&bad, &mut fast_out);
        assert_eq!(fast_out, vec![0.0, 0.5, 0.0, -1.0, 0.0, 0.25]);

        let mut interp_out = Vec::new();
        Resampler::new(44_100, SR).process(&bad, &mut interp_out);
        assert!(!interp_out.is_empty());
        assert!(interp_out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
    }

    #[test]
    fn com_init_classification_and_audio_meters_health() {
        assert_eq!(classify_com_init(0), Ok(true)); // S_OK
        assert_eq!(classify_com_init(1), Ok(true)); // S_FALSE
        assert_eq!(classify_com_init(0x8001_0106_u32 as i32), Ok(false)); // RPC_E_CHANGED_MODE
        assert_eq!(
            classify_com_init(0x8007_000E_u32 as i32),
            Err(0x8007_000E)
        );

        let meters = AudioMeters::default();
        assert_eq!(meters.health_state(), 0);
        meters.health.store(1, Ordering::Relaxed);
        assert_eq!(meters.health_state(), 1);
        meters.health.store(2, Ordering::Relaxed);
        assert_eq!(meters.health_state(), 2);
        meters.health.store(3, Ordering::Relaxed);
        assert_eq!(meters.health_state(), 3);
    }

    #[test]
    fn output_config_ranking_prefers_f32_i16_48k_44k_and_supports_i8_u8() {
        let mixed = [
            (SampleFormat::U8, 2, 48_000, 48_000),
            (SampleFormat::I16, 2, 44_100, 44_100),
            (SampleFormat::F32, 2, 44_100, 48_000),
            (SampleFormat::I8, 1, 16_000, 48_000),
        ];
        let ranked = rank_config_candidates(&mixed, false);
        assert_eq!(ranked[0], (SampleFormat::F32, 2, 48_000));
        assert!(ranked.iter().position(|c| c.0 == SampleFormat::I16).unwrap()
            < ranked.iter().position(|c| c.0 == SampleFormat::U8).unwrap());
        assert!(ranked.contains(&(SampleFormat::U8, 2, 48_000)));
        assert!(ranked.contains(&(SampleFormat::I8, 1, 48_000)));

        let only_u8 = [(SampleFormat::U8, 1, 44_100, 44_100)];
        assert_eq!(
            rank_config_candidates(&only_u8, false),
            vec![(SampleFormat::U8, 1, 44_100)]
        );
    }

    #[test]
    fn reconnect_backoff_and_sink_heal_backoff_schedules() {
        assert_eq!(reconnect_backoff_ms(0), 250);
        assert_eq!(reconnect_backoff_ms(1), 500);
        assert_eq!(reconnect_backoff_ms(2), 1_000);
        assert_eq!(reconnect_backoff_ms(3), 2_000);
        assert_eq!(reconnect_backoff_ms(99), 2_000);

        assert_eq!(sink_heal_cooldown(0), Duration::from_millis(400));
        assert_eq!(sink_heal_cooldown(4), Duration::from_millis(400));
        assert_eq!(sink_heal_cooldown(5), Duration::from_millis(2500));
        assert_eq!(sink_heal_cooldown(20), Duration::from_millis(2500));
    }
}
