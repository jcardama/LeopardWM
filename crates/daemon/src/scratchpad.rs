//! Hidden scratchpads leave every workspace so layout cannot touch them;
//! they are DWM-cloaked and parked off-screen. A summoned scratchpad floats
//! on the workspace active at summon time. The designation is session-only.

use crate::state::{AppState, ScratchpadState};
use leopardwm_core_layout::Rect;
use tracing::{info, warn};

type FrameInsets = (i32, i32, i32, i32);

fn valid_scratchpad_rect(rect: Rect) -> bool {
    rect.width > 0 && rect.height > 0
}

pub(crate) fn scratchpad_default_dimensions(work_area: Rect) -> (i32, i32) {
    let max_width = work_area.width.max(1);
    let max_height = work_area.height.max(1);
    (
        (max_width / 2).max(200).min(max_width),
        (max_height * 3 / 5).max(150).min(max_height),
    )
}

pub(crate) fn scratchpad_direct_frame_rect(
    rect: Rect,
    frame_insets: Option<FrameInsets>,
    high_contrast: bool,
) -> Rect {
    leopardwm_platform_win32::visible_rect_to_frame_rect(
        rect,
        frame_insets.unwrap_or_default(),
        high_contrast,
    )
}

pub(crate) fn scratchpad_capture_rect<C, V, D>(
    workspace_rect: Option<Rect>,
    work_areas: &[Rect],
    query_chrome_rect: C,
    query_window_visible: V,
    query_dwm_rect: D,
) -> Option<Rect>
where
    C: FnOnce() -> Option<Rect>,
    V: FnOnce() -> bool,
    D: FnOnce() -> Option<Rect>,
{
    if let Some(rect) = workspace_rect.filter(|rect| valid_scratchpad_rect(*rect)) {
        return Some(rect);
    }
    let chrome_rect = query_chrome_rect()?;
    if !scratchpad_has_visible_chrome(chrome_rect, query_window_visible(), work_areas) {
        return None;
    }
    query_dwm_rect().filter(|rect| {
        valid_scratchpad_rect(*rect)
            && work_areas
                .iter()
                .any(|work_area| rect.intersects(work_area))
    })
}

pub(crate) fn scratchpad_has_visible_chrome(
    chrome_rect: Rect,
    window_visible: bool,
    work_areas: &[Rect],
) -> bool {
    window_visible
        && valid_scratchpad_rect(chrome_rect)
        && !leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&chrome_rect)
        && work_areas
            .iter()
            .any(|work_area| chrome_rect.intersects(work_area))
}

pub(crate) fn scratchpad_capture_frame_insets<C, V, I>(
    saved_insets: Option<FrameInsets>,
    work_areas: &[Rect],
    query_chrome_rect: C,
    query_window_visible: V,
    query_insets: I,
) -> Option<FrameInsets>
where
    C: FnOnce() -> Option<Rect>,
    V: FnOnce() -> bool,
    I: FnOnce() -> Option<FrameInsets>,
{
    saved_insets.or_else(|| {
        query_chrome_rect().and_then(|chrome_rect| {
            scratchpad_has_visible_chrome(chrome_rect, query_window_visible(), work_areas)
                .then(query_insets)
                .flatten()
        })
    })
}

#[cfg(not(test))]
fn scratchpad_identity_matches(wid: u64, expected_token: Option<u64>) -> bool {
    if !leopardwm_platform_win32::is_window_valid(wid) {
        return false;
    }
    match expected_token {
        Some(token) => {
            leopardwm_platform_win32::read_managed_lifetime_token(wid)
                .ok()
                .flatten()
                == Some(token)
        }
        None => true,
    }
}

impl AppState {
    fn depart_stale_stashed_scratchpad(&mut self) {
        if let Some(pad) = self.scratchpad.filter(|pad| !pad.shown) {
            if !self.destroyed_names_current_lifetime(pad.window_id) {
                if self.pending_hidden_scratchpad_park == Some(pad.window_id) {
                    self.pending_hidden_scratchpad_park = None;
                }
                // The foreground HWND may already belong to a replacement.
                self.depart_destroyed_or_hidden_window(
                    pad.window_id,
                    false,
                    crate::ui_sync::DepartureCause::ReplacedLifetime,
                );
            }
        }
    }

