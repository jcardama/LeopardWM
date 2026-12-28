use crate::config::{self, Config};
use crate::event_handler::AdmitOutcome;
use crate::layout_apply::LayoutApplyOutcome;
use crate::state::{
    AppState, DragHintAction, DragPreviewMode, DragState, MoveOrigin, RecentlyHiddenEntry,
    ResizeAnimationRequest, StashedMonitorLayout, TestApplyPlacementsBehavior,
    TestApplyPlacementsOutcome, TestApplyPlacementsStep,
};
use crate::temporary_ignore::{IdentityReadError, IdleLayoutReapply};
use leopardwm_core_layout::{Rect, Visibility};
use leopardwm_ipc::{IpcCommand, IpcResponse};
use leopardwm_platform_win32::{
    ManageBlock, MonitorInfo, PlacementLanding, WindowEvent, WindowInfo,
};
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

fn state() -> AppState {
    AppState::new_with_config(
        Config::default(),
        vec![MonitorInfo {
            monitor_path: None,
            id: 1,
            rect: Rect::new(0, 0, 1920, 1080),
            work_area: Rect::new(0, 0, 1920, 1040),
            is_primary: true,
            device_name: "DISPLAY1".to_string(),
            scale_factor: 1.0,
        }],
    )
}

fn info(hwnd: u64, title: &str, class_name: &str, process_id: u32) -> WindowInfo {
    WindowInfo {
        hwnd,
        title: title.to_string(),
        class_name: class_name.to_string(),
        process_id,
        rect: Rect::new(100, 100, 800, 600),
        visible: true,
    }
}

fn inject(state: &mut AppState, hwnd: u64, title: &str, class_name: &str, process_id: u32) {
    state
        .injected_window_info
        .insert(hwnd, info(hwnd, title, class_name, process_id));
}

fn set_foreground(state: &mut AppState, hwnd: u64) {
    state.injected_foreground_hwnd = Some(Some(hwnd));
    state.injected_foreground_is_valid = Some(true);
}

fn managed_state() -> AppState {
    let mut state = state();
    inject(&mut state, 10, "Tiled", "TiledClass", 1010);
    inject(&mut state, 20, "Floating", "FloatingClass", 1020);
    inject(&mut state, 30, "Other", "OtherClass", 1030);
    state
        .focused_workspace_mut()
        .unwrap()
        .insert_window(10, None)
        .unwrap();
    state
        .focused_workspace_mut()
        .unwrap()
        .add_floating(20, Rect::new(20, 20, 400, 300))
        .unwrap();
    state.ensure_workspace_exists(1, 2);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(30, None)
        .unwrap();
    state
}

fn ignore_foreground(state: &mut AppState, hwnd: u64) {
    set_foreground(state, hwnd);
    assert!(
        matches!(
            state.handle_command(IpcCommand::ToggleIgnore),
            IpcResponse::Ok
        ),
        "toggle-ignore out should succeed for {hwnd}"
    );
    assert!(state.temporary_ignores.contains_key(&hwnd));
    assert!(state.find_window_workspace(hwnd).is_none());
}

fn error_message(response: IpcResponse) -> String {
    match response {
        IpcResponse::Error { message } => message,
        other => panic!("expected error, got {other:?}"),
    }
}

fn in_membership_drag(hwnd: u64) -> DragState {
    DragState {
        hwnd,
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
        preview_reorders: None,
        removed_from_source: false,
        preview_mode: DragPreviewMode::None,
        target_column_peers: Vec::new(),
        source_column_peers: Vec::new(),
        source_column_snapshot: None,
        source_fallback_tab: None,
        source_maximized_column: None,
        source_single_column_manual: false,
        source_left_neighbor: None,
        source_column_width: None,
        source_manual_width: false,
        reorder_highlight_active: false,
    }
}

fn seed_resize_session(state: &mut AppState, hwnd: u64) {
    state.resize_hwnd = Some(hwnd);
    state.resize_preview_target = Some(Rect::new(0, 0, 800, 600));
    state.resize_preview_display_rect = Some(Rect::new(0, 0, 800, 600));
    state.pending_resize_animation = Some(ResizeAnimationRequest {
        start_rect: Rect::new(0, 0, 800, 600),
        target_rect: Rect::new(0, 0, 960, 600),
    });
    state.last_resize_hint_update = Some(Instant::now());
    state.pending_drag_hint = Some(DragHintAction::ShowGhost {
        rect: Rect::new(0, 0, 800, 600),
    });
    state.resize_preview_cancel.store(false, Ordering::Relaxed);
}

fn record_peer_placements(state: &mut AppState) {
    state.paused = false;
    state.reduce_motion = true;
    state.injected_apply_placements_behavior = Some(TestApplyPlacementsBehavior::Scripted(vec![
        TestApplyPlacementsStep {
            delay: Duration::ZERO,
            outcome: TestApplyPlacementsOutcome::Succeed {
                landings: vec![PlacementLanding {
                    window_id: 20,
                    requested_rect: Rect::new(20, 20, 400, 300),
                    requested_visibility: Visibility::Visible,
                    actual_visible_rect: Some(Rect::new(20, 20, 400, 300)),
                    actual_outer_rect: Some(Rect::new(20, 20, 400, 300)),
                    failed: false,
                    unreadable: false,
                    measurement_deferred: false,
                    submitted_outer_rect: None,
                    used_frame_insets: None,
                    actual_visible_from_dwm: false,
                }],
            },
        },
    ]));
}

fn placement_batches_contain(state: &AppState, hwnd: u64) -> bool {
    state
        .injected_apply_placements_batches
        .lock()
        .unwrap()
        .iter()
        .any(|batch| batch.contains(&hwnd))
}

fn last_placement_batch(state: &AppState) -> Vec<u64> {
    state
        .injected_apply_placements_batches
        .lock()
        .unwrap()
        .last()
        .cloned()
        .unwrap_or_default()
}

fn consume_idle_until_settled(state: &mut AppState) -> IdleLayoutReapply {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match state.try_consume_idle_layout_reapply() {
            IdleLayoutReapply::Waiting => {
                assert!(
                    Instant::now() < deadline,
                    "idle layout reapply stayed Waiting"
                );
                std::thread::yield_now();
            }
            outcome => return outcome,
        }
    }
}

fn seed_recycled_lifetime_caches(state: &mut AppState, hwnd: u64) {
    state.overview_icon_cache.insert(hwnd, Some(0x1234));
    state.move_origins.insert(
        hwnd,
        MoveOrigin {
            monitor: 1,
            ws_idx: 0,
            row: 0,
            column: 0,
            sibling: None,
        },
    );
    state.move_origins.insert(
        20,
        MoveOrigin {
            monitor: 1,
            ws_idx: 0,
            row: 0,
            column: 0,
            sibling: Some(hwnd),
        },
    );
    let mut stale_workspace = state.focused_workspace().unwrap().clone();
    stale_workspace.insert_window(hwnd, None).unwrap();
    state.stashed_monitor_layouts.insert(
        "STALE".into(),
        StashedMonitorLayout {
            device_name: None,
            monitor_path: None,
            workspaces: vec![stale_workspace],
            active_workspace: 0,
            source_viewport_width: 1920,
        },
    );
}

fn assert_recycled_lifetime_caches_cleared(state: &AppState, hwnd: u64) {
    assert!(!state.overview_icon_cache.contains_key(&hwnd));
    assert!(!state.move_origins.contains_key(&hwnd));
    assert_eq!(state.move_origins.get(&20).unwrap().sibling, None);
    assert!(state.stashed_monitor_layouts.values().all(|layout| layout
        .workspaces
        .iter()
        .all(|workspace| !workspace.contains_window(hwnd))));
}

#[test]
fn toggle_ignore_uses_actual_foreground_not_cached_focus() {
    let mut state = managed_state();
    state.previous_focused_hwnd = Some(10);
    set_foreground(&mut state, 20);

    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(state.find_window_workspace(10).is_some());
    assert!(state.find_window_workspace(20).is_none());
    assert!(state.temporary_ignores.contains_key(&20));
    assert!(!state.temporary_ignores.contains_key(&10));
}

#[test]
fn toggle_ignore_rejects_missing_or_invalid_foreground() {
    let mut state = managed_state();
    state.injected_foreground_hwnd = Some(None);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("No foreground window"));

    state.injected_foreground_hwnd = Some(Some(10));
    state.injected_foreground_is_valid = Some(false);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("not valid"));
}

#[test]
fn tiled_and_floating_toggle_out_and_back() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.temporary_ignores.contains_key(&10));
    assert!(!state.focused_workspace().unwrap().is_floating(10));

    ignore_foreground(&mut state, 20);
    set_foreground(&mut state, 20);
    state.config.window_rules.push(config::WindowRule {
        match_class: Some("FloatingClass".to_string()),
        action: config::WindowAction::Float,
        ..Default::default()
    });
    state.compiled_rules = state.config.compile_window_rules();
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(state.focused_workspace().unwrap().is_floating(20));
    assert!(!state.temporary_ignores.contains_key(&20));
}

fn disconnected_monitor_with_ignored_window() -> (AppState, Vec<MonitorInfo>) {
    disconnected_monitor_with_primary_path(Some("primary-path"))
}

