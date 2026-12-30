use crate::animation_worker;
use crate::state::*;
use std::collections::HashMap;
use tracing::info;

pub(crate) fn interpolate_rect(
    start: leopardwm_core_layout::Rect,
    target: leopardwm_core_layout::Rect,
    progress: f64,
) -> leopardwm_core_layout::Rect {
    // Position and size share one eased progress value: automatic width changes
    // resize and move together rather than starting a separate resize animation.
    leopardwm_core_layout::Rect::new(
        start.x + ((target.x - start.x) as f64 * progress).round() as i32,
        start.y + ((target.y - start.y) as f64 * progress).round() as i32,
        start.width + ((target.width - start.width) as f64 * progress).round() as i32,
        start.height + ((target.height - start.height) as f64 * progress).round() as i32,
    )
}

pub(crate) fn reduce_motion_enabled(
    animations_enabled: bool,
    on_battery_or_saver: bool,
    reduce_motion_on_battery: bool,
) -> bool {
    !animations_enabled || (on_battery_or_saver && reduce_motion_on_battery)
}

impl AppState {
    pub(crate) fn is_animating(&self) -> bool {
        self.layout_transition.is_some()
            || self
                .workspaces
                .values()
                .any(|ws_vec| ws_vec.iter().any(|w| w.is_animating()))
    }

    /// True when the only pending animation work is one or more fresh
    /// (`elapsed_ms == 0`) scroll animations on active workspaces with no
    /// layout transition or active ghost/crossfade. Waiting one compositor
    /// `DwmFlush` before ticking measures real elapsed time across any refresh
    /// rate without emitting a resting `t = 0.0` frame.
    pub(crate) fn should_pace_first_scroll_frame(&self) -> bool {
        if self.paused
            || self
                .apply_worker_cancelled
                .load(std::sync::atomic::Ordering::SeqCst)
            || self.layout_transition.is_some()
            || self.active_crossfade.is_some()
            || !self.ghost_handles.is_empty()
        {
            return false;
        }
        let mut saw_animating = false;
        for (monitor_id, ws_vec) in &self.workspaces {
            let active_idx = self.active_workspace_idx(*monitor_id);
            let monitor_present = self.monitors.contains_key(monitor_id);
            for (ws_idx, ws) in ws_vec.iter().enumerate() {
                if !ws.is_animating() {
                    continue;
                }
                if !monitor_present
                    || ws_idx != active_idx
                    || !ws.has_only_fresh_scroll_animations()
                {
                    return false;
                }
                saw_animating = true;
            }
        }
        saw_animating
    }

    pub(crate) fn tick_animations(&mut self, delta_ms: u64) -> bool {
        let mut still_animating = false;
        let mut scroll_anims_settled = false;
        for ws_vec in self.workspaces.values_mut() {
            for workspace in ws_vec.iter_mut() {
                let was_animating = workspace.is_animating();
                if workspace.tick_animation(delta_ms) {
                    still_animating = true;
                } else if was_animating {
                    // A scroll animation just finished: scroll_offset is now the
                    // target, so viewport visibility (and taskbar buttons) can be
                    // reconciled against the settled position. An animated focus
                    // scroll leaves scroll_offset stale until exactly this point.
                    scroll_anims_settled = true;
                }
            }
        }
        if scroll_anims_settled {
            self.sync_taskbar_buttons();
        }
        let deferred_focus_border = self
            .layout_transition
            .as_ref()
            .is_some_and(|transition| transition.defer_focus_border);
        let transition_complete = self
            .layout_transition
            .as_mut()
            .is_some_and(|transition| !transition.tick(delta_ms));
        if transition_complete {
            let exit_windows = self.layout_transition_exit_windows_to_park();
            let (current, _) = self.partition_managed_window_admissions(&exit_windows);
            leopardwm_platform_win32::park_windows_for_placement(&current);
            for &(wid, _) in &current {
                if leopardwm_platform_win32::is_marked_placement_owner(wid)
                    && leopardwm_platform_win32::pending_async_position(wid)
                {
                    self.pending_inactive_workspace_parks.insert(wid);
                } else {
                    self.pending_inactive_workspace_parks.remove(&wid);
                }
            }
            self.complete_layout_transition();
            // The slide is done; cloak any settled off-workspace windows
            // that were skipped while animating so their taskbar buttons go.
            self.sync_taskbar_buttons();
            // An explicit switch hid the border for the slide. Show it only
            // after the transition is cleared, for whoever is focused now.
            // `show_border` hides again when that window is parked or gone.
            if deferred_focus_border {
                if let Some(hwnd) = self.previous_focused_hwnd {
                    self.show_border(hwnd);
                }
            }
            // Signal one more frame so entering windows land at their
            // exact final positions (previous frame had t < 1.0).
            still_animating = true;
        } else if self.layout_transition.is_some() {
            still_animating = true;
        }
        still_animating
    }

