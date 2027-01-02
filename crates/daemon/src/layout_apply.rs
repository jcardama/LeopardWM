use crate::animation_worker;
use crate::state::*;
use anyhow::{anyhow, Result};
use leopardwm_ipc::log_text;
use leopardwm_platform_win32::get_process_executable;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tracing::{debug, warn};

const MAX_TIMEOUT_DIAGNOSTIC_CHARS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LayoutApplyOutcome {
    Completed,
    DeferredByRecoveryBarrier,
}

fn effective_column_widths(
    workspace: &leopardwm_core_layout::Workspace,
    viewport_width: i32,
) -> impl Iterator<Item = i32> + '_ {
    workspace
        .rows()
        .iter()
        .enumerate()
        .flat_map(move |(row_idx, row)| {
            row.columns().iter().map(move |column| {
                workspace.effective_column_width(row_idx, column, viewport_width)
            })
        })
}

pub(crate) fn should_dispatch_visible_tiled_placement(
    maximized: bool,
    settling: bool,
    placement_parked: bool,
) -> bool {
    !settling && (!maximized || placement_parked)
}

fn bounded_timeout_diagnostic(value: String) -> Option<String> {
    if value.is_empty() {
        return None;
    }

    let mut chars = value.chars();
    let mut bounded: String = chars.by_ref().take(MAX_TIMEOUT_DIAGNOSTIC_CHARS).collect();
    if chars.next().is_some() {
        bounded.push('…');
    }
    Some(bounded)
}

fn collect_layout_apply_candidates(
    window_ids: &[u64],
    lookup_window_info: impl Fn(u64) -> Option<leopardwm_platform_win32::WindowInfo>,
) -> Vec<LayoutApplyTimeoutCandidate> {
    let mut executable_by_pid: HashMap<u32, Option<String>> = HashMap::new();

    window_ids
        .iter()
        .map(|&hwnd| {
            let Some(info) = lookup_window_info(hwnd) else {
                return LayoutApplyTimeoutCandidate {
                    hwnd,
                    class_name: None,
                    title: None,
                    executable: None,
                };
            };
            let executable = executable_by_pid
                .entry(info.process_id)
                .or_insert_with(|| {
                    leopardwm_platform_win32::get_process_executable(info.process_id)
                })
                .clone()
                .and_then(bounded_timeout_diagnostic);

            LayoutApplyTimeoutCandidate {
                hwnd,
                class_name: bounded_timeout_diagnostic(info.class_name),
                title: bounded_timeout_diagnostic(info.title),
                executable,
            }
        })
        .collect()
}

fn run_layout_apply_recovery_pass(window_ids: &[u64], context: &str) {
    #[cfg(not(test))]
    run_visibility_recovery_pass(window_ids, context);
    #[cfg(test)]
    let _ = (window_ids, context);
}

type ApplyWorkerMsg = (
    Result<()>,
    Vec<leopardwm_platform_win32::WidthViolation>,
    Vec<leopardwm_platform_win32::HeightViolation>,
    Vec<u64>,
    Vec<leopardwm_platform_win32::PlacementLanding>,
    HashMap<u64, leopardwm_core_layout::Rect>,
);

pub(crate) enum AnimationPlacementResult {
    Current,
    InvalidatedCurrent,
    Stale,
}

impl AppState {
    pub(crate) fn arm_moved_or_resized_suppression<I>(&mut self, window_ids: I)
    where
        I: IntoIterator<Item = u64>,
    {
        let now = std::time::Instant::now();
        self.moved_or_resized_suppression
            .retain(|_, deadline| *deadline > now);
        let deadline = now + MOVED_OR_RESIZED_SUPPRESSION_WINDOW;
        for hwnd in window_ids {
            self.moved_or_resized_suppression.insert(hwnd, deadline);
        }
    }

    pub(crate) fn should_suppress_moved_or_resized(&mut self, hwnd: u64) -> bool {
        let now = std::time::Instant::now();
        self.moved_or_resized_suppression
            .retain(|_, deadline| *deadline > now);
        self.moved_or_resized_suppression
            .get(&hwnd)
            .is_some_and(|deadline| *deadline > now)
    }

    pub(crate) fn handle_maximized_placement_skips(&mut self, window_ids: &[u64]) {
        for window_id in window_ids {
            self.moved_or_resized_suppression.remove(window_id);
            self.last_placed_layout_rects.remove(window_id);
        }
        self.record_maximized_observations(&window_ids.iter().copied().collect());
    }

    pub(crate) fn handle_animation_placement_result(
        &mut self,
        frame_result: &animation_worker::FrameResult,
    ) -> AnimationPlacementResult {
        if self.animation_inflight_request_id == Some(frame_result.physical_request_id) {
            self.animation_inflight_request_id = None;
        }
        if !self.physical_result_matches_inflight(
            frame_result.physical_request_id,
            frame_result.physical_invalidation_id,
        ) {
            debug!(
                request_id = frame_result.physical_request_id,
                invalidation_id = frame_result.physical_invalidation_id,
                "Ignoring stale animation placement result"
            );
            return AnimationPlacementResult::Stale;
        }
        if !self.physical_result_is_current(
            frame_result.physical_request_id,
            frame_result.physical_invalidation_id,
        ) {
            if self.inflight_request_id == Some(frame_result.physical_request_id) {
                self.inflight_request_id = None;
                self.inflight_origins
                    .remove(&frame_result.physical_request_id);
            }
            self.applying_layout = false;
            return AnimationPlacementResult::InvalidatedCurrent;
        }

        let width_violations: Vec<_> = frame_result
            .width_violations
            .iter()
            .filter(|violation| {
                self.allows_core_size_feedback(
                    frame_result.physical_request_id,
                    violation.window_id,
                )
            })
            .cloned()
            .collect();
        let height_violations: Vec<_> = frame_result
            .height_violations
            .iter()
            .filter(|violation| {
                self.allows_core_size_feedback(
                    frame_result.physical_request_id,
                    violation.window_id,
                )
            })
            .cloned()
            .collect();

        self.applying_layout = false;
        self.handle_maximized_placement_skips(&frame_result.maximized_skipped_window_ids);
        if !frame_result.landings.is_empty() {
            self.consume_physical_landings(
                frame_result.physical_request_id,
                frame_result.physical_invalidation_id,
                &frame_result.landings,
                &frame_result.maximized_skipped_window_ids,
            );
        }
        if frame_result.apply_result.is_ok() {
            self.reconcile_floating_landing_sizes(
                frame_result.physical_request_id,
                frame_result.physical_invalidation_id,
                &frame_result.landings,
                &frame_result.maximized_skipped_window_ids,
            );
            self.propagate_size_violations(&width_violations, &height_violations);
        }
        AnimationPlacementResult::Current
    }

    fn observe_maximized_placements(
        &mut self,
        placements: &[leopardwm_core_layout::WindowPlacement],
    ) -> std::collections::HashSet<u64> {
        let maximized: std::collections::HashSet<u64> = placements
            .iter()
            .filter(|placement| {
                placement.column_index != usize::MAX
                    && leopardwm_platform_win32::is_window_maximized(placement.window_id)
                    && (placement.visibility == leopardwm_core_layout::Visibility::Visible
                        || (self.active_tiled_column_has_other_focus(placement.window_id)
                            == Some(true)
                            && !leopardwm_platform_win32::is_placement_parked(placement.window_id)))
            })
            .map(|placement| placement.window_id)
            .collect();
        self.record_maximized_observations(&maximized);
        maximized
    }

    pub(crate) fn record_maximized_observations(
        &mut self,
        maximized: &std::collections::HashSet<u64>,
    ) {
        let now = std::time::Instant::now();
        for hwnd in maximized {
            self.window_last_maximized_at.insert(*hwnd, now);
            if !self.pending_maximized_admission_restores.contains(hwnd) {
                self.stop_ghosting_window_visuals(*hwnd);
            }
        }
    }

