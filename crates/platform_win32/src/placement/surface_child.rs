//! Chromium/Electron app quirk (GitHub #196): a move that races the GPU thread's
//! resize of its `Intermediate D3D Window` child can leave the drawn content offset.

use super::PreMoveWindow;
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, SetLastError, HWND, POINT, RECT, WIN32_ERROR};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetParent, GetWindowRect, GetWindowThreadProcessId, SetWindowPos,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
};

pub(super) fn reseat_offset_surface_children<'a>(
    landed: impl IntoIterator<Item = (HWND, &'a PreMoveWindow)>,
) {
    let own_pid = unsafe { GetCurrentProcessId() };
    for (parent, expected) in landed {
        let mut parent_pid = 0;
        unsafe { GetWindowThreadProcessId(parent, Some(&mut parent_pid)) };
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
            if !expected.matches(parent) || unsafe { GetParent(child) }.ok() != Some(parent) {
                continue;
            }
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

fn surface_child_needs_reseat(
    parent_class: &str,
    parent_pid: u32,
    own_pid: u32,
    offset: (i32, i32),
) -> bool {
    parent_class.starts_with("Chrome_WidgetWin_") && parent_pid != own_pid && offset != (0, 0)
}

#[cfg(test)]
mod tests {
    use super::surface_child_needs_reseat;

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
