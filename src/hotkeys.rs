mod command_tab;
mod table;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::c_void,
    ptr,
    sync::{Arc, mpsc::Sender},
};

pub(crate) use command_tab::CommandTabKeys;
pub(crate) use table::HotkeyTable;

use crate::{
    Direction, DisplayTarget, ResizeDirection, WorkspaceId,
    app::{Action, WorkerAction},
    keyboard_layout::{
        LayoutFingerprint, LayoutSnapshot, LogicalKey, OPTION_LAYER_PUNCTUATION, SemanticKey,
    },
    scratchpad::ScratchpadCommand,
    shortcuts::{self, Binding, Command, Shortcuts},
};

const EVENT_CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
const EVENT_HOTKEY_PRESSED: u32 = 5;
pub(crate) const COMMAND_KEY: u32 = 1 << 8;
pub(crate) const SHIFT_KEY: u32 = 1 << 9;
pub(crate) const OPTION_KEY: u32 = 1 << 11;
pub(crate) const CONTROL_KEY: u32 = 1 << 12;

/// Whether Secure Event Input stops a hotkey with these Carbon modifiers: WindowServer skips
/// every chord without ⌘ or ⌃ while any process holds it, and the key reaches the focused app.
pub(crate) const fn pauses_under_secure_input(modifiers: u32) -> bool {
    modifiers & (COMMAND_KEY | CONTROL_KEY) == 0
}
const SIGNATURE: u32 = u32::from_be_bytes(*b"SPMN");
/// Carbon's `eventNotHandledErr`: the next handler on the target gets the event.
const EVENT_NOT_HANDLED: i32 = -9874;

#[repr(C)]
struct EventTypeSpec {
    event_class: u32,
    event_kind: u32,
}

#[repr(C)]
struct EventHotKeyId {
    signature: u32,
    id: u32,
}

type EventHandler = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn InstallEventHandler(
        target: *mut c_void,
        handler: EventHandler,
        event_type_count: u32,
        event_types: *const EventTypeSpec,
        user_data: *mut c_void,
        handler_ref: *mut *mut c_void,
    ) -> i32;
    fn RemoveEventHandler(handler_ref: *mut c_void) -> i32;
    fn GetEventDispatcherTarget() -> *mut c_void;
    fn RegisterEventHotKey(
        key_code: u32,
        modifiers: u32,
        hotkey_id: EventHotKeyId,
        target: *mut c_void,
        options: u32,
        hotkey_ref: *mut *mut c_void,
    ) -> i32;
    fn UnregisterEventHotKey(hotkey_ref: *mut c_void) -> i32;
    fn GetEventParameter(
        event: *mut c_void,
        name: u32,
        desired_type: u32,
        actual_type: *mut u32,
        buffer_size: u32,
        actual_size: *mut u32,
        data: *mut c_void,
    ) -> i32;
}

pub struct Hotkeys {
    registrations: Vec<*mut c_void>,
    handler: *mut c_void,
    context: Option<Box<HandlerContext>>,
    table: HotkeyTable,
}

/// Signals the main run loop to drain queued hotkey actions immediately instead of waiting for
/// the periodic `NSTimer` tick.
pub(crate) type HotkeyWake = Arc<dyn Fn() + Send + Sync>;

/// Read by the Carbon handler.
struct HandlerContext {
    sender: Sender<Action>,
    wake: HotkeyWake,
}

impl HandlerContext {
    fn dispatch(&self, hotkey_id: u32) {
        if self.sender.send(Action::Hotkey(hotkey_id)).is_ok() {
            (self.wake)();
        }
    }
}

#[derive(Debug)]
pub(crate) struct HotkeyPlan {
    registrations: Vec<Registration>,
    layout_fingerprint: LayoutFingerprint,
    /// Shortcuts this keyboard layout could not map. Each one is skipped on its own; the
    /// rest of the plan, and automatic tiling, keep running.
    warnings: Vec<String>,
}

#[derive(Clone, Debug)]
struct Registration {
    key_code: u32,
    modifiers: u32,
    action: HotkeyAction,
    description: String,
}

/// What a registered shortcut does when pressed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum HotkeyAction {
    Worker(WorkerAction),
    /// `toggle-pause`: the menu's Pause/Resume Tiling item, run on the main thread. The only
    /// shortcut registered while tiling is paused ([`HotkeyPlan::standby`]).
    TogglePause,
}

impl HotkeyPlan {
    pub(crate) fn current(enabled: &[WorkspaceId], shortcuts: &Shortcuts) -> Result<Self, String> {
        let layout = LayoutSnapshot::current().map_err(|error| error.to_string())?;
        Self::from_layout(enabled, shortcuts, &layout)
    }

    pub(crate) fn from_layout(
        enabled: &[WorkspaceId],
        shortcuts: &Shortcuts,
        layout: &LayoutSnapshot,
    ) -> Result<Self, String> {
        let mut plan = PlanBuilder::new(layout, 18 + enabled.len() * 2 + shortcuts.bindings.len());
        // `[shortcuts]` bindings claim their chords first, so a built-in shortcut on the same
        // chord quietly gives way instead of colliding.
        let named = enabled
            .iter()
            .copied()
            .filter(|workspace| workspace.letter().is_some())
            .collect::<Vec<_>>();
        for binding in &shortcuts.bindings {
            // `none` on a built-in chord unbinds that built-in shortcut by name. Reserving the
            // physical key instead would also silence a different built-in on a layout that
            // types the character with Shift: Nordic and German `ctrl+alt+/` is Control+Option
            // +Shift+7, Move to workspace 7's chord (#974).
            if binding.command.is_none()
                && shortcuts.defaults
                && shortcuts::is_built_in_chord(binding.chord, shortcuts.modifier, &named)
            {
                plan.unbound.push((
                    logical_key(binding.chord.key),
                    carbon_modifiers(binding.chord.modifiers),
                ));
                continue;
            }
            plan.push_binding(binding, enabled);
        }
        if shortcuts.defaults {
            push_defaults(&mut plan, enabled, carbon_modifiers(shortcuts.modifier));
        }
        if shortcuts.scratchpad {
            push_scratchpad(&mut plan);
        }

        if plan.registrations.is_empty() {
            return Err(match plan.warnings.first() {
                Some(warning) => format!("no shortcut could be planned: {warning}"),
                None => "no shortcut could be planned".into(),
            });
        }
        Ok(Self {
            registrations: plan.registrations,
            layout_fingerprint: layout.fingerprint().clone(),
            warnings: plan.warnings,
        })
    }

    /// The keyboard layout this plan was made for.
    pub(crate) const fn fingerprint(&self) -> &LayoutFingerprint {
        &self.layout_fingerprint
    }

    /// Only the `toggle-pause` shortcuts, on the chords this plan gave them: what stays
    /// registered while tiling is paused. `None` when it has none.
    pub(crate) fn standby(self) -> Option<Self> {
        let registrations = self
            .registrations
            .into_iter()
            .filter(|registration| registration.action == HotkeyAction::TogglePause)
            .collect::<Vec<_>>();
        (!registrations.is_empty()).then(|| Self {
            registrations,
            layout_fingerprint: self.layout_fingerprint,
            // The whole table's, logged when tiling starts.
            warnings: Vec::new(),
        })
    }
}

