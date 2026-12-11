//! Giao dien egui — giu phong cach toi cua ban Python.

use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;
use egui::{Color32, FontId, RichText, Rounding, Stroke};

use crate::audio::{self, AudioMeters, AudioSettings, MicPreset, MicRouter};
use crate::audio_speaker::Splitter as SpeakerSplitter;
use crate::domains::{self, Report};
use crate::session::Session;
use crate::tray::{Tray, TrayEvent};
use crate::updater;
use crate::voice_test::{CaptureJob, TestPlayer, VoiceTake};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

// "Night studio" palette: deep slate canvas, lifted cards, blue-violet accent.
const BG: Color32 = Color32::from_rgb(0x0b, 0x10, 0x18);
const BG_TOP: Color32 = Color32::from_rgb(0x14, 0x1b, 0x2a);
const CARD: Color32 = Color32::from_rgb(0x16, 0x1d, 0x2b);
const CARD_HI: Color32 = Color32::from_rgb(0x1d, 0x26, 0x37);
const BORDER: Color32 = Color32::from_rgb(0x2a, 0x35, 0x48);
const FG: Color32 = Color32::from_rgb(0xea, 0xee, 0xf6);
const FG_DIM: Color32 = Color32::from_rgb(0x8b, 0x98, 0xad);
const GREEN: Color32 = Color32::from_rgb(0x22, 0xc5, 0x5e);
const GREEN_D: Color32 = Color32::from_rgb(0x15, 0x80, 0x3d);
const RED: Color32 = Color32::from_rgb(0xf0, 0x55, 0x55);
const RED_D: Color32 = Color32::from_rgb(0xb0, 0x23, 0x23);
const AMBER: Color32 = Color32::from_rgb(0xfb, 0xbf, 0x24);
const CYAN: Color32 = Color32::from_rgb(0x38, 0xbd, 0xf8);
const ACCENT: Color32 = Color32::from_rgb(0x60, 0x8c, 0xfa);
const ACCENT_DEEP: Color32 = Color32::from_rgb(0x3b, 0x55, 0xd8);

