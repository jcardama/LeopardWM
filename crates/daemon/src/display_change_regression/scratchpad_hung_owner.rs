use super::*;
use leopardwm_platform_win32::{self as platform, PositionOutcome, Win32Error};
use std::sync::atomic::{AtomicU32, AtomicUsize};
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, PeekMessageW, PostThreadMessageW, ShowWindow, PM_REMOVE, SWP_NOZORDER, SW_MINIMIZE,
    WM_NULL,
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

struct ScratchpadControl {
    null_probes: AtomicUsize,
    null_delay_ms: AtomicU64,
    last_pos_flags: AtomicU32,
    pos_changes: AtomicUsize,
    pause_pump: AtomicBool,
    pump_paused: AtomicBool,
}

unsafe extern "system" fn scratchpad_owner_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_WINDOWPOSCHANGING {
        let ptr = GetPropW(hwnd, w!("LeopardWMScratchpadControl")).0;
        if !ptr.is_null() {
            let control = &*(ptr as *const ScratchpadControl);
            let pos = &*(lparam.0 as *const WINDOWPOS);
            control.last_pos_flags.store(pos.flags.0, Ordering::SeqCst);
            control.pos_changes.fetch_add(1, Ordering::SeqCst);
        }
    }
    if message == WM_NULL {
        let ptr = GetPropW(hwnd, w!("LeopardWMScratchpadControl")).0;
        if !ptr.is_null() {
            let control = &*(ptr as *const ScratchpadControl);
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

struct ScratchpadOwner {
    window_id: u64,
    token: u64,
    thread_id: u32,
    control: Arc<ScratchpadControl>,
    join: Option<thread::JoinHandle<()>>,
}

impl ScratchpadOwner {
    fn spawn(rect: Rect, overlapped: bool, null_delay_ms: u64, paused: bool) -> Self {
        let control = Arc::new(ScratchpadControl {
            null_probes: AtomicUsize::new(0),
            null_delay_ms: AtomicU64::new(null_delay_ms),
            last_pos_flags: AtomicU32::new(0),
            pos_changes: AtomicUsize::new(0),
            pause_pump: AtomicBool::new(paused),
            pump_paused: AtomicBool::new(false),
        });
        let thread_control = Arc::clone(&control);
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) } as usize;
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = thread::spawn(move || unsafe {
            assert_ne!(SetThreadDesktop(desktop as *mut _), 0);
            let style = if overlapped {
                WS_OVERLAPPEDWINDOW
            } else {
                WS_POPUP
            };
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("scratchpad owner fixture"),
                style,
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
                w!("LeopardWMScratchpadControl"),
                Some(HANDLE(Arc::as_ptr(&thread_control) as *mut _)),
            )
            .unwrap();
            SetWindowLongPtrW(
                hwnd,
                GWLP_WNDPROC,
                scratchpad_owner_proc as *const () as isize,
            );
            ready_tx
                .send((hwnd.0 as usize as u64, GetCurrentThreadId()))
                .unwrap();
            let mut message = MSG::default();
            let deadline = Instant::now() + Duration::from_secs(20);
            while Instant::now() < deadline {
                if thread_control.pause_pump.load(Ordering::SeqCst) {
                    thread_control.pump_paused.store(true, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                thread_control.pump_paused.store(false, Ordering::SeqCst);
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if message.message == WM_QUIT {
                        let _ = DestroyWindow(hwnd);
                        return;
                    }
                    DispatchMessageW(&message);
                    if thread_control.pause_pump.load(Ordering::SeqCst) {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
            let _ = DestroyWindow(hwnd);
        });
        let (window_id, thread_id) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let token = platform::stamp_managed_lifetime_token(window_id).unwrap();
        if paused {
            assert!(wait_for_fixture(
                || control.pump_paused.load(Ordering::SeqCst),
                Duration::from_secs(3)
            ));
        }
        Self {
            window_id,
            token,
            thread_id,
            control,
            join: Some(join),
        }
    }

    fn resume(&self) {
        self.control.pause_pump.store(false, Ordering::SeqCst);
        assert!(wait_for_fixture(
            || !self.control.pump_paused.load(Ordering::SeqCst),
            Duration::from_secs(3)
        ));
    }
}

impl Drop for ScratchpadOwner {
    fn drop(&mut self) {
        self.control.pause_pump.store(false, Ordering::SeqCst);
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}

fn paused_scratchpad(rect: Rect) -> ScratchpadOwner {
    ScratchpadOwner::spawn(rect, false, 0, true)
}

fn is_at_sentinel(window_id: u64) -> bool {
    platform::get_window_chrome_rect(window_id)
        .is_some_and(|rect| platform::is_move_offscreen_sentinel_rect(&rect))
}

// Behavior: showing a hung scratchpad via position_window_with_identity /
// position_window and releasing a hung scratchpad via
// mark_placement_owner_if_unresponsive + apply_layout both return promptly
// without stalling subsequent IPC commands, and land at their targets on wake.
// Regression: fails on base because position_window calls SetWindowPos
// synchronously without probing, and release_to_tiling leaves a hung owner
// unmarked before apply_layout.
#[test]
fn scratchpad_show_and_release_on_hung_owner_defer_without_blocking() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_show_and_release_on_hung_owner_defer_without_blocking") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let sentinel = platform::MOVE_OFFSCREEN_SENTINEL_COORD;
    let show_origin = Rect::new(sentinel, sentinel, 160, 120);
    let show_target = Rect::new(140, 100, 360, 260);
    let hung_show = paused_scratchpad(show_origin);
    let hung_plain = paused_scratchpad(show_origin);
    let hung_release = paused_scratchpad(show_origin);

    let mut state = placement_state(&[hung_release.window_id]);
    state.workspaces.get_mut(&1).unwrap()[0]
        .add_floating(hung_show.window_id, show_target)
        .unwrap();
    let release_target = state.workspaces[&1][0]
        .compute_placements_animated(state.layout_viewport(1))
        .into_iter()
        .find(|p| p.window_id == hung_release.window_id)
        .unwrap()
        .rect;

    let began = Instant::now();
    assert_eq!(
        platform::position_window_with_identity(
            hung_show.window_id,
            show_target,
            Some(hung_show.token),
        )
        .unwrap(),
        PositionOutcome::DeferredUnresponsive
    );
    platform::position_window(hung_plain.window_id, show_target).unwrap();
    assert!(platform::mark_placement_owner_if_unresponsive(
        hung_release.window_id,
        Some(hung_release.token),
    )
    .unwrap());
    state.apply_layout().unwrap();
    // Mirror scratchpad_show: re-seal after apply_layout while tiling is active
    // so the raising target (without SWP_NOZORDER) wins over apply_layout's
    // SWP_NOZORDER target.
    assert_eq!(
        platform::position_window_with_identity(
            hung_show.window_id,
            show_target,
            Some(hung_show.token),
        )
        .unwrap(),
        PositionOutcome::DeferredAlreadyMarked
    );
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "hung scratchpad show/release blocked: {:?}",
        began.elapsed()
    );
    assert!(matches!(
        state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));
    assert!(is_at_sentinel(hung_show.window_id));
    assert!(is_at_sentinel(hung_plain.window_id));
    assert!(is_at_sentinel(hung_release.window_id));

    hung_show.resume();
    hung_plain.resume();
    hung_release.resume();
    assert!(
        wait_for_fixture(
            || hung_show.control.pos_changes.load(Ordering::SeqCst) > 0
                && !platform::pending_async_position(hung_show.window_id)
                && platform::get_window_chrome_rect(hung_show.window_id) == Some(show_target),
            Duration::from_secs(3),
        ),
        "hung scratchpad show did not land at target position and size after wake"
    );
    let show_flags = hung_show.control.last_pos_flags.load(Ordering::SeqCst);
    assert_eq!(
        show_flags & SWP_NOZORDER.0,
        0,
        "woken hung scratchpad move lost z-order raise (flags={show_flags:#x})"
    );
    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(hung_plain.window_id) == Some(show_target),
            Duration::from_secs(3),
        ),
        "position_window on hung owner did not land at target after wake"
    );
    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(hung_release.window_id) == Some(release_target),
            Duration::from_secs(3),
        ),
        "released hung scratchpad did not land at tiled target after wake"
    );
}

