//! Giao dien egui — giu phong cach toi cua ban Python.

use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Color32, FontId, RichText, Rounding, Stroke};

use crate::audio::{
    self, AudioMeters, AudioSettings, MicChannelMode, MicDspParams, MicInputProbe, MicPreset,
    MicRouter, NoiseGate, VoiceLeveler, VoiceTone,
};
use crate::audio_speaker::Splitter as SpeakerSplitter;
use crate::domains::{self, Group, Report, State};
use crate::session::Session;
use crate::tray::{Tray, TrayEvent};
use crate::updater;
use crate::diagnostics::{report, report_detail, Code};
use crate::voice_test::{CaptureJob, ReprocessJob, TestPlayer, VoiceTake, WAVEFORM_BINS};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

// Bảng màu kỹ thuật Graphite: nền trung tính phẳng (|R - B| <= 6),
// một sắc nhấn xám-xanh thép cho thao tác chính / tab chọn, và đèn LED trạng thái tiết chế.
pub(crate) const DECK: Color32 = Color32::from_rgb(0x12, 0x13, 0x15);
pub(crate) const WELL: Color32 = Color32::from_rgb(0x14, 0x15, 0x17);
pub(crate) const BG: Color32 = Color32::from_rgb(0x18, 0x19, 0x1b);
pub(crate) const PANEL: Color32 = Color32::from_rgb(0x1f, 0x20, 0x23);
pub(crate) const PANEL_HI: Color32 = Color32::from_rgb(0x27, 0x28, 0x2b);
pub(crate) const CONTROL_HOVER: Color32 = Color32::from_rgb(0x32, 0x34, 0x37);
pub(crate) const HAIR: Color32 = Color32::from_rgb(0x2e, 0x30, 0x33);
pub(crate) const HAIR_HI: Color32 = Color32::from_rgb(0x45, 0x47, 0x4a);
pub(crate) const FG: Color32 = Color32::from_rgb(0xea, 0xec, 0xef);
pub(crate) const FG_DIM: Color32 = Color32::from_rgb(0xa7, 0xa9, 0xac);
pub(crate) const FG_MUTE: Color32 = Color32::from_rgb(0x76, 0x78, 0x7b);
pub(crate) const ACCENT: Color32 = Color32::from_rgb(0x58, 0x9d, 0xf6);
pub(crate) const ACCENT_FILL: Color32 = Color32::from_rgb(0x2b, 0x6c, 0xb0);
pub(crate) const GREEN: Color32 = Color32::from_rgb(0x3b, 0xa5, 0x5d);
pub(crate) const RED: Color32 = Color32::from_rgb(0xd8, 0x45, 0x45);
pub(crate) const AMBER: Color32 = Color32::from_rgb(0xd4, 0x94, 0x2a);
pub(crate) const RADIUS_CTRL: f32 = 3.0;
pub(crate) const RADIUS_MODAL: f32 = 4.0;

// Kích thước cố định — giữ nhịp dọc của cả bảng điều khiển.
const PAD: f32 = 16.0;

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
    steam_bootstrapped: bool,
    /// Thoi diem se mo Steam (sau khi BAT 3 giay).
    pending_steam_at: Option<Instant>,
    /// Watchdog: engine con song khong, va da cuu may lan.
    engine_restarts: u32,
    last_restart_at: Option<Instant>,
    /// Kiểm tra cập nhật lúc mở app; chỉ tải & cài khi người dùng bấm nút cạnh version.
    upd_rx: Option<Receiver<Result<Option<updater::Release>, String>>>,
    dl_rx: Option<Receiver<Result<(String, std::path::PathBuf), String>>>,
    dl_progress: Arc<updater::DownloadProgress>,
    dl_tag: String,
    manual_upd_check: bool,
    upd_badge_until: Option<(Instant, String, Color32)>,
    available_update: Option<updater::Release>,
    upd_retry_at: Option<Instant>,
    update_ready: Option<(String, std::path::PathBuf)>,
    last_upd_check: Instant,
    start_minimized_pending: bool,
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
    mic_input_probe: Option<MicInputProbe>,
    mic_bypass: bool,
    mic_monitor_wanted: bool,
    mic_monitor_only: bool,
    audio_status: String,
    audio_error: String,
    /// Thông báo âm thanh thuộc mục nào — hiện ngay dưới mục đó, không ở cuối trang.
    audio_scope: AudioScope,
    last_audio_refresh: Instant,
    voice_test_job: Option<CaptureJob>,
    voice_test_take: Option<VoiceTake>,
    voice_test_player: Option<TestPlayer>,
    voice_reprocess_job: Option<ReprocessJob>,
    voice_test_raw: bool,
    voice_test_status: String,
    peak_mic_in: PeakHold,
    peak_mic_out: PeakHold,
    peak_speaker: PeakHold,
    screenshot_out: Option<std::path::PathBuf>,
    screenshot_requested: bool,
}

