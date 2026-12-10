//! Doc va sua goi tin IPv4/IPv6 + TCP/UDP o muc byte.
//!
//! Chi lam nhung gi app can:
//!   - doc cong/địa chỉ nguồn-đích (de biet goi DNS/QUIC/TLS nao)
//!   - đảo chiều gói (tra loi DNS ve ung dung)
//!   - thay payload UDP (gan ket qua DNS)
//!   - tach payload TCP thanh 2 goi (ne DPI doc SNI)

pub const PROTO_TCP: u8 = 6;
pub const PROTO_UDP: u8 = 17;

#[derive(Clone, Debug)]
pub struct PacketInfo {
    pub is_v6: bool,
    pub ip_offset: usize,
    pub ip_header_len: usize,
    pub payload_offset: usize,
    pub payload_len: usize,
    pub proto: u8,
    pub src_port: u16,
    pub dst_port: u16,
}

fn be16(b: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([b[off], b[off + 1]])
}

fn put_be16(b: &mut [u8], off: usize, v: u16) {
    b[off..off + 2].copy_from_slice(&v.to_be_bytes());
}

pub fn parse(pkt: &[u8]) -> Option<PacketInfo> {
    if pkt.is_empty() {
        return None;
    }
    let version = pkt[0] >> 4;
    let (is_v6, ip_header_len, proto, payload_offset) = match version {
        4 => {
            if pkt.len() < 20 {
                return None;
            }
            let ihl = (pkt[0] & 0x0F) as usize * 4;
            if ihl < 20 || pkt.len() < ihl {
                return None;
            }
            let proto = pkt[9];
            (false, ihl, proto, ihl)
        }
        6 => {
            if pkt.len() < 40 {
                return None;
            }
            (true, 40, pkt[6], 40)
        }
        _ => return None,
    };

    // IPv6 co the co extension header — bo qua cac header 0/43/60
    let mut proto = proto;
    let mut off = payload_offset;
    if is_v6 {
        let mut guard = 0;
        while matches!(proto, 0 | 43 | 60) && guard < 8 {
            if pkt.len() < off + 8 {
                return None;
            }
            let next = pkt[off];
            let hlen = (pkt[off + 1] as usize + 1) * 8;
            off += hlen;
            proto = next;
            guard += 1;
        }
    }

    let (src_port, dst_port) = match proto {
        PROTO_TCP => {
            if pkt.len() < off + 20 {
                return None;
            }
            (be16(pkt, off), be16(pkt, off + 2))
        }
        PROTO_UDP => {
            if pkt.len() < off + 8 {
                return None;
            }
            (be16(pkt, off), be16(pkt, off + 2))
        }
        _ => (0, 0),
    };

    let header_end = match proto {
        PROTO_TCP => {
            if pkt.len() < off + 20 {
                return None;
            }
            let doff = (pkt[off + 12] >> 4) as usize * 4;
            off + doff.max(20)
        }
        PROTO_UDP => off + 8,
        _ => off,
    };

    if pkt.len() < header_end {
        return None;
    }

    Some(PacketInfo {
        is_v6,
        ip_offset: 0,
        ip_header_len,
        payload_offset: header_end,
        payload_len: pkt.len() - header_end,
        proto,
        src_port,
        dst_port,
    })
}

/// Doi cho nguon/dich (IP + port + co che do outbound) de tra ket qua ve ung dung.
pub fn swap_direction(pkt: &mut [u8], addr: &mut crate::windivert::Address) -> bool {
    let info = match parse(pkt) {
        Some(i) => i,
        None => return false,
    };

    if info.is_v6 {
        if pkt.len() < 40 {
            return false;
        }
        let mut a = [0u8; 16];
        a.copy_from_slice(&pkt[8..24]);
        let mut b = [0u8; 16];
        b.copy_from_slice(&pkt[24..40]);
        pkt[8..24].copy_from_slice(&b);
        pkt[24..40].copy_from_slice(&a);
    } else {
        if pkt.len() < 20 {
            return false;
        }
        let mut a = [0u8; 4];
        a.copy_from_slice(&pkt[12..16]);
        let mut b = [0u8; 4];
        b.copy_from_slice(&pkt[16..20]);
        pkt[12..16].copy_from_slice(&b);
        pkt[16..20].copy_from_slice(&a);
    }

    // port
    let l4 = match info.proto {
        PROTO_TCP | PROTO_UDP => info.ip_header_len
            + if info.is_v6 {
                info.payload_offset - info.ip_header_len
            } else {
                0
            },
        _ => return true,
    };
    // tinh lai chinh xac: payload_offset - 20 (TCP) / -8 (UDP)
    let port_off = match info.proto {
        PROTO_TCP => info.payload_offset - 20,
        PROTO_UDP => info.payload_offset - 8,
        _ => return true,
    };
    let _ = l4;
    if pkt.len() >= port_off + 4 {
        let sp = be16(pkt, port_off);
        let dp = be16(pkt, port_off + 2);
        put_be16(pkt, port_off, dp);
        put_be16(pkt, port_off + 2, sp);
    }

    // dao co outbound -> goi thanh inbound
    addr.flags ^= 1 << 17;
    true
}

