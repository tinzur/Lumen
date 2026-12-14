//! Self-hosted HTTP + Server-Sent Events (SSE) server for controlling Lumen
//! from any web browser on the local network (macOS or headless Linux).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{channel, sync_channel, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::config::Config;
use crate::ipc::{self, Cmd, Event};
use crate::protocol;
use crate::ui::{self, UiState};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const DEFAULT_BIND: &str = "0.0.0.0";
const DEFAULT_PORT: u16 = 8795;
const SESSION_COOKIE_NAME: &str = "lumen_session";
const SESSION_TTL_SECS: u64 = 30 * 24 * 3600;
const MAX_LOGIN_FAILURES: u32 = 8;
const LOCKOUT_SECS: u64 = 30;

const INDEX_HTML: &str = include_str!("web.html");
const LOGIN_HTML: &str = include_str!("login.html");

type SseClients = Arc<Mutex<Vec<SyncSender<String>>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeConfig {
    pub bind: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
}

const DEFAULT_USERNAME: &str = "admin";

/// Optional username/password gate + HMAC session signer for `lumen serve`.
struct WebAuth {
    username: String,
    password: Option<String>,
    secret: Vec<u8>,
    failures: Mutex<(u32, Option<Instant>)>,
}

impl WebAuth {
    fn new(username: Option<String>, password: Option<String>) -> Self {
        let mut secret = Vec::with_capacity(32);
        for _ in 0..2 {
            match protocol::random_nonce() {
                Ok(n) => secret.extend_from_slice(&n),
                Err(_) => {
                    let nanos = SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos();
                    secret.extend_from_slice(&nanos.to_le_bytes());
                }
            }
        }
        let clean_user = username
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .unwrap_or_else(|| DEFAULT_USERNAME.to_string());
        Self {
            username: clean_user,
            password: password.filter(|p| !p.is_empty()),
            secret,
            failures: Mutex::new((0, None)),
        }
    }

    fn is_enabled(&self) -> bool {
        self.password.is_some()
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
    }

    fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        a.iter()
            .zip(b.iter())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
    }

    fn verify_credentials(&self, candidate_user: &str, candidate_password: &str) -> bool {
        let Some(expected_pw) = &self.password else {
            return true;
        };
        let u_a = protocol::hmac_sha256(&self.secret, candidate_user.trim().as_bytes());
        let u_b = protocol::hmac_sha256(&self.secret, self.username.as_bytes());
        let p_a = protocol::hmac_sha256(&self.secret, candidate_password.as_bytes());
        let p_b = protocol::hmac_sha256(&self.secret, expected_pw.as_bytes());
        // Evaluate both checks before combining so timing does not leak which field failed.
        let user_ok = Self::constant_time_eq_bytes(&u_a, &u_b);
        let pass_ok = Self::constant_time_eq_bytes(&p_a, &p_b);
        user_ok & pass_ok
    }

    fn issue_token(&self) -> String {
        self.issue_token_at(Self::now_secs() + SESSION_TTL_SECS)
    }

    fn issue_token_at(&self, exp: u64) -> String {
        let nonce = protocol::random_nonce().unwrap_or([7u8; 16]);
        let nonce_hex: String = nonce.iter().map(|b| format!("{b:02x}")).collect();
        let payload = format!("{exp}.{nonce_hex}");
        let sig = protocol::hmac_sha256(&self.secret, payload.as_bytes());
        let sig_hex: String = sig.iter().map(|b| format!("{b:02x}")).collect();
        format!("{payload}.{sig_hex}")
    }

    fn verify_token(&self, token: &str) -> bool {
        let mut parts = token.split('.');
        let (Some(exp_str), Some(nonce_hex), Some(sig_hex), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Ok(exp) = exp_str.parse::<u64>() else {
            return false;
        };
        if Self::now_secs() > exp || nonce_hex.len() != 32 || sig_hex.len() != 64 {
            return false;
        }
        let payload = format!("{exp_str}.{nonce_hex}");
        let expected_sig = protocol::hmac_sha256(&self.secret, payload.as_bytes());
        let expected_hex: String = expected_sig.iter().map(|b| format!("{b:02x}")).collect();
        Self::constant_time_eq_bytes(sig_hex.as_bytes(), expected_hex.as_bytes())
    }

    fn is_authorized(&self, head: &HttpHead) -> bool {
        if !self.is_enabled() {
            return true;
        }
        let Some(cookie_hdr) = &head.cookie else {
            return false;
        };
        let Some(token) = extract_cookie(cookie_hdr, SESSION_COOKIE_NAME) else {
            return false;
        };
        self.verify_token(&token)
    }

    fn check_rate_limit(&self) -> Result<(), u64> {
        let mut guard = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = guard.1 {
            let now = Instant::now();
            if now < until {
                return Err(until.duration_since(now).as_secs().max(1));
            }
            guard.0 = 0;
            guard.1 = None;
        }
        Ok(())
    }

    fn record_failure(&self) {
        let mut guard = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        guard.0 = guard.0.saturating_add(1);
        if guard.0 >= MAX_LOGIN_FAILURES {
            guard.1 = Some(Instant::now() + Duration::from_secs(LOCKOUT_SECS));
        }
    }

    fn reset_failures(&self) {
        let mut guard = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        guard.0 = 0;
        guard.1 = None;
    }
}

