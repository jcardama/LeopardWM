//! Tab strip overlays for visible tabbed columns.
//!
//! Each instance owns a layered window, a background message-pump thread,
//! and a tooltip popup. A global registry maps strip HWNDs to state and
//! tooltip HWNDs to their parent strips.
//!
//! The strip omits `WS_EX_TRANSPARENT` to receive tab clicks. GDI renders
//! labels, while per-pixel alpha preserves transparent rounded corners;
//! `SourceConstantAlpha` applies the configured opacity.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{mpsc, LazyLock, Mutex, MutexGuard};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::Win32Error;

/// Default tab strip height in pixels at 96 DPI.
pub const DEFAULT_STRIP_HEIGHT: u32 = 28;

/// Round `target` up by 1 if needed so its parity (even/odd) matches
/// `parity_of`. Used to keep the close-X pill's height parity aligned
/// with the strip height, so `(strip_h - pill_h) / 2` is an exact
/// integer — eliminates the 0.5px upward bias that creeps in when
/// dividing odd numbers by 2.
fn snap_to_parity(target: i32, parity_of: i32) -> i32 {
    if (target & 1) == (parity_of & 1) {
        target
    } else {
        target + 1
    }
}

/// One tab label rendered in the strip.
///
/// `icon` is a borrowed raw HICON, represented as `isize` because `HICON`
/// is not `Send`. `None` renders text only. The caller must keep the icon
/// alive while the strip may render it; the strip never destroys it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabLabel {
    pub title: String,
    pub icon: Option<isize>,
}

/// User-initiated tab action dispatched to the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabAction {
    Activate,
    Close,
    Untab,
    Rename,
}

/// Behavior for the implicit "close tab" gestures (X-button click,
/// middle-click). Passed in via `show()` so the strip's WndProc emits
/// the right action without needing access to user config. The
/// right-click menu items always carry their literal action and never
/// consult this toggle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TabCloseAction {
    #[default]
    CloseWindow,
    Untab,
}

/// Action event sent from the overlay back to the daemon.
///
/// Carries the (monitor, workspace, column) identity captured at the
/// moment `show()` last drew the strip, so the daemon's handler can
/// route the action to the column the user actually saw — not whatever
/// happens to be focused at dispatch time. This matters because focus
/// can change between the originating WM_* arriving and the main loop
/// processing the resulting `DaemonEvent::TabAction`.
#[derive(Debug, Clone, Copy)]
pub struct TabActionEvent {
    pub monitor: isize,
    pub workspace_idx: usize,
    pub row_idx: usize,
    pub column_idx: usize,
    /// 0-based tab index targeted by the action.
    pub tab_idx: usize,
    pub action: TabAction,
}

/// Color/style configuration for the tab strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TabStripColors {
    /// Strip background color as 0xBBGGRR.
    pub bg: u32,
    /// Active-tab background color as 0xBBGGRR.
    pub active_bg: u32,
    /// Active-tab text color as 0xBBGGRR.
    pub active_text: u32,
    /// Inactive-tab text color as 0xBBGGRR.
    pub inactive_text: u32,
    /// Overall strip opacity (0..=255). 255 = fully opaque.
    pub opacity: u8,
}

impl Default for TabStripColors {
    fn default() -> Self {
        Self {
            bg: 0x1F1F1F,            // dark gray
            active_bg: 0x303030,     // slightly lighter for active
            active_text: 0xFFFFFF,   // white
            inactive_text: 0xA0A0A0, // light gray
            opacity: 230,            // ~90% opaque
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct StripContent {
    tabs: Vec<TabLabel>,
    active_idx: usize,
    width: i32,
    height: i32,
    colors: TabStripColors,
    close_min: i32,
    title_min: i32,
    close_action: TabCloseAction,
    hovered_tab: Option<usize>,
    hovered_close: Option<usize>,
}

/// State shared between the daemon (caller) and the overlay's WndProc thread.
struct TabStripState {
    rendered_content: Option<StripContent>,
    renders_in_flight: usize,
    render_overlapped: bool,
    tabs: Vec<TabLabel>,
    active_idx: usize,
    strip_w: i32,
    strip_h: i32,
    /// Strip screen-coord origin (top-left of the layered window).
    /// Used by `hit_test_screen` to convert drop-point screen coords to
    /// strip-relative coords for the drag-onto-tab feature.
    strip_screen_x: i32,
    strip_screen_y: i32,
    /// Whether the strip is currently shown. Hit-tests fail when hidden.
    visible: bool,
    /// Target window HWND (active visible tab) this strip stacks above.
    target_hwnd: u64,
    /// Tab hit rects (window-relative, in pixels). Parallel to `tabs`.
    hit_rects: Vec<RECT>,
    colors: TabStripColors,
    /// Identity of the column this strip is currently rendered for.
    /// Captured at click time so the daemon doesn't race focus changes.
    target_monitor: isize,
    target_workspace_idx: usize,
    target_row_idx: usize,
    target_column_idx: usize,
    /// `None` when settled; `Some` during a highlight slide.
    transition: Option<HighlightTransition>,
    action_tx: Option<mpsc::Sender<TabActionEvent>>,
    hovered_tab_idx: Option<usize>,
    /// A separate close-X hover target allows button feedback within a hovered tab.
    hovered_close_idx: Option<usize>,
    /// Close-X hit rects (window-relative). Parallel to `tabs` when
    /// the strip is wide enough that the X is rendered; empty when
    /// every tab is too narrow to fit the glyph.
    close_hit_rects: Vec<RECT>,
    /// Whether `TrackMouseEvent` is currently armed for WM_MOUSELEAVE.
    /// Windows auto-clears the subscription when it fires the leave
    /// event, so we re-arm on the next WM_MOUSEMOVE.
    mouse_tracking_armed: bool,
    /// Physical-pixel threshold above which the close-X is rendered and
    /// hit-tested. Computed from the scale factor passed into `show()`.
    close_min_tab_w_px: i32,
    /// Physical-pixel threshold above which the title text is drawn.
    /// Below this width tabs render icon-only.
    title_min_tab_w_px: i32,
    close_action: TabCloseAction,
    /// Custom tooltip popup HWND as a raw `isize`. Stored as integer
    /// so this static `Mutex<TabStripState>` stays `Sync` (HWND wraps
    /// `*mut c_void`, which is !Send by default). The popup is created
    /// once on the strip's UI thread alongside the strip itself, hidden
    /// by default, and shown/repositioned by the strip's WndProc when
    /// the user hovers a close-X for longer than `TOOLTIP_DELAY_MS`.
    /// `0` means the popup hasn't been created yet.
    tooltip_hwnd_raw: isize,
    /// Read by the tooltip's fade timer; updated before each show.
    tooltip_text: String,
    /// Tab index that started the current hover countdown, if any.
    /// Tracked so the timer callback can verify the user is still over
    /// the same close-X when the delay elapses (mouse may have moved
    /// to a different tab in the meantime).
    tooltip_pending_tab: Option<usize>,
    /// Screen-coordinate anchor retained across tooltip fade frames.
    /// RECT's plain integer fields are Send + Sync.
    tooltip_anchor_rect: Option<RECT>,
    tooltip_fade_start: Option<std::time::Instant>,
}

#[derive(Debug, Clone, Copy)]
struct HighlightTransition {
    from_idx: usize,
    to_idx: usize,
    started_at: std::time::Instant,
}

/// Animation duration in milliseconds. 150ms is short enough to feel
/// snappy, long enough for the slide to register visually.
const HIGHLIGHT_ANIM_MS: u64 = 150;
/// Logical (96-DPI) minimum tab width at which the close-X is rendered
/// AND hit-tested. Scaled by the strip's DPI factor at runtime.
const CLOSE_BTN_MIN_TAB_W_LOGICAL: i32 = 80;
/// Logical (96-DPI) minimum tab width at which the title text is drawn.
/// Below this, tabs render icon-only.
const TITLE_VISIBLE_MIN_TAB_W_LOGICAL: i32 = 60;
/// Menu command IDs are local to each WndProc's namespace.
const MENU_ID_CLOSE: usize = 1001;
const MENU_ID_UNTAB: usize = 1002;
const MENU_ID_RENAME: usize = 1003;
/// Distinct timer IDs separate highlight, tooltip-delay, and tooltip-fade messages.
const HIGHLIGHT_ANIM_TIMER_ID: usize = 0xA1;
const TOOLTIP_DELAY_TIMER_ID: usize = 0xA2;
const TOOLTIP_FADE_TIMER_ID: usize = 0xA3;
/// Tooltip popup appears this many ms after the user enters a close-X.
/// Matches the "fast reshow" timing WinUI XAML uses inside an already-
/// hovered window: snappy enough to feel instant, just long enough to
/// suppress flashes during quick fly-over.
const TOOLTIP_DELAY_MS: u32 = 30;
const TOOLTIP_FADE_MS: u64 = 80;
/// Frame interval for the fade animation. 60-ish fps.
const TOOLTIP_FADE_INTERVAL_MS: u32 = 16;
/// Custom shutdown message — mirrors the `WM_QUIT_HOTKEY_THREAD` /
/// `WM_QUIT_WINEVENT_THREAD` pattern used elsewhere in the crate.
/// `PostMessageW(hwnd, WM_QUIT, ...)` is documented as a no-op (MSDN:
/// "Do not post the WM_QUIT message using PostMessage"), so we use a
/// custom message and break the loop explicitly when it lands.
const WM_QUIT_TAB_STRIP_THREAD: u32 = WM_USER + 4;

impl TabStripState {
    fn content(&self) -> StripContent {
        StripContent {
            tabs: self.tabs.clone(),
            active_idx: self.active_idx,
            width: self.strip_w,
            height: self.strip_h,
            colors: self.colors,
            close_min: self.close_min_tab_w_px,
            title_min: self.title_min_tab_w_px,
            close_action: self.close_action,
            hovered_tab: self.hovered_tab_idx,
            hovered_close: self.hovered_close_idx,
        }
    }

    fn can_reuse_render(&self) -> bool {
        self.visible
            && self.transition.is_none()
            && self
                .rendered_content
                .as_ref()
                .is_some_and(|rendered| *rendered == self.content())
    }
}

fn default_tab_strip_state() -> TabStripState {
    TabStripState {
        rendered_content: None,
        renders_in_flight: 0,
        render_overlapped: false,
        tabs: Vec::new(),
        active_idx: 0,
        strip_w: 0,
        strip_h: 0,
        strip_screen_x: 0,
        strip_screen_y: 0,
        visible: false,
        target_hwnd: 0,
        hit_rects: Vec::new(),
        colors: TabStripColors::default(),
        target_monitor: 0,
        target_workspace_idx: 0,
        target_row_idx: 0,
        target_column_idx: 0,
        transition: None,
        action_tx: None,
        hovered_tab_idx: None,
        hovered_close_idx: None,
        close_hit_rects: Vec::new(),
        mouse_tracking_armed: false,
        close_min_tab_w_px: 0,
        title_min_tab_w_px: 0,
        close_action: TabCloseAction::CloseWindow,
        tooltip_hwnd_raw: 0,
        tooltip_text: String::new(),
        tooltip_pending_tab: None,
        tooltip_anchor_rect: None,
        tooltip_fade_start: None,
    }
}

/// Global registry: every live strip's state keyed by its hwnd, plus a
/// reverse map from tooltip-popup hwnd to its owning strip's hwnd so the
/// tooltip WndProc can find its parent's state.
struct StripRegistry {
    states: HashMap<isize, TabStripState>,
    tooltip_owners: HashMap<isize, isize>,
}

static REGISTRY: LazyLock<Mutex<StripRegistry>> = LazyLock::new(|| {
    Mutex::new(StripRegistry {
        states: HashMap::new(),
        tooltip_owners: HashMap::new(),
    })
});

fn registry() -> MutexGuard<'static, StripRegistry> {
    REGISTRY.lock().unwrap_or_else(|p| p.into_inner())
}

fn owner_strip_isize(hwnd: HWND, reg: &StripRegistry) -> isize {
    let h = hwnd.0 as isize;
    if reg.states.contains_key(&h) {
        h
    } else {
        reg.tooltip_owners.get(&h).copied().unwrap_or(0)
    }
}

/// Non-blocking kernel-only check for whether a strip's target window is alive,
/// visible, and not minimized. Checks `GWL_STYLE & WS_VISIBLE` rather than
/// `IsWindowVisible` so child fixtures under a hidden parent stay visible.
fn is_target_live_and_visible(target: HWND) -> bool {
    !target.is_invalid()
        && unsafe {
            IsWindow(Some(target)).as_bool()
                && (GetWindowLongW(target, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0)
                && !IsIconic(target).as_bool()
        }
}

fn hide_strip_hwnd(hwnd: HWND) {
    let was_visible = registry()
        .states
        .get_mut(&(hwnd.0 as isize))
        .is_some_and(|state| std::mem::replace(&mut state.visible, false));
    if !was_visible && unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 == 0 } {
        return;
    }
    crate::window_ops::record_show_window_async("tab_strip::hide", hwnd);
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }
}

fn hide_strip_hwnd_if_target(hwnd: HWND, expected_target_hwnd: u64) {
    let was_visible = {
        let mut reg = registry();
        let Some(state) = reg.states.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        if state.target_hwnd != expected_target_hwnd {
            return;
        }
        std::mem::replace(&mut state.visible, false)
    };
    if !was_visible && unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 == 0 } {
        return;
    }
    crate::window_ops::record_show_window_async("tab_strip::hide", hwnd);
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }
}

fn stack_or_hide_current_target(hwnd: HWND, stack_site: &'static str) {
    let (visible, target_hwnd) = {
        let reg = registry();
        reg.states
            .get(&(hwnd.0 as isize))
            .map(|s| (s.visible, s.target_hwnd))
            .unwrap_or((false, 0))
    };
    if !visible {
        return;
    }
    let target = HWND(target_hwnd as *mut c_void);
    if !is_target_live_and_visible(target) {
        hide_strip_hwnd_if_target(hwnd, target_hwnd);
        return;
    }
    crate::border::stack_overlay_above_target(
        hwnd,
        target,
        crate::border::is_border_overlay,
        "tab_strip::demote_topmost",
        stack_site,
    );
}

/// A drop-point hit against the visible tab strip. Used by the drag
/// system to decide "the user dropped onto tab N of column X" instead
/// of "the user dropped onto column X" — letting drag-merge insert at
/// the precise tab slot rather than always appending.
#[derive(Debug, Clone, Copy)]
pub struct TabStripHit {
    pub monitor: isize,
    pub workspace_idx: usize,
    pub row_idx: usize,
    pub column_idx: usize,
    pub tab_idx: usize,
}

/// One tab strip overlay per visible tabbed column.
///
/// The daemon repositions it during layout and animation updates.
pub struct TabStripOverlay {
    hwnd: HWND,
    last_move: Cell<Option<(i32, i32)>>,
    /// Win32 thread id of the UI thread — kept for the PostThreadMessageW
    /// fallback in Drop, used when PostMessageW on the hwnd fails (e.g.,
    /// if the window has already been destroyed by an external path).
    thread_id: u32,
    _thread: Option<std::thread::JoinHandle<()>>,
}

impl TabStripOverlay {
    /// Create the tab strip overlay on a background thread.
    /// `action_tx` receives `TabActionEvent` whenever the user invokes a
    /// tab action (click, middle-click, right-click menu, etc.).
    #[cfg_attr(test, allow(unused_variables))] // the cfg(test) panic makes the param unused
    pub fn new(action_tx: mpsc::Sender<TabActionEvent>) -> Result<Self, Win32Error> {
        #[cfg(test)]
        panic!("TabStripOverlay::new spawns a layered DWM window; gate the call behind cfg(test)");
        #[allow(unreachable_code)]
        {
            let action_tx_for_thread = action_tx;
            let caller_desktop = crate::border::current_thread_desktop();

            let (tx, rx) = mpsc::channel::<Result<(isize, u32), Win32Error>>();
            let thread = std::thread::Builder::new()
                .name("tab-strip".into())
                .spawn(move || unsafe {
                    crate::border::join_caller_desktop(caller_desktop, "TabStripOverlay");
                    let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();
                    let class_name: Vec<u16> = "LeopardWMTabStrip\0".encode_utf16().collect();
                    // Load the standard arrow cursor. Without an
                    // explicit `hCursor`, Windows falls back to whatever
                    // cursor the spawning thread last used — which on
                    // some systems is the wait/loading cursor (since
                    // our background thread does no cursor management).
                    // Setting IDC_ARROW makes the strip always show the
                    // normal pointer regardless of thread state.
                    let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
                    // `CS_DBLCLKS` enables `WM_LBUTTONDBLCLK` so the
                    // WndProc can promote a quick second click into a
                    // rename gesture. Without it, the second click is
                    // delivered as a regular `WM_LBUTTONDOWN`.
                    let wc = WNDCLASSW {
                        style: CS_DBLCLKS,
                        lpfnWndProc: Some(tab_strip_wnd_proc),
                        lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
                        hCursor: arrow,
                        ..Default::default()
                    };
                    RegisterClassW(&wc);

                    // No WS_EX_TRANSPARENT: clicks must land on this window.
                    let ex_style = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

                    match CreateWindowExW(
                        ex_style,
                        windows::core::PCWSTR(class_name.as_ptr()),
                        None,
                        WS_POPUP,
                        0,
                        0,
                        1,
                        1,
                        None,
                        None,
                        None,
                        None,
                    ) {
                        Ok(h) => {
                            let strip_hwnd_isize = h.0 as isize;
                            {
                                let mut reg = registry();
                                let mut state = default_tab_strip_state();
                                state.action_tx = Some(action_tx_for_thread);
                                reg.states.insert(strip_hwnd_isize, state);
                            }
                            // Create the custom tooltip popup on the
                            // strip's UI thread so its WndProc receives
                            // messages from the same message loop. The
                            // popup stays hidden until WM_TIMER decides
                            // to show it (after the hover delay). Its
                            // hwnd is mapped back to the parent strip
                            // via the registry's `tooltip_owners` so
                            // the popup proc can find its parent state.
                            create_tooltip_popup(h);
                            let _ = tx.send(Ok((strip_hwnd_isize, thread_id)));
                            let mut msg = MSG::default();
                            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                                if msg.message == WM_QUIT_TAB_STRIP_THREAD {
                                    break;
                                }
                                let _ = DispatchMessageW(&msg);
                            }
                            // Destroy the tooltip popup first, then
                            // the strip hwnd. Both must be torn down on
                            // this same UI thread (the one that created
                            // them) so their WndProcs unwind cleanly.
                            let tooltip_hwnd_raw = registry()
                                .states
                                .get(&strip_hwnd_isize)
                                .map(|s| s.tooltip_hwnd_raw)
                                .unwrap_or(0);
                            if tooltip_hwnd_raw != 0 {
                                let popup = HWND(tooltip_hwnd_raw as *mut c_void);
                                let _ = DestroyWindow(popup);
                                let _ = registry().tooltip_owners.remove(&tooltip_hwnd_raw);
                            }
                            let _ = DestroyWindow(h);
                            let _ =
                                UnregisterClassW(windows::core::PCWSTR(class_name.as_ptr()), None);
                            // Drop the per-instance state. UnregisterClass
                            // for the tooltip class is intentionally not
                            // called: many strip instances may share it,
                            // and Windows handles class cleanup on
                            // process exit.
                            let _ = registry().states.remove(&strip_hwnd_isize);
                        }
                        Err(e) => {
                            let _ = tx.send(Err(Win32Error::HookInstallFailed(format!(
                                "TabStripOverlay: {}",
                                e
                            ))));
                        }
                    }
                })
                .map_err(|e| {
                    Win32Error::HookInstallFailed(format!("TabStripOverlay thread: {}", e))
                })?;

            let (hwnd_raw, thread_id) = match rx.recv() {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    return Err(Win32Error::HookInstallFailed(
                        "TabStripOverlay init failed".into(),
                    ))
                }
            };

