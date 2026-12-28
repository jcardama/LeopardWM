pub mod focus;
pub mod layout;
pub mod operations;
pub mod sizing;
pub mod state;

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::animation::{Easing, DEFAULT_ANIMATION_DURATION_MS};
use crate::column::Column;
use crate::row::WorkspaceRow;
use crate::types::*;

/// Focus centering mode.
/// Determines how the viewport adjusts when focus changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CenteringMode {
    /// Center the focused column in the viewport.
    #[default]
    Center,
    /// Only scroll if the focused column would be outside the viewport.
    JustInView,
    /// Center only when the focused column is wider than the viewport (so it
    /// cannot fit otherwise); behave like `JustInView` for columns that fit.
    OnOverflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CenterColumns {
    #[default]
    Off,
    Single,
    Fit,
}

/// Horizontal alignment; oversized columns expose the named edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnAlignment {
    Left,
    Center,
    Right,
}

/// A window positioned independently of the tiled strip and its scroll offset.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FloatingWindow {
    pub id: WindowId,
    pub rect: Rect,
    /// Whether the window stays visible above a fullscreen window.
    #[serde(default)]
    pub pinned: bool,
}

/// A horizontal strip of tiled columns with separate floating windows.
/// Layout operations maintain unique windows, valid focus indices, and minimum column widths.
#[derive(Debug, Clone, Deserialize)]
#[serde(from = "WorkspaceRepr")]
pub struct Workspace {
    /// Horizontal strip rows (ordered top to bottom). Always at least one row.
    pub(crate) rows: Vec<WorkspaceRow>,
    /// Index of the currently focused row.
    pub(crate) focused_row: usize,
    /// Fractional height shares for rows. Always same length as `rows`.
    pub(crate) row_shares: Vec<f64>,
    /// Gap between adjacent rows in pixels.
    pub(crate) row_gap: i32,
    /// Gap between columns in pixels (always >= 0).
    pub(crate) gap: i32,
    /// Gap at the left edge of the viewport (always >= 0).
    #[serde(default = "default_outer_gap_value")]
    pub(crate) outer_gap_left: i32,
    /// Gap at the right edge of the viewport (always >= 0).
    #[serde(default = "default_outer_gap_value")]
    pub(crate) outer_gap_right: i32,
    /// Gap at the top edge of the viewport (always >= 0).
    #[serde(default = "default_outer_gap_value")]
    pub(crate) outer_gap_top: i32,
    /// Gap at the bottom edge of the viewport (always >= 0).
    #[serde(default = "default_outer_gap_value")]
    pub(crate) outer_gap_bottom: i32,
    /// Default width for new columns (always >= MIN_COLUMN_WIDTH).
    pub(crate) default_column_width: i32,
    pub(crate) centering_mode: CenteringMode,
    /// Floating windows outside the tiling layout.
    #[serde(default)]
    pub(crate) floating_windows: Vec<FloatingWindow>,
    #[serde(default)]
    pub(crate) fullscreen_window: Option<WindowId>,
    /// Windows that are currently minimized (excluded from layout).
    #[serde(default)]
    pub(crate) minimized_windows: HashSet<WindowId>,
    /// Platform-detected minimum widths used to allocate column widths.
    #[serde(skip)]
    pub(crate) window_min_widths: HashMap<WindowId, i32>,
    /// Platform-detected minimum heights used to allocate intra-column heights.
    #[serde(skip)]
    pub(crate) window_min_heights: HashMap<WindowId, i32>,
    /// Defer clearing composition-dependent constraints until apply-time so paused or timed-out
    /// layouts retain them.
    #[serde(skip)]
    pub(crate) pending_min_size_clears: HashSet<WindowId>,
    /// Origin info for windows floated via toggle_floating.
    /// Stores (left_neighbor, fallback_column, fallback_row) to restore position when unfloating.
    #[serde(skip)]
    pub(crate) float_origin_column: HashMap<WindowId, (Option<WindowId>, usize, usize)>,
    /// Snap scroll instantly instead of animating (Windows "Show animations" off).
    #[serde(skip)]
    pub(crate) reduce_motion: bool,
    /// Scroll duration in milliseconds, supplied by the daemon's `[animation].scroll_duration_ms`.
    #[serde(skip)]
    pub(crate) scroll_duration_ms: u64,
    /// Scroll easing supplied by the daemon's `[animation].easing`; defaults to cubic ease-out.
    #[serde(skip)]
    pub(crate) scroll_easing: Easing,
    /// Lets centering scroll to negative offsets or past the maximum scroll.
    #[serde(skip)]
    pub(crate) center_past_edges: bool,
    #[serde(skip)]
    pub(crate) center_columns: CenterColumns,
    /// Shrink partially visible, unfocused columns to the visible part of the viewport.
    #[serde(skip)]
    pub(crate) fit_unfocused: bool,
    #[serde(skip)]
    pub(crate) single_column_full_width: bool,
    /// Pixels reserved at the top of each Tabbed column for the tab strip
    /// overlay. The daemon sets this from `appearance.tab_strip_height` scaled
    /// by the focused monitor's DPI so the strip has room to render above
    /// the active tab. `0` (default, used in tests/headless) means no
    /// reservation — strip would overlap the active tab's top edge or sit
    /// off-screen above the work area.
    #[serde(skip)]
    pub(crate) tab_strip_reserve_px: i32,
}