enum MsgKind {
    Dim,
    Ok,
    Warn,
    Err,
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
    tool_window_done: bool,
    /// Trang đang mở: DPI hoặc Âm thanh.
    audio_page: bool,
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
            tool_window_done: false,
            audio_page: false,
            audio_settings,
            audio_inputs,
            audio_outputs,
            mic_router: None,
            speaker_splitter: None,
            mic_start_rx: None,
            speaker_start_rx: None,
            audio_meters: None,
            audio_status: "Âm thanh chưa chạy".into(),
            audio_error: String::new(),
            voice_test_job: None,
            voice_test_take: None,
            voice_test_player: None,
            voice_test_raw: true,
            voice_test_status: "Chưa có bản thu thử".into(),
        };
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

    /// Xử lý icon khay + đóng/thu nhỏ cửa sổ.
    ///
    /// QUY ƯỚC: bấm X hoặc thu nhỏ KHÔNG thoát app — cửa sổ ẩn xuống khay,
    /// engine vẫn chạy (Steam vẫn vào được). Thoát thật chỉ qua menu khay →
    /// "Thoát".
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
                    self.exit_requested = true;
                    if let Some(s) = self.session.take() {
                        s.stop();
                    }
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                    return;
                }
            }
        }

        // Bấm X -> thu nhỏ xuống khay, không thoát.
        if ctx.input(|i| i.viewport().close_requested()) && !self.exit_requested && !self.hidden {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            crate::tray::minimize_to_tray();
            self.hidden = true;
            self.say(
                "Đã thu nhỏ xuống khay — chuột phải icon để mở lại.",
                MsgKind::Dim,
            );
        }

        // Thu nhỏ -> xuống khay (thực chất là giữ thu nhỏ + bỏ nút taskbar).
        if !self.hidden
            && ctx.input(|i| i.viewport().minimized).unwrap_or(false)
            && std::env::var("TRUONGPHAT_MINHIDE").ok().as_deref() != Some("0")
        {
            crate::tray::minimize_to_tray();
            self.hidden = true;
        }

        // Bỏ nút taskbar (chỉ icon khay). Gọi lại nếu winit lỡ reset style.
        if !self.hidden {
            crate::tray::ensure_tool_window();
        }
        let _ = self.tool_window_done;

        let tip = if self.busy {
            "TRUONGPHATDPI — đang xử lý"
        } else if self.is_on() {
            "TRUONGPHATDPI — ĐANG BẬT (Steam vào được)"
        } else {
            "TRUONGPHATDPI — đang tắt"
        };
        crate::tray::set_tip(tip);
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
                    Err(e) => crate::elevate::log(&format!("updater: check loi: {e}")),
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
                    Err(e) => self.say(format!("Tải bản mới lỗi: {e}"), MsgKind::Warn),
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

    /// Brand row, segmented tabs and the always-available tray action.
    fn draw_header(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let (mark, _) = ui.allocate_exact_size(egui::vec2(34.0, 34.0), egui::Sense::hover());
            paint_mark(ui.painter(), mark);
            ui.add_space(6.0);
            ui.vertical(|ui| {
                ui.label(RichText::new("TRUONGPHATDPI").size(15.5).strong().color(FG));
                ui.label(
                    RichText::new("Bộ công cụ mạng & âm thanh")
                        .size(10.5)
                        .color(FG_DIM),
                );
            });
            // No in-app window buttons: the standard title bar has – and X,
            // and both collapse the window to the tray (see handle_shell).
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("v{}  ·  X = xuống khay", env!("CARGO_PKG_VERSION")))
                        .size(10.0)
                        .color(FG_DIM),
                );
            });
        });
        ui.add_space(12.0);
        ui.horizontal(|ui| {
            if pill_tab(ui, !self.audio_page, "Gỡ chặn DPI").clicked() {
                self.audio_page = false;
            }
            if pill_tab(ui, self.audio_page, "Âm thanh").clicked() {
                self.audio_page = true;
            }
        });
    }

    /// Page one: the DPI toggle, status and feedback, now in a lifted card.
    fn draw_dpi_page(&mut self, ui: &mut egui::Ui) {
        let mut go_audio = false;
        ui_card(ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.add_space(6.0);
                ui.label(
                    RichText::new("Gỡ chặn DPI cho Steam")
                        .size(19.0)
                        .strong()
                        .color(FG),
                );
                ui.label(
                    RichText::new("Bật là Steam vào được — không cần chỉnh gì thêm.")
                        .size(11.5)
                        .color(FG_DIM),
                );
                ui.add_space(16.0);
                self.dot(ui);
                ui.add_space(6.0);

                let (status, scol) = if self.busy {
                    ("Đang xử lý…", AMBER)
                } else if self.is_on() {
                    ("Đang bật", GREEN)
                } else {
                    ("Đang tắt", FG_DIM)
                };
                egui::Frame::none()
                    .fill(scol.gamma_multiply(0.12))
                    .stroke(Stroke::new(1.0_f32, scol.gamma_multiply(0.35)))
                    .rounding(Rounding::same(20.0))
                    .inner_margin(egui::Margin::symmetric(14.0, 6.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new(status).size(12.5).strong().color(scol));
                    });

                ui.add_space(16.0);
                self.big_button(ui);
                ui.add_space(16.0);

                let mc = self.msg_color();
                let msg = if self.check_rx.is_some() {
                    "Đang kiểm tra…".to_string()
                } else {
                    self.msg.clone()
                };
                ui.label(RichText::new(msg).size(11.5).color(mc));
                ui.add_space(4.0);
                if self.is_on() {
                    ui.label(
                        RichText::new("Mẹo: bấm TẮT trước khi tắt máy, chạy lại app rồi mới BẬT.")
                            .size(10.0)
                            .color(FG_DIM),
                    );
                }
                // Extra entry point so the audio tools are never hidden behind
                // a tab that is hard to hit; also sets the section's purpose.
                ui.add_space(10.0);
                if ui
                    .button("Mở công cụ Âm thanh (mic + loa)  →")
                    .on_hover_text("Khử ồn mic, chia loa, thử mic 5 giây")
                    .clicked()
                {
                    go_audio = true;
                }
                ui.add_space(6.0);
            });
        });
        if go_audio {
            self.audio_page = true;
        }
    }

    fn big_button(&mut self, ui: &mut egui::Ui) {
        let on = self.is_on();
        let (fill, fill_dark, label) = if self.busy {
            (CARD, CARD, "...")
        } else if on {
            (RED, RED_D, "TẮT")
        } else {
            (GREEN, GREEN_D, "BẬT")
        };

        // Keyboard/accessibility: Space/Enter must toggle like a click.
        let size = egui::vec2(280.0, 78.0);
        let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
        if resp.has_focus()
            && ui.input(|input| {
                input.key_pressed(egui::Key::Space) || input.key_pressed(egui::Key::Enter)
            })
        {
            resp.mark_changed();
        }
        if resp.has_focus() {
            ui.painter().rect_stroke(
                rect.expand(3.0),
                Rounding::same(23.0),
                Stroke::new(2.0_f32, ACCENT),
            );
        }

        let painter = ui.painter();
        let lift = if resp.hovered() && !self.busy {
            2.0
        } else {
            0.0
        };
        let rect = rect.translate(egui::vec2(0.0, -lift));
        // Soft drop shadow, then a 2-tone body so it reads as a lit button.
        painter.rect_filled(
            rect.translate(egui::vec2(0.0, 6.0)).expand(1.0),
            Rounding::same(20.0),
            Color32::from_black_alpha(70),
        );
        painter.rect_filled(rect, Rounding::same(20.0), fill_dark);
        let top = egui::Rect::from_min_max(
            rect.min,
            egui::pos2(rect.max.x, rect.min.y + rect.height() * 0.66),
        );
        painter.rect_filled(top, Rounding::same(20.0), fill);
        painter.rect_stroke(
            rect,
            Rounding::same(20.0),
            Stroke::new(1.0_f32, Color32::from_white_alpha(if on { 40 } else { 90 })),
        );

        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            label,
            FontId::proportional(23.0),
            if on {
                Color32::WHITE
            } else {
                Color32::from_rgb(4, 20, 10)
            },
        );

        if resp.clicked() || (resp.has_focus() && resp.changed()) {
            if on {
                self.stop();
            } else {
                self.start();
            }
        }
        if resp.hovered() && !self.busy {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
    }

    fn dot(&self, ui: &mut egui::Ui) {
        let t = self.t0.elapsed().as_secs_f32();
        let pulse = if self.is_on() {
            0.5 + 0.5 * (t * 4.0).sin()
        } else {
            0.0
        };
        let color = if self.is_on() {
            GREEN
        } else if self.busy {
            AMBER
        } else {
            FG_DIM
        };

        // A steady vertical rhythm: 18 pt reserve, 10 pt ring, 4 pt core.
        let size = egui::vec2(18.0, 18.0);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let p = ui.painter();
        if pulse > 0.0 {
            let glow = Color32::from_rgba_unmultiplied(
                color.r(),
                color.g(),
                color.b(),
                (70.0 * pulse) as u8,
            );
            p.circle_filled(rect.center(), 9.0, glow);
        }
        p.circle_stroke(rect.center(), 7.0, Stroke::new(1.5_f32, color.gamma_multiply(0.55)));
        p.circle_filled(rect.center(), 4.0, color);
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
                    self.audio_status = "Mic đã dừng".into();
                    self.audio_error = error;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.mic_start_rx = None;
                    self.audio_status = "Mic không khởi động được".into();
                    self.audio_error = "Luồng mở mic đã dừng bất ngờ.".into();
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
            }
        }
        if let Some(rx) = &self.speaker_start_rx {
            match rx.try_recv() {
                Ok(Ok(splitter)) => {
                    self.speaker_start_rx = None;
                    self.audio_error = splitter.warnings().join("; ");
                    self.speaker_splitter = Some(splitter);
                    self.audio_status = "Chia loa đang chạy".into();
                    self.audio_settings.save();
                }
                Ok(Err(error)) => {
                    self.speaker_start_rx = None;
                    self.audio_status = "Chia loa đã dừng".into();
                    self.audio_error = error;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.speaker_start_rx = None;
                    self.audio_status = "Chia loa không khởi động được".into();
                    self.audio_error = "Luồng loopback loa đã dừng bất ngờ.".into();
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
            self.stop_speaker_audio();
        }
        ui.label(RichText::new("Âm thanh").size(19.0).strong().color(FG));
        ui.label(
            RichText::new("Mic khử ồn và chia loa — chạy độc lập với gỡ chặn DPI.").color(FG_DIM),
        );
        ui.label(RichText::new(&self.audio_status).size(11.0).color(FG_DIM));
        ui.add_space(10.0);

        let mut refresh = false;
        let mut config_changed = false;
        let mut mic_action = false;
        let mut speaker_action = false;
        ui_card(ui, |ui| {
            ui.horizontal(|ui| {
                section_title(ui, "LOA NGUỒN → NHIỀU LOA", AMBER);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    refresh = ui.button("Làm mới thiết bị").clicked();
                });
            });
            ui.label(
                RichText::new("Mặc định Windows được chọn lúc đầu; có thể đổi loa nguồn.")
                    .small()
                    .color(FG_DIM),
            );
            config_changed |= audio_combo(
                ui,
                "Loa nguồn",
                "audio-speaker-source",
                &mut self.audio_settings.speaker_source,
                &self.audio_outputs,
            );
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
                    if ui.small_button("Xoá").clicked() {
                        remove_speaker = Some(index);
                    }
                });
            }
            if let Some(index) = remove_speaker {
                self.audio_settings.speaker_outputs.remove(index);
                config_changed = true;
            }
            ui.horizontal(|ui| {
                if ui.button("+ Thêm loa/capture card").clicked() {
                    self.audio_settings.speaker_outputs.push(String::new());
                    config_changed = true;
                }
                let speaker_active = self.speaker_splitter.is_some();
                let speaker_starting = self.speaker_start_rx.is_some();
                ui.label(
                    RichText::new(if speaker_active {
                        "Đang chia loa"
                    } else if speaker_starting {
                        "Đang mở loa…"
                    } else {
                        "Đã dừng"
                    })
                    .color(if speaker_active { GREEN } else { FG_DIM }),
                );
                speaker_action = ui
                    .button(if speaker_active || speaker_starting {
                        "Dừng loa"
                    } else {
                        "Bắt đầu loa"
                    })
                    .clicked();
            });
        });

        ui.add_space(10.0);
        ui_card(ui, |ui| {
            section_title(ui, "MIC → CÁC CỔNG ĐÍCH", CYAN);
            ui.label(RichText::new("Thêm/xoá cổng xuất mic theo nhu cầu; thiết bị CABLE Output là mic ảo cho Discord/OBS.").small().color(FG_DIM));
            config_changed |= audio_combo(
                ui,
                "Mic nguồn",
                "audio-mic-source",
                &mut self.audio_settings.microphone,
                &self.audio_inputs,
            );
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
                    if ui.small_button("Xoá").clicked() {
                        remove_mic = Some(index);
                    }
                });
            }
            if let Some(index) = remove_mic {
                self.audio_settings.mic_outputs.remove(index);
                config_changed = true;
            }
            ui.horizontal(|ui| {
                if self.audio_settings.mic_outputs.len() < 8
                    && ui.button("+ Thêm cổng mic").clicked()
                {
                    self.audio_settings.mic_outputs.push(String::new());
                    config_changed = true;
                }
                ui.label(RichText::new("Chế độ khử ồn").color(FG_DIM));
                egui::ComboBox::from_id_salt("audio-mic-preset")
                    .selected_text(self.audio_settings.preset.name())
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
            ui.horizontal(|ui| {
                let mic_active = self.mic_router.is_some();
                let mic_starting = self.mic_start_rx.is_some();
                ui.label(
                    RichText::new(if mic_active {
                        "Đang chạy"
                    } else if mic_starting {
                        "Đang mở mic…"
                    } else {
                        "Đã dừng"
                    })
                    .color(if mic_active { GREEN } else { FG_DIM }),
                );
                mic_action = ui
                    .button(if mic_active || mic_starting {
                        "Dừng mic"
                    } else {
                        "Bắt đầu mic"
                    })
                    .clicked();
                if let Some(meters) = &self.audio_meters {
                    let (input_db, output_db) = meters.mic_levels();
                    ui.label(
                        RichText::new(format!("Vào {:.0} · Ra {:.0} dBFS", input_db, output_db))
                            .color(FG_DIM),
                    );
                    let model_state = meters
                        .denoise_state
                        .load(std::sync::atomic::Ordering::Relaxed);
                    let model_label = match model_state {
                        0 => "DeepFilterNet đang nạp…",
                        1 => "Khử ồn DeepFilterNet đang bật",
                        _ => "Không nạp được model; mic đang passthrough",
                    };
                    ui.label(RichText::new(model_label).color(if model_state == 1 {
                        GREEN
                    } else {
                        AMBER
                    }));
                }
            });
        });

        if config_changed {
            self.audio_settings.save();
            if self.mic_router.is_some() || self.mic_start_rx.is_some() {
                self.stop_mic_audio();
                self.audio_status = "Đổi thiết bị/preset — bấm Bắt đầu mic để áp dụng".into();
            }
            if self.speaker_splitter.is_some() || self.speaker_start_rx.is_some() {
                self.stop_speaker_audio();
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
        if !self.audio_error.is_empty() {
            ui.add_space(8.0);
            egui::Frame::none()
                .fill(RED.gamma_multiply(0.12))
                .stroke(Stroke::new(1.0_f32, RED.gamma_multiply(0.35)))
                .rounding(Rounding::same(9.0))
                .inner_margin(egui::Margin::symmetric(12.0, 8.0))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new(&self.audio_error).size(11.5).color(RED));
                });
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
        ui.add_space(10.0);
        ui_card(ui, |ui| {
            section_title(ui, "THỬ MIC · 5 GIÂY", ACCENT);
            ui.label(RichText::new("Bản thu chỉ giữ trong RAM, không ghi file; mic router đang chạy vẫn hoạt động độc lập.").small().color(FG_DIM));
            ui.horizontal(|ui| {
                let recording = self.voice_test_job.is_some();
                let label = if recording {
                    "Đang thu…"
                } else {
                    "Bắt đầu thu 5 giây"
                };
                if ui
                    .add_enabled(!recording, egui::Button::new(label))
                    .clicked()
                {
                    self.start_voice_test();
                }
                if recording && ui.button("Huỷ thu").clicked() {
                    if let Some(job) = &self.voice_test_job {
                        job.cancel();
                    }
                    self.voice_test_status = "Đang huỷ…".into();
                }
                let has_take = self.voice_test_take.is_some();
                let raw_label = if self.voice_test_player.is_some() && self.voice_test_raw {
                    "Dừng Raw"
                } else {
                    "Nghe Raw"
                };
                let clean_label = if self.voice_test_player.is_some() && !self.voice_test_raw {
                    "Dừng đã khử ồn"
                } else {
                    "Nghe đã khử ồn"
                };
                if ui
                    .add_enabled(has_take, egui::Button::new(raw_label))
                    .clicked()
                {
                    if self.voice_test_player.is_some() && self.voice_test_raw {
                        self.voice_test_player = None;
                        self.voice_test_status = "Đã dừng nghe Raw".into();
                    } else {
                        self.voice_test_player = None;
                        self.play_voice_test(true);
                    }
                }
                if ui
                    .add_enabled(has_take, egui::Button::new(clean_label))
                    .clicked()
                {
                    if self.voice_test_player.is_some() && !self.voice_test_raw {
                        self.voice_test_player = None;
                        self.voice_test_status = "Đã dừng nghe bản khử ồn".into();
                    } else {
                        self.voice_test_player = None;
                        self.play_voice_test(false);
                    }
                }
            });
            ui.label(RichText::new(&self.voice_test_status).color(FG_DIM));
        });
    }
}

