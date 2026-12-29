use crate::*;

use crate::workspace::Workspace;

impl Workspace {
    pub fn column_x(&self, column_index: usize, viewport_width: i32) -> i32 {
        self.column_x_for_row(self.focused_row, column_index, viewport_width)
    }

    pub fn column_x_for_row(
        &self,
        row_idx: usize,
        column_index: usize,
        viewport_width: i32,
    ) -> i32 {
        self.column_x_with_minimized_handling_for_row(row_idx, column_index, true, viewport_width)
    }

    /// Compute the X position of a column in the focused row, optionally skipping minimized columns.
    pub fn column_x_with_minimized_handling(
        &self,
        column_index: usize,
        skip_minimized: bool,
        viewport_width: i32,
    ) -> i32 {
        self.column_x_with_minimized_handling_for_row(
            self.focused_row,
            column_index,
            skip_minimized,
            viewport_width,
        )
    }

    /// Compute the X position of a column in a specific row.
    pub fn column_x_with_minimized_handling_for_row(
        &self,
        row_idx: usize,
        column_index: usize,
        skip_minimized: bool,
        viewport_width: i32,
    ) -> i32 {
        let gap = self.gap.max(0);
        let Some(row) = self.rows.get(row_idx) else {
            return 0;
        };

        let mut x = 0;
        for (i, col) in row.columns.iter().enumerate() {
            if i == column_index {
                return x;
            }
            if skip_minimized && !self.is_column_active(col) {
                continue;
            }
            x = x
                .saturating_add(self.effective_column_width(row_idx, col, viewport_width))
                .saturating_add(gap);
        }
        x
    }

    /// Get the x-coordinate and width of the focused column in the focused row.
    fn focused_column_bounds(&self, viewport_width: i32) -> Option<(i32, i32)> {
        let fr = self.focused_row;
        let row = self.rows.get(fr)?;
        row.columns.get(row.focused_column).map(|col| {
            let x = self.column_x_for_row(fr, row.focused_column, viewport_width);
            (x, self.effective_column_width(fr, col, viewport_width))
        })
    }

    /// The width of the visible strip area inside the viewport (viewport minus outer padding).
    pub fn visible_width(&self, viewport_width: i32) -> i32 {
        viewport_width
            .saturating_sub(self.outer_gap_left.max(0))
            .saturating_sub(self.outer_gap_right.max(0))
            .max(0)
    }

    /// Find the only active column when its right edge meets the visible strip.
    pub fn lone_right_aligned_column(&self, row_idx: usize, viewport_width: i32) -> Option<usize> {
        if self.fullscreen_window.is_some() {
            return None;
        }
        let row = self.rows.get(row_idx)?;
        let mut active = row
            .columns
            .iter()
            .enumerate()
            .filter(|(_, c)| self.is_column_active(c));
        let (index, column) = active.next()?;
        if active.next().is_some() {
            return None;
        }
        let width = self.effective_column_width(row_idx, column, viewport_width);
        let visible = self.visible_width(viewport_width);
        let target = row
            .active_animation
            .as_ref()
            .map_or(row.scroll_offset, |a| a.target());
        (width < visible
            && i64::from(self.column_x_for_row(row_idx, index, viewport_width)) + i64::from(width)
                - i64::from(target.round() as i32)
                == i64::from(visible))
        .then_some(index)
    }

    /// Whether a column fits fully inside the visible strip at its current scroll position.
    pub fn column_is_fully_visible_for_row(
        &self,
        row_idx: usize,
        column_idx: usize,
        viewport_width: i32,
    ) -> bool {
        let Some(column) = self
            .rows
            .get(row_idx)
            .and_then(|row| row.columns.get(column_idx))
        else {
            return false;
        };
        let x = i64::from(self.column_x_for_row(row_idx, column_idx, viewport_width))
            - i64::from(self.effective_scroll_offset_for_row(row_idx).round() as i32);
        let width = self.effective_column_width(row_idx, column, viewport_width);
        x >= 0 && x + i64::from(width) <= i64::from(self.visible_width(viewport_width))
    }

    /// Insert before a right-aligned column while preserving its target screen position.
    /// Returns whether the inserted column is fully visible.
    pub fn insert_window_left_of_right_aligned(
        &mut self,
        window_id: WindowId,
        width: Option<i32>,
        row_idx: usize,
        column_idx: usize,
        viewport_width: i32,
        take_focus: bool,
    ) -> Result<bool, LayoutError> {
        let keep_fit = self.center_columns == CenterColumns::Fit
            && self.fit_release_for_row(row_idx, viewport_width)
                == Some(crate::row::FitEdge::Right);
        let row = &self.rows[row_idx];
        let target = row
            .active_animation
            .as_ref()
            .map_or(row.scroll_offset, |a| a.target());
        let old_x = self.column_x_for_row(row_idx, column_idx, viewport_width);
        if take_focus {
            self.insert_window_at_row_column(window_id, row_idx, width, column_idx)?;
        } else {
            self.insert_window_at_row_column_no_focus(window_id, row_idx, width, column_idx)?;
        }
        let new_x = self.column_x_for_row(row_idx, column_idx + 1, viewport_width);
        let offset = target + f64::from(new_x - old_x);
        self.rows[row_idx].active_animation = None;
        self.rows[row_idx].scroll_offset = offset;
        if keep_fit
            && self.total_width_for_row(row_idx, viewport_width)
                <= self.visible_width(viewport_width)
        {
            let signature = self.fit_signature(row_idx, viewport_width, crate::row::FitEdge::Right);
            *self.rows[row_idx].fit_release.borrow_mut() = Some(signature);
        }
        Ok(self.column_is_fully_visible_for_row(row_idx, column_idx, viewport_width))
    }

