//! The overlay window and the thread that owns it.
//!
//! The thread keeps everything about what is on screen to itself and takes
//! orders from the daemon as [`Command`]s. All posted messages are handled in
//! the message loop. Windows also calls the window procedure from inside other
//! Win32 calls, so that one only touches [`ON_SCREEN`] and posts the rest.

use std::cell::Cell;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use leopardwm_core_layout::{Rect, WindowId};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, UpdateWindow,
    PAINTSTRUCT,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::camera::Scene;
use super::input::{click_event, key_outcome, wheel_events, wheel_motion, Context, KeyOutcome};
use super::lifecycle::Closer;
use super::thumbnails::{monitor_scale_factor, Thumbnails};
use super::wheel::Wheel;
use super::{Shared, StripModel};
use crate::floating_topmost::{is_topmost, z_order};
use crate::overview::{decode_input, InputKey, OverviewEvent, INPUT_SESSION, WM_OVERVIEW_NAVIGATE};
use crate::Win32Error;

const CLASS: PCWSTR = w!("LeopardWMOverviewStrip");

/// Leaves the message loop, which `WM_QUIT` does not do when posted to a window.
pub(super) const WM_STRIP_QUIT: u32 = WM_USER + 20;
/// Commands are waiting in the channel.
pub(super) const WM_STRIP_COMMAND: u32 = WM_USER + 21;
/// The user went elsewhere during the cycle in WPARAM.
const WM_STRIP_DISMISS: u32 = WM_USER + 22;
/// Something asked the window to close during the cycle in WPARAM.
const WM_STRIP_CLOSE: u32 = WM_USER + 23;

/// `MK_SHIFT`, set in a wheel message while Shift is held.
const WHEEL_SHIFT: usize = 0x4;

/// Orders from the daemon, each for the cycle it was given in.
pub(super) enum Command {
    Show {
        cycle: u64,
        work_area: Rect,
        model: StripModel,
    },
    Update {
        cycle: u64,
        model: StripModel,
    },
    Close {
        cycle: u64,
    },
    Hide {
        cycle: u64,
    },
}

/// What the callbacks from Windows need to know.
#[derive(Clone, Copy)]
struct OnScreen {
    hwnd: HWND,
    cycle: u64,
    /// `None` while hidden.
    work_area: Option<Rect>,
    backdrop_bgr: u32,
}

thread_local! {
    static ON_SCREEN: Cell<OnScreen> = const {
        Cell::new(OnScreen {
            hwnd: HWND(std::ptr::null_mut()),
            cycle: 0,
            work_area: None,
            backdrop_bgr: 0,
        })
    };
}

/// Body of the overlay thread. Reports the window and the thread id, or why
/// there is no window, through `ready`.
pub(super) fn run(
    ready: mpsc::Sender<Result<(isize, u32), Win32Error>>,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<OverviewEvent>,
    shared: Arc<Shared>,
) {
    let hwnd = match unsafe { create_window() } {
        Ok(hwnd) => hwnd,
        Err(error) => {
            let _ = ready.send(Err(Win32Error::HookInstallFailed(format!(
                "StripOverlay: {error}"
            ))));
            return;
        }
    };
    crate::set_dwm_transitions_disabled(hwnd.0 as u64, true);
    let foreground_hook = unsafe {
        SetWinEventHook(
            EVENT_SYSTEM_FOREGROUND,
            EVENT_SYSTEM_FOREGROUND,
            None,
            Some(foreground_changed),
            0,
            0,
            WINEVENT_OUTOFCONTEXT,
        )
    };
    if foreground_hook.is_invalid() {
        tracing::warn!("The overview will not notice when another window takes the foreground");
    }
    let _ = ready.send(Ok((hwnd.0 as isize, unsafe { GetCurrentThreadId() })));
    let mut overlay = Overlay {
        hwnd,
        commands,
        events,
        shared,
        thumbnails: Thumbnails::new(hwnd.0 as isize),
        view: None,
    };
    overlay.run_message_loop();
    overlay.take_down();
    unsafe {
        let _ = UnhookWinEvent(foreground_hook);
        let _ = DestroyWindow(hwnd);
        let _ = UnregisterClassW(CLASS, None);
    }
}

unsafe fn create_window() -> windows::core::Result<HWND> {
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        lpszClassName: CLASS,
        hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
        ..Default::default()
    };
    RegisterClassW(&class);
    CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
        CLASS,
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
}