    pub(crate) fn observe_tiled_window_maximized(&mut self, hwnd: u64) {
        self.record_maximized_observations(&std::collections::HashSet::from([hwnd]));
    }

    fn prepare_physical_placements(
        &mut self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
    ) -> Vec<leopardwm_core_layout::WindowPlacement> {
        let maximized = self.observe_maximized_placements(&placements);
        self.prepare_physical_placements_with_parked(
            placements,
            &maximized,
            leopardwm_platform_win32::is_placement_parked,
        )
    }

    pub(crate) fn prepare_physical_placements_with_parked<F>(
        &mut self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
        maximized: &std::collections::HashSet<u64>,
        is_placement_parked: F,
    ) -> Vec<leopardwm_core_layout::WindowPlacement>
    where
        F: Fn(u64) -> bool,
    {
        let placements =
            self.filter_physical_placements_with_parked(placements, maximized, is_placement_parked);
        self.apply_physical_projection(placements)
    }

    #[cfg(test)]
    pub(crate) fn filter_physical_placements_observed(
        &mut self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
        maximized: &std::collections::HashSet<u64>,
    ) -> Vec<leopardwm_core_layout::WindowPlacement> {
        self.filter_physical_placements_with_parked(
            placements,
            maximized,
            leopardwm_platform_win32::is_placement_parked,
        )
    }

    fn active_tiled_column_has_other_focus(&self, hwnd: u64) -> Option<bool> {
        let (monitor, index) = self.find_window_workspace(hwnd)?;
        if index != self.active_workspace_idx(monitor) || self.is_application_fullscreen(hwnd) {
            return None;
        }
        let workspace = self.workspaces.get(&monitor)?.get(index)?;
        if workspace.fullscreen_window_id() == Some(hwnd) {
            return None;
        }
        let (row, column, _) = workspace.find_window_location_rc(hwnd)?;
        Some(
            workspace.focused_row() != row || workspace.rows().get(row)?.focused_column() != column,
        )
    }

    fn revoke_ineligible_defocused_restores(&mut self) {
        let windows: std::collections::HashSet<_> = self
            .defocused_maximized_restore_attempts
            .iter()
            .chain(self.defocused_maximized_restore_intents.keys())
            .copied()
            .collect();
        for hwnd in windows {
            let focus = self.active_tiled_column_has_other_focus(hwnd);
            if focus == Some(false) {
                self.defocused_maximized_restore_attempts.remove(&hwnd);
                self.deferred_maximized_placements.remove(&hwnd);
            }
            if focus != Some(true) {
                if let Some(intent) = self.defocused_maximized_restore_intents.get(&hwnd) {
                    intent.revoke();
                }
            }
        }
    }