impl App {
    pub fn new(_cc: &eframe::CreationContext<'_>, tray: Tray) -> Self {
        let (audio_inputs, audio_outputs, default_mic, default_speaker) = audio::devices();
        let mut audio_settings = AudioSettings::load();
        rebind_audio_settings(
            &mut audio_settings,
            &audio_inputs,
            &audio_outputs,
            &default_mic,
            &default_speaker,
        );
        audio_settings.save();
        let mut app = Self {
            session: None,
            busy: false,
            msg: if crate::elevate::is_admin() {
                "Sẵn sàng.".into()
            } else {
                "Chưa có quyền Administrator. Bấm Bật gỡ chặn để cấp quyền.".into()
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
            steam_bootstrapped: false,
            pending_steam_at: None,
            engine_restarts: 0,
            last_restart_at: None,
            upd_rx: None,
            dl_rx: None,
            dl_progress: Arc::new(updater::DownloadProgress::default()),
            dl_tag: String::new(),
            manual_upd_check: false,
            upd_badge_until: None,
            available_update: None,
            upd_retry_at: None,
            update_ready: None,
            last_upd_check: Instant::now(),
            start_minimized_pending: std::env::var("TRUONGPHAT_MINIMIZED").is_ok(),
            auto_on_pending: std::env::var("TRUONGPHAT_AUTOON").ok().as_deref() != Some("0"),
            tray,
            hidden: false,
            exit_requested: false,
            dns_restarts: 0,
            pending_start: false,
            frame_count: 0,
            page: match std::env::var("TRUONGPHAT_PAGE").as_deref() {
                Ok("audio") => Page::Audio,
                Ok("fan") => Page::Fan,
                _ => Page::Steam,
            },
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
            mic_input_probe: None,
            mic_bypass: false,
            mic_monitor_wanted: false,
            mic_monitor_only: false,
            audio_status: String::new(),
            audio_error: String::new(),
            audio_scope: AudioScope::Speaker,
            last_audio_refresh: Instant::now(),
            voice_test_job: None,
            voice_test_take: None,
            voice_test_player: None,
            voice_reprocess_job: None,
            voice_test_raw: true,
            voice_test_status: "Chưa có bản thu thử".into(),
            peak_mic_in: PeakHold::default(),
            peak_mic_out: PeakHold::default(),
            peak_speaker: PeakHold::default(),
            screenshot_out: std::env::var_os("TRUONGPHAT_SCREENSHOT").map(std::path::PathBuf::from),
            screenshot_requested: false,
        };
        if std::env::var("TRUONGPHAT_PROMO").ok().as_deref() == Some("0")
            || app.screenshot_out.is_some()
        {
            app.promo_done = true;
        }
        if app.screenshot_out.is_some() {
            app.auto_on_pending = false;
        } else {
            app.check_updates(false);
            if app.audio_settings.auto_start_speaker
                && !app.audio_settings.speaker_source.is_empty()
                && app
                    .audio_settings
                    .speaker_outputs
                    .iter()
                    .any(|d| !d.is_empty())
            {
                app.start_speaker_audio();
            }
            if app.audio_settings.auto_start_mic
                && !app.audio_settings.microphone.is_empty()
                && app
                    .audio_settings
                    .mic_outputs
                    .iter()
                    .any(|d| !d.is_empty())
            {
                app.start_mic_audio();
            }
        }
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
        if is_fullscreen_app_active() {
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
        if self.pending_steam_at.is_some_and(|at| Instant::now() >= at) {
            self.pending_steam_at = None;
            self.restart_steam();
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
                crate::tray::remove();
                std::process::exit(0);
            }
            crate::elevate::log("nut BAT: xin quyen THAT BAI");
            crate::elevate::message_box(
                "Không xin được quyền Administrator.\n\n\
                 Hãy chuột phải file EXE -> Run as administrator.",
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
                    self.check_updates(true);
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
        if !self.hidden && ctx.input(|i| i.viewport().minimized == Some(true)) {
            self.hidden = crate::tray::minimize_to_tray();
            return;
        }

        let mic_on = self.mic_router.is_some() && !self.mic_monitor_only;
        let tip = match (self.busy, self.is_on(), mic_on) {
            (true, _, _) => "TRUONGPHATDPI | đang xử lý",
            (false, true, true) => "TRUONGPHATDPI | ĐANG BẬT | Mic AI BẬT",
            (false, true, false) => "TRUONGPHATDPI | ĐANG BẬT (Steam vào được)",
            (false, false, true) => "TRUONGPHATDPI | DPI tắt | Mic AI BẬT",
            (false, false, false) => "TRUONGPHATDPI | đang tắt",
        };
        if self.screenshot_out.is_none() {
            crate::tray::set_tip(tip);
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.exit_requested = true;
        self.stop_mic_probe();
        if let Some(job) = self.voice_reprocess_job.take() {
            job.cancel();
        }
        self.mic_router.take();
        self.speaker_splitter.take();
        self.voice_test_player.take();
        self.voice_test_job.take();
        self.fan.take();
        if let Some(s) = self.session.take() {
            s.stop();
        }
        crate::tray::remove();
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Tự cập nhật: kiểm tra GitHub Releases (mặc định BẬT).
    /// Tắt nền tự động bằng TRUONGPHAT_NO_AUTOUPDATE=1 (bấm thủ công vẫn chạy).
    fn check_updates(&mut self, manual: bool) {
        if !manual && std::env::var("TRUONGPHAT_NO_AUTOUPDATE").ok().as_deref() == Some("1") {
            return;
        }
        if self.upd_rx.is_some() || self.dl_rx.is_some() {
            return;
        }
        if self.update_ready.is_some() {
            if manual {
                self.apply_update_now();
            }
            return;
        }
        self.manual_upd_check = manual;
        self.upd_badge_until = None;
        self.last_upd_check = Instant::now();
        let (tx, rx) = channel();
        self.upd_rx = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(updater::check(Duration::from_secs(12)));
        });
    }

    fn start_download(&mut self, rel: updater::Release) {
        use std::sync::atomic::Ordering;
        self.dl_progress.downloaded.store(0, Ordering::Relaxed);
        self.dl_progress.total.store(rel.asset_size, Ordering::Relaxed);
        self.dl_tag = rel.tag.clone();
        let prog = Arc::clone(&self.dl_progress);
        let (tx, rx) = channel();
        self.dl_rx = Some(rx);
        std::thread::spawn(move || {
            let tag = rel.tag.clone();
            let res = updater::download_with_progress(&rel, &prog);
            let _ = tx.send(res.map(|p| (tag, p)));
        });
    }

    fn apply_update_inner(&mut self, tag: String, path: std::path::PathBuf) {
        self.stop_mic_probe();
        if let Some(job) = self.voice_reprocess_job.take() {
            job.cancel();
        }
        self.mic_router.take();
        self.speaker_splitter.take();
        self.voice_test_player.take();
        self.voice_test_job.take();
        self.fan.take();
        if let Some(s) = self.session.take() {
            crate::elevate::log("updater: tam dung engine de cap nhat");
            self.say("Tạm dừng engine để cập nhật…", MsgKind::Warn);
            s.stop();
        }
        crate::tray::remove();
        crate::elevate::log(&format!("updater: ap dung {tag} -> {}", path.display()));
        self.say(format!("Đang cập nhật lên {tag}…"), MsgKind::Ok);
        if let Err(e) = updater::install_and_restart_ext(&path, self.hidden) {
            report(Code::UpdateApply);
            self.update_ready = None;
            self.say(format!("Cập nhật lỗi: {e}"), MsgKind::Err);
        }
    }

    fn apply_update_now(&mut self) {
        if let Some((tag, path)) = self.update_ready.clone() {
            self.apply_update_inner(tag, path);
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
                self.say("DoH dừng, đang mở lại…", MsgKind::Warn);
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
                        "Engine bị lỗi, đã tự khởi động lại (lần {}).",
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
        // --- kiểm tra & cập nhật thủ công ---
        if let Some(rx) = &self.upd_rx {
            if let Ok(res) = rx.try_recv() {
                self.upd_rx = None;
                match res {
                    Ok(Some(rel)) => {
                        let tag = rel.tag.clone();
                        let was_manual = self.manual_upd_check;
                        self.manual_upd_check = false;
                        self.upd_retry_at = None;
                        self.available_update = Some(rel);
                        crate::elevate::log(&format!("updater: co ban moi {tag} (cho bam nut)"));
                        if was_manual {
                            self.say(
                                format!("Có bản mới {tag}. Bấm nút Cập nhật cạnh phiên bản để nâng cấp."),
                                MsgKind::Ok,
                            );
                        }
                    }
                    Ok(None) => {
                        self.available_update = None;
                        self.upd_retry_at = None;
                        crate::elevate::log(&format!(
                            "updater: da la ban moi nhat ({})",
                            env!("CARGO_PKG_VERSION")
                        ));
                        if self.manual_upd_check {
                            self.manual_upd_check = false;
                            let v = env!("CARGO_PKG_VERSION");
                            self.say(format!("Đang dùng bản mới nhất (v{v})."), MsgKind::Ok);
                            self.upd_badge_until = Some((
                                Instant::now() + Duration::from_secs(5),
                                "Bản mới nhất".into(),
                                GREEN,
                            ));
                        }
                    }
                    Err(e) => {
                        crate::elevate::log(&format!("updater: check loi: {e}"));
                        if self.manual_upd_check {
                            self.manual_upd_check = false;
                            report(Code::UpdateCheck);
                            self.say(format!("Kiểm tra cập nhật lỗi: {e}"), MsgKind::Warn);
                            self.upd_badge_until = Some((
                                Instant::now() + Duration::from_secs(8),
                                "Lỗi kiểm tra (Thử lại)".into(),
                                AMBER,
                            ));
                        } else if self.upd_retry_at.is_none() {
                            // Máy mới khởi động chưa kịp có mạng: thử check lại sau 45s, không spam lỗi.
                            self.upd_retry_at = Some(Instant::now() + Duration::from_secs(45));
                        }
                    }
                }
            }
        }
        if let Some(rx) = &self.dl_rx {
            if let Ok(res) = rx.try_recv() {
                self.dl_rx = None;
                self.dl_tag.clear();
                match res {
                    Ok((tag, path)) => {
                        crate::elevate::log(&format!(
                            "updater: da tai {tag} -> {}, ap dung ngay",
                            path.display()
                        ));
                        self.update_ready = Some((tag, path));
                        self.apply_update_now();
                    }
                    Err(e) => {
                        report(Code::UpdateDownload);
                        self.say(format!("Tải bản mới lỗi: {e}"), MsgKind::Warn);
                        self.upd_badge_until = Some((
                            Instant::now() + Duration::from_secs(10),
                            "Tải lỗi (Thử lại)".into(),
                            RED,
                        ));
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
                        if !self.steam_bootstrapped {
                            self.steam_bootstrapped = true;
                            self.pending_steam_at = Some(Instant::now() + Duration::from_secs(3));
                            if fixed > 0 {
                                self.say(
                                    format!(
                                        "Đã gỡ chặn (sửa {fixed} service driver). Đang chuẩn bị Steam…"
                                    ),
                                    MsgKind::Ok,
                                );
                            } else {
                                self.say("Đã gỡ chặn. Đang chuẩn bị Steam…", MsgKind::Ok);
                            }
                        } else {
                            self.say("Đã gỡ chặn Steam, sẵn sàng.", MsgKind::Ok);
                        }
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
                    Ok(m) => self.say(format!("Đã gỡ chặn: {m}. Bấm Tắt gỡ chặn để dừng."), MsgKind::Ok),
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

    /// Trạng thái ngắn gọn dùng ở titlebar.
    fn state_word(&self) -> (&'static str, Color32) {
        if self.busy {
            ("ĐANG XỬ LÝ", AMBER)
        } else if self.is_on() {
            ("ĐANG BẬT", GREEN)
        } else {
            ("ĐANG TẮT", FG_MUTE)
        }
    }

    fn draw_update_pill(&mut self, ui: &mut egui::Ui) {
        use std::sync::atomic::Ordering;

        let now = Instant::now();
        if self.upd_badge_until.as_ref().is_some_and(|(until, _, _)| now >= *until) {
            self.upd_badge_until = None;
        }

        // Luôn hiển thị phiên bản hiện tại cạnh nút thu nhỏ; bấm để kiểm tra thủ công.
        let ver_label = format!("v{}", env!("CARGO_PKG_VERSION"));
        let ver_busy = self.upd_rx.is_some() || self.dl_rx.is_some();
        let ver_resp = ui.add(
            egui::Button::new(reg_text(ver_label, 11.0).color(FG_DIM))
                .fill(PANEL)
                .stroke(Stroke::new(1.0_f32, HAIR))
                .rounding(Rounding::same(RADIUS_CTRL))
                .min_size(egui::vec2(48.0, 22.0)),
        );
        let ver_resp = ver_resp.on_hover_text(if ver_busy {
            "Đang kiểm tra hoặc tải cập nhật…"
        } else {
            "Phiên bản hiện tại. Bấm để kiểm tra bản mới"
        });
        if !ver_busy && ver_resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if !ver_busy && ver_resp.clicked() {
            self.say("Đang kiểm tra bản mới…", MsgKind::Dim);
            self.check_updates(true);
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        enum PillAction {
            None,
            ApplyReady,
            StartDownload,
            RetryOrCheck,
        }

        let action_pill: Option<(String, Color32, Color32, Color32, Option<f32>, PillAction, &str)> =
            if let Some((ref tag, _)) = self.update_ready {
                Some((
                    format!("Cập nhật {tag}"),
                    Color32::WHITE,
                    ACCENT_FILL,
                    ACCENT,
                    None,
                    PillAction::ApplyReady,
                    "Đã tải xong. Bấm để cài bản mới và khởi động lại",
                ))
            } else if self.dl_rx.is_some() {
                let done = self.dl_progress.downloaded.load(Ordering::Relaxed);
                let tot = self.dl_progress.total.load(Ordering::Relaxed);
                let frac = if tot > 0 {
                    Some((done as f32 / tot as f32).clamp(0.0, 1.0))
                } else {
                    None
                };
                let text = if let Some(f) = frac {
                    format!(
                        "Tải {}: {:.0}% ({:.1}/{:.1}M)",
                        self.dl_tag,
                        f * 100.0,
                        done as f64 / 1_048_576.0,
                        tot as f64 / 1_048_576.0
                    )
                } else {
                    format!("Tải {}: {:.1} MB", self.dl_tag, done as f64 / 1_048_576.0)
                };
                Some((
                    text,
                    FG,
                    WELL,
                    ACCENT,
                    frac,
                    PillAction::None,
                    "Đang tải bản cập nhật…",
                ))
            } else if let Some(ref rel) = self.available_update {
                if let Some((_, ref msg, col)) = self.upd_badge_until {
                    Some((
                        msg.clone(),
                        col,
                        mix(PANEL, col, 0.10),
                        mix(HAIR, col, 0.45),
                        None,
                        PillAction::RetryOrCheck,
                        "Bấm để thử tải lại bản cập nhật",
                    ))
                } else {
                    Some((
                        format!("Cập nhật {}", rel.tag),
                        Color32::WHITE,
                        ACCENT_FILL,
                        ACCENT,
                        None,
                        PillAction::StartDownload,
                        "Đã có phiên bản mới. Bấm để tải và cài đặt",
                    ))
                }
            } else if self.upd_rx.is_some() && self.manual_upd_check {
                Some((
                    "Đang kiểm tra…".to_string(),
                    AMBER,
                    PANEL,
                    HAIR,
                    None,
                    PillAction::None,
                    "Đang kiểm tra phiên bản mới trên GitHub…",
                ))
            } else if let Some((_, ref msg, col)) = self.upd_badge_until {
                Some((
                    msg.clone(),
                    col,
                    mix(PANEL, col, 0.10),
                    mix(HAIR, col, 0.45),
                    None,
                    PillAction::RetryOrCheck,
                    "Bấm để kiểm tra cập nhật lại",
                ))
            } else {
                None
            };

        let Some((label, fg_col, fill_col, stroke_col, progress_frac, action, tooltip)) = action_pill
        else {
            return;
        };

        ui.add_space(6.0);
        let font = FontId::new(11.0, semibold_family());
        let galley = ui.painter().layout_no_wrap(label, font, fg_col);
        let pill_w = (galley.size().x + 16.0).max(74.0);
        let sense = match action {
            PillAction::None => egui::Sense::hover(),
            _ => egui::Sense::click(),
        };
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(pill_w, 22.0), sense);

        let highlight_primary = matches!(action, PillAction::ApplyReady | PillAction::StartDownload);
        let hovered = resp.hovered() && !matches!(action, PillAction::None);
        let bg = if hovered && highlight_primary {
            mix(ACCENT_FILL, ACCENT, 0.30)
        } else if hovered {
            CONTROL_HOVER
        } else {
            fill_col
        };
        let border = if hovered && !highlight_primary {
            HAIR_HI
        } else {
            stroke_col
        };

        let p = ui.painter();
        p.rect_filled(rect, Rounding::same(RADIUS_CTRL), bg);
        if let Some(frac) = progress_frac {
            if frac > 0.0 {
                let mut fill_rect = rect;
                fill_rect.set_width((rect.width() * frac).max(4.0));
                p.with_clip_rect(fill_rect)
                    .rect_filled(rect, Rounding::same(RADIUS_CTRL), ACCENT_FILL);
            }
        }
        p.rect_stroke(rect, Rounding::same(RADIUS_CTRL), Stroke::new(1.0_f32, border));
        p.galley(
            rect.center() - galley.size() * 0.5,
            galley,
            fg_col,
        );

        let resp = resp.on_hover_text(tooltip);
        if hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() {
            match action {
                PillAction::ApplyReady => self.apply_update_now(),
                PillAction::StartDownload => {
                    if let Some(rel) = self.available_update.clone() {
                        self.upd_badge_until = None;
                        self.say(format!("Đang tải {}…", rel.tag), MsgKind::Warn);
                        self.start_download(rel);
                    }
                }
                PillAction::RetryOrCheck => {
                    if let Some(rel) = self.available_update.clone() {
                        self.upd_badge_until = None;
                        self.say(format!("Đang tải {}…", rel.tag), MsgKind::Warn);
                        self.start_download(rel);
                    } else {
                        self.say("Đang kiểm tra bản mới…", MsgKind::Dim);
                        self.check_updates(true);
                    }
                }
                PillAction::None => {}
            }
        }
    }

    /// Thanh tiêu đề phẳng + dải tab văn bản chuẩn phần mềm kỹ thuật Windows.
    fn draw_header(&mut self, ui: &mut egui::Ui) {
        let full_w = ui.available_width();
        let (title_bar_rect, title_resp) =
            ui.allocate_exact_size(egui::vec2(full_w, 32.0), egui::Sense::hover());
        ui.painter().rect_filled(title_bar_rect, 0.0, DECK);

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(title_bar_rect), |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(14.0);
                ui.label(semi_text("TRUONGPHATDPI", 12.5).color(FG));
                ui.add_space(8.0);
                let (sep_r, _) = ui.allocate_exact_size(egui::vec2(1.0, 14.0), egui::Sense::hover());
                ui.painter().line_segment(
                    [sep_r.center_top(), sep_r.center_bottom()],
                    Stroke::new(1.0_f32, HAIR_HI),
                );
                ui.add_space(8.0);
                let (state, color) = self.state_word();
                status_line(ui, state, color);

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    if window_button(ui, true) {
                        self.quit(ui.ctx());
                    }
                    if window_button(ui, false) {
                        self.hidden = crate::tray::minimize_to_tray();
                    }
                    ui.add_space(10.0);
                    self.draw_update_pill(ui);
                });
            });
        });

        if title_resp.contains_pointer()
            && !ui.ctx().is_using_pointer()
            && ui.input(|i| i.pointer.button_pressed(egui::PointerButton::Primary))
        {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }

        // Đường kẻ 1px ngăn giữa thanh tiêu đề và thanh tab.
        let y_mid = title_bar_rect.bottom();
        ui.painter().line_segment(
            [egui::pos2(title_bar_rect.left(), y_mid), egui::pos2(title_bar_rect.right(), y_mid)],
            Stroke::new(1.0_f32, HAIR),
        );

        let (tab_bar_rect, _) =
            ui.allocate_exact_size(egui::vec2(full_w, 32.0), egui::Sense::hover());
        ui.painter().rect_filled(tab_bar_rect, 0.0, DECK);

        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(tab_bar_rect), |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.add_space(14.0);
                let tab_w = 104.0;
                for (page, label) in [
                    (Page::Steam, "Steam"),
                    (Page::Audio, "Âm thanh"),
                    (Page::Fan, "Quạt"),
                ] {
                    if page_tab(ui, self.page == page, label, tab_w) && self.page != page {
                        self.page = page;
                        self.fit_pending = true;
                        if page == Page::Audio {
                            self.refresh_audio_devices();
                        }
                    }
                }
                let rem = ui.available_rect_before_wrap();
                ui.painter().line_segment(
                    [rem.left_bottom(), rem.right_bottom()],
                    Stroke::new(1.0_f32, HAIR),
                );
            });
        });
    }

    /// Trang Steam: khối điều khiển dịch vụ, bảng trạng thái mạng, và thanh công cụ.
    fn draw_dpi_page(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        self.power_control(ui);

        ui.add_space(14.0);
        self.draw_pipeline(ui);

        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui| {
            if toolbar_button(ui, "Kiểm tra tên miền") {
                self.check_steam();
            }
            if toolbar_button(ui, "Mở Steam Web (Chrome sạch)") {
                self.open_clean_chrome();
            }
            if toolbar_button(ui, "Mở tab Âm thanh") {
                self.page = Page::Audio;
                self.fit_pending = true;
            }
            if self.is_on() {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        reg_text("Tắt gỡ chặn trước khi tắt máy.", 11.5).color(FG_MUTE),
                    );
                });
            }
        });
        ui.add_space(6.0);
    }

    /// Bảng điều khiển dịch vụ DoH + WinDivert: 1 nút thao tác chính ở bên phải.
    fn power_control(&mut self, ui: &mut egui::Ui) {
        let on = self.is_on();
        let busy = self.busy;
        let mc = self.msg_color();
        let status_msg = if self.check_rx.is_some() {
            "Đang kiểm tra các tên miền Steam…".to_string()
        } else {
            self.msg.clone()
        };

        egui::Frame::none()
            .fill(PANEL)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.horizontal(|ui| {
                            ui.label(semi_text("Dịch vụ gỡ chặn DPI & DoH (Steam)", 13.5).color(FG));
                            ui.add_space(10.0);
                            let (badge_txt, badge_col) = if busy {
                                ("ĐANG KHỞI TẠO", AMBER)
                            } else if on {
                                ("HOẠT ĐỘNG", GREEN)
                            } else {
                                ("ĐÃ TẮT", FG_MUTE)
                            };
                            status_line(ui, badge_txt, badge_col);
                        });
                        ui.label(reg_text(status_msg, 12.0).color(mc));
                    });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let clicked = if busy {
                            ui.add_enabled(
                                false,
                                egui::Button::new(semi_text("Đang xử lý…", 12.0).color(AMBER))
                                    .fill(PANEL_HI)
                                    .stroke(Stroke::new(1.0_f32, AMBER))
                                    .rounding(Rounding::same(RADIUS_CTRL))
                                    .min_size(egui::vec2(118.0, 30.0)),
                            )
                            .clicked()
                        } else if on {
                            action_button(ui, "Tắt gỡ chặn", RED)
                        } else {
                            action_button(ui, "Bật gỡ chặn", ACCENT_FILL)
                        };
                        if clicked && !busy {
                            if on {
                                self.stop();
                            } else {
                                self.start();
                            }
                        }
                    });
                });
            });
    }

    /// Bảng thông số kỹ thuật hai tầng mạng (DNS-over-HTTPS và TLS Fragmentation).
    fn draw_pipeline(&mut self, ui: &mut egui::Ui) {
        let dns_ok = self
            .session
            .as_ref()
            .map(|s| s.dns.is_running())
            .unwrap_or(false);
        let tls_ok = self
            .session
            .as_ref()
            .map(|s| s.tls.is_running())
            .unwrap_or(false);

        ui.label(semi_text("Các lớp xử lý mạng", 12.5).color(FG_DIM));
        ui.add_space(6.0);

        egui::Frame::none()
            .fill(PANEL)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .inner_margin(egui::Margin::same(0.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                pipeline_header(ui);
                let w = ui.available_width();
                let (r1, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), egui::Sense::hover());
                ui.painter().line_segment([r1.left_center(), r1.right_center()], Stroke::new(1.0_f32, HAIR));
                pipeline_row(
                    ui,
                    "DNS-over-HTTPS",
                    "UDP/53 -> TLS 443",
                    "Phân giải tên miền chống đầu độc DNS",
                    dns_ok,
                );
                let (r2, _) = ui.allocate_exact_size(egui::vec2(w, 1.0), egui::Sense::hover());
                ui.painter().line_segment([r2.left_center(), r2.right_center()], Stroke::new(1.0_f32, HAIR));
                pipeline_row(
                    ui,
                    "TLS Fragmentation",
                    "WinDivert TCP/443",
                    "Tách gói ClientHello vượt tường lửa DPI",
                    tls_ok,
                );
            });
    }
}

