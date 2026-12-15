mod runtime;
use eframe::egui::*;
use std::{
    collections::{HashMap, VecDeque},
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, Instant},
};

use crate::app::{
    mix, semi_text, status_line, toolbar_button, ACCENT, ACCENT_FILL, AMBER as GOLD,
    CONTROL_HOVER, FG as WHITE, FG_DIM as DIM, FG_MUTE, GREEN, HAIR as LINE, HAIR_HI, PANEL,
    PANEL_HI, RADIUS_CTRL, RED, WELL,
};

#[derive(Clone, Debug, Default)]
pub struct BridgeTelemetry {
    pub profile: String,
    pub mode: String,
    pub ec_fw: String,
    pub board: String,
    pub cpu_temp: Option<f32>,
    pub cpu_load: Option<f32>,
    pub cpu_power: Option<f32>,
    pub gpu_name: String,
    pub gpu_temp: Option<f32>,
    pub gpu_load: Option<f32>,
    pub gpu_power: Option<f32>,
    pub gpu_fan_pct: Option<f32>,
    pub ram_temp: Option<f32>,
    pub ram_power: Option<f32>,
    pub fan_rpm: Option<i32>,
    pub gpu_fan_rpm: Option<i32>,
    pub updated: Option<Instant>,
}

static TELEMETRY: OnceLock<RwLock<BridgeTelemetry>> = OnceLock::new();

