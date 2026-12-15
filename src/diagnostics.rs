use serde::{Deserialize, Serialize};
use std::{
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Mutex, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// A release pins one collector at compile time. No URLs from logs or remote configuration.
const HOST: Option<&str> = Some("truongphatdpi-reports.bangachieu2.workers.dev");
pub static MIC_ERROR: AtomicBool = AtomicBool::new(false);
pub static OUT_ERROR: AtomicBool = AtomicBool::new(false);
static MIC_ERR_DETAIL: Mutex<String> = Mutex::new(String::new());
static OUT_ERR_DETAIL: Mutex<String> = Mutex::new(String::new());
static ENABLED: AtomicBool = AtomicBool::new(false);
static BUSY: AtomicBool = AtomicBool::new(false);
static QUEUE: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static STATUS: Mutex<&str> = Mutex::new("");
static DIR: OnceLock<PathBuf> = OnceLock::new();

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    Panic,
    Startup,
    Admin,
    Driver,
    Dns,
    EngineStart,
    EngineExit,
    EngineRecovery,
    Mic,
    MicStream,
    OutputStream,
    Denoise,
    Speaker,
    Cable,
    Fan,
    Heartbeat,
    UpdateCheck,
    UpdateDownload,
    UpdateApply,
    Test,
}

#[derive(Clone, Debug)]
pub struct SystemSpecs {
    pub build: u32,
    pub model: String,
    pub cpu: String,
    pub gpu: String,
    pub ram: String,
    pub board: String,
    pub ssd: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    id: String,
    code: Code,
    version: String,
    build: u32,
    model: String,
    #[serde(default)]
    cpu: String,
    #[serde(default)]
    gpu: String,
    #[serde(default)]
    ram: String,
    #[serde(default)]
    board: String,
    #[serde(default)]
    ssd: String,
    #[serde(default)]
    ec_fw: String,
    #[serde(default)]
    fan_mode: String,
    #[serde(default = "neg_one")]
    cpu_temp: i32,
    #[serde(default = "neg_one")]
    gpu_temp: i32,
    #[serde(default = "neg_one")]
    fan_rpm: i32,
    #[serde(default)]
    detail: String,
    at: u64,
    line: u32,
}

