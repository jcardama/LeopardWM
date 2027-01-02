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
        (
            "size_conditioned_opening_rect",
            WindowRule {
                match_max_width: Some(900),
                ..title_rule("^Popup$", WindowAction::Float)
            },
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
        // Move and enlarge past match_max_width after admission so both
        // opening_rect position/size and opening_size matching are exercised.
        state.injected_window_info.get_mut(&10).unwrap().rect = Rect::new(400, 300, 1000, 800);

        rename(&mut state, 10, "Popup");
        let ws = state.focused_workspace().unwrap();
        assert!(
            ws.is_floating(10),
            "{name}: should float after title change"
        );
        assert_eq!(floating_rect(&state, 10), expected, "{name}");
    }
}

#[test]
fn size_conditioned_title_rule_respects_first_match_and_opening_size() {
    let mut geometry = state_with_rules(vec![
        WindowRule {
            match_max_width: Some(800),
            width: Some(420),
            height: Some(310),
            ..title_rule("^Popup$", WindowAction::Float)
        },
        WindowRule {
            width: Some(650),
            height: Some(500),
            ..title_rule("^Popup$", WindowAction::Float)
        },
    ]);
    admit(&mut geometry, 10, "Loading", OPENING_RECT);
    geometry.injected_window_info.get_mut(&10).unwrap().rect = Rect::new(400, 300, 1000, 800);
    rename(&mut geometry, 10, "Popup");
    assert!(geometry.focused_workspace().unwrap().is_floating(10));
    assert_eq!(
        floating_rect(&geometry, 10),
        Rect::new(OPENING_RECT.x, OPENING_RECT.y, 420, 310)
    );

    let mut non_title_above = state_with_rules(vec![
        WindowRule {
            match_class: Some(format!("^{CLASS}$")),
            match_max_width: Some(900),
            action: WindowAction::Float,
            ..Default::default()
        },
        title_rule("^Popup$", WindowAction::Ignore),
    ]);
    admit(&mut non_title_above, 20, "Loading", OPENING_RECT);
    assert!(non_title_above.focused_workspace().unwrap().is_floating(20));
    non_title_above
        .injected_window_info
        .get_mut(&20)
        .unwrap()
        .rect = Rect::new(400, 300, 1200, 800);
    rename(&mut non_title_above, 20, "Popup");
    assert!(non_title_above.find_window_workspace(20).is_some());
    assert!(non_title_above.focused_workspace().unwrap().is_floating(20));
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

struct RealTarget {
    _window: crate::tests::display_change_regression::ConsoleWindow,
    _desktop: crate::tests::display_change_regression::FixtureDesktop,
    hwnd: u64,
    token: u64,
}

fn spawn_real_target() -> RealTarget {
    let desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
    let window = crate::tests::display_change_regression::ConsoleWindow::spawn();
    let hwnd = window.window_id;
    let token = leopardwm_platform_win32::stamp_managed_lifetime_token(hwnd).unwrap();
    RealTarget {
        _window: window,
        _desktop: desktop,
        hwnd,
        token,
    }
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
    if crate::tests::run_in_placement_test_process(
        "late_title_rule_tests::late_actions_scroll_and_land_without_focus_resync",
    ) {
        return;
    }
    let real = spawn_real_target();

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
                    let id = if action == WindowAction::Ignore {
                        state.next_injected_lifetime_token = real.token;
                        real.hwnd
                    } else {
                        30
                    };
                    admit(&mut state, id, "Wide", OPENING_RECT);
                    id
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

    if crate::tests::run_in_placement_test_process(
        "late_title_rule_tests::late_ignore_waits_for_pending_placement_work",
    ) {
        return;
    }
    let real = spawn_real_target();
    let mut state = animated_state_with_rules(vec![title_rule("^Hidden$", WindowAction::Ignore)]);
    admit(&mut state, 10, "First", OPENING_RECT);
    state.next_injected_lifetime_token = real.token;
    admit(&mut state, real.hwnd, "Loading", OPENING_RECT);
    let (finish_tx, finish_rx) = mpsc::channel();
    state
        .pending_apply_workers
        .push(std::thread::spawn(move || {
            let _ = finish_rx.recv();
        }));

    rename(&mut state, real.hwnd, "Hidden");
    assert!(
        state.find_window_workspace(real.hwnd).is_some(),
        "window must stay managed while placement worker is still running"
    );

    finish_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.pending_apply_workers[0].is_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    state.handle_window_event(WindowEvent::TitleChanged(real.hwnd));
    assert!(state.find_window_workspace(real.hwnd).is_none());
}

#[test]
fn late_ignore_waits_for_animation_barrier_and_retries() {
    if crate::tests::run_in_placement_test_process(
        "late_title_rule_tests::late_ignore_waits_for_animation_barrier_and_retries",
    ) {
        return;
    }
    let real = spawn_real_target();
    let mut state = animated_state_with_rules(vec![title_rule("^Hidden$", WindowAction::Ignore)]);
    admit(&mut state, 10, "First", OPENING_RECT);
    state.next_injected_lifetime_token = real.token;
    admit(&mut state, real.hwnd, "Loading", OPENING_RECT);
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4);
    let worker = crate::animation_worker::AnimationWorkerHandle::spawn(
        event_tx,
        state.apply_worker_cancelled.clone(),
    )
    .unwrap();
    let unblock = worker.block_for_test();
    state.animation_worker_control = Some(worker.control());

    rename(&mut state, real.hwnd, "Hidden");
    assert!(
        state.find_window_workspace(real.hwnd).is_some(),
        "window must stay managed while animation worker barrier is blocked"
    );

    unblock.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.animation_placement_worker_is_idle() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    state.handle_window_event(WindowEvent::TitleChanged(real.hwnd));
    assert!(state.find_window_workspace(real.hwnd).is_none());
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

fn set_window_title(hwnd: u64, title: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::SetWindowTextW;

    let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    unsafe { SetWindowTextW(HWND(hwnd as usize as *mut _), PCWSTR(wide.as_ptr())).unwrap() };
}

#[test]
fn late_ignore_restores_or_preserves_real_window_geometry() {
    if crate::tests::run_in_placement_test_process(
        "late_title_rule_tests::late_ignore_restores_or_preserves_real_window_geometry",
    ) {
        return;
    }
    let _desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
    let window = crate::tests::display_change_regression::ConsoleWindow::spawn();
    let hwnd = window.window_id;
    let token = leopardwm_platform_win32::stamp_managed_lifetime_token(hwnd).unwrap();
    let primary = leopardwm_platform_win32::get_primary_monitor().unwrap();
    let area = primary.work_area;
    let opening = Rect::new(area.x + 80, area.y + 60, 480, 320);
    let visible = Rect::new(area.x + 24, area.y + 24, opening.width, opening.height);
    let scrolled = Rect::new(primary.rect.x - 360 - 20, opening.y, 360, 260);
    let behind_side_taskbar = Rect::new(primary.rect.x, opening.y, 240, 260);
    let mut side_taskbar_primary = primary.clone();
    side_taskbar_primary.work_area.x = behind_side_taskbar.right();
    side_taskbar_primary.work_area.width =
        primary.work_area.right() - side_taskbar_primary.work_area.x;
    let off_all = Rect::new(primary.rect.right() + 2000, primary.rect.y + 100, 500, 360);
    let console_ignore = WindowRule {
        match_class: Some("^ConsoleWindowClass$".into()),
        match_title: Some("^Hidden$".into()),
        action: WindowAction::Ignore,
        ..Default::default()
    };
    let console_float_init = WindowRule {
        match_class: Some("^ConsoleWindowClass$".into()),
        match_title: Some("^Command Prompt$".into()),
        action: WindowAction::Float,
        ..Default::default()
    };

    for (name, monitor, parked, target_pos, opening_override, start_floating, app_fullscreen) in [
        (
            "scrolled_off",
            &primary,
            false,
            scrolled,
            None,
            false,
            false,
        ),
        ("parked", &primary, true, opening, None, false, false),
        (
            "behind_side_taskbar",
            &side_taskbar_primary,
            false,
            behind_side_taskbar,
            None,
            false,
            false,
        ),
        (
            "visible_tiled",
            &primary,
            false,
            visible,
            None,
            false,
            false,
        ),
        (
            "visible_tiled_fallback",
            &primary,
            false,
            visible,
            Some(off_all),
            false,
            false,
        ),
        (
            "visible_tiled_app_fullscreen",
            &primary,
            false,
            visible,
            None,
            false,
            true,
        ),
        (
            "visible_floating",
            &primary,
            false,
            visible,
            None,
            true,
            false,
        ),
        (
            "fallback_parked",
            &primary,
            true,
            opening,
            Some(off_all),
            false,
            false,
        ),
        (
            "fallback_scrolled",
            &primary,
            false,
            scrolled,
            Some(off_all),
            false,
            false,
        ),
    ] {
        set_window_title(hwnd, "Command Prompt");
        leopardwm_platform_win32::position_window(hwnd, opening).unwrap();
        let actual_opening = leopardwm_platform_win32::get_window_chrome_rect(hwnd).unwrap();
        let rules = if start_floating {
            vec![console_float_init.clone(), console_ignore.clone()]
        } else {
            vec![console_ignore.clone()]
        };
        let mut state = AppState::new_with_config(
            Config {
                window_rules: rules,
                ..Default::default()
            },
            vec![monitor.clone()],
        );
        state.reduce_motion = true;
        state.paused = false;
        state.injected_apply_placements_behavior = Some(
            crate::state::TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO),
        );
        state.next_injected_lifetime_token = token;
        state.handle_window_event(WindowEvent::Created(hwnd, 0));
        assert!(state.find_window_workspace(hwnd).is_some(), "{name}");
        assert_eq!(
            state.focused_workspace().unwrap().is_floating(hwnd),
            start_floating,
            "{name}"
        );
        assert_eq!(
            state.late_title_rule_windows[&hwnd].opening_rect, actual_opening,
            "{name}"
        );

        if parked {
            leopardwm_platform_win32::move_window_offscreen(hwnd).unwrap();
        } else {
            leopardwm_platform_win32::position_window(hwnd, target_pos).unwrap();
        }
        let before_chrome = leopardwm_platform_win32::get_window_chrome_rect(hwnd).unwrap();
        let before_visible = leopardwm_platform_win32::get_window_visible_rect(hwnd).unwrap();
        if parked {
            assert!(
                leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&before_chrome),
                "{name}"
            );
        } else if target_pos == scrolled {
            assert!(!before_visible.intersects(&monitor.rect), "{name}");
            assert!(
                !leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&before_chrome),
                "{name}"
            );
        } else if target_pos == behind_side_taskbar {
            assert!(before_visible.intersects(&monitor.rect), "{name}");
            assert!(!before_visible.intersects(&monitor.work_area), "{name}");
            assert!(
                !leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&before_chrome),
                "{name}"
            );
        } else if target_pos == visible {
            assert!(before_visible.intersects(&monitor.work_area), "{name}");
            assert_ne!(before_chrome, actual_opening, "{name}");
        }
        if app_fullscreen {
            state.application_fullscreen.insert(
                hwnd,
                crate::state::ApplicationFullscreenState {
                    monitor_id: monitor.id,
                    rect: before_chrome,
                },
            );
            assert!(state.is_application_fullscreen(hwnd), "{name}");
        }
        let expected = if let Some(off_rect) = opening_override {
            state
                .late_title_rule_windows
                .get_mut(&hwnd)
                .unwrap()
                .opening_rect = off_rect;
            Rect::new(area.x, area.y, before_chrome.width, before_chrome.height)
        } else if target_pos == visible && (start_floating || app_fullscreen) {
            before_chrome
        } else {
            actual_opening
        };

        set_window_title(hwnd, "Hidden");
        state.handle_window_event(WindowEvent::TitleChanged(hwnd));

        assert!(state.find_window_workspace(hwnd).is_none(), "{name}");
        assert_eq!(
            leopardwm_platform_win32::get_window_chrome_rect(hwnd),
            Some(expected),
            "{name}"
        );
    }
}