    pub(super) fn scroll_bounds_for_row(
        &self,
        row_idx: usize,
        viewport_width: i32,
        min_scroll: f64,
        max_scroll: f64,
    ) -> (f64, f64) {
        if self.rows.get(row_idx).is_none() {
            return (min_scroll, max_scroll);
        }
        if self.center_columns == CenterColumns::Fit {
            if let Some(edge) = self.fit_release_for_row(row_idx, viewport_width) {
                if self.fullscreen_window.is_none() {
                    let free_space = self
                        .visible_width(viewport_width)
                        .saturating_sub(self.total_width_for_row(row_idx, viewport_width));
                    let offset = match edge {
                        crate::row::FitEdge::Left => 0.0,
                        crate::row::FitEdge::Right => -(free_space as f64),
                    };
                    return (offset, offset);
                }
                return (min_scroll, max_scroll);
            }
        }
        if self.center_columns == CenterColumns::Off || self.fullscreen_window.is_some() {
            return (min_scroll, max_scroll);
        }
        self.automatic_center_offset_for_row(row_idx, viewport_width)
            .map_or((min_scroll, max_scroll), |offset| (offset, offset))
    }

    fn automatic_center_offset_for_row(&self, row_idx: usize, viewport_width: i32) -> Option<f64> {
        let row = self.rows.get(row_idx)?;
        let mut count = 0;
        let mut width = 0_i32;
        for column in row.columns.iter().filter(|c| self.is_column_active(c)) {
            if count > 0 {
                width = width.saturating_add(self.gap.max(0));
            }
            width =
                width.saturating_add(self.effective_column_width(row_idx, column, viewport_width));
            count += 1;
        }
        let visible_width = self.visible_width(viewport_width);
        if count > 0
            && (self.center_columns == CenterColumns::Fit || count == 1)
            && width <= visible_width
        {
            return Some((-(visible_width - width) / 2) as f64);
        }
        None
    }

    fn fit_release_for_row(
        &self,
        row_idx: usize,
        viewport_width: i32,
    ) -> Option<crate::row::FitEdge> {
        let mut release = self.rows[row_idx].fit_release.borrow_mut();
        let previous = release.as_ref()?;
        let current = self.fit_signature(row_idx, viewport_width, previous.edge);
        let same_columns = previous.columns.len() == current.columns.len()
            && previous.columns.iter().zip(&current.columns).all(
                |((old_ids, old_width), (new_ids, new_width))| {
                    old_width == new_width && old_ids.iter().any(|id| new_ids.contains(id))
                },
            );
        if previous.gap == current.gap
            && previous.visible_width == current.visible_width
            && same_columns
        {
            let edge = current.edge;
            *release = Some(current);
            Some(edge)
        } else {
            *release = None;
            None
        }
    }

    fn fit_signature(
        &self,
        row_idx: usize,
        viewport_width: i32,
        edge: crate::row::FitEdge,
    ) -> crate::row::FitRelease {
        let columns = self.rows[row_idx]
            .columns
            .iter()
            .filter(|column| self.is_column_active(column))
            .map(|column| {
                (
                    column.windows().to_vec(),
                    self.effective_column_width(row_idx, column, viewport_width),
                )
            })
            .collect();
        crate::row::FitRelease {
            edge,
            columns,
            gap: self.gap.max(0),
            visible_width: self.visible_width(viewport_width),
        }
    }

    pub(super) fn clamp_scroll_offset_for_row(
        &self,
        row_idx: usize,
        offset: f64,
        viewport_width: i32,
        min_scroll: f64,
        max_scroll: f64,
    ) -> f64 {
        let (min_scroll, max_scroll) =
            self.scroll_bounds_for_row(row_idx, viewport_width, min_scroll, max_scroll);
        offset.clamp(min_scroll, max_scroll)
    }

    pub(super) fn clamp_scroll_offset(
        &self,
        offset: f64,
        viewport_width: i32,
        min_scroll: f64,
        max_scroll: f64,
    ) -> f64 {
        self.clamp_scroll_offset_for_row(
            self.focused_row,
            offset,
            viewport_width,
            min_scroll,
            max_scroll,
        )
    }

    /// Whether the focused column should be centered under current centering mode.
    fn should_center(&self, col_width: i32, vis_w: i32) -> bool {
        match self.centering_mode {
            CenteringMode::Center => true,
            CenteringMode::JustInView => false,
            CenteringMode::OnOverflow => col_width > vis_w,
        }
    }

    /// Ensure the focused column is visible in the viewport.
    pub fn ensure_focused_visible(&mut self, viewport_width: i32) {
        let fr = self.focused_row;
        self.ensure_focused_visible_for_row(fr, viewport_width);
    }

    /// Ensure the focused column of a specific row is visible.
    pub fn ensure_focused_visible_for_row(&mut self, row_idx: usize, viewport_width: i32) {
        let Some(row) = self.rows.get(row_idx) else {
            return;
        };
        if row.columns.is_empty() {
            return;
        }

        let Some(col) = row.columns.get(row.focused_column) else {
            return;
        };
        let col_x = self.column_x_for_row(row_idx, row.focused_column, viewport_width);
        let col_width = self.effective_column_width(row_idx, col, viewport_width);
        let vis_w = self.visible_width(viewport_width);

        let should_center = self.should_center(col_width, vis_w);
        let row_total_w = self.total_width_for_row(row_idx, viewport_width);
        let current_scroll = self.rows[row_idx].scroll_offset;

        let unconstrained_offset = if should_center {
            let col_center = col_x.saturating_add(col_width / 2);
            (col_center.saturating_sub(vis_w / 2)) as f64
        } else {
            let scroll_left = current_scroll.round() as i32;
            let scroll_right = scroll_left.saturating_add(vis_w);
            let col_right = col_x.saturating_add(col_width);

            if col_x < scroll_left {
                col_x as f64
            } else if col_right > scroll_right {
                col_right.saturating_sub(vis_w) as f64
            } else {
                current_scroll
            }
        };

        let max_scroll = (row_total_w - vis_w).max(0) as f64;
        let min_scroll = if self.center_past_edges {
            f64::NEG_INFINITY
        } else {
            0.0
        };
        self.rows[row_idx].scroll_offset = self.clamp_scroll_offset_for_row(
            row_idx,
            unconstrained_offset,
            viewport_width,
            min_scroll,
            max_scroll,
        );
    }

