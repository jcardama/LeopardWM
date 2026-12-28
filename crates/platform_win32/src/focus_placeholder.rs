//! Transparent foreground target for empty workspaces and off-screen Overview selections.

use crate::Win32Error;
use leopardwm_core_layout::{Rect, WindowId};
use std::ffi::c_void;
use std::sync::mpsc;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClassNameW,
    GetForegroundWindow, GetMessageW, GetShellWindow, GetWindowThreadProcessId, IsWindow,
    PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, UnregisterClassW, HWND_TOP, LWA_ALPHA,
    MSG, SWP_NOACTIVATE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, WM_CLOSE, WM_DESTROY, WM_QUIT,
    WM_USER, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP,
};

const WINDOW_CLASS: &str = "LeopardWMFocusPlaceholder";
const OWNER_CLASS: &str = "LeopardWMFocusPlaceholderOwner";
const WM_STOP: u32 = WM_USER + 120;

fn work_area_center(work_area: Rect) -> (i32, i32) {
    (
        work_area.x.saturating_add(work_area.width.max(1) / 2),
        work_area.y.saturating_add(work_area.height.max(1) / 2),
    )
}

fn window_class_name(hwnd: HWND) -> Option<String> {
    let mut class_name = [0u16; 64];
    let length = unsafe { GetClassNameW(hwnd, &mut class_name) };
    (length > 0).then(|| String::from_utf16_lossy(&class_name[..length as usize]))
}

fn is_focus_window_class(class_name: &str) -> bool {
    matches!(class_name, WINDOW_CLASS | OWNER_CLASS)
}

/// Identify the internal focus target without treating it as a managed window.
pub fn is_focus_placeholder(hwnd: WindowId) -> bool {
    window_class_name(HWND(hwnd as *mut c_void)).as_deref() == Some(WINDOW_CLASS)
}

