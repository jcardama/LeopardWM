use super::*;
use std::io::Read;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetActiveWindow, SetActiveWindow};

const CHILD_ENV: &str = "LEOPARDWM_TEST_OVERVIEW_CHILD";
const PARENT_DEADLINE: Duration = Duration::from_secs(20);
const CHILD_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const SETTLE_POLL: Duration = Duration::from_millis(10);

static HIDE_ORIG_WNDPROC: AtomicIsize = AtomicIsize::new(0);
static HIDE_ACTIVATE_SIBLING: AtomicIsize = AtomicIsize::new(0);
static HIDE_ACTIVATION_ATTEMPTED: AtomicBool = AtomicBool::new(false);
static HIDE_ACTIVATION_CONFIRMED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn activate_sibling_on_hide_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Non-interactive private desktops do not choose a new active window on
    // SW_HIDE, so trigger genuine sibling activation synchronously here as
    // Windows does on a user desktop.
    if msg == WM_WINDOWPOSCHANGED
        && (lparam.0 as *const WINDOWPOS)
            .as_ref()
            .is_some_and(|wp| (wp.flags & SWP_HIDEWINDOW).0 != 0)
        && !HIDE_ACTIVATION_ATTEMPTED.swap(true, Ordering::SeqCst)
    {
        let sibling = HWND(HIDE_ACTIVATE_SIBLING.load(Ordering::SeqCst) as *mut c_void);
        if !sibling.0.is_null() {
            let _ = SetActiveWindow(sibling);
            if GetActiveWindow() == sibling {
                HIDE_ACTIVATION_CONFIRMED.store(true, Ordering::SeqCst);
            }
        }
    }
    let orig = HIDE_ORIG_WNDPROC.load(Ordering::SeqCst);
    let orig_proc: WNDPROC = std::mem::transmute(orig);
    CallWindowProcW(orig_proc, hwnd, msg, wparam, lparam)
}

fn install_activate_sibling_on_hide(hiding: HWND, sibling: HWND) {
    HIDE_ACTIVATION_ATTEMPTED.store(false, Ordering::SeqCst);
    HIDE_ACTIVATION_CONFIRMED.store(false, Ordering::SeqCst);
    HIDE_ACTIVATE_SIBLING.store(sibling.0 as isize, Ordering::SeqCst);
    let orig = unsafe { GetWindowLongPtrW(hiding, GWLP_WNDPROC) };
    assert_ne!(orig, 0, "reading original overlay wndproc failed");
    HIDE_ORIG_WNDPROC.store(orig, Ordering::SeqCst);
    let prev = unsafe {
        SetWindowLongPtrW(
            hiding,
            GWLP_WNDPROC,
            activate_sibling_on_hide_wnd_proc as *const () as usize as isize,
        )
    };
    assert_eq!(prev, orig, "subclassing hiding overlay failed or raced");
}

fn restore_wnd_proc(hwnd: HWND) {
    let orig = HIDE_ORIG_WNDPROC.load(Ordering::SeqCst);
    if orig != 0 {
        let prev = unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, orig) };
        assert_ne!(prev, 0, "restoring original overlay wndproc failed");
    }
}

fn run_in_child_process(test_name: &str) -> bool {
    if std::env::var(CHILD_ENV).as_deref() == Ok(test_name) {
        return false;
    }
    fn drain(mut pipe: impl Read + Send + 'static) -> mpsc::Receiver<String> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            let _ = pipe.read_to_end(&mut bytes);
            let _ = tx.send(String::from_utf8_lossy(&bytes).into_owned());
        });
        rx
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test_name, "--nocapture"])
        .env(CHILD_ENV, test_name)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let stdout = drain(child.stdout.take().unwrap());
    let stderr = drain(child.stderr.take().unwrap());
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break Some(status);
        }
        if started.elapsed() >= PARENT_DEADLINE {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(SETTLE_POLL);
    };
    let stdout = stdout
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    let stderr = stderr
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    match status {
        None => panic!(
            "overview lifecycle test child exceeded its deadline: {test_name}:\n{stderr}\n{stdout}"
        ),
        Some(status) => assert!(
            status.success(),
            "overview lifecycle test child failed: {test_name}: {status}\n{stderr}\n{stdout}"
        ),
    }
    true
}

fn require_private_desktop() {
    assert!(
        crate::test_desktop::on_private_desktop(),
        "private desktop is required for real overview overlay tests"
    );
}

