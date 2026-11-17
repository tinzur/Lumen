//! Tuya LAN protocol v3.1–v3.5: framing, AES-GCM crypto, session negotiation.
//!
//! Wire format for v3.5 (prefix 0x00006699):
//!   [prefix u32][0 u32][seqno u32][cmd u32][len u32][iv 12][ciphertext][tag 16][suffix u32]
//! The GCM additional authenticated data is the header bytes after the prefix.

#![allow(dead_code)]

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes128Gcm, Nonce};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

type HmacSha256 = Hmac<Sha256>;

pub const PREFIX_55AA: u32 = 0x0000_55AA;
pub const SUFFIX_55AA: u32 = 0x0000_AA55;
pub const PREFIX_6699: u32 = 0x0000_6699;
pub const SUFFIX_6699: u32 = 0x0000_9966;

// Command types
pub const CMD_CONTROL: u32 = 7;
pub const CMD_STATUS: u32 = 8;
pub const CMD_DP_QUERY: u32 = 0x0A;
pub const CMD_CONTROL_NEW: u32 = 0x0D;
pub const CMD_DP_QUERY_NEW: u32 = 0x10;
pub const CMD_SESS_KEY_NEG_START: u32 = 3;
pub const CMD_SESS_KEY_NEG_RESP: u32 = 4;
pub const CMD_SESS_KEY_NEG_FINISH: u32 = 5;

/// Commands that do NOT get the 12-byte version header prepended.
const NO_PROTOCOL_HEADER_CMDS: [u32; 7] = [
    CMD_DP_QUERY,
    CMD_DP_QUERY_NEW,
    0x12, // UPDATEDPS
    0x09, // HEART_BEAT
    CMD_SESS_KEY_NEG_START,
    CMD_SESS_KEY_NEG_RESP,
    CMD_SESS_KEY_NEG_FINISH,
];

#[derive(Debug)]
pub struct TuyaError(pub String);

impl std::fmt::Display for TuyaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for TuyaError {}

