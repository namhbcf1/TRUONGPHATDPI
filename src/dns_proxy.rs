//! DNS-over-HTTPS: bắt truy vấn cổng 53, gửi lên DoH, trả kết quả về.
//!
//! ĐÂY LÀ KIẾN TRÚC ĐÃ CHẠY ỔN ĐỊNH (bản TRUONGPHATDPI-Rust-NEW).
//! Chạy TUẦN TỰ 1 LUỒNG, không cache, không worker pool.
//!
//! VÌ SAO KHÔNG DÙNG SONG SONG / CACHE:
//!     Đã thử 6 worker cùng send trên một handle WinDivert -> DNS hỏng hàng
//!     loạt (NoDns), rồi kéo theo TLS bị RST -> "mạng lỗi linh tinh".
//!     Đã thử "chuyển tiếp rồi sửa" (observe-and-correct) -> thêm hai filter,
//!     phức tạp và chưa kịp kiểm chứng.
//!     Bản tuần tự đơn giản này là bản duy nhất chạy đúng trên máy thật.
//!     NGUYÊN TẮC: đúng trước, nhanh sau. Không tối ưu khi chưa ổn định.
//!
//! Việc chậm (mỗi tên miền ~200 ms) là đánh đổi đã biết. Windows DNS client
//! sẽ cache kết quả ở phía nó, nên các lần sau không hỏi lại.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::doh;
use crate::packet;
use crate::windivert::{Address, Stream, WinDivertLib};

// FILTER DON GIAN NHAT CO THE.
//
// Ban cu: "outbound and udp.DstPort == 53 and udp.PayloadLength > 0"
//   -> App bao "Da go chan" nhung DNS van tra 127.0.0.1/::1 tuc la KHONG bat
//      duoc goi nao. Kiem chung: chay --dns-test khi app dang bat, ket qua
//      [3] DNS he thong van la dia chi dau doc.
//
// Chi can "udp.DstPort == 53": van chi bat goi HOI (ban tra loi co
// src port 53, dst port la cong ngau nhien nen khong lot vao).
// FILTER NOI LONG: bat ca hai chieu.
//
// Ban chat: ta chi can bat goi HOI (dst port 53) de thay bang ket qua DoH.
// Nhung bat them chieu tra loi (src port 53) giup:
//   - biet chac WinDivert co hoat dong (log chan doan)
//   - co the nhan ra va bo qua ban tra loi bi dau doc
pub const DNS_FILTER: &str = "udp.DstPort == 53 or udp.SrcPort == 53";

#[derive(Default)]
pub struct DnsStats {
    pub ok: AtomicU64,
    pub fail: AtomicU64,
    pub skip: AtomicU64,
    pub errors: AtomicU64,
    /// So truy van duoc tra loi TU CACHE (khong goi DoH) — cang cao cang tot.
    pub cache_hit: AtomicU64,
}

impl DnsStats {
    pub fn snapshot(&self) -> String {
        format!(
            "dns_ok={} dns_fail={} dns_skip={} cache_hit={} errors={}",
            self.ok.load(Ordering::Relaxed),
            self.fail.load(Ordering::Relaxed),
            self.skip.load(Ordering::Relaxed),
            self.cache_hit.load(Ordering::Relaxed),
            self.errors.load(Ordering::Relaxed),
        )
    }
}

pub type Cache = Arc<Mutex<HashMap<String, (Instant, Vec<u8>)>>>;

pub struct DnsProxy {
    running: Arc<AtomicBool>,
    pub stats: Arc<DnsStats>,
    /// Cache chia se: thread DNS, thread lam am cache va prefetch deu ghi vao.
    pub cache: Cache,
    thread: Option<std::thread::JoinHandle<()>>,
    stream: Option<Arc<Stream<'static>>>,
}