pub fn telemetry() -> BridgeTelemetry {
    TELEMETRY
        .get_or_init(|| RwLock::new(BridgeTelemetry::default()))
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn publish_telemetry(scan: &Scan, live: bool) {
    let lock = TELEMETRY.get_or_init(|| RwLock::new(BridgeTelemetry::default()));
    if let Ok(mut g) = lock.write() {
        if !live {
            g.updated = None;
            return;
        }
        g.profile = scan.sys_profile.clone();
        g.mode = scan.sys_mode.clone();
        g.ec_fw = scan.sys_ec_fw.clone();
        g.board = scan.sys_board.clone();
        g.cpu_temp = scan.sens.cpu_temp;
        g.cpu_load = scan.sens.cpu_load;
        g.cpu_power = scan.sens.cpu_power;
        g.gpu_name = scan.sens.gpu_name.clone();
        g.gpu_temp = scan.sens.gpu_temp;
        g.gpu_load = scan.sens.gpu_load;
        g.gpu_power = scan.sens.gpu_power;
        g.gpu_fan_pct = scan.sens.gpu_fan_pct;
        g.ram_temp = scan.sens.ram_temp;
        g.ram_power = scan.sens.ram_power;
        g.fan_rpm = scan.tach;
        g.gpu_fan_rpm = scan.tach_gpu;
        g.updated = Some(Instant::now());
    }
}

#[derive(Default, Clone)]
struct BridgeSensors {
    cpu_temp: Option<f32>,
    cpu_load: Option<f32>,
    cpu_power: Option<f32>,
    gpu_name: String,
    gpu_temp: Option<f32>,
    gpu_load: Option<f32>,
    gpu_power: Option<f32>,
    gpu_fan_pct: Option<f32>,
    ram_temp: Option<f32>,
    ram_power: Option<f32>,
}

#[derive(Default)]
struct Scan {
    sys_vendor: String,
    sys_model: String,
    sys_board: String,
    sys_ec_fw: String,
    sys_profile: String,
    sys_mode: String,
    tach: Option<i32>,
    tach_gpu: Option<i32>,
    hw: Vec<(String, String, i32)>,
    rpm: Vec<String>,
    fans: Vec<Fan>,
    sens: BridgeSensors,
}

struct Fan {
    id: String,
    board: String,
    name: String,
    temp: i32,
    value: i32,
    manual: i32,
}

fn safe(t: i32) -> bool {
    (1..80).contains(&t)
}

impl Scan {
    // WMI selects a system performance profile. A duty cycle is meaningless here.
    fn duty_fans(&self) -> impl Iterator<Item = &Fan> {
        self.fans.iter().filter(|f| !f.id.starts_with("/wmi/"))
    }

    fn parse(&mut self, s: &str) {
        let a: Vec<_> = s.split('\t').collect();
        let n = |v: &str| v.parse::<i32>().unwrap_or(-1);
        let f = |v: &str| v.parse::<f32>().ok().filter(|x| x.is_finite());
        match a.as_slice() {
            ["SYS", vendor, model, board, fw, profile, mode] => {
                self.sys_vendor = (*vendor).into();
                self.sys_model = (*model).into();
                self.sys_board = (*board).into();
                self.sys_ec_fw = (*fw).into();
                self.sys_profile = (*profile).replace(" \u{2014} ", ", ");
                self.sys_mode = (*mode).into();
            }
            ["TACH", rpm] => self.tach = rpm.parse().ok().filter(|v| (500..=12000).contains(v)),
            ["TACH_GPU", rpm] => {
                self.tach_gpu = rpm.parse().ok().filter(|v| (500..=12000).contains(v))
            }
            ["SENS", kind, val] => match *kind {
                "cpu_temp" => self.sens.cpu_temp = f(val),
                "cpu_load" => self.sens.cpu_load = f(val),
                "cpu_power" => self.sens.cpu_power = f(val),
                "gpu_name" => self.sens.gpu_name = (*val).into(),
                "gpu_temp" => self.sens.gpu_temp = f(val),
                "gpu_load" => self.sens.gpu_load = f(val),
                "gpu_power" => self.sens.gpu_power = f(val),
                "gpu_fan" => self.sens.gpu_fan_pct = f(val),
                "ram_temp" => self.sens.ram_temp = f(val),
                "ram_power" => self.sens.ram_power = f(val),
                _ => (),
            },
            ["HW", name, t, kind] => self.hw.push((kind.to_string(), name.to_string(), n(t))),
            ["RPM", name, rpm] => self.rpm.push(format!("{name}   {rpm} RPM")),
            ["FAN", id, b, name, t, v, m] if id.starts_with('/') && !id.contains(' ') => {
                self.fans.push(Fan {
                    id: id.to_string(),
                    board: b.to_string(),
                    name: name.to_string(),
                    temp: n(t),
                    value: n(v),
                    manual: n(m),
                })
            }
            _ => (),
        }
    }
}

pub(crate) struct FanDeck {
    started: Instant,
    history: VecDeque<(Instant, i32)>,
    gpu_history: VecDeque<(Instant, i32)>,
    fine: HashMap<String, bool>,
    readings: VecDeque<i32>,
    gpu_readings: VecDeque<i32>,
    details: bool,
    sending: Option<(String, i32, Instant)>,
    input: Option<Arc<std::sync::Mutex<std::process::ChildStdin>>>,

    child: Option<Child>,
    rx: Arc<crossbeam_queue::ArrayQueue<(Instant, Vec<String>)>>,
    scan: Scan,
    pending: Scan,
    last: Option<Instant>,

    targets: HashMap<String, i32>,
    curve: CurvePreset,
    last_curve_at: Option<Instant>,
    last_curve_duty: i32,
    #[allow(dead_code)]
    auto_game_active: bool,
    error: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CurvePreset {
    Off,
    Quiet,
    Balanced,
    Cool,
}

impl CurvePreset {
    fn label(self) -> &'static str {
        match self {
            Self::Off => "Tắt (dùng nút / thanh kéo)",
            Self::Quiet => "Đường cong: Yên tĩnh",
            Self::Balanced => "Đường cong: Cân bằng",
            Self::Cool => "Đường cong: Mát mẻ",
        }
    }
    fn points(self) -> [(i32, i32); 4] {
        match self {
            Self::Off | Self::Balanced => [(45, 40), (60, 55), (72, 75), (82, 100)],
            Self::Quiet => [(50, 40), (65, 50), (75, 65), (85, 85)],
            Self::Cool => [(40, 50), (55, 65), (68, 85), (78, 100)],
        }
    }
}

fn eval_curve(temp: i32, pts: [(i32, i32); 4], min_duty: i32) -> i32 {
    if temp <= 0 {
        return 0;
    }
    if temp < pts[0].0 {
        return 0;
    }
    if temp >= pts[3].0 {
        return pts[3].1.clamp(min_duty, 100);
    }
    let mut raw = pts[0].1;
    for w in pts.windows(2) {
        let (t0, d0) = w[0];
        let (t1, d1) = w[1];
        if temp >= t0 && temp <= t1 {
            let span = (t1 - t0).max(1);
            raw = d0 + (d1 - d0) * (temp - t0) / span;
            break;
        }
    }
    let stepped = ((raw + 2) / 5) * 5;
    stepped.clamp(min_duty, 100)
}

fn push_rpm(
    raw: Option<i32>,
    stamp: Instant,
    readings: &mut VecDeque<i32>,
    history: &mut VecDeque<(Instant, i32)>,
) -> Option<i32> {
    if let Some(t) = raw {
        readings.push_back(t);
        if readings.len() > 3 {
            readings.pop_front();
        }
        let smoothed = if readings.len() == 3 {
            let mut samples = [readings[0], readings[1], readings[2]];
            samples.sort_unstable();
            samples[1]
        } else {
            t
        };
        history.push_back((stamp, smoothed));
        while history
            .front()
            .is_some_and(|(tm, _)| tm.elapsed().as_secs() >= 60)
            || history.len() > 80
        {
            history.pop_front();
        }
        Some(smoothed)
    } else {
        readings.clear();
        history.clear();
        None
    }
}

impl FanDeck {
    pub(crate) fn start() -> Self {
        crate::diagnostics::sync_remote_fan_profiles();
        let rx = Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let tx = rx.clone();
        let mut app = Self {
            started: Instant::now(),
            history: Default::default(),
            gpu_history: Default::default(),
            fine: HashMap::new(),
            readings: Default::default(),
            gpu_readings: Default::default(),
            details: false,
            sending: None,
            child: None,
            input: None,
            rx,
            scan: Scan::default(),
            pending: Scan::default(),
            last: None,
            targets: HashMap::new(),
            curve: CurvePreset::Off,
            last_curve_at: None,
            last_curve_duty: -1,
            auto_game_active: false,
            error: String::new(),
        };
        let p = match runtime::prepare() {
            Ok(p) => p,
            Err(e) => {
                app.error =
                    format!("Không thể mở bộ điều khiển quạt: {e}. Hãy chạy với quyền quản trị.");
                return app;
            }
        };
        match Command::new(p.join("Bridge.exe"))
            .current_dir(p)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
        {
            Ok(mut c) => {
                let input = Arc::new(std::sync::Mutex::new(c.stdin.take().unwrap()));
                app.input = Some(input.clone());
                let pipe = c.stdout.take().unwrap();
                std::thread::spawn(move || {
                    let mut batch = Vec::new();
                    for l in BufReader::new(pipe).lines().map_while(Result::ok) {
                        if l == "END" && writeln!(input.lock().unwrap(), "PING").is_err() {
                            break;
                        }
                        let complete = l == "END" || l.starts_with("ERR ");
                        batch.push(l);
                        if complete {
                            tx.force_push((Instant::now(), std::mem::take(&mut batch)));
                        }
                    }
                });
                app.child = Some(c);
            }
            Err(e) => app.error = e.to_string(),
        }
        app
    }

    fn send(&mut self, s: &str) {
        if let Some(input) = self.input.as_ref() {
            let mut p = input.lock().unwrap();
            if writeln!(p, "{s}").is_err() {
                self.error = "Mất kết nối với bộ điều khiển".into()
            }
        }
    }

    fn stop(&mut self) {
        self.send("QUIT");
        if let Some(mut c) = self.child.take() {
            self.input.take();
            let _ = c.wait();
        }
        publish_telemetry(&self.scan, false);
    }

    #[allow(dead_code)]
    pub(crate) fn apply_game_mode(&mut self, in_game: bool) {
        if in_game == self.auto_game_active {
            return;
        }
        self.auto_game_active = in_game;
        if in_game {
            if self.curve == CurvePreset::Off {
                self.curve = CurvePreset::Balanced;
                self.last_curve_at = None;
                self.last_curve_duty = -1;
            }
        } else if self.curve == CurvePreset::Balanced {
            self.curve = CurvePreset::Off;
            self.last_curve_at = None;
            self.last_curve_duty = -1;
            let ids: Vec<String> = self.scan.duty_fans().map(|f| f.id.clone()).collect();
            for id in ids {
                self.send(&format!("{id} 0"));
            }
        }
    }

    pub(crate) fn poll_background(&mut self) {
        while let Some((stamp, batch)) = self.rx.pop() {
            for line in batch {
                match line.as_str() {
                    "BEGIN" => self.pending = Scan::default(),
                    "END" => {
                        self.scan = std::mem::take(&mut self.pending);
                        self.scan.tach = push_rpm(
                            self.scan.tach,
                            stamp,
                            &mut self.readings,
                            &mut self.history,
                        );
                        self.scan.tach_gpu = push_rpm(
                            self.scan.tach_gpu,
                            stamp,
                            &mut self.gpu_readings,
                            &mut self.gpu_history,
                        );
                        self.last = Some(stamp);
                        publish_telemetry(&self.scan, true);
                        self.tick_curve();
                    }
                    s if s.starts_with("ERR ") => self.error = s[4..].into(),
                    s => self.pending.parse(s),
                }
            }
        }
    }
    fn tick_curve(&mut self) {
        if self.curve == CurvePreset::Off || self.sending.is_some() || self.scan.duty_fans().next().is_none() {
            return;
        }
        let max_temp = self
            .scan
            .sens
            .cpu_temp
            .into_iter()
            .chain(self.scan.sens.gpu_temp)
            .fold(0.0_f32, f32::max)
            .round() as i32;
        let fallback_temp = self
            .scan
            .duty_fans()
            .map(|f| f.temp)
            .max()
            .unwrap_or(0);
        let temp = if max_temp > 0 { max_temp } else { fallback_temp };
        if temp <= 0 {
            return;
        }
        let pts = self.curve.points();
        let is_ec = self
            .scan
            .fans
            .iter()
            .any(|f| f.id == "/ec/fan" || f.id == "/ec/cpu" || f.id == "/ec/gpu");
        let target = eval_curve(temp, pts, if is_ec { 40 } else { 30 });
        let rising = target > self.last_curve_duty;
        let wait = Duration::from_secs(if rising { 2 } else { 4 });
        let due = self.last_curve_at.is_none_or(|t| t.elapsed() >= wait);
        if due && (self.last_curve_duty < 0 || (target - self.last_curve_duty).abs() >= 5 || target == 0 && self.last_curve_duty != 0) {
            self.last_curve_at = Some(Instant::now());
            self.last_curve_duty = target;
            let ids: Vec<String> = self
                .scan
                .duty_fans()
                .filter(|f| f.manual != target)
                .map(|f| f.id.clone())
                .collect();
            for id in ids {
                if !is_ec && temp >= 80 && target > 0 {
                    continue;
                }
                self.send(&format!("{id} {target}"));
            }
        }
    }

    pub(crate) fn is_settled_for_capture(&self) -> bool {
        self.last
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(150))
            || !self.error.is_empty()
    }
}

