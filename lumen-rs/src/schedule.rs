//! Schedule & circadian rhythm engine.
//!
//! Provides deterministic, time-of-day based lighting targets for the
//! Circadian Rhythm mode, plus countdown-timer helpers. All math is pure
//! so it can be unit-tested headlessly without a clock or hardware.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// Minutes since midnight (0..=1439) -> (kelvin, brightness_pct).
///
/// Circadian curve per spec:
///   - 21:00–06:00 : Night light        (2200 K, 10% brightness)
///   - 06:00–09:00 : Sunrise transition (2700 K, 20% → 60% brightness)
///   - 09:00–17:00 : Workday daylight   (5500→6500 K, 100% brightness)
///   - 17:00–21:00 : Evening wind-down  (3500→2700 K, 60% → 30% brightness)
pub fn circadian_target(minutes_since_midnight: u32) -> (u32, u8) {
    let m = minutes_since_midnight % 1440;

    // Night: 21:00 (1260) through midnight, up to 06:00 (360).
    if !(360..1260).contains(&m) {
        return (2200, 10);
    }

    // Sunrise: 06:00 (360) .. 09:00 (540): 2700 K, brightness 20 -> 60.
    if m < 540 {
        let t = (m - 360) as f64 / 180.0;
        let brightness = (20.0 + t * 40.0).round() as u8;
        return (2700, brightness.clamp(1, 100));
    }

    // Workday: 09:00 (540) .. 17:00 (1020): 5500 -> 6500 K, brightness 100.
    if m < 1020 {
        let t = (m - 540) as f64 / 480.0;
        let kelvin = (5500.0 + t * 1000.0).round() as u32;
        return (kelvin.clamp(2700, 6500), 100);
    }

    // Evening: 17:00 (1020) .. 21:00 (1260): 3500 -> 2700 K, 60% -> 30%.
    let t = (m - 1020) as f64 / 240.0;
    let kelvin = (3500.0 - t * 800.0).round() as u32;
    let brightness = (60.0 - t * 30.0).round() as u8;
    (kelvin.clamp(2700, 3500), brightness.clamp(30, 60))
}

/// Seconds remaining until `end`. Returns 0 once `end` has passed.
pub fn countdown_remaining_seconds(end: Instant, now: Instant) -> u32 {
    if now >= end {
        return 0;
    }
    end.duration_since(now).as_secs() as u32
}

/// Convert a UTC unix timestamp to local minutes since midnight (0..=1439),
/// applying the given UTC offset in seconds. Pure, so day-boundary and
/// timezone behaviour can be tested without touching the system clock.
pub fn minutes_since_midnight(utc_secs: u64, utc_offset_secs: i32) -> u32 {
    let local_secs = utc_secs as i64 + utc_offset_secs as i64;
    (local_secs.rem_euclid(86_400) / 60) as u32
}

/// Parse a `+HHMM` / `-HHMM` (or `+HH:MM`) offset string into seconds.
#[cfg(any(not(target_os = "macos"), test))]
pub fn parse_utc_offset_hhmm(raw: &str) -> Option<i32> {
    let s = raw.trim();
    let (sign, rest) = match s.as_bytes().first()? {
        b'+' => (1i32, &s[1..]),
        b'-' => (-1i32, &s[1..]),
        _ => return None,
    };
    let digits: String = rest.chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i32 = digits[0..2].parse().ok()?;
    let mins: i32 = digits[2..4].parse().ok()?;
    if hours > 23 || mins > 59 {
        return None;
    }
    Some(sign * (hours * 3600 + mins * 60))
}

/// The system timezone's current offset from UTC, in seconds.
#[cfg(target_os = "macos")]
pub fn local_utc_offset_seconds() -> i32 {
    objc2_foundation::NSTimeZone::localTimeZone().secondsFromGMT() as i32
}

/// The system timezone's current offset from UTC, in seconds.
///
/// Uses `date +%z` so the crate stays free of a `libc` or `chrono` dependency
/// on Linux, matching how `EchoOff` invokes `stty`.
#[cfg(not(target_os = "macos"))]
pub fn local_utc_offset_seconds() -> i32 {
    std::process::Command::new("date")
        .arg("+%z")
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|s| parse_utc_offset_hhmm(&s))
        .unwrap_or(0)
}

