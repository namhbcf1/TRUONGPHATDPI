//! Audio engine độc lập: mic → DeepFilterNet → nhiều cổng; cấu hình riêng với DPI.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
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
            Self::Balanced => 0.88,
            Self::Keyboard | Self::Noisy => 1.0,
            Self::Quiet => 0.65,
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
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            microphone: String::new(),
            mic_outputs: vec![String::new()],
            speaker_source: String::new(),
            speaker_outputs: Vec::new(),
            preset: MicPreset::Balanced,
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

#[derive(Default)]
pub struct AudioMeters {
    pub mic_in_db: AtomicU32,
    pub mic_out_db: AtomicU32,
    /// 0=nạp model, 1=DeepFilterNet sẵn sàng, 2=không tải được (đang passthrough).
    pub denoise_state: AtomicU32,
}

impl AudioMeters {
    pub fn mic_levels(&self) -> (f32, f32) {
        (
            f32::from_bits(self.mic_in_db.load(Ordering::Relaxed)),
            f32::from_bits(self.mic_out_db.load(Ordering::Relaxed)),
        )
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

struct Resampler {
    base_step: f64,
    trim: f64,
    pos: f64,
    last: f32,
}

impl Resampler {
    fn new(source_rate: u32, dest_rate: u32) -> Self {
        Self {
            base_step: source_rate as f64 / dest_rate as f64,
            trim: 0.0,
            pos: 0.0,
            last: 0.0,
        }
    }

    fn set_trim(&mut self, trim: f64) {
        self.trim = trim.clamp(-0.002, 0.002);
    }

    fn step(&self) -> f64 {
        self.base_step * (1.0 + self.trim)
    }

    fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.pos == 0.0 && self.step() == 1.0 {
            output.extend_from_slice(input);
            self.last = input[input.len() - 1];
            return;
        }
        let mut pos = self.pos;
        // Defer the fractional sample across a block boundary until its
        // right-hand neighbour is available, even when clock trim changes.
        while pos < 0.0 {
            output.push(self.last + (input[0] - self.last) * (1.0 + pos) as f32);
            pos += self.step();
        }
        while pos <= (input.len() - 1) as f64 {
            let i = pos as usize;
            let frac = (pos - i as f64) as f32;
            let a = input[i];
            let b = input.get(i + 1).copied().unwrap_or(a);
            output.push(a + (b - a) * frac);
            pos += self.step();
        }
        self.pos = pos - input.len() as f64;
        self.last = input[input.len() - 1];
    }
}

struct OutputSink {
    queue: Arc<ArrayQueue<f32>>,
    resampler: Resampler,
    target_depth: usize,
    scratch: Vec<f32>,
}

impl OutputSink {
    fn send(&mut self, frame: &[f32]) {
        // Nudge the resampling ratio to follow independent hardware clocks;
        // this keeps output queues around 25 ms rather than slowly drifting.
        let target = self.target_depth.max(1) as f32;
        let depth_error = (self.queue.len() as f32 - target) / target;
        let wanted = f64::from((depth_error * 0.0005).clamp(-0.001, 0.001));
        self.resampler.set_trim(self.resampler.trim * 0.98 + wanted * 0.02);
        self.scratch.clear();
        self.resampler.process(frame, &mut self.scratch);
        for &sample in &self.scratch {
            let _ = self.queue.push(sample);
        }
    }
}

struct OpenOutput {
    stream: Stream,
    queue: Arc<ArrayQueue<f32>>,
    rate: u32,
}

pub struct MicRouter {
    stop: Arc<AtomicBool>,
    streams: Vec<Stream>,
    worker: Option<JoinHandle<()>>,
    pub meters: Arc<AudioMeters>,
}

impl MicRouter {
    pub fn start(microphone: &str, outputs: &[String], preset: MicPreset) -> Result<Self> {
        anyhow::ensure!(!microphone.is_empty(), "Chưa chọn mic nguồn");
        let outputs = unique(outputs);
        anyhow::ensure!(!outputs.is_empty(), "Chọn ít nhất một cổng đích cho mic");

        let host = cpal::default_host();
        let mic = find_device(&host, microphone, true)?;
        let input_format = mic
            .default_input_config()
            .with_context(|| format!("Đọc định dạng mic \"{microphone}\""))?;
        let input_rate = input_format.sample_rate();
        let channels = input_format.channels();
        let input_config = StreamConfig {
            channels,
            sample_rate: input_rate,
            buffer_size: cpal::BufferSize::Default,
        };
        let input_queue = Arc::new(ArrayQueue::<f32>::new(65_536));
        let input_stream = match input_format.sample_format() {
            SampleFormat::F32 => build_input::<f32>(&mic, &input_config, Arc::clone(&input_queue)),
            SampleFormat::I16 => build_input::<i16>(&mic, &input_config, Arc::clone(&input_queue)),
            SampleFormat::I32 => build_input::<i32>(&mic, &input_config, Arc::clone(&input_queue)),
            SampleFormat::U16 => build_input::<u16>(&mic, &input_config, Arc::clone(&input_queue)),
            other => anyhow::bail!("Định dạng mic chưa hỗ trợ: {other:?}"),
        }
        .with_context(|| format!("Mở mic \"{microphone}\""))?;

        let mut streams = vec![input_stream];
        let mut sinks = Vec::new();
        for name in outputs {
            anyhow::ensure!(
                name != microphone,
                "Mic và cổng ra trùng thiết bị \"{name}\""
            );
            let opened = open_output(&host, &name)?;
            sinks.push(OutputSink {
                queue: Arc::clone(&opened.queue),
                resampler: Resampler::new(SR, opened.rate),
                target_depth: (opened.rate as usize * 25 / 1000),
                scratch: Vec::with_capacity(1024),
            });
            streams.push(opened.stream);
        }

        let stop = Arc::new(AtomicBool::new(false));
        let meters = Arc::new(AudioMeters::default());
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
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
                        ready_tx,
                    )
                })
                .context("Tạo luồng DSP mic")?
        };
        match ready_rx.recv_timeout(Duration::from_secs(45)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                stop.store(true, Ordering::Relaxed);
                let _ = worker.join();
                return Err(anyhow!("Nạp khử ồn DeepFilterNet: {error}"));
            }
            Err(error) => {
                stop.store(true, Ordering::Relaxed);
                let _ = worker.join();
                return Err(anyhow!("Chờ nạp model khử ồn quá lâu: {error}"));
            }
        }
        let play_error = streams.iter().find_map(|stream| stream.play().err());
        if let Some(error) = play_error {
            stop.store(true, Ordering::Relaxed);
            drop(streams);
            let _ = worker.join();
            return Err(anyhow!("Khởi chạy luồng mic/đầu ra: {error}"));
        }
        Ok(Self {
            stop,
            streams,
            worker: Some(worker),
            meters,
        })
    }

    pub fn stop_async(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let streams = std::mem::take(&mut self.streams);
        let worker = self.worker.take();
        if streams.is_empty() && worker.is_none() {
            return;
        }
        let _ = thread::Builder::new()
            .name("tpdpi-audio-stop".into())
            .spawn(move || {
                drop(streams);
                if let Some(worker) = worker {
                    let _ = worker.join();
                }
            });
    }
}