fn neg_one() -> i32 {
    -1
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn model_name(raw: &str) -> String {
    let s: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._()-".contains(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(48)
        .collect();
    if s.trim().is_empty() || s.split(|c: char| !c.is_ascii_digit()).any(|p| p.len() >= 8) {
        "Other".into()
    } else {
        s.trim().into()
    }
}

fn spec_text(raw: &str, max: usize, fallback: &str) -> String {
    let cleaned = raw
        .replace("(R)", "")
        .replace("(r)", "")
        .replace("(TM)", "")
        .replace("(tm)", "");
    let s: String = cleaned
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || " ._()+/-".contains(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect();
    let trimmed = s.trim();
    if trimmed.is_empty()
        || trimmed
            .split(|c: char| !c.is_ascii_digit())
            .any(|p| p.len() >= 8)
    {
        fallback.into()
    } else {
        trimmed.into()
    }
}

fn is_placeholder(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.is_empty()
        || matches!(
            lower.as_str(),
            "to be filled by o.e.m."
                | "system product name"
                | "system manufacturer"
                | "baseboard product"
                | "baseboard manufacturer"
                | "default string"
                | "not specified"
                | "not applicable"
                | "unknown"
                | "none"
                | "n/a"
                | "oem"
                | "xxx"
        )
}

fn shorten_vendor(raw: &str) -> String {
    let t = raw.trim();
    if is_placeholder(t) {
        return String::new();
    }
    let lower = t.to_ascii_lowercase();
    for (needle, short) in [
        ("micro-star", "MSI"),
        ("asustek", "ASUS"),
        ("gigabyte", "Gigabyte"),
        ("asrock", "ASRock"),
        ("lenovo", "Lenovo"),
        ("dell", "Dell"),
        ("hewlett-packard", "HP"),
        ("acer", "Acer"),
        ("apple", "Apple"),
        ("razer", "Razer"),
        ("colorful", "Colorful"),
        ("biostar", "Biostar"),
        ("intel", "Intel"),
        ("amd", "AMD"),
    ] {
        if lower.contains(needle) {
            return short.into();
        }
    }
    if lower == "hp" {
        return "HP".into();
    }
    t.into()
}

fn combine_mfg_product(mfg: &str, prod: &str) -> String {
    let m = shorten_vendor(mfg);
    let p = if is_placeholder(prod) {
        String::new()
    } else {
        prod.trim().to_string()
    };
    if p.is_empty() {
        return m;
    }
    if m.is_empty() {
        return p;
    }
    if p.to_ascii_lowercase().contains(&m.to_ascii_lowercase()) {
        p
    } else {
        format!("{m} {p}")
    }
}

fn clean_cpu_name(raw: &str) -> String {
    let mut s = raw
        .replace("(R)", "")
        .replace("(r)", "")
        .replace("(TM)", "")
        .replace("(tm)", "");
    if let Some(pos) = s.find(" CPU @") {
        s.truncate(pos);
    } else if let Some(pos) = s.find(" @ ") {
        s.truncate(pos);
    }
    spec_text(&s, 64, "Unknown")
}

fn detect_primary_gpu() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        if let Ok(factory) = unsafe { CreateDXGIFactory1::<IDXGIFactory1>() } {
            let mut best: Option<(u64, String)> = None;
            for i in 0..32 {
                let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else {
                    break;
                };
                let Ok(desc) = (unsafe { adapter.GetDesc1() }) else {
                    continue;
                };
                // Skip software adapters (DXGI_ADAPTER_FLAG_SOFTWARE = 2).
                if desc.Flags & 2 != 0 {
                    continue;
                }
                let len = desc
                    .Description
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(desc.Description.len());
                let name = String::from_utf16_lossy(&desc.Description[..len]);
                let vram = desc.DedicatedVideoMemory as u64;
                let replace = match &best {
                    None => true,
                    Some((best_vram, _)) => vram > *best_vram,
                };
                if replace && !name.trim().is_empty() {
                    best = Some((vram, name));
                }
            }
            if let Some((_, name)) = best {
                return spec_text(&name, 64, "Unknown");
            }
        }
        let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        if let Ok(sub) = key.open_subkey(
            r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}\0000",
        ) {
            if let Ok(desc) = sub.get_value::<String, _>("DriverDesc") {
                return spec_text(&desc, 64, "Unknown");
            }
        }
    }
    "Unknown".into()
}

fn detect_ram() -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetPhysicallyInstalledSystemMemory(total_kb: *mut u64) -> i32;
        }
        let mut kb = 0u64;
        if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) } != 0 && kb >= 512 * 1024 {
            let gb = kb as f64 / (1024.0 * 1024.0);
            let rounded = gb.round();
            if (gb - rounded).abs() < 0.25 {
                return format!("{} GB", rounded as u64);
            }
            return format!("{gb:.1} GB");
        }
        use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut mem = MEMORYSTATUSEX {
            dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { GlobalMemoryStatusEx(&mut mem) }.is_ok() && mem.ullTotalPhys > 0 {
            let gb = mem.ullTotalPhys as f64 / (1024.0 * 1024.0 * 1024.0);
            let rounded = gb.round();
            if (gb - rounded).abs() < 0.35 {
                return format!("{} GB", rounded as u64);
            }
            return format!("{gb:.1} GB");
        }
    }
    "Unknown".into()
}

