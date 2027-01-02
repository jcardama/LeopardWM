use crate::config::{Config, WindowAction, WindowRule};
use crate::event_handler::AdmissionKind;
use crate::state::{AppState, DragPreviewMode, DragState, ScratchpadState};
use leopardwm_core_layout::Rect;
use leopardwm_ipc::IpcCommand;
use leopardwm_platform_win32::{MonitorInfo, WindowEvent, WindowInfo};
use std::time::{Duration, Instant};

const CLASS: &str = "LateTitleClass";
const OPENING_RECT: Rect = Rect {
    x: 120,
    y: 80,
    width: 740,
    height: 520,
};

fn monitor(id: isize, x: i32, primary: bool, name: &str) -> MonitorInfo {
    MonitorInfo {
        monitor_path: None,
        id,
        rect: Rect::new(x, 0, 1920, 1080),
        work_area: Rect::new(x, 0, 1920, 1040),
        is_primary: primary,
        device_name: name.into(),
        scale_factor: 1.0,
    }
}

fn state_with_rules(rules: Vec<WindowRule>) -> AppState {
    let config = Config {
        window_rules: rules,
        ..Default::default()
    };
    let mut state = AppState::new_with_config(config, vec![monitor(1, 0, true, "DISPLAY1")]);
    state.reduce_motion = true;
    state
}

fn make_info(hwnd: u64, title: &str, rect: Rect) -> WindowInfo {
    WindowInfo {
        hwnd,
        title: title.into(),
        class_name: CLASS.into(),
        process_id: std::process::id(),
        rect,
        visible: true,
    }
}

fn admit(state: &mut AppState, hwnd: u64, title: &str, rect: Rect) {
    state
        .injected_window_info
        .insert(hwnd, make_info(hwnd, title, rect));
    state.handle_window_event(WindowEvent::Created(hwnd, 0));
    assert!(state.find_window_workspace(hwnd).is_some());
}

fn rename(state: &mut AppState, hwnd: u64, title: &str) {
    state.injected_window_info.get_mut(&hwnd).unwrap().title = title.into();
    state.handle_window_event(WindowEvent::TitleChanged(hwnd));
}

fn floating_rect(state: &AppState, hwnd: u64) -> Rect {
    state
        .focused_workspace()
        .unwrap()
        .floating_windows()
        .iter()
        .find(|w| w.id == hwnd)
        .unwrap()
        .rect
}

fn title_rule(title: &str, action: WindowAction) -> WindowRule {
    WindowRule {
        match_class: Some(format!("^{CLASS}$")),
        match_title: Some(title.into()),
        action,
        ..Default::default()
    }
}

#[test]
fn tiled_to_float_uses_rule_geometry_or_opening_rect() {
    let cases = [
        (
            "size",
            WindowRule {
                width: Some(500),
                height: Some(360),
                ..title_rule("^Popup$", WindowAction::Float)
            },
            Rect::new(OPENING_RECT.x, OPENING_RECT.y, 500, 360),
        ),
        (
            "position",
            WindowRule {
                x: Some(40),
                y: Some(60),
                ..title_rule("^Popup$", WindowAction::Float)
            },
            Rect::new(40, 60, OPENING_RECT.width, OPENING_RECT.height),
        ),
        (
            "opening_rect",
            title_rule("^Popup$", WindowAction::Float),
            OPENING_RECT,
        ),
    ];

    for (name, rule, expected) in cases {
        let mut state = state_with_rules(vec![rule]);
        admit(&mut state, 10, "Loading", OPENING_RECT);
        let ws = state.focused_workspace().unwrap();
        assert!(!ws.is_floating(10), "{name}: should start tiled");
        let column_rect = ws
            .compute_placements(Rect::new(0, 0, 1920, 1040))
            .into_iter()
            .find(|p| p.window_id == 10)
            .unwrap()
            .rect;
        assert_ne!(column_rect, OPENING_RECT, "{name}: column rect must differ");

        rename(&mut state, 10, "Popup");
        let ws = state.focused_workspace().unwrap();
        assert!(
            ws.is_floating(10),
            "{name}: should float after title change"
        );
        assert_eq!(floating_rect(&state, 10), expected, "{name}");
    }
}

