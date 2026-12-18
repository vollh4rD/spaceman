//! The supervisor against a fake system on a stepped clock: what it registers, runs, logs,
//! journals and shows for each scenario, with no Carbon, key tap, or wall time involved.

use std::time::{Duration, Instant};

use super::*;
use crate::{
    hotkeys::{COMMAND_KEY, CONTROL_KEY, OPTION_KEY, SHIFT_KEY},
    journal::{SecureInputState, TapDisabledReason},
    keyboard_layout::LayoutSnapshot,
    macos::TapDisabled,
};

/// Virtual key for 1 on the number row; Workspace 1's shortcuts use it on every layout.
const KEY_1: u32 = 0x12;

#[derive(Default)]
struct FakePort {
    layout: Option<LayoutSnapshot>,
    /// Fail this many coming registrations.
    fail_registrations: usize,
    layout_unreadable: bool,
    registrations: usize,
    listening: bool,
    secure_input: bool,
    holder: Option<Holder>,
    modifiers: Modifiers,
    mouse_down: bool,
    logs: Vec<String>,
    journal: Vec<JournalEvent>,
    toasts: Vec<String>,
    menu: Vec<Option<String>>,
}

impl FakePort {
    fn layout(&self) -> LayoutSnapshot {
        self.layout.clone().unwrap_or_else(test_layout)
    }

    fn logged(&self, needle: &str) -> bool {
        self.logs.iter().any(|line| line.contains(needle))
    }
}

impl InputPort for FakePort {
    type Hotkeys = HotkeyTable;

    fn plan(
        &self,
        workspaces: &[WorkspaceId],
        shortcuts: &Shortcuts,
    ) -> Result<HotkeyPlan, String> {
        HotkeyPlan::from_layout(workspaces, shortcuts, &self.layout())
    }

    fn register(&mut self, plan: HotkeyPlan) -> Result<HotkeyTable, String> {
        if self.fail_registrations > 0 {
            self.fail_registrations -= 1;
            return Err("hotkey is unavailable (-9878)".into());
        }
        self.registrations += 1;
        Ok(HotkeyTable::registered(plan))
    }

    fn layout(&self) -> Result<LayoutFingerprint, String> {
        if self.layout_unreadable {
            return Err("no keyboard layout".into());
        }
        Ok(FakePort::layout(self).fingerprint().clone())
    }

    fn listen(&mut self) {
        self.listening = true;
    }

    fn secure_input(&self) -> bool {
        self.secure_input
    }

    fn secure_input_holder(&self) -> Option<Holder> {
        self.holder.clone()
    }

    fn modifiers(&self) -> (Modifiers, bool) {
        (self.modifiers, self.mouse_down)
    }

    fn log(&mut self, line: String) {
        self.logs.push(line);
    }

    fn journal(&mut self, event: JournalEvent) {
        self.journal.push(event);
    }

    fn toast(&mut self, message: String) {
        self.toasts.push(message);
    }

    fn menu_line(&mut self, line: Option<&str>) {
        self.menu.push(line.map(str::to_owned));
    }
}

fn test_layout() -> LayoutSnapshot {
    LayoutSnapshot::for_test(
        vec![
            (0x04, 'h', false, false),
            (0x26, 'j', false, false),
            (0x28, 'k', false, false),
            (0x25, 'l', false, false),
            (0x0b, 'b', false, false),
            (0x09, 'v', false, false),
            (0x18, '=', false, false),
            (0x18, '+', true, false),
            (0x45, '+', false, false),
        ],
        vec![],
    )
}

fn parse(toml: &str) -> Shortcuts {
    crate::config::Config::parse(&format!("version = 1\n{toml}"))
        .unwrap()
        .shortcuts()
        .clone()
}

type Supervisor = InputSupervisor<FakePort>;

fn supervisor(shortcuts: Shortcuts) -> Supervisor {
    let workspaces = WorkspaceId::numbered().collect();
    InputSupervisor::new(FakePort::default(), workspaces, shortcuts, false)
}

