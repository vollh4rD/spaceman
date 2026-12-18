//! Holding the hotkeys off while Settings › Shortcuts records a chord or the setup tour's Try it
//! step practices, and applying a `[shortcuts]` table saved while Spaceman runs: at once, or when
//! the hold ends, rolling back to the previous table when the new one won't register.

use std::time::{Duration, Instant};

use super::{InputPort, InputSupervisor, Keys, Upkeep};
use crate::shortcuts::Shortcuts;

/// The longest Settings may hold the hotkeys off for one recording. A recorder left listening
/// (a window that never reported losing focus) must not cost the user every shortcut.
pub(super) const RECORDING_LIMIT: Duration = Duration::from_secs(60);

/// Why the hotkeys are held off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HoldReason {
    /// Settings › Shortcuts records a chord, which must reach the recorder instead of firing.
    Recording,
    /// The setup tour's Try it step has the keyboard: its shortcuts drive the tour's miniature
    /// desktop instead of the real windows.
    Practicing,
}

impl HoldReason {
    const fn describe(self) -> &'static str {
        match self {
            Self::Recording => "Settings records a shortcut",
            Self::Practicing => "the setup tour tries its shortcuts",
        }
    }
}

/// Why the hotkeys are held off, if they are: a recording within its limit, or the tour's
/// practice, which the host reports only while the setup window is key and so needs no limit.
pub(super) fn hold_reason(recording_for: Option<Duration>, practicing: bool) -> Option<HoldReason> {
    if recording_for.is_some_and(|elapsed| elapsed < RECORDING_LIMIT) {
        Some(HoldReason::Recording)
    } else if practicing {
        Some(HoldReason::Practicing)
    } else {
        None
    }
}

/// What a `[shortcuts]` change asks of the registered hotkeys.
#[derive(Debug, Eq, PartialEq)]
pub(super) enum ShortcutChange {
    /// The same hotkeys, perhaps spelled differently: nothing to do.
    Same,
    /// Keep the table for the next registration; none is registered or held now.
    Store,
    /// The hotkeys are held; try this table when the hold ends.
    Defer,
    /// Register the new table in place of the registered hotkeys.
    Reinstall,
}

pub(super) fn shortcut_change(
    active: &Shortcuts,
    next: &Shortcuts,
    registered: bool,
    held: bool,
) -> ShortcutChange {
    if held {
        ShortcutChange::Defer
    } else if !active.differs_from(next) {
        ShortcutChange::Same
    } else if registered {
        ShortcutChange::Reinstall
    } else {
        ShortcutChange::Store
    }
}

impl<P: InputPort> InputSupervisor<P> {
    /// Holds the hotkeys off for this tick, or lets them back. `recording`: Settings records a
    /// chord (for at most [`RECORDING_LIMIT`]). `practicing`: the setup tour's Try it step has
    /// the keyboard. The hotkeys register again, with any table saved meanwhile, the moment
    /// neither holds.
    pub(crate) fn hold(&mut self, now: Instant, recording: bool, practicing: bool) -> Upkeep {
        let recording_for = recording
            .then(|| now.saturating_duration_since(*self.recording_since.get_or_insert(now)));
        if !recording {
            self.recording_since = None;
        }
        if let Some(reason) = hold_reason(recording_for, practicing) {
            match &mut self.keys {
                Keys::Live(_) => {
                    self.port
                        .log(format!("hotkeys: paused while {}", reason.describe()));
                    self.delivery.clear();
                    self.keys = Keys::Held {
                        reason,
                        pending: None,
                    };
                }
                Keys::Held { reason: held, .. } => *held = reason,
                Keys::Off => {}
            }
            return Upkeep::Kept;
        }
        let pending = match &mut self.keys {
            Keys::Held { pending, .. } => pending.take(),
            Keys::Off | Keys::Live(_) => return Upkeep::Kept,
        };
        self.keys = Keys::Off;
        self.port.log("hotkeys: resumed".to_owned());
        if self.standby {
            // Tiling is paused: only `toggle-pause` comes back, with any table saved meanwhile.
            let adopted = pending.is_some();
            if let Some(next) = pending {
                self.shortcuts = next;
            }
            self.register_standby();
            return if adopted {
                Upkeep::Applied
            } else {
                Upkeep::Kept
            };
        }
        if let Some(next) = pending {
            return self.replace_table(next);
        }
        match self.port.plan(&self.workspaces, &self.shortcuts) {
            Ok(plan) => self.reregister(plan),
            Err(error) => {
                let error = format!("Hotkeys unavailable: {error}");
                self.port.log(error.clone());
                Upkeep::Lost(error)
            }
        }
    }

