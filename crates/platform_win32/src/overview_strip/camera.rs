//! Where every workspace and window of the strip is drawn at a given instant.
//!
//! Workspaces are stacked top to bottom in one shared world, and a camera maps
//! that world onto the overlay's client area. Time is always passed in, so the
//! motion is a pure function of the models received and when they arrived.

use std::sync::Arc;
use std::time::{Duration, Instant};

use leopardwm_core_layout::{Easing, Rect};

use super::{StripBorder, StripModel, StripTabs, StripWorkspace};
use crate::border::BorderPosition;

/// Distance between the tops of neighboring workspaces, in work area
/// heights. The excess over 1 is the gap, which keeps the neighbors of the
/// active workspace off screen at desktop zoom.
const PITCH: f64 = 1.1;
/// Nominal workspace label font size in pixels at 96 DPI.
const BASE_LABEL_FONT_PX: f64 = 20.0;
/// Maximum fraction of the scaled inter-workspace pitch gap a label's font may use.
const LABEL_GAP_FRACTION: f64 = 0.6;
/// Smallest legible label font size; smaller labels are omitted.
const MIN_LABEL_FONT_PX: i32 = 9;

/// Edges rather than a size, so that neighbors which share an edge still share
/// it after scaling and rounding.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Area {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Area {
    /// Every edge moved outward by `by`, or inward when it is negative.
    fn grown(self, by: f64) -> Self {
        Self {
            left: self.left - by,
            top: self.top - by,
            right: self.right + by,
            bottom: self.bottom + by,
        }
    }
}

impl Area {
    /// Where `strip` goes when this is the window below it.
    fn tab_strip(self, strip: &StripTabs) -> Self {
        let bottom = self.top - f64::from(strip.gap);
        Self {
            top: bottom - f64::from(strip.height),
            bottom,
            ..self
        }
    }
}

/// Movement of one area through the world, timed by the scene's motion clock.
#[derive(Debug, Clone, Copy)]
struct Glide {
    from: Area,
    to: Area,
}

impl Glide {
    fn resting(area: Area) -> Self {
        Self {
            from: area,
            to: area,
        }
    }

    fn at(&self, progress: f64) -> Area {
        Area {
            left: lerp(self.from.left, self.to.left, progress),
            top: lerp(self.from.top, self.to.top, progress),
            right: lerp(self.from.right, self.to.right, progress),
            bottom: lerp(self.from.bottom, self.to.bottom, progress),
        }
    }

    /// The glide that leaves where `old` is displayed and ends at this target.
    fn starting_from(self, old: Glide, progress: f64) -> Self {
        Self {
            from: old.at(progress),
            to: self.to,
        }
    }
}

fn lerp(from: f64, to: f64, progress: f64) -> f64 {
    from + (to - from) * progress
}

#[derive(Debug, Clone, Copy)]
struct Clock {
    started: Instant,
    duration: Duration,
    easing: Easing,
}

impl Clock {
    fn new(started: Instant, duration: Duration, easing: Easing) -> Self {
        Self {
            started,
            duration,
            easing,
        }
    }

    /// Eased progress from 0 to 1.
    fn progress(&self, now: Instant) -> f64 {
        if self.duration.is_zero() {
            return 1.0;
        }
        let elapsed = now.saturating_duration_since(self.started);
        self.easing
            .apply(elapsed.as_secs_f64() / self.duration.as_secs_f64())
    }

    fn is_done(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.started) >= self.duration
    }
}

#[derive(Debug, Clone)]
struct Lane {
    workspace_index: usize,
    label: String,
    area: Glide,
    /// Back to front.
    tiles: Vec<Tile>,
}

#[derive(Debug, Clone)]
struct Tile {
    window_id: u64,
    area: Glide,
    focused: bool,
    tab_strip: Option<Arc<StripTabs>>,
}

/// Destination rects for one frame, in client pixels and model order.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Frame {
    /// The whole area of each workspace, which is where its wallpaper goes.
    pub(super) workspaces: Vec<WorkspaceFrame>,
    /// Drawn with their owning window in `windows`.
    pub(super) tab_strips: Vec<TabStripFrame>,
    /// Later entries are drawn over earlier ones.
    pub(super) windows: Vec<WindowFrame>,
    /// `None` when there is no border to draw.
    pub(super) border: Option<BorderFrame>,
    /// Top, bottom, left, and right dimming rects around the active workspace viewport.
    pub(super) shade: [Rect; 4],
    /// Workspace labels, positioned above each workspace's projected top-left corner.
    pub(super) workspace_labels: Vec<WorkspaceLabelFrame>,
    /// COLORREF byte order (`0x00BBGGRR`).
    pub(super) backdrop_bgr: u32,
    pub(super) background_opacity: u8,
    pub(super) backdrop_rect: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkspaceLabelFrame {
    pub(super) workspace_index: usize,
    pub(super) label: String,
    pub(super) rect: Rect,
    pub(super) font_px: i32,
    pub(super) active: bool,
}

