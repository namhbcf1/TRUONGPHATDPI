//! 5-second mic A/B test. Capture is closed before playback to avoid feedback.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use crossbeam_queue::ArrayQueue;

use crate::audio::{MicPreset, SR};

pub struct VoiceTake {
    pub raw: Vec<f32>,
    pub cleaned: Vec<f32>,
}

pub struct CaptureJob {
    cancel: Arc<AtomicBool>,
    receiver: crossbeam_channel::Receiver<Result<VoiceTake>>,
}

impl CaptureJob {
    pub fn start(mic_name: String, preset: MicPreset) -> Self {
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, receiver) = crossbeam_channel::bounded(1);
        let worker_cancel = Arc::clone(&cancel);
        let _ = thread::Builder::new()
            .name("tpdpi-voice-test".into())
            .spawn(move || {
                let result = capture_and_clean(&mic_name, preset, &worker_cancel);
                let _ = tx.send(result);
            });
        Self { cancel, receiver }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn try_take(&self) -> Option<Result<VoiceTake>> {
        self.receiver.try_recv().ok()
    }
}

pub struct TestPlayer {
    _stream: Stream,
    remaining: Arc<ArrayQueue<f32>>,
}

impl TestPlayer {
    pub fn play(samples: &[f32]) -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .ok_or_else(|| anyhow!("Không tìm thấy thiết bị phát mặc định"))?;
        let format = device
            .default_output_config()
            .context("Đọc cấu hình thiết bị phát mặc định")?;
        let config = StreamConfig {
            channels: format.channels(),
            sample_rate: format.sample_rate(),
            buffer_size: cpal::BufferSize::Default,
        };
        let mut converted = Vec::with_capacity(samples.len().saturating_mul(2));
        resample_linear(samples, SR, config.sample_rate, &mut converted);
        let remaining = Arc::new(ArrayQueue::new(converted.len().max(1)));
        for sample in converted {
            let _ = remaining.push(sample);
        }
        let stream = match format.sample_format() {
            SampleFormat::F32 => output_stream::<f32>(&device, &config, Arc::clone(&remaining)),
            SampleFormat::I16 => output_stream::<i16>(&device, &config, Arc::clone(&remaining)),
            SampleFormat::I32 => output_stream::<i32>(&device, &config, Arc::clone(&remaining)),
            SampleFormat::U16 => output_stream::<u16>(&device, &config, Arc::clone(&remaining)),
            other => anyhow::bail!("Định dạng thiết bị phát chưa hỗ trợ: {other:?}"),
        }
        .context("Mở thiết bị để nghe thử")?;
        stream.play().context("Phát thử mic")?;
        Ok(Self {
            _stream: stream,
            remaining,
        })
    }

    pub fn finished(&self) -> bool {
        self.remaining.is_empty()
    }
}

