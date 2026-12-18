use std::time::SystemTime;

use super::*;

mod actions;
mod automatic;
mod builtin_display;
mod command_tab;
mod controls;
mod dispatch;
mod exit;
mod hover;
mod input;
mod live_shortcuts;
mod probe;
mod publish;
mod restart;
mod scrub;
pub(in crate::app) mod setup;
mod status_text;
mod swipes;
mod window_overlay;

#[cfg(test)]
pub(super) use dispatch::{AfterCommand, WorkerLifecycle};
pub(super) use dispatch::{RestoreKind, WorkerDispatch};
pub(in crate::app) use probe::RuntimeSettingsSnapshot;
pub(super) use setup::{TilingStart, TilingStartup};
use status_text::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TickOutcome {
    Continue,
    /// Clean quit or restart after parked windows restored: exit the Rune event loop.
    Quit,
    /// AppKit termination (`applicationShouldTerminate:`) finished restoring; reply `true`.
    TerminateAppKit,
}

pub(super) struct AppLoopInit {
    pub(super) actions: Receiver<Action>,
    pub(super) actions_sender: Sender<Action>,
    pub(super) hotkey_wake: HotkeyWake,
    pub(super) commands: Sender<WorkerCommand>,
    pub(super) results: Receiver<WorkerResult>,
    pub(super) cancelled: Arc<AtomicBool>,
    pub(super) scope: ManagementScope,
    pub(super) events: macos::WindowEventMonitor,
    pub(super) hotkey_workspaces: Vec<WorkspaceId>,
    /// Settings loaded from `config.toml` at startup; the config probe keeps them current.
    pub(super) settings: RuntimeSettingsSnapshot,
    pub(super) trusted: bool,
    /// A first-run setup tour is open and holds automatic tiling until it ends.
    pub(super) setup_tour_open: bool,
    /// The user skipped or dismissed setup before arranging, keeping launches paused.
    pub(super) paused_after_skip: bool,
    pub(super) controls: Receiver<ControlRequest>,
    pub(super) control_server: control::Server,
    pub(super) bridge: UiBridge,
    pub(super) callbacks: HostCallbacks,
}

pub struct MainThreadAgent {
    actions: Receiver<Action>,
    actions_sender: Sender<Action>,
    hotkey_wake: HotkeyWake,
    worker: WorkerDispatch,
    results: Receiver<WorkerResult>,
    cancelled: Arc<AtomicBool>,
    scope: ManagementScope,
    events: macos::WindowEventMonitor,
    controls: Receiver<ControlRequest>,
    _control_server: Option<control::Server>,
    bridge: UiBridge,
    callbacks: HostCallbacks,
    /// The hotkeys and their table, the key tap, Secure Input, the holds on them, and the
    /// Window overlay's chord.
    input: input::Input,
    accessibility: bool,
    automatic: bool,
    hud: bool,
    /// Whether workspace swipes are enabled (`Config::trackpad_swipe`).
    trackpad_swipe: bool,
    /// The only finger count whose swipes are queued for the worker.
    swipe_fingers: Fingers,
    /// Horizontal travel threshold applied to `swipes` live on config reload.
    swipe_threshold: SwipeThreshold,
    /// Whether active workspace swipes suppress application `ScrollWheel` events.
    trackpad_swipe_suppress_scroll: bool,
    /// The Focus follows mouse Lab: hover focuses tiles, timed by `hover`.
    focus_follows_mouse: bool,
    hover: hover::HoverTracker,
    /// What the worker read for the Window overlay Lab.
    window_overlay: window_overlay::WindowOverlay,
    last_drag_outline: Option<UiDragOutline>,
    latest_ghost_displays: Vec<UiGhostDisplay>,
    last_ghost_displays: Vec<UiGhostDisplay>,
    focus_border: bool,
    dim_inactive_displays: bool,
    latest_focus_cues: UiFocusCues,
    published_focus_cues: UiFocusCues,
    worker_gesture_in_flight: bool,
    /// The workspace a queued switch in flight goes to, so a failed switch
    /// drops the presses queued behind it for the same workspace (#899).
    switch_in_flight: Option<WorkspaceId>,
    command_tab: command_tab::CommandTab,
    swipe_scrub: bool,
    active_scrub: Option<scrub::ActiveScrub>,
    last_scrub_commit: Option<(String, WorkspaceId)>,
    pause_on_builtin_display: bool,
    builtin_display: builtin_display::BuiltinDisplayPolicy,
    last_display_topology_check: Instant,
    display_topology_dirty: bool,
    awaiting_accessibility: bool,
    startup_tiling: TilingStartup,
    accessibility_requested: bool,
    last_accessibility_poll: Instant,
    return_from_settings: permission_guide::ReturnFromSettings,
    exit_intent: Option<ExitIntent>,
    pending_restart: Option<restart::PendingRestart>,
    pending_quit: Option<exit::PendingQuit>,
    next_restore_retry: Option<Instant>,
    active_workspaces: Vec<WorkspaceId>,
    last_error: Option<String>,
    debug_requests: controls::DebugRequests,
    last_mc_probe: Option<Instant>,
    last_expose_active: bool,
    pending_inputs: InputQueue,
    /// A command waited out a Space slide's layout hold; retile before it runs (#770).
    retile_before_input: bool,
    space_hold_until: Option<Instant>,
    gesture_tracker: GestureTracker,
    last_refresh: Instant,
    observation_recheck: Option<Instant>,
    opening_until: Option<Instant>,
    /// Retile every `WINDOW_OPENING_RECHECK` until then after a cancelled cycle.
    cancelled_retry_until: Option<Instant>,
    /// Last input, activation, or window event; idle loops retile less often.
    last_activity: Instant,
    last_frontmost_check: Instant,
    last_ui_refresh: Instant,
    config_stamp: Option<SystemTime>,
    launch_at_login: UiLaunchAtLogin,
    /// Login-item and config state, read off the main thread.
    probe: probe::Prober,
    ui_dirty: bool,
    mouse_was_down: bool,
    frontmost_application: Option<AppInstanceId>,
    activation_refresh_at: Option<Instant>,
    /// Active only while automatic tiling runs; dropped whenever paused or exiting.
    swipes: Option<macos::SwipeMonitor>,
    /// Active event tap keeping the current app visible on cross-app Option-clicks.
    option_click_guard: Option<macos::OptionClickGuard>,
    updater: crate::updater::Updater,
    /// The updater revision last shown.
    update_revision: u64,
    /// Tiling was on when Install & restart began, so a failed install resumes it.
    resume_after_update: bool,
    /// An internal start is pending (e.g. failed-update recovery) and runs as non-manual.
    pending_automatic_start: bool,
    setup: setup::SetupRequests,
}

