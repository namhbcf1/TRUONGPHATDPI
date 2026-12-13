//! Giao dien egui — giu phong cach toi cua ban Python.

use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Color32, FontId, RichText, Rounding, Stroke};

use crate::audio::{self, AudioMeters, AudioSettings, MicPreset, MicRouter};
use crate::audio_speaker::Splitter as SpeakerSplitter;
use crate::domains::{self, Group, Report, State};
use crate::session::Session;
use crate::tray::{Tray, TrayEvent};
use crate::updater;
use crate::diagnostics::{report, Code};
use crate::voice_test::{CaptureJob, TestPlayer, VoiceTake};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

// Bảng màu "instrument" — nền mực hơi ngả lục, một sắc hiệu chuẩn duy nhất
// là xanh tín hiệu. Màu chỉ xuất hiện ở trạng thái, núm nguồn và đường tín hiệu;
// phần còn lại là chữ và đường kẻ 1 px.
const BG: Color32 = Color32::from_rgb(0x12, 0x18, 0x20);
const PANEL: Color32 = Color32::from_rgb(0x1a, 0x23, 0x2d);
const PANEL_HI: Color32 = Color32::from_rgb(0x21, 0x2c, 0x38);
const HAIR: Color32 = Color32::from_rgb(0x30, 0x3e, 0x4c);
const HAIR_HI: Color32 = Color32::from_rgb(0x42, 0x55, 0x65);
const FG: Color32 = Color32::from_rgb(0xe9, 0xf1, 0xee);
const FG_DIM: Color32 = Color32::from_rgb(0xb5, 0xc2, 0xcf);
const FG_MUTE: Color32 = Color32::from_rgb(0x91, 0xa1, 0xb0);
const GREEN: Color32 = Color32::from_rgb(0x3d, 0xdc, 0x97);
const RED: Color32 = Color32::from_rgb(0xe5, 0x48, 0x4d);
const AMBER: Color32 = Color32::from_rgb(0xe0, 0xa3, 0x3e);
/// Sắc hiệu chuẩn: dùng cho tab đang chọn, focus và liên kết.
const ACCENT: Color32 = Color32::from_rgb(0x9a, 0xe6, 0xd0);
const ACCENT_DEEP: Color32 = Color32::from_rgb(0x2b, 0x6e, 0x63);

// Kích thước cố định — giữ nhịp dọc của cả bảng điều khiển.
const PAD: f32 = 20.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page { Steam, Audio, Fan }

enum MsgKind {
    Dim,
    Ok,
    Warn,
    Err,
}

/// Thông báo âm thanh thuộc mục nào của trang.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AudioScope {
    Speaker,
    Mic,
}

pub struct App {
    session: Option<Session>,
    busy: bool,
    msg: String,
    msg_kind: MsgKind,

    // cac job chay nen
    start_rx: Option<Receiver<Result<Session, String>>>,
    check_rx: Option<Receiver<Report>>,
    steam_rx: Option<Receiver<Result<String, String>>>,

    report: Option<Report>,
    show_details: bool,
    details_text: String,

    t0: Instant,
    promo_done: bool,
    /// Thoi diem se mo Steam (sau khi BAT 3 giay).
    pending_steam_at: Option<Instant>,
    /// Watchdog: engine con song khong, va da cuu may lan.
    engine_restarts: u32,
    last_restart_at: Option<Instant>,
    /// Tự cập nhật qua GitHub Releases.
    upd_rx: Option<Receiver<Result<Option<updater::Release>, String>>>,
    dl_rx: Option<Receiver<Result<(String, std::path::PathBuf), String>>>,
    update_ready: Option<(String, std::path::PathBuf)>,
    last_upd_check: Instant,
    /// Tự bật engine ngay khi mở app (mặc định BẬT; tắt bằng TRUONGPHAT_AUTOON=0).
    auto_on_pending: bool,
    /// Icon khay + trạng thái ẩn cửa sổ.
    tray: Tray,
    hidden: bool,
    exit_requested: bool,
    dns_restarts: u32,
    /// Có lệnh BẬT bị hoãn vì đang bận — tự chạy khi rảnh.
    pending_start: bool,
    frame_count: u32,
    /// Trang đang mở: DPI hoặc Âm thanh.
    page: Page,
    fan: Option<crate::fan::FanDeck>,
    /// Hook kiểm thử: ghim vị trí cuộn (px) khi chụp ảnh giao diện.
    debug_scroll: Option<f32>,
    /// Đang chờ một lần tự co giãn chiều cao (bật khi đổi trang).
    fit_pending: bool,
    audio_settings: AudioSettings,
    audio_inputs: Vec<String>,
    audio_outputs: Vec<String>,
    mic_router: Option<MicRouter>,
    speaker_splitter: Option<SpeakerSplitter>,
    mic_start_rx: Option<Receiver<Result<MicRouter, String>>>,
    speaker_start_rx: Option<Receiver<Result<SpeakerSplitter, String>>>,
    audio_meters: Option<std::sync::Arc<AudioMeters>>,
    audio_status: String,
    audio_error: String,
    /// Thông báo âm thanh thuộc mục nào — hiện ngay dưới mục đó, không ở cuối trang.
    audio_scope: AudioScope,
    voice_test_job: Option<CaptureJob>,
    voice_test_take: Option<VoiceTake>,
    voice_test_player: Option<TestPlayer>,
    voice_test_raw: bool,
    voice_test_status: String,
}

impl App {
    pub fn new(_cc: &eframe::CreationContext<'_>, tray: Tray) -> Self {
        let (audio_inputs, audio_outputs, default_mic, default_speaker) = audio::devices();
        let mut audio_settings = AudioSettings::load();
        if audio_settings.microphone.is_empty()
            || !audio_inputs.contains(&audio_settings.microphone)
        {
            audio_settings.microphone = if default_mic.is_empty() {
                audio_inputs.first().cloned().unwrap_or_default()
            } else {
                default_mic
            };
        }
        if audio_settings.speaker_source.is_empty()
            || !audio_outputs.contains(&audio_settings.speaker_source)
        {
            audio_settings.speaker_source = default_speaker;
        }
        audio_settings.save();
        let mut app = Self {
            session: None,
            busy: false,
            msg: if crate::elevate::is_admin() {
                "Sẵn sàng".into()
            } else {
                "Chưa có quyền Administrator — bấm BẬT, app sẽ xin quyền.".into()
            },
            msg_kind: MsgKind::Dim,
            start_rx: None,
            check_rx: None,
            steam_rx: None,
            report: None,
            show_details: false,
            details_text: String::new(),
            t0: Instant::now(),
            promo_done: false,
            pending_steam_at: None,
            engine_restarts: 0,
            last_restart_at: None,
            upd_rx: None,
            dl_rx: None,
            update_ready: None,
            last_upd_check: Instant::now(),
            auto_on_pending: std::env::var("TRUONGPHAT_AUTOON").ok().as_deref() != Some("0"),
            tray,
            hidden: false,
            exit_requested: false,
            dns_restarts: 0,
            pending_start: false,
            frame_count: 0,
            page: match std::env::var("TRUONGPHAT_PAGE").as_deref() { Ok("audio") => Page::Audio, Ok("fan") => Page::Fan, _ => Page::Steam },
            fan: None,
            debug_scroll: std::env::var("TRUONGPHAT_SCROLL")
                .ok()
                .and_then(|v| v.parse::<f32>().ok()),
            fit_pending: true,
            audio_settings,
            audio_inputs,
            audio_outputs,
            mic_router: None,
            speaker_splitter: None,
            mic_start_rx: None,
            speaker_start_rx: None,
            audio_meters: None,
            audio_status: String::new(),
            audio_error: String::new(),
            audio_scope: AudioScope::Speaker,
            voice_test_job: None,
            voice_test_take: None,
            voice_test_player: None,
            voice_test_raw: true,
            voice_test_status: "Chưa có bản thu thử".into(),
        };
        if std::env::var("TRUONGPHAT_PROMO").ok().as_deref() == Some("0") {
            app.promo_done = true;
        }
        app.check_updates();
        app
    }

