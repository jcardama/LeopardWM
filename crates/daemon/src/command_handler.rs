use crate::config::{Config, WorkspaceEdgeWrap};
use crate::hotkey_resolution::resolve_hotkeys;
use crate::layout_apply::LayoutApplyOutcome;
use crate::state::{
    validate_set_width_fraction, AppState, ElevationBlockedRecord, PendingWorkspaceSwitchFocus,
};
use leopardwm_core_layout::workspace::sizing::PresetCycle;
use leopardwm_core_layout::{
    ColumnAlignment, FloatingFocus, LayoutError, Rect, Visibility, WindowPlacement, Workspace,
};
use leopardwm_ipc::log_text;
use leopardwm_ipc::{
    ElevationBlockReason, ElevationBlockedWindow, HotkeyBindingInfo, IpcCommand, IpcResponse,
};
use leopardwm_platform_win32::{
    enumerate_windows, get_process_executable, monitor_above, monitor_below, monitor_left_of,
    monitor_next, monitor_right_of, ManageBlock, MonitorId, MonitorInfo,
};
use std::collections::HashMap;
use tracing::{debug, info, warn};

type MonitorSelector = fn(&[MonitorInfo], MonitorId) -> Option<&MonitorInfo>;

enum FullscreenPolicy {
    /// Drop fullscreen first, then run the command against the visible strip.
    /// For structural commands that would otherwise mutate the hidden layout
    /// invisibly and dispatch focus to cloaked windows.
    Exit,
    /// Move focus but stay fullscreen, carrying fullscreen to the newly focused
    /// window (monocle mode), so focus changes cycle which window is fullscreen
    /// instead of dropping out of fullscreen.
    FollowFocus,
    /// Ignore while fullscreen — pure sizing/scroll commands have no visible
    /// effect on a single fullscreen window, and a stray scroll gesture must
    /// not silently drop fullscreen.
    Suppress,
    Allow,
}

enum FloatingPolicy {
    /// Act on the focused floating window instead of the tiled focus.
    Target,
    /// Ignore while a floating window has focus — the command only makes
    /// sense for columns, and would otherwise reshape or scroll the strip
    /// behind it.
    Ignore,
    Unchanged,
}

enum WorkspaceCommandChange {
    None,
    ScrollOnly,
    Structural,
}

#[derive(Clone, Copy)]
enum VerticalWorkspaceMove {
    WithinWorkspace,
    Blocked,
    CrossEdge,
}

#[derive(Clone, Copy)]
enum CheckedCommandPolicy {
    NoSync,
    SyncFocus,
    WarpOnMove,
    SyncFocusAndWarpOnMove,
}

impl CheckedCommandPolicy {
    fn sync_focus(self) -> bool {
        matches!(self, Self::SyncFocus | Self::SyncFocusAndWarpOnMove)
    }

    fn warp_on_move(self) -> bool {
        matches!(self, Self::WarpOnMove | Self::SyncFocusAndWarpOnMove)
    }
}

#[derive(Clone, Copy)]
enum MoveFocusAction {
    SyncNow,
    SyncDetached,
    DeferToFollow,
    Suppress,
}

fn ensure_visible_after_mutation(
    ws: &mut Workspace,
    vw: i32,
    mutated: bool,
) -> WorkspaceCommandChange {
    let scroll_before = ws.scroll_offset();
    let was_animating = ws.is_animating();
    ws.ensure_focused_visible_animated(vw);
    if mutated {
        WorkspaceCommandChange::Structural
    } else if was_animating || ws.is_animating() || ws.scroll_offset() != scroll_before {
        WorkspaceCommandChange::ScrollOnly
    } else {
        WorkspaceCommandChange::None
    }
}

fn floating_rect(ws: &Workspace, hwnd: u64) -> Option<Rect> {
    ws.floating_windows()
        .iter()
        .find(|w| w.id == hwnd)
        .map(|w| w.rect)
}

fn limit_unknown_config_keys(keys: Vec<String>) -> Vec<String> {
    const KEY_BYTES_BUDGET: usize = 8 * 1024;
    let total = keys.len();
    let mut bytes = 0;
    let mut bounded = Vec::new();
    for key in keys.into_iter().take(50) {
        let key: String = key.chars().take(200).collect();
        let size = serde_json::to_string(&key)
            .expect("string serialization cannot fail")
            .len();
        if bytes + size > KEY_BYTES_BUDGET {
            break;
        }
        bytes += size;
        bounded.push(key);
    }
    let omitted = total - bounded.len();
    if omitted > 0 {
        bounded.push(format!("... and {omitted} more"));
    }
    bounded
}

#[cfg(test)]
mod unknown_config_key_health_tests {
    use super::*;

    #[test]
    fn health_key_list_is_bounded_and_fits_a_response_frame() {
        let keys = vec![format!("{}{}", "\u{1}".repeat(199), "界".repeat(20)); 60];
        let bounded = limit_unknown_config_keys(keys);
        assert_eq!(bounded.len(), 7);
        assert_eq!(bounded[0].chars().count(), 200);
        assert!(bounded[0].ends_with('界'));
        assert_eq!(bounded[6], "... and 54 more");
        let bytes: usize = bounded[..6]
            .iter()
            .map(|key| serde_json::to_string(key).unwrap().len())
            .sum();
        assert!(bytes <= 8 * 1024);
        let response = IpcResponse::HealthInfo {
            healthy: true,
            uptime_seconds: 0,
            total_windows: 0,
            monitors: 1,
            paused: false,
            thumbnail_register_balance: 0,
            elevation_blocked_windows: vec![],
            daemon_integrity: None,
            elevation_blocked_records: Some(vec![]),
            native_swipes: None,
            daemon_log: None,
            unknown_config_keys: Some(bounded),
            window_ops: None,
            motion: None,
        };
        assert!(serde_json::to_vec(&response).unwrap().len() < leopardwm_ipc::MAX_IPC_MESSAGE_SIZE);
        assert_eq!(limit_unknown_config_keys(vec!["short".into()]), ["short"]);
        assert_eq!(limit_unknown_config_keys(vec!["x".into(); 50]).len(), 50);
        let ascii = limit_unknown_config_keys(vec!["x".repeat(200); 50]);
        assert_eq!(ascii.len(), 41);
        assert_eq!(ascii[40], "... and 10 more");
    }
}

fn humanize_action_id(action_id: &str) -> String {
    let mut label = action_id.replace('_', " ");
    if let Some(first) = label.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    label
}

/// Explicit workspace switches do not warp the cursor. Edge-wrap focus commands
/// still qualify when they land on a different window, as do cross-monitor moves
/// whose focus travels with the window.
fn is_focus_navigation(cmd: &IpcCommand) -> bool {
    use IpcCommand::*;
    matches!(
        cmd,
        FocusLeft
            | FocusRight
            | FocusUp
            | FocusDown
            | FocusNext
            | FocusPrev
            | FocusStart
            | FocusEnd
            | FocusFloating
            | FocusTiling
            | SwitchFocusFloatingTiling
            | FocusRowUp
            | FocusRowDown
            | FocusRow { .. }
            | FocusMonitorLeft
            | FocusMonitorRight
            | FocusMonitorUp
            | FocusMonitorDown
            | FocusMonitorNext
            | MoveWindowToMonitorLeft
            | MoveWindowToMonitorRight
            | MoveWindowToMonitorUp
            | MoveWindowToMonitorDown
    )
}

fn fullscreen_policy(cmd: &IpcCommand) -> FullscreenPolicy {
    use IpcCommand::*;
    match cmd {
        FocusLeft
        | FocusRight
        | FocusUp
        | FocusDown
        | FocusNext
        | FocusPrev
        | FocusStart
        | FocusEnd
        | FocusRowUp
        | FocusRowDown
        | FocusRow { .. } => FullscreenPolicy::FollowFocus,
        MoveColumnLeft | MoveColumnRight | MoveColumnToStart | MoveColumnToEnd | MoveWindowLeft
        | MoveWindowRight | MoveWindowToRowUp | MoveWindowToRowDown | ExpelToLeft
        | ExpelToRight | ConsumeFromLeft | ConsumeFromRight | ToggleTabbed => {
            FullscreenPolicy::Exit
        }
        Resize { .. }
        | Scroll { .. }
        | NudgeLeft
        | NudgeRight
        | SetColumnWidth { .. }
        | CycleWidth
        | CycleHeight
        | CycleWidthUp
        | CycleWidthDown
        | CycleHeightUp
        | CycleHeightDown
        | CenterColumn
        | AlignColumnLeft
        | AlignColumnRight
        | MaximizeColumn
        | EqualizeColumnWidths
        | EqualizeColumnHeights
        | FocusFloating
        | FocusTiling
        | SwitchFocusFloatingTiling => FullscreenPolicy::Suppress,
        // Vertical moves decide whether to exit after resolving the workspace edge.
        MoveWindowUp | MoveWindowDown | ToggleFloating | Float | Tile => FullscreenPolicy::Allow,
        _ => FullscreenPolicy::Allow,
    }
}

fn floating_policy(cmd: &IpcCommand) -> FloatingPolicy {
    use IpcCommand::*;
    match cmd {
        CloseWindow
        | ToggleFloating
        | Float
        | Tile
        | ToggleSticky
        | ToggleFullscreen
        | Resize { .. }
        | QueryFocused
        | ScratchpadStash
        | MoveToWorkspace { .. }
        | MoveToWorkspacePrev
        | MoveToWorkspaceNext
        | MoveWindowToMonitorLeft
        | MoveWindowToMonitorRight
        | MoveWindowToMonitorUp
        | MoveWindowToMonitorDown
        | FocusLeft
        | FocusRight
        | FocusUp
        | FocusDown
        | FocusNext
        | FocusPrev
        | FocusStart
        | FocusEnd
        | FocusFloating
        | FocusTiling
        | SwitchFocusFloatingTiling
        | SetColumnWidth { .. }
        | CycleWidth
        | CycleWidthUp
        | CycleWidthDown
        | CycleHeight
        | CycleHeightUp
        | CycleHeightDown
        | CenterColumn
        | AlignColumnLeft
        | AlignColumnRight
        | MoveColumnLeft
        | MoveColumnRight
        | MoveWindowLeft
        | MoveWindowRight
        | MoveWindowUp
        | MoveWindowDown
        | NudgeLeft
        | NudgeRight => FloatingPolicy::Target,
        MaximizeColumn
        | EqualizeColumnHeights
        | ToggleTabbed
        | MoveColumnToStart
        | MoveColumnToEnd
        | FocusRowUp
        | FocusRowDown
        | FocusRow { .. }
        | MoveWindowToRowUp
        | MoveWindowToRowDown
        | ConsumeFromLeft
        | ConsumeFromRight
        | ExpelToLeft
        | ExpelToRight => FloatingPolicy::Ignore,
        _ => FloatingPolicy::Unchanged,
    }
}

fn ipc_elevation_block_reason(block: ManageBlock) -> ElevationBlockReason {
    match block {
        ManageBlock::HigherIntegrity => ElevationBlockReason::HigherIntegrity,
        ManageBlock::Protected => ElevationBlockReason::Protected,
        ManageBlock::No => ElevationBlockReason::Unknown,
    }
}

fn elevation_blocked_health_views(
    blocked: &HashMap<u64, ElevationBlockedRecord>,
) -> (Vec<(u64, String)>, Vec<ElevationBlockedWindow>) {
    let mut entries: Vec<(u64, &ElevationBlockedRecord)> = blocked
        .iter()
        .map(|(&hwnd, record)| (hwnd, record))
        .collect();
    entries.sort_by(|a, b| a.1.title.cmp(&b.1.title).then(a.0.cmp(&b.0)));
    let mut legacy = Vec::with_capacity(entries.len());
    let mut records = Vec::with_capacity(entries.len());
    for (hwnd, record) in entries {
        legacy.push((hwnd, record.title.clone()));
        records.push(ElevationBlockedWindow {
            hwnd,
            title: record.title.clone(),
            reason: ipc_elevation_block_reason(record.reason),
        });
    }
    (legacy, records)
}

pub(crate) fn prepare_workspace_for_focus(
    workspace: &mut Workspace,
    hwnd: u64,
    fullscreen_follows_focus: bool,
    viewport_width: i32,
) -> bool {
    if let Some(fullscreen) = workspace.fullscreen_window_id() {
        let stays_visible = hwnd == fullscreen
            || workspace
                .floating_windows()
                .iter()
                .any(|floating| floating.id == hwnd && floating.pinned);
        if !stays_visible {
            if fullscreen_follows_focus
                && !workspace.is_floating(fullscreen)
                && !workspace.is_floating(hwnd)
            {
                workspace.fullscreen_follow_focus();
                workspace.ensure_focused_visible_animated(viewport_width);
                return true;
            } else {
                workspace.clear_fullscreen_if_window(fullscreen);
            }
        }
    }
    false
}

#[cfg(test)]
pub(crate) mod snapshot_return_observation {
    use std::cell::RefCell;

    thread_local! {
        pub(crate) static CANCELED: RefCell<Option<Vec<u64>>> = const { RefCell::new(None) };
    }

    pub(crate) fn snapshot_cancel_pending(wid: u64) {
        leopardwm_platform_win32::snapshot::snapshot_cancel_pending(wid);
        CANCELED.with(|canceled| {
            if let Some(canceled) = canceled.borrow_mut().as_mut() {
                canceled.push(wid);
            }
        });
    }
}

#[cfg(not(test))]
pub(crate) use leopardwm_platform_win32::snapshot::snapshot_cancel_pending;
#[cfg(test)]
pub(crate) use snapshot_return_observation::snapshot_cancel_pending;

impl AppState {
    fn reset_or_equalize_column_widths(&mut self) -> IpcResponse {
        let auto_widths = self
            .config
            .layout
            .auto_column_width
            .then_some(self.config.layout.auto_column_widths);
        self.execute_workspace_command(true, false, move |ws, vw| {
            if let Some(widths) = auto_widths {
                ws.reset_automatic_column_widths(vw, widths);
            } else {
                ws.equalize_column_widths(vw);
            }
            ws.ensure_focused_visible_animated(vw);
        })
    }

    pub(crate) fn cancel_incoming_snapshots(&self, placements: &[WindowPlacement]) {
        if self.config.overview.render == crate::config::OverviewRender::Snapshot {
            for placement in placements {
                snapshot_cancel_pending(placement.window_id);
            }
        }
    }

