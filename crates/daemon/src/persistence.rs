use crate::helpers::ScaledLayoutParams;
use crate::state::*;
use anyhow::Result;
use leopardwm_core_layout::Workspace;
use leopardwm_ipc::log_text;
use leopardwm_platform_win32::MonitorId;
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use tracing::{debug, info, warn};

const MAX_SAVED_WORKSPACES: usize = 9;

fn saved_workspace_slot(index: usize) -> usize {
    // Clamp to the 1-9 workspace range (0-based 0..=8). The snapshot is
    // user-writable JSON, so a garbage index must not drive the vec to
    // pathological length on startup.
    index.min(MAX_SAVED_WORKSPACES - 1)
}

impl AppState {
    fn apply_saved_workspace_params(
        &self,
        ws: &mut Workspace,
        ws_idx: usize,
        params: &ScaledLayoutParams,
    ) {
        params.apply_to(ws, ws_idx);
        ws.set_centering_mode(self.config.layout.centering_mode.into());
        ws.set_center_past_edges(self.config.layout.center_past_edges);
        ws.set_fit_unfocused(self.config.layout.fit_unfocused);
        ws.set_single_column_full_width(self.config.layout.single_column_full_width);
        ws.set_center_columns(self.config.layout.center_columns.center_columns.into());
        ws.set_reduce_motion(self.reduce_motion);
        ws.set_scroll_animation(
            self.config.animation.scroll_duration_ms,
            self.config.animation.easing,
        );
    }

    pub(crate) fn save_state(&self) -> Result<()> {
        let json = self.build_state_json()?;
        Self::write_state_file(&json)?;
        info!(
            "Workspace state saved to {}",
            log_text::path(Self::state_file_path().display())
        );
        Ok(())
    }

    /// Atomically write the state JSON: write a uniquely-named temp file then
    /// rename it over the target. Rename is atomic on the same volume, so a
    /// concurrent writer (the debounced background save vs the graceful
    /// shutdown save) or a crash mid-write can never leave a torn/truncated
    /// state file — readers always see a complete previous or new version.
    pub(crate) fn write_state_file(json: &str) -> Result<()> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