fn overlay_model(wid: u64, rect: Rect) -> OverviewModel {
    OverviewModel {
        backdrop: Rect::new(0, 0, rect.width, rect.height),
        background_opacity: Some(200),
        accent_bgr: DEFAULT_ACCENT_BGR,
        accent_width: 2,
        anim_ms: 0,
        easing: Easing::Linear,
        rows: vec![OverviewRow {
            workspace_index: 0,
            label: "1".to_string(),
            is_active: true,
            panel: Rect::new(10, 10, 220, 180),
            label_strip: Rect::new(10, 10, 220, 24),
            viewport: Rect::new(0, 0, 0, 0),
            cards: vec![OverviewCard {
                window_id: wid,
                title: format!("Win {wid}"),
                icon: None,
                rect: Rect::new(20, 44, 180, 130),
                from_rect: Some(Rect::new(20, 44, rect.width.min(300), rect.height.min(200))),
                tab_count: None,
                selected: true,
                live: true,
                snapshot: false,
            }],
        }],
    }
}

fn ping_ui_thread(hwnd: HWND, timeout_ms: u32) -> bool {
    let mut result = 0usize;
    let ok = unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            timeout_ms,
            Some(&mut result),
        )
    };
    ok.0 != 0
}

fn is_visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn abort_if_ui_deadlocked(overlay: OverviewOverlay, hwnd: HWND, context: &str) -> ! {
    let responsive = ping_ui_thread(hwnd, 250);
    let gate_blocked = matches!(
        OPEN_CLOSE_GATE.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    );
    let activation_attempted = HIDE_ACTIVATION_ATTEMPTED.load(Ordering::SeqCst);
    let activation_confirmed = HIDE_ACTIVATION_CONFIRMED.load(Ordering::SeqCst);
    let target = INPUT_SESSION.target();
    let overview_cycle = OVERVIEW_CYCLE.load(Ordering::SeqCst);
    let closed_cycle = CLOSED_CYCLE.load(Ordering::SeqCst);
    let sibling = HIDE_ACTIVATE_SIBLING.load(Ordering::SeqCst);
    let sib_state = state_arc(HWND(sibling as *mut c_void)).map(|shared| {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        (s.visible, s.cycle, s.anim.map(|a| a.phase))
    });
    let mut gti = GUITHREADINFO {
        cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    let _ = unsafe { GetGUIThreadInfo(overlay.thread_id, &mut gti) };
    eprintln!(
        "overview lifecycle deadlock/timeout ({context}): ui_responsive={responsive}, open_close_gate_blocked={gate_blocked}, activation_attempted={activation_attempted}, activation_confirmed={activation_confirmed}, target={target:?}, overview_cycle={overview_cycle}, closed_cycle={closed_cycle}, sibling={sibling:#x}, sib_state={sib_state:?}, active={:?}, focus={:?}",
        gti.hwndActive.0,
        gti.hwndFocus.0
    );
    // Avoid joining the stuck UI thread in Drop.
    std::mem::forget(overlay);
    std::process::exit(1);
}

fn wait_or_abort(
    overlay: OverviewOverlay,
    hwnd: HWND,
    context: &str,
    mut predicate: impl FnMut() -> bool,
) -> OverviewOverlay {
    let started = Instant::now();
    while started.elapsed() < CHILD_WAIT_TIMEOUT {
        if predicate() {
            return overlay;
        }
        std::thread::sleep(SETTLE_POLL);
    }
    abort_if_ui_deadlocked(overlay, hwnd, context);
}

fn install_fake_animatable_thumb(hwnd: HWND, wid: u64, duration_ms: u32) {
    let shared = state_arc(hwnd).expect("overlay state");
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.anim = None;
    s.model.anim_ms = duration_ms;
    s.thumbnails.insert(wid, ThumbnailHandle::fake());
}

fn finish_closing_now(hwnd: HWND) {
    let shared = state_arc(hwnd).expect("overlay state");
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let anim = s.anim.as_mut().expect("closing anim state");
    assert_eq!(anim.phase, AnimPhase::Closing);
    anim.duration_ms = 1;
    anim.started = Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or_else(Instant::now);
}

fn drain_events(rx: &mpsc::Receiver<OverviewEvent>, wait: Duration) -> Vec<OverviewEvent> {
    let mut events = Vec::new();
    let deadline = Instant::now() + wait;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match rx.recv_timeout(remaining) {
            Ok(ev) => events.push(ev),
            Err(_) => break,
        }
    }
    events
}

