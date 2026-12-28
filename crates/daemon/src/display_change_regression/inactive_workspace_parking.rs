use super::*;
use crate::config::{OverviewRender, WindowAction, WindowRule};
use leopardwm_platform_win32::{self as platform, WindowEvent};
use std::sync::atomic::AtomicUsize;
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetUserObjectInformationW(
        object: *mut std::ffi::c_void,
        index: i32,
        info: *mut std::ffi::c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

fn assert_private_desktop() {
    let mut name = [0u16; 256];
    let mut needed = 0;
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    assert!(!desktop.is_null());
    assert_ne!(
        unsafe {
            GetUserObjectInformationW(
                desktop,
                2,
                name.as_mut_ptr().cast(),
                std::mem::size_of_val(&name) as u32,
                &mut needed,
            )
        },
        0,
        "could not verify fixture desktop"
    );
    let end = name.iter().position(|c| *c == 0).unwrap();
    let name = String::from_utf16(&name[..end]).unwrap();
    assert!(!name.is_empty() && !name.eq_ignore_ascii_case("Default"));
}

fn offscreen_non_sentinel_x(monitors: &[MonitorInfo], width: i32, offset: i32) -> i32 {
    let sentinel = platform::MOVE_OFFSCREEN_SENTINEL_COORD;
    let min_x = monitors.iter().map(|m| m.rect.x).min().unwrap_or(0);
    let candidate = min_x.saturating_sub(width).saturating_sub(offset);
    if candidate > sentinel.saturating_add(1000) {
        candidate
    } else {
        let max_right = monitors
            .iter()
            .map(|m| m.rect.x.saturating_add(m.rect.width))
            .max()
            .unwrap_or(0);
        max_right.saturating_add(offset)
    }
}

fn paused_owner(rect: Rect) -> PlacementOwner {
    let owner = PlacementOwner::spawn_with_message_mode(rect, 0, false, true);
    owner.control.pause_pump.store(true, Ordering::SeqCst);
    assert!(wait_for_fixture(
        || owner.control.pump_paused.load(Ordering::SeqCst),
        Duration::from_secs(3)
    ));
    owner
}

fn is_at_sentinel(window_id: u64) -> bool {
    platform::get_window_chrome_rect(window_id)
        .is_some_and(|rect| platform::is_move_offscreen_sentinel_rect(&rect))
}

fn workspace_target(state: &AppState, ws_idx: usize, window_id: u64) -> Rect {
    state.workspaces[&1][ws_idx]
        .compute_placements_animated(state.layout_viewport(1))
        .into_iter()
        .find(|p| p.window_id == window_id)
        .unwrap()
        .rect
}

fn mark_stale_managed_token(state: &mut AppState, window_id: u64) {
    state.injected_live_hwnds.insert(window_id);
    state.managed_lifetime_tokens.insert(window_id, 1);
    state.injected_managed_tokens.insert(window_id, 2);
}

fn setup_two_workspace_state(ws0_ids: &[u64], ws1_ids: &[u64], reduce_motion: bool) -> AppState {
    let mut state = placement_state(ws0_ids);
    state.config.overview.render = OverviewRender::Live;
    state.reduce_motion = reduce_motion;
    state.ensure_workspace_exists(1, 1);
    for &id in ws1_ids {
        state.workspaces.get_mut(&1).unwrap()[1]
            .insert_window(id, Some(320))
            .unwrap();
        state
            .injected_window_info
            .insert(id, make_test_window_info(id));
    }
    state
}

struct SharedOwnerControl {
    null_probes: AtomicUsize,
    null_delay_ms: AtomicU64,
    pause_pump: AtomicBool,
    pump_paused: AtomicBool,
}

unsafe extern "system" fn shared_owner_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NULL {
        let ptr = GetPropW(hwnd, w!("LeopardWMSharedOwnerControl")).0;
        if !ptr.is_null() {
            let control = &*(ptr as *const SharedOwnerControl);
            control.null_probes.fetch_add(1, Ordering::SeqCst);
            let delay = control.null_delay_ms.load(Ordering::SeqCst);
            if delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

struct SharedOwner {
    first_id: u64,
    second_id: u64,
    first_token: u64,
    second_token: u64,
    thread_id: u32,
    control: Arc<SharedOwnerControl>,
    join: Option<thread::JoinHandle<()>>,
}

impl SharedOwner {
    fn spawn(first: Rect, second: Rect, null_delay_ms: u64, paused: bool) -> Self {
        let control = Arc::new(SharedOwnerControl {
            null_probes: AtomicUsize::new(0),
            null_delay_ms: AtomicU64::new(null_delay_ms),
            pause_pump: AtomicBool::new(paused),
            pump_paused: AtomicBool::new(false),
        });
        let thread_control = Arc::clone(&control);
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) } as usize;
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = thread::spawn(move || unsafe {
            assert_ne!(SetThreadDesktop(desktop as *mut _), 0);
            let make = |rect: Rect| {
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("shared owner fixture"),
                    WS_POPUP,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                SetPropW(
                    hwnd,
                    w!("LeopardWMSharedOwnerControl"),
                    Some(HANDLE(Arc::as_ptr(&thread_control) as *mut _)),
                )
                .unwrap();
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, shared_owner_proc as *const () as isize);
                hwnd
            };
            let first = make(first);
            let second = make(second);
            ready_tx
                .send((
                    first.0 as usize as u64,
                    second.0 as usize as u64,
                    GetCurrentThreadId(),
                ))
                .unwrap();
            let mut message = MSG::default();
            while thread_control.pause_pump.load(Ordering::SeqCst) {
                thread_control.pump_paused.store(true, Ordering::SeqCst);
                thread::sleep(Duration::from_millis(1));
            }
            thread_control.pump_paused.store(false, Ordering::SeqCst);
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                DispatchMessageW(&message);
            }
            let _ = DestroyWindow(first);
            let _ = DestroyWindow(second);
        });
        let (first_id, second_id, thread_id) =
            ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let first_token = platform::stamp_managed_lifetime_token(first_id).unwrap();
        let second_token = platform::stamp_managed_lifetime_token(second_id).unwrap();
        if paused {
            assert!(wait_for_fixture(
                || control.pump_paused.load(Ordering::SeqCst),
                Duration::from_secs(3)
            ));
        }
        Self {
            first_id,
            second_id,
            first_token,
            second_token,
            thread_id,
            control,
            join: Some(join),
        }
    }

    fn resume(&self) {
        self.control.pause_pump.store(false, Ordering::SeqCst);
    }
}