    /// 10 giay sau khi mo app, mo https://tpcomhn.com/ mot lan.
    fn maybe_open_promo(&mut self) {
        // Khi Windows tu khoi dong thi KHONG mo promo (khong ai muon trinh
        // duyet tu mo luc dang nhap).
        if std::env::var("TRUONGPHAT_AUTOSTART").is_ok() {
            self.promo_done = true;
            return;
        }
        if self.promo_done {
            return;
        }
        if self.t0.elapsed() < std::time::Duration::from_secs(10) {
            return;
        }
        self.promo_done = true;
        crate::elevate::log("promo: mo https://tpcomhn.com/");
        // cmd /c start de mo bang trinh duyet mac dinh, khong hien cua so console
        let mut cmd = std::process::Command::new("cmd");
        cmd.args(["/c", "start", "", "https://tpcomhn.com/"]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x0800_0000);
        }
        let _ = cmd.spawn();
    }

    /// Mở Steam Store bằng một cửa sổ Chrome SẠCH (profile tạm).
    ///
    /// VÌ SAO CẦN: Chrome giữ DNS trong RAM của tiến trình. Nếu Chrome đã mở
    /// TRƯỚC khi bật gỡ chặn, nó đã cache `store.steampowered.com =
    /// 127.0.0.1` và giữ nguyên -> ERR_CONNECTION_REFUSED. `ipconfig
    /// /flushdns` KHÔNG xoá được cache đó; chỉ tắt hẳn Chrome mới sạch.
    ///
    /// Cách tốt hơn: mở một profile HOÀN TOÀN MỚI bằng `--user-data-dir`
    /// trỏ vào thư mục tạm. Profile mới = chưa có cache DNS nào, nên vào
    /// được ngay — và KHÔNG phải tắt Chrome hiện tại, không mất tab.
    fn open_clean_chrome(&mut self) {
        let Some(chrome) = find_chrome() else {
            self.say("Không tìm thấy chrome.exe", MsgKind::Err);
            return;
        };

        // thư mục profile tạm, xoá mỗi lần mở để chắc chắn không còn cache
        let profile_dir = std::env::temp_dir().join("TRUONGPHAT_chrome_clean");
        let _ = std::fs::remove_dir_all(&profile_dir);

        crate::elevate::log(&format!(
            "chrome sach: {} --user-data-dir={}",
            chrome,
            profile_dir.display()
        ));

        let mut cmd = std::process::Command::new(&chrome);
        cmd.arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--new-window")
            .arg("https://store.steampowered.com/");

        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);

        match cmd.spawn() {
            Ok(_) => self.say("Đã mở Steam bằng Chrome sạch (không cache).", MsgKind::Ok),
            Err(e) => self.say(format!("Không mở được Chrome: {e}"), MsgKind::Err),
        }
    }

    /// Sau khi BAT duoc 3 giay thi moi mo Steam (client + Chrome sach).
    fn maybe_start_steam(&mut self) {
        let Some(at) = self.pending_steam_at else {
            return;
        };
        if Instant::now() < at {
            return;
        }
        self.pending_steam_at = None;
        self.restart_steam();
        // Khi Windows tu khoi dong: mo Steam nhung KHONG mo Chrome (khong ai
        // muon trinh duyet bat len luc dang nhap).
        if std::env::var("TRUONGPHAT_AUTOSTART").is_err() {
            self.open_clean_chrome();
        }
    }

    fn say(&mut self, text: impl Into<String>, kind: MsgKind) {
        self.msg = text.into();
        self.msg_kind = kind;
    }

    fn msg_color(&self) -> Color32 {
        match self.msg_kind {
            MsgKind::Dim => FG_DIM,
            MsgKind::Ok => GREEN,
            MsgKind::Warn => AMBER,
            MsgKind::Err => RED,
        }
    }

    fn is_on(&self) -> bool {
        self.session.is_some()
    }

    fn start(&mut self) {
        if self.is_on() {
            return;
        }
        if self.busy {
            // Đang bận mở phiên trước (ví dụ vừa bấm TẮT rồi BẬT liền, hoặc
            // auto-on chưa xong): ghi nhớ để mở ngay khi rảnh, KHÔNG bỏ lệnh.
            crate::elevate::log("start: dang ban -> hen mo lai khi xong");
            self.pending_start = true;
            return;
        }
        if !crate::elevate::is_admin() {
            self.say("Đang xin quyền Administrator…", MsgKind::Warn);
            crate::elevate::log("nut BAT: chua co admin -> xin quyen");
            if crate::elevate::elevate() {
                crate::elevate::log("nut BAT: da mo ban admin, thoat ban hien tai");
                self.fan.take();
                std::process::exit(0);
            }
            crate::elevate::log("nut BAT: xin quyen THAT BAI");
            crate::elevate::message_box(
                "Không xin được quyền Administrator.\n\n\
                 Hãy chuột phải file EXE → Run as administrator.",
                "TRUONGPHATDPI",
                true,
            );
            self.say(
                "Không xin được quyền Administrator. Phần gỡ chặn cần quyền này.",
                MsgKind::Warn,
            );
            return;
        }

        self.busy = true;
        self.say("Đang mở driver…", MsgKind::Warn);
        let (tx, rx) = channel();
        self.start_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(Session::start());
        });
    }

    fn stop(&mut self) {
        if let Some(s) = self.session.take() {
            self.say("Đang dừng…", MsgKind::Warn);
            s.stop();
        }
        self.say("Đã tắt.", MsgKind::Dim);
    }

    fn check_steam(&mut self) {
        if self.check_rx.is_some() {
            return;
        }
        self.say("Đang kiểm tra các tên miền Steam…", MsgKind::Dim);
        let (tx, rx) = channel();
        self.check_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(domains::check_all());
        });
    }

    /// Chỉ nút trừ đưa cửa sổ xuống khay. Đổi tiêu điểm không đổi trạng thái.
    fn handle_shell(&mut self, ctx: &egui::Context) {
        use egui::ViewportCommand;

        loop {
            let ev = match self.tray.rx.try_recv() {
                Ok(e) => e,
                Err(_) => break,
            };
            match ev {
                TrayEvent::Show => {
                    self.hidden = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(ViewportCommand::Focus);
                }
                TrayEvent::Toggle => {
                    self.hidden = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    if self.is_on() {
                        self.stop();
                    } else if !self.busy {
                        crate::elevate::log("tray: bat gỡ chặn");
                        self.start();
                    }
                }
                TrayEvent::CheckUpdate => {
                    self.hidden = false;
                    ctx.send_viewport_cmd(ViewportCommand::Visible(true));
                    self.say("Đang kiểm tra bản mới…", MsgKind::Dim);
                    self.check_updates();
                }
                TrayEvent::Quit => {
                    crate::elevate::log("tray: thoat theo yeu cau");
                    self.quit(ctx);
                    return;
                }
            }
        }

        if ctx.input(|i| i.viewport().close_requested()) && !self.exit_requested {
            self.quit(ctx);
            return;
        }

        let tip = if self.busy {
            "TRUONGPHATDPI — đang xử lý"
        } else if self.is_on() {
            "TRUONGPHATDPI — ĐANG BẬT (Steam vào được)"
        } else {
            "TRUONGPHATDPI — đang tắt"
        };
        crate::tray::set_tip(tip);
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.exit_requested = true;
        self.fan.take();
        if let Some(s) = self.session.take() {
            s.stop();
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Tự cập nhật: kiểm tra GitHub Releases (mặc định BẬT).
    /// Tắt bằng biến môi trường TRUONGPHAT_NO_AUTOUPDATE=1.
    fn check_updates(&mut self) {
        if std::env::var("TRUONGPHAT_NO_AUTOUPDATE").ok().as_deref() == Some("1") {
            return;
        }
        if self.upd_rx.is_some() || self.dl_rx.is_some() || self.update_ready.is_some() {
            return;
        }
        self.last_upd_check = Instant::now();
        let (tx, rx) = channel();
        self.upd_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(updater::check(Duration::from_secs(12)));
        });
    }

    fn start_download(&mut self, rel: updater::Release) {
        let (tx, rx) = channel();
        self.dl_rx = Some(rx);
        std::thread::spawn(move || {
            let tag = rel.tag.clone();
            let res = updater::download(&rel, Duration::from_secs(180));
            let _ = tx.send(res.map(|p| (tag, p)));
        });
    }

    /// Áp dụng bản mới. Nếu engine đang chạy thì TẠM DỪNG (app sẽ tự bật lại
    /// ở bản mới) — nếu không, bản mới sẽ không bao giờ được cài khi máy chạy
    /// liên tục với engine bật.
    fn maybe_apply_update(&mut self) {
        let Some((tag, path)) = self.update_ready.clone() else {
            return;
        };
        if self.busy {
            return;
        }
        if self.session.is_some() {
            crate::elevate::log("updater: tam dung engine de cap nhat");
            self.say("Tạm dừng engine để cập nhật…", MsgKind::Warn);
            if let Some(s) = self.session.take() {
                s.stop();
            }
        }
        crate::elevate::log(&format!("updater: ap dung {tag} -> {}", path.display()));
        self.say(format!("Đang cập nhật lên {tag}…"), MsgKind::Ok);
        if let Err(e) = updater::install_and_restart(&path) {
            report(Code::UpdateApply);
            self.update_ready = None;
            self.say(format!("Cập nhật lỗi: {e}"), MsgKind::Err);
        }
    }

    /// WATCHDOG: engine sonicdpi la tien trinh con — no co the panic va chet
    /// (da tung gap that: tls.rs doc qua bien khi ClientHello dai hon MSS).
    /// Khi do TLS bi chan lai nhung GUI van hien "Dang bat" -> nguoi dung chi
    /// thay "Steam cu loi". Ham nay phat hien va tu khoi dong lai.
    fn watch_engine(&mut self) {
        if self.session.is_none() {
            return;
        }

        // Tầng DoH chết (thread recv lỗi) thì restart sonicdpi KHÔNG cứu được —
        // phải dựng lại toàn bộ phiên (driver + DoH + engine).
        let dns_dead = self
            .session
            .as_ref()
            .map(|s| !s.dns.is_running())
            .unwrap_or(false);
        if dns_dead {
            report(Code::Dns);
            crate::elevate::log("watchdog: DoH da dung -> dung lai ca phien");
            if let Some(s) = self.session.take() {
                s.stop();
            }
            self.dns_restarts += 1;
            if self.dns_restarts <= 3 {
                self.say("DoH dừng — đang mở lại…", MsgKind::Warn);
                self.start();
            } else {
                self.say("DoH hỏng liên tục. Bấm TẮT rồi BẬT lại.", MsgKind::Err);
            }
            return;
        }

        let alive = self.session.as_mut().map(|s| s.is_alive()).unwrap_or(false);

        if alive {
            // On dinh lai 60 s thi cho phep cuu tiep (reset bo dem).
            if let Some(t) = self.last_restart_at {
                if t.elapsed() > Duration::from_secs(60) {
                    self.engine_restarts = 0;
                    self.last_restart_at = None;
                }
            }
            return;
        }

        let now = Instant::now();
        if let Some(t) = self.last_restart_at {
            if now.duration_since(t) < Duration::from_secs(8) {
                return; // vua cuu, cho engine kip khoi dong
            }
        }
        if self.engine_restarts >= 8 {
            if self.engine_restarts == 8 {
                self.engine_restarts = 9;
                crate::elevate::log("watchdog: cuu 8 lan van chet -> dung tu cuu");
            }
            self.say("Engine hỏng liên tục. Bấm TẮT rồi BẬT lại.", MsgKind::Err);
            return;
        }

        report(Code::EngineExit);
        let res = self
            .session
            .as_mut()
            .map(|s| s.restart_engine())
            .unwrap_or(Ok(()));
        match res {
            Ok(()) => {
                self.engine_restarts += 1;
                self.last_restart_at = Some(now);
                crate::elevate::log(&format!(
                    "watchdog: sonicdpi chet -> da khoi dong lai (lan {})",
                    self.engine_restarts
                ));
                self.say(
                    format!(
                        "Engine bị lỗi — đã tự khởi động lại (lần {}).",
                        self.engine_restarts
                    ),
                    MsgKind::Warn,
                );
            }
            Err(e) => {
                self.engine_restarts = 9;
                crate::elevate::log(&format!("watchdog: khoi dong lai THAT BAI: {e}"));
                report(Code::EngineRecovery);
                self.say(format!("Engine chết, không cứu được: {e}"), MsgKind::Err);
            }
        }
    }

    fn pump_jobs(&mut self) {
        // --- tự cập nhật ---
        if let Some(rx) = &self.upd_rx {
            if let Ok(res) = rx.try_recv() {
                self.upd_rx = None;
                match res {
                    Ok(Some(rel)) => {
                        crate::elevate::log(&format!("updater: co ban {}", rel.tag));
                        self.say(format!("Có bản {} — đang tải…", rel.tag), MsgKind::Warn);
                        self.start_download(rel);
                    }
                    Ok(None) => {
                        crate::elevate::log(&format!(
                            "updater: da la ban moi nhat ({})",
                            env!("CARGO_PKG_VERSION")
                        ));
                    }
                    Err(e) => {
                        report(Code::UpdateCheck);
                        crate::elevate::log(&format!("updater: check loi: {e}"));
                    }
                }
            }
        }
        if let Some(rx) = &self.dl_rx {
            if let Ok(res) = rx.try_recv() {
                self.dl_rx = None;
                match res {
                    Ok((tag, path)) => {
                        crate::elevate::log(&format!(
                            "updater: da tai {tag} -> {}",
                            path.display()
                        ));
                        self.update_ready = Some((tag.clone(), path));
                        self.say(
                            format!("Đã tải bản {tag} — sẽ cập nhật khi TẮT."),
                            MsgKind::Ok,
                        );
                    }
                    Err(e) => {
                        report(Code::UpdateDownload);
                        self.say(format!("Tải bản mới lỗi: {e}"), MsgKind::Warn);
                    }
                }
            }
        }
        // khoi dong engine
        if let Some(rx) = &self.start_rx {
            if let Ok(res) = rx.try_recv() {
                self.start_rx = None;
                self.busy = false;
                // Có lệnh BẬT bị hoãn trong lúc bận -> chạy tiếp.
                if self.pending_start {
                    self.pending_start = false;
                    if self.session.is_none() {
                        crate::elevate::log("start: chay lenh BAT bi hoan");
                        self.start();
                    }
                }
                match res {
                    Ok(sess) => {
                        let fixed = sess.driver_fixed.len();
                        self.session = Some(sess);
                        if fixed > 0 {
                            self.say(
                                format!(
                                    "Đã gỡ chặn (sửa {fixed} service driver). Đang xử lý Steam…"
                                ),
                                MsgKind::Ok,
                            );
                        } else {
                            self.say("Đã gỡ chặn. Đang xử lý Steam…", MsgKind::Ok);
                        }
                        // CHO 10 GIAY roi moi mo Steam.
                        // Ly do: engine vua bat xong, DNS/TLS can vai giay on dinh.
                        // Mo Steam ngay se dinh loi -102 (Steam doc DNS truoc khi
                        // go chan kip hoat dong).
                        self.pending_steam_at = Some(Instant::now() + Duration::from_secs(10));
                        self.say("Da go chan xong - 10 giay nua mo Steam...", MsgKind::Ok);
                    }
                    Err(e) => {
                        report(if e.starts_with("Cần quyền") { Code::Admin }
                            else if e.contains("WinDivert") || e.starts_with("Driver:") { Code::Driver }
                            else if e.contains("DNS") { Code::Dns }
                            else { Code::EngineStart });
                        self.say(format!("Lỗi: {e}"), MsgKind::Err);
                    }
                }
            }
        }

        // khoi dong lai Steam
        if let Some(rx) = &self.steam_rx {
            if let Ok(res) = rx.try_recv() {
                self.steam_rx = None;
                match res {
                    Ok(m) => self.say(format!("Đã gỡ chặn · {m}. Bấm TẮT để dừng."), MsgKind::Ok),
                    Err(e) => self.say(format!("Đã gỡ chặn nhưng: {e}"), MsgKind::Warn),
                }
            }
        }

        // ket qua kiem tra Steam
        if let Some(rx) = &self.check_rx {
            if let Ok(rep) = rx.try_recv() {
                self.check_rx = None;
                let summary = rep.summary();
                let details = rep.details();
                let kind = if rep.ok { MsgKind::Ok } else { MsgKind::Warn };
                self.say(summary, kind);
                self.report = Some(rep);
                if !self.report.as_ref().map(|r| r.ok).unwrap_or(true) {
                    self.details_text = details;
                    self.show_details = true;
                }
            }
        }
    }

    fn restart_steam(&mut self) {
        if self.steam_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        self.steam_rx = Some(rx);
        std::thread::spawn(move || {
            let res = crate::steam::restart(|m| {
                let _ = m;
            });
            let _ = tx.send(res);
        });
    }

    /// Trang thai ngan gon dung o header va tren bang dieu khien.
    fn state_word(&self) -> (&'static str, Color32) {
        if self.busy {
            ("đang xử lý", AMBER)
        } else if self.is_on() {
            ("đang bật", GREEN)
        } else {
            ("đang tắt", FG_MUTE)
        }
    }

    /// Hàng thương hiệu + tab + trạng thái sống. Không dùng card: cả cửa sổ là
    /// một mặt máy, chia bằng đường kẻ 1 px.
    fn draw_header(&mut self, ui: &mut egui::Ui) {
        let header = ui.horizontal(|ui| {
            let (mark, _) = ui.allocate_exact_size(egui::vec2(28.0, 28.0), egui::Sense::hover());
            paint_mark(ui.painter(), mark);
            ui.add_space(11.0);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(semi_text("TRUONGPHATDPI", 14.5).color(FG));
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if window_button(ui, true) {
                    self.quit(ui.ctx());
                }
                if window_button(ui, false) {
                    self.hidden = crate::tray::minimize_to_tray();
                }
                ui.add_space(8.0);
                ui.label(reg_text(format!("v{}", env!("CARGO_PKG_VERSION")), 11.0).color(FG_MUTE));
                ui.add_space(14.0);
                let (state, color) = self.state_word();
                status_line(ui, state, color);
            });
        });
        if header.response.contains_pointer()
            && !ui.ctx().is_using_pointer()
            && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary))
        {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        ui.add_space(13.0);
        rule(ui);
        ui.add_space(7.0);

        ui.horizontal(|ui| {
            let width = (ui.available_width() - 2.0 * ui.spacing().item_spacing.x) / 3.0;
            for (page, label) in [(Page::Steam, "Steam"), (Page::Audio, "Âm thanh"), (Page::Fan, "Quạt")] {
                if page_tab(ui, self.page == page, label, width, page) && self.page != page {
                    self.page = page;
                    self.fit_pending = true;
                }
            }
        });
    }

    /// Trang chính: một khối tiêu đề, một điều khiển nguồn, rồi đường tín hiệu.
    fn draw_dpi_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(22.0);

        self.power_control(ui);

        ui.add_space(12.0);
        let mc = self.msg_color();
        let msg = if self.check_rx.is_some() {
            "Đang kiểm tra…".to_string()
        } else {
            self.msg.clone()
        };
        ui.horizontal(|ui| {
            ui.add_space(2.0);
            ui.label(reg_text(msg, 12.0).color(mc));
        });

        ui.add_space(20.0);
        rule(ui);
        ui.add_space(15.0);
        self.draw_pipeline(ui);
        ui.add_space(15.0);
        rule(ui);

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if text_button(ui, "Kiểm tra Steam") {
                self.check_steam();
            }
            ui.add_space(22.0);
            if text_button(ui, "Mở Âm thanh") {
                self.page = Page::Audio;
                self.fit_pending = true;
            }
        });
        if self.is_on() {
            ui.add_space(9.0);
            ui.label(
                reg_text(
                    "Bấm Tắt trước khi tắt máy.",
                    11.0,
                )
                .color(FG_MUTE),
            );
        }
        ui.add_space(8.0);
    }

    /// Khối điều khiển nguồn: cả thanh bấm được, khoá trạng thái nằm bên phải.
    fn power_control(&mut self, ui: &mut egui::Ui) {
        let on = self.is_on();
        let busy = self.busy;
        let width = ui.available_width();
        let (rect, mut resp) =
            ui.allocate_exact_size(egui::vec2(width, 82.0), egui::Sense::click());

        // Bàn phím: Space/Enter cũng bật/tắt như một cú bấm.
        if resp.has_focus()
            && ui.input(|i| i.key_pressed(egui::Key::Space) || i.key_pressed(egui::Key::Enter))
        {
            resp.mark_changed();
        }

        let base = if on {
            mix(PANEL, GREEN, 0.07)
        } else {
            PANEL
        };
        let edge = if resp.hovered() && !busy {
            HAIR_HI
        } else if on {
            mix(HAIR, GREEN, 0.45)
        } else {
            HAIR
        };

        let p = ui.painter();
        p.rect(rect, Rounding::same(12.0), base, Stroke::new(1.0_f32, edge));
        if resp.has_focus() {
            p.rect_stroke(
                rect.expand(3.0),
                Rounding::same(15.0),
                Stroke::new(2.0_f32, ACCENT),
            );
        }

        let state_color = if busy {
            AMBER
        } else if on {
            GREEN
        } else {
            FG_MUTE
        };

        // Biểu tượng nguồn: vòng hở + nhát đứng, vẽ bằng tay cho đúng tỉ lệ.
        let center = egui::pos2(rect.left() + 38.0, rect.center().y);
        let gap = 0.72_f32;
        let mut prev: Option<egui::Pos2> = None;
        for step in 0..=40 {
            let t = step as f32 / 40.0;
            let angle = gap + t * (std::f32::consts::TAU - gap * 2.0) - std::f32::consts::FRAC_PI_2;
            let point = center + egui::vec2(angle.cos(), angle.sin()) * 13.0;
            if let Some(q) = prev {
                // chỉ vẽ cung phía dưới chỗ hở
                if angle.sin() > -0.95 {
                    p.line_segment([q, point], Stroke::new(1.6_f32, state_color));
                }
            }
            prev = Some(point);
        }
        p.line_segment(
            [center + egui::vec2(0.0, -17.0), center + egui::vec2(0.0, -9.0)],
            Stroke::new(1.8_f32, state_color),
        );

        p.text(
            egui::pos2(rect.left() + 66.0, rect.center().y - 10.0),
            egui::Align2::LEFT_CENTER,
            "Gỡ chặn DPI",
            FontId::new(15.5, semibold_family()),
            FG,
        );
        let sub = if busy {
            "Đang bật…"
        } else if on {
            "Đang bật"
        } else {
            "Đang tắt"
        };
        p.text(
            egui::pos2(rect.left() + 66.0, rect.center().y + 11.0),
            egui::Align2::LEFT_CENTER,
            sub,
            FontId::proportional(11.5),
            if busy { AMBER } else { FG_DIM },
        );

        // Khoá bên phải — chỗ duy nhất mang màu đặc.
        let key = egui::Rect::from_center_size(
            egui::pos2(rect.right() - 72.0, rect.center().y),
            egui::vec2(104.0, 40.0),
        );
        let (key_fill, key_text, ink) = if busy {
            (mix(PANEL_HI, AMBER, 0.18), "…", AMBER)
        } else if on {
            (RED, "TẮT", Color32::from_rgb(0x22, 0x06, 0x08))
        } else {
            (GREEN, "BẬT", Color32::from_rgb(0x04, 0x14, 0x0e))
        };
        p.rect_filled(key, Rounding::same(9.0), key_fill);
        p.text(
            key.center(),
            egui::Align2::CENTER_CENTER,
            key_text,
            FontId::new(14.0, semibold_family()),
            ink,
        );

        if resp.clicked() || (resp.has_focus() && resp.changed()) {
            if on {
                self.stop();
            } else {
                self.start();
            }
        }
        if resp.hovered() && !busy {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    /// Hai lớp chặn của nhà mạng, vẽ như hai tầng tín hiệu đang chạy.
    fn draw_pipeline(&mut self, ui: &mut egui::Ui) {
        let dns_ok = self
            .session
            .as_ref()
            .map(|s| s.dns.is_running())
            .unwrap_or(false);
        let tls_ok = self
            .session
            .as_mut()
            .map(|s| s.sup.is_running())
            .unwrap_or(false);

        ui.horizontal(|ui| {
            ui.label(semi_text("Đường tín hiệu", 14.0).color(FG));
        });
        ui.add_space(10.0);

        stage_row(ui, "DNS", "Phân giải tên miền", dns_ok);
        ui.add_space(7.0);
        stage_row(ui, "TLS", "Kết nối Steam", tls_ok);
    }
}

impl App {
    fn refresh_audio_devices(&mut self) {
        let (inputs, outputs, default_mic, default_speaker) = audio::devices();
        self.audio_inputs = inputs;
        self.audio_outputs = outputs;
        if !self
            .audio_outputs
            .contains(&self.audio_settings.speaker_source)
        {
            self.audio_settings.speaker_source = default_speaker;
        }
        if !self.audio_inputs.contains(&self.audio_settings.microphone) {
            self.audio_settings.microphone = if default_mic.is_empty() {
                self.audio_inputs.first().cloned().unwrap_or_default()
            } else {
                default_mic
            };
        }
        self.audio_settings
            .mic_outputs
            .retain(|name| name.is_empty() || self.audio_outputs.contains(name));
        self.audio_settings
            .speaker_outputs
            .retain(|name| self.audio_outputs.contains(name));
        self.audio_settings.save();
    }

    fn start_mic_audio(&mut self) {
        self.audio_scope = AudioScope::Mic;
        if self.audio_settings.microphone.is_empty() {
            self.audio_error = "Chọn mic trước.".into();
            return;
        }
        let destinations: Vec<String> = self
            .audio_settings
            .mic_outputs
            .iter()
            .filter(|name| !name.is_empty())
            .cloned()
            .collect();
        if destinations.is_empty() {
            self.audio_error = "Chọn ít nhất một cổng mic đích.".into();
            return;
        }
        if crate::cable::source(&self.audio_settings.microphone)
            && destinations.iter().any(|d| crate::cable::destination(d))
        {
            self.audio_error = "Chọn mic thật làm nguồn để tránh vòng lặp VB-CABLE.".into();
            return;
        }
        if (self.speaker_splitter.is_some() || self.speaker_start_rx.is_some())
            && destinations.iter().any(|name| {
                name == &self.audio_settings.speaker_source
                    || self.audio_settings.speaker_outputs.contains(name)
            })
        {
            self.audio_error =
                "Mic và chia loa đang dùng chung cổng; đổi một tuyến để tránh vòng lặp tiếng."
                    .into();
            return;
        }
        if self.mic_start_rx.is_some() || self.mic_router.is_some() {
            return;
        }
        self.audio_error.clear();
        self.audio_status = "Đang mở mic và nạp model khử ồn…".into();
        let microphone = self.audio_settings.microphone.clone();
        let preset = self.audio_settings.preset;
        let (tx, rx) = channel();
        self.mic_start_rx = Some(rx);
        std::thread::spawn(move || {
            let result = MicRouter::start(&microphone, &destinations, preset)
                .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result);
        });
    }

    fn stop_mic_audio(&mut self) {
        // Dropping a pending receiver cancels delivery; if the worker finishes
        // after this, its newly opened router is dropped on that worker thread.
        self.mic_start_rx = None;
        if let Some(router) = self.mic_router.take() {
            router.stop_async();
        }
        self.audio_meters = None;
        self.audio_status = "Mic đã dừng".into();
    }

    fn start_speaker_audio(&mut self) {
        self.audio_scope = AudioScope::Speaker;
        if self.audio_settings.speaker_source.is_empty() {
            self.audio_error =
                "Không tìm thấy loa nguồn mặc định; bấm Làm mới rồi chọn loa.".into();
            return;
        }
        if self.audio_settings.speaker_outputs.is_empty() {
            self.audio_error = "Thêm ít nhất một loa/capture card đích.".into();
            return;
        }
        if (self.mic_router.is_some() || self.mic_start_rx.is_some())
            && (self
                .audio_settings
                .mic_outputs
                .contains(&self.audio_settings.speaker_source)
                || self.audio_settings.speaker_outputs.iter().any(|name| {
                    self.audio_settings.mic_outputs.contains(name)
                        || name == &self.audio_settings.microphone
                }))
        {
            self.audio_error =
                "Mic và chia loa đang dùng chung cổng đích; đổi tuyến để tránh vòng lặp tiếng."
                    .into();
            return;
        }
        if self.speaker_start_rx.is_some() || self.speaker_splitter.is_some() {
            return;
        }
        self.audio_error.clear();
        self.audio_status = "Đang mở loopback loa…".into();
        let source = self.audio_settings.speaker_source.clone();
        let destinations = self.audio_settings.speaker_outputs.clone();
        let (tx, rx) = channel();
        self.speaker_start_rx = Some(rx);
        std::thread::spawn(move || {
            let result = SpeakerSplitter::start(&source, &destinations);
            let _ = tx.send(result);
        });
    }

    fn stop_speaker_audio(&mut self) {
        self.speaker_start_rx = None;
        if let Some(splitter) = self.speaker_splitter.take() {
            splitter.stop_async();
        }
        self.audio_status = "Chia loa đã dừng".into();
    }

    fn poll_audio_start(&mut self) {
        if let Some(rx) = &self.mic_start_rx {
            match rx.try_recv() {
                Ok(Ok(router)) => {
                    self.mic_start_rx = None;
                    self.audio_meters = Some(Arc::clone(&router.meters));
                    self.mic_router = Some(router);
                    self.audio_status = "Mic đang chạy".into();
                    self.audio_settings.save();
                }
                Ok(Err(error)) => {
                    self.mic_start_rx = None;
                    self.audio_scope = AudioScope::Mic;
                    self.audio_status = "Mic đã dừng".into();
                    report(if error.contains("khử ồn") { Code::Denoise } else { Code::Mic });
                    self.audio_error = error;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.mic_start_rx = None;
                    self.audio_scope = AudioScope::Mic;
                    self.audio_status = "Mic không khởi động được".into();
                    self.audio_error = "Luồng mở mic đã dừng bất ngờ.".into();
                    report(Code::Mic);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.speaker_start_rx {
            match rx.try_recv() {
                Ok(Ok(splitter)) => {
                    self.speaker_start_rx = None;
                    self.audio_scope = AudioScope::Speaker;
                    self.audio_error = splitter.warnings().join("; ");
                    self.speaker_splitter = Some(splitter);
                    self.audio_status = "Chia loa đang chạy".into();
                    self.audio_settings.save();
                }
                Ok(Err(error)) => {
                    self.speaker_start_rx = None;
                    report(Code::Speaker);
                    self.audio_scope = AudioScope::Speaker;
                    self.audio_status = "Chia loa đã dừng".into();
                    self.audio_error = error;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.speaker_start_rx = None;
                    self.audio_scope = AudioScope::Speaker;
                    self.audio_status = "Chia loa không khởi động được".into();
                    self.audio_error = "Luồng loopback loa đã dừng bất ngờ.".into();
                    report(Code::Speaker);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn draw_audio_page(&mut self, ui: &mut egui::Ui) {
        self.poll_voice_test();
        self.poll_audio_start();
        if let Some(error) = self
            .speaker_splitter
            .as_mut()
            .and_then(|splitter| splitter.take_error())
        {
            self.audio_error = error;
            report(Code::Speaker);
            self.stop_speaker_audio();
        }

        ui.add_space(14.0);

        let mut refresh = false;
        let mut config_changed = false;
        let mut mic_action = false;
        let mut speaker_action = false;

        // --- Loa ---
        ui.horizontal(|ui| {
            ui.label(semi_text("Chia loa", 17.0).color(FG));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if text_button(ui, "Làm mới thiết bị") {
                    refresh = true;
                }
            });
        });
        ui.add_space(8.0);
        config_changed |= audio_combo(
            ui,
            "Loa nguồn",
            "audio-speaker-source",
            &mut self.audio_settings.speaker_source,
            &self.audio_outputs,
        );
        ui.add_space(2.0);
        let mut remove_speaker = None;
        for (index, destination) in self.audio_settings.speaker_outputs.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                config_changed |= audio_combo(
                    ui,
                    &format!("Loa {}", index + 1),
                    ("audio-speaker-dest", index),
                    destination,
                    &self.audio_outputs,
                );
                if icon_button(ui, "Xoá").clicked() {
                    remove_speaker = Some(index);
                }
            });
        }
        if let Some(index) = remove_speaker {
            self.audio_settings.speaker_outputs.remove(index);
            config_changed = true;
        }
        if add_button(ui, "+ Thêm loa / capture card") {
            self.audio_settings.speaker_outputs.push(String::new());
            config_changed = true;
        }
        ui.add_space(10.0);
        rule(ui);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let active = self.speaker_splitter.is_some();
            let starting = self.speaker_start_rx.is_some();
            let (label, color) = if active {
                ("Đang chia loa", GREEN)
            } else if starting {
                ("Đang mở loa…", AMBER)
            } else {
                ("Loa đang tắt", FG_MUTE)
            };
            status_line(ui, label, color);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if active || starting {
                    speaker_action = action_button(ui, "Dừng loa", RED);
                } else {
                    speaker_action = action_button(ui, "Bắt đầu loa", GREEN);
                }
            });
        });
        // Phản hồi nằm ngay dưới nút vừa bấm, không ở cuối trang.
        if self.audio_scope == AudioScope::Speaker {
            if !self.audio_error.is_empty() {
                ui.add_space(10.0);
                error_note(ui, &self.audio_error);
            } else if !self.audio_status.is_empty() {
                ui.add_space(8.0);
                ui.label(reg_text(&self.audio_status, 11.5).color(FG_MUTE));
            }
        }

        // --- Mic ---
        ui.add_space(14.0);
        rule(ui);
        ui.add_space(14.0);
        ui.label(semi_text("Micro", 17.0).color(FG));
        let cable = self.audio_outputs.iter().find(|d| crate::cable::destination(d));
        let capture = self.audio_inputs.iter().any(|d| crate::cable::source(d));
        ui.horizontal_wrapped(|ui| {
            if let (Some(dest), true) = (cable, capture) {
                if ui.button("Xuất mic sang TikTok").on_hover_text("Thay các mic đích bằng CABLE Input").clicked() {
                    let mic = &mut self.audio_settings.microphone;
                    if mic.is_empty() || crate::cable::source(mic) {
                        *mic = self.audio_inputs.iter().find(|d| !crate::cable::source(d))
                            .cloned().unwrap_or_default();
                    }
                    self.audio_settings.mic_outputs = vec![dest.clone()];
                    self.audio_scope = AudioScope::Mic;
                    self.audio_error.clear();
                    self.audio_status.clear();
                    config_changed = true;
                }
                ui.label("Chọn mic thật → Bắt đầu mic. Trong LIVE Studio chọn CABLE Output.");
            } else if cable.is_some() || capture {
                ui.label("VB-CABLE thiếu một đầu. Bật cả CABLE Input và CABLE Output rồi làm mới thiết bị.");
            } else {
                if ui.button("Cài VB-CABLE").clicked() {
                    self.audio_scope = AudioScope::Mic;
                    self.audio_error.clear();
                    self.audio_status.clear();
                    match crate::cable::install() {
                        Ok(()) => self.audio_status = "Chọn Install Driver, khởi động lại Windows rồi mở lại app.".into(),
                        Err(e) => {
                            report(Code::Cable);
                            self.audio_error = e.to_string();
                        }
                    }
                }
                ui.label("Mic ảo cho TikTok LIVE Studio");
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.hyperlink_to("VB-CABLE của VB-Audio · www.vb-cable.com", "https://www.vb-cable.com/");
            ui.small("Donationware · Mọi đóng góp đều được hoan nghênh.");
        });
        ui.add_space(2.0);
        ui.label(
            reg_text(
                "Tối đa 8 cổng đích.",
                11.5,
            )
            .color(FG_MUTE),
        );
        ui.add_space(8.0);
        config_changed |= audio_combo(
            ui,
            "Mic nguồn",
            "audio-mic-source",
            &mut self.audio_settings.microphone,
            &self.audio_inputs,
        );
        ui.add_space(2.0);
        let mic_dest_count = self.audio_settings.mic_outputs.len();
        let mut remove_mic = None;
        for index in 0..mic_dest_count {
            let mut destination = self.audio_settings.mic_outputs[index].clone();
            ui.horizontal(|ui| {
                if audio_combo(
                    ui,
                    &format!("Mic đích {}", index + 1),
                    ("audio-mic-dest", index),
                    &mut destination,
                    &self.audio_outputs,
                ) {
                    self.audio_settings.mic_outputs[index] = destination;
                    config_changed = true;
                }
                if icon_button(ui, "Xoá").clicked() {
                    remove_mic = Some(index);
                }
            });
        }
        if let Some(index) = remove_mic {
            self.audio_settings.mic_outputs.remove(index);
            config_changed = true;
        }
        if self.audio_settings.mic_outputs.len() < 8
            && add_button(ui, "+ Thêm cổng mic")
        {
            self.audio_settings.mic_outputs.push(String::new());
            config_changed = true;
        }

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.label(reg_text("Chế độ khử ồn", 12.0).color(FG_DIM));
            ui.add_space(10.0);
            egui::ComboBox::from_id_salt("audio-mic-preset")
                .width(190.0)
                .selected_text(
                    RichText::new(self.audio_settings.preset.name())
                        .size(12.5)
                        .color(FG),
                )
                .show_ui(ui, |ui| {
                    for preset in [
                        MicPreset::Balanced,
                        MicPreset::Keyboard,
                        MicPreset::Quiet,
                        MicPreset::Noisy,
                    ] {
                        if ui
                            .selectable_value(
                                &mut self.audio_settings.preset,
                                preset,
                                preset.name(),
                            )
                            .changed()
                        {
                            config_changed = true;
                        }
                    }
                });
        });

        ui.add_space(10.0);
        rule(ui);
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            let mic_active = self.mic_router.is_some();
            let mic_starting = self.mic_start_rx.is_some();
            let (mic_label, mic_color) = if mic_active {
                ("Mic đang chạy", GREEN)
            } else if mic_starting {
                ("Đang mở mic…", AMBER)
            } else {
                ("Mic đang tắt", FG_MUTE)
            };
            status_line(ui, mic_label, mic_color);
            if let Some(meters) = &self.audio_meters {
                let model_state = meters
                    .denoise_state
                    .load(std::sync::atomic::Ordering::Relaxed);
                match model_state {
                    1 => status_line(ui, "DeepFilterNet 3", GREEN),
                    0 => status_line(ui, "Đang nạp model", AMBER),
                    _ => status_line(ui, "Passthrough — model lỗi", AMBER),
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if mic_active || mic_starting {
                    mic_action = action_button(ui, "Dừng mic", RED);
                } else {
                    mic_action = action_button(ui, "Bắt đầu mic", GREEN);
                }
            });
        });
        if self.audio_scope == AudioScope::Mic {
            if !self.audio_error.is_empty() {
                ui.add_space(10.0);
                error_note(ui, &self.audio_error);
            } else if !self.audio_status.is_empty() {
                ui.add_space(8.0);
                ui.label(reg_text(&self.audio_status, 11.5).color(FG_MUTE));
            }
        }
        if let Some(meters) = &self.audio_meters {
            let (input_db, output_db) = meters.mic_levels();
            ui.add_space(10.0);
            db_meter(ui, "Vào", input_db);
            ui.add_space(5.0);
            db_meter(ui, "Ra", output_db);
        }

        if config_changed {
            self.audio_settings.save();
            if self.mic_router.is_some() || self.mic_start_rx.is_some() {
                self.stop_mic_audio();
                self.audio_scope = AudioScope::Mic;
                self.audio_status = "Đổi thiết bị/preset — bấm Bắt đầu mic để áp dụng".into();
            }
            if self.speaker_splitter.is_some() || self.speaker_start_rx.is_some() {
                self.stop_speaker_audio();
                self.audio_scope = AudioScope::Speaker;
                self.audio_status = "Đổi tuyến loa — bấm Bắt đầu loa để áp dụng".into();
            }
        }
        if refresh {
            self.refresh_audio_devices();
            if self.mic_router.is_some() || self.mic_start_rx.is_some() {
                self.stop_mic_audio();
            }
            if self.speaker_splitter.is_some() || self.speaker_start_rx.is_some() {
                self.stop_speaker_audio();
            }
        }
        if mic_action {
            if self.mic_router.is_some() || self.mic_start_rx.is_some() {
                self.stop_mic_audio();
            } else {
                self.start_mic_audio();
            }
        }
        if speaker_action {
            if self.speaker_splitter.is_some() || self.speaker_start_rx.is_some() {
                self.stop_speaker_audio();
            } else {
                self.start_speaker_audio();
            }
        }

        self.draw_voice_test(ui);
    }

    fn start_voice_test(&mut self) {
        if self.voice_test_job.is_some() {
            return;
        }
        if self.audio_settings.microphone.is_empty() {
            self.voice_test_status = "Chọn mic nguồn trước.".into();
            return;
        }
        self.voice_test_player = None;
        self.voice_test_take = None;
        self.voice_test_status = "Đang thu mic 5 giây — hãy nói bình thường…".into();
        self.voice_test_job = Some(CaptureJob::start(
            self.audio_settings.microphone.clone(),
            self.audio_settings.preset,
        ));
    }

    fn poll_voice_test(&mut self) {
        let result = self.voice_test_job.as_ref().and_then(CaptureJob::try_take);
        if let Some(result) = result {
            self.voice_test_job = None;
            match result {
                Ok(take) => {
                    self.voice_test_take = Some(take);
                    self.voice_test_status =
                        "Đã thu xong — nghe Raw và Đã khử ồn để so sánh.".into();
                }
                Err(error) => self.voice_test_status = error.to_string(),
            }
        }
        if self
            .voice_test_player
            .as_ref()
            .is_some_and(TestPlayer::finished)
        {
            self.voice_test_player = None;
        }
    }

    fn play_voice_test(&mut self, raw: bool) {
        let Some(take) = &self.voice_test_take else {
            self.voice_test_status = "Thu thử trước rồi hãy nghe.".into();
            return;
        };
        let samples = if raw { &take.raw } else { &take.cleaned };
        match TestPlayer::play(samples) {
            Ok(player) => {
                self.voice_test_player = Some(player);
                self.voice_test_raw = raw;
                self.voice_test_status = if raw {
                    "Đang phát mic gốc…"
                } else {
                    "Đang phát bản đã khử ồn…"
                }
                .into();
            }
            Err(error) => self.voice_test_status = format!("Không phát được: {error:#}"),
        }
    }

    fn draw_voice_test(&mut self, ui: &mut egui::Ui) {
        ui.add_space(14.0);
        rule(ui);
        ui.add_space(14.0);
        ui.label(semi_text("Thử mic", 17.0).color(FG));
        ui.add_space(8.0);

        let recording = self.voice_test_job.is_some();
        let has_take = self.voice_test_take.is_some();
        ui.horizontal(|ui| {
            let label = if recording {
                "Đang thu…"
            } else {
                "Thu 5 giây"
            };
            if primary_button(ui, label, !recording) {
                self.start_voice_test();
            }
            if recording && text_button(ui, "Huỷ") {
                if let Some(job) = &self.voice_test_job {
                    job.cancel();
                }
                self.voice_test_status = "Đang huỷ…".into();
            }
            ui.add_space(14.0);
            let raw_playing = self.voice_test_player.is_some() && self.voice_test_raw;
            let clean_playing = self.voice_test_player.is_some() && !self.voice_test_raw;
            if ghost_button(ui, if raw_playing { "Dừng Raw" } else { "Nghe Raw" }, has_take) {
                if raw_playing {
                    self.voice_test_player = None;
                    self.voice_test_status = "Đã dừng nghe Raw".into();
                } else {
                    self.voice_test_player = None;
                    self.play_voice_test(true);
                }
            }
            if ghost_button(
                ui,
                if clean_playing {
                    "Dừng bản sạch"
                } else {
                    "Nghe bản sạch"
                },
                has_take,
            ) {
                if clean_playing {
                    self.voice_test_player = None;
                    self.voice_test_status = "Đã dừng nghe bản khử ồn".into();
                } else {
                    self.voice_test_player = None;
                    self.play_voice_test(false);
                }
            }
        });
        ui.add_space(10.0);
        ui.label(reg_text(&self.voice_test_status, 11.5).color(FG_MUTE));
    }
}