fn count_dismissed_for_cycle(events: &[OverviewEvent], cycle: u64) -> usize {
    events
        .iter()
        .filter(|e| matches!(e, OverviewEvent::Dismissed { cycle: c } if *c == cycle))
        .count()
}

fn run_two_overlay_close_order(active_finishes_first: bool) {
    require_private_desktop();
    let (tx, rx) = mpsc::channel();
    let overlay = OverviewOverlay::new(tx).expect("create overlay");
    let r1 = Rect::new(0, 0, 320, 240);
    let r2 = Rect::new(340, 0, 320, 240);
    overlay.show_all(
        vec![
            (1, r1, overlay_model(101, r1)),
            (2, r2, overlay_model(202, r2)),
        ],
        1,
    );
    let cycle = OVERVIEW_CYCLE.load(Ordering::SeqCst);
    let (hwnd_active, hwnd_sibling) = {
        let map = overlay.monitor_hwnds.lock().unwrap();
        (map[&1], map[&2])
    };
    let overlay = wait_or_abort(overlay, hwnd_active, "initial show", || {
        is_visible(hwnd_active)
            && is_visible(hwnd_sibling)
            && ping_ui_thread(hwnd_active, 250)
            && INPUT_SESSION.target().map(|t| t.hwnd) == Some(hwnd_active.0 as isize)
    });

    // Keep both close animations parked at k ~= 1 until we release them in the
    // requested order.
    install_fake_animatable_thumb(hwnd_active, 101, 60_000);
    install_fake_animatable_thumb(hwnd_sibling, 202, 60_000);

    user_close_all(None);
    let overlay = wait_or_abort(overlay, hwnd_active, "close armed", || {
        [hwnd_active, hwnd_sibling].into_iter().all(|h| {
            state_arc(h).is_some_and(|shared| {
                matches!(
                    shared.lock().unwrap().anim,
                    Some(AnimState {
                        phase: AnimPhase::Closing,
                        ..
                    })
                )
            })
        })
    });

    let (first, second, label_first, label_second) = if active_finishes_first {
        install_activate_sibling_on_hide(hwnd_active, hwnd_sibling);
        (
            hwnd_active,
            hwnd_sibling,
            "active closes first",
            "sibling closes second",
        )
    } else {
        (
            hwnd_sibling,
            hwnd_active,
            "sibling closes first",
            "active closes second",
        )
    };

    finish_closing_now(first);
    let overlay = wait_or_abort(overlay, first, label_first, || {
        !is_visible(first) && ping_ui_thread(first, 250)
    });
    if active_finishes_first {
        restore_wnd_proc(first);
        assert!(
            HIDE_ACTIVATION_CONFIRMED.load(Ordering::SeqCst),
            "sibling must have been activated synchronously inside SW_HIDE"
        );
    }

    assert!(is_visible(second), "second overlay should still be visible");

    finish_closing_now(second);
    let overlay = wait_or_abort(overlay, second, label_second, || {
        !is_visible(second) && ping_ui_thread(second, 250)
    });

    let events = drain_events(&rx, Duration::from_millis(150));
    assert!(
        !is_visible(hwnd_active) && !is_visible(hwnd_sibling),
        "both overlays must end hidden"
    );
    assert_eq!(
        count_dismissed_for_cycle(&events, cycle),
        1,
        "expected exactly one Dismissed for cycle {cycle}, got {events:?}"
    );
    drop(overlay);
}

#[test]
fn two_overlays_active_finishes_first_does_not_deadlock() {
    const NAME: &str =
        "overview::lifecycle_tests::two_overlays_active_finishes_first_does_not_deadlock";
    if run_in_child_process(NAME) {
        return;
    }
    run_two_overlay_close_order(true);
}

#[test]
fn two_overlays_active_finishes_last_closes_with_one_dismissed() {
    const NAME: &str =
        "overview::lifecycle_tests::two_overlays_active_finishes_last_closes_with_one_dismissed";
    if run_in_child_process(NAME) {
        return;
    }
    run_two_overlay_close_order(false);
}