fn detect_primary_ssd() -> String {
    #[cfg(windows)]
    {
        let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        if let Ok(scsi) = key.open_subkey(r"HARDWARE\DEVICEMAP\Scsi") {
            for port in scsi.enum_keys().flatten() {
                let Ok(pk) = scsi.open_subkey(&port) else { continue };
                for bus in pk.enum_keys().flatten() {
                    let Ok(bk) = pk.open_subkey(&bus) else { continue };
                    for target in bk.enum_keys().flatten() {
                        let Ok(tk) = bk.open_subkey(&target) else { continue };
                        let Ok(lun) = tk.open_subkey("Logical Unit Id 0") else { continue };
                        if let Ok(t) = lun.get_value::<String, _>("Type") {
                            if !t.eq_ignore_ascii_case("DiskPeripheral") {
                                continue;
                            }
                        }
                        if let Ok(id) = lun.get_value::<String, _>("Identifier") {
                            let clean = spec_text(&id, 64, "");
                            if !clean.is_empty() {
                                return clean;
                            }
                        }
                    }
                }
            }
        }
    }
    "Unknown".into()
}

pub fn specs() -> &'static SystemSpecs {
    static SYSTEM: OnceLock<SystemSpecs> = OnceLock::new();
    SYSTEM.get_or_init(|| {
        let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        let get = |path: &str, name: &str| {
            key.open_subkey(path)
                .and_then(|k| k.get_value::<String, _>(name))
                .unwrap_or_default()
        };
        let build = get(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "CurrentBuildNumber",
        )
        .parse()
        .unwrap_or_default();

        let sys_mfg = get(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemManufacturer");
        let sys_prod = get(r"HARDWARE\DESCRIPTION\System\BIOS", "SystemProductName");
        let raw_model = combine_mfg_product(&sys_mfg, &sys_prod);
        let model = model_name(&raw_model);

        let bb_mfg = get(r"HARDWARE\DESCRIPTION\System\BIOS", "BaseBoardManufacturer");
        let bb_prod = get(r"HARDWARE\DESCRIPTION\System\BIOS", "BaseBoardProduct");
        let board = spec_text(&combine_mfg_product(&bb_mfg, &bb_prod), 64, "Unknown");

        let cpu_raw = get(
            r"HARDWARE\DESCRIPTION\System\CentralProcessor\0",
            "ProcessorNameString",
        );
        let cpu = clean_cpu_name(&cpu_raw);
        let gpu = detect_primary_gpu();
        let ram = spec_text(&detect_ram(), 24, "Unknown");
        let ssd = detect_primary_ssd();

        SystemSpecs {
            build,
            model,
            cpu,
            gpu,
            ram,
            board,
            ssd,
        }
    })
}

fn persist(q: &[Event]) -> bool {
    let Some(dir) = DIR.get() else { return false };
    let Ok(bytes) = serde_json::to_vec(q) else {
        return false;
    };
    std::fs::write(dir.join("queue.tmp"), bytes)
        .and_then(|_| std::fs::rename(dir.join("queue.tmp"), dir.join("queue.json")))
        .is_ok()
}

