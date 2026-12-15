//! Audio engine độc lập: mic → DeepFilterNet → nhiều cổng; cấu hình riêng với DPI.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig};
use crossbeam_queue::ArrayQueue;
use serde::{Deserialize, Serialize};

pub const SR: u32 = 48_000;
pub(crate) const FRAME: usize = 480;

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

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn strength(self) -> f32 {
        match self {
            Self::Quiet => 0.78,
            Self::Balanced => 0.94,
            Self::Keyboard => 0.98,
            Self::Noisy => 1.0,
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
            Self::Light => 0.0020,
            Self::Medium => 0.0042,
            Self::Strong => 0.0085,
        }
    }

    pub fn lsnr_threshold(self) -> f32 {
        match self {
            Self::Off => -90.0,
            Self::Light => -5.5,
            Self::Medium => -2.5,
            Self::Strong => 0.5,
        }
    }

    pub fn hold_frames(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Light => 22,
            Self::Medium => 20,
            Self::Strong => 16,
        }
    }

    pub fn floor_gain(self) -> f32 {
        match self {
            Self::Off => 1.0,
            Self::Light => 0.063,
            Self::Medium => 0.016,
            Self::Strong => 0.004,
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceTone {
    #[default]
    Natural,
    Warm,
    Bright,
}

impl VoiceTone {
    pub fn name(self) -> &'static str {
        match self {
            Self::Natural => "Tự nhiên",
            Self::Warm => "Ấm & Đầy",
            Self::Bright => "Sáng & Rõ chữ",
        }
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Self::Natural => 0,
            Self::Warm => 1,
            Self::Bright => 2,
        }
    }

    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::Warm,
            2 => Self::Bright,
            _ => Self::Natural,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VoiceLeveler {
    Off,
    #[default]
    Gentle,
    Broadcast,
}

impl VoiceLeveler {
    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "Tắt",
            Self::Gentle => "Nhẹ (Tự nhiên)",
            Self::Broadcast => "Mạnh (Livestream)",
        }
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Gentle => 1,
            Self::Broadcast => 2,
        }
    }

    pub fn from_u32(v: u32) -> Self {
        match v {
            0 => Self::Off,
            2 => Self::Broadcast,
            _ => Self::Gentle,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MicChannelMode {
    #[default]
    Auto,
    LeftOnly,
    RightOnly,
    SumMono,
}

impl MicChannelMode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "Tự động",
            Self::LeftOnly => "Kênh Trái (Cổng 1)",
            Self::RightOnly => "Kênh Phải (Cổng 2)",
            Self::SumMono => "Gộp L + R",
        }
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Self::Auto => 0,
            Self::LeftOnly => 1,
            Self::RightOnly => 2,
            Self::SumMono => 3,
        }
    }

    pub fn from_u32(v: u32) -> Self {
        match v {
            1 => Self::LeftOnly,
            2 => Self::RightOnly,
            3 => Self::SumMono,
            _ => Self::Auto,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MicDspParams {
    pub preset: MicPreset,
    pub noise_gate: NoiseGate,
    pub tone: VoiceTone,
    pub leveler: VoiceLeveler,
    pub gain_db: f32,
    pub bypass_denoise: bool,
}

impl Default for MicDspParams {
    fn default() -> Self {
        Self {
            preset: MicPreset::Balanced,
            noise_gate: NoiseGate::Medium,
            tone: VoiceTone::Natural,
            leveler: VoiceLeveler::Gentle,
            gain_db: 0.0,
            bypass_denoise: false,
        }
    }
}

pub(crate) fn atten_lim_db(preset: MicPreset) -> f32 {
    match preset {
        MicPreset::Quiet => 14.0,
        MicPreset::Balanced => 28.0,
        MicPreset::Keyboard => 48.0,
        MicPreset::Noisy => 85.0,
    }
}

pub(crate) fn apply_preset_to_df(model: &mut df::tract::DfTract, preset: MicPreset) {
    let atten = atten_lim_db(preset);
    let (pf_beta, min_thresh, max_erb, max_df) = match preset {
        MicPreset::Quiet => (0.0, -15.0, 28.0, 18.0),
        MicPreset::Balanced => (0.0, -13.0, 32.0, 24.0),
        MicPreset::Keyboard => (0.010, -10.0, 35.0, 30.0),
        MicPreset::Noisy => (0.022, -8.0, 100.0, 100.0),
    };
    model.set_atten_lim(atten);
    model.set_pf_beta(pf_beta);
    model.min_db_thresh = min_thresh;
    model.max_db_erb_thresh = max_erb;
    model.max_db_df_thresh = max_df;
}

pub(crate) fn cached_df_params() -> Result<df::tract::DfParams, String> {
    static DF_PARAMS: OnceLock<Result<df::tract::DfParams, String>> = OnceLock::new();
    DF_PARAMS
        .get_or_init(|| Ok(df::tract::DfParams::default()))
        .clone()
}

pub(crate) struct MmcssGuard(isize);

impl MmcssGuard {
    pub(crate) fn enter() -> Self {
        #[cfg(windows)]
        {
            #[link(name = "avrt")]
            extern "system" {
                fn AvSetMmThreadCharacteristicsW(
                    task_name: *const u16,
                    task_index: *mut u32,
                ) -> isize;
            }
            for name in ["Pro Audio\0", "Audio\0"] {
                let wide: Vec<u16> = name.encode_utf16().collect();
                let mut task_index = 0u32;
                let handle = unsafe { AvSetMmThreadCharacteristicsW(wide.as_ptr(), &mut task_index) };
                if handle != 0 {
                    return Self(handle);
                }
            }
        }
        Self(0)
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        if self.0 != 0 {
            #[link(name = "avrt")]
            extern "system" {
                fn AvRevertMmThreadCharacteristics(avrt_handle: isize) -> i32;
            }
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(self.0);
            }
        }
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
    pub mic_gain_db: Option<f32>,
    pub noise_gate: NoiseGate,
    pub voice_tone: VoiceTone,
    pub voice_leveler: VoiceLeveler,
    pub channel_mode: MicChannelMode,
    pub auto_start_mic: bool,
    pub auto_start_speaker: bool,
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
            mic_gain_db: None,
            noise_gate: NoiseGate::Medium,
            voice_tone: VoiceTone::Natural,
            voice_leveler: VoiceLeveler::Gentle,
            channel_mode: MicChannelMode::Auto,
            auto_start_mic: false,
            auto_start_speaker: false,
            speaker_gain_pct: 100,
        }
    }
}

impl AudioSettings {
    pub fn effective_mic_gain_db(&self) -> f32 {
        match self.mic_gain_db {
            Some(db) if db.is_finite() => db.clamp(-12.0, 20.0),
            _ => {
                let ratio = (self.mic_gain_pct.max(1) as f32) / 100.0;
                (20.0 * ratio.log10()).clamp(-12.0, 20.0)
            }
        }
    }

    pub fn set_mic_gain_db(&mut self, db: f32) {
        let clamped = if db.is_finite() {
            db.clamp(-12.0, 20.0)
        } else {
            0.0
        };
        self.mic_gain_db = Some(clamped);
        self.mic_gain_pct = (100.0 * 10f32.powf(clamped / 20.0))
            .round()
            .clamp(25.0, 1000.0) as u32;
    }

    pub fn dsp_params(&self, bypass_denoise: bool) -> MicDspParams {
        MicDspParams {
            preset: self.preset,
            noise_gate: self.noise_gate,
            tone: self.voice_tone,
            leveler: self.voice_leveler,
            gain_db: self.effective_mic_gain_db(),
            bypass_denoise,
        }
    }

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
    pub mic_in_peak_db: AtomicU32,
    pub mic_out_peak_db: AtomicU32,
    pub noise_reduction_db: AtomicU32,
    pub lsnr_db: AtomicU32,
    pub gate_open: AtomicBool,
    pub capture_rate: AtomicU32,
    pub capture_channels: AtomicU32,
    pub capture_tier: AtomicU32,
    /// 0=nạp model, 1=DeepFilterNet sẵn sàng, 2=không tải được (đang passthrough).
    pub denoise_state: AtomicU32,
    pub preset_id: AtomicU32,
    pub gain_db_bits: AtomicU32,
    pub gate_mode: AtomicU32,
    pub tone_id: AtomicU32,
    pub leveler_id: AtomicU32,
    pub channel_mode_id: Arc<AtomicU32>,
    pub bypass_denoise: AtomicBool,
    pub monitor_enabled: AtomicBool,
    /// 0=Healthy, 1=ReconnectingMic, 2=ReconnectingSink, 3=Failed, 4=FallbackMic.
    pub health: AtomicU32,
    pub active_device_label: Mutex<String>,
}

