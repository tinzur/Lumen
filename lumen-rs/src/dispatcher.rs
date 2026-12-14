//! Dispatches UI commands to the light controller and calculates new states.

use crate::device::{Device, LightState, Scene, SCENES};
use crate::ipc::Cmd;
use crate::protocol::Result;

pub trait LightController {
    fn turn_on(&mut self) -> Result<()>;
    fn turn_off(&mut self) -> Result<()>;
    fn set_brightness(&mut self, pct: u8) -> Result<()>;
    fn set_temp(&mut self, pct: u8) -> Result<()>;
    fn set_colour(&mut self, hue: f64, sat: f64, val: f64) -> Result<()>;
    fn apply_scene(&mut self, scene: &Scene) -> Result<()>;
}

impl LightController for Device {
    fn turn_on(&mut self) -> Result<()> {
        self.turn_on()
    }
    fn turn_off(&mut self) -> Result<()> {
        self.turn_off()
    }
    fn set_brightness(&mut self, pct: u8) -> Result<()> {
        self.set_brightness(pct)
    }
    fn set_temp(&mut self, pct: u8) -> Result<()> {
        self.set_temp(pct)
    }
    fn set_colour(&mut self, hue: f64, sat: f64, val: f64) -> Result<()> {
        self.set_colour(hue, sat, val)
    }
    fn apply_scene(&mut self, scene: &Scene) -> Result<()> {
        self.apply_scene(scene)
    }
}

#[allow(dead_code)]
pub const KELVIN_MIN: u32 = 2700;
#[allow(dead_code)]
pub const KELVIN_MAX: u32 = 6500;

/// Map percentage (0 = 2700K warm, 100 = 6500K cool) to Kelvin.
#[allow(dead_code)]
pub fn pct_to_kelvin(pct: u8) -> u32 {
    let clamped = (pct as u32).min(100);
    KELVIN_MIN + ((KELVIN_MAX - KELVIN_MIN) * clamped) / 100
}

/// Map Kelvin (2700K..=6500K) to percentage (0..=100).
#[allow(dead_code)]
pub fn kelvin_to_pct(kelvin: u32) -> u8 {
    let clamped = kelvin.clamp(KELVIN_MIN, KELVIN_MAX);
    (((clamped - KELVIN_MIN) * 100) / (KELVIN_MAX - KELVIN_MIN)) as u8
}

