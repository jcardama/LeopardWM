//! Strip layout of the overview: the whole desktop zoomed out as one piece.
//!
//! One opaque window covers the work area and shows DWM thumbnails of the
//! wallpaper and every window. The daemon supplies a [`StripModel`] whenever
//! its state changes; the overlay only moves the camera and reports input
//! through [`OverviewEvent`]. It keeps no selection of its own.

mod camera;
mod input;
mod lifecycle;
mod picture;
mod thumbnails;
mod wheel;
mod window;

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard};

use leopardwm_core_layout::{Easing, Rect, WindowId};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, PostThreadMessageW};

use self::lifecycle::{Closer, Lifecycle};
use self::window::{Command, WM_STRIP_COMMAND, WM_STRIP_QUIT};
use crate::border::BorderPosition;
use crate::overview::{release_input_session, OverviewEvent, INPUT_SESSION};
use crate::tab_strip::{TabLabel, TabStripColors};
use crate::Win32Error;

/// One window on the strip.
#[derive(Debug, Clone, PartialEq)]
pub struct StripWindow {
    pub window_id: u64,
    /// Where the window sits while its workspace is on screen, relative to
    /// the work area. Scrolled-out columns lie outside the work area.
    pub rect: Rect,
    pub focused: bool,
    /// The tab strip above it, if it is the visible tab of a tabbed column.
    pub tab_strip: Option<Arc<StripTabs>>,
}

/// The tab strip of a tabbed column, as wide as the window below it. Lengths
/// are physical pixels at desktop zoom.
#[derive(Debug, Clone, PartialEq)]
pub struct StripTabs {
    /// Left to right, never empty.
    pub tabs: Vec<StripTab>,
    /// Index into `tabs`.
    pub active: usize,
    pub height: i32,
    /// Distance to the window below.
    pub gap: i32,
    pub colors: TabStripColors,
    /// DPI scale of the monitor.
    pub scale_factor: f64,
}

/// One window of a tabbed column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StripTab {
    pub window_id: u64,
    pub label: TabLabel,
}

/// One workspace, the size of the work area.
#[derive(Debug, Clone, PartialEq)]
pub struct StripWorkspace {
    pub workspace_index: usize,
    /// Display label for the workspace (for example `"1"` or `"1 web"`).
    pub label: String,
    /// Back to front.
    pub windows: Vec<StripWindow>,
}

/// Frame around the focused window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StripBorder {
    /// COLORREF byte order (0x00BBGGRR).
    pub color_bgr: u32,
    /// Physical pixels at desktop zoom; it scales with the camera. 0 draws
    /// no border.
    pub width: u32,
    /// Which side of the window's edge the frame lies on, as on the desktop.
    pub position: BorderPosition,
    /// Radius of the window's corners, in physical pixels at desktop zoom.
    pub corner_radius: f32,
}

/// Everything the overlay shows, as the daemon wants it to end up.
#[derive(Debug, Clone, PartialEq)]
pub struct StripModel {
    /// Size of a workspace in the open overview, relative to the work area.
    pub zoom: f64,
    /// COLORREF byte order (0x00BBGGRR).
    pub backdrop_bgr: u32,
    /// Background alpha only; 255 preserves the original opaque backdrop.
    pub background_opacity: u8,
    /// `None` when the focus border is turned off.
    pub border: Option<StripBorder>,
    /// Duration of the open and close zoom; 0 snaps.
    pub zoom_ms: u32,
    /// Duration of moves within the active workspace; 0 snaps.
    pub scroll_ms: u32,
    /// Duration of a move that changes the active workspace; 0 snaps.
    pub switch_ms: u32,
    pub easing: Easing,
    /// `workspace_index` of the workspace the camera centers.
    pub active_workspace: usize,
    /// Top to bottom.
    pub workspaces: Vec<StripWorkspace>,
}

/// Set while the strip overview takes input.
static OPEN: AtomicBool = AtomicBool::new(false);

/// Whether the strip overview is open and turns the wheel into steps itself.
pub(crate) fn takes_wheel() -> bool {
    OPEN.load(Ordering::Relaxed)
}

#[cfg(test)]
pub(crate) fn set_open_for_test(open: bool) {
    OPEN.store(open, Ordering::SeqCst);
}

/// The lifecycle, shared by the daemon and the overlay thread. Its lock is only
/// ever held for a few field accesses, never across a Win32 call. The input
/// session changes under the same lock, so a close that one side begins cannot
/// end the session of a `show` on the other.
struct Shared(Mutex<Lifecycle>);

impl Shared {
    fn lifecycle(&self) -> MutexGuard<'_, Lifecycle> {
        self.0.lock().unwrap_or_else(crate::recover_poisoned_mutex)
    }

    fn open(&self, hwnd: isize) -> u64 {
        let mut lifecycle = self.lifecycle();
        INPUT_SESSION.acquire(hwnd);
        OPEN.store(true, Ordering::Relaxed);
        lifecycle.open()
    }

    fn is_open_cycle(&self, cycle: u64) -> bool {
        let lifecycle = self.lifecycle();
        lifecycle.is_open() && lifecycle.cycle() == cycle
    }

    /// See [`Lifecycle::begin_close`].
    fn begin_close(&self, cycle: u64, closer: Closer) -> bool {
        let mut lifecycle = self.lifecycle();
        let begins = lifecycle.begin_close(cycle, closer);
        if begins {
            release_input_session();
            OPEN.store(false, Ordering::Relaxed);
        }
        begins
    }

    fn finish_close(&self, cycle: u64) -> Option<OverviewEvent> {
        self.lifecycle().finish_close(cycle)
    }
}