            Ok(Self {
                hwnd: HWND(hwnd_raw as *mut c_void),
                last_move: Cell::new(None),
                thread_id,
                _thread: Some(thread),
            })
        }
    }

    pub fn window_id(&self) -> u64 {
        self.hwnd.0 as u64
    }

    /// Show the strip above the column rect, separated by `bottom_gap_px`.
    /// `strip_height` and `bottom_gap_px` are physical pixels; the caller
    /// supplies any DPI scaling.
    ///
    /// The target monitor/workspace/column identity is captured for click
    /// events, so dispatch does not depend on subsequent focus changes.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &self,
        target_rect: leopardwm_core_layout::Rect,
        tabs: Vec<TabLabel>,
        active_idx: usize,
        colors: TabStripColors,
        strip_height: u32,
        bottom_gap_px: u32,
        target_monitor: isize,
        target_workspace_idx: usize,
        target_row_idx: usize,
        target_column_idx: usize,
        scale_factor: f64,
        close_action: TabCloseAction,
        target_hwnd: u64,
    ) {
        if tabs.is_empty() {
            self.hide();
            return;
        }
        let strip_w = target_rect.width.max(1);
        let strip_h = strip_height as i32;
        let strip_x = target_rect.x;
        // Lift the strip by `bottom_gap_px` so its bottom edge is that many
        // pixels above the active tab — gives a visible breathing room
        // between the strip and the window content. The daemon adds the
        // same value to `tab_strip_reserve_px` so the column geometry
        // accommodates the gap rather than overlapping content.
        let strip_y = target_rect.y - strip_h - bottom_gap_px as i32;
        self.show_overlay_rect(
            leopardwm_core_layout::Rect::new(strip_x, strip_y, strip_w, strip_h),
            tabs,
            active_idx,
            colors,
            target_monitor,
            target_workspace_idx,
            target_row_idx,
            target_column_idx,
            scale_factor,
            close_action,
            target_hwnd,
        );
    }

    /// Show the tab strip at an already-final overlay rectangle, stacked above `target_hwnd`.
    #[allow(clippy::too_many_arguments)]
    pub fn show_overlay_rect(
        &self,
        overlay: leopardwm_core_layout::Rect,
        tabs: Vec<TabLabel>,
        active_idx: usize,
        colors: TabStripColors,
        target_monitor: isize,
        target_workspace_idx: usize,
        target_row_idx: usize,
        target_column_idx: usize,
        scale_factor: f64,
        close_action: TabCloseAction,
        target_hwnd: u64,
    ) {
        let target = HWND(target_hwnd as *mut c_void);
        if tabs.is_empty() || !is_target_live_and_visible(target) {
            self.hide();
            return;
        }
        let strip_w = overlay.width.max(1);
        let strip_h = overlay.height.max(0);
        let strip_x = overlay.x;
        let strip_y = overlay.y;

        let n = tabs.len();
        let tab_w = strip_w / n as i32;
        let mut hit_rects = Vec::with_capacity(n);
        for i in 0..n {
            let left = (i as i32) * tab_w;
            // Last tab absorbs rounding remainder so hit-test covers the
            // full strip width exactly.
            let right = if i == n - 1 { strip_w } else { left + tab_w };
            hit_rects.push(RECT {
                left,
                top: 0,
                right,
                bottom: strip_h,
            });
        }

        let close_min_tab_w_px = (CLOSE_BTN_MIN_TAB_W_LOGICAL as f64 * scale_factor).round() as i32;
        let title_min_tab_w_px = title_min_tab_width(scale_factor);

        // Empty close-hit geometry makes narrow tabs' close-first click path a no-op.
        // Match render_strip_inner's geometry: parity matching keeps the pill and
        // glyph centered without a half-pixel rounding bias. Outer spacing is at
        // least the glyph's inner padding, with h_inset as a minimum.
        let h_inset = (strip_h / 6).max(4);
        let pill_size_target = (strip_h * 2 / 3).max(16).min(strip_h - 4);
        let pill_size = snap_to_parity(pill_size_target, strip_h);
        let glyph_target = (pill_size * 4 / 9).max(8);
        let glyph_render = snap_to_parity(glyph_target, pill_size);
        let bg_pad = (pill_size - glyph_render) / 2;
        let right_breathing = bg_pad.max(h_inset);
        let mut close_hit_rects = Vec::new();
        if tab_w >= close_min_tab_w_px {
            close_hit_rects.reserve(n);
            for i in 0..n {
                let left = (i as i32) * tab_w;
                let right = if i == n - 1 { strip_w } else { left + tab_w };
                let bg_right = right - right_breathing;
                let bg_w = pill_size;
                let bg_h = pill_size;
                let bg_left = bg_right - bg_w;
                let bg_top = (strip_h - bg_h) / 2;
                let bg_bottom = bg_top + bg_h;
                close_hit_rects.push(RECT {
                    left: bg_left,
                    top: bg_top,
                    right: bg_right,
                    bottom: bg_bottom,
                });
            }
        }
        let _ = bg_pad;

        let new_active = active_idx.min(n.saturating_sub(1));
        let mut reg = registry();
        let (prev_active, prev_visible, prev_transition) = reg
            .states
            .get(&(self.hwnd.0 as isize))
            .map(|s| (s.active_idx, s.visible, s.transition))
            .unwrap_or((new_active, false, None));
        let transition = if prev_visible && prev_active != new_active {
            Some(HighlightTransition {
                from_idx: prev_active,
                to_idx: new_active,
                started_at: std::time::Instant::now(),
            })
        } else if prev_visible {
            prev_transition
        } else {
            None
        };

        let mut reuse_render = false;
        if let Some(state) = reg.states.get_mut(&(self.hwnd.0 as isize)) {
            // Preserve hover state across re-renders triggered by
            // icon-poll / title-change ticks (otherwise the X flickers
            // off every couple of seconds while the user is hovering
            // a tab). Only clear when the strip's identity changes
            // (different monitor/workspace/column) OR when the tab
            // count shrinks below the hovered index — both indicate
            // the old hover target is no longer meaningful.
            let identity_changed = state.target_monitor != target_monitor
                || state.target_workspace_idx != target_workspace_idx
                || state.target_row_idx != target_row_idx
                || state.target_column_idx != target_column_idx;
            let hover_out_of_range = state.hovered_tab_idx.is_some_and(|i| i >= tabs.len());
            if identity_changed || hover_out_of_range {
                state.hovered_tab_idx = None;
                state.hovered_close_idx = None;
            }

            state.tabs = tabs.clone();
            state.active_idx = new_active;
            state.strip_w = strip_w;
            state.strip_h = strip_h;
            state.strip_screen_x = strip_x;
            state.strip_screen_y = strip_y;
            state.visible = true;
            state.target_hwnd = target_hwnd;
            state.hit_rects = hit_rects;
            state.close_hit_rects = close_hit_rects;
            state.colors = colors;
            state.target_monitor = target_monitor;
            state.target_workspace_idx = target_workspace_idx;
            state.target_row_idx = target_row_idx;
            state.target_column_idx = target_column_idx;
            state.transition = transition;
            state.close_min_tab_w_px = close_min_tab_w_px;
            state.title_min_tab_w_px = title_min_tab_w_px;
            state.close_action = close_action;
            reuse_render = prev_visible && state.can_reuse_render();
        }
        drop(reg);

        if reuse_render {
            self.reposition(strip_x, strip_y, target);
            return;
        }

        // A render can move the strip before an earlier async position lands.
        self.last_move.set(None);
        if transition.is_some() && prev_active != new_active {
            unsafe {
                let _ = SetTimer(Some(self.hwnd), HIGHLIGHT_ANIM_TIMER_ID, 16, None);
            }
        }

        render_strip_now(self.hwnd, strip_x, strip_y, strip_w, strip_h);
        if !prev_visible && is_target_live_and_visible(target) {
            let still_visible = registry()
                .states
                .get(&(self.hwnd.0 as isize))
                .is_some_and(|s| s.visible);
            if still_visible {
                crate::window_ops::record_show_window_async("tab_strip::show", self.hwnd);
                unsafe {
                    let _ = ShowWindowAsync(self.hwnd, SW_SHOWNA);
                }
            }
        }
    }

    fn reposition(&self, x: i32, y: i32, target: HWND) {
        if !is_target_live_and_visible(target) {
            hide_strip_hwnd(self.hwnd);
            return;
        }
        let mut rect = RECT::default();
        let needs_move = self.last_move.get() != Some((x, y))
            || unsafe { GetWindowRect(self.hwnd, &mut rect).is_err() }
            || (rect.left, rect.top) != (x, y);
        let plan = crate::border::plan_overlay_stack_above_target(
            self.hwnd,
            target,
            crate::border::is_border_overlay,
        );
        let site_for = |insert_after: Option<HWND>| {
            if insert_after == Some(HWND_NOTOPMOST) {
                "tab_strip::demote_topmost"
            } else {
                "tab_strip::reposition"
            }
        };
        let apply_move_and_z = |insert_after: Option<HWND>| {
            let mut flags = SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
            if !needs_move {
                flags |= SWP_NOMOVE;
            }
            if insert_after.is_none() {
                flags |= SWP_NOZORDER;
            }
            crate::window_ops::record_set_window_pos(site_for(insert_after), self.hwnd, flags);
            let submitted =
                unsafe { SetWindowPos(self.hwnd, insert_after, x, y, 0, 0, flags).is_ok() };
            if needs_move {
                self.last_move.set(submitted.then_some((x, y)));
            }
        };
        match plan {
            crate::border::OverlayStackPlan::Keep if !needs_move => {}
            crate::border::OverlayStackPlan::Keep => apply_move_and_z(None),
            crate::border::OverlayStackPlan::Set(z) => apply_move_and_z(Some(z)),
            crate::border::OverlayStackPlan::Pair(first, second) => {
                let first_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
                crate::window_ops::record_set_window_pos(
                    site_for(Some(first)),
                    self.hwnd,
                    first_flags,
                );
                unsafe {
                    let _ = SetWindowPos(self.hwnd, Some(first), 0, 0, 0, 0, first_flags);
                }
                apply_move_and_z(Some(second));
            }
        }
    }

    /// Hide the tab strip overlay.
    pub fn hide(&self) {
        hide_strip_hwnd(self.hwnd);
    }

    /// Re-stack the strip directly above its target window without re-rendering.
    ///
    /// `show()` already stacks on every paint, but during an OS-driven drag
    /// the dragged window gets continuously raised between our repaints,
    /// pushing the strip behind it. The drag handler calls this on every
    /// mouse move so the strip stays above its target (and below any window
    /// in front of that target) without triggering a full re-render.
    ///
    /// No-op when the strip isn't currently visible — we don't want to
    /// resurrect a hidden strip during e.g. a drag over a Vertical column.
    pub fn raise(&self) {
        stack_or_hide_current_target(self.hwnd, "tab_strip::raise");
    }

    /// Resolve a tab's screen-coord rect (top-left x, y + width, height).
    /// Used by the daemon to position the inline rename popup precisely
    /// over the tab cell. Returns `None` if the strip is hidden or the
    /// index is out of range. Safe to call from any thread.
    pub fn tab_screen_rect(&self, tab_idx: usize) -> Option<(i32, i32, i32, i32)> {
        let reg = registry();
        let state = reg.states.get(&(self.hwnd.0 as isize))?;
        if !state.visible {
            return None;
        }
        let rect = state.hit_rects.get(tab_idx)?;
        Some((
            state.strip_screen_x + rect.left,
            state.strip_screen_y + rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ))
    }

    /// Current colors used by the strip. Used by the inline rename popup
    /// to match the tab's appearance.
    pub fn current_colors(&self) -> Option<TabStripColors> {
        let reg = registry();
        reg.states.get(&(self.hwnd.0 as isize)).map(|s| s.colors)
    }

    /// Hit-test this strip against a screen-coordinate point. Returns
    /// `None` if the strip isn't currently visible, or the point isn't
    /// over any tab rect. Drag-and-drop callers iterate over every live
    /// strip to find the first hit.
    pub fn hit_test_screen(&self, screen_x: i32, screen_y: i32) -> Option<TabStripHit> {
        let reg = registry();
        let state = reg.states.get(&(self.hwnd.0 as isize))?;
        if !state.visible {
            return None;
        }
        let rel_x = screen_x - state.strip_screen_x;
        let rel_y = screen_y - state.strip_screen_y;
        if rel_x < 0 || rel_y < 0 || rel_x >= state.strip_w || rel_y >= state.strip_h {
            return None;
        }
        state.hit_rects.iter().enumerate().find_map(|(i, r)| {
            if rel_x >= r.left && rel_x < r.right && rel_y >= r.top && rel_y < r.bottom {
                Some(TabStripHit {
                    monitor: state.target_monitor,
                    workspace_idx: state.target_workspace_idx,
                    row_idx: state.target_row_idx,
                    column_idx: state.target_column_idx,
                    tab_idx: i,
                })
            } else {
                None
            }
        })
    }
}

/// Coverage of one pixel against a rounded-rect shape, using 4x4
/// sub-pixel supersampling. Used by `aa_fill_rounded` to produce smooth
/// curve edges that GDI's aliased `RoundRect` can't deliver.
///
/// Returns 1.0 for pixels fully inside the rectangle (away from corners),
/// 0.0 for pixels fully outside the rounded curve, and a fractional value
/// for pixels straddling a corner edge.
fn pixel_coverage_rounded(
    x: i32,
    y: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
) -> f32 {
    if x < left || x >= right || y < top || y >= bottom {
        return 0.0;
    }
    if radius <= 0 {
        return 1.0;
    }
    let in_left = x < left + radius;
    let in_right = x >= right - radius;
    let in_top = y < top + radius;
    let in_bottom = y >= bottom - radius;

    if !((in_left || in_right) && (in_top || in_bottom)) {
        return 1.0;
    }

    let cx = if in_left {
        (left + radius) as f32
    } else {
        (right - radius) as f32
    };
    let cy = if in_top {
        (top + radius) as f32
    } else {
        (bottom - radius) as f32
    };
    let r2 = (radius * radius) as f32;

    const SAMPLES: i32 = 4;
    let mut covered = 0;
    for sy in 0..SAMPLES {
        for sx in 0..SAMPLES {
            let fx = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32 - cx;
            let fy = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32 - cy;
            // Outside corner-radius arc only if the sample is in the
            // outer quadrant; inside the inner straight region we
            // always count as covered (handled by SAMPLES iteration
            // arriving at points where dx/dy are negative).
            let test_x = if in_left { -fx } else { fx };
            let test_y = if in_top { -fy } else { fy };
            let dx = test_x.max(0.0);
            let dy = test_y.max(0.0);
            if dx * dx + dy * dy <= r2 {
                covered += 1;
            }
        }
    }
    covered as f32 / (SAMPLES * SAMPLES) as f32
}

