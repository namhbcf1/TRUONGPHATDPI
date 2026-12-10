//! Tự cập nhật qua GitHub Releases (100% tự động, không cần tải tay).
//!
//! LUỒNG:
//!   1. GET https://api.github.com/repos/<REPO>/releases/latest
//!   2. So `tag_name` (v1.0.1) với `CARGO_PKG_VERSION` của bản đang chạy.
//!   3. Mới hơn -> tải asset .exe về %LOCALAPPDATA%\TRUONGPHATTOOL\update\
//!   4. Ghi `update.cmd`: chờ tiến trình này thoát, đổi tên EXE cũ thành .bak,
//!      chuyển EXE mới vào chỗ cũ, mở lại, rồi tự xoá.
//!   5. Thoát app. Lần chạy sau, `.bak` được dọn.
//!
//! VÌ SAO DÙNG SCRIPT chứ không tự ghi đè: Windows không cho ghi đè file EXE
//! đang chạy. Script chạy sau khi app thoát nên làm được, và vẫn giữ nguyên
//! đường dẫn/quy ền admin mà người dùng đang dùng.
//!
//! KHÔNG thêm crate HTTP: dùng đúng rustls như `doh.rs` để EXE không phình.

use std::io::{Read, Write};
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// Repo phát hành.
pub const REPO: &str = "namhbcf1/TRUONGPHATDPI";
/// Tên file EXE trong mỗi Release.
const ASSET_HINT: &str = ".exe";

#[derive(Clone, Debug)]
pub struct Release {
    pub tag: String,
    pub version: Vec<u32>,
    pub asset_url: String,
    pub asset_size: u64,
    pub notes: String,
}

fn tls_config() -> std::sync::Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    std::sync::Arc::new(
        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

/// GET https://host/path, theo redirect (tối đa 6 hop).
/// Trả (status, body).
fn https_get(url: &str, timeout: Duration) -> Result<(u16, Vec<u8>), String> {
    let mut current = url.to_string();
    for _ in 0..6 {
        let (host, port, path) = split_url(&current)?;
        let (status, headers, body) = http_once(&host, port, &path, timeout)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let loc = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("location"))
                .map(|(_, v)| v.clone())
                .ok_or_else(|| "redirect thiếu Location".to_string())?;
            current = if loc.starts_with("http") {
                loc
            } else if let Some(rest) = loc.strip_prefix('/') {
                format!("https://{host}{rest}")
            } else {
                format!("https://{host}/{loc}")
            };
            continue;
        }
        return Ok((status, body));
    }
    Err("quá nhiều redirect".into())
}

fn split_url(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("không phải https: {url}"))?;
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|e| e.to_string())?),
        None => (hostport.to_string(), 443),
    };
    Ok((host, port, path.to_string()))
}