// Behavior: hiding/stashing a hung scratchpad via
// move_window_offscreen_with_identity returns promptly so subsequent IPC
// commands keep running, and parks at the sentinel once the owner wakes.
// Regression: fails on base because no identity-checked non-blocking offscreen
// move existed and synchronous SetWindowPos blocks on a hung owner.
#[test]
fn scratchpad_hide_hung_owner_defers_to_sentinel_without_blocking() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_hide_hung_owner_defers_to_sentinel_without_blocking") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let original = Rect::new(120, 90, 240, 180);
    let hung = paused_scratchpad(original);
    let mut state = placement_state(&[]);

    let began = Instant::now();
    assert!(
        platform::move_window_offscreen_with_identity(hung.window_id, Some(hung.token)).unwrap()
    );
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "hung scratchpad hide blocked: {:?}",
        began.elapsed()
    );
    assert!(matches!(
        state.handle_command(IpcCommand::QueryWorkspace),
        IpcResponse::WorkspaceState { .. }
    ));
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );

    hung.resume();
    assert!(
        wait_for_fixture(|| is_at_sentinel(hung.window_id), Duration::from_secs(3)),
        "hung scratchpad did not park at sentinel after wake"
    );
}

// Behavior: toggling a hung scratchpad repeatedly before it wakes lets the
// last action win (show->hide parks at sentinel; hide->show lands at target)
// under both normal and paused tiling.
// Regression: fails on base because the first hung move stalls the caller or
// an earlier sealed move overtakes the later action.
#[test]
fn scratchpad_hung_show_hide_last_action_wins_before_wake() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_hung_show_hide_last_action_wins_before_wake") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let sentinel = platform::MOVE_OFFSCREEN_SENTINEL_COORD;
    let target = Rect::new(150, 110, 320, 220);

    for paused in [false, true] {
        let show_then_hide = paused_scratchpad(Rect::new(sentinel, sentinel, 160, 120));
        let hide_then_show = paused_scratchpad(Rect::new(100, 80, 160, 120));
        let mut state = placement_state(&[]);
        state.paused = paused;

        // Show then hide before wake -> must end at sentinel.
        state.workspaces.get_mut(&1).unwrap()[0]
            .add_floating(show_then_hide.window_id, target)
            .unwrap();
        assert_eq!(
            platform::position_window_with_identity(
                show_then_hide.window_id,
                target,
                Some(show_then_hide.token),
            )
            .unwrap(),
            PositionOutcome::DeferredUnresponsive
        );
        state.apply_layout().unwrap();
        state.workspaces.get_mut(&1).unwrap()[0].remove_floating(show_then_hide.window_id);
        assert!(platform::move_window_offscreen_with_identity(
            show_then_hide.window_id,
            Some(show_then_hide.token),
        )
        .unwrap());
        state.apply_layout().unwrap();

        // Hide then show before wake -> must end at target rect.
        assert!(platform::move_window_offscreen_with_identity(
            hide_then_show.window_id,
            Some(hide_then_show.token),
        )
        .unwrap());
        state.apply_layout().unwrap();
        state.workspaces.get_mut(&1).unwrap()[0]
            .add_floating(hide_then_show.window_id, target)
            .unwrap();
        assert_eq!(
            platform::position_window_with_identity(
                hide_then_show.window_id,
                target,
                Some(hide_then_show.token),
            )
            .unwrap(),
            PositionOutcome::DeferredAlreadyMarked
        );
        state.apply_layout().unwrap();

        show_then_hide.resume();
        hide_then_show.resume();
        assert!(
            wait_for_fixture(
                || is_at_sentinel(show_then_hide.window_id),
                Duration::from_secs(3),
            ),
            "show->hide (paused={paused}) did not settle at sentinel"
        );
        assert!(
            wait_for_fixture(
                || platform::get_window_chrome_rect(hide_then_show.window_id) == Some(target),
                Duration::from_secs(3),
            ),
            "hide->show (paused={paused}) did not settle at target"
        );
    }
}