    fn detach_window_from_workspace(&mut self, wid: u64) -> bool {
        let Some((mon, ws_idx)) = self.find_window_workspace(wid) else {
            return false;
        };
        let viewport_width = self.viewport_width_for(mon);
        if let Some(ws) = self
            .workspaces
            .get_mut(&mon)
            .and_then(|v| v.get_mut(ws_idx))
        {
            if ws.is_floating(wid) {
                ws.remove_floating(wid);
            } else if ws.remove_window(wid).is_ok() {
                ws.reconcile_scroll_bounds(viewport_width);
            }
            return true;
        }
        false
    }

    pub(crate) fn centered_float_rect(&self) -> Rect {
        let wa = self.focused_viewport();
        let w = 900.min((wa.width - 80).max(200));
        let h = 600.min((wa.height - 80).max(150));
        Rect::new(wa.x + (wa.width - w) / 2, wa.y + (wa.height - h) / 2, w, h)
    }

    fn centered_scratchpad_rect(&self) -> Rect {
        let wa = self.focused_viewport();
        let (width, height) = scratchpad_default_dimensions(wa);
        Rect::new(
            wa.x + (wa.width - width) / 2,
            wa.y + (wa.height - height) / 2,
            width,
            height,
        )
    }

    fn clamp_scratchpad_rect(&self, rect: Rect) -> Rect {
        let wa = self.focused_viewport();
        let (default_width, default_height) = scratchpad_default_dimensions(wa);
        let width = if rect.width > 0 {
            rect.width.min(wa.width.max(1))
        } else {
            default_width
        };
        let height = if rect.height > 0 {
            rect.height.min(wa.height.max(1))
        } else {
            default_height
        };
        let max_x = (wa.right() - width).max(wa.x);
        let max_y = (wa.bottom() - height).max(wa.y);
        Rect::new(
            rect.x.clamp(wa.x, max_x),
            rect.y.clamp(wa.y, max_y),
            width,
            height,
        )
    }

    fn scratchpad_workspace_rect(&self, wid: u64) -> Option<Rect> {
        let (mon, ws_idx) = self.find_window_workspace(wid)?;
        self.workspaces
            .get(&mon)?
            .get(ws_idx)?
            .floating_windows()
            .iter()
            .find(|floating| floating.id == wid)
            .map(|floating| floating.rect)
    }

    fn scratchpad_work_areas(&self) -> Vec<Rect> {
        self.monitors
            .values()
            .map(|monitor| monitor.work_area)
            .collect()
    }

    fn scratchpad_visible_rect(&self, wid: u64) -> Option<Rect> {
        let workspace_rect = self.scratchpad_workspace_rect(wid);
        let work_areas = self.scratchpad_work_areas();
        #[cfg(not(test))]
        {
            scratchpad_capture_rect(
                workspace_rect,
                &work_areas,
                || leopardwm_platform_win32::get_window_chrome_rect(wid),
                || leopardwm_platform_win32::is_window_visible(wid),
                || leopardwm_platform_win32::get_window_visible_rect(wid),
            )
        }
        #[cfg(test)]
        {
            let _ = wid;
            scratchpad_capture_rect(workspace_rect, &work_areas, || None, || false, || None)
        }
    }

    fn scratchpad_frame_insets(
        &self,
        wid: u64,
        saved_insets: Option<FrameInsets>,
    ) -> Option<FrameInsets> {
        #[cfg(not(test))]
        {
            let work_areas = self.scratchpad_work_areas();
            scratchpad_capture_frame_insets(
                saved_insets,
                &work_areas,
                || leopardwm_platform_win32::get_window_chrome_rect(wid),
                || leopardwm_platform_win32::is_window_visible(wid),
                || leopardwm_platform_win32::get_window_frame_insets(wid),
            )
        }
        #[cfg(test)]
        {
            let _ = wid;
            saved_insets
        }
    }

    fn position_scratchpad_window(
        &self,
        wid: u64,
        rect: Rect,
        frame_insets: Option<FrameInsets>,
    ) -> leopardwm_platform_win32::PositionOutcome {
        #[cfg(not(test))]
        {
            let expected_token = self.managed_lifetime_tokens.get(&wid).copied();
            let frame_rect = scratchpad_direct_frame_rect(
                rect,
                frame_insets,
                leopardwm_platform_win32::is_high_contrast_enabled(),
            );
            match leopardwm_platform_win32::position_window_with_identity(
                wid,
                frame_rect,
                expected_token,
            ) {
                Ok(outcome) => outcome,
                Err(leopardwm_platform_win32::Win32Error::WindowNotFound(_)) => {
                    leopardwm_platform_win32::PositionOutcome::SkippedIdentity
                }
                Err(_) => leopardwm_platform_win32::PositionOutcome::Positioned,
            }
        }
        #[cfg(test)]
        {
            let _ = (wid, rect, frame_insets);
            leopardwm_platform_win32::PositionOutcome::Positioned
        }
    }