/// A soft, lifted card: border, rounded corners and a one-pixel top highlight.
fn ui_card<R>(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let shown = egui::Frame::none()
        .fill(CARD)
        .stroke(Stroke::new(1.0_f32, BORDER))
        .rounding(Rounding::same(14.0))
        .inner_margin(egui::Margin::symmetric(16.0, 14.0))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui)
        });
    let rect = shown.response.rect;
    ui.painter().line_segment(
        [
            rect.left_top() + egui::vec2(16.0, 0.5),
            rect.right_top() + egui::vec2(-16.0, 0.5),
        ],
        Stroke::new(1.0_f32, Color32::from_white_alpha(18)),
    );
    shown.inner
}

/// Small uppercase section label with an accent bar, like a studio console.
fn section_title(ui: &mut egui::Ui, text: &str, accent: Color32) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(3.0, 14.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 2.0, accent);
        ui.add_space(3.0);
        ui.label(RichText::new(text).size(11.5).strong().color(accent));
    });
}

/// Pill-shaped segmented tab.
fn pill_tab(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let text = RichText::new(label).size(12.5).strong();
    let button = egui::Button::new(if selected {
        text.color(Color32::WHITE)
    } else {
        text.color(FG_DIM)
    })
    .fill(if selected {
        ACCENT
    } else {
        Color32::TRANSPARENT
    })
    .stroke(if selected {
        Stroke::new(0.0, Color32::TRANSPARENT)
    } else {
        Stroke::new(1.0_f32, BORDER)
    })
    .rounding(Rounding::same(9.0))
    .min_size(egui::vec2(112.0, 30.0));
    ui.add(button)
        .on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// The window's little brand mark: a green-to-cyan rounded tile.
fn paint_mark(painter: &egui::Painter, rect: egui::Rect) {
    let steps = 18;
    for i in 0..steps {
        let t = i as f32 / (steps - 1) as f32;
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t) as u8;
        let color = Color32::from_rgb(mix(0x22, 0x06), mix(0xc5, 0xb6), mix(0x5e, 0xd4));
        let band = rect.height() / steps as f32;
        let y0 = rect.top() + band * i as f32;
        painter.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(rect.left(), y0 - 0.5),
                egui::pos2(rect.right(), y0 + band + 0.5),
            ),
            Rounding::same(9.0),
            color,
        );
    }
    painter.rect_stroke(
        rect,
        Rounding::same(9.0),
        Stroke::new(1.0_f32, Color32::from_white_alpha(40)),
    );
    painter.text(
        rect.center() - egui::vec2(0.0, 1.0),
        egui::Align2::CENTER_CENTER,
        "TP",
        FontId::proportional(13.0),
        Color32::from_rgb(4, 20, 10),
    );
}