/// Source-over composite an AA rounded-rect fill into a 32-bpp BGRA
/// pixel buffer. RGB is written non-premultiplied; the caller is
/// responsible for premultiplying at the end before
/// `UpdateLayeredWindow` (since `AC_SRC_ALPHA` expects premultiplied
/// data).
///
/// `color_bgra` is packed as `0xBBGGRR` matching `COLORREF`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn aa_fill_rounded(
    pixels: &mut [u8],
    bmp_w: i32,
    bmp_h: i32,
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    radius: i32,
    color_bgra: u32,
) {
    let radius = radius
        .min((right - left) / 2)
        .min((bottom - top) / 2)
        .max(0);
    let src_b = ((color_bgra >> 16) & 0xFF) as f32;
    let src_g = ((color_bgra >> 8) & 0xFF) as f32;
    let src_r = (color_bgra & 0xFF) as f32;

    let y_start = top.max(0);
    let y_end = bottom.min(bmp_h);
    let x_start = left.max(0);
    let x_end = right.min(bmp_w);

    for y in y_start..y_end {
        for x in x_start..x_end {
            let coverage = pixel_coverage_rounded(x, y, left, top, right, bottom, radius);
            if coverage <= 0.0 {
                continue;
            }
            let idx = ((y * bmp_w + x) * 4) as usize;
            let src_a = coverage;
            let dst_a = pixels[idx + 3] as f32 / 255.0;
            // Source-over with non-premultiplied src and dst:
            //   out_a = src_a + dst_a * (1 - src_a)
            //   out_c = (src_c * src_a + dst_c * dst_a * (1 - src_a)) / out_a
            let inv_src = 1.0 - src_a;
            let out_a = src_a + dst_a * inv_src;
            if out_a <= 0.0 {
                continue;
            }
            let dst_b = pixels[idx] as f32;
            let dst_g = pixels[idx + 1] as f32;
            let dst_r = pixels[idx + 2] as f32;
            let out_b = (src_b * src_a + dst_b * dst_a * inv_src) / out_a;
            let out_g = (src_g * src_a + dst_g * dst_a * inv_src) / out_a;
            let out_r = (src_r * src_a + dst_r * dst_a * inv_src) / out_a;
            pixels[idx] = out_b.round().clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = out_g.round().clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = out_r.round().clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Bake a soft drop shadow into the BGRA pixel buffer underneath where
/// a rounded-rectangle content area will be drawn. Win11's DWM gives
/// top-level popups a compositor shadow that wraps the *window
/// rectangle* and ignores layered alpha — so any rounded layered
/// content has a visible square-cornered shadow leaking out at the
/// corners. We disable that compositor shadow and bake our own here:
/// rasterize the rounded rect into an alpha mask, slightly offset
/// downward to suggest light from above, then box-blur it for soft
/// edges and composite as premultiplied black at low opacity.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bake_soft_shadow(
    pixels: &mut [u8],
    bmp_w: i32,
    bmp_h: i32,
    content_x: i32,
    content_y: i32,
    content_w: i32,
    content_h: i32,
    radius: i32,
) {
    const SHADOW_OFFSET_Y: i32 = 2;
    const BLUR_RADIUS: i32 = 5;
    const SHADOW_OPACITY: u32 = 90; // ~35% of 255

    let n = (bmp_w * bmp_h) as usize;
    let mut alpha = vec![0u8; n];

    let left = content_x;
    let top = content_y + SHADOW_OFFSET_Y;
    let right = content_x + content_w;
    let bottom = content_y + content_h + SHADOW_OFFSET_Y;
    let r = radius
        .min((right - left) / 2)
        .min((bottom - top) / 2)
        .max(0);

    for y in top.max(0)..bottom.min(bmp_h) {
        for x in left.max(0)..right.min(bmp_w) {
            let coverage = pixel_coverage_rounded(x, y, left, top, right, bottom, r);
            if coverage > 0.0 {
                let idx = (y * bmp_w + x) as usize;
                alpha[idx] = (coverage * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    let mut tmp = vec![0u8; n];
    box_blur_alpha_horizontal(&alpha, &mut tmp, bmp_w, bmp_h, BLUR_RADIUS);
    box_blur_alpha_vertical(&tmp, &mut alpha, bmp_w, bmp_h, BLUR_RADIUS);

    for (i, &a) in alpha.iter().enumerate() {
        if a == 0 {
            continue;
        }
        let scaled = (a as u32 * SHADOW_OPACITY / 255) as u8;
        let pi = i * 4;
        // Premultiplied black: RGB = 0, A = shadow alpha.
        pixels[pi] = 0;
        pixels[pi + 1] = 0;
        pixels[pi + 2] = 0;
        pixels[pi + 3] = scaled;
    }
}

fn box_blur_alpha_horizontal(src: &[u8], dst: &mut [u8], w: i32, h: i32, r: i32) {
    for y in 0..h {
        let row = (y * w) as usize;
        for x in 0..w {
            let lo = (x - r).max(0);
            let hi = (x + r).min(w - 1);
            let mut sum: u32 = 0;
            for nx in lo..=hi {
                sum += src[row + nx as usize] as u32;
            }
            let count = (hi - lo + 1) as u32;
            dst[row + x as usize] = (sum / count) as u8;
        }
    }
}

fn box_blur_alpha_vertical(src: &[u8], dst: &mut [u8], w: i32, h: i32, r: i32) {
    for x in 0..w {
        for y in 0..h {
            let lo = (y - r).max(0);
            let hi = (y + r).min(h - 1);
            let mut sum: u32 = 0;
            for ny in lo..=hi {
                sum += src[(ny * w + x) as usize] as u32;
            }
            let count = (hi - lo + 1) as u32;
            dst[(y * w + x) as usize] = (sum / count) as u8;
        }
    }
}

/// Anti-aliased diagonal-line rasterizer used to draw the close-X
/// glyph. GDI's `CreatePen` only supports integer stroke widths, so a
/// 1.5px-equivalent stroke requires manual sub-pixel coverage. This
/// function computes pixel coverage by perpendicular distance from the
/// line segment and composites with source-over (lerp toward the pen
/// color in the existing buffer).
///
/// `half_width` is the stroke half-width in pixels (use 0.75 for a
/// 1.5px line). `color_bgra` is packed `0xBBGGRR`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn aa_fill_line_stroke(
    pixels: &mut [u8],
    bmp_w: i32,
    bmp_h: i32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    half_width: f32,
    color_bgra: u32,
) {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let line_len_sq = dx * dx + dy * dy;
    if line_len_sq < 1.0e-3 {
        return;
    }

    let pad = half_width + 1.0;
    let bx_min = ((x1.min(x2) - pad).floor() as i32).max(0);
    let bx_max = ((x1.max(x2) + pad).ceil() as i32).min(bmp_w);
    let by_min = ((y1.min(y2) - pad).floor() as i32).max(0);
    let by_max = ((y1.max(y2) + pad).ceil() as i32).min(bmp_h);

    let src_b = ((color_bgra >> 16) & 0xFF) as f32;
    let src_g = ((color_bgra >> 8) & 0xFF) as f32;
    let src_r = (color_bgra & 0xFF) as f32;

    for y in by_min..by_max {
        for x in bx_min..bx_max {
            let px = x as f32 + 0.5;
            let py = y as f32 + 0.5;
            // Clamp the projection to the segment so coverage uses the nearest endpoint
            // beyond either end, rather than extending the stroke indefinitely.
            let t = (((px - x1) * dx + (py - y1) * dy) / line_len_sq).clamp(0.0, 1.0);
            let qx = x1 + dx * t;
            let qy = y1 + dy * t;
            let dxp = px - qx;
            let dyp = py - qy;
            let dist = (dxp * dxp + dyp * dyp).sqrt();
            // Linear falloff over the last pixel of the stroke edge.
            let coverage = (half_width + 0.5 - dist).clamp(0.0, 1.0);
            if coverage <= 0.0 {
                continue;
            }
            let idx = ((y * bmp_w + x) * 4) as usize;
            let cur_b = pixels[idx] as f32;
            let cur_g = pixels[idx + 1] as f32;
            let cur_r = pixels[idx + 2] as f32;
            let cur_a = pixels[idx + 3] as f32;
            // Lerp toward source by coverage (non-premultiplied RGB).
            pixels[idx] = (src_b * coverage + cur_b * (1.0 - coverage))
                .round()
                .clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = (src_g * coverage + cur_g * (1.0 - coverage))
                .round()
                .clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = (src_r * coverage + cur_r * (1.0 - coverage))
                .round()
                .clamp(0.0, 255.0) as u8;
            // Bump alpha up if we're drawing into an under-alpha region
            // (e.g. just outside the pill bg). Otherwise the existing
            // (fully opaque) bg pixel stays at 255.
            pixels[idx + 3] = (255.0 * coverage + cur_a * (1.0 - coverage))
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
}

#[cfg(test)]
thread_local! {
    static BEFORE_POST_PAINT_STACK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// Snapshot state before rendering, whether called by daemon updates or the
/// UI thread's timer and hover handlers.
fn render_strip_now(hwnd: HWND, x: i32, y: i32, w: i32, h: i32) {
    if w <= 0 || h <= 0 {
        return;
    }
    let (mut content, transition) = {
        let mut reg = registry();
        let Some(s) = reg.states.get_mut(&(hwnd.0 as isize)) else {
            return;
        };
        if s.tabs.is_empty() {
            return;
        }
        s.render_overlapped = s.renders_in_flight != 0;
        s.renders_in_flight += 1;
        s.rendered_content = None;
        (s.content(), s.transition)
    };
    content.width = w;
    content.height = h;
    let rendered = render_strip_inner(
        hwnd,
        x,
        y,
        w,
        h,
        &content.tabs,
        content.active_idx,
        content.colors,
        transition,
        content.hovered_tab,
        content.hovered_close,
        content.close_min,
        content.title_min,
    );
    #[cfg(test)]
    if let Some(hook) = BEFORE_POST_PAINT_STACK.with(|cell| cell.borrow_mut().take()) {
        hook();
    }
    // Re-read visibility and target after painting so a concurrent switch to
    // another tab isn't hidden or restacked using the pre-paint snapshot.
    // Visibility is handled by show_overlay_rect; timer and hover repaints
    // must not resurrect a strip after an asynchronous hide.
    stack_or_hide_current_target(hwnd, "tab_strip::pin_on_paint");
    let mut reg = registry();
    if let Some(s) = reg.states.get_mut(&(hwnd.0 as isize)) {
        // Overlapping paints cannot certify which bitmap won the race.
        s.renders_in_flight -= 1;
        s.rendered_content = if rendered && transition.is_none() && !s.render_overlapped {
            Some(content)
        } else {
            None
        };
    }
}

fn title_min_tab_width(scale_factor: f64) -> i32 {
    (TITLE_VISIBLE_MIN_TAB_W_LOGICAL as f64 * scale_factor).round() as i32
}

/// Paint a tab strip at rest, with nothing hovered, into any layered window and
/// move it to `area` (screen coordinates).
pub(crate) fn paint_at_rest(
    hwnd: HWND,
    area: leopardwm_core_layout::Rect,
    tabs: &[TabLabel],
    active_idx: usize,
    colors: TabStripColors,
    scale_factor: f64,
) {
    if tabs.is_empty() {
        return;
    }
    // Only a hovered tab has a close button.
    let close_min_tab_w_px = i32::MAX;
    render_strip_inner(
        hwnd,
        area.x,
        area.y,
        area.width,
        area.height,
        tabs,
        active_idx,
        colors,
        None,
        None,
        None,
        close_min_tab_w_px,
        title_min_tab_width(scale_factor),
    );
}

/// Render from a state snapshot without holding the registry lock.
#[allow(clippy::too_many_arguments)]
fn render_strip_inner(
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    tabs: &[TabLabel],
    active_idx: usize,
    colors: TabStripColors,
    transition: Option<HighlightTransition>,
    hovered_tab_idx: Option<usize>,
    hovered_close_idx: Option<usize>,
    close_min_tab_w_px: i32,
    title_min_tab_w_px: i32,
) -> bool {
    if w <= 0 || h <= 0 {
        return false;
    }
    unsafe {
        // 32-bit top-down DIB. We use per-pixel alpha (AC_SRC_ALPHA)
        // for the layered-window blend so the strip's outer corners can
        // round into genuine transparency — the corners' alpha byte
        // stays at 0 and DWM composites the window/desktop through.
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h, // negative = top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };

        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbitmap) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            return false;
        };

        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let old_bm = SelectObject(hdc_mem, hbitmap.into());

        // Zero the bitmap. `CreateDIBSection` doesn't guarantee
        // zero-init, and our AA fill below SKIPS pixels with zero
        // coverage rather than writing zeros — so any heap garbage
        // in the corners would composite as visible junk without
        // this explicit clear.
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
        pixels.fill(0);

        // Match Win11's ~8px corners at the default h=28, scaling with DPI.
        let strip_corner = (h * 2 / 7).max(6);

        // AA fill the strip background. GDI's RoundRect is aliased
        // and produces stair-stepped corner pixels; we rasterize
        // manually with 4x4 sub-pixel sampling so the curve edges
        // composite smoothly into the surrounding transparency.
        aa_fill_rounded(pixels, w, h, 0, 0, w, h, strip_corner, colors.bg);

        let n = tabs.len() as i32;
        let tab_w = w / n;
        let ai = active_idx.min((n as usize).saturating_sub(1)) as i32;
        let active_x_settled = ai * tab_w;
        let (active_left, active_right) = if let Some(t) = transition {
            let from = t.from_idx.min((n as usize).saturating_sub(1)) as i32;
            let to = t.to_idx.min((n as usize).saturating_sub(1)) as i32;
            let elapsed = t.started_at.elapsed().as_millis() as f64;
            let dur = HIGHLIGHT_ANIM_MS as f64;
            let raw_t = (elapsed / dur).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - raw_t).powi(3);
            let from_x = (from * tab_w) as f64;
            let to_x = (to * tab_w) as f64;
            let interp_x = (from_x + (to_x - from_x) * eased).round() as i32;
            (interp_x, interp_x + tab_w)
        } else {
            let right = if ai == n - 1 {
                w
            } else {
                active_x_settled + tab_w
            };
            (active_x_settled, right)
        };

        // Keep inset pills proportional across DPIs, with tighter inner corners.
        let h_inset = (h / 6).max(4);
        let v_inset = (h / 8).max(3);
        let corner = strip_corner.saturating_sub(2).max(4);
        let hr_left = active_left + h_inset;
        let hr_right = (active_right - h_inset).max(hr_left + 1);
        let hr_top = v_inset;
        let hr_bottom = (h - v_inset).max(hr_top + 1);

        aa_fill_rounded(
            pixels,
            w,
            h,
            hr_left,
            hr_top,
            hr_right,
            hr_bottom,
            corner,
            colors.active_bg,
        );

        // Font: Segoe UI ~12 px char height (matches Win11
        // Terminal / Edge tab title) at default DPI. Scales
        // linearly with strip height; floor of 8 px keeps it
        // legible at small DPIs. `height < 0` in CreateFontW means
        // character height (cell ascender), > 0 means cell height.
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let hfont = CreateFontW(
            -(((h as f32 * 0.43).round() as i32).max(8)),
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            FONT_PIPELINE_DEFAULT_PITCH_AND_FAMILY,
            windows::core::PCWSTR(face.as_ptr()),
        );
        let old_font = SelectObject(hdc_mem, hfont.into());
        SetBkMode(hdc_mem, TRANSPARENT);

        for (i, tab) in tabs.iter().enumerate() {
            let i_i32 = i as i32;
            let left = i_i32 * tab_w;
            let right = if i_i32 == n - 1 { w } else { left + tab_w };
            let tab_rect = RECT {
                left,
                top: 0,
                right,
                bottom: h,
            };
            let color = if i == active_idx {
                colors.active_text
            } else {
                colors.inactive_text
            };
            SetTextColor(hdc_mem, windows::Win32::Foundation::COLORREF(color));

            // Icon geometry:
            //   * `icon_size`: shrunk so the icon doesn't kiss the
            //     highlight's vertical edges — gives breathing room
            //     so the icon reads as content sitting *inside* the
            //     button rather than filling it.
            //   * `icon_top`: arithmetic vertical centerline so the
            //     icon's center sits at the strip's center,
            //     regardless of the active-highlight's v_inset.
            //   * `icon_left`: `h_inset` puts us at the highlight's
            //     left edge; `icon_inside_pad` then nudges us
            //     further right so the icon has visible padding
            //     INSIDE the highlight (otherwise it sits flush
            //     against the highlight's left edge).
            //
            // DrawIconEx writes its own premultiplied alpha; the
            // post-render fixup only promotes alpha=0 pixels with
            // non-zero RGB to 0xFF, so the icon's anti-aliased
            // edges (alpha != 0) are left untouched.
            let icon_inside_pad = (h / 6).max(4);
            // Icon size: `0.57 * strip_h` (≈ 16 px at 28 px strip)
            // matches Win11 Terminal / Edge tab icon proportions.
            // Floor of 10 px keeps it recognizable at small DPIs.
            let icon_size = ((h as f32 * 0.57).round() as i32).max(10);
            let icon_top = (h - icon_size) / 2;
            let icon_left = tab_rect.left + h_inset + icon_inside_pad;
            let mut text_left = tab_rect.left + h_inset + icon_inside_pad;
            if let Some(icon_handle) = tab.icon {
                if icon_size > 0 && icon_handle != 0 {
                    let hicon =
                        windows::Win32::UI::WindowsAndMessaging::HICON(icon_handle as *mut c_void);
                    let _ = windows::Win32::UI::WindowsAndMessaging::DrawIconEx(
                        hdc_mem,
                        icon_left,
                        icon_top,
                        hicon,
                        icon_size,
                        icon_size,
                        0,
                        None,
                        windows::Win32::UI::WindowsAndMessaging::DI_NORMAL,
                    );
                    text_left = icon_left + icon_size + icon_inside_pad;
                }
            }

            // Title is gated on the narrow-tab threshold — below it,
            // tabs render icon-only so the strip stays legible when
            // many tabs share a column.
            if tab_w >= title_min_tab_w_px {
                let mut wide: Vec<u16> = tab.title.encode_utf16().collect();
                if wide.is_empty() {
                    wide.push(0);
                }

                // Ellipsize within the tab and reserve the hovered close button's space
                // so the title cannot run underneath it.
                let mut padded = tab_rect;
                padded.left = text_left;
                let mut right_pad = h_inset + icon_inside_pad;
                if tab_w >= close_min_tab_w_px && hovered_tab_idx == Some(i) {
                    let pill_target = (h * 2 / 3).max(16).min(h - 4);
                    let pill = snap_to_parity(pill_target, h);
                    let glyph_target = (pill * 4 / 9).max(8);
                    let glyph = snap_to_parity(glyph_target, pill);
                    let bg_pad = (pill - glyph) / 2;
                    let right_breathing = bg_pad.max(h_inset);
                    right_pad = right_pad.max(right_breathing + pill + (h_inset / 2).max(3));
                }
                padded.right = tab_rect.right.saturating_sub(right_pad);
                let _ = DrawTextW(
                    hdc_mem,
                    &mut wide,
                    &mut padded,
                    DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
                );
            }

            // Match show_overlay_rect's hit geometry. Parity matching centers the
            // pill and glyph; outer spacing is at least the glyph's inner padding.
            if tab_w >= close_min_tab_w_px && hovered_tab_idx == Some(i) {
                let pill_target = (h * 2 / 3).max(16).min(h - 4);
                let pill = snap_to_parity(pill_target, h);
                let glyph_target = (pill * 4 / 9).max(8);
                let glyph = snap_to_parity(glyph_target, pill);
                let bg_pad = (pill - glyph) / 2;
                let right_breathing = bg_pad.max(h_inset);
                let bg_right = tab_rect.right - right_breathing;
                let bg_left = bg_right - pill;
                let bg_top = (h - pill) / 2;
                let bg_bottom = bg_top + pill;
                let glyph_right = bg_right - bg_pad;
                let glyph_left = glyph_right - glyph;
                let glyph_top = bg_top + bg_pad;
                let glyph_bottom = glyph_top + glyph;

                // Rounded-square hover background (Zen-style). Only
                // drawn when the mouse is directly over the pill —
                // when the user is just hovering the tab body, the
                // X stays glyph-only for a lighter feel.
                if hovered_close_idx == Some(i) {
                    let bg_radius = (pill / 3).clamp(3, pill / 2);
                    let bg_color: u32 = 0x3A3A3A;
                    aa_fill_rounded(
                        pixels, w, h, bg_left, bg_top, bg_right, bg_bottom, bg_radius, bg_color,
                    );
                }

                // Stroke half-width scales with strip height for
                // DPI-aware thickness. At default h=28, this is
                // 28/37 ≈ 0.76, yielding a ~1.5px visual stroke.
                // At higher DPI strip heights (e.g. h=42 / 150%),
                // scales to ~1.14 → ~2.3px stroke.
                let half_width = (h as f32 / 37.0).max(0.6);
                // Center the line on the half-pixel boundary so the
                // 1.5px stroke samples symmetrically around the
                // pill's geometric diagonal.
                let gl = glyph_left as f32 + 0.5;
                let gt = glyph_top as f32 + 0.5;
                let gr = glyph_right as f32 - 0.5;
                let gb = glyph_bottom as f32 - 0.5;
                aa_fill_line_stroke(pixels, w, h, gl, gt, gr, gb, half_width, color);
                aa_fill_line_stroke(pixels, w, h, gr, gt, gl, gb, half_width, color);
            }
        }

        SelectObject(hdc_mem, old_font);
        let _ = DeleteObject(hfont.into());

        // Alpha-channel fixup + premultiplication for per-pixel
        // `AC_SRC_ALPHA` compositing.
        //
        // After this point the buffer holds a mix of:
        //   * AA-rasterized strip/highlight pixels with correct
        //     non-premultiplied RGB and the right alpha already set.
        //   * GDI-rendered text pixels (RGB blended over the
        //     underlying bg color but alpha still at whatever the
        //     AA fill left it).
        //   * GDI-rendered icon pixels (DrawIconEx writes BGRA
        //     including its own alpha; treated as premultiplied
        //     output by the OS).
        //
        // Two passes:
        //   1. For any pixel where alpha is still 0 but RGB is
        //      non-zero, GDI wrote color without touching alpha —
        //      promote alpha to 0xFF so the pixel becomes
        //      hit-testable and opaque in the composite.
        //   2. Premultiply RGB by alpha so the buffer is in the
        //      premultiplied form `AC_SRC_ALPHA` expects.
        //
        // Bytes are BGRA little-endian → alpha is byte 3 of each
        // 4-byte pixel.
        let mut i = 0usize;
        while i < pixels.len() {
            let mut a = pixels[i + 3];
            if a == 0 && (pixels[i] != 0 || pixels[i + 1] != 0 || pixels[i + 2] != 0) {
                a = 0xFF;
                pixels[i + 3] = a;
            }
            if a < 0xFF {
                // AC_SRC_ALPHA requires premultiplied RGB, including zero RGB at alpha 0.
                let af = a as u32;
                pixels[i] = ((pixels[i] as u32 * af) / 255) as u8;
                pixels[i + 1] = ((pixels[i + 1] as u32 * af) / 255) as u8;
                pixels[i + 2] = ((pixels[i + 2] as u32 * af) / 255) as u8;
            }
            i += 4;
        }

        // AC_SRC_ALPHA consumes the premultiplied buffer above, including fractional
        // corner coverage. SourceConstantAlpha multiplies that per-pixel alpha
        // uniformly to apply the configured strip opacity.
        let pt_dst = POINT { x, y };
        let sz = SIZE { cx: w, cy: h };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: colors.opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        crate::window_ops::record_update_layered_window("tab_strip::paint", hwnd);
        let rendered = UpdateLayeredWindow(
            hwnd,
            Some(hdc_screen),
            Some(&pt_dst),
            Some(&sz),
            Some(hdc_mem),
            Some(&pt_src),
            windows::Win32::Foundation::COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        SelectObject(hdc_mem, old_bm);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);
        let _ = DeleteObject(hbitmap.into());
        rendered.is_ok()
    }
}

impl Drop for TabStripOverlay {
    fn drop(&mut self) {
        // Signal the strip thread to exit its message loop. It cleans
        // up its own hwnd, the tooltip popup, and its registry entries
        // before returning, so Drop just needs to wake it and join.
        //
        // Try PostMessageW first (the hwnd is still alive in the common
        // case); fall back to PostThreadMessageW if the window has been
        // destroyed externally. Mirrors the pattern in `hotkeys.rs`.
        crate::window_ops::record_post_message("tab_strip::drop_quit", self.hwnd);
        let posted_via_window = unsafe {
            windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                Some(self.hwnd),
                WM_QUIT_TAB_STRIP_THREAD,
                WPARAM(0),
                LPARAM(0),
            )
            .is_ok()
        };
        if !posted_via_window {
            let _ = unsafe {
                windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(
                    self.thread_id,
                    WM_QUIT_TAB_STRIP_THREAD,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
        if let Some(thread) = self._thread.take() {
            let _ = thread.join();
        }
    }
}

fn tooltip_text_for(close_action: TabCloseAction) -> &'static str {
    match close_action {
        TabCloseAction::CloseWindow => "Close window",
        TabCloseAction::Untab => "Untab this window",
    }
}

/// Read the system app-theme preference without caching.
fn is_dark_mode() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("AppsUseLightTheme"))
        .map(|v| v == 0)
        .unwrap_or(false)
}

/// `GetSysColor` returns a `COLORREF` packed as `0x00BBGGRR`, matching
/// the color contract used by GDI and our pixel rasterizers.
unsafe fn sys_color_bgr(idx: windows::Win32::Graphics::Gdi::SYS_COLOR_INDEX) -> u32 {
    windows::Win32::Graphics::Gdi::GetSysColor(idx)
}

/// Resolve the tooltip palette from the live system theme:
/// - High contrast: use system theme colors directly (mandatory for
///   accessibility — hardcoded palettes are illegal under HC).
/// - Dark mode: Win11 Fluent dark tooltip palette.
/// - Light mode: Win11 Fluent light tooltip palette.
///
/// Returns `(bg, text, border)` packed as `0xBBGGRR`.
pub(crate) unsafe fn tooltip_theme_colors() -> (u32, u32, u32) {
    use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, COLOR_WINDOWFRAME, COLOR_WINDOWTEXT};
    if crate::is_high_contrast_enabled() {
        return (
            sys_color_bgr(COLOR_WINDOW),
            sys_color_bgr(COLOR_WINDOWTEXT),
            sys_color_bgr(COLOR_WINDOWFRAME),
        );
    }
    if is_dark_mode() {
        (0x202020, 0xE6E6E6, 0x0F0F0F)
    } else {
        (0xF9F9F9, 0x1C1C1C, 0xC8C8C8)
    }
}

/// Create the custom layered tooltip on the strip's UI thread.
/// A layered parent does not reliably route mouse events to comctl32's
/// `TOOLTIPS_CLASS`, so the strip drives this popup's hover timing itself.
unsafe fn create_tooltip_popup(strip_hwnd: HWND) {
    let class_name: Vec<u16> = "LeopardWMTabTooltip\0".encode_utf16().collect();
    let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
    // UpdateLayeredWindow supplies the backing; no background brush is needed.
    // Omit CS_DROPSHADOW because its rectangular shadow ignores transparent
    // rounded corners. DWM's compositor shadow is disabled below for the same
    // reason; the bitmap carries a rounded soft shadow instead.
    let wc = WNDCLASSW {
        style: WNDCLASS_STYLES(0),
        lpfnWndProc: Some(tooltip_popup_proc),
        lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
        hCursor: arrow,
        ..Default::default()
    };
    let _ = RegisterClassW(&wc);

    let popup = CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        windows::core::PCWSTR(class_name.as_ptr()),
        None,
        WS_POPUP,
        0,
        0,
        1,
        1,
        None,
        None,
        None,
        None,
    );
    match popup {
        Ok(popup) => {
            // Opt out of Win11's automatic DWM rounded-corner shadow.
            // DWM draws the shadow around the *window rectangle*, ignoring
            // our layered-alpha rounded corners — that's the source of the
            // rectangular shadow artifact at the bottom-right. We bake our
            // own soft shadow into the bitmap instead.
            use windows::Win32::Graphics::Dwm::{
                DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_NCRENDERING_POLICY,
                DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
            };
            let pref = DWMWCP_DONOTROUND;
            crate::window_ops::record_dwm_set_window_attribute(
                "tab_strip::tooltip_corner_pref",
                popup,
                DWMWA_WINDOW_CORNER_PREFERENCE,
            );
            let _ = DwmSetWindowAttribute(
                popup,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const c_void,
                std::mem::size_of_val(&pref) as u32,
            );
            let policy = DWMNCRP_DISABLED;
            crate::window_ops::record_dwm_set_window_attribute(
                "tab_strip::tooltip_nc_policy",
                popup,
                DWMWA_NCRENDERING_POLICY,
            );
            let _ = DwmSetWindowAttribute(
                popup,
                DWMWA_NCRENDERING_POLICY,
                &policy as *const _ as *const c_void,
                std::mem::size_of_val(&policy) as u32,
            );
            let strip_hwnd_isize = strip_hwnd.0 as isize;
            let popup_isize = popup.0 as isize;
            let mut reg = registry();
            if let Some(state) = reg.states.get_mut(&strip_hwnd_isize) {
                state.tooltip_hwnd_raw = popup_isize;
            }
            reg.tooltip_owners.insert(popup_isize, strip_hwnd_isize);
            tracing::debug!("Tab tooltip popup created: hwnd={:?}", popup.0);
        }
        Err(e) => {
            tracing::warn!("Failed to create tab tooltip popup: {}", e);
        }
    }
}

/// Use the system message-area font, falling back to Segoe UI if the
/// NONCLIENTMETRICS query fails.
pub(crate) unsafe fn create_tooltip_font() -> HFONT {
    use windows::Win32::UI::WindowsAndMessaging::{
        SystemParametersInfoW, NONCLIENTMETRICSW, SPI_GETNONCLIENTMETRICS,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
    };
    let mut ncm = NONCLIENTMETRICSW {
        cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
        ..Default::default()
    };
    let ok = SystemParametersInfoW(
        SPI_GETNONCLIENTMETRICS,
        ncm.cbSize,
        Some(&mut ncm as *mut _ as *mut c_void),
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
    );
    if ok.is_ok() {
        // `lfMessageFont` is the system message-area font — what
        // dialogs / WinUI tooltips render with. Use it verbatim so we
        // inherit the user's font preference + DPI scaling.
        let lf = &ncm.lfMessageFont;
        return windows::Win32::Graphics::Gdi::CreateFontIndirectW(lf as *const _);
    }
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem();
    let height_px = (14i32 * dpi as i32 / 96).max(11);
    CreateFontW(
        -height_px,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        FONT_PIPELINE_DEFAULT_PITCH_AND_FAMILY,
        windows::core::PCWSTR(face.as_ptr()),
    )
}

unsafe fn show_tooltip_popup(strip_hwnd: HWND, text: &str, anchor_screen_rect: RECT) {
    let popup_hwnd_raw = {
        let mut reg = registry();
        let Some(state) = reg.states.get_mut(&(strip_hwnd.0 as isize)) else {
            return;
        };
        state.tooltip_text = text.to_string();
        state.tooltip_hwnd_raw
    };
    if popup_hwnd_raw == 0 {
        return;
    }
    let popup = HWND(popup_hwnd_raw as *mut c_void);

    // Measure the text with DT_CALCRECT against the same font we'll
    // render with so the popup width is exact.
    let hdc_screen = GetDC(None);
    let font = create_tooltip_font();
    let old_font = SelectObject(hdc_screen, font.into());
    let mut text_utf16: Vec<u16> = text.encode_utf16().collect();
    if text_utf16.is_empty() {
        text_utf16.push(0);
    }
    let mut measure = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let _ = DrawTextW(
        hdc_screen,
        &mut text_utf16,
        &mut measure,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    );
    SelectObject(hdc_screen, old_font);
    let _ = DeleteObject(font.into());
    ReleaseDC(None, hdc_screen);

    // Match Win11 tooltip spacing: generous horizontal padding, modest vertical padding.
    let pad_x = 14i32;
    let pad_y = 8i32;
    let popup_w = (measure.right - measure.left) + pad_x * 2;
    let popup_h = (measure.bottom - measure.top) + pad_y * 2;

    let anchor_w = anchor_screen_rect.right - anchor_screen_rect.left;
    let anchor_cx = anchor_screen_rect.left + anchor_w / 2;
    let popup_x = anchor_cx - popup_w / 2;
    let popup_y = anchor_screen_rect.bottom + 6;

    // Layered + per-pixel alpha — gives smooth AA rounded corners with
    // a properly-shaped drop shadow baked into the bitmap. `SetWindowRgn`
    // would clip at pixel boundaries (visible jaggies), and DWM's own
    // compositor shadow wraps the *window rectangle* (visible square
    // shadow artifact at the corners) — so we draw our own.
    //
    // Start at SCA=0 (invisible) then drive the fade via a WM_TIMER
    // that re-renders with progressively higher SCA. The bitmap itself
    // doesn't change between frames, only the layered blend's alpha.
    render_tooltip_layered(popup, popup_x, popup_y, popup_w, popup_h, text, 0);
    crate::window_ops::record_show_window("tab_strip::tooltip_show", popup);
    let _ = ShowWindow(popup, SW_SHOWNOACTIVATE);

    {
        let mut reg = registry();
        if let Some(state) = reg.states.get_mut(&(strip_hwnd.0 as isize)) {
            state.tooltip_anchor_rect = Some(anchor_screen_rect);
            state.tooltip_fade_start = Some(std::time::Instant::now());
        }
    }
    // Use the popup HWND so the fade timer reaches tooltip_popup_proc on the
    // shared UI message loop.
    let _ = SetTimer(
        Some(popup),
        TOOLTIP_FADE_TIMER_ID,
        TOOLTIP_FADE_INTERVAL_MS,
        None,
    );
}

/// Render a BGRA tooltip with a rounded fill, baked shadow, and GDI text.
/// Alpha fixup and premultiplication prepare it for UpdateLayeredWindow.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn render_tooltip_layered(
    popup: HWND,
    content_x: i32,
    content_y: i32,
    content_w: i32,
    content_h: i32,
    text: &str,
    overall_alpha: u8,
) {
    if content_w <= 0 || content_h <= 0 {
        return;
    }
    let (bg, text_color, _border) = tooltip_theme_colors();
    let is_hc = crate::is_high_contrast_enabled();

    // Shadow padding around the content rect. Zero in HC mode (HC
    // themes don't render decorative shadows — they use solid borders
    // via system colors). Otherwise reserves space on all sides for a
    // soft baked-in drop shadow.
    let shadow_margin: i32 = if is_hc { 0 } else { 14 };
    let w = content_w + shadow_margin * 2;
    let h = content_h + shadow_margin * 2;
    let cx = shadow_margin; // content origin inside bitmap
    let cy = shadow_margin;
    let window_x = content_x - shadow_margin;
    let window_y = content_y - shadow_margin;

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(hbitmap) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        return;
    };

    let hdc_screen = GetDC(None);
    let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
    let old_bm = SelectObject(hdc_mem, hbitmap.into());

    let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
    pixels.fill(0);

    let radius = if is_hc { 2 } else { (content_h / 5).max(5) };

    // Bake a soft drop shadow into the bitmap underneath where the
    // content rect will land. DWM's own compositor shadow tracks the
    // *window rectangle* (square) and ignores layered alpha — so we
    // disabled it via `DwmSetWindowAttribute` and draw our own here.
    if !is_hc {
        bake_soft_shadow(pixels, w, h, cx, cy, content_w, content_h, radius);
    }

    // Single rounded fill — no border. The drop shadow above gives
    // separation. High contrast themes use sharper near-square corners
    // by convention.
    aa_fill_rounded(
        pixels,
        w,
        h,
        cx,
        cy,
        cx + content_w,
        cy + content_h,
        radius,
        bg,
    );

    let font = create_tooltip_font();
    let old_font = SelectObject(hdc_mem, font.into());
    SetTextColor(hdc_mem, windows::Win32::Foundation::COLORREF(text_color));
    SetBkMode(hdc_mem, TRANSPARENT);
    let mut text_utf16: Vec<u16> = text.encode_utf16().collect();
    if text_utf16.is_empty() {
        text_utf16.push(0);
    }
    let mut text_rect = RECT {
        left: cx,
        top: cy,
        right: cx + content_w,
        bottom: cy + content_h,
    };
    let _ = DrawTextW(
        hdc_mem,
        &mut text_utf16,
        &mut text_rect,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    );
    SelectObject(hdc_mem, old_font);
    let _ = DeleteObject(font.into());

    // Same alpha-fixup pass the strip uses: promote GDI-written pixels
    // (alpha=0, RGB!=0) to opaque, then premultiply for `AC_SRC_ALPHA`.
    let mut i = 0usize;
    while i < pixels.len() {
        let mut a = pixels[i + 3];
        if a == 0 && (pixels[i] != 0 || pixels[i + 1] != 0 || pixels[i + 2] != 0) {
            a = 0xFF;
            pixels[i + 3] = a;
        }
        if a < 0xFF {
            let af = a as u32;
            pixels[i] = ((pixels[i] as u32 * af) / 255) as u8;
            pixels[i + 1] = ((pixels[i + 1] as u32 * af) / 255) as u8;
            pixels[i + 2] = ((pixels[i + 2] as u32 * af) / 255) as u8;
        }
        i += 4;
    }

    // Bake a subtle ~6% translucency directly into the bitmap. Doing
    // this via SourceConstantAlpha confuses DWM's drop shadow (it
    // samples the layered alpha twice and produces a dark gradient
    // artifact in the corners), so we scale RGBA together to preserve
    // the premultiplied relationship. Skipped in High Contrast — those
    // themes mandate solid, fully-opaque backgrounds for legibility.
    if !is_hc {
        const BLEED_SCALE: u32 = 240; // ~94%
        let mut i = 0usize;
        while i < pixels.len() {
            pixels[i] = ((pixels[i] as u32 * BLEED_SCALE) / 255) as u8;
            pixels[i + 1] = ((pixels[i + 1] as u32 * BLEED_SCALE) / 255) as u8;
            pixels[i + 2] = ((pixels[i + 2] as u32 * BLEED_SCALE) / 255) as u8;
            pixels[i + 3] = ((pixels[i + 3] as u32 * BLEED_SCALE) / 255) as u8;
            i += 4;
        }
    }

    let pt_dst = POINT {
        x: window_x,
        y: window_y,
    };
    let sz = SIZE { cx: w, cy: h };
    let pt_src = POINT { x: 0, y: 0 };
    // SourceConstantAlpha drives the fade. With DWM's compositor shadow disabled,
    // it fades only the bitmap's content and baked shadow, avoiding the
    // compositor-shadow interaction described above.
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: overall_alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    crate::window_ops::record_update_layered_window("tab_strip::tooltip_paint", popup);
    let _ = UpdateLayeredWindow(
        popup,
        Some(hdc_screen),
        Some(&pt_dst),
        Some(&sz),
        Some(hdc_mem),
        Some(&pt_src),
        windows::Win32::Foundation::COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );

    SelectObject(hdc_mem, old_bm);
    let _ = DeleteDC(hdc_mem);
    ReleaseDC(None, hdc_screen);
    let _ = DeleteObject(hbitmap.into());
}

