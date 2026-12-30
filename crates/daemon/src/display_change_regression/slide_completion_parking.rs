use super::*;
use leopardwm_platform_win32 as platform;
use std::sync::atomic::AtomicUsize;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, PostThreadMessageW, SetWindowPos, ShowWindow, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOSIZE, SWP_NOZORDER, SW_MINIMIZE, WM_NULL,
};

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

fn mark_stale_managed_token(state: &mut AppState, window_id: u64) {
    state.injected_live_hwnds.insert(window_id);
    state.managed_lifetime_tokens.insert(window_id, 1);
    state.injected_managed_tokens.insert(window_id, 2);
}

fn slide_to_peer(outgoing_ids: &[u64], entering: &PlacementOwner) -> AppState {
    let mut state = placement_state(outgoing_ids);
    state.ensure_workspace_exists(1, 1);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(entering.window_id, Some(320))
        .unwrap();
    state.injected_window_info.insert(
        entering.window_id,
        make_test_window_info(entering.window_id),
    );
    state.config.behavior.taskbar_buttons = crate::config::TaskbarButtons::HideInactiveWorkspaces;
    state.reduce_motion = false;
    let start = state.snapshot_layout();
    let exit_x = offscreen_non_sentinel_x(&platform::enumerate_monitors().unwrap(), 160, 1000);
    let exits = outgoing_ids
        .iter()
        .map(|&id| (id, Rect::new(exit_x, 48, 160, 120)))
        .collect();
    state.start_workspace_switch_transition(start, exits, 100);
    state.active_workspace.insert(1, 1);
    state.tick_animations(100);
    assert!(state.layout_transition.is_none());
    state
}

fn workspace_target(state: &AppState, window_id: u64) -> Rect {
    state.workspaces[&1][0]
        .compute_placements_animated(state.layout_viewport(1))
        .into_iter()
        .find(|p| p.window_id == window_id)
        .unwrap()
        .rect
}