impl Drop for SharedOwner {
    fn drop(&mut self) {
        self.resume();
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}

// Behavior: a reduced-motion workspace switch in Live overview mode returns
// promptly when an outgoing owner is hung, leaves placement-parked cloak state
// unset, parks responsive peers immediately, keeps subsequent IPC commands
// responsive, and parks the hung window once it wakes.
// Regression: fails on base because park_workspace_window waits in
// move_window_offscreen (and skips parking under cfg(test)).
#[test]
fn reduced_motion_switch_hung_owner_defers_parks_peers_and_keeps_commands_responsive() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_parking::reduced_motion_switch_hung_owner_defers_parks_peers_and_keeps_commands_responsive") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let responsive = PlacementOwner::spawn_at(Rect::new(220, 48, 160, 120));
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    responsive.resume();
    entering.resume();

    let mut state = setup_two_workspace_state(
        &[hung.window_id, responsive.window_id],
        &[entering.window_id],
        true,
    );
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung owner was released before reduced-motion switch returned"
    );
    assert!(!platform::is_placement_parked(hung.window_id));
    assert!(!platform::is_placement_parked(responsive.window_id));
    assert!(
        wait_for_fixture(
            || fixture_is_at_sentinel(&responsive),
            Duration::from_secs(3)
        ),
        "responsive peer was not parked during reduced-motion switch"
    );
    assert!(matches!(
        state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original),
        "hung owner moved before waking"
    );

    hung.control.release();
    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                fixture_is_at_sentinel(&hung)
            },
            Duration::from_secs(3),
        ),
        "hung owner did not park at sentinel after waking"
    );
}

