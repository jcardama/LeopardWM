//! Foreground/focus management and graceful window close.

use crate::types::Win32Error;
use crate::window_id_to_hwnd;
use leopardwm_core_layout::{Rect, WindowId};
use windows::Win32::Foundation::RECT;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, PostMessageW, SetCursorPos, SetForegroundWindow,
    SetWindowPos, ShowWindow, GWL_EXSTYLE, GW_HWNDPREV, HWND_TOP, SET_WINDOW_POS_FLAGS,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_RESTORE, SW_SHOWNOACTIVATE, WS_EX_TOPMOST,
};

/// The current OS foreground window as a `WindowId`, if any. This is
/// authoritative at the moment of the call, unlike the daemon's cached
/// focus, so callers that must know the truly-focused window at a precise
/// instant (e.g. recording which window was focused on a workspace before
/// leaving it) can query it directly.
pub fn get_foreground_window() -> Option<WindowId> {
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.0.is_null()).then_some(hwnd.0 as WindowId)
}

/// Current time in the same wrapping millisecond domain as WinEvent timestamps.
pub fn current_event_time_ms() -> u32 {
    use windows::Win32::System::SystemInformation::GetTickCount;
    unsafe { GetTickCount() }
}

/// Milliseconds since the last input event reported by Windows (keyboard or mouse).
/// Used as a heuristic for whether a focus change was user-initiated; this does
/// not distinguish physical from injected input. Returns `None` if the API fails.
pub fn ms_since_last_user_input() -> Option<u32> {
    use windows::Win32::System::SystemInformation::GetTickCount;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    unsafe {
        let mut lii = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        if !GetLastInputInfo(&mut lii).as_bool() {
            return None;
        }
        Some(GetTickCount().wrapping_sub(lii.dwTime))
    }
}

pub(crate) fn cursor_warp_center_for_rect(rect: Rect) -> Option<(i32, i32)> {
    if rect.width <= 0
        || rect.height <= 0
        || crate::visibility::is_move_offscreen_sentinel_position(rect.x, rect.y)
    {
        return None;
    }
    Some((rect.x + rect.width / 2, rect.y + rect.height / 2))
}

/// Compute the center point for a cursor warp target in `rect`, optionally
/// clamped inside `bounds`. Rejects empty rects and MoveOffScreen sentinel
/// origins even when `bounds` is provided.
pub fn cursor_warp_point_in_bounds(rect: Rect, bounds: Option<Rect>) -> Option<(i32, i32)> {
    let (mut cx, mut cy) = cursor_warp_center_for_rect(rect)?;
    if let Some(bounds) = bounds.filter(|b| b.width > 0 && b.height > 0) {
        cx = cx.clamp(bounds.x, bounds.x.saturating_add(bounds.width - 1));
        cy = cy.clamp(bounds.y, bounds.y.saturating_add(bounds.height - 1));
    }
    Some((cx, cy))
}

/// Move the mouse cursor to `(x, y)` (the "mouse follows focus" behavior).
/// Skips MoveOffScreen sentinel coordinates.
pub fn warp_cursor_to_point(x: i32, y: i32) {
    if crate::visibility::is_move_offscreen_sentinel_position(x, y) {
        return;
    }
    unsafe {
        let _ = SetCursorPos(x, y);
    }
}

/// Move the mouse cursor to the center of `hwnd`, optionally clamped inside
/// `bounds`. Best-effort: does nothing if the handle is invalid, minimized,
/// parked off-screen, or its rect can't be read.
pub fn warp_cursor_to_window(hwnd: WindowId, bounds: Option<Rect>) {
    let Ok(hwnd) = window_id_to_hwnd(hwnd) else {
        return;
    };
    let rect = unsafe {
        // A minimized window reports off-screen (-32000, -32000) coordinates,
        // so warping to its rect would fling the cursor into the void.
        if !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        let mut rect = RECT::default();
        if GetWindowRect(hwnd, &mut rect).is_err() {
            return;
        }
        Rect::new(
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        )
    };
    if let Some((cx, cy)) = cursor_warp_point_in_bounds(rect, bounds) {
        unsafe {
            let _ = SetCursorPos(cx, cy);
        }
    }
}

/// Restore a minimized window without activating it.
///
/// The operation is idempotent: visible windows are left untouched. `ShowWindow`
/// reports the previous visibility state rather than restore success, so success
/// is determined by checking whether the window remains minimized afterward.
pub fn restore_window_no_activate(window_id: WindowId) -> Result<(), Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    unsafe {
        restore_window_no_activate_with(
            window_id,
            || IsWindow(Some(hwnd)).as_bool(),
            || IsIconic(hwnd).as_bool(),
            || {
                crate::window_ops::record_show_window("focus::restore_no_activate", hwnd);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            },
        )
    }
}

