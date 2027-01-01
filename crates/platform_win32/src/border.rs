//! Active window border frame overlay.
//!
//! Renders a colored frame around the focused window using a layered window
//! with per-pixel alpha for anti-aliased rounded corners. Uses a signed
//! distance field to produce smooth edges without GDI+ or Direct2D.

use std::cell::Cell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::{mpsc, LazyLock, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::StationsAndDesktops::{GetThreadDesktop, SetThreadDesktop, HDESK};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::Win32Error;

/// Position of the border relative to the window frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorderPosition {
    Outside,
    Inside,
}

/// Default corner radius (pixels) when the caller doesn't pass a per-window
/// radius. Matches Windows 11's `DWMWCP_ROUND` default.
pub const DEFAULT_CORNER_RADIUS: f32 = 8.0;

/// Signed distance field for a rounded rectangle.
///
/// Returns negative values inside, positive outside, zero on the boundary.
pub(crate) fn rounded_rect_sdf(
    px: f32,
    py: f32,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    radius: f32,
) -> f32 {
    let cx = rx + rw / 2.0;
    let cy = ry + rh / 2.0;
    let hx = rw / 2.0;
    let hy = rh / 2.0;

    let dx = (px - cx).abs() - hx + radius;
    let dy = (py - cy).abs() - hy + radius;

    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    let inside = dx.max(dy).min(0.0);
    outside + inside - radius
}

pub(crate) fn clamp(v: f32, lo: f32, hi: f32) -> f32 {
    v.max(lo).min(hi)
}

/// Z-order plan for stacking an overlay immediately above its target.
///
/// Never uses `HWND_TOP`, which can return success from a background process
/// without moving the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverlayStackPlan {
    Keep,
    Set(HWND),
    Pair(HWND, HWND),
}

static ACTIVE_BORDER_HWNDS: LazyLock<Mutex<HashSet<isize>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn register_border_overlay(hwnd: HWND) {
    if !hwnd.is_invalid() {
        ACTIVE_BORDER_HWNDS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(hwnd.0 as isize);
    }
}

fn unregister_border_overlay(hwnd: HWND) {
    ACTIVE_BORDER_HWNDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&(hwnd.0 as isize));
}

pub(crate) fn is_border_overlay(hwnd: HWND) -> bool {
    ACTIVE_BORDER_HWNDS
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(&(hwnd.0 as isize))
}

pub(crate) fn window_is_topmost(hwnd: HWND) -> bool {
    let ex_style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) } as u32;
    ex_style & WS_EX_TOPMOST.0 != 0
}

pub(crate) fn window_above(hwnd: HWND) -> Option<HWND> {
    unsafe {
        match GetWindow(hwnd, GW_HWNDPREV) {
            Ok(prev) if !prev.is_invalid() => Some(prev),
            _ => None,
        }
    }
}

fn apply_style(color_bgr: u32, corner_radius: f32) {
    if let Ok(mut state) = BORDER_STATE.lock() {
        state.color_bgr = color_bgr;
        state.corner_radius = corner_radius;
    }
}

fn overlay_needs_render(w: i32, h: i32, width: u32, position: BorderPosition) -> bool {
    let state = BORDER_STATE.lock().unwrap();
    w != state.cached_w
        || h != state.cached_h
        || width != state.cached_width
        || position != state.cached_position
        || state.color_bgr != state.cached_color
        || (state.corner_radius - state.cached_corner_radius).abs() > f32::EPSILON
}

/// Decide how to stack `overlay` immediately above `target`.
///
/// Inserting after a topmost predecessor of a non-topmost target would promote
/// the overlay into the topmost band. When a non-topmost target is first in the
/// normal band, `HWND_TOP` can return success from a background process without
/// moving the window; `HWND_TOPMOST` followed by `HWND_NOTOPMOST` (or
/// `HWND_NOTOPMOST` alone when already topmost) moves the overlay to the top of
/// the normal band and leaves it non-topmost.
pub(crate) fn plan_overlay_stack(
    overlay: HWND,
    overlay_is_topmost: bool,
    target_is_topmost: bool,
    predecessor: Option<HWND>,
    predecessor_is_topmost: bool,
) -> OverlayStackPlan {
    if predecessor == Some(overlay) {
        return if overlay_is_topmost && !target_is_topmost {
            OverlayStackPlan::Set(HWND_NOTOPMOST)
        } else {
            OverlayStackPlan::Keep
        };
    }
    match predecessor {
        Some(prev) if predecessor_is_topmost == target_is_topmost => {
            if overlay_is_topmost && !target_is_topmost {
                OverlayStackPlan::Pair(HWND_NOTOPMOST, prev)
            } else {
                OverlayStackPlan::Set(prev)
            }
        }
        _ if target_is_topmost => OverlayStackPlan::Set(HWND_TOPMOST),
        _ if overlay_is_topmost => OverlayStackPlan::Set(HWND_NOTOPMOST),
        _ => OverlayStackPlan::Pair(HWND_TOPMOST, HWND_NOTOPMOST),
    }
}

/// Plan how to stack `overlay` above `target`, stepping once over a same-band
/// predecessor for which `step_over` returns `true` (used by tab strips to sit
/// above the focus border: `other -> tab strip -> border -> target`).
pub(crate) fn plan_overlay_stack_above_target(
    overlay: HWND,
    target: HWND,
    step_over: impl Fn(HWND) -> bool,
) -> OverlayStackPlan {
    let target_is_topmost = window_is_topmost(target);
    let mut predecessor = window_above(target);
    let mut predecessor_is_topmost = predecessor.is_some_and(window_is_topmost);
    if let Some(prev) = predecessor {
        if prev != overlay && predecessor_is_topmost == target_is_topmost && step_over(prev) {
            predecessor = window_above(prev);
            predecessor_is_topmost = predecessor.is_some_and(window_is_topmost);
        }
    }
    plan_overlay_stack(
        overlay,
        window_is_topmost(overlay),
        target_is_topmost,
        predecessor,
        predecessor_is_topmost,
    )
}