struct PeakHold {
    held_db: f32,
    hold_until: Instant,
    clip_until: Option<Instant>,
}

impl Default for PeakHold {
    fn default() -> Self {
        Self {
            held_db: -90.0,
            hold_until: Instant::now(),
            clip_until: None,
        }
    }
}

impl PeakHold {
    fn update(&mut self, peak_db: f32, now: Instant) -> (f32, bool) {
        if peak_db >= -0.8 {
            self.clip_until = Some(now + Duration::from_millis(1800));
        }
        if peak_db >= self.held_db {
            self.held_db = peak_db.clamp(-90.0, 0.0);
            self.hold_until = now + Duration::from_millis(1200);
        } else if now >= self.hold_until {
            self.held_db = (self.held_db - 0.6).max(peak_db).max(-90.0);
        }
        let clipped = self.clip_until.is_some_and(|until| now < until);
        if !clipped {
            self.clip_until = None;
        }
        (self.held_db, clipped)
    }

    fn reset(&mut self) {
        self.held_db = -90.0;
        self.hold_until = Instant::now();
        self.clip_until = None;
    }
}

fn same_audio_device(a: &str, b: &str) -> bool {
    audio::same_device_name(a, b)
}

fn resolve_device(
    saved: &str,
    preferred: &str,
    candidates: &[String],
    is_cable: impl Fn(&str) -> bool,
) -> String {
    if !saved.is_empty() {
        if let Some(exact) = candidates.iter().find(|c| c.as_str() == saved) {
            return exact.clone();
        }
        let saved_key = audio::normalize_device_key(saved);
        if !saved_key.is_empty() {
            if let Some(rebound) = candidates
                .iter()
                .find(|c| audio::normalize_device_key(c) == saved_key)
            {
                return rebound.clone();
            }
        }
    }
    if !preferred.is_empty() && !is_cable(preferred) {
        if let Some(exact) = candidates.iter().find(|c| c.as_str() == preferred) {
            return exact.clone();
        }
        let pref_key = audio::normalize_device_key(preferred);
        if !pref_key.is_empty() {
            if let Some(rebound) = candidates
                .iter()
                .find(|c| audio::normalize_device_key(c) == pref_key)
            {
                return rebound.clone();
            }
        }
    }
    candidates
        .iter()
        .find(|c| !is_cable(c))
        .or_else(|| candidates.first())
        .cloned()
        .unwrap_or_default()
}

fn rebind_output_list(list: &mut Vec<String>, outputs: &[String], keep_empty: bool) -> bool {
    let mut changed = false;
    let mut i = 0;
    while i < list.len() {
        let entry = &list[i];
        if entry.is_empty() {
            if keep_empty {
                i += 1;
            } else {
                list.remove(i);
                changed = true;
            }
            continue;
        }
        if outputs.iter().any(|o| o == entry) {
            i += 1;
            continue;
        }
        let key = audio::normalize_device_key(entry);
        let rebound = if key.is_empty() {
            None
        } else {
            outputs
                .iter()
                .find(|o| audio::normalize_device_key(o) == key)
        };
        if let Some(new_name) = rebound {
            list[i] = new_name.clone();
            changed = true;
            i += 1;
        } else {
            list.remove(i);
            changed = true;
        }
    }
    changed
}

fn rebind_audio_settings(
    settings: &mut AudioSettings,
    inputs: &[String],
    outputs: &[String],
    default_mic: &str,
    default_speaker: &str,
) -> bool {
    let mut changed = false;
    let next_mic = resolve_device(
        &settings.microphone,
        default_mic,
        inputs,
        crate::cable::source,
    );
    if next_mic != settings.microphone {
        settings.microphone = next_mic;
        changed = true;
    }
    let next_speaker = resolve_device(
        &settings.speaker_source,
        default_speaker,
        outputs,
        crate::cable::destination,
    );
    if next_speaker != settings.speaker_source {
        settings.speaker_source = next_speaker;
        changed = true;
    }
    changed |= rebind_output_list(&mut settings.mic_outputs, outputs, true);
    changed |= rebind_output_list(&mut settings.speaker_outputs, outputs, true);
    changed
}

fn routes_collide(
    mic_src: &str,
    mic_outs: &[String],
    spk_src: &str,
    spk_outs: &[String],
) -> bool {
    let mic_outs_hit_spk = mic_outs.iter().any(|m_out| {
        same_audio_device(m_out, spk_src)
            || spk_outs.iter().any(|s_out| same_audio_device(m_out, s_out))
    });
    let spk_outs_hit_mic = spk_outs.iter().any(|s_out| same_audio_device(s_out, mic_src));
    let cable_bridge = crate::cable::source(mic_src)
        && spk_outs.iter().any(|s_out| crate::cable::destination(s_out));
    mic_outs_hit_spk || spk_outs_hit_mic || cable_bridge
}

impl App {
    fn refresh_audio_devices(&mut self) {
        self.refresh_audio_devices_inner(false);
    }

    fn refresh_audio_devices_inner(&mut self, force_rebind: bool) {
        self.last_audio_refresh = Instant::now();
        if force_rebind {
            self.stop_mic_probe();
        }
        let (inputs, outputs, default_mic, default_speaker) = audio::devices();
        let list_changed = inputs != self.audio_inputs || outputs != self.audio_outputs;
        if !list_changed && !force_rebind {
            return;
        }
        if list_changed {
            self.audio_inputs = inputs;
            self.audio_outputs = outputs;
        }
        let prev_mic = self.audio_settings.microphone.clone();
        let prev_spk = self.audio_settings.speaker_source.clone();
        let prev_mic_outs = self.audio_settings.mic_outputs.clone();
        let prev_spk_outs = self.audio_settings.speaker_outputs.clone();
        let preserve_mic =
            (self.mic_router.is_some() || self.mic_start_rx.is_some()) && !prev_mic.is_empty();
        if rebind_audio_settings(
            &mut self.audio_settings,
            &self.audio_inputs,
            &self.audio_outputs,
            &default_mic,
            &default_speaker,
        ) {
            if preserve_mic && !same_audio_device(&self.audio_settings.microphone, &prev_mic) {
                self.audio_settings.microphone = prev_mic.clone();
            }
            if self.audio_settings.microphone != prev_mic
                || self.audio_settings.speaker_source != prev_spk
                || self.audio_settings.mic_outputs != prev_mic_outs
                || self.audio_settings.speaker_outputs != prev_spk_outs
            {
                self.audio_settings.save();
            }
        }
    }

    fn stop_mic_probe(&mut self) {
        if let Some(probe) = self.mic_input_probe.take() {
            probe.stop_async();
        }
    }

    fn sync_mic_probe(&mut self) {
        let should_probe = !self.hidden
            && self.page == Page::Audio
            && self.mic_router.is_none()
            && self.mic_start_rx.is_none()
            && self.voice_test_job.is_none()
            && !self.audio_settings.microphone.is_empty();
        if !should_probe {
            self.stop_mic_probe();
            return;
        }
        let target_mic = self.audio_settings.microphone.clone();
        let mode = self.audio_settings.channel_mode;
        if let Some(probe) = &self.mic_input_probe {
            if same_audio_device(&probe.mic_name, &target_mic) {
                probe.set_channel_mode(mode);
                return;
            }
        }
        self.stop_mic_probe();
        self.peak_mic_in.reset();
        self.mic_input_probe = Some(MicInputProbe::start(target_mic, mode));
    }

