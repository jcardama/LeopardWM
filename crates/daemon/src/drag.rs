//! Drag-and-drop handling for AppState.

use crate::state::{
    AppState, DragHintAction, DragPreviewMode, DragState, DropTarget, DRAG_PLACEHOLDER_HWND,
    FALLBACK_VIEWPORT_WIDTH,
};
use leopardwm_core_layout::{workspace::state::default_floating_size, Rect, Visibility, Workspace};
use leopardwm_platform_win32::{find_monitor_for_rect, is_shift_key_pressed, MonitorId};
use tracing::{debug, info, warn};

pub(crate) fn drag_cursor_position(rect: &Rect) -> (i32, i32) {
    leopardwm_platform_win32::get_cursor_pos()
        .unwrap_or_else(|| (rect.x + rect.width / 2, rect.y + rect.height / 2))
}

#[derive(Debug)]
pub(crate) struct ReplacedDragSource;

impl AppState {
    /// Remove the drag placeholder window from all workspaces on all monitors.
    pub(crate) fn clear_drag_placeholder(&mut self) -> bool {
        let mut removed = false;
        for ws_vec in self.workspaces.values_mut() {
            for ws in ws_vec.iter_mut() {
                if ws.remove_window(DRAG_PLACEHOLDER_HWND).is_ok() {
                    removed = true;
                }
            }
        }
        removed
    }

    pub(crate) fn restore_drag_source(&mut self, drag: &DragState) -> bool {
        let tracked_focus = self.previous_focused_hwnd;
        let Some(ws) = self
            .workspaces
            .get_mut(&drag.source_monitor)
            .and_then(|v| v.get_mut(drag.source_workspace_idx))
        else {
            return false;
        };
        Self::restore_drag_source_in_workspace(ws, drag, tracked_focus)
    }

    pub(crate) fn restore_drag_source_in_workspace(
        ws: &mut Workspace,
        drag: &DragState,
        tracked_focus: Option<u64>,
    ) -> bool {
        let restore_focus = tracked_focus == Some(drag.hwnd);
        let row = drag.source_row;
        let peers = &drag.source_column_peers;
        let cached_col = drag.current_column_index;
        let cached_col_intact = ws
            .rows()
            .get(row)
            .and_then(|r| r.column(cached_col))
            .is_some_and(|c| peers.iter().any(|&peer| c.contains(peer)));
        let resolved_col = if cached_col_intact {
            Some(cached_col)
        } else {
            peers.iter().find_map(|&peer| {
                ws.find_window_location_rc(peer)
                    .filter(|(r, _, _)| *r == row)
                    .map(|(_, col, _)| col)
            })
        };
        let inserted = match resolved_col {
            Some(col) => {
                let source_column = ws.rows()[row].column(col).unwrap();
                let selected_peer = tracked_focus.filter(|&hwnd| source_column.contains(hwnd));
                let live_active = (!restore_focus)
                    .then(|| {
                        source_column
                            .active_tab_idx()
                            .and_then(|idx| source_column.get(idx))
                    })
                    .flatten()
                    .filter(|&hwnd| Some(hwnd) != drag.source_fallback_tab);
                let len = ws
                    .rows()
                    .get(row)
                    .and_then(|r| r.column(col))
                    .map(|c| c.len())
                    .unwrap_or(0);
                let previous_weights = ws.rows()[row]
                    .column(col)
                    .unwrap()
                    .height_weights()
                    .to_vec();
                let slot = drag.source_window_slot.min(len);
                let inserted = if restore_focus {
                    ws.insert_window_in_row_column_at(drag.hwnd, row, col, slot)
                } else {
                    ws.insert_window_in_row_column_at_no_focus(drag.hwnd, row, col, slot)
                }
                .is_ok();
                if inserted {
                    if restore_focus {
                        let _ = ws.focus_window(drag.hwnd);
                    }
                    let column = ws.column_mut_for_row(row, col).unwrap();
                    let restored = drag
                        .source_column_snapshot
                        .as_ref()
                        .is_some_and(|snapshot| column.restore_presentation(snapshot));
                    if !restored && previous_weights.len() == len {
                        let total: f64 = previous_weights.iter().sum();
                        if total.is_finite() && total > 0.0 {
                            let share = 1.0 / (len + 1) as f64;
                            let mut weights: Vec<_> = previous_weights
                                .iter()
                                .map(|weight| weight / total * (1.0 - share))
                                .collect();
                            weights.insert(slot, share);
                            column.set_height_weights(weights);
                        }
                    }
                    if let Some(active) = column.active_tab_idx() {
                        let active = selected_peer
                            .or(live_active)
                            .and_then(|hwnd| column.windows().iter().position(|&id| id == hwnd))
                            .unwrap_or(active);
                        let _ = ws.set_active_tab_in_row(row, col, active);
                    }
                    if let Some(hwnd) = selected_peer {
                        let _ = ws.focus_window(hwnd);
                    }
                }
                inserted
            }
            None => {
                let Some(source_row) = ws.rows().get(row) else {
                    return false;
                };
                let index = drag
                    .source_left_neighbor
                    .and_then(|anchor| {
                        ws.find_window_location_rc(anchor)
                            .filter(|(r, _, _)| *r == row)
                            .map(|(_, col, _)| col + 1)
                    })
                    .unwrap_or(drag.current_column_index)
                    .min(source_row.column_count());
                let inserted = if restore_focus {
                    ws.insert_window_at_row_column(drag.hwnd, row, drag.source_column_width, index)
                } else {
                    ws.insert_window_at_row_column_no_focus(
                        drag.hwnd,
                        row,
                        drag.source_column_width,
                        index,
                    )
                }
                .is_ok();
                if inserted {
                    restore_standalone_width_policy(ws, drag.hwnd, drag.source_manual_width);
                    if let Some((state, width)) = &drag.source_maximized_column {
                        ws.row_mut(row)
                            .unwrap()
                            .restore_maximized_column(state.clone(), *width);
                    }
                }
                inserted
            }
        };
        if inserted && drag.source_single_column_manual {
            if let Some((row, col, _)) = ws.find_window_location_rc(drag.hwnd) {
                ws.restore_single_column_manual(row, col);
            }
        }
        inserted
    }

    pub(crate) fn restore_removed_drag_source(
        &mut self,
        drag: &DragState,
    ) -> Result<bool, ReplacedDragSource> {
        if !drag.removed_from_source
            || !drag.is_tiled
            || !leopardwm_platform_win32::is_valid_window(drag.hwnd)
        {
            return Ok(false);
        }
        if self.managed_lifetime_replaced(drag.hwnd) {
            self.depart_confirmed_replaced_lifetime(drag.hwnd);
            self.forget_snap_for_window(drag.hwnd);
            return Err(ReplacedDragSource);
        }
        Ok(self.restore_drag_source(drag))
    }

    pub(crate) fn detached_float_preview(&self) -> Option<&DragState> {
        self.drag_state
            .as_ref()
            .filter(|drag| drag.is_tiled && drag.drop_toggled && drag.removed_from_source)
    }

    pub(crate) fn cancel_drag_for_workspace_switch(&mut self) -> bool {
        if let Some(drag) = self.drag_state.take() {
            leopardwm_platform_win32::disarm_drag_float();
            self.clear_drag_placeholder();
            self.restore_removed_drag_source(&drag).unwrap_or(false)
        } else {
            false
        }
    }

    pub(crate) fn cancel_drag_for_workspace_move(&mut self, hwnd: u64) -> bool {
        let status = if leopardwm_platform_win32::is_valid_window(hwnd) {
            self.lifetime_replacement_status(hwnd, self.managed_lifetime_tokens.get(&hwnd).copied())
        } else {
            Err(crate::temporary_ignore::IdentityReadError::Gone)
        };
        if matches!(
            status,
            Err(crate::temporary_ignore::IdentityReadError::Gone)
        ) || !leopardwm_platform_win32::is_valid_window(hwnd)
        {
            self.depart_destroyed_or_hidden_window(
                hwnd,
                false,
                crate::ui_sync::DepartureCause::Event,
            );
            return false;
        }
        if matches!(status, Ok(true)) {
            self.drag_state.take();
            leopardwm_platform_win32::disarm_drag_float();
            self.clear_drag_placeholder();
            self.depart_confirmed_replaced_lifetime(hwnd);
            self.forget_snap_for_window(hwnd);
            return false;
        }

        let Some(drag) = self.drag_state.take() else {
            return false;
        };
        leopardwm_platform_win32::disarm_drag_float();
        self.clear_drag_placeholder();
        self.restore_drag_source(&drag)
    }

    pub(crate) fn update_active_drag(&mut self, hwnd: u64) -> bool {
        let Some(drag) = self.drag_state.as_mut().filter(|drag| drag.hwnd == hwnd) else {
            return false;
        };
        let now = std::time::Instant::now();
        if drag
            .last_hint_update
            .is_some_and(|t| now.duration_since(t).as_millis() < 16)
        {
            return true;
        }
        drag.last_hint_update = Some(now);
        let update_hint = drag.is_tiled != drag.drop_toggled;
        let update_border = !drag.is_tiled || drag.drop_toggled;
        if update_hint {
            self.update_drag_hint(hwnd);
        }
        if update_border {
            self.show_border(hwnd);
        }
        true
    }

    pub(crate) fn toggle_drag_drop(&mut self, hwnd: u64) {
        let Some(drag) = self
            .drag_state
            .as_mut()
            .filter(|drag| drag.hwnd == hwnd)
            .map(|drag| {
                drag.reorder_highlight_active = false;
                drag.clone()
            })
        else {
            return;
        };
        if drag.is_tiled && !drag.drop_toggled {
            let mut snapshot = self.snapshot_layout();
            self.clear_drag_placeholder();
            if !drag.removed_from_source {
                let removal = self
                    .workspaces
                    .get(&drag.source_monitor)
                    .and_then(|v| v.get(drag.source_workspace_idx))
                    .and_then(|ws| {
                        let (row, col, slot) = ws.find_window_location_rc(hwnd)?;
                        let column = ws.rows().get(row)?.column(col)?;
                        let peers: Vec<_> = column
                            .windows()
                            .iter()
                            .copied()
                            .filter(|&id| id != hwnd)
                            .collect();
                        let anchor = col
                            .checked_sub(1)
                            .and_then(|left| ws.rows()[row].column(left))
                            .and_then(|column| column.windows().first())
                            .copied();
                        let source_snapshot = (column.len() > 1).then(|| column.clone());
                        let maximized = (column.len() == 1)
                            .then(|| ws.rows()[row].maximized_column_state(col))
                            .flatten()
                            .map(|state| (state, column.width()));
                        Some((row, col, slot, peers, anchor, source_snapshot, maximized))
                    });
                if let Some((row, col, slot, peers, anchor, source_snapshot, maximized)) = removal {
                    let ws = &mut self.workspaces.get_mut(&drag.source_monitor).unwrap()
                        [drag.source_workspace_idx];
                    if ws.remove_window(hwnd).is_ok() {
                        let fallback_tab = (!peers.is_empty())
                            .then(|| active_column_tab(ws, row, col))
                            .flatten();
                        let current = self.drag_state.as_mut().unwrap();
                        current.source_fallback_tab = fallback_tab;
                        current.removed_from_source = true;
                        current.source_row = row;
                        current.current_column_index = col;
                        current.source_window_slot = slot;
                        current.source_left_neighbor = if peers.is_empty() { anchor } else { None };
                        current.source_column_peers = peers;
                        current.source_column_snapshot = source_snapshot;
                        current.source_maximized_column = maximized;
                    }
                }
            }
            if let Some(current) = self.drag_state.as_mut() {
                current.drop_toggled = true;
                current.last_hint_update = None;
                current.last_drop_target = None;
                current.preview_mode = DragPreviewMode::None;
            }
            snapshot.remove(&hwnd);
            snapshot.remove(&DRAG_PLACEHOLDER_HWND);
            self.start_layout_transition(snapshot);
            if let Err(e) = self.apply_layout() {
                warn!("Failed to apply floating drag preview: {}", e);
            }
            self.pending_drag_hint = Some(DragHintAction::Hide);
            return;
        }
        let mut restoration_snapshot =
            (drag.is_tiled && drag.removed_from_source).then(|| self.snapshot_layout());
        if drag.removed_from_source && self.restore_drag_source(&drag) {
            if let Some(current) = self.drag_state.as_mut() {
                current.removed_from_source = false;
                if let Some((_, col, _)) = self.workspaces[&drag.source_monitor]
                    [drag.source_workspace_idx]
                    .find_window_location_rc(hwnd)
                {
                    current.current_column_index = col;
                }
            }
        }
        if let Some(current) = self.drag_state.as_mut() {
            current.drop_toggled = !drag.drop_toggled;
            current.last_hint_update = None;
        }
        if drag.is_tiled != drag.drop_toggled {
            self.reset_drag_preview_without_target(hwnd);
        }
        if let Some(mut snapshot) = restoration_snapshot.take() {
            snapshot.remove(&hwnd);
            self.start_layout_transition(snapshot);
            if let Err(e) = self.apply_layout() {
                warn!("Failed to restore tiled drag preview: {}", e);
            }
        }
    }

