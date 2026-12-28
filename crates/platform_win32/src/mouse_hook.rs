//! Low-level mouse hook for focus-follows-mouse.

use crate::keyboard_hook::{
    bind_hook_thread, start_hook_thread, stop_hook_thread, HookOwner, HookStartup,
    HOOK_STARTUP_TIMEOUT,
};
use crate::{
    is_shell_desktop_window, normalize_to_root_window, recover_poisoned_mutex,
    should_emit_window_event, MonitorId, Win32Error, WindowEvent, WM_QUIT_LLHOOK_THREAD,
};
use leopardwm_core_layout::WindowId;
use std::sync::{
    atomic::{AtomicU32, AtomicU64, Ordering},
    mpsc,
};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    WH_MOUSE_LL, WM_MOUSEMOVE, WM_USER,
};

static NEXT_HOVER_ID: AtomicU64 = AtomicU64::new(1);
static MOUSE_OWNER: HookOwner = HookOwner::new();
static MOUSE_EVENT_SENDER: std::sync::Mutex<Option<mpsc::Sender<WindowEvent>>> =
    std::sync::Mutex::new(None);
static FOCUS_LOCK_MODIFIER: AtomicU32 = AtomicU32::new(0);
const WM_FOCUS_LOCK_MASK: u32 = WM_USER + 3;

pub fn set_focus_lock_modifier(modifier: &str) {
    let vk = match modifier {
        "Ctrl" => 0x11,
        "Alt" => 0x12,
        "Shift" => 0x10,
        "Win" => 0x5b,
        _ => crate::parse_vk(modifier)
            .filter(|vk| crate::fn_mod_bit(*vk).is_some())
            .unwrap_or(0),
    };
    FOCUS_LOCK_MODIFIER.store(vk, Ordering::SeqCst);
}

pub(crate) fn configured_focus_lock_vk() -> u32 {
    FOCUS_LOCK_MODIFIER.load(Ordering::SeqCst)
}

pub fn focus_lock_blocks_focus() -> bool {
    let vk = configured_focus_lock_vk();
    let held = crate::keyboard_hook::focus_lock_held(vk);
    if held {
        crate::keyboard_hook::mask_focus_lock(vk);
    }
    held
}

#[derive(Default)]
struct MouseTracker {
    window: Option<WindowId>,
    hover_id: Option<u64>,
    desktop_monitor: Option<MonitorId>,
    last_raw_monitor: Option<MonitorId>,
    over_focusable: bool,
    rejected: bool,
    unmanaged_miss: bool,
    probe_window: Option<WindowId>,
}

impl MouseTracker {
    fn is_unchanged(
        &self,
        candidate_window: Option<WindowId>,
        candidate_monitor: Option<MonitorId>,
    ) -> bool {
        self.window == candidate_window && self.last_raw_monitor == candidate_monitor
    }

    fn transition(
        &mut self,
        candidate_window: Option<WindowId>,
        candidate_managed: bool,
        candidate_desktop: bool,
        candidate_monitor: Option<MonitorId>,
        focus_locked: bool,
    ) -> Option<WindowEvent> {
        self.last_raw_monitor = candidate_monitor;
        self.rejected = !candidate_managed && !candidate_desktop && candidate_window.is_some();

        if candidate_managed {
            self.desktop_monitor = None;
            if self.window != candidate_window {
                let hover_id = NEXT_HOVER_ID.fetch_add(1, Ordering::Relaxed);
                self.unmanaged_miss = false;
                self.window = candidate_window;
                self.hover_id = Some(hover_id);
                self.over_focusable = true;
                return candidate_window
                    .map(|hwnd| WindowEvent::MouseEnterWindow(hwnd, focus_locked, hover_id));
            }
            return None;
        }

        self.hover_id = None;
        self.unmanaged_miss = false;
        let window_changed = self.window != candidate_window;
        let was_focusable = self.over_focusable;
        self.window = candidate_window;

        if candidate_desktop {
            if let Some(mon) = candidate_monitor {
                if self.desktop_monitor != Some(mon) {
                    self.desktop_monitor = Some(mon);
                    self.over_focusable = true;
                    return Some(WindowEvent::MouseEnterEmptyMonitor(mon, focus_locked));
                }
                return None;
            }
            self.desktop_monitor = None;
            if window_changed {
                self.over_focusable = false;
                if was_focusable {
                    return Some(WindowEvent::MouseLeftManaged);
                }
            }
            return None;
        }

        self.over_focusable = false;
        self.desktop_monitor = None;
        if window_changed && was_focusable {
            return Some(WindowEvent::MouseLeftManaged);
        }
        None
    }
}

