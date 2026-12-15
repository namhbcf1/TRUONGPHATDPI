//! Native kernel-filtered TLS ClientHello splitter for Steam domains.
//!
//! Only outbound TLS ClientHello segments (`tcp.DstPort == 443`, `Payload[0] == 0x16`,
//! `Payload[5] == 0x01`) ever leave the Windows kernel. All UDP game/voice traffic and
//! all non-ClientHello TCP traffic bypass userspace completely.

use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crate::windivert::{Address, Stream, WinDivertLib, FLAG_IMPOSTOR};

pub const TLS_FILTER: &str = "outbound and !loopback and !impostor and tcp.DstPort == 443 and tcp.PayloadLength >= 6 and tcp.Payload[0] == 0x16 and tcp.Payload[5] == 0x01";

const STEAM_SUFFIXES: &[&str] = &[
    "steampowered.com",
    "steamcommunity.com",
    "steamstatic.com",
    "steamcontent.com",
    "steamserver.net",
    "steamgames.com",
    "steam-chat.com",
    "steamusercontent.com",
    "steamvideo.com",
    "valvesoftware.com",
    "steam.tv",
    "s.team",
    "steamdeck.com",
    "steamcdn-a.akamaihd.net",
    "steamstore-a.akamaihd.net",
    "steamcommunity-a.akamaihd.net",
    "steamvideo-a.akamaihd.net",
    "steampipe.akamaized.net",
];

#[derive(Default)]
pub struct TlsStats {
    pub split_ok: AtomicU64,
    pub passthrough: AtomicU64,
    pub errors: AtomicU64,
}

impl TlsStats {
    pub fn snapshot(&self) -> String {
        format!(
            "tls_split={} passthrough={} errors={}",
            self.split_ok.load(Ordering::Relaxed),
            self.passthrough.load(Ordering::Relaxed),
            self.errors.load(Ordering::Relaxed),
        )
    }
}

pub struct TlsSplitter {
    running: Arc<AtomicBool>,
    pub stats: Arc<TlsStats>,
    thread: Option<std::thread::JoinHandle<()>>,
    stream: Option<Arc<Stream<'static>>>,
}