    pub(crate) fn settle_interrupted_animations_for_recovery(&mut self) -> bool {
        if !self.is_animating() {
            return false;
        }

        // Snap remaining motion to final targets. Restarting an interrupted
        // animation after drain would interpolate from invalidated geometry.
        self.abort_active_ghost_transition();
        let mut scroll_anims_settled = false;
        for workspaces in self.workspaces.values_mut() {
            for workspace in workspaces {
                if workspace.is_animating() {
                    workspace.stop_animation();
                    scroll_anims_settled = true;
                }
            }
        }
        if scroll_anims_settled {
            self.sync_taskbar_buttons();
        }

        if let Some(remaining) = self
            .layout_transition
            .as_ref()
            .map(|transition| transition.duration_ms.saturating_sub(transition.elapsed_ms))
        {
            self.tick_animations(remaining);
        }
        true
    }

    /// Capture placements *before* a structural layout change.
    pub(crate) fn snapshot_layout(
        &self,
    ) -> std::collections::HashMap<u64, leopardwm_core_layout::Rect> {
        let mut rects = std::collections::HashMap::new();
        for (monitor_id, ws_vec) in &self.workspaces {
            let idx = self.active_workspace_idx(*monitor_id);
            if let Some(workspace) = ws_vec.get(idx) {
                if self.monitors.contains_key(monitor_id) {
                    let viewport = self.layout_viewport(*monitor_id);
                    for p in workspace.compute_placements_animated(viewport) {
                        rects.insert(p.window_id, p.rect);
                    }
                }
            }
        }
        rects
    }

    /// Call after the structural change and `ensure_focused_visible_animated`.
    pub(crate) fn start_layout_transition(
        &mut self,
        start_rects: std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
    ) -> bool {
        if !self.desktop_may_animate() {
            if self.config.layout.auto_column_width {
                self.prepare_layout_geometry();
            }
            return false;
        }
        let duration = self.config.animation.layout_duration_ms;
        self.start_layout_transition_with_duration(start_rects, duration);
        true
    }

    /// Start a layout transition that animates live windows directly without
    /// registering DWM ghost thumbnails (e.g., live tiled column reorder,
    /// where a topmost thumbnail would draw over the OS-dragged window and
    /// leave a stationary duplicate behind).
    pub(crate) fn start_layout_transition_without_ghosts(
        &mut self,
        start_rects: std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
    ) -> bool {
        if !self.desktop_may_animate() {
            if self.config.layout.auto_column_width {
                self.prepare_layout_geometry();
            }
            return false;
        }
        let duration = self.config.animation.layout_duration_ms;
        self.start_layout_transition_inner(start_rects, duration, false);
        true
    }

    pub(crate) fn start_layout_transition_with_duration(
        &mut self,
        start_rects: std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
        duration_ms: u64,
    ) {
        self.start_layout_transition_inner(start_rects, duration_ms, true);
    }

