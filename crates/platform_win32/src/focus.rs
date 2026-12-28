//! Foreground/focus management and graceful window close.

use crate::types::Win32Error;
use crate::window_id_to_hwnd;
use leopardwm_core_layout::{Rect, WindowId};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetLastInputInfo, SendInput, INPUT, INPUT_0, INPUT_MOUSE, LASTINPUTINFO, MOUSEINPUT,
    MOUSE_EVENT_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, PostMessageW, SetCursorPos, SetForegroundWindow,
    SetWindowPos, ShowWindow, ShowWindowAsync, GWL_EXSTYLE, GW_HWNDPREV, HWND_TOP,
    SET_WINDOW_POS_FLAGS, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SW_RESTORE,
    SW_SHOWNOACTIVATE, WS_EX_TOPMOST,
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
    last_input_time_ms().map(|dw_time| unsafe { GetTickCount() }.wrapping_sub(dw_time))
}

pub(crate) fn last_input_time_ms() -> Option<u32> {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe { GetLastInputInfo(&mut lii) }
        .as_bool()
        .then_some(lii.dwTime)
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

/// Restore a minimized window without activating it or blocking on an
/// unresponsive foreign owner.
///
/// If the owner is already marked unresponsive or does not answer a bounded
/// `WM_NULL` probe, this fails without posting `ShowWindow` or
/// `ShowWindowAsync`, avoiding a queued late restore. On an answering owner it
/// posts `ShowWindowAsync(SW_SHOWNOACTIVATE)` and polls until a real deadline.
pub fn restore_minimized_window_no_activate_async(
    window_id: WindowId,
    expected_token: Option<u64>,
) -> Result<(), Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    let Some(identity) = crate::window_identity::capture_window_identity(hwnd) else {
        return Err(Win32Error::WindowNotFound(window_id));
    };
    if expected_token.is_some_and(|token| identity.managed_lifetime_token != Some(token)) {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    if !unsafe { IsIconic(hwnd).as_bool() } {
        return Ok(());
    }
    if crate::placement::is_marked_placement_owner(window_id)
        || !window_thread_answers(hwnd, identity.thread_id, unsafe { GetCurrentThreadId() })
    {
        return Err(Win32Error::SetPositionFailed(format!(
            "Owner of minimized window {} is unresponsive; skipping restore",
            window_id
        )));
    }
    if !crate::window_identity::window_identity_matches(hwnd, identity) {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    if !unsafe { IsIconic(hwnd).as_bool() } {
        return Ok(());
    }
    crate::window_ops::record_show_window_async("focus::restore_minimized_async", hwnd);
    if !unsafe { ShowWindowAsync(hwnd, SW_SHOWNOACTIVATE) }.as_bool() {
        return Err(Win32Error::SetPositionFailed(format!(
            "ShowWindowAsync failed to restore minimized window {}",
            window_id
        )));
    }
    let deadline = std::time::Instant::now()
        + std::time::Duration::from_millis(u64::from(MAXIMIZED_ASYNC_RESTORE_WAIT_MS));
    loop {
        if !crate::window_identity::window_identity_matches(hwnd, identity) {
            return Err(Win32Error::WindowNotFound(window_id));
        }
        if !unsafe { IsIconic(hwnd).as_bool() } {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err(Win32Error::SetPositionFailed(format!(
                "Timed out restoring minimized window {} asynchronously",
                window_id
            )));
        }
        std::thread::sleep(std::time::Duration::from_millis(u64::from(
            MAXIMIZED_ASYNC_RESTORE_POLL_MS,
        )));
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

/// Result of probing the current foreground window before `AttachThreadInput`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ForegroundAttach {
    None,
    Thread(u32),
    Unresponsive,
}

impl ForegroundAttach {
    pub(crate) fn thread_id(self) -> u32 {
        match self {
            Self::Thread(id) => id,
            Self::None | Self::Unresponsive => 0,
        }
    }

    pub(crate) fn needs_unlock_input(self) -> bool {
        self == Self::Unresponsive
    }

    /// On an unanswered foreground window, send one empty tagged mouse input
    /// with the prior non-zero tick, rechecking foreground and `target_ok`
    /// before and after. Returns `None` if cancelled; otherwise `Some(sent)`.
    pub(crate) fn try_unlock(
        self,
        expected_fg: HWND,
        target_ok: impl Fn() -> bool,
    ) -> Option<bool> {
        if !self.needs_unlock_input() {
            return Some(false);
        }
        let unchanged = || unsafe { GetForegroundWindow() } == expected_fg && target_ok();
        if !unchanged() {
            return None;
        }
        let sent = build_unlock_input(last_input_time_ms()).is_some_and(|input| unsafe {
            SendInput(
                std::slice::from_ref(&input),
                std::mem::size_of::<INPUT>() as i32,
            ) == 1
        });
        unchanged().then_some(sent)
    }
}

fn build_unlock_input(prior_time: Option<u32>) -> Option<INPUT> {
    // Zero asks SendInput to stamp the current tick, resetting idle attribution.
    let time = prior_time.filter(|&t| t != 0)?;
    Some(INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: MOUSE_EVENT_FLAGS(0),
                time,
                dwExtraInfo: crate::user_press::SELF_INJECTED_INPUT_TAG,
                ..Default::default()
            },
        },
    })
}