    fn filter_physical_placements_with_parked<F>(
        &mut self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
        maximized: &std::collections::HashSet<u64>,
        is_placement_parked: F,
    ) -> Vec<leopardwm_core_layout::WindowPlacement>
    where
        F: Fn(u64) -> bool,
    {
        let now = std::time::Instant::now();
        placements
            .into_iter()
            .filter(|placement| {
                if placement.column_index == usize::MAX {
                    return true;
                }
                let hwnd = placement.window_id;
                let maximized = maximized.contains(&hwnd);
                let tracked = self.defocused_maximized_restore_attempts.contains(&hwnd)
                    || self.defocused_maximized_restore_intents.contains_key(&hwnd)
                    || self.deferred_maximized_placements.contains(&hwnd);
                let other_column_focused = if maximized || tracked {
                    self.active_tiled_column_has_other_focus(hwnd)
                } else {
                    None
                };
                if other_column_focused == Some(false) {
                    self.defocused_maximized_restore_attempts.remove(&hwnd);
                    self.deferred_maximized_placements.remove(&hwnd);
                    if let Some(intent) = self.defocused_maximized_restore_intents.get(&hwnd) {
                        intent.revoke();
                    }
                }
                let settling = self.pending_maximized_admission_restores.contains(&hwnd)
                    || crate::event_handler::defer_snapback_while_settling(
                        self.window_managed_at.get(&hwnd).copied(),
                        self.window_last_maximized_at.get(&hwnd).copied(),
                        now,
                    );
                let parked = is_placement_parked(hwnd);
                if maximized && !parked && other_column_focused == Some(true) {
                    if !leopardwm_platform_win32::maximized_restore_completion_available() {
                        self.defocused_maximized_restore_attempts.remove(&hwnd);
                        self.deferred_maximized_placements.remove(&hwnd);
                        if let Some(intent) = self.defocused_maximized_restore_intents.remove(&hwnd)
                        {
                            intent.revoke();
                        }
                    } else if settling {
                        if !self.pending_maximized_admission_restores.contains(&hwnd) {
                            self.deferred_maximized_placements.insert(hwnd);
                        }
                    } else if self.defocused_maximized_restore_attempts.insert(hwnd) {
                        self.deferred_maximized_placements.remove(&hwnd);
                        self.post_admission_maximize_restore_eligible.remove(&hwnd);
                        let intent = std::sync::Arc::new(
                            leopardwm_platform_win32::DefocusRestoreIntent::default(),
                        );
                        self.defocused_maximized_restore_intents
                            .insert(hwnd, intent.clone());
                        let queued = self.queue_maximized_admission_restore(
                            hwnd,
                            now,
                            &mut |window_id| {
                                leopardwm_platform_win32::queue_defocused_maximized_window_restore(
                                    window_id,
                                    intent.clone(),
                                )
                            },
                            &mut leopardwm_platform_win32::is_window_maximized,
                        );
                        if !queued {
                            intent.revoke();
                            self.defocused_maximized_restore_intents.remove(&hwnd);
                        } else if !self.pending_maximized_admission_restores.contains(&hwnd) {
                            self.defocused_maximized_restore_attempts.remove(&hwnd);
                            self.defocused_maximized_restore_intents.remove(&hwnd);
                        }
                    }
                }
                if placement.visibility != leopardwm_core_layout::Visibility::Visible {
                    return true;
                }
                if !should_dispatch_visible_tiled_placement(maximized, settling, parked) {
                    return false;
                }
                self.window_last_maximized_at.remove(&hwnd);
                true
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn prepare_animation_frame(
        &mut self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
        maximized: &std::collections::HashSet<u64>,
    ) -> animation_worker::FrameRequest {
        self.prepare_animation_frame_with_parked(
            placements,
            maximized,
            leopardwm_platform_win32::is_placement_parked,
        )
    }

    #[cfg(test)]
    pub(crate) fn prepare_animation_frame_with_parked<F>(
        &mut self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
        maximized: &std::collections::HashSet<u64>,
        is_placement_parked: F,
    ) -> animation_worker::FrameRequest
    where
        F: Fn(u64) -> bool,
    {
        let placements =
            self.filter_physical_placements_with_parked(placements, maximized, is_placement_parked);
        self.prepare_projected_animation_frame(placements)
    }

    fn collect_inert_entrant_ids(
        &self,
        live_placements: &[leopardwm_core_layout::WindowPlacement],
    ) -> std::collections::HashSet<u64> {
        let mut inert = std::collections::HashSet::new();
        let Some(ref transition) = self.layout_transition else {
            return inert;
        };
        for placement in live_placements {
            let wid = placement.window_id;
            if transition.exit_rects.contains_key(&wid) {
                continue;
            }
            let Some(&start_rect) = transition.start_rects.get(&wid) else {
                continue;
            };
            let Some(owner_id) = self.owner_id_for_window(wid) else {
                continue;
            };
            let Some(owner_rect) = self.monitors.get(&owner_id).map(|m| m.rect) else {
                continue;
            };
            if !crate::physical_placement::rects_overlap_positive(start_rect, owner_rect)
                && !crate::physical_placement::rects_overlap_positive(placement.rect, owner_rect)
                && !self.monitors.values().any(|monitor| {
                    crate::physical_placement::rects_overlap_positive(placement.rect, monitor.rect)
                })
            {
                inert.insert(wid);
            }
        }
        inert
    }

    fn prepare_projected_animation_frame(
        &mut self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
    ) -> animation_worker::FrameRequest {
        let (live_placements, ghost_updates) = Self::partition_for_animation(
            placements,
            self.layout_transition.as_ref(),
            &self.ghost_handles,
        );
        let inert_entrant_ids = self.collect_inert_entrant_ids(&live_placements);
        self.arm_moved_or_resized_suppression(
            live_placements.iter().map(|placement| placement.window_id),
        );
        let (physical_request_id, physical_invalidation_id) = self.physical_request_ids();
        animation_worker::FrameRequest {
            placements: live_placements,
            ghost_updates,
            inert_entrant_ids,
            platform_config: self.placement_platform_config(),
            physical_request_id,
            physical_invalidation_id,
            physical_dispatch_request_id: self.physical_dispatch_request_id.clone(),
            physical_invalidation: self.physical_invalidation_id.clone(),
        }
    }

    pub(crate) fn reap_finished_pending_apply_workers(&mut self) -> usize {
        self.reap_finished_pending_apply_workers_inner().0
    }

    fn reap_finished_pending_apply_workers_inner(&mut self) -> (usize, bool) {
        if self.pending_apply_workers.is_empty() {
            return (0, false);
        }
        let mut still_running = Vec::with_capacity(self.pending_apply_workers.len());
        let mut reaped = 0usize;
        let mut needs_recovery = false;
        for handle in self.pending_apply_workers.drain(..) {
            if handle.is_finished() {
                let is_suppressed = self
                    .suppressed_late_recovery_workers
                    .remove(&handle.thread().id())
                    .is_some();
                let _ = handle.join();
                reaped += 1;
                needs_recovery |= !is_suppressed;
            } else {
                still_running.push(handle);
            }
        }
        self.pending_apply_workers = still_running;
        (reaped, needs_recovery)
    }

    fn reap_finished_pending_apply_workers_with_recovery(&mut self) {
        let (_, needs_recovery) = self.reap_finished_pending_apply_workers_inner();
        if needs_recovery {
            let managed_window_ids = self.all_managed_window_ids();
            run_layout_apply_recovery_pass(&managed_window_ids, "late-apply-worker");
            #[cfg(test)]
            self.late_apply_worker_reap_recovery_count
                .fetch_add(1, Ordering::SeqCst);
        }
    }

    pub(crate) fn begin_shutdown_or_revert(&mut self) -> Vec<std::thread::JoinHandle<()>> {
        self.resume_deferred_apply_worker_recovery();
        self.apply_worker_cancelled.store(true, Ordering::SeqCst);
        leopardwm_platform_win32::stop_placement_mover();
        self.apply_epoch.fetch_add(1, Ordering::SeqCst);
        let pending_apply_workers = std::mem::take(&mut self.pending_apply_workers);
        self.clear_matching_ignore_lifetime_tokens();
        pending_apply_workers
    }

    /// Shared target preparation for animated and immediate layout application.
    /// Frames interpolate toward this geometry without recalculating automatic widths.
    /// Preparing widths after ghost capture can change the target mid-transition;
    /// use this same preparation before transition setup and immediate placement.
    pub(crate) fn prepare_layout_geometry(&mut self) {
        self.commit_pending_min_size_clears();
        self.update_auto_column_widths();
        self.reconcile_workspace_scroll_bounds();
    }

    /// A destination must be settled before its incoming slide rectangles are read.
    /// Unlike a normal apply, always clamp its scroll, including JustInView mode.
    pub(crate) fn prepare_workspace_geometry(
        &mut self,
        monitor: leopardwm_platform_win32::MonitorId,
        index: usize,
    ) {
        let width = self.viewport_width_for(monitor);
        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor)
            .and_then(|workspaces| workspaces.get_mut(index))
        {
            workspace.commit_pending_min_size_clears();
        }
        self.auto_size_workspace(monitor, index);
        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor)
            .and_then(|workspaces| workspaces.get_mut(index))
        {
            workspace.reconcile_scroll_bounds(width);
        }
    }

    fn detached_manual_drag_row(
        &self,
        monitor: leopardwm_platform_win32::MonitorId,
        index: usize,
    ) -> Option<usize> {
        self.drag_state
            .as_ref()
            .filter(|drag| {
                drag.is_tiled
                    && drag.removed_from_source
                    && drag.source_manual_width
                    && drag.source_monitor == monitor
                    && drag.source_workspace_idx == index
            })
            .map(|drag| drag.source_row)
    }

    fn auto_size_workspace(&mut self, monitor: leopardwm_platform_win32::MonitorId, index: usize) {
        let width = self.viewport_width_for(monitor);
        let auto_widths = self
            .config
            .layout
            .auto_column_width
            .then_some(self.config.layout.auto_column_widths);
        let held_row = auto_widths
            .is_some()
            .then(|| self.detached_manual_drag_row(monitor, index))
            .flatten();
        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor)
            .and_then(|workspaces| workspaces.get_mut(index))
        {
            match (auto_widths, held_row) {
                (Some(widths), Some(row)) => {
                    workspace.auto_size_columns_except_row(width, widths, row);
                }
                _ => {
                    workspace.auto_size_columns(width, auto_widths);
                }
            }
        }
    }

    fn update_auto_column_widths(&mut self) {
        let monitor_ids: Vec<_> = self.workspaces.keys().copied().collect();
        for monitor_id in monitor_ids {
            let index = self.active_workspace_idx(monitor_id);
            self.auto_size_workspace(monitor_id, index);
        }
    }