impl Serialize for Workspace {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        let mut state = serializer.serialize_struct("Workspace", 14)?;
        if self.rows.len() == 1 {
            let row = &self.rows[0];
            state.serialize_field("columns", &row.columns)?;
            state.serialize_field("focused_column", &row.focused_column)?;
            state.serialize_field("focused_window_in_column", &row.focused_window_in_column)?;
            state.serialize_field("scroll_offset", &row.scroll_offset)?;
        } else {
            state.serialize_field("rows", &self.rows)?;
            state.serialize_field("focused_row", &self.focused_row)?;
            state.serialize_field("row_shares", &self.row_shares)?;
            state.serialize_field("row_gap", &self.row_gap)?;
        }
        state.serialize_field("gap", &self.gap)?;
        state.serialize_field("outer_gap_left", &self.outer_gap_left)?;
        state.serialize_field("outer_gap_right", &self.outer_gap_right)?;
        state.serialize_field("outer_gap_top", &self.outer_gap_top)?;
        state.serialize_field("outer_gap_bottom", &self.outer_gap_bottom)?;
        state.serialize_field("default_column_width", &self.default_column_width)?;
        state.serialize_field("centering_mode", &self.centering_mode)?;
        state.serialize_field("floating_windows", &self.floating_windows)?;
        state.serialize_field("fullscreen_window", &self.fullscreen_window)?;
        state.serialize_field("minimized_windows", &self.minimized_windows)?;
        state.end()
    }
}

/// Intermediate deserialization representation supporting both legacy flat
/// format (single row) and multi-row format.
#[derive(Deserialize)]
struct WorkspaceRepr {
    // Multi-row format
    rows: Option<Vec<WorkspaceRow>>,
    focused_row: Option<usize>,
    row_shares: Option<Vec<f64>>,
    #[serde(default = "default_row_gap_value")]
    row_gap: i32,

    // Legacy format
    columns: Option<Vec<Column>>,
    focused_column: Option<usize>,
    focused_window_in_column: Option<usize>,
    scroll_offset: Option<f64>,

    // Common fields
    #[serde(default = "default_gap_value")]
    gap: i32,
    #[serde(default = "default_outer_gap_value")]
    outer_gap_left: i32,
    #[serde(default = "default_outer_gap_value")]
    outer_gap_right: i32,
    #[serde(default = "default_outer_gap_value")]
    outer_gap_top: i32,
    #[serde(default = "default_outer_gap_value")]
    outer_gap_bottom: i32,
    #[serde(default = "default_column_width_value")]
    default_column_width: i32,
    #[serde(default)]
    centering_mode: CenteringMode,
    #[serde(default)]
    floating_windows: Vec<FloatingWindow>,
    #[serde(default)]
    fullscreen_window: Option<WindowId>,
    #[serde(default)]
    minimized_windows: HashSet<WindowId>,
}