/// Upper bound on how long the style worker waits for an owner-thread
/// (`ShowWindowAsync`) restore to take effect before reporting the window as
/// still maximized. Short enough to keep admission snappy, long enough to
/// cover an owner that only pumps between frames.
pub(crate) const MAXIMIZED_ASYNC_RESTORE_WAIT_MS: u32 = 500;
const MAXIMIZED_ASYNC_RESTORE_POLL_MS: u32 = 10;

/// Restore a maximized window without activating it.
///
/// A cross-process `ShowWindow(SW_SHOWNOACTIVATE)` can deliver the window
/// position messages yet leave the window zoomed, so it may report success
/// while nothing changed. When that happens the restore is reposted to the
/// owner's thread with `ShowWindowAsync`, which runs the show in the window's
/// own context and so cannot be ignored the same way, nor block this worker on
/// a busy owner. The outcome is then polled for a bounded time.
///
/// `target_ok` reports that the admitted window is still live,
/// identity-matching and visible, independent of its zoom state. It is read
/// before every zoom result, because a destroyed or replaced handle makes
/// `IsZoomed` report false, which would otherwise look like a successful
/// restore.
pub(crate) fn restore_maximized_window_no_activate_with(
    window_id: WindowId,
    target_ok: impl Fn() -> bool,
    is_zoomed: impl Fn() -> bool,
    show_window: impl FnOnce(),
    show_window_async: impl FnOnce(),
    mut sleep: impl FnMut(u32),
) -> Result<(), Win32Error> {
    if !target_ok() {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    if !is_zoomed() {
        return Ok(());
    }
    show_window();
    if !target_ok() {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    if !is_zoomed() {
        return Ok(());
    }
    show_window_async();
    let mut waited_ms = 0;
    loop {
        if !target_ok() {
            return Err(Win32Error::WindowNotFound(window_id));
        }
        if !is_zoomed() {
            tracing::debug!(
                "Async fallback restored maximized window {} after {} ms",
                window_id,
                waited_ms
            );
            return Ok(());
        }
        if waited_ms >= MAXIMIZED_ASYNC_RESTORE_WAIT_MS {
            break;
        }
        sleep(MAXIMIZED_ASYNC_RESTORE_POLL_MS);
        waited_ms += MAXIMIZED_ASYNC_RESTORE_POLL_MS;
    }
    tracing::debug!(
        "Async fallback did not restore maximized window {} within {} ms",
        window_id,
        MAXIMIZED_ASYNC_RESTORE_WAIT_MS
    );
    Err(Win32Error::SetPositionFailed(format!(
        "Failed to restore maximized window {} without activation",
        window_id
    )))
}

fn restore_window_no_activate_with(
    window_id: WindowId,
    is_window: impl Fn() -> bool,
    is_iconic: impl Fn() -> bool,
    show_window: impl FnOnce(),
) -> Result<(), Win32Error> {
    if !is_window() {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    if !is_iconic() {
        return Ok(());
    }
    show_window();
    if !is_window() {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    if is_iconic() {
        return Err(Win32Error::SetPositionFailed(format!(
            "Failed to restore minimized window {} without activation",
            window_id
        )));
    }
    Ok(())
}

pub(crate) fn is_first_in_z_order_band(hwnd: windows::Win32::Foundation::HWND) -> bool {
    let is_topmost =
        |window| unsafe { GetWindowLongW(window, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0 != 0;
    unsafe { GetWindow(hwnd, GW_HWNDPREV).ok() }
        .is_none_or(|above| is_topmost(above) && !is_topmost(hwnd))
}

/// Maximum time to wait for a foreground or target thread to answer `WM_NULL`
/// before skipping `AttachThreadInput` and blocking focus calls. Provides
/// headroom over an ~80 ms busy app (including Windows timer jitter) while
/// keeping workspace switches past a frozen app bounded.
pub(crate) const FOCUS_OWNER_PROBE_TIMEOUT_MS: u32 = 150;

pub(crate) fn window_thread_answers(
    hwnd: windows::Win32::Foundation::HWND,
    thread_id: u32,
    current_thread: u32,
) -> bool {
    thread_id == current_thread
        || crate::placement::placement_owner_answers(hwnd, FOCUS_OWNER_PROBE_TIMEOUT_MS)
}

/// Return `fg`'s thread id when it is safe to attach to for a foreground
/// transition, or `0` if `fg` is null, belongs to `current_thread`, has no
/// thread, or fails the responsiveness probe. Reuses the already-probed result
/// when `fg` shares `target_thread` so the same thread is never probed twice.
pub(crate) fn foreground_thread_to_attach(
    fg: windows::Win32::Foundation::HWND,
    target_thread: u32,
    current_thread: u32,
) -> u32 {
    if fg.0.is_null() {
        return 0;
    }
    let fg_thread = unsafe { GetWindowThreadProcessId(fg, None) };
    if fg_thread == 0 || fg_thread == current_thread {
        return 0;
    }
    if fg_thread == target_thread || window_thread_answers(fg, fg_thread, current_thread) {
        fg_thread
    } else {
        0
    }
}

/// Outcome of a foreground activation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundRequestOutcome {
    Focused,
    TargetUnresponsive,
    NotFocused,
}

/// Non-blocking responsiveness check for a window's owner thread.
pub fn window_answers_within(window_id: WindowId, timeout_ms: u32) -> bool {
    let Ok(hwnd) = window_id_to_hwnd(window_id) else {
        return false;
    };
    let thread_id = unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return false;
        }
        GetWindowThreadProcessId(hwnd, None)
    };
    thread_id != 0
        && (thread_id == unsafe { GetCurrentThreadId() }
            || crate::placement::placement_owner_answers(hwnd, timeout_ms))
}

/// Set the foreground window, skipping unresponsive targets and foreground
/// threads so a frozen app cannot stall the caller.
pub fn set_foreground_window(hwnd: WindowId) -> Result<bool, Win32Error> {
    set_foreground_window_detailed(hwnd).map(|o| o == ForegroundRequestOutcome::Focused)
}

/// Like [`set_foreground_window`], distinguishing an unresponsive target.
pub fn set_foreground_window_detailed(
    hwnd: WindowId,
) -> Result<ForegroundRequestOutcome, Win32Error> {
    set_foreground_window_checked(hwnd, None)
}

fn set_foreground_window_checked(
    window_id: WindowId,
    expected_identity: Option<crate::window_identity::WindowIdentity>,
) -> Result<ForegroundRequestOutcome, Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;

    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(Win32Error::WindowNotFound(window_id));
        }

        let was_minimized = IsIconic(hwnd).as_bool();
        if expected_identity.is_none()
            && !was_minimized
            && GetForegroundWindow() == hwnd
            && is_first_in_z_order_band(hwnd)
        {
            return Ok(ForegroundRequestOutcome::Focused);
        }

        let target_thread = GetWindowThreadProcessId(hwnd, None);
        if target_thread == 0 {
            return Err(Win32Error::SetPositionFailed(format!(
                "GetWindowThreadProcessId returned 0 for window {}",
                window_id
            )));
        }
        let current_thread = GetCurrentThreadId();
        let target_answers = window_thread_answers(hwnd, target_thread, current_thread);
        if let Some(identity) = expected_identity {
            if !crate::window_identity::window_identity_matches(hwnd, identity) {
                return Ok(ForegroundRequestOutcome::NotFocused);
            }
            if !was_minimized && GetForegroundWindow() == hwnd && is_first_in_z_order_band(hwnd) {
                return Ok(ForegroundRequestOutcome::Focused);
            }
        }

        if !target_answers {
            return Ok(ForegroundRequestOutcome::TargetUnresponsive);
        }

        if was_minimized {
            crate::window_ops::record_show_window("focus::restore_minimized", hwnd);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            if IsIconic(hwnd).as_bool() {
                return Err(Win32Error::SetPositionFailed(format!(
                    "Failed to restore minimized window {} before setting foreground",
                    window_id
                )));
            }
        }

        let mut diagnostics: Vec<String> = Vec::new();

        // Attach our input queue to responsive foreground and target threads so
        // Windows permits the foreground change, including from an active holder
        // such as a borderless fullscreen game. Low-level keyboard hook delivery
        // does not grant the "last input event" foreground right that RegisterHotKey
        // provides; without the foreground attachment the window can scroll into
        // place but remain behind the foreground app.
        let fg = GetForegroundWindow();
        let foreground_thread = foreground_thread_to_attach(fg, target_thread, current_thread);
        let mut attached: Vec<u32> = Vec::new();
        for candidate in [foreground_thread, target_thread] {
            if candidate != 0 && candidate != current_thread && !attached.contains(&candidate) {
                if windows::Win32::System::Threading::AttachThreadInput(
                    current_thread,
                    candidate,
                    true,
                )
                .as_bool()
                {
                    attached.push(candidate);
                } else {
                    diagnostics.push(format!(
                        "AttachThreadInput attach failed (current_thread={}, other_thread={})",
                        current_thread, candidate
                    ));
                }
            }
        }

        crate::window_ops::record_set_foreground_window("focus::set_foreground", hwnd);
        let mut foreground_set = SetForegroundWindow(hwnd).as_bool();

        if !foreground_set {
            crate::window_ops::record_bring_window_to_top("focus::bring_to_top_fallback", hwnd);
            match BringWindowToTop(hwnd) {
                Ok(()) => {
                    crate::window_ops::record_set_foreground_window(
                        "focus::set_foreground_fallback",
                        hwnd,
                    );
                    foreground_set = SetForegroundWindow(hwnd).as_bool();
                    if !foreground_set {
                        diagnostics.push(
                            "SetForegroundWindow returned FALSE after BringWindowToTop fallback"
                                .to_string(),
                        );
                    }
                }
                Err(e) => diagnostics.push(format!("BringWindowToTop failed: {}", e)),
            }
        }

        // Detach every input queue we attached to.
        for thread in &attached {
            if !windows::Win32::System::Threading::AttachThreadInput(current_thread, *thread, false)
                .as_bool()
            {
                diagnostics.push(format!(
                    "AttachThreadInput detach failed (current_thread={}, other_thread={})",
                    current_thread, thread
                ));
            }
        }

        if foreground_set {
            if !diagnostics.is_empty() {
                tracing::warn!(
                    "Foreground set for window {} with warnings: {}",
                    window_id,
                    diagnostics.join("; ")
                );
            }
            return Ok(ForegroundRequestOutcome::Focused);
        }

        if diagnostics.is_empty() {
            // No explicit API error, but Windows denied foreground change.
            return Ok(ForegroundRequestOutcome::NotFocused);
        }

        Err(Win32Error::SetPositionFailed(format!(
            "Failed to set foreground window {}: {}",
            window_id,
            diagnostics.join("; ")
        )))
    }
}