fn started(shortcuts: Shortcuts) -> Supervisor {
    let mut input = supervisor(shortcuts);
    input.start().unwrap();
    input
}

fn at(start: Instant, millis: u64) -> Instant {
    start + Duration::from_millis(millis)
}

fn workspace(number: u8) -> WorkerAction {
    WorkerAction::SwitchWorkspace(WorkspaceId::new(number).unwrap())
}

fn id_for(input: &Supervisor, key_code: u32, modifiers: u32) -> u32 {
    input.table().unwrap().id_for(key_code, modifiers).unwrap()
}

fn option_chord(key_code: u32, modifiers: u32) -> KeyEvent {
    KeyEvent::OptionChord {
        key_code,
        modifiers,
    }
}

fn holder(name: &str) -> Option<Holder> {
    Some(Holder {
        pid: 812,
        name: Some(name.to_owned()),
    })
}

#[test]
fn a_delivered_hotkey_runs_at_once_in_either_order_with_the_tap() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    assert_eq!(input.state(), InputState::Normal);
    assert!(input.port().logged("hotkeys: registered"));
    input.listen();
    assert!(input.port().listening);
    let id = id_for(&input, KEY_1, OPTION_KEY);

    // The tap reports the press, then Carbon delivers it: the action runs from the delivery
    // itself, which the agent drains on the run loop's fast-path wake rather than a later tick.
    assert_eq!(input.key(start, option_chord(KEY_1, OPTION_KEY)), None);
    let pressed = input.hotkey(at(start, 3), id, true);
    assert_eq!(pressed.run, Some(HotkeyAction::Worker(workspace(1))));
    assert!(input.port().logged("hotkey: switch workspace 1"));
    assert_eq!(input.heal(at(start, 2_000)), None);

    // Carbon first, then the tap.
    assert_eq!(
        input.hotkey(at(start, 3_000), id, true).run,
        Some(HotkeyAction::Worker(workspace(1)))
    );
    input.key(at(start, 3_004), option_chord(KEY_1, OPTION_KEY));
    assert_eq!(input.heal(at(start, 5_000)), None);
    assert_eq!(input.port().registrations, 1);
}

#[test]
fn a_hotkey_while_paused_or_for_a_replaced_table_runs_nothing() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    let id = id_for(&input, KEY_1, OPTION_KEY);
    assert_eq!(input.hotkey(start, id, false), Pressed::default());
    assert!(
        input
            .port()
            .logged("switch workspace 1 ignored: tiling is paused")
    );
    assert_eq!(input.hotkey(start, 9_999, true), Pressed::default());
    assert!(input.port().logged("dropped id 9999"));
    input.refuse_hotkey(id, "Spaceman is quitting");
    assert!(
        input
            .port()
            .logged("switch workspace 1 ignored: Spaceman is quitting")
    );
}

#[test]
fn an_undelivered_press_registers_again_once_per_cooldown_and_still_runs() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());

    input.key(start, option_chord(KEY_1, OPTION_KEY));
    assert_eq!(
        input.heal(at(start, 749)),
        None,
        "Carbon may still deliver it"
    );
    assert_eq!(
        input.heal(at(start, 750)),
        Some(Healed {
            upkeep: Upkeep::Registered,
            run: workspace(1),
        })
    );
    assert_eq!(input.port().registrations, 2);
    assert!(input.port().logged("registering shortcuts again"));

    // Another miss inside the cooldown runs the press but leaves the registration alone.
    input.key(at(start, 1_000), option_chord(KEY_1, OPTION_KEY));
    assert_eq!(
        input.heal(at(start, 1_750)),
        Some(Healed {
            upkeep: Upkeep::Kept,
            run: workspace(1),
        })
    );
    assert_eq!(input.port().registrations, 2);

    // Past it, the next miss registers again; this time Carbon refuses, so tiling must stop.
    input.key(at(start, 5_000), option_chord(KEY_1, OPTION_KEY));
    input.port_mut().fail_registrations = 1;
    let healed = input.heal(at(start, 5_750)).unwrap();
    assert_eq!(
        healed.upkeep,
        Upkeep::Lost("Hotkeys unavailable: hotkey is unavailable (-9878)".into())
    );
    assert_eq!(input.state(), InputState::Off);
}

