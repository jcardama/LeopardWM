use crate::types::MIN_COLUMN_WIDTH;
use crate::*;

use crate::workspace::Workspace;

fn screen_coordinate(value: i64) -> i32 {
    value.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

impl Workspace {
    /// Calculate the sub-viewport rectangles for each row in the workspace.
    pub fn row_rects(&self, viewport: Rect) -> Vec<Rect> {
        let num_rows = self.rows.len();
        if num_rows == 0 {
            return Vec::new();
        }

        let row_gap = self.row_gap.max(0);
        let outer_top = self.outer_gap_top.max(0);
        let outer_bottom = self.outer_gap_bottom.max(0);
        let total_row_gaps = row_gap.saturating_mul(num_rows.saturating_sub(1) as i32);
        let available_height = viewport
            .height
            .saturating_sub(outer_top)
            .saturating_sub(outer_bottom)
            .saturating_sub(total_row_gaps)
            .max(0);

        let total_shares: f64 = self.row_shares.iter().map(|&s| s.max(0.0)).sum();
        let total_shares = if total_shares > 0.0 {
            total_shares
        } else {
            num_rows as f64
        };

        let mut row_heights = Vec::with_capacity(num_rows);
        let mut allocated_height = 0;
        for i in 0..num_rows {
            if i == num_rows - 1 {
                row_heights.push((available_height - allocated_height).max(0));
            } else {
                let share = self.row_shares.get(i).copied().unwrap_or(1.0).max(0.0);
                let h = ((available_height as f64) * (share / total_shares)).round() as i32;
                let h = h.max(0);
                allocated_height += h;
                row_heights.push(h);
            }
        }

        let mut rects = Vec::with_capacity(num_rows);
        let mut cur_y = viewport.y.saturating_add(outer_top);
        for h in row_heights {
            rects.push(Rect::new(viewport.x, cur_y, viewport.width, h));
            cur_y = cur_y.saturating_add(h).saturating_add(row_gap);
        }
        rects
    }

    fn column_visible_windows(&self, column: &Column) -> Vec<(usize, WindowId)> {
        match column.mode() {
            crate::ColumnMode::Vertical => column
                .windows()
                .iter()
                .enumerate()
                .filter(|(_, w)| !self.minimized_windows.contains(w))
                .map(|(i, &w)| (i, w))
                .collect(),
            crate::ColumnMode::Tabbed { .. } => column
                .effective_visible_tab(|w| self.minimized_windows.contains(&w))
                .and_then(|i| column.windows().get(i).map(|&w| (i, w)))
                .into_iter()
                .collect(),
        }
    }

    fn effective_tab_strip_reserve(&self, column: &Column, row_height: i32) -> i32 {
        if !column.is_tabbed() {
            return 0;
        }
        let reserve = self.tab_strip_reserve_px.max(0);
        if reserve > 0 && row_height.saturating_sub(reserve) >= reserve {
            reserve
        } else {
            0
        }
    }

    fn column_tiled_height(&self, column: &Column, row_height: i32, count: usize) -> (i32, i32) {
        let reserve = self.effective_tab_strip_reserve(column, row_height);
        let usable_height = row_height.saturating_sub(reserve).max(0);
        let gaps = self
            .gap
            .max(0)
            .saturating_mul(count.saturating_sub(1) as i32);
        (reserve, (usable_height - gaps).max(0))
    }

    /// Whether the tabbed column at `(row_idx, col_idx)` currently keeps its tab strip reserve.
    pub fn column_has_tab_strip_room(
        &self,
        row_idx: usize,
        col_idx: usize,
        viewport: Rect,
    ) -> bool {
        let Some(row_height) = self.row_rects(viewport).get(row_idx).map(|r| r.height) else {
            return false;
        };
        let Some(column) = self.column_for_row(row_idx, col_idx) else {
            return false;
        };
        self.effective_tab_strip_reserve(column, row_height) > 0
    }

    /// Height available to the tiled windows in this window's column.
    pub fn window_column_available_height(
        &self,
        window_id: WindowId,
        viewport: Rect,
    ) -> Option<i32> {
        let (row_idx, col_idx, _) = self.find_window_location_rc(window_id)?;
        let row_height = self.row_rects(viewport).get(row_idx)?.height;
        let column = self.column_for_row(row_idx, col_idx)?;
        let count = self.column_visible_windows(column).len();
        Some(self.column_tiled_height(column, row_height, count).1)
    }

    /// Compute placements for all windows given a viewport.
    ///
    /// Returns a list of WindowPlacement structs indicating where each window
    /// should be positioned and whether it's visible or off-screen.
    ///
    /// Note: Negative gaps are treated as zero for calculation purposes.
    pub fn compute_placements(&self, viewport: Rect) -> Vec<WindowPlacement> {
        let offsets: Vec<i32> = self
            .rows
            .iter()
            .map(|r| r.scroll_offset.round() as i32)
            .collect();

        if let Some(fs_wid) = self.fullscreen_window {
            return self.compute_fullscreen_placements(fs_wid, viewport, &offsets);
        }

        self.compute_non_fullscreen_placements(viewport, &offsets, true, viewport.width)
    }

    /// Compute placements for the ENTIRE strip, ignoring scroll: viewport
    /// left is pinned to 0 for all rows and the caller supplies a viewport wide enough
    /// for every column, so nothing is marked off-screen. Used by the
    /// workspace overview to miniaturize the whole strip.
    pub fn placements_for_full_strip(
        &self,
        viewport: Rect,
        real_viewport_width: i32,
    ) -> Vec<WindowPlacement> {
        let offsets = vec![0; self.rows.len()];
        self.compute_non_fullscreen_placements(viewport, &offsets, false, real_viewport_width)
    }

    /// Compute non-fullscreen placements for specific viewport-left offsets per row.
    /// Used by both static and animated placement paths.
    fn compute_non_fullscreen_placements(
        &self,
        viewport: Rect,
        viewport_lefts: &[i32],
        allow_fit_unfocused: bool,
        real_viewport_width: i32,
    ) -> Vec<WindowPlacement> {
        let mut placements = Vec::new();
        let row_rects = self.row_rects(viewport);

        for row_idx in 0..self.rows.len() {
            let row_rect = row_rects.get(row_idx).copied().unwrap_or(viewport);
            let viewport_left = viewport_lefts.get(row_idx).copied().unwrap_or(0);
            self.compute_row_placements(
                row_idx,
                row_rect,
                viewport_left,
                allow_fit_unfocused,
                real_viewport_width,
                &mut placements,
            );
        }

        // Add floating windows (visible unless minimized, at their absolute positions)
        for floating in &self.floating_windows {
            if self.minimized_windows.contains(&floating.id) {
                continue;
            }
            placements.push(WindowPlacement {
                window_id: floating.id,
                rect: floating.rect,
                visibility: Visibility::Visible,
                column_index: usize::MAX, // Sentinel for floating windows
                row_index: usize::MAX,
            });
        }

        placements
    }

    /// Compute placements for a single row within its allocated row rectangle.
    fn compute_row_placements(
        &self,
        row_idx: usize,
        row_rect: Rect,
        viewport_left: i32,
        allow_fit_unfocused: bool,
        real_viewport_width: i32,
        placements: &mut Vec<WindowPlacement>,
    ) {
        self.single_column_manual_for_row(row_idx);
        let row = &self.rows[row_idx];
        let gap = self.gap.max(0);
        let outer_left = self.outer_gap_left.max(0);

        // Visible strip area inside viewport padding
        let vis_w = self.visible_width(row_rect.width);
        let visible_right = viewport_left.saturating_add(vis_w);

        // Strip starts at 0 — outer gaps are viewport padding
        let mut current_x: i32 = 0;

        for (col_idx, column) in row.columns.iter().enumerate() {
            let eff_width = self.effective_column_width(row_idx, column, real_viewport_width);

            let col_strip_x = current_x;
            let col_strip_right = col_strip_x.saturating_add(eff_width);

            // Transform to screen coordinates:
            // strip_x → screen_x = strip_x - scroll_offset + row_rect.x + outer_left
            let natural_screen_x = i64::from(col_strip_x) - i64::from(viewport_left)
                + i64::from(row_rect.x)
                + i64::from(outer_left);

            let visibility = if col_strip_right <= viewport_left {
                Visibility::OffScreenLeft
            } else if col_strip_x >= visible_right {
                Visibility::OffScreenRight
            } else {
                Visibility::Visible
            };

            // Rendered geometry; the strip advance below keeps using the real width.
            // Fit against the row's resting scroll target so scroll animations keep a
            // steady width instead of resizing apps on every frame.
            let mut draw_width = eff_width;
            let mut draw_screen_x = screen_coordinate(natural_screen_x);
            if allow_fit_unfocused
                && self.fit_unfocused
                && visibility == Visibility::Visible
                && col_idx != row.focused_column
            {
                let view_left = i64::from(row_rect.x) + i64::from(outer_left);
                let view_right = view_left + i64::from(vis_w);
                let target_viewport_left = row
                    .active_animation
                    .as_ref()
                    .map_or(row.scroll_offset, |animation| animation.target())
                    .round() as i32;
                let target_screen_x =
                    i64::from(col_strip_x) - i64::from(target_viewport_left) + view_left;
                let clipped_left = target_screen_x.max(view_left);
                let clipped_right = (target_screen_x + i64::from(eff_width)).min(view_right);
                let clipped_width = clipped_right - clipped_left;
                let min_width = MIN_COLUMN_WIDTH.max(self.column_effective_min_width(column));
                if clipped_width >= i64::from(min_width) && clipped_width < i64::from(eff_width) {
                    let left_trim = clipped_left - target_screen_x;
                    draw_screen_x = screen_coordinate(natural_screen_x + left_trim);
                    draw_width = clipped_width as i32;
                }
            }

            let col_screen_x = match visibility {
                Visibility::OffScreenRight => screen_coordinate(natural_screen_x)
                    .max(row_rect.x.saturating_add(row_rect.width)),
                Visibility::OffScreenLeft => {
                    screen_coordinate(natural_screen_x).min(row_rect.x.saturating_sub(eff_width))
                }
                Visibility::Visible => draw_screen_x,
            };

            let visible_windows = self.column_visible_windows(column);

            if !self.is_column_active(column) {
                continue;
            }

            // In Tabbed mode, off-screen tabs get an off-screen placement
            if column.is_tabbed() {
                let on_screen_idx = visible_windows.first().map(|(i, _)| *i);
                let offscreen_x = row_rect.x.saturating_sub(row_rect.width.max(1));
                for (i, &wid) in column.windows().iter().enumerate() {
                    if Some(i) == on_screen_idx {
                        continue;
                    }
                    if self.minimized_windows.contains(&wid) {
                        continue;
                    }
                    placements.push(WindowPlacement {
                        window_id: wid,
                        rect: Rect::new(offscreen_x, row_rect.y, 0, 0),
                        visibility: Visibility::OffScreenLeft,
                        column_index: col_idx,
                        row_index: row_idx,
                    });
                }
            }

            let (column_top_reserve, available_height) =
                self.column_tiled_height(column, row_rect.height, visible_windows.len());

            let visible_weights: Vec<f64> = if column.height_weights.len() == column.windows().len()
            {
                visible_windows
                    .iter()
                    .map(|(i, _)| column.height_weights[*i])
                    .collect()
            } else {
                vec![1.0; visible_windows.len()]
            };

            let min_heights: Vec<i32> = visible_windows
                .iter()
                .map(|(_, wid)| self.window_min_heights.get(wid).copied().unwrap_or(0))
                .collect();

            let pinned_sum: i32 = min_heights.iter().sum();
            let has_flex = min_heights.contains(&0);
            let flex_height = (available_height - pinned_sum).max(0);
            let flex_weight_sum: f64 = visible_windows
                .iter()
                .enumerate()
                .filter(|(idx, _)| min_heights[*idx] == 0)
                .map(|(idx, _)| visible_weights[idx])
                .sum::<f64>()
                .max(0.001);

            let mut current_y = row_rect.y.saturating_add(column_top_reserve);
            let mut allocated_height = 0;

            for (win_idx, &(_, window_id)) in visible_windows.iter().enumerate() {
                let is_last = win_idx == visible_windows.len() - 1;
                let height = if is_last {
                    (available_height - allocated_height).max(min_heights[win_idx])
                } else if min_heights[win_idx] > 0 {
                    min_heights[win_idx]
                } else if has_flex {
                    let share = visible_weights[win_idx] / flex_weight_sum;
                    (flex_height as f64 * share).round() as i32
                } else {
                    available_height / visible_windows.len().max(1) as i32
                };

                placements.push(WindowPlacement {
                    window_id,
                    rect: Rect::new(col_screen_x, current_y, draw_width, height),
                    visibility,
                    column_index: col_idx,
                    row_index: row_idx,
                });

                current_y = current_y.saturating_add(height).saturating_add(gap);
                allocated_height = allocated_height.saturating_add(height);
            }

            current_x = current_x.saturating_add(eff_width).saturating_add(gap);
        }
    }

    /// Whether `fit_unfocused` is currently drawing this window's column
    /// narrower than its real width (it is clipped by the viewport edge).
    pub fn is_fit_clipped(&self, window_id: WindowId, viewport: Rect) -> bool {
        if !self.fit_unfocused || self.fullscreen_window.is_some() {
            return false;
        }
        let Some((row_idx, col_idx, _)) = self.find_window_location_rc(window_id) else {
            return false;
        };
        let Some(column) = self.rows.get(row_idx).and_then(|r| r.columns.get(col_idx)) else {
            return false;
        };
        let full = self.effective_column_width(row_idx, column, viewport.width);
        self.compute_placements_animated(viewport)
            .iter()
            .find(|p| p.window_id == window_id)
            .is_some_and(|p| p.visibility == Visibility::Visible && p.rect.width < full)
    }

    /// Compute placements for all windows, using animated scroll offset if active.
    ///
    /// This is similar to `compute_placements` but uses `effective_scroll_offset()`
    /// per row to support smooth scrolling animations.
    pub fn compute_placements_animated(&self, viewport: Rect) -> Vec<WindowPlacement> {
        let offsets: Vec<i32> = self
            .rows
            .iter()
            .map(|r| match &r.active_animation {
                Some(anim) => anim.current_offset().round() as i32,
                None => r.scroll_offset.round() as i32,
            })
            .collect();

        if let Some(fs_wid) = self.fullscreen_window {
            return self.compute_fullscreen_placements(fs_wid, viewport, &offsets);
        }

        self.compute_non_fullscreen_placements(viewport, &offsets, true, viewport.width)
    }

    /// Compute the placements the workspace comes to rest at once its running
    /// scroll animations finish.
    pub fn compute_settled_placements(&self, viewport: Rect) -> Vec<WindowPlacement> {
        let offsets: Vec<i32> = self
            .rows
            .iter()
            .map(|r| {
                r.active_animation
                    .as_ref()
                    .map_or(r.scroll_offset, |anim| anim.target())
                    .round() as i32
            })
            .collect();

        if let Some(fs_wid) = self.fullscreen_window {
            return self.compute_fullscreen_placements(fs_wid, viewport, &offsets);
        }

        self.compute_non_fullscreen_placements(viewport, &offsets, true, viewport.width)
    }

    /// Compute placements when a window is fullscreen.
    ///
    /// The fullscreen window gets the full viewport; all others are marked
    /// off-screen but KEEP their real layout rects. Pinned floating windows stay
    /// Visible at their floating rect, above fullscreen.
    fn compute_fullscreen_placements(
        &self,
        fs_wid: WindowId,
        viewport: Rect,
        viewport_lefts: &[i32],
    ) -> Vec<WindowPlacement> {
        if !self.contains_window(fs_wid) || self.minimized_windows.contains(&fs_wid) {
            return self.compute_non_fullscreen_placements(
                viewport,
                viewport_lefts,
                true,
                viewport.width,
            );
        }

        let mut placements =
            self.compute_non_fullscreen_placements(viewport, viewport_lefts, true, viewport.width);

        for placement in &mut placements {
            if placement.window_id == fs_wid {
                placement.rect = viewport;
                placement.visibility = Visibility::Visible;
            } else if placement.column_index == usize::MAX
                && self
                    .floating_windows
                    .iter()
                    .any(|f| f.id == placement.window_id && f.pinned)
            {
            } else {
                placement.visibility = Visibility::OffScreenLeft;
            }
        }

        placements
    }
}