fn animated_state_with_rules(rules: Vec<WindowRule>) -> AppState {
    let config = Config {
        window_rules: rules,
        animation: crate::config::AnimationConfig {
            layout_duration_ms: 200,
            scroll_duration_ms: 400,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut state = AppState::new_with_config(config, vec![monitor(1, 0, true, "DISPLAY1")]);
    state.reduce_motion = false;
    state.paused = false;
    state
        .focused_workspace_mut()
        .unwrap()
        .set_reduce_motion(false);
    state.injected_apply_placements_behavior = Some(
        crate::state::TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO),
    );
    state
}

fn drive_animation_to_landing(state: &mut AppState) {
    let mut ticks = 0;
    while state.tick_animations(50) {
        ticks += 1;
        assert!(ticks < 100, "animation did not settle");
    }
    let captured_suppress = state.pending_suppress_landing_focus_resync;
    state.apply_layout().unwrap();
    state.finish_animation_landing_focus_resync(captured_suppress);
}

#[test]
fn late_actions_scroll_and_land_without_focus_resync() {
    for action in [
        WindowAction::Ignore,
        WindowAction::Float,
        WindowAction::Tile,
    ] {
        for transition_running in [true, false] {
            let mut rules = vec![
                WindowRule {
                    match_class: Some(format!("^{CLASS}$")),
                    match_title: Some("^Wide$".into()),
                    action: WindowAction::Tile,
                    column_width: Some(0.6),
                    ..Default::default()
                },
                WindowRule {
                    match_class: Some(format!("^{CLASS}$")),
                    match_title: Some("^TargetFloat$".into()),
                    action: WindowAction::Float,
                    ..Default::default()
                },
            ];
            rules.push(title_rule("^Late$", action));
            let mut state = animated_state_with_rules(rules);
            let target = match action {
                WindowAction::Ignore | WindowAction::Float => {
                    admit(&mut state, 10, "Wide", OPENING_RECT);
                    admit(&mut state, 20, "Wide", OPENING_RECT);
                    drive_animation_to_landing(&mut state);
                    admit(&mut state, 30, "Wide", OPENING_RECT);
                    30
                }
                WindowAction::Tile => {
                    admit(&mut state, 10, "Wide", OPENING_RECT);
                    admit(&mut state, 20, "Wide", OPENING_RECT);
                    admit(&mut state, 30, "Wide", OPENING_RECT);
                    drive_animation_to_landing(&mut state);
                    admit(&mut state, 40, "TargetFloat", OPENING_RECT);
                    40
                }
            };
            if transition_running {
                if action == WindowAction::Tile {
                    let snapshot = state.snapshot_layout();
                    assert!(state.start_layout_transition(snapshot));
                }
                assert!(
                    state.layout_transition.is_some(),
                    "{action:?}/{transition_running}: expected opening transition"
                );
            } else {
                drive_animation_to_landing(&mut state);
                assert!(state.layout_transition.is_none());
            }
            // Select tile 10 (offscreen left) without scrolling yet so the late
            // rule's ensure_focused_visible_animated must scroll the strip back.
            state
                .focused_workspace_mut()
                .unwrap()
                .focus_window(10)
                .unwrap();
            state.previous_focused_hwnd = match action {
                WindowAction::Ignore => Some(target),
                WindowAction::Float | WindowAction::Tile => None,
            };
            state.foreground_sync_targets.clear();

            rename(&mut state, target, "Late");

            let ws = state.focused_workspace().unwrap();
            match action {
                WindowAction::Ignore => {
                    assert!(state.find_window_workspace(target).is_none());
                    assert_eq!(state.previous_focused_hwnd, None);
                }
                WindowAction::Float => {
                    assert!(ws.is_floating(target));
                    assert_eq!(state.previous_focused_hwnd, None);
                }
                WindowAction::Tile => {
                    assert!(!ws.is_floating(target));
                    assert_eq!(state.previous_focused_hwnd, None);
                }
            }
            assert!(
                ws.is_animating(),
                "{action:?}/{transition_running}: strip must scroll so landing tests suppression"
            );

            drive_animation_to_landing(&mut state);
            assert!(
                state.foreground_sync_targets.is_empty(),
                "{action:?}/{transition_running}: unexpected focus sync {:?}",
                state.foreground_sync_targets
            );
            assert_eq!(state.previous_focused_hwnd, None);
        }
    }
}

#[test]
fn late_ignore_waits_for_pending_placement_work() {
    use std::sync::mpsc;

    let mut state = animated_state_with_rules(vec![title_rule("^Hidden$", WindowAction::Ignore)]);
    admit(&mut state, 10, "First", OPENING_RECT);
    admit(&mut state, 20, "Loading", OPENING_RECT);
    let (finish_tx, finish_rx) = mpsc::channel();
    state
        .pending_apply_workers
        .push(std::thread::spawn(move || {
            let _ = finish_rx.recv();
        }));

    rename(&mut state, 20, "Hidden");
    assert!(
        state.find_window_workspace(20).is_some(),
        "window must stay managed while placement worker is still running"
    );

    finish_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.pending_apply_workers[0].is_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    state.handle_window_event(WindowEvent::TitleChanged(20));
    assert!(state.find_window_workspace(20).is_none());
}

#[test]
fn late_ignore_waits_for_animation_barrier_and_retries() {
    let mut state = animated_state_with_rules(vec![title_rule("^Hidden$", WindowAction::Ignore)]);
    admit(&mut state, 10, "First", OPENING_RECT);
    admit(&mut state, 20, "Loading", OPENING_RECT);
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
    let worker = crate::animation_worker::AnimationWorkerHandle::spawn(
        event_tx,
        state.apply_worker_cancelled.clone(),
    )
    .unwrap();
    let unblock = worker.block_for_test();
    state.animation_worker_control = Some(worker.control());

    rename(&mut state, 20, "Hidden");
    assert!(
        state.find_window_workspace(20).is_some(),
        "window must stay managed while animation worker barrier is blocked"
    );

    unblock.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.animation_placement_worker_is_idle() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    state.handle_window_event(WindowEvent::TitleChanged(20));
    assert!(state.find_window_workspace(20).is_none());
}

#[test]
fn focused_late_float_and_tile_keep_focus_and_border() {
    use std::sync::atomic::Ordering;

    for (initial, late_action, expect_floating) in [
        ("Loading", WindowAction::Float, true),
        ("Dialog", WindowAction::Tile, false),
    ] {
        let mut state = animated_state_with_rules(vec![
            title_rule("^Dialog$", WindowAction::Float),
            title_rule("^Late$", late_action),
        ]);
        admit(&mut state, 10, "First", OPENING_RECT);
        admit(&mut state, 20, initial, OPENING_RECT);
        state.previous_focused_hwnd = Some(20);
        let hides_before = state.border_hide_count.load(Ordering::Relaxed);
        state.foreground_sync_targets.clear();

        rename(&mut state, 20, "Late");
        drive_animation_to_landing(&mut state);

        assert_eq!(state.previous_focused_hwnd, Some(20));
        assert_eq!(
            state.focused_workspace().unwrap().is_floating(20),
            expect_floating
        );
        assert_eq!(
            state.border_hide_count.load(Ordering::Relaxed),
            hides_before
        );
        assert!(state.foreground_sync_targets.is_empty());
    }
}

#[test]
fn unfocused_floating_window_tiles_without_changing_focused_tile() {
    let mut state = state_with_rules(vec![
        title_rule("^Main$", WindowAction::Tile),
        title_rule("^Dialog$", WindowAction::Float),
        title_rule("^Board$", WindowAction::Tile),
    ]);
    state.config.behavior.focus_new_windows = false;
    admit(&mut state, 10, "Main", OPENING_RECT);
    state
        .focused_workspace_mut()
        .unwrap()
        .focus_window(10)
        .unwrap();
    state.previous_focused_hwnd = Some(10);
    admit(&mut state, 20, "Dialog", OPENING_RECT);
    assert!(state.focused_workspace().unwrap().is_floating(20));
    assert_eq!(state.previous_focused_hwnd, Some(10));
    assert_eq!(
        state.focused_workspace().unwrap().focused_window(),
        Some(10)
    );

    rename(&mut state, 20, "Board");
    let ws = state.focused_workspace().unwrap();
    assert!(!ws.is_floating(20));
    assert_eq!(ws.focused_window(), Some(10));
    assert_eq!(state.previous_focused_hwnd, Some(10));
}

#[test]
fn late_window_expires_at_five_seconds() {
    let mut state = state_with_rules(vec![title_rule("^Popup$", WindowAction::Float)]);
    admit(&mut state, 10, "Loading", OPENING_RECT);
    state.window_managed_at.insert(
        10,
        Instant::now() - Duration::from_secs(5) + Duration::from_millis(500),
    );
    rename(&mut state, 10, "Popup");
    assert!(state.focused_workspace().unwrap().is_floating(10));

    admit(&mut state, 20, "Loading", OPENING_RECT);
    state
        .window_managed_at
        .insert(20, Instant::now() - Duration::from_secs(5));
    rename(&mut state, 20, "Popup");
    assert!(!state.focused_workspace().unwrap().is_floating(20));
}

#[test]
fn applies_once_per_lifetime_and_handle_reuse_gets_fresh_chance() {
    let mut state = state_with_rules(vec![
        title_rule("^Popup$", WindowAction::Float),
        title_rule("^Board$", WindowAction::Tile),
    ]);
    admit(&mut state, 10, "Loading", OPENING_RECT);
    rename(&mut state, 10, "Popup");
    assert!(state.focused_workspace().unwrap().is_floating(10));

    rename(&mut state, 10, "Board");
    assert!(state.focused_workspace().unwrap().is_floating(10));

    state.handle_window_event(WindowEvent::Destroyed(10));
    assert!(state.find_window_workspace(10).is_none());
    state.injected_window_info.remove(&10);
    admit(&mut state, 10, "Loading", OPENING_RECT);
    rename(&mut state, 10, "Popup");
    assert!(state.focused_workspace().unwrap().is_floating(10));
}

#[test]
fn replaced_handle_without_destroy_ignores_old_and_tracks_new_window() {
    let mut state = state_with_rules(vec![title_rule("^Popup$", WindowAction::Float)]);
    admit(&mut state, 10, "Loading", OPENING_RECT);
    let old_token = state.managed_lifetime_tokens[&10];
    state.injected_live_hwnds.insert(10);
    state
        .injected_managed_tokens
        .insert(10, old_token.wrapping_add(9));

    rename(&mut state, 10, "Popup");
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.focused_workspace().unwrap().is_floating(10));

    state.injected_window_info.get_mut(&10).unwrap().title = "Loading".into();
    state.handle_window_event(WindowEvent::Created(10, 1));
    assert!(state.find_window_workspace(10).is_some());
    assert!(!state.focused_workspace().unwrap().is_floating(10));

    rename(&mut state, 10, "Popup");
    assert!(state.focused_workspace().unwrap().is_floating(10));
}