#[test]
fn a_chord_that_is_no_shortcut_is_not_watched() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    input.key(start, option_chord(0x7e, OPTION_KEY));
    assert_eq!(input.heal(at(start, 1_000)), None);
}

#[test]
fn secure_input_toasts_an_option_press_and_shows_in_the_menu_bar_once_long() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    input.port_mut().secure_input = true;
    input.port_mut().holder = holder("1Password");

    // A blip says nothing on its own.
    assert_eq!(input.tick(start, true), None);
    assert_eq!(input.state(), InputState::SecureInput);
    assert!(input.port().menu.is_empty());

    // ⌥ goes down: the toast names the holder on the same event, within the next run loop
    // pass; ⌃⌥ and ⌘⌥ still work, so they say nothing.
    input.key(
        at(start, 10),
        KeyEvent::OptionDown {
            modifiers: CONTROL_KEY | OPTION_KEY,
        },
    );
    input.key(
        at(start, 10),
        KeyEvent::OptionDown {
            modifiers: COMMAND_KEY | OPTION_KEY,
        },
    );
    assert!(input.port().toasts.is_empty());
    input.key(
        at(start, 20),
        KeyEvent::OptionDown {
            modifiers: OPTION_KEY,
        },
    );
    assert_eq!(
        input.port().toasts,
        ["⌥ shortcuts paused — Secure Input active (1Password)"]
    );
    assert!(matches!(
        input.port().journal.as_slice(),
        [JournalEvent::SecureInput {
            state: SecureInputState::Blocked,
            ..
        }]
    ));

    // Held for 1.5 s: the menu bar says so, once.
    for millis in (25..1_500).step_by(25) {
        input.tick(at(start, millis), true);
    }
    assert!(input.port().menu.is_empty());
    input.tick(at(start, 1_500), true);
    input.tick(at(start, 1_525), true);
    assert_eq!(
        input.port().menu,
        [Some(
            "Shortcuts paused by 1Password (Secure Input)".to_owned()
        )]
    );

    // Released: the line clears on the next tick and the episode is journaled.
    input.port_mut().secure_input = false;
    input.tick(at(start, 1_550), true);
    assert_eq!(input.port().menu.last(), Some(&None));
    assert_eq!(input.state(), InputState::Normal);
    assert!(matches!(
        input.port().journal.last(),
        Some(JournalEvent::SecureInput {
            state: SecureInputState::End,
            duration_ms: Some(1_550),
            ..
        })
    ));
}

#[test]
fn shortcuts_that_all_hold_control_or_command_ignore_secure_input() {
    for modifier in ["ctrl+alt", "cmd+alt", "ctrl+alt+cmd"] {
        let start = Instant::now();
        let mut input = started(parse(&format!("[shortcuts]\nmodifier = \"{modifier}\"")));
        input.port_mut().secure_input = true;
        input.tick(start, true);
        assert_eq!(input.state(), InputState::Normal, "{modifier}");
        input.key(
            at(start, 10),
            KeyEvent::OptionDown {
                modifiers: OPTION_KEY,
            },
        );
        input.tick(at(start, 2_000), true);
        assert!(input.port().toasts.is_empty(), "{modifier}");
        assert!(input.port().menu.is_empty(), "{modifier}");
    }
}