fn return_to_workspace_zero(state: &mut AppState) {
    state.take_recorded_taskbar_commands();
    state.active_workspace.insert(1, 0);
    state.sync_taskbar_buttons();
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

fn run_orderly_quit_recovery(state: AppState) {
    let cancelled = Arc::clone(&state.apply_worker_cancelled);
    let (event_tx, event_rx) = tokio::sync::mpsc::channel(16);
    let worker =
        crate::animation_worker::AnimationWorkerHandle::spawn(event_tx, cancelled).unwrap();
    #[allow(clippy::arc_with_non_send_sync)]
    let state = Arc::new(tokio::sync::Mutex::new(state));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(crate::stop_animation_worker_and_run_recovery(
        worker, &state, event_rx,
    ));
}

struct GroupedOwnerControl {
    null_probes: AtomicUsize,
    null_delay_ms: AtomicU64,
    pause_pump: AtomicBool,
    pump_paused: AtomicBool,
}

unsafe extern "system" fn grouped_owner_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NULL {
        let ptr = GetPropW(hwnd, w!("LeopardWMGroupedControl")).0;
        if !ptr.is_null() {
            let control = &*(ptr as *const GroupedOwnerControl);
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

struct GroupedOwner {
    first_id: u64,
    second_id: u64,
    thread_id: u32,
    control: Arc<GroupedOwnerControl>,
    join: Option<thread::JoinHandle<()>>,
}

impl GroupedOwner {
    fn spawn(first: Rect, second: Rect, null_delay_ms: u64, paused: bool) -> Self {
        let control = Arc::new(GroupedOwnerControl {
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
                    w!("grouped owner fixture"),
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
                    w!("LeopardWMGroupedControl"),
                    Some(HANDLE(Arc::as_ptr(&thread_control) as *mut _)),
                )
                .unwrap();
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, grouped_owner_proc as *const () as isize);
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
        platform::stamp_managed_lifetime_token(first_id).unwrap();
        platform::stamp_managed_lifetime_token(second_id).unwrap();
        if paused {
            assert!(wait_for_fixture(
                || control.pump_paused.load(Ordering::SeqCst),
                Duration::from_secs(3)
            ));
        }
        Self {
            first_id,
            second_id,
            thread_id,
            control,
            join: Some(join),
        }
    }

    fn resume(&self) {
        self.control.pause_pump.store(false, Ordering::SeqCst);
    }
}

impl Drop for GroupedOwner {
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

// Defect regression: fails on base because normal slide completion parks hung
// outgoing owners synchronously, blocking peers and subsequent commands.
#[test]
fn slide_completion_hung_owner_does_not_delay_peers_or_commands() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::slide_completion_hung_owner_does_not_delay_peers_or_commands") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let responsive = PlacementOwner::spawn_at(Rect::new(220, 48, 160, 120));
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    responsive.resume();
    entering.resume();

    let mut state = slide_to_peer(&[hung.window_id, responsive.window_id], &entering);
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung owner was released before slide completion returned"
    );
    let commands = state.take_recorded_taskbar_commands();
    assert!(commands.contains(&(hung.window_id, false)));
    assert!(commands.contains(&(responsive.window_id, false)));
    assert!(commands.contains(&(entering.window_id, true)));
    assert!(platform::is_placement_parked(hung.window_id));
    assert!(platform::is_placement_parked(responsive.window_id));
    assert!(
        wait_for_fixture(
            || fixture_is_at_sentinel(&responsive),
            Duration::from_secs(3)
        ),
        "responsive peer was not parked while another owner was hung"
    );
    let target = state.workspaces[&1][1]
        .compute_placements_animated(state.layout_viewport(1))
        .into_iter()
        .find(|p| p.window_id == entering.window_id)
        .unwrap()
        .rect;
    state.apply_layout().unwrap();
    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(entering.window_id) == Some(target),
            Duration::from_secs(3)
        ),
        "entering peer did not land while another owner was hung"
    );
    assert!(matches!(
        state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original),
        "hung owner should not have moved before waking"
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

// Regression: fails without registering slide-completion mover parks for the
// periodic inactive-workspace recheck.
#[test]
fn slide_completion_hung_park_past_expiry_lands_offscreen_after_wake() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::slide_completion_hung_park_past_expiry_lands_offscreen_after_wake") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    let mut state = slide_to_peer(&[hung.window_id], &entering);
    let held_since = Instant::now();
    assert!(hung.control.pump_paused.load(Ordering::SeqCst));
    assert!(platform::is_placement_parked(hung.window_id));

    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung.window_id)
                && held_since.elapsed() > Duration::from_secs(2),
            Duration::from_secs(4)
        ),
        "mover correction never expired while the outgoing owner stayed hung"
    );
    assert!(hung.control.pump_paused.load(Ordering::SeqCst));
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
        "hung owner did not park at sentinel after >2s hold, wake, and periodic checks"
    );
    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                !platform::pending_async_position(hung.window_id)
                    && !state
                        .pending_inactive_workspace_parks
                        .contains(&hung.window_id)
            },
            Duration::from_secs(3),
        ),
        "pending_inactive_workspace_parks did not clear after sentinel landing"
    );
}

// Baseline control + grouped-owner probe-once check: responsive and slow
// (within the 50 ms budget) owners park synchronously without being redirected
// to the mover, and two outgoing windows on one GUI thread share one probe.
#[test]
fn slide_completion_grouped_owner_probes_once_and_handles_hung_and_slow() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::slide_completion_grouped_owner_probes_once_and_handles_hung_and_slow") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let slow = GroupedOwner::spawn(
        Rect::new(48, 48, 160, 120),
        Rect::new(220, 48, 160, 120),
        1,
        false,
    );
    let hung = GroupedOwner::spawn(
        Rect::new(48, 200, 160, 120),
        Rect::new(220, 200, 160, 120),
        0,
        true,
    );
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    // Check slow grouped owner first so a single-probe failure surfaces cleanly
    // before exercising a hung grouped owner.
    let _slow_state = slide_to_peer(&[slow.first_id, slow.second_id], &entering);
    assert_eq!(
        slow.control.null_probes.load(Ordering::SeqCst),
        1,
        "grouped slow owner should be probed exactly once per batch"
    );
    for id in [slow.first_id, slow.second_id] {
        assert!(platform::is_placement_parked(id));
        assert!(!platform::pending_async_position(id));
        let rect = platform::get_window_chrome_rect(id).unwrap();
        assert!(
            platform::is_move_offscreen_sentinel_rect(&rect),
            "slow responsive owner should park synchronously: {rect:?}"
        );
    }

    let mut hung_state = slide_to_peer(&[hung.first_id, hung.second_id], &entering);
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "grouped hung owner was released before slide completion returned"
    );
    for id in [hung.first_id, hung.second_id] {
        assert!(platform::is_placement_parked(id));
    }
    hung.resume();
    for id in [hung.first_id, hung.second_id] {
        assert!(
            wait_for_fixture(
                || {
                    let _ = drive_periodic_checks(&mut hung_state);
                    platform::get_window_chrome_rect(id)
                        .is_some_and(|r| platform::is_move_offscreen_sentinel_rect(&r))
                },
                Duration::from_secs(3)
            ),
            "grouped hung window did not park after waking"
        );
    }
}