    #[cfg(test)]
    fn allow_test_park_window(wid: u64) -> bool {
        let mut pid = 0u32;
        let hwnd = windows::Win32::Foundation::HWND(wid as usize as *mut _);
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid));
        }
        pid == std::process::id()
    }

    pub(crate) fn park_inactive_workspace_windows_with_cache(
        &mut self,
        window_ids: &[u64],
        owner_answers: &mut std::collections::HashMap<u32, bool>,
    ) {
        if window_ids.is_empty() {
            return;
        }
        let (current, _) = self.partition_managed_window_admissions(window_ids);
        #[cfg(test)]
        let current: Vec<_> = current
            .into_iter()
            .filter(|&(wid, _)| Self::allow_test_park_window(wid))
            .collect();
        if current.is_empty() {
            return;
        }
        let deferred =
            leopardwm_platform_win32::move_windows_offscreen_with_identity(&current, owner_answers);
        for (wid, _) in current {
            if deferred.contains(&wid) {
                self.pending_inactive_workspace_parks.insert(wid);
            } else {
                self.pending_inactive_workspace_parks.remove(&wid);
            }
        }
    }

    fn park_workspace_windows_with_cache(
        &mut self,
        window_ids: &[u64],
        owner_answers: &mut std::collections::HashMap<u32, bool>,
    ) {
        if window_ids.is_empty() {
            return;
        }
        if self.config.overview.render == crate::config::OverviewRender::Snapshot {
            let (current, _) = self.partition_managed_window_admissions(window_ids);
            #[cfg(test)]
            let current: Vec<_> = current
                .into_iter()
                .filter(|&(wid, _)| Self::allow_test_park_window(wid))
                .collect();
            for (wid, _) in current {
                let _ = leopardwm_platform_win32::queue_window_offscreen(wid);
                if leopardwm_platform_win32::is_marked_placement_owner(wid)
                    && leopardwm_platform_win32::pending_async_position(wid)
                {
                    self.pending_inactive_workspace_parks.insert(wid);
                } else {
                    self.pending_inactive_workspace_parks.remove(&wid);
                }
            }
        } else {
            self.park_inactive_workspace_windows_with_cache(window_ids, owner_answers);
        }
    }

    pub(crate) fn clear_pending_inactive_parks_for_windows(&mut self, window_ids: &[u64]) {
        if self.pending_inactive_workspace_parks.is_empty() {
            return;
        }
        let cancel_ids: Vec<u64> = window_ids
            .iter()
            .copied()
            .filter(|wid| self.pending_inactive_workspace_parks.remove(wid))
            .collect();
        if !cancel_ids.is_empty() {
            // Cancels only the pending sentinel correction; keeps the mover
            // mark so layout continues routing hung owners through the mover.
            leopardwm_platform_win32::cancel_window_placement_moves(&cancel_ids);
        }
    }

    pub(crate) fn clear_pending_inactive_parks_for_workspace(
        &mut self,
        monitor: MonitorId,
        ws_idx: usize,
    ) {
        if self.pending_inactive_workspace_parks.is_empty() {
            return;
        }
        let returned: Vec<u64> = self
            .pending_inactive_workspace_parks
            .iter()
            .copied()
            .filter(|&wid| self.find_window_workspace(wid) == Some((monitor, ws_idx)))
            .collect();
        self.clear_pending_inactive_parks_for_windows(&returned);
    }

    /// Re-seal off-screen parks for inactive-workspace windows whose earlier
    /// deferred mover correction expired while their app stayed hung.
    pub(crate) fn recheck_inactive_workspace_parks(&mut self) -> bool {
        if self.paused
            || self.pending_inactive_workspace_parks.is_empty()
            || self
                .apply_worker_cancelled
                .load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        let pending: Vec<u64> = self
            .pending_inactive_workspace_parks
            .iter()
            .copied()
            .collect();
        let sticky_followers = self.sticky_followers();
        let mut to_repark = Vec::new();
        for wid in pending {
            let Some((monitor_id, ws_idx)) = self.find_window_workspace(wid) else {
                self.pending_inactive_workspace_parks.remove(&wid);
                continue;
            };
            if ws_idx == self.active_workspace_idx(monitor_id)
                || self.scratchpad.is_some_and(|pad| pad.window_id == wid)
                || self.is_application_fullscreen(wid)
                || sticky_followers.contains(&wid)
                || !leopardwm_platform_win32::is_window_valid(wid)
                || self.managed_lifetime_replaced(wid)
            {
                self.pending_inactive_workspace_parks.remove(&wid);
                continue;
            }
            let minimized_in_model = self
                .workspaces
                .get(&monitor_id)
                .and_then(|v| v.get(ws_idx))
                .is_some_and(|ws| ws.is_minimized(wid));
            if minimized_in_model
                || leopardwm_platform_win32::window_minimized_state(wid) == Some(true)
                || leopardwm_platform_win32::pending_async_position(wid)
            {
                continue;
            }
            let Some(rect) = leopardwm_platform_win32::get_window_chrome_rect(wid) else {
                continue;
            };
            if leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&rect) {
                self.pending_inactive_workspace_parks.remove(&wid);
                continue;
            }
            to_repark.push((wid, self.managed_lifetime_tokens.get(&wid).copied()));
        }
        if to_repark.is_empty() {
            return false;
        }
        let mut owner_answers = std::collections::HashMap::new();
        let deferred = leopardwm_platform_win32::move_windows_offscreen_with_identity(
            &to_repark,
            &mut owner_answers,
        );
        for (wid, _) in to_repark {
            if !deferred.contains(&wid) {
                self.pending_inactive_workspace_parks.remove(&wid);
            }
        }
        true
    }

    pub(crate) fn workspace_placements(
        &self,
        monitor: leopardwm_platform_win32::MonitorId,
        ws_idx: usize,
    ) -> Vec<WindowPlacement> {
        let viewport = self.layout_viewport(monitor);
        self.workspaces
            .get(&monitor)
            .and_then(|v| v.get(ws_idx))
            .filter(|_| self.monitors.contains_key(&monitor))
            .map(|ws| ws.compute_placements_animated(viewport))
            .unwrap_or_default()
    }

    fn execute_workspace_command(
        &mut self,
        animated: bool,
        sync_focus: bool,
        f: impl FnOnce(&mut Workspace, i32),
    ) -> IpcResponse {
        let viewport_width = self.focused_viewport().width;
        let snapshot = if animated {
            Some(self.snapshot_layout())
        } else {
            None
        };
        if let Some(workspace) = self.focused_workspace_mut() {
            f(workspace, viewport_width);
        }
        if let Some(snapshot) = snapshot {
            self.start_layout_transition(snapshot);
        }
        let apply_result = if sync_focus {
            self.apply_layout_before_focus_sync()
        } else {
            self.apply_layout()
        };
        if let Err(e) = apply_result {
            return IpcResponse::error(format!("Failed to apply layout: {}", e));
        }
        // The command may have scrolled a column off-viewport (or back in);
        // update taskbar buttons to match the new visibility.
        self.sync_taskbar_buttons();
        if sync_focus {
            self.sync_foreground_window();
        }
        IpcResponse::Ok
    }

    fn execute_checked_workspace_command(
        &mut self,
        policy: CheckedCommandPolicy,
        f: impl FnOnce(&mut Workspace, i32) -> WorkspaceCommandChange,
    ) -> IpcResponse {
        let viewport_width = self.focused_viewport().width;
        let snapshot = self.snapshot_layout();
        let change = match self.focused_workspace_mut() {
            Some(workspace) => f(workspace, viewport_width),
            None => WorkspaceCommandChange::None,
        };
        match change {
            WorkspaceCommandChange::None => {
                if policy.sync_focus() {
                    self.sync_foreground_window();
                }
                return IpcResponse::Ok;
            }
            WorkspaceCommandChange::ScrollOnly => {}
            WorkspaceCommandChange::Structural => {
                self.start_layout_transition(snapshot);
            }
        }
        let apply_result = if policy.sync_focus() {
            self.apply_layout_before_focus_sync()
        } else {
            self.apply_layout()
        };
        if let Err(e) = apply_result {
            return IpcResponse::error(format!("Failed to apply layout: {}", e));
        }
        self.sync_taskbar_buttons();
        if policy.sync_focus() {
            self.sync_foreground_window();
        }
        if policy.warp_on_move()
            && matches!(change, WorkspaceCommandChange::Structural)
            && self.config.behavior.mouse_follows_focus
            && self.open_strip.is_none()
        {
            if let Some(hwnd) = self
                .focused_workspace()
                .and_then(|ws| ws.focused_visible_window())
            {
                self.warp_cursor_to_window_target(hwnd, false);
            }
        }
        IpcResponse::Ok
    }

    fn execute_strip_mutation(
        &mut self,
        policy: CheckedCommandPolicy,
        log_msg: &'static str,
        mutate: impl FnOnce(&mut Workspace) -> bool,
    ) -> IpcResponse {
        self.execute_checked_workspace_command(policy, |ws, vw| {
            let changed = mutate(ws);
            let outcome = ensure_visible_after_mutation(ws, vw, changed);
            if changed {
                info!("{log_msg}");
            }
            outcome
        })
    }

    fn move_window_to_adjacent_row(&mut self, up: bool) -> IpcResponse {
        self.execute_checked_workspace_command(
            CheckedCommandPolicy::SyncFocusAndWarpOnMove,
            |ws, vw| {
                let source_row = ws.focused_row();
                let _ = if up {
                    ws.move_window_to_row_up()
                } else {
                    ws.move_window_to_row_down()
                };
                let moved = ws.focused_row() != source_row;
                if moved {
                    ws.reconcile_scroll_bounds(vw);
                    info!(
                        "Moved window to row {} -> row {}",
                        if up { "up" } else { "down" },
                        ws.focused_row()
                    );
                }
                ensure_visible_after_mutation(ws, vw, moved)
            },
        )
    }

    fn exit_fullscreen_if_active(&mut self) -> bool {
        let Some(fs_wid) = self
            .focused_workspace()
            .and_then(|ws| ws.fullscreen_window_id())
        else {
            return false;
        };
        // Clear unconditionally — `toggle_fullscreen` would re-enter on the
        // focused window when the fullscreen pointer is stale.
        if let Some(ws) = self.focused_workspace_mut() {
            ws.clear_fullscreen_if_window(fs_wid);
        }
        let _ = self.apply_layout();
        self.sync_foreground_window();
        true
    }

    fn focus_in_fullscreen(&mut self, cmd: &IpcCommand) -> IpcResponse {
        let focus_wrap = self.config.behavior.focus_wrap;
        let resp = self.execute_workspace_command(false, true, |ws, vw| {
            match cmd {
                IpcCommand::FocusLeft => ws.focus_left_with_wrap(focus_wrap),
                IpcCommand::FocusRight => ws.focus_right_with_wrap(focus_wrap),
                IpcCommand::FocusUp => ws.focus_up(),
                IpcCommand::FocusDown => ws.focus_down(),
                IpcCommand::FocusNext => ws.focus_next(),
                IpcCommand::FocusPrev => ws.focus_prev(),
                IpcCommand::FocusStart => ws.focus_start(),
                IpcCommand::FocusEnd => ws.focus_end(),
                IpcCommand::FocusRowUp => ws.focus_row_up(),
                IpcCommand::FocusRowDown => ws.focus_row_down(),
                IpcCommand::FocusRow { index } => ws.focus_row(*index),
                _ => {}
            }
            ws.fullscreen_follow_focus();
            // Keep scroll tracking the focused column even though the fullscreen
            // window hides it, so toggling fullscreen off later lands on the
            // focused window instead of a stale off-screen scroll position.
            ws.ensure_focused_visible_animated(vw);
        });
        self.hide_border();
        resp
    }

    fn handle_strip_end_command(&mut self, cmd: IpcCommand) -> IpcResponse {
        match cmd {
            IpcCommand::FocusStart => self.execute_workspace_command(false, true, |ws, vw| {
                ws.focus_start();
                ws.ensure_focused_visible_animated(vw);
                info!("Focus start -> column {}", ws.focused_column_index());
            }),
            IpcCommand::FocusEnd => self.execute_workspace_command(false, true, |ws, vw| {
                ws.focus_end();
                ws.ensure_focused_visible_animated(vw);
                info!("Focus end -> column {}", ws.focused_column_index());
            }),
            IpcCommand::MoveColumnToStart => self.execute_strip_mutation(
                CheckedCommandPolicy::WarpOnMove,
                "Moved column to start",
                Workspace::move_column_to_start,
            ),
            IpcCommand::MoveColumnToEnd => self.execute_strip_mutation(
                CheckedCommandPolicy::WarpOnMove,
                "Moved column to end",
                Workspace::move_column_to_end,
            ),
            _ => unreachable!("handle_strip_end_command called with a non-strip-end command"),
        }
    }

    // Fullscreen cloaks the rest of the strip: structural commands must reveal
    // it before mutating it. Focus may carry fullscreen; sizing/scroll is ignored.
    // Some means dispatch is complete; None continues normal dispatch.
    fn apply_fullscreen_policy(&mut self, cmd: &IpcCommand) -> Option<IpcResponse> {
        if !self
            .focused_workspace()
            .is_some_and(|ws| ws.is_fullscreen())
        {
            return None;
        }
        match fullscreen_policy(cmd) {
            FullscreenPolicy::Exit => {
                self.exit_fullscreen_if_active();
                None
            }
            FullscreenPolicy::FollowFocus => {
                // Following focus would hand a floating window's fullscreen to
                // the tiled focus behind it, so leave fullscreen instead.
                if self.config.behavior.fullscreen_follows_focus
                    && !self.focused_workspace().is_some_and(|ws| {
                        ws.fullscreen_window_id()
                            .is_some_and(|wid| ws.is_floating(wid))
                    })
                {
                    Some(self.focus_in_fullscreen(cmd))
                } else {
                    self.exit_fullscreen_if_active();
                    None
                }
            }
            FullscreenPolicy::Suppress => {
                debug!("Ignoring {:?} while fullscreen", cmd);
                Some(IpcResponse::Ok)
            }
            FullscreenPolicy::Allow => None,
        }
    }

    // A focused floating window has no column. Runs before the fullscreen
    // policy so an ignored column command does not drop fullscreen either.
    // Some means dispatch is complete; None continues normal dispatch.
    fn apply_floating_policy(&mut self, cmd: &IpcCommand) -> Option<IpcResponse> {
        if self.detached_float_preview().is_some() {
            match cmd {
                IpcCommand::MoveToWorkspace { .. }
                | IpcCommand::MoveToWorkspacePrev
                | IpcCommand::MoveToWorkspaceNext => return None,
                IpcCommand::MoveWindowUp | IpcCommand::MoveWindowDown => {
                    return Some(IpcResponse::Ok);
                }
                _ => {}
            }
        }
        let hwnd = self.focused_floating_window()?;
        match floating_policy(cmd) {
            FloatingPolicy::Target => self.handle_floating_target(cmd, hwnd),
            FloatingPolicy::Ignore => {
                debug!("Ignoring {:?} while a floating window has focus", cmd);
                Some(IpcResponse::Ok)
            }
            FloatingPolicy::Unchanged => None,
        }
    }

    fn handle_floating_target(&mut self, cmd: &IpcCommand, hwnd: u64) -> Option<IpcResponse> {
        match *cmd {
            IpcCommand::CloseWindow => Some(self.handle_close_window()),
            IpcCommand::ToggleFloating | IpcCommand::Tile => Some(self.handle_unfloat_window(hwnd)),
            IpcCommand::Float => Some(IpcResponse::Ok),
            IpcCommand::ToggleSticky => {
                self.toggle_sticky_window(hwnd);
                Some(IpcResponse::Ok)
            }
            IpcCommand::MoveToWorkspace { index } => {
                Some(self.move_window_from_active_workspace(hwnd, index, None, false))
            }
            IpcCommand::MoveToWorkspacePrev => {
                let index = self.relative_workspace_index(false);
                Some(self.move_window_from_active_workspace(hwnd, index, Some(false), false))
            }
            IpcCommand::MoveToWorkspaceNext => {
                let index = self.relative_workspace_index(true);
                Some(self.move_window_from_active_workspace(hwnd, index, Some(true), false))
            }
            IpcCommand::MoveWindowToMonitorLeft => {
                Some(self.move_to_monitor(Some(hwnd), monitor_left_of, "left"))
            }
            IpcCommand::MoveWindowToMonitorRight => {
                Some(self.move_to_monitor(Some(hwnd), monitor_right_of, "right"))
            }
            IpcCommand::MoveWindowToMonitorUp => {
                Some(self.move_to_monitor(Some(hwnd), monitor_above, "up"))
            }
            IpcCommand::MoveWindowToMonitorDown => {
                Some(self.move_to_monitor(Some(hwnd), monitor_below, "down"))
            }
            IpcCommand::ScratchpadStash => {
                self.scratchpad_stash();
                Some(IpcResponse::Ok)
            }
            IpcCommand::ToggleFullscreen => {
                Some(self.toggle_fullscreen_with(|ws| ws.toggle_fullscreen_window(hwnd)))
            }
            IpcCommand::MoveColumnLeft
            | IpcCommand::MoveColumnRight
            | IpcCommand::NudgeLeft
            | IpcCommand::NudgeRight
            | IpcCommand::MoveWindowLeft
            | IpcCommand::MoveWindowRight
            | IpcCommand::MoveWindowUp
            | IpcCommand::MoveWindowDown
            | IpcCommand::SetColumnWidth { .. }
            | IpcCommand::CycleWidth
            | IpcCommand::CycleWidthUp
            | IpcCommand::CycleWidthDown
            | IpcCommand::CycleHeight
            | IpcCommand::CycleHeightUp
            | IpcCommand::CycleHeightDown
            | IpcCommand::CenterColumn
            | IpcCommand::AlignColumnLeft
            | IpcCommand::AlignColumnRight => Some(self.handle_floating_geometry(cmd, hwnd)),
            IpcCommand::Resize { delta } => {
                if self
                    .focused_workspace()
                    .is_some_and(|ws| ws.fullscreen_window_id() == Some(hwnd))
                {
                    debug!("Ignoring {:?} while the floating window is fullscreen", cmd);
                    return Some(IpcResponse::Ok);
                }
                Some(self.execute_checked_workspace_command(
                    CheckedCommandPolicy::NoSync,
                    |ws, _vw| {
                        let before = floating_rect(ws, hwnd);
                        ws.resize_floating(hwnd, delta);
                        if floating_rect(ws, hwnd) != before {
                            info!("Resized floating window {} by {}", hwnd, delta);
                            WorkspaceCommandChange::Structural
                        } else {
                            WorkspaceCommandChange::None
                        }
                    },
                ))
            }
            IpcCommand::QueryFocused => {
                let ws = self.focused_workspace()?;
                // The indices keep pointing at the tiled focus so older clients
                // that ignore `is_floating` still read a valid strip position.
                Some(IpcResponse::FocusedWindow {
                    window_id: Some(hwnd),
                    column_index: ws.focused_column_index(),
                    window_index: ws.focused_window_index_in_column(),
                    row_index: None,
                    is_floating: true,
                })
            }
            IpcCommand::FocusFloating
            | IpcCommand::FocusTiling
            | IpcCommand::SwitchFocusFloatingTiling => Some(self.focus_layer(cmd)),
            IpcCommand::FocusLeft => Some(self.focus_among_floating(hwnd, FloatingFocus::Left)),
            IpcCommand::FocusRight => Some(self.focus_among_floating(hwnd, FloatingFocus::Right)),
            IpcCommand::FocusUp => Some(self.focus_among_floating(hwnd, FloatingFocus::Up)),
            IpcCommand::FocusDown => Some(self.focus_among_floating(hwnd, FloatingFocus::Down)),
            IpcCommand::FocusStart => {
                Some(self.focus_among_floating(hwnd, FloatingFocus::Leftmost))
            }
            IpcCommand::FocusEnd => Some(self.focus_among_floating(hwnd, FloatingFocus::Rightmost)),
            IpcCommand::FocusNext => Some(self.focus_among_floating(hwnd, FloatingFocus::Next)),
            IpcCommand::FocusPrev => Some(self.focus_among_floating(hwnd, FloatingFocus::Prev)),
            _ => None,
        }
    }

    pub(crate) fn move_step_px(&self, monitor: MonitorId) -> Option<i32> {
        self.monitors.get(&monitor).map(|info| {
            leopardwm_platform_win32::scale_px(self.config.behavior.move_step, info.scale_factor)
        })
    }

    fn nudge_tiled(&mut self, left: bool) -> IpcResponse {
        let Some(step) = self.move_step_px(self.focused_monitor) else {
            return IpcResponse::Ok;
        };
        let delta = if left { step as f64 } else { -(step as f64) };
        self.execute_workspace_command(false, false, |ws, vw| {
            ws.scroll_by(delta, vw);
        })
    }

    fn handle_floating_geometry(&mut self, cmd: &IpcCommand, hwnd: u64) -> IpcResponse {
        if self
            .focused_workspace()
            .is_some_and(|ws| ws.fullscreen_window_id() == Some(hwnd))
        {
            debug!("Ignoring {:?} while the floating window is fullscreen", cmd);
            return IpcResponse::Ok;
        }
        if let IpcCommand::SetColumnWidth { fraction } = cmd {
            if let Err(message) = validate_set_width_fraction(*fraction) {
                return IpcResponse::error(message);
            }
        }
        let monitor = self.focused_monitor;
        let Some(info) = self.monitors.get(&monitor) else {
            return IpcResponse::Ok;
        };
        let area = info.work_area;
        let Some(step) = self.move_step_px(monitor) else {
            return IpcResponse::Ok;
        };
        let width_presets = self.config.layout.width_presets.clone();
        let height_presets = self.config.layout.height_presets.clone();
        let resp = self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, _| {
            let before = floating_rect(ws, hwnd);
            match cmd {
                IpcCommand::MoveColumnLeft | IpcCommand::MoveWindowLeft | IpcCommand::NudgeLeft => {
                    ws.move_floating(hwnd, -step, 0, area)
                }
                IpcCommand::MoveColumnRight
                | IpcCommand::MoveWindowRight
                | IpcCommand::NudgeRight => ws.move_floating(hwnd, step, 0, area),
                IpcCommand::MoveWindowUp => ws.move_floating(hwnd, 0, -step, area),
                IpcCommand::MoveWindowDown => ws.move_floating(hwnd, 0, step, area),
                IpcCommand::SetColumnWidth { fraction } => ws.set_floating_size(
                    hwnd,
                    (area.width as f64 * fraction).floor() as i32,
                    true,
                    area,
                ),
                IpcCommand::CycleWidth
                | IpcCommand::CycleWidthUp
                | IpcCommand::CycleWidthDown
                | IpcCommand::CycleHeight
                | IpcCommand::CycleHeightUp
                | IpcCommand::CycleHeightDown => {
                    let horizontal = matches!(
                        cmd,
                        IpcCommand::CycleWidth
                            | IpcCommand::CycleWidthUp
                            | IpcCommand::CycleWidthDown
                    );
                    let cycle = match cmd {
                        IpcCommand::CycleWidthUp | IpcCommand::CycleHeightUp => PresetCycle::Up,
                        IpcCommand::CycleWidthDown | IpcCommand::CycleHeightDown => {
                            PresetCycle::Down
                        }
                        _ => PresetCycle::Wrap,
                    };
                    ws.cycle_floating_size(
                        hwnd,
                        area,
                        if horizontal {
                            &width_presets
                        } else {
                            &height_presets
                        },
                        horizontal,
                        cycle,
                    );
                }
                IpcCommand::CenterColumn => ws.center_floating(hwnd, area),
                IpcCommand::AlignColumnLeft => ws.align_floating(hwnd, area, ColumnAlignment::Left),
                IpcCommand::AlignColumnRight => {
                    ws.align_floating(hwnd, area, ColumnAlignment::Right)
                }
                _ => unreachable!(),
            }
            if floating_rect(ws, hwnd) != before {
                WorkspaceCommandChange::Structural
            } else {
                WorkspaceCommandChange::None
            }
        });
        if matches!(cmd, IpcCommand::CenterColumn) && matches!(resp, IpcResponse::Ok) {
            self.warp_cursor_after_center(hwnd);
        }
        resp
    }

    fn visible_floating_focus_target(
        &self,
        ws: &Workspace,
        key: (MonitorId, usize),
    ) -> Option<u64> {
        self.floating_focus
            .get(&key)
            .copied()
            .filter(|id| ws.is_floating(*id) && !ws.is_minimized(*id))
            .or_else(|| {
                ws.floating_windows()
                    .iter()
                    .rev()
                    .find(|window| !ws.is_minimized(window.id))
                    .map(|window| window.id)
            })
    }

    fn focus_layer(&mut self, cmd: &IpcCommand) -> IpcResponse {
        let Some(ws) = self.focused_workspace() else {
            return IpcResponse::Ok;
        };
        if ws.is_fullscreen() {
            debug!("Ignoring {:?} while fullscreen", cmd);
            return IpcResponse::Ok;
        }
        let floating = self.focused_floating_window();
        let monitor = self.focused_monitor;
        let key = (monitor, self.active_workspace_idx(monitor));
        if let Some(hwnd) = floating {
            if matches!(cmd, IpcCommand::FocusFloating) {
                return IpcResponse::Ok;
            }
            let Some(tiled) = ws.focused_visible_window() else {
                return IpcResponse::Ok;
            };
            self.floating_focus.insert(key, hwnd);
            self.previous_focused_hwnd = Some(tiled);
            self.execute_workspace_command(false, true, |ws, width| {
                ws.ensure_focused_visible_animated(width);
            })
        } else {
            if matches!(cmd, IpcCommand::FocusTiling) {
                return IpcResponse::Ok;
            }
            let target = self.visible_floating_focus_target(ws, key);
            if let Some(target) = target {
                self.previous_focused_hwnd = Some(target);
                self.sync_foreground_window();
            }
            IpcResponse::Ok
        }
    }

    // Focus stays among the floating windows and the strip is left alone.
    // With no floating window that way, focus stays put, except that up/down
    // switch workspace according to workspace_edge_wrap, as they do in the strip,
    // and left/right wrap to the opposite floating window by center when focus_wrap is true.
    fn focus_among_floating(&mut self, hwnd: u64, to: FloatingFocus) -> IpcResponse {
        let Some(ws) = self.focused_workspace() else {
            return IpcResponse::Ok;
        };
        if ws.is_fullscreen() {
            debug!("Ignoring floating focus {:?} while fullscreen", to);
            return IpcResponse::Ok;
        }
        if let Some(target) =
            ws.floating_focus_target_with_wrap(hwnd, to, self.config.behavior.focus_wrap)
        {
            info!("Floating focus {:?} -> {}", to, target);
            self.previous_focused_hwnd = Some(target);
            self.sync_foreground_window();
            return IpcResponse::Ok;
        }
        let wrap = match to {
            FloatingFocus::Up => Some(IpcCommand::WorkspacePrev),
            FloatingFocus::Down => Some(IpcCommand::WorkspaceNext),
            _ => None,
        };
        let edge_wrap = self.focus_edge_wrap();
        match wrap {
            Some(cmd) if edge_wrap != WorkspaceEdgeWrap::Off => {
                self.handle_workspace_prev_next(cmd, edge_wrap == WorkspaceEdgeWrap::Wrap)
            }
            _ => IpcResponse::Ok,
        }
    }

    pub(crate) fn handle_command(&mut self, cmd: IpcCommand) -> IpcResponse {
        // Only navigation that actually changes the selection supersedes a
        // pending reveal. A reflow or a repeat at the edge is not a new choice.
        let before = (self.overview_focus_pending
            && is_focus_navigation(&cmd)
            && self.foreground_placeholder().is_none())
        .then(|| self.focused_command_target());
        let response = self.with_icon_refresh_scope(|state| state.handle_command_inner(cmd));
        if before.is_some_and(|target| target != self.focused_command_target()) {
            self.overview_focus_pending = false;
        }
        response
    }

    fn handle_command_inner(&mut self, cmd: IpcCommand) -> IpcResponse {
        if is_focus_navigation(&cmd) {
            self.pending_sticky_refocus = None;
        }
        // Capture focus before dispatch refreshes previous_focused_hwnd: mouse
        // follows focus (#43) must not warp when navigation leaves focus unchanged.
        let focus_before = (self.config.behavior.mouse_follows_focus && is_focus_navigation(&cmd))
            .then_some(self.previous_focused_hwnd);
        let passed = self.pass_fullscreen_on_strip(&cmd);
        if let Some(resp) = passed.or_else(|| self.apply_floating_policy(&cmd)) {
            self.warp_cursor_if_focus_moved(focus_before);
            return resp;
        }
        let (cmd, cross_selector) = self.cross_monitor_command(cmd);
        let focus_before = (self.config.behavior.mouse_follows_focus && is_focus_navigation(&cmd))
            .then_some(self.previous_focused_hwnd);
        if let Some(resp) = self.apply_fullscreen_policy(&cmd) {
            return resp;
        }
        let resp = match cmd {
            IpcCommand::Record { .. } => IpcResponse::error("Recording requires IPC dispatch"),
            IpcCommand::FocusFloating
            | IpcCommand::FocusTiling
            | IpcCommand::SwitchFocusFloatingTiling => self.focus_layer(&cmd),
            IpcCommand::FocusLeft => self.focus_horizontal(true),
            IpcCommand::FocusRight => self.focus_horizontal(false),
            IpcCommand::FocusUp => self.focus_vertical(true),
            IpcCommand::FocusDown => self.focus_vertical(false),
            IpcCommand::FocusNext => self.execute_workspace_command(false, true, |ws, vw| {
                ws.focus_next();
                ws.ensure_focused_visible_animated(vw);
                info!(
                    "Focus next -> column {} window {}",
                    ws.focused_column_index(),
                    ws.focused_window_index_in_column()
                );
            }),
            IpcCommand::FocusPrev => self.execute_workspace_command(false, true, |ws, vw| {
                ws.focus_prev();
                ws.ensure_focused_visible_animated(vw);
                info!(
                    "Focus prev -> column {} window {}",
                    ws.focused_column_index(),
                    ws.focused_window_index_in_column()
                );
            }),
            IpcCommand::FocusStart
            | IpcCommand::FocusEnd
            | IpcCommand::MoveColumnToStart
            | IpcCommand::MoveColumnToEnd => self.handle_strip_end_command(cmd),
            IpcCommand::MoveColumnLeft => self.execute_strip_mutation(
                CheckedCommandPolicy::WarpOnMove,
                "Moved column left",
                Workspace::move_column_left,
            ),
            IpcCommand::MoveColumnRight => self.execute_strip_mutation(
                CheckedCommandPolicy::WarpOnMove,
                "Moved column right",
                Workspace::move_column_right,
            ),
            IpcCommand::MoveWindowLeft => self.execute_strip_mutation(
                CheckedCommandPolicy::SyncFocusAndWarpOnMove,
                "Moved window left",
                Workspace::move_window_left,
            ),
            IpcCommand::MoveWindowRight => self.execute_strip_mutation(
                CheckedCommandPolicy::SyncFocusAndWarpOnMove,
                "Moved window right",
                Workspace::move_window_right,
            ),
            IpcCommand::ExpelToLeft => self.execute_strip_mutation(
                CheckedCommandPolicy::SyncFocusAndWarpOnMove,
                "Expelled window to left",
                Workspace::expel_to_left,
            ),
            IpcCommand::ExpelToRight => self.execute_strip_mutation(
                CheckedCommandPolicy::SyncFocusAndWarpOnMove,
                "Expelled window to right",
                Workspace::expel_to_right,
            ),
            IpcCommand::ConsumeFromLeft => self.execute_strip_mutation(
                CheckedCommandPolicy::SyncFocus,
                "Consumed window from left",
                Workspace::consume_from_left,
            ),
            IpcCommand::ConsumeFromRight => self.execute_strip_mutation(
                CheckedCommandPolicy::SyncFocus,
                "Consumed window from right",
                Workspace::consume_from_right,
            ),
            IpcCommand::MoveWindowUp => self.move_window_vertical(true),
            IpcCommand::MoveWindowDown => self.move_window_vertical(false),
            IpcCommand::FocusRowUp => self.execute_workspace_command(false, true, |ws, vw| {
                ws.focus_row_up();
                ws.ensure_focused_visible_animated(vw);
                info!("Focused row up -> row {}", ws.focused_row());
            }),
            IpcCommand::FocusRowDown => self.execute_workspace_command(false, true, |ws, vw| {
                ws.focus_row_down();
                ws.ensure_focused_visible_animated(vw);
                info!("Focused row down -> row {}", ws.focused_row());
            }),
            IpcCommand::FocusRow { index } => {
                let target = index;
                self.execute_workspace_command(false, true, move |ws, vw| {
                    ws.focus_row(target);
                    ws.ensure_focused_visible_animated(vw);
                    info!("Focused row -> row {}", ws.focused_row());
                })
            }
            IpcCommand::MoveWindowToRowUp => self.move_window_to_adjacent_row(true),
            IpcCommand::MoveWindowToRowDown => self.move_window_to_adjacent_row(false),
            IpcCommand::FocusMonitorLeft => self.focus_monitor(cross_selector.unwrap_or(monitor_left_of), "left"),
            IpcCommand::FocusMonitorRight => self.focus_monitor(cross_selector.unwrap_or(monitor_right_of), "right"),
            IpcCommand::FocusMonitorUp => self.focus_monitor(monitor_above, "up"),
            IpcCommand::FocusMonitorDown => self.focus_monitor(monitor_below, "down"),
            IpcCommand::FocusMonitorNext => self.focus_monitor(monitor_next, "next"),
            IpcCommand::MoveWindowToMonitorLeft => self.dispatch_horizontal_monitor_move(cross_selector, false),
            IpcCommand::MoveWindowToMonitorRight => self.dispatch_horizontal_monitor_move(cross_selector, true),
            IpcCommand::MoveWindowToMonitorUp => self.move_to_monitor(None, monitor_above, "up"),
            IpcCommand::MoveWindowToMonitorDown => {
                self.move_to_monitor(None, monitor_below, "down")
            }
            IpcCommand::Resize { delta } => {
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, vw| {
                    let changed = ws.resize_focused_column(delta, vw);
                    let outcome = ensure_visible_after_mutation(ws, vw, changed);
                    if changed {
                        info!("Resized column by {}", delta);
                    }
                    outcome
                })
            }
            IpcCommand::NudgeLeft => self.nudge_tiled(true),
            IpcCommand::NudgeRight => self.nudge_tiled(false),
            IpcCommand::Scroll { delta } => self.handle_scroll(delta),
            IpcCommand::QueryWorkspace => self.handle_query_workspace(),
            IpcCommand::QueryFocused => self.handle_query_focused(),
            IpcCommand::QueryHotkeys => self.handle_query_hotkeys(),
            IpcCommand::Refresh => self.handle_refresh(),
            IpcCommand::Apply
                if self.paused && self.pending_idle_layout_reapply =>
            {
                IpcResponse::ApplyPending {
                    message: "Layout application remains pending while tiling is paused"
                        .to_string(),
                }
            }
            IpcCommand::Apply => match self.apply_layout() {
                Ok(LayoutApplyOutcome::Completed) => {
                    info!("Applied layout");
                    IpcResponse::Ok
                }
                Ok(LayoutApplyOutcome::DeferredByRecoveryBarrier) => IpcResponse::ApplyPending {
                    message: "Layout application remains pending while recovery animation placement finishes"
                        .to_string(),
                },
                Err(error) => IpcResponse::error(format!("Failed to apply layout: {}", error)),
            },
            IpcCommand::Reload => self.handle_reload(),
            IpcCommand::TogglePause => {
                if let Err(e) = self.toggle_pause("IPC toggle") {
                    return IpcResponse::error(format!("Failed to apply layout: {}", e));
                }
                IpcResponse::Ok
            }
            IpcCommand::ReleaseAllWindows => match self.release_all_windows() {
                Ok(()) => IpcResponse::Ok,
                Err(e) => IpcResponse::error(format!("Failed to release all windows: {}", e)),
            },
            IpcCommand::ToggleIgnore => self.toggle_ignore(),
            IpcCommand::SetGhostAnimation { enabled } => self.handle_set_ghost_animation(enabled),
            IpcCommand::Stop => {
                // This is handled specially in the event loop
                IpcResponse::Ok
            }
            IpcCommand::PanicRevert => {
                // This is handled specially in the event loop
                IpcResponse::Ok
            }
            IpcCommand::QueryAllWindows => self.handle_query_all_windows(),
            IpcCommand::CloseWindow => self.handle_close_window(),
            IpcCommand::ToggleFloating | IpcCommand::Float => self.handle_toggle_floating(),
            IpcCommand::Tile => IpcResponse::Ok,
            IpcCommand::ScratchpadStash => {
                self.scratchpad_stash();
                IpcResponse::Ok
            }
            IpcCommand::ScratchpadToggle => {
                self.scratchpad_toggle();
                IpcResponse::Ok
            }
            IpcCommand::ToggleSticky => {
                self.toggle_sticky();
                IpcResponse::Ok
            }
            IpcCommand::ToggleNewWindowPlacement => self.handle_toggle_new_window_placement(),
            IpcCommand::ToggleFullscreen => self.handle_toggle_fullscreen(),
            IpcCommand::SetColumnWidth { fraction } => {
                if let Err(message) = validate_set_width_fraction(fraction) {
                    return IpcResponse::error(message);
                }
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, vw| {
                    let changed = ws.set_focused_column_width_fraction(fraction, vw);
                    let outcome = ensure_visible_after_mutation(ws, vw, changed);
                    if changed {
                        info!("Set column width fraction to {:.3}", fraction);
                    }
                    outcome
                })
            }
            IpcCommand::CenterColumn => {
                let resp = self.execute_workspace_command(false, false, |ws, vw| {
                    ws.center_focused_column_animated(vw);
                    info!("Centered focused column");
                });
                if matches!(resp, IpcResponse::Ok) {
                    if let Some(hwnd) = self
                        .focused_workspace()
                        .and_then(|ws| ws.focused_visible_window())
                    {
                        self.warp_cursor_after_center(hwnd);
                    }
                }
                resp
            }
            IpcCommand::AlignColumnLeft => self.execute_workspace_command(false, false, |ws, vw| {
                ws.align_focused_column_animated(ColumnAlignment::Left, vw);
            }),
            IpcCommand::AlignColumnRight => self.execute_workspace_command(false, false, |ws, vw| {
                ws.align_focused_column_animated(ColumnAlignment::Right, vw);
            }),
            IpcCommand::MaximizeColumn => self.execute_workspace_command(true, false, |ws, vw| {
                let entering = ws.toggle_maximize_column(vw);
                ws.center_focused_column_animated(vw);
                info!("Maximize column: {}", if entering { "on" } else { "off" });
            }),
            IpcCommand::EqualizeColumnWidths => self.reset_or_equalize_column_widths(),
            IpcCommand::CycleWidth
            | IpcCommand::CycleHeight
            | IpcCommand::CycleWidthUp
            | IpcCommand::CycleWidthDown
            | IpcCommand::CycleHeightUp
            | IpcCommand::CycleHeightDown => self.handle_preset_cycle(cmd),
            IpcCommand::EqualizeColumnHeights => {
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, _vw| {
                    if ws.equalize_focused_column_heights() {
                        info!("Equalized column heights");
                        WorkspaceCommandChange::Structural
                    } else {
                        WorkspaceCommandChange::None
                    }
                })
            }
            IpcCommand::QueryStatus => self.handle_query_status(),
            IpcCommand::WorkspacePrev | IpcCommand::WorkspaceNext | IpcCommand::WorkspaceLast => {
                self.handle_workspace_navigation(cmd)
            }
            IpcCommand::MoveToWorkspacePrev => self.handle_move_to_workspace_relative(false),
            IpcCommand::MoveToWorkspaceNext => self.handle_move_to_workspace_relative(true),
            IpcCommand::SwitchWorkspace { index } => self.handle_switch_workspace(index),
            IpcCommand::SwitchWorkspaceOnMonitor {
                monitor_device_name,
                index,
            } => self.handle_switch_workspace_on_monitor(&monitor_device_name, index),
            IpcCommand::MoveToWorkspace { index } => self.handle_move_to_workspace(index),
            IpcCommand::HealthCheck => self.handle_health_check(),
            IpcCommand::WriteDiagnosticSnapshot { requester_version, requester_integrity } => {
                match crate::diagnostic_snapshot::create_diagnostic_snapshot(self, "CLI", requester_version, requester_integrity) {
                    Ok(path) => IpcResponse::DiagnosticSnapshotWritten { path: path.to_string_lossy().into_owned() },
                    Err(error) => {
                        warn!("IPC: cannot create diagnostic snapshot: {}", log_text::text(&error));
                        IpcResponse::error(format!("Failed to write diagnostic snapshot: {error}"))
                    },
                }
            }
            IpcCommand::GetAutoStart => {
                match leopardwm_platform_win32::autostart::get_autostart() {
                    Ok(enabled) => IpcResponse::AutoStartState { enabled },
                    Err(e) => IpcResponse::error(format!("Failed to read auto-start state: {}", e)),
                }
            }
            IpcCommand::SetAutoStart { enabled } => self.handle_set_auto_start(enabled),
            IpcCommand::QueryWorkspaceState => IpcResponse::error(
                "QueryWorkspaceState must be handled by the IPC server, not the main command \
                 loop — this is an internal routing bug.",
            ),
            IpcCommand::Subscribe { .. } => {
                // Subscribe is handled out-of-band by ipc_server.rs
                // (per-client task acquires AppState directly so subscribe
                // + snapshot are atomic). Reaching this arm means the IPC
                // server accidentally routed a Subscribe through the
                // command path — it's a bug, not a user error.
                IpcResponse::error(
                    "Subscribe must be handled in stream mode by the IPC server, not the main \
                     command loop — this is an internal routing bug.",
                )
            }
            IpcCommand::ToggleOverview => {
                self.toggle_overview();
                IpcResponse::Ok
            }
            IpcCommand::ToggleTabbed => self.execute_checked_workspace_command(
                CheckedCommandPolicy::NoSync,
                |ws, _vw| {
                if ws.toggle_focused_column_tabbed_mode() {
                    info!("Toggled tabbed mode on focused column");
                    WorkspaceCommandChange::Structural
                } else {
                    WorkspaceCommandChange::None
                }
            }),
            IpcCommand::SetActiveTab { column, tab } => self.handle_set_active_tab(column, tab),
        };
        self.warp_cursor_if_focus_moved(focus_before);
        resp
    }

    fn cursor_warp_target_point(&self, hwnd: u64, viewport: Option<Rect>) -> Option<(i32, i32)> {
        let rect = self.cursor_warp_target_rect(hwnd, viewport)?;
        leopardwm_platform_win32::cursor_warp_point_in_bounds(rect, viewport)
    }

    fn cursor_warp_target_rect(&self, hwnd: u64, viewport: Option<Rect>) -> Option<Rect> {
        if self.paused || self.is_application_fullscreen(hwnd) {
            return None;
        }
        let viewport = viewport?;
        let workspace = self.focused_workspace()?;
        // Horizontal scroll animations keep `row.scroll_offset` at the start
        // until completion, so settle a clone before reading the target rect.
        let placements = if workspace.is_animating() {
            let mut settled = workspace.clone();
            settled.stop_animation();
            settled.compute_placements(viewport)
        } else {
            workspace.compute_placements(viewport)
        };
        placements
            .into_iter()
            .find(|p| p.window_id == hwnd && p.visibility == Visibility::Visible)
            .map(|p| p.rect)
            .filter(|rect| rect.width > 0 && rect.height > 0)
    }

    // `before` is None when mouse_follows_focus does not apply to the command.
    fn warp_cursor_if_focus_moved(&mut self, before: Option<Option<u64>>) {
        // The strip overview shows the window somewhere else than it is.
        if self.open_strip.is_some() {
            return;
        }
        let Some(before) = before else {
            return;
        };
        let Some(hwnd) = self.previous_focused_hwnd else {
            return;
        };
        if Some(hwnd) == before {
            return;
        }
        self.warp_cursor_to_window_target(hwnd, true);
    }

    fn warp_cursor_after_center(&mut self, hwnd: u64) {
        if self.config.behavior.mouse_follows_focus
            && self.open_strip.is_none()
            && self.drag_state.is_none()
            && self.resize_hwnd.is_none()
        {
            self.warp_cursor_to_window_target(hwnd, false);
        }
    }

    // `allow_window_fallback` stays false for tiled moves so paused and
    // application-fullscreen states do not fall back to a live-window warp.
    fn warp_cursor_to_window_target(&mut self, hwnd: u64, allow_window_fallback: bool) {
        let viewport = self
            .monitors
            .contains_key(&self.focused_monitor)
            .then(|| self.layout_viewport(self.focused_monitor));
        let target_point = self.cursor_warp_target_point(hwnd, viewport);
        if target_point.is_none() && !allow_window_fallback {
            return;
        }
        #[cfg(not(test))]
        if let Some((cx, cy)) = target_point {
            leopardwm_platform_win32::warp_cursor_to_point(cx, cy);
        } else {
            leopardwm_platform_win32::warp_cursor_to_window(hwnd, viewport);
        }
        #[cfg(test)]
        {
            let target = target_point.map_or(
                crate::state::CursorWarpTarget::Window {
                    hwnd,
                    bounds: viewport,
                },
                |(cx, cy)| crate::state::CursorWarpTarget::Point(cx, cy),
            );
            self.cursor_warp_targets.push(target);
        }
    }

    fn handle_scroll(&mut self, delta: f64) -> IpcResponse {
        #[cfg(not(test))]
        let cursor_pos = leopardwm_platform_win32::get_cursor_pos();
        #[cfg(test)]
        let cursor_pos: Option<(i32, i32)> = None;

        let viewport = self.layout_viewport(self.focused_monitor);
        self.execute_workspace_command(false, false, move |ws, vw| {
            let mut scrolled = false;
            if let Some((cx, cy)) = cursor_pos {
                let rects = ws.row_rects(viewport);
                for (idx, r) in rects.iter().enumerate() {
                    if r.contains_point(cx, cy) {
                        ws.scroll_row_by(idx, delta, vw);
                        scrolled = true;
                        break;
                    }
                }
            }
            if !scrolled {
                ws.scroll_by(delta, vw);
            }
            info!("Scrolled by {}", delta);
        })
    }

    fn handle_preset_cycle(&mut self, cmd: IpcCommand) -> IpcResponse {
        match cmd {
            IpcCommand::CycleWidth => {
                let presets = self.config.layout.width_presets.clone();
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, vw| {
                    let changed = ws.cycle_width(&presets, vw);
                    let outcome = ensure_visible_after_mutation(ws, vw, changed);
                    if changed {
                        info!("Cycled column width");
                    }
                    outcome
                })
            }
            IpcCommand::CycleHeight => {
                let presets = self.config.layout.height_presets.clone();
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, _vw| {
                    if ws.cycle_height(&presets) {
                        info!("Cycled window height");
                        WorkspaceCommandChange::Structural
                    } else {
                        WorkspaceCommandChange::None
                    }
                })
            }
            IpcCommand::CycleWidthUp => {
                let presets = self.config.layout.width_presets.clone();
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, vw| {
                    let changed = ws.cycle_width_up(&presets, vw);
                    let outcome = ensure_visible_after_mutation(ws, vw, changed);
                    if changed {
                        info!("Cycled column width up");
                    }
                    outcome
                })
            }
            IpcCommand::CycleWidthDown => {
                let presets = self.config.layout.width_presets.clone();
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, vw| {
                    let changed = ws.cycle_width_down(&presets, vw);
                    let outcome = ensure_visible_after_mutation(ws, vw, changed);
                    if changed {
                        info!("Cycled column width down");
                    }
                    outcome
                })
            }
            IpcCommand::CycleHeightUp => {
                let presets = self.config.layout.height_presets.clone();
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, _vw| {
                    if ws.cycle_height_up(&presets) {
                        info!("Cycled window height up");
                        WorkspaceCommandChange::Structural
                    } else {
                        WorkspaceCommandChange::None
                    }
                })
            }
            IpcCommand::CycleHeightDown => {
                let presets = self.config.layout.height_presets.clone();
                self.execute_checked_workspace_command(CheckedCommandPolicy::NoSync, |ws, _vw| {
                    if ws.cycle_height_down(&presets) {
                        info!("Cycled window height down");
                        WorkspaceCommandChange::Structural
                    } else {
                        WorkspaceCommandChange::None
                    }
                })
            }
            _ => unreachable!(),
        }
    }

    pub(crate) fn cross_monitor_command(
        &self,
        cmd: IpcCommand,
    ) -> (IpcCommand, Option<MonitorSelector>) {
        match cmd {
            IpcCommand::FocusLeft
                if self.config.behavior.focus_crosses_monitors
                    && self.crosses_monitor_edge(true, monitor_left_of) =>
            {
                (IpcCommand::FocusMonitorLeft, Some(monitor_left_of))
            }
            IpcCommand::FocusRight
                if self.config.behavior.focus_crosses_monitors
                    && self.crosses_monitor_edge(false, monitor_right_of) =>
            {
                (IpcCommand::FocusMonitorRight, Some(monitor_right_of))
            }
            IpcCommand::MoveColumnLeft
                if self.config.behavior.move_crosses_monitors
                    && self.has_non_minimized_tiled_focus()
                    && self.crosses_monitor_edge(true, monitor_left_of) =>
            {
                (IpcCommand::MoveWindowToMonitorLeft, Some(monitor_left_of))
            }
            IpcCommand::MoveColumnRight
                if self.config.behavior.move_crosses_monitors
                    && self.has_non_minimized_tiled_focus()
                    && self.crosses_monitor_edge(false, monitor_right_of) =>
            {
                (IpcCommand::MoveWindowToMonitorRight, Some(monitor_right_of))
            }
            _ => (cmd, None),
        }
    }

    fn has_non_minimized_tiled_focus(&self) -> bool {
        self.focused_workspace().is_some_and(|ws| {
            ws.focused_window()
                .is_some_and(|window| !ws.is_minimized(window))
        })
    }

    fn crosses_monitor_edge(
        &self,
        left: bool,
        select: fn(&[MonitorInfo], MonitorId) -> Option<&MonitorInfo>,
    ) -> bool {
        self.focused_workspace()
            .is_some_and(|ws| !ws.has_visible_column(left))
            && select(
                &self.monitors.values().cloned().collect::<Vec<_>>(),
                self.focused_monitor,
            )
            .is_some()
    }

    fn focus_monitor(
        &mut self,
        select: fn(&[MonitorInfo], MonitorId) -> Option<&MonitorInfo>,
        dir: &str,
    ) -> IpcResponse {
        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        if let Some(target) = select(&monitors, self.focused_monitor) {
            let target_id = target.id;
            self.focused_monitor = target_id;
            info!("Focused monitor {} -> {}", dir, target_id);
            if let Err(e) = self.apply_layout() {
                return IpcResponse::error(format!("Failed to apply layout: {}", e));
            }
            self.sync_foreground_window();
        } else {
            info!("No monitor {}", dir);
        }
        IpcResponse::Ok
    }

    fn handle_query_focused(&mut self) -> IpcResponse {
        if let Some(workspace) = self.focused_workspace() {
            IpcResponse::FocusedWindow {
                window_id: workspace.focused_window(),
                row_index: (workspace.row_count() > 1).then(|| workspace.focused_row()),
                column_index: workspace.focused_column_index(),
                window_index: workspace.focused_window_index_in_column(),
                is_floating: false,
            }
        } else {
            IpcResponse::error("No focused workspace")
        }
    }

    fn handle_refresh(&mut self) -> IpcResponse {
        match self.enumerate_and_add_windows() {
            Ok(added) => {
                let prune = self.prune_stale_windows();
                info!("Refreshed: added {} new windows across all monitors", added);
                self.complete_refresh_layout(prune)
            }
            Err(e) => IpcResponse::error(format!("Failed to enumerate windows: {}", e)),
        }
    }

    pub(crate) fn complete_refresh_layout(
        &mut self,
        prune: crate::helpers::StalePruneLayout,
    ) -> IpcResponse {
        match prune {
            crate::helpers::StalePruneLayout::Applied => IpcResponse::Ok,
            crate::helpers::StalePruneLayout::Unchanged => {
                if let Err(e) = self.apply_layout() {
                    IpcResponse::error(format!("Failed to apply layout: {}", e))
                } else {
                    IpcResponse::Ok
                }
            }
            crate::helpers::StalePruneLayout::Failed(e) => {
                IpcResponse::error(format!("Failed to apply layout: {}", e))
            }
        }
    }

    fn handle_reload(&mut self) -> IpcResponse {
        self.reload_config(true)
    }

    pub(crate) fn reload_config(&mut self, log_validation_warnings: bool) -> IpcResponse {
        self.settings_health_dirty = true;
        match Config::load() {
            Ok(mut new_config) => {
                let warnings = new_config.validate();
                for warning in &warnings {
                    if log_validation_warnings {
                        warn!(
                            "Config: {} - {}",
                            warning.field,
                            log_text::text(&warning.message)
                        );
                    }
                }
                self.config_warnings = warnings;
                self.apply_config(new_config);
                if let Err(e) = self.apply_layout() {
                    return IpcResponse::error(format!("Failed to apply layout: {}", e));
                }
                self.broadcast_event(leopardwm_ipc::IpcEvent::ConfigReloaded);
                IpcResponse::Ok
            }
            Err(e) => IpcResponse::error(format!("Failed to reload config: {}", e)),
        }
    }

    fn handle_set_ghost_animation(&mut self, enabled: Option<bool>) -> IpcResponse {
        if let Some(new_value) = enabled {
            // Aborts any active ghost transition first — the flag
            // flip mid-flight would otherwise leak handles.
            self.abort_active_ghost_transition();
            self.config.behavior.swap_chain_ghost_animation = new_value;
        }
        IpcResponse::BoolValue {
            value: self.config.behavior.swap_chain_ghost_animation,
        }
    }

    pub(crate) fn focused_command_target(&self) -> Option<u64> {
        self.focused_floating_window()
            .or_else(|| self.focused_workspace().and_then(|ws| ws.focused_window()))
    }

    pub(crate) fn workspace_move_target(&self) -> Option<u64> {
        let ws = self.focused_workspace()?;
        self.previous_focused_hwnd
            .filter(|hwnd| ws.contains_window(*hwnd))
            .or_else(|| ws.focused_window())
    }

    fn handle_close_window(&mut self) -> IpcResponse {
        if let Some(hwnd) = self.focused_command_target() {
            if let Err(e) = leopardwm_platform_win32::close_window(hwnd) {
                return IpcResponse::error(format!("Failed to close window: {}", e));
            }
            info!("Closed window {}", hwnd);
        } else {
            info!("No focused window to close");
        }
        IpcResponse::Ok
    }

    fn handle_toggle_new_window_placement(&mut self) -> IpcResponse {
        use crate::config::NewWindowPlacement;
        let next = match self.config.behavior.new_window_placement {
            NewWindowPlacement::NewColumn => NewWindowPlacement::InColumn,
            NewWindowPlacement::InColumn => NewWindowPlacement::NewColumn,
        };
        self.config.behavior.new_window_placement = next;
        let _ = self.config.save();
        info!("New-window placement set to {:?}", next);
        IpcResponse::Ok
    }

    fn handle_toggle_fullscreen(&mut self) -> IpcResponse {
        self.toggle_fullscreen_with(Workspace::toggle_fullscreen)
    }

    fn toggle_fullscreen_with(
        &mut self,
        toggle: impl FnOnce(&mut Workspace) -> bool,
    ) -> IpcResponse {
        let resp = self.execute_workspace_command(true, false, |ws, _vw| {
            let entering = toggle(ws);
            info!("Fullscreen: {}", if entering { "on" } else { "off" });
        });
        if self
            .focused_workspace()
            .is_some_and(|ws| ws.is_fullscreen())
        {
            self.hide_border();
        } else {
            self.sync_foreground_window();
        }
        resp
    }

    fn handle_query_status(&mut self) -> IpcResponse {
        let uptime = self.start_time.elapsed().as_secs();
        let total_windows: usize = self
            .workspaces
            .values()
            .flat_map(|ws_vec| ws_vec.iter())
            .map(|ws| ws.window_count() + ws.floating_count())
            .sum();
        IpcResponse::StatusInfo {
            version: env!("CARGO_PKG_VERSION").to_string(),
            monitors: self.monitors.len(),
            total_windows,
            uptime_seconds: uptime,
        }
    }

    /// Workspace indices (0..9) on `monitor` that relative navigation, edge
    /// focus, and the strip overview stop at. With `skip_empty_workspaces` on,
    /// that is each workspace holding a non-sticky window plus one reachable
    /// empty slot: the first after the highest occupied, or the lowest empty
    /// when workspace 9 is occupied (none extra when all nine are occupied).
    pub(crate) fn workspace_stops(&self, monitor: MonitorId) -> [bool; 9] {
        if !self.config.behavior.skip_empty_workspaces {
            return [true; 9];
        }
        let Some(workspaces) = self.workspaces.get(&monitor) else {
            return [false; 9];
        };
        let sticky_followers = self.sticky_followers();
        let mut stops = [false; 9];
        for (idx, ws) in workspaces.iter().enumerate().take(9) {
            stops[idx] = ws
                .all_window_ids()
                .iter()
                .any(|hwnd| !sticky_followers.contains(hwnd));
        }
        if let Some(highest) = stops.iter().rposition(|&occupied| occupied) {
            let extra = (highest + 1 < 9)
                .then_some(highest + 1)
                .or_else(|| stops.iter().position(|&occupied| !occupied));
            if let Some(idx) = extra {
                stops[idx] = true;
            }
        }
        stops
    }

    pub(crate) fn handle_workspace_prev_next(
        &mut self,
        cmd: IpcCommand,
        wrap: bool,
    ) -> IpcResponse {
        const COUNT: usize = 9;
        let monitor = self.focused_monitor;
        let current = self.active_workspace_idx(monitor);
        let forward = match cmd {
            IpcCommand::WorkspacePrev => false,
            IpcCommand::WorkspaceNext => true,
            _ => unreachable!(),
        };
        let stops = self.workspace_stops(monitor);
        let target = (1..COUNT).find_map(|distance| {
            let idx = if wrap {
                if forward {
                    (current + distance) % COUNT
                } else {
                    (current + COUNT - distance) % COUNT
                }
            } else if forward {
                current.checked_add(distance).filter(|&idx| idx < COUNT)?
            } else {
                current.checked_sub(distance)?
            };
            stops[idx].then_some(idx)
        });
        let Some(target) = target else {
            return IpcResponse::Ok;
        };
        self.handle_switch_workspace_with_direction((target + 1) as u8, Some(forward))
    }

    fn handle_move_to_workspace_relative(&mut self, forward: bool) -> IpcResponse {
        self.handle_move_to_workspace_with_direction(
            self.relative_workspace_index(forward),
            Some(forward),
        )
    }

    /// The 1-based index of the workspace next to the active one, wrapping.
    fn relative_workspace_index(&self, forward: bool) -> u8 {
        const COUNT: usize = 9;
        let current = self.active_workspace_idx(self.focused_monitor);
        let target = if forward {
            (current + 1) % COUNT
        } else {
            (current + COUNT - 1) % COUNT
        };
        (target + 1) as u8
    }

    fn focus_horizontal(&mut self, left: bool) -> IpcResponse {
        let focus_wrap = self.config.behavior.focus_wrap;
        self.execute_workspace_command(false, true, |ws, vw| {
            if left {
                ws.focus_left_with_wrap(focus_wrap);
            } else {
                ws.focus_right_with_wrap(focus_wrap);
            }
            ws.ensure_focused_visible_animated(vw);
            info!(
                "Focus {} -> column {}",
                if left { "left" } else { "right" },
                ws.focused_column_index()
            );
        })
    }

    /// `workspace_edge_wrap` for focus. The strip overview stacks the workspaces
    /// in plain sight, so there focus always crosses the edge.
    fn focus_edge_wrap(&self) -> WorkspaceEdgeWrap {
        match self.config.behavior.workspace_edge_wrap {
            WorkspaceEdgeWrap::Off if self.open_strip.is_some() => WorkspaceEdgeWrap::Clamp,
            mode => mode,
        }
    }

    fn focus_across_edge(&mut self, up: bool) -> IpcResponse {
        let cmd = if up {
            IpcCommand::WorkspacePrev
        } else {
            IpcCommand::WorkspaceNext
        };
        let wrap = self.focus_edge_wrap() == WorkspaceEdgeWrap::Wrap;
        self.handle_workspace_prev_next(cmd, wrap)
    }

    /// On the strip overview Up and Down go straight past a fullscreen window,
    /// the only one its workspace shows, and leave it fullscreen.
    fn pass_fullscreen_on_strip(&mut self, cmd: &IpcCommand) -> Option<IpcResponse> {
        let up = match cmd {
            IpcCommand::FocusUp => true,
            IpcCommand::FocusDown => false,
            _ => return None,
        };
        let fullscreen = self
            .focused_workspace()
            .is_some_and(|ws| ws.is_fullscreen());
        (self.open_strip.is_some() && fullscreen).then(|| self.focus_across_edge(up))
    }

    fn focus_vertical(&mut self, up: bool) -> IpcResponse {
        let edge_wrap = self.focus_edge_wrap();
        let empty_workspace = self.focused_workspace().is_some_and(|ws| ws.is_empty());
        let empty_outer_row = self.focused_workspace().is_some_and(|ws| {
            ws.row_count() > 1
                && ws.rows()[ws.focused_row()].columns().is_empty()
                && if up {
                    ws.focused_row() == 0
                } else {
                    ws.focused_row() + 1 == ws.row_count()
                }
        });
        if edge_wrap != WorkspaceEdgeWrap::Off
            && (empty_workspace
                || empty_outer_row
                || self.focus_at_vertical_edge(up)
                || (self.open_strip.is_some() && self.no_window_beyond_focus(up)))
        {
            return self.focus_across_edge(up);
        }
        self.execute_workspace_command(false, true, |ws, vw| {
            let source_row = ws.focused_row();
            if up {
                ws.focus_up();
            } else {
                ws.focus_down();
            }
            if ws.focused_row() != source_row {
                ws.ensure_focused_visible_animated(vw);
            }
            info!(
                "Focus {} -> window {}",
                if up { "up" } else { "down" },
                ws.focused_window_index_in_column()
            );
        })
    }

    /// Vertical move (`move_window_up`/`move_window_down` within a column). With
    /// `workspace_edge_wrap` on, a press at the workspace's top/bottom edge moves
    /// the focused window to the adjacent workspace instead of no-oping.
    fn move_window_vertical(&mut self, up: bool) -> IpcResponse {
        let edge_move = self.vertical_workspace_move(up);
        let followed_fullscreen_edge_move = matches!(edge_move, VerticalWorkspaceMove::CrossEdge)
            && self.config.behavior.follow_window_to_workspace
            && self.focused_workspace().is_some_and(|ws| {
                ws.fullscreen_window_id().is_some_and(|hwnd| {
                    !ws.is_floating(hwnd)
                        && ws.focused_window() == Some(hwnd)
                        && self.workspace_move_target() == Some(hwnd)
                })
            });
        if !followed_fullscreen_edge_move {
            self.exit_fullscreen_if_active();
        }
        match edge_move {
            VerticalWorkspaceMove::CrossEdge => {
                return self.handle_move_to_workspace_relative(!up);
            }
            VerticalWorkspaceMove::Blocked => return IpcResponse::Ok,
            VerticalWorkspaceMove::WithinWorkspace => {}
        }
        let move_across_rows = self.config.behavior.move_window_across_rows;
        self.execute_checked_workspace_command(
            CheckedCommandPolicy::SyncFocusAndWarpOnMove,
            move |ws, vw| {
                let source_row = ws.focused_row();
                let moved = if up {
                    ws.move_window_up(move_across_rows)
                } else {
                    ws.move_window_down(move_across_rows)
                };
                if ws.focused_row() != source_row {
                    ws.reconcile_scroll_bounds(vw);
                    ws.ensure_focused_visible_animated(vw);
                }
                if moved {
                    info!("Moved window {} in column", if up { "up" } else { "down" });
                    WorkspaceCommandChange::Structural
                } else {
                    WorkspaceCommandChange::None
                }
            },
        )
    }

    fn vertical_workspace_move(&self, up: bool) -> VerticalWorkspaceMove {
        let mode = self.config.behavior.workspace_edge_wrap;
        if mode == WorkspaceEdgeWrap::Off || !self.focus_at_vertical_edge(up) {
            return VerticalWorkspaceMove::WithinWorkspace;
        }
        let current = self.active_workspace_idx(self.focused_monitor);
        if mode == WorkspaceEdgeWrap::Clamp && ((up && current == 0) || (!up && current == 8)) {
            VerticalWorkspaceMove::Blocked
        } else {
            VerticalWorkspaceMove::CrossEdge
        }
    }

    /// Whether vertical focus/move is pinned at the top (`up = true`) or bottom
    /// (`up = false`) of the focused workspace, so it can't move within it.
    fn focus_at_vertical_edge(&self, up: bool) -> bool {
        self.focused_workspace().is_some_and(|ws| {
            if up {
                ws.at_workspace_top()
            } else {
                ws.at_workspace_bottom()
            }
        })
    }

    /// Whether nothing above (`up = true`) or below the focused window can take
    /// the focus. Unlike [`Self::focus_at_vertical_edge`] this counts the
    /// outermost tab, from where the desktop cycles, and skips minimized windows,
    /// so that the focus cannot get stuck in a column of the strip overview.
    fn no_window_beyond_focus(&self, up: bool) -> bool {
        self.focused_workspace().is_some_and(|ws| {
            let outer_row = if up { 0 } else { ws.row_count() - 1 };
            let Some(col) = ws.columns().get(ws.focused_column_index()) else {
                return false;
            };
            let focused = ws.focused_window_index_in_column();
            let mut beyond = col.windows().iter().enumerate().filter(|&(idx, _)| {
                if up {
                    idx < focused
                } else {
                    idx > focused
                }
            });
            ws.focused_row() == outer_row && beyond.all(|(_, &wid)| ws.is_minimized(wid))
        })
    }

    fn dispatch_horizontal_monitor_move(
        &mut self,
        cross_selector: Option<MonitorSelector>,
        right: bool,
    ) -> IpcResponse {
        if let Some(select) = cross_selector {
            self.move_column_to_monitor(select, right)
        } else if right {
            self.move_to_monitor(None, monitor_right_of, "right")
        } else {
            self.move_to_monitor(None, monitor_left_of, "left")
        }
    }

    fn move_column_to_monitor(
        &mut self,
        select: MonitorSelector,
        insert_at_start: bool,
    ) -> IpcResponse {
        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        if let Some(target) = select(&monitors, self.focused_monitor) {
            match self.move_focused_column_to_monitor_transactional(target.id, insert_at_start) {
                Ok(Some(hwnd)) => {
                    info!(
                        "Moved column containing window {} to monitor {}",
                        hwnd, target.id
                    );
                    if let Err(e) = self.apply_layout() {
                        return IpcResponse::error(format!("Failed to apply layout: {}", e));
                    }
                    self.sync_foreground_window();
                }
                Ok(None) => info!("No focused column to move"),
                Err(message) => return IpcResponse::error(message),
            }
        }
        IpcResponse::Ok
    }

    /// Moves `window`, or the focused window when `None`.
    fn move_to_monitor(
        &mut self,
        window: Option<u64>,
        select: fn(&[MonitorInfo], MonitorId) -> Option<&MonitorInfo>,
        dir: &str,
    ) -> IpcResponse {
        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        if let Some(target) = select(&monitors, self.focused_monitor) {
            let target_id = target.id;
            let moved = match window {
                Some(hwnd) => self.move_window_to_monitor_transactional(hwnd, target_id),
                None => self.move_focused_window_to_monitor_transactional(target_id),
            };
            match moved {
                Ok(Some(hwnd)) => {
                    info!("Moved window {} to monitor {}", hwnd, target_id);
                    if let Err(e) = self.apply_layout() {
                        return IpcResponse::error(format!("Failed to apply layout: {}", e));
                    }
                    self.sync_foreground_window();
                }
                Ok(None) => info!("No focused window to move"),
                Err(message) => return IpcResponse::error(message),
            }
        } else {
            info!("No monitor {}", dir);
        }
        IpcResponse::Ok
    }

    fn handle_query_workspace(&mut self) -> IpcResponse {
        let active_idx = self.active_workspace_idx(self.focused_monitor);
        let active_workspace_name = self.config.workspaces.name_for(active_idx);
        let focused_rows = self.focused_layout_rows();
        if let Some(workspace) = self.focused_workspace() {
            IpcResponse::WorkspaceState {
                columns: workspace.column_count(),
                windows: workspace.window_count(),
                focused_column: workspace.focused_column_index(),
                focused_window: workspace.focused_window_index_in_column(),
                scroll_offset: workspace.scroll_offset(),
                total_width: workspace.total_width(self.viewport_width_for(self.focused_monitor)),
                active_workspace: active_idx as u8 + 1,
                active_workspace_name,
                focused_row: workspace.focused_row(),
                rows: focused_rows,
            }
        } else {
            IpcResponse::error("No focused workspace")
        }
    }

    fn handle_query_hotkeys(&self) -> IpcResponse {
        let catalog = leopardwm_ipc::hotkeys::hotkey_catalog();
        let mut bindings_by_action: HashMap<String, Vec<String>> = HashMap::new();
        let resolved = resolve_hotkeys(&self.config.hotkeys);
        for entry in resolved.bindings {
            if entry.executable {
                bindings_by_action
                    .entry(entry.action_id)
                    .or_default()
                    .push(entry.binding);
            }
        }

        let mut hotkeys: Vec<_> = catalog
            .into_iter()
            .map(|action| {
                let mut bindings = bindings_by_action.remove(&action.id).unwrap_or_default();
                bindings.sort();
                HotkeyBindingInfo {
                    action_id: action.id,
                    label: action.label,
                    group: action.group.to_string(),
                    enabled: !bindings.is_empty(),
                    bindings,
                }
            })
            .collect();

        let mut extra_actions: Vec<_> = bindings_by_action.into_iter().collect();
        extra_actions.sort_by(|(left, _), (right, _)| left.cmp(right));
        hotkeys.extend(extra_actions.into_iter().map(|(action_id, mut bindings)| {
            bindings.sort();
            HotkeyBindingInfo {
                label: humanize_action_id(&action_id),
                group: "Other".to_string(),
                action_id,
                enabled: !bindings.is_empty(),
                bindings,
            }
        }));
        IpcResponse::HotkeyList {
            hotkeys,
            scroll_modifier: self.config.hotkeys.scroll_modifier.clone(),
            issues: resolved.issues,
        }
    }

    fn handle_query_all_windows(&mut self) -> IpcResponse {
        let mut windows = Vec::new();

        let focused_hwnd = self.focused_workspace().and_then(|ws| ws.focused_window());

        let win_info_map: HashMap<u64, (String, String, u32)> = match enumerate_windows() {
            Ok(wins) => wins
                .into_iter()
                .map(|w| (w.hwnd, (w.title, w.class_name, w.process_id)))
                .collect(),
            Err(_) => HashMap::new(),
        };

        for (monitor_id, ws_vec) in &self.workspaces {
            for workspace in ws_vec {
                // Tiled windows
                for (row_idx, row) in workspace.rows().iter().enumerate() {
                    for (col_idx, column) in row.columns().iter().enumerate() {
                        for (win_idx, &window_id) in column.windows().iter().enumerate() {
                            let (title, class_name, process_id) =
                                win_info_map.get(&window_id).cloned().unwrap_or_else(|| {
                                    ("Unknown".to_string(), "Unknown".to_string(), 0)
                                });

                            let executable = get_process_executable(process_id).unwrap_or_default();

                            // Get rect from computed placements
                            let rect = self
                                .monitors
                                .contains_key(monitor_id)
                                .then(|| {
                                    workspace.compute_placements(self.layout_viewport(*monitor_id))
                                })
                                .and_then(|placements| {
                                    placements
                                        .into_iter()
                                        .find(|p| p.window_id == window_id)
                                        .map(|p| p.rect)
                                })
                                .unwrap_or_else(|| Rect::new(0, 0, 0, 0));

                            windows.push(leopardwm_ipc::WindowInfo {
                                window_id,
                                title,
                                class_name,
                                process_id,
                                executable,
                                rect: leopardwm_ipc::IpcRect::new(
                                    rect.x,
                                    rect.y,
                                    rect.width,
                                    rect.height,
                                ),
                                row_index: (workspace.row_count() > 1).then_some(row_idx),
                                column_index: Some(col_idx),
                                window_index: Some(win_idx),
                                monitor_id: *monitor_id as i64,
                                is_floating: false,
                                is_focused: Some(window_id) == focused_hwnd,
                            });
                        }
                    }
                }

                for floating in workspace.floating_windows() {
                    let (title, class_name, process_id) = win_info_map
                        .get(&floating.id)
                        .cloned()
                        .unwrap_or_else(|| ("Unknown".to_string(), "Unknown".to_string(), 0));

                    let executable = get_process_executable(process_id).unwrap_or_default();

                    windows.push(leopardwm_ipc::WindowInfo {
                        window_id: floating.id,
                        title,
                        class_name,
                        process_id,
                        executable,
                        rect: leopardwm_ipc::IpcRect::new(
                            floating.rect.x,
                            floating.rect.y,
                            floating.rect.width,
                            floating.rect.height,
                        ),
                        row_index: None,
                        column_index: None,
                        window_index: None,
                        monitor_id: *monitor_id as i64,
                        is_floating: true,
                        is_focused: Some(floating.id) == focused_hwnd,
                    });
                }
            }
        }

        IpcResponse::WindowList { windows }
    }

    fn handle_toggle_floating(&mut self) -> IpcResponse {
        let viewport = self.focused_viewport();
        if let Some(wid) = self
            .focused_workspace_mut()
            .and_then(|ws| ws.toggle_floating(viewport))
        {
            self.restore_snap_for_window(wid);
            info!("Toggled window {} to floating", wid);
        }
        self.apply_floating_toggle()
    }

    fn handle_unfloat_window(&mut self, hwnd: u64) -> IpcResponse {
        if self
            .focused_workspace_mut()
            .is_some_and(|ws| ws.unfloat_window(hwnd))
        {
            self.disable_snap_for_window(hwnd);
            info!("Unfloated window {} back to tiling", hwnd);
        }
        self.apply_floating_toggle()
    }

    fn apply_floating_toggle(&mut self) -> IpcResponse {
        if let Err(e) = self.apply_layout() {
            return IpcResponse::error(format!("Failed to apply layout: {}", e));
        }
        self.sync_foreground_window();
        IpcResponse::Ok
    }

    fn handle_workspace_navigation(&mut self, cmd: IpcCommand) -> IpcResponse {
        if matches!(cmd, IpcCommand::WorkspaceLast) {
            match self.previous_workspace.get(&self.focused_monitor) {
                Some(&idx) => self.handle_switch_workspace_with_direction((idx + 1) as u8, None),
                None => IpcResponse::Ok,
            }
        } else {
            self.handle_workspace_prev_next(cmd, true)
        }
    }

    fn handle_switch_workspace(&mut self, index: u8) -> IpcResponse {
        self.handle_switch_workspace_with_direction(index, None)
    }

    fn handle_switch_workspace_on_monitor(
        &mut self,
        monitor_device_name: &str,
        index: u8,
    ) -> IpcResponse {
        if !(1..=9).contains(&index) {
            return IpcResponse::error("Workspace index must be 1-9");
        }
        let Some(monitor) = self
            .monitors
            .values()
            .find(|monitor| monitor.device_name == monitor_device_name)
            .map(|monitor| monitor.id)
        else {
            return IpcResponse::error(format!("Monitor not found: {}", monitor_device_name));
        };

        self.switch_workspace_on_monitor(monitor, index, None, true, None)
    }

    fn handle_switch_workspace_with_direction(
        &mut self,
        index: u8,
        relative_forward: Option<bool>,
    ) -> IpcResponse {
        if !(1..=9).contains(&index) {
            return IpcResponse::error("Workspace index must be 1-9");
        }
        self.switch_workspace_on_monitor(self.focused_monitor, index, relative_forward, false, None)
    }

    pub(crate) fn switch_workspace_on_monitor(
        &mut self,
        monitor: MonitorId,
        index: u8,
        relative_forward: Option<bool>,
        focus_target_monitor: bool,
        focus_target: Option<u64>,
    ) -> IpcResponse {
        self.switch_workspace_carrying(
            monitor,
            index,
            relative_forward,
            focus_target_monitor,
            focus_target,
            None,
        )
    }

    /// Like `switch_workspace_on_monitor`, for a switch that follows a window
    /// move. `carried` is the source workspace's placements captured before
    /// the window left, so the outgoing slide starts from the pre-move layout
    /// instead of a separate hide-and-relayout pass (which flashed the desktop).
    fn switch_workspace_carrying(
        &mut self,
        monitor: MonitorId,
        index: u8,
        relative_forward: Option<bool>,
        focus_target_monitor: bool,
        focus_target: Option<u64>,
        carried: Option<Vec<WindowPlacement>>,
    ) -> IpcResponse {
        self.preserve_deferred_floating_moves();
        let idx = (index - 1) as usize;
        let target_was_focused = monitor == self.focused_monitor;
        // A switch initiated outside the overlay (hotkey, CLI) dismisses
        // the open grid overview; overlay-initiated switches hid it already.
        // An explicit switch to another monitor closes toward the overview's
        // current workspace, not a workspace slot on the destination monitor.
        // The strip overview follows the switch instead.
        if self.overview_open && self.open_strip.is_none() {
            if self.config.overview.all_monitors {
                self.hide_overview_animated_for(Some(monitor), Some(idx));
            } else {
                let overview_target = (monitor == self.focused_monitor).then_some(idx);
                self.hide_overview_animated(overview_target);
            }
        }
        if focus_target_monitor {
            self.focused_monitor = monitor;
        }
        let current_idx = self.active_workspace_idx(monitor);
        if idx == current_idx {
            if focus_target_monitor {
                if let Err(e) = self.apply_layout() {
                    return IpcResponse::error(format!("Failed to apply layout: {}", e));
                }
                if !target_was_focused {
                    self.restore_workspace_floating_focus(monitor, idx);
                }
                self.sync_foreground_window();
            }
            return IpcResponse::Ok;
        }

        // Remember the floating window focused on the workspace we
        // are leaving, so returning re-focuses it. If the last focus
        // was tiled, forget any prior floating focus for it (the
        // column state already restores tiled focus). Prefer the live
        // OS foreground over the cached focus so a missed focus event
        // can't record the wrong window, unless the strip overview holds
        // it. Under cfg(test) there is no meaningful OS foreground; tests
        // drive previous_focused_hwnd.
        #[cfg(not(test))]
        let leaving_focus = leopardwm_platform_win32::get_foreground_window()
            .filter(|_| self.open_strip.is_none())
            .or(self.previous_focused_hwnd);
        #[cfg(test)]
        let leaving_focus = self.previous_focused_hwnd;
        // A focused sticky (pinned) window keeps focus across the switch:
        // capture that BEFORE the workspace changes. Any stale pending
        // refocus from a previous (aborted) switch is dropped here.
        self.pending_sticky_refocus = None;
        let sticky_focus = leaving_focus.filter(|hwnd| self.sticky_windows.contains(hwnd));
        if target_was_focused {
            if let Some(hwnd) = leaving_focus {
                if self
                    .focused_workspace()
                    .is_some_and(|ws| ws.is_floating(hwnd))
                {
                    self.floating_focus.insert((monitor, current_idx), hwnd);
                } else {
                    self.floating_focus.remove(&(monitor, current_idx));
                }
            }
        }

        self.cancel_drag_for_workspace_switch();
        self.pending_drag_hint = Some(crate::state::DragHintAction::Hide);
        // Move exit windows offscreen before clearing the transition,
        // so they don't get stranded at intermediate positions.
        let mut park_owner_answers = std::collections::HashMap::new();
        if !self.paused {
            let interrupted_exits: Vec<u64> = self
                .layout_transition
                .as_ref()
                .into_iter()
                .flat_map(|transition| transition.exit_rects.keys().copied())
                .filter(|wid| !self.is_application_fullscreen(*wid))
                .collect();
            self.park_workspace_windows_with_cache(&interrupted_exits, &mut park_owner_answers);
        }
        // The slide installed below carries a deferred focus border.
        // Aborting here would paint it before that slide exists.
        self.abort_active_ghost_transition();

        let slide_height = self
            .monitors
            .get(&monitor)
            .map(|m| m.work_area.height)
            .unwrap_or(crate::state::FALLBACK_WORK_AREA_HEIGHT);
        // Positive offset = new workspace enters from below (scrolling up).
        let y_offset = match relative_forward {
            Some(true) => slide_height,
            Some(false) => -slide_height,
            None if idx > current_idx => slide_height,
            None => -slide_height,
        };

        let following_move = carried.is_some();
        let mut old_placements = match carried {
            Some(placements) => placements,
            None => self.workspace_placements(monitor, current_idx),
        };

        // Request best-effort snapshots before the outgoing windows are parked.
        if self.config.overview.render == crate::config::OverviewRender::Snapshot {
            for placement in &old_placements {
                self.request_overview_snapshot(placement.window_id);
            }
        }

        self.ensure_workspace_exists(monitor, idx);

        // A new explicit destination supersedes earlier switch-focus and
        // last-window departure guards before layout application can fail.
        self.pending_workspace_switch_focus = None;
        self.pending_last_window_departure = None;

        self.set_active_workspace_with_history(monitor, idx);
        self.clear_pending_inactive_parks_for_workspace(monitor, idx);

        self.rehome_sticky_windows();

        let viewport_width = self.viewport_width_for(monitor);
        let fullscreen_follows_focus = self.config.behavior.fullscreen_follows_focus;
        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor)
            .and_then(|workspaces| workspaces.get_mut(idx))
        {
            if let Some(hwnd) = focus_target {
                prepare_workspace_for_focus(
                    workspace,
                    hwnd,
                    fullscreen_follows_focus,
                    viewport_width,
                );
            }
        }
        // Sticky followers have moved; finalize destination widths before capturing
        // the incoming slide rectangles, not later when starting the transition.
        self.prepare_workspace_geometry(monitor, idx);
        let mut new_placements = self.workspace_placements(monitor, idx);

        // Keep sticky windows and their tabbed companions out of the slide.
        let sticky_followers = self.sticky_followers();
        old_placements.retain(|p| {
            !sticky_followers.contains(&p.window_id) && !self.is_application_fullscreen(p.window_id)
        });
        new_placements.retain(|p| {
            !sticky_followers.contains(&p.window_id) && !self.is_application_fullscreen(p.window_id)
        });
        self.cancel_incoming_snapshots(&new_placements);

        let mut start_rects = std::collections::HashMap::new();
        let mut exit_rects = std::collections::HashMap::new();

        for placement in &new_placements {
            let rect = placement.rect;
            start_rects.insert(
                placement.window_id,
                leopardwm_core_layout::Rect::new(
                    rect.x,
                    rect.y + y_offset,
                    rect.width,
                    rect.height,
                ),
            );
        }

        // Keep the settled vertical targets: an entering window may still be
        // partly offscreen when its replacement slide starts.
        let mut outgoing_starts = following_move.then(|| old_placements.clone());
        if let (Some(starts), Some(transition)) = (&mut outgoing_starts, &self.layout_transition) {
            Self::interpolate_existing_placements(transition, starts);
        }
        for (index, placement) in old_placements.iter().enumerate() {
            if placement.visibility != Visibility::Visible {
                continue;
            }
            let rect = outgoing_starts
                .as_ref()
                .map_or(placement.rect, |starts| starts[index].rect);
            start_rects.insert(placement.window_id, rect);
            exit_rects.insert(
                placement.window_id,
                leopardwm_core_layout::Rect::new(
                    rect.x,
                    placement.rect.y - y_offset,
                    rect.width,
                    placement.rect.height,
                ),
            );
        }

        // Animate only when there is something to move and motion isn't reduced.
        // Otherwise hide the leaving windows immediately: reduce_motion (e.g. on
        // battery) skips the transition, and the transition is the only path that
        // would otherwise move them off-screen, so without this they linger as
        // ghosts on top of the new workspace.
        let animating = !start_rects.is_empty() && self.desktop_may_animate();
        if !self.paused {
            let leaving_to_park: Vec<u64> = old_placements
                .iter()
                .filter(|placement| !animating || placement.visibility != Visibility::Visible)
                .map(|placement| placement.window_id)
                .collect();
            self.park_workspace_windows_with_cache(&leaving_to_park, &mut park_owner_answers);
        }
        if animating {
            let duration = self.config.animation.workspace_switch_duration_ms;
            self.start_workspace_switch_transition(start_rects, exit_rects, duration);
            if let Some(transition) = self.layout_transition.as_mut() {
                transition.defer_focus_border = true;
            }
            // The previous workspace's border would otherwise stay put while
            // both workspaces slide. The incoming border waits until completion.
            self.hide_border();
        } else {
            // No replacement slide. A deferred border lands now; a
            // non-deferred transition only clears.
            self.abort_layout_transition();
        }

        let broadcast_workspace_changed = |state: &Self| {
            state.broadcast_event(leopardwm_ipc::IpcEvent::WorkspaceChanged {
                monitor: monitor as i64,
                old_index: current_idx as u8,
                new_index: idx as u8,
                name: state.config.workspaces.name_for(idx),
            });
        };
        if let Err(e) = self.apply_layout_before_focus_sync() {
            broadcast_workspace_changed(self);
            return IpcResponse::error(format!("Failed to apply layout: {}", e));
        }
        // Hide the now-inactive workspace's windows from the taskbar (cloak).
        // Mid-slide windows are skipped here and cloaked when the transition
        // settles (see tick_animations).
        self.sync_taskbar_buttons();
        // Resolve the single winning focus target (explicit focus_target or
        // saved floating focus, overridden by shown scratchpad and then by a
        // focused sticky window) before calling sync_foreground_window() once,
        // avoiding sequential activations of intermediate windows.
        if let Some(target) = focus_target {
            if monitor == self.focused_monitor {
                let target_floating = self
                    .workspaces
                    .get(&monitor)
                    .and_then(|v| v.get(idx))
                    .is_some_and(|ws| ws.is_floating(target));
                self.previous_focused_hwnd = target_floating.then_some(target);
            }
        } else {
            self.restore_workspace_floating_focus(monitor, idx);
        }
        let allows_refocus = |hwnd| focus_target.is_none() || focus_target == hwnd;
        if allows_refocus(self.scratchpad.map(|scratchpad| scratchpad.window_id)) {
            let _ = self.prepare_scratchpad_refocus();
        }
        if let Some(hwnd) = sticky_focus.filter(|hwnd| allows_refocus(Some(*hwnd))) {
            if self.prepare_sticky_refocus(hwnd) && self.layout_transition.is_some() {
                self.pending_sticky_refocus = Some(hwnd);
            }
        }
        self.sync_foreground_window();
        if self.previous_focused_hwnd.is_none() {
            // Routine sync only releases foreground for empty selections. On an explicit
            // switch, also release it if the destination has windows but no focus target.
            if !self.selected_workspace_is_genuinely_empty() {
                self.release_parked_foreground();
            }
            if let Some(source_hwnd) = leaving_focus.filter(|hwnd| {
                self.workspaces
                    .get(&monitor)
                    .and_then(|workspaces| workspaces.get(current_idx))
                    .is_some_and(|workspace| workspace.contains_window(*hwnd))
            }) {
                self.pending_workspace_switch_focus = Some(PendingWorkspaceSwitchFocus {
                    monitor,
                    source_workspace: current_idx,
                    destination_workspace: idx,
                    source_hwnd,
                    set_at: std::time::Instant::now(),
                    armed_at_event_time_ms: leopardwm_platform_win32::current_event_time_ms(),
                });
            }
        }
        broadcast_workspace_changed(self);
        info!("Switched to workspace {}", index);
        IpcResponse::Ok
    }

    fn restore_workspace_floating_focus(&mut self, monitor: MonitorId, idx: usize) {
        if let Some(&hwnd) = self.floating_focus.get(&(monitor, idx)) {
            let can_focus = self
                .workspaces
                .get(&monitor)
                .and_then(|v| v.get(idx))
                .is_some_and(|ws| ws.is_floating(hwnd) && !ws.is_minimized(hwnd));
            if can_focus {
                self.previous_focused_hwnd = Some(hwnd);
            }
        }
    }

    fn handle_move_to_workspace(&mut self, index: u8) -> IpcResponse {
        self.handle_move_to_workspace_with_direction(index, None)
    }

    fn handle_move_to_workspace_with_direction(
        &mut self,
        index: u8,
        direction: Option<bool>,
    ) -> IpcResponse {
        if !(1..=9).contains(&index) {
            return IpcResponse::error("Workspace index must be 1-9");
        }
        let idx = (index - 1) as usize;
        let monitor = self.focused_monitor;
        let current_idx = self.active_workspace_idx(monitor);
        if idx == current_idx {
            return IpcResponse::Ok;
        }

        let (focused_hwnd, detached) = if let Some(drag) = self.detached_float_preview() {
            if drag.source_monitor != monitor || drag.source_workspace_idx != current_idx {
                return IpcResponse::Ok;
            }
            let hwnd = drag.hwnd;
            if leopardwm_platform_win32::is_valid_window(hwnd) {
                if self.depart_replaced_managed_lifetime(hwnd) {
                    return IpcResponse::Ok;
                }
                if self
                    .managed_lifetime_tokens
                    .get(&hwnd)
                    .copied()
                    .is_none_or(|token| self.readable_managed_token(hwnd) != Some(token))
                {
                    return IpcResponse::Ok;
                }
            }
            let restored = self.cancel_drag_for_workspace_move(hwnd);
            self.pending_drag_hint = Some(crate::state::DragHintAction::Hide);
            if !restored
                || !self
                    .focused_workspace()
                    .is_some_and(|ws| ws.contains_window(hwnd) && !ws.is_floating(hwnd))
            {
                return IpcResponse::Ok;
            }
            (hwnd, true)
        } else if let Some(hwnd) = self.workspace_move_target() {
            (hwnd, false)
        } else {
            return IpcResponse::Ok;
        };

        self.move_window_from_active_workspace(focused_hwnd, index, direction, detached)
    }

    fn move_window_from_active_workspace(
        &mut self,
        hwnd: u64,
        index: u8,
        direction: Option<bool>,
        detached: bool,
    ) -> IpcResponse {
        let monitor = self.focused_monitor;
        let current_idx = self.active_workspace_idx(monitor);
        let will_follow = self.config.behavior.follow_window_to_workspace
            && (1..=9).contains(&index)
            && usize::from(index - 1) != current_idx;
        let focus_action = if will_follow {
            MoveFocusAction::DeferToFollow
        } else if detached {
            MoveFocusAction::SyncDetached
        } else {
            MoveFocusAction::SyncNow
        };
        // Cancel any active drag and harvest deferred floating moves before
        // capturing source placements so a restored or dragged window slides
        // out from its current position.
        if will_follow {
            self.cancel_drag_for_workspace_switch();
            self.preserve_deferred_floating_moves();
        }
        // When following, skip the intermediate "window gone from source"
        // layout pass; the workspace slide below presents the move in one go.
        let old_placements = will_follow.then(|| {
            let mut placements = self.workspace_placements(monitor, current_idx);
            // The moved window enters from the slide edge like the rest of
            // the destination, so it is not part of the outgoing set.
            placements.retain(|p| p.window_id != hwnd);
            placements
        });
        let response = self.move_window_to_workspace_with_focus(
            monitor,
            current_idx,
            hwnd,
            index,
            focus_action,
        );
        if !will_follow || !matches!(response, IpcResponse::Ok) {
            return response;
        }
        let idx = usize::from(index - 1);
        let target = self.workspaces.get(&monitor).and_then(|v| v.get(idx));
        if !target.is_some_and(|ws| ws.contains_window(hwnd)) {
            self.sync_foreground_window();
            return response;
        }
        self.prepare_window_focus_for_workspace_switch(monitor, idx, hwnd, false);
        self.switch_workspace_carrying(monitor, index, direction, false, Some(hwnd), old_placements)
    }

    /// Update floating/tiled focus and scroll on `target_idx` so switching to
    /// it lands with `hwnd` focused and visible.
    pub(crate) fn prepare_window_focus_for_workspace_switch(
        &mut self,
        monitor: MonitorId,
        target_idx: usize,
        hwnd: u64,
        skip_reveal: bool,
    ) {
        let is_floating = self
            .workspaces
            .get(&monitor)
            .and_then(|v| v.get(target_idx))
            .is_some_and(|ws| ws.is_floating(hwnd));
        if is_floating {
            self.floating_focus.insert((monitor, target_idx), hwnd);
        } else {
            self.floating_focus.remove(&(monitor, target_idx));
            let viewport_width = self.viewport_width_for(monitor);
            if let Some(workspace) = self
                .workspaces
                .get_mut(&monitor)
                .and_then(|v| v.get_mut(target_idx))
            {
                let _ = workspace.focus_window(hwnd);
                workspace.stop_animation();
                if !skip_reveal {
                    workspace.ensure_focused_visible(viewport_width);
                }
            }
        }
    }

    pub(crate) fn move_window_to_workspace(
        &mut self,
        monitor: MonitorId,
        current_idx: usize,
        focused_hwnd: u64,
        index: u8,
        sync_focus: bool,
    ) -> IpcResponse {
        let focus_action = if sync_focus {
            MoveFocusAction::SyncNow
        } else {
            MoveFocusAction::Suppress
        };
        self.move_window_to_workspace_with_focus(
            monitor,
            current_idx,
            focused_hwnd,
            index,
            focus_action,
        )
    }

    /// When `focus_action` is `MoveFocusAction::DeferToFollow`, moves the
    /// window in the layout model only: no offscreen park, relayout, or focus
    /// sync. The caller must follow with a workspace switch that presents the
    /// result.
    fn move_window_to_workspace_with_focus(
        &mut self,
        monitor: MonitorId,
        current_idx: usize,
        focused_hwnd: u64,
        index: u8,
        focus_action: MoveFocusAction,
    ) -> IpcResponse {
        if !(1..=9).contains(&index) {
            return IpcResponse::error("Workspace index must be 1-9");
        }
        let idx = usize::from(index - 1);
        if idx == current_idx
            || !self
                .workspaces
                .get(&monitor)
                .and_then(|v| v.get(current_idx))
                .is_some_and(|ws| ws.contains_window(focused_hwnd))
        {
            return IpcResponse::Ok;
        }
        let snapshot = self.snapshot_layout();

        self.ensure_workspace_exists(monitor, idx);

        let is_floating = self
            .workspaces
            .get(&monitor)
            .and_then(|v| v.get(current_idx))
            .is_some_and(|ws| ws.is_floating(focused_hwnd));

        // Capture the tiled column width before removal so the window re-tiles
        // at its chosen width on the target workspace instead of the default.
        let manual_width = !is_floating
            && self
                .workspaces
                .get(&monitor)
                .and_then(|workspaces| workspaces.get(current_idx))
                .is_some_and(|workspace| workspace.manual_width_for_window(focused_hwnd));
        let tiled_width = if is_floating {
            None
        } else {
            self.tiled_column_width(monitor, current_idx, focused_hwnd)
        };

        // Capture the source column + sibling so a later move back can restore
        // the window to its original position.
        let source_origin = if is_floating {
            None
        } else {
            self.tiled_column_origin(monitor, current_idx, focused_hwnd)
        };

        // If this window is returning to the workspace it was moved out of,
        // resolve where it should land: rejoin a surviving sibling's column,
        // else a new column at the remembered (clamped) index. Otherwise the
        // normal insert (right of the focused column) applies.
        enum Landing {
            Default,
            Stack(usize, usize),
            NewColumn(usize, usize),
        }
        let landing = if is_floating {
            Landing::Default
        } else {
            match self
                .move_origins
                .get(&focused_hwnd)
                .copied()
                .filter(|o| o.monitor == monitor && o.ws_idx == idx)
            {
                Some(o) => {
                    let sibling_loc = o.sibling.and_then(|s| {
                        self.workspaces
                            .get(&monitor)?
                            .get(idx)?
                            .find_window_location_rc(s)
                            .map(|(r, c, _)| (r, c))
                    });
                    match sibling_loc {
                        Some((r, c)) => Landing::Stack(r, c),
                        None => Landing::NewColumn(o.row, o.column),
                    }
                }
                None => Landing::Default,
            }
        };

        // Workspace state owns the floating window's canonical position.
        let floating_rect = if is_floating {
            self.workspaces
                .get(&monitor)
                .and_then(|v| v.get(current_idx))
                .and_then(|ws| {
                    ws.floating_windows()
                        .iter()
                        .find(|f| f.id == focused_hwnd)
                        .map(|f| f.rect)
                })
        } else {
            None
        };

        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor)
            .and_then(|v| v.get_mut(current_idx))
        {
            if is_floating {
                workspace.remove_floating(focused_hwnd);
            } else if let Err(e) = workspace.remove_window(focused_hwnd) {
                return IpcResponse::error(format!("Failed to remove window: {}", e));
            }
        }

        self.ensure_workspace_exists(monitor, idx);

        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor)
            .and_then(|v| v.get_mut(idx))
        {
            if is_floating {
                let rect =
                    floating_rect.unwrap_or(leopardwm_core_layout::Rect::new(0, 0, 800, 600));
                if let Err(e) = workspace.add_floating(focused_hwnd, rect) {
                    if let Some(src_ws) = self
                        .workspaces
                        .get_mut(&monitor)
                        .and_then(|v| v.get_mut(current_idx))
                    {
                        let _ = src_ws.add_floating(focused_hwnd, rect);
                    }
                    return IpcResponse::error(format!("Failed to move floating window: {}", e));
                }
            } else {
                let result = match landing {
                    Landing::Stack(r, col) => {
                        workspace.insert_window_in_row_column(focused_hwnd, r, col)
                    }
                    Landing::NewColumn(r, col) => {
                        workspace.insert_window_at_row_column(focused_hwnd, r, tiled_width, col)
                    }
                    Landing::Default => workspace.insert_window(focused_hwnd, tiled_width),
                };
                if let Err(e) = result {
                    // Rollback: restore the window to its original source position
                    // so a failed move leaves the layout exactly as it was.
                    if let Some(src_ws) = self
                        .workspaces
                        .get_mut(&monitor)
                        .and_then(|v| v.get_mut(current_idx))
                    {
                        let rejoin = source_origin
                            .and_then(|(_, _, sib)| sib)
                            .and_then(|s| src_ws.find_window_location_rc(s))
                            .map(|(r, c, _)| (r, c));
                        let _ = match (rejoin, source_origin) {
                            (Some((r, c)), _) => {
                                src_ws.insert_window_in_row_column(focused_hwnd, r, c)
                            }
                            (None, Some((r, col, _))) => src_ws.insert_window_at_row_column(
                                focused_hwnd,
                                r,
                                tiled_width,
                                col,
                            ),
                            (None, None) => src_ws.insert_window(focused_hwnd, tiled_width),
                        };
                    }
                    return IpcResponse::error(format!(
                        "Failed to add window to target workspace: {}",
                        e
                    ));
                }
                // A rejoin (Stack) doesn't move focus; focus the window so it is
                // current when the user next switches to the target workspace,
                // matching the default insert.
                if manual_width && !matches!(landing, Landing::Stack(_, _)) {
                    workspace.set_manual_width_for_window(focused_hwnd, true);
                }
                let _ = workspace.focus_window(focused_hwnd);
            }
        }

        // Record where the window came from so moving it back restores its
        // column; a floating move clears any stale tiled origin instead.
        if let Some((row, column, sibling)) = source_origin {
            self.move_origins.insert(
                focused_hwnd,
                crate::state::MoveOrigin {
                    monitor,
                    ws_idx: current_idx,
                    row,
                    column,
                    sibling,
                },
            );
        } else if is_floating {
            self.move_origins.remove(&focused_hwnd);
        }

        if idx == self.active_workspace_idx(monitor) {
            if self.config.overview.render == crate::config::OverviewRender::Snapshot {
                leopardwm_platform_win32::snapshot::snapshot_cancel_pending(focused_hwnd);
            }
            self.clear_pending_inactive_parks_for_windows(&[focused_hwnd]);
        }

        if matches!(focus_action, MoveFocusAction::DeferToFollow) {
            let viewport_width = self.viewport_width_for(monitor);
            if let Some(workspace) = self
                .workspaces
                .get_mut(&monitor)
                .and_then(|v| v.get_mut(current_idx))
            {
                workspace.stop_animation();
                workspace.ensure_focused_visible(viewport_width);
            }
            info!(
                "Moved window {} to workspace {} (deferred)",
                focused_hwnd, index
            );
            return IpcResponse::Ok;
        }

        if idx != self.active_workspace_idx(monitor) {
            if self.config.overview.render == crate::config::OverviewRender::Snapshot {
                self.request_overview_snapshot(focused_hwnd);
            }
            if !self.is_application_fullscreen(focused_hwnd) {
                let mut park_owner_answers = std::collections::HashMap::new();
                self.park_workspace_windows_with_cache(&[focused_hwnd], &mut park_owner_answers);
            }
        }

        if matches!(focus_action, MoveFocusAction::SyncDetached)
            && (self.previous_focused_hwnd.is_none()
                || self.previous_focused_hwnd == Some(focused_hwnd))
        {
            let target = self.focused_workspace().and_then(|ws| {
                ws.focused_visible_window().or_else(|| {
                    ws.rows()
                        .iter()
                        .flat_map(|row| row.columns())
                        .flat_map(|column| column.windows())
                        .copied()
                        .find(|&id| {
                            id != crate::state::DRAG_PLACEHOLDER_HWND && !ws.is_minimized(id)
                        })
                })
            });
            if let Some(target) = target {
                let _ = self.focused_workspace_mut().unwrap().focus_window(target);
            } else if let Some(target) = self
                .focused_workspace()
                .and_then(|ws| self.visible_floating_focus_target(ws, (monitor, current_idx)))
            {
                self.previous_focused_hwnd = Some(target);
            }
        }

        let viewport_width = self.viewport_width_for(monitor);
        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor)
            .and_then(|v| v.get_mut(current_idx))
        {
            workspace.ensure_focused_visible_animated(viewport_width);
        }

        let started_transition = self.start_layout_transition(snapshot);
        if started_transition && matches!(focus_action, MoveFocusAction::Suppress) {
            if let Some(transition) = &mut self.layout_transition {
                transition.suppress_landing_focus_resync = true;
            }
        }
        let apply_result = match focus_action {
            MoveFocusAction::SyncNow
            | MoveFocusAction::SyncDetached
            | MoveFocusAction::DeferToFollow => self.apply_layout_before_focus_sync(),
            MoveFocusAction::Suppress => self.apply_layout(),
        };
        if let Err(e) = apply_result {
            return IpcResponse::error(format!("Failed to apply layout: {}", e));
        }
        self.sync_taskbar_buttons();
        if matches!(
            focus_action,
            MoveFocusAction::SyncNow | MoveFocusAction::SyncDetached
        ) {
            self.sync_foreground_window();
            if matches!(focus_action, MoveFocusAction::SyncDetached)
                && self.previous_focused_hwnd.is_none()
                && !self.selected_workspace_is_genuinely_empty()
            {
                self.release_parked_foreground();
            }
        }
        info!("Moved window {} to workspace {}", focused_hwnd, index);
        IpcResponse::Ok
    }

    fn handle_health_check(&mut self) -> IpcResponse {
        let uptime = self.start_time.elapsed().as_secs();
        let total_windows: usize = self
            .workspaces
            .values()
            .flat_map(|ws_vec| ws_vec.iter())
            .map(|ws| ws.window_count() + ws.floating_count())
            .sum();
        let (legacy, records) = elevation_blocked_health_views(&self.elevation_blocked);
        IpcResponse::HealthInfo {
            healthy: true,
            uptime_seconds: uptime,
            total_windows,
            monitors: self.monitors.len(),
            paused: self.paused,
            thumbnail_register_balance:
                leopardwm_platform_win32::thumbnail::current_register_balance(),
            elevation_blocked_windows: legacy,
            daemon_integrity: leopardwm_platform_win32::current_process_integrity(),
            elevation_blocked_records: Some(records),
            unknown_config_keys: Some(limit_unknown_config_keys(
                crate::config::unknown_config_keys(),
            )),
            native_swipes: Some(self.native_swipes.clone()),
            daemon_log: self
                .daemon_log
                .as_ref()
                .map(crate::daemon_log::LogHealth::status),
            window_ops: Some(crate::diagnostic_snapshot::window_ops_report(
                leopardwm_platform_win32::window_ops::snapshot(),
            )),
            motion: Some(leopardwm_ipc::MotionStatus {
                windows_animations_enabled: self.windows_animations_enabled,
                on_battery_or_saver: self.on_battery_or_saver,
                reduce_motion_on_battery: self.config.animation.reduce_motion_on_battery,
                reduced: self.reduce_motion,
            }),
        }
    }

    fn handle_set_auto_start(&mut self, enabled: bool) -> IpcResponse {
        use leopardwm_platform_win32::autostart;
        let result = if enabled {
            match std::env::current_exe() {
                Ok(exe) => autostart::enable_autostart(&exe).map(|()| exe),
                Err(e) => Err(anyhow::anyhow!("resolve daemon executable: {}", e)),
            }
        } else {
            autostart::disable_autostart().map(|()| std::path::PathBuf::new())
        };
        match result {
            Ok(exe) => {
                if enabled {
                    info!(
                        "Auto-start enabled (path: {})",
                        log_text::path(exe.display())
                    );
                } else {
                    info!("Auto-start disabled");
                }
                IpcResponse::Ok
            }
            Err(e) => IpcResponse::error(format!("Failed to update auto-start: {}", e)),
        }
    }

    fn handle_set_active_tab(&mut self, column: usize, tab: usize) -> IpcResponse {
        self.handle_set_active_tab_with_restore(
            column,
            tab,
            leopardwm_platform_win32::restore_window_no_activate,
        )
    }

    fn handle_set_active_tab_with_restore(
        &mut self,
        column: usize,
        tab: usize,
        restore: impl FnOnce(u64) -> Result<(), leopardwm_platform_win32::Win32Error>,
    ) -> IpcResponse {
        let (row, target, was_minimized) = match self.focused_workspace() {
            None => return IpcResponse::error("No focused workspace"),
            Some(workspace) => {
                let row = workspace.focused_row();
                let Some(target_column) = workspace.column(column) else {
                    return IpcResponse::error(format!(
                        "set_active_tab failed: {}",
                        LayoutError::ColumnOutOfBounds(
                            column,
                            workspace.column_count().saturating_sub(1)
                        )
                    ));
                };
                let target = match target_column.get(tab) {
                    Some(target) if target_column.is_tabbed() => target,
                    _ => {
                        return IpcResponse::error(format!(
                            "set_active_tab failed: {}",
                            LayoutError::WindowIndexOutOfBounds(
                                tab,
                                column,
                                target_column.len().saturating_sub(1)
                            )
                        ));
                    }
                };
                (row, target, workspace.is_minimized(target))
            }
        };

        if let Err(e) = restore(target) {
            return IpcResponse::error(format!("restore tab failed: {}", e));
        }

        self.commit_active_tab_after_restore(row, column, tab, target, was_minimized)
    }

    /// The tab strip's Untab names its tab explicitly, so it skips the
    /// floating policy but keeps the fullscreen exit `ExpelToRight` gets
    /// from `handle_command`.
    pub(crate) fn untab_tiled_focus(&mut self) -> IpcResponse {
        self.exit_fullscreen_if_active();
        self.execute_strip_mutation(
            CheckedCommandPolicy::SyncFocus,
            "Expelled window to right",
            Workspace::expel_to_right,
        )
    }

    pub(crate) fn handle_tab_action_activation_with_restore(
        &mut self,
        monitor: isize,
        workspace_idx: usize,
        row: usize,
        column: usize,
        tab: usize,
        restore: impl FnOnce(u64) -> Result<(), leopardwm_platform_win32::Win32Error>,
    ) -> Option<IpcResponse> {
        if self.active_workspace_idx(monitor) != workspace_idx {
            return None;
        }
        let (target, was_minimized) = {
            let workspace = self.workspaces.get(&monitor)?.get(workspace_idx)?;
            let target_column = workspace.column_for_row(row, column)?;
            let target = target_column
                .get(tab)
                .filter(|_| target_column.is_tabbed())?;
            (target, workspace.is_minimized(target))
        };

        if let Err(e) = restore(target) {
            return Some(IpcResponse::error(format!("restore tab failed: {}", e)));
        }

        let workspace = self.workspaces.get_mut(&monitor)?.get_mut(workspace_idx)?;
        if let Err(e) = workspace.set_focus_in_row(row, column, 0) {
            return Some(IpcResponse::error(format!(
                "set focus for tab click failed: {}",
                e
            )));
        }
        self.focused_monitor = monitor;
        Some(self.commit_active_tab_after_restore(row, column, tab, target, was_minimized))
    }

    fn commit_active_tab_after_restore(
        &mut self,
        row: usize,
        column: usize,
        tab: usize,
        target: u64,
        was_minimized: bool,
    ) -> IpcResponse {
        let should_sync_target = {
            let Some(workspace) = self.focused_workspace_mut() else {
                return IpcResponse::error("No focused workspace");
            };
            if was_minimized {
                workspace.mark_restored(target);
            }
            if let Err(e) = workspace.set_active_tab_in_row(row, column, tab) {
                return IpcResponse::error(format!("set_active_tab failed: {}", e));
            }
            workspace.focused_row() == row
                && workspace.focused_column_index() == column
                && workspace.focused_window() == Some(target)
        };

        self.pending_sticky_refocus = None;
        if let Err(e) = self.apply_layout() {
            return IpcResponse::error(format!("apply_layout failed: {}", e));
        }
        if should_sync_target {
            self.pending_tab_focus = Some(crate::state::PendingTabFocus {
                monitor: self.focused_monitor,
                workspace_idx: self.active_workspace_idx(self.focused_monitor),
                row_idx: row,
                column_idx: column,
                tab_idx: tab,
                set_at: std::time::Instant::now(),
            });
        }
        self.sync_foreground_window();
        info!(
            "Set active tab: row={}, column={}, tab={}",
            row, column, tab
        );
        IpcResponse::Ok
    }
}