    fn start_layout_transition_inner(
        &mut self,
        mut start_rects: std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
        duration_ms: u64,
        allow_ghosts: bool,
    ) {
        // The first frames of a new window already need its resize flags, and a
        // learned minimum has to go before widths are computed.
        self.refresh_ignored_min_size_windows();
        // Finalize target geometry before ghosts capture it or interpolation begins.
        if self.config.layout.auto_column_width {
            self.prepare_layout_geometry();
        }
        // Any prior ghost transition or in-flight crossfade is invalidated
        // by a new transition starting. Drops handles via Drop, uncloaks
        // sources, and tells the worker to abort the fade.
        self.abort_active_ghost_transition();

        // A layout change during a workspace slide must finish its outgoing
        // windows rather than strand them before the completion-time park.
        let mut exit_rects = HashMap::new();
        let mut exit_provenance = HashMap::new();
        if self
            .layout_transition
            .as_ref()
            .is_some_and(|transition| !transition.exit_rects.is_empty())
        {
            let live_rects = self.snapshot_layout();
            let previous = self.layout_transition.as_mut().unwrap();
            let progress = previous.eased_progress();
            for (wid, target) in previous.exit_rects.drain() {
                if live_rects.contains_key(&wid) {
                    continue;
                }
                let current = previous
                    .start_rects
                    .get(&wid)
                    .map(|start| interpolate_rect(*start, target, progress))
                    .unwrap_or(target);
                start_rects.insert(wid, current);
                exit_rects.insert(wid, target);
                if let Some(provenance) = previous.exit_provenance.remove(&wid) {
                    exit_provenance.insert(wid, provenance);
                }
            }
        }

        let mut ghosted_wids = std::collections::HashSet::new();
        // No frame animates or lands a ghost while tiling is paused, so a
        // source cloaked now would stay cloaked until tiling resumes.
        if allow_ghosts && self.config.behavior.swap_chain_ghost_animation && !self.paused {
            self.register_ghosts_for_transition(&start_rects, &mut ghosted_wids);
        }

        // Start with one frame (~16ms) elapsed so the first applied frame moves.
        // Carry the deferred focus border onto the replacement: aborting would
        // paint it on the rect this transition is about to leave.
        let defer_focus_border = self.clear_layout_transition();
        self.layout_transition = Some(LayoutTransition {
            start_rects,
            exit_rects,
            exit_provenance,
            elapsed_ms: 16,
            duration_ms,
            easing: self.config.animation.easing,
            ghosted_wids,
            suppress_landing_focus_resync: false,
            defer_focus_border,
            reorder_highlight_start: None,
        });
    }

    /// Workspace-switch transitions never use ghosts: windows slide offscreen
    /// or enter from offscreen, rather than the rapid visible async bursts
    /// that trigger the swap-chain bug.
    /// Callers prepare destination geometry before constructing incoming rectangles.
    pub(crate) fn start_workspace_switch_transition(
        &mut self,
        start_rects: std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
        exit_rects: std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
        duration_ms: u64,
    ) {
        if !self.desktop_may_animate() {
            return;
        }
        self.refresh_ignored_min_size_windows();
        self.abort_active_ghost_transition();
        // Clear without painting. Do not carry the deferral: a focus-follow
        // switch shows the new window's border immediately. An explicit
        // switch sets the flag after this returns.
        self.clear_layout_transition();
        let exit_provenance = exit_rects
            .keys()
            .filter_map(|window_id| {
                self.find_window_workspace(*window_id)
                    .map(|(monitor_id, _)| {
                        (
                            *window_id,
                            crate::state::ExitProjectionProvenance {
                                owner: monitor_id,
                                eligible: self.exit_projection_eligible(*window_id),
                            },
                        )
                    })
            })
            .collect();
        self.layout_transition = Some(LayoutTransition {
            start_rects,
            exit_rects,
            exit_provenance,
            elapsed_ms: 16,
            duration_ms,
            easing: self.config.animation.easing,
            ghosted_wids: std::collections::HashSet::new(),
            suppress_landing_focus_resync: false,
            defer_focus_border: false,
            reorder_highlight_start: None,
        });
    }