impl Drop for FanDeck {
    fn drop(&mut self) {
        self.stop()
    }
}

include!("panel.rs");

impl FanDeck {
    pub(crate) fn show(&mut self, ui: &mut Ui) {
        ui.ctx().request_repaint_after(Duration::from_millis(350));
        self.poll_background();

        let live = self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
            && self
                .child
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
        if !live {
            publish_telemetry(&self.scan, false);
        }

        let mut command: Option<String> = None;
        if let Some((id, v, start)) = &self.sending {
            let got = self.scan.fans.iter().any(|f| &f.id == id && f.manual == *v);
            if got || !self.error.is_empty() || start.elapsed().as_secs() > 6 {
                if !got && self.error.is_empty() {
                    self.error = "Bộ điều khiển quạt chưa xác nhận lệnh. Hãy quét lại.".into();
                }
                self.sending = None;
            }
        }

        let temp = self
            .scan
            .sens
            .cpu_temp
            .map(|v| v.round() as i32)
            .unwrap_or_else(|| {
                self.scan
                    .hw
                    .iter()
                    .find(|(k, _, _)| k == "Cpu")
                    .map(|x| x.2)
                    .unwrap_or(0)
            });
        let active = live && self.scan.fans.iter().any(|f| f.manual > 0);
        let mut restart = false;

        ui.add_space(4.0);
        egui::Frame::none()
            .fill(PANEL)
            .stroke(Stroke::new(1.0_f32, LINE))
            .rounding(Rounding::same(RADIUS_CTRL))
            .inner_margin(egui::Margin::symmetric(14.0, 10.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(semi_text("Điều khiển quạt & Nhiệt độ", 13.5).color(WHITE));
                    if live && temp > 0 {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(format!("CPU: {temp} °C"))
                                .size(12.5)
                                .monospace()
                                .color(if temp >= 80 { GOLD } else { ACCENT }),
                        );
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let can_scan = !active && self.sending.is_none();
                        if ui
                            .add_enabled(
                                can_scan,
                                Button::new(
                                    RichText::new("Quét lại")
                                        .size(12.0)
                                        .color(if can_scan { WHITE } else { FG_MUTE }),
                                )
                                .fill(PANEL_HI)
                                .stroke(Stroke::new(1.0_f32, LINE))
                                .rounding(Rounding::same(RADIUS_CTRL))
                                .min_size(vec2(88.0, 26.0)),
                            )
                            .clicked()
                        {
                            restart = true;
                        }
                    });
                });
            });

        // Thanh hồ sơ dòng máy: hiển thị profile đang nhận diện và mode điều khiển.
        if live && !self.scan.sys_profile.is_empty() {
            ui.add_space(6.);
            let mode_badge = match self.scan.sys_mode.as_str() {
                "msi-ec-single" => ("EC 1 quạt (Ghi trực tiếp)", GREEN),
                "msi-ec-dual" => ("EC 2 quạt (CPU + GPU)", GREEN),
                "lhm-pwm" => ("SuperIO / GPU PWM", ACCENT),
                "wmi-asus" => ("ASUS WMI (Hồ sơ quạt)", GREEN),
                "wmi-lenovo" => ("Lenovo WMI (SmartFan)", GREEN),
                "pawnio-missing" => ("Thiếu driver PawnIO", GOLD),
                _ => ("Chế độ chỉ đọc", DIM),
            };
            ui.horizontal(|ui| {
                ui.label(RichText::new(&self.scan.sys_profile).color(WHITE).size(12.5));
                ui.label(RichText::new("|").color(FG_MUTE));
                ui.label(RichText::new(mode_badge.0).color(mode_badge.1).size(12.0));
            });
        }
        if live && self.scan.duty_fans().next().is_some() {
            ui.add_space(6.);
            ui.horizontal(|ui| {
                ui.label(RichText::new("Tự động theo nhiệt:").color(DIM).size(12.5));
                let mut cur = self.curve;
                egui::ComboBox::from_id_salt("fan_curve_preset")
                    .selected_text(cur.label())
                    .width(210.0)
                    .show_ui(ui, |ui| {
                        for c in [
                            CurvePreset::Off,
                            CurvePreset::Quiet,
                            CurvePreset::Balanced,
                            CurvePreset::Cool,
                        ] {
                            if ui.selectable_label(cur == c, c.label()).clicked() {
                                cur = c;
                                self.curve = c;
                                self.last_curve_at = None;
                                self.last_curve_duty = -1;
                                if c == CurvePreset::Off {
                                    let ids: Vec<String> =
                                        self.scan.duty_fans().map(|f| f.id.clone()).collect();
                                    for id in ids {
                                        self.send(&format!("{id} 0"));
                                    }
                                }
                            }
                        }
                    });
                if self.curve != CurvePreset::Off && self.last_curve_duty >= 0 {
                    ui.label(
                        RichText::new(format!("Mục tiêu: {}%", self.last_curve_duty))
                            .color(GREEN)
                            .size(12.0),
                    );
                }
            });
        }

        ui.add_space(10.);
        if !self.error.is_empty() {
            if self.error.contains("ngoài ứng dụng") {
                ui.label(RichText::new(&self.error).color(GOLD).size(12.0));
            } else {
                crate::diagnostics::report_detail(crate::diagnostics::Code::Fan, &self.error);
                ui.colored_label(RED, &self.error);
                if self.error.contains("cửa sổ khác") {
                    ui.label("Đóng FanDeck đang chạy riêng, sau đó bấm Quét lại.");
                }
            }
        }
        if self.scan.fans.is_empty() && self.error.is_empty() {
            ui.add_space(18.);
            if live && self.scan.sys_mode == "pawnio-missing" {
                ui.colored_label(
                    GOLD,
                    "Máy MSI có hỗ trợ EC nhưng chưa cài driver PawnIO (https://pawnio.eu/).",
                );
                ui.label("Sau khi cài PawnIO, bấm Quét lại để bật điều khiển quạt EC và Cooler Boost.");
            } else {
                ui.label(if live {
                    "Chưa có kênh ghi quạt cho dòng máy này (đang đọc nhiệt độ & RPM an toàn). Hãy bật báo lỗi để gửi mã máy giúp mở rộng hỗ trợ."
                } else if self.started.elapsed().as_secs() > 8 {
                    "Chưa kết nối được với bộ điều khiển."
                } else {
                    "Đang kiểm tra bộ điều khiển…"
                });
            }
        }
        for fan in &self.scan.fans {
            let is_ec = fan.id == "/ec/fan" || fan.id == "/ec/cpu" || fan.id == "/ec/gpu";
            let min = if is_ec { 40 } else { 30 };
            let target = self
                .targets
                .entry(fan.id.clone())
                .or_insert(if fan.manual > 0 {
                    fan.manual
                } else {
                    fan.value.clamp(min, 100)
                });
            let waiting = self
                .sending
                .as_ref()
                .is_some_and(|(id, _, _)| id == &fan.id);
            let (tach, hist) = if fan.id == "/ec/gpu" {
                (self.scan.tach_gpu, &self.gpu_history)
            } else {
                (self.scan.tach, &self.history)
            };
            let fine = self.fine.entry(fan.id.clone()).or_insert(false);
            ui.push_id(&fan.id, |ui| {
                if let Some(v) =
                    fan_panel(ui, fan, target, waiting, live, tach, hist, fine)
                {
                    command = Some(format!("{} {}", fan.id, v));
                }
            });
            ui.add_space(9.);
        }
        for rpm in &self.scan.rpm {
            if live {
                ui.label(rpm);
            }
        }
        ui.horizontal(|ui| {
            status_line(
                ui,
                if live { "Đã kết nối" } else { "Chờ tín hiệu" },
                if live { GREEN } else { FG_MUTE },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if toolbar_button(
                    ui,
                    if self.details { "Ẩn thông tin" } else { "Phần cứng" },
                ) {
                    self.details = !self.details;
                }
                ui.label(
                    RichText::new(if active {
                        "Thu xuống khay vẫn giữ quạt"
                    } else {
                        "Thoát hẳn để về Auto"
                    })
                    .color(DIM),
                );
            });
        });
        if self.details {
            let sp = crate::diagnostics::specs();
            ui.label(format!(
                "Model: {} | Main: {} | RAM: {}",
                sp.model, sp.board, sp.ram
            ));
            if !self.scan.sys_ec_fw.is_empty() {
                ui.label(format!("EC Firmware: {}", self.scan.sys_ec_fw));
            }
            for (_, name, t) in &self.scan.hw {
                if *t > 0 {
                    ui.label(format!("{name}  ({t} °C)"));
                } else {
                    ui.label(name);
                }
            }
            for f in &self.scan.fans {
                ui.label(&f.board);
            }
            ui.label("RPM ước tính từ xung quạt. Phần trăm là lệnh điều khiển của EC / PWM.");
        }
        if let Some(cmd) = command {
            self.error.clear();
            if let Some((id, v)) = cmd.split_once(' ') {
                self.sending = Some((id.into(), v.parse().unwrap(), Instant::now()));
            }
            self.send(&cmd)
        }
        if restart {
            self.stop();
            *self = Self::start()
        }
    }
}