// Behavior: an animated workspace switch in Live overview mode does not block
// when a scrolled-out outgoing window is hung; the transition starts, the
// scrolled-out responsive peer parks immediately, IPC stays responsive, and
// the hung window parks after waking.
// Regression: fails on base because scrolled-out outgoing windows are parked
// synchronously before the slide starts (and skipped under cfg(test)).
#[test]
fn animated_switch_scrolled_out_hung_owner_defers_and_starts_slide() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_parking::animated_switch_scrolled_out_hung_owner_defers_and_starts_slide") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let responsive = PlacementOwner::spawn_at(Rect::new(220, 48, 160, 120));
    let visible = PlacementOwner::spawn_at(Rect::new(390, 48, 160, 120));
    let entering = PlacementOwner::spawn_at(Rect::new(560, 48, 160, 120));
    responsive.resume();
    visible.resume();
    entering.resume();

    let mut state = setup_two_workspace_state(
        &[hung.window_id, responsive.window_id, visible.window_id],
        &[entering.window_id],
        false,
    );
    let viewport_width = state.layout_viewport(1).width;
    let ws0 = &mut state.workspaces.get_mut(&1).unwrap()[0];
    for id in [hung.window_id, responsive.window_id, visible.window_id] {
        let (_, col, _) = ws0.find_window_location_rc(id).unwrap();
        ws0.set_column_width(col, viewport_width).unwrap();
    }
    ws0.focus_window(visible.window_id).unwrap();
    ws0.ensure_focused_visible(viewport_width);
    let placements = state.workspace_placements(1, 0);
    for id in [hung.window_id, responsive.window_id] {
        let vis = placements
            .iter()
            .find(|p| p.window_id == id)
            .unwrap()
            .visibility;
        assert_ne!(
            vis,
            Visibility::Visible,
            "fixture window must be scrolled out"
        );
    }

    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung owner was released before animated switch returned"
    );
    assert!(
        state.layout_transition.is_some(),
        "workspace slide did not start"
    );
    assert!(!platform::is_placement_parked(hung.window_id));
    assert!(!platform::is_placement_parked(responsive.window_id));
    assert!(
        wait_for_fixture(
            || fixture_is_at_sentinel(&responsive),
            Duration::from_secs(3)
        ),
        "scrolled-out responsive peer was not parked"
    );
    assert!(matches!(
        state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );

    hung.control.release();
    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                fixture_is_at_sentinel(&hung)
            },
            Duration::from_secs(3),
        ),
        "scrolled-out hung owner did not park after waking"
    );
}

// Behavior: the focus-follow switch route (event_handler.rs) probes each GUI
// owner thread at most once across both interrupted transition exits and
// leaving windows, parks slow-responsive owners synchronously without using
// the mover, and defers hung owners without blocking.
// Regression: fails on base because follow_workspace_without_stealing_focus
// calls blocking move_window_offscreen per window (and skips under cfg(test)).
#[test]
fn follow_workspace_switch_interrupted_and_leaving_probes_once() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_parking::follow_workspace_switch_interrupted_and_leaving_probes_once") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let monitors = platform::enumerate_monitors().unwrap();
    let exit_x = offscreen_non_sentinel_x(&monitors, 160, 1000);
    let slow = SharedOwner::spawn(
        Rect::new(48, 48, 160, 120),
        Rect::new(220, 48, 160, 120),
        20,
        false,
    );
    let hung = SharedOwner::spawn(
        Rect::new(48, 220, 160, 120),
        Rect::new(220, 220, 160, 120),
        0,
        true,
    );
    let entering_slow = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    let entering_hung = PlacementOwner::spawn_at(Rect::new(400, 220, 160, 120));
    entering_slow.resume();
    entering_hung.resume();

    let mut slow_state =
        setup_two_workspace_state(&[slow.second_id], &[entering_slow.window_id], true);
    slow_state.ensure_workspace_exists(1, 2);
    slow_state.workspaces.get_mut(&1).unwrap()[2]
        .insert_window(slow.first_id, Some(320))
        .unwrap();
    slow_state
        .injected_window_info
        .insert(slow.first_id, make_test_window_info(slow.first_id));
    slow_state
        .managed_lifetime_tokens
        .insert(slow.first_id, slow.first_token);
    slow_state
        .managed_lifetime_tokens
        .insert(slow.second_id, slow.second_token);
    let mut exits = HashMap::new();
    exits.insert(slow.first_id, Rect::new(exit_x, 48, 160, 120));
    slow_state.reduce_motion = false;
    slow_state.start_workspace_switch_transition(HashMap::new(), exits, 100);
    slow_state.reduce_motion = true;
    slow_state.handle_window_event(WindowEvent::Focused(entering_slow.window_id, 10));

    assert_eq!(
        slow.control.null_probes.load(Ordering::SeqCst),
        1,
        "slow owner shared across interrupted exit and leaving set must be probed once"
    );
    for id in [slow.first_id, slow.second_id] {
        assert!(!platform::is_placement_parked(id));
        assert!(!platform::pending_async_position(id));
        assert!(
            is_at_sentinel(id),
            "slow responsive owner must park synchronously"
        );
    }

    let mut hung_state =
        setup_two_workspace_state(&[hung.second_id], &[entering_hung.window_id], true);
    hung_state.ensure_workspace_exists(1, 2);
    hung_state.workspaces.get_mut(&1).unwrap()[2]
        .insert_window(hung.first_id, Some(320))
        .unwrap();
    hung_state
        .injected_window_info
        .insert(hung.first_id, make_test_window_info(hung.first_id));
    hung_state
        .managed_lifetime_tokens
        .insert(hung.first_id, hung.first_token);
    hung_state
        .managed_lifetime_tokens
        .insert(hung.second_id, hung.second_token);
    let mut exits = HashMap::new();
    exits.insert(hung.first_id, Rect::new(exit_x, 220, 160, 120));
    hung_state.reduce_motion = false;
    hung_state.start_workspace_switch_transition(HashMap::new(), exits, 100);
    hung_state.reduce_motion = true;
    hung_state.handle_window_event(WindowEvent::Focused(entering_hung.window_id, 20));
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung owner was released before focus-follow switch returned"
    );
    assert!(matches!(
        hung_state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));

    hung.resume();
    for id in [hung.first_id, hung.second_id] {
        assert!(
            wait_for_fixture(
                || {
                    let _ = drive_periodic_checks(&mut hung_state);
                    is_at_sentinel(id)
                },
                Duration::from_secs(3),
            ),
            "hung window did not park after waking"
        );
    }
}

