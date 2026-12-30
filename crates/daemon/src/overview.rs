//! Build overview geometry without constructing the overlay window. Overlay
//! creation is lazy and requires an event sender; headless tests omit it.

use crate::config::OverviewLayout;
use crate::overview_strip::Overlay;
use crate::state::AppState;
use leopardwm_core_layout::{Rect, Visibility, Workspace};
use leopardwm_platform_win32::overview::{
    OverviewCard, OverviewDirection, OverviewModel, OverviewRow, DEFAULT_ACCENT_BGR,
    PANEL_INNER_PAD, SELECT_PAD, VIEWPORT_RING_PAD,
};
use tracing::{info, warn};

const LABEL_STRIP_H: i32 = 24;
const OUTER_MARGIN_FRAC: f64 = 0.04;
const ROW_GAP_FRAC: f64 = 0.02;
/// Padding between a row panel's edge and the viewport ring (the
/// renderer folds the same value into the panel's corner radius).
const ROW_INNER_PAD: i32 = PANEL_INNER_PAD;
/// Body inset from the panel edge (and label strip) to the miniaturized
/// strip content: panel padding plus the viewport-ring breathing room, so
/// the ring (drawn VIEWPORT_RING_PAD outside the viewport region) never
/// clips the panel or overlaps the label strip.
const BODY_INSET: i32 = ROW_INNER_PAD + VIEWPORT_RING_PAD;

/// MAXIMUM geometry for one overview row, all in overlay client
/// coordinates. The final panel/label-strip rects wrap the actual scaled
/// strip content (horizontally centered), so these are upper bounds on width.
struct OverviewRowGeometry {
    panel: Rect,
    label_strip: Rect,
    strip: Rect,
}

fn layout_overview_rows(w: i32, h: i32, n: usize) -> Vec<OverviewRowGeometry> {
    let n_i = n as i32;
    if n_i <= 0 || w <= 0 || h <= 0 {
        return Vec::new();
    }
    // The active-panel accent ring is drawn SELECT_PAD px outside its
    // panel: keep margins and the row gap large enough that the ring
    // never clips the overlay bounds or a neighboring row.
    let margin_x = ((f64::from(w) * OUTER_MARGIN_FRAC).round() as i32).max(SELECT_PAD + 2);
    let margin_y = ((f64::from(h) * OUTER_MARGIN_FRAC).round() as i32).max(SELECT_PAD + 2);
    let gap = ((f64::from(h) * ROW_GAP_FRAC).round() as i32).max(2 * SELECT_PAD + 2);
    let avail_h = h - 2 * margin_y - gap * (n_i - 1);
    let row_h = (avail_h / n_i).min(h / 3).max(1);
    let total_h = row_h * n_i + gap * (n_i - 1);
    let top = margin_y + ((h - 2 * margin_y) - total_h).max(0) / 2;
    let panel_w = (w - 2 * margin_x).max(1);
    let label_h = LABEL_STRIP_H.min(row_h);
    (0..n_i)
        .map(|i| {
            let y = top + i * (row_h + gap);
            OverviewRowGeometry {
                panel: Rect::new(margin_x, y, panel_w, row_h),
                label_strip: Rect::new(margin_x, y, panel_w, label_h),
                strip: Rect::new(
                    margin_x + BODY_INSET,
                    y + label_h + BODY_INSET,
                    (panel_w - 2 * BODY_INSET).max(1),
                    (row_h - label_h - 2 * BODY_INSET).max(1),
                ),
            }
        })
        .collect()
}

/// Gap carved symmetrically off each scaled card so neighbors don't touch.
const CARD_INSET: i32 = 2;

/// Share one scale and offset across all cards to preserve relative geometry
/// apart from pixel rounding; do not fit cards independently.
struct StripTransform {
    scale: f64,
    min_x: i32,
    min_y: i32,
    offset_x: i32,
    offset_y: i32,
}

impl StripTransform {
    fn fit(content: &Rect, strip: &Rect) -> Self {
        let content_w = f64::from(content.width.max(1));
        let content_h = f64::from(content.height.max(1));
        let scale = (f64::from(strip.height) / content_h).min(f64::from(strip.width) / content_w);
        StripTransform {
            scale,
            min_x: content.x,
            min_y: content.y,
            offset_x: strip.x,
            offset_y: strip.y
                + ((f64::from(strip.height) - content_h * scale) / 2.0).round() as i32,
        }
    }

    fn scaled_width(&self, content: &Rect) -> i32 {
        (f64::from(content.width.max(1)) * self.scale)
            .round()
            .max(1.0) as i32
    }

    fn apply(&self, r: &Rect) -> Rect {
        Rect::new(
            self.offset_x + (f64::from(r.x - self.min_x) * self.scale).round() as i32,
            self.offset_y + (f64::from(r.y - self.min_y) * self.scale).round() as i32,
            (f64::from(r.width) * self.scale).round().max(1.0) as i32,
            (f64::from(r.height) * self.scale).round().max(1.0) as i32,
        )
    }
}

/// Caller must supply at least one rect.
fn bounding_box(rects: impl Iterator<Item = Rect>) -> Rect {
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for r in rects {
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.width);
        max_y = max_y.max(r.y + r.height);
    }
    Rect::new(min_x, min_y, (max_x - min_x).max(1), (max_y - min_y).max(1))
}

fn inset_card(r: &Rect) -> Rect {
    let ix = CARD_INSET.min((r.width - 1) / 2).max(0);
    let iy = CARD_INSET.min((r.height - 1) / 2).max(0);
    Rect::new(r.x + ix, r.y + iy, r.width - 2 * ix, r.height - 2 * iy)
}

pub(crate) fn overview_direction(command: &leopardwm_ipc::IpcCommand) -> Option<OverviewDirection> {
    use leopardwm_ipc::IpcCommand;

    match command {
        IpcCommand::FocusLeft => Some(OverviewDirection::Left),
        IpcCommand::FocusRight => Some(OverviewDirection::Right),
        IpcCommand::FocusUp => Some(OverviewDirection::Up),
        IpcCommand::FocusDown => Some(OverviewDirection::Down),
        _ => None,
    }
}

impl AppState {
    /// A move whose key binding a reload has since replaced (`binding_current`
    /// false) transfers nothing but still completes, so the overlay stops
    /// waiting on it and replays the keys it deferred behind the move.
    pub(crate) fn move_overview_window(
        &mut self,
        wid: u64,
        forward: bool,
        generation: u32,
        binding_current: bool,
    ) -> leopardwm_ipc::IpcResponse {
        if !leopardwm_platform_win32::overview::is_input_session_current(generation) {
            return leopardwm_ipc::IpcResponse::Ok;
        }
        let response = self.transfer_overview_window(wid, forward, binding_current);
        if self.overview_open
            && leopardwm_platform_win32::overview::is_input_session_current(generation)
        {
            let target_monitor = if self.config.overview.all_monitors {
                let Some((monitor, _)) = self.find_window_workspace(wid) else {
                    if let Some(Overlay::Grid(overlay)) = &self.overview_overlay {
                        overlay.cancel_window_move(generation);
                    }
                    // Refresh each overlay from its own monitor after the card
                    // disappears, including when a monitor loses its last card.
                    self.refresh_overview_model();
                    return response;
                };
                monitor
            } else {
                self.focused_monitor
            };
            match self.build_overview_model_for_monitor(target_monitor, Some(wid)) {
                Some((_, model)) => {
                    if let Some(Overlay::Grid(overlay)) = &self.overview_overlay {
                        overlay.complete_window_move(model, wid, generation);
                    }
                }
                None if leopardwm_platform_win32::overview::is_input_session_current(
                    generation,
                ) =>
                {
                    if self.config.overview.all_monitors {
                        self.refresh_overview_model();
                    } else {
                        self.hide_overview();
                    }
                }
                None => {}
            }
        }
        response
    }

    pub(crate) fn transfer_overview_window(
        &mut self,
        wid: u64,
        forward: bool,
        binding_current: bool,
    ) -> leopardwm_ipc::IpcResponse {
        use leopardwm_ipc::IpcResponse;

        if !binding_current || !self.overview_open || self.sticky_windows.contains(&wid) {
            return IpcResponse::Ok;
        }
        let Some((monitor, source)) = self.find_window_workspace(wid) else {
            return IpcResponse::Ok;
        };
        if (self.open_strip.is_some() || !self.config.overview.all_monitors)
            && monitor != self.focused_monitor
        {
            return IpcResponse::Ok;
        }
        #[cfg(not(test))]
        if !leopardwm_platform_win32::is_window_valid(wid) {
            return IpcResponse::Ok;
        }
        let destination = if forward {
            source.checked_add(1).filter(|&idx| idx < 9)
        } else {
            source.checked_sub(1)
        };
        let Some(destination) = destination else {
            return IpcResponse::Ok;
        };
        self.move_window_to_workspace(monitor, source, wid, (destination + 1) as u8, false)
    }

    // Rows exclude empty and fully minimized workspaces.
    pub(crate) fn build_overview_model(&mut self) -> Option<(Rect, OverviewModel)> {
        let selection = match &self.overview_overlay {
            Some(Overlay::Grid(overlay)) => overlay.selected_window_id(),
            _ => None,
        };
        self.build_overview_model_with_selection(selection)
    }

    /// Focused window of the focused monitor's active workspace, floating
    /// focus first.
    pub(crate) fn overview_focused_window(&self) -> Option<u64> {
        self.focused_floating_window()
            .or_else(|| self.focused_workspace()?.focused_window())
    }

    fn build_overview_model_with_selection(
        &mut self,
        selection: Option<u64>,
    ) -> Option<(Rect, OverviewModel)> {
        self.build_overview_model_for_monitor(self.focused_monitor, selection)
    }

    /// Build overview models for every connected monitor that has at least one
    /// non-empty, non-minimized workspace.
    pub(crate) fn build_overview_models_for_all_monitors(
        &mut self,
    ) -> Vec<(leopardwm_platform_win32::MonitorId, Rect, OverviewModel)> {
        let mut monitor_ids: Vec<_> = self.monitors.keys().copied().collect();
        monitor_ids.sort_unstable();
        let mut out = Vec::with_capacity(monitor_ids.len());
        for monitor in monitor_ids {
            let selection = match &self.overview_overlay {
                Some(Overlay::Grid(overlay)) => overlay.selected_window_id_for(monitor),
                _ => None,
            };
            if let Some((rect, model)) = self.build_overview_model_for_monitor(monitor, selection) {
                out.push((monitor, rect, model));
            }
        }
        out
    }

    pub(crate) fn build_overview_model_for_monitor(
        &mut self,
        monitor: leopardwm_platform_win32::MonitorId,
        selection: Option<u64>,
    ) -> Option<(Rect, OverviewModel)> {
        let work_area = self.monitors.get(&monitor)?.work_area;
        let ws_vec = self.workspaces.get(&monitor)?;
        let active_idx = self.active_workspace_idx(monitor);

        let focused_wid = if monitor == self.focused_monitor {
            self.overview_focused_window()
        } else {
            ws_vec.get(active_idx).and_then(|ws| ws.focused_window())
        };

        // Only windows that yield cards count: a workspace whose every
        // window is minimized would render an empty ghost row. The same
        // pass collects only the card-yielding window ids (skipping hidden
        // inactive tabs and non-fullscreen tiled windows behind fullscreen)
        // for the icon prefetch below.
        let mut non_empty: Vec<usize> = Vec::new();
        let mut icon_wids: Vec<u64> = Vec::new();
        for (i, ws) in ws_vec.iter().enumerate() {
            let ids = ws.all_window_ids();
            if !ids.iter().any(|&wid| !ws.is_minimized(wid)) {
                continue;
            }
            non_empty.push(i);
            let selected_wid = match selection {
                Some(wid) => ws.contains_window(wid).then_some(wid),
                None if i == active_idx => focused_wid,
                None => None,
            };
            let fullscreen = ws
                .fullscreen_window_id()
                .filter(|&wid| ws.contains_window(wid) && !ws.is_minimized(wid))
                .filter(|&wid| {
                    selected_wid.is_none_or(|selected| selected == wid || ws.is_floating(selected))
                });
            if let Some(fs_wid) = fullscreen {
                icon_wids.push(fs_wid);
            } else {
                for row in ws.rows() {
                    for col in row.columns() {
                        if col.is_tabbed() {
                            if let Some(wid) = col
                                .effective_visible_tab(|w| ws.is_minimized(w))
                                .and_then(|tab| col.get(tab))
                                .filter(|&w| w != crate::state::DRAG_PLACEHOLDER_HWND)
                            {
                                icon_wids.push(wid);
                            }
                        } else {
                            for &wid in col.windows() {
                                if wid != crate::state::DRAG_PLACEHOLDER_HWND
                                    && !ws.is_minimized(wid)
                                {
                                    icon_wids.push(wid);
                                }
                            }
                        }
                    }
                }
            }
            for float in ws.floating_windows() {
                if !ws.is_minimized(float.id) && Some(float.id) != fullscreen {
                    icon_wids.push(float.id);
                }
            }
        }
        if non_empty.is_empty() {
            return None;
        }
        // Fill the icon cache before the row loop re-borrows the workspaces.
        self.fill_overview_icon_cache(icon_wids);
        self.prepare_strip_auto_widths(monitor);
        let ws_vec = self.workspaces.get(&monitor)?;

        let geoms = layout_overview_rows(work_area.width, work_area.height, non_empty.len());
        let accent_width = self.config.appearance.active_border_width.max(1);

        let mut rows = Vec::with_capacity(non_empty.len());
        for (slot, &ws_idx) in non_empty.iter().enumerate() {
            let ws = &ws_vec[ws_idx];
            let geom = &geoms[slot];
            let is_active = ws_idx == active_idx;
            let selected_wid = match selection {
                Some(wid) => ws.contains_window(wid).then_some(wid),
                None if is_active => focused_wid,
                None => None,
            };
            // Vertical symmetry: the 1px panel frame is stroked INSIDE
            // the panel's bottom edge (the active accent ring sits
            // OUTSIDE) while the top boundary is the label band's
            // unstroked bottom edge — trim the strip by the frame width
            // so the ring clears both by the same ROW_INNER_PAD.
            let strip = Rect::new(
                geom.strip.x,
                geom.strip.y,
                geom.strip.width,
                (geom.strip.height - 1).max(1),
            );
            let (mut cards, mut viewport, content_w) =
                self.overview_cards_for(ws, work_area, strip, selected_wid, is_active);
            if selection.is_none() && is_active && !cards.iter().any(|c| c.selected) {
                if let Some(first) = cards.first_mut() {
                    first.selected = true;
                }
            }
            let label = self.config.workspaces.label_for(ws_idx);
            let panel_w = match content_w {
                Some(cw) => (cw + 2 * BODY_INSET).min(geom.panel.width),
                None => geom.panel.width, // no visible content: keep full width
            };
            let shift = (geom.panel.width - panel_w) / 2;
            let panel = Rect::new(
                geom.panel.x + shift,
                geom.panel.y,
                panel_w,
                geom.panel.height,
            );
            for card in &mut cards {
                card.rect.x += shift;
            }
            viewport.x += shift;
            let label_strip = Rect::new(panel.x, panel.y, panel_w, geom.label_strip.height);
            rows.push(OverviewRow {
                workspace_index: ws_idx,
                label,
                is_active,
                panel,
                label_strip,
                viewport,
                cards,
            });
        }

        let model = OverviewModel {
            backdrop: Rect::new(0, 0, work_area.width, work_area.height),
            background_opacity: self.config.overview.background_opacity,
            accent_bgr: self.border_color_bgr().unwrap_or(DEFAULT_ACCENT_BGR),
            // Raw config width (not DPI-scaled): the overlay is already
            // sized in the monitor's pixel space.
            accent_width,
            anim_ms: self.overview_anim_ms(),
            easing: self.config.animation.easing,
            rows,
        };
        Some((work_area, model))
    }