// ---------------------------------------------------------------------------
// Bộ dựng hình dùng chung
// ---------------------------------------------------------------------------

/// Chữ nhấn mạnh — dùng cho tiêu đề mục và khoá trạng thái.
fn semi_text(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into()).size(size).family(semibold_family())
}

/// Chữ nội dung thường; mọi dòng phụ đều đi qua đây để giữ cùng nhịp.
fn reg_text(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into()).size(size)
}

fn window_button(ui: &mut egui::Ui, close: bool) -> bool {
    let hint = if close { "Thoát ứng dụng" } else { "Thu nhỏ xuống khay" };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(38.0, 32.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, hint));
    let hovered = response.hovered();
    let accent = if close { RED } else { ACCENT };
    if hovered || response.is_pointer_button_down_on() {
        let amount = if response.is_pointer_button_down_on() { 0.30 } else { 0.17 };
        ui.painter().rect_filled(rect, 7.0, mix(PANEL, accent, amount));
    }
    if response.has_focus() {
        ui.painter().rect_stroke(rect.shrink(1.0), 7.0, Stroke::new(1.0_f32, ACCENT));
    }
    let ink = if hovered && close { mix(RED, FG, 0.5) } else { FG };
    let stroke = Stroke::new(1.5_f32, ink);
    let center = rect.center();
    let line = |x1, y1, x2, y2| {
        ui.painter().line_segment(
            [center + egui::vec2(x1, y1), center + egui::vec2(x2, y2)],
            stroke,
        );
    };
    if close {
        line(-4.0, -4.0, 4.0, 4.0);
        line(-4.0, 4.0, 4.0, -4.0);
    } else {
        line(-5.0, 2.0, 5.0, 2.0);
    }
    response.on_hover_text(hint).clicked()
}

