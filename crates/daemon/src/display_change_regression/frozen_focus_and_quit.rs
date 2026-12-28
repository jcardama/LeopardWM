use super::*;
use leopardwm_platform_win32::{self as platform};
use std::sync::atomic::AtomicUsize;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, PeekMessageW, PostThreadMessageW, ShowWindow, PM_REMOVE, SW_HIDE, SW_MINIMIZE,
    SW_SHOWNOACTIVATE, WM_NULL,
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

fn op_count(site: &str) -> u64 {
    platform::window_ops::snapshot()
        .sites
        .iter()
        .filter(|s| s.site == site)
        .map(|s| s.counters.raw_api_calls + s.counters.cross_process_msgs)
        .sum()
}

fn owner_probe_count() -> u64 {
    op_count("placement::owner_answers_probe")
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

struct OwnerControl {
    null_probes: AtomicUsize,
    null_delay_ms: AtomicU64,
    pause_pump: AtomicBool,
    pump_paused: AtomicBool,
    quit: AtomicBool,
}

unsafe extern "system" fn owner_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NULL {
        let ptr = GetPropW(hwnd, w!("LeopardWMFrozenFocusControl")).0;
        if !ptr.is_null() {
            let control = &*(ptr as *const OwnerControl);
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

struct TopLevelOwner {
    window_id: u64,
    token: u64,
    thread_id: u32,
    control: Arc<OwnerControl>,
    join: Option<thread::JoinHandle<()>>,
}

impl TopLevelOwner {
    fn spawn(rect: Rect, null_delay_ms: u64, paused: bool, discoverable: bool) -> Self {
        let control = Arc::new(OwnerControl {
            null_probes: AtomicUsize::new(0),
            null_delay_ms: AtomicU64::new(null_delay_ms),
            pause_pump: AtomicBool::new(paused),
            pump_paused: AtomicBool::new(false),
            quit: AtomicBool::new(false),
        });
        let thread_control = Arc::clone(&control);
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) } as usize;
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = thread::spawn(move || unsafe {
            let original = GetThreadDesktop(GetCurrentThreadId());
            assert_ne!(SetThreadDesktop(desktop as *mut _), 0);
            let ex_style = if discoverable {
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0)
            } else {
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW
            };
            let hwnd = CreateWindowExW(
                ex_style,
                w!("STATIC"),
                w!("frozen focus and quit fixture"),
                WS_OVERLAPPEDWINDOW,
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
            if discoverable {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            SetPropW(
                hwnd,
                w!("LeopardWMFrozenFocusControl"),
                Some(HANDLE(Arc::as_ptr(&thread_control) as *mut _)),
            )
            .unwrap();
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, owner_proc as *const () as isize);
            ready_tx
                .send((hwnd.0 as usize as u64, GetCurrentThreadId()))
                .unwrap();
            let mut message = MSG::default();
            loop {
                if thread_control.quit.load(Ordering::SeqCst) {
                    break;
                }
                if thread_control.pause_pump.load(Ordering::SeqCst) {
                    thread_control.pump_paused.store(true, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                thread_control.pump_paused.store(false, Ordering::SeqCst);
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if message.message == WM_QUIT {
                        thread_control.quit.store(true, Ordering::SeqCst);
                        break;
                    }
                    DispatchMessageW(&message);
                    if thread_control.pause_pump.load(Ordering::SeqCst)
                        || thread_control.quit.load(Ordering::SeqCst)
                    {
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(1));
            }
            let _ = ShowWindow(hwnd, SW_HIDE);
            let _ = DestroyWindow(hwnd);
            let _ = SetThreadDesktop(original);
        });
        let (window_id, thread_id) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let token = platform::stamp_managed_lifetime_token(window_id).unwrap();
        if paused {
            assert!(wait_for_fixture(
                || control.pump_paused.load(Ordering::SeqCst),
                Duration::from_secs(3),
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

    fn pause(&self) {
        self.control.pause_pump.store(true, Ordering::SeqCst);
        assert!(wait_for_fixture(
            || self.control.pump_paused.load(Ordering::SeqCst),
            Duration::from_secs(3),
        ));
    }

    fn resume(&self) {
        self.control.pause_pump.store(false, Ordering::SeqCst);
        assert!(wait_for_fixture(
            || !self.control.pump_paused.load(Ordering::SeqCst),
            Duration::from_secs(3),
        ));
    }

    fn spawn_failsafe_release(
        &self,
        timeout: Duration,
    ) -> (Arc<AtomicBool>, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let done = Arc::new(AtomicBool::new(false));
        let fired = Arc::new(AtomicBool::new(false));
        let thread_done = Arc::clone(&done);
        let thread_fired = Arc::clone(&fired);
        let control = Arc::clone(&self.control);
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + timeout;
            while !thread_done.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    thread_fired.store(true, Ordering::SeqCst);
                    control.pause_pump.store(false, Ordering::SeqCst);
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        (done, fired, handle)
    }
}

impl Drop for TopLevelOwner {
    fn drop(&mut self) {
        self.control.quit.store(true, Ordering::SeqCst);
        self.control.pause_pump.store(false, Ordering::SeqCst);
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}

fn switch_to_workspace_with_target(target_id: u64, token: u64, paused: bool) -> AppState {
    let mut state = placement_state(&[]);
    state.paused = paused;
    state.ensure_workspace_exists(1, 1);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(target_id, Some(320))
        .unwrap();
    state
        .injected_window_info
        .insert(target_id, make_test_window_info(target_id));
    state.managed_lifetime_tokens.insert(target_id, token);
    assert!(matches!(
        state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
        IpcResponse::Ok
    ));
    state
}

fn minimize_and_wait(window_id: u64) {
    let hwnd = HWND(window_id as usize as *mut _);
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
    assert!(wait_for_fixture(
        || unsafe { IsIconic(hwnd).as_bool() },
        Duration::from_secs(3),
    ));
}

#[test]
fn workspace_switch_sync_foreground_probes_marked_targets() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::workspace_switch_sync_foreground_probes_marked_targets") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    // Marked frozen non-minimized target (paused avoids mover probes).
    {
        let frozen = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 0, true, false);
        assert!(platform::mark_placement_owner_if_unresponsive(
            frozen.window_id,
            Some(frozen.token)
        )
        .unwrap());
        let probes_before = owner_probe_count();
        let (done, fired, failsafe) = frozen.spawn_failsafe_release(Duration::from_millis(1500));
        let state = switch_to_workspace_with_target(frozen.window_id, frozen.token, true);
        done.store(true, Ordering::SeqCst);
        failsafe.join().unwrap();
        let probes_after = owner_probe_count();
        assert_eq!(state.previous_focused_hwnd, Some(frozen.window_id));
        assert!(
            !fired.load(Ordering::SeqCst),
            "marked frozen non-minimized target blocked workspace switch until failsafe release"
        );
        assert!(
            frozen.control.pump_paused.load(Ordering::SeqCst),
            "marked frozen non-minimized owner was released before workspace switch returned"
        );
        assert!(
            probes_after > probes_before,
            "marked frozen non-minimized target must be probed via set_foreground_window_if_responsive"
        );
    }

    // Marked frozen minimized target: probed, non-blocking, stays minimized.
    {
        let frozen = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 0, false, false);
        minimize_and_wait(frozen.window_id);
        frozen.pause();
        assert!(platform::mark_placement_owner_if_unresponsive(
            frozen.window_id,
            Some(frozen.token)
        )
        .unwrap());
        let probes_before = owner_probe_count();
        let (done, fired, failsafe) = frozen.spawn_failsafe_release(Duration::from_millis(1500));
        let _state = switch_to_workspace_with_target(frozen.window_id, frozen.token, false);
        done.store(true, Ordering::SeqCst);
        failsafe.join().unwrap();
        let probes_after = owner_probe_count();
        assert!(
            !fired.load(Ordering::SeqCst),
            "marked frozen minimized target blocked workspace switch until failsafe release"
        );
        assert!(frozen.control.pump_paused.load(Ordering::SeqCst));
        assert!(
            probes_after > probes_before,
            "marked frozen minimized target must be probed via set_foreground_window_if_responsive"
        );
        assert!(
            unsafe { IsIconic(HWND(frozen.window_id as usize as *mut _)).as_bool() },
            "marked frozen minimized target must not be restored"
        );
    }

    // Marked slow responsive minimized target: probed, restores.
    {
        let slow = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 5, true, false);
        assert!(
            platform::mark_placement_owner_if_unresponsive(slow.window_id, Some(slow.token))
                .unwrap()
        );
        slow.resume();
        minimize_and_wait(slow.window_id);
        slow.control.null_probes.store(0, Ordering::SeqCst);
        let probes_before = owner_probe_count();
        let _state = switch_to_workspace_with_target(slow.window_id, slow.token, false);
        let probes_after = owner_probe_count();
        assert!(
            probes_after > probes_before && slow.control.null_probes.load(Ordering::SeqCst) >= 1,
            "marked slow responsive target must be probed via set_foreground_window_if_responsive"
        );
        assert!(
            !unsafe { IsIconic(HWND(slow.window_id as usize as *mut _)).as_bool() },
            "marked slow responsive minimized target should restore after answering probe"
        );
    }
}

// Separate process because two SW_RESTORE foreground attempts leave CloseDesktop busy.
#[test]
fn workspace_switch_sync_foreground_unmarked_probes_and_restores() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::workspace_switch_sync_foreground_unmarked_probes_and_restores") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let unmarked = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 5, false, false);
    assert!(!platform::is_marked_placement_owner(unmarked.window_id));
    minimize_and_wait(unmarked.window_id);
    unmarked.control.null_probes.store(0, Ordering::SeqCst);
    let probes_before = owner_probe_count();
    let _state = switch_to_workspace_with_target(unmarked.window_id, unmarked.token, false);
    let probes_after = owner_probe_count();
    assert!(
        probes_after > probes_before && unmarked.control.null_probes.load(Ordering::SeqCst) >= 1,
        "unmarked target must be probed before focus calls"
    );
    assert!(
        !unsafe { IsIconic(HWND(unmarked.window_id as usize as *mut _)).as_bool() },
        "unmarked slow responsive minimized target should restore after answering probe"
    );
}

// Behavior: an animated workspace switch (reduce_motion = false) with nothing
// marked beforehand does not block on an unmarked frozen target, sends no
// SetForegroundWindow, BringWindowToTop, or SW_RESTORE while it does not
// answer, records pending_unresponsive_focus, retries once via the periodic
// check when it wakes while still wanted, and still restores an ~80 ms busy
// unmarked minimized window within the probe timeout.
// Regression: c5fa1a65 still called SetForegroundWindow on an unresponsive
// target, allowing Windows to emit a late activation after focus moved away.
#[test]
fn animated_workspace_switch_to_unmarked_frozen_target_does_not_block_and_slow_restores() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::animated_workspace_switch_to_unmarked_frozen_target_does_not_block_and_slow_restores") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    // Unmarked frozen non-minimized target on workspace 2.
    {
        let frozen = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 0, true, true);
        assert!(!platform::is_marked_placement_owner(frozen.window_id));
        let mut state = placement_state(&[]);
        state.reduce_motion = false;
        state.ensure_workspace_exists(1, 1);
        state.workspaces.get_mut(&1).unwrap()[1]
            .insert_window(frozen.window_id, Some(320))
            .unwrap();
        state
            .injected_window_info
            .insert(frozen.window_id, make_test_window_info(frozen.window_id));
        state
            .managed_lifetime_tokens
            .insert(frozen.window_id, frozen.token);

        let probes_before = owner_probe_count();
        let sfw_before = op_count("focus::set_foreground");
        let bwt_before = op_count("focus::bring_to_top_fallback");
        let restore_before = op_count("focus::restore_minimized");
        let (done, fired, failsafe) = frozen.spawn_failsafe_release(Duration::from_millis(1200));
        let started = Instant::now();
        let res = state.handle_command(IpcCommand::SwitchWorkspace { index: 2 });
        let elapsed = started.elapsed();
        done.store(true, Ordering::SeqCst);
        failsafe.join().unwrap();

        assert!(matches!(res, IpcResponse::Ok));
        assert!(
            !fired.load(Ordering::SeqCst),
            "animated switch to unmarked frozen target blocked until failsafe ({elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_millis(750),
            "animated switch to unmarked frozen target took too long: {elapsed:?}"
        );
        assert!(
            frozen.control.pump_paused.load(Ordering::SeqCst),
            "unmarked frozen target owner was released before switch returned"
        );
        assert!(
            owner_probe_count() > probes_before,
            "unmarked frozen target must be probed before focus"
        );
        assert_eq!(
            op_count("focus::set_foreground"),
            sfw_before,
            "SetForegroundWindow must not be sent to an unresponsive target"
        );
        assert_eq!(
            op_count("focus::bring_to_top_fallback"),
            bwt_before,
            "BringWindowToTop must be skipped for an unresponsive target"
        );
        assert_eq!(
            op_count("focus::restore_minimized"),
            restore_before,
            "SW_RESTORE must be skipped for an unresponsive target"
        );
        assert_eq!(state.previous_focused_hwnd, Some(frozen.window_id));
        assert_eq!(
            state.pending_unresponsive_focus,
            Some(crate::state::PendingUnresponsiveFocus {
                window_id: frozen.window_id,
                token: Some(frozen.token),
                scratchpad_summon: false,
                observed_foreground: None,
                probe_hwnd: frozen.window_id,
            })
        );
    }

    // Slow-but-responsive unmarked minimized target (~80 ms WM_NULL delay) on workspace 2.
    {
        let slow = TopLevelOwner::spawn(Rect::new(100, 100, 260, 180), 80, false, true);
        assert!(!platform::is_marked_placement_owner(slow.window_id));
        minimize_and_wait(slow.window_id);
        slow.control.null_probes.store(0, Ordering::SeqCst);

        let mut state = placement_state(&[]);
        state.reduce_motion = false;
        state.ensure_workspace_exists(1, 1);
        state.workspaces.get_mut(&1).unwrap()[1]
            .insert_window(slow.window_id, Some(320))
            .unwrap();
        state
            .injected_window_info
            .insert(slow.window_id, make_test_window_info(slow.window_id));
        state
            .managed_lifetime_tokens
            .insert(slow.window_id, slow.token);

        let probes_before = owner_probe_count();
        let res = state.handle_command(IpcCommand::SwitchWorkspace { index: 2 });
        assert!(matches!(res, IpcResponse::Ok));
        assert!(
            owner_probe_count() > probes_before
                && slow.control.null_probes.load(Ordering::SeqCst) >= 1,
            "slow responsive target must be probed"
        );
        assert!(
            !platform::is_marked_placement_owner(slow.window_id),
            "80 ms busy app must not be marked unresponsive"
        );
        assert!(
            !unsafe { IsIconic(HWND(slow.window_id as usize as *mut _)).as_bool() },
            "80 ms busy unmarked minimized target must still restore on animated switch"
        );
    }
}

// Separate process because multiple foreground attempts in one desktop leave CloseDesktop busy.
#[test]
fn animated_workspace_switch_to_busy_target_attempts_foreground_without_fallback() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::animated_workspace_switch_to_busy_target_attempts_foreground_without_fallback") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let busy = TopLevelOwner::spawn(Rect::new(90, 90, 260, 180), 250, false, true);
    assert!(!platform::is_marked_placement_owner(busy.window_id));
    let mut state = placement_state(&[]);
    state.reduce_motion = false;
    state.ensure_workspace_exists(1, 1);
    state.workspaces.get_mut(&1).unwrap()[1]
        .insert_window(busy.window_id, Some(320))
        .unwrap();
    state
        .injected_window_info
        .insert(busy.window_id, make_test_window_info(busy.window_id));
    state
        .managed_lifetime_tokens
        .insert(busy.window_id, busy.token);

    let probes_before = owner_probe_count();
    let sfw_before = op_count("focus::set_foreground");
    let bwt_before = op_count("focus::bring_to_top_fallback");
    let restore_before = op_count("focus::restore_minimized");
    let started = Instant::now();
    let res = state.handle_command(IpcCommand::SwitchWorkspace { index: 2 });
    let elapsed = started.elapsed();

    assert!(matches!(res, IpcResponse::Ok));
    assert!(
        elapsed < Duration::from_millis(750),
        "animated switch to 250 ms busy target took too long: {elapsed:?}"
    );
    assert!(
        owner_probe_count() > probes_before,
        "250 ms busy target must be probed before focus"
    );
    assert_eq!(
        op_count("focus::set_foreground"),
        sfw_before,
        "SetForegroundWindow must not be sent while the 250 ms busy target missed the 150 ms probe"
    );
    assert_eq!(
        op_count("focus::bring_to_top_fallback"),
        bwt_before,
        "BringWindowToTop must be skipped when the target missed the 150 ms probe"
    );
    assert_eq!(
        op_count("focus::restore_minimized"),
        restore_before,
        "SW_RESTORE must be skipped for a non-minimized target"
    );
    assert_eq!(state.previous_focused_hwnd, Some(busy.window_id));
    assert_eq!(
        state.pending_unresponsive_focus,
        Some(crate::state::PendingUnresponsiveFocus {
            window_id: busy.window_id,
            token: Some(busy.token),
            scratchpad_summon: false,
            observed_foreground: None,
            probe_hwnd: busy.window_id,
        })
    );

    // Once the busy target finishes its in-flight probe and answers again,
    // the periodic check sends one focus request and clears the pending entry.
    busy.control.null_delay_ms.store(0, Ordering::SeqCst);
    assert!(wait_for_fixture(
        || platform::window_answers_within(busy.window_id, 5),
        Duration::from_secs(2),
    ));
    let _ = crate::run_periodic_checks(&mut state);
    assert_eq!(
        op_count("focus::set_foreground"),
        sfw_before + 1,
        "periodic check should send one focus request once the busy target answers"
    );
    assert_eq!(state.pending_unresponsive_focus, None);
}