/// The built-in shortcuts, in priority order.
/// `base` is `[shortcuts] modifier`'s Carbon modifiers; Move shortcuts add Shift to it.
fn push_defaults(plan: &mut PlanBuilder<'_>, enabled: &[WorkspaceId], base: u32) {
    let claimed_letters = enabled
        .iter()
        .filter_map(|workspace| workspace.letter().map(|letter| letter.to_ascii_lowercase()))
        .collect::<Vec<_>>();
    for workspace in WorkspaceId::all().filter(|workspace| enabled.contains(workspace)) {
        let key = match (workspace.number(), workspace.letter()) {
            (Some(number), _) => LogicalKey::Semantic(SemanticKey::Workspace(number)),
            (_, Some(letter)) => LogicalKey::Character(letter.to_ascii_lowercase()),
            _ => unreachable!("workspace ID is always valid"),
        };
        plan.push(
            key,
            base,
            WorkerAction::SwitchWorkspace(workspace),
            format!("switch workspace {workspace}"),
        );
        plan.push(
            key,
            base | SHIFT_KEY,
            WorkerAction::MoveFocused(workspace),
            format!("move window to workspace {workspace}"),
        );
    }
    for (character, direction, name) in [
        ('h', Direction::Left, "left"),
        ('j', Direction::Down, "down"),
        ('k', Direction::Up, "up"),
        ('l', Direction::Right, "right"),
    ] {
        if claimed_letters.contains(&character) {
            continue;
        }
        plan.push(
            LogicalKey::Character(character),
            base,
            WorkerAction::Focus(direction),
            format!("focus {name}"),
        );
        plan.push(
            LogicalKey::Character(character),
            base | SHIFT_KEY,
            WorkerAction::Reorder(direction),
            format!("move window {name}"),
        );
    }
    for (key, modifiers, action, description) in [
        (
            LogicalKey::Character('f'),
            base | SHIFT_KEY,
            WorkerAction::ToggleFullscreenLayout,
            "toggle fullscreen layout",
        ),
        (
            LogicalKey::Semantic(SemanticKey::Space),
            base | SHIFT_KEY,
            WorkerAction::ToggleFloat,
            "toggle floating window",
        ),
        (
            LogicalKey::Character('/'),
            base,
            WorkerAction::ToggleLayout,
            "toggle layout",
        ),
        (
            LogicalKey::Character('`'),
            base,
            WorkerAction::CycleFocus,
            "cycle workspace windows",
        ),
        (
            LogicalKey::Character('`'),
            base | SHIFT_KEY,
            WorkerAction::CycleFocusPrevious,
            "cycle workspace windows backward",
        ),
        (
            LogicalKey::Semantic(SemanticKey::Tab),
            base,
            WorkerAction::WorkspaceBackAndForth,
            "workspace back-and-forth",
        ),
        (
            LogicalKey::Semantic(SemanticKey::Tab),
            base | SHIFT_KEY,
            WorkerAction::MoveWorkspaceToDisplay(DisplayTarget::Next),
            "move workspace to next display",
        ),
        (
            LogicalKey::Character('-'),
            base,
            WorkerAction::Resize(ResizeDirection::Shrink),
            "shrink layout",
        ),
        (
            LogicalKey::Character('='),
            base,
            WorkerAction::Resize(ResizeDirection::Grow),
            "grow layout",
        ),
    ] {
        if matches!(key, LogicalKey::Character(character) if claimed_letters.contains(&character)) {
            continue;
        }
        plan.push(key, modifiers, action, description);
    }
}

/// The Scratchpad Lab's shortcuts, planned only while `[labs] scratchpad` is on so a default
/// install registers exactly the built-in set.
fn push_scratchpad(plan: &mut PlanBuilder<'_>) {
    for (modifiers, command, description) in [
        (
            OPTION_KEY,
            ScratchpadCommand::Toggle,
            "show or hide the scratchpad",
        ),
        (
            OPTION_KEY | SHIFT_KEY,
            ScratchpadCommand::Mark,
            "move window to or from the scratchpad",
        ),
    ] {
        plan.push(
            LogicalKey::Character('\\'),
            modifiers,
            WorkerAction::Scratchpad(command),
            description,
        );
    }
}

/// What a `[shortcuts]` command does: the worker action it queues, but for `toggle-pause`.
fn hotkey_action(command: &Command) -> HotkeyAction {
    HotkeyAction::Worker(match command {
        Command::TogglePause => return HotkeyAction::TogglePause,
        Command::Switch(workspace) => WorkerAction::SwitchWorkspace(*workspace),
        Command::Move(workspace) => WorkerAction::MoveFocused(*workspace),
        Command::MoveFollow(workspace) => WorkerAction::MoveFocusedFollow(*workspace),
        Command::SwitchStep(step) => WorkerAction::StepWorkspace(*step),
        Command::MoveStep(step) => WorkerAction::MoveFocusedStep {
            step: *step,
            follow: false,
        },
        Command::MoveStepFollow(step) => WorkerAction::MoveFocusedStep {
            step: *step,
            follow: true,
        },
        Command::MoveTab(workspace) => WorkerAction::MoveTab {
            target: *workspace,
            follow: false,
        },
        Command::MoveTabFollow(workspace) => WorkerAction::MoveTab {
            target: *workspace,
            follow: true,
        },
        Command::BackAndForth => WorkerAction::WorkspaceBackAndForth,
        Command::MoveWorkspace(target) => WorkerAction::MoveWorkspaceToDisplay(target.clone()),
        Command::Focus(direction) => WorkerAction::Focus(*direction),
        Command::FocusNext => WorkerAction::CycleFocus,
        Command::FocusPrev => WorkerAction::CycleFocusPrevious,
        Command::FocusRecent => WorkerAction::FocusRecent,
        Command::MoveDirection(direction) => WorkerAction::Reorder(*direction),
        Command::Layout => WorkerAction::ToggleLayout,
        Command::Fullscreen => WorkerAction::ToggleFullscreenLayout,
        Command::Float => WorkerAction::ToggleFloat,
        Command::Pin => WorkerAction::TogglePin,
        Command::Resize(direction) => WorkerAction::Resize(*direction),
        Command::ResizeTo(axis, points) => WorkerAction::ResizeTo(*axis, *points),
        Command::Balance => WorkerAction::Balance,
        Command::Retile => WorkerAction::Retile,
    })
}

/// The virtual key and Carbon modifiers `chord` is pressed as on the active keyboard layout: the
/// key a shortcut with nothing else on it registers. `None` when the layout has no key for it.
pub(crate) fn key_press(chord: shortcuts::Chord) -> Option<(u32, u32)> {
    key_press_on(&LayoutSnapshot::current().ok()?, chord)
}

fn key_press_on(layout: &LayoutSnapshot, chord: shortcuts::Chord) -> Option<(u32, u32)> {
    let key = layout
        .candidates(logical_key(chord.key))
        .ok()?
        .into_iter()
        .next()?;
    let shift = if key.shift { SHIFT_KEY } else { 0 };
    Some((key.key_code, carbon_modifiers(chord.modifiers) | shift))
}