// Behavior: switching away from a hung window (reduced-motion, Live mode) and
// returning before it wakes lands the window at its workspace target instead
// of leaving it stranded at the sentinel, with placement-parked state unset.
// Regression: fails if the deferred sentinel move outlives or overrides the
// return layout target.
#[test]
fn inactive_switch_return_before_wake_lands_at_visible_target() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_parking::inactive_switch_return_before_wake_lands_at_visible_target") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    let mut state = setup_two_workspace_state(&[hung.window_id], &[entering.window_id], true);
    let target = workspace_target(&state, 0, hung.window_id);
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    assert!(!platform::is_placement_parked(hung.window_id));
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 1 }),
        IpcResponse::Ok
    ));
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung owner was released before switch away and return finished"
    );
    assert!(!platform::is_placement_parked(hung.window_id));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );

    hung.control.release();
    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                !platform::pending_async_position(hung.window_id)
                    && platform::get_window_chrome_rect(hung.window_id) == Some(target)
            },
            Duration::from_secs(3)
        ),
        "returned hung owner did not land at workspace target {target:?}"
    );
}

// Behavior: switching away skips invalid handle 0 and a live window whose
// recorded managed_lifetime_token no longer matches, without marking or moving
// them, while still parking live peers.
// Regression: fails if identity checks are omitted when parking inactive
// workspace windows.
#[test]
fn inactive_switch_skips_invalid_and_replaced_managed_handles() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_parking::inactive_switch_skips_invalid_and_replaced_managed_handles") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let stale_rect = Rect::new(48, 48, 160, 120);
    let stale = PlacementOwner::spawn_at(stale_rect);
    let responsive = PlacementOwner::spawn_at(Rect::new(220, 48, 160, 120));
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    stale.resume();
    responsive.resume();
    entering.resume();

    let mut state = setup_two_workspace_state(
        &[0, stale.window_id, responsive.window_id],
        &[entering.window_id],
        true,
    );
    mark_stale_managed_token(&mut state, stale.window_id);
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    assert!(!platform::is_placement_parked(0));
    assert!(!platform::is_placement_parked(stale.window_id));
    assert_eq!(
        platform::get_window_chrome_rect(stale.window_id),
        Some(stale_rect),
        "replaced managed handle must not be moved"
    );
    assert!(
        wait_for_fixture(
            || fixture_is_at_sentinel(&responsive),
            Duration::from_secs(3)
        ),
        "responsive peer was not parked"
    );
}

