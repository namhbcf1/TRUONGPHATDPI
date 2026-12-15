//! DNS-over-HTTPS: bắt truy vấn UDP/53 từ kernel, tra DoH bất đồng bộ và đẩy qua 1 thread WinDivertSend duy nhất.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::doh;
use crate::packet;
use crate::windivert::{Address, Stream, WinDivertLib};

pub const DNS_FILTER: &str =
    "outbound and !loopback and !impostor and udp.DstPort == 53 and udp.PayloadLength >= 12";

const TTL_NOERROR: Duration = Duration::from_secs(180);
const TTL_NXDOMAIN: Duration = Duration::from_secs(30);
const DOH_TIMEOUT: Duration = Duration::from_millis(2500);
const MAX_INFLIGHT_DOH: usize = 32;

#[derive(Default)]
pub struct DnsStats {
    pub ok: AtomicU64,
    pub fail: AtomicU64,
    pub skip: AtomicU64,
    pub errors: AtomicU64,
    /// Số truy vấn trả lời ngay từ cache (không gọi DoH).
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

/// Cache: `(expires_at, dns_wire_response)`.
pub type Cache = Arc<Mutex<HashMap<String, (Instant, Vec<u8>)>>>;

type SendItem = (Vec<u8>, Address, bool);

pub struct DnsProxy {
    running: Arc<AtomicBool>,
    pub stats: Arc<DnsStats>,
    pub cache: Cache,
    recv_thread: Option<std::thread::JoinHandle<()>>,
    send_thread: Option<std::thread::JoinHandle<()>>,
    stream: Option<Arc<Stream<'static>>>,
}

impl DnsProxy {
    pub fn start(lib: &'static WinDivertLib) -> Result<Self, String> {
        let stream = Arc::new(Stream::new(lib, DNS_FILTER)?);

        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(DnsStats::default());
        let cache: Cache = Arc::new(Mutex::new(HashMap::new()));
        let (tx_send, rx_send) = mpsc::sync_channel::<SendItem>(1024);

        let st_send = Arc::clone(&stream);
        let run_send = Arc::clone(&running);
        let send_thread = std::thread::Builder::new()
            .name("dns-send".into())
            .spawn(move || dns_send_loop(st_send, run_send, rx_send))
            .map_err(|e| format!("spawn dns-send: {e}"))?;

        let st_recv = Arc::clone(&stream);
        let run_recv = Arc::clone(&running);
        let stats2 = Arc::clone(&stats);
        let cache2 = Arc::clone(&cache);
        let recv_thread = std::thread::Builder::new()
            .name("dns-recv".into())
            .spawn(move || dns_recv_loop(st_recv, run_recv, stats2, cache2, tx_send))
            .map_err(|e| format!("spawn dns-recv: {e}"))?;

        Ok(Self {
            running,
            stats,
            cache,
            recv_thread: Some(recv_thread),
            send_thread: Some(send_thread),
            stream: Some(stream),
        })
    }

    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(s) = &self.stream {
            s.shutdown();
        }
        if let Some(t) = self.recv_thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.send_thread.take() {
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

struct InflightGuard(Arc<AtomicUsize>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn try_acquire_inflight(inflight: &Arc<AtomicUsize>) -> Option<InflightGuard> {
    let mut cur = inflight.load(Ordering::Relaxed);
    while cur < MAX_INFLIGHT_DOH {
        match inflight.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Relaxed) {
            Ok(_) => return Some(InflightGuard(Arc::clone(inflight))),
            Err(actual) => cur = actual,
        }
    }
    None
}

fn dns_send_loop(
    stream: Arc<Stream<'static>>,
    running: Arc<AtomicBool>,
    rx: mpsc::Receiver<SendItem>,
) {
    loop {
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((mut pkt, mut addr, needs_checksum)) => {
                if needs_checksum {
                    stream.recalculate_checksums(&mut pkt, &mut addr);
                }
                let _ = stream.send(&pkt, &addr);
            }
            Err(RecvTimeoutError::Timeout) => {
                if !running.load(Ordering::Relaxed) {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn dns_recv_loop(
    stream: Arc<Stream<'static>>,
    running: Arc<AtomicBool>,
    stats: Arc<DnsStats>,
    cache: Cache,
    tx_send: SyncSender<SendItem>,
) {
    crate::elevate::log(&format!("DNS: vong lap bat dau, filter = {DNS_FILTER}"));

    let inflight = Arc::new(AtomicUsize::new(0));
    let mut buf = vec![0u8; 65535];
    while running.load(Ordering::Relaxed) {
        let (len, addr) = match stream.recv(&mut buf) {
            Ok(v) => v,
            Err(e) => {
                if running.load(Ordering::Relaxed) {
                    crate::elevate::log(&format!("DNS: recv LOI -> dung vong lap: {e}"));
                }
                running.store(false, Ordering::SeqCst);
                break;
            }
        };
        let raw = buf[..len].to_vec();
        if !running.load(Ordering::Relaxed) {
            let _ = tx_send.send((raw, addr, false));
            break;
        }

        let seen = stats.ok.load(Ordering::Relaxed)
            + stats.skip.load(Ordering::Relaxed)
            + stats.fail.load(Ordering::Relaxed);
        if seen == 0 {
            crate::elevate::log(&format!("DNS: da bat duoc goi dau tien ({len} byte)"));
        } else if seen % 100 == 0 {
            crate::elevate::log(&format!("DNS: {}", stats.snapshot()));
        }

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_packet(&raw, &addr, &stats, &cache, &tx_send, &inflight);
        }));

        if result.is_err() {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            crate::elevate::log("DNS: panic khi xu ly goi -> tra goi goc");
            let _ = tx_send.send((raw, addr, false));
        }
    }
}

fn handle_packet(
    raw: &[u8],
    addr: &Address,
    stats: &Arc<DnsStats>,
    cache: &Cache,
    tx_send: &SyncSender<SendItem>,
    inflight: &Arc<AtomicUsize>,
) {
    let Some(info) = packet::parse(raw) else {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = tx_send.send((raw.to_vec(), *addr, false));
        return;
    };

    if info.src_port == 53 || info.payload_len < 12 {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = tx_send.send((raw.to_vec(), *addr, false));
        return;
    }

    let payload = &raw[info.payload_offset..];
    let Some(name) = packet::dns_qname(payload) else {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = tx_send.send((raw.to_vec(), *addr, false));
        return;
    };

    if packet::is_local_name(&name) {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = tx_send.send((raw.to_vec(), *addr, false));
        return;
    }

    let (qtype, qclass) = packet::dns_qtype(payload).unwrap_or((1, 1));
    let key = format!("{name}|{qtype}|{qclass}");
    if std::env::var("TRUONGPHAT_DNSLOG").ok().as_deref() == Some("1") {
        crate::elevate::log(&format!(
            "DNS: q {name} type={qtype} class={qclass} len={} v6={}",
            payload.len(),
            info.is_v6
        ));
    }

    let now = Instant::now();
    let cached = cache
        .lock()
        .ok()
        .and_then(|c| c.get(&key).and_then(|(exp, r)| (now < *exp).then(|| r.clone())));

    if let Some(mut resp) = cached {
        if payload.len() >= 2 && resp.len() >= 2 {
            resp[0] = payload[0];
            resp[1] = payload[1];
        }
        stats.cache_hit.fetch_add(1, Ordering::Relaxed);
        if let Some((pkt, addr2)) = build_reply_packet(raw, *addr, &resp) {
            stats.ok.fetch_add(1, Ordering::Relaxed);
            let _ = tx_send.send((pkt, addr2, true));
            return;
        }
        stats.fail.fetch_add(1, Ordering::Relaxed);
        let _ = tx_send.send((raw.to_vec(), *addr, false));
        return;
    }

    let Some(guard) = try_acquire_inflight(inflight) else {
        stats.skip.fetch_add(1, Ordering::Relaxed);
        let _ = tx_send.send((raw.to_vec(), *addr, false));
        return;
    };

    let raw_owned = raw.to_vec();
    let addr_copy = *addr;
    let payload_owned = payload.to_vec();
    let stats_c = Arc::clone(stats);
    let cache_c = Arc::clone(cache);
    let tx_c = tx_send.clone();

    std::thread::spawn(move || {
        let _guard = guard;
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            resolve_async(
                &raw_owned,
                addr_copy,
                &payload_owned,
                &name,
                qtype,
                qclass,
                &key,
                &stats_c,
                &cache_c,
                &tx_c,
            );
        }));
        if res.is_err() {
            stats_c.errors.fetch_add(1, Ordering::Relaxed);
            let _ = tx_c.send((raw_owned, addr_copy, false));
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn resolve_async(
    raw: &[u8],
    addr: Address,
    payload: &[u8],
    name: &str,
    qtype: u16,
    qclass: u16,
    key: &str,
    stats: &DnsStats,
    cache: &Cache,
    tx_send: &SyncSender<SendItem>,
) {
    if let Some(off) = packet::dns_qtype_offset(payload) {
        let sibling = match qtype {
            1 => Some(28u16),
            28 => Some(1u16),
            _ => None,
        };
        if let Some(sib) = sibling {
            let mut q2 = payload.to_vec();
            if off + 2 <= q2.len() {
                q2[off..off + 2].copy_from_slice(&sib.to_be_bytes());
                let key2 = format!("{name}|{sib}|{qclass}");
                spawn_prefetch(Arc::clone(cache), q2, key2);
            }
        }
    }

    let answer = doh::resolve(payload, DOH_TIMEOUT);
    if let Some(ref good) = answer {
        insert_cache(cache, key.to_string(), good);
        if let Some((pkt, addr2)) = build_reply_packet(raw, addr, good) {
            stats.ok.fetch_add(1, Ordering::Relaxed);
            let _ = tx_send.send((pkt, addr2, true));
            return;
        }
    }

    stats.fail.fetch_add(1, Ordering::Relaxed);
    let _ = tx_send.send((raw.to_vec(), addr, false));
}

fn build_reply_packet(raw: &[u8], mut addr: Address, resp: &[u8]) -> Option<(Vec<u8>, Address)> {
    if resp.len() < 12 {
        return None;
    }
    let mut pkt = raw.to_vec();
    if !packet::set_udp_payload(&mut pkt, resp) {
        return None;
    }
    if !packet::swap_direction(&mut pkt, &mut addr) {
        return None;
    }
    Some((pkt, addr))
}

fn insert_cache(cache: &Cache, key: String, resp: &[u8]) {
    if resp.len() < 12 || (resp[2] & 0x80) == 0 {
        return;
    }
    let rcode = resp[3] & 0x0F;
    let ttl = match rcode {
        0 => TTL_NOERROR,
        3 => TTL_NXDOMAIN,
        _ => return,
    };
    let expires_at = Instant::now() + ttl;
    if let Ok(mut c) = cache.lock() {
        if c.len() > 4096 {
            let now = Instant::now();
            c.retain(|_, (exp, _)| now < *exp);
            if c.len() > 4096 {
                c.clear();
            }
        }
        c.insert(key, (expires_at, resp.to_vec()));
    }
}

/// Hỏi trước câu trả lời "anh em" (A <-> AAAA) trong thread riêng.
fn spawn_prefetch(cache: Cache, query: Vec<u8>, key: String) {
    std::thread::spawn(move || {
        if let Some(resp) = doh::resolve(&query, DOH_TIMEOUT) {
            insert_cache(&cache, key, &resp);
        }
    });
}

/// Làm ấm cache ngay khi bật engine cho các tên miền Steam.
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
                        insert_cache(&cache, key, &resp);
                    }
                }
            }
        });
    }
}

/// Tạo câu hỏi DNS tối giản (A/AAAA).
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
