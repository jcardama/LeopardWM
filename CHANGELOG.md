# Changelog

All notable changes to LeopardWM will be documented in this file.

## 0.5.2

### Features

- **You can now search Settings.** A search box at the top of the sidebar finds pages, settings and hotkeys by name, description or key combination, and **Ctrl+F** jumps to it.

### Improvements

- **"Skip empty workspaces" now always leaves one empty workspace within reach.** Next and previous workspace, edge focus and the strip overview also stop at the first empty workspace after your last used one, or at the lowest empty one when workspace 9 is in use. (#287)
- **Center column now moves the pointer to the centered window when `mouse_follows_focus` is enabled.** It targets the window's final settled position for both tiled columns and floating windows, including when already centered, and leaves alignment and sizing commands unchanged. (#282)

### Fixes

- **Adding an ignore rule no longer leaves a window out of sight.** When a config reload or a Settings save starts to ignore a window that is scrolled away or on another workspace, the window now comes back on screen.
- **Window rules with `match_title` can now float, tile or ignore a window whose app sets its title just after it opens**, such as browser pop-ups. (#281)
- **The focus border now stays above the focused window after keyboard focus switches and late foreground raises** instead of starting behind it until another event updates z-order. (#283)
- **All LeopardWM programs now show `LeopardWM` as their product name** in the file properties instead of internal names such as `leopardwm-daemon`.
- **Resizing or cycling the width of another column in the same row now keeps a maximized column maximized** instead of restoring it, matching mouse resize behavior. Toggling maximize on it later still restores its original width. (#286)

## 0.5.1

### Features

- **The strip overview now respects `background_opacity`.** Values from 0 to 255 tint over the desktop wallpaper, with workspace labels on opaque `backdrop_color` pills. The strip stays opaque by default and in high-contrast mode. Thanks to @vkravets for the contribution. (#279)
- **A window rule can now make a window smaller than its app allows.** Set `ignore_min_size = true` on a rule, or turn on **Ignore minimum size** in that rule's options in Settings, and tiled windows such as Discord fit their column instead of overflowing it. Parts of some apps may be cut off. Off by default. (#261)

### Fixes

- **Modifier-dragging a slow window now catches up to where you stopped the pointer** instead of staying behind until you move the mouse again or release it.
- **Settings now flags invalid Drag modifier values with an inline message instead of silently turning the feature off**, keeping the last valid modifier active while other settings still save.
- **Moving between windows or workspaces in the strip overview no longer makes the dimming flicker for a moment.**

## 0.5.0

### Features

- **Overview now has a strip layout.** Choose **Overview layout** in Settings or set `layout = "strip"` under `[overview]` to zoom the desktop out on the focused monitor with workspaces stacked vertically at their own scroll positions (`skip_empty_workspaces` leaves out empty ones). Arrow keys, focus bindings, digits, and the wheel move real focus right away so Enter and Esc both close where you are; Shift+wheel or horizontal scrolling moves between columns, and `move_window_up` / `move_window_down` take you along. `zoom` and `backdrop_color` configure the strip; `render`, `background_opacity`, and `all_monitors` apply to the grid layout only. Everything outside the active view is dimmed with `backdrop_color`, except in high-contrast mode. When there's room, the strip shows each workspace's number (and configured name) above its top-left corner and emphasizes the current one. Thanks to @ShawnChiu for the contribution. (#264, #267)
- **Overview can now open on every monitor at once.** Set `all_monitors = true` under `[overview]`, and each monitor shows its own workspaces. Keyboard input goes to one monitor at a time, and closing Overview on any monitor closes it on all of them. Off by default. Thanks to @bberka for the contribution. (#236)
- **You can now drag a window from anywhere inside it while holding a modifier.** Set `drag_modifier` under `[behavior]`, for example `Win` or `Alt+Shift`, or fill in **Drag modifier** in Settings. Left and right names such as `RWin` work too, and `Alt` means the left Alt key. A click without movement leaves the layout as it was. Off by default. Thanks to @bberka for the contribution. (#233)
- **Columns can now be sized automatically by active column count per row.** Set `auto_column_width = true` and `auto_column_widths` under `[layout]` (defaults to `[1.0, 0.5, 0.3333333333333333]`). Manually resized columns preserve their row until **Ctrl+Alt+0** (`lwm equalize-widths`) resets it, and when `single_column_full_width = true` is also enabled, a lone active column fills without overwriting its stored width. Thanks to @vkravets for the contribution. (#257)

### Fixes

- **With `mouse_follows_focus` enabled, the pointer now follows the focused tiled window** after column/window moves, expels, and moves to adjacent rows. (#272)

## 0.4.7

### Features

- **You can now cycle focus through your monitors.** Bind `focus_monitor_next` under `[hotkeys]` or run `lwm focus-monitor next` to move left to right, then top to bottom, wrapping back to the first monitor. No default shortcut is assigned. (#268)
- **Focus left and right can now wrap around.** Set `focus_wrap = true` under `[behavior]`, or turn on **Wrap horizontal focus** in Settings, to go from the last column to the first and back. Floating windows wrap among themselves. If `focus_crosses_monitors` is also on, focus from a tiled column goes to a neighboring monitor first. Off by default. (#263)
- **Hotkeys in the config file can now name the left or right modifier key.** Use `LCtrl`, `RCtrl`, `LAlt`, `RAlt`, `LShift`, `RShift`, `LWin` or `RWin` under `[hotkeys]`, for example `RAlt+H`. Existing hotkeys work as before. If a general and a one-sided hotkey match the same keys, the one-sided one wins. (#135)
- **A single tiled column can fill its row.** Set `single_column_full_width = true` under `[layout]` to enable it. Off by default. (#254)
- **Added `config.schema.json` for opt-in editor validation and autocomplete of `config.toml`.** (#262)

### Improvements

- **The focus border is now drawn faster** when focus moves to a window of a different size.

### Fixes

- **A frozen app no longer stalls LeopardWM** when you switch workspaces, change focus, open or move windows, use the scratchpad, or quit. Other windows and commands keep working, and the app's window catches up when it responds. If you focused the frozen app, it gets the focus once it responds, unless you've moved on. Quitting also brings back windows that were still off-screen, even when their app is frozen.
- **With `mouse_follows_focus` enabled, the pointer now moves to the focused window's final position** after a workspace switch or a horizontal scroll, instead of the top-left corner of the screen. (#265)
- **Windows in a stacked column no longer keep taking more height from neighboring windows on every layout pass.** (#212)
- **Focus follows mouse no longer closes Windows popups such as Open with, Start, Search and Quick Settings** when the pointer moves over another window or an empty monitor. Thanks to @bberka for the report and the fix. (#270, #271)
- **Tab strips now stay visible above background full-screen windows.** Each tab strip now sits just above its column instead of always jumping to the front, so a floating window in front of a column now also covers its tabs.
- **The active window in a tabbed column now stays visible in very short rows.** When a row is too short for the strip and a matching active tab, the strip hides and returns once the row is tall enough. At fractional display scaling, the strip also stays inside its row.
- **The highlight now follows the dragged column more reliably during a tiled drag.** It slides from a merge preview to a reorder instead of jumping, and it stays on the dragged column when a neighboring window closes or is minimized.
- **The watchdog now starts and supervises the daemon even when its log folder or a log file is redirected or cannot be opened.** Redirected paths are still refused, and working log files keep recording.

## 0.4.6

### Fixes

- **When you drag a column to reorder it within a row, the highlight now slides and lands with the focus border** instead of jumping ahead.
- **Neighboring windows now slide behind the window you’re dragging** during a same-row reorder. A thumbnail no longer covers the dragged window or leaves a duplicate at the old position.
- **Tiled drops within a row now respect the final Shift state** even if you press or release Shift after the last pointer movement.
- **Focus follows mouse now retries a hover** if the pointer entered a new window just before LeopardWM started managing it.
- **A hotkey pressed just before a config reload no longer runs the newly assigned action.** LeopardWM discards the queued press. The reload hotkey now applies changed bindings immediately.
- **After a daemon crash, an unresponsive app no longer blocks recovery of other hidden windows.** The watchdog waits only a few seconds for recovery and won’t restart the daemon while recovery may still be running. An unresponsive app’s window may stay hidden. Thanks to @bberka for the report. (#250)
- **Emergency recovery now retries restoring the maximize button on slow windows** even when other apps are unresponsive.
- **Emergency recovery rechecks each window’s identity before moving it.** This protects a different window that Windows assigned the same handle after the original closed.
- **Starting LeopardWM a second time no longer removes always-on-top from the running instance’s floating windows.**
- **Quitting LeopardWM now preserves the border colors set by apps.**
- **Columns moved from a disconnected monitor no longer scale twice** when the destination becomes primary and changes size or display scaling. They use the new primary monitor’s default column width.
- **A temporarily ignored window can now return to tiling on a replacement monitor without being moved away on a later reconnect.** LeopardWM distinguishes monitors even when Windows reuses a display name.
- **Updated `cookie` to 0.18.3** to address GHSA-8wcq-xq25-7fhm.

### Improvements

- **The startup summary now reports motion and power status separately.** `lwm doctor` shows whether motion is full or reduced, the Windows animation setting last applied by the daemon, whether the system is on battery or in power saver mode, and the Reduce motion on battery preference.
- **Origin drift warnings in diagnostic logs and `lwm record` now show requested and measured outer window bounds.** They also show the frame insets used for placement and those derived from the result.
- **Settings now explains the difference between two window rules.** Max width filters windows by their current outer width in whole logical pixels. Column width requests an initial width for a new tiled column as a fraction of the viewport (0.35 means 35%).

## 0.4.5

### Fixes

- **Selecting an off-screen window in Overview with Enter or a click keeps the horizontal scroll moving toward that window instead of returning to the previous column.** If you switch apps during the scroll, Overview leaves focus there. Pausing tiling releases its temporary focus. (#256)
- **With focus follows mouse on, when hovering moves focus to a different window on the active workspace or to another monitor, including an empty one, during a workspace slide, the previously focused sticky window no longer reclaims focus when the slide ends.**
- **Switching to a new window's rule-assigned workspace no longer shifts a lone right-aligned column when the new window fits beside it.**
- **Window-operation diagnostics now count LeopardWM's own layered-window paints and overview backdrop accent calls.**
- **Workspace subscribers are now notified when a workspace switch commits but applying its layout fails.**
- **Moving a fullscreen tiled window up or down across a workspace edge while following it no longer exits fullscreen in a separate layout before the workspace switch.**
- **Following a window to another workspace now slides the remaining windows out from their current animated positions.**
- **Moving a dragged tiled window to another workspace during its floating preview now moves that window instead of a neighbor.** Workspace moves are ignored while another monitor has focus. Commands to move the window up or down are ignored throughout the preview.
- **Focusing or moving a window left or right between monitors now selects the monitor in that direction, including in stacked layouts.**
- **Pressing or releasing Shift during a tiled drag now updates the preview and drop behavior.**
- **Focus follows mouse now retries a previously ineligible window after it becomes eligible, without requiring the pointer to leave it.**
- **CLI row focus, window moves between workspaces or monitors, and scratchpad commands now request foreground permission for the daemon when they may change focus.** Windows may still deny the request.
- **Disabled resize shortcuts stay disabled after upgrading or saving Settings.**
- **Window and column hotkeys and gestures no longer act on a previously selected window after focus moves elsewhere.**
- **Overview and workspace operations no longer wait directly for snapshot capture.** (#240)
- **Extreme gap values no longer overflow layout calculations.** Thanks to @bberka for the report. (#247)
- **Power source and power saver notifications are now unregistered when the system-event window is recreated on reload.** (#244)
- **Window rule column widths now account for gaps the same way as width presets.** (#253)
- **NaN and infinite width and height presets are ignored, so stacked windows no longer collapse.** (#246)
- **The first hotkey press after a config reload, and the first hover after turning focus follows mouse back on, are no longer missed when the previous input hook stops slowly.** (#242)

## 0.4.4

### Features

- **Set the overview backdrop tint with `[overview] background_opacity`, from 0 (least tint) to 255 (most tint).** Leaving it out keeps the current look. Reopen the overview after a config reload to apply a change. Thanks to @vkravets for the contribution. (#207)
- **Open matching windows on a specific monitor with the `open_on_monitor` window rule option.** Use `"primary"` or a device name such as `"DISPLAY1"`. If no monitor matches, the window opens as it normally would. Thanks to @bberka for the contribution. (#216)
- **Switch to a window rule's workspace when a new window opens there.** Set `[behavior] switch_to_rule_workspace = true` or use `switch_to_workspace` on an individual rule to override the global default. Thanks to @bberka for the contribution. (#230)
- **Open new windows on the monitor under the mouse pointer with `[behavior] new_window_monitor = "cursor"`.** If the cursor position is unavailable or outside all monitors, the focused monitor is used instead. Thanks to @bberka for the contribution. (#225)
- **Keep partially visible unfocused columns from spilling onto a neighboring monitor with `[layout] fit_unfocused`.** They shrink to the visible part of the screen and return to full width when focused. A column keeps its full width when less than 100 px of it is visible, or less than the app's minimum width. Thanks to @bberka for the contribution. (#211)
- **Choose a different width preset for new columns on non-primary monitors with `[layout] secondary_default_width_preset`.** Existing columns keep their width. Thanks to @bberka for the contribution. (#214)
- **Keep hover from focusing a shrunk column with `[behavior] focus_follows_mouse_skip_shrunk`.** With `fit_unfocused` enabled, click the column to focus it instead. Thanks to @bberka for the contribution. (#228)

### Improvements

- **New tiled windows open to the left of a lone right-aligned column, keeping that column in place.** Thanks to @Daiivy for the request. (#175)
- **A tabbed column now follows a sticky window as one group, so the tabs stay together when you switch workspaces.** Thanks to @vincentjgoh for the report. (#208)
- **LeopardWM now sends fewer unnecessary window operations to other apps.** It also avoids redundant updates to its own interface.
- **`lwm doctor` now reports window operations sent to other apps since LeopardWM started and the busiest call sites.** Diagnostic snapshots show foreign primary operations and total foreign calls. Both reports show the per-minute rate for foreign primary operations.

### Fixes

- **Sticky windows now follow workspace switches caused by Alt+Tab or other focus changes, and stay minimized if they were minimized.** Choosing a tab or using a focus command during the workspace slide no longer restores focus to the previous sticky window.
- **A window that lands a few pixels taller than requested, such as Task Manager or Control Panel, no longer grows taller on every layout pass when it is alone in its column.** Thanks to @bberka for the report. (#212)
- **Changing the layout during a workspace slide no longer leaves windows from the previous workspace visible.** They finish sliding out and are hidden as usual.
- **LeopardWM now releases the taskbar COM object before COM shuts down when taskbar setup fails.**
- **The overview now always opens with the focused window selected, instead of the window selected when it last closed.** Thanks to @1214469 for the report. (#197)
- **With focus follows mouse on, hovering a window no longer pulls focus away from its open dialog.** Thanks to @bberka for the contribution. (#232)
- **Moving a window to another workspace with `[behavior] follow_window_to_workspace = true` no longer flashes the desktop before the workspace slides.** Thanks to @bberka for the contribution. (#226)
- **With focus follows mouse on, moving the pointer onto the desktop of a monitor with no windows now focuses that monitor, so workspace commands and the overview act on the monitor under the pointer.** Thanks to @bberka for the contribution. (#235)

## 0.4.3

### Features

- **Switch back to the last active workspace on each monitor**, using Ctrl+Alt+backtick or `lwm workspace-last`. The default uses `VK_OEM_3`, whose physical key can differ on non-US keyboard layouts. Thanks to @arthur-ermolaev for the request. (#199)

### Improvements

- **Right-clicking while dragging a tiled window now floats it at the same size as the float hotkey.** Thanks to @gczark for the request. (#193)

### Fixes

- **Reopening the overview right as it finishes closing no longer leaves it blank or hides it.**
- **Resize, Set Column Width and the width cycle on one column now restore another maximized column to its earlier width.**
- **With Keep floating windows above tiled windows (`floating_above_tiled`) on, floating windows now sit in the always-on-top layer, so a click or Alt+Tab to a tiled window no longer covers them, even for a frame.** They leave that layer during fullscreen and the overview, and LeopardWM takes them out of it when it pauses, quits or recovers.
- **With Keep floating windows above tiled windows (`floating_above_tiled`) on, floating windows stay above tiled windows during overlapping layout animations.** Thanks to @gczark for the report. (#201)
- **Maximize Column on a second column now moves the maximize to it in one press; it no longer only restores the first column.** Thanks to @coderforfuture for the report. (#200)
- **The content of Chromium and Electron windows, such as Edge, VS Code, Slack and Spotify, no longer stays shifted sideways after an animated move.** The content could slide over and leave a blank band while clicks still landed in the original place. LeopardWM now puts the content back once the window lands. Thanks to @rwreast for the report. (#196)

## 0.4.2

### Fixes

- **Right-clicking while dragging a tiled window now resizes the other windows to preview the floating drop.** Hovering the original column also restores the other windows' layout. Thanks to @gczark for the report. (#193)
- **Drag cancellation preserves focus changes, and windows minimized during a drag no longer take focus when tiled.**
- **Stack heights stay unchanged when a drag preview leaves a column or a dragged window returns to its own stack.**
- **A monitor or work-area change cancels a detached drag and returns the window to its stack; hiding or closing it mid-drag cleans up like a normal departure.**
- **A layout saved while a window is being dragged out of its stack keeps that window in its place.**
- **Minimized floating windows no longer get skipped when they return to a workspace after being removed.**
- **Restoring the maximize button no longer touches a different window that reused a closed window's handle.**
- **Readmitted windows still return to a disconnected monitor when Windows renames their current display.**
- **Readmitted windows keep their saved monitor layout when a display gains an identity before being renamed.**
- **Disconnected-monitor layouts survive running version 0.4.0 in between.**

### Documentation

- **The README explains how to avoid columns briefly appearing on a neighboring monitor while park mode scrolls:** arrange side-by-side monitors diagonally and remap the mouse. Thanks to @gazpachoking for the tip and @Yaghimaru for confirming it. (#191)

## 0.4.1

### Features

- **Right-click while dragging to tile a floating window.** Drop it where the hint points; the hint now updates as soon as you right-click. Right-click again to cancel, whether dragging a floating or tiled window. Thanks to @gczark for the request. (#193)

### Fixes

- **Returning monitors get their windows back even when Windows gives them a new display name.**
- **Opening a window on a floating-only workspace or dismissing a launcher on an empty workspace no longer jumps back to the previous workspace.** Thanks to @Daiivy for the report. (#179)
- **Pausing tiling now releases windows cloaked for a smooth app animation.** Before, a window whose landing could not be confirmed, or one caught by a layout change made while tiling was paused, stayed cloaked until tiling resumed.
- **Closing a stashed scratchpad window no longer brings it back as a tiled window on the next stash.**
- **Saving Settings no longer drops a hotkey when one shortcut is bound under two spellings.** Untouched bindings retain their original config keys and commands.
- **App windows built on the standard dialog class now open floating and appear in the overview.** This applies to ownerless windows on the taskbar; real dialogs remain unmanaged. Thanks to @gczark for the report. (#192)
- **Maximized windows now scroll with the strip.** Focusing another column restores a maximized tiled window to its column instead of leaving it on top. Thanks to @gczark for the report. (#194)
- **Returning monitors no longer pull back scratchpad windows summoned or released on another monitor, or windows moved to another monitor while ignored and then readmitted.**
- **Aligning a column right now reaches the right edge with Center past edges on.** Before, the first column stopped centered; aligning the last column left had the same limit. Thanks to @Daiivy for the report. (#175)
- **Settings no longer overwrites changes made while it opens.** Configuration reloads and tray quick toggles now reach the opening window before its next save.
- **LeopardWM now starts without the Microsoft Visual C++ Redistributable.**
- **`lwm` now prints help when run without arguments.** It exits successfully instead of reporting a usage error.
- **Scrolling between columns now animates in park mode on multi-monitor setups.** Columns are parked when the layout settles.
- **Saving the config no longer reorders `[hotkeys]` bindings.** Bindings are now written in a stable, sorted order, so an unchanged config saves identically.

## 0.4.0

### Features

- **Keep the PC and display awake.** Turn on Keep Awake in the tray or Settings, or set `[behavior] keep_awake = true`, to stop Windows from sleeping or turning off the display while LeopardWM runs.
- **Record a problem from the CLI.** `lwm record start` captures debug logs separately under `%LOCALAPPDATA%\leopardwm\recordings\` without changing the normal log level. Stop with `lwm record stop`; recording also stops after ten minutes by default or when the daemon exits.
- **Report issues from Settings.** Use Settings → Report an Issue to open GitHub with your text filled in and create a redacted diagnostic snapshot. The snapshot stays on your computer until you attach it; review it first. Nothing is posted until you post the issue yourself.
- **Troubleshoot from Settings.** Review current health problems, create redacted diagnostic snapshots, and find saved diagnostics in the new Troubleshooting section.
- **Hold a key to move the mouse without changing focus.** With focus follows mouse on, set `[behavior] focus_lock_modifier` (for example `"Alt"`) or choose it in Settings; while it's held, moving over other windows doesn't focus them.
- **Cross monitors at horizontal strip edges.** Enable `focus_crosses_monitors` or `move_crosses_monitors` under `[behavior]` or in Settings to focus the neighboring monitor or move the focused column there.
- **Center columns until the row fills.** Set `[layout] center_columns = "fit"` or choose Until full under Settings → Layout → Center columns to center each row's active columns while they fit. The tray's Center Columns submenu also offers these settings. `"single"` keeps the previous single-column behavior, and the legacy `center_single_column` key still works.
- **Turn off modifier-wheel navigation.** Clear the scroll modifier in Settings or set `[hotkeys] scroll_modifier = "none"`; other wheel gestures remain available. Thanks to @gczark for the request. (#185)
- **Floating windows now appear in the overview.** They sit in a group at the start of each workspace row, where they can be activated, closed and moved like tiled windows. Thanks to @gczark for the request. (#184)
- **Keep off-screen columns from overlapping neighboring monitors.** Set `[layout] offscreen_mode = "park"` to opt in; the default remains `"bleed"`. Thanks to @doutorferr0 for the suggestion. (#181, #106)
- **Right-click while dragging to float a window.** While dragging a tiled window by its title bar, press the right mouse button to drop it as a floating window where you release it. The click doesn't reach the app. Thanks to @gczark for the idea. (#183)
- **Choose which drag gesture reorders columns.** Set `plain_drag_action` to `reorder` in Settings or `[behavior]` to make plain drag reorder and Shift+drag merge. (#154)
- **Resize tiled windows freely with the mouse.** Choose free mouse resize in Settings or the layout config instead of snapping to presets. (#141)
- **Yasb's stock GlazeWM workspaces widget can now connect to LeopardWM.** Enable GlazeWM compatibility in Settings or the config to use the local workspace endpoint. (#170)
- **Choose where floating windows open.** `action = "float"` window rules accept `x` and `y` in logical pixels from the top-left of the monitor's work area and keep the window on screen. Thanks to @ShawnChiu for the design. (#166)
- **Align the focused column to the left or right edge.** `align_column_left` and `align_column_right` scroll the strip so the focused column sits against that edge of the screen, or move a focused floating window to that edge. They are unbound by default; bind them in Settings or `[hotkeys]`. Thanks to @Daiivy for the request. (#175)
- **Nudge windows in small steps.** `nudge_left` and `nudge_right` move a focused floating window by `move_step`, or shift the strip by that amount when a tiled window has focus. Bind them to the modifier and mouse wheel under `[gestures]` or to keys. (#142)
- **Move and size floating windows from the keyboard.** Move, width, height preset and center commands now act on focused floating windows. `move_step` controls movement in logical pixels and defaults to 50. Thanks to @ShawnChiu for the design. (#166)
- **Switch focus between floating and tiled windows.** Use `focus_floating`, `focus_tiling`, or `switch_focus_floating_tiling` to move between layers on the current workspace. Thanks to @ShawnChiu for the design. (#166)
- **Set a window floating or tiled directly.** The `float` and `tile` commands leave the focused window in the requested state, making them useful in scripts. Thanks to @ShawnChiu for the design. (#166)
- **Workspaces can now use up to four independently scrolling rows.** Rows are off by default; opt in under `[layout.rows]` or per workspace, and use Settings to configure splits, gaps, and row rules. Row focus commands are unbound by default; bind them in Settings or `[hotkeys]`. Move windows with row commands or cross-row drag, and assign tiled windows with a window rule `row`. Contributed by @azumafuji. (#150)
- **Follow windows moved to another workspace.** Enable `follow_window_to_workspace` in behavior settings to switch to the destination and keep the moved window focused. (#174)
- **Workspace edge navigation can now stop at the ends instead of wrapping.** Set `workspace_edge_wrap` to `clamp` to keep vertical focus and moves within workspaces 1 through 9. (#155)
- **Customize focus borders per app.** Window rules can hide the focus border or choose a color for matching windows. (#156)
- **Focus commands now move between floating windows.** While a floating window has focus, the `focus_*` commands pick another floating window on the same workspace instead of doing nothing: the directional commands go to the nearest window in that direction, and `focus_start`, `focus_end`, `focus_next` and `focus_prev` follow the windows' left edges. With `workspace_edge_wrap` on, `focus_up` and `focus_down` switch workspace when no floating window lies in that direction. Contributed by @ShawnChiu. (#166, #173)

### Improvements

- **Collect a redacted diagnostic snapshot for bug reports.** Run `lwm collect-logs` to write a text file with configuration, health, layout structure and recent logs. Workspace names are masked, and paths outside your user folder are reduced to file names. The snapshot reports rejected configuration and recovered settings; while the daemon is running, repeated requests within a few seconds reuse the last snapshot. Private log values are quoted for redaction, and older, unmarked log entries are omitted.
- **Unknown configuration keys are now reported.** Check the daemon log or run `lwm doctor` to find misspelled or unrecognized settings.
- **Fixed-size windows with a title bar and minimize button now open floating.** Windows without a resize frame or maximize button keep their own size and position; set `[behavior] fixed_size_windows = "tile"` to tile them by default, or use a per-app `action = "tile"` rule to keep one tiled.
- **Settings groups hotkeys by category.** Monitor and LeopardWM start collapsed. Thanks to @gczark for the suggestion. (#182)
- **Workspace snapshots now report rows.** When a workspace uses more than one row, `lwm query workspaces` and `workspace_state` subscribers see its row count and each tiled window's row, so bars can group windows by row. Thanks to @azumafuji for the original proposal. (#150)
- **The CLI now has a complete command reference and a refreshed bar integration guide.**

### Fixes

- **Settings no longer saves old values after a configuration reload, an outdated GlazeWM port, or a row split that failed to save.**
- **Disconnected monitors regain their windows and layouts after LeopardWM restarts while you stay signed in.** Windows closed or moved to another monitor while the display was away stay where they belong.
- **Administrator diagnostics no longer write through redirected folders or files.** Logs, diagnostic snapshots, and recordings refuse unsafe paths instead.
- **Winget release manifests now check that both installer architectures and download links match the release.**
- **Settings preserves the update-check opt-out when saving.**
- **Incomplete row splits no longer change the layout while editing.**
- **Report an Issue now localizes Windows build labels.**
- **Report an Issue now limits the GitHub title to 256 characters.** If shortened, the full draft is copied to the clipboard when available.
- **Tray quick toggles now refresh Settings health after saving.**
- **The GlazeWM compatibility endpoint retries an unchanged configuration after a port conflict clears.**
- **Single-row window queries no longer show a redundant row number.**
- **Dragging a maximized column to another row, workspace, or monitor now restores its width from before the maximize.** Dragging a window out of a maximized column does the same.
- **Selecting a window in Overview now always brings it into view.** An off-screen tiled window scrolls into view and is shown even when another window is fullscreen. Sticky floating windows leave fullscreen unchanged.
- **Settings dropdowns now support keyboard navigation and screen readers.** Accent buttons and selected options are also easier to read in dark and high contrast modes.
- **Invalid or outdated settings can now fall back to defaults without resetting the entire configuration.** When LeopardWM can identify the affected settings, it loads the rest and preserves the original as `config.toml.corrupt` before saving (or `config.toml.corrupt.1` if needed); saving is blocked if neither copy can be kept. Saving a single-link `config.toml` replaces the file, so custom ACLs, file attributes, and alternate data streams are not kept; hard-linked configs are written in place so the links stay.
- **Settings no longer undoes quick-toggle changes made from the tray while Settings is open.**
- **Turning off Center columns now slides automatically centered rows back into position, even when centering past the screen edges is enabled.** With reduced motion, rows snap into place.
- **Hotkeys no longer stop working after hours of use because failed batched window moves leak positioning handles.** Thanks to @doutorferr0 for the report and measurements. (#180)
- **Store apps such as Calculator and Settings are now managed as soon as they open.** Previously they could stay unmanaged until minimized and restored.
- **Daemon and watchdog logs now normally stay around 20 MB each, with one previous file kept.** If another process prevents rollover, the current log can grow until rollover succeeds. On first start, an existing oversized log moves to its `.old.log` file when possible and is replaced at the next successful rollover.
- **LeopardWM no longer accumulates stale frame refresh records for off-screen windows that have closed.**
- **Closing the last window on a workspace no longer sends you back to another workspace when Windows activates a parked window there.** Thanks to @Daiivy for the report. (#179)
- **Audacity's import progress window now floats by default, so it no longer pulls the strip back to it while an import runs.** Thanks to @KeronCyst for the report. (#176)
- **Resizing a floating window below the size its app allows now keeps LeopardWM's stored size in step with the actual window.**
- **Floating a tiled window, stashing it to the scratchpad, or moving it out with a window rule or Edit Config no longer leaves the strip scrolled past its last column.**
- **Dragging a tiled window to another monitor or workspace no longer leaves the strip it left scrolled past its last column.** Contributed by @azumafuji. (#150)
- **The tiled window resize preview now shows where the window lands when the strip scrolls on release.**
- **Resizing a maximized column with the mouse now unmaximizes it at the snapped preset width.** The next maximize toggle maximizes it again.
- **Chromium-based apps such as Edge, Chrome, and Beeper no longer lose their window frame when LeopardWM changes their style while they are off-screen.** This can happen during pause, resume, configuration reload, or quit.
- **Following a window to another workspace now keeps it visible and focused even when the destination has a fullscreen window or a shown scratchpad.**
- **A sticky floating window moved to another workspace or monitor now stays above a fullscreen window there.** Previously it could hide behind fullscreen until the next workspace switch.
- **Maximized columns remain restorable when their first window closes or moves out.** The next window carries the maximize state, and a window expelled from a maximized column gets the column's pre-maximize width. Contributed by @azumafuji. (#150)
- **A dragged window returns to its original place in a stacked column when its drop is cancelled or has no target.** This also applies when switching workspaces during the drag.
- **Shortcuts recorded in Settings with punctuation keys now fire on the key you pressed on non-US layouts such as Dvorak.** Settings saves the key Windows reports, so the shortcut matches it on any keyboard layout.
- **Downgrade note.** Back up `config.toml` before installing 0.3.5. It cannot read `workspace_edge_wrap = "clamp"` and may reset all settings; single-column centering also falls back to the 0.3.5 default because 0.4.0 no longer saves `center_single_column`.

## 0.3.5

### Fixes

- **Commands no longer act on the tiled window behind a focused floating window.** While a floating window has focus, closing, fullscreen, resizing, scratchpad stash and `lwm query focused` now act on the floating window, and column, focus and move commands leave the tiled windows alone. Contributed by @ShawnChiu. (#162, #163)
- **Shortcuts sent by key remappers such as kanata now work while the remapped key is still held.** LeopardWM now tracks physical and injected key presses separately. (#164)
- **Updating no longer replaces a shortcut you assigned to a key that a default shortcut also uses.** Default shortcuts are skipped when you already use the same key combination, even if it is spelled differently in your configuration.
- **The focus border of a floating window moved to a monitor with a different display scale now uses that monitor's scale.** Its width and rounded corners no longer keep the scale of the monitor where the window started.
- **A dragged window no longer drops out of tiling when Windows briefly fails to report it at the drop.**
- **A damaged or hand-edited workspace state file no longer makes startup create an excessive number of workspaces or hang.** Saved workspace indices are limited to the supported nine workspaces.

## 0.3.4

### Features

- **LeopardWM now ships native ARM64 builds.** Each release includes `LeopardWM-x.y.z-arm64-windows.zip` and `LeopardWM-x.y.z-arm64.msi` for Windows on ARM devices. Contributed by @azumafuji. (#131, #149)

### Improvements

- **The overview now centers each workspace row on the screen.** Rows with only a few windows no longer sit against the left edge.

### Fixes

- **Moving a window to another monitor no longer leaves the monitor it left scrolled past its remaining windows.** That monitor now scrolls back so its remaining windows stay in view. (#160)
- **Shortcuts can now use the `;`, `'`, `/`, `\` and `` ` `` keys.** The Settings shortcut recorder now records these keys too. (#145)
- **Clicking a status-bar workspace button, such as the Yasb recipe, now stays on an empty workspace instead of flashing back.** The `lwm` command now lets LeopardWM take focus from the command's own console window, so focus cannot return to a window on the previous workspace when the console closes. This needs this version's `lwm`; a status bar running an older `lwm` still flashes back.
- **The focus border's rounded corners now line up with the window's corners on displays scaled above 100%.** The corner radius now follows the monitor's display scale, as the border width already did. Contributed by @ShawnChiu. (#157)

## 0.3.3

### Fixes

- **LeopardWM no longer crashes when resizing a window's height in a column with 20 or more windows.**
- **Alt shortcuts no longer count as an extra key press when LeopardWM decides whether to undo an app's startup maximize.** The unused key LeopardWM taps to keep the menu bar inactive is now ignored; key presses sent by other programs, such as AutoHotkey or on-screen keyboards, still count.
- **Windows that ignore queued moves are now detected even after LeopardWM has been moving them for more than ten seconds.** They now slide with the other windows instead of jumping into place when the scroll ends.
- **An app's maximize button now returns when the app responds again after stalling during LeopardWM shutdown.** If the app stops answering after its window style is restored, LeopardWM queues the frame refresh instead of leaving it unfinished.
- **Quitting LeopardWM now brings other windows back on screen even if one app stalls during its recovery move.** Emergency recovery waits briefly for each move instead of letting one blocked app leave the remaining windows off screen.
- **`lwm move --help` and `lwm doctor windows --help` now describe every option.** `move` mentions moving a column to either end of the strip, and `--delay` says it also waits before `--watch` starts.

## 0.3.2

### Fixes

- **Quitting or restarting LeopardWM no longer takes about 5 extra seconds.**
- **Firefox reopened after closing maximized now settles into its tile with its startup placeholder enabled.** Releasing the launch key or moving the mouse no longer stops LeopardWM from undoing Firefox's startup maximize, so users no longer need to turn off `browser.startup.preXulSkeletonUI`. (#104)
- **Workspace scrolling is smoother and more even in both directions.** Slow-redrawing apps such as Zen Browser now slide in step with other windows instead of trailing behind and jumping into place. Tab bars, the focus border and the tray no longer hold up each animation frame, and each frame waits briefly for windows that apply moves slowly.
- **Shortcuts that use Alt without Ctrl, such as Alt+J, no longer leave the focused app's menu bar active after they fire.** LeopardWM now taps an unused key before Alt is released, the same way it already taps Ctrl to keep Win shortcuts from opening Start. (#145)
- **Windows whose apps never apply queued moves, such as Wargaming Game Center, no longer stay out of their tiles after windows scroll or resize.** LeopardWM now re-checks them and moves them back into their tiles within about a second.
- **These windows now slide with the other windows during scrolls instead of jumping into place afterwards.** The daemon log now names each window LeopardWM starts moving this way.
- **A window on another workspace that moves itself back on screen, such as Zen Browser, is now moved off screen again.** Previously it stayed visible over the current workspace until you switched workspaces.
- **Consuming a window into the focused column (Ctrl+Alt+, and Ctrl+Alt+.) no longer pulls in a minimized window.** It now takes the nearest non-minimized window and leaves minimized windows where they are.
- **Apps launched on an empty workspace, and launchers dismissed there, keep you on that workspace again, and the empty workspace no longer adds a blank Alt+Tab entry.** The 0.3.1 change meant to hide LeopardWM's invisible focus window from Alt+Tab didn't hide it, and it made Windows skip that window when choosing the next window to activate. (#136)
- **Moving columns (Ctrl+Alt+Shift+H and Ctrl+Alt+Shift+L) or windows (Ctrl+Alt+[ and Ctrl+Alt+]) no longer appears stuck behind minimized windows.** These moves now skip columns containing only minimized windows and use the nearest visible neighbour.
- **Moving a window up or down (Ctrl+Alt+Shift+K and Ctrl+Alt+Shift+J) on a workspace with no tiled windows no longer crashes LeopardWM.** A tabbed column also now shows the focused tab after a window or column is removed from it. (#147)

## 0.3.1

### Fixes

- **Saving Settings no longer drops extra shortcuts bound to the same command.** Each configured shortcut now has its own row.
- **Settings now uses a native-speaker-reviewed Simplified Chinese translation, including hotkey and gesture command names.** Contributed by @bd-dxg. (#98, #143)
- **Scrolling a window off-screen toward a neighbouring monitor no longer triggers a redundant layout update after the animation.**
- **Scrolling a window into view from the side of a neighbouring monitor no longer drops the animation frame rate.** The focus border is now trimmed at the monitor edge when the scroll lands instead of on every frame.
- **The tab bar now shows the configured colours.** Red and blue were swapped in the tab bar background, active tab and tab icons. (#140)
- **Empty workspaces no longer leave a blank entry in Alt+Tab.** LeopardWM's invisible focus window, which keeps new apps on the empty workspace, is now hidden from Alt+Tab. (#136)
- **Settings now offers all supported gesture commands.** Next and previous window focus and 100 px viewport scrolling are available in the gesture menus, including the default modifier-plus-wheel bindings. (#142)
- **Turning gestures on or off now takes effect without restarting.** Settings saves and config reloads install or stop gesture detection immediately. Changing native three-finger swipe detection still requires a restart. (#142)
- **The update check now uses rustls 0.23.45.** It fixes a TLS 1.3 handshake validation issue ([GHSA-2mjx-qc3c-rqvc](https://github.com/rustls/rustls/security/advisories/GHSA-2mjx-qc3c-rqvc)).

## 0.3.0

### Features

- **Window rules can now target small helper windows separately from an app's main window.** Set optional `match_max_width` and `match_max_height` limits in logical pixels, or edit Max width and Max height in Settings, alongside a class, title, or executable match. Ignored helpers are re-evaluated if they grow or their title changes; managed windows are not dropped for shrinking. Existing defaults are unchanged. (#129)
- **Settings, tray menus, and daemon notifications now support English and Simplified Chinese.** Choose Settings → Appearance → Language or set `language = "zh-CN"` under `[appearance]`; English remains the default, and changes apply without restarting. Adding a language now takes a single locale file; see [Translating LeopardWM](CONTRIBUTING.md#translating-leopardwm) for instructions. The zh-CN translation is a machine draft pending native-speaker review. (#98)
- **Move the selected overview window between workspaces without leaving the overview.** Your configured `move_window_up` / `move_window_down` bindings move it to the previous / next numbered workspace, including empty ones, without switching workspace or taking focus. Selection follows the window; moves stop at 1 and 9, sticky windows stay put, and horizontal move bindings do nothing while the overview is open. (#70)
- **Your directional focus bindings now navigate the workspace overview without closing it.** `focus_left`, `focus_right`, `focus_up`, and `focus_down` follow your configured keys; arrows, Enter, Esc, and mouse controls still work. (#70)
- **Taskbar buttons can now stay visible for windows scrolled out of view on the active workspace.** Set `taskbar_buttons = "hide_inactive_workspaces"` under `[behavior]` or choose Settings → Behavior → Taskbar buttons → Hide inactive workspaces. The default, `"hide_offscreen"`, preserves the existing behavior; `"show_all"` keeps all buttons. The old `hide_offscreen_taskbar_buttons` key keeps working, with the new key taking precedence when both are present. (#105)
- **New windows can now open on the focused monitor's active workspace instead of the monitor where Windows placed them.** Set `new_window_monitor = "focused"` under `[behavior]` or choose Settings → Behavior → New window monitor → Focused monitor; `"opening"` remains the default. This applies only to windows that open while LeopardWM is running, not already-open windows discovered at startup or during reload/rescan. Workspace rules select the workspace index on the chosen monitor; sticky windows keep their existing placement. (#108)
- **Floating windows can now stay above tiled windows without taking focus.** Enable `floating_above_tiled = true` under `[behavior]` or Settings → Behavior → Keep floating windows above tiled windows; it is off by default. Requires `track_focus_changes = true` (the default); restart LeopardWM after changing focus tracking. Turning tracking off stops re-raising on reload. Visible floating and sticky floating windows keep their relative order in the normal Z-order band, never become topmost, and are not re-raised during fullscreen or overview. (#117)
- **Relative workspace navigation can now skip empty workspaces on the same monitor.** Enable `skip_empty_workspaces = true` under `[behavior]` or Settings → Behavior → Skip empty workspaces; it is off by default. Previous/next workspace and edge-wrap vertical focus skip empty slots, counting floating and minimized windows but not sticky windows. Explicit workspace selection and window moves are unchanged. (#70)
- **A documented Yasb configuration shows all nine workspaces on a selected monitor and switches them on click.** The built-in Custom widget polls the existing CLI for active/occupied indicators and workspace-name tooltips; no plugin is required. (#127)
- **One binding each can now cycle through all width or height presets, wrapping at the end.** `cycle_width` and `cycle_height` are unbound by default, with CLI commands `lwm cycle-width` and `lwm cycle-height`. (#70)
- **The only active tiled column can now stay centered when it fits in the viewport.** Enable `center_single_column = true` under `[layout]` or Settings → Layout → Center single column; it is off by default. (#86)
- **Side scroll wheels and other wheel-based swipes can now be turned off without disabling native touchpad swipes.** Set `wheel_swipes = false` under `[gestures]` or turn off Settings → Gestures → Wheel-based swipes; it is on by default. (#107)

### Fixes

- **Reloading the configuration or saving Settings no longer turns windows you floated by hand back into tiled windows.** Rule changes still apply to the windows they affect.
- **Floating windows moved or resized by tools like AutoHotkey now keep their new position and size.** Switching windows or leaving and returning to a workspace no longer restores the old geometry. (#134)
- **Hidden tabs no longer shrink to their app's minimum size when you switch away from their workspace.**
- **File Explorer now gets the same small redraw nudge after sliding that Chrome, Firefox and Windows Terminal get, to address reports of its navigation pane being drawn twice after moving off screen and back.** (#127)
- **Windows that resize themselves right after LeopardWM places them, like Zen Browser's first-run welcome window, now go back to their tile instead of leaving part of the column empty.**
- **Untitled helper windows without a title bar, minimize button or resize border, like Zen Browser's first-run startup window, no longer briefly take a column.** Fullscreen apps and explicit Tile/Float rules are unchanged.
- **Apps that maximize themselves right after opening, such as Zen Browser reopening maximized, now settle into their tile instead of staying maximized.** (#104)
- **Disconnecting or reconnecting a monitor now keeps LeopardWM's focus on the window that actually has it.** Focus no longer points to a different window or none until the next click.
- **Reloading configuration now validates it just like startup.** `lwm reload` and Settings save clamp out-of-range values and log configuration warnings instead of applying unchecked values.
- **Pausing tiling or releasing all windows now restores hidden taskbar buttons.** Resuming re-applies the configured taskbar policy.
- **Showing all taskbar buttons now also applies to background windows and windows leaving fullscreen on an inactive workspace.** Those event paths no longer hide buttons independently of the selected policy.
- **Windows in columns scrolled off the left edge no longer show a sliver on screen when the app resizes itself.** Wider windows stay anchored outside the viewport, and off-screen resizes missed during placement are checked again once placement settles.
- **With `workspace_edge_wrap` on, vertical focus now leaves an empty workspace.** An empty workspace counts as a column edge, so `focus_up` and `focus_down` (including three-finger swipes mapped to them) move to the adjacent workspace instead of doing nothing. Moving windows up or down is unchanged. Contributed by @c3us-dev. (#133)
- **With `track_focus_changes = false`, a window that is maximized when LeopardWM admits it now always waits for its restore to settle before it is tiled.** Whether it waited depended on thread timing.

### Internal

- **Lockfile dependency updates:** thiserror 2.0.21.

## 0.2.13

### Fixes

- **A window that opens maximized is now tiled even when Windows ignores the first non-activating restore.** When that restore leaves the window zoomed, LeopardWM retries it on the window's own thread and waits briefly for the result, instead of leaving the window maximized.
- **Tiling no longer pauses after wake when an app stays unresponsive during a monitor or dock change.** Responsive windows are tiled immediately, while busy apps receive their queued placement once they respond. The daemon log names the windows deferred during display reconciliation. (#122)
- **The daemon log and `lwm doctor` now show the log level.** The startup line in the daemon log names the level the daemon is filtering at, and `lwm doctor` reports the `log_level` set in `config.toml`, so a log that stays quiet at `"warn"` or `"error"` is easy to recognize. The daemon reads the level only at startup, so restart it after changing `log_level`. (#113)

## 0.2.12

### Features

- **Precision Touchpads can opt in to experimental native three-finger swipes.** Off by default. Contributed by @c3us-dev. Opt in with `raw_input = true` under `[gestures]` in `config.toml` or the "Native three-finger swipes" toggle in Settings, then restart LeopardWM. Set Windows three- and four-finger touchpad gestures to Nothing, or Windows will consume the swipe. Wheel-based swipes remain active if Raw Input registration or the device capability check fails at startup. `lwm doctor` and `lwm collect-logs` show whether native swipes are active or why they are inactive. Compatibility varies by device. (#102)

### Fixes

- **Quit from the tray now exits and restores parked windows even when LeopardWM has stopped responding, after a few seconds.** (#128)
- **An app that hides and recreates its window shortly after the PC wakes from sleep returns to its column or tab.** Restoration requires the same process and window class, within about two minutes of resume and 60 seconds of the hide, and never changes another workspace's focus. The daemon log now records suspend and resume. Modern Standby uses the documented suspend/resume notification registration but has not been verified on Modern Standby hardware.
- **Installing the MSI over an existing copy now replaces the watchdog and CLI executables.** They now carry version information like the daemon.
- **Daemon log failures are now visible in `lwm doctor` and `lwm collect-logs`.** Diagnostics show the daemon-reported log path and report when it cannot open or write the log, or has not written to it since it started; log collection identifies the file it reads. The daemon writes one startup line at every log level, so the stale-log check also holds with `log_level = "warn"` or `"error"`. The daemon keeps running if its log cannot be opened. (#113)
- **Windows no longer jump back to an earlier animation position after landing when the app is busy.** Late animation moves stay ordered before the landing endpoint. (#127)
- **Apps that reopen maximized are restored without activation instead of staying maximized over the layout.** Restoration runs off the event loop, so a busy app no longer freezes LeopardWM while it is restored. When the new window takes focus, its column fills the visible viewport; otherwise, it uses its usual width, including any per-app `column_width` setting.
- **Dismissing Start or a launcher keeps the selected empty workspace.** New windows launched there open on that workspace instead of returning focus to a parked window on another workspace.
- **Windows that are minimized by Windows are no longer dropped from the layout.** After a monitor disconnect or a normal minimize, they return in their own column, width, and workspace. Apps that hide to the tray are still removed.
- **Tiling, hotkeys, and tray actions stay responsive when an app stops responding.** Snap-layout changes and maximized-window admission restores are applied once the app responds. Queued snap-layout changes no longer affect a replacement window that reuses a closed managed window's handle.
- **Switching tabs no longer leaves the shown window a few pixels inside its tab strip and border.** When a window's frame insets were measured wrong just before it moved, the landing check re-measures them and places the window again.
- **Minimizing a window no longer switches to a workspace where Windows activates a parked window.** Missed minimize events are also reconciled so minimized windows do not leave empty columns.
- **Restoring a window from the taskbar that was minimized on another workspace no longer bounces back to the current workspace.** The window is not snapped away during its restore animation, and LeopardWM switches to its workspace once and keeps it focused; the restored window no longer drops and slides back in as its workspace appears.
- **Column widths no longer drift when display resolution or scaling changes and then changes back.** Rescaling keeps the original width fraction through rounded intermediate sizes, including for columns split off with expel, while manual width changes become the new sizing basis.
- **Narrowing a column no longer leaves the view scrolled past the end.** After dragging its border, the view scrolls like a keyboard width change so columns that now fit come back into view.
- **Tiling no longer pauses when windows are slow to move after a monitor or dock change.** A first timeout during display reconciliation schedules one retry after the displays settle; its late worker no longer restores windows just before the retry re-tiles them. A retry timeout pauses tiling, while a retry dropped during manual pause restores visibility.
- **Notion Calendar's meeting popup is no longer tiled.** Always-on-top windows with no title bar, no resizable border, and no taskbar-window style are left alone at startup and when they open; normal and always-on-top app windows are still tiled. (#74)

## 0.2.11

### Fixes

- **The focus border no longer appears while an explicit workspace switch is still sliding.** The border hides when the switch starts and appears on the focused window once the slide finishes.
- **A recycled window handle no longer inherits a closed window's place in the layout.**
  Delayed close events for a reused handle retire the old window's membership and cached state, including a stashed scratchpad; a replacement already admitted keeps its own. A delayed hide from an older lifetime does not remove a replacement that Windows reported opening on that handle, including when the replacement is not visible. Temporarily ignored windows are unchanged. A window reusing a closed window's handle is no longer mistaken for that window's quick-closing popup, and does not pull focus onto another window or keep the closed window's column width. When the hidden window is already gone, the hide keeps the lifetime it recorded, so a new popup on the reused handle is tiled instead of suppressed and does not keep the hidden column width. A foreground replacement on the selected workspace is focused again after admission, without moving focus to another window. One parked on another workspace does not keep focus or the border. Emptying the workspace for a replaced lifetime does not bind or swallow a later focus on another workspace.
- **Closing the last window keeps the empty workspace when the replacement HWND is not yet sampled.**
  If Destroyed or Hidden empties the selected workspace while the departing window is still the foreground, the first no-later managed activation on another workspace of that monitor is bound as the close-time replacement and does not switch workspaces. A later tick, a different window after that bind, an explicit workspace switch, and eventless pruning are unchanged.
- **A deliberate activation after an app silently disappears is no longer swallowed.**
  When focus handling discovers that the last window on the selected workspace vanished without an event, the activation is treated as automatic only if that vanished window was the tracked focus; activations strictly newer than the triggering event still follow. Close-to-tray autoactivation keeps the empty workspace. A tracked window that vanishes without any event is detected within about half a second, so a later activation is not mistaken for an automatic one.

## 0.2.10

### Features

- **Complete workspace state over the existing IPC subscription.** Opt in with
  `lwm subscribe --events workspace_state` for coherent, byte-bounded snapshots
  covering every connected monitor, all nine workspace slots, and tiled/floating
  membership. Legacy default subscriptions remain unchanged. `lwm query workspaces`
  returns one snapshot; `lwm workspace N --monitor DEVICE` selects a workspace on
  an explicit monitor. IPC v4 adds this capability after v3 hotkey queries. See
  `agent_docs/ipc-events.md` for schemas and recovery.

- **Session-only ignore for the actual OS foreground window.** `lwm toggle-ignore`
  (and the unbound `toggle_ignore` hotkey catalog action) unmanages the live
  foreground HWND without writing application rules or changing pause state.
  The same command re-admits a previously ignored eligible window onto the
  current monitor's active workspace. Persistent Ignore still wins. Memory is
  session-only and is cleared when the daemon restarts.

### Improvements

- **Release every managed window from the CLI with `lwm release-all-windows`.**
  The command pauses tiling, clears active decoration, restores off-screen windows,
  and cascades tiled and floating memberships without removing them. Use
  `lwm toggle-pause` to resume; recovery failures and live windows that cannot be
  restored, cascaded, or remain maximized leave tiling paused and are reported.
  Release drains older placement work before cascading and orders final positions
  after queued animation frames. A busy worker leaves tiling paused without a
  cascade; explicitly retry the command once the worker finishes. Partial
  off-screen recovery logs its restored-window count.
- **Confirmed, non-skipped ordinary visible landings now log origin drift greater than 2 px at warn level with both rectangles.**
  The warning excludes parked, failed, unreadable, and non-visible landings, drift of 2 px or less, and size-only mismatches. Eligible drift can be diagnosed from a default-level daemon log; placement behavior is unchanged.
- **Opt-in touchpad gesture diagnostic capture writes a bounded dedicated report.**
  `[gestures] diagnostic_capture_secs` (default 0, max 120) is startup-only; `lwm reload` does not start a capture. Restart with `lwm stop` then `lwm run`. The report distinguishes hook delivery, classifier pass/reject, accumulation, timeout, cooldown, recognized events, and daemon binding dispatch, including no-action. Capture can report disabled registration when gestures are disabled, but hook input is recorded only when gestures are enabled and registration succeeds. `lwm collect-logs` includes the full capture file. Default-off does not truncate a previous report; a new capture replaces it.

### Fixes

- **Temporary ignore now distinguishes a recycled live HWND from a destroyed one.**
  A delayed Destroyed event no longer wipes a replacement managed window or a still-ignored lifetime. A dead identity read prunes the session ignore instead of keeping it forever; an injected transient identity failure still stays closed. Production identity reads are `IsWindow` plus `GetPropW` (property handle or NULL) and do not classify GetLastError. Unmanage and readmit report layout failures instead of returning success with contradictory membership. Unmanage restores geometry before clearing placement cloak and park, cancels an unfinished drag or resize so MoveSizeEnd cannot reinsert the window, and drops owned tab-title and snapshot state. Explicit readmit adopts internal focus, border, and broadcast to the OS foreground without setting native focus or switching workspace. A failed placement drain, an injected transient identity read after drain, or a rejected readmission after drain leaves a pending idle reapply. Every layout path now keeps that recovery pending until the animation barrier clears and placement succeeds; transient placement failures retry a bounded number of times before being logged as deferred. Reused HWND admission, delayed Destroyed, and explicit mismatch retirement each clear stale old-lifetime icon, move-origin, and stashed-layout cache entries before a replacement establishes its own state. Deferred recovery is distinct from a completed layout landing, including ghost and interrupted-animation handling, while paused and shutdown guards remain authoritative. Interrupted transitions and scrolls now settle to their final targets after the barrier clears rather than restarting the interrupted animation, retire active ghost ownership without exposing unsafe sources, and preserve the post-animation compositor nudge through a failed retry. Their matching focus-suppression one-shot is consumed by any successful recovered physical landing, including an empty or fullscreen-filtered landing and an explicit Apply after a failed automatic attempt. The animation-complete event-loop landing keeps that one-shot only while recovery is still pending, including a paused no-op apply, and consumes it on the successful retry. A non-recovery suppressed landing still consumes the one-shot if that apply fails, so a later ordinary landing can resync. Parked or unconfirmed pending ghost sources stay cloaked until a confirmed current-epoch landing. IPC Apply returns `apply_pending` for a still-pending landing instead of claiming success or a generic error, including while tiling is paused with recovery still pending; a genuine layout failure still returns Error. A resume safely settles a now-idle interrupted transition or rolls back while its barrier remains busy, and reports the actual placement error on a failed recovery attempt instead of treating an early failure as a busy barrier. The event loop consumes recovery without starting concurrent placement or changing pause.
- **Toggle-ignore unmanage restores geometry before releasing membership.**
  A detected native restore failure leaves the window managed, keeps owned
  metadata, does not ignore or uncloak, and requests idle reapply. `SetWindowPos`
  is not transactional; a failed restore may still have moved the window, so
  recovery retries placement. Peer-layout failure after a successful release
  still leaves the window unmanaged and ignored.
- **Toggle-ignore unmanage cancels unfinished drag or resize only after geometry restore succeeds.**
  A detected restore failure keeps in-membership drag/resize tracking and overlay
  state. Success still cancels before membership release so a delayed MoveSizeEnd
  cannot reinsert.
- **Paused tiling no longer suppresses Snap Layouts on a newly tiled window.**
  `disable_snap_for_window` is a no-op while paused. Successful resume still
  suppresses all tiled windows; a failed resume stays paused without
  re-suppression.
- **Daemon exit now best-effort clears matching ignore lifetime tokens.**
  Temporarily ignored windows are not managed, so their owned properties survived
  normal cleanup. Graceful and panic-revert shutdown attempt a clear only after a
  matching identity read. That is not an atomic no-race guarantee: a recycled HWND
  can still appear between read and clear. Mismatch, missing, gone, and transient
  reads skip clear. Native `RemovePropW` treats a missing property (NULL) as
  success. A documented UIPI denial (`GetLastError` 5) is logged and does not
  block exit. A NULL return that does not set last error cannot be distinguished
  from missing. Release All does not clear those tokens.
- **Gesture capture now preserves an existing report when duplicate daemon startup is rejected.**
  Closed captures no longer evaluate diagnostic trace fields, and admitted or in-flight deadline-boundary work prevents a false `no_input=true` result.
- **The gesture capture's 256 KiB limit now includes the header and summary.**
  Space is reserved for the complete summary so capped records remain visible in its counters.
- **Closing the last window on a workspace keeps that workspace selected.**
  An attributable Windows replacement activation on another workspace or
  monitor no longer follows away from a genuinely empty selection (no tiled
  or floating windows, including minimized). Logical focus is cleared rather
  than pointed at a fake target, including when tracking already names the
  replacement or another window; the active border hides with that clear.
  Tab-strip reconciliation removes the emptied workspace's strip while
  retaining other monitors' strips on both the immediate and final-landing
  paths. A strictly newer activation still wins, and the next new window
  opens on the preserved selection.

### Known limitations

- **Last-window empty preservation cannot attribute every event order.**
  If a replacement Focused event arrives while the departing window still
  appears live or stale-window pruning is throttled, that activation is
  followed. Handler execution time is not a true departure timestamp, so a
  user activation that occurred before the destroy or hide handler ran may
  be treated as the replacement auto-activation. Eventless disappearance
  can arm the same guard while handling the first cross-workspace
  activation, so that first activation may be consumed and need to be
  repeated. That eventless-disappearance case is deferred to 0.2.11.
- **Gesture capture cannot prove finger count, device origin, or Windows touchpad-setting compatibility.**
  A zero-event interval is not proof that the hook is dead. Dropped or capped records mean input may have been lost; do not treat `no_input=true` as absent hardware when drops are reported. Elevated versus unelevated hook visibility is not guaranteed from this report.
- **Corrected Apply pending handling requires matching CLI and daemon from the same release.**
  A newer daemon returns `apply_pending` when recovery landing is still outstanding. An older CLI maps that status to `Unknown` and may run emergency visibility restore. Mixed CLI/daemon versions are not negotiated or isolated on the pipe. Pending handling does not change the Apply request shape. This release still advances the overall IPC protocol from v3 to v4 for workspace-state snapshots.
- **Ordinary managed HWND reuse is not lifetime-token identified.**
  Session ignore stamps a native token; ordinary tiled and floating windows
  do not. A recycled ordinary managed HWND that is already live when a delayed
  Destroyed arrives can keep the previous membership and caches. Ignore-to-replacement
  protection after Created is unchanged. Generalized managed identity tracking
  is not in this release. A bounded lifetime-identity policy for ordinary managed windows is deferred to 0.2.11.
- **Ignore lifetime tokens cannot be cleared after a crash, and matching-read
  clear is not race-free.**
  Best-effort token cleanup runs only on daemon exit paths. A crash or kill
  leaves the native property on any still-live ignored window. A later daemon
  treats a leftover token as inert unless it matches a new session ignore.
  Read and `RemovePropW` are separate calls, so a recycled HWND can appear
  after a matching read. `RemovePropW` documents NULL as not found and UIPI
  blocks as `GetLastError` 5; a failure that returns NULL without setting last
  error looks like missing and succeeds.

### Internal

- **IPC protocol v4 adds opt-in workspace-state snapshots and monitor-targeted
  switching.** Legacy empty-filter subscriptions remain unchanged; consumers
  must also verify that `workspace_state` appears in the acknowledged filter.
- **The repository now carries a placement-report triage record for #104 and #112.**
  The record at `agent_docs/placement-report-triage.md` captures current evidence
  state and the bounded next steps; no placement behavior changed.
- **The gesture diagnostic capture admission token is no longer externally constructible.**
  A private field means the admission counter can only be released by work that was
  actually admitted; capture report content is unchanged.
- **Gesture diagnostic tests recover their serialization locks after a test panic.**
  A poisoned lock no longer turns one failure into unrelated lock-acquisition failures.
- **`is_known_window` now classifies ignored HWND liveness with one identity read.**
  Matching tokens stay known. Injected transient reads stay known. Gone stays
  unknown even when tests inject window info. Mismatch and missing still fall
  through to test-only injected info. Production reads use `IsWindow` and
  `GetPropW` (handle or NULL); `GetPropW` has no documented GetLastError or UIPI
  failure.

## 0.2.9

### Features

- **Query effective hotkeys and export a PowerToys Shortcut Guide manifest.**
  `lwm query hotkeys` lists resolved bindings and configuration diagnostics.
  `lwm export-shortcut-guide` writes YAML to stdout, `--output PATH` writes a
  file, and `--install` atomically replaces
  `%LOCALAPPDATA%\Microsoft\WinGet\KeyboardShortcuts\LeopardWM.LeopardWM.en-US.yml`.
  Matching CLI and daemon builds are required (IPC v3). The manifest is a
  snapshot: reload LeopardWM and export again after changing bindings. Alternative
  bindings appear as separate shortcuts. F13-F24 used as modifiers are skipped
  with a warning; F13-F24 used as ordinary trigger keys can be exported.

### Documentation

- **The README now includes the official Scoop installation and update commands.**
- **The README documents hotkey query and PowerToys Shortcut Guide export.**

### Improvements

- **The default width preset selector matches the other Settings dropdowns.** The "Default preset for new windows" control now uses the same custom combobox as Centering mode, keeping its dynamic preset list, selection tracking, and disabled empty state.
- **Empty tiled layouts stop retrying a current physical request.** A genuinely empty apply consumes stale display stamps so the next layout can take the fast path, while filtered-empty batches still wait for a later landing.
- **Doctor reports daemon and CLI integrity separately and lists privilege-blocked windows with their admission-time reason.**
  Integrity is the observed mandatory level (Medium, High, a numeric RID, or unavailable), not an administrator proxy. Empty output says no privilege-blocked windows are currently recorded. Nonempty output keeps HWND, title, and reason; only higher-integrity windows get elevation-can-help advice.

### Fixes

- **The active window border follows its target in z-order.** Render and cached-move paths for tiled, drag, and floating windows stack the overlay immediately above that window. Ordinary targets keep the border out of the topmost band so it is not promoted over the taskbar; a topmost target still gets a matching overlay just above it.
- **Inactive workspace windows stay offscreen after restart.** Startup parks restored tiled and floating windows on inactive workspaces after restoring each monitor's active workspace, without moving minimized windows.
- **Inactive workspace windows stay offscreen after a monitor reconnects.** Display-change reconciliation parks restored tiled and floating windows on inactive workspaces after restoring a stashed layout, using the same no-size off-screen path as startup and without moving active, minimized, application-fullscreen, or unmanaged windows. While tiling is paused, minimized flags are still resynced and native windows are left in place.
- **Hidden inactive tabs keep a stable off-screen origin across inset-cache restarts.** Zero-size tab placeholders use the layout coordinate instead of converting through warm or cold frame insets, so native dimensions stay unchanged and the parked origin does not jump after a restart. Visible and nonzero off-screen placements still apply insets.
- **Taskbar buttons resync after display changes and after a successful resume.** Display reconciliation and a successful resume now run the same taskbar synchronization as startup. A failed resume stays paused and does not park inactive windows or change taskbar buttons.
- **Inactive workspace windows are parked again after a successful resume.** Resume still applies only the active workspace, then catches up inactive tiled and floating windows. A failed resume rolls back to paused without moving those windows.
- **Snap Layout suppression survives restarts.** Saved tiled windows regain the configured Snap Layout restriction when their workspace is restored, including inactive workspaces. Floating windows remain unchanged.
- **Off-screen recovery recognizes Windows-clamped parking coordinates.** Parking now uses the native coordinate limit so cleanup can find and restore parked windows without mistaking ordinary minimized windows for parked ones. Recovery uses physical coordinates even when called from the CLI or watchdog, then restores the caller's DPI context.
- **Partially visible tiled windows retain their requested native size.** At exactly adjacent monitor edges, positive partial placements now keep the full application rectangle during scrolling and at rest, preserving requested column widths, focus, and saved layout state. Bleed onto the adjacent monitor is accepted rather than resizing or parking the application.
- **Owned decorations remain clipped at protected owner edges.** Borders and tab strips retain the conservative shared-edge projection even where their full-size application can bleed onto an adjacent monitor. Boundary-affected animation ghosts still wait for a current confirmed landing before their live source is exposed.
- **Off-screen parking remains recoverable and current during transitions.** Inactive-workspace parking uses LeopardWM's shared off-screen recovery sentinel. Inactive tabs on the active workspace use raw zero-size off-screen placeholder coordinates with no-size native movement, not that sentinel. Parking confirmation still requires a readable actual outer rectangle that clears every monitor; logical target dimensions alone are not clearance proof.
- **Failed native landings no longer strand transitions or discard ordinary size feedback.** Failed synchronous placement attempts remain unconfirmed for retry, while empty filtered batches retain that state until a later verified landing. Tracked parking suppresses size feedback; ordinary full-size placements continue to report it, and departing ghost cloaks release after their thumbnail has already been dropped.
- **Column width changes trigger workspace saves without an unrelated layout change.**
  Save detection tracks requested widths even when a native minimum keeps the effective
  placement unchanged, while transient native constraints do not become saved width intent.
- **Animations preserve their final native placement even when the layout is unchanged.**
  A pending landing bypasses the unchanged-layout shortcut, and its exact endpoint is queued
  after intermediate frames so delayed native moves cannot overwrite the resting position.
- **Transient oversize measurements no longer immediately become native minimum sizes.**
  The existing single placement retry requires excess widths and heights to repeat
  unchanged before recording a minimum. Fitting measurements clear older suspects, and
  new or changing sizes on the retry remain unconfirmed rather than inflating the layout.
- **Office Click-to-Run dialogs no longer become tiled columns.** Their custom window class
  is excluded even when Windows provides no dialog styles or owner. Restoring a saved layout
  now honors built-in class exclusions without dropping hidden or minimized application windows.
- **Runtime display changes preserve proportional column sizing.** Resolution and work-area
  changes recalculate column widths against the new viewport and keep the focused column in view.
- **Native minimum sizes no longer permanently inflate column proportions.** Requested widths
  remain separate from enforced minimums, so shrinking and restoring a resolution does not
  rebase a temporary minimum into a larger requested width. Returning to a workspace repairs
  stale scroll bounds before its transition starts, and minimum-size changes preserve allowed
  negative centering during animations.
- **Activating a minimized tab restores it without stealing focus early.** The tab is restored
  before layout and foreground synchronization, while stale tab-click actions are discarded
  instead of being redirected to a changed workspace or column.
- **Recording a hotkey in Settings now captures Windows shortcuts.** While a hotkey field is
  recording, LeopardWM keeps its keyboard hook active and swallows the pressed combo before
  Windows sees it, so `Win+Home`, `Win+Arrow`, and similar chords are recorded instead of
  triggering the shell. Cancelling a recording no longer reloads the configuration.
- **Equivalent hotkey spellings choose the same action after every reload.**
  Registration and queries share physical-chord deduplication. The first valid
  binding in lexicographic order wins; ignored collisions identify the retained
  binding and action in diagnostics.

### Known limitations

- **Adjacent-monitor bleed is not fixed.** Partially visible tiled windows keep their full requested size while scrolling and after they stop at a partial position, so they can draw onto an adjacent monitor. That bleed is accepted in this release to retain full-size scrolling rather than clipping, resizing, or parking the window.
- **Restart can change off-screen client-area and DWM frame geometry.** An application's outer bounds can stay the same while its client area or DWM frame insets change after a restart. This was observed with Beeper. It is accepted for 0.2.9; repair is deferred to 0.3.x. It is not proven harmless or exclusive to that application.

### Internal

- **IPC protocol v3 adds `QueryHotkeys` and `HotkeyList`.** Existing v1/v2
  subscription clients remain supported; the new query/export commands require
  a daemon implementing v3.
- **Snap Layout remove and restore can emit numeric style-geometry diagnostics.** With debug logging enabled, maximize-box remove and restore log HWND, process/thread ids, style bits, and outer/client/DWM-frame/NC-rendering measurements at before-style, after-style, and after-frame boundaries. Failed geometry or style reads log numeric HRESULT codes instead of zeros. These queries are synchronous operation-boundary measurements, not proof of delayed application layout. Placement, style-change, and no-op behavior are unchanged.
- **Opt-in framed-window clipping proofs record bounded native feasibility evidence.** The framed probe measured non-client rendering/frame changes while clipped despite unchanged native dimensions, so that presentation limitation remains separate from mechanical viability. A second ignored, hidden-fixture matrix covers known absent, empty, simple, and complex regions; LTR and right-origin RTL slices; retained-controller cancellation, restore-order, replacement, stale-identity, and native restore retry/terminal-repair boundaries. Both are test-only: no scrolling fix or compatibility acceptance is claimed.
- **Diagnostics validation hosts are opt-in and isolated from ordinary tests.** A unique-pipe test host and exact-pipe CLI consumer can record Medium/High integrity evidence without starting the full daemon or falling back to the daily-driver pipe.
- **Diagnostics validation uses a Medium controller with an isolated High side.** The controller builds the exact test artifacts at Medium, freezes their hashes and fixed High execution specification before one UAC request, and the High bootstrap copies and verifies only those bytes into fresh High-protected destinations. Hashes prove byte identity and transfer integrity for this user-consented local build, not independent provenance or safety.
- **Diagnostics validation keeps its cross-integrity handoff bounded and cleans High-owned children locally.** A current-user-only Medium control pipe supplies High only a run-bound isolated pipe and server PID/creation identity after readiness; malformed or null identities are rejected before the High client launches, and audit-construction failures produce nonzero aggregate and runner results while retaining child exits. The High runner tears down retained children on completion, timeout, or controller loss. Native matrix evidence is produced only when the opt-in validation is run.
- **Daemon clippy baseline warnings are cleared.** Test fixtures construct Config without Default reassignment, assert boolean eligibility directly, drop needless `return` in cfg(test) stubs, and iterate a one-element monitor array. Tab-action tests keep production `Arc<tokio::Mutex<AppState>>` because overlay fields hold HWND.
- **Platform cloak-set tests serialize around the shared tracking sets.** Empty apply, shutdown uncloak, and parked-recovery fixtures no longer interleave process-global cloak membership.
- **Desktop acceptance checks distinguish layout behavior from restoration failures.**
  Offline helpers exclude fully minimized columns from strip extent and plan bounded
  requested-width repairs without treating native minimums as intent changes. Synthetic
  regression tests run in CI; private desktop evidence remains outside the repository.
- **Scoop manifest maintenance now lives outside this repository.** The checked-in
  manifest, dedicated validator, and post-release refresh process are removed
  while the GitHub Release archive contract used by Scoop Extras remains
  unchanged.
- **Lockfile dependency updates:** serde 1.0.229, toml 1.1.5, and tokio 1.53.1.

## 0.2.8

### Features

- **Window rules can set their initial column width in Settings.** The rule
  Options menu accepts a viewport fraction from `0.05` to `1.0`, or a blank
  value for automatic sizing. Invalid values are highlighted without blocking
  unrelated Settings changes from saving.

### Improvements

- **The Settings window is resizable and fits the monitor's usable work area.**
  Its default and minimum dimensions scale with display DPI, and it opens
  centered and clamped to the available work area so controls remain
  accessible on smaller or scaled displays.
- **New scratchpads use proportional, monitor-aware default sizing.** Initial
  and fallback dimensions use half the active work area's width and
  three-fifths of its height, with safe minimums and clamping for small
  displays; first summons remain centered.

### Fixes

- **New windows stay on the monitor where Windows opens them.** Monitor
  selection uses opening bounds when they map to an attached monitor; otherwise
  it retains the focused monitor, while preserving fullscreen stacking without
  stealing focus when new-window focusing is disabled.
- **Scoop release metadata and maintenance are corrected and guarded.** The
  checked-in manifest matches the published `0.2.7` package URL, checksum, and
  extraction directory, while CI validation and release documentation prevent
  stale metadata and premature pre-release refreshes.
- **Workspace switches retain an explicitly empty destination.** Delayed focus
  notifications for the old managed window that were generated before switch
  completion no longer pull the view back to its source workspace (#103).
- **Minimum-width feedback uses the usable tiled width and keeps widened focused
  columns in view.** Stable, unusually large enforced minimums are immediately
  remeasured once.

### Internal

- **Developer-only synthetic touchpad diagnostic.** The platform example records
  observed low-level wheel message kind, delta, coordinates, timestamp, and
  injection flags for controlled three-contact swipes.

## 0.2.7

### Fixes

- **Disabled hotkeys survive unrelated Settings saves.** A disabled action now
  takes precedence over an obsolete matching binding when Settings loads, so
  manual `hotkeys.disabled` entries and cleared rows are not erased on save.
- **Individual gestures can be set to No action in Settings.** Existing empty
  gesture commands now display and remain disabled, while unknown custom values
  display their raw command and survive unrelated Settings saves.
- **Focus borders no longer linger after their window closes or hides.**
- **Windows that open maximized keep their maximized state while settling.** Tiled
  startup windows are held out of physical placement without leaving the layout,
  while manually restored established windows snap back immediately.
- **Application-owned fullscreen windows keep their fullscreen bounds.** Managed
  non-maximized windows that match a monitor's full bounds are temporarily
  excluded from physical tiling placement until they exit fullscreen. Chrome
  fullscreen exit refreshes stale frame insets instead of learning expanded
  bounds as minimums, and settled work-area changes discard stale learned row
  heights rather than retaining fullscreen sizing.
- **Workspace wrap animations now travel in the selected direction.**
- **Scratchpads retain their latest floating size and position while hidden.**
  The saved session-only geometry is clamped to the active work area on summon,
  so display topology changes cannot leave the scratchpad off-screen.
- **Chrome tab tear-off and re-dock no longer freeze focus or leave a stale
  ghost, snap hint, or pinned border.** A departing window now drops only its
  own ghost/crossfade ownership and unfinished resize/drag preview state, and
  does not steal focus from a valid replacement window, including when that
  departure's layout animation lands.
- **Re-docking windows is easier from a stable top drag band.** Hovering the
  top of a target column preserves its geometry while still allowing a drop to merge.

## 0.2.6

### Fixes

- **Direct watchdog launches no longer open a console window.** Release builds
  now run as a Windows GUI-subsystem process, so launching the watchdog
  directly (for example from a user-configured scheduled task) cannot expose a
  watchdog terminal for LeopardWM to tile or users to close.
  Crash supervision and Job Object daemon-lifetime coupling are unchanged.
- **Windows input-method helpers no longer leave blank columns after sign-in.**
  The `IME` and `MSCTFIME UI` helper classes are rejected during live and
  startup admission instead of remaining managed after becoming invisible.
- **Windows session end no longer strands scrolled-away windows off-screen.**
  Committed sign-out, restart, and shutdown now restore snap styles and visible
  window positions before the interactive session ends, preventing off-screen
  sentinel geometry from carrying into the next sign-in. Graceful daemon
  shutdown remains best effort after visibility recovery.
- **Closing the console no longer strands scrolled-away windows off-screen.**
  Console close and Ctrl+C / Ctrl+Break now restore windows parked at the
  off-screen sentinel before graceful shutdown, and the watchdog stays alive
  long enough for the daemon to finish that cleanup instead of killing it via
  the Job Object first.
- **Trackpad modifier-scroll navigation no longer races through focus.** Rapid
  wheel-message bursts are normalized and rate-limited while separated mouse
  wheel notches remain responsive.
- **Battery animation preference is available and preserved in Settings.** The
  option now controls battery and Windows power saver motion reduction without
  being reset by unrelated saves; disabling it takes effect at startup, while
  Windows Accessibility animation settings still override it.
- **Layout Settings no longer overflows horizontally.** The default width for
  new windows is now selected from a compact dropdown of configured width
  presets instead of an unbounded numeric index. Options show their percentage,
  and the selection stays valid as presets are edited or removed.
- **Shell copy/move/delete progress dialogs are no longer tiled.** Windows'
  file-operation progress window keeps a minimize button, so the style-based
  dialog check did not recognize it and reserved a column for it. It is now
  skipped by class and stays at its natural size.
- **Automatic placement timeouts now show the correct paused state.** When a
  five-second Win32 placement batch auto-pauses tiling, the tray immediately
  changes to Resume Tiling, its tooltip reports Paused, and a notification
  explains what happened. Logs now include every candidate window from the
  timed-out batch with best-effort class, title, and executable details, without
  claiming one was the blocker.
- **Shell-open actions no longer invoke `cmd.exe` or block the daemon.** Opening
  the config file, log folder, releases page, or settings links now uses
  `ShellExecuteW` on a dedicated COM-initialized worker, so shell association
  resolution cannot stall the event loop and characters like `&` or `%` are not
  reinterpreted as shell syntax or environment variables.

### Improvements

- **Read-only window admission diagnostic for bug reports.** `lwm doctor windows`
  (and `leopardwm-cli doctor windows`) inspects live top-level windows and reports
  identity plus tile/skip verdicts for both the live-create and startup/refresh
  admission paths, without changing tiling behaviour. By default only windows that
  ADMIT on at least one path are printed (pass `--all` for every window). Optional
  `--watch`, `--delay`, and `--include-titles` help catch transient popups safely
  for public issue pastes. Live-create verdicts include the create/show WinEvent
  pre-gate so minimized and non-WS_VISIBLE windows report SKIP rather than a false
  ADMIT.
- **Security policy accurately documents network and auto-start behavior.**
  `SECURITY.md` now describes the optional GitHub update check (endpoint,
  frequency, what is and is not sent, and how to disable it) and the per-user
  auto-start registry key. Documentation-accuracy correction only; no behavior
  change.

## 0.2.5

### Improvements

- **Optional fullscreen-follows-focus (monocle).** By default, changing focus
  while a window is fullscreen carries fullscreen to the newly focused window.
  With `fullscreen_follows_focus = false` under `[behavior]`, a focus command
  instead drops back to the tiled layout, so fullscreen only ever affects the
  one window it was toggled on.
- **More keys can be bound to hotkeys.** PageUp, PageDown, and the numpad keys
  (Numpad0-Numpad9, plus +, -, *, /, and decimal) are now accepted in hotkey
  bindings, in config and the Settings recorder. Numpad keys fire with NumLock
  on.
- **The default width for new windows is configurable.** A new
  `default_width_preset` setting under `[layout]` picks which width preset new
  windows open at (1-based index into `width_presets`, default 1). Previously
  new windows always opened at the first preset.
- **Move the focused window to the next or previous workspace.** New
  `move_to_workspace_next` / `move_to_workspace_prev` commands (bound to
  Ctrl+Alt+Shift+PageDown / PageUp by default) shift the focused window one
  workspace over, wrapping 1 to 9. Previously only the numbered
  move-to-workspace shortcuts existed.
- **Optional workspace edge-wrap for vertical navigation.** With
  `workspace_edge_wrap = true` under `[behavior]` (off by default), focus_up /
  focus_down at a column's top / bottom edge switch to the previous / next
  workspace, and move_window_up / move_window_down at the edge move the focused
  window there. Applies in the tiled layout, not while a window is fullscreen.
- **Optional mouse-follows-focus.** With `mouse_follows_focus = true` under
  `[behavior]` (off by default), the cursor warps onto the focused window after
  a focus-navigation command, including the monitor focus/move commands. This
  is the inverse of `focus_follows_mouse` and completes the vertical-monitor
  navigation request. Applies in the tiled layout, not while a window is
  fullscreen.
- **Smarter off-screen parking on multi-monitor setups.** A window scrolled off
  one monitor's edge is parked just off the nearest edge that has no adjacent
  monitor (below/above for side-by-side monitors, to the sides for stacked ones)
  so it can't render on a neighboring monitor, adapting to the monitor
  arrangement instead of using a fixed far-off-screen point.

### Fixes

- **.NET Framework windows animate smoothly instead of stuttering.** WinForms
  and WPF windows (Visual Studio, many .NET tools) were left out of the DWM
  thumbnail animation path, so they moved via per-frame repaints during layout
  changes, which made switching to them laggy and could leave them visually
  corrupted. They now use the same ghost-animation path as Chromium and Firefox.
- **Windows retile correctly after a monitor wakes from sleep.** A screen
  powered off long enough to drop from Windows would come back with some of its
  windows left untiled and gaps in the layout: the windows Windows un-minimized
  on wake were still flagged minimized internally, so they were skipped by the
  tiler. Window minimized state is now re-synced against the OS after a display
  change and on startup (the stale flags could persist in saved layout state
  across a restart), so the layout tiles what is actually on screen.

## 0.2.4

### Improvements

- **F13–F24 can be used as hotkey modifiers.** Hold one of these keys and press
  another to form a combo (for example F13+H), the same way Ctrl or Alt work,
  bindable in config and the Settings recorder. A key used this way is consumed
  by LeopardWM and won't reach the focused app. F1–F12 remain keys only.
- **Vertical monitor navigation for stacked displays.** Focus or move the
  focused window to the monitor above or below, picked by physical position.
  New defaults: Ctrl+Alt+Win+Up/Down to focus, add Shift to move. Rebindable in
  Settings.
- **Fullscreen now follows focus.** Changing focus while a window is fullscreen
  keeps you in fullscreen and makes the newly focused window fullscreen, instead
  of dropping back to the tiled layout. Structural commands (moving columns or
  windows) still exit fullscreen.

### Fixes

- **Sticky tiled windows keep their width across workspace switches.** A sticky
  window in the tiled layout was re-added at the default width every time you
  changed workspaces, shrinking it. It now carries its column width along.
- **Windows that open maximized hold it better during a burst.** An app opening
  several windows or tabs at once could briefly report a restored size and get
  tiled narrow. A just-opened maximized window now gets a short grace to
  re-assert maximize before the layout snaps it back.
- **Progress and notification dialogs no longer get tiled.** A window with a
  title bar but no minimize or maximize button (the typical dialog shape, like a
  file-copy or progress popup) is now left floating where it opens instead of
  taking a column, even when it is resizable. Add a window rule with the tile
  action to override this for a specific app.
- **Higher-privilege windows are left floating instead of getting an empty
  column.** When LeopardWM runs without administrator rights, Windows blocks it
  from moving a window that runs at a higher privilege level (an elevated or
  administrator window, or a protected process), so tiling one reserved a column
  that stayed empty, including when a saved layout restored such a window after a
  restart. These windows are now left floating, listed in `lwm doctor`, and
  announced with a notification. Run LeopardWM as administrator to tile elevated
  windows.
- **A window no longer re-resizes itself every time you switch to a workspace.**
  When a workspace's column was saved narrower than a window's minimum width, the
  window kept snapping back to its minimum on each switch to that workspace. The
  layout now confirms the window's real minimum and widens the column to fit, so
  it settles instead of fighting on every switch.
- **A reopened app window no longer floats over the layout.** A window the user
  dismissed quickly and the app then reopened (for example Edge's download popup)
  could be left floating on top of the tiled layout on every workspace. Only
  genuinely frameless popups (notification toasts) are now treated as transient;
  a real window is re-tiled normally.
- **A new window no longer draws over a fullscreen window.** While a window was
  fullscreen, a newly opened window was placed behind it in the layout but still
  rendered on top. The new window now stays behind, and the fullscreen window
  keeps focus and stays on top until you leave fullscreen.
- **Edit Config opens on the workspace you are on.** A single-instance editor
  (like VS Code) reuses an existing window, so clicking Edit Config could switch
  you to whichever workspace that window was on. The config file is now pulled to
  your current workspace instead.
- **Windows keep their size and position when moved between workspaces.** Moving
  a resized window to another workspace re-tiled it at the default width, and
  moving it back never restored where it had been. A moved window now keeps its
  column width, and on return it lands back on its original column.
- **The overview overlay stays put when an Alt-drag tool grabs it.** A
  third-party Alt-drag window mover (such as AltSnap) could drag the overview
  overlay out of place while it was open. The overlay now holds its position for
  as long as it is shown.
- **The layout survives a monitor sleeping or being unplugged.** When a screen
  powered off long enough to drop from Windows, its windows were flattened onto
  the primary monitor at default widths and never restored, so the layout looked
  reset by morning. A disconnected monitor's layout is now saved and restored
  when it returns, matched by a stable device name. Its windows stay usable on
  the primary monitor while it is away and snap back on reconnect.
- **Switching workspaces no longer leaves ghost windows on battery.** On battery
  or in Windows power saver, LeopardWM turns off animations, but the outgoing
  workspace's windows were only hidden as part of that animation, so they stayed
  on screen. They are now hidden immediately when animations are off. A new
  `reduce_motion_on_battery` setting under `[animation]` (default true) keeps
  animations off on battery to save power; set it false to keep them running.

## 0.2.3

### Fixes

- **Workspace names entered in Settings now save.** The name fields weren't
  wired to autosave, so edits were lost. Naming a workspace now persists.
- **Fixed-size launcher and overlay windows are no longer tiled.** A
  non-resizable helper window (for example one of Raycast's) could be given its
  own column, leaving a large empty slot. Only resizable windows are tiled now,
  and a leftover helper from a previous session is cleared on the next refresh.
- **Resolution and monitor changes keep working after you save settings.** Saving
  settings, reloading config, or recording a hotkey stopped the daemon from
  noticing later display changes, so a resolution switch (or a fullscreen app
  that changes resolution) left the layout sized for the old display until a
  manual refresh. Display and power events are now tracked for the whole session.
- **AltGr no longer triggers workspace shortcuts on international keyboards.**
  Hotkeys are now matched by a keyboard hook that tells left and right modifiers
  apart, so AltGr (Right Alt) types accented characters instead of firing
  Ctrl+Alt binds. Alt-based shortcuts use the left Alt key. The hook also drives
  combos Windows owns, like Win+Ctrl+Arrow, so the "Reclaim Windows-reserved
  shortcuts" setting is no longer needed and has been removed; combos reserved
  below the hook, like Win+L, still can't be bound and now show a warning.
- **Hotkey recording works on Dvorak and other non-QWERTY layouts.** The
  Settings recorder captured the physical key position, so a recorded letter
  binding fired from a different key than the one you pressed. It now records the
  letter your layout produces, matching the key that triggers the shortcut.
- **Fullscreen windows no longer swallow commands.** Focus and layout commands
  now drop fullscreen and apply to the visible layout instead of the hidden
  strip; scrolling and resizing are ignored while fullscreen.
- **Focus-follows-mouse no longer flashes the taskbar.** Focus now cancels when
  the cursor leaves a window and is re-checked when it fires, so it only lands
  while the cursor is still over the window.
- **Toggling focus-follows-mouse now takes effect immediately.** The tray and
  Settings toggle installs or removes the mouse hook live, with no restart.
- **Focus-follows-mouse now handles floating and tiled windows consistently.**
  Hovering between them focuses and highlights whichever window the cursor is
  over, in either direction.
- **Floating windows no longer grow each time you move them.** A dragged
  floating window now keeps its size.

### Improvements

- **Windows on other workspaces (and scrolled off-screen) no longer clutter the
  taskbar.** A window's taskbar button is hidden whenever it isn't visible in the
  current view, and restored when it scrolls back or you switch to its workspace.
  Floating and minimized windows always keep their button. On by default; toggle
  it from the tray menu or Settings ("Hide taskbar buttons for off-screen windows").
- **Window rules can place a window in a column and open it sticky.** A rule can
  now open a matched window at a fixed column slot, and make it sticky on open so
  it follows you across workspaces (add the float action for a floating overlay).
  Both are configurable per rule in Settings, under a new per-rule Options menu
  that also holds the existing corner, workspace, and maximize choices.
- **F13–F24 can be bound as hotkeys.** The Settings recorder and config parser
  now accept the extended function keys, useful for keyboard navigation layers
  that map shortcuts onto them.

## 0.2.2

### Fixes

- **Clearing a hotkey now sticks.** A removed binding used to have its default
  re-added on the next load, so it kept firing and a blank field refilled on
  restart. Cleared bindings are now remembered and stay unbound.

### Improvements

- **Record hotkeys by pressing them.** In Settings, the hotkeys list now
  captures shortcuts directly: click a binding (or press Enter) and press the
  combo instead of typing it. Esc cancels, Backspace clears a binding. Global
  shortcuts are suspended while recording so the combo you press doesn't also
  trigger its current action.
- Long action names in the hotkeys list no longer wrap to two lines; the full
  name shows in a tooltip on hover.
- **The hotkeys list validates live.** Recording a combo already bound to
  another command shows an inline note, and the "couldn't be registered"
  warning now refreshes the moment you change a binding instead of only when
  you reopen Settings.
- **Default workspace prev/next shortcuts are now `Ctrl+Alt+Shift+Left/Right`.**
  The old `Win+Ctrl+Left/Right` are reserved by Windows for virtual desktops and
  never registered. Existing configs keep their current binds.
- **Reclaim Windows-reserved shortcuts** (opt-in, off by default). A new
  Behavior setting lets combos Windows owns, like `Win+Ctrl+Arrow`, drive
  LeopardWM instead of switching virtual desktops. Only known multi-modifier OS
  combos are reclaimed (never combos another app owns); bare `Win+key`,
  protected combos like `Win+L`, and keys sent to elevated windows are out of
  scope.
- Add `lwm workspace-next` and `lwm workspace-prev` to cycle through workspaces
  from the CLI (the `workspace_prev`/`workspace_next` hotkeys already existed).
- **Sticky windows keep their mode.** `Ctrl+Alt+Y` no longer force-floats the
  window: a tiled window stays tiled and follows you across workspaces as a
  column you can cycle to, while a floating window stays a floating overlay (as
  before). The mode is whatever the window already is when you toggle it.
- **Moving a stacked window past the end of the strip unstacks it.** Pressing
  move-window toward the edge now pops the window out into its own new column
  off that end, instead of doing nothing.
- **Jump to or move a column to the start/end of the strip.** New
  `focus_start`/`focus_end` (`Ctrl+Alt+Home`/`End`) jump focus to the first or
  last column, and `move_column_to_start`/`move_column_to_end`
  (`Ctrl+Alt+Shift+Home`/`End`) relocate the focused column there. Also as
  `lwm focus start|end` and `lwm move start|end`. Home/End are now valid keys
  in hotkey bindings.

## 0.2.1

### Fixes

- **The daemon no longer requests elevation by default.** It runs at the same
  privilege as the terminal that launched it, so admin users no longer get a UAC
  prompt on launch and `lwm` works from a normal terminal. To manage elevated
  apps you can still run the daemon as administrator; the IPC pipe now grants the
  current user access either way, so `lwm` connects from a normal terminal
  instead of failing with access-denied.
- **Hidden windows keep their width when they reappear.** A managed window that
  is hidden and later shown again (for example by a third-party virtual-desktop
  tool) now re-tiles at its previous column width instead of resetting to the
  default.
- **Rejected hotkeys are no longer silent.** When the OS won't register a key
  combo (Windows or another app already owns it), the Settings hotkeys tab shows
  a dismissible warning listing the rejected binds, and the daemon logs them.
- **Logs are written to a file now**, at
  `%LOCALAPPDATA%\leopardwm\logs\leopardwm-daemon.log` (the folder the tray's
  "View Logs" opens and `lwm collect-logs` reads). Previously they went only to
  stdout and were lost on a direct launch. `collect-logs` also bundles the
  watchdog log.

## 0.2.0

### Improvements

- **Overview mode.** `Ctrl+Alt+Space` (or `lwm toggle-overview`) opens a
  map of the focused monitor's non-empty workspaces over a blurred
  backdrop: one row per workspace, each window a rounded card (icon +
  title) at its true position in the strip, with a ring marking the
  active workspace's visible region. Click a card to jump to that window,
  click a row to switch workspace, middle-click a card to close it,
  arrows/Enter and digits 1-9 work from the keyboard, Esc dismisses.
  Cards show live window previews (windows on hidden workspaces show
  their last frame); set `render = "placeholder"` under `[overview]` or
  pick it in Settings to keep the icon placeholders. A third option,
  `render = "snapshot"`, captures each window right before it leaves the
  screen and shows that frame instead (icon until one exists). Opening
  and closing the overview zooms: cards fly between their real window
  positions and their spots on the map while the backdrop fades. Speed
  and easing come from a dedicated `overview_duration_ms` under
  `[animation]` and your configured easing curve (instant under reduced
  motion), tunable in Settings.

### Fixes

- **Tiled windows follow taskbar work-area changes.** Toggling the
  taskbar between auto-hide and always-visible now re-fits tiled windows
  to the new work area instead of leaving them behind a now-permanent
  taskbar. The work area was previously only refreshed on a display
  change, not on this setting change.
- **Sessions restore fully across a daemon restart.** Each window returns
  to the exact monitor, workspace, column grouping, column width, height,
  and scroll position it had last session, rebuilt from the saved
  snapshot rather than re-derived from current window positions (which
  scattered windows whose position was stale or off-screen, and reset all
  sizes to defaults). Windows that closed while the daemon was down are
  dropped; windows opened since are added. Workspace state is now saved
  continuously (debounced, written atomically) rather than only on
  graceful shutdown, so the layout survives a crash too.
- **Off-screen columns no longer bleed onto other monitors.** On a
  multi-monitor setup, a column scrolled fully off one monitor is parked off
  every display instead of reappearing on the neighbor.
- **New windows open on the active monitor.** A new window now opens on the
  monitor that currently has focus, instead of wherever it first appeared.
- **Resizing a column keeps it in view.** Changing the focused column's width
  (cycle, set-width, equalize, or drag-resize) now scrolls the viewport to keep
  the column on screen, instead of letting a column near the edge grow
  off-screen.
- **Scratchpad stashes and restores the right window.** Stashing reliably
  targets the focused window instead of occasionally grabbing a neighbor, and
  releasing returns the window to its original column with focus intact rather
  than dropping it into a new column or focusing a sibling.

## 0.1.19

### Improvements

- **Scratchpad.** Stash a window into a hidden holding area and summon it
  back as a floating, centered overlay with a hotkey, handy for a quick
  terminal or notes window. `Ctrl+Alt+Shift+S` designates the focused
  window as the scratchpad and hides it; `Ctrl+Alt+S` toggles it in and
  out. Also available as `lwm scratchpad-stash` / `lwm scratchpad-toggle`.
  The designation lasts for the session (it resets if you restart the
  daemon).
- **Sticky windows.** Pin a window so it stays visible on every workspace
  and follows you when you switch. `Ctrl+Alt+Y` toggles it (or `lwm
  toggle-sticky`). A pinned window floats and re-homes to whichever
  workspace you move to, sitting still while the rest of the layout
  scrolls. Toggle it off to unpin; it stays floating. Session-scoped.
- **Consume window into column.** Pull the neighbouring column's window
  into the focused column as a stack. `Ctrl+Alt+,` consumes from the left,
  `Ctrl+Alt+.` from the right (or `lwm consume left` / `lwm consume
  right`). The inverse of expel; combine with tabbed columns to group
  windows.
- **Friendlier hotkeys in config and settings.** Key chords now use
  symbols (`Ctrl+Alt+[` rather than `Ctrl+Alt+Bracket_Left`) in the
  generated config and the settings window, and you can write either form.
  The settings hotkey list shows every action with a readable name in a
  sensible order. `lwm config init` now produces a complete, correct
  hotkey config.
- **On-overflow centering mode.** `centering_mode = "on_overflow"` centers
  the focused column only when it is wider than the viewport; columns that
  fit scroll just into view. Selectable in Settings and the tray menu
  alongside the existing center and just_in_view modes.
- **New-window placement mode.** Choose where newly opened windows go:
  their own new column (default) or stacked into the focused column,
  directly below the focused window. Set `new_window_placement =
  "in_column"` in config, pick it in Settings or the tray menu, or flip it
  on the fly with `lwm toggle-new-window-placement` (bindable as
  `toggle_new_window_placement`).
- **Tray double-click opens Settings.** Double-click the tray icon to open
  the settings window; single and right click keep showing the menu.
- **Per-app open rules.** Window rules can now control how an app opens:
  `open_on_workspace = 5` opens it on that workspace in the background,
  `column_width = 0.5` sets the initial column width as a viewport
  fraction, and `open_maximized = true` opens the column maximized. The
  settings rules table gained workspace and maximize columns, and saving
  from Settings no longer drops rule fields the table does not show.

### Fixes

- **Pinned windows stay visible and focused over fullscreen.** A sticky
  window now remains at its position above a fullscreen window instead of
  being hidden, and keeps focus when you switch to that workspace while
  focused on it.
- **Hidden windows no longer jump to the top-left corner.** Entering
  fullscreen parked every other window at the screen origin; they now keep
  their real positions while hidden and reappear exactly where they were.

## 0.1.18

### Improvements

- **Smooth Chromium and Electron animations are now on by default.** The
  experimental swap-chain animation that shipped opt-in in v0.1.16 has
  soaked with no critical issues, so it is enabled out of the box. Add
  `swap_chain_ghost_animation = false` under `[behavior]` to fall back to
  the old per-frame path.
- **`lwm doctor` now reports the animation thumbnail balance**, a quick
  health signal that should read 0 at rest. Useful for confirming the
  animation system isn't leaking compositor handles.
- **Animation system self-recovers from an interrupted handoff.** If an
  internal animation step is ever cut short, the affected windows are no
  longer skipped by the smooth-animation path on later moves; the guard
  clears itself within a couple of seconds.
- **Animation timing is now configurable.** A new `[animation]` section
  sets the duration of layout transitions, workspace switches, and column
  scrolls, plus the easing curve (linear / ease in / ease out / ease
  in-out). Tune them in Settings → Behavior → Animation or in config.
  Set any duration to 0 to snap instantly.
- **Workspaces can have names.** Label workspaces 1-9 (e.g. "web",
  "code") in Settings → Layout or via `[workspaces].names` in config. The
  name shows in `lwm query workspace` and is pushed to status bars over
  IPC, so a bar can display a label instead of a number.

### Fixes

- **A keypress can no longer trigger the wrong action right after saving
  settings.** Hotkey IDs were assigned in an unstable order, so reloading
  the config (e.g. on a settings save) could remap an ID to a different
  command and let an in-flight keypress fire the wrong one, in the worst
  case an accidental emergency-restore. IDs are now derived from the key
  combo itself, so a given key always maps to its own current action.

## 0.1.17

### Fixes

- **External bars now see all focus changes, not just clicks and Alt+Tab.**
  Focus changes triggered by `lwm focus left/right`, workspace switches, and
  similar keyboard commands were silently swallowed by the IPC event stream,
  so any custom bar showing the current window title would go stale until you
  clicked something. They fire correctly now.

### Docs

- **IPC events reference** (`agent_docs/ipc-events.md`) updated for v0.1.17:
  documents the previously undocumented per-column `mode` field on
  `LayoutChanged` (vertical vs tabbed), clarifies that `lwm subscribe`
  consumes the `Subscribed` ack frame internally, adds a Yasb custom-widget
  config snippet that needs no plugin code, and adds a checklist for daemon
  developers wiring new state changes into the event stream.

## 0.1.16

### Improvements

- **Smooth animations for Chromium and Electron apps (Preview).** Chrome,
  Edge, Slack, Discord, Beeper, Spotify, VS Code, Cursor, Firefox / Zen,
  and Windows Terminal Preview now glide through layout transitions
  instead of stuttering. Replaces the v0.1.10 landing nudge, which only
  cleaned up after the animation finished. The 1px wobble during scrolls
  and the first-frame stall after the landing are both gone.

  Animations stay smooth across:

  - Column scrolls with multiple Chrome / Electron columns visible
  - Off-screen columns scrolling into view
  - Tab cycling inside a tabbed column
  - Rapid back-to-back scrolls (one transition can preempt another
    cleanly mid-fade)
  - Pause, reload, display change, drag cancel, and window close
    mid-animation

  **Default is off in this release.** Enable in Settings → Behavior →
  "Smooth Chromium animations", run `lwm ghost enable`, or add
  `swap_chain_ghost_animation = true` under `[behavior]`. If nothing
  breaks during the opt-in window, the default flips on in v0.1.17.

  **Known limitations:**

  - The focused window keeps using the original animation path. This
    avoids a Windows quirk where the focus-restore call can land on a
    temporarily-hidden window. Every other window in the same transition
    still gets the smooth path.
  - Cross-monitor moves are not animated through the new path. They use
    the v0.1.15 path, which already looked fine for that case.

## 0.1.15

### Improvements

- **Tab strip action affordances.** Tabbed columns now behave like browser
  tabs: hover close-X, middle-click to close, right-click context menu, and
  inline rename. No more `Ctrl+Alt+W` as the only way to remove a single tab.

  - **Hover close-X** with a Fluent-style tooltip. Narrow tabs ellipsize
    first, then hide the icon, then hide the close-X (right-click still
    works at any size).
  - **Middle-click closes** the tab, same as the X.
  - **Configurable close action.** `[behavior].tab_close_action` (Settings →
    Behavior) sets what the X and middle-click do: `close_window` (default,
    browser-style) or `untab` (rip the tab into a new vertical column to
    the right). Right-click menu items always carry their literal action.
  - **Inline rename.** Right-click → "Rename tab…" *or* double-click a tab
    title turns the tab into an in-place editor: a pill popup over the
    tab with the icon, the title in an embedded text field, and a save
    check on the right. Enter or check commits; Esc or click-away cancels.
    Empty submission clears the override (live title returns). Max 128
    UTF-8 bytes. Overrides are keyed by HWND so they survive workspace
    moves, untab, and re-tab, and persist across daemon restarts.
  - **Tab-strip font + icon sizing** now matches Win11 Terminal / Edge:
    Segoe UI ~12 px char height and ~16 px icon at the default 28 px
    strip. Both scale with strip height.
  - **About page** now shows the running version (was hardcoded `0.1.0`).

  **Implementation notes**
  - Close handling is daemon-internal (no new IPC variant; `IPC_PROTOCOL_VERSION`
    stays at 2). Untab reuses the v0.1.14 `pending_tab_focus` machinery; no
    new core_layout operations.
  - The rename popup is a uniform-alpha layered top-level window on a
    dedicated thread, with DWM rounded corners for AA edges. Rename target
    is captured by HWND at spawn (not by tab index), so column mutations
    during the popup's lifetime can't retarget the override. The tab icon
    is `CopyIcon`'d so the popup is independent of source-window lifetime.
  - The check-button tooltip reuses the strip's tooltip pipeline, so it
    matches the close-X tooltip exactly.

## 0.1.14

### Improvements

- Add **tabbed columns** — toggle a column between vertical stacking and a clickable tab strip with `Ctrl+Alt+T`. Inspired by niri's headline Linux feature; the *combination* of tabs and a scrolling viewport is genuinely 1-of-1 on Windows today (komorebi's `stackbar` is a static container, GlazeWM has nothing).

  **Using tabbed columns**
  - `Ctrl+Alt+T` on the focused column toggles between vertical-stack mode (the default) and tabbed mode, where only the active tab fills the column rect and the rest sit in a strip above
  - `Ctrl+Alt+J` / `Ctrl+Alt+K` cycle the active tab — the existing intra-column focus keys do double duty, so there are no new bindings to learn
  - Click any tab in the strip to activate it; the click is a real focus change, so the border, foreground state, and IPC events all follow
  - Tab titles update live as windows rename themselves (Chrome navigations, Slack channel switches, terminal `cd`s)
  - Tab icons refresh every couple of seconds so notification-badge swaps in Discord, Slack, etc. propagate without manual interaction
  - The active-tab highlight slides between tabs over a 150ms ease-out animation when you cycle
  - A tabbed column with one window auto-reverts to vertical mode (a 1-tab tabbed column is visually identical anyway); minimizing the active tab falls back to the next visible one so the column always renders something

  **Drag-and-drop (Chrome semantics)**
  - Drop a window anywhere on a tabbed column — body or strip — and it appends at the rightmost position and becomes the active tab ("the tab I just added goes to the right and that's what I want to see")
  - The drag-preview ghost spans the entire column rect when hovering a tabbed target rather than a per-slot rectangle, so the drop zone reads as "this whole column" instead of misleading vertical-stack semantics
  - The strip stays pinned through the entire drag — including cross-column drags that briefly focus a Vertical column on the way (it falls back to rendering the workspace's first tabbed column so it never flickers in and out)
  - The dropped window lands at its tab position without a smoothed slide

  **Appearance and configuration**
  - Strip height, background colour, active/inactive text colours, active-tab background, and opacity are all configurable from `[appearance]` (`tab_strip_height`, `tab_strip_bg`, `tab_strip_active_bg`, `tab_strip_active_text`, `tab_strip_inactive_text`, `tab_strip_opacity`) and surfaced in the WebView Settings UI alongside the border controls, with a divider rule separating the strip section from the border-position field
  - The strip's corner radius matches Win11's window radius automatically and tab buttons round to a slightly smaller inner radius for outer > inner parity; the gap between strip and window content reuses the workspace's inter-element `gap` value so the tabbed area visually rhymes with adjacent columns

  **Persistence and lifecycle**
  - Tabbed mode (and which tab is active) survives daemon restart via the existing `StateSnapshot` JSON
  - Existing v0.1.13 configs round-trip cleanly with `mode = vertical` defaults — no migration needed
  - The strip hides during fullscreen, pause, and on workspaces with no tabbed column, and repositions per animation frame so it tracks the column rect smoothly through workspace switches and monitor changes

  **For bar integrators and scripters**
  - New IPC commands: `ToggleTabbed` (no payload) and `SetActiveTab { column, tab }` — the latter is what the strip's click handler synthesizes internally, with `(monitor, workspace_idx, column_idx)` captured at draw time so click dispatch doesn't race with focus changes
  - New CLI subcommand: `lwm toggle-tabbed`
  - `lwm subscribe --events layout` now emits an additional `ColumnSummary.mode` field on every `LayoutChanged` event — either `{"type":"vertical"}` or `{"type":"tabbed","active_idx":N}`. `IPC_PROTOCOL_VERSION` is bumped from 1 to 2; v1 clients (no `mode` key) still parse cleanly via `serde(default)`

  **Implementation notes (for the curious)**
  - The strip is a Win32 `WS_EX_LAYERED` window with GDI text rendering (`Segoe UI`, DPI-scaled, ellipsis on overflow, automatic font-link fallback for CJK/emoji via Microsoft YaHei / Yu Gothic / Malgun Gothic / Segoe UI Emoji)
  - Anti-aliased rounded fills via per-pixel alpha compositing (`UpdateLayeredWindow` with `AC_SRC_ALPHA`, 4×4 supersampled coverage); no GDI+ dependency
  - Click hit-testing uses `WM_LBUTTONDOWN` with a per-pixel alpha-byte fixup so layered-window hit-testing works regardless of blend mode; `WM_MOUSEACTIVATE → MA_NOACTIVATE` keeps the strip from stealing focus when clicked; `LoadCursorW(IDC_ARROW)` ensures the standard pointer instead of the daemon's busy cursor
  - Icon retrieval falls through `WM_GETICON` (`ICON_SMALL2` → `ICON_SMALL` → `ICON_BIG`) with `GCLP_HICONSM` / `GCLP_HICON` class fallbacks; title-change notifications come from an `EVENT_OBJECT_NAMECHANGE` (`0x800C`) WinEvent hook

  **Hotkey divergence from the original spec:** the planning roadmap proposed `Ctrl+Alt+T` + `Ctrl+Alt+[` / `Ctrl+Alt+]` (cycle) + `Ctrl+Alt+Shift+T` (untab); the brackets are already `move_window_left/right` and the `J/K` cycling makes the others redundant, so v0.1.14 ships with one new binding total

## 0.1.13

### Improvements

- Add an IPC pub/sub event subscription channel for external bars (Yasb, Tauri/Electron-based custom bars, eww). `lwm subscribe` opens the named pipe, sends `IpcCommand::Subscribe { events }`, and streams newline-delimited JSON `IpcEvent` frames to stdout — pipe into `jq` for ad-hoc inspection or wire into a status bar to re-render on each event. Five event kinds: `WorkspaceChanged`, `FocusedWindowChanged`, `LayoutChanged`, `ConfigReloaded`, `Heartbeat` (every 30s of silence). Filter at the daemon level via `--events workspace,focused_window` or omit for "all kinds". The handshake is atomic: when the daemon receives `Subscribe`, the broadcast `Receiver` and a snapshot of current state are constructed in the same `AppState` mutex critical section, so no event between handoff and stream-start can be lost. Capacity is 256 buffered events per subscriber; a subscriber that lags further behind receives `IpcEvent::Lagged { skipped }` and should reconnect for a fresh snapshot. `LayoutChanged` carries inline column structure (`window_ids`, `width_px` per column) so bars don't need a follow-up `QueryWorkspace`. Sender-side signature dedup prevents the per-frame animation spam: only structurally-distinct settled layouts emit. The protocol is mode-switching: after the `Subscribed` ack frame (tagged with `status`), every subsequent frame is an `IpcEvent` (tagged with `type`) — clients must transition parsers. Documented in `agent_docs/ipc-events.md` with sample clients (Rust, Python, Yasb recipe). Backwards compatible: existing CLI users never send `Subscribe` so the request/response path is unchanged

## 0.1.12

### Reliability

- Add `leopardwm-watchdog.exe`, a tiny supervisor process that wraps the daemon. `lwm run` now spawns the watchdog by default; the watchdog spawns the daemon as its child and `wait()`s. On a clean exit (`lwm stop`, normal shutdown), the watchdog exits with the same status. On a non-zero / panic exit, the watchdog calls `uncloak_all_visible_windows()` from `platform_win32` directly (no IPC needed) so any windows the daemon had cloaked off-screen become visible again, then auto-restarts the daemon and surfaces a Win10/11 toast ("LeopardWM recovered — the daemon crashed and was restarted automatically") via `ToastNotificationManager` with a registered AppUserModelID. Crash-loop budget: 3 abnormal exits within 60s causes the watchdog to give up, surface a warning toast ("LeopardWM disabled — run `lwm doctor`"), and exit so the user can investigate (`%TEMP%\leopardwm-daemon.err.log`). Prior to this, a hard daemon panic could leave windows cloaked off-screen until the user ran `lwm panic-revert` from another terminal — the watchdog closes that window. `lwm run --no-watchdog` opts out for development. The watchdog binary is bundled into the MSI installer, the GitHub-Releases zip, and the Scoop manifest's install directory (it's not shimmed onto PATH because users don't invoke it directly — `lwm run` finds it as a sibling of the CLI binary). The watchdog also installs itself into a Job Object with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so the daemon dies with the supervisor (no orphaned daemon if the watchdog process is killed). The toast renders on a worker thread wrapped in `catch_unwind` with explicit `CoInitializeEx(MTA)` for WinRT, so a notification failure cannot take down the supervisor. Caveat: maximizebox restoration on hard `taskkill /F` of the daemon falls outside the watchdog's reach (the maximizebox set is process-local to the daemon); for that scenario, run `lwm panic-revert`. Most daemon panics fire the in-process panic hook, which handles maximizebox before exit

### Improvements

- Per-window focus-border corner radius. Trusts `DWMWA_WINDOW_CORNER_PREFERENCE` only when the app has *explicitly* opted into a non-default value: `DWMWCP_DONOTROUND` → 0 px / square, `DWMWCP_ROUNDSMALL` → 4 px, `DWMWCP_ROUND` → 8 px. Apps that report `DWMWCP_DEFAULT` (the value every app gets unless it overrides) fall back to the 8 px Win11 default — but apps like Firefox / Zen Picture-in-Picture report DEFAULT while drawing their own non-DWM-composited square frame, so a per-rule `corner_style = "square" | "rounded" | "small_rounded"` override is the escape hatch. The default config now ships with `[[window_rules]] match_class = "MozillaDialogClass", corner_style = "square"` as a working example users can edit or remove
- Surface `corner_style` in the Settings WebView. The Window Rules table now has a **Corners** column with `Auto` / `Square` / `Rounded` / `Small rounded` values, round-tripping through save/load alongside the existing class/title/executable/action fields. `Auto` (the default) is omitted from the saved TOML so existing rules without `corner_style` round-trip unchanged

## 0.1.11

### Improvements

- Add a short `lwm` CLI alias alongside `leopardwm-cli`. Same source, same behavior — just a faster name to type. Both binaries are shipped in the MSI installer, the GitHub-Releases zip, and on PATH after install. The full `leopardwm-cli` name remains the canonical reference in docs and command examples
- Forward `Win+Ctrl+Left` and `Win+Ctrl+Right` to LeopardWM workspace prev/next. Hijacks Windows' native Virtual Desktop switch shortcut so the user's existing muscle memory drives LeopardWM workspaces directly, with cycle wrapping (workspace 1 ← Win+Ctrl+Left from workspace 9, etc.). New IPC commands `WorkspacePrev` and `WorkspaceNext`, hotkey command names `workspace_prev` / `workspace_next`. Both are in the default `[hotkeys]` section — rebind freely if you want native VDs back
- Add an in-app update notifier. The daemon polls the GitHub Releases API once on startup (after a 30-second delay) and once per day, comparing the latest tag against `CARGO_PKG_VERSION` via semver. When a newer release is observed, the tray's "Check for Updates" menu item relabels to `Update available: vX.Y.Z`; clicking opens `https://github.com/jcardama/LeopardWM/releases` in the browser. No auto-download, no telemetry beyond the single anonymous HTTPS GET to `api.github.com`. Opt out via `behavior.check_for_updates = false` in `config.toml`. Useful for users on standalone-MSI installs; users on winget/Scoop continue to get updates natively via `winget upgrade` / `scoop update`

### Distribution

- Add MSI installer built via `cargo wix` from `wix/main.wxs`. Installs to `C:\Program Files\LeopardWM\bin\` and adds the bin folder to system PATH so `leopardwm-cli` is callable from any terminal. Re-running a newer MSI upgrades in place (WiX `MajorUpgrade` with `Schedule='afterInstallInitialize'`); same-version reinstall is also allowed (`AllowSameVersionUpgrades='yes'`). The fixed `UpgradeCode` GUID is constant forever — changing it would break upgrade behavior. Release workflow now publishes both the existing `LeopardWM-X.Y.Z-x86_64-windows.zip` and `LeopardWM-X.Y.Z-x86_64.msi`, plus a `checksums.txt` with SHA256 sums (used downstream by winget/Scoop manifests)

## 0.1.10

### Internal

- Add a two-layer regression guard so the BorderFrame/OverlayWindow mouse-lag class of bug cannot silently reappear: a `#[cfg(test)] panic!()` at the top of `BorderFrame::new` and `OverlayWindow::new` catches anyone constructing either from a `platform_win32`-internal test, and a new `test_app_state_skips_border_frame_under_cfg_test` daemon test asserts `state.border_frame.is_none()` and `state.paused` after `AppState::new_with_config` — fails immediately if the `cfg(test)` gate at `state.rs:370` is ever removed
- Skip `BorderFrame::new()` under `#[cfg(test)]` so daemon test setup no longer creates a real `WS_EX_LAYERED` DWM-composited window + message-pump thread per `AppState`. With ~150 daemon tests running in parallel, the live composited surfaces (cursor included) all serialized through DWM, visibly lagging the user's mouse for the 10 s test run. Removing the per-test border window dropped the daemon suite from 9.65 s to 0.73 s — a 13× speedup — and the cursor stays smooth throughout `cargo test --all`
- Default `AppState` to `paused = true` under `#[cfg(test)]` so the placement worker no longer calls `apply_placements` with placeholder hwnds (100, 200, 300, 800, …) during `cargo test`. Those values can collide with real running window handles, and the resulting `IsWindow` / `SetWindowPos` / `DwmGetWindowAttribute` calls block on the user's live DWM compositor — visibly lagging the mouse for the duration of the test run. Tests that exercise the apply_layout pipeline (toggle-pause flows, injected-behavior worker tests, snap-config reload) opt back in with `state.paused = false`. Side-effect: removes the `test_cmd_reload` parallel-contention flake — the worker is no longer spawned at all, so the 5000 ms timeout race goes away

### Bug Fixes

- Fix the focus border racing ahead of windows during workspace switches, move-to-column, expel, and drag-merge animations — `compute_window_layout_rect` returned the post-transition (final) rect for managed tiled windows even mid-transition, so the border snapped to the destination on frame 1 while the windows themselves interpolated frame-by-frame, yielding a visible "border-leads-windows" lag. The function now applies `apply_transition_interpolation` against the active `layout_transition` (if any) before returning, so the border tracks the same eased interpolated rect the worker is sending each frame
- Fix the `MovedOrResized` swap-chain guard masking real displacements — the chrome-rect cross-check used a position-only 30 px epsilon while the DWM path used 20 px, so a real 25 px displacement (small drag, theme/DPI nudge that genuinely moved the window) was treated as a swap-chain artifact and silently swallowed. Both paths now use the same 20 px epsilon: the chrome rect from `GetWindowRect` is converted to its visible-frame equivalent by subtracting `get_window_invisible_insets` (the cached DWM transparent-resize-border, ~7 px on Win10/11), and the comparison is done in the same coordinate space as the layout rect. New `get_window_invisible_insets(WindowId)` exposed from `platform_win32::placement` for this purpose
- Fix the `apply_layout` fast-path being silently disabled after every workspace switch — `last_placed_layout_rects` accumulated entries for windows that were removed from the active workspace (workspace switch, expel-to-workspace, manual close mid-animation) but never drained, so `placements.len() != last_placed_layout_rects.len()` and the placement-unchanged short-circuit was skipped, falling back to the full sync `SetWindowPos` path on every focus shift. The fast-path now retains only entries whose hwnd is in the current `all_placements` before checking for changes, so workspace switches and removals no longer permanently disable the fast-path

- Fix the focus border leaving a 1 px gap from the window edge after the show_border switch from DWM-tracking to layout-rect-tracking — `border::reposition` (the DWM-tracking path) compensates for the 1 px transparent resize border included in `DWMWA_EXTENDED_FRAME_BOUNDS` by shrinking the rect on each side; `border::show_at_rect` (the layout-rect path) was missing that compensation, so the border drew 1 px outside the visible window edge for every managed tiled window. `show_at_rect` now mirrors the same shrink for `BorderPosition::Outside` so the border sits flush with the content edge again
- Fix off-screen columns peeking 1-2 px through the right/left outer-gap area at rest — the natural strip-flow position for an `OffScreenRight` column at the boundary lands at `viewport.x + viewport.width - outer_right` (i.e. `outer_right` pixels INSIDE the viewport), and DWM cloaking is fundamentally racy enough that the leftmost off-screen column's first few pixels would visibly leak. `compute_non_fullscreen_placements` now clamps `OffScreenRight` columns to `screen_x >= viewport.x + viewport.width` and `OffScreenLeft` columns to `screen_x + eff_width <= viewport.x`, pushing them past the viewport edge. The clamp/no-clamp boundary aligns exactly with the cloak/uncloak transition in `apply_placements`, so a column transitioning OffScreen → Visible has its position jump and its uncloak commit in the same `DeferWindowPos` batch — the user only ever sees the column appear at its natural visible-edge position
- Fix random scheduled-task PowerShell windows reflowing the layout every 5 minutes — Windows scheduled tasks that run PowerShell scripts (Corsair, Defender, third-party tools) briefly create a `ConsoleWindowClass` window with the executable path as its title before they finish initializing, even when invoked with `-WindowStyle Hidden`. The daemon's WinEvent hook caught the brief `Created` event and tiled it, and ~140 ms later when the script terminated the `Hidden` event reflowed the layout again. `Created` now skips `ConsoleWindowClass` windows whose title equals the executable path or ends with `.exe` (a clear "this window has not finished initializing" signal); a real interactive PowerShell user is recovered on `Focused` once it has set a real title (e.g. "Administrator: Windows PowerShell"), via the same redispatch-as-Created pattern that handles tray-restored apps
- Fix the focus border missing the very first frame of an animation — the post-frame `tick + show_border` reorder synced frames 2+ to the worker's vsync, but frame 1 was painted before any `AnimationFrameApplied` arrived. `send_animation_frame` now updates the border immediately after queueing the worker frame, so both SetWindowPos calls commit before the same DwmFlush vsync and the border is in lockstep from frame 1 onward
- Fix the focus border tracking stale DWM bounds when a managed tiled window has no current placement (mid-minimize, transient mid-removal) — `show_border`'s tiled-window path now hides the border in this state instead of falling through to `frame.show(hwnd)`, which would leave a colored frame floating where the window used to be
- Make the random-focus-stealing suppression more robust — bumped the input-recency threshold from 500 ms to 1500 ms so that a `Focused` event delivered through the WinEvent hook -> tokio mpsc -> daemon mutex pipeline cannot miss a real Alt+Tab or click under daemon load. `GetLastInputInfo` failure now fails closed (no auto-scroll) instead of restoring the pre-fix random-scroll behavior
- Fix focus events draining for seconds after rapid Ctrl+Alt+Right/Left presses stop — every hotkey ran a synchronous `apply_layout` on the daemon mutex, costing ~100–200 ms per call (sync `SetWindowPos` over every placement, `DwmFlush` round-trip, size-violation queries against DWM, plus the sticky-compositor `(w-1 → w)` nudge per Chromium/Firefox/Cascadia window) and serializing every queued event behind the previous one. `apply_layout` now fast-paths when every placement matches `last_placed_layout_rects`, so focus shifts within the already-visible range return in microseconds and the input-tail lag is gone
- Fix the visible 1 px wobble on Zen / Slack / Cascadia / Beeper on every focus shift, drag, or window event — the `(w-1 → w)` sticky-compositor nudge fired on every `apply_layout` landing pass when its only job is to repair swap-chain desyncs after a rapid async-frame burst. The nudge now runs only after an actual scroll or layout transition completes (gated by a `post_animation_nudge_pending` flag set in the post-animation landing pass at `main.rs`); routine applies skip it entirely
- Fix `MovedOrResized` snap-back chasing stale `DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS)` for Chromium/Firefox/Cascadia under the swap-chain-stale bug — DWM reports the visual content position (where the compositor is rendering) rather than the chrome HWND position when the renderer falls behind, which can read tens to thousands of pixels off after a rapid async burst even though the window has not moved. The handler now cross-checks against `GetWindowRect` (the OS-tracked chrome rect, immune to compositor state) with a position-only 30 px epsilon — if the chrome HWND is at the expected layout position but DWM disagrees, we treat it as a swap-chain artifact and skip the snap-back
- Fix tray apps that boot in a minimized state (Raw Accel, Discord, Spotify with "minimize to tray") never entering the managed set until the user manually triggered a refresh — `enum_windows_callback` skips `IsIconic` windows during startup enumeration. The `WindowEvent::Restored` handler used to drop unmanaged restores on the floor; it now re-dispatches them as `Created` events so the standard rule/tile pipeline picks them up the first time the user actually brings them on screen
- Fix `cargo test` lagging the user's mouse and retiling real windows when run alongside a live daemon — daemon-level tests use placeholder hwnds (100, 200, 800, …) that can collide with real HWNDs on the running system, and the `AttachThreadInput` path inside `set_foreground_window` was attaching to those real threads' input queues. `set_foreground_window` is now skipped under `#[cfg(test)]`; internal state-tracking still runs so test assertions pass
- Fix windows not snapping back after a small drag or in-preset resize — the new `apply_layout` fast-path correctly saw "placements unchanged" when `snap_column_width_to_preset` rounded the resize to the same preset bucket, or when a same-column drop reinserted the window at the same slot. The window stayed wherever the user released it because no `SetWindowPos` was ever fired. `MoveSizeEnd` now evicts the affected hwnd from `last_placed_layout_rects` at the top of the handler, so every drop path (`snap_back_tiled`, `execute_window_merge`, `finalize_drag_merge`, `handle_resize_complete`) forces a full re-apply that physically returns the window to its layout slot
- Fix random focus stealing scrolling the layout to a window the user did not request — when an external app fires `EVENT_SYSTEM_FOREGROUND` (notifications, app-internal focus shuffle, background process taking foreground), the daemon's `Focused` handler ran `ensure_focused_visible_animated` and yanked the viewport to the new window. The handler now consults `GetLastInputInfo`; with no user input in the last 500 ms the focus event is treated as spurious — internal focus tracking and the border still update, but the auto-scroll is skipped, so a stray foreground change no longer hijacks the scroll position
- Fix the focus border drifting away from the window after drag snap-back / resize / scroll landing — `show_border` was falling through to `frame.show(hwnd)` which queries `DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS)` for the target window's current bounds. Those bounds lag the SetWindowPos commit by 1–2 vsyncs, so the border ended up at the window's pre-move position for a few frames. For managed tiled windows the layout rect is now authoritative — `show_border` always reads it directly from `compute_window_layout_rect` regardless of transition state. Floating windows still go through `frame.show(hwnd)` because their position is the user's, not a layout slot
- Fix the focus border scrolling at a different framerate than the windows during a smooth scroll, producing visible choppiness — the `AnimationFrameApplied` handler updated the border *before* `tick_animations`, so the border's SetWindowPos for frame N committed at vsync N+1 (one frame after the worker's window updates landed at vsync N). The handler now ticks first, repositions the border to the next interpolated state, then dispatches the next worker request — both updates queue for the same DwmFlush vsync and arrive on screen together

## 0.1.9

### Improvements

- Add "Start with Windows" toggle in Settings (Behavior section) and tray menu — surfaces the previously CLI-only `leopardwm-cli autostart enable|disable` as a one-click option backed by `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`. Registry-backed (single source of truth, shared with the CLI command); the daemon resolves its own path via `current_exe()` so the value points at the binary that wrote it. Refuses to enable when the resolved binary lives under `%TEMP%` to prevent persisting paths that vanish across reboots. New IPC commands `GetAutoStart` / `SetAutoStart` and `IpcResponse::AutoStartState` for external clients

## 0.1.8

### Improvements

- Hide focus border in fullscreen mode — the active window highlight border is now automatically hidden when a window is fullscreened (Ctrl+Alt+Shift+F) and restored when exiting fullscreen
- Suppress border and drag ghost while paused — focus border hides when tiling is paused and restores on resume; drag ghost overlay is suppressed during pause and any visible ghost is dismissed on pause toggle

### Bug Fixes

- Fix unequal height distribution after minimizing — when a window is minimized from a multi-window column, stale `window_min_heights` constraints on sibling windows could pin them to their old sizes instead of redistributing evenly; `mark_minimized` now clears min-size constraints for all column siblings
- Fix drag ghost showing wrong height with minimized windows — ghost overlay now counts only visible (non-minimized) windows when computing slot height, and converts the raw slot index to a visible-window index so the ghost position is correct when minimized windows precede it
- Fix focus drift after animated commands (expel, move, etc.) — `SetWindowPos` during animation could trigger spurious OS focus events that silently overrode `focused_column`, causing subsequent resize/width commands to operate on the wrong column; the animation landing pass now re-syncs OS foreground to match the workspace's intended focus
- Skip focus border on ignored windows — `show_border` now checks that the target hwnd is actually managed before drawing, preventing the border from appearing on windows matched by ignore rules (e.g. Steam Friends List)
- Fix Slack/Spotify (and other Electron-style apps) overflowing their column boundaries — width-violation detection in the placement layer was using the global border-inset cache, which goes stale when an app changes how it renders its client frame at runtime. The frame-vs-frame math `actual_w > requested + cached_insets` then silently cancelled out, the violation was never reported, and the column was never widened. Detection now compares `DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS)` (the actual visible content rect) directly against the layout engine's requested rect, immune to cache staleness, and evicts the stale insets on any mismatch so the next `SetWindowPos` re-queries DWM
- Add symmetric height-violation detection — windows that enforce a minimum height (e.g. Spotify, large media players) are now detected and propagated to the layout engine via a new `window_min_heights` map; the layout engine pins min-height windows to their minimum and distributes the remainder among flexible windows by weight, with the last window honoring its own minimum even when rounding eats pixels. Replaces the per-frame "Min-size fixup" band-aid that ran for ≥2-window columns and never informed the layout engine
- Apply size-violation corrections on the same frame — after detection propagates min-width/min-height constraints, `apply_layout` now triggers a single guarded re-apply (via `reapplying_after_violation`) so the corrected layout lands on the current frame instead of waiting for the next user-triggered event. Inner re-apply errors propagate to the caller so daemon-paused states from a timed-out worker can't hide behind a successful outer apply
- Display-change handler now also clears `min_heights` alongside `min_widths` — height constraints learned under one DPI/theme metric set could otherwise survive into the next state and distort intra-column distribution
- Fix Chromium/Electron/Firefox windows getting stuck with broken internal viewports after rapid column scrolling — Beeper, Slack, Spotify, TradingView, Zen and similar apps previously required an app restart to recover their render target size after a rapid Ctrl+Alt+H/L burst. Root cause was a DirectComposition swap-chain desync: animation frames used `SWP_ASYNCWINDOWPOS`, the target app's UI thread coalesced the rapid position messages, and the final sync landing pass arrived with the same rect as the last async frame so the compositor saw "no size change" and never rebuilt its swap chain. The sync landing pass now sends a one-frame `(w-1 → w)` `SetWindowPos` pair for windows matching `Chrome_WidgetWin_1` / `MozillaWindowClass` / `CASCADIA_HOSTING_WINDOW_CLASS`, forcing a real size delta the compositor observes and rebuilds around. Re-checks `IsWindow` and the class name between the pair so HWND recycling cannot resize an unrelated window; logs a warning if the restore leg fails (the next apply will correct the 1px strand)
- Fix cascading full retiles during heavy background CPU load (`cargo build`, `cargo test`, any all-cores workload) — `EVENT_OBJECT_LOCATIONCHANGE` fires for many reasons besides actual movement (Z-order changes, DWM composition, focus shuffles, DPI nudges, app-internal size adjustments). The daemon treated all of them as user-initiated moves and snapped the window back via a full `apply_layout`, retiling every window on the active workspace. `AppState` now records the layout rect applied to each window in `last_placed_layout_rects`; the `MovedOrResized` handler queries the window's current visible bounds via `DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS)` and short-circuits the snap-back when actual and expected rects match within 20 px, so only genuine displacements trigger a retile
- Fix off-workspace windows being yanked onto the active workspace during transient apply timeouts — when the apply-layout worker exceeded its timeout (common under heavy background CPU), the recovery pass called the panic-grade `uncloak_all_visible_windows()`, which enumerates every top-level window on the desktop and moves any parked at the `MoveOffScreen` sentinel back to the primary monitor. That routinely dragged e.g. Spotify on workspace 2 onto workspace 1. `run_visibility_recovery_pass` now keeps only the scoped operations (`restore_windows_moved_offscreen` on managed window IDs, `uncloak_all_managed_windows`); the panic-grade sweep is reserved for the crash/panic hooks where it belongs. `APPLY_LAYOUT_TIMEOUT` is also raised from 1500 ms to 5000 ms so transient CPU stalls don't trigger the recovery path in the first place
- Fix stranded min-size constraints when column composition changes during a daemon stall — the constraint clear on `add_window` / `insert_at` / `remove_window` was eager, so if the subsequent `apply_layout` hit its timeout the column stayed with constraints cleared until the next user event re-triggered detection. Constraint clears now go through a new `pending_min_size_clears` set on `Workspace` drained at the start of both `apply_layout` and `send_animation_frame`; a timed-out worker can no longer leave the column in a stale state. Pending entries are pruned on actual window removal so the set cannot retain references to dead windows
- Fix inflated `min_height` values (2-window columns becoming 75/50 instead of 50/50) detected during CPU pressure — the sync landing pass queried `DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS)` immediately after `SetWindowPos`, but under load the target thread hadn't yet processed `WM_SIZE` so DWM returned stale pre-resize bounds. The violation detector then recorded the oversized rect as a permanent `min_height` constraint, breaking subsequent layouts. A `DwmFlush()` now blocks for one vsync between placement and query, forcing the compositor to present a frame incorporating the new positions; an additional 1.5× sanity cap skips any violation where the reported dimension exceeds the requested size by more than 50 % (almost always a stale-bounds read) and logs a warning
- Fix `cargo test --all` disrupting a live daemon — two platform-layer tests exercised real Win32 APIs against the desktop (`test_uncloak_all_visible_windows_no_panic` called the panic-recovery sweep; `test_uncloak_all_managed_with_invalid_ids` passed literal HWND values that could collide with a real window and move it). Both are now marked `#[ignore]` with an explanatory message; run with `cargo test -- --ignored` for panic-safety verification
- Skip shell-cloaked windows at the `Created` event — suspended UWP frames and windows on other virtual desktops are valid HWNDs with `WS_VISIBLE` but no rendered content. New `is_window_shell_cloaked(WindowId)` wrapper exposed from `platform_win32` keeps them out of the managed set

## 0.1.7

### Bug Fixes

- Fix window duplication across workspaces on config reload — `enumerate_and_add_windows` now checks all workspaces (including inactive ones) before inserting, preventing windows on non-active workspaces from being duplicated onto the active workspace

## 0.1.6

### Improvements

- Extract `workspace_placements()` helper in command handler — deduplicate two identical 11-line blocks in workspace-switch animation code into a single reusable method
- Extract `clear_drag_placeholder()` helper in drag module — deduplicate two identical global placeholder cleanup loops into a single method
- Prune orphaned `window_managed_at` entries — evict tracking entries for windows no longer managed in any workspace, preventing unbounded map growth over long daemon sessions
- Async window positioning during animation — add `SWP_ASYNCWINDOWPOS` to animation frames so hung/unresponsive windows don't stall the vsync-driven animation loop; landing passes remain synchronous for precise final placement. Width violation detection is deferred to the landing pass to prevent false min-width constraints from stale `GetWindowRect` data

## 0.1.5

### Features

- Disable Windows 11 Snap Layouts for tiled windows — removes `WS_MAXIMIZEBOX` from managed tiled windows to prevent edge-drag snapping and the snap layout flyout; style is restored when windows float, leave management, or the daemon exits. Enabled by default (`disable_snap_layouts = true`), opt-out via config or Settings UI
- Allow maximize on tiled windows — clicking the maximize button on a tiled window now lets it maximize normally instead of being snapped back; the next layout operation (e.g., window create/destroy) restores it to tiled position
- DPI-aware gap and border scaling — gaps, outer gaps, and border widths are now automatically scaled per-monitor based on DPI (e.g., `gap = 10` renders as 20px on a 200% DPI display), so spacing appears physically consistent across mixed-DPI setups
- `maximize_column` command (`Ctrl+Alt+M`) — toggle the focused column to fill the viewport width; invoke again to restore original width
- Scroll wheel navigation — hold a configurable modifier (default Ctrl+Alt) and scroll the mouse wheel to cycle focus between windows linearly across columns
- `focus_next` / `focus_prev` commands — traverse windows top-to-bottom within columns, then left-to-right across columns, wrapping around at boundaries
- Configurable scroll modifier in the Hotkeys tab, scroll up/down command mapping in the Gestures tab
- Battery-aware animation toggle — animations automatically disable on battery power or when Windows power saver is active; restored when plugging back into AC
- `center_column` command (`Ctrl+Alt+C`) — centers the focused column in the viewport with smooth scroll animation, regardless of centering mode
- `center_past_edges` layout option — allows center-column to scroll past content boundaries, truly centering first/last columns with empty space on the sides
- CLI `center-column` subcommand for scripting

### Bug Fixes

- Fix window stuck at full viewport width after app fullscreen — viewport-sized width violations (from video players or apps entering their own fullscreen) are now ignored, and maximized tiled windows are restored before placement to prevent SetWindowPos from being silently ignored
- Fix hotkey registration failure cascading to all hotkeys — partial registration now succeeds with warnings instead of the all-or-nothing policy that disabled all shortcuts when any single hotkey was claimed by another app
- Fix `toggle_fullscreen` not animating the transition when entering or exiting fullscreen
- Fix rapid mouse scrolling causing focus border to flicker between windows — physical mouse wheel events are now distinguished from touchpad-injected events via the LLMHF_INJECTED flag
- Harden EVENT_OBJECT_FOCUS handling — verify the window is actually the foreground window before emitting a Focused event, preventing spurious focus switches during scroll

## 0.1.4

### Features

- Windows High Contrast mode support — detects contrast themes and overrides the active border color with the system highlight color (`COLOR_HIGHLIGHT`), matching native Windows behavior
- Settings UI high contrast notice — InfoBar in Appearance tab indicates when border color is overridden; color picker is disabled. Live detection via `forced-colors` media query
- Settings UI forced-colors CSS — full high contrast stylesheet using system colors (Canvas, CanvasText, Highlight, etc.) for sidebar, cards, inputs, and comboboxes
- Startup banner shows high contrast status when active

### Improvements

- Expanded built-in skip classes — WSLg `RAIL_WINDOW`, DWM `Ghost` hung-window placeholders, `#32770` standard dialogs, and `Chrome_RenderWidgetHostHWND` internal Electron render widgets are now ignored at the platform layer
- Additional built-in ignore executables — `CredentialUIBroker.exe` (Windows credential prompts) and `SnippingTool.exe` (screen capture overlay) are now ignored by default
- WM_DISPLAYCHANGE debounce — contrast theme switches fire multiple display change messages with intermediate work areas; a 500ms debounce timer now waits for changes to settle before reconciling monitors
- Reusable InfoBar component — WinUI 3 Fluent Design info bar with four severity variants (informational, success, warning, error) for use across the settings UI

### Bug Fixes

- Fix cumulative column shrinking on display/theme changes — `apply_min_width_constraints` no longer proportionally shrinks flexible columns; constrained columns are widened while others keep their width, preventing the irreversible narrowing cycle
- Fix layout gaps disappearing in high contrast mode — DWM paints visible borders in the normally-invisible frame area; border inset expansion is now skipped in high contrast to prevent adjacent windows from overlapping into gap space
- Fix tiling layout reset on contrast theme switch — HMONITOR handles change during theme transitions even when physical monitors don't; workspaces are now re-keyed by device name instead of being destroyed and recreated
- Fix MovedOrResized snap-backs during theme transitions — events are suppressed while display change is pending to prevent stale border metrics from causing incorrect window positions
- Invalidate animation worker placement cache on display change — prevents stale inset-expanded positions from surviving as cache hits after theme toggles

## 0.1.3

### Features

- Mica backdrop on settings WebView — Windows 11 Mica material shows through the settings window, matching the title bar appearance. Extends DWM frame into client area with transparent WebView2 rendering
- Live theme switching — settings window responds to system dark/light mode changes in real-time via `WM_SETTINGCHANGE`
- Dark mode tray menu — native context menu follows the system theme via `uxtheme.dll` `SetPreferredAppMode`

### Improvements

- Reduced motion detection — respects Windows "Show animations" accessibility setting; snaps windows instantly when disabled
- Smooth layout transition animations — animation worker drives all frames via DwmFlush vsync instead of blocking `apply_layout()` thread, eliminating contention between the two positioning paths
- Skip `SWP_FRAMECHANGED` on cached animation frames — avoids expensive per-window `WM_NCCALCSIZE` on every frame, significant improvement for XAML/Electron windows

### Bug Fixes

- Auto-retile previously-ignored windows on config reload — changing or removing an ignore rule now picks up unmanaged windows
- Fix new windows appearing invisible — animation worker now starts after window events that trigger scroll/layout transitions
- Fix `WM_CLOSE` lifecycle — now properly calls `DestroyWindow` before `PostQuitMessage`, preventing HWND leak
- Fix `apply_win11_theming` to explicitly set dark mode off (value 0) when in light mode, enabling correct theme toggle

## 0.1.2

### Features

- Border resize snap — dragging a window's border now snaps to width/height presets with animated ghost preview overlay
- DWM composition surface preservation — off-screen windows are cloaked via DWMWA_CLOAK to prevent content shifting when scrolling back into view after 10-15+ seconds

### Improvements

- Width violations (min-width enforcement) now detected and fed back from the animation worker, not just the landing pass
- Overlay window exposes `hwnd_raw()` + `reposition_overlay()` for low-latency vsync-aligned updates from animation threads
- `core_layout` crate refactored from monolithic 5200-line file into focused modules (`types`, `animation`, `column`, `workspace`)

### Bug Fixes

- Fix off-screen windows losing DWM composition surfaces after ~15 seconds, causing content to render at wrong offset when scrolled back
- Fix cloaked windows permanently disappearing when switching workspaces or scrolling with centering mode (orphan uncloak on prune)
- Fix empty placement list leaving previously cloaked windows invisible (uncloak all tracked on empty)
- Fix GLOBAL_CLOAKED mutex poison recovery — shutdown/panic cleanup no longer silently skips uncloaking
- Reduce lock contention: Win32 cloak/uncloak calls happen after releasing GLOBAL_CLOAKED mutex
- Remove unused `IsWindow` import from border module
- Remove dead `offscreen_buffer` field from `PlatformConfig`

## 0.1.1

### Features

- Multi-workspace support — up to 9 workspaces per monitor with hotkeys to switch (`Ctrl+Alt+1-9`) and move windows (`Ctrl+Alt+Shift+1-9`)
- Animated workspace switching with continuous vertical scroll (both old and new workspaces scroll in unison)
- Alt+Tab to off-workspace windows triggers animated workspace switch
- Workspace state persisted across daemon restarts
- Tray tooltip shows active workspace number

### Improvements

- DeferWindowPos batching for atomic window repositioning (smoother animations, single DWM recomposition per frame)
- Layout transition animation sends a final frame at t=1.0 to ensure windows land at exact positions
- Minimum window size detection — windows that enforce a minimum height (e.g., Telegram) no longer overlap neighbors in stacked columns

### Bug Fixes

- Fix scroll offset clamping after minimize — cancel stale animations and clamp to non-negative values
- Fix duplicate WindowID check in `insert_column_at` preventing cross-monitor drag corruption
- Fix fullscreen placements emitting offscreen moves for minimized floating windows
- Fix `equalize_column_widths` animation overwriting reclamped scroll offset
- Fix invalid HDWP use after `DeferWindowPos` failure (Win32 already frees the handle)
- Fix `EndDeferWindowPos` failure now falls back to individual `SetWindowPos` calls
- Fix min-size fixup pass skipping windows that failed positioning
- Clear stale placement cache when placements list is empty
- Fix `focus_new_windows` not updating `focused_monitor` and `previous_focused_hwnd` for floating windows
- Clear `previous_focused_hwnd` on window Destroyed/Hidden events to prevent stale focus
- Fix `MoveToWorkspace` floating using canonical workspace rect instead of Win32 lookup, with rollback on failure
- Fix drag target workspace verified before removing window from source, preventing window loss
- Fix `snap_back_tiled` using drag's source workspace index instead of active workspace index
- Fix floating window coordinate clamping to target work area on cross-monitor move
- Fix monitor removal migration using proper source→target coordinate translation (source info still available)
- Preserve minimized state for windows migrated during monitor removal
- Rename settings UI labels from "Move to WS N" to "Move to Workspace N"

## 0.1.0

Initial release — a scrollable tiling window manager for Windows.

### Features

- Scroll-first tiling with horizontal strip layout and vsync-aligned smooth scrolling
- Multi-monitor workspaces with monitor-aware focus and window movement
- Global hotkeys with `Ctrl+Alt` base modifier and live config reload
- Touchpad gestures with configurable swipe actions
- Drag-and-drop column reorder and Shift+drag window merging
- Width and height presets with column/row equalization
- Floating and fullscreen toggles per window
- Window rules — match by class, title, or executable to tile, float, or ignore
- WebView-based settings GUI accessible from the system tray
- Session persistence — workspace state survives daemon restarts
- System tray with pause, reload, settings, diagnostics, and quick toggles
- Built-in diagnostics via `leopardwm-cli doctor`
- Safe mode for troubleshooting (`--safe-mode`)
- Autostart via Registry (`leopardwm-cli autostart enable`)
- Built-in ignore rules for system dialogs (SmartScreen, UAC, Windows Installer)
