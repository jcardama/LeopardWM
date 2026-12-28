use crate::event_handler::{AdmissionKind, AdmitOutcome};
use crate::state::{
    AppState, DragPreviewMode, DragState, MoveOrigin, StashedMonitorLayout,
    TestApplyPlacementsBehavior, DRAG_PLACEHOLDER_HWND,
};
use crate::temporary_ignore::IdentityReadError;
use leopardwm_core_layout::Rect;
use leopardwm_ipc::{IpcCommand, IpcEvent, IpcResponse};
use leopardwm_platform_win32::{ManageBlock, MonitorInfo, WindowEvent, WindowInfo};
use std::time::{Duration, Instant};

fn state() -> AppState {
    AppState::new_with_config(
        crate::config::Config::default(),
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

fn set_foreground(state: &mut AppState, hwnd: u64) {
    state.injected_foreground_hwnd = Some(Some(hwnd));
    state.injected_foreground_is_valid = Some(true);
}

fn admit(state: &mut AppState, hwnd: u64) -> u64 {
    inject(state, hwnd, "Managed", "ManagedClass", 2010);
    let outcome = state.try_admit_window(hwnd, AdmissionKind::Automatic);
    assert_eq!(
        outcome,
        AdmitOutcome::Admitted,
        "hwnd {hwnd} should be admitted"
    );
    recorded_token(state, hwnd)
}

fn recorded_token(state: &AppState, hwnd: u64) -> u64 {
    let token = state
        .managed_lifetime_tokens
        .get(&hwnd)
        .copied()
        .unwrap_or_else(|| panic!("hwnd {hwnd} should have a managed lifetime record"));
    assert_eq!(state.injected_managed_tokens.get(&hwnd), Some(&token));
    token
}

fn membership_count(state: &AppState, hwnd: u64) -> usize {
    state
        .all_managed_window_ids()
        .iter()
        .filter(|&&id| id == hwnd)
        .count()
}

/// Tests treat every re-created HWND as a popup, and a window managed for less
/// than 30s is suppressed on the next Created. Recycle applies to a long-lived window.
fn backdate_admission(state: &mut AppState, hwnd: u64) {
    let managed_at = Instant::now()
        .checked_sub(Duration::from_secs(31))
        .expect("managed-at should predate the transient threshold");
    state.window_managed_at.insert(hwnd, managed_at);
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
    if stale_workspace.contains_window(hwnd) {
        let _ = stale_workspace.remove_window(hwnd);
        stale_workspace.remove_floating(hwnd);
    }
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
    state
        .tab_title_overrides
        .insert(hwnd, "old-title".to_string());
    state
        .last_placed_layout_rects
        .insert(hwnd, Rect::new(1, 2, 3, 4));
}

fn assert_recycled_lifetime_caches_cleared(state: &AppState, hwnd: u64) {
    assert!(!state.overview_icon_cache.contains_key(&hwnd));
    assert!(!state.move_origins.contains_key(&hwnd));
    assert_eq!(state.move_origins.get(&20).unwrap().sibling, None);
    assert!(state.stashed_monitor_layouts.values().all(|layout| layout
        .workspaces
        .iter()
        .all(|workspace| !workspace.contains_window(hwnd))));
    assert!(!state.tab_title_overrides.contains_key(&hwnd));
    assert!(!state.last_placed_layout_rects.contains_key(&hwnd));
}

fn simulate_missing_managed_token(state: &mut AppState, hwnd: u64) {
    state.injected_managed_tokens.remove(&hwnd);
    state.injected_live_hwnds.insert(hwnd);
}

fn focused_column_width(state: &AppState, hwnd: u64) -> i32 {
    let workspace = state
        .focused_workspace()
        .unwrap_or_else(|| panic!("hwnd {hwnd} should be on the focused workspace"));
    let (column, _) = workspace.rows()[0]
        .find_window_location(hwnd)
        .unwrap_or_else(|| panic!("hwnd {hwnd} should occupy a column"));
    workspace.columns()[column].width()
}

fn assert_replacement_uses_default_column_width(state: &AppState, hwnd: u64) {
    let width = focused_column_width(state, hwnd);
    let expected = state
        .focused_workspace()
        .unwrap_or_else(|| panic!("hwnd {hwnd} should be on the focused workspace"))
        .default_column_width();
    assert_ne!(
        width, 400,
        "hwnd {hwnd} inherited a destroyed window's width"
    );
    assert_eq!(width, expected);
}

#[test]
fn shell_cloaked_created_is_admitted_when_uncloaked() {
    let mut state = state();
    inject(&mut state, 10, "Store app", "ApplicationFrameWindow", 1010);
    state.injected_shell_cloaked_hwnds.insert(10);

    state.handle_window_event(WindowEvent::Created(10, 100));
    assert_eq!(membership_count(&state, 10), 0);
    state.injected_shell_cloaked_hwnds.remove(&10);
    state.handle_window_event(WindowEvent::Uncloaked(10, 200));

    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.focused_workspace().unwrap().columns().len(), 1);
    state.handle_window_event(WindowEvent::Hidden(10, 150));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
}

#[test]
fn still_cloaked_uncloak_retries_later() {
    let mut state = state();
    inject(&mut state, 10, "Store app", "ApplicationFrameWindow", 1010);
    state.injected_shell_cloaked_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 100));
    let started = Instant::now() - Duration::from_secs(1);
    state.shell_cloaked_at_admission.insert(10, started);
    state.handle_window_event(WindowEvent::Uncloaked(10, 200));
    assert_eq!(membership_count(&state, 10), 0);
    assert_eq!(state.shell_cloaked_at_admission.get(&10), Some(&started));

    state.injected_shell_cloaked_hwnds.remove(&10);
    state.handle_window_event(WindowEvent::Uncloaked(10, 300));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
}

#[test]
fn off_desktop_still_cloaked_uncloak_cancels_retry() {
    let mut state = state();
    inject(&mut state, 10, "Store app", "ApplicationFrameWindow", 1010);
    state.injected_shell_cloaked_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 100));
    state.injected_off_current_desktop_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Uncloaked(10, 200));
    assert_eq!(membership_count(&state, 10), 0);
    state.injected_shell_cloaked_hwnds.remove(&10);
    state.injected_off_current_desktop_hwnds.remove(&10);
    state.handle_window_event(WindowEvent::Uncloaked(10, 300));
    assert_eq!(membership_count(&state, 10), 0);
}