impl Default for AudioMeters {
    fn default() -> Self {
        let floor = (-90.0_f32).to_bits();
        Self {
            mic_in_db: AtomicU32::new(floor),
            mic_out_db: AtomicU32::new(floor),
            mic_in_peak_db: AtomicU32::new(floor),
            mic_out_peak_db: AtomicU32::new(floor),
            noise_reduction_db: AtomicU32::new(0.0_f32.to_bits()),
            lsnr_db: AtomicU32::new(0.0_f32.to_bits()),
            gate_open: AtomicBool::new(false),
            capture_rate: AtomicU32::new(SR),
            capture_channels: AtomicU32::new(1),
            capture_tier: AtomicU32::new(1),
            denoise_state: AtomicU32::new(0),
            preset_id: AtomicU32::new(MicPreset::Balanced.as_u32()),
            gain_db_bits: AtomicU32::new(0.0_f32.to_bits()),
            gate_mode: AtomicU32::new(NoiseGate::Medium.as_u32()),
            tone_id: AtomicU32::new(VoiceTone::Natural.as_u32()),
            leveler_id: AtomicU32::new(VoiceLeveler::Gentle.as_u32()),
            channel_mode_id: Arc::new(AtomicU32::new(MicChannelMode::Auto.as_u32())),
            bypass_denoise: AtomicBool::new(false),
            monitor_enabled: AtomicBool::new(false),
            health: AtomicU32::new(0),
            active_device_label: Mutex::new(String::new()),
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

    pub fn mic_peaks(&self) -> (f32, f32) {
        (
            f32::from_bits(self.mic_in_peak_db.load(Ordering::Relaxed)),
            f32::from_bits(self.mic_out_peak_db.load(Ordering::Relaxed)),
        )
    }

    pub fn denoise_telemetry(&self) -> (f32, f32, bool) {
        (
            f32::from_bits(self.noise_reduction_db.load(Ordering::Relaxed)),
            f32::from_bits(self.lsnr_db.load(Ordering::Relaxed)),
            self.gate_open.load(Ordering::Relaxed),
        )
    }

    pub fn stream_info(&self) -> (u32, u32, u32) {
        (
            self.capture_rate.load(Ordering::Relaxed),
            self.capture_channels.load(Ordering::Relaxed),
            self.capture_tier.load(Ordering::Relaxed),
        )
    }

    pub fn active_device(&self) -> String {
        self.active_device_label
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    fn set_active_device(&self, name: &str) {
        if let Ok(mut g) = self.active_device_label.lock() {
            *g = name.to_owned();
        }
    }

    pub fn health_state(&self) -> u32 {
        self.health.load(Ordering::Relaxed)
    }

    pub fn set_preset(&self, preset: MicPreset) {
        self.preset_id.store(preset.as_u32(), Ordering::Relaxed);
    }

    pub fn set_gain_db(&self, db: f32) {
        let clamped = if db.is_finite() {
            db.clamp(-12.0, 20.0)
        } else {
            0.0
        };
        self.gain_db_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
    }

    pub fn set_gate(&self, gate: NoiseGate) {
        self.gate_mode.store(gate.as_u32(), Ordering::Relaxed);
    }

    pub fn set_tone(&self, tone: VoiceTone) {
        self.tone_id.store(tone.as_u32(), Ordering::Relaxed);
    }

    pub fn set_leveler(&self, leveler: VoiceLeveler) {
        self.leveler_id.store(leveler.as_u32(), Ordering::Relaxed);
    }

    pub fn set_channel_mode(&self, mode: MicChannelMode) {
        self.channel_mode_id
            .store(mode.as_u32(), Ordering::Relaxed);
    }

    pub fn set_bypass_denoise(&self, bypass: bool) {
        self.bypass_denoise.store(bypass, Ordering::Relaxed);
    }

    pub fn apply_dsp_params(&self, params: MicDspParams, channel_mode: MicChannelMode) {
        self.set_preset(params.preset);
        self.set_gate(params.noise_gate);
        self.set_tone(params.tone);
        self.set_leveler(params.leveler);
        self.set_gain_db(params.gain_db);
        self.set_bypass_denoise(params.bypass_denoise);
        self.set_channel_mode(channel_mode);
    }

    fn current_params(&self) -> MicDspParams {
        MicDspParams {
            preset: MicPreset::from_u32(self.preset_id.load(Ordering::Relaxed)),
            noise_gate: NoiseGate::from_u32(self.gate_mode.load(Ordering::Relaxed)),
            tone: VoiceTone::from_u32(self.tone_id.load(Ordering::Relaxed)),
            leveler: VoiceLeveler::from_u32(self.leveler_id.load(Ordering::Relaxed)),
            gain_db: f32::from_bits(self.gain_db_bits.load(Ordering::Relaxed)).clamp(-12.0, 20.0),
            bypass_denoise: self.bypass_denoise.load(Ordering::Relaxed),
        }
    }

    fn reset_levels_to_silence(&self) {
        let floor = (-90.0_f32).to_bits();
        self.mic_in_db.store(floor, Ordering::Relaxed);
        self.mic_out_db.store(floor, Ordering::Relaxed);
        self.mic_in_peak_db.store(floor, Ordering::Relaxed);
        self.mic_out_peak_db.store(floor, Ordering::Relaxed);
        self.noise_reduction_db
            .store(0.0_f32.to_bits(), Ordering::Relaxed);
        self.gate_open.store(false, Ordering::Relaxed);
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

pub(crate) fn same_device_name(a: &str, b: &str) -> bool {
    let a_t = a.trim();
    let b_t = b.trim();
    if a_t.is_empty() || b_t.is_empty() {
        return false;
    }
    if a_t.eq_ignore_ascii_case(b_t) {
        return true;
    }
    let ka = normalize_device_key(a_t);
    let kb = normalize_device_key(b_t);
    !ka.is_empty() && ka == kb
}

pub(crate) fn pick_real_output_name(
    preferred: Option<&str>,
    default: Option<&str>,
    all_outputs: &[String],
) -> Result<String> {
    if let Some(pref) = preferred.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(exact) = all_outputs
            .iter()
            .find(|o| o.as_str() == pref && !crate::cable::destination(o))
        {
            return Ok(exact.clone());
        }
        let pref_key = normalize_device_key(pref);
        if !pref_key.is_empty() {
            if let Some(norm) = all_outputs.iter().find(|o| {
                !o.trim().is_empty()
                    && !crate::cable::destination(o)
                    && normalize_device_key(o) == pref_key
            }) {
                return Ok(norm.clone());
            }
        }
    }

    if let Some(def) = default.map(str::trim).filter(|s| !s.is_empty()) {
        if !crate::cable::destination(def) {
            if let Some(exact) = all_outputs.iter().find(|o| o.as_str() == def) {
                return Ok(exact.clone());
            }
            return Ok(def.to_owned());
        }
    }

    if let Some(first_real) = all_outputs
        .iter()
        .find(|o| !o.trim().is_empty() && !crate::cable::destination(o))
    {
        return Ok(first_real.clone());
    }

    if all_outputs.iter().any(|o| crate::cable::destination(o))
        || default.is_some_and(|d| crate::cable::destination(d.trim()))
    {
        anyhow::bail!("Chỉ thấy cổng ảo VB-CABLE; hãy cắm tai nghe/loa để nghe thử");
    }

    anyhow::bail!("Không tìm thấy thiết bị phát để nghe thử")
}

fn sink_max_depth(rate: u32) -> usize {
    (rate as usize * 100 / 1000).max(FRAME * 2)
}

fn sink_target_depth(rate: u32) -> usize {
    (rate as usize * 15 / 1000).max(FRAME)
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
            target_depth: sink_target_depth(opened.rate),
            max_depth,
            scratch: Vec::with_capacity(1024),
        }
    }

    fn send(&mut self, frame: &[f32]) {
        if self.broken.load(Ordering::Relaxed) {
            return;
        }
        // Nudge the resampling ratio to follow independent hardware clocks;
        // this keeps output queues around 15 ms rather than slowly drifting.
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
                self.target_depth = sink_target_depth(reopened.rate);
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
                    crate::diagnostics::flag_output_stream_error(format!(
                        "mic sink \"{}\" heal failed: {err:#}",
                        self.name
                    ));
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
    let allow_nonpackaged_self = |root: &RegKey, base_path: &str| {
        let exe_key_hint = std::env::current_exe()
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "#").to_ascii_lowercase())
            .unwrap_or_default();
        if let Ok(np) = root.open_subkey_with_flags(base_path, KEY_READ | KEY_WRITE) {
            for sub_name in np.enum_keys().flatten() {
                let low = sub_name.to_ascii_lowercase();
                if low.contains("truongphatdpi.exe")
                    || (!exe_key_hint.is_empty() && low == exe_key_hint)
                {
                    if let Ok(sub) = np.open_subkey_with_flags(&sub_name, KEY_READ | KEY_WRITE) {
                        let cur = sub.get_value::<String, _>("Value").unwrap_or_default();
                        if cur.trim().eq_ignore_ascii_case("Deny") {
                            let _ = sub.set_value("Value", &"Allow");
                        }
                    }
                }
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
    allow_nonpackaged_self(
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
        allow_nonpackaged_self(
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

pub(crate) fn decode_channel_samples(
    bytes: &[u8],
    channels: usize,
    bits: u16,
    valid_bits: u16,
    is_float: bool,
    out_ch: &mut [f32],
) -> usize {
    let bps = usize::from(bits / 8);
    if channels == 0 || bps == 0 || bits % 8 != 0 || bytes.len() < channels * bps {
        return 0;
    }
    let valid = if valid_bits == 0 || valid_bits > bits {
        bits
    } else {
        valid_bits
    };
    let count = channels.min(out_ch.len());
    for (ch, slot) in out_ch[..count].iter_mut().enumerate() {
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
            return 0;
        };
        *slot = sanitize_sample(val);
    }
    count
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
    let mut stack = [0.0_f32; 16];
    let mut heap = Vec::new();
    let buf: &mut [f32] = if channels <= stack.len() {
        &mut stack
    } else {
        heap.resize(channels, 0.0);
        &mut heap
    };
    let n = decode_channel_samples(bytes, channels, bits, valid_bits, is_float, buf);
    if n == 0 || n != channels {
        return None;
    }
    let sum: f32 = buf[..n].iter().copied().sum();
    Some(sanitize_sample(sum / n as f32))
}

pub(crate) struct ChannelDownmixer {
    mode_id: Arc<AtomicU32>,
    e_l: f32,
    e_r: f32,
    corr: f32,
    w_l: f32,
    w_r: f32,
}

impl ChannelDownmixer {
    pub(crate) fn new(mode_id: Arc<AtomicU32>) -> Self {
        Self {
            mode_id,
            e_l: 0.0,
            e_r: 0.0,
            corr: 0.0,
            w_l: 0.5,
            w_r: 0.5,
        }
    }

    pub(crate) fn mix(&mut self, ch: &[f32]) -> f32 {
        if ch.is_empty() {
            return 0.0;
        }
        if ch.len() == 1 {
            return sanitize_sample(ch[0]);
        }
        let mode = MicChannelMode::from_u32(self.mode_id.load(Ordering::Relaxed));
        let l = sanitize_sample(ch[0]);
        let r = sanitize_sample(ch[1]);
        if ch.len() == 2 {
            let (target_l, target_r) = match mode {
                MicChannelMode::LeftOnly => (1.0_f32, 0.0_f32),
                MicChannelMode::RightOnly => (0.0_f32, 1.0_f32),
                MicChannelMode::SumMono => (0.5_f32, 0.5_f32),
                MicChannelMode::Auto => {
                    let energy = l * l + r * r;
                    if energy > 1e-9 {
                        const EMA: f32 = 0.995;
                        self.e_l = flush_denormal(self.e_l * EMA + (l * l) * (1.0 - EMA));
                        self.e_r = flush_denormal(self.e_r * EMA + (r * r) * (1.0 - EMA));
                        self.corr = flush_denormal(self.corr * EMA + (l * r) * (1.0 - EMA));
                    }
                    if self.e_l > 1e-7 && self.e_l > self.e_r * 16.0 {
                        (1.0, 0.0)
                    } else if self.e_r > 1e-7 && self.e_r > self.e_l * 16.0 {
                        (0.0, 1.0)
                    } else if self.e_l > 1e-7
                        && self.e_r > 1e-7
                        && self.corr < -0.35 * (self.e_l * self.e_r).sqrt()
                    {
                        (0.5, -0.5)
                    } else {
                        (0.5, 0.5)
                    }
                }
            };
            const SLEW: f32 = 0.005;
            self.w_l += (target_l - self.w_l) * SLEW;
            self.w_r += (target_r - self.w_r) * SLEW;
            return sanitize_sample(l * self.w_l + r * self.w_r);
        }

        match mode {
            MicChannelMode::LeftOnly => l,
            MicChannelMode::RightOnly => r,
            MicChannelMode::Auto | MicChannelMode::SumMono => {
                let sum: f32 = ch.iter().copied().map(sanitize_sample).sum();
                sanitize_sample(sum / ch.len() as f32)
            }
        }
    }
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
    let hns = def_period.max(min_period).max(100_000);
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

    // Tầng 1: EventsShared với MixFormat gốc (đánh thức theo chu kỳ phần cứng ~10 ms).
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
                            tier: 1,
                        });
                    }
                }
                Err(e) => record_err(format!("T1 events native: {e}")),
            }
        }
    }

    // Tầng 2: PollingShared với MixFormat gốc.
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
                            tier: 2,
                        });
                    }
                }
                Err(e) => record_err(format!("T2 polling native: {e}")),
            }
        }
    }

    // Tầng 3: EventsShared autoconvert (ưu tiên giữ số kênh mix để chọn kênh L/R).
    let mut t3_specs: Vec<(u32, usize)> = Vec::new();
    for rate in [SR, 44_100, 16_000] {
        if !t3_specs.contains(&(rate, mix_channels)) {
            t3_specs.push((rate, mix_channels));
        }
        if mix_channels != 1 && !t3_specs.contains(&(rate, 1)) {
            t3_specs.push((rate, 1));
        }
    }
    for (rate, ch) in t3_specs {
        if let Ok(mut client) = device.get_iaudioclient() {
            let fmt = WaveFormat::new(32, 32, SampleType::Float, rate as usize, ch, None);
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
                Err(e) => record_err(format!("T3 events f32/{rate}Hz/{ch}ch: {e}")),
            }
        }
    }

    // Tầng 4: PollingShared autoconvert qua 48kHz, 44.1kHz (DAC), và 16kHz (Bluetooth HFP).
    let mut t4_specs: Vec<(u32, usize, SampleType, usize)> = Vec::new();
    let mut push_spec = |rate: u32, ch: usize, st: SampleType, bits: usize| {
        let ch = ch.max(1);
        let key_st = matches!(st, SampleType::Float);
        if !t4_specs
            .iter()
            .any(|&(r, c, s, b)| r == rate && c == ch && matches!(s, SampleType::Float) == key_st && b == bits)
        {
            t4_specs.push((rate, ch, st, bits));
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

    for (rate, ch, st, bits) in t4_specs {
        if let Ok(mut client) = device.get_iaudioclient() {
            let fmt = WaveFormat::new(bits, bits, st, rate as usize, ch, None);
            let mode = StreamMode::PollingShared {
                autoconvert: true,
                buffer_duration_hns: 100_000,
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
                                tier: 4,
                            });
                        }
                    }
                }
                Err(e) => record_err(format!("T4 polling {st:?}/{bits}/{rate}Hz/{ch}ch: {e}")),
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

    fn set_fallback(&self, fallback_name: &str) {
        self.reconnecting.store(false, Ordering::Relaxed);
        self.meters.health.store(4, Ordering::Relaxed);
        self.meters.set_active_device(fallback_name);
    }

    fn set_primary_restored(&self, primary_name: &str) {
        self.reconnecting.store(false, Ordering::Relaxed);
        self.meters.health.store(0, Ordering::Relaxed);
        self.meters.set_active_device(primary_name);
    }

    fn set_stream_meta(&self, rate: u32, channels: usize, tier: u8) {
        self.meters.capture_rate.store(rate, Ordering::Relaxed);
        self.meters
            .capture_channels
            .store(channels as u32, Ordering::Relaxed);
        self.meters
            .capture_tier
            .store(u32::from(tier), Ordering::Relaxed);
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
    pub hw_rate: u32,
    pub hw_channels: u32,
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

struct CaptureOptions {
    observer: Option<CaptureObserver>,
    channel_mode: Arc<AtomicU32>,
    consumer_thread: Option<Arc<Mutex<Option<thread::Thread>>>>,
    allow_fallback: bool,
    suppress_diagnostics: bool,
}

impl CaptureOptions {
    fn plain(channel_mode: Arc<AtomicU32>) -> Self {
        Self {
            observer: None,
            channel_mode,
            consumer_thread: None,
            allow_fallback: false,
            suppress_diagnostics: true,
        }
    }
}

fn unpark_consumer(consumer: Option<&Arc<Mutex<Option<thread::Thread>>>>) {
    if let Some(slot) = consumer {
        if let Ok(guard) = slot.lock() {
            if let Some(t) = guard.as_ref() {
                t.unpark();
            }
        }
    }
}

fn find_fallback_capture_device(exclude_name: &str) -> Option<String> {
    let (inputs, _, default_mic, _) = devices();
    if !default_mic.is_empty()
        && !crate::cable::source(&default_mic)
        && !same_device_name(&default_mic, exclude_name)
        && inputs.iter().any(|n| same_device_name(n, &default_mic))
    {
        return Some(default_mic);
    }
    inputs
        .into_iter()
        .find(|n| !crate::cable::source(n) && !same_device_name(n, exclude_name))
}

fn is_wasapi_capture_present(mic_name: &str) -> bool {
    let Ok(enumerator) = wasapi::DeviceEnumerator::new() else {
        return false;
    };
    let Ok(devices) = enumerator.get_device_collection(wasapi::Direction::Capture) else {
        return false;
    };
    find_wasapi_capture_device(&devices, mic_name).is_ok()
}

fn try_open_cpal_mic(
    mic_name: &str,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
    fixed_rate: Option<u32>,
    channel_mode: Arc<AtomicU32>,
    consumer_thread: Option<Arc<Mutex<Option<thread::Thread>>>>,
    suppress_diagnostics: bool,
) -> Result<(Stream, u32, u32)> {
    let host = cpal::default_host();
    let mic = find_device(&host, mic_name, true)?;
    let default_res = mic.default_input_config();
    let configs = collect_stream_configs(
        default_res.as_ref().ok().copied(),
        mic.supported_input_configs().ok().into_iter().flatten(),
        false,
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
        let channels = u32::from(cfg.channels());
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
            Arc::clone(&channel_mode),
            consumer_thread.clone(),
            suppress_diagnostics,
        ) {
            Ok(stream) => match stream.play() {
                Ok(()) => return Ok((stream, fixed_rate.unwrap_or(input_rate), channels)),
                Err(e) => last_err = format!("Bắt đầu CPAL mic: {e}"),
            },
            Err(e) => last_err = format!("{e:#}"),
        }
    }
    anyhow::bail!("{last_err}")
}

