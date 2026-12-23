//! Single source of truth for hotkey actions: default bindings, labels, and display groups.

use std::collections::HashMap;

use serde::Serialize;

/// Settings category in display order, independent of IPC and template groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyCategory {
    Focus,
    Move,
    Resize,
    ManageWindow,
    Workspace,
    Monitor,
    #[serde(rename = "leopardwm")]
    LeopardWM,
}

impl HotkeyCategory {
    /// Stable identifier used by Settings and locale keys.
    pub fn id(self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::Move => "move",
            Self::Resize => "resize",
            Self::ManageWindow => "manage_window",
            Self::Workspace => "workspace",
            Self::Monitor => "monitor",
            Self::LeopardWM => "leopardwm",
        }
    }

    /// English fallback heading.
    pub fn label(self) -> &'static str {
        match self {
            Self::Focus => "Focus",
            Self::Move => "Move",
            Self::Resize => "Resize",
            Self::ManageWindow => "Manage Window",
            Self::Workspace => "Workspace",
            Self::Monitor => "Monitor",
            Self::LeopardWM => "LeopardWM",
        }
    }

    /// Whether Settings initially hides this category's rows.
    pub fn collapsed_by_default(self) -> bool {
        matches!(self, Self::Monitor | Self::LeopardWM)
    }
}

/// Category metadata sent to Settings.
#[derive(Debug, Serialize)]
pub struct HotkeyCategoryInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub collapsed: bool,
}

/// Settings categories in display order.
pub fn hotkey_categories() -> Vec<HotkeyCategoryInfo> {
    use HotkeyCategory::*;
    [
        Focus,
        Move,
        Resize,
        ManageWindow,
        Workspace,
        Monitor,
        LeopardWM,
    ]
    .into_iter()
    .map(|category| HotkeyCategoryInfo {
        id: category.id(),
        label: category.label(),
        collapsed: category.collapsed_by_default(),
    })
    .collect()
}

/// A bindable action plus its presentation metadata.
#[derive(Debug, Clone, Serialize)]
pub struct HotkeyAction {
    /// Action id used in config files and `parse_command`.
    pub id: String,
    /// Default key chord, or `None` for actions with no default binding.
    #[serde(rename = "key")]
    pub default_key: Option<String>,
    /// Human-readable label for the settings UI.
    pub label: String,
    /// Settings category.
    pub category: HotkeyCategory,
    /// Section grouping (drives IPC and config-template comments).
    #[serde(skip)]
    pub group: &'static str,
}

fn action(
    id: &str,
    default_key: Option<&str>,
    label: &str,
    group: &'static str,
    category: HotkeyCategory,
) -> HotkeyAction {
    HotkeyAction {
        id: id.to_string(),
        default_key: default_key.map(str::to_string),
        label: label.to_string(),
        group,
        category,
    }
}

