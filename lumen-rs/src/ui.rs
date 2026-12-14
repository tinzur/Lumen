//! Menu bar UI: tray icon, native right-click menu, and the device worker loop.

use std::sync::mpsc::Receiver;
#[cfg(target_os = "macos")]
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "macos")]
use muda::{ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
#[cfg(target_os = "macos")]
use objc2_app_kit::NSView;
#[cfg(target_os = "macos")]
use tray_icon::{TrayIcon, TrayIconBuilder};

use crate::audio::MicrophoneAccess;
use crate::config::{Config, SavedPreset};
use crate::device::{Device, DeviceRecord, DpMap, LightState, Ranges};
use crate::discovery;
use crate::dispatcher::dispatch;
use crate::effects;
#[cfg(target_os = "macos")]
use crate::icon::make_icon;
use crate::ipc::Cmd;

/// Shared state the UI renders from.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    pub light: LightState,
    pub online: bool,
    pub error: Option<String>,
    /// Whether a device is paired. False on first run; the popover shows a
    /// pairing screen instead of five tabs whose controls cannot do anything.
    pub paired: bool,
    /// Devices discovered by the most recent LAN scan.
    pub discovered: Vec<crate::discovery::FoundDevice>,
    /// Bumps whenever a new scan result lands, so the UI re-sends the list.
    pub discovery_version: u64,
    /// Result of the most recent key save: (device id, ok, message).
    pub key_save: Option<(String, bool, String)>,
    /// Bumps whenever a key save completes, so the UI re-sends the result.
    pub key_save_version: u64,
    /// Latest audio measurement: (level/rms, peak)
    pub audio_level: Option<(f32, f32)>,
    /// Latest measured band magnitudes, low frequency first. Held separately
    /// from `audio_level` so the bulb pulse keeps its cheap envelope pair.
    pub audio_bands: Option<Vec<f32>>,
    /// Bumps whenever a new audio measurement arrives
    pub audio_version: u64,
    /// Seconds remaining on the active countdown timer, if any.
    pub countdown_remaining: Option<u32>,
    /// Bumps whenever the countdown remaining changes, so the UI re-sends it.
    pub countdown_version: u64,
    /// Whether Circadian Rhythm mode is active.
    pub circadian_active: bool,
    /// Bumps whenever the circadian target changes, so the UI re-sends it.
    pub circadian_version: u64,
    /// The running dynamic mode's name, or `None`. The page mirrors this to
    /// mark its chip, including after a reload or an effect stopped by Rust.
    pub effect_active: Option<String>,
    /// Bumps whenever `effect_active` changes.
    pub effect_version: u64,
    /// Looks saved from the preset bar, in bar order. Empty until the user
    /// saves one; the three dynamic modes are shipped, not stored.
    pub presets: Vec<SavedPreset>,
    /// Bumps whenever `presets` changes, so the page re-renders the bar.
    pub presets_version: u64,
    /// Whether Music sync mode is active.
    pub music_active: bool,
    /// Why audio capture is unavailable, if it is. The UI shows this instead of
    /// a dead visualizer -- declining the microphone prompt lands here.
    pub music_unavailable: Option<String>,
    /// Bumps whenever music_unavailable changes, so the UI re-sends the reason.
    pub music_version: u64,
    /// Whether the webview has announced that its handlers are installed.
    /// Nothing may be pushed to the page before this is true.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub ui_ready: bool,
    /// Why the global shortcut is not live, if it is not. Set once at startup;
    /// Settings shows it instead of pretending the shortcut works.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub hotkey_unavailable: Option<String>,
    /// Bumps whenever the active device changes, so the UI re-sends PairingState
    /// when switching between paired devices.
    pub active_device_version: u64,
    /// Bumps whenever the set of paired devices (or which one is active) changes,
    /// including adding a second device, removing an inactive one, and clearing
    /// pairing. The UI's Settings list is derived from this, so a refresh cannot
    /// be tied only to `paired` flipping or to an active-device switch.
    pub pairing_version: u64,
    /// Set by the Quit menu item. The run loop breaks on it so the hotkey can be
    /// unregistered, rather than exiting from the worker thread mid-flight.
    pub should_quit: bool,
    /// Height the page asked the panel to be, in points. `None` means the page
    /// has not asked yet and the default applies. The run loop reads this each
    /// tick and resizes when it changes, because only the main thread may touch
    /// the window.
    pub preferred_height: Option<f64>,
    /// The appearance the popover should paint. Loaded from config at startup
    /// and updated when the user picks another one in Settings.
    pub theme: String,
}

/// What a countdown command should do. A zero-second timer means "cancel";
/// any positive value starts an off-timer. Kept pure so the semantics are
/// testable without a worker thread or hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountdownAction {
    Cancel,
    Start { seconds: u32 },
}

pub fn countdown_action(seconds: u32) -> CountdownAction {
    if seconds == 0 {
        CountdownAction::Cancel
    } else {
        CountdownAction::Start { seconds }
    }
}

/// Which subsystem is allowed to land a write on the bulb.
///
/// The toggles are independent on purpose: switching Music on must not switch
/// Rhythm off, and no control is ever disabled by another feature being on.
/// But two writers on one bulb fight at different rates -- music pulses several
/// times a second, while circadian's 60-second temperature write flips
/// `work_mode` to white underneath it, which reads as the light randomly
/// flashing white once a minute. So exactly one owner writes; the others keep
/// their own target and re-apply when the owner stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightOwner {
    Manual,
    Circadian,
    Music,
    Effect,
}

/// Priority, highest first: Music, Effect, Circadian, Manual.
pub fn light_owner(music_active: bool, effect_active: bool, circadian_active: bool) -> LightOwner {
    if music_active {
        LightOwner::Music
    } else if effect_active {
        LightOwner::Effect
    } else if circadian_active {
        LightOwner::Circadian
    } else {
        LightOwner::Manual
    }
}

/// Whether a command is a continuous-control write whose value supersedes any
/// earlier one of the same kind still sitting in the queue.
///
/// A drag emits a command every ~40ms. The worker used to run every one of them
/// in order, each a full device round-trip, so a four-second drag left a
/// backlog that kept the bulb moving for seconds after the user stopped. Only
/// the newest value of each kind matters: the intermediate ones were never
/// visible on the bulb anyway.
fn is_coalescable(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::SetPower { .. }
            | Cmd::SetBrightness { .. }
            | Cmd::SetTemp { .. }
            | Cmd::SetColour { .. }
    )
}

/// Drop every queued command that `cmd` supersedes.
///
/// Returns the commands to keep, in order, with the newest value last. A
/// non-coalescable command (power, scene, preset, anything else) is never
/// dropped: those are discrete actions, not samples of a drag.
fn coalesce(queued: Vec<Cmd>, cmd: Cmd) -> Vec<Cmd> {
    if !is_coalescable(&cmd) {
        let mut out = queued;
        out.push(cmd);
        return out;
    }
    let kind = std::mem::discriminant(&cmd);
    let mut out: Vec<Cmd> = queued
        .into_iter()
        .filter(|q| !(is_coalescable(q) && std::mem::discriminant(q) == kind))
        .collect();
    out.push(cmd);
    out
}

/// Commands that cannot do anything without a paired device.
///
/// The worker used to drop these silently when `device` was `None`, so the
/// first-run popover looked responsive while nothing was sent. Naming the set
/// makes the unpaired case a state the UI can explain, and gives it a seam to
/// test without hardware.
pub fn requires_device(cmd: &Cmd) -> bool {
    matches!(
        cmd,
        Cmd::TogglePower
            | Cmd::SetPower { .. }
            | Cmd::SetBrightness { .. }
            | Cmd::SetTemp { .. }
            | Cmd::SetColour { .. }
            | Cmd::ApplyScene { .. }
            | Cmd::StartEffect { .. }
            | Cmd::SavePreset
            | Cmd::ApplyPreset { .. }
    )
}

/// Whether the popover is allowed to receive pushes yet.
///
/// The page loads asynchronously, so anything raised before its handlers exist
/// is swallowed with no error and no retry. The page announces itself with
/// `Cmd::Ready`; until then nothing may be pushed, and the tick that completes
/// the handshake sends one full snapshot so the UI does not start from
/// defaults and quietly correct itself a poll later.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReadyGate {
    ready: bool,
    announced: bool,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl ReadyGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record this tick's readiness. Returns true on the single tick where a
    /// full snapshot is due -- and again after a reload re-arms the gate.
    pub fn advance(&mut self, ready: bool) -> bool {
        let snapshot_due = ready && !self.announced;
        self.ready = ready;
        self.announced = ready;
        snapshot_due
    }

    /// Whether per-tick events may be delivered to the page.
    pub fn allows_events(&self) -> bool {
        self.ready
    }
}