/// Owns a transparent, click-through window that can safely receive foreground.
pub struct FocusPlaceholder {
    hwnd: isize,
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FocusPlaceholder {
    /// Create the placeholder and its hidden owner on a dedicated message-loop thread.
    pub fn new() -> Result<Self, Win32Error> {
        let (init_tx, init_rx) = mpsc::channel::<Result<(isize, u32), Win32Error>>();
        let thread = std::thread::Builder::new()
            .name("focus-placeholder".into())
            .spawn(move || unsafe {
                let class_name: Vec<u16> = format!("{WINDOW_CLASS}\0").encode_utf16().collect();
                let owner_class_name: Vec<u16> =
                    format!("{OWNER_CLASS}\0").encode_utf16().collect();
                let class_name_ptr = windows::core::PCWSTR(class_name.as_ptr());
                let owner_class_name_ptr = windows::core::PCWSTR(owner_class_name.as_ptr());
                let class = WNDCLASSW {
                    lpfnWndProc: Some(placeholder_window_proc),
                    lpszClassName: class_name_ptr,
                    ..Default::default()
                };
                let owner_class = WNDCLASSW {
                    lpfnWndProc: Some(placeholder_window_proc),
                    lpszClassName: owner_class_name_ptr,
                    ..Default::default()
                };
                if RegisterClassW(&class) == 0 || RegisterClassW(&owner_class) == 0 {
                    let _ = init_tx.send(Err(Win32Error::HookInstallFailed(
                        "Failed to register focus-placeholder window classes".into(),
                    )));
                    let _ = UnregisterClassW(class_name_ptr, None);
                    let _ = UnregisterClassW(owner_class_name_ptr, None);
                    return;
                }

                // Alt+Tab skips windows owned by a tool window. Keep the placeholder ordinary:
                // Windows skips cloaked windows when the foreground window hides, and tool
                // windows when restoring foreground after a UAC prompt.
                let owner = match CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    owner_class_name_ptr,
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
                    Ok(hwnd) => hwnd,
                    Err(error) => {
                        let _ = init_tx.send(Err(Win32Error::HookInstallFailed(format!(
                            "Failed to create focus-placeholder owner: {error}"
                        ))));
                        let _ = UnregisterClassW(class_name_ptr, None);
                        let _ = UnregisterClassW(owner_class_name_ptr, None);
                        return;
                    }
                };

                let placeholder = match CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_TRANSPARENT,
                    class_name_ptr,
                    None,
                    WS_POPUP,
                    0,
                    0,
                    1,
                    1,
                    Some(owner),
                    None,
                    None,
                    None,
                ) {
                    Ok(hwnd) => hwnd,
                    Err(error) => {
                        let _ = init_tx.send(Err(Win32Error::HookInstallFailed(format!(
                            "Failed to create focus placeholder: {error}"
                        ))));
                        let _ = DestroyWindow(owner);
                        let _ = UnregisterClassW(class_name_ptr, None);
                        let _ = UnregisterClassW(owner_class_name_ptr, None);
                        return;
                    }
                };
                crate::window_ops::record_set_layered_window_attributes(
                    "focus_placeholder::init_alpha",
                    placeholder,
                );
                if let Err(error) =
                    SetLayeredWindowAttributes(placeholder, COLORREF(0), 0, LWA_ALPHA)
                {
                    let _ = init_tx.send(Err(Win32Error::HookInstallFailed(format!(
                        "Failed to make focus placeholder transparent: {error}"
                    ))));
                    let _ = DestroyWindow(placeholder);
                    let _ = DestroyWindow(owner);
                    let _ = UnregisterClassW(class_name_ptr, None);
                    let _ = UnregisterClassW(owner_class_name_ptr, None);
                    return;
                }

                let thread_id = GetCurrentThreadId();
                if init_tx
                    .send(Ok((placeholder.0 as isize, thread_id)))
                    .is_err()
                {
                    let _ = DestroyWindow(placeholder);
                    let _ = DestroyWindow(owner);
                    let _ = UnregisterClassW(class_name_ptr, None);
                    let _ = UnregisterClassW(owner_class_name_ptr, None);
                    return;
                }

                let mut msg = MSG::default();
                loop {
                    if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                        break;
                    }
                    let _ = DispatchMessageW(&msg);
                }
                restore_foreground_before_destroy(placeholder);
                let _ = DestroyWindow(placeholder);
                let _ = DestroyWindow(owner);
                let _ = UnregisterClassW(class_name_ptr, None);
                let _ = UnregisterClassW(owner_class_name_ptr, None);
            })
            .map_err(|error| {
                Win32Error::HookInstallFailed(format!(
                    "Failed to spawn focus-placeholder thread: {error}"
                ))
            })?;

        match init_rx.recv() {
            Ok(Ok((hwnd, thread_id))) => Ok(Self {
                hwnd,
                thread_id,
                thread: Some(thread),
            }),
            Ok(Err(error)) => {
                let _ = thread.join();
                Err(error)
            }
            Err(_) => {
                let _ = thread.join();
                Err(Win32Error::HookInstallFailed(
                    "Focus-placeholder thread exited during initialization".into(),
                ))
            }
        }
    }

    /// The daemon's own foreground target is not an application replacement.
    pub fn window_id(&self) -> WindowId {
        self.hwnd as WindowId
    }

    /// Move the placeholder onto the selected monitor and transfer foreground only
    /// if the expected window remains foreground throughout the handoff.
    pub fn release_foreground(
        &self,
        expected: WindowId,
        work_area: Rect,
    ) -> Result<bool, Win32Error> {
        let expected_hwnd = crate::window_id_to_hwnd(expected)?;
        let hwnd = HWND(self.hwnd as *mut c_void);
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return Err(Win32Error::WindowNotFound(self.hwnd as WindowId));
        }
        if unsafe { GetForegroundWindow() } != expected_hwnd {
            return Ok(false);
        }

        let (x, y) = work_area_center(work_area);
        let flags = SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW;
        crate::window_ops::record_set_window_pos("focus_placeholder::position", hwnd, flags);
        unsafe {
            SetWindowPos(hwnd, Some(HWND_TOP), x, y, 1, 1, flags).map_err(|error| {
                Win32Error::SetPositionFailed(format!(
                    "Could not position focus placeholder: {error}"
                ))
            })?;
        }

        transfer_foreground(expected_hwnd, hwnd)
    }

    /// Make the placeholder what Windows activates when the foreground window
    /// closes, without activating it now.
    pub fn stand_by(&self, work_area: Rect) -> Result<(), Win32Error> {
        let hwnd = HWND(self.hwnd as *mut c_void);
        let (x, y) = work_area_center(work_area);
        let flags = SWP_NOACTIVATE | SWP_NOSIZE | SWP_SHOWWINDOW;
        crate::window_ops::record_set_window_pos("focus_placeholder::stand_by", hwnd, flags);
        let after = crate::focus::behind_foreground(hwnd);
        unsafe { SetWindowPos(hwnd, Some(after), x, y, 1, 1, flags) }.map_err(|error| {
            Win32Error::SetPositionFailed(format!("Could not position focus placeholder: {error}"))
        })
    }

    /// The caller checked that this placeholder owns foreground. Recheck at
    /// transfer time; on cancellation hide only our own window and let Windows
    /// choose a visible fallback rather than forcing another app to the front.
    pub fn finish_reveal(&self, target: Option<WindowId>) {
        let placeholder = HWND(self.hwnd as *mut c_void);
        if let Some(id) = target.filter(|&id| !crate::is_placement_cloaked(id)) {
            match crate::window_id_to_hwnd(id)
                .and_then(|hwnd| transfer_foreground(placeholder, hwnd))
            {
                Ok(true) => return,
                Ok(false) => {}
                Err(error) => tracing::warn!("Overview foreground transfer failed: {error}"),
            }
            if unsafe { GetForegroundWindow() } != placeholder {
                return;
            }
        }
        crate::window_ops::record_show_window("focus_placeholder::cancel_reveal", placeholder);
        unsafe {
            let _ = ShowWindow(placeholder, SW_HIDE);
        }
    }
}