impl MainThreadAgent {
    pub(super) fn new(
        init: AppLoopInit,
        launch_status: Result<login_item::Status, String>,
    ) -> Self {
        let trusted = init.trusted;
        let mut builtin_display = builtin_display::BuiltinDisplayPolicy::default();
        let settings = init.settings;
        let initial_topology = settings
            .pause_on_builtin_display
            .then(macos::display_topology)
            .flatten();
        let startup_tiling = TilingStartup::new(init.setup_tour_open, init.paused_after_skip);
        let start_auto_paused = trusted
            && !startup_tiling.prevents_startup()
            && builtin_display
                .should_start_auto_paused(settings.pause_on_builtin_display, initial_topology);
        let port = input::CarbonPort::new(
            init.actions_sender.clone(),
            Arc::clone(&init.hotkey_wake),
            init.bridge.clone(),
        );
        let mut input = input::Input::new(
            port,
            init.hotkey_workspaces,
            settings.shortcuts,
            settings.labs.window_overlay,
        );
        let hotkey_error = if !trusted {
            Some(permission_guide::required_error())
        } else if start_auto_paused || (init.paused_after_skip && !init.setup_tour_open) {
            None
        } else {
            input.start().err()
        };
        let automatic =
            input.has_shortcuts() && !startup_tiling.prevents_startup() && !start_auto_paused;
        if trusted && !input.has_shortcuts() {
            // Paused at launch: a `toggle-pause` chord can still resume tiling.
            input.stand_by();
        }
        let mut worker = WorkerDispatch::new(init.commands);

        status_item::set_automatic(automatic);
        if automatic {
            status_item::set_status("Automatic tiling enabled");
            worker
                .send_with_outputs(|outputs| WorkerCommand::Action(WorkerAction::Retile, outputs));
        } else {
            status_item::set_status(match hotkey_error.as_deref() {
                Some(error) => error,
                None if init.setup_tour_open => "Setup in progress · tiling starts when you finish",
                None if start_auto_paused => builtin_display::PAUSED_STATUS,
                None => "Paused",
            });
            worker.send_restore();
        }

        let initial_refresh = Instant::now() - FALLBACK_REFRESH_INTERVAL;
        let mut agent = Self {
            actions: init.actions,
            actions_sender: init.actions_sender,
            hotkey_wake: init.hotkey_wake,
            worker,
            results: init.results,
            cancelled: init.cancelled,
            scope: init.scope,
            events: init.events,
            controls: init.controls,
            _control_server: Some(init.control_server),
            bridge: init.bridge,
            callbacks: init.callbacks,
            input,
            accessibility: trusted,
            automatic,
            hud: settings.hud,
            trackpad_swipe: settings.trackpad_swipe,
            swipe_fingers: settings.swipe_fingers,
            swipe_threshold: settings.swipe_threshold,
            trackpad_swipe_suppress_scroll: settings.trackpad_swipe_suppress_scroll,
            focus_follows_mouse: settings.labs.focus_follows_mouse,
            hover: hover::HoverTracker::default(),
            window_overlay: window_overlay::WindowOverlay::default(),
            last_drag_outline: None,
            latest_ghost_displays: Vec::new(),
            last_ghost_displays: Vec::new(),
            focus_border: settings.labs.focus_border,
            dim_inactive_displays: settings.labs.dim_inactive_displays,
            latest_focus_cues: UiFocusCues::default(),
            published_focus_cues: UiFocusCues::default(),
            worker_gesture_in_flight: false,
            switch_in_flight: None,
            command_tab: command_tab::CommandTab::new(settings.labs.command_tab),
            swipe_scrub: settings.labs.swipe_scrub,
            active_scrub: None,
            last_scrub_commit: None,
            pause_on_builtin_display: settings.pause_on_builtin_display,
            builtin_display,
            last_display_topology_check: Instant::now(),
            display_topology_dirty: false,
            awaiting_accessibility: !trusted,
            startup_tiling,
            accessibility_requested: false,
            last_accessibility_poll: initial_refresh,
            return_from_settings: permission_guide::ReturnFromSettings::default(),
            exit_intent: None,
            pending_restart: None,
            pending_quit: None,
            next_restore_retry: None,
            active_workspaces: init.scope.initial_workspaces().to_vec(),
            last_error: hotkey_error,
            debug_requests: controls::DebugRequests::default(),
            last_mc_probe: None,
            last_expose_active: false,
            pending_inputs: InputQueue::default(),
            retile_before_input: false,
            space_hold_until: None,
            gesture_tracker: GestureTracker::default(),
            last_refresh: initial_refresh,
            observation_recheck: None,
            opening_until: None,
            cancelled_retry_until: None,
            last_activity: Instant::now(),
            last_frontmost_check: Instant::now(),
            last_ui_refresh: Instant::now(),
            config_stamp: crate::config::modified(),
            launch_at_login: UiLaunchAtLogin::from_result(launch_status),
            probe: probe::spawn(APPLICATION_REFRESH_INTERVAL),
            ui_dirty: true,
            mouse_was_down: macos::mouse_down(),
            frontmost_application: macos::frontmost_application(),
            activation_refresh_at: None,
            swipes: None,
            option_click_guard: None,
            updater: crate::updater::Updater::start(),
            update_revision: 0,
            resume_after_update: false,
            pending_automatic_start: false,
            setup: setup::SetupRequests::default(),
        };
        status_item::set_update(agent.updater.status().ready_version());
        if automatic {
            agent.listen_for_input();
            agent.sync_option_click_guard();
        } else if start_auto_paused {
            log_event!("auto-paused tiling at startup: built-in display only");
            agent
                .bridge
                .publish_toast(UiHudToast::paused(builtin_display::TOAST_PAUSED));
        }
        agent.publish_ui(false);
        agent
    }

