//! Chia âm thanh đang phát (LOA) ra nhiều loa/capture card.
//!
//! - Bắt tiếng của loa nguồn bằng WASAPI loopback (chế độ chia sẻ), không tắt
//!   và không chiếm thiết bị.
//! - Phát bản sao ra từng cổng đã chọn; mỗi cổng một luồng riêng.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, StreamConfig};
use crossbeam_queue::ArrayQueue;

pub const SR: u32 = 48_000;
pub const FRAME: usize = 480;

/// Nội suy tuyến tính cho các cổng có tần số khác 48 kHz.
struct Resampler {
    step: f64,
    pos: f64,
    last: f32,
}

impl Resampler {
    fn new(src: u32, dst: u32) -> Self {
        Self {
            step: f64::from(src) / f64::from(dst),
            pos: 0.0,
            last: 0.0,
        }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if (self.step - 1.0).abs() < 1e-9 {
            out.extend_from_slice(input);
            self.last = input[input.len() - 1];
            return;
        }
        let mut pos = self.pos;
        while pos < input.len() as f64 {
            let index = pos as usize;
            let frac = (pos - index as f64) as f32;
            let a = input[index];
            let b = input.get(index + 1).copied().unwrap_or(self.last);
            out.push(a + (b - a) * frac);
            pos += self.step;
        }
        self.pos = pos - input.len() as f64;
        self.last = input[input.len() - 1];
    }
}

struct Sink {
    queue: Arc<ArrayQueue<f32>>,
    left: Resampler,
    right: Resampler,
}

impl Sink {
    fn send(&mut self, frame: &[[f32; 2]]) {
        let mut left_in = Vec::with_capacity(frame.len());
        let mut right_in = Vec::with_capacity(frame.len());
        for sample in frame {
            left_in.push(sample[0]);
            right_in.push(sample[1]);
        }
        let mut left_out = Vec::with_capacity(1024);
        let mut right_out = Vec::with_capacity(1024);
        self.left.process(&left_in, &mut left_out);
        self.right.process(&right_in, &mut right_out);
        for (left, right) in left_out.into_iter().zip(right_out) {
            let _ = self.queue.push(left);
            let _ = self.queue.push(right);
        }
    }
}

struct OpenedOutput {
    stream: Stream,
    queue: Arc<ArrayQueue<f32>>,
    rate: u32,
}

/// Bộ chia đang chạy. Drop để dừng.
pub struct Splitter {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    streams: Vec<Stream>,
    warnings: Vec<String>,
    errors: std::sync::mpsc::Receiver<String>,
}

impl Splitter {
    pub fn start(source: &str, dests: &[String]) -> Result<Self, String> {
        let mut warnings = Vec::new();
        let mut targets: Vec<String> = Vec::new();
        for name in dests {
            let name = name.trim();
            if name.is_empty() || targets.iter().any(|n| n == name) {
                continue;
            }
            if name == source {
                warnings.push("Bỏ qua đích trùng chính loa nguồn (sẽ bị vòng lặp tiếng)".into());
                continue;
            }
            targets.push(name.to_owned());
        }
        if targets.is_empty() {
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
            return Err("Không mở được loa đích nào".into());
        }

        let mut sinks: Vec<Sink> = outputs
            .iter()
            .map(|out| Sink {
                queue: Arc::clone(&out.queue),
                left: Resampler::new(SR, out.rate),
                right: Resampler::new(SR, out.rate),
            })
            .collect();

        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
        let (error_tx, errors) = std::sync::mpsc::channel::<String>();
        let thread = {
            let stop = Arc::clone(&stop);
            let source = source.to_owned();
            thread::Builder::new()
                .name("truongphataudio-speaker-split".into())
                .spawn(move || {
                    if let Err(error) = capture_loop(&stop, &source, &mut sinks, ready_tx.clone()) {
                        let _ = ready_tx.try_send(Err(error.clone()));
                        let _ = error_tx.send(error);
                    }
                })
                .map_err(|e| format!("Không tạo được luồng chia loa: {e}"))?
        };

        let streams: Vec<Stream> = outputs.into_iter().map(|o| o.stream).collect();
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                stop.store(true, Ordering::Relaxed);
                drop(streams);
                let _ = thread.join();
                return Err(error);
            }
            Err(error) => {
                stop.store(true, Ordering::Relaxed);
                drop(streams);
                let _ = thread.join();
                return Err(format!("Loa nguồn không khởi động được loopback: {error}"));
            }
        }
        let play_error = streams.iter().find_map(|stream| stream.play().err());
        if let Some(error) = play_error {
            stop.store(true, Ordering::Relaxed);
            drop(streams);
            let _ = thread.join();
            return Err(format!("Không chạy được luồng loa: {error}"));
        }

        Ok(Self {
            stop,
            thread: Some(thread),
            streams,
            warnings,
            errors,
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
        let streams = std::mem::take(&mut self.streams);
        let thread = self.thread.take();
        if streams.is_empty() && thread.is_none() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("tp-audio-speaker-stop".into())
            .spawn(move || {
                drop(streams);
                if let Some(thread) = thread {
                    let _ = thread.join();
                }
            });
    }
}

impl Drop for Splitter {
    fn drop(&mut self) {
        self.stop_and_detach();
    }
}

