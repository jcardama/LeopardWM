//! Build the strip overview's model from the daemon state, and host whichever
//! overview overlay the config selects.

use std::cmp::Reverse;
use std::sync::{mpsc, Arc};

use leopardwm_core_layout::{Rect, Visibility, Workspace};
use leopardwm_ipc::{IpcCommand, IpcResponse};
use leopardwm_platform_win32::overview::{
    OverviewDirection, OverviewEvent, OverviewModel, OverviewOverlay,
};
use leopardwm_platform_win32::overview_strip::{
    StripBorder, StripModel, StripOverlay, StripTab, StripTabs, StripWindow, StripWorkspace,
};
use leopardwm_platform_win32::{MonitorId, Win32Error};
use tracing::warn;

use crate::config::{OverviewLayout, WorkspaceEdgeWrap};
use crate::state::AppState;
use crate::ui_sync::BorderDecision;

const WORKSPACE_COUNT: usize = 9;

/// COLORREF of the default `overview.backdrop_color`.
const DEFAULT_BACKDROP_BGR: u32 = 0x262626;

/// The overview window. Operations only the grid has are reached by matching
/// on [`Overlay::Grid`].
pub(crate) enum Overlay {
    Grid(OverviewOverlay),
    Strip(StripOverlay),
}

pub(crate) enum OverlayModel {
    Grid(OverviewModel),
    Strip(StripModel),
}

/// What the open strip overview shows.
pub(crate) struct OpenStrip {
    monitor: MonitorId,
    work_area: Rect,
    model: StripModel,
    /// Stands in for the overlay, which tests do not have.
    #[cfg(test)]
    closes_itself: bool,
}

impl Overlay {
    pub(crate) fn new(
        layout: OverviewLayout,
        event_tx: mpsc::Sender<OverviewEvent>,
    ) -> Result<Self, Win32Error> {
        match layout {
            OverviewLayout::Grid => OverviewOverlay::new(event_tx).map(Self::Grid),
            OverviewLayout::Strip => StripOverlay::new(event_tx).map(Self::Strip),
        }
    }

    pub(crate) fn layout(&self) -> OverviewLayout {
        match self {
            Self::Grid(_) => OverviewLayout::Grid,
            Self::Strip(_) => OverviewLayout::Strip,
        }
    }

    /// `model` must be built for this overlay's layout; another one is ignored.
    pub(crate) fn show(&self, work_area: Rect, model: OverlayModel) {
        match (self, model) {
            (Self::Grid(overlay), OverlayModel::Grid(model)) => overlay.show(work_area, model),
            (Self::Strip(overlay), OverlayModel::Strip(model)) => overlay.show(work_area, model),
            _ => {}
        }
    }

    /// `model` must be built for this overlay's layout; another one is ignored.
    pub(crate) fn update_model(&self, model: OverlayModel) {
        match (self, model) {
            (Self::Grid(overlay), OverlayModel::Grid(model)) => overlay.update_model(model),
            (Self::Strip(overlay), OverlayModel::Strip(model)) => overlay.update_model(model),
            _ => {}
        }
    }

    pub(crate) fn hide(&self) {
        match self {
            Self::Grid(overlay) => overlay.hide(),
            Self::Strip(overlay) => overlay.hide(),
        }
    }

    pub(crate) fn hide_animated_for(
        &self,
        target_monitor: Option<MonitorId>,
        target_workspace: Option<usize>,
    ) {
        match self {
            Self::Grid(overlay) => overlay.hide_animated_for(target_monitor, target_workspace),
            Self::Strip(overlay) => overlay.hide_animated(),
        }
    }

    pub(crate) fn is_closing(&self) -> bool {
        match self {
            Self::Grid(overlay) => overlay.is_closing(),
            Self::Strip(overlay) => overlay.is_closing(),
        }
    }

    pub(crate) fn is_visible_or_closing(&self) -> bool {
        match self {
            Self::Grid(overlay) => overlay.is_visible_or_closing(),
            Self::Strip(overlay) => overlay.is_visible_or_closing(),
        }
    }

    pub(crate) fn is_current_cycle(&self, cycle: u64) -> bool {
        match self {
            Self::Grid(overlay) => overlay.is_current_cycle(cycle),
            Self::Strip(overlay) => overlay.is_current_cycle(cycle),
        }
    }
}

impl AppState {
    /// Layout to show or refresh. An overlay still on screen, even one that is
    /// closing, keeps its layout after a config change.
    pub(crate) fn overview_layout(&self) -> OverviewLayout {
        self.overview_overlay
            .as_ref()
            .filter(|overlay| overlay.is_visible_or_closing())
            .map_or(self.config.overview.layout, Overlay::layout)
    }

    pub(crate) fn build_overlay_model(
        &mut self,
        layout: OverviewLayout,
    ) -> Option<(Rect, OverlayModel)> {
        match layout {
            OverviewLayout::Grid => self
                .build_overview_model()
                .map(|(area, model)| (area, OverlayModel::Grid(model))),
            OverviewLayout::Strip => {
                self.prepare_strip_auto_widths(self.strip_monitor());
                self.load_strip_tab_icons();
                self.build_strip_model()
                    .map(|(area, model)| (area, OverlayModel::Strip(model)))
            }
        }
    }

    /// The work area of the monitor the strip overview is or would be open on,
    /// and its workspaces as they look once every running animation has
    /// settled. These are the ones prev/next stop at and the active one.
    /// `None` when the monitor is gone.
    pub(crate) fn build_strip_model(&self) -> Option<(Rect, StripModel)> {
        let monitor = self.strip_monitor();
        let work_area = self.monitors.get(&monitor)?.work_area;
        let scale = self.monitors.get(&monitor)?.scale_factor;
        let ws_vec = self.workspaces.get(&monitor)?;
        let active_workspace = self.active_workspace_idx(monitor);
        let focused = self
            .overview_focused_window()
            .filter(|_| monitor == self.focused_monitor);

        let stacking = if ws_vec.iter().any(|ws| ws.floating_count() > 0) {
            self.desktop_stacking()
        } else {
            Vec::new()
        };

        let floats_on_top = self.floating_topmost_enabled();

        let stops = self.workspace_stops(monitor);
        // `ws_vec` grows on demand, so empty workspaces may not exist in it yet.
        let workspaces = (0..WORKSPACE_COUNT)
            .filter(|&idx| idx == active_workspace || stops[idx])
            .map(|idx| StripWorkspace {
                workspace_index: idx,
                label: self.config.workspaces.label_for(idx),
                windows: ws_vec
                    .get(idx)
                    .map(|ws| {
                        let own_fullscreen =
                            |wid| self.application_fullscreen.get(&wid).map(|s| s.rect);
                        let tabs = |wid| self.strip_tabs(ws, work_area, wid, scale);
                        strip_windows(
                            ws,
                            work_area,
                            focused,
                            &stacking,
                            floats_on_top,
                            own_fullscreen,
                            tabs,
                        )
                    })
                    .unwrap_or_default(),
            })
            .collect();

        let border = focused.and_then(|wid| match self.border_decision(wid) {
            BorderDecision::Hidden => None,
            BorderDecision::Show {
                color_bgr,
                corner_radius,
            } => Some(StripBorder {
                color_bgr,
                corner_radius,
                width: self.scaled_border_width(wid),
                position: self.border_position(),
            }),
        });
        let animation = &self.config.animation;
        let motion_ms = |duration: u64| {
            if self.reduce_motion {
                0
            } else {
                u32::try_from(duration).unwrap_or(0)
            }
        };
        let model = StripModel {
            zoom: self.config.overview.zoom,
            backdrop_bgr: crate::ui_sync::hex_rgb_to_bgr(&self.config.overview.backdrop_color)
                .unwrap_or(DEFAULT_BACKDROP_BGR),
            background_opacity: self.config.overview.background_opacity.unwrap_or(255),
            border,
            zoom_ms: self.overview_anim_ms(),
            scroll_ms: motion_ms(animation.scroll_duration_ms),
            switch_ms: motion_ms(animation.workspace_switch_duration_ms),
            easing: animation.easing,
            active_workspace,
            workspaces,
        };
        Some((work_area, model))
    }

    /// The desktop's windows, front to back.
    fn desktop_stacking(&self) -> Vec<u64> {
        #[cfg(test)]
        return tests::STACKING.with_borrow(Clone::clone);
        #[cfg(not(test))]
        leopardwm_platform_win32::floating_topmost::z_order()
    }

    /// The monitor the strip overview is open on or would open on.
    fn strip_monitor(&self) -> MonitorId {
        self.open_strip
            .as_ref()
            .map_or(self.focused_monitor, |strip| strip.monitor)
    }

    /// Prepare `#257` automatic widths for every workspace an overview can show
    /// on `monitor`, including stale inactive ones that have not been laid out
    /// since a config or membership change.
    pub(crate) fn prepare_strip_auto_widths(&mut self, monitor: MonitorId) {
        if !self.config.layout.auto_column_width {
            return;
        }
        let ws_count = self.workspaces.get(&monitor).map_or(0, Vec::len);
        for idx in 0..ws_count {
            self.prepare_workspace_geometry(monitor, idx);
        }
    }

    /// Building the model only reads icons.
    fn load_strip_tab_icons(&mut self) {
        let workspaces = self.workspaces.get(&self.strip_monitor());
        let tabbed = workspaces
            .into_iter()
            .flatten()
            .flat_map(|ws| ws.rows())
            .flat_map(|row| row.columns())
            .filter(|col| col.is_tabbed());
        let wids = tabbed.flat_map(|col| col.windows()).copied();
        let missing = wids.filter(|wid| !self.tab_icon_cache.contains_key(wid));
        self.fill_overview_icon_cache(missing.collect());
    }

    /// The tab strip the desktop shows above `wid`, or would if its workspace
    /// were on screen.
    fn strip_tabs(
        &self,
        ws: &Workspace,
        work_area: Rect,
        wid: u64,
        scale: f64,
    ) -> Option<Arc<StripTabs>> {
        if self.paused || ws.is_fullscreen() || self.is_application_fullscreen(wid) {
            return None;
        }
        let (row_idx, col_idx) = ws.rows().iter().enumerate().find_map(|(r, row)| {
            let c = row
                .columns()
                .iter()
                .position(|col| col.is_tabbed() && col.windows().contains(&wid))?;
            Some((r, c))
        })?;
        if !ws.column_has_tab_strip_room(row_idx, col_idx, work_area) {
            return None;
        }
        let col = &ws.rows()[row_idx].columns()[col_idx];
        let visible_tab = col.effective_visible_tab(|w| ws.is_minimized(w))?;
        // The desktop's own strips follow icon changes.
        let icon = |w| {
            let cached = self.tab_icon_cache.get(&w);
            let cached = cached.or_else(|| self.overview_icon_cache.get(&w));
            cached.copied().flatten()
        };
        let (tabs, active) = self.column_tabs(ws, col, visible_tab, icon);
        let (height, gap) = self.tab_strip_height_and_gap(scale);
        let tab = |(window_id, label)| StripTab { window_id, label };
        Some(Arc::new(StripTabs {
            tabs: tabs.into_iter().map(tab).collect(),
            active,
            height,
            gap,
            colors: self.tab_strip_colors(),
            scale_factor: scale,
        }))
    }

