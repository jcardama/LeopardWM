use super::*;
use crate::config::WindowRule;
use leopardwm_platform_win32 as platform;
use std::sync::atomic::{AtomicI32, AtomicU32};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    RegisterClassW, SetWindowPos, MINMAXINFO, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSENDCHANGING,
    SWP_NOZORDER, SW_MINIMIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WM_GETMINMAXINFO,
    WM_WINDOWPOSCHANGED, WNDCLASSW,
};

const SLOT_WIDTH: i32 = 320;

static APP_MIN_WIDTH: AtomicI32 = AtomicI32::new(0);
static LAST_RESIZE_FLAGS: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn min_width_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_GETMINMAXINFO {
        (*(lparam.0 as *mut MINMAXINFO)).ptMinTrackSize.x = APP_MIN_WIDTH.load(Ordering::SeqCst);
        return LRESULT(0);
    }
    if message == WM_WINDOWPOSCHANGED {
        let position = &*(lparam.0 as *const WINDOWPOS);
        if !position.flags.contains(SWP_NOSIZE) {
            LAST_RESIZE_FLAGS.store(position.flags.0, Ordering::SeqCst);
        }
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

/// An app window that enforces `APP_MIN_WIDTH`, on its own message pump.
struct MinWidthApp {
    id: u64,
    thread_id: u32,
    join: Option<thread::JoinHandle<()>>,
}

impl MinWidthApp {
    fn spawn(min_width: i32) -> Self {
        APP_MIN_WIDTH.store(min_width, Ordering::SeqCst);
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) } as usize;
        let (ready, receiver) = mpsc::channel();
        let join = thread::spawn(move || unsafe {
            assert_ne!(SetThreadDesktop(desktop as *mut _), 0);
            let instance = GetModuleHandleW(None).unwrap();
            let class = WNDCLASSW {
                lpfnWndProc: Some(min_width_proc),
                hInstance: instance.into(),
                lpszClassName: w!("LeopardWMMinWidthFixture"),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                w!("minimum width fixture"),
                WS_OVERLAPPEDWINDOW,
                48,
                48,
                600,
                400,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            ready
                .send((hwnd.0 as usize as u64, GetCurrentThreadId()))
                .unwrap();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                DispatchMessageW(&message);
            }
            DestroyWindow(hwnd).unwrap();
        });
        let (id, thread_id) = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        Self {
            id,
            thread_id,
            join: Some(join),
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.id as usize as *mut _)
    }

    fn visible_rect(&self) -> Rect {
        platform::get_window_visible_rect(self.id).unwrap()
    }

    fn resize_skipped_the_app(&self) -> bool {
        LAST_RESIZE_FLAGS.load(Ordering::SeqCst) & SWP_NOSENDCHANGING.0 != 0
    }

    /// The app puts itself back at its own minimum.
    fn grow_to_minimum(&self) {
        unsafe {
            SetWindowPos(
                self.hwnd(),
                None,
                0,
                0,
                APP_MIN_WIDTH.load(Ordering::SeqCst),
                self.visible_rect().height,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert!(self.visible_rect().width > SLOT_WIDTH + 100);
    }
}

impl Drop for MinWidthApp {
    fn drop(&mut self) {
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)).unwrap() };
        self.join.take().unwrap().join().unwrap();
    }
}

fn fixture_info(state: &mut AppState, window_id: u64) {
    let mut info = make_test_window_info(window_id);
    info.class_name = "MinWidthFixture".to_string();
    state.injected_window_info.insert(window_id, info);
}

fn rule(ignore_min_size: bool) -> WindowRule {
    WindowRule {
        match_class: Some("^MinWidthFixture$".to_string()),
        ignore_min_size,
        ..Default::default()
    }
}

fn app_state(app: &MinWidthApp) -> AppState {
    let mut state = placement_state(&[app.id]);
    fixture_info(&mut state, app.id);
    state
}

fn reload(state: &mut AppState, rules: Vec<WindowRule>) {
    let mut config = state.config.clone();
    config.window_rules = rules;
    state.apply_config(config);
    state.apply_layout().unwrap();
}