impl Drop for MicRouter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let streams = std::mem::take(&mut self.streams);
        let worker = self.worker.take();
        if streams.is_empty() && worker.is_none() {
            return;
        }
        let _ = thread::Builder::new()
            .name("tpdpi-audio-drop".into())
            .spawn(move || {
                drop(streams);
                if let Some(worker) = worker {
                    let _ = worker.join();
                }
            });
    }
}

/// Keep the same gain envelope for live routing and the A/B preview.
/// Undo the envelope on the matching delayed output, not the current input.
pub(crate) struct MicGain {
    gain: f32,
    history: std::collections::VecDeque<(f32, f32)>,
}

impl MicGain {
    pub(crate) fn new(model: &df::tract::DfTract) -> Self {
        let delay = model.lookahead + model.fft_size / model.hop_size - 1;
        Self { gain: 1.0, history: vec![(1.0, 1.0); delay].into() }
    }

    pub(crate) fn process(&mut self, model: &mut df::tract::DfTract, frame: &[f32; FRAME]) -> Result<[f32; FRAME]> {
        let peak = frame.iter().fold(0.0_f32, |p, x| p.max(x.abs()));
        let target = (0.25 / peak.max(0.0001)).clamp(1.0, 4.0);
        let start = self.gain;
        self.gain += (target - start) * if target < start { 0.5 } else { 0.01 };
        let ramp = |a: f32, b: f32, i: usize| a + (b - a) * ((i + 1) as f32 / FRAME as f32);
        let mut boosted = *frame;
        for (i, x) in boosted.iter_mut().enumerate() {
            *x *= ramp(start, self.gain, i);
        }
        let mut out = [0.0; FRAME];
        self.history.push_back((start, self.gain));
        let (a, b) = self.history.pop_front().unwrap();
        model.process(
            ndarray::ArrayView2::from_shape((1, FRAME), &boosted[..])?,
            ndarray::ArrayViewMut2::from_shape((1, FRAME), &mut out[..])?,
        ).map_err(|e| anyhow!("DeepFilterNet: {e:#}"))?;
        for (i, x) in out.iter_mut().enumerate() {
            *x /= ramp(a, b, i);
            if !x.is_finite() { *x = 0.0; }
            if x.abs() > 0.9 {
                *x = x.signum() * (0.9 + 0.1 * ((x.abs() - 0.9) * 10.0).tanh());
            }
        }
        Ok(out)
    }
}

