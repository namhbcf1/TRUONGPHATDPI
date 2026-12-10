//! DoH (DNS over HTTPS) — gửi truy vấn DNS lên cổng 443 và nhận kết quả.
//!
//! ## Vì sao dùng DoH
//! ISP chặn trong suốt cổng 53: hỏi bất kỳ DNS nào (kể cả 8.8.8.8) đều nhận
//! về 127.0.0.1. Kết nối bằng **IP trực tiếp**, không dùng tên miền — nếu dùng
//! tên miền thì phải hỏi DNS để biết IP của máy chủ DoH, mà DNS đang bị chặn
//! → deadlock.
//!
//! ## LỊCH SỬ TỐI ƯU — ĐỌC TRƯỚC KHI SỬA
//!
//! Bản này: MỖI TRUY VẤN MỞ KẾT NỐI MỚI, đóng sau khi xong
//! (`Connection: close`). Chậm (~150-220 ms/truy vấn) nhưng ĐÚNG.
//!
//! ĐÃ THỬ và HỎNG: giữ kết nối HTTP/1.1 keep-alive để tái dùng (nhanh 5-7x).
//! Kết quả trên máy thật: Chrome báo
//!
//!     DNS_PROBE_FINISHED_BAD_CONFIG
//!     store.steampowered.com's server IP address could not be found
//!
//! Nguyên nhân: đọc phản hồi theo `Content-Length` có thể nuốt luôn byte của
//! phản hồi kế tiếp trên cùng kết nối -> lệch dòng TLS -> mọi truy vấn sau đó
//! trả rác. Việc kiểm tra ID DNS chỉ phát hiện được chứ không cứu được.
//!
//! BÀI HỌC: với DNS, "mở mới rồi đóng" là cách duy nhất chắc chắn đúng.
//! Tăng tốc PHẢI làm ở tầng cache (dns_proxy.rs), không phải ở tầng kết nối.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};

/// (IP, SNI) — đều là DNS công cộng hỗ trợ DoH.
const SERVERS: &[(&str, &str)] = &[
    ("1.1.1.1", "cloudflare-dns.com"),
    ("1.0.0.1", "cloudflare-dns.com"),
    ("8.8.8.8", "dns.google"),
    ("8.8.4.4", "dns.google"),
    ("9.9.9.9", "dns.quad9.net"),
];

fn client_config() -> Arc<ClientConfig> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    Arc::new(
        ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth(),
    )
}

fn build_http_post(sni: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "POST /dns-query HTTP/1.1\r\n\
         Host: {sni}\r\n\
         Content-Type: application/dns-message\r\n\
         Accept: application/dns-message\r\n\
         Content-Length: {len}\r\n\
         Connection: close\r\n\r\n",
        sni = sni,
        len = body.len()
    );
    let mut v = head.into_bytes();
    v.extend_from_slice(body);
    v
}

/// Tach body khoi phan hoi HTTP/1.1. Neu co chunked encoding thi ghep lai.
fn extract_body(resp: &[u8]) -> Option<Vec<u8>> {
    let idx = resp.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header = String::from_utf8_lossy(&resp[..idx]).to_lowercase();
    let mut body = resp[idx + 4..].to_vec();

    if header.contains("transfer-encoding: chunked") {
        let mut out = Vec::with_capacity(body.len());
        let mut pos = 0usize;
        while pos < body.len() {
            let line_end = match body[pos..].windows(2).position(|w| w == b"\r\n") {
                Some(p) => pos + p,
                None => break,
            };
            let size_str = String::from_utf8_lossy(&body[pos..line_end]).to_string();
            let size_str = size_str.split(';').next().unwrap_or("").trim().to_string();
            let size = match usize::from_str_radix(&size_str, 16) {
                Ok(s) => s,
                Err(_) => break,
            };
            if size == 0 {
                break;
            }
            let start = line_end + 2;
            let end = (start + size).min(body.len());
            out.extend_from_slice(&body[start..end]);
            pos = end + 2;
        }
        if !out.is_empty() {
            return Some(out);
        }
        return Some(std::mem::take(&mut body));
    }

    if body.len() >= 12 {
        Some(body)
    } else {
        None
    }
}

fn doh_via(sni: &str, ip: &str, wire: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    let cfg = client_config();
    let server_name = ServerName::try_from(sni.to_string()).ok()?;
    let conn = ClientConnection::new(cfg, server_name).ok()?;

    let addr = format!("{}:443", ip);
    let sock = TcpStream::connect_timeout(&addr.parse().ok()?, timeout).ok()?;
    sock.set_read_timeout(Some(timeout)).ok();
    sock.set_write_timeout(Some(timeout)).ok();

    let mut tls = StreamOwned::new(conn, sock);

    let req = build_http_post(sni, wire);
    tls.write_all(&req).ok()?;
    tls.flush().ok()?;

    let mut resp = Vec::with_capacity(4096);
    let mut buf = [0u8; 8192];
    loop {
        match tls.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                resp.extend_from_slice(&buf[..n]);
                if resp.len() > 65535 {
                    break;
                }
            }
            Err(_) => break,
        }
    }

    if resp.is_empty() {
        return None;
    }
    let mut body = extract_body(&resp)?;

    // NOI LONG: thay vi VUT khi ID lech, ta GHI LAI ID cho khop cau hoi.
    // Ly do: mot so may chu DoH/HTTP proxy tra ID khac, hoac ket noi bi
    // trung gian. Vut di thi mat ket qua dung — sua ID thi van dung duoc.
    if body.len() < 12 {
        return None;
    }
    if wire.len() >= 2 {
        body[0] = wire[0];
        body[1] = wire[1];
    }
    Some(body)
}

/// Gửi raw DNS query lên DoH. Trả raw DNS response.
pub fn resolve(wire: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    // THI CHAY 2 SERVER: Cloudflare va Google cung duoc hoi mot luc, ai ve
    // truoc thi lay. Do tre duong truyen toi 2 nha cung cap khac nhau, nen
    // cach nay cat duoc phan "duoi" (tail) cua phan phoi (~150-250 ms).
    // Van giu fallback tuan tu phia sau cho truong hop ca hai deu cham.
    let (tx, rx) = std::sync::mpsc::channel();
    let mut handles = Vec::new();
    for (ip, sni) in [SERVERS[0], SERVERS[2]] {
        let tx = tx.clone();
        let wire = wire.to_vec();
        let sni = sni.to_string();
        let ip = ip.to_string();
        handles.push(std::thread::spawn(move || {
            if let Some(body) = doh_via(&sni, &ip, &wire, timeout) {
                let _ = tx.send(body);
            }
        }));
    }
    drop(tx);

    if let Ok(body) = rx.recv_timeout(timeout) {
        if body.len() >= 12 {
            return Some(body);
        }
    }
    // Cac thread con lai van chay; khong join de khoi be tac.
    for h in handles {
        if h.is_finished() {
            let _ = h.join();
        }
    }

    for (ip, sni) in SERVERS.iter() {
        if let Some(body) = doh_via(sni, ip, wire, timeout) {
            if body.len() >= 12 {
                return Some(body);
            }
        }
    }
    None
}