    /// Record the strip overview as open, before its overlay takes the
    /// foreground. Does nothing for the grid.
    pub(crate) fn begin_strip(&mut self, work_area: Rect, model: &OverlayModel) {
        let OverlayModel::Strip(model) = model else {
            return;
        };
        // A window may be in the middle of a drag.
        self.pending_drag_hint = Some(crate::state::DragHintAction::Hide);
        self.open_strip = Some(OpenStrip {
            monitor: self.focused_monitor,
            work_area,
            model: model.clone(),
            #[cfg(test)]
            closes_itself: false,
        });
        self.covered_monitor = Some(self.focused_monitor);
        // The border of an always-on-top window would stay above the overlay. Any
        // other is left for the overlay to cover, as hiding it now makes it blink.
        if self.border_is_topmost() {
            self.hide_border();
        }
        // Closing hands the foreground out again.
        self.overview_focus_pending = false;
    }

    /// Bring windows still in motion to rest, once the overlay hides the jump.
    pub(crate) fn settle_desktop_under_strip(&mut self) {
        if self.open_strip.is_none() {
            return;
        }
        self.sync_workspace_motion();
        if self.settle_interrupted_animations_for_recovery() {
            if let Err(e) = self.apply_layout() {
                warn!("Failed to settle windows under the strip overview: {}", e);
            }
        }
        self.update_tab_strip();
    }

    /// Show the current state, or close when the monitor has changed or the
    /// focus has gone to another one.
    pub(crate) fn refresh_strip(&mut self) {
        if self.open_strip.is_none() || self.strip_closes_itself() {
            return;
        }
        self.move_focus_off_minimized();
        self.prepare_strip_auto_widths(self.strip_monitor());
        self.load_strip_tab_icons();
        let built = self.build_strip_model();
        let Some(strip) = self.open_strip.as_mut() else {
            return;
        };
        let Some((_, model)) = built.filter(|(work_area, _)| *work_area == strip.work_area) else {
            self.close_strip(false);
            return;
        };
        let left_monitor = strip.monitor != self.focused_monitor;
        if strip.model != model {
            strip.model = model.clone();
            if let Some(overlay) = &self.overview_overlay {
                overlay.update_model(OverlayModel::Strip(model));
            }
        }
        if left_monitor {
            self.close_strip(true);
        }
    }

    /// Closing or minimizing a window can leave the focus on a minimized one in
    /// the same column. On the desktop the next window's focus event corrects
    /// that, but none comes while the overlay keeps the foreground.
    fn move_focus_off_minimized(&mut self) {
        if !self.focus_is_minimized() {
            return;
        }
        if let Some(ws) = self.focused_workspace_mut() {
            if let Some(visible) = ws.focused_visible_window() {
                let _ = ws.focus_window(visible);
            }
        }
    }

    /// Whether commands would act on a minimized window, which the strip does
    /// not show.
    pub(crate) fn focus_is_minimized(&self) -> bool {
        let target = self.focused_command_target();
        let ws = self.focused_workspace();
        target.is_some_and(|wid| ws.is_some_and(|ws| ws.is_minimized(wid)))
    }

    /// The overlay has lost the foreground and its `Dismissed` is on the way.
    fn strip_closes_itself(&self) -> bool {
        #[cfg(test)]
        if let Some(strip) = &self.open_strip {
            return strip.closes_itself;
        }
        self.overview_overlay
            .as_ref()
            .is_some_and(Overlay::is_closing)
    }

    /// Whether the strip overview is to keep the OS foreground. Not once it has
    /// lost that: the focus must be able to move on while it zooms back in.
    pub(crate) fn strip_keeps_foreground(&self) -> bool {
        self.open_strip.is_some() && !self.strip_closes_itself()
    }

    /// Runs after every daemon event except animation frames, so that no
    /// command has to know about the strip overview.
    pub(crate) fn settle_strip_after_event(&mut self) {
        self.refresh_strip();
        self.uncover_desktop();
        self.finish_strip_focus();
    }

    /// Let the desktop animate again once the overlay is gone.
    fn uncover_desktop(&mut self) {
        let on_screen = self.open_strip.is_some()
            || matches!(&self.overview_overlay, Some(overlay @ Overlay::Strip(_))
                if overlay.is_visible_or_closing());
        if self.covered_monitor.is_some() && !on_screen {
            self.covered_monitor = None;
            self.sync_workspace_motion();
            self.update_tab_strip();
        }
    }

    /// Close the strip overview and hand its foreground to the focused window.
    /// Returns whether it was open.
    pub(crate) fn close_strip(&mut self, animated: bool) -> bool {
        let Some(strip) = self.open_strip.take() else {
            return false;
        };
        self.overview_open = false;
        if animated && strip.model.zoom_ms > 0 {
            // The overlay must know it is closing before it loses the foreground.
            if let Some(overlay) = &self.overview_overlay {
                overlay.hide_animated_for(None, None);
            }
            self.hand_over_strip_foreground();
        } else {
            // Hiding the foreground window makes Windows pick the next one.
            self.hand_over_strip_foreground();
            if let Some(overlay) = &self.overview_overlay {
                overlay.hide();
            }
        }
        self.uncover_desktop();
        true
    }

    /// The overlay closed itself because another window took the foreground.
    /// That window keeps it. Returns whether the strip overview was open.
    pub(crate) fn dismiss_strip(&mut self) -> bool {
        if self.open_strip.is_none() {
            return false;
        }
        if self.os_foreground().is_none() {
            return self.close_strip(false);
        }
        let Some(strip) = self.open_strip.take() else {
            return false;
        };
        self.overview_open = false;
        if let Some(overlay) = &self.overview_overlay {
            overlay.hide();
        }
        self.reconcile_border_without_stealing_focus();
        self.uncover_desktop();
        self.line_up_strip_focus(&strip.model);
        true
    }

    /// Navigating raised nothing, so once the window that interrupted the strip
    /// overview closes, Windows would activate the one focused before it opened,
    /// and following that would undo the navigation. Put the one marked last next.
    fn line_up_strip_focus(&self, last: &StripModel) {
        let interrupted_by = self.os_foreground();
        if interrupted_by.is_none_or(|hwnd| {
            self.find_window_workspace(hwnd).is_some()
                || leopardwm_platform_win32::is_shell_desktop_window(hwnd)
        }) {
            return;
        }
        let active = (
            self.focused_monitor,
            self.active_workspace_idx(self.focused_monitor),
        );
        let mut shown = last.workspaces.iter().flat_map(|ws| &ws.windows);
        // The daemon has already dropped the focus for the other window.
        let next = shown
            .find(|window| window.focused)
            .map(|window| window.window_id)
            .filter(|&wid| self.find_window_workspace(wid) == Some(active))
            .or_else(|| self.focused_workspace()?.focused_visible_window());
        #[cfg(test)]
        tests::LINED_UP.with_borrow_mut(|lined_up| lined_up.push(next));
        #[cfg(not(test))]
        {
            let work_area = self.monitors.get(&self.focused_monitor);
            let result = match (next, &self.focus_placeholder, work_area) {
                (Some(hwnd), ..) => leopardwm_platform_win32::stack_behind_foreground(hwnd),
                (None, Some(placeholder), Some(monitor)) => placeholder.stand_by(monitor.work_area),
                _ => Ok(()),
            };
            if let Err(error) = result {
                warn!("Failed to line up the focus after the strip overview: {error}");
            }
        }
    }

    pub(crate) fn strip_window_id(&self) -> Option<u64> {
        // Tests have no overlay.
        #[cfg(test)]
        return Some(tests::OVERLAY);
        #[cfg(not(test))]
        match &self.overview_overlay {
            Some(Overlay::Strip(overlay)) => Some(overlay.window_id()),
            _ => None,
        }
    }

    fn border_is_topmost(&self) -> bool {
        #[cfg(test)]
        return tests::BORDER_IS_TOPMOST.get();
        #[cfg(not(test))]
        self.border_frame
            .as_ref()
            .is_some_and(|frame| frame.is_topmost())
    }

    fn os_foreground(&self) -> Option<u64> {
        #[cfg(test)]
        return self.injected_foreground_hwnd.flatten();
        #[cfg(not(test))]
        leopardwm_platform_win32::get_foreground_window()
    }

    /// Without a window that can take the foreground now, the focus placeholder
    /// takes it: Windows would otherwise activate some other window once the
    /// overlay hides, and following that one would undo the navigation.
    /// The same applies when closing onto an unresponsive target so the retry
    /// observes our placeholder instead of the hidden strip overlay.
    fn hand_over_strip_foreground(&mut self) {
        self.sync_foreground_window();
        let waiting = self
            .previous_focused_hwnd
            .is_some_and(leopardwm_platform_win32::is_placement_cloaked);
        let waiting_unresponsive = self.pending_unresponsive_focus.is_some_and(|pending| {
            Some(pending.window_id) == self.previous_focused_hwnd
                && pending.probe_hwnd == pending.window_id
        });
        if self.previous_focused_hwnd.is_some() && !waiting && !waiting_unresponsive {
            return;
        }
        let overlay = self.strip_window_id();
        if let Some(overlay) = overlay.filter(|_| self.os_foreground() == overlay) {
            if self.hand_foreground_to_placeholder(overlay, "strip overview closing") {
                self.overview_focus_pending = waiting;
                if waiting_unresponsive {
                    if let (Some(placeholder_id), Some(pending)) = (
                        self.focus_placeholder.as_ref().map(|p| p.window_id()),
                        self.pending_unresponsive_focus.as_mut(),
                    ) {
                        if pending.observed_foreground == Some(overlay) {
                            pending.observed_foreground = Some(placeholder_id);
                        }
                    }
                }
            }
        }
    }

    /// Activate a window that was still cloaked when the strip overview closed.
    /// With nothing animating, no landing does it.
    fn finish_strip_focus(&mut self) {
        if !self.overview_focus_pending
            || self.overview_layout() != OverviewLayout::Strip
            || self.is_animating()
            || self
                .previous_focused_hwnd
                .is_some_and(leopardwm_platform_win32::is_placement_cloaked)
        {
            return;
        }
        self.overview_focus_pending = false;
        if self.foreground_placeholder().is_some() {
            self.sync_foreground_window();
        }
    }

    /// Whether a focus event is about a window underneath that never had the
    /// foreground or has lost it again. One that really holds it has taken it
    /// from the overlay and wins.
    pub(crate) fn strip_ignores_focus_of(&self, hwnd: u64) -> bool {
        self.open_strip.is_some() && self.os_foreground() != Some(hwnd)
    }