// Behavior: reloading the rule resizes an already open window below its app's
// minimum and drops the learned minimum; removing it restores the minimum.
// Regression: an unchanged slot takes the unchanged-layout fast path, or the
// learned minimum keeps widening the column.
#[test]
fn rule_reload_sizes_an_open_window_below_its_minimum_and_back() {
    if run_in_placement_test_process("tests::display_change_regression::ignore_min_size::rule_reload_sizes_an_open_window_below_its_minimum_and_back") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    // Wider than the monitor, so no minimum is learned and the slot never changes.
    let app = MinWidthApp::spawn(900);
    let mut state = app_state(&app);
    let slot = |state: &AppState| state.last_placed_layout_rects[&app.id];
    state.apply_layout().unwrap();
    let unchanged_slot = slot(&state);
    assert_eq!(unchanged_slot.width, SLOT_WIDTH);
    assert!(app.visible_rect().width > 800);
    assert!(!app.resize_skipped_the_app());

    reload(&mut state, vec![rule(true)]);
    assert_eq!(slot(&state), unchanged_slot);
    assert_eq!(app.visible_rect().width, SLOT_WIDTH);
    assert!(app.resize_skipped_the_app());

    reload(&mut state, Vec::new());
    assert_eq!(slot(&state), unchanged_slot);
    assert!(app.visible_rect().width > 800);
    assert!(!app.resize_skipped_the_app());

    // A minimum that fits is learned and widens the column until the rule returns.
    APP_MIN_WIDTH.store(500, Ordering::SeqCst);
    state.apply_layout_forced().unwrap();
    assert!(slot(&state).width > SLOT_WIDTH + 100);
    assert_eq!(app.visible_rect().width, slot(&state).width);

    reload(&mut state, vec![rule(true)]);
    assert_eq!(slot(&state).width, SLOT_WIDTH);
    assert_eq!(app.visible_rect().width, SLOT_WIDTH);

    reload(&mut state, Vec::new());
    assert!(slot(&state).width > SLOT_WIDTH + 100);
    assert_eq!(app.visible_rect().width, slot(&state).width);
}