#[test]
fn curve_never_sends_pwm_or_reset_to_wmi() {
    let mut s = Scan::default();
    for id in ["/wmi/asus", "/wmi/lenovo"] {
        s.parse(&format!("FAN\t{id}\tboard\tprofile\t0\t0\t0"));
    }
    assert_eq!(s.fans.len(), 2);
    assert!(s.duty_fans().next().is_none());
    s.parse("FAN\t/gpu/fan\tGPU\tFan\t60\t70\t70");
    assert_eq!(s.duty_fans().map(|f| f.id.as_str()).collect::<Vec<_>>(), ["/gpu/fan"]);
}

#[test]
fn measured_speed_is_independent_of_command() {
    let mut s = Scan::default();
    s.parse("FAN\t/ec/fan\tBoard\tFan\t64\t95\t95");
    assert!(s.tach.is_none());
    s.parse("TACH\t3609");
    assert_eq!(s.tach, Some(3609));
    s.parse("TACH\t0");
    assert_eq!(s.tach, None);
}

#[test]
fn dual_ec_and_sys_profile_parse() {
    let mut s = Scan::default();
    s.parse("SYS\tMicro-Star\tKatana 15\tMS-1585\t1585EMS1.105\tMSI Thin / Sword 15 (2 quạt EC)\tmsi-ec-dual");
    s.parse("TACH\t3200");
    s.parse("TACH_GPU\t3450");
    s.parse("FAN\t/ec/cpu\tMS-1585 / 1585EMS1.105\tQuạt CPU (EC)\t62\t50\t0");
    s.parse("FAN\t/ec/gpu\tMS-1585 / 1585EMS1.105\tQuạt GPU (EC)\t58\t45\t45");
    s.parse("SENS\tcpu_temp\t62.5");
    assert_eq!(s.sys_mode, "msi-ec-dual");
    assert_eq!(s.tach, Some(3200));
    assert_eq!(s.tach_gpu, Some(3450));
    assert_eq!(s.fans.len(), 2);
    assert_eq!(s.sens.cpu_temp, Some(62.5));
}