#[test]
fn a_recording_holds_the_hotkeys_and_resumes_with_the_table_saved_meanwhile() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    let id = id_for(&input, KEY_1, OPTION_KEY);

    assert_eq!(input.hold(start, true, false), Upkeep::Kept);
    assert_eq!(input.state(), InputState::Held(HoldReason::Recording));
    assert!(
        input
            .port()
            .logged("paused while Settings records a shortcut")
    );
    // The recorder gets the chord; nothing Spaceman registered fires.
    assert_eq!(input.hotkey(at(start, 10), id, true).run, None);

    // Settings saves the recorded chord while still holding.
    let rebound = parse("[shortcuts.bindings]\n\"ctrl+alt+b\" = \"balance\"");
    assert_eq!(input.set_shortcuts(rebound.clone()), Upkeep::Kept);
    assert_ne!(
        input.shortcuts(),
        &rebound,
        "not applied until the hold ends"
    );
    assert_eq!(input.hold(at(start, 20), true, false), Upkeep::Kept);

    assert_eq!(input.hold(at(start, 30), false, false), Upkeep::Applied);
    assert_eq!(input.state(), InputState::Normal);
    assert_eq!(input.shortcuts(), &rebound);
    assert!(input.port().logged("hotkeys: resumed"));
    assert!(input.port().logged("hotkeys: reloaded"));
    let balance = id_for(&input, 0x0b, CONTROL_KEY | OPTION_KEY);
    assert_eq!(
        input.hotkey(at(start, 40), balance, true).run,
        Some(HotkeyAction::Worker(WorkerAction::Balance))
    );
}

#[test]
fn a_recorder_left_listening_gives_the_shortcuts_back_after_a_minute() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    assert_eq!(input.hold(start, true, false), Upkeep::Kept);
    assert_eq!(input.hold(at(start, 59_999), true, false), Upkeep::Kept);
    assert_eq!(input.state(), InputState::Held(HoldReason::Recording));
    assert_eq!(
        input.hold(at(start, 60_000), true, false),
        Upkeep::Registered
    );
    assert_eq!(input.state(), InputState::Normal);
    // The same recording doesn't take them again; a new one does.
    assert_eq!(input.hold(at(start, 60_025), true, false), Upkeep::Kept);
    assert_eq!(input.state(), InputState::Normal);
    assert_eq!(input.hold(at(start, 60_050), false, false), Upkeep::Kept);
    assert_eq!(input.hold(at(start, 60_075), true, false), Upkeep::Kept);
    assert_eq!(input.state(), InputState::Held(HoldReason::Recording));

    // The tour's practice has no limit.
    let mut input = started(Shortcuts::default());
    assert_eq!(input.hold(start, false, true), Upkeep::Kept);
    assert_eq!(input.hold(at(start, 600_000), false, true), Upkeep::Kept);
    assert_eq!(input.state(), InputState::Held(HoldReason::Practicing));
    // A recording beside it says why, and ending both lets the shortcuts back.
    assert_eq!(input.hold(at(start, 600_025), true, true), Upkeep::Kept);
    assert_eq!(input.state(), InputState::Held(HoldReason::Recording));
    assert_eq!(
        input.hold(at(start, 600_050), false, false),
        Upkeep::Registered
    );
}

#[test]
fn an_unplannable_table_saved_during_a_hold_restores_the_previous_one() {
    let start = Instant::now();
    let original = parse(
        "[shortcuts]\ndefaults = false\n[shortcuts.bindings]\n'alt++' = 'none'\n'ctrl+alt+b' = 'balance'",
    );
    let unusable = parse(
        "[shortcuts]\ndefaults = false\n[shortcuts.bindings]\n'alt++' = 'none'\n'alt+shift+=' = 'balance'",
    );
    let mut input = started(original.clone());
    assert_eq!(input.hold(start, true, false), Upkeep::Kept);
    assert_eq!(input.set_shortcuts(unusable), Upkeep::Kept);
    match input.hold(at(start, 10), false, false) {
        Upkeep::Rejected(error) => {
            assert!(
                error.contains("another shortcut already uses that key"),
                "{error}"
            );
        }
        other => panic!("expected Rejected, got {other:?}"),
    }
    assert_eq!(input.shortcuts(), &original);
    assert_eq!(input.state(), InputState::Normal);
    id_for(&input, 0x0b, CONTROL_KEY | OPTION_KEY);
}

