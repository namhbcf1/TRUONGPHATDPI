mod runtime;
use eframe::egui::*;
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};
const GREEN: Color32 = Color32::from_rgb(76, 228, 186);
const BLUE: Color32 = Color32::from_rgb(139, 190, 255);
const DIM: Color32 = Color32::from_rgb(159, 178, 198);
#[derive(Default)]
struct Scan {
    tach: Option<i32>,
    hw: Vec<(String, String, i32)>,
    rpm: Vec<String>,
    fans: Vec<Fan>,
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
    fn parse(&mut self, s: &str) {
        let a: Vec<_> = s.split('\t').collect();
        let n = |v: &str| v.parse::<i32>().unwrap_or(-1);
        match a.as_slice() {
            ["TACH", rpm] => self.tach = rpm.parse().ok().filter(|v| (500..=12000).contains(v)),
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
    history: std::collections::VecDeque<(Instant, i32)>,
    fine: bool,
    readings: std::collections::VecDeque<i32>,
    details: bool,
    sending: Option<(String, i32, Instant)>,
    input: Option<std::sync::Arc<std::sync::Mutex<std::process::ChildStdin>>>,

    child: Option<Child>,
    rx: Arc<crossbeam_queue::ArrayQueue<(Instant, Vec<String>)>>,
    scan: Scan,
    pending: Scan,
    last: Option<Instant>,

    targets: HashMap<String, i32>,
    error: String,
}
impl FanDeck {
    pub(crate) fn start() -> Self {
        let rx = Arc::new(crossbeam_queue::ArrayQueue::new(64));
        let tx = rx.clone();
        let mut app = Self {
            started: Instant::now(),
            history: Default::default(),
            fine: false,
            readings: Default::default(),
            details: false,
            sending: None,
            child: None,
            input: None,
            rx,
            scan: Scan::default(),
            pending: Scan::default(),
            last: None,

            targets: HashMap::new(),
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
        {
            match Command::new(p.join("Bridge.exe"))
                .current_dir(p)
                .creation_flags(0x08000000)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
            {
                Ok(mut c) => {
                    let input = std::sync::Arc::new(std::sync::Mutex::new(c.stdin.take().unwrap()));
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
                    app.child = Some(c)
                }
                Err(e) => app.error = e.to_string(),
            }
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
        while let Some((stamp, batch)) = self.rx.pop() {
            for line in batch {
                match line.as_str() {
                    "BEGIN" => self.pending = Scan::default(),
                    "END" => {
                        self.scan = std::mem::take(&mut self.pending);
                        if let Some(t) = self.scan.tach {
                            self.readings.push_back(t);
                            if self.readings.len() > 3 {
                                self.readings.pop_front();
                            }
                            if self.readings.len() == 3 {
                                let mut samples =
                                    [self.readings[0], self.readings[1], self.readings[2]];
                                samples.sort_unstable();
                                self.scan.tach = Some(samples[1]);
                            }
                            self.history.push_back((stamp, self.scan.tach.unwrap()));
                            while self
                                .history
                                .front()
                                .is_some_and(|(t, _)| t.elapsed().as_secs() >= 60)
                                || self.history.len() > 80
                            {
                                self.history.pop_front();
                            }
                        } else {
                            self.readings.clear();
                            self.history.clear();
                        }
                        self.last = Some(stamp)
                    }
                    s if s.starts_with("ERR ") => self.error = s[4..].into(),
                    s => self.pending.parse(s),
                }
            }
        }
        let live = self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(4))
            && self
                .child
                .as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(None)));
        let mut command: Option<String> = None;
        if let Some((id, v, start)) = &self.sending {
            let got = self.scan.fans.iter().any(|f| &f.id == id && f.manual == *v);
            if got || !self.error.is_empty() || start.elapsed().as_secs() > 6 {
                if !got && self.error.is_empty() {
                    self.error = "Chưa nhận được xác nhận. Hãy kiểm tra lại mức EC.".into();
                }
                self.sending = None;
            }
        }
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 45.), Sense::hover());
        let p = ui.painter().clone();
        let o = r.left_center();
        rotor(&p, o + vec2(16., 0.), 16., GREEN);
        label(
            &p,
            o + vec2(42., -1.),
            Align2::LEFT_CENTER,
            26.,
            WHITE,
            "FanDeck",
        );
        let temp = self
            .scan
            .hw
            .iter()
            .find(|(k, _, _)| k == "Cpu")
            .map(|x| x.2)
            .unwrap_or(0);
        if live && temp > 0 {
            label(
                &p,
                r.right_center() - vec2(126., 0.),
                Align2::RIGHT_CENTER,
                16.,
                if temp >= 80 { GOLD } else { GREEN },
                format!("CPU   {temp} °C"),
            );
        }
        let active = live && self.scan.fans.iter().any(|f| f.manual > 0);
        let restart = choice(
            ui,
            Rect::from_center_size(r.right_center() - vec2(50., 0.), vec2(100., 36.)),
            "scan",
            "Quét lại",
            "",
            false,
            !active && self.sending.is_none(),
        );
        ui.add_space(12.);
        if !self.error.is_empty() {
            crate::diagnostics::report(crate::diagnostics::Code::Fan);
            ui.colored_label(Color32::LIGHT_RED, &self.error);
            if self.error.contains("cửa sổ khác") {
                ui.label("Đóng FanDeck đang chạy riêng, sau đó bấm Quét lại.");
            }
        }
        if self.scan.fans.is_empty() && self.error.is_empty() {
            ui.add_space(24.);
            ui.label(if live {
                "Không có kênh điều khiển tương thích."
            } else if self.started.elapsed().as_secs() > 8 {
                "Chưa kết nối được với bộ điều khiển."
            } else {
                "Đang kiểm tra bộ điều khiển…"
            });
        }
        for fan in &self.scan.fans {
            let min = if fan.id == "/ec/fan" { 40 } else { 30 };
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
            ui.push_id(&fan.id, |ui| {
                if let Some(v) = fan_panel(
                    ui,
                    fan,
                    target,
                    waiting,
                    live,
                    self.scan.tach,
                    &self.history,
                    &mut self.fine,
                ) {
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
            ui.label(
                RichText::new(if live {
                    "●   Đã kết nối"
                } else {
                    "●   Chờ tín hiệu"
                })
                .color(if live { GREEN } else { DIM }),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .button(if self.details {
                        "Ẩn thông tin"
                    } else {
                        "Phần cứng"
                    })
                    .clicked()
                {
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
            for (_, name, _) in &self.scan.hw {
                ui.label(name);
            }
            for f in &self.scan.fans {
                ui.label(&f.board);
            }
            ui.label("RPM ước tính từ xung quạt. Phần trăm là lệnh điều khiển của EC.");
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