#[test]
fn size_conditioned_late_ignore_stays_ignored_after_config_reload() {
    if crate::tests::run_in_placement_test_process(
        "late_title_rule_tests::size_conditioned_late_ignore_stays_ignored_after_config_reload",
    ) {
        return;
    }
    let _desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
    let window = crate::tests::display_change_regression::ConsoleWindow::spawn();
    let hwnd = window.window_id;
    let token = leopardwm_platform_win32::stamp_managed_lifetime_token(hwnd).unwrap();
    let primary = leopardwm_platform_win32::get_primary_monitor().unwrap();
    let area = primary.work_area;
    let opening = Rect::new(area.x + 80, area.y + 60, 480, 320);
    let tiled_width = (opening.width + 400).min(area.width - 48);
    let tiled_rect = Rect::new(area.x + 24, area.y + 24, tiled_width, opening.height);

    set_window_title(hwnd, "Command Prompt");
    leopardwm_platform_win32::position_window(hwnd, tiled_rect).unwrap();
    let actual_tiled = leopardwm_platform_win32::get_window_chrome_rect(hwnd).unwrap();
    leopardwm_platform_win32::position_window(hwnd, opening).unwrap();
    let actual_opening = leopardwm_platform_win32::get_window_chrome_rect(hwnd).unwrap();
    let opening_logical_w =
        leopardwm_platform_win32::scale_px(actual_opening.width, 1.0 / primary.scale_factor);
    let tiled_logical_w =
        leopardwm_platform_win32::scale_px(actual_tiled.width, 1.0 / primary.scale_factor);
    assert!(
        tiled_logical_w > opening_logical_w + 1,
        "opening={actual_opening:?} ({opening_logical_w}) tiled={actual_tiled:?} ({tiled_logical_w}) area={area:?}"
    );
    let max_width = opening_logical_w + (tiled_logical_w - opening_logical_w) / 2;
    assert!(opening_logical_w <= max_width && max_width < tiled_logical_w);

    let rule = WindowRule {
        match_class: Some("^ConsoleWindowClass$".into()),
        match_title: Some("^Hidden$".into()),
        match_max_width: Some(max_width),
        action: WindowAction::Ignore,
        ..Default::default()
    };
    let mut state = AppState::new_with_config(
        Config {
            window_rules: vec![rule],
            ..Default::default()
        },
        vec![primary.clone()],
    );
    state.reduce_motion = true;
    state.paused = false;
    state.injected_apply_placements_behavior = Some(
        crate::state::TestApplyPlacementsBehavior::SleepAndSucceed(Duration::ZERO),
    );
    state.next_injected_lifetime_token = token;
    state.handle_window_event(WindowEvent::Created(hwnd, 0));
    assert!(state.find_window_workspace(hwnd).is_some());
    assert!(!state.focused_workspace().unwrap().is_floating(hwnd));
    assert_eq!(
        state.late_title_rule_windows[&hwnd].opening_rect,
        actual_opening
    );

    leopardwm_platform_win32::position_window(hwnd, tiled_rect).unwrap();
    assert_eq!(
        leopardwm_platform_win32::get_window_chrome_rect(hwnd),
        Some(actual_tiled)
    );
    assert!(leopardwm_platform_win32::get_window_visible_rect(hwnd)
        .unwrap()
        .intersects(&primary.work_area));
    assert!(state.window_rule_size(&actual_tiled).0 > max_width);

    set_window_title(hwnd, "Hidden");
    state.handle_window_event(WindowEvent::TitleChanged(hwnd));
    assert!(state.find_window_workspace(hwnd).is_none());

    let current_info = leopardwm_platform_win32::get_window_info(hwnd).unwrap();
    assert_eq!(current_info.title, "Hidden");
    state.injected_enumerated_windows = Some(vec![current_info.clone()]);
    let reload_config = state.config.clone();
    state.apply_config(reload_config);

    assert!(
        state.find_window_workspace(hwnd).is_none(),
        "size-conditioned late-ignored window must stay ignored across apply_config (rect: {:?})",
        current_info.rect
    );
    assert!(state.size_ignored_windows.contains(&hwnd));
    assert_eq!(
        leopardwm_platform_win32::get_window_chrome_rect(hwnd),
        Some(actual_opening)
    );
}