    /// Return the border deferral so a replacement can inherit it without
    /// briefly painting the border at the old rect.
    fn clear_layout_transition(&mut self) -> bool {
        let deferred = self
            .layout_transition
            .as_ref()
            .is_some_and(|transition| transition.defer_focus_border);
        self.layout_transition = None;
        self.pending_suppress_landing_focus_resync = false;
        deferred
    }

    fn reconcile_deferred_focus_border(&mut self) {
        if let Some(hwnd) = self.previous_focused_hwnd {
            self.show_border(hwnd);
        }
    }

    pub(crate) fn abort_layout_transition(&mut self) {
        if self.clear_layout_transition() {
            // The slide will not finish through tick_animations, so the
            // deferred border has to land now. show_border hides it again
            // when that window is parked or gone.
            self.reconcile_deferred_focus_border();
        }
    }

    fn complete_layout_transition(&mut self) {
        let suppress = self
            .layout_transition
            .as_ref()
            .is_some_and(|transition| transition.suppress_landing_focus_resync);
        self.layout_transition = None;
        self.pending_suppress_landing_focus_resync = suppress;
    }

    pub(crate) fn release_departing_hwnd_ghost(&mut self, hwnd: u64) {
        self.stop_ghosting_window_visuals(hwnd);
        if let Some(ref mut transition) = self.layout_transition {
            transition.start_rects.remove(&hwnd);
            transition.exit_rects.remove(&hwnd);
        }
    }

    pub(crate) fn stop_ghosting_window_visuals(&mut self, hwnd: u64) {
        let pending_safe_landing = self.ghost_sources_pending_safe_landing.remove(&hwnd);
        let crossfade_epochs: Vec<u64> = self
            .crossfade_sources
            .iter()
            .filter_map(|(&epoch, (sources, _))| sources.contains(&hwnd).then_some(epoch))
            .collect();
        for epoch in crossfade_epochs {
            if let Some(ref ctrl) = self.animation_worker_control {
                ctrl.send_drop_crossfade_target(epoch, hwnd);
            }
        }
        let had_ghost_handle = self.ghost_handles.remove(&hwnd).is_some();
        if pending_safe_landing || had_ghost_handle {
            leopardwm_platform_win32::unmark_ghost_cloaked(hwnd);
            leopardwm_platform_win32::apply_cloak_state(hwnd);
        }
        if let Some(ref mut transition) = self.layout_transition {
            transition.ghosted_wids.remove(&hwnd);
        }
    }

    pub(crate) fn release_ghost_sources_after_physical_landing(&mut self) {
        let pending: Vec<u64> = self
            .ghost_sources_pending_safe_landing
            .iter()
            .copied()
            .collect();
        for hwnd in pending {
            if self.physical_landing_is_safe_to_expose(hwnd) {
                leopardwm_platform_win32::unmark_ghost_cloaked(hwnd);
                leopardwm_platform_win32::apply_cloak_state(hwnd);
                self.ghost_sources_pending_safe_landing.remove(&hwnd);
            }
        }
    }

    pub(crate) fn stop_ghosting_window(&mut self, hwnd: u64) {
        let crossfade_epochs: Vec<u64> = self
            .crossfade_sources
            .iter()
            .filter_map(|(&epoch, (sources, _))| sources.contains(&hwnd).then_some(epoch))
            .collect();
        self.stop_ghosting_window_visuals(hwnd);
        for epoch in crossfade_epochs {
            if let Some(ref ctrl) = self.animation_worker_control {
                ctrl.send_abort_crossfade(epoch);
            }
            if self
                .active_crossfade
                .as_ref()
                .is_some_and(|state| state.epoch == epoch)
            {
                self.active_crossfade = None;
            }
        }
        if let Some(ref mut transition) = self.layout_transition {
            transition.start_rects.remove(&hwnd);
            transition.exit_rects.remove(&hwnd);
        }
    }

    pub(crate) fn layout_transition_exit_windows_to_park(&self) -> Vec<u64> {
        self.layout_transition
            .as_ref()
            .into_iter()
            .flat_map(|transition| transition.exit_rects.keys())
            .copied()
            .filter(|wid| !self.is_application_fullscreen(*wid))
            .collect()
    }