#[test]
fn expired_cloaked_create_is_not_admitted_on_uncloak() {
    let mut state = state();
    inject(&mut state, 10, "Store app", "ApplicationFrameWindow", 1010);
    state.injected_shell_cloaked_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 100));
    state.shell_cloaked_at_admission.insert(
        10,
        Instant::now() - crate::state::SHELL_CLOAK_RETRY_TTL - Duration::from_secs(1),
    );
    state.handle_window_event(WindowEvent::Created(10, 200));
    state.injected_shell_cloaked_hwnds.remove(&10);
    state.handle_window_event(WindowEvent::Uncloaked(10, 300));
    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.shell_cloaked_at_admission.contains_key(&10));
}

#[test]
fn unrecorded_and_other_desktop_uncloaks_do_not_admit() {
    let mut state = state();
    inject(
        &mut state,
        10,
        "Other desktop",
        "ApplicationFrameWindow",
        1010,
    );
    inject(&mut state, 20, "Unrecorded", "ApplicationFrameWindow", 1020);
    state.injected_shell_cloaked_hwnds.insert(10);
    state.injected_off_current_desktop_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 100));
    assert_eq!(membership_count(&state, 10), 0);
    state.injected_shell_cloaked_hwnds.remove(&10);
    state.injected_off_current_desktop_hwnds.remove(&10);

    state.handle_window_event(WindowEvent::Uncloaked(10, 200));
    state.handle_window_event(WindowEvent::Uncloaked(20, 200));
    assert_eq!(membership_count(&state, 10), 0);
    assert_eq!(membership_count(&state, 20), 0);
    assert!(state.focused_workspace().unwrap().columns().is_empty());
}

#[test]
fn recycled_cloaked_hwnd_on_other_desktop_is_not_admitted_on_uncloak() {
    let mut state = state();
    inject(&mut state, 10, "Store app", "ApplicationFrameWindow", 1010);
    state.injected_shell_cloaked_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 100));
    assert_eq!(membership_count(&state, 10), 0);

    state.injected_off_current_desktop_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 200));
    state.injected_shell_cloaked_hwnds.remove(&10);
    state.injected_off_current_desktop_hwnds.remove(&10);
    state.handle_window_event(WindowEvent::Uncloaked(10, 300));
    assert_eq!(membership_count(&state, 10), 0);
}

#[test]
fn later_automatic_rejection_cancels_uncloak_retry() {
    let mut state = state();
    inject(&mut state, 10, "Store app", "ApplicationFrameWindow", 1010);
    state.injected_shell_cloaked_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Created(10, 100));
    state.injected_shell_cloaked_hwnds.remove(&10);
    state
        .injected_manage_block
        .insert(10, ManageBlock::HigherIntegrity);
    state.handle_window_event(WindowEvent::Created(10, 200));
    assert_eq!(membership_count(&state, 10), 0);

    state.injected_manage_block.remove(&10);
    state.handle_window_event(WindowEvent::Uncloaked(10, 300));
    assert_eq!(membership_count(&state, 10), 0);
}

#[test]
fn uncloak_does_not_change_managed_layout_or_admit_destroyed_window() {
    let mut state = state();
    admit(&mut state, 10);
    inject(&mut state, 20, "Store app", "ApplicationFrameWindow", 1020);
    state.injected_shell_cloaked_hwnds.insert(20);
    state.handle_window_event(WindowEvent::Created(20, 100));
    assert_eq!(membership_count(&state, 20), 0);
    state.handle_window_event(WindowEvent::Destroyed(20));
    state.injected_shell_cloaked_hwnds.remove(&20);

    state.handle_window_event(WindowEvent::Uncloaked(10, 200));
    state.handle_window_event(WindowEvent::Uncloaked(20, 200));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(membership_count(&state, 20), 0);
    assert_eq!(state.focused_workspace().unwrap().columns().len(), 1);
}

#[test]
fn recycled_managed_hwnd_destroyed_before_create_drops_old_lifetime() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    seed_recycled_lifetime_caches(&mut state, 10);
    state.hidden_column_widths.insert(
        10,
        crate::state::HiddenColumnWidth {
            manual_width: false,
            hidden_at: Instant::now(),
            width: 400,
            managed_token: None,
        },
    );
    backdate_admission(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert_recycled_lifetime_caches_cleared(&state, 10);

    state.handle_window_event(WindowEvent::Created(10, 0));

    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(membership_count(&state, 10), 1);
    let new_token = recorded_token(&state, 10);
    assert_ne!(new_token, old_token);
    assert_recycled_lifetime_caches_cleared(&state, 10);
    assert_replacement_uses_default_column_width(&state, 10);
}

#[test]
fn recycled_managed_hwnd_created_before_destroy_keeps_replacement() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    seed_recycled_lifetime_caches(&mut state, 10);
    state.hidden_column_widths.insert(
        10,
        crate::state::HiddenColumnWidth {
            manual_width: false,
            hidden_at: Instant::now(),
            width: 400,
            managed_token: None,
        },
    );
    state.elevation_blocked.insert(
        10,
        crate::state::ElevationBlockedRecord {
            title: "old".to_string(),
            reason: ManageBlock::HigherIntegrity,
        },
    );
    simulate_missing_managed_token(&mut state, 10);

    state.handle_window_event(WindowEvent::Created(10, 0));

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_recycled_lifetime_caches_cleared(&state, 10);
    assert!(!state.hidden_column_widths.contains_key(&10));
    assert_replacement_uses_default_column_width(&state, 10);
    assert!(!state.elevation_blocked.contains_key(&10));
    let new_token = recorded_token(&state, 10);
    assert_ne!(new_token, old_token);

    state
        .tab_title_overrides
        .insert(10, "replacement".to_string());
    state
        .last_placed_layout_rects
        .insert(10, Rect::new(5, 6, 7, 8));
    state.overview_icon_cache.insert(10, Some(0x5678));

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("replacement")
    );
    assert_eq!(
        state.last_placed_layout_rects.get(&10),
        Some(&Rect::new(5, 6, 7, 8))
    );
    assert_eq!(state.overview_icon_cache.get(&10), Some(&Some(0x5678)));
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&new_token));
}