    /// Handle an event from the strip overview. Returns false for events that
    /// are handled the same way for both layouts, or belong to the grid.
    /// `bindings` is the current hotkey generation.
    pub(crate) fn handle_strip_event(
        &mut self,
        event: OverviewEvent,
        bindings: u64,
        session_is_current: impl Fn(u32) -> bool,
    ) -> bool {
        if matches!(
            event,
            OverviewEvent::CloseWindow(_)
                | OverviewEvent::Dismissed { .. }
                | OverviewEvent::Close { .. }
                | OverviewEvent::CloseFinished
        ) {
            return false;
        }
        let Some(monitor) = self.open_strip.as_ref().map(|strip| strip.monitor) else {
            // A click that arrives late must not act like one in the grid.
            return matches!(self.overview_overlay, Some(Overlay::Strip(_)));
        };
        if self.strip_closes_itself() {
            return true;
        }
        let is_current = |generation, binding: Option<u64>| {
            session_is_current(generation) && binding.is_none_or(|bound| bound == bindings)
        };
        let response = match event {
            OverviewEvent::Navigate {
                direction,
                generation,
                binding_generation,
            } if is_current(generation, binding_generation) => self.navigate_strip(direction),
            OverviewEvent::MoveWindow {
                window_id,
                forward,
                generation,
                binding_generation,
            } if is_current(generation, binding_generation) => {
                let response = self.transfer_overview_window(window_id, forward, true);
                // The focus goes along, so that the next press moves the same
                // window on.
                if self.find_window_workspace(window_id).is_some() {
                    self.activate_overview_window(window_id);
                }
                response
            }
            OverviewEvent::FocusWorkspace(idx) => self.focus_strip_workspace(monitor, idx),
            OverviewEvent::StepWorkspace { forward } => {
                let cmd = if forward {
                    IpcCommand::WorkspaceNext
                } else {
                    IpcCommand::WorkspacePrev
                };
                let wrap = self.config.behavior.workspace_edge_wrap == WorkspaceEdgeWrap::Wrap;
                self.handle_workspace_prev_next(cmd, wrap)
            }
            // The overlay zooms into whatever its last model made active, so a
            // click changes the desktop first and closes afterwards.
            OverviewEvent::ActivateWindow(wid) => {
                let expected_token = self.managed_lifetime_tokens.get(&wid).copied();
                self.activate_from_strip(wid, |id| {
                    leopardwm_platform_win32::restore_minimized_window_no_activate_async(
                        id,
                        expected_token,
                    )
                })
            }
            OverviewEvent::SwitchWorkspace {
                workspace_index: idx,
                ..
            } => {
                let response = self.focus_strip_workspace(monitor, idx);
                self.refresh_strip();
                self.close_strip(true);
                response
            }
            _ => IpcResponse::Ok,
        };
        if let IpcResponse::Error { message } = response {
            warn!(
                "Strip overview action failed: {}",
                leopardwm_ipc::log_text::text(message)
            );
        }
        self.refresh_strip();
        true
    }

    /// Go to a clicked window and close the strip overview. A minimized one, which
    /// only its tab shows, is restored first, as on the desktop.
    fn activate_from_strip(
        &mut self,
        wid: u64,
        restore: impl FnOnce(u64) -> Result<(), Win32Error>,
    ) -> IpcResponse {
        let place = self.find_window_workspace(wid);
        let ws = place.and_then(|(monitor, idx)| self.workspaces.get_mut(&monitor)?.get_mut(idx));
        if let Some(ws) = ws.filter(|ws| ws.is_minimized(wid)) {
            if let Err(error) = restore(wid) {
                return IpcResponse::error(format!("restore tab failed: {error}"));
            }
            ws.mark_restored(wid);
        }
        self.activate_overview_window(wid);
        self.refresh_strip();
        self.close_strip(true);
        IpcResponse::Ok
    }

    fn focus_strip_workspace(&mut self, monitor: MonitorId, idx: usize) -> IpcResponse {
        match u8::try_from(idx + 1) {
            Ok(index) if idx < WORKSPACE_COUNT => {
                self.switch_workspace_on_monitor(monitor, index, None, false, None)
            }
            _ => IpcResponse::Ok,
        }
    }

    fn navigate_strip(&mut self, direction: OverviewDirection) -> IpcResponse {
        let cmd = match direction {
            OverviewDirection::Left => IpcCommand::FocusLeft,
            OverviewDirection::Right => IpcCommand::FocusRight,
            OverviewDirection::Up => IpcCommand::FocusUp,
            OverviewDirection::Down => IpcCommand::FocusDown,
        };
        // Only tiled focus crosses to the next monitor.
        if self.focused_floating_window().is_none()
            && self.cross_monitor_command(cmd.clone()).1.is_some()
        {
            return IpcResponse::Ok;
        }
        self.handle_command(cmd)
    }
}