// Behavior: focusing a hung scratchpad (including a minimized hung window) via
// set_foreground_window_if_responsive returns Ok(false) quickly without
// calling ShowWindow(SW_RESTORE), AttachThreadInput, SetForegroundWindow, or
// BringWindowToTop.
// Regression: fails on base because set_foreground_window blocks on hung
// windows during SW_RESTORE and foreground attachment.
#[test]
fn scratchpad_focus_hung_minimized_owner_skips_without_restoring() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_focus_hung_minimized_owner_skips_without_restoring") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let hung = ScratchpadOwner::spawn(Rect::new(100, 100, 260, 180), true, 0, false);
    let hwnd = HWND(hung.window_id as usize as *mut _);
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    assert!(wait_for_fixture(
        || unsafe { IsIconic(hwnd).as_bool() },
        Duration::from_secs(3),
    ));

    hung.control.pause_pump.store(true, Ordering::SeqCst);
    assert!(wait_for_fixture(
        || hung.control.pump_paused.load(Ordering::SeqCst),
        Duration::from_secs(3),
    ));

    let began = Instant::now();
    let focused =
        platform::set_foreground_window_if_responsive(hung.window_id, Some(hung.token)).unwrap();
    assert!(!focused);
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "focusing a minimized hung owner blocked: {:?}",
        began.elapsed()
    );
    assert!(
        unsafe { IsIconic(hwnd).as_bool() },
        "hung minimized owner must not be restored"
    );
}