#[test]
fn different_stamped_managed_token_is_a_replacement() {
    let mut destroyed = state();
    let old_token = admit(&mut destroyed, 10);
    seed_recycled_lifetime_caches(&mut destroyed, 10);
    destroyed.injected_live_hwnds.insert(10);
    destroyed
        .injected_managed_tokens
        .insert(10, old_token.wrapping_add(9));

    destroyed.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&destroyed, 10), 0);
    assert!(!destroyed.managed_lifetime_tokens.contains_key(&10));
    assert_recycled_lifetime_caches_cleared(&destroyed, 10);

    let mut created = state();
    let old_token = admit(&mut created, 10);
    seed_recycled_lifetime_caches(&mut created, 10);
    let stamped = old_token.wrapping_add(9);
    created.injected_live_hwnds.insert(10);
    created.injected_managed_tokens.insert(10, stamped);

    created.handle_window_event(WindowEvent::Created(10, 0));

    assert_eq!(membership_count(&created, 10), 1);
    assert_recycled_lifetime_caches_cleared(&created, 10);
    let new_token = recorded_token(&created, 10);
    assert_ne!(new_token, old_token);
    assert_ne!(new_token, stamped);
}

#[test]
fn matching_managed_token_spurious_destroy_keeps_membership_and_caches() {
    let mut state = state();
    let token = admit(&mut state, 10);
    seed_recycled_lifetime_caches(&mut state, 10);
    state.injected_live_hwnds.insert(10);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
    assert_eq!(state.overview_icon_cache.get(&10), Some(&Some(0x1234)));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("old-title")
    );
    assert_eq!(
        state.last_placed_layout_rects.get(&10),
        Some(&Rect::new(1, 2, 3, 4))
    );
    assert_eq!(state.move_origins.get(&20).unwrap().sibling, Some(10));
}

#[test]
fn transient_managed_identity_read_keeps_membership() {
    let mut state = state();
    let token = admit(&mut state, 10);
    seed_recycled_lifetime_caches(&mut state, 10);
    state.injected_identity_read_error =
        Some(IdentityReadError::Transient("identity api failed".into()));

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
    assert_eq!(state.overview_icon_cache.get(&10), Some(&Some(0x1234)));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("old-title")
    );
}

#[test]
fn gone_managed_identity_read_clears_membership_and_record() {
    let mut state = state();
    admit(&mut state, 10);
    seed_recycled_lifetime_caches(&mut state, 10);
    state.injected_identity_read_error = Some(IdentityReadError::Gone);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert_recycled_lifetime_caches_cleared(&state, 10);
}

#[test]
fn non_replacement_reads_do_not_retire_on_create() {
    let mut gone = state();
    let token = admit(&mut gone, 10);
    gone.injected_identity_read_error = Some(IdentityReadError::Gone);
    gone.handle_window_event(WindowEvent::Created(10, 0));
    assert_eq!(gone.find_window_workspace(10), Some((1, 0)));
    assert_eq!(membership_count(&gone, 10), 1);
    assert_eq!(gone.managed_lifetime_tokens.get(&10), Some(&token));

    let mut transient = state();
    let token = admit(&mut transient, 10);
    transient.injected_identity_read_error =
        Some(IdentityReadError::Transient("identity api failed".into()));
    transient.handle_window_event(WindowEvent::Created(10, 0));
    assert_eq!(transient.find_window_workspace(10), Some((1, 0)));
    assert_eq!(membership_count(&transient, 10), 1);
    assert_eq!(transient.managed_lifetime_tokens.get(&10), Some(&token));
}

#[test]
fn enumerate_records_unrecorded_already_managed_windows() {
    let mut state = managed_state();
    assert!(state.managed_lifetime_tokens.is_empty());
    state.injected_enumerated_windows = Some(vec![
        info(10, "Tiled", "TiledClass", 1010),
        info(40, "New", "NewClass", 1040),
    ]);

    let added = state.enumerate_and_add_windows().unwrap();

    assert_eq!(added, 1);
    assert_eq!(state.find_window_workspace(40), Some((1, 0)));
    let token_10 = recorded_token(&state, 10);
    let _token_40 = recorded_token(&state, 40);
    assert!(!state.managed_lifetime_tokens.contains_key(&20));
    assert!(!state.managed_lifetime_tokens.contains_key(&30));

    let added_again = state.enumerate_and_add_windows().unwrap();
    assert_eq!(added_again, 0);
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token_10));
    assert_eq!(membership_count(&state, 40), 1);
}

#[test]
fn readmit_records_managed_lifetime_independent_of_ignore_token() {
    let mut state = managed_state();
    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.injected_lifetime_tokens.contains_key(&10));

    set_foreground(&mut state, 10);
    assert!(matches!(
        state.handle_command(IpcCommand::ToggleIgnore),
        IpcResponse::Ok
    ));

    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert!(!state.temporary_ignores.contains_key(&10));
    assert!(
        !state.injected_lifetime_tokens.contains_key(&10),
        "clearing the ignore property must not be required to keep the managed token"
    );
    let token = recorded_token(&state, 10);
    seed_recycled_lifetime_caches(&mut state, 10);
    backdate_admission(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert_ne!(
        state.injected_managed_tokens.get(&10).copied(),
        Some(token),
        "the departed property is already gone"
    );
    assert_recycled_lifetime_caches_cleared(&state, 10);

    state.handle_window_event(WindowEvent::Created(10, 0));
    assert_eq!(membership_count(&state, 10), 1);
    assert_ne!(recorded_token(&state, 10), token);
}