/// Thay payload UDP (gan ban ghi DNS tra ve). Tu sua do dai IP/UDP.
pub fn set_udp_payload(pkt: &mut Vec<u8>, payload: &[u8]) -> bool {
    let info = match parse(pkt) {
        Some(i) => i,
        None => return false,
    };
    if info.proto != PROTO_UDP {
        return false;
    }
    if payload.is_empty() || payload.len() > 9000 {
        return false; // nghi ngo -> de nguyen goi goc
    }
    let Some(l4) = info.payload_offset.checked_sub(8) else {
        return false;
    };
    if pkt.len() < info.payload_offset {
        return false;
    }

    // QUAN TRONG: `Vec::truncate` CHI cat ngan, KHONG keo dai duoc.
    // Ban tra loi DNS thuong DAI HON cau hoi (vi du hoi 26 byte, dap 101 byte),
    // nen phai dung `resize`. Da tung dung `truncate` o day va no panic:
    //   copy_from_slice: source slice length (101) does not match
    //                    destination slice length (26)
    let new_len = l4 + 8 + payload.len();
    pkt.resize(new_len, 0);

    let dst = l4 + 8;
    if pkt.len() < dst + payload.len() {
        return false;
    }
    pkt[dst..dst + payload.len()].copy_from_slice(payload);

    if info.is_v6 {
        if pkt.len() < 6 || new_len < 40 {
            return false;
        }
        let plen = (new_len - 40) as u16;
        put_be16(pkt, 4, plen);
    } else {
        if pkt.len() < 4 || new_len > u16::MAX as usize {
            return false;
        }
        put_be16(pkt, 2, new_len as u16);
    }
    put_be16(pkt, l4 + 4, (8 + payload.len()) as u16);
    true
}

/// Tach payload TCP thanh 2 goi: (goi dau, goi sau).
///
/// Goi sau co seq tang them `cut`, va cung duong di. DPI doc ClientHello
/// khong ghep lai duoc -> khong thay SNI.
pub fn tcp_split(pkt: &[u8], cut: usize) -> Option<(Vec<u8>, Vec<u8>)> {
    let info = parse(pkt)?;
    if info.proto != PROTO_TCP {
        return None;
    }
    if info.payload_len <= cut + 1 || cut == 0 {
        return None;
    }

    // --- goi 1: giu phan dau ---
    let mut p1 = pkt[..info.payload_offset + cut].to_vec();
    fix_ip_len(&mut p1, &info);

    // --- goi 2: phan con lai, seq += cut ---
    let mut p2 = pkt[..info.payload_offset].to_vec();
    p2.extend_from_slice(&pkt[info.payload_offset + cut..]);
    fix_ip_len(&mut p2, &info);

    let tcp_off = info.payload_offset - 20;
    let seq = u32::from_be_bytes([
        p2[tcp_off + 4],
        p2[tcp_off + 5],
        p2[tcp_off + 6],
        p2[tcp_off + 7],
    ]);
    let new_seq = seq.wrapping_add(cut as u32);
    p2[tcp_off + 4..tcp_off + 8].copy_from_slice(&new_seq.to_be_bytes());

    Some((p1, p2))
}

fn fix_ip_len(pkt: &mut [u8], info: &PacketInfo) {
    if pkt.is_empty() {
        return;
    }
    if (pkt[0] >> 4) == 4 {
        if pkt.len() >= 4 {
            put_be16(pkt, 2, pkt.len() as u16);
        }
    } else {
        if pkt.len() >= 6 {
            let plen = pkt.len().saturating_sub(40) as u16;
            put_be16(pkt, 4, plen);
        }
    }
    let _ = info;
}

// ---------------------------------------------------------------------------
// DNS wire format
// ---------------------------------------------------------------------------

/// Doc QNAME tu cau hoi DNS.
pub fn dns_qname(wire: &[u8]) -> Option<String> {
    if wire.len() < 13 {
        return None;
    }
    let mut pos = 12usize;
    let mut labels = Vec::new();
    while pos < wire.len() {
        let n = wire[pos] as usize;
        if n == 0 {
            return Some(labels.join(".").to_lowercase());
        }
        if n & 0xC0 != 0 {
            return None;
        }
        pos += 1;
        if pos + n > wire.len() {
            return None;
        }
        labels.push(String::from_utf8_lossy(&wire[pos..pos + n]).to_string());
        pos += n;
        if labels.len() > 64 {
            return None;
        }
    }
    None
}

