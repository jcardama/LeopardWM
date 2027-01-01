use super::*;
use leopardwm_platform_win32::{self as platform};
use windows::core::BOOL;
use windows::Win32::Foundation::TRUE;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongW, GetWindowThreadProcessId, SetWindowPos,
    ShowWindow, GWL_STYLE, GW_HWNDPREV, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_NOZORDER, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WS_VISIBLE,
};

fn assert_private_desktop() {
    assert!(
        test_desktop::on_private_desktop(),
        "focus_border_zorder test must run on a private test desktop, not Default"
    );
}

fn find_own_overlay_window(expected_class: &str) -> u64 {
    struct Search {
        expected_class: Vec<u16>,
        pid: u32,
        matches: Vec<u64>,
    }

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = &mut *(lparam.0 as *mut Search);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != search.pid {
            return TRUE;
        }
        let mut buf = [0u16; 128];
        let len = GetClassNameW(hwnd, &mut buf) as usize;
        if len > 0 && buf[..len] == search.expected_class[..] {
            search.matches.push(hwnd.0 as usize as u64);
        }
        TRUE
    }

    let mut search = Search {
        expected_class: expected_class.encode_utf16().collect(),
        pid: std::process::id(),
        matches: Vec::new(),
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut search as *mut Search as isize));
    }
    assert_eq!(
        search.matches.len(),
        1,
        "expected exactly one {expected_class} window in pid {}, found {:?}",
        search.pid,
        search.matches
    );
    search.matches[0]
}

struct FixtureWindow {
    window_id: u64,
    thread_id: u32,
    raised_on_focus: Arc<AtomicBool>,
    join: Option<thread::JoinHandle<()>>,
}

unsafe fn raise_to_top_of_normal_band(hwnd: HWND) {
    let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
    let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, flags);
}

unsafe extern "system" fn fixture_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_WINDOWPOSCHANGING {
        let ptr = GetPropW(hwnd, w!("LeopardWMBorderFixtureRaise")).0;
        if !ptr.is_null() {
            let wp = &mut *(lparam.0 as *mut WINDOWPOS);
            if wp.flags.0 & SWP_NOACTIVATE.0 == 0 && wp.flags.0 & SWP_NOZORDER.0 == 0 {
                let raised = &*(ptr as *const AtomicBool);
                if !raised.swap(true, Ordering::SeqCst) {
                    // Inactive fixture desktops clamp activation z-order writes;
                    // raise synchronously to the top of the normal band and keep
                    // the outer clamped call from reverting it.
                    wp.flags |= SWP_NOZORDER;
                    raise_to_top_of_normal_band(hwnd);
                }
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

impl FixtureWindow {
    fn spawn(rect: Rect) -> Self {
        Self::spawn_inner(rect, false)
    }

    fn spawn_raising_on_activate(rect: Rect) -> Self {
        Self::spawn_inner(rect, true)
    }

    fn spawn_inner(rect: Rect, raise_on_activate: bool) -> Self {
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) } as usize;
        let raised_on_focus = Arc::new(AtomicBool::new(false));
        let thread_raised = Arc::clone(&raised_on_focus);
        let (ready_tx, ready_rx) = mpsc::channel();
        let join = thread::spawn(move || unsafe {
            assert_ne!(SetThreadDesktop(desktop as *mut _), 0);
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("focus border z-order fixture"),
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
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            if raise_on_activate {
                SetPropW(
                    hwnd,
                    w!("LeopardWMBorderFixtureRaise"),
                    Some(HANDLE(Arc::as_ptr(&thread_raised) as *mut _)),
                )
                .unwrap();
                SetWindowLongPtrW(
                    hwnd,
                    GWLP_WNDPROC,
                    fixture_window_proc as *const () as isize,
                );
            }
            ready_tx
                .send((hwnd.0 as usize as u64, GetCurrentThreadId()))
                .unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
        });
        let (window_id, thread_id) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        Self {
            window_id,
            thread_id,
            raised_on_focus,
            join: Some(join),
        }
    }

    fn raise_to_top(&self) {
        let hwnd = HWND(self.window_id as usize as *mut _);
        unsafe {
            raise_to_top_of_normal_band(hwnd);
        }
    }
}

impl Drop for FixtureWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        self.join.take().unwrap().join().unwrap();
    }
}

