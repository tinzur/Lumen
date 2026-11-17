//! Latency instrumentation, off unless asked for.
//!
//! Answers "how long does a command actually take" without putting numbers in
//! the UI. Everything goes to stderr, which is where `run_lumen.sh` and the
//! unified log already collect it.
//!
//! Turn it on with `./run_lumen.sh --trace`, or `LUMEN_TRACE=1 lumen app`.
//! `lumen bench` always traces, because measuring is the whole point there.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Read the environment once and remember the answer.
pub fn enabled() -> bool {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        // `force_enable` may have already won; do not undo it.
        if !ENABLED.load(Ordering::Relaxed) {
            ENABLED.store(std::env::var_os("LUMEN_TRACE").is_some(), Ordering::Relaxed);
        }
    });
    ENABLED.load(Ordering::Relaxed)
}

/// Turn tracing on regardless of the environment, for `lumen bench`.
pub fn force_enable() {
    ENABLED.store(true, Ordering::Relaxed);
}

/// Print a summary line every this many samples per label.
const SUMMARY_EVERY: u64 = 50;
/// How many samples to keep for percentiles.
const SAMPLES: usize = 256;

#[derive(Default)]
struct Stats {
    count: u64,
    total_us: u128,
    min_us: u128,
    max_us: u128,
    samples: Vec<u128>,
}

fn stats() -> &'static Mutex<HashMap<&'static str, Stats>> {
    static S: OnceLock<Mutex<HashMap<&'static str, Stats>>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Record one measurement and print it.
pub fn record(label: &'static str, us: u128) {
    if !enabled() {
        return;
    }
    eprintln!("[trace] {label:<26} {:>8.2} ms", us as f64 / 1000.0);

    let Ok(mut map) = stats().lock() else {
        return;
    };
    let s = map.entry(label).or_default();
    if s.count == 0 || us < s.min_us {
        s.min_us = us;
    }
    if us > s.max_us {
        s.max_us = us;
    }
    s.count += 1;
    s.total_us += us;
    if s.samples.len() < SAMPLES {
        s.samples.push(us);
    }
    if s.count % SUMMARY_EVERY == 0 {
        eprintln!(
            "[trace] -- {label}: n={} avg={:.2} p50={:.2} p95={:.2} max={:.2} ms",
            s.count,
            s.total_us as f64 / s.count as f64 / 1000.0,
            percentile(&s.samples, 50.0) as f64 / 1000.0,
            percentile(&s.samples, 95.0) as f64 / 1000.0,
            s.max_us as f64 / 1000.0,
        );
    }
}

/// Nearest-rank percentile over a sample set.
pub fn percentile(samples: &[u128], p: f64) -> u128 {
    if samples.is_empty() {
        return 0;
    }
    let mut v = samples.to_vec();
    v.sort_unstable();
    let idx = ((p / 100.0) * (v.len() - 1) as f64).round() as usize;
    v[idx.min(v.len() - 1)]
}

/// Times a block and records it when dropped.
///
/// When tracing is off this costs one branch and holds no timer, so it can stay
/// in the hot path.
pub struct Span {
    label: &'static str,
    start: Option<Instant>,
}

impl Span {
    pub fn new(label: &'static str) -> Self {
        Self {
            label,
            start: enabled().then(Instant::now),
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            record(self.label, start.elapsed().as_micros());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentile_picks_the_nearest_rank() {
        let samples = [10u128, 20, 30, 40, 50];
        assert_eq!(percentile(&samples, 0.0), 10);
        assert_eq!(percentile(&samples, 50.0), 30);
        assert_eq!(percentile(&samples, 100.0), 50);
    }

    #[test]
    fn percentile_of_nothing_is_zero() {
        assert_eq!(percentile(&[], 95.0), 0);
    }

    #[test]
    fn a_disabled_span_holds_no_timer() {
        // Tracing is off in tests unless something forced it, so the span must
        // be inert rather than recording noise into the global table.
        if !enabled() {
            let span = Span::new("test");
            assert!(span.start.is_none());
        }
    }
}