static MOUSE_TRACKER: std::sync::Mutex<MouseTracker> = std::sync::Mutex::new(MouseTracker {
    window: None,
    hover_id: None,
    desktop_monitor: None,
    last_raw_monitor: None,
    over_focusable: false,
    rejected: false,
    unmanaged_miss: false,
    probe_window: None,
});

/// Retry a rejected hover after the window's eligibility may have changed.
/// The next mouse movement performs the normal eligibility checks.
pub fn retry_rejected_hover(window: WindowId) {
    let mut tracker = MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex);
    if tracker.rejected && tracker.window == Some(window) {
        tracker.window = None;
        tracker.hover_id = None;
        tracker.last_raw_monitor = None;
        tracker.rejected = false;
    }
    if tracker.probe_window == Some(window) {
        tracker.probe_window = None;
    }
}

pub fn note_unmanaged_hover(window: WindowId, hover_id: u64) {
    let mut tracker = MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex);
    if !tracker.rejected && tracker.window == Some(window) && tracker.hover_id == Some(hover_id) {
        tracker.unmanaged_miss = true;
    }
}

/// Retry a missed or rejected hover after the daemon admits the window.
/// The next mouse movement performs the normal eligibility checks.
pub fn retry_hover_after_admission(window: WindowId) {
    let mut tracker = MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex);
    if (tracker.rejected || tracker.unmanaged_miss) && tracker.window == Some(window) {
        tracker.window = None;
        tracker.hover_id = None;
        tracker.last_raw_monitor = None;
        tracker.rejected = false;
        tracker.unmanaged_miss = false;
    }
    if tracker.probe_window == Some(window) {
        tracker.probe_window = None;
    }
}

/// Handle for the low-level mouse hook.
///
/// Dropping this handle will signal the dedicated message-pump thread to
/// unhook and exit.
pub struct MouseHookHandle {
    thread_id: u32,
    generation: u64,
    thread: Option<JoinHandle<()>>,
}

impl Drop for MouseHookHandle {
    fn drop(&mut self) {
        MOUSE_OWNER.retire(self.generation, clear_mouse_state);
        stop_hook_thread(self.thread_id, self.thread.take());
        tracing::debug!("Mouse hook uninstalled");
    }
}

/// Become the mouse hook's owner with a fresh tracker, or `None` if a hook is
/// already installed.
fn claim_mouse_owner(event_sender: mpsc::Sender<WindowEvent>) -> Option<u64> {
    MOUSE_OWNER.claim(|| {
        *MOUSE_EVENT_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = Some(event_sender);
        *MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex) = MouseTracker::default();
    })
}

fn clear_mouse_state() {
    *MOUSE_EVENT_SENDER
        .lock()
        .unwrap_or_else(recover_poisoned_mutex) = None;
}

/// Install a low-level mouse hook for focus-follows-mouse functionality.
///
/// Spawns a dedicated thread with a Win32 message pump so that `WH_MOUSE_LL`
/// callbacks are dispatched promptly.
///
/// # Arguments
/// * `event_sender` - Receives `MouseEnterWindow` and `MouseLeftManaged` events.
pub fn install_mouse_hook(
    event_sender: mpsc::Sender<WindowEvent>,
) -> Result<MouseHookHandle, Win32Error> {
    install_mouse_hook_with(event_sender, HOOK_STARTUP_TIMEOUT, spawn_mouse_hook_thread)
}