pub(crate) fn stack_overlay_above_target(
    overlay: HWND,
    target: HWND,
    step_over: impl Fn(HWND) -> bool,
    demote_site: &'static str,
    stack_site: &'static str,
) {
    stack_overlay_above_target_with_flags(
        overlay,
        target,
        step_over,
        demote_site,
        stack_site,
        true,
    );
}

fn stack_overlay_above_target_with_flags(
    overlay: HWND,
    target: HWND,
    step_over: impl Fn(HWND) -> bool,
    demote_site: &'static str,
    stack_site: &'static str,
    async_pos: bool,
) {
    let plan = plan_overlay_stack_above_target(overlay, target, step_over);
    unsafe {
        let mut z_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        if async_pos {
            z_flags |= SWP_ASYNCWINDOWPOS;
        }
        let apply = |insert_after: HWND| {
            let site = if insert_after == HWND_NOTOPMOST {
                demote_site
            } else {
                stack_site
            };
            crate::window_ops::record_set_window_pos(site, overlay, z_flags);
            let _ = SetWindowPos(overlay, Some(insert_after), 0, 0, 0, 0, z_flags);
        };
        match plan {
            OverlayStackPlan::Keep => {}
            OverlayStackPlan::Set(z) => apply(z),
            OverlayStackPlan::Pair(first, second) => {
                apply(first);
                apply(second);
            }
        }
    }
}

struct BorderState {
    color_bgr: u32,
    corner_radius: f32,
    cached_w: i32,
    cached_h: i32,
    cached_width: u32,
    cached_position: BorderPosition,
    cached_color: u32,
    cached_corner_radius: f32,
}

static BORDER_STATE: Mutex<BorderState> = Mutex::new(BorderState {
    color_bgr: 0x00F48542,
    corner_radius: DEFAULT_CORNER_RADIUS,
    cached_w: 0,
    cached_h: 0,
    cached_width: 0,
    cached_position: BorderPosition::Outside,
    cached_color: 0,
    cached_corner_radius: -1.0,
});

