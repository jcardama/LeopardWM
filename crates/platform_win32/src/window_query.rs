//! Read-only window state queries: validity, visibility, rects, icons, cursor.

use leopardwm_core_layout::{Rect, WindowId};
use std::ffi::c_void;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, GWL_STYLE, WS_CAPTION,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_THICKFRAME,
};

/// Query DWM for the window's corner-rounding preference and map to a pixel
/// radius matching what Windows itself draws.
///
/// Returns `Some(radius_px)` only when the app has *explicitly* opted into
/// a non-default corner preference (`DONOTROUND` → 0, `ROUNDSMALL` → 4,
/// `ROUND` → 8). `DWMWCP_DEFAULT` (the value every app gets unless it
/// overrides it) returns `None`, because it tells you nothing about what
/// the app actually paints — Mozilla's PiP, Chromium custom-frame popups,
/// and similar apps report DEFAULT while drawing their own square edges.
/// Callers should fall back to a sensible default (or a class-based match
/// list) when `None` is returned.
pub fn get_window_corner_radius(hwnd: WindowId) -> Option<f32> {
    if hwnd == 0 {
        return None;
    }
    const DWMWA_WINDOW_CORNER_PREFERENCE: i32 = 33;
    const DWMWCP_DONOTROUND: u32 = 1;
    const DWMWCP_ROUND: u32 = 2;
    const DWMWCP_ROUNDSMALL: u32 = 3;
    unsafe {
        let target = HWND(hwnd as *mut c_void);
        if !IsWindow(Some(target)).as_bool() {
            return None;
        }
        let mut pref: u32 = 0;
        let result = DwmGetWindowAttribute(
            target,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(DWMWA_WINDOW_CORNER_PREFERENCE),
            &mut pref as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if result.is_err() {
            return None;
        }
        match pref {
            DWMWCP_DONOTROUND => Some(0.0),
            DWMWCP_ROUND => Some(8.0),
            DWMWCP_ROUNDSMALL => Some(4.0),
            _ => None,
        }
    }
}

/// Fetch the window's small icon as a raw `HICON` handle. Resolution order:
/// 1. `SendMessageTimeoutW(WM_GETICON, ICON_SMALL2)` (taskbar size — preferred)
/// 2. `SendMessageTimeoutW(WM_GETICON, ICON_SMALL)` (legacy)
/// 3. `GetClassLongPtrW(GCLP_HICONSM)` (class-registered small)
/// 4. `SendMessageTimeoutW(WM_GETICON, ICON_BIG)` (big icon, scaled down by caller)
/// 5. `GetClassLongPtrW(GCLP_HICON)` (class-registered big)
///
/// The returned handle is owned by the app (not by us); callers must NOT
/// `DestroyIcon` it. Returned as `isize` to keep the value `Send`/`Sync`
/// across thread boundaries — convert back to `HICON` at the call site.
/// Returns `None` if every probe fails (e.g. iconless tool windows).
pub fn get_window_icon(hwnd: WindowId) -> Option<isize> {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassLongPtrW, SendMessageTimeoutW, GCLP_HICON, GCLP_HICONSM, ICON_BIG, ICON_SMALL,
        ICON_SMALL2, SEND_MESSAGE_TIMEOUT_FLAGS, SMTO_ABORTIFHUNG, WM_GETICON,
    };
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let target = HWND(hwnd as *mut c_void);
        if !IsWindow(Some(target)).as_bool() {
            return None;
        }
        // Bound each icon message probe so a frozen app cannot stall the daemon
        // indefinitely. SMTO_ABORTIFHUNG can return before the 50 ms timeout for
        // an unresponsive owner; 50 ms allows normal Win32 response time, but a
        // timed-out probe can still exceed an animation frame budget.
        let smto: SEND_MESSAGE_TIMEOUT_FLAGS = SMTO_ABORTIFHUNG;
        let timeout_ms: u32 = 50;
        let probe = |wparam: usize| -> Option<isize> {
            let mut out: usize = 0;
            crate::window_ops::record_send_message_timeout("window_query::get_window_icon", target);
            let result = SendMessageTimeoutW(
                target,
                WM_GETICON,
                WPARAM(wparam),
                LPARAM(0),
                smto,
                timeout_ms,
                Some(&mut out as *mut usize),
            );
            if result.0 == 0 || out == 0 {
                None
            } else {
                Some(out as isize)
            }
        };
        for kind in [ICON_SMALL2, ICON_SMALL] {
            if let Some(h) = probe(kind as usize) {
                return Some(h);
            }
        }
        let class_small = GetClassLongPtrW(target, GCLP_HICONSM);
        if class_small != 0 {
            return Some(class_small as isize);
        }
        if let Some(h) = probe(ICON_BIG as usize) {
            return Some(h);
        }
        let class_big = GetClassLongPtrW(target, GCLP_HICON);
        if class_big != 0 {
            return Some(class_big as isize);
        }
        None
    }
}

/// The minimized (iconic) state of a window: `None` if a validity check fails,
/// otherwise `Some(is_iconic)`. This is a best-effort read, not an atomic snapshot.
pub fn window_minimized_state(hwnd: WindowId) -> Option<bool> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut c_void);
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        let iconic = IsIconic(hwnd).as_bool();
        // `IsIconic` also returns false for a window destroyed between the check
        // above and here, which would read as "restored" and wrongly clear its
        // minimized flag. Re-check liveness on a false result and report dead.
        if !iconic && !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        Some(iconic)
    }
}