    pub(super) fn set_callbacks(&mut self, callbacks: HostCallbacks) {
        self.callbacks = callbacks;
    }

    fn listen_for_input(&mut self) {
        self.sync_swipe_monitor();
        self.input.listen();
    }

    /// Fast path woken directly by the main run loop's `CFRunLoopSource` when a global hotkey
    /// fires: drains completed worker results (so a just-finished command frees the worker),
    /// handles queued actions, and dispatches pending input to the worker immediately instead of
    /// waiting for the 25 ms `NSTimer` tick.
    pub fn drain_fast_actions(&mut self) -> TickOutcome {
        if self.exit_intent.is_some() {
            self.drain_actions();
        }
        if let Some(outcome) = self.drain_results() {
            return outcome;
        }
        self.drain_actions();
        if self.automatic {
            self.dispatch_pending_input();
        }
        TickOutcome::Continue
    }

    fn drain_results(&mut self) -> Option<TickOutcome> {
        loop {
            let result = match self.results.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => {
                    self.release_hotkeys();
                    self.pending_inputs.clear();
                    self.gesture_tracker.clear();
                    self.worker_gesture_in_flight = false;
                    self.switch_in_flight = None;
                    self.reset_window_overlay();
                    self.set_drag_outline(None);
                    self.clear_ghost_displays();
                    self.clear_focus_cues();
                    self.bridge.clear_switcher();
                    self.builtin_display.clear_auto_pause();
                    status_item::set_automatic(false);
                    self.automatic = false;
                    self.cancel_active_scrub();
                    self.sync_swipe_monitor();
                    self.sync_option_click_guard();
                    self.worker.reset_disconnected();
                    self.pending_restart = None;
                    self.pending_automatic_start = false;
                    self.next_restore_retry = None;
                    self.fail_pending_debug("Worker stopped unexpectedly");
                    self.ui_dirty = true;
                    if self.exit_intent.is_some() {
                        self.cancel_unavailable_exit();
                    } else {
                        status_item::set_status("Worker stopped unexpectedly");
                    }
                    return None;
                }
            };
            match result {
                WorkerResult::Status {
                    result,
                    switcher,
                    focus_cues,
                } if self.automatic => {
                    self.worker.finish_command();
                    self.worker_gesture_in_flight = false;
                    let switch = self.switch_in_flight.take();
                    self.cancelled.store(false, Ordering::Release);
                    self.latest_focus_cues = *focus_cues;
                    if self.bridge.sync_switcher_result(
                        self.command_tab_lab_enabled() || self.swipe_scrub,
                        switcher.map(|snapshot| *snapshot),
                    ) {
                        self.clear_settled_scrub_commit();
                    }
                    self.refresh_switcher();
                    // Newer input routinely cancels background work; only
                    // genuine failures are worth a log line.
                    if let Err(WorkerError::Message(error)) = &result
                        && self.last_error.as_ref() != Some(error)
                    {
                        log_event!("worker error: {error}");
                    }
                    if let (Err(WorkerError::Message(_)), Some(workspace)) = (&result, switch) {
                        let dropped = self.pending_inputs.drop_switches_to(workspace);
                        if dropped > 0 {
                            log_event!(
                                "switch to workspace {workspace} failed; dropped {dropped} queued switches to it"
                            );
                        }
                    }
                    let keep_shortcuts = self.is_shortcuts_not_applied_error();
                    let status_text = worker_status_update(
                        &mut self.last_error,
                        keep_shortcuts,
                        result.as_ref().map(|status| status.failed),
                    );
                    let now = Instant::now();
                    if matches!(&result, Err(WorkerError::Cancelled)) {
                        self.cancelled_retry_until = Some(now + CANCELLED_CYCLE_RETRY);
                    }
                    let cancelled_retry = cancelled_cycle_recheck(now, self.cancelled_retry_until);
                    if cancelled_retry.is_none() {
                        self.cancelled_retry_until = None;
                    }
                    self.observation_recheck = [self.observation_recheck, cancelled_retry]
                        .into_iter()
                        .flatten()
                        .min();
                    let live_drag = self.gesture_tracker.has_drop_preview() && macos::mouse_down();
                    if let Ok(status) = &result {
                        self.space_hold_until = status.space_hold_until;
                        let opening = opening_recheck(
                            Instant::now(),
                            self.opening_until,
                            self.frontmost_application.as_ref(),
                            status.missing_frontmost_window.as_deref(),
                        );
                        self.observation_recheck =
                            [self.observation_recheck, status.close_recheck, opening]
                                .into_iter()
                                .flatten()
                                .min();
                        self.active_workspaces.clone_from(&status.active);
                        if self.hud
                            && let Some(hud) = status.hud.clone()
                        {
                            self.bridge.publish_hud(*hud);
                        }
                        self.set_drag_outline(
                            live_drag.then(|| status.drag_outline.clone()).flatten(),
                        );
                        self.set_ghost_displays(status.ghost_displays.to_vec());
                    } else {
                        if !live_drag {
                            self.set_drag_outline(None);
                        }
                        if !matches!(&result, Err(WorkerError::Cancelled)) {
                            self.clear_ghost_displays();
                        }
                    }
                    self.window_overlay_result(
                        result
                            .as_ref()
                            .map(|status| status.window_overlay.as_deref())
                            .map_err(|_| ()),
                    );
                    self.sync_focus_cues();
                    self.ui_dirty = true;
                    show_result(result, status_text.as_deref());
                }
                WorkerResult::Status { result, .. } => {
                    self.worker.finish_command();
                    self.worker_gesture_in_flight = false;
                    self.switch_in_flight = None;
                    self.set_drag_outline(None);
                    self.clear_ghost_displays();
                    self.clear_focus_cues();
                    if let Err(error) = result
                        && record_paused_worker_error(&mut self.last_error, error)
                    {
                        self.ui_dirty = true;
                    }
                }
                WorkerResult::Debug(debug) => {
                    self.worker.finish_command();
                    self.respond_pending_debug(debug.as_deref());
                }
                WorkerResult::Restored { .. } if self.worker.is_cancelling_restore() => {
                    self.finish_cancelled_restore();
                }
                // Every parked window is back on screen: only now may the
                // bundle be swapped and Spaceman relaunch into it.
                WorkerResult::Restored { failed: 0, .. }
                    if self.exit_intent == Some(ExitIntent::Update) =>
                {
                    match self.updater.install() {
                        Ok(crate::updater::InstallOutcome::Installed(version)) => {
                            log_event!("update {version} installed; relaunching");
                            self.worker.stop();
                            termination::allow_next();
                            return Some(TickOutcome::Quit);
                        }
                        Ok(crate::updater::InstallOutcome::NeedsReopen { version, error }) => {
                            log_event!(
                                "update {version} installed; manual reopen required: {error}"
                            );
                            let message = format!(
                                "{UPDATE_REOPEN_PREFIX}Spaceman {version} is installed; quit and reopen Spaceman ({error})"
                            );
                            self.finish_update_without_exit(message, false);
                        }
                        Err(error) => self.update_failed(&error),
                    }
                }
                // Every parked window is back: a ready update may now be
                // swapped in for the next launch.
                WorkerResult::Restored { failed: 0, .. }
                    if self.exit_intent == Some(ExitIntent::Terminate) =>
                {
                    self.install_update_on_quit();
                    self.worker.stop();
                    return Some(TickOutcome::TerminateAppKit);
                }
                WorkerResult::Restored { failed: 0, .. } if self.exit_intent.is_some() => {
                    self.install_update_on_quit();
                    self.worker.stop();
                    termination::allow_next();
                    return Some(TickOutcome::Quit);
                }
                WorkerResult::Restored { failed: 0, .. } => {
                    self.worker.finish_restore();
                    status_item::set_status(self.paused_status());
                    self.ui_dirty = true;
                }
                WorkerResult::Inventory(inventory) => {
                    self.worker.finish_command();
                    self.bridge.publish_inventory(*inventory);
                }
                WorkerResult::Restored { failed, .. } => {
                    self.worker.defer_restore_retry();
                    self.next_restore_retry = Some(Instant::now() + RESTORE_RETRY_INTERVAL);
                    status_item::set_status(&format!("Restoring windows · {failed} failed"));
                }
            }
            if let Some(sent) = self.worker.start_pending_restore()
                && !sent
                && self.exit_intent.is_some()
            {
                self.cancel_unavailable_exit();
            }
        }
    }

    pub fn tick(&mut self) -> TickOutcome {
        if self.exit_intent.is_some() {
            self.drain_actions();
        }
        let now = Instant::now();
        self.check_restart_deadline(now);
        if let Some(outcome) = self.check_quit_deadline(now) {
            return outcome;
        }
        if let Some(outcome) = self.drain_results() {
            return outcome;
        }

        self.drain_controls();
        self.drain_actions();
        self.tick_input();
        self.tick_command_tab();
        self.tick_scrub();

        if self.worker.is_restoring()
            && !self.worker.is_busy()
            && self
                .next_restore_retry
                .is_some_and(|retry| Instant::now() >= retry)
        {
            self.next_restore_retry = None;
            if !self.worker.send_restore() {
                if self.exit_intent.is_some() {
                    self.cancel_unavailable_exit();
                } else {
                    status_item::set_status("Paused · worker unavailable");
                }
            }
        }

        self.send_wanted_inventory();
        self.tick_builtin_display();
        if self.automatic {
            self.tick_automatic();
        }
        self.dispatch_pending_debug();

        let revision = self.updater.revision();
        if revision != self.update_revision {
            self.update_revision = revision;
            let update_status = self.updater.status();
            status_item::set_update(update_status.ready_version());
            if update_status != UiUpdateStatus::Failed {
                self.clear_update_failed_error();
            }
            self.ui_dirty = true;
        }
        self.maybe_publish_ui();
        TickOutcome::Continue
    }

    /// What the menu reports while tiling has not started.
    fn paused_status(&self) -> &str {
        // A cycle's window-operation failure belongs to tiling, not to the
        // paused state (#694).
        let error = self
            .last_error
            .as_deref()
            .filter(|error| !is_window_operations_failed_error(error));
        match error {
            Some(error) => error,
            None if self.startup_tiling.held() => {
                "Setup in progress · tiling starts when you finish"
            }
            None if self.builtin_display.auto_paused_for_builtin => builtin_display::PAUSED_STATUS,
            None => "Paused",
        }
    }

    fn stop_automatic_and_restore(&mut self, kind: RestoreKind) {
        clear_window_operations_failed_error(&mut self.last_error);
        self.automatic = false;
        self.cancel_active_scrub();
        self.sync_swipe_monitor();
        self.sync_option_click_guard();
        self.pending_automatic_start = false;
        let _ = self.setup.take_pending_manual_start();
        self.builtin_display.clear_auto_pause();
        self.cancelled.store(true, Ordering::Release);
        self.release_hotkeys();
        self.sync_command_tab();
        self.pending_inputs.clear();
        self.retile_before_input = false;
        self.space_hold_until = None;
        self.gesture_tracker.clear();
        self.worker_gesture_in_flight = false;
        self.reset_window_overlay();
        self.set_drag_outline(None);
        self.clear_ghost_displays();
        self.clear_focus_cues();
        self.bridge.clear_switcher();
        if self.exit_intent.is_some() {
            self.fail_pending_debug("Spaceman agent is stopping");
        }
        self.ui_dirty = true;
        self.worker.request_restore(kind);
        status_item::set_automatic(false);
    }

    /// Leaves `ExitIntent::Update` without exiting after parked windows have
    /// restored, recording `message` and optionally resuming automatic tiling.
    pub(super) fn finish_update_without_exit(&mut self, message: String, resume: bool) {
        self.worker.finish_restore();
        self.exit_intent = None;
        self.pending_restart = None;
        let should_resume = std::mem::take(&mut self.resume_after_update) && resume;
        self.last_error = Some(message.clone());
        self.ui_dirty = true;
        status_item::set_status(&message);
        if should_resume {
            self.pending_automatic_start = true;
        }
    }

    pub(super) fn clear_update_failed_error(&mut self) {
        if is_update_failed_error(self.last_error.as_deref()) {
            self.last_error = None;
            self.ui_dirty = true;
            if self.automatic {
                status_item::clear_status();
            } else {
                status_item::set_status(self.paused_status());
            }
        }
    }

    fn queue_worker_input(&mut self, input: QueuedInput) {
        // A rejection is already in the log and the menu status.
        self.admit_worker_input(input).ok();
    }

    /// Queues `input`, or reports that the queue is full and returns that
    /// error so a `spaceman ctl` caller sees it too (#712).
    fn admit_worker_input(&mut self, mut input: QueuedInput) -> Result<(), &'static str> {
        // A mark records the screen as the user saw it, not after a busy worker settles (#715).
        if let QueuedInput::Action(WorkerAction::MarkWrong(moment @ None)) = &mut input {
            *moment = journal::WrongMoment::capture(&self.active_workspaces);
        }
        if let QueuedInput::Action(action) = &input {
            self.hover.note_action(action);
            if scrub::changes_workspace(action) {
                self.cancel_active_scrub();
            }
        }
        self.last_activity = Instant::now();
        self.ui_dirty = true;
        let queued_before = !self.pending_inputs.is_empty();
        let admitted = self.pending_inputs.push(input);
        match admitted {
            Ok(()) => self
                .worker
                .preempt_for_input(queued_before, &self.cancelled),
            Err(error) => {
                log_event!("{error}");
                self.last_error = Some(error.into());
                status_item::set_status(error);
            }
        }
        admitted
    }
}