#[cfg(test)]
mod focus_nav_tests {
    use super::is_focus_navigation;
    use leopardwm_ipc::IpcCommand;

    #[test]
    fn focus_navigation_covers_focus_and_monitor_commands() {
        for cmd in [
            IpcCommand::FocusLeft,
            IpcCommand::FocusRight,
            IpcCommand::FocusUp,
            IpcCommand::FocusDown,
            IpcCommand::FocusNext,
            IpcCommand::FocusPrev,
            IpcCommand::FocusStart,
            IpcCommand::FocusEnd,
            IpcCommand::FocusMonitorLeft,
            IpcCommand::FocusMonitorRight,
            IpcCommand::FocusMonitorUp,
            IpcCommand::FocusMonitorDown,
            IpcCommand::FocusMonitorNext,
            IpcCommand::MoveWindowToMonitorLeft,
            IpcCommand::MoveWindowToMonitorRight,
            IpcCommand::MoveWindowToMonitorUp,
            IpcCommand::MoveWindowToMonitorDown,
        ] {
            assert!(is_focus_navigation(&cmd), "{cmd:?} should warp the cursor");
        }
    }

    #[test]
    fn focus_navigation_excludes_workspace_and_structural_commands() {
        for cmd in [
            IpcCommand::WorkspaceNext,
            IpcCommand::WorkspacePrev,
            IpcCommand::WorkspaceLast,
            IpcCommand::MoveToWorkspaceNext,
            IpcCommand::MoveToWorkspacePrev,
            IpcCommand::MoveToWorkspace { index: 3 },
            IpcCommand::MoveWindowLeft,
            IpcCommand::MoveWindowUp,
            IpcCommand::CloseWindow,
        ] {
            assert!(
                !is_focus_navigation(&cmd),
                "{cmd:?} should not warp the cursor"
            );
        }
    }
}

