//! The agent's side of the [`InputSupervisor`]: the native port it reads and acts through
//! (Carbon, the passive key tap, Secure Input, the HUD toast, the menu bar, the journal), and
//! what the agent does with its answers.

use std::sync::atomic::AtomicBool;

use super::*;
use crate::{
    hotkeys::HotkeyAction,
    input_supervisor::{Healed, InputPort, InputSupervisor, Pressed, Upkeep},
    journal::{JournalEvent, JournalLine},
    keyboard_layout::{LayoutFingerprint, LayoutSnapshot},
    macos::secure_input::Holder,
    shortcuts::{Modifiers, Shortcuts},
};

pub(super) type Input = InputSupervisor<CarbonPort>;

/// The system the [`InputSupervisor`] runs against on the main thread.
pub(super) struct CarbonPort {
    actions: Sender<Action>,
    wake: HotkeyWake,
    bridge: UiBridge,
    /// Option key presses, to notice hotkeys macOS stopped delivering, and Option going down.
    keys: Option<macos::KeyMonitor>,
}

impl CarbonPort {
    pub(super) const fn new(actions: Sender<Action>, wake: HotkeyWake, bridge: UiBridge) -> Self {
        Self {
            actions,
            wake,
            bridge,
            keys: None,
        }
    }
}

impl InputPort for CarbonPort {
    type Hotkeys = Hotkeys;

    fn plan(
        &self,
        workspaces: &[WorkspaceId],
        shortcuts: &Shortcuts,
    ) -> Result<HotkeyPlan, String> {
        HotkeyPlan::current(workspaces, shortcuts)
    }

    fn register(&mut self, plan: HotkeyPlan) -> Result<Hotkeys, String> {
        Hotkeys::install(self.actions.clone(), Arc::clone(&self.wake), plan)
    }

    fn layout(&self) -> Result<LayoutFingerprint, String> {
        LayoutSnapshot::current_fingerprint().map_err(|error| error.to_string())
    }

    fn listen(&mut self) {
        if self.keys.is_some() {
            return;
        }
        let sender = self.actions.clone();
        let wake = Arc::clone(&self.wake);
        match macos::KeyMonitor::install(move |event| {
            // A ⌘ release ends a ⌘Tab session: handle it now, not at the next tick.
            if sender.send(Action::Key(event)).is_ok() && event == macos::KeyEvent::CommandUp {
                wake();
            }
        }) {
            Ok(monitor) => self.keys = Some(monitor),
            Err(error) => log_event!("hotkey delivery check unavailable: {error}"),
        }
    }

    fn secure_input(&self) -> bool {
        macos::secure_input::enabled()
    }

    fn secure_input_holder(&self) -> Option<Holder> {
        macos::secure_input::holder()
    }

    fn modifiers(&self) -> (Modifiers, bool) {
        (macos::held_modifiers(), macos::any_mouse_button_down())
    }

    fn log(&mut self, line: String) {
        log_event!("{line}");
    }

    fn journal(&mut self, event: JournalEvent) {
        journal(event);
    }

    fn toast(&mut self, message: String) {
        self.bridge.publish_toast(UiHudToast::paused(message));
    }

    fn menu_line(&mut self, line: Option<&str>) {
        status_item::set_secure_input(line);
    }
}

impl MainThreadAgent {
    /// Carbon delivered hotkey `id`.
    pub(super) fn hotkey_delivered(&mut self, id: u32) {
        let Pressed { run, overlay } = self.input.hotkey(Instant::now(), id, self.automatic);
        self.window_overlay_changed(overlay);
        if let Some(action) = run {
            self.run_hotkey(action);
        }
    }

    /// Runs a delivered shortcut. `toggle-pause` takes the menu's Pause/Resume Tiling path, so
    /// a resume waits out a restore as the menu's does. It is queued behind presses already
    /// delivered, which still read the registration that delivered them.
    pub(super) fn run_hotkey(&mut self, action: HotkeyAction) {
        match action {
            HotkeyAction::Worker(action) => self.queue_worker_input(QueuedInput::Action(action)),
            HotkeyAction::TogglePause => {
                drop(
                    self.actions_sender
                        .send(Action::Ui(UiAction::ToggleAutomatic)),
                );
            }
        }
    }

    /// What the passive key tap heard.
    pub(super) fn key_event(&mut self, event: macos::KeyEvent) {
        if event == macos::KeyEvent::CommandUp {
            self.command_released();
        }
        let secure_before = self.input.secure_input();
        let overlay = self.input.key(Instant::now(), event);
        if self.input.secure_input() != secure_before {
            self.ui_dirty = true;
        }
        self.window_overlay_changed(overlay);
    }

