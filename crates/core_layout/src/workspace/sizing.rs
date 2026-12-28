use crate::*;

use crate::workspace::Workspace;

/// Direction and wrapping behavior for preset cycling.
pub enum PresetCycle {
    Up,
    Down,
    Wrap,
}

fn sorted_finite_presets(presets: &[f64]) -> Vec<f64> {
    let mut sorted: Vec<_> = presets
        .iter()
        .copied()
        .filter(|preset| preset.is_finite())
        .collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    sorted
}

fn cycle_preset(presets: &[f64], current: f64, cycle: PresetCycle) -> Option<f64> {
    let sorted = sorted_finite_presets(presets);
    const TOLERANCE: f64 = 0.005;
    let target = match cycle {
        PresetCycle::Down => sorted
            .iter()
            .rev()
            .find(|&&p| p < current - TOLERANCE)
            .copied(),
        PresetCycle::Up | PresetCycle::Wrap => {
            sorted.iter().find(|&&p| p > current + TOLERANCE).copied()
        }
    };
    target.or_else(|| match cycle {
        PresetCycle::Wrap => sorted.first().copied(),
        _ => None,
    })
}

impl Workspace {
    /// Preserve the width policy when a tiled window is moved to a new column.
    pub fn manual_width_for_window(&self, window: WindowId) -> bool {
        self.find_window_location_rc(window)
            .is_some_and(|(row, column, _)| self.rows[row].columns[column].manual_width)
    }

    pub fn set_manual_width_for_window(&mut self, window: WindowId, manual: bool) {
        if let Some((row, column, _)) = self.find_window_location_rc(window) {
            self.rows[row].columns[column].manual_width = manual;
        }
    }
    /// Cycle a floating dimension through the same presets as tiled windows.
    pub fn cycle_floating_size(
        &mut self,
        window_id: WindowId,
        area: Rect,
        presets: &[f64],
        horizontal: bool,
        cycle: PresetCycle,
    ) {
        let Some(window) = self
            .floating_windows
            .iter()
            .find(|window| window.id == window_id)
        else {
            return;
        };
        let (current, base) = if horizontal {
            (window.rect.width, area.width)
        } else {
            (window.rect.height, area.height)
        };
        if base <= 0 {
            return;
        }
        if let Some(fraction) = cycle_preset(presets, current as f64 / base as f64, cycle) {
            self.set_floating_size(
                window_id,
                (base as f64 * fraction).floor() as i32,
                horizontal,
                area,
            );
        } else {
            self.move_floating(window_id, 0, 0, area);
        }
    }

    /// Records a placement minimum width in layout pixels, excluding invisible border insets.
    pub fn set_window_min_width(&mut self, window_id: WindowId, min_width: i32) {
        self.window_min_widths.insert(window_id, min_width);
    }

    /// Remove a minimum-width constraint.
    pub fn clear_window_min_width(&mut self, window_id: WindowId) {
        self.window_min_widths.remove(&window_id);
    }

    /// Clear all minimum-width constraints.
    pub fn clear_all_min_widths(&mut self) {
        self.window_min_widths.clear();
    }

    /// Get the effective minimum width for a column.
    pub(crate) fn column_effective_min_width(&self, column: &Column) -> i32 {
        column
            .windows()
            .iter()
            .filter(|wid| !self.minimized_windows.contains(wid))
            .filter_map(|wid| self.window_min_widths.get(wid))
            .copied()
            .max()
            .unwrap_or(0)
    }

    fn is_manual_marker_column(&self, column: &Column) -> bool {
        column
            .windows()
            .iter()
            .any(|window| *window != PREVIEW_WINDOW_ID && !self.minimized_windows.contains(window))
    }

    pub(crate) fn single_column_manual_for_row(&self, row_idx: usize) -> bool {
        let Some(row) = self.rows.get(row_idx) else {
            return false;
        };
        let mut marker = row.single_column_manual.borrow_mut();
        let Some(previous) = marker.as_ref() else {
            return false;
        };
        let mut active = row
            .columns
            .iter()
            .filter(|column| self.is_manual_marker_column(column));
        let Some(column) = active.next() else {
            *marker = None;
            return false;
        };
        if active.next().is_some()
            || !previous
                .iter()
                .any(|window| column.windows().contains(window))
        {
            *marker = None;
            return false;
        }
        *marker = Some(
            column
                .windows()
                .iter()
                .copied()
                .filter(|window| *window != PREVIEW_WINDOW_ID)
                .collect(),
        );
        true
    }

    pub(crate) fn mark_single_column_manual(&mut self, row_idx: usize, col_idx: usize) {
        if !self.single_column_full_width {
            return;
        }
        let Some(row) = self.rows.get(row_idx) else {
            return;
        };
        let mut active = row
            .columns
            .iter()
            .enumerate()
            .filter(|(_, column)| self.is_manual_marker_column(column));
        let Some((index, column)) = active.next() else {
            return;
        };
        if index == col_idx && active.next().is_none() {
            *row.single_column_manual.borrow_mut() = Some(
                column
                    .windows()
                    .iter()
                    .copied()
                    .filter(|window| *window != PREVIEW_WINDOW_ID)
                    .collect(),
            );
        }
    }

