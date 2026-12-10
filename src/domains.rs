//! Danh sach ten mien Steam + chan doan.
//!
//! Muc dich: khi Steam khong vao duoc, biet CHINH XAC cai gi hong —
//! DNS bi dau doc? TCP bi chan? TLS bi chan? Hay chi la cache cua trinh duyet.

use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Core,
    Community,
    Cdn,
    Optional,
}

impl Group {
    fn name(&self) -> &'static str {
        match self {
            Group::Core => "CORE",
            Group::Community => "COMMUNITY",
            Group::Cdn => "CDN",
            Group::Optional => "OPTIONAL",
        }
    }
    fn hard(&self) -> bool {
        matches!(self, Group::Core | Group::Community)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Ok,
    DnsPoisoned,
    NoDns,
    NoDnsApex,
    TlsFail,
}

pub struct DomainRow {
    pub domain: &'static str,
    pub group: Group,
    pub state: State,
    pub ip: String,
    pub detail: String,
}

/// (domain, group, ghi chu). Ghi chu bat dau bang "*" = apex khong co A record.
pub const DOMAINS: &[(&str, Group, &str)] = &[
    ("store.steampowered.com", Group::Core, "trang cửa hàng"),
    ("steampowered.com", Group::Core, "apex"),
    ("api.steampowered.com", Group::Core, "API"),
    ("login.steampowered.com", Group::Core, "đăng nhập"),
    ("checkout.steampowered.com", Group::Core, "thanh toán"),
    ("help.steampowered.com", Group::Core, "trợ giúp"),
    ("steamcommunity.com", Group::Community, "cộng đồng"),
    ("www.steamcommunity.com", Group::Community, ""),
    ("steamcommunity-a.akamaihd.net", Group::Community, "asset"),
    ("cdn.steamcommunity.com", Group::Community, ""),
    ("steam-chat.com", Group::Community, "chat"),
    ("steam.tv", Group::Community, "stream"),
    ("cdn.akamai.steamstatic.com", Group::Cdn, ""),
    ("cdn.cloudflare.steamstatic.com", Group::Cdn, ""),
    ("community.akamai.steamstatic.com", Group::Cdn, ""),
    ("community.cloudflare.steamstatic.com", Group::Cdn, ""),
    ("community.steamstatic.com", Group::Cdn, ""),
    ("shared.akamai.steamstatic.com", Group::Cdn, ""),
    ("shared.cloudflare.steamstatic.com", Group::Cdn, ""),
    ("avatars.akamai.steamstatic.com", Group::Cdn, "ảnh đại diện"),
    ("avatars.cloudflare.steamstatic.com", Group::Cdn, "ảnh đại diện"),
    ("store.akamai.steamstatic.com", Group::Cdn, ""),
    ("steamcdn-a.akamaihd.net", Group::Cdn, ""),
    ("steamstore-a.akamaihd.net", Group::Cdn, ""),
    ("media.steampowered.com", Group::Cdn, ""),
    ("media.steamstatic.com", Group::Cdn, ""),
    ("images.steamusercontent.com", Group::Cdn, ""),
    ("steamstatic.com", Group::Optional, "* apex không có A record"),
    ("steamcontent.com", Group::Optional, "* apex không có A record"),
    ("steamusercontent.com", Group::Optional, "* apex không có A record"),
    ("steamgames.com", Group::Optional, "apex"),
    ("valvesoftware.com", Group::Optional, "apex"),
    ("s.team", Group::Optional, "link rút gọn"),
    ("client-download.steampowered.com", Group::Optional, "tải client"),
    ("public.steamvideo.com", Group::Optional, "video"),
    ("steamvideo-a.akamaihd.net", Group::Optional, "video"),
    ("steampipe.akamaized.net", Group::Optional, "tải game"),
];

pub struct Report {
    pub rows: Vec<DomainRow>,
    pub core_ok: usize,
    pub core_total: usize,
    pub ok: bool,
    pub elapsed: Duration,
}

impl Report {
    pub fn hard_fail(&self) -> Vec<&DomainRow> {
        self.rows
            .iter()
            .filter(|r| r.group.hard() && r.state != State::Ok)
            .collect()
    }

    /// Tom tat ngan de hien tren UI.
    pub fn summary(&self) -> String {
        let fails = self.hard_fail();
        if fails.is_empty() {
            return format!("Steam OK: {}/{} tên miền lõi.", self.core_ok, self.core_total);
        }
        let poisoned = fails.iter().any(|r| r.state == State::DnsPoisoned);
        let no_dns = fails.iter().any(|r| r.state == State::NoDns);
        let tls = fails.iter().any(|r| r.state == State::TlsFail);
        let why = if poisoned {
            "DNS bị đầu độc — bấm TẮT rồi BẬT lại"
        } else if no_dns {
            "không phân giải được tên miền"
        } else if tls {
            "TCP/TLS bị chặn — kiểm tra app đã BẬT"
        } else {
            "có tên miền không vào được"
        };
        format!("Lỗi {} tên miền — {}", fails.len(), why)
    }

