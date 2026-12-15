//! Chia âm thanh đang phát (LOA) ra nhiều loa/capture card.
//!
//! - Bắt tiếng của loa nguồn bằng WASAPI loopback (chế độ chia sẻ), không tắt
//!   và không chiếm thiết bị.
//! - Phát bản sao ra từng cổng đã chọn; mỗi cổng một luồng riêng.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    FromSample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfigRange,
};
use crossbeam_queue::ArrayQueue;

pub const SR: u32 = 48_000;
pub const FRAME: usize = 480;

const INV_SQRT2: f32 = std::f32::consts::FRAC_1_SQRT_2;
const SILENCE_FLUSH_MS: u64 = 15;
const KEEPALIVE_INTERVAL_MS: u64 = 10;
const METER_DECAY_MS: u64 = 150;
const SINK_MAX_LATENCY_MS: usize = 90;
const SINK_TARGET_LATENCY_MS: usize = 25;

#[inline]
fn sanitize_sample(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[inline]
fn sanitize_finite(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

fn sink_max_frames(out_rate: u32) -> usize {
    (out_rate as usize * SINK_MAX_LATENCY_MS / 1000).max(FRAME * 2)
}

fn sink_target_frames(out_rate: u32) -> usize {
    (out_rate as usize * SINK_TARGET_LATENCY_MS / 1000).max(1)
}

fn push_stereo_bounded(queue: &ArrayQueue<[f32; 2]>, max_frames: usize, pair: [f32; 2]) {
    let limit = max_frames.max(1);
    while queue.len() >= limit {
        if queue.pop().is_none() {
            break;
        }
    }
    if let Err(pair) = queue.push(pair) {
        let _ = queue.pop();
        let _ = queue.push(pair);
    }
}

fn apply_gain_and_db(frame: &mut [[f32; 2]], gain_pct: u32) -> (f32, f32) {
    if frame.is_empty() {
        return (-90.0, -90.0);
    }
    let gain = (gain_pct as f32 / 100.0).clamp(0.0, 1.5);
    let mut sum_sq = 0.0_f32;
    let mut peak = 0.0_f32;
    for sample in frame.iter_mut() {
        let l = sanitize_sample(sample[0] * gain);
        let r = sanitize_sample(sample[1] * gain);
        sample[0] = l;
        sample[1] = r;
        sum_sq += 0.5 * (l * l + r * r);
        peak = peak.max(l.abs()).max(r.abs());
    }
    let rms_db = (10.0 * (sum_sq / frame.len() as f32).max(1e-12).log10()).max(-90.0);
    let peak_db = (20.0 * peak.max(1e-45).log10()).max(-90.0);
    (rms_db, peak_db)
}

fn same_device_name(a: &str, b: &str) -> bool {
    crate::audio::same_device_name(a, b)
}

/// Nội suy tuyến tính + chỉnh tốc độ vi sai tránh lệch đồng hồ (giống audio.rs).
struct Resampler {
    base_step: f64,
    trim: f64,
    pos: f64,
    last: f32,
}

impl Resampler {
    fn new(src: u32, dst: u32) -> Self {
        Self {
            base_step: f64::from(src.max(1)) / f64::from(dst.max(1)),
            trim: 0.0,
            pos: 0.0,
            last: 0.0,
        }
    }

    fn set_trim(&mut self, trim: f64) {
        self.trim = if trim.is_finite() {
            trim.clamp(-0.002, 0.002)
        } else {
            0.0
        };
    }

    fn step(&self) -> f64 {
        self.base_step * (1.0 + self.trim)
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if !self.pos.is_finite() {
            self.pos = 0.0;
        }
        self.last = sanitize_finite(self.last);
        if self.pos == 0.0 && (self.step() - 1.0).abs() < 1e-12 {
            out.extend(input.iter().copied().map(sanitize_finite));
            self.last = sanitize_finite(input[input.len() - 1]);
            return;
        }
        let step = self.step();
        let mut pos = self.pos;
        let first = sanitize_finite(input[0]);
        while pos < 0.0 {
            out.push(sanitize_finite(
                self.last + (first - self.last) * (1.0 + pos) as f32,
            ));
            pos += step;
        }
        while pos <= (input.len() - 1) as f64 {
            let index = pos as usize;
            let frac = (pos - index as f64) as f32;
            let a = sanitize_finite(input[index]);
            let b = input.get(index + 1).copied().map(sanitize_finite).unwrap_or(a);
            out.push(sanitize_finite(a + (b - a) * frac));
            pos += step;
        }
        self.pos = pos - input.len() as f64;
        self.last = sanitize_finite(input[input.len() - 1]);
    }
}

fn sink_heal_backoff(heal_fails: u32) -> Duration {
    if heal_fails >= 5 {
        Duration::from_millis(2500)
    } else {
        Duration::from_millis(400)
    }
}

struct Sink {
    name: String,
    stream: Option<Stream>,
    broken: Arc<AtomicBool>,
    last_heal: Option<Instant>,
    heal_fails: u32,
    queue: Arc<ArrayQueue<[f32; 2]>>,
    left: Resampler,
    right: Resampler,
    out_rate: u32,
    target_depth: usize,
    max_frames: usize,
    left_in: Vec<f32>,
    right_in: Vec<f32>,
    left_out: Vec<f32>,
    right_out: Vec<f32>,
}

impl Sink {
    fn new(
        name: String,
        stream: Stream,
        broken: Arc<AtomicBool>,
        queue: Arc<ArrayQueue<[f32; 2]>>,
        out_rate: u32,
    ) -> Self {
        Self {
            name,
            stream: Some(stream),
            broken,
            last_heal: None,
            heal_fails: 0,
            queue,
            left: Resampler::new(SR, out_rate),
            right: Resampler::new(SR, out_rate),
            out_rate,
            target_depth: sink_target_frames(out_rate),
            max_frames: sink_max_frames(out_rate),
            left_in: Vec::with_capacity(FRAME),
            right_in: Vec::with_capacity(FRAME),
            left_out: Vec::with_capacity(1024),
            right_out: Vec::with_capacity(1024),
        }
    }

    fn set_source_rate(&mut self, src_rate: u32) {
        self.left = Resampler::new(src_rate, self.out_rate);
        self.right = Resampler::new(src_rate, self.out_rate);
    }

    fn try_heal(&mut self, src_rate: u32) {
        if !self.broken.load(Ordering::Relaxed) {
            return;
        }
        let cooldown = sink_heal_backoff(self.heal_fails);
        if self.last_heal.is_some_and(|t| t.elapsed() < cooldown) {
            return;
        }
        if self.heal_fails == 0 {
            crate::elevate::log(&format!(
                "speaker sink disconnected, attempting heal: \"{}\"",
                self.name
            ));
        }
        self.last_heal = Some(Instant::now());
        self.stream.take();
        let host = cpal::default_host();
        match open_output(&host, &self.name) {
            Ok(reopened) => {
                self.queue = reopened.queue;
                self.broken = reopened.broken;
                self.out_rate = reopened.rate;
                self.target_depth = sink_target_frames(reopened.rate);
                self.max_frames = sink_max_frames(reopened.rate);
                self.left = Resampler::new(src_rate, reopened.rate);
                self.right = Resampler::new(src_rate, reopened.rate);
                self.heal_fails = 0;
                self.stream = Some(reopened.stream);
                crate::elevate::log(&format!(
                    "speaker sink healed: \"{}\" @ {} Hz",
                    self.name, reopened.rate
                ));
            }
            Err(err) => {
                self.heal_fails = self.heal_fails.saturating_add(1);
                if self.heal_fails <= 5 {
                    crate::elevate::log(&format!(
                        "speaker sink heal {}/5 failed ({}): {err}",
                        self.heal_fails, self.name
                    ));
                } else if self.heal_fails % 10 == 0 {
                    crate::elevate::log(&format!(
                        "speaker sink heal #{} failed ({}): {err}",
                        self.heal_fails, self.name
                    ));
                }
                if self.heal_fails == 5 {
                    crate::diagnostics::flag_output_stream_error(format!(
                        "speaker sink heal ({}): {err}",
                        self.name
                    ));
                }
            }
        }
    }

    fn send(&mut self, frame: &[[f32; 2]]) {
        if frame.is_empty() || self.stream.is_none() || self.broken.load(Ordering::Relaxed) {
            return;
        }
        let target = self.target_depth.max(1) as f32;
        let depth_error = (self.queue.len() as f32 - target) / target;
        let wanted = f64::from((depth_error * 0.0005).clamp(-0.001, 0.001));
        let next_trim = self.left.trim * 0.98 + wanted * 0.02;
        self.left.set_trim(next_trim);
        self.right.set_trim(next_trim);

        self.left_in.clear();
        self.right_in.clear();
        for sample in frame {
            self.left_in.push(sanitize_sample(sample[0]));
            self.right_in.push(sanitize_sample(sample[1]));
        }
        self.left_out.clear();
        self.right_out.clear();
        self.left.process(&self.left_in, &mut self.left_out);
        self.right.process(&self.right_in, &mut self.right_out);
        for (&left, &right) in self.left_out.iter().zip(self.right_out.iter()) {
            push_stereo_bounded(
                &self.queue,
                self.max_frames,
                [sanitize_sample(left), sanitize_sample(right)],
            );
        }
    }
}

struct OpenedOutput {
    name: String,
    stream: Stream,
    broken: Arc<AtomicBool>,
    queue: Arc<ArrayQueue<[f32; 2]>>,
    rate: u32,
}

pub struct SpeakerMeters {
    pub level_db: AtomicU32,
    pub peak_db: AtomicU32,
    pub gain_pct: AtomicU32,
    pub health: AtomicU32,
    pub src_rate: AtomicU32,
    pub src_channels: AtomicU32,
}

impl Default for SpeakerMeters {
    fn default() -> Self {
        Self {
            level_db: AtomicU32::new((-90.0_f32).to_bits()),
            peak_db: AtomicU32::new((-90.0_f32).to_bits()),
            gain_pct: AtomicU32::new(100),
            health: AtomicU32::new(0),
            src_rate: AtomicU32::new(0),
            src_channels: AtomicU32::new(0),
        }
    }
}

impl SpeakerMeters {
    pub fn level_db(&self) -> f32 {
        f32::from_bits(self.level_db.load(Ordering::Relaxed))
    }

    pub fn peak_db(&self) -> f32 {
        f32::from_bits(self.peak_db.load(Ordering::Relaxed))
    }

    pub fn stream_info(&self) -> (u32, u32) {
        (
            self.src_rate.load(Ordering::Relaxed),
            self.src_channels.load(Ordering::Relaxed),
        )
    }

    pub fn set_gain_pct(&self, pct: u32) {
        self.gain_pct.store(pct.clamp(0, 150), Ordering::Relaxed);
    }

    pub fn health_state(&self) -> u32 {
        self.health.load(Ordering::Relaxed)
    }

    fn store_levels(&self, rms_db: f32, peak_db: f32) {
        self.level_db.store(rms_db.to_bits(), Ordering::Relaxed);
        self.peak_db.store(peak_db.to_bits(), Ordering::Relaxed);
    }

    fn reset_levels(&self) {
        self.store_levels(-90.0, -90.0);
    }
}

/// Bộ chia đang chạy. Drop để dừng.
pub struct Splitter {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    warnings: Vec<String>,
    errors: std::sync::mpsc::Receiver<String>,
    pub meters: Arc<SpeakerMeters>,
}

impl Splitter {
    pub fn start(source: &str, dests: &[String], gain_pct: u32) -> Result<Self, String> {
        let source = source.trim();
        if source.is_empty() {
            return Err("Chưa chọn loa nguồn".into());
        }
        let mut warnings = Vec::new();
        let mut targets: Vec<String> = Vec::new();
        for name in dests {
            let name = name.trim();
            if name.is_empty() || targets.iter().any(|n| same_device_name(n, name)) {
                continue;
            }
            if same_device_name(name, source) {
                warnings.push(format!(
                    "Bỏ qua đích \"{name}\" vì trùng chính loa nguồn (tránh vòng lặp tiếng)"
                ));
                continue;
            }
            targets.push(name.to_owned());
        }
        if targets.is_empty() {
            if !warnings.is_empty() {
                return Err(warnings.join(" | "));
            }
            return Err("Chưa chọn loa đích nào".into());
        }

        let host = cpal::default_host();
        let mut outputs: Vec<OpenedOutput> = Vec::new();
        for name in &targets {
            match open_output(&host, name) {
                Ok(out) => outputs.push(out),
                Err(e) => warnings.push(e),
            }
        }
        if outputs.is_empty() {
            return Err(format!(
                "Không mở được loa đích nào. {}",
                warnings.join(" | ")
            ));
        }

        let mut sinks: Vec<Sink> = outputs
            .into_iter()
            .map(|out| Sink::new(out.name, out.stream, out.broken, out.queue, out.rate))
            .collect();

        let stop = Arc::new(AtomicBool::new(false));
        let meters = Arc::new(SpeakerMeters::default());
        meters.set_gain_pct(gain_pct);
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let (error_tx, errors) = std::sync::mpsc::channel::<String>();
        let thread = {
            let stop = Arc::clone(&stop);
            let source = source.to_owned();
            let meters = Arc::clone(&meters);
            thread::Builder::new()
                .name("truongphataudio-speaker-split".into())
                .spawn(move || {
                    if let Err(error) = capture_loop(
                        &stop,
                        &source,
                        &mut sinks,
                        Arc::clone(&meters),
                        ready_tx.clone(),
                    ) {
                        if !stop.load(Ordering::Relaxed) {
                            meters.health.store(3, Ordering::Relaxed);
                        }
                        let _ = ready_tx.try_send(Err(error.clone()));
                        let _ = error_tx.send(error);
                    }
                    for sink in sinks.iter_mut() {
                        sink.stream.take();
                    }
                })
                .map_err(|e| format!("Không tạo được luồng chia loa: {e}"))?
        };

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                stop.store(true, Ordering::Relaxed);
                let _ = thread.join();
                return Err(error);
            }
            Err(error) => {
                stop.store(true, Ordering::Relaxed);
                let _ = thread.join();
                if let Ok(inner) = errors.try_recv() {
                    return Err(inner);
                }
                return Err(format!("Loa nguồn không khởi động được loopback: {error}"));
            }
        }

        Ok(Self {
            stop,
            thread: Some(thread),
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
        let thread = self.thread.take();
        let Some(thread) = thread else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("tp-audio-speaker-stop".into())
            .spawn(move || {
                let _ = thread.join();
            });
    }
}

impl Drop for Splitter {
    fn drop(&mut self) {
        self.stop_and_detach();
    }
}

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // Balances a successful CoInitializeEx on this WASAPI thread.
            unsafe { windows::Win32::System::Com::CoUninitialize() };
        }
    }
}