impl From<WorkspaceRepr> for Workspace {
    fn from(repr: WorkspaceRepr) -> Self {
        let (rows, focused_row, raw_shares) = if let Some(mut r) = repr.rows {
            if r.is_empty() {
                r.push(WorkspaceRow::default());
            }
            let focused_row = repr.focused_row.unwrap_or(0).min(r.len().saturating_sub(1));
            let shares = repr.row_shares.unwrap_or_default();
            (r, focused_row, shares)
        } else {
            // Legacy single-row format
            let row = WorkspaceRow {
                columns: repr.columns.unwrap_or_default(),
                focused_column: repr.focused_column.unwrap_or(0),
                focused_window_in_column: repr.focused_window_in_column.unwrap_or(0),
                scroll_offset: repr.scroll_offset.unwrap_or(0.0),
                active_animation: None,
                maximized_column: None,
                fit_release: Default::default(),
                single_column_manual: Default::default(),
                edge_alignment: None,
                auto_width_signature: None,
            };
            (vec![row], 0, vec![1.0])
        };

        let target_row_count = rows.len().clamp(1, crate::row::MAX_ROWS);
        let sanitized_shares: Vec<f64> = (0..target_row_count)
            .map(|i| {
                raw_shares
                    .get(i)
                    .copied()
                    .filter(|s| s.is_finite() && *s > 0.0)
                    .unwrap_or(1.0)
            })
            .collect();

        let mut ws = Workspace {
            rows,
            focused_row,
            row_shares: vec![1.0; target_row_count],
            row_gap: repr.row_gap.max(0),
            gap: repr.gap.max(0),
            outer_gap_left: repr.outer_gap_left.max(0),
            outer_gap_right: repr.outer_gap_right.max(0),
            outer_gap_top: repr.outer_gap_top.max(0),
            outer_gap_bottom: repr.outer_gap_bottom.max(0),
            default_column_width: repr.default_column_width.max(MIN_COLUMN_WIDTH),
            centering_mode: repr.centering_mode,
            floating_windows: repr.floating_windows,
            fullscreen_window: repr.fullscreen_window,
            minimized_windows: repr.minimized_windows,
            ..Default::default()
        };
        ws.set_row_layout(&sanitized_shares);
        ws.clamp_focus_indices();
        ws
    }
}

/// State saved when a column is maximized to fill the viewport width.
#[derive(Debug, Clone)]
pub struct MaximizedColumnState {
    pub original_width: i32,
    pub(crate) width_fraction_cache: Option<crate::column::WidthFractionCache>,
    /// Sentinel window ID used to relocate the column after index shifts.
    pub sentinel_window: WindowId,
}

impl Default for Workspace {
    fn default() -> Self {
        Self {
            rows: vec![WorkspaceRow::default()],
            focused_row: 0,
            row_shares: vec![1.0],
            row_gap: DEFAULT_ROW_GAP,
            gap: DEFAULT_GAP,
            outer_gap_left: DEFAULT_OUTER_GAP,
            outer_gap_right: DEFAULT_OUTER_GAP,
            outer_gap_top: DEFAULT_OUTER_GAP,
            outer_gap_bottom: DEFAULT_OUTER_GAP,
            default_column_width: DEFAULT_COLUMN_WIDTH,
            centering_mode: CenteringMode::default(),
            floating_windows: Vec::new(),
            fullscreen_window: None,
            minimized_windows: HashSet::new(),
            window_min_widths: HashMap::new(),
            window_min_heights: HashMap::new(),
            pending_min_size_clears: HashSet::new(),
            float_origin_column: HashMap::new(),
            reduce_motion: false,
            scroll_duration_ms: DEFAULT_ANIMATION_DURATION_MS,
            scroll_easing: Easing::default(),
            center_past_edges: false,
            center_columns: CenterColumns::Off,
            fit_unfocused: false,
            single_column_full_width: false,
            tab_strip_reserve_px: 0,
        }
    }
}

impl Workspace {
    /// Create a new empty workspace with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a workspace with uniform gap settings.
    /// Gap values are clamped to >= 0.
    pub fn with_gaps(gap: i32, outer_gap: i32) -> Self {
        let og = outer_gap.max(0);
        Self {
            gap: gap.max(0),
            outer_gap_left: og,
            outer_gap_right: og,
            outer_gap_top: og,
            outer_gap_bottom: og,
            ..Default::default()
        }
    }

    /// Create a workspace with per-side outer gap settings.
    /// Gap values are clamped to >= 0.
    pub fn with_directional_gaps(
        gap: i32,
        outer_gap_left: i32,
        outer_gap_right: i32,
        outer_gap_top: i32,
        outer_gap_bottom: i32,
    ) -> Self {
        Self {
            gap: gap.max(0),
            outer_gap_left: outer_gap_left.max(0),
            outer_gap_right: outer_gap_right.max(0),
            outer_gap_top: outer_gap_top.max(0),
            outer_gap_bottom: outer_gap_bottom.max(0),
            ..Default::default()
        }
    }