#[test]
fn a_table_carbon_refuses_after_a_hold_rolls_back_or_stops_tiling() {
    let start = Instant::now();
    let original =
        parse("[shortcuts]\ndefaults = false\n[shortcuts.bindings]\n'ctrl+alt+b' = 'balance'");
    let blocked =
        parse("[shortcuts]\ndefaults = false\n[shortcuts.bindings]\n'ctrl+alt+v' = 'balance'");

    let mut input = started(original.clone());
    assert_eq!(input.hold(start, true, false), Upkeep::Kept);
    assert_eq!(input.set_shortcuts(blocked.clone()), Upkeep::Kept);
    input.port_mut().fail_registrations = 1;
    assert_eq!(
        input.hold(at(start, 10), false, false),
        Upkeep::Rejected("hotkey is unavailable (-9878)".into())
    );
    assert_eq!(input.shortcuts(), &original);
    assert_eq!(input.state(), InputState::Normal);

    // Neither registers: no shortcut is left, so tiling must stop.
    assert_eq!(input.hold(at(start, 20), true, false), Upkeep::Kept);
    assert_eq!(input.set_shortcuts(blocked), Upkeep::Kept);
    input.port_mut().fail_registrations = 2;
    assert_eq!(
        input.hold(at(start, 30), false, false),
        Upkeep::RejectedLost {
            error: "hotkey is unavailable (-9878)".into(),
            rejected: "hotkey is unavailable (-9878)".into(),
        }
    );
    assert_eq!(input.state(), InputState::Off);
    assert!(
        input
            .port()
            .logged("could not restore the previous shortcuts")
    );
}

#[test]
fn stopping_during_a_hold_keeps_the_saved_table_for_the_next_start() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    assert_eq!(input.hold(start, true, false), Upkeep::Kept);
    let rebound = parse("[shortcuts.bindings]\n\"ctrl+alt+b\" = \"balance\"");
    assert_eq!(input.set_shortcuts(rebound.clone()), Upkeep::Kept);
    assert!(input.stop());
    assert_eq!(input.state(), InputState::Off);
    assert_eq!(input.shortcuts(), &rebound);
    // Paused, a saved table only waits for the next start.
    let respelled = parse("[shortcuts.bindings]\n\"Control + Option + B\" = \"balance\"");
    assert_eq!(input.set_shortcuts(respelled), Upkeep::Applied);
    input.start().unwrap();
    id_for(&input, 0x0b, CONTROL_KEY | OPTION_KEY);
}

#[test]
fn a_live_table_change_reloads_or_keeps_the_previous_table() {
    let mut input = started(Shortcuts::default());
    let rebound = parse("[shortcuts.bindings]\n\"ctrl+alt+b\" = \"balance\"");
    assert_eq!(input.set_shortcuts(rebound.clone()), Upkeep::Applied);
    assert_eq!(input.port().registrations, 2);
    let unusable = parse(
        "[shortcuts]\ndefaults = false\n[shortcuts.bindings]\n'alt++' = 'none'\n'alt+shift+=' = 'balance'",
    );
    assert!(matches!(input.set_shortcuts(unusable), Upkeep::Rejected(_)));
    assert_eq!(input.shortcuts(), &rebound);
    assert_eq!(
        input.port().registrations,
        2,
        "planned before releasing anything"
    );
}