/// Set foreground when `window_id` still matches `expected_token`, returning
/// `Ok(false)` without touching an unresponsive or mismatched target.
pub fn set_foreground_window_if_responsive(
    window_id: WindowId,
    expected_token: Option<u64>,
) -> Result<bool, Win32Error> {
    set_foreground_window_if_responsive_detailed(window_id, expected_token)
        .map(|o| o == ForegroundRequestOutcome::Focused)
}

/// Like [`set_foreground_window_if_responsive`], distinguishing an unresponsive target.
pub fn set_foreground_window_if_responsive_detailed(
    window_id: WindowId,
    expected_token: Option<u64>,
) -> Result<ForegroundRequestOutcome, Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    let Some(identity) = crate::window_identity::capture_window_identity(hwnd) else {
        return Ok(ForegroundRequestOutcome::NotFocused);
    };
    if expected_token.is_some_and(|token| identity.managed_lifetime_token != Some(token)) {
        return Ok(ForegroundRequestOutcome::NotFocused);
    }
    set_foreground_window_checked(window_id, Some(identity))
}

const RAISE_WINDOW_FLAGS: SET_WINDOW_POS_FLAGS =
    SET_WINDOW_POS_FLAGS(SWP_NOMOVE.0 | SWP_NOSIZE.0 | SWP_NOACTIVATE.0);