fn disconnected_monitor_with_primary_path(path: Option<&str>) -> (AppState, Vec<MonitorInfo>) {
    let mut primary = state().monitors[&1].clone();
    primary.monitor_path = path.map(str::to_owned);
    let secondary = MonitorInfo {
        monitor_path: None,
        id: 2,
        rect: Rect::new(1920, 0, 1920, 1080),
        work_area: Rect::new(1920, 0, 1920, 1040),
        is_primary: false,
        device_name: "DISPLAY2".to_string(),
        scale_factor: 1.0,
    };
    let third = MonitorInfo {
        monitor_path: None,
        id: 3,
        rect: Rect::new(3840, 0, 1920, 1080),
        work_area: Rect::new(3840, 0, 1920, 1040),
        is_primary: false,
        device_name: "DISPLAY3".to_string(),
        scale_factor: 1.0,
    };
    let monitors = vec![primary, secondary, third];
    let mut state = AppState::new_with_config(Config::default(), monitors.clone());
    inject(&mut state, 10, "Tiled", "TiledClass", 1010);
    state.workspaces.get_mut(&2).unwrap()[0]
        .insert_window(10, None)
        .unwrap();
    state.workspaces.get_mut(&2).unwrap()[0]
        .insert_window(20, None)
        .unwrap();
    state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
    assert!(state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    ignore_foreground(&mut state, 10);
    (state, monitors)
}

#[test]
fn readmitted_window_stays_on_connected_monitor_after_return() {
    let (mut state, mut monitors) = disconnected_monitor_with_ignored_window();
    state.injected_window_info.get_mut(&10).unwrap().rect = Rect::new(3940, 100, 800, 600);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert_eq!(state.find_window_workspace(10), Some((3, 0)));

    monitors[1].id = 99;
    state.reconcile_monitors(monitors);
    assert!(state.workspaces[&3].iter().any(|ws| ws.contains_window(10)));
    assert!(state.workspaces[&99]
        .iter()
        .all(|ws| !ws.contains_window(10)));
    assert!(state.workspaces[&99]
        .iter()
        .any(|ws| ws.contains_window(20)));
}

#[test]
fn readmitted_in_place_returns_to_disconnected_monitor() {
    for rekey in [false, true] {
        let (mut state, mut monitors) = disconnected_monitor_with_ignored_window();
        if rekey {
            monitors[0].id = 11;
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
        }
        assert!(matches!(
            state.handle_command(IpcCommand::ToggleIgnore),
            IpcResponse::Ok
        ));
        assert_eq!(state.find_window_workspace(10), Some((monitors[0].id, 0)));

        monitors[1].id = 99;
        state.reconcile_monitors(monitors.clone());
        assert!(state.workspaces[&99]
            .iter()
            .any(|ws| ws.contains_window(10)));
        assert!(state.workspaces[&99]
            .iter()
            .any(|ws| ws.contains_window(20)));
        assert!(state.workspaces[&monitors[0].id]
            .iter()
            .all(|ws| !ws.contains_window(10)));
    }
}

#[derive(Clone, Copy)]
enum Case {
    Rename,
    RenameAndAdd,
    DisconnectAndReturn,
    ReusedHandle,
    ChangedPath,
    SwappedNames,
    Moved,
    Pathless,
    ReplacementAfterDisconnect,
    ReplacementOnReusedHandle,
    PathAppearsThenRename,
    PathDropsThenRename,
    RetainedStashRekeyed,
    PathlessThenSplitOriginal,
    PathlessThenSplitReplacement,
    TwoPathsDetachedOriginal,
    TwoPathsDetachedReplacement,
    ClaimedPathSurvivor,
    ClaimedPathOriginal,
    SameHandleChangedPath,
    StashClaimsReplacement,
    TransientRenameOnRetainedHandle,
    PathlessReusedHandle,
    TwoLearnedPathsDetachedOld,
    TwoLearnedPathsDetachedLatest,
    AbandonedPathReused,
    LearnedPathThenRename,
    OriginPathReturnsOnRetainedHandle,
    LatestPathBeatsOldName,
    PathlessRenameThenRekey,
    RekeyBeforePath,
    RekeyBeforePathRepeated,
    LearnedPathConflictsWithNameOnName,
    LearnedPathConflictsWithNameOnPath,
    LatestLearnedPathReturnsAlone,
    ReusedHandleAfterAbsenceThenRename,
}

fn setup_history_case(
    state: &mut AppState,
    monitors: &mut [MonitorInfo],
    case: Case,
) -> (leopardwm_platform_win32::MonitorId, Option<MonitorInfo>) {
    match case {
        Case::RekeyBeforePath | Case::RekeyBeforePathRepeated => {
            monitors[0].id = 2;
            monitors[0].monitor_path = Some("path-p".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            if matches!(case, Case::RekeyBeforePathRepeated) {
                state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            }
            monitors[0].id = 5;
            monitors[0].device_name = "DISPLAY5".into();
            (5, None)
        }
        Case::LearnedPathConflictsWithNameOnName | Case::LearnedPathConflictsWithNameOnPath => {
            monitors[0].monitor_path = Some("path-p".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            let mut old_name = monitors[0].clone();
            old_name.id = 6;
            old_name.monitor_path = Some("path-q".into());
            old_name.rect = Rect::new(5760, 0, 1920, 1080);
            old_name.work_area = Rect::new(5760, 0, 1920, 1040);
            old_name.is_primary = false;
            monitors[0].id = 5;
            monitors[0].device_name = "DISPLAY5".into();
            let target = if matches!(case, Case::LearnedPathConflictsWithNameOnName) {
                state.injected_window_info.get_mut(&10).unwrap().rect =
                    Rect::new(5860, 100, 800, 600);
                6
            } else {
                5
            };
            (target, Some(old_name))
        }
        Case::LatestLearnedPathReturnsAlone => {
            for path in ["path-b", "path-c"] {
                monitors[0].monitor_path = Some(path.into());
                state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            }
            state.reconcile_monitors(vec![monitors[2].clone()]);
            monitors[0].id = 6;
            monitors[0].device_name = "DISPLAY6".into();
            (6, None)
        }
        Case::TransientRenameOnRetainedHandle | Case::PathlessReusedHandle => {
            monitors[0].device_name = "DISPLAY5".into();
            monitors[0].monitor_path = None;
            if matches!(case, Case::TransientRenameOnRetainedHandle) {
                state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
                monitors[0].device_name = "DISPLAY1".into();
                monitors[0].monitor_path = Some("replacement-path".into());
            }
            (1, None)
        }
        Case::TwoLearnedPathsDetachedOld | Case::TwoLearnedPathsDetachedLatest => {
            monitors[0].monitor_path = Some("path-b".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            monitors[0].monitor_path = Some("path-c".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            state.reconcile_monitors(vec![monitors[2].clone()]);
            let mut latest = monitors[0].clone();
            latest.id = 6;
            latest.device_name = "DISPLAY6".into();
            latest.rect = Rect::new(5760, 0, 1920, 1080);
            latest.work_area = Rect::new(5760, 0, 1920, 1040);
            latest.is_primary = false;
            monitors[0].id = 5;
            monitors[0].device_name = "DISPLAY5".into();
            monitors[0].monitor_path = Some("path-b".into());
            let target = if matches!(case, Case::TwoLearnedPathsDetachedLatest) {
                state.injected_window_info.get_mut(&10).unwrap().rect =
                    Rect::new(5860, 100, 800, 600);
                6
            } else {
                5
            };
            (target, Some(latest))
        }
        Case::AbandonedPathReused => {
            monitors[0].monitor_path = Some("path-p".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            monitors[0].monitor_path = Some("path-q".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            state.reconcile_monitors(vec![monitors[2].clone()]);
            monitors[0].id = 9;
            monitors[0].device_name = "DISPLAY9".into();
            monitors[0].monitor_path = Some("path-p".into());
            (9, None)
        }
        Case::LearnedPathThenRename => {
            monitors[0].monitor_path = Some("path-b".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            monitors[0].id = 11;
            monitors[0].device_name = "DISPLAY5".into();
            (11, None)
        }
        Case::OriginPathReturnsOnRetainedHandle => {
            for (name, path) in [
                ("DISPLAY1", "path-b"),
                ("DISPLAY5", "primary-path"),
                ("DISPLAY5", "path-c"),
            ] {
                monitors[0].device_name = name.into();
                monitors[0].monitor_path = Some(path.into());
                state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            }
            monitors[0].device_name = "DISPLAY1".into();
            (1, None)
        }
        Case::LatestPathBeatsOldName => {
            monitors[0].monitor_path = Some("path-b".into());
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            monitors[0].device_name = "DISPLAY5".into();
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            state.reconcile_monitors(vec![monitors[2].clone()]);
            let mut old_name = monitors[0].clone();
            old_name.id = 6;
            old_name.monitor_path = None;
            old_name.rect = Rect::new(5760, 0, 1920, 1080);
            old_name.work_area = Rect::new(5760, 0, 1920, 1040);
            old_name.is_primary = false;
            monitors[0].id = 5;
            monitors[0].device_name = "DISPLAY6".into();
            state.injected_window_info.get_mut(&10).unwrap().rect = Rect::new(5860, 100, 800, 600);
            (6, Some(old_name))
        }
        Case::PathlessRenameThenRekey => {
            monitors[0].device_name = "DISPLAY5".into();
            monitors[0].monitor_path = None;
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
            monitors[0].id = 11;
            (11, None)
        }
        _ => unreachable!(),
    }
}

const READMISSION_CASES: &[(&str, Case, bool)] = &[
    ("rename, same path", Case::Rename, true),
    ("rename and added monitor", Case::RenameAndAdd, true),
    ("disconnect and return", Case::DisconnectAndReturn, true),
    ("reused handle", Case::ReusedHandle, false),
    ("changed unclaimed path", Case::ChangedPath, true),
    ("swapped names", Case::SwappedNames, false),
    ("moved to another monitor", Case::Moved, false),
    ("pathless same name", Case::Pathless, true),
    (
        "ReplacementAfterDisconnect",
        Case::ReplacementAfterDisconnect,
        false,
    ),
    (
        "ReplacementOnReusedHandle",
        Case::ReplacementOnReusedHandle,
        false,
    ),
    ("PathAppearsThenRename", Case::PathAppearsThenRename, true),
    ("PathDropsThenRename", Case::PathDropsThenRename, true),
    ("RetainedStashRekeyed", Case::RetainedStashRekeyed, true),
    (
        "PathlessThenSplit on 5",
        Case::PathlessThenSplitOriginal,
        true,
    ),
    (
        "PathlessThenSplit on 6",
        Case::PathlessThenSplitReplacement,
        false,
    ),
    (
        "TwoPathsDetached on 5",
        Case::TwoPathsDetachedOriginal,
        true,
    ),
    (
        "TwoPathsDetached on 6",
        Case::TwoPathsDetachedReplacement,
        false,
    ),
    ("ClaimedPathSurvivor", Case::ClaimedPathSurvivor, true),
    ("ClaimedPathOriginal", Case::ClaimedPathOriginal, false),
    ("SameHandleChangedPath", Case::SameHandleChangedPath, true),
    ("StashClaimsReplacement", Case::StashClaimsReplacement, true),
    (
        "TransientRenameOnRetainedHandle",
        Case::TransientRenameOnRetainedHandle,
        true,
    ),
    ("PathlessReusedHandle", Case::PathlessReusedHandle, false),
    (
        "TwoLearnedPathsDetached on 5",
        Case::TwoLearnedPathsDetachedOld,
        false,
    ),
    (
        "TwoLearnedPathsDetached on 6",
        Case::TwoLearnedPathsDetachedLatest,
        false,
    ),
    ("AbandonedPathReused", Case::AbandonedPathReused, false),
    ("LearnedPathThenRename", Case::LearnedPathThenRename, false),
    (
        "OriginPathReturnsOnRetainedHandle",
        Case::OriginPathReturnsOnRetainedHandle,
        true,
    ),
    (
        "LatestPathBeatsOldName",
        Case::LatestPathBeatsOldName,
        false,
    ),
    (
        "PathlessRenameThenRekey",
        Case::PathlessRenameThenRekey,
        false,
    ),
    ("RekeyBeforePath", Case::RekeyBeforePath, false),
    (
        "RekeyBeforePathRepeated",
        Case::RekeyBeforePathRepeated,
        false,
    ),
    (
        "LearnedPathConflictsWithNameOnName",
        Case::LearnedPathConflictsWithNameOnName,
        true,
    ),
    (
        "LearnedPathConflictsWithNameOnPath",
        Case::LearnedPathConflictsWithNameOnPath,
        false,
    ),
    (
        "LatestLearnedPathReturnsAlone",
        Case::LatestLearnedPathReturnsAlone,
        true,
    ),
    (
        "ReusedHandleAfterAbsenceThenRename",
        Case::ReusedHandleAfterAbsenceThenRename,
        false,
    ),
];

#[test]
fn readmission_uses_monitor_identity_across_display_changes() {
    let mut failures = Vec::new();
    for (name, case, expected_kept, reverse) in
        READMISSION_CASES
            .iter()
            .copied()
            .flat_map(|(name, case, expected)| {
                [false, true].map(|reverse| (name, case, expected, reverse))
            })
    {
        let path = if matches!(
            case,
            Case::Pathless
                | Case::PathAppearsThenRename
                | Case::ClaimedPathSurvivor
                | Case::ClaimedPathOriginal
                | Case::AbandonedPathReused
                | Case::RekeyBeforePath
                | Case::RekeyBeforePathRepeated
                | Case::LearnedPathConflictsWithNameOnName
                | Case::LearnedPathConflictsWithNameOnPath
                | Case::LatestLearnedPathReturnsAlone
                | Case::ReusedHandleAfterAbsenceThenRename
        ) {
            None
        } else if matches!(case, Case::StashClaimsReplacement) {
            Some("replacement-path")
        } else {
            Some("primary-path")
        };
        let (mut state, mut monitors) = disconnected_monitor_with_primary_path(path);
        if matches!(case, Case::DisconnectAndReturn) {
            state.reconcile_monitors(vec![monitors[2].clone()]);
        }
        let mut expected_monitor = 1;
        let mut extra_monitor = None;
        match case {
            Case::Rename | Case::RenameAndAdd | Case::DisconnectAndReturn => {
                monitors[0].id = 11;
                monitors[0].device_name = "DISPLAY5".into();
                expected_monitor = 11;
            }
            Case::ReusedHandle => {
                monitors[0].monitor_path = Some("different-monitor".into());
                monitors[0].device_name = "DISPLAY5".into();
            }
            Case::ChangedPath => {
                monitors[0].id = 11;
                monitors[0].monitor_path = Some("new-primary-path".into());
                expected_monitor = 11;
            }
            Case::SwappedNames => {
                monitors[0].device_name = "DISPLAY3".into();
                monitors[2].device_name = "DISPLAY1".into();
                state.injected_window_info.get_mut(&10).unwrap().rect =
                    Rect::new(3940, 100, 800, 600);
                expected_monitor = 3;
            }
            Case::Moved => {
                state.injected_window_info.get_mut(&10).unwrap().rect =
                    Rect::new(3940, 100, 800, 600);
                expected_monitor = 3;
            }
            Case::Pathless => {
                monitors[0].id = 11;
                expected_monitor = 11;
            }
            Case::ReplacementAfterDisconnect | Case::ReplacementOnReusedHandle => {
                state.reconcile_monitors(vec![monitors[2].clone()]);
                if matches!(case, Case::ReplacementAfterDisconnect) {
                    monitors[0].id = 11;
                }
                monitors[0].monitor_path = Some("replacement-path".into());
                expected_monitor = monitors[0].id;
            }
            Case::ReusedHandleAfterAbsenceThenRename => {
                state.reconcile_monitors(vec![monitors[2].clone()]);
                monitors[0].monitor_path = Some("replacement-path".into());
                let mut reappeared = vec![monitors[0].clone(), monitors[2].clone()];
                if reverse {
                    reappeared.reverse();
                }
                state.reconcile_monitors(reappeared);
                monitors[0].id = 5;
                monitors[0].device_name = "DISPLAY5".into();
                expected_monitor = 5;
            }
            Case::PathAppearsThenRename | Case::PathDropsThenRename => {
                monitors[0].monitor_path = if matches!(case, Case::PathAppearsThenRename) {
                    Some("new-primary-path".into())
                } else {
                    None
                };
                state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
                monitors[0].monitor_path = Some(
                    if matches!(case, Case::PathAppearsThenRename) {
                        "new-primary-path"
                    } else {
                        "primary-path"
                    }
                    .into(),
                );
                monitors[0].id = 11;
                monitors[0].device_name = "DISPLAY5".into();
                expected_monitor = 11;
            }
            Case::RetainedStashRekeyed | Case::StashClaimsReplacement => {
                let mut stash = state.stashed_monitor_layouts["DISPLAY2"].clone();
                stash.device_name = Some("DISPLAY5".into());
                stash.monitor_path = Some("primary-path".into());
                for workspace in &mut stash.workspaces {
                    let _ = workspace.remove_window(10);
                    let _ = workspace.remove_window(20);
                    workspace.insert_window(30, None).unwrap();
                }
                state
                    .stashed_monitor_layouts
                    .insert("primary-path".into(), stash);
                monitors[0].id = 11;
                monitors[0].monitor_path = Some("primary-path".into());
                if matches!(case, Case::RetainedStashRekeyed) {
                    monitors[0].device_name = "DISPLAY5".into();
                }
                expected_monitor = 11;
            }
            Case::PathlessThenSplitOriginal
            | Case::PathlessThenSplitReplacement
            | Case::TwoPathsDetachedOriginal
            | Case::TwoPathsDetachedReplacement => {
                let detached = matches!(
                    case,
                    Case::TwoPathsDetachedOriginal | Case::TwoPathsDetachedReplacement
                );
                monitors[0].monitor_path = detached.then(|| "replacement-path".into());
                state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
                if detached {
                    state.reconcile_monitors(vec![monitors[2].clone()]);
                }
                let mut replacement = monitors[0].clone();
                replacement.id = 6;
                replacement.monitor_path = if detached {
                    None
                } else {
                    Some("other-path".into())
                };
                replacement.rect = Rect::new(5760, 0, 1920, 1080);
                replacement.work_area = Rect::new(5760, 0, 1920, 1040);
                replacement.is_primary = false;
                monitors[0].id = 5;
                monitors[0].device_name = "DISPLAY5".into();
                monitors[0].monitor_path = Some("primary-path".into());
                if matches!(
                    case,
                    Case::PathlessThenSplitReplacement | Case::TwoPathsDetachedReplacement
                ) {
                    state.injected_window_info.get_mut(&10).unwrap().rect =
                        Rect::new(5860, 100, 800, 600);
                    expected_monitor = 6;
                } else {
                    expected_monitor = 5;
                }
                extra_monitor = Some(replacement);
            }
            Case::ClaimedPathSurvivor | Case::ClaimedPathOriginal => {
                monitors[0].monitor_path = Some("primary-path".into());
                state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
                let mut original = monitors[0].clone();
                original.id = 11;
                original.device_name = "DISPLAY5".into();
                original.rect = Rect::new(5760, 0, 1920, 1080);
                original.work_area = Rect::new(5760, 0, 1920, 1040);
                original.is_primary = false;
                monitors[0].monitor_path = Some("replacement-path".into());
                if matches!(case, Case::ClaimedPathOriginal) {
                    state.injected_window_info.get_mut(&10).unwrap().rect =
                        Rect::new(5860, 100, 800, 600);
                    expected_monitor = 11;
                }
                extra_monitor = Some(original);
            }
            Case::SameHandleChangedPath => {
                monitors[0].monitor_path = Some("replacement-path".into());
            }
            Case::TransientRenameOnRetainedHandle
            | Case::PathlessReusedHandle
            | Case::TwoLearnedPathsDetachedOld
            | Case::TwoLearnedPathsDetachedLatest
            | Case::AbandonedPathReused
            | Case::LearnedPathThenRename
            | Case::OriginPathReturnsOnRetainedHandle
            | Case::LatestPathBeatsOldName
            | Case::PathlessRenameThenRekey
            | Case::RekeyBeforePath
            | Case::RekeyBeforePathRepeated
            | Case::LearnedPathConflictsWithNameOnName
            | Case::LearnedPathConflictsWithNameOnPath
            | Case::LatestLearnedPathReturnsAlone => {
                (expected_monitor, extra_monitor) =
                    setup_history_case(&mut state, &mut monitors, case);
            }
        }
        let mut connected = vec![monitors[0].clone(), monitors[2].clone()];
        if matches!(case, Case::RenameAndAdd) {
            let mut fourth = monitors[2].clone();
            fourth.id = 4;
            fourth.device_name = "DISPLAY4".into();
            connected.push(fourth);
        }
        if let Some(monitor) = extra_monitor {
            connected.push(monitor);
        }
        if reverse {
            connected.reverse();
        }
        state.reconcile_monitors(connected.clone());
        assert!(
            matches!(
                state.handle_command(IpcCommand::ToggleIgnore),
                IpcResponse::Ok
            ),
            "{name}"
        );
        assert_eq!(
            state.find_window_workspace(10),
            Some((expected_monitor, 0)),
            "{name}"
        );
        let kept = state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10);
        if matches!(case, Case::RetainedStashRekeyed)
            && !state
                .stashed_monitor_layouts
                .get("primary-path")
                .is_some_and(|stash| stash.workspaces.iter().any(|ws| ws.contains_window(30)))
        {
            failures.push(format!(
                "{name} reverse={reverse}: retained stash was dropped"
            ));
        }
        if kept != expected_kept {
            failures.push(format!(
                "{name} reverse={reverse}: expected kept={expected_kept}, got {kept}"
            ));
        }
        monitors[1].id = 99;
        connected.push(monitors[1].clone());
        state.reconcile_monitors(connected);
        let returned = state.workspaces[&99]
            .iter()
            .any(|ws| ws.contains_window(10));
        if returned != expected_kept {
            failures.push(format!(
                "{name} reverse={reverse}: expected returned={expected_kept}, got {returned}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn readmission_path_learning_input_combinations() {
    let mut failures = Vec::new();
    for same_handle in [false, true] {
        for same_name in [false, true] {
            for path_kind in ["missing", "duplicate", "usable"] {
                for previously_absent in [false, true] {
                    let (mut state, mut monitors) = disconnected_monitor_with_primary_path(None);
                    if previously_absent {
                        state.reconcile_monitors(vec![monitors[2].clone()]);
                    }
                    let mut candidate = monitors[0].clone();
                    candidate.id = if same_handle { 1 } else { 4 };
                    candidate.device_name = if same_name { "DISPLAY1" } else { "DISPLAY4" }.into();
                    candidate.monitor_path = (path_kind != "missing").then(|| "path-q".into());
                    let mut other = monitors[2].clone();
                    if path_kind == "duplicate" {
                        other.monitor_path = Some("path-q".into());
                    }
                    let mut appearing = vec![candidate.clone(), other];
                    if !same_handle && !previously_absent {
                        let mut retained = monitors[0].clone();
                        retained.device_name = "DISPLAY6".into();
                        retained.rect = Rect::new(5760, 0, 1920, 1080);
                        retained.work_area = Rect::new(5760, 0, 1920, 1040);
                        retained.is_primary = false;
                        appearing.push(retained);
                    }
                    state.reconcile_monitors(appearing);
                    candidate.id = 5;
                    candidate.device_name = "DISPLAY5".into();
                    candidate.monitor_path = Some("path-q".into());
                    state.reconcile_monitors(vec![candidate.clone(), monitors[2].clone()]);
                    let label = format!(
                        "same_handle={same_handle} same_name={same_name} path={path_kind} previously_absent={previously_absent}"
                    );
                    assert!(
                        matches!(
                            state.handle_command(IpcCommand::ToggleIgnore),
                            IpcResponse::Ok
                        ),
                        "{label}"
                    );
                    assert_eq!(state.find_window_workspace(10), Some((5, 0)), "{label}");
                    let expected_kept =
                        same_handle && same_name && path_kind == "usable" && !previously_absent;
                    let kept =
                        state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10);
                    monitors[1].id = 99;
                    state.reconcile_monitors(vec![
                        candidate,
                        monitors[2].clone(),
                        monitors[1].clone(),
                    ]);
                    let returned = state.workspaces[&99]
                        .iter()
                        .any(|ws| ws.contains_window(10));
                    if kept != expected_kept || returned != expected_kept {
                        failures.push(format!(
                            "{label}: expected={expected_kept} kept={kept} returned={returned}"
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("; "));
}

#[test]
fn replacement_after_disconnect_preserves_disconnected_monitor_stash() {
    for reuse_handle in [false, true] {
        for reverse in [false, true] {
            let (mut state, mut monitors) =
                disconnected_monitor_with_primary_path(Some("primary-path"));
            inject(&mut state, 30, "Primary", "PrimaryClass", 1030);
            state.workspaces.get_mut(&1).unwrap()[0]
                .insert_window(30, None)
                .unwrap();

            state.reconcile_monitors(vec![monitors[2].clone()]);
            assert!(
                state.stashed_monitor_layouts["primary-path"].workspaces[0].contains_window(30),
                "reuse_handle={reuse_handle} reverse={reverse}: primary-path should stash window 30"
            );

            let mut replacement = monitors[0].clone();
            if !reuse_handle {
                replacement.id = 11;
            }
            replacement.monitor_path = Some("replacement-path".into());
            let mut connected = vec![replacement.clone(), monitors[2].clone()];
            if reverse {
                connected.reverse();
            }
            state.reconcile_monitors(connected.clone());

            assert!(
                matches!(
                    state.handle_command(IpcCommand::ToggleIgnore),
                    IpcResponse::Ok
                ),
                "reuse_handle={reuse_handle} reverse={reverse}"
            );
            assert_eq!(
                state.find_window_workspace(10),
                Some((replacement.id, 0)),
                "reuse_handle={reuse_handle} reverse={reverse}"
            );
            assert!(
                !state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10),
                "reuse_handle={reuse_handle} reverse={reverse}: window 10 should be forgotten from DISPLAY2 stash"
            );
            assert!(
                state
                    .stashed_monitor_layouts
                    .get("primary-path")
                    .is_some_and(|stash| stash.workspaces[0].contains_window(30)),
                "reuse_handle={reuse_handle} reverse={reverse}: primary-path stash should keep window 30"
            );

            let mut returning_primary = monitors[0].clone();
            returning_primary.id = 12;
            returning_primary.device_name = "DISPLAY5".into();
            returning_primary.rect = Rect::new(5760, 0, 1920, 1080);
            returning_primary.work_area = Rect::new(5760, 0, 1920, 1040);
            returning_primary.is_primary = false;
            connected.push(returning_primary);
            if reverse {
                connected.reverse();
            }
            state.reconcile_monitors(connected.clone());

            assert!(
                state.workspaces[&12].iter().any(|ws| ws.contains_window(30)),
                "reuse_handle={reuse_handle} reverse={reverse}: window 30 should restore onto returning primary-path"
            );
            assert!(
                state.workspaces[&replacement.id]
                    .iter()
                    .any(|ws| ws.contains_window(10)),
                "reuse_handle={reuse_handle} reverse={reverse}: window 10 should stay on replacement monitor"
            );
            assert!(
                !state.stashed_monitor_layouts.contains_key("primary-path"),
                "reuse_handle={reuse_handle} reverse={reverse}: primary-path stash should be consumed"
            );

            monitors[1].id = 99;
            connected.push(monitors[1].clone());
            if reverse {
                connected.reverse();
            }
            state.reconcile_monitors(connected);
            assert!(
                state.workspaces[&99].iter().all(|ws| !ws.contains_window(10)),
                "reuse_handle={reuse_handle} reverse={reverse}: window 10 should not jump back to DISPLAY2"
            );
            assert!(
                state.workspaces[&replacement.id]
                    .iter()
                    .any(|ws| ws.contains_window(10)),
                "reuse_handle={reuse_handle} reverse={reverse}: window 10 should remain on replacement monitor"
            );
        }
    }
}

fn monitor_with(
    base: &MonitorInfo,
    id: leopardwm_platform_win32::MonitorId,
    name: &str,
    path: Option<&str>,
    x: i32,
    is_primary: bool,
) -> MonitorInfo {
    let mut monitor = base.clone();
    monitor.id = id;
    monitor.device_name = name.into();
    monitor.monitor_path = path.map(str::to_owned);
    monitor.rect = Rect::new(x, 0, 1920, 1080);
    monitor.work_area = Rect::new(x, 0, 1920, 1040);
    monitor.is_primary = is_primary;
    monitor
}

fn reconcile_in_order(state: &mut AppState, mut monitors: Vec<MonitorInfo>, reverse: bool) {
    if reverse {
        monitors.reverse();
    }
    state.reconcile_monitors(monitors);
}

fn assert_readmit_kept(
    state: &mut AppState,
    mut connected: Vec<MonitorInfo>,
    display2: &MonitorInfo,
    expected_monitor: leopardwm_platform_win32::MonitorId,
    expected_kept: bool,
    reverse: bool,
    label: &str,
) {
    assert!(
        matches!(
            state.handle_command(IpcCommand::ToggleIgnore),
            IpcResponse::Ok
        ),
        "{label}"
    );
    assert_eq!(
        state.find_window_workspace(10),
        Some((expected_monitor, 0)),
        "{label}"
    );
    assert_eq!(
        state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10),
        expected_kept,
        "{label}: kept mismatch"
    );
    let mut returning = display2.clone();
    returning.id = 99;
    connected.push(returning);
    reconcile_in_order(state, connected, reverse);
    assert_eq!(
        state.workspaces[&99]
            .iter()
            .any(|ws| ws.contains_window(10)),
        expected_kept,
        "{label}: returned mismatch"
    );
}

fn real_primary_stash_with_ignored_window(reverse: bool) -> (AppState, MonitorInfo, MonitorInfo) {
    let primary = monitor_with(
        &state().monitors[&1],
        1,
        "DISPLAY1",
        Some("primary-path"),
        0,
        true,
    );
    let third = monitor_with(&primary, 3, "DISPLAY3", None, 3840, false);
    let fourth = monitor_with(&primary, 4, "DISPLAY4", None, 5760, false);
    let mut state =
        AppState::new_with_config(Config::default(), vec![primary.clone(), third.clone()]);
    inject(&mut state, 10, "Primary10", "PrimaryClass", 1010);
    inject(&mut state, 30, "Primary30", "PrimaryClass", 1030);
    state.workspaces.get_mut(&1).unwrap()[0]
        .insert_window(10, None)
        .unwrap();
    state.workspaces.get_mut(&1).unwrap()[0]
        .insert_window(30, None)
        .unwrap();

    state.reconcile_monitors(vec![third.clone()]);
    assert!(state.stashed_monitor_layouts["primary-path"].workspaces[0].contains_window(10));
    assert!(state.stashed_monitor_layouts["primary-path"].workspaces[0].contains_window(30));

    let reused_primary = monitor_with(&primary, 3, "DISPLAY1", Some("primary-path"), 0, true);
    reconcile_in_order(
        &mut state,
        vec![reused_primary.clone(), fourth.clone()],
        reverse,
    );
    assert_eq!(state.find_window_workspace(10), Some((3, 0)));
    assert!(state.stashed_monitor_layouts["primary-path"].workspaces[0].contains_window(10));
    assert!(state.stashed_monitor_layouts["primary-path"].workspaces[0].contains_window(30));
    ignore_foreground(&mut state, 10);
    (state, reused_primary, fourth)
}

#[test]
fn replacement_after_handle_reuse_and_path_return_continuity() {
    for reverse in [false, true] {
        // Re-key 1 -> 11 while unrelated DISPLAY4/C reuses handle 1, disconnect 11, then
        // DISPLAY1/B arrives on handle 12.
        let (mut state, monitors) = disconnected_monitor_with_primary_path(Some("primary-path"));
        let reused = monitor_with(&monitors[0], 1, "DISPLAY4", Some("path-c"), 5760, false);
        let rekeyed = monitor_with(&monitors[0], 11, "DISPLAY1", Some("primary-path"), 0, true);
        reconcile_in_order(
            &mut state,
            vec![rekeyed, reused.clone(), monitors[2].clone()],
            reverse,
        );
        reconcile_in_order(
            &mut state,
            vec![reused.clone(), monitors[2].clone()],
            reverse,
        );
        let replacement = monitor_with(&monitors[0], 12, "DISPLAY1", Some("path-b"), 0, true);
        let mut connected = vec![replacement, reused, monitors[2].clone()];
        if reverse {
            connected.reverse();
        }
        state.reconcile_monitors(connected.clone());
        assert_readmit_kept(
            &mut state,
            connected,
            &monitors[1],
            12,
            false,
            reverse,
            &format!("rekey-then-reused-handle reverse={reverse}"),
        );

        // Same-reconcile disconnect where unrelated DISPLAY4/C takes handle 1, then
        // DISPLAY1/B arrives on handle 12.
        let (mut state, monitors) = disconnected_monitor_with_primary_path(Some("primary-path"));
        let hijacked = monitor_with(&monitors[0], 1, "DISPLAY4", Some("path-c"), 5760, false);
        let mut promoted = monitors[2].clone();
        promoted.is_primary = true;
        reconcile_in_order(&mut state, vec![hijacked.clone(), promoted], reverse);
        let replacement = monitor_with(&monitors[0], 12, "DISPLAY1", Some("path-b"), 0, true);
        let mut connected = vec![replacement, hijacked, monitors[2].clone()];
        if reverse {
            connected.reverse();
        }
        state.reconcile_monitors(connected.clone());
        assert_readmit_kept(
            &mut state,
            connected,
            &monitors[1],
            12,
            false,
            reverse,
            &format!("same-reconcile-handle-reuse reverse={reverse}"),
        );

        // Confirmed physical path return clears disconnect so a later unclaimed path change
        // on that live monitor keeps live fallback semantics.
        let (mut state, monitors) = disconnected_monitor_with_primary_path(Some("primary-path"));
        state.reconcile_monitors(vec![monitors[2].clone()]);
        let returned = monitor_with(&monitors[0], 11, "DISPLAY1", Some("primary-path"), 0, true);
        reconcile_in_order(&mut state, vec![returned, monitors[2].clone()], reverse);
        let changed = monitor_with(&monitors[0], 11, "DISPLAY1", Some("path-b"), 0, true);
        let mut connected = vec![changed, monitors[2].clone()];
        if reverse {
            connected.reverse();
        }
        state.reconcile_monitors(connected.clone());
        assert_readmit_kept(
            &mut state,
            connected,
            &monitors[1],
            11,
            true,
            reverse,
            &format!("path-return-restores-live-fallback reverse={reverse}"),
        );
    }
}

#[test]
fn confirmed_return_rebinds_handle_for_continuity_contrast() {
    for reverse in [false, true] {
        // After disconnect and confirmed return on handle 11, transient rename + path loss on
        // continuously present handle 11 followed by return to DISPLAY1/path-b keeps window 10.
        let (mut state, monitors) = disconnected_monitor_with_primary_path(Some("primary-path"));
        let mut promoted = monitors[2].clone();
        promoted.is_primary = true;
        reconcile_in_order(&mut state, vec![promoted.clone()], reverse);
        let returned = monitor_with(&monitors[0], 11, "DISPLAY1", Some("primary-path"), 0, true);
        reconcile_in_order(&mut state, vec![returned, monitors[2].clone()], reverse);
        let renamed = monitor_with(&monitors[0], 11, "DISPLAY5", None, 0, true);
        reconcile_in_order(&mut state, vec![renamed, monitors[2].clone()], reverse);
        let changed = monitor_with(&monitors[0], 11, "DISPLAY1", Some("path-b"), 0, true);
        let mut connected = vec![changed, monitors[2].clone()];
        if reverse {
            connected.reverse();
        }
        state.reconcile_monitors(connected.clone());
        assert_readmit_kept(
            &mut state,
            connected,
            &monitors[1],
            11,
            true,
            reverse,
            &format!("confirmed-return-transient-rename reverse={reverse}"),
        );

        // Contrast: genuine disconnect of handle 11 followed by replacement DISPLAY1/path-b on
        // either handle 11 or 12 forgets window 10.
        for replacement_id in [11, 12] {
            let (mut state, monitors) =
                disconnected_monitor_with_primary_path(Some("primary-path"));
            let mut promoted = monitors[2].clone();
            promoted.is_primary = true;
            reconcile_in_order(&mut state, vec![promoted.clone()], reverse);
            let returned =
                monitor_with(&monitors[0], 11, "DISPLAY1", Some("primary-path"), 0, true);
            reconcile_in_order(&mut state, vec![returned, monitors[2].clone()], reverse);
            reconcile_in_order(&mut state, vec![promoted], reverse);
            let replacement = monitor_with(
                &monitors[0],
                replacement_id,
                "DISPLAY1",
                Some("path-b"),
                0,
                true,
            );
            let mut connected = vec![replacement, monitors[2].clone()];
            if reverse {
                connected.reverse();
            }
            state.reconcile_monitors(connected.clone());
            assert_readmit_kept(
                &mut state,
                connected,
                &monitors[1],
                replacement_id,
                false,
                reverse,
                &format!(
                    "confirmed-return-then-disconnect replacement_id={replacement_id} reverse={reverse}"
                ),
            );
        }
    }
}

#[test]
fn pathed_continuity_rebinds_on_confirmed_path_and_recovers_live_fallback() {
    type MonitorSpec = (
        leopardwm_platform_win32::MonitorId,
        &'static str,
        Option<&'static str>,
        i32,
        bool,
    );
    let cases: &[(
        &str,
        &[&[MonitorSpec]],
        leopardwm_platform_win32::MonitorId,
        bool,
    )] = &[
        (
            "rekey-with-reused-handle-then-disconnect-and-rename",
            &[
                &[
                    (11, "DISPLAY1", Some("primary-path"), 0, true),
                    (1, "DISPLAY4", Some("path-c"), 5760, false),
                ],
                &[(1, "DISPLAY4", Some("path-c"), 0, true)],
                &[(1, "DISPLAY1", Some("path-c"), 0, true)],
            ],
            1,
            false,
        ),
        (
            "rekey-with-reused-handle-then-transient-rename-on-new-handle",
            &[
                &[
                    (11, "DISPLAY1", Some("primary-path"), 0, true),
                    (1, "DISPLAY4", Some("path-c"), 5760, false),
                ],
                &[
                    (11, "DISPLAY5", None, 0, true),
                    (1, "DISPLAY4", Some("path-c"), 5760, false),
                ],
                &[
                    (11, "DISPLAY1", Some("path-b"), 0, true),
                    (1, "DISPLAY4", Some("path-c"), 5760, false),
                ],
            ],
            11,
            true,
        ),
        (
            "name-fallback-round-trip-then-transient-rename",
            &[
                &[(11, "DISPLAY1", None, 0, true)],
                &[(1, "DISPLAY1", Some("primary-path"), 0, true)],
                &[(1, "DISPLAY5", None, 0, true)],
                &[(1, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            1,
            true,
        ),
        (
            "recovered-live-fallback-rekey",
            &[
                &[(1, "DISPLAY5", None, 0, true)],
                &[(1, "DISPLAY1", Some("path-b"), 0, true)],
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            11,
            true,
        ),
        (
            "live-rekey-changed-path-then-transient-rename",
            &[
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
                &[(11, "DISPLAY5", Some("path-b"), 0, true)],
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            11,
            true,
        ),
        (
            "live-rekey-pathless-then-transient-rename",
            &[
                &[(11, "DISPLAY1", None, 0, true)],
                &[(11, "DISPLAY5", None, 0, true)],
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            11,
            true,
        ),
        (
            "live-rekey-changed-path-then-disconnect-reused-handle",
            &[
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
                &[],
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            11,
            false,
        ),
        (
            "live-rekey-changed-path-then-disconnect-new-handle",
            &[
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
                &[],
                &[(12, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            12,
            false,
        ),
        (
            "missing-pathless-rekey-then-return",
            &[
                &[(1, "DISPLAY5", None, 0, true)],
                &[(11, "DISPLAY5", None, 0, true)],
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            11,
            true,
        ),
        (
            "missing-changed-path-rekey-then-return",
            &[
                &[(1, "DISPLAY1", Some("path-b"), 0, true)],
                &[(1, "DISPLAY5", Some("path-b"), 0, true)],
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            11,
            true,
        ),
        (
            "missing-rekey-then-disconnect-contrast",
            &[
                &[(1, "DISPLAY5", None, 0, true)],
                &[(11, "DISPLAY5", None, 0, true)],
                &[],
                &[(11, "DISPLAY1", Some("path-b"), 0, true)],
            ],
            11,
            false,
        ),
    ];
    for (name, steps, expected_monitor, expected_kept) in cases {
        for reverse in [false, true] {
            let (mut state, monitors) =
                disconnected_monitor_with_primary_path(Some("primary-path"));
            let mut connected = Vec::new();
            for step in *steps {
                connected = step
                    .iter()
                    .map(|&(id, dev, path, x, is_primary)| {
                        monitor_with(&monitors[0], id, dev, path, x, is_primary)
                    })
                    .collect();
                let mut third = monitors[2].clone();
                if step.is_empty() {
                    third.is_primary = true;
                }
                connected.push(third);
                reconcile_in_order(&mut state, connected.clone(), reverse);
            }
            assert_readmit_kept(
                &mut state,
                connected,
                &monitors[1],
                *expected_monitor,
                *expected_kept,
                reverse,
                &format!("{name} reverse={reverse}"),
            );
        }
    }
}

#[test]
fn real_primary_stash_readmission_sequences() {
    for target_handle in [11, 3] {
        for reverse in [false, true] {
            // Sequence 4: live primary-path appears (new handle 11 or retained handle 3);
            // in-place readmission keeps both window 10 and unrelated window 30 stashed.
            let (mut state, reused_primary, fourth) =
                real_primary_stash_with_ignored_window(reverse);
            let live_primary = monitor_with(
                &reused_primary,
                target_handle,
                "DISPLAY1",
                Some("primary-path"),
                0,
                true,
            );
            reconcile_in_order(&mut state, vec![live_primary, fourth.clone()], reverse);
            assert!(
                matches!(
                    state.handle_command(IpcCommand::ToggleIgnore),
                    IpcResponse::Ok
                ),
                "seq4 handle={target_handle} reverse={reverse}"
            );
            assert_eq!(
                state.find_window_workspace(10),
                Some((target_handle, 0)),
                "seq4 handle={target_handle} reverse={reverse}"
            );
            let stash = &state.stashed_monitor_layouts["primary-path"];
            assert!(
                stash.workspaces.iter().any(|ws| ws.contains_window(10)),
                "seq4 handle={target_handle} reverse={reverse}: window 10 should remain stashed"
            );
            assert!(
                stash.workspaces.iter().any(|ws| ws.contains_window(30)),
                "seq4 handle={target_handle} reverse={reverse}: window 30 should remain stashed"
            );

            // Sequence 1: primary-path disconnects while fourth remains, replacement returns on
            // handle 11 or 3, and readmitting window 10 forgets 10 while keeping 30 to restore.
            let (mut state, reused_primary, fourth) =
                real_primary_stash_with_ignored_window(reverse);
            state.reconcile_monitors(vec![fourth.clone()]);
            let replacement = monitor_with(
                &reused_primary,
                target_handle,
                "DISPLAY1",
                Some("replacement-path"),
                0,
                true,
            );
            let mut connected = vec![replacement.clone(), fourth];
            if reverse {
                connected.reverse();
            }
            state.reconcile_monitors(connected.clone());
            assert!(
                matches!(
                    state.handle_command(IpcCommand::ToggleIgnore),
                    IpcResponse::Ok
                ),
                "seq1 handle={target_handle} reverse={reverse}"
            );
            assert_eq!(
                state.find_window_workspace(10),
                Some((target_handle, 0)),
                "seq1 handle={target_handle} reverse={reverse}"
            );
            let stash = &state.stashed_monitor_layouts["primary-path"];
            assert!(
                stash.workspaces.iter().all(|ws| !ws.contains_window(10)),
                "seq1 handle={target_handle} reverse={reverse}: window 10 should be forgotten from primary-path stash"
            );
            assert!(
                stash.workspaces.iter().any(|ws| ws.contains_window(30)),
                "seq1 handle={target_handle} reverse={reverse}: window 30 should stay in primary-path stash"
            );
            let returning = monitor_with(
                &reused_primary,
                12,
                "DISPLAY5",
                Some("primary-path"),
                7680,
                false,
            );
            connected.push(returning);
            reconcile_in_order(&mut state, connected, reverse);
            assert!(
                state.workspaces[&12].iter().any(|ws| ws.contains_window(30)),
                "seq1 handle={target_handle} reverse={reverse}: window 30 should restore onto returning primary-path"
            );
            assert!(
                state.workspaces[&target_handle]
                    .iter()
                    .any(|ws| ws.contains_window(10)),
                "seq1 handle={target_handle} reverse={reverse}: window 10 should stay on replacement"
            );
            assert!(!state.stashed_monitor_layouts.contains_key("primary-path"));
        }
    }
}

#[test]
fn replacement_after_rekey_and_disconnect_checks_original_path() {
    for (label, next_name, next_path, expected_kept) in [
        ("replacement", "DISPLAY1", "replacement-path", false),
        ("returning", "DISPLAY5", "primary-path", true),
    ] {
        for reverse in [false, true] {
            let (mut state, mut monitors) =
                disconnected_monitor_with_primary_path(Some("primary-path"));

            let mut rekeyed = monitors[0].clone();
            rekeyed.id = 11;
            rekeyed.device_name = "DISPLAY5".into();
            let mut rekey_list = vec![rekeyed, monitors[2].clone()];
            if reverse {
                rekey_list.reverse();
            }
            state.reconcile_monitors(rekey_list);

            state.reconcile_monitors(vec![monitors[2].clone()]);

            let mut next = monitors[0].clone();
            next.id = 12;
            next.device_name = next_name.into();
            next.monitor_path = Some(next_path.into());
            let mut connected = vec![next, monitors[2].clone()];
            if reverse {
                connected.reverse();
            }
            state.reconcile_monitors(connected.clone());

            assert!(
                matches!(
                    state.handle_command(IpcCommand::ToggleIgnore),
                    IpcResponse::Ok
                ),
                "{label} reverse={reverse}"
            );
            assert_eq!(
                state.find_window_workspace(10),
                Some((12, 0)),
                "{label} reverse={reverse}"
            );
            assert_eq!(
                state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10),
                expected_kept,
                "{label} reverse={reverse}: kept mismatch"
            );

            monitors[1].id = 99;
            connected.push(monitors[1].clone());
            if reverse {
                connected.reverse();
            }
            state.reconcile_monitors(connected);
            assert_eq!(
                state.workspaces[&99]
                    .iter()
                    .any(|ws| ws.contains_window(10)),
                expected_kept,
                "{label} reverse={reverse}: returned mismatch"
            );
        }
    }
}

#[test]
fn readmission_stays_kept_when_live_match_moves_to_departing_handle() {
    for reverse in [false, true] {
        // Name fallback moves match to live handle 6, which disappears while ignore-time handle 1
        // remains and later returns to DISPLAY1 with a changed path.
        let (mut state, mut monitors) =
            disconnected_monitor_with_primary_path(Some("primary-path"));
        let mut original = monitors[0].clone();
        original.device_name = "DISPLAY5".into();
        original.monitor_path = Some("other-a".into());
        let mut other = monitors[0].clone();
        other.id = 6;
        other.device_name = "DISPLAY1".into();
        other.monitor_path = Some("other-b".into());
        other.rect = Rect::new(5760, 0, 1920, 1080);
        other.work_area = Rect::new(5760, 0, 1920, 1040);
        other.is_primary = false;
        let mut step1 = vec![original.clone(), other, monitors[2].clone()];
        if reverse {
            step1.reverse();
        }
        state.reconcile_monitors(step1);

        let mut step2 = vec![original.clone(), monitors[2].clone()];
        if reverse {
            step2.reverse();
        }
        state.reconcile_monitors(step2);

        original.device_name = "DISPLAY1".into();
        original.monitor_path = Some("changed-final".into());
        let mut step3 = vec![original, monitors[2].clone()];
        if reverse {
            step3.reverse();
        }
        state.reconcile_monitors(step3.clone());
        assert!(matches!(
            state.handle_command(IpcCommand::ToggleIgnore),
            IpcResponse::Ok
        ));
        assert_eq!(state.find_window_workspace(10), Some((1, 0)));
        assert!(
            state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10),
            "name-fallback reverse={reverse}: should stay kept"
        );
        monitors[1].id = 99;
        step3.push(monitors[1].clone());
        if reverse {
            step3.reverse();
        }
        state.reconcile_monitors(step3);
        assert!(
            state.workspaces[&99]
                .iter()
                .any(|ws| ws.contains_window(10)),
            "name-fallback reverse={reverse}: should return to DISPLAY2"
        );

        // Path match moves match to live handle 6, which disappears while ignore-time handle 1
        // remains on DISPLAY1 with a changed path.
        let (mut state, mut monitors) =
            disconnected_monitor_with_primary_path(Some("primary-path"));
        let mut original = monitors[0].clone();
        original.monitor_path = Some("other-a".into());
        let mut path_holder = monitors[0].clone();
        path_holder.id = 6;
        path_holder.device_name = "DISPLAY5".into();
        path_holder.monitor_path = Some("primary-path".into());
        path_holder.rect = Rect::new(5760, 0, 1920, 1080);
        path_holder.work_area = Rect::new(5760, 0, 1920, 1040);
        path_holder.is_primary = false;
        let mut step1 = vec![original.clone(), path_holder, monitors[2].clone()];
        if reverse {
            step1.reverse();
        }
        state.reconcile_monitors(step1);

        let mut step2 = vec![original, monitors[2].clone()];
        if reverse {
            step2.reverse();
        }
        state.reconcile_monitors(step2.clone());
        assert!(matches!(
            state.handle_command(IpcCommand::ToggleIgnore),
            IpcResponse::Ok
        ));
        assert_eq!(state.find_window_workspace(10), Some((1, 0)));
        assert!(
            state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10),
            "path-match-same-handle reverse={reverse}: should stay kept"
        );
        monitors[1].id = 99;
        step2.push(monitors[1].clone());
        if reverse {
            step2.reverse();
        }
        state.reconcile_monitors(step2);
        assert!(
            state.workspaces[&99]
                .iter()
                .any(|ws| ws.contains_window(10)),
            "path-match-same-handle reverse={reverse}: should return to DISPLAY2"
        );

        // Path match moves match to live handle 6, which disappears while a re-keyed handle 11
        // remains on DISPLAY1 with a changed path.
        let (mut state, mut monitors) =
            disconnected_monitor_with_primary_path(Some("primary-path"));
        let mut rekeyed = monitors[0].clone();
        rekeyed.id = 11;
        rekeyed.monitor_path = Some("other-a".into());
        let mut path_holder = monitors[0].clone();
        path_holder.id = 6;
        path_holder.device_name = "DISPLAY5".into();
        path_holder.monitor_path = Some("primary-path".into());
        path_holder.rect = Rect::new(5760, 0, 1920, 1080);
        path_holder.work_area = Rect::new(5760, 0, 1920, 1040);
        path_holder.is_primary = false;
        let mut step1 = vec![rekeyed.clone(), path_holder, monitors[2].clone()];
        if reverse {
            step1.reverse();
        }
        state.reconcile_monitors(step1);

        let mut step2 = vec![rekeyed, monitors[2].clone()];
        if reverse {
            step2.reverse();
        }
        state.reconcile_monitors(step2.clone());
        assert!(matches!(
            state.handle_command(IpcCommand::ToggleIgnore),
            IpcResponse::Ok
        ));
        assert_eq!(state.find_window_workspace(10), Some((11, 0)));
        assert!(
            state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10),
            "path-match-rekeyed-handle reverse={reverse}: should stay kept"
        );
        monitors[1].id = 99;
        step2.push(monitors[1].clone());
        if reverse {
            step2.reverse();
        }
        state.reconcile_monitors(step2);
        assert!(
            state.workspaces[&99]
                .iter()
                .any(|ws| ws.contains_window(10)),
            "path-match-rekeyed-handle reverse={reverse}: should return to DISPLAY2"
        );
    }
}

#[test]
fn readmission_uses_latest_learned_path_after_path_disappears() {
    for (path, expected_kept) in [("path-b", false), ("path-c", true)] {
        let (mut state, mut monitors) = disconnected_monitor_with_primary_path(None);
        for next_path in [Some("path-b"), Some("path-c"), None] {
            monitors[0].monitor_path = next_path.map(str::to_owned);
            state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
        }
        monitors[0].id = 11;
        monitors[0].device_name = "DISPLAY5".into();
        monitors[0].monitor_path = Some(path.into());
        state.reconcile_monitors(vec![monitors[0].clone(), monitors[2].clone()]);
        assert!(matches!(
            state.handle_command(IpcCommand::ToggleIgnore),
            IpcResponse::Ok
        ));
        assert_eq!(state.find_window_workspace(10), Some((11, 0)));
        assert_eq!(
            state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10),
            expected_kept,
            "path {path}"
        );
        monitors[1].id = 99;
        state.reconcile_monitors(monitors);
        assert_eq!(
            state.workspaces[&99]
                .iter()
                .any(|ws| ws.contains_window(10)),
            expected_kept,
            "path {path}"
        );
    }
}

#[test]
fn moved_readmission_requests_save_after_forgetting_stash() {
    let (mut state, _) = disconnected_monitor_with_ignored_window();
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    state.install_save_channel(tx);
    state.request_save_if_changed();
    assert_eq!(rx.try_recv(), Ok(()));
    state.injected_window_info.get_mut(&10).unwrap().rect = Rect::new(3940, 100, 800, 600);
    assert_eq!(state.focused_monitor, 1);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert_eq!(state.focused_monitor, 3);
    assert!(state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(20));
    assert!(!state.stashed_monitor_layouts["DISPLAY2"].workspaces[0].contains_window(10));
    assert_eq!(state.last_persisted_sig, Some(state.persisted_signature()));
    assert_eq!(rx.try_recv(), Ok(()));
}

#[test]
fn ignored_window_stays_out_through_lifecycle_and_release() {
    let mut state = managed_state();
    let paused = state.paused;
    ignore_foreground(&mut state, 10);
    assert_eq!(
        state.injected_native_uncloak_count.load(Ordering::Relaxed),
        1,
        "temporary ignore must request native uncloaking in production"
    );
    assert_eq!(state.paused, paused);
    assert_eq!(
        state
            .temporary_ignores
            .get(&10)
            .map(|entry| (entry.process_id, entry.class_name.as_str())),
        Some((1010, "TiledClass"))
    );

    state.handle_window_event(WindowEvent::Created(10, 0));
    state.handle_window_event(WindowEvent::Created(10, 0));
    state.handle_window_event(WindowEvent::Focused(10, 0));
    state.handle_window_event(WindowEvent::Hidden(10, 0));
    state.handle_window_event(WindowEvent::Minimized(10, 0));
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.temporary_ignores.contains_key(&10));

    state.injected_enumerated_windows = Some(vec![info(10, "Tiled", "TiledClass", 1010)]);
    assert!(matches!(
        state.handle_command(IpcCommand::Refresh),
        IpcResponse::Ok
    ));
    assert!(state.find_window_workspace(10).is_none());

    let config = state.config.clone();
    state.apply_config(config);
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.temporary_ignores.contains_key(&10));

    state.paused = false;
    let ignored_token = state.temporary_ignores.get(&10).unwrap().token;
    assert_eq!(
        state.injected_lifetime_tokens.get(&10),
        Some(&ignored_token)
    );
    state.release_all_windows().unwrap();
    assert!(state.paused);
    assert!(state.temporary_ignores.contains_key(&10));
    assert_eq!(
        state.injected_lifetime_tokens.get(&10),
        Some(&ignored_token)
    );
    assert!(state.find_window_workspace(20).is_some());
    assert!(!state.all_managed_window_ids().contains(&10));

    state.toggle_pause("test resume after ignore").unwrap();
    assert!(state.temporary_ignores.contains_key(&10));
    assert!(!state.paused);
}

#[test]
fn new_daemon_has_empty_temporary_ignore_set() {
    let state = state();
    assert!(state.temporary_ignores.is_empty());
}

#[test]
fn hwnd_reuse_and_delayed_destroy_preserve_new_lifetime() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    let old_token = state.temporary_ignores.get(&10).unwrap().token;

    state.injected_lifetime_tokens.insert(10, old_token + 99);
    state.handle_window_event(WindowEvent::Created(10, 0));
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.temporary_ignores.contains_key(&10));

    ignore_foreground(&mut state, 10);
    let new_token = state.temporary_ignores.get(&10).unwrap().token;
    assert_ne!(new_token, old_token);
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert_eq!(
        state.temporary_ignores.get(&10).map(|entry| entry.token),
        Some(new_token)
    );
    assert!(state.find_window_workspace(10).is_none());
}

#[test]
fn stale_identity_is_pruned_and_failed_read_stays_closed() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    state.injected_lifetime_tokens.remove(&10);
    assert!(matches!(
        state.try_admit_window(10, crate::event_handler::AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    ));
    assert!(state.find_window_workspace(10).is_some());

    ignore_foreground(&mut state, 10);
    state.injected_identity_read_error =
        Some(IdentityReadError::Transient("identity api failed".into()));
    state.handle_window_event(WindowEvent::Created(10, 0));
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.temporary_ignores.contains_key(&10));
}

#[test]
fn readmit_rejects_keep_ignore_for_rule_elevation_and_ineligible() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    state.config.window_rules.push(config::WindowRule {
        match_class: Some("TiledClass".to_string()),
        action: config::WindowAction::Ignore,
        ..Default::default()
    });
    state.compiled_rules = state.config.compile_window_rules();
    set_foreground(&mut state, 10);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("persistent Ignore"));
    assert!(state.temporary_ignores.contains_key(&10));
    assert!(state.find_window_workspace(10).is_none());

    let mut elevated = managed_state();
    ignore_foreground(&mut elevated, 20);
    elevated
        .injected_manage_block
        .insert(20, ManageBlock::HigherIntegrity);
    set_foreground(&mut elevated, 20);
    let message = error_message(elevated.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("elevation"));
    assert!(elevated.temporary_ignores.contains_key(&20));

    let mut ineligible = managed_state();
    set_foreground(&mut ineligible, 99);
    let message = error_message(ineligible.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("not managed"));
}

#[test]
fn explicit_readmit_overrides_workspace_routing_without_focus_switch() {
    let mut config = Config::default();
    config.behavior.focus_new_windows = false;
    config.window_rules.push(config::WindowRule {
        match_class: Some("RoutedClass".to_string()),
        open_on_workspace: Some(5),
        action: config::WindowAction::Tile,
        ..Default::default()
    });
    let mut state = AppState::new_with_config(
        config,
        vec![MonitorInfo {
            monitor_path: None,
            id: 1,
            rect: Rect::new(0, 0, 1920, 1080),
            work_area: Rect::new(0, 0, 1920, 1040),
            is_primary: true,
            device_name: "DISPLAY1".to_string(),
            scale_factor: 1.0,
        }],
    );
    inject(&mut state, 40, "Routed", "RoutedClass", 1040);
    state.handle_window_event(WindowEvent::Created(40, 0));
    assert_eq!(state.find_window_workspace(40), Some((1, 4)));
    assert_eq!(state.active_workspace_idx(1), 0);
    let focused_monitor = state.focused_monitor;
    state.previous_focused_hwnd = Some(10);

    ignore_foreground(&mut state, 40);
    set_foreground(&mut state, 40);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert_eq!(state.find_window_workspace(40), Some((1, 0)));
    assert_eq!(state.active_workspace_idx(1), 0);
    assert_eq!(state.focused_monitor, focused_monitor);
    assert_eq!(state.previous_focused_hwnd, Some(40));
    assert_eq!(state.last_border_show_hwnd.load(Ordering::Relaxed), 40);
    assert_eq!(state.last_broadcast_focused, Some((1, Some(40))));
    assert_eq!(
        state.focused_workspace().unwrap().focused_window(),
        Some(40)
    );
    state.handle_window_event(WindowEvent::Created(40, 0));
    assert_eq!(
        state
            .all_managed_window_ids()
            .iter()
            .filter(|&&id| id == 40)
            .count(),
        1
    );
}

#[test]
fn stamp_and_drain_failures_keep_ownership_and_pause() {
    let mut state = managed_state();
    let paused = state.paused;
    set_foreground(&mut state, 10);
    state.injected_identity_stamp_error = Some("stamp failed".into());
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("stamp"));
    assert!(state.find_window_workspace(10).is_some());
    assert!(state.temporary_ignores.is_empty());
    assert_eq!(state.paused, paused);

    set_foreground(&mut state, 10);
    let (finish_tx, finish_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || finish_rx.recv().unwrap());
    state.pending_apply_workers.push(handle);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert!(state.find_window_workspace(10).is_some());
    assert!(state.temporary_ignores.is_empty());
    assert_eq!(state.paused, paused);
    assert!(state.pending_idle_layout_reapply);
    assert_eq!(
        state
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst),
        0
    );
    finish_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.pending_apply_workers[0].is_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn readmit_drain_failure_keeps_ignore_and_pause() {
    let mut state = managed_state();
    let paused = state.paused;
    ignore_foreground(&mut state, 10);
    set_foreground(&mut state, 10);
    let (finish_tx, finish_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || finish_rx.recv().unwrap());
    state.pending_apply_workers.push(handle);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains ignored"));
    assert!(state.temporary_ignores.contains_key(&10));
    assert!(state.find_window_workspace(10).is_none());
    assert_eq!(state.paused, paused);
    assert!(state.pending_idle_layout_reapply);
    finish_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.pending_apply_workers[0].is_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn animation_barrier_failure_keeps_managed_window() {
    let mut state = managed_state();
    let paused = state.paused;
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
    let worker = crate::animation_worker::AnimationWorkerHandle::spawn(
        event_tx,
        state.apply_worker_cancelled.clone(),
    )
    .unwrap();
    let unblock = worker.block_for_test();
    state.animation_worker_control = Some(worker.control());
    set_foreground(&mut state, 10);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert!(state.find_window_workspace(10).is_some());
    assert_eq!(state.paused, paused);
    assert!(state.pending_idle_layout_reapply);
    unblock.send(()).unwrap();
    assert!(worker.control().wait_for_barrier(Duration::from_secs(2)));
}

#[test]
fn native_restore_failure_keeps_window_managed() {
    let mut state = managed_state();
    let paused = state.paused;
    let focused_monitor = state.focused_monitor;
    state.window_managed_at.insert(10, Instant::now());
    state.tab_title_overrides.insert(10, "owned".into());
    state.snap_disabled_hwnds.insert(10);
    state.sticky_windows.insert(10);
    state.previous_focused_hwnd = Some(10);
    state
        .last_placed_layout_rects
        .insert(10, Rect::new(1, 2, 3, 4));
    set_foreground(&mut state, 10);
    state.injected_native_restore_error = Some("restore failed".into());
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert!(message.contains("restore failed"));
    assert!(!message.contains("was unmanaged"));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert!(!state.temporary_ignores.contains_key(&10));
    assert!(state.all_managed_window_ids().contains(&10));
    assert_eq!(state.paused, paused);
    assert_eq!(state.focused_monitor, focused_monitor);
    assert_eq!(state.previous_focused_hwnd, Some(10));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("owned")
    );
    assert!(state.snap_disabled_hwnds.contains(&10));
    assert!(state.sticky_windows.contains(&10));
    assert!(state.window_managed_at.contains_key(&10));
    assert_eq!(
        state.last_placed_layout_rects.get(&10),
        Some(&Rect::new(1, 2, 3, 4))
    );
    assert_eq!(
        state.injected_native_uncloak_count.load(Ordering::Relaxed),
        0
    );
    assert!(!state.injected_lifetime_tokens.contains_key(&10));
    assert!(state.pending_idle_layout_reapply);
    assert!(state.find_window_workspace(20).is_some());
    assert_eq!(state.find_window_workspace(30), Some((1, 1)));
}

#[test]
fn native_restore_failure_preserves_in_membership_drag() {
    let mut state = managed_state();
    state.drag_state = Some(in_membership_drag(10));
    state.pending_drag_hint = Some(DragHintAction::ShowGhost {
        rect: Rect::new(100, 0, 400, 600),
    });
    set_foreground(&mut state, 10);
    state.injected_native_restore_error = Some("restore failed".into());
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert!(!state.temporary_ignores.contains_key(&10));
    assert_eq!(
        state.injected_native_uncloak_count.load(Ordering::Relaxed),
        0
    );
    assert!(!state.injected_lifetime_tokens.contains_key(&10));
    assert!(state.pending_idle_layout_reapply);
    let drag = state
        .drag_state
        .as_ref()
        .expect("in-membership drag must survive restore failure");
    assert_eq!(drag.hwnd, 10);
    assert!(!drag.removed_from_source);
    assert!(matches!(
        state.pending_drag_hint,
        Some(DragHintAction::ShowGhost { .. })
    ));
}

#[test]
fn native_restore_failure_preserves_active_resize() {
    let mut state = managed_state();
    seed_resize_session(&mut state, 10);
    set_foreground(&mut state, 10);
    state.injected_native_restore_error = Some("restore failed".into());
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert!(!state.temporary_ignores.contains_key(&10));
    assert_eq!(state.resize_hwnd, Some(10));
    assert_eq!(state.resize_preview_target, Some(Rect::new(0, 0, 800, 600)));
    assert_eq!(
        state.resize_preview_display_rect,
        Some(Rect::new(0, 0, 800, 600))
    );
    assert!(state.pending_resize_animation.is_some());
    assert!(state.last_resize_hint_update.is_some());
    assert!(!state.resize_preview_cancel.load(Ordering::Relaxed));
    assert!(matches!(
        state.pending_drag_hint,
        Some(DragHintAction::ShowGhost { .. })
    ));
    assert_eq!(
        state.injected_native_uncloak_count.load(Ordering::Relaxed),
        0
    );
    assert!(!state.injected_lifetime_tokens.contains_key(&10));
    assert!(state.pending_idle_layout_reapply);
}

#[test]
fn paused_explicit_readmit_does_not_suppress_snap() {
    let mut state = managed_state();
    state.injected_snap_disable_override = Some(Ok(true));
    ignore_foreground(&mut state, 10);
    assert!(state.paused);
    let attempts_before = state
        .injected_snap_disable_attempt_count
        .load(Ordering::Relaxed);
    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(state.paused);
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.snap_disabled_hwnds.contains(&10));
    assert_eq!(
        state
            .injected_snap_disable_attempt_count
            .load(Ordering::Relaxed),
        attempts_before
    );
}

#[test]
fn unpaused_explicit_readmit_suppresses_snap() {
    let mut state = managed_state();
    state.injected_snap_disable_override = Some(Ok(true));
    ignore_foreground(&mut state, 10);
    state.paused = false;
    state.reduce_motion = true;
    state.injected_apply_placements_behavior =
        Some(TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO));
    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(!state.paused);
    assert!(state.find_window_workspace(10).is_some());
    assert!(state.snap_disabled_hwnds.contains(&10));
    assert!(
        state
            .injected_snap_disable_attempt_count
            .load(Ordering::Relaxed)
            >= 1
    );
}

#[test]
fn successful_resume_suppresses_snap_after_paused_readmit() {
    let mut state = managed_state();
    state.injected_snap_disable_override = Some(Ok(true));
    ignore_foreground(&mut state, 10);
    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(state.paused);
    assert!(!state.snap_disabled_hwnds.contains(&10));
    state.reduce_motion = true;
    state.injected_apply_placements_behavior =
        Some(TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO));
    state
        .toggle_pause("test resume after paused readmit")
        .unwrap();
    assert!(!state.paused);
    assert!(state.snap_disabled_hwnds.contains(&10));
    assert!(
        state
            .injected_snap_disable_attempt_count
            .load(Ordering::Relaxed)
            >= 1
    );
}

#[test]
fn failed_resume_does_not_suppress_snap_after_paused_readmit() {
    let mut state = managed_state();
    state.injected_snap_disable_override = Some(Ok(true));
    ignore_foreground(&mut state, 10);
    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    let attempts = state
        .injected_snap_disable_attempt_count
        .load(Ordering::Relaxed);
    state.apply_worker_cancelled.store(true, Ordering::SeqCst);
    let err = state
        .toggle_pause("test failed resume after paused readmit")
        .unwrap_err();
    assert!(err.to_string().contains("shutdown/revert cleanup"));
    assert!(state.paused);
    assert!(!state.snap_disabled_hwnds.contains(&10));
    assert_eq!(
        state
            .injected_snap_disable_attempt_count
            .load(Ordering::Relaxed),
        attempts
    );
}

#[test]
fn recently_hidden_recovery_does_not_readmit_ignored_window() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    state.recently_hidden_hwnds.insert(
        10,
        RecentlyHiddenEntry {
            hidden_at: Instant::now(),
            managed_token: None,
        },
    );
    state.handle_window_event(WindowEvent::Focused(10, 0));
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.temporary_ignores.contains_key(&10));
}

#[test]
fn delayed_destroy_skips_cleanup_for_reused_managed_and_ignored_hwnd() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    let old_token = state.temporary_ignores.get(&10).unwrap().token;
    state.injected_lifetime_tokens.insert(10, old_token + 99);
    state.handle_window_event(WindowEvent::Created(10, 0));
    assert!(state.find_window_workspace(10).is_some());
    state.tab_title_overrides.insert(10, "replacement".into());
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("replacement")
    );

    let mut ignored = managed_state();
    ignore_foreground(&mut ignored, 20);
    ignored.tab_title_overrides.insert(20, "ignored".into());
    ignored.handle_window_event(WindowEvent::Destroyed(20));
    assert!(ignored.temporary_ignores.contains_key(&20));
    assert!(ignored.find_window_workspace(20).is_none());
    assert_eq!(
        ignored.tab_title_overrides.get(&20).map(String::as_str),
        Some("ignored")
    );
}

#[test]
fn production_equivalent_dead_identity_prunes_ignore() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    state.injected_identity_read_error = Some(IdentityReadError::Gone);
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert!(state.temporary_ignores.is_empty());
    assert!(state.find_window_workspace(10).is_none());
    assert!(!state.all_managed_window_ids().contains(&10));
}

#[test]
fn injected_live_unmarked_hwnd_skips_delayed_destroy_cleanup() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    state.injected_lifetime_tokens.remove(&10);
    state.injected_live_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 0));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    state.tab_title_overrides.insert(10, "replacement".into());
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("replacement")
    );
}

#[test]
fn apply_layout_failure_is_truthful_on_unmanage_and_readmit() {
    let mut unmanage = managed_state();
    unmanage.reduce_motion = true;
    unmanage.paused = false;
    unmanage
        .apply_worker_cancelled
        .store(true, Ordering::SeqCst);
    set_foreground(&mut unmanage, 10);
    let message = error_message(unmanage.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("layout failed"));
    assert!(unmanage.find_window_workspace(10).is_none());
    assert!(unmanage.temporary_ignores.contains_key(&10));
    assert!(!unmanage.all_managed_window_ids().contains(&10));

    let mut readmit = managed_state();
    ignore_foreground(&mut readmit, 10);
    readmit.reduce_motion = true;
    readmit.paused = false;
    readmit.apply_worker_cancelled.store(true, Ordering::SeqCst);
    set_foreground(&mut readmit, 10);
    let message = error_message(readmit.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("re-admitted"));
    assert!(message.contains("layout failed"));
    assert!(readmit.find_window_workspace(10).is_some());
    assert!(!readmit.temporary_ignores.contains_key(&10));
    assert_eq!(
        readmit
            .all_managed_window_ids()
            .iter()
            .filter(|&&id| id == 10)
            .count(),
        1
    );
}

#[test]
fn unmanage_clears_owned_tab_title_and_survives_hwnd_reuse() {
    let mut state = managed_state();
    state.tab_title_overrides.insert(10, "owned".into());
    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(!state.tab_title_overrides.contains_key(&10));
    assert!(state.temporary_ignores.contains_key(&10));

    let old_token = state.temporary_ignores.get(&10).unwrap().token;
    state.injected_lifetime_tokens.insert(10, old_token + 7);
    state.handle_window_event(WindowEvent::Created(10, 0));
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.temporary_ignores.contains_key(&10));
}