    pub(crate) fn finalize_float_drag(
        &mut self,
        drag: &DragState,
        mut rect: Rect,
        cursor: Option<(i32, i32)>,
    ) -> Result<bool, ReplacedDragSource> {
        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        let target_monitor = cursor
            .and_then(|(x, y)| monitors.iter().find(|monitor| monitor.contains_point(x, y)))
            .or_else(|| find_monitor_for_rect(&monitors, &rect))
            .map(|monitor| monitor.id)
            .unwrap_or(drag.source_monitor);
        if drag.is_tiled {
            let (width, height) = default_floating_size(self.layout_viewport(target_monitor));
            let (width, height) = (width.max(1), height.max(1));
            if let Some((x, y)) = cursor {
                rect.x = x - (x - rect.x).clamp(0, width - 1);
                rect.y = y - (y - rect.y).clamp(0, height - 1);
            }
            rect.width = width;
            rect.height = height;
        }
        let target_idx = self.active_workspace_idx(target_monitor);
        if self
            .workspaces
            .get(&target_monitor)
            .and_then(|v| v.get(target_idx))
            .is_none()
        {
            return Ok(false);
        }
        self.clear_drag_placeholder();
        self.restore_removed_drag_source(drag)?;
        let viewport = self.layout_viewport(drag.source_monitor);
        let Some(source) = self
            .workspaces
            .get_mut(&drag.source_monitor)
            .and_then(|v| v.get_mut(drag.source_workspace_idx))
        else {
            return Ok(false);
        };
        if !source.float_window_at(drag.hwnd, rect, viewport) {
            return Ok(false);
        }
        if (target_monitor, target_idx) != (drag.source_monitor, drag.source_workspace_idx) {
            source.remove_floating(drag.hwnd);
            let target = &mut self.workspaces.get_mut(&target_monitor).unwrap()[target_idx];
            let _ = target.add_floating(drag.hwnd, rect);
        }
        if target_monitor != drag.source_monitor
            && self.workspaces[&target_monitor][target_idx].contains_window(drag.hwnd)
        {
            self.forget_stashed_windows(&[drag.hwnd]);
        }
        self.focused_monitor = target_monitor;
        self.previous_focused_hwnd = Some(drag.hwnd);
        self.release_departing_hwnd_ghost(drag.hwnd);
        self.restore_snap_for_window(drag.hwnd);
        if let Err(e) = self.apply_layout() {
            warn!(
                "Failed to apply layout after floating dragged window: {}",
                e
            );
        }
        self.sync_foreground_window();
        info!("Window {} floated by drag at {:?}", drag.hwnd, rect);
        Ok(true)
    }

    pub(crate) fn finalize_floating_tiled_drop(&mut self, drag: &DragState, rect: Rect) -> bool {
        let Some(target) = drag.last_drop_target else {
            return false;
        };
        if drag.preview_mode == DragPreviewMode::SafeBand
            || !self.monitors.contains_key(&target.monitor)
        {
            return false;
        }
        let target_idx = self.active_workspace_idx(target.monitor);
        let Some(workspace) = self
            .workspaces
            .get(&target.monitor)
            .and_then(|v| v.get(target_idx))
        else {
            return false;
        };
        let placeholder = workspace.find_window_location_rc(DRAG_PLACEHOLDER_HWND);
        let (row, column, slot, new_column) = if drag.preview_mode == DragPreviewMode::Body {
            let Some((row, column, slot)) = placeholder else {
                return false;
            };
            let existing = workspace.rows()[row]
                .column(column)
                .is_some_and(|c| c.len() > 1);
            (row, column, slot, !existing)
        } else if target.window_slot.is_none() {
            (target.target_row, target.insert_index, 0, true)
        } else {
            return false;
        };
        if workspace.rows().get(row).is_none()
            || !self
                .workspaces
                .get(&drag.source_monitor)
                .and_then(|v| v.get(drag.source_workspace_idx))
                .is_some_and(|ws| ws.is_floating(drag.hwnd))
        {
            return false;
        }
        self.clear_drag_placeholder();
        let viewport_width = self.layout_viewport(target.monitor).width;
        let source =
            &mut self.workspaces.get_mut(&drag.source_monitor).unwrap()[drag.source_workspace_idx];
        let was_minimized = source.is_minimized(drag.hwnd);
        if !source.remove_floating(drag.hwnd) {
            return false;
        }
        let target_workspace = &mut self.workspaces.get_mut(&target.monitor).unwrap()[target_idx];
        let inserted = if new_column && was_minimized {
            target_workspace.insert_window_at_row_column_no_focus(drag.hwnd, row, None, column)
        } else if new_column {
            target_workspace.insert_window_at_row_column(drag.hwnd, row, None, column)
        } else if was_minimized {
            target_workspace.insert_window_in_row_column_at_no_focus(drag.hwnd, row, column, slot)
        } else {
            target_workspace.insert_window_in_row_column_at(drag.hwnd, row, column, slot)
        };
        if inserted.is_err() {
            let source = &mut self.workspaces.get_mut(&drag.source_monitor).unwrap()
                [drag.source_workspace_idx];
            let _ = source.add_floating(drag.hwnd, rect);
            if was_minimized {
                source.carry_minimized(drag.hwnd);
            }
            return false;
        }
        if was_minimized {
            target_workspace.carry_minimized(drag.hwnd);
        } else {
            let _ = target_workspace.focus_window(drag.hwnd);
            target_workspace.ensure_focused_visible_animated(viewport_width);
        }
        if target.monitor != drag.source_monitor {
            self.forget_stashed_windows(&[drag.hwnd]);
        }
        if !was_minimized {
            self.focused_monitor = target.monitor;
            self.previous_focused_hwnd = Some(drag.hwnd);
        }
        self.release_departing_hwnd_ghost(drag.hwnd);
        self.disable_snap_for_window(drag.hwnd);
        if let Err(e) = self.apply_layout() {
            warn!("Failed to apply layout after tiling dragged window: {}", e);
        }
        self.sync_foreground_window();
        true
    }

    fn abandon_tiled_drop(&mut self, drag: &DragState) {
        let _ = self.restore_removed_drag_source(drag);
        self.snap_back_tiled(drag.source_monitor, drag.source_workspace_idx);
    }

    pub(crate) fn reset_drag_preview_without_target(&mut self, hwnd: u64) {
        let mut snapshot = self.snapshot_layout();
        if self.clear_drag_placeholder() {
            snapshot.remove(&hwnd);
            snapshot.remove(&DRAG_PLACEHOLDER_HWND);
            self.start_layout_transition(snapshot);
            if let Err(e) = self.apply_layout() {
                warn!("Failed to restore layout after losing drag target: {}", e);
            }
        }
        if let Some(drag) = self.drag_state.as_mut() {
            drag.last_drop_target = None;
            drag.preview_mode = DragPreviewMode::None;
        }
        self.pending_drag_hint = Some(DragHintAction::Hide);
    }

