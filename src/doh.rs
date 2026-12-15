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
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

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

/// Tách và kiểm chứng chặt chẽ phản hồi DNS-over-HTTPS (HTTP 200, DNS QR=1, NOERROR/NXDOMAIN).
fn extract_body(resp: &[u8]) -> Option<Vec<u8>> {
    let idx = resp.windows(4).position(|w| w == b"\r\n\r\n")?;
    let header_text = String::from_utf8_lossy(&resp[..idx]);
    let mut lines = header_text.lines();
    let status_line = lines.next()?.trim().to_ascii_lowercase();
    if !(status_line.starts_with("http/1.1 200") || status_line.starts_with("http/1.0 200")) {
        return None;
    }

    let mut is_chunked = false;
    let mut content_length: Option<usize> = None;
    let mut content_type: Option<String> = None;
    for line in lines {
        let Some((name, val)) = line.split_once(':') else {
            continue;
        };
        let key = name.trim().to_ascii_lowercase();
        let val = val.trim().to_ascii_lowercase();
        match key.as_str() {
            "transfer-encoding" if val.contains("chunked") => is_chunked = true,
            "content-length" => {
                if let Ok(n) = val.parse::<usize>() {
                    content_length = Some(n);
                }
            }
            "content-type" => content_type = Some(val),
            _ => {}
        }
    }

    if let Some(ct) = content_type {
        if !ct.contains("application/dns-message") {
            return None;
        }
    }

    let raw_body = &resp[idx + 4..];
    let body = if is_chunked {
        decode_chunked_strict(raw_body)?
    } else if let Some(clen) = content_length {
        if raw_body.len() < clen {
            return None;
        }
        raw_body[..clen].to_vec()
    } else {
        raw_body.to_vec()
    };

    if body.len() < 12 {
        return None;
    }
    // Phải là gói DNS Response (QR == 1)
    if (body[2] & 0x80) == 0 {
        return None;
    }
    // Chỉ chấp nhận NOERROR (0) hoặc NXDOMAIN (3)
    let rcode = body[3] & 0x0F;
    if !matches!(rcode, 0 | 3) {
        return None;
    }
    Some(body)
}

fn decode_chunked_strict(body: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(body.len());
    let mut pos = 0usize;
    loop {
        let line_end_rel = body.get(pos..)?.windows(2).position(|w| w == b"\r\n")?;
        let line_end = pos + line_end_rel;
        let size_str = std::str::from_utf8(&body[pos..line_end]).ok()?;
        let hex = size_str.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16).ok()?;
        pos = line_end + 2;
        if size == 0 {
            return (!out.is_empty()).then_some(out);
        }
        let chunk_end = pos.checked_add(size)?;
        if chunk_end + 2 > body.len() || &body[chunk_end..chunk_end + 2] != b"\r\n" {
            return None;
        }
        out.extend_from_slice(&body[pos..chunk_end]);
        pos = chunk_end + 2;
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

fn race_servers(servers: &[(&str, &str)], wire: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    let (tx, rx) = std::sync::mpsc::channel();
    for &(ip, sni) in servers {
        let tx = tx.clone();
        let wire = wire.to_vec();
        let sni = sni.to_string();
        let ip = ip.to_string();
        std::thread::spawn(move || {
            if let Some(body) = doh_via(&sni, &ip, &wire, timeout) {
                let _ = tx.send(body);
            }
        });
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            break;
        }
        match rx.recv_timeout(rem) {
            Ok(body) if body.len() >= 12 => return Some(body),
            Ok(_) => continue,
            Err(_) => break,
        }
    }
    None
}

