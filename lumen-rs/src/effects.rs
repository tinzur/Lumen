//! Local dynamic modes for the Scene tab.
//!
//! These are Lumen's own palettes, stepped by the worker. They are **not** Tuya
//! cloud scenes and do not try to reproduce them: the cloud drives its effects
//! server-side with palettes that cannot be read or replayed locally. Same kind
//! of motion, our colours.

use std::time::Duration;

/// One held colour. `hue` is degrees, `sat`/`val` are 0-100 like the rest of
/// the IPC surface; the Tuya write scales them itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub hue: u16,
    pub sat: u8,
    pub val: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Effect {
    pub name: &'static str,
    pub icon: &'static str,
    /// How long one step is held. The whole loop is `step_ms * steps.len()`.
    pub step_ms: u64,
    pub steps: &'static [Step],
}

const fn s(hue: u16, sat: u8, val: u8) -> Step {
    Step { hue, sat, val }
}

/// Slow drift through the spectrum: 12 hues, one second each, 12s round.
const COLOURFUL: &[Step] = &[
    s(0, 90, 85),
    s(30, 90, 85),
    s(60, 90, 85),
    s(90, 90, 85),
    s(120, 90, 85),
    s(150, 90, 85),
    s(180, 90, 85),
    s(210, 90, 85),
    s(240, 90, 85),
    s(270, 90, 85),
    s(300, 90, 85),
    s(330, 90, 85),
];

/// Fast saturated jumps on thirds of the wheel: 6 steps, 400ms each, 2.4s.
const DAZZLING: &[Step] = &[
    s(0, 100, 100),
    s(120, 100, 100),
    s(240, 100, 100),
    s(60, 100, 100),
    s(180, 100, 100),
    s(300, 100, 100),
];

/// Slow two-tone fade between magenta and amber with a breath in brightness:
/// 12 steps, 800ms each, 9.6s round. The hues move one way and then back, so
/// the loop point is not a visible jump.
const GORGEOUS: &[Step] = &[
    s(310, 85, 80),
    s(328, 85, 88),
    s(346, 85, 96),
    s(4, 85, 100),
    s(22, 85, 96),
    s(40, 85, 88),
    s(40, 85, 80),
    s(22, 85, 88),
    s(4, 85, 96),
    s(346, 85, 100),
    s(328, 85, 96),
    s(310, 85, 88),
];

/// Northern lights drift: emerald, teal, cobalt, violet and back.
const AURORA: &[Step] = &[
    s(150, 88, 75),
    s(168, 90, 85),
    s(186, 92, 90),
    s(210, 90, 85),
    s(245, 88, 78),
    s(272, 85, 72),
    s(245, 88, 78),
    s(210, 90, 85),
    s(186, 92, 90),
    s(168, 90, 85),
];

/// Warm golden-hour sunset to twilight rose and back.
const SUNSET: &[Step] = &[
    s(36, 92, 95),
    s(26, 95, 90),
    s(14, 95, 85),
    s(2, 90, 78),
    s(344, 85, 70),
    s(328, 82, 62),
    s(344, 85, 70),
    s(2, 90, 78),
    s(14, 95, 85),
    s(26, 95, 90),
];

/// Deep sea shimmer: aqua, sky, ocean blue, and back.
const OCEAN: &[Step] = &[
    s(182, 85, 75),
    s(194, 90, 82),
    s(208, 95, 88),
    s(222, 95, 82),
    s(235, 92, 70),
    s(222, 95, 78),
    s(208, 95, 88),
    s(194, 90, 82),
];

/// Cozy candle ember flicker: warm orange hues with organic brightness dips.
const CANDLE: &[Step] = &[
    s(28, 92, 72),
    s(24, 95, 52),
    s(32, 90, 80),
    s(26, 94, 60),
    s(34, 88, 76),
    s(22, 96, 44),
    s(30, 92, 68),
    s(27, 94, 58),
];

/// High-energy vivid party shifts across contrasting hues.
const PARTY: &[Step] = &[
    s(330, 100, 100),
    s(195, 100, 100),
    s(45, 100, 100),
    s(275, 100, 100),
    s(135, 100, 100),
    s(10, 100, 100),
];

pub const EFFECTS: [Effect; 8] = [
    Effect {
        name: "Colourful",
        icon: "🌈",
        step_ms: 1000,
        steps: COLOURFUL,
    },
    Effect {
        name: "Dazzling",
        icon: "✨",
        step_ms: 400,
        steps: DAZZLING,
    },
    Effect {
        name: "Gorgeous",
        icon: "💫",
        step_ms: 800,
        steps: GORGEOUS,
    },
    Effect {
        name: "Aurora",
        icon: "🌌",
        step_ms: 900,
        steps: AURORA,
    },
    Effect {
        name: "Sunset",
        icon: "🌅",
        step_ms: 1100,
        steps: SUNSET,
    },
    Effect {
        name: "Ocean",
        icon: "🌊",
        step_ms: 950,
        steps: OCEAN,
    },
    Effect {
        name: "Candle",
        icon: "🕯️",
        step_ms: 260,
        steps: CANDLE,
    },
    Effect {
        name: "Party",
        icon: "🎉",
        step_ms: 300,
        steps: PARTY,
    },
];

/// Case-insensitive lookup, because the name crosses IPC as a string.
pub fn find(name: &str) -> Option<&'static Effect> {
    EFFECTS.iter().find(|e| e.name.eq_ignore_ascii_case(name))
}

/// Index of the step held at `elapsed`. Pure, so the timing is testable without
/// a worker thread or a bulb.
pub fn step_index(effect: &Effect, elapsed: Duration) -> usize {
    debug_assert!(!effect.steps.is_empty());
    debug_assert!(effect.step_ms > 0);
    let step_ms = effect.step_ms.max(1);
    (elapsed.as_millis() as u64 / step_ms) as usize % effect.steps.len()
}

pub fn step_at(effect: &Effect, elapsed: Duration) -> Step {
    effect.steps[step_index(effect, elapsed)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_effect_is_well_formed() {
        for effect in EFFECTS {
            assert!(!effect.steps.is_empty(), "{} has no steps", effect.name);
            assert!(effect.step_ms > 0, "{} has no duration", effect.name);
            for step in effect.steps {
                assert!(step.hue < 360, "{} hue out of range", effect.name);
                assert!(step.sat <= 100, "{} saturation out of range", effect.name);
                assert!(step.val <= 100, "{} value out of range", effect.name);
            }
        }
    }

    #[test]
    fn steps_are_held_for_their_duration_and_then_wrap() {
        let effect = find("Dazzling").expect("Dazzling exists");
        assert_eq!(step_at(effect, Duration::ZERO), effect.steps[0]);
        // 399ms is still step 0; 400ms moves on.
        assert_eq!(step_index(effect, Duration::from_millis(399)), 0);
        assert_eq!(step_index(effect, Duration::from_millis(400)), 1);
        // One full loop returns to the start.
        let loop_ms = effect.step_ms * effect.steps.len() as u64;
        assert_eq!(step_index(effect, Duration::from_millis(loop_ms)), 0);
        assert_eq!(
            step_index(effect, Duration::from_millis(loop_ms - 1)),
            effect.steps.len() - 1
        );
    }

    #[test]
    fn lookup_is_case_insensitive_and_rejects_unknown_names() {
        assert_eq!(find("colourful").map(|e| e.name), Some("Colourful"));
        assert_eq!(find("GORGEOUS").map(|e| e.name), Some("Gorgeous"));
        assert!(find("Dazzel").is_none());
    }
}