/// One open/close cycle on screen.
struct View {
    cycle: u64,
    scene: Scene,
    wheel: Wheel,
    focused_window: Option<u64>,
    closing: bool,
    /// Whether the scene still has to be drawn at rest.
    moving: bool,
    /// Present while the open or close zoom runs.
    timing: Option<ZoomTiming>,
}

struct ZoomTiming {
    frames: u32,
    slowest: Duration,
    last_frame: Instant,
}

impl ZoomTiming {
    fn start(now: Instant) -> Self {
        Self {
            frames: 0,
            slowest: Duration::ZERO,
            last_frame: now,
        }
    }

    fn count(&mut self, now: Instant) {
        self.frames += 1;
        self.slowest = self.slowest.max(now - self.last_frame);
        self.last_frame = now;
    }
}

struct Overlay {
    hwnd: HWND,
    commands: mpsc::Receiver<Command>,
    events: mpsc::Sender<OverviewEvent>,
    shared: Arc<Shared>,
    thumbnails: Thumbnails,
    /// `None` while hidden.
    view: Option<View>,
}

impl Overlay {
    fn run_message_loop(&mut self) {
        let mut msg = MSG::default();
        loop {
            if self.view.as_ref().is_some_and(|view| view.moving) {
                while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                    if msg.message == WM_STRIP_QUIT {
                        return;
                    }
                    self.handle(&msg);
                }
                self.draw_frame();
            } else {
                let received = unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0;
                if !received || msg.message == WM_STRIP_QUIT {
                    return;
                }
                self.handle(&msg);
            }
        }
    }

    fn handle(&mut self, msg: &MSG) {
        match msg.message {
            WM_STRIP_COMMAND => {
                while let Ok(command) = self.commands.try_recv() {
                    self.obey(command);
                }
            }
            WM_STRIP_CLOSE => {
                let cycle = msg.wParam.0 as u64;
                if self.input_context().is_some_and(|open| open.cycle == cycle) {
                    self.send(OverviewEvent::Close { cycle });
                }
            }
            WM_STRIP_DISMISS => {
                let cycle = msg.wParam.0 as u64;
                if self.shared.begin_close(cycle, Closer::Overlay) {
                    self.zoom_in();
                }
            }
            WM_OVERVIEW_NAVIGATE => {
                let (target, key) = decode_input(msg.hwnd, msg.wParam, msg.lParam);
                if let Some(key) = INPUT_SESSION.posted_key(true, target, key) {
                    self.press(key);
                }
            }
            WM_KEYDOWN => {
                if !self.press(InputKey::from(msg.wParam.0 as u16)) {
                    dispatch(msg);
                }
            }
            WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
                let (x, y) = (low_word(msg.lParam.0), high_word(msg.lParam.0));
                self.click(x, y, msg.message == WM_MBUTTONDOWN);
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let horizontal = msg.message == WM_MOUSEHWHEEL;
                let shift = msg.wParam.0 & WHEEL_SHIFT != 0;
                self.turn_wheel(horizontal, shift, high_word(msg.wParam.0 as isize));
            }
            _ => dispatch(msg),
        }
    }

    fn obey(&mut self, command: Command) {
        match command {
            Command::Show {
                cycle,
                work_area,
                model,
            } => {
                if self.shared.is_open_cycle(cycle) {
                    self.show(cycle, work_area, &model);
                } else {
                    // Closed again already; the command for that follows.
                    self.take_down();
                }
            }
            Command::Update { cycle, model } => self.update(cycle, &model),
            Command::Close { cycle } => {
                if self.view.as_ref().is_some_and(|view| view.cycle == cycle) {
                    self.zoom_in();
                } else {
                    self.finish_close(cycle);
                }
            }
            Command::Hide { cycle } => self.finish_close(cycle),
        }
    }

    fn show(&mut self, cycle: u64, work_area: Rect, model: &StripModel) {
        // Still there if the last close has not finished, to carry on from.
        let earlier = self.view.take().map(|view| view.scene);
        let earlier = earlier.filter(|_| ON_SCREEN.get().work_area == Some(work_area));
        let scale_factor = monitor_scale_factor(work_area);
        let scene_at = |now| match earlier.clone() {
            Some(mut scene) => {
                scene.reopen(model, scale_factor, now);
                scene
            }
            None => Scene::open(work_area.width, work_area.height, scale_factor, model, now),
        };
        ON_SCREEN.set(OnScreen {
            hwnd: self.hwnd,
            cycle,
            work_area: None,
            backdrop_bgr: model.backdrop_bgr,
        });
        // Thumbnails are in place before the window shows, so that its first
        // composited frame looks like the desktop it covers.
        let now = Instant::now();
        let start = scene_at(now).frame(now);
        self.thumbnails.open(work_area);
        self.thumbnails.draw(&start);
        self.put_on_screen(work_area, model);
        wait_for_vsync();

        // Only now, so that the setup does not eat into the zoom.
        let now = Instant::now();
        self.view = Some(View {
            cycle,
            scene: scene_at(now),
            wheel: Wheel::default(),
            focused_window: focused_window(model),
            closing: false,
            moving: true,
            timing: Some(ZoomTiming::start(now)),
        });
    }

    fn put_on_screen(&self, work_area: Rect, model: &StripModel) {
        // Taking the foreground below would raise the overlay to the top.
        let flags = SWP_SHOWWINDOW | SWP_NOACTIVATE;
        let place_behind = |window_above| {
            crate::window_ops::record_set_window_pos("overview_strip::show", self.hwnd, flags);
            unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(window_above),
                    work_area.x,
                    work_area.y,
                    work_area.width,
                    work_area.height,
                    flags,
                )
            }
        };
        // Fails if that window is gone by now.
        if place_behind(self.window_above(model)).is_err() {
            if let Err(error) = place_behind(HWND_TOPMOST) {
                tracing::warn!("Failed to show the overview: {error}");
            }
        }
        unsafe {
            // From here on the window procedure keeps it there.
            ON_SCREEN.set(OnScreen {
                work_area: Some(work_area),
                ..ON_SCREEN.get()
            });
            // The backdrop color may have changed since the last time.
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            let _ = UpdateWindow(self.hwnd);
        }
        // With the platform helper's focus-stealing fallbacks, so that keys
        // arrive without a click.
        let granted = match crate::set_foreground_window(self.hwnd.0 as u64) {
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!("Overview was denied the foreground");
                false
            }
            Err(error) => {
                tracing::warn!("Overview could not take the foreground: {error}");
                false
            }
        };
        let actual_fg = unsafe { GetForegroundWindow().0 as isize };
        if !foreground_acquired(granted, actual_fg, self.hwnd.0 as isize) {
            // Do not leave the strip blocking input without keyboard focus or
            // steal focus from an interrupter.
            post_for_this_cycle(WM_STRIP_DISMISS);
            return;
        }
        // Windows sends no WM_ACTIVATE, which does this otherwise, if the
        // overlay was still this thread's active window.
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// The window the overlay goes behind, see [`stack_behind`].
    fn window_above(&self, model: &StripModel) -> HWND {
        let windows = z_order().into_iter().map(|window_id| {
            let topmost = is_topmost(HWND(window_id as usize as *mut _));
            (window_id, topmost)
        });
        stack_behind(windows, self.hwnd.0 as usize as WindowId, model)
            .map_or(HWND_TOPMOST, |window_id| HWND(window_id as usize as *mut _))
    }

    fn update(&mut self, cycle: u64, model: &StripModel) {
        let Some(view) = self
            .view
            .as_mut()
            .filter(|view| view.cycle == cycle && !view.closing)
        else {
            return;
        };
        view.scene.update(model, Instant::now());
        view.focused_window = focused_window(model);
        view.moving = true;
        self.thumbnails.measure();
        let on_screen = ON_SCREEN.get();
        if on_screen.backdrop_bgr != model.backdrop_bgr {
            ON_SCREEN.set(OnScreen {
                backdrop_bgr: model.backdrop_bgr,
                ..on_screen
            });
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    /// Start the closing zoom. The close itself has been recorded already.
    fn zoom_in(&mut self) {
        let Some(view) = &mut self.view else {
            return;
        };
        let now = Instant::now();
        view.scene.close(now);
        view.closing = true;
        view.moving = true;
        view.timing = Some(ZoomTiming::start(now));
        self.thumbnails.measure();
    }

    fn draw_frame(&mut self) {
        let Some(view) = &mut self.view else {
            return;
        };
        let now = Instant::now();
        self.thumbnails.draw(&view.scene.frame(now));
        wait_for_vsync();
        if let Some(timing) = &mut view.timing {
            timing.count(now);
        }
        if !view.scene.is_settled(now) {
            return;
        }
        view.moving = false;
        if let Some(timing) = view.timing.take() {
            tracing::debug!(
                "strip overview zoom finished: {} after {} frames, slowest {:.1}ms",
                if view.closing { "Closing" } else { "Opening" },
                timing.frames,
                timing.slowest.as_secs_f64() * 1000.0
            );
        }
        if view.closing {
            let cycle = view.cycle;
            self.finish_close(cycle);
            return;
        }
        // Windows may have reached their final size only during the motion.
        self.thumbnails.measure();
        self.thumbnails.draw(&view.scene.frame(now));
    }

    /// Hide, then report it. Until the window is gone the lifecycle reads
    /// "closing", so the daemon keeps floating windows out of the overlay's way.
    fn finish_close(&mut self, cycle: u64) {
        self.take_down();
        if let Some(event) = self.shared.finish_close(cycle) {
            self.send(event);
        }
    }

    fn take_down(&mut self) {
        if self.view.take().is_none() {
            return;
        }
        ON_SCREEN.set(OnScreen {
            work_area: None,
            ..ON_SCREEN.get()
        });
        crate::window_ops::record_show_window("overview_strip::hide", self.hwnd);
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.thumbnails.clear();
    }

    /// `None` while hidden or closing, when input is ignored. The input
    /// session ends as soon as either side begins a close.
    fn input_context(&self) -> Option<Context> {
        let view = self.view.as_ref().filter(|view| !view.closing)?;
        Some(Context {
            cycle: view.cycle,
            generation: INPUT_SESSION.target()?.generation,
            focused_window: view.focused_window,
        })
    }

    /// Returns false for a key the overview has no use for.
    fn press(&self, key: InputKey) -> bool {
        let current_binding = crate::keyboard_hook::current_binding_generation();
        match key_outcome(key, self.input_context(), current_binding) {
            KeyOutcome::Pass => return false,
            KeyOutcome::Swallow => {}
            KeyOutcome::Event(event) => self.send(event),
        }
        true
    }

    fn click(&self, x: i32, y: i32, middle: bool) {
        let (Some(context), Some(view)) = (self.input_context(), &self.view) else {
            return;
        };
        let hit = view.scene.hit_test(x, y, Instant::now());
        if let Some(event) = click_event(hit, middle, context.cycle) {
            self.send(event);
        }
    }

    fn turn_wheel(&mut self, horizontal: bool, shift: bool, delta: i32) {
        let (Some(context), Some(view)) = (self.input_context(), &mut self.view) else {
            return;
        };
        let (axis, delta) = wheel_motion(horizontal, shift, delta);
        let steps = view.wheel.feed(axis, delta, Instant::now());
        for event in wheel_events(axis, steps, context.generation) {
            self.send(event);
        }
    }

    fn send(&self, event: OverviewEvent) {
        // Fails only when the daemon is shutting down.
        let _ = self.events.send(event);
    }
}

/// Which of `windows`, (id, always on top) front to back, the overlay goes
/// directly behind. That puts it above all windows it shows but, where
/// possible, below other always-on-top ones: a bar may reach into the work area.
/// `None` when it goes in front of everything.
fn stack_behind(
    windows: impl IntoIterator<Item = (WindowId, bool)>,
    overlay: WindowId,
    model: &StripModel,
) -> Option<WindowId> {
    let is_shown = |window_id| {
        let mut shown = model.workspaces.iter().flat_map(|w| &w.windows);
        shown.any(|window| window.window_id == window_id)
    };
    windows
        .into_iter()
        .filter(|&(window_id, _)| window_id != overlay)
        .take_while(|&(window_id, topmost)| topmost && !is_shown(window_id))
        .last()
        .map(|(window_id, _)| window_id)
}

fn focused_window(model: &StripModel) -> Option<u64> {
    model
        .workspaces
        .iter()
        .flat_map(|workspace| &workspace.windows)
        .find(|window| window.focused)
        .map(|window| window.window_id)
}

/// Hand a message on to the window procedure.
fn dispatch(msg: &MSG) {
    unsafe {
        DispatchMessageW(msg);
    }
}

/// Return once DWM has composited what was submitted so far.
fn wait_for_vsync() {
    if unsafe { DwmFlush() }.is_err() {
        // No composition to wait for; do not spin.
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// The signed 16-bit halves that mouse messages pack coordinates and deltas in.
fn low_word(param: isize) -> i32 {
    i32::from(param as i16)
}

fn foreground_acquired(granted: bool, actual_foreground: isize, own_hwnd: isize) -> bool {
    granted || (own_hwnd != 0 && actual_foreground == own_hwnd)
}

fn high_word(param: isize) -> i32 {
    i32::from((param >> 16) as i16)
}

/// Ask the message loop to close because the user went elsewhere.
fn post_for_this_cycle(message: u32) {
    let OnScreen { hwnd, cycle, .. } = ON_SCREEN.get();
    crate::window_ops::record_post_message("overview_strip::end_cycle", hwnd);
    // The cycle tells a late one apart from one meant for the next cycle.
    let cycle = WPARAM(cycle as usize);
    if let Err(error) = unsafe { PostMessageW(Some(hwnd), message, cycle, LPARAM(0)) } {
        tracing::warn!("Failed to post the end of the overview: {error}");
    }
}

/// WM_KILLFOCUS is not enough: it gets lost when a program attaches to this
/// thread's input to take the foreground.
unsafe extern "system" fn foreground_changed(
    _hook: HWINEVENTHOOK,
    _event: u32,
    _hwnd: HWND,
    _object: i32,
    _child: i32,
    _thread: u32,
    _time: u32,
) {
    let on_screen = ON_SCREEN.get();
    // The event may be about a window that has lost the foreground again.
    let foreground = GetForegroundWindow();
    if on_screen.work_area.is_some() && !foreground.is_invalid() && foreground != on_screen.hwnd {
        post_for_this_cycle(WM_STRIP_DISMISS);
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
        WM_ACTIVATE => {
            if wparam.0 & 0xFFFF != WA_INACTIVE as usize {
                let _ = SetFocus(Some(hwnd));
            }
            LRESULT(0)
        }
        // Alt+F4 would otherwise destroy the window.
        WM_CLOSE => {
            post_for_this_cycle(WM_STRIP_CLOSE);
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1), // WM_PAINT covers everything
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut paint);
            // Stay opaque under the wallpaper thumbnail so its failure cannot
            // expose the original full-size application windows.
            let brush = CreateSolidBrush(COLORREF(ON_SCREEN.get().backdrop_bgr));
            FillRect(hdc, &paint.rcPaint, brush);
            let _ = DeleteObject(brush.into());
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGING => {
            // Pin the overlay where it was shown: a third-party Alt-drag tool
            // (e.g. AltSnap) could otherwise move it, and activating it would
            // raise it over the bars. The system ignores these coordinates for
            // SWP_NOMOVE/NOSIZE callers.
            // SAFETY: LPARAM of this message is a WINDOWPOS that is ours to
            // change until we return.
            let position = (lparam.0 as *mut WINDOWPOS).as_mut();
            if let (Some(area), Some(position)) = (ON_SCREEN.get().work_area, position) {
                position.x = area.x;
                position.y = area.y;
                position.cx = area.width;
                position.cy = area.height;
                position.flags |= SWP_NOZORDER;
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{StripWindow, StripWorkspace};
    use super::*;
    use leopardwm_core_layout::Easing;

    const OVERLAY: WindowId = 9;

    /// The strip shows windows 1 and 2, on different workspaces.
    fn model() -> StripModel {
        let workspace = |workspace_index, window_id| StripWorkspace {
            workspace_index,
            label: (workspace_index + 1).to_string(),
            windows: vec![StripWindow {
                window_id,
                rect: Rect::new(0, 0, 100, 100),
                focused: false,
                tab_strip: None,
            }],
        };
        StripModel {
            zoom: 0.5,
            backdrop_bgr: 0,
            background_opacity: 255,
            border: None,
            zoom_ms: 0,
            scroll_ms: 0,
            switch_ms: 0,
            easing: Easing::Linear,
            active_workspace: 0,
            workspaces: vec![workspace(0, 1), workspace(1, 2)],
        }
    }

    #[test]
    fn overlay_goes_behind_bars_but_in_front_of_what_it_shows() {
        let behind =
            |windows: &[(WindowId, bool)]| stack_behind(windows.iter().copied(), OVERLAY, &model());
        assert_eq!(behind(&[(7, true), (8, true), (1, false)]), Some(8));
        // Wherever the overlay itself is now.
        assert_eq!(behind(&[(OVERLAY, true), (7, true), (1, false)]), Some(7));
        assert_eq!(behind(&[(7, true), (OVERLAY, true), (1, false)]), Some(7));
        // An always-on-top window it shows has to be covered, on any workspace.
        assert_eq!(behind(&[(7, true), (2, true), (8, true)]), Some(7));
        assert_eq!(behind(&[(2, true), (7, true)]), None);
        assert_eq!(behind(&[(1, false), (2, false)]), None);
        assert_eq!(behind(&[]), None);
    }

    #[test]
    fn denied_foreground_dismisses_unless_actually_foreground() {
        assert!(foreground_acquired(true, 0, 9));
        assert!(foreground_acquired(false, 9, 9));
        assert!(!foreground_acquired(false, 7, 9));
        assert!(!foreground_acquired(false, 0, 9));
        assert!(!foreground_acquired(false, 0, 0));
    }
}

#[cfg(test)]
mod native_hit_tests {
    use super::*;
    use std::ffi::c_void;
    use windows::Win32::Foundation::POINT;

    unsafe extern "system" fn underlay_proc(
        hwnd: HWND,
        msg: u32,
        wp: WPARAM,
        lp: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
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
    struct Desktop(*mut c_void, *mut c_void);
    impl Drop for Desktop {
        fn drop(&mut self) {
            unsafe {
                let _ = SetThreadDesktop(self.0);
                let _ = CloseDesktop(self.1);
            }
        }
    }
    struct Window(HWND);
    impl Drop for Window {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    #[test]
    fn transparent_background_keeps_native_hit_target() {
        std::thread::spawn(|| unsafe {
            let name: Vec<u16> = format!("LeopardWM-hit-test-{}", std::process::id())
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let original = GetThreadDesktop(GetCurrentThreadId());
            let desktop = CreateDesktopW(
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0x1000_0000,
                std::ptr::null(),
            );
            assert!(!desktop.is_null());
            assert_ne!(SetThreadDesktop(desktop), 0);
            let _desktop = Desktop(original, desktop);
            let class = w!("LeopardWMHitTestUnderlay");
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(underlay_proc),
                lpszClassName: class,
                ..Default::default()
            });
            let underlay = Window(
                CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class,
                    None,
                    WS_POPUP,
                    20,
                    20,
                    300,
                    200,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            );
            let overlay = Window(create_window().unwrap());
            SetWindowPos(
                underlay.0,
                Some(HWND_TOP),
                20,
                20,
                300,
                200,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            )
            .unwrap();
            SetWindowPos(
                overlay.0,
                Some(HWND_TOPMOST),
                20,
                20,
                300,
                200,
                SWP_SHOWWINDOW | SWP_NOACTIVATE,
            )
            .unwrap();
            let point = POINT { x: 170, y: 120 };
            let area = Rect::new(20, 20, 300, 200);
            ON_SCREEN.set(OnScreen {
                hwnd: overlay.0,
                cycle: 1,
                work_area: Some(area),
                backdrop_bgr: 0,
            });
            let mut thumbnails = Thumbnails::new(overlay.0 .0 as isize);
            thumbnails.open(area);
            let mut model = StripModel {
                zoom: 0.5,
                backdrop_bgr: 0,
                background_opacity: 0,
                border: None,
                zoom_ms: 0,
                scroll_ms: 0,
                switch_ms: 0,
                easing: leopardwm_core_layout::Easing::Linear,
                active_workspace: 0,
                workspaces: vec![],
            };
            for opacity in [0, 50, 255] {
                model.background_opacity = opacity;
                let now = Instant::now();
                let scene = Scene::open(area.width, area.height, 1.0, &model, now);
                thumbnails.draw(&scene.frame(now));
                let _ = InvalidateRect(Some(overlay.0), None, false);
                let _ = UpdateWindow(overlay.0);
                wait_for_vsync();
                assert_eq!(WindowFromPoint(point), overlay.0, "opacity {opacity}");
                let packed = ((point.y as isize) << 16) | (point.x as isize & 0xffff);
                assert_eq!(
                    SendMessageW(
                        overlay.0,
                        WM_NCHITTEST,
                        Some(WPARAM(0)),
                        Some(LPARAM(packed))
                    )
                    .0,
                    HTCLIENT as isize
                );
            }
            thumbnails.clear();
            ON_SCREEN.set(OnScreen {
                hwnd: HWND(std::ptr::null_mut()),
                cycle: 0,
                work_area: None,
                backdrop_bgr: 0,
            });
            // A genuinely transparent layered host should let Windows pick
            // the fixture underneath, proving the probe can detect the bug.
            let style = GetWindowLongPtrW(overlay.0, GWL_EXSTYLE);
            SetWindowLongPtrW(overlay.0, GWL_EXSTYLE, style | WS_EX_LAYERED.0 as isize);
            SetLayeredWindowAttributes(overlay.0, COLORREF(0), 0, LWA_ALPHA).unwrap();
            wait_for_vsync();
            assert_eq!(WindowFromPoint(point), underlay.0, "zero-alpha control");
        })
        .join()
        .unwrap();
    }
}
