//! Which floating windows sit in the always-on-top layer.
//!
//! The daemon only decides the set. Every write that makes a window topmost
//! goes through the platform's single writer, and only the event-loop thread
//! under the `AppState` lock asks it to promote.

use crate::event_handler::detect_application_fullscreen;
use crate::events::DaemonEvent;
use crate::state::AppState;
use leopardwm_core_layout::{Rect, Workspace};
use leopardwm_platform_win32::floating_topmost::{FloatTarget, Report};
use leopardwm_platform_win32::MonitorId;
use std::collections::HashSet;

/// The only calls into the platform's topmost writer. Tests substitute inert
/// ones, so no daemon test can promote a real window.
#[cfg(not(test))]
mod platform {
    pub(super) use leopardwm_platform_win32::floating_topmost::{adopt_orphans, reconcile};
}

#[cfg(test)]
pub(crate) mod platform {
    use super::{FloatTarget, Report};
    use std::cell::RefCell;

    thread_local! {
        static REQUESTS: RefCell<Vec<(Vec<FloatTarget>, bool)>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn reconcile(desired: &[FloatTarget], verify: bool, _reason: &str) -> Report {
        REQUESTS.with(|requests| requests.borrow_mut().push((desired.to_vec(), verify)));
        Report::default()
    }

    pub(crate) fn adopt_orphans() {}

    /// The `(desired, verify)` pairs requested on this thread since the last call.
    pub(crate) fn take_requests() -> Vec<(Vec<FloatTarget>, bool)> {
        REQUESTS.with(|requests| std::mem::take(&mut *requests.borrow_mut()))
    }
}

/// What a look at the foreground window showed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ForegroundObservation {
    hwnd: u64,
    /// The monitor the window fullscreens, if it does.
    fullscreen_monitor: Option<MonitorId>,
}

/// OS facts about the foreground window; reading them is the observation's only Win32 work.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ForegroundProbe {
    pub(crate) hwnd: u64,
    pub(crate) chrome_rect: Option<Rect>,
    pub(crate) dwm_rect: Option<Rect>,
    pub(crate) zoomed: bool,
    pub(crate) shell_desktop: bool,
}

/// What the loop knows before it consumes an event, to decide afterwards
/// whether the floats need reconciling.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AfterEvent {
    reconciles: bool,
    animation_was_active: bool,
}

impl AfterEvent {
    /// Every event except an animation frame can change the desired set.
    pub(crate) fn before(event: &DaemonEvent, animation_active: bool) -> Self {
        Self {
            reconciles: !matches!(event, DaemonEvent::AnimationFrameApplied(_)),
            animation_was_active: animation_active,
        }
    }

    /// Frames skip the reconcile, so the frame that ends the animation owes one.
    pub(crate) fn reconciles(self, animation_active: bool) -> bool {
        self.reconciles || (self.animation_was_active && !animation_active)
    }
}

/// Keep verifying while an active float could become eligible without an
/// event, while the writer owns a window, or while it asked to be retried.
fn recheck_needed(candidates: bool, report: &Report) -> bool {
    candidates || report.owned > 0 || report.retry
}

impl AppState {
    fn floating_topmost_enabled(&self) -> bool {
        self.config.behavior.floating_above_tiled && self.config.behavior.track_focus_changes
    }

    /// Suppression is a level read from the overlay's own state, so no event
    /// has to release it.
    fn overview_up(&self) -> bool {
        self.overview_open
            || self
                .overview_overlay
                .as_ref()
                .is_some_and(|overlay| overlay.is_visible_or_closing())
    }

    fn floating_topmost_allowed(&self) -> bool {
        self.floating_topmost_enabled() && !self.paused && !self.overview_up()
    }

    /// Non-minimized floats of each present monitor's active workspace.
    fn active_floats(&self) -> Vec<(MonitorId, u64)> {
        let mut floats = Vec::new();
        for (&monitor, workspaces) in &self.workspaces {
            if !self.monitors.contains_key(&monitor) {
                continue;
            }
            let Some(workspace) = workspaces.get(self.active_workspace_idx(monitor)) else {
                continue;
            };
            floats.extend(
                workspace
                    .floating_windows()
                    .iter()
                    .map(|float| float.id)
                    .filter(|&id| !workspace.is_minimized(id))
                    .map(|id| (monitor, id)),
            );
        }
        floats
    }