/// Vertical wash from the top edge; painted behind the page content.
fn paint_background(ui: &egui::Ui, dark: bool) {
    let rect = ui.max_rect();
    let top = if dark { BG_TOP } else { Color32::WHITE };
    let steps = 48;
    let span = rect.height() * 0.55;
    for i in 0..steps {
        let t = i as f32 / (steps - 1) as f32;
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t) as u8;
        let color = Color32::from_rgb(
            mix(top.r(), BG.r()),
            mix(top.g(), BG.g()),
            mix(top.b(), BG.b()),
        );
        let y0 = rect.top() + span * (i as f32 / steps as f32);
        let y1 = rect.top() + span * ((i + 1) as f32 / steps as f32);
        ui.painter().rect_filled(
            egui::Rect::from_min_max(egui::pos2(rect.left(), y0), egui::pos2(rect.right(), y1)),
            0.0,
            color,
        );
    }
}

fn audio_combo(
    ui: &mut egui::Ui,
    label: &str,
    id: impl std::hash::Hash,
    value: &mut String,
    devices: &[String],
) -> bool {
    ui.label(RichText::new(label).color(FG_DIM));
    let shown = if value.is_empty() {
        "(không dùng)"
    } else {
        value.as_str()
    };
    let mut changed = false;
    egui::ComboBox::from_id_salt(id)
        .width(300.0)
        .selected_text(shown)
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
                    .inner_margin(egui::Margin::same(20.0)),
            )
            .show(ctx, |ui| {
                paint_background(ui, true);
                self.draw_header(ui);
                ui.add_space(14.0);
                let scroll_id = if self.audio_page {
                    "page-audio"
                } else {
                    "page-dpi"
                };
                egui::ScrollArea::vertical()
                    .id_salt(scroll_id)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if self.audio_page {
                            self.draw_audio_page(ui);
                        } else {
                            self.draw_dpi_page(ui);
                        }
                    });
            });

        // hop thoai chi tiet
        if self.show_details {
            let mut open = self.show_details;
            egui::Window::new("Kiểm tra Steam")
                .open(&mut open)
                .collapsible(false)
                .resizable(true)
                .default_size([520.0, 380.0])
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.label(RichText::new(&self.details_text).size(11.0).color(FG));
                    });
                });
            self.show_details = open;
        }

        // vien cua so
        let _ = CYAN;
    }
}

