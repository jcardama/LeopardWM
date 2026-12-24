//! Sticky windows follow workspace switches on their own monitor, preserving
//! tiled or floating mode. The HWND set is session-only.

use std::collections::HashSet;

use tracing::{info, warn};

use crate::state::AppState;

impl AppState {
    pub(crate) fn toggle_sticky(&mut self) {
        // Prefer tracked foreground focus because Workspace::focused_window
        // does not report floating windows.
        let Some(wid) = self
            .previous_focused_hwnd
            .or_else(|| self.focused_workspace().and_then(|ws| ws.focused_window()))
        else {
            info!("Sticky: no focused window");
            return;
        };
        self.toggle_sticky_window(wid);
    }

    /// Pinning preserves tiled or floating mode; unpinning leaves the window
    /// on its current workspace in that mode.
    pub(crate) fn toggle_sticky_window(&mut self, wid: u64) {
        if self.sticky_windows.remove(&wid) {
            if let Some((mon, ws_idx)) = self.find_window_workspace(wid) {
                if let Some(ws) = self
                    .workspaces
                    .get_mut(&mon)
                    .and_then(|v| v.get_mut(ws_idx))
                {
                    ws.set_floating_pinned(wid, false);
                }
            }
            info!("Sticky: unpinned window {}", wid);
            return;
        }

        #[cfg(not(test))]
        if !leopardwm_platform_win32::is_window_valid(wid) {
            info!("Sticky: focused window {} is no longer valid", wid);
            return;
        }

        // Stick in the window's CURRENT mode — never force a mode change. A
        // floating window is pinned so it overlays any workspace; a tiled
        // window stays tiled and is re-homed as a column on each switch.
        if let Some(ws) = self.focused_workspace_mut() {
            if ws.is_floating(wid) {
                ws.set_floating_pinned(wid, true);
            }
        }
        self.sticky_windows.insert(wid);
        let _ = self.apply_layout();
        self.sync_foreground_window();
        info!("Sticky: pinned window {}", wid);
    }

    /// `Workspace::add_floating` starts unpinned, so a sticky floating window
    /// re-added by a move, drag, monitor change or float toggle needs its pin
    /// restored to stay above fullscreen.
    pub(crate) fn repin_sticky_floating_windows(&mut self) {
        if self.sticky_windows.is_empty() {
            return;
        }
        for ws in self.workspaces.values_mut().flatten() {
            for &wid in &self.sticky_windows {
                ws.set_floating_pinned(wid, true);
            }
        }
    }

    pub(crate) fn sticky_followers(&self) -> HashSet<u64> {
        let mut followers = self.sticky_windows.clone();
        for &wid in &self.sticky_windows {
            let Some((mon, ws_idx)) = self.find_window_workspace(wid) else {
                continue;
            };
            let ws = &self.workspaces[&mon][ws_idx];
            if let Some(column) = ws
                .find_window_location_rc(wid)
                .and_then(|(row, col, _)| ws.column_for_row(row, col))
                .filter(|column| column.is_tabbed())
            {
                followers.extend(column.windows().iter().copied());
            }
        }
        followers
    }