pub fn init() {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let path = PathBuf::from(base)
        .join("TRUONGPHATTOOL")
        .join("reports")
        .join(HOST.unwrap_or("local"));
    if std::fs::create_dir_all(&path).is_err() || DIR.set(path.clone()).is_err() {
        return;
    }
    if !path.join("disabled").is_file() {
        let s = specs();
        let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let file = path.join("queue.json");
        if std::fs::metadata(&file).is_ok_and(|m| m.len() < 65536) {
            if let Ok(data) = std::fs::read(file) {
                *q = serde_json::from_slice::<Vec<Event>>(&data)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| {
                        e.at <= now()
                            && now() - e.at < 604800
                            && model_name(&e.model) == e.model
                            && e.version.len() <= 16
                            && e.version.chars().all(|c| c.is_ascii_digit() || c == '.')
                            && e.id.len() == 32
                            && e.id.bytes().all(|c| c.is_ascii_hexdigit())
                    })
                    .map(|mut e| {
                        if e.cpu.is_empty() {
                            e.cpu = s.cpu.clone();
                        }
                        if e.gpu.is_empty() {
                            e.gpu = s.gpu.clone();
                        }
                        if e.ram.is_empty() {
                            e.ram = s.ram.clone();
                        }
                        if e.board.is_empty() {
                            e.board = s.board.clone();
                        }
                        e
                    })
                    .take(80)
                    .collect();
                let _ = persist(&q);
            }
        }
        ENABLED.store(true, Ordering::Release);
    }
    let _ = std::thread::Builder::new()
        .name("report-upload".into())
        .spawn(|| {
            let mut heartbeat_sent = false;
            let mut ticks = 0u32;
            loop {
                std::thread::sleep(Duration::from_secs(15));
                ticks = ticks.saturating_add(1);
                let mic = MIC_ERROR.swap(false, Ordering::Relaxed);
                let out = OUT_ERROR.swap(false, Ordering::Relaxed);
                let mic_detail = if mic {
                    MIC_ERR_DETAIL
                        .lock()
                        .map(|mut s| std::mem::take(&mut *s))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let out_detail = if out {
                    OUT_ERR_DETAIL
                        .lock()
                        .map(|mut s| std::mem::take(&mut *s))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                if !ENABLED.load(Ordering::Acquire) {
                    continue;
                }
                if !heartbeat_sent && ticks >= 2 {
                    heartbeat_sent = true;
                    report(Code::Heartbeat);
                }
                if mic {
                    report_detail(Code::MicStream, &mic_detail);
                }
                if out {
                    report_detail(Code::OutputStream, &out_detail);
                }
            for _ in 0..4 {
                let event = QUEUE.lock().ok().and_then(|q| q.first().cloned());
                let Some(e) = event else { break };
                if !ENABLED.load(Ordering::Acquire) {
                    break;
                }
                BUSY.store(true, Ordering::Release);
                let expired = now().saturating_sub(e.at) >= 604800;
                let ok = expired || upload(&e);
                BUSY.store(false, Ordering::Release);
                if let Ok(mut s) = STATUS.lock() {
                    *s = if !ok {
                        "Chưa gửi được, sẽ thử lại."
                    } else if expired {
                        "Đã bỏ báo cáo quá hạn."
                    } else {
                        "Máy chủ đã nhận báo cáo."
                    }
                }
                if !ok {
                    std::thread::sleep(Duration::from_secs(105));
                    break;
                }
                if let Ok(mut q) = QUEUE.lock() {
                    q.retain(|item| item.id != e.id);
                    let _ = persist(&q);
                }
            }
            }
        });
}

pub fn sync_remote_fan_profiles() {
    let Some(base) = std::env::var_os("LOCALAPPDATA") else {
        return;
    };
    let dst = PathBuf::from(base)
        .join("TRUONGPHATTOOL")
        .join("fan-profiles.json");
    std::thread::spawn(move || {
        let Some(host) = HOST else { return };
        let wait = Duration::from_secs(5);
        let Ok(mut addrs) = (host, 443u16).to_socket_addrs() else {
            return;
        };
        let Some(tcp) = addrs
            .by_ref()
            .take(4)
            .find_map(|a| TcpStream::connect_timeout(&a, wait).ok())
        else {
            return;
        };
        let _ = tcp.set_read_timeout(Some(wait));
        let _ = tcp.set_write_timeout(Some(wait));
        let Ok(sn) = rustls_pki_types::ServerName::try_from(host) else {
            return;
        };
        let Ok(conn) = rustls::ClientConnection::new(crate::updater::tls_config(), sn) else {
            return;
        };
        let mut tls = rustls::StreamOwned::new(conn, tcp);
        let req = format!(
            "GET /v1/fan-profiles HTTP/1.1\r\nHost: {host}\r\nAccept: application/json\r\nConnection: close\r\n\r\n"
        );
        if tls.write_all(req.as_bytes()).is_err() || tls.flush().is_err() {
            return;
        }
        let mut raw = String::new();
        if tls.read_to_string(&mut raw).is_err() {
            return;
        }
        if let Some((_, body)) = raw.split_once("\r\n\r\n") {
            if body.trim_start().starts_with('{') && body.len() < 65536 {
                if let Some(p) = dst.parent() {
                    let _ = std::fs::create_dir_all(p);
                }
                let _ = std::fs::write(dst, body.trim());
            }
        }
    });
}

fn upload(e: &Event) -> bool {
    fn send(e: &Event) -> Option<bool> {
        let host = HOST.unwrap_or("127.0.0.1");
        let port = if HOST.is_some() { 443 } else { 8787 };
        let wait = Duration::from_secs(6);
        let tcp = (host, port)
            .to_socket_addrs()
            .ok()?
            .take(4)
            .find_map(|addr| TcpStream::connect_timeout(&addr, wait).ok())?;
        tcp.set_read_timeout(Some(wait)).ok()?;
        tcp.set_write_timeout(Some(wait)).ok()?;
        let body = serde_json::to_string(e).ok()?;
        let request = format!(
            "POST /v1/events HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        fn exchange(mut stream: impl Read + Write, req: &str) -> Option<bool> {
            stream.write_all(req.as_bytes()).ok()?;
            stream.flush().ok()?;
            let mut buf = [0; 13];
            stream.read_exact(&mut buf).ok()?;
            Some(&buf == b"HTTP/1.1 204 ")
        }
        if HOST.is_none() {
            return exchange(tcp, &request);
        }
        let conn = rustls::ClientConnection::new(
            crate::updater::tls_config(),
            rustls_pki_types::ServerName::try_from(host).ok()?,
        )
        .ok()?;
        exchange(rustls::StreamOwned::new(conn, tcp), &request)
    }
    send(e).unwrap_or(false)
}

fn sanitize_detail(raw: &str) -> String {
    let mut s = raw
        .replace('\r', " ")
        .replace('\n', " ")
        .replace('\t', " ");
    if let Ok(user) = std::env::var("USERNAME") {
        if user.len() >= 2 {
            s = s.replace(&user, "~");
        }
    }
    let clean: String = s
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    clean.chars().take(240).collect()
}

pub fn flag_mic_stream_error(detail: impl Into<String>) {
    let msg = detail.into();
    if crate::audio::is_user_or_exclusive_audio_err(&msg) {
        return;
    }
    if let Ok(mut slot) = MIC_ERR_DETAIL.lock() {
        let clean = sanitize_detail(&msg);
        if !clean.is_empty() {
            *slot = clean;
        }
    }
    MIC_ERROR.store(true, Ordering::Relaxed);
}

pub fn flag_output_stream_error(detail: impl Into<String>) {
    let msg = detail.into();
    if crate::audio::is_user_or_exclusive_audio_err(&msg) {
        return;
    }
    if let Ok(mut slot) = OUT_ERR_DETAIL.lock() {
        let clean = sanitize_detail(&msg);
        if !clean.is_empty() {
            *slot = clean;
        }
    }
    OUT_ERROR.store(true, Ordering::Relaxed);
}

pub fn report(code: Code) {
    capture_detail(code, 0, "")
}

pub fn report_detail(code: Code, detail: &str) {
    capture_detail(code, 0, detail)
}

#[allow(dead_code)]
pub fn capture(code: Code, line: u32) {
    capture_detail(code, line, "")
}

pub fn capture_detail(code: Code, line: u32, detail: &str) {
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let Ok(mut q) = QUEUE.try_lock() else { return };
    if !ENABLED.load(Ordering::Acquire) {
        return;
    }
    let at = now();
    static RECENT: Mutex<Vec<(Code, u32, u64)>> = Mutex::new(Vec::new());
    if let Ok(mut r) = RECENT.try_lock() {
        r.retain(|x| at.saturating_sub(x.2) < 600);
        if code != Code::Test && r.iter().any(|x| x.0 == code && x.1 == line) {
            return;
        }
        if r.len() >= 64 {
            return;
        }
        r.push((code, line, at));
    }
    let s = specs();
    let mut bytes = [0u8; 16];
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(h: usize, p: *mut u8, n: u32, flags: u32) -> i32;
    }
    if unsafe { BCryptGenRandom(0, bytes.as_mut_ptr(), 16, 2) } != 0 {
        return;
    }
    let id = format!("{:032x}", u128::from_le_bytes(bytes));
    if q.len() >= 80 {
        q.remove(0);
    }
    let tel = crate::fan::telemetry();
    let ec_fw = spec_text(&tel.ec_fw, 24, "");
    let fan_mode = spec_text(&tel.mode, 24, "");
    let cpu_temp = tel
        .cpu_temp
        .filter(|v| v.is_finite() && (1.0..=160.0).contains(v))
        .map(|v| v.round() as i32)
        .unwrap_or(-1);
    let gpu_temp = tel
        .gpu_temp
        .filter(|v| v.is_finite() && (1.0..=160.0).contains(v))
        .map(|v| v.round() as i32)
        .unwrap_or(-1);
    let fan_rpm = tel
        .fan_rpm
        .filter(|v| (1..=20000).contains(v))
        .unwrap_or(-1);
    q.push(Event {
        id,
        code,
        version: env!("CARGO_PKG_VERSION").into(),
        model: s.model.clone(),
        build: s.build,
        cpu: s.cpu.clone(),
        gpu: s.gpu.clone(),
        ram: s.ram.clone(),
        board: s.board.clone(),
        ssd: s.ssd.clone(),
        ec_fw,
        fan_mode,
        cpu_temp,
        gpu_temp,
        fan_rpm,
        detail: sanitize_detail(detail),
        at,
        line,
    });
    if !persist(&q) {
        if let Ok(mut st) = STATUS.lock() {
            *st = "Không lưu được hàng chờ."
        }
    }
}

