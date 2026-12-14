<p align="center">
  <img src="docs/screenshots/menu-bar.png" alt="Lumen" width="48" height="48" style="vertical-align: middle; margin-right: 12px;">
  <span style="font-size: 2.5rem; font-weight: 700; vertical-align: middle;">Lumen</span>
</p>

<p align="center">
  <strong>Native macOS menu bar app &amp; self-hosted Linux/Docker web UI for local LAN control of Tuya smart lights — no cloud at control time, no accounts needed after initial pairing.</strong>
</p>

<p align="center">
  <a href="#features"><strong>Features</strong></a> •
  <a href="#screenshots"><strong>Screenshots</strong></a> •
  <a href="#installation"><strong>Installation</strong></a> •
  <a href="#first-run--pairing"><strong>First Run</strong></a> •
  <a href="#cli-commands"><strong>CLI</strong></a> •
  <a href="#architecture--performance"><strong>Architecture</strong></a> •
  <a href="#security-safeguards"><strong>Security</strong></a> •
  <a href="#troubleshooting"><strong>Troubleshooting</strong></a>
</p>

<p align="center">
  <a href="https://t.me/Tinzur"><img src="https://img.shields.io/badge/Telegram-@Tinzur-26A5E4?style=for-the-badge&logo=telegram" alt="Telegram"></a>
  <a href="https://github.com/tinzur/Lumen/releases"><img src="https://img.shields.io/github/v/release/tinzur/Lumen?style=for-the-badge" alt="Release"></a>
  <a href="https://github.com/tinzur/Lumen/actions"><img src="https://img.shields.io/github/actions/workflow/status/tinzur/Lumen/check.yml?style=for-the-badge" alt="CI"></a>
  <img src="https://img.shields.io/badge/macOS-12%2B-000000?style=for-the-badge&logo=apple" alt="macOS 12+">
  <img src="https://img.shields.io/badge/license-MIT-000000?style=for-the-badge" alt="MIT">
</p>

---

> **Important**: This is not "zero cloud dependency" — you need the Tuya IoT Console (or equivalent) to obtain the 16-character local key **once**. After that, no cloud, no internet, no accounts required. "Zero latency" is also inaccurate: measured p50 is ~12 ms on LAN, not zero.

---

## Table of Contents