fn window_above(window_id: u64) -> Option<u64> {
    let hwnd = HWND(window_id as usize as *mut _);
    unsafe {
        match GetWindow(hwnd, GW_HWNDPREV) {
            Ok(prev) if !prev.is_invalid() => Some(prev.0 as usize as u64),
            _ => None,
        }
    }
}

fn is_above(upper: u64, lower: u64) -> bool {
    let mut cur = window_above(lower);
    let mut steps = 0;
    while let Some(id) = cur {
        if id == upper {
            return true;
        }
        cur = window_above(id);
        steps += 1;
        if steps > 1024 {
            return false;
        }
    }
    false
}

fn is_visible(window_id: u64) -> bool {
    let hwnd = HWND(window_id as usize as *mut _);
    unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 }
}

fn border_state(window_ids: &[u64]) -> (AppState, u64) {
    let mut state = placement_state(window_ids);
    state.config.appearance.active_border = true;
    state.config.appearance.active_border_width = 2;
    let frame =
        platform::border::BorderFrame::new().expect("BorderFrame::new on private test desktop");
    let border_hwnd = find_own_overlay_window("LeopardWMBorderFrame");
    state.border_frame = Some(frame);
    (state, border_hwnd)
}

fn count_border_or_render_ops(snap: &platform::window_ops::WindowOpsSnapshot) -> (u64, u64) {
    let swp = snap
        .sites
        .iter()
        .filter(|s| s.api == "SetWindowPos")
        .map(|s| s.counters.raw_api_calls)
        .sum();
    let other = snap
        .sites
        .iter()
        .filter(|s| s.api == "UpdateLayeredWindow" || s.api == "ShowWindowAsync")
        .map(|s| s.counters.raw_api_calls)
        .sum();
    (swp, other)
}

#[test]
fn sync_foreground_window_stacks_border_above_newly_raised_target() {
    if run_in_placement_test_process(
        "tests::display_change_regression::focus_border_zorder::sync_foreground_window_stacks_border_above_newly_raised_target",
    ) {
        return;
    }
    assert_private_desktop();
    let target = FixtureWindow::spawn_raising_on_activate(Rect::new(40, 40, 320, 240));
    let other = FixtureWindow::spawn(Rect::new(100, 80, 320, 240));

    let (mut state, border_hwnd) = border_state(&[target.window_id, other.window_id]);
    // Place `other` above `target` so `target` starts behind it.
    other.raise_to_top();
    assert!(
        is_above(other.window_id, target.window_id),
        "setup must start with `target` behind `other`"
    );
    target.raised_on_focus.store(false, Ordering::SeqCst);

    state.workspaces.get_mut(&1).unwrap()[0]
        .focus_window(target.window_id)
        .unwrap();
    state.sync_foreground_window();

    assert!(
        target.raised_on_focus.load(Ordering::SeqCst),
        "sync_foreground_window must attempt a foreground raise on `target`"
    );
    assert!(
        wait_for_fixture(
            || is_above(target.window_id, other.window_id),
            Duration::from_secs(2),
        ),
        "sync_foreground_window must raise `target` above `other`"
    );
    assert!(
        wait_for_fixture(
            || window_above(target.window_id) == Some(border_hwnd),
            Duration::from_secs(2),
        ),
        "border {border_hwnd:#x} must be directly above target {:#x}, got {:?}",
        target.window_id,
        window_above(target.window_id)
    );
}