    /// Designate the focused window as the scratchpad and hide it. If a
    /// different scratchpad is already stashed, summon it back first so it
    /// is not stranded hidden.
    pub(crate) fn scratchpad_stash(&mut self) {
        self.depart_stale_stashed_scratchpad();
        // A late foreground event can overwrite previous_focused_hwnd, so
        // prefer tiled focus. A focused floating window (including a summoned
        // scratchpad) takes precedence because floating windows are absent
        // from Workspace::focused_window.
        let wid = self
            .focused_floating_window()
            .or_else(|| self.focused_workspace().and_then(|ws| ws.focused_window()))
            .or(self.previous_focused_hwnd);
        let Some(wid) = wid else {
            info!("Scratchpad stash: no focused window");
            return;
        };

        // Stashing the window that is already the scratchpad releases it:
        // it returns to the tiled layout and the designation is cleared.
        // Clear the designation BEFORE releasing so the daemon never holds a
        // scratchpad pointer to an already-re-tiled window.
        if let Some(sp) = self.scratchpad {
            if sp.window_id == wid {
                self.scratchpad = None;
                self.release_to_tiling(
                    wid,
                    sp.origin_row,
                    sp.origin_column,
                    sp.origin_sibling,
                    sp.frame_insets,
                );
                // Keep focus on the returned window — it was focused while
                // summoned, so re-tiling it (especially back into a stack)
                // shouldn't hand focus to a sibling.
                if let Some(ws) = self.focused_workspace_mut() {
                    let _ = ws.focus_window(wid);
                }
                let _ = self.apply_layout();
                self.sync_foreground_window_for_scratchpad(wid);
                info!("Scratchpad: released window {} back to tiling", wid);
                return;
            }
        }

        #[cfg(not(test))]
        if !leopardwm_platform_win32::is_window_valid(wid) {
            info!(
                "Scratchpad stash: focused window {} is no longer valid",
                wid
            );
            return;
        }

        // Designating a new scratchpad: release any existing one back to
        // tiling first so it is not orphaned hidden. `take()` clears the
        // designation up front, so a failure mid-release can never leave the
        // daemon pointing at a window that is already back in the layout.
        let released_prev = self.scratchpad.take().map(|prev| {
            self.release_to_tiling(
                prev.window_id,
                prev.origin_row,
                prev.origin_column,
                prev.origin_sibling,
                prev.frame_insets,
            );
            prev.window_id
        });

        // Remember where it sat so releasing later restores it to the same
        // spot: the row and column indices (fallback) and a window that shared the
        // column (so it can rejoin that exact column even if indices shift).
        let (origin_row, origin_column, origin_sibling) = self
            .focused_workspace()
            .and_then(|ws| {
                ws.find_window_location_rc(wid).map(|(r, col, _)| {
                    let sibling = ws
                        .rows()
                        .get(r)
                        .and_then(|row| row.column(col))
                        .and_then(|c| c.windows().iter().copied().find(|&w| w != wid));
                    (r, col, sibling)
                })
            })
            .unwrap_or_else(|| {
                let ws = self.focused_workspace();
                let r = ws.map(|w| w.focused_row()).unwrap_or(0);
                let col = ws.map(|w| w.focused_column_index()).unwrap_or(0);
                (r, col, None)
            });

        let frame_insets = self.scratchpad_frame_insets(wid, None);

        // Record the designation BEFORE hiding, so if anything aborts
        // mid-hide the daemon still knows it owns this window (the destroyed
        // handler, next toggle, and shutdown/emergency recovery can all act
        // on it) rather than leaving it cloaked/off-screen with no owner.
        self.scratchpad = Some(ScratchpadState {
            window_id: wid,
            shown: false,
            saved_rect: None,
            frame_insets,
            origin_row,
            origin_column,
            origin_sibling,
        });
        let was_managed = self.find_window_workspace(wid).is_some();
        self.hide_window_to_holding(wid);
        if was_managed && self.find_window_workspace(wid).is_none() {
            self.forget_stashed_windows(&[wid]);
        }
        let _ = self.apply_layout();
        if let Some(prev_wid) = released_prev {
            self.sync_foreground_window_for_scratchpad(prev_wid);
        } else {
            self.sync_foreground_window();
        }
        info!("Scratchpad: stashed window {}", wid);
    }