fn resize_window_edges(ctx: &egui::Context) {
    use egui::{CursorIcon, ResizeDirection};

    let Some(pointer) = ctx.input(|i| i.pointer.hover_pos()) else {
        return;
    };
    let bounds = ctx.screen_rect();
    if !bounds.contains(pointer) || ctx.is_using_pointer() {
        return;
    }
    let edge = 6.0;
    let horizontal = if pointer.x <= bounds.left() + edge {
        -1
    } else if pointer.x >= bounds.right() - edge {
        1
    } else {
        0
    };
    let vertical = if pointer.y <= bounds.top() + edge {
        -1
    } else if pointer.y >= bounds.bottom() - edge {
        1
    } else {
        0
    };
    let (direction, cursor) = match (horizontal, vertical) {
        (-1, -1) => (ResizeDirection::NorthWest, CursorIcon::ResizeNorthWest),
        (1, -1) => (ResizeDirection::NorthEast, CursorIcon::ResizeNorthEast),
        (-1, 1) => (ResizeDirection::SouthWest, CursorIcon::ResizeSouthWest),
        (1, 1) => (ResizeDirection::SouthEast, CursorIcon::ResizeSouthEast),
        (-1, 0) => (ResizeDirection::West, CursorIcon::ResizeWest),
        (1, 0) => (ResizeDirection::East, CursorIcon::ResizeEast),
        (0, -1) => (ResizeDirection::North, CursorIcon::ResizeNorth),
        (0, 1) => (ResizeDirection::South, CursorIcon::ResizeSouth),
        _ => return,
    };
    ctx.set_cursor_icon(cursor);
    if ctx.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary)) {
        ctx.send_viewport_cmd(egui::ViewportCommand::BeginResize(direction));
    }
}