#[test]
fn unrecorded_live_member_keeps_legacy_destroy_skip() {
    let mut state = managed_state();
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    state.injected_live_hwnds.insert(10);
    seed_recycled_lifetime_caches(&mut state, 10);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(membership_count(&state, 10), 1);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert_eq!(state.overview_icon_cache.get(&10), Some(&Some(0x1234)));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("old-title")
    );
    assert_eq!(state.move_origins.get(&20).unwrap().sibling, Some(10));
}

#[test]
fn managed_lifetime_record_skips_drag_placeholder() {
    let mut state = state();
    state.record_managed_lifetime(DRAG_PLACEHOLDER_HWND, None);
    assert!(state.managed_lifetime_tokens.is_empty());
    assert!(state.injected_managed_tokens.is_empty());
}

fn ignore_managed_class(state: &mut AppState) {
    state.config.window_rules.push(crate::config::WindowRule {
        match_class: Some("ManagedClass".into()),
        action: crate::config::WindowAction::Ignore,
        ..Default::default()
    });
    state.compiled_rules = state.config.compile_window_rules();
}

fn enable_scripted_layout(state: &mut AppState) {
    state.paused = false;
    state.reduce_motion = true;
    // Admission while paused still starts a transition, and apply_layout
    // returns before the placement worker while one is active.
    state.layout_transition = None;
    state.injected_apply_placements_behavior =
        Some(TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO));
}

fn placement_batches(state: &AppState) -> Vec<Vec<u64>> {
    state
        .injected_apply_placements_batches
        .lock()
        .unwrap()
        .clone()
}

/// Peer 20 stays managed. Hwnd 10's managed property is already gone, and a
/// persistent Ignore rule makes the replacement fail admission.
fn replaced_ignored_peer_state() -> AppState {
    let mut state = state();
    admit(&mut state, 20);
    admit(&mut state, 10);
    seed_recycled_lifetime_caches(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);
    ignore_managed_class(&mut state);
    enable_scripted_layout(&mut state);
    state
}

fn assert_failed_replacement_departed(state: &AppState) {
    assert_eq!(membership_count(state, 10), 0);
    assert_eq!(state.find_window_workspace(20), Some((1, 0)));
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert_recycled_lifetime_caches_cleared(state, 10);
    assert!(state.drag_state.is_none());
    let batches = placement_batches(state);
    assert!(
        batches
            .iter()
            .any(|batch| batch.contains(&20) && !batch.contains(&10)),
        "peer 20 should be reflowed without the departed hwnd, got {batches:?}"
    );
}

#[test]
fn created_before_destroy_failed_admission_matches_destroy_then_create() {
    let mut created_first = replaced_ignored_peer_state();
    created_first.handle_window_event(WindowEvent::Created(10, 0));
    assert_failed_replacement_departed(&created_first);

    let mut destroyed_first = replaced_ignored_peer_state();
    destroyed_first.handle_window_event(WindowEvent::Destroyed(10));
    destroyed_first.handle_window_event(WindowEvent::Created(10, 0));
    assert_failed_replacement_departed(&destroyed_first);

    assert_eq!(
        placement_batches(&created_first),
        placement_batches(&destroyed_first)
    );
    assert_eq!(
        created_first.find_window_workspace(10),
        destroyed_first.find_window_workspace(10)
    );
    assert_eq!(
        created_first.managed_lifetime_tokens.contains_key(&10),
        destroyed_first.managed_lifetime_tokens.contains_key(&10)
    );
}

fn removed_tiled_drag(hwnd: u64) -> DragState {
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
        removed_from_source: true,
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

#[test]
fn created_before_destroy_cancels_tiled_drag_source_and_keeps_replacement() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    state
        .focused_workspace_mut()
        .unwrap()
        .remove_window(10)
        .unwrap();
    assert!(state.find_window_workspace(10).is_none());
    assert!(state.managed_lifetime_tokens.contains_key(&10));
    state.drag_state = Some(removed_tiled_drag(10));
    simulate_missing_managed_token(&mut state, 10);

    state.handle_window_event(WindowEvent::Created(10, 0));

    assert!(state.drag_state.is_none());
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    let new_token = recorded_token(&state, 10);
    assert_ne!(new_token, old_token);
    state
        .tab_title_overrides
        .insert(10, "replacement".to_string());

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&new_token));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("replacement")
    );
}

fn stash_admitted_scratchpad(state: &mut AppState, hwnd: u64) {
    state.scratchpad_stash();
    let pad = state
        .scratchpad
        .unwrap_or_else(|| panic!("hwnd {hwnd} should be the designated scratchpad"));
    assert_eq!(pad.window_id, hwnd);
    assert!(!pad.shown);
    assert!(state.find_window_workspace(hwnd).is_none());
    assert!(state.managed_lifetime_tokens.contains_key(&hwnd));
}

fn scratchpad_after_live_destroy_event() -> AppState {
    let mut state = state();
    admit(&mut state, 10);
    state.injected_live_hwnds.insert(10);
    stash_admitted_scratchpad(&mut state, 10);
    state.handle_window_event(WindowEvent::Destroyed(10));
    assert_eq!(state.scratchpad.map(|pad| pad.window_id), Some(10));
    state
}

#[test]
fn stashed_scratchpad_departed_before_next_stash_is_not_retiled() {
    for recycled in [false, true] {
        let mut state = scratchpad_after_live_destroy_event();
        if recycled {
            simulate_missing_managed_token(&mut state, 10);
        } else {
            state.injected_live_hwnds.remove(&10);
        }
        admit(&mut state, 20);
        state
            .focused_workspace_mut()
            .unwrap()
            .focus_window(20)
            .unwrap();

        state.scratchpad_stash();

        assert!(
            state.find_window_workspace(10).is_none(),
            "recycled: {recycled}"
        );
        assert!(!state.managed_lifetime_tokens.contains_key(&10));
        assert_eq!(
            state.scratchpad.map(|pad| (pad.window_id, pad.shown)),
            Some((20, false))
        );
        assert!(state.find_window_workspace(20).is_none());
    }
}