fn transfer_foreground(expected_hwnd: HWND, hwnd: HWND) -> Result<bool, Win32Error> {
    if unsafe { GetForegroundWindow() } != expected_hwnd {
        return Ok(false);
    }
    let current_thread = unsafe { GetCurrentThreadId() };
    let mut attached = Vec::new();
    let [expected_thread, target_thread] =
        [expected_hwnd, hwnd].map(|window| unsafe { GetWindowThreadProcessId(window, None) });
    if expected_thread == 0 || target_thread == 0 {
        return Err(Win32Error::SetPositionFailed(
            "Window disappeared during foreground handoff".into(),
        ));
    }
    if !crate::focus::window_thread_answers(hwnd, target_thread, current_thread) {
        return Ok(false);
    }
    let expected_attach =
        crate::focus::probe_foreground_attach(expected_hwnd, target_thread, current_thread);
    for thread_id in [expected_attach.thread_id(), target_thread] {
        if thread_id == 0 || thread_id == current_thread || attached.contains(&thread_id) {
            continue;
        }
        if !unsafe { AttachThreadInput(current_thread, thread_id, true) }.as_bool() {
            detach_input_threads(current_thread, &attached);
            return Err(Win32Error::SetPositionFailed(format!(
                "AttachThreadInput attach failed (current_thread={current_thread}, other_thread={thread_id})"
            )));
        }
        attached.push(thread_id);
    }

    let Some(unlock_sent) = expected_attach.try_unlock(expected_hwnd, || true) else {
        detach_input_threads(current_thread, &attached);
        return Ok(false);
    };
    let foreground_set = if unsafe { GetForegroundWindow() } == expected_hwnd {
        crate::window_ops::record_set_foreground_window("focus_placeholder::set_foreground", hwnd);
        unsafe { SetForegroundWindow(hwnd).as_bool() }
    } else {
        detach_input_threads(current_thread, &attached);
        return Ok(false);
    };
    detach_input_threads(current_thread, &attached);
    if !foreground_set {
        let final_fg = unsafe { GetForegroundWindow() };
        tracing::warn!(
            target = hwnd.0 as WindowId,
            original_fg = expected_hwnd.0 as WindowId,
            final_fg = (!final_fg.0.is_null()).then_some(final_fg.0 as WindowId),
            ?expected_attach,
            unlock_sent,
            attached = attached.len(),
            "Focus placeholder foreground handoff refused"
        );
    }
    Ok(foreground_set)
}