#[test]
fn late_ignore_restore_failure_keeps_window_managed_and_requests_reapply() {
    let mut state = state_with_rules(vec![title_rule("^Hidden$", WindowAction::Ignore)]);
    state.paused = false;
    state.injected_apply_placements_behavior = Some(
        crate::state::TestApplyPlacementsBehavior::SleepAndFail(Duration::ZERO),
    );
    admit(&mut state, 0, "Loading", OPENING_RECT);
    state.injected_window_info.get_mut(&0).unwrap().rect = Rect::new(-1000, 80, 740, 520);
    let applies_before = state.layout_apply_count;

    rename(&mut state, 0, "Hidden");

    assert!(state.find_window_workspace(0).is_some());
    assert!(state.late_title_rule_windows.contains_key(&0));
    assert!(state.pending_idle_layout_reapply);
    assert_eq!(state.layout_apply_count, applies_before + 1);
    assert_eq!(state.idle_layout_reapply_failures, 1);
}

#[test]
fn reload_ignore_restores_or_preserves_real_window_geometry() {
    use std::sync::atomic::Ordering;

    if crate::tests::run_in_placement_test_process(
        "late_title_rule_tests::reload_ignore_restores_or_preserves_real_window_geometry",
    ) {
        return;
    }
    let _desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
    let window = crate::tests::display_change_regression::ConsoleWindow::spawn();
    let hwnd = window.window_id;
    let token = leopardwm_platform_win32::stamp_managed_lifetime_token(hwnd).unwrap();
    let primary = leopardwm_platform_win32::get_primary_monitor().unwrap();
    let area = primary.work_area;
    let opening = Rect::new(area.x + 80, area.y + 60, 480, 320);
    let visible = Rect::new(area.x + 24, area.y + 24, opening.width, opening.height);
    let scrolled = Rect::new(primary.rect.x - 360 - 20, opening.y, 360, 260);
    let behind_side_taskbar = Rect::new(primary.rect.x, opening.y, 240, 260);
    let mut side_taskbar_primary = primary.clone();
    side_taskbar_primary.work_area.x = behind_side_taskbar.right();
    side_taskbar_primary.work_area.width =
        primary.work_area.right() - side_taskbar_primary.work_area.x;
    let mut secondary = primary.clone();
    secondary.id = primary.id + 1;
    secondary.is_primary = false;
    secondary.device_name = "DISPLAY2".into();
    secondary.work_area = Rect::new(
        area.x + 240,
        area.y + 120,
        (area.width - 240).max(400),
        (area.height - 120).max(300),
    );
    let console_ignore = WindowRule {
        match_class: Some("^ConsoleWindowClass$".into()),
        match_title: Some("^Hidden$".into()),
        action: WindowAction::Ignore,
        ..Default::default()
    };

    enum Case {
        ScrolledOffManagedMonitor,
        ParkedInactiveWorkspace,
        BehindSideTaskbar,
        Visible,
        Minimized,
        ManagedMonitorGoneFallbackToPrimary,
    }

    for (name, case) in [
        (
            "scrolled_off_managed_monitor",
            Case::ScrolledOffManagedMonitor,
        ),
        ("parked_inactive_workspace", Case::ParkedInactiveWorkspace),
        ("behind_side_taskbar", Case::BehindSideTaskbar),
        ("visible", Case::Visible),
        ("minimized", Case::Minimized),
        (
            "managed_monitor_gone_fallback_to_primary",
            Case::ManagedMonitorGoneFallbackToPrimary,
        ),
    ] {
        set_window_title(hwnd, "Hidden");
        leopardwm_platform_win32::position_window(hwnd, opening).unwrap();
        let (monitors, target_monitor_id, target_ws_idx, target_work_area, disconnect_monitor) =
            match case {
                Case::ScrolledOffManagedMonitor | Case::ParkedInactiveWorkspace => (
                    vec![primary.clone(), secondary.clone()],
                    secondary.id,
                    usize::from(matches!(case, Case::ParkedInactiveWorkspace)),
                    secondary.work_area,
                    false,
                ),
                Case::BehindSideTaskbar => (
                    vec![side_taskbar_primary.clone()],
                    side_taskbar_primary.id,
                    0,
                    side_taskbar_primary.work_area,
                    false,
                ),
                Case::Visible => (
                    vec![primary.clone()],
                    primary.id,
                    0,
                    primary.work_area,
                    false,
                ),
                // On a private FixtureDesktop without a shell, Windows places iconic
                // stubs at the bottom-left corner rather than (-32000, -32000). Use
                // only `secondary`, whose work_area excludes that corner, so the test
                // always exercises the off-screen branch.
                Case::Minimized => (
                    vec![secondary.clone()],
                    secondary.id,
                    0,
                    secondary.work_area,
                    false,
                ),
                Case::ManagedMonitorGoneFallbackToPrimary => (
                    vec![primary.clone(), secondary.clone()],
                    secondary.id,
                    0,
                    primary.work_area,
                    true,
                ),
            };
        let mut state = AppState::new_with_config(Config::default(), monitors);
        state.reduce_motion = true;
        state.paused = false;
        state.ensure_workspace_exists(target_monitor_id, target_ws_idx + 1);
        state
            .workspaces
            .get_mut(&target_monitor_id)
            .unwrap()
            .get_mut(target_ws_idx)
            .unwrap()
            .insert_window(hwnd, None)
            .unwrap();
        if disconnect_monitor {
            state.monitors.remove(&target_monitor_id);
        }
        state.managed_lifetime_tokens.insert(hwnd, token);
        state.snap_disabled_hwnds.insert(hwnd);
        state.previous_focused_hwnd = Some(hwnd);

        match case {
            Case::ScrolledOffManagedMonitor => {
                leopardwm_platform_win32::position_window(hwnd, scrolled).unwrap();
            }
            Case::ParkedInactiveWorkspace | Case::ManagedMonitorGoneFallbackToPrimary => {
                leopardwm_platform_win32::move_window_offscreen(hwnd).unwrap();
            }
            Case::BehindSideTaskbar => {
                leopardwm_platform_win32::position_window(hwnd, behind_side_taskbar).unwrap();
            }
            Case::Visible => {
                leopardwm_platform_win32::position_window(hwnd, visible).unwrap();
            }
            Case::Minimized => {
                use windows::Win32::Foundation::HWND;
                use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_MINIMIZE};
                unsafe {
                    let _ = ShowWindow(HWND(hwnd as usize as *mut _), SW_MINIMIZE);
                }
            }
        }
        let before_chrome = leopardwm_platform_win32::get_window_chrome_rect(hwnd).unwrap();
        let before_visible = leopardwm_platform_win32::get_window_visible_rect(hwnd).unwrap();
        match case {
            Case::ScrolledOffManagedMonitor => {
                assert!(!before_visible.intersects(&primary.rect), "{name}");
                assert!(
                    !leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&before_chrome),
                    "{name}"
                );
            }
            Case::ParkedInactiveWorkspace | Case::ManagedMonitorGoneFallbackToPrimary => {
                assert!(
                    leopardwm_platform_win32::is_move_offscreen_sentinel_rect(&before_chrome),
                    "{name}"
                );
            }
            Case::BehindSideTaskbar => {
                assert!(
                    before_visible.intersects(&side_taskbar_primary.rect),
                    "{name}"
                );
                assert!(
                    !before_visible.intersects(&side_taskbar_primary.work_area),
                    "{name}"
                );
            }
            Case::Visible => {
                assert!(before_visible.intersects(&primary.work_area), "{name}");
            }
            Case::Minimized => {
                assert_eq!(
                    leopardwm_platform_win32::window_minimized_state(hwnd),
                    Some(true),
                    "{name}"
                );
                assert!(
                    !before_visible.intersects(&target_work_area),
                    "{name}: before_chrome={before_chrome:?} before_visible={before_visible:?} target_work_area={target_work_area:?}"
                );
            }
        }
        let expected = match case {
            Case::Visible | Case::Minimized => before_chrome,
            _ => leopardwm_platform_win32::compute_restore_rect_from_offscreen(
                &before_chrome,
                &target_work_area,
            ),
        };
        let invalidations_before = state.physical_invalidation_id.load(Ordering::SeqCst);

        let mut next_config = state.config.clone();
        next_config.window_rules = vec![console_ignore.clone()];
        state.apply_config(next_config);

        assert!(state.find_window_workspace(hwnd).is_none(), "{name}");
        // One bump from the drain, plus one from clear_physical_window_state on the ignored window.
        assert_eq!(
            state.physical_invalidation_id.load(Ordering::SeqCst),
            invalidations_before + 2,
            "{name}: drain must run exactly once"
        );
        assert_eq!(
            state.injected_native_uncloak_count.load(Ordering::Relaxed),
            1,
            "{name}: reload ignore must release native state"
        );
        assert!(!state.snap_disabled_hwnds.contains(&hwnd), "{name}");
        assert!(!state.managed_lifetime_tokens.contains_key(&hwnd), "{name}");
        assert_eq!(state.previous_focused_hwnd, None, "{name}");
        assert_eq!(
            leopardwm_platform_win32::get_window_chrome_rect(hwnd),
            Some(expected),
            "{name}"
        );
        if matches!(case, Case::Minimized) {
            use windows::Win32::Foundation::HWND;
            use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_RESTORE};
            assert_eq!(
                leopardwm_platform_win32::window_minimized_state(hwnd),
                Some(true),
                "{name}: minimized window must remain iconic"
            );
            let after_visible = leopardwm_platform_win32::get_window_visible_rect(hwnd).unwrap();
            assert!(
                !after_visible.intersects(&target_work_area),
                "{name}: minimized window must not be moved into work_area"
            );
            unsafe {
                let _ = ShowWindow(HWND(hwnd as usize as *mut _), SW_RESTORE);
            }
        }
    }
}