#[allow(clippy::too_many_arguments)]
fn spawn_cpal_supervisor(
    mic_name: String,
    queue: Arc<ArrayQueue<f32>>,
    worker_stop: Arc<AtomicBool>,
    caller_stop: Arc<AtomicBool>,
    initial_stream: Stream,
    initial_broken: Arc<AtomicBool>,
    fixed_rate: u32,
    observer: Option<CaptureObserver>,
    channel_mode: Arc<AtomicU32>,
    consumer_thread: Option<Arc<Mutex<Option<thread::Thread>>>>,
    suppress_diagnostics: bool,
) -> Result<JoinHandle<()>> {
    thread::Builder::new()
        .name("tpdpi-mic-cpal".into())
        .spawn(move || {
            let need_uninit = classify_com_init(wasapi::initialize_mta().0).unwrap_or(false);
            let _com = ComMtaGuard(need_uninit);
            let _mmcss = MmcssGuard::enter();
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
                if !suppress_diagnostics {
                    crate::elevate::log(&format!(
                        "mic: CPAL stream error, auto-reconnecting \"{mic_name}\""
                    ));
                }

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
                        Arc::clone(&channel_mode),
                        consumer_thread.clone(),
                        suppress_diagnostics,
                    ) {
                        Ok((new_stream, _, ch)) => {
                            stream = Some(new_stream);
                            broken = next_broken;
                            reconnect_fails = 0;
                            if let Some(obs) = &observer {
                                obs.set_reconnecting(false);
                                obs.set_stream_meta(fixed_rate, ch as usize, 5);
                            }
                            if !suppress_diagnostics {
                                crate::elevate::log(&format!(
                                    "mic: CPAL reconnected \"{mic_name}\" @ {fixed_rate} Hz"
                                ));
                            }
                            break;
                        }
                        Err(e) => {
                            reconnect_fails = reconnect_fails.saturating_add(1);
                            let err_str = format!("{e:#}");
                            if !suppress_diagnostics && reconnect_fails == 4 {
                                crate::diagnostics::flag_mic_stream_error(format!(
                                    "CPAL \"{mic_name}\": {err_str}"
                                ));
                            }
                            if !suppress_diagnostics
                                && (reconnect_fails <= 5 || reconnect_fails % 60 == 0)
                            {
                                crate::elevate::log(&format!(
                                    "mic: CPAL reconnect #{reconnect_fails} failed: {err_str}"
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
    let mode = Arc::new(AtomicU32::new(MicChannelMode::Auto.as_u32()));
    start_mic_capture_inner(mic_name, queue, stop, CaptureOptions::plain(mode))
}

pub(crate) fn start_mic_capture_with_mode(
    mic_name: &str,
    queue: Arc<ArrayQueue<f32>>,
    stop: Arc<AtomicBool>,
    channel_mode: Arc<AtomicU32>,
    consumer_thread: Option<Arc<Mutex<Option<thread::Thread>>>>,
) -> Result<MicCaptureHandle> {
    start_mic_capture_inner(
        mic_name,
        queue,
        stop,
        CaptureOptions {
            observer: None,
            channel_mode,
            consumer_thread,
            allow_fallback: false,
            suppress_diagnostics: true,
        },
    )
}

fn start_mic_capture_inner(
    mic_name: &str,
    queue: Arc<ArrayQueue<f32>>,
    caller_stop: Arc<AtomicBool>,
    opts: CaptureOptions,
) -> Result<MicCaptureHandle> {
    ensure_windows_mic_access();

    let worker_stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(u32, usize, u8), String>>(1);
    let CaptureOptions {
        observer,
        channel_mode,
        consumer_thread,
        allow_fallback,
        suppress_diagnostics,
    } = opts;
    let wasapi_channel_mode = Arc::clone(&channel_mode);
    let wasapi_consumer = consumer_thread.clone();
    let wasapi_observer = observer.as_ref().map(|obs| CaptureObserver {
        meters: Arc::clone(&obs.meters),
        reconnecting: Arc::clone(&obs.reconnecting),
        capture_dead: Arc::clone(&obs.capture_dead),
        error_detail: Arc::clone(&obs.error_detail),
    });

    let wasapi_worker = {
        let primary_name = mic_name.to_owned();
        let queue = Arc::clone(&queue);
        let worker_stop = Arc::clone(&worker_stop);
        let caller_stop = Arc::clone(&caller_stop);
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
                let _mmcss = MmcssGuard::enter();

                let is_stopped = || {
                    worker_stop.load(Ordering::Relaxed) || caller_stop.load(Ordering::Relaxed)
                };

                let mut cap = match open_wasapi_with_retries(
                    &primary_name,
                    3,
                    Duration::from_millis(100),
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
                        if let Some(obs) = &wasapi_observer {
                            obs.set_stream_meta(c.rate, c.channels, c.tier);
                            obs.set_primary_restored(&primary_name);
                        }
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(Ok((c.rate, c.channels, c.tier)));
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
                    observer: wasapi_observer.as_ref(),
                };

                if !suppress_diagnostics {
                    crate::elevate::log(&format!(
                        "mic: WASAPI T{} started name=\"{}\" rate={} ch={} bits={}/{} float={}",
                        cap.tier,
                        primary_name,
                        cap.rate,
                        cap.channels,
                        cap.valid_bits,
                        cap.bits,
                        cap.is_float
                    ));
                }

                let mut active_name = primary_name.clone();
                let mut using_fallback = false;
                let mut last_primary_probe = Instant::now();
                let mut bytes: VecDeque<u8> =
                    VecDeque::with_capacity(cap.rate as usize * cap.align);
                let mut raw_frame = vec![0u8; cap.align.max(4)];
                let mut ch_samples = vec![0.0_f32; cap.channels.max(16)];
                let mut downmixer = ChannelDownmixer::new(Arc::clone(&wasapi_channel_mode));
                let mut mono_in = Vec::with_capacity(2048);
                let mut mono_48k = Vec::with_capacity(2048);
                let mut resampler = Resampler::new(cap.rate, SR);
                let mut reconnect_fails = 0u32;

                while !is_stopped() {
                    if let Some(ev) = &cap.event {
                        let _ = ev.wait_for_event(50);
                    } else {
                        thread::sleep(Duration::from_millis(4));
                    }
                    if is_stopped() {
                        break;
                    }

                    if using_fallback
                        && allow_fallback
                        && last_primary_probe.elapsed() >= Duration::from_secs(2)
                    {
                        last_primary_probe = Instant::now();
                        if is_wasapi_capture_present(&primary_name) {
                            if let Ok(primary_cap) = try_open_wasapi_mic_once(&primary_name) {
                                if primary_cap.client.start_stream().is_ok() {
                                    let _ = cap.client.stop_stream();
                                    cap = primary_cap;
                                    using_fallback = false;
                                    active_name = primary_name.clone();
                                    bytes.clear();
                                    raw_frame.resize(cap.align.max(4), 0);
                                    ch_samples.resize(cap.channels.max(16), 0.0);
                                    resampler = Resampler::new(cap.rate, SR);
                                    if let Some(obs) = &wasapi_observer {
                                        obs.set_stream_meta(cap.rate, cap.channels, cap.tier);
                                        obs.set_primary_restored(&primary_name);
                                    }
                                    if !suppress_diagnostics {
                                        crate::elevate::log(&format!(
                                            "mic: primary \"{primary_name}\" restored T{} @ {} Hz",
                                            cap.tier, cap.rate
                                        ));
                                    }
                                }
                            }
                        }
                    }

                    match cap.capture.read_from_device_to_deque(&mut bytes) {
                        Ok(_) => {
                            reconnect_fails = 0;
                            let max_bytes =
                                ((cap.rate as usize / 5) * cap.align).max(cap.align * 64);
                            if bytes.len() > max_bytes {
                                let excess_frames = (bytes.len() - max_bytes) / cap.align;
                                bytes.drain(..excess_frames * cap.align);
                            }
                            if ch_samples.len() < cap.channels {
                                ch_samples.resize(cap.channels, 0.0);
                            }
                            mono_in.clear();
                            while bytes.len() >= cap.align {
                                for slot in &mut raw_frame[..cap.align] {
                                    *slot = bytes.pop_front().unwrap();
                                }
                                let n_ch = decode_channel_samples(
                                    &raw_frame[..cap.align],
                                    cap.channels,
                                    cap.bits,
                                    cap.valid_bits,
                                    cap.is_float,
                                    &mut ch_samples,
                                );
                                if n_ch > 0 {
                                    mono_in.push(downmixer.mix(&ch_samples[..n_ch]));
                                }
                            }
                            if !mono_in.is_empty() {
                                mono_48k.clear();
                                resampler.process(&mono_in, &mut mono_48k);
                                for &s in &mono_48k {
                                    let _ = queue.force_push(sanitize_sample(s));
                                }
                                unpark_consumer(wasapi_consumer.as_ref());
                            }
                        }
                        Err(read_err) => {
                            let _ = cap.client.stop_stream();
                            if let Some(obs) = &wasapi_observer {
                                obs.set_reconnecting(true);
                                obs.set_error(format!("Lỗi đọc mic \"{active_name}\": {read_err}"));
                            }
                            if !suppress_diagnostics {
                                crate::elevate::log(&format!(
                                    "mic: read error ({read_err}), auto-reconnecting \"{active_name}\""
                                ));
                            }
                            bytes.clear();
                            let mut recovered = None;
                            let mut recovered_name = primary_name.clone();
                            let mut recovered_is_fallback = false;

                            while !is_stopped() {
                                let delay_ms = if reconnect_fails < 4 {
                                    [200, 400, 600, 800][reconnect_fails as usize]
                                } else {
                                    2_000
                                };
                                sleep_interruptible(
                                    &worker_stop,
                                    Some(&caller_stop),
                                    Duration::from_millis(delay_ms),
                                );
                                if is_stopped() {
                                    break;
                                }

                                match open_wasapi_with_retries(
                                    &primary_name,
                                    1,
                                    Duration::from_millis(80),
                                    &worker_stop,
                                    Some(&caller_stop),
                                ) {
                                    Ok(new_cap) if new_cap.client.start_stream().is_ok() => {
                                        recovered = Some(new_cap);
                                        recovered_name = primary_name.clone();
                                        recovered_is_fallback = false;
                                        break;
                                    }
                                    Ok(_) => {
                                        reconnect_fails = reconnect_fails.saturating_add(1);
                                    }
                                    Err(e) => {
                                        reconnect_fails = reconnect_fails.saturating_add(1);
                                        if !suppress_diagnostics && reconnect_fails == 4 {
                                            crate::diagnostics::flag_mic_stream_error(format!(
                                                "WASAPI \"{primary_name}\": {e}"
                                            ));
                                        }
                                        if !suppress_diagnostics
                                            && (reconnect_fails <= 5 || reconnect_fails % 60 == 0)
                                        {
                                            crate::elevate::log(&format!(
                                                "mic: reconnect #{reconnect_fails} failed: {e}"
                                            ));
                                        }
                                    }
                                }

                                if allow_fallback && reconnect_fails >= 4 {
                                    if let Some(fb_name) = find_fallback_capture_device(&primary_name)
                                    {
                                        if let Ok(fb_cap) = try_open_wasapi_mic_once(&fb_name) {
                                            if fb_cap.client.start_stream().is_ok() {
                                                recovered = Some(fb_cap);
                                                recovered_name = fb_name;
                                                recovered_is_fallback = true;
                                                break;
                                            }
                                        }
                                    }
                                }
                            }

                            if let Some(new_cap) = recovered {
                                using_fallback = recovered_is_fallback;
                                active_name = recovered_name.clone();
                                last_primary_probe = Instant::now();
                                if !suppress_diagnostics {
                                    if using_fallback {
                                        crate::elevate::log(&format!(
                                            "mic: primary \"{primary_name}\" missing, switched to fallback \"{active_name}\" T{} @ {} Hz",
                                            new_cap.tier, new_cap.rate
                                        ));
                                    } else {
                                        crate::elevate::log(&format!(
                                            "mic: reconnected \"{active_name}\" T{} @ {} Hz",
                                            new_cap.tier, new_cap.rate
                                        ));
                                    }
                                }
                                resampler = Resampler::new(new_cap.rate, SR);
                                raw_frame.resize(new_cap.align.max(4), 0);
                                ch_samples.resize(new_cap.channels.max(16), 0.0);
                                cap = new_cap;
                                reconnect_fails = 0;
                                if let Some(obs) = &wasapi_observer {
                                    obs.set_stream_meta(cap.rate, cap.channels, cap.tier);
                                    if using_fallback {
                                        obs.set_fallback(&active_name);
                                    } else {
                                        obs.set_primary_restored(&primary_name);
                                    }
                                }
                            } else {
                                if is_stopped() {
                                    worker_stop.store(true, Ordering::Relaxed);
                                } else if let Some(obs) = &wasapi_observer {
                                    obs.set_error(format!(
                                        "Thu mic \"{primary_name}\" bị ngắt kết nối không khôi phục được"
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
        Ok(Ok((hw_rate, hw_channels, _tier))) => Ok(MicCaptureHandle {
            stop: worker_stop,
            worker: Some(wasapi_worker),
            input_rate: SR,
            hw_rate,
            hw_channels: hw_channels as u32,
        }),
        Ok(Err(wasapi_err)) => {
            worker_stop.store(true, Ordering::Relaxed);
            wasapi_worker.thread().unpark();
            let _ = wasapi_worker.join();
            if !suppress_diagnostics {
                crate::elevate::log(&format!(
                    "mic: WASAPI open failed ({wasapi_err}), trying CPAL fallback"
                ));
            }
            let cpal_stop = Arc::new(AtomicBool::new(false));
            let cpal_broken = Arc::new(AtomicBool::new(false));
            match try_open_cpal_mic(
                mic_name,
                Arc::clone(&queue),
                Arc::clone(&cpal_broken),
                None,
                Arc::clone(&channel_mode),
                consumer_thread.clone(),
                suppress_diagnostics,
            ) {
                Ok((stream, cpal_rate, hw_channels)) => {
                    if let Some(obs) = &observer {
                        obs.set_stream_meta(cpal_rate, hw_channels as usize, 5);
                        obs.set_primary_restored(mic_name);
                    }
                    let cpal_worker = spawn_cpal_supervisor(
                        mic_name.to_owned(),
                        queue,
                        Arc::clone(&cpal_stop),
                        caller_stop,
                        stream,
                        cpal_broken,
                        cpal_rate,
                        observer,
                        channel_mode,
                        consumer_thread,
                        suppress_diagnostics,
                    )?;
                    Ok(MicCaptureHandle {
                        stop: cpal_stop,
                        worker: Some(cpal_worker),
                        input_rate: cpal_rate,
                        hw_rate: cpal_rate,
                        hw_channels,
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

pub struct MicInputProbe {
    pub mic_name: String,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    pub in_db: Arc<AtomicU32>,
    pub in_peak_db: Arc<AtomicU32>,
    pub rate: Arc<AtomicU32>,
    pub channels: Arc<AtomicU32>,
    pub channel_mode_id: Arc<AtomicU32>,
    pub ready: Arc<AtomicBool>,
    pub failed: Arc<AtomicBool>,
}

impl MicInputProbe {
    pub fn start(mic_name: String, channel_mode: MicChannelMode) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let in_db = Arc::new(AtomicU32::new((-90.0_f32).to_bits()));
        let in_peak_db = Arc::new(AtomicU32::new((-90.0_f32).to_bits()));
        let rate = Arc::new(AtomicU32::new(0));
        let channels = Arc::new(AtomicU32::new(0));
        let channel_mode_id = Arc::new(AtomicU32::new(channel_mode.as_u32()));
        let ready = Arc::new(AtomicBool::new(false));
        let failed = Arc::new(AtomicBool::new(false));

        let worker_name = mic_name.clone();
        let w_stop = Arc::clone(&stop);
        let w_in_db = Arc::clone(&in_db);
        let w_peak_db = Arc::clone(&in_peak_db);
        let w_rate = Arc::clone(&rate);
        let w_ch = Arc::clone(&channels);
        let w_mode = Arc::clone(&channel_mode_id);
        let w_ready = Arc::clone(&ready);
        let w_failed = Arc::clone(&failed);

        let worker = thread::Builder::new()
            .name("tpdpi-mic-probe".into())
            .spawn(move || {
                let queue = Arc::new(ArrayQueue::<f32>::new(8192));
                let consumer_slot = Arc::new(Mutex::new(Some(thread::current())));
                let handle = match start_mic_capture_inner(
                    &worker_name,
                    Arc::clone(&queue),
                    Arc::clone(&w_stop),
                    CaptureOptions {
                        observer: None,
                        channel_mode: w_mode,
                        consumer_thread: Some(consumer_slot),
                        allow_fallback: false,
                        suppress_diagnostics: true,
                    },
                ) {
                    Ok(h) => h,
                    Err(_) => {
                        w_failed.store(true, Ordering::Relaxed);
                        return;
                    }
                };
                w_rate.store(handle.hw_rate, Ordering::Relaxed);
                w_ch.store(handle.hw_channels, Ordering::Relaxed);
                w_ready.store(true, Ordering::Relaxed);

                let window_len = (handle.input_rate as usize / 50).max(FRAME);
                let mut buf = Vec::with_capacity(window_len * 2);
                let mut last_audio = Instant::now();
                while !w_stop.load(Ordering::Relaxed) {
                    while let Some(s) = queue.pop() {
                        buf.push(sanitize_sample(s));
                        if buf.len() >= window_len * 2 {
                            break;
                        }
                    }
                    if buf.len() >= window_len {
                        let rms = rms_db(buf.iter().copied());
                        let peak = peak_db(buf.iter().copied());
                        w_in_db.store(rms.to_bits(), Ordering::Relaxed);
                        w_peak_db.store(peak.to_bits(), Ordering::Relaxed);
                        buf.clear();
                        last_audio = Instant::now();
                    } else {
                        if last_audio.elapsed() >= Duration::from_millis(180) {
                            let floor = (-90.0_f32).to_bits();
                            w_in_db.store(floor, Ordering::Relaxed);
                            w_peak_db.store(floor, Ordering::Relaxed);
                        }
                        thread::park_timeout(Duration::from_millis(20));
                    }
                }
                handle.stop_async();
            })
            .ok();

        Self {
            mic_name,
            stop,
            worker,
            in_db,
            in_peak_db,
            rate,
            channels,
            channel_mode_id,
            ready,
            failed,
        }
    }

    pub fn set_channel_mode(&self, mode: MicChannelMode) {
        self.channel_mode_id.store(mode.as_u32(), Ordering::Relaxed);
    }

    pub fn levels(&self) -> (f32, f32) {
        (
            f32::from_bits(self.in_db.load(Ordering::Relaxed)),
            f32::from_bits(self.in_peak_db.load(Ordering::Relaxed)),
        )
    }

    pub fn format_info(&self) -> (u32, u32) {
        (
            self.rate.load(Ordering::Relaxed),
            self.channels.load(Ordering::Relaxed),
        )
    }

    pub fn stop_async(mut self) {
        self.stop_and_detach();
    }

    fn stop_and_detach(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(ref w) = self.worker {
            w.thread().unpark();
        }
        if let Some(worker) = self.worker.take() {
            let _ = thread::Builder::new()
                .name("tpdpi-probe-stop".into())
                .spawn(move || {
                    let _ = worker.join();
                });
        }
    }
}

impl Drop for MicInputProbe {
    fn drop(&mut self) {
        self.stop_and_detach();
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
    let hw_rate = handle.hw_rate;
    let hw_ch = handle.hw_channels;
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

    let mut model = create_df_model(MicPreset::Balanced).map_err(|e| anyhow!("DeepFilterNet: {e}"))?;
    let mut chain = VoiceChain::new(MicDspParams::default());
    let frame: [f32; FRAME] = frame_48k[..FRAME].try_into().unwrap();
    let (processed, _tel) = chain.process_with(&mut model, &frame, MicDspParams::default())?;
    let finite = processed.iter().all(|x| x.is_finite());
    anyhow::ensure!(finite, "DeepFilterNet trả về giá trị không hợp lệ");
    Ok(format!(
        "Mic=\"{chosen}\" | hw={hw_rate}Hz/{hw_ch}ch | input_rate={rate} Hz | captured={} samples | DeepFilterNet=OK",
        collected.len()
    ))
}

enum MonitorCmd {
    Enable(OutputSink),
    Disable,
}

pub struct MicRouter {
    stop: Arc<AtomicBool>,
    capture: Option<MicCaptureHandle>,
    worker: Option<JoinHandle<()>>,
    monitor_tx: mpsc::Sender<MonitorCmd>,
    routed_outputs: Vec<String>,
    warnings: Vec<String>,
    errors: mpsc::Receiver<String>,
    pub meters: Arc<AudioMeters>,
}

impl MicRouter {
    pub fn start(
        microphone: &str,
        outputs: &[String],
        params: MicDspParams,
        channel_mode: MicChannelMode,
        monitor_output: Option<String>,
    ) -> Result<Self> {
        anyhow::ensure!(!microphone.trim().is_empty(), "Chưa chọn mic nguồn");
        let outputs = unique(outputs);
        anyhow::ensure!(
            !outputs.is_empty() || monitor_output.is_some(),
            "Chọn ít nhất một cổng đích cho mic"
        );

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
        if !outputs.is_empty() && sinks.is_empty() && monitor_output.is_none() {
            anyhow::bail!("Không mở được cổng mic nào: {}", warnings.join(" | "));
        }

        let initial_monitor = if let Some(ref mon_name) = monitor_output {
            let mon_key = normalize_device_key(mon_name);
            anyhow::ensure!(
                !crate::cable::destination(mon_name),
                "Không thể nghe kiểm âm qua cổng ảo VB-CABLE"
            );
            anyhow::ensure!(
                mon_name != microphone && (mic_key.is_empty() || mon_key != mic_key),
                "Thiết bị kiểm âm trùng với mic nguồn"
            );
            anyhow::ensure!(
                !outputs.iter().any(|o| same_device_name(o, mon_name)),
                "Loa kiểm âm đang trùng với một cổng mic đích (tránh hú/lặp tiếng)"
            );
            Some(OutputSink::from_opened(open_output(&host, mon_name).map_err(
                |e| anyhow!("Mở loa nghe trực tiếp \"{mon_name}\": {e:#}"),
            )?))
        } else {
            None
        };

        let stop = Arc::new(AtomicBool::new(false));
        let input_cap = (SR as usize * 100 / 1000).max(FRAME * 2);
        let input_queue = Arc::new(ArrayQueue::<f32>::new(input_cap));
        let meters = Arc::new(AudioMeters::default());
        meters.apply_dsp_params(params, channel_mode);
        meters.set_active_device(microphone);
        meters
            .monitor_enabled
            .store(initial_monitor.is_some(), Ordering::Relaxed);
        let mic_reconnecting = Arc::new(AtomicBool::new(false));
        let capture_dead = Arc::new(AtomicBool::new(false));
        let capture_err_detail = Arc::new(std::sync::Mutex::new(None));
        let consumer_thread = Arc::new(Mutex::new(None));

        let capture = start_mic_capture_inner(
            microphone,
            Arc::clone(&input_queue),
            Arc::clone(&stop),
            CaptureOptions {
                observer: Some(CaptureObserver {
                    meters: Arc::clone(&meters),
                    reconnecting: Arc::clone(&mic_reconnecting),
                    capture_dead: Arc::clone(&capture_dead),
                    error_detail: Arc::clone(&capture_err_detail),
                }),
                channel_mode: Arc::clone(&meters.channel_mode_id),
                consumer_thread: Some(Arc::clone(&consumer_thread)),
                allow_fallback: true,
                suppress_diagnostics: false,
            },
        )?;
        let input_rate = capture.input_rate;

        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let (error_tx, errors) = mpsc::channel::<String>();
        let (monitor_tx, monitor_rx) = mpsc::channel::<MonitorCmd>();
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
                        params,
                        sinks,
                        initial_monitor,
                        monitor_rx,
                        consumer_thread,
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
            monitor_tx,
            routed_outputs: outputs,
            warnings,
            errors,
            meters,
        })
    }

    pub fn set_live_monitor(&self, enabled: bool, preferred_speaker: Option<&str>) -> Result<()> {
        if !enabled {
            self.meters.monitor_enabled.store(false, Ordering::Relaxed);
            let _ = self.monitor_tx.send(MonitorCmd::Disable);
            return Ok(());
        }
        let (_, all_outputs, _, default_output) = devices();
        let target = pick_real_output_name(preferred_speaker, Some(&default_output), &all_outputs)?;
        anyhow::ensure!(
            !self
                .routed_outputs
                .iter()
                .any(|o| same_device_name(o, &target)),
            "Loa \"{target}\" đang được chọn làm cổng mic đích, hãy chọn tai nghe/loa khác để tránh lặp tiếng"
        );
        let host = cpal::default_host();
        let opened = open_output(&host, &target)
            .map_err(|e| anyhow!("Mở loa nghe trực tiếp \"{target}\": {e:#}"))?;
        let sink = OutputSink::from_opened(opened);
        self.monitor_tx
            .send(MonitorCmd::Enable(sink))
            .map_err(|_| anyhow!("Luồng mic đã dừng"))?;
        self.meters.monitor_enabled.store(true, Ordering::Relaxed);
        Ok(())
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

#[inline]
fn flush_denormal_f64(x: f64) -> f64 {
    if !x.is_finite() || x.abs() < 1e-20 {
        0.0
    } else {
        x
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    pub(crate) z1: f64,
    pub(crate) z2: f64,
}

impl Biquad {
    fn bypass() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn highpass(fs: f64, freq: f64, q: f64) -> Self {
        let w0 = std::f64::consts::TAU * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos_w0) * 0.5) / a0,
            b1: -(1.0 + cos_w0) / a0,
            b2: ((1.0 + cos_w0) * 0.5) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn peaking(fs: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let a0 = 1.0 + alpha / a;
        Self {
            b0: (1.0 + alpha * a) / a0,
            b1: (-2.0 * cos_w0) / a0,
            b2: (1.0 - alpha * a) / a0,
            a1: (-2.0 * cos_w0) / a0,
            a2: (1.0 - alpha / a) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn highshelf(fs: f64, freq: f64, q: f64, gain_db: f64) -> Self {
        let a = 10.0_f64.powf(gain_db / 40.0);
        let w0 = std::f64::consts::TAU * freq / fs;
        let cos_w0 = w0.cos();
        let alpha = w0.sin() / (2.0 * q);
        let beta = 2.0 * a.sqrt() * alpha;
        let a0 = (a + 1.0) - (a - 1.0) * cos_w0 + beta;
        Self {
            b0: (a * ((a + 1.0) + (a - 1.0) * cos_w0 + beta)) / a0,
            b1: (-2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0)) / a0,
            b2: (a * ((a + 1.0) + (a - 1.0) * cos_w0 - beta)) / a0,
            a1: (2.0 * ((a - 1.0) - (a + 1.0) * cos_w0)) / a0,
            a2: ((a + 1.0) - (a - 1.0) * cos_w0 - beta) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn set_coeffs(&mut self, next: Self) {
        self.b0 = next.b0;
        self.b1 = next.b1;
        self.b2 = next.b2;
        self.a1 = next.a1;
        self.a2 = next.a2;
        self.z1 = flush_denormal_f64(self.z1);
        self.z2 = flush_denormal_f64(self.z2);
    }

    #[inline]
    pub(crate) fn step(&mut self, input: f32) -> f32 {
        let x = if input.is_finite() {
            f64::from(input.clamp(-1.0, 1.0))
        } else {
            0.0
        };
        let z1 = flush_denormal_f64(self.z1);
        let z2 = flush_denormal_f64(self.z2);
        let y = flush_denormal_f64(self.b0 * x + z1);
        self.z1 = flush_denormal_f64(self.b1 * x - self.a1 * y + z2);
        self.z2 = flush_denormal_f64(self.b2 * x - self.a2 * y);
        y as f32
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FrameTelemetry {
    pub nr_db: f32,
    pub lsnr_db: f32,
    pub gate_open: bool,
}

pub(crate) struct VoiceChain {
    hpf: Biquad,
    eq1: Biquad,
    eq2: Biquad,
    eq3: Biquad,
    last_tone: VoiceTone,
    gate_gain: f32,
    gate_hold: usize,
    gate_open: bool,
    transient_gain: f32,
    transient_hf_base: f32,
    gain_lin_cur: f32,
    comp_env_db: f32,
    lim_gain: f32,
    last_nr_db: f32,
    last_lsnr_db: f32,
}

impl VoiceChain {
    pub(crate) fn new(params: MicDspParams) -> Self {
        let mut chain = Self {
            hpf: Biquad::bypass(),
            eq1: Biquad::bypass(),
            eq2: Biquad::bypass(),
            eq3: Biquad::bypass(),
            last_tone: params.tone,
            gate_gain: params.noise_gate.floor_gain(),
            gate_hold: 0,
            gate_open: params.noise_gate == NoiseGate::Off,
            transient_gain: 1.0,
            transient_hf_base: 1e-4,
            gain_lin_cur: 10f32.powf(params.gain_db.clamp(-12.0, 20.0) / 20.0),
            comp_env_db: -60.0,
            lim_gain: 1.0,
            last_nr_db: 0.0,
            last_lsnr_db: 0.0,
        };
        chain.configure_tone(params.tone);
        chain
    }

    fn configure_tone(&mut self, tone: VoiceTone) {
        let fs = f64::from(SR);
        let q_bw = std::f64::consts::FRAC_1_SQRT_2;
        match tone {
            VoiceTone::Natural => {
                self.hpf.set_coeffs(Biquad::highpass(fs, 85.0, q_bw));
                self.eq1.set_coeffs(Biquad::bypass());
                self.eq2.set_coeffs(Biquad::bypass());
                self.eq3.set_coeffs(Biquad::bypass());
            }
            VoiceTone::Warm => {
                self.hpf.set_coeffs(Biquad::highpass(fs, 75.0, q_bw));
                self.eq1.set_coeffs(Biquad::peaking(fs, 165.0, 0.9, 2.8));
                self.eq2.set_coeffs(Biquad::peaking(fs, 330.0, 1.4, -2.5));
                self.eq3.set_coeffs(Biquad::highshelf(fs, 5200.0, q_bw, 1.8));
            }
            VoiceTone::Bright => {
                self.hpf.set_coeffs(Biquad::highpass(fs, 95.0, q_bw));
                self.eq1.set_coeffs(Biquad::peaking(fs, 310.0, 1.3, -2.2));
                self.eq2.set_coeffs(Biquad::peaking(fs, 3400.0, 1.0, 3.2));
                self.eq3.set_coeffs(Biquad::highshelf(fs, 6500.0, q_bw, 2.0));
            }
        }
        self.last_tone = tone;
    }

    fn sync_tone(&mut self, tone: VoiceTone) {
        if tone != self.last_tone {
            self.configure_tone(tone);
        }
    }

    pub(crate) fn apply_hpf(&mut self, frame: &[f32; FRAME]) -> [f32; FRAME] {
        let mut out = *frame;
        for s in &mut out {
            *s = sanitize_sample(self.hpf.step(*s));
        }
        out
    }

    fn apply_keyboard_transient_guard(
        &mut self,
        frame: &mut [f32; FRAME],
        preset: MicPreset,
        lsnr: f32,
    ) {
        if preset != MicPreset::Keyboard {
            self.transient_gain = 1.0;
            return;
        }
        if !self.transient_gain.is_finite() {
            self.transient_gain = 1.0;
        }
        if !self.transient_hf_base.is_finite() || self.transient_hf_base <= 0.0 {
            self.transient_hf_base = 1e-4;
        }

        let mut sq = 0.0_f32;
        let mut peak = 0.0_f32;
        let mut hf_sq = 0.0_f32;
        let mut prev = 0.0_f32;
        for (i, &s) in frame.iter().enumerate() {
            let c = sanitize_sample(s);
            sq += c * c;
            peak = peak.max(c.abs());
            if i > 0 {
                let d = c - prev;
                hf_sq += d * d;
            }
            prev = c;
        }
        let rms = (sq / FRAME as f32).sqrt();
        let hf_rms = (hf_sq / (FRAME - 1).max(1) as f32).sqrt();

        let is_transient = lsnr < 1.5
            && peak > 3.0 * rms.max(1e-4)
            && hf_rms > 1.8 * self.transient_hf_base.max(1e-4);

        let target = if is_transient {
            0.15
        } else {
            self.transient_hf_base = self.transient_hf_base * 0.92 + hf_rms.max(1e-5) * 0.08;
            1.0
        };
        let alpha = if is_transient { 0.85 } else { 0.06 };
        let prev_gain = self.transient_gain;
        self.transient_gain += (target - prev_gain) * alpha;
        if (prev_gain - 1.0).abs() > 1e-4 || (self.transient_gain - 1.0).abs() > 1e-4 {
            let ramp_len = if is_transient { 8.0 } else { FRAME as f32 };
            for (i, s) in frame.iter_mut().enumerate() {
                let frac = ((i + 1) as f32 / ramp_len).min(1.0);
                let g = prev_gain + (self.transient_gain - prev_gain) * frac;
                *s = sanitize_sample(*s * g);
            }
        }
    }

    pub(crate) fn apply_gate(
        &mut self,
        frame: &mut [f32; FRAME],
        gate: NoiseGate,
        lsnr: Option<f32>,
    ) {
        if gate == NoiseGate::Off {
            self.gate_gain = 1.0;
            self.gate_hold = 0;
            self.gate_open = true;
            return;
        }
        let floor = gate.floor_gain();
        if !self.gate_gain.is_finite() {
            self.gate_gain = floor;
        }
        let mut sq = 0.0_f32;
        for &s in frame.iter() {
            let c = sanitize_sample(s);
            sq += c * c;
        }
        let rms = (sq / FRAME as f32).sqrt();
        let lsnr_open = lsnr.is_some_and(|v| v.is_finite() && v > gate.lsnr_threshold());
        let rms_open = rms.is_finite() && rms > gate.threshold();

        let target = if lsnr_open || rms_open {
            self.gate_hold = gate.hold_frames();
            self.gate_open = true;
            1.0
        } else if self.gate_hold > 0 {
            self.gate_hold -= 1;
            self.gate_open = true;
            1.0
        } else {
            self.gate_open = false;
            floor
        };

        // 3 ms attack (~48k * 0.003), 85 ms release (~48k * 0.085)
        const ALPHA_ATT: f32 = 0.00692;
        const ALPHA_REL: f32 = 0.000245;
        let alpha = if target > self.gate_gain {
            ALPHA_ATT
        } else {
            ALPHA_REL
        };
        for s in frame.iter_mut() {
            self.gate_gain += (target - self.gate_gain) * alpha;
            *s = sanitize_sample(*s * self.gate_gain);
        }
    }

    fn apply_tone_gain_comp_limit(&mut self, frame: &mut [f32; FRAME], params: MicDspParams) {
        let target_gain_lin = if params.gain_db.is_finite() {
            10f32.powf(params.gain_db.clamp(-12.0, 20.0) / 20.0)
        } else {
            1.0
        };
        if !self.gain_lin_cur.is_finite() || self.gain_lin_cur <= 0.0 {
            self.gain_lin_cur = target_gain_lin;
        }
        if !self.comp_env_db.is_finite() {
            self.comp_env_db = -60.0;
        }
        if !self.lim_gain.is_finite() || self.lim_gain <= 0.0 {
            self.lim_gain = 1.0;
        }

        let use_eq = params.tone != VoiceTone::Natural;
        let (comp_on, thresh_db, ratio, comp_att, comp_rel, makeup_db) = match params.leveler {
            VoiceLeveler::Off => (false, 0.0_f32, 1.0_f32, 0.0_f32, 0.0_f32, 0.0_f32),
            VoiceLeveler::Gentle => (true, -18.0, 2.5, 0.00416, 0.000189, 2.5),
            VoiceLeveler::Broadcast => (true, -22.0, 4.0, 0.00692, 0.000231, 5.5),
        };
        const KNEE_DB: f32 = 6.0;
        const HALF_KNEE: f32 = KNEE_DB * 0.5;
        const LIM_THRESH: f32 = 0.944; // -0.5 dBFS
        const LIM_ATT: f32 = 0.0408; // ~0.5 ms
        const LIM_REL: f32 = 0.00052; // ~40 ms

        let gate_activity = if params.noise_gate == NoiseGate::Off {
            if self.comp_env_db > -52.0 {
                1.0
            } else {
                0.0
            }
        } else {
            ((self.gate_gain - 0.08) / 0.92).clamp(0.0, 1.0)
        };

        for s in frame.iter_mut() {
            let mut v = if s.is_finite() { *s } else { 0.0 };
            if use_eq {
                v = self.eq1.step(v);
                v = self.eq2.step(v);
                v = self.eq3.step(v);
            }
            self.gain_lin_cur += (target_gain_lin - self.gain_lin_cur) * 0.01;
            v *= self.gain_lin_cur;

            if comp_on {
                let in_db = 20.0 * v.abs().max(1e-7).log10();
                let alpha = if in_db > self.comp_env_db {
                    comp_att
                } else {
                    comp_rel
                };
                self.comp_env_db += (in_db - self.comp_env_db) * alpha;
                let over = self.comp_env_db - thresh_db;
                let gr_db = if over <= -HALF_KNEE {
                    0.0
                } else if over >= HALF_KNEE {
                    over * (1.0 - 1.0 / ratio)
                } else {
                    let t = over + HALF_KNEE;
                    (t * t) / (2.0 * KNEE_DB) * (1.0 - 1.0 / ratio)
                };
                let eff_makeup = makeup_db * gate_activity;
                v *= 10f32.powf((eff_makeup - gr_db) / 20.0);
            }

            let abs_v = v.abs();
            let desired_lim = if abs_v > LIM_THRESH {
                LIM_THRESH / abs_v
            } else {
                1.0
            };
            let lim_alpha = if desired_lim < self.lim_gain {
                LIM_ATT
            } else {
                LIM_REL
            };
            self.lim_gain += (desired_lim - self.lim_gain) * lim_alpha;
            v *= self.lim_gain;

            if v.abs() > 0.95 {
                v = v.signum() * (0.95 + 0.04 * ((v.abs() - 0.95) * 25.0).tanh());
            }
            *s = sanitize_sample(v);
        }
    }

    pub(crate) fn process_passthrough(
        &mut self,
        frame: &[f32; FRAME],
        params: MicDspParams,
    ) -> ([f32; FRAME], FrameTelemetry) {
        self.sync_tone(params.tone);
        let mut out = self.apply_hpf(frame);
        self.apply_gate(&mut out, params.noise_gate, None);
        self.apply_tone_gain_comp_limit(&mut out, params);
        self.last_nr_db = 0.0;
        self.last_lsnr_db = 0.0;
        (
            out,
            FrameTelemetry {
                nr_db: 0.0,
                lsnr_db: 0.0,
                gate_open: self.gate_open,
            },
        )
    }

    pub(crate) fn process_with(
        &mut self,
        model: &mut df::tract::DfTract,
        frame: &[f32; FRAME],
        params: MicDspParams,
    ) -> Result<([f32; FRAME], FrameTelemetry)> {
        self.sync_tone(params.tone);
        let filtered = self.apply_hpf(frame);
        if params.bypass_denoise {
            let mut out = filtered;
            self.apply_gate(&mut out, params.noise_gate, None);
            self.apply_tone_gain_comp_limit(&mut out, params);
            self.last_nr_db = 0.0;
            self.last_lsnr_db = 0.0;
            return Ok((
                out,
                FrameTelemetry {
                    nr_db: 0.0,
                    lsnr_db: 0.0,
                    gate_open: self.gate_open,
                },
            ));
        }

        let pre_df_db = rms_db(filtered.iter().copied());
        let mut out = [0.0_f32; FRAME];
        let lsnr = model
            .process(
                ndarray::ArrayView2::from_shape((1, FRAME), &filtered[..])?,
                ndarray::ArrayViewMut2::from_shape((1, FRAME), &mut out[..])?,
            )
            .map_err(|e| anyhow!("DeepFilterNet: {e:#}"))?;
        if out.iter().any(|x| !x.is_finite()) {
            anyhow::bail!("DeepFilterNet trả về mẫu không hợp lệ");
        }

        self.apply_keyboard_transient_guard(&mut out, params.preset, lsnr);
        let post_df_db = rms_db(out.iter().copied());
        let instant_nr = if pre_df_db <= -80.0 && post_df_db <= -80.0 {
            0.0
        } else {
            (pre_df_db - post_df_db).clamp(0.0, 40.0)
        };
        self.last_nr_db = self.last_nr_db * 0.7 + instant_nr * 0.3;
        let lsnr_clean = if lsnr.is_finite() { lsnr } else { 0.0 };
        self.last_lsnr_db = self.last_lsnr_db * 0.6 + lsnr_clean * 0.4;

        self.apply_gate(&mut out, params.noise_gate, Some(lsnr_clean));
        self.apply_tone_gain_comp_limit(&mut out, params);
        Ok((
            out,
            FrameTelemetry {
                nr_db: self.last_nr_db,
                lsnr_db: self.last_lsnr_db,
                gate_open: self.gate_open,
            },
        ))
    }
}

pub(crate) fn create_df_model(preset: MicPreset) -> Result<df::tract::DfTract, String> {
    use df::tract::{DfTract, ReduceMask, RuntimeParams};

    let df_params = cached_df_params()?;
    let runtime = RuntimeParams::default_with_ch(1)
        .with_post_filter(0.0)
        .with_mask_reduce(ReduceMask::MAX);
    let mut model = DfTract::new(df_params, &runtime).map_err(|e| format!("{e:#}"))?;
    if model.hop_size != FRAME || model.sr != SR as usize {
        return Err(format!(
            "Model trả {} Hz/hop {}, yêu cầu {} Hz/hop {}",
            model.sr, model.hop_size, SR, FRAME
        ));
    }
    apply_preset_to_df(&mut model, preset);
    Ok(model)
}

fn update_router_health(
    meters: &AudioMeters,
    failed: bool,
    mic_reconnecting: &AtomicBool,
    sinks: &[OutputSink],
    monitor_sink: Option<&OutputSink>,
) {
    let sink_broken = sinks.iter().any(|s| s.broken.load(Ordering::Relaxed))
        || monitor_sink.is_some_and(|s| s.broken.load(Ordering::Relaxed));
    let cur = meters.health.load(Ordering::Relaxed);
    let code = if failed {
        3
    } else if mic_reconnecting.load(Ordering::Relaxed) {
        1
    } else if sink_broken {
        2
    } else if cur == 4 {
        4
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
    initial_params: MicDspParams,
    mut sinks: Vec<OutputSink>,
    mut monitor_sink: Option<OutputSink>,
    monitor_rx: mpsc::Receiver<MonitorCmd>,
    consumer_thread: Arc<Mutex<Option<thread::Thread>>>,
    meters: Arc<AudioMeters>,
    mic_reconnecting: Arc<AtomicBool>,
    capture_dead: Arc<AtomicBool>,
    capture_err_detail: Arc<std::sync::Mutex<Option<String>>>,
    ready: mpsc::SyncSender<Result<(), String>>,
    error_tx: mpsc::Sender<String>,
) {
    let _mmcss = MmcssGuard::enter();
    if let Ok(mut slot) = consumer_thread.lock() {
        *slot = Some(thread::current());
    }

    let initial_model = match create_df_model(initial_params.preset) {
        Ok(m) => m,
        Err(error) => {
            meters.denoise_state.store(2, Ordering::Relaxed);
            meters.health.store(3, Ordering::Relaxed);
            let _ = ready.send(Err(error));
            return;
        }
    };
    meters.denoise_state.store(1, Ordering::Relaxed);
    let mut active_preset = initial_params.preset;
    let _ = ready.send(Ok(()));
    drop(ready);

    // Discard stale samples queued while DeepFilterNet weights were initializing.
    let keep_startup = (input_rate as usize * 30 / 1000).max(FRAME);
    while input.len() > keep_startup {
        if input.pop().is_none() {
            break;
        }
    }

    let mut chain = VoiceChain::new(initial_params);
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
        while let Ok(cmd) = monitor_rx.try_recv() {
            match cmd {
                MonitorCmd::Enable(sink) => {
                    monitor_sink = Some(sink);
                    meters.monitor_enabled.store(true, Ordering::Relaxed);
                }
                MonitorCmd::Disable => {
                    monitor_sink = None;
                    meters.monitor_enabled.store(false, Ordering::Relaxed);
                }
            }
        }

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
            if let Some(mon) = monitor_sink.as_mut() {
                mon.try_heal();
            }
            update_router_health(
                &meters,
                false,
                &mic_reconnecting,
                &sinks,
                monitor_sink.as_ref(),
            );
            if mic_reconnecting.load(Ordering::Relaxed)
                || last_input_at.elapsed() >= Duration::from_millis(150)
            {
                meters.reset_levels_to_silence();
            }
            thread::park_timeout(Duration::from_millis(4));
            continue;
        }
        last_input_at = Instant::now();

        let params = meters.current_params();
        if params.preset != active_preset {
            active_preset = params.preset;
            if let Some(df) = model.as_mut() {
                apply_preset_to_df(df, active_preset);
            }
        }

        converted.clear();
        resampler.process(&raw, &mut converted);
        pending.extend_from_slice(&converted);
        while pending.len() >= FRAME {
            let mut frame = [0.0f32; FRAME];
            frame.copy_from_slice(&pending[..FRAME]);
            pending.drain(..FRAME);
            let input_db = rms_db(frame.iter().copied());
            let input_peak = peak_db(frame.iter().copied());
            let (output, tel) = if let Some(df) = model.as_mut() {
                match chain.process_with(df, &frame, params) {
                    Ok(res) => {
                        clean_frames = clean_frames.saturating_add(1);
                        if clean_frames >= 500 {
                            model_failures = 0;
                        }
                        res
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
                                    let mut fresh_chain = VoiceChain::new(params);
                                    let res = fresh_chain
                                        .process_with(&mut fresh_df, &frame, params)
                                        .unwrap_or_else(|_| {
                                            fresh_chain.process_passthrough(&frame, params)
                                        });
                                    model = Some(fresh_df);
                                    chain = fresh_chain;
                                    meters.denoise_state.store(1, Ordering::Relaxed);
                                    res
                                }
                                Err(reinit_err) => {
                                    crate::elevate::log(&format!(
                                        "mic: DeepFilterNet reinit failed: {reinit_err}"
                                    ));
                                    model = None;
                                    meters.denoise_state.store(2, Ordering::Relaxed);
                                    crate::diagnostics::flag_mic_stream_error(format!(
                                        "DeepFilterNet reinit failed: {reinit_err}"
                                    ));
                                    chain.process_passthrough(&frame, params)
                                }
                            }
                        } else {
                            crate::elevate::log(
                                "mic: DeepFilterNet repeated failures, switching to passthrough",
                            );
                            model = None;
                            meters.denoise_state.store(2, Ordering::Relaxed);
                            crate::diagnostics::flag_mic_stream_error(
                                "DeepFilterNet repeated failures, switched to passthrough",
                            );
                            chain.process_passthrough(&frame, params)
                        }
                    }
                }
            } else {
                chain.process_passthrough(&frame, params)
            };

            if !mic_reconnecting.load(Ordering::Relaxed) {
                meters.mic_in_db.store(input_db.to_bits(), Ordering::Relaxed);
                meters
                    .mic_in_peak_db
                    .store(input_peak.to_bits(), Ordering::Relaxed);
                meters
                    .mic_out_db
                    .store(rms_db(output.iter().copied()).to_bits(), Ordering::Relaxed);
                meters
                    .mic_out_peak_db
                    .store(peak_db(output.iter().copied()).to_bits(), Ordering::Relaxed);
                meters
                    .noise_reduction_db
                    .store(tel.nr_db.to_bits(), Ordering::Relaxed);
                meters
                    .lsnr_db
                    .store(tel.lsnr_db.to_bits(), Ordering::Relaxed);
                meters.gate_open.store(tel.gate_open, Ordering::Relaxed);
            }
            for sink in &mut sinks {
                sink.try_heal();
                sink.send(&output);
            }
            if let Some(mon) = monitor_sink.as_mut() {
                mon.try_heal();
                mon.send(&output);
            }
            update_router_health(
                &meters,
                false,
                &mic_reconnecting,
                &sinks,
                monitor_sink.as_ref(),
            );
        }
    }
    if let Ok(mut slot) = consumer_thread.lock() {
        *slot = None;
    }
    for sink in &mut sinks {
        sink.stream.take();
    }
    if let Some(mut mon) = monitor_sink {
        mon.stream.take();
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

#[allow(clippy::too_many_arguments)]
fn build_input_for_format(
    device: &cpal::Device,
    config: &StreamConfig,
    format: SampleFormat,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
    resample_to: Option<u32>,
    channel_mode: Arc<AtomicU32>,
    consumer_thread: Option<Arc<Mutex<Option<thread::Thread>>>>,
    suppress_diagnostics: bool,
) -> Result<Stream> {
    let stream = match format {
        SampleFormat::F32 => build_input::<f32>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::I16 => build_input::<i16>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::I32 => build_input::<i32>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::I24 => build_input::<cpal::I24>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::U16 => build_input::<u16>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::F64 => build_input::<f64>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::I8 => build_input::<i8>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::U8 => build_input::<u8>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::U24 => build_input::<cpal::U24>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
        SampleFormat::U32 => build_input::<u32>(
            device,
            config,
            queue,
            broken,
            resample_to,
            channel_mode,
            consumer_thread,
            suppress_diagnostics,
        ),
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

#[allow(clippy::too_many_arguments)]
fn build_input<T: SizedSample>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
    resample_to: Option<u32>,
    channel_mode: Arc<AtomicU32>,
    consumer_thread: Option<Arc<Mutex<Option<thread::Thread>>>>,
    suppress_diagnostics: bool,
) -> Result<Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels).max(1);
    let mut downmixer = ChannelDownmixer::new(channel_mode);
    let mut resampler = resample_to.map(|dst| Resampler::new(config.sample_rate, dst));
    let mut ch_buf = vec![0.0_f32; channels];
    let mut mono_buf = Vec::with_capacity(512);
    let mut out_buf = Vec::with_capacity(512);
    device.build_input_stream(
        config.clone(),
        move |data: &[T], _| {
            if let Some(rs) = resampler.as_mut() {
                mono_buf.clear();
                for frame in data.chunks(channels) {
                    for (dst, sample) in ch_buf.iter_mut().zip(frame.iter()) {
                        *dst = sanitize_sample(f32::from_sample_(*sample));
                    }
                    mono_buf.push(downmixer.mix(&ch_buf[..frame.len()]));
                }
                out_buf.clear();
                rs.process(&mono_buf, &mut out_buf);
                for &s in &out_buf {
                    let _ = queue.force_push(sanitize_sample(s));
                }
            } else {
                for frame in data.chunks(channels) {
                    for (dst, sample) in ch_buf.iter_mut().zip(frame.iter()) {
                        *dst = sanitize_sample(f32::from_sample_(*sample));
                    }
                    let _ = queue.force_push(downmixer.mix(&ch_buf[..frame.len()]));
                }
            }
            if !data.is_empty() {
                unpark_consumer(consumer_thread.as_ref());
            }
        },
        move |error| {
            broken.store(true, Ordering::Relaxed);
            if !suppress_diagnostics {
                crate::diagnostics::flag_mic_stream_error(format!("CPAL input: {error}"));
            }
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
    let start_reserve = (config.sample_rate as usize * 12 / 1000).max(FRAME);
    let starve_limit = (config.sample_rate as usize * 40 / 1000).max(FRAME);
    let fade = (config.sample_rate / 500).max(1) as f32;
    let mut playing = false;
    let mut volume = 0.0_f32;
    let mut tail = 0.0_f32;
    let mut starved_frames = 0usize;
    device.build_output_stream(
        config.clone(),
        move |data: &mut [T], _| {
            let min_ready = start_reserve
                .max(data.len() / channels)
                .min(queue.capacity().max(1));
            if !playing && queue.len() >= min_ready {
                playing = true;
                volume = 0.0;
                starved_frames = 0;
            }
            for frame in data.chunks_mut(channels) {
                let value = if playing {
                    if let Some(x) = queue.pop() {
                        starved_frames = 0;
                        volume = (volume + 1.0 / fade).min(1.0);
                        tail = sanitize_sample(x) * volume;
                        tail
                    } else {
                        starved_frames = starved_frames.saturating_add(1);
                        tail *= 0.96;
                        if !tail.is_finite() || tail.abs() < 1e-7 {
                            tail = 0.0;
                        }
                        if starved_frames >= starve_limit {
                            playing = false;
                        }
                        tail
                    }
                } else {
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

pub(crate) fn rms_db(samples: impl Iterator<Item = f32>) -> f32 {
    let mut sum = 0.0f32;
    let mut n = 0usize;
    for sample in samples {
        let s = sanitize_sample(sample);
        sum += s * s;
        n += 1;
    }
    if n == 0 {
        return -90.0;
    }
    (10.0 * (sum / n as f32).max(1e-9).log10()).max(-90.0)
}

pub(crate) fn peak_db(samples: impl Iterator<Item = f32>) -> f32 {
    let mut peak = 0.0f32;
    let mut any = false;
    for sample in samples {
        any = true;
        peak = peak.max(sanitize_sample(sample).abs());
    }
    if !any || peak <= 1e-5 {
        return -90.0;
    }
    (20.0 * peak.log10()).max(-90.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_have_expected_simple_names_and_strengths() {
        assert_eq!(MicPreset::Balanced.name(), "Cân bằng");
        assert_eq!(MicPreset::Noisy.strength(), 1.0);
        assert!(MicPreset::Quiet.strength() < MicPreset::Balanced.strength());
        assert!(MicPreset::Balanced.strength() < MicPreset::Keyboard.strength());
        assert!(MicPreset::Keyboard.strength() < MicPreset::Noisy.strength());
    }

    #[test]
    fn settings_default_and_legacy_gain_migration() {
        let settings = AudioSettings::default();
        assert_eq!(settings.mic_outputs.len(), 1);
        assert!(settings.mic_outputs.iter().all(String::is_empty));
        assert!(settings.speaker_outputs.is_empty());
        assert_eq!(settings.effective_mic_gain_db(), 0.0);
        assert_eq!(settings.voice_tone, VoiceTone::Natural);
        assert_eq!(settings.voice_leveler, VoiceLeveler::Gentle);
        assert_eq!(settings.channel_mode, MicChannelMode::Auto);
        assert!(!settings.auto_start_mic);
        assert!(!settings.auto_start_speaker);

        let legacy: AudioSettings = serde_json::from_str(
            r#"{"microphone":"Mic","mic_outputs":["CABLE"],"preset":"Balanced","mic_gain_pct":200,"noise_gate":"Medium"}"#,
        )
        .unwrap();
        assert!((legacy.effective_mic_gain_db() - 6.0206).abs() < 0.05);
        let mut updated = legacy;
        updated.set_mic_gain_db(12.0);
        assert_eq!(updated.effective_mic_gain_db(), 12.0);
        assert!(updated.mic_gain_pct >= 390);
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
        let mut chain = VoiceChain::new(MicDspParams::default());
        let dc_frame = [0.5_f32; FRAME];
        let mut out = dc_frame;
        for _ in 0..8 {
            out = chain.apply_hpf(&dc_frame);
        }
        assert!(out[FRAME - 1].abs() < 0.01, "2nd-order HPF should strip DC offset");

        let mut hiss = [0.002_f32; FRAME];
        for _ in 0..30 {
            hiss = [0.002_f32; FRAME];
            chain.apply_gate(&mut hiss, NoiseGate::Medium, Some(-12.0));
        }
        assert!(hiss[FRAME - 1].abs() < 0.0002, "Gate should suppress low-level hiss");

        let mut speech = [0.2_f32; FRAME];
        for _ in 0..5 {
            speech = [0.2_f32; FRAME];
            chain.apply_gate(&mut speech, NoiseGate::Medium, Some(10.0));
        }
        assert!(speech[FRAME - 1] > 0.18, "Gate should open quickly for speech");

        let mut quiet_pass = [0.002_f32; FRAME];
        chain.apply_gate(&mut quiet_pass, NoiseGate::Off, None);
        assert!((quiet_pass[0] - 0.002).abs() < 1e-6, "Off gate passes untouched");
    }

    #[test]
    fn biquad_hpf_and_tone_eq_preserve_stability_and_shape_spectrum() {
        let tone_rms = |tone: VoiceTone, freq: f64| -> f32 {
            let mut chain = VoiceChain::new(MicDspParams {
                tone,
                noise_gate: NoiseGate::Off,
                leveler: VoiceLeveler::Off,
                gain_db: 0.0,
                ..MicDspParams::default()
            });
            let mut rms_last = 0.0;
            for blk in 0..20 {
                let mut frame = [0.0_f32; FRAME];
                for (i, slot) in frame.iter_mut().enumerate() {
                    let t = (blk * FRAME + i) as f64 / f64::from(SR);
                    *slot = 0.25 * (std::f64::consts::TAU * freq * t).sin() as f32;
                }
                let (out, _) = chain.process_passthrough(
                    &frame,
                    MicDspParams {
                        tone,
                        noise_gate: NoiseGate::Off,
                        leveler: VoiceLeveler::Off,
                        gain_db: 0.0,
                        ..MicDspParams::default()
                    },
                );
                assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
                if blk >= 16 {
                    let sq: f32 = out.iter().map(|s| s * s).sum();
                    rms_last = (sq / FRAME as f32).sqrt();
                }
            }
            rms_last
        };

        let hum_50 = tone_rms(VoiceTone::Natural, 50.0);
        let voice_1k = tone_rms(VoiceTone::Natural, 1000.0);
        assert!(hum_50 < voice_1k * 0.35, "2nd-order HPF must attenuate 50Hz hum strongly: hum={hum_50}, 1k={voice_1k}");

        let nat_165 = tone_rms(VoiceTone::Natural, 165.0);
        let warm_165 = tone_rms(VoiceTone::Warm, 165.0);
        assert!(warm_165 > nat_165 * 1.2, "Warm must boost 165 Hz body");

        let nat_330 = tone_rms(VoiceTone::Natural, 330.0);
        let warm_330 = tone_rms(VoiceTone::Warm, 330.0);
        assert!(warm_330 < nat_330 * 0.85, "Warm must cut 330 Hz mud");

        let nat_3400 = tone_rms(VoiceTone::Natural, 3400.0);
        let bright_3400 = tone_rms(VoiceTone::Bright, 3400.0);
        assert!(bright_3400 > nat_3400 * 1.25, "Bright must lift 3400 Hz clarity");

        let nat_310 = tone_rms(VoiceTone::Natural, 310.0);
        let bright_310 = tone_rms(VoiceTone::Bright, 310.0);
        assert!(bright_310 < nat_310 * 0.88, "Bright must trim 310 Hz boxiness");
    }

    #[test]
    fn channel_downmixer_auto_recovers_single_channel_and_antiphase() {
        let mode_id = Arc::new(AtomicU32::new(MicChannelMode::Auto.as_u32()));
        let mut dm = ChannelDownmixer::new(Arc::clone(&mode_id));
        let mut last = 0.0_f32;
        for i in 0..2400 {
            let sig = 0.4 * (std::f32::consts::TAU * 440.0 * i as f32 / SR as f32).sin();
            last = dm.mix(&[sig, 0.0]);
            if i == 2399 {
                assert!(
                    (last - sig).abs() < 0.02,
                    "Single active channel must avoid -6 dB loss: got={last}, want={sig}"
                );
            }
        }
        let _ = last;

        let mut dm_anti = ChannelDownmixer::new(Arc::new(AtomicU32::new(MicChannelMode::Auto.as_u32())));
        for i in 0..2400 {
            let sig = 0.4 * (std::f32::consts::TAU * 300.0 * i as f32 / SR as f32).sin();
            let mixed = dm_anti.mix(&[sig, -sig]);
            if i == 2399 {
                assert!(
                    (mixed - sig).abs() < 0.02,
                    "Antiphase stereo must recover L instead of cancelling: got={mixed}, want={sig}"
                );
            }
        }

        let mut dm_modes = ChannelDownmixer::new(Arc::clone(&mode_id));
        mode_id.store(MicChannelMode::LeftOnly.as_u32(), Ordering::Relaxed);
        for _ in 0..1500 {
            let _ = dm_modes.mix(&[0.6, -0.2]);
        }
        assert!((dm_modes.mix(&[0.6, -0.2]) - 0.6).abs() < 0.01);

        mode_id.store(MicChannelMode::RightOnly.as_u32(), Ordering::Relaxed);
        for _ in 0..1500 {
            let _ = dm_modes.mix(&[0.6, -0.2]);
        }
        assert!((dm_modes.mix(&[0.6, -0.2]) + 0.2).abs() < 0.01);

        mode_id.store(MicChannelMode::SumMono.as_u32(), Ordering::Relaxed);
        for _ in 0..1500 {
            let _ = dm_modes.mix(&[0.6, -0.2]);
        }
        assert!((dm_modes.mix(&[0.6, -0.2]) - 0.2).abs() < 0.01);
    }

    #[test]
    fn voice_leveler_boosts_quiet_speech_and_limiter_prevents_clipping() {
        let run_frames = |leveler: VoiceLeveler, gate: NoiseGate, amp: f32, gain_db: f32| -> Vec<f32> {
            let params = MicDspParams {
                preset: MicPreset::Balanced,
                noise_gate: gate,
                tone: VoiceTone::Natural,
                leveler,
                gain_db,
                bypass_denoise: true,
            };
            let mut chain = VoiceChain::new(params);
            let mut last = Vec::new();
            for blk in 0..16 {
                let mut frame = [0.0_f32; FRAME];
                for (i, slot) in frame.iter_mut().enumerate() {
                    let t = (blk * FRAME + i) as f32 / SR as f32;
                    *slot = amp * (std::f32::consts::TAU * 350.0 * t).sin();
                }
                let (out, _) = chain.process_passthrough(&frame, params);
                last = out.to_vec();
            }
            last
        };

        let quiet_off = run_frames(VoiceLeveler::Off, NoiseGate::Medium, 0.04, 0.0);
        let quiet_broad = run_frames(VoiceLeveler::Broadcast, NoiseGate::Medium, 0.04, 0.0);
        let rms_off: f32 = (quiet_off.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).sqrt();
        let rms_broad: f32 = (quiet_broad.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).sqrt();
        assert!(rms_broad > rms_off * 1.4, "Broadcast leveler must lift quiet speech");

        let silent_broad = run_frames(VoiceLeveler::Broadcast, NoiseGate::Medium, 0.0003, 0.0);
        let rms_silent: f32 = (silent_broad.iter().map(|s| s * s).sum::<f32>() / FRAME as f32).sqrt();
        assert!(rms_silent < 0.0001, "Gated silence must not be boosted by makeup gain");

        let hot = run_frames(VoiceLeveler::Broadcast, NoiseGate::Off, 0.8, 20.0);
        assert!(hot.iter().all(|s| s.is_finite() && s.abs() <= 0.995));
    }

    #[test]
    fn presets_differentiate_df_parameters_and_keyboard_suppresses_transients() {
        let mut m_q = create_df_model(MicPreset::Quiet).unwrap();
        let mut m_b = create_df_model(MicPreset::Balanced).unwrap();
        let mut m_k = create_df_model(MicPreset::Keyboard).unwrap();
        let mut m_n = create_df_model(MicPreset::Noisy).unwrap();

        assert!(!m_q.post_filter && !m_b.post_filter);
        assert!(m_k.post_filter && m_n.post_filter);
        assert!(m_k.post_filter_beta < m_n.post_filter_beta);
        assert!(m_q.atten_lim.unwrap() > m_b.atten_lim.unwrap());
        assert!(m_b.atten_lim.unwrap() > m_k.atten_lim.unwrap());
        assert!(m_k.atten_lim.unwrap() > m_n.atten_lim.unwrap());
        assert_ne!(m_k.max_db_erb_thresh, m_n.max_db_erb_thresh);
        assert_ne!(m_b.max_db_df_thresh, m_n.max_db_df_thresh);

        let mut chain = VoiceChain::new(MicDspParams {
            preset: MicPreset::Keyboard,
            ..MicDspParams::default()
        });
        for _ in 0..8 {
            let mut base = [0.0005_f32; FRAME];
            chain.apply_keyboard_transient_guard(&mut base, MicPreset::Keyboard, -5.0);
        }
        let mut click = [0.0_f32; FRAME];
        for i in 10..24 {
            click[i] = if i % 2 == 0 { 0.45 } else { -0.45 };
        }
        let peak_before = click.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        chain.apply_keyboard_transient_guard(&mut click, MicPreset::Keyboard, -4.0);
        let peak_after = click.iter().fold(0.0_f32, |a, b| a.max(b.abs()));
        assert!(peak_after < peak_before * 0.85, "Keyboard transient guard should duck isolated key click");

        let mut speech = [0.25_f32; FRAME];
        let mut chain_speech = VoiceChain::new(MicDspParams {
            preset: MicPreset::Keyboard,
            ..MicDspParams::default()
        });
        chain_speech.apply_keyboard_transient_guard(&mut speech, MicPreset::Keyboard, 15.0);
        assert!((speech[FRAME - 1] - 0.25).abs() < 1e-4, "Speech at high LSNR must stay untouched");
        let _ = (&mut m_q, &mut m_b, &mut m_k, &mut m_n);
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
    fn sanitize_and_voice_chain_flush_denormals_and_non_finite() {
        assert_eq!(sanitize_sample(f32::NAN), 0.0);
        assert_eq!(sanitize_sample(f32::INFINITY), 0.0);
        assert_eq!(sanitize_sample(f32::NEG_INFINITY), 0.0);
        assert_eq!(sanitize_sample(2.5), 1.0);
        assert_eq!(sanitize_sample(-3.0), -1.0);
        assert_eq!(sanitize_sample(0.42), 0.42);

        let params = MicDspParams {
            gain_db: 3.5,
            ..MicDspParams::default()
        };
        let mut chain = VoiceChain::new(params);
        chain.hpf.z1 = 1e-25;
        chain.hpf.z2 = 1e-25;
        chain.gate_gain = f32::NAN;
        chain.comp_env_db = f32::NAN;
        chain.lim_gain = f32::NAN;
        let mut poison = [0.0_f32; FRAME];
        poison[0] = f32::NAN;
        poison[1] = f32::INFINITY;
        poison[2] = 0.25;
        let (out, _) = chain.process_passthrough(&poison, params);
        assert!(out.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
        assert!(chain.hpf.z1.is_finite() && chain.hpf.z2.is_finite());

        let zeros = [0.0_f32; FRAME];
        for _ in 0..32 {
            let _ = chain.apply_hpf(&zeros);
        }
        assert_eq!(chain.hpf.z1, 0.0);
        assert_eq!(chain.hpf.z2, 0.0);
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