        let path = Self::state_file_path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Unique temp name per write so two concurrent writers don't share
        // (and tear) the same temp file before their renames.
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_extension(format!("{seq}.tmp"));
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &path)?;
        Ok(())
    }

    fn committed_workspace<'a>(
        &self,
        monitor: MonitorId,
        index: usize,
        workspace: &'a Workspace,
    ) -> Cow<'a, Workspace> {
        let drag = self.drag_state.as_ref().filter(|drag| {
            drag.is_tiled
                && drag.removed_from_source
                && drag.source_monitor == monitor
                && drag.source_workspace_idx == index
                // Stashes record return slots, not current membership.
                && self.find_window_workspace(drag.hwnd).is_none()
        });
        if drag.is_none() && !workspace.contains_window(DRAG_PLACEHOLDER_HWND) {
            return Cow::Borrowed(workspace);
        }
        let mut committed = workspace.clone();
        let _ = committed.remove_window(DRAG_PLACEHOLDER_HWND);
        if let Some(drag) = drag {
            Self::restore_drag_source_in_workspace(
                &mut committed,
                drag,
                self.previous_focused_hwnd,
            );
        }
        Cow::Owned(committed)
    }

    fn committed_stash(stash: &StashedMonitorLayout) -> Cow<'_, StashedMonitorLayout> {
        if !stash
            .workspaces
            .iter()
            .any(|ws| ws.contains_window(DRAG_PLACEHOLDER_HWND))
        {
            return Cow::Borrowed(stash);
        }
        let mut committed = stash.clone();
        for ws in &mut committed.workspaces {
            let _ = ws.remove_window(DRAG_PLACEHOLDER_HWND);
        }
        Cow::Owned(committed)
    }

    /// Build under the state lock so the background task can write outside it.
    pub(crate) fn build_state_json(&self) -> Result<String> {
        let mut snapshots: Vec<WorkspaceSnapshot> = Vec::new();
        for (monitor_id, ws_vec) in &self.workspaces {
            let active_idx = self.active_workspace_idx(*monitor_id);
            if let Some(monitor) = self.monitors.get(monitor_id) {
                for (idx, workspace) in ws_vec.iter().enumerate() {
                    let workspace = self.committed_workspace(*monitor_id, idx, workspace);
                    if !workspace.all_window_ids().is_empty() || idx == active_idx {
                        snapshots.push(WorkspaceSnapshot {
                            monitor_device_name: monitor.device_name.clone(),
                            workspace_index: idx,
                            workspace: workspace.into_owned(),
                        });
                    }
                }
            }
        }

        let focused_name = self
            .monitors
            .get(&self.focused_monitor)
            .map(|m| m.device_name.clone())
            .unwrap_or_default();

        let mut active_ws_map = HashMap::new();
        for (&monitor_id, &ws_idx) in &self.active_workspace {
            if let Some(monitor) = self.monitors.get(&monitor_id) {
                active_ws_map.insert(monitor.device_name.clone(), ws_idx);
            }
        }

        let saved_at = {
            let now = std::time::SystemTime::now();
            match now.duration_since(std::time::UNIX_EPOCH) {
                Ok(d) => format!("{}", d.as_secs()),
                Err(_) => "0".to_string(),
            }
        };

        let snapshot = StateSnapshot {
            saved_at,
            workspaces: snapshots,
            focused_monitor_name: focused_name,
            active_workspace: active_ws_map,
            tab_title_overrides: self.tab_title_overrides.clone(),
            stashed_monitor_layouts: self
                .stashed_monitor_layouts
                .iter()
                .map(|(name, stash)| (name.clone(), Self::committed_stash(stash).into_owned()))
                .collect(),
        };

        let json = serde_json::to_string_pretty(&snapshot)?;
        Ok(json)
    }

    /// Cheap deterministic hash for save-request deduplication: focused
    /// monitor, per-monitor active workspace index, every workspace's
    /// requested column widths + membership + floating windows + rounded
    /// scroll offset, stashed monitor layouts, and tab title override
    /// keys/value lengths. Used to dedup save requests so unchanged
    /// state (e.g. mid-animation frames with no structural delta) does
    /// not enqueue a write.
    pub(crate) fn persisted_signature(&self) -> u64 {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut hasher = DefaultHasher::new();
        self.focused_monitor.hash(&mut hasher);

        // Sort monitor ids for a deterministic traversal order.
        let mut monitor_ids: Vec<MonitorId> = self.workspaces.keys().copied().collect();
        monitor_ids.sort_unstable();

        for monitor_id in monitor_ids {
            monitor_id.hash(&mut hasher);
            self.active_workspace_idx(monitor_id).hash(&mut hasher);
            if let Some(ws_vec) = self.workspaces.get(&monitor_id) {
                for (index, workspace) in ws_vec.iter().enumerate() {
                    let workspace = self.committed_workspace(monitor_id, index, workspace);
                    workspace.rows().len().hash(&mut hasher);
                    workspace.focused_row().hash(&mut hasher);
                    for row in workspace.rows() {
                        row.columns().len().hash(&mut hasher);
                        for column in row.columns() {
                            column.width().hash(&mut hasher);
                            column.has_manual_width().hash(&mut hasher);
                            column.windows().len().hash(&mut hasher);
                            for &wid in column.windows() {
                                wid.hash(&mut hasher);
                            }
                        }
                        (row.scroll_offset().round() as i64).hash(&mut hasher);
                    }
                    for f in workspace.floating_windows() {
                        f.id.hash(&mut hasher);
                        f.rect.x.hash(&mut hasher);
                        f.rect.y.hash(&mut hasher);
                        f.rect.width.hash(&mut hasher);
                        f.rect.height.hash(&mut hasher);
                    }
                }
            }
        }

        let mut stashes: Vec<_> = self.stashed_monitor_layouts.iter().collect();
        stashes.sort_unstable_by_key(|(name, _)| *name);
        for (name, stash) in stashes {
            name.hash(&mut hasher);
            serde_json::to_vec(&Self::committed_stash(stash))
                .expect("stash serialization")
                .hash(&mut hasher);
        }

        let mut overrides: Vec<(u64, usize)> = self
            .tab_title_overrides
            .iter()
            .map(|(&k, v)| (k, v.len()))
            .collect();
        overrides.sort_unstable();
        overrides.hash(&mut hasher);

        hasher.finish()
    }

    /// Request a debounced save iff the persisted state changed since the
    /// last request. Non-blocking: drops the request on a full channel
    /// (a queued request already covers the coalesced write). No-op when
    /// no sender is installed (cfg(test) / pre-wiring).
    pub(crate) fn request_save_if_changed(&mut self) {
        let sig = self.persisted_signature();
        if self.last_persisted_sig != Some(sig) {
            self.last_persisted_sig = Some(sig);
            if let Some(tx) = &self.save_request_tx {
                let _ = tx.try_send(());
            }
        }
    }

    pub(crate) fn load_state() -> Option<StateSnapshot> {
        let state_path = Self::state_file_path();
        match std::fs::read_to_string(&state_path) {
            Ok(json) => match serde_json::from_str(&json) {
                Ok(snapshot) => Some(snapshot),
                Err(e) => {
                    warn!("Failed to parse saved state: {}", log_text::text(e));
                    None
                }
            },
            Err(_) => None,
        }
    }

    pub(crate) fn state_file_path() -> std::path::PathBuf {
        directories::ProjectDirs::from("", "", "leopardwm")
            .map(|dirs| dirs.data_dir().join("workspace-state.json"))
            .unwrap_or_else(|| std::path::PathBuf::from("workspace-state.json"))
    }

    /// Restore the FULL saved workspace structure from a snapshot, BEFORE
    /// `enumerate_and_add_windows`. For each saved workspace whose monitor is
    /// still present, the cloned `Workspace` is pruned of dead windows (closed
    /// while the daemon was down), has its `#[serde(skip)]` runtime params
    /// re-applied, and is installed into `self.workspaces[monitor][ws_idx]`.
    /// This brings back column grouping, per-column widths, intra-column
    /// heights, and scroll offset — not just monitor+workspace+order.
    ///
    /// `enumerate_and_add_windows` then skips windows already managed (the
    /// restored ones) and only adds genuinely-new windows by current position.
    ///
    /// Returns the set of `(monitor, ws_idx)` slots that were restored, so the
    /// caller can skip startup width-normalization / scroll-reset for them
    /// (which would otherwise wipe the restored widths and scroll offset).
    pub(crate) fn restore_workspace_structure(
        &mut self,
        snapshot: &StateSnapshot,
    ) -> HashSet<(MonitorId, usize)> {
        let restored_slots = self.restore_workspace_structure_with(
            snapshot,
            leopardwm_platform_win32::current_session_logon_epoch_seconds(),
            |hwnd| {
                // Keep a saved window only if it's still alive AND manageable. An
                // elevated window a non-elevated daemon can't reposition would
                // otherwise restore as a column we can never fill (a ghost column);
                // dropping it here lets enumerate re-see it, record it, and notify.
                leopardwm_platform_win32::is_valid_window(hwnd)
                    && !leopardwm_platform_win32::is_excluded_window_class_hwnd(hwnd)
                    && !leopardwm_platform_win32::window_manage_block(hwnd).is_blocked()
            },
        );
        self.disable_snap_for_all_tiled_windows();
        restored_slots
    }

    pub(crate) fn restore_workspace_structure_with(
        &mut self,
        snapshot: &StateSnapshot,
        session_start: Option<u64>,
        keep: impl Fn(u64) -> bool,
    ) -> HashSet<(MonitorId, usize)> {
        let mut restored_slots = HashSet::new();

        for ws_snapshot in &snapshot.workspaces {
            let Some(monitor_id) = self
                .monitors
                .iter()
                .find(|(_, m)| m.device_name == ws_snapshot.monitor_device_name)
                .map(|(&id, _)| id)
            else {
                debug!(
                    "Skipping saved workspace for unknown monitor '{}'",
                    log_text::text(&ws_snapshot.monitor_device_name)
                );
                continue;
            };

            let ws_idx = saved_workspace_slot(ws_snapshot.workspace_index);

            // Preserve each window's tiled/floating type when pruning the snapshot.
            let mut ws = ws_snapshot.workspace.clone();
            let to_drop: Vec<u64> = ws
                .all_window_ids()
                .into_iter()
                .filter(|&w| !keep(w))
                .collect();
            for wid in to_drop {
                if ws.is_floating(wid) {
                    ws.remove_floating(wid);
                } else {
                    let _ = ws.remove_window(wid);
                }
            }

            // The clone's #[serde(skip)] runtime fields deserialized to
            // defaults; re-apply them exactly like reconcile_monitors does.
            // apply_to sets gaps + default_column_width + tab_strip_reserve_px
            // WITHOUT touching per-column widths, so the saved widths survive.
            let scale = self
                .monitors
                .get(&monitor_id)
                .map(|m| m.scale_factor)
                .unwrap_or(1.0);
            let vw = self
                .monitors
                .get(&monitor_id)
                .map(|m| m.work_area.width)
                .unwrap_or(FALLBACK_VIEWPORT_WIDTH);
            let params = ScaledLayoutParams::from_config(
                &self.config.layout,
                &self.config.appearance,
                scale,
                vw,
                self.monitors.get(&monitor_id).is_none_or(|m| m.is_primary),
            );
            self.apply_saved_workspace_params(&mut ws, ws_idx, &params);
            for (r_idx, saved_row) in ws_snapshot.workspace.rows().iter().enumerate() {
                ws.set_scroll_offset_for_row(r_idx, saved_row.scroll_offset());
            }
            ws.reconcile_scroll_bounds(vw);

            let entry = self.workspaces.entry(monitor_id).or_default();
            while entry.len() <= ws_idx {
                let cur_idx = entry.len();
                let mut empty = Workspace::with_directional_gaps(
                    params.gap,
                    params.outer_gap_left,
                    params.outer_gap_right,
                    params.outer_gap_top,
                    params.outer_gap_bottom,
                );
                params.apply_to(&mut empty, cur_idx);
                empty.set_centering_mode(self.config.layout.centering_mode.into());
                empty.set_center_past_edges(self.config.layout.center_past_edges);
                empty.set_fit_unfocused(self.config.layout.fit_unfocused);
                empty.set_single_column_full_width(self.config.layout.single_column_full_width);
                empty.set_center_columns(self.config.layout.center_columns.center_columns.into());
                empty.set_reduce_motion(self.reduce_motion);
                empty.set_scroll_animation(
                    self.config.animation.scroll_duration_ms,
                    self.config.animation.easing,
                );
                entry.push(empty);
            }
            entry[ws_idx] = ws;
            restored_slots.insert((monitor_id, ws_idx));
            info!(
                "Restored workspace structure for monitor '{}' workspace {}",
                log_text::text(&ws_snapshot.monitor_device_name),
                ws_idx
            );
        }

        if !snapshot.stashed_monitor_layouts.is_empty()
            && !session_start
                .zip(snapshot.saved_at.parse::<u64>().ok())
                .is_some_and(|(session, saved)| saved >= session)
        {
            info!(
                "Discarded stashed monitor layouts not known to be saved during the current logon session"
            );
            return restored_slots;
        }

        let monitors: Vec<_> = self.monitors.values().cloned().collect();
        let identities = crate::monitors::MonitorIdentities::new(&monitors);
        let mut surviving_stashes = HashMap::new();
        for (name, saved) in &snapshot.stashed_monitor_layouts {
            let mut stash = saved.clone();
            if stash.device_name.is_none() && stash.monitor_path.is_none() {
                stash.device_name = Some(name.clone());
            }
            if stash.monitor_path.is_none()
                && stash
                    .device_name
                    .as_deref()
                    .is_some_and(|name| name.starts_with(r"\\?\"))
            {
                stash.monitor_path = stash.device_name.take();
            }
            stash.workspaces.truncate(MAX_SAVED_WORKSPACES);
            let mut dropped = 0;
            for ws in &mut stash.workspaces {
                for wid in ws.all_window_ids() {
                    if !keep(wid) {
                        if ws.is_floating(wid) {
                            ws.remove_floating(wid);
                        } else {
                            let _ = ws.remove_window(wid);
                        }
                        dropped += 1;
                    }
                }
            }
            if dropped > 0 {
                info!(
                    "Dropped {} invalid window(s) from stashed monitor {}",
                    dropped,
                    log_text::name(stash.device_name.as_deref().unwrap_or("unknown"))
                );
            }
            if !stash
                .workspaces
                .iter()
                .any(|ws| !ws.all_window_ids().is_empty())
            {
                continue;
            }
            surviving_stashes.insert(name.clone(), stash);
        }

        let assignments =
            identities.assign_stashes(&monitors.iter().collect::<Vec<_>>(), &surviving_stashes);
        for (name, mut stash) in surviving_stashes {
            let scale = monitors
                .iter()
                .find(|m| assignments.get(&m.id) == Some(&name))
                .map_or(1.0, |m| m.scale_factor);
            let params = ScaledLayoutParams::from_config(
                &self.config.layout,
                &self.config.appearance,
                scale,
                stash.source_viewport_width,
                monitors
                    .iter()
                    .find(|m| assignments.get(&m.id) == Some(&name))
                    .is_none_or(|m| m.is_primary),
            );
            for (idx, ws) in stash.workspaces.iter_mut().enumerate() {
                let gap = ws.gap();
                let (left, right, top, bottom) = ws.outer_gaps();
                self.apply_saved_workspace_params(ws, idx, &params);
                ws.set_gap(gap);
                ws.set_outer_gaps(left, right, top, bottom);
            }
            self.stashed_monitor_layouts.insert(name, stash);
        }

        for monitor in &monitors {
            if let Some(stash) = assignments
                .get(&monitor.id)
                .and_then(|key| self.stashed_monitor_layouts.remove(key))
            {
                let source_width = self.restore_stashed_monitor_layout(monitor, stash);
                let params = ScaledLayoutParams::from_config(
                    &self.config.layout,
                    &self.config.appearance,
                    monitor.scale_factor,
                    monitor.work_area.width,
                    monitor.is_primary,
                );
                let workspaces = self.workspaces.get_mut(&monitor.id).unwrap();
                crate::monitors::apply_reconciled_geometry(
                    workspaces,
                    &params,
                    source_width,
                    monitor.work_area.width,
                );
                restored_slots.extend((0..workspaces.len()).map(|idx| (monitor.id, idx)));
            }
        }

        restored_slots
    }

    /// Restore workspace state from a saved snapshot.
    ///
    /// This should be called AFTER windows are enumerated so that scroll offsets
    /// are reconciled against the current window set. Valid saved offsets are
    /// preserved; offsets outside the current scroll bounds are normalized
    /// without revealing the focused window.
    ///
    /// Returns the set of monitor IDs whose scroll offsets were successfully
    /// restored. The caller should skip `ensure_focused_visible()` for these
    /// monitors to avoid overwriting the restored offset.
    pub(crate) fn restore_state(&mut self, snapshot: &StateSnapshot) -> HashSet<MonitorId> {
        let mut restored_monitors = HashSet::new();

        for ws_snapshot in &snapshot.workspaces {
            let monitor_id = self
                .monitors
                .iter()
                .find(|(_, m)| m.device_name == ws_snapshot.monitor_device_name)
                .map(|(&id, _)| id);

            if let Some(id) = monitor_id {
                let ws_idx = saved_workspace_slot(ws_snapshot.workspace_index);
                if let Some(ws_vec) = self.workspaces.get_mut(&id) {
                    let scale = self
                        .monitors
                        .get(&id)
                        .map(|m| m.scale_factor)
                        .unwrap_or(1.0);
                    let vw = self
                        .monitors
                        .get(&id)
                        .map(|m| m.work_area.width)
                        .unwrap_or(FALLBACK_VIEWPORT_WIDTH);
                    let params = ScaledLayoutParams::from_config(
                        &self.config.layout,
                        &self.config.appearance,
                        scale,
                        vw,
                        self.monitors.get(&id).is_none_or(|m| m.is_primary),
                    );
                    while ws_vec.len() <= ws_idx {
                        let cur_idx = ws_vec.len();
                        let mut ws = Workspace::with_directional_gaps(
                            params.gap,
                            params.outer_gap_left,
                            params.outer_gap_right,
                            params.outer_gap_top,
                            params.outer_gap_bottom,
                        );
                        params.apply_to(&mut ws, cur_idx);
                        ws.set_centering_mode(self.config.layout.centering_mode.into());
                        ws.set_center_past_edges(self.config.layout.center_past_edges);
                        ws.set_fit_unfocused(self.config.layout.fit_unfocused);
                        ws.set_single_column_full_width(
                            self.config.layout.single_column_full_width,
                        );
                        ws.set_center_columns(
                            self.config.layout.center_columns.center_columns.into(),
                        );
                        ws.set_reduce_motion(self.reduce_motion);
                        ws.set_scroll_animation(
                            self.config.animation.scroll_duration_ms,
                            self.config.animation.easing,
                        );
                        ws_vec.push(ws);
                    }
                    ws_vec[ws_idx].set_center_columns(
                        self.config.layout.center_columns.center_columns.into(),
                    );
                    ws_vec[ws_idx]
                        .set_single_column_full_width(self.config.layout.single_column_full_width);
                    for (r_idx, saved_row) in ws_snapshot.workspace.rows().iter().enumerate() {
                        ws_vec[ws_idx].set_scroll_offset_for_row(r_idx, saved_row.scroll_offset());
                    }
                    ws_vec[ws_idx].reconcile_scroll_bounds(vw);
                    restored_monitors.insert(id);
                    info!(
                        "Restored workspace state for monitor '{}' workspace {}",
                        log_text::text(&ws_snapshot.monitor_device_name),
                        ws_idx
                    );
                }
            } else {
                debug!(
                    "Skipping saved workspace for unknown monitor '{}'",
                    log_text::text(&ws_snapshot.monitor_device_name)
                );
            }
        }

        for (device_name, &ws_idx) in &snapshot.active_workspace {
            if let Some((&id, _)) = self
                .monitors
                .iter()
                .find(|(_, m)| &m.device_name == device_name)
            {
                let max_idx = self
                    .workspaces
                    .get(&id)
                    .map(|v| v.len().saturating_sub(1))
                    .unwrap_or(0);
                self.active_workspace.insert(id, ws_idx.min(max_idx));
            }
        }

        if let Some((&id, _)) = self
            .monitors
            .iter()
            .find(|(_, m)| m.device_name == snapshot.focused_monitor_name)
        {
            self.focused_monitor = id;
        }

        // Restore tab title overrides, pruning entries whose HWND is no
        // longer live. Guards against HWND reuse across daemon-offline
        // window closures: if the original window was destroyed while
        // the daemon was down, Windows can re-issue the same HWND to a
        // different process and the persisted override would silently
        // attach. The `IsWindow` check is cheap and catches the common
        // case; we don't bother with class/exe tagging.
        for (&hwnd, title) in &snapshot.tab_title_overrides {
            if leopardwm_platform_win32::is_valid_window(hwnd) {
                self.tab_title_overrides.insert(hwnd, title.clone());
            } else {
                debug!(
                    "Pruning stale tab title override for dead HWND {}: {}",
                    hwnd,
                    log_text::title(title)
                );
            }
        }

        restored_monitors
    }
}
