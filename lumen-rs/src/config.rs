//! Config storage at ~/.lumen/config.json.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::device::{DeviceRecord, LightState};

/// Every appearance the popover can paint. Kept here so an unknown name in a
/// hand-edited config falls back instead of leaving the UI unstyled.
pub const THEMES: [&str; 5] = ["midnight", "graphite", "nordic", "dracula", "daylight"];
pub const DEFAULT_THEME: &str = "midnight";

/// How many looks the Scene tab's bar can hold besides the three shipped
/// dynamic modes. The bar is one fixed row of four chips in a 360pt panel, so
/// a fifth would push every label into an ellipsis. The capacity lives here
/// because the save path enforces it; the page only hides the `+` at the same
/// number.
pub const MAX_SAVED_PRESETS: usize = 1;

/// A colour kept in a preset: hue in degrees, sat/val in percent, matching the
/// IPC `SetColour` payload rather than the bulb's 0-1000 scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedColour {
    pub hue: u16,
    pub sat: u8,
    pub val: u8,
}

/// A look saved from the Scene tab's preset bar.
///
/// Power is deliberately not stored: clicking a preset is a request to see it,
/// so it always lands as power-on, even if the light was off when it was
/// saved. Everything else the bulb needs to reproduce the look is here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPreset {
    /// Generated (`Preset 1`, `Preset 2`, …), unique among saved presets, and
    /// used as the handle across IPC -- the bar has no other identity for a
    /// saved chip.
    pub name: String,
    /// Brightness percent.
    #[serde(default)]
    pub brightness: u8,
    /// White temperature percent. Ignored when `colour` is present.
    #[serde(default)]
    pub temp: u8,
    /// The stored colour, or `None` for a white look. An absent field keeps a
    /// hand-edited preset loadable.
    #[serde(default)]
    pub colour: Option<SavedColour>,
}

impl SavedPreset {
    /// Snapshot a light state under `name`. The mode decides which half of the
    /// state matters: a bulb in colour mode ignores temperature, and vice
    /// versa, so storing both would silently apply the wrong one.
    pub fn capture(name: String, light: &LightState) -> Self {
        let colour = if light.mode.eq_ignore_ascii_case("colour") {
            Some(SavedColour {
                hue: (light.hue.round() as i64).rem_euclid(360) as u16,
                sat: ((light.sat / 10.0).round() as i64).clamp(0, 100) as u8,
                val: ((light.val / 10.0).round() as i64).clamp(0, 100) as u8,
            })
        } else {
            None
        };
        Self {
            name,
            brightness: light.brightness.min(100),
            temp: light.temp.min(100),
            colour,
        }
    }
}

