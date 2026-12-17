//! Physical presentation for tiled HWNDs at shared monitor edges.
//!
//! Logical layout (requested widths, membership, scroll) stays unchanged.
//! Applications retain their full geometry by default, including where it bleeds
//! onto an adjacent monitor. Park mode instead moves whole fitting columns away
//! when they overlap another monitor or leave their owner. Decorations use the
//! shared projection below to remain clipped at protected owner edges.

use crate::config::OffscreenMode;
use crate::state::*;
use leopardwm_core_layout::{Rect, Visibility, WindowPlacement};
use leopardwm_platform_win32::{MonitorId, MonitorInfo, PlacementLanding, RawRect};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use tracing::{debug, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ConstrainedAxes {
    pub left: bool,
    pub right: bool,
    pub top: bool,
    pub bottom: bool,
}

impl ConstrainedAxes {
    fn any(self) -> bool {
        self.left || self.right || self.top || self.bottom
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhysicalDecision {
    Unchanged,
    Constrained { rect: Rect },
    Parked { rect: Rect },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PhysicalKind {
    Unchanged,
    Parked,
}

#[derive(Debug, Clone)]
pub(crate) struct PhysicalPresentation {
    pub physical: WindowPlacement,
    pub kind: PhysicalKind,
    pub request_id: u64,
    pub invalidation_id: u64,
    pub confirmed: bool,
    pub actual_visible_rect: Option<Rect>,
}

fn i32_sat(value: i64) -> i32 {
    value.clamp(i32::MIN as i64, i32::MAX as i64) as i32
}

fn edge_end(origin: i32, extent: i32) -> i64 {
    origin as i64 + extent as i64
}

fn overlap_len(a0: i64, a1: i64, b0: i64, b1: i64) -> i64 {
    a1.min(b1).saturating_sub(a0.max(b0)).max(0)
}

fn rects_equal(a: Rect, b: Rect) -> bool {
    a.x == b.x && a.y == b.y && a.width == b.width && a.height == b.height
}

pub(crate) fn rects_overlap_positive(a: Rect, b: Rect) -> bool {
    overlap_len(
        a.x as i64,
        edge_end(a.x, a.width),
        b.x as i64,
        edge_end(b.x, b.width),
    ) > 0
        && overlap_len(
            a.y as i64,
            edge_end(a.y, a.height),
            b.y as i64,
            edge_end(b.y, b.height),
        ) > 0
}

#[derive(Clone, Copy)]
enum SharedEdge {
    Left,
    Right,
    Top,
    Bottom,
}

fn exact_touching_edge(owner: Rect, neighbor: Rect) -> Option<SharedEdge> {
    let ox0 = owner.x as i64;
    let ox1 = edge_end(owner.x, owner.width);
    let oy0 = owner.y as i64;
    let oy1 = edge_end(owner.y, owner.height);
    let nx0 = neighbor.x as i64;
    let nx1 = edge_end(neighbor.x, neighbor.width);
    let ny0 = neighbor.y as i64;
    let ny1 = edge_end(neighbor.y, neighbor.height);
    let y_span = overlap_len(oy0, oy1, ny0, ny1);
    let x_span = overlap_len(ox0, ox1, nx0, nx1);
    if nx0 == ox1 && y_span > 0 {
        Some(SharedEdge::Right)
    } else if nx1 == ox0 && y_span > 0 {
        Some(SharedEdge::Left)
    } else if ny0 == oy1 && x_span > 0 {
        Some(SharedEdge::Bottom)
    } else if ny1 == oy0 && x_span > 0 {
        Some(SharedEdge::Top)
    } else {
        None
    }
}

pub(crate) fn topology_signature(
    monitors: &HashMap<MonitorId, MonitorInfo>,
) -> Vec<(MonitorId, i32, i32, i32, i32, u32)> {
    let mut signature: Vec<_> = monitors
        .iter()
        .map(|(id, monitor)| {
            (
                *id,
                monitor.rect.x,
                monitor.rect.y,
                monitor.rect.width,
                monitor.rect.height,
                (monitor.scale_factor * 1000.0).round() as u32,
            )
        })
        .collect();
    signature.sort_unstable();
    signature
}

pub(crate) fn monitor_rects(monitors: &HashMap<MonitorId, MonitorInfo>) -> Vec<Rect> {
    monitors.values().map(|monitor| monitor.rect).collect()
}

pub(crate) fn union_rects(a: Rect, b: Rect) -> Rect {
    let x0 = (a.x as i64).min(b.x as i64);
    let y0 = (a.y as i64).min(b.y as i64);
    let x1 = edge_end(a.x, a.width).max(edge_end(b.x, b.width));
    let y1 = edge_end(a.y, a.height).max(edge_end(b.y, b.height));
    Rect::new(i32_sat(x0), i32_sat(y0), i32_sat(x1 - x0), i32_sat(y1 - y0))
}

pub(crate) fn tab_strip_rect(window: Rect, strip_height: i32, bottom_gap: i32) -> Rect {
    Rect::new(
        window.x,
        window
            .y
            .saturating_sub(strip_height.max(0))
            .saturating_sub(bottom_gap.max(0)),
        window.width,
        strip_height.max(0),
    )
}

pub(crate) fn expand_border_overlay(content: Rect, border_width: u32, outside: bool) -> Rect {
    let bw = border_width as i32;
    if outside {
        let rx = content.x.saturating_add(1);
        let ry = content.y.saturating_add(1);
        let tw = (content.width - 2).max(0);
        let th = (content.height - 2).max(0);
        Rect::new(
            rx.saturating_sub(bw),
            ry.saturating_sub(bw),
            tw.saturating_add(2 * bw),
            th.saturating_add(2 * bw),
        )
    } else {
        content
    }
}

/// Project `window` onto `owner` only at exactly-touching neighbor edges.
///
/// Always derived from the original rectangle; never from a previous clip.
pub(crate) fn project_physical_rect(
    window: Rect,
    owner: Rect,
    monitor_rects: &[Rect],
) -> PhysicalDecision {
    if window.width <= 0 || window.height <= 0 {
        return PhysicalDecision::Unchanged;
    }

    let mut left = window.x as i64;
    let mut right = edge_end(window.x, window.width);
    let mut top = window.y as i64;
    let mut bottom = edge_end(window.y, window.height);
    let mut axes = ConstrainedAxes::default();

    for neighbor in monitor_rects {
        if rects_equal(*neighbor, owner) {
            continue;
        }
        let Some(edge) = exact_touching_edge(owner, *neighbor) else {
            continue;
        };
        if !rects_overlap_positive(window, *neighbor) {
            continue;
        }
        match edge {
            SharedEdge::Right => {
                let owner_right = edge_end(owner.x, owner.width);
                if right > owner_right {
                    right = owner_right;
                    axes.right = true;
                }
            }
            SharedEdge::Left => {
                let owner_left = owner.x as i64;
                if left < owner_left {
                    left = owner_left;
                    axes.left = true;
                }
            }
            SharedEdge::Bottom => {
                let owner_bottom = edge_end(owner.y, owner.height);
                if bottom > owner_bottom {
                    bottom = owner_bottom;
                    axes.bottom = true;
                }
            }
            SharedEdge::Top => {
                let owner_top = owner.y as i64;
                if top < owner_top {
                    top = owner_top;
                    axes.top = true;
                }
            }
        }
    }

    if !axes.any() {
        return PhysicalDecision::Unchanged;
    }

    let width = right - left;
    let height = bottom - top;
    if width <= 0 || height <= 0 {
        return PhysicalDecision::Parked {
            rect: offscreen_park_rect(window, monitor_rects, (0, 0, 0, 0)),
        };
    }

    let rect = Rect::new(i32_sat(left), i32_sat(top), i32_sat(width), i32_sat(height));
    if rects_equal(rect, window) {
        PhysicalDecision::Unchanged
    } else {
        PhysicalDecision::Constrained { rect }
    }
}

/// Pick a recoverable frame-space parking location that clears every monitor.
///
/// Both coordinates remain at or beyond the shared MoveOffScreen sentinel, so
/// no-state recovery retains its narrow ownership test. The caller supplies
/// visible-to-frame insets because the native move targets the outer frame.
/// The returned origin is frame-space; dimensions retain the visible size.
/// If an extreme virtual-desktop geometry cannot be represented, final native
/// readback leaves the placement unconfirmed instead of treating it as safe.
pub(crate) fn offscreen_park_rect(
    window: Rect,
    monitor_rects: &[Rect],
    insets: (i32, i32, i32, i32),
) -> Rect {
    const SENTINEL: i64 = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD as i64;
    let (left, top, right, bottom) = insets;
    let outer_width =
        i64::from(left.max(0)) + i64::from(window.width.max(1)) + i64::from(right.max(0));
    let outer_height =
        i64::from(top.max(0)) + i64::from(window.height.max(1)) + i64::from(bottom.max(0));
    let x = monitor_rects
        .iter()
        .map(|monitor| i64::from(monitor.x) - outer_width)
        .min()
        .unwrap_or(SENTINEL)
        .min(SENTINEL);
    let y = monitor_rects
        .iter()
        .map(|monitor| i64::from(monitor.y) - outer_height)
        .min()
        .unwrap_or(SENTINEL)
        .min(SENTINEL);
    Rect::new(i32_sat(x), i32_sat(y), window.width, window.height)
}

fn park_rect_with_native_insets(
    window: Rect,
    monitor_rects: &[Rect],
    native_insets: impl FnOnce() -> (i32, i32, i32, i32),
) -> Rect {
    let sentinel = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD;
    // The platform's frame-inset reader rejects values above 64 px per edge.
    const MAX_COMBINED_INSET: i64 = 2 * 64;
    let max_outer_width = i64::from(window.width.max(1)) + MAX_COMBINED_INSET;
    let max_outer_height = i64::from(window.height.max(1)) + MAX_COMBINED_INSET;
    if monitor_rects.iter().all(|monitor| {
        i64::from(monitor.x) - max_outer_width >= i64::from(sentinel)
            && i64::from(monitor.y) - max_outer_height >= i64::from(sentinel)
    }) {
        return Rect::new(sentinel, sentinel, window.width, window.height);
    }
    offscreen_park_rect(window, monitor_rects, native_insets())
}

pub(crate) fn park_offscreen_avoiding_neighbors(
    placements: &mut [WindowPlacement],
    owner_id: MonitorId,
    monitors: &HashMap<MonitorId, MonitorInfo>,
    mode: OffscreenMode,
) {
    if !monitors.contains_key(&owner_id) {
        return;
    }
    let rects = monitor_rects(monitors);
    for placement in placements.iter_mut() {
        if placement.visibility == Visibility::Visible {
            continue;
        }
        let bleeds = monitors
            .iter()
            .filter(|(id, _)| **id != owner_id)
            .any(|(_, monitor)| placement.rect.intersects(&monitor.rect));
        if mode == OffscreenMode::Park || bleeds {
            placement.rect = park_rect_with_native_insets(placement.rect, &rects, || {
                native_insets(placement.window_id)
            });
        }
    }
}

fn physical_from_decision(logical: WindowPlacement, decision: PhysicalDecision) -> WindowPlacement {
    match decision {
        PhysicalDecision::Parked { rect } => WindowPlacement {
            rect,
            visibility: Visibility::OffScreenRight,
            ..logical
        },
        PhysicalDecision::Unchanged | PhysicalDecision::Constrained { .. } => logical,
    }
}

fn decide_physical_rect(
    window: Rect,
    owner: Rect,
    monitor_rects: &[Rect],
    native_insets: impl FnOnce() -> (i32, i32, i32, i32),
) -> PhysicalDecision {
    match project_physical_rect(window, owner, monitor_rects) {
        PhysicalDecision::Parked { .. } => PhysicalDecision::Parked {
            rect: park_rect_with_native_insets(window, monitor_rects, native_insets),
        },
        PhysicalDecision::Unchanged | PhysicalDecision::Constrained { .. } => {
            PhysicalDecision::Unchanged
        }
    }
}

pub(crate) fn parking_clears_monitors(actual: Rect, monitor_rects: &[Rect]) -> bool {
    !monitor_rects
        .iter()
        .any(|monitor| actual.intersects(monitor))
}

fn native_insets(window_id: u64) -> (i32, i32, i32, i32) {
    #[cfg(test)]
    {
        let _ = window_id;
        (0, 0, 0, 0)
    }
    #[cfg(not(test))]
    {
        leopardwm_platform_win32::get_window_invisible_insets(window_id)
    }
}

pub(crate) fn landing_origin_drift(landing: &PlacementLanding) -> Option<(i32, i32)> {
    if landing.failed || landing.unreadable {
        return None;
    }
    if landing.requested_visibility != Visibility::Visible {
        return None;
    }
    let actual = landing.actual_visible_rect?;
    let dx = actual.x - landing.requested_rect.x;
    let dy = actual.y - landing.requested_rect.y;
    if dx.abs() > 2 || dy.abs() > 2 {
        Some((dx, dy))
    } else {
        None
    }
}

fn derived_landed_frame_insets(
    actual_outer: Option<RawRect>,
    actual_visible: Option<RawRect>,
) -> Option<(i64, i64, i64, i64)> {
    let outer = actual_outer?;
    let visible = actual_visible?;
    Some((
        i64::from(visible.x) - i64::from(outer.x),
        i64::from(visible.y) - i64::from(outer.y),
        i64::from(outer.x) + outer.width - i64::from(visible.x) - visible.width,
        i64::from(outer.y) + outer.height - i64::from(visible.y) - visible.height,
    ))
}

fn raw_rect_debug(rect: RawRect) -> String {
    format!(
        "Rect {{ x: {}, y: {}, width: {}, height: {} }}",
        rect.x, rect.y, rect.width, rect.height
    )
}

fn optional_debug<T: std::fmt::Debug>(value: Option<T>) -> String {
    value.map_or_else(|| "unavailable".to_owned(), |value| format!("{value:?}"))
}

pub(crate) fn drift_warning(
    kind: PhysicalKind,
    confirmed: bool,
    skipped: bool,
    landing: &PlacementLanding,
) -> Option<(i32, i32, Rect)> {
    if !matches!(kind, PhysicalKind::Unchanged) || !confirmed || skipped {
        return None;
    }
    let (dx, dy) = landing_origin_drift(landing)?;
    Some((dx, dy, landing.actual_visible_rect?))
}

impl AppState {
    pub(crate) fn bump_physical_invalidation(&self) -> u64 {
        self.physical_invalidation_id.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub(crate) fn clear_physical_window_state(&mut self, window_id: u64) {
        self.last_physical_presentations.remove(&window_id);
        self.pending_physical_presentations.remove(&window_id);
        self.bump_physical_invalidation();
    }

    pub(crate) fn owner_id_for_window(&self, window_id: u64) -> Option<MonitorId> {
        self.find_window_workspace(window_id)
            .map(|(monitor_id, _)| monitor_id)
            .or_else(|| {
                self.layout_transition.as_ref().and_then(|transition| {
                    transition
                        .exit_provenance
                        .get(&window_id)
                        .map(|provenance| provenance.owner)
                })
            })
    }

    pub(crate) fn native_window_is_maximized(&self, window_id: u64) -> bool {
        #[cfg(test)]
        if let Some(maximized) = self.injected_window_maximized.get(&window_id) {
            return *maximized;
        }
        leopardwm_platform_win32::is_window_maximized(window_id)
    }

    pub(crate) fn exit_projection_eligible(&self, window_id: u64) -> bool {
        if self.is_application_fullscreen(window_id)
            || self.native_window_is_maximized(window_id)
            || self
                .drag_state
                .as_ref()
                .is_some_and(|drag| drag.is_tiled && drag.hwnd == window_id)
        {
            return false;
        }

        self.find_window_workspace(window_id)
            .and_then(|(monitor_id, ws_idx)| {
                self.workspaces
                    .get(&monitor_id)
                    .and_then(|workspaces| workspaces.get(ws_idx))
            })
            .is_some_and(|workspace| {
                !workspace.is_floating(window_id)
                    && workspace.fullscreen_window_id() != Some(window_id)
            })
    }

    fn is_projection_exempt(&self, placement: &WindowPlacement) -> bool {
        if placement.visibility != Visibility::Visible || placement.column_index == usize::MAX {
            return true;
        }
        if self.is_application_fullscreen(placement.window_id)
            || self.native_window_is_maximized(placement.window_id)
            || self
                .drag_state
                .as_ref()
                .is_some_and(|drag| drag.is_tiled && drag.hwnd == placement.window_id)
        {
            return true;
        }

        if let Some(provenance) = self
            .layout_transition
            .as_ref()
            .and_then(|transition| transition.exit_provenance.get(&placement.window_id))
        {
            return !provenance.eligible;
        }

        self.find_window_workspace(placement.window_id)
            .and_then(|(monitor_id, ws_idx)| {
                self.workspaces
                    .get(&monitor_id)
                    .and_then(|workspaces| workspaces.get(ws_idx))
            })
            .is_some_and(|workspace| {
                workspace.is_floating(placement.window_id)
                    || workspace.fullscreen_window_id() == Some(placement.window_id)
            })
    }

    fn current_pending_physical_presentation(
        &self,
        window_id: u64,
    ) -> Option<&PhysicalPresentation> {
        let presentation = self.pending_physical_presentations.get(&window_id)?;
        (self.inflight_request_id == Some(presentation.request_id)
            && self.pending_physical_request_id == presentation.request_id
            && self.pending_physical_invalidation_id == presentation.invalidation_id)
            .then_some(presentation)
    }

    pub(crate) fn current_physical_visibility(&self, window_id: u64) -> Option<Visibility> {
        self.current_pending_physical_presentation(window_id)
            .or_else(|| self.last_physical_presentations.get(&window_id))
            .map(|presentation| presentation.physical.visibility)
    }

    pub(crate) fn expected_physical_rect(&self, window_id: u64) -> Option<Rect> {
        self.current_pending_physical_presentation(window_id)
            .or_else(|| self.last_physical_presentations.get(&window_id))
            .map(|presentation| presentation.physical.rect)
    }

    pub(crate) fn is_physically_parked(&self, window_id: u64) -> bool {
        self.current_pending_physical_presentation(window_id)
            .or_else(|| self.last_physical_presentations.get(&window_id))
            .is_some_and(|presentation| presentation.kind == PhysicalKind::Parked)
    }

    pub(crate) fn physical_landing_is_safe_to_expose(&self, window_id: u64) -> bool {
        self.physical_invalidation_id.load(Ordering::SeqCst)
            == self.last_applied_physical_invalidation
            && self
                .last_physical_presentations
                .get(&window_id)
                .is_some_and(|presentation| {
                    presentation.confirmed && presentation.kind != PhysicalKind::Parked
                })
    }

    pub(crate) fn acknowledged_visible_rect(&self, window_id: u64) -> Option<Rect> {
        if self
            .current_pending_physical_presentation(window_id)
            .is_some()
            || !self.physical_landing_is_safe_to_expose(window_id)
        {
            return None;
        }
        self.last_physical_presentations
            .get(&window_id)?
            .actual_visible_rect
    }

    pub(crate) fn repark_interpolated_nonvisible(&self, placements: &mut [WindowPlacement]) {
        if self.config.layout.offscreen_mode != OffscreenMode::Park {
            return;
        }
        for placement in placements {
            if placement.visibility == Visibility::Visible {
                continue;
            }
            if let Some(owner_id) = self.owner_id_for_window(placement.window_id) {
                park_offscreen_avoiding_neighbors(
                    std::slice::from_mut(placement),
                    owner_id,
                    &self.monitors,
                    OffscreenMode::Park,
                );
            }
        }
    }

    fn is_transition_exit(&self, window_id: u64) -> bool {
        self.layout_transition
            .as_ref()
            .is_some_and(|transition| transition.exit_rects.contains_key(&window_id))
    }

    pub(crate) fn park_mode_requires_parking(
        &self,
        rect: Rect,
        owner_id: MonitorId,
        owner: Rect,
    ) -> bool {
        !rects_overlap_positive(rect, owner)
            || self
                .monitors
                .iter()
                .any(|(id, monitor)| *id != owner_id && rects_overlap_positive(rect, monitor.rect))
    }

    pub(crate) fn apply_physical_projection(
        &mut self,
        placements: Vec<WindowPlacement>,
    ) -> Vec<WindowPlacement> {
        let request_id = self.physical_request_seq.wrapping_add(1);
        self.physical_request_seq = request_id;
        self.physical_dispatch_request_id
            .store(request_id, Ordering::SeqCst);
        let invalidation_id = self.physical_invalidation_id.load(Ordering::SeqCst);
        self.inflight_request_id = Some(request_id);
        let rects = monitor_rects(&self.monitors);
        let mut presentations = HashMap::new();
        let mut physical = Vec::with_capacity(placements.len());
        let mut columns = HashMap::new();
        if self.config.layout.offscreen_mode == OffscreenMode::Park {
            for placement in &placements {
                if placement.visibility != Visibility::Visible
                    || placement.column_index == usize::MAX
                    || placement.rect.width <= 0
                    || placement.rect.height <= 0
                    || self.is_transition_exit(placement.window_id)
                {
                    continue;
                }
                let Some((owner_id, workspace)) = self.find_window_workspace(placement.window_id)
                else {
                    continue;
                };
                if self.workspaces[&owner_id][workspace].is_animating_for_row(placement.row_index) {
                    continue;
                }
                let Some(owner) = self.monitors.get(&owner_id).map(|monitor| monitor.rect) else {
                    continue;
                };
                let entry = columns
                    .entry((
                        owner_id,
                        workspace,
                        placement.row_index,
                        placement.column_index,
                    ))
                    .or_insert((false, false));
                entry.0 |=
                    placement.rect.width > owner.width || placement.rect.height > owner.height;
                entry.1 |= !self.is_projection_exempt(placement)
                    && self.park_mode_requires_parking(placement.rect, owner_id, owner);
            }
        }

        for logical in placements {
            if logical.visibility == Visibility::Visible
                && (logical.rect.width <= 0 || logical.rect.height <= 0)
            {
                continue;
            }
            let Some(owner_id) = self.owner_id_for_window(logical.window_id) else {
                physical.push(logical);
                continue;
            };
            let Some(owner) = self.monitors.get(&owner_id).map(|monitor| monitor.rect) else {
                physical.push(logical);
                continue;
            };
            let should_park = if self.config.layout.offscreen_mode == OffscreenMode::Park {
                if self.is_transition_exit(logical.window_id) {
                    // Synthetic exit placements do not retain their source column indices.
                    logical.rect.width <= owner.width
                        && logical.rect.height <= owner.height
                        && self.park_mode_requires_parking(logical.rect, owner_id, owner)
                } else {
                    self.find_window_workspace(logical.window_id)
                        .and_then(|(_, workspace)| {
                            columns.get(&(
                                owner_id,
                                workspace,
                                logical.row_index,
                                logical.column_index,
                            ))
                        })
                        .is_some_and(|&(oversized, park)| !oversized && park)
                }
            } else {
                false
            };
            let decision = if self.is_projection_exempt(&logical) {
                PhysicalDecision::Unchanged
            } else if should_park {
                PhysicalDecision::Parked {
                    rect: park_rect_with_native_insets(logical.rect, &rects, || {
                        native_insets(logical.window_id)
                    }),
                }
            } else {
                decide_physical_rect(logical.rect, owner, &rects, || {
                    native_insets(logical.window_id)
                })
            };
            let physical_placement = physical_from_decision(logical.clone(), decision);
            presentations.insert(
                logical.window_id,
                PhysicalPresentation {
                    physical: physical_placement.clone(),
                    kind: if matches!(decision, PhysicalDecision::Parked { .. }) {
                        PhysicalKind::Parked
                    } else {
                        PhysicalKind::Unchanged
                    },
                    request_id,
                    invalidation_id,
                    confirmed: false,
                    actual_visible_rect: None,
                },
            );
            physical.push(physical_placement);
        }

        self.pending_physical_presentations = presentations.clone();
        self.inflight_origins.clear();
        self.inflight_origins.insert(request_id, presentations);
        self.pending_physical_request_id = request_id;
        self.pending_physical_invalidation_id = invalidation_id;
        physical
    }

    pub(crate) fn abandon_physical_request(&mut self, request_id: u64, invalidation_id: u64) {
        if request_id == 0
            || self.pending_physical_request_id != request_id
            || self.pending_physical_invalidation_id != invalidation_id
        {
            return;
        }

        if let Some(mut origins) = self.inflight_origins.remove(&request_id) {
            if !origins.is_empty() {
                for presentation in origins.values_mut() {
                    presentation.confirmed = false;
                }
                self.last_physical_presentations = origins;
                self.last_applied_physical_invalidation =
                    self.physical_invalidation_id.load(Ordering::SeqCst);
                self.last_topology_signature = topology_signature(&self.monitors);
            }
        }
        if self.inflight_request_id == Some(request_id) {
            self.inflight_request_id = None;
        }
        self.pending_physical_presentations.clear();
        self.pending_physical_request_id = 0;
        self.pending_physical_invalidation_id = 0;
    }

    pub(crate) fn physical_request_ids(&self) -> (u64, u64) {
        (
            self.pending_physical_request_id,
            self.pending_physical_invalidation_id,
        )
    }

    pub(crate) fn physical_result_matches_inflight(
        &self,
        request_id: u64,
        invalidation_id: u64,
    ) -> bool {
        request_id == self.pending_physical_request_id
            && invalidation_id == self.pending_physical_invalidation_id
            && (request_id == 0 || self.inflight_request_id == Some(request_id))
    }

    pub(crate) fn physical_result_is_current(&self, request_id: u64, invalidation_id: u64) -> bool {
        self.physical_result_matches_inflight(request_id, invalidation_id)
            && invalidation_id == self.physical_invalidation_id.load(Ordering::SeqCst)
    }

    pub(crate) fn allows_core_size_feedback(&self, request_id: u64, window_id: u64) -> bool {
        let Some(origin) = self
            .inflight_origins
            .get(&request_id)
            .and_then(|origins| origins.get(&window_id))
        else {
            return true;
        };

        matches!(origin.kind, PhysicalKind::Unchanged)
    }

    pub(crate) fn physical_fast_path_ok(&self) -> bool {
        self.physical_invalidation_id.load(Ordering::SeqCst)
            == self.last_applied_physical_invalidation
            && topology_signature(&self.monitors) == self.last_topology_signature
            && self
                .last_physical_presentations
                .values()
                .all(|presentation| presentation.confirmed)
    }

    pub(crate) fn consume_physical_landings(
        &mut self,
        request_id: u64,
        invalidation_id: u64,
        landings: &[PlacementLanding],
        skipped_window_ids: &[u64],
    ) {
        if !self.physical_result_is_current(request_id, invalidation_id) {
            debug!(
                "Ignoring stale physical landings request={} invalidation={}",
                request_id, invalidation_id
            );
            return;
        }
        let Some(origins) = self.inflight_origins.remove(&request_id) else {
            return;
        };
        if origins.values().any(|origin| {
            origin.request_id != request_id || origin.invalidation_id != invalidation_id
        }) {
            return;
        }
        if self.inflight_request_id == Some(request_id) {
            self.inflight_request_id = None;
        }

        let rects = monitor_rects(&self.monitors);
        let landings_by_id: HashMap<u64, &PlacementLanding> = landings
            .iter()
            .map(|landing| (landing.window_id, landing))
            .collect();
        let mut confirmed = origins.clone();

        for (window_id, presentation) in &origins {
            let Some(entry) = confirmed.get_mut(window_id) else {
                continue;
            };
            self.deferred_physical_landings.remove(window_id);
            let Some(landing) = landings_by_id.get(window_id) else {
                warn!(
                    "Physical placement of window {} is unconfirmed: no readback",
                    window_id
                );
                continue;
            };
            entry.confirmed = !landing.failed
                && !landing.unreadable
                && match presentation.kind {
                    PhysicalKind::Parked => landing
                        .actual_outer_rect
                        .is_some_and(|rect| parking_clears_monitors(rect, &rects)),
                    PhysicalKind::Unchanged => landing.actual_visible_rect.is_some(),
                };
            entry.actual_visible_rect = if entry.confirmed
                && presentation.kind == PhysicalKind::Unchanged
                && presentation.physical.visibility == Visibility::Visible
            {
                landing.actual_visible_rect
            } else {
                None
            };
            if !entry.confirmed && landing.measurement_deferred && !landing.failed {
                self.deferred_physical_landings.insert(*window_id);
                debug!(
                    "Physical placement of window {} is unconfirmed until its queued async frames apply; re-checking on a later pass",
                    window_id
                );
            } else if !entry.confirmed {
                warn!(
                    "Physical placement of window {} was blocked (failed={} unreadable={})",
                    window_id, landing.failed, landing.unreadable
                );
            } else if let Some((dx, dy, actual)) = drift_warning(
                presentation.kind,
                entry.confirmed,
                skipped_window_ids.contains(window_id),
                landing,
            ) {
                warn!(
                    "Window {} landed {}px,{}px away from its requested origin: requested {:?}, actual visible {}, submitted outer {}, actual outer {}, used frame insets {}, derived landed insets {}",
                    window_id, dx, dy, landing.requested_rect,
                    landing.raw_actual_visible_rect.map_or_else(|| format!("{actual:?}"), raw_rect_debug),
                    optional_debug(landing.submitted_outer_rect),
                    landing.raw_actual_outer_rect.map_or_else(|| optional_debug(landing.actual_outer_rect), raw_rect_debug),
                    optional_debug(landing.used_frame_insets),
                    optional_debug(derived_landed_frame_insets(landing.raw_actual_outer_rect, landing.raw_actual_visible_rect))
                );
            }
        }

        self.last_physical_presentations = confirmed;
        self.last_applied_physical_invalidation =
            self.physical_invalidation_id.load(Ordering::SeqCst);
        self.last_topology_signature = topology_signature(&self.monitors);
        if self.pending_physical_request_id == request_id
            && self.pending_physical_invalidation_id == invalidation_id
        {
            self.pending_physical_presentations.clear();
        }
    }

    pub(crate) fn reconcile_floating_landing_sizes(
        &mut self,
        request_id: u64,
        invalidation_id: u64,
        landings: &[PlacementLanding],
        skipped_window_ids: &[u64],
    ) {
        if invalidation_id != self.physical_invalidation_id.load(Ordering::SeqCst) {
            return;
        }
        for landing in landings {
            let id = landing.window_id;
            let Some(presentation) = self.last_physical_presentations.get(&id) else {
                continue;
            };
            if presentation.request_id != request_id
                || presentation.invalidation_id != invalidation_id
                || !presentation.confirmed
                || presentation.kind != PhysicalKind::Unchanged
                || presentation.physical.visibility != Visibility::Visible
                || landing.requested_visibility != Visibility::Visible
                || landing.failed
                || landing.unreadable
                || landing.measurement_deferred
                || skipped_window_ids.contains(&id)
                || self.is_application_fullscreen(id)
                || self.native_window_is_maximized(id)
                || leopardwm_platform_win32::window_minimized_state(id) == Some(true)
                || leopardwm_platform_win32::is_placement_parked(id)
            {
                continue;
            }
            let (Some(actual), Some((monitor_id, ws_idx))) =
                (landing.actual_visible_rect, self.find_window_workspace(id))
            else {
                continue;
            };
            if ws_idx != self.active_workspace_idx(monitor_id) {
                continue;
            }
            let workspace = &mut self.workspaces.get_mut(&monitor_id).unwrap()[ws_idx];
            if workspace.is_minimized(id) || workspace.fullscreen_window_id() == Some(id) {
                continue;
            }
            let Some(floating) = workspace.floating_windows().iter().find(|f| f.id == id) else {
                continue;
            };
            let mut rect = floating.rect;
            if rect != presentation.physical.rect || rect != landing.requested_rect {
                continue;
            }
            if actual.width > rect.width.saturating_add(2) {
                rect.width = actual.width;
            }
            if actual.height > rect.height.saturating_add(2) {
                rect.height = actual.height;
            }
            workspace.update_floating(id, rect);
            // Keep acknowledged placement feedback from being mistaken for a user move.
            self.last_physical_presentations
                .get_mut(&id)
                .unwrap()
                .physical
                .rect = rect;
        }
    }

    pub(crate) fn acknowledge_empty_physical_state(
        &mut self,
        request_id: u64,
        invalidation_id: u64,
        logically_empty: bool,
    ) {
        if !logically_empty
            || request_id == 0
            || !self.physical_result_is_current(request_id, invalidation_id)
            || !self.last_physical_presentations.is_empty()
        {
            return;
        }
        let Some(origins) = self.inflight_origins.get(&request_id) else {
            return;
        };
        if !origins.is_empty() {
            return;
        }
        self.last_applied_physical_invalidation =
            self.physical_invalidation_id.load(Ordering::SeqCst);
        self.last_topology_signature = topology_signature(&self.monitors);
    }

    pub(crate) fn swept_rect_meets_floating_window(
        &self,
        window_id: u64,
        start: Rect,
        target: Rect,
    ) -> bool {
        if !self.config.behavior.floating_above_tiled
            || !self.config.behavior.track_focus_changes
            || self.overview_open
        {
            return false;
        }
        let Some((monitor_id, workspace_idx)) = self.find_window_workspace(window_id) else {
            return false;
        };
        if workspace_idx != self.active_workspace_idx(monitor_id) {
            return false;
        }
        let workspace = &self.workspaces[&monitor_id][workspace_idx];
        if workspace.is_floating(window_id) {
            return false;
        }
        let dragged_rect = self
            .drag_state
            .as_ref()
            .filter(|drag| drag.is_tiled && drag.drop_toggled && drag.hwnd != window_id)
            .and_then(|drag| self.lookup_visible_rect(drag.hwnd));
        let floating_rects: Vec<_> = workspace
            .floating_windows()
            .iter()
            .filter(|floating| !workspace.is_minimized(floating.id))
            .map(|floating| floating.rect)
            .chain(dragged_rect)
            .collect();
        if floating_rects.is_empty() {
            return false;
        }
        let mut swept = union_rects(start, target);
        if workspace.is_animating() {
            let mut settled = workspace.clone();
            settled.stop_animation();
            if let Some(placement) = settled
                .compute_placements(self.layout_viewport(monitor_id))
                .into_iter()
                .find(|placement| placement.window_id == window_id)
            {
                swept = union_rects(swept, placement.rect);
            }
        }
        floating_rects
            .into_iter()
            .any(|rect| rects_overlap_positive(swept, rect))
    }

    pub(crate) fn swept_rect_meets_protected_boundary(
        &self,
        window_id: u64,
        start: Rect,
        target: Rect,
    ) -> bool {
        let Some(owner_id) = self.owner_id_for_window(window_id) else {
            return false;
        };
        let Some(owner) = self.monitors.get(&owner_id).map(|monitor| monitor.rect) else {
            return false;
        };
        let rects = monitor_rects(&self.monitors);
        let swept = union_rects(start, target);
        if self.config.layout.offscreen_mode == OffscreenMode::Park
            && self
                .monitors
                .iter()
                .any(|(id, monitor)| *id != owner_id && rects_overlap_positive(swept, monitor.rect))
        {
            return true;
        }
        !matches!(
            project_physical_rect(swept, owner, &rects),
            PhysicalDecision::Unchanged
        )
    }

    pub(crate) fn project_decoration_rect(&self, window_id: u64, rect: Rect) -> Option<Rect> {
        if self.is_physically_parked(window_id) {
            return None;
        }
        let owner_id = self.owner_id_for_window(window_id)?;
        let owner = self.monitors.get(&owner_id)?.rect;
        let rects = monitor_rects(&self.monitors);
        let projected = match project_physical_rect(rect, owner, &rects) {
            PhysicalDecision::Parked { .. } => return None,
            PhysicalDecision::Constrained { rect, .. } => rect,
            PhysicalDecision::Unchanged => rect,
        };
        if self.config.layout.offscreen_mode == OffscreenMode::Park
            && self.monitors.iter().any(|(id, monitor)| {
                *id != owner_id && rects_overlap_positive(projected, monitor.rect)
            })
        {
            if !rects_overlap_positive(projected, owner) {
                return None;
            }
            let left = i64::from(projected.x).max(i64::from(owner.x));
            let top = i64::from(projected.y).max(i64::from(owner.y));
            let right = edge_end(projected.x, projected.width).min(edge_end(owner.x, owner.width));
            let bottom =
                edge_end(projected.y, projected.height).min(edge_end(owner.y, owner.height));
            return Some(Rect::new(
                i32_sat(left),
                i32_sat(top),
                i32_sat(right - left),
                i32_sat(bottom - top),
            ));
        }
        Some(projected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use leopardwm_core_layout::WindowPlacement;
    use leopardwm_platform_win32::MonitorInfo;

    fn monitor(id: MonitorId, x: i32, y: i32, w: i32, h: i32) -> MonitorInfo {
        MonitorInfo {
            monitor_path: None,
            id,
            rect: Rect::new(x, y, w, h),
            work_area: Rect::new(x, y, w, h),
            is_primary: false,
            device_name: String::new(),
            scale_factor: 1.0,
        }
    }

    fn placement(wid: u64, rect: Rect, visibility: Visibility) -> WindowPlacement {
        WindowPlacement {
            window_id: wid,
            rect,
            visibility,
            column_index: 0,
            row_index: 0,
        }
    }

    fn owner_5120() -> Rect {
        Rect::new(0, 0, 5120, 1440)
    }

    fn neighbor_800() -> Rect {
        Rect::new(5120, 0, 800, 600)
    }

    fn reproduction_window() -> Rect {
        Rect::new(4320, 10, 1600, 1440)
    }

    #[test]
    fn tiled_border_keeps_full_size_during_motion_and_trims_on_landing() {
        for layout_transition in [false, true] {
            let mut config = crate::config::Config::default();
            config.layout.gap = 0;
            config.layout.outer_gap_left = 0;
            config.layout.outer_gap_right = 0;
            config.layout.outer_gap_top = 0;
            config.layout.outer_gap_bottom = 0;
            config.appearance.active_border_position = "outside".into();
            let mut state = AppState::new_with_config(
                config,
                vec![
                    monitor(1, 0, 0, 1000, 1000),
                    monitor(2, 1000, 0, 1000, 1000),
                ],
            );
            state.reduce_motion = false;
            let workspace = &mut state.workspaces.get_mut(&1).unwrap()[0];
            workspace.insert_window(100, Some(1000)).unwrap();
            workspace.insert_window(200, Some(1000)).unwrap();
            state.previous_focused_hwnd = Some(200);
            if layout_transition {
                state.workspaces.get_mut(&1).unwrap()[0].set_scroll_offset(1000.0);
                state.start_layout_transition_with_duration(
                    HashMap::from([(200, Rect::new(1000, 0, 1000, 1000))]),
                    100,
                );
            } else {
                state.workspaces.get_mut(&1).unwrap()[0].start_scroll_animation(
                    1000.0,
                    1000,
                    Some(100),
                    Some(leopardwm_core_layout::Easing::Linear),
                );
            }

            let mut previous_x = None;
            for _ in 0..2 {
                state.tick_animations(25);
                let logical = state.compute_window_layout_rect(200).unwrap();
                assert!(logical.x > 0 && logical.x < 1000);
                state.apply_physical_projection(vec![placement(200, logical, Visibility::Visible)]);
                let overlay = state
                    .compute_tiled_border_overlay_rect(200, logical, 2)
                    .unwrap();
                assert_eq!(overlay, Rect::new(logical.x - 1, -1, 1002, 1002));
                assert!(overlay.x + overlay.width > 1000);
                if let Some(x) = previous_x {
                    assert!(
                        overlay.x < x,
                        "the full-sized border must move between frames"
                    );
                }
                previous_x = Some(overlay.x);
            }

            state.tick_animations(100);
            assert!(!state.is_animating());
            let logical = state.compute_window_layout_rect(200).unwrap();
            assert_eq!(logical, Rect::new(0, 0, 1000, 1000));
            state.apply_physical_projection(vec![placement(200, logical, Visibility::Visible)]);
            assert_eq!(
                state.compute_tiled_border_overlay_rect(200, logical, 2),
                Some(Rect::new(-1, -1, 1001, 1002)),
                "the resting border must end exactly at the neighboring monitor edge"
            );

            state.start_layout_transition_with_duration(
                HashMap::from([(100, Rect::new(-500, 0, 1000, 1000))]),
                100,
            );
            assert_eq!(
                state.compute_tiled_border_overlay_rect(200, logical, 2),
                Some(Rect::new(-1, -1, 1001, 1002)),
                "a transition of another window must not untrim the resting border"
            );

            state.abort_layout_transition();
            state.workspaces.get_mut(&2).unwrap()[0]
                .insert_window(300, Some(1000))
                .unwrap();
            for resize_delta in [0, -100] {
                let snapshot = state.snapshot_layout();
                assert_eq!(snapshot.get(&200), Some(&logical));
                state.workspaces.get_mut(&2).unwrap()[0].resize_focused_column(resize_delta);
                state.start_layout_transition_with_duration(snapshot, 100);
                let unchanged = state.compute_window_layout_rect(200).unwrap();
                assert_eq!(unchanged, logical);
                assert_eq!(
                    state.compute_tiled_border_overlay_rect(200, unchanged, 2),
                    Some(Rect::new(-1, -1, 1001, 1002)),
                    "an unchanged window included in the layout snapshot must stay trimmed"
                );
                state.abort_layout_transition();
            }
        }
    }

    #[test]
    fn border_projection_follows_visibility_mode_and_row_motion() {
        let mut failures = Vec::new();
        for mode in [OffscreenMode::Bleed, OffscreenMode::Park] {
            for motion in ["own row", "other row", "idle", "layout transition"] {
                for visible in [true, false] {
                    let mut config = crate::config::Config::default();
                    config.layout.offscreen_mode = mode;
                    config.appearance.active_border_position = "outside".into();
                    config.behavior.swap_chain_ghost_animation = false;
                    let mut state = AppState::new_with_config(
                        config,
                        vec![
                            monitor(1, 0, 0, 1000, 1000),
                            monitor(2, 1000, 0, 1000, 1000),
                        ],
                    );
                    state.reduce_motion = false;
                    let workspace = &mut state.workspaces.get_mut(&1).unwrap()[0];
                    workspace.set_row_layout(&[0.5, 0.5]);
                    workspace.insert_window_in_row(0, 0, Some(400)).unwrap();
                    workspace.insert_window_in_row(100, 1, Some(400)).unwrap();
                    if motion == "own row" || motion == "other row" {
                        workspace.animate_scroll_to_for_row(
                            usize::from(motion == "own row"),
                            100.0,
                            Some(100),
                            Some(leopardwm_core_layout::Easing::Linear),
                        );
                    }
                    let flush = Rect::new(600, 500, 400, 300);
                    if motion == "layout transition" {
                        state.start_layout_transition_with_duration(
                            HashMap::from([(100, Rect::new(500, 500, 400, 300))]),
                            100,
                        );
                    }
                    let (physical, visibility) = if visible {
                        (flush, Visibility::Visible)
                    } else {
                        (Rect::new(1100, 500, 400, 300), Visibility::OffScreenRight)
                    };
                    let mut window = placement(100, physical, visibility);
                    window.row_index = 1;
                    state.apply_physical_projection(vec![window]);
                    let expected = if !visible {
                        None
                    } else if motion == "idle"
                        || (mode == OffscreenMode::Park && motion != "own row")
                    {
                        Some(Rect::new(598, 498, 402, 304))
                    } else {
                        Some(Rect::new(598, 498, 404, 304))
                    };
                    let actual = state.compute_tiled_border_overlay_rect(100, flush, 3);
                    if actual != expected {
                        failures.push(format!("mode={mode:?} motion={motion} visible={visible}: actual={actual:?} expected={expected:?}"));
                    }
                    if visible && motion != "idle" {
                        let ahead = Rect::new(601, 500, 400, 300);
                        let expected_ahead = if mode == OffscreenMode::Park && motion != "own row" {
                            None
                        } else {
                            Some(Rect::new(599, 498, 404, 304))
                        };
                        let actual = state.compute_tiled_border_overlay_rect(100, ahead, 3);
                        if actual != expected_ahead {
                            failures.push(format!("mode={mode:?} motion={motion} ahead: actual={actual:?} expected={expected_ahead:?}"));
                        }
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("; "));
    }

    #[test]
    fn animated_outside_border_follows_window_across_monitor_edge() {
        for mode in [OffscreenMode::Bleed, OffscreenMode::Park] {
            let mut config = crate::config::Config::default();
            config.layout.offscreen_mode = mode;
            config.appearance.active_border_position = "outside".into();
            let mut state = AppState::new_with_config(
                config,
                vec![
                    monitor(1, 0, 0, 1000, 1000),
                    monitor(2, 1000, 0, 1000, 1000),
                ],
            );
            let workspace = &mut state.workspaces.get_mut(&1).unwrap()[0];
            workspace.insert_window(100, Some(400)).unwrap();
            workspace.animate_scroll_to(
                100.0,
                Some(100),
                Some(leopardwm_core_layout::Easing::Linear),
            );
            assert!(workspace.is_animating());
            state.injected_window_maximized.insert(100, false);
            let flush = Rect::new(600, 100, 400, 300);
            state.apply_physical_projection(vec![placement(100, flush, Visibility::Visible)]);
            let ahead = Rect::new(601, 100, 400, 300);
            let border = state.compute_tiled_border_overlay_rect(100, ahead, 3);
            assert_eq!(border, Some(Rect::new(599, 98, 404, 304)));
            let oversized = Rect::new(0, 100, 1100, 300);
            assert!(state
                .compute_tiled_border_overlay_rect(100, oversized, 3)
                .is_some());
        }
    }

    #[test]
    fn park_mode_clips_tab_strip_against_offset_neighbor() {
        for mode in [OffscreenMode::Bleed, OffscreenMode::Park] {
            let mut config = crate::config::Config::default();
            config.layout.offscreen_mode = mode;
            let mut state = AppState::new_with_config(
                config,
                vec![
                    monitor(1, 0, 0, 1000, 1000),
                    monitor(2, 1000, -500, 1000, 500),
                ],
            );
            state.workspaces.get_mut(&1).unwrap()[0]
                .insert_window(100, Some(300))
                .unwrap();
            let strip = tab_strip_rect(Rect::new(900, 10, 300, 300), 28, 0);
            let projected = state.project_decoration_rect(100, strip);
            if mode == OffscreenMode::Park {
                assert_eq!(projected, Some(Rect::new(900, 0, 100, 10)));
                assert_eq!(
                    state.project_decoration_rect(100, Rect::new(1000, -18, 200, 18)),
                    None
                );
            } else {
                assert_eq!(projected, Some(strip));
            }
        }
    }

    #[test]
    fn physical_dispatch_rejects_nonpositive_visible_sizes() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1080)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        for (width, height) in [(0, 600), (800, 0), (-1, 600), (800, -1), (0, 0)] {
            for (wid, column_index) in [(100, 0), (100, usize::MAX), (999, 0)] {
                let invalid = WindowPlacement {
                    column_index,
                    ..placement(wid, Rect::new(0, 0, width, height), Visibility::Visible)
                };
                let valid = placement(200, Rect::new(0, 0, 800, 600), Visibility::Visible);
                let hidden = placement(300, Rect::new(-1920, 0, 0, 0), Visibility::OffScreenLeft);
                let dispatched =
                    state.apply_physical_projection(vec![invalid, valid.clone(), hidden.clone()]);
                assert!(dispatched.iter().all(|p| {
                    p.visibility != Visibility::Visible || (p.rect.width > 0 && p.rect.height > 0)
                }));
                for expected in [valid, hidden] {
                    let actual = dispatched
                        .iter()
                        .find(|p| p.window_id == expected.window_id)
                        .unwrap();
                    assert_eq!(actual.rect, expected.rect);
                    assert_eq!(actual.visibility, expected.visibility);
                }
            }
        }
    }

    #[test]
    fn full_partial_landing_confirms_without_outer_containment() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 5120, 1440), monitor(2, 5120, 0, 800, 600)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(1600))
            .unwrap();
        let logical = placement(100, reproduction_window(), Visibility::Visible);
        let dispatched = state.apply_physical_projection(vec![logical.clone()]);
        assert_eq!(dispatched.len(), 1);
        assert_eq!(dispatched[0].window_id, logical.window_id);
        assert_eq!(dispatched[0].rect, logical.rect);
        assert_eq!(dispatched[0].visibility, logical.visibility);
        let (request_id, invalidation_id) = state.physical_request_ids();
        state.consume_physical_landings(
            request_id,
            invalidation_id,
            &[PlacementLanding {
                window_id: 100,
                requested_rect: dispatched[0].rect,
                requested_visibility: Visibility::Visible,
                actual_visible_rect: Some(dispatched[0].rect),
                actual_outer_rect: Some(dispatched[0].rect),
                failed: false,
                unreadable: false,
                measurement_deferred: false,
                submitted_outer_rect: None,
                used_frame_insets: None,
                raw_actual_visible_rect: None,
                raw_actual_outer_rect: None,
            }],
            &[],
        );
        assert_eq!(
            state.last_physical_presentations[&100].kind,
            PhysicalKind::Unchanged
        );
        assert!(state.last_physical_presentations[&100].confirmed);
        assert!(!state.is_physically_parked(100));
    }

    #[test]
    fn production_projection_preserves_full_partial_progression_and_parks_zero_slice() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, -800, 0, 800, 1000),
                monitor(3, 1000, 0, 800, 1000),
                monitor(4, 0, -600, 1000, 600),
                monitor(5, 0, 1000, 1000, 600),
            ],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(400))
            .unwrap();
        let widths = {
            let workspace = &state.workspaces[&1][0];
            (
                workspace.columns()[0].width(),
                workspace.effective_column_width(&workspace.columns()[0]),
            )
        };

        for (name, rect) in [
            ("right partial progression", Rect::new(700, 100, 400, 400)),
            ("right further partial", Rect::new(800, 100, 400, 400)),
            ("right reversal", Rect::new(700, 100, 400, 400)),
            ("right stopped partial", Rect::new(700, 100, 400, 400)),
            ("recenter", Rect::new(300, 100, 400, 400)),
            ("left partial progression", Rect::new(-100, 100, 400, 400)),
            ("left further partial", Rect::new(-200, 100, 400, 400)),
            ("left reversal", Rect::new(-100, 100, 400, 400)),
            ("left stopped partial", Rect::new(-100, 100, 400, 400)),
            ("top partial", Rect::new(100, -100, 400, 400)),
            ("bottom partial", Rect::new(100, 700, 400, 400)),
        ] {
            let logical = placement(100, rect, Visibility::Visible);
            let physical = state.apply_physical_projection(vec![logical.clone()]);
            assert_eq!(physical.len(), 1, "{name}");
            assert_eq!(physical[0].rect, logical.rect, "{name}");
            assert_eq!(physical[0].visibility, logical.visibility, "{name}");
            assert_eq!(
                state.pending_physical_presentations[&100].kind,
                PhysicalKind::Unchanged,
                "{name}"
            );
            let workspace = &state.workspaces[&1][0];
            assert_eq!(workspace.columns()[0].width(), widths.0, "{name}");
            assert_eq!(
                workspace.effective_column_width(&workspace.columns()[0]),
                widths.1,
                "{name}"
            );
        }

        let zero_slice = placement(100, Rect::new(1000, 100, 400, 400), Visibility::Visible);
        let parked = state.apply_physical_projection(vec![zero_slice.clone()]);
        assert_eq!(parked.len(), 1);
        assert_eq!(parked[0].rect.width, zero_slice.rect.width);
        assert_eq!(parked[0].rect.height, zero_slice.rect.height);
        assert_eq!(parked[0].visibility, Visibility::OffScreenRight);
        assert_eq!(
            state.pending_physical_presentations[&100].kind,
            PhysicalKind::Parked
        );
        let workspace = &state.workspaces[&1][0];
        assert_eq!(workspace.columns()[0].width(), widths.0);
        assert_eq!(
            workspace.effective_column_width(&workspace.columns()[0]),
            widths.1
        );
    }

    #[test]
    fn production_projection_preserves_negative_no_neighbor_and_gapped_geometry() {
        let negative_owner = Rect::new(-1920, 0, 1920, 1080);
        let negative_neighbor = Rect::new(0, 0, 2880, 1800);
        let negative_logical = placement(100, Rect::new(-200, 0, 500, 1080), Visibility::Visible);
        let mut negative = AppState::new_with_config(
            crate::config::Config::default(),
            vec![
                monitor(
                    1,
                    negative_owner.x,
                    negative_owner.y,
                    negative_owner.width,
                    negative_owner.height,
                ),
                monitor(
                    2,
                    negative_neighbor.x,
                    negative_neighbor.y,
                    negative_neighbor.width,
                    negative_neighbor.height,
                ),
            ],
        );
        negative.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(500))
            .unwrap();
        let negative_widths = {
            let workspace = &negative.workspaces[&1][0];
            (
                workspace.columns()[0].width(),
                workspace.effective_column_width(&workspace.columns()[0]),
            )
        };
        let negative_physical = negative.apply_physical_projection(vec![negative_logical.clone()]);
        assert_eq!(negative_physical[0].rect, negative_logical.rect);
        assert_eq!(negative_physical[0].visibility, negative_logical.visibility);
        assert_eq!(
            negative.pending_physical_presentations[&100].kind,
            PhysicalKind::Unchanged
        );
        let workspace = &negative.workspaces[&1][0];
        assert_eq!(workspace.columns()[0].width(), negative_widths.0);
        assert_eq!(
            workspace.effective_column_width(&workspace.columns()[0]),
            negative_widths.1
        );

        for (name, monitors) in [
            ("no neighbor", vec![monitor(1, 0, 0, 1000, 1000)]),
            (
                "gapped neighbor",
                vec![monitor(1, 0, 0, 1000, 1000), monitor(2, 1010, 0, 800, 1000)],
            ),
        ] {
            let mut state = AppState::new_with_config(crate::config::Config::default(), monitors);
            state.workspaces.get_mut(&1).unwrap()[0]
                .insert_window(100, Some(400))
                .unwrap();
            let widths = {
                let workspace = &state.workspaces[&1][0];
                (
                    workspace.columns()[0].width(),
                    workspace.effective_column_width(&workspace.columns()[0]),
                )
            };
            let logical = placement(100, Rect::new(800, 100, 400, 400), Visibility::Visible);
            assert_eq!(
                project_physical_rect(
                    logical.rect,
                    state.monitors[&1].rect,
                    &monitor_rects(&state.monitors)
                ),
                PhysicalDecision::Unchanged,
                "{name}"
            );
            let physical = state.apply_physical_projection(vec![logical.clone()]);
            assert_eq!(physical[0].rect, logical.rect, "{name}");
            assert_eq!(physical[0].visibility, logical.visibility, "{name}");
            assert_eq!(
                state.pending_physical_presentations[&100].kind,
                PhysicalKind::Unchanged,
                "{name}"
            );
            let workspace = &state.workspaces[&1][0];
            assert_eq!(workspace.columns()[0].width(), widths.0, "{name}");
            assert_eq!(
                workspace.effective_column_width(&workspace.columns()[0]),
                widths.1,
                "{name}"
            );
        }
    }

    #[test]
    fn failed_unchanged_landing_disables_physical_fast_path() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1080)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        let dispatched = state.apply_physical_projection(vec![placement(
            100,
            Rect::new(100, 0, 400, 600),
            Visibility::Visible,
        )]);
        let (request_id, invalidation_id) = state.physical_request_ids();
        state.consume_physical_landings(
            request_id,
            invalidation_id,
            &[PlacementLanding {
                window_id: 100,
                requested_rect: dispatched[0].rect,
                requested_visibility: Visibility::Visible,
                actual_visible_rect: None,
                actual_outer_rect: None,
                failed: true,
                unreadable: false,
                measurement_deferred: false,
                submitted_outer_rect: None,
                used_frame_insets: None,
                raw_actual_visible_rect: None,
                raw_actual_outer_rect: None,
            }],
            &[],
        );
        assert!(!state.last_physical_presentations[&100].confirmed);
        assert!(
            !state.physical_fast_path_ok(),
            "a failed unchanged placement must be retried rather than treated as native success"
        );
    }

    fn warnings_while(run: impl FnOnce()) -> Vec<String> {
        use std::sync::{Arc, Mutex};
        use tracing_subscriber::layer::SubscriberExt;

        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        struct WarnCapture(Arc<Mutex<Vec<String>>>);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for WarnCapture {
            fn on_event(
                &self,
                event: &tracing::Event<'_>,
                _: tracing_subscriber::layer::Context<'_, S>,
            ) {
                if *event.metadata().level() == tracing::Level::WARN {
                    let mut message = Message(String::new());
                    event.record(&mut message);
                    self.0.lock().unwrap().push(message.0);
                }
            }
        }

        let warnings = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(WarnCapture(warnings.clone()));
        tracing::subscriber::with_default(subscriber, run);
        let captured = warnings.lock().unwrap().clone();
        captured
    }

    fn landing_warnings(
        landing: PlacementLanding,
        kind: PhysicalKind,
        skipped: bool,
    ) -> Vec<String> {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1600)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(landing.window_id, Some(900))
            .unwrap();
        state.apply_physical_projection(vec![placement(
            landing.window_id,
            landing.requested_rect,
            Visibility::Visible,
        )]);
        let (request_id, invalidation_id) = state.physical_request_ids();
        state
            .inflight_origins
            .get_mut(&request_id)
            .unwrap()
            .get_mut(&landing.window_id)
            .unwrap()
            .kind = kind;
        let skipped_ids = if skipped {
            vec![landing.window_id]
        } else {
            vec![]
        };
        warnings_while(|| {
            state.consume_physical_landings(request_id, invalidation_id, &[landing], &skipped_ids)
        })
    }

    fn drifting_landing() -> PlacementLanding {
        PlacementLanding {
            window_id: 100,
            requested_rect: Rect::new(100, 38, 900, 1396),
            requested_visibility: Visibility::Visible,
            actual_visible_rect: Some(Rect::new(100, 29, 900, 1405)),
            submitted_outer_rect: Some(Rect::new(92, 38, 916, 1404)),
            actual_outer_rect: Some(Rect::new(0, 40, 1100, 1400)),
            used_frame_insets: Some((8, 0, 8, 8)),
            raw_actual_visible_rect: Some(RawRect {
                x: 100,
                y: 29,
                width: 900,
                height: 1405,
            }),
            raw_actual_outer_rect: Some(RawRect {
                x: 0,
                y: 40,
                width: 1100,
                height: 1400,
            }),
            failed: false,
            unreadable: false,
            measurement_deferred: false,
        }
    }

    #[test]
    fn origin_drift_warning_includes_attempt_geometry_and_signed_derived_insets() {
        let warnings = landing_warnings(drifting_landing(), PhysicalKind::Unchanged, false);
        assert_eq!(warnings.len(), 1);
        let message = &warnings[0];
        for expected in [
            "Window 100 landed 0px,-9px away from its requested origin:",
            "requested Rect { x: 100, y: 38, width: 900, height: 1396 }",
            "actual visible Rect { x: 100, y: 29, width: 900, height: 1405 }",
            "submitted outer Rect { x: 92, y: 38, width: 916, height: 1404 }",
            "actual outer Rect { x: 0, y: 40, width: 1100, height: 1400 }",
            "used frame insets (8, 0, 8, 8)",
            "derived landed insets (100, -11, 100, 6)",
        ] {
            assert!(
                message.contains(expected),
                "missing {expected:?}: {message}"
            );
        }
    }

    #[test]
    fn origin_drift_warning_preserves_extreme_and_nonpositive_outer_geometry() {
        let mut landing = drifting_landing();
        landing.raw_actual_outer_rect = Some(RawRect {
            x: i32::MIN,
            y: 40,
            width: -1,
            height: 0,
        });
        let warnings = landing_warnings(landing, PhysicalKind::Unchanged, false);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("derived landed insets (2147483748, -11, -2147484649, -1394)"),
            "{}",
            warnings[0]
        );
    }

    #[test]
    fn origin_drift_warning_distinguishes_missing_geometry_from_zero() {
        let mut landing = drifting_landing();
        landing.submitted_outer_rect = None;
        landing.actual_outer_rect = None;
        landing.raw_actual_outer_rect = None;
        landing.used_frame_insets = None;
        let warnings = landing_warnings(landing.clone(), PhysicalKind::Unchanged, false);
        assert_eq!(warnings.len(), 1);
        for expected in [
            "submitted outer unavailable",
            "actual outer unavailable",
            "used frame insets unavailable",
            "derived landed insets unavailable",
        ] {
            assert!(warnings[0].contains(expected), "{}", warnings[0]);
        }
        landing.used_frame_insets = Some((0, 0, 0, 0));
        let warnings = landing_warnings(landing, PhysicalKind::Unchanged, false);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("used frame insets (0, 0, 0, 0)"));
    }

    #[test]
    fn origin_drift_warning_preserves_dwm_failure_and_raw_inverted_bounds() {
        let mut landing = drifting_landing();
        landing.actual_visible_rect = landing.actual_outer_rect;
        landing.raw_actual_visible_rect = None;
        let warnings = landing_warnings(landing.clone(), PhysicalKind::Unchanged, false);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("derived landed insets unavailable"),
            "{}",
            warnings[0]
        );
        assert!(!warnings[0].contains("derived landed insets (0, 0, 0, 0)"));

        landing.raw_actual_visible_rect = Some(RawRect {
            x: 100,
            y: 29,
            width: -50,
            height: -60,
        });
        landing.raw_actual_outer_rect = Some(RawRect {
            x: 0,
            y: 40,
            width: -100,
            height: -200,
        });
        let warnings = landing_warnings(landing, PhysicalKind::Unchanged, false);
        assert_eq!(warnings.len(), 1);
        assert!(
            warnings[0].contains("actual visible Rect { x: 100, y: 29, width: -50, height: -60 }"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("actual outer Rect { x: 0, y: 40, width: -100, height: -200 }"),
            "{}",
            warnings[0]
        );
        assert!(
            warnings[0].contains("derived landed insets (100, -11, -150, -129)"),
            "{}",
            warnings[0]
        );
    }

    #[test]
    fn origin_drift_warning_excludes_unconfirmed_and_nonvisible_landings() {
        for case in 0..7 {
            let mut landing = drifting_landing();
            let mut kind = PhysicalKind::Unchanged;
            let mut skipped = false;
            match case {
                0 => landing.actual_visible_rect = Some(Rect::new(102, 36, 900, 1396)),
                1 => {
                    landing.actual_visible_rect = None;
                    landing.measurement_deferred = true;
                    landing.unreadable = true;
                }
                2 => {
                    kind = PhysicalKind::Parked;
                    landing.actual_outer_rect = Some(Rect::new(3000, 0, 900, 1400));
                }
                3 => skipped = true,
                4 => landing.requested_visibility = Visibility::OffScreenLeft,
                5 => landing.failed = true,
                6 => landing.unreadable = true,
                _ => unreachable!(),
            }
            let warnings = landing_warnings(landing, kind, skipped);
            assert!(
                !warnings
                    .iter()
                    .any(|warning| warning.contains("away from its requested origin")),
                "case {case}: {warnings:?}"
            );
        }
    }

    #[test]
    fn deferred_landing_stays_unconfirmed_without_a_blocked_warning() {
        for (deferred, failed, expect_blocked_warning) in [
            (true, false, false),
            (false, false, true),
            (true, true, true),
        ] {
            let mut state = AppState::new_with_config(
                crate::config::Config::default(),
                vec![monitor(1, 0, 0, 1920, 1080)],
            );
            state.workspaces.get_mut(&1).unwrap()[0]
                .insert_window(100, Some(800))
                .unwrap();
            let dispatched = state.apply_physical_projection(vec![placement(
                100,
                Rect::new(100, 0, 400, 600),
                Visibility::Visible,
            )]);
            let (request_id, invalidation_id) = state.physical_request_ids();
            let warnings = warnings_while(|| {
                state.consume_physical_landings(
                    request_id,
                    invalidation_id,
                    &[PlacementLanding {
                        window_id: 100,
                        requested_rect: dispatched[0].rect,
                        requested_visibility: Visibility::Visible,
                        actual_visible_rect: None,
                        actual_outer_rect: None,
                        failed,
                        unreadable: true,
                        measurement_deferred: deferred,
                        submitted_outer_rect: None,
                        used_frame_insets: None,
                        raw_actual_visible_rect: None,
                        raw_actual_outer_rect: None,
                    }],
                    &[],
                );
            });
            let case = format!("deferred={deferred} failed={failed}");
            assert!(!state.last_physical_presentations[&100].confirmed, "{case}");
            assert!(!state.physical_fast_path_ok(), "{case}");
            assert_eq!(
                warnings.iter().any(|w| w.contains("was blocked")),
                expect_blocked_warning,
                "{case}: {warnings:?}"
            );
        }
    }

    #[test]
    fn confirmed_unchanged_landing_allows_physical_fast_path() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1080)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        let dispatched = state.apply_physical_projection(vec![placement(
            100,
            Rect::new(100, 0, 400, 600),
            Visibility::Visible,
        )]);
        let (request_id, invalidation_id) = state.physical_request_ids();
        state.consume_physical_landings(
            request_id,
            invalidation_id,
            &[PlacementLanding {
                window_id: 100,
                requested_rect: dispatched[0].rect,
                requested_visibility: Visibility::Visible,
                actual_visible_rect: Some(dispatched[0].rect),
                actual_outer_rect: Some(dispatched[0].rect),
                failed: false,
                unreadable: false,
                measurement_deferred: false,
                submitted_outer_rect: None,
                used_frame_insets: None,
                raw_actual_visible_rect: None,
                raw_actual_outer_rect: None,
            }],
            &[],
        );
        assert!(state.pending_physical_presentations.is_empty());
        assert_eq!(state.expected_physical_rect(100), Some(dispatched[0].rect));
        assert!(state.last_physical_presentations[&100].confirmed);
        assert!(state.physical_fast_path_ok());
    }

    #[test]
    fn parked_landing_requires_actual_outer_clearance() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![
                monitor(1, 0, 0, 1920, 1080),
                monitor(2, 1920, 0, 1920, 1080),
            ],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        let logical = placement(100, Rect::new(1920, 0, 400, 600), Visibility::Visible);
        let dispatched = state.apply_physical_projection(vec![logical.clone()]);
        assert_eq!(
            state.pending_physical_presentations[&100].kind,
            PhysicalKind::Parked
        );
        let (request_id, invalidation_id) = state.physical_request_ids();
        let actual_outer = Rect::new(-20, -20, 2040, 1120);
        assert!(actual_outer.width > logical.rect.width);
        assert!(actual_outer.height > logical.rect.height);
        state.consume_physical_landings(
            request_id,
            invalidation_id,
            &[PlacementLanding {
                window_id: 100,
                requested_rect: dispatched[0].rect,
                requested_visibility: dispatched[0].visibility,
                actual_visible_rect: None,
                actual_outer_rect: Some(actual_outer),
                failed: false,
                unreadable: false,
                measurement_deferred: false,
                submitted_outer_rect: None,
                used_frame_insets: None,
                raw_actual_visible_rect: None,
                raw_actual_outer_rect: None,
            }],
            &[],
        );

        assert!(!state.last_physical_presentations[&100].confirmed);
        assert!(state.is_physically_parked(100));
        assert!(!state.physical_fast_path_ok());
    }

    #[test]
    fn confirmed_landing_releases_a_revoked_ghost_source() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1080)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        let dispatched = state.apply_physical_projection(vec![placement(
            100,
            Rect::new(100, 0, 400, 600),
            Visibility::Visible,
        )]);
        let (request_id, invalidation_id) = state.physical_request_ids();
        state.consume_physical_landings(
            request_id,
            invalidation_id,
            &[PlacementLanding {
                window_id: 100,
                requested_rect: dispatched[0].rect,
                requested_visibility: Visibility::Visible,
                actual_visible_rect: Some(dispatched[0].rect),
                actual_outer_rect: Some(dispatched[0].rect),
                failed: false,
                unreadable: false,
                measurement_deferred: false,
                submitted_outer_rect: None,
                used_frame_insets: None,
                raw_actual_visible_rect: None,
                raw_actual_outer_rect: None,
            }],
            &[],
        );
        state.ghost_sources_pending_safe_landing.insert(100);

        state.release_ghost_sources_after_physical_landing();

        assert!(!state.ghost_sources_pending_safe_landing.contains(&100));
    }

    #[test]
    fn synthetic_exit_uses_snapshot_provenance_after_membership_changes() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![
                monitor(1, 0, 0, 1920, 1080),
                monitor(2, 1920, 0, 1920, 1080),
            ],
        );
        state.reduce_motion = false;
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        state.start_workspace_switch_transition(
            std::collections::HashMap::from([(100, Rect::new(1800, 0, 400, 600))]),
            std::collections::HashMap::from([(100, Rect::new(1800, -1080, 400, 600))]),
            150,
        );
        let _ = state.workspaces.get_mut(&1).unwrap()[0].remove_window(100);

        let dispatched = state.apply_physical_projection(vec![placement(
            100,
            Rect::new(1800, 0, 400, 600),
            Visibility::Visible,
        )]);

        assert_eq!(dispatched[0].rect, Rect::new(1800, 0, 400, 600));
        assert_eq!(
            state.last_physical_presentations.get(&100).map(|_| ()),
            None,
            "projection remains pending until its landing is consumed"
        );
        assert_eq!(
            state.pending_physical_presentations[&100].kind,
            PhysicalKind::Unchanged,
            "a tiled exit remains eligible without shrinking its native geometry"
        );
    }

    #[test]
    fn synthetic_exit_preserves_original_floating_exemption() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![
                monitor(1, 0, 0, 1920, 1080),
                monitor(2, 1920, 0, 1920, 1080),
            ],
        );
        state.reduce_motion = false;
        state.workspaces.get_mut(&1).unwrap()[0]
            .add_floating(200, Rect::new(1920, 0, 400, 600))
            .unwrap();
        state.start_workspace_switch_transition(
            std::collections::HashMap::from([(200, Rect::new(1920, 0, 400, 600))]),
            std::collections::HashMap::from([(200, Rect::new(1920, -1080, 400, 600))]),
            150,
        );
        state.workspaces.get_mut(&1).unwrap()[0].remove_floating(200);
        assert!(!state.layout_transition.as_ref().unwrap().exit_provenance[&200].eligible);

        let dispatched = state.apply_physical_projection(vec![placement(
            200,
            Rect::new(1920, 0, 400, 600),
            Visibility::Visible,
        )]);

        assert_eq!(dispatched[0].rect, Rect::new(1920, 0, 400, 600));
        assert_eq!(dispatched[0].visibility, Visibility::Visible);
        assert_eq!(
            state.pending_physical_presentations[&200].kind,
            PhysicalKind::Unchanged,
            "a synthetic exit must retain its source floating exemption"
        );
    }

    #[test]
    fn synthetic_exit_preserves_original_native_and_other_exemptions() {
        use crate::state::{ApplicationFullscreenState, DragPreviewMode, DragState};

        let adjacent_monitors = || {
            vec![
                monitor(1, 0, 0, 1920, 1080),
                monitor(2, 1920, 0, 1920, 1080),
            ]
        };
        let exit_rect = Rect::new(1800, -1080, 400, 600);
        let boundary_rect = Rect::new(1800, 0, 400, 600);

        let mut application_fullscreen =
            AppState::new_with_config(crate::config::Config::default(), adjacent_monitors());
        application_fullscreen.reduce_motion = false;
        application_fullscreen.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(300, Some(800))
            .unwrap();
        application_fullscreen.application_fullscreen.insert(
            300,
            ApplicationFullscreenState {
                monitor_id: 1,
                rect: Rect::new(0, 0, 1920, 1080),
            },
        );
        application_fullscreen.start_workspace_switch_transition(
            std::collections::HashMap::from([(300, boundary_rect)]),
            std::collections::HashMap::from([(300, exit_rect)]),
            150,
        );
        application_fullscreen.application_fullscreen.remove(&300);
        let _ = application_fullscreen.workspaces.get_mut(&1).unwrap()[0].remove_window(300);
        let dispatched = application_fullscreen.apply_physical_projection(vec![placement(
            300,
            boundary_rect,
            Visibility::Visible,
        )]);
        assert!(
            !application_fullscreen
                .layout_transition
                .as_ref()
                .unwrap()
                .exit_provenance[&300]
                .eligible
        );
        assert_eq!(
            application_fullscreen
                .layout_transition
                .as_ref()
                .unwrap()
                .exit_provenance[&300]
                .owner,
            1
        );
        assert_eq!(dispatched[0].rect, boundary_rect);
        assert_eq!(
            application_fullscreen.pending_physical_presentations[&300].kind,
            PhysicalKind::Unchanged
        );

        let mut layout_fullscreen =
            AppState::new_with_config(crate::config::Config::default(), adjacent_monitors());
        layout_fullscreen.reduce_motion = false;
        let workspace = &mut layout_fullscreen.workspaces.get_mut(&1).unwrap()[0];
        workspace.insert_window(400, Some(800)).unwrap();
        assert!(workspace.toggle_fullscreen());
        layout_fullscreen.start_workspace_switch_transition(
            std::collections::HashMap::from([(400, boundary_rect)]),
            std::collections::HashMap::from([(400, exit_rect)]),
            150,
        );
        let _ = layout_fullscreen.workspaces.get_mut(&1).unwrap()[0].remove_window(400);
        let dispatched = layout_fullscreen.apply_physical_projection(vec![placement(
            400,
            boundary_rect,
            Visibility::Visible,
        )]);
        assert!(
            !layout_fullscreen
                .layout_transition
                .as_ref()
                .unwrap()
                .exit_provenance[&400]
                .eligible
        );
        assert_eq!(
            layout_fullscreen
                .layout_transition
                .as_ref()
                .unwrap()
                .exit_provenance[&400]
                .owner,
            1
        );
        assert_eq!(dispatched[0].rect, boundary_rect);
        assert_eq!(
            layout_fullscreen.pending_physical_presentations[&400].kind,
            PhysicalKind::Unchanged
        );

        let mut dragging =
            AppState::new_with_config(crate::config::Config::default(), adjacent_monitors());
        dragging.reduce_motion = false;
        dragging.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(500, Some(800))
            .unwrap();
        dragging.drag_state = Some(DragState {
            hwnd: 500,
            is_tiled: true,
            drop_toggled: false,
            start_visible_rect: None,
            source_monitor: 1,
            source_workspace_idx: 0,
            source_row: 0,
            source_window_slot: 0,
            current_row_index: 0,
            current_column_index: 0,
            last_drop_target: None,
            last_hint_update: None,
            removed_from_source: false,
            preview_mode: DragPreviewMode::None,
            target_column_peers: Vec::new(),
            source_column_peers: Vec::new(),
            source_column_snapshot: None,
            source_fallback_tab: None,
            source_maximized_column: None,
            source_left_neighbor: None,
            source_column_width: None,
        });
        dragging.start_workspace_switch_transition(
            std::collections::HashMap::from([(500, boundary_rect)]),
            std::collections::HashMap::from([(500, exit_rect)]),
            150,
        );
        dragging.drag_state = None;
        let _ = dragging.workspaces.get_mut(&1).unwrap()[0].remove_window(500);
        let dispatched = dragging.apply_physical_projection(vec![placement(
            500,
            boundary_rect,
            Visibility::Visible,
        )]);
        assert!(!dragging.layout_transition.as_ref().unwrap().exit_provenance[&500].eligible);
        assert_eq!(
            dragging.layout_transition.as_ref().unwrap().exit_provenance[&500].owner,
            1
        );
        assert_eq!(dispatched[0].rect, boundary_rect);
        assert_eq!(
            dragging.pending_physical_presentations[&500].kind,
            PhysicalKind::Unchanged
        );

        let mut native_maximized =
            AppState::new_with_config(crate::config::Config::default(), adjacent_monitors());
        native_maximized.reduce_motion = false;
        native_maximized.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(600, Some(800))
            .unwrap();
        native_maximized.injected_window_maximized.insert(600, true);
        native_maximized.start_workspace_switch_transition(
            std::collections::HashMap::from([(600, boundary_rect)]),
            std::collections::HashMap::from([(600, exit_rect)]),
            150,
        );
        native_maximized.injected_window_maximized.remove(&600);
        let _ = native_maximized.workspaces.get_mut(&1).unwrap()[0].remove_window(600);
        let dispatched = native_maximized.apply_physical_projection(vec![placement(
            600,
            boundary_rect,
            Visibility::Visible,
        )]);
        let provenance = &native_maximized
            .layout_transition
            .as_ref()
            .unwrap()
            .exit_provenance[&600];
        assert_eq!(provenance.owner, 1);
        assert!(!provenance.eligible);
        assert_eq!(dispatched[0].rect, boundary_rect);
        assert_eq!(
            native_maximized.pending_physical_presentations[&600].kind,
            PhysicalKind::Unchanged
        );
    }

    #[test]
    fn pending_presentation_precedes_last_until_full_landing_is_consumed() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 5120, 1440), monitor(2, 5120, 0, 800, 600)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(1600))
            .unwrap();
        let logical = placement(100, reproduction_window(), Visibility::Visible);
        let dispatched = state.apply_physical_projection(vec![logical.clone()]);
        let mut previous = state.pending_physical_presentations[&100].clone();
        previous.physical.rect = Rect::new(0, 0, 400, 600);
        previous.confirmed = true;
        state.last_physical_presentations.insert(100, previous);
        assert_eq!(state.expected_physical_rect(100), Some(logical.rect));

        let (request_id, invalidation_id) = state.physical_request_ids();
        state.consume_physical_landings(
            request_id,
            invalidation_id,
            &[PlacementLanding {
                window_id: 100,
                requested_rect: logical.rect,
                requested_visibility: Visibility::Visible,
                actual_visible_rect: Some(logical.rect),
                actual_outer_rect: Some(logical.rect),
                failed: false,
                unreadable: false,
                measurement_deferred: false,
                submitted_outer_rect: None,
                used_frame_insets: None,
                raw_actual_visible_rect: None,
                raw_actual_outer_rect: None,
            }],
            &[],
        );
        assert!(state.pending_physical_presentations.is_empty());
        assert_eq!(state.expected_physical_rect(100), Some(dispatched[0].rect));
        assert!(state.last_physical_presentations[&100].confirmed);
    }

    #[test]
    fn stale_landing_consumption_preserves_a_newer_pending_presentation() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1080)],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        let _first = state.apply_physical_projection(vec![placement(
            100,
            Rect::new(100, 0, 400, 600),
            Visibility::Visible,
        )]);
        let (old_request, old_invalidation) = state.physical_request_ids();
        let newer = state.apply_physical_projection(vec![placement(
            100,
            Rect::new(200, 0, 400, 600),
            Visibility::Visible,
        )]);
        state.consume_physical_landings(old_request, old_invalidation, &[], &[]);
        assert_eq!(state.expected_physical_rect(100), Some(newer[0].rect));
        assert_eq!(
            state.pending_physical_request_id,
            old_request.wrapping_add(1)
        );
    }

    #[test]
    fn reproduction_right_overflow_is_sliced_to_owner_edge() {
        let window = reproduction_window();
        let owner = owner_5120();
        let neighbor = neighbor_800();
        let decision = project_physical_rect(window, owner, &[owner, neighbor]);
        match decision {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect, Rect::new(4320, 10, 800, 1440));
                let overlap_w = edge_end(window.x, window.width) - neighbor.x as i64;
                let overlap_h = overlap_len(
                    window.y as i64,
                    edge_end(window.y, window.height),
                    neighbor.y as i64,
                    edge_end(neighbor.y, neighbor.height),
                );
                assert_eq!((overlap_w, overlap_h), (800, 590));
            }
            other => panic!("expected constrained slice, got {other:?}"),
        }
    }

    #[test]
    fn slices_left_top_and_bottom_neighbors() {
        let owner = Rect::new(0, 0, 1000, 1000);
        let left = Rect::new(-800, 0, 800, 1000);
        let top = Rect::new(0, -600, 1000, 600);
        let bottom = Rect::new(0, 1000, 1000, 600);
        let overflow_left = Rect::new(-200, 100, 500, 400);
        match project_physical_rect(overflow_left, owner, &[owner, left]) {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect, Rect::new(0, 100, 300, 400));
            }
            other => panic!("{other:?}"),
        }
        let overflow_top = Rect::new(100, -200, 400, 500);
        match project_physical_rect(overflow_top, owner, &[owner, top]) {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect, Rect::new(100, 0, 400, 300));
            }
            other => panic!("{other:?}"),
        }
        let overflow_bottom = Rect::new(100, 800, 400, 400);
        match project_physical_rect(overflow_bottom, owner, &[owner, bottom]) {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect, Rect::new(100, 800, 400, 200));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn partial_orthogonal_overlap_is_required() {
        let owner = owner_5120();
        let neighbor = neighbor_800();
        let no_y_overlap = Rect::new(4320, 700, 1600, 700);
        assert_eq!(
            project_physical_rect(no_y_overlap, owner, &[owner, neighbor]),
            PhysicalDecision::Unchanged
        );
    }

    #[test]
    fn two_axes_and_multiple_neighbors_clip_independently() {
        let owner = Rect::new(0, 0, 1000, 1000);
        let right = Rect::new(1000, 0, 800, 1000);
        let bottom = Rect::new(0, 1000, 1000, 600);
        let window = Rect::new(800, 800, 400, 400);
        match project_physical_rect(window, owner, &[owner, right, bottom]) {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect, Rect::new(800, 800, 200, 200));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn negative_origins_and_mixed_scale_physical_pixels() {
        let owner = Rect::new(-1920, 0, 1920, 1080);
        let neighbor = Rect::new(0, 0, 2880, 1800);
        let window = Rect::new(-200, 0, 500, 1080);
        match project_physical_rect(window, owner, &[owner, neighbor]) {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect, Rect::new(-200, 0, 200, 1080));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn gaps_mirrors_and_corner_only_contacts_are_unchanged() {
        let owner = Rect::new(0, 0, 1000, 1000);
        let gapped = Rect::new(1010, 0, 800, 1000);
        let mirrored = Rect::new(0, 0, 1000, 1000);
        let corner = Rect::new(1000, 1000, 800, 600);
        let window = Rect::new(900, 900, 200, 200);
        assert_eq!(
            project_physical_rect(window, owner, &[owner, gapped]),
            PhysicalDecision::Unchanged
        );
        assert_eq!(
            project_physical_rect(window, owner, &[owner, mirrored]),
            PhysicalDecision::Unchanged
        );
        assert_eq!(
            project_physical_rect(window, owner, &[owner, corner]),
            PhysicalDecision::Unchanged
        );
    }

    #[test]
    fn zero_and_one_pixel_slices_and_idempotence() {
        let owner = Rect::new(0, 0, 1000, 1000);
        let neighbor = Rect::new(1000, 0, 800, 1000);
        let fully_past = Rect::new(1000, 0, 400, 400);
        match project_physical_rect(fully_past, owner, &[owner, neighbor]) {
            PhysicalDecision::Parked { rect } => {
                assert!(!rect.intersects(&owner));
                assert!(!rect.intersects(&neighbor));
            }
            other => panic!("{other:?}"),
        }
        let one_pixel = Rect::new(999, 0, 400, 400);
        match project_physical_rect(one_pixel, owner, &[owner, neighbor]) {
            PhysicalDecision::Constrained { rect, .. } => {
                assert_eq!(rect, Rect::new(999, 0, 1, 400));
                assert_eq!(
                    project_physical_rect(rect, owner, &[owner, neighbor]),
                    PhysicalDecision::Unchanged
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn nonparking_projection_does_not_query_native_insets() {
        let owner = Rect::new(0, 0, 1000, 1000);
        let neighbor = Rect::new(1000, 0, 800, 1000);
        for window in [Rect::new(100, 0, 400, 400), Rect::new(999, 0, 400, 400)] {
            assert_eq!(
                decide_physical_rect(window, owner, &[owner, neighbor], || {
                    panic!("nonparking placement must not query native insets")
                }),
                PhysicalDecision::Unchanged
            );
        }
    }

    #[test]
    fn clamped_parking_uses_insets_only_when_they_can_move_the_sentinel() {
        let sentinel = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD;
        let edge = sentinel + 400 + 128;
        for (x, y, expected_x, expected_y, expected_queries) in [
            (0, 0, sentinel, sentinel, 0),
            (edge, edge, sentinel, sentinel, 0),
            (edge - 1, edge, sentinel - 1, sentinel, 1),
            (edge, edge - 1, sentinel, sentinel - 1, 1),
        ] {
            let owner = Rect::new(x, y, 500, 500);
            let neighbor = Rect::new(x + 500, y, 500, 500);
            let window = Rect::new(neighbor.x, y, 400, 400);
            let queries = std::cell::Cell::new(0);
            let parked = decide_physical_rect(window, owner, &[owner, neighbor], || {
                queries.set(queries.get() + 1);
                (64, 64, 64, 64)
            });
            assert_eq!(
                parked,
                PhysicalDecision::Parked {
                    rect: Rect::new(expected_x, expected_y, 400, 400),
                }
            );
            assert_eq!(queries.get(), expected_queries, "monitor origin ({x}, {y})");
        }
    }

    #[test]
    fn zero_slice_parking_moves_past_a_monitor_near_the_recovery_sentinel() {
        let owner = Rect::new(-100_000, -100_000, 500, 500);
        let neighbor = Rect::new(-99_500, -100_000, 500, 500);
        let window = Rect::new(-99_500, -100_000, 400, 400);
        let insets = (7, 1, 7, 8);
        let parked = match decide_physical_rect(window, owner, &[owner, neighbor], || insets) {
            PhysicalDecision::Parked { rect } => rect,
            other => panic!("expected zero visible slice to park, got {other:?}"),
        };
        let outer = Rect::new(
            parked.x,
            parked.y,
            parked.width + insets.0 + insets.2,
            parked.height + insets.1 + insets.3,
        );
        assert!(leopardwm_platform_win32::is_move_offscreen_sentinel_rect(
            &outer
        ));
        assert!(parking_clears_monitors(outer, &[owner, neighbor]));
    }

    #[test]
    fn arithmetic_extremes_do_not_overflow() {
        let owner = Rect::new(i32::MIN / 2, 0, 1000, 1000);
        let neighbor = Rect::new(i32::MIN / 2 + 1000, 0, 1000, 1000);
        let window = Rect::new(i32::MIN / 2 + 900, 0, 400, 400);
        assert_eq!(
            project_physical_rect(window, owner, &[owner, neighbor]),
            PhysicalDecision::Constrained {
                rect: Rect::new(-1_073_740_924, 0, 100, 400),
            }
        );

        let owner = Rect::new(i32::MAX - 1000, 0, 1000, 1000);
        let neighbor = Rect::new(i32::MAX, 0, 1000, 1000);
        let window = Rect::new(i32::MAX - 100, 0, 400, 400);
        assert_eq!(
            project_physical_rect(window, owner, &[owner, neighbor]),
            PhysicalDecision::Constrained {
                rect: Rect::new(2_147_483_547, 0, 100, 400),
            }
        );
    }

    #[test]
    fn parks_retained_native_size_larger_than_slice() {
        let owner = owner_5120();
        let neighbor = neighbor_800();
        let window = Rect::new(5000, 10, 800, 1440);
        let slice = match project_physical_rect(window, owner, &[owner, neighbor]) {
            PhysicalDecision::Constrained { rect, .. } => rect,
            other => panic!("{other:?}"),
        };
        assert!(slice.width < window.width);
        let parked = offscreen_park_rect(window, &[owner, neighbor], (7, 1, 7, 8));
        assert_eq!((parked.width, parked.height), (window.width, window.height));
        let outer = Rect::new(parked.x, parked.y, parked.width + 14, parked.height + 9);
        assert!(leopardwm_platform_win32::is_move_offscreen_sentinel_rect(
            &outer
        ));
        assert!(parking_clears_monitors(outer, &[owner, neighbor]));
    }

    #[test]
    fn empty_acknowledgement_ignores_stale_and_superseded_requests() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1080)],
        );
        state.apply_physical_projection(Vec::new());
        let (stale_request, stale_invalidation) = state.physical_request_ids();
        let applied = state.last_applied_physical_invalidation;
        let topology = state.last_topology_signature.clone();

        state.bump_physical_invalidation();
        state.acknowledge_empty_physical_state(stale_request, stale_invalidation, true);
        assert_eq!(state.last_applied_physical_invalidation, applied);
        assert_eq!(state.last_topology_signature, topology);
        assert_eq!(state.pending_physical_request_id, stale_request);
        assert_eq!(state.inflight_request_id, Some(stale_request));
        assert!(state.inflight_origins.contains_key(&stale_request));

        state.apply_physical_projection(Vec::new());
        let (newer_request, newer_invalidation) = state.physical_request_ids();
        assert_ne!(newer_request, stale_request);
        state.acknowledge_empty_physical_state(stale_request, stale_invalidation, true);
        assert_eq!(state.pending_physical_request_id, newer_request);
        assert_eq!(state.pending_physical_invalidation_id, newer_invalidation);
        assert_eq!(state.inflight_request_id, Some(newer_request));
        assert!(state.inflight_origins.contains_key(&newer_request));
        assert!(!state.inflight_origins.contains_key(&stale_request));
        assert_eq!(state.last_applied_physical_invalidation, applied);
        assert_eq!(state.last_topology_signature, topology);
    }

    #[test]
    fn empty_acknowledgement_is_fail_closed_without_logical_emptiness_or_prior_evidence() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1920, 1080)],
        );
        state.apply_physical_projection(Vec::new());
        let (empty_request, empty_invalidation) = state.physical_request_ids();
        let applied = state.last_applied_physical_invalidation;
        let topology = state.last_topology_signature.clone();
        state.acknowledge_empty_physical_state(empty_request, empty_invalidation, false);
        assert_eq!(state.last_applied_physical_invalidation, applied);
        assert_eq!(state.last_topology_signature, topology);
        assert_eq!(state.pending_physical_request_id, empty_request);

        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(800))
            .unwrap();
        state.apply_physical_projection(vec![placement(
            100,
            Rect::new(0, 0, 800, 1040),
            Visibility::Visible,
        )]);
        let (failed_request, failed_invalidation) = state.physical_request_ids();
        state.abandon_physical_request(failed_request, failed_invalidation);
        assert!(!state.last_physical_presentations[&100].confirmed);
        let applied = state.last_applied_physical_invalidation;
        let topology = state.last_topology_signature.clone();
        state.apply_physical_projection(Vec::new());
        let (later_request, later_invalidation) = state.physical_request_ids();
        state.acknowledge_empty_physical_state(later_request, later_invalidation, true);
        assert_eq!(state.last_applied_physical_invalidation, applied);
        assert_eq!(state.last_topology_signature, topology);
        assert!(!state.last_physical_presentations[&100].confirmed);
        assert_eq!(state.pending_physical_request_id, later_request);
        assert!(state.inflight_origins.contains_key(&later_request));
    }

    #[test]
    fn tab_strip_uses_its_own_orthogonal_span() {
        let owner = Rect::new(0, 0, 1000, 1000);
        let above = Rect::new(0, -40, 1000, 40);
        let window = Rect::new(100, 0, 400, 800);
        assert_eq!(
            project_physical_rect(window, owner, &[owner, above]),
            PhysicalDecision::Unchanged
        );
        let strip = tab_strip_rect(window, 28, 8);
        assert_eq!(strip, Rect::new(100, -36, 400, 28));
        assert_eq!(
            project_physical_rect(strip, owner, &[owner, above]),
            PhysicalDecision::Parked {
                rect: Rect::new(-32_768, -32_768, 400, 28),
            }
        );
    }

    #[test]
    fn parks_at_recoverable_sentinel_when_a_horizontal_neighbor_blocks_the_side() {
        const WIN: Rect = Rect {
            x: 6000,
            y: 10,
            width: 800,
            height: 600,
        };
        let owner = owner_5120();
        let right = Rect::new(5120, 0, 1920, 1080);
        let parked = offscreen_park_rect(WIN, &[owner, right], (0, 0, 0, 0));
        let sentinel = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD;
        assert_eq!((parked.x, parked.y), (sentinel, sentinel));
        assert_eq!((parked.width, parked.height), (WIN.width, WIN.height));
        assert!(![owner, right].iter().any(|m| parked.intersects(m)));
    }

    #[test]
    fn parks_at_recoverable_sentinel_when_stacked_vertically() {
        const WIN: Rect = Rect {
            x: 6000,
            y: 10,
            width: 800,
            height: 600,
        };
        let owner = Rect::new(0, 1080, 1920, 1080);
        let above = Rect::new(0, 0, 1920, 1080);
        let below = Rect::new(0, 2160, 1920, 1080);
        let parked = offscreen_park_rect(WIN, &[owner, above, below], (0, 0, 0, 0));
        let sentinel = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD;
        assert_eq!((parked.x, parked.y), (sentinel, sentinel));
        assert!(![owner, above, below].iter().any(|m| parked.intersects(m)));
    }

    #[test]
    fn parks_at_recoverable_sentinel_when_other_edges_are_taken() {
        const WIN: Rect = Rect {
            x: 6000,
            y: 10,
            width: 800,
            height: 600,
        };
        let owner = Rect::new(2000, 0, 1000, 1000);
        let below = Rect::new(2000, 1000, 1000, 1000);
        let above = Rect::new(2000, -1000, 1000, 1000);
        let right = Rect::new(3000, 0, 1000, 1000);
        let parked = offscreen_park_rect(WIN, &[owner, below, above, right], (0, 0, 0, 0));
        let sentinel = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD;
        assert_eq!((parked.x, parked.y), (sentinel, sentinel));
        assert!(![owner, below, above, right]
            .iter()
            .any(|m| parked.intersects(m)));
    }

    #[test]
    fn falls_back_to_the_far_sentinel_when_boxed_in_on_all_sides() {
        const WIN: Rect = Rect {
            x: 6000,
            y: 10,
            width: 800,
            height: 600,
        };
        let owner = Rect::new(0, 0, 1000, 1000);
        let neighbors = [
            owner,
            Rect::new(-2000, 0, 2000, 1000),
            Rect::new(1000, 0, 2000, 1000),
            Rect::new(0, -2000, 1000, 2000),
            Rect::new(0, 1000, 1000, 2000),
        ];
        let parked = offscreen_park_rect(WIN, &neighbors, (0, 0, 0, 0));
        let sentinel = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD;
        assert_eq!((parked.x, parked.y), (sentinel, sentinel));
    }

    #[test]
    fn wrapper_reparks_bleeding_hidden_and_leaves_projection_to_slice_visible() {
        let owner = monitor(1, 0, 0, 5120, 1440);
        let right = monitor(2, 5120, 0, 1920, 1080);
        let monitors: HashMap<MonitorId, MonitorInfo> = [(1, owner.clone()), (2, right.clone())]
            .into_iter()
            .collect();
        let visible = Rect::new(5200, 10, 400, 400);
        let non_bleed = Rect::new(-500, 10, 400, 400);
        let bleeding = Rect::new(5300, 10, 400, 400);
        let mut placements = vec![
            placement(10, visible, Visibility::Visible),
            placement(20, non_bleed, Visibility::OffScreenLeft),
            placement(30, bleeding, Visibility::OffScreenRight),
        ];
        park_offscreen_avoiding_neighbors(&mut placements, 1, &monitors, OffscreenMode::Bleed);
        assert_eq!(placements[0].rect, visible, "visible placement untouched");
        assert_eq!(
            placements[1].rect, non_bleed,
            "non-bleeding off-screen untouched"
        );
        assert_ne!(placements[2].rect, bleeding, "bleeding placement re-parked");
        assert!(![owner.rect, right.rect]
            .iter()
            .any(|m| placements[2].rect.intersects(m)));
        match project_physical_rect(visible, owner.rect, &[owner.rect, right.rect]) {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect.x + rect.width, owner.rect.x + owner.rect.width);
            }
            PhysicalDecision::Parked { .. } => {}
            other => panic!("visible crossing must be projected, got {other:?}"),
        }
    }

    #[test]
    fn park_mode_projects_monitor_arrangements_without_changing_bleed() {
        let cases = [
            (
                "touching partial",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 0, 1000, 1000),
                Rect::new(900, 100, 300, 300),
                true,
                false,
            ),
            (
                "touching outside",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 0, 1000, 1000),
                Rect::new(1000, 100, 300, 300),
                true,
                true,
            ),
            (
                "stacked peek",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 0, 1000, 1000, 1000),
                Rect::new(900, 100, 300, 300),
                false,
                false,
            ),
            (
                "offset overlap",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 500, 1000, 1000),
                Rect::new(900, 600, 300, 300),
                true,
                false,
            ),
            (
                "gap peek",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1200, 0, 1000, 1000),
                Rect::new(900, 100, 200, 300),
                false,
                false,
            ),
            (
                "outside owner in gap",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1500, 0, 1000, 1000),
                Rect::new(1050, 100, 200, 300),
                true,
                false,
            ),
            (
                "gap neighbor",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1200, 0, 1000, 1000),
                Rect::new(900, 100, 350, 300),
                true,
                false,
            ),
            (
                "corner contact",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 1000, 1000, 1000),
                Rect::new(900, 700, 200, 300),
                false,
                false,
            ),
            (
                "corner overlap",
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 1000, 1000, 1000),
                Rect::new(900, 900, 200, 200),
                true,
                false,
            ),
            (
                "mixed dpi",
                MonitorInfo {
                    scale_factor: 1.25,
                    ..monitor(1, 0, 0, 1920, 1080)
                },
                monitor(2, 1920, 0, 2560, 1440),
                Rect::new(1700, 100, 600, 700),
                true,
                false,
            ),
        ];
        for (name, owner, neighbor, rect, park_expected, bleed_expected) in cases {
            for (mode, expected) in [
                (OffscreenMode::Park, park_expected),
                (OffscreenMode::Bleed, bleed_expected),
            ] {
                let mut config = crate::config::Config::default();
                config.layout.offscreen_mode = mode;
                let mut state =
                    AppState::new_with_config(config, vec![owner.clone(), neighbor.clone()]);
                state.workspaces.get_mut(&1).unwrap()[0]
                    .insert_window(100, Some(300))
                    .unwrap();
                state.injected_window_maximized.insert(100, false);
                let result = state.apply_physical_projection(vec![placement(
                    100,
                    rect,
                    Visibility::Visible,
                )]);
                assert_eq!(
                    result[0].visibility != Visibility::Visible,
                    expected,
                    "{name} {mode:?}"
                );
                if expected {
                    assert!(
                        parking_clears_monitors(result[0].rect, &[owner.rect, neighbor.rect]),
                        "{name} {mode:?}"
                    );
                } else {
                    assert_eq!(result[0].rect, rect, "{name} {mode:?}");
                }
            }
        }
    }

    #[test]
    #[ignore = "park mode currently parks a focused fitting column centered across a neighboring monitor"]
    fn park_mode_keeps_focused_column_visible_with_uneven_outer_gaps() {
        let mut config = crate::config::Config::default();
        config.layout.offscreen_mode = OffscreenMode::Park;
        config.layout.gap = 0;
        config.layout.outer_gap_left = 0;
        config.layout.outer_gap_right = 100;
        config.layout.outer_gap_top = 0;
        config.layout.outer_gap_bottom = 0;
        let owner = monitor(1, 0, 0, 1000, 1000);
        let neighbor = monitor(2, -1000, 0, 1000, 1000);
        let mut state = AppState::new_with_config(config, vec![owner.clone(), neighbor]);
        state.injected_window_maximized.insert(0, false);
        let workspace = &mut state.workspaces.get_mut(&1).unwrap()[0];
        workspace.insert_window(0, Some(950)).unwrap();
        workspace.ensure_focused_visible(1000);
        let logical = workspace.compute_placements_animated(owner.work_area);
        let physical = state.apply_physical_projection(logical);
        assert_eq!(physical[0].visibility, Visibility::Visible);
        assert!(physical[0].rect.x >= owner.rect.x);
        assert!(
            edge_end(physical[0].rect.x, physical[0].rect.width)
                <= edge_end(owner.rect.x, owner.rect.width)
        );
    }

    #[test]
    fn park_mode_groups_only_members_of_the_same_row_column() {
        let mut config = crate::config::Config::default();
        config.layout.offscreen_mode = OffscreenMode::Park;
        let mut state = AppState::new_with_config(
            config,
            vec![
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 500, 1000, 500),
            ],
        );
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.set_row_layout(&[0.5, 0.5]);
        ws.insert_window_in_row(100, 0, Some(300)).unwrap();
        ws.insert_window_in_row_column(200, 0, 0).unwrap();
        ws.insert_window_in_row(300, 1, Some(300)).unwrap();
        for id in [100, 200, 300] {
            state.injected_window_maximized.insert(id, false);
        }
        let mut row_one = placement(300, Rect::new(900, 100, 300, 300), Visibility::Visible);
        row_one.row_index = 1;
        let result = state.apply_physical_projection(vec![
            placement(100, Rect::new(900, 100, 300, 300), Visibility::Visible),
            placement(200, Rect::new(900, 600, 300, 300), Visibility::Visible),
            row_one,
        ]);
        assert_ne!(result[0].visibility, Visibility::Visible);
        assert_ne!(result[1].visibility, Visibility::Visible);
        assert_eq!(result[2].visibility, Visibility::Visible);
    }

    #[test]
    fn park_mode_treats_synthetic_exit_windows_individually() {
        let mut config = crate::config::Config::default();
        config.layout.offscreen_mode = OffscreenMode::Park;
        let mut state = AppState::new_with_config(
            config,
            vec![
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 0, 1000, 1000),
            ],
        );
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.insert_window(100, Some(300)).unwrap();
        ws.insert_window(200, Some(300)).unwrap();
        for id in [100, 200] {
            state.injected_window_maximized.insert(id, false);
        }
        state.reduce_motion = false;
        let starts = HashMap::from([
            (100, Rect::new(900, 0, 300, 300)),
            (200, Rect::new(100, 0, 300, 300)),
        ]);
        state.start_workspace_switch_transition(starts.clone(), starts, 100);
        let result = state.apply_physical_projection(vec![
            placement(100, Rect::new(900, 0, 300, 300), Visibility::Visible),
            placement(200, Rect::new(100, 0, 300, 300), Visibility::Visible),
        ]);
        assert_ne!(result[0].visibility, Visibility::Visible);
        assert_eq!(result[1].visibility, Visibility::Visible);
    }

    #[test]
    fn park_mode_oversized_column_keeps_bleed_behavior() {
        let mut config = crate::config::Config::default();
        config.layout.offscreen_mode = OffscreenMode::Park;
        let mut state = AppState::new_with_config(
            config,
            vec![
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1000, 0, 1000, 1000),
            ],
        );
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.insert_window(100, Some(1100)).unwrap();
        ws.insert_window_in_column(200, 0).unwrap();
        for id in [100, 200] {
            state.injected_window_maximized.insert(id, false);
        }
        for oversized in [Rect::new(100, 0, 1100, 500), Rect::new(100, 0, 300, 1100)] {
            let logical = vec![
                placement(100, oversized, Visibility::Visible),
                placement(200, Rect::new(900, 500, 300, 500), Visibility::Visible),
            ];
            let result = state.apply_physical_projection(logical.clone());
            assert_eq!(result[0].rect, logical[0].rect);
            assert_eq!(result[1].rect, logical[1].rect);
            assert!(result.iter().all(|p| p.visibility == Visibility::Visible));
        }
    }

    #[test]
    fn park_mode_scroll_and_stationary_columns_follow_motion_in_both_apply_paths() {
        use crate::state::TestApplyPlacementsBehavior;
        use crate::tests::display_change_regression::{FixtureDesktop, PlacementOwner};
        use std::time::Duration;

        let _desktop = FixtureDesktop::enter();
        let stationary = PlacementOwner::spawn_at(Rect::new(0, 0, 100, 100));
        let row_prefix = PlacementOwner::spawn_at(Rect::new(0, 0, 100, 100));
        let stationary_row = PlacementOwner::spawn_at(Rect::new(0, 0, 100, 100));
        stationary.resume();
        row_prefix.resume();
        stationary_row.resume();
        let mut failures = Vec::new();
        for frame_first in [true, false] {
            let mut config = crate::config::Config::default();
            config.layout.offscreen_mode = OffscreenMode::Park;
            config.layout.center_past_edges = true;
            config.layout.gap = 0;
            config.layout.outer_gap_left = 0;
            config.layout.outer_gap_right = 0;
            config.layout.outer_gap_top = 0;
            config.layout.outer_gap_bottom = 0;
            config.behavior.swap_chain_ghost_animation = false;
            let mut state = AppState::new_with_config(
                config,
                vec![
                    monitor(1, 0, 0, 1000, 1000),
                    monitor(2, 1000, 0, 1000, 1000),
                ],
            );
            state.paused = false;
            state.reduce_motion = false;
            state.injected_window_maximized.insert(0, false);
            for id in [
                stationary.window_id,
                row_prefix.window_id,
                stationary_row.window_id,
            ] {
                state.injected_window_maximized.insert(id, false);
            }
            state.injected_apply_placements_behavior =
                Some(TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO));
            let moving = &mut state.workspaces.get_mut(&1).unwrap()[0];
            moving.set_row_layout(&[0.5, 0.5]);
            moving.insert_window_in_row(0, 0, Some(400)).unwrap();
            moving
                .insert_window_in_row(row_prefix.window_id, 1, Some(800))
                .unwrap();
            moving
                .insert_window_in_row(stationary_row.window_id, 1, Some(400))
                .unwrap();
            moving.set_scroll_offset_for_row(0, -800.0);
            moving.animate_scroll_to_for_row(
                0,
                0.0,
                Some(100),
                Some(leopardwm_core_layout::Easing::Linear),
            );
            let idle = &mut state.workspaces.get_mut(&2).unwrap()[0];
            idle.insert_window(stationary.window_id, Some(400)).unwrap();
            idle.set_scroll_offset(200.0);
            state.tick_animations(10);
            let placements =
                state.workspaces[&1][0].compute_placements_animated(state.layout_viewport(1));
            let moving_rect = placements.iter().find(|p| p.window_id == 0).unwrap().rect;
            let idle_row = placements
                .iter()
                .find(|p| p.window_id == stationary_row.window_id)
                .unwrap();
            assert_eq!(idle_row.row_index, 1);
            assert_eq!(idle_row.visibility, Visibility::Visible);
            let idle_row_rect = idle_row.rect;
            assert!(state.workspaces[&1][0].is_animating_for_row(0));
            assert!(!state.workspaces[&1][0].is_animating_for_row(1));
            let idle_rect = state.workspaces[&2][0]
                .compute_placements_animated(state.layout_viewport(2))[0]
                .rect;
            assert!(
                moving_rect.x < 1000 && moving_rect.x + moving_rect.width > 1000,
                "moving={moving_rect:?}"
            );
            assert!(
                idle_rect.x < 1000 && idle_rect.x + idle_rect.width > 1000,
                "idle={idle_rect:?}"
            );
            assert!(
                idle_row_rect.x < 1000 && idle_row_rect.x + idle_row_rect.width > 1000,
                "stationary row={idle_row_rect:?}"
            );
            let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
            let worker = crate::animation_worker::AnimationWorkerHandle::spawn(
                event_tx,
                state.apply_worker_cancelled.clone(),
            )
            .unwrap();
            let release = worker.block_for_test();
            for frame in [frame_first, !frame_first] {
                if frame {
                    assert!(state.send_animation_frame(&worker).unwrap());
                } else {
                    state.apply_layout().unwrap();
                }
                let actual_moving = state.expected_physical_rect(0);
                let idle_parked = state.is_physically_parked(stationary.window_id);
                let stationary_row_parked = state.is_physically_parked(stationary_row.window_id);
                if actual_moving != Some(moving_rect) || !idle_parked || !stationary_row_parked {
                    failures.push(format!("frame_first={frame_first} frame={frame}: moving={actual_moving:?} expected={moving_rect:?}, idle_parked={idle_parked}, stationary_row_parked={stationary_row_parked}"));
                }
            }
            state.apply_worker_cancelled.store(true, Ordering::SeqCst);
            release.send(()).unwrap();
            drop(worker);
            state.apply_worker_cancelled.store(false, Ordering::SeqCst);
            state.tick_animations(100);
            state.apply_layout().unwrap();
            assert!(state.is_physically_parked(stationary.window_id));
            assert!(state.is_physically_parked(stationary_row.window_id));
            let parked = state.prepare_physical_placements_with_parked(
                vec![placement(0, moving_rect, Visibility::Visible)],
                &Default::default(),
                |_| false,
            );
            assert_ne!(parked[0].visibility, Visibility::Visible);
        }
        assert!(failures.is_empty(), "{}", failures.join("; "));
    }

    #[test]
    fn park_mode_settled_projection_parks_overlapping_columns() {
        for layout_transition in [false, true] {
            let mut config = crate::config::Config::default();
            config.layout.offscreen_mode = OffscreenMode::Park;
            config.layout.gap = 0;
            config.layout.outer_gap_left = 0;
            config.layout.outer_gap_right = 0;
            config.layout.outer_gap_top = 0;
            config.layout.outer_gap_bottom = 0;
            config.behavior.swap_chain_ghost_animation = false;
            config.animation.easing = leopardwm_core_layout::Easing::Linear;
            let neighbor = monitor(2, 1000, 0, 1000, 1000);
            let mut state = AppState::new_with_config(
                config,
                vec![monitor(1, 0, 0, 1000, 1000), neighbor.clone()],
            );
            state.injected_window_maximized.insert(0, false);
            state.reduce_motion = false;
            state.workspaces.get_mut(&1).unwrap()[0]
                .insert_window(0, Some(400))
                .unwrap();
            if layout_transition {
                state.start_layout_transition_with_duration(
                    HashMap::from([(0, Rect::new(800, 0, 400, 1000))]),
                    100,
                );
            } else {
                let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
                ws.set_scroll_offset(-800.0);
                ws.animate_scroll_to(0.0, Some(100), Some(leopardwm_core_layout::Easing::Linear));
            }
            for (frame, delta) in [0, 20, 20, 20, 20, 20].into_iter().enumerate() {
                if delta != 0 {
                    state.tick_animations(delta);
                }
                let viewport = state.layout_viewport(1);
                let mut logical = state.workspaces[&1][0].compute_placements_animated(viewport);
                park_offscreen_avoiding_neighbors(
                    &mut logical,
                    1,
                    &state.monitors,
                    OffscreenMode::Park,
                );
                if let Some(transition) = &state.layout_transition {
                    AppState::apply_transition_interpolation(transition, &mut logical);
                }
                let logical_rect = logical[0].rect;
                let dispatched = state.prepare_physical_placements_with_parked(
                    logical,
                    &Default::default(),
                    |_| false,
                );
                assert_eq!(dispatched.len(), 1);
                let physical = &dispatched[0];
                if physical.visibility == Visibility::Visible {
                    if layout_transition || !state.workspaces[&1][0].is_animating_for_row(0) {
                        assert!(
                            !rects_overlap_positive(physical.rect, neighbor.rect),
                            "transition={layout_transition} frame={frame}"
                        );
                    }
                } else {
                    assert!(state.is_physically_parked(0));
                    assert_eq!(state.project_decoration_rect(0, logical_rect), None);
                    assert!(!state.physical_landing_is_safe_to_expose(0));
                    assert_eq!(state.acknowledged_visible_rect(0), None);
                }
                if frame == 0 && layout_transition {
                    assert_ne!(
                        physical.visibility,
                        Visibility::Visible,
                        "transition={layout_transition} logical={logical_rect:?}"
                    );
                }
                if frame == 5 {
                    assert_eq!(physical.visibility, Visibility::Visible);
                    assert_eq!(physical.rect, Rect::new(0, 0, 400, 1000));
                }
            }
        }
    }

    #[test]
    fn park_mode_reparks_interpolated_nonvisible_frames() {
        let mut config = crate::config::Config::default();
        config.layout.offscreen_mode = OffscreenMode::Park;
        config.animation.easing = leopardwm_core_layout::Easing::Linear;
        config.behavior.swap_chain_ghost_animation = false;
        let neighbor = monitor(2, 1000, 0, 1000, 1000);
        let mut state =
            AppState::new_with_config(config, vec![monitor(1, 0, 0, 1000, 1000), neighbor.clone()]);
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(0, Some(300))
            .unwrap();
        state.reduce_motion = false;
        state.start_layout_transition_with_duration(
            HashMap::from([(0, Rect::new(1100, 0, 300, 300))]),
            10000,
        );
        let sentinel = leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD;
        let mut frame = vec![placement(
            0,
            Rect::new(sentinel, sentinel, 300, 300),
            Visibility::OffScreenRight,
        )];
        AppState::apply_transition_interpolation(
            state.layout_transition.as_ref().unwrap(),
            &mut frame,
        );
        assert!(rects_overlap_positive(frame[0].rect, neighbor.rect));
        state.repark_interpolated_nonvisible(&mut frame);
        assert!(!rects_overlap_positive(frame[0].rect, neighbor.rect));
        assert!(frame[0].rect.x <= sentinel && frame[0].rect.y <= sentinel);
    }

    #[test]
    fn park_mode_parks_nonvisible_placements_even_without_neighbor_overlap() {
        let monitors = [(1, monitor(1, 0, 0, 1000, 1000))].into_iter().collect();
        let logical = placement(10, Rect::new(-400, 20, 300, 300), Visibility::OffScreenLeft);
        for mode in [OffscreenMode::Bleed, OffscreenMode::Park] {
            let mut placements = vec![logical.clone()];
            park_offscreen_avoiding_neighbors(&mut placements, 1, &monitors, mode);
            if mode == OffscreenMode::Park {
                assert!(
                    placements[0].rect.x <= leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD
                );
                assert!(
                    placements[0].rect.y <= leopardwm_platform_win32::MOVE_OFFSCREEN_SENTINEL_COORD
                );
            } else {
                assert_eq!(placements[0].rect, logical.rect);
            }
        }
    }

    #[test]
    fn changing_offscreen_mode_invalidates_the_physical_fast_path() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![monitor(1, 0, 0, 1000, 1000)],
        );
        state.injected_enumerated_windows = Some(Vec::new());
        state.last_applied_physical_invalidation =
            state.physical_invalidation_id.load(Ordering::SeqCst);
        state.last_topology_signature = topology_signature(&state.monitors);
        assert!(state.physical_fast_path_ok());
        let mut config = state.config.clone();
        config.layout.offscreen_mode = OffscreenMode::Park;
        state.apply_config(config);
        assert!(!state.physical_fast_path_ok());
    }

    #[test]
    fn park_mode_suppresses_ghost_sweeps_across_a_gapped_neighbor() {
        let mut state = AppState::new_with_config(
            crate::config::Config::default(),
            vec![
                monitor(1, 0, 0, 1000, 1000),
                monitor(2, 1200, 0, 1000, 1000),
            ],
        );
        state.workspaces.get_mut(&1).unwrap()[0]
            .insert_window(100, Some(300))
            .unwrap();
        let start = Rect::new(700, 100, 300, 300);
        let target = Rect::new(1250, 100, 300, 300);
        assert!(!state.swept_rect_meets_protected_boundary(100, start, target));
        state.config.layout.offscreen_mode = OffscreenMode::Park;
        assert!(state.swept_rect_meets_protected_boundary(100, start, target));
        assert!(!state.swept_rect_meets_protected_boundary(
            100,
            start,
            Rect::new(900, 100, 300, 300)
        ));
    }

    #[test]
    fn wrapper_is_a_no_op_when_the_owner_monitor_is_missing() {
        let right = monitor(2, 5120, 0, 1920, 1080);
        let monitors: HashMap<MonitorId, MonitorInfo> = [(2, right)].into_iter().collect();
        let orig = Rect::new(5300, 10, 400, 400);
        let mut placements = vec![placement(30, orig, Visibility::OffScreenRight)];
        park_offscreen_avoiding_neighbors(&mut placements, 1, &monitors, OffscreenMode::Bleed);
        assert_eq!(placements[0].rect, orig);
    }

    #[test]
    fn decorated_extent_reuses_projection() {
        let owner = owner_5120();
        let neighbor = neighbor_800();
        let content = Rect::new(5000, 10, 200, 400);
        let overlay = expand_border_overlay(content, 4, true);
        assert!(overlay.width > content.width);
        match project_physical_rect(overlay, owner, &[owner, neighbor]) {
            PhysicalDecision::Constrained { rect } => {
                assert_eq!(rect.x + rect.width, owner.x + owner.width);
            }
            other => panic!("{other:?}"),
        }
    }
}
