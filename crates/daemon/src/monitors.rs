use crate::helpers::ScaledLayoutParams;
use crate::state::*;
use leopardwm_core_layout::{Rect, Workspace};
use leopardwm_ipc::log_text;
use leopardwm_platform_win32::{MonitorId, MonitorInfo};
use std::collections::{HashMap, HashSet};
use tracing::{info, warn};

#[derive(Clone, Copy)]
struct MonitorIdentity<'a> {
    name: Option<&'a str>,
    path: Option<&'a str>,
}

pub(crate) enum AssignedSource {
    Live(MonitorId),
    Stash(String),
}

#[derive(Clone, Copy)]
enum LayoutSource<'a> {
    Live(MonitorId, MonitorIdentity<'a>),
    Stash(&'a str, MonitorIdentity<'a>),
}

impl<'a> LayoutSource<'a> {
    fn identity(self) -> MonitorIdentity<'a> {
        match self {
            Self::Live(_, identity) | Self::Stash(_, identity) => identity,
        }
    }

    fn stash(key: &'a str, stash: &'a StashedMonitorLayout) -> Self {
        let path = stash
            .monitor_path
            .as_deref()
            .filter(|path| !path.is_empty());
        let name = stash
            .device_name
            .as_deref()
            .or_else(|| path.is_none().then_some(key));
        Self::Stash(key, MonitorIdentity { name, path })
    }
}

pub(crate) struct MonitorIdentities<'a> {
    monitors: &'a [MonitorInfo],
}

impl<'a> MonitorIdentities<'a> {
    pub(crate) fn new(monitors: &'a [MonitorInfo]) -> Self {
        Self { monitors }
    }

    pub(crate) fn usable_path<'b>(&self, monitor: &'b MonitorInfo) -> Option<&'b str> {
        let path = monitor
            .monitor_path
            .as_deref()
            .filter(|path| !path.is_empty())?;
        (self
            .monitors
            .iter()
            .filter(|m| m.monitor_path.as_deref() == Some(path))
            .count()
            == 1)
            .then_some(path)
    }

    fn identity<'b>(&self, monitor: &'b MonitorInfo) -> MonitorIdentity<'b> {
        MonitorIdentity {
            name: Some(&monitor.device_name),
            path: self.usable_path(monitor),
        }
    }

    fn match_identity(&self, source: LayoutSource<'_>) -> Option<MonitorId> {
        let targets: Vec<_> = self
            .monitors
            .iter()
            .map(|monitor| self.identity(monitor))
            .collect();
        assign_monitor_sources(&targets, &[source])
            .first()
            .map(|(target, _)| self.monitors[*target].id)
    }

    pub(crate) fn match_live_identity(&self, name: &str, path: Option<&str>) -> Option<MonitorId> {
        self.match_identity(LayoutSource::Live(
            0,
            MonitorIdentity {
                name: Some(name),
                path,
            },
        ))
    }

    pub(crate) fn match_detached_identity(
        &self,
        name: &str,
        path: Option<&str>,
    ) -> Option<MonitorId> {
        self.match_identity(LayoutSource::Stash(
            "",
            MonitorIdentity {
                name: Some(name),
                path,
            },
        ))
    }

    fn assign_sources<'b>(
        &self,
        candidates: &[&MonitorInfo],
        sources: &[LayoutSource<'b>],
    ) -> HashMap<MonitorId, LayoutSource<'b>> {
        let targets: Vec<_> = candidates
            .iter()
            .map(|monitor| self.identity(monitor))
            .collect();
        assign_monitor_sources(&targets, sources)
            .into_iter()
            .map(|(target, source)| (candidates[target].id, sources[source]))
            .collect()
    }

    fn assign_added(
        &self,
        new_identities: &Self,
        added: &[&MonitorInfo],
        new_ids: &HashSet<MonitorId>,
        stashes: &HashMap<String, StashedMonitorLayout>,
    ) -> HashMap<MonitorId, AssignedSource> {
        let sources: Vec<_> = self
            .monitors
            .iter()
            .filter(|m| !new_ids.contains(&m.id))
            .map(|m| LayoutSource::Live(m.id, self.identity(m)))
            .chain(
                stashes
                    .iter()
                    .map(|(key, stash)| LayoutSource::stash(key, stash)),
            )
            .collect();
        new_identities
            .assign_sources(added, &sources)
            .into_iter()
            .map(|(id, source)| {
                let source = match source {
                    LayoutSource::Live(old_id, _) => AssignedSource::Live(old_id),
                    LayoutSource::Stash(key, _) => AssignedSource::Stash(key.to_owned()),
                };
                (id, source)
            })
            .collect()
    }

    pub(crate) fn assign_stashes(
        &self,
        candidates: &[&MonitorInfo],
        stashes: &HashMap<String, StashedMonitorLayout>,
    ) -> HashMap<MonitorId, String> {
        let sources: Vec<_> = stashes
            .iter()
            .map(|(key, stash)| LayoutSource::stash(key, stash))
            .collect();
        self.assign_sources(candidates, &sources)
            .into_iter()
            .map(|(id, source)| {
                let LayoutSource::Stash(key, _) = source else {
                    unreachable!()
                };
                (id, key.to_owned())
            })
            .collect()
    }
}