/// The ordered catalog of every bindable action. Order here is the display
/// order within each Settings category; `group` drives IPC and config-template sections.
#[allow(clippy::too_many_lines)]
pub fn hotkey_catalog() -> Vec<HotkeyAction> {
    let mut v = vec![
        action(
            "focus_left",
            Some("Ctrl+Alt+H"),
            "Focus left",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_right",
            Some("Ctrl+Alt+L"),
            "Focus right",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_up",
            Some("Ctrl+Alt+K"),
            "Focus up",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_down",
            Some("Ctrl+Alt+J"),
            "Focus down",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_next",
            None,
            "Focus next window",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_prev",
            None,
            "Focus previous window",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_start",
            Some("Ctrl+Alt+Home"),
            "Focus start of strip",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_end",
            Some("Ctrl+Alt+End"),
            "Focus end of strip",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "switch_focus_floating_tiling",
            None,
            "Switch focus between floating and tiled",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_floating",
            None,
            "Focus floating window",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_tiling",
            None,
            "Focus tiled window",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_row_up",
            None,
            "Focus row above",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "focus_row_down",
            None,
            "Focus row below",
            "Focus",
            HotkeyCategory::Focus,
        ),
        action(
            "move_column_left",
            Some("Ctrl+Alt+Shift+H"),
            "Move column left",
            "Move column",
            HotkeyCategory::Move,
        ),
        action(
            "move_column_right",
            Some("Ctrl+Alt+Shift+L"),
            "Move column right",
            "Move column",
            HotkeyCategory::Move,
        ),
        action(
            "move_column_to_start",
            Some("Ctrl+Alt+Shift+Home"),
            "Move column to start",
            "Move column",
            HotkeyCategory::Move,
        ),
        action(
            "move_column_to_end",
            Some("Ctrl+Alt+Shift+End"),
            "Move column to end",
            "Move column",
            HotkeyCategory::Move,
        ),
        action(
            "move_window_left",
            Some("Ctrl+Alt+["),
            "Move window left",
            "Move window to adjacent column",
            HotkeyCategory::Move,
        ),
        action(
            "move_window_right",
            Some("Ctrl+Alt+]"),
            "Move window right",
            "Move window to adjacent column",
            HotkeyCategory::Move,
        ),
        action(
            "expel_to_left",
            Some("Ctrl+Alt+Shift+["),
            "Expel to left",
            "Expel window to a new column",
            HotkeyCategory::Move,
        ),
        action(
            "expel_to_right",
            Some("Ctrl+Alt+Shift+]"),
            "Expel to right",
            "Expel window to a new column",
            HotkeyCategory::Move,
        ),
        action(
            "consume_from_left",
            Some("Ctrl+Alt+,"),
            "Consume from left",
            "Stack the neighbor's window into the focused column",
            HotkeyCategory::Move,
        ),
        action(
            "consume_from_right",
            Some("Ctrl+Alt+."),
            "Consume from right",
            "Stack the neighbor's window into the focused column",
            HotkeyCategory::Move,
        ),
        action(
            "move_window_up",
            Some("Ctrl+Alt+Shift+K"),
            "Move window up",
            "Move window within column",
            HotkeyCategory::Move,
        ),
        action(
            "move_window_down",
            Some("Ctrl+Alt+Shift+J"),
            "Move window down",
            "Move window within column",
            HotkeyCategory::Move,
        ),
        action(
            "move_window_to_row_up",
            None,
            "Move window to row above",
            "Move window within column",
            HotkeyCategory::Move,
        ),
        action(
            "move_window_to_row_down",
            None,
            "Move window to row below",
            "Move window within column",
            HotkeyCategory::Move,
        ),
        action(
            "cycle_width_down",
            Some("Ctrl+Alt+-"),
            "Cycle width down",
            "Column width",
            HotkeyCategory::Resize,
        ),
        action(
            "cycle_width_up",
            Some("Ctrl+Alt+="),
            "Cycle width up",
            "Column width",
            HotkeyCategory::Resize,
        ),
        action(
            "cycle_width",
            None,
            "Cycle width",
            "Column width",
            HotkeyCategory::Resize,
        ),
        action(
            "equalize_widths",
            Some("Ctrl+Alt+0"),
            "Equalize widths",
            "Column width",
            HotkeyCategory::Resize,
        ),
        action(
            "cycle_height_down",
            Some("Ctrl+Alt+Shift+-"),
            "Cycle height down",
            "Window height",
            HotkeyCategory::Resize,
        ),
        action(
            "cycle_height_up",
            Some("Ctrl+Alt+Shift+="),
            "Cycle height up",
            "Window height",
            HotkeyCategory::Resize,
        ),
        action(
            "cycle_height",
            None,
            "Cycle height",
            "Window height",
            HotkeyCategory::Resize,
        ),
        action(
            "equalize_heights",
            Some("Ctrl+Alt+Shift+0"),
            "Equalize heights",
            "Window height",
            HotkeyCategory::Resize,
        ),
        action(
            "focus_monitor_left",
            Some("Ctrl+Alt+Win+,"),
            "Focus monitor left",
            "Monitor focus",
            HotkeyCategory::Monitor,
        ),
        action(
            "focus_monitor_right",
            Some("Ctrl+Alt+Win+."),
            "Focus monitor right",
            "Monitor focus",
            HotkeyCategory::Monitor,
        ),
        action(
            "focus_monitor_up",
            Some("Ctrl+Alt+Win+Up"),
            "Focus monitor up",
            "Monitor focus",
            HotkeyCategory::Monitor,
        ),
        action(
            "focus_monitor_down",
            Some("Ctrl+Alt+Win+Down"),
            "Focus monitor down",
            "Monitor focus",
            HotkeyCategory::Monitor,
        ),
        action(
            "focus_monitor_next",
            None,
            "Focus monitor next",
            "Monitor focus",
            HotkeyCategory::Monitor,
        ),
        action(
            "move_to_monitor_left",
            Some("Ctrl+Alt+Win+Shift+,"),
            "Move to monitor left",
            "Move window to monitor",
            HotkeyCategory::Monitor,
        ),
        action(
            "move_to_monitor_right",
            Some("Ctrl+Alt+Win+Shift+."),
            "Move to monitor right",
            "Move window to monitor",
            HotkeyCategory::Monitor,
        ),
        action(
            "move_to_monitor_up",
            Some("Ctrl+Alt+Win+Shift+Up"),
            "Move to monitor up",
            "Move window to monitor",
            HotkeyCategory::Monitor,
        ),
        action(
            "move_to_monitor_down",
            Some("Ctrl+Alt+Win+Shift+Down"),
            "Move to monitor down",
            "Move window to monitor",
            HotkeyCategory::Monitor,
        ),
        action(
            "center_column",
            Some("Ctrl+Alt+C"),
            "Center column",
            "Column layout",
            HotkeyCategory::Focus,
        ),
        action(
            "align_column_left",
            None,
            "Align column left",
            "Column layout",
            HotkeyCategory::Focus,
        ),
        action(
            "align_column_right",
            None,
            "Align column right",
            "Column layout",
            HotkeyCategory::Focus,
        ),
        action(
            "maximize_column",
            Some("Ctrl+Alt+M"),
            "Maximize column",
            "Column layout",
            HotkeyCategory::Resize,
        ),
        action(
            "scroll_left",
            None,
            "Scroll viewport left by 100 px",
            "Column layout",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "scroll_right",
            None,
            "Scroll viewport right by 100 px",
            "Column layout",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "nudge_left",
            None,
            "Nudge window left",
            "Column layout",
            HotkeyCategory::Move,
        ),
        action(
            "nudge_right",
            None,
            "Nudge window right",
            "Column layout",
            HotkeyCategory::Move,
        ),
        action(
            "close_window",
            Some("Ctrl+Alt+W"),
            "Close window",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "toggle_floating",
            Some("Ctrl+Alt+F"),
            "Toggle floating",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "float",
            None,
            "Float window",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "tile",
            None,
            "Tile window",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "toggle_fullscreen",
            Some("Ctrl+Alt+Shift+F"),
            "Toggle fullscreen",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "toggle_tabbed",
            Some("Ctrl+Alt+T"),
            "Toggle tabbed column",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "scratchpad_toggle",
            Some("Ctrl+Alt+S"),
            "Toggle scratchpad",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "scratchpad_stash",
            Some("Ctrl+Alt+Shift+S"),
            "Stash to scratchpad",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "toggle_sticky",
            Some("Ctrl+Alt+Y"),
            "Toggle sticky",
            "Window",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "toggle_new_window_placement",
            None,
            "Toggle new-window placement (new column / in column)",
            "Window",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "toggle_ignore",
            None,
            "Toggle ignore for the foreground window",
            "Window",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "toggle_pause",
            Some("Ctrl+Alt+P"),
            "Toggle pause",
            "Session",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "refresh",
            Some("Ctrl+Alt+R"),
            "Refresh",
            "Session",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "reload",
            Some("Ctrl+Alt+Shift+R"),
            "Reload config",
            "Session",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "panic_revert",
            Some("Win+Ctrl+Escape"),
            "Emergency restore",
            "Session",
            HotkeyCategory::LeopardWM,
        ),
        action(
            "toggle_overview",
            Some("Ctrl+Alt+Space"),
            "Toggle overview",
            "Workspaces",
            HotkeyCategory::ManageWindow,
        ),
        action(
            "workspace_prev",
            Some("Ctrl+Alt+Shift+Left"),
            "Previous workspace",
            "Workspaces",
            HotkeyCategory::Workspace,
        ),
        action(
            "workspace_next",
            Some("Ctrl+Alt+Shift+Right"),
            "Next workspace",
            "Workspaces",
            HotkeyCategory::Workspace,
        ),
        action(
            "workspace_last",
            Some("Ctrl+Alt+`"),
            "Last workspace",
            "Workspaces",
            HotkeyCategory::Workspace,
        ),
        action(
            "move_to_workspace_prev",
            Some("Ctrl+Alt+Shift+PageUp"),
            "Move window to previous workspace",
            "Move window to workspace",
            HotkeyCategory::Workspace,
        ),
        action(
            "move_to_workspace_next",
            Some("Ctrl+Alt+Shift+PageDown"),
            "Move window to next workspace",
            "Move window to workspace",
            HotkeyCategory::Workspace,
        ),
    ];
    for i in 1..=9u8 {
        v.push(action(
            &format!("switch_workspace_{i}"),
            Some(&format!("Ctrl+Alt+{i}")),
            &format!("Workspace {i}"),
            "Switch to workspace",
            HotkeyCategory::Workspace,
        ));
    }
    for i in 1..=9u8 {
        v.push(action(
            &format!("move_to_workspace_{i}"),
            Some(&format!("Ctrl+Alt+Shift+{i}")),
            &format!("Move to Workspace {i}"),
            "Move window to workspace",
            HotkeyCategory::Workspace,
        ));
    }
    v
}