    fn resolve_monitor_speaker(&self, active_mic_dests: &[String]) -> Result<String, String> {
        let candidates: Vec<String> = self
            .audio_outputs
            .iter()
            .filter(|d| {
                !d.is_empty()
                    && !crate::cable::destination(d)
                    && !same_audio_device(d, &self.audio_settings.microphone)
                    && !active_mic_dests.iter().any(|m| same_audio_device(m, d))
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            return Err(
                "Không có loa/tai nghe thật nào khác cổng mic để nghe trực tiếp.".into(),
            );
        }
        let preferred = (!self.audio_settings.speaker_source.is_empty()
            && candidates
                .iter()
                .any(|c| same_audio_device(c, &self.audio_settings.speaker_source)))
        .then_some(self.audio_settings.speaker_source.as_str());
        audio::pick_real_output_name(preferred, None, &candidates).map_err(|e| format!("{e:#}"))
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
        if destinations
            .iter()
            .any(|d| same_audio_device(&self.audio_settings.microphone, d))
        {
            self.audio_error =
                "Mic nguồn và cổng mic đích đang trùng nhau; đổi một tuyến để tránh vòng lặp tiếng."
                    .into();
            return;
        }
        if crate::cable::source(&self.audio_settings.microphone)
            && destinations.iter().any(|d| crate::cable::destination(d))
        {
            self.audio_error = "Chọn mic thật làm nguồn để tránh vòng lặp VB-CABLE.".into();
            return;
        }
        if (self.speaker_splitter.is_some() || self.speaker_start_rx.is_some())
            && routes_collide(
                &self.audio_settings.microphone,
                &destinations,
                &self.audio_settings.speaker_source,
                &self.audio_settings.speaker_outputs,
            )
        {
            self.audio_error =
                "Mic và chia loa đang dùng chung cổng; đổi một tuyến để tránh vòng lặp tiếng."
                    .into();
            return;
        }
        if !self.mic_monitor_only && (self.mic_start_rx.is_some() || self.mic_router.is_some()) {
            return;
        }
        if self.mic_monitor_only {
            self.mic_start_rx = None;
            if let Some(router) = self.mic_router.take() {
                router.stop_async();
            }
            self.audio_meters = None;
            self.mic_monitor_only = false;
        }
        self.stop_mic_probe();
        self.peak_mic_in.reset();
        self.peak_mic_out.reset();
        self.audio_error.clear();
        self.audio_status = "Đang mở mic và nạp model khử ồn...".into();
        let microphone = self.audio_settings.microphone.clone();
        let params: MicDspParams = self.audio_settings.dsp_params(self.mic_bypass);
        let channel_mode: MicChannelMode = self.audio_settings.channel_mode;
        let monitor_output = if self.mic_monitor_wanted {
            match self.resolve_monitor_speaker(&destinations) {
                Ok(name) => Some(name),
                Err(_) => {
                    self.mic_monitor_wanted = false;
                    None
                }
            }
        } else {
            None
        };
        let (tx, rx) = channel();
        self.mic_start_rx = Some(rx);
        std::thread::spawn(move || {
            let result =
                MicRouter::start(&microphone, &destinations, params, channel_mode, monitor_output)
                    .map_err(|error| format!("{error:#}"));
            let _ = tx.send(result);
        });
    }

    fn toggle_live_monitor(&mut self) {
        self.audio_scope = AudioScope::Mic;
        if self.mic_start_rx.is_some() {
            if self.mic_monitor_only {
                self.stop_mic_audio();
            }
            return;
        }
        if self.mic_router.is_some() {
            if self.mic_monitor_only {
                self.stop_mic_audio();
                self.audio_status = "Đã tắt nghe trực tiếp".into();
                return;
            }
            let next = !self.mic_monitor_wanted;
            if next {
                let speaker = match self.resolve_monitor_speaker(&self.audio_settings.mic_outputs) {
                    Ok(s) => s,
                    Err(e) => {
                        self.audio_error = e;
                        return;
                    }
                };
                if let Some(router) = &self.mic_router {
                    match router.set_live_monitor(true, Some(&speaker)) {
                        Ok(()) => {
                            self.mic_monitor_wanted = true;
                            self.audio_error.clear();
                        }
                        Err(e) => self.audio_error = format!("{e:#}"),
                    }
                }
            } else if let Some(router) = &self.mic_router {
                let _ = router.set_live_monitor(false, None);
                self.mic_monitor_wanted = false;
            }
            return;
        }

        if self.audio_settings.microphone.is_empty() {
            self.audio_error = "Chọn mic nguồn trước.".into();
            return;
        }
        let mon_speaker = match self.resolve_monitor_speaker(&[]) {
            Ok(s) => s,
            Err(e) => {
                self.audio_error = e;
                return;
            }
        };
        self.stop_mic_probe();
        self.peak_mic_in.reset();
        self.peak_mic_out.reset();
        self.mic_monitor_only = true;
        self.mic_monitor_wanted = true;
        self.audio_error.clear();
        self.audio_status = "Đang bật nghe trực tiếp mic...".into();
        let microphone = self.audio_settings.microphone.clone();
        let params = self.audio_settings.dsp_params(self.mic_bypass);
        let channel_mode = self.audio_settings.channel_mode;
        let (tx, rx) = channel();
        self.mic_start_rx = Some(rx);
        std::thread::spawn(move || {
            let result =
                MicRouter::start(&microphone, &[], params, channel_mode, Some(mon_speaker))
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
        self.mic_monitor_only = false;
        self.mic_monitor_wanted = false;
        self.peak_mic_in.reset();
        self.peak_mic_out.reset();
        self.audio_scope = AudioScope::Mic;
        self.audio_error.clear();
        self.audio_status = "Mic đã dừng".into();
    }

    fn start_speaker_audio(&mut self) {
        self.audio_scope = AudioScope::Speaker;
        if self.audio_settings.speaker_source.is_empty() {
            self.audio_error =
                "Không tìm thấy loa nguồn mặc định; bấm Làm mới rồi chọn loa.".into();
            return;
        }
        let destinations: Vec<String> = self
            .audio_settings
            .speaker_outputs
            .iter()
            .filter(|name| !name.is_empty())
            .cloned()
            .collect();
        if destinations.is_empty() {
            self.audio_error = "Thêm ít nhất một loa/capture card đích.".into();
            return;
        }
        if destinations
            .iter()
            .any(|d| same_audio_device(&self.audio_settings.speaker_source, d))
        {
            self.audio_error =
                "Loa nguồn và loa đích đang trùng nhau; đổi một tuyến để tránh vòng lặp tiếng."
                    .into();
            return;
        }
        if (self.mic_router.is_some() || self.mic_start_rx.is_some())
            && routes_collide(
                &self.audio_settings.microphone,
                &self.audio_settings.mic_outputs,
                &self.audio_settings.speaker_source,
                &destinations,
            )
        {
            self.audio_error =
                "Mic và chia loa đang dùng chung cổng; đổi một tuyến để tránh vòng lặp tiếng."
                    .into();
            return;
        }
        if self.speaker_start_rx.is_some() || self.speaker_splitter.is_some() {
            return;
        }
        self.audio_error.clear();
        self.audio_status = "Đang mở loopback loa…".into();
        let source = self.audio_settings.speaker_source.clone();
        let gain_pct = self.audio_settings.speaker_gain_pct;
        let (tx, rx) = channel();
        self.speaker_start_rx = Some(rx);
        std::thread::spawn(move || {
            let result = SpeakerSplitter::start(&source, &destinations, gain_pct);
            let _ = tx.send(result);
        });
    }

    fn stop_speaker_audio(&mut self) {
        self.speaker_start_rx = None;
        if let Some(splitter) = self.speaker_splitter.take() {
            splitter.stop_async();
        }
        self.peak_speaker.reset();
        self.audio_scope = AudioScope::Speaker;
        self.audio_error.clear();
        self.audio_status = "Chia loa đã dừng".into();
    }

    fn poll_audio_start(&mut self) {
        if let Some(rx) = &self.mic_start_rx {
            match rx.try_recv() {
                Ok(Ok(router)) => {
                    self.mic_start_rx = None;
                    self.audio_scope = AudioScope::Mic;
                    self.audio_error = router.warnings().join(" | ");
                    self.mic_monitor_wanted = router
                        .meters
                        .monitor_enabled
                        .load(std::sync::atomic::Ordering::Relaxed);
                    self.audio_meters = Some(Arc::clone(&router.meters));
                    self.mic_router = Some(router);
                    self.audio_status = if self.mic_monitor_only {
                        "Đang nghe trực tiếp mic".into()
                    } else {
                        "Mic đang chạy".into()
                    };
                    self.audio_settings.save();
                }
                Ok(Err(error)) => {
                    self.mic_start_rx = None;
                    self.mic_monitor_only = false;
                    self.mic_monitor_wanted = false;
                    self.audio_scope = AudioScope::Mic;
                    self.audio_status = "Mic đã dừng".into();
                    if !audio::is_user_or_exclusive_audio_err(&error) {
                        report_detail(
                            if error.contains("khử ồn") { Code::Denoise } else { Code::Mic },
                            &error,
                        );
                    }
                    self.audio_error = error;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.mic_start_rx = None;
                    self.mic_monitor_only = false;
                    self.mic_monitor_wanted = false;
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
                    self.audio_error = splitter.warnings().join(" | ");
                    self.speaker_splitter = Some(splitter);
                    self.audio_status = "Chia loa đang chạy".into();
                    self.audio_settings.save();
                }
                Ok(Err(error)) => {
                    self.speaker_start_rx = None;
                    if !audio::is_user_or_exclusive_audio_err(&error) {
                        report_detail(Code::Speaker, &error);
                    }
                    self.audio_scope = AudioScope::Speaker;
                    self.audio_status = "Chia loa đã dừng".into();
                    self.audio_error = error;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.speaker_start_rx = None;
                    self.audio_scope = AudioScope::Speaker;
                    self.audio_status = "Chia loa không khởi động được".into();
                    self.audio_error = "Luồng loopback loa đã dừng bất ngờ.".into();
                    report_detail(Code::Speaker, &self.audio_error);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
    }

    fn draw_audio_page(&mut self, ui: &mut egui::Ui) {
        self.poll_voice_test();
        self.poll_audio_start();
        if let Some(error) = self
            .mic_router
            .as_mut()
            .and_then(|router| router.take_error())
        {
            self.stop_mic_audio();
            self.audio_scope = AudioScope::Mic;
            if !audio::is_user_or_exclusive_audio_err(&error) {
                report_detail(
                    if error.contains("khử ồn") {
                        Code::Denoise
                    } else {
                        Code::Mic
                    },
                    &error,
                );
            }
            self.audio_error = error;
        }
        if let Some(error) = self
            .speaker_splitter
            .as_mut()
            .and_then(|splitter| splitter.take_error())
        {
            self.stop_speaker_audio();
            self.audio_scope = AudioScope::Speaker;
            if !audio::is_user_or_exclusive_audio_err(&error) {
                report_detail(Code::Speaker, &error);
            }
            self.audio_error = error;
        }
        if self.page == Page::Audio
            && self.mic_start_rx.is_none()
            && self.speaker_start_rx.is_none()
            && self.last_audio_refresh.elapsed() >= Duration::from_secs(3)
            && !ui.ctx().memory(|m| m.any_popup_open())
        {
            self.refresh_audio_devices();
        }

        ui.add_space(10.0);

        let mut refresh = false;
        let mut mic_device_changed = false;
        let mut speaker_device_changed = false;
        let mut live_changed = false;
        let mut bypass_changed = false;
        let mut monitor_toggle = false;
        let mut mic_action = false;
        let mut speaker_action = false;

        if ui.available_width() >= 760.0 {
            ui.columns(2, |cols| {
                cols[0].vertical(|ui| {
                    self.draw_speaker_card(
                        ui,
                        &mut refresh,
                        &mut speaker_device_changed,
                        &mut live_changed,
                        &mut speaker_action,
                    );
                    ui.add_space(10.0);
                    self.draw_voice_test_card(ui);
                });
                cols[1].vertical(|ui| {
                    self.draw_mic_card(
                        ui,
                        &mut mic_device_changed,
                        &mut live_changed,
                        &mut bypass_changed,
                        &mut monitor_toggle,
                        &mut mic_action,
                    );
                });
            });
        } else {
            self.draw_speaker_card(
                ui,
                &mut refresh,
                &mut speaker_device_changed,
                &mut live_changed,
                &mut speaker_action,
            );
            ui.add_space(10.0);
            self.draw_mic_card(
                ui,
                &mut mic_device_changed,
                &mut live_changed,
                &mut bypass_changed,
                &mut monitor_toggle,
                &mut mic_action,
            );
            ui.add_space(10.0);
            self.draw_voice_test_card(ui);
        }

        if live_changed {
            self.audio_settings.save();
            if let Some(meters) = &self.audio_meters {
                meters.apply_dsp_params(
                    self.audio_settings.dsp_params(self.mic_bypass),
                    self.audio_settings.channel_mode,
                );
            }
            if let Some(probe) = &self.mic_input_probe {
                probe.set_channel_mode(self.audio_settings.channel_mode);
            }
            if let Some(splitter) = &self.speaker_splitter {
                splitter.meters.set_gain_pct(self.audio_settings.speaker_gain_pct);
            }
            self.trigger_voice_reprocess();
        }
        if bypass_changed {
            if let Some(meters) = &self.audio_meters {
                meters.set_bypass_denoise(self.mic_bypass);
            }
            self.trigger_voice_reprocess();
        }
        if mic_device_changed {
            self.audio_settings.save();
            self.stop_mic_probe();
            if self.mic_router.is_some() || self.mic_start_rx.is_some() {
                self.stop_mic_audio();
                self.audio_scope = AudioScope::Mic;
                self.audio_status = "Đổi thiết bị mic: bấm Bắt đầu mic để áp dụng".into();
            }
        }
        if speaker_device_changed {
            self.audio_settings.save();
            if self.speaker_splitter.is_some() || self.speaker_start_rx.is_some() {
                self.stop_speaker_audio();
                self.audio_scope = AudioScope::Speaker;
                self.audio_status = "Đổi tuyến loa: bấm Bắt đầu loa để áp dụng".into();
            }
        }
        if refresh {
            self.refresh_audio_devices_inner(true);
        }
        if monitor_toggle {
            self.toggle_live_monitor();
        }
        if mic_action {
            let routing =
                (self.mic_router.is_some() || self.mic_start_rx.is_some()) && !self.mic_monitor_only;
            if routing {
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
        self.sync_mic_probe();
    }

    fn draw_speaker_card(
        &mut self,
        ui: &mut egui::Ui,
        refresh: &mut bool,
        device_changed: &mut bool,
        live_changed: &mut bool,
        speaker_action: &mut bool,
    ) {
        egui::Frame::none()
            .fill(PANEL)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(semi_text("Chia loa", 13.5).color(FG));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if toolbar_button(ui, "Làm mới thiết bị") {
                            *refresh = true;
                        }
                        if let Some(splitter) = &self.speaker_splitter {
                            let (rate, ch) = splitter.meters.stream_info();
                            if rate > 0 {
                                ui.label(
                                    RichText::new(fmt_stream_badge(rate, ch, None))
                                        .size(10.5)
                                        .monospace()
                                        .color(FG_MUTE),
                                );
                            }
                        }
                    });
                });
                ui.add_space(6.0);
                rule(ui);
                ui.add_space(8.0);
                *device_changed |= audio_combo(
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
                        *device_changed |= audio_combo(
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
                    *device_changed = true;
                }
                if self.audio_settings.speaker_outputs.len() < 8
                    && add_button(ui, "+ Thêm loa / capture card")
                {
                    let next_dev = self
                        .audio_outputs
                        .iter()
                        .find(|d| {
                            !same_audio_device(d, &self.audio_settings.speaker_source)
                                && !self
                                    .audio_settings
                                    .speaker_outputs
                                    .iter()
                                    .any(|existing| same_audio_device(existing, d))
                        })
                        .cloned()
                        .unwrap_or_default();
                    self.audio_settings.speaker_outputs.push(next_dev);
                    *device_changed = true;
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [98.0, 22.0],
                        egui::Label::new(reg_text("Âm lượng loa", 11.5).color(FG_DIM)),
                    );
                    let mut pct = self.audio_settings.speaker_gain_pct;
                    if ui
                        .add(
                            egui::Slider::new(&mut pct, 0..=150)
                                .suffix("%")
                                .show_value(true),
                        )
                        .changed()
                    {
                        self.audio_settings.speaker_gain_pct = pct;
                        *live_changed = true;
                    }
                });
                ui.add_space(4.0);
                if ui
                    .checkbox(&mut self.audio_settings.auto_start_speaker, "Tự chạy khi mở app")
                    .changed()
                {
                    *live_changed = true;
                }
                ui.add_space(6.0);
                rule(ui);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let active = self.speaker_splitter.is_some();
                    let starting = self.speaker_start_rx.is_some();
                    let (label, color) = if let Some(splitter) = &self.speaker_splitter {
                        match splitter.meters.health_state() {
                            1 => ("Đang kết nối lại loa nguồn...", AMBER),
                            2 => ("Đang kết nối lại cổng loa...", AMBER),
                            3 => ("Lỗi chia loa", RED),
                            _ => ("Đang chia loa", GREEN),
                        }
                    } else if starting {
                        ("Đang mở loa...", AMBER)
                    } else {
                        ("Loa đang tắt", FG_MUTE)
                    };
                    status_line(ui, label, color);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if active || starting {
                            *speaker_action = action_button(ui, "Dừng loa", RED);
                        } else {
                            *speaker_action = action_button(ui, "Bắt đầu loa", ACCENT_FILL);
                        }
                    });
                });
                if self.audio_scope == AudioScope::Speaker {
                    if !self.audio_error.is_empty() {
                        ui.add_space(6.0);
                        if self.speaker_splitter.is_some() {
                            warn_note(ui, &self.audio_error);
                        } else {
                            error_note(ui, &self.audio_error);
                        }
                    } else if !self.audio_status.is_empty() {
                        ui.add_space(4.0);
                        ui.label(reg_text(&self.audio_status, 11.5).color(FG_MUTE));
                    }
                }
                let now = Instant::now();
                let (rms_db, held_db, clipped, active) = if let Some(splitter) = &self.speaker_splitter {
                    let (h, c) = self.peak_speaker.update(splitter.meters.peak_db(), now);
                    (splitter.meters.level_db(), h, c, true)
                } else {
                    (-90.0, -90.0, false, false)
                };
                ui.add_space(6.0);
                db_meter_pro(ui, "Loa", rms_db, held_db, clipped, active);
            });
    }

    fn draw_mic_card(
        &mut self,
        ui: &mut egui::Ui,
        device_changed: &mut bool,
        live_changed: &mut bool,
        bypass_changed: &mut bool,
        monitor_toggle: &mut bool,
        mic_action: &mut bool,
    ) {
        egui::Frame::none()
            .fill(PANEL)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(semi_text("Micro", 13.5).color(FG));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let badge = if let Some(meters) = &self.audio_meters {
                            let (rate, ch, tier) = meters.stream_info();
                            if rate > 0 {
                                fmt_stream_badge(rate, ch, Some(tier))
                            } else {
                                "WASAPI".to_string()
                            }
                        } else if let Some(probe) = &self.mic_input_probe {
                            let (rate, ch) = probe.format_info();
                            if probe.failed.load(std::sync::atomic::Ordering::Relaxed) {
                                "Không mở được mic".to_string()
                            } else if rate > 0 {
                                fmt_stream_badge(rate, ch, None)
                            } else {
                                "Đang dò mic...".to_string()
                            }
                        } else {
                            "Chưa chạy".to_string()
                        };
                        ui.label(RichText::new(badge).size(10.5).monospace().color(FG_MUTE));
                    });
                });
                ui.add_space(6.0);
                rule(ui);
                ui.add_space(8.0);
                let cable = self.audio_outputs.iter().find(|d| crate::cable::destination(d));
                let capture = self.audio_inputs.iter().any(|d| crate::cable::source(d));
                ui.horizontal_wrapped(|ui| {
                    if let (Some(dest), true) = (cable, capture) {
                        if toolbar_button(ui, "Xuất mic sang TikTok") {
                            let mic = &mut self.audio_settings.microphone;
                            if mic.is_empty() || crate::cable::source(mic) {
                                *mic = self
                                    .audio_inputs
                                    .iter()
                                    .find(|d| !crate::cable::source(d))
                                    .cloned()
                                    .unwrap_or_default();
                            }
                            self.audio_settings.mic_outputs = vec![dest.clone()];
                            self.audio_scope = AudioScope::Mic;
                            self.audio_error.clear();
                            self.audio_status.clear();
                            *device_changed = true;
                        }
                        ui.label(
                            reg_text(
                                "Chọn mic thật rồi Bắt đầu mic. Trong LIVE Studio chọn CABLE Output.",
                                11.0,
                            )
                            .color(FG_DIM),
                        );
                    } else if cable.is_some() || capture {
                        ui.label(
                            reg_text(
                                "VB-CABLE thiếu một đầu. Bật cả CABLE Input và CABLE Output rồi làm mới.",
                                11.0,
                            )
                            .color(AMBER),
                        );
                    } else {
                        if toolbar_button(ui, "Cài VB-CABLE") {
                            self.audio_scope = AudioScope::Mic;
                            self.audio_error.clear();
                            self.audio_status.clear();
                            match crate::cable::install() {
                                Ok(()) => {
                                    self.audio_status =
                                        "Chọn Install Driver, khởi động lại Windows rồi mở lại app."
                                            .into()
                                }
                                Err(e) => {
                                    report(Code::Cable);
                                    self.audio_error = e.to_string();
                                }
                            }
                        }
                        ui.label(reg_text("Mic ảo cho TikTok LIVE Studio", 11.5).color(FG_DIM));
                    }
                });
                ui.add_space(2.0);
                ui.horizontal_wrapped(|ui| {
                    ui.hyperlink_to(
                        "VB-CABLE của VB-Audio (vb-cable.com)",
                        "https://www.vb-cable.com/",
                    );
                    ui.small("Bản quyền Donationware. Tối đa 8 cổng đích.");
                });
                ui.add_space(6.0);
                *device_changed |= audio_combo(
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
                            *device_changed = true;
                        }
                        if icon_button(ui, "Xoá").clicked() {
                            remove_mic = Some(index);
                        }
                    });
                }
                if let Some(index) = remove_mic {
                    self.audio_settings.mic_outputs.remove(index);
                    *device_changed = true;
                }
                if self.audio_settings.mic_outputs.len() < 8 && add_button(ui, "+ Thêm cổng mic")
                {
                    self.audio_settings.mic_outputs.push(String::new());
                    *device_changed = true;
                }

                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [98.0, 22.0],
                        egui::Label::new(reg_text("Kênh thu", 11.5).color(FG_DIM)),
                    );
                    egui::ComboBox::from_id_salt("audio-mic-channel")
                        .width(178.0)
                        .selected_text(
                            RichText::new(self.audio_settings.channel_mode.name())
                                .size(12.0)
                                .color(FG),
                        )
                        .show_ui(ui, |ui| {
                            for mode in [
                                MicChannelMode::Auto,
                                MicChannelMode::LeftOnly,
                                MicChannelMode::RightOnly,
                                MicChannelMode::SumMono,
                            ] {
                                if ui
                                    .selectable_value(
                                        &mut self.audio_settings.channel_mode,
                                        mode,
                                        mode.name(),
                                    )
                                    .changed()
                                {
                                    *live_changed = true;
                                }
                            }
                        });
                });
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [98.0, 22.0],
                        egui::Label::new(reg_text("Khử ồn AI", 11.5).color(FG_DIM)),
                    );
                    egui::ComboBox::from_id_salt("audio-mic-preset")
                        .width(178.0)
                        .selected_text(
                            RichText::new(self.audio_settings.preset.name())
                                .size(12.0)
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
                                    *live_changed = true;
                                }
                            }
                        });
                    if toggle_chip_button(ui, "Bỏ lọc (Gốc)", self.mic_bypass) {
                        self.mic_bypass = !self.mic_bypass;
                        *bypass_changed = true;
                    }
                });
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [98.0, 22.0],
                        egui::Label::new(reg_text("Màu giọng", 11.5).color(FG_DIM)),
                    );
                    egui::ComboBox::from_id_salt("audio-mic-tone")
                        .width(178.0)
                        .selected_text(
                            RichText::new(self.audio_settings.voice_tone.name())
                                .size(12.0)
                                .color(FG),
                        )
                        .show_ui(ui, |ui| {
                            for tone in [VoiceTone::Natural, VoiceTone::Warm, VoiceTone::Bright] {
                                if ui
                                    .selectable_value(
                                        &mut self.audio_settings.voice_tone,
                                        tone,
                                        tone.name(),
                                    )
                                    .changed()
                                {
                                    *live_changed = true;
                                }
                            }
                        });
                });
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [98.0, 22.0],
                        egui::Label::new(reg_text("Cân bằng giọng", 11.5).color(FG_DIM)),
                    );
                    egui::ComboBox::from_id_salt("audio-mic-leveler")
                        .width(178.0)
                        .selected_text(
                            RichText::new(self.audio_settings.voice_leveler.name())
                                .size(12.0)
                                .color(FG),
                        )
                        .show_ui(ui, |ui| {
                            for lvl in [
                                VoiceLeveler::Off,
                                VoiceLeveler::Gentle,
                                VoiceLeveler::Broadcast,
                            ] {
                                if ui
                                    .selectable_value(
                                        &mut self.audio_settings.voice_leveler,
                                        lvl,
                                        lvl.name(),
                                    )
                                    .changed()
                                {
                                    *live_changed = true;
                                }
                            }
                        });
                });
                ui.add_space(3.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [98.0, 22.0],
                        egui::Label::new(reg_text("Cắt ồn nền", 11.5).color(FG_DIM)),
                    );
                    egui::ComboBox::from_id_salt("audio-mic-gate")
                        .width(178.0)
                        .selected_text(
                            RichText::new(self.audio_settings.noise_gate.name())
                                .size(12.0)
                                .color(FG),
                        )
                        .show_ui(ui, |ui| {
                            for gate in [
                                NoiseGate::Off,
                                NoiseGate::Light,
                                NoiseGate::Medium,
                                NoiseGate::Strong,
                            ] {
                                if ui
                                    .selectable_value(
                                        &mut self.audio_settings.noise_gate,
                                        gate,
                                        gate.name(),
                                    )
                                    .changed()
                                {
                                    *live_changed = true;
                                }
                            }
                        });
                });
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.add_sized(
                        [98.0, 22.0],
                        egui::Label::new(reg_text("Độ lợi mic", 11.5).color(FG_DIM)),
                    );
                    let mut gain_db = self.audio_settings.effective_mic_gain_db();
                    if ui
                        .add(
                            egui::Slider::new(&mut gain_db, -12.0..=20.0)
                                .step_by(0.5)
                                .max_decimals(1)
                                .suffix(" dB")
                                .show_value(true),
                        )
                        .changed()
                    {
                        self.audio_settings.set_mic_gain_db(gain_db);
                        *live_changed = true;
                    }
                    if icon_button(ui, "0 dB").clicked() {
                        self.audio_settings.set_mic_gain_db(0.0);
                        *live_changed = true;
                    }
                });
                ui.add_space(4.0);
                if ui
                    .checkbox(&mut self.audio_settings.auto_start_mic, "Tự chạy khi mở app")
                    .changed()
                {
                    *live_changed = true;
                }

                ui.add_space(6.0);
                rule(ui);
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    let mic_routing =
                        (self.mic_router.is_some() || self.mic_start_rx.is_some())
                            && !self.mic_monitor_only;
                    let mic_starting = self.mic_start_rx.is_some();
                    let (mic_label, mic_color) = if let Some(router) = &self.mic_router {
                        if self.mic_monitor_only {
                            ("Đang nghe trực tiếp", ACCENT)
                        } else {
                            match router.meters.health_state() {
                                1 => ("Đang kết nối lại mic...", AMBER),
                                2 => ("Đang kết nối lại cổng mic...", AMBER),
                                3 => ("Lỗi mic", RED),
                                4 => ("Mic dự phòng (chờ cắm lại)", AMBER),
                                _ => ("Mic đang chạy", GREEN),
                            }
                        }
                    } else if mic_starting {
                        ("Đang mở mic...", AMBER)
                    } else {
                        ("Mic đang tắt", FG_MUTE)
                    };
                    status_line(ui, mic_label, mic_color);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if mic_routing {
                            *mic_action = action_button(ui, "Dừng mic", RED);
                        } else {
                            *mic_action = action_button(ui, "Bắt đầu mic", ACCENT_FILL);
                        }
                        let mon_active = self.mic_monitor_wanted || self.mic_monitor_only;
                        if toggle_chip_button(ui, "Nghe trực tiếp", mon_active) {
                            *monitor_toggle = true;
                        }
                    });
                });
                if let Some(meters) = &self.audio_meters {
                    if meters.health_state() == 4 {
                        let fallback = meters.active_device();
                        if !fallback.is_empty() {
                            ui.add_space(6.0);
                            warn_note(
                                ui,
                                &format!(
                                    "Mic chính tạm ngắt; đang thu tạm bằng: {fallback} (tự khôi phục khi cắm lại)."
                                ),
                            );
                        }
                    }
                }
                if self.audio_scope == AudioScope::Mic {
                    if !self.audio_error.is_empty() {
                        ui.add_space(6.0);
                        if self.mic_router.is_some() {
                            warn_note(ui, &self.audio_error);
                        } else {
                            error_note(ui, &self.audio_error);
                        }
                    } else if !self.audio_status.is_empty() {
                        ui.add_space(4.0);
                        ui.label(reg_text(&self.audio_status, 11.5).color(FG_MUTE));
                    }
                }

                let now = Instant::now();
                ui.add_space(6.0);
                if let Some(meters) = &self.audio_meters {
                    let (in_rms, out_rms) = meters.mic_levels();
                    let (in_peak, out_peak) = meters.mic_peaks();
                    let (in_hold, in_clip) = self.peak_mic_in.update(in_peak, now);
                    let (out_hold, out_clip) = self.peak_mic_out.update(out_peak, now);
                    let (nr_db, lsnr_db, gate_open) = meters.denoise_telemetry();
                    let model_state = meters
                        .denoise_state
                        .load(std::sync::atomic::Ordering::Relaxed);
                    db_meter_pro(ui, "Vào", in_rms, in_hold, in_clip, true);
                    ui.add_space(3.0);
                    db_meter_pro(ui, "Ra", out_rms, out_hold, out_clip, true);
                    ui.add_space(5.0);
                    denoise_strip(
                        ui,
                        nr_db,
                        lsnr_db,
                        gate_open,
                        model_state,
                        self.mic_bypass,
                        true,
                    );
                } else if let Some(job) = &self.voice_test_job {
                    let (in_rms, in_peak) = job.live_levels();
                    let (in_hold, in_clip) = self.peak_mic_in.update(in_peak, now);
                    db_meter_pro(ui, "Vào", in_rms, in_hold, in_clip, true);
                    ui.add_space(3.0);
                    db_meter_pro(ui, "Ra", -90.0, -90.0, false, false);
                    ui.add_space(5.0);
                    denoise_strip(ui, 0.0, 0.0, false, 1, self.mic_bypass, false);
                } else if let Some(probe) = &self.mic_input_probe {
                    let ready = probe.ready.load(std::sync::atomic::Ordering::Relaxed);
                    let (in_rms, in_peak) = probe.levels();
                    let (in_hold, in_clip) = self.peak_mic_in.update(in_peak, now);
                    db_meter_pro(ui, "Vào", in_rms, in_hold, in_clip, ready);
                    ui.add_space(3.0);
                    db_meter_pro(ui, "Ra", -90.0, -90.0, false, false);
                    ui.add_space(5.0);
                    denoise_strip(ui, 0.0, 0.0, false, 1, self.mic_bypass, false);
                } else {
                    db_meter_pro(ui, "Vào", -90.0, -90.0, false, false);
                    ui.add_space(3.0);
                    db_meter_pro(ui, "Ra", -90.0, -90.0, false, false);
                    ui.add_space(5.0);
                    denoise_strip(ui, 0.0, 0.0, false, 1, self.mic_bypass, false);
                }
            });
    }

    fn draw_voice_test_card(&mut self, ui: &mut egui::Ui) {
        egui::Frame::none()
            .fill(PANEL)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .inner_margin(egui::Margin::symmetric(14.0, 12.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                self.draw_voice_test(ui);
            });
    }

    fn start_voice_test(&mut self) {
        if self.voice_test_job.is_some() {
            return;
        }
        if self.audio_settings.microphone.is_empty() {
            self.voice_test_status = "Chọn mic nguồn trước.".into();
            return;
        }
        self.stop_mic_probe();
        if let Some(job) = self.voice_reprocess_job.take() {
            job.cancel();
        }
        self.voice_test_player = None;
        self.voice_test_take = None;
        self.voice_test_status = "Đang thu mic 5 giây, hãy nói bình thường...".into();
        let params = self.audio_settings.dsp_params(self.mic_bypass);
        self.voice_test_job = Some(CaptureJob::start(
            self.audio_settings.microphone.clone(),
            params,
            self.audio_settings.channel_mode,
        ));
    }

    fn trigger_voice_reprocess(&mut self) {
        let Some(take) = &self.voice_test_take else {
            return;
        };
        let target_params = self.audio_settings.dsp_params(self.mic_bypass);
        if take.params == target_params && self.voice_reprocess_job.is_none() {
            return;
        }
        if let Some(job) = self.voice_reprocess_job.take() {
            job.cancel();
        }
        self.voice_reprocess_job =
            Some(ReprocessJob::start(Arc::clone(&take.raw), target_params));
        self.voice_test_status = "Đang cập nhật bản sạch theo chỉnh mới...".into();
    }

    fn poll_voice_test(&mut self) {
        let result = self.voice_test_job.as_ref().and_then(CaptureJob::try_take);
        if let Some(result) = result {
            self.voice_test_job = None;
            match result {
                Ok(take) => {
                    let nr_db = take.avg_nr_db;
                    self.voice_test_take = Some(take);
                    self.voice_test_status = format!(
                        "Đã thu xong (giảm ồn TB {nr_db:.1} dB). Nghe Raw và Bản sạch để so sánh."
                    );
                    self.trigger_voice_reprocess();
                }
                Err(error) => self.voice_test_status = format!("{error:#}"),
            }
        }
        let reproc = self
            .voice_reprocess_job
            .as_ref()
            .and_then(ReprocessJob::try_take);
        if let Some(reproc) = reproc {
            self.voice_reprocess_job = None;
            match reproc {
                Ok(res) => {
                    if let Some(take) = &mut self.voice_test_take {
                        if self.voice_test_player.is_some() && !self.voice_test_raw {
                            self.voice_test_player = None;
                        }
                        take.cleaned = res.cleaned;
                        take.clean_env = res.clean_env;
                        take.avg_nr_db = res.avg_nr_db;
                        take.params = res.params;
                        self.voice_test_status = format!(
                            "Đã cập nhật bản sạch (giảm ồn TB {:.1} dB).",
                            take.avg_nr_db
                        );
                    }
                    self.trigger_voice_reprocess();
                }
                Err(error) => self.voice_test_status = format!("Lỗi xử lý lại: {error:#}"),
            }
        }
        if self
            .voice_test_player
            .as_ref()
            .is_some_and(TestPlayer::finished)
        {
            self.voice_test_player = None;
            self.voice_test_status = "Đã phát xong. Nghe Raw và Bản sạch để so sánh.".into();
        }
    }

    fn play_voice_test(&mut self, raw: bool) {
        let Some(take) = &self.voice_test_take else {
            self.voice_test_status = "Thu thử trước rồi hãy nghe.".into();
            return;
        };
        let samples = if raw { &take.raw } else { &take.cleaned };
        let preferred_output = (!self.audio_settings.speaker_source.is_empty())
            .then_some(self.audio_settings.speaker_source.as_str());
        match TestPlayer::play_on(samples, preferred_output) {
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
        ui.label(semi_text("Thử mic 5 giây", 13.5).color(FG));
        ui.add_space(6.0);
        rule(ui);
        ui.add_space(8.0);

        let recording = self.voice_test_job.is_some();
        let has_take = self.voice_test_take.is_some();
        ui.horizontal_wrapped(|ui| {
            let label = if recording {
                "Đang thu..."
            } else {
                "Thu 5 giây"
            };
            if ghost_button(ui, label, !recording) {
                self.start_voice_test();
            }
            if recording && toolbar_button(ui, "Huỷ") {
                if let Some(job) = &self.voice_test_job {
                    job.cancel();
                }
                self.voice_test_status = "Đang huỷ...".into();
            }
            ui.add_space(10.0);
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
        if let Some(job) = &self.voice_test_job {
            let prog = job.progress();
            let (live_rms, _) = job.live_levels();
            ui.add_space(8.0);
            draw_record_progress(ui, prog, live_rms);
        } else if let Some(take) = &self.voice_test_take {
            let playhead = self
                .voice_test_player
                .as_ref()
                .map(TestPlayer::playback_progress);
            ui.add_space(8.0);
            draw_waveform_compare(ui, &take.raw_env, &take.clean_env, playhead);
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let reproc = self.voice_reprocess_job.is_some();
                let nr_note = if reproc {
                    "Đang xử lý lại theo chỉnh mới...".to_string()
                } else {
                    format!("Giảm ồn TB: -{:.1} dB", take.avg_nr_db)
                };
                ui.label(
                    RichText::new(nr_note)
                        .size(10.5)
                        .monospace()
                        .color(if reproc { AMBER } else { ACCENT }),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(reg_text("Xanh: bản sạch | Xám: gốc", 10.5).color(FG_MUTE));
                });
            });
        }
        ui.add_space(6.0);
        ui.label(reg_text(&self.voice_test_status, 11.5).color(FG_MUTE));
        if self.mic_router.is_some() || self.mic_start_rx.is_some() {
            ui.add_space(3.0);
            ui.label(
                reg_text(
                    "Chế độ chia sẻ WASAPI: có thể thu thử 5 giây ngay cả khi mic đang chạy.",
                    11.0,
                )
                .color(FG_DIM),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Bộ dựng hình dùng chung
// ---------------------------------------------------------------------------

/// Chữ nhấn mạnh, dùng cho tiêu đề mục và nhãn trạng thái.
pub(crate) fn semi_text(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into()).size(size).family(semibold_family())
}

/// Chữ nội dung thường; mọi dòng phụ đều đi qua đây để giữ cùng nhịp.
pub(crate) fn reg_text(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text.into()).size(size)
}

fn window_button(ui: &mut egui::Ui, close: bool) -> bool {
    let hint = if close { "Thoát ứng dụng" } else { "Thu nhỏ xuống khay" };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(42.0, 32.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, hint));
    let hovered = response.hovered();
    let down = response.is_pointer_button_down_on();
    if close && (hovered || down) {
        let fill = if down {
            Color32::from_rgb(0xa3, 0x22, 0x16)
        } else {
            Color32::from_rgb(0xc4, 0x2b, 0x1c)
        };
        ui.painter().rect_filled(rect, 0.0, fill);
    } else if hovered || down {
        let fill = if down { HAIR_HI } else { CONTROL_HOVER };
        ui.painter().rect_filled(rect, 0.0, fill);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(rect.shrink(1.0), 0.0, Stroke::new(1.0_f32, ACCENT));
    }
    let ink = if close && (hovered || down) { Color32::WHITE } else { FG };
    let stroke = Stroke::new(1.3_f32, ink);
    let center = rect.center();
    let line = |x1, y1, x2, y2| {
        ui.painter().line_segment(
            [center + egui::vec2(x1, y1), center + egui::vec2(x2, y2)],
            stroke,
        );
    };
    if close {
        line(-4.5, -4.5, 4.5, 4.5);
        line(-4.5, 4.5, 4.5, -4.5);
    } else {
        line(-5.0, 0.5, 5.0, 0.5);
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

/// Đường kẻ 1 px chạy hết chiều ngang: cấu trúc, không trang trí.
pub(crate) fn rule(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 1.0), egui::Sense::hover());
    ui.painter().line_segment(
        [rect.left_center(), rect.right_center()],
        Stroke::new(1.0_f32, HAIR),
    );
}