// Behavior: a member returns to its slot after a restore and after growing back
// later; an app that insists gets three corrections per target, then none until
// the target changes or it stays quiet for ten seconds.
// Regression: no minimum is learned for members, so snap-back loops forever, or
// the single deferred recheck stops correcting after one attempt.
#[test]
fn member_returns_after_restore_and_gets_bounded_corrections() {
    if run_in_placement_test_process("tests::display_change_regression::ignore_min_size::member_returns_after_restore_and_gets_bounded_corrections") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    let app = MinWidthApp::spawn(500);
    let mut state = app_state(&app);
    state.config.window_rules = vec![rule(true)];
    state.compiled_rules = state.config.compile_window_rules();
    state.apply_layout().unwrap();
    let slot = app.visible_rect();
    assert_eq!(slot.width, SLOT_WIDTH);

    unsafe {
        let _ = ShowWindow(app.hwnd(), SW_MINIMIZE);
    }
    state.handle_window_event(WindowEvent::Minimized(app.id, 0));
    unsafe {
        let _ = ShowWindow(app.hwnd(), SW_RESTORE);
    }
    app.grow_to_minimum();
    state.handle_window_event(WindowEvent::Restored(app.id));
    assert_eq!(app.visible_rect(), slot);

    // Returns whether the daemon corrected the displaced window.
    let report = |state: &mut AppState, periodic: bool| {
        state.moved_or_resized_suppression.clear();
        let before = state.layout_apply_count;
        if periodic {
            state.deferred_moved_or_resized.insert(app.id);
            state.recheck_deferred_window_moves();
        } else {
            state.handle_window_event(WindowEvent::MovedOrResized(app.id));
        }
        state.layout_apply_count != before
    };
    let insist = |state: &mut AppState, periodic: bool| {
        app.grow_to_minimum();
        report(state, periodic)
    };
    let spend_budget = |state: &mut AppState| {
        for periodic in [false, true, true] {
            assert!(insist(state, periodic));
            assert_eq!(
                app.visible_rect().width,
                state.last_placed_layout_rects[&app.id].width
            );
        }
        for periodic in [false, true] {
            assert!(!insist(state, periodic));
            assert!(app.visible_rect().width > SLOT_WIDTH + 100);
        }
        assert!(state.last_placed_layout_rects.contains_key(&app.id));
    };
    spend_budget(&mut state);

    let last_seen = |state: &AppState| state.ignored_min_size_windows[&app.id].unwrap().last_seen;
    let quiet_for = |state: &mut AppState, seconds: u64| {
        let corrections = state.ignored_min_size_windows.get_mut(&app.id).unwrap();
        corrections.as_mut().unwrap().last_seen = Instant::now() - Duration::from_secs(seconds);
    };

    // A refused report restarts the quiet period, so insisting never renews.
    quiet_for(&mut state, 5);
    let aged = last_seen(&state);
    assert!(!report(&mut state, false));
    assert!(last_seen(&state) > aged);

    // A displacement that does not grow the window is still corrected.
    unsafe {
        SetWindowPos(
            app.hwnd(),
            None,
            slot.x + 100,
            slot.y,
            slot.width,
            slot.height,
            SWP_NOSENDCHANGING | SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .unwrap();
    }
    assert!(report(&mut state, false));
    assert_eq!(app.visible_rect(), slot);

    quiet_for(&mut state, 10);
    spend_budget(&mut state);

    state.workspaces.get_mut(&1).unwrap()[0]
        .set_column_width(0, 360)
        .unwrap();
    state.apply_layout().unwrap();
    assert!(insist(&mut state, false));
    assert_eq!(app.visible_rect().width, 360);
}

// Behavior: only tiled, non-fullscreen windows matched by any flagged rule are
// members, on every workspace, and no minimum is learned for them.
// Regression: first-match rule lookup, floating or fullscreen windows resized
// behind their app's back, or a new window's first animation frames unflagged.
#[test]
fn membership_is_tiled_windows_matched_by_any_flagged_rule() {
    let [tiled, floating, background, fullscreen, newcomer] =
        [1, 2, 3, 4, 5].map(|n| 0xFFFF_0000_0000_0000u64 + n);
    let mut state = placement_state(&[tiled]);
    state.config.behavior.swap_chain_ghost_animation = false;
    state.config.window_rules = vec![rule(false), rule(true)];
    state.compiled_rules = state.config.compile_window_rules();
    state.ensure_workspace_exists(1, 1);
    let workspaces = state.workspaces.get_mut(&1).unwrap();
    workspaces[0]
        .add_floating(floating, Rect::new(0, 0, 300, 200))
        .unwrap();
    workspaces[1].insert_window(background, Some(320)).unwrap();
    workspaces[1].insert_window(fullscreen, Some(320)).unwrap();
    assert!(workspaces[1].toggle_fullscreen());
    assert_eq!(workspaces[1].fullscreen_window_id(), Some(fullscreen));
    for id in [tiled, floating, background, fullscreen, newcomer] {
        fixture_info(&mut state, id);
    }
    let members = |state: &AppState| state.placement_platform_config().ignore_min_size;

    state.apply_layout().unwrap();
    assert_eq!(members(&state), [tiled, background].into());
    assert!(!state.propagate_size_violations(
        &[platform::WidthViolation {
            window_id: tiled,
            min_width: 500,
        }],
        &[platform::HeightViolation {
            window_id: tiled,
            min_height: 500,
        }],
    ));

    // A temporarily unreadable window keeps its membership.
    state.injected_window_info.remove(&tiled);
    state.workspaces.get_mut(&1).unwrap()[0]
        .insert_window(newcomer, Some(320))
        .unwrap();
    state.start_layout_transition_with_duration(Default::default(), 100);
    assert_eq!(members(&state), [tiled, background, newcomer].into());

    // A departed member keeps its last placement, so the next apply sees it left.
    state
        .last_placed_layout_rects
        .insert(background, Rect::new(0, 0, 320, 500));
    state.workspaces.get_mut(&1).unwrap()[1]
        .remove_window(background)
        .unwrap();
    state.refresh_ignored_min_size_windows();
    assert_eq!(members(&state), [tiled, newcomer].into());
    assert!(state.last_placed_layout_rects.contains_key(&background));

    // Each change reaches the next placement, also while a layout transition
    // holds back the apply itself. LeopardWM-maximized columns are not members.
    fixture_info(&mut state, tiled);
    let changes = [
        (IpcCommand::ToggleFloating, false),
        (IpcCommand::ToggleFloating, true),
        (IpcCommand::MaximizeColumn, false),
        (IpcCommand::MaximizeColumn, true),
        (IpcCommand::ToggleFullscreen, false),
        (IpcCommand::ToggleFullscreen, true),
    ];
    let column_width = |state: &AppState| {
        let workspace = &state.workspaces[&1][0];
        let row = &workspace.rows()[0];
        let column = row
            .columns()
            .iter()
            .find(|column| column.windows().contains(&newcomer))
            .unwrap();
        workspace.effective_column_width(0, column, 800)
    };
    for mid_transition in [false, true] {
        let mut slot_width = 0;
        for (command, member) in &changes {
            let case = format!("{command:?} member={member} mid_transition={mid_transition}");
            state.layout_transition = mid_transition.then(|| crate::state::LayoutTransition {
                start_rects: Default::default(),
                exit_rects: Default::default(),
                exit_provenance: Default::default(),
                elapsed_ms: 0,
                duration_ms: 150,
                easing: Default::default(),
                ghosted_wids: Default::default(),
                suppress_landing_focus_resync: false,
                defer_focus_border: false,
                reorder_highlight_start: None,
            });
            state.previous_focused_hwnd = Some(newcomer);
            let workspace = &mut state.workspaces.get_mut(&1).unwrap()[0];
            if !workspace.is_floating(newcomer) {
                workspace.focus_window(newcomer).unwrap();
            }
            let restores = *command == IpcCommand::MaximizeColumn && *member;
            if *command == IpcCommand::MaximizeColumn && !member {
                slot_width = column_width(&state);
            }
            if restores {
                // Learned while maximized; it must not widen the restored slot.
                state.workspaces.get_mut(&1).unwrap()[0].set_window_min_width(newcomer, 600);
            }
            assert_eq!(state.handle_command(command.clone()), IpcResponse::Ok);
            let mut expected = std::collections::HashSet::from([tiled]);
            expected.extend(member.then_some(newcomer));
            assert_eq!(members(&state), expected, "{case}");
            if restores {
                assert_eq!(column_width(&state), slot_width, "{case}");
                if !mid_transition {
                    let placed = state.last_placed_layout_rects[&newcomer];
                    assert_eq!(placed.width, slot_width, "{case}");
                }
            }
        }
    }

    // A workspace switch starts its frames without a layout apply of its own.
    state.reduce_motion = false;
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(background, Some(320))
        .unwrap();
    state.start_workspace_switch_transition(Default::default(), Default::default(), 100);
    assert!(members(&state).contains(&background));
}
