//! Global hotkey: toggle the light from anywhere on macOS.
//!
//! Registration goes through Carbon's `RegisterEventHotKey` (via the
//! `global-hotkey` crate), which needs no Accessibility or Input Monitoring
//! permission -- unlike `NSEvent.addGlobalMonitorForEvents`. The manager must be
//! created on the main thread, where the app's run loop already lives.

use global_hotkey::hotkey::{Code, HotKey, Modifiers};
use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager};

use crate::ipc::Cmd;

/// ⌘⇧L. Chosen because macOS leaves it unclaimed by default.
pub fn toggle_binding() -> HotKey {
    HotKey::new(Some(Modifiers::META | Modifiers::SHIFT), Code::KeyL)
}

/// Which command an incoming global-hotkey event should dispatch.
///
/// Keying on the id matters: the event channel carries every hotkey the process
/// registers, and a future one must not toggle the light by arriving.
pub fn command_for_event(event_id: u32, toggle_id: u32) -> Option<Cmd> {
    if event_id == toggle_id {
        Some(Cmd::TogglePower)
    } else {
        None
    }
}

/// A live global shortcut. Dropping it unregisters, so teardown happens however
/// the run loop ends -- including the ordinary quit path.
pub struct ToggleHotkey {
    manager: GlobalHotKeyManager,
    hotkey: HotKey,
}

impl ToggleHotkey {
    /// Must be called on the main thread: macOS delivers Carbon hotkeys to the
    /// run loop of the thread that registered them.
    ///
    /// Returns the OS's reason on failure rather than panicking. A combo another
    /// app already owns is an ordinary outcome, not a programming error.
    pub fn register() -> Result<Self, String> {
        let manager = GlobalHotKeyManager::new().map_err(|e| e.to_string())?;
        let hotkey = toggle_binding();
        manager.register(hotkey).map_err(|e| e.to_string())?;
        Ok(Self { manager, hotkey })
    }

    pub fn id(&self) -> u32 {
        self.hotkey.id()
    }

    /// Key presses seen since the last call. The crate delivers events on a
    /// channel, so the run loop drains it instead of blocking on it.
    pub fn drain(&self) -> Vec<Cmd> {
        let mut commands = Vec::new();
        while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
            if let Some(command) = command_for_event(event.id(), self.id()) {
                commands.push(command);
            }
        }
        commands
    }
}

impl Drop for ToggleHotkey {
    fn drop(&mut self) {
        let _ = self.manager.unregister(self.hotkey);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_shortcut_is_cmd_shift_l() {
        // User story 25 asks for "e.g. Cmd+Shift+L". Pinning it here means the
        // documented shortcut and the registered one cannot drift apart.
        let hk = toggle_binding();

        assert_eq!(hk.mods, Modifiers::META | Modifiers::SHIFT);
        assert_eq!(hk.key, Code::KeyL);
    }

    #[test]
    fn only_the_toggle_hotkey_produces_a_toggle() {
        let binding = toggle_binding();

        assert_eq!(
            command_for_event(binding.id(), binding.id()),
            Some(Cmd::TogglePower),
            "the registered shortcut must dispatch the tray's own toggle path"
        );
        assert_eq!(
            command_for_event(binding.id().wrapping_add(1), binding.id()),
            None,
            "a key event that is not ours must not toggle the light"
        );
    }
}