#[test]
fn identity_mismatch_reflows_peers_without_restoring_native() {
    let mut state = managed_state();
    record_peer_placements(&mut state);
    state.injected_native_restore_error = Some("must not restore onto replacement".into());
    state.injected_identity_read_override = Some(Ok(Some(u64::MAX)));
    set_foreground(&mut state, 10);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("not ignored"));
    assert!(
        !message.contains("must not restore"),
        "mismatch must not restore native state onto the replacement: {message}"
    );
    assert!(state.find_window_workspace(10).is_none());
    assert!(!state.temporary_ignores.contains_key(&10));
    assert!(state.find_window_workspace(20).is_some());
    assert!(state.find_window_workspace(30).is_some());
    let batches = state.injected_apply_placements_batches.lock().unwrap();
    assert_eq!(batches.len(), 1, "peers reflow in one placement batch");
    assert!(
        batches[0].contains(&20),
        "peer 20 must be placed: {batches:?}"
    );
    assert!(
        !batches[0].contains(&10),
        "the replaced window must not be placed: {batches:?}"
    );
}

#[test]
fn failed_drain_reapplies_only_after_workers_idle() {
    let mut state = managed_state();
    record_peer_placements(&mut state);
    set_foreground(&mut state, 10);
    let (finish_tx, finish_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || finish_rx.recv().unwrap());
    state.pending_apply_workers.push(handle);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.paused);
    assert_eq!(
        state.try_consume_idle_layout_reapply(),
        IdleLayoutReapply::Waiting
    );
    assert_eq!(
        state
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst),
        0
    );

    finish_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.pending_apply_workers[0].is_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    assert_eq!(
        consume_idle_until_settled(&mut state),
        IdleLayoutReapply::Applied
    );
    assert!(!state.pending_idle_layout_reapply);
    assert!(!state.paused);
    assert!(state.find_window_workspace(10).is_some());
    assert!(
        placement_batches_contain(&state, 20),
        "idle reapply must place remaining peer 20, got {:?}",
        state.injected_apply_placements_batches.lock().unwrap()
    );
}