pub fn ui(ui: &mut egui::Ui) {
    ui.separator();
    ui.collapsing("Chẩn đoán và báo lỗi", |ui| {
        let Some(dir) = DIR.get() else {
            ui.label("Không mở được thư mục báo lỗi.");
            return;
        };
        let mut enabled = ENABLED.load(Ordering::Acquire);
        let s = specs();
        ui.label(format!(
            "Máy nhận: {} | Windows {}",
            HOST.unwrap_or("127.0.0.1:8787 (chỉ máy này)"),
            s.build
        ));
        ui.label(format!(
            "Cấu hình: {} | Main: {} | CPU: {} | GPU: {} | RAM: {} | SSD: {}",
            s.model, s.board, s.cpu, s.gpu, s.ram, s.ssd
        ));
        ui.label("Gửi mã lỗi, dòng mã khi panic, thời điểm, phiên bản app và cấu hình máy ở trên. Không gửi log thô, âm thanh, tên người dùng hoặc số sê-ri. Máy chủ giữ tối đa 30 ngày.");
        if ui.checkbox(&mut enabled, "Tự động gửi báo lỗi").changed() {
            let marker = dir.join("disabled");
            let result = if enabled {
                match std::fs::remove_file(&marker) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    other => other,
                }
            } else {
                std::fs::write(&marker, b"1")
            };
            if result.is_ok() {
                ENABLED.store(enabled, Ordering::Release);
                if !enabled {
                    if let Ok(mut q) = QUEUE.lock() {
                        q.clear();
                        let _ = persist(&q);
                    }
                }
                if let Ok(mut st) = STATUS.lock() {
                    *st = ""
                }
            } else {
                ui.label("Không thể lưu lựa chọn.");
            }
        }
        if ENABLED.load(Ordering::Acquire) {
            if ui.button("Gửi báo cáo thử").clicked() {
                report(Code::Test)
            }
            if let Ok(q) = QUEUE.try_lock() {
                ui.label(format!("Đang chờ gửi: {} / 80", q.len()));
            }
            if BUSY.load(Ordering::Acquire) {
                ui.label("Đang gửi…");
            }
            if let Ok(st) = STATUS.try_lock() {
                ui.label(*st);
            }
        }
    });
}

