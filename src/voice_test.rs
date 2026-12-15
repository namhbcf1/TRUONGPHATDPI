//! 5-second mic A/B test. Capture is closed before playback to avoid feedback.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    FromSample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig,
    SupportedStreamConfigRange,
};
use crossbeam_queue::ArrayQueue;

use crate::audio::{
    create_df_model, peak_db, pick_real_output_name, rms_db, start_mic_capture_with_mode,
    MicChannelMode, MicDspParams, MicPreset, NoiseGate, VoiceChain, FRAME, SR,
};

pub const WAVEFORM_BINS: usize = 96;

pub struct VoiceTake {
    pub raw: Arc<Vec<f32>>,
    pub cleaned: Vec<f32>,
    pub params: MicDspParams,
    pub raw_env: [f32; WAVEFORM_BINS],
    pub clean_env: [f32; WAVEFORM_BINS],
    pub avg_nr_db: f32,
}

pub struct ReprocessResult {
    pub cleaned: Vec<f32>,
    pub clean_env: [f32; WAVEFORM_BINS],
    pub avg_nr_db: f32,
    pub params: MicDspParams,
}

pub struct ReprocessJob {
    cancel: Arc<AtomicBool>,
    receiver: crossbeam_channel::Receiver<Result<ReprocessResult>>,
}

impl ReprocessJob {
    pub fn start(raw: Arc<Vec<f32>>, params: MicDspParams) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, receiver) = crossbeam_channel::bounded(1);
        let worker_cancel = Arc::clone(&cancel);
        let worker_tx = tx.clone();
        if let Err(error) = thread::Builder::new()
            .name("tpdpi-voice-reprocess".into())
            .spawn(move || {
                let res = enhance_with_params(&raw, params, Some(&worker_cancel)).map(
                    |(cleaned, avg_nr_db)| {
                        let clean_env = compute_waveform_env(&cleaned);
                        ReprocessResult {
                            cleaned,
                            clean_env,
                            avg_nr_db,
                            params,
                        }
                    },
                );
                let _ = worker_tx.send(res);
            })
        {
            let _ = tx.send(Err(anyhow!("Không tạo được luồng xử lý lại mic: {error}")));
        }
        Self { cancel, receiver }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn try_take(&self) -> Option<Result<ReprocessResult>> {
        self.receiver.try_recv().ok()
    }
}

impl Drop for ReprocessJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct CaptureJob {
    cancel: Arc<AtomicBool>,
    receiver: crossbeam_channel::Receiver<Result<VoiceTake>>,
    pub progress_permille: Arc<AtomicU32>,
    pub live_db: Arc<AtomicU32>,
    pub live_peak_db: Arc<AtomicU32>,
}

impl CaptureJob {
    pub fn start(
        mic_name: String,
        params: MicDspParams,
        channel_mode: MicChannelMode,
    ) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let progress_permille = Arc::new(AtomicU32::new(0));
        let live_db = Arc::new(AtomicU32::new((-90.0_f32).to_bits()));
        let live_peak_db = Arc::new(AtomicU32::new((-90.0_f32).to_bits()));
        let (tx, receiver) = crossbeam_channel::bounded(1);
        let worker_cancel = Arc::clone(&cancel);
        let worker_prog = Arc::clone(&progress_permille);
        let worker_db = Arc::clone(&live_db);
        let worker_peak = Arc::clone(&live_peak_db);
        let worker_tx = tx.clone();
        if let Err(error) = thread::Builder::new()
            .name("tpdpi-voice-test".into())
            .spawn(move || {
                let result = capture_and_clean(
                    &mic_name,
                    params,
                    channel_mode,
                    &worker_cancel,
                    &worker_prog,
                    &worker_db,
                    &worker_peak,
                );
                let _ = worker_tx.send(result);
            })
        {
            let _ = tx.send(Err(anyhow!("Không tạo được luồng thu thử mic: {error}")));
        }
        Self {
            cancel,
            receiver,
            progress_permille,
            live_db,
            live_peak_db,
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn try_take(&self) -> Option<Result<VoiceTake>> {
        self.receiver.try_recv().ok()
    }

    pub fn progress(&self) -> f32 {
        (self.progress_permille.load(Ordering::Relaxed) as f32 / 1000.0).clamp(0.0, 1.0)
    }

    pub fn live_levels(&self) -> (f32, f32) {
        (
            f32::from_bits(self.live_db.load(Ordering::Relaxed)),
            f32::from_bits(self.live_peak_db.load(Ordering::Relaxed)),
        )
    }
}

impl Drop for CaptureJob {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct TestPlayer {
    _stream: Stream,
    remaining: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
    total_queued: usize,
    audio_samples_out: usize,
}

impl TestPlayer {
    #[allow(dead_code)]
    pub fn play(samples: &[f32]) -> Result<Self> {
        Self::play_on(samples, None)
    }