#[test]
fn failed_drain_reapplies_after_animation_barrier_idle() {
    let mut state = managed_state();
    record_peer_placements(&mut state);
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
    let worker = crate::animation_worker::AnimationWorkerHandle::spawn(
        event_tx,
        state.apply_worker_cancelled.clone(),
    )
    .unwrap();
    let unblock = worker.block_for_test();
    state.animation_worker_control = Some(worker.control());
    set_foreground(&mut state, 10);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert!(state.find_window_workspace(10).is_some());
    assert_eq!(
        state.try_consume_idle_layout_reapply(),
        IdleLayoutReapply::Waiting
    );
    assert_eq!(
        state
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst),
        0
    );
    unblock.send(()).unwrap();
    assert_eq!(
        consume_idle_until_settled(&mut state),
        IdleLayoutReapply::Applied
    );
    assert!(!state.paused);
    assert!(state.find_window_workspace(10).is_some());
    assert!(
        placement_batches_contain(&state, 20),
        "barrier-idle reapply must place remaining peer 20, got {:?}",
        state.injected_apply_placements_batches.lock().unwrap()
    );
}

#[test]
fn transient_identity_after_drain_reapplies_peers() {
    let mut state = managed_state();
    record_peer_placements(&mut state);
    set_foreground(&mut state, 10);
    state.injected_identity_read_override = Some(Err(IdentityReadError::Transient(
        "identity probe failed".into(),
    )));
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains managed"));
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.temporary_ignores.contains_key(&10));
    assert!(!state.paused);
    assert!(!state.pending_idle_layout_reapply);
    assert_eq!(
        state.try_consume_idle_layout_reapply(),
        IdleLayoutReapply::NotPending
    );
    assert!(
        placement_batches_contain(&state, 20),
        "transient-after-drain must reapply peer 20, got {:?}",
        state.injected_apply_placements_batches.lock().unwrap()
    );
}

