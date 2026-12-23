use super::*;
use crate::config::OverviewRender;
use leopardwm_platform_win32 as platform;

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

fn paused_owner(rect: Rect) -> PlacementOwner {
    let owner = PlacementOwner::spawn_with_message_mode(rect, 0, false, true);
    owner.control.pause_pump.store(true, Ordering::SeqCst);
    assert!(wait_for_fixture(
        || owner.control.pump_paused.load(Ordering::SeqCst),
        Duration::from_secs(3)
    ));
    owner
}

// Behavior: when a hung inactive-workspace window's mover correction expires
// after 2 s while it remains hung, recheck_inactive_workspace_parks re-seals
// the sentinel move so the window parks after waking, then clears the pending
// entry once confirmed at sentinel.
// Regression: fails if inactive deferred parks are not re-checked past the
// mover's 2 s expiry.
#[test]
fn hung_inactive_park_past_expiry_stays_offscreen_after_wake() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_park_recheck::hung_inactive_park_past_expiry_stays_offscreen_after_wake") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let original = Rect::new(48, 48, 160, 120);
    let hung = paused_owner(original);
    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();

    let mut state = placement_state(&[hung.window_id]);
    state.config.overview.render = OverviewRender::Live;
    state.reduce_motion = true;
    state.ensure_workspace_exists(1, 1);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(entering.window_id, Some(320))
        .unwrap();
    state.injected_window_info.insert(
        entering.window_id,
        make_test_window_info(entering.window_id),
    );

    let started = Instant::now();
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    assert!(state
        .pending_inactive_workspace_parks
        .contains(&hung.window_id));
    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung.window_id),
            Duration::from_secs(4)
        ),
        "mover correction never expired while owner stayed hung"
    );
    assert!(started.elapsed() >= Duration::from_millis(1800));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );

    assert!(state.recheck_inactive_workspace_parks());
    assert!(state
        .pending_inactive_workspace_parks
        .contains(&hung.window_id));
    assert!(platform::pending_async_position(hung.window_id));

    hung.control.release();
    assert!(
        wait_for_fixture(|| fixture_is_at_sentinel(&hung), Duration::from_secs(3)),
        "hung inactive window did not park after expiry recheck and wake"
    );
    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung.window_id),
            Duration::from_secs(2)
        ),
        "mover move did not settle after wake"
    );
    assert!(!state.recheck_inactive_workspace_parks());
    assert!(!state
        .pending_inactive_workspace_parks
        .contains(&hung.window_id));
}

// Behavior: release_all_windows clears pending_inactive_workspace_parks so a
// later periodic check does not re-park released windows.
// Regression: fails if release_all_windows leaves stale pending park entries.
#[test]
fn release_all_windows_clears_pending_inactive_workspace_parks() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_park_recheck::release_all_windows_clears_pending_inactive_workspace_parks") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let owner = PlacementOwner::spawn_at(Rect::new(48, 48, 160, 120));
    owner.resume();
    let mut state = placement_state(&[owner.window_id]);
    state.injected_release_cascade_result = Some(Ok(()));
    state
        .pending_inactive_workspace_parks
        .insert(owner.window_id);
    state.release_all_windows().unwrap();
    assert!(state.pending_inactive_workspace_parks.is_empty());
}

// Behavior: returning before wake to a hung maximized tiled window cancels its
// pending sentinel mover correction so waking does not park the active
// maximized window off-screen.
// Regression: fails if unparked maximized windows skip apply_layout without
// cancelling the pending inactive-park move.
#[test]
fn returning_maximized_hung_owner_cancels_pending_sentinel_move() {
    if run_in_placement_test_process("tests::display_change_regression::inactive_workspace_park_recheck::returning_maximized_hung_owner_cancels_pending_sentinel_move") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();
    let hung = PlacementOwner::spawn_with_message_mode(Rect::new(48, 48, 320, 240), 0, true, true);
    platform::dwm_uncloak_window(hung.window_id);
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::SetWindowPos(
            HWND(hung.window_id as usize as *mut _),
            None,
            0,
            0,
            0,
            0,
            SWP_NOSIZE
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
                | windows::Win32::UI::WindowsAndMessaging::SWP_NOACTIVATE,
        );
    }
    assert!(!platform::is_placement_parked(hung.window_id));
    assert!(wait_for_fixture(
        || unsafe { IsZoomed(HWND(hung.window_id as usize as *mut _)).as_bool() },
        Duration::from_secs(3)
    ));
    let maximized_rect = platform::get_window_chrome_rect(hung.window_id).unwrap();
    assert!(!platform::is_move_offscreen_sentinel_rect(&maximized_rect));
    hung.control.pause_pump.store(true, Ordering::SeqCst);
    assert!(wait_for_fixture(
        || hung.control.pump_paused.load(Ordering::SeqCst),
        Duration::from_secs(3)
    ));

    let entering = PlacementOwner::spawn_at(Rect::new(400, 48, 160, 120));
    entering.resume();
    let mut state = placement_state(&[hung.window_id]);
    state.config.overview.render = OverviewRender::Live;
    state.reduce_motion = true;
    state.ensure_workspace_exists(1, 1);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(entering.window_id, Some(320))
        .unwrap();
    state.injected_window_info.insert(
        entering.window_id,
        make_test_window_info(entering.window_id),
    );

    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    assert!(state
        .pending_inactive_workspace_parks
        .contains(&hung.window_id));
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 1 }),
        IpcResponse::Ok
    ));
    assert!(!state
        .pending_inactive_workspace_parks
        .contains(&hung.window_id));

    hung.control.release();
    hung.resume();
    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung.window_id),
            Duration::from_secs(3)
        ),
        "mover work did not clear after returning maximized window"
    );
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(maximized_rect),
        "active maximized window was parked off-screen after waking"
    );
}