fn assign_monitor_sources(
    targets: &[MonitorIdentity<'_>],
    sources: &[LayoutSource<'_>],
) -> Vec<(usize, usize)> {
    let target_path = |i: usize| {
        let path = targets[i].path.filter(|path| !path.is_empty())?;
        (targets
            .iter()
            .filter(|target| target.path == Some(path))
            .count()
            == 1)
            .then_some(path)
    };
    let source_path = |j: usize| {
        let path = sources[j].identity().path.filter(|path| !path.is_empty())?;
        match sources[j] {
            LayoutSource::Live(..) => (sources
                .iter()
                .filter(|source| {
                    matches!(source, LayoutSource::Live(..)) && source.identity().path == Some(path)
                })
                .count()
                == 1)
                .then_some(path),
            LayoutSource::Stash(..) => Some(path),
        }
    };
    assign_pairs(
        targets.len(),
        sources.len(),
        &[
            &|i, j| {
                target_path(i)
                    .zip(source_path(j))
                    .is_some_and(|(a, b)| a == b)
            },
            &|i, j| {
                let source = sources[j].identity();
                if targets[i].name.is_none() || targets[i].name != source.name {
                    return false;
                }
                match (target_path(i), source_path(j), sources[j]) {
                    (Some(a), Some(b), LayoutSource::Live(..)) => a == b,
                    (Some(_), Some(_), LayoutSource::Stash(..)) => false,
                    _ => true,
                }
            },
            &|i, j| {
                if !matches!(sources[j], LayoutSource::Live(..))
                    || targets[i].name.is_none()
                    || targets[i].name != sources[j].identity().name
                {
                    return false;
                }
                target_path(i).zip(source_path(j)).is_some_and(|(a, b)| {
                    a != b
                        && !(0..sources.len()).any(|other| source_path(other) == Some(a))
                        && !(0..targets.len()).any(|other| target_path(other) == Some(b))
                })
            },
        ],
    )
}

fn assign_pairs(
    left_len: usize,
    right_len: usize,
    matchers: &[&dyn Fn(usize, usize) -> bool],
) -> Vec<(usize, usize)> {
    let mut used_left = vec![false; left_len];
    let mut used_right = vec![false; right_len];
    let mut pairs = Vec::new();
    for matches in matchers {
        let mut edges = Vec::new();
        let mut left_counts = vec![0; left_len];
        let mut right_counts = vec![0; right_len];
        for (i, used) in used_left.iter().enumerate() {
            if *used {
                continue;
            }
            for (j, used) in used_right.iter().enumerate() {
                if !used && matches(i, j) {
                    edges.push((i, j));
                    left_counts[i] += 1;
                    right_counts[j] += 1;
                }
            }
        }
        for (i, j) in edges {
            if left_counts[i] == 1 && right_counts[j] == 1 {
                used_left[i] = true;
                used_right[j] = true;
                pairs.push((i, j));
            }
        }
    }
    pairs
}

struct PendingMigration {
    removed_id: MonitorId,
    source_wa: Option<Rect>,
    tiled_window_ids: Vec<u64>,
    floating_windows: Vec<(u64, Rect)>,
    minimized_ids: Vec<u64>,
}

fn apply_reconciled_geometry_to_workspace(
    workspace: &mut Workspace,
    ws_idx: usize,
    params: &ScaledLayoutParams,
    source_viewport_width: i32,
    destination_viewport_width: i32,
    ensure_visible: bool,
) -> Option<f64> {
    let old_gap = workspace.gap();
    let (old_ol, old_or, _, _) = workspace.outer_gaps();
    params.apply_to(workspace, ws_idx);
    let pre_rescale_scroll = workspace.effective_scroll_offset();
    let rescaled = workspace.rescale_column_widths(
        old_gap,
        old_ol,
        old_or,
        source_viewport_width,
        destination_viewport_width,
    );
    if rescaled && ensure_visible {
        workspace.ensure_focused_visible(destination_viewport_width);
    }
    rescaled.then_some(pre_rescale_scroll)
}

pub(crate) fn apply_reconciled_geometry(
    workspaces: &mut [Workspace],
    params: &ScaledLayoutParams,
    source_viewport_width: i32,
    destination_viewport_width: i32,
) {
    for (ws_idx, workspace) in workspaces.iter_mut().enumerate() {
        apply_reconciled_geometry_to_workspace(
            workspace,
            ws_idx,
            params,
            source_viewport_width,
            destination_viewport_width,
            true,
        );
    }
}

impl AppState {
    pub(crate) fn restore_stashed_monitor_layout(
        &mut self,
        monitor: &MonitorInfo,
        mut stash: StashedMonitorLayout,
    ) -> i32 {
        let allowed: HashSet<u64> = self
            .workspaces
            .values()
            .flatten()
            .flat_map(|ws| ws.all_window_ids())
            .collect();
        let mut dropped = 0;
        for ws in &mut stash.workspaces {
            for wid in ws.all_window_ids() {
                if !allowed.contains(&wid) {
                    if ws.is_floating(wid) {
                        ws.remove_floating(wid);
                    } else {
                        let _ = ws.remove_window(wid);
                    }
                    dropped += 1;
                }
            }
            ws.set_centering_mode(self.config.layout.centering_mode.into());
            ws.set_center_past_edges(self.config.layout.center_past_edges);
            ws.set_fit_unfocused(self.config.layout.fit_unfocused);
            ws.set_single_column_full_width(self.config.layout.single_column_full_width);
            ws.set_center_columns(self.config.layout.center_columns.center_columns.into());
            ws.ensure_focused_visible(stash.source_viewport_width);
        }
        let returning: HashSet<u64> = stash
            .workspaces
            .iter()
            .flat_map(|w| w.all_window_ids())
            .collect();
        for ws_vec in self.workspaces.values_mut() {
            for ws in ws_vec {
                for &wid in &returning {
                    let _ = ws.remove_window(wid);
                    ws.remove_floating(wid);
                }
            }
        }
        let clamped = stash
            .active_workspace
            .min(stash.workspaces.len().saturating_sub(1));
        info!("Restored {} stashed workspace(s) for reconnected monitor {} ({}); dropped {} window(s)",
            stash.workspaces.len(), monitor.id, log_text::name(&monitor.device_name), dropped);
        self.workspaces.insert(monitor.id, stash.workspaces);
        self.active_workspace.insert(monitor.id, clamped);
        stash.source_viewport_width
    }

    pub(crate) fn forget_stashed_windows(&mut self, windows: &[u64]) {
        for stash in self.stashed_monitor_layouts.values_mut() {
            for ws in &mut stash.workspaces {
                for &wid in windows {
                    let _ = ws.remove_window(wid);
                    ws.remove_floating(wid);
                }
            }
        }
        self.stashed_monitor_layouts.retain(|_, stash| {
            stash
                .workspaces
                .iter()
                .any(|ws| !ws.all_window_ids().is_empty())
        });
    }

    fn rekey_live_workspaces(&mut self, remap: &HashMap<MonitorId, MonitorId>) {
        let mut workspaces = HashMap::new();
        let mut active = HashMap::new();
        let mut previous = HashMap::new();
        for (&old_id, &new_id) in remap {
            if let Some(ws) = self.workspaces.remove(&old_id) {
                workspaces.insert(new_id, ws);
            }
            if let Some(idx) = self.active_workspace.remove(&old_id) {
                active.insert(new_id, idx);
            }
            if let Some(idx) = self.previous_workspace.remove(&old_id) {
                previous.insert(new_id, idx);
            }
        }
        self.workspaces.extend(workspaces);
        self.active_workspace.extend(active);
        self.previous_workspace.extend(previous);
        if let Some(&new_id) = remap.get(&self.focused_monitor) {
            self.focused_monitor = new_id;
        }
    }

    fn apply_pending_migrations(
        &mut self,
        primary: MonitorId,
        primary_active_idx: usize,
        pending_migrations: Vec<PendingMigration>,
        rescaled_viewport: Option<(i32, f64)>,
    ) {
        let target_wa = self.monitors.get(&primary).map(|m| m.work_area);
        let Some(primary_ws) = self
            .workspaces
            .get_mut(&primary)
            .and_then(|v| v.get_mut(primary_active_idx))
        else {
            return;
        };
        let mut migrated_tiled = false;
        for migration in pending_migrations {
            for window_id in &migration.tiled_window_ids {
                match primary_ws.insert_window(*window_id, None) {
                    Ok(_) => migrated_tiled = true,
                    Err(e) => warn!("Failed to migrate tiled window {}: {}", window_id, e),
                }
            }
            for (wid, rect) in &migration.floating_windows {
                let translated = match (migration.source_wa, target_wa) {
                    (Some(src), Some(tgt)) => {
                        let dx = tgt.x - src.x;
                        let dy = tgt.y - src.y;
                        let max_x = (tgt.x + tgt.width - rect.width).max(tgt.x);
                        let max_y = (tgt.y + tgt.height - rect.height).max(tgt.y);
                        Rect::new(
                            (rect.x + dx).clamp(tgt.x, max_x),
                            (rect.y + dy).clamp(tgt.y, max_y),
                            rect.width,
                            rect.height,
                        )
                    }
                    _ => *rect,
                };
                if let Err(e) = primary_ws.add_floating(*wid, translated) {
                    warn!("Failed to migrate floating window {}: {}", wid, e);
                }
            }
            for wid in &migration.minimized_ids {
                primary_ws.mark_minimized(*wid);
            }
            info!(
                "Migrated {} tiled + {} floating windows from removed monitor {} to primary",
                migration.tiled_window_ids.len(),
                migration.floating_windows.len(),
                migration.removed_id
            );
        }
        if let Some((viewport_width, pre_rescale_scroll)) = rescaled_viewport {
            if migrated_tiled {
                primary_ws.set_scroll_offset(pre_rescale_scroll);
                primary_ws.reconcile_scroll_bounds(viewport_width);
            }
            primary_ws.ensure_focused_visible(viewport_width);
        }
    }

    pub(crate) fn reconcile_monitors(&mut self, new_monitors: Vec<MonitorInfo>) {
        let old_monitors: Vec<_> = self.monitors.values().cloned().collect();
        let old_identities = MonitorIdentities::new(&old_monitors);
        let new_identities = MonitorIdentities::new(&new_monitors);
        let new_ids: HashSet<MonitorId> = new_monitors.iter().map(|m| m.id).collect();
        let old_ids: HashSet<MonitorId> = self.monitors.keys().copied().collect();
        let old_viewport_widths: HashMap<MonitorId, i32> = self
            .monitors
            .iter()
            .map(|(&id, monitor)| (id, monitor.work_area.width))
            .collect();
        let mut source_viewport_widths: HashMap<MonitorId, i32> = new_monitors
            .iter()
            .filter_map(|monitor| {
                old_viewport_widths
                    .get(&monitor.id)
                    .map(|&width| (monitor.id, width))
            })
            .collect();

        let added: Vec<_> = new_monitors
            .iter()
            .filter(|m| !old_ids.contains(&m.id))
            .collect();
        let assignments = old_identities.assign_added(
            &new_identities,
            &added,
            &new_ids,
            &self.stashed_monitor_layouts,
        );
        self.update_ignore_monitor_identities(&new_monitors, &assignments);

        // Re-key live layouts when only monitor handles or names changed.
        if new_ids != old_ids && new_monitors.len() == self.monitors.len() {
            let mut remap: HashMap<_, _> =
                old_ids.intersection(&new_ids).map(|&id| (id, id)).collect();
            for (&new_id, source) in &assignments {
                if let AssignedSource::Live(old_id) = source {
                    remap.insert(*old_id, new_id);
                }
            }

            if remap.len() == self.monitors.len()
                && assignments
                    .values()
                    .all(|source| matches!(source, AssignedSource::Live(_)))
            {
                info!(
                    "Monitor handles changed without topology change — re-keying {} workspace(s)",
                    remap.len()
                );
                for (&old_id, &new_id) in &remap {
                    if let Some(&source_width) = old_viewport_widths.get(&old_id) {
                        source_viewport_widths.insert(new_id, source_width);
                    }
                }
                self.rekey_live_workspaces(&remap);
                self.monitors = new_monitors.into_iter().map(|m| (m.id, m)).collect();
                // Re-apply scaled gaps in case DPI or work area changed
                for (&monitor_id, ws_vec) in self.workspaces.iter_mut() {
                    let scale = self
                        .monitors
                        .get(&monitor_id)
                        .map(|m| m.scale_factor)
                        .unwrap_or(1.0);
                    let viewport_width = self
                        .monitors
                        .get(&monitor_id)
                        .map(|m| m.work_area.width)
                        .unwrap_or(FALLBACK_VIEWPORT_WIDTH);
                    let params = ScaledLayoutParams::from_config(
                        &self.config.layout,
                        &self.config.appearance,
                        scale,
                        viewport_width,
                        self.monitors.get(&monitor_id).is_none_or(|m| m.is_primary),
                    );
                    let source_viewport_width = source_viewport_widths
                        .get(&monitor_id)
                        .copied()
                        .unwrap_or(viewport_width);
                    apply_reconciled_geometry(
                        ws_vec,
                        &params,
                        source_viewport_width,
                        viewport_width,
                    );
                }
                return;
            }
        }

        let primary_id = new_monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| new_monitors.first())
            .map(|m| m.id);

        // Handle added monitors - create new workspaces FIRST so migration
        // targets exist even when all old monitors are replaced with new ones.
        for monitor in &new_monitors {
            if !old_ids.contains(&monitor.id) {
                if let Some(stash) = assignments
                    .get(&monitor.id)
                    .and_then(|source| match source {
                        AssignedSource::Stash(key) => self.stashed_monitor_layouts.remove(key),
                        AssignedSource::Live(_) => None,
                    })
                {
                    let source_width = self.restore_stashed_monitor_layout(monitor, stash);
                    source_viewport_widths.insert(monitor.id, source_width);
                    continue;
                }
                // Same-pass handle change: the same physical monitor is being
                // removed elsewhere in this reconcile with a
                // different HMONITOR. Adopt its live layout directly instead of
                // recreating it, generalizing the count-unchanged re-key branch to
                // the count-changed case (e.g. a dock event that also adds a
                // monitor). The removed loop then finds nothing to migrate for it.
                if let Some(&AssignedSource::Live(old_id)) = assignments.get(&monitor.id) {
                    if let Some(ws) = self.workspaces.remove(&old_id) {
                        if let Some(&source_width) = old_viewport_widths.get(&old_id) {
                            source_viewport_widths.insert(monitor.id, source_width);
                        }
                        let idx = self.active_workspace.remove(&old_id).unwrap_or(0);
                        if let Some(previous) = self.previous_workspace.remove(&old_id) {
                            self.previous_workspace.insert(monitor.id, previous);
                        }
                        let clamped = idx.min(ws.len().saturating_sub(1));
                        if self.focused_monitor == old_id {
                            self.focused_monitor = monitor.id;
                        }
                        info!(
                            "Adopted live layout from monitor {} to {} ({}) across a handle change",
                            old_id,
                            monitor.id,
                            log_text::name(&monitor.device_name)
                        );
                        self.workspaces.insert(monitor.id, ws);
                        self.active_workspace.insert(monitor.id, clamped);
                        continue;
                    }
                }
                source_viewport_widths.insert(monitor.id, monitor.work_area.width);
                let params = ScaledLayoutParams::from_config(
                    &self.config.layout,
                    &self.config.appearance,
                    monitor.scale_factor,
                    monitor.work_area.width,
                    monitor.is_primary,
                );
                let mut workspace = Workspace::with_directional_gaps(
                    params.gap,
                    params.outer_gap_left,
                    params.outer_gap_right,
                    params.outer_gap_top,
                    params.outer_gap_bottom,
                );
                params.apply_to(&mut workspace, 0);
                workspace.set_centering_mode(self.config.layout.centering_mode.into());
                workspace.set_center_past_edges(self.config.layout.center_past_edges);
                workspace.set_fit_unfocused(self.config.layout.fit_unfocused);
                workspace.set_single_column_full_width(self.config.layout.single_column_full_width);
                workspace
                    .set_center_columns(self.config.layout.center_columns.center_columns.into());
                workspace.set_reduce_motion(self.reduce_motion);
                workspace.set_scroll_animation(
                    self.config.animation.scroll_duration_ms,
                    self.config.animation.easing,
                );
                self.workspaces.insert(monitor.id, vec![workspace]);
                self.active_workspace.insert(monitor.id, 0);
                info!("Created workspace for new monitor {}", monitor.id);
            }
        }

        let mut pending_migrations = Vec::new();

        for removed_id in old_ids.difference(&new_ids) {
            let identity = self.monitors.get(removed_id).map(|m| {
                (
                    m.device_name.clone(),
                    old_identities.usable_path(m).map(str::to_owned),
                )
            });
            let source_wa = self.monitors.get(removed_id).map(|m| m.work_area);
            let source_viewport_width = old_viewport_widths[removed_id];
            let active_idx = self.active_workspace.get(removed_id).copied().unwrap_or(0);
            if let Some(old_ws_vec) = self.workspaces.remove(removed_id) {
                let mut tiled_window_ids = Vec::new();
                let mut floating_windows = Vec::new();
                let mut minimized_ids = Vec::new();
                for old_workspace in &old_ws_vec {
                    for row in old_workspace.rows() {
                        for col in row.columns() {
                            for &wid in col.windows() {
                                tiled_window_ids.push(wid);
                                if old_workspace.is_minimized(wid) {
                                    minimized_ids.push(wid);
                                }
                            }
                        }
                    }
                    for fw in old_workspace.floating_windows() {
                        floating_windows.push((fw.id, fw.rect));
                        if old_workspace.is_minimized(fw.id) {
                            minimized_ids.push(fw.id);
                        }
                    }
                }
                if primary_id.is_some() {
                    pending_migrations.push(PendingMigration {
                        removed_id: *removed_id,
                        source_wa,
                        tiled_window_ids,
                        floating_windows,
                        minimized_ids,
                    });
                }
                // Migrated windows stay on primary until this monitor returns.
                if let Some((name, path)) = identity {
                    let owned: HashSet<u64> = self
                        .stashed_monitor_layouts
                        .values()
                        .flat_map(|stash| &stash.workspaces)
                        .flat_map(|ws| ws.all_window_ids())
                        .collect();
                    let mut stashed_ws = old_ws_vec;
                    for ws in &mut stashed_ws {
                        for wid in ws.all_window_ids() {
                            if owned.contains(&wid) {
                                let _ = ws.remove_window(wid);
                                ws.remove_floating(wid);
                            }
                        }
                    }
                    if stashed_ws.iter().any(|ws| !ws.all_window_ids().is_empty()) {
                        self.stashed_monitor_layouts.insert(
                            path.clone().unwrap_or_else(|| name.clone()),
                            StashedMonitorLayout {
                                device_name: Some(name),
                                monitor_path: path,
                                workspaces: stashed_ws,
                                active_workspace: active_idx,
                                source_viewport_width,
                            },
                        );
                    }
                }
            }
            self.active_workspace.remove(removed_id);
            self.previous_workspace.remove(removed_id);
            self.monitors.remove(removed_id);
        }

        self.monitors = new_monitors.into_iter().map(|m| (m.id, m)).collect();

        let primary_active_idx = primary_id.map(|primary| self.active_workspace_idx(primary));
        let mut primary_active_rescaled_scroll = None;
        let mut primary_viewport_width = None;

        // Re-apply scaled gaps to ALL existing workspaces — monitor DPI or work
        // area may have changed even if the monitor ID stayed the same (e.g.,
        // Windows scaling change, or work area resize from taskbar move).
        for (&monitor_id, ws_vec) in self.workspaces.iter_mut() {
            let scale = self
                .monitors
                .get(&monitor_id)
                .map(|m| m.scale_factor)
                .unwrap_or(1.0);
            let viewport_width = self
                .monitors
                .get(&monitor_id)
                .map(|m| m.work_area.width)
                .unwrap_or(FALLBACK_VIEWPORT_WIDTH);
            let params = ScaledLayoutParams::from_config(
                &self.config.layout,
                &self.config.appearance,
                scale,
                viewport_width,
                self.monitors.get(&monitor_id).is_none_or(|m| m.is_primary),
            );

            let source_viewport_width = source_viewport_widths
                .get(&monitor_id)
                .copied()
                .unwrap_or(viewport_width);
            let is_primary = Some(monitor_id) == primary_id;
            if is_primary {
                primary_viewport_width = Some(viewport_width);
            }
            for (ws_idx, workspace) in ws_vec.iter_mut().enumerate() {
                let is_primary_active = is_primary && Some(ws_idx) == primary_active_idx;
                let rescaled_scroll = apply_reconciled_geometry_to_workspace(
                    workspace,
                    ws_idx,
                    &params,
                    source_viewport_width,
                    viewport_width,
                    !is_primary_active,
                );
                if is_primary_active {
                    if let Some(pre_rescale_scroll) = rescaled_scroll {
                        primary_active_rescaled_scroll = Some(pre_rescale_scroll);
                    }
                }
            }
        }

        // Insert migrated windows only after resident geometry is updated to
        // the incoming primary so tiled columns receive default_column_width
        // once and floating windows translate into the incoming work area.
        if let (Some(primary), Some(primary_active_idx)) = (primary_id, primary_active_idx) {
            self.apply_pending_migrations(
                primary,
                primary_active_idx,
                pending_migrations,
                primary_viewport_width.zip(primary_active_rescaled_scroll),
            );
        }

        if !self.monitors.contains_key(&self.focused_monitor) {
            self.focused_monitor = primary_id.unwrap_or(0);
        }
    }

    /// Resync minimized flags and park inactive-workspace windows for startup and resume.
    /// Pause still resyncs but skips parking and fullscreen observation.
    pub(crate) fn prepare_inactive_workspace_windows(&mut self) {
        self.resync_minimized_from_os();
        self.park_inactive_workspace_windows();
    }

    pub(crate) fn park_inactive_workspace_windows(&mut self) {
        // Shutdown recovers parked windows; apply_layout only places active workspaces.
        let mut inactive_windows = Vec::new();
        for (&monitor, workspaces) in &self.workspaces {
            let active = self.active_workspace_idx(monitor);
            for (index, workspace) in workspaces.iter().enumerate() {
                if index != active {
                    inactive_windows.extend(workspace.all_window_ids());
                }
            }
        }
        for wid in inactive_windows {
            self.park_inactive_workspace_window(wid);
        }
    }

    pub(crate) fn park_inactive_workspace_window(&mut self, wid: u64) -> bool {
        if self.paused
            || self
                .find_window_workspace(wid)
                .is_some_and(|(monitor, index)| self.workspaces[&monitor][index].is_minimized(wid))
            || self.is_application_fullscreen(wid)
        {
            return false;
        }
        if let Some(session) = self.observe_current_application_fullscreen(wid) {
            self.application_fullscreen.insert(wid, session);
            return false;
        }
        #[cfg(test)]
        {
            self.inactive_workspace_park_requests.push(wid);
            if !self.injected_native_offscreen_enabled {
                return true;
            }
        }
        if let Err(e) = leopardwm_platform_win32::queue_window_offscreen(wid) {
            warn!("Failed to park inactive workspace window {:#x}: {}", wid, e);
            return false;
        }
        true
    }

    /// Reconcile every managed window's minimized flag with the OS.
    ///
    /// A monitor sleep/wake cycle desyncs this: a stashed workspace restored on
    /// wake carries the pre-sleep minimized state, but Windows un-minimizes the
    /// windows when the monitor returns and those restore events land on the
    /// migrated copies (on the primary), which are then discarded. The result is
    /// a window that is visible on screen but still flagged minimized, so it is
    /// never tiled. The stale flag also persists in saved layout state across a
    /// restart, so this runs both after a display-change reconcile and once at
    /// startup, before the first layout is applied.
    pub(crate) fn resync_minimized_from_os(&mut self) {
        self.resync_minimized_with(leopardwm_platform_win32::window_minimized_state);
    }

    pub(crate) fn resync_minimized_with(&mut self, os_minimized: impl Fn(u64) -> Option<bool>) {
        for ws_vec in self.workspaces.values_mut() {
            for ws in ws_vec.iter_mut() {
                for wid in ws.all_window_ids() {
                    match os_minimized(wid) {
                        Some(true) if !ws.is_minimized(wid) => {
                            ws.mark_minimized(wid);
                        }
                        Some(false) if ws.is_minimized(wid) => {
                            ws.mark_restored(wid);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    /// Move the focused window to another monitor using an all-or-nothing update.
    pub(crate) fn move_focused_window_to_monitor_transactional(
        &mut self,
        target_monitor: MonitorId,
    ) -> std::result::Result<Option<u64>, String> {
        let Some(window_id) = self.workspace_move_target() else {
            return Ok(None);
        };
        self.move_window_to_monitor_transactional(window_id, target_monitor)
    }

    /// Move a window on the focused monitor's active workspace to another monitor.
    ///
    /// The source and target workspaces are mutated on cloned snapshots first and
    /// committed only if both remove and insert operations succeed.
    pub(crate) fn move_window_to_monitor_transactional(
        &mut self,
        window_id: u64,
        target_monitor: MonitorId,
    ) -> std::result::Result<Option<u64>, String> {
        let source_monitor = self.focused_monitor;
        if source_monitor == target_monitor {
            return Ok(None);
        }
        let src_idx = self.active_workspace_idx(source_monitor);
        let tgt_idx = self.active_workspace_idx(target_monitor);

        let Some(source_ws_vec) = self.workspaces.get(&source_monitor) else {
            return Err(format!(
                "Source workspace missing for monitor {}",
                source_monitor
            ));
        };
        let Some(mut source_workspace) = source_ws_vec.get(src_idx).cloned() else {
            return Err(format!(
                "Source workspace index {} missing for monitor {}",
                src_idx, source_monitor
            ));
        };
        let Some(target_ws_vec) = self.workspaces.get(&target_monitor) else {
            return Err(format!(
                "Target workspace missing for monitor {}",
                target_monitor
            ));
        };
        let Some(mut target_workspace) = target_ws_vec.get(tgt_idx).cloned() else {
            return Err(format!(
                "Target workspace index {} missing for monitor {}",
                tgt_idx, target_monitor
            ));
        };

        let is_floating = source_workspace.is_floating(window_id);
        if is_floating {
            let rect = source_workspace
                .floating_windows()
                .iter()
                .find(|f| f.id == window_id)
                .map(|f| f.rect)
                .unwrap_or(leopardwm_core_layout::Rect::new(0, 0, 800, 600));
            let translated_rect = match (
                self.monitors.get(&source_monitor),
                self.monitors.get(&target_monitor),
            ) {
                (Some(src_mon), Some(tgt_mon)) => {
                    let dx = tgt_mon.work_area.x - src_mon.work_area.x;
                    let dy = tgt_mon.work_area.y - src_mon.work_area.y;
                    let max_x = (tgt_mon.work_area.x + tgt_mon.work_area.width - rect.width)
                        .max(tgt_mon.work_area.x);
                    let max_y = (tgt_mon.work_area.y + tgt_mon.work_area.height - rect.height)
                        .max(tgt_mon.work_area.y);
                    leopardwm_core_layout::Rect::new(
                        (rect.x + dx).clamp(tgt_mon.work_area.x, max_x),
                        (rect.y + dy).clamp(tgt_mon.work_area.y, max_y),
                        rect.width,
                        rect.height,
                    )
                }
                _ => rect,
            };
            source_workspace.remove_floating(window_id);
            target_workspace
                .add_floating(window_id, translated_rect)
                .map_err(|e| format!("Failed to add floating window to target: {}", e))?;
        } else {
            source_workspace
                .remove_window(window_id)
                .map_err(|e| format!("Failed to remove window: {}", e))?;
            target_workspace
                .insert_window(window_id, None)
                .map_err(|e| format!("Failed to add window to target: {}", e))?;
        }

        let target_viewport = self.viewport_width_for(target_monitor);
        if !is_floating {
            target_workspace.ensure_focused_visible(target_viewport);
            source_workspace.reconcile_scroll_bounds(self.viewport_width_for(source_monitor));
        }

        self.workspaces.get_mut(&source_monitor).unwrap()[src_idx] = source_workspace;
        self.workspaces.get_mut(&target_monitor).unwrap()[tgt_idx] = target_workspace;
        self.forget_stashed_windows(&[window_id]);
        self.focused_monitor = target_monitor;
        Ok(Some(window_id))
    }

    pub(crate) fn move_focused_column_to_monitor_transactional(
        &mut self,
        target_monitor: MonitorId,
        insert_at_start: bool,
    ) -> std::result::Result<Option<u64>, String> {
        let source_monitor = self.focused_monitor;
        if source_monitor == target_monitor {
            return Ok(None);
        }
        let src_idx = self.active_workspace_idx(source_monitor);
        let tgt_idx = self.active_workspace_idx(target_monitor);
        let mut source = self
            .workspaces
            .get(&source_monitor)
            .and_then(|workspaces| workspaces.get(src_idx))
            .cloned()
            .ok_or_else(|| format!("Source workspace missing for monitor {}", source_monitor))?;
        let mut target = self
            .workspaces
            .get(&target_monitor)
            .and_then(|workspaces| workspaces.get(tgt_idx))
            .cloned()
            .ok_or_else(|| format!("Target workspace missing for monitor {}", target_monitor))?;

        let Some(focused) = source.focused_window() else {
            return Ok(None);
        };
        let source_row = source.focused_row();
        let column_index = source.focused_column_index();
        let column = &source.columns_for_row(source_row)[column_index];
        let moved_windows = column.windows().to_vec();
        let minimized: Vec<_> = column
            .windows()
            .iter()
            .copied()
            .filter(|&window| source.is_minimized(window))
            .collect();
        if column
            .windows()
            .iter()
            .any(|&window| target.contains_window(window))
        {
            return Err("Target workspace already contains a moved window".to_string());
        }
        let column = source
            .remove_column_for_transfer(source_row, column_index)
            .ok_or_else(|| "Focused column missing from source workspace".to_string())?;
        let target_row = target.focused_row();
        let index = if insert_at_start {
            0
        } else {
            target.columns_for_row(target_row).len()
        };
        target.insert_column_at_row(column, target_row, index);
        for window in minimized {
            target.mark_minimized(window);
        }
        target
            .focus_window(focused)
            .map_err(|e| format!("Failed to focus moved window: {}", e))?;
        target.ensure_focused_visible(self.viewport_width_for(target_monitor));
        source.reconcile_scroll_bounds(self.viewport_width_for(source_monitor));

        self.workspaces.get_mut(&source_monitor).unwrap()[src_idx] = source;
        self.workspaces.get_mut(&target_monitor).unwrap()[tgt_idx] = target;
        self.forget_stashed_windows(&moved_windows);
        self.focused_monitor = target_monitor;
        Ok(Some(focused))
    }

    /// The layout viewport for a monitor: its full work area. Single source of
    /// truth for the rect fed into `compute_placements*`; columns fill the work
    /// area edge to edge with no shared-edge inset.
    pub(crate) fn layout_viewport(&self, monitor_id: MonitorId) -> Rect {
        self.monitors
            .get(&monitor_id)
            .map(|m| m.work_area)
            .unwrap_or_else(|| Rect::new(0, 0, FALLBACK_VIEWPORT_WIDTH, FALLBACK_VIEWPORT_HEIGHT))
    }
}

#[cfg(test)]
mod identity_assignment_tests {
    use super::{assign_monitor_sources, LayoutSource, MonitorIdentity};

    fn permutations(size: usize) -> Vec<Vec<usize>> {
        fn visit(values: &mut [usize], index: usize, result: &mut Vec<Vec<usize>>) {
            if index == values.len() {
                result.push(values.to_vec());
                return;
            }
            for next in index..values.len() {
                values.swap(index, next);
                visit(values, index + 1, result);
                values.swap(index, next);
            }
        }
        let mut result = Vec::new();
        visit(&mut (0..size).collect::<Vec<_>>(), 0, &mut result);
        result
    }

    fn identity(name: &'static str, path: Option<&'static str>) -> MonitorIdentity<'static> {
        MonitorIdentity {
            name: Some(name),
            path,
        }
    }

    #[test]
    fn assignment_is_invariant_under_all_input_permutations() {
        let cases = [
            (
                "live path beats stash name",
                vec![identity("DISPLAY9", Some("p")), identity("other", None)],
                vec![
                    LayoutSource::Stash("legacy", identity("DISPLAY9", None)),
                    LayoutSource::Live(2, identity("DISPLAY2", Some("p"))),
                ],
                vec![(0, 1)],
            ),
            (
                "stash path beats live name",
                vec![identity("DISPLAY9", Some("p")), identity("other", None)],
                vec![
                    LayoutSource::Live(2, identity("DISPLAY9", None)),
                    LayoutSource::Stash("p", identity("DISPLAY2", Some("p"))),
                ],
                vec![(0, 1)],
            ),
            (
                "two same-name stashes",
                vec![identity("DISPLAY2", None), identity("other", None)],
                vec![
                    LayoutSource::Stash("p", identity("DISPLAY2", Some("p"))),
                    LayoutSource::Stash("q", identity("DISPLAY2", Some("q"))),
                ],
                vec![],
            ),
            (
                "same-name stash and live",
                vec![identity("DISPLAY2", None), identity("other", None)],
                vec![
                    LayoutSource::Live(2, identity("DISPLAY2", Some("p"))),
                    LayoutSource::Stash("q", identity("DISPLAY2", Some("q"))),
                ],
                vec![],
            ),
            (
                "different known live paths fall back to name",
                vec![identity("DISPLAY2", Some("p")), identity("other", None)],
                vec![
                    LayoutSource::Live(2, identity("DISPLAY2", Some("q"))),
                    LayoutSource::Stash("r", identity("DISPLAY2", Some("r"))),
                ],
                vec![(0, 0)],
            ),
            (
                "legacy stash name",
                vec![identity("DISPLAY2", Some("p")), identity("other", None)],
                vec![
                    LayoutSource::Stash("DISPLAY2", identity("DISPLAY2", None)),
                    LayoutSource::Live(3, identity("unrelated", None)),
                ],
                vec![(0, 0)],
            ),
            (
                "shared target path uses names",
                vec![
                    identity("DISPLAY2", Some("shared")),
                    identity("DISPLAY3", Some("shared")),
                ],
                vec![
                    LayoutSource::Stash("p", identity("DISPLAY2", Some("p"))),
                    LayoutSource::Stash("q", identity("DISPLAY3", Some("q"))),
                ],
                vec![(0, 0), (1, 1)],
            ),
            (
                "shared live path uses names",
                vec![
                    identity("DISPLAY2", Some("p")),
                    identity("DISPLAY3", Some("q")),
                ],
                vec![
                    LayoutSource::Live(2, identity("DISPLAY2", Some("shared"))),
                    LayoutSource::Live(3, identity("DISPLAY3", Some("shared"))),
                ],
                vec![(0, 0), (1, 1)],
            ),
        ];
        for (label, targets, sources, expected) in cases {
            for target_order in permutations(targets.len()) {
                for source_order in permutations(sources.len()) {
                    let ordered_targets: Vec<_> =
                        target_order.iter().map(|&i| targets[i]).collect();
                    let ordered_sources: Vec<_> =
                        source_order.iter().map(|&i| sources[i]).collect();
                    let mut actual: Vec<_> =
                        assign_monitor_sources(&ordered_targets, &ordered_sources)
                            .into_iter()
                            .map(|(i, j)| (target_order[i], source_order[j]))
                            .collect();
                    actual.sort_unstable();
                    assert_eq!(
                        actual, expected,
                        "case={label}, targets={target_order:?}, sources={source_order:?}"
                    );
                }
            }
        }
    }
}