#[test]
fn rejected_readmit_after_drain_reapplies_peers() {
    let mut state = managed_state();
    record_peer_placements(&mut state);
    ignore_foreground(&mut state, 10);
    let calls_after_unmanage = state
        .injected_apply_placements_call_count
        .load(Ordering::SeqCst);
    state.config.window_rules.push(config::WindowRule {
        match_class: Some("TiledClass".into()),
        action: config::WindowAction::Ignore,
        ..Default::default()
    });
    state.compiled_rules = state.config.compile_window_rules();
    set_foreground(&mut state, 10);
    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));
    assert!(message.contains("remains ignored"));
    assert!(state.temporary_ignores.contains_key(&10));
    assert!(state.find_window_workspace(10).is_none());
    assert!(!state.paused);
    assert!(!state.pending_idle_layout_reapply);
    assert!(
        state
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst)
            > calls_after_unmanage
    );
    assert!(
        last_placement_batch(&state).contains(&20),
        "rejected readmit after drain must reapply peer 20, last batch {:?}",
        last_placement_batch(&state)
    );
}

#[test]
fn unmanage_cancels_unfinished_move_size_so_end_does_not_reinsert() {
    let mut state = managed_state();
    state.drag_state = Some(in_membership_drag(10));
    ignore_foreground(&mut state, 10);
    assert!(state.drag_state.is_none());
    assert!(matches!(
        state.pending_drag_hint,
        Some(DragHintAction::Hide)
    ));
    state.handle_window_event(WindowEvent::MoveSizeEnd(10));
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.temporary_ignores.contains_key(&10));
    assert_eq!(
        state
            .all_managed_window_ids()
            .iter()
            .filter(|&&id| id == 10)
            .count(),
        0
    );
}