fn find_render_device(
    devices: &wasapi::DeviceCollection,
    source: &str,
) -> Result<wasapi::Device, String> {
    if let Ok(dev) = devices.get_device_with_name(source) {
        return Ok(dev);
    }
    let count = devices
        .get_nbr_devices()
        .map_err(|e| format!("Không đếm được loa: {e}"))?;
    let want = source.trim().to_ascii_lowercase();
    let want_key = crate::audio::normalize_device_key(source);
    let want_is_cable_dest = crate::cable::destination(source);
    let want_is_cable_src = crate::cable::source(source);
    let mut norm_match = None;
    let mut partial = None;
    for i in 0..count {
        let Ok(dev) = devices.get_device_at_index(i) else {
            continue;
        };
        let Ok(name) = dev.get_friendlyname() else {
            continue;
        };
        let got = name.trim().to_ascii_lowercase();
        if got == want {
            return Ok(dev);
        }
        let got_key = crate::audio::normalize_device_key(&name);
        if norm_match.is_none() && !want_key.is_empty() && got_key == want_key {
            norm_match = Some(dev);
            continue;
        }
        if partial.is_none()
            && !want_key.is_empty()
            && want_key.len() >= 4
            && got_key.len() >= 4
            && crate::cable::destination(&name) == want_is_cable_dest
            && crate::cable::source(&name) == want_is_cable_src
            && (got_key.contains(&want_key) || want_key.contains(&got_key))
        {
            partial = Some(dev);
        }
    }
    norm_match
        .or(partial)
        .ok_or_else(|| format!("Không thấy loa \"{source}\""))
}