/// Đường kẻ 1 px chạy hết chiều ngang — cấu trúc, không trang trí.
fn rule(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [rect.left_center(), rect.right_center()],
        Stroke::new(1.0_f32, HAIR),
    );
}

/// Trạng thái dạng chấm + chữ, không nền: màu là thông tin, không phải hộp.
fn status_line(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(egui::vec2(8.0, 8.0), egui::Sense::hover());
        ui.painter().circle_filled(dot.center(), 3.5, color);
        ui.label(reg_text(label, 11.5).color(color));
    });
}

/// Một tầng của đường tín hiệu: tên, giải thích, trạng thái.
fn stage_row(ui: &mut egui::Ui, name: &str, detail: &str, active: bool) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 44.0), egui::Sense::hover());
    let p = ui.painter();

    p.rect(
        rect,
        Rounding::same(8.0),
        PANEL,
        Stroke::new(1.0_f32, HAIR),
    );

    // Đoạn tín hiệu bên trái: đặc khi chạy, đứt khi tắt.
    let color = if active { GREEN } else { FG_MUTE };
    let x0 = rect.left() + 14.0;
    let x1 = x0 + 22.0;
    let y = rect.center().y;
    if active {
        p.line_segment(
            [egui::pos2(x0, y), egui::pos2(x1, y)],
            Stroke::new(2.0_f32, color),
        );
    } else {
        let mut x = x0;
        while x < x1 {
            let end = (x + 4.0).min(x1);
            p.line_segment(
                [egui::pos2(x, y), egui::pos2(end, y)],
                Stroke::new(1.5_f32, color),
            );
            x += 8.0;
        }
    }
    p.circle_filled(egui::pos2(x1 + 5.0, y), 2.5, color);

    p.text(
        egui::pos2(rect.left() + 52.0, rect.center().y - 8.0),
        egui::Align2::LEFT_CENTER,
        name,
        FontId::new(12.5, semibold_family()),
        if active { FG } else { FG_DIM },
    );
    p.text(
        egui::pos2(rect.left() + 52.0, rect.center().y + 9.0),
        egui::Align2::LEFT_CENTER,
        detail,
        FontId::proportional(11.0),
        FG_MUTE,
    );
    p.text(
        egui::pos2(rect.right() - 14.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        if active { "chạy" } else { "tắt" },
        FontId::new(11.0, semibold_family()),
        color,
    );
}