#[test]
fn stashed_scratchpad_departed_before_toggle_is_not_summoned() {
    for recycled in [false, true] {
        let mut state = scratchpad_after_live_destroy_event();
        if recycled {
            simulate_missing_managed_token(&mut state, 10);
        } else {
            state.injected_live_hwnds.remove(&10);
        }

        state.scratchpad_toggle();

        assert!(state.scratchpad.is_none(), "recycled: {recycled}");
        assert!(state.find_window_workspace(10).is_none());
        assert!(!state.managed_lifetime_tokens.contains_key(&10));
    }
}

#[test]
fn stashed_scratchpad_transient_identity_read_still_releases_on_next_stash() {
    let mut state = scratchpad_after_live_destroy_event();
    let token = state.managed_lifetime_tokens[&10];
    admit(&mut state, 20);
    state
        .focused_workspace_mut()
        .unwrap()
        .focus_window(20)
        .unwrap();
    state.injected_identity_read_error =
        Some(IdentityReadError::Transient("identity api failed".into()));

    state.scratchpad_stash();

    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(
        state.scratchpad.map(|pad| (pad.window_id, pad.shown)),
        Some((20, false))
    );
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
}

#[test]
fn stashed_scratchpad_transient_identity_read_still_summons() {
    let mut state = scratchpad_after_live_destroy_event();
    let token = state.managed_lifetime_tokens[&10];
    state.injected_identity_read_error =
        Some(IdentityReadError::Transient("identity api failed".into()));

    state.scratchpad_toggle();

    assert_eq!(
        state.scratchpad.map(|pad| (pad.window_id, pad.shown)),
        Some((10, true))
    );
    assert!(state.focused_workspace().unwrap().is_floating(10));
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
}

#[test]
fn stashed_scratchpad_destroyed_before_create_admits_replacement() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    stash_admitted_scratchpad(&mut state, 10);
    backdate_admission(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert!(state.scratchpad.is_none());
    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));

    state.handle_window_event(WindowEvent::Created(10, 0));

    assert!(state.scratchpad.is_none());
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_ne!(recorded_token(&state, 10), old_token);
}

#[test]
fn stashed_scratchpad_created_before_destroy_keeps_replacement() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    stash_admitted_scratchpad(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);

    state.handle_window_event(WindowEvent::Created(10, 0));

    assert!(state.scratchpad.is_none());
    assert_eq!(membership_count(&state, 10), 1);
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
    let new_token = recorded_token(&state, 10);
    assert_ne!(new_token, old_token);
    state
        .tab_title_overrides
        .insert(10, "replacement".to_string());

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&new_token));
    assert_eq!(
        state.tab_title_overrides.get(&10).map(String::as_str),
        Some("replacement")
    );
}

#[test]
fn stashed_scratchpad_matching_token_survives_destroy_and_cloak_hidden() {
    let mut state = state();
    let token = admit(&mut state, 10);
    stash_admitted_scratchpad(&mut state, 10);
    state.prune_stale_windows_for_test(&[]);
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
    state.injected_live_hwnds.insert(10);
    backdate_admission(&mut state, 10);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(state.scratchpad.map(|pad| pad.window_id), Some(10));
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
    assert_eq!(membership_count(&state, 10), 0);

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    assert_eq!(state.scratchpad.map(|pad| pad.window_id), Some(10));
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
    assert_eq!(membership_count(&state, 10), 0);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::AlreadyManaged
    );
    assert_eq!(membership_count(&state, 10), 0);
    assert_eq!(state.scratchpad.map(|pad| pad.window_id), Some(10));
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&token));
}

#[test]
fn stale_hidden_from_previous_lifetime_keeps_invisible_replacement() {
    let mut state = state();
    // Later than both Create/Show times, so a processing-time guard would also
    // ignore this Hidden. The following test is what rejects that clock.
    state.injected_event_time_ms = Some(5_000);
    inject(&mut state, 10, "Managed", "ManagedClass", 2010);
    state.handle_window_event(WindowEvent::Created(10, 1_000));
    let old_token = recorded_token(&state, 10);
    simulate_missing_managed_token(&mut state, 10);
    state.handle_window_event(WindowEvent::Created(10, 2_000));
    let new_token = recorded_token(&state, 10);
    assert_ne!(new_token, old_token);
    assert!(!state.injected_visible_hwnds.contains(&10));

    state.handle_window_event(WindowEvent::Hidden(10, 1_000));

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&new_token));
    assert_eq!(
        state.managed_lifetime_admitted_at_event_ms.get(&10),
        Some(&2_000)
    );
}

#[test]
fn hidden_after_its_create_time_departs_even_if_processed_later() {
    let mut state = state();
    state.injected_event_time_ms = Some(10_000);
    inject(&mut state, 10, "Managed", "ManagedClass", 2010);
    state.handle_window_event(WindowEvent::Created(10, 100));
    assert_eq!(
        state.managed_lifetime_admitted_at_event_ms.get(&10),
        Some(&100)
    );
    assert!(!state.injected_visible_hwnds.contains(&10));

    state.handle_window_event(WindowEvent::Hidden(10, 105));

    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert!(state.recently_hidden_hwnds.contains_key(&10));
}

#[test]
fn eventless_admission_records_no_guard_time_so_hidden_departs() {
    let mut state = state();
    state.injected_event_time_ms = Some(5_000);
    admit(&mut state, 10);
    assert!(!state
        .managed_lifetime_admitted_at_event_ms
        .contains_key(&10));

    state.handle_window_event(WindowEvent::Hidden(10, 1_500));

    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert!(!state
        .managed_lifetime_admitted_at_event_ms
        .contains_key(&10));
}

#[test]
fn hidden_after_hwnd_gone_records_departing_token_so_recycle_is_not_suppressed() {
    let mut state = state();
    let token = admit(&mut state, 10);
    assert!(!state.injected_live_hwnds.contains(&10));

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    assert_eq!(
        state
            .recently_hidden_hwnds
            .get(&10)
            .map(|entry| entry.managed_token),
        Some(Some(token))
    );
    assert_eq!(
        state
            .hidden_column_widths
            .get(&10)
            .map(|entry| entry.managed_token),
        Some(Some(token))
    );

    state.injected_live_hwnds.insert(10);
    state
        .injected_managed_tokens
        .insert(10, token.wrapping_add(1));
    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
}