    /// Check if the workspace is empty (all rows have no columns).
    pub fn is_empty(&self) -> bool {
        self.rows.iter().all(|r| r.is_empty())
    }

    /// Check if a specific row has no columns.
    pub fn is_row_empty(&self, row_idx: usize) -> bool {
        self.rows.get(row_idx).map(|r| r.is_empty()).unwrap_or(true)
    }

    /// Get the number of columns in the focused row.
    pub fn column_count(&self) -> usize {
        self.column_count_for_row(self.focused_row)
    }

    /// Get the number of columns in a specific row.
    pub fn column_count_for_row(&self, row_idx: usize) -> usize {
        self.rows
            .get(row_idx)
            .map(|r| r.column_count())
            .unwrap_or(0)
    }

    /// Check if a window ID already exists in the workspace (tiled in any row or floating).
    pub fn contains_window(&self, window_id: WindowId) -> bool {
        self.rows
            .iter()
            .any(|r| r.columns.iter().any(|c| c.windows.contains(&window_id)))
            || self.floating_windows.iter().any(|f| f.id == window_id)
    }

    pub fn is_floating(&self, window_id: WindowId) -> bool {
        self.floating_windows.iter().any(|f| f.id == window_id)
    }

    pub fn floating_count(&self) -> usize {
        self.floating_windows.len()
    }

    /// Add a floating window to the workspace.
    ///
    /// # Errors
    ///
    /// Returns `LayoutError::DuplicateWindow` if the window ID already exists.
    pub fn add_floating(&mut self, window_id: WindowId, rect: Rect) -> Result<(), LayoutError> {
        if self.contains_window(window_id) {
            return Err(LayoutError::DuplicateWindow(window_id));
        }

        self.floating_windows.push(FloatingWindow {
            id: window_id,
            rect,
            pinned: false,
        });
        Ok(())
    }

    /// Set whether a floating window stays visible above a fullscreen window.
    ///
    /// Returns true if the window was found, false otherwise.
    pub fn set_floating_pinned(&mut self, window_id: WindowId, pinned: bool) -> bool {
        if let Some(floating) = self.floating_windows.iter_mut().find(|f| f.id == window_id) {
            floating.pinned = pinned;
            true
        } else {
            false
        }
    }

    /// Remove a floating window from the workspace.
    ///
    /// Returns true if the window was found and removed, false otherwise.
    pub fn remove_floating(&mut self, window_id: WindowId) -> bool {
        if let Some(pos) = self.floating_windows.iter().position(|f| f.id == window_id) {
            self.floating_windows.remove(pos);
            self.minimized_windows.remove(&window_id);
            self.window_min_widths.remove(&window_id);
            self.window_min_heights.remove(&window_id);
            self.pending_min_size_clears.remove(&window_id);
            self.float_origin_column.remove(&window_id);
            if self.fullscreen_window == Some(window_id) {
                self.fullscreen_window = None;
            }
            true
        } else {
            false
        }
    }

    pub fn update_floating(&mut self, window_id: WindowId, rect: Rect) -> bool {
        if let Some(floating) = self.floating_windows.iter_mut().find(|f| f.id == window_id) {
            floating.rect = rect;
            true
        } else {
            false
        }
    }

    /// Changes a floating window's width by `delta`, keeping its top-left corner and height.
    /// Shrinking stops at `MIN_COLUMN_WIDTH` but never widens a window that is already narrower.
    ///
    /// Returns true if the window was found, false otherwise.
    pub fn resize_floating(&mut self, window_id: WindowId, delta: i32) -> bool {
        if let Some(floating) = self.floating_windows.iter_mut().find(|f| f.id == window_id) {
            let width = floating.rect.width;
            let floor = MIN_COLUMN_WIDTH.min(width);
            floating.rect.width = width.saturating_add(delta).max(floor);
            true
        } else {
            false
        }
    }

    fn change_floating_rect(
        &mut self,
        window_id: WindowId,
        area: Rect,
        constrain: bool,
        change: impl FnOnce(&mut Rect),
    ) {
        if let Some(window) = self.floating_windows.iter_mut().find(|f| f.id == window_id) {
            let rect = &mut window.rect;
            change(rect);
            if constrain {
                rect.x = rect.x.clamp(
                    area.x,
                    area.x
                        .saturating_add(area.width.saturating_sub(rect.width).max(0)),
                );
                rect.y = rect.y.clamp(
                    area.y,
                    area.y
                        .saturating_add(area.height.saturating_sub(rect.height).max(0)),
                );
            }
        }
    }