fn read_sample(chunk: &[u8], bits: u16, is_float: bool) -> Option<f32> {
    let val = if is_float && bits == 32 && chunk.len() >= 4 {
        f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])
    } else if is_float && bits == 64 && chunk.len() >= 8 {
        let v = f64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        return Some(if v.is_finite() {
            v.clamp(-1.0, 1.0) as f32
        } else {
            0.0
        });
    } else if !is_float && bits == 8 && !chunk.is_empty() {
        (f32::from(chunk[0]) - 128.0) / 128.0
    } else if !is_float && bits == 16 && chunk.len() >= 2 {
        f32::from(i16::from_le_bytes([chunk[0], chunk[1]])) / 32_768.0
    } else if !is_float && bits == 24 && chunk.len() >= 3 {
        let raw = ((i32::from(chunk[2] as i8)) << 16)
            | (i32::from(chunk[1]) << 8)
            | i32::from(chunk[0]);
        (f64::from(raw) / 8_388_608.0) as f32
    } else if !is_float && bits == 32 && chunk.len() >= 4 {
        (f64::from(i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])) / 2_147_483_648.0)
            as f32
    } else {
        return None;
    };
    Some(sanitize_sample(val))
}

fn decode_frame(bytes: &[u8], channels: usize, bits: u16, is_float: bool) -> Option<[f32; 2]> {
    let bps = usize::from(bits / 8);
    if channels == 0 || bps == 0 || bytes.len() < channels * bps {
        return None;
    }
    let ch = |idx: usize| -> Option<f32> {
        read_sample(&bytes[idx * bps..(idx + 1) * bps], bits, is_float)
    };
    let (left, right) = match channels {
        1 => {
            let m = ch(0)?;
            (m, m)
        }
        2 => (ch(0)?, ch(1)?),
        3 => {
            let fl = ch(0)?;
            let fr = ch(1)?;
            let fc = ch(2)?;
            (fl + fc * INV_SQRT2, fr + fc * INV_SQRT2)
        }
        4 => {
            let fl = ch(0)?;
            let fr = ch(1)?;
            let bl = ch(2)?;
            let br = ch(3)?;
            (fl + bl * INV_SQRT2, fr + br * INV_SQRT2)
        }
        5 => {
            let fl = ch(0)?;
            let fr = ch(1)?;
            let fc = ch(2)?;
            let bl = ch(3)?;
            let br = ch(4)?;
            (fl + (fc + bl) * INV_SQRT2, fr + (fc + br) * INV_SQRT2)
        }
        6 => {
            // 5.1: FL, FR, FC, LFE, BL, BR (ITU-R BS.775 excludes LFE from stereo downmix).
            let fl = ch(0)?;
            let fr = ch(1)?;
            let fc = ch(2)?;
            let _lfe = ch(3)?;
            let bl = ch(4)?;
            let br = ch(5)?;
            (fl + (fc + bl) * INV_SQRT2, fr + (fc + br) * INV_SQRT2)
        }
        7 => {
            // 6.1: FL, FR, FC, LFE, BL, BR, BC.
            let fl = ch(0)?;
            let fr = ch(1)?;
            let fc = ch(2)?;
            let _lfe = ch(3)?;
            let bl = ch(4)?;
            let br = ch(5)?;
            let bc = ch(6)?;
            (
                fl + (fc + bl) * INV_SQRT2 + bc * 0.5,
                fr + (fc + br) * INV_SQRT2 + bc * 0.5,
            )
        }
        8 => {
            // 7.1: FL, FR, FC, LFE, BL, BR, SL, SR.
            let fl = ch(0)?;
            let fr = ch(1)?;
            let fc = ch(2)?;
            let _lfe = ch(3)?;
            let bl = ch(4)?;
            let br = ch(5)?;
            let sl = ch(6)?;
            let sr = ch(7)?;
            (
                fl + (fc + bl + sl) * INV_SQRT2,
                fr + (fc + br + sr) * INV_SQRT2,
            )
        }
        _ => (ch(0)?, ch(1)?),
    };
    Some([sanitize_sample(left), sanitize_sample(right)])
}

struct OpenedLoopback {
    client: wasapi::AudioClient,
    capture: wasapi::AudioCaptureClient,
    src_rate: u32,
    src_ch: usize,
    src_bits: u16,
    src_align: usize,
    is_float: bool,
    src_fmt: wasapi::SampleType,
    tier: u8,
}