fn http_once(
    host: &str,
    port: u16,
    path: &str,
    timeout: Duration,
) -> Result<(u16, Vec<(String, String)>, Vec<u8>), String> {
    let sn = ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
    let conn = ClientConnection::new(tls_config(), sn).map_err(|e| e.to_string())?;

    let mut last_err = String::from("không phân giải được tên miền");
    // `host:port` KHÔNG parse được trực tiếp thành SocketAddr khi host là tên
    // miền (lỗi "invalid socket address syntax") — phải phân giải trước.
    let addrs: Vec<std::net::SocketAddr> = match (host, port).to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(e) => return Err(format!("DNS {host}: {e}")),
    };
    let ordered: Vec<std::net::SocketAddr> = addrs
        .iter()
        .filter(|a| a.is_ipv4())
        .chain(addrs.iter().filter(|a| a.is_ipv6()))
        .copied()
        .collect();

    let mut sock = None;
    for addr in &ordered {
        match std::net::TcpStream::connect_timeout(addr, timeout) {
            Ok(s) => {
                sock = Some(s);
                break;
            }
            Err(e) => last_err = format!("kết nối {addr}: {e}"),
        }
    }
    let sock = sock.ok_or(last_err)?;
    sock.set_read_timeout(Some(timeout)).ok();
    sock.set_write_timeout(Some(timeout)).ok();

    let mut tls = StreamOwned::new(conn, sock);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\n\
         User-Agent: TRUONGPHATDPI-updater\r\n\
         Accept: application/vnd.github+json, application/octet-stream\r\n\
         Connection: close\r\n\r\n"
    );
    tls.write_all(req.as_bytes()).map_err(|e| format!("ghi: {e}"))?;
    tls.flush().ok();

    let mut raw = Vec::with_capacity(8192);
    let mut buf = [0u8; 8192];
    loop {
        match tls.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&buf[..n]);
                if raw.len() > 64 * 1024 * 1024 {
                    return Err("phản hồi quá lớn".into());
                }
            }
            Err(_) => break,
        }
    }
    if raw.is_empty() {
        return Err("không nhận được dữ liệu".into());
    }

    let idx = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "phản hồi HTTP không hợp lệ".to_string())?;
    let head = String::from_utf8_lossy(&raw[..idx]).to_string();
    let body_raw = raw[idx + 4..].to_vec();

    let mut lines = head.lines();
    let status_line = lines.next().unwrap_or("");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("status không đọc được ({status_line})"))?;
    let mut headers = Vec::new();
    for l in lines {
        if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    let chunked = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
    });
    let body = if chunked {
        dechunk(&body_raw)
    } else {
        body_raw
    };
    Ok((status, headers, body))
}

fn dechunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else { break };
        let size_str = String::from_utf8_lossy(&data[..pos]).to_string();
        let size_str = size_str.split(';').next().unwrap_or("").trim().to_string();
        let Ok(size) = usize::from_str_radix(&size_str, 16) else { break };
        if size == 0 {
            break;
        }
        let start = pos + 2;
        let end = (start + size).min(data.len());
        out.extend_from_slice(&data[start..end]);
        if end + 2 > data.len() {
            break;
        }
        data = &data[end + 2..];
    }
    out
}

/// So sánh phiên bản kiểu 1.0.10 > 1.0.9.
pub fn parse_version(s: &str) -> Vec<u32> {
    s.trim_start_matches(['v', 'V'])
        .split(['.', '-', '+'])
        .map(|p| p.parse::<u32>().unwrap_or(0))
        .collect()
}

fn is_newer(latest: &[u32], current: &[u32]) -> bool {
    let n = latest.len().max(current.len());
    for i in 0..n {
        let a = *latest.get(i).unwrap_or(&0);
        let b = *current.get(i).unwrap_or(&0);
        if a != b {
            return a > b;
        }
    }
    false
}

/// Hoi GitHub xem có bản mới không. `Ok(None)` = đang là mới nhất.
pub fn check(timeout: Duration) -> Result<Option<Release>, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let (status, body) = https_get(&url, timeout)?;
    if status == 404 {
        return Ok(None); // chưa có release nào
    }
    if status != 200 {
        return Err(format!("GitHub API trả HTTP {status}"));
    }
    let v: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| format!("JSON: {e}"))?;
    let tag = v
        .get("tag_name")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    if tag.is_empty() {
        return Ok(None);
    }
    let current = parse_version(env!("CARGO_PKG_VERSION"));
    let latest = parse_version(&tag);
    if !is_newer(&latest, &current) {
        return Ok(None);
    }

    let mut asset_url = String::new();
    let mut asset_size = 0u64;
    if let Some(arr) = v.get("assets").and_then(|a| a.as_array()) {
        for a in arr {
            let name = a.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if name.to_ascii_lowercase().ends_with(ASSET_HINT) {
                asset_url = a
                    .get("browser_download_url")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .to_string();
                asset_size = a.get("size").and_then(|x| x.as_u64()).unwrap_or(0);
                break;
            }
        }
    }
    if asset_url.is_empty() {
        return Err(format!("release {tag} thiếu file .exe"));
    }

    Ok(Some(Release {
        tag,
        version: latest,
        asset_url,
        asset_size,
        notes: v
            .get("body")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .chars()
            .take(400)
            .collect(),
    }))
}