/// Cau hinh egui: theme toi, font he thong.
pub fn setup(ctx: &egui::Context) {
    // --- Font: egui mac dinh KHONG co dau tieng Viet (hien "B?t" thay vi
    // "Bat"). Nap Segoe UI cua Windows de hien du dau. ---
    // Nap font he thong de hien du dau tieng Viet.
    // (egui mac dinh thieu dau -> "Bat" thanh "B?t".)
    // Tat bang bien moi truong neu font gay su co tren may la.
    if std::env::var("TRUONGPHAT_NO_VNFONT").ok().as_deref() != Some("1") {
        load_vietnamese_font(ctx);
    }

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = CARD;
    visuals.window_rounding = Rounding::same(12.0);
    visuals.menu_rounding = Rounding::same(10.0);
    visuals.extreme_bg_color = Color32::from_rgb(0x0a, 0x0e, 0x15);
    visuals.faint_bg_color = CARD_HI;
    visuals.override_text_color = Some(FG);
    visuals.hyperlink_color = ACCENT;
    visuals.selection.bg_fill = ACCENT.gamma_multiply(0.45);
    visuals.selection.stroke = Stroke::new(1.5_f32, ACCENT);
    visuals.widgets.noninteractive.bg_fill = CARD;
    visuals.widgets.noninteractive.weak_bg_fill = CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, FG);
    visuals.widgets.noninteractive.rounding = Rounding::same(8.0);
    visuals.widgets.inactive.bg_fill = CARD_HI;
    visuals.widgets.inactive.weak_bg_fill = CARD_HI;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, FG);
    visuals.widgets.inactive.rounding = Rounding::same(8.0);
    visuals.widgets.inactive.expansion = 0.0;
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(0x26, 0x31, 0x45);
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x26, 0x31, 0x45);
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT.gamma_multiply(0.6));
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.rounding = Rounding::same(8.0);
    visuals.widgets.hovered.expansion = 0.0;
    visuals.widgets.active.bg_fill = ACCENT.gamma_multiply(0.55);
    visuals.widgets.active.weak_bg_fill = ACCENT.gamma_multiply(0.55);
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.5_f32, Color32::WHITE);
    visuals.widgets.active.rounding = Rounding::same(8.0);
    visuals.widgets.active.expansion = 0.0;
    visuals.widgets.open.bg_fill = CARD_HI;
    visuals.widgets.open.weak_bg_fill = CARD_HI;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    visuals.widgets.open.rounding = Rounding::same(8.0);
    visuals.popup_shadow = egui::epaint::Shadow {
        offset: egui::vec2(0.0, 6.0),
        blur: 20.0,
        spread: 0.0,
        color: Color32::from_black_alpha(150),
    };
    visuals.window_shadow = visuals.popup_shadow;
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 7.0);
    style.spacing.button_padding = egui::vec2(12.0, 6.0);
    style.spacing.interact_size.y = 24.0;
    style.spacing.combo_width = 300.0;
    style.spacing.slider_width = 220.0;
    style
        .text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(20.0));
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(13.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(13.0));
    ctx.set_style(style);
}