#[test]
fn reload_ignore_isolates_restore_failure_and_drains_once() {
    use std::sync::atomic::Ordering;

    if crate::tests::run_in_placement_test_process(
        "late_title_rule_tests::reload_ignore_isolates_restore_failure_and_drains_once",
    ) {
        return;
    }
    let _desktop = crate::tests::display_change_regression::FixtureDesktop::enter();
    let window = crate::tests::display_change_regression::ConsoleWindow::spawn();
    let hwnd = window.window_id;
    let token = leopardwm_platform_win32::stamp_managed_lifetime_token(hwnd).unwrap();
    let primary = leopardwm_platform_win32::get_primary_monitor().unwrap();
    let area = primary.work_area;
    let opening = Rect::new(area.x + 80, area.y + 60, 480, 320);

    set_window_title(hwnd, "Hidden");
    leopardwm_platform_win32::position_window(hwnd, opening).unwrap();
    leopardwm_platform_win32::move_window_offscreen(hwnd).unwrap();
    let before_chrome = leopardwm_platform_win32::get_window_chrome_rect(hwnd).unwrap();
    assert!(leopardwm_platform_win32::is_move_offscreen_sentinel_rect(
        &before_chrome
    ));

    let mut state = AppState::new_with_config(Config::default(), vec![primary.clone()]);
    state.reduce_motion = true;
    state.paused = false;
    state.injected_apply_placements_behavior = Some(
        crate::state::TestApplyPlacementsBehavior::SleepAndFail(Duration::ZERO),
    );
    state
        .injected_window_info
        .insert(0, make_info(0, "Hidden", Rect::new(-1000, 80, 740, 520)));
    let ws = state.focused_workspace_mut().unwrap();
    ws.insert_window(0, None).unwrap();
    ws.insert_window(hwnd, None).unwrap();
    state.managed_lifetime_tokens.insert(hwnd, token);

    let invalidations_before = state.physical_invalidation_id.load(Ordering::SeqCst);
    let mut next_config = state.config.clone();
    next_config.window_rules = vec![
        WindowRule {
            match_class: Some(format!("^{CLASS}$")),
            match_title: Some("^Hidden$".into()),
            action: WindowAction::Ignore,
            ..Default::default()
        },
        WindowRule {
            match_class: Some("^ConsoleWindowClass$".into()),
            match_title: Some("^Hidden$".into()),
            action: WindowAction::Ignore,
            ..Default::default()
        },
    ];
    state.apply_config(next_config);

    // One bump from the single drain, plus one from clear_physical_window_state on the ignored window.
    assert_eq!(
        state.physical_invalidation_id.load(Ordering::SeqCst),
        invalidations_before + 2,
        "drain must run once even when two windows are ignored"
    );
    assert!(
        state.find_window_workspace(0).is_some(),
        "unmovable window must stay managed"
    );
    assert!(
        state.find_window_workspace(hwnd).is_none(),
        "movable window must still be ignored"
    );
    assert_eq!(
        state.injected_native_uncloak_count.load(Ordering::Relaxed),
        1,
        "only the ignored window must release native state"
    );
    assert!(state.pending_idle_layout_reapply);
    let expected = leopardwm_platform_win32::compute_restore_rect_from_offscreen(
        &before_chrome,
        &primary.work_area,
    );
    assert_eq!(
        leopardwm_platform_win32::get_window_chrome_rect(hwnd),
        Some(expected)
    );
}