    pub fn play_on(samples: &[f32], preferred_output: Option<&str>) -> Result<Self> {
        anyhow::ensure!(!samples.is_empty(), "Chưa có dữ liệu âm thanh để nghe thử");
        let host = cpal::default_host();
        let output_devices: Vec<(String, cpal::Device)> = host
            .output_devices()
            .map(|devices| {
                devices
                    .filter_map(|d| d.description().ok().map(|desc| (desc.name().to_owned(), d)))
                    .collect()
            })
            .unwrap_or_default();
        let all_names: Vec<String> = output_devices
            .iter()
            .map(|(name, _)| name.clone())
            .collect();
        let default_dev = host.default_output_device();
        let default_name = default_dev
            .as_ref()
            .and_then(|d| d.description().ok())
            .map(|desc| desc.name().to_owned());
        let target_name =
            pick_preview_output_name(preferred_output, default_name.as_deref(), &all_names)?;

        let device = output_devices
            .into_iter()
            .find(|(name, _)| name == &target_name)
            .map(|(_, dev)| dev)
            .or_else(|| {
                if default_name.as_deref() == Some(target_name.as_str()) {
                    default_dev
                } else {
                    None
                }
            })
            .ok_or_else(|| anyhow!("Không tìm thấy thiết bị phát \"{target_name}\""))?;

        let prepared = prepare_preview_samples(samples, SR);
        open_preview_stream(&device, &target_name, &prepared, samples.len())
    }

    pub fn finished(&self) -> bool {
        self.remaining.is_empty() || self.broken.load(Ordering::Relaxed)
    }

