//! Một phiên chạy: DoH (udp/53) + Native TLS ClientHello Splitter (tcp/443).

use crate::dns_proxy::DnsProxy;
use crate::tls_split::TlsSplitter;
use crate::windivert::WinDivertLib;

pub struct Session {
    pub dns: DnsProxy,
    pub tls: TlsSplitter,
    pub driver_fixed: Vec<String>,
}

impl Session {
    /// Bắt đầu. Phải có quyền admin trước khi gọi.
    pub fn start() -> Result<Self, String> {
        if !crate::elevate::is_admin() {
            return Err(
                "Cần quyền Administrator để mở driver WinDivert.\n\
                 Đóng app, mở lại và bấm Yes ở hộp thoại UAC."
                    .into(),
            );
        }

        crate::elevate::log("session: bat dau (admin ok)");

        // 1. Driver: chép DLL+SYS ra thư mục cố định, sửa ImagePath nếu trỏ sai
        let st = crate::driver::prepare();
        if let Some(e) = st.errors.first() {
            return Err(format!("Driver: {e}\n\n{}", crate::driver::diagnose()));
        }

        // 2. Nạp WinDivert toàn cục
        crate::elevate::log(&format!(
            "session: driver staged={} fixed={} warn={}",
            st.staged_dir, st.fixed.len(), st.warnings.len()
        ));
        let lib = WinDivertLib::global().map_err(|e| format!("Nạp WinDivert: {e}"))?;
        crate::elevate::log("session: nap WinDivert OK");

        // 3. DNS-over-HTTPS (filter outbound udp/53)
        let dns = DnsProxy::start(lib)
            .map_err(|e| format!("Mở bộ lọc DNS: {e}"))?;
        crate::elevate::log("session: DoH filter udp/53 OK");

        // 4. Native TLS ClientHello splitter (chỉ lọc ClientHello outbound tcp/443 cho Steam)
        let tls = TlsSplitter::start(lib)
            .map_err(|e| format!("Mở bộ tách TLS: {e}"))?;
        crate::elevate::log("session: tls_split filter OK");

        // 4.5. Xoá cache DNS Windows sau khi DnsProxy đã chạy.
        crate::steam::flush_dns();
        crate::elevate::log("session: da flush DNS he thong");

        // 5. Làm ấm cache DNS cho các host Steam hay dùng.
        let names = warmup_names();
        crate::elevate::log(&format!(
            "session: lam am cache DNS cho {} ten mien Steam",
            names.len()
        ));
        crate::dns_proxy::warm_cache(&dns.cache, &names);

        Ok(Self {
            dns,
            tls,
            driver_fixed: st.fixed,
        })
    }

    pub fn is_alive(&self) -> bool {
        self.dns.is_running() && self.tls.is_running()
    }

    /// Khởi động lại riêng bộ tách TLS (giữ nguyên DoH + driver).
    pub fn restart_engine(&mut self) -> Result<(), String> {
        crate::elevate::log("watchdog: tls_split da dung -> khoi dong lai");
        self.tls.stop();
        let lib = WinDivertLib::global()?;
        self.tls = TlsSplitter::start(lib)?;
        Ok(())
    }

    pub fn stop(mut self) {
        self.tls.stop();
        self.dns.stop();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.tls.stop();
        self.dns.stop();
    }
}

/// Danh sach host lam am cache, xep theo thu tu Steam hoi luc khoi dong.
fn warmup_names() -> Vec<String> {
    // Host Steam client goi dau tien (login + khoi dong).
    let mut v: Vec<String> = [
        "store.steampowered.com",
        "steamcommunity.com",
        "api.steampowered.com",
        "login.steampowered.com",
        "help.steampowered.com",
        "checkout.steampowered.com",
        "client-download.steampowered.com",
        "steamcommunity-a.akamaihd.net",
        "cdn.steamcommunity.com",
        "steamgames.com",
        "valvesoftware.com",
        "s.team",
        "steam.tv",
        "steam-chat.com",
        // CDN Steam dung cho Store/Community (akamai + cloudflare + fastly)
        "cdn.akamai.steamstatic.com",
        "store.akamai.steamstatic.com",
        "community.akamai.steamstatic.com",
        "shared.akamai.steamstatic.com",
        "avatars.akamai.steamstatic.com",
        "cdn.cloudflare.steamstatic.com",
        "store.cloudflare.steamstatic.com",
        "community.cloudflare.steamstatic.com",
        "shared.cloudflare.steamstatic.com",
        "avatars.cloudflare.steamstatic.com",
        "store.fastly.steamstatic.com",
        "community.fastly.steamstatic.com",
        "cdn.fastly.steamstatic.com",
        "shared.fastly.steamstatic.com",
        "avatars.fastly.steamstatic.com",
        "media.steampowered.com",
        "media.steamstatic.com",
        "images.steamusercontent.com",
        "steamserver.net",
        "steamstore-a.akamaihd.net",
        "steamcdn-a.akamaihd.net",
        "steampipe.akamaized.net",
        "steamvideo-a.akamaihd.net",
        "public.steamvideo.com",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();

    // Them cac ten mien trong domains.rs (bo qua apex khong co A record).
    for (d, _, note) in crate::domains::DOMAINS {
        if note.starts_with('*') {
            continue;
        }
        if !v.iter().any(|x| x == d) {
            v.push((*d).to_string());
        }
    }
    v
}