fn logical_key(key: shortcuts::Key) -> LogicalKey {
    match key {
        shortcuts::Key::Character(character) => LogicalKey::Character(character),
        shortcuts::Key::Number(number) => LogicalKey::Semantic(SemanticKey::Workspace(number)),
        // Tab and Space are the built-in shortcuts' own semantic keys (same virtual key codes),
        // so a binding spelled `alt+tab` names the same key the built-in shortcut does.
        shortcuts::Key::Code(0x30) => LogicalKey::Semantic(SemanticKey::Tab),
        shortcuts::Key::Code(0x31) => LogicalKey::Semantic(SemanticKey::Space),
        shortcuts::Key::Code(code) => LogicalKey::Semantic(SemanticKey::KeyCode(code)),
    }
}

fn carbon_modifiers(modifiers: shortcuts::Modifiers) -> u32 {
    [
        (modifiers.command, COMMAND_KEY),
        (modifiers.control, CONTROL_KEY),
        (modifiers.option, OPTION_KEY),
        (modifiers.shift, SHIFT_KEY),
    ]
    .into_iter()
    .filter(|(held, _)| *held)
    .fold(0, |bits, (_, bit)| bits | bit)
}

/// Builds a plan in priority order, keeping the first shortcut that claims a chord and
/// skipping later ones that would collide. Unusual layouts (Italian, AZERTY) reset two
/// characters onto one physical key with different Shift states, and that must cost one
/// shortcut rather than every shortcut and automatic tiling.
struct PlanBuilder<'a> {
    layout: &'a LayoutSnapshot,
    registrations: Vec<Registration>,
    occupied: BTreeMap<(u32, u32), String>,
    /// Chords a `[shortcuts]` binding claimed (or unbound); built-in shortcuts skip them quietly.
    user_chords: BTreeSet<(u32, u32)>,
    /// Built-in shortcuts a `none` binding unbinds, as their key and Carbon modifiers before
    /// the layout adds Shift.
    unbound: Vec<(LogicalKey, u32)>,
    /// Shortcuts this layout could not map, kept for diagnosis instead of pausing the agent.
    warnings: Vec<String>,
}

impl<'a> PlanBuilder<'a> {
    fn new(layout: &'a LayoutSnapshot, capacity: usize) -> Self {
        Self {
            layout,
            registrations: Vec::with_capacity(capacity),
            occupied: BTreeMap::new(),
            user_chords: BTreeSet::new(),
            unbound: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Claims a `[shortcuts]` binding's chord: registers its command, or for `none` only
    /// reserves the chord so no built-in shortcut takes it.
    fn push_binding(&mut self, binding: &Binding, enabled: &[WorkspaceId]) {
        let source = &binding.source;
        let candidates = match self.layout.candidates(logical_key(binding.chord.key)) {
            Ok(candidates) => candidates,
            Err(error) => {
                self.warnings
                    .push(format!("skipped shortcut {source}: {error}"));
                return;
            }
        };
        let base = carbon_modifiers(binding.chord.modifiers);
        let Some(chord) = candidates
            .into_iter()
            .map(|candidate| {
                let shift = if candidate.shift { SHIFT_KEY } else { 0 };
                (candidate.key_code, base | shift)
            })
            .find(|chord| !self.occupied.contains_key(chord))
        else {
            self.warnings.push(format!(
                "skipped shortcut {source}: another shortcut already uses that key"
            ));
            return;
        };
        self.user_chords.insert(chord);
        let Some(command) = &binding.command else {
            self.occupied.insert(chord, format!("{source} (unbound)"));
            return;
        };
        if let Some(workspace) = command.workspace()
            && !enabled.contains(&workspace)
        {
            self.occupied
                .insert(chord, format!("{source} (unavailable)"));
            self.warnings.push(format!(
                "skipped shortcut {source}: workspace {workspace} is not enabled on a managed display"
            ));
            return;
        }
        let description = command.description();
        self.occupied.insert(chord, description.clone());
        self.registrations.push(Registration {
            key_code: chord.0,
            modifiers: chord.1,
            action: hotkey_action(command),
            description,
        });
    }

    fn push(
        &mut self,
        key: LogicalKey,
        modifiers: u32,
        action: WorkerAction,
        description: impl Into<String>,
    ) {
        if self.unbound.contains(&(key, modifiers)) {
            return;
        }
        let description = description.into();
        let candidates = match self.layout.candidates(key) {
            Ok(candidates) => candidates,
            Err(error) => {
                self.warnings
                    .push(format!("skipped {description}: {error}"));
                return;
            }
        };
        let mut types = None;
        for candidate in candidates {
            let modifiers = modifiers | if candidate.shift { SHIFT_KEY } else { 0 };
            let chord = (candidate.key_code, modifiers);
            if self.user_chords.contains(&chord) {
                // A `[shortcuts]` binding replaced this built-in shortcut.
                return;
            }
            if self.occupied.contains_key(&chord) {
                continue;
            }
            if let Some(character) = self.option_layer_punctuation(chord) {
                types.get_or_insert((chord, character));
                continue;
            }
            self.occupied.insert(chord, description.clone());
            self.registrations.push(Registration {
                key_code: chord.0,
                modifiers,
                action: HotkeyAction::Worker(action),
                description,
            });
            return;
        }
        if let Some((chord, character)) = types {
            self.warnings.push(format!(
                "skipped {description}: {} is how this keyboard layout types {character:?}; bind \
                 that chord in [shortcuts.bindings] to take it anyway, or set [shortcuts] \
                 modifier = \"ctrl+alt\" to move the built-in shortcuts off plain Option",
                self.chord_label(chord)
            ));
            return;
        }
        self.warnings.push(format!(
            "skipped {description}: every key it can use is already taken"
        ));
    }

    /// The punctuation `chord` types when it is plain Option (with or without Shift) and the
    /// layout has no other way to type it. Only built-in shortcuts ask; a binding is the
    /// user's choice.
    fn option_layer_punctuation(&self, (key_code, modifiers): (u32, u32)) -> Option<char> {
        if modifiers & OPTION_KEY == 0 || modifiers & (COMMAND_KEY | CONTROL_KEY) != 0 {
            return None;
        }
        self.layout
            .option_only_character(key_code, modifiers & SHIFT_KEY != 0)
            .filter(|character| OPTION_LAYER_PUNCTUATION.contains(character))
    }

    /// `Option+Shift+7`: a chord as the keycaps of this layout name it.
    fn chord_label(&self, (key_code, modifiers): (u32, u32)) -> String {
        let mut label = String::new();
        for (bit, name) in [
            (CONTROL_KEY, "Control+"),
            (OPTION_KEY, "Option+"),
            (SHIFT_KEY, "Shift+"),
            (COMMAND_KEY, "Command+"),
        ] {
            if modifiers & bit != 0 {
                label.push_str(name);
            }
        }
        match self.layout.base_character(key_code) {
            Some(character) => label.extend(character.to_uppercase()),
            None => label = format!("{label}key {key_code}"),
        }
        label
    }
}

impl Hotkeys {
    pub fn install(
        sender: Sender<Action>,
        wake: HotkeyWake,
        plan: HotkeyPlan,
    ) -> Result<Self, String> {
        let context = Box::new(HandlerContext { sender, wake });
        let context_pointer = (&raw const *context).cast_mut();
        let event_type = EventTypeSpec {
            event_class: EVENT_CLASS_KEYBOARD,
            event_kind: EVENT_HOTKEY_PRESSED,
        };
        let mut handler = ptr::null_mut();
        // SAFETY: `event_type` lives across installation, `context` stays heap-pinned in `self`
        // (or is leaked if removal fails), and `handler` is a valid out-pointer.
        let status = unsafe {
            InstallEventHandler(
                GetEventDispatcherTarget(),
                hotkey_handler,
                1,
                &raw const event_type,
                context_pointer.cast(),
                &raw mut handler,
            )
        };
        if status != 0 {
            return Err(format!("failed to install hotkey handler ({status})"));
        }

        let HotkeyPlan {
            registrations,
            layout_fingerprint,
            warnings,
        } = plan;
        let mut hotkeys = Self {
            registrations: Vec::with_capacity(registrations.len()),
            handler,
            context: Some(context),
            table: HotkeyTable::new(layout_fingerprint),
        };
        // Shortcuts the layout already skipped are the first reasons a plan can be thin.
        let mut failures = warnings;
        for registration in registrations {
            // A chord another app already owns (or macOS refuses) costs only that shortcut.
            let id = u32::try_from(hotkeys.table.len())
                .map_err(|_| "too many hotkeys to register".to_owned())?;
            match hotkeys.register(registration.key_code, registration.modifiers, id) {
                Ok(()) => hotkeys.table.push(registration),
                Err(error) => {
                    failures.push(format!("skipped {}: {error}", registration.description))
                }
            }
        }
        if hotkeys.table.is_empty() {
            return Err(match failures.first() {
                Some(failure) => failure.clone(),
                None => "no shortcut could be registered".into(),
            });
        }
        hotkeys.table.set_skipped(failures);
        Ok(hotkeys)
    }

    fn register(&mut self, key_code: u32, modifiers: u32, id: u32) -> Result<(), String> {
        let mut registration = ptr::null_mut();
        // SAFETY: Carbon's event dispatcher target is valid on the main thread and `registration`
        // is a valid out-pointer.
        let status = unsafe {
            RegisterEventHotKey(
                key_code,
                modifiers,
                EventHotKeyId {
                    signature: SIGNATURE,
                    id,
                },
                GetEventDispatcherTarget(),
                0,
                &raw mut registration,
            )
        };
        if status != 0 {
            return Err(format!("hotkey is unavailable ({status})"));
        }
        self.registrations.push(registration);
        Ok(())
    }
}

impl AsRef<HotkeyTable> for Hotkeys {
    fn as_ref(&self) -> &HotkeyTable {
        &self.table
    }
}

impl Drop for Hotkeys {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            // SAFETY: Each registration handle came from a successful `RegisterEventHotKey` call.
            unsafe { UnregisterEventHotKey(registration) };
        }
        // SAFETY: `self.handler` came from a successful `InstallEventHandler` call.
        let removed = unsafe { RemoveEventHandler(self.handler) };
        if removed != 0
            && let Some(context) = self.context.take()
        {
            Box::leak(context);
        }
    }
}