/// Check if a window is in the maximized (zoomed) state.
pub fn is_window_maximized(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut c_void);
        IsWindow(Some(hwnd)).as_bool() && !IsIconic(hwnd).as_bool() && {
            use windows::Win32::UI::WindowsAndMessaging::IsZoomed;
            IsZoomed(hwnd).as_bool()
        }
    }
}

fn is_dialog_like_style(style: u32) -> bool {
    let has_caption = style & WS_CAPTION.0 == WS_CAPTION.0;
    let has_min = style & WS_MINIMIZEBOX.0 != 0;
    let has_max = style & WS_MAXIMIZEBOX.0 != 0;
    has_caption && !has_min && !has_max
}

/// Whether a window looks like a dialog (a title bar but no minimize or maximize
/// button) rather than a primary application window. Progress and notification
/// dialogs typically have neither button, which distinguishes them even when
/// resizable. Requiring *both* absent is deliberate: custom-titlebar apps
/// (Chrome, Slack, Windows Terminal) draw their own controls but still keep a
/// real `WS_MINIMIZEBOX`, so the minimize bit alone keeps them out of this set.
/// Used to leave dialog-like windows unmanaged instead of tiling them.
pub fn is_dialog_like_window(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    let style = unsafe { GetWindowLongW(HWND(hwnd as *mut c_void), GWL_STYLE) as u32 };
    is_dialog_like_style(style)
}

fn is_fixed_caption_style(style: u32) -> bool {
    style & WS_CAPTION.0 == WS_CAPTION.0
        && style & WS_MINIMIZEBOX.0 != 0
        && style & WS_THICKFRAME.0 == 0
        && style & WS_MAXIMIZEBOX.0 == 0
}

/// Whether a window has a caption and minimize box but no resize frame or maximize box.
pub fn is_fixed_caption_window(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    let style = unsafe { GetWindowLongW(HWND(hwnd as *mut c_void), GWL_STYLE) as u32 };
    is_fixed_caption_style(style)
}

/// Whether a window has neither a caption nor a minimize box: the shape of an
/// ephemeral popup (e.g. an Electron notification toast) rather than a real
/// application window. Real top-level windows, even custom-titlebar ones
/// (Chrome, Slack, Edge), keep a `WS_MINIMIZEBOX`; frameless transients do not
/// (same insight as [`is_dialog_like_window`]). Used to scope transient-window
/// suppression so a legitimate window the user dismissed quickly (e.g. Edge's
/// download popup) is not poisoned for the suppression TTL on reopen.
pub fn is_frameless_popup(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    let style = unsafe { GetWindowLongW(HWND(hwnd as *mut c_void), GWL_STYLE) as u32 };
    // GetWindowLongW returns 0 on failure (bad/destroying handle, access denied).
    // A real top-level window always has some style bits, so treat 0 as "can't
    // tell" and decline to suppress, rather than misclassifying it as frameless.
    if style == 0 {
        return false;
    }
    is_frameless_popup_style(style)
}

fn is_frameless_popup_style(style: u32) -> bool {
    let has_caption = style & WS_CAPTION.0 == WS_CAPTION.0;
    let has_min = style & WS_MINIMIZEBOX.0 != 0;
    !has_caption && !has_min
}

/// Whether a window has no full caption, minimize box or resize border: a helper
/// shape rather than a resizable primary window. Zen/Firefox's untitled first-run
/// `MozillaDialogClass` window (style `0x16880080`) is one observed example.
/// Admission leaves untitled matches unmanaged unless they cover a monitor or a
/// user Tile/Float rule overrides; this predicate only checks the style.
pub fn is_frameless_fixed_size_window(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    let style = unsafe { GetWindowLongW(HWND(hwnd as *mut c_void), GWL_STYLE) as u32 };
    // A failed style query must not exclude an otherwise eligible window.
    style != 0 && is_frameless_fixed_size_style(style)
}

/// Whether `hwnd` is a captionless window covering its whole monitor, i.e. a
/// borderless-fullscreen app (such as a browser in F11 fullscreen or a game).
///
/// Admission leaves these unmanaged when `ignore_fullscreen_windows` is set,
/// and modifier-drag must not grab them either: dragging a fullscreen app by a
/// held modifier would move it out of fullscreen and strand it mid-screen.
///
/// A captionless window sized to the *work area* (taskbar still visible) does
/// not match, because the monitor rect includes the taskbar band. Maximized
/// windows are already skipped by `IsZoomed` in the caller and normally keep
/// `WS_CAPTION`.
pub fn is_borderless_fullscreen_window(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    let style = unsafe { GetWindowLongW(HWND(hwnd as *mut c_void), GWL_STYLE) as u32 };
    if !is_captionless_style(style) {
        return false;
    }
    let Some(rect) = get_window_visible_rect(hwnd) else {
        return false;
    };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromWindow(HWND(hwnd as *mut c_void), MONITOR_DEFAULTTONEAREST) };
    if !unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        return false;
    }
    let mon = info.rcMonitor;
    let monitor_rect = Rect::new(
        mon.left,
        mon.top,
        mon.right - mon.left,
        mon.bottom - mon.top,
    );
    rect_matches_monitor_bounds(rect, monitor_rect)
}