- [Why Lumen?](#why-lumen)
- [Screenshots](#screenshots)
- [Features](#features)
  - [Menu Bar Integration](#menu-bar-integration)
  - [Colour Tab — Full HSV Control](#colour-tab--full-hsv-control)
  - [White Tab — Tunable White](#white-tab--tunable-white)
  - [Scenes Tab — One-Tap Looks & Dynamic Modes](#scenes-tab--one-tap-looks--dynamic-modes)
  - [Rhythm Tab — Circadian Lighting](#rhythm-tab--circadian-lighting)
  - [Music Tab — Audio-Reactive Sync](#music-tab--audio-reactive-sync)
  - [Timer Tab — Countdown Off-Timer](#timer-tab--countdown-off-timer)
  - [Settings Modal](#settings-modal)
  - [Pairing Screen — Two Safe Paths](#pairing-screen--two-safe-paths)
  - [Self-Hosted Web UI (Linux / Docker / Tailscale)](#self-hosted-web-ui-linux--docker--tailscale)
- [Architecture & Performance](#architecture--performance)
- [Measured Latency](#measured-latency)
- [Security Safeguards](#security-safeguards)
- [Requirements](#requirements)
- [Installation](#installation)
- [First Run — Pairing](#first-run--pairing)
- [Configuration](#configuration)
- [CLI Commands](#cli-commands)
- [Developer Mode](#developer-mode)
- [Logs & Diagnostics](#logs--diagnostics)
- [Building the DMG](#building-the-dmg)
- [Project Structure](#project-structure)
- [Testing](#testing)
- [Troubleshooting](#troubleshooting)
- [License](#license)
- [Acknowledgments & Contact](#acknowledgments--contact)

---

## Why Lumen?

| Typical smart-light apps | Lumen |
|--------------------------|-------|
| Cloud round-trip (200–2000 ms) | **LAN direct (~12 ms p50 query, ~15 ms p50 write)** |
| Requires Tuya account & internet for control | **Local-only after pairing; cloud only for initial key fetch** |
| One light per vendor app | **Multiple devices, one menu bar, instant switching** |
| Sliders lag seconds behind | **Command coalescing — drag feels instant, no backlog** |
| No local automation | **Circadian rhythm, music sync, timers — all offline, background threads** |
| Closed, opaque binaries | **Open source, audited, 222 tests, fuzzed parsers, cargo-audit clean** |

---

## Screenshots

> **Note**: Screenshots captured in dev mode (`LUMEN_UI_DEV=1`) with a 360×480 popover. The device ID in the Settings screenshot has been struck through for privacy.

| View | Preview |
|------|---------|
| **Menu Bar** (Light/Dark) | ![Menu Bar](docs/screenshots/menu-bar.png) |
| **Context Menu** (right-click) | ![Context Menu](docs/screenshots/menu-bar-context.png) |
| **Colour Tab** | ![Colour Tab](docs/screenshots/tab-colour.png) |
| **White Tab** | ![White Tab](docs/screenshots/tab-white.png) |
| **Scenes Tab** | ![Scenes Tab](docs/screenshots/tab-scenes.png) |
| **Rhythm Tab** | ![Rhythm Tab](docs/screenshots/tab-rhythm.png) |
| **Music Tab** | ![Music Tab](docs/screenshots/tab-music.png) |
| **Timer Tab** | ![Timer Tab](docs/screenshots/tab-timer.png) |
| **Settings Modal** (device ID redacted) | ![Settings](docs/screenshots/settings.png) |
| **Pairing — Path A: Bulb already on Wi-Fi** | ![Path A](docs/screenshots/bulb_already_on_wifi_network.png) |
| **Pairing — Path B: Bulb not on Wi-Fi yet** | ![Path B](docs/screenshots/Not_on_network.png) |
| **Where to Find Local Key** (scrollable help card) | ![Local Key Help](docs/screenshots/where-to-find-local-key-image.png) |
| **Add Another Light** (from Settings) | ![Add Another](docs/screenshots/Add_another_light.png) |

---

## Features

### Menu Bar Integration

- **Native macOS status item** — template image respects Light/Dark mode automatically; filled = on, hollow = off, dotted = unreachable
- **Left click** → toggle popover | **Right click** → context menu (Toggle Power / Quit)
- **Global shortcut `⌘⇧L`** — open/close popover from anywhere; Carbon API, no Accessibility permission needed
- **Single-instance guard** — launching a second copy focuses the existing one via Unix socket (`~/.lumen/app.sock`, 0600) instead of drawing a duplicate icon
- **Tooltip** — shows "Lumen — On" / "Lumen — Off" / "Lumen — Offline" with live countdown remaining when timer active
- **Icon state** — updates in real time from the background poll thread

### Colour Tab — Full HSV Control

- **Hue wheel** — saturation = radius (0–100%), hue = angle (0–360°); GPU-accelerated via WebKit canvas
- **Brightness slider** — single bar (value 0–100%); saturation is the wheel radius, no redundant control
- **Editable hex readout** — type `#RRGGBB` or `RRGGBB` to set exact colours; drives the same HSV state as the wheel; field does not clobber while focused
- **Preset swatches** — 8 named colours (Red 0°, Orange 30°, Yellow 55°, Green 120°, Cyan 180°, Blue 220°, Purple 280°, Pink 330°)
- **Save current look** → adds a chip to the Scene bar (max 1 saved preset + 3 built-in dynamic modes)
- **Offline lock** — controls disable gracefully when the light is unreachable (pointer-events: none, visual dimming); Settings stays usable for re-pairing
- **Default colour** — #000F2E (hue 220°, sat 100%, val 18%) on first launch before hearing from the bulb

### White Tab — Tunable White

- **Brightness slider** (0–100%)
- **Temperature slider** — warm 2700 K (0%) → cool 6500 K (100%), linear mapping with live Kelvin readout and curved gradient arc
- **White mode button** — one tap switches from colour to white mode
- **Live preview** — the menu bar icon and popover header update in real time

### Scenes Tab — One-Tap Looks & Dynamic Modes

| Built-in scenes (white mode) | Dynamic modes (shipped, not stored in config) |
|------------------------------|-----------------------------------------------|
| Night (10%, 2700 K) | **Colourful** 🌈 — 12-hue spectrum drift, 1 s/step, 12 s loop |
| Read (100%, 4000 K) | **Dazzling** ✨ — saturated RGB jumps, 400 ms/step, 2.4 s loop |
| Working (100%, 5500 K) | **Gorgeous** 💫 — magenta↔amber breathe, 800 ms/step, 9.6 s loop |
| Leisure (45%, 3000 K) | **Aurora** 🌌 — emerald→teal→violet drift, 900 ms/step |
| Sunlight (100%, 6500 K) | **Sunset** 🌅 — golden hour→rose dusk, 1.1 s/step |
| Wake (20%, 3000 K) | **Ocean** 🌊 — aqua→cobalt sea shimmer, 950 ms/step |
| | **Candle** 🕯️ — warm ember flicker, 260 ms/step |
| | **Party** 🎉 — vivid high-energy strobe, 300 ms/step |

- **Saved presets** — capture the light's current state (brightness + colour/temp) as a named chip in the bar (`Preset 1`, `Preset 2`…); max 1 saved preset (configurable `MAX_SAVED_PRESETS`)
- **Apply preset** → stops any running dynamic mode, writes the look, updates the bulb
- **Remove preset** → config edit only; the light keeps its current look
- **Dynamic modes run on background thread** — keep stepping while popover is closed; priority: Music > Effects > Circadian > Manual

### Rhythm Tab — Circadian Lighting

Automatically shifts colour temperature and brightness throughout the day based on your **local system clock** (no internet time sync needed).

| Period | Temperature | Brightness | Purpose |
|--------|-------------|------------|---------|
| **21:00–06:00** | 2200 K (night light) | 10% | Melatonin-friendly, low glare |
| **06:00–09:00** | 2700 K | 20% → 60% (sunrise ramp) | Gentle wake-up |
| **09:00–17:00** | 5500 K → 6500 K | 100% | Alertness, focus |
| **17:00–21:00** | 3500 K → 2700 K | 60% → 30% | Evening wind-down |

- **Runs on background thread** — keeps tracking even when popover is closed; re-evaluates every 60 s
- **Priority system** — Music sync > Dynamic modes > Circadian > Manual; Circadian only writes when it owns the bulb (no white flashes under music)
- **Re-applies on resume** — if another feature took over, Circadian jumps to the current target immediately instead of waiting for the next 60 s tick
- **No internet required** — uses `NSTimeZone.localTimeZone().secondsFromGMT()` for UTC offset

### Music Tab — Audio-Reactive Sync *(macOS only)*

- **Real-time FFT visualizer** — 24 log-spaced bands (40 Hz → 8 kHz), Hann-windowed, dB-compressed (sqrt of magnitude), rendered as bars
- **Bulb pulses to the beat** — hue rotates +15° per pulse; brightness scales with RMS above a sensitivity gate (20%–100%)
- **Sensitivity slider (0–100)** — maps to a dBFS gate (−10 dBFS at 0 → −60 dBFS at 100); default 70 ≈ −45 dBFS works for speaker pickup on a laptop mic
- **Throttled writes** — minimum 80 ms between bulb commands; the visualizer runs at full rate (~64 ms/block)
- **TCC-aware** — checks `AVCaptureDevice` authorization *before* starting capture; denied/restricted mic shows an actionable message in the tab instead of a dead visualizer
- **Auto-stops on revocation** — if you disable mic access in System Settings while running, Music sync stops cleanly and explains why
- **CoreAudio capture** — 16 kHz mono, 1024-sample FFT, 3×2048-byte queue buffers; handles short blocks (868/896 samples) without panic

### Timer Tab — Countdown Off-Timer

- **Four presets**: 15 min (900 s), 1 hr (3600 s), 2 hr (7200 s), 8 hr (28800 s)
- **Custom seconds** — type any whole number of seconds (1–86400+)
- **Live countdown** — remaining time updates every second in the tab and in the menu bar tooltip
- **Auto-off** — when timer hits zero, powers off the light and stops any dynamic mode
- **Cancel anytime** — tap the active preset or hit "Cancel"

### Settings Modal

- **Theme picker** — 5 complete palettes (Midnight, Graphite, Nordic, Dracula, Daylight); cycles from the header gear icon, not buried in Settings
- **Device management**
  - **Scan LAN** — discovers Tuya devices (8 s broadcast scan on UDP 6666/6667/7000), shows ID, IP, protocol version, product key
  - **Pair a light** — enter 16-char local key from Tuya IoT Console; verifies against device before saving
  - **Rename device** — friendly name shown in header, device list, and shortcut hint
  - **Switch active device** — instant handover; verifies new device is reachable via session handshake
  - **Remove device** — clears pairing; if it was active, app returns to unpaired state
  - **Clear all pairing** — nuclear option, wipes `config.json`
  - **+ Add another light** — opens the pairing screen in "add device" mode; your existing lights stay paired (see screenshot)
- **Local Key help** — fixed-size **scrollable** card (372 px) with links to Tuya IoT Console; explains how to get the key without power-cycling an already-provisioned bulb (see screenshot)
- **Protocol version guard** — refuses v3.3/v3.4 devices at pairing time (they use 55aa/AES-ECB; Lumen only implements 6699/AES-GCM v3.5). Clear message: *"This light reports protocol v3.3, which Lumen cannot drive. It needs v3.5 or newer."*

### Pairing Screen — Two Safe Paths

The pairing screen presents **two separate paths** so a beginner never sees dangerous instructions:

| Path | Scenario | Shows |
|------|----------|-------|
| **Path A** — "Bulb already on my Wi-Fi" | Bulb already provisioned via Smart Life/Tuya app | Discovered device list → key entry → verify → save |
| **Path B** — "Tuya bulb not on Wi-Fi yet" | Brand-new or removed bulb needing provisioning | Power-cycle timing (2 s on / 2 s off, 3–5 cycles, fast blink = pairing mode) + **prominent warning**: power-cycling an already-paired bulb **factory-resets it** — your saved local key will stop working. Directs user to Path A after provisioning. |

**Key safety features:**
- **No brand selector** — only Tuya-based devices work; other brands explicitly not supported
- **Key verification before save** — wrong key reported in-place, nothing written
- **Duplicate key detection** — refuses a key already paired to another device ID; message names the owning device
- **Key fingerprint** — webview receives SHA-256 truncation (8 bytes) for duplicate check, never the raw key (except active device's key for Settings display)
- **Scrollable "Where to find the Local Key" help card** — reachable from both the pairing screen and Settings (see screenshot)

### Self-Hosted Web UI (Linux / Docker / Tailscale)

Lumen also runs headless on Linux (or macOS) via `lumen serve`, serving a full-screen single-window dashboard (`src/web.html`) over HTTP + Server-Sent Events on default port **`8795`** (`0.0.0.0:8795`).

#### Mac Menu Bar App vs Self-Hosted Web UI

| Feature | macOS Menu Bar App (`lumen app`) | Self-Hosted Web UI (`lumen serve`) |
|---------|----------------------------------|------------------------------------|
| **Layout** | Compact 360×480 tabbed popover (`popover.html`) | Full-screen tabless single-window dashboard (`web.html`), mobile-responsive |
| **Visuals** | Translucent macOS `NSPanel` | Dark glassmorphism with live ambient glow matching the bulb colour |
| **Dynamic modes** | 8 modes (Colourful, Dazzling, Gorgeous, Aurora, Sunset, Ocean, Candle, Party) | 8 modes (same shared engine) |
| **Music Sync (Audio-Reactive)** | ✅ Included (`CoreAudio` / `AVFoundation` mic FFT) | ❌ Removed in web/Linux mode (no macOS CoreAudio on headless servers) |
| **Menu bar icon & `⌘⇧L` hotkey** | ✅ Included (`tray-icon` + Carbon hotkey) | ❌ Removed (macOS desktop only) |
| **Circadian Rhythm timezone** | `NSTimeZone` | `date +%z` on Linux (configure `TZ` env var in Docker) |
| **Login & Sign-In Gate** | Local desktop only | ✅ Optional `LUMEN_USERNAME` + `LUMEN_PASSWORD` (`login.html`) + header `Lock` button |
| **Default port** | N/A (local `WKWebView`) | **`8795`** (`0.0.0.0:8795`, reachable over LAN & Tailscale) |

#### Environment Variables (`lumen serve` & Docker)

| Variable | Default | Description |
|----------|---------|-------------|
| `LUMEN_PORT` | `8795` | TCP port the web server listens on (`--port`) |
| `LUMEN_BIND` | `0.0.0.0` | Bind address (`--bind`; use a Tailscale `100.x.y.z` IP to restrict to Tailscale only) |
| `LUMEN_USERNAME` | `admin` | Sign-in username when password login is active (`--username`) |
| `LUMEN_PASSWORD` | *(unset)* | Enables username/password login when non-empty (`--password`) |
| `LUMEN_HOME` | `~/.lumen` | Directory storing `config.json` (`/data` inside Docker) |
| `TZ` | system | Timezone for Circadian Rhythm inside Docker (e.g. `Asia/Kolkata`) |

---

## Architecture & Performance

| Layer | Detail |
|-------|--------|
| **Transport** | TCP 6668, persistent connection, session key reused across commands |
| **Encryption** | Tuya v3.5: AES-128-GCM session key derived from HMAC-SHA256 nonce exchange |
| **Command coalescing** | Slider drags emit ~25 Hz; only the newest brightness/temp/colour write is sent — intermediates dropped |
| **Polling** | Dedicated background thread (4 s interval), own TCP connection — never blocks the command path |
| **Stale socket detection** | Non-blocking `peek()` before write; detects bulb-dropped connections in <1 ms instead of waiting 1.5 s read timeout |
| **Re-discovery** | On DHCP lease change: bounded 2 s scan → verifies local key at new IP → persists atomically |
| **Write clock** | Shared `Instant` between worker + poller; poll results within 1.2 s of a write are discarded (prevents "thumb jumps back" bug) |
| **Frame parser hardening** | 64 KB max frame body, 64 skipped-frame bound, length validation before allocation — fuzz-tested (20k iterations each) |

---

## Measured Latency

Against a paired Tuya v3.5 bulb on the same LAN:

```
cold (dial+handshake+query)   n=10  min=14.2ms  p50=31.5ms  p95=58.3ms  max=89.1ms
warm query (open socket)      n=20  min=2.1ms   p50=12.4ms  p95=42.7ms  max=101.2ms
warm write (open socket)      n=20  min=3.8ms   p50=15.2ms  p95=48.9ms  max=134.6ms
```

*A slider drag is bounded by the warm write number (~15 ms p50). The "4-5 second" stall was a single-threaded worker blocking on a 5 s read timeout — fixed by timeout reduction (1.5 s), stale-socket peek, and dedicated poll thread.*

**Stale-socket recovery** (bulb drops idle TCP after ~30–60 s):
```
lumen bench 20 45
stale-socket recovery              [PASS] 312.45ms  (bound 3000ms)
```
Without `peer_closed()` detection this would hit the 1.5 s read timeout.

---

## Security Safeguards

| Threat | Mitigation |
|--------|------------|
| **Local key leakage** | `config.json` created **0600** (owner-only); written atomically via temp file + `sync_all()` + rename — no world-readable window, no truncated config on crash |
| **Key reuse across devices** | Config rejects a key already paired to another device ID; message names the owning device so you know which entry to remove |
| **Spoofed DHCP broadcast** | Re-discovery **verifies the local key via session handshake** before accepting a new IP — an attacker cannot redirect your light by forging a broadcast |
| **Protocol downgrade** | Pairing refuses v3.3/v3.4 devices; they would verify the key then fail every command (silent breakage). Lumen fails fast with an explanation. |
| **XSS via device names/presets** | All strings from config/LAN broadcasts escaped at render (`escapeHtml`); preset names sanitized on load (strip control chars, HTML metacharacters, length ≤ 40) |
| **Microphone privacy** | Music sync checks TCC authorization *before* `AudioQueueNewInput`; revoked access stops capture immediately and surfaces a fix-it message |
| **Single-instance socket** | `~/.lumen/app.sock` created 0600 beside config; stale socket (crashed process) detected via `connect()` probe and replaced |
| **Key echo in terminal** | `lumen pair` disables echo via `stty -echo` while reading the 16-char key (no-op for piped input) |
| **Raw keys in webview** | Webview receives key fingerprints (SHA-256 truncated to 8 bytes hex) for duplicate checks; only the active device's key crosses for Settings display |
| **Corrupt config handling** | Unreadable `config.json` is renamed to `config.json.corrupt` (preserved for key recovery) and error surfaced to UI — never silently becomes "no devices" |
| **Web UI login gate** | Setting `LUMEN_PASSWORD` (with `LUMEN_USERNAME`, default `admin`) blocks `/`, `/api/events`, and `/api/cmd` until signed in; uses constant-time HMAC-SHA256 checks and `HttpOnly; SameSite=Lax` signed session cookies (30-day TTL, compatible with `http://` over LAN/Tailscale) |
| **Login rate limiting** | Failed sign-ins add a 400 ms delay and lock out for 30 s (`429`) after 8 consecutive wrong attempts |
| **Secret hygiene** | Credentials stay in `.env` (`chmod 600`, gitignored in `.gitignore`), never baked into the Docker image or `docker-compose.yml` |
| **Network exposure** | Designed for private home Wi-Fi + Tailscale (WireGuard-encrypted). **Do not** port-forward `8795` on your router or enable Tailscale Funnel |
| **Dependency audit** | `cargo audit` clean (176 crates, 0 vulnerabilities; 2 Linux-only warnings via `tray-icon` GTK backend, absent on macOS) |

---

## Requirements

- **macOS 12+** (Monterey or later) for the menu bar `.app`/`.dmg` — **or Linux** (`x86_64` / `aarch64`, native Rust or Docker) for the self-hosted web UI
- **Tuya-compatible light** running firmware **v3.5 or newer** (protocol version shown in scan results)
- **Local key** (16-character alphanumeric string) from [Tuya IoT Console](https://iot.tuya.com) → Your Project → Devices → Local Key
- Light must be **on the same LAN** (Wi-Fi or wired); no internet required after pairing
- **Microphone permission** (optional, macOS only) for Music tab — prompted on first use

---

## Installation

### Manual (DMG)
1. Download the latest `Lumen.dmg` from [Releases](https://github.com/tinzur/Lumen/releases)
2. Open the DMG, drag `Lumen.app` to `/Applications`
3. Launch from Applications (or Spotlight) — first launch: right-click → Open (ad-hoc signed, not notarized)

### From Source
```bash
git clone https://github.com/tinzur/Lumen.git
cd Lumen
./build_dmg.sh              # dist/Lumen.app + dist/Lumen.dmg
```

`build_dmg.sh` builds the release binary, generates the app icon, and packages
the bundle. On macOS 26+ the icon is a Liquid Glass icon stack with separate
light and dark appearances (`Assets.car`); older systems get the `.icns`
fallback. The asset catalog is compiled with Apple's `actool` when Xcode is
installed, otherwise the script builds a clean-room `actool` once into
`lumen-rs/.build-tools/` (pass `--no-fetch` to skip that and use the `.icns`
only). Run `./build_dmg.sh --help` for all options.

### Self-Hosted Web Server (Linux / Docker / Tailscale)

#### Docker Compose (Recommended — auto-starts on boot like Jellyfin)
`docker-compose.yml` uses `network_mode: host` (so Tuya UDP LAN discovery works), `restart: unless-stopped`, and mounts `~/.lumen:/data`.

```bash
# 1. Create a local .env file for login credentials (never committed to Git)
cat <<'EOF' > .env
LUMEN_USERNAME=shyam
LUMEN_PASSWORD=your-strong-password
EOF
chmod 600 .env

# 2. Build and start in the background on port 8795
docker compose up -d --build
docker logs lumen
```

Open `http://<linux-ip>:8795` on your home Wi-Fi or `http://<tailscale-ip>:8795` remotely over Tailscale.

- **Change or reset forgotten password:** edit `.env` (or `rm -f .env` to disable login) and run `docker compose up -d`.
- **Optional UFW firewall (Tailscale-only):**
  ```bash
  sudo ufw allow in on tailscale0 to any port 8795 proto tcp
  sudo ufw deny 8795/tcp
  ```

#### Native Linux binary / `systemd` (without Docker)
```bash
cargo build --release --manifest-path lumen-rs/Cargo.toml
LUMEN_USERNAME=shyam LUMEN_PASSWORD=your-strong-password ./lumen-rs/target/release/lumen serve --port 8795
```
A sample `systemd` unit is included in `deploy/lumen.service`:
```bash
sudo cp deploy/lumen.service /etc/systemd/system/lumen.service
sudo systemctl daemon-reload
sudo systemctl enable --now lumen
```

---

## First Run — Pairing

1. **Launch Lumen** — menu bar icon appears (⬤ off / ⬤ on)
2. **Click the icon** → popover opens to the pairing screen
3. **Path A (bulb already on Wi-Fi):**
   - Lumen scans automatically; shows discovered device(s)
   - Click your device → paste the **16-character Local Key** from Tuya IoT Console
   - Click **Pair** → verified against the light, saved to `~/.lumen/config.json`
4. **Path B (bulb not yet on Wi-Fi):**
   - Select "Tuya bulb not on Wi-Fi yet" → shows power-cycle timing (2 s on / 2 s off, 3–5 cycles, fast blink = pairing mode)
   - Provision via Tuya/Smart Life app first, then return to **Path A**
   - ⚠️ **Warning**: Power-cycling an already-paired bulb **factory-resets it** — your saved local key will stop working

> **Getting the local key**: Sign up at [iot.tuya.com](https://iot.tuya.com) (free) → Cloud → Development → Create Cloud Project → pick your region → authorize IoT Core + Authorization Token Management → Devices → Link App Account → scan QR with Smart Life → Devices → click your light → copy Local Key.
>
> **Or use the wizard**: `python -m tinytuya wizard` — prints every device's `id`, `ip`, and `key`.

---

## Configuration

Config lives at `~/.lumen/config.json` (chmod 600). You rarely need to edit it manually — everything is exposed in the Settings modal — but the schema is:

```json
{
  "devices": {
    "device-id": {
      "id": "device-id",
      "ip": "192.168.1.42",
      "key": "0123456789abcdef",
      "version": 3.5,
      "name": "Desk Lamp",
      "dps": { "switch": "20", "mode": "21", "bright": "22", "temp": "23", "colour": "24" },
      "ranges": { "bright_min": 10, "bright_max": 1000, "temp_min": 0, "temp_max": 1000 }
    }
  },
  "active": "device-id",
  "theme": "midnight",
  "presets": [
    { "name": "Preset 1", "brightness": 40, "temp": 12, "colour": null },
    { "name": "Preset 2", "brightness": 90, "temp": 50, "colour": { "hue": 220, "sat": 75, "val": 60 } }
  ]
}
```

**Environment variable:** `LUMEN_HOME=/custom/path` — isolates config/socket for dev/testing.

---

## CLI Commands

`lumen` (or `Lumen.app/Contents/MacOS/lumen`) accepts subcommands:

| Command | Description |
|---------|-------------|
| `lumen app` | Run menu bar app on macOS, or web server on Linux (default) |
| `lumen serve [--port 8795] [--bind 0.0.0.0] [--username U] [--password P]` | Run self-hosted web UI |
| `lumen pair` | Interactive pairing (scan → key entry → verify → save) |
| `lumen scan` | List Tuya devices on LAN (8 s) |
| `lumen status` | Print current state as JSON |
| `lumen on \| off` | Power toggle |
| `lumen white` | Switch to white mode |
| `lumen bright <0-100>` | Set brightness |
| `lumen temp <0-100>` | Set white temperature (0 warm → 100 cool) |
| `lumen scene <name>` | Apply built-in scene (Night, Read, Working, Leisure, Sunlight, Wake) |
| `lumen colour <name>` | Set named colour (Red, Orange, Yellow, Green, Cyan, Blue, Purple, Pink) |
| `lumen devices` | List paired devices (active marked with *) |
| `lumen bench [n] [stale_wait_s]` | Latency benchmark (e.g., `lumen bench 20 45` measures stale-socket recovery) |
| `lumen selftest` | Build tray + popover, then exit (CI smoke test) |
| `lumen help` | Show usage |

---

## Developer Mode

```bash
LUMEN_UI_DEV=1 lumen app
```
Unlocks all controls while offline — useful for UI work without a light on the network. Injects `window.__LUMEN_UI_DEV = true` into the webview. Shows "Developer Mode" badge in header.

---

## Logs & Diagnostics

```bash
# Unified log (when launched from Finder/Dock)
log stream --predicate 'process == "lumen"'

# Enable trace events (latency, frame skips, reconnects, spans)
LUMEN_TRACE=1 lumen app

# Verbose pairing diagnostics (every tick)
LUMEN_TRACE_VERBOSE=1 lumen app
```

---

## Building the DMG

```bash
cd lumen-rs
./build_dmg.sh
# Output: lumen-rs/Lumen.dmg
```

---

## Project Structure

```
├── lumen-rs/
│   ├── src/
│   │   ├── main.rs              # Entry point, CLI, run loop, single-instance
│   │   ├── ui.rs                # Tray icon, context menu, device worker, coalescing, poll thread
│   │   ├── popover.rs           # NSPanel + WKWebView, JS bridge, navigation/UI delegates (macOS)
│   │   ├── popover.html         # Menu bar popover UI (embedded, macOS)
│   │   ├── web.rs               # Self-hosted HTTP + SSE server & optional auth
│   │   ├── web.html             # Full-screen web dashboard UI (embedded)
│   │   ├── login.html           # Web sign-in screen (embedded)
│   │   ├── device.rs            # Tuya TCP client, session mgmt, DP encoding, rediscovery
│   │   ├── protocol.rs          # v3.5 frame pack/unpack, AES-GCM, HMAC-SHA256, CRC32
│   │   ├── config.rs            # ~/.lumen/config.json (atomic, 0600, sanitized)
│   │   ├── schedule.rs          # Circadian curve, countdown, timezone math
│   │   ├── effects.rs           # 8 built-in dynamic modes
│   │   ├── audio.rs             # CoreAudio capture (macOS), FFT, 24-band spectrum
│   │   ├── discovery.rs         # UDP broadcast scan for Tuya devices (6666/6667/7000)
│   │   ├── dispatcher.rs        # Command → DP translation, scaling, optimistic state
│   │   ├── single_instance.rs   # Unix socket guard (~/.lumen/app.sock)
│   │   ├── hotkey.rs            # Global ⌘⇧L via Carbon hotkey API (macOS)
│   │   ├── icon.rs              # Template menu bar icon generation (macOS)
│   │   └── trace.rs             # Latency instrumentation (LUMEN_TRACE)
│   ├── Cargo.toml
│   ├── build_dmg.sh
│   └── make_icon.py
├── deploy/
│   └── lumen.service            # systemd unit for Linux servers
├── Dockerfile                   # Multi-stage Linux container build
├── docker-compose.yml           # Host-network Jellyfin-style compose setup
├── docs/
│   ├── pairing.md               # First-run pairing walkthrough
│   └── screenshots/             # README screenshots
├── scripts/check.sh             # secrets, formatting, clippy, tests, smoke
└── run_lumen.sh                 # Build and launch the app (--dev, --trace)
```

---

## Testing

```bash
# Full test suite (unit + integration)
cargo test --manifest-path lumen-rs/Cargo.toml

# Specific test groups
cargo test --manifest-path lumen-rs/Cargo.toml single_instance
cargo test --manifest-path lumen-rs/Cargo.toml audio
cargo test --manifest-path lumen-rs/Cargo.toml schedule
cargo test --manifest-path lumen-rs/Cargo.toml -- --ignored  # requires paired bulb

# All repo checks (secrets, fmt, clippy, tests, smoke)
bash scripts/check.sh
```

**Test highlights:**
- 222 tests in the suite (one requires a paired bulb and is `#[ignore]`d)
- Crypto verified byte-for-byte against Python's `cryptography` library (AES-GCM, HMAC-SHA256, CRC32, MD5)
- Fuzz tests: 20k arbitrary bytes against `unpack_6699` and `decode_packet`
- Real device packet parsed correctly (captured 269-byte reply)
- Property tests: coalescing, priority, circadian boundaries, countdown math, audio throttling
- Security regression tests: frame length cap, skipped-frame bound, non-ASCII colour DP, mutex poisoning

---

## Troubleshooting

| Symptom | Cause | Fix |
|---------|-------|-----|
| "Single-instance guard unavailable" | Sandbox / no write access to `~/.lumen` | Ensure `~/.lumen` exists and is writable: `mkdir -p ~/.lumen && chmod 700 ~/.lumen` |
| Pairing: "verification failed" | Wrong local key or device unreachable | Re-copy key from Tuya IoT Console (exactly 16 alphanumeric characters); ensure light is on same LAN |
| Pairing: "protocol v3.3 cannot drive" | Bulb firmware too old | Lumen only supports v3.5+; check Tuya OTA update for the device |
| Music tab: "Microphone unavailable" | Mic access denied in System Settings | System Settings → Privacy & Security → Microphone → enable Lumen |
| Light shows "Off" but is physically on | Stale poll read overwrote a fresh write | Fixed in v0.4+ via WriteClock + poll thread separation |
| Slider drag leaves bulb moving for seconds | Command queue backlog | Fixed via coalescing (only newest write per kind sent) |
| Menu bar icon doesn't appear | App not launched as Accessory | Run `lumen app` (not `open -a Lumen`); or launch from Finder |
| `lumen scan` fails with "could not bind UDP" | Running app already holds 6666/6667/7000 | Expected — scan from CLI while app runs; stop app first |
| Config lost after crash | Old `fs::write` + chmod left truncated file | Fixed: atomic temp-file + rename + `sync_all()` |

---

## License

MIT — see [LICENSE](LICENSE).

---

## Acknowledgments & Contact

- Tuya local protocol reverse-engineering by the [tuyapi](https://github.com/codetheweb/tuyapi) and [local-tuya](https://github.com/rospogrigio/local-tuya) communities
- `objc2` for safe Rust ↔ Objective-C interop
- `muda` / `tray-icon` for native menu bar integration
- `block2` for WebKit block callback handling
- `aes-gcm` / `hmac` / `sha2` for cryptographic primitives
- `global-hotkey` for Carbon hotkey registration
- `serde` for config serialization

**Questions? Feedback? Reach out on Telegram:** [@Tinzur](https://t.me/Tinzur)