// Behavior: moving a hung window to an inactive workspace, exiting application
// fullscreen on an inactive workspace, and admitting a hung window onto an
// inactive workspace all return promptly, keep IPC responsive, preserve
// placement-parked state as unset, and park at the sentinel after wake.
// Regression: fails on base because those three sites call blocking
// move_window_offscreen (and skip parking under cfg(test)).
#[test]
fn inactive_move_to_workspace_admission_and_fullscreen_exit_defer_hung_owner() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_parking::inactive_move_to_workspace_admission_and_fullscreen_exit_defer_hung_owner") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let moved_hung = paused_owner(original);
    let fs_hung = paused_owner(Rect::new(220, 48, 160, 120));
    let admitted_hung = paused_owner(Rect::new(390, 48, 160, 120));

    let mut state = setup_two_workspace_state(&[moved_hung.window_id], &[fs_hung.window_id], true);
    state.application_fullscreen.insert(
        fs_hung.window_id,
        crate::state::ApplicationFullscreenState {
            monitor_id: 1,
            rect: Rect::new(0, 0, 1920, 1080),
        },
    );
    let mut bg_info = make_test_window_info(admitted_hung.window_id);
    bg_info.class_name = "InactiveBgFixture".to_string();
    state
        .injected_window_info
        .insert(admitted_hung.window_id, bg_info);
    state.injected_live_hwnds.insert(admitted_hung.window_id);
    // In cfg(test), record_managed_lifetime stamps a synthetic token instead of
    // overwriting the real Win32 property. Stamp the fixture HWND and align
    // next_injected_lifetime_token so the real identity check matches.
    state.next_injected_lifetime_token =
        platform::stamp_managed_lifetime_token(admitted_hung.window_id).unwrap();
    state.config.window_rules = vec![WindowRule {
        match_class: Some("^InactiveBgFixture$".to_string()),
        action: WindowAction::Tile,
        open_on_workspace: Some(2),
        switch_to_workspace: Some(false),
        ..Default::default()
    }];
    state.compiled_rules = state.config.compile_window_rules();

    assert!(matches!(
        state.move_window_to_workspace(1, 0, moved_hung.window_id, 2, false),
        IpcResponse::Ok
    ));
    state.handle_window_event(WindowEvent::MovedOrResized(fs_hung.window_id));
    let admit = state.try_admit_window_at_with_native_ops(
        admitted_hung.window_id,
        crate::event_handler::AdmissionKind::Automatic,
        None,
        |_| false,
        |_| Ok(false),
    );
    assert_eq!(admit, crate::event_handler::AdmitOutcome::Admitted);
    for (name, owner) in [
        ("moved", &moved_hung),
        ("fullscreen_exit", &fs_hung),
        ("admitted", &admitted_hung),
    ] {
        assert!(
            owner.control.pump_paused.load(Ordering::SeqCst),
            "{name} hung owner was released before inactive park path returned"
        );
    }
    assert!(matches!(
        state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));
    for id in [
        moved_hung.window_id,
        fs_hung.window_id,
        admitted_hung.window_id,
    ] {
        assert!(!platform::is_placement_parked(id));
    }

    moved_hung.control.release();
    fs_hung.control.release();
    admitted_hung.control.release();
    for (name, owner) in [
        ("moved", &moved_hung),
        ("fullscreen_exit", &fs_hung),
        ("admitted", &admitted_hung),
    ] {
        assert!(
            wait_for_fixture(
                || {
                    let _ = drive_periodic_checks(&mut state);
                    fixture_is_at_sentinel(owner)
                },
                Duration::from_secs(3),
            ),
            "{name} hung window did not park at sentinel after waking"
        );
    }
}

// Behavior: in Snapshot overview mode, SwitchWorkspace keeps using the queued
// async offscreen path (leaving an unmarked hung owner unmarked while recording
// a pending async position) and parks responsive peers.
// Regression: fails if Snapshot mode switches away from queue_window_offscreen.
#[test]
fn snapshot_mode_switch_preserves_queue_offscreen_behavior() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_parking::snapshot_mode_switch_preserves_queue_offscreen_behavior") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let hung = paused_owner(Rect::new(48, 48, 160, 120));
    let responsive = PlacementOwner::spawn_at(Rect::new(220, 48, 160, 120));
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    responsive.resume();
    entering.resume();

    let mut state = setup_two_workspace_state(
        &[hung.window_id, responsive.window_id],
        &[entering.window_id],
        true,
    );
    state.config.overview.render = OverviewRender::Snapshot;
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung owner was released before snapshot-mode switch returned"
    );
    assert!(platform::pending_async_position(hung.window_id));
    assert!(
        wait_for_fixture(
            || fixture_is_at_sentinel(&responsive),
            Duration::from_secs(3)
        ),
        "snapshot mode responsive peer was not parked"
    );

    hung.control.release();
    hung.resume();
    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                fixture_is_at_sentinel(&hung)
            },
            Duration::from_secs(3),
        ),
        "snapshot mode hung owner did not drain to sentinel after waking"
    );
}