    pub fn resize_focused_column(&mut self, delta: i32, viewport_width: i32) -> bool {
        if delta == 0 {
            return false;
        }
        let fr = self.focused_row;
        let foc = self.rows[fr].focused_column;
        let restored = self.restore_maximized_column_in_row(fr, Some(foc));
        let mut changed = restored;
        if let Some(column) = self.rows[fr].columns.get(foc) {
            let prev_width = column.width();
            let eff_w = self.effective_column_width(fr, column, viewport_width);
            let new_width = eff_w.saturating_add(delta).max(MIN_COLUMN_WIDTH);
            if new_width != eff_w || new_width != prev_width {
                self.mark_single_column_manual(fr, foc);
            }
            let column = &mut self.rows[fr].columns[foc];
            column.set_width(new_width);
            if column.width() != prev_width || column.width() != eff_w {
                column.manual_width = true;
                changed = true;
            }
            for wid in column.windows() {
                let removed_w = self.window_min_widths.remove(wid).is_some();
                let removed_h = self.window_min_heights.remove(wid).is_some();
                if removed_w || removed_h {
                    changed = true;
                }
            }
        }
        changed
    }

    fn nearest_active_column_left_in_row(
        &self,
        row_idx: usize,
        column_index: usize,
    ) -> Option<usize> {
        let row = self.rows.get(row_idx)?;
        (0..column_index).rev().find(|&index| {
            row.columns
                .get(index)
                .is_some_and(|col| self.is_column_active(col))
        })
    }

    fn nearest_active_column_right_in_row(
        &self,
        row_idx: usize,
        column_index: usize,
    ) -> Option<usize> {
        let row = self.rows.get(row_idx)?;
        (column_index + 1..row.columns.len()).find(|&index| {
            row.columns
                .get(index)
                .is_some_and(|col| self.is_column_active(col))
        })
    }

    fn nearest_active_column_left(&self, column_index: usize) -> Option<usize> {
        self.nearest_active_column_left_in_row(self.focused_row, column_index)
    }

    fn nearest_active_column_right(&self, column_index: usize) -> Option<usize> {
        self.nearest_active_column_right_in_row(self.focused_row, column_index)
    }

    /// Swap the focused column with the nearest active column to its left,
    /// skipping minimized-only columns without moving them.
    pub fn move_column_left(&mut self) -> bool {
        let fr = self.focused_row;
        let foc = self.rows[fr].focused_column;
        if let Some(left) = self.nearest_active_column_left_in_row(fr, foc) {
            self.rows[fr].columns.swap(foc, left);
            self.rows[fr].focused_column = left;
            true
        } else {
            false
        }
    }

    /// Swap the focused column with the nearest active column to its right,
    /// skipping minimized-only columns without moving them.
    pub fn move_column_right(&mut self) -> bool {
        let fr = self.focused_row;
        let foc = self.rows[fr].focused_column;
        if let Some(right) = self.nearest_active_column_right_in_row(fr, foc) {
            self.rows[fr].columns.swap(foc, right);
            self.rows[fr].focused_column = right;
            true
        } else {
            false
        }
    }

    /// Move the focused column to the start of the strip.
    pub fn move_column_to_start(&mut self) -> bool {
        let fr = self.focused_row;
        let foc = self.rows[fr].focused_column;
        self.reorder_column(foc, 0)
    }

    /// Move the focused column to the end of the strip.
    pub fn move_column_to_end(&mut self) -> bool {
        let fr = self.focused_row;
        let len = self.rows[fr].columns.len();
        if len > 0 {
            let foc = self.rows[fr].focused_column;
            self.reorder_column(foc, len - 1)
        } else {
            false
        }
    }

    /// Move a column from one index to another in the focused row.
    pub fn reorder_column(&mut self, from: usize, to: usize) -> bool {
        let fr = self.focused_row;
        self.reorder_column_in_row(fr, from, to)
    }

    /// Move a column from one index to another in a specific row.
    pub fn reorder_column_in_row(&mut self, row_idx: usize, from: usize, to: usize) -> bool {
        let Some(row) = self.rows.get_mut(row_idx) else {
            return false;
        };
        if from == to || from >= row.columns.len() || to >= row.columns.len() {
            return false;
        }
        let column = row.columns.remove(from);
        row.columns.insert(to, column);

        if row.focused_column == from {
            row.focused_column = to;
        } else if from < to {
            if row.focused_column > from && row.focused_column <= to {
                row.focused_column -= 1;
            }
        } else if row.focused_column >= to && row.focused_column < from {
            row.focused_column += 1;
        }
        self.clamp_focus_indices_for_row(row_idx);
        true
    }

    /// Remove an entire column from the focused row and return it.
    pub fn remove_column(&mut self, index: usize) -> Option<Column> {
        let fr = self.focused_row;
        self.remove_column_in_row(fr, index)
    }

    /// Remove an entire column from a specific row and return it.
    pub fn remove_column_in_row(&mut self, row_idx: usize, index: usize) -> Option<Column> {
        self.single_column_manual_for_row(row_idx);
        let row = self.rows.get_mut(row_idx)?;
        if index >= row.columns.len() {
            return None;
        }
        let removed_focused = row.focused_column == index;
        let col = row.columns.remove(index);
        row.auto_width_signature = None;
        if row
            .maximized_column
            .as_ref()
            .is_some_and(|m| col.contains(m.sentinel_window))
        {
            row.maximized_column = None;
        }
        for wid in col.windows() {
            self.minimized_windows.remove(wid);
            if self.fullscreen_window == Some(*wid) {
                self.fullscreen_window = None;
            }
        }
        if row.columns.is_empty() {
            row.focused_column = 0;
            row.focused_window_in_column = 0;
            row.scroll_offset = 0.0;
        } else {
            if row.focused_column > index {
                row.focused_column -= 1;
            }
            // Outside fullscreen, centering needs a viewport; defer bounds repair
            // to reveal/reconcile so removal preserves the animation's start.
            if self.center_columns == CenterColumns::Off || self.fullscreen_window.is_some() {
                let max_scroll = self.row_strip_width(row_idx, None).max(0) as f64;
                let row = &mut self.rows[row_idx];
                row.scroll_offset = row.scroll_offset.clamp(0.0, max_scroll);
            }
        }
        self.clamp_focus_indices_for_row(row_idx);
        if removed_focused {
            let row = &mut self.rows[row_idx];
            if let Some(column) = row.columns.get_mut(row.focused_column) {
                if let Some(active_tab) = column
                    .effective_visible_tab(|window| self.minimized_windows.contains(&window))
                    .or_else(|| column.active_tab_idx())
                {
                    row.focused_window_in_column = active_tab;
                    column.set_active_tab(active_tab);
                }
            }
        }
        if row_idx == self.focused_row {
            self.sync_active_tab_to_focus();
        }
        Some(col)
    }

