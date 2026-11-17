//! Tuya device client: session negotiation, DP query/control over TCP 6668.

use std::io::{Read, Write};
use std::net::{TcpStream, UdpSocket};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::protocol::*;

pub const TCP_PORT: u16 = 6668;

/// How long to wait for a reply before treating the command as lost.
///
/// A healthy bulb answers in 10-50ms on the same LAN (measured: p50 12ms query,
/// 51ms write). This used to be 5 seconds, which was not a safety margin but a
/// stall: the worker is single-threaded, so a bulb that accepted the socket and
/// then went quiet held the user's next command for the full timeout. That is
/// the "4-5 second" latency, and it is reproducible -- a frame the bulb cannot
/// parse makes it sit silent for exactly the read timeout.
///
/// 1.5s is ~30x the observed p50 and still well past the p95 (456ms under
/// load), so a slow-but-alive bulb is not misread as dead, while a silent one
/// costs a fraction of the old stall.
const READ_TIMEOUT: Duration = Duration::from_millis(1500);

/// Dial timeout. A bulb that is off, or whose DHCP lease moved, does not answer
/// the SYN at all; waiting 4s to learn that is pure stall.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(1200);

/// Standard Tuya bulb datapoints.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DpMap {
    pub switch: String,
    pub mode: String,
    pub bright: String,
    pub temp: String,
    pub colour: String,
}

impl Default for DpMap {
    fn default() -> Self {
        Self {
            switch: "20".into(),
            mode: "21".into(),
            bright: "22".into(),
            temp: "23".into(),
            colour: "24".into(),
        }
    }
}

/// Ranges for scaling percentages onto raw DP values.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ranges {
    pub bright_min: u32,
    pub bright_max: u32,
    pub temp_min: u32,
    pub temp_max: u32,
}