    /// Return `wid` to the active workspace as a tiled window: detach any
    /// floating entry, ensure it is uncloaked, then rejoin its original column
    /// if a window that shared it survives (found by `origin_sibling`, so it
    /// works even if column indices shifted). If that column is gone, fall back
    /// to a new column at `origin_column`. The subsequent `apply_layout`
    /// repositions it on-screen, overriding any off-screen parking.
    fn release_to_tiling(
        &mut self,
        wid: u64,
        origin_row: usize,
        origin_column: usize,
        origin_sibling: Option<u64>,
        frame_insets: Option<FrameInsets>,
    ) {
        if self.pending_hidden_scratchpad_park == Some(wid) {
            self.pending_hidden_scratchpad_park = None;
        }
        let was_minimized = self
            .find_window_workspace(wid)
            .and_then(|(monitor, index)| self.workspaces.get(&monitor)?.get(index))
            .is_some_and(|ws| ws.is_minimized(wid));
        self.detach_window_from_workspace(wid);
        #[cfg(not(test))]
        let expected_token = self.managed_lifetime_tokens.get(&wid).copied();
        #[cfg(not(test))]
        if scratchpad_identity_matches(wid, expected_token) {
            leopardwm_platform_win32::dwm_uncloak_window(wid);
        }
        let reinserted = self
            .focused_workspace_mut()
            .map(|ws| {
                let rejoin_loc = origin_sibling
                    .and_then(|s| ws.find_window_location_rc(s))
                    .map(|(r, col, _)| (r, col));
                let reinserted = match rejoin_loc {
                    Some((r, col)) => ws.insert_window_in_row_column(wid, r, col).is_ok(),
                    None => ws
                        .insert_window_at_row_column(wid, origin_row, None, origin_column)
                        .is_ok(),
                };
                if reinserted && was_minimized {
                    ws.carry_minimized(wid);
                }
                reinserted
            })
            .unwrap_or(false);
        if reinserted {
            self.forget_stashed_windows(&[wid]);
            #[cfg(not(test))]
            {
                let _ = leopardwm_platform_win32::mark_placement_owner_if_unresponsive(
                    wid,
                    expected_token,
                );
            }
        } else {
            // Reattach failed (no workspace, or a duplicate that detach
            // somehow missed). The window is uncloaked but may still be
            // parked off-screen from the holding state, so pull it back
            // on-screen rather than leave it lost.
            warn!(
                "Scratchpad: could not re-tile window {}; restoring it on-screen",
                wid
            );
            let rect = self.centered_float_rect();
            let _ = self.position_scratchpad_window(wid, rect, frame_insets);
        }
    }

    /// Remove `wid` from its workspace and hide it: cloak (hides from
    /// Alt-Tab/taskbar) AND park off-screen. The off-screen move is what
    /// actually removes it from view — cloaking the *foreground* window
    /// alone does not reliably hide it. Both are recovery-safe: shutdown /
    /// panic / `emergency-uncloak` drains the direct-cloak set and
    /// re-homes any off-screen window.
    fn hide_window_to_holding(&mut self, wid: u64) {
        self.detach_window_from_workspace(wid);
        #[cfg(not(test))]
        {
            let expected_token = self.managed_lifetime_tokens.get(&wid).copied();
            match leopardwm_platform_win32::move_window_offscreen_with_identity(wid, expected_token)
            {
                Ok(true) => {
                    self.pending_hidden_scratchpad_park =
                        leopardwm_platform_win32::pending_async_position(wid).then_some(wid);
                    leopardwm_platform_win32::dwm_cloak_window(wid);
                }
                Ok(false) | Err(leopardwm_platform_win32::Win32Error::WindowNotFound(_)) => {
                    self.pending_hidden_scratchpad_park = None;
                }
                Err(_) => {
                    self.pending_hidden_scratchpad_park = None;
                    leopardwm_platform_win32::dwm_cloak_window(wid);
                }
            }
        }
    }

