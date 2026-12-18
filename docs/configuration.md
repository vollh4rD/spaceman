# Configuration

Spaceman loads configuration when `spaceman-agent` starts and reloads it automatically whenever the
file changes on disk:

```text
~/Library/Application Support/Spaceman/config.toml
```

Set `SPACEMAN_CONFIG` in the agent's environment to override that path. A missing file uses
defaults. Invalid configuration at startup is logged to stderr (terminal launches) or
`~/Library/Application Support/Spaceman/agent.log` (app-bundle launches); Spaceman falls back to
defaults and ignores workspace state so parked windows restore first. If an edit saved while running
fails validation, the agent logs the error and keeps the last valid configuration.

The complete annotated template is [config.example.toml](../config.example.toml). Validate or edit
`config.toml` from Terminal or Settings:

```sh
spaceman config-check "$HOME/Library/Application Support/Spaceman/config.toml"
spaceman config <path|show|get|set|reset|check> [--json]
spaceman rules <list|add|remove> ... [--json]
spaceman workspaces <list|assign|launch|clear> ... [--json]
```

Settings and the `spaceman config`, `rules`, and `workspaces` subcommands edit `config.toml`
atomically in place: returning a key to its default removes that key (and any table it empties),
keeping other comments, key order, and formatting. A comment directly above a removed key or entry
is removed with it, while a comment separated by a blank line stays. No-op commands leave the file
untouched.

## Current Schema