unsafe fn hide_tooltip_popup(strip_hwnd: HWND) {
    let popup_hwnd_raw = {
        let mut reg = registry();
        let Some(s) = reg.states.get_mut(&(strip_hwnd.0 as isize)) else {
            return;
        };
        // Clear fade state so any in-flight fade tick exits cleanly
        // and the next show starts a fresh animation.
        s.tooltip_fade_start = None;
        s.tooltip_anchor_rect = None;
        s.tooltip_hwnd_raw
    };
    if popup_hwnd_raw == 0 {
        return;
    }
    let popup = HWND(popup_hwnd_raw as *mut c_void);
    let _ = KillTimer(Some(popup), TOOLTIP_FADE_TIMER_ID);
    if IsWindowVisible(popup).as_bool() {
        crate::window_ops::record_show_window("tab_strip::tooltip_hide", popup);
        let _ = ShowWindow(popup, SW_HIDE);
    }
}

/// Keep the tooltip non-activating and drive its layered fade on the UI thread.
unsafe extern "system" fn tooltip_popup_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_ERASEBKGND {
        // UpdateLayeredWindow supplies the pixels; suppress background erasure.
        return LRESULT(1);
    }
    // Fade-in animation: scale `SourceConstantAlpha` from 0 → 255 over
    // `TOOLTIP_FADE_MS`, re-rendering the layered bitmap each tick.
    // The bitmap rasterization is cheap (a few thousand pixels) so it
    // costs less than caching the DIB section across frames.
    if msg == WM_TIMER && wparam.0 == TOOLTIP_FADE_TIMER_ID {
        let snapshot = {
            let reg = registry();
            let key = owner_strip_isize(hwnd, &reg);
            let Some(state) = reg.states.get(&key) else {
                let _ = KillTimer(Some(hwnd), TOOLTIP_FADE_TIMER_ID);
                return LRESULT(0);
            };
            match (state.tooltip_fade_start, state.tooltip_anchor_rect) {
                (Some(start), Some(rect)) => Some((start, rect, state.tooltip_text.clone())),
                _ => None,
            }
        };
        let Some((start, anchor, text)) = snapshot else {
            let _ = KillTimer(Some(hwnd), TOOLTIP_FADE_TIMER_ID);
            return LRESULT(0);
        };
        let elapsed_ms = start.elapsed().as_millis() as u64;
        let progress = (elapsed_ms.min(TOOLTIP_FADE_MS) as f32) / TOOLTIP_FADE_MS as f32;
        let eased = 1.0 - (1.0 - progress).powi(3);
        let alpha = (eased * 255.0).round().clamp(0.0, 255.0) as u8;

        render_tooltip_at_alpha(hwnd, &text, &anchor, alpha);

        if elapsed_ms >= TOOLTIP_FADE_MS {
            let _ = KillTimer(Some(hwnd), TOOLTIP_FADE_TIMER_ID);
            let mut reg = registry();
            let key = owner_strip_isize(hwnd, &reg);
            if let Some(state) = reg.states.get_mut(&key) {
                state.tooltip_fade_start = None;
            }
        }
        return LRESULT(0);
    }
    // UpdateLayeredWindow supplies layered pixels, not WM_PAINT.
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe fn render_tooltip_at_alpha(popup: HWND, text: &str, anchor_screen_rect: &RECT, alpha: u8) {
    let hdc_screen = GetDC(None);
    let font = create_tooltip_font();
    let old_font = SelectObject(hdc_screen, font.into());
    let mut text_utf16: Vec<u16> = text.encode_utf16().collect();
    if text_utf16.is_empty() {
        text_utf16.push(0);
    }
    let mut measure = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    let _ = DrawTextW(
        hdc_screen,
        &mut text_utf16,
        &mut measure,
        DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
    );
    SelectObject(hdc_screen, old_font);
    let _ = DeleteObject(font.into());
    ReleaseDC(None, hdc_screen);

    let pad_x = 14i32;
    let pad_y = 8i32;
    let popup_w = (measure.right - measure.left) + pad_x * 2;
    let popup_h = (measure.bottom - measure.top) + pad_y * 2;
    let anchor_w = anchor_screen_rect.right - anchor_screen_rect.left;
    let anchor_cx = anchor_screen_rect.left + anchor_w / 2;
    let popup_x = anchor_cx - popup_w / 2;
    let popup_y = anchor_screen_rect.bottom + 6;

    render_tooltip_layered(popup, popup_x, popup_y, popup_w, popup_h, text, alpha);
}