fn loopback_format_info(
    fmt: &wasapi::WaveFormat,
    allow_padded: bool,
) -> Result<(u32, usize, u16, usize, bool, wasapi::SampleType), String> {
    let rate = fmt.get_samplespersec();
    let ch = usize::from(fmt.get_nchannels()).max(1);
    let bits = fmt.get_bitspersample();
    let valid_bits = fmt.get_validbitspersample();
    if !allow_padded && valid_bits != 0 && valid_bits != bits {
        return Err(format!(
            "Định dạng loa {valid_bits}/{bits}-bit cần chuyển đổi"
        ));
    }
    let align = (fmt.get_blockalign() as usize).max(ch * usize::from(bits / 8).max(1));
    let sub = fmt
        .get_subformat()
        .map_err(|e| format!("Không đọc được kiểu mẫu âm thanh loa: {e}"))?;
    let is_float = match sub {
        wasapi::SampleType::Float if matches!(bits, 32 | 64) => true,
        wasapi::SampleType::Int if matches!(bits, 8 | 16 | 24 | 32) => false,
        other => {
            return Err(format!(
                "Định dạng {other:?}/{bits}-bit chưa hỗ trợ trực tiếp"
            ))
        }
    };
    Ok((rate, ch, bits, align, is_float, sub))
}