fn show_result(result: Result<CycleStatus, WorkerError>, status_text: Option<&str>) {
    if let Ok(status) = result {
        status_item::set_workspace_layouts(&status.layouts);
        status_item::set_workspace_menu(&status.menu);
    }
    match status_text {
        Some(status) => status_item::set_status(status),
        None => status_item::clear_status(),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;

    use super::*;

    fn test_agent() -> (
        MainThreadAgent,
        Sender<Action>,
        Sender<WorkerResult>,
        Receiver<WorkerCommand>,
    ) {
        let (actions_sender, actions) = channel();
        let (commands_tx, commands_rx) = channel();
        let (results_tx, results) = channel();
        let (_controls_tx, controls) = channel();
        let hotkey_wake: HotkeyWake = Arc::new(|| {});
        let bridge = UiBridge::new(actions_sender.clone());
        let port = input::CarbonPort::new(
            actions_sender.clone(),
            Arc::clone(&hotkey_wake),
            bridge.clone(),
        );
        let input = input::Input::new(
            port,
            Vec::new(),
            crate::shortcuts::Shortcuts::default(),
            false,
        );
        let now = Instant::now();
        let agent = MainThreadAgent {
            actions,
            actions_sender,
            hotkey_wake,
            worker: WorkerDispatch::new(commands_tx),
            results,
            cancelled: Arc::new(AtomicBool::new(false)),
            scope: ManagementScope::Both,
            events: macos::WindowEventMonitor::inert(),
            controls,
            _control_server: None,
            bridge,
            callbacks: HostCallbacks {
                open_settings: Box::new(|| Ok(())),
                open_target: Box::new(|_| Ok(())),
                open_setup: Box::new(|| Ok(())),
                open_arrange: Box::new(|| Ok(())),
                save_hud: Box::new(|_| Ok(())),
                wake_main_loop: Arc::new(|| {}),
            },
            input,
            accessibility: true,
            automatic: false,
            hud: false,
            trackpad_swipe: false,
            swipe_fingers: Fingers::default(),
            swipe_threshold: SwipeThreshold::default(),
            trackpad_swipe_suppress_scroll: false,
            focus_follows_mouse: false,
            hover: hover::HoverTracker::default(),
            window_overlay: window_overlay::WindowOverlay::default(),
            last_drag_outline: None,
            latest_ghost_displays: Vec::new(),
            last_ghost_displays: Vec::new(),
            focus_border: false,
            dim_inactive_displays: false,
            latest_focus_cues: UiFocusCues::default(),
            published_focus_cues: UiFocusCues::default(),
            worker_gesture_in_flight: false,
            switch_in_flight: None,
            command_tab: command_tab::CommandTab::new(false),
            swipe_scrub: false,
            active_scrub: None,
            last_scrub_commit: None,
            pause_on_builtin_display: false,
            builtin_display: builtin_display::BuiltinDisplayPolicy::default(),
            last_display_topology_check: now,
            display_topology_dirty: false,
            awaiting_accessibility: false,
            startup_tiling: TilingStartup::new(false, false),
            accessibility_requested: false,
            last_accessibility_poll: now,
            return_from_settings: permission_guide::ReturnFromSettings::default(),
            exit_intent: None,
            pending_restart: None,
            pending_quit: None,
            next_restore_retry: None,
            active_workspaces: Vec::new(),
            last_error: None,
            debug_requests: controls::DebugRequests::default(),
            last_mc_probe: None,
            last_expose_active: false,
            pending_inputs: InputQueue::default(),
            retile_before_input: false,
            space_hold_until: None,
            gesture_tracker: GestureTracker::default(),
            last_refresh: now,
            observation_recheck: None,
            opening_until: None,
            cancelled_retry_until: None,
            last_activity: now,
            last_frontmost_check: now,
            last_ui_refresh: now,
            config_stamp: None,
            launch_at_login: UiLaunchAtLogin::from_result(Err(String::new())),
            probe: probe::Prober::inert(),
            ui_dirty: false,
            mouse_was_down: false,
            frontmost_application: None,
            activation_refresh_at: None,
            swipes: None,
            option_click_guard: None,
            updater: crate::updater::Updater::start(),
            update_revision: 0,
            resume_after_update: false,
            pending_automatic_start: false,
            setup: setup::SetupRequests::default(),
        };
        let actions_tx = agent.actions_sender.clone();
        (agent, actions_tx, results_tx, commands_rx)
    }

    #[test]
    fn terminate_and_restored_in_same_tick_upgrades_update_before_relaunch() {
        for use_fast_path in [false, true] {
            let (mut agent, actions_tx, results_tx, _commands_rx) = test_agent();
            agent.exit_intent = Some(ExitIntent::Update);
            agent.pending_restart = Some(restart::PendingRestart::new(
                Instant::now() - restart::RESTART_RESTORE_DEADLINE,
                true,
            ));
            agent.resume_after_update = true;
            agent.worker.request_restore(RestoreKind::Restore);

            actions_tx.send(Action::Terminate).unwrap();
            results_tx
                .send(WorkerResult::Restored { failed: 0 })
                .unwrap();

            let outcome = if use_fast_path {
                agent.drain_fast_actions()
            } else {
                agent.tick()
            };
            assert_eq!(
                outcome,
                TickOutcome::TerminateAppKit,
                "fast={use_fast_path}"
            );
            assert_eq!(agent.exit_intent, Some(ExitIntent::Terminate));
            assert_eq!(agent.pending_restart, None);
            assert!(!agent.resume_after_update);
            assert_eq!(
                agent.last_error, None,
                "must not run ExitIntent::Update install/relaunch path when Terminate arrived"
            );
        }
    }

    #[test]
    fn terminate_during_quit_replies_to_appkit_even_when_deadline_elapsed() {
        let (mut agent, actions_tx, _results_tx, _commands_rx) = test_agent();
        agent.exit_intent = Some(ExitIntent::Quit);
        agent.pending_quit = Some(exit::PendingQuit::new(
            Instant::now() - exit::QUIT_RESTORE_DEADLINE,
        ));
        agent.worker.request_restore(RestoreKind::Restore);
        agent.worker.defer_restore_retry();

        actions_tx.send(Action::Terminate).unwrap();
        assert_eq!(agent.tick(), TickOutcome::TerminateAppKit);
        assert_eq!(agent.exit_intent, Some(ExitIntent::Terminate));
    }

    #[test]
    fn finish_update_without_exit_and_clear_update_failed_keep_reopen_notice() {
        let (mut agent, _actions_tx, _results_tx, _commands_rx) = test_agent();
        agent.exit_intent = Some(ExitIntent::Update);
        agent.pending_restart = Some(restart::PendingRestart::new(Instant::now(), true));
        agent.resume_after_update = true;
        agent.worker.request_restore(RestoreKind::Restore);

        let reopen = format!(
            "{UPDATE_REOPEN_PREFIX}Spaceman 0.3.4 is installed; quit and reopen Spaceman (EAGAIN)"
        );
        agent.finish_update_without_exit(reopen.clone(), false);
        assert_eq!(agent.exit_intent, None);
        assert_eq!(agent.pending_restart, None);
        assert!(!agent.resume_after_update);
        assert!(!agent.pending_automatic_start);
        assert!(agent.ui_dirty);
        assert_eq!(agent.last_error.as_deref(), Some(reopen.as_str()));

        // Revision updates outside `Failed` must never clear the manual-reopen notice.
        agent.clear_update_failed_error();
        assert_eq!(agent.last_error.as_deref(), Some(reopen.as_str()));

        // By contrast, `update_failed` resumes automatic tiling and clears cleanly.
        agent.exit_intent = Some(ExitIntent::Update);
        agent.resume_after_update = true;
        agent.worker.request_restore(RestoreKind::Restore);
        agent.update_failed("swap refused");
        assert!(agent.pending_automatic_start);
        assert_eq!(
            agent.last_error.as_deref(),
            Some("Update failed: swap refused")
        );
        agent.clear_update_failed_error();
        assert_eq!(agent.last_error, None);
    }

    #[test]
    fn a_toggle_pause_press_runs_the_menus_toggle_and_waits_out_a_restore() {
        use crate::hotkeys::HotkeyAction;
        let (mut agent, _actions_tx, _results_tx, _commands_rx) = test_agent();
        agent.automatic = true;
        agent.run_hotkey(HotkeyAction::Worker(WorkerAction::Balance));
        assert!(!agent.pending_inputs.is_empty());

        // The press queues the menu's Pause Tiling, which pauses and restores every window.
        agent.run_hotkey(HotkeyAction::TogglePause);
        assert_eq!(
            agent.actions.try_recv(),
            Ok(Action::Ui(UiAction::ToggleAutomatic))
        );
        agent.run_hotkey(HotkeyAction::TogglePause);
        agent.drain_actions();
        assert!(!agent.automatic);
        assert!(agent.pending_inputs.is_empty());
        assert!(agent.worker.is_restoring_or_pending());

        // Pressed again before the windows are back, it resumes nothing, as the menu doesn't.
        agent.run_hotkey(HotkeyAction::TogglePause);
        agent.drain_actions();
        assert!(!agent.automatic);
        assert!(agent.worker.is_restoring_or_pending());
    }

    #[test]
    fn ghost_displays_deduplicate_steady_state_schedule_expiry_and_clear_on_pause_or_untrusted() {
        let (mut agent, _actions_tx, results_tx, _commands_rx) = test_agent();
        agent.automatic = true;
        agent.accessibility = true;
        drop(agent.bridge.take_news());

        let empty_status = || CycleStatus {
            missing_frontmost_window: None,
            close_recheck: None,
            space_hold_until: None,
            active: vec![WorkspaceId::TWO],
            layouts: Box::new([]),
            menu: Box::new([]),
            failed: 0,
            hud: None,
            window_overlay: None,
            drag_outline: None,
            ghost_displays: Box::new([]),
        };

        // Steady-state empty cycles emit zero ghost_displays bridge updates.
        results_tx
            .send(WorkerResult::Status {
                result: Ok(empty_status()),
                switcher: None,
                focus_cues: Box::new(UiFocusCues::default()),
            })
            .unwrap();
        let _ = agent.drain_results();
        assert_eq!(agent.bridge.take_news().ghost_displays, None);

        // Active launch publishes once, deduplicates identical repeat, and arms observation_recheck.
        let expiry = Instant::now() + Duration::from_secs(15);
        let sample = vec![UiGhostDisplay {
            display_id: "main-id".into(),
            screen: crate::Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 800,
            },
            workspace: Some(WorkspaceId::TWO),
            slots: vec![UiGhostSlot {
                key: 1,
                bundle_id: "com.tinyspeck.slackmacgap".into(),
                frame: crate::Rect {
                    x: 12,
                    y: 40,
                    width: 1256,
                    height: 748,
                },
                single: true,
            }],
        }];
        let mut launching = empty_status();
        launching.close_recheck = Some(expiry);
        launching.ghost_displays = sample.clone().into_boxed_slice();
        results_tx
            .send(WorkerResult::Status {
                result: Ok(launching),
                switcher: None,
                focus_cues: Box::new(UiFocusCues::default()),
            })
            .unwrap();
        let _ = agent.drain_results();
        assert_eq!(
            agent.bridge.take_news().ghost_displays,
            Some(sample.clone())
        );
        assert_eq!(agent.observation_recheck, Some(expiry));

        // Repeat identical status emits None (deduplicated).
        let mut repeat = empty_status();
        repeat.close_recheck = Some(expiry);
        repeat.ghost_displays = sample.clone().into_boxed_slice();
        results_tx
            .send(WorkerResult::Status {
                result: Ok(repeat),
                switcher: None,
                focus_cues: Box::new(UiFocusCues::default()),
            })
            .unwrap();
        let _ = agent.drain_results();
        assert_eq!(agent.bridge.take_news().ghost_displays, None);

        // Cancelled cycles retry immediately without flickering Ghost Slots away.
        results_tx
            .send(WorkerResult::Status {
                result: Err(WorkerError::Cancelled),
                switcher: None,
                focus_cues: Box::new(UiFocusCues::default()),
            })
            .unwrap();
        let _ = agent.drain_results();
        assert_eq!(agent.bridge.take_news().ghost_displays, None);

        // Untrusted Accessibility suppresses immediately, and re-granting restores while active.
        agent.accessibility = false;
        agent.sync_ghost_displays();
        assert_eq!(agent.bridge.take_news().ghost_displays, Some(Vec::new()));
        agent.accessibility = true;
        agent.sync_ghost_displays();
        assert_eq!(
            agent.bridge.take_news().ghost_displays,
            Some(sample.clone())
        );

        // A non-cancelled worker error clears Ghost Slots so expiry failures never leave overlays stuck.
        results_tx
            .send(WorkerResult::Status {
                result: Err(WorkerError::Message("transient ax failure".into())),
                switcher: None,
                focus_cues: Box::new(UiFocusCues::default()),
            })
            .unwrap();
        let _ = agent.drain_results();
        assert_eq!(agent.bridge.take_news().ghost_displays, Some(Vec::new()));

        // Restore active state, then verify pause / stop automatic clears immediately.
        agent.set_ghost_displays(sample);
        drop(agent.bridge.take_news());
        agent.stop_automatic_and_restore(RestoreKind::Restore);
        assert_eq!(agent.bridge.take_news().ghost_displays, Some(Vec::new()));
    }
}