#[test]
fn workspace_switch_shown_minimized_marked_scratchpad_uses_responsive_restore() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::workspace_switch_shown_minimized_marked_scratchpad_uses_responsive_restore") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let switch_with_scratchpad = |target_id: u64, token: u64| {
        let mut state = placement_state(&[]);
        state.ensure_workspace_exists(1, 1);
        state.workspaces.get_mut(&1).unwrap()[1]
            .add_floating(target_id, Rect::new(80, 80, 260, 180))
            .unwrap();
        state
            .injected_window_info
            .insert(target_id, make_test_window_info(target_id));
        state.managed_lifetime_tokens.insert(target_id, token);
        state.scratchpad = Some(ScratchpadState {
            window_id: target_id,
            shown: true,
            saved_rect: Some(Rect::new(80, 80, 260, 180)),
            frame_insets: None,
            origin_row: 0,
            origin_column: 0,
            origin_sibling: None,
        });
        assert!(matches!(
            state.handle_command(IpcCommand::SwitchWorkspace { index: 2 }),
            IpcResponse::Ok
        ));
    };

    // Marked frozen minimized scratchpad: probed, non-blocking, stays minimized.
    {
        let frozen = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 0, false, false);
        minimize_and_wait(frozen.window_id);
        frozen.pause();
        assert!(platform::mark_placement_owner_if_unresponsive(
            frozen.window_id,
            Some(frozen.token)
        )
        .unwrap());
        let probes_before = owner_probe_count();
        let (done, fired, failsafe) = frozen.spawn_failsafe_release(Duration::from_millis(1500));
        switch_with_scratchpad(frozen.window_id, frozen.token);
        done.store(true, Ordering::SeqCst);
        failsafe.join().unwrap();
        assert!(
            !fired.load(Ordering::SeqCst),
            "marked frozen minimized scratchpad blocked workspace switch until failsafe release"
        );
        assert!(frozen.control.pump_paused.load(Ordering::SeqCst));
        assert!(owner_probe_count() > probes_before);
        assert!(unsafe { IsIconic(HWND(frozen.window_id as usize as *mut _)).as_bool() });
    }

    // Marked slow responsive minimized scratchpad: probed and restored.
    {
        let slow = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 5, true, false);
        assert!(
            platform::mark_placement_owner_if_unresponsive(slow.window_id, Some(slow.token))
                .unwrap()
        );
        slow.resume();
        minimize_and_wait(slow.window_id);
        slow.control.null_probes.store(0, Ordering::SeqCst);
        let probes_before = owner_probe_count();
        switch_with_scratchpad(slow.window_id, slow.token);
        assert!(
            owner_probe_count() > probes_before
                && slow.control.null_probes.load(Ordering::SeqCst) >= 1
        );
        assert!(!unsafe { IsIconic(HWND(slow.window_id as usize as *mut _)).as_bool() });
    }

    // Marked mismatched-token scratchpad: rejected before probing or restoring.
    {
        let replaced = TopLevelOwner::spawn(Rect::new(80, 80, 260, 180), 5, true, false);
        let stale_token = replaced.token;
        assert!(platform::mark_placement_owner_if_unresponsive(
            replaced.window_id,
            Some(stale_token)
        )
        .unwrap());
        replaced.resume();
        let live_token = platform::stamp_managed_lifetime_token(replaced.window_id).unwrap();
        assert_ne!(live_token, stale_token);
        minimize_and_wait(replaced.window_id);
        replaced.control.null_probes.store(0, Ordering::SeqCst);
        let probes_before = owner_probe_count();
        switch_with_scratchpad(replaced.window_id, stale_token);
        assert_eq!(
            owner_probe_count(),
            probes_before,
            "mismatched-token marked scratchpad must be skipped before probing"
        );
        assert_eq!(replaced.control.null_probes.load(Ordering::SeqCst), 0);
        assert!(
            unsafe { IsIconic(HWND(replaced.window_id as usize as *mut _)).as_bool() },
            "mismatched-token marked scratchpad must not be restored"
        );
    }
}