fn page_tab(ui: &mut egui::Ui, selected: bool, label: &str, width: f32, page: Page) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 42.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label));
    let color = if selected { ACCENT } else if response.hovered() { FG } else { FG_DIM };
    let fill = if selected { mix(PANEL, ACCENT_DEEP, 0.40) }
        else if response.hovered() { PANEL_HI } else { PANEL };
    let edge = if response.has_focus() { ACCENT } else if selected { ACCENT_DEEP } else { HAIR };
    let painter = ui.painter();
    painter.rect(rect, 9.0, fill, Stroke::new(1.0_f32, edge));
    let title = painter.layout_no_wrap(label.to_owned(), FontId::new(13.5, semibold_family()), color);
    let origin = rect.center() - egui::vec2(title.size().x * 0.5 + 5.0, 0.0);
    let stroke = Stroke::new(1.8_f32, color);
    if page == Page::Fan {
        crate::fan::rotor(painter, origin, 10.0, color);
    } else if page == Page::Audio {
        for (idx, height) in [3.0, 6.0, 9.0, 5.0, 2.5].into_iter().enumerate() {
            let x = idx as f32 * 3.5 - 7.0;
            painter.line_segment([origin + egui::vec2(x, -height), origin + egui::vec2(x, height)], stroke);
        }
    } else {
        let nodes = [origin + egui::vec2(-7.0, 4.0), origin + egui::vec2(0.0, -5.0), origin + egui::vec2(7.0, 4.0)];
        for pair in nodes.windows(2) {
            painter.line_segment([pair[0], pair[1]], stroke);
        }
        for node in nodes {
            painter.circle(node, 2.7, fill, stroke);
        }
    }
    painter.galley(origin + egui::vec2(17.0, -title.size().y * 0.5), title, color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Nút hành động bắt đầu/dừng: đặc, màu theo ý định.
fn action_button(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    let ink = if color == RED {
        Color32::from_rgb(0x22, 0x06, 0x08)
    } else {
        Color32::from_rgb(0x04, 0x14, 0x0e)
    };
    ui.add(
        egui::Button::new(semi_text(label, 12.0).color(ink))
            .fill(color)
            .stroke(Stroke::NONE)
            .rounding(Rounding::same(7.0))
            .min_size(egui::vec2(118.0, 35.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Nút chính trên nền tối: viền sáng, chữ màu accent.
fn primary_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
    let text = semi_text(label, 12.0).color(if enabled { ACCENT } else { FG_MUTE });
    ui.add_enabled(
        enabled,
        egui::Button::new(text)
            .fill(PANEL_HI)
            .stroke(Stroke::new(1.0_f32, if enabled { ACCENT_DEEP } else { HAIR }))
            .rounding(Rounding::same(7.0))
            .min_size(egui::vec2(0.0, 30.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Nút phụ: chỉ chữ, viền mờ.
fn ghost_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(reg_text(label, 12.0).color(if enabled { FG } else { FG_MUTE }))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, if enabled { HAIR_HI } else { HAIR }))
            .rounding(Rounding::same(7.0))
            .min_size(egui::vec2(0.0, 30.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Liên kết hành động trong dòng văn bản — gạch chân mảnh, không hộp.
fn text_button(ui: &mut egui::Ui, label: &str) -> bool {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(12.0),
        FG_DIM,
    );
    // +3: chừa chỗ cho nét cuối của chữ khỏi bị cắt khi nằm sát mép phải.
    let (rect, resp) = ui.allocate_exact_size(
        egui::vec2(galley.size().x + 3.0, 20.0),
        egui::Sense::click(),
    );
    let color = if resp.hovered() || resp.has_focus() { ACCENT } else { FG_DIM };
    ui.painter().galley(
        egui::pos2(rect.left(), rect.center().y - galley.size().y * 0.5),
        galley,
        color,
    );
    let y = rect.bottom() - 3.5;
    ui.painter().line_segment(
        [egui::pos2(rect.left(), y), egui::pos2(rect.right(), y)],
        Stroke::new(
            1.0_f32,
            if resp.hovered() || resp.has_focus() {
                ACCENT.gamma_multiply(0.7)
            } else {
                HAIR_HI
            },
        ),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp.clicked()
}

/// Nút thêm dòng mới: dấu + gọn trong khung nét đứt.
fn add_button(ui: &mut egui::Ui, label: &str) -> bool {
    ui.add(
        egui::Button::new(reg_text(label, 12.0).color(FG_DIM))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(7.0))
            .min_size(egui::vec2(0.0, 28.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Nút "Xoá" nhỏ, chỉ chữ, đổi đỏ khi rê chuột.
fn icon_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let resp = ui.add(
        egui::Button::new(reg_text(label, 11.5).color(FG_MUTE))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::NONE)
            .rounding(Rounding::same(6.0))
            .min_size(egui::vec2(38.0, 26.0)),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Ghi chú lỗi: vạch đỏ bên trái, không phải hộp đỏ.
fn error_note(ui: &mut egui::Ui, text: &str) {
    let resp = egui::Frame::none()
        .fill(mix(PANEL, RED, 0.06))
        .inner_margin(egui::Margin::symmetric(14.0, 10.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(reg_text(text, 12.0).color(mix(RED, FG, 0.55)));
        })
        .response;
    let rect = resp.rect;
    // Vạch đỏ nằm đúng chiều cao khối chữ, không phải cả vùng còn trống.
    ui.painter().rect_filled(
        egui::Rect::from_min_size(rect.left_top(), egui::vec2(2.0, rect.height())),
        1.0,
        RED,
    );
}

/// Trộn hai màu theo tỉ lệ t (0 = a, 1 = b).
fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// DBFS từ -60 đến 0 dB: vạch chia 6 dB, vùng đỏ chỉ khi sắp vỡ tiếng.
fn db_meter(ui: &mut egui::Ui, label: &str, db: f32) {
    const FLOOR: f32 = -60.0;
    ui.horizontal(|ui| {
        ui.add_sized(
            [30.0, 18.0],
            egui::Label::new(reg_text(label, 11.0).color(FG_DIM)),
        );
        let width = (ui.available_width() - 66.0).max(80.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 12.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect_filled(rect, Rounding::same(2.0), PANEL);

        let ratio = ((db - FLOOR) / -FLOOR).clamp(0.0, 1.0);
        if ratio > 0.0 {
            let fill = egui::Rect::from_min_size(
                rect.min,
                egui::vec2(rect.width() * ratio, rect.height()),
            );
            let color = if db > -6.0 {
                RED
            } else if db > -18.0 {
                AMBER
            } else {
                GREEN
            };
            p.rect_filled(fill, Rounding::same(2.0), color);
        }
        // Vạch chia mỗi 6 dB — đọc mức như mặt đồng hồ, không như thanh tiến trình.
        for i in 1..10 {
            let x = rect.left() + rect.width() * (i as f32 / 10.0);
            p.line_segment(
                [egui::pos2(x, rect.top()), egui::pos2(x, rect.top() + 3.0)],
                Stroke::new(1.0_f32, mix(PANEL, FG_MUTE, 0.35)),
            );
        }
        ui.add_sized(
            [58.0, 18.0],
            egui::Label::new(
                RichText::new(format!("{db:.0} dB"))
                    .size(11.0)
                    .monospace()
                    .color(FG_DIM),
            ),
        );
    });
}

/// Dấu hiệu nhận diện: ô "nhãn" xanh tín hiệu với chữ T/P đục lỗ, như mặt máy.
fn paint_mark(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_filled(rect, Rounding::same(6.0), GREEN);
    painter.rect_stroke(
        rect,
        Rounding::same(6.0),
        Stroke::new(1.0_f32, mix(GREEN, Color32::WHITE, 0.25)),
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "TP",
        FontId::new(12.0, semibold_family()),
        Color32::from_rgb(0x04, 0x14, 0x0e),
    );
}

/// Nền: một sắc phẳng, chỉ sáng nhẹ ở đỉnh để cửa sổ có chiều.
fn paint_background(ui: &egui::Ui) {
    let rect = ui.ctx().screen_rect();
    ui.painter().rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0_f32, HAIR_HI));
}

fn audio_combo(
    ui: &mut egui::Ui,
    label: &str,
    id: impl std::hash::Hash,
    value: &mut String,
    devices: &[String],
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.add_sized(
            [104.0, 28.0],
            egui::Label::new(reg_text(label, 11.5).color(FG_DIM)),
        );
        let shown = if value.is_empty() {
            "(không dùng)"
        } else {
            value.as_str()
        };
        let width = (ui.available_width() - 46.0).max(140.0);
        egui::ComboBox::from_id_salt(id)
            .width(width)
            .selected_text(RichText::new(shown).size(12.0).color(FG))
            .show_ui(ui, |ui| {
                if ui
                    .selectable_value(value, String::new(), "(không dùng)")
                    .changed()
                {
                    changed = true;
                }
                for device in devices {
                    if ui.selectable_value(value, device.clone(), device).changed() {
                        changed = true;
                    }
                }
            });
    });
    changed
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if std::env::var("TRUONGPHAT_FRAMELOG").is_ok() {
            self.frame_count += 1;
            if self.frame_count % 60 == 0 {
                crate::elevate::log(&format!(
                    "frame: {} trong {:.1}s (hidden={})",
                    self.frame_count,
                    self.t0.elapsed().as_secs_f32(),
                    self.hidden
                ));
            }
        }
        self.handle_shell(ctx);
        if self.exit_requested { return; }
        if !self.hidden {
            resize_window_edges(ctx);
        }
        self.watch_engine();
        self.pump_jobs();
        // Tự bật engine ngay khi mở app (không cần bấm BẬT).
        //
        // QUAN TRỌNG: phải CHỜ việc kiểm tra/tải cập nhật xong mới bật engine.
        // Nếu bật engine trước, `maybe_apply_update` sẽ đợi engine TẮT (mà app
        // vừa mở thì không ai tắt) -> bản mới không bao giờ được áp dụng.
        if self.auto_on_pending
            && self.update_ready.is_none()
            && self.upd_rx.is_none()
            && self.dl_rx.is_none()
            && !self.busy
            && self.session.is_none()
        {
            self.auto_on_pending = false;
            self.say("Tự bật engine…", MsgKind::Warn);
            self.start();
        }
        self.maybe_apply_update();
        if self.last_upd_check.elapsed() > Duration::from_secs(6 * 3600) {
            self.check_updates();
        }
        self.maybe_open_promo();
        self.maybe_start_steam();

        if self.hidden {
            // Nằm trong khay: vẫn đánh thức rất chậm để đọc lệnh khay, nhưng
            // cửa sổ đã bị ẩn bằng Win32 nên gần như không tốn CPU.
            ctx.request_repaint_after(Duration::from_millis(1200));
        } else if self.is_on()
            || self.busy
            || self.dl_rx.is_some()
            || self.upd_rx.is_some()
            || self.mic_start_rx.is_some()
            || self.speaker_start_rx.is_some()
            || self.mic_router.is_some()
            || self.speaker_splitter.is_some()
            || self.voice_test_job.is_some()
            || self.voice_test_player.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(400));
        } else {
            // Khi rảnh vẫn đánh thức CHẬM (0,7 s) để đọc lệnh từ icon khay.
            ctx.request_repaint_after(Duration::from_millis(700));
        }

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(PAD, 16.0)),
            )
            .show(ctx, |ui| {
                paint_background(ui);
                let panel_top = ui.cursor().top();
                self.draw_header(ui);
                ui.add_space(2.0);
                let body_top = ui.cursor().top();
                let scroll_id = match self.page { Page::Audio => "page-audio", Page::Fan => "page-fan", Page::Steam => "page-dpi" };
                let mut scroller = egui::ScrollArea::vertical()
                    .id_salt(scroll_id)
                    .auto_shrink([false, false])
                    .scroll_bar_visibility(
                        egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                    );
                // Hook kiểm thử: TRUONGPHAT_SCROLL=<px> ghim vị trí cuộn.
                if let Some(off) = self.debug_scroll {
                    scroller = scroller.vertical_scroll_offset(off);
                }
                let scroll_out = scroller.show(ui, |ui| {
                        // Content column: keep lines short on wide windows.
                        let width = ui.available_width().min(720.0);
                        let slack = ((ui.available_width() - width) * 0.5).max(0.0);
                        let mut body_h = 0.0_f32;
                        ui.horizontal(|ui| {
                            ui.add_space(slack);
                            ui.vertical(|ui| {
                                ui.set_width(width);
                                let top = ui.min_rect().top();
                                if self.page == Page::Fan {
                                    self.fan.get_or_insert_with(crate::fan::FanDeck::start).show(ui);
                                } else if self.page == Page::Audio {
                                    self.draw_audio_page(ui);
                                } else {
                                    self.draw_dpi_page(ui);
                                }
                                crate::diagnostics::ui(ui);
                                // content_size của ScrollArea bị kẹp theo khung
                                // nhìn; đo thẳng khối nội dung mới đúng.
                                body_h = ui.min_rect().bottom() - top;
                            });
                        });
                        body_h
                    });

                // Cửa sổ tự cao theo nội dung: trang nào ngắn hơn thì không để
                // lại khoảng trống, trang dài hơn thì nới ra cho khỏi phải cuộn.
                // Chỉ tự đổi khi đổi trang, hoặc khi nội dung không còn vừa —
                // không bao giờ tự thu nhỏ, để cửa sổ không giật khi dòng trạng
                // thái xuất hiện rồi biến mất.
                let body = scroll_out.inner;
                // +34: lề trên/dưới của khung, khoảng đệm cuối trang và phần
                // thanh cuộn chiếm chỗ khi nội dung vừa khít.
                let needed = (body_top - panel_top) + body + 34.0;
                let (win_size, screen_h) = ctx.input(|i| {
                    let vp = i.viewport();
                    let size = vp.inner_rect.map(|r| r.size()).unwrap_or_else(|| {
                        egui::vec2(i.screen_rect().width(), i.screen_rect().height())
                    });
                    // screen_rect() là diện tích cửa sổ, không phải màn hình —
                    // phải lấy monitor_size, nếu không giới hạn tự bóp nhỏ dần.
                    let screen = vp
                        .monitor_size
                        .map(|m| m.y)
                        .unwrap_or_else(|| i.screen_rect().height());
                    (size, screen)
                });
                let max_h = (screen_h.max(600.0) - 48.0).min(1100.0);
                let target = needed.clamp(520.0, max_h);
                let want = self.fit_pending || target > win_size.y + 4.0;
                if want && (target - win_size.y).abs() > 6.0 {
                    self.fit_pending = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                        win_size.x, target,
                    )));
                } else if self.fit_pending {
                    self.fit_pending = false;
                }
            });

        // Hộp thoại chi tiết: cùng mặt máy, chỉ khác lớp.
        if self.show_details {
            self.draw_details(ctx);
        }
    }
}