    fn has_floating_topmost_candidate(&self) -> bool {
        self.floating_topmost_enabled()
            && self.workspaces.iter().any(|(monitor, workspaces)| {
                self.monitors.contains_key(monitor)
                    && workspaces
                        .get(self.active_workspace_idx(*monitor))
                        .is_some_and(|workspace| {
                            workspace
                                .floating_windows()
                                .iter()
                                .any(|float| !workspace.is_minimized(float.id))
                        })
            })
    }

    /// Monitors where a fullscreen window covers the floats' layer.
    fn topmost_suppressed_monitors(
        &self,
        foreground: Option<ForegroundObservation>,
    ) -> HashSet<MonitorId> {
        let mut suppressed = HashSet::new();
        for (&monitor, workspaces) in &self.workspaces {
            if workspaces
                .get(self.active_workspace_idx(monitor))
                .is_some_and(Workspace::is_fullscreen)
            {
                suppressed.insert(monitor);
            }
        }
        suppressed.extend(foreground.and_then(|observed| observed.fullscreen_monitor));
        for (&hwnd, session) in &self.application_fullscreen {
            // The fresh observation of the foreground window replaces its recorded session.
            if foreground.is_some_and(|observed| observed.hwnd == hwnd) {
                continue;
            }
            let Some((owner, index)) = self.find_window_workspace(hwnd) else {
                continue;
            };
            let covering = index == self.active_workspace_idx(owner)
                && self.monitors.contains_key(&owner)
                && !self.workspaces[&owner][index].is_minimized(hwnd)
                && !self.is_physically_parked(hwnd);
            if covering {
                suppressed.insert(session.monitor_id);
            }
        }
        suppressed
    }

    /// The floats that belong in the topmost layer, by id. Pure: no Win32 calls.
    pub(crate) fn desired_floating_topmost(
        &self,
        foreground: Option<ForegroundObservation>,
    ) -> Vec<FloatTarget> {
        if !self.floating_topmost_allowed() {
            return Vec::new();
        }
        let suppressed = self.topmost_suppressed_monitors(foreground);
        let mut desired: Vec<_> = self
            .active_floats()
            .into_iter()
            .filter(|(monitor, id)| {
                !suppressed.contains(monitor) && !self.is_physically_parked(*id)
            })
            .filter_map(|(_, id)| {
                let lifetime = *self.managed_lifetime_tokens.get(&id)?;
                Some(FloatTarget { id, lifetime })
            })
            .collect();
        desired.sort_unstable_by_key(|target| target.id);
        desired
    }

    /// Classify the foreground window: does it fullscreen a monitor?
    fn observe_foreground(&self, probe: ForegroundProbe) -> ForegroundObservation {
        let session = match self.find_window_workspace(probe.hwnd) {
            Some((monitor, index)) => (index == self.active_workspace_idx(monitor))
                .then(|| {
                    self.observe_application_fullscreen(
                        probe.hwnd,
                        probe.chrome_rect,
                        probe.dwm_rect,
                        probe.zoomed,
                    )
                })
                .flatten(),
            None => (!probe.shell_desktop)
                .then(|| {
                    detect_application_fullscreen(
                        self.monitors.values(),
                        probe.chrome_rect,
                        probe.dwm_rect,
                        probe.zoomed,
                    )
                })
                .flatten(),
        };
        ForegroundObservation {
            hwnd: probe.hwnd,
            fullscreen_monitor: session.map(|session| session.monitor_id),
        }
    }

    #[cfg(not(test))]
    fn read_foreground_hwnd(&self) -> Option<u64> {
        leopardwm_platform_win32::get_foreground_window()
    }

    #[cfg(test)]
    fn read_foreground_hwnd(&self) -> Option<u64> {
        self.injected_topmost_foreground.map(|probe| probe.hwnd)
    }