    /// Compute and show a drag hint overlay.
    /// The configured plain-drag action and Shift select opposite modes,
    /// unless Shift is required by `drag_modifier`.
    pub(crate) fn update_drag_hint(&mut self, hwnd: u64) {
        // No drag ghost while tiling is paused.
        if self.paused {
            return;
        }

        // Re-stack each tab strip directly above its target column on every
        // drag mouse-move. The OS raises the dragged window between repaints,
        // which can push a strip behind its target. `raise()` is a cheap
        // z-order-only check (no re-render) and skips already-settled strips.
        for strip in self.tab_strip_overlays.values() {
            strip.raise();
        }
        let Some(win_info) = self.lookup_window_info(hwnd) else {
            return;
        };

        let (cursor_x, cursor_y) = drag_cursor_position(&win_info.rect);

        // Determine which monitor the dragged window is on.
        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        let target_monitor_id = find_monitor_for_rect(&monitors, &win_info.rect)
            .map(|m| m.id)
            .unwrap_or(self.focused_monitor);
        self.update_drag_hint_at(
            hwnd,
            cursor_x,
            cursor_y,
            target_monitor_id,
            is_shift_key_pressed(),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn update_shift_drag_hint_at(
        &mut self,
        hwnd: u64,
        cursor_x: i32,
        cursor_y: i32,
        target_monitor_id: MonitorId,
        source_monitor: MonitorId,
        source_ws_idx: usize,
    ) {
        let mut restoration_snapshot = None;
        let preview_is_body = self
            .drag_state
            .as_ref()
            .is_some_and(|drag| drag.preview_mode == DragPreviewMode::Body);
        let needs_source_restore = self
            .drag_state
            .as_ref()
            .is_some_and(|drag| drag.removed_from_source);
        let mut preview_rect = None;
        let mut dragged_snapshot_rect = None;
        if preview_is_body || needs_source_restore {
            let mut snapshot = preview_is_body.then(|| self.snapshot_layout());
            if preview_is_body {
                dragged_snapshot_rect = snapshot.as_ref().and_then(|s| s.get(&hwnd).copied());
                let is_new_column = self
                    .drag_state
                    .as_ref()
                    .and_then(|drag| drag.last_drop_target)
                    .is_some_and(|target| target.window_slot.is_none());
                preview_rect = self.find_window_workspace(DRAG_PLACEHOLDER_HWND).and_then(
                    |(monitor_id, ws_idx)| {
                        self.monitors.contains_key(&monitor_id).then_some(())?;
                        let viewport = self.layout_viewport(monitor_id);
                        let ws = self.workspaces.get(&monitor_id)?.get(ws_idx)?;
                        match Self::merge_drop_ghost_action(
                            ws,
                            viewport,
                            DRAG_PLACEHOLDER_HWND,
                            is_new_column,
                        ) {
                            Some(DragHintAction::ShowGhost { rect }) => Some(rect),
                            _ => None,
                        }
                    },
                );
            }
            let restore = self
                .drag_state
                .as_ref()
                .filter(|drag| drag.removed_from_source)
                .cloned();
            let placeholder_removed = self.clear_drag_placeholder();
            let restore_happened = restore.is_some();
            if let Some(drag) = restore {
                if self.restore_drag_source(&drag) {
                    let new_col_idx = self.workspaces[&drag.source_monitor]
                        [drag.source_workspace_idx]
                        .find_window_location_rc(hwnd)
                        .map(|(_, col, _)| col);
                    if let Some(current) = self.drag_state.as_mut() {
                        current.removed_from_source = false;
                        if let Some(col) = new_col_idx {
                            current.current_column_index = col;
                        }
                    }
                }
            }
            if placeholder_removed || restore_happened {
                if let Some(mut snapshot) = snapshot.take() {
                    snapshot.remove(&hwnd);
                    snapshot.remove(&DRAG_PLACEHOLDER_HWND);
                    restoration_snapshot = Some(snapshot);
                }
            }
            if let Some(drag) = self.drag_state.as_mut() {
                drag.last_drop_target = None;
                drag.preview_mode = DragPreviewMode::None;
            }
            self.pending_drag_hint = Some(DragHintAction::Hide);
        }

        let ws_idx = self.active_workspace_idx(target_monitor_id);
        if !self.monitors.contains_key(&target_monitor_id)
            || self
                .workspaces
                .get(&target_monitor_id)
                .and_then(|v| v.get(ws_idx))
                .is_none()
        {
            self.reset_drag_preview_without_target(hwnd);
            return;
        }
        let target_row = self
            .workspaces
            .get(&target_monitor_id)
            .and_then(|v| v.get(ws_idx))
            .map(|ws| {
                let viewport = self.layout_viewport(target_monitor_id);
                target_row_for_cursor(ws, viewport, cursor_y)
            })
            .unwrap_or(0);
        let source_row = self.drag_state.as_ref().map(|d| d.source_row).unwrap_or(0);

        if target_monitor_id != source_monitor
            || target_row != source_row
            || self.drag_state.as_ref().is_some_and(|drag| !drag.is_tiled)
        {
            if let Some(snapshot) = restoration_snapshot {
                self.start_layout_transition(snapshot);
                if let Err(e) = self.apply_layout() {
                    warn!("Failed to restore layout before reorder drag: {}", e);
                }
            }
            self.shift_drag_cross_monitor_hint(cursor_x, cursor_y, target_monitor_id);
        } else {
            let mut reorder_highlight_start = None;
            if let Some(snapshot) = restoration_snapshot.as_mut() {
                reorder_highlight_start = preview_rect.or(dragged_snapshot_rect);
                if let Some(start_rect) = reorder_highlight_start {
                    snapshot.insert(hwnd, start_rect);
                }
            }
            let Some(current_col) = self.live_reorder_drag_column() else {
                if let Some(snapshot) = restoration_snapshot {
                    self.start_reorder_transition(snapshot, reorder_highlight_start);
                    if let Err(e) = self.apply_layout() {
                        warn!("Failed to restore layout before reorder drag: {}", e);
                    }
                }
                return;
            };
            if let Some(ref mut drag) = self.drag_state {
                drag.current_column_index = current_col;
            }
            self.shift_drag_reorder_hint(
                cursor_x,
                source_monitor,
                source_ws_idx,
                source_row,
                current_col,
                restoration_snapshot,
                reorder_highlight_start,
            );
        }
    }

    pub(crate) fn merge_target_row_for_cursor(
        &self,
        workspace: &Workspace,
        viewport: Rect,
        monitor: MonitorId,
        workspace_idx: usize,
        cursor: (i32, i32),
    ) -> (
        usize,
        Option<leopardwm_platform_win32::tab_strip::TabStripHit>,
    ) {
        let strip_hit = self
            .tab_strip_overlays
            .values()
            .find_map(|s| s.hit_test_screen(cursor.0, cursor.1))
            .filter(|hit| hit.monitor == monitor && hit.workspace_idx == workspace_idx);
        let row = strip_hit
            .map(|hit| hit.row_idx)
            .unwrap_or_else(|| target_row_for_cursor(workspace, viewport, cursor.1));
        (row, strip_hit)
    }

    /// Whether this drag should reorder columns instead of merging windows.
    /// Shift required by `drag_modifier` does not invert `plain_drag_action`.
    pub(crate) fn drag_reorders(&self, shift_held: bool) -> bool {
        let shift = shift_held
            && !(self.active_drag_is_modifier
                && leopardwm_platform_win32::parse_drag_modifier_string(
                    &self.config.behavior.drag_modifier,
                )
                .flatten()
                .is_some_and(|modifiers| modifiers.shift));
        self.config.behavior.plain_drag_action.reorders(shift)
    }

    pub(crate) fn update_drag_hint_at(
        &mut self,
        hwnd: u64,
        cursor_x: i32,
        cursor_y: i32,
        target_monitor_id: MonitorId,
        shift_held: bool,
    ) {
        // Read drag state fields.
        let (source_monitor, source_ws_idx) = match self.drag_state {
            Some(ref mut d) => {
                d.reorder_highlight_active = false;
                (d.source_monitor, d.source_workspace_idx)
            }
            None => return,
        };

        let reorders = self.drag_reorders(shift_held);
        self.drag_state.as_mut().unwrap().preview_reorders = Some(reorders);
        if reorders {
            self.update_shift_drag_hint_at(
                hwnd,
                cursor_x,
                cursor_y,
                target_monitor_id,
                source_monitor,
                source_ws_idx,
            );
        } else {
            // Window merge / new-column mode with live preview.
            // Source column keeps the dragged window (preserving its space).
            // Target column gets a placeholder so its windows shift to make room.

            if !self.monitors.contains_key(&target_monitor_id) {
                self.reset_drag_preview_without_target(hwnd);
                return;
            }
            let viewport = self.layout_viewport(target_monitor_id);
            let ws_idx = self.active_workspace_idx(target_monitor_id);
            let Some(workspace) = self
                .workspaces
                .get(&target_monitor_id)
                .and_then(|v| v.get(ws_idx))
            else {
                self.reset_drag_preview_without_target(hwnd);
                return;
            };
            // If the cursor is over a visible tab strip on the target
            // monitor/workspace, route the drop to that strip's owning
            // (row, column). The strip overhangs the column rect (sits in
            // the reserved gap above the active tab), so a cursor over the
            // strip wouldn't otherwise hit any column via
            // `compute_target_column_index`. Tab-index within the strip is
            // intentionally ignored — see the slot computation below for
            // the "always append" rationale.
            let (target_row, strip_hit) = self.merge_target_row_for_cursor(
                workspace,
                viewport,
                target_monitor_id,
                ws_idx,
                (cursor_x, cursor_y),
            );
            let column_bounds =
                column_bounds_from_placements_for_row(workspace, viewport, target_row);
            let (live_target_col, is_new_column) = match strip_hit {
                Some(hit) => (hit.column_idx, false),
                None => match compute_target_column_index(&column_bounds, cursor_x) {
                    Some(idx) => (idx, false),
                    None => {
                        // Across rows, across monitors, or in an empty row, cursor creates a new column.
                        let source_row =
                            self.drag_state.as_ref().map(|d| d.source_row).unwrap_or(0);
                        if target_row != source_row
                            || target_monitor_id != source_monitor
                            || self.drag_state.as_ref().is_some_and(|drag| !drag.is_tiled)
                            || column_bounds.is_empty()
                        {
                            let insert_idx = compute_insertion_index(&column_bounds, cursor_x);
                            (insert_idx, true)
                        } else {
                            self.reset_drag_preview_without_target(hwnd);
                            return;
                        }
                    }
                },
            };

            let placeholder_column = workspace
                .find_window_location_rc(DRAG_PLACEHOLDER_HWND)
                .filter(|(row, col, _)| {
                    *row == target_row
                        && workspace.rows()[*row]
                            .column(*col)
                            .is_some_and(|c| c.len() == 1)
                })
                .map(|(_, col, _)| col);
            let (target_col, is_new_column) = match placeholder_column {
                Some(col) if !is_new_column && live_target_col == col => (col, true),
                Some(col) if live_target_col > col => (live_target_col - 1, is_new_column),
                _ => (live_target_col, is_new_column),
            };

            // Determine if the dragged window is in the target column.
            let target_col_obj = if is_new_column {
                None
            } else {
                workspace
                    .rows()
                    .get(target_row)
                    .and_then(|r| r.column(live_target_col))
            };
            let is_same_column = !is_new_column && target_col_obj.is_some_and(|c| c.contains(hwnd));
            let target_is_tabbed = !is_new_column && target_col_obj.is_some_and(|c| c.is_tabbed());
            // Same column: N slots (reorder). Different column: N+1 (placeholder added).
            let n_existing = target_col_obj
                .map(|column| {
                    column
                        .windows()
                        .iter()
                        .filter(|&&window| window != DRAG_PLACEHOLDER_HWND)
                        .count()
                })
                .unwrap_or(0);
            // Snapshot of the target column's current occupants (minus the
            // dragged window and placeholder), so a later drop can re-resolve
            // this column by surviving membership if a peer Hidden/Destroyed
            // event shifts or removes columns before the drop lands.
            let target_peers: Vec<u64> = target_col_obj
                .map(|column| {
                    column
                        .windows()
                        .iter()
                        .copied()
                        .filter(|&window| window != hwnd && window != DRAG_PLACEHOLDER_HWND)
                        .collect()
                })
                .unwrap_or_default();

            let (col_rect, window_slot) = if is_new_column {
                (None, 0)
            } else {
                let n_total = if is_same_column {
                    n_existing
                } else {
                    n_existing + 1
                };
                if n_total == 0 {
                    self.reset_drag_preview_without_target(hwnd);
                    return;
                }
                let col_rect =
                    match compute_column_rect(workspace, viewport, target_row, live_target_col) {
                        Some(r) => r,
                        None => {
                            self.reset_drag_preview_without_target(hwnd);
                            return;
                        }
                    };
                let slot = if target_is_tabbed {
                    n_total.saturating_sub(1)
                } else {
                    compute_window_slot(&col_rect, n_total, cursor_y)
                };
                (Some(col_rect), slot)
            };
            let _ = strip_hit;

            let drop_target = DropTarget {
                monitor: target_monitor_id,
                target_row,
                insert_index: target_col,
                window_slot: if is_new_column {
                    None
                } else {
                    Some(window_slot)
                },
            };
            let (drop_target_unchanged, previous_mode) = self
                .drag_state
                .as_ref()
                .map(|drag| {
                    (
                        drag.last_drop_target == Some(drop_target),
                        drag.preview_mode,
                    )
                })
                .unwrap_or((false, DragPreviewMode::None));
            if let Some(drag) = self.drag_state.as_mut() {
                drag.current_row_index = target_row;
                drag.last_drop_target = Some(drop_target);
                drag.target_column_peers = target_peers;
            }

            let source_row = self.drag_state.as_ref().map(|d| d.source_row).unwrap_or(0);
            if !is_new_column
                && target_row == source_row
                && !is_same_column
                && !target_is_tabbed
                && self.drag_state.as_ref().is_some_and(|drag| drag.is_tiled)
            {
                if let Some(ref r) = col_rect {
                    if is_safe_drag_band(r, cursor_y) {
                        let mut snapshot = self.snapshot_layout();
                        if self.clear_drag_placeholder() {
                            snapshot.remove(&hwnd);
                            snapshot.remove(&DRAG_PLACEHOLDER_HWND);
                            self.start_layout_transition(snapshot);
                            if let Err(e) = self.apply_layout() {
                                warn!("Failed to restore layout from drag safe band: {}", e);
                            }
                        }
                        if let Some(drag) = self.drag_state.as_mut() {
                            drag.preview_mode = DragPreviewMode::SafeBand;
                        }
                        self.pending_drag_hint = Some(DragHintAction::Hide);
                        return;
                    }
                }
            }

            // Preserve the pre-clear layout if returning to the source column.
            let mut restoration_snapshot = is_same_column.then(|| self.snapshot_layout());
            if !self.clear_drag_placeholder() {
                restoration_snapshot = None;
            }
            if let Some(snapshot) = restoration_snapshot.as_mut() {
                snapshot.remove(&hwnd);
                snapshot.remove(&DRAG_PLACEHOLDER_HWND);
            }
            if drop_target_unchanged && previous_mode == DragPreviewMode::Body && !is_same_column {
                if let Some(ws) = self
                    .workspaces
                    .get_mut(&target_monitor_id)
                    .and_then(|v| v.get_mut(ws_idx))
                {
                    if is_new_column {
                        let source_col_width =
                            self.drag_state.as_ref().and_then(|d| d.source_column_width);
                        let source_manual_width = self
                            .drag_state
                            .as_ref()
                            .is_some_and(|drag| drag.source_manual_width);
                        let row_col_count = ws
                            .rows()
                            .get(target_row)
                            .map(|r| r.column_count())
                            .unwrap_or(0);
                        if row_col_count == 0 {
                            let _ = ws.insert_window_in_row_no_focus(
                                DRAG_PLACEHOLDER_HWND,
                                target_row,
                                source_col_width,
                            );
                        } else {
                            let _ = ws.insert_window_at_row_column_no_focus(
                                DRAG_PLACEHOLDER_HWND,
                                target_row,
                                source_col_width,
                                target_col,
                            );
                        }
                        restore_standalone_width_policy(
                            ws,
                            DRAG_PLACEHOLDER_HWND,
                            source_manual_width,
                        );
                    } else {
                        insert_preview_in_column(ws, target_row, target_col, window_slot);
                    }
                }
                return;
            }

            if let Some(drag) = self.drag_state.as_mut() {
                drag.preview_mode = if is_same_column {
                    DragPreviewMode::None
                } else {
                    DragPreviewMode::Body
                };
            }
            if is_same_column {
                self.merge_reorder_same_column(
                    hwnd,
                    target_monitor_id,
                    target_row,
                    target_col,
                    window_slot,
                    restoration_snapshot,
                );
            } else {
                // Different column: remove window from multi-window source so
                // remaining windows expand, then insert placeholder at target.
                let snapshot = self.snapshot_layout();
                self.remove_drag_window_from_source(hwnd, source_monitor, source_ws_idx);
                let Some(target_is_tabbed_final) = self.insert_drag_placeholder_at_target(
                    target_row,
                    target_col,
                    window_slot,
                    is_new_column,
                    target_monitor_id,
                ) else {
                    return;
                };
                // Skip the live-preview transition for Tabbed targets.
                // Tabbed columns hide non-active tabs off-screen, so the
                // placeholder doesn't introduce a visible gap to animate.
                if !target_is_tabbed_final {
                    self.start_layout_transition(snapshot);
                }
                if let Err(e) = self.apply_layout() {
                    warn!("Failed to apply layout during live drag preview: {}", e);
                }
            }
            // Show ghost at the target slot position (recompute from updated layout).
            self.show_merge_drop_ghost(
                hwnd,
                is_same_column,
                is_new_column,
                target_monitor_id,
                viewport,
            );
        }
    }

    /// Show the column-reorder ghost at the insertion edge on a non-source monitor.
    fn shift_drag_cross_monitor_hint(
        &mut self,
        cursor_x: i32,
        cursor_y: i32,
        target_monitor_id: MonitorId,
    ) {
        // Show ghost at the edge of the target monitor.
        if !self.monitors.contains_key(&target_monitor_id) {
            return;
        }
        let viewport = self.layout_viewport(target_monitor_id);
        let ws_idx = self.active_workspace_idx(target_monitor_id);
        let Some(workspace) = self
            .workspaces
            .get(&target_monitor_id)
            .and_then(|v| v.get(ws_idx))
        else {
            return;
        };
        let target_row = target_row_for_cursor(workspace, viewport, cursor_y);
        let column_bounds = column_bounds_from_placements_for_row(workspace, viewport, target_row);
        let insert_index = compute_insertion_index(&column_bounds, cursor_x);
        let drop_target = DropTarget {
            monitor: target_monitor_id,
            target_row,
            insert_index,
            window_slot: None,
        };
        if let Some(ref mut drag) = self.drag_state {
            if drag.last_drop_target == Some(drop_target) {
                return;
            }
            drag.last_drop_target = Some(drop_target);
        }
        let gap = workspace.gap();
        let hint_x = if column_bounds.is_empty() {
            viewport.x + gap
        } else {
            compute_insertion_hint_x(&column_bounds, insert_index, gap)
        };
        let row_rect = workspace
            .row_rects(viewport)
            .get(target_row)
            .copied()
            .unwrap_or(viewport);
        self.pending_drag_hint = Some(DragHintAction::ShowGhost {
            rect: Rect::new(hint_x - 2, row_rect.y, 4, row_rect.height),
        });
    }

    fn start_reorder_transition(
        &mut self,
        snapshot: std::collections::HashMap<u64, Rect>,
        highlight_start: Option<Rect>,
    ) {
        if self.start_layout_transition_without_ghosts(snapshot) {
            if let Some(ref mut transition) = self.layout_transition {
                transition.reorder_highlight_start = highlight_start;
            }
        }
    }

    /// Live-reorder the dragged column on the source monitor and show its ghost.
    #[allow(clippy::too_many_arguments)]
    fn shift_drag_reorder_hint(
        &mut self,
        cursor_x: i32,
        source_monitor: MonitorId,
        source_ws_idx: usize,
        source_row: usize,
        current_col: usize,
        restoration_snapshot: Option<std::collections::HashMap<u64, Rect>>,
        reorder_highlight_start: Option<Rect>,
    ) {
        if !self.monitors.contains_key(&source_monitor) {
            return;
        }
        let viewport = self.layout_viewport(source_monitor);
        let target_idx = {
            let Some(workspace) = self
                .workspaces
                .get(&source_monitor)
                .and_then(|v| v.get(source_ws_idx))
            else {
                return;
            };
            let column_bounds =
                column_bounds_from_placements_for_row(workspace, viewport, source_row);
            compute_target_column_index(&column_bounds, cursor_x)
        };
        let Some(target_idx) = target_idx else {
            // Cursor is in the gap between columns — keep current position.
            // Still show the ghost at the current column.
            if let Some(snapshot) = restoration_snapshot {
                self.start_reorder_transition(snapshot, reorder_highlight_start);
                if let Err(e) = self.apply_layout() {
                    warn!("Failed to restore layout before reorder drag: {}", e);
                }
            }
            if let Some(rect) = self.compute_live_reorder_column_rect(
                source_monitor,
                source_ws_idx,
                source_row,
                current_col,
            ) {
                if let Some(ref mut drag) = self.drag_state {
                    drag.reorder_highlight_active = true;
                }
                self.pending_drag_hint = Some(DragHintAction::ShowGhost { rect });
            }
            return;
        };

        if target_idx != current_col {
            debug!(
                "Live drag reorder: row {} column {} → {} on monitor {}",
                source_row, current_col, target_idx, source_monitor
            );
            let snapshot = restoration_snapshot.unwrap_or_else(|| self.snapshot_layout());
            if let Some(workspace) = self
                .workspaces
                .get_mut(&source_monitor)
                .and_then(|v| v.get_mut(source_ws_idx))
            {
                workspace.reorder_column_in_row(source_row, current_col, target_idx);
            }
            if let Some(ref mut drag) = self.drag_state {
                drag.current_column_index = target_idx;
            }
            self.start_reorder_transition(snapshot, reorder_highlight_start);
            if let Err(e) = self.apply_layout() {
                warn!("Failed to apply layout during live drag reorder: {}", e);
            }
        } else if let Some(snapshot) = restoration_snapshot {
            self.start_reorder_transition(snapshot, reorder_highlight_start);
            if let Err(e) = self.apply_layout() {
                warn!("Failed to restore layout before reorder drag: {}", e);
            }
        }

        // Show ghost at the dragged column's new position.
        let new_col_idx = match self.drag_state {
            Some(ref d) => d.current_column_index,
            None => return,
        };
        if let Some(rect) = self.compute_live_reorder_column_rect(
            source_monitor,
            source_ws_idx,
            source_row,
            new_col_idx,
        ) {
            if let Some(ref mut drag) = self.drag_state {
                drag.reorder_highlight_active = true;
            }
            self.pending_drag_hint = Some(DragHintAction::ShowGhost { rect });
        }
    }

    fn compute_live_reorder_column_rect(
        &self,
        monitor_id: MonitorId,
        workspace_idx: usize,
        row_index: usize,
        column_index: usize,
    ) -> Option<Rect> {
        if !self.monitors.contains_key(&monitor_id)
            || workspace_idx != self.active_workspace_idx(monitor_id)
        {
            return None;
        }
        let viewport = self.layout_viewport(monitor_id);
        let workspace = self.workspaces.get(&monitor_id)?.get(workspace_idx)?;
        let mut placements = workspace.compute_placements_animated(viewport);
        if let Some(ref transition) = self.layout_transition {
            if let Some(start) = transition.reorder_highlight_start {
                let target = column_rect_from_placements(&placements, row_index, column_index)?;
                return Some(crate::transitions::interpolate_rect(
                    start,
                    target,
                    transition.eased_progress(),
                ));
            }
            Self::interpolate_existing_placements(transition, &mut placements);
        }
        column_rect_from_placements(&placements, row_index, column_index)
    }

    fn live_reorder_drag_column(&self) -> Option<usize> {
        let drag = self.drag_state.as_ref()?;
        let ws = self
            .workspaces
            .get(&drag.source_monitor)?
            .get(drag.source_workspace_idx)?;
        let (row, col, _) = ws.find_window_location_rc(drag.hwnd)?;
        (row == drag.source_row).then_some(col)
    }

    pub(crate) fn refresh_live_reorder_drag_hint(&mut self) {
        if self.paused {
            return;
        }
        let Some((source_monitor, source_workspace_idx, source_row)) =
            self.drag_state.as_ref().and_then(|drag| {
                (drag.is_tiled && !drag.drop_toggled && drag.reorder_highlight_active).then_some((
                    drag.source_monitor,
                    drag.source_workspace_idx,
                    drag.source_row,
                ))
            })
        else {
            return;
        };
        let Some(column_index) = self.live_reorder_drag_column() else {
            return;
        };
        if let Some(ref mut drag) = self.drag_state {
            drag.current_column_index = column_index;
        }
        if let Some(rect) = self.compute_live_reorder_column_rect(
            source_monitor,
            source_workspace_idx,
            source_row,
            column_index,
        ) {
            self.pending_drag_hint = Some(DragHintAction::ShowGhost { rect });
        }
    }

    /// Reorder the dragged window to the cursor's slot within its own column.
    fn merge_reorder_same_column(
        &mut self,
        hwnd: u64,
        target_monitor_id: MonitorId,
        target_row: usize,
        target_col: usize,
        window_slot: usize,
        restoration_snapshot: Option<std::collections::HashMap<u64, Rect>>,
    ) {
        let ws_idx = self.active_workspace_idx(target_monitor_id);
        let current_location = self
            .workspaces
            .get(&target_monitor_id)
            .and_then(|v| v.get(ws_idx))
            .and_then(|ws| ws.find_window_location_rc(hwnd));
        let needs_move = match current_location {
            Some((cur_row, cur_col, cur_win_idx)) => {
                cur_row != target_row || cur_col != target_col || cur_win_idx != window_slot
            }
            None => false,
        };
        if needs_move || restoration_snapshot.is_some() {
            let snapshot = restoration_snapshot.unwrap_or_else(|| self.snapshot_layout());
            let idx = self.active_workspace_idx(target_monitor_id);
            if needs_move {
                if let Some(ws) = self
                    .workspaces
                    .get_mut(&target_monitor_id)
                    .and_then(|v| v.get_mut(idx))
                {
                    let _ = ws.remove_window(hwnd);
                    let _ = ws.insert_window_in_row_column_at(
                        hwnd,
                        target_row,
                        target_col,
                        window_slot,
                    );
                }
            }
            self.start_layout_transition(snapshot);
            if let Err(e) = self.apply_layout() {
                warn!("Failed to apply layout during live drag reorder: {}", e);
            }
        }
    }

    /// Remove the dragged window from a multi-window source column (once per drag).
    fn remove_drag_window_from_source(
        &mut self,
        hwnd: u64,
        source_monitor: MonitorId,
        source_ws_idx: usize,
    ) {
        let already_removed = self
            .drag_state
            .as_ref()
            .is_some_and(|d| d.removed_from_source);
        if !already_removed {
            // Remove window from multi-window source columns so remaining
            // windows expand. Single-window columns keep the window to
            // preserve column space until drop.
            // Capture the window's *current* slot, not the drag-start one:
            // same-column reorders during this drag may have moved it, and
            // a later Shift restoration must reinsert at the latest slot.
            let removal = self
                .workspaces
                .get(&source_monitor)
                .and_then(|v| v.get(source_ws_idx))
                .and_then(|ws| {
                    let (row, col, slot) = ws.find_window_location_rc(hwnd)?;
                    let column = ws.rows().get(row)?.column(col)?;
                    (column.len() > 1).then(|| {
                        let peers: Vec<u64> = column
                            .windows()
                            .iter()
                            .copied()
                            .filter(|&window| window != hwnd)
                            .collect();
                        (row, col, slot, peers, column.clone())
                    })
                });
            if let Some((row, col, current_slot, peers, source_snapshot)) = removal {
                let fallback_tab = self
                    .workspaces
                    .get_mut(&source_monitor)
                    .and_then(|v| v.get_mut(source_ws_idx))
                    .and_then(|ws| {
                        let _ = ws.remove_window(hwnd);
                        active_column_tab(ws, row, col)
                    });
                if let Some(ref mut drag) = self.drag_state {
                    drag.source_fallback_tab = fallback_tab;
                    drag.removed_from_source = true;
                    drag.source_window_slot = current_slot;
                    drag.source_column_peers = peers;
                    drag.source_column_snapshot = Some(source_snapshot);
                    drag.source_maximized_column = None;
                    drag.source_left_neighbor = None;
                }
            }
        }
    }

    /// Insert the drag placeholder at the target column; returns whether the target is tabbed, or `None` to abort the hint.
    fn insert_drag_placeholder_at_target(
        &mut self,
        target_row: usize,
        target_col: usize,
        window_slot: usize,
        is_new_column: bool,
        target_monitor_id: MonitorId,
    ) -> Option<bool> {
        let tgt_idx = self.active_workspace_idx(target_monitor_id);
        let ws = self
            .workspaces
            .get_mut(&target_monitor_id)
            .and_then(|v| v.get_mut(tgt_idx))?;
        let target_is_tabbed_final = {
            let source_col_width = self.drag_state.as_ref().and_then(|d| d.source_column_width);
            let source_manual_width = self
                .drag_state
                .as_ref()
                .is_some_and(|drag| drag.source_manual_width);
            let row_col_count = ws
                .rows()
                .get(target_row)
                .map(|r| r.column_count())
                .unwrap_or(0);
            let target_is_tabbed = if is_new_column {
                if row_col_count == 0 {
                    let _ = ws.insert_window_in_row_no_focus(
                        DRAG_PLACEHOLDER_HWND,
                        target_row,
                        source_col_width,
                    );
                } else {
                    let _ = ws.insert_window_at_row_column_no_focus(
                        DRAG_PLACEHOLDER_HWND,
                        target_row,
                        source_col_width,
                        target_col,
                    );
                }
                false
            } else {
                let it = target_col < row_col_count
                    && ws
                        .rows()
                        .get(target_row)
                        .and_then(|r| r.column(target_col))
                        .is_some_and(|c| c.is_tabbed());
                if target_col < row_col_count {
                    insert_preview_in_column(ws, target_row, target_col, window_slot);
                } else {
                    let _ = ws.insert_window_in_row_no_focus(
                        DRAG_PLACEHOLDER_HWND,
                        target_row,
                        source_col_width,
                    );
                }
                it
            };
            restore_standalone_width_policy(ws, DRAG_PLACEHOLDER_HWND, source_manual_width);
            target_is_tabbed
        };
        Some(target_is_tabbed_final)
    }

    fn merge_drop_ghost_action(
        workspace: &Workspace,
        viewport: Rect,
        ghost_id: u64,
        is_new_column: bool,
    ) -> Option<DragHintAction> {
        let (ghost_row, ghost_col, _) = workspace.find_window_location_rc(ghost_id)?;
        if let Some(ghost_col_rect) = compute_column_rect(workspace, viewport, ghost_row, ghost_col)
        {
            let ghost_col_is_tabbed = workspace
                .rows()
                .get(ghost_row)
                .and_then(|r| r.column(ghost_col))
                .is_some_and(|c| c.is_tabbed());
            let ghost = if ghost_col_is_tabbed {
                // Tabbed targets drop-as-tab (Chrome semantics —
                // always append rightmost), so the ghost should
                // communicate "this whole column is the target,"
                // not "this specific Y-slot." A slot-sized ghost
                // reads as vertical-stack semantics and misleads
                // the user about where the window will actually
                // land.
                ghost_col_rect
            } else {
                let Some(placement) = workspace
                    .compute_placements_animated(viewport)
                    .into_iter()
                    .find(|p| p.window_id == ghost_id && p.visibility == Visibility::Visible)
                else {
                    return Some(DragHintAction::Hide);
                };
                placement.rect
            };
            Some(DragHintAction::ShowGhost { rect: ghost })
        } else if is_new_column {
            let row_rect = workspace
                .row_rects(viewport)
                .get(ghost_row)
                .copied()
                .unwrap_or(viewport);
            let width = row_rect.width.clamp(0, 4);
            if width > 0 && row_rect.height > 0 {
                let bounds = column_bounds_from_placements_for_row(workspace, viewport, ghost_row);
                let hint_x = if bounds.is_empty() {
                    row_rect.x + workspace.gap()
                } else {
                    compute_insertion_hint_x(&bounds, ghost_col, workspace.gap())
                };
                let x = (hint_x - width / 2).clamp(row_rect.x, row_rect.x + row_rect.width - width);
                Some(DragHintAction::ShowGhost {
                    rect: Rect::new(x, row_rect.y, width, row_rect.height),
                })
            } else {
                None
            }
        } else {
            None
        }
    }

    /// Show the drop ghost at the dragged window's (or placeholder's) slot in the target column.
    fn show_merge_drop_ghost(
        &mut self,
        hwnd: u64,
        is_same_column: bool,
        is_new_column: bool,
        target_monitor_id: MonitorId,
        viewport: Rect,
    ) {
        let ws_idx = self.active_workspace_idx(target_monitor_id);
        let Some(workspace) = self
            .workspaces
            .get(&target_monitor_id)
            .and_then(|v| v.get(ws_idx))
        else {
            return;
        };

        // For cross-column, ghost at the placeholder position; for same-column, at the window.
        let ghost_id = if is_same_column {
            hwnd
        } else {
            DRAG_PLACEHOLDER_HWND
        };
        if let Some(action) =
            Self::merge_drop_ghost_action(workspace, viewport, ghost_id, is_new_column)
        {
            self.pending_drag_hint = Some(action);
        }
    }

    /// Execute window merge: extract the dragged window from its column and
    /// insert it at the target slot in the target column.
    pub(crate) fn execute_window_merge(
        &mut self,
        hwnd: u64,
        drag: &DragState,
        target_monitor: MonitorId,
        win_rect: &Rect,
        cursor: Option<(i32, i32)>,
    ) {
        let source_monitor = drag.source_monitor;

        // Find target column and slot from cursor position.
        if !self.monitors.contains_key(&target_monitor) {
            self.abandon_tiled_drop(drag);
            return;
        }
        let target_viewport = self.layout_viewport(target_monitor);

        // A SafeBand (no-placeholder) drop never touched the live layout, so
        // this cached target may be stale if a peer Hidden/Destroyed event
        // shifted or removed columns since the hint was computed. Re-resolve
        // it by surviving column membership rather than trusting the cached
        // numeric index verbatim; fall through to a fresh cursor-based
        // recompute if the target identity no longer exists anywhere.
        let cached_target = drag
            .last_drop_target
            .filter(|target| target.monitor == target_monitor);
        let resolved_from_cache = cached_target.and_then(|target| {
            let ws_idx = self.active_workspace_idx(target_monitor);
            let workspace = self
                .workspaces
                .get(&target_monitor)
                .and_then(|v| v.get(ws_idx))?;
            match target.window_slot {
                Some(cached_slot) => {
                    let cached_col_intact = workspace
                        .rows()
                        .get(target.target_row)
                        .and_then(|r| r.column(target.insert_index))
                        .is_some_and(|c| {
                            drag.target_column_peers
                                .iter()
                                .any(|&peer| c.contains(peer))
                        });
                    let resolved_col = if cached_col_intact {
                        Some((target.target_row, target.insert_index))
                    } else {
                        drag.target_column_peers.iter().find_map(|&peer| {
                            workspace
                                .find_window_location_rc(peer)
                                .map(|(r, col, _)| (r, col))
                        })
                    };
                    resolved_col.map(|(r, col)| {
                        let len = workspace
                            .rows()
                            .get(r)
                            .and_then(|row| row.column(col))
                            .map(|c| c.len())
                            .unwrap_or(0);
                        (r, col, cached_slot.min(len), false)
                    })
                }
                None => Some((target.target_row, target.insert_index, 0, true)),
            }
        });

        let (target_row_idx, target_col_idx, window_slot, is_new_column) = if let Some(target) =
            resolved_from_cache
        {
            target
        } else {
            let ws_idx = self.active_workspace_idx(target_monitor);
            let Some(workspace) = self
                .workspaces
                .get(&target_monitor)
                .and_then(|v| v.get(ws_idx))
            else {
                self.abandon_tiled_drop(drag);
                return;
            };
            let (cursor_x, cursor_y) = cursor.unwrap_or_else(|| drag_cursor_position(win_rect));
            let target_row = target_row_for_cursor(workspace, target_viewport, cursor_y);
            let column_bounds =
                column_bounds_from_placements_for_row(workspace, target_viewport, target_row);

            // If the drop lands on a visible tab strip, route to that
            // tab's slot in the strip's owning column — overrides the
            // column-based hit test below.
            let strip_hit = self
                .tab_strip_overlays
                .values()
                .find_map(|s| s.hit_test_screen(cursor_x, cursor_y));
            if let Some(hit) = strip_hit {
                (target_row, hit.column_idx, hit.tab_idx, false)
            } else {
                match compute_target_column_index(&column_bounds, cursor_x) {
                    Some(col_idx) => {
                        let target_col_obj = workspace
                            .rows()
                            .get(target_row)
                            .and_then(|r| r.column(col_idx));
                        let is_same_col = target_col_obj.is_some_and(|c| c.contains(hwnd));
                        let n_existing = target_col_obj.map(|c| c.len()).unwrap_or(0);
                        let n_total = if is_same_col {
                            n_existing
                        } else {
                            n_existing + 1
                        };
                        let col_rect =
                            compute_column_rect(workspace, target_viewport, target_row, col_idx);
                        let slot = match col_rect {
                            Some(ref r) if n_total > 0 => compute_window_slot(r, n_total, cursor_y),
                            _ => 0,
                        };
                        (target_row, col_idx, slot, false)
                    }
                    None => {
                        let source_row = drag.source_row;
                        if target_row != source_row
                            || target_monitor != source_monitor
                            || column_bounds.is_empty()
                        {
                            let insert_col = compute_insertion_index(&column_bounds, cursor_x);
                            (target_row, insert_col, 0, true)
                        } else {
                            self.abandon_tiled_drop(drag);
                            return;
                        }
                    }
                }
            }
        };

        // Check if window was already removed from source during live drag preview.
        let already_removed = drag.removed_from_source;

        // Find source column info before removal.
        let src_ws_idx = drag.source_workspace_idx;
        let src_col_info = if !already_removed && target_monitor == source_monitor {
            self.workspaces
                .get(&source_monitor)
                .and_then(|v| v.get(src_ws_idx))
                .and_then(|ws| ws.find_window_location_rc(hwnd))
                .map(|(src_row, col_idx, _)| {
                    let col_len = self
                        .workspaces
                        .get(&source_monitor)
                        .and_then(|v| v.get(src_ws_idx))
                        .and_then(|ws| ws.rows().get(src_row))
                        .and_then(|r| r.column(col_idx))
                        .map(|c| c.len())
                        .unwrap_or(0);
                    (src_row, col_idx, col_len)
                })
        } else {
            None
        };

        // Single-window column dropped onto itself → snap back, nothing to merge.
        if let Some((src_row, src_col, src_len)) = src_col_info {
            if !is_new_column
                && target_row_idx == src_row
                && target_col_idx == src_col
                && src_len == 1
            {
                self.abandon_tiled_drop(drag);
                return;
            }
        }

        // Verify target workspace exists before mutating source.
        let tgt_check_idx = self.active_workspace_idx(target_monitor);
        if self
            .workspaces
            .get(&target_monitor)
            .and_then(|v| v.get(tgt_check_idx))
            .is_none()
        {
            self.abandon_tiled_drop(drag);
            return;
        }

        // Snapshot AFTER all early returns, right before structural changes.
        let snapshot = self.snapshot_layout();

        // Remove the window from its source column (skip if already removed during drag).
        if !already_removed {
            if let Some(workspace) = self
                .workspaces
                .get_mut(&source_monitor)
                .and_then(|v| v.get_mut(src_ws_idx))
            {
                if let Err(e) = workspace.remove_window(hwnd) {
                    warn!("Failed to remove window {} for merge: {}", hwnd, e);
                    self.abandon_tiled_drop(drag);
                    return;
                }
                self.reconcile_drag_source_scroll(
                    source_monitor,
                    src_ws_idx,
                    target_monitor,
                    tgt_check_idx,
                );
            }
        }

        // Adjust target column index if removing from the same monitor shifted indices.
        // If the source column was before the target and was fully removed (single window),
        // all subsequent columns shifted left by 1.
        let effective_target_col = if let Some((src_row, src_col, src_len)) = src_col_info {
            if src_row == target_row_idx && src_len == 1 && src_col < target_col_idx {
                target_col_idx.saturating_sub(1)
            } else {
                target_col_idx
            }
        } else {
            target_col_idx
        };

        // Add window to the target column at the computed slot.
        let tgt_mut_idx = self.active_workspace_idx(target_monitor);
        let live_peers = self.live_drag_source_peers(drag);
        if let Some(workspace) = self
            .workspaces
            .get_mut(&target_monitor)
            .and_then(|v| v.get_mut(tgt_mut_idx))
        {
            let source_col_width = drag.source_column_width;
            let peer_weights = source_peer_weights(workspace, &live_peers);
            let row_col_count = workspace
                .rows()
                .get(target_row_idx)
                .map(|r| r.column_count())
                .unwrap_or(0);
            if is_new_column || row_col_count == 0 {
                if row_col_count == 0 {
                    let _ = workspace.insert_window_in_row(hwnd, target_row_idx, source_col_width);
                } else {
                    let _ = workspace.insert_window_at_row_column(
                        hwnd,
                        target_row_idx,
                        source_col_width,
                        effective_target_col,
                    );
                }
            } else {
                // Chrome semantics: drops into a Tabbed column always
                // append at the rightmost position, even when the drop
                // lands on a specific tab in the strip. Override the
                // cursor-derived slot here so the strip-hit branch above
                // (which returns `hit.tab_idx`) doesn't place new tabs
                // at the leftmost slot.
                let target_is_tabbed = workspace
                    .rows()
                    .get(target_row_idx)
                    .and_then(|r| r.column(effective_target_col))
                    .is_some_and(|c| c.is_tabbed());
                let effective_slot = if target_is_tabbed {
                    workspace
                        .rows()
                        .get(target_row_idx)
                        .and_then(|r| r.column(effective_target_col))
                        .map(|c| c.len())
                        .unwrap_or(window_slot)
                } else {
                    window_slot
                };
                if let Err(e) = workspace.insert_window_in_row_column_at(
                    hwnd,
                    target_row_idx,
                    effective_target_col,
                    effective_slot,
                ) {
                    warn!(
                        "Failed to merge window {} into row {} column {} at slot {}: {}",
                        hwnd, target_row_idx, effective_target_col, effective_slot, e
                    );
                    let _ = workspace.insert_window_in_row(hwnd, target_row_idx, source_col_width);
                }
            }
            restore_standalone_width_policy(workspace, hwnd, drag.source_manual_width);
            if already_removed && target_monitor == source_monitor && tgt_mut_idx == src_ws_idx {
                restore_returned_source_weights(workspace, drag, hwnd, &live_peers, &peer_weights);
            }
            // Drop activates the inserted window in both Vertical and
            // Tabbed targets — matches the Chrome-tab mental model
            // ("I just dropped this here, of course I want to see it").
            // `focus_window` follows the hwnd and
            // `sync_active_tab_to_focus` promotes it to the active tab
            // in Tabbed columns.
            if let Err(e) = workspace.focus_window(hwnd) {
                debug!("Failed to focus merged window {}: {}", hwnd, e);
            }
            if target_monitor == source_monitor
                && tgt_mut_idx == src_ws_idx
                && workspace
                    .find_window_location_rc(hwnd)
                    .is_some_and(|(row, _, _)| {
                        row != src_col_info.map_or(drag.source_row, |(source_row, _, _)| source_row)
                    })
            {
                workspace.reconcile_scroll_bounds(target_viewport.width);
            }
            workspace.ensure_focused_visible_animated(target_viewport.width);
        }

        if target_monitor != source_monitor
            && self.workspaces[&target_monitor][tgt_mut_idx].contains_window(hwnd)
        {
            self.forget_stashed_windows(&[hwnd]);
        }
        self.focused_monitor = target_monitor;
        info!(
            "Window merge: {} into column {} slot {} on monitor {}",
            hwnd, effective_target_col, window_slot, target_monitor
        );

        self.start_layout_transition(snapshot);
        if let Err(e) = self.apply_layout() {
            warn!("Failed to apply layout after window merge: {}", e);
        }
        self.sync_foreground_window();
    }

    /// Finalize a default drag-drop by swapping the placeholder with the real window.
    /// Avoids a redundant transition since windows are already at their final positions
    /// from the live preview during drag.
    ///
    /// Known visual limitation: when a single-window source column gets
    /// emptied by the drop, every column to its right shifts left to fill
    /// the gap — including a Tabbed destination column, which reads as the
    /// tabbed column "sliding" into its new x. There's no transition to
    /// suppress; the column simply arrives at a different `x` because there's
    /// one fewer column before it. Consistent with Vertical→Vertical resize,
    /// just more noticeable when the destination strip moves with the column.
    pub(crate) fn finalize_drag_merge(
        &mut self,
        hwnd: u64,
        drag: &DragState,
        target_monitor: MonitorId,
        win_rect: &Rect,
        cursor: Option<(i32, i32)>,
    ) {
        use crate::state::DRAG_PLACEHOLDER_HWND;
        let source_monitor = drag.source_monitor;

        // Find where the placeholder is (this is where the real window should go).
        let tgt_idx = self.active_workspace_idx(target_monitor);
        let placeholder_location = self
            .workspaces
            .get(&target_monitor)
            .and_then(|v| v.get(tgt_idx))
            .and_then(|ws| ws.find_window_location_rc(DRAG_PLACEHOLDER_HWND));

        if let Some((ph_row, ph_col, ph_slot)) = placeholder_location {
            // Check if placeholder was inside an existing multi-window column or was its own column.
            let was_in_existing_column = self
                .workspaces
                .get(&target_monitor)
                .and_then(|v| v.get(tgt_idx))
                .and_then(|ws| ws.rows().get(ph_row))
                .and_then(|r| r.column(ph_col))
                .is_some_and(|c| c.len() > 1);

            // Capture source column info BEFORE any removals.
            let src_ws_idx = drag.source_workspace_idx;
            let src_info = if !drag.removed_from_source && target_monitor == source_monitor {
                self.workspaces
                    .get(&source_monitor)
                    .and_then(|v| v.get(src_ws_idx))
                    .and_then(|ws| ws.find_window_location_rc(hwnd))
                    .map(|(src_row, col, _)| {
                        let len = self
                            .workspaces
                            .get(&source_monitor)
                            .and_then(|v| v.get(src_ws_idx))
                            .and_then(|ws| ws.rows().get(src_row))
                            .and_then(|r| r.column(col))
                            .map(|c| c.len())
                            .unwrap_or(0);
                        (src_row, col, len)
                    })
            } else {
                None
            };

            // Remove placeholder.
            if let Some(ws) = self
                .workspaces
                .get_mut(&target_monitor)
                .and_then(|v| v.get_mut(tgt_idx))
            {
                let _ = ws.remove_window(DRAG_PLACEHOLDER_HWND);
            }

            // Remove real window from source (if not already removed during drag).
            if !drag.removed_from_source {
                if let Some(ws) = self
                    .workspaces
                    .get_mut(&source_monitor)
                    .and_then(|v| v.get_mut(src_ws_idx))
                {
                    if ws.remove_window(hwnd).is_ok() {
                        self.reconcile_drag_source_scroll(
                            source_monitor,
                            src_ws_idx,
                            target_monitor,
                            tgt_idx,
                        );
                    }
                }
            }

            // Adjust column index if source column was removed and was in the same row before placeholder.
            let adj_col = if let Some((src_row, src_col, src_len)) = src_info {
                if src_row == ph_row && src_len == 1 && src_col < ph_col {
                    ph_col.saturating_sub(1)
                } else {
                    ph_col
                }
            } else {
                ph_col
            };

            // Insert real window at the placeholder's former position.
            let live_peers = self.live_drag_source_peers(drag);
            if let Some(ws) = self
                .workspaces
                .get_mut(&target_monitor)
                .and_then(|v| v.get_mut(tgt_idx))
            {
                let source_col_width = drag.source_column_width;
                let peer_weights = source_peer_weights(ws, &live_peers);
                let row_col_count = ws.rows().get(ph_row).map(|r| r.column_count()).unwrap_or(0);
                if !was_in_existing_column || row_col_count == 0 {
                    if row_col_count == 0 {
                        let _ = ws.insert_window_in_row(hwnd, ph_row, source_col_width);
                    } else {
                        let _ =
                            ws.insert_window_at_row_column(hwnd, ph_row, source_col_width, adj_col);
                    }
                } else {
                    // Chrome semantics: Tabbed drops always append to
                    // the rightmost position. The placeholder slot
                    // reflects where live-preview anchored it, which can
                    // be wrong if the cursor wiggled across columns
                    // during the drag — force the end here so the user
                    // sees the new tab where they expect it.
                    let target_is_tabbed = ws
                        .rows()
                        .get(ph_row)
                        .and_then(|r| r.column(adj_col))
                        .is_some_and(|c| c.is_tabbed());
                    let effective_slot = if target_is_tabbed {
                        ws.rows()
                            .get(ph_row)
                            .and_then(|r| r.column(adj_col))
                            .map(|c| c.len())
                            .unwrap_or(ph_slot)
                    } else {
                        ph_slot
                    };
                    if let Err(e) =
                        ws.insert_window_in_row_column_at(hwnd, ph_row, adj_col, effective_slot)
                    {
                        warn!(
                            "Failed to place window {} at row {} col {} slot {}: {}",
                            hwnd, ph_row, adj_col, effective_slot, e
                        );
                        let _ = ws.insert_window_in_row(hwnd, ph_row, source_col_width);
                    }
                }
                restore_standalone_width_policy(ws, hwnd, drag.source_manual_width);
                if drag.removed_from_source
                    && target_monitor == source_monitor
                    && tgt_idx == src_ws_idx
                {
                    restore_returned_source_weights(ws, drag, hwnd, &live_peers, &peer_weights);
                }
                // Drop activates the inserted window for both Vertical
                // and Tabbed targets — Chrome-tab semantics. Mirrors
                // `execute_window_merge`.
                if let Err(e) = ws.focus_window(hwnd) {
                    debug!("Failed to focus merged window {}: {}", hwnd, e);
                }
                let vw = self
                    .monitors
                    .get(&target_monitor)
                    .map(|m| m.work_area.width)
                    .unwrap_or(FALLBACK_VIEWPORT_WIDTH);
                if target_monitor == source_monitor
                    && tgt_idx == src_ws_idx
                    && ws.find_window_location_rc(hwnd).is_some_and(|(row, _, _)| {
                        row != src_info.map_or(drag.source_row, |(source_row, _, _)| source_row)
                    })
                {
                    ws.reconcile_scroll_bounds(vw);
                }
                ws.ensure_focused_visible_animated(vw);
            }

            if target_monitor != source_monitor
                && self.workspaces[&target_monitor][tgt_idx].contains_window(hwnd)
            {
                self.forget_stashed_windows(&[hwnd]);
            }
            self.focused_monitor = target_monitor;

            // Clear any in-progress transition so windows stay at their current positions.
            self.abort_active_ghost_transition();
            self.abort_layout_transition();
            // Evict the dragged hwnd from last_placed_layout_rects: when the
            // user drops it back in its original column, the layout is
            // unchanged and apply_layout's fast-path would skip repositioning,
            // leaving the window where the user dropped it instead of
            // snapping it back to its layout slot.
            self.last_placed_layout_rects.remove(&hwnd);
            if let Err(e) = self.apply_layout() {
                warn!("Failed to apply layout after drag merge: {}", e);
            }
            self.sync_foreground_window();
        } else {
            // No placeholder found — fall back to full merge (cross-monitor or edge case).
            self.clear_drag_placeholder();
            self.execute_window_merge(hwnd, drag, target_monitor, win_rect, cursor);
        }
    }

    /// Move a column to a different monitor after cross-monitor drag-drop.
    pub(crate) fn execute_cross_monitor_drag(
        &mut self,
        hwnd: u64,
        drag: &DragState,
        target_monitor: MonitorId,
        target_row: usize,
        win_rect: &Rect,
    ) {
        let source_monitor = drag.source_monitor;
        let snapshot = self.snapshot_layout();

        // Use the workspace index from drag start — it's stable even if
        // active workspace changed during drag.
        let src_idx = drag.source_workspace_idx;
        let (src_row, col_idx) = match self
            .workspaces
            .get(&source_monitor)
            .and_then(|v| v.get(src_idx))
            .and_then(|ws| ws.find_window_location_rc(hwnd))
            .map(|(row, col, _)| (row, col))
        {
            Some(loc) => loc,
            None => {
                self.snap_back_tiled(source_monitor, drag.source_workspace_idx);
                return;
            }
        };

        // Compute target insertion index.
        if !self.monitors.contains_key(&target_monitor) {
            self.snap_back_tiled(source_monitor, drag.source_workspace_idx);
            return;
        }
        let target_viewport = self.layout_viewport(target_monitor);

        let tgt_idx = self.active_workspace_idx(target_monitor);
        let win_center_x = win_rect.x + win_rect.width / 2;

        let (target_row, insert_idx) = match self
            .workspaces
            .get(&target_monitor)
            .and_then(|v| v.get(tgt_idx))
        {
            Some(ws) => {
                let target_row = target_row.min(ws.row_count().saturating_sub(1));
                let target_bounds =
                    column_bounds_from_placements_for_row(ws, target_viewport, target_row);
                let insert_idx = compute_insertion_index(&target_bounds, win_center_x);
                (target_row, insert_idx)
            }
            None => {
                self.snap_back_tiled(source_monitor, drag.source_workspace_idx);
                return;
            }
        };

        // Collect minimized window IDs before removal (remove_column clears them
        // from the source workspace's minimized set).
        let minimized_in_col: Vec<u64> = self
            .workspaces
            .get(&source_monitor)
            .and_then(|v| v.get(src_idx))
            .map(|ws| {
                ws.columns_for_row(src_row)
                    .get(col_idx)
                    .map(|col| {
                        col.windows()
                            .iter()
                            .copied()
                            .filter(|wid| ws.is_minimized(*wid))
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();

        // Verify target workspace exists before mutating source.
        let tgt_idx = self.active_workspace_idx(target_monitor);
        if self
            .workspaces
            .get(&target_monitor)
            .and_then(|v| v.get(tgt_idx))
            .is_none()
        {
            self.snap_back_tiled(source_monitor, drag.source_workspace_idx);
            return;
        }

        // Remove column from source workspace.
        let column = match self
            .workspaces
            .get_mut(&source_monitor)
            .and_then(|v| v.get_mut(src_idx))
            .and_then(|ws| {
                if (source_monitor, src_idx) == (target_monitor, tgt_idx) {
                    ws.restore_column_width_for_move(src_row, col_idx);
                    ws.remove_column_in_row(src_row, col_idx)
                } else {
                    ws.remove_column_for_transfer(src_row, col_idx)
                }
            }) {
            Some(col) => col,
            None => {
                self.snap_back_tiled(source_monitor, drag.source_workspace_idx);
                return;
            }
        };

        let moved_windows = column.windows().to_vec();
        self.reconcile_drag_source_scroll(source_monitor, src_idx, target_monitor, tgt_idx);

        debug!(
            "Cross-monitor drag: column with {} window(s) from monitor {} (row {}) → monitor {} (row {}) at index {}",
            column.len(),
            source_monitor,
            src_row,
            target_monitor,
            target_row,
            insert_idx
        );

        // Insert into target workspace and restore minimized state.
        if let Some(target_ws) = self
            .workspaces
            .get_mut(&target_monitor)
            .and_then(|v| v.get_mut(tgt_idx))
        {
            target_ws.insert_column_at_row(column, target_row, insert_idx);
            for wid in &minimized_in_col {
                target_ws.mark_minimized(*wid);
            }
            if let Err(e) = target_ws.focus_window(hwnd) {
                debug!(
                    "Failed to focus moved window after cross-monitor drag: {}",
                    e
                );
            }
            if target_monitor == source_monitor && tgt_idx == src_idx && target_row != src_row {
                target_ws.reconcile_scroll_bounds(target_viewport.width);
            }
            target_ws.ensure_focused_visible_animated(target_viewport.width);
        }

        if source_monitor != target_monitor {
            self.forget_stashed_windows(&moved_windows);
        }
        self.focused_monitor = target_monitor;

        self.start_layout_transition(snapshot);
        if let Err(e) = self.apply_layout() {
            warn!("Failed to apply layout after cross-monitor drag: {}", e);
        }
        self.sync_foreground_window();
    }

    fn live_drag_source_peers(&self, drag: &DragState) -> Vec<u64> {
        drag.source_column_peers
            .iter()
            .copied()
            .filter(|&peer| {
                self.workspaces
                    .values()
                    .flatten()
                    .any(|ws| ws.contains_window(peer))
            })
            .collect()
    }

    fn reconcile_drag_source_scroll(
        &mut self,
        source_monitor: MonitorId,
        source_idx: usize,
        target_monitor: MonitorId,
        target_idx: usize,
    ) {
        if (source_monitor, source_idx) == (target_monitor, target_idx) {
            return;
        }
        let viewport_width = self.viewport_width_for(source_monitor);
        if let Some(workspace) = self
            .workspaces
            .get_mut(&source_monitor)
            .and_then(|workspaces| workspaces.get_mut(source_idx))
        {
            workspace.reconcile_scroll_bounds(viewport_width);
        }
    }

    /// Snap a tiled window back to its layout position with animation.
    /// Uses the given workspace index instead of `active_workspace_idx` so that
    /// snap-back targets the workspace where the drag originated.
    pub(crate) fn snap_back_tiled(&mut self, monitor_id: MonitorId, ws_idx: usize) {
        let snapshot = self.snapshot_layout();
        let viewport_width = self.viewport_width_for(monitor_id);
        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor_id)
            .and_then(|v| v.get_mut(ws_idx))
        {
            workspace.ensure_focused_visible_animated(viewport_width);
        }
        self.start_layout_transition(snapshot);
        if let Err(e) = self.apply_layout() {
            warn!("Failed to snap back layout after drag: {}", e);
        }
    }
}

fn insert_preview_in_column(
    ws: &mut leopardwm_core_layout::Workspace,
    row: usize,
    col: usize,
    slot: usize,
) {
    let Some(column) = ws.rows().get(row).and_then(|r| r.column(col)) else {
        return;
    };
    let mut weights = column.height_weights().to_vec();
    let count = column.len();
    if ws
        .insert_window_in_row_column_at_no_focus(DRAG_PLACEHOLDER_HWND, row, col, slot)
        .is_ok()
        && weights.len() == count
    {
        let share = 1.0 / (count + 1) as f64;
        for weight in &mut weights {
            *weight *= 1.0 - share;
        }
        weights.insert(slot.min(count), share);
        ws.column_mut_for_row(row, col)
            .unwrap()
            .set_height_weights(weights);
    }
}

fn source_peer_weights(ws: &Workspace, live_peers: &[u64]) -> Vec<(u64, f64)> {
    let Some((row, col, _)) = live_peers
        .iter()
        .find_map(|&id| ws.find_window_location_rc(id))
    else {
        return Vec::new();
    };
    let column = ws.column_for_row(row, col).unwrap();
    column
        .windows()
        .iter()
        .copied()
        .zip(column.height_weights().iter().copied())
        .collect()
}

fn restore_returned_source_weights(
    ws: &mut leopardwm_core_layout::Workspace,
    drag: &DragState,
    hwnd: u64,
    live_peers: &[u64],
    peer_weights: &[(u64, f64)],
) {
    let Some(snapshot) = &drag.source_column_snapshot else {
        return;
    };
    let Some((row, col, _)) = ws.find_window_location_rc(hwnd) else {
        return;
    };
    let column = ws.column_mut_for_row(row, col).unwrap();
    if live_peers.is_empty() || !live_peers.iter().all(|&peer| column.contains(peer)) {
        return;
    }
    let weights: Option<Vec<_>> = column
        .windows()
        .iter()
        .map(|id| {
            snapshot
                .windows()
                .iter()
                .position(|window| window == id)
                .and_then(|index| snapshot.height_weights().get(index).copied())
        })
        .collect();
    if let Some(weights) = weights {
        let current: Option<Vec<_>> = live_peers
            .iter()
            .map(|peer| {
                peer_weights
                    .iter()
                    .find(|(id, _)| id == peer)
                    .map(|(_, weight)| *weight)
            })
            .collect();
        let original: Vec<_> = live_peers
            .iter()
            .map(|peer| {
                let index = column.windows().iter().position(|id| id == peer).unwrap();
                weights[index]
            })
            .collect();
        if let Some(current) = current {
            let current_total: f64 = current.iter().sum();
            let original_total: f64 = original.iter().sum();
            if current_total > 0.0
                && original_total > 0.0
                && current
                    .iter()
                    .zip(&original)
                    .all(|(a, b)| (a / current_total - b / original_total).abs() < 1e-6)
            {
                column.set_height_weights(weights);
            } else {
                let share = 1.0 / column.len() as f64;
                let current: Option<Vec<_>> = column
                    .windows()
                    .iter()
                    .map(|id| {
                        if *id == hwnd {
                            Some(share)
                        } else {
                            peer_weights
                                .iter()
                                .find(|(peer, _)| peer == id)
                                .map(|(_, weight)| weight * (1.0 - share))
                        }
                    })
                    .collect();
                if let Some(current) = current {
                    column.set_height_weights(current);
                }
            }
        }
    }
}

fn active_column_tab(
    ws: &leopardwm_core_layout::Workspace,
    row: usize,
    column: usize,
) -> Option<u64> {
    let column = ws.rows().get(row)?.column(column)?;
    column.active_tab_idx().and_then(|idx| column.get(idx))
}

/// Screen-space boundary of a single column.
struct ColumnBound {
    column_index: usize,
    screen_left: i32,
    screen_right: i32,
}

/// Find target row index for a given cursor Y coordinate.
pub(crate) fn target_row_for_cursor(
    workspace: &leopardwm_core_layout::Workspace,
    viewport: Rect,
    cursor_y: i32,
) -> usize {
    let row_rects = workspace.row_rects(viewport);
    if row_rects.is_empty() {
        return 0;
    }
    let last_idx = row_rects.len() - 1;
    for (i, r) in row_rects.iter().enumerate() {
        if i == last_idx {
            return i;
        }
        let next_y = row_rects[i + 1].y;
        let midpoint = (r.y + r.height + next_y) / 2;
        if cursor_y < midpoint {
            return i;
        }
    }
    last_idx
}

/// Derive column screen boundaries from animated placements for a given row.
///
/// Tabbed columns emit off-screen placements for inactive tabs (positioned
/// at `viewport.x - viewport.width`, size 0×0). Those must be excluded
/// from the bounds aggregation: including them would stretch the column's
/// reported `screen_left` to a huge negative number, and the "first
/// matching bound" pick in `compute_target_column_index` would then claim
/// any cursor to the left of the tabbed column as belonging to it.
fn column_bounds_from_placements_for_row(
    workspace: &leopardwm_core_layout::Workspace,
    viewport: Rect,
    row_index: usize,
) -> Vec<ColumnBound> {
    let placements = workspace.compute_placements_animated(viewport);
    // Group placements by column_index and compute left/right per column,
    // skipping off-screen (inactive-tab) placements.
    let mut map: std::collections::HashMap<usize, (i32, i32)> = std::collections::HashMap::new();
    for p in &placements {
        if p.row_index != row_index
            || !matches!(p.visibility, leopardwm_core_layout::Visibility::Visible)
        {
            continue;
        }
        let entry = map
            .entry(p.column_index)
            .or_insert((p.rect.x, p.rect.x + p.rect.width));
        entry.0 = entry.0.min(p.rect.x);
        entry.1 = entry.1.max(p.rect.x + p.rect.width);
    }
    let mut bounds: Vec<ColumnBound> = map
        .into_iter()
        .map(|(idx, (left, right))| ColumnBound {
            column_index: idx,
            screen_left: left,
            screen_right: right,
        })
        .collect();
    bounds.sort_by_key(|b| b.screen_left);
    bounds
}

/// Determine the insertion column index for a given screen X coordinate.
fn compute_insertion_index(bounds: &[ColumnBound], screen_x: i32) -> usize {
    if bounds.is_empty() {
        return 0;
    }
    for b in bounds {
        let midpoint = b.screen_left + (b.screen_right - b.screen_left) / 2;
        if screen_x < midpoint {
            return b.column_index;
        }
    }
    // Past the last column: insert at end.
    bounds.last().map(|b| b.column_index + 1).unwrap_or(0)
}

/// Compute the screen X coordinate for the vertical insertion indicator line.
fn compute_insertion_hint_x(bounds: &[ColumnBound], insert_index: usize, gap: i32) -> i32 {
    if bounds.is_empty() {
        return 0;
    }
    if insert_index == 0 {
        return bounds[0].screen_left - gap / 2;
    }
    // Find the bound right before the insertion point.
    let prev = bounds.iter().rev().find(|b| b.column_index < insert_index);
    let next = bounds.iter().find(|b| b.column_index >= insert_index);
    match (prev, next) {
        (Some(p), Some(n)) => (p.screen_right + n.screen_left) / 2,
        (Some(p), None) => p.screen_right + gap / 2,
        _ => bounds[0].screen_left - gap / 2,
    }
}

/// Find which column the cursor is directly over (not between columns).
fn compute_target_column_index(bounds: &[ColumnBound], screen_x: i32) -> Option<usize> {
    bounds
        .iter()
        .find(|b| screen_x >= b.screen_left && screen_x <= b.screen_right)
        .map(|b| b.column_index)
}

fn column_rect_from_placements(
    placements: &[leopardwm_core_layout::WindowPlacement],
    row_index: usize,
    column_index: usize,
) -> Option<Rect> {
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_right = i32::MIN;
    let mut max_bottom = i32::MIN;
    let mut found = false;
    for p in placements {
        if p.row_index == row_index
            && p.column_index == column_index
            && p.visibility == Visibility::Visible
        {
            found = true;
            min_x = min_x.min(p.rect.x);
            min_y = min_y.min(p.rect.y);
            max_right = max_right.max(p.rect.x + p.rect.width);
            max_bottom = max_bottom.max(p.rect.y + p.rect.height);
        }
    }
    if found {
        Some(Rect::new(
            min_x,
            min_y,
            max_right - min_x,
            max_bottom - min_y,
        ))
    } else {
        None
    }
}

/// Compute the bounding rect of a column from its placements.
fn compute_column_rect(
    workspace: &leopardwm_core_layout::Workspace,
    viewport: Rect,
    row_index: usize,
    column_index: usize,
) -> Option<Rect> {
    let placements = workspace.compute_placements_animated(viewport);
    column_rect_from_placements(&placements, row_index, column_index)
}

pub(crate) fn is_safe_drag_band(target_rect: &Rect, cursor_y: i32) -> bool {
    if target_rect.height <= 0 {
        return false;
    }
    let height = (target_rect.height / 5).clamp(1, 64);
    cursor_y >= target_rect.y && cursor_y < target_rect.y.saturating_add(height)
}

/// Compute the vertical insertion slot by dividing the column rect into equal zones.
/// For N possible slots, the column height is split into N equal regions.
/// Returns 0..n_slots-1.
fn compute_window_slot(col_rect: &Rect, n_slots: usize, screen_y: i32) -> usize {
    if n_slots <= 1 {
        return 0;
    }
    let relative_y = (screen_y - col_rect.y).max(0);
    let zone_height = col_rect.height / n_slots as i32;
    if zone_height <= 0 {
        return 0;
    }
    let slot = (relative_y / zone_height) as usize;
    slot.min(n_slots - 1)
}

// Existing stack columns keep their own width policy; standalone replacements
// inherit the policy captured before detaching the dragged window.
fn restore_standalone_width_policy(ws: &mut Workspace, hwnd: u64, manual: bool) {
    if ws
        .find_window_location_rc(hwnd)
        .is_some_and(|(row, col, _)| {
            ws.column_for_row(row, col)
                .is_some_and(|column| column.len() == 1)
        })
    {
        ws.set_manual_width_for_window(hwnd, manual);
    }
}