/// Build the default key-chord -> action-id map from the catalog (skipping
/// actions without a default binding).
pub fn default_bindings_map() -> HashMap<String, String> {
    hotkey_catalog()
        .into_iter()
        .filter_map(|a| a.default_key.map(|key| (key, a.id)))
        .collect()
}

/// Map a normalized (lowercase, underscored) action id to its `IpcCommand`.
/// Covers every catalog id plus non-catalog command aliases (renames,
/// deprecated width presets) accepted in config files.
pub fn command_for_action(id: &str) -> Option<crate::IpcCommand> {
    use crate::IpcCommand;

    if let Some(suffix) = id.strip_prefix("switch_workspace_") {
        let index: u8 = suffix.parse().ok()?;
        return (1..=9)
            .contains(&index)
            .then_some(IpcCommand::SwitchWorkspace { index });
    }
    if let Some(suffix) = id.strip_prefix("move_to_workspace_") {
        return match suffix {
            "prev" => Some(IpcCommand::MoveToWorkspacePrev),
            "next" => Some(IpcCommand::MoveToWorkspaceNext),
            _ => {
                let index: u8 = suffix.parse().ok()?;
                (1..=9)
                    .contains(&index)
                    .then_some(IpcCommand::MoveToWorkspace { index })
            }
        };
    }

    Some(match id {
        "focus_left" => IpcCommand::FocusLeft,
        "focus_right" => IpcCommand::FocusRight,
        "focus_up" => IpcCommand::FocusUp,
        "focus_down" => IpcCommand::FocusDown,
        "focus_next" => IpcCommand::FocusNext,
        "focus_prev" => IpcCommand::FocusPrev,
        "focus_start" => IpcCommand::FocusStart,
        "focus_end" => IpcCommand::FocusEnd,
        "focus_floating" => IpcCommand::FocusFloating,
        "focus_tiling" => IpcCommand::FocusTiling,
        "switch_focus_floating_tiling" => IpcCommand::SwitchFocusFloatingTiling,
        "focus_row_up" => IpcCommand::FocusRowUp,
        "focus_row_down" => IpcCommand::FocusRowDown,
        "move_window_to_row_up" => IpcCommand::MoveWindowToRowUp,
        "move_window_to_row_down" => IpcCommand::MoveWindowToRowDown,
        "move_column_left" => IpcCommand::MoveColumnLeft,
        "move_column_right" => IpcCommand::MoveColumnRight,
        "move_column_to_start" => IpcCommand::MoveColumnToStart,
        "move_column_to_end" => IpcCommand::MoveColumnToEnd,
        "focus_monitor_left" => IpcCommand::FocusMonitorLeft,
        "focus_monitor_right" => IpcCommand::FocusMonitorRight,
        "focus_monitor_up" => IpcCommand::FocusMonitorUp,
        "focus_monitor_down" => IpcCommand::FocusMonitorDown,
        "focus_monitor_next" => IpcCommand::FocusMonitorNext,
        "move_to_monitor_left" => IpcCommand::MoveWindowToMonitorLeft,
        "move_to_monitor_right" => IpcCommand::MoveWindowToMonitorRight,
        "move_to_monitor_up" => IpcCommand::MoveWindowToMonitorUp,
        "move_to_monitor_down" => IpcCommand::MoveWindowToMonitorDown,
        "cycle_width" => IpcCommand::CycleWidth,
        "cycle_width_up" | "resize_grow" => IpcCommand::CycleWidthUp,
        "cycle_width_down" | "resize_shrink" => IpcCommand::CycleWidthDown,
        "cycle_height" => IpcCommand::CycleHeight,
        "cycle_height_up" => IpcCommand::CycleHeightUp,
        "cycle_height_down" => IpcCommand::CycleHeightDown,
        "equalize_heights" => IpcCommand::EqualizeColumnHeights,
        "scroll_left" => IpcCommand::Scroll { delta: -100.0 },
        "scroll_right" => IpcCommand::Scroll { delta: 100.0 },
        "nudge_left" => IpcCommand::NudgeLeft,
        "nudge_right" => IpcCommand::NudgeRight,
        "refresh" => IpcCommand::Refresh,
        "reload" => IpcCommand::Reload,
        "panic_revert" => IpcCommand::PanicRevert,
        "toggle_pause" => IpcCommand::TogglePause,
        "close_window" => IpcCommand::CloseWindow,
        "toggle_floating" => IpcCommand::ToggleFloating,
        "float" => IpcCommand::Float,
        "tile" => IpcCommand::Tile,
        "toggle_fullscreen" => IpcCommand::ToggleFullscreen,
        "scratchpad_stash" => IpcCommand::ScratchpadStash,
        "scratchpad_toggle" => IpcCommand::ScratchpadToggle,
        "toggle_sticky" => IpcCommand::ToggleSticky,
        "toggle_new_window_placement" => IpcCommand::ToggleNewWindowPlacement,
        "toggle_ignore" => IpcCommand::ToggleIgnore,
        "toggle_tabbed" => IpcCommand::ToggleTabbed,
        "width_third" => IpcCommand::SetColumnWidth { fraction: 0.333 },
        "width_half" => IpcCommand::SetColumnWidth { fraction: 0.5 },
        "width_two_thirds" => IpcCommand::SetColumnWidth { fraction: 0.667 },
        "center_column" => IpcCommand::CenterColumn,
        "align_column_left" => IpcCommand::AlignColumnLeft,
        "align_column_right" => IpcCommand::AlignColumnRight,
        "maximize_column" => IpcCommand::MaximizeColumn,
        "equalize_widths" => IpcCommand::EqualizeColumnWidths,
        "move_window_left" => IpcCommand::MoveWindowLeft,
        "move_window_right" => IpcCommand::MoveWindowRight,
        "expel_to_left" => IpcCommand::ExpelToLeft,
        "expel_to_right" => IpcCommand::ExpelToRight,
        "consume_from_left" => IpcCommand::ConsumeFromLeft,
        "consume_from_right" => IpcCommand::ConsumeFromRight,
        "move_window_up" => IpcCommand::MoveWindowUp,
        "move_window_down" => IpcCommand::MoveWindowDown,
        "workspace_prev" => IpcCommand::WorkspacePrev,
        "workspace_next" => IpcCommand::WorkspaceNext,
        "workspace_last" => IpcCommand::WorkspaceLast,
        "toggle_overview" => IpcCommand::ToggleOverview,
        _ => return None,
    })
}