/// The strip overview window. The daemon owns at most one.
///
/// Apart from creating and dropping it, nothing waits for the overlay thread:
/// each method records what was asked for and hands it over, so it may be
/// called under the daemon's state lock.
pub struct StripOverlay {
    hwnd: isize,
    /// For waking the thread if posting to its window fails.
    thread_id: u32,
    commands: mpsc::Sender<Command>,
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl StripOverlay {
    /// Create the overlay on a background thread. `event_tx` receives an
    /// [`OverviewEvent`] for every user action.
    #[cfg_attr(test, allow(unused_variables))] // the cfg(test) panic makes the param unused
    pub fn new(event_tx: mpsc::Sender<OverviewEvent>) -> Result<Self, Win32Error> {
        #[cfg(test)]
        panic!("StripOverlay::new spawns a top-level interactive window; gate the call behind cfg(test)");
        #[allow(unreachable_code)]
        {
            let (ready_tx, ready_rx) = mpsc::channel();
            let (commands, command_rx) = mpsc::channel();
            let shared = Arc::new(Shared(Mutex::new(Lifecycle::new())));
            let thread_shared = Arc::clone(&shared);
            let thread = std::thread::Builder::new()
                .name("overview-strip".into())
                .spawn(move || window::run(ready_tx, command_rx, event_tx, thread_shared))
                .map_err(|error| {
                    Win32Error::HookInstallFailed(format!("StripOverlay thread: {error}"))
                })?;
            let (hwnd, thread_id) = ready_rx.recv().unwrap_or_else(|_| {
                Err(Win32Error::HookInstallFailed(
                    "StripOverlay init failed".into(),
                ))
            })?;
            Ok(Self {
                hwnd,
                thread_id,
                commands,
                shared,
                thread: Some(thread),
            })
        }
    }

    /// Cover `work_area` (screen coordinates), zoom out to `model` and take
    /// the foreground.
    pub fn show(&self, work_area: Rect, model: StripModel) {
        let cycle = self.shared.open(self.hwnd);
        self.send(Command::Show {
            cycle,
            work_area,
            model,
        });
    }

    /// Move the camera and windows to `model`. No-op while hidden or closing.
    pub fn update_model(&self, model: StripModel) {
        let cycle = {
            let lifecycle = self.shared.lifecycle();
            if !lifecycle.is_open() {
                return;
            }
            lifecycle.cycle()
        };
        self.send(Command::Update { cycle, model });
    }

    /// Hide at once, cutting short a zoom that is running. The window is gone
    /// when the event that ends the close arrives, as for [`Self::hide_animated`].
    pub fn hide(&self) {
        let cycle = {
            let lifecycle = self.shared.lifecycle();
            if lifecycle.is_hidden() {
                return;
            }
            lifecycle.cycle()
        };
        self.shared.begin_close(cycle, Closer::Daemon);
        self.send(Command::Hide { cycle });
    }

    /// Zoom back in to the active workspace, then hide. Does not block.
    pub fn hide_animated(&self) {
        let cycle = self.shared.lifecycle().cycle();
        if self.shared.begin_close(cycle, Closer::Daemon) {
            self.send(Command::Close { cycle });
        }
    }

    /// The overlay window, which holds the foreground while the overview is open.
    pub fn window_id(&self) -> WindowId {
        self.hwnd as WindowId
    }

    /// Whether the overlay is hidden or zooming back in.
    pub fn is_closing(&self) -> bool {
        !self.shared.lifecycle().is_open()
    }

    /// Whether the overlay is on screen, including while it zooms back in.
    pub fn is_visible_or_closing(&self) -> bool {
        !self.shared.lifecycle().is_hidden()
    }

    /// Whether `cycle` is the current open/close cycle.
    pub fn is_current_cycle(&self, cycle: u64) -> bool {
        self.shared.lifecycle().cycle() == cycle
    }

    fn send(&self, command: Command) {
        if self.commands.send(command).is_err() {
            tracing::warn!("Overview overlay thread is gone");
            return;
        }
        let hwnd = HWND(self.hwnd as *mut c_void);
        crate::window_ops::record_post_message("overview_strip::command", hwnd);
        if let Err(error) =
            unsafe { PostMessageW(Some(hwnd), WM_STRIP_COMMAND, WPARAM(0), LPARAM(0)) }
        {
            tracing::warn!("Failed to wake the overview overlay: {error}");
        }
    }
}

impl Drop for StripOverlay {
    fn drop(&mut self) {
        let cycle = self.shared.lifecycle().cycle();
        self.shared.begin_close(cycle, Closer::Daemon);
        let hwnd = HWND(self.hwnd as *mut c_void);
        crate::window_ops::record_post_message("overview_strip::drop_quit", hwnd);
        unsafe {
            if PostMessageW(Some(hwnd), WM_STRIP_QUIT, WPARAM(0), LPARAM(0)).is_err() {
                let _ = PostThreadMessageW(self.thread_id, WM_STRIP_QUIT, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