unsafe extern "C" fn hotkey_handler(
    _: *mut c_void,
    event: *mut c_void,
    user_data: *mut c_void,
) -> i32 {
    // SAFETY: `user_data` points to the `HandlerContext` boxed in `Hotkeys::install`, which
    // outlives the installed Carbon event handler.
    let context = unsafe { &*user_data.cast::<HandlerContext>() };
    let mut hotkey_id = EventHotKeyId {
        signature: 0,
        id: 0,
    };
    // SAFETY: `event` is provided by Carbon for `EVENT_HOTKEY_PRESSED`, and `hotkey_id` matches
    // the expected `EventHotKeyId` layout and byte count.
    let status = unsafe {
        GetEventParameter(
            event,
            u32::from_be_bytes(*b"----"),
            u32::from_be_bytes(*b"hkid"),
            ptr::null_mut(),
            u32::try_from(std::mem::size_of::<EventHotKeyId>()).unwrap_or_default(),
            ptr::null_mut(),
            (&raw mut hotkey_id).cast(),
        )
    };
    if status != 0 || hotkey_id.signature != SIGNATURE {
        // Another registration's (the ⌘Tab switcher's): its own handler takes it.
        return EVENT_NOT_HANDLED;
    }
    context.dispatch(hotkey_id.id);
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> LayoutSnapshot {
        LayoutSnapshot::for_test(
            vec![
                (60, 'h', false, false),
                (61, 'j', false, false),
                (62, 'k', false, false),
                (63, 'l', false, false),
                (64, 'f', false, false),
                (65, '/', false, false),
                (66, '-', false, false),
                (67, '=', false, false),
                (68, '`', false, false),
            ],
            vec![],
        )
    }

    fn action<'a>(plan: &'a HotkeyPlan, description: &str) -> Option<&'a WorkerAction> {
        plan.registrations
            .iter()
            .find(|registration| registration.description == description)
            .and_then(|registration| worker(&registration.action))
    }

    fn worker(action: &HotkeyAction) -> Option<&WorkerAction> {
        match action {
            HotkeyAction::Worker(action) => Some(action),
            HotkeyAction::TogglePause => None,
        }
    }

    #[test]
    fn pin_shortcut_runs_the_same_action_as_ctl_pin() {
        assert_eq!(
            hotkey_action(&Command::Pin),
            HotkeyAction::Worker(WorkerAction::TogglePin)
        );
    }

    #[test]
    fn last_used_window_shortcut_runs_the_same_action_as_ctl_focus_recent() {
        assert_eq!(
            hotkey_action(&Command::FocusRecent),
            HotkeyAction::Worker(WorkerAction::FocusRecent)
        );
    }

    #[test]
    fn toggle_pause_is_the_only_shortcut_kept_on_standby() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let bound = shortcuts(true, r#""ctrl+alt+cmd+f" = "toggle-pause""#);
        let plan = HotkeyPlan::from_layout(&enabled, &bound, &layout()).unwrap();
        assert_eq!(
            plan.registrations.len(),
            38,
            "the built-ins and toggle-pause"
        );
        let standby = plan.standby().unwrap();
        assert_eq!(standby.registrations.len(), 1);
        let toggle = &standby.registrations[0];
        assert_eq!(toggle.action, HotkeyAction::TogglePause);
        assert_eq!(toggle.key_code, 64);
        assert_eq!(toggle.modifiers, CONTROL_KEY | OPTION_KEY | COMMAND_KEY);
        assert_eq!(toggle.description, "pause or resume tiling");
        // A table without it keeps nothing registered while paused.
        let defaults = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &layout());
        assert!(defaults.unwrap().standby().is_none());
    }

    #[test]
    fn registrations_carry_switch_move_layout_and_float_actions_including_zero_key() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &layout()).unwrap();
        let one = WorkspaceId::new(1).unwrap();
        let ten = WorkspaceId::new(10).unwrap();
        for (description, expected) in [
            ("switch workspace 1", WorkerAction::SwitchWorkspace(one)),
            (
                "toggle fullscreen layout",
                WorkerAction::ToggleFullscreenLayout,
            ),
            ("toggle floating window", WorkerAction::ToggleFloat),
            ("toggle layout", WorkerAction::ToggleLayout),
            (
                "workspace back-and-forth",
                WorkerAction::WorkspaceBackAndForth,
            ),
            (
                "move workspace to next display",
                WorkerAction::MoveWorkspaceToDisplay(DisplayTarget::Next),
            ),
            (
                "shrink layout",
                WorkerAction::Resize(ResizeDirection::Shrink),
            ),
            ("grow layout", WorkerAction::Resize(ResizeDirection::Grow)),
            ("cycle workspace windows", WorkerAction::CycleFocus),
            (
                "cycle workspace windows backward",
                WorkerAction::CycleFocusPrevious,
            ),
            ("focus left", WorkerAction::Focus(Direction::Left)),
            ("focus right", WorkerAction::Focus(Direction::Right)),
            ("move window left", WorkerAction::Reorder(Direction::Left)),
            ("move window right", WorkerAction::Reorder(Direction::Right)),
            ("switch workspace 10", WorkerAction::SwitchWorkspace(ten)),
            (
                "move window to workspace 10",
                WorkerAction::MoveFocused(ten),
            ),
        ] {
            assert_eq!(action(&plan, description), Some(&expected), "{description}");
        }
    }

    #[test]
    fn scratchpad_shortcuts_register_only_while_the_lab_is_on() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let layout = LayoutSnapshot::for_test(vec![(42, '\\', false, false)], vec![]);
        let scratchpad = |plan: &HotkeyPlan| {
            plan.registrations
                .iter()
                .filter_map(|registration| match &registration.action {
                    HotkeyAction::Worker(action @ WorkerAction::Scratchpad(_)) => Some((
                        registration.key_code,
                        registration.modifiers,
                        action.clone(),
                    )),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };

        let off = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &layout).unwrap();
        assert!(scratchpad(&off).is_empty());

        let shortcuts = Shortcuts {
            scratchpad: true,
            ..Shortcuts::default()
        };
        let on = HotkeyPlan::from_layout(&enabled, &shortcuts, &layout).unwrap();
        assert_eq!(
            scratchpad(&on),
            vec![
                (
                    42,
                    OPTION_KEY,
                    WorkerAction::Scratchpad(ScratchpadCommand::Toggle)
                ),
                (
                    42,
                    OPTION_KEY | SHIFT_KEY,
                    WorkerAction::Scratchpad(ScratchpadCommand::Mark)
                ),
            ]
        );
        assert_eq!(on.registrations.len(), off.registrations.len() + 2);
    }

    #[test]
    fn full_plan_contains_all_thirty_seven_registrations() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &layout()).unwrap();
        assert_eq!(plan.registrations.len(), 37);
        assert!(plan.registrations.capacity() >= 37);
        let move_ws = plan
            .registrations
            .iter()
            .find(|registration| {
                worker(&registration.action)
                    == Some(&WorkerAction::MoveWorkspaceToDisplay(DisplayTarget::Next))
            })
            .unwrap();
        assert_eq!(move_ws.modifiers, OPTION_KEY | SHIFT_KEY);
    }

    #[test]
    fn float_shortcut_is_option_shift_space_and_collides_with_nothing() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &layout()).unwrap();
        let float = plan
            .registrations
            .iter()
            .filter(|registration| worker(&registration.action) == Some(&WorkerAction::ToggleFloat))
            .collect::<Vec<_>>();
        assert_eq!(float.len(), 1);
        // Physical kVK_Space, so every keyboard layout can press it.
        assert_eq!(float[0].key_code, 0x31);
        assert_eq!(float[0].modifiers, OPTION_KEY | SHIFT_KEY);
        assert_eq!(float[0].description, "toggle floating window");

        let mut chords = plan
            .registrations
            .iter()
            .map(|registration| (registration.key_code, registration.modifiers))
            .collect::<Vec<_>>();
        chords.sort_unstable();
        let mut unique = chords.clone();
        unique.dedup();
        assert_eq!(
            chords, unique,
            "every planned chord must be registered once"
        );
    }

    #[test]
    fn named_workspace_claims_its_letter_shortcuts() {
        let mut enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        enabled.push(WorkspaceId::named('H').unwrap());
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &layout()).unwrap();
        let h = WorkspaceId::named('H').unwrap();
        assert_eq!(
            action(&plan, "switch workspace H"),
            Some(&WorkerAction::SwitchWorkspace(h))
        );
        assert_eq!(
            action(&plan, "move window to workspace H"),
            Some(&WorkerAction::MoveFocused(h))
        );
        assert_eq!(action(&plan, "focus left"), None);
        assert_eq!(action(&plan, "move window left"), None);
    }

    #[test]
    fn layout_required_shift_is_composed_with_command_modifiers() {
        let layout = LayoutSnapshot::for_test(
            vec![
                (60, 'h', false, false),
                (61, 'j', false, false),
                (62, 'k', false, false),
                (63, 'l', false, false),
                (64, 'f', false, false),
                (65, '/', true, false),
                (66, '-', false, false),
                (67, '=', false, false),
                (68, '`', false, false),
            ],
            vec![],
        );
        let plan = HotkeyPlan::from_layout(&[], &Shortcuts::default(), &layout).unwrap();
        let toggle_layout = plan
            .registrations
            .iter()
            .find(|registration| worker(&registration.action) == Some(&WorkerAction::ToggleLayout))
            .unwrap();
        assert_eq!(toggle_layout.modifiers, OPTION_KEY | SHIFT_KEY);
    }

    #[test]
    fn duplicate_chords_skip_only_the_conflicting_shortcut() {
        let layout = LayoutSnapshot::for_test(
            vec![
                (60, 'h', false, false),
                (60, 'j', false, false),
                (62, 'k', false, false),
                (63, 'l', false, false),
                (64, 'f', false, false),
                (65, '/', false, false),
                (66, '-', false, false),
                (67, '=', false, false),
                (68, '`', false, false),
            ],
            vec![],
        );
        let plan = HotkeyPlan::from_layout(&[], &Shortcuts::default(), &layout).unwrap();
        assert_eq!(
            action(&plan, "focus left"),
            Some(&WorkerAction::Focus(Direction::Left))
        );
        assert_eq!(action(&plan, "focus down"), None);
        assert_eq!(
            action(&plan, "toggle layout"),
            Some(&WorkerAction::ToggleLayout)
        );
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("skipped focus down")),
            "{:?}",
            plan.warnings
        );
    }

    #[test]
    fn italian_pro_without_a_grave_keeps_tiling_and_remaps_shifted_punctuation() {
        // Italian – Pro: no key types a plain grave, `/` is Shift+7 (virtual key 0x1a, the
        // physical 7 key), and `=` is Shift+0 (0x1d, the physical 0 key).
        let italian = LayoutSnapshot::for_test(
            vec![
                (4, 'h', false, false),
                (38, 'j', false, false),
                (40, 'k', false, false),
                (37, 'l', false, false),
                (3, 'f', false, false),
                (0x1a, '/', true, false),
                (0x1b, '-', false, false),
                (0x1d, '=', true, false),
            ],
            vec![],
        );
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &italian).unwrap();
        let registration = |description: &str| {
            plan.registrations
                .iter()
                .find(|registration| registration.description == description)
                .unwrap_or_else(|| panic!("missing {description}: {:?}", plan.warnings))
        };

        // The semantic number row still owns Option+Shift+7 and Option+Shift+0.
        assert_eq!(registration("move window to workspace 7").key_code, 0x1a);
        assert_eq!(registration("move window to workspace 10").key_code, 0x1d);

        // Each shifted punctuation shortcut moves to its plain ANSI physical key instead of
        // colliding with a workspace chord or disappearing.
        for (description, key_code, modifiers) in [
            ("toggle layout", 0x2c, OPTION_KEY),
            ("grow layout", 0x18, OPTION_KEY),
            ("shrink layout", 0x1b, OPTION_KEY),
            // The missing grave falls back to the key above Tab.
            ("cycle workspace windows", 0x32, OPTION_KEY),
        ] {
            let registration = registration(description);
            assert_eq!(registration.key_code, key_code, "{description}");
            assert_eq!(registration.modifiers, modifiers, "{description}");
        }
        let focus_left = registration("focus left");
        assert_eq!(focus_left.key_code, 4);
        assert_eq!(focus_left.modifiers, OPTION_KEY);
        assert_eq!(
            focus_left.action,
            HotkeyAction::Worker(WorkerAction::Focus(Direction::Left))
        );
        assert_eq!(
            registration("switch workspace 1").key_code,
            0x12,
            "the semantic number row keeps tiling reachable"
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn german_dead_grave_key_still_plans_the_cycle_shortcut() {
        // German QWERTZ exposes no live grave; the only one is a dead key on 0x0a.
        let german = LayoutSnapshot::for_test(
            vec![
                (4, 'h', false, false),
                (38, 'j', false, false),
                (40, 'k', false, false),
                (37, 'l', false, false),
                (3, 'f', false, false),
                (0x2c, '/', true, false),
                (0x1b, '-', false, false),
                (0x18, '=', false, false),
                (0x0a, '`', false, true),
            ],
            vec![],
        );
        let plan = HotkeyPlan::from_layout(&[], &Shortcuts::default(), &german).unwrap();
        let cycle = plan
            .registrations
            .iter()
            .find(|registration| worker(&registration.action) == Some(&WorkerAction::CycleFocus))
            .expect("cycle shortcut is planned from the dead key");
        assert_eq!(cycle.key_code, 0x0a);
        assert_eq!(cycle.modifiers, OPTION_KEY);
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn layout_without_letters_keeps_semantic_and_punctuation_shortcuts() {
        // Cyrillic without an ASCII-capable fallback cannot type h, j, k or l at all.
        let non_latin_without_ascii_fallback = LayoutSnapshot::for_test(
            vec![
                (60, 'ж', false, false),
                (61, 'д', false, false),
                (62, 'л', false, false),
                (63, 'о', false, false),
                (65, '/', false, false),
                (66, '-', false, false),
                (67, '=', false, false),
            ],
            vec![],
        );

        let plan = HotkeyPlan::from_layout(
            &[],
            &Shortcuts::default(),
            &non_latin_without_ascii_fallback,
        )
        .unwrap();
        assert_eq!(action(&plan, "focus left"), None);
        assert_eq!(
            action(&plan, "toggle layout"),
            Some(&WorkerAction::ToggleLayout)
        );
        assert_eq!(
            action(&plan, "workspace back-and-forth"),
            Some(&WorkerAction::WorkspaceBackAndForth)
        );
        assert_eq!(
            action(&plan, "cycle workspace windows"),
            Some(&WorkerAction::CycleFocus)
        );
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("skipped focus left")
                    && warning.contains("does not produce 'h'")),
            "{:?}",
            plan.warnings
        );
    }

    fn shortcuts(defaults: bool, bindings: &str) -> Shortcuts {
        crate::config::Config::parse(&format!(
            "version = 1\n[shortcuts]\ndefaults = {defaults}\n[shortcuts.bindings]\n{bindings}"
        ))
        .unwrap()
        .shortcuts()
        .clone()
    }

    fn registration<'a>(plan: &'a HotkeyPlan, action: &WorkerAction) -> Vec<&'a Registration> {
        plan.registrations
            .iter()
            .filter(|registration| worker(&registration.action) == Some(action))
            .collect()
    }

    #[test]
    fn workspace_step_bindings_register_by_default() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let next = WorkerAction::StepWorkspace(crate::WorkspaceStep::Next);
        let bindings = shortcuts(true, r#""ctrl+alt+h" = "switch next""#);
        let plan = HotkeyPlan::from_layout(&enabled, &bindings, &layout()).unwrap();
        assert_eq!(registration(&plan, &next).len(), 1);
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn configured_binding_replaces_the_built_in_shortcut_on_its_chord() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let shortcuts = shortcuts(true, r#""alt+j" = "layout""#);
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &layout()).unwrap();
        // Option+J now flips the split instead of focusing down, with no collision warning.
        let toggles = registration(&plan, &WorkerAction::ToggleLayout);
        assert!(toggles.iter().any(
            |registration| registration.key_code == 61 && registration.modifiers == OPTION_KEY
        ));
        assert_eq!(action(&plan, "focus down"), None);
        // The built-in Option+/ stays, and so does Option+Shift+J.
        assert!(
            toggles
                .iter()
                .any(|registration| registration.key_code == 65)
        );
        assert_eq!(
            action(&plan, "move window down"),
            Some(&WorkerAction::Reorder(Direction::Down))
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn arrow_keys_and_extra_modifiers_register_their_virtual_key_codes() {
        let shortcuts = shortcuts(
            true,
            r#"
            "alt+left" = "move-direction left"
            "alt+shift+ctrl+right" = "focus right"
            "alt+shift+b" = "balance"
            "ctrl+alt+w" = "resize width 1200"
            "#,
        );
        let layout_with_b = LayoutSnapshot::for_test(
            vec![(11, 'b', false, false), (13, 'w', false, false)],
            vec![],
        );
        let plan = HotkeyPlan::from_layout(&[], &shortcuts, &layout_with_b).unwrap();
        let reorder = registration(&plan, &WorkerAction::Reorder(Direction::Left));
        assert!(
            reorder
                .iter()
                .any(|registration| registration.key_code == 0x7b
                    && registration.modifiers == OPTION_KEY)
        );
        let focus = registration(&plan, &WorkerAction::Focus(Direction::Right));
        assert!(
            focus
                .iter()
                .any(|registration| registration.key_code == 0x7c
                    && registration.modifiers == OPTION_KEY | SHIFT_KEY | CONTROL_KEY)
        );
        assert_eq!(registration(&plan, &WorkerAction::Balance).len(), 1);
        let resize = registration(
            &plan,
            &WorkerAction::ResizeTo(crate::Axis::Horizontal, 1200),
        );
        assert!(resize.iter().any(|registration| registration.key_code == 13
            && registration.modifiers == OPTION_KEY | CONTROL_KEY));
    }

    #[test]
    fn move_tab_bindings_queue_move_tab_with_and_without_follow() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let shortcuts = shortcuts(
            true,
            r#"
            "ctrl+alt+shift+2" = "move-tab 2"
            "ctrl+alt+shift+3" = "move-tab 3 --follow"
            "#,
        );
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &layout()).unwrap();
        let send = registration(
            &plan,
            &WorkerAction::MoveTab {
                target: WorkspaceId::TWO,
                follow: false,
            },
        );
        assert_eq!(send.len(), 1);
        assert_eq!(send[0].modifiers, OPTION_KEY | SHIFT_KEY | CONTROL_KEY);
        assert_eq!(send[0].description, "move tab to workspace 2");
        let follow = registration(
            &plan,
            &WorkerAction::MoveTab {
                target: WorkspaceId::THREE,
                follow: true,
            },
        );
        assert_eq!(follow.len(), 1);
        // The built-in Move shortcut on Option+Shift+2 is untouched.
        assert_eq!(
            action(&plan, "move window to workspace 2"),
            Some(&WorkerAction::MoveFocused(WorkspaceId::TWO))
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn none_unbinds_a_built_in_shortcut_without_registering_anything() {
        let shortcuts = shortcuts(true, r#""alt+h" = "none""#);
        let plan = HotkeyPlan::from_layout(&[], &shortcuts, &layout()).unwrap();
        assert_eq!(action(&plan, "focus left"), None);
        assert!(!plan.registrations.iter().any(
            |registration| registration.key_code == 60 && registration.modifiers == OPTION_KEY
        ));
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn unbinding_a_shifted_punctuation_shortcut_keeps_the_workspace_move_on_its_key() {
        // German and Nordic type `/` with Shift+7 and `=` with Shift+0, so `ctrl+alt+/` and
        // `ctrl+alt+=` press the same keys as Move to workspace 7 and 10 (#974).
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let shortcuts = crate::config::Config::parse(
            r#"version = 1
[shortcuts]
modifier = "ctrl+alt"
[shortcuts.bindings]
"ctrl+alt+/" = "none"
"ctrl+alt+=" = "none"
"#,
        )
        .unwrap()
        .shortcuts()
        .clone();
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &german()).unwrap();
        let moved = CONTROL_KEY | OPTION_KEY | SHIFT_KEY;
        assert_eq!(chords(&plan, "move window to workspace 7"), [(26, moved)]);
        assert_eq!(chords(&plan, "move window to workspace 10"), [(29, moved)]);
        assert!(chords(&plan, "toggle layout").is_empty());
        assert!(chords(&plan, "grow layout").is_empty());
    }

    #[test]
    fn none_still_unbinds_the_tab_and_space_built_ins() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let shortcuts = shortcuts(
            true,
            r#"
            "alt+tab" = "none"
            "alt+shift+tab" = "none"
            "alt+shift+space" = "none"
            "#,
        );
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &layout()).unwrap();
        for description in [
            "workspace back-and-forth",
            "move workspace to next display",
            "toggle floating window",
        ] {
            assert!(chords(&plan, description).is_empty(), "{description}");
        }
        for chord in [
            (0x30, OPTION_KEY),
            (0x30, OPTION_KEY | SHIFT_KEY),
            (0x31, OPTION_KEY | SHIFT_KEY),
        ] {
            assert!(
                !plan
                    .registrations
                    .iter()
                    .any(|registration| (registration.key_code, registration.modifiers) == chord),
                "{chord:?}"
            );
        }
    }

    #[test]
    fn none_on_a_built_in_letter_chord_still_removes_the_built_in() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let shortcuts = shortcuts(true, r#""alt+shift+h" = "none""#);
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &layout()).unwrap();
        assert!(chords(&plan, "move window left").is_empty());
        assert!(!chords(&plan, "focus left").is_empty());
    }

    #[test]
    fn defaults_false_registers_only_the_configured_bindings() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let shortcuts = shortcuts(
            false,
            r#"
            "alt+1" = "switch 1"
            "alt+shift+1" = "move 1"
            "alt+v" = "float"
            "#,
        );
        let with_v = LayoutSnapshot::for_test(vec![(69, 'v', false, false)], vec![]);
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &with_v).unwrap();
        assert_eq!(plan.registrations.len(), 3);
        assert_eq!(
            action(&plan, "switch workspace 1"),
            Some(&WorkerAction::SwitchWorkspace(WorkspaceId::new(1).unwrap()))
        );
        assert_eq!(
            registration(&plan, &WorkerAction::ToggleFloat)[0].key_code,
            69
        );
    }

    #[test]
    fn binding_a_workspace_that_is_not_enabled_is_skipped_with_a_warning() {
        let shortcuts = shortcuts(true, r#""alt+s" = "switch S""#);
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let layout = LayoutSnapshot::for_test(vec![(1, 's', false, false)], vec![]);
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &layout).unwrap();
        assert_eq!(action(&plan, "switch workspace S"), None);
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("alt+s") && warning.contains("workspace S")),
            "{:?}",
            plan.warnings
        );
    }

    #[test]
    fn modifier_moves_every_built_in_shortcut_and_keeps_shift_for_move() {
        let shortcuts = crate::config::Config::parse(
            "version = 1\n[shortcuts]\nmodifier = \"ctrl+alt\"\n[shortcuts.bindings]\n\"alt+h\" = \"layout\"",
        )
        .unwrap()
        .shortcuts()
        .clone();
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &layout()).unwrap();
        let base = CONTROL_KEY | OPTION_KEY;
        for (description, modifiers) in [
            ("focus left", base),
            ("move window left", base | SHIFT_KEY),
            ("switch workspace 3", base),
            ("move window to workspace 3", base | SHIFT_KEY),
            ("toggle floating window", base | SHIFT_KEY),
            ("cycle workspace windows", base),
        ] {
            let found = plan
                .registrations
                .iter()
                .find(|registration| registration.description == description)
                .unwrap_or_else(|| panic!("missing {description}"));
            assert_eq!(found.modifiers, modifiers, "{description}");
        }
        // A binding is an exact chord: plain Option+H flips the split beside Ctrl+Option+H.
        assert!(
            registration(&plan, &WorkerAction::ToggleLayout)
                .iter()
                .any(|registration| registration.key_code == 60
                    && registration.modifiers == OPTION_KEY)
        );
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn keeping_fixed_scratchpad_unbind_under_new_base_modifier_keeps_toggle_disabled() {
        let layout = LayoutSnapshot::for_test(vec![(42, '\\', false, false)], vec![]);
        let config = crate::config::Config::parse(
            "version = 1\n[labs]\nscratchpad = true\n[shortcuts]\nmodifier = 'ctrl+alt'\n[shortcuts.bindings]\n'alt+\\' = 'none'\n",
        )
        .unwrap();
        let enabled = [WorkspaceId::new(1).unwrap()];
        let plan = HotkeyPlan::from_layout(&enabled, config.shortcuts(), &layout).unwrap();
        assert_eq!(action(&plan, "show or hide the scratchpad"), None);
        assert_eq!(
            action(&plan, "move window to or from the scratchpad"),
            Some(&WorkerAction::Scratchpad(ScratchpadCommand::Mark))
        );
        let switch_1 = plan
            .registrations
            .iter()
            .find(|registration| registration.description == "switch workspace 1")
            .unwrap();
        assert_eq!(switch_1.modifiers, CONTROL_KEY | OPTION_KEY);
    }

    /// German QWERTZ as `UCKeyTranslate` reports it: the default shortcuts' keys, and what
    /// Option and Option+Shift type on them. `@` and `[ ] | { } \` come only from Option.
    fn german() -> LayoutSnapshot {
        LayoutSnapshot::for_test(
            vec![
                (4, 'h', false, false),
                (38, 'j', false, false),
                (40, 'k', false, false),
                (37, 'l', false, false),
                (3, 'f', false, false),
                (26, '7', false, false),
                (26, '/', true, false),
                (44, '-', false, false),
                (29, '=', true, false),
                (24, '`', true, true),
                (42, '\'', true, false),
            ],
            vec![],
        )
        .with_option_layer(vec![
            (4, 'ª', false, false),
            (38, 'º', false, false),
            (40, '∆', false, false),
            (37, '@', false, false),
            (37, 'ﬂ', true, false),
            (3, 'ƒ', false, false),
            (18, '¡', false, false),
            (23, '[', false, false),
            (22, ']', false, false),
            (26, '|', false, false),
            (26, '\\', true, false),
            (28, '{', false, false),
            (25, '}', false, false),
            (22, '^', true, true),
            (44, '–', false, false),
        ])
    }

    fn chords(plan: &HotkeyPlan, description: &str) -> Vec<(u32, u32)> {
        plan.registrations
            .iter()
            .filter(|registration| registration.description == description)
            .map(|registration| (registration.key_code, registration.modifiers))
            .collect()
    }

    #[test]
    fn german_option_l_is_left_for_typing_at_signs() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &german()).unwrap();
        assert!(chords(&plan, "focus right").is_empty(), "Option+L types @");
        assert!(
            !plan.registrations.iter().any(|registration| (
                registration.key_code,
                registration.modifiers
            ) == (37, OPTION_KEY)),
            "nothing takes Option+L"
        );
        let warning = plan
            .warnings
            .iter()
            .find(|warning| warning.contains("skipped focus right"))
            .unwrap_or_else(|| panic!("{:?}", plan.warnings));
        assert!(warning.contains("Option+L"), "{warning}");
        assert!(warning.contains("'@'"), "{warning}");
        assert!(warning.contains("[shortcuts.bindings]"), "{warning}");
        assert!(warning.contains(r#"modifier = "ctrl+alt""#), "{warning}");
        // Option+Shift+L types a ligature, not punctuation: the move stays.
        assert_eq!(
            chords(&plan, "move window right"),
            vec![(37, OPTION_KEY | SHIFT_KEY)]
        );
        assert_eq!(chords(&plan, "focus left"), vec![(4, OPTION_KEY)]);
    }

    #[test]
    fn german_number_row_brackets_and_braces_stay_typeable() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &german()).unwrap();
        for number in 5..=9 {
            assert!(
                chords(&plan, &format!("switch workspace {number}")).is_empty(),
                "Option+{number} types punctuation"
            );
        }
        for number in [1, 2, 3, 4, 10] {
            assert_eq!(
                chords(&plan, &format!("switch workspace {number}")).len(),
                1
            );
        }
        // Option+Shift+7 is German's backslash; Option+Shift+6 is a dead circumflex, which
        // the ^ key types too.
        assert!(chords(&plan, "move window to workspace 7").is_empty());
        assert_eq!(
            chords(&plan, "move window to workspace 6"),
            vec![(22, OPTION_KEY | SHIFT_KEY)]
        );
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("move window to workspace 7")
                    && warning.contains("Option+Shift+7")
                    && warning.contains("'\\\\'")),
            "{:?}",
            plan.warnings
        );
        // Toggle layout's `/` is Shift+7 there; Option+Shift+7 being the backslash, it falls
        // back to the ANSI slash position, which types an en dash with Option.
        assert_eq!(chords(&plan, "toggle layout"), vec![(0x2c, OPTION_KEY)]);
        assert_eq!(plan.warnings.len(), 7, "{:?}", plan.warnings);
    }

    #[test]
    fn a_binding_on_an_option_layer_chord_is_honored() {
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let shortcuts = shortcuts(
            true,
            r#"
            "alt+l" = "focus right"
            "alt+5" = "switch 5"
            "#,
        );
        let plan = HotkeyPlan::from_layout(&enabled, &shortcuts, &german()).unwrap();
        assert_eq!(chords(&plan, "focus right"), vec![(37, OPTION_KEY)]);
        assert_eq!(chords(&plan, "switch workspace 5"), vec![(23, OPTION_KEY)]);
        assert!(
            !plan
                .warnings
                .iter()
                .any(|warning| warning.contains("focus right")
                    || warning.contains("switch workspace 5")),
            "{:?}",
            plan.warnings
        );
    }

    #[test]
    fn a_modifier_with_control_keeps_every_built_in_shortcut_on_german() {
        let config =
            crate::config::Config::parse("version = 1\n[shortcuts]\nmodifier = \"ctrl+alt\"\n")
                .unwrap();
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, config.shortcuts(), &german()).unwrap();
        assert_eq!(
            chords(&plan, "focus right"),
            vec![(37, CONTROL_KEY | OPTION_KEY)]
        );
        assert_eq!(chords(&plan, "switch workspace 7").len(), 1);
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn us_option_layer_takes_nothing_from_the_built_in_shortcuts() {
        // US: Option types symbols (¬ on L, ∞ on 5), none of them ASCII punctuation.
        let us = layout().with_option_layer(vec![
            (60, '˙', false, false),
            (63, '¬', false, false),
            (63, 'Ò', true, false),
            (23, '∞', false, false),
            (68, '`', false, true),
            (68, '`', true, false),
        ]);
        let enabled = WorkspaceId::numbered().collect::<Vec<_>>();
        let plan = HotkeyPlan::from_layout(&enabled, &Shortcuts::default(), &us).unwrap();
        assert_eq!(chords(&plan, "focus right"), vec![(63, OPTION_KEY)]);
        assert_eq!(plan.registrations.len(), 37);
        assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
    }

    #[test]
    fn french_option_shift_l_is_left_for_typing_pipes() {
        // French AZERTY types | only with Option+Shift+L, and @ on its own key.
        let french = LayoutSnapshot::for_test(
            vec![
                (4, 'h', false, false),
                (38, 'j', false, false),
                (40, 'k', false, false),
                (37, 'l', false, false),
                (10, '@', false, false),
            ],
            vec![],
        )
        .with_option_layer(vec![
            (37, '¬', false, false),
            (37, '|', true, false),
            (42, '@', false, false),
        ]);
        let plan = HotkeyPlan::from_layout(&[], &Shortcuts::default(), &french).unwrap();
        assert_eq!(chords(&plan, "focus right"), vec![(37, OPTION_KEY)]);
        assert!(chords(&plan, "move window right").is_empty());
        assert!(
            plan.warnings
                .iter()
                .any(|warning| warning.contains("move window right") && warning.contains("'|'")),
            "{:?}",
            plan.warnings
        );
        // Option+` lands on 0x2a there, whose @ the @ key also types: it stays.
        assert!(french.option_only_character(42, false).is_none());
    }

    #[test]
    fn handler_dispatch_queues_hotkey_and_signals_wake_immediately() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (sender, receiver) = std::sync::mpsc::channel();
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_clone = Arc::clone(&wakes);
        let context = HandlerContext {
            sender,
            wake: Arc::new(move || {
                wakes_clone.fetch_add(1, Ordering::SeqCst);
            }),
        };

        context.dispatch(7);
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(matches!(receiver.try_recv(), Ok(Action::Hotkey(7))));

        drop(receiver);
        context.dispatch(8);
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            1,
            "disconnected channel does not spuriously wake the run loop"
        );
    }
}