#[test]
fn focused_event_for_tracked_window_restacks_border_after_late_raise_only() {
    if run_in_placement_test_process(
        "tests::display_change_regression::focus_border_zorder::focused_event_for_tracked_window_restacks_border_after_late_raise_only",
    ) {
        return;
    }
    assert_private_desktop();
    let target = FixtureWindow::spawn(Rect::new(40, 40, 320, 240));
    let other = FixtureWindow::spawn(Rect::new(100, 80, 320, 240));

    let (mut state, border_hwnd) = border_state(&[target.window_id, other.window_id]);
    state.workspaces.get_mut(&1).unwrap()[0]
        .focus_window(target.window_id)
        .unwrap();
    state.sync_foreground_window();
    assert!(wait_for_fixture(
        || window_above(target.window_id) == Some(border_hwnd),
        Duration::from_secs(2),
    ));

    // Simulate a late/asynchronous raise landing after sync_foreground_window returned.
    target.raise_to_top();
    assert_ne!(
        window_above(target.window_id),
        Some(border_hwnd),
        "setup must push border behind late-raised target"
    );

    let show_before = state.border_show_count.load(Ordering::Relaxed);
    let tab_updates_before = state.tab_strip_update_count.load(Ordering::Relaxed);
    let broadcast_before = state.last_broadcast_focused;
    let sync_targets_before = state.foreground_sync_targets.len();
    let scroll_before = state.workspaces[&1][0].scroll_offset();
    assert_eq!(state.previous_focused_hwnd, Some(target.window_id));

    state.handle_window_event(WindowEvent::Focused(target.window_id, 1_000));

    assert!(
        wait_for_fixture(
            || window_above(target.window_id) == Some(border_hwnd),
            Duration::from_secs(2),
        ),
        "Focused event for tracked window must restack border directly above target, got {:?}",
        window_above(target.window_id)
    );
    assert_eq!(
        state.border_show_count.load(Ordering::Relaxed),
        show_before,
        "restack path must not increment border_show_count"
    );
    assert_eq!(
        state.tab_strip_update_count.load(Ordering::Relaxed),
        tab_updates_before,
        "restack path must not trigger update_tab_strip"
    );
    assert_eq!(state.last_broadcast_focused, broadcast_before);
    assert_eq!(state.foreground_sync_targets.len(), sync_targets_before);
    assert_eq!(state.workspaces[&1][0].scroll_offset(), scroll_before);

    // Second Focused event while already directly above target must perform zero Win32 ops.
    let before = count_border_or_render_ops(&platform::window_ops::snapshot());
    state.handle_window_event(WindowEvent::Focused(target.window_id, 1_010));
    let snap = platform::window_ops::snapshot();
    let after = count_border_or_render_ops(&snap);
    assert_eq!(
        (after.0 - before.0, after.1 - before.1),
        (0, 0),
        "redundant Focused event must emit zero SetWindowPos / UpdateLayeredWindow / ShowWindowAsync ops, got {:?}",
        snap.sites
    );
}

#[test]
fn focused_event_for_tracked_window_does_not_show_or_restack_when_hidden_or_deferred() {
    if run_in_placement_test_process(
        "tests::display_change_regression::focus_border_zorder::focused_event_for_tracked_window_does_not_show_or_restack_when_hidden_or_deferred",
    ) {
        return;
    }
    assert_private_desktop();
    let target = FixtureWindow::spawn(Rect::new(40, 40, 320, 240));
    let (mut state, border_hwnd) = border_state(&[target.window_id]);

    state.workspaces.get_mut(&1).unwrap()[0]
        .focus_window(target.window_id)
        .unwrap();
    state.sync_foreground_window();
    assert!(wait_for_fixture(
        || window_above(target.window_id) == Some(border_hwnd) && is_visible(border_hwnd),
        Duration::from_secs(2),
    ));

    let assert_no_restack = |state: &mut AppState,
                             label: &str,
                             event_ms: u32,
                             expect_visible: bool| {
        assert_eq!(
            is_visible(border_hwnd),
            expect_visible,
            "{label}: unexpected border visibility before Focused event"
        );
        target.raise_to_top();
        assert_ne!(window_above(target.window_id), Some(border_hwnd));
        let before = count_border_or_render_ops(&platform::window_ops::snapshot());
        state.handle_window_event(WindowEvent::Focused(target.window_id, event_ms));
        let after = count_border_or_render_ops(&platform::window_ops::snapshot());
        assert_eq!(
            (after.0 - before.0, after.1 - before.1),
            (0, 0),
            "{label}: Focused event must not emit SetWindowPos / UpdateLayeredWindow / ShowWindowAsync ops"
        );
        assert_ne!(
            window_above(target.window_id),
            Some(border_hwnd),
            "{label}: Focused event must not restack border above target"
        );
        assert_eq!(
            is_visible(border_hwnd),
            expect_visible,
            "{label}: Focused event must preserve border visibility"
        );
    };

    // Paused: keep the border visible so overlays_deferred() is what blocks restacking.
    state.paused = true;
    assert_no_restack(&mut state, "paused", 2_000, true);
    state.paused = false;

    // Strip overview open with target still foreground so strip_ignores_focus_of()
    // lets the event reach the tracked-focus branch while overlays_deferred() guards it.
    state.config.overview.layout = crate::config::OverviewLayout::Strip;
    state.injected_foreground_hwnd = Some(Some(target.window_id));
    state.toggle_overview();
    assert!(state.open_strip.is_some());
    assert_no_restack(&mut state, "open_strip", 2_010, true);
    state.toggle_overview();
    assert!(state.open_strip.is_none());
    assert!(wait_for_fixture(
        || window_above(target.window_id) == Some(border_hwnd),
        Duration::from_secs(2),
    ));
    state.injected_foreground_hwnd = None;

    // Deferred workspace-switch slide: keep the border visible so overlays_deferred() guards it.
    state.layout_transition = Some(LayoutTransition {
        start_rects: HashMap::new(),
        exit_rects: HashMap::new(),
        exit_provenance: HashMap::new(),
        elapsed_ms: 0,
        duration_ms: 200,
        easing: leopardwm_core_layout::Easing::Linear,
        ghosted_wids: HashSet::new(),
        suppress_landing_focus_resync: false,
        defer_focus_border: true,
        reorder_highlight_start: None,
    });
    assert_no_restack(&mut state, "defer_focus_border", 2_020, true);
    state.layout_transition = None;

    // Hidden border (workspace fullscreen): verify a hidden border is neither shown nor restacked.
    assert!(state.workspaces.get_mut(&1).unwrap()[0].toggle_fullscreen());
    state.show_border(target.window_id);
    assert!(wait_for_fixture(
        || !is_visible(border_hwnd),
        Duration::from_secs(2)
    ));
    assert_no_restack(&mut state, "fullscreen", 2_030, false);
    assert!(!state.workspaces.get_mut(&1).unwrap()[0].toggle_fullscreen());
}