impl App {
    /// Báo cáo kiểm tra Steam: một lớp nổi, cùng nhịp với trang chính.
    fn draw_details(&mut self, ctx: &egui::Context) {
        // Chụp lại dữ liệu cần hiển thị để không giữ mượn `self` qua closure.
        let snapshot = self.report.as_ref().map(|report| {
            let fails: Vec<(String, State, String)> = report
                .hard_fail()
                .into_iter()
                .map(|r| (r.domain.to_string(), r.state, r.detail.clone()))
                .collect();
            let groups: Vec<(&'static str, usize, usize)> = [
                Group::Core,
                Group::Community,
                Group::Cdn,
                Group::Optional,
            ]
            .into_iter()
            .filter_map(|group| {
                let rows: Vec<_> = report.rows.iter().filter(|r| r.group == group).collect();
                if rows.is_empty() {
                    return None;
                }
                let bad = rows.iter().filter(|r| r.state != State::Ok).count();
                Some((group_label(group), rows.len() - bad, rows.len()))
            })
            .collect();
            (
                report.rows.len(),
                report.elapsed.as_secs_f32(),
                report.core_ok,
                report.core_total,
                fails,
                groups,
            )
        });
        let Some((total, seconds, core_ok, core_total, fails, groups)) = snapshot else {
            self.show_details = false;
            return;
        };

        let mut close = false;
        egui::Window::new("details")
            .title_bar(false)
            .collapsible(false)
            .resizable(true)
            .default_size([560.0, 520.0])
            .min_width(420.0)
            .max_height(700.0)
            .anchor(egui::Align2::CENTER_TOP, [0.0, 64.0])
            .frame(
                egui::Frame::none()
                    .fill(PANEL)
                    .stroke(Stroke::new(1.0_f32, HAIR_HI))
                    .rounding(Rounding::same(12.0))
                    .inner_margin(egui::Margin::symmetric(20.0, 18.0))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 14.0),
                        blur: 36.0,
                        spread: 0.0,
                        color: Color32::from_black_alpha(170),
                    }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(semi_text("Kiểm tra kết nối Steam", 14.5).color(FG));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if text_button(ui, "Đóng") {
                            close = true;
                        }
                    });
                });
                ui.add_space(12.0);
                rule(ui);
                ui.add_space(14.0);

                // Dòng đầu: kết luận, kèm thời gian đo.
                let (verdict, color) = if fails.is_empty() {
                    ("Tất cả tên miền lõi đều vào được", GREEN)
                } else {
                    ("Có tên miền không vào được", AMBER)
                };
                ui.horizontal(|ui| {
                    status_line(ui, verdict, color);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            reg_text(
                                format!(
                                    "{total} tên miền · {seconds:.1} giây · lõi {core_ok}/{core_total}"
                                ),
                                11.0,
                            )
                            .color(FG_MUTE),
                        );
                    });
                });

                if !fails.is_empty() {
                    ui.add_space(14.0);
                    egui::ScrollArea::vertical()
                        .max_height(260.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (domain, state, detail) in &fails {
                                ui.add_space(2.0);
                                ui.label(
                                    reg_text(domain.clone(), 12.0)
                                        .family(semibold_family())
                                        .color(FG),
                                );
                                ui.label(
                                    reg_text(
                                        format!("{} — {}", state_label(*state), detail),
                                        11.0,
                                    )
                                    .color(FG_DIM),
                                );
                                ui.add_space(7.0);
                            }
                        });

                    if fails.iter().any(|(_, state, _)| *state == State::DnsPoisoned) {
                        ui.add_space(12.0);
                        error_note(
                            ui,
                            "Nhà mạng trả 127.0.0.1 cho các tên miền này. \
                             Bấm TẮT rồi BẬT lại để đổi tuyến.",
                        );
                    }
                }

                ui.add_space(16.0);
                rule(ui);
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    for (label, ok, count) in &groups {
                        let good = ok == count;
                        ui.vertical(|ui| {
                            ui.label(reg_text(*label, 10.5).color(FG_MUTE));
                            ui.label(
                                reg_text(format!("{ok}/{count}"), 13.0)
                                    .family(semibold_family())
                                    .color(if good { FG } else { AMBER }),
                            );
                        });
                        ui.add_space(26.0);
                    }
                });
                ui.add_space(4.0);
            });

        if close {
            self.show_details = false;
        }
    }
}