fn install_mouse_hook_with(
    event_sender: mpsc::Sender<WindowEvent>,
    startup_timeout: Duration,
    spawn: impl FnOnce(u64, HookStartup) -> Result<JoinHandle<()>, Win32Error>,
) -> Result<MouseHookHandle, Win32Error> {
    let generation = claim_mouse_owner(event_sender).ok_or_else(|| {
        Win32Error::HookInstallFailed(
            "Mouse sender already initialized - drop existing MouseHookHandle first".to_string(),
        )
    })?;
    let (thread_id, thread) = start_hook_thread("Mouse hook", startup_timeout, |startup| {
        spawn(generation, startup)
    })
    .inspect_err(|_| MOUSE_OWNER.retire(generation, clear_mouse_state))?;

    tracing::info!("Low-level mouse hook installed for focus-follows-mouse");

    Ok(MouseHookHandle {
        thread_id,
        generation,
        thread: Some(thread),
    })
}

fn spawn_mouse_hook_thread(
    generation: u64,
    startup: HookStartup,
) -> Result<JoinHandle<()>, Win32Error> {
    std::thread::Builder::new()
        .name("mouse-hook".into())
        .spawn(move || {
            unsafe {
                bind_hook_thread(generation);
                let thread_id = GetCurrentThreadId();

                // PeekMessageW forces the queue to exist before the hook installs.
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);

                let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_hook_proc), None, 0) {
                    Ok(h) => h,
                    Err(e) => {
                        startup.report(Err(Win32Error::HookInstallFailed(format!(
                            "SetWindowsHookExW failed: {}",
                            e
                        ))));
                        return;
                    }
                };

                if !startup.report(Ok(thread_id)) {
                    let _ = UnhookWindowsHookEx(hook);
                    return;
                }

                // Message pump — required for WH_MOUSE_LL callbacks
                loop {
                    let ret = GetMessageW(&mut msg, None, 0, 0).0;
                    if ret <= 0 {
                        break;
                    }
                    if msg.message == WM_QUIT_LLHOOK_THREAD {
                        break;
                    }
                    if msg.message == WM_FOCUS_LOCK_MASK {
                        inject_focus_lock_mask(
                            || crate::keyboard_hook::pending_focus_lock_mask(msg.wParam.0 as u32),
                            |mask| crate::keyboard_hook::send_menu_mask(mask),
                        );
                        continue;
                    }
                    let _ = DispatchMessageW(&msg);
                }

                let _ = UnhookWindowsHookEx(hook);
            }
        })
        .map_err(|e| {
            Win32Error::HookInstallFailed(format!("Failed to spawn mouse hook thread: {}", e))
        })
}

/// Inject the focus-lock mask a hover queued for this hook. `query` reads live
/// modifier state, which can take long enough for the hook to be replaced, so
/// ownership is checked after it, immediately before `inject`.
fn inject_focus_lock_mask(query: impl FnOnce() -> Option<u16>, inject: impl FnOnce(u16)) -> bool {
    query().is_some_and(|mask| MOUSE_OWNER.run_if_current(|| inject(mask)))
}