// Behavior: responsive and slow-but-responsive (20 ms WM_NULL delay, within
// the 50 ms budget) scratchpad owners move, hide, and restore-for-focus
// synchronously without being marked on the placement mover, including while
// tiling is paused.
// Regression: fails if the responsiveness check misclassifies slow-but-live
// owners as hung and diverts them onto the mover.
#[test]
fn scratchpad_slow_responsive_owner_moves_hides_and_focuses_synchronously() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_slow_responsive_owner_moves_hides_and_focuses_synchronously") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let target = Rect::new(160, 120, 300, 220);
    let slow = ScratchpadOwner::spawn(Rect::new(48, 48, 160, 120), true, 20, false);
    let mut state = placement_state(&[]);
    state.paused = true;

    assert_eq!(
        platform::position_window_with_identity(slow.window_id, target, Some(slow.token)).unwrap(),
        PositionOutcome::Positioned
    );
    state.apply_layout().unwrap();
    assert!(!platform::pending_async_position(slow.window_id));
    assert_eq!(
        platform::get_window_chrome_rect(slow.window_id),
        Some(target)
    );
    assert!(
        !platform::mark_placement_owner_if_unresponsive(slow.window_id, Some(slow.token)).unwrap()
    );

    let hwnd = HWND(slow.window_id as usize as *mut _);
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    assert!(wait_for_fixture(
        || unsafe { IsIconic(hwnd).as_bool() },
        Duration::from_secs(3),
    ));
    let focus_result =
        platform::set_foreground_window_if_responsive(slow.window_id, Some(slow.token));
    // Private desktops may deny foreground activation, so accept either Ok or
    // SetPositionFailed after BringWindowToTop; !IsIconic below proves the
    // responsive path reached set_foreground_window and ran SW_RESTORE.
    assert!(
        !matches!(focus_result, Err(Win32Error::WindowNotFound(_))),
        "unexpected WindowNotFound: {focus_result:?}"
    );
    assert!(
        !unsafe { IsIconic(hwnd).as_bool() },
        "slow responsive minimized owner should be restored by focus"
    );

    assert!(
        platform::move_window_offscreen_with_identity(slow.window_id, Some(slow.token)).unwrap()
    );
    assert!(!platform::pending_async_position(slow.window_id));
    assert!(is_at_sentinel(slow.window_id));
    assert!(
        slow.control.null_probes.load(Ordering::SeqCst) >= 4,
        "expected WM_NULL probes to hit the slow owner"
    );
}