/// Nhãn tiếng Việt cho trạng thái một tên miền.
fn state_label(state: State) -> &'static str {
    match state {
        State::Ok => "vào được",
        State::DnsPoisoned => "DNS bị đổi hướng",
        State::NoDns => "không phân giải được",
        State::NoDnsApex => "apex không có A record",
        State::TlsFail => "TCP/TLS bị chặn",
    }
}

/// Nhãn ngắn cho từng nhóm tên miền.
fn group_label(group: Group) -> &'static str {
    match group {
        Group::Core => "Lõi",
        Group::Community => "Cộng đồng",
        Group::Cdn => "CDN",
        Group::Optional => "Phụ",
    }
}

/// Cau hinh egui: theme toi, font Be Vietnam Pro nhung san trong EXE.
pub fn setup(ctx: &egui::Context) {
    load_fonts(ctx);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.window_rounding = Rounding::same(10.0);
    visuals.menu_rounding = Rounding::same(8.0);
    visuals.extreme_bg_color = Color32::from_rgb(0x07, 0x0b, 0x0c);
    visuals.faint_bg_color = PANEL_HI;
    visuals.override_text_color = Some(FG);
    visuals.hyperlink_color = ACCENT;
    visuals.selection.bg_fill = ACCENT_DEEP.gamma_multiply(0.55);
    visuals.selection.stroke = Stroke::new(1.5_f32, ACCENT);

    // Không viền sáng bao quanh widget: cấu trúc của app là đường kẻ 1 px.
    for (state, fill, stroke, fg) in [
        (
            &mut visuals.widgets.noninteractive,
            PANEL,
            HAIR,
            FG,
        ),
        (
            &mut visuals.widgets.inactive,
            PANEL_HI,
            HAIR,
            FG,
        ),
        (
            &mut visuals.widgets.hovered,
            mix(PANEL_HI, HAIR_HI, 0.5),
            HAIR_HI,
            FG,
        ),
    ] {
        state.bg_fill = fill;
        state.weak_bg_fill = fill;
        state.bg_stroke = Stroke::new(1.0_f32, stroke);
        state.fg_stroke = Stroke::new(1.0_f32, fg);
        state.rounding = Rounding::same(7.0);
        state.expansion = 0.0;
    }
    visuals.widgets.active.bg_fill = ACCENT_DEEP.gamma_multiply(0.5);
    visuals.widgets.active.weak_bg_fill = ACCENT_DEEP.gamma_multiply(0.5);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.rounding = Rounding::same(7.0);
    visuals.widgets.active.expansion = 0.0;
    visuals.widgets.open.bg_fill = PANEL_HI;
    visuals.widgets.open.weak_bg_fill = PANEL_HI;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, HAIR_HI);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, FG);
    visuals.widgets.open.rounding = Rounding::same(7.0);

    // Tay nắm thanh cuộn lấy màu từ widgets.*.bg_fill (khi foreground_color
    // tắt) — mặc định là trắng sáng, đặt cạnh nền mực sẽ thành một vệt chói.
    visuals.widgets.inactive.bg_fill = HAIR_HI;
    visuals.widgets.hovered.bg_fill = FG_MUTE;
    visuals.widgets.inactive.weak_bg_fill = PANEL_HI;
    visuals.widgets.hovered.weak_bg_fill = HAIR_HI;
    // Rãnh thanh cuộn đè lên nền trang, để cùng màu nền cho liền mạch.
    visuals.extreme_bg_color = BG;

    visuals.popup_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 8.0),
        blur: 24.0,
        spread: 0.0,
        color: Color32::from_black_alpha(150),
    };
    visuals.window_shadow = visuals.popup_shadow;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.button_padding = egui::vec2(13.0, 6.0);
    style.spacing.interact_size.y = 26.0;
    style.spacing.combo_width = 300.0;
    style.spacing.scroll.bar_width = 6.0;
    // Cửa sổ tự cao theo nội dung nên phần lớn lúc không cần cuộn; thanh cuộn
    // để dạng nổi, chỉ hiện khi nội dung thật sự dài hơn khung.
    style.spacing.scroll.floating = true;
    // solid() bật foreground_color, khiến tay nắm lấy fg_stroke (gần trắng).
    // Tắt để nó dùng bg_fill — sắc đường kẻ, đủ thấy mà không chói.
    style.spacing.scroll.foreground_color = false;
    style
        .text_styles
        .insert(egui::TextStyle::Heading, FontId::new(19.0, semibold_family()));
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(12.5));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(12.5));
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(11.0));
    ctx.set_style(style);
}

/// Họ chữ đậm vừa, dùng cho tiêu đề và nhãn.
fn semibold_family() -> egui::FontFamily {
    egui::FontFamily::Name("semibold".into())
}

/// Nhung font vao EXE de khong phu thuoc may nguoi dung.
///
/// Be Vietnam Pro duoc thiet ke rieng cho tieng Viet: du dau, dau mu cao
/// (ế, ộ, ữ) khong bi chen len dong tren, va chu so cung chieu cao.
fn load_fonts(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};

    let mut fonts = FontDefinitions::default();

    fonts.font_data.insert(
        "vn".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/BeVietnamPro-Regular.ttf")),
    );
    fonts.font_data.insert(
        "vn-semibold".to_owned(),
        FontData::from_static(include_bytes!("../assets/fonts/BeVietnamPro-SemiBold.ttf")),
    );

    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    proportional.insert(0, "vn".to_owned());

    let monospace = fonts.families.entry(FontFamily::Monospace).or_default();
    monospace.push("vn".to_owned());

    fonts.families.insert(
        semibold_family(),
        vec!["vn-semibold".to_owned(), "vn".to_owned()],
    );

    ctx.set_fonts(fonts);
}

/// Icon cua so: nhan "TP" tren o xanh tin hieu, giong nhan trong app.
pub fn window_icon() -> egui::IconData {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    let (br, bg_, bb) = (GREEN.r(), GREEN.g(), GREEN.b());
    for y in 0..size {
        for x in 0..size {
            let i = (y * size + x) * 4;
            // bo goc 12 px
            let dx = if x < 12 {
                12 - x
            } else if x > size - 13 {
                x - (size - 13)
            } else {
                0
            };
            let dy = if y < 12 {
                12 - y
            } else if y > size - 13 {
                y - (size - 13)
            } else {
                0
            };
            if dx * dx + dy * dy > 144 {
                rgba[i + 3] = 0;
                continue;
            }
            rgba[i] = br;
            rgba[i + 1] = bg_;
            rgba[i + 2] = bb;
            rgba[i + 3] = 255;
        }
    }
    // chu TP bang cac khoi chu nhat, mau muc
    let ink = [4u8, 20, 14, 255];
    let put = |rgba: &mut Vec<u8>, x: usize, y: usize| {
        if x < size && y < size {
            let i = (y * size + x) * 4;
            rgba[i..i + 4].copy_from_slice(&ink);
        }
    };
    // chu T: ngang tren + doc giua
    for x in 12..28 {
        for y in 21..26 {
            put(&mut rgba, x, y);
        }
    }
    for x in 18..22 {
        for y in 21..45 {
            put(&mut rgba, x, y);
        }
    }
    // chu P: doc trai + bung tren
    for x in 32..36 {
        for y in 21..45 {
            put(&mut rgba, x, y);
        }
    }
    for x in 32..45 {
        for y in 21..26 {
            put(&mut rgba, x, y);
        }
    }
    for x in 32..45 {
        for y in 33..38 {
            put(&mut rgba, x, y);
        }
    }
    for x in 41..45 {
        for y in 21..38 {
            put(&mut rgba, x, y);
        }
    }

    egui::IconData {
        rgba,
        width: size as u32,
        height: size as u32,
    }
}

/// Tim chrome.exe: registry App Paths, roi cac duong dan quen thuoc.
fn find_chrome() -> Option<String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};

    for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
        let root = winreg::RegKey::predef(hive);
        if let Ok(k) =
            root.open_subkey(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe")
        {
            if let Ok(p) = k.get_value::<String, _>("") {
                let p = p.trim_matches('"').to_string();
                if std::path::Path::new(&p).exists() {
                    return Some(p);
                }
            }
        }
    }

    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    let mut candidates = vec![
        r"C:\Program Files\Google\Chrome\Application\chrome.exe".to_string(),
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe".to_string(),
    ];
    if !local.is_empty() {
        candidates.push(format!(r"{local}\Google\Chrome\Application\chrome.exe"));
        candidates.push(format!(r"{local}\Chromium\Application\chrome.exe"));
    }
    candidates
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
}