#[cfg(test)]
mod floating_policy_tests {
    use super::*;
    use crate::config::Config;
    use leopardwm_core_layout::Rect;
    use leopardwm_platform_win32::MonitorInfo;

    const FLOATING: u64 = 900;

    const FOCUS: [IpcCommand; 8] = [
        IpcCommand::FocusLeft,
        IpcCommand::FocusRight,
        IpcCommand::FocusUp,
        IpcCommand::FocusDown,
        IpcCommand::FocusNext,
        IpcCommand::FocusPrev,
        IpcCommand::FocusStart,
        IpcCommand::FocusEnd,
    ];

    const FLOATING_GEOMETRY: [IpcCommand; 18] = [
        IpcCommand::AlignColumnLeft,
        IpcCommand::AlignColumnRight,
        IpcCommand::NudgeLeft,
        IpcCommand::NudgeRight,
        IpcCommand::MoveColumnLeft,
        IpcCommand::MoveColumnRight,
        IpcCommand::MoveWindowLeft,
        IpcCommand::MoveWindowRight,
        IpcCommand::MoveWindowUp,
        IpcCommand::MoveWindowDown,
        IpcCommand::SetColumnWidth { fraction: 0.5 },
        IpcCommand::CycleWidth,
        IpcCommand::CycleWidthUp,
        IpcCommand::CycleWidthDown,
        IpcCommand::CycleHeight,
        IpcCommand::CycleHeightUp,
        IpcCommand::CycleHeightDown,
        IpcCommand::CenterColumn,
    ];