#[test]
fn hidden_after_hwnd_gone_still_suppresses_same_lifetime_recreation() {
    let mut state = state();
    let token = admit(&mut state, 10);

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    state.injected_live_hwnds.insert(10);
    assert_eq!(state.injected_managed_tokens.get(&10), Some(&token));
    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::TransientSuppressed
    );
}

#[test]
fn rapid_recycles_are_not_transient_suppressed_by_the_departed_lifetime() {
    let mut state = state();
    let first_token = admit(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
    let second_token = recorded_token(&state, 10);
    assert_ne!(second_token, first_token);

    simulate_missing_managed_token(&mut state, 10);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
    assert_eq!(membership_count(&state, 10), 1);
    let third_token = recorded_token(&state, 10);
    assert_ne!(third_token, second_token);
    assert_ne!(third_token, first_token);
}

#[test]
fn shown_scratchpad_hidden_then_created_readmits() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    state.injected_live_hwnds.insert(10);
    stash_admitted_scratchpad(&mut state, 10);
    state.scratchpad_toggle();
    let shown = state.scratchpad.expect("shown scratchpad stays designated");
    assert!(shown.shown);
    assert_eq!(shown.window_id, 10);
    assert!(state.focused_workspace().unwrap().is_floating(10));
    // Long-lived, so Hidden does not suppress the same HWND's Created.
    backdate_admission(&mut state, 10);

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert_eq!(state.scratchpad.map(|pad| pad.window_id), Some(10));
    assert!(state.scratchpad.is_some_and(|pad| pad.shown));

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_ne!(recorded_token(&state, 10), old_token);
    assert_eq!(state.scratchpad.map(|pad| pad.window_id), Some(10));
    assert!(state.scratchpad.is_some_and(|pad| pad.shown));
}

#[test]
fn stashed_scratchpad_cloak_hidden_then_recycled_create_admits_replacement() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    stash_admitted_scratchpad(&mut state, 10);

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    assert!(state.recently_hidden_hwnds.contains_key(&10));
    assert_eq!(state.scratchpad.map(|pad| pad.window_id), Some(10));
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&old_token));
    assert_eq!(membership_count(&state, 10), 0);
    simulate_missing_managed_token(&mut state, 10);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert!(state.scratchpad.is_none());
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
    assert_eq!(membership_count(&state, 10), 1);
    let new_token = recorded_token(&state, 10);
    assert_ne!(new_token, old_token);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.managed_lifetime_tokens.get(&10), Some(&new_token));
    assert!(state.scratchpad.is_none());
}

#[test]
fn enumerate_after_recycle_retires_old_membership_then_admits_once() {
    let mut state = state();
    let old_token = admit(&mut state, 10);
    let kept_token = admit(&mut state, 20);
    state.injected_live_hwnds.insert(20);
    seed_recycled_lifetime_caches(&mut state, 10);
    state.hidden_column_widths.insert(
        10,
        crate::state::HiddenColumnWidth {
            manual_width: false,
            hidden_at: Instant::now(),
            width: 400,
            managed_token: None,
        },
    );
    simulate_missing_managed_token(&mut state, 10);
    state.injected_enumerated_windows = Some(vec![
        info(10, "Managed", "ManagedClass", 2010),
        info(20, "Managed", "ManagedClass", 2010),
    ]);

    let added = state.enumerate_and_add_windows().unwrap();

    assert_eq!(added, 1);
    assert_eq!(membership_count(&state, 10), 1);
    assert_recycled_lifetime_caches_cleared(&state, 10);
    assert!(!state.hidden_column_widths.contains_key(&10));
    let new_token = recorded_token(&state, 10);
    assert_ne!(new_token, old_token);
    assert_eq!(state.managed_lifetime_tokens.get(&20), Some(&kept_token));
    assert_eq!(membership_count(&state, 20), 1);

    let added_again = state.enumerate_and_add_windows().unwrap();
    assert_eq!(added_again, 0);
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(recorded_token(&state, 10), new_token);
    assert_eq!(state.managed_lifetime_tokens.get(&20), Some(&kept_token));
}

#[test]
fn destroyed_then_recycled_popup_is_not_suppressed() {
    let mut state = state();
    admit(&mut state, 10);

    state.handle_window_event(WindowEvent::Destroyed(10));

    assert!(
        !state.recently_hidden_hwnds.contains_key(&10),
        "a real Destroyed must not leave a suppression entry"
    );
    simulate_missing_managed_token(&mut state, 10);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert_eq!(membership_count(&state, 10), 1);
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
}

#[test]
fn same_lifetime_hidden_popup_stays_suppressed() {
    let mut state = state();
    let token = admit(&mut state, 10);
    state.injected_live_hwnds.insert(10);

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    assert_eq!(
        state
            .recently_hidden_hwnds
            .get(&10)
            .map(|entry| entry.managed_token),
        Some(Some(token))
    );
    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::TransientSuppressed
    );
    assert_eq!(membership_count(&state, 10), 0);
    assert!(state.recently_hidden_hwnds.contains_key(&10));
}

#[test]
fn hidden_then_recycled_missing_token_is_admitted() {
    let mut state = state();
    admit(&mut state, 10);
    state.injected_live_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Hidden(10, 0));
    assert!(state
        .recently_hidden_hwnds
        .get(&10)
        .unwrap()
        .managed_token
        .is_some());
    simulate_missing_managed_token(&mut state, 10);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
    assert_eq!(membership_count(&state, 10), 1);
}

#[test]
fn hidden_then_recycled_different_token_is_admitted() {
    let mut state = state();
    let token = admit(&mut state, 10);
    state.injected_live_hwnds.insert(10);
    state.handle_window_event(WindowEvent::Hidden(10, 0));
    state
        .injected_managed_tokens
        .insert(10, token.wrapping_add(1));

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert!(!state.recently_hidden_hwnds.contains_key(&10));
    assert_eq!(membership_count(&state, 10), 1);
    assert_ne!(recorded_token(&state, 10), token);
}