The parser rejects unknown fields. The root must set `version = 1` and may include `[settings]`,
`[settings.gaps]`, `[shortcuts]` (see [Shortcuts](#shortcuts)), `[labs]` (see [Labs](#labs)), and
repeated `[[rules]]` and `[[workspaces]]` tables.

```toml
version = 1

[settings]
hud = true                            # default: true; non-activating Workspace HUD
hud_style = "icons"                   # default: "icons"; or "layouts"
hud_position = "bottom"               # default: "bottom"; or "top"
layout = "dwindle"                    # default: "dwindle"; or "columns"
update_channel = "stable"             # default: "stable"; or "dev" (every merge to dev)
mouse_follows_focus = "off"           # default: "off"; or "display", "window"
trackpad_swipe = true                 # default: true; horizontal swipe switches workspaces
trackpad_swipe_fingers = 3            # default: 3; 3 or 4 fingers
trackpad_swipe_threshold = 15         # default: 15; 3 through 40 (% of trackpad width)
trackpad_swipe_suppress_scroll = true # default: true; suppress app scroll during swipes
menu_bar_icon = "full"                # default: "full"; or "compact", "off"
pause_on_builtin_display = false      # default: false; auto-pause on laptop screen alone
per_display_workspaces = false        # default: false; independent 1-10 per display
float_new_windows = false             # default: false; open unrecognized new windows floating
single_window_max_width = 0           # default: 0 (off); or 320 through 16384 points
single_window_max_height = 0          # default: 0 (off); or 320 through 16384 points
workspace_order = []                  # default: []; workspaces listed first, in order

[settings.gaps]                       # every key defaults to 0
inner = 0                             # points between tiled windows, 0 through 48
outer = 0                             # fallback screen-edge padding, 0 through 128
top = 0                               # per-edge override in place of outer, 0 through 128
bottom = 0
left = 0
right = 0

[[rules]]
bundle_id = "com.example.Application" # optional ASCII case-insensitive match
title = "Preferences"                 # optional exact match
action = "float"                      # required: "float", "pin", "tile", "route", or "ignore"

[[rules]]
bundle_id = "com.apple.Safari"
title_contains = "Work —"             # optional non-empty case-insensitive substring
action = "route"
workspace = 2                         # required for route; forbidden on other actions
windows = "first"                     # optional, route only: "first" (default) or "all"

[[rules]]
bundle_id = "com.apple.Stickies"
action = "tile"                       # tiles an app Spaceman floats by default

[[workspaces]]
workspace = 9                         # 1 through 10 or "A" through "Z"; unique
monitor = "main"                      # optional when launch is set
launch = "com.tinyspeck.slackmacgap"  # optional when monitor is set; bundle ID or ["a.b", "c.d"]
```

Each rule requires at least one of `bundle_id`, `title`, or `title_contains`, and every matcher
present must match. Rules run in file order and the first match wins. Unmatched windows use
Spaceman's built-in defaults: a static list of utilities (`FLOATING_BUNDLES` in `src/defaults.rs`:
Stickies, Calculator, Dictionary, Clock, Weather, System Settings, Passwords, Photo Booth, Voice
Memos, Digital Color Meter, Archive Utility, Keychain Access, 1Password 7 and 8, Bitwarden, Raycast,
Alfred, CleanShot X, and Hex) floats at native size, as do dialogs, settings windows, secondary
pop-up windows (such as Little Ardia or Arc's Little Arc), Chromium popup and extension pop-out
windows, and movable non-resizable windows (see [Compatibility](compatibility.md)); all other
eligible windows tile.

- `float`: keeps the window's native size on its workspace (parking and restoring with switches)
  without tiling or resizing it.
- `pin`: floats the window and keeps it visible across every workspace on its display. Switching
  workspaces never parks it and focusing it never switches workspaces, while pause, quit, and
  restart still restore it. `spaceman ctl pin` toggles a manual pin that survives restarts.
- `tile`: tiles the window even if Spaceman would otherwise float it as a dialog, settings window,
  secondary pop-up window (such as Little Ardia or Arc's Little Arc), Chromium popup or extension
  pop-out window, non-resizable window, or built-in floating utility (see
  [Compatibility](compatibility.md)). A window that refuses or resets its tile size moves to its
  tile's origin and keeps its own size there; `Option+Shift+Space` still floats it temporarily.
- `route`: assigns a newly opened window to workspace `1`–`10` or named workspace `A`–`Z`. By
  default (`windows = "first"`), a bundle-only `route` rule routes the app's first tiled window (a
  startup splash that floats from the start does not consume it, while manually or rule-floating an
  already-routed tile still counts) and leaves secondary windows on the active workspace. Title
  matchers (`title` / `title_contains`) and `windows = "all"` (`spaceman rules add --app <id>
  --workspace <ws> --windows all`) route every matching new window. Dialogs, popups, and
  non-resizable windows stay floating on the routed workspace (parked if hidden). Existing slots are
  never re-routed on native-tab replacement; a tab candidate appearing at an app's existing tile
  waits up to 1 second for a tab switch to settle before `route` treats a detached tab (`Move Tab to
  New Window`) as a new window.
- `ignore`: opts matching windows out of management completely (never tiled, owned, moved, or
  parked). Previously managed windows are released when next observed on screen, including after
  `Pause` restores them.

In Settings › Rules, drag app icons between workspace cards and `Floating`, click `+` / `Add app`
(adding a second rule for an app opens `Title contains…` without pre-filling live window titles and
inserts it ahead of the app-wide rule), or right-click a rule to edit `Title contains…`, switch to
`Float` or `Pin on all workspaces`, or remove it. `Floating by default` lists running built-in
utility floats so you can override them with `Tile` or `Pin on all workspaces`.

Title matching runs live in memory; only your filter string is saved in `config.toml` (see
[Security and Privacy](security-and-privacy.md)). Windows not matched by `route` or `ignore` may
recall a remembered workspace on startup or relaunch; see
[Remembered Placements](#remembered-placements).

## Workspace HUD

`settings.hud` enables (default `true`) or hides the non-activating Workspace HUD capsule.
`settings.hud_style` selects `"icons"` (workspace labels and app icons, default) or `"layouts"`
(miniature tile geometry with app icons), and `settings.hud_position` places the capsule at the
`"bottom"` (above the Dock, default) or `"top"` (below the menu bar) of each display. Settings ›
General › Workspace HUD switches `Off`, `Icons`, and `Layouts`, with `Customize…` for `Position`.

## Mouse Follows Focus

`settings.mouse_follows_focus` controls pointer warping on explicit keyboard or `spaceman ctl`
commands (`switch`, `back-and-forth`, `move-workspace`, `focus`, `move` onto a visible workspace,
`move-tab --follow`, and cross-display `move-direction`):

- `"off"` (default): never moves the pointer.
- `"display"`: warps to the center of the newly focused window (or empty target display) only when
  the pointer is on another display.
- `"window"`: warps whenever the pointer is outside the newly focused window's accepted frame (or
  empty target display).

Spaceman never warps the pointer on passive observation cycles, external app activations, `⌘Tab`,
clicks, swipes, drags, or while a mouse button is held.

## Trackpad Swipe

- `settings.trackpad_swipe` (default `true`): enables horizontal trackpad workspace swipes; `false`
  leaves the gesture to macOS.
- `settings.trackpad_swipe_fingers` (default `3`, or `4`): chooses the finger count, leaving the
  other count to macOS (`4` leaves three-finger gestures such as Accessibility's "Three Finger Drag"
  to macOS). Legacy `[labs] four_finger_swipe = true` resolves to `4` when
  `trackpad_swipe_fingers` is unset.
- `settings.trackpad_swipe_threshold` (`3`–`40`, default `15`): horizontal travel across the
  trackpad width required to switch. Settings › Shortcuts › Switch & move offers `Short` (`6%`),
  `Normal` (`15%`), and `Long` (`25%`), showing custom TOML values until a preset is picked.
- `settings.trackpad_swipe_suppress_scroll` (default `true`): drops app `ScrollWheel` and post-swipe
  momentum events during recognized workspace swipes while tiling; two-finger scrolling, mouse
  wheels, vertical swipes, and drags pass through untouched.

All four swipe settings reload live. Because macOS Spaces gestures sit above session event taps, set
"Swipe between full-screen applications" to the other finger count or off in System Settings ›
Trackpad when you want only Spaceman to switch.

## Built-in Display Auto-Pause

`settings.pause_on_builtin_display` (default `false`, Settings › General › `Pause on built-in
display`) automatically pauses tiling and restores windows when only a built-in laptop display is
connected, and resumes tiling when an external display reconnects (if Accessibility is trusted).
Transitions show a brief HUD toast (`Tiling paused — built-in display` / `Tiling resumed — external
display`) even when `hud = false`. Manual pause while an external display is connected is never
overridden on reconnect, manual resume on the built-in display holds until connected displays change
again, and desktop Macs without a built-in display never auto-pause.

## New-Window Layout

`settings.layout` (Settings › Layout › `New windows`) chooses how newly opened windows split the
workspace and applies immediately to future windows without rearranging existing layouts:

- `"dwindle"` (default): binary space partition. The first window fills the display, and each new
  window splits the focused (or most recently added) tile along its longer side. When a tile closes,
  moves, or floats, auto-chosen splits inside the expanded area re-orient outermost first to match
  their new longer side while preserving order and weights; splits set manually (`Option+/`, pointer
  drops, or perpendicular moves) keep their axis across closes and restarts.
- `"columns"`: each new window joins the focused tile's split as an equal sibling.

`settings.float_new_windows` (default `false`, TOML/CLI: `spaceman config set float_new_windows true`) opens unrecognized new windows floating at their native size without resizing existing tiles. Precedence is explicit `[[rules]]` first, then saved workspace/relaunch placement, then `float_new_windows`. Already-tiled windows, native-tab switches, and windows returning from native fullscreen stay tiled; press `Option+Shift+Space` to tile any floating window into the chosen `layout` (`dwindle` or `columns`).

## Gaps, Screen Edges, and Single-Window Width

`[settings.gaps]` sets `inner` (`0`–`48` pt between neighboring tiles at every split depth) and
screen-edge padding (`0`–`128` pt, yielding before the tiled area shrinks below `320 × 240` pt).
`outer` pads every edge without its own key; `top`, `bottom`, `left`, and `right` override `outer`
for their edge, including an explicit `0`:

```toml
[settings.gaps]
inner = 6
outer = 8
top = 0
```

`single_window_max_width` and `single_window_max_height` (`0` for off, or `320`–`16384` pt) center a
lone tiled window or any Fullscreen Layout stack inside the padded work area on wide displays. Each
axis cap works independently (`Settings › Layout › Wide displays`).

Settings › Layout edits gaps with one `Window gaps` slider, or per-channel under `Customize
separately` (`Between windows`, `Screen edges`, and each edge). Via CLI (`spaceman config
set|get|reset`), `gaps.outer` reads or writes `outer` itself while `gaps.<edge>` and `config show`
report resolved edge padding; setting an edge to `0` while `outer` is non-zero keeps an explicit `0`
until `spaceman config reset gaps.<edge>` restores inheritance from `outer`.

## Shortcuts

`[shortcuts]` configures Spaceman's global hotkeys and reloads live without a restart:

```toml
[shortcuts]
defaults = true                       # default: true; false registers only [shortcuts.bindings]
modifier = "alt"                      # default: "alt"; base modifier for built-in shortcuts
option_click_keep_visible = true      # default: true; Option-click won't hide the previous app

[shortcuts.bindings]
"alt+shift+ctrl+left" = "focus left"
"alt+v" = "float"
"alt+j" = "layout"                    # replaces built-in Option+J (focus down)
"alt+shift+b" = "balance"
"ctrl+alt+w" = "resize width 1200"
"ctrl+alt+cmd+p" = "toggle-pause"     # pause or resume tiling; works while paused
"alt+h" = "none"                      # unbinds built-in Option+H
```

- **Chords:** one or more modifiers (`alt`/`opt`/`option`, `cmd`/`command`, `ctrl`/`control`,
  `shift`; at least one of `alt`, `cmd`, or `ctrl` is required) plus one key, joined by `+` (`alt++`
  binds `+`). Single characters follow the active keyboard layout; `1`–`9` and `0` (workspace 10)
  use the physical ANSI number row; named keys are `left`, `right`, `up`, `down`, `return`
  (`enter`), `tab`, `space`, `escape` (`esc`), `backspace` (`delete`), `forwarddelete`, `home`,
  `end`, `pageup`, `pagedown`, and `f1`–`f12`. Global chords intercept keys in every app (`alt+left`
  replaces Option+arrow word jump in text fields).
- **Commands:** `"none"` (unbinds a built-in chord) or `switch WORKSPACE`, `switch next|prev`,
  `move WORKSPACE [--follow]`, `move next|prev [--follow]`, `move-tab WORKSPACE [--follow]`,
  `back-and-forth`, `move-workspace [next|prev|DISPLAY]`, `focus left|down|up|right|next|prev|recent`,
  `move-direction left|down|up|right`, `layout`, `fullscreen`, `float`, `pin`, `resize shrink|grow`,
  `resize width|height POINTS`, `balance`, `retile` (see [Controls › CLI](controls.md#cli)), and
  `toggle-pause`, which pauses tiling (restoring windows) or resumes it like the menu's `Pause
  Tiling` / `Resume Tiling` and is the only binding still registered while tiling is paused.
  Bindings claim chords ahead of built-ins; with `defaults = false`, at least one command must be
  bound. Duplicate chords or unknown keys/commands are config errors; bindings for disabled
  workspaces or untypeable keys are skipped and logged in `agent.log`.
- **Base modifier and non-US layouts:** `modifier` moves every built-in shortcut at once (`Shift` is
  reserved for built-in Move chords; explicit `bindings` keep their exact chords). Built-in plain
  `alt`/`alt+shift` shortcuts never claim a key that is the active layout's only way to type
  `@ [ ] { } | \ ~` (such as German QWERTZ `Option+L` and `Option+5`–`9`), logging skipped chords to
  `agent.log`. Brand-new installs with no existing config or state on such layouts seed `modifier =
  "ctrl+alt"` automatically; existing installs keep `"alt"`.
- **Secure Input:** While any app holds macOS Secure Input (password fields, Secure Keyboard Entry),
  macOS withholds shortcuts without `ctrl` or `cmd`. Pressing `Option` shows a HUD toast naming the
  holding app, and holds past 1.5 seconds surface `Shortcuts paused by <App> (Secure Input)` and
  `Change Shortcut Modifier…` in the menu bar. Modifiers containing `ctrl` or `cmd` (`"ctrl+alt"`,
  `"cmd+alt"`, `"ctrl+alt+cmd"`) continue working through Secure Input.
- **`option_click_keep_visible`:** When `true` (default), strips `Option` from cross-app normal and
  floating window clicks while tiling so macOS does not hide the current app on `Option`-click (or
  all other apps on `Option+Command`-click), leaving in-app clicks, menus, the Dock, Control Center,
  and desktop clicks untouched.
- **Settings › Shortcuts:** Click any shortcut tray to record a new chord (`esc` cancels, `⌫`/`Delete`
  clears to `none`, keypad keys and chords without `⌥`/`⌃`/`⌘` or already in use are refused, and
  shifted equivalents like `alt+shift+=` / `alt++` match). `Base modifier` picks `⌥`, `⌃⌥`, or
  `⌃⌥⌘`, and `Reset to defaults` clears `defaults`, `modifier`, and `bindings`. If a new table fails
  registration, the previous shortcuts keep running and differing rows note `Previous shortcuts
  still run`.

## Menu Bar Icon

`settings.menu_bar_icon` (reloads live; Settings › General › `Menu bar icon`) selects `"full"`
(default: a layout glyph and workspace label per display), `"compact"` (the last-focused display's
glyph and label; the menu still lists every display), or `"off"` (no menu-bar item; reopen
`Spaceman.app` or run `spaceman ctl open-settings` to open Settings).

## Labs

`[labs]` gates experimental features, all `false` by default. With all switches off, no extra
shortcuts register and behavior is unchanged. Unknown keys are config errors, though retired Lab
booleans from earlier releases remain accepted on read so upgrades never break existing files.
Settings › Labs groups the eight switches under `Focus`, `Window tools`, `Switching`, and `Diagnostics`, and
`spaceman config set|get|reset labs.<key>` edits them from Terminal:

```toml
[labs]
scratchpad = false          # i3/sway-style Scratchpad (⌥\ and ⌥⇧\)
activity = false            # Settings › Activity live arrangement log and diagnostics
focus_follows_mouse = false # focus the tile the pointer comes to rest on
window_overlay = false      # hold modifier+Shift for an action card on the pointed window
command_tab = false         # cross-workspace ⌘Tab Desk Switcher with crash watchdog
swipe_scrub = false         # finger-tracked Workspace HUD swipe picker
focus_border = false        # highlight ring around the focused window
dim_inactive_displays = false # subtle dark wash over inactive displays
```

- `scratchpad`: enables `Option+\` / `Option+Shift+\` and `spaceman ctl scratchpad` live (see
  [Controls › Scratchpad](controls.md#scratchpad-lab)). Turning it off restores hidden scratchpad
  windows onto the tiles.
- `activity`: shows Settings › Activity (24-hour journal health, arrangement log, process vitals,
  and `Save snapshot`; see [Recovery › Diagnosing Odd Arrangements](recovery.md#diagnosing-odd-arrangements)).
  `spaceman doctor` and `journal.jsonl` stay active even when `activity = false`.
- `focus_follows_mouse`: focuses a visible tile after the pointer moves onto it and rests for ~150
  ms without a click, so passing across tiles toward the menu bar or leaving a stationary pointer
  after a keyboard switch never steals focus. Floats, the Scratchpad, unmanaged windows, open menus,
  held mouse buttons, Space slides, Mission Control / App Exposé / Show Desktop, the menu bar, the
  Dock, the Workspace HUD, Settings, and warps performed by `settings.mouse_follows_focus` do not
  trigger hover focus (until the pointer moves again).
- `window_overlay`: holding `[shortcuts] modifier` + `Shift` (`Option+Shift` by default) dims the
  window under the pointer and opens a non-activating action card on it (see
  [Controls › Window Overlay](controls.md#window-overlay-lab)).
- `command_tab`: hands `⌘Tab` and `⌘⇧Tab` to Spaceman's cross-workspace Desk Switcher while tiling
  runs, guarded by a pipe-EOF watchdog and `spaceman ctl restore-command-tab` so native Dock `⌘Tab`
  returns immediately on pause, quit, or crash (see [Controls › ⌘Tab Switcher](controls.md#tab-switcher-lab)).
- `focus_border`: draws a subtle click-through highlight ring around the focused window.
- `dim_inactive_displays`: dims inactive displays when multiple displays are connected.
- `swipe_scrub`: turns horizontal trackpad workspace swipes into a finger-tracked Workspace HUD
  picker that previews across workspaces and commits one switch on release (see
  [Controls](controls.md)).

## Remembered Placements

Process-scoped `workspace-state.json` slots cannot outlive a reboot or app relaunch, so Spaceman
also records per-bundle placements in mode-`0600` `window-memory.json` (up to 32 windows across 128
apps, updated after an arrangement holds steady for 10 seconds so quitting windows one by one never
erases saved layouts). Multi-window apps store bounded window titles and `AXDocument` paths locally
solely for recall matching; titles never enter other state files, logs, `doctor`, `ctl debug`, or UI.

A new process with no managed windows claims remembered placements during a 60-second recall window
in four cases:

- **Startup recovery:** within 60 seconds of Spaceman starting, the first time a bundle is seen.
- **Mid-session relaunch:** within 30 seconds of another process of the same bundle quitting (or
  while the old process still owns windows during an in-app restart).
- **Restored arrangements:** whenever an app's saved memory spans two or more workspaces and the new
  process opens two or more windows together (a single-window fresh launch still opens on the active
  workspace).
- **Returning applications:** apps you manually moved to another workspace within 120 seconds of
  opening on the active workspace.

`ignore` rules skip recall, and `route` rules always pick the workspace (while still restoring saved
split neighbors/weights or floating frames on that workspace). Eligible windows match remembered
entries by exact `AXDocument` path, exact or fuzzy normalized title, frame within 8 px, size within
8 px, and finally creation order. Apps that reopen windows at Spaceman's 1-pixel corner parking spot
have those windows cascaded back onto the display first so recall and tiling can adopt them.

## Display Assignments and Launch on Switch

By default, workspaces `1`–`5` use `main` and `6`–`10` use `secondary`. Setting
`settings.per_display_workspaces = true` (Settings › Workspaces › `Separate workspaces per display`)
gives each connected display its own independent workspaces `1`–`10`: shortcuts, `route` rules, and
`ctl switch`/`switch-target` target `1`–`10` on the focused display (ignoring any
`[[workspaces]] monitor` setting on `1`–`10`, while named workspaces `A`–`Z` keep their `monitor`
assignments), `Option+Shift+Tab` moves a workspace's windows to the matching number on the next
display, and unplugging an external display rehomes its windows onto the main display's `1`–`10`.
`ctl switch-target N --window ID` (or `--slot ID`) shows workspace `N` of whichever display holds
that window.

When `per_display_workspaces = false` (and for named workspaces `A`–`Z`), `[[workspaces]] monitor`
accepts `"main"`, `"secondary"` (first non-main display), or an exact display UUID or name from
`spaceman displays` (prefer UUIDs when two displays share a name). Missing displays fall back to
`main` and reclaim their workspace lane on reconnect; Settings › Workspaces preserves unplugged UUID
assignments under `Disconnected displays`.

`[[workspaces]] launch` takes either a single macOS bundle ID (`launch = "com.tinyspeck.slackmacgap"`)
or an ordered, duplicate-free array of bundle IDs
(`launch = ["com.mitchellh.ghostty", "com.apple.Notes", "com.brave.Browser"]`; `monitor` is optional):

```sh
spaceman workspaces launch 2 com.tinyspeck.slackmacgap
spaceman workspaces launch 3 com.mitchellh.ghostty com.apple.Notes com.brave.Browser
spaceman workspaces launch 2 --clear
```

Switching to that workspace focuses any configured app already live there (repeating cycles tiles),
and for each configured app with no live windows on any workspace or in the Scratchpad launches it
via `open -b` (debounced per app for 1.5 s) and routes its initial window onto that workspace (ahead
of any bundle-level `route` rule, for up to 15 s). While tiled launch apps are starting up, Spaceman
reserves their exact target slots in memory and draws non-activating, click-through **Ghost Slots**
(showing only the app icon, display name, and `Launching…` — never window titles or paths) on the
visible workspace: fast apps land straight into their final frames without reflowing when slower
siblings arrive (even out of order), floating apps leave no empty tile holes, and unlaunched slots
expire cleanly after 15 s without ever writing placeholders to `workspace-state.json` or
`parked-windows.json`.

Named workspaces `A`–`Z` are opt-in (enabled when referenced by a `route` rule or `[[workspaces]]`
entry, defaulting to `main`, and retained while persisted state still references them). Enabled
letters register `Option+<letter>` and `Option+Shift+<letter>`, taking precedence over overlapping
built-in letter chords.

`settings.workspace_order` (edited directly in `config.toml`) sets the listing order for the
Workspace HUD, menu-bar menu, and trackpad swipes; unlisted workspaces follow in `1`–`10`, `A`–`Z`
order, and listing a letter never enables it:

```toml
[settings]
workspace_order = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, "Q", "W", "E", "R", "T", "Y", "U", "I", "O", "P"]
```

## Process Scope

`SPACEMAN_APPLICATION_SUPPORT` overrides the Application Support directory for config, state, logs,
and `control.sock` in isolated tests, and `SPACEMAN_MANAGED_DISPLAY` (`main`, `secondary`, or
`both`) scopes test processes to a subset of displays. Leave both unset in normal use.

## Applying Changes

Rule, workspace, shortcut, gap, swipe, HUD, menu-bar, layout, and Lab edits reload automatically
(Settings › Layout retiles immediately; external file edits apply on the next retile; `update_channel`
applies on the next update check). Newly enabled named workspace letters (`A`–`Z`) register their
built-in shortcuts on the next app start (`spaceman ctl pause`, confirm `paused`, `spaceman ctl
quit`, then `open /Applications/Spaceman.app`; `spaceman ctl restart` restores windows and exits
without relaunching by itself).