fn fill_border_pixels(
    pixels: &mut [u32],
    w: i32,
    h: i32,
    width: u32,
    position: BorderPosition,
    color_bgr: u32,
    base_radius: f32,
) {
    let bw = width as f32;
    let cb = ((color_bgr >> 16) & 0xFF) as u8;
    let cg = ((color_bgr >> 8) & 0xFF) as u8;
    let cr = (color_bgr & 0xFF) as u8;

    let (outer_r, inner_r) = match position {
        BorderPosition::Outside => {
            // Rect was shrunk by 1px, so visual radius is base - 1.
            let visual_r = (base_radius - 1.0).max(0.0);
            let outer = visual_r + bw;
            let inner = visual_r;
            (outer, inner)
        }
        BorderPosition::Inside => {
            let outer = base_radius;
            let inner = (base_radius - bw).max(0.0);
            (outer, inner)
        }
    };

    let wf = w as f32;
    let hf = h as f32;
    // Only iterate over pixels near the border edges (optimization).
    // The band must be wide enough to capture corner rounding where the
    // inner SDF curves away, extending border pixels further inward.
    let margin = 1.5f32;
    let band = bw + inner_r + margin;
    let left_end = (0..w).take_while(|&px| px as f32 + 0.5 < band).count() as i32;
    let right_start = w
        - (0..w)
            .rev()
            .take_while(|&px| px as f32 + 0.5 > wf - band)
            .count() as i32;

    let mut draw_pixel = |py: i32, px: i32, pyf: f32| {
        let pxf = px as f32 + 0.5;
        let sdf_outer = rounded_rect_sdf(pxf, pyf, 0.0, 0.0, wf, hf, outer_r);
        let sdf_inner = rounded_rect_sdf(pxf, pyf, bw, bw, wf - 2.0 * bw, hf - 2.0 * bw, inner_r);

        // Anti-aliased alpha: smooth transition at both edges
        let alpha_outer = clamp(0.5 - sdf_outer, 0.0, 1.0);
        let alpha_inner = clamp(sdf_inner + 0.5, 0.0, 1.0);
        let alpha = alpha_outer * alpha_inner;

        if alpha > 0.0 {
            let a = (alpha * 255.0) as u8;
            // Premultiplied alpha (required by UpdateLayeredWindow + AC_SRC_ALPHA)
            let pr = (cr as u32 * a as u32 / 255) as u8;
            let pg = (cg as u32 * a as u32 / 255) as u8;
            let pb = (cb as u32 * a as u32 / 255) as u8;
            // BGRA pixel (little-endian: B, G, R, A)
            pixels[(py * w + px) as usize] =
                (a as u32) << 24 | (pr as u32) << 16 | (pg as u32) << 8 | pb as u32;
        }
    };

    for py in 0..h {
        let pyf = py as f32 + 0.5;
        let in_vert_band = pyf < band || pyf > hf - band;
        if in_vert_band || right_start <= left_end {
            for px in 0..w {
                draw_pixel(py, px, pyf);
            }
        } else {
            for px in 0..left_end {
                draw_pixel(py, px, pyf);
            }
            for px in right_start..w {
                draw_pixel(py, px, pyf);
            }
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
pub(crate) fn current_thread_desktop() -> Option<usize> {
    unsafe { GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId()) }
        .ok()
        .map(|h| h.0 as usize)
}

/// Join a non-default caller thread desktop so `FixtureDesktop` tests stay isolated.
/// In production both threads share a desktop, so `SetThreadDesktop` is never called.
#[cfg_attr(test, allow(dead_code))]
pub(crate) unsafe fn join_caller_desktop(caller_desktop: Option<usize>, owner: &str) {
    let Some(raw) = caller_desktop else {
        return;
    };
    if current_thread_desktop() == Some(raw) {
        return;
    }
    if let Err(e) = SetThreadDesktop(HDESK(raw as *mut c_void)) {
        tracing::warn!("{owner} failed to join caller desktop: {e}");
    }
}

/// Manages a transparent overlay window that draws a colored border frame
/// around the focused window with anti-aliased rounded corners.
pub struct BorderFrame {
    hwnd: HWND,
    visible: Cell<bool>,
    target_hwnd: Cell<u64>,
    last_move: Cell<Option<(i32, i32)>>,
    _thread: Option<std::thread::JoinHandle<()>>,
}

impl BorderFrame {
    /// Create the border frame overlay on a background thread.
    pub fn new() -> Result<Self, Win32Error> {
        #[cfg(test)]
        panic!("BorderFrame::new spawns a layered DWM window; gate the call behind cfg(test)");
        #[allow(unreachable_code)]
        let caller_desktop = current_thread_desktop();
        let (tx, rx) = mpsc::channel::<Result<isize, Win32Error>>();

        let thread = std::thread::Builder::new()
            .name("border-frame".into())
            .spawn(move || unsafe {
                join_caller_desktop(caller_desktop, "BorderFrame");
                let class_name: Vec<u16> = "LeopardWMBorderFrame\0".encode_utf16().collect();
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(border_frame_proc),
                    lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
                    ..Default::default()
                };
                RegisterClassW(&wc);

                let ex_style =
                    WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;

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
                        let _ = tx.send(Ok(h.0 as isize));
                        let mut msg = MSG::default();
                        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                            let _ = DispatchMessageW(&msg);
                        }
                        let _ = DestroyWindow(h);
                        let _ = UnregisterClassW(windows::core::PCWSTR(class_name.as_ptr()), None);
                    }
                    Err(e) => {
                        let _ = tx.send(Err(Win32Error::HookInstallFailed(format!(
                            "BorderFrame: {}",
                            e
                        ))));
                    }
                }
            })
            .map_err(|e| Win32Error::HookInstallFailed(format!("BorderFrame thread: {}", e)))?;

        let hwnd_raw = match rx.recv() {
            Ok(Ok(raw)) => raw,
            Ok(Err(e)) => return Err(e),
            Err(_) => {
                return Err(Win32Error::HookInstallFailed(
                    "BorderFrame init failed".into(),
                ))
            }
        };

        let hwnd = HWND(hwnd_raw as *mut c_void);
        register_border_overlay(hwnd);
        Ok(Self {
            hwnd,
            visible: Cell::new(false),
            target_hwnd: Cell::new(0),
            last_move: Cell::new(None),
            _thread: Some(thread),
        })
    }

    pub fn window_id(&self) -> u64 {
        self.hwnd.0 as u64
    }

    /// Show the border frame around the target window.
    pub fn show(
        &self,
        target_hwnd: u64,
        width: u32,
        position: BorderPosition,
        color_bgr: u32,
        corner_radius: f32,
    ) {
        apply_style(color_bgr, corner_radius);
        self.reposition(target_hwnd, width, position);
    }

    /// Show the border at a specific screen rect, stacked above `target_hwnd`.
    /// Used during drag and resize preview to keep the border at the layout
    /// position while still tracking the target's z-order.
    pub fn show_at_rect(
        &self,
        rect: leopardwm_core_layout::Rect,
        width: u32,
        position: BorderPosition,
        color_bgr: u32,
        corner_radius: f32,
        target_hwnd: u64,
    ) {
        let Some(target) = self.live_target(target_hwnd) else {
            return;
        };
        apply_style(color_bgr, corner_radius);

        let bw = width as i32;
        // For outside borders, the layout rect (which matches the DWM-
        // reported visible bounds for a managed window) includes a 1 px
        // transparent resize border on every side. Shrink by 1 px so the
        // visible border sits flush with the actual window content
        // edge. Mirrors the same compensation in `reposition()`. Without
        // this the border has a 1 px gap from the window content (the
        // exact width of the transparent resize border).
        let (rx, ry, tw, th) = match position {
            BorderPosition::Outside => (
                rect.x + 1,
                rect.y + 1,
                (rect.width - 2).max(0),
                (rect.height - 2).max(0),
            ),
            BorderPosition::Inside => (rect.x, rect.y, rect.width, rect.height),
        };

        let (x, y, w, h) = match position {
            BorderPosition::Outside => (rx - bw, ry - bw, tw + 2 * bw, th + 2 * bw),
            BorderPosition::Inside => (rx, ry, tw, th),
        };

        self.present_overlay(
            leopardwm_core_layout::Rect::new(x, y, w, h),
            width,
            position,
            target,
        );
    }

    /// Show the border at an already-final overlay rectangle (no expansion),
    /// stacked above `target_hwnd`.
    pub fn show_final_overlay(
        &self,
        overlay: leopardwm_core_layout::Rect,
        width: u32,
        position: BorderPosition,
        color_bgr: u32,
        corner_radius: f32,
        target_hwnd: u64,
    ) {
        let Some(target) = self.live_target(target_hwnd) else {
            return;
        };
        apply_style(color_bgr, corner_radius);
        self.present_overlay(overlay, width, position, target);
    }

    /// Hide the border frame.
    pub fn hide(&self) {
        self.target_hwnd.set(0);
        // A requested show can still be queued even when the native window looks hidden.
        let was_visible = self.visible.replace(false);
        if !was_visible
            && unsafe { GetWindowLongW(self.hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 == 0 }
        {
            return;
        }
        crate::window_ops::record_show_window_async("border::hide", self.hwnd);
        unsafe {
            let _ = ShowWindowAsync(self.hwnd, SW_HIDE);
        }
    }

    /// Whether the frame is always on top, as it is around a window that is.
    pub fn is_topmost(&self) -> bool {
        window_is_topmost(self.hwnd)
    }

    fn live_target(&self, target_hwnd: u64) -> Option<HWND> {
        let target = HWND(target_hwnd as *mut c_void);
        if target.is_invalid() || unsafe { !IsWindow(Some(target)).as_bool() } {
            self.hide();
            None
        } else {
            Some(target)
        }
    }

    fn present_overlay(
        &self,
        overlay: leopardwm_core_layout::Rect,
        width: u32,
        position: BorderPosition,
        target: HWND,
    ) {
        let x = overlay.x;
        let y = overlay.y;
        let w = overlay.width;
        let h = overlay.height;
        if overlay_needs_render(w, h, width, position) {
            // A layered update moves synchronously, but an older async move may still land.
            self.last_move.set(None);
            self.render_and_update(x, y, w, h, width, position);
        } else {
            let mut actual = RECT::default();
            let already_placed = self.visible.get()
                && self.last_move.get() == Some((x, y))
                && unsafe { GetWindowRect(self.hwnd, &mut actual).is_ok() }
                && (actual.left, actual.top) == (x, y);
            if !already_placed {
                let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE | SWP_ASYNCWINDOWPOS;
                crate::window_ops::record_set_window_pos("border::move_overlay", self.hwnd, flags);
                let submitted = unsafe { SetWindowPos(self.hwnd, None, x, y, 0, 0, flags).is_ok() };
                self.last_move.set(submitted.then_some((x, y)));
            }
        }
        self.stack_above_target(target);
    }

    /// Re-stack an already-visible border directly above `target_hwnd` without
    /// moving, re-rendering, or showing it.
    pub fn restack_above_target(&self, target_hwnd: u64) {
        self.restack_above_target_inner(target_hwnd, true);
    }

    /// Synchronously re-stack an already-visible border directly above
    /// `target_hwnd` so a subsequent tab-strip stack observes the committed
    /// z-order on return.
    pub fn restack_above_target_sync(&self, target_hwnd: u64) {
        self.restack_above_target_inner(target_hwnd, false);
    }

    fn restack_above_target_inner(&self, target_hwnd: u64, async_pos: bool) {
        if !self.visible.get() || self.target_hwnd.get() != target_hwnd {
            return;
        }
        let Some(target) = self.live_target(target_hwnd) else {
            return;
        };
        stack_overlay_above_target_with_flags(
            self.hwnd,
            target,
            |_| false,
            "border::demote_topmost",
            "border::stack_z_order",
            async_pos,
        );
    }

    fn stack_above_target(&self, target: HWND) {
        if target.is_invalid() || unsafe { !IsWindow(Some(target)).as_bool() } {
            self.hide();
            return;
        }
        self.target_hwnd.set(target.0 as u64);
        stack_overlay_above_target(
            self.hwnd,
            target,
            |_| false,
            "border::demote_topmost",
            "border::stack_z_order",
        );
        unsafe {
            if !self.visible.replace(true) {
                crate::window_ops::record_show_window_async("border::show", self.hwnd);
                let _ = ShowWindowAsync(self.hwnd, SW_SHOWNA);
            }
        }
    }

    /// Reposition the border frame to track the target window.
    ///
    /// If the overlay dimensions and config haven't changed since the last
    /// render, only the position is updated (fast path for scrolling).
    pub fn reposition(&self, target_hwnd: u64, width: u32, position: BorderPosition) {
        let Some(target) = self.live_target(target_hwnd) else {
            return;
        };
        let bw = width as i32;

        unsafe {
            // Get actual visible window bounds (excludes DWM shadow padding).
            let mut rect = RECT::default();
            const DWMWA_EXTENDED_FRAME_BOUNDS: i32 = 9;
            let got_dwm = DwmGetWindowAttribute(
                target,
                DWMWINDOWATTRIBUTE(DWMWA_EXTENDED_FRAME_BOUNDS),
                &mut rect as *mut RECT as *mut c_void,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_ok();
            if !got_dwm && GetWindowRect(target, &mut rect).is_err() {
                return;
            }

            // For outside borders, DWMWA_EXTENDED_FRAME_BOUNDS includes a
            // transparent resize border. Shrink by 1px to match the actual
            // visual window edge so the border sits flush with the content.
            if position == BorderPosition::Outside {
                rect.left += 1;
                rect.top += 1;
                rect.right -= 1;
                rect.bottom -= 1;
            }

            let tw = rect.right - rect.left;
            let th = rect.bottom - rect.top;

            let (x, y, w, h) = match position {
                BorderPosition::Outside => {
                    (rect.left - bw, rect.top - bw, tw + 2 * bw, th + 2 * bw)
                }
                BorderPosition::Inside => (rect.left, rect.top, tw, th),
            };

            self.present_overlay(
                leopardwm_core_layout::Rect::new(x, y, w, h),
                width,
                position,
                target,
            );
        }
    }

    fn render_and_update(
        &self,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        width: u32,
        position: BorderPosition,
    ) {
        let (color_bgr, corner_radius) = {
            let mut state = BORDER_STATE.lock().unwrap();
            state.cached_w = w;
            state.cached_h = h;
            state.cached_width = width;
            state.cached_position = position;
            state.cached_color = state.color_bgr;
            state.cached_corner_radius = state.corner_radius;
            (state.color_bgr, state.corner_radius)
        };
        let overlay = leopardwm_core_layout::Rect::new(x, y, w, h);
        paint_frame(
            self.hwnd,
            overlay,
            width,
            position,
            color_bgr,
            corner_radius,
        );
    }
}

/// Move the layered window `hwnd` to `overlay` (screen coordinates) and draw a
/// frame along its edges. `corner_radius` is that of the window it surrounds.
pub(crate) fn paint_frame(
    hwnd: HWND,
    overlay: leopardwm_core_layout::Rect,
    width: u32,
    position: BorderPosition,
    color_bgr: u32,
    corner_radius: f32,
) {
    let leopardwm_core_layout::Rect {
        x,
        y,
        width: w,
        height: h,
    } = overlay;

    unsafe {
        // Create a 32-bit top-down DIB section for per-pixel alpha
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
        let hbitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
        let Ok(hbitmap) = hbitmap else {
            return;
        };

        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        fill_border_pixels(pixels, w, h, width, position, color_bgr, corner_radius);

        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let old = SelectObject(hdc_mem, hbitmap.into());

        let pt_dst = POINT { x, y };
        let sz = SIZE { cx: w, cy: h };
        let pt_src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };

        crate::window_ops::record_update_layered_window("border::paint", hwnd);
        let _ = UpdateLayeredWindow(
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

        SelectObject(hdc_mem, old);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);
        let _ = DeleteObject(hbitmap.into());
    }
}