    pub fn single_column_is_manual(&self, row_idx: usize, col_idx: usize) -> bool {
        self.single_column_manual_for_row(row_idx)
            && self
                .rows
                .get(row_idx)
                .and_then(|row| row.columns.get(col_idx))
                .is_some_and(|column| self.is_column_active(column))
    }

    pub fn restore_single_column_manual(&mut self, row_idx: usize, col_idx: usize) {
        self.mark_single_column_manual(row_idx, col_idx);
    }

    fn single_column_fills(&self, row_idx: usize, column: &Column) -> bool {
        let manual = self.single_column_manual_for_row(row_idx);
        if !self.single_column_full_width || manual {
            return false;
        }
        let Some(row) = self.rows.get(row_idx) else {
            return false;
        };
        if row
            .maximized_column
            .as_ref()
            .is_some_and(|state| column.contains(state.sentinel_window))
        {
            return false;
        }
        let mut active = row
            .columns
            .iter()
            .filter(|candidate| self.is_column_active(candidate));
        self.is_column_active(column) && active.next().is_some() && active.next().is_none()
    }

    /// Native minima affect strip geometry, never the requested/persisted width.
    pub fn effective_column_width(
        &self,
        row_idx: usize,
        column: &Column,
        viewport_width: i32,
    ) -> i32 {
        let width = if self.single_column_fills(row_idx, column) {
            self.visible_width(viewport_width)
        } else {
            column.width
        };
        width.max(self.column_effective_min_width(column))
    }

    // ========================================================================
    // Minimum Height Methods
    // ========================================================================

    /// Record that a window enforces a minimum height (in layout pixels).
    pub fn set_window_min_height(&mut self, window_id: WindowId, min_height: i32) {
        self.window_min_heights.insert(window_id, min_height);
    }

    /// Remove a minimum-height constraint.
    pub fn clear_window_min_height(&mut self, window_id: WindowId) {
        self.window_min_heights.remove(&window_id);
    }

    /// Clear all minimum-height constraints.
    pub fn clear_all_min_heights(&mut self) {
        self.window_min_heights.clear();
    }

    /// Get the recorded minimum height for a window, if any.
    pub fn window_min_height(&self, window_id: WindowId) -> Option<i32> {
        self.window_min_heights.get(&window_id).copied()
    }

    /// Take and clear the set of windows whose min-size constraints should be cleared.
    pub fn take_pending_min_size_clears(&mut self) -> std::collections::HashSet<WindowId> {
        std::mem::take(&mut self.pending_min_size_clears)
    }

    /// Clear cached min-sizes for the given windows.
    pub fn clear_min_sizes_for(&mut self, windows: &std::collections::HashSet<WindowId>) {
        for wid in windows {
            self.window_min_widths.remove(wid);
            self.window_min_heights.remove(wid);
        }
    }

    // ========================================================================
    // Column Width Sizing Methods
    // ========================================================================

    /// Set a column's width in the focused row directly, clamping to minimum width.
    pub fn set_column_width(&mut self, column_index: usize, width: i32) -> Result<(), LayoutError> {
        let fr = self.focused_row;
        self.restore_maximized_column_in_row(fr, Some(column_index));
        if column_index >= self.rows[fr].columns.len() {
            return Err(LayoutError::ColumnOutOfBounds(
                column_index,
                self.rows[fr].columns.len().saturating_sub(1),
            ));
        }
        self.mark_single_column_manual(fr, column_index);
        let row = &mut self.rows[fr];
        row.columns[column_index].set_width(width);
        row.columns[column_index].manual_width = true;
        for wid in row.columns[column_index].windows() {
            self.window_min_widths.remove(wid);
            self.window_min_heights.remove(wid);
        }
        Ok(())
    }

    /// Drain the pending_min_size_clears queue and remove corresponding entries
    /// from window_min_widths / window_min_heights.
    pub fn commit_pending_min_size_clears(&mut self) -> bool {
        if self.pending_min_size_clears.is_empty() {
            return false;
        }
        for wid in self.pending_min_size_clears.drain() {
            self.window_min_widths.remove(&wid);
            self.window_min_heights.remove(&wid);
        }
        true
    }

    fn focused_column_is_maximized(&self) -> bool {
        let row = &self.rows[self.focused_row];
        row.maximized_column.as_ref().is_some_and(|state| {
            row.columns
                .get(row.focused_column)
                .is_some_and(|column| column.contains(state.sentinel_window))
        })
    }