/// The first `Preset N` name not already taken.
///
/// Counting the list would reuse a name after a removal; a gap check cannot,
/// and the name is the IPC handle, so a collision would apply or remove the
/// wrong chip.
pub fn next_preset_name(existing: &[SavedPreset]) -> String {
    let mut n = 1;
    loop {
        let candidate = format!("Preset {n}");
        if !existing.iter().any(|p| p.name == candidate) {
            return candidate;
        }
        n += 1;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Config {
    #[serde(default)]
    pub devices: BTreeMap<String, DeviceRecord>,
    #[serde(default)]
    pub active: Option<String>,
    /// The chosen appearance. Absent in configs written before themes existed,
    /// which is why it defaults rather than being required.
    #[serde(default)]
    pub theme: Option<String>,
    /// Looks saved from the Scene tab, in bar order. Absent from configs
    /// written before presets existed, so the bar starts with only the
    /// shipped modes.
    #[serde(default)]
    pub presets: Vec<SavedPreset>,
}

impl Config {
    pub fn path() -> PathBuf {
        if let Ok(home) = std::env::var("LUMEN_HOME") {
            return PathBuf::from(home).join("config.json");
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".lumen").join("config.json")
    }

    /// Load the config, or default when there is nothing to load.
    ///
    /// A file that exists but does not parse is *not* the same as no file. The
    /// old code returned `Config::default()` for both, so a truncated or
    /// hand-edited-badly config looked exactly like a first run: the pairing
    /// screen appeared and every saved device silently vanished. The broken
    /// file is now moved aside (so it can be inspected, and so the next save
    /// starts clean) and the reason is reported through `load_with_error`.
    pub fn load() -> Self {
        Self::load_with_error().0
    }

    /// `(config, error)` where `error` is `Some` only when a config file
    /// existed and could not be read. Callers that can surface the problem
    /// should use this rather than `load`.
    pub fn load_with_error() -> (Self, Option<String>) {
        Self::load_from(&Self::path())
    }

    /// `load_with_error` against an explicit path. Tests use this rather than
    /// mutating `LUMEN_HOME`, which is process-global and would race every
    /// other test running in parallel.
    pub fn load_from(path: &std::path::Path) -> (Self, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            // No file is the ordinary first run, not an error.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Self::default(), None),
            Err(e) => return (Self::default(), Some(format!("could not read config: {e}"))),
        };
        match serde_json::from_str::<Config>(&text) {
            Ok(cfg) => (cfg.sanitized(), None),
            Err(e) => {
                // Keep the unreadable file rather than letting the next save
                // overwrite it: it may be the only copy of the local keys.
                let aside = path.with_extension("json.corrupt");
                let _ = std::fs::rename(path, &aside);
                (
                    Self::default(),
                    Some(format!(
                        "config was unreadable ({e}); moved to {}",
                        aside.display()
                    )),
                )
            }
        }
    }

    pub fn save(&self) -> std::io::Result<()> {
        self.save_to(&Self::path())
    }

    /// `save` against an explicit path, for tests.
    pub fn save_to(&self, path: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        // Written to a temp file and renamed into place, and created 0600 from
        // the start.
        //
        // The old order was `fs::write` then `set_permissions(0600)`, which
        // left the file at the umask default (0644 on a stock macOS account)
        // for the moment between the two -- and the file holds every local key.
        // `fs::write` also truncates in place, so a crash mid-write left a
        // truncated config that then read back as "no devices".
        let tmp = path.with_extension("json.tmp");
        {
            let mut opts = std::fs::OpenOptions::new();
            opts.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                // Never world-readable, not even for an instant.
                opts.mode(0o600);
            }
            let mut file = opts.open(&tmp)?;
            use std::io::Write;
            file.write_all(text.as_bytes())?;
            // Flush to disk before the rename, or a crash can leave the rename
            // pointing at a file whose contents never landed.
            file.sync_all()?;
        }
        // A pre-existing temp file keeps its old mode through truncation, so
        // set it explicitly too.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// The theme to paint, falling back to the default for anything unknown.
    /// A config file is user-editable, so an unrecognised name has to be
    /// survivable rather than a reason to render nothing.
    pub fn theme(&self) -> &str {
        match self.theme.as_deref() {
            Some(t) if THEMES.contains(&t) => t,
            _ => DEFAULT_THEME,
        }
    }

    pub fn add_device(&mut self, rec: DeviceRecord) {
        self.active = Some(rec.id.clone());
        self.devices.insert(rec.id.clone(), rec);
    }

    /// Find the device that already holds `key`, ignoring `except_id`.
    ///
    /// A local key is the AES secret for exactly one physical bulb. Storing the
    /// same key under two device ids produces two entries that both drive the
    /// same light, and the second one silently wins every write -- so the
    /// Settings list shows two lights and only one of them is real. This is the
    /// check that stops it.
    ///
    /// `except_id` is the device being saved: re-saving a device's own key is
    /// not a collision with itself.
    pub fn key_owner(&self, key: &str, except_id: &str) -> Option<&DeviceRecord> {
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        self.devices
            .values()
            .find(|d| d.id != except_id && d.key.trim() == key)
    }

    pub fn active_device(&self) -> Option<&DeviceRecord> {
        let id = self.active.as_ref()?;
        self.devices.get(id)
    }

    /// Bring a hand-edited config back inside what the app can render safely.
    ///
    /// `config.json` is a user-editable file, and every string in it ends up in
    /// the popover. The page escapes device names and ids at the point of use,
    /// but a saved preset's `name` is an IPC handle that the page compares and
    /// paints, and it was being interpolated into `innerHTML` unescaped. Rather
    /// than rely on every future call site remembering to escape, the names are
    /// constrained here: presets the app generates are always `Preset N`, so
    /// anything else is a hand edit, and a hand edit does not get to inject
    /// markup into the UI.
    ///
    /// Length is capped too. A 10 KB preset name would not execute anything but
    /// would wreck the fixed-width preset bar.
    pub fn sanitized(mut self) -> Self {
        const MAX_NAME: usize = 40;
        // Taken before the loop: `next_preset_name` needs the whole list, and
        // borrowing it while mutating an element of it does not compile.
        let mut taken: Vec<SavedPreset> = self.presets.clone();
        for (i, preset) in self.presets.iter_mut().enumerate() {
            let clean: String = preset
                .name
                .chars()
                // Control characters would corrupt the row.
                .filter(|c| !c.is_control())
                // HTML metacharacters never appear in a generated name
                // (`Preset N`), so anything carrying them is a hand edit and
                // has no business reaching a markup sink.
                .filter(|c| !matches!(c, '<' | '>' | '&' | '"' | '\'' | '`'))
                .take(MAX_NAME)
                .collect();
            let clean = clean.trim().to_string();
            preset.name = if clean.is_empty() {
                // A nameless preset cannot be addressed over IPC, so give it
                // the name it would have been given on save.
                let fallback = next_preset_name(&taken);
                taken[i].name = fallback.clone();
                fallback
            } else {
                taken[i].name = clean.clone();
                clean
            };
        }
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{DpMap, Ranges};

    fn rec(id: &str, key: &str) -> DeviceRecord {
        DeviceRecord {
            id: id.into(),
            ip: "192.168.0.10".into(),
            key: key.into(),
            version: 3.5,
            name: id.into(),
            dps: DpMap::default(),
            ranges: Ranges::default(),
        }
    }

    #[test]
    fn a_key_already_used_by_another_device_is_found() {
        let mut cfg = Config::default();
        cfg.add_device(rec("lamp", "0123456789abcdef"));
        let owner = cfg.key_owner("0123456789abcdef", "new-device");
        assert_eq!(owner.map(|d| d.id.as_str()), Some("lamp"));
    }

    #[test]
    fn re_saving_a_devices_own_key_is_not_a_duplicate() {
        // Editing the IP of an already-paired light re-sends its own key. That
        // must not be reported as a collision with itself.
        let mut cfg = Config::default();
        cfg.add_device(rec("lamp", "0123456789abcdef"));
        assert!(cfg.key_owner("0123456789abcdef", "lamp").is_none());
    }

    #[test]
    fn a_key_with_surrounding_space_still_matches() {
        // The key arrives from a text field, so trailing whitespace is common
        // and must not let a duplicate slip through.
        let mut cfg = Config::default();
        cfg.add_device(rec("lamp", "0123456789abcdef"));
        assert!(cfg.key_owner("  0123456789abcdef  ", "other").is_some());
    }

    #[test]
    fn an_empty_key_is_never_a_duplicate() {
        // An empty key means "clear pairing", not "a device with no key".
        let mut cfg = Config::default();
        cfg.add_device(rec("lamp", "0123456789abcdef"));
        assert!(cfg.key_owner("", "other").is_none());
        assert!(cfg.key_owner("   ", "other").is_none());
    }

    #[test]
    fn saving_the_same_device_id_twice_updates_in_place() {
        // `devices` is keyed by id, so the same id can never produce two
        // entries. This is the re-save / key-rotation path, and blocking it
        // would break both.
        let mut cfg = Config::default();
        cfg.add_device(rec("lamp", "0123456789abcdef"));
        cfg.add_device(rec("lamp", "fedcba9876543210"));
        assert_eq!(cfg.devices.len(), 1);
        assert_eq!(cfg.devices["lamp"].key, "fedcba9876543210");
    }

    #[test]
    fn two_devices_with_different_keys_do_not_collide() {
        let mut cfg = Config::default();
        cfg.add_device(rec("lamp", "0123456789abcdef"));
        assert!(cfg.key_owner("fedcba9876543210", "strip").is_none());
    }

    #[test]
    fn roundtrip_through_json() {
        let mut cfg = Config::default();
        cfg.add_device(DeviceRecord {
            id: "dev1".into(),
            ip: "192.168.0.106".into(),
            key: "0123456789abcdef".into(),
            version: 3.5,
            name: "Batten".into(),
            dps: DpMap::default(),
            ranges: Ranges::default(),
        });
        let text = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(back.active.as_deref(), Some("dev1"));
        assert_eq!(back.active_device().unwrap().ip, "192.168.0.106");
    }

    /// A theme name is user-editable in config.json, so an unknown one has to
    /// fall back to the default rather than leaving the popover unstyled.
    #[test]
    fn an_unknown_theme_falls_back_to_the_default() {
        let none = Config::default();
        assert_eq!(
            none.theme(),
            DEFAULT_THEME,
            "no theme saved means the default"
        );

        let known = Config {
            theme: Some("nordic".into()),
            ..Default::default()
        };
        assert_eq!(known.theme(), "nordic");

        let unknown = Config {
            theme: Some("chartreuse".into()),
            ..Default::default()
        };
        assert_eq!(
            unknown.theme(),
            DEFAULT_THEME,
            "an unrecognised name must not be painted"
        );
    }

    /// Themes are additive: a config written before they existed must still
    /// load, with the theme defaulting rather than failing to parse.
    #[test]
    fn a_config_without_a_theme_still_loads() {
        let text = r#"{"devices":{},"active":null}"#;
        let cfg: Config = serde_json::from_str(text).unwrap();
        assert_eq!(cfg.theme(), DEFAULT_THEME);
    }

    /// Presets are additive too: a config from before the bar existed must
    /// load with an empty list rather than failing to parse.
    #[test]
    fn a_config_without_presets_still_loads() {
        let text = r#"{"devices":{},"active":null,"theme":"nordic"}"#;
        let cfg: Config = serde_json::from_str(text).unwrap();
        assert!(cfg.presets.is_empty());
    }

    #[test]
    fn presets_roundtrip_through_json() {
        let cfg = Config {
            presets: vec![
                SavedPreset {
                    name: "Preset 1".into(),
                    brightness: 40,
                    temp: 12,
                    colour: None,
                },
                SavedPreset {
                    name: "Preset 2".into(),
                    brightness: 90,
                    temp: 50,
                    colour: Some(SavedColour {
                        hue: 220,
                        sat: 75,
                        val: 60,
                    }),
                },
            ],
            ..Default::default()
        };
        let text = serde_json::to_string(&cfg).unwrap();
        let back: Config = serde_json::from_str(&text).unwrap();
        assert_eq!(back.presets, cfg.presets);
    }

    /// A preset from a hand-edited config may be missing the fields added
    /// later; it should still load, just with the defaults.
    #[test]
    fn a_preset_with_missing_fields_still_loads() {
        let text = r#"{"name":"Preset 1"}"#;
        let preset: SavedPreset = serde_json::from_str(text).unwrap();
        assert_eq!(preset.brightness, 0);
        assert_eq!(preset.temp, 0);
        assert_eq!(preset.colour, None);
    }

    #[test]
    fn capture_stores_a_white_look_without_colour() {
        let light = LightState {
            on: true,
            mode: "white".into(),
            brightness: 35,
            temp: 80,
            ..Default::default()
        };
        let preset = SavedPreset::capture("Preset 1".into(), &light);
        assert_eq!(preset.brightness, 35);
        assert_eq!(preset.temp, 80);
        assert_eq!(preset.colour, None, "a white look must not carry a colour");
    }

    #[test]
    fn capture_stores_a_colour_look_in_ui_percent() {
        let light = LightState {
            on: true,
            mode: "colour".into(),
            brightness: 70,
            temp: 40,
            hue: 219.6,
            sat: 1000.0,
            val: 550.0,
            ..Default::default()
        };
        let preset = SavedPreset::capture("Preset 1".into(), &light);
        assert_eq!(preset.brightness, 70);
        // The bulb reports 0-1000; a preset stores the 0-100 the IPC uses.
        assert_eq!(
            preset.colour,
            Some(SavedColour {
                hue: 220,
                sat: 100,
                val: 55
            })
        );
    }

    #[test]
    fn capture_wraps_a_hue_that_rounds_to_360() {
        let light = LightState {
            mode: "colour".into(),
            hue: 359.8,
            sat: 900.0,
            val: 900.0,
            ..Default::default()
        };
        let preset = SavedPreset::capture("Preset 1".into(), &light);
        assert_eq!(preset.colour.unwrap().hue, 0, "360 is out of range");
    }

    #[test]
    fn the_first_free_preset_name_is_chosen() {
        assert_eq!(next_preset_name(&[]), "Preset 1");
        let one = vec![SavedPreset {
            name: "Preset 1".into(),
            brightness: 0,
            temp: 0,
            colour: None,
        }];
        assert_eq!(next_preset_name(&one), "Preset 2");
        // A gap is filled rather than skipped, so names stay short.
        let gap = vec![SavedPreset {
            name: "Preset 2".into(),
            brightness: 0,
            temp: 0,
            colour: None,
        }];
        assert_eq!(next_preset_name(&gap), "Preset 1");
    }

    /// Every theme the UI offers must be one the config accepts, or picking it
    /// would silently snap back to the default on the next launch.
    #[test]
    fn every_offered_theme_is_accepted() {
        for name in THEMES {
            let cfg = Config {
                theme: Some(name.to_string()),
                ..Default::default()
            };
            assert_eq!(cfg.theme(), name, "{name} must survive a round trip");
        }
    }

    #[test]
    fn missing_dps_uses_defaults() {
        let text =
            r#"{"devices":{"a":{"id":"a","ip":"1.2.3.4","key":"0123456789abcdef"}},"active":"a"}"#;
        let cfg: Config = serde_json::from_str(text).unwrap();
        let d = cfg.active_device().unwrap();
        assert_eq!(d.dps.switch, "20");
        assert_eq!(d.version, 3.5);
        assert_eq!(d.ranges.bright_max, 1000);
    }

    /// A saved config must never be readable by anyone but its owner, and the
    /// write must not be able to leave a truncated file behind.
    ///
    /// The old order was `fs::write` (umask default, 0644) then chmod 0600, so
    /// the file holding every local key was world-readable for a moment. It
    /// also truncated in place, so a crash mid-write lost every pairing.
    #[test]
    fn saved_config_is_owner_only_and_written_atomically() {
        let dir = std::env::temp_dir().join(format!("lumen-cfg-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");

        let mut cfg = Config::default();
        cfg.add_device(rec("lamp", "0123456789abcdef"));
        cfg.save_to(&path).expect("save should succeed");

        assert!(path.exists(), "config must exist at {}", path.display());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "config holds local keys; got mode {mode:o}");
        }

        // The temp file must not survive a successful save.
        let tmp = path.with_extension("json.tmp");
        assert!(!tmp.exists(), "temp file must be renamed away, not left");

        let (back, err) = Config::load_from(&path);
        assert!(err.is_none(), "a good config must load cleanly: {err:?}");
        assert_eq!(back.devices["lamp"].key, "0123456789abcdef");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A config that exists but does not parse is not a first run.
    ///
    /// `unwrap_or_default()` made a corrupt file indistinguishable from no
    /// file: the pairing screen appeared and every device silently vanished.
    /// The broken file must be preserved and the failure reported.
    #[test]
    fn a_corrupt_config_is_reported_and_kept() {
        let dir = std::env::temp_dir().join(format!("lumen-cfg-corrupt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        std::fs::write(&path, "{ this is not json").unwrap();

        let (cfg, err) = Config::load_from(&path);
        assert!(cfg.devices.is_empty(), "nothing could be recovered");
        let err = err.expect("a corrupt config must report an error");
        assert!(
            err.contains("unreadable"),
            "the error must say what happened: {err}"
        );

        // The original bytes must survive so the keys can be recovered by hand.
        let aside = path.with_extension("json.corrupt");
        assert!(
            aside.exists(),
            "the broken file must be kept, not discarded"
        );
        assert_eq!(
            std::fs::read_to_string(&aside).unwrap(),
            "{ this is not json"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A preset name from a hand-edited config must not be able to inject
    /// markup into the popover.
    ///
    /// The page escapes preset names where it paints them, but the name is also
    /// an IPC handle, so it is constrained on load as well. Two layers, because
    /// this is the one string in config that reaches `innerHTML`.
    #[test]
    fn a_preset_name_from_a_hand_edited_config_is_sanitized() {
        let text = r#"{"devices":{},"active":null,"presets":[
            {"name":"<img src=x onerror=alert(1)>","brightness":10,"temp":0},
            {"name":"Preset 2","brightness":20,"temp":0}
        ]}"#;
        let cfg: Config = serde_json::from_str(text).unwrap();
        let cfg = cfg.sanitized();

        assert!(
            !cfg.presets[0].name.contains('<'),
            "markup must not survive into a preset name: {:?}",
            cfg.presets[0].name
        );
        assert!(
            cfg.presets[0].name.len() <= 40,
            "a long name would wreck the fixed-width bar"
        );
        // A legitimate name is untouched.
        assert_eq!(cfg.presets[1].name, "Preset 2");
    }

    /// An empty or whitespace-only preset name cannot be addressed over IPC, so
    /// it is given the name it would have had on save.
    #[test]
    fn a_blank_preset_name_is_given_a_usable_one() {
        let text = r#"{"devices":{},"active":null,"presets":[
            {"name":"   ","brightness":10,"temp":0}
        ]}"#;
        let cfg: Config = serde_json::from_str::<Config>(text).unwrap().sanitized();
        assert_eq!(cfg.presets[0].name, "Preset 1");
    }

    /// Control characters are stripped: they would corrupt the row rather than
    /// execute anything, but they are never legitimate in a generated name.
    #[test]
    fn control_characters_are_stripped_from_preset_names() {
        let text = "{\"devices\":{},\"active\":null,\"presets\":[{\"name\":\"Pre\\u0000set\\n 1\",\"brightness\":10,\"temp\":0}]}";
        let cfg: Config = serde_json::from_str::<Config>(text).unwrap().sanitized();
        assert!(!cfg.presets[0].name.contains('\u{0}'));
        assert!(!cfg.presets[0].name.contains('\n'));
    }

    /// No file at all is the ordinary first run and must stay quiet.
    #[test]
    fn a_missing_config_is_not_an_error() {
        let dir = std::env::temp_dir().join(format!("lumen-cfg-missing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");

        let (cfg, err) = Config::load_from(&path);
        assert!(cfg.devices.is_empty());
        assert!(err.is_none(), "a first run must not report an error");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