    /// Restore a maximized column's original width before moving it.
    pub fn restore_column_width_for_move(&mut self, row_idx: usize, index: usize) {
        let Some(row) = self.rows.get_mut(row_idx) else {
            return;
        };
        let Some(column) = row.columns.get_mut(index) else {
            return;
        };
        if row
            .maximized_column
            .as_ref()
            .is_some_and(|state| column.contains(state.sentinel_window))
        {
            let state = row.maximized_column.take().unwrap();
            column.set_width(state.original_width);
            column.width_fraction_cache = state.width_fraction_cache;
        }
    }

    /// Remove a column leaving this workspace, restoring its unmaximized width and clearing its cached minima.
    pub fn remove_column_for_transfer(&mut self, row_idx: usize, index: usize) -> Option<Column> {
        self.restore_column_width_for_move(row_idx, index);
        let column = self.remove_column_in_row(row_idx, index)?;
        for window in column.windows() {
            self.window_min_widths.remove(window);
            self.window_min_heights.remove(window);
            self.pending_min_size_clears.remove(window);
        }
        Some(column)
    }

    /// Insert a column at the given index in the focused row.
    pub fn insert_column_at(&mut self, column: Column, index: usize) {
        let fr = self.focused_row;
        self.insert_column_at_row(column, fr, index);
    }

    /// Insert a column at the given index in a specific row.
    pub fn insert_column_at_row(&mut self, column: Column, row_idx: usize, index: usize) {
        if column.is_empty() {
            return;
        }
        if column
            .windows()
            .iter()
            .any(|wid| self.contains_window(*wid))
        {
            return;
        }
        self.single_column_manual_for_row(row_idx);
        let Some(row) = self.rows.get_mut(row_idx) else {
            return;
        };
        let clamped = index.min(row.columns.len());
        let was_empty = row.columns.is_empty();
        row.columns.insert(clamped, column);
        row.auto_width_signature = None;
        if !was_empty && row.focused_column >= clamped {
            row.focused_column += 1;
        }
        self.clamp_focus_indices_for_row(row_idx);
    }

    /// Moves the focused window into the nearest active left column, or unstacks left if none
    /// exists.
    /// Focus follows the window, including the receiver's active tab; empty source columns are
    /// removed.
    pub fn move_window_left(&mut self) -> bool {
        let fr = self.focused_row;
        self.single_column_manual_for_row(fr);
        if self.rows[fr].columns.is_empty() {
            return false;
        }
        let foc = self.rows[fr].focused_column;
        let Some(target_idx) = self.nearest_active_column_left_in_row(fr, foc) else {
            return self.expel_to_left();
        };
        let row = &mut self.rows[fr];
        let source_col = row.focused_column;
        let Some(wid) = row.columns[source_col].remove_at_index(row.focused_window_in_column)
        else {
            return false;
        };
        row.on_window_removed_from_column(source_col, wid);
        if row.columns[source_col].is_empty() {
            row.columns.remove(source_col);
            row.auto_width_signature = None;
        }
        row.columns[target_idx].add_window(wid);
        row.focused_column = target_idx;
        row.focused_window_in_column = row.columns[target_idx].len() - 1;
        self.sync_active_tab_to_focus();
        true
    }

    /// Join the nearest active column to the right, skipping minimized-only columns.
    /// If none exists, unstack to the right (no-op for a lone window).
    /// Focus follows the moved window. If the source column becomes empty it is removed.
    /// In a Tabbed receiver, the moved window becomes the new active tab.
    pub fn move_window_right(&mut self) -> bool {
        let fr = self.focused_row;
        self.single_column_manual_for_row(fr);
        if self.rows[fr].columns.is_empty() {
            return false;
        }
        let foc = self.rows[fr].focused_column;
        let Some(mut target_idx) = self.nearest_active_column_right_in_row(fr, foc) else {
            return self.expel_to_right();
        };
        let row = &mut self.rows[fr];
        let source_col = row.focused_column;
        let Some(wid) = row.columns[source_col].remove_at_index(row.focused_window_in_column)
        else {
            return false;
        };
        row.on_window_removed_from_column(source_col, wid);
        if row.columns[source_col].is_empty() {
            row.columns.remove(source_col);
            row.auto_width_signature = None;
            target_idx -= 1;
        }
        row.columns[target_idx].add_window(wid);
        row.focused_column = target_idx;
        row.focused_window_in_column = row.columns[target_idx].len() - 1;
        self.sync_active_tab_to_focus();
        true
    }

    /// Push the focused window out to a new column on the left.
    pub fn expel_to_left(&mut self) -> bool {
        let fr = self.focused_row;
        self.single_column_manual_for_row(fr);
        let row = &mut self.rows[fr];
        if row.columns.is_empty() || row.columns[row.focused_column].len() <= 1 {
            return false;
        }
        let source_col = row.focused_column;
        let manual_width = row.columns[source_col].manual_width;
        let (width, cache) = match &row.maximized_column {
            Some(state) if row.columns[source_col].contains(state.sentinel_window) => {
                (state.original_width, state.width_fraction_cache.clone())
            }
            _ => (
                row.columns[source_col].width(),
                row.columns[source_col].width_fraction_cache.clone(),
            ),
        };
        let Some(wid) = row.columns[source_col].remove_at_index(row.focused_window_in_column)
        else {
            return false;
        };
        row.on_window_removed_from_column(source_col, wid);
        let old_len = row.columns[source_col].len();
        if row.focused_window_in_column >= old_len {
            row.focused_window_in_column = old_len.saturating_sub(1);
        }
        let mut new_col = Column::new(wid, width);
        new_col.manual_width = manual_width;
        new_col.width_fraction_cache = cache;
        row.columns.insert(source_col, new_col);
        row.auto_width_signature = None;
        row.focused_window_in_column = 0;
        true
    }