fn try_init_loopback_client(
    device: &wasapi::Device,
    fmt: &wasapi::WaveFormat,
    autoconvert: bool,
    buffer_duration_hns: i64,
    allow_padded: bool,
    tier: u8,
) -> Result<OpenedLoopback, String> {
    use wasapi::{Direction, StreamMode};

    let (src_rate, src_ch, src_bits, src_align, is_float, src_fmt) =
        loopback_format_info(fmt, allow_padded)?;
    let mut client = device
        .get_iaudioclient()
        .map_err(|e| format!("Không mở được IAudioClient: {e}"))?;
    let mode = StreamMode::PollingShared {
        autoconvert,
        buffer_duration_hns,
    };
    client
        .initialize_client(fmt, Direction::Capture, mode, None)
        .map_err(|e| format!("Không bắt được tiếng loa (loopback): {e}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| format!("Không đọc được tiếng loa: {e}"))?;
    client
        .start_stream()
        .map_err(|e| format!("Không chạy được loopback: {e}"))?;
    Ok(OpenedLoopback {
        client,
        capture,
        src_rate,
        src_ch,
        src_bits,
        src_align,
        is_float,
        src_fmt,
        tier,
    })
}

fn open_loopback_client(source: &str) -> Result<OpenedLoopback, String> {
    use wasapi::{DeviceEnumerator, Direction, SampleType, WaveFormat};

    let enumerator = DeviceEnumerator::new().map_err(|e| format!("WASAPI: {e}"))?;
    let devices = enumerator
        .get_device_collection(Direction::Render)
        .map_err(|e| format!("Không liệt kê được loa: {e}"))?;
    let device = find_render_device(&devices, source)?;
    let probe = device
        .get_iaudioclient()
        .map_err(|e| format!("Không mở được loa \"{source}\": {e}"))?;
    let mix = probe
        .get_mixformat()
        .map_err(|e| format!("Không đọc được định dạng mix của loa \"{source}\": {e}"))?;
    let (default_period, min_period) = probe.get_device_period().unwrap_or((100_000, 100_000));
    drop(probe);

    let period = if default_period > 0 {
        default_period
    } else {
        min_period
    }
    .max(200_000);

    // Tier 1: native mix format loopback.
    let mut last_err = match try_init_loopback_client(&device, &mix, false, period, false, 1) {
        Ok(lb) => return Ok(lb),
        Err(err) => err,
    };

    // Tier 2: PollingShared autoconvert @ 48 kHz stereo f32 (handles 24-in-32, exotic formats, E_INVALIDARG).
    let auto_ext = WaveFormat::new(32, 32, SampleType::Float, SR as usize, 2, None);
    match try_init_loopback_client(&device, &auto_ext, true, period, false, 2) {
        Ok(lb) => return Ok(lb),
        Err(err) => last_err = format!("{last_err} | T2: {err}"),
    }
    if let Ok(auto_ex) = auto_ext.to_waveformatex() {
        match try_init_loopback_client(&device, &auto_ex, true, period, false, 2) {
            Ok(lb) => return Ok(lb),
            Err(err) => last_err = format!("{last_err} | T2ex: {err}"),
        }
    }

    // Tier 3: native padded mix (e.g. 24-in-32 MSB-aligned) if autoconvert was rejected.
    let valid_bits = mix.get_validbitspersample();
    if valid_bits != 0 && valid_bits != mix.get_bitspersample() {
        match try_init_loopback_client(&device, &mix, false, period, true, 3) {
            Ok(lb) => return Ok(lb),
            Err(err) => last_err = format!("{last_err} | T3: {err}"),
        }
    }

    Err(format!("Mở loopback \"{source}\": {last_err}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct IdleDecision {
    flush_partial: bool,
    keepalive_chunks: usize,
    decay_meter: bool,
}

struct SilenceTracker {
    last_audio: Instant,
    last_keepalive: Instant,
}

impl SilenceTracker {
    fn new(now: Instant) -> Self {
        Self {
            last_audio: now,
            last_keepalive: now,
        }
    }

    fn on_data(&mut self, now: Instant) {
        self.last_audio = now;
        self.last_keepalive = now;
    }

    fn on_idle(&mut self, now: Instant, has_partial_frame: bool) -> IdleDecision {
        let idle_for = now.saturating_duration_since(self.last_audio);
        let decay_meter = idle_for > Duration::from_millis(METER_DECAY_MS);
        if idle_for < Duration::from_millis(SILENCE_FLUSH_MS) {
            return IdleDecision {
                flush_partial: false,
                keepalive_chunks: 0,
                decay_meter,
            };
        }
        let since_keepalive = now.saturating_duration_since(self.last_keepalive);
        let keepalive_chunks = if since_keepalive >= Duration::from_millis(KEEPALIVE_INTERVAL_MS) {
            if since_keepalive > Duration::from_millis(50) {
                self.last_keepalive = now;
                1
            } else {
                let n = (since_keepalive.as_millis() / u128::from(KEEPALIVE_INTERVAL_MS)) as usize;
                let n = n.clamp(1, 3);
                self.last_keepalive += Duration::from_millis(KEEPALIVE_INTERVAL_MS * n as u64);
                n
            }
        } else {
            0
        };
        IdleDecision {
            flush_partial: has_partial_frame,
            keepalive_chunks,
            decay_meter,
        }
    }
}

fn reconnect_backoff_ms(fails: u32) -> u64 {
    match fails {
        0 => 300,
        1 => 600,
        2 => 1000,
        _ => 2000,
    }
}

fn sleep_interruptible(stop: &AtomicBool, total: Duration) -> bool {
    let mut remaining = total;
    while !remaining.is_zero() {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        let step = remaining.min(Duration::from_millis(100));
        thread::sleep(step);
        remaining = remaining.saturating_sub(step);
    }
    !stop.load(Ordering::Relaxed)
}

fn heal_sinks(sinks: &mut [Sink], src_rate: u32, meters: &SpeakerMeters) {
    let mut any_broken = false;
    for sink in sinks.iter_mut() {
        sink.try_heal(src_rate);
        if sink.broken.load(Ordering::Relaxed) {
            any_broken = true;
        }
    }
    meters
        .health
        .store(if any_broken { 2 } else { 0 }, Ordering::Relaxed);
}

/// WASAPI loopback: đọc tiếng đang phát ở mix format của `source`, đẩy ra các sink.
fn capture_loop(
    stop: &AtomicBool,
    source: &str,
    sinks: &mut [Sink],
    meters: Arc<SpeakerMeters>,
    ready: std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    let hresult = wasapi::initialize_mta();
    let need_uninit = if hresult.0 == windows::Win32::Foundation::RPC_E_CHANGED_MODE.0 {
        false
    } else if hresult.0 >= 0 {
        true
    } else {
        meters.health.store(3, Ordering::Relaxed);
        return Err(format!(
            "Khởi tạo COM cho WASAPI thất bại: 0x{:08x}",
            hresult.0 as u32
        ));
    };
    let _com = ComGuard(need_uninit);
    let _mmcss = crate::audio::MmcssGuard::enter();

    let mut lb = match open_loopback_client(source) {
        Ok(lb) => lb,
        Err(err) => {
            meters.health.store(3, Ordering::Relaxed);
            return Err(err);
        }
    };
    meters.src_rate.store(lb.src_rate, Ordering::Relaxed);
    meters.src_channels.store(lb.src_ch as u32, Ordering::Relaxed);
    crate::elevate::log(&format!(
        "speaker: loopback started source=\"{source}\" T{} rate={} ch={} bits={} fmt={:?}",
        lb.tier, lb.src_rate, lb.src_ch, lb.src_bits, lb.src_fmt
    ));
    for sink in sinks.iter_mut() {
        sink.set_source_rate(lb.src_rate);
    }
    heal_sinks(sinks, lb.src_rate, &meters);
    let _ = ready.send(Ok(()));

    let mut bytes: VecDeque<u8> = VecDeque::with_capacity(lb.src_rate as usize * lb.src_align);
    let mut raw_frame = vec![0u8; lb.src_align.max(4)];
    let mut frame: Vec<[f32; 2]> = Vec::with_capacity(FRAME);
    let mut keepalive_buf = vec![[0.0_f32; 2]; ((lb.src_rate as usize) / 100).max(1)];
    let mut silence = SilenceTracker::new(Instant::now());

    while !stop.load(Ordering::Relaxed) {
        heal_sinks(sinks, lb.src_rate, &meters);
        if let Err(e) = lb.capture.read_from_device_to_deque(&mut bytes) {
            let _ = lb.client.stop_stream();
            if !frame.is_empty() {
                let _ = apply_gain_and_db(&mut frame, meters.gain_pct.load(Ordering::Relaxed));
                for sink in sinks.iter_mut() {
                    sink.send(&frame);
                }
                frame.clear();
            }
            bytes.clear();
            meters.health.store(1, Ordering::Relaxed);
            meters.reset_levels();
            crate::elevate::log(&format!(
                "speaker: loopback read error ({e}), auto-reconnecting \"{source}\""
            ));

            let mut fails = 0u32;
            let mut recovered = None;
            while !stop.load(Ordering::Relaxed) {
                let wait = Duration::from_millis(reconnect_backoff_ms(fails));
                if !sleep_interruptible(stop, wait) {
                    break;
                }
                match open_loopback_client(source) {
                    Ok(next) => {
                        recovered = Some(next);
                        break;
                    }
                    Err(err) => {
                        fails = fails.saturating_add(1);
                        if fails <= 5 || fails % 10 == 0 {
                            crate::elevate::log(&format!(
                                "speaker: loopback reconnect #{fails} failed ({source}): {err}"
                            ));
                        }
                    }
                }
            }
            if let Some(next) = recovered {
                lb = next;
                meters.src_rate.store(lb.src_rate, Ordering::Relaxed);
                meters.src_channels.store(lb.src_ch as u32, Ordering::Relaxed);
                raw_frame.resize(lb.src_align.max(4), 0);
                keepalive_buf.resize(((lb.src_rate as usize) / 100).max(1), [0.0_f32; 2]);
                for sink in sinks.iter_mut() {
                    sink.set_source_rate(lb.src_rate);
                }
                heal_sinks(sinks, lb.src_rate, &meters);
                silence.on_data(Instant::now());
                crate::elevate::log(&format!(
                    "speaker: loopback reconnected \"{source}\" T{} rate={} ch={} bits={} fmt={:?}",
                    lb.tier, lb.src_rate, lb.src_ch, lb.src_bits, lb.src_fmt
                ));
                continue;
            }
            break;
        }

        let max_bytes = (lb.src_rate as usize * 150 / 1000).max(FRAME) * lb.src_align;
        if bytes.len() > max_bytes {
            let drop_frames = (bytes.len() - max_bytes) / lb.src_align;
            bytes.drain(..drop_frames * lb.src_align);
        }

        let mut had_data = false;
        while bytes.len() >= lb.src_align {
            had_data = true;
            for slot in &mut raw_frame[..lb.src_align] {
                *slot = bytes.pop_front().unwrap();
            }
            if let Some(lr) =
                decode_frame(&raw_frame[..lb.src_align], lb.src_ch, lb.src_bits, lb.is_float)
            {
                frame.push(lr);
                if frame.len() == FRAME {
                    let (rms_db, peak_db) =
                        apply_gain_and_db(&mut frame, meters.gain_pct.load(Ordering::Relaxed));
                    meters.store_levels(rms_db, peak_db);
                    heal_sinks(sinks, lb.src_rate, &meters);
                    for sink in sinks.iter_mut() {
                        sink.send(&frame);
                    }
                    frame.clear();
                }
            }
        }

        let now = Instant::now();
        if had_data {
            silence.on_data(now);
        } else {
            let decision = silence.on_idle(now, !frame.is_empty());
            if decision.flush_partial {
                let (rms_db, peak_db) =
                    apply_gain_and_db(&mut frame, meters.gain_pct.load(Ordering::Relaxed));
                meters.store_levels(rms_db, peak_db);
                for sink in sinks.iter_mut() {
                    sink.send(&frame);
                }
                frame.clear();
            }
            if decision.keepalive_chunks > 0 {
                for _ in 0..decision.keepalive_chunks {
                    for sink in sinks.iter_mut() {
                        sink.send(&keepalive_buf);
                    }
                }
            }
            if decision.decay_meter {
                meters.reset_levels();
            }
            thread::sleep(Duration::from_millis(5));
        }
    }

    if !frame.is_empty() {
        let _ = apply_gain_and_db(&mut frame, meters.gain_pct.load(Ordering::Relaxed));
        for sink in sinks.iter_mut() {
            sink.send(&frame);
        }
    }
    let _ = lb.client.stop_stream();
    Ok(())
}

fn find_cpal_output_device(host: &cpal::Host, name: &str) -> Result<cpal::Device, String> {
    let devices = host
        .output_devices()
        .map_err(|e| format!("Không liệt kê được cổng ra: {e}"))?;
    let want = name.trim();
    let want_key = crate::audio::normalize_device_key(name);
    let mut ci_match = None;
    let mut norm_match = None;
    for dev in devices {
        let dev_name = dev.to_string();
        if dev_name == name {
            return Ok(dev);
        }
        if ci_match.is_none() && dev_name.trim().eq_ignore_ascii_case(want) {
            ci_match = Some(dev);
            continue;
        }
        if norm_match.is_none()
            && !want_key.is_empty()
            && crate::audio::normalize_device_key(&dev_name) == want_key
        {
            norm_match = Some(dev);
        }
    }
    ci_match
        .or(norm_match)
        .ok_or_else(|| format!("Không thấy cổng ra \"{name}\""))
}

fn format_rank(fmt: SampleFormat) -> Option<u8> {
    match fmt {
        SampleFormat::F32 => Some(0),
        SampleFormat::I16 => Some(1),
        SampleFormat::I32 => Some(2),
        SampleFormat::U16 => Some(3),
        SampleFormat::F64 => Some(4),
        SampleFormat::I8 => Some(5),
        SampleFormat::U8 => Some(6),
        _ => None,
    }
}

fn channel_rank(ch: u16) -> u16 {
    match ch {
        2 => 0,
        1 => 1,
        n => 2_u16.saturating_add(n),
    }
}

fn collect_fallback_configs(
    ranges: impl IntoIterator<Item = SupportedStreamConfigRange>,
    candidates: &mut Vec<(StreamConfig, SampleFormat)>,
) {
    let mut supported: Vec<SupportedStreamConfigRange> = ranges
        .into_iter()
        .filter(|r| format_rank(r.sample_format()).is_some())
        .collect();
    supported.sort_by_key(|r| {
        (
            channel_rank(r.channels()),
            format_rank(r.sample_format()).unwrap_or(u8::MAX),
            std::cmp::Reverse(r.max_sample_rate()),
        )
    });
    for range in supported {
        let fmt = range.sample_format();
        let ch = range.channels();
        let mut rates = Vec::with_capacity(3);
        if range.contains_rate(SR) {
            rates.push(SR);
        }
        if range.contains_rate(44_100) {
            rates.push(44_100);
        }
        let max_rate = range.max_sample_rate();
        if max_rate > 0 && !rates.contains(&max_rate) {
            rates.push(max_rate);
        }
        for rate in rates {
            let cfg = StreamConfig {
                channels: ch,
                sample_rate: rate,
                buffer_size: cpal::BufferSize::Default,
            };
            if !candidates.contains(&(cfg, fmt)) {
                candidates.push((cfg, fmt));
            }
        }
    }
}

fn build_output_for_format(
    device: &cpal::Device,
    name: &str,
    config: &StreamConfig,
    fmt: SampleFormat,
    queue: Arc<ArrayQueue<[f32; 2]>>,
    broken: Arc<AtomicBool>,
) -> Result<Stream, String> {
    let res = match fmt {
        SampleFormat::F32 => build_output::<f32>(device, config, queue, broken),
        SampleFormat::I16 => build_output::<i16>(device, config, queue, broken),
        SampleFormat::I32 => build_output::<i32>(device, config, queue, broken),
        SampleFormat::U16 => build_output::<u16>(device, config, queue, broken),
        SampleFormat::F64 => build_output::<f64>(device, config, queue, broken),
        SampleFormat::I8 => build_output::<i8>(device, config, queue, broken),
        SampleFormat::U8 => build_output::<u8>(device, config, queue, broken),
        other => return Err(format!("\"{name}\" dùng định dạng {other:?}, chưa hỗ trợ")),
    };
    res.map_err(|e| format!("Không tạo được luồng cho \"{name}\": {e}"))
}

fn open_output(host: &cpal::Host, name: &str) -> Result<OpenedOutput, String> {
    let device = find_cpal_output_device(host, name)?;
    let mut candidates: Vec<(StreamConfig, SampleFormat)> = Vec::new();
    let mut last_err = String::new();
    let has_default = match device.default_output_config() {
        Ok(def) => {
            candidates.push((def.config(), def.sample_format()));
            true
        }
        Err(e) => {
            last_err = format!("Không mở được \"{name}\": {e}");
            false
        }
    };
    if let Ok(ranges) = device.supported_output_configs() {
        collect_fallback_configs(ranges, &mut candidates);
    }

    for (idx, (config, fmt)) in candidates.into_iter().enumerate() {
        let queue = Arc::new(ArrayQueue::<[f32; 2]>::new(sink_max_frames(
            config.sample_rate,
        )));
        let broken = Arc::new(AtomicBool::new(false));
        let stream = match build_output_for_format(
            &device,
            name,
            &config,
            fmt,
            Arc::clone(&queue),
            Arc::clone(&broken),
        ) {
            Ok(s) => s,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        if let Err(e) = stream.play() {
            last_err = format!("Không chạy được cổng \"{name}\": {e}");
            continue;
        }
        if !has_default || idx > 0 {
            crate::elevate::log(&format!(
                "speaker sink \"{name}\" opened via fallback {fmt:?} {}ch @ {} Hz",
                config.channels, config.sample_rate
            ));
        }
        return Ok(OpenedOutput {
            name: name.to_owned(),
            stream,
            broken,
            queue,
            rate: config.sample_rate,
        });
    }

    Err(if last_err.is_empty() {
        format!("Không mở được \"{name}\" (không có cấu hình phát tương thích)")
    } else {
        last_err
    })
}

fn decay_tail(tail_l: &mut f32, tail_r: &mut f32) -> (f32, f32) {
    *tail_l *= 0.92;
    *tail_r *= 0.92;
    if tail_l.abs() < 1e-7 {
        *tail_l = 0.0;
    }
    if tail_r.abs() < 1e-7 {
        *tail_r = 0.0;
    }
    (*tail_l, *tail_r)
}

fn build_output<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<[f32; 2]>>,
    broken: Arc<AtomicBool>,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels).max(1);
    let reserve = sink_target_frames(config.sample_rate);
    let max_start = (queue.capacity() * 3 / 4).max(1);
    let fade = (config.sample_rate / 500).max(1) as f32;
    let starve_limit = ((config.sample_rate as usize) * 40 / 1000).max(1);
    let mut playing = false;
    let mut empty_frames = 0_usize;
    let mut volume = 0.0_f32;
    let mut tail_l = 0.0_f32;
    let mut tail_r = 0.0_f32;
    device.build_output_stream(
        config.clone(),
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let min_frames = reserve.max(data.len() / channels).min(max_start);
            if !playing && queue.len() >= min_frames {
                playing = true;
                empty_frames = 0;
                volume = 0.0;
            }
            for frame in data.chunks_mut(channels) {
                let (left, right) = if playing {
                    if let Some([l, r]) = queue.pop() {
                        empty_frames = 0;
                        volume = (volume + 1.0 / fade).min(1.0);
                        tail_l = sanitize_sample(l) * volume;
                        tail_r = sanitize_sample(r) * volume;
                        (tail_l, tail_r)
                    } else {
                        empty_frames += 1;
                        if empty_frames >= starve_limit {
                            playing = false;
                        }
                        decay_tail(&mut tail_l, &mut tail_r)
                    }
                } else {
                    decay_tail(&mut tail_l, &mut tail_r)
                };
                if channels == 1 {
                    frame[0] = T::from_sample_((left + right) * 0.5);
                } else {
                    frame[0] = T::from_sample_(left);
                    frame[1] = T::from_sample_(right);
                    for slot in frame.iter_mut().skip(2) {
                        *slot = T::from_sample_(0.0);
                    }
                }
            }
        },
        move |_err| broken.store(true, Ordering::Relaxed),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "Requires an active Windows playback device"]
    fn local_wasapi_loopback_start() {
        let host = cpal::default_host();
        let source = host
            .default_output_device()
            .expect("default output")
            .to_string();
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        // Match Splitter::start: CPAL enumerates on the caller's COM apartment.
        // WASAPI initializes MTA on its own thread and stops before copying audio.
        thread::spawn(move || {
            capture_loop(
                &AtomicBool::new(true),
                &source,
                &mut [],
                Arc::new(SpeakerMeters::default()),
                tx,
            )
        })
        .join()
        .unwrap()
        .unwrap();
        rx.try_recv().unwrap().unwrap();
    }

    #[test]
    fn decodes_loopback_formats_to_stereo() {
        let mut f32_bytes = Vec::new();
        f32_bytes.extend_from_slice(&0.5_f32.to_le_bytes());
        f32_bytes.extend_from_slice(&(-0.25_f32).to_le_bytes());
        assert_eq!(decode_frame(&f32_bytes, 2, 32, true), Some([0.5, -0.25]));

        let mono = 0.75_f32.to_le_bytes();
        assert_eq!(decode_frame(&mono, 1, 32, true), Some([0.75, 0.75]));

        let mut i16_bytes = Vec::new();
        i16_bytes.extend_from_slice(&16_384_i16.to_le_bytes());
        i16_bytes.extend_from_slice(&(-16_384_i16).to_le_bytes());
        let decoded = decode_frame(&i16_bytes, 2, 16, false).unwrap();
        assert!((decoded[0] - 0.5).abs() < 1e-4);
        assert!((decoded[1] + 0.5).abs() < 1e-4);
    }

    #[test]
    fn decodes_f64_u8_24bit_and_32bit_int_formats() {
        // 64-bit float stereo + huge finite clamp
        let mut f64_bytes = Vec::new();
        f64_bytes.extend_from_slice(&(-0.625_f64).to_le_bytes());
        f64_bytes.extend_from_slice(&1.0e40_f64.to_le_bytes());
        let f64_lr = decode_frame(&f64_bytes, 2, 64, true).unwrap();
        assert!((f64_lr[0] + 0.625).abs() < 1e-6);
        assert_eq!(f64_lr[1], 1.0);

        // 8-bit unsigned PCM (128=0.0, 0=-1.0, 255~=+0.992)
        assert_eq!(decode_frame(&[128, 0], 2, 8, false), Some([0.0, -1.0]));
        let u8_pos = decode_frame(&[255], 1, 8, false).unwrap();
        assert!((u8_pos[0] - (127.0 / 128.0)).abs() < 1e-5);

        // 24-bit signed PCM sign extension (+0.5, -0.5, -1.0, -1 LSB)
        let i24_pos_neg = [0x00u8, 0x00, 0x40, 0x00, 0x00, 0xC0];
        let i24_lr = decode_frame(&i24_pos_neg, 2, 24, false).unwrap();
        assert!((i24_lr[0] - 0.5).abs() < 1e-6);
        assert!((i24_lr[1] + 0.5).abs() < 1e-6);

        let i24_min_lsb = [0x00u8, 0x00, 0x80, 0xFF, 0xFF, 0xFF];
        let i24_edge = decode_frame(&i24_min_lsb, 2, 24, false).unwrap();
        assert_eq!(i24_edge[0], -1.0);
        assert!(i24_edge[1] < 0.0 && i24_edge[1] > -1e-5);

        // 32-bit signed int scaling
        let mut i32_bytes = Vec::new();
        i32_bytes.extend_from_slice(&i32::MIN.to_le_bytes());
        i32_bytes.extend_from_slice(&0x4000_0000_i32.to_le_bytes());
        let i32_lr = decode_frame(&i32_bytes, 2, 32, false).unwrap();
        assert_eq!(i32_lr[0], -1.0);
        assert!((i32_lr[1] - 0.5).abs() < 1e-6);
    }

    #[test]
    fn decodes_surround_3ch_4ch_5_1_and_7_1_itu_downmix() {
        let pack = |samples: &[f32]| -> Vec<u8> {
            let mut out = Vec::with_capacity(samples.len() * 4);
            for s in samples {
                out.extend_from_slice(&s.to_le_bytes());
            }
            out
        };

        // 3ch: FL, FR, FC
        let lr3 = decode_frame(&pack(&[0.2, -0.1, 0.4]), 3, 32, true).unwrap();
        assert!((lr3[0] - (0.2 + 0.4 * INV_SQRT2)).abs() < 1e-5);
        assert!((lr3[1] - (-0.1 + 0.4 * INV_SQRT2)).abs() < 1e-5);

        // 4ch: FL, FR, BL, BR
        let lr4 = decode_frame(&pack(&[0.1, 0.2, 0.5, -0.4]), 4, 32, true).unwrap();
        assert!((lr4[0] - (0.1 + 0.5 * INV_SQRT2)).abs() < 1e-5);
        assert!((lr4[1] - (0.2 - 0.4 * INV_SQRT2)).abs() < 1e-5);

        // 5.1 (6ch): FL, FR, FC, LFE, BL, BR — LFE must be excluded
        let lr6 = decode_frame(&pack(&[0.1, -0.1, 0.3, 0.99, 0.2, -0.3]), 6, 32, true).unwrap();
        assert!((lr6[0] - (0.1 + (0.3 + 0.2) * INV_SQRT2)).abs() < 1e-5);
        assert!((lr6[1] - (-0.1 + (0.3 - 0.3) * INV_SQRT2)).abs() < 1e-5);

        // 7.1 (8ch): FL, FR, FC, LFE, BL, BR, SL, SR
        let lr8 = decode_frame(
            &pack(&[0.05, -0.05, 0.2, 0.85, 0.25, -0.1, 0.15, 0.3]),
            8,
            32,
            true,
        )
        .unwrap();
        assert!((lr8[0] - (0.05 + (0.2 + 0.25 + 0.15) * INV_SQRT2)).abs() < 1e-5);
        assert!((lr8[1] - (-0.05 + (0.2 - 0.1 + 0.3) * INV_SQRT2)).abs() < 1e-5);

        // Saturation clamps cleanly within [-1.0, 1.0]
        let clamped = decode_frame(&pack(&[0.9, -0.9, 0.9, 0.0, 0.9, -0.9]), 6, 32, true).unwrap();
        assert_eq!(clamped, [1.0, -0.9 + (0.9 - 0.9) * INV_SQRT2]);
        let neg_clamped =
            decode_frame(&pack(&[-0.9, -0.9, -0.9, 0.0, -0.9, -0.9]), 6, 32, true).unwrap();
        assert_eq!(neg_clamped, [-1.0, -1.0]);
    }

    #[test]
    fn decode_and_resampler_sanitize_nan_and_inf() {
        let mut bad_f32 = Vec::new();
        bad_f32.extend_from_slice(&f32::NAN.to_le_bytes());
        bad_f32.extend_from_slice(&f32::INFINITY.to_le_bytes());
        bad_f32.extend_from_slice(&0.4_f32.to_le_bytes());
        bad_f32.extend_from_slice(&0.0_f32.to_le_bytes());
        bad_f32.extend_from_slice(&f32::NEG_INFINITY.to_le_bytes());
        bad_f32.extend_from_slice(&(-0.2_f32).to_le_bytes());
        let decoded = decode_frame(&bad_f32, 6, 32, true).unwrap();
        assert!(decoded[0].is_finite() && decoded[1].is_finite());
        assert!((decoded[0] - 0.4 * INV_SQRT2).abs() < 1e-5);
        assert!((decoded[1] - (0.4 - 0.2) * INV_SQRT2).abs() < 1e-5);

        let mut bad_f64 = Vec::new();
        bad_f64.extend_from_slice(&f64::NAN.to_le_bytes());
        bad_f64.extend_from_slice(&f64::NEG_INFINITY.to_le_bytes());
        assert_eq!(decode_frame(&bad_f64, 2, 64, true), Some([0.0, 0.0]));

        let mut resampler = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        resampler.process(&[0.5, f32::NAN, f32::INFINITY, -0.5], &mut out);
        resampler.process(&[0.25, 0.25, 0.25, 0.25], &mut out);
        assert!(!out.is_empty());
        assert!(out.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn stereo_queue_bounded_overrun_preserves_lr_alignment() {
        let max_frames = sink_max_frames(SR);
        assert_eq!(max_frames, 4320);

        let small_limit = 8;
        let q = ArrayQueue::<[f32; 2]>::new(small_limit);
        for i in 1..=200 {
            let l = i as f32 * 0.001;
            let r = -l;
            push_stereo_bounded(&q, small_limit, [l, r]);
        }
        assert_eq!(q.len(), small_limit);

        let mut popped = Vec::new();
        while let Some(pair) = q.pop() {
            assert!(pair[0] > 0.0, "left channel must remain positive");
            assert!(pair[1] < 0.0, "right channel must remain negative");
            assert!((pair[0] + pair[1]).abs() < 1e-7, "L/R must stay paired");
            popped.push(pair);
        }
        assert_eq!(popped.len(), small_limit);
        // Oldest 192 frames were dropped; newest 8 frames (193..=200) remain in order.
        assert!((popped[0][0] - 0.193).abs() < 1e-6);
        assert!((popped[7][0] - 0.200).abs() < 1e-6);

        // Verify full 90 ms capacity cap at 48 kHz never drifts toward 680 ms.
        let full_q = ArrayQueue::<[f32; 2]>::new(max_frames);
        for i in 0..(max_frames + 1500) {
            let v = (i as f32) * 1e-5;
            push_stereo_bounded(&full_q, max_frames, [v, -v]);
        }
        assert_eq!(full_q.len(), max_frames);
        let first = full_q.pop().unwrap();
        assert!((first[0] - 1500.0 * 1e-5).abs() < 1e-6);
        assert_eq!(first[1], -first[0]);
    }

    #[test]
    fn silence_flush_and_keepalive_timing() {
        let t0 = Instant::now();
        let mut tracker = SilenceTracker::new(t0);

        // Before 15 ms idle threshold: do not split pending frame or send keepalive.
        assert_eq!(
            tracker.on_idle(t0 + Duration::from_millis(10), true),
            IdleDecision {
                flush_partial: false,
                keepalive_chunks: 0,
                decay_meter: false,
            }
        );

        // At 15 ms idle: flush partial frame immediately and emit keepalive without resetting last_audio.
        assert_eq!(
            tracker.on_idle(t0 + Duration::from_millis(15), true),
            IdleDecision {
                flush_partial: true,
                keepalive_chunks: 1,
                decay_meter: false,
            }
        );

        // Next keepalive interval at 25 ms (10 ms after 10 ms step).
        assert_eq!(
            tracker.on_idle(t0 + Duration::from_millis(25), false),
            IdleDecision {
                flush_partial: false,
                keepalive_chunks: 1,
                decay_meter: false,
            }
        );

        // Past 150 ms without real data: meter still decays to -90 dB despite keepalive frames.
        let decayed = tracker.on_idle(t0 + Duration::from_millis(155), false);
        assert!(decayed.decay_meter);
        assert!(decayed.keepalive_chunks >= 1);

        // Real audio resets idle and decay timers.
        tracker.on_data(t0 + Duration::from_millis(200));
        assert_eq!(
            tracker.on_idle(t0 + Duration::from_millis(205), false),
            IdleDecision {
                flush_partial: false,
                keepalive_chunks: 0,
                decay_meter: false,
            }
        );
    }

    #[test]
    fn speaker_meters_backoff_and_pnp_matching() {
        let meters = SpeakerMeters::default();
        assert_eq!(meters.level_db(), -90.0);
        assert_eq!(meters.health_state(), 0);
        meters.health.store(1, Ordering::Relaxed);
        assert_eq!(meters.health_state(), 1);
        meters.health.store(2, Ordering::Relaxed);
        assert_eq!(meters.health_state(), 2);
        meters.health.store(3, Ordering::Relaxed);
        assert_eq!(meters.health_state(), 3);
        meters.set_gain_pct(250);
        assert_eq!(meters.gain_pct.load(Ordering::Relaxed), 150);

        assert_eq!(reconnect_backoff_ms(0), 300);
        assert_eq!(reconnect_backoff_ms(1), 600);
        assert_eq!(reconnect_backoff_ms(2), 1000);
        assert_eq!(reconnect_backoff_ms(3), 2000);
        assert_eq!(reconnect_backoff_ms(99), 2000);

        assert_eq!(sink_heal_backoff(0), Duration::from_millis(400));
        assert_eq!(sink_heal_backoff(4), Duration::from_millis(400));
        assert_eq!(sink_heal_backoff(5), Duration::from_millis(2500));
        assert_eq!(sink_heal_backoff(20), Duration::from_millis(2500));

        assert!(same_device_name(
            "Speakers (UGREEN Audio)",
            "Speakers (2- UGREEN Audio)"
        ));
        assert!(!same_device_name(
            "CABLE Input (VB-Audio Virtual Cable)",
            "CABLE Output (VB-Audio Virtual Cable)"
        ));
    }

    #[test]
    fn speaker_resampler_has_no_boundary_clicks() {
        let tone: Vec<_> = (0..SR)
            .map(|i| (std::f64::consts::TAU * 997.0 * i as f64 / SR as f64).sin() as f32 * 0.6)
            .collect();
        for (src, dst) in [(44_100, 48_000), (48_000, 44_100), (96_000, 48_000)] {
            let mut r = Resampler::new(src, dst);
            let mut out = Vec::new();
            for chunk in tone.chunks(FRAME) {
                r.process(chunk, &mut out);
            }
            let step = r.step();
            let max_err = out
                .iter()
                .enumerate()
                .map(|(i, x)| {
                    let pos = i as f64 * step;
                    let k = pos.floor() as usize;
                    let expected = tone[k]
                        + (tone.get(k + 1).unwrap_or(&tone[k]) - tone[k]) * pos.fract() as f32;
                    (x - expected).abs()
                })
                .fold(0.0_f32, f32::max);
            assert!(max_err < 1e-4, "{src}->{dst} err={max_err}");
        }
    }
}