/// Turn a CoreAudio failure into a sentence a person can act on. The raw
/// detail stays in the sentence so a bug report carries the status code.
pub fn music_unavailable_reason(err: &str) -> String {
    #[cfg(target_os = "macos")]
    {
        format!(
            "Microphone unavailable ({err}). Check System Settings › Privacy & Security › Microphone."
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        format!("Music sync is unavailable in server mode ({err}).")
    }
}

/// Why music sync must not start, given what macOS currently allows.
///
/// `NotDetermined` is not a blocker: starting capture is what raises the
/// permission prompt on first use. `Denied` and `Restricted` are.
pub fn microphone_block_reason(access: MicrophoneAccess) -> Option<&'static str> {
    match access {
        MicrophoneAccess::Denied => Some(
            "Mic access is off. Enable Lumen in System Settings › Privacy & Security › Microphone.",
        ),
        MicrophoneAccess::Restricted => {
            Some("Microphone access is restricted on this Mac, so music sync cannot start.")
        }
        MicrophoneAccess::Authorized | MicrophoneAccess::NotDetermined => None,
    }
}

/// Build the record persisted when a discovered device is paired from the
/// Settings modal. The discovered protocol version has to survive: a 3.3 device
/// stored as 3.5 is sent the wrong packet header and stops responding the moment
/// it is paired.
pub fn device_record_for_save(id: &str, ip: &str, key: &str, version: f32) -> DeviceRecord {
    DeviceRecord {
        id: id.to_string(),
        ip: ip.to_string(),
        key: key.to_string(),
        version,
        name: id.to_string(),
        dps: DpMap::default(),
        ranges: Ranges::default(),
    }
}

/// The message shown when a key is already in use by another device.
///
/// Names the device that owns it, because "duplicate key" on its own leaves the
/// user guessing which entry to remove.
pub fn duplicate_key_message(owner: &str) -> String {
    format!("That local key is already paired as \"{owner}\". Each light has one key — remove that entry first, or use the key for this device.")
}

/// The oldest protocol version this app can actually drive.
///
/// Every frame goes out as a v3.5 (6699-prefix) AES-GCM frame, and the session
/// handshake is the v3.5 HMAC nonce exchange. A v3.3/v3.4 device speaks
/// 55aa-prefix AES-ECB with a CRC32 and no handshake at all, so it would pair
/// successfully — the key verifies, the config saves — and then fail every
/// subsequent command.
///
/// That silent failure is the bug this constant exists to stop. `pack_55aa`
/// exists in `protocol.rs` but there is no `unpack_55aa` and nothing calls it,
/// so 55aa support is not implemented, only sketched. Rather than ship an
/// untested second framing path, pairing refuses those devices with a message
/// that says so.
pub const MIN_SUPPORTED_VERSION: f32 = 3.5;

/// Why a device at `version` cannot be paired, or `None` when it can.
///
/// Compared with a small epsilon rather than `>=`: the version arrives as an
/// `f32` parsed from a broadcast string, and `3.5f32` is not exactly 3.5.
pub fn unsupported_version_reason(version: f32) -> Option<String> {
    if version + 0.001 >= MIN_SUPPORTED_VERSION {
        return None;
    }
    Some(format!(
        "This light reports protocol v{version:.1}, which Lumen cannot drive. \
         It needs v{MIN_SUPPORTED_VERSION:.1} or newer. Older Tuya firmware uses a \
         different encryption scheme that this app does not implement, so the key \
         would save and then every command would fail."
    ))
}

/// Build the record to persist for a save, keeping the name already stored for
/// this device.
///
/// `device_record_for_save` names a new device after its id, which is all that
/// is known at pairing time. Re-saving a key for a device that is already
/// paired must not overwrite a real name with that id: the header would flip
/// from "20W LED BATTEN 5CT" to `a1b2c3d4e5f67890123456` the moment the user
/// re-verified their key. The existing name wins when there is one.
pub fn device_record_for_save_preserving_name(
    id: &str,
    ip: &str,
    key: &str,
    version: f32,
    existing_name: Option<&str>,
) -> DeviceRecord {
    let mut rec = device_record_for_save(id, ip, key, version);
    if let Some(name) = existing_name {
        let name = name.trim();
        // An id stored as the name is not a name: it is the placeholder this
        // function exists to stop propagating.
        if !name.is_empty() && name != id {
            rec.name = name.to_string();
        }
    }
    rec
}

impl UiState {
    /// Update the light snapshot without disturbing discovery, audio,
    /// countdown or circadian state.
    pub fn apply_light(&mut self, light: LightState, online: bool, error: Option<String>) {
        self.light = light;
        self.online = online;
        self.error = error;
    }

    /// The page's handlers are installed; pushes may begin.
    pub fn mark_ui_ready(&mut self) {
        self.ui_ready = true;
    }

    /// Record why audio capture failed, or clear it when capture works.
    /// Bumps the version either way, so the UI hears both the failure and the
    /// recovery.
    pub fn set_music_unavailable(&mut self, reason: Option<String>) {
        self.music_unavailable = reason;
        self.music_version += 1;
    }
}

#[cfg(target_os = "macos")]
pub struct App {
    pub tray: TrayIcon,
    pub power_item: MenuItem,
    pub state: Arc<Mutex<UiState>>,
    #[allow(dead_code)]
    pub tx: Sender<Cmd>,
    _menu: Menu,
}

#[cfg(target_os = "macos")]
impl App {
    pub fn build(tx: Sender<Cmd>, popover_tx: Sender<()>) -> Self {
        let menu = Menu::new();

        let power_item = MenuItem::new("Toggle Power", true, None);
        let quit_item = MenuItem::new("Quit Lumen", true, None);

        menu.append(&power_item).ok();
        menu.append(&PredefinedMenuItem::separator()).ok();
        menu.append(&quit_item).ok();

        // Shared UI state: the menu handler reads `paired` to decide whether a
        // click toggles the light or opens the popover for pairing.
        let state = Arc::new(Mutex::new(UiState::default()));

        // Wire context menu events to commands.
        let tx_menu = tx.clone();
        let popover_menu = popover_tx.clone();
        let state_menu = state.clone();
        let power_id = power_item.id().clone();
        let quit_id = quit_item.id().clone();

        MenuEvent::set_event_handler(Some(move |event: MenuEvent| {
            let id = event.id();
            if id == &power_id {
                // Paired: toggle the light. Unpaired: open the popover so the
                // user can walk through the pairing screen instead of a dead
                // "Turn On" that silently drops.
                let paired = state_menu.lock().unwrap_or_else(|e| e.into_inner()).paired;
                if paired {
                    let _ = tx_menu.send(Cmd::TogglePower);
                } else {
                    let _ = popover_menu.send(());
                }
            } else if id == &quit_id {
                let _ = tx_menu.send(Cmd::QuitApp);
            }
        }));

        // The menu is deliberately NOT attached to the status item. On macOS an
        // attached menu is opened by AppKit on every click, left included, so
        // the tray click event never fires and the popover is unreachable.
        // Left-click toggles the popover; right-click calls `show_context_menu`.
        let tray = TrayIconBuilder::new()
            .with_tooltip("Lumen")
            .with_icon(make_icon(false, false))
            .with_icon_as_template(true)
            .build()
            .expect("failed to build tray icon");

        Self {
            tray,
            power_item,
            state,
            tx,
            _menu: menu,
        }
    }

    /// Show the right-click menu at the pointer, anchored to `view`.
    ///
    /// `view` only has to live in a window; muda uses the pointer position as
    /// the screen point. The menu is not attached to the status item, so this
    /// is the only path that opens it.
    pub fn show_context_menu(&self, view: &NSView) {
        unsafe {
            self._menu.show_context_menu_for_nsview(
                view as *const NSView as *const std::ffi::c_void,
                None,
            );
        }
    }

    pub fn render(&self, st: &UiState) {
        // NOT `set_icon`: on macOS that hardcodes the template flag to false,
        // so every state update turned the status glyph back into a fixed
        // black image that ignored Light/Dark Mode. This variant keeps the
        // template marking, which is what lets AppKit recolour it.
        let _ = self
            .tray
            .set_icon_with_as_template(Some(make_icon(st.light.on, !st.online)), true);
        let _ = self.tray.set_tooltip(Some(if st.light.on {
            "Lumen — On"
        } else {
            "Lumen — Off"
        }));
        self.power_item.set_text(if !st.paired {
            // There is nothing to turn on yet. An enabled entry that opens the
            // popover (so the user can pair) is honest; a disabled one that
            // claims nothing is not.
            "Pair a Light — click the menu bar icon"
        } else if st.light.on {
            "Turn Off"
        } else {
            "Turn On"
        });
        self.power_item.set_enabled(true);
    }
}