    /// Reads Secure Input and the Window overlay's chord.
    pub(super) fn tick_input(&mut self) {
        let secure_before = self.input.secure_input();
        let overlay = self.input.tick(Instant::now(), self.automatic);
        if self.input.secure_input() != secure_before {
            self.ui_dirty = true;
        }
        self.window_overlay_changed(overlay);
    }

    /// While tiling: registers the hotkeys again after a layout change or an undelivered press,
    /// and runs that press.
    pub(super) fn tick_hotkey_health(&mut self) {
        let upkeep = self.input.check_layout(Instant::now());
        self.upkeep(upkeep);
        if !self.automatic {
            return;
        }
        if let Some(Healed { upkeep, run }) = self.input.heal(Instant::now()) {
            self.upkeep(upkeep);
            if self.automatic {
                self.queue_worker_input(QueuedInput::Action(run));
            }
        }
    }

    /// Unregisters the hotkeys as tiling stops, keeping `toggle-pause`'s so it can resume tiling
    /// (an exit refuses it like any hotkey). A table saved during a hold is adopted for the next
    /// start, so its rejection no longer stands.
    pub(super) fn release_hotkeys(&mut self) {
        if self.input.stop() && self.is_shortcuts_not_applied_error() {
            self.last_error = None;
            self.ui_dirty = true;
        }
    }

    /// Does what a change to the registration asks.
    pub(super) fn upkeep(&mut self, upkeep: Upkeep) {
        match upkeep {
            Upkeep::Kept => {}
            Upkeep::Registered => {
                clear_hotkey_reinstall_error(&mut self.last_error);
                self.ui_dirty = true;
            }
            Upkeep::Applied => {
                if self.is_shortcuts_not_applied_error() {
                    self.last_error = None;
                }
                self.ui_dirty = true;
            }
            Upkeep::Trouble(error) => {
                self.last_error = Some(error.clone());
                self.ui_dirty = true;
                status_item::set_status(&error);
            }
            Upkeep::Lost(error) => {
                self.last_error = Some(error.clone());
                self.stop_automatic_and_restore(RestoreKind::Restore);
                status_item::set_status(&error);
            }
            Upkeep::Rejected(error) => self.shortcuts_not_applied(&error),
            Upkeep::RejectedLost { error, rejected } => {
                self.shortcuts_not_applied(&rejected);
                self.stop_automatic_and_restore(RestoreKind::Restore);
                status_item::set_status(&format!("Hotkeys unavailable: {error}"));
            }
        }
    }
}

/// Clears `last_error` after re-registering the active shortcut table,
/// preserving retained diagnostics that re-registration does not resolve
/// (`Update failed:` and `Shortcuts not applied:`).
pub(super) fn clear_hotkey_reinstall_error(last_error: &mut Option<String>) {
    let keep = is_retained_update_error(last_error.as_deref())
        || is_shortcuts_not_applied_error(last_error.as_deref());
    if !keep {
        *last_error = None;
    }
}

/// Appends to the arrangement journal from the main thread; these events are rare.
fn journal(event: JournalEvent) {
    static FAILED: AtomicBool = AtomicBool::new(false);
    let line = JournalLine {
        t: crate::journal::unix_millis(),
        event,
    };
    let result = crate::journal::default_paths()
        .ok_or_else(|| "HOME is unavailable".to_owned())
        .and_then(|(path, rotated)| crate::journal::append(&path, &rotated, &line));
    match result {
        Ok(()) => FAILED.store(false, Ordering::Relaxed),
        // Log the first failure of a run, not every event.
        Err(error) if !FAILED.swap(true, Ordering::Relaxed) => {
            log_event!("arrangement journal unavailable: {error}");
        }
        Err(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_reinstall_preserves_update_and_unapplied_shortcut_errors() {
        let update_reason = format!("{UPDATE_FAILED_PREFIX}could not write update receipt");
        let mut last_error = Some(update_reason.clone());
        clear_hotkey_reinstall_error(&mut last_error);
        assert_eq!(last_error.as_deref(), Some(update_reason.as_str()));

        let shortcut_reason = format!("{}: conflict", live_shortcuts::NOT_APPLIED);
        let mut last_error = Some(shortcut_reason.clone());
        clear_hotkey_reinstall_error(&mut last_error);
        assert_eq!(last_error.as_deref(), Some(shortcut_reason.as_str()));

        let mut hotkey_error = Some("Hotkeys unavailable: could not register".to_owned());
        clear_hotkey_reinstall_error(&mut hotkey_error);
        assert_eq!(hotkey_error, None);
    }
}