// Defect regression: fails on base because a hung outgoing owner blocks slide
// completion before the user can switch back and recover it on wake.
#[test]
fn slide_completion_hung_return_before_wake_lands_at_workspace_target() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::slide_completion_hung_return_before_wake_lands_at_workspace_target") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    let mut state = slide_to_peer(&[hung.window_id], &entering);
    assert!(platform::is_placement_parked(hung.window_id));
    return_to_workspace_zero(&mut state);
    let target = workspace_target(&state, hung.window_id);

    state.apply_layout().unwrap();
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung owner was released before slide completion and return returned"
    );
    assert!(hung.control.pump_paused.load(Ordering::SeqCst));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );
    assert!(!platform::is_placement_parked(hung.window_id));
    assert!(matches!(
        state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));

    hung.control.release();
    assert!(wait_for_fixture(
        || {
            let _ = drive_periodic_checks(&mut state);
            !platform::pending_async_position(hung.window_id)
                && platform::get_window_chrome_rect(hung.window_id) == Some(target)
        },
        Duration::from_secs(3)
    ));
    assert!(!platform::is_placement_parked(hung.window_id));
}

// Defect regression: fails on base because a hung outgoing owner blocks slide
// completion; after the mover's 2 s correction expires while the owner is still
// paused, the daemon's periodic deferred-landing replay re-queues and lands it.
#[test]
fn slide_completion_hung_return_past_expiry_replays_via_periodic_check() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::slide_completion_hung_return_past_expiry_replays_via_periodic_check") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    let mut state = slide_to_peer(&[hung.window_id], &entering);
    assert!(platform::is_placement_parked(hung.window_id));
    return_to_workspace_zero(&mut state);
    let target = workspace_target(&state, hung.window_id);
    let apply_started = Instant::now();
    state.apply_layout().unwrap();
    assert!(!platform::is_placement_parked(hung.window_id));
    assert!(
        state.deferred_physical_landings.contains(&hung.window_id),
        "return to a hung owner must remain tracked for periodic replay"
    );

    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung.window_id),
            Duration::from_secs(4)
        ),
        "mover correction never expired while the owner stayed paused"
    );
    assert!(
        apply_started.elapsed() >= Duration::from_millis(1800),
        "correction cleared too early: {:?}",
        apply_started.elapsed()
    );
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );
    assert!(state.deferred_physical_landings.contains(&hung.window_id));

    hung.control.release();
    hung.resume();
    assert!(state.recheck_deferred_window_moves());
    assert!(wait_for_fixture(
        || !platform::pending_async_position(hung.window_id)
            && platform::get_window_chrome_rect(hung.window_id) == Some(target),
        Duration::from_secs(3)
    ));
    assert!(!platform::is_placement_parked(hung.window_id));
    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                !state.deferred_physical_landings.contains(&hung.window_id)
                    && !state
                        .pending_inactive_workspace_parks
                        .contains(&hung.window_id)
            },
            Duration::from_secs(2)
        ),
        "deferred physical landing did not clear after periodic replay"
    );
}