    const IGNORED: [IpcCommand; 14] = [
        IpcCommand::MaximizeColumn,
        IpcCommand::EqualizeColumnHeights,
        IpcCommand::ToggleTabbed,
        IpcCommand::MoveColumnToStart,
        IpcCommand::MoveColumnToEnd,
        IpcCommand::FocusRowUp,
        IpcCommand::FocusRowDown,
        IpcCommand::FocusRow { index: 1 },
        IpcCommand::MoveWindowToRowUp,
        IpcCommand::MoveWindowToRowDown,
        IpcCommand::ConsumeFromLeft,
        IpcCommand::ConsumeFromRight,
        IpcCommand::ExpelToLeft,
        IpcCommand::ExpelToRight,
    ];

    fn monitor(id: MonitorId, x: i32) -> MonitorInfo {
        MonitorInfo {
            monitor_path: None,
            id,
            rect: Rect::new(x, 0, 1920, 1080),
            work_area: Rect::new(x, 0, 1920, 1040),
            is_primary: id == 1,
            device_name: format!("DISPLAY{id}"),
            scale_factor: 1.0,
        }
    }

    /// Three columns (100 | 200+201 | 300) focused on 201, with a floating
    /// window holding focus over them.
    fn floating_focus_state() -> AppState {
        floating_focus_state_on(vec![monitor(1, 0)])
    }

    fn floating_focus_state_on(monitors: Vec<MonitorInfo>) -> AppState {
        let mut state = AppState::new_with_config(Config::default(), monitors);
        assert!(state.paused);
        let ws = state.focused_workspace_mut().unwrap();
        ws.insert_window(100, Some(400)).unwrap();
        ws.insert_window(200, Some(600)).unwrap();
        ws.insert_window_in_column(201, 1).unwrap();
        ws.insert_window(300, Some(800)).unwrap();
        ws.set_focus(1, 1).unwrap();
        ws.add_floating(FLOATING, Rect::new(100, 100, 500, 400))
            .unwrap();
        state.previous_focused_hwnd = Some(FLOATING);
        assert_eq!(state.focused_floating_window(), Some(FLOATING));
        state
    }

    #[derive(Debug, PartialEq)]
    struct StripSnapshot {
        columns: Vec<(Vec<u64>, i32, Vec<f64>, bool)>,
        focus: (usize, usize),
        fullscreen: Option<u64>,
    }

    fn strip_snapshot(state: &AppState) -> StripSnapshot {
        let ws = state.focused_workspace().unwrap();
        StripSnapshot {
            columns: ws
                .columns()
                .iter()
                .map(|c| {
                    (
                        c.windows().to_vec(),
                        c.width(),
                        c.height_weights().to_vec(),
                        c.is_tabbed(),
                    )
                })
                .collect(),
            focus: (
                ws.focused_column_index(),
                ws.focused_window_index_in_column(),
            ),
            fullscreen: ws.fullscreen_window_id(),
        }
    }

    #[test]
    fn floating_policy_groups_commands() {
        for cmd in [
            IpcCommand::ToggleFloating,
            IpcCommand::Float,
            IpcCommand::Tile,
        ] {
            assert!(matches!(fullscreen_policy(&cmd), FullscreenPolicy::Allow));
        }
        for cmd in [
            IpcCommand::FocusFloating,
            IpcCommand::FocusTiling,
            IpcCommand::SwitchFocusFloatingTiling,
        ] {
            assert!(matches!(
                fullscreen_policy(&cmd),
                FullscreenPolicy::Suppress
            ));
            assert!(matches!(floating_policy(&cmd), FloatingPolicy::Target));
            assert!(is_focus_navigation(&cmd));
        }
        for cmd in [
            IpcCommand::NudgeLeft,
            IpcCommand::NudgeRight,
            IpcCommand::AlignColumnLeft,
            IpcCommand::AlignColumnRight,
        ] {
            assert!(matches!(
                fullscreen_policy(&cmd),
                FullscreenPolicy::Suppress
            ));
        }
        for cmd in [
            IpcCommand::CloseWindow,
            IpcCommand::ToggleFloating,
            IpcCommand::Float,
            IpcCommand::Tile,
            IpcCommand::ToggleSticky,
            IpcCommand::ToggleFullscreen,
            IpcCommand::Resize { delta: 100 },
            IpcCommand::QueryFocused,
            IpcCommand::ScratchpadStash,
            IpcCommand::MoveToWorkspace { index: 2 },
            IpcCommand::MoveToWorkspacePrev,
            IpcCommand::MoveToWorkspaceNext,
            IpcCommand::MoveWindowToMonitorLeft,
            IpcCommand::MoveWindowToMonitorRight,
            IpcCommand::MoveWindowToMonitorUp,
            IpcCommand::MoveWindowToMonitorDown,
        ]
        .into_iter()
        .chain(FOCUS)
        .chain(FLOATING_GEOMETRY)
        {
            assert!(
                matches!(floating_policy(&cmd), FloatingPolicy::Target),
                "{cmd:?} should target the floating window"
            );
        }
        for cmd in IGNORED {
            assert!(
                matches!(floating_policy(&cmd), FloatingPolicy::Ignore),
                "{cmd:?} should be ignored"
            );
        }
        for cmd in [
            IpcCommand::Scroll { delta: 100.0 },
            IpcCommand::EqualizeColumnWidths,
        ] {
            assert!(
                matches!(floating_policy(&cmd), FloatingPolicy::Unchanged),
                "{cmd:?} should keep its normal dispatch"
            );
        }
    }