fn final_refusal_outcome(
    fg_attach: ForegroundAttach,
    original_fg: HWND,
    final_fg: HWND,
) -> Option<ForegroundRequestOutcome> {
    (fg_attach.needs_unlock_input() && !original_fg.0.is_null() && final_fg == original_fg)
        .then_some(ForegroundRequestOutcome::RefusedWithUnresponsiveForeground(
            original_fg.0 as WindowId,
        ))
}

/// Distinguish an unanswered foreground thread from null, current, or shared
/// threads. Reuses the already-probed result when `fg` shares `target_thread`
/// so the same thread is never probed twice.
pub(crate) fn probe_foreground_attach(
    fg: windows::Win32::Foundation::HWND,
    target_thread: u32,
    current_thread: u32,
) -> ForegroundAttach {
    if fg.0.is_null() {
        return ForegroundAttach::None;
    }
    let fg_thread = unsafe { GetWindowThreadProcessId(fg, None) };
    if fg_thread == 0 || fg_thread == current_thread {
        return ForegroundAttach::None;
    }
    if fg_thread == target_thread || window_thread_answers(fg, fg_thread, current_thread) {
        ForegroundAttach::Thread(fg_thread)
    } else {
        ForegroundAttach::Unresponsive
    }
}

/// Outcome of a foreground activation request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundRequestOutcome {
    Focused,
    TargetUnresponsive,
    RefusedWithUnresponsiveForeground(WindowId),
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