    /// Keep unsafe sources cloaked until a confirmed landing, even after their
    /// thumbnail handles have been dropped.
    pub(crate) fn abort_active_ghost_transition(&mut self) {
        // Each GhostEntry::Drop calls thumbnail::unregister_raw, so dropping
        // the handles is enough — no manual cleanup needed.
        let wids: Vec<u64> = self.ghost_handles.keys().copied().collect();
        self.ghost_handles.clear();

        // A revoked thumbnail must not expose a source until its current
        // synchronous physical landing confirms it remains inside its owner.
        // Safe sources can resume immediately; affected or invalidated sources
        // stay cloaked and are released by the next confirmed landing.
        for wid in &wids {
            if self.physical_landing_is_safe_to_expose(*wid) {
                leopardwm_platform_win32::unmark_ghost_cloaked(*wid);
                leopardwm_platform_win32::apply_cloak_state(*wid);
            } else {
                self.ghost_sources_pending_safe_landing.insert(*wid);
            }
        }

        // Clear ghosted_wids on any still-live transition so
        // partition_for_animation no longer routes frames for them.
        if let Some(ref mut transition) = self.layout_transition {
            transition.ghosted_wids.clear();
        }

        // Signal any in-flight crossfade to abort. The worker acks via
        // DaemonEvent::CrossfadeComplete { epoch }; that epoch's entry in
        // crossfade_sources is removed then.
        self.abort_active_crossfade();
    }

    /// Pausing can stop the animation before its normal landing releases
    /// the Overview placeholder and any cloaked ghost sources.
    pub(crate) fn release_animation_resources_on_pause(&mut self) {
        self.finish_overview_focus(false);
        self.abort_active_ghost_transition();
        let pending: Vec<u64> = self
            .ghost_sources_pending_safe_landing
            .iter()
            .copied()
            .collect();
        for hwnd in pending {
            self.stop_ghosting_window_visuals(hwnd);
            tracing::warn!("Released ghost source {hwnd} on pause; its landing was not confirmed");
        }
    }

    pub(crate) fn invalidate_physical_display_change(&mut self) {
        self.abort_active_crossfade();
        self.bump_physical_invalidation();
    }

    /// The worker checks aborts between fade iterations (normally one DwmFlush,
    /// ~16ms). Clear `active_crossfade` immediately, but retain source barriers
    /// until `CrossfadeComplete` confirms the worker stopped using the entries.
    /// Re-registering the same source while the old thumbnail is still being
    /// updated can break it (Microsoft Q&A 3229922).
    pub(crate) fn abort_active_crossfade(&mut self) {
        if let Some(state) = self.active_crossfade.take() {
            if let Some(ref ctrl) = self.animation_worker_control {
                ctrl.send_abort_crossfade(state.epoch);
            }
            // crossfade_sources[epoch] intentionally left populated until
            // the worker acks via CrossfadeComplete. The main-loop handler
            // removes that epoch's entry then. Per-epoch tracking is what
            // makes this safe under overlapping aborts.
        }
    }

    pub(crate) fn acknowledge_crossfade_complete(&mut self, epoch: u64) {
        if self.active_crossfade.as_ref().map(|state| state.epoch) == Some(epoch) {
            self.active_crossfade = None;
        }
        // A stale completion releases only its own re-registration barrier.
        self.crossfade_sources.remove(&epoch);
    }

    /// Drop re-registration barriers whose `CrossfadeComplete` never
    /// arrived (worker died/stuck), so their source wids aren't stranded
    /// out of the ghost path forever. A crossfade can't legitimately
    /// outlive `CROSSFADE_BARRIER_MAX_AGE`. Run at the top of every ghost
    /// registration pass.
    pub(crate) fn sweep_stale_crossfade_barriers(&mut self) {
        self.crossfade_sources
            .retain(|_, (_, at)| at.elapsed() < crate::state::CROSSFADE_BARRIER_MAX_AGE);
    }