    pub(super) fn restore_maximized_column_in_row(
        &mut self,
        row_idx: usize,
        except_column: Option<usize>,
    ) -> bool {
        let row = &mut self.rows[row_idx];
        if let Some(state) = row.maximized_column.take() {
            if let Some((index, column)) = row
                .columns
                .iter_mut()
                .enumerate()
                .find(|(_, column)| column.contains(state.sentinel_window))
            {
                if Some(index) != except_column {
                    let prev_width = column.width();
                    column.set_width(state.original_width);
                    column.width_fraction_cache = state.width_fraction_cache;
                    return column.width() != prev_width;
                }
            }
        }
        false
    }

    /// Maximize the focused column unconditionally (restoring any other
    /// maximized column first). Unlike the toggle, this never un-maximizes
    /// the focused column; used by per-app open rules.
    pub fn maximize_focused_column(&mut self, viewport_width: i32) {
        if self.focused_column_is_maximized() {
            self.toggle_maximize_column(viewport_width);
        }
        self.toggle_maximize_column(viewport_width);
    }

    /// Toggle maximizing the focused column to fill the viewport width.
    pub fn toggle_maximize_column(&mut self, viewport_width: i32) -> bool {
        if let Some(fs_wid) = self.fullscreen_window.take() {
            self.window_min_widths.remove(&fs_wid);
            self.window_min_heights.remove(&fs_wid);
        }

        let fr = self.focused_row;
        let vis_w = self.visible_width(viewport_width);

        let focused_was_maximized = self.focused_column_is_maximized();
        self.restore_maximized_column_in_row(fr, None);
        if focused_was_maximized {
            return false;
        }

        let row = &mut self.rows[fr];
        if let Some(column) = row.columns.get(row.focused_column) {
            let original_width = column.width;
            let sentinel_window = match column.windows().first() {
                Some(&wid) => wid,
                None => return false,
            };
            let width_fraction_cache = column.width_fraction_cache.clone();
            if let Some(column) = row.columns.get_mut(row.focused_column) {
                column.set_width(vis_w);
            }
            row.maximized_column = Some(super::MaximizedColumnState {
                original_width,
                width_fraction_cache,
                sentinel_window,
            });
            return true;
        }

        false
    }

    /// Set the focused column's width as a fraction of usable viewport width.
    pub fn set_focused_column_width_fraction(
        &mut self,
        fraction: f64,
        viewport_width: i32,
    ) -> bool {
        let fr = self.focused_row;
        let foc = self.rows[fr].focused_column;
        let restored = self.restore_maximized_column_in_row(fr, Some(foc));
        let fraction = fraction.clamp(0.1, 1.0);
        let new_width = self.column_width_for_fraction(fraction, viewport_width);

        let Some(column) = self.rows[fr].columns.get(foc) else {
            return restored;
        };
        let prev_width = column.width();
        let prev_effective = self.effective_column_width(fr, column, viewport_width);
        self.mark_single_column_manual(fr, foc);
        let column = &mut self.rows[fr].columns[foc];
        column.set_width(new_width);
        column.manual_width = true;
        let column = &self.rows[fr].columns[foc];
        restored
            || column.width() != prev_width
            || self.effective_column_width(fr, column, viewport_width) != prev_effective
    }

    /// Resize active columns when a row's composition or viewport changes.
    /// A manually resized active column preserves its row until explicitly reset.
    pub fn auto_size_columns(&mut self, viewport_width: i32, widths: Option<[f64; 3]>) -> bool {
        self.auto_size_columns_for_row(viewport_width, widths, None, None)
    }

    /// Resize active columns across all rows except `skip_row`.
    pub fn auto_size_columns_except_row(
        &mut self,
        viewport_width: i32,
        widths: [f64; 3],
        skip_row: usize,
    ) -> bool {
        self.auto_size_columns_for_row(viewport_width, Some(widths), None, Some(skip_row))
    }