#[test]
fn unmanage_cancels_active_resize_so_end_does_not_reinsert() {
    let mut state = managed_state();
    seed_resize_session(&mut state, 10);
    ignore_foreground(&mut state, 10);
    assert_eq!(state.resize_hwnd, None);
    assert!(state.resize_preview_target.is_none());
    assert!(state.resize_preview_display_rect.is_none());
    assert!(state.pending_resize_animation.is_none());
    assert!(state.last_resize_hint_update.is_none());
    assert!(state.resize_preview_cancel.load(Ordering::Relaxed));
    assert!(matches!(
        state.pending_drag_hint,
        Some(DragHintAction::Hide)
    ));
    state.handle_window_event(WindowEvent::MoveSizeEnd(10));
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.temporary_ignores.contains_key(&10));
}

#[test]
fn dead_ignored_hwnd_does_not_clear_live_focus() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    state.previous_focused_hwnd = Some(20);
    state.last_broadcast_focused = Some((1, Some(20)));
    let hides_before = state.border_hide_count.load(Ordering::Relaxed);
    state.injected_identity_read_error = Some(IdentityReadError::Gone);
    state.handle_window_event(WindowEvent::Focused(10, 0));
    assert_eq!(state.previous_focused_hwnd, Some(20));
    assert_eq!(state.last_broadcast_focused, Some((1, Some(20))));
    assert_eq!(
        state.border_hide_count.load(Ordering::Relaxed),
        hides_before
    );
}