    /// Push the focused window out to a new column on the right.
    pub fn expel_to_right(&mut self) -> bool {
        let fr = self.focused_row;
        self.single_column_manual_for_row(fr);
        let row = &mut self.rows[fr];
        if row.columns.is_empty() || row.columns[row.focused_column].len() <= 1 {
            return false;
        }
        let source_col = row.focused_column;
        let manual_width = row.columns[source_col].manual_width;
        let (width, cache) = match &row.maximized_column {
            Some(state) if row.columns[source_col].contains(state.sentinel_window) => {
                (state.original_width, state.width_fraction_cache.clone())
            }
            _ => (
                row.columns[source_col].width(),
                row.columns[source_col].width_fraction_cache.clone(),
            ),
        };
        let Some(wid) = row.columns[source_col].remove_at_index(row.focused_window_in_column)
        else {
            return false;
        };
        row.on_window_removed_from_column(source_col, wid);
        let old_len = row.columns[source_col].len();
        if row.focused_window_in_column >= old_len {
            row.focused_window_in_column = old_len.saturating_sub(1);
        }
        let mut new_col = Column::new(wid, width);
        new_col.manual_width = manual_width;
        new_col.width_fraction_cache = cache;
        row.columns.insert(source_col + 1, new_col);
        row.auto_width_signature = None;
        row.focused_column += 1;
        row.focused_window_in_column = 0;
        true
    }

    /// Append and focus the first non-minimized window from the nearest
    /// active column to the right, skipping minimized-only columns.
    /// Remove the source column if it empties.
    /// No-op if there is no non-minimized window to the right.
    pub fn consume_from_right(&mut self) -> bool {
        let fr = self.focused_row;
        if let Some(right) = self.nearest_active_column_right(self.rows[fr].focused_column) {
            self.consume_from_column(right)
        } else {
            false
        }
    }

    /// Append and focus the first non-minimized window from the nearest
    /// active column to the left, skipping minimized-only columns.
    /// Remove the source column if it empties.
    /// No-op if there is no non-minimized window to the left.
    pub fn consume_from_left(&mut self) -> bool {
        let fr = self.focused_row;
        if let Some(left) = self.nearest_active_column_left(self.rows[fr].focused_column) {
            self.consume_from_column(left)
        } else {
            false
        }
    }

    fn consume_from_column(&mut self, source: usize) -> bool {
        let fr = self.focused_row;
        self.single_column_manual_for_row(fr);
        let row = &mut self.rows[fr];
        let Some(window_index) = row.columns[source]
            .windows()
            .iter()
            .position(|wid| !self.minimized_windows.contains(wid))
        else {
            return false;
        };
        let Some(wid) = row.columns[source].remove_at_index(window_index) else {
            return false;
        };
        row.on_window_removed_from_column(source, wid);
        if row.columns[source].is_empty() {
            row.columns.remove(source);
            row.auto_width_signature = None;
            if source < row.focused_column {
                row.focused_column -= 1;
            }
        }
        row.columns[row.focused_column].add_window(wid);
        row.focused_window_in_column = row.columns[row.focused_column].len().saturating_sub(1);
        self.sync_active_tab_to_focus();
        true
    }

    /// Swaps the focused window upward while preserving its active-tab identity.
    /// No-op without a valid focused tiled window or at the top.
    pub fn move_window_up_in_column(&mut self) -> bool {
        let fr = self.focused_row;
        let row = &mut self.rows[fr];
        let Some(column) = row.columns.get_mut(row.focused_column) else {
            return false;
        };
        if row.focused_window_in_column == 0 || row.focused_window_in_column >= column.len() {
            return false;
        }
        let cur = row.focused_window_in_column;
        column.swap_windows(cur, cur - 1);
        row.focused_window_in_column -= 1;
        self.sync_active_tab_to_focus();
        true
    }

    /// Move the focused window up in its column, or to the row above if at the top
    /// of the column and `allow_cross_row` is true.
    pub fn move_window_up(&mut self, allow_cross_row: bool) -> bool {
        let fr = self.focused_row;
        let at_top = self
            .rows
            .get(fr)
            .is_some_and(|r| r.focused_window_in_column == 0);
        if at_top {
            if allow_cross_row && fr > 0 {
                let _ = self.move_window_to_row_up();
                self.focused_row != fr
            } else {
                false
            }
        } else {
            self.move_window_up_in_column()
        }
    }

    /// Swap the focused window with the one below in the same column.
    /// No-op when there is no focused tiled window or it is already at the bottom.
    pub fn move_window_down_in_column(&mut self) -> bool {
        let fr = self.focused_row;
        let row = &mut self.rows[fr];
        let Some(column) = row.columns.get_mut(row.focused_column) else {
            return false;
        };
        if row.focused_window_in_column >= column.len().saturating_sub(1) {
            return false;
        }
        let cur = row.focused_window_in_column;
        column.swap_windows(cur, cur + 1);
        row.focused_window_in_column += 1;
        self.sync_active_tab_to_focus();
        true
    }

    /// Move the focused window down in its column, or to the row below if at the bottom
    /// of the column and `allow_cross_row` is true.
    pub fn move_window_down(&mut self, allow_cross_row: bool) -> bool {
        let fr = self.focused_row;
        let at_bottom = self.rows.get(fr).is_some_and(|r| {
            r.columns
                .get(r.focused_column)
                .is_some_and(|col| r.focused_window_in_column + 1 >= col.len())
        });
        if at_bottom {
            if allow_cross_row && fr + 1 < self.rows.len() {
                let _ = self.move_window_to_row_down();
                self.focused_row != fr
            } else {
                false
            }
        } else {
            self.move_window_down_in_column()
        }
    }