    /// Add `wid` as a floating window on the active workspace, uncloak it,
    /// position it, and let the OS foreground event drive focus + the border.
    /// Returns `false` if the window could not be floated, so the caller can
    /// drop the designation.
    fn scratchpad_show(&mut self, wid: u64, rect: Rect, frame_insets: Option<FrameInsets>) -> bool {
        self.pending_hidden_scratchpad_park = None;
        self.detach_window_from_workspace(wid);
        #[cfg(not(test))]
        let expected_token = self.managed_lifetime_tokens.get(&wid).copied();
        #[cfg(not(test))]
        if scratchpad_identity_matches(wid, expected_token) {
            leopardwm_platform_win32::dwm_uncloak_window(wid);
        }
        let floated = self
            .focused_workspace_mut()
            .map(|ws| {
                let ok = ws.add_floating(wid, rect).is_ok();
                if ok {
                    let _ = ws.focus_window(wid);
                }
                ok
            })
            .unwrap_or(false);
        if !floated {
            // Uncloaked but not attached to a workspace. Pull it on-screen so
            // the now-visible window is not stranded at its off-screen park.
            warn!("Scratchpad: could not float window {} on summon", wid);
            let _ = self.position_scratchpad_window(wid, rect, frame_insets);
            return false;
        }
        self.forget_stashed_windows(&[wid]);
        // Rehome the parked HWND from the pre-hide inset record before layout
        // can query frame metrics. This is also the positioning path while
        // tiling is paused, when apply_layout is a no-op.
        let outcome = self.position_scratchpad_window(wid, rect, frame_insets);
        let _ = self.apply_layout();
        // apply_layout overwrites a marked owner's sealed target with
        // SWP_NOZORDER; re-seal the raising target last (zero probes while marked).
        if !self.paused
            && matches!(
                outcome,
                leopardwm_platform_win32::PositionOutcome::DeferredUnresponsive
                    | leopardwm_platform_win32::PositionOutcome::DeferredAlreadyMarked
            )
        {
            let _ = self.position_scratchpad_window(wid, rect, frame_insets);
        }
        if self.open_strip.is_some() {
            // No focus event comes while the strip overview keeps the foreground.
            self.previous_focused_hwnd = Some(wid);
            self.sync_foreground_window();
            return true;
        }
        // Deliberately do NOT pre-set previous_focused_hwnd here. Setting
        // the OS foreground fires EVENT_SYSTEM_FOREGROUND; the Focused
        // handler then shows the border once the window has composited at
        // its new spot (its DWM frame bounds, which the border reads, are
        // stale for a frame right after uncloak+move). Pre-setting the
        // focus would make that handler dedupe-skip and the border would
        // track the stale rect — the "no border on first summon" bug.
        if matches!(
            outcome,
            leopardwm_platform_win32::PositionOutcome::DeferredUnresponsive
        ) {
            self.record_foreground_outcome(
                wid,
                leopardwm_platform_win32::ForegroundRequestOutcome::TargetUnresponsive,
                true,
            );
        }
        #[cfg(not(test))]
        if matches!(
            outcome,
            leopardwm_platform_win32::PositionOutcome::Positioned
                | leopardwm_platform_win32::PositionOutcome::DeferredAlreadyMarked
        ) {
            let result = leopardwm_platform_win32::set_foreground_window_if_responsive_detailed(
                wid,
                expected_token,
            );
            self.record_foreground_result(wid, result, true);
        }
        #[cfg(test)]
        let _ = outcome;
        true
    }

    fn scratchpad_hide(&mut self, wid: u64) -> Option<Rect> {
        let rect = self.scratchpad_visible_rect(wid);
        self.hide_window_to_holding(wid);
        let _ = self.apply_layout();
        self.sync_foreground_window();
        rect
    }