#[test]
fn reload_ignore_skips_ignore_on_drain_failure_and_skips_drain_without_ignore() {
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;

    let mut state = state_with_rules(vec![]);
    state.paused = false;
    admit(&mut state, 10, "IgnoreMe", OPENING_RECT);
    admit(&mut state, 20, "FloatMe", OPENING_RECT);
    let (finish_tx, finish_rx) = mpsc::channel();
    state
        .pending_apply_workers
        .push(std::thread::spawn(move || {
            let _ = finish_rx.recv();
        }));

    let invalidations_before = state.physical_invalidation_id.load(Ordering::SeqCst);
    let mut float_only = state.config.clone();
    float_only.window_rules = vec![title_rule("^FloatMe$", WindowAction::Float)];
    state.apply_config(float_only);

    assert_eq!(
        state.physical_invalidation_id.load(Ordering::SeqCst),
        invalidations_before,
        "reload without ignore transitions must not drain"
    );
    assert!(state.focused_workspace().unwrap().is_floating(20));

    let mut ignore_and_tile = state.config.clone();
    ignore_and_tile.window_rules = vec![
        title_rule("^IgnoreMe$", WindowAction::Ignore),
        title_rule("^FloatMe$", WindowAction::Tile),
    ];
    state.apply_config(ignore_and_tile);

    assert_eq!(
        state.physical_invalidation_id.load(Ordering::SeqCst),
        invalidations_before + 1,
        "reload with ignore transition must drain once"
    );
    assert!(
        state.find_window_workspace(10).is_some(),
        "ignore transition must be skipped when drain fails"
    );
    assert_eq!(
        state.injected_native_uncloak_count.load(Ordering::Relaxed),
        0
    );
    assert!(
        !state.focused_workspace().unwrap().is_floating(20),
        "non-ignore transition must still apply when ignore drain fails"
    );
    assert!(state.pending_idle_layout_reapply);

    finish_tx.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !state.pending_apply_workers[0].is_finished() {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    state.reap_finished_pending_apply_workers();
}