    /// Applies a `[shortcuts]` table read from `config.toml`, on a Settings save or a hand edit.
    /// A table that can't be registered leaves the previous hotkeys working and says why.
    pub(crate) fn set_shortcuts(&mut self, next: Shortcuts) -> Upkeep {
        // Option-click is a separate event tap, not a hotkey: it applies whatever happens here.
        self.shortcuts.option_click_keep_visible = next.option_click_keep_visible;
        // On standby only `toggle-pause` is registered: the table waits for tiling to start.
        let registered = matches!(self.keys, Keys::Live(_)) && !self.standby;
        let held = matches!(self.keys, Keys::Held { .. });
        match shortcut_change(&self.shortcuts, &next, registered, held) {
            ShortcutChange::Same => Upkeep::Applied,
            ShortcutChange::Store => {
                self.port
                    .log("hotkeys: shortcuts changed; they register when tiling starts".to_owned());
                self.shortcuts = next;
                if self.standby {
                    self.register_standby();
                }
                Upkeep::Applied
            }
            ShortcutChange::Defer => {
                let differs = self.shortcuts.differs_from(&next);
                if let Keys::Held { pending, .. } = &mut self.keys {
                    *pending = differs.then_some(next);
                }
                if differs {
                    Upkeep::Kept
                } else {
                    Upkeep::Applied
                }
            }
            ShortcutChange::Reinstall => self.replace_table(next),
        }
    }

    /// Registers `next` in place of the active table, rolling back to the active one when `next`
    /// fails to plan or register. Runs on a live reload (shortcuts registered) or as a hold
    /// ends (none registered, so a planning failure must also register the active table again).
    fn replace_table(&mut self, next: Shortcuts) -> Upkeep {
        let planned = match self.port.plan(&self.workspaces, &next) {
            Ok(planned) => planned,
            Err(error) if matches!(self.keys, Keys::Live(_)) => return Upkeep::Rejected(error),
            Err(error) => return self.restore_table(error),
        };
        match self.register(planned, "reloaded") {
            Ok(()) => {
                self.shortcuts = next;
                Upkeep::Applied
            }
            Err(error) => self.restore_table(error),
        }
    }

    fn restore_table(&mut self, rejected: String) -> Upkeep {
        let restored = self
            .port
            .plan(&self.workspaces, &self.shortcuts)
            .and_then(|plan| self.register(plan, "reloaded"));
        match restored {
            Ok(()) => Upkeep::Rejected(rejected),
            Err(error) => {
                self.port.log(format!(
                    "hotkeys: could not restore the previous shortcuts: {error}"
                ));
                Upkeep::RejectedLost { error, rejected }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(bindings: &str) -> Shortcuts {
        crate::config::Config::parse(&format!("version = 1\n[shortcuts.bindings]\n{bindings}"))
            .unwrap()
            .shortcuts()
            .clone()
    }

    #[test]
    fn a_recording_holds_for_its_limit_and_the_tour_for_as_long_as_it_practices() {
        assert_eq!(hold_reason(None, false), None);
        assert_eq!(
            hold_reason(Some(Duration::ZERO), false),
            Some(HoldReason::Recording)
        );
        // A recorder left listening gives the shortcuts back.
        assert_eq!(hold_reason(Some(RECORDING_LIMIT), false), None);
        // The tour's hold has no limit of its own, with or without a recording beside it.
        assert_eq!(hold_reason(None, true), Some(HoldReason::Practicing));
        assert_eq!(
            hold_reason(Some(RECORDING_LIMIT), true),
            Some(HoldReason::Practicing)
        );
    }

    #[test]
    fn a_changed_table_reinstalls_only_registered_hotkeys() {
        let active = parse(r#""alt+h" = "none""#);
        let rebound = parse(r#""alt+h" = "focus right""#);
        assert_eq!(
            shortcut_change(&active, &rebound, true, false),
            ShortcutChange::Reinstall
        );
        assert_eq!(
            shortcut_change(&active, &rebound, false, false),
            ShortcutChange::Store
        );
        assert_eq!(
            shortcut_change(&active, &rebound, false, true),
            ShortcutChange::Defer
        );
    }

    #[test]
    fn a_respelled_or_untouched_table_is_no_change() {
        let active = parse(r#""alt+h" = "none""#);
        let respelled = parse(r#""Option + H" = "none""#);
        assert_eq!(
            shortcut_change(&active, &respelled, true, false),
            ShortcutChange::Same
        );
        assert_eq!(
            shortcut_change(&Shortcuts::default(), &Shortcuts::default(), true, false),
            ShortcutChange::Same
        );
    }
}