fn is_captionless_style(style: u32) -> bool {
    style != 0 && (style & WS_CAPTION.0) != WS_CAPTION.0
}

/// True when `rect` matches `monitor_rect` on all four edges within
/// [`BORDERLESS_FULLSCREEN_TOLERANCE`]. Pure geometry so it is unit-testable
/// without a live window.
fn rect_matches_monitor_bounds(rect: Rect, monitor_rect: Rect) -> bool {
    let tolerance = BORDERLESS_FULLSCREEN_TOLERANCE;
    (rect.x - monitor_rect.x).abs() <= tolerance
        && (rect.y - monitor_rect.y).abs() <= tolerance
        && (rect.x.saturating_add(rect.width) - monitor_rect.x.saturating_add(monitor_rect.width))
            .abs()
            <= tolerance
        && (rect.y.saturating_add(rect.height) - monitor_rect.y.saturating_add(monitor_rect.height))
            .abs()
            <= tolerance
}

/// DWM shadow insets can make the reported visible rect a few pixels smaller
/// than the monitor on each edge, so allow a small slack like the admission
/// fullscreen check does.
const BORDERLESS_FULLSCREEN_TOLERANCE: i32 = 8;

fn is_frameless_fixed_size_style(style: u32) -> bool {
    is_frameless_popup_style(style) && style & WS_THICKFRAME.0 == 0
}

/// Check if a window handle is still valid.
///
/// This helps prevent race conditions where a window is destroyed
/// between receiving an event and processing it.
pub fn is_valid_window(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut c_void);
        IsWindow(Some(hwnd)).as_bool()
    }
}

/// Check if a window handle is valid and has `WS_VISIBLE` style.
///
/// Used to distinguish spurious `EVENT_OBJECT_HIDE` from Electron apps
/// (which fire hide on still-visible main windows) from genuine hide events.
pub fn is_window_visible(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut c_void);
        IsWindow(Some(hwnd)).as_bool() && IsWindowVisible(hwnd).as_bool()
    }
}

/// Check if a window is shell-cloaked (hidden by DWM, e.g. on another virtual desktop
/// or a suspended UWP app frame).
pub fn is_window_shell_cloaked(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    let hwnd = HWND(hwnd as *mut c_void);
    crate::enumeration::is_window_cloaked(hwnd)
}

/// Whether the window is on screen: a live, `WS_VISIBLE`, non-minimized window
/// that DWM does not cloak for any reason (another virtual desktop included).
/// A failed cloak query counts as visible: only a confirmed cloak hides it.
pub fn is_window_effectively_visible(hwnd: WindowId) -> bool {
    use windows::Win32::Graphics::Dwm::DWMWA_CLOAKED;
    if hwnd == 0 {
        return false;
    }
    let hwnd = HWND(hwnd as *mut c_void);
    let mut cloaked = 0u32;
    unsafe {
        IsWindow(Some(hwnd)).as_bool()
            && IsWindowVisible(hwnd).as_bool()
            && !IsIconic(hwnd).as_bool()
            && !(DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
                && cloaked != 0)
    }
}

/// Check if either Shift key is currently held down.
///
/// Polls the asynchronous state because the daemon thread does not pump keyboard messages.
pub fn is_shift_key_pressed() -> bool {
    unsafe { GetAsyncKeyState(VK_SHIFT.0 as i32) < 0 }
}