    fn register_ghosts_for_transition(
        &mut self,
        start_rects: &std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
        ghosted_wids: &mut std::collections::HashSet<u64>,
    ) {
        self.sweep_stale_crossfade_barriers();

        if start_rects
            .keys()
            .all(|wid| self.is_application_fullscreen(*wid))
        {
            return;
        }
        if !leopardwm_platform_win32::thumbnail::host().is_available() {
            return;
        }
        let host_origin = leopardwm_platform_win32::thumbnail::host().origin();
        let focused = self.previous_focused_hwnd;

        let mut targets: std::collections::HashMap<
            u64,
            (
                leopardwm_core_layout::Rect,
                leopardwm_platform_win32::MonitorId,
            ),
        > = std::collections::HashMap::new();
        for (monitor_id, ws_vec) in &self.workspaces {
            let idx = self.active_workspace_idx(*monitor_id);
            if let Some(workspace) = ws_vec.get(idx) {
                if self.monitors.contains_key(monitor_id) {
                    let viewport = self.layout_viewport(*monitor_id);
                    for p in workspace.compute_placements_animated(viewport) {
                        if p.visibility == leopardwm_core_layout::Visibility::Visible {
                            targets.insert(p.window_id, (p.rect, *monitor_id));
                        }
                    }
                }
            }
        }

        let focused_monitor = focused
            .and_then(|wid| targets.get(&wid).map(|(_, mon)| *mon))
            .unwrap_or(self.focused_monitor);

        for (&wid, &start_rect) in start_rects {
            if self.is_application_fullscreen(wid)
                || self.ghost_sources_pending_safe_landing.contains(&wid)
            {
                continue;
            }
            let Some(&(target_rect, monitor_id)) = targets.get(&wid) else {
                continue;
            };
            if start_rect == target_rect {
                continue;
            }
            if self.swept_rect_meets_protected_boundary(wid, start_rect, target_rect)
                || self.swept_rect_meets_floating_window(wid, start_rect, target_rect)
            {
                continue;
            }
            // Cross-monitor moves use the legacy nudge path — the
            // thumbnail host covers the virtual screen but cross-monitor
            // animation is rare (drag-only) and rarely hits the
            // rapid-async-burst case.
            if monitor_id != focused_monitor {
                continue;
            }
            // Skip the focused window: SetForegroundWindow on a cloaked
            // HWND is undocumented behavior. The focused window still
            // gets the (w-1 → w) nudge at landing.
            if focused == Some(wid) {
                continue;
            }
            // Same-source re-registration barrier (Microsoft Q&A 3229922):
            // refuse if ANY pending-ack crossfade epoch still owns this wid.
            if self
                .crossfade_sources
                .values()
                .any(|(set, _)| set.contains(&wid))
            {
                continue;
            }
            let class = leopardwm_platform_win32::thumbnail::class_name(wid);
            if !leopardwm_platform_win32::thumbnail::is_ghost_animation_class_str(&class) {
                continue;
            }
            match leopardwm_platform_win32::thumbnail::register(wid) {
                Ok(handle) => {
                    let final_dest = leopardwm_platform_win32::thumbnail::screen_to_host_client(
                        target_rect,
                        host_origin,
                    );
                    let entry =
                        crate::state::GhostEntry::new(handle.into_isize(), class, final_dest);
                    self.ghost_handles.insert(wid, entry);
                    leopardwm_platform_win32::mark_ghost_cloaked(wid);
                    leopardwm_platform_win32::apply_cloak_state(wid);
                    ghosted_wids.insert(wid);
                }
                Err(e) => {
                    tracing::warn!("ghost register failed for {wid}: {e}");
                }
            }
        }
        if !ghosted_wids.is_empty() {
            tracing::debug!(
                "ghost: registered {} thumbnail(s), balance={}",
                ghosted_wids.len(),
                leopardwm_platform_win32::thumbnail::current_register_balance()
            );
        }
    }

    pub(crate) fn interpolate_existing_placements(
        transition: &LayoutTransition,
        placements: &mut [leopardwm_core_layout::WindowPlacement],
    ) {
        let t = transition.eased_progress();
        for p in placements {
            if let Some(start) = transition.start_rects.get(&p.window_id) {
                p.rect = interpolate_rect(*start, p.rect, t);
            }
        }
    }