fn extract_cookie(header: &str, name: &str) -> Option<String> {
    for part in header.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim() == name {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// Parse CLI args and environment defaults for `lumen serve`.
pub fn parse_serve_args(args: &[String]) -> Result<ServeConfig, String> {
    let mut bind = std::env::var("LUMEN_BIND")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_BIND.to_string());
    let mut port: u16 = std::env::var("LUMEN_PORT")
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(DEFAULT_PORT);
    let mut username: Option<String> = std::env::var("LUMEN_USERNAME")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let mut password: Option<String> = std::env::var("LUMEN_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty());

    // `args` starts after the binary name; skip `serve` or `app` if present.
    let mut i = usize::from(matches!(
        args.first().map(|s| s.as_str()),
        Some("serve" | "app")
    ));

    while i < args.len() {
        match args[i].as_str() {
            "--port" | "-p" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing value after --port".to_string())?;
                port = raw
                    .parse::<u16>()
                    .map_err(|_| format!("invalid port: {raw}"))?;
                i += 2;
            }
            "--bind" | "-b" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing value after --bind".to_string())?;
                if raw.trim().is_empty() {
                    return Err("bind address cannot be empty".to_string());
                }
                bind = raw.trim().to_string();
                i += 2;
            }
            "--username" | "-u" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing value after --username".to_string())?;
                username = if raw.trim().is_empty() {
                    None
                } else {
                    Some(raw.trim().to_string())
                };
                i += 2;
            }
            "--password" => {
                let raw = args
                    .get(i + 1)
                    .ok_or_else(|| "missing value after --password".to_string())?;
                password = if raw.is_empty() {
                    None
                } else {
                    Some(raw.clone())
                };
                i += 2;
            }
            other if !other.starts_with('-') => {
                port = other
                    .parse::<u16>()
                    .map_err(|_| format!("unknown serve argument: {other}"))?;
                i += 1;
            }
            other => return Err(format!("unknown serve option: {other}")),
        }
    }

    Ok(ServeConfig {
        bind,
        port,
        username,
        password,
    })
}

#[derive(Debug, PartialEq, Eq)]
struct HttpHead {
    method: String,
    path: String,
    content_length: usize,
    cookie: Option<String>,
}

fn parse_http_head(raw: &str) -> Option<HttpHead> {
    let mut lines = raw.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_ascii_uppercase();
    let raw_target = parts.next()?;
    let path = raw_target
        .split('?')
        .next()
        .unwrap_or(raw_target)
        .to_string();

    let mut content_length = 0usize;
    let mut cookie = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                content_length = val.trim().parse::<usize>().ok()?;
            } else if name.trim().eq_ignore_ascii_case("cookie") {
                cookie = Some(val.trim().to_string());
            }
        }
    }

    Some(HttpHead {
        method,
        path,
        content_length,
        cookie,
    })
}