/// Raise a window within its existing z-order band without activating it.
pub fn raise_window_no_activate(window_id: WindowId) -> Result<(), Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(Win32Error::WindowNotFound(window_id));
        }
        crate::window_ops::record_set_window_pos(
            "focus::raise_no_activate",
            hwnd,
            RAISE_WINDOW_FLAGS,
        );
        SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, RAISE_WINDOW_FLAGS).map_err(|e| {
            Win32Error::SetPositionFailed(format!(
                "Failed to raise window {} without activation: {}",
                window_id, e
            ))
        })?;
    }
    Ok(())
}

/// Close a window by posting WM_CLOSE.
///
/// This is a graceful close that allows the application to handle cleanup.
pub fn close_window(hwnd: WindowId) -> Result<(), Win32Error> {
    let hwnd = window_id_to_hwnd(hwnd)?;
    unsafe {
        const WM_CLOSE: u32 = 0x0010;
        crate::window_ops::record_post_message("focus::close_window", hwnd);
        PostMessageW(
            Some(hwnd),
            WM_CLOSE,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        )
        .map_err(|e| {
            Win32Error::SetPositionFailed(format!("PostMessageW(WM_CLOSE) failed: {}", e))
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {

    #[test]
    fn floating_above_tiled_raise_flags_preserve_focus_and_geometry() {
        assert_eq!(
            RAISE_WINDOW_FLAGS.0,
            SWP_NOACTIVATE.0 | SWP_NOMOVE.0 | SWP_NOSIZE.0
        );
    }
    use super::*;

    /// Stand-in for one admitted target window: alive, identity-matching,
    /// visible and zoomed until the scripted action changes it. `generation`
    /// stands in for the identity and managed-lifetime token, which a handle
    /// recycled by a replacement window fails even while it is live and zoomed.
    #[derive(Default)]
    struct Target {
        alive: std::cell::Cell<bool>,
        visible: std::cell::Cell<bool>,
        zoomed: std::cell::Cell<bool>,
        generation: std::cell::Cell<u32>,
        async_posts: std::cell::Cell<u32>,
        slept_ms: std::cell::Cell<u32>,
    }

    impl Target {
        fn new() -> Self {
            Self {
                alive: std::cell::Cell::new(true),
                visible: std::cell::Cell::new(true),
                zoomed: std::cell::Cell::new(true),
                ..Default::default()
            }
        }

        fn is_zoomed(&self) -> bool {
            self.alive.get() && self.zoomed.get()
        }

        fn destroy(&self) {
            self.alive.set(false);
            self.zoomed.set(false);
        }

        /// The original is destroyed and a new window recycles the handle.
        fn recycle(&self) {
            self.alive.set(true);
            self.generation.set(self.generation.get() + 1);
        }

        fn hide(&self) {
            self.visible.set(false);
        }

        fn restore(&self) {
            self.zoomed.set(false);
        }

        fn run(&self, on_sync: impl FnOnce(), on_poll: impl Fn(u32)) -> Result<(), Win32Error> {
            let admitted_generation = self.generation.get();
            let is_target = || {
                self.alive.get()
                    && self.visible.get()
                    && self.generation.get() == admitted_generation
            };
            let mut polls = 0u32;
            restore_maximized_window_no_activate_with(
                42,
                is_target,
                || self.is_zoomed(),
                on_sync,
                || self.async_posts.set(self.async_posts.get() + 1),
                |ms| {
                    self.slept_ms.set(self.slept_ms.get() + ms);
                    on_poll(polls);
                    polls += 1;
                },
            )
        }
    }

    #[test]
    fn restore_maximized_without_activation_verifies_restored_state() {
        let target = Target::new();
        target.run(|| target.restore(), |_| {}).unwrap();

        assert!(!target.zoomed.get());
        assert_eq!(target.async_posts.get(), 0, "sync restore succeeded");
    }

    #[test]
    fn restore_maximized_without_activation_skips_normal_window() {
        let target = Target::new();
        target.zoomed.set(false);
        target
            .run(|| panic!("must not restore a normal window"), |_| {})
            .unwrap();

        assert_eq!(target.async_posts.get(), 0);
    }

    #[test]
    fn restore_maximized_without_activation_falls_back_to_owner_thread() {
        let target = Target::new();
        // The async post only lands on the second poll, mirroring an owner
        // thread that reaches its message queue after a short delay.
        target
            .run(
                || {},
                |poll| {
                    if poll == 1 {
                        target.restore();
                    }
                },
            )
            .unwrap();

        assert_eq!(target.async_posts.get(), 1, "fallback runs exactly once");
        assert_eq!(target.slept_ms.get(), 2 * MAXIMIZED_ASYNC_RESTORE_POLL_MS);
    }

    #[test]
    fn restore_maximized_without_activation_reports_window_that_ignores_fallback() {
        let target = Target::new();
        let result = target.run(|| {}, |_| {});

        assert!(matches!(result, Err(Win32Error::SetPositionFailed(_))));
        assert_eq!(
            target.slept_ms.get(),
            MAXIMIZED_ASYNC_RESTORE_WAIT_MS,
            "wait is bounded"
        );
    }

    #[test]
    fn restore_maximized_without_activation_skips_fallback_for_hidden_window() {
        let target = Target::new();
        // The owner hides the window while handling the synchronous attempt.
        let result = target.run(
            || target.hide(),
            |_| panic!("must not poll a hidden window"),
        );

        assert!(matches!(result, Err(Win32Error::WindowNotFound(42))));
        assert_eq!(
            target.async_posts.get(),
            0,
            "a hidden window must not be re-shown"
        );
    }

    #[test]
    fn restore_maximized_without_activation_skips_fallback_for_replacement_window() {
        let target = Target::new();
        // The synchronous attempt destroys the window and a still zoomed
        // replacement recycles the handle.
        let result = target.run(
            || target.recycle(),
            |_| panic!("must not poll a replacement window"),
        );

        assert!(matches!(result, Err(Win32Error::WindowNotFound(42))));
        assert_eq!(
            target.async_posts.get(),
            0,
            "the fallback must not restore a replacement"
        );
    }

    #[test]
    fn restore_maximized_without_activation_reports_destroyed_window_during_wait() {
        let target = Target::new();
        let result = target.run(
            || {},
            |poll| {
                if poll == 0 {
                    target.destroy();
                }
            },
        );

        assert!(matches!(result, Err(Win32Error::WindowNotFound(42))));
        assert_eq!(
            target.slept_ms.get(),
            MAXIMIZED_ASYNC_RESTORE_POLL_MS,
            "stops on the first poll that sees the window gone"
        );
    }

    #[test]
    fn restore_maximized_without_activation_sees_a_restore_at_the_last_poll() {
        let target = Target::new();
        let last_poll = MAXIMIZED_ASYNC_RESTORE_WAIT_MS / MAXIMIZED_ASYNC_RESTORE_POLL_MS;
        let result = target.run(
            || {},
            |poll| {
                if poll == last_poll - 1 {
                    target.restore();
                }
            },
        );

        result.unwrap();
        assert_eq!(target.slept_ms.get(), MAXIMIZED_ASYNC_RESTORE_WAIT_MS);
    }

    #[test]
    fn restore_maximized_without_activation_sees_destruction_at_the_last_poll() {
        let target = Target::new();
        let last_poll = MAXIMIZED_ASYNC_RESTORE_WAIT_MS / MAXIMIZED_ASYNC_RESTORE_POLL_MS;
        let result = target.run(
            || {},
            |poll| {
                if poll == last_poll - 1 {
                    target.destroy();
                }
            },
        );

        assert!(
            matches!(result, Err(Win32Error::WindowNotFound(42))),
            "destruction in the final interval is not a timeout"
        );
        assert_eq!(target.slept_ms.get(), MAXIMIZED_ASYNC_RESTORE_WAIT_MS);
    }

    #[test]
    fn restore_maximized_without_activation_rejects_dead_window() {
        let target = Target::new();
        target.destroy();
        let result = target.run(|| panic!("must not touch a dead window"), |_| {});

        assert!(matches!(result, Err(Win32Error::WindowNotFound(42))));
    }

    #[test]
    fn restore_without_activation_skips_visible_window() {
        let show_calls = std::cell::Cell::new(0);
        restore_window_no_activate_with(
            42,
            || true,
            || false,
            || show_calls.set(show_calls.get() + 1),
        )
        .unwrap();
        assert_eq!(show_calls.get(), 0);
    }

    #[test]
    fn restore_without_activation_verifies_restored_state() {
        let iconic = std::cell::Cell::new(true);
        restore_window_no_activate_with(42, || true, || iconic.get(), || iconic.set(false))
            .unwrap();
        assert!(!iconic.get());
    }

    #[test]
    fn restore_without_activation_rejects_dead_window() {
        let result = restore_window_no_activate_with(42, || false, || false, || {});
        assert!(matches!(result, Err(Win32Error::WindowNotFound(42))));
    }

    #[test]
    fn restore_without_activation_reports_window_that_stays_minimized() {
        let result = restore_window_no_activate_with(42, || true, || true, || {});
        assert!(matches!(result, Err(Win32Error::SetPositionFailed(_))));
    }

    #[test]
    fn restore_without_activation_rejects_window_destroyed_during_restore() {
        let alive = std::cell::Cell::new(true);
        let iconic = std::cell::Cell::new(true);
        let result = restore_window_no_activate_with(
            42,
            || alive.get(),
            || iconic.get(),
            || {
                iconic.set(false);
                alive.set(false);
            },
        );

        assert!(matches!(result, Err(Win32Error::WindowNotFound(42))));
    }

    #[test]
    fn restore_without_activation_zero_fails() {
        let result = restore_window_no_activate(0);
        assert!(matches!(result, Err(Win32Error::WindowNotFound(0))));
    }

    #[test]
    fn restore_without_activation_invalid_hwnd_fails() {
        let result = restore_window_no_activate(u64::MAX);
        assert!(matches!(result, Err(Win32Error::WindowNotFound(u64::MAX))));
    }

    #[test]
    fn test_set_foreground_window_zero_fails() {
        let result = set_foreground_window(0);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), Win32Error::WindowNotFound(0)));
    }

    #[test]
    fn window_thread_answers_skips_probe_for_current_thread() {
        let _ops = crate::window_ops::isolate_current_thread();
        let probes_before = crate::window_ops::snapshot()
            .sites
            .iter()
            .filter(|s| s.site == "placement::owner_answers_probe")
            .map(|s| s.counters.raw_api_calls + s.counters.cross_process_msgs)
            .sum::<u64>();
        let current = unsafe { GetCurrentThreadId() };
        assert!(window_thread_answers(
            windows::Win32::Foundation::HWND(std::ptr::null_mut()),
            current,
            current,
        ));
        let probes_after = crate::window_ops::snapshot()
            .sites
            .iter()
            .filter(|s| s.site == "placement::owner_answers_probe")
            .map(|s| s.counters.raw_api_calls + s.counters.cross_process_msgs)
            .sum::<u64>();
        assert_eq!(probes_after, probes_before);
    }

    // Behavior: foreground_thread_to_attach returns 0 for an unmarked frozen
    // foreground window without waiting for its pump, returns the thread id
    // for an ~80 ms busy window, and reuses target_thread without probing twice.
    // Regression: fails on 781cb408, which returned fg_thread non-zero for
    // unmarked windows without probing.
    #[test]
    fn foreground_thread_to_attach_guards_frozen_and_allows_slow_and_same_thread() {
        let _ops = crate::window_ops::isolate_current_thread();
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::sync::{mpsc, Arc};
        use std::time::{Duration, Instant};
        use windows::core::w;
        use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetPropW,
            PeekMessageW, PostThreadMessageW, SetPropW, SetWindowLongPtrW, GWLP_WNDPROC, MSG,
            PM_REMOVE, WM_NULL, WM_QUIT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
        };

        struct Control {
            null_probes: AtomicUsize,
            null_delay_ms: AtomicU64,
            pause: AtomicBool,
            paused: AtomicBool,
            quit: AtomicBool,
        }

        unsafe extern "system" fn proc(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if message == WM_NULL {
                let ptr = GetPropW(hwnd, w!("LeopardWMFgAttachControl")).0;
                if !ptr.is_null() {
                    let control = &*(ptr as *const Control);
                    control.null_probes.fetch_add(1, Ordering::SeqCst);
                    let delay = control.null_delay_ms.load(Ordering::SeqCst);
                    if delay > 0 {
                        std::thread::sleep(Duration::from_millis(delay));
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }

        struct Owner {
            hwnd: HWND,
            thread_id: u32,
            control: Arc<Control>,
            join: Option<std::thread::JoinHandle<()>>,
        }

        impl Owner {
            fn spawn(null_delay_ms: u64, pause: bool) -> Self {
                let control = Arc::new(Control {
                    null_probes: AtomicUsize::new(0),
                    null_delay_ms: AtomicU64::new(null_delay_ms),
                    pause: AtomicBool::new(pause),
                    paused: AtomicBool::new(false),
                    quit: AtomicBool::new(false),
                });
                let tc = Arc::clone(&control);
                let (tx, rx) = mpsc::channel();
                let join = std::thread::spawn(move || unsafe {
                    let hwnd = CreateWindowExW(
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                        w!("STATIC"),
                        w!("foreground_thread_to_attach fixture"),
                        WS_OVERLAPPEDWINDOW,
                        40,
                        40,
                        200,
                        150,
                        None,
                        None,
                        None,
                        None,
                    )
                    .unwrap();
                    SetPropW(
                        hwnd,
                        w!("LeopardWMFgAttachControl"),
                        Some(HANDLE(Arc::as_ptr(&tc) as *mut _)),
                    )
                    .unwrap();
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc as *const () as isize);
                    tx.send((hwnd.0 as usize, GetCurrentThreadId())).unwrap();
                    let mut msg = MSG::default();
                    loop {
                        if tc.quit.load(Ordering::SeqCst) {
                            break;
                        }
                        if tc.pause.load(Ordering::SeqCst) {
                            tc.paused.store(true, Ordering::SeqCst);
                            std::thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        tc.paused.store(false, Ordering::SeqCst);
                        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            if msg.message == WM_QUIT {
                                tc.quit.store(true, Ordering::SeqCst);
                                break;
                            }
                            DispatchMessageW(&msg);
                            if tc.pause.load(Ordering::SeqCst) || tc.quit.load(Ordering::SeqCst) {
                                break;
                            }
                        }
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    let _ = DestroyWindow(hwnd);
                });
                let (raw, thread_id) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
                if pause {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !control.paused.load(Ordering::SeqCst) {
                        assert!(Instant::now() < deadline, "fixture pump did not pause");
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
                Self {
                    hwnd: HWND(raw as *mut _),
                    thread_id,
                    control,
                    join: Some(join),
                }
            }
        }

        impl Drop for Owner {
            fn drop(&mut self) {
                self.control.quit.store(true, Ordering::SeqCst);
                self.control.pause.store(false, Ordering::SeqCst);
                unsafe {
                    let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
                if let Some(join) = self.join.take() {
                    join.join().unwrap();
                }
            }
        }

        let probe_count = || {
            crate::window_ops::snapshot()
                .sites
                .iter()
                .filter(|s| s.site == "placement::owner_answers_probe")
                .map(|s| s.counters.raw_api_calls + s.counters.cross_process_msgs)
                .sum::<u64>()
        };
        let current = unsafe { GetCurrentThreadId() };

        // 1. Unmarked frozen foreground window -> probed, returns 0, pump stays paused.
        {
            let frozen = Owner::spawn(0, true);
            assert!(!crate::placement::is_marked_placement_owner(
                frozen.hwnd.0 as usize as u64
            ));
            let before = probe_count();
            let started = Instant::now();
            let attach = foreground_thread_to_attach(frozen.hwnd, current.wrapping_add(1), current);
            assert_eq!(attach, 0);
            assert!(started.elapsed() < Duration::from_millis(750));
            assert!(probe_count() > before);
            assert!(frozen.control.paused.load(Ordering::SeqCst));
        }

        // 2. ~80 ms slow-but-responsive window -> probed, returns its thread id.
        {
            let slow = Owner::spawn(80, false);
            let before = probe_count();
            let attach = foreground_thread_to_attach(slow.hwnd, current.wrapping_add(1), current);
            assert_eq!(attach, slow.thread_id);
            assert!(probe_count() > before && slow.control.null_probes.load(Ordering::SeqCst) == 1);
        }

        // 3. fg_thread == target_thread -> returns target_thread without probing again.
        {
            let same = Owner::spawn(0, true);
            let before = probe_count();
            let attach = foreground_thread_to_attach(same.hwnd, same.thread_id, current);
            assert_eq!(attach, same.thread_id);
            assert_eq!(probe_count(), before);
            assert_eq!(same.control.null_probes.load(Ordering::SeqCst), 0);
            assert!(same.control.paused.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn test_set_foreground_window_invalid_hwnd_fails() {
        let result = set_foreground_window(u64::MAX);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            Win32Error::WindowNotFound(u64::MAX)
        ));
    }

    #[test]
    fn test_raise_window_no_activate_zero_fails() {
        let result = raise_window_no_activate(0);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), Win32Error::WindowNotFound(0)));
    }

    #[test]
    fn test_raise_window_no_activate_invalid_hwnd_fails() {
        let result = raise_window_no_activate(u64::MAX);
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            Win32Error::WindowNotFound(u64::MAX)
        ));
    }

    #[test]
    fn test_close_window_zero_fails() {
        let result = close_window(0);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), Win32Error::WindowNotFound(0)));
    }

    #[test]
    fn cursor_warp_center_handles_normal_negative_empty_and_sentinel_rects() {
        let sentinel = crate::MOVE_OFFSCREEN_SENTINEL_COORD;
        assert_eq!(
            cursor_warp_center_for_rect(Rect::new(100, 200, 800, 600)),
            Some((500, 500))
        );
        // Secondary monitors left of or above the primary carry negative origins
        // that are valid desktop coordinates, not parked sentinel positions.
        assert_eq!(
            cursor_warp_center_for_rect(Rect::new(-1920, -100, 960, 1080)),
            Some((-1440, 440))
        );
        assert_eq!(
            cursor_warp_center_for_rect(Rect::new(100, 200, 0, 600)),
            None
        );
        assert_eq!(
            cursor_warp_center_for_rect(Rect::new(100, 200, 800, -1)),
            None
        );
        assert_eq!(
            cursor_warp_center_for_rect(Rect::new(sentinel, sentinel, 800, 600)),
            None
        );

        let bounds = Rect::new(0, 0, 1000, 800);
        let neg_bounds = Rect::new(-1920, -1080, 1920, 1080);
        let point_cases = [
            // Inside bounds stays unchanged.
            (
                Rect::new(100, 200, 800, 400),
                Some(bounds),
                Some((500, 400)),
            ),
            // Out-of-bounds centers clamp on all four sides to inclusive max bounds - 1.
            (Rect::new(-500, 100, 600, 400), Some(bounds), Some((0, 300))),
            (
                Rect::new(800, 100, 600, 400),
                Some(bounds),
                Some((999, 300)),
            ),
            (Rect::new(100, -500, 400, 600), Some(bounds), Some((300, 0))),
            (
                Rect::new(100, 600, 400, 600),
                Some(bounds),
                Some((300, 799)),
            ),
            // Negative multi-monitor centers inside negative bounds are preserved.
            (
                Rect::new(-1920, -1080, 960, 540),
                Some(neg_bounds),
                Some((-1440, -810)),
            ),
            // Unbounded leaves negative centers intact.
            (Rect::new(-500, -400, 400, 200), None, Some((-300, -300))),
            // Empty or sentinel rects stay rejected even with valid bounds.
            (Rect::new(100, 200, 0, 600), Some(bounds), None),
            (Rect::new(100, 200, 800, -1), Some(bounds), None),
            (Rect::new(sentinel, sentinel, 800, 600), Some(bounds), None),
        ];
        for (rect, rect_bounds, expected) in point_cases {
            assert_eq!(
                cursor_warp_point_in_bounds(rect, rect_bounds),
                expected,
                "rect={rect:?}, bounds={rect_bounds:?}"
            );
        }
    }
}