/// Đèn LED vuông 6x6 + nhãn trạng thái kỹ thuật.
pub(crate) fn status_line(ui: &mut egui::Ui, label: &str, color: Color32) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (dot, _) = ui.allocate_exact_size(egui::vec2(6.0, 6.0), egui::Sense::hover());
        ui.painter().rect_filled(dot, Rounding::same(1.0), color);
        ui.label(semi_text(label, 11.0).color(color));
    });
}

fn pipeline_header(ui: &mut egui::Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 26.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, 0.0, WELL);
    let col_proto = rect.left() + 170.0;
    let col_detail = rect.left() + 340.0;
    let font = FontId::new(11.0, semibold_family());
    p.text(egui::pos2(rect.left() + 14.0, rect.center().y), egui::Align2::LEFT_CENTER, "Thành phần", font.clone(), FG_MUTE);
    p.text(egui::pos2(col_proto, rect.center().y), egui::Align2::LEFT_CENTER, "Giao thức", font.clone(), FG_MUTE);
    p.text(egui::pos2(col_detail, rect.center().y), egui::Align2::LEFT_CENTER, "Chức năng", font.clone(), FG_MUTE);
    p.text(egui::pos2(rect.right() - 14.0, rect.center().y), egui::Align2::RIGHT_CENTER, "Trạng thái", font, FG_MUTE);
}