/// Apply a command and return the state the bulb should now be in.
///
/// This used to call `dev.state()` after every write, which is a second full
/// command round-trip on top of the write. On a slider drag that doubled the
/// cost of every tick and made the UI wait on the bulb before it could move.
/// The state is now derived from what we just sent: the write either succeeded,
/// in which case these are the values we asked for, or it failed and we return
/// the error. The periodic poll is still the authority and corrects any drift.
pub fn dispatch<C: LightController>(
    cmd: &Cmd,
    dev: &mut C,
    cached: &LightState,
) -> Result<Option<LightState>> {
    // Everything the bulb is not being told about stays as it was.
    let mut next = cached.clone();
    match cmd {
        Cmd::TogglePower => {
            if cached.on {
                dev.turn_off()?;
                next.on = false;
            } else {
                dev.turn_on()?;
                next.on = true;
            }
            Ok(Some(next))
        }
        Cmd::SetPower { on } => {
            if *on {
                dev.turn_on()?;
            } else {
                dev.turn_off()?;
            }
            next.on = *on;
            Ok(Some(next))
        }
        Cmd::SetBrightness { percent } => {
            let clamped = (*percent).min(100);
            dev.set_brightness(clamped)?;
            next.on = true;
            next.brightness = clamped;
            Ok(Some(next))
        }
        Cmd::SetTemp { percent } => {
            let clamped = (*percent).min(100);
            dev.set_temp(clamped)?;
            next.on = true;
            next.mode = "white".into();
            next.temp = clamped;
            Ok(Some(next))
        }
        Cmd::SetColour { hue, sat, val } => {
            let sat_scaled = (*sat as f64 / 100.0) * 1000.0;
            let val_scaled = (*val as f64 / 100.0) * 1000.0;
            dev.set_colour(*hue as f64, sat_scaled, val_scaled)?;
            next.on = true;
            next.mode = "colour".into();
            next.hue = *hue as f64;
            next.sat = sat_scaled;
            next.val = val_scaled;
            next.rgb = crate::device::hsv_to_rgb(*hue as f64, sat_scaled, val_scaled);
            Ok(Some(next))
        }
        Cmd::ApplyScene { name } => {
            if let Some(scene) = SCENES.iter().find(|s| s.name.eq_ignore_ascii_case(name)) {
                dev.apply_scene(scene)?;
                next.on = true;
                next.mode = "white".into();
                next.brightness = scene.bright;
                next.temp = scene.temp;
                Ok(Some(next))
            } else {
                Err(crate::protocol::TuyaError(format!("unknown scene: {name}")))
            }
        }
        Cmd::QuitApp => {
            std::process::exit(0);
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockLight {
        state: LightState,
        turn_on_called: bool,
        turn_off_called: bool,
        apply_scene_called: bool,
        applied_scene: Option<String>,
    }

    impl MockLight {
        fn new(on: bool) -> Self {
            Self {
                state: LightState {
                    on,
                    ..Default::default()
                },
                turn_on_called: false,
                turn_off_called: false,
                apply_scene_called: false,
                applied_scene: None,
            }
        }
    }

    impl LightController for MockLight {
        fn turn_on(&mut self) -> Result<()> {
            self.turn_on_called = true;
            self.state.on = true;
            Ok(())
        }
        fn turn_off(&mut self) -> Result<()> {
            self.turn_off_called = true;
            self.state.on = false;
            Ok(())
        }
        fn set_brightness(&mut self, pct: u8) -> Result<()> {
            self.state.on = true;
            self.state.brightness = pct.min(100);
            Ok(())
        }
        fn set_temp(&mut self, pct: u8) -> Result<()> {
            self.state.on = true;
            self.state.mode = "white".into();
            self.state.temp = pct.min(100);
            Ok(())
        }
        fn set_colour(&mut self, hue: f64, sat: f64, val: f64) -> Result<()> {
            self.state.hue = hue;
            self.state.sat = sat;
            self.state.val = val;
            Ok(())
        }
        fn apply_scene(&mut self, scene: &Scene) -> Result<()> {
            self.apply_scene_called = true;
            self.applied_scene = Some(scene.name.into());
            self.state.on = true;
            self.state.mode = "white".into();
            self.state.brightness = scene.bright;
            self.state.temp = scene.temp;
            Ok(())
        }
    }

    #[test]
    fn dispatch_toggle_turns_on_when_off() {
        let mut mock = MockLight::new(false);
        let cached = mock.state.clone();
        let updated = dispatch(&Cmd::TogglePower, &mut mock, &cached).expect("dispatch ok");
        assert!(mock.turn_on_called);
        assert!(!mock.turn_off_called);
        assert!(updated.unwrap().on);
    }

    #[test]
    fn dispatch_toggle_turns_off_when_on() {
        let mut mock = MockLight::new(true);
        let cached = mock.state.clone();
        let updated = dispatch(&Cmd::TogglePower, &mut mock, &cached).expect("dispatch ok");
        assert!(mock.turn_off_called);
        assert!(!mock.turn_on_called);
        assert!(!updated.unwrap().on);
    }

    #[test]
    fn dispatch_set_colour_scales_sat_and_val_to_thousandths() {
        let mut mock = MockLight::new(false);
        let cached = mock.state.clone();
        let updated = dispatch(
            &Cmd::SetColour {
                hue: 220,
                sat: 75,
                val: 50,
            },
            &mut mock,
            &cached,
        )
        .expect("dispatch ok");

        // hue passes through; sat/val are scaled from 0-100 percent to 0-1000.
        assert_eq!(mock.state.hue, 220.0);
        assert_eq!(mock.state.sat, 750.0);
        assert_eq!(mock.state.val, 500.0);
        assert!(updated.is_some());
    }

    struct FailingLight;

    impl LightController for FailingLight {
        fn turn_on(&mut self) -> Result<()> {
            Err(crate::protocol::TuyaError("network timeout".into()))
        }
        fn turn_off(&mut self) -> Result<()> {
            Err(crate::protocol::TuyaError("network timeout".into()))
        }
        fn set_brightness(&mut self, _pct: u8) -> Result<()> {
            Err(crate::protocol::TuyaError("network timeout".into()))
        }
        fn set_temp(&mut self, _pct: u8) -> Result<()> {
            Err(crate::protocol::TuyaError("network timeout".into()))
        }
        fn set_colour(&mut self, _h: f64, _s: f64, _v: f64) -> Result<()> {
            Err(crate::protocol::TuyaError("network timeout".into()))
        }
        fn apply_scene(&mut self, _scene: &Scene) -> Result<()> {
            Err(crate::protocol::TuyaError("network timeout".into()))
        }
    }

    #[test]
    fn dispatch_returns_error_when_device_unreachable() {
        let mut failing = FailingLight;
        let cached = LightState::default();
        let result = dispatch(&Cmd::TogglePower, &mut failing, &cached);
        assert!(result.is_err());
        assert_eq!(result.unwrap_err().0, "network timeout");
    }

    #[test]
    fn dispatch_set_brightness_turns_on_light_and_updates_state() {
        let mut mock = MockLight::new(false);
        let cached = mock.state.clone();
        let updated = dispatch(&Cmd::SetBrightness { percent: 75 }, &mut mock, &cached)
            .expect("dispatch set_brightness ok");
        let s = updated.unwrap();
        assert!(s.on, "setting brightness must turn light on");
        assert_eq!(s.brightness, 75);
    }

    #[test]
    fn dispatch_set_temp_switches_to_white_and_turns_on() {
        let mut mock = MockLight::new(false);
        mock.state.mode = "colour".into();
        let cached = mock.state.clone();
        let updated = dispatch(&Cmd::SetTemp { percent: 40 }, &mut mock, &cached)
            .expect("dispatch set_temp ok");
        let s = updated.unwrap();
        assert!(s.on, "setting temp must turn light on");
        assert_eq!(s.mode, "white", "setting temp must switch mode to white");
        assert_eq!(s.temp, 40);
    }

    #[test]
    fn kelvin_scaling_math() {
        assert_eq!(pct_to_kelvin(0), 2700);
        assert_eq!(pct_to_kelvin(50), 4600);
        assert_eq!(pct_to_kelvin(100), 6500);

        assert_eq!(kelvin_to_pct(2700), 0);
        assert_eq!(kelvin_to_pct(4600), 50);
        assert_eq!(kelvin_to_pct(6500), 100);
    }

    #[test]
    fn dispatch_apply_scene_applies_all_scenes_and_turns_on() {
        for scene in SCENES.iter() {
            let mut mock = MockLight::new(false);
            let cached = mock.state.clone();
            let updated = dispatch(
                &Cmd::ApplyScene {
                    name: scene.name.into(),
                },
                &mut mock,
                &cached,
            )
            .expect("dispatch apply_scene ok");

            assert!(
                mock.apply_scene_called,
                "apply_scene should be called for {}",
                scene.name
            );
            assert_eq!(
                mock.applied_scene.as_deref(),
                Some(scene.name),
                "scene name must match for {}",
                scene.name
            );
            let s = updated.unwrap();
            assert!(s.on, "applying {} must turn light on", scene.name);
            assert_eq!(
                s.mode, "white",
                "applying {} must switch to white mode",
                scene.name
            );
            assert_eq!(
                s.brightness, scene.bright,
                "brightness must match scene preset for {}",
                scene.name
            );
            assert_eq!(
                s.temp, scene.temp,
                "temp must match scene preset for {}",
                scene.name
            );
        }
    }

    #[test]
    fn dispatch_apply_scene_unknown_scene_returns_error() {
        let mut mock = MockLight::new(false);
        let cached = mock.state.clone();
        let result = dispatch(
            &Cmd::ApplyScene {
                name: "NoSuchScene".into(),
            },
            &mut mock,
            &cached,
        );
        assert!(result.is_err(), "unknown scene must error");
        assert!(
            !mock.apply_scene_called,
            "apply_scene must not be called for unknown scene"
        );
    }

    #[test]
    fn dispatch_set_power_sets_explicit_state() {
        let mut mock = MockLight::new(true);
        let cached = mock.state.clone();
        let updated = dispatch(&Cmd::SetPower { on: false }, &mut mock, &cached)
            .expect("dispatch set_power off ok")
            .unwrap();
        assert!(mock.turn_off_called);
        assert!(!updated.on);

        let updated_on = dispatch(&Cmd::SetPower { on: true }, &mut mock, &updated)
            .expect("dispatch set_power on ok")
            .unwrap();
        assert!(mock.turn_on_called);
        assert!(updated_on.on);
    }
}