    fn auto_size_columns_for_row(
        &mut self,
        viewport_width: i32,
        widths: Option<[f64; 3]>,
        only_row: Option<usize>,
        skip_row: Option<usize>,
    ) -> bool {
        let mut changed = false;
        for row_index in 0..self.rows.len() {
            if only_row.is_some_and(|row| row != row_index) || skip_row == Some(row_index) {
                continue;
            }
            let Some(widths) = widths else {
                self.rows[row_index].auto_width_signature = None;
                continue;
            };
            if self.rows[row_index].maximized_column.is_some() {
                continue;
            }
            let active: Vec<bool> = self.rows[row_index]
                .columns
                .iter()
                .map(|column| self.is_manual_marker_column(column))
                .collect();
            let identities: Vec<Vec<WindowId>> = self.rows[row_index]
                .columns
                .iter()
                .zip(&active)
                .filter(|(_, active)| **active)
                .map(|(column, _)| {
                    // Reordering a stack does not change its membership or width policy.
                    // Preview placeholders are transient and must not rewrite stored widths.
                    let mut windows: Vec<WindowId> = column
                        .windows()
                        .iter()
                        .copied()
                        .filter(|&window| window != PREVIEW_WINDOW_ID)
                        .collect();
                    windows.sort_unstable();
                    windows
                })
                .collect();
            let count = identities.len().min(3) as i32;
            let signature = (
                identities,
                viewport_width,
                self.gap,
                self.outer_gap_left,
                self.outer_gap_right,
                widths.map(f64::to_bits),
            );
            if self.rows[row_index].auto_width_signature.as_ref() == Some(&signature) {
                continue;
            }
            self.rows[row_index].auto_width_signature = Some(signature);
            if count == 0 || (self.single_column_full_width && count == 1) {
                continue;
            }
            // Preserve the entire user-arranged strip while any active column
            // has a manual width. New columns keep their configured default.
            if self.rows[row_index]
                .columns
                .iter()
                .zip(&active)
                .any(|(column, active)| *active && column.manual_width)
            {
                continue;
            }
            let available = viewport_width
                .saturating_sub(self.outer_gap_left.max(0))
                .saturating_sub(self.outer_gap_right.max(0));
            let fraction = widths[(count - 1) as usize];
            let fraction = if fraction.is_finite() {
                fraction.clamp(0.05, 1.0)
            } else {
                1.0 / f64::from(count)
            };
            let width = (((available + self.gap.max(0)) as f64 * fraction).floor() as i32
                - self.gap.max(0))
            .max(MIN_COLUMN_WIDTH);
            let mut row_changed = false;
            for (column, active) in self.rows[row_index].columns.iter_mut().zip(active) {
                if active && !column.manual_width && column.width() != width {
                    column.set_width(width);
                    row_changed = true;
                }
            }
            if row_changed {
                // A scroll target computed for the previous widths is no longer valid.
                if let Some(animation) = self.rows[row_index].active_animation.take() {
                    self.rows[row_index].scroll_offset = animation.current_offset();
                }
                self.ensure_focused_visible_for_row(row_index, viewport_width);
                changed = true;
            }
        }
        changed
    }

    fn clear_row_min_sizes(&mut self, row_idx: usize) {
        for col in &self.rows[row_idx].columns {
            for wid in col.windows() {
                self.window_min_widths.remove(wid);
                self.window_min_heights.remove(wid);
            }
        }
    }

    /// Return every column in the focused row to the automatic width policy.
    pub fn reset_automatic_column_widths(&mut self, viewport_width: i32, widths: [f64; 3]) {
        let fr = self.focused_row;
        self.clear_row_min_sizes(fr);
        let row = &mut self.rows[fr];
        row.maximized_column = None;
        let cleared_fill_pause = row.single_column_manual.get_mut().take().is_some();
        for column in &mut row.columns {
            column.manual_width = false;
        }
        row.auto_width_signature = None;
        let changed = self.auto_size_columns_for_row(viewport_width, Some(widths), Some(fr), None);
        if cleared_fill_pause && !changed && self.single_column_full_width {
            if let Some(animation) = self.rows[fr].active_animation.take() {
                self.rows[fr].scroll_offset = animation.current_offset();
            }
            self.ensure_focused_visible_for_row(fr, viewport_width);
        }
    }

    /// Equalize all column widths in the focused row to share the viewport equally.
    pub fn equalize_column_widths(&mut self, viewport_width: i32) {
        let fr = self.focused_row;
        self.rows[fr].maximized_column = None;
        if self.rows[fr].columns.is_empty() {
            return;
        }
        self.clear_row_min_sizes(fr);

        let active_flags: Vec<bool> = self.rows[fr]
            .columns
            .iter()
            .map(|c| self.is_column_active(c))
            .collect();
        let active_count = active_flags.iter().filter(|&&a| a).count() as i64;
        if active_count == 0 {
            return;
        }
        if active_count == 1 {
            self.mark_single_column_manual(
                fr,
                active_flags.iter().position(|&active| active).unwrap(),
            );
        }

        let outer_left = i64::from(self.outer_gap_left.max(0));
        let outer_right = i64::from(self.outer_gap_right.max(0));
        let gap = i64::from(self.gap.max(0));
        let total_gaps = gap
            .saturating_mul(active_count - 1)
            .saturating_add(outer_left)
            .saturating_add(outer_right);
        let per_column = (i64::from(viewport_width).saturating_sub(total_gaps) / active_count)
            .clamp(i64::from(MIN_COLUMN_WIDTH), i64::from(i32::MAX))
            as i32;

        for (col, &is_active) in self.rows[fr].columns.iter_mut().zip(active_flags.iter()) {
            if is_active {
                col.set_width(per_column);
            }
        }
        self.rows[fr].active_animation = None;
        let vis_w = self.visible_width(viewport_width);
        let max_scroll = (self.total_width_for_row(fr, viewport_width) - vis_w).max(0);
        self.rows[fr].scroll_offset = self.clamp_scroll_offset_for_row(
            fr,
            self.rows[fr].scroll_offset,
            viewport_width,
            0.0,
            max_scroll as f64,
        );
    }