fn pipeline_row(ui: &mut egui::Ui, name: &str, proto: &str, detail: &str, active: bool) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 32.0), egui::Sense::hover());
    let p = ui.painter();
    let col = if active { GREEN } else { FG_MUTE };

    let led = egui::Rect::from_center_size(
        egui::pos2(rect.left() + 17.0, rect.center().y),
        egui::vec2(6.0, 6.0),
    );
    p.rect_filled(led, Rounding::same(1.0), col);

    p.text(
        egui::pos2(rect.left() + 30.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        name,
        FontId::new(12.0, semibold_family()),
        if active { FG } else { FG_DIM },
    );
    p.text(
        egui::pos2(rect.left() + 170.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        proto,
        FontId::new(11.5, egui::FontFamily::Monospace),
        FG_DIM,
    );
    p.text(
        egui::pos2(rect.left() + 340.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        detail,
        FontId::proportional(11.5),
        FG_DIM,
    );
    p.text(
        egui::pos2(rect.right() - 14.0, rect.center().y),
        egui::Align2::RIGHT_CENTER,
        if active { "ĐANG CHẠY" } else { "ĐÃ DỪNG" },
        FontId::new(11.0, semibold_family()),
        col,
    );
}

/// Tab thanh ngang chữ thuần: tab chọn tiệp màu BG với thanh báo 2px trên đỉnh.
fn page_tab(ui: &mut egui::Ui, selected: bool, label: &str, width: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(egui::vec2(width, 32.0), egui::Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, selected, label));
    let hovered = response.hovered();
    let fill = if selected {
        BG
    } else if hovered {
        PANEL
    } else {
        DECK
    };
    let fg = if selected || hovered { FG } else { FG_DIM };
    let p = ui.painter();
    p.rect_filled(rect, 0.0, fill);
    if selected {
        let top_bar = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), 2.0));
        p.rect_filled(top_bar, 0.0, ACCENT);
        p.line_segment([rect.left_top(), rect.left_bottom()], Stroke::new(1.0_f32, HAIR));
        p.line_segment([rect.right_top(), rect.right_bottom()], Stroke::new(1.0_f32, HAIR));
    } else {
        p.line_segment([rect.left_bottom(), rect.right_bottom()], Stroke::new(1.0_f32, HAIR));
        if response.has_focus() {
            p.rect_stroke(rect.shrink(1.0), 0.0, Stroke::new(1.0_f32, ACCENT));
        }
    }
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        if selected { FontId::new(12.5, semibold_family()) } else { FontId::proportional(12.5) },
        fg,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Nút bắt đầu / dừng dịch vụ: ACCENT_FILL cho thao tác chính, viền đỏ tiết chế cho dừng.
