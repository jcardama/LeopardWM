//! Single source of truth for the generated config-file template shared by
//! the daemon (first-run config) and the CLI (`config init` / profiles).

/// Per-profile values spliced into the shared config template; `None` keeps the default.
#[derive(Debug, Clone, Copy, Default)]
pub struct TemplateOverrides {
    pub gap: Option<i32>,
    pub outer_gap: Option<i32>,
    pub centering_mode: Option<&'static str>,
    pub profile_name: Option<&'static str>,
}

/// Render the default commented config template (no overrides).
pub fn render_default_config() -> String {
    render_config(&TemplateOverrides::default())
}

/// Render the commented config template with the given profile overrides applied.
pub fn render_config(overrides: &TemplateOverrides) -> String {
    let gap = overrides.gap.unwrap_or(10);
    let outer_gap = overrides.outer_gap.unwrap_or(10);
    let centering_mode = overrides.centering_mode.unwrap_or("center");
    let header = match overrides.profile_name {
        Some(name) => format!("# LeopardWM Configuration — {name} profile"),
        None => "# LeopardWM Configuration".to_string(),
    };
    let hotkeys = super::hotkeys::render_template_block();

    format!(
        r#"{header}
# https://github.com/jcardama/LeopardWM

[layout]
# Gap between columns in pixels
gap = {gap}

# Outer gaps at the edges of the viewport in pixels
outer_gap_left = {outer_gap}
outer_gap_right = {outer_gap}
outer_gap_top = {outer_gap}
outer_gap_bottom = {outer_gap}

# Width presets (fractions of usable viewport width).
width_presets = [0.333, 0.5, 0.667]
# Mouse resize: "presets" (default) or "free".
# mouse_resize = "presets"

# Off-screen columns: "bleed" (default) or "park" to avoid neighboring monitors.
# offscreen_mode = "bleed"

# Which preset new columns open at (1-based index into width_presets).
# 1 = first preset. Out-of-range values fall back to the first preset.
default_width_preset = 1
# Optional 1-based preset index for non-primary monitors (unset = same as default_width_preset).
# secondary_default_width_preset = 2

# Height presets (fractions of column height / weight).
height_presets = [0.333, 0.5, 0.667]

# Centering mode: "center", "just_in_view", or "on_overflow"
# - center: Always center the focused column
# - just_in_view: Only scroll if focused column would be outside viewport
# - on_overflow: Center only when the column is wider than the viewport
centering_mode = "{centering_mode}"

# Center columns when they fit: "off", "single", or "fit".
center_columns = "off"

# Shrink partially visible, unfocused columns to the visible viewport width.
# fit_unfocused = false

# Fill a row with one active tiled column without changing its saved width.
# single_column_full_width = false

[appearance]
# Settings, tray, and daemon notification language: bundled locale filename stem (default "en")
language = "en"

[behavior]
# Automatically focus new windows when they appear
focus_new_windows = true

# Windows opening while LeopardWM runs use "opening" (default), "focused", or
# "cursor" (monitor under the pointer, falling back to the focused monitor).
# Already-open windows discovered at startup or reload/rescan keep their placement.
# Workspace rules select the workspace index on that monitor for live openings.
# Sticky windows keep their existing placement.
new_window_monitor = "opening"

# Fixed-size caption windows: "float" (default) or "tile". Window rules override this.
fixed_size_windows = "float"

# Track focus changes from Windows (sync with Alt-Tab, etc.)
# Changes to focus tracking hooks take effect the next time LeopardWM starts.
track_focus_changes = true

# Log level: trace, debug, info, warn, error
log_level = "info"

# Focus follows mouse (hover to focus)
focus_follows_mouse = false
# With [layout] fit_unfocused, skip hover focus on columns currently shrunk to fit (click to focus)
# focus_follows_mouse_skip_shrunk = false

# Switch to the target workspace when a window rule's open_on_workspace sends a
# new window to an inactive workspace (per-rule switch_to_workspace overrides).
# switch_to_rule_workspace = false

# Keep the PC and display awake while LeopardWM runs
# keep_awake = false

# Hold one modifier to temporarily prevent mouse-driven focus changes.
# Options: none, Ctrl, Alt, Shift, Win, F13 through F24.
# focus_lock_modifier = "none"

# Disable Windows 11 Snap Layouts for tiled windows (also disables maximize button)
# disable_snap_layouts = false

# Check GitHub Releases once a day for a newer version. One anonymous HTTPS GET to
# api.github.com on startup + every 24h. Disable to skip entirely.
# check_for_updates = false

# Animate Chromium / Electron / Mozilla / Cascadia / .NET windows via DWM
# thumbnails instead of per-frame SetWindowPos during column scrolls. Eliminates
# the 1px wobble and renderer stutter on apps that repaint poorly under
# per-frame moves (Chrome, Edge, Slack, Discord, Beeper, Spotify, VS Code,
# Firefox, Windows Terminal, and .NET Framework WinForms/WPF apps).
# Default on since v0.1.18. Set to false to fall back to the legacy
# per-frame SetWindowPos path.
# swap_chain_ghost_animation = false

# Keep visible floating and sticky floating windows in the always-on-top layer
# without activating them, so focusing a tiled window never covers them. They
# leave that layer during fullscreen and overview, and when paused. Default false.
# Requires track_focus_changes = true (the default). Restart LeopardWM after
# changing that setting; turning it off also takes them out of the layer on reload.
# floating_above_tiled = false

# Where newly opened windows go: "new_column" (default, own column to the
# right) or "in_column" (stacked into the focused column).
# new_window_placement = "new_column"

# Plain drag merges a window (default) or reorders its column. Shift drag
# does the opposite, including moves across monitors or rows.
# plain_drag_action = "merge" # "merge" or "reorder"
# Hold these keys and drag with the left mouse button anywhere inside a window
# to move it (niri-style), instead of grabbing the title bar. Examples:
# "Win", "Alt", "Alt+Shift". Exactly these modifiers must be held. "none" disables.
# One-sided names ("LCtrl", "RAlt", "RWin", ...) work too; "Alt" means left Alt,
# and a Shift required by it does not flip plain_drag_action.
# drag_modifier = "none"

# Taskbar buttons: "hide_offscreen" (default, hide inactive workspaces and
# scrolled-offscreen windows), "hide_inactive_workspaces" (keep every button
# on each monitor's active workspace), or "show_all". Floating and minimized
# windows keep their buttons on the active workspace in every mode.
# taskbar_buttons = "hide_offscreen"

# Vertical focus/move at a column edge: "off" (default) stays put, "wrap"
# switches to the adjacent workspace and wraps between 1 and 9, and "clamp"
# stops at the ends. Legacy true and false mean "wrap" and "off".
# With skip_empty_workspaces, clamp focus stops at the first/last stop (occupied
# workspaces plus the one reachable empty workspace).
# workspace_edge_wrap = "off"

# Skip empty workspaces for prev/next, edge-wrap focus, and the strip overview on
# this monitor, keeping one empty workspace reachable: the first after the highest
# occupied workspace, or the lowest empty one when workspace 9 is occupied (none
# extra when all nine are occupied). Tiled, floating and minimized windows count;
# sticky windows do not. Window moves are unaffected.
# skip_empty_workspaces = false

# Switch to the destination workspace when moving the focused window.
# follow_window_to_workspace = false

# At a horizontal strip edge, focus the neighboring monitor or move the focused column there.
# These options are independent of vertical workspace_edge_wrap.
# focus_crosses_monitors = false
# move_crosses_monitors = false

# Wrap focus left/right between the ends of the current row, or between floating
# windows. With focus_crosses_monitors on, a tiled column goes to a neighboring
# monitor first.
# focus_wrap = false

# Floating move and keyboard or wheel nudge distance in logical pixels (1-1000).
# move_step = 50

# Warp the mouse cursor onto the focused window after focus-navigation, tiled
# move, or center column commands (the inverse of focus_follows_mouse). Default false.
# mouse_follows_focus = false

# When a window is fullscreen, carry fullscreen to the next focused window
# (monocle mode) instead of dropping to the tiled layout. Turn off so fullscreen
# only affects the one window it was toggled on. Default true.
# fullscreen_follows_focus = true

[hotkeys]
{hotkeys}
[gestures]
# wheel_swipes = true  # Disable wheel-based swipes without disabling modifier+wheel or native swipes.
# raw_input = false  # Opt in to native Precision Touchpad swipes; restart required.
# Requires Windows three- and four-finger touchpad gestures set to Nothing.
# Touchpad gesture support
enabled = true
swipe_left = "focus_left"
swipe_right = "focus_right"
swipe_up = "focus_up"
swipe_down = "focus_down"
# Startup-only bounded diagnostic capture, in seconds. 0 = off (default).
# Max 120. Requires `lwm stop` then `lwm run`; `lwm reload` does not start a capture.
# Writes %LOCALAPPDATA%\leopardwm\logs\leopardwm-gesture-capture.log and replaces any prior report.
# diagnostic_capture_secs = 0

[snap_hints]
# Visual snap hint overlays during resize
enabled = true
duration_ms = 200
opacity = 128

[animation]
# Animation timing. Durations in milliseconds; 0 = snap instantly.
# easing accepts "linear" | "ease_in" | "ease_out" | "ease_in_out".
layout_duration_ms = 150            # column move / resize / tab changes
workspace_switch_duration_ms = 200  # switching workspaces
scroll_duration_ms = 200            # scrolling a column into view
overview_duration_ms = 150          # overview open/close zoom
easing = "ease_out"
# Skip animations while on battery / Windows power saver (saves power).
# Set false to keep animations on battery. The Windows "show animations"
# accessibility setting is always honored regardless.
reduce_motion_on_battery = true

[overview]
# Overview layout: "grid" (default) shows each workspace as a row of cards;
# "strip" zooms the desktop out, with workspaces stacked vertically and each
# at its own scroll position. Takes effect on next open.
# layout = "grid"
# Workspace overview card bodies (grid layout): "live" (default) shows DWM
# window previews (last frame for windows on hidden workspaces); "snapshot"
# shows a frame captured right before each window left the screen
# (icon until one exists); "placeholder" keeps the static app-icon
# bodies.
# render = "live"
# Background tint opacity: 0 (transparent) to 255 (opaque). Omit to retain
# the grid backdrop mode's default or the strip's opaque background.
# Strip tint blends over the desktop wallpaper: 0 adds no background tint,
# and the area outside the current view stays dimmed with backdrop_color.
# Strip previews stay opaque; strip changes apply on config reload.
# Grid changes take effect on next open.
# Windows transparency effects must be enabled for acrylic translucency.
# background_opacity = 120
# Workspace size relative to the work area (strip layout), 0.1 to 0.75.
# zoom = 0.5
# Color around and between the workspaces (strip layout), as 6 hex digits
# without a leading hash.
# backdrop_color = "262626"

[workspaces]
# Optional display names for workspaces 1-9, by position. Shown in the
# Overview, `lwm query workspace`, and pushed to bars over IPC. Leave an entry
# empty ("") to keep that workspace's number. Omit the list to name nothing.
# names = ["web", "code", "chat", "media"]

[glazewm_compat]
# Enable the local endpoint for YASB's stock GlazeWM workspaces widget.
enabled = false
port = 6123

# Built-in example: Firefox / Zen Picture-in-Picture popups draw their own
# square frame, so we override the focus-border corner style to match. Edit
# or remove freely — corner_style accepts "square" | "rounded" | "small_rounded".
[[window_rules]]
match_class = "MozillaDialogClass"
corner_style = "square"

# Hide or recolor the border for a matching app (independent options).
# [[window_rules]]
# match_executable = "example.exe"
# border = false
# border_color = "4285F4"

# [[window_rules]]
# match_class = "Chrome_WidgetWin_1"
# match_title = ".*DevTools.*"
# action = "float"
# x = 100
# y = 100
# x/y are optional 96-DPI logical-pixel offsets from the opening monitor's
# work-area top-left. An unset axis keeps the window's own position. If either
# is set, both axes are clamped inside the work area; oversized windows align
# to its start on that axis. Only floating rules use x/y.

# Ignore small QQ NT helpers using outer sizes in logical pixels, the same units
# as rule width/height. At 100% scaling these equal the window's pixel dimensions;
# at 150%, 600x450 pixels count as 400x300. Put this before broader QQ rules
# (first match wins). Size limits require a class, title, or executable match
# and apply on admission. Ignored windows are re-evaluated on growth or title
# changes; managed windows stay managed.
# [[window_rules]]
# match_executable = "QQ.exe"
# match_max_width = 400
# match_max_height = 300
# action = "ignore"

# Per-app open behavior: open on a specific monitor ("primary" or a display
# name like "DISPLAY1"), open on a workspace (1-9), pin to a column slot
# (open_in_column, 1-based), set the initial column width (viewport fraction),
# maximize the column, or make the window sticky so it follows you across
# workspaces (add action = "float" for a floating overlay instead of a column).
# [[window_rules]]
# match_executable = "spotify.exe"
# open_on_monitor = "primary"
# open_on_workspace = 5
# switch_to_workspace = true
# column_width = 0.5
# open_maximized = false
#
# [[window_rules]]
# match_executable = "chrome.exe"
# open_in_column = 1
#
# [[window_rules]]
# match_executable = "slack.exe"
# sticky = true

# Let a tiled window get smaller than the minimum size its app asks for, so it
# fits its column. Any matching rule turns this on. Parts of some apps may be
# cut off.
# [[window_rules]]
# match_executable = "Discord.exe"
# ignore_min_size = true
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_render_default_config_has_all_sections() {
        let config = render_default_config();
        for section in [
            "[layout]",
            "[appearance]",
            "[behavior]",
            "[hotkeys]",
            "[gestures]",
            "[snap_hints]",
            "[animation]",
            "[overview]",
            "[workspaces]",
            "[glazewm_compat]",
            "[[window_rules]]",
        ] {
            assert!(config.contains(section), "missing section: {section}");
        }
        assert!(config.starts_with("# LeopardWM Configuration\n"));
        assert!(config.contains("gap = 10"));
        assert!(config.contains("centering_mode = \"center\""));
        assert!(config.contains("\"Win+Ctrl+Escape\" = \"panic_revert\""));
        assert!(config.contains("diagnostic_capture_secs = 0"));
        let section = config
            .split_once("[glazewm_compat]")
            .unwrap()
            .1
            .split("\n[")
            .next()
            .unwrap();
        assert!(section.lines().any(|line| line.trim() == "enabled = false"));
        assert!(section.lines().any(|line| line.trim() == "port = 6123"));
    }

    #[test]
    fn test_render_config_applies_overrides() {
        let config = render_config(&TemplateOverrides {
            gap: Some(12),
            outer_gap: Some(16),
            centering_mode: Some("just_in_view"),
            profile_name: Some("ultrawide"),
        });
        assert!(config.starts_with("# LeopardWM Configuration — ultrawide profile\n"));
        assert!(config.contains("gap = 12"));
        assert!(config.contains("outer_gap_left = 16"));
        assert!(config.contains("outer_gap_bottom = 16"));
        assert!(config.contains("centering_mode = \"just_in_view\""));
        let section = config
            .split_once("[glazewm_compat]")
            .unwrap()
            .1
            .split("\n[")
            .next()
            .unwrap();
        assert!(section.lines().any(|line| line.trim() == "enabled = false"));
        assert!(section.lines().any(|line| line.trim() == "port = 6123"));
    }
}
