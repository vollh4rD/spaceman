//! What a registration holds, by Carbon hotkey ID: the shortcut Carbon delivers is looked up here,
//! and so is the one the keyboard tap saw pressed.

#[cfg(test)]
use super::HotkeyPlan;
use super::{HotkeyAction, Registration, pauses_under_secure_input};
use crate::keyboard_layout::LayoutFingerprint;

#[derive(Debug)]
pub(crate) struct HotkeyTable {
    layout_fingerprint: LayoutFingerprint,
    /// A hotkey's ID is its index here.
    bindings: Vec<Registration>,
    /// Shortcuts the plan or Carbon skipped while the rest registered, for the log.
    skipped: Vec<String>,
}

impl HotkeyTable {
    pub(super) const fn new(layout_fingerprint: LayoutFingerprint) -> Self {
        Self {
            layout_fingerprint,
            bindings: Vec::new(),
            skipped: Vec::new(),
        }
    }

    /// Every shortcut `plan` holds, as if Carbon registered them all.
    #[cfg(test)]
    pub(crate) fn registered(plan: HotkeyPlan) -> Self {
        let HotkeyPlan {
            registrations,
            layout_fingerprint,
            warnings,
        } = plan;
        Self {
            layout_fingerprint,
            bindings: registrations,
            skipped: warnings,
        }
    }

    pub(super) fn push(&mut self, registration: Registration) {
        self.bindings.push(registration);
    }

    pub(super) fn set_skipped(&mut self, skipped: Vec<String>) {
        self.skipped = skipped;
    }

    pub(crate) fn len(&self) -> usize {
        self.bindings.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// Why each skipped shortcut was skipped, such as a `[shortcuts]` binding this keyboard
    /// layout cannot type or a chord another app already owns.
    pub(crate) fn skipped(&self) -> &[String] {
        &self.skipped
    }

    /// The keyboard layout these shortcuts were planned for.
    pub(crate) const fn fingerprint(&self) -> &LayoutFingerprint {
        &self.layout_fingerprint
    }

    /// The action and description of the hotkey Carbon delivered as `id`.
    pub(crate) fn binding(&self, id: u32) -> Option<(&HotkeyAction, &str)> {
        let registration = self.bindings.get(usize::try_from(id).ok()?)?;
        Some((&registration.action, &registration.description))
    }

    /// The hotkey registered for this key and these Carbon modifiers.
    pub(crate) fn id_for(&self, key_code: u32, modifiers: u32) -> Option<u32> {
        let index = self.bindings.iter().position(|registration| {
            registration.key_code == key_code && registration.modifiers == modifiers
        })?;
        u32::try_from(index).ok()
    }

    /// Whether any registered shortcut stops working while Secure Event Input is held.
    pub(crate) fn pause_under_secure_input(&self) -> bool {
        self.bindings
            .iter()
            .any(|registration| pauses_under_secure_input(registration.modifiers))
    }
}

#[cfg(test)]
impl AsRef<Self> for HotkeyTable {
    fn as_ref(&self) -> &Self {
        self
    }
}
