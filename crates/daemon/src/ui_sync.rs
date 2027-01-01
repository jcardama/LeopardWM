use crate::state::*;
use leopardwm_core_layout::{Column, Workspace};
use leopardwm_platform_win32::get_process_executable;
use leopardwm_platform_win32::tab_strip::{TabLabel, TabStripColors};
use tracing::{debug, info};

#[cfg(test)]
pub(crate) fn is_same_process_hwnd(wid: u64) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;

    let mut pid = 0;
    let thread = unsafe { GetWindowThreadProcessId(HWND(wid as *mut _), Some(&mut pid)) };
    thread != 0 && pid == std::process::id()
}

pub(crate) fn restore_minimized_for_focus(wid: u64) {
    #[cfg(test)]
    if !is_same_process_hwnd(wid) {
        // Model-only tests use placeholder IDs that can resolve to real HWNDs.
        // Fixture windows are owned by this test process; user windows are not.
        return;
    }
    if leopardwm_platform_win32::window_minimized_state(wid) == Some(true)
        && !leopardwm_platform_win32::is_placement_cloaked(wid)
    {
        let _ = leopardwm_platform_win32::set_foreground_window(wid);
    }
}

pub(crate) fn restore_minimized_for_focus_with_identity(wid: u64, expected_token: Option<u64>) {
    #[cfg(test)]
    if std::env::var_os("LEOPARDWM_TEST_PLACEMENT_CHILD").is_none() || !is_same_process_hwnd(wid) {
        let _ = expected_token;
        return;
    }
    if leopardwm_platform_win32::window_minimized_state(wid) == Some(true)
        && !leopardwm_platform_win32::is_placement_cloaked(wid)
    {
        let _ = leopardwm_platform_win32::set_foreground_window_if_responsive(wid, expected_token);
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum BorderDecision {
    Hidden,
    Show { color_bgr: u32, corner_radius: f32 },
}

#[derive(Default)]
struct FocusBorderRule {
    border_hidden: bool,
    color_bgr: Option<u32>,
    corner_style: Option<crate::config::CornerStyle>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DepartingFocusDecision {
    pub recover: bool,
    pub suppress_landing_resync: bool,
    pub replacement_hwnd: Option<u64>,
}

/// Why a window is leaving management. A replaced lifetime is not an OS
/// Destroyed or Hidden: the HWND in the foreground is already the new window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DepartureCause {
    Event,
    ReplacedLifetime,
}

pub(crate) fn departing_focus_decision(
    was_tracked_focus: bool,
    departing_hwnd: u64,
    foreground: Option<u64>,
    foreground_is_valid: bool,
) -> DepartingFocusDecision {
    let replacement_hwnd = match foreground {
        Some(id) if id != 0 && id != departing_hwnd && foreground_is_valid => Some(id),
        _ => None,
    };
    DepartingFocusDecision {
        recover: was_tracked_focus && replacement_hwnd.is_none(),
        suppress_landing_resync: replacement_hwnd.is_some(),
        replacement_hwnd,
    }
}

pub(crate) fn should_sync_foreground_on_animation_landing(
    paused: bool,
    suppress_landing_focus_resync: bool,
) -> bool {
    !paused && !suppress_landing_focus_resync
}

fn tab_icon(
    cache: &mut std::collections::HashMap<u64, Option<isize>>,
    hwnd: u64,
    refresh: bool,
    query: impl FnOnce(u64) -> Option<isize>,
) -> Option<isize> {
    if !refresh {
        if let Some(&icon) = cache.get(&hwnd) {
            return icon;
        }
    }
    let icon = query(hwnd);
    cache.insert(hwnd, icon);
    icon
}

fn tab_icon_with_scope(
    cache: &mut std::collections::HashMap<u64, Option<isize>>,
    scoped: Option<&mut std::collections::HashMap<u64, Option<isize>>>,
    hwnd: u64,
    refresh: bool,
    query: impl FnOnce(u64) -> Option<isize>,
) -> Option<isize> {
    if refresh {
        if let Some(scoped) = scoped {
            if let Some(&icon) = scoped.get(&hwnd) {
                cache.insert(hwnd, icon);
                return icon;
            }
            let icon = tab_icon(cache, hwnd, true, query);
            scoped.insert(hwnd, icon);
            return icon;
        }
    }
    tab_icon(cache, hwnd, refresh, query)
}

impl AppState {
    /// Deduplicate icon probes (`WM_GETICON`) across back-to-back refreshes in
    /// the same synchronous turn (`apply_layout` + `sync_foreground_window`, or
    /// window event + overview rebuild) without ever reusing stale observations
    /// from an earlier turn.
    pub(crate) fn with_icon_refresh_scope<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        if self.refresh_icon_observations.is_some() {
            return f(self);
        }
        self.refresh_icon_observations = Some(std::collections::HashMap::new());
        let result = f(self);
        self.refresh_icon_observations = None;
        result
    }
    /// Read high contrast live so toggling it overrides the configured border
    /// color immediately, without waiting for a config reload.
    fn high_contrast_enabled(&self) -> bool {
        #[cfg(test)]
        if let Some(value) = self.injected_high_contrast {
            return value;
        }
        leopardwm_platform_win32::is_high_contrast_enabled()
    }

    pub(crate) fn border_color_bgr(&self) -> Option<u32> {
        if self.high_contrast_enabled() {
            return Some(leopardwm_platform_win32::get_system_highlight_color_bgr());
        }
        hex_rgb_to_bgr(&self.config.appearance.active_border_color)
    }

    pub(crate) fn refresh_high_contrast(&mut self) -> bool {
        let now = leopardwm_platform_win32::is_high_contrast_enabled();
        if now != self.high_contrast {
            self.high_contrast = now;
            // Theme change invalidates DWM invisible border metrics
            leopardwm_platform_win32::clear_inset_cache();
            if now {
                info!("High contrast mode: border color overridden with system highlight color");
            } else {
                info!("High contrast mode disabled: using config border color");
            }
            true
        } else {
            false
        }
    }

    pub(crate) fn border_position(&self) -> leopardwm_platform_win32::border::BorderPosition {
        if self.config.appearance.active_border_position == "inside" {
            leopardwm_platform_win32::border::BorderPosition::Inside
        } else {
            leopardwm_platform_win32::border::BorderPosition::Outside
        }
    }

    /// A floating window dragged to another monitor stays in its original
    /// workspace, so its scale follows the monitor under the window. The live
    /// rect is read because the stored one lags the move being painted.
    fn window_scale_factor(&self, hwnd: u64) -> f64 {
        let Some((workspace_monitor, ws_idx)) = self.find_window_workspace(hwnd) else {
            return 1.0;
        };
        let floating_rect = self
            .workspaces
            .get(&workspace_monitor)
            .and_then(|workspaces| workspaces.get(ws_idx))
            .and_then(|ws| ws.floating_windows().iter().find(|f| f.id == hwnd))
            .map(|f| leopardwm_platform_win32::get_window_visible_rect(hwnd).unwrap_or(f.rect));
        floating_rect
            .and_then(|rect| {
                self.monitors
                    .values()
                    .find(|m| m.contains_rect_center(&rect))
            })
            .or_else(|| self.monitors.get(&workspace_monitor))
            .map_or(1.0, |m| m.scale_factor)
    }

    pub(crate) fn scaled_border_width(&self, hwnd: u64) -> u32 {
        (self.config.appearance.active_border_width as f64 * self.window_scale_factor(hwnd)).round()
            as u32
    }

    /// How the focus border looks around `hwnd` while that has the focus.
    pub(crate) fn border_decision(&self, hwnd: u64) -> BorderDecision {
        if self.paused
            || self.is_application_fullscreen(hwnd)
            || self
                .focused_workspace()
                .is_some_and(|ws| ws.is_fullscreen())
            || self.find_window_workspace(hwnd).is_none()
            || !self.config.appearance.active_border
        {
            BorderDecision::Hidden
        } else {
            let rule = self.focus_border_rule(hwnd);
            let color = if self.high_contrast_enabled() {
                Some(leopardwm_platform_win32::get_system_highlight_color_bgr())
            } else {
                rule.color_bgr
                    .or_else(|| hex_rgb_to_bgr(&self.config.appearance.active_border_color))
            };
            match (rule.border_hidden, color) {
                (true, _) | (_, None) => BorderDecision::Hidden,
                (false, Some(color_bgr)) => BorderDecision::Show {
                    color_bgr,
                    corner_radius: self.corner_radius_for_window(hwnd, rule.corner_style),
                },
            }
        }
    }

    /// During a tiled drag, anchor the border to the layout slot rather than
    /// following the OS-dragged window.
    pub(crate) fn show_border(&self, hwnd: u64) {
        // The strip overview draws its own border over the desktop.
        if self.open_strip.is_some() {
            return;
        }
        // Explicit workspace switches defer the border until the completion tick
        // clears the transition, so it does not paint while sliding onto the monitor.
        if self
            .layout_transition
            .as_ref()
            .is_some_and(|transition| transition.defer_focus_border)
        {
            return;
        }
        #[cfg(test)]
        {
            self.border_show_count
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.last_border_show_hwnd
                .store(hwnd, std::sync::atomic::Ordering::Relaxed);
        }
        let decision = self.border_decision(hwnd);
        #[cfg(test)]
        {
            *self.last_border_decision.lock().unwrap() = Some(decision);
        }
        let Some(ref frame) = self.border_frame else {
            return;
        };
        let BorderDecision::Show {
            color_bgr: bgr,
            corner_radius,
        } = decision
        else {
            frame.hide();
            return;
        };
        let border_width = self.scaled_border_width(hwnd);
        if let Some(rect) = self.resize_preview_display_rect {
            frame.show_at_rect(
                rect,
                border_width,
                self.border_position(),
                bgr,
                corner_radius,
                hwnd,
            );
            return;
        }
        if let Some(drag) = self.drag_state.as_ref().filter(|drag| drag.is_tiled) {
            if drag.drop_toggled {
                frame.hide();
                return;
            }
            if let Some(layout_rect) = self.compute_window_layout_rect(hwnd) {
                frame.show_at_rect(
                    layout_rect,
                    border_width,
                    self.border_position(),
                    bgr,
                    corner_radius,
                    hwnd,
                );
            } else {
                frame.hide();
            }
            return;
        }
        // Tiled borders use layout slots because DWM bounds can lag placement.
        let (monitor_id, ws_idx) = self.find_window_workspace(hwnd).unwrap();
        let is_floating = self
            .workspaces
            .get(&monitor_id)
            .and_then(|v| v.get(ws_idx))
            .is_some_and(|ws| ws.is_floating(hwnd));
        if !is_floating {
            if let Some(layout_rect) = self.compute_window_layout_rect(hwnd) {
                if !self.is_physically_parked(hwnd) {
                    if let Some(overlay) =
                        self.compute_tiled_border_overlay_rect(hwnd, layout_rect, border_width)
                    {
                        frame.show_final_overlay(
                            overlay,
                            border_width,
                            self.border_position(),
                            bgr,
                            corner_radius,
                            hwnd,
                        );
                        return;
                    }
                }
            }
            frame.hide();
            return;
        }
        frame.show(
            hwnd,
            border_width,
            self.border_position(),
            bgr,
            corner_radius,
        );
    }

    pub(crate) fn compute_tiled_border_overlay_rect(
        &self,
        hwnd: u64,
        layout_rect: leopardwm_core_layout::Rect,
        border_width: u32,
    ) -> Option<leopardwm_core_layout::Rect> {
        let (monitor_id, ws_idx) = self.find_window_workspace(hwnd)?;
        let workspace = self.workspaces.get(&monitor_id)?.get(ws_idx)?;
        let animating = workspace.is_animating()
            || self
                .layout_transition
                .as_ref()
                .and_then(|transition| transition.start_rects.get(&hwnd))
                .is_some_and(|start| *start != layout_rect);
        // Use the current interpolated rect, not the previous frame's presentation.
        let content = if animating {
            layout_rect
        } else {
            self.expected_physical_rect(hwnd).unwrap_or(layout_rect)
        };
        let overlay = crate::physical_placement::expand_border_overlay(
            content,
            border_width,
            matches!(
                self.border_position(),
                leopardwm_platform_win32::border::BorderPosition::Outside
            ),
        );
        if animating {
            if self
                .current_physical_visibility(hwnd)
                .is_some_and(|visibility| visibility != leopardwm_core_layout::Visibility::Visible)
            {
                None
            } else if self.config.layout.offscreen_mode == crate::config::OffscreenMode::Bleed
                || workspace
                    .find_window_location_rc(hwnd)
                    .is_some_and(|(row, _, _)| workspace.is_animating_for_row(row))
            {
                Some(overlay)
            } else {
                let owner = self.monitors.get(&monitor_id)?.rect;
                if layout_rect.width <= owner.width
                    && layout_rect.height <= owner.height
                    && self.park_mode_requires_parking(layout_rect, monitor_id, owner)
                {
                    None
                } else {
                    self.project_decoration_rect(hwnd, overlay)
                }
            }
        } else {
            self.project_decoration_rect(hwnd, overlay)
        }
    }

    fn focus_border_rule(&self, hwnd: u64) -> FocusBorderRule {
        let mut resolved = FocusBorderRule::default();
        if !self
            .compiled_rules
            .iter()
            .any(|r| r.corner_style.is_some() || r.border_hidden || r.border_color_bgr.is_some())
        {
            return resolved;
        }
        let Some(info) = self.lookup_window_info(hwnd) else {
            return resolved;
        };
        let exe = get_process_executable(info.process_id).unwrap_or_default();
        for rule in &self.compiled_rules {
            if rule.matches(&info.class_name, &info.title, &exe, None) {
                resolved.border_hidden |= rule.border_hidden;
                resolved.color_bgr = resolved.color_bgr.or(rule.border_color_bgr);
                resolved.corner_style = resolved.corner_style.or(rule.corner_style);
            }
        }
        resolved
    }

    pub(crate) fn corner_radius_for_window(
        &self,
        hwnd: u64,
        style: Option<crate::config::CornerStyle>,
    ) -> f32 {
        let radius = style.map(|style| style.radius_px()).unwrap_or_else(|| {
            leopardwm_platform_win32::get_window_corner_radius(hwnd)
                .unwrap_or(leopardwm_platform_win32::border::DEFAULT_CORNER_RADIUS)
        });
        radius * self.window_scale_factor(hwnd) as f32
    }

    /// Interpolate the border with the windows, or it leads them by the full
    /// transition duration. Explicit workspace switches defer it until landing.
    pub(crate) fn compute_window_layout_rect(
        &self,
        hwnd: u64,
    ) -> Option<leopardwm_core_layout::Rect> {
        let (monitor_id, ws_idx) = self.find_window_workspace(hwnd)?;
        self.monitors.get(&monitor_id)?;
        let viewport = self.layout_viewport(monitor_id);
        let workspace = self.workspaces.get(&monitor_id)?.get(ws_idx)?;
        let mut placements = workspace.compute_placements_animated(viewport);
        if let Some(ref transition) = self.layout_transition {
            Self::apply_transition_interpolation(transition, &mut placements);
        }
        placements
            .iter()
            .find(|p| p.window_id == hwnd)
            .map(|p| p.rect)
    }

    pub(crate) fn hide_border(&self) {
        #[cfg(test)]
        self.border_hide_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if let Some(ref frame) = self.border_frame {
            frame.hide();
        }
    }

    fn overlays_deferred(&self) -> bool {
        self.paused
            || self.open_strip.is_some()
            || self
                .layout_transition
                .as_ref()
                .is_some_and(|t| t.defer_focus_border)
    }

    fn active_tab_strip_for_window(
        &self,
        hwnd: u64,
    ) -> Option<&leopardwm_platform_win32::tab_strip::TabStripOverlay> {
        let (monitor, ws_idx) = self.find_window_workspace(hwnd)?;
        let ws = self.workspaces.get(&monitor).and_then(|v| v.get(ws_idx))?;
        let (row_idx, col_idx, _) = ws.find_window_location_rc(hwnd)?;
        let is_active_tab = ws.column_for_row(row_idx, col_idx).is_some_and(|col| {
            col.is_tabbed()
                && col
                    .effective_visible_tab(|w| ws.is_minimized(w))
                    .and_then(|idx| col.get(idx))
                    == Some(hwnd)
        });
        if !is_active_tab {
            return None;
        }
        self.tab_strip_overlays
            .get(&(monitor, ws_idx, row_idx, col_idx))
    }

    pub(crate) fn raise_tab_strip_for_window(&self, hwnd: u64) {
        if self.overlays_deferred() {
            return;
        }
        if let Some(strip) = self.active_tab_strip_for_window(hwnd) {
            if let Some(ref frame) = self.border_frame {
                frame.restack_above_target_sync(hwnd);
            }
            strip.raise();
        }
    }

    pub(crate) fn restack_overlays_above_focused(&self, hwnd: u64) {
        if self.overlays_deferred() {
            return;
        }
        if let Some(strip) = self.active_tab_strip_for_window(hwnd) {
            if let Some(ref frame) = self.border_frame {
                frame.restack_above_target_sync(hwnd);
            }
            strip.raise();
        } else if let Some(ref frame) = self.border_frame {
            frame.restack_above_target(hwnd);
        }
    }

    pub(crate) fn reconcile_border_without_stealing_focus(&self) {
        self.reconcile_border_without_stealing_focus_for(None);
    }

    pub(crate) fn reconcile_border_without_stealing_focus_for(&self, replacement: Option<u64>) {
        if let Some(hwnd) = replacement {
            if self.find_window_workspace(hwnd).is_some() {
                self.show_border(hwnd);
                return;
            }
            self.hide_border();
            return;
        }
        if let Some(hwnd) = self.previous_focused_hwnd {
            if self.find_window_workspace(hwnd).is_some() {
                self.show_border(hwnd);
                return;
            }
        }
        self.hide_border();
    }

    pub(crate) fn hide_tab_strip(&self) {
        #[cfg(test)]
        self.tab_strip_hide_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for strip in self.tab_strip_overlays.values() {
            strip.hide();
        }
    }

    pub(crate) fn tab_strip_colors(&self) -> TabStripColors {
        // GDI COLORREF uses 0xBBGGRR, while config hex strings are RGB.
        let app = &self.config.appearance;
        TabStripColors {
            bg: hex_rgb_to_bgr(&app.tab_strip_bg).unwrap_or(0x1F1F1F),
            active_bg: hex_rgb_to_bgr(&app.tab_strip_active_bg).unwrap_or(0x303030),
            active_text: hex_rgb_to_bgr(&app.tab_strip_active_text).unwrap_or(0xFFFFFF),
            inactive_text: hex_rgb_to_bgr(&app.tab_strip_inactive_text).unwrap_or(0xA0A0A0),
            opacity: app.tab_strip_opacity,
        }
    }

    /// Physical height of a tab strip and its distance to the window below.
    pub(crate) fn tab_strip_height_and_gap(&self, scale: f64) -> (i32, i32) {
        let strip = crate::helpers::scale_tab_strip(
            self.config.appearance.tab_strip_height,
            self.config.layout.gap,
            scale,
        );
        (strip.height, strip.gap)
    }

    /// The tabs of a tabbed column with the window each stands for, and the
    /// index of the active one.
    pub(crate) fn column_tabs(
        &self,
        ws: &Workspace,
        col: &Column,
        visible_tab: usize,
        mut icon: impl FnMut(u64) -> Option<isize>,
    ) -> (Vec<(u64, TabLabel)>, usize) {
        let stored_active = col.active_tab_idx().unwrap_or(visible_tab);
        let active_idx = if col.get(stored_active).is_some_and(|w| !ws.is_minimized(w)) {
            stored_active
        } else {
            visible_tab
        };
        let tabs = col
            .windows()
            .iter()
            .filter(|&&w| w != crate::state::DRAG_PLACEHOLDER_HWND)
            .map(|&w| {
                let title = self
                    .tab_title_overrides
                    .get(&w)
                    .cloned()
                    .or_else(|| self.lookup_window_info(w).map(|info| info.title))
                    .unwrap_or_default();
                (
                    w,
                    TabLabel {
                        title,
                        icon: icon(w),
                    },
                )
            })
            .collect();
        (tabs, active_idx)
    }

    /// Strips persist across focus changes; changing focus only changes highlights.
    pub(crate) fn update_tab_strip(&mut self) {
        self.update_tab_strip_icons(true);
    }

    pub(crate) fn update_tab_strip_for_animation(&mut self) {
        self.update_tab_strip_icons(false);
    }

    fn update_tab_strip_icons(&mut self, refresh_icons: bool) {
        #[cfg(test)]
        self.tab_strip_update_count
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if !self.tab_icon_cache.is_empty() {
            let managed: std::collections::HashSet<_> =
                self.all_managed_window_ids().into_iter().collect();
            self.tab_icon_cache.retain(|hwnd, _| managed.contains(hwnd));
        }
        if self.tab_strip_action_tx.is_none() {
            return;
        }
        if self.paused {
            self.tab_strip_overlays.clear();
            return;
        }
        if self.tab_strip_overlays.is_empty()
            && !self.workspaces.iter().any(|(&monitor, workspaces)| {
                workspaces
                    .get(self.active_workspace_idx(monitor))
                    .is_some_and(|ws| {
                        !ws.is_fullscreen()
                            && ws
                                .rows()
                                .iter()
                                .any(|row| row.columns().iter().any(|col| col.is_tabbed()))
                    })
            })
        {
            return;
        }

        let mut icon_cache = std::mem::take(&mut self.tab_icon_cache);
        let mut scoped_icons = self.refresh_icon_observations.take();

        let colors = self.tab_strip_colors();
        let close_action = match self.config.behavior.tab_close_action {
            crate::config::TabCloseAction::CloseWindow => {
                leopardwm_platform_win32::TabCloseAction::CloseWindow
            }
            crate::config::TabCloseAction::Untab => leopardwm_platform_win32::TabCloseAction::Untab,
        };

        struct StripShow {
            rect: leopardwm_core_layout::Rect,
            tabs: Vec<TabLabel>,
            active_idx: usize,
            scale: f64,
            target_hwnd: u64,
        }
        let mut desired: std::collections::HashMap<(isize, usize, usize, usize), StripShow> =
            std::collections::HashMap::new();

        let monitor_ids: Vec<isize> = self.workspaces.keys().copied().collect();
        for monitor in monitor_ids {
            // Tab strips are topmost and would cover the strip overview.
            if self.covered_monitor == Some(monitor) {
                continue;
            }
            let ws_idx = self.active_workspace_idx(monitor);
            let viewport = self.layout_viewport(monitor);
            let Some(ws_vec) = self.workspaces.get(&monitor) else {
                continue;
            };
            let Some(ws) = ws_vec.get(ws_idx) else {
                continue;
            };
            if ws.is_fullscreen() {
                continue;
            }
            let scale = self
                .monitors
                .get(&monitor)
                .map(|m| m.scale_factor)
                .unwrap_or(1.0);
            for (row_idx, row) in ws.rows().iter().enumerate() {
                for (col_idx, col) in row.columns().iter().enumerate() {
                    if !col.is_tabbed() {
                        continue;
                    }
                    if !ws.column_has_tab_strip_room(row_idx, col_idx, viewport) {
                        continue;
                    }
                    let Some(visible_tab) = col.effective_visible_tab(|w| ws.is_minimized(w))
                    else {
                        continue;
                    };
                    let Some(visible_hwnd) = col.get(visible_tab) else {
                        continue;
                    };
                    if self.is_application_fullscreen(visible_hwnd) {
                        continue;
                    }
                    let Some(content_rect) = self.compute_window_layout_rect(visible_hwnd) else {
                        continue;
                    };
                    if self.is_physically_parked(visible_hwnd) {
                        continue;
                    }
                    let content_rect = self
                        .expected_physical_rect(visible_hwnd)
                        .unwrap_or(content_rect);
                    let strip = crate::helpers::scale_tab_strip(
                        self.config.appearance.tab_strip_height,
                        self.config.layout.gap,
                        scale,
                    );
                    let strip_rect = crate::physical_placement::tab_strip_rect(
                        content_rect,
                        strip.height,
                        strip.gap,
                    );
                    let Some(rect) = self.project_decoration_rect(visible_hwnd, strip_rect) else {
                        continue;
                    };
                    let (tabs, active_idx) = self.column_tabs(ws, col, visible_tab, |w| {
                        tab_icon_with_scope(
                            &mut icon_cache,
                            scoped_icons.as_mut(),
                            w,
                            refresh_icons,
                            leopardwm_platform_win32::get_window_icon,
                        )
                    });
                    let tabs = tabs.into_iter().map(|(_, label)| label).collect();
                    desired.insert(
                        (monitor, ws_idx, row_idx, col_idx),
                        StripShow {
                            rect,
                            tabs,
                            active_idx,
                            scale,
                            target_hwnd: visible_hwnd,
                        },
                    );
                }
            }
        }

        self.tab_icon_cache = icon_cache;
        self.refresh_icon_observations = scoped_icons;

        // Dropping an undesired overlay tears down its thread, HWNDs, and tooltip.
        self.tab_strip_overlays
            .retain(|key, _| desired.contains_key(key));

        for (key, show) in desired {
            let (monitor, ws_idx, row_idx, col_idx) = key;
            if !self.tab_strip_overlays.contains_key(&key) {
                let Some(tx) = self.tab_strip_action_tx.clone() else {
                    continue;
                };
                match leopardwm_platform_win32::tab_strip::TabStripOverlay::new(tx) {
                    Ok(overlay) => {
                        self.tab_strip_overlays.insert(key, overlay);
                    }
                    Err(e) => {
                        tracing::warn!("Failed to create TabStripOverlay for {:?}: {}", key, e);
                        continue;
                    }
                }
            }
            let Some(strip) = self.tab_strip_overlays.get(&key) else {
                continue;
            };
            strip.show_overlay_rect(
                show.rect,
                show.tabs,
                show.active_idx,
                colors,
                monitor,
                ws_idx,
                row_idx,
                col_idx,
                show.scale,
                close_action,
                show.target_hwnd,
            );
        }
    }

    /// The floating window that holds focus on the active workspace, if any.
    pub(crate) fn focused_floating_window(&self) -> Option<u64> {
        self.previous_focused_hwnd.filter(|&hwnd| {
            self.focused_workspace()
                .is_some_and(|ws| ws.is_floating(hwnd))
        })
    }

    pub(crate) fn restore_minimized_for_focus(&self, wid: u64) {
        if self.strip_keeps_foreground() {
            return;
        }
        restore_minimized_for_focus(wid);
    }

    /// Preserve floating focus on the active workspace instead of replacing it
    /// with the workspace's tiled focus.
    pub(crate) fn sync_foreground_window(&mut self) {
        self.sync_foreground_window_inner(None);
    }

    pub(crate) fn sync_foreground_window_for_scratchpad(&mut self, wid: u64) {
        self.sync_foreground_window_inner(Some(wid));
    }

    pub(crate) fn focus_window_or_release_foreground(
        &mut self,
        hwnd: u64,
        check_identity: bool,
        target_cloaked: Option<bool>,
    ) {
        if self.strip_keeps_foreground() {
            return;
        }
        #[cfg(test)]
        if std::env::var_os("LEOPARDWM_TEST_PLACEMENT_CHILD").is_none()
            || !is_same_process_hwnd(hwnd)
        {
            let _ = (check_identity, target_cloaked);
            return;
        }
        let marked = leopardwm_platform_win32::is_marked_placement_owner(hwnd);
        if target_cloaked == Some(true)
            || (target_cloaked.is_none()
                && marked
                && leopardwm_platform_win32::is_placement_cloaked(hwnd))
        {
            if marked {
                self.release_parked_foreground();
            }
            return;
        }
        let is_shown_scratchpad = self
            .scratchpad
            .is_some_and(|pad| pad.shown && pad.window_id == hwnd);
        let result = if check_identity || is_shown_scratchpad {
            let expected_token = self.managed_lifetime_tokens.get(&hwnd).copied();
            leopardwm_platform_win32::set_foreground_window_if_responsive_detailed(
                hwnd,
                expected_token,
            )
        } else {
            leopardwm_platform_win32::set_foreground_window_detailed(hwnd)
        };
        use leopardwm_platform_win32::ForegroundRequestOutcome as Fg;
        let summon = is_shown_scratchpad && self.previous_focused_hwnd != Some(hwnd);
        if matches!(result, Ok(Fg::TargetUnresponsive | Fg::NotFocused)) {
            self.release_parked_foreground();
        }
        self.record_foreground_result(hwnd, result, summon);
    }

    pub(crate) fn record_foreground_result(
        &mut self,
        hwnd: u64,
        result: Result<
            leopardwm_platform_win32::ForegroundRequestOutcome,
            leopardwm_platform_win32::Win32Error,
        >,
        scratchpad_summon: bool,
    ) {
        match result {
            Ok(outcome) => self.record_foreground_outcome(hwnd, outcome, scratchpad_summon),
            Err(error) => {
                self.pending_unresponsive_focus = None;
                tracing::warn!("Could not focus window {hwnd}: {error:?}");
            }
        }
    }

    pub(crate) fn record_foreground_outcome(
        &mut self,
        hwnd: u64,
        outcome: leopardwm_platform_win32::ForegroundRequestOutcome,
        scratchpad_summon: bool,
    ) {
        use leopardwm_platform_win32::ForegroundRequestOutcome as Fg;
        let (observed_foreground, probe_hwnd) = match outcome {
            Fg::TargetUnresponsive => {
                #[cfg(test)]
                let fg = self.injected_foreground_hwnd.flatten();
                #[cfg(not(test))]
                let fg = leopardwm_platform_win32::get_foreground_window();
                (fg, hwnd)
            }
            Fg::RefusedWithUnresponsiveForeground(blocker) => (Some(blocker), blocker),
            _ => {
                self.pending_unresponsive_focus = None;
                return;
            }
        };
        self.pending_unresponsive_focus = Some(PendingUnresponsiveFocus {
            window_id: hwnd,
            token: self.managed_lifetime_tokens.get(&hwnd).copied(),
            scratchpad_summon,
            observed_foreground,
            probe_hwnd,
        });
    }

    fn sync_foreground_window_inner(&mut self, responsive_only_target: Option<u64>) {
        let focused_hwnd = self.focused_floating_window().or_else(|| {
            self.focused_workspace()
                .and_then(|ws| ws.focused_visible_window())
        });
        self.pending_unresponsive_focus
            .take_if(|p| focused_hwnd != Some(p.window_id));
        #[cfg(test)]
        if !self.strip_keeps_foreground() {
            self.foreground_sync_targets.push(focused_hwnd);
        }

        if let Some(hwnd) = focused_hwnd {
            // Skip SetForegroundWindow if the target is currently cloaked
            // (off-screen-parked or ghost-animating). Calling
            // SetForegroundWindow on a cloaked HWND is undocumented
            // behavior, so avoid it entirely. Internal focus
            // state still updates so Alt+Tab / next-Focused-event correctly
            // resync once the cloak lifts.
            let target_cloaked = leopardwm_platform_win32::is_placement_cloaked(hwnd);
            self.focus_window_or_release_foreground(
                hwnd,
                responsive_only_target == Some(hwnd),
                Some(target_cloaked),
            );
            self.previous_focused_hwnd = Some(hwnd);
            self.show_border(hwnd);
            let restack_for_tab_strip = !self.tab_strip_overlays.is_empty()
                || self.focused_workspace().is_some_and(|ws| {
                    ws.find_window_location_rc(hwnd)
                        .and_then(|(row_idx, col_idx, _)| ws.column_for_row(row_idx, col_idx))
                        .is_some_and(|col| col.is_tabbed())
                });
            if restack_for_tab_strip {
                if let Some(ref frame) = self.border_frame {
                    frame.restack_above_target_sync(hwnd);
                }
            }
            self.update_tab_strip();
            let monitor = self.focused_monitor as i64;
            self.broadcast_focused_window_if_changed(monitor, Some(hwnd));
        } else {
            // The placeholder can now belong to an empty workspace instead.
            self.overview_focus_pending = false;
            self.release_parked_foreground_for_empty_selection();
            // No focused window on the active workspace — clear stale state
            // so border/focus don't target a window that's no longer here.
            self.previous_focused_hwnd = None;
            self.hide_border();
            self.update_tab_strip();
            debug!("sync_foreground_window: no focused visible window");
            let monitor = self.focused_monitor as i64;
            self.broadcast_focused_window_if_changed(monitor, None);
        }
    }

    #[cfg(test)]
    pub(crate) fn sync_foreground_after_animation_landing(&mut self) {
        self.sync_foreground_after_animation_landing_with_suppression(
            self.pending_suppress_landing_focus_resync,
        );
    }

    /// Keep captured landing-focus suppression only while recovery is still
    /// pending. Successful recovery clears that flag before this runs; a paused
    /// no-op apply does not. Non-recovery suppression still consumes even if
    /// this landing's apply failed, so a later ordinary landing can resync.
    pub(crate) fn finish_animation_landing_focus_resync(&mut self, captured_suppress: bool) {
        if captured_suppress && self.pending_idle_layout_reapply {
            return;
        }
        self.sync_foreground_after_animation_landing_with_suppression(captured_suppress);
    }

    pub(crate) fn sync_foreground_after_animation_landing_with_suppression(
        &mut self,
        suppress: bool,
    ) {
        self.pending_suppress_landing_focus_resync = false;
        let sync = self.landing_will_sync_focus(suppress);
        if self.overview_focus_pending {
            self.finish_overview_focus(sync);
        } else if sync {
            self.sync_foreground_window();
        }
    }

    pub(crate) fn foreground_placeholder(
        &self,
    ) -> Option<&leopardwm_platform_win32::focus_placeholder::FocusPlaceholder> {
        let placeholder = self.focus_placeholder.as_ref()?;
        #[cfg(test)]
        let foreground = self.injected_foreground_hwnd.flatten();
        #[cfg(not(test))]
        let foreground = leopardwm_platform_win32::get_foreground_window();
        (foreground == Some(placeholder.window_id())).then_some(placeholder)
    }

    // Overview already synced logical focus. Only the native transfer was
    // deferred, and a newer foreground can win before its WinEvent arrives.
    pub(crate) fn finish_overview_focus(&mut self, activate: bool) {
        if !std::mem::take(&mut self.overview_focus_pending) {
            return;
        }
        let Some(placeholder) = self.foreground_placeholder() else {
            return;
        };
        let target = self.previous_focused_hwnd.filter(|&id| {
            activate
                && self
                    .focused_workspace()
                    .and_then(|ws| ws.focused_visible_window())
                    == Some(id)
        });
        // Exercise cancellation on our own placeholder, never activate a test HWND.
        if !cfg!(test) || target.is_none() {
            placeholder.finish_reveal(target);
        }
        #[cfg(test)]
        self.foreground_sync_targets.push(target);
    }

    pub(crate) fn landing_will_sync_focus(&self, suppress: bool) -> bool {
        !self
            .drag_state
            .as_ref()
            .is_some_and(|drag| drag.removed_from_source)
            && should_sync_foreground_on_animation_landing(self.paused, suppress)
    }
}

/// GDI COLORREF stores RGB bytes in BGR order.
pub(crate) fn hex_rgb_to_bgr(hex: &str) -> Option<u32> {
    let stripped = hex.strip_prefix('#').unwrap_or(hex);
    if stripped.len() != 6 {
        return None;
    }
    let color = u32::from_str_radix(stripped, 16).ok()?;
    let r = (color >> 16) & 0xFF;
    let g = (color >> 8) & 0xFF;
    let b = color & 0xFF;
    Some((b << 16) | (g << 8) | r)
}

#[cfg(test)]
mod tab_icon_tests {
    use super::tab_icon;

    #[test]
    fn animation_icons_reuse_cached_results_and_refresh_updates_them() {
        let mut cache = std::collections::HashMap::new();
        let calls = std::cell::Cell::new(0);
        let query = |_| {
            calls.set(calls.get() + 1);
            Some(calls.get())
        };
        assert_eq!(tab_icon(&mut cache, 10, false, query), Some(1));
        assert_eq!(tab_icon(&mut cache, 10, false, query), Some(1));
        assert_eq!(calls.get(), 1);
        assert_eq!(tab_icon(&mut cache, 10, true, query), Some(2));
        assert_eq!(tab_icon(&mut cache, 10, false, query), Some(2));
        assert_eq!(tab_icon(&mut cache, 20, false, |_| None), None);
        assert_eq!(
            tab_icon(&mut cache, 20, false, |_| panic!(
                "cached missing icon was queried"
            )),
            None
        );
        assert_eq!(tab_icon(&mut cache, 10, true, |_| None), None);
        assert_eq!(
            tab_icon(&mut cache, 10, false, |_| panic!(
                "refreshed missing icon was queried"
            )),
            None
        );
    }
}