impl DnsProxy {
    pub fn start(lib: Arc<WinDivertLib>) -> Result<Self, String> {
        let lib_ref: &'static WinDivertLib = Box::leak(Box::new(
            Arc::try_unwrap(lib).map_err(|_| "lib đang được dùng ở nơi khác".to_string())?,
        ));
        let stream = Arc::new(Stream::new(lib_ref, DNS_FILTER)?);

        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(DnsStats::default());
        let cache: Cache = Arc::new(Mutex::new(HashMap::new()));

        let st = Arc::clone(&stream);
        let run = Arc::clone(&running);
        let stats2 = Arc::clone(&stats);
        let cache2 = Arc::clone(&cache);
        let thread = std::thread::spawn(move || dns_loop(st, run, stats2, cache2));

        Ok(Self {
            running,
            stats,
            cache,
            thread: Some(thread),
            stream: Some(stream),
        })
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(s) = &self.stream {
            s.shutdown();
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.stream = None;
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }
}

impl Drop for DnsProxy {
    fn drop(&mut self) {
        self.stop();
    }
}

/// TTL cache. DoH ton ~150-250 ms/truy van nen cache dai la cach tang toc
/// re nhat: lan hai tro di khong ton them mili-giay nao.
const CACHE_TTL: Duration = Duration::from_secs(600);
/// DoH timeout cho mot truy van (mot server).
const DOH_TIMEOUT: Duration = Duration::from_secs(6);

fn dns_loop(
    stream: Arc<Stream<'static>>,
    running: Arc<AtomicBool>,
    stats: Arc<DnsStats>,
    cache: Cache,
) {
    crate::elevate::log(&format!(
        "DNS: vong lap bat dau, filter = {}",
        DNS_FILTER
    ));

    let mut buf = vec![0u8; 65535];
    while running.load(Ordering::Relaxed) {
        let (len, addr) = match stream.recv(&mut buf) {
            Ok(v) => v,
            Err(e) => {
                crate::elevate::log(&format!(
                    "DNS: recv LOI -> dung vong lap: {e}"
                ));
                // Danh dau chet de watchdog cua GUI biet ma xu ly.
                running.store(false, Ordering::SeqCst);
                break;
            }
        };
        if !running.load(Ordering::Relaxed) {
            let _ = stream.send(&buf[..len], &addr);
            break;
        }

        // Bọc từng gói trong catch_unwind: một gói dị dạng chỉ hỏng gói đó,
        // không giết cả app. (Đã từng panic vì `truncate` không kéo dài được
        // Vec — xem packet::set_udp_payload.)
        // LOG CHAN DOAN: cho biet WinDivert co bat duoc goi nao khong.
        // Neu khong thay dong "bat duoc goi dau tien" trong app.log thi filter
        // khong khop -> phai sua filter, khong phai sua DoH.
        let seen = stats.ok.load(Ordering::Relaxed)
            + stats.skip.load(Ordering::Relaxed)
            + stats.fail.load(Ordering::Relaxed);
        if seen == 0 {
            crate::elevate::log(&format!(
                "DNS: da bat duoc goi dau tien ({} byte)",
                len
            ));
        } else if seen % 100 == 0 {
            crate::elevate::log(&format!("DNS: {}", stats.snapshot()));
        }

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_packet(&stream, &buf[..len], &addr, &stats, &cache, &CACHE_TTL);
        }));

        if result.is_err() {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            crate::elevate::log("DNS: panic khi xu ly goi -> tra goi goc");
            let _ = stream.send(&buf[..len], &addr);
        }
    }
}