    /// Rescale all column widths after viewport or gap values change.
    pub fn rescale_column_widths(
        &mut self,
        old_gap: i32,
        old_outer_left: i32,
        old_outer_right: i32,
        old_viewport_width: i32,
        new_viewport_width: i32,
    ) -> bool {
        let old_gap_c = old_gap.max(0);
        let old_base = old_viewport_width
            .saturating_sub(old_outer_left.max(0))
            .saturating_sub(old_outer_right.max(0))
            .saturating_add(old_gap_c)
            .max(1);
        let new_base = self.width_base(new_viewport_width);
        let new_gap = self.gap.max(0);

        if old_base == new_base && old_gap_c == new_gap {
            return false;
        }

        self.cancel_animation();

        for row in &mut self.rows {
            for col in &mut row.columns {
                let width = Self::rescaled_width(
                    col.width,
                    &mut col.width_fraction_cache,
                    old_gap_c,
                    old_base,
                    new_gap,
                    new_base,
                );
                col.set_width(width);
            }
            if let Some(state) = &mut row.maximized_column {
                state.original_width = Self::rescaled_width(
                    state.original_width,
                    &mut state.width_fraction_cache,
                    old_gap_c,
                    old_base,
                    new_gap,
                    new_base,
                );
            }
        }

        let vis_w = self.visible_width(new_viewport_width);
        for row_idx in 0..self.rows.len() {
            let max_scroll =
                (self.total_width_for_row(row_idx, new_viewport_width) - vis_w).max(0) as f64;
            let min_scroll = if self.center_past_edges {
                f64::NEG_INFINITY
            } else {
                0.0
            };
            self.rows[row_idx].scroll_offset = self.clamp_scroll_offset_for_row(
                row_idx,
                self.rows[row_idx].scroll_offset,
                new_viewport_width,
                min_scroll,
                max_scroll,
            );
        }

        true
    }

    fn rescaled_width(
        width: i32,
        cache: &mut Option<crate::column::WidthFractionCache>,
        old_gap: i32,
        old_base: i32,
        new_gap: i32,
        new_base: i32,
    ) -> i32 {
        let fraction = match cache.as_ref() {
            Some(cached)
                if cached.width == width && cached.base == old_base && cached.gap == old_gap =>
            {
                cached.fraction
            }
            _ => width.saturating_add(old_gap) as f64 / old_base as f64,
        };
        let width = (new_base as f64 * fraction - new_gap as f64)
            .round()
            .clamp(MIN_COLUMN_WIDTH as f64, i32::MAX as f64) as i32;
        *cache = Some(crate::column::WidthFractionCache {
            fraction,
            width,
            base: new_base,
            gap: new_gap,
        });
        width
    }

    // ========================================================================
    // Width Preset Cycling
    // ========================================================================

    fn width_base(&self, viewport_width: i32) -> i32 {
        let outer_left = self.outer_gap_left.max(0);
        let outer_right = self.outer_gap_right.max(0);
        let gap = self.gap.max(0);
        viewport_width
            .saturating_sub(outer_left)
            .saturating_sub(outer_right)
            .saturating_add(gap)
            .max(0)
    }

    /// Convert a width fraction using this workspace's gaps, before column minimums.
    pub fn column_width_for_fraction(&self, fraction: f64, viewport_width: i32) -> i32 {
        let base = self.width_base(viewport_width);
        (base as f64 * fraction - self.gap.max(0) as f64).floor() as i32
    }

    /// Cycle the focused column width through presets, wrapping to the smallest.
    pub fn cycle_width(&mut self, presets: &[f64], viewport_width: i32) -> bool {
        self.cycle_width_impl(presets, viewport_width, PresetCycle::Wrap)
    }

    /// Cycle the focused column width up through the given presets.
    pub fn cycle_width_up(&mut self, presets: &[f64], viewport_width: i32) -> bool {
        self.cycle_width_impl(presets, viewport_width, PresetCycle::Up)
    }

    pub fn cycle_width_down(&mut self, presets: &[f64], viewport_width: i32) -> bool {
        self.cycle_width_impl(presets, viewport_width, PresetCycle::Down)
    }

