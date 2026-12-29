//! Pictures of what LeopardWM itself draws around windows: each is a window
//! painted as on the desktop, which the overlay shows as a thumbnail.
//!
//! It is cloaked before it is shown, which keeps it off the screen while DWM
//! still composes its content.

use std::ffi::c_void;
use std::sync::Arc;

use leopardwm_core_layout::{Rect, WindowId};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::thumbnails::OPAQUE;
use super::{StripBorder, StripTabs};
use crate::tab_strip::TabStripColors;

const CLASS: PCWSTR = w!("LeopardWMOverviewPicture");
/// Opacity of the dimming shade outside the active view (55% of 255).
pub(super) const SHADE_OPACITY: u8 = 140;

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Subject {
    Border(StripBorder),
    TabStrip(Arc<StripTabs>),
    Shade(u32),
}

/// Belongs to the thread that created it, which its `HWND` keeps it on.
pub(super) struct Picture {
    hwnd: HWND,
    painted: Option<(Rect, Subject)>,
}

impl Picture {
    pub(super) fn new() -> windows::core::Result<Self> {
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: CLASS,
            ..Default::default()
        };
        // SAFETY: `window_proc` matches the signature the class requires, and
        // `cloak` outlives the call that reads it, with its size passed along.
        unsafe {
            RegisterClassW(&class);
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                CLASS,
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            )?;
            // Destroys the window again if it cannot be cloaked.
            let picture = Self {
                hwnd,
                painted: None,
            };
            let cloak = BOOL::from(true);
            crate::window_ops::record_dwm_set_window_attribute(
                "overview_strip::picture_cloak",
                hwnd,
                DWMWA_CLOAK,
            );
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_CLOAK,
                &cloak as *const BOOL as *const c_void,
                std::mem::size_of::<BOOL>() as u32,
            )?;
            crate::window_ops::record_show_window("overview_strip::picture_show", hwnd);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            Ok(picture)
        }
    }

    pub(super) fn window_id(&self) -> WindowId {
        self.hwnd.0 as WindowId
    }

    /// Opacity for the thumbnail to have, as DWM leaves out that of the window
    /// it shows.
    pub(super) fn opacity(&self) -> u8 {
        match &self.painted {
            Some((_, Subject::TabStrip(strip))) => strip.colors.opacity,
            Some((_, Subject::Shade(_))) => SHADE_OPACITY,
            _ => OPAQUE,
        }
    }

    /// Fill `area` (screen coordinates) with `subject`, unless it looks so
    /// already.
    pub(super) fn paint(&mut self, area: Rect, subject: Subject) {
        let wanted = Some((area, subject));
        if self.painted == wanted {
            return;
        }
        self.painted = wanted;
        match &self.painted {
            Some((_, Subject::Border(border))) => crate::border::paint_frame(
                self.hwnd,
                area,
                border.width,
                border.position,
                border.color_bgr,
                border.corner_radius,
            ),
            Some((_, Subject::TabStrip(strip))) => {
                let labels: Vec<_> = strip.tabs.iter().map(|tab| tab.label.clone()).collect();
                crate::tab_strip::paint_at_rest(
                    self.hwnd,
                    area,
                    &labels,
                    strip.active,
                    TabStripColors {
                        opacity: OPAQUE,
                        ..strip.colors
                    },
                    strip.scale_factor,
                );
            }
            Some((_, Subject::Shade(color_bgr))) => paint_solid(self.hwnd, area, *color_bgr),
            None => {}
        }
    }
}

/// Fill the layered window `hwnd` with a solid opaque color (`0x00BBGGRR`).
fn paint_solid(hwnd: HWND, area: Rect, color_bgr: u32) {
    let Rect {
        x,
        y,
        width: w,
        height: h,
    } = area;
    if w <= 0 || h <= 0 {
        return;
    }
    let Some(count) = (w as usize).checked_mul(h as usize) else {
        return;
    };
    let r = color_bgr & 0xFF;
    let g = (color_bgr >> 8) & 0xFF;
    let b = (color_bgr >> 16) & 0xFF;
    let pixel = 0xFF00_0000 | (r << 16) | (g << 8) | b;

    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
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
        if bits.is_null() {
            let _ = DeleteObject(hbitmap.into());
            return;
        }

        std::slice::from_raw_parts_mut(bits as *mut u32, count).fill(pixel);

        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        if hdc_mem.is_invalid() {
            ReleaseDC(None, hdc_screen);
            let _ = DeleteObject(hbitmap.into());
            return;
        }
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

        crate::window_ops::record_update_layered_window("overview_strip::shade_paint", hwnd);
        let _ = UpdateLayeredWindow(
            hwnd,
            Some(hdc_screen),
            Some(&pt_dst),
            Some(&sz),
            Some(hdc_mem),
            Some(&pt_src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );

        SelectObject(hdc_mem, old);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);
        let _ = DeleteObject(hbitmap.into());
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        // SAFETY: only the creating thread can hold `self`, as `HWND` is not
        // `Send`, and that is the thread allowed to destroy the window.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            let _ = UnregisterClassW(CLASS, None);
        }
    }
}

/// # Safety
///
/// Only for Windows to call, with the parameters the message defines.
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        // Another program asking every window to close would otherwise destroy
        // it under the overlay.
        WM_CLOSE => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