// Regression: fails if an expired slide park is not re-sealed, not cancelled
// on return, or overrides the return layout target.
#[test]
fn slide_completion_hung_park_past_expiry_then_return_before_wake_lands_visible() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::slide_completion_hung_park_past_expiry_then_return_before_wake_lands_visible") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    let mut state = slide_to_peer(&[hung.window_id], &entering);
    let held_since = Instant::now();
    assert!(platform::is_placement_parked(hung.window_id));
    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung.window_id)
                && held_since.elapsed() > Duration::from_secs(2),
            Duration::from_secs(4)
        ),
        "mover correction never expired while outgoing owner stayed hung"
    );
    assert!(
        drive_periodic_checks(&mut state).3,
        "expired slide park was not re-sealed before return"
    );
    assert!(platform::pending_async_position(hung.window_id));

    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 1 }),
        IpcResponse::Ok
    ));
    assert!(hung.control.pump_paused.load(Ordering::SeqCst));
    assert!(!state
        .pending_inactive_workspace_parks
        .contains(&hung.window_id));
    while state.layout_transition.is_some() {
        let remaining = state
            .layout_transition
            .as_ref()
            .map(|t| t.duration_ms.saturating_sub(t.elapsed_ms))
            .unwrap_or(0);
        state.tick_animations(remaining.max(1));
    }
    let target = workspace_target(&state, hung.window_id);
    state.apply_layout().unwrap();
    assert!(!platform::is_placement_parked(hung.window_id));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );

    hung.control.release();
    hung.resume();
    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                !platform::pending_async_position(hung.window_id)
                    && platform::get_window_chrome_rect(hung.window_id) == Some(target)
                    && !state.deferred_physical_landings.contains(&hung.window_id)
            },
            Duration::from_secs(3)
        ),
        "returned hung owner did not land visibly at {target:?} after wake"
    );
    assert!(!platform::is_placement_parked(hung.window_id));
}

// Identity exclusion control: invalid window id 0 and a still-owned live
// window whose recorded managed lifetime token changed are skipped without
// marking or parking, while live peers still park.
#[test]
fn slide_completion_skips_invalid_and_replaced_managed_handles() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::slide_completion_skips_invalid_and_replaced_managed_handles") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let stale_rect = Rect::new(48, 48, 160, 120);
    let stale = PlacementOwner::spawn_at(stale_rect);
    let responsive = PlacementOwner::spawn_at(Rect::new(220, 48, 160, 120));
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    stale.resume();
    responsive.resume();
    entering.resume();

    let mut state = placement_state(&[0, stale.window_id, responsive.window_id]);
    state.ensure_workspace_exists(1, 1);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(entering.window_id, Some(320))
        .unwrap();
    state.injected_window_info.insert(
        entering.window_id,
        make_test_window_info(entering.window_id),
    );
    mark_stale_managed_token(&mut state, stale.window_id);
    state.reduce_motion = false;
    let start = state.snapshot_layout();
    let exit_x = offscreen_non_sentinel_x(&platform::enumerate_monitors().unwrap(), 160, 1000);
    let exits = [0, stale.window_id, responsive.window_id]
        .into_iter()
        .map(|id| (id, Rect::new(exit_x, 48, 160, 120)))
        .collect();
    state.start_workspace_switch_transition(start, exits, 100);
    state.active_workspace.insert(1, 1);
    state.tick_animations(100);

    assert!(!platform::is_placement_parked(0));
    assert!(!platform::is_placement_parked(stale.window_id));
    assert_eq!(
        platform::get_window_chrome_rect(stale.window_id),
        Some(stale_rect),
        "already-replaced managed handle should not be parked"
    );
    assert!(platform::is_placement_parked(responsive.window_id));
    assert!(wait_for_fixture(
        || fixture_is_at_sentinel(&responsive),
        Duration::from_secs(3)
    ));
}