/// Generate a 16-logical-pixel-square (DPI-scaled) PARGB bitmap with a
/// Segoe Fluent Icons glyph rendered at `color_bgr`. Renders at 3× the
/// target size with greyscale AA, then downsamples to the target via a
/// 3×3 box filter. The supersample is what produces clean curves at
/// menu-icon resolution — direct 16px rendering produces visible stair-
/// step edges no matter how good the AA mode.
///
/// Output is premultiplied 32-bpp BGRA so the Win11 modern menu
/// compositor renders it cleanly through `MIIM_BITMAP` — same path
/// Edge / Explorer use for their menu icons.
pub(crate) unsafe fn create_menu_glyph_bitmap(glyph: u16, color_bgr: u32) -> HBITMAP {
    let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem();
    let size = ((16i32 * dpi as i32) / 96).max(16);
    create_glyph_bitmap_at_size(glyph, color_bgr, size)
}

const TEXT_SUPERSAMPLE: i32 = 3;

/// Like `create_menu_glyph_bitmap` but renders at a caller-specified
/// pixel size. Used by the rename popup's check button, where the
/// target rect is computed from the tab cell rather than the menu's
/// fixed 16-logical-pixel icon column.
pub(crate) unsafe fn create_glyph_bitmap_at_size(glyph: u16, color_bgr: u32, size: i32) -> HBITMAP {
    if size <= 0 {
        return HBITMAP::default();
    }
    // Glyph fills ~80% of the cell — matches Terminal's visual weight.
    let glyph_h_px = (size * TEXT_SUPERSAMPLE * 8) / 10;
    create_text_bitmap_ss(
        &[glyph],
        "Segoe Fluent Icons",
        glyph_h_px,
        FW_NORMAL.0 as i32,
        color_bgr,
        size,
        size,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
    )
}

/// Rasterize `text_utf16` at `font_height_px` into a premultiplied 32-bpp BGRA
/// bitmap using supersampled greyscale anti-aliasing for transparent backgrounds.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn create_text_bitmap(
    text_utf16: &[u16],
    face_name: &str,
    font_height_px: i32,
    font_weight: i32,
    color_bgr: u32,
    width: i32,
    height: i32,
    format: DRAW_TEXT_FORMAT,
) -> HBITMAP {
    let Some(font_height_ss_px) = font_height_px.checked_mul(TEXT_SUPERSAMPLE) else {
        return HBITMAP::default();
    };
    create_text_bitmap_ss(
        text_utf16,
        face_name,
        font_height_ss_px,
        font_weight,
        color_bgr,
        width,
        height,
        format,
    )
}

#[allow(clippy::too_many_arguments)]
unsafe fn create_text_bitmap_ss(
    text_utf16: &[u16],
    face_name: &str,
    font_height_ss_px: i32,
    font_weight: i32,
    color_bgr: u32,
    width: i32,
    height: i32,
    format: DRAW_TEXT_FORMAT,
) -> HBITMAP {
    const SS: i32 = TEXT_SUPERSAMPLE;
    if width <= 0 || height <= 0 || font_height_ss_px <= 0 {
        return HBITMAP::default();
    }
    let (Some(big_w), Some(big_h)) = (width.checked_mul(SS), height.checked_mul(SS)) else {
        return HBITMAP::default();
    };
    let Some(big_bytes) = (big_w as usize)
        .checked_mul(big_h as usize)
        .and_then(|px| px.checked_mul(4))
    else {
        return HBITMAP::default();
    };

    // Render as white text into a `big_w × big_h` temp DIB.
    // We read its green channel as the alpha mask later.
    let bmi_big = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: big_w,
            biHeight: -big_h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut big_bits: *mut c_void = std::ptr::null_mut();
    let Ok(big_bmp) = CreateDIBSection(None, &bmi_big, DIB_RGB_COLORS, &mut big_bits, None, 0)
    else {
        return HBITMAP::default();
    };
    let hdc_screen = GetDC(None);
    let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
    let old_bm = SelectObject(hdc_mem, big_bmp.into());

    let big_pixels = std::slice::from_raw_parts_mut(big_bits as *mut u8, big_bytes);
    big_pixels.fill(0);

    let face: Vec<u16> = face_name.encode_utf16().chain(std::iter::once(0)).collect();
    let font = CreateFontW(
        -font_height_ss_px,
        0,
        0,
        0,
        font_weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        ANTIALIASED_QUALITY,
        FONT_PIPELINE_DEFAULT_PITCH_AND_FAMILY,
        windows::core::PCWSTR(face.as_ptr()),
    );
    let old_font = SelectObject(hdc_mem, font.into());
    SetTextColor(hdc_mem, windows::Win32::Foundation::COLORREF(0x00FFFFFF));
    SetBkMode(hdc_mem, TRANSPARENT);
    let mut text = text_utf16.to_vec();
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: big_w,
        bottom: big_h,
    };
    let _ = DrawTextW(hdc_mem, &mut text, &mut rect, format);

    SelectObject(hdc_mem, old_font);
    let _ = DeleteObject(font.into());
    SelectObject(hdc_mem, old_bm);
    let _ = DeleteDC(hdc_mem);
    ReleaseDC(None, hdc_screen);

    // Snapshot the supersampled green channel as the alpha mask, then
    // free the big DIB before we allocate the target one.
    let mut mask: Vec<u8> = Vec::with_capacity((big_w * big_h) as usize);
    {
        let mut i = 0usize;
        while i < big_pixels.len() {
            mask.push(big_pixels[i + 1]);
            i += 4;
        }
    }
    let _ = DeleteObject(big_bmp.into());

    // Allocate the target-size PARGB bitmap and downsample with an
    // unweighted box filter — average of SS×SS source pixels per
    // destination pixel.
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(hbitmap) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        return HBITMAP::default();
    };
    let pixels = std::slice::from_raw_parts_mut(bits as *mut u8, (width * height * 4) as usize);
    pixels.fill(0);

    let src_b = (color_bgr >> 16) & 0xFF;
    let src_g = (color_bgr >> 8) & 0xFF;
    let src_r = color_bgr & 0xFF;
    let divisor = (SS * SS) as u32;
    for dy in 0..height {
        for dx in 0..width {
            let mut sum: u32 = 0;
            for sy in 0..SS {
                for sx in 0..SS {
                    let bx = dx * SS + sx;
                    let by = dy * SS + sy;
                    sum += mask[(by * big_w + bx) as usize] as u32;
                }
            }
            let alpha = sum / divisor;
            let idx = ((dy * width + dx) * 4) as usize;
            pixels[idx] = ((src_b * alpha) / 255) as u8;
            pixels[idx + 1] = ((src_g * alpha) / 255) as u8;
            pixels[idx + 2] = ((src_r * alpha) / 255) as u8;
            pixels[idx + 3] = alpha as u8;
        }
    }

    hbitmap
}

unsafe fn on_highlight_anim_tick(hwnd: HWND) -> LRESULT {
    let (strip_x, strip_y, strip_w, strip_h, finished) = {
        let mut reg = registry();
        let Some(state) = reg.states.get_mut(&(hwnd.0 as isize)) else {
            return LRESULT(0);
        };
        let finished = state
            .transition
            .is_none_or(|t| t.started_at.elapsed().as_millis() as u64 >= HIGHLIGHT_ANIM_MS);
        if finished {
            state.transition = None;
        }
        (
            state.strip_screen_x,
            state.strip_screen_y,
            state.strip_w,
            state.strip_h,
            finished,
        )
    };
    render_strip_now(hwnd, strip_x, strip_y, strip_w, strip_h);
    if finished {
        let _ = KillTimer(Some(hwnd), HIGHLIGHT_ANIM_TIMER_ID);
    }
    LRESULT(0)
}

unsafe fn on_strip_mouse_move(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let raw = lparam.0 as u32;
    let mouse_x = (raw & 0xFFFF) as i16 as i32;
    let mouse_y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    let mut needs_repaint = false;
    let (strip_x, strip_y, strip_w, strip_h, close_hover_changed, now_over_close) = {
        let mut reg = registry();
        let Some(state) = reg.states.get_mut(&(hwnd.0 as isize)) else {
            return LRESULT(0);
        };
        if !state.mouse_tracking_armed {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            state.mouse_tracking_armed = true;
        }
        let new_hover = state.hit_rects.iter().enumerate().find_map(|(i, r)| {
            if mouse_x >= r.left && mouse_x < r.right && mouse_y >= r.top && mouse_y < r.bottom {
                Some(i)
            } else {
                None
            }
        });
        let new_close_hover = state.close_hit_rects.iter().enumerate().find_map(|(i, r)| {
            if mouse_x >= r.left && mouse_x < r.right && mouse_y >= r.top && mouse_y < r.bottom {
                Some(i)
            } else {
                None
            }
        });
        if state.hovered_tab_idx != new_hover {
            state.hovered_tab_idx = new_hover;
            needs_repaint = true;
        }
        let close_hover_changed = state.hovered_close_idx != new_close_hover;
        if close_hover_changed {
            state.hovered_close_idx = new_close_hover;
            state.tooltip_pending_tab = new_close_hover;
            needs_repaint = true;
        }
        (
            state.strip_screen_x,
            state.strip_screen_y,
            state.strip_w,
            state.strip_h,
            close_hover_changed,
            new_close_hover.is_some(),
        )
    };
    if needs_repaint {
        render_strip_now(hwnd, strip_x, strip_y, strip_w, strip_h);
    }
    // Reset tooltip timing when the target changes so it cannot linger on the wrong X.
    if close_hover_changed {
        let _ = KillTimer(Some(hwnd), TOOLTIP_DELAY_TIMER_ID);
        hide_tooltip_popup(hwnd);
        if now_over_close {
            let _ = SetTimer(Some(hwnd), TOOLTIP_DELAY_TIMER_ID, TOOLTIP_DELAY_MS, None);
        }
    }
    LRESULT(0)
}