    fn cycle_width_impl(
        &mut self,
        presets: &[f64],
        viewport_width: i32,
        cycle: PresetCycle,
    ) -> bool {
        let fr = self.focused_row;
        let foc = self.rows[fr].focused_column;
        let restored = self.restore_maximized_column_in_row(fr, Some(foc));
        if presets.is_empty() {
            return restored;
        }
        let base = self.width_base(viewport_width);
        let gap = self.gap.max(0);
        let Some(column) = self.rows[fr].columns.get(foc) else {
            return restored;
        };
        if base <= 0 {
            return restored;
        }
        let prev_width = column.width();
        let prev_effective = self.effective_column_width(fr, column, viewport_width);
        let current_frac = (i64::from(prev_effective) + i64::from(gap)) as f64 / base as f64;

        if let Some(frac) = cycle_preset(presets, current_frac, cycle) {
            let new_width = self.column_width_for_fraction(frac, viewport_width);
            self.mark_single_column_manual(fr, foc);
            self.rows[fr].columns[foc].set_width(new_width);
            let column = &mut self.rows[fr].columns[foc];
            column.manual_width = true;
            let column = &self.rows[fr].columns[foc];
            restored
                || column.width() != prev_width
                || self.effective_column_width(fr, column, viewport_width) != prev_effective
        } else {
            restored
        }
    }

    pub fn snap_column_width_to_preset(
        &mut self,
        col_idx: usize,
        new_width: i32,
        presets: &[f64],
        viewport_width: i32,
    ) {
        let fr = self.focused_row;
        self.snap_column_width_to_preset_in_row(fr, col_idx, new_width, presets, viewport_width);
    }

    pub fn snap_column_width_to_preset_in_row(
        &mut self,
        row_idx: usize,
        col_idx: usize,
        new_width: i32,
        presets: &[f64],
        viewport_width: i32,
    ) {
        if let Some(new_w) =
            self.nearest_preset_width_in_row(row_idx, col_idx, new_width, presets, viewport_width)
        {
            self.mark_single_column_manual(row_idx, col_idx);
            if let Some(row) = self.rows.get_mut(row_idx) {
                if let Some(column) = row.columns.get_mut(col_idx) {
                    if row
                        .maximized_column
                        .as_ref()
                        .is_some_and(|state| column.contains(state.sentinel_window))
                    {
                        row.maximized_column = None;
                    }
                    column.set_width(new_w);
                    column.manual_width = true;
                }
                if let Some(column) = row.columns.get(col_idx) {
                    for wid in column.windows() {
                        self.window_min_widths.remove(wid);
                        self.window_min_heights.remove(wid);
                    }
                }
            }
        }
    }

    pub fn snap_window_height_to_preset(
        &mut self,
        col_idx: usize,
        win_idx: usize,
        new_height: i32,
        presets: &[f64],
        viewport_height: i32,
    ) {
        let fr = self.focused_row;
        self.snap_window_height_to_preset_in_row(
            fr,
            col_idx,
            win_idx,
            new_height,
            presets,
            viewport_height,
        );
    }

    pub fn snap_window_height_to_preset_in_row(
        &mut self,
        row_idx: usize,
        col_idx: usize,
        win_idx: usize,
        new_height: i32,
        presets: &[f64],
        viewport_height: i32,
    ) {
        if let Some(weight) = self.nearest_preset_height_weight_in_row(
            row_idx,
            col_idx,
            new_height,
            presets,
            viewport_height,
        ) {
            if let Some(column) = self
                .rows
                .get_mut(row_idx)
                .and_then(|r| r.columns.get_mut(col_idx))
            {
                column.set_height_weight(win_idx, weight);
            }
        }
    }

    // ========================================================================
    // Height Preset Cycling
    // ========================================================================

    /// Cycle the focused window's height through presets, wrapping to the smallest.
    /// No-op for single-window or tabbed columns.
    pub fn cycle_height(&mut self, presets: &[f64]) -> bool {
        self.cycle_height_impl(presets, PresetCycle::Wrap)
    }

    /// Cycle the focused window's height weight up through the given presets.
    /// Presets are fractions of column height (weight values).
    /// No-op for single-window columns.
    pub fn cycle_height_up(&mut self, presets: &[f64]) -> bool {
        self.cycle_height_impl(presets, PresetCycle::Up)
    }

    pub fn cycle_height_down(&mut self, presets: &[f64]) -> bool {
        self.cycle_height_impl(presets, PresetCycle::Down)
    }

    fn cycle_height_impl(&mut self, presets: &[f64], cycle: PresetCycle) -> bool {
        if !presets.iter().any(|preset| preset.is_finite()) {
            return false;
        }
        let fr = self.focused_row;
        let col_idx = self.rows[fr].focused_column;
        let win_idx = self.rows[fr].focused_window_in_column;
        let col = match self.rows[fr].columns.get_mut(col_idx) {
            Some(c) => c,
            None => return false,
        };
        if col.len() <= 1 || col.is_tabbed() {
            return false;
        }
        col.ensure_height_weights();
        let before = col.height_weights.clone();
        let current_weight = col.height_weights[win_idx];

        let wrapping = matches!(cycle, PresetCycle::Wrap);
        if let Some(frac) = cycle_preset(presets, current_weight, cycle) {
            col.set_height_weight(win_idx, frac);
            if wrapping && frac > current_weight && col.height_weights[win_idx] <= current_weight {
                // A larger preset can clamp back to the sibling ceiling instead of advancing.
                if let Some(smallest) = cycle_preset(presets, f64::INFINITY, PresetCycle::Wrap) {
                    col.set_height_weight(win_idx, smallest);
                }
            }
        }
        col.height_weights
            .iter()
            .zip(before.iter())
            .any(|(a, b)| a != b)
    }