// Defect regression: fails on base because orderly quit only restores sentinel
// positions, leaving non-sentinel off-screen managed windows stranded.
#[test]
fn orderly_quit_restores_non_sentinel_hung_managed_window_after_queued_move() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::orderly_quit_restores_non_sentinel_hung_managed_window_after_queued_move") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let monitors = platform::enumerate_monitors().unwrap();
    let primary = monitors.iter().find(|m| m.is_primary).unwrap();
    let expected = (primary.work_area.x, primary.work_area.y);
    let offscreen_x = offscreen_non_sentinel_x(&monitors, 160, 1000);
    let queued_x = offscreen_non_sentinel_x(&monitors, 160, 1200);

    let non_sentinel_hung =
        paused_owner(Rect::new(offscreen_x, primary.work_area.y + 48, 160, 120));
    let responsive_non_sentinel =
        PlacementOwner::spawn_at(Rect::new(queued_x, primary.work_area.y + 48, 160, 120));
    responsive_non_sentinel.resume();

    // Queue an earlier non-sentinel off-screen move before orderly quit runs.
    unsafe {
        SetWindowPos(
            HWND(non_sentinel_hung.window_id as usize as *mut _),
            None,
            queued_x,
            primary.work_area.y + 48,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        )
        .unwrap();
    }

    let state = placement_state(&[
        non_sentinel_hung.window_id,
        responsive_non_sentinel.window_id,
    ]);
    run_orderly_quit_recovery(state);
    assert!(
        non_sentinel_hung.control.pump_paused.load(Ordering::SeqCst),
        "hung non-sentinel owner was released before orderly quit returned"
    );

    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(responsive_non_sentinel.window_id)
                .is_some_and(|r| (r.x, r.y) == expected),
            Duration::from_secs(3)
        ),
        "responsive non-sentinel managed window was not restored on-screen"
    );

    non_sentinel_hung.control.release();
    non_sentinel_hung.resume();
    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(non_sentinel_hung.window_id)
                .is_some_and(|r| (r.x, r.y) == expected),
            Duration::from_secs(3)
        ),
        "hung non-sentinel managed window did not end on-screen after wake: {:?}",
        platform::get_window_chrome_rect(non_sentinel_hung.window_id)
    );
    non_sentinel_hung.drain_posted_moves();
    let moves = non_sentinel_hung.control.moves.lock().unwrap().clone();
    let queued_idx = moves
        .iter()
        .position(|&pos| pos == (queued_x, primary.work_area.y + 48));
    let restore_idx = moves.iter().rposition(|&pos| pos == expected);
    assert!(
        queued_idx.is_some() && restore_idx.is_some() && queued_idx < restore_idx,
        "earlier queued move was not ordered before orderly-quit restore: {moves:?}"
    );
}

// Defect regression: fails on base because orderly quit runs synchronous
// sentinel restoration on an unmarked hung managed window.
#[test]
fn orderly_quit_restores_hung_sentinel_managed_window_without_blocking() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::orderly_quit_restores_hung_sentinel_managed_window_without_blocking") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let primary = platform::get_primary_monitor().unwrap();
    let expected = (primary.work_area.x, primary.work_area.y);
    let sentinel_coord = platform::MOVE_OFFSCREEN_SENTINEL_COORD;

    let sentinel_hung = paused_owner(Rect::new(sentinel_coord, sentinel_coord, 160, 120));
    let state = placement_state(&[sentinel_hung.window_id]);
    run_orderly_quit_recovery(state);
    assert!(
        sentinel_hung.control.pump_paused.load(Ordering::SeqCst),
        "hung sentinel owner was released before orderly quit returned"
    );

    sentinel_hung.control.release();
    sentinel_hung.resume();
    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(sentinel_hung.window_id)
                .is_some_and(|r| (r.x, r.y) == expected),
            Duration::from_secs(3)
        ),
        "hung sentinel managed window did not end on-screen after wake"
    );
}