#[test]
fn ordinary_apply_waits_for_pending_recovery_animation_barrier() {
    let mut state = managed_state();
    record_peer_placements(&mut state);
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
    let worker = crate::animation_worker::AnimationWorkerHandle::spawn(
        event_tx,
        state.apply_worker_cancelled.clone(),
    )
    .unwrap();
    let unblock = worker.block_for_test();
    state.animation_worker_control = Some(worker.control());
    state.pending_idle_layout_reapply = true;

    assert_eq!(
        state.apply_layout().unwrap(),
        LayoutApplyOutcome::DeferredByRecoveryBarrier
    );

    assert!(state.pending_idle_layout_reapply);
    assert_eq!(
        state
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst),
        0,
        "ordinary apply must not dispatch while recovery's animation barrier is busy"
    );
    unblock.send(()).unwrap();
    assert!(worker.control().wait_for_barrier(Duration::from_secs(2)));
    assert_eq!(state.apply_layout().unwrap(), LayoutApplyOutcome::Completed);
    assert!(!state.pending_idle_layout_reapply);
    assert!(
        state
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst)
            > 0
    );
}

#[test]
fn pending_recovery_retries_failed_apply_then_clears_only_after_success() {
    let mut state = managed_state();
    state.reduce_motion = true;
    state.paused = false;
    state.injected_apply_placements_behavior = Some(TestApplyPlacementsBehavior::Scripted(vec![
        TestApplyPlacementsStep {
            delay: Duration::ZERO,
            outcome: TestApplyPlacementsOutcome::Fail,
        },
        TestApplyPlacementsStep {
            delay: Duration::ZERO,
            outcome: TestApplyPlacementsOutcome::Succeed {
                landings: Vec::new(),
            },
        },
    ]));
    state.pending_idle_layout_reapply = true;

    match state.try_consume_idle_layout_reapply() {
        IdleLayoutReapply::Failed { message } => {
            assert!(
                message.contains("injected apply_placements failure"),
                "first recovery placement error must keep its provenance, got {message}"
            );
        }
        other => panic!("expected Failed, got {other:?}"),
    }
    assert!(state.pending_idle_layout_reapply);
    assert_eq!(state.idle_layout_reapply_failures, 1);

    assert_eq!(
        state.try_consume_idle_layout_reapply(),
        IdleLayoutReapply::Applied
    );
    assert!(!state.pending_idle_layout_reapply);
    assert_eq!(state.idle_layout_reapply_failures, 0);
}