    pub(crate) fn request_overview_snapshot(&self, wid: u64) {
        if let Some(&lifetime) = self.managed_lifetime_tokens.get(&wid) {
            let _ = leopardwm_platform_win32::snapshot::snapshot_capture(wid, lifetime);
        }
    }

    /// Request snapshots of active-workspace windows on the overview monitor(s).
    /// No-op unless `[overview] render = "snapshot"`.
    pub(crate) fn capture_overview_snapshots(&self) {
        if self.config.overview.render != crate::config::OverviewRender::Snapshot {
            return;
        }
        let monitors: Vec<_> = if self.config.overview.all_monitors {
            self.monitors.keys().copied().collect()
        } else {
            vec![self.focused_monitor]
        };
        for monitor in monitors {
            let idx = self.active_workspace_idx(monitor);
            let Some(ws) = self.workspaces.get(&monitor).and_then(|v| v.get(idx)) else {
                continue;
            };
            for wid in ws.all_window_ids() {
                if !ws.is_minimized(wid) {
                    self.request_overview_snapshot(wid);
                }
            }
        }
    }

    pub(crate) fn overview_anim_ms(&self) -> u32 {
        if self.reduce_motion {
            return 0;
        }
        u32::try_from(self.config.animation.overview_duration_ms).unwrap_or(0)
    }

    // Include scrolled-out columns and packed floats in one uniform transform.
    // Return content width for panel wrap.
    fn overview_cards_for(
        &self,
        ws: &Workspace,
        work_area: Rect,
        strip: Rect,
        selected_wid: Option<u64>,
        is_active: bool,
    ) -> (Vec<OverviewCard>, Rect, Option<i32>) {
        let full_w = ws
            .total_width(work_area.width)
            .saturating_add(work_area.width)
            .max(1);
        let virtual_viewport = Rect::new(0, 0, full_w, work_area.height);
        let scroll = ws.scroll_offset().round() as i32;
        let viewport_region = Rect::new(scroll, 0, work_area.width, work_area.height);

        let fullscreen = ws
            .fullscreen_window_id()
            .filter(|&wid| ws.contains_window(wid) && !ws.is_minimized(wid))
            .filter(|&wid| {
                selected_wid.is_none_or(|selected| selected == wid || ws.is_floating(selected))
            });
        let sources: Vec<(u64, Rect, Option<usize>)> = if let Some(fs_wid) = fullscreen {
            vec![(fs_wid, viewport_region, None)]
        } else {
            ws.placements_for_full_strip(virtual_viewport, work_area.width)
                .into_iter()
                .filter(|p| {
                    p.visibility == Visibility::Visible
                        && p.window_id != crate::state::DRAG_PLACEHOLDER_HWND
                        && p.column_index != usize::MAX // floats handled below
                })
                .map(|p| {
                    let row_scroll = ws.scroll_offset_for_row(p.row_index).round() as i32;
                    let rect = Rect::new(
                        p.rect.x - row_scroll + scroll,
                        p.rect.y,
                        p.rect.width,
                        p.rect.height,
                    );
                    let tab_count = ws
                        .rows()
                        .get(p.row_index)
                        .and_then(|r| r.column(p.column_index))
                        .filter(|c| c.is_tabbed() && c.len() > 1)
                        .map(leopardwm_core_layout::Column::len);
                    (p.window_id, rect, tab_count)
                })
                .collect()
        };
        let mut floats: Vec<_> = ws
            .floating_windows()
            .iter()
            .filter(|f| !ws.is_minimized(f.id) && Some(f.id) != fullscreen)
            .collect();
        floats.sort_by_key(|f| (f.rect.x, f.rect.y, f.id));
        if sources.is_empty() && floats.is_empty() {
            return (Vec::new(), Rect::new(strip.x, strip.y, 0, 0), None);
        }

        // Cards entirely outside the viewport must not sit flush against
        // (and cover) the viewport ring: shift them away by a boundary
        // gap — ring pad + ring stroke + 4px, in scaled pixels, applied
        // post-transform. The fit reserves that width up front (and the
        // returned content width includes it) so nothing clips and the
        // panel wrap grows to match.
        // The viewport ring (and its boundary gap) only belongs to the
        // ACTIVE workspace's row; inactive rows show the plain strip.
        let boundary_gap = if is_active {
            VIEWPORT_RING_PAD + self.config.appearance.active_border_width.max(1) as i32 + 4
        } else {
            0
        };
        let vp_right = viewport_region.x + viewport_region.width;
        // In/out classification in RAW strip space, against the viewport
        // region's CONTENT edges: the outer gaps are dead zones (the
        // engine cloaks a column whose strip-x reaches the padded edge),
        // so a card whose left edge sits at/after `vp_right - outer_right`
        // is out of view even though it nominally overlaps the viewport
        // rect. EDGE_EPSILON absorbs the scroll-offset rounding.
        const EDGE_EPSILON: i32 = 1;
        let (outer_left, outer_right, _, _) = ws.outer_gaps();
        let vis_left = viewport_region.x + outer_left.max(0);
        let vis_right = vp_right - outer_right.max(0);
        let out_dir = |r: &Rect| -> i32 {
            if r.x + r.width <= vis_left + EDGE_EPSILON {
                -1
            } else if r.x >= vis_right - EDGE_EPSILON {
                1
            } else {
                0
            }
        };
        let has_left = is_active && sources.iter().any(|(_, r, _)| out_dir(r) < 0);
        let has_right = is_active && sources.iter().any(|(_, r, _)| out_dir(r) > 0);
        // When everything fits the viewport the ring conveys nothing:
        // omit it (and its reserve) so the panel hugs the cards instead
        // of carrying phantom viewport width at the workspace edge.
        let any_out = has_left || has_right;
        let tiled_content = (!sources.is_empty()).then(|| {
            bounding_box(
                sources
                    .iter()
                    .map(|(_, r, _)| *r)
                    .chain(any_out.then_some(viewport_region)),
            )
        });
        let boundary_reserve = boundary_gap * (i32::from(has_left) + i32::from(has_right));
        let has_group_gap = !floats.is_empty() && tiled_content.is_some();
        let gap_units = floats.len().saturating_sub(1) as i32 + 3 * i32::from(has_group_gap);
        let mut float_gap =
            VIEWPORT_RING_PAD + self.config.appearance.active_border_width.max(1) as i32 + 4;
        if gap_units > 0 {
            float_gap = float_gap.min((strip.width - boundary_reserve - 1).max(0) / gap_units);
        }
        let group_gap = 3 * float_gap * i32::from(has_group_gap);
        let packed_gaps = floats.len().saturating_sub(1) as i32 * float_gap;
        let reserve = boundary_reserve + group_gap + packed_gaps;

        // DWM thumbnails cover painted cards, so floats must not overlap tiles.
        let floats: Vec<_> = floats
            .into_iter()
            .map(|f| {
                let width = f.rect.width.max(1);
                let height = f.rect.height.max(1);
                let scale = 1.0_f64
                    .min(f64::from(work_area.width.max(1)) / f64::from(width))
                    .min(f64::from(work_area.height.max(1)) / f64::from(height));
                (
                    f,
                    (f64::from(width) * scale).round().max(1.0) as i32,
                    (f64::from(height) * scale).round().max(1.0) as i32,
                )
            })
            .collect();
        let group_width: i32 = floats.iter().map(|(_, width, _)| width).sum();
        let mut x = tiled_content.map_or(0, |r| r.x) - group_width;
        let packed_floats: Vec<_> = floats
            .into_iter()
            .map(|(f, width, height)| {
                let real = Rect::new(
                    f.rect.x - work_area.x + scroll,
                    f.rect.y - work_area.y,
                    f.rect.width,
                    f.rect.height,
                );
                let y = real.y.clamp(0, (work_area.height - height).max(0));
                let packed = Rect::new(x, y, width, height);
                x += width;
                (f.id, real, packed)
            })
            .collect();
        let mut content = bounding_box(
            tiled_content
                .into_iter()
                .chain(packed_floats.iter().map(|(_, _, packed)| *packed)),
        );
        if !packed_floats.is_empty() {
            let bottom = (content.y + content.height).max(work_area.height);
            content.y = content.y.min(0);
            content.height = bottom - content.y;
        }
        let fit_strip = Rect::new(
            strip.x,
            strip.y,
            (strip.width - reserve).max(1),
            strip.height,
        );
        let mut xform = StripTransform::fit(&content, &fit_strip);
        if has_left {
            xform.offset_x += boundary_gap;
        }

        // Live previews unless config says placeholder/snapshot. A window
        // already ghost-animating holds a DWM thumbnail registration; a
        // second registration of the same source breaks on some builds, so
        // those cards stay placeholders until the ghost handle is gone.
        let live_previews = self.config.overview.render == crate::config::OverviewRender::Live;
        let snapshots = self.config.overview.render == crate::config::OverviewRender::Snapshot;
        let cards = sources
            .into_iter()
            .map(|(wid, r, tab_count)| (wid, r, r, tab_count, None))
            .chain(
                packed_floats
                    .into_iter()
                    .enumerate()
                    .map(|(index, (wid, real, packed))| (wid, real, packed, None, Some(index))),
            )
            .map(|(wid, r, display, tab_count, float_index)| {
                let mut rect = xform.apply(&display);
                if let Some(index) = float_index {
                    rect.x += index as i32 * float_gap - i32::from(has_left) * boundary_gap;
                } else {
                    rect.x += group_gap + packed_gaps + out_dir(&r) * boundary_gap;
                }
                // The window's real placement in overlay client coords:
                // strip space minus the scroll (the strip places the
                // viewport region at x = scroll; the overlay origin is
                // the work-area origin). Filled for EVERY row — the
                // close animation may zoom toward any workspace's
                // would-be placements, not just the active one.
                let from_rect = Rect::new(r.x - scroll, r.y, r.width, r.height);
                OverviewCard {
                    window_id: wid,
                    title: self
                        .lookup_window_info(wid)
                        .map(|i| i.title)
                        .unwrap_or_default(),
                    icon: self
                        .overview_icon_cache
                        .get(&wid)
                        .copied()
                        .unwrap_or_else(|| leopardwm_platform_win32::get_window_icon(wid)),
                    rect: inset_card(&rect),
                    from_rect: Some(from_rect),
                    tab_count,
                    selected: Some(wid) == selected_wid,
                    live: live_previews && !self.ghost_handles.contains_key(&wid),
                    snapshot: snapshots,
                }
            })
            .collect();
        // The marker is hidden for fullscreen rows (it would coincide
        // with the single card) and when nothing is scrolled out of view
        // (everything visible: "you are here" conveys nothing). Otherwise
        // it is the ring rect: the scaled viewport region inflated by the
        // ring pad so the stroke sits with breathing room around the
        // in-viewport cards.
        let marker = if fullscreen.is_some() || !any_out {
            Rect::new(strip.x, strip.y, 0, 0)
        } else {
            let v = xform.apply(&viewport_region);
            Rect::new(
                v.x + group_gap + packed_gaps - VIEWPORT_RING_PAD,
                v.y - VIEWPORT_RING_PAD,
                v.width + 2 * VIEWPORT_RING_PAD,
                v.height + 2 * VIEWPORT_RING_PAD,
            )
        };
        (cards, marker, Some(xform.scaled_width(&content) + reserve))
    }

    pub(crate) fn toggle_overview(&mut self) {
        if self.overview_open {
            self.hide_overview_animated(None);
        } else {
            self.show_overview();
        }
    }

    // Without an event sender, record visibility intent without creating a window.
    pub(crate) fn show_overview(&mut self) {
        // No ghost animation should keep playing beneath the overlay.
        // Aborting BEFORE the model build also clears `ghost_handles`, so
        // those windows get live preview cards instead of placeholders.
        self.abort_active_ghost_transition();
        // Cancel any active modifier drag BEFORE building models so a detached
        // source returns to its workspace and an ordinary moved tile snaps back.
        // Unrelated native OS drags are left untouched.
        self.cancel_modifier_drag_for_overview();
        let layout = self.overview_layout();
        if layout == OverviewLayout::Grid {
            // Request a best-effort refresh while active windows are still on screen.
            self.capture_overview_snapshots();
            if self.config.overview.all_monitors {
                let entries = self.build_overview_models_for_all_monitors();
                if entries.is_empty() {
                    info!("Overview not shown: no non-empty workspaces on any monitor");
                    return;
                }
                if !self.ensure_overview_overlay(layout) {
                    return;
                }
                // Floats come down before the overlay is shown, so none covers its first frame.
                self.overview_open = true;
                self.reconcile_floating_topmost(false);
                let focused_monitor = self.focused_monitor;
                if let Some(Overlay::Grid(overlay)) = &self.overview_overlay {
                    overlay.show_all(entries, focused_monitor);
                }
                return;
            }
        }
        let Some((overlay_rect, model)) = self.build_overlay_model(layout) else {
            info!("Overview not shown: no non-empty workspaces on the focused monitor");
            return;
        };
        if !self.ensure_overview_overlay(layout) {
            return;
        }
        // Floats come down before the overlay is shown, so none covers its first frame.
        self.overview_open = true;
        self.begin_strip(overlay_rect, &model);
        self.reconcile_floating_topmost(false);
        if let Some(overlay) = &self.overview_overlay {
            overlay.show(overlay_rect, model);
        }
        self.settle_desktop_under_strip();
    }