#[test]
fn unrelated_or_same_action_title_does_not_consume_record() {
    let mut state = state_with_rules(vec![
        title_rule("^StayTiled$", WindowAction::Tile),
        title_rule("^Popup$", WindowAction::Float),
    ]);
    admit(&mut state, 10, "Loading", OPENING_RECT);
    rename(&mut state, 10, "Unrelated");
    assert!(!state.focused_workspace().unwrap().is_floating(10));

    rename(&mut state, 10, "StayTiled");
    assert!(!state.focused_workspace().unwrap().is_floating(10));

    rename(&mut state, 10, "Popup");
    assert!(state.focused_workspace().unwrap().is_floating(10));
}

#[test]
fn skips_when_window_is_toggled_dragged_resized_minimized_or_scratchpad() {
    enum Case {
        ToggledFloating,
        ToggledTiled,
        Dragged,
        Resized,
        Minimized,
        ScratchpadShown,
        ScratchpadStashed,
    }

    for case in [
        Case::ToggledFloating,
        Case::ToggledTiled,
        Case::Dragged,
        Case::Resized,
        Case::Minimized,
        Case::ScratchpadShown,
        Case::ScratchpadStashed,
    ] {
        let rules = if matches!(case, Case::ToggledTiled) {
            vec![
                title_rule("^Dialog$", WindowAction::Float),
                title_rule("^Hidden$", WindowAction::Ignore),
            ]
        } else {
            vec![title_rule("^Hidden$", WindowAction::Ignore)]
        };
        let mut state = state_with_rules(rules);
        let initial_title = if matches!(case, Case::ToggledTiled) {
            "Dialog"
        } else {
            "Loading"
        };
        admit(&mut state, 10, initial_title, OPENING_RECT);
        state.previous_focused_hwnd = Some(10);
        state.injected_foreground_hwnd = Some(Some(10));

        let expected_floating = match case {
            Case::ToggledFloating => {
                state.handle_command(IpcCommand::ToggleFloating);
                true
            }
            Case::ToggledTiled => {
                assert!(state.focused_workspace().unwrap().is_floating(10));
                state.handle_command(IpcCommand::ToggleFloating);
                false
            }
            Case::Dragged => {
                state.drag_state = Some(DragState {
                    hwnd: 10,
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
                });
                false
            }
            Case::Resized => {
                state.resize_hwnd = Some(10);
                false
            }
            Case::Minimized => {
                state.focused_workspace_mut().unwrap().mark_minimized(10);
                false
            }
            Case::ScratchpadShown => {
                state.scratchpad = Some(ScratchpadState {
                    window_id: 10,
                    shown: true,
                    saved_rect: None,
                    frame_insets: None,
                    origin_row: 0,
                    origin_column: 0,
                    origin_sibling: None,
                });
                false
            }
            Case::ScratchpadStashed => {
                state.scratchpad = Some(ScratchpadState {
                    window_id: 10,
                    shown: false,
                    saved_rect: None,
                    frame_insets: None,
                    origin_row: 0,
                    origin_column: 0,
                    origin_sibling: None,
                });
                false
            }
        };

        rename(&mut state, 10, "Hidden");
        assert!(state.find_window_workspace(10).is_some());
        assert_eq!(
            state.focused_workspace().unwrap().is_floating(10),
            expected_floating
        );
    }
}

