//! Lumen — menu bar control for Tuya smart lights over the local network.

mod audio;
mod config;
mod device;
mod discovery;
mod dispatcher;
mod effects;
#[cfg(target_os = "macos")]
mod hotkey;
#[cfg(target_os = "macos")]
mod icon;
mod ipc;
#[cfg(target_os = "macos")]
mod popover;
mod protocol;
mod schedule;
#[cfg(any(target_os = "macos", test))]
mod single_instance;
mod trace;
mod ui;
mod web;

#[cfg(target_os = "macos")]
use std::sync::mpsc::channel;
use std::time::Duration;

use config::Config;
use device::{Device, DeviceRecord, COLOURS, SCENES};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        None | Some("app") => run_app(),
        Some("serve") => cmd_serve(&args),
        Some("pair") => cmd_pair(),
        Some("scan") => cmd_scan(),
        Some("status") => cmd_status(),
        Some("on") => cmd_simple(|d| d.turn_on()),
        Some("off") => cmd_simple(|d| d.turn_off()),
        Some("white") => cmd_simple(|d| d.set_white()),
        Some("bright") => cmd_num(&args, |d, v| d.set_brightness(v)),
        Some("temp") => cmd_num(&args, |d, v| d.set_temp(v)),
        Some("scene") => cmd_scene(&args),
        Some("colour") | Some("color") => cmd_colour(&args),
        Some("devices") => cmd_devices(),
        Some("selftest") => cmd_selftest(),
        Some("bench") => cmd_bench(&args),
        Some("help") | Some("-h") | Some("--help") => {
            print_help();
            0
        }
        Some(other) => {
            eprintln!("unknown command: {other}\n");
            print_help();
            1
        }
    };
    std::process::exit(code);
}

fn print_help() {
    println!(
        "lumen — local control for Tuya smart lights

USAGE:
  lumen [command]

COMMANDS:
  app                run the menu bar app on macOS, or web server on Linux (default)
  serve [options]    run the self-hosted web UI (--port 8795, --bind 0.0.0.0, --username, --password)
  pair               discover a device and store its local key
  scan               list Tuya devices on the network
  status             print current state as JSON
  on | off           power
  white              switch to white mode
  bright <0-100>     set brightness
  temp <0-100>       set white temperature (0 warm, 100 cool)
  scene <name>       apply a scene
  colour <name>      set a colour
  devices            list paired devices
  bench [n] [stale_wait_s]  measure command latency; add a wait (seconds) to also measure the stale-socket path
  selftest           build the tray icon and popover, then exit
  help               this message

SCENES:  {}
COLOURS: {}",
        SCENES.iter().map(|s| s.name).collect::<Vec<_>>().join(", "),
        COLOURS
            .iter()
            .map(|(n, _)| *n)
            .collect::<Vec<_>>()
            .join(", ")
    );
}

fn load_device() -> Result<Device, String> {
    let cfg = Config::load();
    let rec = cfg
        .active_device()
        .cloned()
        .ok_or_else(|| "No device paired. Run: lumen pair".to_string())?;
    Ok(Device::new(rec))
}

fn cmd_scan() -> i32 {
    println!("Scanning for Tuya devices (8s)…");
    match discovery::scan(8) {
        Ok(found) if found.is_empty() => {
            println!("No devices found. Check the light is on and on the same Wi-Fi.");
            1
        }
        Ok(found) => {
            for d in found {
                println!(
                    "  id       {}\n  ip       {}\n  version  {}\n  product  {}\n",
                    d.id,
                    d.ip,
                    d.version,
                    if d.product_key.is_empty() {
                        "unknown"
                    } else {
                        &d.product_key
                    }
                );
            }
            0
        }
        Err(e) => {
            eprintln!("scan failed: {e}");
            1
        }
    }
}

/// Turns terminal echo off for the lifetime of the value, and back on when
/// dropped. A no-op when stdin is not a terminal, so piped input still works.
///
/// Uses `stty` rather than a termios FFI call: it keeps the crate free of a
/// libc dependency for one small job, and `stty` is present on every macOS
/// install. If it fails, the key is echoed as before -- annoying, not broken.
struct EchoOff {
    active: bool,
}

impl EchoOff {
    fn new() -> Self {
        use std::io::IsTerminal;
        if !std::io::stdin().is_terminal() {
            return Self { active: false };
        }
        let active = std::process::Command::new("stty")
            .arg("-echo")
            .stdin(std::process::Stdio::inherit())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        Self { active }
    }
}