    pub(crate) fn send_animation_frame(
        &mut self,
        worker: &animation_worker::AnimationWorkerHandle,
    ) -> Result<bool> {
        if self.paused {
            return Ok(false);
        }
        if self.display_placement_deferred() {
            if self.display_reconcile_deferred() {
                self.display_change_deferred = true;
            }
            self.display_change_needs_full = true;
            return Ok(false);
        }
        // Gate after console-signal / shutdown latch so we never compute or
        // dispatch a frame that would re-park windows after restore.
        if self.apply_worker_cancelled.load(Ordering::SeqCst) {
            return Ok(false);
        }
        // Commit deferred min-size clears before the frame reads constraints,
        // matching the invariant maintained by apply_layout. Without this, a
        // composition change occurring during an active animation would leave
        // stale per-sibling constraints in effect for the remaining frames.
        self.commit_pending_min_size_clears();
        self.reconcile_workspace_scroll_bounds();
        let mut all_placements = Vec::new();
        for (monitor_id, ws_vec) in &self.workspaces {
            let idx = self.active_workspace_idx(*monitor_id);
            if let Some(workspace) = ws_vec.get(idx) {
                if self.monitors.contains_key(monitor_id) {
                    let viewport = self.layout_viewport(*monitor_id);
                    let mut placements = workspace.compute_placements_animated(viewport);
                    crate::physical_placement::park_offscreen_avoiding_neighbors(
                        &mut placements,
                        *monitor_id,
                        &self.monitors,
                        self.config.layout.offscreen_mode,
                    );
                    all_placements.extend(placements);
                }
            }
        }
        if all_placements.is_empty()
            && self
                .layout_transition
                .as_ref()
                .is_none_or(|t| t.exit_rects.is_empty())
        {
            return Ok(false);
        }

        if let Some(ref transition) = self.layout_transition {
            Self::apply_transition_interpolation(transition, &mut all_placements);
            self.repark_interpolated_nonvisible(&mut all_placements);
        }

        // Filter out the dragged window and placeholder so SetWindowPos doesn't
        // fight the OS drag or try to position the sentinel.
        if let Some(ref drag) = self.drag_state {
            all_placements.retain(|p| {
                p.window_id != drag.hwnd && p.window_id != crate::state::DRAG_PLACEHOLDER_HWND
            });
        }

        let dispatched_placements = self.filter_application_fullscreen_placements(all_placements);
        let maximized = self.observe_maximized_placements(&dispatched_placements);
        let dispatched_placements = self.filter_physical_placements_with_parked(
            dispatched_placements,
            &maximized,
            leopardwm_platform_win32::is_placement_parked,
        );
        self.pending_animation_pace = None;
        self.animation_inflight_request_id = None;
        let dispatched_placements = self.apply_physical_projection(dispatched_placements);

        // Partition into live placements + ghost-thumbnail updates. Ghost
        // wids are excluded from `placements` so the worker doesn't fire
        // per-frame SetWindowPos on the cloaked source HWND.
        let request = self.prepare_projected_animation_frame(dispatched_placements);
        let (request_id, invalidation_id) = (
            request.physical_request_id,
            request.physical_invalidation_id,
        );
        self.applying_layout = true;

        if let Err(e) = worker.send_frame(request) {
            self.abandon_physical_request(request_id, invalidation_id);
            self.applying_layout = false;
            return Err(anyhow::anyhow!(e));
        }
        self.animation_inflight_request_id = Some(request_id);
        // Request the border position before the next DwmFlush so it can arrive
        // with the first animation frame. Waiting for AnimationFrameApplied is too
        // late for that frame: the worker sends it after presentation.
        if let Some(hwnd) = self.previous_focused_hwnd {
            if self.config.appearance.active_border {
                self.show_border(hwnd);
            }
        }
        self.refresh_live_reorder_drag_hint();
        self.update_tab_strip_for_animation();
        Ok(true)
    }

    fn collect_layout_apply_timeout_candidates(
        &self,
        window_ids: &[u64],
    ) -> Vec<LayoutApplyTimeoutCandidate> {
        collect_layout_apply_candidates(window_ids, |hwnd| self.lookup_window_info(hwnd))
    }

    pub(crate) fn resume_deferred_apply_worker_recovery(&mut self) {
        for suppress_late_recovery in self.suppressed_late_recovery_workers.values() {
            suppress_late_recovery.store(false, Ordering::SeqCst);
        }
        self.suppressed_late_recovery_workers.clear();
    }

    fn pause_after_layout_apply_timeout(
        &mut self,
        timeout: std::time::Duration,
        candidate_window_ids: &[u64],
    ) -> anyhow::Error {
        self.display_change_apply_retry = None;
        self.paused = true;
        self.demote_all_floating_topmost("apply timeout");
        self.release_animation_resources_on_pause();
        leopardwm_platform_win32::disarm_drag_float();
        self.resume_deferred_apply_worker_recovery();
        let msg = layout_apply_timeout_message(timeout);
        let report = LayoutApplyTimeoutReport {
            timeout,
            candidates: self.collect_layout_apply_timeout_candidates(candidate_window_ids),
        };
        warn!(
            "{} Timed-out placement batch contained {} candidate window(s); batch membership does not prove which window blocked placement.",
            msg,
            report.candidates.len()
        );
        for candidate in &report.candidates {
            warn!(
                "Timed-out placement batch candidate (not a proven blocker): hwnd={:#x} class={} title={} executable={}",
                candidate.hwnd,
                log_text::name(candidate.class_name.as_deref().unwrap_or("")),
                log_text::title(candidate.title.as_deref().unwrap_or("")),
                log_text::name(candidate.executable.as_deref().unwrap_or(""))
            );
        }
        self.pending_layout_apply_timeout_report = Some(report);
        let managed_window_ids = self.all_managed_window_ids();
        run_layout_apply_recovery_pass(&managed_window_ids, "apply-timeout");
        anyhow!(msg)
    }

    pub(crate) fn apply_layout(&mut self) -> Result<LayoutApplyOutcome> {
        self.apply_layout_inner(false, true)
    }

    pub(crate) fn apply_layout_forced(&mut self) -> Result<LayoutApplyOutcome> {
        self.apply_layout_inner(true, true)
    }

    pub(crate) fn apply_layout_before_focus_sync(&mut self) -> Result<LayoutApplyOutcome> {
        self.apply_layout_inner(false, false)
    }