#[test]
fn pending_recovery_defers_after_bounded_failures_without_clearing_request() {
    let mut state = managed_state();
    state.reduce_motion = true;
    state.paused = false;
    state.injected_apply_placements_behavior =
        Some(TestApplyPlacementsBehavior::SleepAndFail(Duration::ZERO));
    state.pending_idle_layout_reapply = true;

    for attempt in 1..=3 {
        match state.try_consume_idle_layout_reapply() {
            IdleLayoutReapply::Failed { message } => {
                assert!(
                    message.contains("injected apply_placements failure"),
                    "recovery attempt {attempt} must keep placement error provenance, got {message}"
                );
            }
            other => panic!("expected Failed on attempt {attempt}, got {other:?}"),
        }
    }
    assert!(state.pending_idle_layout_reapply);
    assert_eq!(state.idle_layout_reapply_failures, 3);
    assert!(!state.idle_layout_reapply_timer_needed());
}

#[test]
fn reused_ignored_hwnd_clears_old_caches_before_preserving_new_lifetime() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    let old_token = state.temporary_ignores.get(&10).unwrap().token;
    seed_recycled_lifetime_caches(&mut state, 10);

    state.injected_lifetime_tokens.insert(10, old_token + 1);
    state.handle_window_event(WindowEvent::Created(10, 0));

    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert!(!state.temporary_ignores.contains_key(&10));
    assert_recycled_lifetime_caches_cleared(&state, 10);

    state.overview_icon_cache.insert(10, Some(0x5678));
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(state.overview_icon_cache.get(&10), Some(&Some(0x5678)));
}

#[test]
fn delayed_destroy_before_created_retires_old_ignored_lifetime_caches() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    let old_token = state.temporary_ignores.get(&10).unwrap().token;
    seed_recycled_lifetime_caches(&mut state, 10);
    state.injected_lifetime_tokens.insert(10, old_token + 1);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert!(!state.temporary_ignores.contains_key(&10));
    assert_recycled_lifetime_caches_cleared(&state, 10);
    state.handle_window_event(WindowEvent::Created(10, 0));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));

    state.overview_icon_cache.insert(10, Some(0x5678));
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(state.overview_icon_cache.get(&10), Some(&Some(0x5678)));
}

#[test]
fn explicit_mismatch_retires_old_caches_before_automatic_admission() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    let old_token = state.temporary_ignores.get(&10).unwrap().token;
    seed_recycled_lifetime_caches(&mut state, 10);
    state.injected_lifetime_tokens.insert(10, old_token + 1);
    set_foreground(&mut state, 10);

    let message = error_message(state.handle_command(IpcCommand::ToggleIgnore));

    assert!(message.contains("not the ignored lifetime"));
    assert!(!state.temporary_ignores.contains_key(&10));
    assert_recycled_lifetime_caches_cleared(&state, 10);
    state.handle_window_event(WindowEvent::Created(10, 0));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));

    state.overview_icon_cache.insert(10, Some(0x5678));
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(state.overview_icon_cache.get(&10), Some(&Some(0x5678)));
}

#[test]
fn pending_recovery_respects_paused_and_cancelled_guards_before_barrier() {
    let mut paused = managed_state();
    let (paused_tx, _paused_rx) = tokio::sync::mpsc::channel(4);
    let paused_worker = crate::animation_worker::AnimationWorkerHandle::spawn(
        paused_tx,
        paused.apply_worker_cancelled.clone(),
    )
    .unwrap();
    let paused_unblock = paused_worker.block_for_test();
    paused.animation_worker_control = Some(paused_worker.control());
    paused.pending_idle_layout_reapply = true;

    assert_eq!(
        paused.apply_layout().unwrap(),
        LayoutApplyOutcome::Completed
    );
    assert_eq!(
        paused
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst),
        0
    );
    paused_unblock.send(()).unwrap();

    let mut cancelled = managed_state();
    cancelled.paused = false;
    let (cancelled_tx, _cancelled_rx) = tokio::sync::mpsc::channel(4);
    let cancelled_worker = crate::animation_worker::AnimationWorkerHandle::spawn(
        cancelled_tx,
        cancelled.apply_worker_cancelled.clone(),
    )
    .unwrap();
    let cancelled_unblock = cancelled_worker.block_for_test();
    cancelled.animation_worker_control = Some(cancelled_worker.control());
    cancelled.pending_idle_layout_reapply = true;
    cancelled
        .apply_worker_cancelled
        .store(true, Ordering::SeqCst);

    let error = cancelled.apply_layout().unwrap_err();
    assert!(error.to_string().contains("shutdown/revert cleanup"));
    assert_eq!(
        cancelled
            .injected_apply_placements_call_count
            .load(Ordering::SeqCst),
        0
    );
    cancelled_unblock.send(()).unwrap();
}

fn ignored_token(state: &AppState, hwnd: u64) -> u64 {
    state
        .temporary_ignores
        .get(&hwnd)
        .expect("hwnd should still be temporarily ignored")
        .token
}

fn assert_ignore_map_intact_without_readmit(state: &AppState, hwnd: u64, token: u64) {
    assert_eq!(
        state.temporary_ignores.get(&hwnd).map(|entry| entry.token),
        Some(token)
    );
    assert!(state.find_window_workspace(hwnd).is_none());
}

fn known_window_read_delta(state: &AppState, hwnd: u64) -> (bool, usize) {
    let before = state.injected_identity_read_count.load(Ordering::SeqCst);
    let known = state.is_known_window(hwnd);
    let after = state.injected_identity_read_count.load(Ordering::SeqCst);
    (known, after.saturating_sub(before))
}

#[test]
fn shutdown_clears_matching_ignore_token_and_is_idempotent() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    ignore_foreground(&mut state, 20);
    let token_10 = ignored_token(&state, 10);
    let token_20 = ignored_token(&state, 20);
    assert_eq!(state.injected_lifetime_tokens.get(&10), Some(&token_10));
    assert_eq!(state.injected_lifetime_tokens.get(&20), Some(&token_20));

    state.begin_shutdown_or_revert();

    assert!(!state.injected_lifetime_tokens.contains_key(&10));
    assert!(!state.injected_lifetime_tokens.contains_key(&20));
    assert_ignore_map_intact_without_readmit(&state, 10, token_10);
    assert_ignore_map_intact_without_readmit(&state, 20, token_20);

    state.injected_identity_clear_error = Some("second pass must not clear".into());
    state.begin_shutdown_or_revert();
    assert_eq!(
        state.injected_identity_clear_error.as_deref(),
        Some("second pass must not clear")
    );
    assert!(!state.injected_lifetime_tokens.contains_key(&10));
    assert_ignore_map_intact_without_readmit(&state, 10, token_10);
}

#[test]
fn shutdown_does_not_clear_mismatched_or_missing_ignore_tokens() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    ignore_foreground(&mut state, 20);
    let token_10 = ignored_token(&state, 10);
    let token_20 = ignored_token(&state, 20);
    let recycled = token_10 + 99;
    state.injected_lifetime_tokens.insert(10, recycled);
    state.injected_lifetime_tokens.remove(&20);
    state.injected_identity_clear_error = Some("must not clear".into());

    state.begin_shutdown_or_revert();

    assert_eq!(state.injected_lifetime_tokens.get(&10), Some(&recycled));
    assert!(!state.injected_lifetime_tokens.contains_key(&20));
    assert_eq!(
        state.injected_identity_clear_error.as_deref(),
        Some("must not clear")
    );
    assert_ignore_map_intact_without_readmit(&state, 10, token_10);
    assert_ignore_map_intact_without_readmit(&state, 20, token_20);
}

#[test]
fn shutdown_skips_gone_and_transient_ignore_token_clears() {
    let mut gone = managed_state();
    ignore_foreground(&mut gone, 10);
    let gone_token = ignored_token(&gone, 10);
    gone.injected_identity_read_error = Some(IdentityReadError::Gone);
    gone.injected_identity_clear_error = Some("gone must not clear".into());
    gone.begin_shutdown_or_revert();
    assert_eq!(gone.injected_lifetime_tokens.get(&10), Some(&gone_token));
    assert_eq!(
        gone.injected_identity_clear_error.as_deref(),
        Some("gone must not clear")
    );
    assert_ignore_map_intact_without_readmit(&gone, 10, gone_token);

    let mut transient = managed_state();
    ignore_foreground(&mut transient, 10);
    let transient_token = ignored_token(&transient, 10);
    transient.injected_identity_read_error = Some(IdentityReadError::Transient(
        "injected identity read failure".into(),
    ));
    transient.injected_identity_clear_error = Some("transient must not clear".into());
    transient.begin_shutdown_or_revert();
    assert_eq!(
        transient.injected_lifetime_tokens.get(&10),
        Some(&transient_token)
    );
    assert_eq!(
        transient.injected_identity_clear_error.as_deref(),
        Some("transient must not clear")
    );
    assert_ignore_map_intact_without_readmit(&transient, 10, transient_token);
}

#[test]
fn shutdown_continues_after_ignore_token_clear_error() {
    let mut state = managed_state();
    ignore_foreground(&mut state, 10);
    let token_10 = ignored_token(&state, 10);
    state.injected_identity_clear_error = Some("RemovePropW failed".into());

    let workers = state.begin_shutdown_or_revert();

    assert!(workers.is_empty());
    assert!(state.apply_worker_cancelled.load(Ordering::SeqCst));
    assert_eq!(state.injected_lifetime_tokens.get(&10), Some(&token_10));
    assert!(state.injected_identity_clear_error.is_none());
    assert_ignore_map_intact_without_readmit(&state, 10, token_10);
}

#[test]
fn is_known_window_uses_one_identity_read_for_ignored_hwnds() {
    let mut matching = managed_state();
    ignore_foreground(&mut matching, 10);
    let (known, reads) = known_window_read_delta(&matching, 10);
    assert!(known);
    assert_eq!(reads, 1);

    let mut transient = managed_state();
    ignore_foreground(&mut transient, 10);
    transient.injected_identity_read_error = Some(IdentityReadError::Transient(
        "injected identity read failure".into(),
    ));
    let (known, reads) = known_window_read_delta(&transient, 10);
    assert!(known);
    assert_eq!(reads, 1);

    let mut gone = managed_state();
    ignore_foreground(&mut gone, 10);
    gone.injected_identity_read_error = Some(IdentityReadError::Gone);
    assert!(gone.injected_window_info.contains_key(&10));
    let (known, reads) = known_window_read_delta(&gone, 10);
    assert!(!known);
    assert_eq!(reads, 1);

    let mut mismatch_injected = managed_state();
    ignore_foreground(&mut mismatch_injected, 10);
    let token = ignored_token(&mismatch_injected, 10);
    mismatch_injected
        .injected_lifetime_tokens
        .insert(10, token + 1);
    let (known, reads) = known_window_read_delta(&mismatch_injected, 10);
    assert!(known);
    assert_eq!(reads, 1);

    let mut missing_injected = managed_state();
    ignore_foreground(&mut missing_injected, 10);
    missing_injected.injected_lifetime_tokens.remove(&10);
    let (known, reads) = known_window_read_delta(&missing_injected, 10);
    assert!(known);
    assert_eq!(reads, 1);

    let mut mismatch_unknown = managed_state();
    ignore_foreground(&mut mismatch_unknown, 10);
    let token = ignored_token(&mismatch_unknown, 10);
    mismatch_unknown
        .injected_lifetime_tokens
        .insert(10, token + 1);
    mismatch_unknown.injected_window_info.remove(&10);
    let (known, reads) = known_window_read_delta(&mismatch_unknown, 10);
    assert!(!known);
    assert_eq!(reads, 1);

    let mut missing_unknown = managed_state();
    ignore_foreground(&mut missing_unknown, 10);
    missing_unknown.injected_lifetime_tokens.remove(&10);
    missing_unknown.injected_window_info.remove(&10);
    let (known, reads) = known_window_read_delta(&missing_unknown, 10);
    assert!(!known);
    assert_eq!(reads, 1);

    let managed = managed_state();
    let (known, reads) = known_window_read_delta(&managed, 10);
    assert!(known);
    assert_eq!(reads, 0);
}