fn read_http_request(stream: &TcpStream) -> Result<(HttpHead, Vec<u8>), String> {
    let mut reader = BufReader::new(stream);
    let mut head_buf = String::new();

    loop {
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| format!("read header: {e}"))?;
        if n == 0 {
            return Err("unexpected EOF".into());
        }
        head_buf.push_str(&line);
        if head_buf.len() > MAX_HEADER_BYTES {
            return Err("headers too large".into());
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }

    let normalized = if head_buf.contains("\r\n") {
        head_buf
    } else {
        head_buf.replace('\n', "\r\n")
    };
    let head = parse_http_head(&normalized).ok_or_else(|| "malformed request".to_string())?;
    if head.content_length > MAX_BODY_BYTES {
        return Err("body too large".into());
    }

    let mut body = vec![0u8; head.content_length];
    if head.content_length > 0 {
        reader
            .read_exact(&mut body)
            .map_err(|e| format!("read body: {e}"))?;
    }

    Ok((head, body))
}

fn write_response_with_cookie(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    set_cookie: Option<&str>,
    body: &[u8],
) {
    let cookie_line = set_cookie
        .map(|c| format!("Set-Cookie: {c}\r\n"))
        .unwrap_or_default();
    let header = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-cache\r\n\
         {cookie_line}\
         Connection: close\r\n\
         \r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn write_response(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    write_response_with_cookie(stream, status, content_type, None, body);
}

#[derive(Deserialize)]
struct LoginRequest {
    #[serde(default)]
    username: String,
    password: String,
}

fn device_name_envelope(name: &str) -> String {
    serde_json::json!({
        "type": "DeviceName",
        "payload": { "name": name }
    })
    .to_string()
}

fn pairing_event_and_name(paired: bool) -> (String, Event) {
    let cfg = Config::load();
    let device_name = cfg
        .active_device()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "Smart Light".to_string());
    let devices: Vec<ipc::PairedDeviceInfo> = cfg
        .devices
        .iter()
        .map(|(id, rec)| ipc::PairedDeviceInfo {
            id: id.clone(),
            ip: rec.ip.clone(),
            version: rec.version,
            name: rec.name.clone(),
            active: cfg.active.as_deref() == Some(id),
            key_fingerprint: ipc::key_fingerprint(&rec.key),
        })
        .collect();
    let event = Event::PairingState {
        paired,
        device_name: paired.then(|| device_name.clone()),
        key: if paired {
            cfg.active_device().map(|d| d.key.clone())
        } else {
            None
        },
        devices,
    };
    (device_name, event)
}

fn connection_status_for(snapshot: &UiState) -> ipc::ConnectionStatus {
    if snapshot.online {
        ipc::ConnectionStatus::Connected
    } else if let Some(e) = &snapshot.error {
        ipc::ConnectionStatus::Offline(e.clone())
    } else {
        ipc::ConnectionStatus::Connecting
    }
}

/// Build the full list of JSON event strings for a newly-connected SSE client.
fn snapshot_sse_payloads(snapshot: &UiState) -> Vec<String> {
    let mut out = Vec::new();
    let (device_name, pairing_event) = pairing_event_and_name(snapshot.paired);

    out.push(device_name_envelope(&device_name));
    if let Ok(json) = (Event::ThemeChanged {
        theme: snapshot.theme.clone(),
    })
    .to_json()
    {
        out.push(json);
    }
    if let Ok(json) = (Event::HotkeyStatus {
        active: false,
        reason: Some("web server mode".into()),
    })
    .to_json()
    {
        out.push(json);
    }
    if let Ok(json) = Event::StateChanged(snapshot.light.clone()).to_json() {
        out.push(json);
    }
    if let Ok(json) = Event::ConnectionStatusChanged(connection_status_for(snapshot)).to_json() {
        out.push(json);
    }
    if let Ok(json) = (Event::CircadianActive {
        active: snapshot.circadian_active,
    })
    .to_json()
    {
        out.push(json);
    }
    if let Ok(json) = (Event::EffectActive {
        name: snapshot.effect_active.clone(),
    })
    .to_json()
    {
        out.push(json);
    }
    if let Ok(json) = Event::PresetsChanged(snapshot.presets.clone()).to_json() {
        out.push(json);
    }
    let music_evt = if let Some(reason) = &snapshot.music_unavailable {
        Event::MusicUnavailable {
            reason: reason.clone(),
        }
    } else {
        Event::MusicActive {
            active: snapshot.music_active,
        }
    };
    if let Ok(json) = music_evt.to_json() {
        out.push(json);
    }
    if let Some(remaining) = snapshot.countdown_remaining {
        if let Ok(json) = (Event::CountdownTick {
            remaining_seconds: remaining,
        })
        .to_json()
        {
            out.push(json);
        }
    }
    if !snapshot.discovered.is_empty() {
        if let Ok(json) = Event::DevicesDiscovered(snapshot.discovered.clone()).to_json() {
            out.push(json);
        }
    }
    if let Ok(json) = pairing_event.to_json() {
        out.push(json);
    }
    out
}

