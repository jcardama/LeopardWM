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
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetObjectW, ReleaseDC,
    SelectObject, AC_SRC_ALPHA, AC_SRC_OVER, BITMAP, BLENDFUNCTION, DIB_RGB_COLORS,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, FW_SEMIBOLD,
    HBITMAP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::thumbnails::OPAQUE;
use super::{StripBorder, StripTabs};
use crate::bitmap::top_down_bmi;
use crate::tab_strip::TabStripColors;

const CLASS: PCWSTR = w!("LeopardWMOverviewPicture");
/// Opacity of the dimming shade outside the active view (55% of 255).
pub(super) const SHADE_OPACITY: u8 = 140;
/// Logical horizontal padding inside a translucent-backdrop label plate (96 DPI).
const BASE_LABEL_PAD_X: i32 = 4;
/// Logical corner radius for a translucent-backdrop label plate (96 DPI).
const BASE_LABEL_RADIUS: i32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LabelStyle {
    /// COLORREF byte order (`0x00BBGGRR`).
    pub(super) color_bgr: u32,
    pub(super) semibold: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct LabelPlate {
    /// COLORREF byte order (`0x00BBGGRR`).
    pub(super) color_bgr: u32,
    pub(super) pad_x: i32,
    pub(super) radius: i32,
}

impl LabelPlate {
    pub(super) fn new(color_bgr: u32, scale_factor: f64) -> Self {
        Self {
            color_bgr,
            pad_x: crate::scale_px(BASE_LABEL_PAD_X, scale_factor).max(1),
            radius: crate::scale_px(BASE_LABEL_RADIUS, scale_factor).max(1),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct WorkspaceLabelSubject {
    pub(super) text: String,
    pub(super) font_px: i32,
    pub(super) style: LabelStyle,
    pub(super) plate: Option<LabelPlate>,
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
        let bmi = top_down_bmi(w, h);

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

unsafe fn dib_bytes(hbitmap: &mut HBITMAP, w: i32, h: i32) -> Option<&mut [u8]> {
    if w <= 0 || h <= 0 {
        return None;
    }
    let mut info = BITMAP::default();
    let got = GetObjectW(
        (*hbitmap).into(),
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut info as *mut _ as *mut c_void),
    );
    let row_bytes = (w as usize).checked_mul(4)?;
    let len = row_bytes.checked_mul(h as usize)?;
    if got as usize != std::mem::size_of::<BITMAP>()
        || info.bmBits.is_null()
        || info.bmWidth != w
        || info.bmHeight != h
        || info.bmPlanes != 1
        || info.bmBitsPixel != 32
        || info.bmWidthBytes as usize != row_bytes
    {
        return None;
    }
    Some(std::slice::from_raw_parts_mut(info.bmBits as *mut u8, len))
}

/// Horizontal pixel range `[left, right)` containing any non-zero alpha.
fn ink_bounds(bytes: &[u8], w: i32, h: i32) -> Option<(i32, i32)> {
    let mut left = w;
    let mut right = 0;
    for y in 0..h {
        let row = &bytes[(y * w * 4) as usize..((y + 1) * w * 4) as usize];
        for x in 0..w {
            if row[x as usize * 4 + 3] > 0 {
                left = left.min(x);
                right = right.max(x + 1);
            }
        }
    }
    (left < right).then_some((left, right))
}

fn extract_columns(bytes: &[u8], w: i32, h: i32, x_start: i32, col_w: i32) -> Vec<u8> {
    let stride = w as usize * 4;
    let src_off = x_start as usize * 4;
    let copy_len = col_w as usize * 4;
    let mut out = Vec::with_capacity(copy_len * h as usize);
    for y in 0..h as usize {
        let row = y * stride;
        out.extend_from_slice(&bytes[row + src_off..row + src_off + copy_len]);
    }
    out
}

/// Premultiply a straight 32-bpp BGRA buffer in place for `AC_SRC_ALPHA`.
/// Interior pixels (`alpha == 255`) remain exact.
fn premultiply_bgra(bytes: &mut [u8]) {
    for px in bytes.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            px[0] = ((u32::from(px[0]) * a + 127) / 255) as u8;
            px[1] = ((u32::from(px[1]) * a + 127) / 255) as u8;
            px[2] = ((u32::from(px[2]) * a + 127) / 255) as u8;
        }
    }
}

/// Porter-Duff source-over composite a premultiplied BGRA sprite onto `dst`.
fn blend_premultiplied(dst: &mut [u8], w: i32, h: i32, src: &[u8], src_w: i32, dst_x: i32) {
    let copy_w = src_w.min((w - dst_x).max(0));
    if copy_w <= 0 || dst_x < 0 {
        return;
    }
    for y in 0..h as usize {
        let src_row = &src[y * src_w as usize * 4..];
        let dst_row = &mut dst[y * w as usize * 4..];
        for x in 0..copy_w as usize {
            let s = &src_row[x * 4..][..4];
            let sa = u32::from(s[3]);
            if sa == 0 {
                continue;
            }
            let inv = 255 - sa;
            let d = &mut dst_row[(dst_x as usize + x) * 4..][..4];
            d[0] = (u32::from(s[0]) + (u32::from(d[0]) * inv + 127) / 255).min(255) as u8;
            d[1] = (u32::from(s[1]) + (u32::from(d[1]) * inv + 127) / 255).min(255) as u8;
            d[2] = (u32::from(s[2]) + (u32::from(d[2]) * inv + 127) / 255).min(255) as u8;
            d[3] = (sa + (u32::from(d[3]) * inv + 127) / 255).min(255) as u8;
        }
    }
}

unsafe fn create_plated_text_bitmap(
    utf16: &[u16],
    label: &WorkspaceLabelSubject,
    weight: i32,
    w: i32,
    h: i32,
    plate: LabelPlate,
    format: windows::Win32::Graphics::Gdi::DRAW_TEXT_FORMAT,
) -> HBITMAP {
    let mut color_bgr = label.style.color_bgr;
    if label.style.semibold {
        let plate_lum = luminance_bgr(plate.color_bgr);
        let text_lum = luminance_bgr(label.style.color_bgr);
        let contrast = (plate_lum.max(text_lum) + 0.05) / (plate_lum.min(text_lum) + 0.05);
        if contrast < 4.5 {
            color_bgr = workspace_label_style(true, plate.color_bgr, true).color_bgr;
        }
    }
    let mut bmp = crate::tab_strip::create_text_bitmap(
        utf16,
        "Segoe UI",
        label.font_px,
        weight,
        color_bgr,
        w,
        h,
        format,
    );
    if bmp.is_invalid() || utf16.is_empty() {
        return bmp;
    }
    let Some(dst) = dib_bytes(&mut bmp, w, h) else {
        return bmp;
    };
    let Some((ink_left, ink_right)) = ink_bounds(dst, w, h) else {
        return bmp;
    };
    let ink_w = ink_right - ink_left;
    let pad_x = plate.pad_x.max(0);
    let plate_w = ink_w.saturating_add(pad_x.saturating_mul(2)).min(w).max(1);
    let text_x = (plate_w - ink_w) / 2;
    let src_pixels = extract_columns(dst, w, h, ink_left, ink_w);

    dst.fill(0);
    crate::tab_strip::aa_fill_rounded(dst, w, h, 0, 0, plate_w, h, plate.radius, plate.color_bgr);
    premultiply_bgra(dst);
    blend_premultiplied(dst, w, h, &src_pixels, ink_w, text_x);
    bmp
}

unsafe fn render_label_bitmap(label: &WorkspaceLabelSubject, width: i32, height: i32) -> HBITMAP {
    let text = sanitize_single_line(&label.text);
    let utf16: Vec<u16> = text.encode_utf16().collect();
    let weight = if label.style.semibold {
        FW_SEMIBOLD.0 as i32
    } else {
        FW_NORMAL.0 as i32
    };
    let format = DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX;
    match label.plate {
        None => crate::tab_strip::create_text_bitmap(
            &utf16,
            "Segoe UI",
            label.font_px,
            weight,
            label.style.color_bgr,
            width,
            height,
            format,
        ),
        Some(plate) => {
            create_plated_text_bitmap(&utf16, label, weight, width, height, plate, format)
        }
    }
}

fn paint_text(hwnd: HWND, area: Rect, label: &WorkspaceLabelSubject) {
    unsafe {
        let hbitmap = render_label_bitmap(label, area.width, area.height);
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
            plate: None,
        };
        let same = a.clone();
        let renamed = WorkspaceLabelSubject {
            text: "1 docs".to_string(),
            font_px: 20,
            style,
            plate: None,
        };
        assert_eq!(a, same);
        assert_ne!(a, renamed);
    }

    fn read_bitmap_bgra(mut hbitmap: HBITMAP, w: i32, h: i32) -> Vec<u8> {
        unsafe {
            assert!(!hbitmap.is_invalid());
            let bytes = dib_bytes(&mut hbitmap, w, h)
                .expect("32-bpp DIB bytes")
                .to_vec();
            let _ = DeleteObject(hbitmap.into());
            bytes
        }
    }

    fn pixel_at(bytes: &[u8], w: i32, x: i32, y: i32) -> [u8; 4] {
        let idx = ((y * w + x) * 4) as usize;
        [bytes[idx], bytes[idx + 1], bytes[idx + 2], bytes[idx + 3]]
    }

    fn render_label_bgra(
        text: &str,
        w: i32,
        h: i32,
        style: LabelStyle,
        plate: Option<LabelPlate>,
    ) -> Vec<u8> {
        let subject = WorkspaceLabelSubject {
            text: text.to_string(),
            font_px: 20,
            style,
            plate,
        };
        read_bitmap_bgra(unsafe { render_label_bitmap(&subject, w, h) }, w, h)
    }

    #[test]
    fn workspace_label_plate_fits_text_clips_long_names_and_preserves_opaque() {
        const H: i32 = 27;
        let backdrop = 0x00403020; // B=0x40, G=0x30, R=0x20
        let plate_px = [0x40, 0x30, 0x20, 0xFF];
        let style = workspace_label_style(true, backdrop, false);
        let hc_style = workspace_label_style(true, backdrop, true);
        let plate_1x = LabelPlate::new(backdrop, 1.0);
        let plate_150 = LabelPlate::new(backdrop, 1.5);
        assert!(plate_150.pad_x > plate_1x.pad_x);

        let rightmost_opaque = |bytes: &[u8], w: i32| {
            (0..w)
                .rev()
                .find(|&x| (0..H).any(|y| pixel_at(bytes, w, x, y)[3] > 0))
                .unwrap_or(-1)
        };
        let has_glyph = |bytes: &[u8]| {
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .any(|&px| px[3] == 255 && px != plate_px)
        };

        // Opaque and high-contrast labels keep exact unplated pixels.
        for (text, w, st) in [("1", 18, style), ("1", 18, hc_style), ("1 web", 158, style)] {
            let utf16: Vec<u16> = text.encode_utf16().collect();
            let direct = read_bitmap_bgra(
                unsafe {
                    crate::tab_strip::create_text_bitmap(
                        &utf16,
                        "Segoe UI",
                        20,
                        FW_SEMIBOLD.0 as i32,
                        st.color_bgr,
                        w,
                        H,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
                    )
                },
                w,
                H,
            );
            assert_eq!(render_label_bgra(text, w, H, st, None), direct);
        }

        // Short number fits in narrow rect with rounded opaque plate and unclipped glyph.
        let (w_num, w_wide, w_clip) = (18, 158, 150);
        let short_num = render_label_bgra("1", w_num, H, style, Some(plate_1x));
        assert_eq!(pixel_at(&short_num, w_num, 0, 0)[3], 0);
        assert!(short_num.as_chunks::<4>().0.contains(&plate_px));
        assert!(has_glyph(&short_num));
        let fg_px = solid_pixel(style.color_bgr, 255).to_le_bytes();
        let narrow_digit_150 = render_label_bgra("8", w_num, H, style, Some(plate_150));
        let unplated_digit = render_label_bgra("8", w_num, H, style, None);
        let count_fg = |bytes: &[u8]| {
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|&&px| px == fg_px)
                .count()
        };
        assert!(count_fg(&unplated_digit) > 0);
        assert_eq!(count_fg(&narrow_digit_150), count_fg(&unplated_digit));

        // Short named label wraps ink + DPI padding, leaving the tail transparent.
        let short_1x = render_label_bgra("1 web", w_wide, H, style, Some(plate_1x));
        let short_150 = render_label_bgra("1 web", w_wide, H, style, Some(plate_150));
        let (end_1x, end_150) = (
            rightmost_opaque(&short_1x, w_wide),
            rightmost_opaque(&short_150, w_wide),
        );
        assert!(end_1x > 0 && end_1x < w_wide - 30, "end_1x={end_1x}");
        assert!(
            end_150 > end_1x && end_150 < w_wide - 20,
            "end_1x={end_1x} end_150={end_150}"
        );
        assert_eq!(pixel_at(&short_1x, w_wide, end_1x, 0)[3], 0);
        assert_eq!(pixel_at(&short_1x, w_wide, w_wide - 1, H / 2)[3], 0);

        // Clipped long name wraps the ellipsized ink up to available width, keeps
        // text backed and contained on the opaque rounded plate, and preserves the
        // remaining horizontal padding on both sides regardless of font metrics.
        let long_text = "1 very long workspace name that overflows available width";
        let long_unplated = render_label_bgra(long_text, w_clip, H, style, None);
        let (ink_l, ink_r) = ink_bounds(&long_unplated, w_clip, H).expect("long label ink");
        let ink_w = ink_r - ink_l;
        let long_name = render_label_bgra(long_text, w_clip, H, style, Some(plate_1x));
        let plate_end = rightmost_opaque(&long_name, w_clip);
        let plate_w = plate_end + 1;
        assert_eq!(
            plate_w,
            ink_w.saturating_add(plate_1x.pad_x * 2).min(w_clip),
            "plate_w={plate_w} ink_w={ink_w} w_clip={w_clip}"
        );
        let left_pad = (plate_w - ink_w) / 2;
        let right_pad = plate_w - ink_w - left_pad;
        assert!(left_pad <= plate_1x.pad_x && right_pad <= plate_1x.pad_x);
        assert_eq!(pixel_at(&long_name, w_clip, 0, 0)[3], 0);
        assert_eq!(pixel_at(&long_name, w_clip, plate_end, 0)[3], 0);
        for y in 0..H {
            for x in (0..left_pad).chain((plate_w - right_pad)..plate_w) {
                let px = pixel_at(&long_name, w_clip, x, y);
                if px[3] == 255 {
                    assert_eq!(
                        px, plate_px,
                        "padding pixel ({x},{y}) must stay plate color"
                    );
                }
            }
        }
        assert!(has_glyph(&long_name));
        assert!(count_fg(&long_unplated) > 0);
        assert_eq!(count_fg(&long_name), count_fg(&long_unplated));
        for y in 0..H {
            for x in ink_l..ink_r {
                if pixel_at(&long_unplated, w_clip, x, y)[3] > 0 {
                    let dst_x = left_pad + (x - ink_l);
                    assert!(dst_x >= left_pad && dst_x < plate_w - right_pad);
                    assert!(
                        pixel_at(&long_name, w_clip, dst_x, y)[3] > 0,
                        "ink pixel at ({dst_x},{y}) must stay inside the plate"
                    );
                    if y >= plate_1x.radius && y < H - plate_1x.radius {
                        assert_eq!(
                            pixel_at(&long_name, w_clip, dst_x, y)[3],
                            255,
                            "ink pixel at ({dst_x},{y}) must be backed by opaque plate"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn active_plated_midtone_labels_use_high_contrast_foreground_pixels() {
        let count_px = |bytes: &[u8], target: [u8; 4]| {
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|&&px| px == target)
                .count()
        };
        for (backdrop, expected_bgr) in [(0x757575, 0xFFFFFF), (0x767676, 0x000000)] {
            let plate = LabelPlate::new(backdrop, 1.0);
            let active = workspace_label_style(true, backdrop, false);
            let inactive = workspace_label_style(false, backdrop, false);
            let expected_px = solid_pixel(expected_bgr, 255).to_le_bytes();
            let active_px = solid_pixel(active.color_bgr, 255).to_le_bytes();
            let inactive_px = solid_pixel(inactive.color_bgr, 255).to_le_bytes();

            assert!(contrast(expected_bgr, backdrop) >= 4.5);
            let unplated_active = render_label_bgra("8", 18, 27, active, None);
            let unplated_fg_count = count_px(&unplated_active, active_px);
            assert!(unplated_fg_count > 0);
            assert_eq!(count_px(&unplated_active, expected_px), 0);

            let plated_active = render_label_bgra("8", 18, 27, active, Some(plate));
            assert!(
                count_px(&plated_active, expected_px) >= unplated_fg_count,
                "backdrop={backdrop:#08x} expected >= {unplated_fg_count} pixels of {expected_px:?}, got {}",
                count_px(&plated_active, expected_px)
            );

            let plated_inactive = render_label_bgra("8", 18, 27, inactive, Some(plate));
            assert!(count_px(&plated_inactive, inactive_px) > 0);
            assert_eq!(count_px(&plated_inactive, expected_px), 0);
        }
    }
}