impl TlsSplitter {
    pub fn start(lib: &'static WinDivertLib) -> Result<Self, String> {
        kill_stale_sonicdpi();

        let stream = Arc::new(Stream::new(lib, TLS_FILTER)?);
        let running = Arc::new(AtomicBool::new(true));
        let stats = Arc::new(TlsStats::default());

        let st = Arc::clone(&stream);
        let run = Arc::clone(&running);
        let stats2 = Arc::clone(&stats);
        let thread = std::thread::Builder::new()
            .name("tls-split".into())
            .spawn(move || tls_loop(st, run, stats2))
            .map_err(|e| format!("spawn tls-split: {e}"))?;

        Ok(Self {
            running,
            stats,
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

impl Drop for TlsSplitter {
    fn drop(&mut self) {
        self.stop();
    }
}

fn kill_stale_sonicdpi() {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/F", "/IM", "sonicdpi.exe", "/T"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    if let Ok(out) = cmd.output() {
        if out.status.success() {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
    }
}

fn tls_loop(stream: Arc<Stream<'static>>, running: Arc<AtomicBool>, stats: Arc<TlsStats>) {
    crate::elevate::log(&format!("TLS: vong lap bat dau, filter = {TLS_FILTER}"));

    let mut buf = vec![0u8; 65535];
    while running.load(Ordering::Relaxed) {
        let (len, addr) = match stream.recv(&mut buf) {
            Ok(v) => v,
            Err(e) => {
                if running.load(Ordering::Relaxed) {
                    crate::elevate::log(&format!("TLS: recv LOI -> dung vong lap: {e}"));
                }
                running.store(false, Ordering::SeqCst);
                break;
            }
        };

        let raw = &buf[..len];
        if !running.load(Ordering::Relaxed) {
            let _ = stream.send(raw, &addr);
            break;
        }

        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            handle_tls_packet(&stream, raw, &addr, &stats);
        }));
        if res.is_err() {
            stats.errors.fetch_add(1, Ordering::Relaxed);
            crate::elevate::log("TLS: panic khi xu ly goi -> tra goi goc");
            let _ = stream.send(raw, &addr);
        }
    }
}

fn handle_tls_packet(
    stream: &Stream<'static>,
    raw: &[u8],
    addr: &Address,
    stats: &TlsStats,
) {
    let Some((_, tcp_off, payload_off)) = parse_tcp_offsets(raw) else {
        stats.passthrough.fetch_add(1, Ordering::Relaxed);
        let _ = stream.send(raw, addr);
        return;
    };
    let _ = tcp_off;
    let payload = &raw[payload_off..];
    if extract_sni(payload).as_deref().is_some_and(is_steam_sni) {
        if let Some((mut seg2, mut seg1)) = split_client_hello_packet(raw) {
            let mut addr2 = *addr;
            addr2.flags |= FLAG_IMPOSTOR;
            stream.recalculate_checksums(&mut seg2, &mut addr2);
            stream.recalculate_checksums(&mut seg1, &mut addr2);
            if stream.send(&seg2, &addr2).is_ok() {
                if stream.send(&seg1, &addr2).is_err() {
                    stats.errors.fetch_add(1, Ordering::Relaxed);
                } else {
                    stats.split_ok.fetch_add(1, Ordering::Relaxed);
                }
                return;
            }
            stats.errors.fetch_add(1, Ordering::Relaxed);
        }
    }

    stats.passthrough.fetch_add(1, Ordering::Relaxed);
    let _ = stream.send(raw, addr);
}

pub fn is_client_hello(payload: &[u8]) -> bool {
    payload.len() >= 6 && payload[0] == 0x16 && payload[1] == 0x03 && payload[5] == 0x01
}

pub fn extract_sni(payload: &[u8]) -> Option<String> {
    if !is_client_hello(payload) {
        return None;
    }
    // TLS record header (5) + Handshake header (4) + legacy_version (2) + random (32)
    let mut p = 5usize + 4 + 2 + 32;

    // session_id
    let sid_len = *payload.get(p)? as usize;
    p = p.checked_add(1 + sid_len)?;

    // cipher_suites
    let cs_hi = *payload.get(p)?;
    let cs_lo = *payload.get(p.checked_add(1)?)?;
    let cs_len = u16::from_be_bytes([cs_hi, cs_lo]) as usize;
    p = p.checked_add(2)?.checked_add(cs_len)?;

    // compression_methods
    let cm_len = *payload.get(p)? as usize;
    p = p.checked_add(1 + cm_len)?;

    // extensions
    let ext_hi = *payload.get(p)?;
    let ext_lo = *payload.get(p.checked_add(1)?)?;
    let ext_total = u16::from_be_bytes([ext_hi, ext_lo]) as usize;
    p = p.checked_add(2)?;
    let ext_end = p.checked_add(ext_total)?.min(payload.len());

    while p.checked_add(4)? <= ext_end {
        let ext_type = u16::from_be_bytes([payload[p], payload[p + 1]]);
        let ext_len = u16::from_be_bytes([payload[p + 2], payload[p + 3]]) as usize;
        p += 4;
        let next_ext = p.checked_add(ext_len)?;
        if ext_type == 0x0000 {
            let list_end = next_ext.min(payload.len());
            let list_len_hi = *payload.get(p)?;
            let list_len_lo = *payload.get(p.checked_add(1)?)?;
            let list_len = u16::from_be_bytes([list_len_hi, list_len_lo]) as usize;
            p = p.checked_add(2)?;
            let list_limit = p.checked_add(list_len)?.min(list_end);

            while p.checked_add(3)? <= list_limit {
                let name_type = payload[p];
                let name_len = u16::from_be_bytes([payload[p + 1], payload[p + 2]]) as usize;
                p += 3;
                let name_end = p.checked_add(name_len)?;
                if name_end > list_limit {
                    return None;
                }
                if name_type == 0x00 {
                    let host = std::str::from_utf8(&payload[p..name_end]).ok()?;
                    return Some(host.to_ascii_lowercase());
                }
                p = name_end;
            }
            return None;
        }
        p = next_ext;
    }
    None
}

pub fn is_steam_sni(host: &str) -> bool {
    let host = host.trim_end_matches('.');
    STEAM_SUFFIXES.iter().any(|&suffix| {
        if host.eq_ignore_ascii_case(suffix) {
            return true;
        }
        if host.len() > suffix.len() {
            let prefix_len = host.len() - suffix.len();
            return host.as_bytes()[prefix_len - 1] == b'.'
                && host[prefix_len..].eq_ignore_ascii_case(suffix);
        }
        false
    })
}

/// Returns `(is_v6, tcp_offset, payload_offset)` if `raw` is a non-fragmented IPv4/IPv6 TCP packet.
fn parse_tcp_offsets(raw: &[u8]) -> Option<(bool, usize, usize)> {
    let version = raw.first()? >> 4;
    let (is_v6, tcp_off) = match version {
        4 => {
            if raw.len() < 20 {
                return None;
            }
            let ihl = (raw[0] & 0x0F) as usize * 4;
            if ihl < 20 || raw.len() < ihl {
                return None;
            }
            let frag = u16::from_be_bytes([raw[6], raw[7]]);
            if (frag & 0x3FFF) != 0 {
                return None;
            }
            if raw[9] != 6 {
                return None;
            }
            (false, ihl)
        }
        6 => {
            if raw.len() < 40 {
                return None;
            }
            let mut next = raw[6];
            let mut off = 40usize;
            let mut guard = 0u8;
            while matches!(next, 0 | 43 | 60) && guard < 8 {
                if raw.len() < off + 8 {
                    return None;
                }
                let nh = raw[off];
                let hlen = (raw[off + 1] as usize + 1) * 8;
                off = off.checked_add(hlen)?;
                next = nh;
                guard += 1;
            }
            if next == 44 || next != 6 {
                return None;
            }
            (true, off)
        }
        _ => return None,
    };

    if raw.len() < tcp_off + 20 {
        return None;
    }
    let tcp_hdr_len = ((raw[tcp_off + 12] >> 4) as usize) * 4;
    if tcp_hdr_len < 20 {
        return None;
    }
    let payload_off = tcp_off.checked_add(tcp_hdr_len)?;
    if raw.len() < payload_off {
        return None;
    }
    Some((is_v6, tcp_off, payload_off))
}

/// Splits an outbound TLS ClientHello IP/TCP packet at `split_pos = 1`,
/// returning `(seg2_tail, seg1_head)` in wire emission order.
pub fn split_client_hello_packet(raw: &[u8]) -> Option<(Vec<u8>, Vec<u8>)> {
    let (is_v6, tcp_off, payload_off) = parse_tcp_offsets(raw)?;
    let payload = &raw[payload_off..];
    if payload.len() < 2 {
        return None;
    }

    let seg1 = build_split_segment(raw, is_v6, tcp_off, payload_off, &payload[..1], 0, 0)?;
    let seg2 = build_split_segment(raw, is_v6, tcp_off, payload_off, &payload[1..], 1, 1)?;
    Some((seg2, seg1))
}

fn build_split_segment(
    raw: &[u8],
    is_v6: bool,
    tcp_off: usize,
    payload_off: usize,
    segment_payload: &[u8],
    seq_offset: u32,
    ip_id_delta: u16,
) -> Option<Vec<u8>> {
    let total_len = payload_off.checked_add(segment_payload.len())?;
    let mut pkt = Vec::with_capacity(total_len);
    pkt.extend_from_slice(&raw[..payload_off]);
    pkt.extend_from_slice(segment_payload);

    if is_v6 {
        let v6_payload_len = u16::try_from(total_len.checked_sub(40)?).ok()?;
        pkt[4..6].copy_from_slice(&v6_payload_len.to_be_bytes());
    } else {
        let v4_total_len = u16::try_from(total_len).ok()?;
        pkt[2..4].copy_from_slice(&v4_total_len.to_be_bytes());
        if ip_id_delta != 0 {
            let cur_id = u16::from_be_bytes([pkt[4], pkt[5]]);
            pkt[4..6].copy_from_slice(&cur_id.wrapping_add(ip_id_delta).to_be_bytes());
        }
        pkt[10] = 0;
        pkt[11] = 0;
        let ip_sum = internet_checksum(&pkt[..tcp_off]);
        pkt[10..12].copy_from_slice(&ip_sum.to_be_bytes());
    }

    if seq_offset != 0 {
        let cur_seq = u32::from_be_bytes([
            pkt[tcp_off + 4],
            pkt[tcp_off + 5],
            pkt[tcp_off + 6],
            pkt[tcp_off + 7],
        ]);
        pkt[tcp_off + 4..tcp_off + 8]
            .copy_from_slice(&cur_seq.wrapping_add(seq_offset).to_be_bytes());
    }

    recompute_tcp_checksum(&mut pkt, is_v6, tcp_off)?;
    Some(pkt)
}

fn recompute_tcp_checksum(pkt: &mut [u8], is_v6: bool, tcp_off: usize) -> Option<()> {
    if pkt.len() < tcp_off + 20 {
        return None;
    }
    pkt[tcp_off + 16] = 0;
    pkt[tcp_off + 17] = 0;
    let tcp_len = pkt.len() - tcp_off;
    let mut sum: u32 = 0;
    if is_v6 {
        sum = sum_words(sum, &pkt[8..24]);
        sum = sum_words(sum, &pkt[24..40]);
        sum = sum_words(sum, &(tcp_len as u32).to_be_bytes());
        sum = sum_words(sum, &[0, 0, 0, 6]);
    } else {
        sum = sum_words(sum, &pkt[12..16]);
        sum = sum_words(sum, &pkt[16..20]);
        sum = sum_words(sum, &[0, 6]);
        sum = sum_words(sum, &(tcp_len as u16).to_be_bytes());
    }
    sum = sum_words(sum, &pkt[tcp_off..]);
    let cs = fold_checksum(sum);
    pkt[tcp_off + 16..tcp_off + 18].copy_from_slice(&cs.to_be_bytes());
    Some(())
}

fn internet_checksum(data: &[u8]) -> u16 {
    fold_checksum(sum_words(0, data))
}

fn sum_words(mut sum: u32, data: &[u8]) -> u32 {
    let mut i = 0;
    while i + 1 < data.len() {
        sum += u16::from_be_bytes([data[i], data[i + 1]]) as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    sum
}

fn fold_checksum(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_client_hello(sni: &str) -> Vec<u8> {
        let name = sni.as_bytes();
        let mut ext = Vec::new();
        // SNI extension (0x0000)
        ext.extend_from_slice(&0x0000u16.to_be_bytes());
        let list_len = 3 + name.len();
        ext.extend_from_slice(&((2 + list_len) as u16).to_be_bytes());
        ext.extend_from_slice(&(list_len as u16).to_be_bytes());
        ext.push(0x00); // host_name
        ext.extend_from_slice(&(name.len() as u16).to_be_bytes());
        ext.extend_from_slice(name);

        let mut body = Vec::new();
        body.extend_from_slice(&[0x03, 0x03]); // TLS 1.2
        body.extend_from_slice(&[0xAA; 32]); // random
        body.push(0); // session_id len
        body.extend_from_slice(&2u16.to_be_bytes()); // cipher_suites len
        body.extend_from_slice(&[0x13, 0x01]);
        body.push(1); // compression_methods len
        body.push(0);
        body.extend_from_slice(&(ext.len() as u16).to_be_bytes());
        body.extend_from_slice(&ext);

        let mut hs = Vec::new();
        hs.push(0x01); // ClientHello
        let blen = body.len();
        hs.push(((blen >> 16) & 0xFF) as u8);
        hs.push(((blen >> 8) & 0xFF) as u8);
        hs.push((blen & 0xFF) as u8);
        hs.extend_from_slice(&body);

        let mut rec = Vec::new();
        rec.push(0x16);
        rec.extend_from_slice(&[0x03, 0x01]);
        rec.extend_from_slice(&(hs.len() as u16).to_be_bytes());
        rec.extend_from_slice(&hs);
        rec
    }

    fn build_ipv4_tcp_with_opts(payload: &[u8]) -> Vec<u8> {
        // 20B IPv4 + 32B TCP (20B base + 12B TS/NOP options)
        let tcp_off = 20usize;
        let tcp_hdr_len = 32usize;
        let total = tcp_off + tcp_hdr_len + payload.len();
        let mut pkt = vec![0u8; total];
        pkt[0] = 0x45;
        pkt[2..4].copy_from_slice(&(total as u16).to_be_bytes());
        pkt[4..6].copy_from_slice(&0x1234u16.to_be_bytes());
        pkt[8] = 128;
        pkt[9] = 6;
        pkt[12..16].copy_from_slice(&[192, 168, 1, 50]);
        pkt[16..20].copy_from_slice(&[23, 200, 10, 5]);
        let ip_cs = internet_checksum(&pkt[..20]);
        pkt[10..12].copy_from_slice(&ip_cs.to_be_bytes());

        pkt[20..22].copy_from_slice(&54321u16.to_be_bytes());
        pkt[22..24].copy_from_slice(&443u16.to_be_bytes());
        pkt[24..28].copy_from_slice(&1000u32.to_be_bytes());
        pkt[28..32].copy_from_slice(&2000u32.to_be_bytes());
        pkt[32] = ((tcp_hdr_len / 4) << 4) as u8;
        pkt[33] = 0x18; // PSH|ACK
        pkt[34..36].copy_from_slice(&64240u16.to_be_bytes());
        // TCP options (NOP, NOP, Timestamp)
        pkt[40..52].copy_from_slice(&[1, 1, 8, 10, 0, 0, 1, 2, 0, 0, 3, 4]);
        pkt[52..].copy_from_slice(payload);
        recompute_tcp_checksum(&mut pkt, false, 20);
        pkt
    }

    fn build_ipv6_tcp(payload: &[u8]) -> Vec<u8> {
        let total = 40 + 20 + payload.len();
        let mut pkt = vec![0u8; total];
        pkt[0] = 0x60;
        pkt[4..6].copy_from_slice(&((20 + payload.len()) as u16).to_be_bytes());
        pkt[6] = 6;
        pkt[7] = 64;
        pkt[8..24].copy_from_slice(&[0x24, 0x05, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        pkt[24..40].copy_from_slice(&[0x26, 0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2]);
        pkt[40..42].copy_from_slice(&55555u16.to_be_bytes());
        pkt[42..44].copy_from_slice(&443u16.to_be_bytes());
        pkt[44..48].copy_from_slice(&u32::MAX.to_be_bytes()); // tests wrapping seq+1
        pkt[52] = 0x50;
        pkt[53] = 0x18;
        pkt[60..].copy_from_slice(payload);
        recompute_tcp_checksum(&mut pkt, true, 40);
        pkt
    }

    #[test]
    fn extract_sni_valid_and_truncated_1440_safe() {
        let ch = build_client_hello("Store.SteamPowered.com");
        assert_eq!(extract_sni(&ch).as_deref(), Some("store.steampowered.com"));

        // Truncated at every possible boundary must never panic.
        for cut in 0..ch.len() {
            let _ = extract_sni(&ch[..cut]);
        }

        // Simulate 1440-byte MSS truncation right inside extensions.
        let mut long_sni = "a".repeat(1380);
        long_sni.push_str(".steampowered.com");
        let big = build_client_hello(&long_sni);
        assert!(big.len() > 1440);
        assert_eq!(extract_sni(&big[..1440]), None);
    }

    #[test]
    fn steam_sni_matching_excludes_games() {
        assert!(is_steam_sni("store.steampowered.com"));
        assert!(is_steam_sni("STORE.STEAMSTATIC.COM"));
        assert!(is_steam_sni("steamcommunity.com"));
        assert!(is_steam_sni("steampipe.akamaized.net"));
        assert!(!is_steam_sni("valorant.akamaized.net"));
        assert!(!is_steam_sni("fakesteampowered.com"));
        assert!(!is_steam_sni("riotgames.com"));
    }

    #[test]
    fn split_ipv4_with_options_and_ipv6_wrap() {
        let ch = build_client_hello("store.steampowered.com");
        let v4 = build_ipv4_tcp_with_opts(&ch);
        let (seg2, seg1) = split_client_hello_packet(&v4).expect("split ipv4");

        // Header + options preserved verbatim
        assert_eq!(&seg1[40..52], &v4[40..52]);
        assert_eq!(&seg2[40..52], &v4[40..52]);
        // Lengths
        assert_eq!(u16::from_be_bytes([seg1[2], seg1[3]]) as usize, seg1.len());
        assert_eq!(u16::from_be_bytes([seg2[2], seg2[3]]) as usize, seg2.len());
        assert_eq!(seg1.len(), 52 + 1);
        assert_eq!(seg2.len(), 52 + ch.len() - 1);
        // IP id & TCP seq
        assert_eq!(u16::from_be_bytes([seg1[4], seg1[5]]), 0x1234);
        assert_eq!(u16::from_be_bytes([seg2[4], seg2[5]]), 0x1235);
        assert_eq!(u32::from_be_bytes([seg1[24], seg1[25], seg1[26], seg1[27]]), 1000);
        assert_eq!(u32::from_be_bytes([seg2[24], seg2[25], seg2[26], seg2[27]]), 1001);
        // Reassembly matches original payload exactly
        let mut reassembled = Vec::new();
        reassembled.extend_from_slice(&seg1[52..]);
        reassembled.extend_from_slice(&seg2[52..]);
        assert_eq!(reassembled, ch);
        // Checksums verify to 0 under Internet checksum
        assert_eq!(internet_checksum(&seg1[..20]), 0);
        assert_eq!(internet_checksum(&seg2[..20]), 0);

        // Verify TCP checksums by checking recomputation yields identical bytes
        let mut s1_chk = seg1.clone();
        recompute_tcp_checksum(&mut s1_chk, false, 20);
        assert_eq!(s1_chk, seg1);
        let mut s2_chk = seg2.clone();
        recompute_tcp_checksum(&mut s2_chk, false, 20);
        assert_eq!(s2_chk, seg2);

        // IPv6 + seq wraparound
        let v6 = build_ipv6_tcp(&ch);
        let (v6_seg2, v6_seg1) = split_client_hello_packet(&v6).expect("split ipv6");
        assert_eq!(u16::from_be_bytes([v6_seg1[4], v6_seg1[5]]) as usize, 20 + 1);
        assert_eq!(
            u16::from_be_bytes([v6_seg2[4], v6_seg2[5]]) as usize,
            20 + ch.len() - 1
        );
        assert_eq!(
            u32::from_be_bytes([v6_seg1[44], v6_seg1[45], v6_seg1[46], v6_seg1[47]]),
            u32::MAX
        );
        assert_eq!(
            u32::from_be_bytes([v6_seg2[44], v6_seg2[45], v6_seg2[46], v6_seg2[47]]),
            0
        );
        let mut v6_reassembled = Vec::new();
        v6_reassembled.extend_from_slice(&v6_seg1[60..]);
        v6_reassembled.extend_from_slice(&v6_seg2[60..]);
        assert_eq!(v6_reassembled, ch);
    }
}