impl Drop for EchoOff {
    fn drop(&mut self) {
        if self.active {
            let _ = std::process::Command::new("stty")
                .arg("echo")
                .stdin(std::process::Stdio::inherit())
                .status();
        }
    }
}

fn cmd_pair() -> i32 {
    println!("Scanning for Tuya devices (8s)…");
    let found = match discovery::scan(8) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("scan failed: {e}");
            return 1;
        }
    };
    if found.is_empty() {
        println!("No devices found. Check the light is on and on the same Wi-Fi.");
        return 1;
    }

    let target = &found[0];
    println!("\nFound:");
    for d in &found {
        println!("  {} at {} (v{})", d.id, d.ip, d.version);
    }
    println!("\nUsing {}", target.id);

    println!("\nPaste the local key for this device (16 chars).");
    println!("Get it from https://iot.tuya.com → your project → Devices → Local Key");
    print!("Local key: ");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    // Read without echo when stdin is a terminal. The key is a secret that
    // cannot be rotated without a trip to the Tuya console, and echoing it put
    // it in scrollback and in any session recording. A pipe (scripted use) has
    // no echo to disable and must keep working.
    let _echo = EchoOff::new();
    let mut key = String::new();
    if std::io::stdin().read_line(&mut key).is_err() {
        eprintln!("could not read key");
        return 1;
    }
    drop(_echo);
    println!();
    let key = key.trim().to_string();
    if key.len() != 16 {
        eprintln!("a local key is exactly 16 characters; got {}", key.len());
        return 1;
    }

    let rec = DeviceRecord {
        id: target.id.clone(),
        ip: target.ip.clone(),
        key,
        version: target.version,
        name: "Smart Light".into(),
        dps: Default::default(),
        ranges: Default::default(),
    };

    // Refuse an unsupported protocol version before spending a round-trip on
    // verification. A v3.3/v3.4 bulb would accept the key and then fail every
    // command, because this app only implements v3.5 framing.
    if let Some(reason) = ui::unsupported_version_reason(rec.version) {
        eprintln!("{reason}");
        return 1;
    }

    println!("\nVerifying against the device…");
    let mut dev = Device::new(rec.clone());
    match dev.status() {
        Ok(dps) => {
            println!("Key works. Device reports: {dps}");
            let mut cfg = Config::load();
            cfg.add_device(rec);
            match cfg.save() {
                Ok(()) => {
                    println!("\nPaired and saved to {}", Config::path().display());
                    println!("Start the menu bar app with:  lumen app");
                    0
                }
                Err(e) => {
                    eprintln!("could not save config: {e}");
                    1
                }
            }
        }
        Err(e) => {
            eprintln!("That key did not work: {e}");
            eprintln!(
                "Check the key and that the device is reachable at {}",
                target.ip
            );
            1
        }
    }
}

