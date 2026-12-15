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

use std::io::{BufWriter, Read, Write};
use std::net::ToSocketAddrs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// Repo phát hành.
pub const REPO: &str = "namhbcf1/TRUONGPHATDPI";
/// Tên file EXE trong mỗi Release.
const ASSET_HINT: &str = ".exe";

#[derive(Default)]
pub struct DownloadProgress {
    pub downloaded: AtomicU64,
    pub total: AtomicU64,
}

#[derive(Clone, Debug)]
pub struct Release {
    pub tag: String,
    pub asset_url: String,
    pub asset_size: u64,
    pub notes: String,
}

pub(crate) fn tls_config() -> Arc<ClientConfig> {
    static TLS_CFG: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    Arc::clone(TLS_CFG.get_or_init(|| {
        let mut roots = RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        Arc::new(
            ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        )
    }))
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

fn open_tls_get(
    host: &str,
    port: u16,
    path: &str,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<StreamOwned<ClientConnection, std::net::TcpStream>, String> {
    let sn = ServerName::try_from(host.to_string()).map_err(|e| e.to_string())?;
    let conn = ClientConnection::new(tls_config(), sn).map_err(|e| e.to_string())?;

    let mut last_err = String::from("không phân giải được tên miền");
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
        match std::net::TcpStream::connect_timeout(addr, connect_timeout) {
            Ok(s) => {
                sock = Some(s);
                break;
            }
            Err(e) => last_err = format!("kết nối {addr}: {e}"),
        }
    }
    let sock = sock.ok_or(last_err)?;
    sock.set_read_timeout(Some(io_timeout)).ok();
    sock.set_write_timeout(Some(io_timeout)).ok();

    let mut tls = StreamOwned::new(conn, sock);
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}\r\n\
         User-Agent: TRUONGPHATDPI-updater\r\n\
         Accept: application/vnd.github+json, application/octet-stream\r\n\
         Connection: close\r\n\r\n"
    );
    tls.write_all(req.as_bytes()).map_err(|e| format!("ghi: {e}"))?;
    tls.flush().ok();
    Ok(tls)
}

fn parse_http_head(head_bytes: &[u8]) -> Result<(u16, Vec<(String, String)>), String> {
    let head = String::from_utf8_lossy(head_bytes);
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
    Ok((status, headers))
}

fn resolve_redirect(host: &str, headers: &[(String, String)]) -> Result<String, String> {
    let loc = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("location"))
        .map(|(_, v)| v.clone())
        .ok_or_else(|| "redirect thiếu Location".to_string())?;
    Ok(if loc.starts_with("http") {
        loc
    } else if let Some(rest) = loc.strip_prefix('/') {
        format!("https://{host}{rest}")
    } else {
        format!("https://{host}/{loc}")
    })
}

fn http_once(
    host: &str,
    port: u16,
    path: &str,
    timeout: Duration,
) -> Result<(u16, Vec<(String, String)>, Vec<u8>), String> {
    let conn_timeout = timeout.min(Duration::from_secs(8));
    let mut tls = open_tls_get(host, port, path, conn_timeout, timeout)?;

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
    let (status, headers) = parse_http_head(&raw[..idx])?;
    let body_raw = raw[idx + 4..].to_vec();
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

/// Kiểm tra phiên bản mới qua redirect của github.com (không bị giới hạn 60 req/giờ như api.github.com).
fn check_via_redirect(timeout: Duration) -> Result<Option<Release>, String> {
    let path = format!("/{REPO}/releases/latest");
    let (status, headers, _body) = http_once("github.com", 443, &path, timeout)?;
    if status == 404 {
        return Ok(None);
    }
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        return Err(format!("github.com redirect trả HTTP {status}"));
    }
    let loc = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("location"))
        .map(|(_, v)| v.as_str())
        .ok_or_else(|| "redirect thiếu Location".to_string())?;
    let tag = loc
        .rsplit("/tag/")
        .next()
        .map(|s| s.split(['?', '#']).next().unwrap_or("").trim())
        .unwrap_or("")
        .to_string();
    if tag.is_empty() || tag == loc {
        return Ok(None);
    }
    let current = parse_version(env!("CARGO_PKG_VERSION"));
    let latest = parse_version(&tag);
    if !is_newer(&latest, &current) {
        return Ok(None);
    }
    let asset_url = format!("https://github.com/{REPO}/releases/download/{tag}/TRUONGPHATDPI.exe");
    Ok(Some(Release {
        tag,
        asset_url,
        asset_size: 0,
        notes: String::new(),
    }))
}