    #[test]
    fn column_commands_are_ignored_while_floating_has_focus() {
        for fullscreen in [false, true] {
            let mut state = floating_focus_state();
            if fullscreen {
                state.focused_workspace_mut().unwrap().toggle_fullscreen();
            }
            let before = strip_snapshot(&state);
            let floating_before = state.focused_workspace().unwrap().floating_windows()[0].rect;
            assert_eq!(before.fullscreen.is_some(), fullscreen);
            for cmd in IGNORED {
                assert_eq!(
                    state.handle_command(cmd.clone()),
                    IpcResponse::Ok,
                    "{cmd:?}"
                );
                assert_eq!(
                    strip_snapshot(&state),
                    before,
                    "{cmd:?} changed the strip (fullscreen: {fullscreen})"
                );
                assert_eq!(state.focused_floating_window(), Some(FLOATING));
                assert_eq!(
                    state.focused_workspace().unwrap().floating_windows()[0].rect,
                    floating_before
                );
            }
        }
    }

    #[test]
    fn strip_commands_still_act_while_floating_has_focus() {
        let mut state = floating_focus_state();
        assert_eq!(
            state.handle_command(IpcCommand::EqualizeColumnWidths),
            IpcResponse::Ok
        );
        let widths: Vec<i32> = state
            .focused_workspace()
            .unwrap()
            .columns()
            .iter()
            .map(|c| c.width())
            .collect();
        assert!(widths.windows(2).all(|w| w[0] == w[1]), "{widths:?}");
    }

    #[test]
    fn floating_move_commands_use_scaled_step_and_work_area() {
        for (scale, step) in [(1.0, 50), (1.5, 75)] {
            for (cmd, dx, dy) in [
                (IpcCommand::MoveColumnLeft, -step, 0),
                (IpcCommand::MoveColumnRight, step, 0),
                (IpcCommand::MoveWindowLeft, -step, 0),
                (IpcCommand::MoveWindowRight, step, 0),
                (IpcCommand::MoveWindowUp, 0, -step),
                (IpcCommand::MoveWindowDown, 0, step),
            ] {
                let mut monitor = monitor(1, 0);
                monitor.scale_factor = scale;
                let mut state = floating_focus_state_on(vec![monitor]);
                assert_eq!(
                    state.handle_command(cmd.clone()),
                    IpcResponse::Ok,
                    "{cmd:?}"
                );
                assert_eq!(
                    state.focused_workspace().unwrap().floating_windows()[0].rect,
                    Rect::new(100 + dx, 100 + dy, 500, 400),
                    "{cmd:?}"
                );
            }
        }
        let mut monitor = monitor(1, 0);
        monitor.scale_factor = 1.5;
        let mut state = floating_focus_state_on(vec![monitor]);
        state.config.behavior.move_step = 100;
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowRight),
            IpcResponse::Ok
        );
        assert_eq!(
            state.focused_workspace().unwrap().floating_windows()[0].rect,
            Rect::new(250, 100, 500, 400)
        );
        state
            .focused_workspace_mut()
            .unwrap()
            .update_floating(FLOATING, Rect::new(0, 0, 500, 400));
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowLeft),
            IpcResponse::Ok
        );
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowUp),
            IpcResponse::Ok
        );
        assert_eq!(
            state.focused_workspace().unwrap().floating_windows()[0].rect,
            Rect::new(0, 0, 500, 400)
        );
        state
            .focused_workspace_mut()
            .unwrap()
            .update_floating(FLOATING, Rect::new(1420, 640, 500, 400));
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowRight),
            IpcResponse::Ok
        );
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowDown),
            IpcResponse::Ok
        );
        assert_eq!(
            state.focused_workspace().unwrap().floating_windows()[0].rect,
            Rect::new(1420, 640, 500, 400)
        );
    }

    #[test]
    fn nudges_move_floating_and_scroll_tiled_by_scaled_step() {
        for (scale, step) in [(1.0, 60), (1.5, 90)] {
            let mut monitor = monitor(1, 0);
            monitor.scale_factor = scale;
            let mut state = floating_focus_state_on(vec![monitor]);
            state.config.behavior.move_step = 60;
            for (command, x) in [
                (IpcCommand::NudgeLeft, 100 - step),
                (IpcCommand::NudgeRight, 100),
            ] {
                assert_eq!(state.handle_command(command), IpcResponse::Ok);
                assert_eq!(
                    state.focused_workspace().unwrap().floating_windows()[0]
                        .rect
                        .x,
                    x
                );
            }
            state
                .focused_workspace_mut()
                .unwrap()
                .update_floating(FLOATING, Rect::new(0, 100, 500, 400));
            assert_eq!(state.handle_command(IpcCommand::NudgeLeft), IpcResponse::Ok);
            assert_eq!(
                state.focused_workspace().unwrap().floating_windows()[0]
                    .rect
                    .x,
                0
            );
            state
                .focused_workspace_mut()
                .unwrap()
                .update_floating(FLOATING, Rect::new(1420, 100, 500, 400));
            assert_eq!(
                state.handle_command(IpcCommand::NudgeRight),
                IpcResponse::Ok
            );
            assert_eq!(
                state.focused_workspace().unwrap().floating_windows()[0]
                    .rect
                    .x,
                1420
            );

            state.previous_focused_hwnd = Some(201);
            let ws = state.focused_workspace_mut().unwrap();
            ws.insert_window(400, Some(1000)).unwrap();
            ws.set_scroll_offset(200.0);
            for (command, expected) in [
                (IpcCommand::NudgeLeft, 200.0 + step as f64),
                (IpcCommand::NudgeRight, 200.0),
            ] {
                assert_eq!(state.handle_command(command), IpcResponse::Ok);
                assert_eq!(state.focused_workspace().unwrap().scroll_offset(), expected);
            }
            state.focused_workspace_mut().unwrap().toggle_fullscreen();
            for command in [IpcCommand::NudgeLeft, IpcCommand::NudgeRight] {
                assert_eq!(state.handle_command(command), IpcResponse::Ok);
                assert_eq!(state.focused_workspace().unwrap().scroll_offset(), 200.0);
            }
        }
    }

    #[test]
    fn floating_size_and_center_commands_use_work_area_presets() {
        let mut state = floating_focus_state();
        state.config.layout.width_presets = vec![0.25, 0.5, 0.75];
        state.config.layout.height_presets = vec![0.25, 0.5, 0.75];
        for (cmd, expected) in [
            (
                IpcCommand::SetColumnWidth { fraction: 0.5 },
                Rect::new(100, 100, 960, 400),
            ),
            (IpcCommand::CycleWidthUp, Rect::new(100, 100, 1440, 400)),
            (IpcCommand::CycleWidthUp, Rect::new(100, 100, 1440, 400)),
            (IpcCommand::CycleWidth, Rect::new(100, 100, 480, 400)),
            (IpcCommand::CycleWidthDown, Rect::new(100, 100, 480, 400)),
            (IpcCommand::CycleHeightUp, Rect::new(100, 100, 480, 520)),
            (IpcCommand::CycleHeightDown, Rect::new(100, 100, 480, 260)),
            (IpcCommand::CycleHeightDown, Rect::new(100, 100, 480, 260)),
            (IpcCommand::CycleHeight, Rect::new(100, 100, 480, 520)),
            (IpcCommand::CycleHeight, Rect::new(100, 100, 480, 780)),
            (IpcCommand::CycleHeight, Rect::new(100, 100, 480, 260)),
            (IpcCommand::CenterColumn, Rect::new(720, 390, 480, 260)),
            (IpcCommand::AlignColumnLeft, Rect::new(0, 390, 480, 260)),
            (IpcCommand::AlignColumnRight, Rect::new(1440, 390, 480, 260)),
        ] {
            assert_eq!(
                state.handle_command(cmd.clone()),
                IpcResponse::Ok,
                "{cmd:?}"
            );
            assert_eq!(
                state.focused_workspace().unwrap().floating_windows()[0].rect,
                expected,
                "{cmd:?}"
            );
        }
        state
            .focused_workspace_mut()
            .unwrap()
            .update_floating(FLOATING, Rect::new(1000, 900, 1440, 400));
        assert_eq!(
            state.handle_command(IpcCommand::CycleWidthUp),
            IpcResponse::Ok
        );
        assert_eq!(
            state.focused_workspace().unwrap().floating_windows()[0].rect,
            Rect::new(480, 640, 1440, 400)
        );
        assert!(matches!(
            state.handle_command(IpcCommand::SetColumnWidth { fraction: 1.1 }),
            IpcResponse::Error { .. }
        ));
    }

    #[test]
    fn floating_geometry_commands_ignore_floating_fullscreen() {
        let mut state = floating_focus_state();
        state
            .focused_workspace_mut()
            .unwrap()
            .toggle_fullscreen_window(FLOATING);
        let before = state.focused_workspace().unwrap().floating_windows()[0].rect;
        let strip = strip_snapshot(&state);
        for cmd in FLOATING_GEOMETRY {
            assert_eq!(
                state.handle_command(cmd.clone()),
                IpcResponse::Ok,
                "{cmd:?}"
            );
            assert_eq!(
                state.focused_workspace().unwrap().floating_windows()[0].rect,
                before,
                "{cmd:?}"
            );
            assert_eq!(strip_snapshot(&state), strip, "{cmd:?}");
        }
    }

    #[test]
    fn focus_floating_uses_remembered_window_or_latest_fallback() {
        for remembered in [Some(FLOATING), None, Some(999)] {
            let mut state = three_floating_state();
            state.previous_focused_hwnd = Some(201);
            if let Some(hwnd) = remembered {
                state.floating_focus.insert((1, 0), hwnd);
            }
            assert_eq!(
                state.handle_command(IpcCommand::FocusFloating),
                IpcResponse::Ok
            );
            assert_eq!(
                state.focused_floating_window(),
                Some(if remembered == Some(FLOATING) {
                    FLOATING
                } else {
                    LOWER_LEFT
                })
            );
        }
    }

    #[test]
    fn layer_focus_skips_minimized_floating_windows() {
        for cmd in [
            IpcCommand::FocusFloating,
            IpcCommand::SwitchFocusFloatingTiling,
        ] {
            for (remembered, minimized, expected) in [
                (Some(FLOATING), vec![FLOATING], LOWER_LEFT),
                (None, vec![LOWER_LEFT], RIGHT),
                (Some(FLOATING), vec![FLOATING, RIGHT, LOWER_LEFT], 201),
            ] {
                let mut state = three_floating_state();
                state.previous_focused_hwnd = Some(201);
                if let Some(hwnd) = remembered {
                    state.floating_focus.insert((1, 0), hwnd);
                }
                for hwnd in minimized {
                    assert!(state.focused_workspace_mut().unwrap().mark_minimized(hwnd));
                }
                assert_eq!(state.handle_command(cmd.clone()), IpcResponse::Ok);
                assert_eq!(state.previous_focused_hwnd, Some(expected), "{cmd:?}");
            }
        }
    }

    #[test]
    fn focus_layer_commands_leave_focus_unchanged_when_destination_is_absent_or_active() {
        let mut state = floating_focus_state();
        let before = strip_snapshot(&state);
        assert_eq!(
            state.handle_command(IpcCommand::FocusFloating),
            IpcResponse::Ok
        );
        assert_eq!(state.previous_focused_hwnd, Some(FLOATING));
        assert_eq!(strip_snapshot(&state), before);

        state
            .focused_workspace_mut()
            .unwrap()
            .remove_floating(FLOATING);
        state.previous_focused_hwnd = Some(201);
        for cmd in [
            IpcCommand::FocusFloating,
            IpcCommand::FocusTiling,
            IpcCommand::SwitchFocusFloatingTiling,
        ] {
            assert_eq!(state.handle_command(cmd), IpcResponse::Ok);
            assert_eq!(state.previous_focused_hwnd, Some(201));
            assert_eq!(strip_snapshot(&state), before);
        }

        let mut state = AppState::new_with_config(Config::default(), vec![monitor(1, 0)]);
        state
            .focused_workspace_mut()
            .unwrap()
            .add_floating(FLOATING, Rect::new(100, 100, 500, 400))
            .unwrap();
        state.previous_focused_hwnd = Some(FLOATING);
        for cmd in [
            IpcCommand::FocusTiling,
            IpcCommand::SwitchFocusFloatingTiling,
        ] {
            assert_eq!(state.handle_command(cmd), IpcResponse::Ok);
            assert_eq!(state.previous_focused_hwnd, Some(FLOATING));
        }
    }

    #[test]
    fn focus_tiling_remembers_floating_and_preserves_strip_focus() {
        let mut state = floating_focus_state();
        state
            .focused_workspace_mut()
            .unwrap()
            .set_scroll_offset(2000.0);
        let before = strip_snapshot(&state);
        assert_eq!(
            state.handle_command(IpcCommand::FocusTiling),
            IpcResponse::Ok
        );
        assert_eq!(state.previous_focused_hwnd, Some(201));
        assert_eq!(state.floating_focus.get(&(1, 0)), Some(&FLOATING));
        assert_eq!(strip_snapshot(&state), before);
        let ws = state.focused_workspace_mut().unwrap();
        ws.stop_animation();
        assert!(ws.scroll_offset() < 2000.0);
    }

    #[test]
    fn switch_focus_returns_to_the_same_floating_window() {
        let mut state = three_floating_state();
        state.previous_focused_hwnd = Some(201);
        state.floating_focus.insert((1, 0), FLOATING);
        for expected in [FLOATING, 201, FLOATING] {
            assert_eq!(
                state.handle_command(IpcCommand::SwitchFocusFloatingTiling),
                IpcResponse::Ok
            );
            assert_eq!(state.previous_focused_hwnd, Some(expected));
        }
    }

    #[test]
    fn layer_focus_commands_do_nothing_in_fullscreen_for_both_layers() {
        for fullscreen_floating in [None, Some(false), Some(true)] {
            for cmd in [
                IpcCommand::FocusFloating,
                IpcCommand::FocusTiling,
                IpcCommand::SwitchFocusFloatingTiling,
            ] {
                let mut state = floating_focus_state();
                if fullscreen_floating.is_none() {
                    state.previous_focused_hwnd = Some(201);
                }
                if fullscreen_floating == Some(true) {
                    state
                        .focused_workspace_mut()
                        .unwrap()
                        .toggle_fullscreen_window(FLOATING);
                } else {
                    state.focused_workspace_mut().unwrap().toggle_fullscreen();
                }
                let before = strip_snapshot(&state);
                let focus = state.previous_focused_hwnd;
                let remembered = state.floating_focus.clone();
                assert_eq!(
                    state.handle_command(cmd.clone()),
                    IpcResponse::Ok,
                    "{cmd:?}"
                );
                assert_eq!(state.previous_focused_hwnd, focus, "{cmd:?}");
                assert_eq!(strip_snapshot(&state), before, "{cmd:?}");
                assert_eq!(state.floating_focus, remembered, "{cmd:?}");
            }
        }
    }

    #[test]
    fn float_and_tile_set_the_focused_window_mode() {
        let mut state = floating_focus_state();
        state.previous_focused_hwnd = Some(201);
        assert_eq!(state.handle_command(IpcCommand::Float), IpcResponse::Ok);
        let ws = state.focused_workspace().unwrap();
        assert!(ws.is_floating(201));
        assert!(ws.is_floating(FLOATING));

        let mut state = floating_focus_state();
        let before = strip_snapshot(&state);
        assert_eq!(state.handle_command(IpcCommand::Float), IpcResponse::Ok);
        assert!(state.focused_workspace().unwrap().is_floating(FLOATING));
        assert_eq!(strip_snapshot(&state), before);
        assert_eq!(state.focused_floating_window(), Some(FLOATING));

        assert_eq!(state.handle_command(IpcCommand::Tile), IpcResponse::Ok);
        let ws = state.focused_workspace().unwrap();
        assert!(!ws.is_floating(FLOATING));
        assert!(ws.columns().iter().any(|c| c.windows().contains(&FLOATING)));

        let mut state = floating_focus_state();
        state.previous_focused_hwnd = Some(201);
        let before = strip_snapshot(&state);
        assert_eq!(state.handle_command(IpcCommand::Tile), IpcResponse::Ok);
        assert_eq!(strip_snapshot(&state), before);
        assert!(state.focused_workspace().unwrap().is_floating(FLOATING));
    }

    #[test]
    fn toggle_floating_unfloats_the_focused_floating_window() {
        let mut state = floating_focus_state();
        assert_eq!(
            state.handle_command(IpcCommand::ToggleFloating),
            IpcResponse::Ok
        );
        let ws = state.focused_workspace().unwrap();
        assert!(!ws.is_floating(FLOATING));
        assert!(ws.columns().iter().any(|c| c.windows().contains(&FLOATING)));

        let mut state = floating_focus_state();
        state.previous_focused_hwnd = Some(201);
        assert_eq!(
            state.handle_command(IpcCommand::ToggleFloating),
            IpcResponse::Ok
        );
        let ws = state.focused_workspace().unwrap();
        assert!(ws.is_floating(201));
        assert!(ws.is_floating(FLOATING));
    }

    #[test]
    fn toggle_sticky_pins_the_focused_floating_window() {
        let mut state = floating_focus_state();
        let before = strip_snapshot(&state);
        assert_eq!(
            state.handle_command(IpcCommand::ToggleSticky),
            IpcResponse::Ok
        );
        assert!(state.sticky_windows.contains(&FLOATING));
        assert!(state.focused_workspace().unwrap().is_floating(FLOATING));
        assert_eq!(strip_snapshot(&state), before);

        assert_eq!(
            state.handle_command(IpcCommand::ToggleSticky),
            IpcResponse::Ok
        );
        assert!(state.sticky_windows.is_empty());
    }

    #[test]
    fn move_to_workspace_targets_the_focused_floating_window() {
        for (cmd, target) in [
            (IpcCommand::MoveToWorkspace { index: 3 }, 2),
            (IpcCommand::MoveToWorkspacePrev, 8),
            (IpcCommand::MoveToWorkspaceNext, 1),
        ] {
            let mut state = floating_focus_state();
            let before = strip_snapshot(&state);
            assert_eq!(state.handle_command(cmd.clone()), IpcResponse::Ok);
            assert_eq!(strip_snapshot(&state), before, "{cmd:?}");
            assert!(!state.focused_workspace().unwrap().contains_window(FLOATING));
            assert!(
                state.workspaces[&1][target].is_floating(FLOATING),
                "{cmd:?}"
            );
        }
    }

    #[test]
    fn move_to_monitor_targets_the_focused_floating_window() {
        let mut state = floating_focus_state_on(vec![monitor(1, 0), monitor(2, 1920)]);
        let before = strip_snapshot(&state);
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowToMonitorRight),
            IpcResponse::Ok
        );
        assert_eq!(state.focused_monitor, 2);
        let target = state.focused_workspace().unwrap();
        assert!(target.is_floating(FLOATING));
        assert!(target.columns().is_empty());
        state.focused_monitor = 1;
        assert!(!state.focused_workspace().unwrap().contains_window(FLOATING));
        assert_eq!(strip_snapshot(&state), before);
    }

    #[test]
    fn a_moved_sticky_floating_window_stays_above_fullscreen_where_it_lands() {
        for cmd in [
            IpcCommand::MoveToWorkspace { index: 3 },
            IpcCommand::MoveWindowToMonitorRight,
        ] {
            let mut state = floating_focus_state_on(vec![monitor(1, 0), monitor(2, 1920)]);
            assert_eq!(
                state.handle_command(IpcCommand::ToggleSticky),
                IpcResponse::Ok
            );
            assert_eq!(state.handle_command(cmd.clone()), IpcResponse::Ok);
            let (mon, idx) = state.find_window_workspace(FLOATING).unwrap();
            let ws = &mut state.workspaces.get_mut(&mon).unwrap()[idx];
            ws.insert_window(500, None).unwrap();
            ws.focus_window(500).unwrap();
            ws.toggle_fullscreen();
            assert_eq!(ws.fullscreen_window_id(), Some(500), "{cmd:?}");
            let placement = state
                .workspace_placements(mon, idx)
                .into_iter()
                .find(|p| p.window_id == FLOATING)
                .unwrap();
            assert_eq!(
                placement.visibility,
                leopardwm_core_layout::Visibility::Visible,
                "{cmd:?}"
            );
        }
    }

    fn floating_rect(state: &AppState) -> Rect {
        state
            .focused_workspace()
            .unwrap()
            .floating_windows()
            .iter()
            .find(|f| f.id == FLOATING)
            .unwrap()
            .rect
    }

    #[test]
    fn close_targets_the_focused_floating_window() {
        let mut state = floating_focus_state();
        assert_eq!(state.focused_command_target(), Some(FLOATING));

        state.previous_focused_hwnd = Some(201);
        assert_eq!(state.focused_command_target(), Some(201));
    }

    #[test]
    fn scratchpad_stash_targets_the_focused_floating_window() {
        let mut state = floating_focus_state();
        let before = strip_snapshot(&state);
        assert_eq!(
            state.handle_command(IpcCommand::ScratchpadStash),
            IpcResponse::Ok
        );
        assert_eq!(state.scratchpad.map(|sp| sp.window_id), Some(FLOATING));
        let ws = state.focused_workspace().unwrap();
        assert!(!ws.contains_window(FLOATING));
        assert_eq!(strip_snapshot(&state), before);
    }

    #[test]
    fn resize_targets_the_focused_floating_window() {
        let mut state = floating_focus_state();
        let before = strip_snapshot(&state);
        assert_eq!(
            state.handle_command(IpcCommand::Resize { delta: 100 }),
            IpcResponse::Ok
        );
        assert_eq!(floating_rect(&state), Rect::new(100, 100, 600, 400));
        assert_eq!(strip_snapshot(&state), before);
    }

    #[test]
    fn resize_hint_follows_the_focused_floating_window() {
        let mut state = floating_focus_state();
        assert_eq!(
            state.get_focused_column_rect(),
            Some(Rect::new(100, 100, 500, 400))
        );

        state.previous_focused_hwnd = Some(201);
        let tiled = state.get_focused_column_rect().unwrap();
        assert_ne!(tiled, Rect::new(100, 100, 500, 400));
    }

    #[test]
    fn resize_is_ignored_while_the_floating_window_is_fullscreen() {
        let mut state = floating_focus_state();
        assert!(state
            .focused_workspace_mut()
            .unwrap()
            .toggle_fullscreen_window(FLOATING));
        assert_eq!(
            state.handle_command(IpcCommand::Resize { delta: 100 }),
            IpcResponse::Ok
        );
        assert_eq!(floating_rect(&state), Rect::new(100, 100, 500, 400));
    }

    #[test]
    fn toggle_fullscreen_targets_the_focused_floating_window() {
        let mut state = floating_focus_state();
        let before = strip_snapshot(&state);
        assert_eq!(
            state.handle_command(IpcCommand::ToggleFullscreen),
            IpcResponse::Ok
        );
        assert_eq!(
            state.focused_workspace().unwrap().fullscreen_window_id(),
            Some(FLOATING)
        );
        assert_eq!(state.focused_floating_window(), Some(FLOATING));

        assert_eq!(
            state.handle_command(IpcCommand::ToggleFullscreen),
            IpcResponse::Ok
        );
        assert_eq!(strip_snapshot(&state), before);
        assert_eq!(floating_rect(&state), Rect::new(100, 100, 500, 400));
        assert_eq!(state.focused_floating_window(), Some(FLOATING));
    }

    #[test]
    fn focus_is_ignored_while_floating_is_fullscreen() {
        let mut state = floating_focus_state();
        assert!(state.config.behavior.fullscreen_follows_focus);
        assert_eq!(
            state.handle_command(IpcCommand::ToggleFullscreen),
            IpcResponse::Ok
        );
        let before = strip_snapshot(&state);
        assert_eq!(before.fullscreen, Some(FLOATING));
        assert_eq!(state.handle_command(IpcCommand::FocusLeft), IpcResponse::Ok);
        assert_eq!(strip_snapshot(&state), before);
        assert_eq!(state.focused_floating_window(), Some(FLOATING));
    }

    const RIGHT: u64 = 901;
    const LOWER_LEFT: u64 = 902;

    /// `floating_focus_state` plus a floating window to the right of FLOATING
    /// (center 1000,250) and one to its lower left (center 150,750).
    fn three_floating_state() -> AppState {
        let mut state = floating_focus_state();
        let ws = state.focused_workspace_mut().unwrap();
        ws.add_floating(RIGHT, Rect::new(800, 100, 400, 300))
            .unwrap();
        ws.add_floating(LOWER_LEFT, Rect::new(0, 600, 300, 300))
            .unwrap();
        state
    }

    /// Runs `cmd` with focus on `from` and returns the focused floating window,
    /// checking that the strip behind it did not change.
    fn floating_focus_after(state: &mut AppState, from: u64, cmd: IpcCommand) -> Option<u64> {
        state.previous_focused_hwnd = Some(from);
        let before = strip_snapshot(state);
        assert_eq!(
            state.handle_command(cmd.clone()),
            IpcResponse::Ok,
            "{cmd:?}"
        );
        assert_eq!(strip_snapshot(state), before, "{cmd:?} changed the strip");
        state.focused_floating_window()
    }

    #[test]
    fn directional_focus_moves_between_floating_windows() {
        let mut state = three_floating_state();
        for (from, cmd, expected) in [
            (FLOATING, IpcCommand::FocusRight, RIGHT),
            (FLOATING, IpcCommand::FocusLeft, LOWER_LEFT),
            (FLOATING, IpcCommand::FocusUp, RIGHT),
            (FLOATING, IpcCommand::FocusDown, LOWER_LEFT),
            (RIGHT, IpcCommand::FocusLeft, FLOATING),
            (LOWER_LEFT, IpcCommand::FocusUp, FLOATING),
        ] {
            assert_eq!(
                floating_focus_after(&mut state, from, cmd.clone()),
                Some(expected),
                "{cmd:?} from {from}"
            );
        }
    }

    #[test]
    fn directional_floating_focus_preserves_both_rows() {
        let mut state = three_floating_state();
        let ws = state.focused_workspace_mut().unwrap();
        ws.set_row_layout(&[0.5, 0.5]);
        ws.insert_window_in_row(400, 1, Some(500)).unwrap();
        ws.focus_window(400).unwrap();
        assert_eq!(
            floating_focus_after(&mut state, FLOATING, IpcCommand::FocusRight),
            Some(RIGHT)
        );
        let ws = state.focused_workspace().unwrap();
        assert_eq!(ws.focused_row(), 1);
        assert_eq!(ws.focused_window(), Some(400));
    }

    #[test]
    fn floating_focus_stays_put_without_a_candidate() {
        let mut state = three_floating_state();
        for (from, cmd) in [
            (RIGHT, IpcCommand::FocusRight),
            (RIGHT, IpcCommand::FocusUp),
            (LOWER_LEFT, IpcCommand::FocusLeft),
            (LOWER_LEFT, IpcCommand::FocusDown),
            (LOWER_LEFT, IpcCommand::FocusStart),
            (RIGHT, IpcCommand::FocusEnd),
        ] {
            assert_eq!(
                floating_focus_after(&mut state, from, cmd.clone()),
                Some(from),
                "{cmd:?} from {from}"
            );
        }

        // A lone floating window keeps focus instead of dropping to the strip.
        let mut state = floating_focus_state();
        for cmd in FOCUS {
            assert_eq!(
                floating_focus_after(&mut state, FLOATING, cmd.clone()),
                Some(FLOATING),
                "{cmd:?}"
            );
        }
    }

    #[test]
    fn start_end_and_next_prev_pick_floating_windows() {
        let mut state = three_floating_state();
        // Ordered by left edge: LOWER_LEFT (0), FLOATING (100), RIGHT (800).
        for (from, cmd, expected) in [
            (FLOATING, IpcCommand::FocusStart, LOWER_LEFT),
            (FLOATING, IpcCommand::FocusEnd, RIGHT),
            (FLOATING, IpcCommand::FocusNext, RIGHT),
            (FLOATING, IpcCommand::FocusPrev, LOWER_LEFT),
            (RIGHT, IpcCommand::FocusNext, LOWER_LEFT),
            (LOWER_LEFT, IpcCommand::FocusPrev, RIGHT),
        ] {
            assert_eq!(
                floating_focus_after(&mut state, from, cmd.clone()),
                Some(expected),
                "{cmd:?} from {from}"
            );
        }
    }

    #[test]
    fn floating_focus_edge_modes_at_both_ends() {
        for mode in [
            WorkspaceEdgeWrap::Off,
            WorkspaceEdgeWrap::Wrap,
            WorkspaceEdgeWrap::Clamp,
        ] {
            for (current, cmd, wrapped) in
                [(0, IpcCommand::FocusUp, 8), (8, IpcCommand::FocusDown, 0)]
            {
                let mut state = AppState::new_with_config(Config::default(), vec![monitor(1, 0)]);
                state.config.behavior.workspace_edge_wrap = mode;
                state.ensure_workspace_exists(1, 8).unwrap();
                state.active_workspace.insert(1, current);
                state
                    .focused_workspace_mut()
                    .unwrap()
                    .add_floating(FLOATING, Rect::new(100, 100, 500, 400))
                    .unwrap();
                state.previous_focused_hwnd = Some(FLOATING);
                assert_eq!(state.handle_command(cmd.clone()), IpcResponse::Ok);
                assert_eq!(
                    state.active_workspace_idx(1),
                    if mode == WorkspaceEdgeWrap::Wrap {
                        wrapped
                    } else {
                        current
                    },
                    "{mode:?} {cmd:?}"
                );
                if mode != WorkspaceEdgeWrap::Wrap {
                    assert_eq!(state.focused_floating_window(), Some(FLOATING));
                    assert!(state.layout_transition.is_none());
                }
            }
        }
    }

    #[test]
    fn floating_focus_up_down_wraps_workspace_without_a_candidate() {
        for (from, cmd, target) in [
            (RIGHT, IpcCommand::FocusUp, 8),
            (LOWER_LEFT, IpcCommand::FocusDown, 1),
        ] {
            let mut state = three_floating_state();
            state.config.behavior.workspace_edge_wrap = WorkspaceEdgeWrap::Wrap;
            state.previous_focused_hwnd = Some(from);
            assert_eq!(state.handle_command(cmd.clone()), IpcResponse::Ok);
            assert_eq!(state.active_workspace_idx(1), target, "{cmd:?}");
            assert_eq!(state.floating_focus.get(&(1, 0)), Some(&from), "{cmd:?}");
        }
    }

    #[test]
    fn floating_focus_up_down_prefers_a_candidate_over_wrapping() {
        let mut state = three_floating_state();
        state.config.behavior.workspace_edge_wrap = WorkspaceEdgeWrap::Wrap;
        for (from, cmd, expected) in [
            (FLOATING, IpcCommand::FocusUp, RIGHT),
            (FLOATING, IpcCommand::FocusDown, LOWER_LEFT),
        ] {
            assert_eq!(
                floating_focus_after(&mut state, from, cmd.clone()),
                Some(expected),
                "{cmd:?}"
            );
            assert_eq!(state.active_workspace_idx(1), 0, "{cmd:?}");
        }
    }

    #[test]
    fn floating_focus_up_down_stays_put_without_edge_wrap() {
        let mut state = three_floating_state();
        assert_eq!(
            state.config.behavior.workspace_edge_wrap,
            WorkspaceEdgeWrap::Off
        );
        for (from, cmd) in [
            (RIGHT, IpcCommand::FocusUp),
            (LOWER_LEFT, IpcCommand::FocusDown),
        ] {
            assert_eq!(
                floating_focus_after(&mut state, from, cmd.clone()),
                Some(from),
                "{cmd:?}"
            );
            assert_eq!(state.active_workspace_idx(1), 0, "{cmd:?}");
        }
    }

    #[test]
    fn floating_focus_is_ignored_while_a_tiled_window_is_fullscreen() {
        let mut state = three_floating_state();
        assert_eq!(
            state.handle_command(IpcCommand::ToggleSticky),
            IpcResponse::Ok
        );
        assert!(state.sticky_windows.contains(&FLOATING));
        state.focused_workspace_mut().unwrap().toggle_fullscreen();
        assert_eq!(strip_snapshot(&state).fullscreen, Some(201));
        for cmd in FOCUS {
            assert_eq!(
                floating_focus_after(&mut state, FLOATING, cmd.clone()),
                Some(FLOATING),
                "{cmd:?}"
            );
        }
    }

    #[test]
    fn query_focused_reports_the_floating_window() {
        let mut state = floating_focus_state();
        assert_eq!(
            state.handle_command(IpcCommand::QueryFocused),
            IpcResponse::FocusedWindow {
                window_id: Some(FLOATING),
                column_index: 1,
                window_index: 1,
                row_index: None,
                is_floating: true,
            }
        );

        state.previous_focused_hwnd = Some(201);
        assert_eq!(
            state.handle_command(IpcCommand::QueryFocused),
            IpcResponse::FocusedWindow {
                window_id: Some(201),
                column_index: 1,
                window_index: 1,
                row_index: None,
                is_floating: false,
            }
        );
    }
}