    /// Scroll the focused row's strip by a pixel delta.
    pub fn scroll_by(&mut self, delta: f64, viewport_width: i32) {
        let fr = self.focused_row;
        self.scroll_row_by(fr, delta, viewport_width);
    }

    /// Scroll a specific row's strip by a pixel delta.
    pub fn scroll_row_by(&mut self, row_idx: usize, delta: f64, viewport_width: i32) {
        let row_total_w = self.total_width_for_row(row_idx, viewport_width);
        let vis_w = self.visible_width(viewport_width);
        let Some(row) = self.rows.get_mut(row_idx) else {
            return;
        };
        row.edge_alignment = None;
        if let Some(anim) = row.active_animation.take() {
            row.scroll_offset = anim.current_offset();
        }
        let safe_delta = if delta.is_finite() { delta } else { 0.0 };
        let new_offset = self.rows[row_idx].scroll_offset + safe_delta;
        let max_scroll = (row_total_w - vis_w).max(0);
        self.rows[row_idx].scroll_offset = self.clamp_scroll_offset_for_row(
            row_idx,
            new_offset,
            viewport_width,
            0.0,
            max_scroll as f64,
        );
    }

    fn past_edge_scroll_bounds_for_row(&self, row_idx: usize, viewport_width: i32) -> (f64, f64) {
        let vis_w = self.visible_width(viewport_width);
        let mut min_scroll = 0.0_f64;
        let mut max_scroll =
            (self.total_width_for_row(row_idx, viewport_width) - vis_w).max(0) as f64;
        let row = &self.rows[row_idx];
        let mut active = row
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| self.is_column_active(column));
        if let Some((first_idx, first)) = active.next() {
            let (last_idx, last) = active.next_back().unwrap_or((first_idx, first));
            let first_width = self.effective_column_width(row_idx, first, viewport_width);
            let first_center = first_width / 2;
            let last_x = self.column_x_for_row(row_idx, last_idx, viewport_width);
            let last_center = last_x
                .saturating_add(self.effective_column_width(row_idx, last, viewport_width) / 2);
            min_scroll = min_scroll.min(first_center.saturating_sub(vis_w / 2) as f64);
            max_scroll = max_scroll.max(last_center.saturating_sub(vis_w / 2) as f64);
        }
        (min_scroll, max_scroll)
    }

    fn edge_alignment_scroll_bounds_for_row(
        &self,
        row_idx: usize,
        viewport_width: i32,
    ) -> (f64, f64) {
        let vis_w = self.visible_width(viewport_width);
        let (mut min_scroll, mut max_scroll) =
            self.past_edge_scroll_bounds_for_row(row_idx, viewport_width);
        let mut active = self.rows[row_idx]
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| self.is_column_active(column));
        if let Some((first_idx, first)) = active.next() {
            let (last_idx, _) = active.next_back().unwrap_or((first_idx, first));
            min_scroll = min_scroll.min(
                self.effective_column_width(row_idx, first, viewport_width)
                    .saturating_sub(vis_w) as f64,
            );
            max_scroll =
                max_scroll.max(self.column_x_for_row(row_idx, last_idx, viewport_width) as f64);
        }
        (min_scroll, max_scroll)
    }

    /// Switch column centering off and slide automatically centered rows to their new positions.
    pub fn reconcile_leaving_column_centering(&mut self, viewport_width: i32) {
        let centered_rows = self.begin_leaving_column_centering(viewport_width);
        self.finish_leaving_column_centering(viewport_width, centered_rows);
    }

    /// Capture automatically centered rows before a geometry change, then switch centering off.
    pub fn begin_leaving_column_centering(&mut self, viewport_width: i32) -> Vec<(usize, f64)> {
        let centered_rows = (0..self.rows.len())
            .filter(|&row_idx| {
                self.automatic_center_offset_for_row(row_idx, viewport_width)
                    .is_some()
                    && (self.center_columns != CenterColumns::Fit
                        || self.fit_release_for_row(row_idx, viewport_width).is_none())
            })
            .map(|row_idx| (row_idx, self.effective_scroll_offset_for_row(row_idx)))
            .collect();
        self.set_center_columns(CenterColumns::Off);
        centered_rows
    }

    /// Compute Off landings in the current geometry, then animate from the captured offsets.
    pub fn finish_leaving_column_centering(
        &mut self,
        viewport_width: i32,
        mut centered_rows: Vec<(usize, f64)>,
    ) {
        // A config reload can merge trailing rows into the last surviving row.
        centered_rows.retain(|&(row_idx, _)| row_idx < self.rows.len());
        for &(row_idx, _) in &centered_rows {
            let row = &mut self.rows[row_idx];
            row.active_animation = None;
            row.scroll_offset = 0.0;
            self.ensure_focused_visible_for_row(row_idx, viewport_width);
        }
        // Repair the landing positions before animating from offsets that Off may not allow.
        self.reconcile_scroll_bounds(viewport_width);
        if !self.reduce_motion {
            for (row_idx, start) in centered_rows {
                let target = std::mem::replace(&mut self.rows[row_idx].scroll_offset, start);
                self.animate_scroll_to_for_row(row_idx, target, None, None);
            }
        }
    }

    /// Repair bounds without revealing focus across all rows.
    pub fn reconcile_scroll_bounds(&mut self, viewport_width: i32) {
        let vis_w = self.visible_width(viewport_width);
        for row_idx in 0..self.rows.len() {
            let current = self.effective_scroll_offset_for_row(row_idx);
            let target = self.rows[row_idx]
                .active_animation
                .as_ref()
                .map_or(current, |anim| anim.target());
            let matched_column =
                if self.center_past_edges {
                    self.rows[row_idx]
                        .edge_alignment
                        .as_ref()
                        .and_then(|intent| {
                            self.rows[row_idx].columns.iter().enumerate().find_map(
                                |(idx, column)| {
                                    if !self.is_column_active(column)
                                        || !intent
                                            .windows
                                            .iter()
                                            .any(|id| column.windows().contains(id))
                                    {
                                        return None;
                                    }
                                    let x = self.column_x_for_row(row_idx, idx, viewport_width);
                                    let edge = match intent.edge {
                                        crate::row::FitEdge::Left => x,
                                        crate::row::FitEdge::Right => x
                                            .saturating_add(self.effective_column_width(
                                                row_idx,
                                                column,
                                                viewport_width,
                                            ))
                                            .saturating_sub(vis_w),
                                    };
                                    (target == edge as f64).then_some(idx)
                                },
                            )
                        })
                } else {
                    None
                };
            let authorized = matched_column.is_some();
            if let Some(idx) = matched_column {
                let windows = self.rows[row_idx].columns[idx].windows().to_vec();
                self.rows[row_idx].edge_alignment.as_mut().unwrap().windows = windows;
            } else {
                self.rows[row_idx].edge_alignment = None;
            }
            let (min_scroll, max_scroll) = if self.center_past_edges {
                let (mut min_scroll, mut max_scroll) =
                    self.past_edge_scroll_bounds_for_row(row_idx, viewport_width);
                if authorized {
                    min_scroll = min_scroll.min(target);
                    max_scroll = max_scroll.max(target);
                }
                (min_scroll, max_scroll)
            } else {
                (
                    0.0,
                    (self.total_width_for_row(row_idx, viewport_width) - vis_w).max(0) as f64,
                )
            };
            let (min_scroll, max_scroll) =
                self.scroll_bounds_for_row(row_idx, viewport_width, min_scroll, max_scroll);
            let bounds = min_scroll..=max_scroll;
            if bounds.contains(&target)
                && (bounds.contains(&current)
                    || authorized
                    || ((self.center_columns != CenterColumns::Off
                        || self.rows.len() > 1
                        || self.single_column_full_width)
                        && self.fullscreen_window.is_none()
                        && self.rows[row_idx].active_animation.is_some()))
            {
                continue;
            }
            let row = &mut self.rows[row_idx];
            if let Some(anim) = row.active_animation.take() {
                row.scroll_offset = anim.current_offset();
            }
            row.scroll_offset = row.scroll_offset.clamp(min_scroll, max_scroll);
        }
    }

    // ========================================================================
    // Animation Methods
    // ========================================================================

    /// Check if a scroll animation is currently active on any row.
    pub fn is_animating(&self) -> bool {
        self.rows.iter().any(|r| r.is_animating())
    }

    /// True when at least one row is animating scroll and every animating row
    /// is still at `elapsed_ms == 0` with a positive duration.
    pub fn has_only_fresh_scroll_animations(&self) -> bool {
        self.is_animating()
            && self
                .rows
                .iter()
                .filter(|r| r.is_animating())
                .all(|r| r.has_fresh_scroll_animation())
    }

    /// Check if a scroll animation is active on a specific row.
    pub fn is_animating_for_row(&self, row_idx: usize) -> bool {
        self.rows.get(row_idx).is_some_and(|r| r.is_animating())
    }

    /// Get current effective scroll offset for the focused row.
    pub fn effective_scroll_offset(&self) -> f64 {
        self.effective_scroll_offset_for_row(self.focused_row)
    }

    /// Get current effective scroll offset for a specific row.
    pub fn effective_scroll_offset_for_row(&self, row_idx: usize) -> f64 {
        self.rows
            .get(row_idx)
            .map(|r| {
                r.active_animation
                    .as_ref()
                    .map_or(r.scroll_offset, |anim| anim.current_offset())
            })
            .unwrap_or(0.0)
    }

    /// Start an animated scroll to a target offset on the focused row.
    pub fn start_scroll_animation(
        &mut self,
        target: f64,
        viewport_width: i32,
        duration_ms: Option<u64>,
        easing: Option<Easing>,
    ) {
        let fr = self.focused_row;
        self.start_scroll_animation_for_row(fr, target, viewport_width, duration_ms, easing);
    }

    /// Start an animated scroll to a target offset on a specific row.
    pub fn start_scroll_animation_for_row(
        &mut self,
        row_idx: usize,
        target: f64,
        viewport_width: i32,
        duration_ms: Option<u64>,
        easing: Option<Easing>,
    ) {
        let vis_w = self.visible_width(viewport_width);
        let max_scroll = (self.total_width_for_row(row_idx, viewport_width) - vis_w).max(0);
        let clamped_target = self.clamp_scroll_offset_for_row(
            row_idx,
            target,
            viewport_width,
            0.0,
            max_scroll as f64,
        );
        self.animate_scroll_to_for_row(row_idx, clamped_target, duration_ms, easing);
    }

    pub fn animate_scroll_to(
        &mut self,
        target: f64,
        duration_ms: Option<u64>,
        easing: Option<Easing>,
    ) {
        let fr = self.focused_row;
        self.animate_scroll_to_for_row(fr, target, duration_ms, easing);
    }

    pub fn animate_scroll_to_for_row(
        &mut self,
        row_idx: usize,
        target: f64,
        duration_ms: Option<u64>,
        easing: Option<Easing>,
    ) {
        let start = self.effective_scroll_offset_for_row(row_idx);
        let Some(row) = self.rows.get_mut(row_idx) else {
            return;
        };

        let current_target = row
            .active_animation
            .as_ref()
            .map_or(row.scroll_offset, |anim| anim.target());
        if (current_target - target).abs() >= 0.5 {
            row.edge_alignment = None;
        }
        if (start - target).abs() < 0.5 {
            row.scroll_offset = target;
            row.active_animation = None;
            return;
        }

        let duration = duration_ms.unwrap_or(self.scroll_duration_ms);
        let ease = easing.unwrap_or(self.scroll_easing);

        row.active_animation = Some(ScrollAnimation::new(start, target, duration, ease));
    }

    /// Advance active animations across all rows by delta time in ms.
    /// Returns true if any animation is still active.
    pub fn tick_animation(&mut self, delta_ms: u64) -> bool {
        let mut still_running = false;
        for row in &mut self.rows {
            if let Some(anim) = &mut row.active_animation {
                if anim.tick(delta_ms) {
                    still_running = true;
                } else {
                    row.scroll_offset = anim.target();
                    row.active_animation = None;
                }
            }
        }
        still_running
    }

    /// Stop animations on all rows and snap to targets.
    pub fn stop_animation(&mut self) {
        for row in &mut self.rows {
            if let Some(anim) = row.active_animation.take() {
                row.scroll_offset = anim.target();
            }
        }
    }

    /// Cancel animations on all rows and stay at current positions.
    pub fn cancel_animation(&mut self) {
        for row in &mut self.rows {
            if let Some(anim) = row.active_animation.take() {
                row.scroll_offset = anim.current_offset();
            }
        }
    }

    /// Ensure the focused column is visible with animation on the focused row.
    pub fn ensure_focused_visible_animated(&mut self, viewport_width: i32) {
        if self.reduce_motion {
            self.stop_animation();
            self.ensure_focused_visible(viewport_width);
            return;
        }
        let fr = self.focused_row;
        let Some(row) = self.rows.get(fr) else {
            return;
        };
        if row.columns.is_empty() {
            return;
        }

        let Some((col_x, col_width)) = self.focused_column_bounds(viewport_width) else {
            return;
        };

        let vis_w = self.visible_width(viewport_width);
        let target_offset = if self.should_center(col_width, vis_w) {
            let col_center = col_x.saturating_add(col_width / 2);
            (col_center.saturating_sub(vis_w / 2)) as f64
        } else {
            let current = self.rows[fr]
                .active_animation
                .as_ref()
                .map_or(self.rows[fr].scroll_offset, |anim| anim.target());
            let scroll_left = current.round() as i32;
            let scroll_right = scroll_left.saturating_add(vis_w);
            let col_right = col_x.saturating_add(col_width);

            if col_x < scroll_left {
                col_x as f64
            } else if col_right > scroll_right {
                col_right.saturating_sub(vis_w) as f64
            } else {
                let max_scroll =
                    (self.total_width_for_row(fr, viewport_width) - vis_w).max(0) as f64;
                if current < -0.5 && !self.center_past_edges {
                    0.0
                } else if current > max_scroll + 0.5 {
                    max_scroll
                } else if self.center_columns != CenterColumns::Off {
                    current
                } else {
                    return;
                }
            }
        };

        let max_scroll = (self.total_width_for_row(fr, viewport_width) - vis_w).max(0) as f64;
        let min_scroll = if self.center_past_edges {
            f64::NEG_INFINITY
        } else {
            0.0
        };
        let target = self.clamp_scroll_offset_for_row(
            fr,
            target_offset,
            viewport_width,
            min_scroll,
            max_scroll,
        );
        self.animate_scroll_to_for_row(fr, target, None, None);
    }

    /// Center the focused column in the viewport with animation.
    pub fn center_focused_column_animated(&mut self, viewport_width: i32) {
        self.align_focused_column_animated(ColumnAlignment::Center, viewport_width);
    }

    /// Align the focused column with animation, exposing the named edge when oversized.
    pub fn align_focused_column_animated(
        &mut self,
        alignment: ColumnAlignment,
        viewport_width: i32,
    ) {
        let fr = self.focused_row;
        let Some(row) = self.rows.get(fr) else {
            return;
        };
        if row.columns.is_empty() {
            return;
        }

        let Some((col_x, col_width)) = self.focused_column_bounds(viewport_width) else {
            return;
        };

        let intent = if self.center_past_edges {
            match alignment {
                ColumnAlignment::Left | ColumnAlignment::Right => Some(crate::row::EdgeAlignment {
                    windows: row.columns[row.focused_column].windows().to_vec(),
                    edge: if alignment == ColumnAlignment::Left {
                        crate::row::FitEdge::Left
                    } else {
                        crate::row::FitEdge::Right
                    },
                }),
                ColumnAlignment::Center => None,
            }
        } else {
            None
        };
        self.rows[fr].edge_alignment = None;
        let vis_w = self.visible_width(viewport_width);
        let mut fit_target = None;
        if self.center_columns == CenterColumns::Fit {
            if alignment == ColumnAlignment::Center {
                *self.rows[fr].fit_release.borrow_mut() = None;
            } else if self.fullscreen_window.is_none()
                && self.total_width_for_row(fr, viewport_width) <= vis_w
            {
                let edge = if alignment == ColumnAlignment::Left {
                    crate::row::FitEdge::Left
                } else {
                    crate::row::FitEdge::Right
                };
                let signature = self.fit_signature(fr, viewport_width, edge);
                if !signature.columns.is_empty() {
                    *self.rows[fr].fit_release.borrow_mut() = Some(signature);
                    fit_target = Some(self.scroll_bounds_for_row(fr, viewport_width, 0.0, 0.0).0);
                }
            }
        }
        let raw_target = match alignment {
            ColumnAlignment::Left => col_x,
            ColumnAlignment::Center => col_x.saturating_add(col_width / 2) - vis_w / 2,
            ColumnAlignment::Right => col_x.saturating_add(col_width).saturating_sub(vis_w),
        };
        let (min_scroll, max_scroll) =
            if self.center_past_edges && alignment != ColumnAlignment::Center {
                self.edge_alignment_scroll_bounds_for_row(fr, viewport_width)
            } else {
                (f64::NEG_INFINITY, f64::INFINITY)
            };
        let target = self.clamp_scroll_offset(
            fit_target.unwrap_or(raw_target as f64),
            viewport_width,
            min_scroll,
            max_scroll,
        );

        if self.center_past_edges {
            if self.reduce_motion {
                self.stop_animation();
                self.rows[fr].scroll_offset = target;
            } else {
                self.animate_scroll_to_for_row(fr, target, None, None);
            }
        } else {
            if self.reduce_motion {
                self.stop_animation();
                let max_scroll = (self.total_width_for_row(fr, viewport_width) - vis_w).max(0);
                self.rows[fr].scroll_offset = self.clamp_scroll_offset_for_row(
                    fr,
                    target,
                    viewport_width,
                    0.0,
                    max_scroll as f64,
                );
                return;
            }
            self.start_scroll_animation_for_row(fr, target, viewport_width, None, None);
        }
        self.rows[fr].edge_alignment = intent;
    }
}