// Behavior: invalid handle 0 and a live window whose managed_lifetime_token
// no longer matches are never moved, marked, restored, or focused.
// Regression: fails if identity checks are skipped or run after marking or
// moving a recycled handle.
#[test]
fn scratchpad_invalid_and_mismatched_handles_are_never_moved_marked_or_focused() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_invalid_and_mismatched_handles_are_never_moved_marked_or_focused") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let target = Rect::new(180, 140, 300, 200);
    assert!(matches!(
        platform::position_window_with_identity(0, target, None),
        Err(Win32Error::WindowNotFound(0))
    ));
    assert!(matches!(
        platform::position_window(0, target),
        Err(Win32Error::WindowNotFound(0))
    ));
    assert!(matches!(
        platform::move_window_offscreen_with_identity(0, None),
        Err(Win32Error::WindowNotFound(0))
    ));
    assert!(matches!(
        platform::mark_placement_owner_if_unresponsive(0, None),
        Err(Win32Error::WindowNotFound(0))
    ));
    assert!(matches!(
        platform::set_foreground_window_if_responsive(0, None),
        Err(Win32Error::WindowNotFound(0))
    ));
    assert!(!platform::pending_async_position(0));

    let original = Rect::new(60, 60, 180, 130);
    let hung = paused_scratchpad(original);
    let wrong_token = Some(hung.token.wrapping_add(1));
    assert_eq!(
        platform::position_window_with_identity(hung.window_id, target, wrong_token).unwrap(),
        PositionOutcome::SkippedIdentity
    );
    assert!(!platform::move_window_offscreen_with_identity(hung.window_id, wrong_token).unwrap());
    assert!(!platform::mark_placement_owner_if_unresponsive(hung.window_id, wrong_token).unwrap());
    assert!(!platform::set_foreground_window_if_responsive(hung.window_id, wrong_token).unwrap());
    assert!(!platform::pending_async_position(hung.window_id));
    hung.resume();
    assert_eq!(
        platform::get_window_chrome_rect(hung.window_id),
        Some(original)
    );

    let minimized = ScratchpadOwner::spawn(Rect::new(80, 80, 260, 180), true, 0, false);
    let hwnd = HWND(minimized.window_id as usize as *mut _);
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    assert!(wait_for_fixture(
        || unsafe { IsIconic(hwnd).as_bool() },
        Duration::from_secs(3),
    ));
    assert!(!platform::set_foreground_window_if_responsive(
        minimized.window_id,
        Some(minimized.token.wrapping_add(1)),
    )
    .unwrap());
    assert!(
        unsafe { IsIconic(hwnd).as_bool() },
        "mismatched minimized handle must not be restored or focused"
    );
}

// Behavior: sync_foreground_window_for_scratchpad preserves logical focus on a
// released scratchpad target (and set_foreground_window skips attaching to a
// marked unresponsive foreground window when focusing a responsive peer).
// Regression: fails on base because release focus always routed through raw
// set_foreground_window and set_foreground_window unconditionally attached to
// the current foreground thread even when marked and unresponsive.
#[test]
fn scratchpad_focus_peer_and_release_sync_handle_hung_marked_owner() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_focus_peer_and_release_sync_handle_hung_marked_owner") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let hung = ScratchpadOwner::spawn(Rect::new(100, 100, 260, 180), true, 0, false);
    let peer = ScratchpadOwner::spawn(Rect::new(200, 120, 260, 180), true, 0, false);
    let _ = platform::set_foreground_window(hung.window_id);
    let peer_hwnd = HWND(peer.window_id as usize as *mut _);
    unsafe {
        let _ = ShowWindow(peer_hwnd, SW_MINIMIZE);
    }
    assert!(wait_for_fixture(
        || unsafe { IsIconic(peer_hwnd).as_bool() },
        Duration::from_secs(3),
    ));

    hung.control.pause_pump.store(true, Ordering::SeqCst);
    assert!(wait_for_fixture(
        || hung.control.pump_paused.load(Ordering::SeqCst),
        Duration::from_secs(3),
    ));
    assert!(
        platform::mark_placement_owner_if_unresponsive(hung.window_id, Some(hung.token)).unwrap()
    );

    let mut state = placement_state(&[hung.window_id]);
    state
        .managed_lifetime_tokens
        .insert(hung.window_id, hung.token);
    state.sync_foreground_window_for_scratchpad(hung.window_id);
    assert_eq!(state.previous_focused_hwnd, Some(hung.window_id));
    assert_eq!(
        state.foreground_sync_targets.last().copied(),
        Some(Some(hung.window_id))
    );

    let began = Instant::now();
    let focus_result = platform::set_foreground_window(peer.window_id);
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "focusing responsive peer with marked hung window blocked: {:?}",
        began.elapsed()
    );
    assert!(
        !matches!(focus_result, Err(Win32Error::WindowNotFound(_))),
        "unexpected WindowNotFound: {focus_result:?}"
    );
    assert!(
        !unsafe { IsIconic(peer_hwnd).as_bool() },
        "responsive peer should still be restored while marked owner is hung"
    );
}