/// Doc (QTYPE, QCLASS) cua cau hoi.
///
/// VI SAO CAN: cache DNS KHONG duoc chi theo ten mien. Windows hoi ca A va
/// AAAA cho moi ten; neu cache theo ten thi truy van AAAA nhan lai ban tra loi
/// A -> sai loai ban ghi -> Windows DNS Client coi la goi hong va tra ve
/// WSAHOST_NOT_FOUND (11003) cho MOI ten mien, ke ca google.com.
pub fn dns_qtype(wire: &[u8]) -> Option<(u16, u16)> {
    let pos = dns_qtype_offset(wire)?;
    if pos + 4 > wire.len() {
        return None;
    }
    Some((be16(wire, pos), be16(wire, pos + 2)))
}

/// Vi tri (byte) cua truong QTYPE trong cau hoi — de tao truy van A <-> AAAA
/// tu chinh goi cua client (prefetch).
pub fn dns_qtype_offset(wire: &[u8]) -> Option<usize> {
    if wire.len() < 12 {
        return None;
    }
    let mut pos = 12usize;
    loop {
        if pos >= wire.len() {
            return None;
        }
        let n = wire[pos] as usize;
        if n == 0 {
            pos += 1;
            break;
        }
        if n & 0xC0 != 0 {
            return None;
        }
        pos += 1 + n;
    }
    Some(pos)
}

/// Ten mien noi bo -> khong dua len DoH.
pub fn is_local_name(name: &str) -> bool {
    const LOCAL: &[&str] = &[
        ".local", ".lan", ".home", ".internal", ".localdomain", ".localhost",
        ".arpa", ".corp", ".home.arpa",
    ];
    if !name.contains('.') {
        return true;
    }
    LOCAL.iter().any(|s| name.ends_with(s))
}

/// Ban tra loi DNS nay co bi ISP dau doc khong (A record = 127.0.0.1 / 0.0.0.0)?
///
/// DAY LA HAM QUYET DINH CUA CA THIET KE:
///     Ta KHONG bat moi truy van DNS de tra loi bang DoH nua (cham, de timeout).
///     Thay vao do: de truy van di binh thuong (ISP tra loi trong ~5 ms), roi
///     xem ban tra loi. Chi khi thay 127.0.0.1 moi hoi DoH va sua lai.
///
///     Nho vay ten mien binh thuong (google, facebook...) khong bi them do tre
///     nao ca, va khong con loi NoDns hang loat.
pub fn dns_response_is_poisoned(wire: &[u8]) -> bool {
    if wire.len() < 12 {
        return false;
    }
    let flags = u16::from_be_bytes([wire[2], wire[3]]);
    if flags & 0x8000 == 0 {
        return false; // khong phai ban tra loi
    }
    let ancount = u16::from_be_bytes([wire[6], wire[7]]) as usize;
    if ancount == 0 {
        return false;
    }

    // bo qua phan QUESTION
    let mut pos = 12usize;
    loop {
        if pos >= wire.len() {
            return false;
        }
        let b = wire[pos];
        if b == 0 {
            pos += 1;
            break;
        }
        if b & 0xC0 == 0xC0 {
            pos += 2;
            break;
        }
        pos += b as usize + 1;
    }
    // qtype + qclass
    if pos + 4 > wire.len() {
        return false;
    }
    pos += 4;

    // duyet cac ANSWER
    for _ in 0..ancount {
        if pos >= wire.len() {
            return false;
        }
        // ten (co the la con tro nen)
        if wire[pos] & 0xC0 == 0xC0 {
            pos += 2;
        } else {
            while pos < wire.len() && wire[pos] != 0 {
                pos += wire[pos] as usize + 1;
            }
            pos += 1;
        }
        if pos + 10 > wire.len() {
            return false;
        }
        let rtype = u16::from_be_bytes([wire[pos], wire[pos + 1]]);
        let rdlen = u16::from_be_bytes([wire[pos + 8], wire[pos + 9]]) as usize;
        pos += 10;
        if rtype == 1 && rdlen == 4 && pos + 4 <= wire.len() {
            let a = [wire[pos], wire[pos + 1], wire[pos + 2], wire[pos + 3]];
            if a[0] == 127 || a == [0, 0, 0, 0] {
                return true;
            }
        }
        pos += rdlen;
    }
    false
}