/// Get the current mouse cursor position in screen coordinates.
pub fn get_cursor_pos() -> Option<(i32, i32)> {
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = windows::Win32::Foundation::POINT::default();
    unsafe {
        if GetCursorPos(&mut pt).is_ok() {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

/// Whether the cursor is currently over the given window (normalized to its
/// root). Focus-follows-mouse calls this when a debounced focus finally fires,
/// to confirm the pointer hasn't since moved off the window (e.g. onto the
/// taskbar) — forcing foreground on a stale window there makes Windows flash
/// its taskbar button. A destroyed window can't be returned by
/// `WindowFromPoint`, so this also covers liveness.
pub fn cursor_is_over_window(hwnd: WindowId) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;
    let Some((cx, cy)) = get_cursor_pos() else {
        return false;
    };
    let point = windows::Win32::Foundation::POINT { x: cx, y: cy };
    unsafe {
        let raw = WindowFromPoint(point);
        if raw.is_invalid() {
            return false;
        }
        let root = crate::normalize_to_root_window(raw);
        !root.is_invalid() && root.0 as WindowId == hwnd
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerChain {
    /// No `GW_OWNER` exists on the window.
    None,
    /// Walking `GW_OWNER` reaches `target`.
    ReachesTarget,
    /// Walking `GW_OWNER` encounters at least one visible owner that is not `target`.
    VisibleOther,
    /// Walking `GW_OWNER` encounters only hidden owners and never reaches `target`.
    HiddenOnly,
}

fn classify_owner_chain(window: HWND, target: HWND) -> OwnerChain {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindow, GW_OWNER};
    unsafe {
        let mut cur = GetWindow(window, GW_OWNER).ok().filter(|o| !o.is_invalid());
        if cur.is_none() {
            return OwnerChain::None;
        }
        let mut saw_visible_other = false;
        let mut depth = 0;
        while let Some(owner) = cur {
            if owner == target {
                return OwnerChain::ReachesTarget;
            }
            if IsWindowVisible(owner).as_bool() {
                saw_visible_other = true;
            }
            depth += 1;
            if depth >= 16 {
                break;
            }
            cur = GetWindow(owner, GW_OWNER).ok().filter(|o| !o.is_invalid());
        }
        if saw_visible_other {
            OwnerChain::VisibleOther
        } else {
            OwnerChain::HiddenOnly
        }
    }
}

/// Whether `ancestor` appears anywhere in `window`'s `GW_OWNER` chain.
pub(crate) fn is_owned_by(window: HWND, ancestor: HWND) -> bool {
    classify_owner_chain(window, ancestor) == OwnerChain::ReachesTarget
}

/// Whether `fg` is a visible popup/dialog that belongs to `target`:
/// - its `GW_OWNER` chain reaches `target`, or
/// - it is ownerless and dialog-like (or its owner chain ends only at hidden
///   owners, as some frameworks use) and belongs to the same process as `target`.
///
/// When `fg`'s owner chain reaches a visible owner other than `target`, this
/// returns `false` so a dialog owned by one window of an app does not block
/// focus-follows-mouse on sibling windows of the same app.
pub fn is_popup_of(fg: WindowId, target: WindowId) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if fg == 0 || target == 0 || fg == target {
        return false;
    }
    let fg_hwnd = HWND(fg as *mut c_void);
    let target_hwnd = HWND(target as *mut c_void);
    unsafe {
        if !IsWindowVisible(fg_hwnd).as_bool() {
            return false;
        }
        match classify_owner_chain(fg_hwnd, target_hwnd) {
            OwnerChain::ReachesTarget => return true,
            OwnerChain::VisibleOther => return false,
            OwnerChain::HiddenOnly => {}
            OwnerChain::None => {
                if !is_dialog_like_window(fg) {
                    return false;
                }
            }
        }
        let (mut fg_pid, mut target_pid) = (0u32, 0u32);
        GetWindowThreadProcessId(fg_hwnd, Some(&mut fg_pid));
        GetWindowThreadProcessId(target_hwnd, Some(&mut target_pid));
        fg_pid != 0 && fg_pid == target_pid
    }
}

/// Whether a class or executable identifies a Windows popup that dismisses on focus loss.
fn is_transient_system_popup_identity(class_name: Option<&str>, process_exe: Option<&str>) -> bool {
    const POPUP_CLASSES: &[&str] = &[
        "XamlExplorerHostIslandWindow",
        "TopLevelWindowForOverflowXamlIsland",
        "NotifyIconOverflowWindow",
    ];
    if let Some(class) = class_name {
        if POPUP_CLASSES.contains(&class) {
            return true;
        }
    }
    const POPUP_EXES: &[&str] = &[
        "openwith.exe",
        "shellexperiencehost.exe",
        "startmenuexperiencehost.exe",
        "searchhost.exe",
        "searchapp.exe",
        "searchui.exe",
        "shellhost.exe",
        "textinputhost.exe",
    ];
    process_exe.is_some_and(|exe| {
        POPUP_EXES
            .iter()
            .any(|&candidate| exe.eq_ignore_ascii_case(candidate))
    })
}

/// Whether `fg` is a visible, uncloaked Windows popup that dismisses on focus loss.
pub fn is_transient_system_popup(fg: WindowId) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetWindowThreadProcessId};
    if fg == 0 || !is_window_effectively_visible(fg) {
        return false;
    }
    let hwnd = HWND(fg as *mut c_void);
    let mut class_buf = [0u16; 256];
    let class_len = unsafe { GetClassNameW(hwnd, &mut class_buf) };
    let class_name =
        (class_len > 0).then(|| String::from_utf16_lossy(&class_buf[..class_len as usize]));
    if is_transient_system_popup_identity(class_name.as_deref(), None) {
        return true;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    let exe = (pid != 0)
        .then(|| crate::enumeration::get_process_executable(pid))
        .flatten();
    is_transient_system_popup_identity(class_name.as_deref(), exe.as_deref())
}

/// Whether the cursor is currently over the desktop background of `monitor_id`
/// (not over a managed window, taskbar, or popup). Used as the final gate
/// before debounced focus-follows-mouse switches `focused_monitor` to an empty
/// monitor.
pub fn cursor_is_over_monitor_desktop(monitor_id: crate::MonitorId) -> bool {
    use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONULL};
    use windows::Win32::UI::WindowsAndMessaging::WindowFromPoint;

    let Some((cx, cy)) = get_cursor_pos() else {
        return false;
    };
    let point = windows::Win32::Foundation::POINT { x: cx, y: cy };
    unsafe {
        let hmon = MonitorFromPoint(point, MONITOR_DEFAULTTONULL);
        if hmon.is_invalid() || hmon.0 as crate::MonitorId != monitor_id {
            return false;
        }
        let raw = WindowFromPoint(point);
        if raw.is_invalid() {
            return true;
        }
        let root = crate::normalize_to_root_window(raw);
        root.is_invalid()
            || (!crate::should_emit_window_event(root)
                && crate::is_shell_desktop_window(root.0 as WindowId))
    }
}