/// Windows of one workspace, back to front, relative to the work area. They come
/// from the placements the desktop itself uses, so that the zoomed-in overview
/// lines up with it. `stacking` is the desktop's order, front to back;
/// `floats_on_top` keeps floats above tiled windows.
fn strip_windows(
    ws: &Workspace,
    work_area: Rect,
    focused: Option<u64>,
    stacking: &[u64],
    floats_on_top: bool,
    own_fullscreen: impl Fn(u64) -> Option<Rect>,
    tab_strip_of: impl Fn(u64) -> Option<Arc<StripTabs>>,
) -> Vec<StripWindow> {
    let fullscreen = ws
        .fullscreen_window_id()
        .filter(|&wid| ws.contains_window(wid) && !ws.is_minimized(wid));
    let mut placements = ws.compute_settled_placements(work_area);
    placements.retain(|p| {
        // Hidden tabs have an empty rect.
        p.rect.width > 0
            && p.window_id != crate::state::DRAG_PLACEHOLDER_HWND
            && (fullscreen.is_none() || p.visibility == Visibility::Visible)
    });
    // Windows overlap as on the desktop, where the focused one is raised only once
    // the strip closes. Tiled ones do not overlap each other.
    if ws.floating_count() > 0 {
        placements.sort_by_key(|p| {
            if floats_on_top && !ws.is_floating(p.window_id) {
                return (false, false, Reverse(0));
            }
            let depth = stacking.iter().position(|&wid| wid == p.window_id);
            let focused = Some(p.window_id) == focused;
            (true, focused, Reverse(depth.unwrap_or(usize::MAX)))
        });
    }
    // Pinned floats stay above a fullscreen window, even a floating one.
    placements.sort_by_key(|p| fullscreen.is_some() && Some(p.window_id) != fullscreen);
    // A window that made itself fullscreen has left its place in the layout and
    // covers everything but the focused window.
    if placements
        .iter()
        .any(|p| own_fullscreen(p.window_id).is_some())
    {
        placements.sort_by_key(|p| {
            let focused = Some(p.window_id) == focused;
            (focused, own_fullscreen(p.window_id).is_some())
        });
    }
    let relative = |rect: Rect| {
        let (x, y) = (rect.x - work_area.x, rect.y - work_area.y);
        Rect::new(x, y, rect.width, rect.height)
    };
    placements
        .into_iter()
        .map(|p| StripWindow {
            window_id: p.window_id,
            rect: relative(own_fullscreen(p.window_id).unwrap_or(p.rect)),
            focused: Some(p.window_id) == focused,
            tab_strip: tab_strip_of(p.window_id),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use leopardwm_core_layout::Easing;
    use leopardwm_platform_win32::MonitorInfo;
    use std::cell::{Cell, RefCell};

    /// Off the origin, so a rect left in screen coordinates shows up.
    const WORK_AREA: Rect = Rect {
        x: 1920,
        y: 40,
        width: 1920,
        height: 1040,
    };

    thread_local! {
        /// Windows put next in line for the foreground, `None` for the placeholder.
        pub(super) static LINED_UP: RefCell<Vec<Option<u64>>> = const { RefCell::new(Vec::new()) };
        /// Front to back.
        pub(super) static STACKING: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
        pub(super) static BORDER_IS_TOPMOST: Cell<bool> = const { Cell::new(false) };
    }

    fn test_state() -> AppState {
        LINED_UP.take();
        STACKING.take();
        BORDER_IS_TOPMOST.set(false);
        let mut config = Config::default();
        config.overview.layout = OverviewLayout::Strip;
        let mut state = AppState::new_with_config(
            config,
            vec![MonitorInfo {
                monitor_path: None,
                id: 1,
                rect: Rect::new(1920, 0, 1920, 1080),
                work_area: WORK_AREA,
                is_primary: true,
                device_name: "DISPLAY1".to_string(),
                scale_factor: 1.0,
            }],
        );
        state.reduce_motion = false;
        state.injected_high_contrast = Some(false);
        state
    }

    fn workspace(state: &mut AppState, ws_idx: usize) -> &mut Workspace {
        state.ensure_workspace_exists(1, ws_idx).unwrap()
    }

    fn add_windows(state: &mut AppState, ws_idx: usize, wids: &[u64]) {
        let ws = workspace(state, ws_idx);
        for &wid in wids {
            ws.insert_window(wid, Some(1000)).unwrap();
        }
    }

    fn model(state: &AppState) -> StripModel {
        let (work_area, model) = state.build_strip_model().expect("model");
        assert_eq!(work_area, WORK_AREA);
        model
    }

    fn windows(state: &AppState, ws_idx: usize) -> Vec<StripWindow> {
        model(state)
            .workspaces
            .into_iter()
            .find(|ws| ws.workspace_index == ws_idx)
            .expect("workspace shown")
            .windows
    }

    fn window_ids(state: &AppState, ws_idx: usize) -> Vec<u64> {
        windows(state, ws_idx).iter().map(|w| w.window_id).collect()
    }

    fn focused_ids(state: &AppState) -> Vec<u64> {
        model(state)
            .workspaces
            .iter()
            .flat_map(|ws| &ws.windows)
            .filter(|w| w.focused)
            .map(|w| w.window_id)
            .collect()
    }

    /// Check that `ws_idx` shows exactly the tiled `count` windows and that
    /// each one on screen sits where the layout engine puts it. The workspace
    /// must be at rest.
    fn assert_matches_layout(state: &AppState, ws_idx: usize, count: usize) {
        let shown = windows(state, ws_idx);
        assert_eq!(shown.len(), count);
        let viewport = Rect::new(0, 0, WORK_AREA.width, WORK_AREA.height);
        let on_screen: Vec<_> = state.workspaces[&1][ws_idx]
            .compute_placements(viewport)
            .into_iter()
            .filter(|p| p.visibility == Visibility::Visible)
            .collect();
        assert!(!on_screen.is_empty());
        for placement in on_screen {
            let window = shown
                .iter()
                .find(|w| w.window_id == placement.window_id)
                .expect("visible window shown");
            assert_eq!(window.rect, placement.rect, "{}", placement.window_id);
        }
    }

    #[test]
    fn strip_model_uses_configured_background_opacity_and_opaque_default() {
        let mut state = test_state();
        assert_eq!(state.config.overview.background_opacity, None);
        assert_eq!(model(&state).background_opacity, 255);
        for opacity in [0, 50, 255] {
            state.config.overview.background_opacity = Some(opacity);
            assert_eq!(model(&state).background_opacity, opacity);
        }
    }

    #[test]
    fn open_strip_updates_background_opacity_on_reload() {
        let mut state = navigation_state();
        open(&mut state);
        assert_eq!(
            state
                .open_strip
                .as_ref()
                .expect("strip open")
                .model
                .background_opacity,
            255
        );

        for (configured, expected) in [(Some(0), 0), (Some(120), 120), (None, 255)] {
            let mut next = state.config.clone();
            next.overview.background_opacity = configured;
            state.apply_config(next);
            state.settle_strip_after_event();
            assert_eq!(
                state
                    .open_strip
                    .as_ref()
                    .expect("strip open")
                    .model
                    .background_opacity,
                expected
            );
        }
    }

    #[test]
    fn shows_every_workspace_unless_empty_ones_are_skipped() {
        const ALL: &[usize] = &[0, 1, 2, 3, 4, 5, 6, 7, 8];
        for (skip_empty, occupied, active, expected) in [
            (false, &[0, 4][..], 0, ALL),
            (false, &[], 3, ALL),
            (true, &[0, 4], 0, &[0, 4, 5]),
            (true, &[0, 4], 2, &[0, 2, 4, 5]),
            (true, &[0, 4], 5, &[0, 4, 5]),
            (true, &[0, 1, 8], 1, &[0, 1, 2, 8]),
            (true, &[0, 1, 2, 3, 4, 5, 6, 7, 8], 4, ALL),
            (true, &[], 3, &[3]),
        ] {
            let mut state = test_state();
            state.config.behavior.skip_empty_workspaces = skip_empty;
            for &idx in occupied {
                add_windows(&mut state, idx, &[100 + idx as u64]);
            }
            state.active_workspace.insert(1, active);
            let model = model(&state);
            let shown: Vec<usize> = model
                .workspaces
                .iter()
                .map(|ws| ws.workspace_index)
                .collect();
            assert_eq!(
                shown, expected,
                "skip_empty={skip_empty}, occupied={occupied:?}, active={active}"
            );
            assert_eq!(model.active_workspace, active);
            for ws in &model.workspaces {
                assert_eq!(
                    ws.windows.is_empty(),
                    !occupied.contains(&ws.workspace_index)
                );
            }
        }
    }

    #[test]
    fn minimized_windows_keep_their_workspace_but_are_not_shown() {
        let mut state = test_state();
        state.config.behavior.skip_empty_workspaces = true;
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 2, &[301]);
        assert!(workspace(&mut state, 2).mark_minimized(301));
        assert!(windows(&state, 2).is_empty());
    }

    #[test]
    fn windows_sit_at_their_own_workspace_scroll() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103]);
        add_windows(&mut state, 1, &[201, 202, 203]);
        workspace(&mut state, 0).set_scroll_offset(1100.0);
        workspace(&mut state, 1).set_scroll_offset(300.0);
        assert_matches_layout(&state, 0, 3);
        assert_matches_layout(&state, 1, 3);
        // Scrolled out to the left.
        assert!(windows(&state, 0)[0].rect.x < 0);
    }

    #[test]
    fn running_scroll_animation_shows_its_target() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103]);
        let ws = workspace(&mut state, 0);
        ws.set_scroll_offset(0.0);
        let before = windows(&state, 0);
        let ws = workspace(&mut state, 0);
        ws.animate_scroll_to(700.0, Some(200), Some(Easing::Linear));
        assert!(ws.tick_animation(50));
        let during = windows(&state, 0);
        for (before, during) in before.iter().zip(&during) {
            assert_eq!(during.rect.x, before.rect.x - 700);
        }
        workspace(&mut state, 0).tick_animation(1000);
        assert_eq!(windows(&state, 0), during);
        assert_matches_layout(&state, 0, 3);
    }

    #[test]
    fn rows_scroll_independently() {
        let mut state = test_state();
        let ws = workspace(&mut state, 0);
        ws.set_row_layout(&[0.5, 0.5]);
        for wid in [101, 102, 103] {
            ws.insert_window(wid, Some(1000)).unwrap();
        }
        ws.focus_row(1);
        for wid in [201, 202, 203] {
            ws.insert_window(wid, Some(1000)).unwrap();
        }
        ws.set_scroll_offset_for_row(0, 150.0);
        ws.set_scroll_offset_for_row(1, 0.0);
        ws.animate_scroll_to_for_row(1, 900.0, Some(200), Some(Easing::Linear));
        let shown = windows(&state, 0);
        let x = |wid: u64| shown.iter().find(|w| w.window_id == wid).unwrap().rect.x;
        assert_eq!(x(101) - x(201), 750);
        workspace(&mut state, 0).tick_animation(1000);
        assert_eq!(windows(&state, 0), shown);
        assert_matches_layout(&state, 0, 6);
    }

    #[test]
    fn tabbed_column_shows_only_its_visible_tab() {
        let mut state = test_state();
        let ws = workspace(&mut state, 0);
        ws.insert_window(101, None).unwrap();
        ws.insert_window_in_column(102, 0).unwrap();
        ws.insert_window_in_column(103, 0).unwrap();
        ws.focus_window(102).unwrap();
        ws.toggle_focused_column_tabbed_mode();
        assert_eq!(window_ids(&state, 0), [102]);
    }

    /// Workspace `ws_idx` with one tabbed column of 101, 102 (active) and 103.
    fn add_tabbed_column(state: &mut AppState, ws_idx: usize) {
        let ws = workspace(state, ws_idx);
        ws.insert_window(101, None).unwrap();
        ws.insert_window_in_column(102, 0).unwrap();
        ws.insert_window_in_column(103, 0).unwrap();
        ws.focus_window(102).unwrap();
        ws.toggle_focused_column_tabbed_mode();
        for (wid, title) in [(101, "a"), (102, "b"), (103, "c")] {
            state.tab_title_overrides.insert(wid, title.to_string());
            state.overview_icon_cache.insert(wid, Some(wid as isize));
        }
    }

    #[test]
    fn tab_strips_look_as_they_do_on_the_desktop() {
        let mut state = test_state();
        state.paused = false;
        state.monitors.get_mut(&1).unwrap().scale_factor = 1.5;
        state.config.appearance.tab_strip_height = 20;
        state.config.layout.gap = 10;
        // Not only on the workspace that is on screen.
        add_tabbed_column(&mut state, 3);
        state.tab_icon_cache.insert(103, Some(7));
        add_windows(&mut state, 3, &[104]);
        let shown = windows(&state, 3);
        let strip = shown[0].tab_strip.as_deref().expect("tab strip");
        let tabs: Vec<_> = strip
            .tabs
            .iter()
            .map(|tab| (tab.window_id, tab.label.title.as_str(), tab.label.icon))
            .collect();
        assert_eq!(
            tabs,
            [
                (101, "a", Some(101)),
                (102, "b", Some(102)),
                (103, "c", Some(7)),
            ]
        );
        assert_eq!((strip.active, strip.height, strip.gap), (1, 30, 15));
        assert_eq!(strip.colors, state.tab_strip_colors());
        assert_eq!(shown[1].tab_strip, None);

        state.paused = true;
        assert_eq!(windows(&state, 3)[0].tab_strip, None);
        state.paused = false;
        workspace(&mut state, 3).focus_window(102).unwrap();
        workspace(&mut state, 3).toggle_fullscreen();
        assert_eq!(windows(&state, 3)[0].tab_strip, None);
    }

    #[test]
    fn clicking_a_tab_shows_its_window_and_closes_the_strip() {
        let mut state = test_state();
        state.paused = false;
        add_tabbed_column(&mut state, 1);
        open(&mut state);
        send(&mut state, OverviewEvent::ActivateWindow(103));
        assert!(!state.overview_open);
        assert_eq!(state.active_workspace_idx(1), 1);
        assert_eq!(window_ids(&state, 1), [103]);
        assert_eq!(focused_ids(&state), [103]);
    }

    #[test]
    fn clicking_the_tab_of_a_minimized_window_restores_it() {
        for ws_idx in [0, 1] {
            let mut state = test_state();
            state.paused = false;
            add_tabbed_column(&mut state, ws_idx);
            assert!(workspace(&mut state, ws_idx).mark_minimized(103));
            open(&mut state);
            let mut restored = Vec::new();
            let response = state.activate_from_strip(103, |wid| {
                restored.push(wid);
                Ok(())
            });
            assert_eq!(response, IpcResponse::Ok);
            assert_eq!(restored, [103]);
            assert!(!state.overview_open);
            assert_eq!(state.active_workspace_idx(1), ws_idx);
            assert_eq!(window_ids(&state, ws_idx), [103]);
            assert_eq!(state.foreground_sync_targets, [Some(103)]);
        }
    }

    #[test]
    fn strip_stays_open_when_a_clicked_window_cannot_be_restored() {
        let mut state = test_state();
        add_tabbed_column(&mut state, 0);
        // Never a valid window.
        let ws = workspace(&mut state, 0);
        ws.insert_window_in_column(0, 0).unwrap();
        ws.focus_window(102).unwrap();
        assert!(ws.mark_minimized(0));
        open(&mut state);
        send(&mut state, OverviewEvent::ActivateWindow(0));
        assert!(state.overview_open);
        assert_eq!(sent(&state), (0, Some(102)));
    }

    #[test]
    fn window_that_made_itself_fullscreen_covers_the_monitor() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103]);
        let slot = windows(&state, 0)[0].rect;
        let monitor = Rect::new(WORK_AREA.x, 0, 1920, 1080);
        let session = crate::state::ApplicationFullscreenState {
            monitor_id: 1,
            rect: monitor,
        };
        state.application_fullscreen.insert(101, session);

        // Focusing another window raises that one above it.
        workspace(&mut state, 0).focus_window(102).unwrap();
        assert_eq!(window_ids(&state, 0), [103, 101, 102]);
        workspace(&mut state, 0).focus_window(101).unwrap();
        assert_eq!(window_ids(&state, 0), [102, 103, 101]);
        // Up into the area of the bar, where the desktop has it as well.
        let covering = Rect::new(0, -WORK_AREA.y, 1920, 1080);
        assert_eq!(windows(&state, 0)[2].rect, covering);

        state.application_fullscreen.clear();
        assert_eq!(window_ids(&state, 0), [101, 102, 103]);
        assert_eq!(windows(&state, 0)[0].rect, slot);
    }

    #[test]
    fn drag_placeholder_is_left_out() {
        let mut state = test_state();
        add_windows(
            &mut state,
            0,
            &[101, crate::state::DRAG_PLACEHOLDER_HWND, 102],
        );
        assert_eq!(window_ids(&state, 0), [101, 102]);
    }

    #[test]
    fn minimized_windows_are_left_out() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        let ws = workspace(&mut state, 0);
        ws.add_floating(301, Rect::new(2000, 100, 400, 300))
            .unwrap();
        ws.add_floating(302, Rect::new(2100, 100, 400, 300))
            .unwrap();
        assert!(ws.mark_minimized(101));
        assert!(ws.mark_minimized(301));
        assert_eq!(window_ids(&state, 0), [302, 102]);
    }

    #[test]
    fn floating_windows_keep_their_position_above_tiled_ones() {
        let mut state = test_state();
        state.config.behavior.floating_above_tiled = true;
        let ws = workspace(&mut state, 0);
        ws.add_floating(301, Rect::new(2500, 140, 400, 300))
            .unwrap();
        ws.add_floating(302, Rect::new(1900, 20, 500, 200)).unwrap();
        add_windows(&mut state, 0, &[101]);
        // Tiled scrolling does not move floats.
        workspace(&mut state, 0).set_scroll_offset(200.0);
        let shown = windows(&state, 0);
        assert_eq!(window_ids(&state, 0), [101, 301, 302]);
        assert_eq!(shown[1].rect, Rect::new(580, 100, 400, 300));
        assert_eq!(shown[2].rect, Rect::new(-20, -20, 500, 200));
    }

    #[test]
    fn floating_windows_overlap_as_on_the_desktop() {
        let mut state = test_state();
        state.config.behavior.floating_above_tiled = true;
        add_windows(&mut state, 0, &[101, 102]);
        for ws_idx in [0, 1] {
            let first = 301 + 100 * ws_idx as u64;
            for wid in first..first + 3 {
                let ws = workspace(&mut state, ws_idx);
                ws.add_floating(wid, Rect::new(2000, 100, 400, 300))
                    .unwrap();
            }
        }
        // 401 is missing, so it goes to the back.
        STACKING.set(vec![402, 301, 102, 403, 303, 302, 101]);
        assert_eq!(window_ids(&state, 0), [101, 102, 302, 303, 301]);
        assert_eq!(window_ids(&state, 1), [401, 403, 402]);

        // Moving the focus in the overview raises nothing on the desktop.
        state.previous_focused_hwnd = Some(302);
        assert_eq!(window_ids(&state, 0), [101, 102, 303, 301, 302]);

        // Without the option a tiled window can cover them.
        state.config.behavior.floating_above_tiled = false;
        assert_eq!(window_ids(&state, 0), [101, 303, 102, 301, 302]);
        state.previous_focused_hwnd = None;
        workspace(&mut state, 0).focus_window(101).unwrap();
        assert_eq!(window_ids(&state, 0), [302, 303, 102, 301, 101]);
    }

    #[test]
    fn columns_shrunk_to_fit_look_as_they_do_on_the_desktop() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103]);
        let ws = workspace(&mut state, 0);
        ws.focus_window(101).unwrap();
        ws.set_scroll_offset(0.0);
        ws.set_fit_unfocused(true);
        let shown = windows(&state, 0);
        assert!(shown[1].rect.width < shown[0].rect.width);
        assert_matches_layout(&state, 0, 3);
    }

    #[test]
    fn fullscreen_window_hides_everything_but_pinned_floats() {
        let covering = Rect::new(0, 0, WORK_AREA.width, WORK_AREA.height);
        for (fullscreen, expected) in [(101, [101, 301]), (302, [302, 301])] {
            let mut state = test_state();
            add_windows(&mut state, 0, &[101, 102]);
            let ws = workspace(&mut state, 0);
            ws.set_scroll_offset(400.0);
            for wid in [301, 302, 303] {
                ws.add_floating(wid, Rect::new(2000, 100, 400, 300))
                    .unwrap();
            }
            assert!(ws.set_floating_pinned(301, true));
            assert!(ws.toggle_fullscreen_window(fullscreen));
            let shown = windows(&state, 0);
            assert_eq!(window_ids(&state, 0), expected);
            assert_eq!(shown[0].rect, covering);
            assert_eq!(shown[1].rect, Rect::new(80, 60, 400, 300));

            assert!(workspace(&mut state, 0).mark_minimized(fullscreen));
            let restored = window_ids(&state, 0);
            assert!(restored.contains(&102) && restored.contains(&303));
        }
    }

    #[test]
    fn only_the_active_workspaces_focused_window_is_focused() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        add_windows(&mut state, 1, &[201, 202]);
        workspace(&mut state, 0).focus_window(101).unwrap();
        workspace(&mut state, 1).focus_window(202).unwrap();
        workspace(&mut state, 0)
            .add_floating(301, Rect::new(2000, 100, 400, 300))
            .unwrap();
        assert_eq!(focused_ids(&state), [101]);

        state.previous_focused_hwnd = Some(301);
        assert_eq!(focused_ids(&state), [301]);

        state.active_workspace.insert(1, 1);
        assert_eq!(focused_ids(&state), [202]);

        state.active_workspace.insert(1, 2);
        assert!(focused_ids(&state).is_empty());
    }

    #[test]
    fn border_follows_the_appearance_config() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        // A paused desktop has no border.
        state.paused = false;
        state.config.appearance.active_border = true;
        state.config.appearance.active_border_color = "112233".to_string();
        state.config.appearance.active_border_width = 5;
        assert_eq!(
            model(&state).border,
            Some(StripBorder {
                color_bgr: 0x332211,
                width: 5,
                position: state.border_position(),
                corner_radius: state.corner_radius_for_window(101, None),
            })
        );
        state.config.appearance.active_border = false;
        assert_eq!(model(&state).border, None);
    }

    #[test]
    fn border_looks_as_it_does_on_the_desktop() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        state.paused = false;
        state.config.appearance.active_border = true;
        state.config.appearance.active_border_width = 4;
        state.monitors.get_mut(&1).unwrap().scale_factor = 1.5;
        assert_eq!(model(&state).border.map(|border| border.width), Some(6));

        workspace(&mut state, 0).toggle_fullscreen();
        assert_eq!(model(&state).border, None);
        workspace(&mut state, 0).toggle_fullscreen();
        assert!(model(&state).border.is_some());

        // An empty workspace has no focus to mark.
        state.active_workspace.insert(1, 1);
        assert_eq!(model(&state).border, None);
    }

    #[test]
    fn an_always_on_top_border_is_hidden_while_the_strip_is_open() {
        use std::sync::atomic::Ordering::Relaxed;
        for topmost in [false, true] {
            let mut state = navigation_state();
            BORDER_IS_TOPMOST.set(topmost);
            let hidden = state.border_hide_count.load(Relaxed);
            open(&mut state);
            let hides = state.border_hide_count.load(Relaxed) - hidden;
            assert_eq!(hides, usize::from(topmost));
            let shown = state.border_show_count.load(Relaxed);
            command(&mut state, IpcCommand::FocusRight);
            assert_eq!(state.border_show_count.load(Relaxed), shown);
            state.toggle_overview();
            assert!(state.border_show_count.load(Relaxed) > shown);
        }
    }

    #[test]
    fn model_carries_the_configured_look_and_timing() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.config.overview.zoom = 0.3;
        state.config.overview.backdrop_color = "102030".to_string();
        state.config.animation.overview_duration_ms = 11;
        state.config.animation.scroll_duration_ms = 22;
        state.config.animation.workspace_switch_duration_ms = 33;
        state.config.animation.easing = Easing::EaseInOut;
        let shown = model(&state);
        assert_eq!(shown.zoom, 0.3);
        assert_eq!(shown.backdrop_bgr, 0x302010);
        assert_eq!(shown.easing, Easing::EaseInOut);
        assert_eq!(
            (shown.zoom_ms, shown.scroll_ms, shown.switch_ms),
            (11, 22, 33)
        );

        state.reduce_motion = true;
        let shown = model(&state);
        assert_eq!((shown.zoom_ms, shown.scroll_ms, shown.switch_ms), (0, 0, 0));
    }

    #[test]
    fn overview_builds_the_configured_layout() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        let layout = state.overview_layout();
        assert!(matches!(
            state.build_overlay_model(layout),
            Some((WORK_AREA, OverlayModel::Strip(_)))
        ));

        state.config.overview = crate::config::OverviewConfig::default();
        let layout = state.overview_layout();
        assert!(matches!(
            state.build_overlay_model(layout),
            Some((WORK_AREA, OverlayModel::Grid(_)))
        ));
    }

    #[test]
    fn strip_overview_opens_closes_and_outlives_its_last_window() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.toggle_overview();
        assert!(state.overview_open);
        state.foreground_sync_targets.clear();
        state.toggle_overview();
        assert!(!state.overview_open);
        assert_eq!(state.foreground_sync_targets, [Some(101)]);

        state.toggle_overview();
        state.refresh_overview_model();
        assert!(state.overview_open);
        workspace(&mut state, 0).remove_window(101).unwrap();
        state.refresh_overview_model();
        assert!(state.overview_open);

        state.toggle_overview();
        assert!(!state.overview_open);
        state.toggle_overview();
        assert!(state.overview_open, "opens without any window");
    }

    /// Stands in for the overlay as the OS foreground window.
    pub(super) const OVERLAY: u64 = 900;
    const SESSION: u32 = 1;
    const BINDINGS: u64 = 7;

    fn open(state: &mut AppState) {
        state.toggle_overview();
        assert!(state.open_strip.is_some());
        state.injected_foreground_hwnd = Some(Some(OVERLAY));
        state.foreground_sync_targets.clear();
        state.foreground_release_requests.clear();
    }

    fn send(state: &mut AppState, event: OverviewEvent) {
        assert!(state.handle_strip_event(event, BINDINGS, |generation| generation == SESSION));
    }

    fn navigate(state: &mut AppState, direction: OverviewDirection) {
        send(
            state,
            OverviewEvent::Navigate {
                direction,
                generation: SESSION,
                binding_generation: Some(BINDINGS),
            },
        );
    }

    /// Run a command as the hotkeys and the CLI do, up to the end of its event.
    fn command(state: &mut AppState, cmd: IpcCommand) {
        assert_eq!(state.handle_command(cmd), IpcResponse::Ok);
        state.settle_strip_after_event();
    }

    /// Active workspace and focused window as last sent to the overlay.
    fn sent(state: &AppState) -> (usize, Option<u64>) {
        let model = &state.open_strip.as_ref().expect("still open").model;
        let focused = model
            .workspaces
            .iter()
            .flat_map(|ws| &ws.windows)
            .find(|w| w.focused)
            .map(|w| w.window_id);
        (model.active_workspace, focused)
    }

    /// Three columns, the first one stacked, and a second occupied workspace.
    fn navigation_state() -> AppState {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 103, 104]);
        let ws = workspace(&mut state, 0);
        ws.insert_window_in_column(102, 0).unwrap();
        ws.focus_window(101).unwrap();
        add_windows(&mut state, 1, &[201, 202]);
        workspace(&mut state, 1).focus_window(201).unwrap();
        state.sync_foreground_window();
        state
    }

    #[test]
    fn arrows_leave_a_column_past_its_outermost_visible_window() {
        use OverviewDirection::*;
        for tabbed in [true, false] {
            let mut state = test_state();
            add_windows(&mut state, 0, &[100]);
            let ws = workspace(&mut state, 1);
            ws.insert_window(201, None).unwrap();
            for wid in [202, 203, 204] {
                ws.insert_window_in_column(wid, 0).unwrap();
            }
            ws.focus_window(201).unwrap();
            if tabbed {
                ws.toggle_focused_column_tabbed_mode();
            }
            assert!(ws.mark_minimized(204));
            state.sync_foreground_window();
            open(&mut state);
            for (step, (direction, expected)) in [
                (Down, (1, Some(201))),
                (Down, (1, Some(202))),
                (Down, (1, Some(203))),
                (Down, (2, None)),
                (Up, (1, Some(203))),
                (Up, (1, Some(202))),
                (Up, (1, Some(201))),
                (Up, (0, Some(100))),
            ]
            .into_iter()
            .enumerate()
            {
                navigate(&mut state, direction);
                assert_eq!(sent(&state), expected, "tabbed={tabbed}, step {step}");
            }
        }
    }

    #[test]
    fn tabs_still_cycle_on_the_desktop() {
        let mut state = test_state();
        state.config.behavior.workspace_edge_wrap = WorkspaceEdgeWrap::Clamp;
        add_windows(&mut state, 0, &[101]);
        let ws = workspace(&mut state, 0);
        ws.insert_window_in_column(102, 0).unwrap();
        ws.focus_window(101).unwrap();
        ws.toggle_focused_column_tabbed_mode();
        let focused = |state: &AppState| state.focused_workspace().unwrap().focused_window();
        for expected in [102, 101] {
            assert_eq!(state.handle_command(IpcCommand::FocusDown), IpcResponse::Ok);
            assert_eq!(focused(&state), Some(expected));
        }
        assert_eq!(state.active_workspace_idx(1), 0);
    }

    #[test]
    fn arrows_move_the_focus_and_cross_to_the_next_workspace() {
        use OverviewDirection::*;
        let mut state = navigation_state();
        open(&mut state);
        for (step, (direction, expected)) in [
            (Left, (0, Some(101))),
            (Up, (0, Some(101))),
            (Down, (0, Some(102))),
            (Right, (0, Some(103))),
            (Right, (0, Some(104))),
            (Right, (0, Some(104))),
            (Down, (1, Some(201))),
            (Right, (1, Some(202))),
            (Down, (2, None)),
            (Left, (2, None)),
            (Up, (1, Some(202))),
            (Up, (0, Some(104))),
        ]
        .into_iter()
        .enumerate()
        {
            navigate(&mut state, direction);
            assert_eq!(sent(&state), expected, "step {step}");
            assert_eq!(state.active_workspace_idx(1), expected.0);
            assert_eq!(state.previous_focused_hwnd, expected.1);
        }
        assert!(state.foreground_sync_targets.is_empty());
        assert!(state.foreground_release_requests.is_empty());

        state.toggle_overview();
        assert_eq!(state.foreground_sync_targets, [Some(104)]);
    }

    #[test]
    fn arrows_pass_a_fullscreen_window_and_leave_it_fullscreen() {
        for follows in [true, false] {
            for floating in [None, Some(false), Some(true)] {
                let mut state = navigation_state();
                state.config.behavior.fullscreen_follows_focus = follows;
                let ws = workspace(&mut state, 0);
                if let Some(pinned) = floating {
                    ws.add_floating(301, Rect::new(2000, 100, 400, 300))
                        .unwrap();
                    assert!(!pinned || ws.set_floating_pinned(301, true));
                }
                ws.toggle_fullscreen();
                let fullscreen = ws.fullscreen_window_id();
                state.previous_focused_hwnd = Some(if floating.is_some() { 301 } else { 101 });
                open(&mut state);
                navigate(&mut state, OverviewDirection::Down);
                assert_eq!(sent(&state).0, 1);
                navigate(&mut state, OverviewDirection::Up);
                assert_eq!(sent(&state).0, 0);
                assert!(fullscreen.is_some());
                assert_eq!(workspace(&mut state, 0).fullscreen_window_id(), fullscreen);
            }
        }
    }

    #[test]
    fn arrows_stop_at_the_last_workspace_unless_configured_to_wrap() {
        use OverviewDirection::*;
        for (wrap, expected) in [
            (WorkspaceEdgeWrap::Off, [8, 0]),
            (WorkspaceEdgeWrap::Clamp, [8, 0]),
            (WorkspaceEdgeWrap::Wrap, [0, 8]),
        ] {
            let mut state = test_state();
            state.config.behavior.workspace_edge_wrap = wrap;
            add_windows(&mut state, 0, &[101]);
            add_windows(&mut state, 8, &[901]);
            open(&mut state);
            for (from, direction, forward, expected) in
                [(8, Down, true, expected[0]), (0, Up, false, expected[1])]
            {
                send(&mut state, OverviewEvent::FocusWorkspace(from));
                navigate(&mut state, direction);
                assert_eq!(sent(&state).0, expected, "{wrap:?} {direction:?}");
                send(&mut state, OverviewEvent::FocusWorkspace(from));
                send(&mut state, OverviewEvent::StepWorkspace { forward });
                assert_eq!(sent(&state).0, expected, "{wrap:?} step {forward}");
            }
        }
    }

    #[test]
    fn steps_visit_the_workspaces_that_are_shown() {
        for step in [
            |forward| OverviewEvent::StepWorkspace { forward },
            |forward| OverviewEvent::Navigate {
                direction: if forward {
                    OverviewDirection::Down
                } else {
                    OverviewDirection::Up
                },
                generation: SESSION,
                binding_generation: None,
            },
        ] {
            for (skip_empty, steps) in [
                (
                    false,
                    [
                        (true, (1, None)),
                        (true, (2, Some(301))),
                        (true, (3, None)),
                        (false, (2, Some(301))),
                        (false, (1, None)),
                        (false, (0, Some(101))),
                    ],
                ),
                (
                    true,
                    [
                        (true, (2, Some(301))),
                        (true, (3, None)),
                        // Nothing further down, though there are more workspaces.
                        (true, (3, None)),
                        (false, (2, Some(301))),
                        (false, (0, Some(101))),
                        (false, (0, Some(101))),
                    ],
                ),
            ] {
                let mut state = test_state();
                state.config.behavior.skip_empty_workspaces = skip_empty;
                add_windows(&mut state, 0, &[101]);
                add_windows(&mut state, 2, &[301]);
                open(&mut state);
                for (forward, expected) in steps {
                    send(&mut state, step(forward));
                    assert_eq!(sent(&state), expected, "skip={skip_empty} {forward}");
                }
            }
        }
    }

    #[test]
    fn floating_focus_crosses_workspaces_too() {
        let mut state = navigation_state();
        workspace(&mut state, 0)
            .add_floating(301, Rect::new(2000, 100, 400, 300))
            .unwrap();
        state.previous_focused_hwnd = Some(301);
        open(&mut state);
        navigate(&mut state, OverviewDirection::Down);
        assert_eq!(sent(&state), (1, Some(201)));
    }

    #[test]
    fn digits_and_steps_change_the_workspace() {
        let mut state = navigation_state();
        open(&mut state);
        for (event, expected) in [
            (OverviewEvent::FocusWorkspace(1), (1, Some(201))),
            (OverviewEvent::FocusWorkspace(4), (4, None)),
            (OverviewEvent::FocusWorkspace(9), (4, None)),
            (OverviewEvent::StepWorkspace { forward: false }, (3, None)),
            (OverviewEvent::FocusWorkspace(0), (0, Some(101))),
            (
                OverviewEvent::StepWorkspace { forward: true },
                (1, Some(201)),
            ),
        ] {
            send(&mut state, event);
            assert_eq!(sent(&state), expected, "{event:?}");
        }
        assert!(state.foreground_sync_targets.is_empty());
        assert!(state.foreground_release_requests.is_empty());
    }

    #[test]
    fn stale_input_does_nothing() {
        let mut state = navigation_state();
        open(&mut state);
        for (generation, binding_generation) in
            [(SESSION + 1, Some(BINDINGS)), (SESSION, Some(BINDINGS + 1))]
        {
            send(
                &mut state,
                OverviewEvent::Navigate {
                    direction: OverviewDirection::Right,
                    generation,
                    binding_generation,
                },
            );
            send(
                &mut state,
                OverviewEvent::MoveWindow {
                    window_id: 101,
                    forward: true,
                    generation,
                    binding_generation,
                },
            );
            assert_eq!(sent(&state), (0, Some(101)));
            assert_eq!(state.find_window_workspace(101), Some((1, 0)));
        }
        send(
            &mut state,
            OverviewEvent::Navigate {
                direction: OverviewDirection::Right,
                generation: SESSION,
                binding_generation: None,
            },
        );
        assert_eq!(sent(&state), (0, Some(103)));
    }

    #[test]
    fn events_are_left_alone_while_no_strip_is_open() {
        let mut state = navigation_state();
        for event in [
            OverviewEvent::Navigate {
                direction: OverviewDirection::Right,
                generation: SESSION,
                binding_generation: None,
            },
            OverviewEvent::FocusWorkspace(1),
            OverviewEvent::StepWorkspace { forward: true },
        ] {
            assert!(!state.handle_strip_event(event, BINDINGS, |_| true));
        }
        assert_eq!(state.active_workspace_idx(1), 0);
        assert_eq!(state.previous_focused_hwnd, Some(101));
    }

    #[test]
    fn clicks_go_there_first_and_then_close() {
        for (event, workspace, focused) in [
            (OverviewEvent::ActivateWindow(104), 0, 104),
            (OverviewEvent::ActivateWindow(202), 1, 202),
            (OverviewEvent::ActivateWindow(301), 1, 301),
            (
                OverviewEvent::SwitchWorkspace {
                    monitor_id: None,
                    workspace_index: 1,
                },
                1,
                201,
            ),
        ] {
            let mut state = navigation_state();
            self::workspace(&mut state, 1)
                .add_floating(301, Rect::new(2000, 100, 400, 300))
                .unwrap();
            open(&mut state);
            send(&mut state, event);
            assert!(!state.overview_open, "{event:?}");
            assert!(state.open_strip.is_none());
            assert_eq!(state.active_workspace_idx(1), workspace);
            assert_eq!(state.foreground_sync_targets, [Some(focused)], "{event:?}");
        }
    }

    #[test]
    fn the_focus_goes_along_with_a_moved_window() {
        let mut state = navigation_state();
        open(&mut state);
        for (window_id, forward, expected) in [
            (101, true, (1, Some(101))),
            (101, true, (2, Some(101))),
            (101, false, (1, Some(101))),
            (101, false, (0, Some(101))),
            // Already at the top.
            (101, false, (0, Some(101))),
            // Closed in the meantime.
            (999, true, (0, Some(101))),
        ] {
            send(
                &mut state,
                OverviewEvent::MoveWindow {
                    window_id,
                    forward,
                    generation: SESSION,
                    binding_generation: Some(BINDINGS),
                },
            );
            assert_eq!(sent(&state), expected, "{window_id} {forward}");
            assert_eq!(state.find_window_workspace(101), Some((1, expected.0)));
            assert_eq!(state.previous_focused_hwnd, Some(101));
        }
        assert!(state.foreground_sync_targets.is_empty());
    }

    #[test]
    fn commands_keep_the_strip_open_and_close_the_grid() {
        for layout in [OverviewLayout::Strip, OverviewLayout::Grid] {
            let mut state = navigation_state();
            state.config.overview.layout = layout;
            state.toggle_overview();
            command(&mut state, IpcCommand::SwitchWorkspace { index: 2 });
            assert_eq!(state.active_workspace_idx(1), 1);
            assert_eq!(state.overview_open, layout == OverviewLayout::Strip);
        }

        let mut state = navigation_state();
        open(&mut state);
        command(&mut state, IpcCommand::FocusRight);
        assert_eq!(sent(&state), (0, Some(103)));
        let before = state.open_strip.as_ref().unwrap().model.clone();
        command(&mut state, IpcCommand::Scroll { delta: 200.0 });
        assert_ne!(state.open_strip.as_ref().unwrap().model, before);
        state.config.overview.zoom = 0.3;
        state.settle_strip_after_event();
        assert_eq!(state.open_strip.as_ref().unwrap().model.zoom, 0.3);
        assert!(state.foreground_sync_targets.is_empty());
    }

    #[test]
    fn floating_focus_is_remembered_across_switches() {
        let mut state = navigation_state();
        workspace(&mut state, 0)
            .add_floating(301, Rect::new(2000, 100, 400, 300))
            .unwrap();
        state.previous_focused_hwnd = Some(301);
        open(&mut state);
        send(&mut state, OverviewEvent::FocusWorkspace(1));
        assert_eq!(sent(&state), (1, Some(201)));
        send(&mut state, OverviewEvent::FocusWorkspace(0));
        assert_eq!(sent(&state), (0, Some(301)));
        state.toggle_overview();
        assert_eq!(state.foreground_sync_targets, [Some(301)]);
    }

    #[test]
    fn closing_on_an_empty_workspace_parks_the_foreground() {
        let mut state = navigation_state();
        open(&mut state);
        // Not even when another window has just taken the foreground.
        state.injected_foreground_hwnd = Some(Some(201));
        send(&mut state, OverviewEvent::FocusWorkspace(4));
        assert!(state.foreground_release_requests.is_empty());
        state.injected_foreground_hwnd = Some(Some(OVERLAY));
        state.toggle_overview();
        assert_eq!(state.foreground_sync_targets, [None]);
        assert_eq!(state.foreground_release_requests, [(OVERLAY, WORK_AREA)]);
        assert!(!state.overview_focus_pending);
    }

    #[test]
    fn focus_events_from_underneath_do_not_move_the_focus() {
        let mut state = navigation_state();
        open(&mut state);
        state.handle_window_event(leopardwm_platform_win32::WindowEvent::Focused(201, 0));
        state.settle_strip_after_event();
        assert_eq!(sent(&state), (0, Some(101)));
    }

    #[test]
    fn a_window_that_takes_the_foreground_keeps_it() {
        let mut state = navigation_state();
        open(&mut state);
        state.injected_foreground_hwnd = Some(Some(201));
        state.handle_window_event(leopardwm_platform_win32::WindowEvent::Focused(201, 0));
        assert_eq!(state.previous_focused_hwnd, Some(201));
        assert!(state.dismiss_strip());
        assert!(!state.overview_open);
        assert_eq!(state.active_workspace_idx(1), 1);
        assert!(state.foreground_sync_targets.is_empty());
        assert!(LINED_UP.take().is_empty());

        // Not one of ours, like the Start menu.
        self::workspace(&mut state, 1)
            .add_floating(301, Rect::new(2000, 100, 400, 300))
            .unwrap();
        for (index, focused, next) in [
            (1, None, Some(101)),
            (2, Some(301), Some(301)),
            (3, None, None),
        ] {
            open(&mut state);
            command(&mut state, IpcCommand::SwitchWorkspace { index });
            if let Some(wid) = focused {
                state.previous_focused_hwnd = Some(wid);
                state.settle_strip_after_event();
            }
            // As its focus event leaves it.
            state.previous_focused_hwnd = None;
            state.injected_foreground_hwnd = Some(Some(700));
            assert!(state.dismiss_strip());
            assert!(state.foreground_sync_targets.is_empty());
            assert!(state.foreground_release_requests.is_empty());
            assert!(!state.dismiss_strip());
            assert_eq!(LINED_UP.take(), [next]);
        }
    }

    #[test]
    fn resize_commands_flash_no_hint_over_the_strip() {
        let mut state = navigation_state();
        assert!(state.resize_hint_rect().is_some());
        open(&mut state);
        assert_eq!(state.resize_hint_rect(), None);
    }

    #[test]
    fn commands_move_the_foreground_once_the_strip_has_lost_it() {
        let mut state = navigation_state();
        open(&mut state);
        command(&mut state, IpcCommand::FocusRight);
        assert!(state.foreground_sync_targets.is_empty());

        state.injected_foreground_hwnd = Some(Some(700));
        state.open_strip.as_mut().unwrap().closes_itself = true;
        command(&mut state, IpcCommand::SwitchWorkspace { index: 2 });
        assert_eq!(state.foreground_sync_targets, [Some(201)]);
        assert!(state.dismiss_strip());
        assert_eq!(state.active_workspace_idx(1), 1);
        assert_eq!(state.previous_focused_hwnd, Some(201));
    }

    #[test]
    fn a_window_still_cloaked_at_the_close_is_activated_later() {
        const CLOAKED: u64 = u64::MAX - 7001;
        struct Uncloak;
        impl Drop for Uncloak {
            fn drop(&mut self) {
                leopardwm_platform_win32::unmark_ghost_cloaked(CLOAKED);
            }
        }

        let _desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
        let mut state = test_state();
        add_windows(&mut state, 0, &[CLOAKED]);
        let placeholder =
            leopardwm_platform_win32::focus_placeholder::FocusPlaceholder::new().unwrap();
        let placeholder_id = placeholder.window_id();
        state.focus_placeholder = Some(placeholder);
        open(&mut state);
        let _uncloak = Uncloak;
        leopardwm_platform_win32::mark_ghost_cloaked(CLOAKED);

        state.toggle_overview();
        assert_eq!(state.foreground_release_requests, [(OVERLAY, WORK_AREA)]);
        assert!(state.overview_focus_pending);

        state.injected_foreground_hwnd = Some(Some(placeholder_id));
        state.foreground_sync_targets.clear();
        state.settle_strip_after_event();
        assert!(state.foreground_sync_targets.is_empty());

        leopardwm_platform_win32::unmark_ghost_cloaked(CLOAKED);
        state.settle_strip_after_event();
        assert_eq!(state.foreground_sync_targets, [Some(CLOAKED)]);
        assert!(!state.overview_focus_pending);
    }

    #[test]
    fn desktop_does_not_animate_under_the_strip() {
        let mut state = navigation_state();
        state.sync_workspace_motion();
        let ws = workspace(&mut state, 0);
        ws.set_scroll_offset(0.0);
        ws.animate_scroll_to(400.0, Some(200), Some(Easing::Linear));
        assert!(state.is_animating());

        open(&mut state);
        assert!(!state.is_animating());
        assert_eq!(state.workspaces[&1][0].scroll_offset(), 400.0);
        for cmd in [
            IpcCommand::FocusRight,
            IpcCommand::FocusRight,
            IpcCommand::MoveColumnLeft,
            IpcCommand::SwitchWorkspace { index: 2 },
            IpcCommand::SwitchWorkspace { index: 1 },
        ] {
            command(&mut state, cmd.clone());
            assert!(!state.is_animating(), "{cmd:?}");
            assert!(state.ghost_handles.is_empty());
        }
        // A workspace created while the strip is open.
        add_windows(&mut state, 5, &[601, 602, 603]);
        let ws = workspace(&mut state, 5);
        ws.focus_window(601).unwrap();
        ws.set_scroll_offset(0.0);
        ws.focus_window(603).unwrap();
        ws.ensure_focused_visible_animated(WORK_AREA.width);
        assert!(!ws.is_animating());
        let shown = &state.open_strip.as_ref().unwrap().model;
        assert_ne!(shown.scroll_ms, 0);
        assert!(!state.reduce_motion);

        state.toggle_overview();
        assert!(state.desktop_may_animate());
        command(&mut state, IpcCommand::SwitchWorkspace { index: 2 });
        assert!(state.layout_transition.is_some());
    }

    #[test]
    fn moving_the_focus_to_another_monitor_closes_the_strip() {
        let state = test_state();
        let mut monitors: Vec<MonitorInfo> = state.monitors.values().cloned().collect();
        monitors.push(MonitorInfo {
            monitor_path: None,
            id: 2,
            rect: Rect::new(3840, 0, 1920, 1080),
            work_area: Rect::new(3840, 0, 1920, 1040),
            is_primary: false,
            device_name: "DISPLAY2".to_string(),
            scale_factor: 1.0,
        });
        let mut state = AppState::new_with_config(state.config.clone(), monitors);
        state.focused_monitor = 1;
        state.config.behavior.focus_crosses_monitors = true;
        add_windows(&mut state, 0, &[101]);
        state
            .ensure_workspace_exists(2, 0)
            .unwrap()
            .insert_window(501, None)
            .unwrap();
        state.sync_foreground_window();
        open(&mut state);

        navigate(&mut state, OverviewDirection::Right);
        assert_eq!(sent(&state), (0, Some(101)));
        assert_eq!(state.focused_monitor, 1);

        command(&mut state, IpcCommand::FocusRight);
        assert_eq!(state.focused_monitor, 2);
        assert!(!state.overview_open);
        assert_eq!(state.foreground_sync_targets, [Some(501)]);
    }

    #[test]
    fn hotkeys_leave_minimized_windows_alone() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        let ws = workspace(&mut state, 0);
        ws.insert_window_in_column(102, 0).unwrap();
        ws.insert_window_in_column(103, 0).unwrap();
        ws.focus_window(101).unwrap();
        ws.mark_minimized(102);
        open(&mut state);
        let allowed = |state: &AppState| {
            crate::input_command_allowed(state, &IpcCommand::CloseWindow, Some(OVERLAY))
        };

        workspace(&mut state, 0).remove_window(101).unwrap();
        state.settle_strip_after_event();
        assert_eq!(sent(&state), (0, Some(103)));
        assert_eq!(state.focused_command_target(), Some(103));
        assert!(allowed(&state));

        workspace(&mut state, 0).mark_minimized(103);
        state.settle_strip_after_event();
        assert_eq!(sent(&state), (0, None));
        assert!(!allowed(&state));
    }

    #[test]
    fn hotkeys_act_on_the_focused_window_under_the_strip() {
        let mut state = navigation_state();
        open(&mut state);
        let cmd = IpcCommand::MoveToWorkspace { index: 3 };
        assert!(crate::input_command_allowed(&state, &cmd, Some(OVERLAY)));
        assert!(!crate::input_command_allowed(&state, &cmd, Some(700)));

        // An ignored window took the foreground and the strip is zooming back in.
        state.injected_foreground_hwnd = Some(Some(700));
        state.open_strip.as_mut().unwrap().closes_itself = true;
        assert!(!crate::input_command_allowed(&state, &cmd, Some(700)));
        assert!(!crate::input_command_allowed(&state, &cmd, Some(OVERLAY)));

        state.injected_foreground_hwnd = Some(Some(OVERLAY));
        state.toggle_overview();
        assert!(!crate::input_command_allowed(&state, &cmd, Some(OVERLAY)));
    }

    #[test]
    fn strip_ignores_all_monitors_including_on_reload() {
        let mut config = Config::default();
        config.overview.layout = OverviewLayout::Strip;
        config.overview.all_monitors = true;
        let secondary_area = Rect::new(3840, 0, 1280, 720);
        let mut state = AppState::new_with_config(
            config.clone(),
            vec![
                MonitorInfo {
                    monitor_path: None,
                    id: 1,
                    rect: Rect::new(1920, 0, 1920, 1080),
                    work_area: WORK_AREA,
                    is_primary: true,
                    device_name: "DISPLAY1".to_string(),
                    scale_factor: 1.0,
                },
                MonitorInfo {
                    monitor_path: None,
                    id: 2,
                    rect: Rect::new(3840, 0, 1280, 760),
                    work_area: secondary_area,
                    is_primary: false,
                    device_name: "DISPLAY2".to_string(),
                    scale_factor: 1.0,
                },
            ],
        );
        state.reduce_motion = false;
        state.injected_high_contrast = Some(false);
        state.focused_monitor = 1;
        add_windows(&mut state, 0, &[101]);
        state
            .ensure_workspace_exists(2, 0)
            .unwrap()
            .insert_window(501, None)
            .unwrap();

        open(&mut state);
        let strip = state.open_strip.as_ref().expect("strip open");
        assert_eq!(strip.monitor, 1);
        assert_eq!(strip.work_area, WORK_AREA);
        assert!(strip
            .model
            .workspaces
            .iter()
            .flat_map(|ws| &ws.windows)
            .all(|w| w.window_id != 501));

        // Toggling all_monitors alone leaves the strip open.
        config.overview.all_monitors = false;
        state.apply_config(config);
        assert!(state.overview_open);
        assert!(state.open_strip.is_some());
    }

    #[test]
    fn layout_reload_closes_open_overview_in_both_directions() {
        let mut state = navigation_state();
        let grid_cfg = Config::default();
        let strip_cfg = state.config.clone();

        // Strip -> Grid reload closes the strip and clears stale pending focus.
        open(&mut state);
        state.overview_focus_pending = true;
        state.apply_config(grid_cfg.clone());
        assert!(!state.overview_open);
        assert!(state.open_strip.is_none());
        assert!(state.covered_monitor.is_none());
        state.settle_strip_after_event();
        assert!(!state.overview_focus_pending);
        assert_eq!(state.overview_layout(), OverviewLayout::Grid);

        // Grid -> Strip reload closes the grid cleanly so the next open is strip.
        state.show_overview();
        assert!(state.overview_open);
        assert!(state.open_strip.is_none());
        state.apply_config(strip_cfg);
        assert!(!state.overview_open);
        assert_eq!(state.overview_layout(), OverviewLayout::Strip);
    }

    #[test]
    fn grid_pending_focus_survives_settle_strip_after_event() {
        let mut state = test_state();
        state.config.overview.layout = OverviewLayout::Grid;
        state.overview_focus_pending = true;
        state.settle_strip_after_event();
        assert!(state.overview_focus_pending);
    }

    #[test]
    fn strip_previews_use_settled_auto_and_single_column_full_width() {
        let mut state = test_state();
        state.config.layout.gap = 0;
        state.config.layout.outer_gap_left = 0;
        state.config.layout.outer_gap_right = 0;
        state.config.layout.outer_gap_top = 0;
        state.config.layout.outer_gap_bottom = 0;
        state.config.layout.auto_column_width = true;
        state.config.layout.auto_column_widths = [0.6, 0.5, 1.0 / 3.0];
        state.config.layout.single_column_full_width = true;
        state.apply_config(state.config.clone());

        add_windows(&mut state, 0, &[101, 102]);
        add_windows(&mut state, 1, &[201]);
        // Exercise show_overview directly so stale inactive workspaces must be
        // prepared by the strip path itself.
        state.show_overview();
        let shown = &state.open_strip.as_ref().expect("strip open").model;
        let ws_windows = |idx| {
            shown
                .workspaces
                .iter()
                .find(|ws| ws.workspace_index == idx)
                .unwrap()
                .windows
                .as_slice()
        };

        let ws0 = ws_windows(0);
        assert_eq!(ws0.len(), 2);
        assert_eq!(ws0[0].rect.width, WORK_AREA.width / 2);
        assert_eq!(ws0[1].rect.width, WORK_AREA.width / 2);

        let ws1 = ws_windows(1);
        assert_eq!(ws1.len(), 1);
        assert_eq!(ws1[0].rect.width, WORK_AREA.width);
    }

    #[test]
    fn strip_hides_tab_strip_on_short_rows() {
        let mut state = test_state();
        state.paused = false;
        state.config.appearance.tab_strip_height = 30;
        state.config.layout.gap = 10;
        state.config.layout.rows.workspaces = vec![crate::config::WorkspaceRowsConfig {
            workspaces: vec![1],
            split: vec!["1%".to_string(), "99%".to_string()],
        }];
        state.apply_config(state.config.clone());
        add_tabbed_column(&mut state, 0);
        // Row 0 gets only ~10px, far too short for a 30px tab strip.
        assert!(!workspace(&mut state, 0).column_has_tab_strip_room(0, 0, WORK_AREA));
        assert!(windows(&state, 0).iter().all(|w| w.tab_strip.is_none()));
    }

    #[test]
    fn opening_overview_cancels_modifier_drag_and_keeps_native_drag() {
        use windows::core::w;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
        };
        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("STATIC"),
                w!("overview drag fixture"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                200,
                150,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let _owned = OwnedWindow(hwnd);
        let wid = hwnd.0 as usize as u64;

        let mut state = test_state();
        add_windows(&mut state, 0, &[wid]);
        state.sync_foreground_window();
        let mod_capture = leopardwm_platform_win32::MoveStartCapture {
            rect: Rect::new(0, 0, 200, 150),
            generation: 1,
            modifier_drag: true,
        };
        state.handle_window_event(leopardwm_platform_win32::WindowEvent::MoveSizeStart(
            wid,
            Some(mod_capture),
        ));
        assert_eq!(state.drag_state.as_ref().map(|d| d.hwnd), Some(wid));

        open(&mut state);
        assert!(state.drag_state.is_none());
        assert!(matches!(
            state.pending_drag_hint,
            Some(crate::state::DragHintAction::Hide)
        ));

        // Queued modifier start while overview is open is ignored.
        state.handle_window_event(leopardwm_platform_win32::WindowEvent::MoveSizeStart(
            wid,
            Some(mod_capture),
        ));
        assert!(state.drag_state.is_none());

        // An ordinary native OS drag is left intact when overview opens.
        state.toggle_overview();
        state.handle_window_event(leopardwm_platform_win32::WindowEvent::MoveSizeStart(
            wid, None,
        ));
        assert_eq!(state.drag_state.as_ref().map(|d| d.hwnd), Some(wid));
        open(&mut state);
        assert_eq!(state.drag_state.as_ref().map(|d| d.hwnd), Some(wid));
    }

    #[test]
    fn dismissing_for_shell_desktop_skips_line_up() {
        use windows::core::w;
        use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, WNDCLASSW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        unsafe extern "system" fn proc(
            hwnd: HWND,
            msg: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                unsafe {
                    let _ = DestroyWindow(self.0);
                }
            }
        }
        let _desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
        let create = |class| unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("strip dismiss fixture"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
        };
        let worker_hwnd = create(w!("WorkerW")).unwrap_or_else(|_| unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: w!("WorkerW"),
                ..Default::default()
            };
            RegisterClassW(&wc);
            create(w!("WorkerW")).unwrap()
        });
        let _worker = OwnedWindow(worker_hwnd);
        let worker_id = worker_hwnd.0 as usize as u64;
        assert!(leopardwm_platform_win32::is_shell_desktop_window(worker_id));

        let other_hwnd = create(w!("STATIC")).unwrap();
        let _other = OwnedWindow(other_hwnd);
        let other_id = other_hwnd.0 as usize as u64;
        assert!(!leopardwm_platform_win32::is_shell_desktop_window(other_id));

        let mut state = navigation_state();
        for index in [1, 4] {
            open(&mut state);
            command(&mut state, IpcCommand::SwitchWorkspace { index });
            state.previous_focused_hwnd = None;
            state.injected_foreground_hwnd = Some(Some(worker_id));
            assert!(state.dismiss_strip());
            assert!(LINED_UP.take().is_empty(), "workspace index {index}");
        }

        open(&mut state);
        command(&mut state, IpcCommand::SwitchWorkspace { index: 1 });
        state.previous_focused_hwnd = None;
        state.injected_foreground_hwnd = Some(Some(other_id));
        assert!(state.dismiss_strip());
        assert_eq!(LINED_UP.take(), [Some(101)]);
    }

    #[test]
    fn strip_model_carries_configured_workspace_labels_and_refreshes() {
        let mut state = test_state();
        state.config.workspaces.names = vec![
            "web".to_string(),
            "".to_string(),
            "   ".to_string(),
            "  chat  ".to_string(),
        ];
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 3, &[401]);

        let labels_of = |model: &StripModel| {
            model
                .workspaces
                .iter()
                .map(|ws| (ws.workspace_index, ws.label.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            labels_of(&model(&state)),
            [
                (0, "1 web".to_string()),
                (1, "2".to_string()),
                (2, "3".to_string()),
                (3, "4 chat".to_string()),
                (4, "5".to_string()),
                (5, "6".to_string()),
                (6, "7".to_string()),
                (7, "8".to_string()),
                (8, "9".to_string()),
            ]
        );

        state.config.behavior.skip_empty_workspaces = true;
        assert_eq!(
            labels_of(&model(&state)),
            [
                (0, "1 web".to_string()),
                (3, "4 chat".to_string()),
                (4, "5".to_string()),
            ]
        );

        open(&mut state);
        state.config.workspaces.names[0] = "browser".to_string();
        state.config.workspaces.names[3] = "".to_string();
        state.refresh_strip();
        assert!(state.overview_open);
        assert!(state.open_strip.is_some());
        assert_eq!(
            labels_of(&state.open_strip.as_ref().unwrap().model),
            [
                (0, "1 browser".to_string()),
                (3, "4".to_string()),
                (4, "5".to_string()),
            ]
        );
    }
}
