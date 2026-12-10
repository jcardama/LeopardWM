//! Low-level mouse hook for focus-follows-mouse.

use crate::{
    is_shell_desktop_window, normalize_to_root_window, recover_poisoned_mutex,
    should_emit_window_event, MonitorId, Win32Error, WindowEvent, WM_QUIT_LLHOOK_THREAD,
};
use leopardwm_core_layout::WindowId;
use std::sync::{
    atomic::{AtomicU32, Ordering},
    mpsc,
};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE,
    WH_MOUSE_LL, WM_MOUSEMOVE, WM_USER,
};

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
    desktop_monitor: Option<MonitorId>,
    last_raw_monitor: Option<MonitorId>,
    over_focusable: bool,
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

        if candidate_managed {
            self.desktop_monitor = None;
            if self.window != candidate_window {
                self.window = candidate_window;
                self.over_focusable = true;
                return candidate_window
                    .map(|hwnd| WindowEvent::MouseEnterWindow(hwnd, focus_locked));
            }
            return None;
        }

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
    desktop_monitor: None,
    last_raw_monitor: None,
    over_focusable: false,
});

/// Handle for the low-level mouse hook.
///
/// Dropping this handle will signal the dedicated message-pump thread to
/// unhook and exit.
pub struct MouseHookHandle {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MouseHookHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = PostThreadMessageW(
                self.thread_id,
                WM_QUIT_LLHOOK_THREAD,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            );
        }
        if let Some(thread) = self.thread.take() {
            for _ in 0..30 {
                if thread.is_finished() {
                    let _ = thread.join();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        tracing::debug!("Mouse hook uninstalled");

        let mut sender = MOUSE_EVENT_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        *sender = None;
    }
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
    {
        let mut sender = MOUSE_EVENT_SENDER.lock().map_err(|_| {
            Win32Error::HookInstallFailed("Mouse sender mutex poisoned".to_string())
        })?;
        if sender.is_some() {
            return Err(Win32Error::HookInstallFailed(
                "Mouse sender already initialized - drop existing MouseHookHandle first"
                    .to_string(),
            ));
        }
        *sender = Some(event_sender);
    }
    *MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex) = MouseTracker::default();

    let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<u32, Win32Error>>();

    let thread = std::thread::Builder::new()
        .name("mouse-hook".into())
        .spawn(move || {
            unsafe {
                let thread_id = GetCurrentThreadId();

                // PeekMessageW forces the queue to exist before the hook installs.
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);

                let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_ll_hook_proc), None, 0) {
                    Ok(h) => h,
                    Err(e) => {
                        let _ = init_tx.send(Err(Win32Error::HookInstallFailed(format!(
                            "SetWindowsHookExW failed: {}",
                            e
                        ))));
                        return;
                    }
                };

                let _ = init_tx.send(Ok(thread_id));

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
                        crate::keyboard_hook::mask_focus_lock(msg.wParam.0 as u32);
                        continue;
                    }
                    let _ = DispatchMessageW(&msg);
                }

                let _ = UnhookWindowsHookEx(hook);
            }
        })
        .map_err(|e| {
            Win32Error::HookInstallFailed(format!("Failed to spawn mouse hook thread: {}", e))
        })?;

    let thread_id = init_rx.recv().map_err(|_| {
        Win32Error::HookInstallFailed("Mouse hook thread initialization failed".to_string())
    })??;

    tracing::info!("Low-level mouse hook installed for focus-follows-mouse");

    Ok(MouseHookHandle {
        thread_id,
        thread: Some(thread),
    })
}

unsafe extern "system" fn mouse_ll_hook_proc(
    ncode: i32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    // ncode < 0: the hook must not process the event, just chain.
    if ncode < 0 {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    if wparam.0 as u32 == WM_MOUSEMOVE {
        // Never emit focus-follows-mouse hover transitions while a modifier
        // drag is moving a window; otherwise the cursor briefly touching the
        // window underneath steals foreground and buries the dragged window.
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
        {
            let tracker = MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex);
            if tracker.is_unchanged(candidate_window_id, candidate_monitor) {
                return CallNextHookEx(None, ncode, wparam, lparam);
            }
        }

        let candidate_managed = candidate_hwnd.is_some_and(should_emit_window_event);
        let candidate_desktop =
            !candidate_managed && candidate_window_id.is_none_or(is_shell_desktop_window);

        let focus_lock_vk = configured_focus_lock_vk();
        let focus_locked = crate::keyboard_hook::focus_lock_held(focus_lock_vk);

        let event = {
            let mut tracker = MOUSE_TRACKER.lock().unwrap_or_else(recover_poisoned_mutex);
            tracker.transition(
                candidate_window_id,
                candidate_managed,
                candidate_desktop,
                candidate_monitor,
                focus_locked,
            )
        };

        if let Some(event) = event {
            let sender_guard = MOUSE_EVENT_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            if let Some(sender) = sender_guard.as_ref() {
                if focus_locked
                    && matches!(focus_lock_vk, 0x12 | 0x5b)
                    && matches!(
                        event,
                        WindowEvent::MouseEnterWindow(..) | WindowEvent::MouseEnterEmptyMonitor(..)
                    )
                {
                    if let Err(error) = PostThreadMessageW(
                        GetCurrentThreadId(),
                        WM_FOCUS_LOCK_MASK,
                        windows::Win32::Foundation::WPARAM(focus_lock_vk as usize),
                        windows::Win32::Foundation::LPARAM(0),
                    ) {
                        tracing::warn!("Failed to queue focus-lock mask: {}", error);
                    }
                }
                let _ = sender.send(event);
            }
        }
    }

    CallNextHookEx(None, ncode, wparam, lparam)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracker_emits_empty_monitor_on_cross_monitor_desktop_move() {
        let mut t = MouseTracker::default();
        // Enter managed window 100 on monitor 1.
        assert!(matches!(
            t.transition(Some(100), true, false, Some(1), false),
            Some(WindowEvent::MouseEnterWindow(100, false))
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
            Some(WindowEvent::MouseEnterWindow(100, false))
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