// Behavior: deferred mover targets sealed by position_window_with_identity and
// move_window_offscreen_with_identity re-verify the captured WindowIdentity
// right before SetWindowPos and skip moving if the managed lifetime token
// changed before the owner woke.
// Regression: fails if seal_marked_rect / seal_marked_position_with_identity
// drop identity or mover::run applies SetWindowPos without re-checking it.
#[test]
fn scratchpad_deferred_mover_skips_target_when_identity_changes_before_wake() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_deferred_mover_skips_target_when_identity_changes_before_wake") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let sentinel = platform::MOVE_OFFSCREEN_SENTINEL_COORD;
    let show_origin = Rect::new(sentinel, sentinel, 160, 120);
    let show_target = Rect::new(140, 100, 340, 240);
    let hide_origin = Rect::new(90, 70, 220, 160);

    let hung_show = paused_scratchpad(show_origin);
    let hung_hide = paused_scratchpad(hide_origin);

    assert_eq!(
        platform::position_window_with_identity(
            hung_show.window_id,
            show_target,
            Some(hung_show.token),
        )
        .unwrap(),
        PositionOutcome::DeferredUnresponsive
    );
    assert!(platform::move_window_offscreen_with_identity(
        hung_hide.window_id,
        Some(hung_hide.token)
    )
    .unwrap());

    // Simulate handle replacement before the owner wakes by re-stamping new
    // managed lifetime tokens on both windows.
    let new_show_token = platform::stamp_managed_lifetime_token(hung_show.window_id).unwrap();
    let new_hide_token = platform::stamp_managed_lifetime_token(hung_hide.window_id).unwrap();
    assert_ne!(new_show_token, hung_show.token);
    assert_ne!(new_hide_token, hung_hide.token);

    hung_show.resume();
    hung_hide.resume();
    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung_show.window_id)
                && !platform::pending_async_position(hung_hide.window_id),
            Duration::from_secs(3),
        ),
        "mover did not finish processing identity-mismatched corrections"
    );

    assert!(
        is_at_sentinel(hung_show.window_id),
        "mover moved a replaced handle on deferred show: {:?}",
        platform::get_window_chrome_rect(hung_show.window_id)
    );
    assert_eq!(
        platform::get_window_chrome_rect(hung_hide.window_id),
        Some(hide_origin),
        "mover moved a replaced handle on deferred hide"
    );
}