fn capture_and_clean(mic_name: &str, preset: MicPreset, cancel: &AtomicBool) -> Result<VoiceTake> {
    let host = cpal::default_host();
    let device = host
        .input_devices()
        .context("Liệt kê mic")?
        .find(|device| device.to_string() == mic_name)
        .ok_or_else(|| anyhow!("Không thấy mic \"{mic_name}\""))?;
    let format = device
        .default_input_config()
        .with_context(|| format!("Đọc định dạng mic \"{mic_name}\""))?;
    let input_rate = format.sample_rate();
    let channels = usize::from(format.channels()).max(1);
    let config = StreamConfig {
        channels: channels as u16,
        sample_rate: input_rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let queue = Arc::new(ArrayQueue::<f32>::new(
        (input_rate as usize * 7).max(65_536),
    ));
    let stream = match format.sample_format() {
        SampleFormat::F32 => capture_stream::<f32>(&device, &config, Arc::clone(&queue)),
        SampleFormat::I16 => capture_stream::<i16>(&device, &config, Arc::clone(&queue)),
        SampleFormat::I32 => capture_stream::<i32>(&device, &config, Arc::clone(&queue)),
        SampleFormat::U16 => capture_stream::<u16>(&device, &config, Arc::clone(&queue)),
        other => anyhow::bail!("Định dạng mic chưa hỗ trợ: {other:?}"),
    }
    .context("Mở mic để thu thử")?;
    stream.play().context("Bắt đầu thu thử mic")?;

    let needed = input_rate as usize * 5;
    let deadline = Instant::now() + Duration::from_secs(9);
    let mut raw_native = Vec::with_capacity(needed);
    while raw_native.len() < needed && !cancel.load(Ordering::Relaxed) && Instant::now() < deadline
    {
        while raw_native.len() < needed {
            match queue.pop() {
                Some(sample) => raw_native.push(sample),
                None => break,
            }
        }
        if raw_native.len() < needed {
            thread::sleep(Duration::from_millis(5));
        }
    }
    drop(stream);
    if cancel.load(Ordering::Relaxed) {
        anyhow::bail!("Đã huỷ thu thử mic");
    }
    if raw_native.len() < input_rate as usize * 4 {
        anyhow::bail!("Mic không thu đủ tiếng. Kiểm tra mic/quyền truy cập rồi thử lại.");
    }

    let mut raw = Vec::with_capacity(SR as usize * 5);
    resample_linear(&raw_native, input_rate, SR, &mut raw);
    raw.truncate(raw.len().min(SR as usize * 5));
    let cleaned = enhance(&raw, preset)?;
    Ok(VoiceTake { raw, cleaned })
}

fn enhance(raw: &[f32], preset: MicPreset) -> Result<Vec<f32>> {
    use df::tract::{DfParams, DfTract, ReduceMask, RuntimeParams};
    let runtime = RuntimeParams::default_with_ch(1)
        .with_thresholds(-15.0, 1000.0, 1000.0)
        .with_mask_reduce(ReduceMask::MAX);
    let mut model = DfTract::new(DfParams::default(), &runtime)
        .map_err(|error| anyhow!("Nạp DeepFilterNet: {error:#}"))?;
    anyhow::ensure!(
        model.hop_size == 480 && model.sr == SR as usize,
        "DeepFilterNet model không đúng định dạng"
    );
    let strength = preset.strength();
    model.set_atten_lim(if strength >= 0.99999 {
        100.0
    } else {
        (-20.0 * (1.0 - strength).log10()).clamp(0.01, 100.0)
    });

    const HOP: usize = 480;
    const DELAY: usize = 3;
    let initial_gain = 10.0f32.powf(30.0 / 20.0);
    let mut gains = [initial_gain; DELAY];
    let mut level_db = -55.0f32;
    let mut gain_db = 30.0f32;
    let mut output = Vec::with_capacity(raw.len());
    for frame in raw.chunks_exact(HOP) {
        let input: [f32; HOP] = frame.try_into().unwrap();
        let square = input.iter().map(|sample| sample * sample).sum::<f32>() / HOP as f32;
        let frame_db = 10.0 * square.max(1e-12).log10();
        level_db = if frame_db > level_db {
            level_db + (frame_db - level_db) * 0.3
        } else {
            (level_db - 0.06).max(-100.0)
        };
        let wanted = (-25.0 - level_db).clamp(0.0, 30.0);
        gain_db += (wanted - gain_db).clamp(-3.0, 0.2);
        let gain = 10.0f32.powf(gain_db / 20.0);
        let boosted = input.map(|sample| sample * gain);
        let mut enhanced = [0.0f32; HOP];
        let noisy = ndarray::ArrayView2::from_shape((1, HOP), &boosted[..])?;
        let clean = ndarray::ArrayViewMut2::from_shape((1, HOP), &mut enhanced[..])?;
        model
            .process(noisy, clean)
            .map_err(|error| anyhow!("DeepFilterNet: {error:#}"))?;
        let undo = gains[0];
        gains.rotate_left(1);
        gains[DELAY - 1] = gain;
        output.extend(
            enhanced
                .into_iter()
                .map(|sample| (sample / undo).clamp(-1.0, 1.0)),
        );
    }
    Ok(output)
}

fn resample_linear(input: &[f32], source_rate: u32, dest_rate: u32, output: &mut Vec<f32>) {
    if input.is_empty() || source_rate == 0 || dest_rate == 0 {
        return;
    }
    if source_rate == dest_rate {
        output.extend_from_slice(input);
        return;
    }
    let step = source_rate as f64 / dest_rate as f64;
    let mut pos = 0.0f64;
    while pos < input.len() as f64 {
        let i = pos as usize;
        let frac = (pos - i as f64) as f32;
        let a = input[i];
        let b = input.get(i + 1).copied().unwrap_or(a);
        output.push(a + (b - a) * frac);
        pos += step;
    }
}

fn capture_stream<T: SizedSample>(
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
                let sum: f32 = frame.iter().map(|sample| f32::from_sample_(*sample)).sum();
                let _ = queue.push(sum / channels as f32);
            }
        },
        move |_error| {},
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
}

fn output_stream<T: SizedSample + FromSample<f32>>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
) -> Result<Stream, cpal::Error> {
    let channels = usize::from(config.channels).max(1);
    device.build_output_stream(
        config.clone(),
        move |data: &mut [T], _| {
            for frame in data.chunks_mut(channels) {
                let sample = T::from_sample_(queue.pop().unwrap_or(0.0));
                for slot in frame {
                    *slot = sample;
                }
            }
        },
        move |_error| {},
        None,
    )
}