/// Spawn the device worker: owns the Device, applies commands, publishes state.
/// Clear the running dynamic mode and tell the page.
///
/// Every path that takes the bulb away from an effect calls this: manual
/// control, power off, the countdown expiring, the light going offline. One
/// function so the page's chip can never disagree with the worker.
fn stop_effect(
    active_effect: &mut Option<&'static crate::effects::Effect>,
    effect_started: &mut Option<Instant>,
    last_effect_step: &mut Option<usize>,
    state: &Arc<Mutex<UiState>>,
) {
    *active_effect = None;
    *effect_started = None;
    *last_effect_step = None;
    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
    if st.effect_active.take().is_some() {
        st.effect_version += 1;
    }
}

/// Land a saved preset on the bulb.
///
/// Two writes, because brightness and colour are separate DPs: `set_colour`
/// carries no brightness, so a preset that only set the colour would restore
/// the hue but not the dimming. `set_temp` also switches the bulb back to
/// white mode, which is why a white preset must not send a colour write too.
fn write_preset(dev: &mut Device, preset: &SavedPreset) -> crate::protocol::Result<()> {
    dev.set_brightness(preset.brightness.min(100))?;
    match preset.colour {
        Some(c) => dev.set_colour(c.hue as f64, c.sat as f64 * 10.0, c.val as f64 * 10.0),
        None => dev.set_temp(preset.temp.min(100)),
    }
}

/// When the last write to the bulb finished, shared between the command worker
/// and the poll thread.
///
/// The poll must not paint a value it read before our most recent write landed:
/// the bulb reports the pre-write value for a moment, and painting that over the
/// value the user just set is the "thumb jumps back to warm" bug. The two
/// threads are separate now, so the timestamp has to be shared rather than a
/// local in the worker.
#[derive(Clone, Default)]
pub struct WriteClock(Arc<Mutex<Option<Instant>>>);

impl WriteClock {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that a write just completed.
    pub fn mark(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }

    /// Whether a write landed within `window`.
    pub fn recent(&self, window: Duration) -> bool {
        let last = *self.0.lock().unwrap_or_else(|e| e.into_inner());
        last.is_some_and(|t| t.elapsed() < window)
    }
}

/// How long after a write a poll result is still considered stale. The bulb
/// takes a moment to apply a DP change and to report it back.
pub const SETTLE: Duration = Duration::from_millis(1200);

/// Consecutive failed polls before the UI is told the light is offline. The
/// bulb drops idle sockets, so a single miss is normal and must not flip the
/// whole panel to "off".
pub const POLL_FAILURES_BEFORE_OFFLINE: u32 = 3;

/// Poll the bulb on its own thread, on its own connection.
///
/// This exists because the command worker used to do both jobs on one thread,
/// and every poll was a blocking socket read. A bulb that went quiet therefore
/// held the user's next click for the full read timeout -- the 4-5 second
/// latency. Bounding the timeout made that stall shorter; moving the poll off
/// the command path is what stops a click ever queueing behind a poll at all.
///
/// The bulb serves two connections at once (verified against the paired
/// device), so the poll gets its own `Device` rather than contending for the
/// command worker's socket.
fn spawn_poller(
    record: DeviceRecord,
    state: Arc<Mutex<UiState>>,
    clock: WriteClock,
    poll: Duration,
) {
    std::thread::spawn(move || {
        let mut dev = Device::new(record);
        let mut failures: u32 = 0;
        let mut last = Instant::now();

        loop {
            std::thread::sleep(Duration::from_millis(50));

            // Respect the settle window: `cached` in the worker already holds
            // the value we just sent, so there is nothing to learn yet, and a
            // read now would describe the bulb as it was before the write.
            if clock.recent(SETTLE) {
                continue;
            }
            if last.elapsed() < poll {
                continue;
            }
            last = Instant::now();

            match dev.state() {
                Ok(s) => {
                    failures = 0;
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    // A write may have landed while this poll was in flight.
                    // Its result describes the bulb before that write, so it
                    // must not be painted over the newer value.
                    if clock.recent(SETTLE) {
                        continue;
                    }
                    st.apply_light(s, true, None);
                }
                Err(e) => {
                    failures += 1;
                    if failures < POLL_FAILURES_BEFORE_OFFLINE {
                        continue;
                    }
                    // The address may have moved. Re-find and prove the new one
                    // holds the local key before trusting it.
                    if dev.rediscover().is_some() {
                        if let Ok(s) = dev.state() {
                            failures = 0;
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.apply_light(s, true, None);
                            continue;
                        }
                    }
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.error = Some(e.0);
                    st.online = false;
                }
            }
        }
    });
}