/// Advance the tracker for one hover and hand the resulting event to the
/// receiver, but only while this hook thread still owns the tracker. Returns
/// whether the delivered event needs a focus-lock mask; `None` when no event
/// was delivered, including when the hook was replaced.
fn track_hover(
    candidate_window: Option<WindowId>,
    candidate_managed: bool,
    candidate_desktop: bool,
    candidate_monitor: Option<MonitorId>,
    focus_lock_vk: u32,
    focus_locked: bool,
) -> Option<bool> {
    MOUSE_OWNER
        .commit(|| {
            let mut tracker = MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex);
            let invalidated = candidate_window.is_some()
                && tracker.probe_window != candidate_window
                && !candidate_managed
                && !candidate_desktop;
            tracker.probe_window = None;
            let event = tracker.transition(
                candidate_window,
                candidate_managed,
                candidate_desktop,
                candidate_monitor,
                focus_locked,
            );
            if invalidated {
                tracker.window = None;
                tracker.last_raw_monitor = None;
                tracker.rejected = false;
            }
            drop(tracker);
            let event = event?;
            let sender_guard = MOUSE_EVENT_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            let sender = sender_guard.as_ref()?;
            let needs_mask = focus_locked
                && matches!(focus_lock_vk, 0x12 | 0x5b)
                && matches!(
                    event,
                    WindowEvent::MouseEnterWindow(..) | WindowEvent::MouseEnterEmptyMonitor(..)
                );
            let _ = sender.send(event);
            Some(needs_mask)
        })
        .flatten()
}

fn process_hover(
    candidate_window: Option<WindowId>,
    candidate_monitor: Option<MonitorId>,
    probe: impl FnOnce() -> (bool, bool, u32, bool),
) -> Option<bool> {
    let changed = MOUSE_OWNER.commit(|| {
        let mut tracker = MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex);
        if tracker.is_unchanged(candidate_window, candidate_monitor) {
            return false;
        }
        tracker.probe_window = candidate_window;
        true
    });
    if changed != Some(true) {
        return None;
    }
    let (managed, desktop, focus_lock_vk, focus_locked) = probe();
    track_hover(
        candidate_window,
        managed,
        desktop,
        candidate_monitor,
        focus_lock_vk,
        focus_locked,
    )
}