fn visible_rect_with_source(
    dwm: Option<Rect>,
    fallback: impl FnOnce() -> Option<Rect>,
) -> Option<(Rect, bool)> {
    dwm.map(|rect| (rect, true))
        .or_else(|| fallback().map(|rect| (rect, false)))
}

pub(crate) fn get_window_visible_rect_with_source(hwnd: WindowId) -> Option<(Rect, bool)> {
    let hwnd_win = HWND(hwnd as *mut c_void);
    let mut extended_rect = RECT::default();
    let dwm = unsafe {
        DwmGetWindowAttribute(
            hwnd_win,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut extended_rect as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
    }
    .ok()
    .map(|_| {
        Rect::new(
            extended_rect.left,
            extended_rect.top,
            extended_rect.right - extended_rect.left,
            extended_rect.bottom - extended_rect.top,
        )
    });
    visible_rect_with_source(dwm, || get_window_chrome_rect(hwnd))
}

/// Get the visible (DWM extended frame) rect of a window in screen coordinates.
///
/// Returns the rect corresponding to layout coordinates — the visible area
/// excluding invisible window borders. Falls back to GetWindowRect if DWM
/// attributes are unavailable.
pub fn get_window_visible_rect(hwnd: WindowId) -> Option<Rect> {
    get_window_visible_rect_with_source(hwnd).map(|(rect, _)| rect)
}

/// Get the chrome (GetWindowRect) rect of a window in screen coordinates.
///
/// Unlike `get_window_visible_rect`, this returns the OS-tracked frame rect
/// (the rect set by SetWindowPos), not the DWM compositor's visible content
/// rect. Use this when you need an authoritative position that is immune to
/// DirectComposition swap-chain desync — e.g. Chromium-family apps can have
/// their visible content composited at a stale position after a rapid burst
/// of async SetWindowPos calls, but `GetWindowRect` always reports where the
/// chrome window actually lives.
pub fn get_window_chrome_rect(hwnd: WindowId) -> Option<Rect> {
    let hwnd_win = HWND(hwnd as *mut c_void);
    unsafe {
        let mut win_rect = RECT::default();
        if GetWindowRect(hwnd_win, &mut win_rect).is_ok() {
            Some(Rect::new(
                win_rect.left,
                win_rect.top,
                win_rect.right - win_rect.left,
                win_rect.bottom - win_rect.top,
            ))
        } else {
            None
        }
    }
}

/// Check if the cursor is on a window's resize border (not the title bar/interior).
///
/// Returns `true` if the cursor position at `MoveSizeStart` time suggests a resize
/// operation rather than a move. Uses system metrics for border thickness.
pub fn is_cursor_on_resize_border(hwnd: WindowId) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CYSIZEFRAME,
    };

    let (cx, cy) = match get_cursor_pos() {
        Some(pos) => pos,
        None => return false,
    };

    let mut win_rect = RECT::default();
    unsafe {
        if GetWindowRect(HWND(hwnd as *mut c_void), &mut win_rect).is_err() {
            return false;
        }

        let border_x = GetSystemMetrics(SM_CXSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);
        let border_y = GetSystemMetrics(SM_CYSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);

        cx <= win_rect.left + border_x
            || cx >= win_rect.right - border_x
            || cy <= win_rect.top + border_y
            || cy >= win_rect.bottom - border_y
    }
}

/// Cheap existence check for a window handle, independent of visibility and
/// minimized state. A recycled handle naming another live window also passes;
/// callers that need identity protection must check more than handle validity.
pub fn is_window_valid(hwnd: WindowId) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe { IsWindow(Some(HWND(hwnd as *mut c_void))).as_bool() }
}

/// The current presence state of a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowPresence {
    Gone,
    Hidden,
    Minimized,
    Visible,
}

