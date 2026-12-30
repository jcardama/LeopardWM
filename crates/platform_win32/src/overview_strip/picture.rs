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
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD,
    HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::thumbnails::OPAQUE;
use super::{StripBorder, StripTabs};
use crate::tab_strip::TabStripColors;

const CLASS: PCWSTR = w!("LeopardWMOverviewPicture");
/// Opacity of the dimming shade outside the active view (55% of 255).
pub(super) const SHADE_OPACITY: u8 = 140;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LabelStyle {
    /// COLORREF byte order (`0x00BBGGRR`).
    pub(super) color_bgr: u32,
    pub(super) semibold: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkspaceLabelSubject {
    pub(super) text: String,
    pub(super) font_px: i32,
    pub(super) style: LabelStyle,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Subject {
    Border(StripBorder),
    TabStrip(Arc<StripTabs>),
    Shade(u32),
    Backdrop { color_bgr: u32, opacity: u8 },
    WorkspaceLabel(WorkspaceLabelSubject),
}

/// Choose readable workspace label colors for `backdrop_bgr` (`0x00BBGGRR`),
/// using pure black or white in high-contrast mode.
pub(super) fn workspace_label_style(
    active: bool,
    backdrop_bgr: u32,
    high_contrast: bool,
) -> LabelStyle {
    let lum = luminance_bgr(backdrop_bgr);
    let color_bgr = if high_contrast {
        if lum > 0.1791 {
            0x000000
        } else {
            0xFFFFFF
        }
    } else if lum > 0.1791 {
        if active {
            0x141414
        } else if lum >= 0.33 {
            0x4D4D4D
        } else {
            0x2B2B2B
        }
    } else if active {
        0xF5F5F5
    } else if lum <= 0.09 {
        0xA6A6A6
    } else {
        0xD6D6D6
    };
    LabelStyle {
        color_bgr,
        semibold: active,
    }
}

/// Relative sRGB luminance of `color_bgr` (`0x00BBGGRR`), used against the
/// WCAG equal-contrast crossing point (≈ 0.1791).
fn luminance_bgr(color_bgr: u32) -> f64 {
    let linearize = |channel: u32| {
        let c = f64::from(channel & 0xFF) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = linearize(color_bgr);
    let g = linearize(color_bgr >> 8);
    let b = linearize(color_bgr >> 16);
    0.2126 * r + 0.7152 * g + 0.0722 * b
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
            Some((_, Subject::Shade(color_bgr))) => {
                paint_solid(self.hwnd, area, *color_bgr, OPAQUE)
            }
            // Source alpha carries the backdrop opacity. Its thumbnail stays
            // opaque, so DWM applies this alpha exactly once.
            Some((_, Subject::Backdrop { color_bgr, opacity })) => {
                paint_solid(self.hwnd, area, *color_bgr, *opacity);
            }
            Some((_, Subject::WorkspaceLabel(label))) => paint_text(self.hwnd, area, label),
            None => {}
        }
    }
}

/// Premultiplied BGRA pixel for a COLORREF (`0x00BBGGRR`) and alpha.
fn solid_pixel(color_bgr: u32, opacity: u8) -> u32 {
    let alpha = u32::from(opacity);
    let channel = |shift: u32| (((color_bgr >> shift) & 0xFF_u32) * alpha + 127) / 255;
    (alpha << 24) | (channel(0) << 16) | (channel(8) << 8) | channel(16)
}

/// Fill the layered window `hwnd` with a solid color and per-pixel alpha.
fn paint_solid(hwnd: HWND, area: Rect, color_bgr: u32, opacity: u8) {
    let Rect {
        width: w,
        height: h,
        ..
    } = area;
    if w <= 0 || h <= 0 {
        return;
    }
    let Some(count) = (w as usize).checked_mul(h as usize) else {
        return;
    };
    let pixel = solid_pixel(color_bgr, opacity);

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
        update_layered_bitmap(hwnd, area, hbitmap, "overview_strip::shade_paint");
        let _ = DeleteObject(hbitmap.into());
    }
}

/// Replace line breaks and tabs with spaces so labels stay on one line.
pub(super) fn sanitize_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\t' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