#[test]
fn quick_reopen_while_old_close_runs_preserves_new_cycle_and_input() {
    const NAME: &str =
        "overview::lifecycle_tests::quick_reopen_while_old_close_runs_preserves_new_cycle_and_input";
    if run_in_child_process(NAME) {
        return;
    }
    require_private_desktop();
    let (tx, rx) = mpsc::channel();
    let overlay = OverviewOverlay::new(tx).expect("create overlay");
    let r1 = Rect::new(0, 0, 320, 240);
    let r2 = Rect::new(340, 0, 320, 240);
    overlay.show_all(
        vec![
            (1, r1, overlay_model(101, r1)),
            (2, r2, overlay_model(202, r2)),
        ],
        1,
    );
    let cycle1 = OVERVIEW_CYCLE.load(Ordering::SeqCst);
    let (hwnd_old_active, hwnd_sibling) = {
        let map = overlay.monitor_hwnds.lock().unwrap();
        (map[&1], map[&2])
    };
    let overlay = wait_or_abort(overlay, hwnd_old_active, "cycle1 show", || {
        is_visible(hwnd_old_active)
            && is_visible(hwnd_sibling)
            && ping_ui_thread(hwnd_old_active, 250)
            && INPUT_SESSION.target().map(|t| t.hwnd) == Some(hwnd_old_active.0 as isize)
    });

    install_fake_animatable_thumb(hwnd_old_active, 101, 60_000);
    install_fake_animatable_thumb(hwnd_sibling, 202, 60_000);
    user_close_all(None);
    let overlay = wait_or_abort(overlay, hwnd_old_active, "cycle1 close armed", || {
        state_arc(hwnd_old_active).is_some_and(|shared| {
            matches!(
                shared.lock().unwrap().anim,
                Some(AnimState {
                    phase: AnimPhase::Closing,
                    ..
                })
            )
        })
    });

    // Reopen sibling into cycle 2 while the old active overlay is still closing
    // in cycle 1 — the exact window show_all passes through before showing the
    // focused monitor.
    let cycle2 = OVERVIEW_CYCLE
        .fetch_add(1, Ordering::SeqCst)
        .wrapping_add(1);
    assert!(show_single_window(
        hwnd_sibling,
        Some(2),
        r2,
        overlay_model(202, r2),
        cycle2,
        false,
        false,
    ));

    // A stale focus-loss close posted for cycle 1 must not dismiss cycle 2.
    unsafe {
        PostMessageW(
            Some(hwnd_sibling),
            WM_OVERVIEW_USER_CLOSE,
            WPARAM(0),
            LPARAM(cycle1 as isize),
        )
        .expect("post stale user close");
    }

    // Finish the old active overlay's cycle-1 close so hiding it activates the
    // sibling that already belongs to cycle 2.
    install_activate_sibling_on_hide(hwnd_old_active, hwnd_sibling);
    finish_closing_now(hwnd_old_active);
    let overlay = wait_or_abort(overlay, hwnd_old_active, "cycle1 active hides", || {
        !is_visible(hwnd_old_active)
            && ping_ui_thread(hwnd_sibling, 250)
            && INPUT_SESSION.target().map(|t| t.hwnd) == Some(hwnd_sibling.0 as isize)
    });
    restore_wnd_proc(hwnd_old_active);
    assert!(
        HIDE_ACTIVATION_CONFIRMED.load(Ordering::SeqCst),
        "reopened cycle-2 sibling must have been activated synchronously inside SW_HIDE"
    );
    assert!(
        is_visible(hwnd_sibling),
        "reopened cycle-2 sibling must remain visible after old active hides"
    );
    assert_eq!(
        INPUT_SESSION.target().map(|t| t.hwnd),
        Some(hwnd_sibling.0 as isize),
        "activated reopened cycle-2 sibling must acquire input before first monitor reopens"
    );
    let events_mid = drain_events(&rx, Duration::from_millis(50));
    assert_eq!(
        count_dismissed_for_cycle(&events_mid, cycle2),
        0,
        "stale cycle-1 close or focus loss must not dismiss cycle {cycle2}, got {events_mid:?}"
    );

    // Reopen the first monitor into cycle 2 and make it the active overlay.
    assert!(show_single_window(
        hwnd_old_active,
        Some(1),
        r1,
        overlay_model(101, r1),
        cycle2,
        true,
        false,
    ));
    let overlay = wait_or_abort(overlay, hwnd_old_active, "cycle2 settled", || {
        is_visible(hwnd_old_active)
            && is_visible(hwnd_sibling)
            && ping_ui_thread(hwnd_old_active, 250)
            && INPUT_SESSION.target().map(|t| t.hwnd) == Some(hwnd_old_active.0 as isize)
    });

    let events = drain_events(&rx, Duration::from_millis(150));
    assert!(
        is_visible(hwnd_old_active) && is_visible(hwnd_sibling),
        "both reopened cycle-2 overlays must stay visible"
    );
    assert_eq!(
        INPUT_SESSION.target().map(|t| t.hwnd),
        Some(hwnd_old_active.0 as isize),
        "input must belong to the active overlay"
    );
    assert_eq!(
        count_dismissed_for_cycle(&events, cycle2),
        0,
        "no Dismissed must arrive for reopened cycle {cycle2}, got {events:?}"
    );
    drop(overlay);
}