struct ComGuard;

impl Drop for ComGuard {
    fn drop(&mut self) {
        // Balances the successful CoInitializeEx on this WASAPI thread.
        unsafe { windows::Win32::System::Com::CoUninitialize() };
    }
}

/// WASAPI loopback: đọc tiếng đang phát của `source`, đẩy bản sao ra các sink.
fn capture_loop(
    stop: &AtomicBool,
    source: &str,
    sinks: &mut [Sink],
    ready: std::sync::mpsc::SyncSender<Result<(), String>>,
) -> Result<(), String> {
    use wasapi::{initialize_mta, DeviceEnumerator, Direction, SampleType, StreamMode, WaveFormat};

    let hresult = initialize_mta();
    if hresult.0 < 0 {
        return Err(format!(
            "Khởi tạo COM cho WASAPI thất bại: 0x{:08x}",
            hresult.0 as u32
        ));
    }
    let _com = ComGuard;
    let enumerator = DeviceEnumerator::new().map_err(|e| format!("WASAPI: {e}"))?;
    let devices = enumerator
        .get_device_collection(Direction::Render)
        .map_err(|e| format!("Không liệt kê được loa: {e}"))?;
    let device = devices
        .get_device_with_name(source)
        .map_err(|e| format!("Không thấy loa \"{source}\": {e}"))?;
    let mut client = device
        .get_iaudioclient()
        .map_err(|e| format!("Không mở được loa \"{source}\": {e}"))?;
    let format = WaveFormat::new(32, 32, SampleType::Float, SR as usize, 2, None);
    let (default_period, min_period) = client
        .get_device_period()
        .map_err(|e| format!("Không đọc được chu kỳ loa: {e}"))?;
    let period = if min_period > 0 {
        min_period
    } else {
        default_period
    };
    let mode = StreamMode::EventsShared {
        autoconvert: true,
        buffer_duration_hns: period,
    };
    client
        .initialize_client(&format, Direction::Capture, mode, None)
        .map_err(|e| format!("Không bắt được tiếng loa (loopback): {e}"))?;
    let event = client
        .set_get_eventhandle()
        .map_err(|e| format!("Không tạo được sự kiện loa: {e}"))?;
    let capture = client
        .get_audiocaptureclient()
        .map_err(|e| format!("Không đọc được tiếng loa: {e}"))?;
    client
        .start_stream()
        .map_err(|e| format!("Không chạy được loopback: {e}"))?;
    let _ = ready.send(Ok(()));

    let mut bytes: VecDeque<u8> = VecDeque::with_capacity(48_000 * 8);
    let mut frame: Vec<[f32; 2]> = Vec::with_capacity(FRAME);
    while !stop.load(Ordering::Relaxed) {
        capture
            .read_from_device_to_deque(&mut bytes)
            .map_err(|e| format!("Đọc loopback lỗi: {e}"))?;
        while bytes.len() >= 8 {
            let read = |bytes: &mut VecDeque<u8>| {
                f32::from_le_bytes([
                    bytes.pop_front().unwrap(),
                    bytes.pop_front().unwrap(),
                    bytes.pop_front().unwrap(),
                    bytes.pop_front().unwrap(),
                ])
            };
            let left = read(&mut bytes);
            let right = read(&mut bytes);
            frame.push([left, right]);
            if frame.len() == FRAME {
                for sink in sinks.iter_mut() {
                    sink.send(&frame);
                }
                frame.clear();
            }
        }
        let _ = event.wait_for_event(20);
    }
    let _ = client.stop_stream();
    Ok(())
}

fn open_output(host: &cpal::Host, name: &str) -> Result<OpenedOutput, String> {
    let device = host
        .output_devices()
        .map_err(|e| format!("Không liệt kê được cổng ra: {e}"))?
        .find(|d| d.to_string() == name)
        .ok_or_else(|| format!("Không thấy cổng ra \"{name}\""))?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("Không mở được \"{name}\": {e}"))?;
    let channels = supported.channels();
    let rate = supported.sample_rate();
    let config = StreamConfig {
        channels,
        sample_rate: rate,
        buffer_size: cpal::BufferSize::Default,
    };
    let queue = Arc::new(ArrayQueue::<f32>::new(65_536));
    let stream = match supported.sample_format() {
        SampleFormat::F32 => build_output::<f32>(&device, &config, Arc::clone(&queue)),
        SampleFormat::I16 => build_output::<i16>(&device, &config, Arc::clone(&queue)),
        SampleFormat::I32 => build_output::<i32>(&device, &config, Arc::clone(&queue)),
        SampleFormat::U16 => build_output::<u16>(&device, &config, Arc::clone(&queue)),
        other => return Err(format!("\"{name}\" dùng định dạng {other:?}, chưa hỗ trợ")),
    }
    .map_err(|e| format!("Không tạo được luồng cho \"{name}\": {e}"))?;
    Ok(OpenedOutput {
        stream,
        queue,
        rate,
    })
}

fn build_output<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
) -> Result<Stream, cpal::Error>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels).max(1);
    device.build_output_stream(
        config.clone(),
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            for frame in data.chunks_mut(channels) {
                let left = queue.pop().unwrap_or(0.0);
                let right = queue.pop().unwrap_or(0.0);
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
        move |_err| {},
        None,
    )
}