#[cfg(test)]
mod set_active_tab_tests {
    use super::*;
    use crate::config::Config;
    use crate::state::{PendingTabFocus, TestApplyPlacementsBehavior};
    use leopardwm_core_layout::Rect;
    use leopardwm_platform_win32::{MonitorInfo, Win32Error, WindowEvent};
    use std::time::{Duration, Instant};

    fn tabbed_state() -> AppState {
        let mut state = AppState::new_with_config(
            Config::default(),
            vec![MonitorInfo {
                monitor_path: None,
                id: 1,
                rect: Rect::new(0, 0, 1920, 1080),
                work_area: Rect::new(0, 0, 1920, 1040),
                is_primary: true,
                device_name: "DISPLAY1".to_string(),
                scale_factor: 1.0,
            }],
        );
        let workspace = state.focused_workspace_mut().unwrap();
        workspace.insert_window(100, None).unwrap();
        workspace.insert_window_in_column(200, 0).unwrap();
        workspace.set_focus(0, 0).unwrap();
        workspace.toggle_focused_column_tabbed_mode();
        state
    }

    #[test]
    fn set_active_tab_restores_minimized_target_before_activation() {
        let mut state = tabbed_state();
        state.focused_workspace_mut().unwrap().mark_minimized(200);
        let mut restored = None;

        let response = state.handle_set_active_tab_with_restore(0, 1, |hwnd| {
            restored = Some(hwnd);
            Ok(())
        });

        assert!(matches!(response, IpcResponse::Ok));
        assert_eq!(restored, Some(200));
        let workspace = state.focused_workspace().unwrap();
        assert!(!workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(1));
        assert_eq!(workspace.focused_window(), Some(200));
        assert_eq!(state.previous_focused_hwnd, Some(200));
        assert!(state.pending_tab_focus.is_some());
    }

    #[test]
    fn set_active_tab_restore_failure_preserves_state() {
        let mut state = tabbed_state();
        let (active_before, focus_before) = {
            let workspace = state.focused_workspace().unwrap();
            (
                workspace.column(0).unwrap().active_tab_idx(),
                (workspace.focused_column_index(), workspace.focused_window()),
            )
        };
        state.previous_focused_hwnd = Some(100);
        state.pending_tab_focus = Some(PendingTabFocus {
            monitor: 1,
            workspace_idx: 0,
            row_idx: 0,
            column_idx: 0,
            tab_idx: 0,
            set_at: Instant::now(),
        });

        let mut restored = None;
        let response = state.handle_set_active_tab_with_restore(0, 1, |hwnd| {
            restored = Some(hwnd);
            Err(Win32Error::WindowNotFound(hwnd))
        });

        assert!(matches!(response, IpcResponse::Error { .. }));
        assert_eq!(restored, Some(200));
        let workspace = state.focused_workspace().unwrap();
        assert!(!workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), active_before);
        assert_eq!(
            (workspace.focused_column_index(), workspace.focused_window()),
            focus_before
        );
        assert_eq!(state.previous_focused_hwnd, Some(100));
        assert!(state.last_placed_layout_rects.is_empty());
        assert_eq!(state.pending_tab_focus.unwrap().tab_idx, 0);
    }

    #[test]
    fn set_active_tab_restores_model_visible_target_when_os_state_is_stale() {
        let mut state = tabbed_state();
        let mut restored = None;

        let response = state.handle_set_active_tab_with_restore(0, 1, |hwnd| {
            restored = Some(hwnd);
            Ok(())
        });

        assert!(matches!(response, IpcResponse::Ok));
        assert_eq!(restored, Some(200));
        let workspace = state.focused_workspace().unwrap();
        assert!(!workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(1));
        assert_eq!(workspace.focused_window(), Some(200));
    }

    #[test]
    fn tab_click_restores_model_visible_target_when_os_state_is_stale() {
        let mut state = tabbed_state();
        let mut restored = None;

        let response = state.handle_tab_action_activation_with_restore(1, 0, 0, 0, 1, |hwnd| {
            restored = Some(hwnd);
            Ok(())
        });

        assert!(matches!(response, Some(IpcResponse::Ok)));
        assert_eq!(restored, Some(200));
        let workspace = state.focused_workspace().unwrap();
        assert!(!workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(1));
        assert_eq!(workspace.focused_window(), Some(200));
    }

    #[test]
    fn set_active_tab_validates_target_before_restoring() {
        let mut state = tabbed_state();
        state.focused_workspace_mut().unwrap().mark_minimized(200);

        let response = state.handle_set_active_tab_with_restore(0, 2, |_| {
            panic!("invalid tab must not be restored")
        });

        assert!(matches!(response, IpcResponse::Error { .. }));
        let workspace = state.focused_workspace().unwrap();
        assert!(workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(0));
        assert_eq!(workspace.focused_window(), Some(100));
        assert!(state.pending_tab_focus.is_none());
    }

    #[test]
    fn delayed_restored_event_after_tab_activation_is_idempotent() {
        let mut state = tabbed_state();
        state.focused_workspace_mut().unwrap().mark_minimized(200);
        assert!(matches!(
            state.handle_set_active_tab_with_restore(0, 1, |_| Ok(())),
            IpcResponse::Ok
        ));

        state.handle_window_event(WindowEvent::Restored(200));

        let workspace = state.focused_workspace().unwrap();
        assert!(!workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(1));
        assert_eq!(workspace.focused_window(), Some(200));
    }

    #[test]
    fn layout_failure_keeps_successfully_restored_tab_visible() {
        let mut state = tabbed_state();
        state.focused_workspace_mut().unwrap().mark_minimized(200);
        state.paused = false;
        state.injected_apply_placements_behavior =
            Some(TestApplyPlacementsBehavior::SleepAndFail(Duration::ZERO));

        let response = state.handle_set_active_tab_with_restore(0, 1, |_| Ok(()));

        assert!(matches!(response, IpcResponse::Error { .. }));
        let workspace = state.focused_workspace().unwrap();
        assert!(!workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(1));
        assert_eq!(workspace.focused_window(), Some(200));
        assert!(state.pending_tab_focus.is_none());
    }
}

#[cfg(test)]
#[path = "workspace_switch_tests.rs"]
mod workspace_switch_tests;

#[cfg(test)]
mod wrap_cycle_tests {
    use super::*;
    use crate::config::Config;
    use leopardwm_core_layout::Rect;
    use leopardwm_platform_win32::MonitorInfo;

    #[test]
    fn test_wrap_cycle_dispatch_uses_configured_presets() {
        let mut config = Config::default();
        config.layout.gap = 0;
        config.layout.outer_gap_left = 0;
        config.layout.outer_gap_right = 0;
        config.layout.outer_gap_top = 0;
        config.layout.outer_gap_bottom = 0;
        config.layout.width_presets = vec![0.8, 0.3, 0.6];
        config.layout.height_presets = vec![0.8, 0.3, 0.6];
        let mut state = AppState::new_with_config(
            config,
            vec![MonitorInfo {
                monitor_path: None,
                id: 1,
                rect: Rect::new(0, 0, 1000, 1000),
                work_area: Rect::new(0, 0, 1000, 1000),
                is_primary: true,
                device_name: "DISPLAY1".to_string(),
                scale_factor: 1.0,
            }],
        );
        assert!(state.paused);
        let ws = state.focused_workspace_mut().unwrap();
        ws.insert_window(100, Some(800)).unwrap();
        ws.insert_window_in_column(200, 0).unwrap();
        ws.set_focus(0, 0).unwrap();
        ws.cycle_height_up(&[0.8]);
        assert_eq!(
            state.handle_command(IpcCommand::CycleWidth),
            IpcResponse::Ok
        );
        assert_eq!(state.focused_workspace().unwrap().columns()[0].width(), 300);
        assert_eq!(
            state.handle_command(IpcCommand::CycleHeight),
            IpcResponse::Ok
        );
        assert!(
            (state.focused_workspace().unwrap().columns()[0].height_weights()[0] - 0.3).abs()
                < 1e-9
        );
        let ws = state.focused_workspace_mut().unwrap();
        ws.toggle_fullscreen();
        assert_eq!(
            state.handle_command(IpcCommand::CycleWidth),
            IpcResponse::Ok
        );
        assert_eq!(
            state.handle_command(IpcCommand::CycleHeight),
            IpcResponse::Ok
        );
        let ws = state.focused_workspace().unwrap();
        assert_eq!(ws.columns()[0].width(), 300);
        assert!((ws.columns()[0].height_weights()[0] - 0.3).abs() < 1e-9);
        assert!(ws.is_fullscreen());
    }
}

#[cfg(test)]
mod cursor_warp_tests {
    use super::*;
    use crate::config::Config;
    use crate::state::{ApplicationFullscreenState, CursorWarpTarget, TestApplyPlacementsBehavior};
    use leopardwm_core_layout::Rect;
    use leopardwm_platform_win32::MonitorInfo;
    use std::time::Duration;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum MotionMode {
        AnimationsOn,
        AnimationsOff,
        ReduceMotion,
    }

    impl MotionMode {
        const ALL: [Self; 3] = [Self::AnimationsOn, Self::AnimationsOff, Self::ReduceMotion];

        fn expects_animation(self) -> bool {
            self == Self::AnimationsOn
        }
    }

    fn monitor_info(id: MonitorId, work_area: Rect, is_primary: bool, name: &str) -> MonitorInfo {
        MonitorInfo {
            monitor_path: None,
            id,
            rect: work_area,
            work_area,
            is_primary,
            device_name: name.to_string(),
            scale_factor: 1.0,
        }
    }

