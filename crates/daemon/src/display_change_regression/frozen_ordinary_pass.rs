use super::*;
use leopardwm_platform_win32 as platform;
use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_NULL};

#[derive(Clone, Copy, Debug)]
enum FrozenRole {
    Floating,
    Tiled,
    VisibleTab,
}

fn paused_owner(rect: Rect) -> PlacementOwner {
    let owner = PlacementOwner::spawn_with_message_mode(rect, 0, false, true);
    owner.control.pause_pump.store(true, Ordering::SeqCst);
    assert!(wait_for_fixture(
        || owner.control.pump_paused.load(Ordering::SeqCst),
        Duration::from_secs(3),
    ));
    owner
}

fn spawn_failsafe_release(
    control: Arc<MoveControl>,
    timeout: Duration,
) -> (Arc<AtomicBool>, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let done = Arc::new(AtomicBool::new(false));
    let fired = Arc::new(AtomicBool::new(false));
    let thread_done = Arc::clone(&done);
    let thread_fired = Arc::clone(&fired);
    let handle = thread::spawn(move || {
        let deadline = Instant::now() + timeout;
        while !thread_done.load(Ordering::SeqCst) {
            if Instant::now() >= deadline {
                thread_fired.store(true, Ordering::SeqCst);
                control.release();
                return;
            }
            thread::sleep(Duration::from_millis(5));
        }
    });
    (done, fired, handle)
}

fn layout_target(state: &AppState, window_id: u64) -> Rect {
    state.workspaces[&1][0]
        .compute_placements_animated(state.layout_viewport(1))
        .into_iter()
        .find(|p| p.window_id == window_id)
        .unwrap()
        .rect
}

// An ordinary non-animated apply_layout must not block on an unmarked frozen
// visible window (floating, tiled, or visible tab), must land its healthy peer
// synchronously, and must finish the frozen window via periodic checks on wake.
#[test]
fn ordinary_apply_layout_does_not_block_on_unmarked_frozen_window() {
    if run_in_placement_test_process(
        "tests::display_change_regression::frozen_ordinary_pass::ordinary_apply_layout_does_not_block_on_unmarked_frozen_window",
    ) {
        return;
    }
    let _desktop = FixtureDesktop::enter();

    for role in [
        FrozenRole::Floating,
        FrozenRole::Tiled,
        FrozenRole::VisibleTab,
    ] {
        let healthy = PlacementOwner::spawn_at(Rect::new(10, 10, 200, 150));
        healthy.resume();
        let frozen_initial = Rect::new(50, 50, 180, 120);
        let frozen = paused_owner(frozen_initial);
        let hidden_tab = matches!(role, FrozenRole::VisibleTab).then(|| {
            let hidden = PlacementOwner::spawn_at(Rect::new(20, 20, 180, 120));
            hidden.resume();
            hidden
        });
        assert!(!platform::is_marked_placement_owner(frozen.window_id));

        let mut state = match role {
            FrozenRole::Floating => {
                let mut state = placement_state(&[healthy.window_id]);
                state.workspaces.get_mut(&1).unwrap()[0]
                    .add_floating(frozen.window_id, Rect::new(380, 60, 240, 180))
                    .unwrap();
                state
                    .injected_window_info
                    .insert(frozen.window_id, make_test_window_info(frozen.window_id));
                state
            }
            FrozenRole::Tiled => placement_state(&[healthy.window_id, frozen.window_id]),
            FrozenRole::VisibleTab => {
                let hidden = hidden_tab.as_ref().unwrap();
                let mut state = placement_state(&[healthy.window_id, frozen.window_id]);
                let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
                ws.insert_window_in_column(hidden.window_id, 1).unwrap();
                ws.set_focus(1, 0).unwrap();
                assert!(ws.toggle_focused_column_tabbed_mode());
                state
                    .injected_window_info
                    .insert(hidden.window_id, make_test_window_info(hidden.window_id));
                state
            }
        };

        let placements =
            state.workspaces[&1][0].compute_placements_animated(state.layout_viewport(1));
        assert_eq!(
            placements
                .iter()
                .find(|p| p.window_id == frozen.window_id)
                .unwrap()
                .visibility,
            Visibility::Visible,
            "frozen fixture must be visible for role {role:?}"
        );
        let healthy_target = layout_target(&state, healthy.window_id);
        let frozen_target = layout_target(&state, frozen.window_id);
        assert_ne!(
            platform::get_window_chrome_rect(healthy.window_id),
            Some(healthy_target),
            "healthy window should start away from its target for role {role:?}"
        );

        // The landing's DwmFlush can take several seconds when these tests run together on a busy
        // compositor; 10 s does not weaken the test because the product's own 5 s layout limit
        // fails state.apply_layout().unwrap() if a frozen owner is not noticed.
        let (done, fired, failsafe) =
            spawn_failsafe_release(Arc::clone(&frozen.control), Duration::from_secs(10));
        state.apply_layout().unwrap();
        let failsafe_fired = fired.load(Ordering::SeqCst);
        let still_paused = frozen.control.pump_paused.load(Ordering::SeqCst);
        done.store(true, Ordering::SeqCst);
        failsafe.join().unwrap();

        assert!(
            !failsafe_fired,
            "ordinary apply_layout blocked on unmarked frozen {role:?} window until failsafe"
        );
        assert!(
            still_paused,
            "unmarked frozen {role:?} owner was released before apply_layout returned"
        );
        assert!(!state.paused, "tiling paused for role {role:?}");
        assert_eq!(
            platform::get_window_chrome_rect(healthy.window_id),
            Some(healthy_target),
            "healthy peer did not land synchronously for role {role:?}"
        );
        assert!(
            state
                .last_physical_presentations
                .get(&healthy.window_id)
                .is_some_and(|p| p.confirmed),
            "healthy peer presentation was not confirmed on return for role {role:?}"
        );
        assert!(
            state.deferred_physical_landings.contains(&frozen.window_id),
            "frozen {role:?} window missing from deferred_physical_landings"
        );
        assert!(!platform::is_marked_placement_owner(frozen.window_id));

        frozen.control.release();
        frozen.resume();
        assert!(
            wait_for_fixture(
                || {
                    let _ = drive_periodic_checks(&mut state);
                    platform::get_window_chrome_rect(frozen.window_id) == Some(frozen_target)
                        && state
                            .last_physical_presentations
                            .get(&frozen.window_id)
                            .is_some_and(|p| p.confirmed)
                        && !state.deferred_physical_landings.contains(&frozen.window_id)
                },
                Duration::from_secs(5),
            ),
            "frozen {role:?} window did not converge via periodic checks after wake: rect={:?} target={frozen_target:?} deferred={} confirmed={:?}",
            platform::get_window_chrome_rect(frozen.window_id),
            state.deferred_physical_landings.contains(&frozen.window_id),
            state
                .last_physical_presentations
                .get(&frozen.window_id)
                .map(|p| p.confirmed),
        );
        assert!(!platform::is_marked_placement_owner(frozen.window_id));
    }
}