fn handle_packet(
    stream: &Stream<'static>,
    raw: &[u8],
    addr: &Address,
    stats: &DnsStats,
    cache: &Cache,
    ttl: &Duration,
) {
    let mut pkt = raw.to_vec();

    let info = match packet::parse(&pkt) {
        Some(i) => i,
        None => {
            stats.skip.fetch_add(1, Ordering::Relaxed);
            let _ = stream.send(&pkt, addr);
            return;
        }
    };

    // Ban TRA LOI (src port 53) -> cho qua, khong xu ly.
    // Ta chi can sua goi HOI. Xu ly ca hai se gui 2 ban tra loi.
    if info.src_port == 53 {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = stream.send(&pkt, addr);
        return;
    }

    let info = match packet::parse(&pkt) {
        Some(i) => i,
        None => {
            stats.skip.fetch_add(1, Ordering::Relaxed);
            let _ = stream.send(&pkt, addr);
            return;
        }
    };

    let payload = pkt[info.payload_offset..].to_vec();
    let Some(name) = packet::dns_qname(&payload) else {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = stream.send(&pkt, addr);
        return;
    };

    // tên miền nội bộ (router, máy in, .local...) -> để nguyên
    if packet::is_local_name(&name) {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = stream.send(&pkt, addr);
        return;
    }

    // KHOA CACHE PHAI GOM (TEN, QTYPE, QCLASS).
    //
    // BAI HOC THUC TE: ban truoc chi dung `name` lam khoa. Windows hoi A roi
    // hoi AAAA cho cung mot ten -> truy van AAAA nhan lai ban tra loi A (cached)
    // -> sai loai ban ghi -> Windows DNS Client coi la tra loi hong va tra ve
    // "A non-recoverable error occurred during a database lookup" (11003) cho
    // MOI ten mien, ke ca google.com. Do loi nay tro thanh "bat app la mat DNS".
    let (qtype, qclass) = packet::dns_qtype(&payload).unwrap_or((1, 1));
    let key = format!("{name}|{qtype}|{qclass}");
    let log_dns = std::env::var("TRUONGPHAT_DNSLOG").ok().as_deref() == Some("1");
    if log_dns {
        crate::elevate::log(&format!(
            "DNS: q {name} type={qtype} class={qclass} len={} v6={}",
            payload.len(),
            info.is_v6
        ));
    }

    // --- CACHE ---
    // Khoa gom (ten, QTYPE, QCLASS). Cache nam sau Mutex vi thread lam am
    // cache va thread prefetch cung ghi vao; thoi gian giu khoa rat ngan.
    let cached = cache.lock().ok().and_then(|c| {
        c.get(&key).and_then(|(t, r)| {
            if t.elapsed() < *ttl {
                Some(r.clone())
            } else {
                None
            }
        })
    });

    let answer = if let Some(mut r) = cached {
        // SUA ID DNS TRUOC KHI TRA.
        //
        // Hai byte dau cua goi DNS la Transaction ID. Moi truy van moi co ID
        // khac nhau; ban tra loi phai mang DUNG ID do, neu khong Windows coi
        // la tra loi cua nguoi khac va bo di -> trinh duyet bao:
        //
        //     DNS_PROBE_FINISHED_BAD_CONFIG
        //
        // Day chinh la loi da gap: cache tra lai nguyen ban ghi cu (ID cu),
        // nen MOI ten mien deu hong chu khong rieng Steam.
        if payload.len() >= 2 && r.len() >= 2 {
            r[0] = payload[0];
            r[1] = payload[1];
        }
        stats.cache_hit.fetch_add(1, Ordering::Relaxed);
        stats.skip.fetch_add(1, Ordering::Relaxed);
        Some(r)
    } else {
        // PREFETCH ANH EM — CHAY TRUOC KHI CHO CAU TRA LOI CUA CHINH MINH.
        //
        // Windows hoi A va AAAA gan nhu dong thoi. Vong lap DNS chi xu ly duoc
        // mot goi mot luc, nen neu prefetch chay SAU khi co cau tra loi A thi
        // truy van AAAA (dang xep hang) van phai doi them mot vong DoH nua
        // -> ten mien moi ton ~0,45-0,55 s.
        //
        // Khoi dong prefetch TRUOC: ca hai truy van DoH chay song song, tong
        // thoi gian = max(~200 ms) thay vi A + AAAA = ~400-500 ms.
        // Prefetch chi goi DoH (khong dung WinDivert) nen khong pha vo rang
        // buoc "mot luong send" cua WinDivert.
        let sibling_key = if let Some(off) = packet::dns_qtype_offset(&payload) {
            let sibling = match qtype {
                1 => Some(28u16),
                28 => Some(1u16),
                _ => None,
            };
            sibling.map(|sib| {
                let mut q2 = payload.clone();
                q2[off..off + 2].copy_from_slice(&sib.to_be_bytes());
                let key2 = format!("{name}|{sib}|{qclass}");
                spawn_prefetch(Arc::clone(cache), q2, key2.clone());
                key2
            })
        } else {
            None
        };
        let _ = sibling_key;

        let r = doh::resolve(&payload, DOH_TIMEOUT);
        if let Some(ref good) = r {
            // Chi cache khi cau tra loi THAT SU khop cau hoi (cung QTYPE).
            let ancount = if good.len() >= 8 {
                u16::from_be_bytes([good[6], good[7]])
            } else {
                0
            };
            if good.len() >= 12 && (ancount > 0 || qtype == 28 || qtype == 1) {
                if let Ok(mut c) = cache.lock() {
                    if c.len() > 4096 {
                        c.clear();
                    }
                    c.insert(key.clone(), (Instant::now(), good.clone()));
                }
            }
        }
        r
    };

    match answer {
        Some(resp) if resp.len() >= 12 => {
            stats.ok.fetch_add(1, Ordering::Relaxed);
            if packet::set_udp_payload(&mut pkt, &resp) {
                let mut addr2 = *addr;
                if packet::swap_direction(&mut pkt, &mut addr2) {
                    stream.recalculate_checksums(&mut pkt, &addr2);
                    if stream.send(&pkt, &addr2).is_ok() {
                        return;
                    }
                }
            }
            let _ = stream.send(raw, addr);
        }
        _ => {
            stats.fail.fetch_add(1, Ordering::Relaxed);
            let _ = stream.send(raw, addr);
        }
    }
}