#[test]
fn a_tap_timeout_forgets_pending_presses_and_journals_once_a_minute() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    input.key(start, option_chord(KEY_1, OPTION_KEY));
    input.key(at(start, 100), KeyEvent::TapDisabled(TapDisabled::Timeout));
    assert_eq!(
        input.heal(at(start, 1_000)),
        None,
        "the tap was off: no proof of a miss"
    );
    let tapped = JournalEvent::EventTapDisabled {
        reason: TapDisabledReason::Timeout,
    };
    assert_eq!(input.port().journal, std::slice::from_ref(&tapped));
    assert!(
        input
            .port()
            .logged("macOS turned it off (event_tap_timeout); turned back on")
    );

    input.key(
        at(start, 30_000),
        KeyEvent::TapDisabled(TapDisabled::Timeout),
    );
    assert_eq!(input.port().journal.len(), 1);
    input.key(
        at(start, 60_100),
        KeyEvent::TapDisabled(TapDisabled::Timeout),
    );
    assert_eq!(input.port().journal, [tapped.clone(), tapped]);
    assert!(input.port().logged("1 more times since the last report"));
}

#[test]
fn a_layout_change_registers_the_shortcuts_again_at_most_once_a_second() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    assert_eq!(input.check_layout(start), Upkeep::Kept);
    input.port_mut().layout = Some(test_layout().with_source("dvorak"));
    assert_eq!(
        input.check_layout(at(start, 500)),
        Upkeep::Kept,
        "checked a moment ago"
    );
    assert_eq!(input.check_layout(at(start, 1_000)), Upkeep::Registered);
    assert!(input.port().logged("keyboard layout changed"));
    assert_eq!(input.check_layout(at(start, 2_000)), Upkeep::Kept);
    input.port_mut().layout_unreadable = true;
    assert_eq!(
        input.check_layout(at(start, 3_000)),
        Upkeep::Trouble("Hotkeys unavailable: no keyboard layout".into())
    );
    assert_eq!(
        input.state(),
        InputState::Normal,
        "the old shortcuts keep running"
    );
}

#[test]
fn the_overlay_chord_shows_when_held_alone_and_hides_on_a_hotkey() {
    let start = Instant::now();
    let mut input = started(Shortcuts::default());
    let id = id_for(&input, KEY_1, OPTION_KEY | SHIFT_KEY);
    input.port_mut().modifiers = Modifiers::OPTION.with_shift();
    // The Lab is off: nothing.
    assert_eq!(input.tick(start, true), None);
    assert_eq!(input.hotkey(start, id, true).overlay, None);

    input.set_overlay_lab(true);
    let start = at(start, 5_000);
    assert_eq!(input.tick(start, true), None);
    assert_eq!(input.tick(at(start, 60), true), Some(HoldChange::Warm));
    assert_eq!(input.tick(at(start, 150), true), Some(HoldChange::Show));
    assert_eq!(
        input.hotkey(at(start, 200), id, true).overlay,
        Some(HoldChange::Hide)
    );
    // Paused tiling never shows it.
    input.port_mut().modifiers = Modifiers::default();
    input.tick(at(start, 300), true);
    input.port_mut().modifiers = Modifiers::OPTION.with_shift();
    assert_eq!(input.tick(at(start, 400), false), None);
    assert_eq!(input.tick(at(start, 1_000), false), None);
}

/// Key codes of `b` and `v` in [`test_layout`].
const KEY_B: u32 = 0x0b;
const KEY_V: u32 = 0x09;
const HYPER: u32 = CONTROL_KEY | OPTION_KEY | COMMAND_KEY;

fn toggle_pause_on(chord: &str) -> Shortcuts {
    parse(&format!(
        "[shortcuts.bindings]\n\"{chord}\" = \"toggle-pause\""
    ))
}