    /// Move a floating window by physical pixels and constrain it to the work area.
    pub fn move_floating(&mut self, window_id: WindowId, dx: i32, dy: i32, area: Rect) {
        self.change_floating_rect(window_id, area, true, |rect| {
            rect.x = rect.x.saturating_add(dx);
            rect.y = rect.y.saturating_add(dy);
        });
    }

    /// Set one floating dimension, retaining the existing minimum-size floor.
    pub fn set_floating_size(
        &mut self,
        window_id: WindowId,
        size: i32,
        horizontal: bool,
        area: Rect,
    ) {
        self.change_floating_rect(window_id, area, true, |rect| {
            let dimension = if horizontal {
                &mut rect.width
            } else {
                &mut rect.height
            };
            *dimension = size.max(MIN_COLUMN_WIDTH.min(*dimension));
        });
    }

    /// Center a floating window in the work area.
    pub fn center_floating(&mut self, window_id: WindowId, area: Rect) {
        self.change_floating_rect(window_id, area, true, |rect| {
            rect.x = area
                .x
                .saturating_add(area.width.saturating_sub(rect.width) / 2);
            rect.y = area
                .y
                .saturating_add(area.height.saturating_sub(rect.height) / 2);
        });
    }

    /// Align a floating window horizontally while preserving its vertical position.
    pub fn align_floating(&mut self, window_id: WindowId, area: Rect, alignment: ColumnAlignment) {
        self.change_floating_rect(window_id, area, false, |rect| {
            rect.x = match alignment {
                ColumnAlignment::Left => area.x,
                ColumnAlignment::Center => area
                    .x
                    .saturating_add(area.width.saturating_sub(rect.width) / 2),
                ColumnAlignment::Right => {
                    area.x.saturating_add(area.width).saturating_sub(rect.width)
                }
            };
        });
    }

    pub fn floating_windows(&self) -> &[FloatingWindow] {
        &self.floating_windows
    }

    /// Get the total width of the widest row's strip (sum of all column widths + gaps).
    ///
    /// Note: Negative gaps are treated as zero for calculation purposes.
    pub fn total_width(&self, viewport_width: i32) -> i32 {
        (0..self.rows.len())
            .map(|r| self.total_width_for_row(r, viewport_width))
            .max()
            .unwrap_or(0)
    }

    /// Get the total width of a specific row's strip.
    pub fn total_width_for_row(&self, row_idx: usize, viewport_width: i32) -> i32 {
        self.single_column_manual_for_row(row_idx);
        self.row_strip_width(row_idx, Some(viewport_width))
    }

    fn row_strip_width(&self, row_idx: usize, viewport_width: Option<i32>) -> i32 {
        let Some(row) = self.rows.get(row_idx) else {
            return 0;
        };
        let mut active = row
            .columns
            .iter()
            .filter(|column| self.is_column_active(column))
            .peekable();
        let mut total = 0_i32;
        while let Some(column) = active.next() {
            let width = match viewport_width {
                Some(viewport_width) => {
                    self.effective_column_width(row_idx, column, viewport_width)
                }
                None => column.width().max(self.column_effective_min_width(column)),
            };
            total = total.saturating_add(width);
            if active.peek().is_some() {
                total = total.saturating_add(self.gap.max(0));
            }
        }
        total
    }

    /// Get the current scroll offset of the focused row.
    pub fn scroll_offset(&self) -> f64 {
        self.scroll_offset_for_row(self.focused_row)
    }

    /// Get the current scroll offset for a specific row.
    pub fn scroll_offset_for_row(&self, row_idx: usize) -> f64 {
        self.rows
            .get(row_idx)
            .map(|r| r.scroll_offset)
            .unwrap_or(0.0)
    }

    /// Set the scroll offset of the focused row.
    pub fn set_scroll_offset(&mut self, offset: f64) {
        self.set_scroll_offset_for_row(self.focused_row, offset);
    }

    /// Set the scroll offset for a specific row.
    pub fn set_scroll_offset_for_row(&mut self, row_idx: usize, offset: f64) {
        if let Some(row) = self.rows.get_mut(row_idx) {
            row.scroll_offset = offset;
        }
    }