/// Render the `[hotkeys]` binding lines for the generated config template,
/// grouped with a `# <group>` comment before each section. Does not emit
/// the `[hotkeys]` header or `scroll_modifier` line.
pub fn render_template_block() -> String {
    let mut out = String::new();
    let mut current_group = "";
    for a in hotkey_catalog() {
        let Some(key) = a.default_key else { continue };
        if a.group != current_group {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("# {}\n", a.group));
            current_group = a.group;
        }
        out.push_str(&format!("\"{}\" = \"{}\"\n", key, a.id));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::IpcCommand;

    #[test]
    fn settings_categories_cover_catalog_and_have_expected_defaults() {
        use HotkeyCategory::*;
        let catalog = hotkey_catalog();
        let categories = hotkey_categories();
        let expected = [
            Focus,
            Move,
            Resize,
            ManageWindow,
            Workspace,
            Monitor,
            LeopardWM,
        ];
        assert_eq!(categories.len(), expected.len());
        for (info, category) in categories.iter().zip(expected) {
            assert_eq!(info.id, category.id());
            assert_eq!(serde_json::to_value(category).unwrap(), info.id);
            assert_eq!(info.collapsed, matches!(category, Monitor | LeopardWM));
            assert!(
                catalog.iter().any(|action| action.category == category),
                "{}",
                info.id
            );
        }
        for (id, category) in [
            ("align_column_left", Focus),
            ("nudge_left", Move),
            ("maximize_column", Resize),
            ("toggle_overview", ManageWindow),
            ("workspace_next", Workspace),
            ("focus_monitor_left", Monitor),
            ("panic_revert", LeopardWM),
        ] {
            assert_eq!(
                catalog
                    .iter()
                    .find(|action| action.id == id)
                    .unwrap()
                    .category,
                category,
                "{id}"
            );
        }
    }

    #[test]
    fn test_wrap_cycle_actions_are_unbound_and_parse() {
        let catalog = hotkey_catalog();
        for (id, expected) in [
            ("cycle_width", IpcCommand::CycleWidth),
            ("cycle_height", IpcCommand::CycleHeight),
        ] {
            let action = catalog.iter().find(|action| action.id == id).expect(id);
            assert_eq!(action.default_key, None, "{id} must be opt-in");
            assert_eq!(command_for_action(id), Some(expected.clone()));
            let wire = format!(r#"{{"type":"{id}"}}"#);
            let command: IpcCommand = serde_json::from_str(&wire).unwrap();
            assert_eq!(command, expected);
            assert_eq!(serde_json::to_string(&command).unwrap(), wire);
        }
    }

    #[test]
    fn test_layer_focus_catalog_and_wire_contract() {
        let catalog = hotkey_catalog();
        let end = catalog
            .iter()
            .position(|action| action.id == "focus_end")
            .unwrap();
        for (offset, id, label, expected) in [
            (
                1,
                "switch_focus_floating_tiling",
                "Switch focus between floating and tiled",
                IpcCommand::SwitchFocusFloatingTiling,
            ),
            (
                2,
                "focus_floating",
                "Focus floating window",
                IpcCommand::FocusFloating,
            ),
            (
                3,
                "focus_tiling",
                "Focus tiled window",
                IpcCommand::FocusTiling,
            ),
        ] {
            let action = &catalog[end + offset];
            assert_eq!(action.id, id);
            assert_eq!(action.label, label);
            assert_eq!(action.group, "Focus");
            assert_eq!(action.default_key, None);
            assert_eq!(command_for_action(id), Some(expected.clone()));
            let wire = format!(r#"{{"type":"{id}"}}"#);
            assert_eq!(serde_json::to_string(&expected).unwrap(), wire);
            assert_eq!(serde_json::from_str::<IpcCommand>(&wire).unwrap(), expected);
        }
    }

    #[test]
    fn test_float_tile_catalog_and_wire_contract() {
        let catalog = hotkey_catalog();
        let toggle = catalog
            .iter()
            .position(|action| action.id == "toggle_floating")
            .unwrap();
        for (offset, id, label, expected) in [
            (1, "float", "Float window", IpcCommand::Float),
            (2, "tile", "Tile window", IpcCommand::Tile),
        ] {
            let action = &catalog[toggle + offset];
            assert_eq!(action.id, id);
            assert_eq!(action.label, label);
            assert_eq!(action.group, "Window");
            assert_eq!(action.default_key, None);
            assert_eq!(command_for_action(id), Some(expected.clone()));
            let wire = format!(r#"{{"type":"{id}"}}"#);
            assert_eq!(serde_json::to_string(&expected).unwrap(), wire);
            assert_eq!(serde_json::from_str::<IpcCommand>(&wire).unwrap(), expected);
        }
    }

    #[test]
    fn test_gesture_actions_are_catalogued_without_default_bindings() {
        let catalog = hotkey_catalog();
        for (id, expected) in [
            ("focus_next", IpcCommand::FocusNext),
            ("focus_prev", IpcCommand::FocusPrev),
            ("scroll_left", IpcCommand::Scroll { delta: -100.0 }),
            ("scroll_right", IpcCommand::Scroll { delta: 100.0 }),
            ("align_column_left", IpcCommand::AlignColumnLeft),
            ("align_column_right", IpcCommand::AlignColumnRight),
            ("nudge_left", IpcCommand::NudgeLeft),
            ("nudge_right", IpcCommand::NudgeRight),
        ] {
            let action = catalog.iter().find(|action| action.id == id).expect(id);
            assert!(action.default_key.is_none(), "{id} must remain unbound");
            assert_eq!(command_for_action(id), Some(expected));
        }
    }

    #[test]
    fn alignment_catalog_and_wire_contract() {
        let catalog = hotkey_catalog();
        let center = catalog
            .iter()
            .position(|action| action.id == "center_column")
            .unwrap();
        for (offset, id, label, command) in [
            (
                1,
                "align_column_left",
                "Align column left",
                IpcCommand::AlignColumnLeft,
            ),
            (
                2,
                "align_column_right",
                "Align column right",
                IpcCommand::AlignColumnRight,
            ),
        ] {
            let action = &catalog[center + offset];
            assert_eq!(
                (
                    &*action.id,
                    &*action.label,
                    action.group,
                    &action.default_key
                ),
                (id, label, "Column layout", &None)
            );
            let wire = format!(r#"{{"type":"{id}"}}"#);
            assert_eq!(serde_json::to_string(&command).unwrap(), wire);
            assert_eq!(serde_json::from_str::<IpcCommand>(&wire).unwrap(), command);
        }
    }

    #[test]
    fn nudge_catalog_and_wire_contract() {
        let catalog = hotkey_catalog();
        let scroll_right = catalog
            .iter()
            .position(|action| action.id == "scroll_right")
            .unwrap();
        for (offset, id, label, command) in [
            (1, "nudge_left", "Nudge window left", IpcCommand::NudgeLeft),
            (
                2,
                "nudge_right",
                "Nudge window right",
                IpcCommand::NudgeRight,
            ),
        ] {
            let action = &catalog[scroll_right + offset];
            assert_eq!(
                (
                    &*action.id,
                    &*action.label,
                    action.group,
                    &action.default_key
                ),
                (id, label, "Column layout", &None)
            );
            let wire = format!(r#"{{"type":"{id}"}}"#);
            assert_eq!(serde_json::to_string(&command).unwrap(), wire);
            assert_eq!(serde_json::from_str::<IpcCommand>(&wire).unwrap(), command);
        }
    }

    #[test]
    fn test_catalog_has_no_duplicate_ids_or_keys() {
        let catalog = hotkey_catalog();
        let mut ids = std::collections::HashSet::new();
        let mut keys = std::collections::HashSet::new();
        for a in &catalog {
            assert!(ids.insert(a.id.clone()), "duplicate action id: {}", a.id);
            if let Some(ref k) = a.default_key {
                assert!(keys.insert(k.clone()), "duplicate default key: {}", k);
            }
        }
    }

    #[test]
    fn test_default_bindings_match_frozen_expected_set() {
        // Exact bindings catch transcription errors that leave the binding count unchanged.
        let expected: &[(&str, &str)] = &[
            ("Ctrl+Alt+H", "focus_left"),
            ("Ctrl+Alt+L", "focus_right"),
            ("Ctrl+Alt+K", "focus_up"),
            ("Ctrl+Alt+J", "focus_down"),
            ("Ctrl+Alt+Home", "focus_start"),
            ("Ctrl+Alt+End", "focus_end"),
            ("Ctrl+Alt+Shift+H", "move_column_left"),
            ("Ctrl+Alt+Shift+L", "move_column_right"),
            ("Ctrl+Alt+Shift+Home", "move_column_to_start"),
            ("Ctrl+Alt+Shift+End", "move_column_to_end"),
            ("Ctrl+Alt+[", "move_window_left"),
            ("Ctrl+Alt+]", "move_window_right"),
            ("Ctrl+Alt+Shift+[", "expel_to_left"),
            ("Ctrl+Alt+Shift+]", "expel_to_right"),
            ("Ctrl+Alt+,", "consume_from_left"),
            ("Ctrl+Alt+.", "consume_from_right"),
            ("Ctrl+Alt+Shift+K", "move_window_up"),
            ("Ctrl+Alt+Shift+J", "move_window_down"),
            ("Ctrl+Alt+-", "cycle_width_down"),
            ("Ctrl+Alt+=", "cycle_width_up"),
            ("Ctrl+Alt+0", "equalize_widths"),
            ("Ctrl+Alt+Shift+-", "cycle_height_down"),
            ("Ctrl+Alt+Shift+=", "cycle_height_up"),
            ("Ctrl+Alt+Shift+0", "equalize_heights"),
            ("Ctrl+Alt+Win+,", "focus_monitor_left"),
            ("Ctrl+Alt+Win+.", "focus_monitor_right"),
            ("Ctrl+Alt+Win+Up", "focus_monitor_up"),
            ("Ctrl+Alt+Win+Down", "focus_monitor_down"),
            ("Ctrl+Alt+Win+Shift+,", "move_to_monitor_left"),
            ("Ctrl+Alt+Win+Shift+.", "move_to_monitor_right"),
            ("Ctrl+Alt+Win+Shift+Up", "move_to_monitor_up"),
            ("Ctrl+Alt+Win+Shift+Down", "move_to_monitor_down"),
            ("Ctrl+Alt+C", "center_column"),
            ("Ctrl+Alt+M", "maximize_column"),
            ("Ctrl+Alt+W", "close_window"),
            ("Ctrl+Alt+F", "toggle_floating"),
            ("Ctrl+Alt+Shift+F", "toggle_fullscreen"),
            ("Ctrl+Alt+T", "toggle_tabbed"),
            ("Ctrl+Alt+S", "scratchpad_toggle"),
            ("Ctrl+Alt+Shift+S", "scratchpad_stash"),
            ("Ctrl+Alt+Y", "toggle_sticky"),
            ("Ctrl+Alt+P", "toggle_pause"),
            ("Ctrl+Alt+R", "refresh"),
            ("Ctrl+Alt+Shift+R", "reload"),
            ("Win+Ctrl+Escape", "panic_revert"),
            ("Ctrl+Alt+Space", "toggle_overview"),
            ("Ctrl+Alt+Shift+Left", "workspace_prev"),
            ("Ctrl+Alt+Shift+Right", "workspace_next"),
            ("Ctrl+Alt+`", "workspace_last"),
            ("Ctrl+Alt+Shift+PageUp", "move_to_workspace_prev"),
            ("Ctrl+Alt+Shift+PageDown", "move_to_workspace_next"),
            ("Ctrl+Alt+1", "switch_workspace_1"),
            ("Ctrl+Alt+2", "switch_workspace_2"),
            ("Ctrl+Alt+3", "switch_workspace_3"),
            ("Ctrl+Alt+4", "switch_workspace_4"),
            ("Ctrl+Alt+5", "switch_workspace_5"),
            ("Ctrl+Alt+6", "switch_workspace_6"),
            ("Ctrl+Alt+7", "switch_workspace_7"),
            ("Ctrl+Alt+8", "switch_workspace_8"),
            ("Ctrl+Alt+9", "switch_workspace_9"),
            ("Ctrl+Alt+Shift+1", "move_to_workspace_1"),
            ("Ctrl+Alt+Shift+2", "move_to_workspace_2"),
            ("Ctrl+Alt+Shift+3", "move_to_workspace_3"),
            ("Ctrl+Alt+Shift+4", "move_to_workspace_4"),
            ("Ctrl+Alt+Shift+5", "move_to_workspace_5"),
            ("Ctrl+Alt+Shift+6", "move_to_workspace_6"),
            ("Ctrl+Alt+Shift+7", "move_to_workspace_7"),
            ("Ctrl+Alt+Shift+8", "move_to_workspace_8"),
            ("Ctrl+Alt+Shift+9", "move_to_workspace_9"),
        ];
        let expected_map: HashMap<String, String> = expected
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let map = default_bindings_map();
        let bound = hotkey_catalog()
            .into_iter()
            .filter(|a| a.default_key.is_some())
            .count();
        assert_eq!(map.len(), bound);
        assert_eq!(map, expected_map);
    }

    #[test]
    fn test_every_catalog_action_has_command_mapping() {
        for a in hotkey_catalog() {
            assert!(
                command_for_action(&a.id).is_some(),
                "catalog action '{}' has no command_for_action mapping",
                a.id
            );
        }
    }

    #[test]
    fn test_focus_monitor_next_is_catalogued_unbound_and_parses() {
        use crate::IpcCommand;
        let catalog = hotkey_catalog();
        let down = catalog
            .iter()
            .position(|a| a.id == "focus_monitor_down")
            .unwrap();
        let action = &catalog[down + 1];
        assert_eq!(action.id, "focus_monitor_next");
        assert_eq!(action.label, "Focus monitor next");
        assert_eq!(action.group, "Monitor focus");
        assert_eq!(action.category, HotkeyCategory::Monitor);
        assert!(action.default_key.is_none());
        assert_eq!(
            command_for_action("focus_monitor_next"),
            Some(IpcCommand::FocusMonitorNext)
        );
        assert!(!default_bindings_map()
            .values()
            .any(|v| v == "focus_monitor_next"));
        let wire = r#"{"type":"focus_monitor_next"}"#;
        let parsed: IpcCommand = serde_json::from_str(wire).unwrap();
        assert_eq!(parsed, IpcCommand::FocusMonitorNext);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), wire);
    }

    #[test]
    fn test_toggle_ignore_is_catalogued_without_default_binding() {
        use crate::IpcCommand;
        let action = hotkey_catalog()
            .into_iter()
            .find(|action| action.id == "toggle_ignore")
            .expect("toggle_ignore must be in the catalog");
        assert!(action.default_key.is_none());
        assert_eq!(action.group, "Window");
        assert_eq!(
            command_for_action("toggle_ignore"),
            Some(IpcCommand::ToggleIgnore)
        );
        assert!(!default_bindings_map()
            .values()
            .any(|value| value == "toggle_ignore"));
    }

    #[test]
    fn test_command_for_action_workspace_suffixes() {
        use crate::IpcCommand;
        assert_eq!(
            command_for_action("switch_workspace_5"),
            Some(IpcCommand::SwitchWorkspace { index: 5 })
        );
        assert_eq!(
            command_for_action("move_to_workspace_9"),
            Some(IpcCommand::MoveToWorkspace { index: 9 })
        );
        // Relative next/prev must not be swallowed by the numeric suffix parse.
        assert_eq!(
            command_for_action("move_to_workspace_next"),
            Some(IpcCommand::MoveToWorkspaceNext)
        );
        assert_eq!(
            command_for_action("move_to_workspace_prev"),
            Some(IpcCommand::MoveToWorkspacePrev)
        );
        assert_eq!(command_for_action("switch_workspace_0"), None);
        assert_eq!(command_for_action("switch_workspace_10"), None);
        assert_eq!(command_for_action("move_to_workspace_x"), None);
    }

    #[test]
    fn test_template_block_groups_and_binds() {
        let block = render_template_block();
        assert!(block.contains("# Focus\n"));
        assert!(block.contains("\"Ctrl+Alt+H\" = \"focus_left\"\n"));
        assert!(block.contains("\"Ctrl+Alt+,\" = \"consume_from_left\"\n"));
        assert!(block.contains("\"Ctrl+Alt+1\" = \"switch_workspace_1\""));
    }
}