    fn test_state_with_monitors(
        monitors: Vec<MonitorInfo>,
        motion: MotionMode,
        paused: bool,
    ) -> AppState {
        let (windows_animations_enabled, on_battery, reduce_on_battery, duration_ms) = match motion
        {
            MotionMode::AnimationsOn => (true, false, false, 200),
            MotionMode::AnimationsOff => (false, false, false, 0),
            MotionMode::ReduceMotion => (true, true, true, 200),
        };
        let reduce_motion = crate::transitions::reduce_motion_enabled(
            windows_animations_enabled,
            on_battery,
            reduce_on_battery,
        );
        let mut config = Config::default();
        config.layout.gap = 0;
        config.layout.outer_gap_left = 0;
        config.layout.outer_gap_right = 0;
        config.layout.outer_gap_top = 0;
        config.layout.outer_gap_bottom = 0;
        config.appearance.active_border = false;
        config.behavior.mouse_follows_focus = true;
        config.behavior.workspace_edge_wrap = WorkspaceEdgeWrap::Wrap;
        config.behavior.skip_empty_workspaces = true;
        config.animation.reduce_motion_on_battery = reduce_on_battery;
        config.animation.scroll_duration_ms = duration_ms;
        config.animation.workspace_switch_duration_ms = duration_ms;
        let monitor_ids: Vec<MonitorId> = monitors.iter().map(|m| m.id).collect();
        let mut state = AppState::new_with_config(config, monitors);
        state.paused = paused;
        state.windows_animations_enabled = windows_animations_enabled;
        state.reduce_motion = reduce_motion;
        state.injected_foreground_hwnd = Some(None);
        state.injected_apply_placements_behavior =
            Some(TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO));
        for monitor_id in monitor_ids {
            for ws in state.workspaces.get_mut(&monitor_id).unwrap() {
                ws.set_reduce_motion(reduce_motion);
                ws.set_scroll_animation(duration_ms, leopardwm_core_layout::Easing::EaseOut);
            }
        }
        state
    }

    fn test_state(work_area: Rect, paused: bool) -> AppState {
        test_state_with_monitors(
            vec![monitor_info(1, work_area, true, "DISPLAY1")],
            MotionMode::AnimationsOn,
            paused,
        )
    }

    fn settled_rect_for(state: &AppState, monitor_id: MonitorId, ws_idx: usize, hwnd: u64) -> Rect {
        let mut ws = state.workspaces[&monitor_id][ws_idx].clone();
        ws.stop_animation();
        ws.compute_placements(state.layout_viewport(monitor_id))
            .into_iter()
            .find(|p| p.window_id == hwnd && p.visibility == Visibility::Visible)
            .expect("expected visible placement")
            .rect
    }

    fn rect_center(rect: Rect) -> (i32, i32) {
        (rect.x + rect.width / 2, rect.y + rect.height / 2)
    }

    fn assert_point_within(point: (i32, i32), bounds: Rect) {
        let (x, y) = point;
        assert!(
            x >= bounds.x
                && x < bounds.x + bounds.width
                && y >= bounds.y
                && y < bounds.y + bounds.height,
            "point {point:?} escaped bounds {bounds:?}"
        );
    }

    fn populate_two_workspace_layout(
        state: &mut AppState,
        monitor_id: MonitorId,
        width: i32,
        left_id: u64,
        top_right_id: u64,
        bottom_right_id: u64,
        ws2_id: u64,
    ) {
        state.ensure_workspace_exists(monitor_id, 1);
        let half = width / 2;
        let ws1 = &mut state.workspaces.get_mut(&monitor_id).unwrap()[0];
        ws1.insert_window(left_id, Some(half)).unwrap();
        ws1.insert_window(top_right_id, Some(half)).unwrap();
        ws1.insert_window_in_column(bottom_right_id, 1).unwrap();
        ws1.set_focus(1, 1).unwrap();

        let ws2 = &mut state.workspaces.get_mut(&monitor_id).unwrap()[1];
        ws2.insert_window(ws2_id, Some(width)).unwrap();
    }

    #[test]
    fn workspace_edge_wrap_warps_to_settled_centers_across_motion_modes_and_directions() {
        for mode in MotionMode::ALL {
            for direction in [IpcCommand::FocusDown, IpcCommand::FocusUp] {
                let mut state = test_state_with_monitors(
                    vec![monitor_info(
                        1,
                        Rect::new(0, 0, 1000, 1000),
                        true,
                        "DISPLAY1",
                    )],
                    mode,
                    false,
                );
                // Workspace 1: left 50% (101), right 50% stacked 25%/25% (102 top, 103 bottom).
                // Workspace 2: single full window (201).
                populate_two_workspace_layout(&mut state, 1, 1000, 101, 102, 103, 201);
                let ws1_top_right = rect_center(settled_rect_for(&state, 1, 0, 102));
                let ws1_bottom_right = rect_center(settled_rect_for(&state, 1, 0, 103));
                let ws2_center = rect_center(settled_rect_for(&state, 1, 1, 201));
                assert_eq!(ws1_top_right, (750, 250));
                assert_eq!(ws1_bottom_right, (750, 750));
                assert_eq!(ws2_center, (500, 500));

                if matches!(direction, IpcCommand::FocusDown) {
                    state.previous_focused_hwnd = Some(103);
                    assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 1);
                    assert_eq!(state.layout_transition.is_some(), mode.expects_animation());
                    assert_eq!(
                        state.cursor_warp_targets,
                        vec![CursorWarpTarget::Point(ws2_center.0, ws2_center.1)],
                        "mode={mode:?} FocusDown -> ws2"
                    );

                    state.cursor_warp_targets.clear();
                    assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 2);
                    assert!(
                        state.cursor_warp_targets.is_empty(),
                        "mode={mode:?} FocusDown -> empty ws3"
                    );

                    assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 0);
                    assert_eq!(state.layout_transition.is_some(), mode.expects_animation());
                    assert_eq!(
                        state.cursor_warp_targets,
                        vec![CursorWarpTarget::Point(
                            ws1_bottom_right.0,
                            ws1_bottom_right.1
                        )],
                        "mode={mode:?} FocusDown -> ws1"
                    );
                } else {
                    state.set_active_workspace_with_history(1, 1);
                    state.previous_focused_hwnd = Some(201);
                    assert_eq!(state.handle_command(IpcCommand::FocusUp), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 0);
                    assert_eq!(state.layout_transition.is_some(), mode.expects_animation());
                    assert_eq!(
                        state.cursor_warp_targets,
                        vec![CursorWarpTarget::Point(
                            ws1_bottom_right.0,
                            ws1_bottom_right.1
                        )],
                        "mode={mode:?} FocusUp -> ws1"
                    );

                    state.cursor_warp_targets.clear();
                    assert_eq!(state.handle_command(IpcCommand::FocusUp), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 0);
                    assert_eq!(
                        state.cursor_warp_targets,
                        vec![CursorWarpTarget::Point(ws1_top_right.0, ws1_top_right.1)],
                        "mode={mode:?} FocusUp inside ws1"
                    );

                    state.cursor_warp_targets.clear();
                    assert_eq!(state.handle_command(IpcCommand::FocusUp), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 2);
                    assert!(
                        state.cursor_warp_targets.is_empty(),
                        "mode={mode:?} FocusUp -> empty ws3"
                    );

                    assert_eq!(state.handle_command(IpcCommand::FocusUp), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 1);
                    assert_eq!(state.layout_transition.is_some(), mode.expects_animation());
                    assert_eq!(
                        state.cursor_warp_targets,
                        vec![CursorWarpTarget::Point(ws2_center.0, ws2_center.1)],
                        "mode={mode:?} FocusUp -> ws2"
                    );
                }
            }
        }
    }

    #[test]
    fn focus_right_scroll_warps_to_settled_center_across_motion_modes() {
        for mode in MotionMode::ALL {
            let mut state = test_state_with_monitors(
                vec![monitor_info(
                    1,
                    Rect::new(0, 0, 1000, 800),
                    true,
                    "DISPLAY1",
                )],
                mode,
                false,
            );
            {
                let ws = state.focused_workspace_mut().unwrap();
                ws.insert_window(101, Some(600)).unwrap();
                ws.insert_window(102, Some(600)).unwrap();
                ws.insert_window(103, Some(600)).unwrap();
                ws.set_focus(1, 0).unwrap();
                ws.set_scroll_offset(200.0);
            }
            state.previous_focused_hwnd = Some(102);

            assert_eq!(
                state.handle_command(IpcCommand::FocusRight),
                IpcResponse::Ok
            );
            let ws = state.focused_workspace().unwrap();
            assert_eq!(ws.is_animating(), mode.expects_animation(), "mode={mode:?}");
            if mode.expects_animation() {
                let animated = ws
                    .compute_placements_animated(state.layout_viewport(1))
                    .into_iter()
                    .find(|p| p.window_id == 103)
                    .unwrap();
                assert_eq!(animated.visibility, Visibility::OffScreenRight);
            }
            let settled = settled_rect_for(&state, 1, 0, 103);
            assert_eq!(settled, Rect::new(400, 0, 600, 800));
            let (cx, cy) = rect_center(settled);
            assert_eq!(
                state.cursor_warp_targets,
                vec![CursorWarpTarget::Point(cx, cy)],
                "mode={mode:?}"
            );
        }
    }

    #[test]
    fn workspace_edge_wrap_return_to_floating_warps_to_floating_center_across_motion_modes() {
        let float_rect = Rect::new(120, 140, 420, 320);
        let float_center = rect_center(float_rect);
        for mode in MotionMode::ALL {
            for direction in [IpcCommand::FocusDown, IpcCommand::FocusUp] {
                let mut state = test_state_with_monitors(
                    vec![monitor_info(
                        1,
                        Rect::new(0, 0, 1000, 800),
                        true,
                        "DISPLAY1",
                    )],
                    mode,
                    false,
                );
                state.ensure_workspace_exists(1, 1);
                {
                    let ws1 = &mut state.workspaces.get_mut(&1).unwrap()[0];
                    ws1.insert_window(101, Some(500)).unwrap();
                    ws1.add_floating(199, float_rect).unwrap();
                }
                {
                    let ws2 = &mut state.workspaces.get_mut(&1).unwrap()[1];
                    ws2.insert_window(201, Some(1000)).unwrap();
                }
                state.previous_focused_hwnd = Some(199);

                assert_eq!(state.handle_command(direction.clone()), IpcResponse::Ok);
                if matches!(direction, IpcCommand::FocusDown) {
                    assert_eq!(state.active_workspace_idx(1), 1);
                    assert_eq!(state.layout_transition.is_some(), mode.expects_animation());

                    state.cursor_warp_targets.clear();
                    assert_eq!(state.handle_command(direction.clone()), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 2);
                    assert!(state.cursor_warp_targets.is_empty());
                } else {
                    assert_eq!(state.active_workspace_idx(1), 2);
                    assert!(state.cursor_warp_targets.is_empty());

                    assert_eq!(state.handle_command(direction.clone()), IpcResponse::Ok);
                    assert_eq!(state.active_workspace_idx(1), 1);
                    assert_eq!(state.layout_transition.is_some(), mode.expects_animation());
                }

                state.cursor_warp_targets.clear();
                assert_eq!(state.handle_command(direction.clone()), IpcResponse::Ok);
                assert_eq!(state.active_workspace_idx(1), 0);
                assert_eq!(state.layout_transition.is_some(), mode.expects_animation());
                assert_eq!(state.previous_focused_hwnd, Some(199));
                assert_eq!(
                    state.cursor_warp_targets,
                    vec![CursorWarpTarget::Point(float_center.0, float_center.1)],
                    "mode={mode:?} direction={direction:?}"
                );
            }
        }
    }

    #[test]
    fn cursor_warp_clamps_partially_offscreen_stacked_and_floating_targets_to_viewport() {
        let viewport = Rect::new(0, 0, 1000, 800);

        // Partly scrolled stacked column leaves the focused column center outside
        // the viewport; vertical focus inside the column preserves scroll.
        let stacked_cases = [
            // Right edge: col 1 spans [700..1500), raw center of 103 is (1100, 600).
            (
                0.0,
                0,
                102,
                IpcCommand::FocusDown,
                103,
                (1100, 600),
                (999, 600),
            ),
            // Left edge: col 1 spans [-500..300), raw center of 102 is (-100, 200).
            (
                1200.0,
                1,
                103,
                IpcCommand::FocusUp,
                102,
                (-100, 200),
                (0, 200),
            ),
        ];
        for (scroll, start_idx, start_hwnd, cmd, target_hwnd, raw_center, clamped) in stacked_cases
        {
            let mut state = test_state(viewport, false);
            {
                let ws = state.focused_workspace_mut().unwrap();
                ws.insert_window(101, Some(700)).unwrap();
                ws.insert_window(102, Some(800)).unwrap();
                ws.insert_window_in_column(103, 1).unwrap();
                ws.insert_window(104, Some(700)).unwrap();
                ws.set_focus(1, start_idx).unwrap();
                ws.set_scroll_offset(scroll);
            }
            state.previous_focused_hwnd = Some(start_hwnd);

            assert_eq!(state.handle_command(cmd.clone()), IpcResponse::Ok);
            let ws = state.focused_workspace().unwrap();
            assert_eq!(ws.scroll_offset(), scroll, "cmd={cmd:?} should keep scroll");
            assert_eq!(state.previous_focused_hwnd, Some(target_hwnd));
            assert_eq!(
                rect_center(settled_rect_for(&state, 1, 0, target_hwnd)),
                raw_center
            );
            assert_point_within(clamped, viewport);
            assert_eq!(
                state.cursor_warp_targets,
                vec![CursorWarpTarget::Point(clamped.0, clamped.1)],
                "cmd={cmd:?} scroll={scroll}"
            );
        }

        // Floating windows dragged mostly off the monitor clamp via FocusFloating
        // and when returning to their workspace via FocusDown.
        let float_cases = [
            (Rect::new(700, 600, 800, 600), (1100, 900), (999, 799)),
            (Rect::new(-500, -400, 800, 600), (-100, -100), (0, 0)),
        ];
        for (float_rect, raw_center, clamped) in float_cases {
            assert_eq!(rect_center(float_rect), raw_center);
            assert_point_within(clamped, viewport);
            let mut state = test_state(viewport, false);
            state.ensure_workspace_exists(1, 1);
            {
                let ws1 = &mut state.workspaces.get_mut(&1).unwrap()[0];
                ws1.insert_window(101, Some(500)).unwrap();
                ws1.add_floating(199, float_rect).unwrap();
            }
            {
                let ws2 = &mut state.workspaces.get_mut(&1).unwrap()[1];
                ws2.insert_window(201, Some(1000)).unwrap();
            }
            state.previous_focused_hwnd = Some(101);

            assert_eq!(
                state.handle_command(IpcCommand::FocusFloating),
                IpcResponse::Ok
            );
            assert_eq!(
                state.cursor_warp_targets,
                vec![CursorWarpTarget::Point(clamped.0, clamped.1)],
                "FocusFloating rect={float_rect:?}"
            );

            state.cursor_warp_targets.clear();
            assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
            assert_eq!(state.active_workspace_idx(1), 1);

            state.cursor_warp_targets.clear();
            assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
            assert_eq!(state.active_workspace_idx(1), 2);
            assert!(state.cursor_warp_targets.is_empty());

            assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
            assert_eq!(state.active_workspace_idx(1), 0);
            assert_eq!(state.previous_focused_hwnd, Some(199));
            assert_eq!(
                state.cursor_warp_targets,
                vec![CursorWarpTarget::Point(clamped.0, clamped.1)],
                "FocusDown return rect={float_rect:?}"
            );
        }
    }

    #[test]
    fn cursor_warp_skips_noops_and_falls_back_with_bounds() {
        let viewport = Rect::new(0, 0, 1000, 800);

        // mouse_follows_focus = false records no warp target on focus move.
        let mut disabled_state = test_state(viewport, false);
        disabled_state.config.behavior.mouse_follows_focus = false;
        {
            let ws = disabled_state.focused_workspace_mut().unwrap();
            ws.insert_window(101, Some(500)).unwrap();
            ws.insert_window(102, Some(500)).unwrap();
            ws.set_focus(0, 0).unwrap();
        }
        disabled_state.previous_focused_hwnd = Some(101);
        assert_eq!(
            disabled_state.handle_command(IpcCommand::FocusRight),
            IpcResponse::Ok
        );
        assert_eq!(disabled_state.previous_focused_hwnd, Some(102));
        assert!(disabled_state.cursor_warp_targets.is_empty());

        // Empty destination workspace with skip_empty_workspaces = false records no warp.
        let mut empty_ws_state = test_state(viewport, false);
        empty_ws_state.config.behavior.skip_empty_workspaces = false;
        empty_ws_state.ensure_workspace_exists(1, 1);
        {
            let ws1 = &mut empty_ws_state.workspaces.get_mut(&1).unwrap()[0];
            ws1.insert_window(101, Some(500)).unwrap();
        }
        empty_ws_state.previous_focused_hwnd = Some(101);
        assert_eq!(
            empty_ws_state.handle_command(IpcCommand::FocusDown),
            IpcResponse::Ok
        );
        assert_eq!(empty_ws_state.active_workspace_idx(1), 1);
        assert_eq!(empty_ws_state.previous_focused_hwnd, None);
        assert!(empty_ws_state.cursor_warp_targets.is_empty());

        // Paused falls back to bounded live window rect lookup.
        let mut paused_state = test_state(viewport, true);
        {
            let ws = paused_state.focused_workspace_mut().unwrap();
            ws.insert_window(101, Some(500)).unwrap();
            ws.insert_window(102, Some(500)).unwrap();
            ws.set_focus(0, 0).unwrap();
        }
        paused_state.previous_focused_hwnd = Some(101);
        assert_eq!(
            paused_state.handle_command(IpcCommand::FocusRight),
            IpcResponse::Ok
        );
        assert_eq!(
            paused_state.cursor_warp_targets,
            vec![CursorWarpTarget::Window {
                hwnd: 102,
                bounds: Some(viewport),
            }]
        );

        // No focus movement records no warp target.
        paused_state.cursor_warp_targets.clear();
        assert_eq!(
            paused_state.handle_command(IpcCommand::FocusRight),
            IpcResponse::Ok
        );
        assert!(paused_state.cursor_warp_targets.is_empty());

        // Application-fullscreen target falls back to bounded live window rect lookup.
        let mut fs_state = test_state(viewport, false);
        {
            let ws = fs_state.focused_workspace_mut().unwrap();
            ws.insert_window(101, Some(500)).unwrap();
            ws.insert_window(102, Some(500)).unwrap();
            ws.set_focus(0, 0).unwrap();
        }
        fs_state.application_fullscreen.insert(
            102,
            ApplicationFullscreenState {
                monitor_id: 1,
                rect: viewport,
            },
        );
        fs_state.previous_focused_hwnd = Some(101);
        assert_eq!(
            fs_state.handle_command(IpcCommand::FocusRight),
            IpcResponse::Ok
        );
        assert_eq!(
            fs_state.cursor_warp_targets,
            vec![CursorWarpTarget::Window {
                hwnd: 102,
                bounds: Some(viewport),
            }]
        );
    }

    #[test]
    fn cursor_warp_navigates_onto_and_across_negative_coordinate_monitor() {
        let primary = Rect::new(0, 0, 1000, 1000);
        let secondary = Rect::new(-1920, 0, 1920, 1080);
        let mut state = test_state_with_monitors(
            vec![
                monitor_info(1, primary, true, "DISPLAY1"),
                monitor_info(2, secondary, false, "DISPLAY2"),
            ],
            MotionMode::AnimationsOn,
            false,
        );
        state
            .focused_workspace_mut()
            .unwrap()
            .insert_window(101, Some(1000))
            .unwrap();
        populate_two_workspace_layout(&mut state, 2, 1920, 201, 202, 203, 301);
        let sec_ws1_bottom_right = rect_center(settled_rect_for(&state, 2, 0, 203));
        let sec_ws2_center = rect_center(settled_rect_for(&state, 2, 1, 301));
        assert_eq!(sec_ws1_bottom_right, (-480, 810));
        assert_eq!(sec_ws2_center, (-960, 540));
        assert_point_within(sec_ws1_bottom_right, secondary);
        assert_point_within(sec_ws2_center, secondary);

        state.previous_focused_hwnd = Some(101);
        assert_eq!(
            state.handle_command(IpcCommand::FocusMonitorLeft),
            IpcResponse::Ok
        );
        assert_eq!(state.focused_monitor, 2);
        assert_eq!(state.previous_focused_hwnd, Some(203));
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(
                sec_ws1_bottom_right.0,
                sec_ws1_bottom_right.1
            )]
        );

        state.cursor_warp_targets.clear();
        assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
        assert_eq!(state.active_workspace_idx(2), 1);
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(sec_ws2_center.0, sec_ws2_center.1)]
        );

        state.cursor_warp_targets.clear();
        assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
        assert_eq!(state.active_workspace_idx(2), 2);
        assert!(state.cursor_warp_targets.is_empty());

        assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
        assert_eq!(state.active_workspace_idx(2), 0);
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(
                sec_ws1_bottom_right.0,
                sec_ws1_bottom_right.1
            )]
        );
    }

    fn half_and_stack_state(mouse_follows_focus: bool) -> AppState {
        let mut state = test_state(Rect::new(0, 0, 1000, 1000), false);
        state.config.behavior.workspace_edge_wrap = WorkspaceEdgeWrap::Off;
        state.config.behavior.mouse_follows_focus = mouse_follows_focus;
        let ws = state.focused_workspace_mut().unwrap();
        ws.insert_window(101, Some(500)).unwrap();
        ws.insert_window(102, Some(500)).unwrap();
        ws.insert_window_in_column(103, 1).unwrap();
        ws.set_focus(1, 1).unwrap();
        state.previous_focused_hwnd = Some(103);
        state
    }

    #[test]
    fn move_column_left_warps_cursor_in_half_and_stack_layout() {
        let mut state = half_and_stack_state(true);
        assert_eq!(
            state.handle_command(IpcCommand::MoveColumnLeft),
            IpcResponse::Ok
        );
        assert_eq!(
            settled_rect_for(&state, 1, 0, 103),
            Rect::new(0, 500, 500, 500)
        );
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(250, 750)]
        );
        state.cursor_warp_targets.clear();
        assert_eq!(
            state.handle_command(IpcCommand::MoveColumnLeft),
            IpcResponse::Ok
        );
        assert!(state.cursor_warp_targets.is_empty());

        let mut off = half_and_stack_state(false);
        assert_eq!(
            off.handle_command(IpcCommand::MoveColumnLeft),
            IpcResponse::Ok
        );
        assert_eq!(
            settled_rect_for(&off, 1, 0, 103),
            Rect::new(0, 500, 500, 500)
        );
        assert!(off.cursor_warp_targets.is_empty());
    }

    #[test]
    fn move_window_up_warps_cursor_in_half_and_stack_layout() {
        let mut state = half_and_stack_state(true);
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowUp),
            IpcResponse::Ok
        );
        assert_eq!(
            settled_rect_for(&state, 1, 0, 103),
            Rect::new(500, 0, 500, 500)
        );
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(750, 250)]
        );
        state.cursor_warp_targets.clear();
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowUp),
            IpcResponse::Ok
        );
        assert!(state.cursor_warp_targets.is_empty());
        assert_eq!(
            state.handle_command(IpcCommand::MoveWindowDown),
            IpcResponse::Ok
        );
        assert_eq!(
            settled_rect_for(&state, 1, 0, 103),
            Rect::new(500, 500, 500, 500)
        );
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(750, 750)]
        );

        let mut off = half_and_stack_state(false);
        assert_eq!(
            off.handle_command(IpcCommand::MoveWindowUp),
            IpcResponse::Ok
        );
        assert_eq!(
            settled_rect_for(&off, 1, 0, 103),
            Rect::new(500, 0, 500, 500)
        );
        assert!(off.cursor_warp_targets.is_empty());
    }

    #[test]
    fn move_column_centered_with_unchanged_rect_still_warps_cursor() {
        let mut state = test_state(Rect::new(0, 0, 1000, 800), false);
        let ws = state.focused_workspace_mut().unwrap();
        for id in 101..=104 {
            ws.insert_window(id, Some(400)).unwrap();
        }
        ws.set_focus(1, 0).unwrap();
        ws.set_scroll_offset(100.0);
        state.previous_focused_hwnd = Some(102);
        let before = settled_rect_for(&state, 1, 0, 102);
        let (cx, cy) = rect_center(before);
        assert_eq!(
            state.handle_command(IpcCommand::MoveColumnRight),
            IpcResponse::Ok
        );
        assert_eq!(state.focused_workspace().unwrap().focused_column_index(), 2);
        assert_eq!(settled_rect_for(&state, 1, 0, 102), before);
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(cx, cy)]
        );
    }

    #[test]
    fn expel_left_from_stack_top_and_other_moves_warp_cursor_once() {
        let mut state = test_state(Rect::new(0, 0, 1000, 800), false);
        let ws = state.focused_workspace_mut().unwrap();
        ws.insert_window(101, Some(400)).unwrap();
        ws.insert_window(102, Some(400)).unwrap();
        ws.insert_window_in_column(103, 1).unwrap();
        ws.set_focus(1, 0).unwrap();
        state.previous_focused_hwnd = Some(102);
        // (row, col, win) stays (0, 1, 0) while column_count goes 2 -> 3.
        assert_eq!(
            state.handle_command(IpcCommand::ExpelToLeft),
            IpcResponse::Ok
        );
        let ws = state.focused_workspace().unwrap();
        assert_eq!(
            (
                ws.column_count(),
                ws.focused_column_index(),
                ws.focused_window_index_in_column()
            ),
            (3, 1, 0)
        );
        let (cx, cy) = rect_center(settled_rect_for(&state, 1, 0, 102));
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(cx, cy)]
        );

        for (cmd, moves) in [
            (IpcCommand::ExpelToLeft, false),
            (IpcCommand::MoveWindowRight, true),
            (IpcCommand::ExpelToRight, true),
            (IpcCommand::MoveColumnToStart, true),
            (IpcCommand::MoveColumnToStart, false),
            (IpcCommand::MoveColumnToEnd, true),
            (IpcCommand::MoveColumnToEnd, false),
            (IpcCommand::MoveWindowLeft, true),
            (IpcCommand::MoveColumnRight, false),
        ] {
            state.cursor_warp_targets.clear();
            let before = settled_rect_for(&state, 1, 0, 102);
            assert_eq!(
                state.handle_command(cmd.clone()),
                IpcResponse::Ok,
                "{cmd:?}"
            );
            let after = settled_rect_for(&state, 1, 0, 102);
            assert_eq!(after != before, moves, "{cmd:?}");
            let expected: Vec<_> = moves
                .then(|| rect_center(after))
                .map(|(x, y)| CursorWarpTarget::Point(x, y))
                .into_iter()
                .collect();
            assert_eq!(state.cursor_warp_targets, expected, "{cmd:?}");
        }
    }

    #[test]
    fn move_window_to_adjacent_row_warps_cursor_once() {
        let mut state = test_state(Rect::new(0, 0, 1000, 1000), false);
        let ws = state.focused_workspace_mut().unwrap();
        ws.set_row_layout(&[0.5, 0.5]);
        ws.insert_window_in_row(101, 0, Some(500)).unwrap();
        ws.insert_window_in_row(102, 0, Some(500)).unwrap();
        ws.insert_window_in_row(201, 1, Some(500)).unwrap();
        ws.focus_window(101).unwrap();
        state.previous_focused_hwnd = Some(101);
        for (cmd, expected_row) in [
            (IpcCommand::MoveWindowToRowDown, Some(1)),
            (IpcCommand::MoveWindowToRowUp, Some(0)),
            (IpcCommand::MoveWindowToRowUp, None),
        ] {
            state.cursor_warp_targets.clear();
            assert_eq!(
                state.handle_command(cmd.clone()),
                IpcResponse::Ok,
                "{cmd:?}"
            );
            assert_eq!(
                state.focused_workspace().unwrap().focused_row(),
                expected_row.unwrap_or(0),
                "{cmd:?}"
            );
            let expected: Vec<_> = expected_row
                .map(|_| rect_center(settled_rect_for(&state, 1, 0, 101)))
                .map(|(x, y)| CursorWarpTarget::Point(x, y))
                .into_iter()
                .collect();
            assert_eq!(state.cursor_warp_targets, expected, "{cmd:?}");
        }
    }

    #[test]
    fn moved_window_warp_skips_paused_fullscreen_failed_consume_and_vertical_wrap() {
        let mut paused = half_and_stack_state(true);
        paused.paused = true;
        assert_eq!(
            paused.handle_command(IpcCommand::MoveColumnLeft),
            IpcResponse::Ok
        );
        assert_eq!(
            settled_rect_for(&paused, 1, 0, 103),
            Rect::new(0, 500, 500, 500)
        );
        assert!(paused.cursor_warp_targets.is_empty());

        let mut fs = half_and_stack_state(true);
        fs.application_fullscreen.insert(
            103,
            ApplicationFullscreenState {
                monitor_id: 1,
                rect: Rect::new(0, 0, 1000, 1000),
            },
        );
        assert_eq!(fs.handle_command(IpcCommand::MoveWindowUp), IpcResponse::Ok);
        assert!(fs.cursor_warp_targets.is_empty());

        let mut failed = half_and_stack_state(true);
        failed.reduce_motion = true;
        failed.sync_workspace_motion();
        failed.injected_apply_placements_behavior =
            Some(TestApplyPlacementsBehavior::SleepAndFail(Duration::ZERO));
        assert!(matches!(
            failed.handle_command(IpcCommand::MoveColumnLeft),
            IpcResponse::Error { .. }
        ));
        assert!(failed.cursor_warp_targets.is_empty());

        let mut consume = half_and_stack_state(true);
        consume
            .focused_workspace_mut()
            .unwrap()
            .set_focus(0, 0)
            .unwrap();
        consume.previous_focused_hwnd = Some(101);
        assert_eq!(
            consume.handle_command(IpcCommand::ConsumeFromRight),
            IpcResponse::Ok
        );
        assert!(consume.cursor_warp_targets.is_empty());

        let mut wrap = half_and_stack_state(true);
        wrap.config.behavior.workspace_edge_wrap = WorkspaceEdgeWrap::Wrap;
        wrap.ensure_workspace_exists(1, 1);
        assert_eq!(
            wrap.handle_command(IpcCommand::MoveWindowDown),
            IpcResponse::Ok
        );
        assert!(wrap.cursor_warp_targets.is_empty());
    }

    fn off_center_tiled_state(motion: MotionMode, mouse_follows_focus: bool) -> AppState {
        let mut state = test_state_with_monitors(
            vec![monitor_info(
                1,
                Rect::new(0, 0, 1000, 800),
                true,
                "DISPLAY1",
            )],
            motion,
            false,
        );
        state.config.behavior.mouse_follows_focus = mouse_follows_focus;
        let ws = state.focused_workspace_mut().unwrap();
        ws.insert_window(101, Some(400)).unwrap();
        ws.insert_window(102, Some(400)).unwrap();
        ws.insert_window(103, Some(400)).unwrap();
        ws.set_focus(1, 0).unwrap();
        ws.set_scroll_offset(0.0);
        state.previous_focused_hwnd = Some(102);
        state
    }

    #[test]
    fn center_column_warps_to_settled_center_and_leaves_alignment_unchanged() {
        for mode in MotionMode::ALL {
            let mut state = off_center_tiled_state(mode, true);
            assert_eq!(
                state.handle_command(IpcCommand::CenterColumn),
                IpcResponse::Ok
            );
            let ws = state.focused_workspace().unwrap();
            assert_eq!(ws.is_animating(), mode.expects_animation(), "mode={mode:?}");
            let settled = settled_rect_for(&state, 1, 0, 102);
            assert_eq!(settled, Rect::new(300, 0, 400, 800));
            if mode.expects_animation() {
                let animated = ws
                    .compute_placements_animated(state.layout_viewport(1))
                    .into_iter()
                    .find(|p| p.window_id == 102)
                    .unwrap();
                assert_ne!(animated.rect, settled, "mode={mode:?}");
            }
            let (cx, cy) = rect_center(settled);
            assert_eq!(
                state.cursor_warp_targets,
                vec![CursorWarpTarget::Point(cx, cy)],
                "mode={mode:?}"
            );

            // Already centered still warps.
            state.cursor_warp_targets.clear();
            state.focused_workspace_mut().unwrap().stop_animation();
            assert_eq!(
                state.handle_command(IpcCommand::CenterColumn),
                IpcResponse::Ok
            );
            assert_eq!(
                state.cursor_warp_targets,
                vec![CursorWarpTarget::Point(cx, cy)],
                "mode={mode:?} already centered"
            );
        }

        let mut off = off_center_tiled_state(MotionMode::AnimationsOn, false);
        assert_eq!(
            off.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert_eq!(
            settled_rect_for(&off, 1, 0, 102),
            Rect::new(300, 0, 400, 800)
        );
        assert!(off.cursor_warp_targets.is_empty());

        for cmd in [IpcCommand::AlignColumnLeft, IpcCommand::AlignColumnRight] {
            let mut state = off_center_tiled_state(MotionMode::AnimationsOn, true);
            assert_eq!(
                state.handle_command(cmd.clone()),
                IpcResponse::Ok,
                "{cmd:?}"
            );
            assert!(state.cursor_warp_targets.is_empty(), "{cmd:?}");
        }
    }

    #[test]
    fn center_column_floating_warps_to_centered_rect() {
        let mut state = test_state(Rect::new(0, 0, 1000, 800), false);
        {
            let ws = state.focused_workspace_mut().unwrap();
            ws.insert_window(101, Some(500)).unwrap();
            ws.add_floating(199, Rect::new(50, 60, 400, 300)).unwrap();
        }
        state.previous_focused_hwnd = Some(101);
        assert_eq!(
            state.handle_command(IpcCommand::FocusFloating),
            IpcResponse::Ok
        );
        state.cursor_warp_targets.clear();

        assert_eq!(
            state.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        let centered = Rect::new(300, 250, 400, 300);
        assert_eq!(
            state
                .focused_workspace()
                .unwrap()
                .floating_windows()
                .iter()
                .find(|f| f.id == 199)
                .unwrap()
                .rect,
            centered
        );
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(500, 400)]
        );

        // Already centered still warps.
        state.cursor_warp_targets.clear();
        assert_eq!(
            state.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert_eq!(
            state.cursor_warp_targets,
            vec![CursorWarpTarget::Point(500, 400)]
        );

        // mouse_follows_focus = false does not warp.
        state.config.behavior.mouse_follows_focus = false;
        state.cursor_warp_targets.clear();
        state
            .focused_workspace_mut()
            .unwrap()
            .update_floating(199, Rect::new(50, 60, 400, 300));
        assert_eq!(
            state.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert_eq!(
            state
                .focused_workspace()
                .unwrap()
                .floating_windows()
                .iter()
                .find(|f| f.id == 199)
                .unwrap()
                .rect,
            centered
        );
        assert!(state.cursor_warp_targets.is_empty());
    }

    #[test]
    fn center_column_warp_skips_suppressed_states() {
        let mut strip = off_center_tiled_state(MotionMode::AnimationsOn, true);
        let (_, model) = strip.build_strip_model().expect("strip model");
        strip.begin_strip(
            Rect::new(0, 0, 1000, 800),
            &crate::overview_strip::OverlayModel::Strip(model),
        );
        assert!(strip.open_strip.is_some());
        assert_eq!(
            strip.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert!(strip.cursor_warp_targets.is_empty());

        let mut paused = off_center_tiled_state(MotionMode::AnimationsOn, true);
        paused.paused = true;
        assert_eq!(
            paused.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert!(paused.cursor_warp_targets.is_empty());

        let mut fs = off_center_tiled_state(MotionMode::AnimationsOn, true);
        fs.application_fullscreen.insert(
            102,
            ApplicationFullscreenState {
                monitor_id: 1,
                rect: Rect::new(0, 0, 1000, 800),
            },
        );
        assert_eq!(fs.handle_command(IpcCommand::CenterColumn), IpcResponse::Ok);
        assert!(fs.cursor_warp_targets.is_empty());

        let mut empty = test_state(Rect::new(0, 0, 1000, 800), false);
        assert_eq!(
            empty.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert!(empty.cursor_warp_targets.is_empty());

        let mut dragging = off_center_tiled_state(MotionMode::AnimationsOn, true);
        dragging.drag_state = Some(crate::state::DragState {
            hwnd: 102,
            is_tiled: true,
            drop_toggled: false,
            start_visible_rect: None,
            source_monitor: 1,
            source_workspace_idx: 0,
            source_row: 0,
            source_window_slot: 0,
            current_row_index: 0,
            current_column_index: 1,
            last_drop_target: None,
            last_hint_update: None,
            preview_reorders: None,
            removed_from_source: false,
            preview_mode: crate::state::DragPreviewMode::None,
            target_column_peers: Vec::new(),
            source_column_peers: Vec::new(),
            source_column_snapshot: None,
            source_fallback_tab: None,
            source_maximized_column: None,
            source_single_column_manual: false,
            source_left_neighbor: None,
            source_column_width: None,
            source_manual_width: false,
            reorder_highlight_active: false,
        });
        assert_eq!(
            dragging.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert!(dragging.cursor_warp_targets.is_empty());

        let mut resizing = off_center_tiled_state(MotionMode::AnimationsOn, true);
        resizing.resize_hwnd = Some(102);
        assert_eq!(
            resizing.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Ok
        );
        assert!(resizing.cursor_warp_targets.is_empty());

        let mut failed = off_center_tiled_state(MotionMode::AnimationsOn, true);
        failed.reduce_motion = true;
        failed.sync_workspace_motion();
        failed.injected_apply_placements_behavior =
            Some(TestApplyPlacementsBehavior::SleepAndFail(Duration::ZERO));
        assert!(matches!(
            failed.handle_command(IpcCommand::CenterColumn),
            IpcResponse::Error { .. }
        ));
        assert!(failed.cursor_warp_targets.is_empty());
    }
}
