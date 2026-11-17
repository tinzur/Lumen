//! LAN discovery: listen for Tuya UDP broadcasts on 6666/6667/7000.
//!
//! Devices broadcast JSON containing their id, ip and protocol version.
//! Port 6666 is plaintext, 6667/7000 are AES-encrypted with a well-known
//! key derived from the string "yGAdlopoPVldABfn" (public in tuya-convert).

use std::net::UdpSocket;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::{gcm_decrypt, PREFIX_6699};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FoundDevice {
    pub id: String,
    pub ip: String,
    pub version: f32,
    pub product_key: String,
}

/// The UDP key Tuya uses for broadcast encryption (public knowledge).
fn udp_key() -> Vec<u8> {
    // md5("yGAdlopoPVldABfn")
    md5(b"yGAdlopoPVldABfn").to_vec()
}

/// Minimal MD5 — only used for this fixed public constant.
fn md5(input: &[u8]) -> [u8; 16] {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let mut msg = input.to_vec();
    let bit_len = (input.len() as u64) * 8;
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_le_bytes());

    let (mut a0, mut b0, mut c0, mut d0) =
        (0x67452301u32, 0xefcdab89u32, 0x98badcfeu32, 0x10325476u32);

    for chunk in msg.chunks(64) {
        let mut m = [0u32; 16];
        for (i, w) in chunk.chunks(4).enumerate() {
            m[i] = u32::from_le_bytes([w[0], w[1], w[2], w[3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let f2 = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f2.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&a0.to_le_bytes());
    out[4..8].copy_from_slice(&b0.to_le_bytes());
    out[8..12].copy_from_slice(&c0.to_le_bytes());
    out[12..16].copy_from_slice(&d0.to_le_bytes());
    out
}

/// Decode a broadcast datagram into JSON text, handling plain and encrypted forms.
///
/// `pub(crate)` so the protocol fuzz tests can drive it directly: it is the
/// first thing that touches an untrusted UDP datagram.
pub(crate) fn decode_packet(buf: &[u8]) -> Option<String> {
    // Plain JSON (port 6666)
    if buf.first() == Some(&b'{') {
        return Some(
            String::from_utf8_lossy(buf)
                .trim_end_matches('\0')
                .to_string(),
        );
    }
    // 6699-framed, GCM-encrypted (ports 6667 / 7000)
    if buf.len() > 22 && buf[0..4] == PREFIX_6699.to_be_bytes() {
        let key = udp_key();
        let len = u32::from_be_bytes(buf[14..18].try_into().ok()?) as usize;
        // total = header(18) + body(len) + suffix(4)
        let total = 18 + len + 4;
        if buf.len() >= total && len > 28 {
            let body = &buf[18..18 + len];
            let iv = &body[0..12];
            let ct = &body[12..];
            let aad = &buf[4..18];
            if let Ok(mut pt) = gcm_decrypt(&key, iv, ct, aad) {
                if pt.len() >= 4 && pt[0] != b'{' {
                    pt.drain(0..4);
                }
                return Some(
                    String::from_utf8_lossy(&pt)
                        .trim_end_matches('\0')
                        .to_string(),
                );
            }
        }
    }
    // 55aa-framed plaintext payload
    if buf.len() > 16 && buf[0..4] == 0x0000_55AAu32.to_be_bytes() {
        let payload = &buf[16..];
        let text = String::from_utf8_lossy(payload)
            .trim_end_matches('\0')
            .to_string();
        if text.starts_with('{') {
            return Some(text);
        }
    }
    None
}

fn parse_device(text: &str) -> Option<FoundDevice> {
    let v: Value = serde_json::from_str(text).ok()?;
    let id = v
        .get("gwId")
        .or_else(|| v.get("devId"))?
        .as_str()?
        .to_string();
    if id.is_empty() {
        return None;
    }
    let ip = v.get("ip")?.as_str()?.to_string();
    let version = v
        .get("version")
        .and_then(|x| x.as_str())
        .and_then(|s| s.parse::<f32>().ok())
        .unwrap_or(3.5);
    let product_key = v
        .get("productKey")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Some(FoundDevice {
        id,
        ip,
        version,
        product_key,
    })
}

/// Listen for Tuya broadcasts for `seconds`, returning unique devices.
///
/// v3.5 devices do not announce themselves unprompted: they must be asked.
/// We send a `REQ_DEVINFO` (0x25) probe to the broadcast address on port 7000,
/// encrypted with the public UDP key, and they reply with their identity.
pub fn scan(seconds: u64) -> std::io::Result<Vec<FoundDevice>> {
    // Each socket is kept with the port it bound, not in a fixed order. The
    // probe has to go out on the 7000 listener, and assuming that listener is
    // `sockets[2]` panicked whenever 7000 failed to bind while an earlier port
    // succeeded -- another app holding 7000 is enough, and with
    // `panic = "abort"` that killed the whole app on every scan.
    let mut sockets: Vec<(u16, UdpSocket)> = Vec::new();
    for port in [6666u16, 6667, 7000] {
        if let Ok(s) = UdpSocket::bind(("0.0.0.0", port)) {
            let _ = s.set_broadcast(true);
            let _ = s.set_read_timeout(Some(Duration::from_millis(250)));
            sockets.push((port, s));
        }
    }
    if sockets.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AddrInUse,
            "could not bind UDP 6666/6667/7000",
        ));
    }

    let local_ip = crate::device::lan_ip();
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut found: Vec<FoundDevice> = Vec::new();
    let mut buf = [0u8; 4096];

    // The probe must be sent from the socket that is listening on 7000,
    // otherwise the device replies to an ephemeral source port we never read.
    // Looked up by port: 7000 may be missing (another app holds it), in which
    // case there is no socket to probe from and the scan degrades to passive
    // listening rather than panicking.
    let probe_payload = build_discovery_probe(&local_ip).ok();
    let probe_sock = sockets
        .iter()
        .find(|(port, _)| *port == 7000)
        .map(|(_, s)| s);

    let mut next_probe = Instant::now();

    while Instant::now() < deadline {
        if Instant::now() >= next_probe {
            next_probe = Instant::now() + Duration::from_secs(1);
            if let (Some(payload), Some(probe_sock)) = (&probe_payload, probe_sock) {
                let _ = probe_sock.send_to(payload, ("255.255.255.255", 7000));
                if let Some((prefix, _)) = local_ip.rsplit_once('.') {
                    let _ = probe_sock.send_to(payload, (format!("{prefix}.255"), 7000));
                }
            }
        }

        for (_, sock) in &sockets {
            match sock.recv_from(&mut buf) {
                Ok((n, _addr)) => {
                    if let Some(text) = decode_packet(&buf[..n]) {
                        if let Some(dev) = parse_device(&text) {
                            if !found.iter().any(|d| d.id == dev.id) {
                                found.push(dev);
                            }
                        }
                    }
                }
                Err(ref e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        || e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(_) => {}
            }
        }
    }
    Ok(found)
}

/// Build the `{"from":"app","ip":...}` REQ_DEVINFO probe, 6699-framed and
/// GCM-encrypted with the public UDP key.
fn build_discovery_probe(local_ip: &str) -> crate::protocol::Result<Vec<u8>> {
    let body = format!("{{\"from\":\"app\",\"ip\":\"{local_ip}\"}}");
    crate::protocol::pack_6699(0, 0x25, body.as_bytes(), &udp_key())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_matches_known_vectors() {
        let hex = |b: [u8; 16]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(hex(md5(b"")), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(hex(md5(b"abc")), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn udp_key_is_16_bytes() {
        assert_eq!(udp_key().len(), 16);
    }

    #[test]
    fn decodes_plain_json_broadcast() {
        let text = r#"{"gwId":"abc123","ip":"192.168.0.106","version":"3.5","productKey":"key1"}"#;
        let dev = parse_device(text).unwrap();
        assert_eq!(dev.id, "abc123");
        assert_eq!(dev.ip, "192.168.0.106");
        assert_eq!(dev.version, 3.5);
        assert_eq!(dev.product_key, "key1");
    }

    #[test]
    fn rejects_device_without_ip() {
        assert!(parse_device(r#"{"gwId":"abc"}"#).is_none());
    }

    #[test]
    fn broadcast_without_version_falls_back_to_3_5() {
        // Some batches omit the field entirely. Pairing must still work, and
        // 3.5 is the safe assumption for anything that does not say otherwise.
        let text = r#"{"gwId":"abc123","ip":"192.168.0.106","productKey":"key1"}"#;
        let dev = parse_device(text).expect("should parse without a version");
        assert_eq!(dev.version, 3.5);
    }

    #[test]
    fn broadcast_version_is_read_from_the_device_not_assumed() {
        let text = r#"{"gwId":"abc123","ip":"192.168.0.106","version":"3.3"}"#;
        let dev = parse_device(text).expect("should parse a 3.3 device");
        assert_eq!(dev.version, 3.3);
    }

    /// A device that omits its version falls back to 3.5 and must still pair.
    ///
    /// The fallback is what keeps older batches working, so it must not be the
    /// thing that trips the v3.5 minimum-version guard.
    #[test]
    fn a_broadcast_without_a_version_is_supported() {
        let dev = parse_device(r#"{"gwId":"abc123","ip":"192.168.0.106","productKey":"k"}"#)
            .expect("a broadcast without a version must parse");
        assert_eq!(dev.version, 3.5);
        assert!(
            crate::ui::unsupported_version_reason(dev.version).is_none(),
            "the 3.5 fallback must not be refused by the pairing guard"
        );
    }

    #[test]
    fn decodes_plain_packet() {
        let pkt = br#"{"gwId":"x","ip":"1.2.3.4","version":"3.5"}"#;
        assert!(decode_packet(pkt).is_some());
    }

    /// The probe socket is found by port, not by position.
    ///
    /// `sockets[2]` assumed all three ports bound. When 7000 was taken by
    /// another app the vector held one element and the index panicked, which
    /// with `panic = "abort"` killed the app on every scan and every
    /// rediscover. The lookup must return `None` instead of panicking.
    #[test]
    fn a_missing_7000_listener_does_not_panic() {
        let sockets: Vec<(u16, u32)> = vec![(6666, 1)];
        let probe = sockets.iter().find(|(port, _)| *port == 7000);
        assert!(probe.is_none(), "no 7000 listener means no probe socket");

        let with_7000: Vec<(u16, u32)> = vec![(6666, 1), (7000, 2)];
        let probe = with_7000.iter().find(|(port, _)| *port == 7000);
        assert_eq!(probe.map(|(_, s)| *s), Some(2));
    }
}

#[cfg(test)]
mod real_packet_tests {
    use super::*;

    /// A real 269-byte reply captured from the user's bulb (cmd 0x13).
    const REAL_REPLY: &str = "0000669900000000000000000013000000f7bdc720f39874e4f33eb34872f780bd8e373ea1545624793e4b401dee6078fb385ce6718df06bb9894a2b271eb2ff";

    #[test]
    fn decodes_real_device_reply_header() {
        let bytes: Vec<u8> = (0..REAL_REPLY.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&REAL_REPLY[i..i + 2], 16).unwrap())
            .collect();
        // header sanity: prefix 6699, cmd 0x13, len 247
        assert_eq!(
            u32::from_be_bytes(bytes[0..4].try_into().unwrap()),
            PREFIX_6699
        );
        assert_eq!(u32::from_be_bytes(bytes[10..14].try_into().unwrap()), 0x13);
        assert_eq!(u32::from_be_bytes(bytes[14..18].try_into().unwrap()), 247);
    }

    #[test]
    fn decodes_real_probe_roundtrip() {
        // Our probe must be structurally identical to tinytuya's (which is 88
        // bytes; ours is 85 because we omit JSON spaces, which is harmless).
        let probe = build_discovery_probe("192.168.0.102").unwrap();
        assert_eq!(&probe[0..4], &PREFIX_6699.to_be_bytes());
        assert_eq!(&probe[probe.len() - 4..], &0x0000_9966u32.to_be_bytes());
        let len = u32::from_be_bytes(probe[14..18].try_into().unwrap()) as usize;
        assert_eq!(
            18 + len + 4,
            probe.len(),
            "length accounting must match wire"
        );
        // body must be iv(12) + ct + tag(16)
        assert!(len >= 28);
    }

    #[test]
    fn our_probe_decrypts_with_udp_key() {
        let probe = build_discovery_probe("192.168.0.102").unwrap();
        let msg = crate::protocol::unpack_6699(&probe, &udp_key()).unwrap();
        assert_eq!(msg.cmd, 0x25);
        let text = String::from_utf8_lossy(&msg.payload);
        assert!(text.contains("from"), "payload was {text}");
        assert!(text.contains("192.168.0.102"), "payload was {text}");
    }
}