#[test]
fn sync_and_focused_event_keep_tab_strip_above_border_above_target() {
    if run_in_placement_test_process(
        "tests::display_change_regression::focus_border_zorder::sync_and_focused_event_keep_tab_strip_above_border_above_target",
    ) {
        return;
    }
    assert_private_desktop();
    let target = FixtureWindow::spawn_raising_on_activate(Rect::new(40, 40, 320, 240));
    let second = FixtureWindow::spawn(Rect::new(40, 40, 320, 240));
    let other = FixtureWindow::spawn(Rect::new(100, 80, 320, 240));

    let (mut state, border_hwnd) = border_state(&[target.window_id]);
    {
        let ws = &mut state.workspaces.get_mut(&1).unwrap()[0];
        ws.insert_window_in_column(second.window_id, 0).unwrap();
        ws.column_mut(0).unwrap().set_tabbed(0);
        ws.focus_window(target.window_id).unwrap();
    }
    state
        .injected_window_info
        .insert(second.window_id, make_test_window_info(second.window_id));
    let (tx, _rx) = mpsc::channel();
    state.tab_strip_action_tx = Some(tx);

    // Start with `other` above `target` so sync raises `target`.
    other.raise_to_top();
    assert!(is_above(other.window_id, target.window_id));
    target.raised_on_focus.store(false, Ordering::SeqCst);

    state.sync_foreground_window();
    assert!(
        state.tab_strip_overlays.contains_key(&(1, 0, 0, 0)),
        "tab strip overlay must be created for tabbed column"
    );
    let tab_strip_hwnd = find_own_overlay_window("LeopardWMTabStrip");

    assert!(
        wait_for_fixture(
            || window_above(target.window_id) == Some(border_hwnd)
                && window_above(border_hwnd) == Some(tab_strip_hwnd),
            Duration::from_secs(2),
        ),
        "after sync: expected tab_strip {tab_strip_hwnd:#x} -> border {border_hwnd:#x} -> target {:#x}, got above(target)={:?}, above(border)={:?}",
        target.window_id,
        window_above(target.window_id),
        window_above(border_hwnd),
    );

    // Simulate a late raise pushing both border and tab strip behind `target`.
    target.raise_to_top();
    assert_ne!(window_above(target.window_id), Some(border_hwnd));

    state.handle_window_event(WindowEvent::Focused(target.window_id, 3_000));

    assert!(
        wait_for_fixture(
            || window_above(target.window_id) == Some(border_hwnd)
                && window_above(border_hwnd) == Some(tab_strip_hwnd),
            Duration::from_secs(2),
        ),
        "after late raise + Focused: expected tab_strip {tab_strip_hwnd:#x} -> border {border_hwnd:#x} -> target {:#x}, got above(target)={:?}, above(border)={:?}",
        target.window_id,
        window_above(target.window_id),
        window_above(border_hwnd),
    );
}