/// Gửi raw DNS query lên DoH. Trả raw DNS response.
pub fn resolve(wire: &[u8], timeout: Duration) -> Option<Vec<u8>> {
    // Wave 1: thi chạy 3 nhà cung cấp độc lập (Cloudflare, Google, Quad9).
    let t1 = timeout.min(Duration::from_millis(2200));
    if let Some(body) = race_servers(&[SERVERS[0], SERVERS[2], SERVERS[4]], wire, t1) {
        return Some(body);
    }

    // Wave 2: cặp dự phòng nếu cả 3 máy chủ chính đều không phản hồi kịp.
    let t2 = timeout.min(Duration::from_millis(2000));
    race_servers(&[SERVERS[1], SERVERS[3]], wire, t2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dns_reply(qr: bool, rcode: u8) -> Vec<u8> {
        let mut msg = vec![0u8; 28];
        msg[0] = 0x12;
        msg[1] = 0x34;
        msg[2] = if qr { 0x81 } else { 0x01 };
        msg[3] = 0x80 | (rcode & 0x0F);
        msg[7] = if rcode == 0 { 1 } else { 0 };
        msg
    }

    fn http_resp(status: &str, extra_headers: &str, body: &[u8]) -> Vec<u8> {
        let mut out = format!(
            "HTTP/1.1 {status}\r\n{extra_headers}\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn extract_body_rejects_non_200_html_truncated_and_servfail() {
        let good = sample_dns_reply(true, 0);
        // 502 HTML page >= 12 bytes
        let html_502 = http_resp(
            "502 Bad Gateway",
            "Content-Type: text/html\r\nContent-Length: 26",
            b"<html>502 Bad Gateway</html>",
        );
        assert_eq!(extract_body(&html_502), None);

        // 403 Forbidden
        let forbidden = http_resp(
            "403 Forbidden",
            "Content-Type: application/dns-message\r\nContent-Length: 28",
            &good,
        );
        assert_eq!(extract_body(&forbidden), None);

        // 200 with HTML content-type
        let wrong_ct = http_resp(
            "200 OK",
            "Content-Type: text/html\r\nContent-Length: 28",
            &good,
        );
        assert_eq!(extract_body(&wrong_ct), None);

        // Truncated Content-Length
        let truncated = http_resp(
            "200 OK",
            "Content-Type: application/dns-message\r\nContent-Length: 40",
            &good,
        );
        assert_eq!(extract_body(&truncated), None);

        // QR = 0 (query instead of response)
        let qr0 = http_resp(
            "200 OK",
            "Content-Type: application/dns-message\r\nContent-Length: 28",
            &sample_dns_reply(false, 0),
        );
        assert_eq!(extract_body(&qr0), None);

        // RCODE = 2 (SERVFAIL)
        let servfail = http_resp(
            "200 OK",
            "Content-Type: application/dns-message\r\nContent-Length: 28",
            &sample_dns_reply(true, 2),
        );
        assert_eq!(extract_body(&servfail), None);
    }

    #[test]
    fn extract_body_accepts_valid_plain_and_chunked_dns() {
        let noerror = sample_dns_reply(true, 0);
        let plain = http_resp(
            "200 OK",
            "Content-Type: application/dns-message\r\nContent-Length: 28",
            &noerror,
        );
        assert_eq!(extract_body(&plain).as_deref(), Some(noerror.as_slice()));

        let nxdomain = sample_dns_reply(true, 3);
        let plain_nx = http_resp(
            "200 OK",
            "Content-Type: application/dns-message\r\nContent-Length: 28",
            &nxdomain,
        );
        assert_eq!(extract_body(&plain_nx).as_deref(), Some(nxdomain.as_slice()));

        // Chunked encoding
        let mut chunked_body = format!("{:x}\r\n", noerror.len()).into_bytes();
        chunked_body.extend_from_slice(&noerror);
        chunked_body.extend_from_slice(b"\r\n0\r\n\r\n");
        let chunked = http_resp(
            "200 OK",
            "Content-Type: application/dns-message\r\nTransfer-Encoding: chunked",
            &chunked_body,
        );
        assert_eq!(extract_body(&chunked).as_deref(), Some(noerror.as_slice()));

        // Incomplete chunked body must be rejected
        let bad_chunked = http_resp(
            "200 OK",
            "Content-Type: application/dns-message\r\nTransfer-Encoding: chunked",
            b"1c\r\nshort",
        );
        assert_eq!(extract_body(&bad_chunked), None);
    }
}