fn broadcast(clients: &SseClients, payloads: Vec<String>) {
    if payloads.is_empty() {
        return;
    }
    let mut guard = clients.lock().unwrap_or_else(|e| e.into_inner());
    guard.retain(|tx| {
        for payload in &payloads {
            if matches!(
                tx.try_send(payload.clone()),
                Err(TrySendError::Disconnected(_))
            ) {
                return false;
            }
        }
        true
    });
}

fn spawn_broadcaster(state: Arc<Mutex<UiState>>, clients: SseClients) {
    std::thread::spawn(move || {
        let mut last_render = String::new();
        let mut last_theme = String::new();
        let mut last_discovery_version: Option<u64> = None;
        let mut last_key_save_version: Option<u64> = None;
        let mut last_pairing_version: Option<u64> = None;
        let mut last_countdown_version: Option<u64> = None;
        let mut countdown_was_running = false;
        let mut last_music_version: Option<u64> = None;
        let mut last_circadian_version: Option<u64> = None;
        let mut last_effect_version: Option<u64> = None;
        let mut last_presets_version: Option<u64> = None;
        let mut last_paired: Option<bool> = None;

        loop {
            std::thread::sleep(Duration::from_millis(25));

            let snapshot = state.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if snapshot.should_quit {
                break;
            }

            let mut out = Vec::new();
            let key = format!(
                "{:?}{}{}{}{}{:?}{}{}{}{}{}{}{}",
                snapshot.light,
                snapshot.paired,
                snapshot.online,
                snapshot.error.as_deref().unwrap_or(""),
                snapshot.discovery_version,
                snapshot.key_save_version,
                snapshot.countdown_version,
                snapshot.circadian_version,
                snapshot.music_version,
                snapshot.effect_version,
                snapshot.presets_version,
                snapshot.active_device_version,
                snapshot.pairing_version,
            );

            if key != last_render {
                if let Ok(json) = Event::StateChanged(snapshot.light.clone()).to_json() {
                    out.push(json);
                }
                if let Ok(json) =
                    Event::ConnectionStatusChanged(connection_status_for(&snapshot)).to_json()
                {
                    out.push(json);
                }

                if Some(snapshot.countdown_version) != last_countdown_version {
                    match snapshot.countdown_remaining {
                        Some(remaining) => {
                            countdown_was_running = true;
                            if let Ok(json) = (Event::CountdownTick {
                                remaining_seconds: remaining,
                            })
                            .to_json()
                            {
                                out.push(json);
                            }
                        }
                        None if countdown_was_running => {
                            countdown_was_running = false;
                            if let Ok(json) = (Event::CountdownTick {
                                remaining_seconds: 0,
                            })
                            .to_json()
                            {
                                out.push(json);
                            }
                        }
                        None => {}
                    }
                    last_countdown_version = Some(snapshot.countdown_version);
                }

                if Some(snapshot.discovery_version) != last_discovery_version {
                    if let Ok(json) =
                        Event::DevicesDiscovered(snapshot.discovered.clone()).to_json()
                    {
                        out.push(json);
                    }
                    last_discovery_version = Some(snapshot.discovery_version);
                }

                if Some(snapshot.circadian_version) != last_circadian_version {
                    if let Ok(json) = (Event::CircadianActive {
                        active: snapshot.circadian_active,
                    })
                    .to_json()
                    {
                        out.push(json);
                    }
                    last_circadian_version = Some(snapshot.circadian_version);
                }

                if Some(snapshot.effect_version) != last_effect_version {
                    if let Ok(json) = (Event::EffectActive {
                        name: snapshot.effect_active.clone(),
                    })
                    .to_json()
                    {
                        out.push(json);
                    }
                    last_effect_version = Some(snapshot.effect_version);
                }

                if Some(snapshot.presets_version) != last_presets_version {
                    if let Ok(json) = Event::PresetsChanged(snapshot.presets.clone()).to_json() {
                        out.push(json);
                    }
                    last_presets_version = Some(snapshot.presets_version);
                }

                if Some(snapshot.music_version) != last_music_version {
                    let evt = if let Some(reason) = &snapshot.music_unavailable {
                        Event::MusicUnavailable {
                            reason: reason.clone(),
                        }
                    } else {
                        Event::MusicActive {
                            active: snapshot.music_active,
                        }
                    };
                    if let Ok(json) = evt.to_json() {
                        out.push(json);
                    }
                    last_music_version = Some(snapshot.music_version);
                }

                last_render = key;
            }

            if snapshot.theme != last_theme {
                if let Ok(json) = (Event::ThemeChanged {
                    theme: snapshot.theme.clone(),
                })
                .to_json()
                {
                    out.push(json);
                }
                last_theme = snapshot.theme.clone();
            }

            if Some(snapshot.key_save_version) != last_key_save_version {
                if let Some((id, ok, message)) = snapshot.key_save.clone() {
                    if let Ok(json) = (Event::KeySaved { id, ok, message }).to_json() {
                        out.push(json);
                    }
                }
                last_key_save_version = Some(snapshot.key_save_version);
            }

            if Some(snapshot.paired) != last_paired
                || Some(snapshot.pairing_version) != last_pairing_version
            {
                let (device_name, pairing_event) = pairing_event_and_name(snapshot.paired);
                out.push(device_name_envelope(&device_name));
                if let Ok(json) = pairing_event.to_json() {
                    out.push(json);
                }
                last_paired = Some(snapshot.paired);
                last_pairing_version = Some(snapshot.pairing_version);
            }

            broadcast(&clients, out);
        }
    });
}