fn assert_orderly_quit_handles_frozen_slow_and_replaced(
    label: &str,
    build_state: impl Fn(&[(u64, u64)]) -> AppState,
) {
    let primary = platform::get_primary_monitor().unwrap();
    let expected = (primary.work_area.x, primary.work_area.y);
    let sentinel = platform::MOVE_OFFSCREEN_SENTINEL_COORD;
    let sentinel_rect = Rect::new(sentinel, sentinel, 200, 150);

    // Non-discoverable fixture avoids same-process WM_GETTEXTLENGTH blocking in enumerate_windows.
    {
        let frozen = TopLevelOwner::spawn(sentinel_rect, 0, true, false);
        let probes_before = owner_probe_count();
        let (done, fired, failsafe) = frozen.spawn_failsafe_release(Duration::from_millis(1500));
        run_orderly_quit_recovery(build_state(&[(frozen.window_id, frozen.token)]));
        done.store(true, Ordering::SeqCst);
        failsafe.join().unwrap();
        let probes_after = owner_probe_count();
        assert!(
            !fired.load(Ordering::SeqCst),
            "unmarked frozen {label} blocked orderly quit until failsafe release"
        );
        assert!(
            frozen.control.pump_paused.load(Ordering::SeqCst),
            "unmarked frozen {label} owner was released before orderly quit returned"
        );
        assert!(
            probes_after > probes_before,
            "{label} must go through the bounded lifetime-checked managed restore path"
        );

        frozen.resume();
        assert!(
            wait_for_fixture(
                || platform::get_window_chrome_rect(frozen.window_id)
                    .is_some_and(|r| (r.x, r.y) == expected),
                Duration::from_secs(3),
            ),
            "frozen {label} did not land on-screen after wake"
        );
    }

    // Slow responsive control: probed via bounded managed restore, restores unmarked.
    {
        let slow = TopLevelOwner::spawn(sentinel_rect, 5, false, false);
        let probes_before = owner_probe_count();
        run_orderly_quit_recovery(build_state(&[(slow.window_id, slow.token)]));
        let probes_after = owner_probe_count();
        assert!(
            probes_after > probes_before && slow.control.null_probes.load(Ordering::SeqCst) >= 1,
            "slow responsive {label} must be probed by bounded managed restore"
        );
        assert!(
            !platform::is_marked_placement_owner(slow.window_id),
            "slow responsive {label} must not be marked"
        );
        assert!(
            wait_for_fixture(
                || platform::get_window_chrome_rect(slow.window_id)
                    .is_some_and(|r| (r.x, r.y) == expected),
                Duration::from_secs(3),
            ),
            "slow responsive {label} was not restored to work area"
        );
    }

    // Discoverable stale-token replacement: excluded from managed and unmanaged sweeps.
    {
        let replaced = TopLevelOwner::spawn(sentinel_rect, 0, false, true);
        let stale_token = replaced.token;
        let live_token = platform::stamp_managed_lifetime_token(replaced.window_id).unwrap();
        assert_ne!(live_token, stale_token);
        let mut state = build_state(&[(replaced.window_id, stale_token)]);
        state.injected_live_hwnds.insert(replaced.window_id);
        state
            .injected_managed_tokens
            .insert(replaced.window_id, live_token);
        run_orderly_quit_recovery(state);
        assert_eq!(
            platform::get_window_chrome_rect(replaced.window_id),
            Some(sentinel_rect),
            "replaced {label} handle must not be restored via managed or unmanaged sweep"
        );
    }
}