#[test]
fn reapply_ignore_drops_managed_lifetime_record() {
    let mut state = state();
    admit(&mut state, 10);
    let kept = admit(&mut state, 20);
    state.injected_window_info.get_mut(&20).unwrap().class_name = "OtherClass".into();
    let previous_rules = state.compiled_rules.clone();
    ignore_managed_class(&mut state);

    state.reapply_window_rules(&previous_rules, state.config.behavior.fixed_size_windows);

    assert_eq!(membership_count(&state, 10), 0);
    assert!(!state.managed_lifetime_tokens.contains_key(&10));
    assert_eq!(membership_count(&state, 20), 1);
    assert_eq!(state.managed_lifetime_tokens.get(&20), Some(&kept));
}

#[test]
fn reapply_ignore_removes_cached_snapshot_of_retired_window() {
    if crate::tests::run_in_placement_test_process(
        "managed_lifetime_tests::reapply_ignore_removes_cached_snapshot_of_retired_window",
    ) {
        return;
    }
    use crate::tests::display_change_regression::{ConsoleWindow, FixtureDesktop};
    use leopardwm_platform_win32::snapshot::{snapshot_capture, snapshot_get, snapshot_remove};

    let _desktop = FixtureDesktop::enter();
    let window = ConsoleWindow::spawn();
    let wid = window.window_id;
    let lifetime = leopardwm_platform_win32::stamp_managed_lifetime_token(wid).unwrap();
    let mut state = state();
    inject(
        &mut state,
        wid,
        "Managed",
        "ManagedClass",
        std::process::id(),
    );
    state
        .focused_workspace_mut()
        .unwrap()
        .insert_window(wid, None)
        .unwrap();
    state.managed_lifetime_tokens.insert(wid, lifetime);
    assert!(snapshot_capture(wid, lifetime));
    let deadline = Instant::now() + Duration::from_secs(5);
    while snapshot_get(wid).is_none() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        snapshot_get(wid).is_some(),
        "owned fixture snapshot did not complete"
    );
    let previous_rules = state.compiled_rules.clone();
    ignore_managed_class(&mut state);
    state.reapply_window_rules(&previous_rules, state.config.behavior.fixed_size_windows);
    let unchanged_token = leopardwm_platform_win32::read_managed_lifetime_token(wid).unwrap();
    let cached = snapshot_get(wid);
    snapshot_remove(wid);
    assert_eq!(unchanged_token, Some(lifetime));
    assert!(!state.managed_lifetime_tokens.contains_key(&wid));
    assert!(
        cached.is_none(),
        "retired window retained its cached snapshot"
    );
}

fn assert_no_focus_event_for(rx: &mut tokio::sync::broadcast::Receiver<IpcEvent>, other: u64) {
    while let Ok(event) = rx.try_recv() {
        if let IpcEvent::FocusedWindowChanged { hwnd, .. } = event {
            assert_ne!(hwnd, Some(other), "foreground must not move to {other}");
        }
    }
}

fn track_foreground(state: &mut AppState, hwnd: u64) {
    state.previous_focused_hwnd = Some(hwnd);
    set_foreground(state, hwnd);
}

#[test]
fn hidden_then_recycled_missing_token_uses_default_column_width() {
    let mut state = state();
    let token = admit(&mut state, 10);
    state
        .focused_workspace_mut()
        .unwrap()
        .resize_focused_column(400, 1920);
    state.injected_live_hwnds.insert(10);
    backdate_admission(&mut state, 10);

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    assert_eq!(
        state
            .hidden_column_widths
            .get(&10)
            .map(|entry| entry.managed_token),
        Some(Some(token))
    );
    simulate_missing_managed_token(&mut state, 10);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert_replacement_uses_default_column_width(&state, 10);
    assert!(!state.hidden_column_widths.contains_key(&10));
}

#[test]
fn hidden_then_recycled_different_token_uses_default_column_width() {
    let mut state = state();
    let token = admit(&mut state, 10);
    state
        .focused_workspace_mut()
        .unwrap()
        .resize_focused_column(400, 1920);
    state.injected_live_hwnds.insert(10);
    backdate_admission(&mut state, 10);
    state.handle_window_event(WindowEvent::Hidden(10, 0));
    state
        .injected_managed_tokens
        .insert(10, token.wrapping_add(1));

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert_replacement_uses_default_column_width(&state, 10);
    assert!(!state.hidden_column_widths.contains_key(&10));
}

#[test]
fn same_lifetime_hidden_restores_column_width() {
    let mut state = state();
    let token = admit(&mut state, 10);
    state
        .focused_workspace_mut()
        .unwrap()
        .resize_focused_column(400, 1920);
    let width = focused_column_width(&state, 10);
    assert_ne!(
        width,
        state.focused_workspace().unwrap().default_column_width()
    );
    state.injected_live_hwnds.insert(10);
    backdate_admission(&mut state, 10);

    state.handle_window_event(WindowEvent::Hidden(10, 0));

    assert_eq!(
        state
            .hidden_column_widths
            .get(&10)
            .map(|entry| (entry.width, entry.managed_token)),
        Some((width, Some(token)))
    );

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );
    assert_eq!(focused_column_width(&state, 10), width);
    assert!(!state.hidden_column_widths.contains_key(&10));
}

fn border_counts(state: &AppState) -> (usize, usize, u64) {
    use std::sync::atomic::Ordering::Relaxed;
    (
        state.border_hide_count.load(Relaxed),
        state.border_show_count.load(Relaxed),
        state.last_border_show_hwnd.load(Relaxed),
    )
}

fn park_managed_class_on_workspace(state: &mut AppState, workspace: u8) {
    state.config.window_rules.push(crate::config::WindowRule {
        match_class: Some("ManagedClass".into()),
        action: crate::config::WindowAction::Tile,
        open_on_workspace: Some(workspace),
        ..Default::default()
    });
    state.compiled_rules = state.config.compile_window_rules();
}