    #[cfg(not(test))]
    fn read_foreground_probe(&self, hwnd: u64) -> ForegroundProbe {
        let (chrome_rect, dwm_rect) = self.application_fullscreen_geometry(hwnd);
        ForegroundProbe {
            hwnd,
            chrome_rect,
            dwm_rect,
            zoomed: leopardwm_platform_win32::is_window_maximized(hwnd),
            shell_desktop: leopardwm_platform_win32::is_shell_desktop_window(hwnd),
        }
    }

    #[cfg(test)]
    fn read_foreground_probe(&self, hwnd: u64) -> ForegroundProbe {
        self.injected_topmost_foreground
            .filter(|probe| probe.hwnd == hwnd)
            .unwrap_or(ForegroundProbe {
                hwnd,
                chrome_rect: None,
                dwm_rect: None,
                zoomed: false,
                shell_desktop: false,
            })
    }

    /// One foreground lookup per call; the rest of the observation is re-read
    /// only when the foreground window changed, the window moved or this is
    /// the periodic check.
    fn refresh_topmost_foreground(&mut self, tick: bool) -> Option<ForegroundObservation> {
        let hwnd = self.read_foreground_hwnd();
        let cached = self
            .topmost_foreground
            .filter(|observed| Some(observed.hwnd) == hwnd);
        self.topmost_foreground = match (hwnd, cached) {
            (Some(_), Some(observed)) if !tick => Some(observed),
            (Some(hwnd), _) => {
                let probe = self.read_foreground_probe(hwnd);
                Some(self.observe_foreground(probe))
            }
            (None, _) => None,
        };
        self.topmost_foreground
    }

    /// A move or resize of the foreground window can enter or leave fullscreen
    /// (F11) without changing which window is foreground.
    pub(crate) fn invalidate_topmost_foreground(&mut self, hwnd: u64) {
        if self
            .topmost_foreground
            .is_some_and(|observed| observed.hwnd == hwnd)
        {
            self.topmost_foreground = None;
        }
    }

    /// Bring the topmost layer in line with the desired set. `tick` is the
    /// periodic check, which also re-reads what the platform owns.
    pub(crate) fn reconcile_floating_topmost(&mut self, tick: bool) {
        let candidates = self.has_floating_topmost_candidate();
        if !candidates
            && !self.topmost_recheck
            && self.topmost_memo.as_ref().is_none_or(Vec::is_empty)
        {
            return;
        }
        let foreground = if self.floating_topmost_allowed() {
            self.refresh_topmost_foreground(tick)
        } else {
            self.topmost_foreground = None;
            None
        };
        let desired = self.desired_floating_topmost(foreground);
        if !tick && desired.as_slice() == self.topmost_memo.as_deref().unwrap_or_default() {
            self.topmost_recheck |= candidates;
            return;
        }
        let report = platform::reconcile(&desired, tick, if tick { "verify" } else { "change" });
        self.topmost_recheck = recheck_needed(candidates, &report);
        self.topmost_memo = Some(desired);
    }

    /// Demote everything for a path that keeps the daemon running. Call it
    /// before the path's geometry work.
    pub(crate) fn demote_all_floating_topmost(&mut self, reason: &str) {
        let report = platform::reconcile(&[], false, reason);
        self.topmost_recheck = recheck_needed(self.has_floating_topmost_candidate(), &report);
        self.topmost_memo = None;
    }