// ---------------------------------------------------------------------------
// Lam am cache + prefetch
// ---------------------------------------------------------------------------

/// Hoi truoc cau tra loi "anh em" (A <-> AAAA) trong thread rieng.
/// KHONG dung WinDivert o day — chi goi DoH roi ghi vao cache.
fn spawn_prefetch(cache: Cache, query: Vec<u8>, key: String) {
    std::thread::spawn(move || {
        if let Some(resp) = doh::resolve(&query, DOH_TIMEOUT) {
            if resp.len() >= 12 {
                if let Ok(mut c) = cache.lock() {
                    c.insert(key, (Instant::now(), resp));
                }
            }
        }
    });
}

/// Lam am cache ngay khi bat engine: hoi truoc cac ten mien Steam de trang dau
/// tien khong phai cho DoH tung ten (truoc day ~0,5 s/ten).
///
/// Chia 4 luong de nhieu host cung duoc hoi mot luc; moi luong chi goi DoH
/// (khong dung WinDivert) nen khong dinh loi "nhieu worker cung send".
pub fn warm_cache(cache: &Cache, names: &[String]) {
    if names.is_empty() {
        return;
    }
    let workers = 4usize.min(names.len());
    for w in 0..workers {
        let cache = Arc::clone(cache);
        let mine: Vec<String> = names.iter().skip(w).step_by(workers).cloned().collect();
        std::thread::spawn(move || {
            for name in mine {
                for qtype in [1u16, 28u16] {
                    let q = build_query(&name, qtype, 0x5151);
                    let key = format!("{}|{}|1", name.to_lowercase(), qtype);
                    if let Some(resp) = doh::resolve(&q, DOH_TIMEOUT) {
                        if resp.len() >= 12 {
                            if let Ok(mut c) = cache.lock() {
                                c.insert(key, (Instant::now(), resp));
                            }
                        }
                    }
                }
            }
        });
    }
}

/// Tao cau hoi DNS toi gian (A/AAAA).
fn build_query(name: &str, qtype: u16, id: u16) -> Vec<u8> {
    let mut q = Vec::with_capacity(64);
    q.extend_from_slice(&id.to_be_bytes());
    q.extend_from_slice(&[0x01, 0x00]); // RD
    q.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT
    q.extend_from_slice(&[0, 0, 0, 0, 0, 0]); // AN/NS/AR
    for label in name.split('.') {
        q.push(label.len() as u8);
        q.extend_from_slice(label.as_bytes());
    }
    q.push(0);
    q.extend_from_slice(&qtype.to_be_bytes());
    q.extend_from_slice(&1u16.to_be_bytes());
    q
}