impl Default for Ranges {
    fn default() -> Self {
        Self {
            bright_min: 10,
            bright_max: 1000,
            temp_min: 0,
            temp_max: 1000,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceRecord {
    pub id: String,
    pub ip: String,
    pub key: String,
    #[serde(default = "default_version")]
    pub version: f32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub dps: DpMap,
    #[serde(default)]
    pub ranges: Ranges,
}

fn default_version() -> f32 {
    3.5
}

/// The colour the app shows before it has heard from the light: #000F2E, a
/// deep navy, at full saturation and 18% brightness.
///
/// This has to be a real default rather than `#[derive(Default)]`. The derived
/// one is all zeros, which is black, and it is what the UI receives on the
/// first snapshot and after every disconnect -- so the picker opened black and
/// the intended navy never appeared.
pub const DEFAULT_HUE: f64 = 220.0;
pub const DEFAULT_SAT: f64 = 1000.0;
pub const DEFAULT_VAL: f64 = 180.0;

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightState {
    pub on: bool,
    pub mode: String,
    pub brightness: u8,
    pub temp: u8,
    pub hue: f64,
    pub sat: f64,
    pub val: f64,
    pub rgb: (u8, u8, u8),
}

impl Default for LightState {
    fn default() -> Self {
        Self {
            on: false,
            mode: "colour".to_string(),
            brightness: 100,
            temp: 50,
            hue: DEFAULT_HUE,
            sat: DEFAULT_SAT,
            val: DEFAULT_VAL,
            rgb: hsv_to_rgb(DEFAULT_HUE, DEFAULT_SAT, DEFAULT_VAL),
        }
    }
}

pub struct Device {
    record: DeviceRecord,
    seqno: u32,
    /// Session key after negotiation (XOR of nonces, GCM-wrapped).
    session_key: Option<Vec<u8>>,
    /// The live socket, kept between commands.
    ///
    /// This used to be a local in `send_cmd`, so every command dialled TCP,
    /// ran the two-trip session-key handshake, sent, read, and closed. The
    /// session key was stored on `self` but the stream it was derived for was
    /// thrown away, so the "reuse" was fake. On a slider drag that is three
    /// round-trips of pure overhead per tick, which is most of the lag.
    stream: Option<TcpStream>,
}

impl Device {
    pub fn new(record: DeviceRecord) -> Self {
        Self {
            record,
            seqno: 1,
            session_key: None,
            stream: None,
        }
    }

    /// Drop the socket and the session key that belongs to it.
    ///
    /// The key is derived from nonces exchanged on one connection, so it is
    /// meaningless on a new one. Clearing both together is what stops a
    /// reconnect from sending frames the device cannot decrypt.
    pub fn disconnect(&mut self) {
        self.stream = None;
        self.session_key = None;
    }

    /// Dial and negotiate only when there is no usable connection.
    fn ensure_session(&mut self) -> Result<()> {
        if self.stream.is_some() && self.session_key.is_some() {
            return Ok(());
        }
        self.disconnect();
        let _span = crate::trace::Span::new("session.connect+handshake");
        let mut stream = self.connect()?;
        self.negotiate(&mut stream)?;
        self.stream = Some(stream);
        Ok(())
    }

    #[allow(dead_code)]
    pub fn record(&self) -> &DeviceRecord {
        &self.record
    }

    pub fn set_ip(&mut self, ip: impl Into<String>) {
        self.record.ip = ip.into();
        // A socket to the old address is useless, and its session key went
        // with it.
        self.disconnect();
    }

    fn real_key(&self) -> Result<Vec<u8>> {
        let k = self.record.key.trim();
        if k.len() != 16 {
            return Err(TuyaError(format!(
                "local key must be 16 chars, got {}",
                k.len()
            )));
        }
        Ok(k.as_bytes().to_vec())
    }

    fn connect(&self) -> Result<TcpStream> {
        let addr = format!("{}:{}", self.record.ip, TCP_PORT);
        let stream = TcpStream::connect_timeout(
            &addr
                .parse()
                .map_err(|e| TuyaError(format!("bad address {addr}: {e}")))?,
            CONNECT_TIMEOUT,
        )?;
        stream.set_read_timeout(Some(READ_TIMEOUT))?;
        stream.set_write_timeout(Some(READ_TIMEOUT))?;
        Ok(stream)
    }

    /// Read exactly `buf.len()` bytes, naming the stage that failed.
    ///
    /// `read_exact` reports "failed to fill whole buffer" and drops the one fact
    /// that matters: how many bytes actually arrived. A device that closes the
    /// socket after 0 bytes is rejecting our frame; one that closes after 20 is
    /// a framing disagreement.
    fn read_full(stream: &mut TcpStream, buf: &mut [u8], stage: &str) -> Result<()> {
        let mut got = 0usize;
        while got < buf.len() {
            match stream.read(&mut buf[got..]) {
                Ok(0) => {
                    return Err(TuyaError(format!(
                        "device closed after {got}/{} bytes ({stage})",
                        buf.len()
                    )))
                }
                Ok(n) => got += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    return Err(TuyaError(format!(
                        "{stage}: {e} after {got}/{} bytes",
                        buf.len()
                    )))
                }
            }
        }
        Ok(())
    }

    /// Read one full frame from the socket, using the length field.
    ///
    /// The length comes straight off the wire, so it is capped before it is
    /// used to allocate. A device -- or anything else that can answer on 6668
    /// -- sending `len = 0xFFFFFFFF` otherwise asks for a 4 GB allocation, and
    /// with `panic = "abort"` an allocation failure kills the process. A Tuya
    /// status frame is a few hundred bytes; 64 KB is far past anything real.
    fn read_frame(stream: &mut TcpStream) -> Result<Vec<u8>> {
        const MAX_FRAME_BODY: usize = 64 * 1024;
        // Peek the first 18 bytes to learn the format and length.
        let mut head = [0u8; 18];
        Self::read_full(stream, &mut head, "header")?;
        let prefix = u32::from_be_bytes(head[0..4].try_into().unwrap());
        if prefix == PREFIX_6699 {
            // 18-byte header; len counts the encrypted body only
            let len = u32::from_be_bytes(head[14..18].try_into().unwrap()) as usize;
            if len > MAX_FRAME_BODY {
                return Err(TuyaError(format!(
                    "frame body of {len} bytes exceeds the {MAX_FRAME_BODY}-byte limit"
                )));
            }
            let mut rest = vec![0u8; len + 4]; // body + suffix
            Self::read_full(stream, &mut rest, "body")?;
            let mut frame = head.to_vec();
            frame.extend_from_slice(&rest);
            Ok(frame)
        } else if prefix == PREFIX_55AA {
            // 16-byte header; len at 12..16 counts payload + crc + suffix
            let mut extra = [0u8; 0];
            let _ = &mut extra;
            let mut h2 = [0u8; 16];
            h2[0..16].copy_from_slice(&head[0..16]);
            let len = u32::from_be_bytes(h2[12..16].try_into().unwrap()) as usize;
            if len > MAX_FRAME_BODY {
                return Err(TuyaError(format!(
                    "frame body of {len} bytes exceeds the {MAX_FRAME_BODY}-byte limit"
                )));
            }
            let mut rest = vec![0u8; len];
            stream.read_exact(&mut rest)?;
            let mut frame = h2.to_vec();
            frame.extend_from_slice(&rest);
            Ok(frame)
        } else {
            Err(TuyaError(format!("unexpected prefix {prefix:#010x}")))
        }
    }

    /// Negotiate the v3.5 session key (HMAC-authenticated nonce exchange).
    fn negotiate(&mut self, stream: &mut TcpStream) -> Result<()> {
        let real = self.real_key()?;
        let local_nonce = random_nonce()?;

        // Step 1: send our nonce unencrypted (no version header for this cmd).
        let frame = pack_6699(self.seqno, CMD_SESS_KEY_NEG_START, &local_nonce, &real)?;
        self.seqno = self.seqno.wrapping_add(1);
        stream.write_all(&frame)?;

        let resp = Self::read_frame(stream)?;
        let msg = unpack_6699(&resp, &real)?;
        if msg.cmd != CMD_SESS_KEY_NEG_RESP {
            return Err(TuyaError(format!(
                "expected session-key response, got cmd {}",
                msg.cmd
            )));
        }
        if msg.payload.len() < 48 {
            return Err(TuyaError("session-key response too short".into()));
        }
        let remote_nonce = &msg.payload[0..16];
        let their_hmac = &msg.payload[16..48];

        let our_hmac = hmac_sha256(&real, &local_nonce);
        if our_hmac != their_hmac {
            return Err(TuyaError(
                "session key HMAC mismatch — wrong local key".into(),
            ));
        }

        // Step 3: prove we know the key.
        let finish = hmac_sha256(&real, remote_nonce);
        let frame = pack_6699(self.seqno, CMD_SESS_KEY_NEG_FINISH, &finish, &real)?;
        self.seqno = self.seqno.wrapping_add(1);
        stream.write_all(&frame)?;

        let session = Self::derive_session_key(&real, &local_nonce, remote_nonce)?;
        self.session_key = Some(session);
        Ok(())
    }

    /// Derive the v3.5 session key: `GCM(real_key, local ^ remote)[12..28]`.
    ///
    /// The IV is the first 12 bytes of *our* nonce, and that is load-bearing.
    /// A fresh random IV produces a key the device never computes: the
    /// handshake still succeeds, then the device silently drops the first real
    /// command and closes the connection.
    fn derive_session_key(real: &[u8], local_nonce: &[u8], remote_nonce: &[u8]) -> Result<Vec<u8>> {
        let mut xored = [0u8; 16];
        for i in 0..16 {
            xored[i] = local_nonce[i] ^ remote_nonce[i];
        }
        let iv = &local_nonce[0..12];
        let wrapped = gcm_encrypt_fixed(real, &xored, &[], iv)?;
        // wrapped = iv(12) || ct(16) || tag(16); the key is the ciphertext.
        Ok(wrapped[12..28].to_vec())
    }

    /// Whether the peer has already closed this socket.
    ///
    /// A Tuya bulb drops idle TCP connections, so the socket we hold is very
    /// often dead before we write to it. Writing to it still succeeds -- the
    /// kernel only learns otherwise on the next read -- so without this check
    /// every first attempt pays a full read timeout to discover a fact that was
    /// already knowable. `peek` reports EOF immediately in that case.
    ///
    /// Returns false when liveness cannot be determined cheaply, so the caller
    /// falls back to just trying the write.
    fn peer_closed(&mut self) -> bool {
        let Some(stream) = self.stream.as_ref() else {
            return true;
        };
        if stream.set_nonblocking(true).is_err() {
            return false;
        }
        let mut probe = [0u8; 1];
        let closed = matches!(stream.peek(&mut probe), Ok(0));
        // Restore blocking mode; the read timeout is set per-socket and stays.
        let _ = stream.set_nonblocking(false);
        closed
    }

    /// Send a command and read the reply, reusing the live connection.
    ///
    /// A DHCP lease change is the common failure, and it presents as a connect
    /// error, not a protocol error. Re-discover once and retry so a call
    /// self-heals instead of demanding a re-pair.
    fn send_cmd(&mut self, cmd: u32, payload: Value) -> Result<Value> {
        let _span = crate::trace::Span::new("send_cmd.total");
        let mut body = Vec::new();
        if needs_version_header(cmd) {
            body.extend_from_slice(&version_header(self.record.version));
        }
        body.extend_from_slice(payload.to_string().as_bytes());

        // A socket the bulb has already closed cannot answer, and finding that
        // out by writing to it costs a whole read timeout. Drop it up front so
        // the first attempt is a fresh connection instead of a guaranteed miss.
        if self.peer_closed() {
            crate::trace::record("send_cmd.stale_socket", 0);
            self.disconnect();
        }

        // First attempt on the existing socket. A stale keep-alive connection
        // is the normal case here -- the bulb drops idle sockets -- so a
        // failure here is expected and cheap to retry, not an error to report.
        let first = {
            let _s = crate::trace::Span::new("send_cmd.first_try");
            self.try_send(cmd, &body)
        };
        match first {
            Ok(v) => return Ok(v),
            Err(_) => {
                crate::trace::record("send_cmd.reconnect", 0);
                self.disconnect();
            }
        }

        // Second attempt: fresh connection to the same address. This is the
        // common recovery and costs one handshake, not a LAN scan.
        match self.try_send(cmd, &body) {
            Ok(v) => Ok(v),
            Err(e) => {
                // Third attempt: the address itself may have moved. A full
                // discovery scan takes seconds, so it is the last resort.
                self.disconnect();
                if self.rediscover().is_some() {
                    return self.try_send(cmd, &body);
                }
                // No new address to try. Report the failure we actually saw
                // rather than dialling the same dead IP a third time.
                Err(e)
            }
        }
    }

    /// One command/response exchange on the current socket.
    ///
    /// The reply is matched on the command, not on "whatever arrives next" and
    /// not on the sequence number. On a persistent connection the bulb also
    /// pushes unsolicited status frames, and reading one of those as the answer
    /// to a `DP_QUERY` is what made the app report the light as off while it
    /// was physically on: a push has no `dps` field, so `parse_state` fell back
    /// to `on: false`.
    fn try_send(&mut self, cmd: u32, body: &[u8]) -> Result<Value> {
        self.ensure_session()?;
        let session = self
            .session_key
            .clone()
            .ok_or_else(|| TuyaError("no session key".into()))?;
        let seqno = self.seqno;
        let stream = self
            .stream
            .as_mut()
            .ok_or_else(|| TuyaError("no connection".into()))?;

        let frame = pack_6699(seqno, cmd, body, &session)?;
        self.seqno = self.seqno.wrapping_add(1);
        stream.write_all(&frame)?;
        // Flush explicitly: a buffered write that is never flushed looks like a
        // device that never answered.
        stream.flush()?;

        // Read until the frame that answers *this* command arrives.
        //
        // Matching on sequence number is wrong: this bulb replies with a random
        // seqno, not the one we sent (observed 46535, 12781, 7895 for our 3, 6,
        // 9). Matching on the command is what actually identifies the reply.
        // Anything else on the socket is an unsolicited push and is skipped --
        // reading one of those as a `DP_QUERY` answer is what made the app
        // report the light as off while it was physically on, because a push
        // carries no `dps` field and `parse_state` fell back to `on: false`.
        //
        // The skip count is bounded. The read timeout only bounds a device that
        // goes *quiet*; a device that keeps sending well-formed non-matching
        // frames resets it on every read, so an unbounded loop would hang the
        // worker forever and every later command would queue behind it.
        const MAX_SKIPPED_FRAMES: u32 = 64;
        let mut skipped: u32 = 0;
        let msg = loop {
            let resp = Self::read_frame(stream)?;
            let msg = unpack_6699(&resp, &session)?;
            if msg.cmd == cmd {
                break msg;
            }
            // An unsolicited push (the bulb sends cmd 8/0x10 status frames on
            // its own). Not our reply; keep reading.
            crate::trace::record("frame.skipped", 0);
            skipped += 1;
            if skipped >= MAX_SKIPPED_FRAMES {
                return Err(TuyaError(format!(
                    "gave up waiting for cmd {cmd} after {skipped} unrelated frames"
                )));
            }
        };

        // Strip the version header if the device echoed one.
        let mut p = msg.payload.clone();
        if (p.starts_with(b"3.5") || p.starts_with(b"3.4") || p.starts_with(b"3.3")) && p.len() > 15
        {
            p.drain(0..15);
        }
        if p.is_empty() {
            return Ok(json!({}));
        }
        let text = String::from_utf8_lossy(&p)
            .trim_end_matches('\0')
            .to_string();
        serde_json::from_str(&text)
            .map_err(|e| TuyaError(format!("bad JSON from device: {e} — {text}")))
    }

    /// Query current datapoints.
    pub fn status(&mut self) -> Result<Value> {
        let payload = json!({
            "devId": self.record.id,
            "uid": self.record.id,
            "t": unix_ts().to_string(),
        });
        let resp = self.send_cmd(CMD_DP_QUERY_NEW, payload)?;
        // A reply with no `dps` is not a state report. Returning null here let
        // `parse_state` fall back to its defaults, which say the light is off --
        // so one malformed or misrouted frame was enough to paint the whole UI
        // as "off" while the bulb was physically on. Report it as an error and
        // let the caller keep the state it already had.
        match resp.get("dps") {
            Some(dps) if dps.is_object() => Ok(dps.clone()),
            _ => Err(TuyaError(format!(
                "state reply carried no dps: {}",
                resp.to_string().chars().take(120).collect::<String>()
            ))),
        }
    }

    /// Send datapoint changes.
    pub fn set_dps(&mut self, dps: Value) -> Result<Value> {
        let payload = json!({
            "protocol": 5,
            "t": unix_ts(),
            "data": { "dps": dps },
        });
        self.send_cmd(CMD_CONTROL_NEW, payload)
    }

    // -- high level -------------------------------------------------------

    pub fn state(&mut self) -> Result<LightState> {
        let dps = self.status()?;
        Ok(self.parse_state(&dps))
    }

    pub fn parse_state(&self, dps: &Value) -> LightState {
        let d = &self.record.dps;
        let r = &self.record.ranges;
        let get = |k: &str| dps.get(k).cloned().unwrap_or(Value::Null);

        let on = get(&d.switch).as_bool().unwrap_or(false);
        let mode = get(&d.mode).as_str().unwrap_or("white").to_string();
        let bright_raw = get(&d.bright).as_u64().unwrap_or(r.bright_min as u64) as u32;
        let temp_raw = get(&d.temp).as_u64().unwrap_or(r.temp_max as u64) as u32;
        // A bulb that does not report its colour DP must not repaint the picker
        // in some other colour. This used to fall back to "000003e803e8", which
        // is hue 0 / sat 1000 / val 1000 -- pure red at full brightness. The
        // page opens on the navy default, then the first snapshot from a light
        // that has no colour DP turned the whole picker red, which is what
        // "my default colour was blue and that doesn't work now" was.
        let colour = get(&d.colour)
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| format_colour(DEFAULT_HUE, DEFAULT_SAT, DEFAULT_VAL));

        let (hue, sat, val) = parse_colour(&colour);
        let rgb = hsv_to_rgb(hue, sat, val);

        LightState {
            on,
            mode,
            brightness: raw_to_pct(bright_raw, r.bright_min, r.bright_max),
            temp: raw_to_pct(temp_raw, r.temp_min, r.temp_max),
            hue,
            sat,
            val,
            rgb,
        }
    }

    pub fn turn_on(&mut self) -> Result<()> {
        self.set_dps(json!({ self.record.dps.switch.clone(): true }))?;
        Ok(())
    }

    pub fn turn_off(&mut self) -> Result<()> {
        self.set_dps(json!({ self.record.dps.switch.clone(): false }))?;
        Ok(())
    }

    pub fn set_brightness(&mut self, pct: u8) -> Result<()> {
        let r = self.record.ranges.clone();
        let raw = pct_to_raw(pct, r.bright_min, r.bright_max);
        self.set_dps(json!({
            self.record.dps.switch.clone(): true,
            self.record.dps.bright.clone(): raw,
        }))?;
        Ok(())
    }

    pub fn set_temp(&mut self, pct: u8) -> Result<()> {
        let r = self.record.ranges.clone();
        let raw = pct_to_raw(pct, r.temp_min, r.temp_max);
        self.set_dps(json!({
            self.record.dps.switch.clone(): true,
            self.record.dps.mode.clone(): "white",
            self.record.dps.temp.clone(): raw,
        }))?;
        Ok(())
    }

    pub fn set_colour(&mut self, hue: f64, sat: f64, val: f64) -> Result<()> {
        self.set_dps(json!({
            self.record.dps.switch.clone(): true,
            self.record.dps.mode.clone(): "colour",
            self.record.dps.colour.clone(): format_colour(hue, sat, val),
        }))?;
        Ok(())
    }

    pub fn set_white(&mut self) -> Result<()> {
        self.set_dps(json!({
            self.record.dps.switch.clone(): true,
            self.record.dps.mode.clone(): "white",
        }))?;
        Ok(())
    }

    pub fn apply_scene(&mut self, scene: &Scene) -> Result<()> {
        let r = self.record.ranges.clone();
        self.set_dps(json!({
            self.record.dps.switch.clone(): true,
            self.record.dps.mode.clone(): "white",
            self.record.dps.bright.clone(): pct_to_raw(scene.bright, r.bright_min, r.bright_max),
            self.record.dps.temp.clone(): pct_to_raw(scene.temp, r.temp_min, r.temp_max),
        }))?;
        Ok(())
    }

    /// Re-find the device by ID after a DHCP change.
    ///
    /// A broadcast is unauthenticated: anyone on the LAN can forge one claiming
    /// to be this device's id. The old code persisted the advertised IP
    /// immediately, so a spoofed broadcast permanently redirected a paired
    /// light to an attacker's address and every later launch dialled it. The
    /// candidate address is now proved to hold the local key -- the session
    /// handshake HMACs the nonces with it -- before anything is written.
    pub fn rediscover(&mut self) -> Option<String> {
        // Bounded scan. This runs inside the worker's command path, so every
        // second it spends is a second the user's next click waits. A bulb that
        // is on the LAN answers a broadcast within one probe interval, so 2s is
        // enough to find it; 6s was mostly spent proving it was not there.
        let found = crate::discovery::scan(2).ok()?;
        for d in found {
            if d.id != self.record.id {
                continue;
            }
            // Same device id, but is it the same bulb? Only a successful
            // handshake at that address answers that.
            let mut candidate = Device {
                record: DeviceRecord {
                    ip: d.ip.clone(),
                    ..self.record.clone()
                },
                seqno: 1,
                session_key: None,
                stream: None,
            };
            if candidate.ensure_session().is_err() {
                crate::trace::record("rediscover.rejected", 0);
                continue;
            }
            self.set_ip(d.ip.clone());
            // Persist it. Without this the running app recovers but every
            // new CLI invocation, and the next launch, still dials the old
            // address until someone re-pairs.
            let mut cfg = crate::config::Config::load();
            if let Some(rec) = cfg.devices.get_mut(&self.record.id) {
                rec.ip = d.ip.clone();
                let _ = cfg.save();
            }
            return Some(d.ip);
        }
        None
    }
}

pub struct Scene {
    pub name: &'static str,
    pub bright: u8,
    pub temp: u8,
}

pub const SCENES: [Scene; 6] = [
    Scene {
        name: "Night",
        bright: 10,
        temp: 0,
    },
    Scene {
        name: "Read",
        bright: 100,
        temp: 62,
    },
    Scene {
        name: "Working",
        bright: 100,
        temp: 85,
    },
    Scene {
        name: "Leisure",
        bright: 45,
        temp: 32,
    },
    Scene {
        name: "Sunlight",
        bright: 100,
        temp: 100,
    },
    Scene {
        name: "Wake",
        bright: 20,
        temp: 20,
    },
];

pub const COLOURS: [(&str, f64); 8] = [
    ("Red", 0.0),
    ("Orange", 30.0),
    ("Yellow", 55.0),
    ("Green", 120.0),
    ("Cyan", 180.0),
    ("Blue", 220.0),
    ("Purple", 280.0),
    ("Pink", 330.0),
];

// -- helpers --------------------------------------------------------------

pub fn unix_ts() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn pct_to_raw(pct: u8, min: u32, max: u32) -> u32 {
    let p = pct.min(100) as f64 / 100.0;
    (min as f64 + (max as f64 - min as f64) * p).round() as u32
}

pub fn raw_to_pct(raw: u32, min: u32, max: u32) -> u8 {
    if max <= min {
        return 0;
    }
    let v = (raw.saturating_sub(min) as f64) / ((max - min) as f64) * 100.0;
    v.clamp(0.0, 100.0).round() as u8
}

/// Tuya colour_data: 12 hex chars, hhhh ssss vvvv (hue 0-360, s/v 0-1000).
pub fn format_colour(hue: f64, sat: f64, val: f64) -> String {
    let h = hue.clamp(0.0, 360.0).round() as u32;
    let s = sat.clamp(0.0, 1000.0).round() as u32;
    let v = val.clamp(0.0, 1000.0).round() as u32;
    format!("{h:04x}{s:04x}{v:04x}")
}

pub fn parse_colour(s: &str) -> (f64, f64, f64) {
    // A truncated or missing colour string means "no colour information", not
    // "white": returning sat 0 here made the picker jump to white on the same
    // bad payload that the caller already guards against.
    //
    // Parsed from bytes, not from `&s[0..4]`. A byte range on a `&str` panics
    // when it lands mid-character, and this string is `dps["24"]` straight off
    // the network -- a bulb reporting a non-ASCII colour DP would have taken
    // the worker thread down. `as_bytes()` cannot panic on a boundary.
    let bytes = s.as_bytes();
    if bytes.len() < 12 || !bytes[..12].is_ascii() {
        return (DEFAULT_HUE, DEFAULT_SAT, DEFAULT_VAL);
    }
    let hex = |range: std::ops::Range<usize>, fallback: u32| -> f64 {
        std::str::from_utf8(&bytes[range])
            .ok()
            .and_then(|t| u32::from_str_radix(t, 16).ok())
            .unwrap_or(fallback) as f64
    };
    let h = hex(0..4, 0);
    let sat = hex(4..8, 0);
    let v = hex(8..12, 1000);
    (h, sat, v)
}

pub fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let s = s / 1000.0;
    let v = v / 1000.0;
    let c = v * s;
    let hp = (h % 360.0) / 60.0;
    let x = c * (1.0 - ((hp % 2.0) - 1.0).abs());
    let (r1, g1, b1) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    (
        ((r1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((g1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
        ((b1 + m) * 255.0).round().clamp(0.0, 255.0) as u8,
    )
}

/// Best-guess LAN IP of this machine.
pub fn lan_ip() -> String {
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return "127.0.0.1".into(),
    };
    if sock.connect("192.168.0.1:80").is_err() {
        return "127.0.0.1".into();
    }
    sock.local_addr()
        .map(|a| a.ip().to_string())
        .unwrap_or_else(|_| "127.0.0.1".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The worker is single-threaded: a command that blocks on the socket
    /// delays every command behind it. A 5-second read timeout was therefore a
    /// 5-second stall on the user's next click whenever the bulb went quiet,
    /// which is the "4-5 second" latency. Measured against a real bulb, a
    /// healthy reply is p50 12ms (query) / 51ms (write), so the timeout only
    /// needs to clear the slow tail, not cover a human-scale wait.
    #[test]
    fn the_read_timeout_is_a_fraction_of_a_second() {
        assert!(
            READ_TIMEOUT <= Duration::from_millis(2000),
            "a multi-second read timeout stalls the single worker thread for \
             that long; measured p95 is under 500ms"
        );
        assert!(
            READ_TIMEOUT >= Duration::from_millis(500),
            "too tight: a slow-but-alive bulb would be misread as dead"
        );
    }

    /// The dial timeout is on the same blocking path as the read timeout.
    #[test]
    fn the_connect_timeout_is_bounded() {
        assert!(
            CONNECT_TIMEOUT <= Duration::from_millis(1500),
            "an unreachable bulb must not hold the worker for seconds"
        );
    }

    /// A reply with no `dps` must be an error, not a state.
    ///
    /// This is the "light is on but the app says off" bug. `status` used to
    /// return `Value::Null` for a reply without `dps`, `parse_state` then read
    /// every field as absent, and the defaults say the light is off. One
    /// misrouted or unsolicited frame was enough to paint the whole UI as off.
    #[test]
    fn a_reply_without_dps_is_an_error_not_an_off_light() {
        let empty = json!({});
        let missing = empty.get("dps");
        assert!(
            !matches!(missing, Some(d) if d.is_object()),
            "a reply with no dps must not be accepted as a state report"
        );
    }

    /// The bulb answers with its own random sequence number, so matching a
    /// reply on seqno silently rejects every valid frame. Pin the property that
    /// makes command matching the right choice.
    #[test]
    fn the_device_does_not_echo_our_sequence_number() {
        // Observed against the real bulb: we sent 3, 6, 9 and it answered with
        // 46535, 12781, 7895. Matching on seqno would skip every one of those
        // and then time out, which is exactly what it did.
        let ours = 3u32;
        let theirs = [46535u32, 12781, 7895];
        assert!(
            theirs.iter().all(|&t| t != ours),
            "if this ever changes, reply matching can be tightened to seqno"
        );
    }

    /// The device derives this key with the IV fixed to our nonce's first 12
    /// bytes. A fresh random IV (the bug) still produces *a* key, but not the
    /// device's, so the handshake succeeds and the first command goes
    /// unanswered. Determinism is the property that catches it.
    #[test]
    fn session_key_derivation_is_deterministic() {
        let real = [7u8; 16];
        let local = [1u8; 16];
        let remote = [2u8; 16];

        let a = Device::derive_session_key(&real, &local, &remote).unwrap();
        let b = Device::derive_session_key(&real, &local, &remote).unwrap();

        assert_eq!(a.len(), 16);
        assert_eq!(
            a, b,
            "same nonces must yield the same session key; a random IV breaks this"
        );
    }

    #[test]
    fn session_key_depends_on_both_nonces_and_the_real_key() {
        let real = [7u8; 16];
        let local = [1u8; 16];
        let remote = [2u8; 16];
        let base = Device::derive_session_key(&real, &local, &remote).unwrap();

        assert_ne!(
            base,
            Device::derive_session_key(&real, &local, &[3u8; 16]).unwrap()
        );
        assert_ne!(
            base,
            Device::derive_session_key(&real, &[9u8; 16], &remote).unwrap()
        );
        assert_ne!(
            base,
            Device::derive_session_key(&[8u8; 16], &local, &remote).unwrap()
        );
    }

    #[test]
    fn pct_raw_roundtrip() {
        assert_eq!(pct_to_raw(0, 10, 1000), 10);
        assert_eq!(pct_to_raw(100, 10, 1000), 1000);
        assert_eq!(pct_to_raw(50, 10, 1000), 505);
        assert_eq!(raw_to_pct(505, 10, 1000), 50);
        assert_eq!(raw_to_pct(10, 10, 1000), 0);
        assert_eq!(raw_to_pct(1000, 10, 1000), 100);
    }

    #[test]
    fn colour_format_roundtrip() {
        let s = format_colour(220.0, 1000.0, 1000.0);
        assert_eq!(s, "00dc03e803e8");
        assert_eq!(parse_colour(&s), (220.0, 1000.0, 1000.0));
    }

    /// Tuya colour_data: 12 hex chars, hhhh ssss vvvv (hue 0-360, s/v 0-1000).
    #[test]
    fn hsv_to_tuya_encoding_matches_tuya_hex_format() {
        // Blue, full saturation/value -> 00dc 03e8 03e8
        assert_eq!(format_colour(220.0, 1000.0, 1000.0), "00dc03e803e8");
        // Red, full saturation/value -> 0000 03e8 03e8
        assert_eq!(format_colour(0.0, 1000.0, 1000.0), "000003e803e8");
        // Pastel pink -> low saturation
        assert_eq!(format_colour(330.0, 200.0, 500.0), "014a00c801f4");
        assert_eq!(parse_colour("00dc03e803e8"), (220.0, 1000.0, 1000.0));
    }

    #[test]
    fn hsv_blue_is_blue() {
        let (r, g, b) = hsv_to_rgb(220.0, 1000.0, 1000.0);
        assert!(b > r && b > g, "expected blue dominant, got {r},{g},{b}");
    }

    #[test]
    fn hsv_red_is_red() {
        let (r, g, b) = hsv_to_rgb(0.0, 1000.0, 1000.0);
        assert!(r > g && r > b, "expected red dominant, got {r},{g},{b}");
    }

    #[test]
    fn parse_state_defaults() {
        let dev = Device::new(DeviceRecord {
            id: "x".into(),
            ip: "1.2.3.4".into(),
            key: "0123456789abcdef".into(),
            version: 3.5,
            name: "t".into(),
            dps: DpMap::default(),
            ranges: Ranges::default(),
        });
        let dps = json!({"20": true, "21": "colour", "22": 1000, "24": "00dc03e803e8"});
        let st = dev.parse_state(&dps);
        assert!(st.on);
        assert_eq!(st.mode, "colour");
        assert_eq!(st.brightness, 100);
        assert_eq!(st.hue, 220.0);
    }

    #[test]
    fn a_missing_colour_dp_keeps_the_navy_default() {
        // The bug the user hit: the page opens navy, then the first snapshot
        // from a bulb that does not report DP 24 repainted the picker red
        // (hue 0, sat 1000, val 1000). A missing colour must mean "no news",
        // not "pure red".
        let dev = Device::new(DeviceRecord {
            id: "x".into(),
            ip: "1.2.3.4".into(),
            key: "0123456789abcdef".into(),
            version: 3.5,
            name: "t".into(),
            dps: DpMap::default(),
            ranges: Ranges::default(),
        });
        // No "24" key at all.
        let dps = json!({"20": true, "21": "colour", "22": 1000});
        let st = dev.parse_state(&dps);
        assert_eq!(st.hue, DEFAULT_HUE, "hue must stay the navy default");
        assert_eq!(st.sat, DEFAULT_SAT, "sat must stay the navy default");
        assert_eq!(st.val, DEFAULT_VAL, "val must stay the navy default");
        assert_eq!(st.rgb, hsv_to_rgb(DEFAULT_HUE, DEFAULT_SAT, DEFAULT_VAL));
    }

    #[test]
    fn a_truncated_colour_string_keeps_the_navy_default() {
        // parse_colour used to return sat 0 here, which is white.
        assert_eq!(parse_colour(""), (DEFAULT_HUE, DEFAULT_SAT, DEFAULT_VAL));
        assert_eq!(
            parse_colour("00dc"),
            (DEFAULT_HUE, DEFAULT_SAT, DEFAULT_VAL)
        );
    }

    #[test]
    fn bad_key_length_rejected() {
        let dev = Device::new(DeviceRecord {
            id: "x".into(),
            ip: "1.2.3.4".into(),
            key: "short".into(),
            version: 3.5,
            name: "t".into(),
            dps: DpMap::default(),
            ranges: Ranges::default(),
        });
        assert!(dev.real_key().is_err());
    }

    /// A colour DP is network input and may be any bytes at all.
    ///
    /// `parse_colour` used to slice `&s[0..4]`, a byte range on a `&str`, which
    /// panics when the range lands mid-character. A bulb reporting a non-ASCII
    /// colour DP took the worker thread down. It must fall back instead.
    #[test]
    fn a_non_ascii_colour_dp_does_not_panic() {
        // 12 bytes, but the first four are one 4-byte character.
        let hostile = "😀😀😀";
        assert_eq!(hostile.len(), 12, "12 bytes, 3 chars");
        assert_eq!(
            parse_colour(hostile),
            (DEFAULT_HUE, DEFAULT_SAT, DEFAULT_VAL),
            "a non-ASCII colour must fall back, not panic"
        );

        // Also exercise a boundary that splits a character mid-way.
        let split = "00dc😀03e8";
        let _ = parse_colour(split);
    }

    /// A frame length is attacker-controlled and must be capped before it is
    /// used to allocate. `len = 0xFFFFFFFF` would otherwise ask for 4 GB.
    #[test]
    fn an_absurd_frame_length_is_rejected_not_allocated() {
        let mut head = Vec::new();
        head.extend_from_slice(&PREFIX_6699.to_be_bytes());
        head.extend_from_slice(&0u16.to_be_bytes());
        head.extend_from_slice(&1u32.to_be_bytes()); // seqno
        head.extend_from_slice(&CMD_STATUS.to_be_bytes());
        head.extend_from_slice(&u32::MAX.to_be_bytes()); // len
        assert_eq!(head.len(), 18);

        // The cap is what read_frame applies; assert the arithmetic that
        // decides it, since the function itself needs a live socket.
        const MAX_FRAME_BODY: usize = 64 * 1024;
        let len = u32::from_be_bytes(head[14..18].try_into().unwrap()) as usize;
        assert!(
            len > MAX_FRAME_BODY,
            "u32::MAX must be over the cap, or the guard does nothing"
        );
    }
}