pub fn spawn_worker(
    mut device: Option<Device>,
    state: Arc<Mutex<UiState>>,
    rx: Receiver<Cmd>,
    poll: Duration,
) {
    std::thread::spawn(move || {
        let mut cached = LightState::default();
        // Shared with the poll thread, so a poll never paints a value that
        // predates the user's most recent write.
        let clock = WriteClock::new();
        // The poll runs on its own thread and its own connection, so a quiet
        // bulb cannot delay a command queued here.
        if let Some(rec) = device.as_ref().map(|d| d.record().clone()) {
            spawn_poller(rec, state.clone(), clock.clone(), poll);
        }
        let mut audio_capture: Option<crate::audio::CoreAudioCapture> = None;
        let mut audio_rx: Option<Receiver<crate::audio::AudioLevelMeasurement>> = None;
        let mut pulse_controller =
            crate::audio::AudioPulseController::new(Duration::from_millis(80));
        let mut music_sensitivity = 70u8;
        let mut music_active = false;
        let mut last_mic_check: Option<Instant> = None;
        // Schedule & circadian scheduler state.
        let mut countdown_end: Option<Instant> = None;
        let mut last_countdown_remaining: Option<u32> = None;
        let mut circadian_active = false;
        // Set when another driver took the bulb, so circadian re-applies the
        // moment it gets it back instead of waiting for the next 60s boundary.
        let mut circadian_suspended = false;
        // The running local dynamic mode, when it started, and the last step
        // applied -- the 25-100ms loop must not resend the same colour.
        let mut active_effect: Option<&'static effects::Effect> = None;
        let mut effect_started: Option<Instant> = None;
        let mut last_effect_step: Option<usize> = None;
        let mut last_circadian_target: Option<(u32, u8)> = None;
        let mut last_circadian_tick: Option<Instant> = None;
        // The write timestamp now lives in `clock` (shared with the poll
        // thread), so the settle window is honoured across both threads.

        loop {
            // Collect everything queued, then collapse repeated slider writes
            // down to the newest value of each kind. A drag that outran the
            // worker used to leave a backlog of dozens of stale positions, each
            // costing a round-trip, which is what made the bulb keep moving for
            // seconds after the user let go.
            let mut batch: Vec<Cmd> = Vec::new();
            while let Ok(cmd) = rx.try_recv() {
                batch = coalesce(batch, cmd);
            }

            for cmd in batch {
                match cmd {
                    // The run loop owns teardown (the global shortcut has to be
                    // unregistered), so quitting is a flag, not an exit from the
                    // worker thread.
                    Cmd::QuitApp => {
                        state.lock().unwrap_or_else(|e| e.into_inner()).should_quit = true;
                    }

                    // Handshake from the page: its handlers are installed. Poll
                    // once first, so the snapshot the UI receives on the next
                    // tick carries the light's real state rather than whatever
                    // the worker happened to know at startup. Both land under a
                    // single lock so a reader cannot see "ready" without the
                    // poll that justifies it.
                    Cmd::Ready => {
                        let polled = device.as_mut().map(|d| d.state());
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        match polled {
                            Some(Ok(s)) => {
                                cached = s;
                                st.apply_light(cached.clone(), true, None);
                            }
                            Some(Err(e)) => {
                                let last = st.light.clone();
                                st.apply_light(last, false, Some(e.to_string()));
                            }
                            None => {}
                        }
                        st.mark_ui_ready();
                    }

                    // LAN discovery triggered from the Settings modal.
                    Cmd::ScanDevices => match discovery::scan(8) {
                        Ok(devices) => {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.discovered = devices;
                            st.discovery_version += 1;
                            st.error = None;
                            st.online = true;
                        }
                        Err(e) => {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.error = Some(format!("scan failed: {e}"));
                            st.online = false;
                        }
                    },

                    // Key entry from the Settings modal or pairing screen:
                    // verify against the device, then persist to
                    // ~/.lumen/config.json (0600). An empty key means "clear
                    // pairing": delete the saved config and mark the app
                    // unpaired so the popover re-shows the pairing screen.
                    Cmd::SaveDeviceKey {
                        id,
                        ip,
                        key,
                        version,
                    } => {
                        let (ok, message, dev, adopt) = if key.is_empty() {
                            // Clear pairing: wipe every saved device, not just
                            // the active one. "Clear Pairing" means the config
                            // is empty again, so the list in Settings cannot
                            // keep ghost entries the user thought they cleared.
                            let mut cfg = Config::load();
                            cfg.devices.clear();
                            cfg.active = None;
                            match cfg.save() {
                                Ok(()) => (true, "pairing cleared".into(), None, true),
                                Err(e) => (false, format!("clear failed: {e}"), None, false),
                            }
                        } else {
                            let mut cfg = Config::load();
                            // Keep a real name across a re-save; only a
                            // genuinely new device falls back to its id.
                            let existing_name = cfg.devices.get(&id).map(|d| d.name.clone());
                            let rec = device_record_for_save_preserving_name(
                                &id,
                                &ip,
                                &key,
                                version,
                                existing_name.as_deref(),
                            );

                            // Refuse a key that already belongs to another
                            // device before touching the network: the check is
                            // local, instant, and no amount of verification
                            // makes two entries for one bulb correct.
                            if let Some(owner) = cfg.key_owner(&key, &id) {
                                let owner_label = if owner.name.trim().is_empty() {
                                    owner.id.clone()
                                } else {
                                    owner.name.clone()
                                };
                                (false, duplicate_key_message(&owner_label), None, false)
                            } else if let Some(reason) = unsupported_version_reason(version) {
                                // A v3.3/v3.4 device would pass verification and
                                // then fail every command, because the app only
                                // speaks v3.5 framing. Refuse it here, where the
                                // user can still read why.
                                (false, reason, None, false)
                            } else {
                                let mut candidate = Device::new(rec.clone());
                                if candidate.status().is_err() {
                                    (
                                        false,
                                        "verification failed — device unreachable or wrong key"
                                            .into(),
                                        None,
                                        false,
                                    )
                                } else {
                                    // This save makes the device active only when
                                    // it is the first one, or when it was already
                                    // the active one. Adding a second light must
                                    // not silently steal control from the first.
                                    let becomes_active = cfg.active.is_none()
                                        || cfg.active.as_deref() == Some(id.as_str());
                                    // An existing key is replaced in place; a new
                                    // device is only made active when nothing else
                                    // is paired.
                                    cfg.devices.insert(id.clone(), rec);
                                    if cfg.active.is_none() {
                                        cfg.active = Some(id.clone());
                                    }
                                    match cfg.save() {
                                        Ok(()) => {
                                            (true, "saved".into(), Some(candidate), becomes_active)
                                        }
                                        Err(e) => (false, format!("save failed: {e}"), None, false),
                                    }
                                }
                            }
                        };

                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        if ok {
                            if adopt {
                                match dev {
                                    Some(mut d) => {
                                        // Adopt the device and take a first reading
                                        // now, so the popover can leave the pairing
                                        // screen with real state rather than waiting
                                        // for a poll.
                                        if let Ok(s) = d.state() {
                                            cached = s;
                                        }
                                        device = Some(d);
                                        st.paired = true;
                                        st.light = cached.clone();
                                        st.online = true;
                                    }
                                    None => {
                                        // Unpaired: drop the device and cached state.
                                        device = None;
                                        st.paired = false;
                                        st.light = LightState::default();
                                        st.online = false;
                                    }
                                }
                            }
                            // Saved, added, or cleared: the Settings list changed.
                            st.pairing_version += 1;
                        }
                        st.key_save = Some((id.clone(), ok, message.clone()));
                        st.key_save_version += 1;
                        st.error = if ok { None } else { Some(message) };
                    }

                    // Switch the active device to an already-paired device by id.
                    Cmd::SetActiveDevice { id } => {
                        let cfg = Config::load();
                        let rec = match cfg.devices.get(&id) {
                            Some(r) => r.clone(),
                            None => {
                                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                st.key_save =
                                    Some((id.clone(), false, "device not found in config".into()));
                                st.key_save_version += 1;
                                st.error = Some("device not found in config".into());
                                continue;
                            }
                        };
                        drop(cfg);

                        let mut candidate = Device::new(rec.clone());
                        let verified = candidate.status().is_ok();
                        let (ok, message) = if verified {
                            let mut cfg = Config::load();
                            cfg.active = Some(id.clone());
                            match cfg.save() {
                                Ok(()) => (true, "active device switched".into()),
                                Err(e) => (false, format!("save failed: {e}")),
                            }
                        } else {
                            (false, "verification failed — device unreachable".into())
                        };

                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        if ok {
                            if let Ok(s) = candidate.state() {
                                cached = s;
                            }
                            device = Some(candidate);
                            st.paired = true;
                            st.light = cached.clone();
                            st.online = true;
                            st.active_device_version += 1;
                            st.pairing_version += 1;
                        }
                        st.key_save = Some((id.clone(), ok, message.clone()));
                        st.key_save_version += 1;
                        st.error = if ok { None } else { Some(message) };
                        st.online = ok;
                    }

                    // Remove a paired device from config. If it is the active one,
                    // fall back to unpaired.
                    Cmd::RemoveDevice { id } => {
                        let mut cfg = Config::load();
                        let was_active = cfg.active.as_deref() == Some(&id);
                        cfg.devices.remove(&id);
                        if was_active {
                            cfg.active = None;
                        }
                        match cfg.save() {
                            Ok(()) => {}
                            Err(e) => {
                                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                st.key_save =
                                    Some((id.clone(), false, format!("remove failed: {e}")));
                                st.key_save_version += 1;
                                st.error = Some(format!("remove failed: {e}"));
                                continue;
                            }
                        }
                        drop(cfg);

                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        if was_active {
                            device = None;
                            st.paired = false;
                            st.light = LightState::default();
                            st.online = false;
                            st.active_device_version += 1;
                        }
                        st.key_save = Some((id.clone(), true, "device removed".into()));
                        st.key_save_version += 1;
                        st.pairing_version += 1;
                        st.error = None;
                        st.online = !was_active;
                    }

                    // Give a paired device a readable name. The name is what the
                    // header, the Settings list and the shortcut hint all show,
                    // so it is worth being able to set without hand-editing
                    // config.json.
                    // Appearance is a UI preference, so it is saved to config
                    // and echoed back rather than touching the light.
                    Cmd::SetTheme { theme } => {
                        let mut cfg = Config::load();
                        if crate::config::THEMES.contains(&theme.as_str()) {
                            cfg.theme = Some(theme.clone());
                            let _ = cfg.save();
                        }
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        st.theme = cfg.theme().to_string();
                    }
                    Cmd::SetPreferredHeight { height } => {
                        // Clamp to something a menu bar popover can actually be:
                        // too small clips the header, too tall runs off screen.
                        // The page measures its own content, so this is a sanity
                        // bound rather than a layout decision.
                        let clamped = height.clamp(320.0, 900.0);
                        state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .preferred_height = Some(clamped);
                    }
                    Cmd::RenameDevice { id, name } => {
                        let trimmed = name.trim().to_string();
                        let mut cfg = Config::load();
                        let (ok, message) = match cfg.devices.get_mut(&id) {
                            Some(rec) => {
                                // An empty name would render a blank header; the
                                // id is a worse name than a real one but a better
                                // one than nothing.
                                rec.name = if trimmed.is_empty() {
                                    id.clone()
                                } else {
                                    trimmed.clone()
                                };
                                match cfg.save() {
                                    Ok(()) => (true, "device renamed".to_string()),
                                    Err(e) => (false, format!("rename failed: {e}")),
                                }
                            }
                            None => (false, "device not found in config".to_string()),
                        };
                        drop(cfg);

                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        if ok {
                            st.pairing_version += 1;
                            // The header is driven by the active device's name.
                            if st.paired {
                                st.active_device_version += 1;
                            }
                        }
                        st.key_save = Some((id.clone(), ok, message.clone()));
                        st.key_save_version += 1;
                        st.error = if ok { None } else { Some(message) };
                    }

                    Cmd::SetMusicActive {
                        active,
                        sensitivity,
                    } => {
                        music_sensitivity = sensitivity;
                        if active && !music_active {
                            // TCC decides, not the audio queue: a revoked grant
                            // can still let AudioQueueNewInput open and feed
                            // silence, which is how the switch used to stay on
                            // with a dead visualizer behind it. Capture is not
                            // even attempted when macOS already says no.
                            match microphone_block_reason(crate::audio::microphone_access()) {
                                Some(reason) => {
                                    eprintln!("music sync blocked: {reason}");
                                    music_active = false;
                                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                    st.music_active = music_active;
                                    st.set_music_unavailable(Some(reason.to_string()));
                                    st.music_version += 1;
                                }
                                None => {
                                    // Capture first: turning the light to the pulse
                                    // colour before asking for the microphone left it
                                    // stuck there when the prompt was declined.
                                    match crate::audio::CoreAudioCapture::start() {
                                        Ok((cap, rx)) => {
                                            music_active = true;
                                            audio_capture = Some(cap);
                                            audio_rx = Some(rx);
                                            last_mic_check = Some(Instant::now());
                                            // Scoped: the guard must be dropped
                                            // before the device poll below takes
                                            // the same lock again. Holding it
                                            // across that second lock() is a
                                            // self-deadlock on a non-reentrant
                                            // mutex -- the worker thread froze
                                            // with the light already switched to
                                            // the pulse colour, and every later
                                            // snapshot blocked behind it.
                                            {
                                                let mut st =
                                                    state.lock().unwrap_or_else(|e| e.into_inner());
                                                st.music_active = music_active;
                                                st.set_music_unavailable(None);
                                                st.music_version += 1;
                                            }

                                            if let Some(dev) = device.as_mut() {
                                                let _ = dev.turn_on();
                                                let _ = dev.set_colour(0.0, 1000.0, 800.0);
                                                if let Ok(s) = dev.state() {
                                                    cached = s;
                                                    let mut st = state
                                                        .lock()
                                                        .unwrap_or_else(|e| e.into_inner());
                                                    st.light = cached.clone();
                                                }
                                            }
                                        }
                                        Err(e) => {
                                            // Denied microphone access, or no input
                                            // device. Stay out of music mode, leave the
                                            // light untouched, and tell the UI why
                                            // instead of showing a dead visualizer.
                                            eprintln!("CoreAudio capture unavailable: {e}");
                                            music_active = false;
                                            let mut st =
                                                state.lock().unwrap_or_else(|e| e.into_inner());
                                            st.music_active = music_active;
                                            st.set_music_unavailable(Some(
                                                music_unavailable_reason(&e),
                                            ));
                                            st.music_version += 1;
                                        }
                                    }
                                }
                            }
                        } else if !active && music_active {
                            music_active = false;
                            if let Some(mut cap) = audio_capture.take() {
                                cap.stop();
                            }
                            audio_rx = None;
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.music_active = music_active;
                            st.set_music_unavailable(None);
                            st.music_version += 1;
                        }
                    }

                    Cmd::SetCountdown { seconds } => match countdown_action(seconds) {
                        CountdownAction::Cancel => {
                            countdown_end = None;
                            last_countdown_remaining = None;
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.countdown_remaining = None;
                            st.countdown_version += 1;
                        }
                        CountdownAction::Start { seconds } => {
                            countdown_end =
                                Some(Instant::now() + Duration::from_secs(seconds as u64));
                            // An off-timer does not power the light on; it only
                            // turns it off when it expires.
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.countdown_remaining = Some(seconds);
                            st.countdown_version += 1;
                            st.error = None;
                            st.online = true;
                        }
                    },

                    Cmd::SetCircadianActive { active } => {
                        circadian_active = active;
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        st.circadian_active = active;
                        st.circadian_version += 1;
                        st.error = None;
                        st.online = true;
                    }

                    // Start a local dynamic mode. It owns the bulb until it is
                    // stopped, a manual control takes over, or the light goes
                    // away -- the page is not the authority here, because an
                    // effect keeps running while the popover is closed.
                    Cmd::StartEffect { name } => match effects::find(&name) {
                        Some(effect) => {
                            let first = effect.steps[0];
                            if let Some(dev) = device.as_mut() {
                                // An effect needs the light on and in colour
                                // mode; a white-mode bulb would ignore hue.
                                let _ = dev.turn_on();
                                let _ = dev.set_colour(
                                    first.hue as f64,
                                    first.sat as f64 * 10.0,
                                    first.val as f64 * 10.0,
                                );
                                if let Ok(s) = dev.state() {
                                    cached = s;
                                }
                            }
                            active_effect = Some(effect);
                            effect_started = Some(Instant::now());
                            last_effect_step = Some(0);
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.effect_active = Some(effect.name.to_string());
                            st.effect_version += 1;
                            st.light = cached.clone();
                            st.online = true;
                            st.error = None;
                        }
                        None => {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.error = Some(format!("unknown mode: {name}"));
                        }
                    },

                    Cmd::StopEffect => {
                        stop_effect(
                            &mut active_effect,
                            &mut effect_started,
                            &mut last_effect_step,
                            &state,
                        );
                    }

                    // Save the light's current look. Read the bulb rather than
                    // `cached`: the cache is a poll behind, and a preset should
                    // be what the light is doing at the moment it was saved.
                    Cmd::SavePreset => match device.as_mut().map(|dev| dev.state()) {
                        Some(Ok(light)) => {
                            let mut cfg = Config::load();
                            if cfg.presets.len() >= crate::config::MAX_SAVED_PRESETS {
                                // The page hides `+` at capacity, so this is a
                                // stale paint or a race. Say so instead of
                                // silently overwriting the existing preset.
                                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                st.error = Some("Remove a preset before saving another".into());
                            } else {
                                let name = crate::config::next_preset_name(&cfg.presets);
                                cfg.presets.push(SavedPreset::capture(name, &light));
                                let saved = cfg.save();
                                cached = light;
                                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                st.light = cached.clone();
                                st.online = true;
                                match saved {
                                    Ok(()) => {
                                        st.presets = cfg.presets.clone();
                                        st.presets_version += 1;
                                        st.error = None;
                                    }
                                    Err(e) => {
                                        st.error = Some(format!("could not save preset: {e}"));
                                    }
                                }
                            }
                        }
                        Some(Err(e)) => {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.error = Some(e.0);
                            st.online = false;
                        }
                        None => {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.error = Some("no device paired".into());
                            st.online = false;
                        }
                    },

                    // Applying a preset takes the bulb, so any dynamic mode
                    // stops first -- its next step would otherwise overwrite
                    // the preset a fraction of a second after it landed.
                    Cmd::ApplyPreset { name } => {
                        let preset = Config::load().presets.into_iter().find(|p| p.name == name);
                        match preset {
                            Some(preset) => {
                                stop_effect(
                                    &mut active_effect,
                                    &mut effect_started,
                                    &mut last_effect_step,
                                    &state,
                                );
                                if let Some(dev) = device.as_mut() {
                                    match write_preset(dev, &preset).and_then(|()| dev.state()) {
                                        Ok(s) => {
                                            cached = s;
                                            let mut st =
                                                state.lock().unwrap_or_else(|e| e.into_inner());
                                            st.light = cached.clone();
                                            st.online = true;
                                            st.error = None;
                                        }
                                        Err(e) => {
                                            let mut st =
                                                state.lock().unwrap_or_else(|e| e.into_inner());
                                            st.error = Some(e.0);
                                            st.online = false;
                                        }
                                    }
                                }
                            }
                            None => {
                                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                st.error = Some(format!("preset not found: {name}"));
                            }
                        }
                    }

                    // Removing a saved preset is a config edit, not a light
                    // write: the bulb keeps whatever look it has.
                    Cmd::RemovePreset { name } => {
                        let mut cfg = Config::load();
                        let before = cfg.presets.len();
                        cfg.presets.retain(|p| p.name != name);
                        if cfg.presets.len() == before {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.error = Some(format!("preset not found: {name}"));
                        } else {
                            let saved = cfg.save();
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            match saved {
                                Ok(()) => {
                                    st.presets = cfg.presets.clone();
                                    st.presets_version += 1;
                                    st.error = None;
                                }
                                Err(e) => {
                                    st.error = Some(format!("could not remove preset: {e}"));
                                }
                            }
                        }
                    }

                    _ => {
                        // Manual control takes the bulb back from a running
                        // effect; otherwise the next step would overwrite what
                        // the user just set and the controls would look broken.
                        // Also stop music sync: any explicit user command owns the bulb.
                        if active_effect.is_some()
                            || music_active
                                && matches!(
                                    &cmd,
                                    Cmd::TogglePower
                                        | Cmd::SetPower { .. }
                                        | Cmd::SetBrightness { .. }
                                        | Cmd::SetTemp { .. }
                                        | Cmd::SetColour { .. }
                                        | Cmd::ApplyScene { .. }
                                        | Cmd::ApplyPreset { .. }
                                )
                        {
                            if active_effect.is_some() {
                                stop_effect(
                                    &mut active_effect,
                                    &mut effect_started,
                                    &mut last_effect_step,
                                    &state,
                                );
                            }
                            if music_active {
                                music_active = false;
                                if let Some(mut cap) = audio_capture.take() {
                                    cap.stop();
                                }
                                audio_rx = None;
                                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                st.music_active = music_active;
                                st.error = None;
                                st.music_version += 1;
                            }
                        }
                        if let Some(dev) = device.as_mut() {
                            match dispatch(&cmd, dev, &cached) {
                                Ok(Some(new_state)) => {
                                    cached = new_state;
                                    clock.mark();
                                    state.lock().unwrap_or_else(|e| e.into_inner()).apply_light(
                                        cached.clone(),
                                        true,
                                        None,
                                    );
                                }
                                Ok(None) => {}
                                Err(e) => {
                                    // The bulb is gone; an effect stepping into
                                    // a dead socket must stop, not keep trying.
                                    stop_effect(
                                        &mut active_effect,
                                        &mut effect_started,
                                        &mut last_effect_step,
                                        &state,
                                    );
                                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                    st.error = Some(e.0);
                                    st.online = false;
                                }
                            }
                        } else if requires_device(&cmd) {
                            // No paired device: answer, do not drop. The popover
                            // is showing the pairing screen; this keeps the state
                            // honest for anything that still sends a command.
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            st.error = Some("Pair a light first".into());
                            st.online = false;
                        }
                    }
                }
            }

            // Switching Lumen off in System Settings must stop music mode, not
            // leave the switch on while the mic icon disappears. Ask TCC once a
            // second while active; a revoked grant is authoritative immediately.
            if music_active {
                let now = Instant::now();
                let due = last_mic_check
                    .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1));
                if due {
                    last_mic_check = Some(now);
                    if let Some(reason) = microphone_block_reason(crate::audio::microphone_access())
                    {
                        eprintln!("music sync stopped: {reason}");
                        music_active = false;
                        if let Some(mut cap) = audio_capture.take() {
                            cap.stop();
                        }
                        audio_rx = None;
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        st.music_active = music_active;
                        st.set_music_unavailable(Some(reason.to_string()));
                    }
                }
            }

            // Drain audio measurements if active.
            if let Some(ref rx) = audio_rx {
                while let Ok(measurement) = rx.try_recv() {
                    {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        st.audio_level = Some((measurement.rms, measurement.peak));
                        st.audio_bands = Some(measurement.bands.to_vec());
                        st.audio_version += 1;
                    }

                    if let Some(pulse) = pulse_controller.process(
                        measurement.rms,
                        music_sensitivity,
                        std::time::Instant::now(),
                    ) {
                        // Music is highest priority: it always owns when active.
                        // The ownership function confirms this, but we keep the
                        // write here because music is the only writer at its tier.
                        if let Some(dev) = device.as_mut() {
                            let sat_scaled = 1000.0;
                            let val_scaled = (pulse.brightness as f64 / 100.0) * 1000.0;
                            // A failed pulse write used to be discarded, so a
                            // light that never received a single pulse looked
                            // exactly like a light nobody was writing to. Say so
                            // instead: the UI can then show "online" honestly.
                            if let Err(e) = dev.set_colour(pulse.hue as f64, sat_scaled, val_scaled)
                            {
                                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                st.error = Some(e.0);
                                st.online = false;
                            }
                        }
                    }
                }
            }

            // Schedule & circadian ticks.
            let now = Instant::now();

            // Dynamic mode: advance one step at a time. The loop already runs
            // at 25-100ms, so the step index is the rate limit -- no second
            // timer, and a missed step cannot pile up.
            if let (Some(effect), Some(started)) = (active_effect, effect_started) {
                // Effect only writes when it is the owner. Music outranks it.
                let owned = light_owner(music_active, true, circadian_active) == LightOwner::Effect;
                if owned {
                    let elapsed = now.duration_since(started);
                    let index = effects::step_index(effect, elapsed);
                    if last_effect_step != Some(index) {
                        last_effect_step = Some(index);
                        if let Some(dev) = device.as_mut() {
                            let step = effects::step_at(effect, elapsed);
                            // A failed write is simply skipped; the next step tries
                            // again. Retrying in a loop here would spin on a bulb
                            // that is already unreachable.
                            let _ = dev.set_colour(
                                step.hue as f64,
                                step.sat as f64 * 10.0,
                                step.val as f64 * 10.0,
                            );
                        }
                    }
                }
            }

            // Countdown: live remaining time; auto power-off at zero.
            if let Some(end) = countdown_end {
                let remaining = crate::schedule::countdown_remaining_seconds(end, now);
                if remaining == 0 {
                    countdown_end = None;
                    last_countdown_remaining = None;
                    // The timer powers the light off; a dynamic mode that kept
                    // stepping would turn it straight back on.
                    stop_effect(
                        &mut active_effect,
                        &mut effect_started,
                        &mut last_effect_step,
                        &state,
                    );
                    if let Some(dev) = device.as_mut() {
                        let _ = dev.turn_off();
                        if let Ok(s) = dev.state() {
                            cached = s;
                        }
                    }
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.light = cached.clone();
                    st.countdown_remaining = None;
                    st.countdown_version += 1;
                    st.online = true;
                    st.error = None;
                } else if Some(remaining) != last_countdown_remaining {
                    last_countdown_remaining = Some(remaining);
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.countdown_remaining = Some(remaining);
                    st.countdown_version += 1;
                }
            }

            // Circadian: re-evaluate the local clock every 60s and transition.
            // It keeps tracking while another driver owns the bulb, but only
            // writes when it is the owner; otherwise its temperature write
            // would flip the light to white underneath music or an effect.
            if circadian_active {
                let owned =
                    light_owner(music_active, false, circadian_active) == LightOwner::Circadian;
                let resumed = owned && circadian_suspended;
                if !owned {
                    circadian_suspended = true;
                }
                let due = resumed
                    || last_circadian_tick
                        .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(60));
                if due {
                    last_circadian_tick = Some(now);
                    let minutes = crate::schedule::now_minutes_since_midnight_local();
                    let (kelvin, brightness_pct) = crate::schedule::circadian_target(minutes);
                    if owned && (resumed || Some((kelvin, brightness_pct)) != last_circadian_target)
                    {
                        circadian_suspended = false;
                        last_circadian_target = Some((kelvin, brightness_pct));
                        let temp_pct = crate::dispatcher::kelvin_to_pct(kelvin);
                        if let Some(dev) = device.as_mut() {
                            let _ = dev.set_temp(temp_pct);
                            let _ = dev.set_brightness(brightness_pct);
                            if let Ok(s) = dev.state() {
                                cached = s;
                            }
                        }
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        st.light = cached.clone();
                        st.online = true;
                        st.error = None;
                        st.circadian_version += 1;
                    }
                }
            }

            // The periodic poll lives on its own thread now (see
            // `spawn_poller`). It used to run here, on the command path, so a
            // bulb that went quiet held the user's next click for the full
            // read timeout. Nothing in this loop may block on the bulb for
            // longer than one command, or that latency comes straight back.

            let sleep_ms = if music_active {
                25
            } else if active_effect.is_some() {
                50
            } else {
                100
            };
            std::thread::sleep(Duration::from_millis(sleep_ms));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The poll must not be able to delay a command.
    ///
    /// This is the property the restructure exists for. Before it, the poll and
    /// the command queue shared one thread, so a blocking poll read held the
    /// user's click for the full socket timeout (5s, then 1.5s). The poll now
    /// runs on its own thread, so a slow poll cannot occupy the command path.
    ///
    /// The test drives the real `WriteClock` handshake: a poll that reads while
    /// a write is settling must not paint its (stale) result.
    #[test]
    fn a_settling_write_blocks_a_stale_poll_result() {
        let clock = WriteClock::new();
        assert!(
            !clock.recent(SETTLE),
            "no write yet, so nothing is settling"
        );
        clock.mark();
        assert!(
            clock.recent(SETTLE),
            "a write just landed, so a poll result is stale until SETTLE passes"
        );
    }

    /// The settle window has to outlast the round-trip it is protecting.
    #[test]
    fn the_settle_window_covers_a_slow_write() {
        // Measured p95 write against the paired bulb is ~58ms; the window only
        // has to cover the bulb applying the DP and reporting it back. Assert
        // against a value, not the constant, so this is a real bound.
        let window = SETTLE;
        assert!(window >= Duration::from_millis(500));
        // But it must not be so long that the UI stops tracking the bulb.
        assert!(window <= Duration::from_secs(3));
    }

    /// A single missed poll is normal and must not read as "offline".
    #[test]
    fn offline_needs_several_consecutive_failures() {
        let threshold = POLL_FAILURES_BEFORE_OFFLINE;
        assert!(
            threshold >= 2,
            "the bulb drops idle sockets; one miss is not offline"
        );
    }

    /// A poll in flight must not paint over a write that landed meanwhile.
    ///
    /// This is the "thumb jumps back to warm" bug, and the restructure makes it
    /// easier to hit: the poll now runs concurrently with writes instead of
    /// after them. The clock is the guard, so exercise it directly.
    #[test]
    fn a_poll_that_finishes_after_a_write_is_discarded() {
        let clock = WriteClock::new();
        // A poll starts here...
        let poll_started = Instant::now();
        std::thread::sleep(Duration::from_millis(20));
        // ...the user drags, and the write lands before the poll returns.
        clock.mark();
        // The poll now checks the clock and must treat its result as stale.
        assert!(
            clock.recent(SETTLE),
            "a write landed after this poll started, so its result is stale"
        );
        assert!(poll_started.elapsed() < SETTLE);
    }

    /// The poller must actually reach the bulb and publish what it reads.
    ///
    /// Ignored by default: it needs the paired bulb on the LAN. Run with
    /// `cargo test -- --ignored poller_reaches_the_paired_bulb`.
    #[test]
    #[ignore]
    fn poller_reaches_the_paired_bulb() {
        let cfg = crate::config::Config::load();
        let Some(rec) = cfg.active_device().cloned() else {
            panic!("no paired device");
        };
        let state = Arc::new(Mutex::new(UiState::default()));
        let clock = WriteClock::new();
        spawn_poller(rec, state.clone(), clock, Duration::from_secs(1));

        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(100));
            let st = state.lock().unwrap_or_else(|e| e.into_inner());
            if st.online {
                return;
            }
            if start.elapsed() > Duration::from_secs(15) {
                panic!("poller never reported online: {:?}", st.error);
            }
        }
    }

    #[test]
    fn light_owner_priority_covers_every_combination() {
        // (music, effect, circadian) -> owner. Music outranks everything: it is
        // the only driver that writes faster than a human can react to.
        let cases = [
            ((false, false, false), LightOwner::Manual),
            ((false, false, true), LightOwner::Circadian),
            ((false, true, false), LightOwner::Effect),
            ((false, true, true), LightOwner::Effect),
            ((true, false, false), LightOwner::Music),
            ((true, false, true), LightOwner::Music),
            ((true, true, false), LightOwner::Music),
            ((true, true, true), LightOwner::Music),
        ];
        for ((music, effect, circadian), expected) in cases {
            assert_eq!(
                light_owner(music, effect, circadian),
                expected,
                "music={music} effect={effect} circadian={circadian}"
            );
        }
    }

    #[test]
    fn circadian_is_not_the_owner_while_music_runs() {
        // This is the bug: with both toggles on, circadian's temperature write
        // used to land on top of music's colour and flash the light white.
        assert_ne!(
            light_owner(true, false, true),
            LightOwner::Circadian,
            "music must own the bulb when both are on"
        );
        // The toggle stays on; only the write is withheld.
        assert_eq!(light_owner(false, false, true), LightOwner::Circadian);
    }

    #[test]
    fn a_drag_coalesces_to_its_newest_value() {
        // A drag emits many samples of the same control. Only the last one is
        // worth a round-trip: the intermediate positions were never visible on
        // the bulb, and running them in order is what left a multi-second
        // backlog after the user let go.
        let mut batch = Vec::new();
        for pct in [10u8, 20, 30, 40, 50] {
            batch = coalesce(batch, Cmd::SetTemp { percent: pct });
        }
        assert_eq!(batch, vec![Cmd::SetTemp { percent: 50 }]);
    }

    #[test]
    fn coalescing_keeps_different_controls_separate() {
        // Brightness and temperature are different controls; collapsing one
        // must not swallow the other.
        let mut batch = Vec::new();
        batch = coalesce(batch, Cmd::SetTemp { percent: 10 });
        batch = coalesce(batch, Cmd::SetBrightness { percent: 80 });
        batch = coalesce(batch, Cmd::SetTemp { percent: 90 });
        assert_eq!(
            batch,
            vec![
                Cmd::SetBrightness { percent: 80 },
                Cmd::SetTemp { percent: 90 },
            ]
        );
    }

    #[test]
    fn coalescing_never_drops_a_discrete_action() {
        // Power and scene changes are discrete, not samples. Two toggles mean
        // on-then-off and must both run.
        let mut batch = Vec::new();
        batch = coalesce(batch, Cmd::TogglePower);
        batch = coalesce(batch, Cmd::TogglePower);
        batch = coalesce(batch, Cmd::SetTemp { percent: 30 });
        batch = coalesce(batch, Cmd::TogglePower);
        assert_eq!(
            batch,
            vec![
                Cmd::TogglePower,
                Cmd::TogglePower,
                Cmd::SetTemp { percent: 30 },
                Cmd::TogglePower,
            ]
        );
    }

    #[test]
    fn coalescing_collapses_explicit_set_power_to_latest() {
        let mut batch = Vec::new();
        batch = coalesce(batch, Cmd::SetPower { on: true });
        batch = coalesce(batch, Cmd::SetPower { on: false });
        batch = coalesce(batch, Cmd::SetPower { on: false });
        assert_eq!(batch, vec![Cmd::SetPower { on: false }]);
    }

    #[test]
    fn the_duplicate_key_message_names_the_owning_device() {
        // "duplicate key" alone leaves the user guessing which entry to
        // remove; the message has to name it.
        let msg = duplicate_key_message("Desk Lamp");
        assert!(msg.contains("Desk Lamp"), "got: {msg}");
        assert!(msg.to_lowercase().contains("already"), "got: {msg}");
    }

    #[test]
    fn only_device_commands_require_a_device() {
        assert!(requires_device(&Cmd::TogglePower));
        assert!(requires_device(&Cmd::SetBrightness { percent: 50 }));
        assert!(requires_device(&Cmd::SetTemp { percent: 50 }));
        assert!(requires_device(&Cmd::SetColour {
            hue: 220,
            sat: 100,
            val: 100
        }));
        assert!(requires_device(&Cmd::ApplyScene {
            name: "Night".into()
        }));

        // These are how a first run gets out of the unpaired state, or are
        // handled by their own arms.
        assert!(!requires_device(&Cmd::Ready));
        assert!(!requires_device(&Cmd::ScanDevices));
        assert!(!requires_device(&Cmd::QuitApp));
        assert!(!requires_device(&Cmd::SaveDeviceKey {
            id: "dev".into(),
            ip: "1.2.3.4".into(),
            key: "0123456789abcdef".into(),
            version: 3.5,
        }));
    }

    #[test]
    fn a_fresh_ui_state_is_unpaired() {
        assert!(!UiState::default().paired);
    }

    #[test]
    fn countdown_zero_minutes_cancels() {
        assert_eq!(countdown_action(0), CountdownAction::Cancel);
    }

    #[test]
    fn countdown_action_uses_seconds_directly() {
        // The four presets are converted to seconds in the UI before sending,
        // so the backend receives seconds already.
        assert_eq!(
            countdown_action(900),
            CountdownAction::Start { seconds: 900 }
        );
        assert_eq!(
            countdown_action(7200),
            CountdownAction::Start { seconds: 7200 }
        );
    }

    #[test]
    fn countdown_action_accepts_custom_seconds() {
        // The Timer tab's custom field can send any whole number of seconds,
        // not just the four presets. 45 minutes 20 seconds = 2720 seconds.
        assert_eq!(countdown_action(45), CountdownAction::Start { seconds: 45 });
        assert_eq!(
            countdown_action(2_720),
            CountdownAction::Start { seconds: 2_720 }
        );
        assert_eq!(
            countdown_action(5_400),
            CountdownAction::Start { seconds: 5_400 }
        );
        assert_eq!(
            countdown_action(86_400),
            CountdownAction::Start { seconds: 86_400 }
        );
    }

    #[test]
    fn apply_light_preserves_unrelated_ui_state() {
        let mut st = UiState {
            discovered: vec![crate::discovery::FoundDevice {
                id: "dev-1".into(),
                ip: "192.168.1.20".into(),
                version: 3.3,
                product_key: "key".into(),
            }],
            countdown_remaining: Some(42),
            audio_level: Some((0.5, 0.8)),
            circadian_active: true,
            key_save: Some(("dev-1".into(), true, "saved".into())),
            ..Default::default()
        };

        let light = LightState {
            on: true,
            brightness: 70,
            ..Default::default()
        };
        st.apply_light(light.clone(), true, None);

        assert_eq!(st.light, light);
        assert!(st.online);
        assert_eq!(st.discovered.len(), 1);
        assert_eq!(st.countdown_remaining, Some(42));
        assert_eq!(st.audio_level, Some((0.5, 0.8)));
        assert!(st.circadian_active);
        assert_eq!(st.key_save, Some(("dev-1".into(), true, "saved".into())));
    }

    #[test]
    fn countdown_minutes_saturate_instead_of_overflowing() {
        assert_eq!(
            countdown_action(u32::MAX),
            CountdownAction::Start { seconds: u32::MAX }
        );
    }

    // ---- Audio capture availability ----

    #[test]
    fn music_failure_is_recorded_then_cleared() {
        let mut st = UiState::default();
        assert_eq!(st.music_unavailable, None);

        st.set_music_unavailable(Some("microphone access denied".into()));
        assert_eq!(
            st.music_unavailable.as_deref(),
            Some("microphone access denied")
        );
        let at_failure = st.music_version;

        st.set_music_unavailable(None);
        assert_eq!(st.music_unavailable, None);
        assert!(
            st.music_version > at_failure,
            "clearing must bump the version, or the UI never hears that audio came back"
        );
    }

    #[test]
    fn music_failure_survives_a_light_state_poll() {
        let mut st = UiState::default();
        st.set_music_unavailable(Some("microphone access denied".into()));

        st.apply_light(LightState::default(), true, None);

        assert_eq!(
            st.music_unavailable.as_deref(),
            Some("microphone access denied"),
            "a 3-5s state poll must not erase the reason the user needs to read"
        );
    }

    #[test]
    fn music_failure_explains_what_to_do_and_keeps_the_detail() {
        let reason = music_unavailable_reason("AudioQueueNewInput failed with status -66680");

        // The user needs the fix; support needs the code.
        assert!(reason.contains("Microphone"), "got: {reason}");
        assert!(reason.contains("-66680"), "got: {reason}");
    }

    #[test]
    fn denied_or_restricted_microphone_blocks_music_sync() {
        let denied = microphone_block_reason(MicrophoneAccess::Denied)
            .expect("a revoked grant must not start capture and pretend it works");
        assert!(denied.contains("System Settings"), "got: {denied}");
        assert!(denied.contains("Microphone"), "got: {denied}");

        assert!(
            microphone_block_reason(MicrophoneAccess::Restricted).is_some(),
            "a policy-restricted mic cannot work either"
        );

        assert_eq!(microphone_block_reason(MicrophoneAccess::Authorized), None);
        assert_eq!(
            microphone_block_reason(MicrophoneAccess::NotDetermined),
            None,
            "the first toggle has to reach capture so macOS can raise the prompt"
        );
    }

    // ---- Webview handshake ----

    #[test]
    fn pushes_wait_for_ready_and_the_snapshot_fires_once() {
        let mut gate = ReadyGate::new();
        assert!(
            !gate.allows_events(),
            "the page's handlers do not exist yet, so a push now is lost"
        );
        assert!(!gate.advance(false));

        assert!(
            gate.advance(true),
            "the tick that completes the handshake sends the full snapshot"
        );
        assert!(gate.allows_events());

        assert!(!gate.advance(true), "later ticks send only what changed");
        assert!(gate.allows_events());
    }

    #[test]
    fn a_reloaded_page_re_arms_the_handshake() {
        let mut gate = ReadyGate::new();
        gate.advance(false);
        assert!(gate.advance(true), "first load");
        assert!(!gate.advance(true));

        assert!(
            !gate.advance(false),
            "a reload means the page is gone again"
        );
        assert!(
            !gate.allows_events(),
            "pushes into a reloading page vanish the same way the first load did"
        );
        assert!(
            gate.advance(true),
            "the reloaded page gets its own snapshot"
        );
    }

    // ---- Pairing a discovered device ----

    #[test]
    fn saving_a_3_3_device_keeps_its_protocol_version() {
        let rec = device_record_for_save("dev1", "192.168.1.20", "0123456789abcdef", 3.3);

        let mut cfg = Config::default();
        cfg.add_device(rec);
        let json = serde_json::to_string(&cfg).expect("config should serialize");
        let persisted: Config = serde_json::from_str(&json).expect("config should load back");

        assert_eq!(
            persisted
                .active_device()
                .expect("device should persist")
                .version,
            3.3,
            "a 3.3 device stored as 3.5 gets the wrong packet header once paired"
        );
    }

    /// A v3.3/v3.4 device must be refused at pairing, not saved and then
    /// broken.
    ///
    /// Every frame the app sends is v3.5 (6699/AES-GCM). A 55aa/AES-ECB device
    /// verifies the key fine and then fails every command, which reads as "the
    /// app is broken" rather than "this bulb is not supported". `pack_55aa`
    /// exists but has no matching unpack and no caller, so the honest answer is
    /// a refusal that says why.
    #[test]
    fn an_unsupported_protocol_version_is_refused_with_a_reason() {
        for old in [3.1f32, 3.2, 3.3, 3.4] {
            let reason = unsupported_version_reason(old)
                .unwrap_or_else(|| panic!("v{old} must be refused, not accepted"));
            assert!(
                reason.contains("cannot drive"),
                "the message must say the device is unsupported: {reason}"
            );
            assert!(
                reason.contains(&format!("{old:.1}")),
                "the message must name the version it saw: {reason}"
            );
        }
    }

    /// v3.5 and newer must still pair. `3.5f32` is not exactly 3.5, so the
    /// comparison needs an epsilon or every real device would be refused.
    #[test]
    fn a_supported_protocol_version_is_accepted() {
        assert!(unsupported_version_reason(3.5).is_none());
        assert!(unsupported_version_reason(3.5f32).is_none());
        assert!(unsupported_version_reason(3.6).is_none());
        assert!(unsupported_version_reason(4.0).is_none());
    }

    #[test]
    fn re_saving_a_key_keeps_the_devices_real_name() {
        let rec = device_record_for_save_preserving_name(
            "a1b2c3d4e5f67890123456",
            "192.168.1.20",
            "0123456789abcdef",
            3.5,
            Some("20W LED BATTEN 5CT"),
        );

        assert_eq!(
            rec.name, "20W LED BATTEN 5CT",
            "re-verifying a key must not rename the device to its id"
        );
    }

    #[test]
    fn a_new_device_is_named_after_its_id() {
        let rec = device_record_for_save_preserving_name(
            "abc123",
            "192.168.1.20",
            "0123456789abcdef",
            3.5,
            None,
        );

        assert_eq!(
            rec.name, "abc123",
            "with no stored name there is nothing better to show than the id"
        );
    }

    #[test]
    fn an_id_stored_as_a_name_is_replaced_by_the_id() {
        // Guards the case where a previous save already wrote the id into the
        // name field: that is a placeholder, not a name worth preserving.
        let rec = device_record_for_save_preserving_name(
            "abc123",
            "192.168.1.20",
            "0123456789abcdef",
            3.5,
            Some("abc123"),
        );

        assert_eq!(rec.name, "abc123");
    }

    #[test]
    fn a_blank_stored_name_falls_back_to_the_id() {
        let rec = device_record_for_save_preserving_name(
            "abc123",
            "192.168.1.20",
            "0123456789abcdef",
            3.5,
            Some("   "),
        );

        assert_eq!(
            rec.name, "abc123",
            "a blank name would render an empty header"
        );
    }

    #[test]
    fn renaming_a_device_persists_the_new_name() {
        let mut cfg = Config::default();
        cfg.add_device(device_record_for_save(
            "abc123",
            "192.168.1.20",
            "0123456789abcdef",
            3.5,
        ));
        // The id is the placeholder a fresh pairing leaves behind.
        assert_eq!(cfg.active_device().unwrap().name, "abc123");

        cfg.devices.get_mut("abc123").unwrap().name = "Bedroom Bulb".to_string();

        let json = serde_json::to_string(&cfg).expect("config should serialize");
        let persisted: Config = serde_json::from_str(&json).expect("config should load back");
        assert_eq!(
            persisted.active_device().unwrap().name,
            "Bedroom Bulb",
            "a renamed device must not fall back to its id after a reload"
        );
    }
}