pub fn update_dir() -> PathBuf {
    let base = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| ".".into());
    PathBuf::from(base).join("TRUONGPHATTOOL").join("update")
}

/// Tải asset về thư mục update. Trả đường dẫn file mới.
pub fn download(rel: &Release, timeout: Duration) -> Result<PathBuf, String> {
    let dir = update_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("tạo {}: {e}", dir.display()))?;
    let name = format!("TRUONGPHATDPI-{}.exe", rel.tag.trim_start_matches(['v', 'V']));
    let dst = dir.join(name);

    let (status, body) = https_get(&rel.asset_url, timeout)?;
    if status != 200 {
        return Err(format!("tải EXE: HTTP {status}"));
    }
    if body.len() < 1_000_000 {
        return Err(format!("file tải về quá nhỏ ({} byte)", body.len()));
    }
    // Kiểm tra header PE: tránh trường hợp tải phải trang lỗi HTML mà vẫn
    // ghi đè EXE (app sẽ không mở lại được).
    if body.len() < 64 || &body[0..2] != b"MZ" {
        return Err("file tải về không phải EXE (thiếu header MZ)".into());
    }
    std::fs::write(&dst, &body).map_err(|e| format!("ghi {}: {e}", dst.display()))?;
    Ok(dst)
}

/// Thay EXE đang chạy bằng `new_exe` rồi mở lại. Hàm này KHÔNG trả về khi
/// thành công (process::exit), vì app phải nhường file cho script.
pub fn install_and_restart(new_exe: &Path) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = update_dir();
    std::fs::create_dir_all(&dir).ok();
    let script = dir.join("update.cmd");

    let q = |p: &Path| format!("\"{}\"", p.display());
    let body = format!(
        "@echo off\r\n\
         setlocal\r\n\
         set \"APP={app}\"\r\n\
         set \"NEW={new}\"\r\n\
         :wait\r\n\
         tasklist /FI \"PID eq {pid}\" 2>nul | find \"{pid}\" >nul\r\n\
         if not errorlevel 1 (\r\n\
         \x20 ping -n 2 127.0.0.1 >nul\r\n\
         \x20 goto wait\r\n\
         )\r\n\
         move /Y \"%APP%\" \"%APP%.bak\" >nul 2>&1\r\n\
         move /Y \"%NEW%\" \"%APP%\" >nul 2>&1\r\n\
         if exist \"%APP%\" (\r\n\
         \x20 del /Q \"%APP%.bak\" >nul 2>&1\r\n\
         \x20 start \"\" \"%APP%\"\r\n\
         )\r\n\
         del /Q \"%~f0\" >nul 2>&1\r\n",
        app = current.display(),
        new = new_exe.display(),
        pid = std::process::id(),
    );
    std::fs::write(&script, body).map_err(|e| format!("ghi script: {e}"))?;
    let _ = q;

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        std::process::Command::new("cmd")
            .args(["/C", "start", "", "/MIN"])
            .arg(&script)
            .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
            .spawn()
            .map_err(|e| format!("chạy script: {e}"))?;
    }
    crate::elevate::log(&format!(
        "update: chuyen sang {} va khoi dong lai",
        new_exe.display()
    ));
    std::thread::sleep(Duration::from_millis(400));
    std::process::exit(0);
}

/// Dọn file `.bak` còn sót lại từ lần cập nhật trước.
pub fn cleanup_leftovers() {
    if let Ok(exe) = std::env::current_exe() {
        let bak = PathBuf::from(format!("{}.bak", exe.display()));
        let _ = std::fs::remove_file(bak);
    }
}