#[test]
fn monitor_disappears_hides_its_overlay_and_moves_input_to_survivor() {
    const NAME: &str =
        "overview::lifecycle_tests::monitor_disappears_hides_its_overlay_and_moves_input_to_survivor";
    if run_in_child_process(NAME) {
        return;
    }
    require_private_desktop();
    let (tx, rx) = mpsc::channel();
    let overlay = OverviewOverlay::new(tx).expect("create overlay");
    let r1 = Rect::new(0, 0, 320, 240);
    let r2 = Rect::new(340, 0, 320, 240);
    overlay.show_all(
        vec![
            (1, r1, overlay_model(101, r1)),
            (2, r2, overlay_model(202, r2)),
        ],
        1,
    );
    let cycle = OVERVIEW_CYCLE.load(Ordering::SeqCst);
    let (hwnd_gone, hwnd_survivor) = {
        let map = overlay.monitor_hwnds.lock().unwrap();
        (map[&1], map[&2])
    };
    let overlay = wait_or_abort(overlay, hwnd_gone, "initial show", || {
        is_visible(hwnd_gone)
            && is_visible(hwnd_survivor)
            && ping_ui_thread(hwnd_gone, 250)
            && INPUT_SESSION.target().map(|t| t.hwnd) == Some(hwnd_gone.0 as isize)
    });

    overlay.update_models(vec![(2, r2, overlay_model(202, r2))]);
    let overlay = wait_or_abort(overlay, hwnd_survivor, "survivor owns input", || {
        !is_visible(hwnd_gone)
            && is_visible(hwnd_survivor)
            && ping_ui_thread(hwnd_survivor, 250)
            && INPUT_SESSION.target().map(|t| t.hwnd) == Some(hwnd_survivor.0 as isize)
    });

    assert!(!overlay.is_closing(), "overview must stay open");
    let events = drain_events(&rx, Duration::from_millis(150));
    assert_eq!(
        count_dismissed_for_cycle(&events, cycle),
        0,
        "no Dismissed must arrive when one monitor disappears, got {events:?}"
    );
    drop(overlay);
}

#[test]
fn one_monitor_show_all_opens_takes_input_and_closes_with_one_dismissed() {
    const NAME: &str =
        "overview::lifecycle_tests::one_monitor_show_all_opens_takes_input_and_closes_with_one_dismissed";
    if run_in_child_process(NAME) {
        return;
    }
    require_private_desktop();
    let (tx, rx) = mpsc::channel();
    let overlay = OverviewOverlay::new(tx).expect("create overlay");
    let r1 = Rect::new(0, 0, 320, 240);
    overlay.show_all(vec![(1, r1, overlay_model(101, r1))], 1);
    let cycle = OVERVIEW_CYCLE.load(Ordering::SeqCst);
    let hwnd = overlay.monitor_hwnds.lock().unwrap()[&1];
    let overlay = wait_or_abort(overlay, hwnd, "single monitor show", || {
        is_visible(hwnd)
            && ping_ui_thread(hwnd, 250)
            && INPUT_SESSION.target().map(|t| t.hwnd) == Some(hwnd.0 as isize)
    });

    install_fake_animatable_thumb(hwnd, 101, 60_000);
    unsafe {
        PostMessageW(
            Some(hwnd),
            WM_KEYDOWN,
            WPARAM(VK_ESCAPE.0 as usize),
            LPARAM(0),
        )
        .expect("post escape");
    }
    let overlay = wait_or_abort(overlay, hwnd, "single monitor close armed", || {
        state_arc(hwnd).is_some_and(|shared| {
            matches!(
                shared.lock().unwrap().anim,
                Some(AnimState {
                    phase: AnimPhase::Closing,
                    ..
                })
            )
        })
    });

    finish_closing_now(hwnd);
    let overlay = wait_or_abort(overlay, hwnd, "single monitor hidden", || {
        !is_visible(hwnd) && ping_ui_thread(hwnd, 250)
    });

    let events = drain_events(&rx, Duration::from_millis(150));
    assert_eq!(
        count_dismissed_for_cycle(&events, cycle),
        1,
        "expected exactly one Dismissed for cycle {cycle}, got {events:?}"
    );
    drop(overlay);
}