struct SlowNullControl {
    delay_once: AtomicBool,
    delay_ms: u64,
}

unsafe extern "system" fn slow_null_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WM_NULL {
        let ptr = GetPropW(hwnd, w!("LeopardWMSlowNullControl")).0;
        if !ptr.is_null() {
            let control = &*(ptr as *const SlowNullControl);
            if control.delay_once.swap(false, Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(control.delay_ms));
            }
        }
        return LRESULT(0);
    }
    DefWindowProcW(hwnd, message, wparam, lparam)
}

struct SlowNullOwner {
    window_id: u64,
    thread_id: u32,
    join: Option<thread::JoinHandle<()>>,
}

impl SlowNullOwner {
    fn spawn(rect: Rect, delay_ms: u64) -> Self {
        let control = Arc::new(SlowNullControl {
            delay_once: AtomicBool::new(true),
            delay_ms,
        });
        let thread_control = Arc::clone(&control);
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) } as usize;
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = thread::spawn(move || unsafe {
            assert_ne!(SetThreadDesktop(desktop as *mut _), 0);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("slow null fixture"),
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
                w!("LeopardWMSlowNullControl"),
                Some(HANDLE(Arc::as_ptr(&thread_control) as *mut _)),
            )
            .unwrap();
            SetWindowLongPtrW(hwnd, GWLP_WNDPROC, slow_null_proc as *const () as isize);
            ready_tx
                .send((hwnd.0 as usize as u64, GetCurrentThreadId()))
                .unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
            drop(thread_control);
        });
        let (window_id, thread_id) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        Self {
            window_id,
            thread_id,
            join: Some(join),
        }
    }
}

impl Drop for SlowNullOwner {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(join) = self.join.take() {
            join.join().unwrap();
        }
    }
}

// A slow but responsive owner that answers just after the 100 ms probe timeout
// following an animation frame must converge at its exact target and stay unmarked.
#[test]
fn slow_responsive_owner_after_animation_frame_lands_unmarked() {
    if run_in_placement_test_process(
        "tests::display_change_regression::frozen_ordinary_pass::slow_responsive_owner_after_animation_frame_lands_unmarked",
    ) {
        return;
    }
    let _desktop = FixtureDesktop::enter();
    let healthy = PlacementOwner::spawn_at(Rect::new(10, 10, 200, 150));
    healthy.resume();
    let slow = SlowNullOwner::spawn(Rect::new(50, 50, 180, 120), 150);

    let mut state = placement_state(&[healthy.window_id, slow.window_id]);
    let placements = state.workspaces[&1][0].compute_placements_animated(state.layout_viewport(1));
    let slow_target = layout_target(&state, slow.window_id);

    // Seed an ASYNC_POSITIONS record with wait_for_owner = false from an animation frame.
    let mut cache = platform::PlacementCache::new();
    platform::apply_placements(&placements, &state.platform_config, Some(&mut cache), false)
        .unwrap();
    thread::sleep(Duration::from_millis(270));

    state.apply_layout().unwrap();
    assert!(!state.paused);
    assert!(!platform::is_marked_placement_owner(slow.window_id));

    assert!(
        wait_for_fixture(
            || {
                let _ = drive_periodic_checks(&mut state);
                platform::get_window_chrome_rect(slow.window_id) == Some(slow_target)
                    && state
                        .last_physical_presentations
                        .get(&slow.window_id)
                        .is_some_and(|p| p.confirmed)
                    && !state.deferred_physical_landings.contains(&slow.window_id)
            },
            Duration::from_secs(5),
        ),
        "slow owner did not converge unmarked: rect={:?} target={slow_target:?} deferred={} confirmed={:?} marked={}",
        platform::get_window_chrome_rect(slow.window_id),
        state.deferred_physical_landings.contains(&slow.window_id),
        state
            .last_physical_presentations
            .get(&slow.window_id)
            .map(|p| p.confirmed),
        platform::is_marked_placement_owner(slow.window_id),
    );
    assert!(!platform::is_marked_placement_owner(slow.window_id));
}