// Defect regression: fails on base because a visible managed window with a
// pending off-screen move is stranded off-screen on wake instead of preserving
// its visible rect, and verifies minimized/partial/unmanaged/stale-token
// exclusions and just-awake sentinel restoration.
#[test]
fn orderly_quit_preserves_visible_with_pending_offscreen_and_respects_exclusions() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::orderly_quit_preserves_visible_with_pending_offscreen_and_respects_exclusions") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let monitors = platform::enumerate_monitors().unwrap();
    let primary = monitors.iter().find(|m| m.is_primary).unwrap();
    let work_area = primary.work_area;
    let sentinel_coord = platform::MOVE_OFFSCREEN_SENTINEL_COORD;
    let offscreen_x = offscreen_non_sentinel_x(&monitors, 160, 1000);

    let visible_rect = Rect::new(work_area.x + 120, work_area.y + 90, 160, 120);
    let partial_rect = Rect::new(primary.rect.x - 80, primary.rect.y + 80, 160, 120);
    let unmanaged_rect = Rect::new(offscreen_x, work_area.y + 220, 160, 120);
    let stale_sentinel_rect = Rect::new(sentinel_coord, sentinel_coord, 160, 120);

    let visible_pending = paused_owner(visible_rect);
    let minimized =
        PlacementOwner::spawn_at(Rect::new(work_area.x + 200, work_area.y + 90, 160, 120));
    let partial = PlacementOwner::spawn_at(partial_rect);
    let unmanaged_non_sentinel = PlacementOwner::spawn_at(unmanaged_rect);
    let just_awake = PlacementOwner::spawn_at(Rect::new(sentinel_coord, sentinel_coord, 160, 120));
    // Still-owned sentinel window whose recorded managed lifetime token no
    // longer matches: must not be restored as managed or through unmanaged discovery.
    let stale_managed = PlacementOwner::spawn_at(stale_sentinel_rect);

    minimized.resume();
    partial.resume();
    unmanaged_non_sentinel.resume();
    just_awake.resume();
    stale_managed.resume();
    unsafe {
        let _ = ShowWindow(HWND(minimized.window_id as usize as *mut _), SW_MINIMIZE);
    }
    assert!(wait_for_fixture(
        || unsafe { IsIconic(HWND(minimized.window_id as usize as *mut _)).as_bool() },
        Duration::from_secs(3)
    ));

    // Queue a non-sentinel off-screen animation move while the owner is paused.
    let config = platform::PlatformConfig {
        monitor_rects: monitors.iter().map(|m| m.rect).collect(),
        ..Default::default()
    };
    let mut cache = platform::PlacementCache::new();
    let offscreen_move = WindowPlacement {
        window_id: visible_pending.window_id,
        rect: Rect::new(
            offscreen_x,
            visible_rect.y,
            visible_rect.width,
            visible_rect.height,
        ),
        visibility: Visibility::OffScreenLeft,
        column_index: 0,
        row_index: 0,
    };
    platform::apply_animation_placements(&[offscreen_move], &config, &mut cache, &HashSet::new())
        .unwrap();

    let mut state = placement_state(&[
        visible_pending.window_id,
        minimized.window_id,
        partial.window_id,
        just_awake.window_id,
        stale_managed.window_id,
    ]);
    mark_stale_managed_token(&mut state, stale_managed.window_id);
    run_orderly_quit_recovery(state);
    assert!(
        visible_pending.control.pump_paused.load(Ordering::SeqCst),
        "hung visible owner was released before orderly quit returned"
    );

    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(just_awake.window_id)
                .is_some_and(|r| (r.x, r.y) == (work_area.x, work_area.y)),
            Duration::from_secs(3)
        ),
        "responsive sentinel managed window was not restored"
    );

    visible_pending.control.release();
    visible_pending.resume();
    assert!(
        wait_for_fixture(
            || {
                let moves = visible_pending.control.moves.lock().unwrap();
                moves.len() >= 2
            },
            Duration::from_secs(3)
        ),
        "visible pending owner never processed the queued off-screen move and preserve restore"
    );
    assert_eq!(
        platform::get_window_chrome_rect(visible_pending.window_id),
        Some(visible_rect),
        "visible window with pending off-screen move changed geometry instead of preserving its rect"
    );
    let moves = visible_pending.control.moves.lock().unwrap().clone();
    let offscreen_idx = moves.iter().position(|&pos| pos.0 == offscreen_x);
    let preserve_idx = moves
        .iter()
        .rposition(|&pos| pos == (visible_rect.x, visible_rect.y));
    assert!(
        offscreen_idx.is_some() && preserve_idx.is_some() && offscreen_idx < preserve_idx,
        "preserve move did not follow pending off-screen move: {moves:?}"
    );
    assert!(unsafe { IsIconic(HWND(minimized.window_id as usize as *mut _)).as_bool() });
    assert_eq!(
        platform::get_window_chrome_rect(partial.window_id),
        Some(partial_rect),
        "partially visible managed window should not be moved"
    );
    assert_eq!(
        platform::get_window_chrome_rect(unmanaged_non_sentinel.window_id),
        Some(unmanaged_rect),
        "unmanaged non-sentinel off-screen window should not be widened"
    );
    assert_eq!(
        platform::get_window_chrome_rect(stale_managed.window_id),
        Some(stale_sentinel_rect),
        "already-replaced managed handle must not be restored as managed or via unmanaged discovery"
    );
}