fn action_button(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    if color == RED {
        let stop_fg = Color32::from_rgb(0xf8, 0x71, 0x71);
        ui.add(
            egui::Button::new(semi_text(label, 12.0).color(stop_fg))
                .fill(PANEL_HI)
                .stroke(Stroke::new(1.0_f32, RED))
                .rounding(Rounding::same(RADIUS_CTRL))
                .min_size(egui::vec2(118.0, 30.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    } else {
        ui.add(
            egui::Button::new(semi_text(label, 12.0).color(Color32::WHITE))
                .fill(ACCENT_FILL)
                .stroke(Stroke::new(1.0_f32, ACCENT))
                .rounding(Rounding::same(RADIUS_CTRL))
                .min_size(egui::vec2(118.0, 30.0)),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .clicked()
    }
}

/// Nút phụ: nền trung tính, viền 1px HAIR.
fn ghost_button(ui: &mut egui::Ui, label: &str, enabled: bool) -> bool {
    ui.add_enabled(
        enabled,
        egui::Button::new(reg_text(label, 12.0).color(if enabled { FG } else { FG_MUTE }))
            .fill(if enabled { PANEL_HI } else { Color32::TRANSPARENT })
            .stroke(Stroke::new(1.0_f32, if enabled { HAIR_HI } else { HAIR }))
            .rounding(Rounding::same(RADIUS_CTRL))
            .min_size(egui::vec2(0.0, 28.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Nút công cụ chuẩn phần mềm Windows (thay cho liên kết gạch chân).
pub(crate) fn toolbar_button(ui: &mut egui::Ui, label: &str) -> bool {
    ui.add(
        egui::Button::new(reg_text(label, 12.0).color(FG))
            .fill(PANEL_HI)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .min_size(egui::vec2(0.0, 28.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Nút thêm dòng mới: dấu + gọn.
fn add_button(ui: &mut egui::Ui, label: &str) -> bool {
    ui.add(
        egui::Button::new(reg_text(label, 12.0).color(FG_DIM))
            .fill(PANEL_HI)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .min_size(egui::vec2(0.0, 26.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Nút "Xoá" nhỏ, viền gọn.
fn icon_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    let resp = ui.add(
        egui::Button::new(reg_text(label, 11.5).color(FG_MUTE))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0_f32, HAIR))
            .rounding(Rounding::same(RADIUS_CTRL))
            .min_size(egui::vec2(38.0, 24.0)),
    );
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    resp
}

/// Ghi chú cảnh báo hoặc lỗi: vạch màu 2px bên trái, khung 1px HAIR.
fn accent_note(ui: &mut egui::Ui, text: &str, accent: Color32) {
    let resp = egui::Frame::none()
        .fill(mix(WELL, accent, 0.08))
        .stroke(Stroke::new(1.0_f32, HAIR))
        .rounding(Rounding::same(RADIUS_CTRL))
        .inner_margin(egui::Margin::symmetric(14.0, 9.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(reg_text(text, 12.0).color(mix(accent, FG, 0.55)));
        })
        .response;
    let rect = resp.rect;
    ui.painter().rect_filled(
        egui::Rect::from_min_size(rect.left_top(), egui::vec2(2.0, rect.height())),
        0.0,
        accent,
    );
}

/// Ghi chú lỗi: vạch đỏ 2px bên trái, khung 1px HAIR.
fn error_note(ui: &mut egui::Ui, text: &str) {
    accent_note(ui, text, RED);
}

/// Ghi chú cảnh báo: vạch vàng hổ phách 2px bên trái, khung 1px HAIR.
fn warn_note(ui: &mut egui::Ui, text: &str) {
    accent_note(ui, text, AMBER);
}

/// Trộn hai màu theo tỉ lệ t (0 = a, 1 = b).
pub(crate) fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t) as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

fn fmt_stream_badge(rate: u32, ch: u32, tier: Option<u32>) -> String {
    let khz = if rate % 1000 == 0 {
        format!("{} kHz", rate / 1000)
    } else {
        format!("{:.1} kHz", rate as f32 / 1000.0)
    };
    match tier {
        Some(t) => format!("{khz} | {ch}ch | WASAPI T{t}"),
        None => format!("{khz} | {ch}ch"),
    }
}

fn toggle_chip_button(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let fill = if active {
        mix(WELL, ACCENT, 0.22)
    } else {
        PANEL_HI
    };
    let stroke = if active { ACCENT } else { HAIR };
    let text_col = if active { FG } else { FG_DIM };
    ui.add(
        egui::Button::new(reg_text(label, 11.5).color(text_col))
            .fill(fill)
            .stroke(Stroke::new(1.0_f32, stroke))
            .rounding(Rounding::same(RADIUS_CTRL))
            .min_size(egui::vec2(0.0, 24.0)),
    )
    .on_hover_cursor(egui::CursorIcon::PointingHand)
    .clicked()
}

/// Đồng hồ dBFS chuyên nghiệp (-60 đến 0 dB): thanh RMS + vạch Peak Hold + đèn báo CLIP.
fn db_meter_pro(
    ui: &mut egui::Ui,
    label: &str,
    rms_db: f32,
    held_db: f32,
    clipped: bool,
    active: bool,
) {
    const FLOOR: f32 = -60.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.add_sized(
            [28.0, 16.0],
            egui::Label::new(reg_text(label, 11.0).color(if active { FG_DIM } else { FG_MUTE })),
        );
        let width = (ui.available_width() - 128.0).max(80.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect(rect, Rounding::same(1.0), WELL, Stroke::new(1.0_f32, HAIR));

        let ratio = ((rms_db - FLOOR) / -FLOOR).clamp(0.0, 1.0);
        if ratio > 0.0 && rect.width() > 2.0 {
            let fill = egui::Rect::from_min_size(
                rect.min + egui::vec2(1.0, 1.0),
                egui::vec2(
                    ((rect.width() - 2.0) * ratio).max(0.0),
                    (rect.height() - 2.0).max(0.0),
                ),
            );
            let color = if !active {
                FG_MUTE
            } else if rms_db > -6.0 {
                RED
            } else if rms_db > -18.0 {
                AMBER
            } else {
                GREEN
            };
            p.rect_filled(fill, Rounding::same(1.0), color);
        }

        // Vạch chia mỗi 6 dB
        for i in 1..10 {
            let x = rect.left() + rect.width() * (i as f32 / 10.0);
            p.line_segment(
                [egui::pos2(x, rect.top() + 1.0), egui::pos2(x, rect.top() + 3.5)],
                Stroke::new(1.0_f32, HAIR_HI),
            );
        }

        // Peak Hold tick (1.2s)
        let hold_ratio = ((held_db - FLOOR) / -FLOOR).clamp(0.0, 1.0);
        if hold_ratio > 0.01 && rect.width() > 4.0 {
            let hx = (rect.left() + 1.0 + (rect.width() - 2.0) * hold_ratio)
                .clamp(rect.left() + 1.0, rect.right() - 2.0);
            let hold_col = if held_db >= -1.0 {
                RED
            } else if held_db >= -6.0 {
                AMBER
            } else {
                FG
            };
            p.line_segment(
                [egui::pos2(hx, rect.top() + 1.0), egui::pos2(hx, rect.bottom() - 1.0)],
                Stroke::new(2.0_f32, hold_col),
            );
        }

        let readout = if rms_db <= -89.5 {
            "-inf dB".to_string()
        } else {
            format!("{rms_db:.0} dB")
        };
        ui.add_sized(
            [46.0, 16.0],
            egui::Label::new(
                RichText::new(readout)
                    .size(10.5)
                    .monospace()
                    .color(if active { FG_DIM } else { FG_MUTE }),
            ),
        );

        let (clip_rect, _) = ui.allocate_exact_size(egui::vec2(34.0, 14.0), egui::Sense::hover());
        let clip_fill = if clipped { mix(WELL, RED, 0.25) } else { WELL };
        let clip_stroke = if clipped { RED } else { HAIR };
        let clip_fg = if clipped {
            RED
        } else {
            mix(FG_MUTE, WELL, 0.30)
        };
        let clip_p = ui.painter();
        clip_p.rect(
            clip_rect,
            Rounding::same(2.0),
            clip_fill,
            Stroke::new(1.0_f32, clip_stroke),
        );
        clip_p.text(
            clip_rect.center(),
            egui::Align2::CENTER_CENTER,
            "CLIP",
            FontId::new(9.0, semibold_family()),
            clip_fg,
        );
    });
}

fn denoise_strip(
    ui: &mut egui::Ui,
    nr_db: f32,
    lsnr_db: f32,
    gate_open: bool,
    model_state: u32,
    bypass: bool,
    active: bool,
) {
    egui::Frame::none()
        .fill(WELL)
        .stroke(Stroke::new(1.0_f32, HAIR))
        .rounding(Rounding::same(2.0))
        .inner_margin(egui::Margin::symmetric(8.0, 4.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (left_text, left_col) = if !active {
                    ("Lọc ồn: chờ tín hiệu".to_string(), FG_MUTE)
                } else if bypass {
                    ("Đang bỏ lọc (Gốc)".to_string(), AMBER)
                } else if model_state == 0 {
                    ("Đang nạp AI...".to_string(), AMBER)
                } else if model_state == 2 {
                    ("Passthrough (lỗi model)".to_string(), AMBER)
                } else {
                    (format!("Lọc ồn: -{nr_db:.1} dB"), ACCENT)
                };
                ui.label(RichText::new(left_text).size(10.5).monospace().color(left_col));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let snr_str = if active {
                        format!("SNR: {lsnr_db:.0} dB")
                    } else {
                        "SNR: --".into()
                    };
                    ui.label(RichText::new(snr_str).size(10.5).monospace().color(FG_DIM));
                    ui.label(reg_text("|", 10.5).color(HAIR_HI));
                    let (gate_lbl, gate_col) = if !active {
                        ("CỔNG: --", FG_MUTE)
                    } else if gate_open {
                        ("CỔNG: MỞ", GREEN)
                    } else {
                        ("CỔNG: ĐÓNG", FG_MUTE)
                    };
                    ui.label(RichText::new(gate_lbl).size(10.0).color(gate_col));
                });
            });
        });
}

fn draw_record_progress(ui: &mut egui::Ui, progress: f32, rms_db: f32) {
    let pct = progress.clamp(0.0, 1.0);
    let secs = pct * 5.0;
    ui.horizontal(|ui| {
        let width = (ui.available_width() - 96.0).max(80.0);
        let (rect, _) = ui.allocate_exact_size(egui::vec2(width, 10.0), egui::Sense::hover());
        let p = ui.painter();
        p.rect(rect, Rounding::same(1.0), WELL, Stroke::new(1.0_f32, HAIR));
        if pct > 0.0 && rect.width() > 2.0 {
            let fill = egui::Rect::from_min_size(
                rect.min + egui::vec2(1.0, 1.0),
                egui::vec2((rect.width() - 2.0) * pct, (rect.height() - 2.0).max(0.0)),
            );
            p.rect_filled(fill, Rounding::same(1.0), ACCENT);
        }
        ui.label(
            RichText::new(format!("{secs:.1}/5.0s | {rms_db:.0} dB"))
                .size(10.5)
                .monospace()
                .color(FG_DIM),
        );
    });
}

fn draw_waveform_compare(
    ui: &mut egui::Ui,
    raw_env: &[f32; WAVEFORM_BINS],
    clean_env: &[f32; WAVEFORM_BINS],
    playhead: Option<f32>,
) {
    let w = ui.available_width().max(120.0);
    let h = 44.0_f32;
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, h), egui::Sense::hover());
    let p = ui.painter();
    p.rect(rect, Rounding::same(2.0), WELL, Stroke::new(1.0_f32, HAIR));
    let cy = rect.center().y;
    p.line_segment(
        [egui::pos2(rect.left() + 2.0, cy), egui::pos2(rect.right() - 2.0, cy)],
        Stroke::new(1.0_f32, HAIR),
    );
    let inner_w = (rect.width() - 6.0).max(1.0);
    let max_half = (h * 0.5 - 4.0).max(2.0);
    let step = inner_w / WAVEFORM_BINS as f32;
    let bar_w = (step - 1.0).max(1.0);
    let raw_col = mix(FG_MUTE, WELL, 0.35);
    let clean_col = mix(ACCENT, GREEN, 0.25);

    for i in 0..WAVEFORM_BINS {
        let x = rect.left() + 3.0 + i as f32 * step;
        let raw_amp = (raw_env[i].max(0.0).sqrt() * 2.1).clamp(0.0, 1.0);
        let raw_hh = (raw_amp * max_half).max(1.0);
        p.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x, cy - raw_hh),
                egui::pos2(x + bar_w, cy + raw_hh),
            ),
            0.0,
            raw_col,
        );
        let clean_amp = (clean_env[i].max(0.0).sqrt() * 2.1).clamp(0.0, 1.0);
        if clean_amp > 0.005 {
            let clean_hh = (clean_amp * max_half).max(1.0);
            p.rect_filled(
                egui::Rect::from_min_max(
                    egui::pos2(x, cy - clean_hh),
                    egui::pos2(x + bar_w, cy + clean_hh),
                ),
                0.0,
                clean_col,
            );
        }
    }

    if let Some(pos) = playhead {
        let px = rect.left() + 3.0 + inner_w * pos.clamp(0.0, 1.0);
        p.line_segment(
            [egui::pos2(px, rect.top() + 2.0), egui::pos2(px, rect.bottom() - 2.0)],
            Stroke::new(1.5_f32, FG),
        );
    }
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
            [82.0, 28.0],
            egui::Label::new(reg_text(label, 11.5).color(FG_DIM)),
        );
        let shown = if value.is_empty() {
            "(không dùng)"
        } else {
            value.as_str()
        };
        let width = (ui.available_width() - 52.0).clamp(120.0, 320.0);
        egui::ComboBox::from_id_salt(id)
            .width(width)
            .truncate()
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
        self.frame_count = self.frame_count.saturating_add(1);
        if std::env::var("TRUONGPHAT_FRAMELOG").is_ok() && self.frame_count % 60 == 0 {
            crate::elevate::log(&format!(
                "frame: {} trong {:.1}s (hidden={})",
                self.frame_count,
                self.t0.elapsed().as_secs_f32(),
                self.hidden
            ));
        }
        if self.start_minimized_pending && self.frame_count >= 2 {
            self.start_minimized_pending = false;
            self.hidden = crate::tray::minimize_to_tray();
        }
        self.handle_shell(ctx);
        if self.exit_requested { return; }
        self.poll_audio_start();
        if self.page != Page::Audio {
            self.stop_mic_probe();
        }
        if !self.hidden {
            resize_window_edges(ctx);
        }
        self.watch_engine();
        self.pump_jobs();
        // Tự bật engine ngay khi mở app (không cần bấm BẬT).
        if self.auto_on_pending && !self.busy && self.session.is_none() {
            self.auto_on_pending = false;
            self.say("Tự bật engine…", MsgKind::Warn);
            self.start();
        }
        if self.upd_retry_at.is_some_and(|t| Instant::now() >= t) {
            self.upd_retry_at = None;
            self.check_updates(false);
        } else if self.available_update.is_none()
            && self.update_ready.is_none()
            && self.last_upd_check.elapsed() > Duration::from_secs(30 * 60)
        {
            self.check_updates(false);
        }
        self.maybe_open_promo();
        self.maybe_start_steam();

        if self.page != Page::Fan {
            if let Some(fan) = &mut self.fan {
                fan.poll_background();
            }
        }

        // Hook chụp ảnh giao diện tự động qua TRUONGPHAT_SCREENSHOT=<path.bmp>.
        if let Some(ref out_path) = self.screenshot_out {
            let captured = ctx.input(|i| {
                i.events.iter().find_map(|ev| {
                    if let egui::Event::Screenshot { image, .. } = ev {
                        Some(std::sync::Arc::clone(image))
                    } else {
                        None
                    }
                })
            });
            if let Some(img) = captured {
                if let Err(e) = write_bmp(out_path, &img) {
                    crate::elevate::log(&format!("screenshot error: {e}"));
                } else {
                    crate::elevate::log(&format!("screenshot saved: {}", out_path.display()));
                }
                self.screenshot_out = None;
                self.quit(ctx);
                return;
            }
        }

        if self.hidden {
            self.stop_mic_probe();
            // Nằm trong khay: vẫn đánh thức rất chậm để đọc lệnh khay, nhưng
            // cửa sổ đã bị ẩn bằng Win32 nên gần như không tốn CPU.
            ctx.request_repaint_after(Duration::from_millis(1200));
        } else if self.screenshot_out.is_some() {
            ctx.request_repaint_after(Duration::from_millis(25));
        } else if self.page == Page::Audio
            || self.mic_input_probe.is_some()
            || self.voice_test_job.is_some()
            || self.voice_test_player.is_some()
            || self.voice_reprocess_job.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(33));
        } else if self.dl_rx.is_some() {
            ctx.request_repaint_after(Duration::from_millis(120));
        } else if self.is_on()
            || self.busy
            || self.upd_rx.is_some()
            || self.mic_start_rx.is_some()
            || self.speaker_start_rx.is_some()
            || self.mic_router.is_some()
            || self.speaker_splitter.is_some()
            || self.fan.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(400));
        } else {
            // Khi rảnh vẫn đánh thức CHẬM (0,7 s) để đọc lệnh từ icon khay.
            ctx.request_repaint_after(Duration::from_millis(700));
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(BG))
            .show(ctx, |ui| {
                let panel_top = ui.cursor().top();
                ui.spacing_mut().item_spacing.y = 0.0;
                self.draw_header(ui);

                let body_top = ui.cursor().top();
                let scroll_id = match self.page {
                    Page::Audio => "page-audio",
                    Page::Fan => "page-fan",
                    Page::Steam => "page-dpi",
                };
                let body = egui::Frame::none()
                    .inner_margin(egui::Margin::symmetric(PAD, 10.0))
                    .show(ui, |ui| {
                        let mut scroller = egui::ScrollArea::vertical()
                            .id_salt(scroll_id)
                            .auto_shrink([false, false])
                            .scroll_bar_visibility(
                                egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                            );
                        if let Some(off) = self.debug_scroll {
                            scroller = scroller.vertical_scroll_offset(off);
                        }
                        let scroll_out = scroller.show(ui, |ui| {
                            let width = ui.available_width().min(1040.0);
                            let slack = ((ui.available_width() - width) * 0.5).max(0.0);
                            let mut body_h = 0.0_f32;
                            ui.horizontal(|ui| {
                                if slack > 0.0 {
                                    ui.add_space(slack);
                                }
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
                                    ui.add_space(12.0);
                                    body_h = ui.min_rect().bottom() - top;
                                });
                            });
                            body_h
                        });
                        scroll_out.inner
                    })
                    .inner;

                paint_background(ui);

                // Cửa sổ tự cao theo nội dung khi đổi tab hoặc nội dung không còn vừa.
                let needed = (body_top - panel_top) + body + 24.0;
                let (win_size, screen_h, outer_pos) = ctx.input(|i| {
                    let vp = i.viewport();
                    let size = vp.inner_rect.map(|r| r.size()).unwrap_or_else(|| {
                        egui::vec2(i.screen_rect().width(), i.screen_rect().height())
                    });
                    let screen = vp
                        .monitor_size
                        .map(|m| m.y)
                        .unwrap_or_else(|| i.screen_rect().height());
                    let pos = vp.outer_rect.map(|r| r.min);
                    (size, screen, pos)
                });
                let max_h = (screen_h.max(600.0) - 104.0).clamp(480.0, 900.0);
                let target = needed.clamp(520.0, max_h);
                let want = self.fit_pending || target > win_size.y + 4.0;
                if want && (target - win_size.y).abs() > 6.0 {
                    self.fit_pending = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                        win_size.x, target,
                    )));
                    if let Some(pos) = outer_pos {
                        let max_bottom = screen_h.max(600.0) - 56.0;
                        if pos.y + target > max_bottom {
                            let new_y = (max_bottom - target).max(12.0);
                            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(
                                egui::pos2(pos.x.max(0.0), new_y),
                            ));
                        }
                    }
                } else if self.fit_pending {
                    self.fit_pending = false;
                }
            });

        let fan_ready = self.page != Page::Fan
            || self.fan.as_ref().is_some_and(|f| f.is_settled_for_capture())
            || self.t0.elapsed() >= Duration::from_millis(4000);
        if self.screenshot_out.is_some()
            && !self.screenshot_requested
            && !self.fit_pending
            && self.frame_count >= 12
            && fan_ready
        {
            self.screenshot_requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot);
        }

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
                    .rounding(Rounding::same(RADIUS_MODAL))
                    .inner_margin(egui::Margin::symmetric(18.0, 16.0))
                    .shadow(egui::epaint::Shadow {
                        offset: egui::vec2(0.0, 6.0),
                        blur: 14.0,
                        spread: 0.0,
                        color: Color32::from_black_alpha(150),
                    }),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(semi_text("Kiểm tra kết nối Steam", 14.0).color(FG));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ghost_button(ui, "Đóng", true) {
                            close = true;
                        }
                    });
                });
                ui.add_space(10.0);
                rule(ui);
                ui.add_space(12.0);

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
                                    "Tổng: {total} | Thời gian: {seconds:.1}s | Lõi: {core_ok}/{core_total}"
                                ),
                                11.0,
                            )
                            .color(FG_MUTE),
                        );
                    });
                });

                if !fails.is_empty() {
                    ui.add_space(12.0);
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
                                        format!("{}: {}", state_label(*state), detail),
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

/// Cau hinh egui: giao dien graphite trung tinh, font Be Vietnam Pro nhung san trong EXE.
pub fn setup(ctx: &egui::Context) {
    load_fonts(ctx);
    ctx.set_theme(egui::Theme::Dark);

    let mut visuals = egui::Visuals::dark();
    visuals.dark_mode = true;
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.window_rounding = Rounding::same(RADIUS_MODAL);
    visuals.menu_rounding = Rounding::same(RADIUS_MODAL);
    visuals.extreme_bg_color = WELL;
    visuals.faint_bg_color = PANEL_HI;
    visuals.override_text_color = Some(FG);
    visuals.hyperlink_color = ACCENT;
    visuals.slider_trailing_fill = true;
    visuals.handle_shape = egui::style::HandleShape::Rect { aspect_ratio: 0.55 };
    visuals.selection.bg_fill = ACCENT_FILL;
    visuals.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);

    // Không viền phát sáng: cấu trúc kỹ thuật dùng đường kẻ 1 px và góc bo 3 px.
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.weak_bg_fill = PANEL;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, HAIR);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, FG_DIM);
    visuals.widgets.noninteractive.rounding = Rounding::same(RADIUS_CTRL);
    visuals.widgets.noninteractive.expansion = 0.0;

    visuals.widgets.inactive.bg_fill = HAIR;
    visuals.widgets.inactive.weak_bg_fill = PANEL_HI;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, HAIR_HI);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, FG);
    visuals.widgets.inactive.rounding = Rounding::same(RADIUS_CTRL);
    visuals.widgets.inactive.expansion = 0.0;

    visuals.widgets.hovered.bg_fill = HAIR_HI;
    visuals.widgets.hovered.weak_bg_fill = CONTROL_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.rounding = Rounding::same(RADIUS_CTRL);
    visuals.widgets.hovered.expansion = 0.0;

    visuals.widgets.active.bg_fill = ACCENT_FILL;
    visuals.widgets.active.weak_bg_fill = ACCENT_FILL;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.rounding = Rounding::same(RADIUS_CTRL);
    visuals.widgets.active.expansion = 0.0;

    visuals.widgets.open.bg_fill = PANEL_HI;
    visuals.widgets.open.weak_bg_fill = PANEL_HI;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, HAIR_HI);
    visuals.widgets.open.fg_stroke = Stroke::new(1.0_f32, FG);
    visuals.widgets.open.rounding = Rounding::same(RADIUS_CTRL);

    visuals.popup_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 4.0),
        blur: 12.0,
        spread: 0.0,
        color: Color32::from_black_alpha(130),
    };
    visuals.window_shadow = visuals.popup_shadow;

    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.spacing.item_spacing = egui::vec2(8.0, 7.0);
        style.spacing.button_padding = egui::vec2(11.0, 5.0);
        style.spacing.interact_size.y = 26.0;
        style.spacing.combo_width = 300.0;
        style.spacing.scroll.bar_width = 6.0;
        style.spacing.scroll.floating = true;
        style.spacing.scroll.foreground_color = false;
        style
            .text_styles
            .insert(egui::TextStyle::Heading, FontId::new(16.0, semibold_family()));
        style
            .text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(12.5));
        style
            .text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(12.5));
        style
            .text_styles
            .insert(egui::TextStyle::Small, FontId::proportional(11.0));
    });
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

    let fallback = fonts
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();

    let proportional = fonts.families.entry(FontFamily::Proportional).or_default();
    proportional.insert(0, "vn".to_owned());

    let monospace = fonts.families.entry(FontFamily::Monospace).or_default();
    monospace.push("vn".to_owned());

    let mut sb_list = vec!["vn-semibold".to_owned(), "vn".to_owned()];
    for f in fallback {
        sb_list.push(f);
    }
    fonts.families.insert(semibold_family(), sb_list);

    ctx.set_fonts(fonts);
}