// Behavior: a hidden scratchpad whose off-screen park expired in mover after
// 2 s while its owner stayed hung is re-sealed by
// recheck_hidden_scratchpad_park (under both active and paused tiling) and
// parks at the sentinel once the owner wakes. Once confirmed at sentinel,
// pending_hidden_scratchpad_park is cleared so an external move back on-screen
// (such as emergency-uncloak) is never undone; absent, shown, cancelled,
// minimized, and token-mismatched states are no-ops.
// Regression: fails if recheck_hidden_scratchpad_park is missing, gated out, or
// re-parks hidden scratchpads that no longer have a pending park.
#[test]
fn scratchpad_hidden_park_past_expiry_replays_via_periodic_check() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_hidden_park_past_expiry_replays_via_periodic_check") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let original = Rect::new(120, 90, 240, 180);
    for paused in [false, true] {
        let hung = paused_scratchpad(original);
        let mut state = placement_state(&[]);
        state.paused = paused;
        state.scratchpad = Some(crate::state::ScratchpadState {
            window_id: hung.window_id,
            shown: false,
            saved_rect: None,
            frame_insets: None,
            origin_row: 0,
            origin_column: 0,
            origin_sibling: None,
        });
        state
            .managed_lifetime_tokens
            .insert(hung.window_id, hung.token);

        let started = Instant::now();
        assert!(
            platform::move_window_offscreen_with_identity(hung.window_id, Some(hung.token))
                .unwrap()
        );
        // Mirror hide_window_to_holding recording a deferred off-screen park.
        state.pending_hidden_scratchpad_park = Some(hung.window_id);
        assert!(
            wait_for_fixture(
                || !platform::pending_async_position(hung.window_id),
                Duration::from_secs(4),
            ),
            "mover correction never expired while hidden scratchpad stayed paused (paused={paused})"
        );
        assert!(
            started.elapsed() >= Duration::from_millis(1800),
            "correction cleared too early (paused={paused}): {:?}",
            started.elapsed()
        );
        assert_eq!(
            platform::get_window_chrome_rect(hung.window_id),
            Some(original)
        );

        hung.resume();
        assert!(
            state.recheck_hidden_scratchpad_park(),
            "expired hidden scratchpad park was not replayed (paused={paused})"
        );
        assert!(
            wait_for_fixture(
                || !platform::pending_async_position(hung.window_id)
                    && is_at_sentinel(hung.window_id),
                Duration::from_secs(3),
            ),
            "replayed hidden scratchpad did not park at sentinel (paused={paused})"
        );
        assert!(
            !state.recheck_hidden_scratchpad_park(),
            "already-parked hidden scratchpad should not be re-sealed"
        );
        assert_eq!(
            state.pending_hidden_scratchpad_park, None,
            "confirmed sentinel park must clear pending_hidden_scratchpad_park (paused={paused})"
        );

        // Simulate an external emergency-uncloak restoring the window on-screen.
        assert_eq!(
            platform::position_window_with_identity(hung.window_id, original, Some(hung.token))
                .unwrap(),
            PositionOutcome::DeferredAlreadyMarked
        );
        assert!(
            wait_for_fixture(
                || platform::get_window_chrome_rect(hung.window_id) == Some(original),
                Duration::from_secs(3),
            ),
            "external restore did not move scratchpad back on-screen (paused={paused})"
        );
        assert!(
            !state.recheck_hidden_scratchpad_park(),
            "recheck must not re-park after confirmed park was cleared (paused={paused})"
        );
        assert_eq!(
            platform::get_window_chrome_rect(hung.window_id),
            Some(original),
            "recheck undid external restore back on-screen (paused={paused})"
        );
    }

    // Verify guard conditions return false without moving.
    let guard_rect = Rect::new(100, 80, 260, 180);
    let owner = ScratchpadOwner::spawn(guard_rect, true, 0, false);
    let mut state = placement_state(&[]);
    assert!(!state.recheck_hidden_scratchpad_park());

    state.pending_hidden_scratchpad_park = Some(owner.window_id);
    assert!(!state.recheck_hidden_scratchpad_park());
    assert_eq!(state.pending_hidden_scratchpad_park, None);

    state.scratchpad = Some(crate::state::ScratchpadState {
        window_id: owner.window_id,
        shown: true,
        saved_rect: None,
        frame_insets: None,
        origin_row: 0,
        origin_column: 0,
        origin_sibling: None,
    });
    state
        .managed_lifetime_tokens
        .insert(owner.window_id, owner.token);
    state.pending_hidden_scratchpad_park = Some(owner.window_id);
    assert!(!state.recheck_hidden_scratchpad_park());
    assert_eq!(state.pending_hidden_scratchpad_park, None);

    state.scratchpad.as_mut().unwrap().shown = false;
    state.pending_hidden_scratchpad_park = Some(owner.window_id);
    state.apply_worker_cancelled.store(true, Ordering::SeqCst);
    assert!(!state.recheck_hidden_scratchpad_park());
    assert_eq!(state.pending_hidden_scratchpad_park, Some(owner.window_id));
    state.apply_worker_cancelled.store(false, Ordering::SeqCst);

    state
        .managed_lifetime_tokens
        .insert(owner.window_id, owner.token.wrapping_add(1));
    assert!(!state.recheck_hidden_scratchpad_park());
    assert_eq!(state.pending_hidden_scratchpad_park, None);
    state
        .managed_lifetime_tokens
        .insert(owner.window_id, owner.token);

    let hwnd = HWND(owner.window_id as usize as *mut _);
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    assert!(wait_for_fixture(
        || unsafe { IsIconic(hwnd).as_bool() },
        Duration::from_secs(3),
    ));
    state.pending_hidden_scratchpad_park = Some(owner.window_id);
    assert!(!state.recheck_hidden_scratchpad_park());
    assert!(unsafe { IsIconic(hwnd).as_bool() });
    assert_eq!(state.pending_hidden_scratchpad_park, Some(owner.window_id));
}

