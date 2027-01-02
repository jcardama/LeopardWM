use crate::event_handler::{AdmissionKind, AdmitOutcome};
use crate::layout_apply::LayoutApplyOutcome;
use crate::monitors::{AssignedSource, MonitorIdentities};
use crate::state::AppState;
use leopardwm_ipc::log_text;
use leopardwm_ipc::IpcResponse;
use leopardwm_platform_win32::MonitorId;
#[cfg(not(test))]
use leopardwm_platform_win32::Win32Error;
use tracing::{debug, info, warn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TemporaryIgnoreEntry {
    pub token: u64,
    pub process_id: u32,
    pub class_name: String,
    monitor_identity: Option<IgnoreMonitorIdentity>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathedContinuity {
    Live,
    MissingOnRetainedHandle,
    Disconnected,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IgnoreMonitorIdentity {
    id: MonitorId,
    name: String,
    path: Option<String>,
    learned_path: Option<String>,
    handle_observed_absent: bool,
    continuity: PathedContinuity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IgnoreGate {
    Allow,
    Block,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IdentityReadError {
    Gone,
    Transient(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum IdleLayoutReapply {
    NotPending,
    Applied,
    Waiting,
    Failed { message: String },
    Paused,
}

const MAX_IDLE_LAYOUT_REAPPLY_FAILURES: u8 = 3;

impl std::fmt::Display for IdentityReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Gone => write!(f, "window not found"),
            Self::Transient(message) => write!(f, "{message}"),
        }
    }
}

impl AppState {
    pub(crate) fn toggle_ignore(&mut self) -> IpcResponse {
        let hwnd = match self.actual_foreground_hwnd() {
            Ok(hwnd) => hwnd,
            Err(message) => return IpcResponse::error(message),
        };
        self.toggle_ignore_hwnd(hwnd)
    }

    pub(crate) fn toggle_ignore_hwnd(&mut self, hwnd: u64) -> IpcResponse {
        if self.find_window_workspace(hwnd).is_some() {
            self.temporarily_unmanage(hwnd)
        } else {
            self.readmit_temporarily_ignored(hwnd)
        }
    }

    fn actual_foreground_hwnd(&mut self) -> Result<u64, String> {
        match self.departing_foreground_evidence() {
            Some((Some(hwnd), true)) => Ok(hwnd),
            Some((Some(_), false)) => Err("Foreground window is not valid".into()),
            _ => Err("No foreground window".into()),
        }
    }

    pub(crate) fn temporary_ignore_gate(&mut self, hwnd: u64) -> IgnoreGate {
        let Some(entry) = self.temporary_ignores.get(&hwnd).cloned() else {
            return IgnoreGate::Allow;
        };
        match self.read_ignore_identity(hwnd) {
            Ok(Some(token)) if token == entry.token => {
                debug!(
                    "Temporary ignore still live for {} (pid {} class {})",
                    hwnd,
                    entry.process_id,
                    log_text::name(&entry.class_name)
                );
                IgnoreGate::Block
            }
            Ok(Some(_)) | Ok(None) | Err(IdentityReadError::Gone) => {
                self.retire_stale_temporary_ignore(hwnd, entry.token);
                IgnoreGate::Allow
            }
            Err(IdentityReadError::Transient(error)) => {
                debug!(
                    "Temporary ignore identity read failed for {}: {}; keeping ignore",
                    hwnd, error
                );
                IgnoreGate::Block
            }
        }
    }

    pub(crate) fn on_temporary_ignore_destroyed(&mut self, hwnd: u64) {
        let Some(entry) = self.temporary_ignores.get(&hwnd).cloned() else {
            return;
        };
        match self.read_ignore_identity(hwnd) {
            Ok(Some(token)) if token == entry.token => {
                debug!(
                    "Keeping temporary ignore for live hwnd {} (pid {} class {})",
                    hwnd,
                    entry.process_id,
                    log_text::name(&entry.class_name)
                );
            }
            Ok(Some(_)) | Ok(None) | Err(IdentityReadError::Gone) => {
                self.retire_stale_temporary_ignore(hwnd, entry.token);
            }
            Err(IdentityReadError::Transient(error)) => {
                debug!(
                    "Keeping temporary ignore for {} after destroy identity failure: {}",
                    hwnd, error
                );
            }
        }
    }

    /// Production `Ok(_)` means `IsWindow` succeeded. Tests cannot call
    /// `IsWindow` on synthetic HWNDs, so `Ok(None)` there is only a missing
    /// token unless a test injects live-unmarked proof.
    pub(crate) fn hwnd_lifetime_is_currently_live(&self, hwnd: u64) -> bool {
        match self.read_ignore_identity(hwnd) {
            Ok(Some(_)) => true,
            Ok(None) => {
                #[cfg(test)]
                {
                    self.injected_live_hwnds.contains(&hwnd)
                }
                #[cfg(not(test))]
                {
                    true
                }
            }
            Err(IdentityReadError::Gone) => false,
            Err(IdentityReadError::Transient(_)) => true,
        }
    }

    /// One-read answer for `is_known_window`.
    ///
    /// Matching token and injected transient reads stay known. Gone is unknown
    /// even if tests still inject window info. Mismatch, missing, or an untracked
    /// HWND fall through. Production `GetPropW` is handle or NULL.
    pub(crate) fn temporary_ignore_known(&self, hwnd: u64) -> Option<bool> {
        let entry = self.temporary_ignores.get(&hwnd)?;
        match self.read_ignore_identity(hwnd) {
            Ok(Some(token)) if token == entry.token => Some(true),
            Err(IdentityReadError::Transient(_)) => Some(true),
            Err(IdentityReadError::Gone) => Some(false),
            Ok(Some(_)) | Ok(None) => None,
        }
    }

    /// Best-effort remove of matching owned ignore lifetime tokens at exit.
    ///
    /// Read and clear are separate Win32 calls, so a recycled HWND can appear
    /// between them. A matching read is not an atomic no-race guarantee. Clear
    /// is attempted only after a matching read, never for a mismatched, missing,
    /// gone, or transient identity. Native clear errors do not block shutdown.
    /// The session ignore map is left intact; this does not readmit.
    pub(crate) fn clear_matching_ignore_lifetime_tokens(&mut self) {
        let pending: Vec<(u64, u64)> = self
            .temporary_ignores
            .iter()
            .map(|(&hwnd, entry)| (hwnd, entry.token))
            .collect();
        for (hwnd, expected_token) in pending {
            match self.read_ignore_identity(hwnd) {
                Ok(Some(token)) if token == expected_token => {
                    if let Err(error) = self.clear_ignore_identity(hwnd) {
                        warn!(
                            "Failed to clear ignore lifetime token for {hwnd}: {error}; continuing shutdown"
                        );
                    } else {
                        debug!("Matching ignore lifetime token clear succeeded for {hwnd}");
                    }
                }
                Ok(Some(token)) => {
                    debug!(
                        "Skipping ignore token clear for {hwnd} (hwnd recycled; tracked {expected_token} live {token})"
                    );
                }
                Ok(None) => {
                    debug!("Skipping ignore token clear for {hwnd} (no lifetime token present)");
                }
                Err(IdentityReadError::Gone) => {
                    debug!("Skipping ignore token clear for {hwnd} (window gone)");
                }
                Err(IdentityReadError::Transient(error)) => {
                    warn!(
                        "Skipping ignore token clear for {hwnd} after identity read failure: {error}; continuing shutdown"
                    );
                }
            }
        }
    }

    fn temporarily_unmanage(&mut self, hwnd: u64) -> IpcResponse {
        let token = match self.stamp_ignore_identity(hwnd) {
            Ok(token) => token,
            Err(error) => {
                return IpcResponse::error(format!("Failed to stamp window identity: {error}"));
            }
        };
        if let Err(reason) = self.drain_pending_placement_work() {
            let _ = self.clear_ignore_identity(hwnd);
            self.request_idle_layout_reapply();
            return IpcResponse::error(format!("Window remains managed: {reason}"));
        }
        match self.read_ignore_identity(hwnd) {
            Ok(Some(live)) if live == token => {}
            Ok(_) | Err(IdentityReadError::Gone) => {
                return self.abandon_stale_unmanage(hwnd);
            }
            Err(IdentityReadError::Transient(error)) => {
                self.request_idle_layout_reapply();
                return IpcResponse::error(format!("Window remains managed: {error}"));
            }
        }

        // Restore first so a detected failure keeps unfinished drag/resize
        // tracking. Snapshot after cancel so peer reflow sees post-cancel layout.
        if let Err(error) = self.restore_unmanaged_geometry(hwnd) {
            let _ = self.clear_ignore_identity(hwnd);
            // SetWindowPos is not transactional. Retry placement rather than
            // claiming the window was released.
            self.request_idle_layout_reapply();
            return IpcResponse::error(format!("Window remains managed: {error}"));
        }
        self.cancel_matching_unfinished_move_size_ui(hwnd);
        let snapshot = self.snapshot_layout();
        let monitor_identity = self.ignore_monitor_identity(hwnd);
        let was_tiled = self.remove_managed_membership(hwnd);
        self.release_unmanaged_native_state(hwnd);
        let (process_id, class_name) = self
            .lookup_window_info(hwnd)
            .map(|info| (info.process_id, info.class_name))
            .unwrap_or((0, String::new()));
        self.temporary_ignores.insert(
            hwnd,
            TemporaryIgnoreEntry {
                token,
                process_id,
                class_name: class_name.clone(),
                monitor_identity,
            },
        );
        match self.reflow_without_focus_resync(hwnd, was_tiled, snapshot) {
            Ok(()) => {
                info!(
                    "Temporarily ignored window {} (pid {} class {})",
                    hwnd,
                    process_id,
                    log_text::name(&class_name)
                );
                IpcResponse::Ok
            }
            Err(error) => {
                IpcResponse::error(format!("Window was unmanaged but layout failed: {error}"))
            }
        }
    }

    fn readmit_temporarily_ignored(&mut self, hwnd: u64) -> IpcResponse {
        let Some(entry) = self.temporary_ignores.get(&hwnd).cloned() else {
            return IpcResponse::error(
                "Foreground window is not managed and is not temporarily ignored",
            );
        };
        match self.read_ignore_identity(hwnd) {
            Ok(Some(token)) if token == entry.token => {}
            Ok(Some(_)) | Ok(None) | Err(IdentityReadError::Gone) => {
                self.retire_stale_temporary_ignore(hwnd, entry.token);
                return IpcResponse::error(
                    "Foreground window is not the ignored lifetime and was not re-admitted",
                );
            }
            Err(IdentityReadError::Transient(error)) => {
                return IpcResponse::error(format!("Window remains ignored: {error}"));
            }
        }
        if let Err(reason) = self.drain_pending_placement_work() {
            self.request_idle_layout_reapply();
            return IpcResponse::error(format!("Window remains ignored: {reason}"));
        }
        let outcome = self.try_admit_window(hwnd, AdmissionKind::ExplicitReadmit);
        match outcome {
            AdmitOutcome::Admitted | AdmitOutcome::AlreadyManaged => {
                self.commit_readmit(hwnd);
                IpcResponse::Ok
            }
            AdmitOutcome::AdmittedPlacementFailed => {
                self.commit_readmit(hwnd);
                IpcResponse::error(
                    "Window was re-admitted but layout failed; it remains managed and is no longer ignored",
                )
            }
            other => {
                self.request_idle_layout_reapply();
                IpcResponse::error(format!(
                    "Window remains ignored: {}",
                    readmit_failure_reason(other)
                ))
            }
        }
    }

    fn ignore_monitor_identity(&self, hwnd: u64) -> Option<IgnoreMonitorIdentity> {
        let (monitor_id, _) = self.find_window_workspace(hwnd)?;
        let monitor = self.monitors.get(&monitor_id)?;
        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        Some(IgnoreMonitorIdentity {
            id: monitor_id,
            name: monitor.device_name.clone(),
            path: MonitorIdentities::new(&monitors)
                .usable_path(monitor)
                .map(str::to_owned),
            learned_path: None,
            handle_observed_absent: false,
            continuity: PathedContinuity::Live,
        })
    }

    pub(crate) fn update_ignore_monitor_identities(
        &mut self,
        new_monitors: &[leopardwm_platform_win32::MonitorInfo],
        assignments: &std::collections::HashMap<MonitorId, AssignedSource>,
    ) {
        let identities = MonitorIdentities::new(new_monitors);
        for entry in self.temporary_ignores.values_mut() {
            let Some(identity) = entry.monitor_identity.as_mut() else {
                continue;
            };
            if identity.path.is_some() {
                let mut handle_present =
                    new_monitors.iter().any(|monitor| monitor.id == identity.id);
                let confirmed_path_monitor = new_monitors
                    .iter()
                    .find(|monitor| identities.usable_path(monitor) == identity.path.as_deref());
                if let Some(monitor) = confirmed_path_monitor {
                    identity.id = monitor.id;
                    identity.handle_observed_absent = false;
                    identity.continuity = PathedContinuity::Live;
                    continue;
                }
                if identity.continuity != PathedContinuity::Disconnected
                    && !handle_present
                    && !identity.handle_observed_absent
                {
                    if let Some(&new_id) = assignments.iter().find_map(|(new_id, source)| {
                        matches!(source, AssignedSource::Live(old_id) if *old_id == identity.id)
                            .then_some(new_id)
                    }) {
                        identity.id = new_id;
                        handle_present = true;
                    }
                }
                if !handle_present {
                    identity.handle_observed_absent = true;
                    if identity.continuity == PathedContinuity::MissingOnRetainedHandle {
                        identity.continuity = PathedContinuity::Disconnected;
                    }
                }
                if identity.continuity == PathedContinuity::MissingOnRetainedHandle {
                    if handle_present
                        && identities.match_live_identity(&identity.name, identity.path.as_deref())
                            == Some(identity.id)
                    {
                        identity.continuity = PathedContinuity::Live;
                    }
                } else if identity.continuity == PathedContinuity::Live
                    && identities
                        .match_live_identity(&identity.name, identity.path.as_deref())
                        .is_none()
                {
                    identity.continuity = if identity.handle_observed_absent || !handle_present {
                        PathedContinuity::Disconnected
                    } else {
                        PathedContinuity::MissingOnRetainedHandle
                    };
                }
                continue;
            }
            if identity.handle_observed_absent {
                continue;
            }
            match new_monitors
                .iter()
                .find(|monitor| monitor.id == identity.id)
            {
                Some(monitor) if monitor.device_name == identity.name => {
                    if let Some(path) = identities.usable_path(monitor) {
                        identity.learned_path = Some(path.to_owned());
                    }
                }
                Some(_) => {}
                None => identity.handle_observed_absent = true,
            }
        }
    }

    fn commit_readmit(&mut self, hwnd: u64) {
        let original_monitor = self
            .temporary_ignores
            .get(&hwnd)
            .and_then(|entry| entry.monitor_identity.as_ref());
        let current_monitor = self.find_window_workspace(hwnd).map(|(id, _)| id);
        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        let matched_monitor = original_monitor.and_then(|original| {
            let identities = MonitorIdentities::new(&monitors);
            let use_detached = match original.continuity {
                PathedContinuity::Live => false,
                PathedContinuity::MissingOnRetainedHandle => current_monitor != Some(original.id),
                PathedContinuity::Disconnected => true,
            };
            let matched = if use_detached {
                identities.match_detached_identity(&original.name, original.path.as_deref())
            } else {
                identities.match_live_identity(&original.name, original.path.as_deref())
            };
            matched.or_else(|| {
                original
                    .learned_path
                    .as_deref()
                    .and_then(|path| identities.match_live_identity(&original.name, Some(path)))
            })
        });
        if !matched_monitor
            .zip(current_monitor)
            .is_some_and(|(original, current)| original == current)
        {
            self.forget_stashed_windows(&[hwnd]);
        }
        self.temporary_ignores.remove(&hwnd);
        let _ = self.clear_ignore_identity(hwnd);
        self.adopt_os_foreground_without_stealing_focus(hwnd);
        info!("Re-admitted temporarily ignored window {}", hwnd);
        self.request_save_if_changed();
    }

    fn adopt_os_foreground_without_stealing_focus(&mut self, hwnd: u64) {
        let Some((monitor_id, _)) = self.find_window_workspace(hwnd) else {
            return;
        };
        self.focused_monitor = monitor_id;
        self.previous_focused_hwnd = Some(hwnd);
        self.last_focus_change_at = Some(std::time::Instant::now());
        self.show_border(hwnd);
        self.broadcast_focused_window_if_changed(monitor_id as i64, Some(hwnd));
    }

    fn abandon_stale_unmanage(&mut self, hwnd: u64) -> IpcResponse {
        self.cancel_matching_unfinished_move_size_ui(hwnd);
        let snapshot = self.snapshot_layout();
        let was_tiled = self.remove_managed_membership(hwnd);
        self.forget_managed_metadata(hwnd);
        let layout_result = self.reflow_without_focus_resync(hwnd, was_tiled, snapshot);
        let mut message =
            "Foreground window is no longer the stamped lifetime and was not ignored".to_string();
        if let Err(error) = layout_result {
            message = format!("{message}; layout failed: {error}");
        }
        IpcResponse::error(message)
    }

    pub(crate) fn reflow_without_focus_resync(
        &mut self,
        hwnd: u64,
        was_tiled: bool,
        mut snapshot: std::collections::HashMap<u64, leopardwm_core_layout::Rect>,
    ) -> Result<(), String> {
        if was_tiled {
            snapshot.remove(&hwnd);
            if self.start_layout_transition(snapshot) {
                if let Some(ref mut transition) = self.layout_transition {
                    transition.suppress_landing_focus_resync = true;
                }
            }
        }
        match self.apply_layout() {
            Ok(LayoutApplyOutcome::Completed) => Ok(()),
            Ok(LayoutApplyOutcome::DeferredByRecoveryBarrier) => {
                Err("Layout reflow remains pending while animation placement finishes".into())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    pub(crate) fn request_idle_layout_reapply(&mut self) {
        self.pending_idle_layout_reapply = true;
        self.idle_layout_reapply_failures = 0;
        let _ = self.try_consume_idle_layout_reapply();
    }

    pub(crate) fn try_consume_idle_layout_reapply(&mut self) -> IdleLayoutReapply {
        if !self.pending_idle_layout_reapply {
            return IdleLayoutReapply::NotPending;
        }
        self.reap_finished_pending_apply_workers();
        if !self.pending_apply_workers.is_empty() {
            return IdleLayoutReapply::Waiting;
        }
        if !self.animation_placement_worker_is_idle() {
            return IdleLayoutReapply::Waiting;
        }
        if self.paused {
            return IdleLayoutReapply::Paused;
        }
        let recovery_animation_landing = !self
            .apply_worker_cancelled
            .load(std::sync::atomic::Ordering::SeqCst)
            && self.settle_interrupted_animations_for_recovery();
        let requires_post_animation_nudge =
            recovery_animation_landing || self.post_animation_nudge_pending;
        if recovery_animation_landing {
            self.post_animation_nudge_pending = true;
        }
        match self.apply_layout() {
            Ok(LayoutApplyOutcome::Completed) => {}
            Ok(LayoutApplyOutcome::DeferredByRecoveryBarrier) => return IdleLayoutReapply::Waiting,
            Err(error) => {
                if requires_post_animation_nudge {
                    self.post_animation_nudge_pending = true;
                }
                self.idle_layout_reapply_failures =
                    self.idle_layout_reapply_failures.saturating_add(1);
                if self.idle_layout_reapply_failures >= MAX_IDLE_LAYOUT_REAPPLY_FAILURES {
                    warn!(
                        "Deferring temporary-ignore layout recovery after {} failed attempts: {}",
                        self.idle_layout_reapply_failures, error
                    );
                } else {
                    warn!(
                        "Temporary-ignore layout recovery attempt {} failed; retrying: {}",
                        self.idle_layout_reapply_failures, error
                    );
                }
                return IdleLayoutReapply::Failed {
                    message: error.to_string(),
                };
            }
        }
        if !self.pending_idle_layout_reapply {
            IdleLayoutReapply::Applied
        } else if self.paused {
            IdleLayoutReapply::Paused
        } else {
            IdleLayoutReapply::Waiting
        }
    }

    pub(crate) fn idle_layout_reapply_timer_needed(&self) -> bool {
        self.pending_idle_layout_reapply
            && !self.paused
            && self.idle_layout_reapply_failures < MAX_IDLE_LAYOUT_REAPPLY_FAILURES
    }

    pub(crate) fn animation_placement_worker_is_idle(&self) -> bool {
        self.animation_worker_control
            .as_ref()
            .is_none_or(|control| control.wait_for_barrier(std::time::Duration::from_millis(1)))
    }

    fn remove_managed_membership(&mut self, hwnd: u64) -> bool {
        let Some((monitor_id, ws_idx)) = self.find_window_workspace(hwnd) else {
            return false;
        };
        let viewport_width = self.viewport_width_for(monitor_id);
        let mut was_tiled = false;
        if let Some(workspace) = self
            .workspaces
            .get_mut(&monitor_id)
            .and_then(|workspaces| workspaces.get_mut(ws_idx))
        {
            if workspace.is_floating(hwnd) {
                workspace.remove_floating(hwnd);
            } else if workspace.remove_window(hwnd).is_ok() {
                was_tiled = true;
                workspace.ensure_focused_visible_animated(viewport_width);
            }
        }
        was_tiled
    }

    fn forget_managed_metadata(&mut self, hwnd: u64) {
        self.snap_disabled_hwnds.remove(&hwnd);
        self.window_managed_at.remove(&hwnd);
        self.take_managed_lifetime_token(hwnd);
        self.window_last_maximized_at.remove(&hwnd);
        self.application_fullscreen.remove(&hwnd);
        self.last_placed_layout_rects.remove(&hwnd);
        self.clear_physical_window_state(hwnd);
        self.sticky_windows.remove(&hwnd);
        self.scratchpad_on_window_destroyed(hwnd);
        leopardwm_platform_win32::snapshot::snapshot_remove(hwnd);
        self.tab_title_overrides.remove(&hwnd);
        if self.previous_focused_hwnd == Some(hwnd) {
            self.hide_border();
            self.previous_focused_hwnd = None;
            let monitor = self.focused_monitor as i64;
            self.broadcast_focused_window_if_changed(monitor, None);
        }
    }

    pub(crate) fn restore_unmanaged_geometry(&mut self, hwnd: u64) -> Result<(), String> {
        #[cfg(not(test))]
        {
            leopardwm_platform_win32::restore_window_moved_offscreen(hwnd)
                .map(|_| ())
                .map_err(|error| error.to_string())
        }
        #[cfg(test)]
        {
            let _ = hwnd;
            match self.injected_native_restore_error.take() {
                Some(error) => Err(error),
                None => Ok(()),
            }
        }
    }

    pub(crate) fn release_unmanaged_native_state(&mut self, hwnd: u64) {
        self.restore_snap_for_window(hwnd);
        self.release_departing_hwnd_ghost(hwnd);
        leopardwm_platform_win32::taskbar::taskbar_show(hwnd);
        #[cfg(not(test))]
        leopardwm_platform_win32::dwm_uncloak_window(hwnd);
        #[cfg(test)]
        self.injected_native_uncloak_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.forget_managed_metadata(hwnd);
        self.update_tab_strip();
    }

    fn retire_stale_temporary_ignore(&mut self, hwnd: u64, token: u64) {
        self.forget_recycled_temporary_ignore_caches(hwnd);
        self.remove_temporary_ignore_if_token(hwnd, token);
    }

    fn forget_recycled_temporary_ignore_caches(&mut self, hwnd: u64) {
        self.overview_icon_cache.remove(&hwnd);
        self.hidden_column_widths.remove(&hwnd);
        self.move_origins.remove(&hwnd);
        for origin in self.move_origins.values_mut() {
            if origin.sibling == Some(hwnd) {
                origin.sibling = None;
            }
        }
        self.floating_focus.retain(|_, focused| *focused != hwnd);
        leopardwm_platform_win32::taskbar::taskbar_forget(hwnd);
        leopardwm_platform_win32::clear_suspected_oversize(hwnd);
        for layout in self.stashed_monitor_layouts.values_mut() {
            for workspace in &mut layout.workspaces {
                let _ = workspace.remove_window(hwnd);
                workspace.remove_floating(hwnd);
            }
        }
        self.stashed_monitor_layouts.retain(|_, layout| {
            layout.workspaces.iter().any(|workspace| {
                workspace.window_count() > 0 || !workspace.floating_windows().is_empty()
            })
        });
    }

    fn remove_temporary_ignore_if_token(&mut self, hwnd: u64, token: u64) {
        if self
            .temporary_ignores
            .get(&hwnd)
            .is_some_and(|current| current.token == token)
        {
            self.temporary_ignores.remove(&hwnd);
        }
    }

    fn stamp_ignore_identity(&mut self, hwnd: u64) -> Result<u64, String> {
        #[cfg(test)]
        {
            if let Some(error) = self.injected_identity_stamp_error.take() {
                return Err(error);
            }
            let token = self.next_injected_lifetime_token;
            self.next_injected_lifetime_token = self.next_injected_lifetime_token.saturating_add(1);
            if self.next_injected_lifetime_token == 0 {
                self.next_injected_lifetime_token = 1;
            }
            self.injected_lifetime_tokens.insert(hwnd, token);
            Ok(token)
        }
        #[cfg(not(test))]
        leopardwm_platform_win32::stamp_window_lifetime_token(hwnd)
            .map_err(|error| error.to_string())
    }

    fn read_ignore_identity(&self, hwnd: u64) -> Result<Option<u64>, IdentityReadError> {
        #[cfg(test)]
        {
            self.injected_identity_read_count
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if let Some(override_value) = &self.injected_identity_read_override {
                return override_value.clone();
            }
            if let Some(error) = &self.injected_identity_read_error {
                return Err(error.clone());
            }
            Ok(self.injected_lifetime_tokens.get(&hwnd).copied())
        }
        #[cfg(not(test))]
        match leopardwm_platform_win32::read_window_lifetime_token(hwnd) {
            Ok(token) => Ok(token),
            Err(Win32Error::WindowNotFound(_)) => Err(IdentityReadError::Gone),
            // GetPropW is handle-or-NULL and does not document GetLastError/UIPI
            // failure. This arm is for other Win32Error variants on the public
            // read signature, and for injected tests.
            Err(error) => Err(IdentityReadError::Transient(error.to_string())),
        }
    }

    fn clear_ignore_identity(&mut self, hwnd: u64) -> Result<(), String> {
        #[cfg(test)]
        {
            if let Some(error) = self.injected_identity_clear_error.take() {
                return Err(error);
            }
            self.injected_lifetime_tokens.remove(&hwnd);
            Ok(())
        }
        #[cfg(not(test))]
        leopardwm_platform_win32::clear_window_lifetime_token(hwnd)
            .map_err(|error| error.to_string())
    }
}

fn readmit_failure_reason(outcome: AdmitOutcome) -> &'static str {
    match outcome {
        AdmitOutcome::PersistentIgnore => "persistent Ignore rule",
        AdmitOutcome::ElevationBlocked => "elevation blocked",
        AdmitOutcome::DialogLike => "window is ineligible",
        AdmitOutcome::NoWindowInfo => "window info is unavailable",
        AdmitOutcome::TopmostPopup => "window is a topmost notification popup",
        AdmitOutcome::InsertFailed => "admission failed",
        AdmitOutcome::ShellCloaked => "window is shell-cloaked",
        AdmitOutcome::TransientConsoleHost => "transient console host",
        AdmitOutcome::TransientSuppressed => "window is transiently suppressed",
        AdmitOutcome::GatedIgnored => "window is temporarily ignored",
        AdmitOutcome::Admitted
        | AdmitOutcome::AlreadyManaged
        | AdmitOutcome::AdmittedPlacementFailed => "unexpected admission success",
    }
}