unsafe fn on_strip_mouse_leave(hwnd: HWND) -> LRESULT {
    let (strip_x, strip_y, strip_w, strip_h, had_hover) = {
        let mut reg = registry();
        let Some(state) = reg.states.get_mut(&(hwnd.0 as isize)) else {
            return LRESULT(0);
        };
        let had_hover = state.hovered_tab_idx.is_some() || state.hovered_close_idx.is_some();
        state.hovered_tab_idx = None;
        state.hovered_close_idx = None;
        state.tooltip_pending_tab = None;
        state.mouse_tracking_armed = false;
        (
            state.strip_screen_x,
            state.strip_screen_y,
            state.strip_w,
            state.strip_h,
            had_hover,
        )
    };
    let _ = KillTimer(Some(hwnd), TOOLTIP_DELAY_TIMER_ID);
    hide_tooltip_popup(hwnd);
    if had_hover {
        render_strip_now(hwnd, strip_x, strip_y, strip_w, strip_h);
    }
    LRESULT(0)
}

unsafe fn on_tooltip_delay_fired(hwnd: HWND) -> LRESULT {
    let _ = KillTimer(Some(hwnd), TOOLTIP_DELAY_TIMER_ID);
    // Snapshot what we need to position the popup, then drop the
    // lock before SetWindowPos calls.
    let snapshot = {
        let reg = registry();
        let Some(state) = reg.states.get(&(hwnd.0 as isize)) else {
            return LRESULT(0);
        };
        let idx = match state.tooltip_pending_tab {
            Some(i) if state.hovered_close_idx == Some(i) => i,
            _ => return LRESULT(0),
        };
        let rect = match state.close_hit_rects.get(idx) {
            Some(r) => *r,
            None => return LRESULT(0),
        };
        let screen_rect = RECT {
            left: state.strip_screen_x + rect.left,
            top: state.strip_screen_y + rect.top,
            right: state.strip_screen_x + rect.right,
            bottom: state.strip_screen_y + rect.bottom,
        };
        (
            tooltip_text_for(state.close_action).to_string(),
            screen_rect,
        )
    };
    let (text, screen_rect) = snapshot;
    show_tooltip_popup(hwnd, &text, screen_rect);
    LRESULT(0)
}

unsafe fn on_tab_left_click(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    // LPARAM low word = x, high word = y, both window-relative.
    let raw = lparam.0 as u32;
    let click_x = (raw & 0xFFFF) as i16 as i32;
    let click_y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    // Decide what to dispatch under the lock, then drop it before
    // calling helpers that re-acquire the registry.
    enum LClick {
        Close { ev: TabActionEvent },
        Activate { ev: TabActionEvent },
    }
    let decision: Option<LClick> = {
        let reg = registry();
        let Some(state) = reg.states.get(&(hwnd.0 as isize)) else {
            return LRESULT(0);
        };
        let mut hit: Option<LClick> = None;
        for (idx, rect) in state.close_hit_rects.iter().enumerate() {
            if click_x >= rect.left
                && click_x < rect.right
                && click_y >= rect.top
                && click_y < rect.bottom
            {
                let action = match state.close_action {
                    TabCloseAction::CloseWindow => TabAction::Close,
                    TabCloseAction::Untab => TabAction::Untab,
                };
                hit = Some(LClick::Close {
                    ev: TabActionEvent {
                        monitor: state.target_monitor,
                        workspace_idx: state.target_workspace_idx,
                        row_idx: state.target_row_idx,
                        column_idx: state.target_column_idx,
                        tab_idx: idx,
                        action,
                    },
                });
                break;
            }
        }
        if hit.is_none() {
            for (idx, rect) in state.hit_rects.iter().enumerate() {
                if click_x >= rect.left
                    && click_x < rect.right
                    && click_y >= rect.top
                    && click_y < rect.bottom
                {
                    hit = Some(LClick::Activate {
                        ev: TabActionEvent {
                            monitor: state.target_monitor,
                            workspace_idx: state.target_workspace_idx,
                            row_idx: state.target_row_idx,
                            column_idx: state.target_column_idx,
                            tab_idx: idx,
                            action: TabAction::Activate,
                        },
                    });
                    break;
                }
            }
        }
        if let Some(ref h) = hit {
            let ev = match h {
                LClick::Close { ev, .. } => *ev,
                LClick::Activate { ev } => *ev,
            };
            if let Some(tx) = &state.action_tx {
                let _ = tx.send(ev);
            }
        }
        hit
    };
    if matches!(decision, Some(LClick::Close { .. })) {
        let _ = KillTimer(Some(hwnd), TOOLTIP_DELAY_TIMER_ID);
        hide_tooltip_popup(hwnd);
    }
    LRESULT(0)
}

unsafe fn on_tab_double_click(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    // Double-click on a tab title → rename. Ignore double-clicks on
    // the close-X (single-click already closes/untabs there); ignore
    // double-clicks outside any tab hit rect.
    let raw = lparam.0 as u32;
    let click_x = (raw & 0xFFFF) as i16 as i32;
    let click_y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    let reg = registry();
    if let Some(state) = reg.states.get(&(hwnd.0 as isize)) {
        for rect in state.close_hit_rects.iter() {
            if click_x >= rect.left
                && click_x < rect.right
                && click_y >= rect.top
                && click_y < rect.bottom
            {
                return LRESULT(0);
            }
        }
        for (idx, rect) in state.hit_rects.iter().enumerate() {
            if click_x >= rect.left
                && click_x < rect.right
                && click_y >= rect.top
                && click_y < rect.bottom
            {
                if let Some(tx) = &state.action_tx {
                    let _ = tx.send(TabActionEvent {
                        monitor: state.target_monitor,
                        workspace_idx: state.target_workspace_idx,
                        row_idx: state.target_row_idx,
                        column_idx: state.target_column_idx,
                        tab_idx: idx,
                        action: TabAction::Rename,
                    });
                }
                return LRESULT(0);
            }
        }
    }
    LRESULT(0)
}

unsafe fn on_tab_middle_click(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let raw = lparam.0 as u32;
    let click_x = (raw & 0xFFFF) as i16 as i32;
    let click_y = ((raw >> 16) & 0xFFFF) as i16 as i32;
    let reg = registry();
    if let Some(state) = reg.states.get(&(hwnd.0 as isize)) {
        for (idx, rect) in state.hit_rects.iter().enumerate() {
            if click_x >= rect.left
                && click_x < rect.right
                && click_y >= rect.top
                && click_y < rect.bottom
            {
                if let Some(tx) = &state.action_tx {
                    let action = match state.close_action {
                        TabCloseAction::CloseWindow => TabAction::Close,
                        TabCloseAction::Untab => TabAction::Untab,
                    };
                    let _ = tx.send(TabActionEvent {
                        monitor: state.target_monitor,
                        workspace_idx: state.target_workspace_idx,
                        row_idx: state.target_row_idx,
                        column_idx: state.target_column_idx,
                        tab_idx: idx,
                        action,
                    });
                }
                return LRESULT(0);
            }
        }
    }
    LRESULT(0)
}

unsafe fn on_tab_context_menu(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let raw = lparam.0 as u32;
    let click_x = (raw & 0xFFFF) as i16 as i32;
    let click_y = ((raw >> 16) & 0xFFFF) as i16 as i32;

    // Resolve the target tab index + identity under one lock, drop
    // before TrackPopupMenu (which runs a nested modal loop and may
    // re-enter the WndProc for WM_TIMER).
    let (target_idx, monitor, ws_idx, row_idx, col_idx) = {
        let reg = registry();
        let Some(state) = reg.states.get(&(hwnd.0 as isize)) else {
            return LRESULT(0);
        };
        let idx = state.hit_rects.iter().enumerate().find_map(|(i, r)| {
            if click_x >= r.left && click_x < r.right && click_y >= r.top && click_y < r.bottom {
                Some(i)
            } else {
                None
            }
        });
        (
            idx,
            state.target_monitor,
            state.target_workspace_idx,
            state.target_row_idx,
            state.target_column_idx,
        )
    };
    let Some(idx) = target_idx else {
        return LRESULT(0);
    };

    // Plain `AppendMenuW` so Win11's modern Fluent compositor takes
    // over (rounded corners, themed chrome, hover animations). Icon
    // gutter gets filled below via `MIIM_BITMAP` with properly
    // rendered Segoe Fluent Icons glyphs (greyscale AA → PARGB).
    let menu = match CreatePopupMenu() {
        Ok(m) => m,
        Err(_) => return LRESULT(0),
    };
    let close_text: Vec<u16> = "Close window\0".encode_utf16().collect();
    let untab_text: Vec<u16> = "Untab this window\0".encode_utf16().collect();
    let rename_text: Vec<u16> = "Rename tab…\0".encode_utf16().collect();
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        MENU_ID_CLOSE,
        windows::core::PCWSTR(close_text.as_ptr()),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        MENU_ID_UNTAB,
        windows::core::PCWSTR(untab_text.as_ptr()),
    );
    let _ = AppendMenuW(
        menu,
        MF_SEPARATOR,
        0,
        windows::core::PCWSTR(std::ptr::null()),
    );
    let _ = AppendMenuW(
        menu,
        MF_STRING,
        MENU_ID_RENAME,
        windows::core::PCWSTR(rename_text.as_ptr()),
    );

    // Attach PARGB icon bitmaps via `MIIM_BITMAP`. Glyph codepoints
    // verified from `microsoft/terminal` (Tab.cpp::_CreateContextMenu):
    //   E711 Cancel        → Close (Terminal: closeSymbol)
    //   E8A7 OpenInNewWin  → Untab (Terminal: moveTabToNewWindowTabSymbol)
    //   E8AC Rename        → Rename (Terminal: renameTabSymbol)
    let glyph_color = if crate::is_high_contrast_enabled() {
        sys_color_bgr(windows::Win32::Graphics::Gdi::COLOR_MENUTEXT)
    } else if is_dark_mode() {
        0xE6E6E6
    } else {
        0x1C1C1C
    };
    let icon_close = create_menu_glyph_bitmap(0xE711, glyph_color);
    let icon_untab = create_menu_glyph_bitmap(0xE8A7, glyph_color);
    let icon_rename = create_menu_glyph_bitmap(0xE8AC, glyph_color);
    for (id, hbmp) in [
        (MENU_ID_CLOSE, icon_close),
        (MENU_ID_UNTAB, icon_untab),
        (MENU_ID_RENAME, icon_rename),
    ] {
        if hbmp.is_invalid() {
            continue;
        }
        let mii = MENUITEMINFOW {
            cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
            fMask: MIIM_BITMAP,
            hbmpItem: hbmp,
            ..Default::default()
        };
        let _ = SetMenuItemInfoW(menu, id as u32, false, &mii);
    }

    let mut screen_pt = POINT {
        x: click_x,
        y: click_y,
    };
    let _ = ClientToScreen(hwnd, &mut screen_pt);

    // MSDN-documented workaround: without SetForegroundWindow the
    // first click outside the menu may not dismiss it.
    crate::window_ops::record_set_foreground_window("tab_strip::context_menu_foreground", hwnd);
    let _ = SetForegroundWindow(hwnd);

    let cmd = TrackPopupMenu(
        menu,
        TPM_RETURNCMD | TPM_RIGHTBUTTON,
        screen_pt.x,
        screen_pt.y,
        None,
        hwnd,
        None,
    );
    let _ = DestroyMenu(menu);
    // Bitmaps must outlive `TrackPopupMenu`; safe to delete now.
    for hbmp in [icon_close, icon_untab, icon_rename] {
        if !hbmp.is_invalid() {
            let _ = DeleteObject(hbmp.into());
        }
    }

    let action = match cmd.0 as usize {
        MENU_ID_CLOSE => Some(TabAction::Close),
        MENU_ID_UNTAB => Some(TabAction::Untab),
        MENU_ID_RENAME => Some(TabAction::Rename),
        _ => None,
    };

    if let Some(action) = action {
        let reg = registry();
        if let Some(state) = reg.states.get(&(hwnd.0 as isize)) {
            if let Some(tx) = &state.action_tx {
                let _ = tx.send(TabActionEvent {
                    monitor,
                    workspace_idx: ws_idx,
                    row_idx,
                    column_idx: col_idx,
                    tab_idx: idx,
                    action,
                });
            }
        }
    }
    LRESULT(0)
}