    /// Get a slice of all columns in the focused row.
    pub fn columns(&self) -> &[Column] {
        self.columns_for_row(self.focused_row)
    }

    /// Get a slice of all columns in a specific row.
    pub fn columns_for_row(&self, row_idx: usize) -> &[Column] {
        self.rows
            .get(row_idx)
            .map(|r| r.columns.as_slice())
            .unwrap_or(&[])
    }

    /// Get a mutable slice of all columns in the focused row.
    pub fn columns_mut(&mut self) -> &mut [Column] {
        let fr = self.focused_row;
        self.columns_mut_for_row(fr)
    }

    /// Get a mutable slice of all columns in a specific row.
    pub fn columns_mut_for_row(&mut self, row_idx: usize) -> &mut [Column] {
        if let Some(r) = self.rows.get_mut(row_idx) {
            &mut r.columns
        } else {
            &mut []
        }
    }

    /// Get a column by index in the focused row (safe access).
    pub fn column(&self, index: usize) -> Option<&Column> {
        self.column_for_row(self.focused_row, index)
    }

    /// Get a column by index in a specific row (safe access).
    pub fn column_for_row(&self, row_idx: usize, index: usize) -> Option<&Column> {
        self.rows.get(row_idx).and_then(|r| r.column(index))
    }

    /// Get a mutable column by index in the focused row.
    pub fn column_mut(&mut self, index: usize) -> Option<&mut Column> {
        let fr = self.focused_row;
        self.column_mut_for_row(fr, index)
    }

    /// Get a mutable column by index in a specific row.
    pub fn column_mut_for_row(&mut self, row_idx: usize, index: usize) -> Option<&mut Column> {
        self.rows.get_mut(row_idx).and_then(|r| r.column_mut(index))
    }

    /// Find a window's row, column, and window indices in the workspace.
    /// Returns (row_index, column_index, window_index_in_column) if found.
    pub fn find_window_location_rc(&self, window_id: WindowId) -> Option<(usize, usize, usize)> {
        for (row_idx, row) in self.rows.iter().enumerate() {
            for (col_idx, column) in row.columns.iter().enumerate() {
                if let Some(win_idx) = column.windows.iter().position(|&w| w == window_id) {
                    return Some((row_idx, col_idx, win_idx));
                }
            }
        }
        None
    }

    /// Get total window count across all rows and columns.
    pub fn window_count(&self) -> usize {
        self.rows
            .iter()
            .map(|r| r.columns.iter().map(|c| c.len()).sum::<usize>())
            .sum()
    }

    /// Get total window count in a specific row.
    pub fn window_count_for_row(&self, row_idx: usize) -> usize {
        self.rows
            .get(row_idx)
            .map(|r| r.columns.iter().map(|c| c.len()).sum::<usize>())
            .unwrap_or(0)
    }

    /// Index of the focused column in the focused row.
    pub fn focused_column_index(&self) -> usize {
        self.rows
            .get(self.focused_row)
            .map(|r| r.focused_column)
            .unwrap_or(0)
    }

    /// Index of the focused window within the focused column of the focused row.
    pub fn focused_window_in_column(&self) -> usize {
        self.rows
            .get(self.focused_row)
            .map(|r| r.focused_window_in_column)
            .unwrap_or(0)
    }

    /// Get the focused window in the focused row, if any.
    pub fn focused_window(&self) -> Option<WindowId> {
        self.rows
            .get(self.focused_row)
            .and_then(|r| r.focused_window())
    }

    /// Get all rows in the workspace.
    pub fn rows(&self) -> &[WorkspaceRow] {
        &self.rows
    }

    /// Get a row by index.
    pub fn row(&self, index: usize) -> Option<&WorkspaceRow> {
        self.rows.get(index)
    }

    /// Get a mutable row by index.
    pub fn row_mut(&mut self, index: usize) -> Option<&mut WorkspaceRow> {
        self.rows.get_mut(index)
    }

    /// Get the number of rows in the workspace (always >= 1).
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    /// Index of the currently focused row.
    pub fn focused_row(&self) -> usize {
        self.focused_row
    }

    /// Set the focused row index (clamped to `< row_count()`).
    pub fn focus_row(&mut self, row_idx: usize) {
        if row_idx < self.rows.len() {
            self.land_focus_in_row(row_idx);
        }
    }

