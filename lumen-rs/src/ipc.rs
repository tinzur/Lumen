//! Strictly-typed IPC protocol between WebKit UI and the Rust controller.

use crate::config::SavedPreset;
use crate::device::LightState;
use crate::discovery::FoundDevice;
use serde::{Deserialize, Serialize};

/// A non-reversible fingerprint of a local key, for the page's duplicate check.
///
/// The page needs to know whether two paired entries hold the *same* key. It
/// does not need the key itself, and sending it handed the webview every secret
/// the app owns -- the webview renders device names and ids that arrive from
/// unauthenticated LAN broadcasts, so any escaping slip there would have
/// exposed keys that cannot be rotated without a trip to the Tuya console.
///
/// Truncated to 8 bytes: a collision needs ~2^32 keys to be likely, and the
/// check only ever compares a handful of entries.
pub fn key_fingerprint(key: &str) -> String {
    let digest = crate::protocol::sha256(key.trim().as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// A paired device as known to the UI: id, IP, protocol version, and whether
/// it is the active one the tabs currently control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PairedDeviceInfo {
    pub id: String,
    pub ip: String,
    pub version: f32,
    pub name: String,
    pub active: bool,
    /// Fingerprint of this device's local key, so the page can refuse a
    /// duplicate before the user clicks Save instead of only after a
    /// round-trip. Deliberately not the key: see `key_fingerprint`.
    pub key_fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum Cmd {
    TogglePower,
    SetPower {
        on: bool,
    },
    SetBrightness {
        percent: u8,
    },
    SetTemp {
        percent: u8,
    },
    SetColour {
        hue: u16,
        sat: u8,
        val: u8,
    },
    ApplyScene {
        name: String,
    },
    SetMusicActive {
        active: bool,
        sensitivity: u8,
    },
    SetCountdown {
        seconds: u32,
    },
    SetCircadianActive {
        active: bool,
    },
    /// Start one of the local dynamic modes (`effects.rs`). The worker owns the
    /// stepping; the page only names it.
    StartEffect {
        name: String,
    },
    /// Stop the running dynamic mode and leave the bulb where it is.
    StopEffect,
    /// Save the light's current look as a preset in the Scene tab's bar. The
    /// worker reads the live light rather than the page's copy, so a preset
    /// cannot be saved from a paint that is a poll behind.
    SavePreset,
    /// Apply a saved preset by name. Names are generated and unique across the
    /// saved list; the shipped chips are not presets and cannot be applied
    /// through this path.
    ApplyPreset {
        name: String,
    },
    /// Remove a saved preset and persist the shorter list.
    RemovePreset {
        name: String,
    },
    ScanDevices,
    SaveDeviceKey {
        id: String,
        ip: String,
        key: String,
        /// The protocol version the device was discovered with. Required: the
        /// page is compiled into the binary, so there is no older client to
        /// stay compatible with, and a default here would quietly restore the
        /// 3.5 assumption this field exists to remove.
        version: f32,
    },
    /// Switch the active device to an already-paired device by id.
    SetActiveDevice {
        id: String,
    },
    /// Remove a paired device from config. If it is the active one, the app
    /// falls back to unpaired.
    RemoveDevice {
        id: String,
    },
    /// Give a paired device a human name. Without this the only name a device
    /// can ever have is its id, which is what the header and the shortcut hint
    /// end up showing.
    RenameDevice {
        id: String,
        name: String,
    },
    /// Remember the chosen appearance. The theme is a UI preference, not light
    /// state, so it is persisted in the config rather than pushed to the bulb.
    SetTheme {
        theme: String,
    },
    /// Ask the panel to resize to fit the current tab.
    ///
    /// The tabs are not the same height: Colour is a wheel plus presets, Rhythm
    /// is a dial plus a legend, White is two sliders. One fixed 480px panel
    /// either clipped the tall tabs or left dead space under the short ones, and
    /// the Settings modal (taller than any tab) was the worst case. The page
    /// measures what it actually needs and asks for it.
    SetPreferredHeight {
        height: f64,
    },
    QuitApp,
    /// Sent once the page's event handlers are installed. Rust holds every push
    /// until this arrives, then sends one full snapshot. Replaces the old
    /// `GetState` handshake, which raced the first push.
    Ready,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", content = "message")]
pub enum ConnectionStatus {
    Connected,
    Connecting,
    Offline(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum Event {
    StateChanged(LightState),
    ConnectionStatusChanged(ConnectionStatus),
    AudioLevel {
        level: f32,
        peak: f32,
        /// Measured magnitude per band, low frequency first. The UI renders
        /// these as received and does no synthesis of its own.
        bands: Vec<f32>,
    },
    CountdownTick {
        remaining_seconds: u32,
    },
    DevicesDiscovered(Vec<FoundDevice>),
    KeySaved {
        id: String,
        ok: bool,
        message: String,
    },
    /// Audio capture could not start (microphone denied, no input device).
    /// The popover shows the reason rather than a dead visualizer.
    MusicUnavailable {
        reason: String,
    },
    /// Music sync active state. Sent when the worker starts/stops music
    /// (including when manual control takes the bulb), so the page toggle
    /// stays in sync without a reload.
    MusicActive {
        active: bool,
    },
    /// Circadian mode is on or off. The page cannot infer this after a reload:
    /// it only knows what the user last toggled.
    CircadianActive {
        active: bool,
    },
    /// The running dynamic mode, or `None` when no effect is running. Sent by
    /// version like `CircadianActive`, because a reload cannot infer it and an
    /// effect can also stop on its own (power off, offline, manual control).
    EffectActive {
        name: Option<String>,
    },
    /// The saved presets in the bar, in order. Sent whole rather than as a
    /// delta: there are at most a handful, and re-rendering one fixed row is
    /// cheaper than tracking which chip changed.
    PresetsChanged(Vec<SavedPreset>),
    /// Whether a device is paired. First run shows the pairing screen; a
    /// successful key save flips this without a relaunch. When paired, `key`
    /// carries the saved local key so the UI can show it in Settings without
    /// another round-trip. `devices` lists every paired device so Settings can
    /// show the full device list and allow switching.
    PairingState {
        paired: bool,
        device_name: Option<String>,
        key: Option<String>,
        devices: Vec<PairedDeviceInfo>,
    },
    /// Whether the global shortcut is live. `reason` carries why it is not, so
    /// Settings can say something better than "unavailable".
    HotkeyStatus {
        active: bool,
        reason: Option<String>,
    },
    /// The saved appearance, sent on startup so the popover paints the right
    /// palette immediately instead of flashing the default first.
    ThemeChanged {
        theme: String,
    },
}

impl Cmd {
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

impl Event {
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_toggle_power_cmd() {
        let json = r#"{"type":"TogglePower"}"#;
        let cmd = Cmd::from_json(json).expect("should parse TogglePower");
        assert_eq!(cmd, Cmd::TogglePower);
    }

    #[test]
    fn parse_set_power_cmd() {
        let json = r#"{"type":"SetPower","payload":{"on":false}}"#;
        let cmd = Cmd::from_json(json).expect("should parse SetPower");
        assert_eq!(cmd, Cmd::SetPower { on: false });
    }

    #[test]
    fn parse_set_music_active_cmd() {
        let json = r#"{"type":"SetMusicActive","payload":{"active":true,"sensitivity":75}}"#;
        let cmd = Cmd::from_json(json).expect("should parse SetMusicActive");
        assert_eq!(
            cmd,
            Cmd::SetMusicActive {
                active: true,
                sensitivity: 75
            }
        );
    }

    #[test]
    fn serialize_audio_level_event() {
        let evt = Event::AudioLevel {
            level: 0.42,
            peak: 0.88,
            bands: vec![0.1, 0.5, 0.9],
        };
        let json = evt.to_json().expect("should serialize audio level event");
        assert!(json.contains("AudioLevel"));
        assert!(json.contains("0.42"));
        assert!(json.contains("0.88"));
        // The band magnitudes must survive the wire: the UI has no other source
        // for them, so a dropped field would leave every bar flat.
        assert!(json.contains("bands"));
        assert!(json.contains("0.9"));
    }

    #[test]
    fn serialize_countdown_tick_event() {
        let evt = Event::CountdownTick {
            remaining_seconds: 1125,
        };
        let json = evt.to_json().expect("should serialize countdown tick");
        assert!(json.contains("CountdownTick"));
        assert!(json.contains("1125"));
    }

    #[test]
    fn serialize_pairing_state_event() {
        // The page's handler unwraps `payload`; struct-variant fields are nested
        // there by the adjacent tagging, never at the envelope's top level.
        let evt = Event::PairingState {
            paired: false,
            device_name: None,
            key: None,
            devices: vec![],
        };
        let json = evt.to_json().expect("should serialize pairing state");
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid event json");
        assert_eq!(value["type"], "PairingState");
        assert!(value["payload"].is_object(), "got: {json}");
        assert_eq!(value["payload"]["paired"], false);
        assert!(
            value.get("paired").is_none(),
            "fields must not also sit at the top level: {json}"
        );
        assert!(json.contains("\"paired\":false"));
    }

    #[test]
    fn serialize_pairing_state_carries_devices_and_key() {
        let evt = Event::PairingState {
            paired: true,
            device_name: Some("Batten".into()),
            key: Some("0123456789abcdef".into()),
            devices: vec![PairedDeviceInfo {
                id: "dev1".into(),
                ip: "192.168.0.106".into(),
                version: 3.3,
                name: "Batten".into(),
                active: true,
                key_fingerprint: key_fingerprint("0123456789abcdef"),
            }],
        };
        let json = evt.to_json().expect("should serialize pairing state");
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid event json");
        assert_eq!(value["payload"]["paired"], true);
        assert_eq!(value["payload"]["key"], "0123456789abcdef");
        assert_eq!(value["payload"]["devices"][0]["id"], "dev1");
        assert_eq!(value["payload"]["devices"][0]["active"], true);
        // The page-side duplicate guard reads this. Without it the client can
        // only check the active device's key and would miss every other one.
        assert_eq!(
            value["payload"]["devices"][0]["key_fingerprint"],
            key_fingerprint("0123456789abcdef"),
            "each paired device must carry its key fingerprint for the client-side check"
        );
        // And the raw key must NOT be in the per-device list: the page only
        // needs to compare entries, so shipping the secret would be exposure
        // with no purpose.
        assert!(
            value["payload"]["devices"][0].get("key").is_none(),
            "the per-device list must not carry raw local keys: {json}"
        );
    }

    #[test]
    fn key_fingerprint_is_stable_and_hides_the_key() {
        let a = key_fingerprint("0123456789abcdef");
        assert_eq!(a, key_fingerprint("  0123456789abcdef  "), "trimmed");
        assert_ne!(a, key_fingerprint("fedcba9876543210"));
        assert_eq!(a.len(), 16, "8 bytes as hex");
        assert!(!a.contains("0123456789abcdef"), "must not echo the key");
    }

    #[test]
    fn serialize_devices_discovered_event() {
        let evt = Event::DevicesDiscovered(vec![FoundDevice {
            id: "abc123".into(),
            ip: "192.168.0.106".into(),
            version: 3.5,
            product_key: "key1".into(),
        }]);
        let json = evt.to_json().expect("should serialize devices discovered");
        assert!(json.contains("DevicesDiscovered"));
        assert!(json.contains("abc123"));
        assert!(json.contains("192.168.0.106"));
    }

    #[test]
    fn serialize_key_saved_event() {
        let evt = Event::KeySaved {
            id: "abc123".into(),
            ok: true,
            message: "verified".into(),
        };
        let json = evt.to_json().expect("should serialize key saved event");
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid event json");
        assert_eq!(value["type"], "KeySaved");
        assert!(
            value["payload"].is_object(),
            "struct-variant fields belong under payload: {json}"
        );
        assert_eq!(value["payload"]["ok"], true);
        assert_eq!(value["payload"]["message"], "verified");
        assert!(
            value.get("ok").is_none(),
            "the page cannot read ok from the envelope: {json}"
        );
        assert!(json.contains("abc123"));
        assert!(json.contains("verified"));

        let fail = Event::KeySaved {
            id: "abc123".into(),
            ok: false,
            message: "wrong key".into(),
        };
        let fail_json = fail.to_json().expect("should serialize key saved failure");
        let fail_value: serde_json::Value =
            serde_json::from_str(&fail_json).expect("valid failure event json");
        assert_eq!(fail_value["payload"]["ok"], false);
        assert_eq!(fail_value["payload"]["message"], "wrong key");
        assert!(fail_json.contains("wrong key"));
    }

    #[test]
    fn parse_save_device_key_cmd() {
        let json = r#"{"type":"SaveDeviceKey","payload":{"id":"abc123","ip":"192.168.0.106","key":"0123456789abcdef","version":3.5}}"#;
        let cmd = Cmd::from_json(json).expect("should parse SaveDeviceKey");
        assert_eq!(
            cmd,
            Cmd::SaveDeviceKey {
                id: "abc123".into(),
                ip: "192.168.0.106".into(),
                key: "0123456789abcdef".into(),
                version: 3.5
            }
        );
    }

    #[test]
    fn parse_save_device_key_cmd_carries_protocol_version() {
        let json = r#"{"type":"SaveDeviceKey","payload":{"id":"abc123","ip":"192.168.0.106","key":"0123456789abcdef","version":3.3}}"#;
        let cmd = Cmd::from_json(json).expect("should parse SaveDeviceKey");

        assert_eq!(
            cmd,
            Cmd::SaveDeviceKey {
                id: "abc123".into(),
                ip: "192.168.0.106".into(),
                key: "0123456789abcdef".into(),
                version: 3.3,
            },
            "the version the popover sent must survive the hop into Rust"
        );
    }

    #[test]
    fn parse_set_active_device_cmd() {
        let json = r#"{"type":"SetActiveDevice","payload":{"id":"abc123"}}"#;
        let cmd = Cmd::from_json(json).expect("should parse SetActiveDevice");
        assert_eq!(
            cmd,
            Cmd::SetActiveDevice {
                id: "abc123".into()
            }
        );
    }

    #[test]
    fn parse_remove_device_cmd() {
        let json = r#"{"type":"RemoveDevice","payload":{"id":"abc123"}}"#;
        let cmd = Cmd::from_json(json).expect("should parse RemoveDevice");
        assert_eq!(
            cmd,
            Cmd::RemoveDevice {
                id: "abc123".into()
            }
        );
    }

    #[test]
    fn parse_quit_app_cmd() {
        let json = r#"{"type":"QuitApp"}"#;
        let cmd = Cmd::from_json(json).expect("should parse QuitApp");
        assert_eq!(cmd, Cmd::QuitApp);
    }

    #[test]
    fn serialize_connection_status_event() {
        let evt = Event::ConnectionStatusChanged(ConnectionStatus::Connected);
        let json = evt.to_json().expect("should serialize event");
        assert!(json.contains("ConnectionStatusChanged"));
        assert!(json.contains("Connected"));

        let offline_evt =
            Event::ConnectionStatusChanged(ConnectionStatus::Offline("timeout".into()));
        let offline_json = offline_evt
            .to_json()
            .expect("should serialize offline event");
        assert!(offline_json.contains("Offline"));
        assert!(offline_json.contains("timeout"));

        let connecting_evt = Event::ConnectionStatusChanged(ConnectionStatus::Connecting);
        let connecting_json = connecting_evt
            .to_json()
            .expect("should serialize connecting event");
        assert!(connecting_json.contains("Connecting"));
    }

    #[test]
    fn parse_ready_cmd() {
        let json = r#"{"type":"Ready"}"#;
        let cmd = Cmd::from_json(json).expect("should parse Ready");
        assert_eq!(
            cmd,
            Cmd::Ready,
            "the handshake only works if the page's announcement parses"
        );
    }

    #[test]
    fn serialize_hotkey_status_event() {
        let active = Event::HotkeyStatus {
            active: true,
            reason: None,
        }
        .to_json()
        .expect("should serialize an active hotkey");
        assert!(active.contains("\"type\":\"HotkeyStatus\""));
        assert!(active.contains("\"active\":true"));

        let unavailable = Event::HotkeyStatus {
            active: false,
            reason: Some("the shortcut is already in use by another app".into()),
        }
        .to_json()
        .expect("should serialize an unavailable hotkey");
        assert!(
            unavailable.contains("already in use"),
            "a shortcut that could not be registered has to say why, or the \
             Settings screen can only shrug"
        );
    }

    #[test]
    fn serialize_circadian_active_event() {
        let json = Event::CircadianActive { active: true }
            .to_json()
            .expect("should serialize CircadianActive");

        assert!(json.contains("\"type\":\"CircadianActive\""));
        assert!(json.contains("\"active\":true"));
    }

    #[test]
    fn serialize_music_unavailable_event() {
        let evt = Event::MusicUnavailable {
            reason: "microphone access denied".into(),
        };
        let json = evt.to_json().expect("should serialize MusicUnavailable");

        assert!(json.contains("\"type\":\"MusicUnavailable\""));
        assert!(
            json.contains("microphone access denied"),
            "the reason must reach the page; an event without it leaves the UI guessing"
        );
    }

    #[test]
    fn serialize_state_changed_event() {
        let state = LightState {
            on: true,
            brightness: 85,
            ..Default::default()
        };
        let evt = Event::StateChanged(state);
        let json = evt.to_json().expect("should serialize state event");
        assert!(json.contains("StateChanged"));
        assert!(json.contains("\"on\":true"));
        assert!(json.contains("\"brightness\":85"));
    }
}