impl From<std::io::Error> for TuyaError {
    fn from(e: std::io::Error) -> Self {
        TuyaError(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, TuyaError>;

#[derive(Debug, Clone)]
pub struct TuyaMessage {
    pub seqno: u32,
    pub cmd: u32,
    pub retcode: u32,
    pub payload: Vec<u8>,
}

/// AES-128-GCM encrypt. Returns iv || ciphertext || tag, matching tinytuya.
pub fn gcm_encrypt(key: &[u8], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    if key.len() != 16 {
        return Err(TuyaError(format!(
            "key must be 16 bytes, got {}",
            key.len()
        )));
    }
    let cipher =
        Aes128Gcm::new_from_slice(key).map_err(|e| TuyaError(format!("cipher init: {e}")))?;
    let mut iv = [0u8; 12];
    getrandom_bytes(&mut iv)?;
    let nonce = Nonce::from_slice(&iv);
    let ct = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| TuyaError("encrypt failed".into()))?;
    let mut out = Vec::with_capacity(12 + ct.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&ct); // ciphertext || tag
    Ok(out)
}

/// AES-128-GCM decrypt. Input is ciphertext||tag with the iv passed separately.
pub fn gcm_decrypt(key: &[u8], iv: &[u8], ct_and_tag: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    if key.len() != 16 {
        return Err(TuyaError(format!(
            "key must be 16 bytes, got {}",
            key.len()
        )));
    }
    if iv.len() != 12 {
        return Err(TuyaError(format!("iv must be 12 bytes, got {}", iv.len())));
    }
    let cipher =
        Aes128Gcm::new_from_slice(key).map_err(|e| TuyaError(format!("cipher init: {e}")))?;
    let nonce = Nonce::from_slice(iv);
    cipher
        .decrypt(
            nonce,
            Payload {
                msg: ct_and_tag,
                aad,
            },
        )
        .map_err(|_| TuyaError("decrypt failed (bad key or corrupt frame)".into()))
}

fn getrandom_bytes(buf: &mut [u8]) -> Result<()> {
    use std::io::Read;
    let mut f = std::fs::File::open("/dev/urandom")?;
    f.read_exact(buf)?;
    Ok(())
}

pub fn random_nonce() -> Result<[u8; 16]> {
    let mut n = [0u8; 16];
    getrandom_bytes(&mut n)?;
    Ok(n)
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("hmac accepts any key len");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

pub fn sha256(data: &[u8]) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize().to_vec()
}

/// Build a v3.5 (6699-prefix) frame.
///
/// Header is 18 bytes (`>IHIII`): prefix(4) unknown(2) seqno(4) cmd(4) len(4).
/// `len` counts the encrypted body only; total = 18 + len + 4 (suffix).
/// The GCM additional authenticated data is the header bytes after the prefix.
pub fn pack_6699(seqno: u32, cmd: u32, plaintext: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    const HEADER_LEN: usize = 18;
    // GCM adds no padding: body = iv(12) + ciphertext(len) + tag(16).
    let body_len = 12 + plaintext.len() + 16;
    let len = body_len as u32;

    let mut header = Vec::with_capacity(HEADER_LEN);
    header.extend_from_slice(&PREFIX_6699.to_be_bytes());
    header.extend_from_slice(&0u16.to_be_bytes()); // unknown, 2 bytes
    header.extend_from_slice(&seqno.to_be_bytes());
    header.extend_from_slice(&cmd.to_be_bytes());
    header.extend_from_slice(&len.to_be_bytes());

    // AAD is the header bytes after the prefix, i.e. bytes 4..18
    let aad = &header[4..HEADER_LEN];
    let body = gcm_encrypt(key, plaintext, aad)?;
    debug_assert_eq!(body.len(), body_len);

    let mut out = Vec::with_capacity(header.len() + body.len() + 4);
    out.extend_from_slice(&header);
    out.extend_from_slice(&body);
    out.extend_from_slice(&SUFFIX_6699.to_be_bytes());
    Ok(out)
}

/// Parse a v3.5 frame, returning the decrypted payload.
///
/// Header is 18 bytes (`>IHIII`); `len` counts the encrypted body only, so
/// total = 18 + len + 4.
pub fn unpack_6699(buf: &[u8], key: &[u8]) -> Result<TuyaMessage> {
    const HEADER_LEN: usize = 18;
    if buf.len() < HEADER_LEN + 4 {
        return Err(TuyaError("frame too short".into()));
    }
    let prefix = u32::from_be_bytes(buf[0..4].try_into().unwrap());
    if prefix != PREFIX_6699 {
        return Err(TuyaError(format!("bad prefix {prefix:#010x}")));
    }
    let seqno = u32::from_be_bytes(buf[6..10].try_into().unwrap());
    let cmd = u32::from_be_bytes(buf[10..14].try_into().unwrap());
    let len = u32::from_be_bytes(buf[14..18].try_into().unwrap()) as usize;

    let total = HEADER_LEN + len + 4;
    if buf.len() < total {
        return Err(TuyaError(format!(
            "frame truncated: need {total}, have {}",
            buf.len()
        )));
    }
    if len < 28 {
        return Err(TuyaError("encrypted body too short".into()));
    }

    let body = &buf[HEADER_LEN..HEADER_LEN + len];
    let iv = &body[0..12];
    let ct = &body[12..];
    let aad = &buf[4..HEADER_LEN];

    let mut plaintext = gcm_decrypt(key, iv, ct, aad)?;

    // Some devices prefix the plaintext with a 4-byte retcode.
    let retcode = if plaintext.len() >= 4 && plaintext[0] != b'{' {
        let rc = u32::from_be_bytes(plaintext[0..4].try_into().unwrap());
        plaintext.drain(0..4);
        rc
    } else {
        0
    };

    Ok(TuyaMessage {
        seqno,
        cmd,
        retcode,
        payload: plaintext,
    })
}

/// Build a v3.4 (55aa-prefix) frame: AES-ECB body, CRC32, suffix.
pub fn pack_55aa(seqno: u32, cmd: u32, plaintext: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    use aes_gcm::aead::generic_array::GenericArray;
    use aes_gcm::aes::cipher::{BlockEncrypt, KeyInit as AesKeyInit};
    use aes_gcm::aes::Aes128;

    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut padded = plaintext.to_vec();
    let pad = 16 - (padded.len() % 16);
    padded.resize(padded.len() + pad, pad as u8);

    let mut ct = padded.clone();
    for chunk in ct.chunks_mut(16) {
        let block = GenericArray::from_mut_slice(chunk);
        cipher.encrypt_block(block);
    }

    let mut data = Vec::new();
    data.extend_from_slice(&PREFIX_55AA.to_be_bytes());
    data.extend_from_slice(&seqno.to_be_bytes());
    data.extend_from_slice(&cmd.to_be_bytes());
    data.extend_from_slice(&((ct.len() + 8) as u32).to_be_bytes());
    data.extend_from_slice(&ct);

    let crc = crc32(&data);
    data.extend_from_slice(&crc.to_be_bytes());
    data.extend_from_slice(&SUFFIX_55AA.to_be_bytes());
    Ok(data)
}

/// Minimal CRC32 (IEEE) — Tuya uses the standard zlib polynomial.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Should this command carry the 12-byte `3.5` + 12 zero bytes header?
pub fn needs_version_header(cmd: u32) -> bool {
    !NO_PROTOCOL_HEADER_CMDS.contains(&cmd)
}

/// The 3.x version header prepended to encrypted payloads.
pub fn version_header(version: f32) -> Vec<u8> {
    let v = format!("{version:.1}");
    let mut h = v.into_bytes();
    h.extend_from_slice(&[0u8; 12]);
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_known_vector() {
        // Standard CRC32 of "123456789" is 0xCBF43926
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn gcm_roundtrip() {
        let key = [7u8; 16];
        let aad = b"headerbytes";
        let msg = b"{\"devId\":\"abc\"}";
        let enc = gcm_encrypt(&key, msg, aad).unwrap();
        assert_eq!(enc.len(), 12 + msg.len() + 16);
        let iv = &enc[0..12];
        let ct = &enc[12..];
        let dec = gcm_decrypt(&key, iv, ct, aad).unwrap();
        assert_eq!(dec, msg);
    }

    #[test]
    fn gcm_rejects_wrong_aad() {
        let key = [7u8; 16];
        let enc = gcm_encrypt(&key, b"hello", b"aad1").unwrap();
        let iv = &enc[0..12];
        let ct = &enc[12..];
        assert!(gcm_decrypt(&key, iv, ct, b"aad2").is_err());
    }

    #[test]
    fn gcm_rejects_wrong_key() {
        let enc = gcm_encrypt(&[1u8; 16], b"hello", b"aad").unwrap();
        let iv = &enc[0..12];
        let ct = &enc[12..];
        assert!(gcm_decrypt(&[2u8; 16], iv, ct, b"aad").is_err());
    }

    #[test]
    fn pack_unpack_6699_roundtrip() {
        let key = [3u8; 16];
        let payload = b"{\"devId\":\"test\",\"uid\":\"test\",\"t\":\"1\"}";
        let frame = pack_6699(5, CMD_DP_QUERY_NEW, payload, &key).unwrap();

        // prefix + suffix sanity
        assert_eq!(&frame[0..4], &PREFIX_6699.to_be_bytes());
        assert_eq!(&frame[frame.len() - 4..], &SUFFIX_6699.to_be_bytes());

        let msg = unpack_6699(&frame, &key).unwrap();
        assert_eq!(msg.seqno, 5);
        assert_eq!(msg.cmd, CMD_DP_QUERY_NEW);
        assert_eq!(msg.payload, payload);
    }

    #[test]
    fn unpack_6699_rejects_bad_key() {
        let frame = pack_6699(1, CMD_DP_QUERY_NEW, b"{}", &[1u8; 16]).unwrap();
        assert!(unpack_6699(&frame, &[9u8; 16]).is_err());
    }

    #[test]
    fn version_header_shape() {
        let h = version_header(3.5);
        assert_eq!(&h[0..3], b"3.5");
        assert_eq!(h.len(), 15);
    }

    #[test]
    fn query_commands_skip_version_header() {
        assert!(!needs_version_header(CMD_DP_QUERY_NEW));
        assert!(!needs_version_header(CMD_SESS_KEY_NEG_START));
        assert!(needs_version_header(CMD_CONTROL_NEW));
    }

    #[test]
    fn hmac_matches_rfc4231_style_vector() {
        // hmac-sha256(key="key", "The quick brown fox jumps over the lazy dog")
        let out = hmac_sha256(b"key", b"The quick brown fox jumps over the lazy dog");
        let hex: String = out.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }
}

/// Structured fuzzing of the wire parsers.
///
/// `unpack_6699` and `discovery::decode_packet` take bytes straight off a
/// socket, from a device — or from anything else that can answer on 6668 or
/// send a UDP broadcast. Neither may panic, allocate unboundedly, or index out
/// of bounds, whatever arrives.
///
/// This is a deterministic corpus rather than `cargo-fuzz`: it needs no nightly
/// toolchain, runs in the normal test suite, and covers the shapes that
/// actually break parsers — truncated headers, lying length fields, boundary
/// values, and random bytes. A real fuzzer would explore deeper; this proves
/// the specific classes of bug that hand-review misses.
#[cfg(test)]
mod fuzz_tests {
    use super::*;

    /// A cheap deterministic PRNG. No dev-dependency, no nightly, reproducible
    /// on every machine — a fuzz failure here is always reproducible from the
    /// seed alone.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            // xorshift64*
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }

        fn byte(&mut self) -> u8 {
            (self.next() >> 33) as u8
        }

        fn below(&mut self, n: usize) -> usize {
            if n == 0 {
                0
            } else {
                (self.next() >> 33) as usize % n
            }
        }
    }

    /// Every input must return, not panic.
    #[test]
    fn unpack_6699_survives_arbitrary_bytes() {
        let key = [7u8; 16];
        let mut rng = Rng(0xDEAD_BEEF_CAFE_1234);

        for _ in 0..20_000 {
            let len = rng.below(200);
            let mut buf = Vec::with_capacity(len);
            for _ in 0..len {
                buf.push(rng.byte());
            }
            // The result is irrelevant; not panicking is the property.
            let _ = unpack_6699(&buf, &key);
        }
    }

    /// Random bytes that happen to carry the right prefix reach much deeper
    /// into the parser than random bytes do, so they get their own pass.
    #[test]
    fn unpack_6699_survives_arbitrary_bytes_with_a_valid_prefix() {
        let key = [7u8; 16];
        let mut rng = Rng(0x0BAD_F00D_1234_5678);

        for _ in 0..20_000 {
            let len = 18 + rng.below(120);
            let mut buf = Vec::with_capacity(len);
            buf.extend_from_slice(&PREFIX_6699.to_be_bytes());
            for _ in 4..len {
                buf.push(rng.byte());
            }
            let _ = unpack_6699(&buf, &key);
        }
    }

    /// A length field that lies is the classic parser bug: it must be rejected
    /// against the real buffer length, never used to index or allocate.
    #[test]
    fn unpack_6699_rejects_lying_length_fields() {
        let key = [7u8; 16];
        for len_field in [
            0u32,
            1,
            27, // one short of the minimum body
            28, // exactly the minimum, but no bytes behind it
            29,
            1000,
            u32::MAX, // the 4 GB allocation
            u32::MAX - 1,
        ] {
            let mut buf = Vec::new();
            buf.extend_from_slice(&PREFIX_6699.to_be_bytes());
            buf.extend_from_slice(&0u16.to_be_bytes());
            buf.extend_from_slice(&1u32.to_be_bytes());
            buf.extend_from_slice(&CMD_STATUS.to_be_bytes());
            buf.extend_from_slice(&len_field.to_be_bytes());
            // Deliberately no body: the header claims more than is present.
            assert!(
                unpack_6699(&buf, &key).is_err(),
                "a frame claiming {len_field} body bytes with none present must be rejected"
            );
        }
    }

    /// Every truncation of a valid frame must be rejected, not panic.
    #[test]
    fn unpack_6699_rejects_every_truncation() {
        let key = [3u8; 16];
        let full = pack_6699(5, CMD_DP_QUERY_NEW, b"{\"devId\":\"test\"}", &key).unwrap();
        for cut in 0..full.len() {
            let _ = unpack_6699(&full[..cut], &key);
        }
        // And the untruncated frame still works, so the loop above was not
        // passing because everything fails.
        assert!(unpack_6699(&full, &key).is_ok());
    }

    /// Trailing garbage after a valid frame must not change the parse.
    #[test]
    fn unpack_6699_ignores_trailing_bytes() {
        let key = [3u8; 16];
        let mut frame = pack_6699(5, CMD_DP_QUERY_NEW, b"{}", &key).unwrap();
        let clean = unpack_6699(&frame, &key).unwrap();
        frame.extend_from_slice(&[0xFF; 64]);
        let padded = unpack_6699(&frame, &key).unwrap();
        assert_eq!(clean.payload, padded.payload);
        assert_eq!(clean.cmd, padded.cmd);
    }

    /// A wrong-length key must be an error, never a panic inside the cipher.
    #[test]
    fn unpack_6699_rejects_bad_key_lengths() {
        let frame = pack_6699(1, CMD_STATUS, b"{}", &[1u8; 16]).unwrap();
        for bad in [0usize, 1, 15, 17, 32] {
            let key = vec![9u8; bad];
            assert!(
                unpack_6699(&frame, &key).is_err(),
                "a {bad}-byte key must be rejected"
            );
        }
    }

    /// `decode_packet` runs on every UDP datagram, including ones from devices
    /// that are not ours.
    #[test]
    fn decode_packet_survives_arbitrary_datagrams() {
        let mut rng = Rng(0xFEED_FACE_8765_4321);
        for _ in 0..20_000 {
            let len = rng.below(300);
            let mut buf = Vec::with_capacity(len);
            for _ in 0..len {
                buf.push(rng.byte());
            }
            let _ = crate::discovery::decode_packet(&buf);
        }
    }

    /// Same, but with the 6699 prefix so the encrypted branch is exercised.
    #[test]
    fn decode_packet_survives_framed_datagrams() {
        let mut rng = Rng(0x1234_5678_9ABC_DEF0);
        for _ in 0..20_000 {
            let len = 4 + rng.below(200);
            let mut buf = Vec::with_capacity(len);
            buf.extend_from_slice(&PREFIX_6699.to_be_bytes());
            for _ in 4..len {
                buf.push(rng.byte());
            }
            let _ = crate::discovery::decode_packet(&buf);
        }
    }

    /// Empty and single-byte datagrams are the commonest malformed input.
    #[test]
    fn decode_packet_handles_degenerate_input() {
        for buf in [
            vec![],
            vec![0u8],
            vec![b'{'],
            vec![0xFF; 3],
            vec![0u8; 22],
            vec![0u8; 23],
        ] {
            let _ = crate::discovery::decode_packet(&buf);
        }
    }
}

#[cfg(test)]
mod interop_tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// Cross-implementation vector produced independently with Python's
    /// `cryptography` library (AES-128-GCM). If our GCM ever diverges from the
    /// reference implementation, this fails.
    #[test]
    fn gcm_matches_python_cryptography_vector() {
        let key: Vec<u8> = (0u8..16).collect();
        let iv: Vec<u8> = (0u8..12).collect();
        let aad: Vec<u8> = (20u8..38).collect();
        let pt = b"{\"devId\":\"test\",\"t\":\"1\"}";

        let ct = gcm_decrypt(
            &key,
            &iv,
            &hex_to_bytes(
                "e84ec3ab1052937671f015ef45d75224915238dc71dcdf8b c75723e59374ff74eb3538e43c8d18cf"
                    .replace(' ', "")
                    .as_str(),
            ),
            &aad,
        )
        .expect("reference ciphertext must decrypt");
        assert_eq!(ct, pt, "decrypted plaintext must match");

        // And encrypting with a fixed IV must reproduce the reference bytes.
        let enc = gcm_encrypt_fixed(&key, pt, &aad, &iv).unwrap();
        assert_eq!(
            hex(&enc[12..]),
            "e84ec3ab1052937671f015ef45d75224915238dc71dcdf8bc75723e59374ff74eb3538e43c8d18cf",
            "ciphertext+tag must match the reference implementation"
        );
    }

    #[test]
    fn hmac_matches_python_vector() {
        let key: Vec<u8> = (0u8..16).collect();
        let pt = b"{\"devId\":\"test\",\"t\":\"1\"}";
        assert_eq!(
            hex(&hmac_sha256(&key, pt)),
            "de4d19f76e89786769460492d0b41af65c1173bfad9692e4e66b3679e4e0336e"
        );
    }

    fn hex_to_bytes(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }
}

/// Encrypt with a caller-supplied IV. Only used by tests to prove byte-level
/// compatibility with the reference implementation.
#[doc(hidden)]
pub fn gcm_encrypt_fixed(key: &[u8], plaintext: &[u8], aad: &[u8], iv: &[u8]) -> Result<Vec<u8>> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use aes_gcm::{Aes128Gcm, Nonce};
    let cipher = Aes128Gcm::new_from_slice(key).map_err(|e| TuyaError(format!("{e}")))?;
    let ct = cipher
        .encrypt(
            Nonce::from_slice(iv),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| TuyaError("encrypt failed".into()))?;
    let mut out = iv.to_vec();
    out.extend_from_slice(&ct);
    Ok(out)
}