#[test]
fn class_only_rule_does_nothing_and_broader_rule_above_title_rule_wins() {
    let mut no_title = state_with_rules(vec![
        WindowRule {
            match_class: Some(format!("^{CLASS}$")),
            match_max_width: Some(900),
            action: WindowAction::Float,
            ..Default::default()
        },
        WindowRule {
            match_class: Some(format!("^{CLASS}$")),
            action: WindowAction::Tile,
            ..Default::default()
        },
        title_rule("^Popup$", WindowAction::Ignore),
    ]);
    admit(&mut no_title, 10, "Loading", OPENING_RECT);
    assert!(no_title.focused_workspace().unwrap().is_floating(10));
    rename(&mut no_title, 10, "Popup");
    assert!(no_title.find_window_workspace(10).is_some());
    assert!(no_title.focused_workspace().unwrap().is_floating(10));

    let mut shadowed = state_with_rules(vec![
        WindowRule {
            match_class: Some(format!("^{CLASS}$")),
            action: WindowAction::Tile,
            ..Default::default()
        },
        title_rule("^Popup$", WindowAction::Float),
    ]);
    admit(&mut shadowed, 20, "Loading", OPENING_RECT);
    rename(&mut shadowed, 20, "Popup");
    assert!(!shadowed.focused_workspace().unwrap().is_floating(20));
}