/// Handle tab input and animation timers. UpdateLayeredWindow supplies the
/// layered pixels instead of a WM_PAINT handler.
unsafe extern "system" fn tab_strip_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Defensive: prevent the strip from stealing activation focus when
    // clicked. Win32 may try to activate the popup if this isn't said
    // explicitly, even with WS_EX_NOACTIVATE in some edge cases.
    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_TIMER && wparam.0 == HIGHLIGHT_ANIM_TIMER_ID {
        return on_highlight_anim_tick(hwnd);
    }
    if msg == WM_MOUSEMOVE {
        return on_strip_mouse_move(hwnd, lparam);
    }
    if msg == WM_MOUSELEAVE {
        return on_strip_mouse_leave(hwnd);
    }
    if msg == WM_TIMER && wparam.0 == TOOLTIP_DELAY_TIMER_ID {
        return on_tooltip_delay_fired(hwnd);
    }
    if msg == WM_LBUTTONDOWN {
        return on_tab_left_click(hwnd, lparam);
    }
    if msg == WM_LBUTTONDBLCLK {
        return on_tab_double_click(hwnd, lparam);
    }
    if msg == WM_MBUTTONUP {
        return on_tab_middle_click(hwnd, lparam);
    }
    if msg == WM_RBUTTONUP {
        return on_tab_context_menu(hwnd, lparam);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

// Win32 API constant for default-pitch+family font lookup. The `windows`
// crate exposes the components but not the combined OR'd value as a named
// constant in our crate's import surface, so we name it locally.
// `CreateFontW` expects u32 for `ipitchandfamily`.
pub(crate) const FONT_PIPELINE_DEFAULT_PITCH_AND_FAMILY: u32 = 0; // DEFAULT_PITCH | FF_DONTCARE

#[cfg(test)]
mod tests {
    #[test]
    fn render_reuse_requires_visible_settled_matching_pixels() {
        let mut state = super::default_tab_strip_state();
        state.tabs = vec![super::TabLabel {
            title: "Editor".into(),
            icon: Some(42),
        }];
        state.strip_w = 400;
        state.strip_h = 28;
        state.visible = true;
        assert!(!state.can_reuse_render(), "unpainted content must render");
        state.rendered_content = Some(state.content());
        assert!(state.can_reuse_render());
        state.strip_screen_x = 500;
        state.strip_screen_y = 300;
        assert!(
            state.can_reuse_render(),
            "position alone does not change pixels"
        );
        let changes: &[fn(&mut super::TabStripState)] = &[
            |s| s.tabs[0].title.push('!'),
            |s| s.tabs[0].icon = Some(43),
            |s| {
                s.tabs.push(super::TabLabel {
                    title: "Other".into(),
                    icon: None,
                })
            },
            |s| s.active_idx = 1,
            |s| s.strip_w += 1,
            |s| s.strip_h += 1,
            |s| s.colors.bg += 1,
            |s| s.colors.active_bg += 1,
            |s| s.colors.active_text -= 1,
            |s| s.colors.inactive_text += 1,
            |s| s.colors.opacity -= 1,
            |s| s.close_min_tab_w_px += 1,
            |s| s.title_min_tab_w_px += 1,
            |s| s.close_action = super::TabCloseAction::Untab,
            |s| s.hovered_tab_idx = Some(0),
            |s| s.hovered_close_idx = Some(0),
            |s| s.visible = false,
            |s| {
                s.transition = Some(super::HighlightTransition {
                    from_idx: 0,
                    to_idx: 0,
                    started_at: std::time::Instant::now(),
                })
            },
        ];
        for (index, change) in changes.iter().enumerate() {
            let mut changed = super::default_tab_strip_state();
            changed.tabs = state.tabs.clone();
            changed.strip_w = state.strip_w;
            changed.strip_h = state.strip_h;
            changed.visible = true;
            changed.rendered_content = Some(changed.content());
            change(&mut changed);
            assert!(
                !changed.can_reuse_render(),
                "change {index} must invalidate pixels"
            );
        }
    }

    use super::*;
    use crate::border::tests::{native_origin, native_visible, with_paused_owner};
    use leopardwm_core_layout::Rect;

    const BLUE_COLORREF: u32 = 0x00FF0000;

    fn fixture_window(style: WINDOW_STYLE, parent: Option<HWND>) -> HWND {
        unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                None,
                style,
                0,
                0,
                80,
                30,
                parent,
                None,
                None,
                None,
            )
            .unwrap()
        }
    }

    struct HiddenParent(HWND);

    impl HiddenParent {
        fn new() -> Self {
            Self(fixture_window(WS_POPUP, None))
        }
    }

    impl Drop for HiddenParent {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0).unwrap() };
        }
    }

    struct StripFixture(std::mem::ManuallyDrop<TabStripOverlay>);

    impl StripFixture {
        fn new(parent: &HiddenParent) -> Self {
            let hwnd = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
            registry()
                .states
                .insert(hwnd.0 as isize, default_tab_strip_state());
            Self(fixture_strip(hwnd))
        }
    }

    fn fixture_strip(hwnd: HWND) -> std::mem::ManuallyDrop<TabStripOverlay> {
        std::mem::ManuallyDrop::new(TabStripOverlay {
            hwnd,
            last_move: Cell::new(None),
            thread_id: 0,
            _thread: None,
        })
    }

    impl Drop for StripFixture {
        fn drop(&mut self) {
            registry().states.remove(&(self.0.hwnd.0 as isize));
            unsafe { DestroyWindow(self.0.hwnd).unwrap() };
        }
    }

    #[test]
    fn strip_hide_retries_native_visibility_but_skips_an_already_hidden_strip() {
        let parent = HiddenParent::new();
        let fixture = StripFixture::new(&parent);
        let strip = &fixture.0;
        let native_visible = || unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(strip.hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = DispatchMessageW(&msg);
            }
            GetWindowLongW(strip.hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0
        };
        assert!(native_visible());

        let _ops = crate::window_ops::isolate_current_thread();
        strip.hide();
        assert!(!native_visible());
        strip.hide();
        assert!(!native_visible());
        assert_eq!(crate::window_ops::snapshot().self_ops.show_hide, 1);
    }

    fn fixture_tabs() -> Vec<TabLabel> {
        vec![TabLabel {
            title: "Editor".into(),
            icon: None,
        }]
    }

    fn show_fixture_strip(strip: &TabStripOverlay, target: u64, (x, y): (i32, i32)) {
        strip.show_overlay_rect(
            Rect::new(x, y, 80, 30),
            fixture_tabs(),
            0,
            TabStripColors::default(),
            0,
            0,
            0,
            0,
            1.0,
            TabCloseAction::CloseWindow,
            target,
        );
    }

    fn seed_fixture_render(hwnd: HWND) {
        // Seed matching pixels: the non-layered fixture tests the native move path only.
        let mut reg = registry();
        let state = reg.states.get_mut(&(hwnd.0 as isize)).unwrap();
        state.tabs = fixture_tabs();
        state.strip_w = 80;
        state.strip_h = 30;
        state.visible = true;
        state.close_min_tab_w_px = CLOSE_BTN_MIN_TAB_W_LOGICAL;
        state.title_min_tab_w_px = TITLE_VISIBLE_MIN_TAB_W_LOGICAL;
        state.rendered_content = Some(state.content());
    }

    fn pump_strip_messages(hwnd: HWND) {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                let _ = DispatchMessageW(&msg);
            }
        }
    }

    fn native_visible_pumped(hwnd: HWND) -> bool {
        pump_strip_messages(hwnd);
        native_visible(hwnd)
    }

    fn strip_visible_state(hwnd: HWND) -> bool {
        registry()
            .states
            .get(&(hwnd.0 as isize))
            .is_some_and(|s| s.visible)
    }

    fn set_z_order(hwnd: HWND, insert_after: HWND) {
        unsafe {
            SetWindowPos(
                hwnd,
                Some(insert_after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        }
    }

    fn is_above(upper: HWND, lower: HWND) -> bool {
        let mut cursor = lower;
        for _ in 0..512 {
            let Some(prev) = crate::border::window_above(cursor) else {
                return false;
            };
            if prev == upper {
                return true;
            }
            cursor = prev;
        }
        false
    }

    fn swp_count() -> u64 {
        crate::window_ops::snapshot()
            .sites
            .iter()
            .filter(|site| site.api == "SetWindowPos")
            .map(|site| site.counters.total_all_xproc())
            .sum()
    }

    struct TopLevelFixture(HWND);

    impl TopLevelFixture {
        fn new_visible() -> Self {
            Self(unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    windows::core::w!("STATIC"),
                    None,
                    WS_POPUP | WS_VISIBLE,
                    -20000,
                    -20000,
                    80,
                    30,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            })
        }
    }

    impl Drop for TopLevelFixture {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    struct TopLevelStripFixture {
        _window: TopLevelFixture,
        strip: std::mem::ManuallyDrop<TabStripOverlay>,
    }

    impl TopLevelStripFixture {
        fn new() -> Self {
            let window = TopLevelFixture::new_visible();
            let hwnd = window.0;
            registry()
                .states
                .insert(hwnd.0 as isize, default_tab_strip_state());
            Self {
                _window: window,
                strip: fixture_strip(hwnd),
            }
        }
    }

    impl Drop for TopLevelStripFixture {
        fn drop(&mut self) {
            registry().states.remove(&(self.strip.hwnd.0 as isize));
        }
    }

    #[test]
    fn strip_return_move_wins_over_queued_move_away() {
        const A: (i32, i32) = (20, 30);
        with_paused_owner(
            || {
                let parent = HiddenParent::new();
                let fixture = StripFixture::new(&parent);
                let target = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
                let hwnd = fixture.0.hwnd;
                seed_fixture_render(hwnd);
                show_fixture_strip(&fixture.0, target.0 as u64, A);
                assert_eq!(native_origin(hwnd), A);
                (
                    (fixture, target, parent),
                    (hwnd.0 as usize, target.0 as u64),
                )
            },
            |(id, target)| {
                let strip = fixture_strip(HWND(id as *mut c_void));
                show_fixture_strip(&strip, target, A);
                show_fixture_strip(&strip, target, (70, 90));
                assert_eq!(native_origin(strip.hwnd), A, "owner must still be paused");
                show_fixture_strip(&strip, target, A);
            },
            |(fixture, _target, _parent)| assert_eq!(native_origin(fixture.0.hwnd), A),
        );
    }

    #[test]
    fn strip_hide_wins_over_queued_show() {
        with_paused_owner(
            || {
                let parent = HiddenParent::new();
                let fixture = StripFixture::new(&parent);
                let target = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
                let hwnd = fixture.0.hwnd;
                unsafe {
                    crate::window_ops::record_show_window("tab_strip_test::hide", hwnd);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
                assert!(!native_visible(hwnd));
                (
                    (fixture, target, parent),
                    (hwnd.0 as usize, target.0 as u64),
                )
            },
            |(id, target)| {
                let strip = fixture_strip(HWND(id as *mut c_void));
                show_fixture_strip(&strip, target, (20, 30));
                assert!(!native_visible(strip.hwnd), "show must still be queued");
                strip.hide();
            },
            |(fixture, _target, _parent)| assert!(!native_visible(fixture.0.hwnd)),
        );
    }

    #[test]
    fn settled_strip_repairs_native_displacement_and_z_order_only_when_needed() {
        let parent = HiddenParent::new();
        let fixture = StripFixture::new(&parent);
        let front = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let target = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let strip = &fixture.0;
        let hwnd = strip.hwnd;
        seed_fixture_render(hwnd);
        let show = || show_fixture_strip(strip, target.0 as u64, (20, 30));
        let origin = || native_origin(hwnd);
        set_z_order(target, HWND_TOP);
        set_z_order(front, HWND_TOP);
        show();
        assert_eq!(origin(), (20, 30));

        let move_flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE;
        crate::window_ops::record_set_window_pos("test::displace_strip", hwnd, move_flags);
        unsafe { SetWindowPos(hwnd, None, 70, 90, 0, 0, move_flags).unwrap() };
        assert_eq!(origin(), (70, 90));
        {
            let _ops = crate::window_ops::isolate_current_thread();
            show();
            assert_eq!(origin(), (20, 30));
            assert_eq!(crate::window_ops::snapshot().self_ops.move_resize, 1);
        }

        let raise_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        crate::window_ops::record_set_window_pos("test::raise_target", target, raise_flags);
        unsafe { SetWindowPos(target, Some(front), 0, 0, 0, 0, raise_flags).unwrap() };
        assert_eq!(unsafe { GetWindow(hwnd, GW_HWNDPREV) }.unwrap(), target);

        let _ops = crate::window_ops::isolate_current_thread();
        show();
        assert_eq!(unsafe { GetWindow(target, GW_HWNDPREV) }.ok(), Some(hwnd));
        assert_eq!(unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok(), Some(front));
        assert_eq!(origin(), (20, 30));
        let repaired = crate::window_ops::snapshot().self_ops;
        assert_eq!(repaired.move_resize, 0);
        assert_eq!(repaired.z_order, 1);

        show();
        assert_eq!(crate::window_ops::snapshot().self_ops, repaired);
    }

    #[test]
    fn drag_raise_restacks_above_target_below_front_and_skips_when_settled() {
        let parent = HiddenParent::new();
        let fixture = StripFixture::new(&parent);
        let front = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let target = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let bg = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let strip = &fixture.0;
        {
            let mut reg = registry();
            let state = reg.states.get_mut(&(strip.hwnd.0 as isize)).unwrap();
            state.visible = true;
            state.target_hwnd = target.0 as u64;
        }
        set_z_order(bg, HWND_TOP);
        set_z_order(target, HWND_TOP);
        set_z_order(front, HWND_TOP);
        set_z_order(strip.hwnd, HWND_BOTTOM);
        assert!(is_above(front, target));
        assert!(is_above(target, bg));
        assert!(is_above(bg, strip.hwnd));

        let _ops = crate::window_ops::isolate_current_thread();
        strip.raise();
        assert_eq!(crate::border::window_above(target), Some(strip.hwnd));
        assert_eq!(crate::border::window_above(strip.hwnd), Some(front));
        assert!(is_above(strip.hwnd, bg));
        assert_eq!(crate::window_ops::snapshot().self_ops.z_order, 1);

        strip.raise();
        assert_eq!(crate::window_ops::snapshot().self_ops.z_order, 1);
    }

    #[test]
    fn front_window_stays_above_strip_across_refresh_reposition_raise_and_paint() {
        let parent = HiddenParent::new();
        let fixture = StripFixture::new(&parent);
        let front = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let target = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let bg = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let strip = &fixture.0;
        let hwnd = strip.hwnd;

        let reset_stack = || {
            set_z_order(bg, HWND_TOP);
            set_z_order(target, HWND_TOP);
            set_z_order(front, HWND_TOP);
            set_z_order(hwnd, HWND_BOTTOM);
            assert!(is_above(front, target) && is_above(target, bg) && is_above(bg, hwnd));
        };
        let assert_stacked = |label: &str| {
            assert_eq!(
                crate::border::window_above(target),
                Some(hwnd),
                "{label}: strip must sit directly above target"
            );
            assert_eq!(
                crate::border::window_above(hwnd),
                Some(front),
                "{label}: front window must stay above strip"
            );
            assert!(
                is_above(hwnd, bg),
                "{label}: strip must stay above background window"
            );
        };

        // show_overlay_rect (reuse path, no move)
        seed_fixture_render(hwnd);
        reset_stack();
        show_fixture_strip(strip, target.0 as u64, native_origin(hwnd));
        assert_stacked("show_overlay_rect reuse");

        // show_overlay_rect -> reposition (move + stack)
        reset_stack();
        show_fixture_strip(strip, target.0 as u64, (45, 55));
        assert_eq!(native_origin(hwnd), (45, 55));
        assert_stacked("reposition");

        // raise
        reset_stack();
        strip.raise();
        assert_stacked("raise");

        // render_strip_now (paint path)
        reset_stack();
        render_strip_now(hwnd, 45, 55, 80, 30);
        assert_stacked("render_strip_now");
    }

    #[test]
    fn post_paint_stacking_uses_current_target_after_replacement() {
        let parent = HiddenParent::new();
        let fixture = StripFixture::new(&parent);
        let target_a = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let front_a = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let target_b = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let front_b = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let strip = &fixture.0;
        let hwnd = strip.hwnd;

        let setup_for_paint = |hide_a: bool| {
            unsafe {
                let _ = ShowWindow(target_a, SW_SHOWNA);
                let _ = ShowWindow(target_b, SW_SHOWNA);
            }
            pump_strip_messages(target_a);
            pump_strip_messages(target_b);
            set_z_order(target_a, HWND_TOP);
            set_z_order(front_a, HWND_TOP);
            set_z_order(target_b, HWND_TOP);
            set_z_order(front_b, HWND_TOP);
            set_z_order(hwnd, HWND_BOTTOM);
            show_fixture_strip(strip, target_a.0 as u64, (20, 30));
            assert!(strip_visible_state(hwnd));
            assert!(native_visible_pumped(hwnd));
            set_z_order(hwnd, HWND_BOTTOM);

            BEFORE_POST_PAINT_STACK.with(|cell| {
                *cell.borrow_mut() = Some(Box::new(move || {
                    if hide_a {
                        unsafe {
                            let _ = ShowWindow(target_a, SW_HIDE);
                        }
                        pump_strip_messages(target_a);
                    }
                    let mut reg = registry();
                    let state = reg.states.get_mut(&(hwnd.0 as isize)).unwrap();
                    state.visible = true;
                    state.target_hwnd = target_b.0 as u64;
                }));
            });
            render_strip_now(hwnd, 20, 30, 80, 30);
            assert!(
                BEFORE_POST_PAINT_STACK.with(|cell| cell.borrow().is_none()),
                "post-paint hook must have executed"
            );
        };

        // Case (a): target A hidden while target B is live — B must stay visible and stacked.
        setup_for_paint(true);
        assert!(
            strip_visible_state(hwnd),
            "stale hidden target A must not clear visible for live target B"
        );
        assert!(
            native_visible_pumped(hwnd),
            "stale hidden target A must not hide live target B"
        );
        assert_eq!(
            crate::border::window_above(target_b),
            Some(hwnd),
            "strip must stack directly above live target B"
        );
        assert_eq!(crate::border::window_above(hwnd), Some(front_b));

        // Case (b): target A still live while target B is live — must stack above B, not A.
        setup_for_paint(false);
        assert!(strip_visible_state(hwnd));
        assert!(native_visible_pumped(hwnd));
        assert_eq!(
            crate::border::window_above(target_b),
            Some(hwnd),
            "strip must stack directly above replacement target B, not A"
        );
        assert_eq!(crate::border::window_above(hwnd), Some(front_b));
        assert_ne!(crate::border::window_above(target_a), Some(hwnd));

        // Direct guard check: conditional hide refuses to hide after target switches to B.
        let _ops = crate::window_ops::isolate_current_thread();
        hide_strip_hwnd_if_target(hwnd, target_a.0 as u64);
        assert_eq!(crate::window_ops::snapshot().self_ops.show_hide, 0);
        assert!(strip_visible_state(hwnd));
        assert!(native_visible_pumped(hwnd));
    }

    #[test]
    fn strip_and_border_converge_and_settle_with_zero_swp_calls() {
        let parent = HiddenParent::new();
        let fixture = StripFixture::new(&parent);
        let front = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let border = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let _registered = crate::border::tests::RegisteredBorderOverlay::new(border);
        let target = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let strip = &fixture.0;
        let strip_hwnd = strip.hwnd;

        seed_fixture_render(strip_hwnd);
        show_fixture_strip(strip, target.0 as u64, native_origin(strip_hwnd));
        let stack_border = || {
            crate::border::stack_overlay_above_target(
                border,
                target,
                |_| false,
                "border::demote_topmost",
                "border::stack_z_order",
            );
        };
        let assert_converged_and_settled = |label: &str| {
            assert_eq!(
                crate::border::window_above(target),
                Some(border),
                "{label}: border must sit directly above target"
            );
            assert_eq!(
                crate::border::window_above(border),
                Some(strip_hwnd),
                "{label}: strip must sit directly above border"
            );
            assert_eq!(
                crate::border::window_above(strip_hwnd),
                Some(front),
                "{label}: front must stay above strip"
            );
            let _ops = crate::window_ops::isolate_current_thread();
            show_fixture_strip(strip, target.0 as u64, native_origin(strip_hwnd));
            strip.raise();
            stack_border();
            assert_eq!(
                swp_count(),
                0,
                "{label}: settled pair must issue 0 SWP calls"
            );
        };

        // Initial order: front -> strip -> border -> target
        set_z_order(target, HWND_TOP);
        set_z_order(border, HWND_TOP);
        set_z_order(strip_hwnd, HWND_TOP);
        set_z_order(front, HWND_TOP);
        assert_converged_and_settled("strip above border");

        // Initial order: front -> border -> strip -> target
        set_z_order(target, HWND_TOP);
        set_z_order(strip_hwnd, HWND_TOP);
        set_z_order(border, HWND_TOP);
        set_z_order(front, HWND_TOP);
        strip.raise();
        stack_border();
        assert_converged_and_settled("border above strip");

        // Hidden border remaining above target in the same band
        unsafe {
            let _ = ShowWindow(border, SW_HIDE);
        }
        assert!(!native_visible(border));
        let _ops = crate::window_ops::isolate_current_thread();
        show_fixture_strip(strip, target.0 as u64, native_origin(strip_hwnd));
        strip.raise();
        assert_eq!(crate::border::window_above(target), Some(border));
        assert_eq!(crate::border::window_above(border), Some(strip_hwnd));
        assert_eq!(
            swp_count(),
            0,
            "hidden border must still settle with 0 SWP calls"
        );
    }

    static TOP_LEVEL_ZORDER_TEST: Mutex<()> = Mutex::new(());

    #[test]
    fn strip_promotes_for_topmost_target_and_demotes_below_topmost_shell() {
        let _guard = TOP_LEVEL_ZORDER_TEST
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let strip_fixture = TopLevelStripFixture::new();
        let strip = &strip_fixture.strip;
        let topmost_target = TopLevelFixture::new_visible();
        let topmost_shell = TopLevelFixture::new_visible();
        let ordinary_target = TopLevelFixture::new_visible();

        set_z_order(topmost_target.0, HWND_TOPMOST);
        set_z_order(topmost_shell.0, HWND_TOPMOST);
        assert!(crate::border::window_is_topmost(topmost_target.0));
        assert!(crate::border::window_is_topmost(topmost_shell.0));
        assert!(!crate::border::window_is_topmost(ordinary_target.0));
        assert!(!crate::border::window_is_topmost(strip.hwnd));

        seed_fixture_render(strip.hwnd);
        show_fixture_strip(strip, topmost_target.0 .0 as u64, (-20000, -20000));
        assert!(
            crate::border::window_is_topmost(strip.hwnd),
            "topmost target must promote strip to topmost"
        );
        assert!(is_above(strip.hwnd, topmost_target.0));
        assert!(is_above(topmost_shell.0, strip.hwnd));

        let _ops = crate::window_ops::isolate_current_thread();
        show_fixture_strip(strip, ordinary_target.0 .0 as u64, (-20000, -20000));
        assert!(
            !crate::border::window_is_topmost(strip.hwnd),
            "switching to ordinary target must demote strip"
        );
        assert!(
            is_above(topmost_shell.0, strip.hwnd),
            "demoted strip must stay below topmost shell"
        );
        assert!(is_above(strip.hwnd, ordinary_target.0));
        assert!(crate::window_ops::snapshot()
            .sites
            .iter()
            .any(|site| site.site == "tab_strip::demote_topmost"
                && site.counters.total_all_xproc() >= 1));
    }

    fn is_own_cic_loader(hwnd: HWND) -> bool {
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid != std::process::id() {
            return false;
        }
        let mut buf = [0u16; 64];
        let len = unsafe { GetClassNameW(hwnd, &mut buf) };
        len > 0 && String::from_utf16_lossy(&buf[..len as usize]) == "CicLoaderWndClass"
    }

    fn wait_for_own_cic_loader_below(top_normal: HWND) {
        // Windows CTF lazily creates a hidden same-process CicLoaderWndClass window at the top
        // of the normal band on first top-level window creation, then moves it to the bottom.
        // Wait briefly during setup so it cannot interpose or trigger a GW_HWNDPREV/SetWindowPos
        // race while stacking the test fixtures.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
        while std::time::Instant::now() < deadline {
            let mut above = false;
            let mut cur = top_normal;
            for _ in 0..512 {
                let Some(prev) = crate::border::window_above(cur) else {
                    break;
                };
                if is_own_cic_loader(prev) {
                    above = true;
                    break;
                }
                cur = prev;
            }
            if !above {
                let mut cur = top_normal;
                for _ in 0..512 {
                    let Ok(next) = (unsafe { GetWindow(cur, GW_HWNDNEXT) }) else {
                        break;
                    };
                    if next.is_invalid() {
                        break;
                    }
                    if is_own_cic_loader(next) {
                        return;
                    }
                    cur = next;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateDesktopW(
            name: *const u16,
            device: *const u16,
            mode: *const c_void,
            flags: u32,
            access: u32,
            attributes: *const c_void,
        ) -> *mut c_void;
        fn GetThreadDesktop(thread: u32) -> *mut c_void;
        fn SetThreadDesktop(desktop: *mut c_void) -> i32;
        fn CloseDesktop(desktop: *mut c_void) -> i32;
    }

    #[test]
    fn strip_and_border_stack_above_top_of_normal_band_target_below_topmost_shell() {
        const DESKTOP_ACCESS: u32 = 0x1000_0000;
        static NEXT_DESKTOP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

        struct DesktopGuard {
            original: *mut c_void,
            desktop: *mut c_void,
        }

        impl Drop for DesktopGuard {
            fn drop(&mut self) {
                // Msctf's CicLoaderWndClass thread may momentarily still hold a handle to the
                // private desktop, so teardown is best-effort rather than asserting CloseDesktop.
                unsafe {
                    let _ = SetThreadDesktop(self.original);
                    let _ = CloseDesktop(self.desktop);
                }
            }
        }

        let _guard = TOP_LEVEL_ZORDER_TEST
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let desktop_name = format!(
            "LeopardWM-tab-strip-zorder-{}-{}",
            std::process::id(),
            NEXT_DESKTOP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let name: Vec<u16> = desktop_name.encode_utf16().chain(Some(0)).collect();

        std::thread::spawn(move || {
            let original = unsafe {
                GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId())
            };
            let desktop = unsafe {
                CreateDesktopW(
                    name.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    DESKTOP_ACCESS,
                    std::ptr::null(),
                )
            };
            assert!(!desktop.is_null(), "CreateDesktopW failed");
            if unsafe { SetThreadDesktop(desktop) } == 0 {
                let err = unsafe { windows::Win32::Foundation::GetLastError() };
                unsafe {
                    let _ = CloseDesktop(desktop);
                }
                panic!("SetThreadDesktop failed: {err:?}");
            }
            let _desktop = DesktopGuard { original, desktop };

            // Destroy every fixture window on this thread before leaving/closing the desktop.
            {
                let strip_fixture = TopLevelStripFixture::new();
                let strip = &strip_fixture.strip;
                let border = TopLevelFixture::new_visible();
                let _registered = crate::border::tests::RegisteredBorderOverlay::new(border.0);
                let topmost_shell = TopLevelFixture::new_visible();
                let target = TopLevelFixture::new_visible();
                let background = TopLevelFixture::new_visible();

                set_z_order(background.0, HWND_TOP);
                set_z_order(target.0, HWND_TOPMOST);
                set_z_order(target.0, HWND_NOTOPMOST);
                wait_for_own_cic_loader_below(target.0);
                set_z_order(topmost_shell.0, HWND_TOPMOST);
                set_z_order(border.0, HWND_BOTTOM);
                set_z_order(strip.hwnd, HWND_BOTTOM);
                assert!(crate::border::window_is_topmost(topmost_shell.0));
                assert!(!crate::border::window_is_topmost(target.0));
                assert!(!crate::border::window_is_topmost(border.0));
                assert!(!crate::border::window_is_topmost(strip.hwnd));
                assert!(is_above(topmost_shell.0, target.0));
                assert!(is_above(target.0, background.0));
                assert!(is_above(background.0, border.0));
                assert!(is_above(background.0, strip.hwnd));

                let stack_border = || {
                    crate::border::stack_overlay_above_target(
                        border.0,
                        target.0,
                        |_| false,
                        "border::demote_topmost",
                        "border::stack_z_order",
                    );
                };

                seed_fixture_render(strip.hwnd);
                let _ops = crate::window_ops::isolate_current_thread();
                stack_border();
                show_fixture_strip(strip, target.0 .0 as u64, (-20000, -20000));
                assert!(is_above(topmost_shell.0, strip.hwnd));
                assert!(is_above(strip.hwnd, border.0));
                assert!(is_above(border.0, target.0));
                assert!(is_above(target.0, background.0));
                assert!(!crate::border::window_is_topmost(border.0));
                assert!(!crate::border::window_is_topmost(strip.hwnd));

                let before_settled = swp_count();
                show_fixture_strip(strip, target.0 .0 as u64, (-20000, -20000));
                strip.raise();
                stack_border();
                assert_eq!(
                    swp_count(),
                    before_settled,
                    "settled top-of-normal-band pair must issue 0 SWP calls"
                );
            }
        })
        .join()
        .unwrap();
    }

    #[test]
    fn strip_hides_without_raising_for_invalid_hidden_or_minimized_target() {
        let parent = HiddenParent::new();
        let fixture = StripFixture::new(&parent);
        let target_a = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let target_b = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let front_b = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
        let min_target = TopLevelFixture::new_visible();
        unsafe {
            let _ = ShowWindow(min_target.0, SW_MINIMIZE);
            assert!(IsIconic(min_target.0).as_bool());
        }
        let strip = &fixture.0;
        let hwnd = strip.hwnd;

        let arm = || {
            unsafe {
                let _ = ShowWindow(target_a, SW_SHOWNA);
            }
            pump_strip_messages(target_a);
            show_fixture_strip(strip, target_a.0 as u64, (20, 30));
            assert!(strip_visible_state(hwnd));
            assert!(native_visible_pumped(hwnd));
        };

        let check_bad_target = |label: &str, bad: u64, hide_target_a: bool| {
            // show_overlay_rect
            arm();
            if hide_target_a {
                unsafe {
                    let _ = ShowWindow(target_a, SW_HIDE);
                }
                pump_strip_messages(target_a);
            }
            {
                let _ops = crate::window_ops::isolate_current_thread();
                show_fixture_strip(strip, bad, (20, 30));
                assert_eq!(swp_count(), 0, "{label} show_overlay_rect must not raise");
            }
            assert!(!strip_visible_state(hwnd), "{label} show_overlay_rect");
            assert!(!native_visible_pumped(hwnd), "{label} show_overlay_rect");

            // raise
            arm();
            registry()
                .states
                .get_mut(&(hwnd.0 as isize))
                .unwrap()
                .target_hwnd = bad;
            if hide_target_a {
                unsafe {
                    let _ = ShowWindow(target_a, SW_HIDE);
                }
                pump_strip_messages(target_a);
            }
            {
                let _ops = crate::window_ops::isolate_current_thread();
                strip.raise();
                assert_eq!(swp_count(), 0, "{label} raise must not raise");
            }
            assert!(!strip_visible_state(hwnd), "{label} raise");
            assert!(!native_visible_pumped(hwnd), "{label} raise");

            // render_strip_now (paint)
            arm();
            registry()
                .states
                .get_mut(&(hwnd.0 as isize))
                .unwrap()
                .target_hwnd = bad;
            if hide_target_a {
                unsafe {
                    let _ = ShowWindow(target_a, SW_HIDE);
                }
                pump_strip_messages(target_a);
            }
            {
                let _ops = crate::window_ops::isolate_current_thread();
                render_strip_now(hwnd, 20, 30, 80, 30);
                assert_eq!(swp_count(), 0, "{label} paint must not raise");
            }
            assert!(!strip_visible_state(hwnd), "{label} paint");
            assert!(!native_visible_pumped(hwnd), "{label} paint");
        };

        check_bad_target("invalid(0)", 0, false);
        check_bad_target("hidden", target_a.0 as u64, true);
        check_bad_target("minimized", min_target.0 .0 as u64, false);

        // Switching to a live visible target shows and stacks above it below front_b.
        set_z_order(target_b, HWND_TOP);
        set_z_order(front_b, HWND_TOP);
        set_z_order(hwnd, HWND_BOTTOM);
        show_fixture_strip(strip, target_b.0 as u64, (20, 30));
        assert!(strip_visible_state(hwnd));
        assert!(native_visible_pumped(hwnd));
        assert_eq!(crate::border::window_above(target_b), Some(hwnd));
        assert_eq!(crate::border::window_above(hwnd), Some(front_b));
    }

    #[test]
    fn hung_target_owner_does_not_block_show_reposition_or_raise() {
        with_paused_owner(
            || {
                let parent = HiddenParent::new();
                let fixture = StripFixture::new(&parent);
                let front = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
                let target = fixture_window(WS_CHILD | WS_VISIBLE, Some(parent.0));
                let hwnd = fixture.0.hwnd;
                set_z_order(target, HWND_TOP);
                set_z_order(front, HWND_TOP);
                set_z_order(hwnd, HWND_BOTTOM);
                seed_fixture_render(hwnd);
                (
                    (fixture, front, target, parent),
                    (hwnd.0 as usize, target.0 as u64, front.0 as usize),
                )
            },
            |(strip_id, target, front_id)| {
                let strip = fixture_strip(HWND(strip_id as *mut c_void));
                let target_hwnd = HWND(target as *mut c_void);
                let front = HWND(front_id as *mut c_void);

                // Reuse / reposition path
                show_fixture_strip(&strip, target, (35, 45));
                // Raise path
                strip.raise();
                // Non-reuse paint path
                registry()
                    .states
                    .get_mut(&(strip.hwnd.0 as isize))
                    .unwrap()
                    .rendered_content = None;
                show_fixture_strip(&strip, target, (35, 45));

                assert_eq!(
                    crate::border::window_above(target_hwnd),
                    Some(front),
                    "owner must still be paused while all calls return"
                );
            },
            |(fixture, front, target, _parent)| {
                assert_eq!(crate::border::window_above(*target), Some(fixture.0.hwnd));
                assert_eq!(crate::border::window_above(fixture.0.hwnd), Some(*front));
            },
        );
    }

    #[test]
    fn hide_tooltip_cancels_fade_and_writes_only_when_visible() {
        struct Strip(HWND);
        impl Drop for Strip {
            fn drop(&mut self) {
                let mut reg = registry();
                let popup = reg
                    .states
                    .remove(&(self.0 .0 as isize))
                    .map_or(0, |state| state.tooltip_hwnd_raw);
                reg.tooltip_owners.remove(&popup);
                drop(reg);
                unsafe {
                    if popup != 0 {
                        let _ = DestroyWindow(HWND(popup as *mut c_void));
                    }
                    let _ = DestroyWindow(self.0);
                }
            }
        }

        unsafe {
            let strip = Strip(
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    windows::core::w!("STATIC"),
                    None,
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            );
            let key = strip.0 .0 as isize;
            registry().states.insert(key, default_tab_strip_state());
            create_tooltip_popup(strip.0);
            let popup = HWND(registry().states[&key].tooltip_hwnd_raw as *mut c_void);
            assert!(!popup.is_invalid());
            assert!(!IsWindowVisible(popup).as_bool());

            let _filter = crate::window_ops::isolate_current_thread();
            hide_tooltip_popup(strip.0);
            assert!(!IsWindowVisible(popup).as_bool());
            // The fade starts at zero alpha and no fade ticks are pumped on this thread.
            let anchor = RECT {
                left: 0,
                top: 0,
                right: 10,
                bottom: 10,
            };
            show_tooltip_popup(strip.0, "Close", anchor);
            assert!(IsWindowVisible(popup).as_bool());
            {
                let reg = registry();
                assert!(reg.states[&key].tooltip_fade_start.is_some());
                assert_eq!(reg.states[&key].tooltip_anchor_rect, Some(anchor));
            }
            KillTimer(Some(popup), TOOLTIP_FADE_TIMER_ID).expect("show must start the fade timer");
            assert_ne!(
                SetTimer(
                    Some(popup),
                    TOOLTIP_FADE_TIMER_ID,
                    TOOLTIP_FADE_INTERVAL_MS,
                    None
                ),
                0,
                "the fade timer must be armed before hide"
            );
            hide_tooltip_popup(strip.0);
            assert!(!IsWindowVisible(popup).as_bool());
            {
                let reg = registry();
                assert!(reg.states[&key].tooltip_fade_start.is_none());
                assert!(reg.states[&key].tooltip_anchor_rect.is_none());
            }
            assert!(
                KillTimer(Some(popup), TOOLTIP_FADE_TIMER_ID).is_err(),
                "hide must cancel the fade timer"
            );
            hide_tooltip_popup(strip.0);
            assert!(!IsWindowVisible(popup).as_bool());
            let snapshot = crate::window_ops::snapshot();
            assert_eq!(
                snapshot
                    .sites
                    .iter()
                    .filter(|site| site.site == "tab_strip::tooltip_hide")
                    .map(|site| site.counters.total_all_xproc())
                    .sum::<u64>(),
                1,
                "only the visible tooltip should require ShowWindow"
            );
        }
    }

    #[test]
    fn rounded_fill_preserves_colorref_channels() {
        let mut pixels = [0u8; 4 * 4 * 4];
        aa_fill_rounded(&mut pixels, 4, 4, 0, 0, 4, 4, 1, BLUE_COLORREF);
        assert_eq!(&pixels[20..24], &[255, 0, 0, 255]);
        for pixel in pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|pixel| pixel[3] > 0)
        {
            assert_eq!(&pixel[..3], &[255, 0, 0]);
        }
    }

    #[test]
    fn line_stroke_preserves_colorref_channels() {
        let mut pixels = [0u8; 4 * 4 * 4];
        aa_fill_line_stroke(&mut pixels, 4, 4, 0.5, 1.5, 3.5, 1.5, 0.75, BLUE_COLORREF);
        assert_eq!(&pixels[20..24], &[255, 0, 0, 255]);
    }

    #[test]
    fn glyph_bitmap_preserves_colorref_channels() {
        use windows::Win32::Graphics::Gdi::{GetObjectW, BITMAP};

        let pixels = unsafe {
            let bitmap = create_glyph_bitmap_at_size(0xE73E, BLUE_COLORREF, 16);
            assert!(!bitmap.is_invalid());
            let mut info = BITMAP::default();
            let got = GetObjectW(
                bitmap.into(),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut info as *mut _ as *mut c_void),
            );
            if got == 0 || info.bmBits.is_null() {
                let _ = DeleteObject(bitmap.into());
                panic!("glyph bitmap must expose its DIB pixels");
            }
            let pixels = std::slice::from_raw_parts(
                info.bmBits as *const u8,
                (info.bmWidthBytes * info.bmHeight) as usize,
            )
            .to_vec();
            let _ = DeleteObject(bitmap.into());
            pixels
        };
        assert!(pixels.as_chunks::<4>().0.iter().any(|pixel| pixel[3] > 0));
        for pixel in pixels.as_chunks::<4>().0.iter() {
            assert_eq!(pixel, &[pixel[3], 0, 0, pixel[3]]);
        }
    }
}