/// Icon cửa sổ: nền graphite tối viền xanh thép, chữ TP trắng nét sắc.
pub fn window_icon() -> egui::IconData {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let i = (y * size + x) * 4;
            let corner = (x < 3 || x >= size - 3) && (y < 3 || y >= size - 3);
            if corner {
                rgba[i + 3] = 0;
                continue;
            }
            let border = x < 3 || x >= size - 3 || y < 3 || y >= size - 3;
            let px = if border {
                [ACCENT_FILL.r(), ACCENT_FILL.g(), ACCENT_FILL.b(), 255]
            } else {
                [BG.r(), BG.g(), BG.b(), 255]
            };
            rgba[i..i + 4].copy_from_slice(&px);
        }
    }
    let ink = [FG.r(), FG.g(), FG.b(), 255];
    let put = |rgba: &mut Vec<u8>, x: usize, y: usize| {
        if x < size && y < size {
            let i = (y * size + x) * 4;
            rgba[i..i + 4].copy_from_slice(&ink);
        }
    };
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

/// Kiểm tra xem có ứng dụng/game toàn màn hình hoặc borderless-fullscreen của tiến trình khác đang foreground không.
#[cfg(windows)]
fn is_fullscreen_app_active() -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetDesktopWindow, GetForegroundWindow, GetShellWindow, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    };

    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null()
            || hwnd == GetDesktopWindow()
            || hwnd == GetShellWindow()
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(hwnd, &mut r).is_err() {
            return false;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(mon, &mut mi).as_bool() {
            return false;
        }
        let m = mi.rcMonitor;
        r.left <= m.left + 1
            && r.top <= m.top + 1
            && r.right >= m.right - 1
            && r.bottom >= m.bottom - 1
    }
}

#[cfg(not(windows))]
fn is_fullscreen_app_active() -> bool {
    false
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

/// Ghi ColorImage ra file BMP 24-bit khong nen de kiem tra giao dien tu dong.
fn write_bmp(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let w = image.width();
    let h = image.height();
    let row_stride = (w * 3 + 3) & !3;
    let pixel_bytes = row_stride * h;
    let file_size = 54 + pixel_bytes;

    let mut buf = Vec::with_capacity(file_size);
    buf.extend_from_slice(b"BM");
    buf.extend_from_slice(&(file_size as u32).to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&54u32.to_le_bytes());
    buf.extend_from_slice(&40u32.to_le_bytes());
    buf.extend_from_slice(&(w as i32).to_le_bytes());
    buf.extend_from_slice(&(h as i32).to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&24u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    buf.extend_from_slice(&2835u32.to_le_bytes());
    buf.extend_from_slice(&2835u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());

    let pad = row_stride - w * 3;
    for y in (0..h).rev() {
        for x in 0..w {
            let c = image.pixels[y * w + x];
            buf.push(c.b());
            buf.push(c.g());
            buf.push(c.r());
        }
        buf.extend(std::iter::repeat(0u8).take(pad));
    }
    let mut f = std::fs::File::create(path)?;
    f.write_all(&buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anti_ai_visual_contract() {
        for c in [
            DECK,
            WELL,
            BG,
            PANEL,
            PANEL_HI,
            CONTROL_HOVER,
            HAIR,
            HAIR_HI,
            FG,
            FG_DIM,
            FG_MUTE,
        ] {
            let diff = (c.r() as i16 - c.b() as i16).abs();
            assert!(diff <= 6, "neutral surface {:?} has blue/warm cast (|R-B|={diff})", c);
        }
        assert!(RADIUS_CTRL <= 4.0);
        assert!(RADIUS_MODAL <= 4.0);

        let ctx = egui::Context::default();
        setup(&ctx);
        for theme in [egui::Theme::Dark, egui::Theme::Light] {
            let style = ctx.style_of(theme);
            assert!(style.visuals.dark_mode);
            assert_eq!(style.visuals.panel_fill, BG);
            assert_eq!(style.visuals.widgets.inactive.weak_bg_fill, PANEL_HI);
            assert!(style.visuals.window_rounding.nw <= 4.0);
            assert!(style.visuals.widgets.inactive.rounding.nw <= 4.0);
            assert!(style.visuals.widgets.active.rounding.nw <= 4.0);
        }
        let icon = window_icon();
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
    }

    #[test]
    fn resolve_device_avoids_vb_cable_and_rebinds_pnp() {
        let outputs = vec![
            "CABLE Input (VB-Audio Virtual Cable)".to_string(),
            "Speakers (Realtek High Definition Audio)".to_string(),
        ];
        assert_eq!(
            resolve_device(
                "",
                "CABLE Input (VB-Audio Virtual Cable)",
                &outputs,
                crate::cable::destination,
            ),
            "Speakers (Realtek High Definition Audio)"
        );

        let inputs = vec![
            "CABLE Output (VB-Audio Virtual Cable)".to_string(),
            "Microphone (2- UGREEN USB MIC-CM769)".to_string(),
        ];
        assert_eq!(
            resolve_device(
                "",
                "CABLE Output (VB-Audio Virtual Cable)",
                &inputs,
                crate::cable::source,
            ),
            "Microphone (2- UGREEN USB MIC-CM769)"
        );
        assert_eq!(
            resolve_device(
                "Microphone (UGREEN USB MIC-CM769)",
                "CABLE Output (VB-Audio Virtual Cable)",
                &inputs,
                crate::cable::source,
            ),
            "Microphone (2- UGREEN USB MIC-CM769)"
        );

        let cable_only = vec!["CABLE Input (VB-Audio Virtual Cable)".to_string()];
        assert_eq!(
            resolve_device(
                "",
                "CABLE Input (VB-Audio Virtual Cable)",
                &cable_only,
                crate::cable::destination,
            ),
            "CABLE Input (VB-Audio Virtual Cable)"
        );
        assert_eq!(
            resolve_device("", "Any", &[], crate::cable::destination),
            ""
        );
    }

    #[test]
    fn rebind_audio_settings_and_output_lists() {
        let inputs = vec![
            "CABLE Output (2- VB-Audio Virtual Cable)".to_string(),
            "Microphone (2- UGREEN USB MIC-CM769)".to_string(),
        ];
        let outputs = vec![
            "CABLE Input (2- VB-Audio Virtual Cable)".to_string(),
            "Speakers (2- Realtek High Definition Audio)".to_string(),
        ];
        let mut settings = AudioSettings {
            microphone: "Microphone (UGREEN USB MIC-CM769)".into(),
            mic_outputs: vec![
                "CABLE Input (VB-Audio Virtual Cable)".into(),
                "Missing Output".into(),
                String::new(),
            ],
            speaker_source: "Speakers (Realtek High Definition Audio)".into(),
            speaker_outputs: vec![
                "Speakers (Realtek High Definition Audio)".into(),
                "Unplugged HDMI".into(),
            ],
            ..AudioSettings::default()
        };

        assert!(rebind_audio_settings(
            &mut settings,
            &inputs,
            &outputs,
            "CABLE Output (2- VB-Audio Virtual Cable)",
            "CABLE Input (2- VB-Audio Virtual Cable)",
        ));
        assert_eq!(
            settings.microphone,
            "Microphone (2- UGREEN USB MIC-CM769)"
        );
        assert_eq!(
            settings.speaker_source,
            "Speakers (2- Realtek High Definition Audio)"
        );
        assert_eq!(
            settings.mic_outputs,
            vec![
                "CABLE Input (2- VB-Audio Virtual Cable)".to_string(),
                String::new(),
            ]
        );
        assert_eq!(
            settings.speaker_outputs,
            vec!["Speakers (2- Realtek High Definition Audio)".to_string()]
        );
    }

    #[test]
    fn bidirectional_loop_guards_catch_pnp_aliases() {
        assert!(!same_audio_device("", ""));
        assert!(same_audio_device(
            "Speakers (Realtek)",
            "Speakers (2- Realtek)"
        ));
        assert!(!same_audio_device(
            "CABLE Input (VB-Audio Virtual Cable)",
            "CABLE Output (VB-Audio Virtual Cable)"
        ));

        assert!(routes_collide(
            "Microphone (UGREEN)",
            &["Speakers (2- Realtek)".into()],
            "Speakers (Realtek)",
            &["HDMI Capture".into()],
        ));
        assert!(routes_collide(
            "Microphone (UGREEN)",
            &["Headphones (HyperX)".into()],
            "Speakers (Realtek)",
            &["Headphones (2- HyperX)".into()],
        ));
        assert!(routes_collide(
            "Line 1 (Virtual)",
            &["Headphones (HyperX)".into()],
            "Speakers (Realtek)",
            &["Line 1 (2- Virtual)".into()],
        ));
        assert!(routes_collide(
            "CABLE Output (2- VB-Audio Virtual Cable)",
            &["Headphones (HyperX)".into()],
            "Speakers (Realtek)",
            &["CABLE Input (VB-Audio Virtual Cable)".into()],
        ));
        assert!(!routes_collide(
            "Microphone (UGREEN)",
            &["CABLE Input (VB-Audio Virtual Cable)".into()],
            "Speakers (Realtek)",
            &["HDMI Capture".into()],
        ));
    }
}