#[test]
fn late_rule_ignores_opening_only_fields() {
    let mut state = state_with_rules(vec![WindowRule {
        column_width: Some(0.3),
        open_on_workspace: Some(2),
        sticky: true,
        ..title_rule("^Popup$", WindowAction::Float)
    }]);
    admit(&mut state, 10, "Loading", OPENING_RECT);
    rename(&mut state, 10, "Popup");
    assert_eq!(state.find_window_workspace(10), Some((1, 0)));
    assert!(state.focused_workspace().unwrap().is_floating(10));
    assert!(!state.sticky_windows.contains(&10));
    assert!(
        !state
            .focused_workspace()
            .unwrap()
            .floating_windows()
            .iter()
            .find(|w| w.id == 10)
            .unwrap()
            .pinned
    );

    let mut tile_state = state_with_rules(vec![
        title_rule("^Dialog$", WindowAction::Float),
        WindowRule {
            column_width: Some(0.3),
            open_on_workspace: Some(2),
            sticky: true,
            ..title_rule("^Tiled$", WindowAction::Tile)
        },
    ]);
    admit(&mut tile_state, 20, "Dialog", OPENING_RECT);
    rename(&mut tile_state, 20, "Tiled");
    assert_eq!(tile_state.find_window_workspace(20), Some((1, 0)));
    assert!(!tile_state.focused_workspace().unwrap().is_floating(20));
    assert!(!tile_state.sticky_windows.contains(&20));
    let viewport_width = tile_state.viewport_width_for(1);
    let col_width = tile_state
        .focused_workspace()
        .unwrap()
        .effective_column_width(
            0,
            &tile_state.focused_workspace().unwrap().columns()[0],
            viewport_width,
        );
    assert_ne!(
        col_width,
        tile_state
            .focused_workspace()
            .unwrap()
            .column_width_for_fraction(0.3, viewport_width)
    );
}