    pub fn playback_progress(&self) -> f32 {
        let played = self.total_queued.saturating_sub(self.remaining.len());
        (played as f32 / self.audio_samples_out.max(1) as f32).clamp(0.0, 1.0)
    }
}

fn pick_preview_output_name(
    preferred: Option<&str>,
    default: Option<&str>,
    all_outputs: &[String],
) -> Result<String> {
    pick_real_output_name(preferred, default, all_outputs)
}

fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn prepare_preview_samples(samples: &[f32], sample_rate: u32) -> Vec<f32> {
    if samples.is_empty() {
        return Vec::new();
    }
    let tail_len = (sample_rate as usize).saturating_mul(80) / 1000;
    let mut out = Vec::with_capacity(samples.len() + tail_len);
    out.extend(samples.iter().copied().map(sanitize_sample));

    let n = out.len();
    let fade_len = ((sample_rate as usize).saturating_mul(5) / 1000)
        .max(1)
        .min(n / 2);
    for i in 0..fade_len {
        let factor = i as f32 / fade_len as f32;
        out[i] *= factor;
        out[n - 1 - i] *= factor;
    }
    if n == 1 {
        out[0] = 0.0;
    }

    out.resize(n + tail_len, 0.0);
    out
}

fn format_rank(fmt: SampleFormat) -> Option<u8> {
    match fmt {
        SampleFormat::F32 => Some(0),
        SampleFormat::I16 => Some(1),
        SampleFormat::I24 => Some(2),
        SampleFormat::I32 => Some(3),
        SampleFormat::F64 => Some(4),
        SampleFormat::U16 => Some(5),
        SampleFormat::U24 => Some(6),
        SampleFormat::U32 => Some(7),
        SampleFormat::I8 => Some(8),
        SampleFormat::U8 => Some(9),
        _ => None,
    }
}

fn rate_rank(rate: u32) -> (u8, u32) {
    if rate == SR {
        (0, 0)
    } else if rate == 44_100 {
        (1, 0)
    } else {
        (2, rate.abs_diff(SR))
    }
}

fn channel_rank(channels: u16) -> (u8, u16) {
    match channels {
        2 => (0, 2),
        1 => (1, 1),
        n => (2, n),
    }
}

fn range_to_configs(range: &SupportedStreamConfigRange) -> Vec<SupportedStreamConfig> {
    if format_rank(range.sample_format()).is_none() || range.channels() == 0 {
        return Vec::new();
    }
    let mut configs = Vec::new();
    for rate in [SR, 44_100, range.max_sample_rate()] {
        if let Some(cfg) = range.try_with_sample_rate(rate) {
            if !configs
                .iter()
                .any(|c: &SupportedStreamConfig| c.sample_rate() == cfg.sample_rate())
            {
                configs.push(cfg);
            }
        }
    }
    if configs.is_empty() {
        configs.push(range.with_max_sample_rate());
    }
    configs
}

fn open_preview_stream(
    device: &cpal::Device,
    device_name: &str,
    prepared: &[f32],
    audio_samples_48k: usize,
) -> Result<TestPlayer> {
    let mut candidates: Vec<SupportedStreamConfig> = Vec::new();
    let mut last_err: Option<anyhow::Error> = None;

    match device.default_output_config() {
        Ok(def) => {
            if format_rank(def.sample_format()).is_some() {
                candidates.push(def);
            } else {
                last_err = Some(anyhow!(
                    "Định dạng mặc định của \"{device_name}\" chưa hỗ trợ: {:?}",
                    def.sample_format()
                ));
            }
        }
        Err(err) => {
            last_err = Some(anyhow!("Đọc cấu hình phát \"{device_name}\": {err}"));
        }
    }

    match device.supported_output_configs() {
        Ok(ranges) => {
            let mut fallbacks: Vec<SupportedStreamConfig> = ranges
                .flat_map(|range| range_to_configs(&range))
                .collect();
            fallbacks.sort_by_key(|cfg| {
                (
                    channel_rank(cfg.channels()),
                    rate_rank(cfg.sample_rate()),
                    format_rank(cfg.sample_format()).unwrap_or(u8::MAX),
                )
            });
            for cfg in fallbacks {
                if !candidates.iter().any(|old| {
                    old.channels() == cfg.channels()
                        && old.sample_rate() == cfg.sample_rate()
                        && old.sample_format() == cfg.sample_format()
                }) {
                    candidates.push(cfg);
                }
            }
        }
        Err(err) if candidates.is_empty() => {
            last_err = Some(anyhow!("Liệt kê định dạng phát \"{device_name}\": {err}"));
        }
        Err(_) => {}
    }

    for format in candidates {
        let config = StreamConfig {
            channels: format.channels(),
            sample_rate: format.sample_rate(),
            buffer_size: cpal::BufferSize::Default,
        };
        let mut converted = Vec::with_capacity(
            (prepared.len() as u64 * u64::from(config.sample_rate) / u64::from(SR) + 16) as usize,
        );
        resample_linear(prepared, SR, config.sample_rate, &mut converted);
        let total_queued = converted.len().max(1);
        let audio_samples_out =
            ((audio_samples_48k as u64 * u64::from(config.sample_rate)) / u64::from(SR)).max(1)
                as usize;
        let remaining = Arc::new(ArrayQueue::new(total_queued));
        for sample in converted {
            let _ = remaining.push(sample);
        }
        let broken = Arc::new(AtomicBool::new(false));
        let stream_res = match format.sample_format() {
            SampleFormat::F32 => {
                output_stream::<f32>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            SampleFormat::F64 => {
                output_stream::<f64>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            SampleFormat::I16 => {
                output_stream::<i16>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            SampleFormat::I24 => output_stream::<cpal::I24>(
                device,
                &config,
                Arc::clone(&remaining),
                Arc::clone(&broken),
            ),
            SampleFormat::I32 => {
                output_stream::<i32>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            SampleFormat::U16 => {
                output_stream::<u16>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            SampleFormat::U24 => output_stream::<cpal::U24>(
                device,
                &config,
                Arc::clone(&remaining),
                Arc::clone(&broken),
            ),
            SampleFormat::I8 => {
                output_stream::<i8>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            SampleFormat::U8 => {
                output_stream::<u8>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            SampleFormat::U32 => {
                output_stream::<u32>(device, &config, Arc::clone(&remaining), Arc::clone(&broken))
            }
            other => {
                last_err = Some(anyhow!("Định dạng thiết bị phát chưa hỗ trợ: {other:?}"));
                continue;
            }
        };
        match stream_res {
            Ok(stream) => match stream.play() {
                Ok(()) => {
                    return Ok(TestPlayer {
                        _stream: stream,
                        remaining,
                        broken,
                        total_queued,
                        audio_samples_out,
                    });
                }
                Err(err) => {
                    last_err = Some(anyhow!("Phát thử mic trên \"{device_name}\": {err}"));
                }
            },
            Err(err) => {
                last_err = Some(anyhow!("Mở thiết bị \"{device_name}\" để nghe thử: {err}"));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| anyhow!("Không mở được thiết bị phát \"{device_name}\"")))
}

pub(crate) fn compute_waveform_env(samples: &[f32]) -> [f32; WAVEFORM_BINS] {
    let mut env = [0.0_f32; WAVEFORM_BINS];
    let n = samples.len();
    if n == 0 {
        return env;
    }
    for (i, slot) in env.iter_mut().enumerate() {
        let start = i * n / WAVEFORM_BINS;
        let end = ((i + 1) * n / WAVEFORM_BINS).max(start + 1).min(n);
        if start >= end {
            continue;
        }
        let slice = &samples[start..end];
        let mut sq = 0.0_f32;
        let mut peak = 0.0_f32;
        for &s in slice {
            let c = sanitize_sample(s);
            sq += c * c;
            peak = peak.max(c.abs());
        }
        let rms = (sq / slice.len() as f32).sqrt();
        // Mix RMS and peak, then apply gentle perceptual curve for clear voice visualization.
        let level = (0.45 * rms + 0.55 * peak).clamp(0.0, 1.0);
        *slot = level.powf(0.55).clamp(0.0, 1.0);
    }
    env
}

fn capture_and_clean(
    mic_name: &str,
    params: MicDspParams,
    channel_mode: MicChannelMode,
    cancel: &Arc<AtomicBool>,
    progress_permille: &AtomicU32,
    live_db: &AtomicU32,
    live_peak_db: &AtomicU32,
) -> Result<VoiceTake> {
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Đã huỷ thu thử mic");
    }
    let queue = Arc::new(ArrayQueue::<f32>::new(262_144));
    let mode_atomic = Arc::new(AtomicU32::new(channel_mode.as_u32()));
    let handle = match start_mic_capture_with_mode(
        mic_name,
        Arc::clone(&queue),
        Arc::clone(cancel),
        mode_atomic,
        None,
    ) {
        Ok(handle) => handle,
        Err(error) => {
            if cancel.load(Ordering::Relaxed) {
                anyhow::bail!("Đã huỷ thu thử mic");
            }
            return Err(error);
        }
    };
    if cancel.load(Ordering::Relaxed) {
        handle.stop_async();
        anyhow::bail!("Đã huỷ thu thử mic");
    }
    let input_rate = handle.input_rate;
    if input_rate == 0 {
        handle.stop_async();
        anyhow::bail!("Tần số lấy mẫu của mic không hợp lệ");
    }

    let needed = (input_rate as usize).saturating_mul(5);
    let win_len = (input_rate as usize / 50).max(FRAME);
    let start = Instant::now();
    let deadline = start + Duration::from_secs(9);
    let mut raw_native = Vec::with_capacity(needed);
    let mut meter_cursor = 0usize;
    while raw_native.len() < needed && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline
    {
        while raw_native.len() < needed && !cancel.load(Ordering::Relaxed) {
            match queue.pop() {
                Some(sample) => raw_native.push(sanitize_sample(sample)),
                None => break,
            }
        }
        let permille = ((raw_native.len() * 1000) / needed.max(1)).min(1000) as u32;
        progress_permille.store(permille, Ordering::Relaxed);
        if raw_native.len().saturating_sub(meter_cursor) >= win_len {
            let tail = &raw_native[raw_native.len() - win_len..];
            live_db.store(rms_db(tail.iter().copied()).to_bits(), Ordering::Relaxed);
            live_peak_db.store(peak_db(tail.iter().copied()).to_bits(), Ordering::Relaxed);
            meter_cursor = raw_native.len();
        }
        if raw_native.is_empty() && start.elapsed() >= Duration::from_secs(4) {
            break;
        }
        if raw_native.len() < needed && !cancel.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(5));
        }
    }
    handle.stop_async();
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Đã huỷ thu thử mic");
    }
    if raw_native.is_empty() {
        anyhow::bail!(
            "Không thu được mẫu âm thanh nào từ mic. Kiểm tra mic/quyền truy cập rồi thử lại."
        );
    }
    if raw_native.len() < (input_rate as usize).saturating_mul(4) {
        anyhow::bail!("Mic không thu đủ tiếng. Kiểm tra mic/quyền truy cập rồi thử lại.");
    }

    let mut raw_vec = Vec::with_capacity(SR as usize * 5);
    resample_linear(&raw_native, input_rate, SR, &mut raw_vec);
    raw_vec.truncate(raw_vec.len().min(SR as usize * 5));
    if raw_vec.is_empty() {
        anyhow::bail!(
            "Không thu được mẫu âm thanh nào từ mic. Kiểm tra mic/quyền truy cập rồi thử lại."
        );
    }
    if raw_vec.iter().all(|s| s.abs() < 1e-7) {
        anyhow::bail!(
            "Mic không có tín hiệu tiếng (đang bị mute hoặc âm lượng bằng 0). Kiểm tra nút tắt tiếng của mic rồi thử lại."
        );
    }
    let raw = Arc::new(raw_vec);
    let (cleaned, avg_nr_db) = enhance_with_params(&raw, params, Some(cancel))?;
    let raw_env = compute_waveform_env(&raw);
    let clean_env = compute_waveform_env(&cleaned);
    Ok(VoiceTake {
        raw,
        cleaned,
        params,
        raw_env,
        clean_env,
        avg_nr_db,
    })
}

pub fn enhance_with_params(
    raw: &[f32],
    params: MicDspParams,
    cancel: Option<&AtomicBool>,
) -> Result<(Vec<f32>, f32)> {
    if raw.is_empty() {
        return Ok((Vec::new(), 0.0));
    }
    let mut model = if params.bypass_denoise {
        None
    } else {
        Some(create_df_model(params.preset).map_err(|e| anyhow!("Nạp DeepFilterNet: {e}"))?)
    };
    let mut chain = VoiceChain::new(params);
    let mut output = Vec::with_capacity(raw.len().div_ceil(FRAME) * FRAME);
    let mut nr_sum = 0.0_f32;
    let mut nr_count = 0usize;
    for chunk in raw.chunks(FRAME) {
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            anyhow::bail!("Đã huỷ xử lý thử mic");
        }
        let mut input = [0.0_f32; FRAME];
        for (dst, &src) in input.iter_mut().zip(chunk.iter()) {
            *dst = sanitize_sample(src);
        }
        let (frame_out, tel) = if let Some(df) = model.as_mut() {
            chain.process_with(df, &input, params)?
        } else {
            chain.process_passthrough(&input, params)
        };
        if !params.bypass_denoise && tel.nr_db > 0.05 {
            nr_sum += tel.nr_db;
            nr_count += 1;
        }
        output.extend_from_slice(&frame_out);
    }
    output.truncate(raw.len());
    for sample in &mut output {
        if !sample.is_finite() {
            *sample = 0.0;
        }
    }
    let avg_nr_db = if nr_count > 0 {
        nr_sum / nr_count as f32
    } else {
        0.0
    };
    Ok((output, avg_nr_db))
}

#[allow(dead_code)]
fn enhance(
    raw: &[f32],
    preset: MicPreset,
    gain_pct: u32,
    noise_gate: NoiseGate,
) -> Result<Vec<f32>> {
    let gain_db = (20.0 * (gain_pct.max(1) as f32 / 100.0).log10()).clamp(-12.0, 20.0);
    let params = MicDspParams {
        preset,
        noise_gate,
        gain_db,
        ..MicDspParams::default()
    };
    Ok(enhance_with_params(raw, params, None)?.0)
}

fn resample_linear(input: &[f32], source_rate: u32, dest_rate: u32, output: &mut Vec<f32>) {
    if input.is_empty() || source_rate == 0 || dest_rate == 0 {
        return;
    }
    if source_rate == dest_rate {
        output.extend(input.iter().copied().map(sanitize_sample));
        return;
    }
    let step = source_rate as f64 / dest_rate as f64;
    let mut pos = 0.0f64;
    while pos < input.len() as f64 {
        let i = pos as usize;
        let Some(&raw_a) = input.get(i) else {
            break;
        };
        let a = sanitize_sample(raw_a);
        let b = input.get(i + 1).copied().map(sanitize_sample).unwrap_or(a);
        let frac = (pos - i as f64) as f32;
        output.push(a + (b - a) * frac);
        pos += step;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtered_voice_bursts_stay_finite_and_bounded() {
        let raw: Vec<f32> = (0..SR)
            .map(|i| {
                let t = std::f32::consts::TAU * i as f32 / SR as f32;
                let level = match i / 9600 {
                    0 => 0.0,
                    1 => 0.005,
                    2 => 0.98,
                    _ => 0.08,
                };
                level * (0.7 * (181.0 * t).sin() + 0.3 * (362.0 * t).sin())
            })
            .collect();
        let cleaned = enhance(&raw, MicPreset::Balanced, 100, NoiseGate::Medium).unwrap();
        assert_eq!(cleaned.len(), raw.len());
        assert!(cleaned.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        assert!(cleaned.iter().any(|x| x.abs() > 0.01));
    }

    #[test]
    fn voice_test_resampler_preserves_native_rate() {
        let input = [0.0f32, 0.5, -0.25, 1.0];
        let mut output = Vec::new();
        resample_linear(&input, 48_000, 48_000, &mut output);
        assert_eq!(output, input);
    }

    #[test]
    fn voice_test_resampler_converts_five_seconds_to_core_rate() {
        let input = vec![0.25f32; 44_100 * 5];
        let mut output = Vec::new();
        resample_linear(&input, 44_100, 48_000, &mut output);
        assert_eq!(output.len(), 48_000 * 5);
        assert!(output.iter().all(|sample| sample.is_finite()));
    }

    #[test]
    fn enhance_pads_short_and_unaligned_inputs_and_sanitizes_nan() {
        assert!(enhance(&[], MicPreset::Balanced, 100, NoiseGate::Off)
            .unwrap()
            .is_empty());

        let mut short = vec![0.3_f32; 200];
        short[10] = f32::NAN;
        short[20] = f32::INFINITY;
        short[30] = f32::NEG_INFINITY;
        let cleaned_short = enhance(&short, MicPreset::Balanced, 100, NoiseGate::Off).unwrap();
        assert_eq!(cleaned_short.len(), short.len());
        assert!(cleaned_short.iter().all(|x| x.is_finite() && x.abs() <= 1.0));

        let mut unaligned: Vec<f32> = (0..(SR as usize + 137))
            .map(|i| {
                let t = std::f32::consts::TAU * i as f32 / SR as f32;
                0.35 * (220.0 * t).sin()
            })
            .collect();
        unaligned[500] = f32::NAN;
        unaligned[501] = f32::INFINITY;
        let cleaned = enhance(&unaligned, MicPreset::Balanced, 100, NoiseGate::Light).unwrap();
        assert_eq!(cleaned.len(), unaligned.len());
        assert!(cleaned.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        assert!(cleaned.iter().any(|x| x.abs() > 0.01));
    }

    #[test]
    fn prepare_preview_samples_applies_fades_sanitizes_and_zero_tail() {
        assert!(prepare_preview_samples(&[], SR).is_empty());

        let mut raw = vec![0.8_f32; 2_400];
        raw[1000] = f32::NAN;
        raw[1001] = f32::INFINITY;
        raw[1002] = f32::NEG_INFINITY;
        raw[1003] = 2.5;

        let prepared = prepare_preview_samples(&raw, SR);
        let expected_tail = SR as usize * 80 / 1000;
        assert_eq!(prepared.len(), raw.len() + expected_tail);
        assert!(prepared.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        assert!(prepared[0].abs() < 1e-6);
        assert!(prepared[120] > 0.3 && prepared[120] < 0.5);
        assert!((prepared[500] - 0.8).abs() < 1e-6);
        assert_eq!(prepared[1000], 0.0);
        assert_eq!(prepared[1001], 0.0);
        assert_eq!(prepared[1002], 0.0);
        assert!((prepared[1003] - 1.0).abs() < 1e-6);
        assert!(prepared[2_399].abs() < 1e-6);
        assert!(prepared[2_400..].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn pick_preview_output_name_avoids_vbcable_and_resolves_pnp() {
        let outputs = vec![
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            "CABLE Input (2- VB-Audio Virtual Cable)".to_string(),
            "Speakers (Realtek(R) Audio)".to_string(),
            "Headset Earphone (2- UGREEN USB)".to_string(),
        ];

        assert_eq!(
            pick_preview_output_name(
                Some("Headset Earphone (UGREEN USB)"),
                Some("CABLE Input (VB-Audio Virtual Cable)"),
                &outputs,
            )
            .unwrap(),
            "Headset Earphone (2- UGREEN USB)"
        );

        assert_eq!(
            pick_preview_output_name(
                Some("CABLE Input (2- VB-Audio Virtual Cable)"),
                Some("Speakers (Realtek(R) Audio)"),
                &outputs,
            )
            .unwrap(),
            "Speakers (Realtek(R) Audio)"
        );

        assert_eq!(
            pick_preview_output_name(
                None,
                Some("CABLE Input (VB-Audio Virtual Cable)"),
                &outputs,
            )
            .unwrap(),
            "Speakers (Realtek(R) Audio)"
        );

        let only_cable = vec![
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            "CABLE Input (2- VB-Audio Virtual Cable)".to_string(),
        ];
        let err = pick_preview_output_name(
            None,
            Some("CABLE Input (VB-Audio Virtual Cable)"),
            &only_cable,
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "Chỉ thấy cổng ảo VB-CABLE; hãy cắm tai nghe/loa để nghe thử"
        );

        assert!(pick_preview_output_name(None, None, &[]).is_err());
    }

    #[test]
    fn dropping_capture_job_sets_cancel_flag() {
        let cancel = Arc::new(AtomicBool::new(false));
        let (_tx, receiver) = crossbeam_channel::bounded(1);
        let job = CaptureJob {
            cancel: Arc::clone(&cancel),
            receiver,
            progress_permille: Arc::new(AtomicU32::new(0)),
            live_db: Arc::new(AtomicU32::new((-90.0_f32).to_bits())),
            live_peak_db: Arc::new(AtomicU32::new((-90.0_f32).to_bits())),
        };
        assert!(!cancel.load(Ordering::Relaxed));
        drop(job);
        assert!(cancel.load(Ordering::Relaxed));
    }

    #[test]
    fn reprocess_on_same_raw_buffer_changes_output_and_waveform_bounds() {
        use crate::audio::{VoiceLeveler, VoiceTone};

        let raw: Vec<f32> = (0..SR)
            .map(|i| {
                let t = std::f32::consts::TAU * i as f32 / SR as f32;
                0.08 * (170.0 * t).sin() + 0.04 * (3400.0 * t).sin()
            })
            .collect();

        let p_nat = MicDspParams {
            preset: MicPreset::Quiet,
            noise_gate: NoiseGate::Off,
            tone: VoiceTone::Natural,
            leveler: VoiceLeveler::Off,
            gain_db: 0.0,
            bypass_denoise: true,
        };
        let p_bright = MicDspParams {
            tone: VoiceTone::Bright,
            gain_db: 6.0,
            ..p_nat
        };
        let (out_a, _) = enhance_with_params(&raw, p_nat, None).unwrap();
        let (out_b, _) = enhance_with_params(&raw, p_bright, None).unwrap();
        assert_eq!(out_a.len(), raw.len());
        assert_eq!(out_b.len(), raw.len());

        let env_a = compute_waveform_env(&out_a);
        let env_b = compute_waveform_env(&out_b);
        assert!(env_a.iter().all(|&v| v.is_finite() && (0.0..=1.0).contains(&v)));
        assert!(env_b.iter().all(|&v| v.is_finite() && (0.0..=1.0).contains(&v)));
        let sum_a: f32 = env_a.iter().sum();
        let sum_b: f32 = env_b.iter().sum();
        assert!(sum_b > sum_a * 1.15, "Reprocess with Bright +6dB must differ clearly from Natural 0dB");
    }
}

fn output_stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
    broken: Arc<AtomicBool>,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels).max(1);
    device.build_output_stream(
        config.clone(),
        move |data: &mut [T], _| {
            for frame in data.chunks_mut(channels) {
                let raw = queue.pop().unwrap_or(0.0);
                let safe = if raw.is_finite() {
                    raw.clamp(-1.0, 0.999_999_9)
                } else {
                    0.0
                };
                let sample = T::from_sample_(safe);
                for slot in frame {
                    *slot = sample;
                }
            }
        },
        move |_error| {
            broken.store(true, Ordering::Relaxed);
        },
        None,
    )
}