/// The focus border in one frame, corners included.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct BorderFrame {
    /// The focused window.
    pub(super) window_id: u64,
    pub(super) rect: Rect,
    /// Width and height at desktop zoom, once the window has come to rest.
    pub(super) size: (i32, i32),
    pub(super) style: StripBorder,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct TabStripFrame {
    /// The visible window in the tabbed column that owns this strip.
    pub(super) window_id: u64,
    pub(super) strip: Arc<StripTabs>,
    pub(super) rect: Rect,
    /// Width and height at desktop zoom, once the column has come to rest.
    pub(super) size: (i32, i32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WorkspaceFrame {
    pub(super) workspace_index: usize,
    pub(super) rect: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct WindowFrame {
    pub(super) window_id: u64,
    pub(super) rect: Rect,
}

/// What lies under a point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Hit {
    Window {
        window_id: u64,
    },
    /// A tab standing for this window, which may be hidden.
    Tab {
        window_id: u64,
    },
    Workspace {
        workspace_index: usize,
    },
}

/// The camera and everything it looks at.
#[derive(Debug, Clone)]
pub(super) struct Scene {
    width: f64,
    height: f64,
    scale_factor: f64,
    /// [`StripModel::zoom`] of the latest model.
    zoom: f64,
    backdrop_bgr: u32,
    background_opacity: u8,
    zoom_ms: u32,
    active_workspace: usize,
    /// [`StripModel::border`] of the latest model.
    border: Option<StripBorder>,
    openness_from: f64,
    openness_to: f64,
    openness_clock: Clock,
    /// World y of the top of the view at desktop zoom.
    camera_from: f64,
    camera_to: f64,
    /// Shared by the camera and every glide, so they stay in step.
    motion_clock: Clock,
    lanes: Vec<Lane>,
}

impl Scene {
    /// A scene that starts as the desktop and zooms out to `model`. `width` and
    /// `height` are the work area size in pixels.
    pub(super) fn open(
        width: i32,
        height: i32,
        scale_factor: f64,
        model: &StripModel,
        now: Instant,
    ) -> Self {
        let width = f64::from(width.max(0));
        let height = f64::from(height.max(0));
        let (lanes, camera) = arrange(width, height, model);
        let zoom_duration = Duration::from_millis(model.zoom_ms.into());
        Self {
            width,
            height,
            scale_factor,
            zoom: model.zoom,
            backdrop_bgr: model.backdrop_bgr,
            background_opacity: model.background_opacity,
            zoom_ms: model.zoom_ms,
            active_workspace: model.active_workspace,
            border: model.border,
            openness_from: 0.0,
            openness_to: 1.0,
            openness_clock: Clock::new(now, zoom_duration, model.easing),
            camera_from: camera,
            camera_to: camera,
            motion_clock: Clock::new(now, Duration::ZERO, model.easing),
            lanes,
        }
    }

    /// Head for `model` from wherever things are displayed now. The running
    /// motion is left alone unless something already on the strip has a new
    /// target, so that repeated models do not stretch it out.
    pub(super) fn update(&mut self, model: &StripModel, now: Instant) {
        let (mut lanes, camera) = arrange(self.width, self.height, model);
        let moved = camera != self.camera_to
            || lanes.iter().any(|lane| {
                self.lane(lane.workspace_index)
                    .is_some_and(|old| old.area.to != lane.area.to)
                    || lane.tiles.iter().any(|tile| {
                        self.tile(tile.window_id)
                            .is_some_and(|old| old.area.to != tile.area.to)
                    })
            });

        let progress = self.motion_clock.progress(now);
        let carry = |new: Glide, old: Glide| {
            if moved {
                new.starting_from(old, progress)
            } else {
                old
            }
        };
        // Anything without a predecessor stays at rest on its target.
        for lane in &mut lanes {
            if let Some(old) = self.lane(lane.workspace_index) {
                lane.area = carry(lane.area, old.area);
            }
            for tile in &mut lane.tiles {
                if let Some(old) = self.tile(tile.window_id) {
                    tile.area = carry(tile.area, old.area);
                }
            }
        }

        if moved {
            let duration_ms = if model.active_workspace == self.active_workspace {
                model.scroll_ms
            } else {
                model.switch_ms
            };
            self.camera_from = self.camera(now);
            self.camera_to = camera;
            self.motion_clock =
                Clock::new(now, Duration::from_millis(duration_ms.into()), model.easing);
        }
        self.lanes = lanes;
        self.zoom = model.zoom;
        self.backdrop_bgr = model.backdrop_bgr;
        self.background_opacity = model.background_opacity;
        self.zoom_ms = model.zoom_ms;
        self.active_workspace = model.active_workspace;
        self.border = model.border;
    }

    /// Zoom out to `model` again from however far a close has got.
    pub(super) fn reopen(&mut self, model: &StripModel, scale_factor: f64, now: Instant) {
        self.scale_factor = scale_factor;
        let openness = self.openness(now);
        self.update(model, now);
        let left = (1.0 - openness).clamp(0.0, 1.0);
        let duration = Duration::from_millis(model.zoom_ms.into()).mul_f64(left);
        self.openness_from = openness;
        self.openness_to = 1.0;
        self.openness_clock = Clock::new(now, duration, model.easing);
    }

    /// Zoom back to the desktop. Pans and scrolls keep running.
    pub(super) fn close(&mut self, now: Instant) {
        if self.openness_to == 0.0 {
            return;
        }
        let openness = self.openness(now);
        // Proportional to the distance left, so an interrupted opening closes
        // as quickly as it got that far.
        let duration = Duration::from_millis(self.zoom_ms.into()).mul_f64(openness.clamp(0.0, 1.0));
        self.openness_from = openness;
        self.openness_to = 0.0;
        self.openness_clock = Clock::new(now, duration, self.openness_clock.easing);
    }

    pub(super) fn frame(&self, now: Instant) -> Frame {
        let openness = self.openness(now);
        let scale = 1.0 - openness * (1.0 - self.zoom);
        let progress = self.motion_clock.progress(now);
        let camera = self.camera(now);
        let (center_x, center_y) = (self.width / 2.0, self.height / 2.0);
        let project = |area: Area| {
            let x = |world: f64| (center_x + (world - center_x) * scale).round() as i32;
            let y = |world: f64| (center_y + (world - camera - center_y) * scale).round() as i32;
            let (left, top) = (x(area.left), y(area.top));
            Rect::new(left, top, x(area.right) - left, y(area.bottom) - top)
        };
        // Compute viewport edges without adding and subtracting camera so rounding cannot jitter them.
        let view_left = (center_x - center_x * scale).round() as i32;
        let view_right = (center_x + center_x * scale).round() as i32;
        let view_top = (center_y - center_y * scale).round() as i32;
        let view_bottom = (center_y + center_y * scale).round() as i32;
        let overlay_w = self.width.round() as i32;
        let overlay_h = self.height.round() as i32;
        let left = view_left.clamp(0, overlay_w);
        let top = view_top.clamp(0, overlay_h);
        let right = view_right.clamp(0, overlay_w);
        let bottom = view_bottom.clamp(0, overlay_h);
        let shade = [
            Rect::new(0, 0, overlay_w, top),
            Rect::new(0, bottom, overlay_w, overlay_h - bottom),
            Rect::new(0, top, left, bottom - top),
            Rect::new(right, top, overlay_w - right, bottom - top),
        ];

        let workspaces: Vec<_> = self
            .lanes
            .iter()
            .map(|lane| WorkspaceFrame {
                workspace_index: lane.workspace_index,
                rect: project(lane.area.at(progress)),
            })
            .collect();
        let workspace_labels = self.workspace_label_frames(&workspaces);

        Frame {
            workspaces,
            tab_strips: self.tab_strip_frames(progress, project),
            windows: self
                .lanes
                .iter()
                .flat_map(|lane| {
                    lane.tiles.iter().map(|tile| WindowFrame {
                        window_id: tile.window_id,
                        rect: project(tile.area.at(progress)),
                    })
                })
                .collect(),
            border: self.border_frame(progress, project),
            shade,
            workspace_labels,
            backdrop_bgr: self.backdrop_bgr,
            background_opacity: self.background_opacity,
            backdrop_rect: Rect::new(0, 0, self.width as i32, self.height as i32),
        }
    }

    /// Sized for the resting overview zoom so label bitmaps stay 1:1 sharp and
    /// never stretch across zoom levels.
    fn workspace_label_frames(&self, workspaces: &[WorkspaceFrame]) -> Vec<WorkspaceLabelFrame> {
        let gap_world = (self.height * PITCH).round() - self.height;
        let Some(font_px) = workspace_label_font_px(gap_world, self.zoom, self.scale_factor) else {
            return Vec::new();
        };
        let gap_px = (gap_world * self.zoom).floor() as i32;
        if gap_px <= 0 {
            return Vec::new();
        }
        // Segoe UI digits fit within ~1.35× font_px vertically with descender room.
        let label_h = ((f64::from(font_px) * 1.35).ceil() as i32).min(gap_px);
        let bottom_margin = (gap_px - label_h).min((font_px / 5).max(1));
        let center_x = self.width / 2.0;
        let resting_workspace_w = (center_x + center_x * self.zoom).round() as i32
            - (center_x - center_x * self.zoom).round() as i32;
        if resting_workspace_w <= 0 {
            return Vec::new();
        }
        self.lanes
            .iter()
            .zip(workspaces)
            .map(|(lane, ws)| {
                let number = ws.workspace_index + 1;
                let number_str = number.to_string();
                let digits = number.ilog10() as i32 + 1;
                let unnamed_w = (f64::from(digits) * f64::from(font_px) * 0.7).ceil() as i32 + 4;
                let label_w = if lane.label == number_str {
                    unnamed_w
                } else {
                    let estimated_w =
                        ((lane.label.chars().count() as f64) * f64::from(font_px) * 1.5).ceil()
                            as i32;
                    estimated_w
                        .saturating_add(8)
                        .max(unnamed_w)
                        .min(resting_workspace_w)
                };
                WorkspaceLabelFrame {
                    workspace_index: ws.workspace_index,
                    label: lane.label.clone(),
                    rect: Rect::new(
                        ws.rect.x,
                        ws.rect.y - bottom_margin - label_h,
                        label_w,
                        label_h,
                    ),
                    font_px,
                    active: ws.workspace_index == self.active_workspace,
                }
            })
            .collect()
    }

    /// Like the border, each follows the window it belongs to.
    fn tab_strip_frames(
        &self,
        progress: f64,
        project: impl Fn(Area) -> Rect,
    ) -> Vec<TabStripFrame> {
        let tiles = self.lanes.iter().flat_map(|lane| &lane.tiles);
        let frame = |tile: &Tile| {
            let strip = tile.tab_strip.as_ref()?;
            let settled = tile.area.to;
            Some(TabStripFrame {
                window_id: tile.window_id,
                strip: Arc::clone(strip),
                rect: project(tile.area.at(progress).tab_strip(strip)),
                size: ((settled.right - settled.left).round() as i32, strip.height),
            })
        };
        tiles.filter_map(frame).collect()
    }

    /// Worked out in the world from where the focused window is displayed, so
    /// that the border glides and scales with it.
    fn border_frame(&self, progress: f64, project: impl Fn(Area) -> Rect) -> Option<BorderFrame> {
        let style = self.border.filter(|border| border.width > 0)?;
        let tile = self
            .lanes
            .iter()
            .flat_map(|lane| &lane.tiles)
            .find(|tile| tile.focused)?;
        let outward = match style.position {
            // The desktop border treats the outermost pixel of the window's
            // frame as transparent and starts inside it.
            BorderPosition::Outside => f64::from(style.width) - 1.0,
            BorderPosition::Inside => 0.0,
        };
        let settled = tile.area.to.grown(outward);
        Some(BorderFrame {
            window_id: tile.window_id,
            rect: project(tile.area.at(progress).grown(outward)),
            size: (
                (settled.right - settled.left).round() as i32,
                (settled.bottom - settled.top).round() as i32,
            ),
            style,
        })
    }

    pub(super) fn is_settled(&self, now: Instant) -> bool {
        self.openness_clock.is_done(now) && self.motion_clock.is_done(now)
    }

    /// The topmost window drawn at a client point, else the tab or workspace there.
    /// Windows count even outside their workspace's area, where scrolled-out
    /// columns are.
    pub(super) fn hit_test(&self, x: i32, y: i32, now: Instant) -> Option<Hit> {
        let contains = |rect: Rect| {
            x >= rect.x && x < rect.x + rect.width && y >= rect.y && y < rect.y + rect.height
        };
        let frame = self.frame(now);
        for window in frame.windows.iter().rev() {
            if let Some(TabStripFrame { strip, rect, .. }) = frame
                .tab_strips
                .iter()
                .find(|ts| ts.window_id == window.window_id && contains(ts.rect))
            {
                let index = (x - rect.x) as usize * strip.tabs.len() / rect.width as usize;
                return strip.tabs.get(index).map(|tab| Hit::Tab {
                    window_id: tab.window_id,
                });
            }
            if contains(window.rect) {
                return Some(Hit::Window {
                    window_id: window.window_id,
                });
            }
        }
        frame
            .workspaces
            .iter()
            .find(|w| contains(w.rect))
            .map(|w| Hit::Workspace {
                workspace_index: w.workspace_index,
            })
    }

    fn openness(&self, now: Instant) -> f64 {
        let progress = self.openness_clock.progress(now);
        lerp(self.openness_from, self.openness_to, progress)
    }

    fn camera(&self, now: Instant) -> f64 {
        let progress = self.motion_clock.progress(now);
        lerp(self.camera_from, self.camera_to, progress)
    }

    fn lane(&self, workspace_index: usize) -> Option<&Lane> {
        self.lanes
            .iter()
            .find(|lane| lane.workspace_index == workspace_index)
    }

    /// Searches every workspace, as a window may have moved to another one.
    fn tile(&self, window_id: u64) -> Option<&Tile> {
        self.lanes
            .iter()
            .flat_map(|lane| &lane.tiles)
            .find(|tile| tile.window_id == window_id)
    }
}

/// Label font size in pixels for a workspace pitch gap of `gap_world` viewed
/// at `scale` on a monitor with DPI factor `scale_factor`. Returns `None` when
/// the capped size falls below 9px.
pub(super) fn workspace_label_font_px(
    gap_world: f64,
    scale: f64,
    scale_factor: f64,
) -> Option<i32> {
    if !gap_world.is_finite() || !scale.is_finite() || !scale_factor.is_finite() {
        return None;
    }
    if gap_world <= 0.0 || scale <= 0.0 || scale_factor <= 0.0 {
        return None;
    }
    let dpi_px = BASE_LABEL_FONT_PX * scale_factor;
    let cap_px = gap_world * scale * LABEL_GAP_FRACTION;
    let font_px = dpi_px.min(cap_px).floor() as i32;
    (font_px >= MIN_LABEL_FONT_PX).then_some(font_px)
}

/// Where `model` puts everything in the world, at rest, and the camera that
/// centers its active workspace (the first one if that is missing).
fn arrange(width: f64, height: f64, model: &StripModel) -> (Vec<Lane>, f64) {
    let pitch = (height * PITCH).round();
    let top_of = |slot: usize| slot as f64 * pitch;
    let lane = |(slot, workspace): (usize, &StripWorkspace)| {
        let top = top_of(slot);
        let tiles = workspace.windows.iter().map(|window| {
            let left = f64::from(window.rect.x);
            let window_top = top + f64::from(window.rect.y);
            Tile {
                window_id: window.window_id,
                area: Glide::resting(Area {
                    left,
                    top: window_top,
                    right: left + f64::from(window.rect.width),
                    bottom: window_top + f64::from(window.rect.height),
                }),
                focused: window.focused,
                tab_strip: window.tab_strip.clone(),
            }
        });
        let label = if workspace.label.is_empty() {
            (workspace.workspace_index + 1).to_string()
        } else {
            workspace.label.clone()
        };
        Lane {
            workspace_index: workspace.workspace_index,
            label,
            area: Glide::resting(Area {
                left: 0.0,
                top,
                right: width,
                bottom: top + height,
            }),
            tiles: tiles.collect(),
        }
    };
    let active_slot = model
        .workspaces
        .iter()
        .position(|w| w.workspace_index == model.active_workspace)
        .unwrap_or(0);
    let lanes = model.workspaces.iter().enumerate().map(lane).collect();
    (lanes, top_of(active_slot))
}

#[cfg(test)]
mod tests {
    use super::super::{StripTab, StripWindow};
    use super::*;
    use crate::tab_strip::{TabLabel, TabStripColors};

    const WIDTH: i32 = 1000;
    const HEIGHT: i32 = 600;

    fn window(window_id: u64, x: i32, width: i32) -> StripWindow {
        StripWindow {
            window_id,
            rect: Rect::new(x, 10, width, 580),
            focused: false,
            tab_strip: None,
        }
    }

    fn workspace(workspace_index: usize, windows: Vec<StripWindow>) -> StripWorkspace {
        StripWorkspace {
            workspace_index,
            label: (workspace_index + 1).to_string(),
            windows,
        }
    }

    fn model(active_workspace: usize, workspaces: Vec<StripWorkspace>) -> StripModel {
        StripModel {
            zoom: 0.5,
            backdrop_bgr: 0,
            background_opacity: 255,
            border: None,
            zoom_ms: 200,
            scroll_ms: 100,
            switch_ms: 300,
            easing: Easing::Linear,
            active_workspace,
            workspaces,
        }
    }

    /// Three workspaces; the first has a second column scrolled out to the right.
    fn three(active_workspace: usize) -> StripModel {
        model(
            active_workspace,
            vec![
                workspace(0, vec![window(1, 10, 485), window(2, 1005, 485)]),
                workspace(1, vec![window(3, 10, 485), window(4, 505, 485)]),
                workspace(4, vec![window(5, 10, 980)]),
            ],
        )
    }

    fn ms(start: Instant, millis: u64) -> Instant {
        start + Duration::from_millis(millis)
    }

    fn opened(model: &StripModel, now: Instant) -> Scene {
        Scene::open(WIDTH, HEIGHT, 1.0, model, now)
    }

    fn rect_of(frame: &Frame, window_id: u64) -> Rect {
        let found = frame.windows.iter().find(|w| w.window_id == window_id);
        found.expect("window in frame").rect
    }

    #[test]
    fn background_opacity_reaches_frames_and_updates_an_open_scene() {
        let now = Instant::now();
        let mut model = three(0);
        let mut scene = opened(&model, now);
        let initial = scene.frame(now);
        assert_eq!(initial.background_opacity, 255);
        assert_eq!(initial.backdrop_rect, Rect::new(0, 0, WIDTH, HEIGHT));
        for opacity in [0, 50, 255] {
            model.background_opacity = opacity;
            scene.update(&model, now);
            let frame = scene.frame(now);
            assert_eq!(frame.background_opacity, opacity);
            assert_eq!(frame.backdrop_rect, initial.backdrop_rect);
            assert_eq!(frame.windows, initial.windows);
        }
    }

    #[test]
    fn desktop_zoom_shows_the_active_workspace_at_its_real_rects() {
        let now = Instant::now();
        for active in [0, 1, 4] {
            let model = three(active);
            let frame = opened(&model, now).frame(now);
            for workspace in &model.workspaces {
                if workspace.workspace_index == active {
                    for window in &workspace.windows {
                        assert_eq!(rect_of(&frame, window.window_id), window.rect);
                    }
                }
            }
        }
    }

    #[test]
    fn neighbors_are_off_screen_at_desktop_zoom() {
        let now = Instant::now();
        let frame = opened(&three(1), now).frame(now);
        let [above, active, below] = frame.workspaces[..] else {
            panic!("three workspaces");
        };
        assert_eq!(active.rect, Rect::new(0, 0, WIDTH, HEIGHT));
        assert!(above.rect.y + above.rect.height < 0);
        assert!(below.rect.y > HEIGHT);
    }

    #[test]
    fn open_overview_is_centered_at_the_configured_zoom() {
        let now = Instant::now();
        let scene = opened(&three(1), now);
        assert!(!scene.is_settled(ms(now, 199)));
        assert!(scene.is_settled(ms(now, 200)));
        let frame = scene.frame(ms(now, 200));
        assert_eq!(frame.workspaces[1].rect, Rect::new(250, 150, 500, 300));
        assert_eq!(rect_of(&frame, 3), Rect::new(255, 155, 243, 290));
    }

    #[test]
    fn unchanged_model_does_not_restart_the_motion() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        scene.update(&three(1), ms(now, 200));
        let mut refocused = three(1);
        refocused.workspaces[1].windows[0].focused = true;
        scene.update(&refocused, ms(now, 350));
        assert!(!scene.is_settled(ms(now, 499)));
        assert!(scene.is_settled(ms(now, 500)));
    }

    #[test]
    fn added_and_removed_windows_do_not_restart_the_motion() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        scene.update(&three(1), ms(now, 200));
        let mut changed = three(1);
        changed.workspaces[2].windows = vec![window(6, 10, 980)];
        scene.update(&changed, ms(now, 350));
        assert!(scene.is_settled(ms(now, 500)));
    }

    #[test]
    fn retargeting_mid_motion_is_continuous() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        scene.update(&three(1), ms(now, 200));
        let retarget = ms(now, 320);
        let mut expected = scene.frame(retarget);
        scene.update(&three(4), retarget);
        for label in &mut expected.workspace_labels {
            label.active = label.workspace_index == 4;
        }
        assert_eq!(scene.frame(retarget), expected);
        assert_eq!(scene.frame(ms(now, 620)).workspaces[2].rect.y, 150);
    }

    #[test]
    fn update_leaves_a_running_zoom_alone_except_for_its_level() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        let mut next = three(1);
        next.zoom_ms = 900;
        next.zoom = 0.4;
        scene.update(&next, ms(now, 100));
        assert_eq!(scene.openness(ms(now, 100)), 0.5);
        let frame = scene.frame(ms(now, 400));
        assert_eq!(frame.workspaces[1].rect, Rect::new(300, 180, 400, 240));
    }

    #[test]
    fn window_moving_to_another_workspace_glides_from_where_it_was() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        let mut next = three(0);
        let moved = next.workspaces[0].windows.remove(0);
        next.workspaces[1].windows.push(moved);
        let start = ms(now, 200);
        let before = rect_of(&scene.frame(start), 1);
        scene.update(&next, start);
        assert_eq!(rect_of(&scene.frame(start), 1), before);
        let halfway = rect_of(&scene.frame(ms(now, 250)), 1);
        let end = rect_of(&scene.frame(ms(now, 300)), 1);
        assert_eq!(end.y - before.y, 330);
        assert_eq!(halfway.y - before.y, 165);
    }

    #[test]
    fn closing_halfway_is_continuous_and_ends_on_the_real_rects() {
        let now = Instant::now();
        let model = three(1);
        let mut scene = opened(&model, now);
        let halfway = ms(now, 100);
        let before = scene.frame(halfway);
        scene.close(halfway);
        assert_eq!(scene.frame(halfway), before);
        scene.close(ms(now, 150));
        assert!(!scene.is_settled(ms(now, 199)));
        assert!(scene.is_settled(ms(now, 200)));
        let end = scene.frame(ms(now, 200));
        for window in &model.workspaces[1].windows {
            assert_eq!(rect_of(&end, window.window_id), window.rect);
        }
    }

    #[test]
    fn reopening_halfway_is_continuous_and_ends_fully_open() {
        let now = Instant::now();
        let mut scene = opened(&three(1), now);
        scene.close(ms(now, 200));
        let halfway = ms(now, 300);
        let before = scene.frame(halfway);
        scene.reopen(&three(1), 1.0, halfway);
        assert_eq!(scene.frame(halfway), before);
        assert!(!scene.is_settled(ms(now, 399)));
        let open = ms(now, 400);
        assert!(scene.is_settled(open));
        let expected = opened(&three(1), now).frame(ms(now, 200));
        assert_eq!(scene.frame(open), expected);
    }

    #[test]
    fn closing_does_not_interrupt_a_pan() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        scene.update(&three(4), ms(now, 200));
        scene.close(ms(now, 250));
        assert!(!scene.is_settled(ms(now, 450)));
        let end = scene.frame(ms(now, 500));
        assert_eq!(end.workspaces[2].rect, Rect::new(0, 0, WIDTH, HEIGHT));
    }

    #[test]
    fn adjacent_edges_stay_adjacent_at_odd_zooms() {
        let now = Instant::now();
        let windows = vec![window(1, 3, 331), window(2, 334, 333), window(3, 667, 331)];
        for zoom in [0.17, 0.33, 0.55, 0.71] {
            let mut model = model(0, vec![workspace(0, windows.clone())]);
            model.zoom = zoom;
            model.easing = Easing::EaseOut;
            let scene = opened(&model, now);
            for millis in (0..=200).step_by(7) {
                let frame = scene.frame(ms(now, millis));
                for pair in frame.windows.windows(2) {
                    assert_eq!(pair[0].rect.x + pair[0].rect.width, pair[1].rect.x);
                }
            }
        }
    }

    #[test]
    fn hit_test_prefers_the_topmost_window_then_the_workspace() {
        let now = Instant::now();
        let mut model = three(0);
        model.workspaces[0].windows.push(window(9, 100, 200));
        let scene = opened(&model, now);
        let open = ms(now, 200);
        let hit_window = |window_id| Some(Hit::Window { window_id });
        assert_eq!(scene.hit_test(350, 300, open), hit_window(9));
        assert_eq!(scene.hit_test(260, 300, open), hit_window(1));
        // The scrolled-out column, right of its workspace.
        assert_eq!(scene.hit_test(800, 300, open), hit_window(2));
        let empty_spot = Some(Hit::Workspace { workspace_index: 0 });
        assert_eq!(scene.hit_test(700, 300, open), empty_spot);
        assert_eq!(scene.hit_test(100, 300, open), None);
    }

    /// `three(0)` with window 1 the visible one of three tabs.
    fn tabbed() -> StripModel {
        let mut model = three(0);
        let tab = |window_id| StripTab {
            window_id,
            label: TabLabel {
                title: String::new(),
                icon: None,
            },
        };
        let window = &mut model.workspaces[0].windows[0];
        window.rect = Rect::new(10, 50, 480, 540);
        window.tab_strip = Some(Arc::new(StripTabs {
            tabs: [21, 1, 22].map(tab).into(),
            active: 1,
            height: 30,
            gap: 6,
            colors: TabStripColors::default(),
            scale_factor: 1.0,
        }));
        model
    }

    #[test]
    fn tab_strip_stays_above_its_window() {
        let now = Instant::now();
        let mut scene = opened(&tabbed(), now);
        let desktop = scene.frame(now).tab_strips.remove(0);
        assert_eq!(desktop.rect, Rect::new(10, 14, 480, 30));
        assert_eq!(desktop.size, (480, 30));
        let open = scene.frame(ms(now, 200)).tab_strips.remove(0);
        assert_eq!(open.rect, Rect::new(255, 157, 240, 15));
        assert_eq!(open.size, (480, 30));

        // Halfway through a scroll it is still over the window.
        let mut scrolled = tabbed();
        scrolled.workspaces[0].windows[0].rect.x -= 400;
        scene.update(&scrolled, ms(now, 200));
        let frame = scene.frame(ms(now, 250));
        assert_eq!(frame.tab_strips[0].rect.x, 155);
        assert_eq!(frame.windows[0].rect.x, 155);
    }

    #[test]
    fn hit_test_finds_the_tab_unless_a_window_covers_it() {
        let now = Instant::now();
        let open = ms(now, 200);
        let mut model = tabbed();
        let scene = opened(&model, now);
        let hit_tab = |window_id| Some(Hit::Tab { window_id });
        assert_eq!(scene.hit_test(255, 160, open), hit_tab(21));
        assert_eq!(scene.hit_test(340, 160, open), hit_tab(1));
        assert_eq!(scene.hit_test(494, 160, open), hit_tab(22));
        // The gap between the strip and the window.
        let workspace = Some(Hit::Workspace { workspace_index: 0 });
        assert_eq!(scene.hit_test(340, 173, open), workspace);

        model.workspaces[0].windows.push(window(9, 10, 200));
        let covered = opened(&model, now).hit_test(255, 160, open);
        assert_eq!(covered, Some(Hit::Window { window_id: 9 }));

        // With floating_above_tiled off, a float behind the tabbed column must
        // not intercept clicks on its tab strip.
        let mut behind = tabbed();
        behind.workspaces[0].windows.insert(0, window(9, 10, 200));
        let uncovered = opened(&behind, now).hit_test(255, 160, open);
        assert_eq!(uncovered, hit_tab(21));
    }

    #[test]
    fn zero_durations_snap() {
        let now = Instant::now();
        let mut first = three(0);
        (first.zoom_ms, first.scroll_ms, first.switch_ms) = (0, 0, 0);
        let mut scene = opened(&first, now);
        assert!(scene.is_settled(now));
        assert_eq!(scene.openness(now), 1.0);
        let mut next = first.clone();
        next.active_workspace = 1;
        scene.update(&next, now);
        assert!(scene.is_settled(now));
        assert_eq!(scene.frame(now).workspaces[1].rect.y, 150);
        scene.close(now);
        assert!(scene.is_settled(now));
        assert_eq!(scene.openness(now), 0.0);
    }

    /// `three(1)` with a border around window 3.
    fn bordered(width: u32, position: BorderPosition) -> StripModel {
        let mut model = three(1);
        model.border = Some(StripBorder {
            color_bgr: 0x332211,
            width,
            position,
            corner_radius: 8.0,
        });
        model.workspaces[1].windows[0].focused = true;
        model
    }

    #[test]
    fn border_at_desktop_zoom_matches_the_desktop_one() {
        let now = Instant::now();
        for (position, expected) in [
            (BorderPosition::Outside, Rect::new(7, 7, 491, 586)),
            (BorderPosition::Inside, Rect::new(10, 10, 485, 580)),
        ] {
            let model = bordered(4, position);
            let border = opened(&model, now).frame(now).border.unwrap();
            assert_eq!((border.window_id, Some(border.style)), (3, model.border));
            assert_eq!(border.rect, expected, "{position:?}");
            assert_eq!(border.size, (expected.width, expected.height));
        }
    }

    #[test]
    fn border_scales_with_the_camera() {
        let now = Instant::now();
        let scene = opened(&bordered(5, BorderPosition::Outside), now);
        let border = scene.frame(ms(now, 200)).border.unwrap();
        assert_eq!(border.rect, Rect::new(253, 153, 247, 294));
        assert_eq!(border.size, (493, 588));
    }

    #[test]
    fn border_follows_the_focus_without_restarting_the_motion() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        scene.update(&bordered(4, BorderPosition::Inside), ms(now, 200));
        let mut refocused = bordered(4, BorderPosition::Inside);
        refocused.workspaces[1].windows[0].focused = false;
        refocused.workspaces[1].windows[1].focused = true;
        scene.update(&refocused, ms(now, 350));
        assert!(!scene.is_settled(ms(now, 499)));
        let frame = scene.frame(ms(now, 350));
        let border = frame.border.unwrap();
        assert_eq!((border.window_id, border.rect), (4, rect_of(&frame, 4)));
        assert!(scene.is_settled(ms(now, 500)));
    }

    #[test]
    fn border_is_painted_for_where_a_resized_window_ends_up() {
        let now = Instant::now();
        let model = bordered(4, BorderPosition::Inside);
        let mut scene = opened(&model, now);
        let mut resized = model.clone();
        resized.workspaces[1].windows[0].rect.width = 285;
        scene.update(&resized, ms(now, 200));
        let border = scene.frame(ms(now, 200)).border.unwrap();
        assert_eq!((border.rect.width, border.size.0), (243, 285));
    }

    #[test]
    fn no_border_without_a_focus_or_a_width() {
        let now = Instant::now();
        let mut unfocused = bordered(4, BorderPosition::Outside);
        unfocused.workspaces[1].windows[0].focused = false;
        assert_eq!(opened(&unfocused, now).frame(now).border, None);
        let none = bordered(0, BorderPosition::Outside);
        assert_eq!(opened(&none, now).frame(now).border, None);
        let mut off = bordered(4, BorderPosition::Outside);
        off.border = None;
        assert_eq!(opened(&off, now).frame(now).border, None);
    }

    #[test]
    fn empty_and_degenerate_scenes_do_not_panic() {
        let now = Instant::now();
        let mut scene = opened(&model(3, Vec::new()), now);
        assert!(scene.frame(now).windows.is_empty());
        assert_eq!(scene.hit_test(0, 0, now), None);
        scene.update(&three(7), ms(now, 10));
        scene.update(&model(0, Vec::new()), ms(now, 20));
        scene.close(ms(now, 30));

        let flat = Scene::open(0, -5, 1.0, &three(0), now);
        flat.frame(ms(now, 100));
        flat.hit_test(0, 0, now);
    }

    #[test]
    fn missing_active_workspace_falls_back_to_the_first() {
        let now = Instant::now();
        let frame = opened(&three(7), now).frame(now);
        assert_eq!(frame.workspaces[0].rect, Rect::new(0, 0, WIDTH, HEIGHT));
    }

    fn bright_rect(width: i32, height: i32, shade: [Rect; 4]) -> Rect {
        Rect::new(
            shade[2].width,
            shade[0].height,
            width - shade[2].width - shade[3].width,
            height - shade[0].height - shade[1].height,
        )
    }

    fn assert_partition(width: i32, height: i32, view: Rect, shade: [Rect; 4]) {
        let contains = |r: Rect, x: i32, y: i32| {
            r.width > 0
                && r.height > 0
                && x >= r.x
                && x < r.x + r.width
                && y >= r.y
                && y < r.y + r.height
        };
        let pieces = [view, shade[0], shade[1], shade[2], shade[3]];
        for y in 0..height {
            for x in 0..width {
                let hits = pieces.iter().filter(|&&r| contains(r, x, y)).count();
                assert_eq!(
                    hits, 1,
                    "pixel ({x}, {y}) covered {hits} times: view={view:?} shade={shade:?}"
                );
            }
        }
    }

    #[test]
    fn view_and_shade_partition_overlay_across_zoom_states() {
        let now = Instant::now();
        let scene = opened(&three(1), now);

        // Closed / desktop zoom: all 4 shade sides are empty and bright rect covers the overlay.
        let closed = scene.frame(now);
        assert!(closed.shade.iter().all(|r| r.width <= 0 || r.height <= 0));
        assert_eq!(
            bright_rect(WIDTH, HEIGHT, closed.shade),
            Rect::new(0, 0, WIDTH, HEIGHT)
        );

        // Half-open and fully open: centered and exact partition with active workspace.
        let half = scene.frame(ms(now, 100));
        let half_view = bright_rect(WIDTH, HEIGHT, half.shade);
        assert_eq!(half_view, half.workspaces[1].rect);
        assert_eq!(half_view, Rect::new(125, 75, 750, 450));
        assert_partition(WIDTH, HEIGHT, half_view, half.shade);

        let open = scene.frame(ms(now, 200));
        let open_view = bright_rect(WIDTH, HEIGHT, open.shade);
        assert_eq!(open_view, open.workspaces[1].rect);
        assert_eq!(open_view, Rect::new(250, 150, 500, 300));
        assert_partition(WIDTH, HEIGHT, open_view, open.shade);

        // Odd dimensions and odd zooms still partition cleanly without seams or overlaps.
        for zoom in [0.17, 0.33, 0.55, 0.71] {
            let mut m = three(1);
            m.zoom = zoom;
            let odd = Scene::open(1001, 601, 1.0, &m, now);
            let f_half = odd.frame(ms(now, 100));
            let f_open = odd.frame(ms(now, 200));
            let view_half = bright_rect(1001, 601, f_half.shade);
            let view_open = bright_rect(1001, 601, f_open.shade);
            assert_eq!(view_half, f_half.workspaces[1].rect);
            assert_eq!(view_open, f_open.workspaces[1].rect);
            assert_partition(1001, 601, view_half, f_half.shade);
            assert_partition(1001, 601, view_open, f_open.shade);
        }
    }

    #[test]
    fn view_stays_fixed_during_workspace_switch_and_scroll() {
        let now = Instant::now();
        for height in [HEIGHT, 1002] {
            let mut initial = three(0);
            initial.backdrop_bgr = 0x112233;
            let mut scene = Scene::open(WIDTH, height, 1.0, &initial, now);
            let settled_shade = scene.frame(ms(now, 200)).shade;

            let mut switched = three(4);
            switched.backdrop_bgr = 0x445566;
            scene.update(&switched, ms(now, 200));
            for elapsed in 0..=300 {
                let frame = scene.frame(ms(now, 200 + elapsed));
                assert_eq!(
                    frame.shade, settled_shade,
                    "height={height} elapsed={elapsed}"
                );
                assert_eq!(frame.backdrop_bgr, 0x445566);
            }

            let mut scrolled = switched;
            for win in &mut scrolled.workspaces[2].windows {
                win.rect.x -= 400;
            }
            scene.update(&scrolled, ms(now, 500));
            for elapsed in [0, 50, 100] {
                let frame = scene.frame(ms(now, 500 + elapsed));
                assert_eq!(
                    frame.shade, settled_shade,
                    "height={height} elapsed={elapsed}"
                );
            }
        }
    }

    #[test]
    fn resting_active_workspace_matches_view_and_pan_keeps_shade_fixed() {
        let now = Instant::now();
        let active_workspaces = [0, 1, 4];
        for height in 1000..=1007 {
            for (slot, &active) in active_workspaces.iter().enumerate() {
                for zoom in [0.33, 0.5, 0.71] {
                    let mut initial = three(active);
                    initial.zoom = zoom;
                    let mut scene = Scene::open(WIDTH, height, 1.0, &initial, now);
                    let open = scene.frame(ms(now, 200));
                    let open_view = bright_rect(WIDTH, height, open.shade);
                    assert_eq!(
                        open_view, open.workspaces[slot].rect,
                        "height={height} active={active} zoom={zoom}"
                    );
                    assert_partition(WIDTH, height, open_view, open.shade);

                    let next_active = active_workspaces[(slot + 1) % active_workspaces.len()];
                    let mut switched = three(next_active);
                    switched.zoom = zoom;
                    scene.update(&switched, ms(now, 200));
                    for elapsed in [0, 75, 150, 225, 300] {
                        let pan = scene.frame(ms(now, 200 + elapsed));
                        assert_eq!(
                            pan.shade, open.shade,
                            "height={height} active={active}->{next_active} zoom={zoom} elapsed={elapsed}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn hit_test_finds_windows_and_workspaces_under_the_shade() {
        let now = Instant::now();
        let open = ms(now, 200);
        let scene = opened(&three(0), now);
        let frame = scene.frame(open);
        let in_shade = |x: i32, y: i32| {
            frame.shade.iter().any(|r| {
                r.width > 0
                    && r.height > 0
                    && x >= r.x
                    && x < r.x + r.width
                    && y >= r.y
                    && y < r.y + r.height
            })
        };

        // Scrolled-out window 2 sits inside the right shade rect.
        assert!(in_shade(800, 300));
        assert_eq!(
            scene.hit_test(800, 300, open),
            Some(Hit::Window { window_id: 2 })
        );

        // Workspace 1 sits below workspace 0, inside the bottom shade rect.
        assert!(in_shade(252, 500));
        assert_eq!(
            scene.hit_test(252, 500, open),
            Some(Hit::Workspace { workspace_index: 1 })
        );
    }

    #[test]
    fn workspace_labels_follow_workspaces_and_stay_offscreen_when_closed() {
        let now = Instant::now();
        let mut scene = Scene::open(1920, 1080, 1.0, &three(1), now);
        let scaled_gap = (((1080.0 * PITCH).round() - 1080.0) * 0.5).floor() as i32;

        let closed = scene.frame(now);
        assert_eq!(
            closed
                .workspace_labels
                .iter()
                .map(|l| (l.workspace_index, l.label.as_str(), l.active))
                .collect::<Vec<_>>(),
            [(0, "1", false), (1, "2", true), (4, "5", false)]
        );
        assert!(closed.workspace_labels[0].rect.y + closed.workspace_labels[0].rect.height <= 0);
        assert!(closed.workspace_labels[1].rect.y + closed.workspace_labels[1].rect.height <= 0);
        assert!(closed.workspace_labels[2].rect.y >= 1080);

        let size = (
            closed.workspace_labels[0].rect.width,
            closed.workspace_labels[0].rect.height,
        );
        for frame in [scene.frame(ms(now, 100)), scene.frame(ms(now, 200))] {
            for (ws, label) in frame.workspaces.iter().zip(&frame.workspace_labels) {
                assert_eq!(
                    (label.rect.x, label.rect.width, label.rect.height),
                    (ws.rect.x, size.0, size.1)
                );
                assert!(
                    label.rect.y + label.rect.height < ws.rect.y
                        && label.rect.y >= ws.rect.y - scaled_gap
                );
            }
        }

        scene.update(&three(4), ms(now, 200));
        for elapsed in [0, 150, 300] {
            let frame = scene.frame(ms(now, 200 + elapsed));
            assert_eq!(
                frame
                    .workspace_labels
                    .iter()
                    .map(|l| (l.label.as_str(), l.active))
                    .collect::<Vec<_>>(),
                [("1", false), ("2", false), ("5", true)]
            );
            for (ws, label) in frame.workspaces.iter().zip(&frame.workspace_labels) {
                assert_eq!(label.rect.x, ws.rect.x);
                assert!(
                    label.rect.y + label.rect.height < ws.rect.y
                        && label.rect.y >= ws.rect.y - scaled_gap
                );
            }
        }
    }

    #[test]
    fn workspace_label_size_scales_with_dpi_caps_at_gap_and_omits_tiny() {
        assert_eq!(workspace_label_font_px(108.0, 0.5, 1.0), Some(20));
        assert_eq!(workspace_label_font_px(108.0, 0.5, 1.5), Some(30));
        assert_eq!(workspace_label_font_px(144.0, 0.5, 2.0), Some(40));
        assert_eq!(
            workspace_label_font_px((600.0 * PITCH).round() - 600.0, 0.5, 1.0),
            Some(18)
        );
        assert_eq!(workspace_label_font_px(100.0, 0.5, 2.0), Some(30));
        assert_eq!(workspace_label_font_px(108.0, 0.15, 1.0), Some(9));
        assert_eq!(workspace_label_font_px(108.0, 0.13, 1.0), None);
        assert_eq!(workspace_label_font_px(0.0, 0.5, 1.0), None);
        assert_eq!(workspace_label_font_px(f64::NAN, 0.5, 1.0), None);

        let now = Instant::now();
        let mut tiny = three(1);
        tiny.zoom = 0.13;
        assert!(Scene::open(1920, 1080, 1.0, &tiny, now)
            .frame(ms(now, 200))
            .workspace_labels
            .is_empty());
    }

    #[test]
    fn hit_test_ignores_workspace_labels() {
        let now = Instant::now();
        let open = ms(now, 200);
        let scene = Scene::open(1920, 1080, 1.0, &three(1), now);
        let frame = scene.frame(open);
        for label in &frame.workspace_labels {
            let cx = label.rect.x + label.rect.width / 2;
            let cy = label.rect.y + label.rect.height / 2;
            assert_eq!(scene.hit_test(cx, cy, open), None);
        }
    }

    #[test]
    fn workspace_label_widths_preserve_unnamed_rect_and_clamp_named_labels() {
        let now = Instant::now();
        let mut m = three(1);
        m.workspaces[0].label = "".to_string();
        m.workspaces[1].label = "2 開発".to_string();
        m.workspaces[2].label = format!("5 {}", "very-long-name-".repeat(20));

        let scene = Scene::open(1920, 1080, 1.0, &m, now);
        let closed = scene.frame(now);
        let open = scene.frame(ms(now, 200));

        // Empty label falls back to workspace number and keeps exact unnamed width.
        let unnamed = &open.workspace_labels[0];
        let expected_unnamed_w = (1.0_f64 * 20.0 * 0.7).ceil() as i32 + 4;
        assert_eq!(unnamed.label, "1");
        assert_eq!(unnamed.rect.width, expected_unnamed_w);

        // Short CJK name gets wider than the unnamed rect and stays constant across zoom.
        let cjk = &open.workspace_labels[1];
        assert_eq!(cjk.label, "2 開発");
        assert!(cjk.rect.width > unnamed.rect.width);
        assert_eq!(cjk.rect.width, closed.workspace_labels[1].rect.width);
        assert!(
            cjk.rect.x + cjk.rect.width
                <= open.workspaces[1].rect.x + open.workspaces[1].rect.width
        );

        // Very long name clamps at the resting workspace right edge.
        let long = &open.workspace_labels[2];
        assert_eq!(
            long.rect.width, open.workspaces[2].rect.width,
            "long label must stop at the resting workspace width"
        );
        assert_eq!(long.rect.width, closed.workspace_labels[2].rect.width);
    }

    #[test]
    fn updating_only_a_workspace_label_does_not_restart_running_motion() {
        let now = Instant::now();
        let mut scene = opened(&three(0), now);
        scene.update(&three(1), ms(now, 200));
        let mut renamed = three(1);
        renamed.workspaces[1].label = "2 code".to_string();
        scene.update(&renamed, ms(now, 350));
        assert!(!scene.is_settled(ms(now, 499)));
        assert!(scene.is_settled(ms(now, 500)));
        assert_eq!(
            scene.frame(ms(now, 350)).workspace_labels[1].label,
            "2 code"
        );
    }
}