#[test]
fn guard() {
    assert!(!safe(0) && safe(79) && !safe(80));
}

#[test]
fn multiple() {
    let mut s = Scan::default();
    for l in [
        "FAN\t/cpu/1\tBoard\tCPU Fan\t55\t40\t0",
        "FAN\t/gpu/1\tCard\tGPU Fan\t66\t65\t65",
        "FAN\tbad",
    ] {
        s.parse(l)
    }
    assert_eq!(s.fans.len(), 2);
    assert_eq!(s.fans[1].manual, 65);
}

#[test]
fn read_only() {
    let mut s = Scan::default();
    s.parse("RPM\tCPU Fan\t2300");
    assert!(s.fans.is_empty());
    assert_eq!(s.rpm.len(), 1);
}

#[test]
fn fan_curve_interpolates_and_respects_idle() {
    let pts = CurvePreset::Balanced.points();
    assert_eq!(eval_curve(40, pts, 40), 0);
    assert_eq!(eval_curve(45, pts, 40), 40);
    assert_eq!(eval_curve(85, pts, 40), 100);
    assert!((40..=100).contains(&eval_curve(66, pts, 40)));
}

#[test]
fn minimum_width_presets() {
    let ctx = Context::default();
    let mut target = 60;
    let mut fine = false;
    let history = Default::default();
    let fan = Fan {
        id: "/ec/fan".into(),
        name: "Quạt chung CPU + GPU".into(),
        board: "MS-13Q1".into(),
        temp: 63,
        value: 60,
        manual: 60,
    };
    for (x, y, expected) in [
        (489., 90., 50),
        (328., 152., 60),
        (489., 152., 100),
        (328., 90., 0),
    ] {
        let pos = pos2(x, y);
        let mut sent = vec![];
        for button in [None, Some(true), Some(false)] {
            let mut events = vec![Event::PointerMoved(pos)];
            if let Some(pressed) = button {
                events.push(Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                });
            }
            let _ = ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(582., 460.))),
                    events,
                    ..Default::default()
                },
                |ctx| {
                    CentralPanel::default()
                        .frame(Frame::none())
                        .show(ctx, |ui| {
                            if let Some(v) = fan_panel(
                                ui,
                                &fan,
                                &mut target,
                                false,
                                true,
                                Some(3600),
                                &history,
                                &mut fine,
                            ) {
                                sent.push(v);
                            }
                        });
                },
            );
        }
        assert_eq!(sent, vec![expected]);
    }
}