    pub fn equalize_focused_column_heights(&mut self) -> bool {
        let fr = self.focused_row;
        let foc = self.rows[fr].focused_column;
        if let Some(col) = self.rows[fr].columns.get_mut(foc) {
            if col.len() <= 1 || col.is_tabbed() {
                return false;
            }
            col.ensure_height_weights();
            let target = 1.0 / col.len() as f64;
            let already_equal = col.height_weights.iter().all(|w| *w == target);
            col.equalize_height_weights();
            !already_equal
        } else {
            false
        }
    }

    /// Set all column widths to a uniform value across all rows.
    pub fn set_all_column_widths(&mut self, width: i32) {
        for row in &mut self.rows {
            for col in &mut row.columns {
                col.set_width(width);
            }
        }
    }

    // ========================================================================
    // Resize Preview
    // ========================================================================

    fn nearest_preset_width_in_row(
        &self,
        row_idx: usize,
        col_idx: usize,
        current_width: i32,
        presets: &[f64],
        viewport_width: i32,
    ) -> Option<i32> {
        if presets.is_empty() {
            return None;
        }
        let column = self.rows.get(row_idx)?.columns.get(col_idx)?;
        let base = self.width_base(viewport_width);
        let gap = self.gap.max(0);
        if base <= 0 {
            return None;
        }

        let current_frac = (i64::from(current_width) + i64::from(gap)) as f64 / base as f64;
        let min_width = self.column_effective_min_width(column);
        let min_frac = (i64::from(min_width) + i64::from(gap)) as f64 / base as f64;

        let sorted = sorted_finite_presets(presets);

        let nearest = sorted
            .iter()
            .min_by(|&&a, &&b| {
                let da = (a - current_frac).abs();
                let db = (b - current_frac).abs();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .copied()?;

        let final_frac = if nearest < min_frac {
            sorted
                .iter()
                .find(|&&p| p >= min_frac)
                .copied()
                .unwrap_or(nearest)
        } else {
            nearest
        };

        Some((base as f64 * final_frac - gap as f64).floor() as i32)
    }

    fn nearest_preset_height_weight_in_row(
        &self,
        row_idx: usize,
        col_idx: usize,
        current_height: i32,
        presets: &[f64],
        viewport_height: i32,
    ) -> Option<f64> {
        if presets.is_empty() {
            return None;
        }
        let column = self.rows.get(row_idx)?.columns.get(col_idx)?;
        if column.len() <= 1 || column.is_tabbed() {
            return None;
        }

        let row_rect = self
            .row_rects(Rect::new(0, 0, 1, viewport_height))
            .get(row_idx)
            .copied()?;
        let gap = self.gap.max(0);
        let window_gaps = gap.saturating_mul(column.len() as i32 - 1);
        let available_height = (row_rect.height - window_gaps).max(1);

        let current_weight = current_height as f64 / available_height as f64;

        let sorted = sorted_finite_presets(presets);

        sorted
            .iter()
            .min_by(|&&a, &&b| {
                let da = (a - current_weight).abs();
                let db = (b - current_weight).abs();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .copied()
    }

    fn free_resize_target(
        &self,
        row_idx: usize,
        col_idx: usize,
        width: i32,
        height: i32,
        viewport: Rect,
    ) -> Option<(i32, Option<f64>)> {
        let column = self.rows.get(row_idx)?.columns.get(col_idx)?;
        let min_width = self
            .column_effective_min_width(column)
            .max(MIN_COLUMN_WIDTH);
        let max_width = self.visible_width(viewport.width).max(min_width);
        let width = width.clamp(min_width, max_width);
        let weight = if column.len() > 1 && !column.is_tabbed() {
            let row_rect = self.row_rects(viewport).get(row_idx).copied()?;
            let visible = column
                .windows()
                .iter()
                .filter(|id| !self.minimized_windows.contains(id))
                .count();
            let visible_siblings = visible.saturating_sub(1);
            let gaps = self.gap.max(0).saturating_mul(visible_siblings as i32);
            let fraction = (height as f64 / (row_rect.height - gaps).max(1) as f64).clamp(0.0, 1.0);
            if visible_siblings == 0 {
                Some(fraction)
            } else {
                let sibling_ratio = visible_siblings as f64 / (column.len() - 1) as f64;
                Some(fraction * sibling_ratio / (1.0 - fraction + fraction * sibling_ratio))
            }
        } else {
            None
        };
        Some((width, weight))
    }

    fn is_height_only_filled_resize(
        &self,
        row_idx: usize,
        col_idx: usize,
        width: i32,
        viewport_width: i32,
    ) -> bool {
        let column = &self.rows[row_idx].columns[col_idx];
        self.single_column_fills(row_idx, column)
            && (i64::from(width)
                - i64::from(self.effective_column_width(row_idx, column, viewport_width)))
            .abs()
                <= 2
    }

    pub fn resize_free(&mut self, window_id: WindowId, width: i32, height: i32, viewport: Rect) {
        let Some((row_idx, col_idx, win_idx)) = self.find_window_location_rc(window_id) else {
            return;
        };
        let height_only =
            self.is_height_only_filled_resize(row_idx, col_idx, width, viewport.width);
        let was_filled = self.single_column_fills(row_idx, &self.rows[row_idx].columns[col_idx]);
        let Some((width, weight)) =
            self.free_resize_target(row_idx, col_idx, width, height, viewport)
        else {
            return;
        };
        if !height_only {
            self.mark_single_column_manual(row_idx, col_idx);
        }
        let row = &mut self.rows[row_idx];
        if !height_only
            && row
                .maximized_column
                .as_ref()
                .is_some_and(|state| row.columns[col_idx].contains(state.sentinel_window))
        {
            row.maximized_column = None;
        }
        let column = &mut row.columns[col_idx];
        if !height_only {
            if was_filled || column.width() != width {
                column.manual_width = true;
            }
            column.set_width(width);
        }
        if let Some(weight) = weight {
            column.set_height_weight(win_idx, weight);
        }
        for wid in column.windows() {
            self.window_min_widths.remove(wid);
            self.window_min_heights.remove(wid);
        }
    }

    pub fn preview_resize_free(
        &mut self,
        window_id: WindowId,
        width: i32,
        height: i32,
        viewport: Rect,
    ) -> Option<Rect> {
        self.find_window_location_rc(window_id)?;
        let mut preview = self.clone();
        preview.resize_free(window_id, width, height, viewport);
        preview.ensure_focused_visible_animated(viewport.width);
        preview.stop_animation();
        preview
            .compute_placements(viewport)
            .iter()
            .find(|p| p.window_id == window_id)
            .map(|p| p.rect)
    }

    pub fn resize_snap(
        &mut self,
        window_id: WindowId,
        width: i32,
        height: i32,
        width_presets: &[f64],
        height_presets: &[f64],
        viewport: Rect,
    ) {
        self.resize_snap_with_auto_width(
            window_id,
            width,
            height,
            width_presets,
            height_presets,
            viewport,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn resize_snap_with_auto_width(
        &mut self,
        window_id: WindowId,
        width: i32,
        height: i32,
        width_presets: &[f64],
        height_presets: &[f64],
        viewport: Rect,
        auto_column_width: bool,
    ) {
        let Some((row_idx, col_idx, win_idx)) = self.find_window_location_rc(window_id) else {
            return;
        };
        if !self.is_height_only_filled_resize(row_idx, col_idx, width, viewport.width)
            && (!auto_column_width
                || self.effective_column_width(
                    row_idx,
                    &self.rows[row_idx].columns[col_idx],
                    viewport.width,
                ) != width)
        {
            self.snap_column_width_to_preset_in_row(
                row_idx,
                col_idx,
                width,
                width_presets,
                viewport.width,
            );
        }
        if self.rows[row_idx].columns[col_idx].len() > 1 {
            self.snap_window_height_to_preset_in_row(
                row_idx,
                col_idx,
                win_idx,
                height,
                height_presets,
                viewport.height,
            );
        }
    }

    /// Compute the placement rect after snapping and scrolling the focused column into view.
    pub fn preview_resize_snap(
        &self,
        window_id: WindowId,
        current_width: i32,
        current_height: i32,
        width_presets: &[f64],
        height_presets: &[f64],
        viewport: Rect,
    ) -> Option<Rect> {
        self.preview_resize_snap_with_auto_width(
            window_id,
            current_width,
            current_height,
            width_presets,
            height_presets,
            viewport,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn preview_resize_snap_with_auto_width(
        &self,
        window_id: WindowId,
        current_width: i32,
        current_height: i32,
        width_presets: &[f64],
        height_presets: &[f64],
        viewport: Rect,
        auto_column_width: bool,
    ) -> Option<Rect> {
        self.find_window_location_rc(window_id)?;
        let mut preview = self.clone();
        preview.resize_snap_with_auto_width(
            window_id,
            current_width,
            current_height,
            width_presets,
            height_presets,
            viewport,
            auto_column_width,
        );
        preview.ensure_focused_visible_animated(viewport.width);
        preview.stop_animation();
        preview
            .compute_placements(viewport)
            .iter()
            .find(|p| p.window_id == window_id)
            .map(|p| p.rect)
    }
}