#[test]
fn unchanged_title_event_does_not_rerun_size_limited_match() {
    let mut state = state_with_rules(vec![
        WindowRule {
            match_max_width: Some(900),
            ..title_rule(".*", WindowAction::Float)
        },
        title_rule(".*", WindowAction::Tile),
    ]);
    admit(&mut state, 10, "Dialog", OPENING_RECT);
    assert!(state.focused_workspace().unwrap().is_floating(10));

    state.handle_window_event(WindowEvent::TitleChanged(10));
    assert!(state.focused_workspace().unwrap().is_floating(10));
}

#[test]
fn startup_explicit_readmit_and_restored_slot_get_no_late_check() {
    let rule = title_rule("^Popup$", WindowAction::Float);

    let mut startup = state_with_rules(vec![rule.clone()]);
    let info = make_info(10, "Loading", OPENING_RECT);
    startup.injected_window_info.insert(10, info.clone());
    startup.injected_enumerated_windows = Some(vec![info]);
    assert_eq!(startup.enumerate_and_add_windows().unwrap(), 1);
    rename(&mut startup, 10, "Popup");
    assert!(!startup.focused_workspace().unwrap().is_floating(10));

    let mut readmit = state_with_rules(vec![rule.clone()]);
    readmit
        .injected_window_info
        .insert(20, make_info(20, "Loading", OPENING_RECT));
    readmit.try_admit_window(20, AdmissionKind::ExplicitReadmit);
    assert!(readmit.find_window_workspace(20).is_some());
    rename(&mut readmit, 20, "Popup");
    assert!(!readmit.focused_workspace().unwrap().is_floating(20));

    let mut restored = state_with_rules(vec![rule]);
    admit(&mut restored, 30, "Loading", OPENING_RECT);
    restored.handle_system_suspend();
    restored.recreated_window_slots.suspended_at = Some(Instant::now() - Duration::from_secs(2));
    restored.handle_system_resume();
    restored
        .window_managed_at
        .insert(30, Instant::now() - Duration::from_secs(31));
    restored.injected_window_info.remove(&30);
    restored.handle_window_event(WindowEvent::Hidden(30, 1));
    restored.handle_window_event(WindowEvent::Destroyed(30));
    admit(&mut restored, 31, "Loading", OPENING_RECT);
    rename(&mut restored, 31, "Popup");
    assert!(!restored.focused_workspace().unwrap().is_floating(31));
}
