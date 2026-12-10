//! Mot phien chay: DNS-over-HTTPS (cua ta) + SonicDPI (TLS/QUIC).
//!
//! KIEN TRUC:
//!
//!     GUI (tien trinh nay, co admin)
//!      ├── WinDivert filter  udp.DstPort == 53
//!      │     -> bat truy van DNS, gui len DoH (1.1.1.1 / 8.8.8.8),
//!      │        tra ket qua ve ung dung. Chong ISP dau doc DNS.
//!      │
//!      └── tien trinh con: sonicdpi.exe  --profile steam.toml
//!            WinDivert filter  tcp.DstPort == 443, udp.DstPort == 443
//!            -> tach ClientHello (ne DPI doc SNI) + gia lap QUIC Initial
//!
//! Hai filter KHONG giao nhau nen hai handle WinDivert chay song song duoc.
//! Do la ly do phai tach: khong the gop DNS vao SonicDPI vi no khong co DoH,
//! va khong the tu viet lai phan TLS vi SonicDPI da lam tot hon.

use crate::dns_proxy::DnsProxy;
use crate::supervisor::Supervisor;
use crate::windivert::WinDivertLib;

pub struct Session {
    pub dns: DnsProxy,
    pub sup: Supervisor,
    pub driver_fixed: Vec<String>,
}

impl Session {
    /// Bat dau. Phai co quyen admin truoc khi goi.
    pub fn start() -> Result<Self, String> {
        if !crate::elevate::is_admin() {
            return Err(
                "Cần quyền Administrator để mở driver WinDivert.\n\
                 Đóng app, mở lại và bấm Yes ở hộp thoại UAC."
                    .into(),
            );
        }

        crate::elevate::log("session: bat dau (admin ok)");

        // 1. Driver: chep DLL+SYS ra thu muc co dinh, sua ImagePath neu tro sai
        let st = crate::driver::prepare();
        if let Some(e) = st.errors.first() {
            return Err(format!("Driver: {e}\n\n{}", crate::driver::diagnose()));
        }

        // 2. Nap WinDivert
        crate::elevate::log(&format!(
            "session: driver staged={} fixed={} warn={}",
            st.staged_dir, st.fixed.len(), st.warnings.len()
        ));
        let lib = WinDivertLib::load().map_err(|e| format!("Nạp WinDivert: {e}"))?;
        crate::elevate::log("session: nap WinDivert OK");

        // 3. DNS-over-HTTPS (filter udp/53)
        let dns = DnsProxy::start(std::sync::Arc::new(lib))
            .map_err(|e| format!("Mở bộ lọc DNS: {e}"))?;
        crate::elevate::log("session: DoH filter udp/53 OK");

        // 4. SonicDPI (filter tcp/443 + udp/443) — chay tien trinh con
        let mut sup = Supervisor::new().map_err(|e| format!("Chuẩn bị SonicDPI: {e}"))?;
        if let Err(e) = sup.start() {
            crate::elevate::log(&format!("session: sonicdpi start LOI: {e}"));
            return Err(format!("{e}\n\n{}", sup.tail_log(10)));
        }
        crate::elevate::log("session: sonicdpi da chay");

        // 4.5. XOA CACHE DNS CUA WINDOWS.
        //
        // BAI HOC THUC TE: cache cua Windows DNS Client giu nguyen dia chi doc
        // (127.0.0.1 / ::1) da hoc TRUOC khi bat engine. DoH chi tra loi khi
        // co truy van moi, ma Windows khong hoi lai cho den khi het TTL ->
        // bat engine xong Steam van "Connection refused", nguoi dung tuong app
        // khong co tac dung.
        //
        // Phai flush SAU khi DnsProxy da chay (de truy van moi di qua DoH).
        crate::steam::flush_dns();
        crate::elevate::log("session: da flush DNS he thong");

        // 5. Lam am cache DNS cho cac host Steam hay dung.
        //
        // VI SAO: moi ten mien CHUA co trong cache phai di DoH (~150-250 ms).
        // Mot trang Store goi 6-10 host khac nhau -> cong them 1-2 s. Hoi
        // truoc trong luc nguoi dung con dang doc man hinh login thi trang
        // dau tien mo nhu da cache san.
        let names = warmup_names();
        crate::elevate::log(&format!(
            "session: lam am cache DNS cho {} ten mien Steam",
            names.len()
        ));
        crate::dns_proxy::warm_cache(&dns.cache, &names);

        Ok(Self {
            dns,
            sup,
            driver_fixed: st.fixed,
        })
    }

    pub fn is_alive(&mut self) -> bool {
        self.dns.is_running() && self.sup.is_running()
    }

    /// Khoi dong lai RIENG engine sonicdpi (giu nguyen DoH + driver).
    ///
    /// VI SAO CAN: engine nam trong tien trinh con; neu no panic (da tung gap:
    /// tls.rs doc qua bien khi ClientHello bi chia segment) thi tien trinh
    /// chet, TLS bi chan lai, con GUI van hien "Dang bat" -> nguoi dung thay
    /// "Steam cu loi". Watchdog trong app goi ham nay de tu cuu.
    pub fn restart_engine(&mut self) -> Result<(), String> {
        crate::elevate::log("watchdog: sonicdpi da chet -> khoi dong lai");
        self.sup.start()
    }

    pub fn stop(mut self) {
        self.sup.stop();
        self.dns.stop();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.sup.stop();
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