/// Query whether a window is gone, hidden, minimized, or visible.
///
/// A window is `Gone` when its handle is null or no longer valid. Otherwise,
/// visibility is checked before minimized state, so a hidden minimized window
/// is reported as `Hidden`. A false `IsIconic` result is followed by a liveness
/// check to avoid reporting `Visible` for a window destroyed during the query.
pub fn window_presence(hwnd: WindowId) -> WindowPresence {
    if hwnd == 0 {
        return WindowPresence::Gone;
    }
    unsafe {
        let hwnd = HWND(hwnd as *mut c_void);
        if !IsWindow(Some(hwnd)).as_bool() {
            return WindowPresence::Gone;
        }
        if !IsWindowVisible(hwnd).as_bool() {
            return WindowPresence::Hidden;
        }
        if IsIconic(hwnd).as_bool() {
            return WindowPresence::Minimized;
        }
        if !IsWindow(Some(hwnd)).as_bool() {
            return WindowPresence::Gone;
        }
        WindowPresence::Visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Win32Error;
    use crate::window_id_to_hwnd;

    #[test]
    fn visible_readback_distinguishes_dwm_from_fallback() {
        let visible = Rect::new(10, 20, 100, 200);
        let fallback = Rect::new(5, 15, 110, 210);
        assert_eq!(
            visible_rect_with_source(Some(visible), || panic!("fallback must not be read")),
            Some((visible, true))
        );
        assert_eq!(
            visible_rect_with_source(None, || Some(fallback)),
            Some((fallback, false))
        );
        assert_eq!(visible_rect_with_source(None, || None), None);
    }

    #[test]
    fn test_is_valid_window_zero_returns_false() {
        assert!(!is_valid_window(0));
    }

    #[test]
    fn borderless_fullscreen_geometry_matches_monitor_rect() {
        let monitor = Rect::new(0, 0, 3440, 1440);

        // Exact cover: a borderless-fullscreen game.
        assert!(rect_matches_monitor_bounds(monitor, monitor));

        // DWM shadow insets shrink the visible rect a few pixels on each edge.
        assert!(rect_matches_monitor_bounds(
            Rect::new(1, 1, 3438, 1438),
            monitor
        ));

        // Work-area sized (taskbar visible) does not cover the monitor.
        assert!(!rect_matches_monitor_bounds(
            Rect::new(0, 0, 3440, 1408),
            monitor
        ));

        // A 50% tiled column never matches.
        assert!(!rect_matches_monitor_bounds(
            Rect::new(6, 38, 1711, 1396),
            monitor
        ));

        // Offset far outside the tolerance fails.
        assert!(!rect_matches_monitor_bounds(
            Rect::new(0, 38, 3440, 1402),
            monitor
        ));
    }

    #[test]
    fn borderless_fullscreen_requires_frameless_style() {
        // Frameless: a borderless fullscreen game window.
        assert!(is_frameless_popup_style(0));
        // Caption + minimize box: a normal framed window, even if it covered
        // the whole monitor (maximized), is never treated as borderless-fullscreen.
        let framed = WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_THICKFRAME.0;
        assert!(!is_frameless_popup_style(framed));
        assert!(!is_frameless_popup_style(WS_CAPTION.0 | WS_THICKFRAME.0));
    }

    #[test]
    fn is_borderless_fullscreen_window_rejects_zero_hwnd() {
        assert!(!is_borderless_fullscreen_window(0));
    }

    #[test]
    fn is_captionless_style_allows_f11_fullscreen_with_minimize_box() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_MAXIMIZEBOX, WS_POPUP, WS_THICKFRAME};
        // Failed style query (0) must not match.
        assert!(!is_captionless_style(0));
        // Borderless fullscreen game or F11 browser can keep WS_MINIMIZEBOX.
        assert!(is_captionless_style(WS_POPUP.0));
        assert!(is_captionless_style(WS_POPUP.0 | WS_MINIMIZEBOX.0));
        assert!(is_captionless_style(
            WS_POPUP.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0
        ));
        // Framed windows with WS_CAPTION do not match.
        assert!(!is_captionless_style(WS_CAPTION.0));
        assert!(!is_captionless_style(
            WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0 | WS_THICKFRAME.0
        ));
    }

    #[test]
    fn test_is_dialog_like_style() {
        let primary = WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0;
        assert!(!is_dialog_like_style(primary));
        assert!(is_dialog_like_style(WS_CAPTION.0));
        use windows::Win32::UI::WindowsAndMessaging::WS_THICKFRAME;
        assert!(is_dialog_like_style(WS_CAPTION.0 | WS_THICKFRAME.0));
        assert!(!is_dialog_like_style(WS_CAPTION.0 | WS_MINIMIZEBOX.0));
        assert!(!is_dialog_like_style(WS_CAPTION.0 | WS_MAXIMIZEBOX.0));
        assert!(!is_dialog_like_style(0));
        assert!(!is_dialog_like_style(WS_MINIMIZEBOX.0));
        assert!(!is_dialog_like_style(0x16880080));
    }

    #[test]
    fn fixed_caption_style_requires_caption_and_minimize_without_resize_or_maximize() {
        for (style, expected) in [
            (0x16CA0000, true),
            (0x16CE0000, false),
            (0, false),
            (WS_CAPTION.0, false),
            (
                WS_CAPTION.0 | WS_THICKFRAME.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0,
                false,
            ),
            (WS_CAPTION.0 | WS_MAXIMIZEBOX.0, false),
            (WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0, false),
            (WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_THICKFRAME.0, false),
        ] {
            assert_eq!(is_fixed_caption_style(style), expected, "{style:#x}");
        }
        assert!(!is_fixed_caption_window(0));
    }

    #[test]
    fn test_is_frameless_popup_style() {
        use windows::Win32::UI::WindowsAndMessaging::WS_POPUP;
        assert!(is_frameless_popup_style(0));
        assert!(is_frameless_popup_style(WS_POPUP.0));
        assert!(is_frameless_popup_style(WS_POPUP.0 | WS_THICKFRAME.0));
        // Real app window keeps a minimize box even with a custom title bar.
        assert!(!is_frameless_popup_style(WS_MINIMIZEBOX.0));
        assert!(!is_frameless_popup_style(WS_POPUP.0 | WS_MINIMIZEBOX.0));
        assert!(!is_frameless_popup_style(WS_CAPTION.0));
        assert!(!is_frameless_popup_style(
            WS_CAPTION.0 | WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0
        ));
    }

    #[test]
    fn test_is_frameless_fixed_size_style() {
        let helper = 0x16880080;
        for (style, expected) in [
            (helper, true),
            (helper | WS_MINIMIZEBOX.0, false),
            (helper | WS_THICKFRAME.0, false),
            (helper | WS_CAPTION.0, false),
            (helper | WS_MAXIMIZEBOX.0, true),
        ] {
            assert_eq!(is_frameless_fixed_size_style(style), expected, "{style:#x}");
        }
        assert!(!is_frameless_fixed_size_window(0));
    }

    #[test]
    fn test_window_id_to_hwnd_zero_returns_error() {
        let result = window_id_to_hwnd(0);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), Win32Error::WindowNotFound(0)));
    }

    #[test]
    fn icon_probe_falls_back_when_the_window_owner_responds_after_one_timeout() {
        use std::cell::RefCell;
        use std::sync::mpsc;
        use std::time::Duration;
        use windows::core::w;
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
            LoadIconW, PostMessageW, PostQuitMessage, SetWindowLongPtrW, GWLP_WNDPROC, ICON_SMALL,
            ICON_SMALL2, IDI_APPLICATION, IDI_WARNING, MSG, WM_CLOSE, WM_GETICON, WS_POPUP,
        };

        thread_local! {
            static SERVICED_PROBES: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
        }

        unsafe extern "system" fn fixture_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_GETICON {
                SERVICED_PROBES.with(|probes| probes.borrow_mut().push(wp.0 as u32));
            }
            match (msg, wp.0 as u32) {
                (WM_GETICON, ICON_SMALL2) => {
                    // Do not reply until the caller finishes, but dispatch the fallback
                    // sent message reentrantly while waiting for the posted close.
                    let mut close = MSG::default();
                    unsafe {
                        let _ = GetMessageW(&mut close, Some(hwnd), WM_CLOSE, WM_CLOSE);
                        PostQuitMessage(0);
                        LRESULT(LoadIconW(None, IDI_WARNING).unwrap().0 as isize)
                    }
                }
                (WM_GETICON, ICON_SMALL) => {
                    LRESULT(unsafe { LoadIconW(None, IDI_APPLICATION).unwrap().0 as isize })
                }
                (WM_CLOSE, _) => {
                    unsafe { PostQuitMessage(0) };
                    LRESULT(0)
                }
                _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
            }
        }

        let probe = |pump| {
            let (tx, rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            let owner = std::thread::spawn(move || unsafe {
                let hwnd = CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    -10000,
                    -10000,
                    120,
                    120,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                crate::window_ops::record_set_window_long_ptr(
                    "test::icon_fixture",
                    hwnd,
                    GWLP_WNDPROC,
                );
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, fixture_proc as *const () as isize);
                tx.send(hwnd.0 as usize).unwrap();
                if pump {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                        DispatchMessageW(&msg);
                    }
                } else {
                    let _ = done_rx.recv();
                }
                DestroyWindow(hwnd).unwrap();
                SERVICED_PROBES.take()
            });
            let id = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            let (result, attempts) = {
                let _filter = crate::window_ops::isolate_current_thread();
                let result = get_window_icon(id as WindowId);
                let attempts: u64 = crate::window_ops::snapshot()
                    .sites
                    .iter()
                    .filter(|site| site.site == "window_query::get_window_icon")
                    .map(|site| site.counters.cross_process_msgs)
                    .sum();
                (result, attempts)
            };
            if pump {
                let hwnd = HWND(id as *mut _);
                crate::window_ops::record_post_message("test::icon_fixture", hwnd);
                unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
            } else {
                done_tx.send(()).unwrap();
            }
            (result, attempts, owner.join().unwrap())
        };

        const MAX_PUMPING_TRIALS: usize = 4;
        let fallback = unsafe { LoadIconW(None, IDI_APPLICATION).unwrap().0 as isize };
        for trial in 1..=MAX_PUMPING_TRIALS {
            let (result, attempts, serviced) = probe(true);
            match (attempts, result) {
                (2, Some(icon)) => {
                    assert!(serviced.contains(&ICON_SMALL), "serviced {serviced:?}");
                    assert_eq!(icon, fallback);
                    break;
                }
                // A late fallback reply is inconclusive, not a successful trial.
                (3, None) if trial < MAX_PUMPING_TRIALS => continue,
                _ => panic!(
                    "no successful fallback on trial {trial}: {attempts} attempts, result {result:?}, serviced {serviced:?}"
                ),
            }
        }

        let (result, attempts, serviced) = probe(false);
        assert_eq!(attempts, 3);
        assert_eq!(result, None);
        assert!(serviced.is_empty(), "serviced {serviced:?}");
    }

    #[test]
    fn test_window_id_to_hwnd_nonzero_succeeds() {
        assert_eq!(window_id_to_hwnd(12345).unwrap().0 as usize, 12345);
    }

    #[test]
    fn test_is_popup_of_owner_chains_and_fallback() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_STYLE, WS_CAPTION, WS_EX_NOACTIVATE,
            WS_OVERLAPPEDWINDOW, WS_POPUP, WS_SYSMENU, WS_VISIBLE,
        };

        let make_window = |style: WINDOW_STYLE, owner: Option<HWND>| -> HWND {
            unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    None,
                    style,
                    -10000,
                    -10000,
                    120,
                    120,
                    owner,
                    None,
                    None,
                    None,
                )
                .unwrap()
            }
        };

        let parent_a = make_window(WS_OVERLAPPEDWINDOW | WS_VISIBLE, None);
        let parent_b = make_window(WS_OVERLAPPEDWINDOW | WS_VISIBLE, None);
        let owned_popup = make_window(WS_POPUP | WS_VISIBLE, Some(parent_a));
        let nested_popup = make_window(WS_POPUP | WS_VISIBLE, Some(owned_popup));
        let hidden_owner = make_window(WS_POPUP, None);
        let hidden_owned_popup = make_window(WS_POPUP | WS_VISIBLE, Some(hidden_owner));
        let ownerless_dialog = make_window(WS_POPUP | WS_CAPTION | WS_SYSMENU | WS_VISIBLE, None);
        let unrelated_main = make_window(WS_OVERLAPPEDWINDOW | WS_VISIBLE, None);

        let id = |h: HWND| h.0 as WindowId;

        assert!(
            is_popup_of(id(owned_popup), id(parent_a)),
            "direct owned popup should match its owner"
        );
        assert!(
            is_popup_of(id(nested_popup), id(parent_a)),
            "nested owned popup should match its ancestor owner"
        );
        assert!(
            !is_popup_of(id(owned_popup), id(parent_b)),
            "popup owned by visible sibling A must not match B"
        );
        assert!(
            !is_popup_of(id(nested_popup), id(parent_b)),
            "nested popup owned by visible sibling A must not match B"
        );
        assert!(
            is_popup_of(id(hidden_owned_popup), id(parent_a)),
            "popup owned only by hidden owner should fall back to same-process check"
        );
        assert!(
            is_popup_of(id(ownerless_dialog), id(parent_a)),
            "ownerless dialog-like window in same process should match"
        );
        assert!(
            !is_popup_of(id(unrelated_main), id(parent_a)),
            "unrelated main window in same process must not match"
        );
        assert!(
            !is_popup_of(id(parent_a), id(parent_a)),
            "window must not match itself"
        );

        unsafe {
            for h in [
                nested_popup,
                owned_popup,
                hidden_owned_popup,
                hidden_owner,
                ownerless_dialog,
                unrelated_main,
                parent_b,
                parent_a,
            ] {
                let _ = DestroyWindow(h);
            }
        }
    }

    #[test]
    fn transient_system_popup_requires_visible_uncloaked_window() {
        use windows::core::{w, BOOL};
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, ShowWindow,
            UnregisterClassW, SW_SHOWNOACTIVATE, WNDCLASSW, WS_EX_NOACTIVATE, WS_POPUP,
        };

        unsafe extern "system" fn window_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let class_name = w!("NotifyIconOverflowWindow");
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            assert_ne!(RegisterClassW(&class), 0);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                class_name,
                None,
                WS_POPUP,
                -10000,
                -10000,
                120,
                120,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let id = hwnd.0 as WindowId;
            let hidden = is_transient_system_popup(id);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let shown = is_transient_system_popup(id);
            let cloak = BOOL::from(true);
            let cloak_result = DwmSetWindowAttribute(
                hwnd,
                DWMWINDOWATTRIBUTE(13),
                &cloak as *const _ as _,
                std::mem::size_of::<BOOL>() as u32,
            );
            let cloaked = is_transient_system_popup(id);
            DestroyWindow(hwnd).unwrap();
            UnregisterClassW(class_name, None).unwrap();
            cloak_result.unwrap();
            assert!(!hidden);
            assert!(shown);
            assert!(!cloaked);
        }
    }

    #[test]
    fn transient_system_popup_identity_matches_shell_popups_and_excludes_desktop_and_taskbar() {
        // "Open with" / default-app picker and shell flyouts (case-insensitive exe)
        assert!(is_transient_system_popup_identity(
            Some("WinUIDesktopWin32WindowClass"),
            Some("OpenWith.exe"),
        ));
        assert!(is_transient_system_popup_identity(
            Some("XamlExplorerHostIslandWindow"),
            Some("explorer.exe"),
        ));
        assert!(is_transient_system_popup_identity(
            Some("TopLevelWindowForOverflowXamlIsland"),
            None,
        ));
        assert!(is_transient_system_popup_identity(
            Some("NotifyIconOverflowWindow"),
            None,
        ));
        for exe in [
            "OpenWith.exe",
            "ShellExperienceHost.exe",
            "StartMenuExperienceHost.exe",
            "SearchHost.exe",
            "SearchApp.exe",
            "SearchUI.exe",
            "ShellHost.exe",
            "TextInputHost.exe",
        ] {
            assert!(
                is_transient_system_popup_identity(Some("SomeHostClass"), Some(exe)),
                "{exe} should be recognized as a transient system popup"
            );
        }

        // Desktop, taskbar, and ordinary app windows must NOT block FFM
        for class in [
            "Progman",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
            "CabinetWClass",
        ] {
            assert!(
                !is_transient_system_popup_identity(Some(class), Some("explorer.exe")),
                "{class} must not be treated as a transient system popup"
            );
        }
        assert!(!is_transient_system_popup_identity(
            Some("Chrome_WidgetWin_1"),
            Some("chrome.exe"),
        ));
        assert!(!is_transient_system_popup_identity(
            Some("Windows.UI.Core.CoreWindow"),
            Some("SystemSettings.exe"),
        ));
        for exe in [
            "PickerHost.exe",
            "CredentialUIBroker.exe",
            "SystemSettingsBroker.exe",
        ] {
            assert!(
                !is_transient_system_popup_identity(Some("SomeHostClass"), Some(exe)),
                "{exe}"
            );
        }
        assert!(!is_transient_system_popup_identity(None, None));
        assert!(!is_transient_system_popup(0));
    }
}