#[test]
fn orderly_quit_restores_hidden_scratchpad_with_bounded_lifetime_without_blocking() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::orderly_quit_restores_hidden_scratchpad_with_bounded_lifetime_without_blocking") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    assert_orderly_quit_handles_frozen_slow_and_replaced("hidden scratchpad", |entries| {
        let (window_id, token) = entries[0];
        let mut state = placement_state(&[]);
        state.managed_lifetime_tokens.insert(window_id, token);
        state.scratchpad = Some(ScratchpadState {
            window_id,
            shown: false,
            saved_rect: Some(Rect::new(100, 100, 200, 150)),
            frame_insets: None,
            origin_row: 0,
            origin_column: 0,
            origin_sibling: None,
        });
        state
    });
}

#[test]
fn orderly_quit_restores_stashed_monitor_windows_with_bounded_lifetime_without_blocking() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::orderly_quit_restores_stashed_monitor_windows_with_bounded_lifetime_without_blocking") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    assert_orderly_quit_handles_frozen_slow_and_replaced("stashed window", |entries| {
        let mut state = placement_state(&[]);
        let mut ws = Workspace::new();
        for &(wid, token) in entries {
            ws.insert_window(wid, Some(200)).unwrap();
            state.managed_lifetime_tokens.insert(wid, token);
        }
        state.stashed_monitor_layouts.insert(
            "DISPLAY2".to_string(),
            StashedMonitorLayout {
                device_name: Some("DISPLAY2".to_string()),
                monitor_path: None,
                workspaces: vec![ws],
                active_workspace: 0,
                source_viewport_width: 800,
            },
        );
        state
    });
}