fn handle_sse(mut stream: TcpStream, state: &Arc<Mutex<UiState>>, clients: &SseClients) {
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let header = "HTTP/1.1 200 OK\r\n\
                  Content-Type: text/event-stream\r\n\
                  Cache-Control: no-cache\r\n\
                  Connection: keep-alive\r\n\
                  \r\n";
    if stream.write_all(header.as_bytes()).is_err() {
        return;
    }

    let snapshot = state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for payload in snapshot_sse_payloads(&snapshot) {
        if writeln!(stream, "data: {payload}\n").is_err() {
            return;
        }
    }
    if stream.flush().is_err() {
        return;
    }

    let (client_tx, client_rx) = sync_channel::<String>(128);
    clients
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(client_tx);

    loop {
        match client_rx.recv_timeout(Duration::from_secs(15)) {
            Ok(payload) => {
                if writeln!(stream, "data: {payload}\n").is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if stream.write_all(b": keepalive\n\n").is_err() || stream.flush().is_err() {
                    break;
                }
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn handle_client(
    mut stream: TcpStream,
    tx: &Sender<Cmd>,
    state: &Arc<Mutex<UiState>>,
    clients: &SseClients,
    auth: &WebAuth,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let (head, body) = match read_http_request(&stream) {
        Ok(req) => req,
        Err(_) => {
            write_response(&mut stream, "400 Bad Request", "text/plain", b"Bad Request");
            return;
        }
    };

    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/" | "/index.html") => {
            let html = if auth.is_authorized(&head) {
                INDEX_HTML
            } else {
                LOGIN_HTML
            };
            write_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                html.as_bytes(),
            );
        }
        ("GET", "/health") => {
            write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
        }
        ("GET", "/api/auth") => {
            let body = format!(
                r#"{{"enabled":{},"authenticated":{}}}"#,
                auth.is_enabled(),
                auth.is_authorized(&head)
            );
            write_response(&mut stream, "200 OK", "application/json", body.as_bytes());
        }
        ("POST", "/api/login") => {
            if !auth.is_enabled() {
                write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
                return;
            }
            if let Err(wait_s) = auth.check_rate_limit() {
                let msg = format!(
                    r#"{{"ok":false,"error":"Too many attempts. Wait {wait_s}s and try again."}}"#
                );
                write_response(
                    &mut stream,
                    "429 Too Many Requests",
                    "application/json",
                    msg.as_bytes(),
                );
                return;
            }
            let Ok(req) = serde_json::from_slice::<LoginRequest>(&body) else {
                write_response(
                    &mut stream,
                    "400 Bad Request",
                    "application/json",
                    br#"{"ok":false,"error":"invalid login payload"}"#,
                );
                return;
            };
            if auth.verify_credentials(&req.username, &req.password) {
                auth.reset_failures();
                let token = auth.issue_token();
                let cookie = format!(
                    "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age={SESSION_TTL_SECS}"
                );
                write_response_with_cookie(
                    &mut stream,
                    "200 OK",
                    "application/json",
                    Some(&cookie),
                    br#"{"ok":true}"#,
                );
            } else {
                auth.record_failure();
                std::thread::sleep(Duration::from_millis(400));
                write_response(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    br#"{"ok":false,"error":"Invalid username or password"}"#,
                );
            }
        }
        ("POST", "/api/logout") => {
            let cookie =
                format!("{SESSION_COOKIE_NAME}=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0");
            write_response_with_cookie(
                &mut stream,
                "200 OK",
                "application/json",
                Some(&cookie),
                br#"{"ok":true}"#,
            );
        }
        ("GET", "/api/events") => {
            if !auth.is_authorized(&head) {
                write_response(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    br#"{"ok":false,"error":"unauthorized"}"#,
                );
                return;
            }
            handle_sse(stream, state, clients);
        }
        ("POST", "/api/cmd") => {
            if !auth.is_authorized(&head) {
                write_response(
                    &mut stream,
                    "401 Unauthorized",
                    "application/json",
                    br#"{"ok":false,"error":"unauthorized"}"#,
                );
                return;
            }
            let text = match std::str::from_utf8(&body) {
                Ok(s) => s,
                Err(_) => {
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        br#"{"ok":false,"error":"invalid utf-8"}"#,
                    );
                    return;
                }
            };
            match Cmd::from_json(text) {
                Ok(Cmd::QuitApp) => {
                    write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
                }
                Ok(cmd) => {
                    let _ = tx.send(cmd);
                    write_response(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
                }
                Err(_) => {
                    write_response(
                        &mut stream,
                        "400 Bad Request",
                        "application/json",
                        br#"{"ok":false,"error":"invalid command json"}"#,
                    );
                }
            }
        }
        _ => {
            write_response(&mut stream, "404 Not Found", "text/plain", b"Not Found");
        }
    }
}

/// Start the self-hosted web interface and smart-light worker loop.
pub fn run_server(cfg: ServeConfig) -> i32 {
    let listener = match TcpListener::bind((cfg.bind.as_str(), cfg.port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("failed to bind {}:{}: {e}", cfg.bind, cfg.port);
            return 1;
        }
    };

    let auth = Arc::new(WebAuth::new(cfg.username, cfg.password));
    let (app_cfg, cfg_error) = Config::load_with_error();
    let device = crate::load_device().ok();
    if device.is_none() {
        eprintln!("No device paired yet — open the web UI to pair a light, or run: lumen pair");
    }

    let state = Arc::new(Mutex::new(UiState {
        paired: device.is_some(),
        presets: app_cfg.presets.clone(),
        theme: app_cfg.theme().to_string(),
        error: cfg_error,
        hotkey_unavailable: Some("web server mode".into()),
        ..Default::default()
    }));

    let (tx, rx) = channel::<Cmd>();
    ui::spawn_worker(device, state.clone(), rx, Duration::from_secs(4));

    let clients: SseClients = Arc::new(Mutex::new(Vec::new()));
    spawn_broadcaster(state.clone(), clients.clone());

    println!("Lumen web UI listening on http://{}:{}", cfg.bind, cfg.port);
    if auth.is_enabled() {
        println!(
            "Web login enabled (username: {}, LUMEN_PASSWORD set)",
            auth.username
        );
    } else {
        println!("Web login disabled (set LUMEN_PASSWORD to require sign-in)");
    }
    if cfg.bind == "0.0.0.0" {
        println!("Open http://<this-machine-ip>:{} in your browser", cfg.port);
    }

    for incoming in listener.incoming() {
        let Ok(stream) = incoming else {
            continue;
        };
        let tx = tx.clone();
        let state = state.clone();
        let clients = clients.clone();
        let auth = auth.clone();
        std::thread::spawn(move || handle_client(stream, &tx, &state, &clients, &auth));
    }

    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_and_custom_serve_args() {
        let empty: Vec<String> = vec![];
        let def = parse_serve_args(&empty).unwrap();
        assert_eq!(def.port, 8795);

        let args: Vec<String> = ["serve", "--bind", "127.0.0.1", "--port", "9090"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let parsed = parse_serve_args(&args).unwrap();
        assert_eq!(
            parsed,
            ServeConfig {
                bind: "127.0.0.1".into(),
                port: 9090,
                username: None,
                password: None,
            }
        );

        let with_pw: Vec<String> = [
            "serve",
            "--username",
            "shyam",
            "--password",
            "secret123",
            "3000",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let pw_cfg = parse_serve_args(&with_pw).unwrap();
        assert_eq!(pw_cfg.port, 3000);
        assert_eq!(pw_cfg.username.as_deref(), Some("shyam"));
        assert_eq!(pw_cfg.password.as_deref(), Some("secret123"));
    }

    #[test]
    fn rejects_invalid_serve_args() {
        let bad_port: Vec<String> = ["serve", "--port", "abc"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(parse_serve_args(&bad_port).is_err());

        let missing_val: Vec<String> = ["serve", "--port"].iter().map(|s| s.to_string()).collect();
        assert!(parse_serve_args(&missing_val).is_err());
    }

    #[test]
    fn parses_http_head_and_strips_query_string() {
        let raw = "POST /api/cmd?dev=1 HTTP/1.1\r\nHost: localhost\r\nCookie: foo=bar; lumen_session=abc.123\r\nContent-Length: 21\r\n\r\n";
        let head = parse_http_head(raw).expect("valid http head");
        assert_eq!(head.method, "POST");
        assert_eq!(head.path, "/api/cmd");
        assert_eq!(head.content_length, 21);
        assert_eq!(
            extract_cookie(head.cookie.as_deref().unwrap(), SESSION_COOKIE_NAME).as_deref(),
            Some("abc.123")
        );
    }

    #[test]
    fn auth_tokens_verify_valid_and_reject_tampered_or_expired() {
        let auth = WebAuth::new(Some("shyam".into()), Some("my-secret".into()));
        assert!(auth.is_enabled());
        assert!(auth.verify_credentials("shyam", "my-secret"));
        assert!(!auth.verify_credentials("other", "my-secret"));
        assert!(!auth.verify_credentials("shyam", "wrong"));

        let default_user_auth = WebAuth::new(None, Some("pw".into()));
        assert!(default_user_auth.verify_credentials("admin", "pw"));
        assert!(!default_user_auth.verify_credentials("shyam", "pw"));

        let token = auth.issue_token();
        assert!(auth.verify_token(&token));

        let tampered = format!("{token}x");
        assert!(!auth.verify_token(&tampered));

        let expired = auth.issue_token_at(1);
        assert!(!auth.verify_token(&expired));

        let head_ok = HttpHead {
            method: "GET".into(),
            path: "/".into(),
            content_length: 0,
            cookie: Some(format!("{SESSION_COOKIE_NAME}={token}")),
        };
        assert!(auth.is_authorized(&head_ok));

        let head_missing = HttpHead {
            method: "GET".into(),
            path: "/".into(),
            content_length: 0,
            cookie: None,
        };
        assert!(!auth.is_authorized(&head_missing));
    }

    #[test]
    fn snapshot_includes_essential_initial_events() {
        let st = UiState {
            paired: false,
            theme: "nordic".into(),
            ..Default::default()
        };
        let payloads = snapshot_sse_payloads(&st);
        assert!(payloads.iter().any(|p| p.contains("\"DeviceName\"")));
        assert!(payloads
            .iter()
            .any(|p| p.contains("\"ThemeChanged\"") && p.contains("nordic")));
        assert!(payloads.iter().any(|p| p.contains("\"StateChanged\"")));
        assert!(payloads
            .iter()
            .any(|p| p.contains("\"ConnectionStatusChanged\"")));
        assert!(payloads.iter().any(|p| p.contains("\"PairingState\"")));
    }
}