#[test]
fn replaced_lifetime_emptying_selected_does_not_suppress_later_workspace_focus() {
    let mut state = state();
    admit(&mut state, 10);
    state.ensure_workspace_exists(1, 1);
    inject(&mut state, 20, "Other", "OtherClass", 2020);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(20, None)
        .unwrap();
    track_foreground(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);
    state.injected_event_time_ms = Some(1_000);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(state.active_workspace_idx(1), 0);
    assert!(state.pending_last_window_departure.is_none());

    state.last_prune_at = Some(Instant::now());
    state.handle_window_event(WindowEvent::Focused(20, 1_000));

    assert_eq!(state.active_workspace_idx(1), 1);
    assert_eq!(state.previous_focused_hwnd, Some(20));
    assert!(state.workspaces.get(&1).unwrap()[1].contains_window(20));
    assert!(state.pending_last_window_departure.is_none());
}

fn assert_foreground_recycle_adopted(state: &AppState, hwnd: u64, shows_before: usize) {
    use std::sync::atomic::Ordering::Relaxed;
    assert_eq!(state.previous_focused_hwnd, Some(hwnd));
    assert!(
        state.border_show_count.load(Relaxed) > shows_before,
        "border should be shown for the admitted foreground hwnd"
    );
    assert_eq!(state.last_border_show_hwnd.load(Relaxed), hwnd);
    assert!(state.pending_last_window_departure.is_none());
}

#[test]
fn enumerate_recycle_adopts_foreground_hwnd_on_selected_workspace() {
    let mut state = state();
    admit(&mut state, 10);
    admit(&mut state, 20);
    track_foreground(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);
    state.injected_enumerated_windows = Some(vec![
        info(10, "Managed", "ManagedClass", 2010),
        info(20, "Managed", "ManagedClass", 2010),
    ]);
    let (_, shows_before, _) = border_counts(&state);
    let mut rx = state.event_broadcaster.subscribe();

    let added = state.enumerate_and_add_windows().unwrap();

    assert_eq!(added, 1);
    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(membership_count(&state, 20), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_foreground_recycle_adopted(&state, 10, shows_before);
    assert_no_focus_event_for(&mut rx, 20);
}

#[test]
fn created_recycle_adopts_foreground_hwnd_on_selected_workspace() {
    let mut state = state();
    admit(&mut state, 10);
    admit(&mut state, 20);
    track_foreground(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);
    let (_, shows_before, _) = border_counts(&state);
    let mut rx = state.event_broadcaster.subscribe();

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );

    assert_eq!(membership_count(&state, 10), 1);
    assert_eq!(membership_count(&state, 20), 1);
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert_foreground_recycle_adopted(&state, 10, shows_before);
    assert_no_focus_event_for(&mut rx, 20);
}

#[test]
fn parked_replacement_does_not_keep_focus_or_border() {
    let mut state = state();
    admit(&mut state, 10);
    track_foreground(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);
    park_managed_class_on_workspace(&mut state, 2);
    state
        .last_border_show_hwnd
        .store(0, std::sync::atomic::Ordering::Relaxed);
    let (hides_before, shows_before, _) = border_counts(&state);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );

    assert_eq!(state.find_window_workspace(10), Some((1, 1)));
    assert_eq!(state.active_workspace_idx(1), 0);
    assert!(crate::event_handler::workspace_is_genuinely_empty(
        &state.workspaces.get(&1).unwrap()[0]
    ));
    assert_ne!(state.previous_focused_hwnd, Some(10));
    assert_eq!(state.previous_focused_hwnd, None);
    assert!(state.pending_last_window_departure.is_none());
    let (hides, shows, shown) = border_counts(&state);
    assert!(
        hides > hides_before,
        "parked replacement should hide the border"
    );
    assert_eq!(shows, shows_before);
    assert_eq!(shown, 0);
}

#[test]
fn persistent_ignore_created_leaves_unmanaged_tracked_focus() {
    let mut state = state();
    admit(&mut state, 20);
    inject(&mut state, 10, "Managed", "ManagedClass", 2010);
    ignore_managed_class(&mut state);
    state.previous_focused_hwnd = Some(10);
    state
        .last_border_show_hwnd
        .store(10, std::sync::atomic::Ordering::Relaxed);
    let (hides_before, shows_before, shown_before) = border_counts(&state);

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::PersistentIgnore
    );

    assert_eq!(membership_count(&state, 10), 0);
    assert_eq!(membership_count(&state, 20), 1);
    assert_eq!(state.previous_focused_hwnd, Some(10));
    assert_eq!(
        border_counts(&state),
        (hides_before, shows_before, shown_before)
    );
}

#[test]
fn created_recycle_focus_new_windows_false_landing_does_not_sync_other_window() {
    let mut state = state();
    admit(&mut state, 10);
    admit(&mut state, 20);
    state.config.behavior.focus_new_windows = false;
    state.paused = false;
    state.reduce_motion = false;
    track_foreground(&mut state, 10);
    simulate_missing_managed_token(&mut state, 10);
    let mut rx = state.event_broadcaster.subscribe();

    assert_eq!(
        state.try_admit_window(10, AdmissionKind::Automatic),
        AdmitOutcome::Admitted
    );

    assert_eq!(state.previous_focused_hwnd, Some(10));
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert!(
        state
            .layout_transition
            .as_ref()
            .is_some_and(|transition| transition.suppress_landing_focus_resync),
        "foreground recycle must suppress landing resync"
    );
    let (_, shows_before_land, _) = border_counts(&state);
    while rx.try_recv().is_ok() {}

    let duration = state
        .layout_transition
        .as_ref()
        .map(|transition| transition.duration_ms)
        .unwrap();
    assert!(state.tick_animations(duration));
    assert!(state.layout_transition.is_none());
    assert!(state.pending_suppress_landing_focus_resync);
    state.sync_foreground_after_animation_landing();

    assert!(!state.pending_suppress_landing_focus_resync);
    assert_eq!(state.previous_focused_hwnd, Some(10));
    assert_ne!(state.previous_focused_hwnd, Some(20));
    let (_, shows_after_land, shown) = border_counts(&state);
    assert_eq!(
        shows_after_land, shows_before_land,
        "landing must not sync the border onto another window"
    );
    assert_eq!(shown, 10);
    assert_no_focus_event_for(&mut rx, 20);
    assert!(state.pending_last_window_departure.is_none());
}