/// Hoi GitHub xem có bản mới không. `Ok(None)` = đang là mới nhất.
/// Ưu tiên redirect của github.com (không dính rate-limit 403), dự phòng api.github.com.
pub fn check(timeout: Duration) -> Result<Option<Release>, String> {
    if let Ok(res) = check_via_redirect(timeout) {
        return Ok(res);
    }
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

/// Tải asset kiểu stream thẳng ra đĩa kèm tiến trình trực tiếp.
pub fn download_with_progress(rel: &Release, progress: &DownloadProgress) -> Result<PathBuf, String> {
    let dir = update_dir();
    std::fs::create_dir_all(&dir).map_err(|e| format!("tạo {}: {e}", dir.display()))?;
    let name = format!("TRUONGPHATDPI-{}.exe", rel.tag.trim_start_matches(['v', 'V']));
    let dst = dir.join(&name);
    let tmp = dir.join(format!("{name}.tmp"));

    progress.downloaded.store(0, Ordering::Relaxed);
    progress.total.store(rel.asset_size, Ordering::Relaxed);

    let mut current = rel.asset_url.clone();
    for _ in 0..6 {
        let (host, port, path) = split_url(&current)?;
        let mut tls = open_tls_get(&host, port, &path, Duration::from_secs(8), Duration::from_secs(20))?;

        let mut head_buf = Vec::with_capacity(4096);
        let mut chunk = [0u8; 4096];
        let mut split_at = None;
        while split_at.is_none() {
            let n = tls.read(&mut chunk).map_err(|e| format!("đọc header: {e}"))?;
            if n == 0 {
                return Err("phản hồi HTTP đóng sớm".into());
            }
            head_buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = head_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                split_at = Some(pos);
            } else if head_buf.len() > 64 * 1024 {
                return Err("HTTP header quá lớn".into());
            }
        }
        let idx = split_at.unwrap();
        let (status, headers) = parse_http_head(&head_buf[..idx])?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            current = resolve_redirect(&host, &headers)?;
            continue;
        }
        if status != 200 {
            return Err(format!("tải EXE: HTTP {status}"));
        }

        let is_chunked = headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding") && v.to_ascii_lowercase().contains("chunked")
        });
        if is_chunked {
            drop(tls);
            let (st, body) = https_get(&current, Duration::from_secs(180))?;
            if st != 200 {
                return Err(format!("tải EXE: HTTP {st}"));
            }
            if body.len() < 1_000_000 {
                return Err(format!("file tải về quá nhỏ ({} byte)", body.len()));
            }
            if rel.asset_size > 0 && (body.len() as u64) != rel.asset_size {
                return Err(format!(
                    "file tải về không đủ dung lượng ({}/{} byte)",
                    body.len(),
                    rel.asset_size
                ));
            }
            if body.len() < 64 || &body[0..2] != b"MZ" {
                return Err("file tải về không phải EXE (thiếu header MZ)".into());
            }
            progress.total.store(body.len() as u64, Ordering::Relaxed);
            progress.downloaded.store(body.len() as u64, Ordering::Relaxed);
            std::fs::write(&tmp, &body).map_err(|e| format!("ghi {}: {e}", tmp.display()))?;
            let _ = std::fs::remove_file(&dst);
            std::fs::rename(&tmp, &dst).map_err(|e| format!("đổi tên {}: {e}", dst.display()))?;
            return Ok(dst);
        }

        let content_len = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
            .and_then(|(_, v)| v.trim().parse::<u64>().ok());
        let expected = content_len
            .or((rel.asset_size > 0).then_some(rel.asset_size))
            .unwrap_or(0);
        progress.total.store(expected, Ordering::Relaxed);
        progress.downloaded.store(0, Ordering::Relaxed);

        let file = std::fs::File::create(&tmp).map_err(|e| format!("tạo {}: {e}", tmp.display()))?;
        let mut writer = BufWriter::with_capacity(128 * 1024, file);
        let mut written: u64 = 0;
        let mut first_two = [0u8; 2];
        let mut first_len = 0usize;

        let write_res = (|| -> Result<(), String> {
            let initial = &head_buf[idx + 4..];
            if !initial.is_empty() {
                for &b in initial.iter().take(2 - first_len) {
                    first_two[first_len] = b;
                    first_len += 1;
                }
                writer
                    .write_all(initial)
                    .map_err(|e| format!("ghi file: {e}"))?;
                written += initial.len() as u64;
                progress
                    .downloaded
                    .fetch_add(initial.len() as u64, Ordering::Relaxed);
            }

            let mut buf = vec![0u8; 65536];
            loop {
                match tls.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let slice = &buf[..n];
                        if first_len < 2 {
                            for &b in slice.iter().take(2 - first_len) {
                                first_two[first_len] = b;
                                first_len += 1;
                            }
                        }
                        writer
                            .write_all(slice)
                            .map_err(|e| format!("ghi file: {e}"))?;
                        written += n as u64;
                        progress.downloaded.fetch_add(n as u64, Ordering::Relaxed);
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::UnexpectedEof
                            && expected > 0
                            && written == expected =>
                    {
                        break;
                    }
                    Err(e) => return Err(format!("tải EXE: {e}")),
                }
            }
            writer.flush().map_err(|e| format!("flush file: {e}"))?;
            Ok(())
        })();

        drop(writer);
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if written < 1_000_000 {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("file tải về quá nhỏ ({written} byte)"));
        }
        if expected > 0 && written != expected {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!(
                "file tải về không đủ dung lượng ({written}/{expected} byte)"
            ));
        }
        if first_len < 2 || &first_two != b"MZ" {
            let _ = std::fs::remove_file(&tmp);
            return Err("file tải về không phải EXE (thiếu header MZ)".into());
        }

        let _ = std::fs::remove_file(&dst);
        std::fs::rename(&tmp, &dst).map_err(|e| format!("đổi tên {}: {e}", dst.display()))?;
        return Ok(dst);
    }

    Err("quá nhiều redirect".into())
}