unsafe extern "system" fn mouse_ll_hook_proc(
    ncode: i32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    // ncode < 0: the hook must not process the event, just chain. A replaced
    // hook only chains.
    if ncode < 0 || wparam.0 as u32 != WM_MOUSEMOVE || !MOUSE_OWNER.is_current() {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    // Keep hover focus from stealing foreground from a modifier-dragged window.
    if crate::user_press::is_any_modifier_drag_active() {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    let mouse_struct = &*(lparam.0 as *const MSLLHOOKSTRUCT);
    let point = mouse_struct.pt;

    let raw_hwnd = WindowFromPoint(point);
    let candidate_hwnd = if raw_hwnd.is_invalid() {
        None
    } else {
        let normalized = normalize_to_root_window(raw_hwnd);
        if normalized.is_invalid() {
            None
        } else {
            Some(normalized)
        }
    };
    let candidate_window_id = candidate_hwnd.map(|hwnd| hwnd.0 as WindowId);
    let hmon = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
    let candidate_monitor = (!hmon.is_invalid()).then_some(hmon.0 as MonitorId);

    // Short-circuit before expensive Win32 queries (WM_GETTEXT, DWM, class
    // name) when neither the root window nor the monitor under the cursor
    // has changed. Keeps WH_MOUSE_LL fast under 125-1000Hz mouse movement.
    let mut focus_lock_vk = 0;
    let needs_mask = process_hover(candidate_window_id, candidate_monitor, || {
        let managed = candidate_hwnd.is_some_and(should_emit_window_event);
        let desktop = !managed && candidate_window_id.is_none_or(is_shell_desktop_window);
        focus_lock_vk = configured_focus_lock_vk();
        let locked = crate::keyboard_hook::focus_lock_held(focus_lock_vk);
        (managed, desktop, focus_lock_vk, locked)
    });
    if needs_mask == Some(true) {
        MOUSE_OWNER.run_if_current(|| {
            if let Err(error) = PostThreadMessageW(
                GetCurrentThreadId(),
                WM_FOCUS_LOCK_MASK,
                windows::Win32::Foundation::WPARAM(focus_lock_vk as usize),
                windows::Win32::Foundation::LPARAM(0),
            ) {
                tracing::warn!("Failed to queue focus-lock mask: {}", error);
            }
        });
    }

    CallNextHookEx(None, ncode, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keyboard_hook::{fake_hook_thread, BoundThread, HOOK_TEST_WAIT};

    /// Serializes the tests that install or claim the process-global mouse hook.
    static MOUSE_STATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn install_idle_hook(sender: mpsc::Sender<WindowEvent>) -> Result<MouseHookHandle, Win32Error> {
        install_mouse_hook_with(sender, HOOK_TEST_WAIT, |generation, startup| {
            fake_hook_thread(generation, startup, || {})
        })
    }

    fn first_hover() -> Option<bool> {
        track_hover(Some(100), true, false, Some(1), 0, false)
    }

    #[test]
    fn timed_out_mouse_owner_cannot_suppress_replacement_hover() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        let (resume, resume_rx) = mpsc::channel();
        let (finished_tx, finished) = mpsc::channel();
        let hung =
            install_mouse_hook_with(mpsc::channel().0, HOOK_TEST_WAIT, |generation, startup| {
                fake_hook_thread(generation, startup, move || {
                    let _ = resume_rx.recv_timeout(HOOK_TEST_WAIT);
                    let _ = finished_tx.send(first_hover());
                })
            })
            .unwrap();
        drop(hung);
        let (replacement_sender, replacement_events) = mpsc::channel();
        let replacement = install_idle_hook(replacement_sender).unwrap();

        resume.send(()).unwrap();
        let stale = finished.recv_timeout(HOOK_TEST_WAIT).unwrap();
        let stale_events = replacement_events.try_recv();
        let _bound = BoundThread::new(replacement.generation);
        let first = first_hover();

        assert_eq!(stale, None, "a replaced hook must not advance the tracker");
        assert!(
            stale_events.is_err(),
            "a replaced hook must not send events"
        );
        assert_eq!(first, Some(false));
        assert!(
            matches!(
                replacement_events.try_recv(),
                Ok(WindowEvent::MouseEnterWindow(100, false, _))
            ),
            "a stale hover must not consume the replacement's first transition"
        );
    }

    #[test]
    fn focus_lock_mask_is_dropped_when_the_hook_is_replaced_during_the_modifier_query() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        let hook = install_idle_hook(mpsc::channel().0).unwrap();
        let _bound = BoundThread::new(hook.generation);

        let mut injected = None;
        let sent = inject_focus_lock_mask(|| Some(0xE8), |mask| injected = Some(mask));
        assert_eq!((sent, injected), (true, Some(0xE8)), "the owner injects");

        let mut injected = None;
        let sent = inject_focus_lock_mask(
            || {
                MOUSE_OWNER.retire(hook.generation, clear_mouse_state);
                Some(0xE8)
            },
            |mask| injected = Some(mask),
        );
        assert_eq!(
            (sent, injected),
            (false, None),
            "a mask queried before the hook was replaced must not be injected"
        );
    }

    #[test]
    fn mouse_hook_rejects_a_second_install_and_failed_installs_release_ownership() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        let (first_sender, first_events) = mpsc::channel();
        let first = install_idle_hook(first_sender).unwrap();

        let second = install_mouse_hook_with(mpsc::channel().0, HOOK_TEST_WAIT, |_, _| {
            panic!("a rejected install must not start a thread")
        });
        assert!(matches!(second, Err(Win32Error::HookInstallFailed(_))));
        {
            let _bound = BoundThread::new(first.generation);
            assert_eq!(first_hover(), Some(false));
        }
        assert!(
            matches!(
                first_events.try_recv(),
                Ok(WindowEvent::MouseEnterWindow(100, false, _))
            ),
            "a rejected install must not displace the installed hook"
        );
        drop(first);

        type Spawn = Box<dyn FnOnce(u64, HookStartup) -> Result<JoinHandle<()>, Win32Error>>;
        let failures: [Spawn; 2] = [
            Box::new(|_, _| Err(Win32Error::HookInstallFailed("spawn failed".into()))),
            Box::new(|generation, startup| {
                Ok(std::thread::spawn(move || {
                    bind_hook_thread(generation);
                    let _ =
                        startup.report(Err(Win32Error::HookInstallFailed("hook refused".into())));
                }))
            }),
        ];
        for spawn in failures {
            let result = install_mouse_hook_with(mpsc::channel().0, HOOK_TEST_WAIT, spawn);
            assert!(matches!(result, Err(Win32Error::HookInstallFailed(_))));
            assert!(MOUSE_EVENT_SENDER.lock().unwrap().is_none());
        }
        assert!(
            install_idle_hook(mpsc::channel().0).is_ok(),
            "a failed install must not leave the hook looking installed"
        );
    }

    #[test]
    fn rejected_hover_retries_only_after_matching_notification_and_movement() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        let (sender, events) = mpsc::channel();
        let hook = install_idle_hook(sender).unwrap();
        let _bound = BoundThread::new(hook.generation);
        let probes = std::cell::Cell::new(0);
        let move_mouse = |managed| {
            process_hover(Some(100), Some(1), || {
                probes.set(probes.get() + 1);
                (managed, false, 0, false)
            });
        };

        move_mouse(false);
        move_mouse(true);
        assert_eq!(probes.get(), 1, "unchanged rejected hovers do not poll");
        retry_rejected_hover(100);
        move_mouse(false);
        assert_eq!(probes.get(), 2, "a notification allows one retry");
        move_mouse(true);
        retry_rejected_hover(200);
        move_mouse(true);
        assert_eq!(probes.get(), 2, "unrelated notifications do not retry");
        retry_rejected_hover(100);
        assert!(events.try_recv().is_err(), "notification does not focus");
        move_mouse(true);
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(100, false, _))
        ));
        retry_rejected_hover(100);
        move_mouse(true);
        assert_eq!(probes.get(), 3, "accepted hovers do not repeat");
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn admission_retries_hover_on_movement_and_preserves_departures() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        let (sender, events) = mpsc::channel();
        let hook = install_idle_hook(sender).unwrap();
        let _bound = BoundThread::new(hook.generation);
        let move_to_window = |managed| {
            process_hover(Some(100), Some(1), || (managed, false, 0, false));
        };
        let hover_id = || MOUSE_TRACKER.lock().unwrap().hover_id.unwrap();

        move_to_window(true);
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(100, false, _))
        ));
        retry_hover_after_admission(100);
        move_to_window(true);
        assert!(
            events.try_recv().is_err(),
            "queued accepted hover must not repeat"
        );
        let missed_id = hover_id();
        note_unmanaged_hover(100, missed_id);
        retry_rejected_hover(100);
        retry_hover_after_admission(200);
        move_to_window(true);
        assert!(
            events.try_recv().is_err(),
            "unrelated and rejected-only notifications do not repeat accepted hovers"
        );
        retry_hover_after_admission(100);
        assert!(events.try_recv().is_err(), "admission alone does not emit");
        move_to_window(true);
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(100, false, id)) if id != missed_id
        ));
        move_to_window(true);
        assert!(
            events.try_recv().is_err(),
            "the retried hover emits only once"
        );

        for (destination, managed, desktop) in [
            (Some(200), false, false),
            (None, false, true),
            (Some(200), true, false),
        ] {
            note_unmanaged_hover(100, hover_id());
            process_hover(destination, Some(1), || (managed, desktop, 0, false));
            assert!(events.try_recv().is_ok());
            move_to_window(true);
            assert!(matches!(
                events.try_recv(),
                Ok(WindowEvent::MouseEnterWindow(100, false, _))
            ));
            retry_hover_after_admission(100);
            move_to_window(true);
            assert!(
                events.try_recv().is_err(),
                "departure invalidates the old miss"
            );
        }

        note_unmanaged_hover(100, hover_id());
        retry_hover_after_admission(100);
        process_hover(Some(200), Some(1), || (false, false, 0, false));
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseLeftManaged)
        ));
        move_to_window(true);
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(100, false, _))
        ));
        note_unmanaged_hover(100, hover_id());
        retry_hover_after_admission(100);
        process_hover(None, Some(1), || (false, true, 0, false));
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterEmptyMonitor(1, false))
        ));

        process_hover(Some(200), Some(1), || (false, false, 0, false));
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseLeftManaged)
        ));
        move_to_window(false);
        retry_hover_after_admission(100);
        assert!(events.try_recv().is_err());
        move_to_window(true);
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(100, false, _))
        ));
        assert!(events.try_recv().is_err());

        process_hover(Some(200), Some(1), || {
            retry_hover_after_admission(200);
            (false, false, 0, false)
        });
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseLeftManaged)
        ));
        process_hover(Some(200), Some(1), || (true, false, 0, false));
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(200, false, _))
        ));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn stale_miss_after_reentry_does_not_retry_new_hover() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        for late_note in [false, true] {
            let (sender, events) = mpsc::channel();
            let hook = install_idle_hook(sender).unwrap();
            let _bound = BoundThread::new(hook.generation);
            let move_to_window = || {
                process_hover(Some(100), Some(1), || (true, false, 0, false));
            };
            move_to_window();
            let Ok(WindowEvent::MouseEnterWindow(100, false, old_id)) = events.try_recv() else {
                panic!("expected first hover");
            };
            if !late_note {
                note_unmanaged_hover(100, old_id);
            }
            process_hover(Some(200), Some(1), || (false, false, 0, false));
            assert!(matches!(
                events.try_recv(),
                Ok(WindowEvent::MouseLeftManaged)
            ));
            move_to_window();
            let Ok(WindowEvent::MouseEnterWindow(100, false, new_id)) = events.try_recv() else {
                panic!("expected re-entry");
            };
            assert_ne!(old_id, new_id);
            if late_note {
                note_unmanaged_hover(100, old_id);
            }
            retry_hover_after_admission(100);
            move_to_window();
            assert!(
                events.try_recv().is_err(),
                "a stale miss must not retry re-entry"
            );
        }
    }

    #[test]
    fn stale_miss_from_replaced_hook_does_not_retry_new_hover() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        let (sender, events) = mpsc::channel();
        let first = install_idle_hook(sender).unwrap();
        let old_id = {
            let _bound = BoundThread::new(first.generation);
            first_hover();
            let Ok(WindowEvent::MouseEnterWindow(100, false, id)) = events.try_recv() else {
                panic!("expected first hover");
            };
            id
        };
        drop(first);
        let (sender, events) = mpsc::channel();
        let replacement = install_idle_hook(sender).unwrap();
        let _bound = BoundThread::new(replacement.generation);
        first_hover();
        let Ok(WindowEvent::MouseEnterWindow(100, false, new_id)) = events.try_recv() else {
            panic!("expected replacement hover");
        };
        assert_ne!(old_id, new_id);
        note_unmanaged_hover(100, old_id);
        retry_hover_after_admission(100);
        process_hover(Some(100), Some(1), || (true, false, 0, false));
        assert!(
            events.try_recv().is_err(),
            "a stale hook's miss must not retry the replacement hover"
        );
    }

    #[test]
    fn notification_during_negative_probe_preserves_leave_and_retries() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        let (sender, events) = mpsc::channel();
        let hook = install_idle_hook(sender).unwrap();
        let _bound = BoundThread::new(hook.generation);
        process_hover(Some(100), Some(1), || (true, false, 0, false));
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(100, false, _))
        ));

        process_hover(Some(200), Some(1), || {
            retry_rejected_hover(200);
            (false, false, 0, false)
        });
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseLeftManaged)
        ));
        process_hover(Some(200), Some(1), || (true, false, 0, false));
        assert!(matches!(
            events.try_recv(),
            Ok(WindowEvent::MouseEnterWindow(200, false, _))
        ));
        assert!(events.try_recv().is_err());
    }

    #[test]
    fn invalidated_rejected_hover_allows_same_monitor_desktop_enter() {
        let _guard = MOUSE_STATE_TEST_LOCK.lock().unwrap();
        for in_flight in [false, true] {
            let (sender, events) = mpsc::channel();
            let hook = install_idle_hook(sender).unwrap();
            let _bound = BoundThread::new(hook.generation);
            process_hover(Some(100), Some(1), || {
                if in_flight {
                    retry_rejected_hover(100);
                }
                (false, false, 0, false)
            });
            if !in_flight {
                retry_rejected_hover(100);
            }
            assert!(events.try_recv().is_err());
            for _ in 0..2 {
                process_hover(None, Some(1), || (false, true, 0, false));
            }
            assert!(matches!(
                events.try_recv(),
                Ok(WindowEvent::MouseEnterEmptyMonitor(1, false))
            ));
            assert!(events.try_recv().is_err());
        }
    }

    #[test]
    fn tracker_emits_empty_monitor_on_cross_monitor_desktop_move() {
        let mut t = MouseTracker::default();
        // Enter managed window 100 on monitor 1.
        assert!(matches!(
            t.transition(Some(100), true, false, Some(1), false),
            Some(WindowEvent::MouseEnterWindow(100, false, _))
        ));
        // Move to empty desktop (window 999) on monitor 2.
        assert!(matches!(
            t.transition(Some(999), false, true, Some(2), false),
            Some(WindowEvent::MouseEnterEmptyMonitor(2, false))
        ));
        // Moving within monitor 2's desktop does not repeat.
        assert!(t
            .transition(Some(999), false, true, Some(2), false)
            .is_none());
        // Moving across to monitor 3's desktop (same Progman HWND 999) emits monitor 3.
        assert!(!t.is_unchanged(Some(999), Some(3)));
        assert!(matches!(
            t.transition(Some(999), false, true, Some(3), true),
            Some(WindowEvent::MouseEnterEmptyMonitor(3, true))
        ));
        // Additional moves on monitor 3's desktop must preserve over_focusable
        // so moving to the taskbar still cancels the pending timer.
        assert!(t.is_unchanged(Some(999), Some(3)));
        assert!(t
            .transition(Some(999), false, true, Some(3), true)
            .is_none());
        // Moving onto taskbar cancels pending focus and resets monitor tracking.
        assert!(matches!(
            t.transition(Some(888), false, false, Some(3), false),
            Some(WindowEvent::MouseLeftManaged)
        ));
        // Staying on taskbar is unchanged; returning to monitor 3's desktop is not.
        assert!(t.is_unchanged(Some(888), Some(3)));
        assert!(!t.is_unchanged(Some(999), Some(3)));
        // Returning from taskbar to monitor 3's desktop emits again.
        assert!(matches!(
            t.transition(Some(999), false, true, Some(3), false),
            Some(WindowEvent::MouseEnterEmptyMonitor(3, false))
        ));
    }

    #[test]
    fn tracker_emits_desktop_event_on_every_desktop_entry() {
        let mut t = MouseTracker::default();
        // Enter a window (e.g. ignored app or window extending from monitor 1) on monitor 2.
        assert!(matches!(
            t.transition(Some(100), true, false, Some(2), false),
            Some(WindowEvent::MouseEnterWindow(100, false, _))
        ));
        // Moving from that window onto monitor 2's desktop still emits the desktop event
        // so the daemon can decide whether to switch focused_monitor.
        assert!(matches!(
            t.transition(Some(999), false, true, Some(2), false),
            Some(WindowEvent::MouseEnterEmptyMonitor(2, false))
        ));
        // Staying on monitor 2's desktop does not repeat.
        assert!(t
            .transition(Some(999), false, true, Some(2), false)
            .is_none());
    }
}
