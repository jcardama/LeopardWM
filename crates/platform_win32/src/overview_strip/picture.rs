//! Pictures of what LeopardWM itself draws around windows: each is a window
//! painted as on the desktop, which the overlay shows as a thumbnail.
//!
//! It is cloaked before it is shown, which keeps it off the screen while DWM
//! still composes its content.

use std::ffi::c_void;
use std::sync::Arc;

use leopardwm_core_layout::{Rect, WindowId};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_CLOAK};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::thumbnails::OPAQUE;
use super::{StripBorder, StripTabs};
use crate::tab_strip::TabStripColors;

const CLASS: PCWSTR = w!("LeopardWMOverviewPicture");

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Subject {
    Border(StripBorder),
    TabStrip(Arc<StripTabs>),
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
            None => {}
        }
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