#[test]
fn strip_minimized_restore_refuses_frozen_owner_without_late_restore() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::strip_minimized_restore_refuses_frozen_owner_without_late_restore") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let frozen = TopLevelOwner::spawn(Rect::new(100, 100, 300, 200), 0, false, true);
    let frozen_hwnd = HWND(frozen.window_id as *mut _);
    let mut state = placement_state(&[]);
    state.config.overview.layout = crate::config::OverviewLayout::Strip;
    state.ensure_workspace_exists(1, 0);
    let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
    ws.insert_window(frozen.window_id, Some(320)).unwrap();
    ws.mark_minimized(frozen.window_id);
    state
        .injected_window_info
        .insert(frozen.window_id, make_test_window_info(frozen.window_id));
    state
        .managed_lifetime_tokens
        .insert(frozen.window_id, frozen.token);
    state.show_overview();
    assert!(state.overview_open);

    minimize_and_wait(frozen.window_id);
    frozen.pause();

    let sync_before = op_count("focus::restore_no_activate");
    let async_before = op_count("focus::restore_minimized_async");
    let (done, fired, failsafe) = frozen.spawn_failsafe_release(Duration::from_millis(1500));
    let handled = state.handle_strip_event(
        platform::overview::OverviewEvent::ActivateWindow(frozen.window_id),
        0,
        |_| true,
    );
    done.store(true, Ordering::SeqCst);
    failsafe.join().unwrap();
    assert!(handled);
    assert!(
        !fired.load(Ordering::SeqCst),
        "handle_strip_event(ActivateWindow) blocked on frozen minimized owner until failsafe"
    );
    assert_eq!(op_count("focus::restore_no_activate"), sync_before);
    assert_eq!(op_count("focus::restore_minimized_async"), async_before);
    assert!(state.overview_open);
    assert!(state.workspaces[&1][0].is_minimized(frozen.window_id));

    // Unpausing must not trigger a queued late restore.
    frozen.resume();
    thread::sleep(Duration::from_millis(50));
    assert!(unsafe { IsIconic(frozen_hwnd).as_bool() });

    // Responsive minimized owner restores via ShowWindowAsync through handle_strip_event.
    let sync_before = op_count("focus::restore_no_activate");
    let async_before = op_count("focus::restore_minimized_async");
    assert!(state.handle_strip_event(
        platform::overview::OverviewEvent::ActivateWindow(frozen.window_id),
        0,
        |_| true,
    ));
    assert_eq!(op_count("focus::restore_no_activate"), sync_before);
    assert!(op_count("focus::restore_minimized_async") > async_before);
    assert!(!unsafe { IsIconic(frozen_hwnd).as_bool() });
    assert!(!state.overview_open);
    assert!(!state.workspaces[&1][0].is_minimized(frozen.window_id));

    // Marked unresponsive owner skips WM_NULL probe and posts nothing.
    state.workspaces.get_mut(&1).unwrap()[0].mark_minimized(frozen.window_id);
    state.show_overview();
    assert!(state.overview_open);
    minimize_and_wait(frozen.window_id);
    frozen.pause();
    assert!(
        platform::mark_placement_owner_if_unresponsive(frozen.window_id, Some(frozen.token))
            .unwrap()
    );
    let probes_before = owner_probe_count();
    let async_before = op_count("focus::restore_minimized_async");
    let (done, fired, failsafe) = frozen.spawn_failsafe_release(Duration::from_millis(1500));
    assert!(state.handle_strip_event(
        platform::overview::OverviewEvent::ActivateWindow(frozen.window_id),
        0,
        |_| true,
    ));
    done.store(true, Ordering::SeqCst);
    failsafe.join().unwrap();
    assert!(!fired.load(Ordering::SeqCst));
    assert_eq!(owner_probe_count(), probes_before);
    assert_eq!(op_count("focus::restore_minimized_async"), async_before);
    assert!(state.overview_open);
    assert!(state.workspaces[&1][0].is_minimized(frozen.window_id));
}