fn restore_foreground_before_destroy(placeholder: HWND) {
    if unsafe { GetForegroundWindow() } != placeholder {
        return;
    }
    let shell = unsafe { GetShellWindow() };
    if shell.0.is_null() {
        tracing::debug!("Could not release focus placeholder during shutdown: no shell window");
        return;
    }
    crate::window_ops::record_set_foreground_window(
        "focus_placeholder::restore_shell_foreground",
        shell,
    );
    if unsafe { SetForegroundWindow(shell) }.as_bool() {
        return;
    }

    let current_thread = unsafe { GetCurrentThreadId() };
    let shell_thread = unsafe { GetWindowThreadProcessId(shell, None) };
    if shell_thread == 0 {
        tracing::debug!(
            "Could not release focus placeholder during shutdown: shell thread unavailable"
        );
        return;
    }
    if shell_thread != current_thread
        && !unsafe { AttachThreadInput(current_thread, shell_thread, true) }.as_bool()
    {
        tracing::debug!("Could not attach to shell input thread during focus-placeholder shutdown");
        return;
    }

    crate::window_ops::record_set_foreground_window(
        "focus_placeholder::restore_shell_foreground_attached",
        shell,
    );
    let released = unsafe { SetForegroundWindow(shell) }.as_bool();
    if shell_thread != current_thread
        && !unsafe { AttachThreadInput(current_thread, shell_thread, false) }.as_bool()
    {
        tracing::debug!(
            "Could not detach from shell input thread during focus-placeholder shutdown"
        );
    }
    if !released {
        tracing::debug!("Windows refused the focus-placeholder shutdown handoff to the shell");
    }
}

impl Drop for FocusPlaceholder {
    fn drop(&mut self) {
        let thread_quit_posted =
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)).is_ok() };
        if let Some(thread) = self.thread.take() {
            let window_quit_posted = if thread_quit_posted || thread.is_finished() {
                false
            } else {
                let hwnd = HWND(self.hwnd as *mut c_void);
                crate::window_ops::record_post_message("focus_placeholder::drop_stop", hwnd);
                unsafe { PostMessageW(Some(hwnd), WM_STOP, WPARAM(0), LPARAM(0)).is_ok() }
            };
            if thread_quit_posted || window_quit_posted || thread.is_finished() {
                let _ = thread.join();
            } else {
                tracing::warn!(
                    "Could not signal focus-placeholder thread {} to stop; detaching it",
                    self.thread_id
                );
            }
        }
    }
}

fn detach_input_threads(current_thread: u32, attached: &[u32]) {
    for thread_id in attached.iter().rev() {
        if !unsafe { AttachThreadInput(current_thread, *thread_id, false) }.as_bool() {
            tracing::warn!(
                "AttachThreadInput detach failed (current_thread={}, other_thread={})",
                current_thread,
                thread_id
            );
        }
    }
}