    /// Rehome sticky windows on the focused monitor after switching its active
    /// workspace and before applying layout. Other monitors stay untouched.
    pub(crate) fn rehome_sticky_windows(&mut self) {
        if self.sticky_windows.is_empty() {
            return;
        }
        let monitor = self.focused_monitor;
        let active = self.active_workspace_idx(monitor);
        // Sort for a stable order: multiple tiled stickies must keep a fixed
        // end-of-strip order across switches rather than reshuffle (HashSet
        // iteration is unordered).
        let mut sticky: Vec<u64> = self.sticky_windows.iter().copied().collect();
        sticky.sort_unstable();
        for wid in sticky {
            let Some((mon, ws_idx)) = self.find_window_workspace(wid) else {
                self.sticky_windows.remove(&wid);
                continue;
            };
            // Only follow workspace switches on the window's own monitor.
            // A sticky window on another monitor stays put there (it remains
            // visible on that monitor) rather than being yanked across.
            if mon != monitor || ws_idx == active {
                continue;
            }
            // Branch on the window's mode in ITS OWN (source) workspace, never
            // the now-active one — else a floating sticky could be misread as
            // tiled and wrongly converted.
            let source = &self.workspaces[&mon][ws_idx];
            let is_floating = source.is_floating(wid);
            let is_minimized = source.is_minimized(wid);
            let manual_width = source.manual_width_for_window(wid);

            if !is_floating {
                let group = self.workspaces.get(&mon).and_then(|workspaces| {
                    let source = workspaces.get(ws_idx)?;
                    let (row, col, _) = source.find_window_location_rc(wid)?;
                    let column = source.column_for_row(row, col)?;
                    if !column.is_tabbed() || column.len() <= 1 {
                        return None;
                    }
                    let minimized = column
                        .windows()
                        .iter()
                        .copied()
                        .filter(|&id| source.is_minimized(id))
                        .collect::<Vec<_>>();
                    Some((row, col, minimized))
                });
                if let Some((row, col, minimized)) = group {
                    let viewport_width = self.viewport_width_for(mon);
                    let workspaces = self.workspaces.get_mut(&mon).unwrap();
                    let source = &mut workspaces[ws_idx];
                    let column = source.remove_column_for_transfer(row, col).unwrap();
                    source.reconcile_scroll_bounds(viewport_width);
                    let target = &mut workspaces[active];
                    let target_row = target.focused_row();
                    let end = target.columns_for_row(target_row).len();
                    let visible_tab = column
                        .effective_visible_tab(|id| minimized.contains(&id))
                        .map(|idx| column.windows()[idx]);
                    target.insert_column_at_row(column, target_row, end);
                    for id in minimized {
                        target.mark_minimized(id);
                    }
                    if end == 0 {
                        if let Some(id) = visible_tab {
                            let _ = target.focus_window(id);
                        }
                    }
                    continue;
                }
                // Tiled sticky: capture its column width, remove from source,
                // then append as a column at the END of the active workspace
                // without stealing focus. Carrying the width keeps the window
                // from shrinking to the default on every workspace switch.
                let width = self
                    .workspaces
                    .get(&mon)
                    .and_then(|v| v.get(ws_idx))
                    .and_then(|ws| {
                        ws.find_window_location_rc(wid).and_then(|(row, col, _)| {
                            ws.column_for_row(row, col).map(|c| c.width())
                        })
                    });
                let removed = self
                    .workspaces
                    .get_mut(&mon)
                    .and_then(|v| v.get_mut(ws_idx))
                    .map(|ws| ws.remove_window(wid).is_ok())
                    .unwrap_or(false);
                if !removed {
                    continue;
                }
                let appended = self
                    .workspaces
                    .get_mut(&monitor)
                    .and_then(|v| v.get_mut(active))
                    .map(|ws| {
                        let appended = ws.append_window_no_focus(wid, width).is_ok();
                        if appended {
                            ws.set_manual_width_for_window(wid, manual_width);
                        }
                        if appended && is_minimized {
                            ws.carry_minimized(wid);
                        }
                        appended
                    })
                    .unwrap_or(false);
                if !appended {
                    // Effectively unreachable (no duplicate possible post-remove);
                    // recover the window into its source workspace if it ever fires.
                    warn!(
                        "Sticky: could not re-home tiled window {}; rolled back to source",
                        wid
                    );
                    if let Some(ws) = self
                        .workspaces
                        .get_mut(&mon)
                        .and_then(|v| v.get_mut(ws_idx))
                    {
                        if ws.insert_window(wid, width).is_ok() {
                            ws.set_manual_width_for_window(wid, manual_width);
                        }
                        if is_minimized {
                            ws.carry_minimized(wid);
                        }
                    }
                }
                continue;
            }

            let rect = self
                .workspaces
                .get(&mon)
                .and_then(|v| v.get(ws_idx))
                .and_then(|ws| {
                    ws.floating_windows()
                        .iter()
                        .find(|f| f.id == wid)
                        .map(|f| f.rect)
                })
                .unwrap_or_else(|| self.centered_float_rect());
            // Add to the active workspace FIRST; only detach from the source
            // once that succeeds, so a failed move never loses the window.
            let added = self
                .workspaces
                .get_mut(&monitor)
                .and_then(|v| v.get_mut(active))
                .map(|ws| {
                    let ok = ws.add_floating(wid, rect).is_ok();
                    if ok {
                        ws.set_floating_pinned(wid, true);
                        if is_minimized {
                            ws.carry_minimized(wid);
                        }
                    }
                    ok
                })
                .unwrap_or(false);
            if !added {
                warn!(
                    "Sticky: could not re-home window {}; left on its workspace",
                    wid
                );
                continue;
            }
            let detached = self
                .workspaces
                .get_mut(&mon)
                .and_then(|v| v.get_mut(ws_idx))
                .map(|ws| ws.remove_floating(wid) || ws.remove_window(wid).is_ok())
                .unwrap_or(false);
            if !detached {
                // Could not remove from the source after adding to the
                // destination. Roll back the add so the window never lives
                // in two workspaces at once.
                warn!(
                    "Sticky: re-home of window {} could not detach source; rolled back",
                    wid
                );
                if let Some(ws) = self
                    .workspaces
                    .get_mut(&monitor)
                    .and_then(|v| v.get_mut(active))
                {
                    ws.remove_floating(wid);
                }
            }
        }
    }