    /// Chi tiet nhieu dong de hien trong hop thoai.
    pub fn details(&self) -> String {
        let mut s = String::new();
        s.push_str(&format!(
            "Kiểm tra {} tên miền Steam ({:.1}s)\nTên miền lõi: {}/{}\n\n",
            self.rows.len(),
            self.elapsed.as_secs_f32(),
            self.core_ok,
            self.core_total
        ));

        let fails = self.hard_fail();
        if fails.is_empty() {
            s.push_str("Tất cả tên miền bắt buộc đều vào được.\n");
        } else {
            s.push_str("Các tên miền KHÔNG vào được:\n");
            for r in &fails {
                s.push_str(&format!("  • {}\n      {:?}: {}\n", r.domain, r.state, r.detail));
            }
            s.push('\n');
            if fails.iter().any(|r| r.state == State::DnsPoisoned) {
                s.push_str(
                    "NGUYÊN NHÂN: ISP trả 127.0.0.1 cho các tên miền này.\n\
                     CÁCH XỬ LÝ: bấm TẮT rồi BẬT lại.\n",
                );
            }
        }

        // thong ke theo nhom
        for g in [Group::Core, Group::Community, Group::Cdn] {
            let rows: Vec<_> = self.rows.iter().filter(|r| r.group == g).collect();
            if rows.is_empty() {
                continue;
            }
            let bad = rows.iter().filter(|r| r.state != State::Ok).count();
            s.push_str(&format!(
                "\n{}: {}/{} OK",
                g.name(),
                rows.len() - bad,
                rows.len()
            ));
        }
        s
    }
}

fn resolve(domain: &str, timeout: Duration) -> Option<String> {
    let host = format!("{domain}:443");
    match host.to_socket_addrs() {
        Ok(addrs) => {
            let _ = timeout;
            addrs.filter(|a| a.is_ipv4()).next().map(|a| a.ip().to_string())
        }
        Err(_) => None,
    }
}

fn tls_ok(domain: &str, ip: &str, timeout: Duration) -> (bool, String) {
    use rustls::pki_types::ServerName;
    use rustls::{ClientConnection, RootCertStore, StreamOwned};

    let addr = match format!("{ip}:443").parse() {
        Ok(a) => a,
        Err(e) => return (false, format!("{e}")),
    };
    let sock = match TcpStream::connect_timeout(&addr, timeout) {
        Ok(s) => s,
        Err(e) => {
            let m = e.to_string();
            let tag = if m.contains("refused") {
                "REFUSED"
            } else if m.contains("timed out") || m.contains("timeout") {
                "TIMEOUT"
            } else if m.contains("reset") {
                "RESET"
            } else {
                "CONNECT_FAIL"
            };
            return (false, format!("{tag} ({m})"));
        }
    };
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));

    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let cfg = match rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth()
        .into()
    {
        c => c,
    };
    let sn = match ServerName::try_from(domain.to_string()) {
        Ok(s) => s,
        Err(e) => return (false, format!("SNI: {e}")),
    };
    let conn = match ClientConnection::new(std::sync::Arc::new(cfg), sn) {
        Ok(c) => c,
        Err(e) => return (false, format!("TLS: {e}")),
    };
    let mut tls = StreamOwned::new(conn, sock);
    match tls.conn.complete_io(&mut tls.sock) {
        Ok(_) => (true, String::new()),
        Err(e) => {
            let m = e.to_string();
            // cert khong khop van la TLS mo duoc -> khong phai bi chan
            if m.to_lowercase().contains("certificate") {
                (true, "cert?".into())
            } else {
                (false, m.chars().take(60).collect())
            }
        }
    }
}

fn check_one(domain: &'static str, group: Group, note: &'static str) -> DomainRow {
    let expect = !note.starts_with('*');
    let timeout = Duration::from_secs(5);

    let Some(ip) = resolve(domain, timeout) else {
        return DomainRow {
            domain,
            group,
            state: if expect { State::NoDns } else { State::NoDnsApex },
            ip: String::new(),
            detail: "không phân giải được".into(),
        };
    };

    if ip.starts_with("127.") || ip == "0.0.0.0" {
        return DomainRow {
            domain,
            group,
            state: State::DnsPoisoned,
            ip,
            detail: "trả về loopback — ISP đầu độc DNS".into(),
        };
    }

    let (ok, detail) = tls_ok(domain, &ip, timeout);
    DomainRow {
        domain,
        group,
        state: if ok { State::Ok } else { State::TlsFail },
        ip,
        detail,
    }
}

/// Kiem tra toan bo, chay song song 4 luong (nhieu hon se lam nghen DoH).
pub fn check_all() -> Report {
    let t0 = Instant::now();
    let items: Vec<(&'static str, Group, &'static str)> = DOMAINS.to_vec();

    let n_workers = 4;
    let chunk = items.len().div_ceil(n_workers);
    let mut handles = Vec::new();

    for part in items.chunks(chunk) {
        let part: Vec<_> = part.to_vec();
        handles.push(std::thread::spawn(move || {
            part.into_iter()
                .map(|(d, g, n)| check_one(d, g, n))
                .collect::<Vec<_>>()
        }));
    }

    let mut rows = Vec::new();
    for h in handles {
        if let Ok(mut v) = h.join() {
            rows.append(&mut v);
        }
    }

    let core_total = rows.iter().filter(|r| r.group == Group::Core).count();
    let core_ok = rows
        .iter()
        .filter(|r| r.group == Group::Core && r.state == State::Ok)
        .count();
    let ok = !rows
        .iter()
        .any(|r| r.group.hard() && r.state != State::Ok);

    Report {
        rows,
        core_ok,
        core_total,
        ok,
        elapsed: t0.elapsed(),
    }
}