    /// Set the focused row index, returning an error if out of bounds.
    pub fn try_focus_row(&mut self, row_idx: usize) -> Result<(), LayoutError> {
        if row_idx >= self.rows.len() {
            return Err(LayoutError::RowOutOfBounds(
                row_idx,
                self.rows.len().saturating_sub(1),
            ));
        }
        self.land_focus_in_row(row_idx);
        Ok(())
    }

    /// Get fractional height shares for rows.
    pub fn row_shares(&self) -> &[f64] {
        &self.row_shares
    }

    /// Get the gap between rows in pixels.
    pub fn row_gap(&self) -> i32 {
        self.row_gap
    }

    /// Set the gap between rows in pixels. Value is clamped to >= 0.
    pub fn set_row_gap(&mut self, gap: i32) {
        self.row_gap = gap.max(0);
    }

    /// Reconcile row configuration with new height shares.
    ///
    /// If adding rows, new empty rows are appended.
    /// If reducing rows, columns from removed rows are merged in order
    /// into the last surviving row, preserving all windows.
    pub fn set_row_layout(&mut self, shares: &[f64]) {
        let shares: Vec<f64> = if shares.is_empty() {
            vec![1.0]
        } else {
            let sanitized: Vec<f64> = shares
                .iter()
                .take(crate::row::MAX_ROWS)
                .map(|&s| if s.is_finite() { s.max(0.01) } else { 1.0 })
                .collect();
            if sanitized.is_empty() {
                vec![1.0]
            } else {
                sanitized
            }
        };
        let new_count = shares.len();
        let cur_count = self.rows.len();
        for row_idx in 0..cur_count {
            self.single_column_manual_for_row(row_idx);
        }

        if new_count > cur_count {
            for _ in cur_count..new_count {
                self.rows.push(WorkspaceRow::default());
            }
        } else if new_count < cur_count {
            let target_row_idx = new_count - 1;
            let merged_focused_window = (self.focused_row >= new_count)
                .then(|| self.focused_window())
                .flatten();
            let removed_rows: Vec<WorkspaceRow> = self.rows.drain(new_count..).collect();
            for mut removed in removed_rows {
                let target_has_active = self.rows[target_row_idx]
                    .columns
                    .iter()
                    .any(|column| self.is_column_active(column));
                if !target_has_active
                    && self.rows[target_row_idx]
                        .single_column_manual
                        .borrow()
                        .is_none()
                {
                    *self.rows[target_row_idx].single_column_manual.borrow_mut() =
                        removed.single_column_manual.get_mut().take();
                }
                if let Some(state) = removed.maximized_column.take() {
                    if self.rows[target_row_idx].maximized_column.is_none()
                        && removed
                            .columns
                            .iter()
                            .any(|c| c.contains(state.sentinel_window))
                    {
                        self.rows[target_row_idx].maximized_column = Some(state);
                    } else if let Some(col) = removed
                        .columns
                        .iter_mut()
                        .find(|c| c.contains(state.sentinel_window))
                    {
                        col.set_width(state.original_width);
                        col.width_fraction_cache = state.width_fraction_cache;
                    }
                }
                self.rows[target_row_idx]
                    .columns
                    .append(&mut removed.columns);
            }
            self.single_column_manual_for_row(target_row_idx);
            if let Some(wid) = merged_focused_window {
                if let Some((col_idx, win_idx)) =
                    self.rows[target_row_idx].find_window_location(wid)
                {
                    self.rows[target_row_idx].focused_column = col_idx;
                    self.rows[target_row_idx].focused_window_in_column = win_idx;
                }
            }
            let target_col_count = self.rows[target_row_idx].columns.len();
            if target_col_count > 0 {
                self.rows[target_row_idx].focused_column = self.rows[target_row_idx]
                    .focused_column
                    .min(target_col_count - 1);
                let win_count = self.rows[target_row_idx].columns
                    [self.rows[target_row_idx].focused_column]
                    .len();
                if win_count > 0 {
                    self.rows[target_row_idx].focused_window_in_column = self.rows[target_row_idx]
                        .focused_window_in_column
                        .min(win_count - 1);
                } else {
                    self.rows[target_row_idx].focused_window_in_column = 0;
                }
            } else {
                self.rows[target_row_idx].focused_column = 0;
                self.rows[target_row_idx].focused_window_in_column = 0;
            }
        }

        self.row_shares = shares;
        self.focused_row = self.focused_row.min(self.rows.len().saturating_sub(1));
    }