/// Icon cua so: chu TP tren nen gradient xanh (giong ban Python).
pub fn window_icon() -> egui::IconData {
    let size = 64usize;
    let mut rgba = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let i = (y * size + x) * 4;
            // bo goc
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
            // gradient xanh la -> xanh ngoc
            let t = (x + y) as f32 / (2.0 * size as f32);
            let r = (0x22 as f32 * (1.0 - t) + 0x06 as f32 * t) as u8;
            let g = (0xc5 as f32 * (1.0 - t) + 0xb6 as f32 * t) as u8;
            let b = (0x5e as f32 * (1.0 - t) + 0xd4 as f32 * t) as u8;
            rgba[i] = r;
            rgba[i + 1] = g;
            rgba[i + 2] = b;
            rgba[i + 3] = 255;
        }
    }
    // ve chu TP don gian bang cac khoi chu nhat
    let ink = [4u8, 20, 10, 255];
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

/// Nap font he thong Windows de hien du dau tieng Viet.
///
/// Font mac dinh cua egui (Ubuntu-Light / Hack) chi phu Latin co ban, nen
/// cac ky tu nhu a, a, e, o, u co dau bi thay bang o vuong hoac mat dau.
fn load_vietnamese_font(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};

    // Thu lan luot cac font Windows co day du dau tieng Viet
    let candidates = [
        "C:/Windows/Fonts/segoeui.ttf",
        "C:/Windows/Fonts/arial.ttf",
        "C:/Windows/Fonts/tahoma.ttf",
    ];

    let mut fonts = FontDefinitions::default();
    let mut loaded = false;
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert("vn".to_owned(), FontData::from_owned(bytes));
            // dat len dau de duoc uu tien
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .insert(0, "vn".to_owned());
            fonts
                .families
                .entry(FontFamily::Monospace)
                .or_default()
                .push("vn".to_owned());
            loaded = true;
            break;
        }
    }
    if loaded {
        ctx.set_fonts(fonts);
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