    fn apply_layout_inner(
        &mut self,
        force: bool,
        refresh_focus_border: bool,
    ) -> Result<LayoutApplyOutcome> {
        #[cfg(test)]
        {
            self.layout_apply_count += 1;
        }
        self.reap_finished_pending_apply_workers_with_recovery();
        self.repin_sticky_floating_windows();

        if self.paused {
            return Ok(LayoutApplyOutcome::Completed);
        }
        if self.display_placement_deferred() {
            // Defer window placement while displays are powered off, the
            // session is locked, or post-wake monitor reconciliation is still
            // settling so window events do not place against stale geometry.
            if self.display_reconcile_deferred() {
                self.display_change_deferred = true;
            }
            self.display_change_needs_full = true;
            return Ok(LayoutApplyOutcome::Completed);
        }
        if self.apply_worker_cancelled.load(Ordering::SeqCst) {
            return Err(anyhow!(
                "Layout application skipped: shutdown/revert cleanup is in progress"
            ));
        }
        // Before the transition return below: its live frames read the membership.
        self.refresh_ignored_min_size_windows();
        self.revoke_ineligible_defocused_restores();
        if self.pending_idle_layout_reapply
            && (!self.animation_placement_worker_is_idle() || self.is_animating())
        {
            return Ok(LayoutApplyOutcome::DeferredByRecoveryBarrier);
        }
        // During ordinary layout transitions, the animation worker drives positioning.
        if self.layout_transition.is_some() {
            return Ok(LayoutApplyOutcome::Completed);
        }
        let preserve_recovery_post_animation_nudge =
            self.pending_idle_layout_reapply && self.post_animation_nudge_pending;
        if !self.pending_apply_workers.is_empty() {
            return Err(anyhow!(
                "Layout application skipped: previous timed-out apply worker is still finishing"
            ));
        }
        self.retain_application_fullscreen_sessions();
        self.preserve_deferred_floating_moves();
        self.applying_layout = true;

        // Commit any deferred min-size constraint clears scheduled by
        // composition changes (add_window / insert_at / remove_window). Done
        // here rather than eagerly at the mutation site so that a timed-out /
        // paused apply path cannot leave constraints cleared indefinitely.
        self.prepare_layout_geometry();

        let mut all_placements = self.collect_apply_placements();
        let logically_empty = all_placements.is_empty();

        if let Some(ref transition) = self.layout_transition {
            Self::apply_transition_interpolation(transition, &mut all_placements);
            self.repark_interpolated_nonvisible(&mut all_placements);
        }

        // Filter out the dragged window and placeholder so SetWindowPos doesn't
        // fight the OS drag or try to position the sentinel.
        if let Some(ref drag) = self.drag_state {
            all_placements.retain(|p| {
                p.window_id != drag.hwnd && p.window_id != crate::state::DRAG_PLACEHOLDER_HWND
            });
        }

        // Unchanged placements need no worker unless a landing or recovery is
        // pending. Placement batches, DwmFlush, size queries, and compositor nudges
        // otherwise serialize on the daemon mutex and delay rapid focus events.
        let placements_unchanged = self.placements_match_last_applied(&all_placements);
        // Tests that inject worker behavior need the worker to actually
        // run, so they opt out of the fast path.
        #[cfg(test)]
        let bypass_fast_path = self.injected_apply_placements_behavior.is_some();
        #[cfg(not(test))]
        let bypass_fast_path = false;
        if !force
            && placements_unchanged
            && self.physical_fast_path_ok()
            && !self.post_animation_nudge_pending
            && !self.pending_idle_layout_reapply
            && !bypass_fast_path
        {
            let placements = self.filter_application_fullscreen_placements(all_placements);
            let maximized = self.observe_maximized_placements(&placements);
            self.filter_physical_placements_with_parked(
                placements,
                &maximized,
                leopardwm_platform_win32::is_placement_parked,
            );
            self.applying_layout = false;
            self.display_change_apply_retry_used = false;
            self.display_change_apply_retry = None;
            self.request_save_if_changed();
            return Ok(LayoutApplyOutcome::Completed);
        }

        self.record_last_placed_rects(&all_placements);
        let dispatched_placements = self.filter_application_fullscreen_placements(all_placements);
        self.animation_inflight_request_id = None;
        let dispatched_placements = self.prepare_physical_placements(dispatched_placements);
        let (physical_request_id, physical_invalidation_id) = self.physical_request_ids();
        #[cfg(test)]
        let invoke_injected_empty_worker =
            self.injected_apply_placements_behavior.is_some() && dispatched_placements.is_empty();
        #[cfg(not(test))]
        let invoke_injected_empty_worker = false;
        if dispatched_placements.is_empty() && !invoke_injected_empty_worker {
            self.acknowledge_empty_physical_state(
                physical_request_id,
                physical_invalidation_id,
                logically_empty,
            );
            self.abandon_physical_request(physical_request_id, physical_invalidation_id);
            self.applying_layout = false;
            self.display_change_apply_retry_used = false;
            self.display_change_apply_retry = None;
            self.finalize_layout_success(refresh_focus_border);
            return Ok(LayoutApplyOutcome::Completed);
        }

        let timeout_candidate_ids: Vec<u64> = dispatched_placements
            .iter()
            .map(|placement| placement.window_id)
            .collect();

        self.arm_moved_or_resized_suppression(
            dispatched_placements
                .iter()
                .map(|placement| placement.window_id),
        );

        let timeout = self.layout_apply_timeout;
        let (rx, worker_handle, suppress_late_recovery) =
            match self.spawn_apply_worker(dispatched_placements) {
                Ok(worker) => worker,
                Err(error) => {
                    self.abandon_physical_request(physical_request_id, physical_invalidation_id);
                    self.applying_layout = false;
                    if preserve_recovery_post_animation_nudge {
                        self.post_animation_nudge_pending = true;
                    }
                    return Err(error);
                }
            };

        let mut deferred_by_recovery_barrier = false;
        let result = match rx.recv_timeout(timeout) {
            Ok((
                result,
                width_violations,
                height_violations,
                maximized_skipped_window_ids,
                landings,
                submitted_outer_rects,
            )) => {
                let _ = worker_handle.join();
                let width_violations: Vec<_> = width_violations
                    .into_iter()
                    .filter(|violation| {
                        self.allows_core_size_feedback(physical_request_id, violation.window_id)
                    })
                    .collect();
                let height_violations: Vec<_> = height_violations
                    .into_iter()
                    .filter(|violation| {
                        self.allows_core_size_feedback(physical_request_id, violation.window_id)
                    })
                    .collect();
                let primary_succeeded = result.is_ok();
                let result = if result.is_err() {
                    self.moved_or_resized_suppression.clear();
                    self.abandon_physical_request(physical_request_id, physical_invalidation_id);
                    result
                } else {
                    self.handle_maximized_placement_skips(&maximized_skipped_window_ids);
                    self.consume_physical_landings(
                        physical_request_id,
                        physical_invalidation_id,
                        &landings,
                        &maximized_skipped_window_ids,
                    );
                    self.reconcile_floating_landing_sizes(
                        physical_request_id,
                        physical_invalidation_id,
                        &landings,
                        &maximized_skipped_window_ids,
                    );
                    Ok(())
                };
                let constraints_changed = primary_succeeded
                    && self.propagate_size_violations(&width_violations, &height_violations);
                let restored_during_apply = result.is_ok()
                    && maximized_skipped_window_ids.iter().any(|window_id| {
                        !leopardwm_platform_win32::is_window_maximized(*window_id)
                            && !crate::event_handler::defer_snapback_while_settling(
                                self.window_managed_at.get(window_id).copied(),
                                self.window_last_maximized_at.get(window_id).copied(),
                                std::time::Instant::now(),
                            )
                    });
                // Re-apply once when constraints change or a skipped window restores,
                // so correction does not wait for another user event. The inner call owns
                // applying_layout; propagate failure even if the outer placement succeeded.
                if result.is_ok()
                    && (constraints_changed || restored_during_apply)
                    && !self.reapplying_after_violation
                {
                    self.reapplying_after_violation = true;
                    self.applying_layout = false;
                    let reapply = self.apply_layout_inner(false, refresh_focus_border);
                    self.reapplying_after_violation = false;
                    match reapply {
                        Err(e) => {
                            warn!("Re-apply after size-violation propagation failed: {}", e);
                            Err(e)
                        }
                        Ok(LayoutApplyOutcome::DeferredByRecoveryBarrier) => {
                            deferred_by_recovery_barrier = true;
                            result
                        }
                        Ok(LayoutApplyOutcome::Completed) => result,
                    }
                } else {
                    if result.is_ok()
                        && self.physical_invalidation_id.load(Ordering::SeqCst)
                            == physical_invalidation_id
                    {
                        if let Some(ref control) = self.animation_worker_control {
                            control.send_sync_landed(
                                landings,
                                maximized_skipped_window_ids,
                                submitted_outer_rects,
                                self.physical_invalidation_id.clone(),
                                physical_invalidation_id,
                            );
                        }
                    }
                    result
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let defer_to_display_retry =
                    self.display_change_apply_in_progress && !self.display_change_apply_retry_used;
                if defer_to_display_retry {
                    // Publish suppression before invalidating the epoch so the worker cannot
                    // observe this timeout's cancellation without also observing this policy.
                    suppress_late_recovery.store(true, Ordering::SeqCst);
                    self.suppressed_late_recovery_workers
                        .insert(worker_handle.thread().id(), suppress_late_recovery.clone());
                }
                self.abandon_physical_request(physical_request_id, physical_invalidation_id);
                // Invalidate this apply epoch so late-starting workers bail before placement calls.
                self.apply_epoch.fetch_add(1, Ordering::SeqCst);
                self.pending_apply_workers.push(worker_handle);
                self.moved_or_resized_suppression.clear();
                if defer_to_display_retry {
                    self.display_change_apply_retry_used = true;
                    self.display_change_apply_retry_generation =
                        self.display_change_apply_retry_generation.wrapping_add(1);
                    self.display_change_apply_retry = Some(DisplayChangeApplyRetry {
                        generation: self.display_change_apply_retry_generation,
                        timeout,
                        candidate_window_ids: timeout_candidate_ids.clone(),
                    });
                    let candidates =
                        self.collect_layout_apply_timeout_candidates(&timeout_candidate_ids);
                    let msg = format!(
                        "Layout application timed out after {} ms during display reconciliation; retrying once in {} s before pausing tiling",
                        timeout.as_millis(),
                        crate::state::DISPLAY_CHANGE_APPLY_RETRY_DELAY.as_secs()
                    );
                    warn!(
                        "{} Timed-out placement batch contained {} candidate window(s); batch membership does not prove which window blocked placement.",
                        msg,
                        candidates.len()
                    );
                    for candidate in &candidates {
                        warn!(
                            "Timed-out placement batch candidate (not a proven blocker): hwnd={:#x} class={} title={} executable={}",
                            candidate.hwnd,
                            log_text::name(candidate.class_name.as_deref().unwrap_or("")),
                            log_text::title(candidate.title.as_deref().unwrap_or("")),
                            log_text::name(candidate.executable.as_deref().unwrap_or(""))
                        );
                    }
                    Err(anyhow!(msg))
                } else {
                    Err(self.pause_after_layout_apply_timeout(timeout, &timeout_candidate_ids))
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let _ = worker_handle.join();
                self.abandon_physical_request(physical_request_id, physical_invalidation_id);
                self.moved_or_resized_suppression.clear();
                Err(anyhow!(
                    "Layout worker thread exited without returning a result"
                ))
            }
        };
        self.applying_layout = false;
        if result.is_err() && preserve_recovery_post_animation_nudge {
            self.post_animation_nudge_pending = true;
        }

        if result.is_ok() && !deferred_by_recovery_barrier {
            self.display_change_apply_retry_used = false;
            self.display_change_apply_retry = None;
        }

        if result.is_ok() && !deferred_by_recovery_barrier {
            self.finalize_layout_success(refresh_focus_border);
        }

        if deferred_by_recovery_barrier {
            Ok(LayoutApplyOutcome::DeferredByRecoveryBarrier)
        } else {
            result.map(|()| LayoutApplyOutcome::Completed)
        }
    }

    pub(crate) fn run_display_change_apply_retry(&mut self, generation: u64) -> Result<()> {
        if !self
            .display_change_apply_retry
            .as_ref()
            .is_some_and(|retry| retry.generation == generation)
        {
            return Ok(());
        }
        let retry = self
            .display_change_apply_retry
            .take()
            .expect("matching retry generation was checked above");
        if self.paused {
            self.resume_deferred_apply_worker_recovery();
            let managed_window_ids = self.all_managed_window_ids();
            run_layout_apply_recovery_pass(
                &managed_window_ids,
                "display-change-retry-dropped-while-paused",
            );
            #[cfg(test)]
            self.paused_display_retry_recovery_count
                .fetch_add(1, Ordering::SeqCst);
            return Ok(());
        }
        self.reap_finished_pending_apply_workers_with_recovery();
        if !self.pending_apply_workers.is_empty() {
            return Err(
                self.pause_after_layout_apply_timeout(retry.timeout, &retry.candidate_window_ids)
            );
        }
        // Force timed-out placements past the unchanged-layout fast path.
        self.last_placed_layout_rects.clear();
        self.display_change_apply_in_progress = true;
        let result = self.apply_layout();
        self.display_change_apply_in_progress = false;
        result?;
        Ok(())
    }

    fn collect_apply_placements(&self) -> Vec<leopardwm_core_layout::WindowPlacement> {
        let mut all_placements = Vec::new();

        for (monitor_id, ws_vec) in &self.workspaces {
            let idx = self.active_workspace_idx(*monitor_id);
            if let Some(workspace) = ws_vec.get(idx) {
                if self.monitors.contains_key(monitor_id) {
                    let viewport = self.layout_viewport(*monitor_id);
                    let mut placements = workspace.compute_placements_animated(viewport);
                    crate::physical_placement::park_offscreen_avoiding_neighbors(
                        &mut placements,
                        *monitor_id,
                        &self.monitors,
                        self.config.layout.offscreen_mode,
                    );
                    debug!(
                        "Monitor {}: {} placements for viewport {}x{} (animating: {}, scroll: {:.1}, minimized: {})",
                        monitor_id,
                        placements.len(),
                        viewport.width,
                        viewport.height,
                        workspace.is_animating(),
                        workspace.effective_scroll_offset(),
                        workspace.minimized_count()
                    );
                    for p in &placements {
                        if p.visibility == leopardwm_core_layout::Visibility::Visible {
                            debug!(
                                "  placement hwnd={:#x} col={} rect=({},{} {}x{}) vis={:?}",
                                p.window_id,
                                p.column_index,
                                p.rect.x,
                                p.rect.y,
                                p.rect.width,
                                p.rect.height,
                                p.visibility,
                            );
                        }
                    }
                    all_placements.extend(placements);
                }
            }
        }

        all_placements
    }

    fn placements_match_last_applied(
        &self,
        all_placements: &[leopardwm_core_layout::WindowPlacement],
    ) -> bool {
        all_placements.iter().all(|p| {
            let expected = self.last_placed_layout_rects.get(&p.window_id);
            match p.visibility {
                leopardwm_core_layout::Visibility::Visible => expected == Some(&p.rect),
                _ => expected.is_none(),
            }
        }) && {
            let current_ids: std::collections::HashSet<u64> =
                all_placements.iter().map(|p| p.window_id).collect();
            !self
                .last_placed_layout_rects
                .keys()
                .any(|id| !current_ids.contains(id))
        }
    }

    pub(crate) fn record_last_placed_rects(
        &mut self,
        all_placements: &[leopardwm_core_layout::WindowPlacement],
    ) {
        // Windows can emit EVENT_OBJECT_LOCATIONCHANGE without movement. Remember
        // visible layout rects so feedback does not trigger false snap-backs; parked
        // windows deliberately do not occupy their layout rect.
        //
        // Inactive workspaces retain live HWNDs but disappear from all_placements.
        // Drain their entries or the fast-path extra-entry guard never succeeds.
        let active_ids: std::collections::HashSet<u64> =
            all_placements.iter().map(|p| p.window_id).collect();
        self.last_placed_layout_rects
            .retain(|id, _| active_ids.contains(id));
        for p in all_placements {
            if matches!(p.visibility, leopardwm_core_layout::Visibility::Visible) {
                self.last_placed_layout_rects.insert(p.window_id, p.rect);
            } else {
                self.last_placed_layout_rects.remove(&p.window_id);
            }
        }
    }

    fn spawn_apply_worker(
        &mut self,
        all_placements: Vec<leopardwm_core_layout::WindowPlacement>,
    ) -> Result<(
        std::sync::mpsc::Receiver<ApplyWorkerMsg>,
        std::thread::JoinHandle<()>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    )> {
        let platform_config = self.placement_platform_config();
        let display_change_apply = self.display_change_apply_in_progress;
        let apply_worker_cancelled = self.apply_worker_cancelled.clone();
        let apply_epoch_ref = self.apply_epoch.clone();
        let apply_epoch = apply_epoch_ref.fetch_add(1, Ordering::SeqCst) + 1;
        let apply_window_ids: Vec<u64> = all_placements.iter().map(|p| p.window_id).collect();
        // Only a post-animation landing needs the (w-1 to w) sticky-compositor
        // nudge. Nudging routine applies causes visible 1 px wobble in Zen, Slack,
        // and Cascadia during ordinary focus changes, drags, and window events.
        let post_animation_nudge = std::mem::take(&mut self.post_animation_nudge_pending);
        #[cfg(test)]
        let injected_behavior = self.injected_apply_placements_behavior.clone();
        #[cfg(test)]
        let injected_apply_placements_call_count =
            self.injected_apply_placements_call_count.clone();
        #[cfg(test)]
        let injected_apply_placements_batches = self.injected_apply_placements_batches.clone();
        #[cfg(test)]
        let late_worker_recovery_count = self.late_worker_recovery_count.clone();

        let suppress_late_recovery = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let suppress_late_recovery_worker = suppress_late_recovery.clone();
        let (tx, rx) = std::sync::mpsc::channel::<ApplyWorkerMsg>();
        let spawn_result = std::thread::Builder::new()
            .name("leopardwm-apply-layout".to_string())
            .spawn(move || {
                let should_cancel = || {
                    apply_worker_cancelled.load(Ordering::SeqCst)
                        || apply_epoch_ref.load(Ordering::SeqCst) != apply_epoch
                };
                if should_cancel() {
                    let _ = tx.send((
                        Ok(()),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        HashMap::new(),
                    ));
                    return;
                }

                #[cfg(test)]
                if let Some(behavior) = injected_behavior {
                    let call_index =
                        injected_apply_placements_call_count.fetch_add(1, Ordering::SeqCst);
                    injected_apply_placements_batches
                        .lock()
                        .unwrap()
                        .push(apply_window_ids.clone());
                    let (
                        result,
                        width_violations,
                        height_violations,
                        maximized_skipped_window_ids,
                        landings,
                    ) =
                        match behavior {
                            TestApplyPlacementsBehavior::SleepAndSucceed(delay) => {
                                std::thread::sleep(delay);
                                (Ok(()), Vec::new(), Vec::new(), Vec::new(), Vec::new())
                            }
                            TestApplyPlacementsBehavior::SleepAndFail(delay) => {
                                std::thread::sleep(delay);
                                (
                                    Err(anyhow!("injected apply_placements failure")),
                                    Vec::new(),
                                    Vec::new(),
                                    Vec::new(),
                                    Vec::new(),
                                )
                            }
                            TestApplyPlacementsBehavior::SucceedWithMaximizedSkip(window_id) => {
                                let skipped = if call_index == 0 {
                                    vec![window_id]
                                } else {
                                    Vec::new()
                                };
                                (Ok(()), Vec::new(), Vec::new(), skipped, Vec::new())
                            }
                            TestApplyPlacementsBehavior::SucceedWithSizeViolations(
                                width_violations,
                                height_violations,
                            ) => (
                                Ok(()),
                                width_violations,
                                height_violations,
                                Vec::new(),
                                Vec::new(),
                            ),
                            TestApplyPlacementsBehavior::Scripted(steps) => {
                                let step = steps.get(call_index).cloned().unwrap_or(
                                    TestApplyPlacementsStep {
                                        delay: std::time::Duration::ZERO,
                                        outcome: TestApplyPlacementsOutcome::Succeed {
                                            landings: Vec::new(),
                                        },
                                    },
                                );
                                std::thread::sleep(step.delay);
                                match step.outcome {
                                    TestApplyPlacementsOutcome::Succeed { landings } => {
                                        (Ok(()), Vec::new(), Vec::new(), Vec::new(), landings)
                                    }
                                    TestApplyPlacementsOutcome::SucceedWithFeedback {
                                        width_violations,
                                        height_violations,
                                        landings,
                                    } => (
                                        Ok(()),
                                        width_violations,
                                        height_violations,
                                        Vec::new(),
                                        landings,
                                    ),
                                    TestApplyPlacementsOutcome::Fail => (
                                        Err(anyhow!("injected apply_placements failure")),
                                        Vec::new(),
                                        Vec::new(),
                                        Vec::new(),
                                        Vec::new(),
                                    ),
                                }
                            }
                        };
                    if should_cancel() {
                        if !suppress_late_recovery_worker.load(Ordering::SeqCst) {
                            run_layout_apply_recovery_pass(
                                &apply_window_ids,
                                "apply-cancelled-late-worker",
                            );
                            #[cfg(test)]
                            late_worker_recovery_count.fetch_add(1, Ordering::SeqCst);
                        }
                        let _ = tx.send((
                        Ok(()),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        HashMap::new(),
                    ));
                        return;
                    }
                    let _ = tx.send((
                        result,
                        width_violations,
                        height_violations,
                        maximized_skipped_window_ids,
                        landings,
                        HashMap::new(),
                    ));
                    return;
                }

                if should_cancel() {
                    let _ = tx.send((
                        Ok(()),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        HashMap::new(),
                    ));
                    return;
                }
                let (
                    result,
                    width_violations,
                    height_violations,
                    maximized_skipped_window_ids,
                    landings,
                    submitted_outer_rects,
                ) = match if display_change_apply {
                    leopardwm_platform_win32::apply_display_change_placements(
                        &all_placements,
                        &platform_config,
                        post_animation_nudge,
                    )
                } else {
                    leopardwm_platform_win32::apply_placements(
                        &all_placements,
                        &platform_config,
                        None,
                        post_animation_nudge,
                    )
                    .map(|result| (result, std::collections::HashSet::new()))
                } {
                    Ok((r, unresponsive_window_ids)) => {
                        if !unresponsive_window_ids.is_empty() {
                            let candidates = collect_layout_apply_candidates(
                                &unresponsive_window_ids.iter().copied().collect::<Vec<_>>(),
                                leopardwm_platform_win32::get_window_info,
                            );
                            let windows: Vec<_> = candidates
                                .iter()
                                .map(|candidate| format!(
                                    "hwnd={:#x} class={} title={} executable={}",
                                    candidate.hwnd,
                                    log_text::name(candidate.class_name.as_deref().unwrap_or("")),
                                    log_text::title(candidate.title.as_deref().unwrap_or("")),
                                    log_text::name(candidate.executable.as_deref().unwrap_or(""))
                                ))
                                .collect();
                            warn!(
                                "Display-change placement queued asynchronously for unresponsive windows: {}",
                                windows.join("; ")
                            );
                        }
                        (
                            Ok(()),
                            r.width_violations,
                            r.height_violations,
                            r.maximized_skipped_window_ids,
                            r.landings,
                            r.submitted_outer_rects,
                        )
                    },
                    Err(e) => (
                        Err(anyhow!(e.to_string())),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        HashMap::new(),
                    ),
                };
                if should_cancel() {
                    if !suppress_late_recovery_worker.load(Ordering::SeqCst) {
                        run_layout_apply_recovery_pass(
                            &apply_window_ids,
                            "apply-cancelled-late-worker",
                        );
                        #[cfg(test)]
                        late_worker_recovery_count.fetch_add(1, Ordering::SeqCst);
                    }
                    let _ = tx.send((
                        Ok(()),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        Vec::new(),
                        HashMap::new(),
                    ));
                    return;
                }
                let _ = tx.send((
                    result,
                    width_violations,
                    height_violations,
                    maximized_skipped_window_ids,
                    landings,
                    submitted_outer_rects,
                ));
            });

        match spawn_result {
            Ok(handle) => Ok((rx, handle, suppress_late_recovery)),
            Err(e) => {
                self.applying_layout = false;
                Err(anyhow!("Failed to spawn layout worker thread: {}", e))
            }
        }
    }

    fn reconcile_workspace_scroll_bounds(&mut self) {
        for (&monitor_id, workspaces) in &mut self.workspaces {
            let Some(monitor) = self.monitors.get(&monitor_id) else {
                continue;
            };
            for workspace in workspaces {
                if (workspace.center_columns() != leopardwm_core_layout::CenterColumns::Off
                    || workspace.row_count() > 1
                    || workspace.single_column_full_width())
                    && workspace.fullscreen_window_id().is_none()
                {
                    workspace.reconcile_scroll_bounds(monitor.work_area.width);
                }
            }
        }
    }

    /// Recompute which tiled windows an `ignore_min_size` rule covers.
    pub(crate) fn refresh_ignored_min_size_windows(&mut self) {
        let mut members = HashMap::new();
        if self.compiled_rules.iter().any(|rule| rule.ignore_min_size) {
            for workspace in self.workspaces.values().flatten() {
                // Floating windows are not in the rows. A LeopardWM-maximized column
                // keeps the app's minimum.
                let tiled = workspace.rows().iter().flat_map(|row| {
                    row.columns()
                        .iter()
                        .enumerate()
                        .filter(|(index, _)| row.maximized_column_state(*index).is_none())
                        .flat_map(|(_, column)| column.windows().iter().copied())
                });
                for window_id in tiled {
                    if workspace.fullscreen_window_id() == Some(window_id) {
                        continue;
                    }
                    let previous = self.ignored_min_size_windows.get(&window_id);
                    let member = match self.lookup_window_info(window_id) {
                        Some(info) => {
                            let executable =
                                get_process_executable(info.process_id).unwrap_or_default();
                            self.compiled_rules.iter().any(|rule| {
                                rule.ignore_min_size
                                    && rule.matches(
                                        &info.class_name,
                                        &info.title,
                                        &executable,
                                        None,
                                    )
                            })
                        }
                        None => previous.is_some(),
                    };
                    if member {
                        members.insert(window_id, previous.copied().flatten());
                    }
                }
            }
        }
        let previous = std::mem::replace(&mut self.ignored_min_size_windows, members);
        let members = &self.ignored_min_size_windows;
        let joined: std::collections::HashSet<u64> = members
            .keys()
            .filter(|id| !previous.contains_key(id))
            .copied()
            .collect();
        // A window that is gone keeps its entry, which is how the next apply notices.
        let left: Vec<u64> = previous
            .keys()
            .filter(|id| !members.contains_key(id) && self.find_window_workspace(**id).is_some())
            .copied()
            .collect();
        // The layout rects may be unchanged; dropping them forces the next apply to resize.
        for window_id in joined.iter().chain(&left) {
            self.last_placed_layout_rects.remove(window_id);
        }
        if !joined.is_empty() {
            self.clear_min_size_constraints(|workspace| workspace.clear_min_sizes_for(&joined));
        }
    }

    fn commit_pending_min_size_clears(&mut self) {
        self.clear_min_size_constraints(|workspace| {
            workspace.commit_pending_min_size_clears();
        });
    }

    pub(crate) fn clear_min_size_constraints(
        &mut self,
        clear: impl Fn(&mut leopardwm_core_layout::Workspace),
    ) {
        let monitor_ids: Vec<_> = self.workspaces.keys().copied().collect();
        let structural_transition_active = self.layout_transition.is_some();
        for monitor_id in monitor_ids {
            let viewport_width = self.viewport_width_for(monitor_id);
            let active_idx = self.active_workspace_idx(monitor_id);
            for (idx, workspace) in self
                .workspaces
                .get_mut(&monitor_id)
                .unwrap()
                .iter_mut()
                .enumerate()
            {
                if idx != active_idx {
                    clear(workspace);
                    continue;
                }
                let before: Vec<_> = effective_column_widths(workspace, viewport_width).collect();
                clear(workspace);
                if !effective_column_widths(workspace, viewport_width).eq(before) {
                    if workspace.is_animating() || structural_transition_active {
                        workspace.ensure_focused_visible_animated(viewport_width);
                    } else {
                        workspace.ensure_focused_visible(viewport_width);
                    }
                }
            }
        }
    }

    pub(crate) fn propagate_size_violations(
        &mut self,
        width_violations: &[leopardwm_platform_win32::WidthViolation],
        height_violations: &[leopardwm_platform_win32::HeightViolation],
    ) -> bool {
        let mut constraints_changed = false;
        let mut prior_widths = HashMap::new();

        for violation in width_violations {
            if self
                .ignored_min_size_windows
                .contains_key(&violation.window_id)
            {
                continue;
            }
            let Some((monitor_id, workspace_idx)) = self.find_window_workspace(violation.window_id)
            else {
                continue;
            };
            let viewport_width = self.viewport_width_for(monitor_id);
            let usable_width = self
                .workspaces
                .get(&monitor_id)
                .and_then(|workspaces| workspaces.get(workspace_idx))
                .map(|workspace| workspace.visible_width(self.viewport_width_for(monitor_id)))
                .unwrap_or(i32::MAX);
            if violation.min_width >= usable_width {
                debug!(
                    "Ignoring usable-tiled-width violation for window {} ({}px >= {}px usable width)",
                    violation.window_id, violation.min_width, usable_width
                );
                continue;
            }
            if let Some(workspace) = self
                .workspaces
                .get_mut(&monitor_id)
                .and_then(|workspaces| workspaces.get_mut(workspace_idx))
            {
                prior_widths
                    .entry((monitor_id, workspace_idx))
                    .or_insert_with(|| {
                        effective_column_widths(workspace, viewport_width).collect::<Vec<_>>()
                    });
                workspace.set_window_min_width(violation.window_id, violation.min_width);
            }
        }

        let structural_transition_active = self.layout_transition.is_some();
        for ((monitor_id, workspace_idx), before) in prior_widths {
            let viewport_width = self.viewport_width_for(monitor_id);
            let is_active_workspace = self.active_workspace_idx(monitor_id) == workspace_idx;
            let Some(workspace) = self
                .workspaces
                .get_mut(&monitor_id)
                .and_then(|workspaces| workspaces.get_mut(workspace_idx))
            else {
                continue;
            };
            if effective_column_widths(workspace, viewport_width).eq(before) {
                continue;
            }
            constraints_changed = true;
            if !is_active_workspace {
                continue;
            }
            if workspace.is_animating() || structural_transition_active {
                workspace.ensure_focused_visible_animated(viewport_width);
            } else {
                workspace.ensure_focused_visible(viewport_width);
            }
        }

        for violation in height_violations {
            if self
                .ignored_min_size_windows
                .contains_key(&violation.window_id)
            {
                continue;
            }
            let Some((monitor_id, workspace_idx)) = self.find_window_workspace(violation.window_id)
            else {
                continue;
            };
            let viewport = self.layout_viewport(monitor_id);
            let Some(workspace) = self
                .workspaces
                .get_mut(&monitor_id)
                .and_then(|workspaces| workspaces.get_mut(workspace_idx))
            else {
                continue;
            };
            let Some(available_height) =
                workspace.window_column_available_height(violation.window_id, viewport)
            else {
                continue;
            };
            if violation.min_height >= available_height {
                debug!(
                    "Ignoring usable-tiled-height violation for window {} ({}px >= {}px available height)",
                    violation.window_id, violation.min_height, available_height
                );
                continue;
            }
            workspace.set_window_min_height(violation.window_id, violation.min_height);
            constraints_changed = true;
        }

        constraints_changed
    }

    fn finalize_layout_success(&mut self, refresh_focus_border: bool) {
        let completed_idle_recovery = self.pending_idle_layout_reapply;
        self.pending_idle_layout_reapply = false;
        self.idle_layout_reapply_failures = 0;
        // A thumbnail-revoked source remains cloaked until this landing is
        // current, confirmed, and not parked. Empty or filtered dispatch uses
        // the same helper so a cloaked source is not stranded without a worker.
        self.release_ghost_sources_after_physical_landing();
        if completed_idle_recovery && self.pending_suppress_landing_focus_resync {
            self.pending_suppress_landing_focus_resync = false;
        }
        if refresh_focus_border && self.config.appearance.active_border {
            if let Some(hwnd) = self.previous_focused_hwnd {
                self.show_border(hwnd);
            }
        }
        self.refresh_live_reorder_drag_hint();
        self.update_tab_strip();

        // Deduplicate on layout structure, not interpolated frame positions.
        let sig = self.focused_layout_signature();
        if self.last_emitted_layout_sig != Some(sig) {
            self.last_emitted_layout_sig = Some(sig);
            let monitor = self.focused_monitor;
            let workspace_index = self.active_workspace_idx(monitor);
            let (focused_column, focused_row) = self
                .workspaces
                .get(&monitor)
                .and_then(|list| list.get(workspace_index))
                .map(|ws| (Some(ws.focused_column_index()), ws.focused_row()))
                .unwrap_or((None, 0));
            self.broadcast_event(leopardwm_ipc::IpcEvent::LayoutChanged {
                monitor: monitor as i64,
                workspace_index: workspace_index as u8,
                focused_column,
                columns: self.focused_layout_columns(),
                focused_row,
                rows: self.focused_layout_rows(),
            });
        }

        self.request_save_if_changed();
    }
}
