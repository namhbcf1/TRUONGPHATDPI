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
    UpdateCheck,
    UpdateDownload,
    UpdateApply,
    Test,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    id: String,
    code: Code,
    version: String,
    build: u32,
    model: String,
    at: u64,
    line: u32,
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
        .take(48)
        .collect();
    if s.trim().is_empty() || s.split(|c: char| !c.is_ascii_digit()).any(|p| p.len() >= 8) {
        "Other".into()
    } else {
        s.trim().into()
    }
}
fn system() -> &'static (u32, String) {
    static SYSTEM: OnceLock<(u32, String)> = OnceLock::new();
    SYSTEM.get_or_init(|| {
        let key = winreg::RegKey::predef(winreg::enums::HKEY_LOCAL_MACHINE);
        let get = |path: &str, name: &str| {
            key.open_subkey(path)
                .and_then(|k| k.get_value::<String, _>(name))
                .unwrap_or_default()
        };
        (
            get(
                r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
                "CurrentBuildNumber",
            )
            .parse()
            .unwrap_or_default(),
            model_name(&get(
                r"HARDWARE\DESCRIPTION\System\BIOS",
                "SystemProductName",
            )),
        )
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
    if path.join("enabled").is_file() {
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
                    .take(80)
                    .collect();
                let _ = persist(&q);
            }
        }
        ENABLED.store(true, Ordering::Release);
    }
    let _ = std::thread::Builder::new()
        .name("report-upload".into())
        .spawn(|| loop {
            std::thread::sleep(Duration::from_secs(15));
            let mic = MIC_ERROR.swap(false, Ordering::Relaxed);
            let out = OUT_ERROR.swap(false, Ordering::Relaxed);
            if !ENABLED.load(Ordering::Acquire) {
                continue;
            }
            if mic {
                report(Code::MicStream);
            }
            if out {
                report(Code::OutputStream);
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
        let request=format!("POST /v1/events HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len());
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
pub fn report(code: Code) {
    capture(code, 0)
}
pub fn capture(code: Code, line: u32) {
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
    let (build, model) = system();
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
    q.push(Event {
        id,
        code,
        version: env!("CARGO_PKG_VERSION").into(),
        model: model.clone(),
        build: *build,
        at,
        line,
    });
    if !persist(&q) {
        if let Ok(mut s) = STATUS.lock() {
            *s = "Không lưu được hàng chờ."
        }
    }
}
pub fn ui(ui: &mut egui::Ui) {
    ui.separator();
    ui.collapsing("Chẩn đoán và báo lỗi",|ui|{
 let Some(dir)=DIR.get() else{ui.label("Không mở được thư mục báo lỗi.");return};
 let mut enabled=ENABLED.load(Ordering::Acquire);
 let (build,model)=system();
 ui.label(format!("Máy nhận: {}  ·  Windows {build}  ·  {model}",HOST.unwrap_or("127.0.0.1:8787 (chỉ máy này)")));
 ui.label("Gửi mã lỗi, dòng mã khi panic, thời điểm, phiên bản app và thông tin máy ở trên. Không gửi log thô, âm thanh, tên người dùng hoặc số sê-ri. Máy chủ giữ tối đa 30 ngày.");
 if ui.checkbox(&mut enabled,"Tự động gửi báo lỗi").changed(){
 let marker=dir.join("enabled");
 let result=if enabled{std::fs::write(&marker,b"1")}else{std::fs::remove_file(&marker)};
 if result.is_ok(){
 ENABLED.store(enabled,Ordering::Release);
 if !enabled{if let Ok(mut q)=QUEUE.lock(){q.clear();let _=persist(&q);}}
 if let Ok(mut s)=STATUS.lock(){*s=""}
 }else{ui.label("Không thể lưu lựa chọn.");}
 }
 if ENABLED.load(Ordering::Acquire){
 if ui.button("Gửi báo cáo thử").clicked(){report(Code::Test)}
 if let Ok(q)=QUEUE.try_lock(){ui.label(format!("Đang chờ gửi: {} / 80",q.len()));}
 if BUSY.load(Ordering::Acquire){ui.label("Đang gửi…");}
 if let Ok(s)=STATUS.try_lock(){ui.label(*s);}
 }
 });
}
#[test]
fn no_serial() {
    assert_eq!(model_name("123456789"), "Other");
    assert_eq!(model_name("Prestige 13 Evo A13M"), "Prestige 13 Evo A13M");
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
        at: now(),
        line: 0,
    };
    assert!(upload(&e));
}