fn cmd_status() -> i32 {
    match load_device() {
        Ok(mut d) => match d.state() {
            Ok(s) => {
                println!(
                    "{}",
                    serde_json::json!({
                        "on": s.on,
                        "mode": s.mode,
                        "brightness": s.brightness,
                        "temp": s.temp,
                        "hue": s.hue,
                        "rgb": [s.rgb.0, s.rgb.1, s.rgb.2],
                    })
                );
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn cmd_simple<F>(f: F) -> i32
where
    F: FnOnce(&mut Device) -> protocol::Result<()>,
{
    match load_device() {
        Ok(mut d) => match f(&mut d) {
            Ok(()) => {
                println!("ok");
                0
            }
            Err(e) => {
                eprintln!("error: {e}");
                1
            }
        },
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

fn cmd_num<F>(args: &[String], f: F) -> i32
where
    F: FnOnce(&mut Device, u8) -> protocol::Result<()>,
{
    let v: u8 = match args.get(1).and_then(|s| s.parse::<u8>().ok()) {
        Some(v) if v <= 100 => v,
        _ => {
            eprintln!("usage: lumen {} <0-100>", args[0]);
            return 1;
        }
    };
    cmd_simple(|d| f(d, v))
}

fn cmd_scene(args: &[String]) -> i32 {
    let name = match args.get(1) {
        Some(n) => n.to_lowercase(),
        None => {
            eprintln!(
                "usage: lumen scene <{}>",
                SCENES.iter().map(|s| s.name).collect::<Vec<_>>().join("|")
            );
            return 1;
        }
    };
    let idx = match SCENES.iter().position(|s| s.name.to_lowercase() == name) {
        Some(i) => i,
        None => {
            eprintln!("unknown scene: {name}");
            return 1;
        }
    };
    cmd_simple(|d| d.apply_scene(&SCENES[idx]))
}

fn cmd_colour(args: &[String]) -> i32 {
    let name = match args.get(1) {
        Some(n) => n.to_lowercase(),
        None => {
            eprintln!(
                "usage: lumen colour <{}>",
                COLOURS
                    .iter()
                    .map(|(n, _)| *n)
                    .collect::<Vec<_>>()
                    .join("|")
            );
            return 1;
        }
    };
    let hue = match COLOURS
        .iter()
        .find(|(n, _)| n.to_lowercase() == name)
        .map(|(_, h)| *h)
    {
        Some(h) => h,
        None => {
            eprintln!("unknown colour: {name}");
            return 1;
        }
    };
    cmd_simple(|d| d.set_colour(hue, 1000.0, 1000.0))
}

fn cmd_devices() -> i32 {
    let cfg = Config::load();
    if cfg.devices.is_empty() {
        println!("No devices paired. Run: lumen pair");
        return 1;
    }
    for (id, rec) in &cfg.devices {
        let mark = if Some(id) == cfg.active.as_ref() {
            "*"
        } else {
            " "
        };
        println!(
            "{mark} {}\n    id  {id}\n    ip  {}\n    v   {}",
            rec.name, rec.ip, rec.version
        );
    }
    0
}

/// Measure real command latency against the paired light.
///
/// Reports cold (dial + handshake + command), warm query (open socket), and
/// warm write (what a slider drag does) separately, because they differ by an
/// order of magnitude. Pass a third argument to also measure the stale-socket
/// path: `lumen bench [n] [stale_wait_s]`, e.g. `lumen bench 20 45`.
fn cmd_bench(args: &[String]) -> i32 {
    use std::time::Instant;

    trace::force_enable();

    // `lumen bench [count]`, default 20.
    let count: usize = args
        .get(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(20)
        .clamp(1, 500);

    let mut dev = match load_device() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("bench: {e}");
            return 1;
        }
    };

    println!("lumen bench — {count} samples against the paired light\n");

    // Cold: a fresh connection every time, which is what the old code did for
    // every single command.
    let mut cold = Vec::with_capacity(count.min(10));
    for _ in 0..count.min(10) {
        dev.disconnect();
        let t = Instant::now();
        match dev.state() {
            Ok(_) => cold.push(t.elapsed().as_micros()),
            Err(e) => {
                eprintln!("bench: cold sample failed: {e}");
                return 1;
            }
        }
    }

    // Warm: one connection, repeated commands. This is the path the UI uses.
    let mut warm = Vec::with_capacity(count);
    for _ in 0..count {
        let t = Instant::now();
        match dev.state() {
            Ok(_) => warm.push(t.elapsed().as_micros()),
            Err(e) => {
                eprintln!("bench: warm sample failed: {e}");
                return 1;
            }
        }
    }

    // Writes, which is what dragging a slider actually does.
    let mut writes = Vec::with_capacity(count);
    for i in 0..count {
        let pct = (i % 100) as u8;
        let t = Instant::now();
        if let Err(e) = dev.set_temp(pct) {
            eprintln!("bench: write sample failed: {e}");
            return 1;
        }
        writes.push(t.elapsed().as_micros());
    }

    report("cold (dial+handshake+query)", &cold);
    report("warm query (open socket)", &warm);
    report("warm write (open socket)", &writes);

    println!("\nA slider drag is bounded by the warm write number.");

    // Stale-socket: the path the original 4-5s latency lived on.
    //
    // A healthy bulb drops idle TCP connections after a few tens of seconds.
    // The cold and warm measurements never exercise this case — cold always
    // reconnects, warm keeps the socket busy. This path holds the socket idle
    // until the bulb drops it, then times the first command on the now-stale
    // socket.
    //
    // Without the peer_closed() check (old code): the write buffered silently,
    // the read hit the full READ_TIMEOUT (~1.5s), then a cold dial was needed
    // anyway. With the fix: the non-blocking peek detects the closed peer in
    // <1ms, the socket is discarded before the write, and the next attempt pays
    // one cold dial (~300ms p50). A regression restoring the old path would
    // show elapsed ≥ READ_TIMEOUT here.
    //
    // Enable: `lumen bench [n] [stale_wait_s]`  e.g. `lumen bench 20 45`
    // The bulb typically drops idle sockets within 30-60s.
    let stale_wait_s: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(0);
    if stale_wait_s > 0 {
        println!("\nStale-socket measurement: sleeping {stale_wait_s}s to let the bulb drop the connection...");
        // Warm up: ensure we have a live socket before sleeping.
        if let Err(e) = dev.state() {
            eprintln!("bench: stale warm-up failed: {e}");
            return 1;
        }
        std::thread::sleep(Duration::from_secs(stale_wait_s));
        let t = Instant::now();
        match dev.state() {
            Ok(_) => {
                let ms = t.elapsed().as_micros() as f64 / 1000.0;
                // Bound: 2 × READ_TIMEOUT (3 000ms). The fix routes a stale
                // socket through peer_closed() detection (<1ms) then one cold
                // dial, so normal elapsed is ~300ms. A regression would push
                // this past 1 500ms.
                let bound_ms = 3_000.0_f64;
                let verdict = if ms < bound_ms { "PASS" } else { "FAIL" };
                println!(
                    "stale-socket recovery              [{verdict}] {ms:.2}ms  (bound {bound_ms:.0}ms)"
                );
                if ms >= bound_ms {
                    eprintln!(
                        "bench: stale recovery took {ms:.0}ms — over the {bound_ms:.0}ms \
                         bound; a regression would hit READ_TIMEOUT"
                    );
                    return 1;
                }
            }
            Err(e) => {
                eprintln!("bench: stale-socket sample failed: {e}");
                return 1;
            }
        }
    } else {
        println!("\nNote: stale-socket path not measured (not enabled by default).");
        println!("To measure it: lumen bench {count} 45");
    }

    0
}

fn report(label: &str, samples: &[u128]) {
    if samples.is_empty() {
        return;
    }
    let mut v = samples.to_vec();
    v.sort_unstable();
    let avg = v.iter().sum::<u128>() as f64 / v.len() as f64;
    println!(
        "{label:<30} n={:<4} min={:>7.2}  p50={:>7.2}  p95={:>7.2}  max={:>7.2}  avg={:>7.2}  ms",
        v.len(),
        v[0] as f64 / 1000.0,
        trace::percentile(&v, 50.0) as f64 / 1000.0,
        trace::percentile(&v, 95.0) as f64 / 1000.0,
        v[v.len() - 1] as f64 / 1000.0,
        avg / 1000.0,
    );
}

fn cmd_serve(args: &[String]) -> i32 {
    match web::parse_serve_args(args) {
        Ok(cfg) => web::run_server(cfg),
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

#[cfg(target_os = "macos")]
fn cmd_selftest() -> i32 {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("selftest: not running on the main thread");
        return 1;
    };

    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    app.finishLaunching();

    let (tx, _rx) = channel();
    let (popover_tx, _popover_rx) = channel();
    let _ui = ui::App::build(tx.clone(), popover_tx);
    let _popover = popover::PopoverPanel::new(mtm, tx, "Lumen Self Test");

    println!("selftest: tray icon and popover panel constructed");
    0
}

#[cfg(not(target_os = "macos"))]
fn cmd_selftest() -> i32 {
    if let Err(e) = web::parse_serve_args(&[]) {
        eprintln!("selftest: web config failed: {e}");
        return 1;
    }
    println!("selftest: headless server mode ready");
    0
}

#[cfg(not(target_os = "macos"))]
fn run_app() -> i32 {
    cmd_serve(&[])
}

#[cfg(target_os = "macos")]
fn run_app() -> i32 {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
    use tray_icon::TrayIconEvent;

    // One instance, one menu bar icon, one ⌘⇧L. A second copy used to draw its
    // own icon and then report the shortcut as unavailable, because the first
    // process owned it. The newcomer asks the owner to show itself and leaves
    // before `NSApplication` is touched, so it draws nothing.
    let instance = match single_instance::acquire(&single_instance::socket_path()) {
        Ok(single_instance::Acquire::Primary(guard)) => Some(guard),
        Ok(single_instance::Acquire::AlreadyRunning) => {
            eprintln!("lumen is already running; asked it to show the popover");
            return 0;
        }
        Err(e) => {
            // No guard is better than no app: log it and carry on.
            eprintln!("single-instance guard unavailable ({e}); starting anyway");
            None
        }
    };

    let mtm = MainThreadMarker::new().expect("must start on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);

    // AppKit will not create status items until the app has finished
    // launching. Without this the tray icon never appears.
    app.finishLaunching();

    // A config that exists but does not parse is reported, not silently
    // treated as a first run. `Config::load` alone would have shown the pairing
    // screen and let the user believe every saved device was gone.
    let (cfg, cfg_error) = Config::load_with_error();
    if let Some(reason) = &cfg_error {
        eprintln!("{reason}");
    }
    let mut device_name: String = cfg
        .active_device()
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "20W LED BATTEN 5CT".to_string());

    let device = load_device().ok();
    if device.is_none() {
        eprintln!("No device paired yet — the popover will show an offline state.");
        eprintln!("Run: lumen pair");
    }

    let (tx, rx) = channel();
    // Internal signal: the tray menu's "Pair a Light" entry (unpaired) asks the
    // run loop to open the popover. `mtm` is main-thread-only, so the menu
    // handler (which must be Send + Sync) cannot call `popover.toggle` directly.
    let (popover_tx, popover_rx) = channel();
    let ui = ui::App::build(tx.clone(), popover_tx);
    let state = ui.state.clone();
    {
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.paired = device.is_some();
        // Load the saved looks before the first snapshot, so a relaunch shows
        // the bar as it was left rather than an empty one that fills in later.
        st.presets = cfg.presets.clone();
        // Surface an unreadable config in the popover rather than leaving the
        // pairing screen to imply the user never paired anything.
        if let Some(reason) = cfg_error.clone() {
            st.error = Some(reason);
        }
    }

    let popover = popover::PopoverPanel::new(mtm, tx.clone(), &device_name);

    // ⌘⇧L. Registered here because the manager has to live on the thread whose
    // run loop delivers the events, and that thread is this one.
    let hotkey = match hotkey::ToggleHotkey::register() {
        Ok(hk) => {
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .hotkey_unavailable = None;
            Some(hk)
        }
        Err(reason) => {
            // Another app may already own the combo. That is a state to report,
            // not a crash and not a silent no-op.
            eprintln!("global shortcut unavailable: {reason}");
            state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .hotkey_unavailable = Some(reason);
            None
        }
    };

    ui::spawn_worker(device, state.clone(), rx, Duration::from_secs(4));

    // Render loop on the main thread.
    let mut gate = ui::ReadyGate::new();
    let mut last_render = String::new();
    // `None` means "not sent yet", so the snapshot tick re-fires even for values
    // that are still zero -- an Option, because `0 != 0` would skip them.
    let mut last_discovery_version: Option<u64> = None;
    let mut last_key_save_version: Option<u64> = None;
    let mut last_pairing_version: Option<u64> = None;
    let mut last_audio_version: Option<u64> = None;
    let mut last_countdown_version: Option<u64> = None;
    // A completed timer publishes `countdown_remaining = None`, so the version
    // bump alone carries no value. Remember that one was running so the UI
    // still receives a zero tick and stops showing the last second forever.
    let mut countdown_was_running = false;
    let mut last_music_version: Option<u64> = None;
    let mut last_circadian_version: Option<u64> = None;
    let mut last_effect_version: Option<u64> = None;
    let mut last_presets_version: Option<u64> = None;
    let mut last_paired: Option<bool> = None;
    // One-time flag to ensure PairingState fires on first tick after ready,
    // even if version tracking has edge cases (e.g., first launch where
    // pairing_version starts at 0 and last_pairing_version is reset to None).
    let mut pairing_state_sent_on_ready = false;
    loop {
        // Pump AppKit. Both halves matter: `nextEvent...` only *dequeues* an
        // event, and `sendEvent` is what hands it to the status item's view,
        // which is what turns a click into a `TrayIconEvent`. Without the
        // send, every click was dequeued and dropped, so the tray icon looked
        // dead -- while an attached menu still worked, because AppKit runs
        // that itself inside the status item's own tracking loop. The short
        // deadline keeps the loop turning when nobody is touching anything,
        // so worker state still paints.
        let deadline = objc2_foundation::NSDate::dateWithTimeIntervalSinceNow(0.05);
        while let Some(event) = unsafe {
            app.nextEventMatchingMask_untilDate_inMode_dequeue(
                objc2_app_kit::NSEventMask::Any,
                Some(&deadline),
                objc2_foundation::NSDefaultRunLoopMode,
                true,
            )
        } {
            app.sendEvent(&event);
        }

        // Left-click toggles the popover; right-click opens the context menu.
        // The menu is shown here rather than attached to the status item,
        // because an attached menu swallows left clicks (see ui::App::build).
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            // Opt-in trace: the difference between "no event arrived" and
            // "event arrived, panel did not show" is invisible from outside.
            if std::env::var_os("LUMEN_TRACE").is_some() {
                eprintln!("tray event: {event:?}");
            }
            if let TrayIconEvent::Click {
                button,
                button_state: tray_icon::MouseButtonState::Up,
                ..
            } = event
            {
                match button {
                    tray_icon::MouseButton::Left => popover.toggle(mtm),
                    tray_icon::MouseButton::Right => ui.show_context_menu(popover.ns_view()),
                    _ => {}
                }
            }
        }

        // The tray menu's "Pair a Light" entry (unpaired) opens the popover.
        while let Ok(()) = popover_rx.try_recv() {
            popover.toggle(mtm);
        }

        // The page measures its own content and asks for the height it needs.
        // Only the main thread may resize a window, so it happens here rather
        // than in the worker that received the command.
        if let Some(h) = state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .preferred_height
        {
            popover.set_height(mtm, h);
        }

        // Launching Lumen again is a request to see it, not to open a second
        // menu bar icon. `show`, never `toggle`: asking for the app must not
        // hide the popover it is already showing.
        if let Some(guard) = &instance {
            for _ in 0..guard.drain_requests() {
                popover.show(mtm);
            }
        }

        // Key presses from the global shortcut. They travel the same Cmd path as
        // the tray menu, so there is one toggle implementation.
        if let Some(hk) = &hotkey {
            // Drain unconditionally so events cannot pile up, but do not
            // pretend to toggle when nothing is paired.
            let paired = state.lock().unwrap_or_else(|e| e.into_inner()).paired;
            for cmd in hk.drain() {
                if paired {
                    let _ = tx.send(cmd);
                }
            }
        }

        let snapshot = { state.lock().unwrap_or_else(|e| e.into_inner()).clone() };
        if snapshot.should_quit {
            break;
        }

        // Per-tick pairing diagnostics. Behind their own flag: they fire every
        // tick, so leaving them on LUMEN_TRACE would bury the latency output
        // that flag exists to produce.
        if std::env::var_os("LUMEN_TRACE_VERBOSE").is_some() {
            eprintln!("MAIN LOOP: paired={}, pairing_version={}, ui_ready={}, key_save_version={}, last_key_save_version={:?}, last_pairing_version={:?}, pairing_state_sent_on_ready={}",
                snapshot.paired, snapshot.pairing_version, snapshot.ui_ready, snapshot.key_save_version, last_key_save_version, last_pairing_version, pairing_state_sent_on_ready);
        }

        // Nothing is pushed until the page announces itself. The tick that
        // completes the handshake re-sends everything: dropping the render key
        // and the version watermarks makes every block below fire once.
        let snapshot_due = gate.advance(snapshot.ui_ready);
        if snapshot_due {
            last_render.clear();
            last_discovery_version = None;
            last_key_save_version = None;
            last_pairing_version = None;
            last_audio_version = None;
            last_countdown_version = None;
            countdown_was_running = false;
            last_music_version = None;
            last_circadian_version = None;
            last_effect_version = None;
            last_presets_version = None;
            last_paired = None;
            pairing_state_sent_on_ready = false;
        }

        let key = format!(
            "{}{}{}{}{}{:?}{}{}{}{}{}{}{}{}",
            snapshot.light.on,
            snapshot.paired,
            snapshot.light.brightness,
            snapshot.light.temp,
            snapshot.online,
            snapshot.error,
            snapshot.discovery_version,
            snapshot.key_save_version,
            snapshot.audio_version,
            snapshot.countdown_version,
            snapshot.circadian_version,
            snapshot.music_version,
            snapshot.active_device_version,
            snapshot.pairing_version,
        );
        if key != last_render {
            ui.render(&snapshot);

            if gate.allows_events() {
                // The title is set when the panel is constructed, which is before
                // the page finishes loading, so it has to be applied again here.
                popover.set_device_name(&device_name);

                // Constant after startup, so it rides the snapshot rather than
                // earning another version counter.
                if snapshot_due {
                    popover.send_event(&ipc::Event::HotkeyStatus {
                        active: snapshot.hotkey_unavailable.is_none(),
                        reason: snapshot.hotkey_unavailable.clone(),
                    });
                    // Paint the saved appearance on the first snapshot. Without
                    // this the popover shows the default until Settings is
                    // opened, which looks like the choice was not remembered.
                    popover.send_event(&ipc::Event::ThemeChanged {
                        theme: snapshot.theme.clone(),
                    });
                }

                popover.send_event(&ipc::Event::StateChanged(snapshot.light.clone()));
                let conn_status = if snapshot.online {
                    ipc::ConnectionStatus::Connected
                } else if let Some(e) = &snapshot.error {
                    ipc::ConnectionStatus::Offline(e.clone())
                } else {
                    ipc::ConnectionStatus::Connecting
                };
                popover.send_event(&ipc::Event::ConnectionStatusChanged(conn_status));

                // Forward audio level events to the visualizer in the popover.
                if Some(snapshot.audio_version) != last_audio_version {
                    if let Some((level, peak)) = snapshot.audio_level {
                        popover.send_event(&ipc::Event::AudioLevel {
                            level,
                            peak,
                            bands: snapshot.audio_bands.clone().unwrap_or_default(),
                        });
                    }
                    last_audio_version = Some(snapshot.audio_version);
                }

                // Forward countdown tick (live remaining seconds) to the visualizer.
                if Some(snapshot.countdown_version) != last_countdown_version {
                    match snapshot.countdown_remaining {
                        Some(remaining) => {
                            countdown_was_running = true;
                            popover.send_event(&ipc::Event::CountdownTick {
                                remaining_seconds: remaining,
                            });
                        }
                        // Expiry clears the value and bumps the version; without
                        // this the page would sit on 00:01 and "Timer running".
                        None if countdown_was_running => {
                            countdown_was_running = false;
                            popover.send_event(&ipc::Event::CountdownTick {
                                remaining_seconds: 0,
                            });
                        }
                        None => {}
                    }
                    last_countdown_version = Some(snapshot.countdown_version);
                }

                // Forward LAN discovery results to the Settings modal.
                if Some(snapshot.discovery_version) != last_discovery_version {
                    popover.send_event(&ipc::Event::DevicesDiscovered(snapshot.discovered.clone()));
                    last_discovery_version = Some(snapshot.discovery_version);
                }

                // Forward circadian mode: after a reload the page has no way to know
                // it is on, and would show the toggle off while the light drifts.
                if Some(snapshot.circadian_version) != last_circadian_version {
                    popover.send_event(&ipc::Event::CircadianActive {
                        active: snapshot.circadian_active,
                    });
                    last_circadian_version = Some(snapshot.circadian_version);
                }

                // Forward the running dynamic mode. The page marks the chip when
                // the user clicks it, but a reload (or an effect stopped because
                // the light went offline) has no other way to learn the truth.
                if Some(snapshot.effect_version) != last_effect_version {
                    popover.send_event(&ipc::Event::EffectActive {
                        name: snapshot.effect_active.clone(),
                    });
                    last_effect_version = Some(snapshot.effect_version);
                }

                // Forward the saved presets. Saving or removing one is the
                // only way the list changes, and the page owns no copy of it.
                if Some(snapshot.presets_version) != last_presets_version {
                    popover.send_event(&ipc::Event::PresetsChanged(snapshot.presets.clone()));
                    last_presets_version = Some(snapshot.presets_version);
                }

                // Forward an audio-capture failure so the Music tab can explain
                // itself instead of showing a visualizer that never moves.
                if Some(snapshot.music_version) != last_music_version {
                    if let Some(reason) = &snapshot.music_unavailable {
                        popover.send_event(&ipc::Event::MusicUnavailable {
                            reason: reason.clone(),
                        });
                    } else {
                        // Music started or stopped by user/manual control.
                        popover.send_event(&ipc::Event::MusicActive {
                            active: snapshot.music_active,
                        });
                    }
                    last_music_version = Some(snapshot.music_version);
                }
            }

            last_render = key;
        }

        // Forward key-save confirmation to the Settings modal. At
        // startup there is no result to report: version 0 and no
        // `key_save` used to produce a bogus "unknown" failure on
        // every first snapshot.
        //
        // IMPORTANT: This must fire independently of the render key,
        // because key_save_version is the ONLY trigger for KeySaved.
        // If we gate it behind the render key, a save that doesn't
        // change other state (e.g. clear pairing when already unpaired)
        // would never reach the UI.
        if gate.allows_events() && Some(snapshot.key_save_version) != last_key_save_version {
            if let Some((id, ok, message)) = snapshot.key_save.clone() {
                popover.send_event(&ipc::Event::KeySaved { id, ok, message });
            }
            last_key_save_version = Some(snapshot.key_save_version);
        }

        // PairingState must fire on the first tick after the page is ready,
        // even when nothing else in the snapshot changed: `paired` is set at
        // startup and does not earn its own version-bump in the render key.
        //
        // `pairing_version` is the wider trigger: adding a second device or
        // removing an inactive one leaves `paired == true`, so keying only on
        // that flag left Settings showing a stale list forever.
        let pairing_state_should_fire = gate.allows_events()
            && (Some(snapshot.paired) != last_paired
                || Some(snapshot.pairing_version) != last_pairing_version);
        if std::env::var_os("LUMEN_TRACE_VERBOSE").is_some() {
            eprintln!("PAIRING STATE CHECK: allows_events={}, paired_changed={}, pairing_version_changed={}, will_fire={}",
                gate.allows_events(),
                Some(snapshot.paired) != last_paired,
                Some(snapshot.pairing_version) != last_pairing_version,
                pairing_state_should_fire);
        }
        if pairing_state_should_fire {
            let cfg = Config::load();
            if snapshot.paired {
                // A device was just paired (or the app launched paired): refresh
                // the device name from config so the header and the
                // PairingState payload reflect the real device instead of the
                // startup fallback.
                if let Some(name) = cfg.active_device().map(|d| d.name.clone()) {
                    device_name = name;
                    popover.set_device_name(&device_name);
                }
            }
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
            let device_count = devices.len();
            popover.send_event(&ipc::Event::PairingState {
                paired: snapshot.paired,
                device_name: snapshot.paired.then(|| device_name.clone()),
                key: if snapshot.paired {
                    cfg.active_device().map(|d| d.key.clone())
                } else {
                    None
                },
                devices,
            });
            if std::env::var_os("LUMEN_TRACE").is_some() {
                eprintln!(
                    "PAIRING STATE SENT (version trigger): paired={}, devices={}",
                    snapshot.paired, device_count
                );
            }
            last_paired = Some(snapshot.paired);
            last_pairing_version = Some(snapshot.pairing_version);
            pairing_state_sent_on_ready = true;
        }

        // Belt-and-suspenders: on the very first tick after the page is ready,
        // force a PairingState send even if version tracking didn't trigger it.
        // This handles first-launch edge cases where pairing_version starts at 0
        // and the version comparison might not fire reliably.
        let belt_and_suspenders_should_fire =
            gate.allows_events() && !pairing_state_sent_on_ready && snapshot.paired;
        if std::env::var_os("LUMEN_TRACE_VERBOSE").is_some() {
            eprintln!("BELT-AND-SUSPENDERS CHECK: allows_events={}, sent_on_ready={}, paired={}, will_fire={}",
                gate.allows_events(), pairing_state_sent_on_ready, snapshot.paired, belt_and_suspenders_should_fire);
        }
        if belt_and_suspenders_should_fire {
            let cfg = Config::load();
            if let Some(name) = cfg.active_device().map(|d| d.name.clone()) {
                device_name = name;
                popover.set_device_name(&device_name);
            }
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
            let device_count = devices.len();
            popover.send_event(&ipc::Event::PairingState {
                paired: true,
                device_name: Some(device_name.clone()),
                key: cfg.active_device().map(|d| d.key.clone()),
                devices,
            });
            if std::env::var_os("LUMEN_TRACE").is_some() {
                eprintln!(
                    "PAIRING STATE SENT (belt-and-suspenders): paired=true, devices={}",
                    device_count
                );
            }
            pairing_state_sent_on_ready = true;
        }

        std::thread::sleep(Duration::from_millis(25));
    }

    // Dropping the shortcut unregisters it, so quitting from the menu leaves no
    // Carbon hotkey behind for the next launch to trip over.
    drop(hotkey);
    0
}