    /// Take over the records an earlier daemon left behind. The next
    /// reconcile demotes them once their owners answer.
    pub(crate) fn adopt_orphaned_floating_topmost(&mut self) {
        platform::adopt_orphans();
        self.topmost_recheck = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation_worker::FrameResult;
    use crate::config::{Config, WindowAction, WindowRule};
    use crate::state::{ApplicationFullscreenState, TestApplyPlacementsBehavior};
    use leopardwm_platform_win32::{MonitorInfo, WindowEvent, WindowInfo};
    use std::time::Duration;

    const MONITOR_1: Rect = Rect {
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
    };

    fn monitor(id: MonitorId, rect: Rect, primary: bool) -> MonitorInfo {
        MonitorInfo {
            monitor_path: None,
            id,
            rect,
            work_area: Rect::new(rect.x, rect.y, rect.width, rect.height - 40),
            is_primary: primary,
            device_name: format!("DISPLAY{id}"),
            scale_factor: 1.0,
        }
    }

    fn two_monitors() -> Vec<MonitorInfo> {
        vec![
            monitor(1, MONITOR_1, true),
            monitor(2, Rect::new(1920, 0, 1920, 1080), false),
        ]
    }

    /// Monitor 1 shows tile 100 with floats 200 and 300; its inactive workspace
    /// holds float 400. Monitor 2 shows tile 600 with float 500.
    fn float_state() -> AppState {
        let mut config = Config::default();
        config.behavior.floating_above_tiled = true;
        let mut state = AppState::new_with_config(config, two_monitors());
        state.paused = false;
        let first = &mut state.workspaces.get_mut(&1).unwrap()[0];
        first.insert_window(100, None).unwrap();
        first
            .add_floating(200, Rect::new(10, 10, 300, 300))
            .unwrap();
        first
            .add_floating(300, Rect::new(20, 20, 300, 300))
            .unwrap();
        state.ensure_workspace_exists(1, 2);
        state.workspaces.get_mut(&1).unwrap()[1]
            .add_floating(400, Rect::new(30, 30, 300, 300))
            .unwrap();
        let second = &mut state.workspaces.get_mut(&2).unwrap()[0];
        second.insert_window(600, None).unwrap();
        second
            .add_floating(500, Rect::new(2000, 30, 300, 300))
            .unwrap();
        for id in [200, 300, 400, 500] {
            state.managed_lifetime_tokens.insert(id, id * 10);
        }
        state
    }

    fn remove_all_floats(state: &mut AppState) {
        for workspaces in state.workspaces.values_mut() {
            for workspace in workspaces {
                let ids: Vec<_> = workspace.floating_windows().iter().map(|f| f.id).collect();
                for id in ids {
                    assert!(workspace.remove_floating(id));
                }
            }
        }
    }

    fn memo_ids(state: &AppState) -> Vec<u64> {
        state
            .topmost_memo
            .iter()
            .flatten()
            .map(|target| target.id)
            .collect()
    }

    fn desired_ids(state: &AppState, foreground: Option<ForegroundObservation>) -> Vec<u64> {
        state
            .desired_floating_topmost(foreground)
            .iter()
            .map(|target| target.id)
            .collect()
    }

    fn session(monitor_id: MonitorId) -> ApplicationFullscreenState {
        ApplicationFullscreenState {
            monitor_id,
            rect: MONITOR_1,
        }
    }

    fn observed(hwnd: u64, fullscreen_monitor: Option<MonitorId>) -> ForegroundObservation {
        ForegroundObservation {
            hwnd,
            fullscreen_monitor,
        }
    }

    fn probe(hwnd: u64, chrome_rect: Option<Rect>) -> ForegroundProbe {
        ForegroundProbe {
            hwnd,
            chrome_rect,
            dwm_rect: None,
            zoomed: false,
            shell_desktop: false,
        }
    }

    #[test]
    fn desired_set_is_the_active_floats_with_recorded_identity_sorted_by_id() {
        // Protects the set contents: active-workspace floats only, each with the lifetime recorded at admission.
        let mut state = float_state();
        assert_eq!(
            state.desired_floating_topmost(None),
            vec![
                FloatTarget {
                    id: 200,
                    lifetime: 2000
                },
                FloatTarget {
                    id: 300,
                    lifetime: 3000
                },
                FloatTarget {
                    id: 500,
                    lifetime: 5000
                },
            ]
        );
        state.workspaces.get_mut(&1).unwrap()[0].mark_minimized(300);
        state.managed_lifetime_tokens.remove(&500);
        assert_eq!(desired_ids(&state, None), vec![200]);
    }

    #[test]
    fn fullscreen_suppresses_a_monitor_only_through_its_active_workspace() {
        // Protects B4: fullscreen on an inactive workspace must not demote the active workspace's floats.
        let mut state = float_state();
        let hidden = &mut state.workspaces.get_mut(&1).unwrap()[1];
        hidden.insert_window(700, None).unwrap();
        hidden.toggle_fullscreen();
        assert_eq!(desired_ids(&state, None), vec![200, 300, 500]);
        state.set_active_workspace_with_history(1, 1);
        assert_eq!(desired_ids(&state, None), vec![500]);
        state.set_active_workspace_with_history(1, 0);
        assert_eq!(desired_ids(&state, None), vec![200, 300, 500]);
    }

    #[test]
    fn recorded_session_suppresses_only_while_its_window_is_visible_on_an_active_workspace() {
        // Protects R8: a hidden session on an inactive workspace must not suppress active floats.
        let mut state = float_state();
        state.workspaces.get_mut(&1).unwrap()[1]
            .insert_window(700, None)
            .unwrap();
        state.application_fullscreen.insert(700, session(1));
        state.set_active_workspace_with_history(1, 1);
        assert_eq!(desired_ids(&state, None), vec![500]);
        state.set_active_workspace_with_history(1, 0);
        assert_eq!(desired_ids(&state, None), vec![200, 300, 500]);
    }

    #[test]
    fn session_suppresses_the_monitor_it_covers_not_the_one_that_owns_it() {
        // Protects round-3 item 8: a window owned on monitor A that fullscreens monitor B suppresses B only.
        let mut state = float_state();
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(700, None)
            .unwrap();
        state.application_fullscreen.insert(700, session(1));
        assert_eq!(desired_ids(&state, None), vec![500]);
        state.application_fullscreen.insert(700, session(2));
        assert_eq!(desired_ids(&state, None), vec![200, 300]);
    }

    #[test]
    fn fresh_foreground_observation_replaces_the_recorded_session_in_both_directions() {
        // Protects round-3 item 6: F11 entry suppresses at once and F11 exit releases despite a stale session.
        let mut state = float_state();
        assert_eq!(desired_ids(&state, Some(observed(100, Some(1)))), vec![500]);
        assert_eq!(
            desired_ids(&state, Some(observed(100, None))),
            vec![200, 300, 500]
        );
        state.application_fullscreen.insert(100, session(1));
        assert_eq!(desired_ids(&state, Some(observed(600, None))), vec![500]);
        assert_eq!(
            desired_ids(&state, Some(observed(100, None))),
            vec![200, 300, 500]
        );
    }

    #[test]
    fn unmanaged_fullscreen_foreground_suppresses_but_the_shell_desktop_does_not() {
        // Protects B5 and R9: a fullscreen app demotes floats, clicking the desktop does not.
        let state = float_state();
        let fullscreen = probe(900, Some(MONITOR_1));
        let app = state.observe_foreground(fullscreen);
        assert_eq!(app.fullscreen_monitor, Some(1));
        assert_eq!(desired_ids(&state, Some(app)), vec![500]);
        let desktop = state.observe_foreground(ForegroundProbe {
            shell_desktop: true,
            ..fullscreen
        });
        assert_eq!(desktop.fullscreen_monitor, None);
        assert_eq!(desired_ids(&state, Some(desktop)), vec![200, 300, 500]);
        let windowed = state.observe_foreground(probe(900, Some(Rect::new(100, 100, 800, 600))));
        assert_eq!(windowed.fullscreen_monitor, None);
    }

    #[test]
    fn monitor_sized_tile_is_not_fullscreen_but_a_narrower_tile_at_monitor_size_is() {
        // Protects the tile-versus-fullscreen test: a tile that fills the monitor by layout must not demote floats.
        for (tile_width, fullscreen) in [(1920, false), (960, true)] {
            let mut config = Config::default();
            config.behavior.floating_above_tiled = true;
            config.layout.gap = 0;
            config.layout.outer_gap_left = 0;
            config.layout.outer_gap_right = 0;
            config.layout.outer_gap_top = 0;
            config.layout.outer_gap_bottom = 0;
            let mut monitors = two_monitors();
            monitors[0].work_area = monitors[0].rect;
            let mut state = AppState::new_with_config(config, monitors);
            state.paused = false;
            state.workspaces.get_mut(&1).unwrap()[0]
                .insert_window(100, Some(tile_width))
                .unwrap();
            assert_eq!(
                state.compute_window_layout_rect(100),
                Some(Rect::new(0, 0, tile_width, 1080))
            );
            let observation = state.observe_foreground(probe(100, Some(MONITOR_1)));
            assert_eq!(
                observation.fullscreen_monitor.is_some(),
                fullscreen,
                "tile width {tile_width}"
            );
        }
    }

    #[test]
    fn managed_foreground_on_an_inactive_workspace_never_suppresses() {
        // Protects B4 for the foreground window: only a window on an active workspace covers the floats.
        let mut state = float_state();
        let hidden = &mut state.workspaces.get_mut(&1).unwrap()[1];
        hidden.insert_window(700, None).unwrap();
        let fullscreen = probe(700, Some(MONITOR_1));
        state.set_active_workspace_with_history(1, 1);
        assert_eq!(
            state.observe_foreground(fullscreen).fullscreen_monitor,
            Some(1)
        );
        state.set_active_workspace_with_history(1, 0);
        assert_eq!(
            state.observe_foreground(fullscreen).fullscreen_monitor,
            None
        );
    }

    #[test]
    fn desired_set_is_empty_when_paused_off_untracked_or_in_the_overview() {
        // Protects the suppression levels: each of these demotes every float.
        for case in ["paused", "option off", "tracking off", "overview"] {
            let mut state = float_state();
            assert_eq!(desired_ids(&state, None), vec![200, 300, 500], "{case}");
            match case {
                "paused" => state.paused = true,
                "option off" => state.config.behavior.floating_above_tiled = false,
                "tracking off" => state.config.behavior.track_focus_changes = false,
                _ => state.overview_open = true,
            }
            assert!(desired_ids(&state, None).is_empty(), "{case}");
        }
    }

    #[test]
    fn desired_set_ignores_the_apply_worker_latch() {
        // Protects the latch being the platform's job: a cancelled apply worker alone must not demote floats.
        let state = float_state();
        state
            .apply_worker_cancelled
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(desired_ids(&state, None), vec![200, 300, 500]);
    }

    #[test]
    fn only_animation_frames_skip_the_after_event_reconcile() {
        // Protects the trigger rule: every event reconciles except a frame, and the frame ending the animation does.
        let frame = || {
            DaemonEvent::AnimationFrameApplied(FrameResult {
                apply_result: Ok(()),
                frame_time: Duration::ZERO,
                width_violations: Vec::new(),
                height_violations: Vec::new(),
                maximized_skipped_window_ids: Vec::new(),
                physical_request_id: 0,
                physical_invalidation_id: 0,
                landings: Vec::new(),
            })
        };
        let events = [
            DaemonEvent::WindowEvent(WindowEvent::MovedOrResized(1)),
            DaemonEvent::WindowEvent(WindowEvent::Focused(1, 0)),
            DaemonEvent::PeriodicCheck,
            DaemonEvent::DisplayChangeSettled,
            DaemonEvent::HideSnapHint,
            DaemonEvent::PersistStateNow,
        ];
        for event in &events {
            for (was_active, active) in [(false, false), (true, true), (true, false)] {
                assert!(AfterEvent::before(event, was_active).reconciles(active));
            }
        }
        for (was_active, active, expected) in [
            (false, false, false),
            (true, true, false),
            (false, true, false),
            (true, false, true),
        ] {
            assert_eq!(
                AfterEvent::before(&frame(), was_active).reconciles(active),
                expected,
                "was {was_active}, now {active}"
            );
        }
    }

    #[test]
    fn recheck_continues_while_a_candidate_is_owned_or_retried() {
        // Protects C4: nothing owned and no retry must not stop the periodic check while a float could become eligible.
        let report = |owned, retry| Report {
            owned,
            retry,
            ..Report::default()
        };
        assert!(!recheck_needed(false, &report(0, false)));
        assert!(recheck_needed(true, &report(0, false)));
        assert!(recheck_needed(false, &report(1, false)));
        assert!(recheck_needed(false, &report(0, true)));
    }

    #[test]
    fn unchanged_set_costs_no_platform_call_until_the_periodic_check_verifies() {
        // Protects the memo: events with an unchanged set skip the writer, the tick always verifies.
        let mut state = float_state();
        platform::take_requests();
        state.reconcile_floating_topmost(false);
        state.reconcile_floating_topmost(false);
        let requests = platform::take_requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].0.len(), 3);
        assert!(!requests[0].1);
        state.reconcile_floating_topmost(true);
        let requests = platform::take_requests();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].1);
    }

    #[test]
    fn no_floats_means_no_platform_call() {
        // Protects the fast path: a session without floats pays a state scan only.
        let mut state = float_state();
        remove_all_floats(&mut state);
        platform::take_requests();
        state.reconcile_floating_topmost(false);
        state.reconcile_floating_topmost(true);
        assert!(platform::take_requests().is_empty());
        assert_eq!(state.topmost_memo, None);
    }

    #[test]
    fn turning_the_option_off_demotes_through_the_next_reconcile() {
        // Protects acceptance 2: disabling the option removes topmost from every float we set.
        let mut state = float_state();
        state.reconcile_floating_topmost(false);
        assert_eq!(state.topmost_memo.as_ref().map(Vec::len), Some(3));
        platform::take_requests();
        state.config.behavior.floating_above_tiled = false;
        state.reconcile_floating_topmost(false);
        assert_eq!(platform::take_requests(), vec![(Vec::new(), false)]);
        assert_eq!(state.topmost_memo, Some(Vec::new()));
    }

    #[test]
    fn pausing_and_releasing_demote_every_float_and_forget_the_memo() {
        // Protects acceptance 2: pause and release-all demote before any geometry work.
        for release in [false, true] {
            let mut state = float_state();
            state.reconcile_floating_topmost(false);
            assert!(state.topmost_memo.is_some());
            platform::take_requests();
            if release {
                state.release_all_windows().unwrap();
            } else {
                state.toggle_pause("test").unwrap();
            }
            assert!(state.paused);
            let requests = platform::take_requests();
            assert_eq!(requests.first(), Some(&(Vec::new(), false)), "{release}");
            assert_eq!(state.topmost_memo, None);
        }
    }

    #[test]
    fn apply_timeout_demotes_every_float_when_it_pauses_tiling() {
        // Protects acceptance 2: an apply timeout takes floats out of the layer before its recovery pass.
        let mut state = float_state();
        state.layout_apply_timeout = Duration::from_millis(10);
        for id in [100, 101] {
            state.injected_window_info.insert(
                id,
                WindowInfo {
                    hwnd: id,
                    title: format!("Tile {id}"),
                    class_name: "TileClass".into(),
                    process_id: 1000 + id as u32,
                    rect: Rect::new(100, 100, 800, 600),
                    visible: true,
                },
            );
        }
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(101, Some(800))
            .unwrap();
        state.injected_apply_placements_behavior = Some(
            TestApplyPlacementsBehavior::SleepAndSucceed(Duration::from_millis(40)),
        );
        state.reconcile_floating_topmost(false);
        assert_eq!(memo_ids(&state), vec![200, 300, 500]);
        platform::take_requests();

        assert!(state.apply_layout().is_err());
        assert!(state.paused);
        assert_eq!(
            platform::take_requests().first(),
            Some(&(Vec::new(), false))
        );
        assert_eq!(state.topmost_memo, None);
        for worker in std::mem::take(&mut state.pending_apply_workers) {
            worker.join().unwrap();
        }
    }

    #[test]
    fn adopted_orphans_are_resolved_even_when_no_float_exists() {
        // Protects C3: records left by a crashed daemon are demoted though the new session has no floats.
        let mut state = float_state();
        remove_all_floats(&mut state);
        platform::take_requests();
        state.reconcile_floating_topmost(true);
        assert!(platform::take_requests().is_empty());
        state.adopt_orphaned_floating_topmost();
        state.reconcile_floating_topmost(true);
        assert_eq!(platform::take_requests(), vec![(Vec::new(), true)]);
    }

    #[test]
    fn periodic_check_picks_up_a_fullscreen_that_ended_without_an_event() {
        // Protects C4: with nothing owned and an active candidate the tick still notices the fullscreen is gone.
        let mut state = float_state();
        state.injected_topmost_foreground = Some(probe(900, Some(MONITOR_1)));
        state.reconcile_floating_topmost(false);
        assert_eq!(memo_ids(&state), vec![500]);
        assert!(state.topmost_recheck);
        state.injected_topmost_foreground = Some(probe(900, Some(Rect::new(0, 0, 800, 600))));
        state.reconcile_floating_topmost(false);
        assert_eq!(memo_ids(&state), vec![500]);
        assert!(state.topmost_recheck);
        state.reconcile_floating_topmost(true);
        assert_eq!(state.topmost_memo.as_ref().map(Vec::len), Some(3));
    }

    #[test]
    fn moved_or_resized_foreground_window_refreshes_the_observation() {
        // Protects round-3 item 6: F11 in an already-focused tile suppresses floats at once, not on the next tick.
        let mut state = float_state();
        let tile = Rect::new(0, 0, 1920, 1040);
        state.injected_topmost_foreground = Some(probe(100, Some(tile)));
        state.reconcile_floating_topmost(false);
        assert_eq!(state.topmost_foreground, Some(observed(100, None)));
        assert_eq!(state.topmost_memo.as_ref().map(Vec::len), Some(3));

        state.injected_topmost_foreground = Some(probe(100, Some(MONITOR_1)));
        state.handle_window_event(WindowEvent::MovedOrResized(200));
        state.reconcile_floating_topmost(false);
        assert_eq!(state.topmost_foreground, Some(observed(100, None)));
        assert_eq!(state.topmost_memo.as_ref().map(Vec::len), Some(3));

        state.handle_window_event(WindowEvent::MovedOrResized(100));
        state.reconcile_floating_topmost(false);
        assert_eq!(state.topmost_foreground, Some(observed(100, Some(1))));
        assert_eq!(memo_ids(&state), vec![500]);
    }

    #[test]
    fn rule_change_admission_reaches_the_memo_through_the_after_event_step() {
        // Protects round-3 item 7: a float admitted by a later size or title change is promoted without another trigger.
        let mut config = Config::default();
        config.behavior.floating_above_tiled = true;
        config.behavior.focus_new_windows = false;
        config.window_rules = vec![
            WindowRule {
                match_class: Some("^QQClass$".into()),
                match_max_width: Some(400),
                match_max_height: Some(300),
                action: WindowAction::Ignore,
                ..Default::default()
            },
            WindowRule {
                match_class: Some("^QQClass$".into()),
                action: WindowAction::Float,
                ..Default::default()
            },
        ];
        let mut state = AppState::new_with_config(config, two_monitors());
        state.paused = false;
        let info = |width| WindowInfo {
            hwnd: 100,
            title: "QQ NT".into(),
            class_name: "QQClass".into(),
            process_id: std::process::id(),
            rect: Rect::new(100, 100, width, 200),
            visible: true,
        };
        state.injected_window_info.insert(100, info(200));
        state.handle_window_event(WindowEvent::Created(100, 0));
        state.reconcile_floating_topmost(false);
        assert_eq!(state.find_window_workspace(100), None);
        assert!(state.topmost_memo.as_ref().is_none_or(Vec::is_empty));

        state.injected_window_info.insert(100, info(800));
        state.handle_window_event(WindowEvent::MovedOrResized(100));
        state.reconcile_floating_topmost(false);
        assert!(state.workspaces[&1][0].is_floating(100));
        let lifetime = state.managed_lifetime_tokens[&100];
        assert_eq!(
            state.topmost_memo,
            Some(vec![FloatTarget { id: 100, lifetime }])
        );
    }
}