    pub(crate) fn scratchpad_toggle(&mut self) {
        self.depart_stale_stashed_scratchpad();
        let Some(state) = self.scratchpad else {
            info!("Scratchpad toggle: none designated");
            return;
        };
        if state.shown {
            let saved_rect = self.scratchpad_hide(state.window_id).or(state.saved_rect);
            self.scratchpad = Some(ScratchpadState {
                shown: false,
                saved_rect,
                ..state
            });
            info!("Scratchpad: hid window {}", state.window_id);
        } else {
            let rect = state
                .saved_rect
                .map(|rect| self.clamp_scratchpad_rect(rect))
                .unwrap_or_else(|| self.centered_scratchpad_rect());
            if self.scratchpad_show(state.window_id, rect, state.frame_insets) {
                self.scratchpad = Some(ScratchpadState {
                    shown: true,
                    ..state
                });
                info!("Scratchpad: summoned window {}", state.window_id);
            } else {
                self.scratchpad = None;
                info!(
                    "Scratchpad: summon of window {} failed; cleared designation",
                    state.window_id
                );
            }
        }
    }

    /// Re-seal the off-screen park for a hidden scratchpad whose earlier
    /// deferred correction expired while its app stayed hung.
    pub(crate) fn recheck_hidden_scratchpad_park(&mut self) -> bool {
        let Some(pending_wid) = self.pending_hidden_scratchpad_park else {
            return false;
        };
        let Some(pad) = self.scratchpad else {
            self.pending_hidden_scratchpad_park = None;
            return false;
        };
        if pad.shown || pad.window_id != pending_wid {
            self.pending_hidden_scratchpad_park = None;
            return false;
        }
        if self
            .apply_worker_cancelled
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        let wid = pad.window_id;
        if !leopardwm_platform_win32::is_window_valid(wid) || self.managed_lifetime_replaced(wid) {
            self.pending_hidden_scratchpad_park = None;
            return false;
        }
        if leopardwm_platform_win32::pending_async_position(wid) {
            return false;
        }
        if leopardwm_platform_win32::window_minimized_state(wid) == Some(true) {
            return false;
        }
        let Some(rect) = leopardwm_platform_win32::get_window_chrome_rect(wid) else {
            return false;
        };
        if leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&rect) {
            self.pending_hidden_scratchpad_park = None;
            return false;
        }
        let expected_token = self.managed_lifetime_tokens.get(&wid).copied();
        match leopardwm_platform_win32::move_window_offscreen_with_identity(wid, expected_token) {
            Ok(true) => {
                if !leopardwm_platform_win32::pending_async_position(wid)
                    && leopardwm_platform_win32::get_window_chrome_rect(wid).is_some_and(|r| {
                        leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&r)
                    })
                {
                    self.pending_hidden_scratchpad_park = None;
                }
                true
            }
            Ok(false) | Err(leopardwm_platform_win32::Win32Error::WindowNotFound(_)) => {
                self.pending_hidden_scratchpad_park = None;
                false
            }
            Err(_) => false,
        }
    }

    pub(crate) fn scratchpad_on_window_destroyed(&mut self, wid: u64) {
        if self.scratchpad.map(|s| s.window_id) == Some(wid) {
            self.scratchpad = None;
            self.pending_hidden_scratchpad_park = None;
            info!("Scratchpad: designated window {} closed; cleared", wid);
        } else if self.pending_hidden_scratchpad_park == Some(wid) {
            self.pending_hidden_scratchpad_park = None;
        }
    }

    /// Re-focus the scratchpad after a workspace switch if it is shown and
    /// lives on the now-active workspace. A summoned scratchpad is a
    /// floating window on its workspace; switching away and back leaves it
    /// visible but focus lands on a tiled window, so it needs an explicit
    /// re-focus. No-op if there's no shown scratchpad on the active
    /// workspace.
    /// Align workspace and tracked focus to a shown scratchpad on the active
    /// workspace, restoring it first if it was minimized.
    pub(crate) fn prepare_scratchpad_refocus(&mut self) -> Option<u64> {
        let sp = self.scratchpad?;
        if !sp.shown {
            return None;
        }
        let wid = sp.window_id;
        let active = self.active_workspace_idx(self.focused_monitor);
        let on_active_workspace = self
            .workspaces
            .get(&self.focused_monitor)
            .and_then(|v| v.get(active))
            .is_some_and(|ws| ws.contains_window(wid));
        if !on_active_workspace {
            return None;
        }
        if let Some(ws) = self.focused_workspace_mut() {
            let _ = ws.focus_window(wid);
        }
        self.previous_focused_hwnd = Some(wid);
        if !self.strip_keeps_foreground() {
            let expected_token = self.managed_lifetime_tokens.get(&wid).copied();
            crate::ui_sync::restore_minimized_for_focus_with_identity(wid, expected_token);
        }
        Some(wid)
    }
}
