use crate::args::*;
use leopardwm_ipc::IpcCommand;

pub(crate) fn to_ipc_command(cmd: &Commands) -> IpcCommand {
    match cmd {
        Commands::Record { action } => {
            let (action, timeout_secs) = match action {
                RecordAction::Start { timeout } => (leopardwm_ipc::RecordAction::Start, *timeout),
                RecordAction::Stop => (leopardwm_ipc::RecordAction::Stop, None),
                RecordAction::Status => (leopardwm_ipc::RecordAction::Status, None),
            };
            IpcCommand::Record {
                action,
                timeout_secs,
            }
        }
        Commands::Focus { direction } => match direction {
            FocusDirection::Left => IpcCommand::FocusLeft,
            FocusDirection::Right => IpcCommand::FocusRight,
            FocusDirection::Up => IpcCommand::FocusUp,
            FocusDirection::Down => IpcCommand::FocusDown,
            FocusDirection::Start => IpcCommand::FocusStart,
            FocusDirection::End => IpcCommand::FocusEnd,
        },
        Commands::FocusFloating => IpcCommand::FocusFloating,
        Commands::FocusTiling => IpcCommand::FocusTiling,
        Commands::SwitchFocusFloatingTiling => IpcCommand::SwitchFocusFloatingTiling,
        Commands::NudgeLeft => IpcCommand::NudgeLeft,
        Commands::NudgeRight => IpcCommand::NudgeRight,
        Commands::FocusRow { target } => match target.to_ascii_lowercase().as_str() {
            "up" => IpcCommand::FocusRowUp,
            "down" => IpcCommand::FocusRowDown,
            other => match other.parse::<usize>() {
                Ok(idx) if (1..=4).contains(&idx) => IpcCommand::FocusRow { index: idx - 1 },
                _ => {
                    eprintln!(
                        "Invalid row target '{}': expected 'up', 'down', or row number 1-4",
                        target
                    );
                    std::process::exit(1);
                }
            },
        },
        Commands::MoveToRow { direction } => match direction {
            RowDirection::Up => IpcCommand::MoveWindowToRowUp,
            RowDirection::Down => IpcCommand::MoveWindowToRowDown,
        },
        Commands::Scroll { direction } => match direction {
            ScrollDirection::Left { pixels } => IpcCommand::Scroll {
                delta: -(*pixels as f64),
            },
            ScrollDirection::Right { pixels } => IpcCommand::Scroll {
                delta: *pixels as f64,
            },
        },
        Commands::Move { direction } => match direction {
            MoveDirection::Left => IpcCommand::MoveColumnLeft,
            MoveDirection::Right => IpcCommand::MoveColumnRight,
            MoveDirection::Start => IpcCommand::MoveColumnToStart,
            MoveDirection::End => IpcCommand::MoveColumnToEnd,
        },
        Commands::MoveWindow { direction } => match direction {
            MoveWindowDirection::Left => IpcCommand::MoveWindowLeft,
            MoveWindowDirection::Right => IpcCommand::MoveWindowRight,
            MoveWindowDirection::Up => IpcCommand::MoveWindowUp,
            MoveWindowDirection::Down => IpcCommand::MoveWindowDown,
        },
        Commands::Expel { direction } => match direction {
            ExpelDirection::Left => IpcCommand::ExpelToLeft,
            ExpelDirection::Right => IpcCommand::ExpelToRight,
        },
        Commands::Consume { direction } => match direction {
            ConsumeDirection::Left => IpcCommand::ConsumeFromLeft,
            ConsumeDirection::Right => IpcCommand::ConsumeFromRight,
        },
        Commands::Resize { delta } => IpcCommand::Resize { delta: *delta },
        Commands::FocusMonitor { direction } => match direction {
            FocusMonitorTarget::Left => IpcCommand::FocusMonitorLeft,
            FocusMonitorTarget::Right => IpcCommand::FocusMonitorRight,
            FocusMonitorTarget::Up => IpcCommand::FocusMonitorUp,
            FocusMonitorTarget::Down => IpcCommand::FocusMonitorDown,
            FocusMonitorTarget::Next => IpcCommand::FocusMonitorNext,
        },
        Commands::MoveToMonitor { direction } => match direction {
            MonitorDirection::Left => IpcCommand::MoveWindowToMonitorLeft,
            MonitorDirection::Right => IpcCommand::MoveWindowToMonitorRight,
            MonitorDirection::Up => IpcCommand::MoveWindowToMonitorUp,
            MonitorDirection::Down => IpcCommand::MoveWindowToMonitorDown,
        },
        Commands::Query { what } => match what {
            QueryType::Workspace => IpcCommand::QueryWorkspace,
            QueryType::Workspaces => IpcCommand::QueryWorkspaceState,
            QueryType::Focused => IpcCommand::QueryFocused,
            QueryType::All => IpcCommand::QueryAllWindows,
            QueryType::Hotkeys => IpcCommand::QueryHotkeys,
        },
        Commands::Refresh => IpcCommand::Refresh,
        Commands::Reload => IpcCommand::Reload,
        Commands::CloseWindow => IpcCommand::CloseWindow,
        Commands::ToggleFloating => IpcCommand::ToggleFloating,
        Commands::Float => IpcCommand::Float,
        Commands::Tile => IpcCommand::Tile,
        Commands::ToggleFullscreen => IpcCommand::ToggleFullscreen,
        Commands::ScratchpadStash => IpcCommand::ScratchpadStash,
        Commands::ScratchpadToggle => IpcCommand::ScratchpadToggle,
        Commands::ToggleSticky => IpcCommand::ToggleSticky,
        Commands::ToggleNewWindowPlacement => IpcCommand::ToggleNewWindowPlacement,
        Commands::ToggleIgnore => IpcCommand::ToggleIgnore,
        Commands::ToggleTabbed => IpcCommand::ToggleTabbed,
        Commands::SetWidth { fraction } => IpcCommand::SetColumnWidth {
            fraction: *fraction,
        },
        Commands::CenterColumn => IpcCommand::CenterColumn,
        Commands::AlignColumnLeft => IpcCommand::AlignColumnLeft,
        Commands::AlignColumnRight => IpcCommand::AlignColumnRight,
        Commands::MaximizeColumn => IpcCommand::MaximizeColumn,
        Commands::EqualizeWidths => IpcCommand::EqualizeColumnWidths,
        Commands::CycleWidth => IpcCommand::CycleWidth,
        Commands::CycleHeight => IpcCommand::CycleHeight,
        Commands::CycleWidthUp => IpcCommand::CycleWidthUp,
        Commands::CycleWidthDown => IpcCommand::CycleWidthDown,
        Commands::CycleHeightUp => IpcCommand::CycleHeightUp,
        Commands::CycleHeightDown => IpcCommand::CycleHeightDown,
        Commands::EqualizeHeights => IpcCommand::EqualizeColumnHeights,
        Commands::Workspace { number, monitor } => match monitor {
            Some(monitor_device_name) => IpcCommand::SwitchWorkspaceOnMonitor {
                monitor_device_name: monitor_device_name.clone(),
                index: *number,
            },
            None => IpcCommand::SwitchWorkspace { index: *number },
        },
        Commands::MoveToWorkspace { number } => IpcCommand::MoveToWorkspace { index: *number },
        Commands::WorkspaceNext => IpcCommand::WorkspaceNext,
        Commands::WorkspacePrev => IpcCommand::WorkspacePrev,
        Commands::WorkspaceLast => IpcCommand::WorkspaceLast,
        Commands::MoveToWorkspaceNext => IpcCommand::MoveToWorkspaceNext,
        Commands::MoveToWorkspacePrev => IpcCommand::MoveToWorkspacePrev,
        Commands::ToggleOverview => IpcCommand::ToggleOverview,
        Commands::Status => IpcCommand::QueryStatus,
        Commands::PanicRevert => IpcCommand::PanicRevert,
        Commands::Run { .. } => unreachable!("Run handled separately"),
        Commands::Subscribe { .. } => unreachable!("Subscribe handled separately"),
        Commands::Doctor { .. } => unreachable!("Doctor handled separately"),
        Commands::Autostart { .. } => unreachable!("Autostart handled separately"),
        Commands::CollectLogs => unreachable!("CollectLogs handled separately"),
        Commands::ExportShortcutGuide { .. } => {
            unreachable!("ExportShortcutGuide handled separately")
        }
        Commands::Config { .. } => unreachable!("Config handled separately"),
        Commands::EmergencyUncloak => unreachable!("EmergencyUncloak handled separately"),
        Commands::Stop => IpcCommand::Stop,
        Commands::TogglePause => IpcCommand::TogglePause,
        Commands::ReleaseAllWindows => IpcCommand::ReleaseAllWindows,
        Commands::Ghost { action } => IpcCommand::SetGhostAnimation {
            enabled: match action {
                GhostAction::Enable => Some(true),
                GhostAction::Disable => Some(false),
                GhostAction::Status => None,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_focus_row_cli_one_based_converts_to_zero_based_ipc() {
        for (target, expected_idx) in [("1", 0), ("2", 1), ("3", 2), ("4", 3)] {
            let cmd = Commands::FocusRow {
                target: target.to_string(),
            };
            assert_eq!(
                to_ipc_command(&cmd),
                IpcCommand::FocusRow {
                    index: expected_idx
                }
            );
        }
        assert_eq!(
            to_ipc_command(&Commands::FocusRow {
                target: "up".to_string()
            }),
            IpcCommand::FocusRowUp
        );
        assert_eq!(
            to_ipc_command(&Commands::FocusRow {
                target: "down".to_string()
            }),
            IpcCommand::FocusRowDown
        );
    }
}