/// Current local wall-clock minutes since midnight (0..=1439), used to drive
/// the circadian curve from the system clock.
pub fn now_minutes_since_midnight_local() -> u32 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    minutes_since_midnight(secs, local_utc_offset_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    // ---- Circadian curve boundaries ----

    #[test]
    fn circadian_midnight_is_night() {
        let (k, b) = circadian_target(0);
        assert_eq!((k, b), (2200, 10));
    }

    #[test]
    fn circadian_six_am_is_sunrise_start() {
        let (k, b) = circadian_target(360);
        assert_eq!((k, b), (2700, 20));
    }

    #[test]
    fn circadian_seven_thirty_is_sunrise_mid() {
        // 07:30 = 450 min, halfway through sunrise: brightness (20+60)/2 = 40.
        let (k, b) = circadian_target(450);
        assert_eq!(k, 2700);
        assert_eq!(b, 40);
    }

    #[test]
    fn circadian_nine_am_is_workday_start() {
        let (k, b) = circadian_target(540);
        assert_eq!((k, b), (5500, 100));
    }

    #[test]
    fn circadian_one_pm_is_workday_mid() {
        // 13:00 = 780 min, halfway through workday: kelvin (5500+6500)/2 = 6000.
        let (k, b) = circadian_target(780);
        assert_eq!((k, b), (6000, 100));
    }

    #[test]
    fn circadian_five_pm_is_evening_start() {
        let (k, b) = circadian_target(1020);
        assert_eq!((k, b), (3500, 60));
    }

    #[test]
    fn circadian_seven_pm_is_evening_mid() {
        // 19:00 = 1140 min, halfway through evening: kelvin (3500+2700)/2 = 3100,
        // brightness (60+30)/2 = 45.
        let (k, b) = circadian_target(1140);
        assert_eq!((k, b), (3100, 45));
    }

    #[test]
    fn circadian_nine_pm_is_night() {
        let (k, b) = circadian_target(1260);
        assert_eq!((k, b), (2200, 10));
    }

    #[test]
    fn circadian_wraps_past_midnight() {
        // 23:59 = 1439 min -> night.
        let (k, b) = circadian_target(1439);
        assert_eq!((k, b), (2200, 10));
    }

    #[test]
    fn circadian_clamps_out_of_range_minutes() {
        // 1500 min > 1440 should wrap modulo 1440 -> 60 min = 01:00 -> night.
        let (k, b) = circadian_target(1500);
        assert_eq!((k, b), (2200, 10));
    }

    // ---- Local-time conversion ----

    #[test]
    fn minutes_since_midnight_applies_positive_offset() {
        // 12:00 UTC at UTC+05:30 is 17:30 local.
        assert_eq!(
            minutes_since_midnight(12 * 3600, 5 * 3600 + 1800),
            17 * 60 + 30
        );
    }

    #[test]
    fn minutes_since_midnight_applies_negative_offset_across_day_boundary() {
        // 01:00 UTC at UTC-02:00 is 23:00 the previous day.
        assert_eq!(minutes_since_midnight(3600, -7200), 23 * 60);
    }

    #[test]
    fn minutes_since_midnight_wraps_forward_past_midnight() {
        // 23:30 UTC at UTC+01:00 is 00:30 the next day.
        assert_eq!(minutes_since_midnight(23 * 3600 + 1800, 3600), 30);
    }

    // ---- Countdown helpers ----

    #[test]
    fn countdown_remaining_in_future() {
        let now = Instant::now();
        let end = now + Duration::from_secs(90);
        assert_eq!(countdown_remaining_seconds(end, now), 90);
    }

    #[test]
    fn countdown_remaining_zero_when_expired() {
        let now = Instant::now();
        let end = now - Duration::from_secs(10);
        assert_eq!(countdown_remaining_seconds(end, now), 0);
    }

    #[test]
    fn countdown_remaining_exactly_at_boundary() {
        let now = Instant::now();
        let end = now;
        assert_eq!(countdown_remaining_seconds(end, now), 0);
    }

    #[test]
    fn parses_utc_offset_strings() {
        assert_eq!(parse_utc_offset_hhmm("+0530\n"), Some(5 * 3600 + 1800));
        assert_eq!(parse_utc_offset_hhmm("-04:00"), Some(-4 * 3600));
        assert_eq!(parse_utc_offset_hhmm("+0000"), Some(0));
        assert_eq!(parse_utc_offset_hhmm("invalid"), None);
    }
}