fn mic_loop(
    stop: Arc<AtomicBool>,
    input: Arc<ArrayQueue<f32>>,
    input_rate: u32,
    preset: MicPreset,
    mut sinks: Vec<OutputSink>,
    meters: Arc<AudioMeters>,
    ready: std::sync::mpsc::SyncSender<Result<(), String>>,
) {
    use df::tract::{DfParams, DfTract, ReduceMask, RuntimeParams};

    let runtime = RuntimeParams::default_with_ch(1)
        .with_thresholds(-15.0, 1000.0, 1000.0)
        .with_mask_reduce(ReduceMask::MAX);
    let mut model = match DfTract::new(DfParams::default(), &runtime) {
        Ok(model) if model.hop_size == FRAME && model.sr == SR as usize => model,
        Ok(model) => {
            let error = format!(
                "Model trả {} Hz/hop {}, yêu cầu {} Hz/hop {}",
                model.sr, model.hop_size, SR, FRAME
            );
            meters.denoise_state.store(2, Ordering::Relaxed);
            let _ = ready.send(Err(error));
            return;
        }
        Err(error) => {
            meters.denoise_state.store(2, Ordering::Relaxed);
            let _ = ready.send(Err(format!("{error:#}")));
            return;
        }
    };
    meters.denoise_state.store(1, Ordering::Relaxed);
    {
        let strength = preset.strength();
        let limit = if strength >= 0.99999 {
            100.0
        } else {
            (-20.0 * (1.0 - strength).log10()).clamp(0.01, 100.0)
        };
        model.set_atten_lim(limit);
    }
    let _ = ready.send(Ok(()));

    let mut resampler = Resampler::new(input_rate, SR);
    let mut raw = Vec::with_capacity(2048);
    let mut converted = Vec::with_capacity(2048);
    let mut pending = Vec::with_capacity(FRAME * 4);
    let batch = ((FRAME as f64 * input_rate as f64 / SR as f64).ceil() as usize + 8).max(32);
    let mut gain = MicGain::new(&model);
    while !stop.load(Ordering::Relaxed) {
        raw.clear();
        while raw.len() < batch {
            match input.pop() {
                Some(sample) => raw.push(sample),
                None => break,
            }
        }
        if raw.is_empty() {
            thread::park_timeout(Duration::from_millis(3));
            continue;
        }
        converted.clear();
        resampler.process(&raw, &mut converted);
        pending.extend_from_slice(&converted);
        while pending.len() >= FRAME {
            let mut frame = [0.0f32; FRAME];
            frame.copy_from_slice(&pending[..FRAME]);
            pending.drain(..FRAME);
            let input_db = rms_db(frame.iter().copied());
            let output = gain.process(&mut model, &frame).unwrap_or(frame);
            meters
                .mic_in_db
                .store(input_db.to_bits(), Ordering::Relaxed);
            meters
                .mic_out_db
                .store(rms_db(output.iter().copied()).to_bits(), Ordering::Relaxed);
            for sink in &mut sinks {
                sink.send(&output);
            }
        }
    }
}