// Defect regression: fails on 9f221ce7 because orderly quit always queues
// SWP_ASYNCWINDOWPOS even for a responsive owner that ignores posted moves.
#[test]
fn orderly_quit_restores_marked_non_draining_owner_directly_before_posted_drain() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::orderly_quit_restores_marked_non_draining_owner_directly_before_posted_drain") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let owner =
        PlacementOwner::spawn_with_message_mode(Rect::new(48, 48, 160, 120), 0, false, true);
    let (state, _placements) = classify_non_draining_owner(&owner);
    let before_park = platform::get_window_chrome_rect(owner.window_id).unwrap();
    let work_area = platform::get_primary_monitor().unwrap().work_area;
    let target = Rect::new(
        work_area.x,
        work_area.y,
        before_park.width,
        before_park.height,
    );
    platform::move_window_offscreen(owner.window_id).unwrap();
    assert!(wait_for_fixture(
        || !platform::pending_async_position(owner.window_id),
        Duration::from_secs(3)
    ));
    assert!(platform::is_move_offscreen_sentinel_rect(
        &platform::get_window_chrome_rect(owner.window_id).unwrap()
    ));

    let began = Instant::now();
    run_orderly_quit_recovery(state);
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "orderly quit blocked on responsive non-draining owner: {:?}",
        began.elapsed()
    );
    assert_eq!(
        platform::get_window_chrome_rect(owner.window_id),
        Some(target),
        "responsive non-draining owner was not restored directly before posted drain"
    );
}

// Defect regression: fails on 9f221ce7 because return apply_layout clears
// ASYNC_POSITIONS and GLOBAL_CLOAKED and quit cancels the mover, so no preserve
// move is queued behind the stale off-screen exit frame.
#[test]
fn orderly_quit_preserves_visible_hung_owner_after_slide_return_clears_tracking() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::orderly_quit_preserves_visible_hung_owner_after_slide_return_clears_tracking") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let monitors = platform::enumerate_monitors().unwrap();
    let primary = monitors.iter().find(|m| m.is_primary).unwrap();
    let original = Rect::new(
        primary.work_area.x + 120,
        primary.work_area.y + 90,
        160,
        120,
    );
    let offscreen_x = offscreen_non_sentinel_x(&monitors, 160, 1000);
    let hung = paused_owner(original);
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    // Queue a non-sentinel off-screen exit frame while the owner is paused.
    let config = platform::PlatformConfig {
        monitor_rects: monitors.iter().map(|m| m.rect).collect(),
        ..Default::default()
    };
    let mut cache = platform::PlacementCache::new();
    let exit_frame = WindowPlacement {
        window_id: hung.window_id,
        rect: Rect::new(offscreen_x, original.y, original.width, original.height),
        visibility: Visibility::OffScreenLeft,
        column_index: 0,
        row_index: 0,
    };
    platform::apply_animation_placements(&[exit_frame], &config, &mut cache, &HashSet::new())
        .unwrap();

    // Normal slide completion marks the hung owner and parks it.
    let mut state = slide_to_peer(&[hung.window_id], &entering);
    assert!(platform::is_placement_parked(hung.window_id));

    // Return before wake clears ASYNC_POSITIONS and uncloaks the window.
    return_to_workspace_zero(&mut state);
    state.apply_layout().unwrap();
    assert!(!platform::is_placement_parked(hung.window_id));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );

    // Orderly quit immediately cancels the mover (no wait for 2 s expiry).
    run_orderly_quit_recovery(state);
    assert!(
        hung.control.pump_paused.load(Ordering::SeqCst),
        "hung visible owner was released before orderly quit returned"
    );

    hung.control.release();
    hung.resume();
    assert!(
        wait_for_fixture(
            || hung.control.moves.lock().unwrap().len() >= 2,
            Duration::from_secs(3)
        ),
        "owner never processed stale exit frame and orderly-quit preserve move"
    );
    let moves = hung.control.moves.lock().unwrap().clone();
    let stale_idx = moves.iter().position(|&pos| pos.0 == offscreen_x);
    let preserve_idx = moves
        .iter()
        .rposition(|&pos| pos == (original.x, original.y));
    assert!(
        stale_idx.is_some() && preserve_idx.is_some() && stale_idx < preserve_idx,
        "preserve move did not follow stale off-screen frame: {moves:?}"
    );
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original),
        "visible hung owner ended off-screen after waking: {moves:?}"
    );
}