pub(crate) fn set_foreground_window_checked(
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
        let fg_attach = probe_foreground_attach(fg, target_thread, current_thread);
        let mut attached: Vec<u32> = Vec::new();
        for candidate in [fg_attach.thread_id(), target_thread] {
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

        let Some(unlock_sent) = fg_attach.try_unlock(fg, || {
            expected_identity
                .is_none_or(|id| crate::window_identity::window_identity_matches(hwnd, id))
        }) else {
            for thread in &attached {
                let _ = AttachThreadInput(current_thread, *thread, false);
            }
            return Ok(ForegroundRequestOutcome::NotFocused);
        };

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

        if fg_attach.needs_unlock_input() {
            let final_fg = GetForegroundWindow();
            let outcome = final_refusal_outcome(fg_attach, fg, final_fg)
                .unwrap_or(ForegroundRequestOutcome::NotFocused);
            tracing::warn!(
                target = window_id,
                original_fg = (!fg.0.is_null()).then_some(fg.0 as WindowId),
                final_fg = (!final_fg.0.is_null()).then_some(final_fg.0 as WindowId),
                unlock_sent,
                attached = attached.len(),
                diagnostics = %diagnostics.join("; "),
                "Foreground change refused against unresponsive foreground"
            );
            return Ok(outcome);
        }

        if diagnostics.is_empty() {
            tracing::warn!(
                target = window_id,
                original_fg = (!fg.0.is_null()).then_some(fg.0 as WindowId),
                ?fg_attach,
                "Foreground change refused"
            );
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

/// The window to insert `hwnd` after so that it comes next once the foreground
/// window closes.
pub(crate) fn behind_foreground(hwnd: HWND) -> HWND {
    let topmost = |id: WindowId| crate::floating_topmost::is_topmost(HWND(id as usize as *mut _));
    let own_id = hwnd.0 as usize as WindowId;
    // It would lose that behind an ordinary window.
    if topmost(own_id) {
        return HWND_TOP;
    }
    let windows = crate::floating_topmost::z_order();
    let windows = windows.into_iter().filter(|&id| id != own_id);
    last_in_front(windows.map(|id| (id, topmost(id))), get_foreground_window())
        .map_or(HWND_TOP, |id| HWND(id as usize as *mut _))
}

/// Which of `windows`, (id, always on top) front to back, an ordinary window
/// next in line goes behind: `foreground`, or all always-on-top ones if that is
/// one of them. `HWND_TOP` does not get past the ordinary windows of other apps
/// from the background.
fn last_in_front(
    windows: impl Iterator<Item = (WindowId, bool)>,
    foreground: Option<WindowId>,
) -> Option<WindowId> {
    let mut last_topmost = None;
    for (id, topmost) in windows {
        if topmost {
            last_topmost = Some(id);
        } else if Some(id) == foreground {
            return foreground;
        }
    }
    last_topmost
}

/// Make a window the one Windows activates when the foreground window closes,
/// without activating it now.
pub fn stack_behind_foreground(window_id: WindowId) -> Result<(), Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    let flags = RAISE_WINDOW_FLAGS | SWP_ASYNCWINDOWPOS;
    crate::window_ops::record_set_window_pos("focus::stack_behind_foreground", hwnd, flags);
    unsafe { SetWindowPos(hwnd, Some(behind_foreground(hwnd)), 0, 0, 0, 0, flags) }.map_err(|e| {
        Win32Error::SetPositionFailed(format!(
            "Failed to stack window {window_id} behind the foreground window: {e}"
        ))
    })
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
    fn next_in_line_goes_behind_the_foreground_and_everything_always_on_top() {
        let behind = |windows: &[(u64, bool)], foreground| {
            super::last_in_front(windows.iter().copied(), foreground)
        };
        let windows = [(1, true), (2, true), (3, false), (4, false)];
        assert_eq!(behind(&windows, Some(3)), Some(3));
        assert_eq!(behind(&windows, Some(4)), Some(4));
        assert_eq!(behind(&windows, Some(1)), Some(2));
        assert_eq!(behind(&windows, None), Some(2));
        assert_eq!(behind(&[(3, false)], None), None);
    }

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

    // Behavior: probe_foreground_attach distinguishes None, Unresponsive
    // (without waiting for a frozen pump), and Thread(tid) for slow/shared owners.
    // Regression: fails when unanswered foreground probes collapse to 0 alongside
    // null, current, or shared-thread cases.
    #[test]
    fn probe_foreground_attach_distinguishes_none_frozen_and_responsive() {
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
                        w!("probe_foreground_attach fixture"),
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

        // 0. Null foreground and current thread report ForegroundAttach::None.
        assert_eq!(
            probe_foreground_attach(HWND(std::ptr::null_mut()), current.wrapping_add(1), current),
            ForegroundAttach::None
        );

        // 1. Unmarked frozen foreground window -> probed, Unresponsive, pump stays paused.
        {
            let frozen = Owner::spawn(0, true);
            assert!(!crate::placement::is_marked_placement_owner(
                frozen.hwnd.0 as usize as u64
            ));
            let before = probe_count();
            let started = Instant::now();
            let attach = probe_foreground_attach(frozen.hwnd, current.wrapping_add(1), current);
            assert_eq!(attach, ForegroundAttach::Unresponsive);
            assert_eq!(attach.thread_id(), 0);
            assert!(started.elapsed() < Duration::from_millis(750));
            assert!(probe_count() > before);
            assert!(frozen.control.paused.load(Ordering::SeqCst));
        }

        // 2. ~80 ms slow-but-responsive window -> probed, returns Thread(tid).
        {
            let slow = Owner::spawn(80, false);
            let before = probe_count();
            let attach = probe_foreground_attach(slow.hwnd, current.wrapping_add(1), current);
            assert_eq!(attach, ForegroundAttach::Thread(slow.thread_id));
            assert!(probe_count() > before && slow.control.null_probes.load(Ordering::SeqCst) == 1);
        }

        // 3. fg_thread == target_thread -> returns Thread(target_thread) without probing again.
        {
            let same = Owner::spawn(0, true);
            let before = probe_count();
            let attach = probe_foreground_attach(same.hwnd, same.thread_id, current);
            assert_eq!(attach, ForegroundAttach::Thread(same.thread_id));
            assert_eq!(probe_count(), before);
            assert_eq!(same.control.null_probes.load(Ordering::SeqCst), 0);
            assert!(same.control.paused.load(Ordering::SeqCst));
        }
    }

    // Behavior: only Unresponsive needs unlock input; empty mouse input keeps
    // prior non-zero input time, tags SELF_INJECTED_INPUT_TAG with zero flags,
    // cancels when target_ok is false, and preserves the original blocker only
    // while foreground stays unchanged on refusal.
    #[test]
    fn unlock_input_attribution_cancellation_and_refusal_outcome() {
        let blocker = HWND(0x1010 as *mut _);
        let other = HWND(0x2020 as *mut _);

        assert!(!ForegroundAttach::None.needs_unlock_input());
        assert!(!ForegroundAttach::Thread(7).needs_unlock_input());
        assert!(ForegroundAttach::Unresponsive.needs_unlock_input());

        assert!(build_unlock_input(None).is_none());
        assert!(build_unlock_input(Some(0)).is_none());
        let built = build_unlock_input(Some(12345)).expect("non-zero timestamp builds input");
        assert_eq!(built.r#type, INPUT_MOUSE);
        let mi = unsafe { built.Anonymous.mi };
        assert_eq!(
            (
                mi.dx,
                mi.dy,
                mi.mouseData,
                mi.dwFlags,
                mi.time,
                mi.dwExtraInfo
            ),
            (
                0,
                0,
                0,
                MOUSE_EVENT_FLAGS(0),
                12345,
                crate::user_press::SELF_INJECTED_INPUT_TAG
            )
        );

        assert_eq!(
            ForegroundAttach::Unresponsive.try_unlock(unsafe { GetForegroundWindow() }, || false),
            None
        );

        assert_eq!(
            final_refusal_outcome(ForegroundAttach::Unresponsive, blocker, blocker),
            Some(ForegroundRequestOutcome::RefusedWithUnresponsiveForeground(
                blocker.0 as WindowId
            ))
        );
        assert_eq!(
            final_refusal_outcome(ForegroundAttach::Unresponsive, blocker, other),
            None
        );
        assert_eq!(
            final_refusal_outcome(ForegroundAttach::Thread(7), blocker, blocker),
            None
        );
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