    fn cancel_modifier_drag_for_overview(&mut self) {
        leopardwm_platform_win32::cancel_active_modifier_drag();
        if self.active_drag_is_modifier {
            if let Some(hwnd) = self.drag_state.as_ref().map(|d| d.hwnd) {
                self.cancel_modifier_drag(hwnd);
            }
        }
    }

    fn ensure_overview_overlay(&mut self, layout: OverviewLayout) -> bool {
        // Tear down an overlay of the other layout before creating its replacement.
        self.overview_overlay
            .take_if(|overlay| overlay.layout() != layout);
        if self.overview_overlay.is_none() {
            if let Some(tx) = self.overview_event_tx.clone() {
                match Overlay::new(layout, tx) {
                    Ok(overlay) => self.overview_overlay = Some(overlay),
                    Err(e) => {
                        // Don't mark the overview open: refresh loops must
                        // never run against a missing overlay.
                        warn!("Failed to create overview overlay: {}", e);
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Hide the overview overlay instantly. When it actually closes an
    /// open overview, hand the OS foreground (held by the overlay) back
    /// to the workspace's focused window.
    ///
    /// Idempotent against the overlay's self-hide: an overlay-initiated
    /// close (Esc/backdrop/focus loss) plays its zoom-out and hides the
    /// window BEFORE sending `Dismissed`; `overlay.hide()` is then a
    /// no-op and only the daemon bookkeeping (open flag, foreground
    /// sync) runs here.
    pub(crate) fn hide_overview(&mut self) {
        if self.close_strip(false) {
            return;
        }
        let was_open = self.overview_open;
        if let Some(overlay) = &self.overview_overlay {
            overlay.hide();
        }
        self.overview_open = false;
        if was_open {
            self.sync_foreground_window();
        }
    }

    // Do not wait for the overlay's timer-thread zoom-out: the workspace switch
    // composes underneath it while the daemon proceeds with activation.
    // None closes toward the active workspace.
    pub(crate) fn hide_overview_animated(&mut self, target_workspace: Option<usize>) {
        self.hide_overview_animated_for(None, target_workspace);
    }

    pub(crate) fn hide_overview_animated_for(
        &mut self,
        target_monitor: Option<leopardwm_platform_win32::MonitorId>,
        target_workspace: Option<usize>,
    ) {
        if self.close_strip(true) {
            return;
        }
        let was_open = self.overview_open;
        if let Some(overlay) = &self.overview_overlay {
            overlay.hide_animated_for(target_monitor, target_workspace);
        }
        self.overview_open = false;
        if was_open {
            self.sync_foreground_window();
        }
    }

    /// A `get_window_icon` miss costs up to three 50ms `SendMessageTimeoutW`
    /// probes against a hung app, so rebuilds (one per window event while the
    /// overview is open) must not probe every window again. Reuse an
    /// observation only when it came from the current synchronous refresh scope.
    pub(crate) fn fill_overview_icon_cache(&mut self, wids: Vec<u64>) {
        for wid in wids {
            if self.overview_icon_cache.contains_key(&wid) {
                continue;
            }
            let icon = if let Some(scoped) = self.refresh_icon_observations.as_mut() {
                *scoped
                    .entry(wid)
                    .or_insert_with(|| leopardwm_platform_win32::get_window_icon(wid))
            } else {
                leopardwm_platform_win32::get_window_icon(wid)
            };
            self.overview_icon_cache.insert(wid, icon);
        }
    }

    pub(crate) fn activate_overview_window(&mut self, wid: u64) {
        self.with_icon_refresh_scope(|state| state.activate_overview_window_inner(wid));
    }

    fn activate_overview_window_inner(&mut self, wid: u64) {
        let Some((monitor, ws_idx)) = self.find_window_workspace(wid) else {
            self.hide_overview_animated(None);
            tracing::debug!("Overview activate: window {} no longer managed", wid);
            return;
        };
        let switching = ws_idx != self.active_workspace_idx(monitor);
        // The strip closes only once the selection is in place.
        let strip_open = self.open_strip.is_some();
        if switching && !strip_open {
            // The switch samples the outgoing foreground to remember floating focus.
            self.hide_overview_animated_for(Some(monitor), Some(ws_idx));
        }
        let viewport_width = self.viewport_width_for(monitor);
        let follows_focus = self.config.behavior.fullscreen_follows_focus;
        let workspace = &mut self.workspaces.get_mut(&monitor).unwrap()[ws_idx];
        let floating = workspace.is_floating(wid);
        if !floating {
            let _ = workspace.focus_window(wid);
        }
        self.focused_monitor = monitor;
        if switching {
            if !floating {
                let workspace = &mut self.workspaces.get_mut(&monitor).unwrap()[ws_idx];
                workspace.stop_animation();
                workspace.ensure_focused_visible(viewport_width);
            }
            let resp = self.switch_workspace_on_monitor(
                monitor,
                (ws_idx + 1) as u8,
                None,
                false,
                Some(wid),
            );
            if let leopardwm_ipc::IpcResponse::Error { message } = resp {
                warn!(
                    "Overview workspace switch failed: {}",
                    leopardwm_ipc::log_text::text(message)
                );
            }
        } else {
            let workspace = self.focused_workspace_mut().unwrap();
            let revealed = crate::command_handler::prepare_workspace_for_focus(
                workspace,
                wid,
                follows_focus,
                viewport_width,
            );
            if !floating && !revealed {
                workspace.ensure_focused_visible_animated(viewport_width);
            }
            let layout = self.apply_layout_before_focus_sync();
            let completed = matches!(
                layout,
                Ok(crate::layout_apply::LayoutApplyOutcome::Completed)
            );
            if !strip_open {
                self.close_overview_for_selection(ws_idx, wid, completed);
            }
            if let Err(error) = layout {
                warn!("Overview layout application failed: {}", error);
                return;
            }
            self.sync_taskbar_buttons();
            // Tiled focus flows through the workspace; floating focus is
            // tracked via previous_focused_hwnd (same split as elsewhere).
            // Cross-workspace switches already aligned and synced `wid` inside
            // `switch_workspace_on_monitor`.
            self.previous_focused_hwnd = floating.then_some(wid);
            self.restore_minimized_for_focus(wid);
            self.sync_foreground_window();
        }
    }

    fn close_overview_for_selection(&mut self, ws_idx: usize, wid: u64, layout_completed: bool) {
        let was_open = std::mem::take(&mut self.overview_open);
        // Hiding the foreground overlay while the tile is still cloaked can
        // reactivate the old window and send the scroll back to its column.
        let bridge = self.focus_placeholder.as_ref().filter(|_| {
            was_open
                && layout_completed
                && self.landing_will_sync_focus(self.pending_suppress_landing_focus_resync)
                && self.focused_workspace().is_some_and(|ws| {
                    ws.focused_visible_window() == Some(wid)
                        && ws.is_animating_for_row(ws.focused_row())
                })
                && leopardwm_platform_win32::is_placement_cloaked(wid)
        });
        if let Some(placeholder) = bridge {
            self.pending_sticky_refocus = None;
            self.overview_focus_pending = true;
            #[cfg(test)]
            self.foreground_sync_targets
                .push(Some(placeholder.window_id()));
            if let Some(Overlay::Grid(overlay)) = &self.overview_overlay {
                overlay.hide_for_reveal(self.focused_monitor, ws_idx, placeholder);
            }
        } else if let Some(overlay) = &self.overview_overlay {
            overlay.hide_animated_for(Some(self.focused_monitor), Some(ws_idx));
        }
    }

    /// Whether a close event sent during `cycle` is about the overview that is
    /// open now, not an earlier one.
    pub(crate) fn is_open_overview_cycle(&self, cycle: u64) -> bool {
        self.overview_open
            && self
                .overview_overlay
                .as_ref()
                .is_some_and(|overlay| overlay.is_current_cycle(cycle))
    }

    pub(crate) fn refresh_overview_model(&mut self) {
        if !self.overview_open {
            return;
        }
        if self.open_strip.is_some() {
            self.refresh_strip();
            return;
        }
        // Overlay-owned close in flight (Esc/backdrop/focus loss):
        // `overview_open` stays true until `Dismissed` lands, but pushing
        // models at a closing (or already-hidden) overlay would flash the
        // map back. Belt-and-braces over `update_model`'s own no-op guard.
        if self
            .overview_overlay
            .as_ref()
            .is_some_and(Overlay::is_closing)
        {
            return;
        }
        if self.config.overview.all_monitors {
            let entries = self.build_overview_models_for_all_monitors();
            if entries.is_empty() {
                self.hide_overview();
            } else if let Some(Overlay::Grid(overlay)) = &self.overview_overlay {
                overlay.update_models(entries);
            }
            return;
        }
        match self.build_overlay_model(self.overview_layout()) {
            Some((_, model)) => {
                if let Some(overlay) = &self.overview_overlay {
                    overlay.update_model(model);
                }
            }
            None => self.hide_overview(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use leopardwm_platform_win32::MonitorInfo;

    fn test_state() -> AppState {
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
        state.reduce_motion = false;
        for ws_vec in state.workspaces.values_mut() {
            for ws in ws_vec.iter_mut() {
                ws.set_reduce_motion(false);
            }
        }
        state
    }

    fn add_windows(state: &mut AppState, ws_idx: usize, wids: &[u64]) {
        let ws = state.ensure_workspace_exists(1, ws_idx).unwrap();
        for &wid in wids {
            ws.insert_window(wid, None).unwrap();
        }
    }

    #[test]
    fn overview_activation_resolves_fullscreen_for_selected_window() {
        use windows::core::w;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
        };

        struct TestWindow(HWND);
        impl Drop for TestWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let fullscreen = TestWindow(unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!(""),
                WINDOW_STYLE::default(),
                0,
                0,
                200,
                100,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        });
        let fullscreen_hwnd = fullscreen.0 .0 as u64;
        for (
            floating,
            pinned,
            fullscreen_float,
            follows_focus,
            destination,
            animated,
            expected_fullscreen,
        ) in [
            (true, false, false, false, 0, false, None),
            (true, false, false, true, 1, false, None),
            (true, false, false, true, 1, true, None),
            (true, true, false, true, 0, false, Some(fullscreen_hwnd)),
            (false, false, false, false, 0, false, None),
            (false, false, false, true, 1, true, Some(0)),
            (false, false, true, true, 0, false, None),
        ] {
            let mut state = test_state();
            state.paused = false;
            state.reduce_motion = !animated;
            state.injected_apply_placements_behavior =
                Some(crate::state::TestApplyPlacementsBehavior::SleepAndSucceed(
                    std::time::Duration::ZERO,
                ));
            let ws = state.ensure_workspace_exists(1, destination).unwrap();
            if fullscreen_float {
                ws.add_floating(fullscreen_hwnd, Rect::new(0, 0, 300, 300))
                    .unwrap();
            } else {
                ws.insert_window(fullscreen_hwnd, Some(800)).unwrap();
            }
            if floating {
                ws.add_floating(0, Rect::new(40, 50, 300, 400)).unwrap();
                ws.set_floating_pinned(0, pinned);
            } else {
                ws.insert_window(0, Some(800)).unwrap();
            }
            if !fullscreen_float {
                ws.focus_window(fullscreen_hwnd).unwrap();
            }
            assert!(ws.toggle_fullscreen_window(fullscreen_hwnd));
            if pinned {
                state.sticky_windows.insert(0);
            }
            state.config.behavior.fullscreen_follows_focus = follows_focus;
            state.overview_open = true;
            state.activate_overview_window(0);
            if animated {
                assert!(state.layout_transition.is_some());
                state.tick_animations(10_000);
                state.apply_layout().unwrap();
            }

            let ws = state.focused_workspace().unwrap();
            assert_eq!(state.active_workspace_idx(1), destination);
            assert_eq!(ws.fullscreen_window_id(), expected_fullscreen, "floating={floating}, pinned={pinned}, follows_focus={follows_focus}, destination={destination}");
            assert_eq!(state.previous_focused_hwnd, Some(0));
            let placement = state
                .workspace_placements(1, destination)
                .into_iter()
                .find(|p| p.window_id == 0)
                .unwrap();
            assert_eq!(placement.visibility, Visibility::Visible);
            assert!(state.last_placed_layout_rects.contains_key(&0));
        }
    }

    #[test]
    fn overview_activation_reveals_offscreen_tiled_window() {
        use crate::state::TestApplyPlacementsBehavior;
        use std::time::Duration;

        for destination in [0, 1] {
            for fullscreen in [false, true] {
                for follows_focus in [false, true] {
                    let mut state = test_state();
                    state.paused = false;
                    state.reduce_motion = true;
                    state.config.behavior.fullscreen_follows_focus = follows_focus;
                    state.injected_apply_placements_behavior =
                        Some(TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO));
                    let ws = state.ensure_workspace_exists(1, destination).unwrap();
                    ws.set_reduce_motion(true);
                    for wid in [101, 201, 301] {
                        ws.insert_window(wid, Some(1100)).unwrap();
                    }
                    ws.focus_window(101).unwrap();
                    ws.set_scroll_offset(0.0);
                    if fullscreen {
                        assert!(ws.toggle_fullscreen_window(101));
                    } else {
                        let placement = state
                            .workspace_placements(1, destination)
                            .into_iter()
                            .find(|p| p.window_id == 301)
                            .unwrap();
                        assert_eq!(placement.visibility, Visibility::OffScreenRight);
                    }
                    state.activate_overview_window(301);
                    let placement = state
                        .workspace_placements(1, destination)
                        .into_iter()
                        .find(|p| p.window_id == 301)
                        .unwrap();
                    assert_eq!(placement.visibility, Visibility::Visible,
                        "destination={destination}, fullscreen={fullscreen}, follows_focus={follows_focus}");
                    assert_eq!(state.active_workspace_idx(1), destination);
                }
            }
        }
    }

    #[test]
    fn overview_activation_does_not_sync_focus_after_layout_failure() {
        use crate::state::TestApplyPlacementsBehavior;
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        let mut state = test_state();
        state.paused = false;
        state.reduce_motion = true;
        state.workspaces.get_mut(&1).unwrap()[0].set_reduce_motion(true);
        add_windows(&mut state, 0, &[101, 201]);
        state.previous_focused_hwnd = Some(101);
        state.injected_apply_placements_behavior =
            Some(TestApplyPlacementsBehavior::SleepAndFail(Duration::ZERO));

        state.activate_overview_window(201);

        assert!(
            state
                .injected_apply_placements_call_count
                .load(Ordering::SeqCst)
                > 0
        );
        assert_eq!(state.previous_focused_hwnd, Some(101));
    }

    #[test]
    fn directional_hotkeys_carry_overview_actions_and_keep_normal_commands() {
        for (binding, action, direction, start, destination) in [
            (
                "Ctrl+Alt+A",
                "focus_left",
                OverviewDirection::Left,
                201,
                101,
            ),
            ("F13+D", "focus_right", OverviewDirection::Right, 101, 201),
            ("Win+K", "focus_up", OverviewDirection::Up, 102, 101),
            ("Alt+J", "focus_down", OverviewDirection::Down, 101, 102),
        ] {
            let mut state = test_state();
            let ws = state.ensure_workspace_exists(1, 0).unwrap();
            ws.insert_window(101, None).unwrap();
            ws.insert_window_in_column(102, 0).unwrap();
            ws.insert_window(201, None).unwrap();
            ws.focus_window(start).unwrap();
            state.config.hotkeys.bindings.clear();
            state
                .config
                .hotkeys
                .bindings
                .insert(binding.into(), action.into());
            let resolved = crate::hotkey_resolution::resolve_hotkeys(&state.config.hotkeys);
            assert!(resolved.issues.is_empty());
            let command = resolved.bindings[0].command.clone();
            assert_eq!(overview_direction(&command), Some(direction));

            assert_eq!(
                resolved.bindings[0].hook_binding.overview_action,
                Some(leopardwm_platform_win32::overview::OverviewAction::Navigate(direction))
            );
            state.overview_open = true;
            assert!(matches!(
                state.handle_command(command),
                leopardwm_ipc::IpcResponse::Ok
            ));
            assert_eq!(
                state.workspaces[&1][0].focused_window(),
                Some(destination),
                "{binding} keeps its normal command even if daemon overview state is stale"
            );
        }
    }

    #[test]
    fn stale_overview_move_does_not_transfer_or_refresh() {
        for wid in [201, 999] {
            let mut state = test_state();
            add_windows(&mut state, 0, &[201]);
            state.overview_open = true;
            state.previous_focused_hwnd = Some(201);
            assert!(matches!(
                state.move_overview_window(wid, true, 1, true),
                leopardwm_ipc::IpcResponse::Ok
            ));
            assert_eq!(state.find_window_workspace(201), Some((1, 0)));
            assert!(state.overview_open);
            assert_eq!(state.previous_focused_hwnd, Some(201));
            assert!(
                state.overview_icon_cache.is_empty(),
                "stale moves must not rebuild the model"
            );
        }
        let mut empty = test_state();
        empty.overview_open = true;
        assert!(matches!(
            empty.move_overview_window(999, true, 1, true),
            leopardwm_ipc::IpcResponse::Ok
        ));
        assert!(
            empty.overview_open,
            "a stale move must not hide a fresh empty overview"
        );
    }

    #[test]
    fn overview_move_without_layout_transition_does_not_suppress_scroll_landing() {
        let mut state = test_state();
        state.paused = false;
        state.reduce_motion = true;
        // Disable structural transitions, but keep the independent workspace scroll animated.
        state.workspaces.get_mut(&1).unwrap()[0].set_reduce_motion(false);
        add_windows(&mut state, 0, &[101, 201]);
        {
            let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
            ws.set_all_column_widths(1400);
            ws.focus_window(201).unwrap();
            ws.set_scroll_offset(1400.0);
        }
        state.overview_open = true;
        assert!(matches!(
            state.transfer_overview_window(201, true, true),
            leopardwm_ipc::IpcResponse::Ok
        ));
        assert!(state.layout_transition.is_none());
        assert!(
            state.is_animating(),
            "source visibility starts an independent scroll animation"
        );
        assert!(!state.pending_suppress_landing_focus_resync);
    }

    #[test]
    fn overview_selected_window_transfer_preserves_membership_and_foreground() {
        for mode in [
            "tiled",
            "floating",
            "stacked",
            "tabbed",
            "fullscreen",
            "destination_fullscreen",
        ] {
            for (source, forward, destination) in [(2, false, 1), (2, true, 3), (1, false, 0)] {
                let mut state = test_state();
                state.paused = false;
                state.reduce_motion = false;
                state.workspaces.get_mut(&1).unwrap()[0].set_reduce_motion(false);
                add_windows(&mut state, 0, &[101]);
                if mode == "floating" {
                    state
                        .ensure_workspace_exists(1, source)
                        .unwrap()
                        .add_floating(201, Rect::new(40, 50, 300, 400))
                        .unwrap();
                } else {
                    add_windows(&mut state, source, &[201]);
                }
                if matches!(mode, "stacked" | "tabbed") {
                    let ws = &mut state.workspaces.get_mut(&1).unwrap()[source];
                    ws.insert_window_in_column(202, 0).unwrap();
                    if mode == "tabbed" {
                        ws.toggle_focused_column_tabbed_mode();
                    }
                }
                if mode == "fullscreen" {
                    state.workspaces.get_mut(&1).unwrap()[source].toggle_fullscreen();
                }
                if mode == "destination_fullscreen" {
                    add_windows(&mut state, destination, &[301]);
                    state.workspaces.get_mut(&1).unwrap()[destination].toggle_fullscreen();
                }
                state.overview_open = true;
                state.previous_focused_hwnd = Some(101);
                assert!(
                    matches!(
                        state.transfer_overview_window(201, forward, true),
                        leopardwm_ipc::IpcResponse::Ok
                    ),
                    "{mode}"
                );
                state.tick_animations(1000);
                let suppress = state.pending_suppress_landing_focus_resync;
                state.apply_layout().unwrap();
                state.finish_animation_landing_focus_resync(suppress);
                assert!(state.overview_open);
                assert_eq!(state.focused_monitor, 1);
                assert_eq!(state.active_workspace_idx(1), 0);
                assert_eq!(
                    state.previous_focused_hwnd,
                    Some(101),
                    "must not steal foreground"
                );
                assert_eq!(
                    state.workspaces[&1][0].focused_window(),
                    Some(if destination == 0 && mode != "floating" {
                        201
                    } else {
                        101
                    })
                );
                assert_eq!(state.find_window_workspace(201), Some((1, destination)));
                if destination != 0 {
                    assert!(
                        !state.last_placed_layout_rects.contains_key(&201),
                        "inactive windows must not enter the visible placement plan"
                    );
                }
                assert_eq!(
                    state.workspaces[&1]
                        .iter()
                        .filter(|ws| ws.contains_window(201))
                        .count(),
                    1
                );
                assert!(!state.workspaces[&1][source].contains_window(201));
                assert_eq!(
                    state.workspaces[&1][source].contains_window(202),
                    matches!(mode, "stacked" | "tabbed")
                );
                assert_eq!(state.workspaces[&1][source].fullscreen_window_id(), None);
                if mode == "floating" {
                    assert!(state.workspaces[&1][destination].is_floating(201));
                    assert_eq!(
                        state.workspaces[&1][destination]
                            .floating_windows()
                            .iter()
                            .find(|f| f.id == 201)
                            .unwrap()
                            .rect,
                        Rect::new(40, 50, 300, 400)
                    );
                }
                if mode == "destination_fullscreen" {
                    assert_eq!(
                        state.workspaces[&1][destination].fullscreen_window_id(),
                        Some(301)
                    );
                }
                let (_, model) = state
                    .build_overview_model_with_selection(Some(201))
                    .unwrap();
                let selected: Vec<_> = model
                    .rows
                    .iter()
                    .flat_map(|row| {
                        row.cards
                            .iter()
                            .filter(|card| card.selected)
                            .map(move |card| (row.workspace_index, card.window_id))
                    })
                    .collect();
                assert_eq!(selected, vec![(destination, 201)], "{mode}");
                assert_eq!(
                    model
                        .rows
                        .iter()
                        .flat_map(|row| &row.cards)
                        .filter(|c| c.window_id == 201)
                        .count(),
                    1
                );
                assert_eq!(
                    model.rows.iter().any(|row| row.workspace_index == source),
                    matches!(mode, "stacked" | "tabbed")
                );
            }
        }
    }

    #[test]
    fn overview_move_from_active_workspace_does_not_move_its_focused_window() {
        let mut state = test_state();
        state.paused = false;
        add_windows(&mut state, 0, &[101, 201]);
        state.workspaces.get_mut(&1).unwrap()[0]
            .focus_window(101)
            .unwrap();
        state.previous_focused_hwnd = Some(101);
        state.overview_open = true;
        state.workspaces.get_mut(&1).unwrap()[0].set_all_column_widths(400);
        state.apply_layout().unwrap();
        assert!(state.last_placed_layout_rects.contains_key(&201));
        assert!(matches!(
            state.transfer_overview_window(201, true, true),
            leopardwm_ipc::IpcResponse::Ok
        ));
        state.tick_animations(1000);
        let suppress = state.pending_suppress_landing_focus_resync;
        state.apply_layout().unwrap();
        state.finish_animation_landing_focus_resync(suppress);
        assert_eq!(state.find_window_workspace(101), Some((1, 0)));
        assert_eq!(state.find_window_workspace(201), Some((1, 1)));
        assert_eq!(state.workspaces[&1][0].focused_window(), Some(101));
        assert_eq!(state.previous_focused_hwnd, Some(101));
        assert_eq!(state.active_workspace_idx(1), 0);
        assert!(!state.last_placed_layout_rects.contains_key(&201));
        assert!(state.overview_open);
    }

    #[test]
    fn overview_selected_window_transfer_noops_for_ineligible_or_stale_actions() {
        for reason in ["first", "last", "closed", "sticky", "dismissed", "rebound"] {
            let mut state = test_state();
            let source = if reason == "last" { 8 } else { 0 };
            add_windows(&mut state, source, &[201, 101]);
            state.overview_open = reason != "dismissed";
            state.previous_focused_hwnd = Some(201);
            if reason == "closed" {
                state.workspaces.get_mut(&1).unwrap()[source]
                    .remove_window(201)
                    .unwrap();
            }
            if reason == "sticky" {
                state.sticky_windows.insert(201);
            }
            let before: Vec<_> = state.workspaces[&1]
                .iter()
                .map(Workspace::all_window_ids)
                .collect();
            assert!(matches!(
                state.transfer_overview_window(201, reason != "first", reason != "rebound"),
                leopardwm_ipc::IpcResponse::Ok
            ));
            assert_eq!(
                state.workspaces[&1]
                    .iter()
                    .map(Workspace::all_window_ids)
                    .collect::<Vec<_>>(),
                before,
                "{reason}"
            );
            assert_eq!(state.previous_focused_hwnd, Some(201));
        }
    }

    #[test]
    fn other_hotkey_actions_keep_their_normal_overview_behavior() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        state.workspaces.get_mut(&1).unwrap()[0]
            .focus_window(101)
            .unwrap();
        state.overview_open = true;
        state.handle_command(leopardwm_ipc::IpcCommand::FocusNext);
        assert_eq!(state.workspaces[&1][0].focused_window(), Some(102));
        state.handle_command(leopardwm_ipc::IpcCommand::ToggleOverview);
        assert!(!state.overview_open);
    }

    #[test]
    fn test_build_overview_model_filters_empty_workspaces() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 2, &[201, 202]);
        state.ensure_workspace_exists(1, 1);

        let (overlay_rect, model) = state.build_overview_model().expect("model");
        assert_eq!(overlay_rect, Rect::new(0, 0, 1920, 1040));
        let indices: Vec<usize> = model.rows.iter().map(|r| r.workspace_index).collect();
        assert_eq!(indices, vec![0, 2], "non-empty rows in workspace order");
        assert_eq!(model.rows[0].label, "1");
        assert_eq!(model.rows[1].label, "3");
        assert_eq!(model.rows[0].cards.len(), 1);
        assert_eq!(model.rows[1].cards.len(), 2);
    }

    #[test]
    fn test_build_overview_model_returns_none_when_all_empty() {
        let mut state = test_state();
        assert!(state.build_overview_model().is_none());
    }

    #[test]
    fn test_build_overview_model_marks_active_row_and_selection() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        add_windows(&mut state, 2, &[201]);
        state.active_workspace.insert(1, 2);

        let (_, model) = state.build_overview_model().expect("model");
        let active: Vec<bool> = model.rows.iter().map(|r| r.is_active).collect();
        assert_eq!(active, vec![false, true]);
        assert!(model.rows[1].cards.iter().any(|c| c.selected));
        assert!(model.rows[0].cards.iter().all(|c| !c.selected));
    }

    #[test]
    fn test_overview_cards_stay_within_their_row_panel() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103]);
        add_windows(&mut state, 1, &[201]);
        // Fit a partially off-work-area float into the panel with the whole strip.
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(1)
            .unwrap()
            .add_floating(301, Rect::new(1800, 900, 400, 300))
            .unwrap();

        let (_, model) = state.build_overview_model().expect("model");
        for row in &model.rows {
            for card in &row.cards {
                assert!(
                    card.rect.x >= row.panel.x
                        && card.rect.y >= row.panel.y
                        && card.rect.x + card.rect.width <= row.panel.x + row.panel.width
                        && card.rect.y + card.rect.height <= row.panel.y + row.panel.height,
                    "card {:?} escapes panel {:?}",
                    card.rect,
                    row.panel
                );
                assert!(
                    card.rect.y >= row.label_strip.y + row.label_strip.height,
                    "card {:?} overlaps label strip {:?}",
                    card.rect,
                    row.label_strip
                );
            }
        }
    }

    #[test]
    fn test_label_strip_spans_panel_top_and_accent_is_filled() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 1, &[201]);

        let (_, model) = state.build_overview_model().expect("model");
        for row in &model.rows {
            assert_eq!(row.label_strip.x, row.panel.x, "strip starts at panel left");
            assert_eq!(row.label_strip.y, row.panel.y, "strip starts at panel top");
            assert_eq!(
                row.label_strip.width, row.panel.width,
                "strip spans the panel width"
            );
            assert_eq!(row.label_strip.height, LABEL_STRIP_H);
        }
        let expected = state.border_color_bgr().unwrap_or(DEFAULT_ACCENT_BGR);
        assert_eq!(model.accent_bgr, expected);
        assert_ne!(model.accent_bgr, 0, "accent must be a real color");
    }

    #[test]
    fn overview_model_uses_configured_background_opacity() {
        let mut state = test_state();
        state.config.overview.background_opacity = Some(120);
        add_windows(&mut state, 0, &[101]);
        let (_, model) = state.build_overview_model().expect("model");
        assert_eq!(model.background_opacity, Some(120));
    }

    #[test]
    fn test_overview_maps_whole_strip_including_scrolled_out_columns() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103, 104]);
        {
            let ws = state.workspaces.get_mut(&1).unwrap().get_mut(0).unwrap();
            ws.set_all_column_widths(1000); // strip ~4000px > 1920 viewport
            ws.set_scroll_offset(2000.0); // first columns scrolled out left
        }

        let (_, model) = state.build_overview_model().expect("model");
        let wids: Vec<u64> = model.rows[0].cards.iter().map(|c| c.window_id).collect();
        assert_eq!(
            wids.len(),
            4,
            "scrolled-out columns must still produce cards, got {:?}",
            wids
        );
        for wid in [101, 102, 103, 104] {
            assert!(wids.contains(&wid), "missing card for window {}", wid);
        }
    }

    #[test]
    fn test_equal_placement_heights_produce_equal_card_heights() {
        let mut state = test_state();
        // Three single-window columns: identical placement heights.
        add_windows(&mut state, 0, &[101, 102, 103]);

        let (_, model) = state.build_overview_model().expect("model");
        let heights: Vec<i32> = model.rows[0].cards.iter().map(|c| c.rect.height).collect();
        assert_eq!(heights.len(), 3);
        assert!(
            heights.windows(2).all(|p| p[0] == p[1]),
            "uniform scale: equal source heights must yield equal card heights, got {:?}",
            heights
        );
        let widths: Vec<i32> = model.rows[0].cards.iter().map(|c| c.rect.width).collect();
        assert!(
            widths.windows(2).all(|p| p[0] == p[1]),
            "uniform scale: equal source widths must yield equal card widths, got {:?}",
            widths
        );
    }

    #[test]
    fn test_tabbed_column_yields_single_card_with_tab_count() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        {
            let ws = state.workspaces.get_mut(&1).unwrap().get_mut(0).unwrap();
            ws.insert_window_in_column(102, 0).unwrap();
            ws.insert_window_in_column(103, 0).unwrap();
            ws.toggle_focused_column_tabbed_mode();
            // A second, vertical column for the None contrast case.
            ws.insert_window(104, None).unwrap();
        }

        let (_, model) = state.build_overview_model().expect("model");
        let cards = &model.rows[0].cards;
        assert_eq!(cards.len(), 2, "tabbed column collapses to its active tab");
        let tabbed = cards
            .iter()
            .find(|c| c.window_id == 101)
            .expect("active tab card");
        assert_eq!(tabbed.tab_count, Some(3));
        let vertical = cards
            .iter()
            .find(|c| c.window_id == 104)
            .expect("vertical card");
        assert_eq!(vertical.tab_count, None);
    }

    #[test]
    fn test_viewport_marker_tracks_scroll_and_stays_in_panel() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103, 104]);
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(0)
            .unwrap()
            .set_all_column_widths(1000);

        let (_, before) = state.build_overview_model().expect("model");
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(0)
            .unwrap()
            .set_scroll_offset(1500.0);
        let (_, after) = state.build_overview_model().expect("model");

        let b = before.rows[0].viewport;
        let a = after.rows[0].viewport;
        assert!(a.width > 0 && a.height > 0, "marker must be non-empty");
        assert!(
            a.x > b.x,
            "marker must move right with scroll: {:?} -> {:?}",
            b,
            a
        );
        let panel = after.rows[0].panel;
        assert!(
            a.x >= panel.x
                && a.y >= panel.y
                && a.x + a.width <= panel.x + panel.width
                && a.y + a.height <= panel.y + panel.height,
            "ring {:?} escapes panel {:?}",
            a,
            panel
        );
        let strip_bottom = after.rows[0].label_strip.y + after.rows[0].label_strip.height;
        assert!(
            a.y >= strip_bottom,
            "ring {:?} overlaps label strip ending at y={}",
            a,
            strip_bottom
        );
    }

    #[test]
    fn test_viewport_ring_inflated_with_breathing_room() {
        let mut state = test_state();
        // Strip wider than the viewport so the ring is shown at all.
        add_windows(&mut state, 0, &[101, 102, 103, 104]);
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(0)
            .unwrap()
            .set_all_column_widths(1000);

        let (_, model) = state.build_overview_model().expect("model");
        let row = &model.rows[0];
        let ring = row.viewport;
        assert!(ring.width > 0 && ring.height > 0, "ring must be present");
        // Cards fully inside the ring sit with at least the ring pad of
        // breathing room on every side (straddling/out cards excluded).
        let inside: Vec<&OverviewCard> = row
            .cards
            .iter()
            .filter(|c| c.rect.x >= ring.x && c.rect.x + c.rect.width <= ring.x + ring.width)
            .collect();
        assert!(
            !inside.is_empty(),
            "expected at least one card inside the ring"
        );
        for card in inside {
            assert!(
                card.rect.x >= ring.x + VIEWPORT_RING_PAD
                    && card.rect.y >= ring.y + VIEWPORT_RING_PAD
                    && card.rect.x + card.rect.width <= ring.x + ring.width - VIEWPORT_RING_PAD
                    && card.rect.y + card.rect.height <= ring.y + ring.height - VIEWPORT_RING_PAD,
                "card {:?} too close to ring {:?}",
                card.rect,
                ring
            );
        }
        assert!(ring.x >= row.panel.x + ROW_INNER_PAD);
        assert!(ring.x + ring.width <= row.panel.x + row.panel.width - ROW_INNER_PAD + 2);
        assert!(ring.y >= row.label_strip.y + row.label_strip.height + ROW_INNER_PAD);
        assert!(ring.y + ring.height <= row.panel.y + row.panel.height - ROW_INNER_PAD - 1 + 2);
    }

    #[test]
    fn test_no_ring_and_no_reserve_when_all_windows_visible() {
        let mut state = test_state();
        // Two default-width columns fit the 1920px viewport entirely.
        add_windows(&mut state, 0, &[101, 102]);

        let (_, model) = state.build_overview_model().expect("model");
        let row = &model.rows[0];
        assert_eq!(row.cards.len(), 2);
        assert_eq!(
            (row.viewport.width, row.viewport.height),
            (0, 0),
            "ring conveys nothing when everything is visible"
        );
        let content_right = row
            .cards
            .iter()
            .map(|c| c.rect.x + c.rect.width + CARD_INSET)
            .max()
            .unwrap();
        let panel_right = row.panel.x + row.panel.width;
        assert!(
            (panel_right - content_right - BODY_INSET).abs() <= 2,
            "panel right {} must hug content right {} + body inset (no ring, no reserve)",
            panel_right,
            content_right
        );
    }

    #[test]
    fn test_card_in_outer_gap_dead_zone_classified_out_of_viewport() {
        let mut state = test_state();
        // Default gaps are 10/10: col 1 lands at strip x 1905 + outer
        // left 10 = 1915 — nominally 5px inside the 1920px viewport rect,
        // but past the padded content edge (1920 - outer_right = 1910),
        // so the engine cloaks it. It must classify as OUT and take the
        // boundary gap; the gap must not slide to a later card.
        add_windows(&mut state, 0, &[101, 102]);
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(0)
            .unwrap()
            .set_all_column_widths(1895);

        let (_, model) = state.build_overview_model().expect("model");
        let row = &model.rows[0];
        let ring = row.viewport;
        assert!(ring.width > 0, "out-of-view content must show the ring");
        let edge_gap = model.accent_width as i32 + 4;
        let beyond_right: Vec<&OverviewCard> = row
            .cards
            .iter()
            .filter(|c| c.rect.x >= ring.x + ring.width)
            .collect();
        assert_eq!(
            beyond_right.len(),
            1,
            "the dead-zone card must sit beyond the ring, got {:?}",
            row.cards.iter().map(|c| c.rect).collect::<Vec<_>>()
        );
        let out = beyond_right[0];
        assert_eq!(out.window_id, 102);
        // A dead-zone card starts up to outer_gap raw px (~3 scaled px
        // here) inside the nominal viewport edge, so it gives up that
        // much of the boundary gap — it must still clear the ring.
        assert!(
            out.rect.x - CARD_INSET >= ring.x + ring.width + edge_gap - 4,
            "card {:?} too close to ring {:?} (need ~{}px)",
            out.rect,
            ring,
            edge_gap
        );
    }

    #[test]
    fn test_row_layout_reserves_clearance_for_active_panel_ring() {
        // Small client area exercises the SELECT_PAD clamps on the
        // margins and row gap.
        let geoms = layout_overview_rows(400, 120, 3);
        assert_eq!(geoms.len(), 3);
        for g in &geoms {
            assert!(g.panel.x - SELECT_PAD >= 0, "ring clips left edge");
            assert!(g.panel.y - SELECT_PAD >= 0, "ring clips top edge");
        }
        let last = geoms.last().unwrap();
        assert!(
            last.panel.y + last.panel.height + SELECT_PAD <= 120,
            "ring clips bottom edge"
        );
        for pair in geoms.windows(2) {
            let gap = pair[1].panel.y - (pair[0].panel.y + pair[0].panel.height);
            assert!(
                gap >= 2 * SELECT_PAD + 2,
                "row gap {} too small for the outer accent ring",
                gap
            );
        }
    }

    #[test]
    fn test_ring_centers_vertically_in_panel_body() {
        let mut state = test_state();
        state.config.appearance.active_border_width = 4;
        // Both strips overflow; only the active row should show its ring.
        add_windows(&mut state, 0, &[101, 102, 103, 104]);
        add_windows(&mut state, 1, &[201, 202, 203, 204]);
        for ws_idx in [0, 1] {
            state
                .workspaces
                .get_mut(&1)
                .unwrap()
                .get_mut(ws_idx)
                .unwrap()
                .set_all_column_widths(1000);
        }

        let (_, model) = state.build_overview_model().expect("model");
        for row in &model.rows {
            let ring = row.viewport;
            if !row.is_active {
                assert_eq!(ring.height, 0, "inactive rows must not show a ring");
                continue;
            }
            assert!(ring.height > 0, "ring must be present");
            // The panel frame is always 1px inside the bottom edge (the
            // active accent ring sits outside the panel); the top
            // boundary is the label band's unstroked bottom edge.
            let frame = 1;
            let body_top = row.label_strip.y + row.label_strip.height;
            let body_bottom = row.panel.y + row.panel.height - frame;
            let above = ring.y - body_top;
            let below = body_bottom - (ring.y + ring.height);
            assert!(
                (above - below).abs() <= 1,
                "ring not centered in body: {} above vs {} below (active={})",
                above,
                below,
                row.is_active
            );
            assert!(
                (above - ROW_INNER_PAD).abs() <= 1,
                "ring clearance {} must be the panel padding {}",
                above,
                ROW_INNER_PAD
            );
        }
    }

    #[test]
    fn test_cards_outside_viewport_gap_from_ring() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103, 104]);
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(0)
            .unwrap()
            .set_all_column_widths(1000);

        // scroll = 0: trailing columns sit right of the viewport.
        let (_, model) = state.build_overview_model().expect("model");
        let row = &model.rows[0];
        let ring = row.viewport;
        // Boundary gap measured from the ring edge (the daemon shifts
        // out-of-viewport cards by ring pad + accent width + 4 from the
        // viewport edge; the ring edge already sits the pad outside).
        let edge_gap = model.accent_width as i32 + 4;
        let beyond_right: Vec<Rect> = row
            .cards
            .iter()
            .filter(|c| c.rect.x >= ring.x + ring.width)
            .map(|c| c.rect)
            .collect();
        assert!(
            beyond_right.len() >= 2,
            "expected scrolled-out cards right of the ring, got {:?}",
            beyond_right
        );
        for r in &beyond_right {
            assert!(
                r.x - CARD_INSET >= ring.x + ring.width + edge_gap - 1,
                "card {:?} too close to ring {:?} (need {}px)",
                r,
                ring,
                edge_gap
            );
        }
        for card in &row.cards {
            assert!(
                card.rect.x >= row.panel.x
                    && card.rect.x + card.rect.width <= row.panel.x + row.panel.width,
                "shifted card {:?} escapes panel {:?}",
                card.rect,
                row.panel
            );
        }

        // Scroll far right: leading columns sit left of the viewport.
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(0)
            .unwrap()
            .set_scroll_offset(2100.0);
        let (_, model) = state.build_overview_model().expect("model");
        let row = &model.rows[0];
        let ring = row.viewport;
        let edge_gap = model.accent_width as i32 + 4;
        let beyond_left: Vec<Rect> = row
            .cards
            .iter()
            .filter(|c| c.rect.x + c.rect.width <= ring.x)
            .map(|c| c.rect)
            .collect();
        assert!(
            beyond_left.len() >= 2,
            "expected scrolled-out cards left of the ring, got {:?}",
            beyond_left
        );
        for r in &beyond_left {
            assert!(
                r.x + r.width + CARD_INSET <= ring.x - edge_gap + 1,
                "card {:?} too close to ring {:?} (need {}px)",
                r,
                ring,
                edge_gap
            );
        }
        for card in &row.cards {
            assert!(
                card.rect.x >= row.panel.x
                    && card.rect.x + card.rect.width <= row.panel.x + row.panel.width,
                "shifted card {:?} escapes panel {:?}",
                card.rect,
                row.panel
            );
        }
    }

    #[test]
    fn test_accent_width_follows_configured_border_width() {
        let mut state = test_state();
        state.config.appearance.active_border_width = 5;
        add_windows(&mut state, 0, &[101]);

        let (_, model) = state.build_overview_model().expect("model");
        assert_eq!(model.accent_width, 5, "accent width comes from config");
    }

    #[test]
    fn test_panels_wrap_content_centered() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 1, &[201, 202, 203, 204]);
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(1)
            .unwrap()
            .set_all_column_widths(3000);

        let (_, model) = state.build_overview_model().expect("model");
        let margin_x = (1920.0_f64 * OUTER_MARGIN_FRAC).round() as i32;
        let max_panel_w = 1920 - 2 * margin_x;
        let narrow = &model.rows[0];
        let wide = &model.rows[1];
        assert!(
            (narrow.panel.x + narrow.panel.width / 2 - 1920 / 2).abs() <= 1,
            "narrow panel must be centered on the work area"
        );
        assert_eq!(wide.panel.x, margin_x, "full rows keep the left margin");
        assert_eq!(wide.panel.width, max_panel_w, "wide content fills the row");
        assert!(
            narrow.panel.width < max_panel_w,
            "panel must wrap content, not span the full row: {} vs {}",
            narrow.panel.width,
            max_panel_w
        );
        assert!(
            narrow.panel.width < wide.panel.width,
            "panel width follows content width: {} vs {}",
            narrow.panel.width,
            wide.panel.width
        );
        for row in &model.rows {
            assert_eq!(row.label_strip.x, row.panel.x, "strip follows panel");
            assert_eq!(row.label_strip.width, row.panel.width, "strip wraps too");
            let content_left = row
                .cards
                .iter()
                .map(|c| c.rect.x - CARD_INSET)
                .chain((row.viewport.width > 0).then_some(row.viewport.x + VIEWPORT_RING_PAD))
                .min()
                .unwrap();
            assert!(
                (content_left - row.panel.x - BODY_INSET).abs() <= 2,
                "panel left must hug content left with a body inset"
            );
            // The panel hugs its content: the widest element (card edges
            // un-inset, or the raw viewport region — the model's viewport
            // is the ring rect, inflated by VIEWPORT_RING_PAD) ends one
            // body inset from the panel's right edge.
            let content_right = row
                .cards
                .iter()
                .map(|c| c.rect.x + c.rect.width + CARD_INSET)
                .chain(std::iter::once(
                    row.viewport.x + row.viewport.width - VIEWPORT_RING_PAD,
                ))
                .max()
                .unwrap();
            let panel_right = row.panel.x + row.panel.width;
            assert!(
                ((content_left - row.panel.x) - (panel_right - content_right)).abs() <= 2,
                "left and right body insets must be symmetric"
            );
            assert!(
                (panel_right - content_right - BODY_INSET).abs() <= 2,
                "panel right {} must hug content right {} + body inset",
                panel_right,
                content_right
            );
        }
    }

    #[test]
    fn test_centered_rows_keep_cards_and_viewport_inside_panel_body() {
        for overflow in [false, true] {
            let mut state = test_state();
            add_windows(&mut state, 0, &[101]);
            if overflow {
                add_windows(&mut state, 0, &[102, 103, 104]);
                let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
                ws.set_all_column_widths(1000);
                ws.set_scroll_offset(1100.0);
            }

            let (_, model) = state.build_overview_model().expect("model");
            let row = &model.rows[0];
            let margin_x = (1920.0_f64 * OUTER_MARGIN_FRAC).round() as i32;
            assert!(
                row.panel.x > margin_x,
                "fixture must exercise a shifted row"
            );
            assert!(
                (row.panel.x + row.panel.width / 2 - 1920 / 2).abs() <= 1,
                "row must be centered"
            );
            assert_eq!(row.viewport.width > 0, overflow);
            if overflow {
                assert!(row
                    .cards
                    .iter()
                    .any(|c| c.rect.x + c.rect.width <= row.viewport.x));
                assert!(row
                    .cards
                    .iter()
                    .any(|c| c.rect.x >= row.viewport.x + row.viewport.width));
            }
            for rect in row
                .cards
                .iter()
                .map(|c| c.rect)
                .chain((row.viewport.width > 0).then_some(row.viewport))
            {
                assert!(
                    rect.x >= row.panel.x + ROW_INNER_PAD
                        && rect.x + rect.width <= row.panel.x + row.panel.width - ROW_INNER_PAD
                        && rect.y >= row.label_strip.y + row.label_strip.height + ROW_INNER_PAD
                        && rect.y + rect.height <= row.panel.y + row.panel.height - ROW_INNER_PAD,
                    "content {rect:?} escapes panel body {:?}",
                    row.panel
                );
            }
            for card in &row.cards {
                let x = card.rect.x + card.rect.width / 2;
                let y = card.rect.y + card.rect.height / 2;
                assert!(x >= card.rect.x && x < card.rect.x + card.rect.width);
                assert!(y >= card.rect.y && y < card.rect.y + card.rect.height);
                assert!(x >= row.panel.x && x < row.panel.x + row.panel.width);
                assert!(y >= row.panel.y && y < row.panel.y + row.panel.height);
            }
        }
    }

    #[test]
    fn test_fullscreen_workspace_yields_single_viewport_card() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103]);
        {
            let ws = state.workspaces.get_mut(&1).unwrap().get_mut(0).unwrap();
            assert!(ws.toggle_fullscreen(), "enter fullscreen");
        }
        let fs_wid = state.workspaces[&1][0]
            .fullscreen_window_id()
            .expect("fullscreen window");

        let (_, model) = state.build_overview_model().expect("model");
        let row = &model.rows[0];
        assert_eq!(
            row.cards.len(),
            1,
            "fullscreen collapses the row to one card"
        );
        let card = &row.cards[0];
        assert_eq!(card.window_id, fs_wid);
        let aspect = f64::from(card.rect.width) / f64::from(card.rect.height);
        let wa_aspect = 1920.0 / 1040.0;
        assert!(
            (aspect - wa_aspect).abs() < 0.1,
            "card aspect {:.3} must match work area {:.3}",
            aspect,
            wa_aspect
        );
        assert_eq!(
            row.viewport.width, 0,
            "viewport marker hidden (it would coincide with the card)"
        );
    }

    #[test]
    fn single_column_overview_uses_real_work_area_width() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.set_outer_gaps(0, 0, 0, 0);
        ws.set_single_column_full_width(true);
        let (_, model) = state.build_overview_model().expect("model");
        let card = &model.rows[0].cards[0];
        let aspect = f64::from(card.rect.width) / f64::from(card.rect.height);
        assert!((aspect - 1920.0 / 1040.0).abs() < 0.05);
    }

    #[test]
    fn test_overview_scaling_preserves_aspect_ratio() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);

        let work_area = Rect::new(0, 0, 1920, 1040);
        let placement = state.workspaces[&1][0]
            .compute_placements(work_area)
            .into_iter()
            .find(|p| p.window_id == 101)
            .expect("placement");
        let (_, model) = state.build_overview_model().expect("model");
        let card = &model.rows[0].cards[0];

        let src_aspect = f64::from(placement.rect.width) / f64::from(placement.rect.height);
        let card_aspect = f64::from(card.rect.width) / f64::from(card.rect.height);
        assert!(
            (src_aspect - card_aspect).abs() < 0.05,
            "aspect drift: source {:.3} vs card {:.3}",
            src_aspect,
            card_aspect
        );
    }

    #[test]
    fn test_toggle_overview_flips_open_flag_without_overlay() {
        let mut state = test_state();
        assert!(state.overview_overlay.is_none());
        assert!(!state.overview_open);
        add_windows(&mut state, 0, &[101]);
        // No event sender installed under cfg(test) -> no overlay is
        // constructed, but the open flag still tracks visibility intent.
        state.toggle_overview();
        assert!(state.overview_open);
        assert!(state.overview_overlay.is_none());
        state.toggle_overview();
        assert!(!state.overview_open);
    }

    #[test]
    fn test_toggle_overview_no_op_when_all_workspaces_empty() {
        let mut state = test_state();
        state.toggle_overview();
        assert!(!state.overview_open, "nothing to show on empty workspaces");
    }

    #[test]
    fn test_refresh_overview_model_hides_when_last_window_gone() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.toggle_overview();
        assert!(state.overview_open);
        state
            .workspaces
            .get_mut(&1)
            .unwrap()
            .get_mut(0)
            .unwrap()
            .remove_window(101)
            .unwrap();
        state.refresh_overview_model();
        assert!(!state.overview_open);
    }

    #[test]
    fn test_minimized_floating_window_gets_no_card() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        {
            let ws = state.workspaces.get_mut(&1).unwrap().get_mut(0).unwrap();
            ws.add_floating(301, Rect::new(100, 100, 400, 300)).unwrap();
            ws.add_floating(302, Rect::new(200, 200, 400, 300)).unwrap();
            assert!(ws.mark_minimized(301));
        }

        let (_, model) = state.build_overview_model().expect("model");
        let wids: Vec<u64> = model.rows[0].cards.iter().map(|c| c.window_id).collect();
        assert!(!wids.contains(&301), "minimized float must not get a card");
        assert!(wids.contains(&302), "visible float keeps its card");
        assert!(wids.contains(&101), "tiled window keeps its card");
    }

    #[test]
    fn test_all_minimized_workspace_produces_no_row() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 1, &[201, 202]);
        {
            let ws = state.workspaces.get_mut(&1).unwrap().get_mut(1).unwrap();
            assert!(ws.mark_minimized(201));
            assert!(ws.mark_minimized(202));
        }
        {
            let ws = state.ensure_workspace_exists(1, 2).unwrap();
            ws.add_floating(301, Rect::new(100, 100, 400, 300)).unwrap();
            assert!(ws.mark_minimized(301));
        }

        let (_, model) = state.build_overview_model().expect("model");
        let indices: Vec<usize> = model.rows.iter().map(|r| r.workspace_index).collect();
        assert_eq!(
            indices,
            vec![0],
            "all-minimized workspaces must not produce ghost rows"
        );
    }

    #[test]
    fn test_model_none_when_every_window_minimized() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        assert!(state.workspaces.get_mut(&1).unwrap()[0].mark_minimized(101));
        assert!(state.build_overview_model().is_none());
    }

    #[test]
    fn test_hide_overview_restores_foreground_focus() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.toggle_overview();
        assert!(state.overview_open);
        state.previous_focused_hwnd = None;
        state.toggle_overview();
        assert!(!state.overview_open);
        assert_eq!(
            state.previous_focused_hwnd,
            Some(101),
            "hide_overview must sync focus back to the workspace's focused window"
        );

        state.toggle_overview();
        state.foreground_sync_targets.clear();
        state.activate_overview_window(0);
        assert!(!state.overview_open);
        assert_eq!(state.foreground_sync_targets, [Some(101)]);
    }

    #[test]
    fn test_overview_return_reapplies_adjacent_physical_landing() {
        use crate::state::{
            TestApplyPlacementsBehavior, TestApplyPlacementsOutcome, TestApplyPlacementsStep,
        };

        let mut state = AppState::new_with_config(
            Config::default(),
            vec![
                MonitorInfo {
                    monitor_path: None,
                    id: 1,
                    rect: Rect::new(0, 0, 1920, 1080),
                    work_area: Rect::new(0, 0, 1920, 1040),
                    is_primary: true,
                    device_name: "DISPLAY1".to_string(),
                    scale_factor: 1.0,
                },
                MonitorInfo {
                    monitor_path: None,
                    id: 2,
                    rect: Rect::new(1920, 0, 1920, 1080),
                    work_area: Rect::new(1920, 0, 1920, 1040),
                    is_primary: false,
                    device_name: "DISPLAY2".to_string(),
                    scale_factor: 1.0,
                },
            ],
        );
        state.paused = false;
        let mut workspace = leopardwm_core_layout::Workspace::with_gaps(0, 0);
        workspace.insert_window(101, Some(2200)).unwrap();
        state.workspaces.get_mut(&1).unwrap()[0] = workspace;
        state.show_overview();
        assert!(state.overview_open);
        state.hide_overview();
        assert!(!state.overview_open);
        state.injected_apply_placements_behavior =
            Some(TestApplyPlacementsBehavior::Scripted(vec![
                TestApplyPlacementsStep {
                    delay: std::time::Duration::ZERO,
                    outcome: TestApplyPlacementsOutcome::Succeed {
                        landings: vec![leopardwm_platform_win32::PlacementLanding {
                            window_id: 101,
                            requested_rect: Rect::new(0, 0, 2200, 1040),
                            requested_visibility: leopardwm_core_layout::Visibility::Visible,
                            actual_visible_rect: Some(Rect::new(0, 0, 2200, 1040)),
                            actual_outer_rect: Some(Rect::new(0, 0, 2200, 1040)),
                            failed: false,
                            unreadable: false,
                            measurement_deferred: false,
                            submitted_outer_rect: None,
                            used_frame_insets: None,
                            actual_visible_from_dwm: false,
                        }],
                    },
                },
            ]));

        state.apply_layout().unwrap();

        let presentation = &state.last_physical_presentations[&101];
        assert_eq!(presentation.physical.rect, Rect::new(0, 0, 2200, 1040));
        assert_eq!(
            presentation.kind,
            crate::physical_placement::PhysicalKind::Unchanged
        );
        assert!(presentation.confirmed);
        assert_eq!(
            state.focused_workspace().unwrap().columns()[0].width(),
            2200
        );
    }

    #[test]
    fn test_active_row_cards_carry_real_placement_from_rect() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);

        // Real placements in screen coords; work area at (0,0) so screen
        // coords equal overlay client coords here.
        let work_area = Rect::new(0, 0, 1920, 1040);
        let placements = state.workspaces[&1][0].compute_placements(work_area);
        let (_, model) = state.build_overview_model().expect("model");
        for card in &model.rows[0].cards {
            let placement = placements
                .iter()
                .find(|p| p.window_id == card.window_id)
                .expect("placement");
            assert_eq!(
                card.from_rect,
                Some(placement.rect),
                "from_rect must be the window's real rect in client coords"
            );
        }
    }

    #[test]
    fn test_center_single_column_overview_tracks_real_geometry() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.set_all_column_widths(400);
        ws.set_center_columns(leopardwm_core_layout::CenterColumns::Single);
        ws.set_scroll_offset(137.0);
        ws.reconcile_scroll_bounds(1920);
        let (_, model) = state.build_overview_model().expect("model");
        let card = &model.rows[0].cards[0];
        assert_eq!(card.window_id, 101);
        assert_eq!(card.from_rect.unwrap().x, 760);
        assert_eq!(card.from_rect.unwrap().width, 400);
        assert_eq!(state.workspaces[&1][0].scroll_offset(), -750.0);
    }

    #[test]
    fn test_from_rect_tracks_scroll_offset() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102, 103, 104]);
        {
            let ws = state.workspaces.get_mut(&1).unwrap().get_mut(0).unwrap();
            ws.set_all_column_widths(1000);
            ws.set_scroll_offset(1500.0);
        }

        let work_area = Rect::new(0, 0, 1920, 1040);
        let placements = state.workspaces[&1][0].compute_placements(work_area);
        let (_, model) = state.build_overview_model().expect("model");
        for p in placements
            .iter()
            .filter(|p| p.visibility == Visibility::Visible)
        {
            let card = model.rows[0]
                .cards
                .iter()
                .find(|c| c.window_id == p.window_id)
                .expect("card");
            assert_eq!(
                card.from_rect,
                Some(p.rect),
                "scrolled placement mismatch for window {}",
                p.window_id
            );
        }
    }

    #[test]
    fn test_inactive_rows_also_carry_from_rect() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 1, &[201]);

        let (_, model) = state.build_overview_model().expect("model");
        for row in &model.rows {
            for card in &row.cards {
                assert!(
                    card.from_rect.is_some(),
                    "card {} lacks from_rect",
                    card.window_id
                );
            }
        }
    }

    #[test]
    fn test_anim_ms_follows_overview_duration() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.config.animation.overview_duration_ms = 175;
        state.config.animation.layout_duration_ms = 999;
        state.reduce_motion = false;

        let (_, model) = state.build_overview_model().expect("model");
        assert_eq!(model.anim_ms, 175);
    }

    #[test]
    fn test_model_carries_configured_easing() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.config.animation.easing = leopardwm_core_layout::Easing::EaseInOut;

        let (_, model) = state.build_overview_model().expect("model");
        assert_eq!(model.easing, leopardwm_core_layout::Easing::EaseInOut);
    }

    #[test]
    fn test_anim_ms_zero_under_reduce_motion() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.reduce_motion = true;

        let (_, model) = state.build_overview_model().expect("model");
        assert_eq!(model.anim_ms, 0, "reduce-motion must snap instantly");
    }

    #[test]
    fn test_cards_live_by_default() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);

        let (_, model) = state.build_overview_model().expect("model");
        assert_eq!(model.rows[0].cards.len(), 2);
        assert!(
            model.rows[0].cards.iter().all(|c| c.live && !c.snapshot),
            "default config: every card requests a live preview without a snapshot"
        );
    }

    #[test]
    fn test_cards_not_live_when_config_placeholder() {
        let mut state = test_state();
        state.config.overview.render = crate::config::OverviewRender::Placeholder;
        add_windows(&mut state, 0, &[101, 102]);

        let (_, model) = state.build_overview_model().expect("model");
        assert!(
            model.rows[0].cards.iter().all(|c| !c.live),
            "render = placeholder disables live previews"
        );
    }

    #[test]
    fn test_cards_snapshot_when_config_snapshot() {
        let mut state = test_state();
        state.config.overview.render = crate::config::OverviewRender::Snapshot;
        add_windows(&mut state, 0, &[101, 102]);

        let (_, model) = state.build_overview_model().expect("model");
        assert!(
            model.rows[0].cards.iter().all(|c| c.snapshot && !c.live),
            "render = snapshot marks cards snapshot and disables live previews"
        );
    }

    #[test]
    fn test_icon_cache_hit_skips_platform_probe() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        // A cached icon must flow into the card without a re-probe (a
        // real probe on the fake hwnd would return None, not 0x1234).
        state.overview_icon_cache.insert(101, Some(0x1234));

        let (_, model) = state.build_overview_model().expect("model");
        let icon = |wid: u64| {
            model.rows[0]
                .cards
                .iter()
                .find(|c| c.window_id == wid)
                .unwrap()
                .icon
        };
        assert_eq!(icon(101), Some(0x1234), "card must use the cached icon");
        assert_eq!(icon(102), None, "fake hwnd probes to None");
    }

    #[test]
    fn test_icon_cache_populated_on_rebuild_miss() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        assert!(state.overview_icon_cache.is_empty());

        state.build_overview_model().expect("model");
        // The miss (fake hwnd -> None) is cached so the next rebuild
        // skips the SendMessageTimeoutW probes entirely.
        assert_eq!(state.overview_icon_cache.get(&101), Some(&None));
    }

    #[test]
    fn test_icon_cache_evicted_on_destroy_kept_on_hidden() {
        use leopardwm_platform_win32::WindowEvent;
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        state.overview_icon_cache.insert(101, Some(0x1234));
        state.overview_icon_cache.insert(102, Some(0x5678));

        // Hidden (window may live on, e.g. close-to-tray): icon kept —
        // the shared HICON stays valid while the window exists.
        state.handle_window_event(WindowEvent::Hidden(102, 0));
        assert_eq!(state.overview_icon_cache.get(&102), Some(&Some(0x5678)));

        // Real destroy: the HICON dies with the window; a recycled HWND
        // must re-probe.
        state.handle_window_event(WindowEvent::Destroyed(101));
        assert!(!state.overview_icon_cache.contains_key(&101));
    }

    #[test]
    fn test_ghost_handled_window_excluded_from_live_previews() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        // 101 already holds a DWM thumbnail registration (ghost
        // animation); a second registration of the same source breaks on
        // some builds. handle_isize = 0 keeps Drop a no-op in tests.
        state.ghost_handles.insert(
            101,
            crate::state::GhostEntry::new(0, "Chrome_WidgetWin_1".into(), Rect::new(0, 0, 8, 8)),
        );

        let (_, model) = state.build_overview_model().expect("model");
        let card = |wid: u64| {
            model.rows[0]
                .cards
                .iter()
                .find(|c| c.window_id == wid)
                .unwrap()
        };
        assert!(!card(101).live, "ghost-handled window stays placeholder");
        assert!(card(102).live, "other windows stay live");
    }

    fn assert_float_before_tiles(row: &OverviewRow, float_id: u64) {
        let float = row.cards.iter().find(|c| c.window_id == float_id).unwrap();
        for tile in row.cards.iter().filter(|c| c.window_id != float_id) {
            assert!(
                float.rect.x + float.rect.width < tile.rect.x,
                "float {:?}, tile {:?}",
                float.rect,
                tile.rect
            );
        }
        assert!(float.rect.x >= row.panel.x + ROW_INNER_PAD);
        assert!(float.rect.x + float.rect.width <= row.panel.x + row.panel.width - ROW_INNER_PAD);
        assert!(float.rect.y >= row.label_strip.y + row.label_strip.height + ROW_INNER_PAD);
        assert!(float.rect.y + float.rect.height <= row.panel.y + row.panel.height - ROW_INNER_PAD);
    }

    #[test]
    fn float_group_packs_inactive_and_active_rows_and_preserves_real_origin() {
        let mut state = test_state();
        state.monitors.get_mut(&1).unwrap().work_area = Rect::new(300, 200, 1920, 1040);
        add_windows(&mut state, 0, &[101]);
        add_windows(&mut state, 1, &[201]);
        for idx in [0, 1] {
            let ws = &mut state.workspaces.get_mut(&1).unwrap()[idx];
            ws.set_scroll_offset(150.0);
            ws.add_floating(301 + idx as u64, Rect::new(400, 300, 500, 400))
                .unwrap();
        }
        let (_, model) = state.build_overview_model().unwrap();
        for (idx, row) in model.rows.iter().enumerate() {
            let wid = 301 + idx as u64;
            assert_float_before_tiles(row, wid);
            let float = row.cards.iter().find(|c| c.window_id == wid).unwrap();
            assert_eq!(float.from_rect, Some(Rect::new(100, 100, 500, 400)));
            let tile = &row.cards[0];
            let tile_width = tile.from_rect.unwrap().width;
            let float_scale = f64::from(float.rect.width + 2 * CARD_INSET) / 500.0;
            let tile_scale = f64::from(tile.rect.width + 2 * CARD_INSET) / f64::from(tile_width);
            assert!((float_scale - tile_scale).abs() < 0.005);
            assert_eq!(row.cards.last().unwrap().window_id, wid);
            assert_eq!(row.viewport.width, 0);
        }
    }

    #[test]
    fn focused_float_is_initial_selection_and_does_not_create_a_ring() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        state.workspaces.get_mut(&1).unwrap()[0]
            .add_floating(301, Rect::new(-2000, 100, 500, 400))
            .unwrap();
        state.previous_focused_hwnd = Some(301);
        let (_, model) = state.build_overview_model().unwrap();
        let row = &model.rows[0];
        assert_eq!(
            row.cards
                .iter()
                .filter(|c| c.selected)
                .map(|c| c.window_id)
                .collect::<Vec<_>>(),
            vec![301]
        );
        assert_eq!(row.viewport.width, 0);
        assert_float_before_tiles(row, 301);
    }

    #[test]
    fn float_group_keeps_separation_and_ring_clearance_for_overflow() {
        for scroll in [0.0, 2100.0] {
            let mut state = test_state();
            add_windows(&mut state, 0, &[101, 102, 103, 104]);
            let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
            ws.set_all_column_widths(1000);
            ws.set_scroll_offset(scroll);
            ws.add_floating(301, Rect::new(100, 100, 500, 400)).unwrap();
            let (_, model) = state.build_overview_model().unwrap();
            let row = &model.rows[0];
            assert_float_before_tiles(row, 301);
            assert!(row.viewport.width > 0);
            let float = row.cards.iter().find(|c| c.window_id == 301).unwrap();
            assert!(
                float.rect.x + float.rect.width <= row.viewport.x - model.accent_width as i32 - 4
            );
            let left_tiles = row
                .cards
                .iter()
                .filter(|c| c.window_id != 301 && c.rect.x + c.rect.width < row.viewport.x)
                .count();
            assert_eq!(left_tiles > 0, scroll > 0.0);
            if scroll == 0.0 {
                assert!(row
                    .cards
                    .iter()
                    .any(|c| c.window_id != 301 && c.rect.x > row.viewport.x + row.viewport.width));
            }
            for card in &row.cards {
                assert!(
                    card.rect.x >= row.panel.x
                        && card.rect.x + card.rect.width <= row.panel.x + row.panel.width
                );
            }
        }
    }

    #[test]
    fn float_only_workspace_preserves_vertical_offset() {
        let mut state = test_state();
        state.workspaces.get_mut(&1).unwrap()[0]
            .add_floating(301, Rect::new(100, 50, 500, 300))
            .unwrap();
        let (_, top) = state.build_overview_model().unwrap();
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        assert!(ws.update_floating(301, Rect::new(100, 600, 500, 300)));
        let (_, bottom) = state.build_overview_model().unwrap();
        assert!(top.rows[0].cards[0].rect.y < bottom.rows[0].cards[0].rect.y);
        assert_eq!(top.rows[0].viewport.width, 0);
        assert_eq!(bottom.rows[0].viewport.width, 0);
    }

    #[test]
    fn floats_are_sorted_packed_and_clamped_to_the_body() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101]);
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        for (id, rect) in [
            (305, Rect::new(100, 100, 500, 400)),
            (303, Rect::new(100, 100, 500, 400)),
            (302, Rect::new(100, -100, 500, 400)),
            (301, Rect::new(-100, 1200, 3000, 2000)),
        ] {
            ws.add_floating(id, rect).unwrap();
        }
        let (_, model) = state.build_overview_model().unwrap();
        let row = &model.rows[0];
        assert_eq!(
            row.cards.iter().map(|c| c.window_id).collect::<Vec<_>>(),
            vec![101, 301, 302, 303, 305]
        );
        for pair in row.cards[1..].windows(2) {
            assert!(pair[0].rect.x + pair[0].rect.width < pair[1].rect.x);
        }
        let last = row.cards.last().unwrap();
        let float_gap = row.cards[3].rect.x - (row.cards[2].rect.x + row.cards[2].rect.width);
        let group_gap = row.cards[0].rect.x - (last.rect.x + last.rect.width);
        assert!(
            group_gap >= 2 * float_gap,
            "group {group_gap}, float {float_gap}"
        );
        let oversized = row.cards[1].rect;
        let width = oversized.width + 2 * CARD_INSET;
        let height = oversized.height + 2 * CARD_INSET;
        assert!((2 * width - 3 * height).abs() <= 5);
        for card in &row.cards[1..] {
            assert!(card.rect.x >= row.panel.x + ROW_INNER_PAD);
            assert!(card.rect.x + card.rect.width <= row.panel.x + row.panel.width - ROW_INNER_PAD);
            assert!(card.rect.y >= row.label_strip.y + row.label_strip.height + ROW_INNER_PAD);
            assert!(
                card.rect.y + card.rect.height <= row.panel.y + row.panel.height - ROW_INNER_PAD
            );
        }
        assert_eq!(
            row.cards[1].from_rect,
            Some(Rect::new(-100, 1200, 3000, 2000))
        );
        assert!(row.cards[2].rect.y < row.cards[3].rect.y);
    }

    #[test]
    fn many_floats_stay_inside_panel_and_backdrop() {
        for with_tile in [false, true] {
            let mut state = test_state();
            state.monitors.get_mut(&1).unwrap().work_area = Rect::new(0, 0, 800, 600);
            if with_tile {
                add_windows(&mut state, 0, &[101]);
            }
            let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
            for id in 1000..1100 {
                ws.add_floating(id, Rect::new(0, 0, 100, 100)).unwrap();
            }
            let (_, model) = state.build_overview_model().unwrap();
            let row = &model.rows[0];
            assert_eq!(row.cards.len(), 100 + usize::from(with_tile));
            for card in &row.cards {
                for bounds in [row.panel, model.backdrop] {
                    assert!(
                        card.rect.x >= bounds.x
                            && card.rect.y >= bounds.y
                            && card.rect.x + card.rect.width <= bounds.x + bounds.width
                            && card.rect.y + card.rect.height <= bounds.y + bounds.height,
                        "card {:?} outside {:?} (with_tile={with_tile})",
                        card.rect,
                        bounds
                    );
                }
            }
        }
    }

    #[test]
    fn fullscreen_float_appears_once_with_viewport_origin() {
        let mut state = test_state();
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.add_floating(301, Rect::new(100, 150, 500, 400)).unwrap();
        ws.add_floating(302, Rect::new(300, 250, 600, 500)).unwrap();
        assert!(ws.toggle_fullscreen_window(301));
        let (_, model) = state
            .build_overview_model_with_selection(Some(301))
            .unwrap();
        let row = &model.rows[0];
        assert_eq!(
            row.cards.iter().map(|c| c.window_id).collect::<Vec<_>>(),
            vec![301, 302]
        );
        assert_eq!(row.cards[0].from_rect, Some(Rect::new(0, 0, 1920, 1040)));
        assert_float_before_tiles(row, 302);
    }

    #[test]
    fn fullscreen_and_multi_row_keep_floats_separate() {
        let mut state = test_state();
        add_windows(&mut state, 0, &[101, 102]);
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        assert!(ws.toggle_fullscreen());
        let fullscreen = ws.fullscreen_window_id().unwrap();
        ws.add_floating(301, Rect::new(100, 100, 500, 400)).unwrap();
        for selection in [None, Some(301)] {
            let (_, model) = state
                .build_overview_model_with_selection(selection)
                .unwrap();
            let row = &model.rows[0];
            assert_eq!(
                row.cards.iter().map(|c| c.window_id).collect::<Vec<_>>(),
                vec![fullscreen, 301]
            );
            assert_float_before_tiles(row, 301);
        }
        let other = if fullscreen == 101 { 102 } else { 101 };
        let (_, expanded) = state
            .build_overview_model_with_selection(Some(other))
            .unwrap();
        assert_eq!(expanded.rows[0].cards.len(), 3);
        assert_float_before_tiles(&expanded.rows[0], 301);
        let mut state = test_state();
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.set_row_layout(&[0.5, 0.5]);
        ws.insert_window_in_row(101, 0, Some(800)).unwrap();
        ws.insert_window_in_row(201, 1, Some(800)).unwrap();
        ws.add_floating(301, Rect::new(100, 100, 500, 400)).unwrap();
        let (_, model) = state.build_overview_model().unwrap();
        assert_float_before_tiles(&model.rows[0], 301);
    }

    #[test]
    fn test_multi_row_overview_uses_per_row_scroll_offset() {
        let mut state = test_state();
        {
            let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
            ws.set_row_layout(&[0.5, 0.5]);
            ws.insert_window_in_row(101, 0, Some(800)).unwrap();
            ws.insert_window_in_row(201, 1, Some(800)).unwrap();
            ws.insert_window_in_row(202, 1, Some(800)).unwrap();
            ws.set_scroll_offset_for_row(0, 0.0);
            ws.set_scroll_offset_for_row(1, 500.0);
        }

        let (_, model) = state.build_overview_model().expect("model");
        let card_101 = model.rows[0]
            .cards
            .iter()
            .find(|c| c.window_id == 101)
            .unwrap();
        let card_201 = model.rows[0]
            .cards
            .iter()
            .find(|c| c.window_id == 201)
            .unwrap();
        // Both windows are at column 0 in their respective rows, but row 1 is
        // scrolled by 500px, so card 201's on-screen from_rect.x is 500px left of card 101's.
        assert_eq!(
            card_201.from_rect.unwrap().x,
            card_101.from_rect.unwrap().x - 500
        );
    }

    #[test]
    fn test_all_monitors_overview_builds_per_monitor_models_and_skips_empty() {
        let mut config = Config::default();
        config.overview.all_monitors = true;
        let mut state = AppState::new_with_config(
            config,
            vec![
                MonitorInfo {
                    monitor_path: None,
                    id: 1,
                    rect: Rect::new(0, 0, 1920, 1080),
                    work_area: Rect::new(0, 0, 1920, 1040),
                    is_primary: true,
                    device_name: "DISPLAY1".to_string(),
                    scale_factor: 1.0,
                },
                MonitorInfo {
                    monitor_path: None,
                    id: 2,
                    rect: Rect::new(1920, 0, 2560, 1440),
                    work_area: Rect::new(1920, 0, 2560, 1400),
                    is_primary: false,
                    device_name: "DISPLAY2".to_string(),
                    scale_factor: 1.0,
                },
                MonitorInfo {
                    monitor_path: None,
                    id: 3,
                    rect: Rect::new(-1920, 0, 1920, 1080),
                    work_area: Rect::new(-1920, 0, 1920, 1040),
                    is_primary: false,
                    device_name: "DISPLAY3".to_string(),
                    scale_factor: 1.0,
                },
            ],
        );
        state
            .ensure_workspace_exists(1, 0)
            .unwrap()
            .insert_window(101, None)
            .unwrap();
        state
            .ensure_workspace_exists(2, 1)
            .unwrap()
            .insert_window(202, None)
            .unwrap();

        let entries = state.build_overview_models_for_all_monitors();
        assert_eq!(entries.len(), 2, "empty monitor 3 should be omitted");
        assert_eq!(entries[0].0, 1);
        assert_eq!(entries[0].1, Rect::new(0, 0, 1920, 1040));
        assert_eq!(entries[0].2.rows.len(), 1);
        assert_eq!(entries[0].2.rows[0].cards[0].window_id, 101);

        assert_eq!(entries[1].0, 2);
        assert_eq!(entries[1].1, Rect::new(1920, 0, 2560, 1400));
        assert_eq!(entries[1].2.rows.len(), 1);
        assert_eq!(entries[1].2.rows[0].workspace_index, 1);
        assert_eq!(entries[1].2.rows[0].cards[0].window_id, 202);
    }

    #[test]
    fn test_all_monitors_show_overview_opens_when_only_secondary_has_windows() {
        let mut config = Config::default();
        config.overview.all_monitors = true;
        let mut state = AppState::new_with_config(
            config,
            vec![
                MonitorInfo {
                    monitor_path: None,
                    id: 1,
                    rect: Rect::new(0, 0, 1920, 1080),
                    work_area: Rect::new(0, 0, 1920, 1040),
                    is_primary: true,
                    device_name: "DISPLAY1".to_string(),
                    scale_factor: 1.0,
                },
                MonitorInfo {
                    monitor_path: None,
                    id: 2,
                    rect: Rect::new(1920, 0, 1920, 1080),
                    work_area: Rect::new(1920, 0, 1920, 1040),
                    is_primary: false,
                    device_name: "DISPLAY2".to_string(),
                    scale_factor: 1.0,
                },
            ],
        );
        state.focused_monitor = 1;
        state
            .ensure_workspace_exists(2, 0)
            .unwrap()
            .insert_window(201, None)
            .unwrap();

        state.show_overview();
        assert!(
            state.overview_open,
            "all_monitors overview should open even when focused monitor has no windows"
        );
    }

    #[test]
    fn test_overview_all_monitors_config_defaults_false_and_parses_true() {
        assert!(!Config::default().overview.all_monitors);
        let parsed: Config = toml::from_str("[overview]\nall_monitors = true\n").unwrap();
        assert!(parsed.overview.all_monitors);
    }

    #[test]
    fn test_apply_config_closes_overview_when_all_monitors_changes() {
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
        state
            .ensure_workspace_exists(1, 0)
            .unwrap()
            .insert_window(101, None)
            .unwrap();
        state.show_overview();
        assert!(state.overview_open);

        // Reload with unchanged all_monitors leaves Overview open.
        let same = Config::default();
        state.apply_config(same);
        assert!(state.overview_open);

        // Reload toggling all_monitors off -> on closes Overview.
        let mut enabled = Config::default();
        enabled.overview.all_monitors = true;
        state.apply_config(enabled.clone());
        assert!(!state.overview_open);

        // Reopen with all_monitors = true: unchanged reload stays open,
        // toggling back on -> off closes Overview.
        state.show_overview();
        assert!(state.overview_open);
        state.apply_config(enabled);
        assert!(state.overview_open);
        state.apply_config(Config::default());
        assert!(!state.overview_open);
    }

    #[test]
    fn test_all_monitors_secondary_previews_use_secondary_work_area_for_auto_and_full_width() {
        let mut config = Config::default();
        config.overview.all_monitors = true;
        config.layout.auto_column_width = true;
        config.layout.auto_column_widths = [0.6, 0.5, 1.0 / 3.0];
        config.layout.single_column_full_width = false;
        config.layout.gap = 0;
        config.layout.outer_gap_left = 0;
        config.layout.outer_gap_right = 0;
        config.layout.outer_gap_top = 0;
        config.layout.outer_gap_bottom = 0;
        let mut state = AppState::new_with_config(
            config.clone(),
            vec![
                MonitorInfo {
                    monitor_path: None,
                    id: 1,
                    rect: Rect::new(0, 0, 1920, 1080),
                    work_area: Rect::new(0, 0, 1920, 1040),
                    is_primary: true,
                    device_name: "DISPLAY1".to_string(),
                    scale_factor: 1.0,
                },
                MonitorInfo {
                    monitor_path: None,
                    id: 2,
                    rect: Rect::new(1920, 0, 1080, 1920),
                    work_area: Rect::new(1920, 0, 1080, 1880),
                    is_primary: false,
                    device_name: "DISPLAY2".to_string(),
                    scale_factor: 1.0,
                },
            ],
        );
        state
            .ensure_workspace_exists(1, 0)
            .unwrap()
            .insert_window(101, None)
            .unwrap();
        let secondary_ws = state.ensure_workspace_exists(2, 0).unwrap();
        secondary_ws.set_outer_gaps(0, 0, 0, 0);
        secondary_ws.set_gap(0);
        secondary_ws.insert_window(201, None).unwrap();
        secondary_ws.auto_size_columns(1080, Some(config.layout.auto_column_widths));

        let entries = state.build_overview_models_for_all_monitors();
        let (_, rect, model) = entries.iter().find(|(m, _, _)| *m == 2).unwrap();
        assert_eq!(*rect, Rect::new(1920, 0, 1080, 1880));
        let card = &model.rows[0].cards[0];
        let auto_aspect = f64::from(card.rect.width) / f64::from(card.rect.height);
        let expected_auto = (1080.0 * 0.6) / 1880.0;
        assert!(
            (auto_aspect - expected_auto).abs() < 0.05,
            "auto_column_width secondary aspect {auto_aspect:.3} != {expected_auto:.3}"
        );

        // Enabling single_column_full_width overrides the lone column width
        // to the secondary monitor's full work area width, not the primary's.
        let mut full_config = config;
        full_config.layout.single_column_full_width = true;
        state.apply_config(full_config);
        let entries = state.build_overview_models_for_all_monitors();
        let (_, _, model) = entries.iter().find(|(m, _, _)| *m == 2).unwrap();
        let card = &model.rows[0].cards[0];
        let full_aspect = f64::from(card.rect.width) / f64::from(card.rect.height);
        let expected_full = 1080.0 / 1880.0;
        assert!(
            (full_aspect - expected_full).abs() < 0.05,
            "single_column_full_width secondary aspect {full_aspect:.3} != {expected_full:.3}"
        );
    }

    #[test]
    fn test_grid_overview_prepares_auto_widths_for_stale_secondary_inactive_workspace() {
        let mut config = Config::default();
        config.overview.all_monitors = true;
        config.layout.auto_column_width = true;
        config.layout.auto_column_widths = [0.6, 0.5, 1.0 / 3.0];
        config.layout.single_column_full_width = false;
        config.layout.gap = 0;
        config.layout.outer_gap_left = 0;
        config.layout.outer_gap_right = 0;
        config.layout.outer_gap_top = 0;
        config.layout.outer_gap_bottom = 0;
        let mut state = AppState::new_with_config(
            config,
            vec![
                MonitorInfo {
                    monitor_path: None,
                    id: 1,
                    rect: Rect::new(0, 0, 1920, 1080),
                    work_area: Rect::new(0, 0, 1920, 1040),
                    is_primary: true,
                    device_name: "DISPLAY1".to_string(),
                    scale_factor: 1.0,
                },
                MonitorInfo {
                    monitor_path: None,
                    id: 2,
                    rect: Rect::new(1920, 0, 1080, 1920),
                    work_area: Rect::new(1920, 0, 1080, 1880),
                    is_primary: false,
                    device_name: "DISPLAY2".to_string(),
                    scale_factor: 1.0,
                },
            ],
        );
        state
            .ensure_workspace_exists(1, 0)
            .unwrap()
            .insert_window(101, None)
            .unwrap();
        state
            .ensure_workspace_exists(2, 0)
            .unwrap()
            .insert_window(201, None)
            .unwrap();
        let secondary_inactive = state.ensure_workspace_exists(2, 1).unwrap();
        secondary_inactive.set_outer_gaps(0, 0, 0, 0);
        secondary_inactive.set_gap(0);
        secondary_inactive.insert_window(202, Some(200)).unwrap();

        let entries = state.build_overview_models_for_all_monitors();
        let (_, _, model) = entries.iter().find(|(m, _, _)| *m == 2).unwrap();
        let inactive_row = model.rows.iter().find(|r| r.workspace_index == 1).unwrap();
        assert!(!inactive_row.is_active);
        let card = &inactive_row.cards[0];
        let aspect = f64::from(card.rect.width) / f64::from(card.rect.height);
        let expected = (1080.0 * 0.6) / 1880.0;
        assert!(
            (aspect - expected).abs() < 0.05,
            "stale secondary inactive workspace aspect {aspect:.3} != {expected:.3}"
        );
    }
}