    pub(crate) fn apply_transition_interpolation(
        transition: &LayoutTransition,
        placements: &mut Vec<leopardwm_core_layout::WindowPlacement>,
    ) {
        Self::interpolate_existing_placements(transition, placements);
        let t = transition.eased_progress();
        for (wid, target) in &transition.exit_rects {
            if let Some(start) = transition.start_rects.get(wid) {
                placements.push(leopardwm_core_layout::WindowPlacement {
                    window_id: *wid,
                    rect: interpolate_rect(*start, *target, t),
                    visibility: leopardwm_core_layout::Visibility::Visible,
                    column_index: 0,
                    row_index: 0,
                });
            }
        }
    }

    /// Ghost placements use thumbnail frames instead of moving the live HWND.
    /// Coordinates are converted using the current thumbnail-host origin.
    pub(crate) fn partition_for_animation(
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
        transition: Option<&LayoutTransition>,
        ghost_handles: &std::collections::HashMap<u64, crate::state::GhostEntry>,
    ) -> (
        Vec<leopardwm_core_layout::WindowPlacement>,
        Vec<animation_worker::GhostFrame>,
    ) {
        let mut live: Vec<leopardwm_core_layout::WindowPlacement> =
            Vec::with_capacity(placements.len());
        let mut ghosts: Vec<animation_worker::GhostFrame> = Vec::new();

        let host_origin = leopardwm_platform_win32::thumbnail::host().origin();
        let ghosted_wids = transition.map(|t| &t.ghosted_wids);

        for p in placements {
            let is_ghost = ghosted_wids
                .map(|set| set.contains(&p.window_id))
                .unwrap_or(false);
            if is_ghost {
                if let Some(entry) = ghost_handles.get(&p.window_id) {
                    let dest = leopardwm_platform_win32::thumbnail::screen_to_host_client(
                        p.rect,
                        host_origin,
                    );
                    ghosts.push(animation_worker::GhostFrame {
                        handle_isize: entry.handle(),
                        dest_client_rect: dest,
                        opacity: 255,
                        visible: true,
                    });
                }
                // A missing handle must not fall back to moving the live HWND during
                // the ghost animation; the post-animation landing pass positions it.
            } else {
                live.push(p);
            }
        }

        (live, ghosts)
    }

    /// Whether windows on the desktop may animate now. Under the strip overview
    /// they go straight to their final positions: only its camera moves, and a
    /// ghost's second DWM thumbnail of a window can break the overlay's own.
    pub(crate) fn desktop_may_animate(&self) -> bool {
        !self.reduce_motion && self.covered_monitor.is_none()
    }

    pub(crate) fn sync_workspace_motion(&mut self) {
        let reduce = !self.desktop_may_animate();
        for ws in self.workspaces.values_mut().flatten() {
            ws.set_reduce_motion(reduce);
        }
    }

    pub(crate) fn refresh_reduce_motion(&mut self) {
        let windows_animations_enabled = leopardwm_platform_win32::are_animations_enabled();
        self.windows_animations_enabled = windows_animations_enabled;
        let should_reduce = reduce_motion_enabled(
            windows_animations_enabled,
            self.on_battery_or_saver,
            self.config.animation.reduce_motion_on_battery,
        );
        if should_reduce != self.reduce_motion {
            self.reduce_motion = should_reduce;
            self.sync_workspace_motion();
            info!(
                "Animations {}",
                if should_reduce { "disabled" } else { "enabled" }
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::reduce_motion_enabled;

    #[test]
    fn reduce_motion_policy_honors_accessibility_and_battery_preference() {
        assert!(!reduce_motion_enabled(true, true, false));
        assert!(reduce_motion_enabled(true, true, true));
        assert!(!reduce_motion_enabled(true, false, true));
        assert!(reduce_motion_enabled(false, false, false));
        assert!(reduce_motion_enabled(false, true, false));
    }
}