#[test]
fn no_serial() {
    assert_eq!(model_name("123456789"), "Other");
    assert_eq!(model_name("Prestige 13 Evo A13M"), "Prestige 13 Evo A13M");
    assert_eq!(spec_text("SN123456789", 64, "Unknown"), "Unknown");
    assert_eq!(
        clean_cpu_name("AMD Ryzen 7 4800H with Radeon Graphics"),
        "AMD Ryzen 7 4800H with Radeon Graphics"
    );
    assert_eq!(
        clean_cpu_name("Intel(R) Core(TM) i7-1360P CPU @ 2.20GHz"),
        "Intel Core i7-1360P"
    );
    assert_eq!(
        combine_mfg_product("Micro-Star International Co., Ltd.", "MS-13Q1"),
        "MSI MS-13Q1"
    );
    assert_eq!(
        combine_mfg_product("ASUSTeK COMPUTER INC.", "ROG Strix G16"),
        "ASUS ROG Strix G16"
    );
    assert_eq!(
        combine_mfg_product("To Be Filled By O.E.M.", "B650M Pro RS"),
        "B650M Pro RS"
    );
}

#[test]
fn stream_error_flags_ignore_unplug_and_capture_detail() {
    let _ = MIC_ERROR.swap(false, Ordering::Relaxed);
    let _ = OUT_ERROR.swap(false, Ordering::Relaxed);
    if let Ok(mut s) = MIC_ERR_DETAIL.lock() {
        s.clear();
    }
    if let Ok(mut s) = OUT_ERR_DETAIL.lock() {
        s.clear();
    }

    flag_mic_stream_error("Windows returned an error: 0x88890004 (device_invalidated)");
    assert!(!MIC_ERROR.load(Ordering::Relaxed));
    flag_output_stream_error("Access is denied. (os error -2147024891)");
    assert!(!OUT_ERROR.load(Ordering::Relaxed));

    flag_mic_stream_error("WASAPI capture read failed: 0x80004005");
    assert!(MIC_ERROR.swap(false, Ordering::Relaxed));
    let mic_msg = MIC_ERR_DETAIL
        .lock()
        .map(|mut s| std::mem::take(&mut *s))
        .unwrap();
    assert!(mic_msg.contains("0x80004005"));

    flag_output_stream_error("CPAL output buffer error: unknown");
    assert!(OUT_ERROR.swap(false, Ordering::Relaxed));
    let out_msg = OUT_ERR_DETAIL
        .lock()
        .map(|mut s| std::mem::take(&mut *s))
        .unwrap();
    assert!(out_msg.contains("CPAL output buffer error"));
}

#[test]
#[ignore = "Sends one synthetic test event to the configured collector"]
fn live_collector() {
    let e = Event {
        id: format!(
            "{:032x}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ),
        code: Code::Test,
        version: env!("CARGO_PKG_VERSION").into(),
        build: 0,
        model: "Integration test".into(),
        cpu: "Test CPU".into(),
        gpu: "Test GPU".into(),
        ram: "16 GB".into(),
        board: "Test Board".into(),
        ssd: "Test SSD".into(),
        ec_fw: String::new(),
        fan_mode: String::new(),
        cpu_temp: -1,
        gpu_temp: -1,
        fan_rpm: -1,
        detail: "synthetic test".into(),
        at: now(),
        line: 0,
    };
    assert!(upload(&e));
}
