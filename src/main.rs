//! TRUONGPHATDPI — bản Rust. Gỡ chặn DPI cho Steam.
//!
//! Kiến trúc: xem `session.rs`.
//!   - DNS-over-HTTPS: tự viết (vì SonicDPI không có)
//!   - TLS ClientHello fragmentation + QUIC: dùng SonicDPI (MIT/Apache-2.0)

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod cable;
mod diagnostics;
mod fan;
mod audio;
mod audio_speaker;
mod autostart;
mod dns_proxy;
mod doh;
mod domains;
mod driver;
mod elevate;
mod packet;
mod session;
mod steam;
mod supervisor;
mod tls_split;
mod tray;
mod voice_test;
mod updater;
mod windivert;

use std::time::Duration;

use eframe::egui;

fn main() {
    // Bat panic TRUOC moi thu: neu co su co, luon co log + hop thoai,
    // khong bao gio "tu tat" trong im lang.
    elevate::install_panic_hook();

    if let Err(e) = run() {
        diagnostics::report(diagnostics::Code::Startup);
        elevate::log(&format!("FATAL: {e}"));
        elevate::message_box(
            &format!(
                "Không mở được cửa sổ ứng dụng.\n\n{e}\n\n\
                 Chi tiết: %LOCALAPPDATA%\\TRUONGPHATTOOL\\app.log"
            ),
            "TRUONGPHATDPI",
            true,
        );
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    // Dọn EXE cũ còn sót lại sau lần tự cập nhật trước.
    updater::cleanup_leftovers();

    // Kiem tra tham so dong lenh
    let args: Vec<String> = std::env::args().skip(1).collect();
    for a in &args {
        if a == "--version" || a == "-V" {
            println!("TRUONGPHATDPI {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        if a == "--selftest" {
            std::process::exit(selftest());
        }
        if a == "--packet-test" {
            println!("=== TEST SUA GOI TIN ===");
            let f = packet_rewrite_test();
            println!("=== KET LUAN: {} ===", if f == 0 { "PASS" } else { "FAIL" });
            std::process::exit(f);
        }
        if a == "--mic-test" {
            match audio::cli_mic_selftest() {
                Ok(info) => {
                    println!("MIC TEST: PASS ({info})");
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("MIC TEST: FAIL: {e:#}");
                    std::process::exit(1);
                }
            }
        }
        if a == "--run" {
            // Che do headless: bat engine (DoH + SonicDPI), giu song N giay.
            // Dung de kiem chung end-to-end va de chay tren may khong co GUI.
            let secs = args
                .iter()
                .position(|x| x == "--seconds")
                .and_then(|i| args.get(i + 1))
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            std::process::exit(run_engine(secs));
        }
        if a == "--probe" {
            let dom = args
                .iter()
                .position(|x| x == "--probe")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| "store.steampowered.com".to_string());
            std::process::exit(probe(&dom));
        }
        if a == "--dns-test" {
            let dom = args
                .iter()
                .position(|x| x == "--dns-test")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_else(|| "tpcomhn.com".to_string());
            std::process::exit(dns_test(&dom));
        }
        if a == "--install-startup" {
            match autostart::install() {
                Ok(how) => {
                    println!("Đã bật chạy cùng Windows bằng: {how}");
                    println!("Lệnh: {}", autostart::status().command);
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("LỖI cài auto-start: {e}");
                    std::process::exit(1);
                }
            }
        }
        if a == "--uninstall-startup" {
            match autostart::uninstall() {
                Ok(()) => {
                    println!("Đã tắt chạy cùng Windows.");
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("LỖI gỡ auto-start: {e}");
                    std::process::exit(1);
                }
            }
        }
        if a == "--startup-status" {
            let st = autostart::status();
            println!("Scheduled Task   : {}", if st.task { "CÓ" } else { "không" });
            println!("HKCU\\...\\Run    : {}", if st.run_key { "CÓ" } else { "không" });
            println!("Lệnh khi khởi động: {}", st.command);
            std::process::exit(0);
        }
        if a == "--autostart" {
            // Do Windows khởi động: bật engine ngay, KHÔNG mở trang promo.
            std::env::set_var("TRUONGPHAT_AUTOSTART", "1");
            std::env::set_var("TRUONGPHAT_AUTOON", "1");
        }
        if a == "--minimized" {
            std::env::set_var("TRUONGPHAT_MINIMIZED", "1");
            std::env::set_var("TRUONGPHAT_PROMO", "0");
        }
        if a == "--check-update" {
            std::process::exit(check_update());
        }
        if a == "--apply-update" {
            let p = args
                .iter()
                .position(|x| x == "--apply-update")
                .and_then(|i| args.get(i + 1))
                .cloned()
                .unwrap_or_default();
            if p.is_empty() {
                eprintln!("dùng: --apply-update <đường-dẫn-exe-mới>");
                std::process::exit(2);
            }
            return match updater::install_and_restart(std::path::Path::new(&p)) {
                Ok(()) => Ok(()),
                Err(e) => Err(format!("apply-update: {e}")),
            };
        }
        if a == "--extract" {            // Giai nen tai nguyen roi in duong dan — de kiem chung ma khong
            // can quyen admin (Session::start can admin truoc khi giai nen).
            match supervisor::Supervisor::new() {
                Ok(sup) => {
                    println!("extracted: {}", sup.exe.display());
                    return Ok(());
                }
                Err(e) => return Err(format!("extract: {e}")),
            }
        }
    }

    // Rustc tu nhung manifest asInvoker, khong nhung duoc requireAdministrator
    // (linker bao trung manifest). Nen tu xin quyen luc chay.
    elevate::log(&format!(
        "=== khoi dong v{} | admin={} | pid={} | args={:?}",
        env!("CARGO_PKG_VERSION"),
        elevate::is_admin(),
        std::process::id(),
        args
    ));

    if !elevate::is_admin() {
        elevate::log("startup: chua co admin -> bat buoc xin quyen UAC");
        if elevate::elevate() {
            elevate::log("startup: da mo ban co quyen admin, thoat ban hien tai");
            return Ok(());
        }
        diagnostics::report(diagnostics::Code::Admin);
        elevate::log("startup: xin quyen THAT BAI -> thoat app");
        elevate::message_box(
            "TRUONGPHATDPI bắt buộc phải chạy với quyền Administrator cao nhất (WinDivert, điều khiển quạt EC).\n\n\
             Vui lòng bấm Yes ở hộp thoại UAC hoặc chuột phải file EXE -> Run as administrator.",
            "TRUONGPHATDPI",
            true,
        );
        std::process::exit(1);
    }

    // Chi mot ban chay: neu da co (vi du autostart luc dang nhap + nguoi dung
    // mo tay), thoat ban thu hai. Neu khong phai autostart thi bao cho nguoi
    // dung biet, tranh "bam ma khong thay gi".
    let autostart_mode = std::env::var("TRUONGPHAT_AUTOSTART").is_ok();
    let screenshot_mode = std::env::var_os("TRUONGPHAT_SCREENSHOT").is_some();
    if !screenshot_mode && (single_instance_exists() || existing_main_window()) {
        elevate::log("single-instance: da co ban chay -> thoat");
        if !autostart_mode {
            elevate::message_box(
                "TRUONGPHATDPI đang chạy sẵn.\nHãy dùng cửa sổ đang mở.",
                "TRUONGPHATDPI",
                false,
            );
        }
        return Ok(());
    }

    if !screenshot_mode {
        diagnostics::init();
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            // Cửa sổ rộng ngang 1020 để các tab chia 2 cột, hạn chế tối đa việc cuộn.
            .with_inner_size([1020.0, 640.0])
            .with_min_inner_size([760.0, 540.0])
            .with_resizable(true)
            .with_decorations(false)
            .with_transparent(false)
            .with_taskbar(!screenshot_mode)
            .with_title("TRUONGPHATDPI")
            .with_icon(app::window_icon()),
        centered: true,
        ..Default::default()
    };

    // Tự sửa đường dẫn auto-start nếu EXE đã bị di chuyển (chạy nền).
    if !screenshot_mode {
        std::thread::spawn(|| autostart::repair_if_needed());
    }

    elevate::log("dang tao cua so egui...");
    let tray = if screenshot_mode {
        tray::noop()
    } else {
        tray::start()
    };
    eframe::run_native(
        "TRUONGPHATDPI",
        options,
        Box::new(move |cc| {
            app::setup(&cc.egui_ctx);
            Ok(Box::new(app::App::new(cc, tray)))
        }),
    )
    .map_err(|e| format!("eframe: {e}"))?;

    elevate::log("cua so dong binh thuong");
    Ok(())
}

/// Kiem tra da co instance nao dang chay chua (named mutex, tu nha khi exit).
#[cfg(windows)]
fn single_instance_exists() -> bool {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateMutexW(
            attrs: *const c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut c_void;
        fn GetLastError() -> u32;
    }
    const ERROR_ALREADY_EXISTS: u32 = 183;

    let name: Vec<u16> = "Global\\TRUONGPHATDPI-single\0".encode_utf16().collect();
    unsafe {
        let h = CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if h.is_null() {
            return false;
        }
        // handle duoc giu toi khi tien trinh thoat (co y khong CloseHandle)
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}

#[cfg(not(windows))]
fn single_instance_exists() -> bool {
    false
}

/// Có cửa sổ "TRUONGPHATDPI" nào đang tồn tại không (kể cả đang ẩn xuống khay).
/// Dùng kèm named mutex: mutex có thể trượt nếu tiến trình cũ chưa thoát hẳn,
/// còn cửa sổ là bằng chứng trực tiếp.
#[cfg(windows)]
fn existing_main_window() -> bool {
    #[link(name = "user32")]
    extern "system" {
        fn FindWindowW(class: *const u16, title: *const u16) -> *mut std::ffi::c_void;
    }
    let title: Vec<u16> = "TRUONGPHATDPI\0".encode_utf16().collect();
    unsafe { !FindWindowW(std::ptr::null(), title.as_ptr()).is_null() }
}

#[cfg(not(windows))]
fn existing_main_window() -> bool {
    false
}

/// Kiem chung headless: DNS + toàn bộ tên miền Steam.
fn selftest() -> i32 {
    use std::io::Write;

    let dir = supervisor::work_dir();
    let _ = std::fs::create_dir_all(&dir);
    let log_path = dir.join("selftest.log");
    let mut lines: Vec<String> = Vec::new();
    let mut out = |m: String| {
        println!("{m}");
        lines.push(m);
        if let Ok(mut f) = std::fs::File::create(&log_path) {
            let _ = f.write_all(lines.join("\n").as_bytes());
        }
    };

    out(format!("TRUONGPHATDPI {} | selftest", env!("CARGO_PKG_VERSION")));
    out(format!("admin: {}", elevate::is_admin()));

    // 1. Driver
    out(String::new());
    out("[1] Chuẩn bị driver".into());
    let st = driver::prepare();
    out(format!("    staged: {}", st.staged_dir));
    for e in &st.errors {
        out(format!("    LỖI: {e}"));
    }
    for w in &st.warnings {
        out(format!("    CẢNH BÁO: {w}"));
    }

    // 2. BAT CA PHIEN: DoH (udp/53) + TLS Split (tcp/443).
    out(String::new());
    out("[2] Mở phiên gỡ chặn (DoH udp/53 + TLS Split tcp/443)".into());
    let session = match crate::session::Session::start() {
        Ok(s) => s,
        Err(e) => {
            out(format!("    LỖI: {e}"));
            out("KẾT LUẬN: FAIL".into());
            return 1;
        }
    };
    std::thread::sleep(Duration::from_secs(2));
    let dns_alive = session.dns.is_running();
    let tls_alive = session.tls.is_running();
    out(format!("    DoH: {dns_alive}   TLS Split: {tls_alive}"));
    if !tls_alive {
        out(format!("    {}", session.tls.stats.snapshot()));
    }
    let alive = dns_alive && tls_alive;

    // Xoa cache DNS cua Windows: truoc do no da hoc 127.0.0.1.
    crate::steam::flush_dns();
    std::thread::sleep(Duration::from_millis(600));

    out(String::new());
    out("[3] DNS hệ thống sau khi bật".into());
    for d in ["store.steampowered.com", "steamcommunity.com"] {
        let ip = std::net::ToSocketAddrs::to_socket_addrs(&(d, 443))
            .ok()
            .and_then(|mut a| a.next())
            .map(|a| a.ip().to_string())
            .unwrap_or_else(|| "KHÔNG PHÂN GIẢI ĐƯỢC".into());
        out(format!("    {d:<26} -> {ip}"));
    }

    // 3. DNS + ten mien
    out(String::new());
    out("[4] Kiểm tra tên miền Steam".into());
    let rep = domains::check_all();
    out(format!(
        "    core: {}/{}  ({:.1}s)",
        rep.core_ok,
        rep.core_total,
        rep.elapsed.as_secs_f32()
    ));
    for r in &rep.rows {
        if r.group == domains::Group::Core {
            out(format!("    {:<38} {:?} {}", r.domain, r.state, r.ip));
        }
    }

    // 4. HTTPS THAT: DNS (qua DoH) + TLS ClientHello da tach (qua SonicDPI).
    //    Day moi la phep thu dung nghia "Steam vao duoc", khong chi mo cong.
    out(String::new());
    out("[5] HTTPS thật tới trang Steam".into());
    let mut http_ok = 0usize;
    let targets = ["store.steampowered.com", "steamcommunity.com"];
    for d in targets {
        match https_probe(d, Duration::from_secs(15)) {
            Ok((code, line)) => {
                let good = code == 200 || code / 100 == 3 || code == 403;
                if good {
                    http_ok += 1;
                }
                out(format!(
                    "    {d:<26} HTTP {code}  ({})",
                    if good { "OK" } else { "KHÔNG ĐẠT" }
                ));
                if !line.is_empty() {
                    out(format!("        {line}"));
                }
            }
            Err(e) => out(format!("    {d:<26} LỖI: {e}")),
        }
    }

    session.stop();
    out(String::new());
    let pass = alive && rep.ok && http_ok == targets.len();
    out(format!("KẾT LUẬN: {}", if pass { "PASS" } else { "FAIL" }));
    if pass {
        0
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// --check-update : hoi GitHub xem co ban moi khong (khong can admin).
// ---------------------------------------------------------------------------

fn check_update() -> i32 {
    println!("TRUONGPHATDPI {} | kiểm tra cập nhật", env!("CARGO_PKG_VERSION"));
    println!("repo: {}", updater::REPO);
    match updater::check(Duration::from_secs(12)) {
        Ok(Some(r)) => {
            println!("CÓ BẢN MỚI : {}", r.tag);
            println!("tải về    : {} ({:.1} MB)", r.asset_url, r.asset_size as f64 / 1_048_576.0);
            if !r.notes.is_empty() {
                println!("--- ghi chú ---");
                println!("{}", r.notes);
            }
            0
        }
        Ok(None) => {
            println!("Đang là bản mới nhất ({}).", env!("CARGO_PKG_VERSION"));
            0
        }
        Err(e) => {
            println!("LỖI: {e}");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// --run : bat engine headless, giu song N giay (0 = toi khi bi kill).
// --probe <domain> : do DNS + HTTPS toi mot ten mien, khong can engine.
// ---------------------------------------------------------------------------

fn run_engine(seconds: u64) -> i32 {
    println!("=== TRUONGPHATDPI headless run ===");
    println!("admin: {}", crate::elevate::is_admin());
    let session = match crate::session::Session::start() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("LỖI: {e}");
            return 1;
        }
    };
    crate::steam::flush_dns();
    println!("engine BẬT (DoH + TLS Split). Giữ {} giây.", if seconds == 0 { "vô hạn".into() } else { seconds.to_string() });
    println!("tls_filter: {}", crate::tls_split::TLS_FILTER);

    let mut elapsed = 0u64;
    while seconds == 0 || elapsed < seconds {
        std::thread::sleep(Duration::from_secs(1));
        elapsed += 1;
        if !session.is_alive() {
            eprintln!(
                "engine đã tắt sau {elapsed}s ({} | {})",
                session.dns.stats.snapshot(),
                session.tls.stats.snapshot()
            );
            session.stop();
            return 1;
        }
        if seconds > 0 && elapsed % 5 == 0 {
            println!("  [{elapsed}s] {} | {}", session.dns.stats.snapshot(), session.tls.stats.snapshot());
        }
    }
    println!("engine TẮT.");
    session.stop();
    0
}

/// Do mot ten mien: phan giai (qua DNS he thong) + TLS/HTTP that.
fn probe(domain: &str) -> i32 {
    let t = std::time::Instant::now();
    let addrs: Vec<std::net::SocketAddr> =
        match std::net::ToSocketAddrs::to_socket_addrs(&(domain, 443)) {
            Ok(a) => a.collect(),
            Err(e) => {
                println!("{domain}: DNS LỖI ({e})");
                return 1;
            }
        };
    let list: Vec<String> = addrs.iter().map(|a| a.ip().to_string()).collect();
    println!("{domain} -> {}", list.join(", "));
    if list.iter().any(|ip| ip.starts_with("127.")) {
        println!("  ! DNS trả loopback (engine chưa bật?)");
    }
    match https_probe(domain, Duration::from_secs(15)) {
        Ok((code, line)) => {
            println!("  TLS+HTTP: {code}  ({} ms)", t.elapsed().as_millis());
            if !line.is_empty() {
                println!("  {line}");
            }
            if code == 200 || code / 100 == 3 {
                0
            } else {
                2
            }
        }
        Err(e) => {
            println!("  TLS+HTTP LỖI: {e}  ({} ms)", t.elapsed().as_millis());
            1
        }
    }
}

/// GET / qua TLS that. Dung de kiem chung ca chuoi: DNS -> TCP -> TLS (bi
/// DPI doc SNI) -> HTTP. Khong dung crate HTTP nang.
fn https_probe(domain: &str, timeout: Duration) -> Result<(u16, String), String> {
    use std::net::ToSocketAddrs;

    let addrs: Vec<std::net::SocketAddr> = (domain, 443u16)
        .to_socket_addrs()
        .map_err(|e| format!("DNS: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err("không có địa chỉ".into());
    }

    let mut last = String::from("không kết nối được");
    // IPv4 truoc: nhieu CDN tra IPv6 khong dinh tuyen
    let ordered: Vec<_> = addrs
        .iter()
        .filter(|a| a.is_ipv4())
        .chain(addrs.iter().filter(|a| a.is_ipv6()))
        .copied()
        .collect();

    for addr in ordered {
        match try_https(domain, addr, timeout) {
            Ok(v) => return Ok(v),
            Err(e) => last = e,
        }
    }
    Err(last)
}

fn try_https(
    domain: &str,
    addr: std::net::SocketAddr,
    timeout: Duration,
) -> Result<(u16, String), String> {
    use std::io::{Read, Write};

    use rustls::pki_types::ServerName;
    use rustls::{ClientConnection, RootCertStore, StreamOwned};

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = std::sync::Arc::new(
        rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    );
    let sn = ServerName::try_from(domain.to_string()).map_err(|e| format!("SNI: {e}"))?;
    let conn = ClientConnection::new(cfg, sn).map_err(|e| format!("TLS: {e}"))?;

    let sock = std::net::TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("TCP {addr}: {e}"))?;
    sock.set_read_timeout(Some(timeout)).ok();
    sock.set_write_timeout(Some(timeout)).ok();

    let mut tls = StreamOwned::new(conn, sock);
    let req = format!(
        "GET / HTTP/1.1\r\nHost: {domain}\r\nUser-Agent: TRUONGPHATDPI-selftest\r\n\
         Accept: */*\r\nConnection: close\r\n\r\n"
    );
    tls.write_all(req.as_bytes())
        .map_err(|e| format!("TLS handshake/ghi: {e}"))?;
    tls.flush().ok();

    let mut buf = vec![0u8; 4096];
    let n = match tls.read(&mut buf) {
        Ok(n) => n,
        Err(e) => return Err(format!("doc: {e}")),
    };
    if n == 0 {
        return Err("server đóng kết nối".into());
    }
    let head = String::from_utf8_lossy(&buf[..n]).to_string();
    let line = head.lines().next().unwrap_or("").trim().to_string();
    let code = head
        .get(9..12)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("không đọc được status ({line})"))?;
    Ok((code, line))
}

// ---------------------------------------------------------------------------
// --dns-test : kiem chung duong DNS that, KHONG can quyen admin.
// ---------------------------------------------------------------------------

/// Tao DNS query A record.
fn build_query(domain: &str, id: u16) -> Vec<u8> {
    let mut q = Vec::with_capacity(64);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00]); // RD
    q.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    q.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT
    q.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT
    q.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT
    for label in domain.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&1u16.to_be_bytes()); // TYPE A
    q.extend_from_slice(&1u16.to_be_bytes()); // CLASS IN
    q
}

/// Dao nguoc ten mien tu phan QUESTION cua ban tra loi.
fn parse_qname(wire: &[u8]) -> String {
    let mut pos = 12usize;
    let mut out = String::new();
    while pos < wire.len() {
        let n = wire[pos] as usize;
        if n == 0 || n & 0xC0 != 0 {
            break;
        }
        pos += 1;
        if pos + n > wire.len() {
            break;
        }
        if !out.is_empty() {
            out.push('.');
        }
        out.push_str(&String::from_utf8_lossy(&wire[pos..pos + n]));
        pos += n;
    }
    out
}

/// Tra (rcode, so answer, IP dau tien).
fn parse_answer(wire: &[u8]) -> (u8, u16, Option<String>) {
    if wire.len() < 12 {
        return (255, 0, None);
    }
    let rcode = wire[3] & 0x0F;
    let ancount = u16::from_be_bytes([wire[6], wire[7]]);
    let mut pos = 12usize;
    loop {
        if pos >= wire.len() {
            return (rcode, ancount, None);
        }
        let b = wire[pos];
        if b == 0 {
            pos += 1;
            break;
        }
        if b & 0xC0 == 0xC0 {
            pos += 2;
            break;
        }
        pos += b as usize + 1;
    }
    pos += 4;
    for _ in 0..ancount {
        if pos >= wire.len() {
            break;
        }
        if wire[pos] & 0xC0 == 0xC0 {
            pos += 2;
        } else {
            while pos < wire.len() && wire[pos] != 0 {
                pos += wire[pos] as usize + 1;
            }
            pos += 1;
        }
        if pos + 10 > wire.len() {
            break;
        }
        let rtype = u16::from_be_bytes([wire[pos], wire[pos + 1]]);
        let rdlen = u16::from_be_bytes([wire[pos + 8], wire[pos + 9]]) as usize;
        pos += 10;
        if rtype == 1 && rdlen == 4 && pos + 4 <= wire.len() {
            return (
                rcode,
                ancount,
                Some(format!("{}.{}.{}.{}", wire[pos], wire[pos + 1], wire[pos + 2], wire[pos + 3])),
            );
        }
        pos += rdlen;
    }
    (rcode, ancount, None)
}

fn dns_test(domain: &str) -> i32 {
    use std::time::Instant;
    let mut fail = 0;

    println!("=== DNS TEST: {domain} ===");

    // 1. truy van lan dau (khong cache)
    let q1 = build_query(domain, 0x1234);
    let t = Instant::now();
    let r1 = crate::doh::resolve(&q1, std::time::Duration::from_secs(8));
    let ms1 = t.elapsed().as_millis();

    match &r1 {
        Some(r) => {
            let (rcode, an, ip) = parse_answer(r);
            println!("  [1] DoH      : {ms1} ms, {} bytes", r.len());
            println!("      id khop  : {}", r.len() >= 2 && r[0..2] == q1[0..2]);
            println!("      qname    : {}", parse_qname(r));
            println!("      rcode    : {rcode}  (0=OK, 2=SERVFAIL, 3=NXDOMAIN)");
            println!("      ancount  : {an}");
            println!("      IP       : {:?}", ip);
            if rcode != 0 || an == 0 || ip.is_none() {
                println!("      >>> LOI: DoH tra ve khong hop le");
                fail += 1;
            }
        }
        None => {
            println!("  [1] DoH      : THAT BAI sau {ms1} ms");
            fail += 1;
        }
    }

    // 2. mo phong duong CACHE: truy van moi co ID khac, phai ghi lai ID
    if let Some(base) = &r1 {
        let q2 = build_query(domain, 0xABCD);
        let mut cached = base.clone();
        if cached.len() >= 2 && q2.len() >= 2 {
            cached[0] = q2[0];
            cached[1] = q2[1];
        }
        let id_ok = cached.len() >= 2 && cached[0..2] == q2[0..2];
        let (rcode, an, ip) = parse_answer(&cached);
        println!("  [2] CACHE    : id sau khi sua khop = {id_ok}");
        println!("      rcode={rcode} an={an} IP={:?}", ip);
        if !id_ok || rcode != 0 || an == 0 {
            println!("      >>> LOI: duong cache tra ve hong");
            fail += 1;
        }
    }

    // 3. so sanh voi DNS he thong (neu app dang chay thi day la ket qua qua proxy)
    let sys = std::net::ToSocketAddrs::to_socket_addrs(&format!("{domain}:443"))
        .ok()
        .and_then(|mut a| a.next())
        .map(|a| a.ip().to_string());
    println!("  [3] DNS he thong: {:?}", sys);
    if let Some(s) = &sys {
        if s.starts_with("127.") {
            println!("      >>> DNS he thong van bi dau doc (app chua chay hoac proxy hong)");
        }
    }

    println!("=== KET LUAN: {} ===", if fail == 0 { "PASS" } else { "FAIL" });
    if fail == 0 { 0 } else { 1 }
}

/// Test phan sua byte goi tin: gia lap goi DNS query IPv4+UDP, thay payload
/// bang ket qua DoH, doi chieu, roi kiem tra goi ket qua co hop le khong.
fn packet_rewrite_test() -> i32 {
    use crate::packet;
    use crate::windivert::Address;

    let domain = "store.steampowered.com";
    let q = build_query(domain, 0x7777);
    let resp = match crate::doh::resolve(&q, std::time::Duration::from_secs(8)) {
        Some(r) => r,
        None => {
            println!("  [P] khong lay duoc DoH response");
            return 1;
        }
    };

    // dung goi: IPv4(20) + UDP(8) + query
    let total = 20 + 8 + q.len();
    let mut pkt = vec![0u8; total];
    pkt[0] = 0x45;
    pkt[2..4].copy_from_slice(&(total as u16).to_be_bytes());
    pkt[8] = 64;
    pkt[9] = packet::PROTO_UDP;
    pkt[12..16].copy_from_slice(&[192, 168, 1, 10]); // client
    pkt[16..20].copy_from_slice(&[118, 69, 17, 8]); // DNS server
    pkt[20..22].copy_from_slice(&12345u16.to_be_bytes());
    pkt[22..24].copy_from_slice(&53u16.to_be_bytes());
    pkt[24..26].copy_from_slice(&((8 + q.len()) as u16).to_be_bytes());
    pkt[28..].copy_from_slice(&q);

    let mut fail = 0;
    if !packet::set_udp_payload(&mut pkt, &resp) {
        println!("  [P] set_udp_payload THAT BAI");
        return 1;
    }
    let mut addr = Address::default();
    if !packet::swap_direction(&mut pkt, &mut addr) {
        println!("  [P] swap_direction THAT BAI");
        return 1;
    }

    let info = packet::parse(&pkt);
    println!("  [P] goi sau khi sua: {} bytes, parse={:?}", pkt.len(), info.is_some());
    match info {
        Some(i) => {
            let ok_len = pkt.len() == i.payload_offset + i.payload_len;
            let ok_ip = u16::from_be_bytes([pkt[2], pkt[3]]) as usize == pkt.len();
            let ok_ports = i.src_port == 53 && i.dst_port == 12345;
            let ok_addr = &pkt[12..16] == &[118, 69, 17, 8] && &pkt[16..20] == &[192, 168, 1, 10];
            let body = &pkt[i.payload_offset..];
            let same = body == &resp[..];
            println!("      do dai IP dung : {ok_ip}");
            println!("      do dai payload : {ok_len}");
            println!("      port 53<->12345: {ok_ports}");
            println!("      IP da doi chieu: {ok_addr}");
            println!("      payload == DoH : {same}");
            if !(ok_ip && ok_len && ok_ports && ok_addr && same) {
                println!("      >>> LOI: goi tin sau khi sua khong hop le");
                fail += 1;
            }
        }
        None => {
            println!("      >>> LOI: khong parse duoc goi sau khi sua");
            fail += 1;
        }
    }
    fail
}