/// Tải asset về thư mục update. Trả đường dẫn file mới.
#[allow(dead_code)]
pub fn download(rel: &Release, _timeout: Duration) -> Result<PathBuf, String> {
    download_with_progress(rel, &DownloadProgress::default())
}

fn ps_escape(s: &str) -> String {
    s.replace('\'', "''")
}

fn build_ps_script(app: &Path, new_exe: &Path, pid: u32, start_minimized: bool) -> String {
    let app_esc = ps_escape(&app.display().to_string());
    let new_esc = ps_escape(&new_exe.display().to_string());
    let launch = if start_minimized {
        "Start-Process -FilePath $app -ArgumentList '--minimized'"
    } else {
        "Start-Process -FilePath $app"
    };
    format!(
        "\u{FEFF}$ErrorActionPreference = 'SilentlyContinue'\r\n\
         $app = '{app_esc}'\r\n\
         $new = '{new_esc}'\r\n\
         Wait-Process -Id {pid} -Timeout 15 -ErrorAction SilentlyContinue\r\n\
         $moved = $false\r\n\
         for ($i = 0; $i -lt 25; $i++) {{\r\n\
         \x20 Move-Item -LiteralPath $app -Destination \"$app.bak\" -Force -ErrorAction SilentlyContinue\r\n\
         \x20 if (-not (Test-Path -LiteralPath $app)) {{ $moved = $true; break }}\r\n\
         \x20 Start-Sleep -Milliseconds 150\r\n\
         }}\r\n\
         if ($moved) {{\r\n\
         \x20 Copy-Item -LiteralPath $new -Destination $app -Force -ErrorAction SilentlyContinue\r\n\
         \x20 if (Test-Path -LiteralPath $app) {{\r\n\
         \x20   Remove-Item -LiteralPath $new -Force -ErrorAction SilentlyContinue\r\n\
         \x20   Remove-Item -LiteralPath \"$app.bak\" -Force -ErrorAction SilentlyContinue\r\n\
         \x20   {launch}\r\n\
         \x20 }} else {{\r\n\
         \x20   Move-Item -LiteralPath \"$app.bak\" -Destination $app -Force -ErrorAction SilentlyContinue\r\n\
         \x20 }}\r\n\
         }}\r\n\
         Remove-Item -LiteralPath $MyInvocation.MyCommand.Path -Force -ErrorAction SilentlyContinue\r\n"
    )
}