#[test]
fn strip_open_select_and_close_with_frozen_window_preserves_retry() {
    if run_in_placement_test_process("tests::display_change_regression::frozen_focus_and_quit::strip_open_select_and_close_with_frozen_window_preserves_retry") {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    assert_private_desktop();

    let frozen = TopLevelOwner::spawn(Rect::new(100, 100, 300, 200), 0, false, true);
    let mut state = placement_state(&[]);
    state.ensure_workspace_exists(1, 0);
    state.workspaces.get_mut(&1).unwrap()[0]
        .insert_window(frozen.window_id, Some(320))
        .unwrap();
    state
        .injected_window_info
        .insert(frozen.window_id, make_test_window_info(frozen.window_id));
    state
        .managed_lifetime_tokens
        .insert(frozen.window_id, frozen.token);
    let placeholder = platform::focus_placeholder::FocusPlaceholder::new().unwrap();
    let placeholder_id = placeholder.window_id();
    state.focus_placeholder = Some(placeholder);
    state.config.overview.layout = crate::config::OverviewLayout::Strip;
    state.previous_focused_hwnd = Some(frozen.window_id);
    let overlay_id = state.strip_window_id().unwrap();
    state.injected_foreground_hwnd = Some(Some(overlay_id));
    frozen.pause();

    let start = Instant::now();
    state.show_overview();
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(state.overview_open);
    assert!(state.pending_unresponsive_focus.is_none());

    state.activate_overview_window(frozen.window_id);
    assert!(state.pending_unresponsive_focus.is_none());

    state.close_strip(false);
    assert!(!state.overview_open);
    let pending = state
        .pending_unresponsive_focus
        .expect("closing strip onto frozen window should retain pending retry");
    assert_eq!(pending.window_id, frozen.window_id);
    assert_eq!(pending.observed_foreground, Some(placeholder_id));
    assert!(!state.foreground_release_requests.is_empty());

    // Actual retry runs once foreground sits on our placeholder and target answers.
    let mut retried = Vec::new();
    let did_retry = state.retry_pending_unresponsive_focus_with(
        || Some(placeholder_id),
        |probe| probe == frozen.window_id,
        |_, wid| retried.push(wid),
    );
    assert!(did_retry);
    assert_eq!(retried, [frozen.window_id]);

    // An unrelated interrupter keeps foreground and is not handed to placeholder.
    state.foreground_release_requests.clear();
    state.injected_foreground_hwnd = Some(Some(999_999));
    state.show_overview();
    state.close_strip(false);
    assert!(state.foreground_release_requests.is_empty());
    let pending = state
        .pending_unresponsive_focus
        .expect("pending retry recorded");
    assert_eq!(pending.observed_foreground, Some(999_999));
}