unsafe extern "system" fn placeholder_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CLOSE => LRESULT(0),
        WM_STOP => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DESTROY if window_class_name(hwnd).is_some_and(|name| is_focus_window_class(&name)) => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::{work_area_center, FocusPlaceholder, OWNER_CLASS, WINDOW_CLASS};
    use leopardwm_core_layout::Rect;
    use std::ffi::c_void;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindow, GetWindowLongPtrW, IsWindowVisible, GWL_EXSTYLE, GW_OWNER, WS_EX_TOOLWINDOW,
    };

    static FOCUS_WINDOW_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn focus_placeholder_is_uncloaked_with_a_hidden_tool_window_owner() {
        let _serialize = FOCUS_WINDOW_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        let placeholder = FocusPlaceholder::new().expect("create hidden focus placeholder");
        let hwnd = HWND(placeholder.hwnd as *mut c_void);
        let mut cloaked = u32::MAX;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                &mut cloaked as *mut _ as *mut c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .expect("read focus placeholder cloak state");
        }
        assert_eq!(cloaked, 0, "focus placeholder must not be cloaked");
        assert_eq!(
            unsafe { GetWindowLongPtrW(hwnd, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0,
            0,
            "focus placeholder must not be a tool window"
        );
        let owner = unsafe { GetWindow(hwnd, GW_OWNER) }.expect("focus placeholder has an owner");
        assert_ne!(
            unsafe { GetWindowLongPtrW(owner, GWL_EXSTYLE) } as u32 & WS_EX_TOOLWINDOW.0,
            0,
            "focus placeholder owner must be a tool window"
        );
        assert!(!unsafe { IsWindowVisible(owner) }.as_bool());
        assert!(!unsafe { IsWindowVisible(hwnd) }.as_bool());
        drop(placeholder);
    }

    #[test]
    fn placeholder_position_uses_monitor_work_area_center() {
        assert_eq!(
            work_area_center(Rect::new(-1920, 100, 1920, 800)),
            (-960, 500)
        );
    }

    #[test]
    fn either_focus_window_class_stops_its_message_loop_on_destroy() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, PostThreadMessageW,
            RegisterClassW, UnregisterClassW, MSG, WINDOW_EX_STYLE, WM_APP, WM_QUIT, WNDCLASSW,
            WS_POPUP,
        };

        let _serialize = FOCUS_WINDOW_TESTS.lock().unwrap_or_else(|e| e.into_inner());
        for name in [WINDOW_CLASS, OWNER_CLASS] {
            let (ready_tx, ready_rx) = mpsc::channel();
            let owner = std::thread::spawn(move || unsafe {
                let class_name: Vec<u16> = format!("{name}\0").encode_utf16().collect();
                let class_name = windows::core::PCWSTR(class_name.as_ptr());
                let class = WNDCLASSW {
                    lpfnWndProc: Some(super::placeholder_window_proc),
                    lpszClassName: class_name,
                    ..Default::default()
                };
                assert_ne!(RegisterClassW(&class), 0);
                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    class_name,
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
                .expect("create hidden focus-class window");
                let mut window = Some(hwnd);
                ready_tx.send(GetCurrentThreadId()).unwrap();
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                    if message.message == WM_APP {
                        if let Some(hwnd) = window.take() {
                            DestroyWindow(hwnd).expect("destroy focus-class window on its owner");
                        }
                    } else {
                        DispatchMessageW(&message);
                    }
                }
                if let Some(hwnd) = window {
                    DestroyWindow(hwnd).unwrap();
                }
                UnregisterClassW(class_name, None).unwrap();
            });
            let thread_id = ready_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("focus-class owner initialized");
            unsafe { PostThreadMessageW(thread_id, WM_APP, WPARAM(0), LPARAM(0)) }.unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            while !owner.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            let stopped_on_destroy = owner.is_finished();
            if !stopped_on_destroy {
                unsafe { PostThreadMessageW(thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }.unwrap();
            }
            owner.join().expect("focus-class owner did not panic");
            assert!(
                stopped_on_destroy,
                "destroying {name} did not terminate its message loop"
            );
        }
    }
}