/// Thay EXE đang chạy bằng `new_exe` rồi mở lại (tùy chọn giữ ở khay hệ thống).
pub fn install_and_restart_ext(new_exe: &Path, start_minimized: bool) -> Result<(), String> {
    let current = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dir = update_dir();
    std::fs::create_dir_all(&dir).ok();
    let script = dir.join("update.ps1");

    let body = build_ps_script(&current, new_exe, std::process::id(), start_minimized);
    std::fs::write(&script, body).map_err(|e| format!("ghi script: {e}"))?;

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-WindowStyle",
                "Hidden",
                "-File",
            ])
            .arg(&script)
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("chạy script: {e}"))?;
    }
    crate::elevate::log(&format!(
        "update: chuyen sang {} (minimized={start_minimized}) va khoi dong lai",
        new_exe.display()
    ));
    std::process::exit(0);
}

/// Thay EXE đang chạy bằng `new_exe` rồi mở lại. Hàm này KHÔNG trả về khi
/// thành công (process::exit), vì app phải nhường file cho script.
pub fn install_and_restart(new_exe: &Path) -> Result<(), String> {
    install_and_restart_ext(new_exe, false)
}

/// Dọn file `.bak` còn sót lại từ lần cập nhật trước.
pub fn cleanup_leftovers() {
    if let Ok(exe) = std::env::current_exe() {
        let bak = PathBuf::from(format!("{}.bak", exe.display()));
        let _ = std::fs::remove_file(bak);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison_handles_multi_digit_parts() {
        assert!(is_newer(&parse_version("v1.3.0"), &parse_version("1.2.9")));
        assert!(is_newer(&parse_version("v1.2.10"), &parse_version("1.2.9")));
        assert!(!is_newer(&parse_version("v1.2.9"), &parse_version("1.2.9")));
        assert!(!is_newer(&parse_version("v1.2.8"), &parse_version("1.2.9")));
    }

    #[test]
    fn ps_script_escapes_single_quotes_and_supports_minimized() {
        let app = Path::new(r"C:\Users\O'Neil\Đồ Chơi\TRUONGPHATDPI.exe");
        let new_exe = Path::new(r"C:\Users\O'Neil\AppData\Local\TRUONGPHATTOOL\update\TRUONGPHATDPI-1.3.0.exe");
        let script_min = build_ps_script(app, new_exe, 4242, true);
        assert!(script_min.starts_with('\u{FEFF}'));
        assert!(script_min.contains(r"C:\Users\O''Neil\Đồ Chơi\TRUONGPHATDPI.exe"));
        assert!(script_min.contains("Wait-Process -Id 4242"));
        assert!(script_min.contains("Start-Process -FilePath $app -ArgumentList '--minimized'"));

        let script_normal = build_ps_script(app, new_exe, 4242, false);
        assert!(script_normal.contains("Start-Process -FilePath $app\r\n"));
        assert!(!script_normal.contains("--minimized"));
    }
}