    /// Get all window IDs in this workspace (both tiled and floating across all rows).
    ///
    /// Useful for migrating windows when monitors are disconnected.
    pub fn all_window_ids(&self) -> Vec<WindowId> {
        let mut ids: Vec<WindowId> = self
            .rows
            .iter()
            .flat_map(|r| r.columns.iter().flat_map(|c| c.windows().iter().copied()))
            .collect();
        ids.extend(self.floating_windows.iter().map(|f| f.id));
        ids
    }

    /// Get the gap between columns in pixels.
    pub fn gap(&self) -> i32 {
        self.gap
    }

    /// Set the gap between columns in pixels.
    /// Value is clamped to >= 0.
    pub fn set_gap(&mut self, gap: i32) {
        self.gap = gap.max(0);
    }

    /// Get outer gaps as (left, right, top, bottom).
    pub fn outer_gaps(&self) -> (i32, i32, i32, i32) {
        (
            self.outer_gap_left,
            self.outer_gap_right,
            self.outer_gap_top,
            self.outer_gap_bottom,
        )
    }

    /// Set the gap at viewport edges in pixels.
    /// Values are clamped to >= 0.
    pub fn set_outer_gaps(&mut self, left: i32, right: i32, top: i32, bottom: i32) {
        self.outer_gap_left = left.max(0);
        self.outer_gap_right = right.max(0);
        self.outer_gap_top = top.max(0);
        self.outer_gap_bottom = bottom.max(0);
    }

    pub fn default_column_width(&self) -> i32 {
        self.default_column_width
    }

    /// Set the default width for new columns.
    /// Value is clamped to >= MIN_COLUMN_WIDTH (100px).
    pub fn set_default_column_width(&mut self, width: i32) {
        self.default_column_width = width.max(MIN_COLUMN_WIDTH);
    }

    /// Set the pixels reserved at the top of Tabbed columns for the tab strip overlay.
    /// Value is clamped to >= 0. Vertical columns ignore this value.
    pub fn set_tab_strip_reserve_px(&mut self, px: i32) {
        self.tab_strip_reserve_px = px.max(0);
    }

    pub fn set_centering_mode(&mut self, mode: CenteringMode) {
        self.centering_mode = mode;
    }

    /// Get whether scroll animations are skipped.
    pub fn reduce_motion(&self) -> bool {
        self.reduce_motion
    }

    /// Set whether to skip scroll animations (snap instantly).
    pub fn set_reduce_motion(&mut self, reduce: bool) {
        self.reduce_motion = reduce;
    }

    /// Set scroll animation duration and easing (from `[animation]` config).
    pub fn set_scroll_animation(&mut self, duration_ms: u64, easing: Easing) {
        self.scroll_duration_ms = duration_ms;
        self.scroll_easing = easing;
    }

    pub fn set_center_columns(&mut self, mode: CenterColumns) {
        if self.center_columns != mode {
            for row in &mut self.rows {
                *row.fit_release.get_mut() = None;
            }
        }
        self.center_columns = mode;
    }

    pub fn center_columns(&self) -> CenterColumns {
        self.center_columns
    }

    /// Set whether center-column can scroll past content edges.
    pub fn set_center_past_edges(&mut self, allow: bool) {
        if self.center_past_edges != allow || !allow {
            for row in &mut self.rows {
                row.edge_alignment = None;
            }
        }
        self.center_past_edges = allow;
    }

    /// Shrink partially visible, unfocused columns to the visible part of the viewport
    /// instead of letting them overflow past the viewport edge.
    pub fn set_fit_unfocused(&mut self, fit: bool) {
        self.fit_unfocused = fit;
    }

    pub fn set_single_column_full_width(&mut self, enabled: bool) {
        if self.single_column_full_width != enabled {
            for row in &mut self.rows {
                *row.single_column_manual.get_mut() = None;
                row.auto_width_signature = None;
            }
        }
        self.single_column_full_width = enabled;
    }

    pub fn single_column_full_width(&self) -> bool {
        self.single_column_full_width
    }

    /// A column is active when at least one window is not minimized.
    pub(crate) fn is_column_active(&self, column: &Column) -> bool {
        column
            .windows()
            .iter()
            .any(|w| !self.minimized_windows.contains(w))
    }
}