// Behavior: release_all_windows clears pending_hidden_scratchpad_park so a
// hidden scratchpad restored on-screen by release-all is never re-parked by
// the periodic check.
// Regression: fails if release_all_windows leaves pending_hidden_scratchpad_park
// set, allowing recheck_hidden_scratchpad_park to undo release-all.
#[test]
fn scratchpad_release_all_clears_pending_park_and_leaves_window_on_screen() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_release_all_clears_pending_park_and_leaves_window_on_screen") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let on_screen = Rect::new(140, 100, 260, 180);
    let owner = ScratchpadOwner::spawn(on_screen, true, 0, false);
    let mut state = placement_state(&[]);
    state.injected_release_cascade_result = Some(Ok(()));
    state.scratchpad = Some(crate::state::ScratchpadState {
        window_id: owner.window_id,
        shown: false,
        saved_rect: None,
        frame_insets: None,
        origin_row: 0,
        origin_column: 0,
        origin_sibling: None,
    });
    state
        .managed_lifetime_tokens
        .insert(owner.window_id, owner.token);
    state.pending_hidden_scratchpad_park = Some(owner.window_id);

    state.release_all_windows().unwrap();
    assert_eq!(
        state.pending_hidden_scratchpad_park, None,
        "release_all_windows must clear pending_hidden_scratchpad_park"
    );
    assert!(
        !state.recheck_hidden_scratchpad_park(),
        "recheck must not re-park a hidden scratchpad after release_all_windows"
    );
    assert_eq!(
        platform::get_window_chrome_rect(owner.window_id),
        Some(on_screen),
        "recheck moved released hidden scratchpad off-screen"
    );
}

// Behavior: a shown floating scratchpad whose mover correction expired after
// 2 s while its owner stayed hung is replayed by recheck_deferred_window_moves
// and lands at its target rect once the owner wakes.
// Regression: fails if a deferred shown scratchpad is dropped from
// deferred_physical_landings before its long-hung owner responds.
#[test]
fn scratchpad_shown_past_expiry_replays_via_deferred_move_check() {
    if run_in_placement_test_process("tests::display_change_regression::scratchpad_hung_owner::scratchpad_shown_past_expiry_replays_via_deferred_move_check") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let sentinel = platform::MOVE_OFFSCREEN_SENTINEL_COORD;
    let target = Rect::new(140, 100, 340, 240);
    let hung = paused_scratchpad(Rect::new(sentinel, sentinel, 160, 120));
    let mut state = placement_state(&[]);
    state.paused = false;
    state.workspaces.get_mut(&1).unwrap()[0]
        .add_floating(hung.window_id, target)
        .unwrap();

    let started = Instant::now();
    assert_eq!(
        platform::position_window_with_identity(hung.window_id, target, Some(hung.token)).unwrap(),
        PositionOutcome::DeferredUnresponsive
    );
    state.apply_layout().unwrap();
    assert_eq!(
        platform::position_window_with_identity(hung.window_id, target, Some(hung.token)).unwrap(),
        PositionOutcome::DeferredAlreadyMarked
    );
    assert!(state.deferred_physical_landings.contains(&hung.window_id));

    assert!(
        wait_for_fixture(
            || !platform::pending_async_position(hung.window_id),
            Duration::from_secs(4),
        ),
        "mover correction never expired while shown scratchpad stayed paused"
    );
    assert!(
        started.elapsed() >= Duration::from_millis(1800),
        "correction cleared too early: {:?}",
        started.elapsed()
    );
    assert!(is_at_sentinel(hung.window_id));

    hung.resume();
    assert!(state.recheck_deferred_window_moves());
    assert!(
        wait_for_fixture(
            || platform::get_window_chrome_rect(hung.window_id) == Some(target),
            Duration::from_secs(3),
        ),
        "replayed shown scratchpad did not land at target after wake"
    );
}