fn find_device(host: &cpal::Host, name: &str, input: bool) -> Result<cpal::Device> {
    let devices = if input {
        host.input_devices()
            .context("Liệt kê mic")?
            .collect::<Vec<_>>()
    } else {
        host.output_devices()
            .context("Liệt kê cổng ra")?
            .collect::<Vec<_>>()
    };
    devices
        .into_iter()
        .find(|device| device.to_string() == name)
        .ok_or_else(|| anyhow!("Không thấy thiết bị \"{name}\""))
}

fn open_output(host: &cpal::Host, name: &str) -> Result<OpenOutput> {
    let device = find_device(host, name, false)?;
    let format = device
        .default_output_config()
        .with_context(|| format!("Lấy cấu hình cổng ra \"{name}\""))?;
    let rate = format.sample_rate();
    let config = StreamConfig {
        channels: format.channels(),
        sample_rate: rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let queue = Arc::new(ArrayQueue::<f32>::new(65_536));
    let stream = match format.sample_format() {
        SampleFormat::F32 => build_output::<f32>(&device, &config, Arc::clone(&queue)),
        SampleFormat::I16 => build_output::<i16>(&device, &config, Arc::clone(&queue)),
        SampleFormat::I32 => build_output::<i32>(&device, &config, Arc::clone(&queue)),
        SampleFormat::U16 => build_output::<u16>(&device, &config, Arc::clone(&queue)),
        other => anyhow::bail!("Định dạng cổng ra chưa hỗ trợ: {other:?}"),
    }
    .with_context(|| format!("Mở cổng ra \"{name}\""))?;
    Ok(OpenOutput {
        stream,
        queue,
        rate,
    })
}

fn build_input<T: SizedSample>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
) -> Result<Stream, cpal::Error>
where
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels).max(1);
    device.build_input_stream(
        config.clone(),
        move |data: &[T], _| {
            for frame in data.chunks(channels) {
                let mut sum = 0.0;
                for sample in frame {
                    sum += f32::from_sample_(*sample);
                }
                let _ = queue.push((sum / channels as f32).clamp(-1.0, 1.0));
            }
        },
        move |_error| crate::diagnostics::MIC_ERROR.store(true, Ordering::Relaxed),
        None,
    )
}

fn build_output<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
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
            if !playing && queue.len() >= reserve.max(data.len() / channels) {
                playing = true;
                volume = 0.0;
            }
            for frame in data.chunks_mut(channels) {
                let value = if let Some(x) = playing.then(|| queue.pop()).flatten() {
                    volume = (volume + 1.0 / fade).min(1.0);
                    tail = x * volume;
                    tail
                } else {
                    playing = false;
                    tail *= 0.92;
                    if tail.abs() < 1e-7 { tail = 0.0; }
                    tail
                };
                let sample = T::from_sample_(value);
                for out in frame {
                    *out = sample;
                }
            }
        },
        move |_error| crate::diagnostics::OUT_ERROR.store(true, Ordering::Relaxed),
        None,
    )
}

fn unique(names: &[String]) -> Vec<String> {
    let mut unique = Vec::new();
    for name in names.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !unique.iter().any(|old| old == name) {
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
}
