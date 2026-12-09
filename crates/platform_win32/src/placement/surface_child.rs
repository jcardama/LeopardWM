//! Chromium/Electron app quirk (GitHub #196): a move that races the GPU thread's
//! resize of its `Intermediate D3D Window` child can leave the drawn content offset.

use super::{own_pid, PreMoveWindow};
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, SetLastError, HWND, POINT, RECT, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetAncestor, GetWindowRect, GetWindowThreadProcessId, SetWindowPos, GA_PARENT,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
};

pub(super) fn reseat_offset_surface_children<'a>(
    landed: impl IntoIterator<Item = (HWND, &'a PreMoveWindow)>,
) {
    let own_pid = own_pid();
    for (parent, expected) in landed {
        let mut parent_pid = 0;
        if !surface_parent_eligible(&expected.class, own_pid, || {
            unsafe { GetWindowThreadProcessId(parent, Some(&mut parent_pid)) };
            parent_pid
        }) {
            continue;
        }
        let mut previous = None;
        while let Ok(child) =
            unsafe { FindWindowExW(Some(parent), previous, w!("Intermediate D3D Window"), None) }
        {
            previous = Some(child);
            let Some(offset) = client_offset(parent, child) else {
                continue;
            };
            if !surface_child_needs_reseat(&expected.class, parent_pid, own_pid, offset) {
                continue;
            }
            let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
            if !surface_child_still_belongs_to(parent, child, expected) {
                continue;
            }
            crate::window_ops::record_set_window_pos(
                "placement::reseat_surface_child",
                child,
                flags,
            );
            match unsafe { SetWindowPos(child, None, 0, 0, 0, 0, flags) } {
                Ok(()) => tracing::debug!(
                    "Reseated offset surface child: parent={:?} child={:?} offset={:?}",
                    parent,
                    child,
                    offset
                ),
                Err(error) => tracing::debug!(
                    "Could not reseat offset surface child: parent={:?} child={:?}: {}",
                    parent,
                    child,
                    error
                ),
            }
        }
    }
}

fn surface_child_still_belongs_to(parent: HWND, child: HWND, expected: &PreMoveWindow) -> bool {
    expected.matches(parent) && unsafe { GetAncestor(child, GA_PARENT) } == parent
}

fn client_offset(parent: HWND, child: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(child, &mut rect) }.ok()?;
    let mut corners = [
        POINT {
            x: rect.left,
            y: rect.top,
        },
        POINT {
            x: rect.right,
            y: rect.bottom,
        },
    ];
    unsafe {
        SetLastError(WIN32_ERROR(0));
        let result = MapWindowPoints(None, Some(parent), &mut corners);
        if result == 0 && GetLastError().0 != 0 {
            return None;
        }
    }
    Some((corners[0].x, corners[0].y))
}

fn surface_parent_eligible(
    parent_class: &str,
    own_pid: u32,
    parent_pid: impl FnOnce() -> u32,
) -> bool {
    parent_class.starts_with("Chrome_WidgetWin_") && parent_pid() != own_pid
}

fn surface_child_needs_reseat(
    parent_class: &str,
    parent_pid: u32,
    own_pid: u32,
    offset: (i32, i32),
) -> bool {
    surface_parent_eligible(parent_class, own_pid, || parent_pid) && offset != (0, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_identity::{capture_window_identity, stamp_managed_lifetime_token};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WINDOW_STYLE, WS_CHILD, WS_POPUP,
    };

    struct Fixture(HWND);

    impl Fixture {
        fn new(parent: Option<HWND>, style: WINDOW_STYLE, x: i32, y: i32) -> Self {
            Self(unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    None,
                    style,
                    x,
                    y,
                    100,
                    80,
                    parent,
                    None,
                    None,
                    None,
                )
                .unwrap()
            })
        }

        fn id(&self) -> u64 {
            self.0 .0 as usize as u64
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0).unwrap() };
        }
    }

    #[test]
    fn final_recheck_requires_direct_child_and_original_parent_identity() {
        let parent = Fixture::new(None, WS_POPUP, 0, 0);
        let child = Fixture::new(Some(parent.0), WS_CHILD, 12, 17);
        let owned_popup = Fixture::new(Some(parent.0), WS_POPUP, 12, 17);
        stamp_managed_lifetime_token(parent.id()).unwrap();
        let expected = PreMoveWindow {
            class: super::super::window_class_name(parent.0),
            identity: capture_window_identity(parent.0),
        };
        assert!(surface_child_still_belongs_to(parent.0, child.0, &expected));
        assert!(!surface_child_still_belongs_to(
            parent.0,
            owned_popup.0,
            &expected
        ));
        stamp_managed_lifetime_token(parent.id()).unwrap();
        assert!(!surface_child_still_belongs_to(
            parent.0, child.0, &expected
        ));
    }

    #[test]
    fn client_offset_accepts_zero_translation_with_nonzero_child_offset() {
        let parent = Fixture::new(None, WS_POPUP, 0, 0);
        let child = Fixture::new(Some(parent.0), WS_CHILD, 12, 17);
        assert_eq!(client_offset(parent.0, child.0), Some((12, 17)));
    }

    #[test]
    fn surface_child_reseat_is_limited_to_offset_chromium_windows_of_other_processes() {
        let cases = [
            ("Chrome_WidgetWin_1", 2, (-640, 0), true),
            ("Chrome_WidgetWin_0", 2, (0, 12), true),
            ("Chrome_WidgetWin_1", 2, (0, 0), false),
            ("Chrome_WidgetWin_1", 1, (-640, 0), false),
            ("MozillaWindowClass", 2, (-640, 0), false),
        ];
        for (class, parent_pid, offset, expected) in cases {
            assert_eq!(
                surface_child_needs_reseat(class, parent_pid, 1, offset),
                expected,
                "class={class} parent_pid={parent_pid} offset={offset:?}"
            );
        }
    }
}