impl Drop for BorderFrame {
    fn drop(&mut self) {
        unregister_border_overlay(self.hwnd);
        crate::window_ops::record_post_message("border::drop_quit", self.hwnd);
        unsafe {
            let _ = PostMessageW(Some(self.hwnd), WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(thread) = self._thread.take() {
            let _ = thread.join();
        }
    }
}

/// Minimal window proc — layered windows with UpdateLayeredWindow don't use WM_PAINT.
unsafe extern "system" fn border_frame_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::ffi::c_void;

    fn hwnd(id: usize) -> HWND {
        HWND(id as *mut c_void)
    }

    struct HiddenParent(HWND);

    impl Drop for HiddenParent {
        fn drop(&mut self) {
            let _ = unsafe { DestroyWindow(self.0) };
        }
    }

    struct BorderFixture {
        _parent: HiddenParent,
        target: HWND,
        frame: std::mem::ManuallyDrop<BorderFrame>,
    }

    impl Drop for BorderFixture {
        fn drop(&mut self) {
            unregister_border_overlay(self.frame.hwnd);
        }
    }

    pub(crate) struct RegisteredBorderOverlay(HWND);

    impl RegisteredBorderOverlay {
        pub(crate) fn new(hwnd: HWND) -> Self {
            register_border_overlay(hwnd);
            Self(hwnd)
        }
    }

    impl Drop for RegisteredBorderOverlay {
        fn drop(&mut self) {
            unregister_border_overlay(self.0);
        }
    }

    impl BorderFixture {
        fn new() -> Self {
            let create = |style, parent| unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    windows::core::w!("STATIC"),
                    None,
                    style,
                    0,
                    0,
                    10,
                    10,
                    parent,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            // Sibling z-order is independent of the desktop, and the hidden parent
            // keeps the children offscreen even when their own WS_VISIBLE bit is set.
            let parent = HiddenParent(create(WS_POPUP, None));
            let overlay = create(WS_CHILD | WS_VISIBLE, Some(parent.0));
            let target = create(WS_CHILD | WS_VISIBLE, Some(parent.0));
            register_border_overlay(overlay);
            Self {
                _parent: parent,
                target,
                frame: std::mem::ManuallyDrop::new(BorderFrame {
                    hwnd: overlay,
                    visible: Cell::new(true),
                    target_hwnd: Cell::new(0),
                    last_move: Cell::new(None),
                    _thread: None,
                }),
            }
        }
    }

    pub(crate) fn with_paused_owner<T, H: Send>(
        create: impl FnOnce() -> (T, H) + Send,
        submit: impl FnOnce(H),
        check: impl FnOnce(&T) + Send,
    ) {
        std::thread::scope(|scope| {
            let (ready, handles) = mpsc::channel();
            let (resume, paused) = mpsc::channel();
            scope.spawn(move || {
                let (fixture, ids) = create();
                if ready.send(ids).is_ok() && paused.recv().is_ok() {
                    pump_owner();
                    check(&fixture);
                }
            });
            submit(handles.recv().unwrap());
            resume.send(()).unwrap();
        });
    }

    fn pump_owner() {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = DispatchMessageW(&msg);
            }
        }
    }

    pub(crate) fn native_visible(hwnd: HWND) -> bool {
        unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 }
    }

    fn visible_style(hwnd: HWND) -> bool {
        pump_owner();
        native_visible(hwnd)
    }

    pub(crate) fn native_origin(hwnd: HWND) -> (i32, i32) {
        unsafe {
            let mut rect = RECT::default();
            GetWindowRect(hwnd, &mut rect).unwrap();
            (rect.left, rect.top)
        }
    }

    #[test]
    fn stack_above_target_reorders_once_and_shows_an_adjacent_hidden_border() {
        let fixture = BorderFixture::new();
        let frame = &fixture.frame;
        let overlay = frame.hwnd;
        let target = fixture.target;
        let front = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                None,
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                10,
                10,
                Some(fixture._parent.0),
                None,
                None,
                None,
            )
            .unwrap()
        };
        unsafe {
            SetWindowPos(
                target,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
            SetWindowPos(
                front,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert_ne!(window_above(target), Some(overlay));
        assert_eq!(window_above(target), Some(front));

        let _filter = crate::window_ops::isolate_current_thread();
        frame.stack_above_target(target);
        assert_eq!(window_above(target), Some(overlay));
        assert_eq!(window_above(overlay), Some(front));
        frame.stack_above_target(target);
        assert_eq!(window_above(target), Some(overlay));
        frame.hide();
        assert!(!visible_style(overlay));
        assert_eq!(window_above(target), Some(overlay));
        frame.stack_above_target(target);
        assert!(
            visible_style(overlay),
            "an adjacent hidden border must still be shown"
        );
        assert_eq!(window_above(target), Some(overlay));
        assert_eq!(window_above(overlay), Some(front));
        let snapshot = crate::window_ops::snapshot();
        for (api, site_prefix) in [
            ("SetWindowPos", "border::"),
            ("ShowWindowAsync", "border::show"),
        ] {
            assert_eq!(
                snapshot
                    .sites
                    .iter()
                    .filter(|site| site.api == api && site.site.starts_with(site_prefix))
                    .map(|site| site.counters.total_all_xproc())
                    .sum::<u64>(),
                1,
                "expected exactly one {api} at {site_prefix}"
            );
        }
    }

    #[test]
    fn border_hide_retries_native_visibility_but_skips_an_already_hidden_border() {
        let fixture = BorderFixture::new();
        let frame = &fixture.frame;
        let hwnd = frame.hwnd;
        frame.hide();
        assert!(!visible_style(hwnd));
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOWNA);
        }
        assert!(visible_style(hwnd));

        let _ops = crate::window_ops::isolate_current_thread();
        frame.hide();
        assert!(!visible_style(hwnd));
        frame.hide();
        assert!(!visible_style(hwnd));
        assert_eq!(crate::window_ops::snapshot().self_ops.show_hide, 1);
    }

    fn show_fixture_border(frame: &BorderFrame, target: u64, (x, y): (i32, i32)) {
        frame.show_final_overlay(
            leopardwm_core_layout::Rect::new(x, y, 80, 60),
            2,
            BorderPosition::Outside,
            0xabcdef,
            8.0,
            target,
        );
    }

    #[test]
    fn border_return_move_wins_over_queued_move_away() {
        const A: (i32, i32) = (20, 30);
        with_paused_owner(
            || {
                let fixture = BorderFixture::new();
                let ids = (fixture.frame.hwnd.0 as usize, fixture.target.0 as u64);
                // Prime the shared pixels, then establish the initial native origin.
                show_fixture_border(&fixture.frame, ids.1, A);
                show_fixture_border(&fixture.frame, ids.1, A);
                assert_eq!(native_origin(fixture.frame.hwnd), A);
                (fixture, ids)
            },
            |(overlay, target)| {
                let frame = std::mem::ManuallyDrop::new(BorderFrame {
                    hwnd: hwnd(overlay),
                    visible: Cell::new(true),
                    target_hwnd: Cell::new(0),
                    last_move: Cell::new(None),
                    _thread: None,
                });
                show_fixture_border(&frame, target, A);
                show_fixture_border(&frame, target, (70, 90));
                assert_eq!(native_origin(frame.hwnd), A, "owner must still be paused");
                show_fixture_border(&frame, target, A);
            },
            |fixture| assert_eq!(native_origin(fixture.frame.hwnd), A),
        );
    }

    #[test]
    fn border_hide_wins_over_queued_show() {
        with_paused_owner(
            || {
                let fixture = BorderFixture::new();
                fixture.frame.hide();
                assert!(!visible_style(fixture.frame.hwnd));
                let ids = (fixture.frame.hwnd.0 as usize, fixture.target.0 as usize);
                (fixture, ids)
            },
            |(overlay, target)| {
                let frame = std::mem::ManuallyDrop::new(BorderFrame {
                    hwnd: hwnd(overlay),
                    visible: Cell::new(false),
                    target_hwnd: Cell::new(0),
                    last_move: Cell::new(None),
                    _thread: None,
                });
                frame.stack_above_target(hwnd(target));
                assert!(!native_visible(frame.hwnd), "show must still be queued");
                frame.hide();
            },
            |fixture| assert!(!native_visible(fixture.frame.hwnd)),
        );
    }

    #[test]
    fn settled_border_skips_moves_but_repairs_native_displacement() {
        let fixture = BorderFixture::new();
        let show = || show_fixture_border(&fixture.frame, fixture.target.0 as u64, (20, 30));
        let hwnd = fixture.frame.hwnd;
        let origin = || native_origin(hwnd);
        // The non-layered fixture exercises positioning, not bitmap rendering.
        show();
        show();
        assert_eq!(origin(), (20, 30));

        let _ops = crate::window_ops::isolate_current_thread();
        let moves = || {
            crate::window_ops::snapshot()
                .sites
                .iter()
                .filter(|site| site.site == "border::move_overlay")
                .map(|site| site.counters.raw_api_calls)
                .sum::<u64>()
        };
        show();
        assert_eq!(moves(), 0);
        unsafe {
            SetWindowPos(
                hwnd,
                None,
                70,
                90,
                0,
                0,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
            )
            .unwrap();
        }
        assert_eq!(origin(), (70, 90));
        show();
        assert_eq!(origin(), (20, 30));
        assert_eq!(moves(), 1);
    }

    #[test]
    fn restack_above_target_ignores_hidden_and_other_targets_and_keeps_adjacent() {
        let fixture = BorderFixture::new();
        let frame = &fixture.frame;
        let overlay = frame.hwnd;
        let target = fixture.target;
        let other = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                None,
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                10,
                10,
                Some(fixture._parent.0),
                None,
                None,
                None,
            )
            .unwrap()
        };
        let front = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                windows::core::w!("STATIC"),
                None,
                WS_CHILD | WS_VISIBLE,
                0,
                0,
                10,
                10,
                Some(fixture._parent.0),
                None,
                None,
                None,
            )
            .unwrap()
        };
        let raise_to_top = |w: HWND| unsafe {
            SetWindowPos(
                w,
                Some(HWND_TOP),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
        };
        let place_behind_front = |w: HWND| {
            raise_to_top(w);
            raise_to_top(front);
        };

        // Initially visible with target_hwnd == 0: restack for target is a no-op.
        place_behind_front(target);
        assert_ne!(window_above(target), Some(overlay));
        {
            let _ops = crate::window_ops::isolate_current_thread();
            frame.restack_above_target(target.0 as u64);
            let snap = crate::window_ops::snapshot();
            assert_eq!(snap.self_ops.raw_api_calls, 0);
        }
        assert_ne!(window_above(target), Some(overlay));

        // Track `target` and verify mismatch with `other` is a no-op.
        frame.stack_above_target(target);
        assert_eq!(window_above(target), Some(overlay));
        place_behind_front(other);
        {
            let _ops = crate::window_ops::isolate_current_thread();
            frame.restack_above_target(other.0 as u64);
            let snap = crate::window_ops::snapshot();
            assert_eq!(snap.self_ops.raw_api_calls, 0);
        }
        assert_ne!(window_above(other), Some(overlay));

        // Raise `target` above `overlay`; restack restores it once and second call is a no-op.
        place_behind_front(target);
        assert_ne!(window_above(target), Some(overlay));
        {
            let _ops = crate::window_ops::isolate_current_thread();
            frame.restack_above_target(target.0 as u64);
            assert_eq!(window_above(target), Some(overlay));
            frame.restack_above_target(target.0 as u64);
            let snap = crate::window_ops::snapshot();
            assert_eq!(snap.self_ops.show_hide, 0);
            assert_eq!(snap.self_ops.z_order, 1);
            assert_eq!(snap.self_ops.raw_api_calls, 1);
        }

        // Hidden border must not be resurrected or restacked.
        frame.hide();
        assert!(!visible_style(overlay));
        place_behind_front(target);
        {
            let _ops = crate::window_ops::isolate_current_thread();
            frame.restack_above_target(target.0 as u64);
            let snap = crate::window_ops::snapshot();
            assert_eq!(snap.self_ops.raw_api_calls, 0);
        }
        assert!(!visible_style(overlay));
        assert_ne!(window_above(target), Some(overlay));
    }

    #[test]
    fn restack_above_target_sync_commits_zorder_before_returning() {
        std::thread::scope(|scope| {
            let (ready_tx, ready_rx) = mpsc::channel();
            let (done_tx, done_rx) = mpsc::channel();
            scope.spawn(move || {
                let fixture = BorderFixture::new();
                let front = unsafe {
                    CreateWindowExW(
                        WINDOW_EX_STYLE::default(),
                        windows::core::w!("STATIC"),
                        None,
                        WS_CHILD | WS_VISIBLE,
                        0,
                        0,
                        10,
                        10,
                        Some(fixture._parent.0),
                        None,
                        None,
                        None,
                    )
                    .unwrap()
                };
                let raise_to_top = |w: HWND| unsafe {
                    SetWindowPos(
                        w,
                        Some(HWND_TOP),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                    .unwrap();
                };
                raise_to_top(fixture.target);
                raise_to_top(front);
                let ids = (fixture.frame.hwnd.0 as usize, fixture.target.0 as u64);
                ready_tx.send(ids).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(15));
                while done_rx.try_recv().is_err() {
                    pump_owner();
                    std::thread::yield_now();
                }
            });

            let (overlay, target) = ready_rx.recv().unwrap();
            let frame = std::mem::ManuallyDrop::new(BorderFrame {
                hwnd: hwnd(overlay),
                visible: Cell::new(true),
                target_hwnd: Cell::new(target),
                last_move: Cell::new(None),
                _thread: None,
            });
            assert_ne!(window_above(hwnd(target as usize)), Some(hwnd(overlay)));

            frame.restack_above_target_sync(target);
            assert_eq!(
                window_above(hwnd(target as usize)),
                Some(hwnd(overlay)),
                "restack_above_target_sync must commit z-order before returning"
            );
            done_tx.send(()).unwrap();
        });
    }

    #[test]
    fn self_predecessor_does_not_raise() {
        let overlay = hwnd(0x100);
        assert_eq!(
            plan_overlay_stack(overlay, false, false, Some(overlay), false),
            OverlayStackPlan::Keep
        );
    }

    #[test]
    fn self_predecessor_topmost_does_not_raise() {
        let overlay = hwnd(0x100);
        assert_eq!(
            plan_overlay_stack(overlay, true, true, Some(overlay), true),
            OverlayStackPlan::Keep
        );
    }

    #[test]
    fn leftover_topmost_self_predecessor_demotes_without_raise() {
        let overlay = hwnd(0x100);
        assert_eq!(
            plan_overlay_stack(overlay, true, false, Some(overlay), true),
            OverlayStackPlan::Set(HWND_NOTOPMOST)
        );
    }

    #[test]
    fn ordinary_target_inserts_after_window_above_it() {
        let overlay = hwnd(0x100);
        let above = hwnd(0x200);
        assert_eq!(
            plan_overlay_stack(overlay, false, false, Some(above), false),
            OverlayStackPlan::Set(above)
        );
    }

    #[test]
    fn topmost_overlay_on_ordinary_target_demotes_before_predecessor() {
        let overlay = hwnd(0x100);
        let above = hwnd(0x200);
        assert_eq!(
            plan_overlay_stack(overlay, true, false, Some(above), false),
            OverlayStackPlan::Pair(HWND_NOTOPMOST, above)
        );
    }

    #[test]
    fn ordinary_target_with_shell_above_stays_non_topmost() {
        let overlay = hwnd(0x100);
        let shell = hwnd(0x400);
        let plan = plan_overlay_stack(overlay, false, false, Some(shell), true);
        assert_eq!(plan, OverlayStackPlan::Pair(HWND_TOPMOST, HWND_NOTOPMOST));
        assert_ne!(plan, OverlayStackPlan::Set(HWND_TOP));
        assert_ne!(plan, OverlayStackPlan::Set(shell));
        assert_ne!(plan, OverlayStackPlan::Set(HWND_TOPMOST));
    }

    #[test]
    fn target_switch_from_topmost_to_ordinary_demotes_below_shell() {
        let overlay = hwnd(0x100);
        let shell = hwnd(0x400);
        let plan = plan_overlay_stack(overlay, true, false, Some(shell), true);
        assert_eq!(plan, OverlayStackPlan::Set(HWND_NOTOPMOST));
        assert_ne!(plan, OverlayStackPlan::Set(HWND_TOP));
        assert_ne!(plan, OverlayStackPlan::Set(shell));
        assert_ne!(plan, OverlayStackPlan::Set(HWND_TOPMOST));
    }

    #[test]
    fn topmost_target_inserts_after_same_band_predecessor() {
        let overlay = hwnd(0x100);
        let above = hwnd(0x300);
        let plan = plan_overlay_stack(overlay, false, true, Some(above), true);
        assert_eq!(plan, OverlayStackPlan::Set(above));
        assert_ne!(plan, OverlayStackPlan::Set(HWND_TOPMOST));
    }

    #[test]
    fn topmost_target_at_top_of_zorder_uses_topmost_sentinel() {
        let overlay = hwnd(0x100);
        assert_eq!(
            plan_overlay_stack(overlay, false, true, None, false),
            OverlayStackPlan::Set(HWND_TOPMOST)
        );
    }

    #[test]
    fn ordinary_target_at_top_of_band_never_uses_hwnd_top() {
        let overlay = hwnd(0x100);
        assert_eq!(
            plan_overlay_stack(overlay, false, false, None, false),
            OverlayStackPlan::Pair(HWND_TOPMOST, HWND_NOTOPMOST)
        );
        assert_eq!(
            plan_overlay_stack(overlay, true, false, None, false),
            OverlayStackPlan::Set(HWND_NOTOPMOST)
        );
        assert_eq!(
            plan_overlay_stack(overlay, false, false, Some(overlay), false),
            OverlayStackPlan::Keep
        );
    }

    fn fill_border_pixels_full_scan(
        pixels: &mut [u32],
        w: i32,
        h: i32,
        width: u32,
        position: BorderPosition,
        color_bgr: u32,
        base_radius: f32,
    ) {
        let bw = width as f32;
        let cb = ((color_bgr >> 16) & 0xFF) as u8;
        let cg = ((color_bgr >> 8) & 0xFF) as u8;
        let cr = (color_bgr & 0xFF) as u8;
        let (outer_r, inner_r) = match position {
            BorderPosition::Outside => {
                let visual_r = (base_radius - 1.0).max(0.0);
                (visual_r + bw, visual_r)
            }
            BorderPosition::Inside => (base_radius, (base_radius - bw).max(0.0)),
        };
        let wf = w as f32;
        let hf = h as f32;
        let band = bw + inner_r + 1.5f32;
        for py in 0..h {
            let pyf = py as f32 + 0.5;
            let in_vert_band = pyf < band || pyf > hf - band;
            for px in 0..w {
                let pxf = px as f32 + 0.5;
                if !in_vert_band && pxf >= band && pxf <= wf - band {
                    continue;
                }
                let sdf_outer = rounded_rect_sdf(pxf, pyf, 0.0, 0.0, wf, hf, outer_r);
                let sdf_inner =
                    rounded_rect_sdf(pxf, pyf, bw, bw, wf - 2.0 * bw, hf - 2.0 * bw, inner_r);
                let alpha = clamp(0.5 - sdf_outer, 0.0, 1.0) * clamp(sdf_inner + 0.5, 0.0, 1.0);
                if alpha > 0.0 {
                    let a = (alpha * 255.0) as u8;
                    let pr = (cr as u32 * a as u32 / 255) as u8;
                    let pg = (cg as u32 * a as u32 / 255) as u8;
                    let pb = (cb as u32 * a as u32 / 255) as u8;
                    pixels[(py * w + px) as usize] =
                        (a as u32) << 24 | (pr as u32) << 16 | (pg as u32) << 8 | pb as u32;
                }
            }
        }
    }

    #[test]
    fn band_pixel_fill_matches_full_scan_bit_for_bit() {
        let sizes = [
            (1, 1),
            (1, 17),
            (17, 1),
            (2, 2),
            (3, 5),
            (7, 7),
            (10, 11),
            (15, 16),
            (20, 21),
            (23, 24),
            (24, 24),
            (25, 25),
            (32, 33),
            (120, 80),
            (401, 301),
        ];
        let widths = [0, 1, 2, 4, 12];
        let radii = [0.0f32, 4.0, 8.0, 20.0, 100.0];
        let positions = [BorderPosition::Outside, BorderPosition::Inside];
        let colors = [0x00F48542, 0x001256AB];

        for color in colors {
            for (w, h) in sizes {
                for width in widths {
                    for radius in radii {
                        for position in positions {
                            let len = (w * h) as usize;
                            let mut expected = vec![0u32; len];
                            let mut actual = vec![0u32; len];
                            fill_border_pixels_full_scan(
                                &mut expected,
                                w,
                                h,
                                width,
                                position,
                                color,
                                radius,
                            );
                            fill_border_pixels(&mut actual, w, h, width, position, color, radius);
                            assert_eq!(
                                actual, expected,
                                "mismatch for color={color:#08x} size=({w},{h}) width={width} radius={radius} position={position:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}