// Defect regression: fails on c2ede512 because ordinary async off-screen
// submissions (wait_for_owner == false) are ignored by orderly quit's
// needs_async_guard check when an unmarked responsive owner has not drained
// posted frames yet.
#[test]
fn orderly_quit_guards_unmarked_sent_only_owner_with_ordinary_async_offscreen_move() {
    if run_in_placement_test_process("tests::display_change_regression::slide_completion_parking::orderly_quit_guards_unmarked_sent_only_owner_with_ordinary_async_offscreen_move") { return; }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let monitors = platform::enumerate_monitors().unwrap();
    let primary = monitors.iter().find(|m| m.is_primary).unwrap();
    let work_area = primary.work_area;
    let offscreen_x = offscreen_non_sentinel_x(&monitors, 160, 1000);
    let stale_x = offscreen_non_sentinel_x(&monitors, 160, 1200);

    let visible_rect = Rect::new(work_area.x + 120, work_area.y + 90, 160, 120);
    let offscreen_rect = Rect::new(offscreen_x, work_area.y + 90, 160, 120);
    let restored_rect = Rect::new(work_area.x, work_area.y, 160, 120);

    let visible = PlacementOwner::spawn_with_message_mode(visible_rect, 0, false, true);
    let offscreen = PlacementOwner::spawn_with_message_mode(offscreen_rect, 0, false, true);

    let config = platform::PlatformConfig {
        monitor_rects: monitors.iter().map(|m| m.rect).collect(),
        ..Default::default()
    };
    let mut cache = platform::PlacementCache::new();
    // Ordinary visible slide-out frames leave GLOBAL_CLOAKED unset and record
    // ASYNC_POSITIONS with wait_for_owner == false.
    let frames = [
        WindowPlacement {
            window_id: visible.window_id,
            rect: Rect::new(stale_x, visible_rect.y, 160, 120),
            visibility: Visibility::Visible,
            column_index: 0,
            row_index: 0,
        },
        WindowPlacement {
            window_id: offscreen.window_id,
            rect: Rect::new(stale_x, offscreen_rect.y, 160, 120),
            visibility: Visibility::Visible,
            column_index: 1,
            row_index: 0,
        },
    ];
    platform::apply_animation_placements(&frames, &config, &mut cache, &HashSet::new()).unwrap();
    assert!(!platform::is_placement_parked(visible.window_id));
    assert!(!platform::is_placement_parked(offscreen.window_id));

    let state = placement_state(&[visible.window_id, offscreen.window_id]);
    run_orderly_quit_recovery(state);

    // Off-screen responsive owner must be restored directly before posted drain.
    assert_eq!(
        platform::get_window_chrome_rect(offscreen.window_id),
        Some(restored_rect),
        "responsive off-screen owner was not restored directly before posted drain"
    );

    // Resume both owners so queued posted frames drain and verify the stale
    // off-screen frame is followed by the final on-screen position.
    visible.resume();
    offscreen.resume();
    for (name, owner, expected) in [
        ("visible", &visible, visible_rect),
        ("offscreen", &offscreen, restored_rect),
    ] {
        assert!(
            wait_for_fixture(
                || {
                    let moves = owner.control.moves.lock().unwrap();
                    let stale_idx = moves.iter().position(|&pos| pos.0 == stale_x);
                    let final_idx = moves
                        .iter()
                        .rposition(|&pos| pos == (expected.x, expected.y));
                    stale_idx.is_some_and(|s| final_idx.is_some_and(|f| s < f))
                        && platform::get_window_chrome_rect(owner.window_id) == Some(expected)
                },
                Duration::from_secs(3)
            ),
            "{name} owner did not end at {expected:?} after stale frame and guard move: {:?}, current={:?}",
            owner.control.moves.lock().unwrap(),
            platform::get_window_chrome_rect(owner.window_id)
        );
    }
}