fn paint_text(hwnd: HWND, area: Rect, label: &WorkspaceLabelSubject) {
    let text = sanitize_single_line(&label.text);
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let weight = if label.style.semibold {
        FW_SEMIBOLD.0 as i32
    } else {
        FW_NORMAL.0 as i32
    };
    unsafe {
        let hbitmap = crate::tab_strip::create_text_bitmap(
            &utf16,
            "Segoe UI",
            label.font_px,
            weight,
            label.style.color_bgr,
            area.width,
            area.height,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        if hbitmap.is_invalid() {
            return;
        }
        update_layered_bitmap(hwnd, area, hbitmap, "overview_strip::label_paint");
        let _ = DeleteObject(hbitmap.into());
    }
}

/// Composite a premultiplied 32-bpp BGRA `hbitmap` onto the layered window
/// `hwnd` at `area` (screen coordinates).
unsafe fn update_layered_bitmap(hwnd: HWND, area: Rect, hbitmap: HBITMAP, site: &'static str) {
    let hdc_screen = GetDC(None);
    let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
    if hdc_mem.is_invalid() {
        ReleaseDC(None, hdc_screen);
        return;
    }
    let old = SelectObject(hdc_mem, hbitmap.into());

    let pt_dst = POINT {
        x: area.x,
        y: area.y,
    };
    let sz = SIZE {
        cx: area.width,
        cy: area.height,
    };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };

    crate::window_ops::record_update_layered_window(site, hwnd);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(color_bgr: u32) -> f64 {
        let lin = |ch: u32| {
            let c = f64::from(ch & 0xFF) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(color_bgr) + 0.7152 * lin(color_bgr >> 8) + 0.0722 * lin(color_bgr >> 16)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn backdrop_pixel_is_rounded_premultiplied_bgra() {
        // COLORREF is 0x00BBGGRR; the DIB is 0xAARRGGBB.
        let color = 0x00C08040;
        assert_eq!(solid_pixel(color, 0), 0x00000000);
        assert_eq!(solid_pixel(color, 50), 0x320D1926);
        assert_eq!(solid_pixel(color, 255), 0xFF4080C0);
    }

    #[test]
    fn backdrop_cache_key_includes_opacity() {
        let area = Rect::new(0, 0, 100, 100);
        let backdrop = |opacity| {
            (
                area,
                Subject::Backdrop {
                    color_bgr: 0x123456,
                    opacity,
                },
            )
        };
        assert_eq!(backdrop(50), backdrop(50));
        assert_ne!(backdrop(50), backdrop(0));
        assert_ne!(backdrop(50), backdrop(255));
    }

    #[test]
    fn workspace_label_style_handles_dark_light_and_high_contrast() {
        for dark in [0x262626, 0xFF0000] {
            let active = workspace_label_style(true, dark, false);
            let inactive = workspace_label_style(false, dark, false);
            assert!(active.semibold && !inactive.semibold);
            assert_eq!(inactive.color_bgr, 0xA6A6A6);
            assert!(luminance(active.color_bgr) > luminance(inactive.color_bgr));
            assert!(contrast(active.color_bgr, dark) >= 4.5);
            assert!(contrast(inactive.color_bgr, dark) >= 3.0);
            for (is_active, expected_weight) in [(true, true), (false, false)] {
                let hc = workspace_label_style(is_active, dark, true);
                assert_eq!(
                    hc,
                    LabelStyle {
                        color_bgr: 0xFFFFFF,
                        semibold: expected_weight
                    }
                );
                assert!(contrast(hc.color_bgr, dark) >= 4.5);
            }
        }
        for light in [0xFFFFFF, 0x00FFFF] {
            let active = workspace_label_style(true, light, false);
            let inactive = workspace_label_style(false, light, false);
            assert!(active.semibold && !inactive.semibold);
            assert_eq!(inactive.color_bgr, 0x4D4D4D);
            assert!(luminance(active.color_bgr) < luminance(inactive.color_bgr));
            assert!(contrast(active.color_bgr, light) >= 4.5);
            assert!(contrast(inactive.color_bgr, light) >= 4.5);
            for (is_active, expected_weight) in [(true, true), (false, false)] {
                let hc = workspace_label_style(is_active, light, true);
                assert_eq!(
                    hc,
                    LabelStyle {
                        color_bgr: 0x000000,
                        semibold: expected_weight
                    }
                );
                assert!(contrast(hc.color_bgr, light) >= 4.5);
            }
        }
        for mid in [0x757575, 0x808080] {
            let active = workspace_label_style(true, mid, false);
            let inactive = workspace_label_style(false, mid, false);
            assert!(active.semibold && !inactive.semibold);
            assert!(
                contrast(inactive.color_bgr, mid) >= 3.0,
                "mid={mid:#08x} inactive={:#08x} contrast={:.2}",
                inactive.color_bgr,
                contrast(inactive.color_bgr, mid)
            );
            assert!(
                contrast(active.color_bgr, mid) > contrast(inactive.color_bgr, mid),
                "mid={mid:#08x} active contrast must exceed inactive"
            );
        }
        for v in 0u32..=255 {
            let gray = v | (v << 8) | (v << 16);
            let active = workspace_label_style(true, gray, false);
            let inactive = workspace_label_style(false, gray, false);
            assert!(
                contrast(inactive.color_bgr, gray) >= 3.0,
                "gray={gray:#08x} inactive={:#08x} contrast={:.2}",
                inactive.color_bgr,
                contrast(inactive.color_bgr, gray)
            );
            assert!(contrast(active.color_bgr, gray) > contrast(inactive.color_bgr, gray));
            let expected_hc = if luminance(gray) > 0.1791 {
                0x000000
            } else {
                0xFFFFFF
            };
            for is_active in [true, false] {
                let hc = workspace_label_style(is_active, gray, true);
                assert_eq!(
                    hc,
                    LabelStyle {
                        color_bgr: expected_hc,
                        semibold: is_active
                    }
                );
                assert!(
                    contrast(hc.color_bgr, gray) >= 4.5,
                    "gray={gray:#08x} hc={:#08x} contrast={:.2}",
                    hc.color_bgr,
                    contrast(hc.color_bgr, gray)
                );
            }
        }
    }

    #[test]
    fn sanitize_single_line_normalizes_breaks_and_tabs_and_preserves_text() {
        assert_eq!(sanitize_single_line("1 web"), "1 web");
        assert_eq!(sanitize_single_line("1 a\r\nb\rc\nd\te"), "1 a b c d e");
        assert_eq!(sanitize_single_line("2 R&D\t開発"), "2 R&D 開発");
    }

    #[test]
    fn workspace_label_subject_equality_tracks_text_changes() {
        let style = workspace_label_style(true, 0x262626, false);
        let a = WorkspaceLabelSubject {
            text: "1 web".to_string(),
            font_px: 20,
            style,
        };
        let same = a.clone();
        let renamed = WorkspaceLabelSubject {
            text: "1 docs".to_string(),
            font_px: 20,
            style,
        };
        assert_eq!(a, same);
        assert_ne!(a, renamed);
    }
}