#[test]
fn pausing_keeps_only_toggle_pause_registered_and_it_resumes() {
    let start = Instant::now();
    let mut input = started(toggle_pause_on("ctrl+alt+cmd+b"));
    let toggle = id_for(&input, KEY_B, HYPER);
    assert_eq!(
        input.hotkey(start, toggle, true).run,
        Some(HotkeyAction::TogglePause)
    );

    // Paused: every other shortcut is released, and toggle-pause registers on its own.
    assert!(!input.stop());
    assert_eq!(input.state(), InputState::Standby);
    assert!(
        !input.has_shortcuts(),
        "tiling's shortcuts are not registered"
    );
    assert_eq!(input.port().registrations, 2);
    let table = input.table().unwrap();
    assert_eq!(table.len(), 1);
    assert_eq!(table.id_for(KEY_1, OPTION_KEY), None);
    let toggle = id_for(&input, KEY_B, HYPER);
    assert_eq!(
        input.hotkey(at(start, 20), toggle, false).run,
        Some(HotkeyAction::TogglePause),
        "toggle-pause runs while tiling is paused"
    );
    assert!(input.port().logged("hotkey: pause or resume tiling"));

    // Resuming registers every shortcut again in its place.
    input.start().unwrap();
    assert_eq!(input.state(), InputState::Normal);
    assert_eq!(input.port().registrations, 3);
    let switch = id_for(&input, KEY_1, OPTION_KEY);
    assert_eq!(
        input.hotkey(at(start, 30), switch, true).run,
        Some(HotkeyAction::Worker(workspace(1)))
    );
    id_for(&input, KEY_B, HYPER);
}

#[test]
fn without_toggle_pause_pausing_registers_nothing() {
    let mut input = started(Shortcuts::default());
    assert!(!input.stop());
    assert_eq!(input.state(), InputState::Off);
    assert_eq!(input.port().registrations, 1);
}

#[test]
fn a_toggle_press_is_never_replayed_and_secure_input_is_quiet_on_standby() {
    let start = Instant::now();
    let mut input = started(toggle_pause_on("alt+b"));
    // The tap's report of a toggle-pause press can reach the table it swapped in.
    input.key(start, option_chord(KEY_B, OPTION_KEY));
    assert_eq!(input.heal(at(start, 1_000)), None);
    assert_eq!(input.port().registrations, 1);

    input.stop();
    input.port_mut().secure_input = true;
    input.tick(at(start, 2_000), false);
    input.tick(at(start, 4_000), false);
    assert_eq!(input.state(), InputState::Standby);
    assert!(input.port().logged("secure input: held by"));
    assert!(input.port().menu.is_empty(), "{:?}", input.port().menu);
}

#[test]
fn on_standby_a_recording_releases_toggle_pause_and_a_saved_table_moves_it() {
    let start = Instant::now();
    let mut input = started(toggle_pause_on("ctrl+alt+cmd+b"));
    input.stop();
    let old = id_for(&input, KEY_B, HYPER);

    // Settings records a chord: toggle-pause lets go of the keyboard too.
    assert_eq!(input.hold(start, true, false), Upkeep::Kept);
    assert_eq!(input.state(), InputState::Held(HoldReason::Recording));
    assert_eq!(input.hotkey(at(start, 10), old, false).run, None);
    let moved = toggle_pause_on("ctrl+alt+cmd+v");
    assert_eq!(input.set_shortcuts(moved.clone()), Upkeep::Kept);
    // The hold ends: only toggle-pause comes back, on its new chord.
    assert_eq!(input.hold(at(start, 20), false, false), Upkeep::Applied);
    assert_eq!(input.state(), InputState::Standby);
    assert_eq!(input.shortcuts(), &moved);
    assert_eq!(input.table().unwrap().len(), 1);
    assert_eq!(input.table().unwrap().id_for(KEY_B, HYPER), None);
    id_for(&input, KEY_V, HYPER);

    // A table saved while paused without toggle-pause releases it, and one with it binds it.
    assert_eq!(input.set_shortcuts(Shortcuts::default()), Upkeep::Applied);
    assert_eq!(input.state(), InputState::Off);
    assert_eq!(input.set_shortcuts(moved), Upkeep::Applied);
    assert_eq!(input.state(), InputState::Standby);
    input.start().unwrap();
    assert_eq!(input.state(), InputState::Normal);
}