    /// Align workspace and tracked focus to a live sticky window on the focused
    /// monitor's active workspace without issuing a separate OS activation.
    pub(crate) fn prepare_sticky_refocus(&mut self, wid: u64) -> bool {
        if !self.sticky_windows.contains(&wid) {
            return false;
        }
        let monitor = self.focused_monitor;
        let active = self.active_workspace_idx(monitor);
        let (floating_here, tiled_here) = self
            .workspaces
            .get(&monitor)
            .and_then(|v| v.get(active))
            .map(|ws| {
                let floating = ws.is_floating(wid);
                (
                    floating && !ws.is_minimized(wid),
                    !floating && ws.contains_window(wid) && !ws.is_minimized(wid),
                )
            })
            .unwrap_or((false, false));
        if !floating_here && !tiled_here {
            return false;
        }
        if tiled_here {
            // Align the workspace's tiled focus with the foreground we assert
            // so the post-switch focus sync doesn't recompute and fight it.
            if let Some(ws) = self
                .workspaces
                .get_mut(&monitor)
                .and_then(|v| v.get_mut(active))
            {
                let _ = ws.focus_window(wid);
            }
        }
        self.previous_focused_hwnd = Some(wid);
        true
    }

    /// Preserve sticky focus across a workspace switch. Tiled focus must agree
    /// with previous_focused_hwnd; floating focus is retained by both the
    /// immediate and animation-landing foreground sync passes.
    pub(crate) fn refocus_sticky_window(&mut self, wid: u64) -> bool {
        if !self.prepare_sticky_refocus(wid) {
            return false;
        }
        self.show_border(wid);
        #[cfg(not(test))]
        {
            let _ = leopardwm_platform_win32::set_foreground_window(wid);
        }
        true
    }

    pub(crate) fn finish_sticky_animation_landing(&mut self, landing_suppress_focus_resync: bool) {
        // Align pending sticky focus before the single landing sync so the
        // destination window is not activated first.
        let pending_sticky = self.pending_sticky_refocus.take();
        let sticky_aligned = if self.landing_will_sync_focus(landing_suppress_focus_resync) {
            pending_sticky.is_some_and(|wid| self.prepare_sticky_refocus(wid))
        } else {
            false
        };
        self.finish_animation_landing_focus_resync(landing_suppress_focus_resync);
        if !self.paused && !sticky_aligned {
            if let Some(wid) = pending_sticky {
                self.refocus_sticky_window(wid);
            }
        }
    }

    pub(crate) fn sticky_on_window_destroyed(&mut self, wid: u64) {
        if self.sticky_windows.remove(&wid) {
            info!("Sticky: pinned window {} closed; unpinned", wid);
        }
    }
}
