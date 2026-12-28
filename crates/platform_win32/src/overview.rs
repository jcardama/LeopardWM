//! Interactive overview of the focused monitor's non-empty workspaces.
//!
//! A background message-pump thread owns the window. The daemon supplies
//! an [`OverviewModel`] in client coordinates; the overlay draws and
//! hit-tests it, reporting intent through [`OverviewEvent`].
//!
//! The non-layered window uses undocumented `SetWindowCompositionAttribute`
//! acrylic or plain blur. Premultiplied 32bpp DIB frames reach DWM through
//! WM_PAINT and `BitBlt`, retaining surface alpha over the blurred backdrop.
//! If the accent API is unavailable or fails, `UpdateLayeredWindow` supplies
//! per-pixel alpha dimming without blur. The overlay takes the foreground
//! for keyboard input.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, LazyLock, Mutex, MutexGuard};

use leopardwm_core_layout::{Easing, Rect};
use windows::core::BOOL;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetActiveWindow, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_DOWN, VK_ESCAPE,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::border::{clamp, rounded_rect_sdf};
use crate::thumbnail::{self, ThumbnailHandle};
use crate::Win32Error;

/// User intent reported by the overlay back to the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewEvent {
    /// Activate (focus + switch to) the given window.
    ActivateWindow(u64),
    /// Switch to the given workspace index (0-based), optionally on a
    /// specific monitor when showing the overview across all monitors.
    SwitchWorkspace {
        monitor_id: Option<crate::MonitorId>,
        workspace_index: usize,
    },
    /// Close the given window; the overview stays open.
    CloseWindow(u64),
    /// Move the window one workspace. `generation` is the input session and
    /// `binding_generation` the keyboard hook's binds that mapped the key, so
    /// the daemon can tell a move a reload has since unbound from a current one.
    MoveWindow {
        window_id: u64,
        forward: bool,
        generation: u32,
        binding_generation: Option<u64>,
    },
    /// Dismiss the overview without acting (Esc, backdrop click, focus loss).
    /// The strip layout sends it only for focus loss.
    Dismissed { cycle: u64 },
    /// A daemon-requested close finished hiding the overlay. It carries no
    /// action: it wakes the daemon so it re-derives what the overlay level
    /// suppresses.
    CloseFinished,
    /// Move the focus one step; the overview stays open (strip layout). The
    /// generations mean the same as in `MoveWindow`.
    Navigate {
        direction: OverviewDirection,
        generation: u32,
        binding_generation: Option<u64>,
    },
    /// Make the workspace (0-based) active; the overview stays open (strip layout).
    FocusWorkspace(usize),
    /// Go to the previous or next workspace on the strip; the overview stays
    /// open (strip layout).
    StepWorkspace { forward: bool },
    /// Close where the focus is now (strip layout: Enter, Esc, backdrop click).
    Close { cycle: u64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewDirection {
    Left,
    Right,
    Up,
    Down,
}

impl OverviewDirection {
    fn key(self) -> u16 {
        match self {
            Self::Left => VK_LEFT.0,
            Self::Right => VK_RIGHT.0,
            Self::Up => VK_UP.0,
            Self::Down => VK_DOWN.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverviewAction {
    Navigate(OverviewDirection),
    MoveUp,
    MoveDown,
    Noop,
}

pub(crate) const OVERVIEW_MOVE_UP: u16 = 0x100;
pub(crate) const OVERVIEW_MOVE_DOWN: u16 = 0x101;
pub(crate) const OVERVIEW_NOOP: u16 = 0x102;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OverviewInput {
    /// A mapped hotkey, with the binding generation the keyboard hook decided
    /// it under.
    Action(OverviewAction, u64),
    Key(u16),
}

impl OverviewInput {
    pub(crate) fn key(self) -> u16 {
        match self {
            Self::Action(OverviewAction::Navigate(direction), _) => direction.key(),
            Self::Action(OverviewAction::MoveUp, _) => OVERVIEW_MOVE_UP,
            Self::Action(OverviewAction::MoveDown, _) => OVERVIEW_MOVE_DOWN,
            Self::Action(OverviewAction::Noop, _) => OVERVIEW_NOOP,
            Self::Key(key) => key,
        }
    }

    fn binding_generation(self) -> Option<u64> {
        match self {
            Self::Action(_, generation) => Some(generation),
            Self::Key(_) => None,
        }
    }
}

/// A key in the overlay's input queue. `binding` is the binding generation a
/// mapped hotkey was decided under; native keys carry none and are never stale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InputKey {
    pub(crate) key: u16,
    pub(crate) binding: Option<u64>,
}

impl From<u16> for InputKey {
    fn from(key: u16) -> Self {
        Self { key, binding: None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OverviewInputTarget {
    hwnd: isize,
    pub(crate) generation: u32,
}

pub(crate) struct OverviewInputSession {
    hwnd: AtomicIsize,
    generation: AtomicU32,
}

impl OverviewInputSession {
    const fn new() -> Self {
        Self {
            hwnd: AtomicIsize::new(0),
            generation: AtomicU32::new(0),
        }
    }

    pub(crate) fn acquire(&self, hwnd: isize) {
        self.hwnd.store(0, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.hwnd.store(hwnd, Ordering::SeqCst);
    }

    /// Point the session at `hwnd` unless it already targets it. Returns
    /// `true` when a new generation was started; the previous owner's pending
    /// move reply is then invalid, so callers cancel that overlay's input.
    fn acquire_if_changed(&self, hwnd: isize) -> bool {
        if self.target().is_some_and(|target| target.hwnd == hwnd) {
            return false;
        }
        self.acquire(hwnd);
        true
    }

    /// Transfer input from `expected` to `next_hwnd` only if `expected` still
    /// owns the session. Returns `Some(new_generation)` when the transfer
    /// happened, or `None` if the session was released (Overview closed) or
    /// already moved to another overlay (user picked another monitor).
    fn transfer_if_unchanged(
        &self,
        expected: OverviewInputTarget,
        next_hwnd: isize,
    ) -> Option<u32> {
        if self.target() != Some(expected) {
            return None;
        }
        self.acquire(next_hwnd);
        self.target().map(|target| target.generation)
    }

    fn release(&self) {
        self.hwnd.store(0, Ordering::SeqCst);
        self.generation.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn target(&self) -> Option<OverviewInputTarget> {
        let generation = self.generation.load(Ordering::SeqCst);
        let hwnd = self.hwnd.load(Ordering::SeqCst);
        (hwnd != 0 && generation == self.generation.load(Ordering::SeqCst))
            .then_some(OverviewInputTarget { hwnd, generation })
    }

    fn is_current(&self, generation: u32) -> bool {
        self.target()
            .is_some_and(|target| target.generation == generation)
    }

    pub(crate) fn posted_key(
        &self,
        visible: bool,
        target: OverviewInputTarget,
        key: InputKey,
    ) -> Option<InputKey> {
        (visible && self.target() == Some(target)).then_some(key)
    }
}

pub(crate) static INPUT_SESSION: OverviewInputSession = OverviewInputSession::new();

/// O(1), lock-free: the keyboard hook must never wait for overview rendering.
pub(crate) fn input_target() -> Option<OverviewInputTarget> {
    let target = INPUT_SESSION.target()?;
    foreground_input_target(target.hwnd, unsafe { GetForegroundWindow().0 as isize })?;
    Some(target)
}

pub(crate) fn foreground_input_target(hwnd: isize, foreground: isize) -> Option<isize> {
    (hwnd != 0 && foreground == hwnd).then_some(hwnd)
}

pub fn is_input_session_current(generation: u32) -> bool {
    INPUT_SESSION.is_current(generation)
}

fn release_input() {
    release_input_session();
    let states: Vec<Arc<Mutex<OverviewState>>> = OVERLAY_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .values()
        .cloned()
        .collect();
    for shared in states {
        shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cancel_pending_input();
    }
    crate::keyboard_hook::clear_overview_press_ownership();
}

pub(crate) fn release_input_session() {
    INPUT_SESSION.release();
}

/// Cancel pending keyboard moves on every overlay except `keep`. Used when
/// input switches to a different overlay: the new generation invalidates the
/// previous owner's in-flight move reply, and leaving `pending_move` set would
/// keep its arrows and Enter queued indefinitely if focus returned to it.
fn cancel_pending_input_except(keep: isize) {
    let states: Vec<(isize, Arc<Mutex<OverviewState>>)> = OVERLAY_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .map(|(&raw, shared)| (raw, Arc::clone(shared)))
        .collect();
    for (raw, shared) in states {
        if raw == keep {
            continue;
        }
        shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .cancel_pending_input();
    }
}

/// WPARAM holds the key in its low 16 bits and a mapped hotkey's binding
/// generation above them. Binding generations start at 1, so 0 marks a native
/// key. LPARAM holds the input session generation.
const BINDING_SHIFT: u32 = 16;

fn encode_input(target: OverviewInputTarget, input: OverviewInput) -> (WPARAM, LPARAM) {
    let binding = input.binding_generation().unwrap_or(0) as usize;
    (
        WPARAM(usize::from(input.key()) | (binding << BINDING_SHIFT)),
        LPARAM(target.generation as isize),
    )
}

pub(crate) fn decode_input(
    hwnd: HWND,
    wparam: WPARAM,
    lparam: LPARAM,
) -> (OverviewInputTarget, InputKey) {
    let binding = (wparam.0 >> BINDING_SHIFT) as u64;
    (
        OverviewInputTarget {
            hwnd: hwnd.0 as isize,
            generation: lparam.0 as u32,
        },
        InputKey {
            key: wparam.0 as u16,
            binding: (binding != 0).then_some(binding),
        },
    )
}

pub(crate) fn post_input(target: OverviewInputTarget, input: OverviewInput) {
    let (wparam, lparam) = encode_input(target, input);
    let hwnd = HWND(target.hwnd as *mut c_void);
    crate::window_ops::record_post_message("overview::post_input", hwnd);
    unsafe {
        if let Err(error) = PostMessageW(Some(hwnd), WM_OVERVIEW_NAVIGATE, wparam, lparam) {
            tracing::warn!("Failed to post overview input: {error}");
        }
    }
}

/// One placeholder window card. Rects are overlay client coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewCard {
    pub window_id: u64,
    pub title: String,
    /// Raw HICON as `isize` (same convention as `TabLabel::icon`): the
    /// overlay does not own the icon; the source window outlives the draw.
    pub icon: Option<isize>,
    pub rect: Rect,
    /// The window's real on-screen rect in overlay client coordinates
    /// (screen minus overlay origin), for the open/close zoom animation:
    /// the card's live DWM thumbnail glides between this and the card
    /// body. The daemon fills it for every row (all rows glide in
    /// tandem; the close animation may target any workspace).
    pub from_rect: Option<Rect>,
    /// `Some(n)` when the window is the visible tab of a tabbed column
    /// holding `n > 1` windows; the overlay draws a small count pill.
    pub tab_count: Option<usize>,
    pub selected: bool,
    /// Whether the overlay may register a live DWM thumbnail for this
    /// card's body. The daemon clears it when the window already has a
    /// thumbnail registration (ghost animation) or config says placeholder.
    pub live: bool,
    /// Whether the card body draws the cached capture-on-hide snapshot
    /// (config `render = "snapshot"`); falls back to the icon placeholder
    /// when no snapshot is cached. Mutually exclusive with `live`.
    pub snapshot: bool,
}

/// One workspace row: a rounded panel with a label strip across the top
/// and the miniaturized column strip below. Rects are overlay client
/// coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewRow {
    pub workspace_index: usize,
    pub label: String,
    pub is_active: bool,
    pub panel: Rect,
    /// Label row across the panel's top (workspace number + name).
    pub label_strip: Rect,
    /// The portion of the miniaturized strip the workspace's real viewport
    /// currently shows (scroll position marker). Zero-sized when empty.
    pub viewport: Rect,
    pub cards: Vec<OverviewCard>,
}

/// Complete display model for one overview frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverviewModel {
    /// Full client-area rect (the blurred/dimmed backdrop).
    pub backdrop: Rect,
    /// Optional backdrop tint opacity; None retains each mode's default.
    pub background_opacity: Option<u8>,
    /// Selection/active accent in COLORREF byte order (0x00BBGGRR); the
    /// daemon fills it from the configured focus-border color.
    pub accent_bgr: u32,
    /// Stroke width for the accent chrome (selected-card ring, active
    /// panel ring, viewport ring); the daemon fills it from the
    /// configured focus-border width.
    pub accent_width: u32,
    /// Open/close zoom-animation duration in milliseconds; 0 snaps
    /// instantly (daemon maps config + reduce-motion into this).
    pub anim_ms: u32,
    /// Easing curve for the zoom glide (daemon fills it from the
    /// configured `[animation] easing`).
    pub easing: Easing,
    pub rows: Vec<OverviewRow>,
}

/// Win11 default accent #0078D4 in BGR, used when no config color parses.
pub const DEFAULT_ACCENT_BGR: u32 = 0x00D4_7800;

/// Default accent stroke width (matches the default focus-border width).
pub const DEFAULT_ACCENT_WIDTH: u32 = 2;

/// Breathing room between the viewport ring and the viewport-region
/// content it encircles; the daemon inflates the ring rect by this and
/// reserves matching body insets so the ring never clips the panel.
pub const VIEWPORT_RING_PAD: i32 = 6;

/// Padding between a row panel's edge (or label strip) and the viewport
/// ring. The daemon adds [`VIEWPORT_RING_PAD`] for the body inset.
pub const PANEL_INNER_PAD: i32 = 10;

impl Default for OverviewModel {
    fn default() -> Self {
        Self {
            backdrop: Rect::new(0, 0, 0, 0),
            background_opacity: None,
            accent_bgr: DEFAULT_ACCENT_BGR,
            accent_width: DEFAULT_ACCENT_WIDTH,
            anim_ms: 0,
            easing: Easing::default(),
            rows: Vec::new(),
        }
    }
}

// Palette (COLORREF byte order: 0x00BBGGRR).
const BACKDROP_BG: u32 = 0x001A1A1A;
const PANEL_BG: u32 = 0x00262626;
const PANEL_ACTIVE_BG: u32 = 0x00303030;
const LABEL_STRIP_BG: u32 = 0x001E1E1E;
const LABEL_STRIP_ACTIVE_BG: u32 = 0x00262626;
const PANEL_BORDER: u32 = 0x003A3A3A;
const CARD_BG: u32 = 0x003C3C3C;
const CARD_HOVER_BG: u32 = 0x004A4A4A;
const CARD_TITLE_BG: u32 = 0x002E2E2E;
/// Hovered title strip: DWM composites live thumbnails over the card
/// BODY, so the hover highlight must also show on the (uncovered) strip.
const CARD_TITLE_HOVER_BG: u32 = 0x003C3C3C;
const CARD_BORDER: u32 = 0x00585858;
const TEXT_PRIMARY: u32 = 0x00E6E6E6;
const TEXT_SECONDARY: u32 = 0x00A0A0A0;
const PILL_TEXT: u32 = 0x00FFFFFF;
/// Viewport ("you are here") ring: neutral glassy highlight — white at
/// ~150/255 alpha precomposed over the panel bg — bright enough to read
/// clearly against the panel without competing with the accent rings.
const VIEWPORT_RING_COLOR: u32 = 0x00A8A8A8;

const CARD_RADIUS: i32 = 8;
/// Panel rounding matches the viewport ring's radius (card radius + ring
/// pad): full concentric (radius + body inset) read as too round, while
/// the bare card radius read as too square on the larger panel.
const PANEL_RADIUS: i32 = CARD_RADIUS + VIEWPORT_RING_PAD;
const CARD_TITLE_H: i32 = 26;
const TITLE_ICON: i32 = 16;
/// Minimum card size to get the title-bar/body split; smaller cards use
/// the compact one-row rendering.
const TITLED_MIN_H: i32 = 56;
const TITLED_MIN_W: i32 = 72;
/// Accent-outline breathing room: the selected-card ring and the
/// active-panel ring are drawn this many px OUTSIDE their rect,
/// Win+Tab-style. Stroke width comes from the model's `accent_width`.
/// Public so the daemon's row layout reserves clearance for the
/// active-panel ring.
pub const SELECT_PAD: i32 = 4;

/// Inset between a card's body edges and its live-thumbnail dest rect,
/// keeping a sliver of the painted body visible as the thumbnail's frame.
const THUMB_INSET: i32 = 1;

// Per-region alpha. Cards are fully opaque; the backdrop and row panels
// let the (blurred) desktop show through.
/// Backdrop dim in the no-blur layered fallback.
const BACKDROP_ALPHA: u8 = 170;
/// Dark tint stamped over plain (non-acrylic) accent blur, which ignores
/// the policy's gradient color.
const BLUR_TINT_ALPHA: u8 = 150;
const PANEL_ALPHA: u8 = 210;
const OPAQUE: u8 = 255;

/// Acrylic tint (AABBGGRR) passed in the accent policy's gradient color.
const ACRYLIC_TINT: u32 = 0xCC1A_1A1A;

fn acrylic_tint(opacity: Option<u8>) -> u32 {
    (u32::from(opacity.unwrap_or((ACRYLIC_TINT >> 24) as u8)) << 24) | (ACRYLIC_TINT & 0x00FF_FFFF)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackdropMode {
    /// `ACCENT_ENABLE_ACRYLICBLURBEHIND`: blur + noise + tint from the
    /// accent policy; backdrop pixels are fully transparent.
    Acrylic,
    /// `ACCENT_ENABLE_BLURBEHIND`: plain blur; the dark tint is stamped
    /// into the frame's own alpha plane.
    Blur,
    /// Accent unavailable: per-pixel-alpha layered window, alpha dim only.
    AlphaDim,
}

fn backdrop_alpha(mode: BackdropMode, opacity: Option<u8>) -> u8 {
    match mode {
        BackdropMode::Acrylic => 0,
        BackdropMode::Blur => opacity.unwrap_or(BLUR_TINT_ALPHA),
        // Per-pixel alpha 0 on a layered window is click-through.
        BackdropMode::AlphaDim => opacity.unwrap_or(BACKDROP_ALPHA).max(1),
    }
}

/// Custom shutdown message — mirrors `WM_QUIT_TAB_STRIP_THREAD`:
/// `PostMessageW(hwnd, WM_QUIT, ...)` is documented as a no-op, so a
/// custom message breaks the loop explicitly.
const WM_QUIT_OVERVIEW_THREAD: u32 = WM_USER + 5;

/// Posted (cross-thread) to start the zoom-animation timer: `SetTimer`
/// must run on the overlay's own thread so WM_TIMER lands in its queue.
const WM_OVERVIEW_START_ANIM: u32 = WM_USER + 6;

pub(crate) const WM_OVERVIEW_NAVIGATE: u32 = WM_USER + 7;
const WM_OVERVIEW_REPLAY_INPUT: u32 = WM_USER + 8;
const WM_OVERVIEW_SNAPSHOT_READY: u32 = WM_USER + 9;
const WM_OVERVIEW_CREATE_WINDOW: u32 = WM_USER + 10;
const WM_OVERVIEW_CLAIM_INPUT: u32 = WM_USER + 11;
const WM_OVERVIEW_USER_CLOSE: u32 = WM_USER + 12;

const ANIM_TIMER_ID: usize = 1;

/// Animation tick interval (ms). The OS clamps to USER_TIMER_MINIMUM
/// (10ms) — close enough to a 100Hz-ish redraw cadence.
const ANIM_TICK_MS: u32 = 8;

/// Global alpha factors of the pre-rendered staged chrome-fade frames
/// (see [`AnimPhase`]): the chrome steps up through these on open and
/// back down on close. The last MUST be 1.0 — it doubles as the settled
/// frame. Four steps read as a fade over the 150ms default glide; each
/// frame holds a full-monitor 32bpp DIB (~28MB at 5120x1440). The faded
/// copies live only while a glide runs (freed at open-settle, rebuilt
/// from the retained full frame at close-start); everything is freed on
/// hide.
const CHROME_FADE_FACTORS: [f32; 4] = [0.15, 0.45, 0.75, 1.0];

/// Pick the chrome-fade step for motion parameter `k`: thresholds at
/// 0.25 / 0.5 / 0.75. Pure and phase-agnostic — the open (k 0 -> 1)
/// walks the steps up, the close (k 1 -> 0) walks the SAME steps back
/// down, and an Esc-mid-open handover (which keeps `k` continuous)
/// keeps the picker consistent for free.
fn chrome_step_for_k(k: f32) -> usize {
    if k < 0.25 {
        0
    } else if k < 0.5 {
        1
    } else if k < 0.75 {
        2
    } else {
        3
    }
}

/// Live DWM thumbnails carry the zoom at timer cadence. Full-monitor
/// software SDF rendering costs tens of milliseconds in debug builds, so
/// chrome instead fades through pre-rendered [`CHROME_FADE_FACTORS`] steps.
/// `show()` builds those frames before showing the window; the first open
/// tick restarts the clock so pre-rendering cannot consume the glide.
/// Each tick blits the frame selected by [`chrome_step_for_k`].
///
/// Acrylic's OS-side blur/tint cannot fade; Blur's painted tint fades with
/// the chrome. Step frames retain the show-time model, so mid-animation
/// refreshes appear in chrome only at open-settle. Cards without live
/// thumbnails fade with the chrome. AlphaDim skips animation entirely.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnimPhase {
    /// Overlay opening: every row's thumbnails glide from their windows'
    /// would-be on-screen rects to their card bodies over the static
    /// chrome; inactive rows additionally fade in (0 -> 255) while
    /// gliding (active row stays 255).
    Opening,
    /// Overlay closing: thumbnails return to their would-be rects; the
    /// target row stays opaque while other rows and chrome fade out,
    /// then the window hides.
    Closing,
}

#[derive(Debug, Clone, Copy)]
struct AnimState {
    phase: AnimPhase,
    started: std::time::Instant,
    duration_ms: u32,
    /// Easing curve for the glide (from the model at start time).
    easing: Easing,
    /// Index of the row whose thumbnails stay fully opaque while gliding
    /// (open: active row; close: the activated workspace's row); the
    /// other rows opacity-ramp on top of the same glide.
    row: usize,
    /// Timer ticks consumed so far (diagnostics: logged on finish).
    ticks: u32,
    /// Send `OverviewEvent::Dismissed` when the close finishes: set for
    /// overlay-initiated closes (Esc, backdrop click, focus loss) so the
    /// daemon's bookkeeping runs only AFTER the animation — its hide()
    /// then no-ops on the already-hidden window instead of stomping the
    /// zoom. Daemon-initiated closes (false) already did their own and send
    /// `OverviewEvent::CloseFinished` instead.
    notify: bool,
}

fn anim_progress(anim: &AnimState) -> f32 {
    if anim.duration_ms == 0 {
        return 1.0;
    }
    let elapsed = anim.started.elapsed().as_secs_f32() * 1000.0;
    (elapsed / anim.duration_ms as f32).clamp(0.0, 1.0)
}

fn apply_easing(easing: Easing, t: f32) -> f32 {
    easing.apply(f64::from(t)) as f32
}

/// Inverse of [`apply_easing`] on `[0, 1]`: the `t` with `ease(t) = y`.
/// Every [`Easing`] variant is strictly monotonic, so the inverse is
/// well-defined; used by the Esc-mid-open close handover to back-date
/// the close's start time so the motion parameter stays continuous.
fn ease_inverse(easing: Easing, y: f32) -> f32 {
    let y = y.clamp(0.0, 1.0);
    match easing {
        Easing::Linear => y,
        Easing::EaseOut => 1.0 - (1.0 - y).cbrt(),
        Easing::EaseIn => y.cbrt(),
        Easing::EaseInOut => {
            if y < 0.5 {
                (y / 4.0).cbrt()
            } else {
                1.0 - (2.0 * (1.0 - y)).cbrt() / 2.0
            }
        }
    }
}

fn lerp_i32(a: i32, b: i32, t: f32) -> i32 {
    (a as f32 + (b - a) as f32 * t).round() as i32
}

fn lerp_rect(a: &Rect, b: &Rect, t: f32) -> Rect {
    Rect::new(
        lerp_i32(a.x, b.x, t),
        lerp_i32(a.y, b.y, t),
        lerp_i32(a.width, b.width, t).max(1),
        lerp_i32(a.height, b.height, t).max(1),
    )
}

/// Motion parameter `k` in `[0, 1]` of the animation: every gliding
/// thumbnail sits at `lerp(from_rect, card_body, k)`. Opening runs
/// 0 -> 1, closing 1 -> 0 — that shared parameter is what makes an
/// interrupted open hand over to the close seamlessly (see
/// [`start_close`]).
fn anim_k(anim: &AnimState) -> f32 {
    eased_k(anim.phase, anim.easing, anim_progress(anim))
}

fn eased_k(phase: AnimPhase, easing: Easing, progress: f32) -> f32 {
    let t = apply_easing(easing, progress);
    match phase {
        AnimPhase::Opening => t,
        AnimPhase::Closing => 1.0 - t,
    }
}

/// `k` for thumbnail (re)registration outside a timer tick. An Opening
/// anim that hasn't ticked yet pins to 0: the first tick restarts the
/// clock (the show-time paint may have eaten the whole duration), so
/// wall-clock `k` here would register at the final card bodies and flash
/// the settled layout before the glide.
fn sync_k(anim: &AnimState) -> f32 {
    if anim.phase == AnimPhase::Opening && anim.ticks == 0 {
        0.0
    } else {
        anim_k(anim)
    }
}

/// Thumbnail opacity for INACTIVE (non-target) rows at motion parameter
/// `k`: they opacity-ramp (open 0 -> 255, close 255 -> 0) ON TOP of the
/// shared glide — every workspace's from_rects cover the same screen
/// area, so inactive rows at full opacity would pile up chaotically.
fn inactive_row_opacity(k: f32) -> u8 {
    (k.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Per-window state shared between the daemon (caller) and an overlay's WndProc.
struct OverviewState {
    monitor_id: Option<crate::MonitorId>,
    model: OverviewModel,
    visible: bool,
    cycle: u64,
    snapshot_repaint_pending: Option<u64>,
    alpha_render_generation: u64,
    alpha_snapshot_generation: u64,
    accent_render_generation: u64,
    window_rect: Rect,
    hovered: Option<(usize, usize)>,
    selected: Option<(usize, usize)>,
    input_generation: Option<u32>,
    pending_move: bool,
    deferred_keys: VecDeque<InputKey>,
    mouse_tracking_armed: bool,
    backdrop: BackdropMode,
    /// Live DWM thumbnails composited over card bodies, keyed by source
    /// window id. RAII: dropping an entry unregisters its thumbnail.
    /// Cleared on hide and overlay drop; re-diffed on every model push.
    thumbnails: HashMap<u64, ThumbnailHandle>,
    anim: Option<AnimState>,
    /// Pre-rendered staged chrome-fade frames, one per
    /// [`CHROME_FADE_FACTORS`] entry, built in `show()` and freed via
    /// [`free_chrome_steps`] on hide (each ~28MB at 5120x1440). Empty
    /// when the open didn't animate (AlphaDim, anim_ms == 0) or the
    /// pre-render failed — chrome then shows at full strength at once.
    /// Also emptied at open-settle (the faded copies are freed, the
    /// full-strength frame moves to `chrome_full`) and refilled at
    /// close-start by [`rebuild_faded_chrome_steps`].
    chrome_steps: Vec<ChromeStep>,
    /// Full-strength chrome frame retained at open-settle after the
    /// faded step DIBs are freed ([`take_faded_steps`]): the close-start
    /// rebuild derives fresh faded copies from it instead of holding all
    /// four DIBs (~85MB of faded copies at 5120x1440) while the overview
    /// sits open. Freed with the steps in [`free_chrome_steps`].
    chrome_full: Option<ChromeStep>,
    /// Hover cache pre-built from the show-time chrome render, adopted
    /// at open-settle when the state snapshot still matches
    /// ([`adopt_pending_hover_cache`]) — eliminating the second
    /// full-monitor SDF render per animated open. Freed on hide/close
    /// finish/drop via [`drop_pending_hover_cache`].
    pending_hover_cache: Option<PendingHoverCache>,
    /// Last fade step blitted to the window, so ticks skip redundant
    /// blits (the step only changes 3 times per open/close).
    chrome_last_step: Option<usize>,
    /// Cached settled frame for cheap hover repaints (accent modes only):
    /// rebuilt on every full render, freed on hide. See [`HoverCache`].
    hover_cache: Option<HoverCache>,
    /// Set by [`render_overlay`] before invalidating: the next WM_PAINT
    /// must re-render (model/selection changed) instead of re-blitting
    /// the cached working frame.
    needs_full_render: bool,
    /// Corner-cap mask layer HWND (as `isize`; 0 = not created): a
    /// click-through layered companion window that rounds off the live
    /// DWM thumbnails' bottom corners. Created on the overlay thread,
    /// shown only on the settled map (see [`sync_mask`]).
    mask_hwnd: isize,
    /// What the mask layer currently shows (window rect + caps), so
    /// [`sync_mask`] skips pushes that would change nothing.
    mask_pushed: (Rect, Vec<CornerCap>),
}

/// Cached settled frame: hover changes repaint two cards instead of
/// repeating the full-monitor SDF render (~40-50ms in debug).
/// `work_*` is the premultiplied DIB, kept selected into its memory DC;
/// `base_*` holds hover-free straight color and region alpha, so card
/// repaints reset from the base before redrawing and premultiplying.
/// Handles are `isize` like [`ChromeStep`]; all access holds the state lock.
struct HoverCache {
    work_dc: isize,
    work_bmp: isize,
    work_old: isize,
    /// Raw working-DIB bits (`w*h` premultiplied u32), valid while
    /// `work_bmp` lives.
    work_bits: isize,
    /// Region-alpha plane matching the working frame (repaints reset
    /// card rects from `base_alpha` before re-premultiplying).
    work_alpha: Vec<u8>,
    /// Hover-free straight-color pixels (pre-premultiply).
    base_pixels: Vec<u32>,
    /// Region-alpha plane matching `base_pixels`.
    base_alpha: Vec<u8>,
    w: i32,
    h: i32,
}

struct AccentFrame {
    model: OverviewModel,
    selected: Option<(usize, usize)>,
    rect: Rect,
    mode: BackdropMode,
    thumb_wids: HashSet<u64>,
    cycle: u64,
    generation: u64,
}

/// A hover cache built from the show-time chrome render plus the state
/// snapshot it reflects. [`adopt_pending_hover_cache`] installs it at
/// open-settle only when the snapshot still matches the live state — a
/// mid-open refresh (which carries the anim across) invalidates it and
/// the settle falls back to the render-at-settle path.
struct PendingHoverCache {
    cache: HoverCache,
    model: OverviewModel,
    selected: Option<(usize, usize)>,
    /// Thumbnail registrations baked into the render (body icons are
    /// skipped for covered cards), compared against the settled set.
    thumb_wids: HashSet<u64>,
}

/// One pre-rendered chrome frame: a premultiplied 32bpp DIB already
/// faded to a fixed [`CHROME_FADE_FACTORS`] factor, kept selected into
/// its memory DC so a tick can `BitBlt` it straight to the window.
/// Handles are stored as `isize` (created on the daemon thread in
/// `show()`, blitted on the overlay thread; never used concurrently —
/// blits and frees both run under the state lock). No `Drop` impl:
/// freeing is explicit through [`free_chrome_steps`].
struct ChromeStep {
    mem_dc: isize,
    hbitmap: isize,
    old_bmp: isize,
    /// Raw DIB bits (`w*h` premultiplied u32), valid while `hbitmap`
    /// lives; the close-start rebuild copies the retained full frame
    /// from here. 0 only in test fakes.
    bits: isize,
}

// Always acquire before any per-window OverviewState lock; show must release it before cross-thread Win32 calls.
static OPEN_CLOSE_GATE: Mutex<()> = Mutex::new(());

/// Per-HWND state registry for all active overview windows (one in single-monitor
/// mode, one per monitor when `all_monitors = true`).
static OVERLAY_STATES: LazyLock<Mutex<HashMap<isize, Arc<Mutex<OverviewState>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Shared event channel back to the daemon for all overview windows.
static EVENT_TX: LazyLock<Mutex<Option<mpsc::Sender<OverviewEvent>>>> =
    LazyLock::new(|| Mutex::new(None));

enum CreateWindowRequest {
    Waiting(mpsc::Sender<Result<(), Win32Error>>),
    Ready(isize),
}

// The wakeup carries only a request ID. A created HWND stays owned by the
// UI thread until the caller removes its Ready entry under the same lock.
static CREATE_WINDOW_REQUESTS: LazyLock<Mutex<HashMap<u64, CreateWindowRequest>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn publish_created_window(
    requests: &mut HashMap<u64, CreateWindowRequest>,
    request_id: u64,
    result: Result<isize, Win32Error>,
) -> Option<isize> {
    let Some(CreateWindowRequest::Waiting(reply)) = requests.remove(&request_id) else {
        return result.ok();
    };
    match result {
        Ok(hwnd) if reply.send(Ok(())).is_ok() => {
            requests.insert(request_id, CreateWindowRequest::Ready(hwnd));
            None
        }
        Ok(hwnd) => Some(hwnd),
        Err(error) => {
            let _ = reply.send(Err(error));
            None
        }
    }
}

static NEXT_CREATE_WINDOW_REQUEST: AtomicU64 = AtomicU64::new(1);

/// How long the caller waits for the UI thread to create one extra overlay
/// window before abandoning the request.
const CREATE_WINDOW_REPLY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Monotonic show cycle shared across the overview overlay group.
static OVERVIEW_CYCLE: AtomicU64 = AtomicU64::new(0);

/// Highest cycle for which a close (user or daemon) has started.
/// A cycle is open iff `OVERVIEW_CYCLE == cycle && CLOSED_CYCLE < cycle`.
static CLOSED_CYCLE: AtomicU64 = AtomicU64::new(0);

fn is_cycle_open(cycle: u64) -> bool {
    cycle != 0
        && OVERVIEW_CYCLE.load(Ordering::SeqCst) == cycle
        && CLOSED_CYCLE.load(Ordering::SeqCst) < cycle
}

fn mark_cycle_closing(cycle: u64) {
    CLOSED_CYCLE.fetch_max(cycle, Ordering::SeqCst);
}

impl OverviewState {
    fn new_for_window(backdrop: BackdropMode, mask_hwnd: isize) -> Self {
        Self {
            monitor_id: None,
            model: OverviewModel::default(),
            visible: false,
            cycle: 0,
            snapshot_repaint_pending: None,
            alpha_render_generation: 0,
            alpha_snapshot_generation: 0,
            accent_render_generation: 0,
            window_rect: Rect::new(0, 0, 0, 0),
            hovered: None,
            selected: None,
            input_generation: None,
            pending_move: false,
            deferred_keys: VecDeque::new(),
            mouse_tracking_armed: false,
            backdrop,
            thumbnails: HashMap::new(),
            anim: None,
            chrome_steps: Vec::new(),
            chrome_full: None,
            pending_hover_cache: None,
            chrome_last_step: None,
            hover_cache: None,
            needs_full_render: true,
            mask_hwnd,
            mask_pushed: (Rect::new(0, 0, 0, 0), Vec::new()),
        }
    }
}

fn register_overlay_state(hwnd: HWND, shared: Arc<Mutex<OverviewState>>) {
    OVERLAY_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(hwnd.0 as isize, shared);
}

fn state_arc(hwnd: HWND) -> Option<Arc<Mutex<OverviewState>>> {
    OVERLAY_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&(hwnd.0 as isize))
        .cloned()
}

/// Destroy one overview overlay window and its mask that was created but
/// never handed to a caller (abandoned extra-window request). Safe to call
/// on the UI thread that owns the window.
unsafe fn destroy_overview_window(raw: isize) {
    let Some(shared) = OVERLAY_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&raw)
    else {
        return;
    };
    let mask = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        std::mem::take(&mut s.mask_hwnd)
    };
    if mask != 0 {
        let _ = DestroyWindow(HWND(mask as *mut c_void));
    }
    let _ = DestroyWindow(HWND(raw as *mut c_void));
    // Dropping `shared` after the windows are gone unregisters its thumbnails.
    drop(shared);
}

fn is_overview_hwnd(hwnd: isize) -> bool {
    hwnd != 0
        && OVERLAY_STATES
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains_key(&hwnd)
}

fn all_overlay_hwnds() -> Vec<HWND> {
    OVERLAY_STATES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .keys()
        .map(|&raw| HWND(raw as *mut c_void))
        .collect()
}

fn send_event(event: OverviewEvent) {
    let tx = EVENT_TX.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if let Some(tx) = tx {
        let _ = tx.send(event);
    }
}

pub(crate) fn snapshot_completed() {
    for hwnd in all_overlay_hwnds() {
        if let Some(shared) = state_arc(hwnd) {
            post_snapshot_repaint(hwnd, &shared, true);
        }
    }
}

fn post_snapshot_repaint(hwnd: HWND, shared: &Mutex<OverviewState>, snapshot_only: bool) {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let Some(cycle) = s.queue_snapshot_repaint(snapshot_only) else {
        return;
    };
    crate::window_ops::record_post_message("overview::snapshot_ready", hwnd);
    if unsafe {
        PostMessageW(
            Some(hwnd),
            WM_OVERVIEW_SNAPSHOT_READY,
            WPARAM(0),
            LPARAM(cycle as isize),
        )
    }
    .is_err()
    {
        s.snapshot_repaint_pending = None;
    }
}

fn rect_contains(r: &Rect, x: i32, y: i32) -> bool {
    x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height
}

fn locate_card(model: &OverviewModel, wid: u64) -> Option<(usize, usize)> {
    model.rows.iter().enumerate().find_map(|(ri, row)| {
        row.cards
            .iter()
            .position(|c| c.window_id == wid)
            .map(|ci| (ri, ci))
    })
}

fn selection_from_model(model: &OverviewModel) -> Option<(usize, usize)> {
    for (ri, row) in model.rows.iter().enumerate() {
        if let Some(ci) = row.cards.iter().position(|c| c.selected) {
            return Some((ri, ci));
        }
    }
    model
        .rows
        .iter()
        .enumerate()
        .find(|(_, r)| r.is_active && !r.cards.is_empty())
        .or_else(|| {
            model
                .rows
                .iter()
                .enumerate()
                .find(|(_, r)| !r.cards.is_empty())
        })
        .map(|(ri, _)| (ri, 0))
}

// Undocumented SetWindowCompositionAttribute accent policy.

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;

/// Apply an accent policy when the undocumented user32 export is available.
unsafe fn set_backdrop_accent(hwnd: HWND, accent_state: u32, opacity: Option<u8>) -> bool {
    let Ok(user32) = GetModuleHandleW(windows::core::w!("user32.dll")) else {
        return false;
    };
    let Some(proc_addr) =
        GetProcAddress(user32, windows::core::s!("SetWindowCompositionAttribute"))
    else {
        return false;
    };
    let set_window_composition_attribute: SetWindowCompositionAttributeFn =
        std::mem::transmute(proc_addr);
    let mut policy = AccentPolicy {
        accent_state,
        accent_flags: 0,
        gradient_color: acrylic_tint(opacity),
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: WCA_ACCENT_POLICY,
        pv_data: std::ptr::addr_of_mut!(policy).cast(),
        cb_data: std::mem::size_of::<AccentPolicy>(),
    };
    crate::window_ops::record_set_window_composition_attribute("overview::backdrop_accent", hwnd);
    set_window_composition_attribute(hwnd, &mut data).as_bool()
}

/// Try acrylic, then blur, and use the layered fallback if both fail.
unsafe fn enable_backdrop_blur(hwnd: HWND) -> BackdropMode {
    for (accent_state, mode) in [
        (ACCENT_ENABLE_ACRYLICBLURBEHIND, BackdropMode::Acrylic),
        (ACCENT_ENABLE_BLURBEHIND, BackdropMode::Blur),
    ] {
        if set_backdrop_accent(hwnd, accent_state, None) {
            return mode;
        }
    }
    BackdropMode::AlphaDim
}

// DWM thumbnails composite above the painted frame, so the frame cannot
// clip their square bottom corners. An owned click-through layered window
// paints caps over the thumbnail destination corners: panel background,
// frame arc, and the selected card's accent arc, transparent inside the
// preview. Caps mirror snapshot masking and appear only when settled;
// fixed card-corner caps would float over thumbnails during a glide.

/// One corner cap: pixels covering everything the square preview corner
/// overlaps within `square` (alpha = 1 - coverage of the frame's INNER
/// rounding), colored panel-bg / frame arc / accent ring per pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CornerCap {
    square: Rect,
    /// The card rect whose bottom rounding the cap follows.
    card: Rect,
    /// The live thumbnail's dest rect ([`thumb_body`] of `card`): the
    /// preview pixels the cap may repaint.
    body: Rect,
    /// Card corner radius, stored as rounded f32 via [`card_radius`].
    radius_px: i32,
    /// Panel background under the card (COLORREF order).
    color: u32,
    /// Selected card: accent ring `(color COLORREF, stroke px)` — the cap
    /// re-draws the ring's corner arc segment over its panel/frame fill.
    ring: Option<(u32, u32)>,
}

impl CornerCap {
    /// The cap translated by `(dx, dy)`: the SDF math is
    /// translation-invariant, so painting into a sub-rect DIB just
    /// shifts every rect into the DIB's local space.
    fn offset(&self, dx: i32, dy: i32) -> CornerCap {
        let shift = |r: &Rect| Rect::new(r.x + dx, r.y + dy, r.width, r.height);
        CornerCap {
            square: shift(&self.square),
            card: shift(&self.card),
            body: shift(&self.body),
            ..self.clone()
        }
    }
}

/// Bounding union of the caps' squares, padded by 1px and clipped to the
/// `w` x `h` overlay client area: the mask layer allocates (and zeroes)
/// only this sub-rect instead of a full-monitor DIB on every push.
/// `None` when no cap survives the clip.
fn caps_bounds(caps: &[CornerCap], w: i32, h: i32) -> Option<Rect> {
    if caps.is_empty() {
        return None;
    }
    let union = bounding_rect(caps.iter().map(|c| c.square));
    let padded = Rect::new(union.x - 1, union.y - 1, union.width + 2, union.height + 2);
    let (x0, x1, y0, y1) = clip_rect(&padded, w, h);
    (x0 < x1 && y0 < y1).then(|| Rect::new(x0, y0, x1 - x0, y1 - y0))
}

fn bounding_rect(rects: impl Iterator<Item = Rect>) -> Rect {
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    for r in rects {
        min_x = min_x.min(r.x);
        min_y = min_y.min(r.y);
        max_x = max_x.max(r.x + r.width);
        max_y = max_y.max(r.y + r.height);
    }
    Rect::new(min_x, min_y, (max_x - min_x).max(0), (max_y - min_y).max(0))
}

/// Mask window class name (also in the daemon's enumeration skip list).
fn mask_class_name() -> Vec<u16> {
    "LeopardWMOverviewMask\0".encode_utf16().collect()
}

unsafe extern "system" fn mask_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Create the corner-cap mask window on the overlay thread, owned by
/// `owner` (the overlay HWND) so it always z-orders above it. Layered +
/// transparent + no-activate: per-pixel alpha, click-through, never
/// takes focus. Returns the HWND as `isize` (0 on failure — the overlay
/// then simply shows square thumbnail corners).
unsafe fn create_mask_window(owner: HWND) -> isize {
    let class_name = mask_class_name();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(mask_wnd_proc),
        lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    RegisterClassW(&wc);
    match CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        windows::core::PCWSTR(class_name.as_ptr()),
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
        Ok(h) => h.0 as isize,
        Err(e) => {
            tracing::warn!("overview corner-cap mask window creation failed: {e}");
            0
        }
    }
}

/// One cap pair per titled card with a registered live thumbnail.
/// The keyboard selection adds its accent ring to the caps.
fn corner_caps(
    model: &OverviewModel,
    thumb_wids: &HashSet<u64>,
    selected: Option<(usize, usize)>,
) -> Vec<CornerCap> {
    let mut caps = Vec::new();
    for (ri, row) in model.rows.iter().enumerate() {
        let color = if row.is_active {
            PANEL_ACTIVE_BG
        } else {
            PANEL_BG
        };
        for (ci, card) in row.cards.iter().enumerate() {
            if !thumb_wids.contains(&card.window_id) {
                continue;
            }
            let Some(body) = thumb_body(&card.rect) else {
                continue;
            };
            let radius = card_radius(&card.rect);
            let inner_rad = (radius - THUMB_INSET as f32).max(0.0);
            let ring = (selected == Some((ri, ci)))
                .then_some((model.accent_bgr, model.accent_width.max(1)));
            // Square span: inner radius + frame + ring stroke, so the cap
            // covers the full square the preview corner can overlap even
            // when a wide ring dips inside the card.
            let span_rad = inner_rad + ring.map_or(0.0, |(_, w)| w as f32);
            for square in bottom_corner_squares(&body, span_rad) {
                caps.push(CornerCap {
                    square,
                    card: card.rect,
                    body,
                    radius_px: radius.round() as i32,
                    color,
                    ring,
                });
            }
        }
    }
    caps
}

/// Show, refresh, or hide the mask layer to match the current state:
/// painted and shown only when the map is settled (visible, no anim)
/// with live thumbnails to round off. Cross-thread-safe
/// (`UpdateLayeredWindow` + `SetWindowPos`, like the border overlay).
fn sync_mask(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let (mask, rect, caps) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        if s.mask_hwnd == 0 {
            return;
        }
        let settled = s.visible && s.anim.is_none() && s.backdrop != BackdropMode::AlphaDim;
        let caps = if settled {
            let wids: HashSet<u64> = s.thumbnails.keys().copied().collect();
            corner_caps(&s.model, &wids, s.selected)
        } else {
            Vec::new()
        };
        // The layer already shows exactly this: skip the push. Redundant
        // UpdateLayeredWindow + SetWindowPos churn makes the OS post
        // synthetic WM_MOUSEMOVEs to the overlay under a stationary
        // cursor (hover churn) for a pixel-identical mask.
        if s.mask_pushed.0 == s.window_rect && s.mask_pushed.1 == caps {
            return;
        }
        s.mask_pushed = (s.window_rect, caps.clone());
        (s.mask_hwnd, s.window_rect, caps)
    };
    let mask_hwnd = HWND(mask as *mut c_void);
    if caps.is_empty() {
        crate::window_ops::record_show_window("overview::mask_hide", mask_hwnd);
        unsafe {
            let _ = ShowWindow(mask_hwnd, SW_HIDE);
        }
        return;
    }
    unsafe { update_mask_window(mask_hwnd, rect, &caps) };
}

/// Paint the cap layer into a transparent DIB sized to the caps'
/// bounding union ([`caps_bounds`] — a thin band, not the full monitor),
/// push it with `UpdateLayeredWindow` at that sub-rect, and show the
/// window in the topmost band (the ownership chain keeps it above the
/// overlay). Never activates.
unsafe fn update_mask_window(hwnd: HWND, rect: Rect, caps: &[CornerCap]) {
    let Some(bounds) = caps_bounds(caps, rect.width, rect.height) else {
        crate::window_ops::record_show_window("overview::mask_hide_empty_bounds", hwnd);
        let _ = ShowWindow(hwnd, SW_HIDE);
        return;
    };
    let (w, h) = (bounds.width, bounds.height);
    let bmi = top_down_bmi(w, h);
    let mut bits: *mut c_void = std::ptr::null_mut();
    let Ok(hbitmap) = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
        return;
    };
    let hdc_screen = GetDC(None);
    let mem_dc = CreateCompatibleDC(Some(hdc_screen));
    let old_bmp = SelectObject(mem_dc, hbitmap.into());
    {
        // CreateDIBSection zero-initializes: everything not painted
        // below stays fully transparent (premultiplied 0). Caps shift
        // into the sub-rect's local space before painting.
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        for cap in caps {
            paint_corner_cap(pixels, w, h, &cap.offset(-bounds.x, -bounds.y));
        }
    }
    let pt_dst = POINT {
        x: rect.x + bounds.x,
        y: rect.y + bounds.y,
    };
    let sz = SIZE { cx: w, cy: h };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    crate::window_ops::record_update_layered_window("overview::mask_paint", hwnd);
    let _ = UpdateLayeredWindow(
        hwnd,
        Some(hdc_screen),
        Some(&pt_dst),
        Some(&sz),
        Some(mem_dc),
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    let mask_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
    crate::window_ops::record_set_window_pos("overview::mask_show", hwnd, mask_flags);
    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, mask_flags);
    SelectObject(mem_dc, old_bmp);
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, hdc_screen);
    let _ = DeleteObject(hbitmap.into());
}

/// Rasterize one cap, premultiplied for `ULW_ALPHA`. Alpha = 1 -
/// coverage of the frame's INNER rounding (the preview keeps showing
/// inside it); the covered band is colored in the overlay's own layer
/// order: panel bg outside the card's rounding, the card's 1px frame arc
/// between the card and inner roundings, and the accent ring arc on top
/// for the selected card.
fn paint_corner_cap(pixels: &mut [u32], w: i32, h: i32, cap: &CornerCap) {
    let panel = bgr_to_pixel(cap.color);
    let border = bgr_to_pixel(CARD_BORDER);
    let radius = cap.radius_px as f32;
    let inner_rad = (radius - THUMB_INSET as f32).max(0.0);
    let (x0, x1, y0, y1) = clip_rect(&cap.square, w, h);
    for y in y0..y1 {
        for x in x0..x1 {
            let cov_inner = bottom_round_cov(x, y, &cap.body, inner_rad);
            let a = ((1.0 - cov_inner) * 255.0).round() as u32;
            if a == 0 {
                continue;
            }
            let cov_card = bottom_round_cov(x, y, &cap.card, radius);
            // The covered band splits into frame arc (inside the card's
            // rounding) and panel bg (outside it); the weights sum to the
            // cap's alpha, so normalizing yields the straight color.
            let frame_w = (cov_card - cov_inner).max(0.0);
            let panel_w = 1.0 - cov_card;
            let total = frame_w + panel_w;
            if total <= 0.0 {
                continue;
            }
            let mut color = lerp_color(panel, border, frame_w / total);
            if let Some((accent, stroke)) = cap.ring {
                let cov_ring = ring_cov(x, y, &cap.card, radius, stroke as f32);
                if cov_ring > 0.0 {
                    color = lerp_color(color, bgr_to_pixel(accent), cov_ring);
                }
            }
            let (cr, cg, cb) = ((color >> 16) & 0xFF, (color >> 8) & 0xFF, color & 0xFF);
            pixels[(y * w + x) as usize] =
                a << 24 | (cr * a / 255) << 16 | (cg * a / 255) << 8 | (cb * a / 255);
        }
    }
}

/// Coverage of the selected-card accent ring at pixel `(px, py)`: a
/// `stroke`-px band inset from a rect [`SELECT_PAD`] outside the card at
/// radius + pad. Must mirror [`draw_shapes`]' selection outline exactly
/// (same rect, radius, and SDF math) so the cap's restored arc segment
/// meets the overlay's own ring without a seam.
fn ring_cov(px: i32, py: i32, card: &Rect, radius: f32, stroke: f32) -> f32 {
    let ring = Rect::new(
        card.x - SELECT_PAD,
        card.y - SELECT_PAD,
        card.width + 2 * SELECT_PAD,
        card.height + 2 * SELECT_PAD,
    );
    let rad = (radius + SELECT_PAD as f32)
        .min(ring.width as f32 / 2.0)
        .min(ring.height as f32 / 2.0)
        .max(0.0);
    let inner_rad = (rad - stroke).max(0.0);
    let (pxf, pyf) = (px as f32 + 0.5, py as f32 + 0.5);
    let sdf_outer = rounded_rect_sdf(
        pxf,
        pyf,
        ring.x as f32,
        ring.y as f32,
        ring.width as f32,
        ring.height as f32,
        rad,
    );
    let sdf_inner = rounded_rect_sdf(
        pxf,
        pyf,
        ring.x as f32 + stroke,
        ring.y as f32 + stroke,
        ring.width as f32 - 2.0 * stroke,
        ring.height as f32 - 2.0 * stroke,
        inner_rad,
    );
    clamp(0.5 - sdf_outer, 0.0, 1.0) * clamp(sdf_inner + 0.5, 0.0, 1.0)
}

/// Create a single `LeopardWMOverview` window + its companion mask window on the
/// overview UI thread, and register its per-window [`OverviewState`] in
/// [`OVERLAY_STATES`].
unsafe fn create_overview_window(class_name: &[u16]) -> Result<HWND, Win32Error> {
    // Interactive: no WS_EX_TRANSPARENT, no WS_EX_NOACTIVATE —
    // the overlay needs clicks AND keyboard focus.
    // WS_EX_TOOLWINDOW keeps it out of Alt+Tab / taskbar.
    // Created non-layered so the accent blur composes the
    // backdrop; the layered bit is added only for the
    // no-accent fallback below.
    let ex_style = WS_EX_TOOLWINDOW | WS_EX_TOPMOST;
    let h = CreateWindowExW(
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
    )
    .map_err(|e| Win32Error::HookInstallFailed(format!("OverviewOverlay: {}", e)))?;

    let mode = enable_backdrop_blur(h);
    if mode == BackdropMode::AlphaDim {
        crate::window_ops::record_set_window_long_ptr(
            "overview::init_alpha_dim_exstyle",
            h,
            GWL_EXSTYLE,
        );
        SetWindowLongPtrW(
            h,
            GWL_EXSTYLE,
            (WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST).0 as isize,
        );
    }
    // Create the mask BEFORE registering state: window creation can
    // dispatch same-thread sent messages.
    let mask = create_mask_window(h);
    register_overlay_state(
        h,
        Arc::new(Mutex::new(OverviewState::new_for_window(mode, mask))),
    );
    Ok(h)
}

/// Overview overlay handle. Created lazily by the daemon on first show.
/// Owns a single background UI thread that hosts one overlay window in
/// single-monitor mode or one per monitor when `all_monitors` is enabled.
pub struct OverviewOverlay {
    hwnd: HWND,
    /// Additional overlay HWNDs created on demand on the same UI thread
    /// for multi-monitor overview.
    extra_hwnds: Mutex<Vec<HWND>>,
    /// Current assignment from `monitor_id` -> overlay `HWND` (populated
    /// by [`Self::show_all`], cleared by [`Self::show`]).
    monitor_hwnds: Mutex<HashMap<crate::MonitorId, HWND>>,
    /// UI thread id for PostThreadMessageW (window creation & Drop fallback).
    thread_id: u32,
    _thread: Option<std::thread::JoinHandle<()>>,
}

impl OverviewOverlay {
    /// Create the overview overlay on a background thread. `event_tx`
    /// receives an [`OverviewEvent`] for every user action.
    pub fn new(event_tx: mpsc::Sender<OverviewEvent>) -> Result<Self, Win32Error> {
        #[cfg(test)]
        assert!(
            crate::test_desktop::on_private_desktop(),
            "OverviewOverlay::new spawns a top-level interactive window; private desktop is required in tests"
        );
        {
            let (tx, rx) = mpsc::channel::<Result<(isize, u32), Win32Error>>();
            let thread = std::thread::Builder::new()
                .name("overview-overlay".into())
                .spawn(move || unsafe {
                    let thread_id = windows::Win32::System::Threading::GetCurrentThreadId();
                    let class_name: Vec<u16> = "LeopardWMOverview\0".encode_utf16().collect();
                    let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(overview_wnd_proc),
                        lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
                        hCursor: arrow,
                        ..Default::default()
                    };
                    RegisterClassW(&wc);

                    match create_overview_window(&class_name) {
                        Ok(h) => {
                            let _ = tx.send(Ok((h.0 as isize, thread_id)));
                            let mut msg = MSG::default();
                            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                                if msg.message == WM_QUIT_OVERVIEW_THREAD {
                                    break;
                                }
                                if msg.message == WM_OVERVIEW_CREATE_WINDOW {
                                    let request_id = msg.lParam.0 as u64;
                                    let pending = CREATE_WINDOW_REQUESTS
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .get(&request_id)
                                        .is_some_and(|request| {
                                            matches!(request, CreateWindowRequest::Waiting(_))
                                        });
                                    if pending {
                                        let result = create_overview_window(&class_name)
                                            .map(|new_h| new_h.0 as isize);
                                        let unclaimed = publish_created_window(
                                            &mut CREATE_WINDOW_REQUESTS
                                                .lock()
                                                .unwrap_or_else(|p| p.into_inner()),
                                            request_id,
                                            result,
                                        );
                                        if let Some(raw) = unclaimed {
                                            destroy_overview_window(raw);
                                        }
                                    }
                                    continue;
                                }
                                let _ = DispatchMessageW(&msg);
                            }
                            // Fail any request posted just before the quit so
                            // its sender never waits out the full timeout.
                            CREATE_WINDOW_REQUESTS
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .clear();
                            // Tear down every window created on this thread and
                            // clear the registry before unregistering the classes.
                            let entries: Vec<(isize, Arc<Mutex<OverviewState>>)> = OVERLAY_STATES
                                .lock()
                                .unwrap_or_else(|p| p.into_inner())
                                .drain()
                                .collect();
                            for (raw_hwnd, shared) in entries {
                                let mask = {
                                    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                                    std::mem::take(&mut s.mask_hwnd)
                                };
                                if mask != 0 {
                                    let _ = DestroyWindow(HWND(mask as *mut c_void));
                                }
                                let _ = DestroyWindow(HWND(raw_hwnd as *mut c_void));
                            }
                            let _ =
                                UnregisterClassW(windows::core::PCWSTR(class_name.as_ptr()), None);
                            let _ = UnregisterClassW(
                                windows::core::PCWSTR(mask_class_name().as_ptr()),
                                None,
                            );
                        }
                        Err(e) => {
                            let _ = tx.send(Err(e));
                        }
                    }
                })
                .map_err(|e| {
                    Win32Error::HookInstallFailed(format!("OverviewOverlay thread: {}", e))
                })?;

            let (hwnd_raw, thread_id) = match rx.recv() {
                Ok(Ok(pair)) => pair,
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    return Err(Win32Error::HookInstallFailed(
                        "OverviewOverlay init failed".into(),
                    ))
                }
            };

            *EVENT_TX.lock().unwrap_or_else(|p| p.into_inner()) = Some(event_tx);
            Ok(Self {
                hwnd: HWND(hwnd_raw as *mut c_void),
                extra_hwnds: Mutex::new(Vec::new()),
                monitor_hwnds: Mutex::new(HashMap::new()),
                thread_id,
                _thread: Some(thread),
            })
        }
    }

    fn all_hwnds(&self) -> Vec<HWND> {
        let extras = self.extra_hwnds.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::with_capacity(1 + extras.len());
        out.push(self.hwnd);
        out.extend(extras.iter().copied());
        out
    }

    fn ensure_window_count(&self, needed: usize) -> Vec<HWND> {
        let mut extras = self.extra_hwnds.lock().unwrap_or_else(|p| p.into_inner());
        while 1 + extras.len() < needed {
            let request_id = NEXT_CREATE_WINDOW_REQUEST.fetch_add(1, Ordering::SeqCst);
            let (reply_tx, reply_rx) = mpsc::channel::<Result<(), Win32Error>>();
            CREATE_WINDOW_REQUESTS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(request_id, CreateWindowRequest::Waiting(reply_tx));
            let posted = unsafe {
                PostThreadMessageW(
                    self.thread_id,
                    WM_OVERVIEW_CREATE_WINDOW,
                    WPARAM(0),
                    LPARAM(request_id as isize),
                )
            };
            if let Err(e) = posted {
                CREATE_WINDOW_REQUESTS
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&request_id);
                tracing::warn!("Failed to request extra overview window: {e}");
                break;
            }
            let reply = reply_rx.recv_timeout(CREATE_WINDOW_REPLY_TIMEOUT);
            let claim = CREATE_WINDOW_REQUESTS
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&request_id);
            // A reply may arrive just after recv_timeout expires. Claim a
            // published HWND anyway, or cancel the still-waiting request.
            if let Some(CreateWindowRequest::Ready(raw)) = claim {
                extras.push(HWND(raw as *mut c_void));
                continue;
            }
            match reply {
                Ok(Err(e)) => {
                    tracing::warn!("Failed to create extra overview window: {e}");
                    break;
                }
                Ok(Ok(())) | Err(_) => {
                    tracing::warn!(
                        "Overview UI thread did not answer extra window request in time"
                    );
                    break;
                }
            }
        }
        let mut out = Vec::with_capacity(1 + extras.len());
        out.push(self.hwnd);
        out.extend(extras.iter().copied());
        out
    }

    /// Show the overlay sized/positioned to `monitor_rect`, displaying
    /// `model`. Takes the foreground so the keyboard works immediately.
    pub fn show(&self, monitor_rect: Rect, model: OverviewModel) {
        self.monitor_hwnds
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        for extra in self
            .extra_hwnds
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .copied()
        {
            hide_single_window(extra);
        }
        let cycle = OVERVIEW_CYCLE
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);
        show_single_window(self.hwnd, None, monitor_rect, model, cycle, true, false);
    }

    /// Show one overview overlay per entry in `entries` (`(monitor_id,
    /// work_area, model)`). The entry matching `focused_monitor` (or the
    /// first entry if it has no windows) takes the foreground and keyboard
    /// input; all other overlays appear without stealing activation.
    pub fn show_all(
        &self,
        entries: Vec<(crate::MonitorId, Rect, OverviewModel)>,
        focused_monitor: crate::MonitorId,
    ) {
        if entries.is_empty() {
            self.hide();
            return;
        }
        let hwnds = self.ensure_window_count(entries.len());
        let cycle = OVERVIEW_CYCLE
            .fetch_add(1, Ordering::SeqCst)
            .wrapping_add(1);

        let focused_idx = entries
            .iter()
            .position(|(m, _, _)| *m == focused_monitor)
            .unwrap_or(0);

        let mut assigned = HashMap::with_capacity(entries.len());
        let mut plan: Vec<(HWND, crate::MonitorId, Rect, OverviewModel, bool)> =
            Vec::with_capacity(entries.len());
        for (idx, (monitor_id, rect, model)) in entries.into_iter().enumerate() {
            let Some(&hwnd) = hwnds.get(idx) else {
                break;
            };
            assigned.insert(monitor_id, hwnd);
            plan.push((hwnd, monitor_id, rect, model, idx == focused_idx));
        }
        for &unused in hwnds.iter().skip(plan.len()) {
            hide_single_window(unused);
        }
        *self.monitor_hwnds.lock().unwrap_or_else(|p| p.into_inner()) = assigned;

        let mut focused_item = None;
        for item in plan {
            if item.4 {
                focused_item = Some(item);
            } else {
                show_single_window(item.0, Some(item.1), item.2, item.3, cycle, false, false);
            }
        }
        if let Some((hwnd, monitor_id, rect, model, _)) = focused_item {
            show_single_window(hwnd, Some(monitor_id), rect, model, cycle, true, false);
        }
    }

    pub fn selected_window_id(&self) -> Option<u64> {
        let hwnd = INPUT_SESSION
            .target()
            .map(|t| HWND(t.hwnd as *mut c_void))
            .filter(|h| state_arc(*h).is_some())
            .unwrap_or(self.hwnd);
        state_arc(hwnd).and_then(|shared| {
            selected_window_id(&shared.lock().unwrap_or_else(|p| p.into_inner()))
        })
    }

    pub fn selected_window_id_for(&self, monitor_id: crate::MonitorId) -> Option<u64> {
        let hwnd = self
            .monitor_hwnds
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&monitor_id)
            .copied()?;
        state_arc(hwnd).and_then(|shared| {
            selected_window_id(&shared.lock().unwrap_or_else(|p| p.into_inner()))
        })
    }

    /// Replace the displayed model in place (overlay stays visible).
    /// Strict no-op while the window is hidden or a close animation is
    /// in flight (see [`apply_model_update`]).
    pub fn update_model(&self, model: OverviewModel) {
        update_single_model(self.hwnd, model);
    }

    /// Refresh each monitor's overlay model in place, hiding any monitor
    /// overlay whose monitor is no longer present in `entries`.
    pub fn update_models(&self, entries: Vec<(crate::MonitorId, Rect, OverviewModel)>) {
        let cycle = OVERVIEW_CYCLE.load(Ordering::SeqCst);
        if !is_cycle_open(cycle) {
            return;
        }
        let initial_input_target = INPUT_SESSION.target();
        let present: Vec<crate::MonitorId> = entries.iter().map(|(m, _, _)| *m).collect();
        let mut payloads: HashMap<crate::MonitorId, (Rect, OverviewModel)> = entries
            .into_iter()
            .map(|(m, rect, model)| (m, (rect, model)))
            .collect();
        let mut map = self.monitor_hwnds.lock().unwrap_or_else(|p| p.into_inner());
        let plan = plan_overlay_update(&map, &present);
        let active_hidden = initial_input_target
            .is_some_and(|target| plan.hide.iter().any(|&hwnd| hwnd.0 as isize == target.hwnd));
        for &hwnd in &plan.hide {
            if !retire_overlay_for_refresh(hwnd, cycle) {
                if !is_cycle_open(cycle) {
                    return;
                }
                continue;
            }
            map.retain(|_, &mut mapped| mapped != hwnd);
        }
        for &(hwnd, monitor_id) in &plan.update {
            if !is_cycle_open(cycle) {
                return;
            }
            if let Some((_, model)) = payloads.remove(&monitor_id) {
                update_single_model_for_cycle(hwnd, model, cycle);
            }
        }
        if !plan.create.is_empty() {
            if !is_cycle_open(cycle) {
                return;
            }
            let hwnds = self.ensure_window_count(map.len() + plan.create.len());
            if !is_cycle_open(cycle) {
                return;
            }
            let assigned: Vec<HWND> = map.values().copied().collect();
            let mut free = hwnds.into_iter().filter(|hwnd| !assigned.contains(hwnd));
            for monitor_id in plan.create {
                if !is_cycle_open(cycle) {
                    return;
                }
                let Some(hwnd) = free.next() else {
                    break;
                };
                let Some((rect, model)) = payloads.remove(&monitor_id) else {
                    break;
                };
                if !show_single_window(hwnd, Some(monitor_id), rect, model, cycle, false, true) {
                    return;
                }
                map.insert(monitor_id, hwnd);
            }
        }
        let remaining: Vec<HWND> = map.values().copied().collect();
        drop(map);
        if active_hidden {
            if let (Some(from), Some(&hwnd)) = (initial_input_target, remaining.first()) {
                // The overlay owning keyboard input disappeared (its monitor went
                // empty). Hand input and foreground focus to a remaining overlay
                // only if the cycle is still open and the user did not already
                // pick another monitor.
                transfer_overlay_input_if_unchanged(from, hwnd, cycle);
            }
        }
    }

    pub fn cancel_window_move(&self, generation: u32) {
        let Some(target) = INPUT_SESSION
            .target()
            .filter(|t| t.generation == generation)
        else {
            return;
        };
        if let Some(shared) = state_arc(HWND(target.hwnd as *mut c_void)) {
            shared
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .cancel_window_move(generation);
        }
    }

    pub fn complete_window_move(&self, model: OverviewModel, wid: u64, generation: u32) {
        let Some(target) = INPUT_SESSION
            .target()
            .filter(|target| target.generation == generation)
        else {
            return;
        };
        let hwnd = HWND(target.hwnd as *mut c_void);
        let Some(shared) = state_arc(hwnd) else {
            return;
        };
        let Some(repaint) = shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .complete_window_move(model, wid, generation)
        else {
            return;
        };
        if repaint {
            sync_thumbnails(hwnd);
            render_overlay(hwnd);
            sync_mask(hwnd);
        }
        crate::window_ops::record_post_message("overview::replay_input", hwnd);
        unsafe {
            if let Err(error) = PostMessageW(
                Some(hwnd),
                WM_OVERVIEW_REPLAY_INPUT,
                WPARAM(0),
                LPARAM(generation as isize),
            ) {
                tracing::warn!("Failed to post overview input replay: {error}");
            }
        }
    }

    /// Whether the overlay is mid-close or already hidden: a close
    /// animation is in flight, or the window hid itself and the daemon's
    /// `Dismissed` bookkeeping (which clears `overview_open`) hasn't run
    /// yet. The daemon skips model refreshes in this state.
    pub fn is_closing(&self) -> bool {
        let hwnds = self.all_hwnds();
        let mut any_open_settled = false;
        for hwnd in hwnds {
            if let Some(shared) = state_arc(hwnd) {
                let s = shared.lock().unwrap_or_else(|p| p.into_inner());
                if matches!(s.anim, Some(a) if a.phase == AnimPhase::Closing) {
                    return true;
                }
                if !is_closing_state(&s) {
                    any_open_settled = true;
                }
            }
        }
        !any_open_settled
    }

    /// Whether any overlay window is on screen, including while it zooms out.
    pub fn is_visible_or_closing(&self) -> bool {
        self.all_hwnds().into_iter().any(|hwnd| {
            state_arc(hwnd).is_some_and(|shared| {
                is_visible_or_closing_state(&shared.lock().unwrap_or_else(|p| p.into_inner()))
            })
        })
    }

    pub fn is_current_cycle(&self, cycle: u64) -> bool {
        OVERVIEW_CYCLE.load(Ordering::SeqCst) == cycle
    }

    /// Hide every overlay window instantly.
    pub fn hide(&self) {
        let hwnds = self.all_hwnds();
        {
            let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
            mark_cycle_closing(OVERVIEW_CYCLE.load(Ordering::SeqCst));
            release_input();
            for &hwnd in &hwnds {
                if let Some(shared) = state_arc(hwnd) {
                    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                    s.visible = false;
                    s.anim = None;
                }
            }
        }
        for hwnd in hwnds {
            finish_hide_single_window(hwnd);
        }
    }

    /// Request a non-blocking animated close toward `target_workspace`
    /// (`None` selects each monitor's active row).
    pub fn hide_animated(&self, target_workspace: Option<usize>) {
        self.hide_animated_for(None, target_workspace);
    }

    /// Request a non-blocking animated close across all visible overlays.
    /// When `target_monitor` is `Some(m)`, only that monitor's overlay zooms
    /// toward `target_workspace` while other monitors zoom toward their own
    /// active workspace.
    pub fn hide_animated_for(
        &self,
        target_monitor: Option<crate::MonitorId>,
        target_workspace: Option<usize>,
    ) {
        self.close_with_handoff(target_monitor, target_workspace, |_, _| {});
    }

    pub fn hide_for_reveal(
        &self,
        monitor: crate::MonitorId,
        workspace: usize,
        placeholder: &crate::focus_placeholder::FocusPlaceholder,
    ) {
        self.close_with_handoff(Some(monitor), Some(workspace), |hwnd, rect| {
            if let Err(error) = placeholder.release_foreground(hwnd.0 as u64, rect) {
                tracing::warn!("Overview foreground handoff failed: {error}");
            }
        });
    }

    fn close_with_handoff(
        &self,
        target_monitor: Option<crate::MonitorId>,
        target_workspace: Option<usize>,
        handoff: impl FnOnce(HWND, Rect),
    ) {
        let foreground = unsafe { GetForegroundWindow() };
        let hwnds = self.all_hwnds();
        let (foreground_rect, closes) = {
            let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
            mark_cycle_closing(OVERVIEW_CYCLE.load(Ordering::SeqCst));
            release_input();
            let mut foreground_rect = None;
            let mut closes = Vec::new();
            for hwnd in hwnds {
                let Some(shared) = state_arc(hwnd) else {
                    continue;
                };
                let ws_target = close_target_workspace(
                    &shared.lock().unwrap_or_else(|p| p.into_inner()),
                    target_monitor,
                    target_workspace,
                );
                let start = begin_daemon_close(&shared, ws_target, |rect| {
                    if hwnd == foreground {
                        foreground_rect = Some(rect);
                    }
                });
                closes.push((hwnd, start));
            }
            (foreground_rect, closes)
        };
        // Commit every close before the focus handoff can re-enter WM_KILLFOCUS.
        if let Some(rect) = foreground_rect {
            handoff(foreground, rect);
        }
        for (hwnd, start) in closes {
            finish_daemon_close(hwnd, start);
        }
    }
}

/// Workspace a close animation should zoom toward for one overlay.
///
/// `target_monitor = None` closes every overlay toward `target_workspace`
/// (its own active row when `None`). With `Some(m)` only that monitor's
/// overlay gets the workspace; every other overlay just zooms toward its own
/// active row. In single-overlay mode (`show` assigns no monitor id, so
/// `monitor_id` is `None`) the lone overlay is the one the action came from
/// and keeps `target_workspace`.
fn close_target_workspace(
    state: &OverviewState,
    target_monitor: Option<crate::MonitorId>,
    target_workspace: Option<usize>,
) -> Option<usize> {
    match target_monitor {
        None => target_workspace,
        Some(monitor) => match state.monitor_id {
            Some(own) if own != monitor => None,
            _ => target_workspace,
        },
    }
}

/// How an overlay-group refresh should change the monitor -> HWND set.
struct OverlayUpdatePlan {
    /// Overlays for monitors that are no longer present.
    hide: Vec<HWND>,
    /// Existing overlays whose monitor is still present.
    update: Vec<(HWND, crate::MonitorId)>,
    /// Monitors present now that have no overlay yet (e.g. a monitor that
    /// was empty when the overview opened and just received its first window).
    create: Vec<crate::MonitorId>,
}

fn plan_overlay_update(
    mapped: &HashMap<crate::MonitorId, HWND>,
    present: &[crate::MonitorId],
) -> OverlayUpdatePlan {
    let present_set: HashSet<crate::MonitorId> = present.iter().copied().collect();
    let mut hide = Vec::new();
    let mut update = Vec::new();
    for (&monitor_id, &hwnd) in mapped {
        if present_set.contains(&monitor_id) {
            update.push((hwnd, monitor_id));
        } else {
            hide.push(hwnd);
        }
    }
    let create = present
        .iter()
        .copied()
        .filter(|monitor_id| !mapped.contains_key(monitor_id))
        .collect();
    OverlayUpdatePlan {
        hide,
        update,
        create,
    }
}

/// Point keyboard input at `hwnd` only if `cycle` is still open and input
/// still belongs to `from`. Prevents a refresh from taking focus back after
/// the user closes Overview or picks another monitor.
fn transfer_overlay_input_if_unchanged(from: OverviewInputTarget, hwnd: HWND, cycle: u64) -> bool {
    let Some(shared) = state_arc(hwnd) else {
        return false;
    };
    let transferred = {
        let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
        if !is_cycle_open(cycle) {
            return false;
        }
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        if !s.visible || is_closing_state(&s) {
            return false;
        }
        let Some(generation) = INPUT_SESSION.transfer_if_unchanged(from, hwnd.0 as isize) else {
            return false;
        };
        s.input_generation = Some(generation);
        drop(s);
        // Cancel pending input on the previous owner while still holding the
        // gate so a third monitor claiming input in between cannot lose its
        // new generation and queued keys.
        cancel_pending_input_except(hwnd.0 as isize);
        true
    };
    if transferred
        && is_cycle_open(cycle)
        && INPUT_SESSION
            .target()
            .is_some_and(|target| target.hwnd == hwnd.0 as isize)
    {
        let _ = crate::set_foreground_window(hwnd.0 as u64);
    }
    transferred
}

fn show_single_window(
    hwnd: HWND,
    monitor_id: Option<crate::MonitorId>,
    monitor_rect: Rect,
    model: OverviewModel,
    cycle: u64,
    activate: bool,
    require_open_cycle: bool,
) -> bool {
    let Some(shared) = state_arc(hwnd) else {
        return false;
    };
    if require_open_cycle && !is_cycle_open(cycle) {
        return false;
    }
    if shared.lock().unwrap_or_else(|p| p.into_inner()).backdrop == BackdropMode::Acrylic {
        let applied = unsafe {
            set_backdrop_accent(
                hwnd,
                ACCENT_ENABLE_ACRYLICBLURBEHIND,
                model.background_opacity,
            )
        };
        if !applied {
            tracing::warn!("Could not apply overview acrylic tint");
        }
    }
    let animate = {
        let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
        if require_open_cycle && !is_cycle_open(cycle) {
            return false;
        }
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.monitor_id = monitor_id;
        s.cycle = cycle;
        s.snapshot_repaint_pending = None;
        s.invalidate_accent_frame();
        s.selected = selection_from_model(&model);
        s.cancel_pending_input();
        let anim_row = if s.backdrop == BackdropMode::AlphaDim
            || !model
                .rows
                .iter()
                .any(|r| r.cards.iter().any(card_can_glide))
        {
            None
        } else {
            Some(model.rows.iter().position(|r| r.is_active).unwrap_or(0))
        };
        s.anim = match anim_row {
            Some(row) if model.anim_ms > 0 => {
                let gliders = model
                    .rows
                    .iter()
                    .flat_map(|r| r.cards.iter())
                    .filter(|c| card_can_glide(c))
                    .count();
                tracing::debug!(
                    "overview zoom start: Opening, {}ms, row {}, {} gliding thumbnails",
                    model.anim_ms,
                    row,
                    gliders
                );
                Some(AnimState {
                    phase: AnimPhase::Opening,
                    started: std::time::Instant::now(),
                    duration_ms: model.anim_ms,
                    easing: model.easing,
                    row,
                    ticks: 0,
                    notify: false,
                })
            }
            _ => {
                tracing::debug!(
                    "overview open: no zoom (anim_ms={}, animatable active row: {})",
                    model.anim_ms,
                    anim_row.is_some()
                );
                None
            }
        };
        s.model = model;
        s.window_rect = monitor_rect;
        s.hovered = None;
        s.visible = true;
        let mut took_over_input = false;
        if activate {
            // Re-showing the overlay that already owns keyboard input must
            // keep its input generation: bumping it would invalidate an
            // in-flight move reply and orphan the keys queued behind it. Only
            // a real transfer of input starts a new generation, cancelling
            // pending input on the previous owner.
            took_over_input = INPUT_SESSION.acquire_if_changed(hwnd.0 as isize);
            s.input_generation = INPUT_SESSION.target().map(|target| target.generation);
        }
        let animate = s.anim.is_some();
        drop(s);
        if took_over_input {
            // Cancel pending input on whichever overlay owned keyboard input
            // before this one while still holding the gate, so a third monitor
            // claiming input in between cannot lose its new generation and
            // queued keys.
            cancel_pending_input_except(hwnd.0 as isize);
        }
        animate
    };
    if require_open_cycle && !is_cycle_open(cycle) {
        return false;
    }
    sync_thumbnails(hwnd);
    if animate {
        build_chrome_steps(hwnd, monitor_rect.width, monitor_rect.height);
    }
    if require_open_cycle && !is_cycle_open(cycle) {
        return false;
    }
    let show_flags = if activate {
        SWP_SHOWWINDOW
    } else {
        SWP_SHOWWINDOW | SWP_NOACTIVATE
    };
    crate::window_ops::record_set_window_pos("overview::show", hwnd, show_flags);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            monitor_rect.x,
            monitor_rect.y,
            monitor_rect.width,
            monitor_rect.height,
            show_flags,
        );
    }
    render_overlay(hwnd);
    if activate {
        let _ = crate::set_foreground_window(hwnd.0 as u64);
    }
    let topmost_flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    crate::window_ops::record_set_window_pos(
        "overview::show_reassert_topmost",
        hwnd,
        topmost_flags,
    );
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, topmost_flags);
    }
    if animate {
        crate::window_ops::record_post_message("overview::show_start_anim", hwnd);
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_OVERVIEW_START_ANIM, WPARAM(0), LPARAM(0));
        }
    }
    sync_mask(hwnd);
    if require_open_cycle && !is_cycle_open(cycle) {
        let closed_without_anim = {
            let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
            let s = shared.lock().unwrap_or_else(|p| p.into_inner());
            s.cycle == cycle && !s.visible && s.anim.is_none()
        };
        if closed_without_anim {
            finish_hide_single_window(hwnd);
        }
        return false;
    }
    true
}

fn update_single_model(hwnd: HWND, model: OverviewModel) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    if !apply_model_update(&mut shared.lock().unwrap_or_else(|p| p.into_inner()), model) {
        return;
    }
    sync_thumbnails(hwnd);
    render_overlay(hwnd);
    sync_mask(hwnd);
}

fn update_single_model_for_cycle(hwnd: HWND, model: OverviewModel, cycle: u64) -> bool {
    let Some(shared) = state_arc(hwnd) else {
        return false;
    };
    let applied = {
        let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
        if !is_cycle_open(cycle) {
            return false;
        }
        apply_model_update(&mut shared.lock().unwrap_or_else(|p| p.into_inner()), model)
    };
    if !applied {
        return false;
    }
    sync_thumbnails(hwnd);
    render_overlay(hwnd);
    sync_mask(hwnd);
    true
}

/// Atomically clear an overlay's visibility for a refresh only while `cycle`
/// is still open and the overlay is not already closing. Returns `true` if the
/// caller should finish hiding the Win32 window, or `false` if a close won the
/// race and the refresh must leave the closing animation (and its `Dismissed`
/// notification) untouched.
fn try_retire_state_for_refresh(s: &mut OverviewState, cycle_open: bool) -> bool {
    if !cycle_open || is_closing_state(s) {
        return false;
    }
    s.visible = false;
    s.anim = None;
    true
}

fn retire_overlay_for_refresh(hwnd: HWND, cycle: u64) -> bool {
    let Some(shared) = state_arc(hwnd) else {
        return false;
    };
    let retired = {
        let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        try_retire_state_for_refresh(&mut s, is_cycle_open(cycle))
    };
    if !retired {
        return false;
    }
    finish_hide_single_window(hwnd);
    true
}

fn hide_single_window(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.visible = false;
        s.anim = None;
    }
    finish_hide_single_window(hwnd);
}

fn finish_hide_single_window(hwnd: HWND) {
    sync_mask(hwnd);
    crate::window_ops::record_show_window("overview::hide", hwnd);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
        let _ = ValidateRect(Some(hwnd), None);
    }
    drop_all_thumbnails(hwnd);
    free_chrome_steps(hwnd);
    drop_hover_cache(hwnd);
    drop_pending_hover_cache(hwnd);
}

fn finish_daemon_close(hwnd: HWND, start: CloseStart) {
    match start {
        CloseStart::Started => {
            rebuild_faded_chrome_steps(hwnd);
            sync_mask(hwnd);
            crate::window_ops::record_post_message("overview::hide_start_anim", hwnd);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_OVERVIEW_START_ANIM, WPARAM(0), LPARAM(0));
            }
        }
        CloseStart::AlreadyClosing => {}
        CloseStart::NotAnimatable => finish_hide_single_window(hwnd),
    }
}

/// Hidden or mid-close: model refreshes must leave the overlay alone.
/// During an overlay-owned close (Esc/backdrop/focus loss) the daemon's
/// `overview_open` stays true until `Dismissed` lands, so refreshes keep
/// arriving while the zoom-out runs and even after the window hid.
fn is_closing_state(s: &OverviewState) -> bool {
    !s.visible || matches!(s.anim, Some(a) if a.phase == AnimPhase::Closing)
}

fn is_visible_or_closing_state(s: &OverviewState) -> bool {
    s.visible || matches!(s.anim, Some(a) if a.phase == AnimPhase::Closing)
}

fn selected_window_id(s: &OverviewState) -> Option<u64> {
    if is_closing_state(s) {
        None
    } else {
        s.selection_window_id()
    }
}

/// Apply a model refresh for [`OverviewOverlay::update_model`]. Returns
/// `false` — state untouched, nothing to render — while the overlay is
/// closing or hidden ([`is_closing_state`]): a refresh landing then would
/// re-register every thumbnail at full opacity on the settled map (or on
/// the already-hidden window) and repaint the chrome, flashing the map
/// right as (or after) the zoom-out hides it.
fn apply_model_update(s: &mut OverviewState, model: OverviewModel) -> bool {
    if is_closing_state(s) {
        return false;
    }
    // Identical event-driven refreshes must not repaint a hover-free
    // frame or re-push the mask: either can cause stationary-cursor flicker.
    if s.model == model {
        return false;
    }
    s.invalidate_accent_frame();
    let prev_wid = s.selection_window_id();
    let hover_wid = s
        .hovered
        .and_then(|(ri, ci)| s.model.rows.get(ri)?.cards.get(ci))
        .map(|c| c.window_id);
    // Window events can arrive during opening. Carry the zoom across
    // refreshes to avoid snapping it to the final state; relocate its row
    // by workspace index because rows can be inserted or removed.
    let anim_ws = s
        .anim
        .and_then(|a| s.model.rows.get(a.row).map(|r| r.workspace_index));
    s.selected = prev_wid
        .and_then(|wid| locate_card(&model, wid))
        .or_else(|| selection_from_model(&model));
    // A stationary cursor generates no new hover intent. Preserve hover
    // for the full repaint so synthetic WM_MOUSEMOVE cannot flicker it back.
    s.hovered = hover_wid.and_then(|wid| locate_card(&model, wid));
    s.model = model;
    let next_anim = match (s.anim, anim_ws) {
        (Some(mut a), Some(ws)) => s
            .model
            .rows
            .iter()
            .position(|r| r.workspace_index == ws)
            .map(|row| {
                a.row = row;
                a
            }),
        _ => None,
    };
    s.anim = next_anim;
    true
}

enum CloseStart {
    /// A closing [`AnimState`] is installed; post `WM_OVERVIEW_START_ANIM`.
    Started,
    /// A close is already in flight: do nothing (double-close guard).
    AlreadyClosing,
    /// Nothing to animate (`anim_ms == 0` or no registered gliders):
    /// the caller closes instantly instead.
    NotAnimatable,
}

fn begin_daemon_close(
    shared: &Mutex<OverviewState>,
    target_workspace: Option<usize>,
    handoff: impl FnOnce(Rect),
) -> CloseStart {
    let (start, rect) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        if !s.visible {
            return CloseStart::AlreadyClosing;
        }
        let start = start_close(&mut s, target_workspace, false);
        match start {
            CloseStart::AlreadyClosing => return start,
            CloseStart::NotAnimatable => {
                s.visible = false;
                s.anim = None;
            }
            CloseStart::Started => {}
        }
        (start, s.window_rect)
    };
    // The handoff can synchronously re-enter user_close via WM_KILLFOCUS.
    // It must see a committed close and be able to acquire the state lock.
    handoff(rect);
    start
}

/// Install a Closing [`AnimState`] toward `target_workspace`'s row
/// (`None` = the active row). `notify` makes the finished close send
/// `Dismissed` (overlay-initiated closes). Caller holds the state lock.
fn start_close(s: &mut OverviewState, target_workspace: Option<usize>, notify: bool) -> CloseStart {
    if matches!(s.anim, Some(a) if a.phase == AnimPhase::Closing) {
        return CloseStart::AlreadyClosing;
    }
    if s.model.anim_ms == 0 {
        tracing::debug!("overview close: anim_ms == 0, instant hide");
        return CloseStart::NotAnimatable;
    }
    let row = target_workspace
        .and_then(|ws| s.model.rows.iter().position(|r| r.workspace_index == ws))
        .or_else(|| s.model.rows.iter().position(|r| r.is_active))
        .unwrap_or(0);
    // Only registered thumbnails can glide; without any (AlphaDim
    // fallback, placeholder/snapshot mode) the close is instant.
    let gliders = s
        .model
        .rows
        .iter()
        .flat_map(|r| r.cards.iter())
        .filter(|c| card_can_glide(c) && s.thumbnails.contains_key(&c.window_id))
        .count();
    if gliders == 0 {
        tracing::debug!("overview close: no gliding thumbnails, instant hide");
        return CloseStart::NotAnimatable;
    }
    // Staged chrome fade: a close from the settled map starts at the
    // top step (the live full-strength frame is on screen, so the first
    // blit happens only when k drops below the top threshold); an
    // Esc-mid-open handover keeps the open's current step — same picker,
    // continuous k. From the settled map only the retained full frame is
    // alive (`chrome_full`); the caller rebuilds the faded copies.
    if !matches!(s.anim, Some(a) if a.phase == AnimPhase::Opening)
        && (!s.chrome_steps.is_empty() || s.chrome_full.is_some())
    {
        s.chrome_last_step = Some(CHROME_FADE_FACTORS.len() - 1);
    }
    // Esc mid-open: pick the close's start time so its shared motion
    // parameter `k = 1 - ease(t)` equals the open's current
    // `k = ease(t_open)` — thumbnail positions hand over without a jump.
    // ease(t0) = 1 - e  =>  t0 = ease_inverse(1 - e).
    let started = match s.anim {
        Some(a) if a.phase == AnimPhase::Opening => {
            let e = apply_easing(a.easing, anim_progress(&a));
            let t0 = ease_inverse(s.model.easing, 1.0 - e);
            let offset = std::time::Duration::from_secs_f32(
                s.model.anim_ms as f32 * t0.clamp(0.0, 1.0) / 1000.0,
            );
            std::time::Instant::now()
                .checked_sub(offset)
                .unwrap_or_else(std::time::Instant::now)
        }
        _ => std::time::Instant::now(),
    };
    tracing::debug!(
        "overview zoom start: Closing, {}ms, row {}, {} gliding thumbnails",
        s.model.anim_ms,
        row,
        gliders
    );
    s.anim = Some(AnimState {
        phase: AnimPhase::Closing,
        started,
        duration_ms: s.model.anim_ms,
        easing: s.model.easing,
        row,
        ticks: 0,
        notify,
    });
    CloseStart::Started
}

/// Overlay-initiated dismissal closes every visible overlay window together.
/// At most one animating window carries `notify = true` so `Dismissed { cycle }`
/// fires once when the zoom-out completes; if no overlay animates, `Dismissed`
/// is sent immediately after hiding any visible windows.
fn user_close_all(expected_cycle: Option<u64>) {
    let (cycle, started_hwnds, non_animatable_hwnds, any_already_closing) = {
        let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
        let cycle = OVERVIEW_CYCLE.load(Ordering::SeqCst);
        if expected_cycle.is_some_and(|expected| !is_cycle_open(expected)) {
            return;
        }
        mark_cycle_closing(cycle);
        release_input();
        let hwnds = all_overlay_hwnds();
        let mut started_hwnds = Vec::new();
        let mut non_animatable_hwnds = Vec::new();
        let mut any_already_closing = false;

        for hwnd in hwnds {
            let Some(shared) = state_arc(hwnd) else {
                continue;
            };
            let notify = started_hwnds.is_empty();
            let start = {
                let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                if !s.visible {
                    continue;
                }
                let start = start_close(&mut s, None, notify);
                if matches!(start, CloseStart::NotAnimatable) {
                    s.visible = false;
                    s.anim = None;
                }
                start
            };
            match start {
                CloseStart::Started => started_hwnds.push(hwnd),
                CloseStart::AlreadyClosing => any_already_closing = true,
                CloseStart::NotAnimatable => non_animatable_hwnds.push(hwnd),
            }
        }
        (
            cycle,
            started_hwnds,
            non_animatable_hwnds,
            any_already_closing,
        )
    };

    let had_non_animatable = !non_animatable_hwnds.is_empty();
    for hwnd in non_animatable_hwnds {
        finish_hide_single_window(hwnd);
    }

    if !started_hwnds.is_empty() {
        for hwnd in started_hwnds {
            rebuild_faded_chrome_steps(hwnd);
            sync_mask(hwnd);
            crate::window_ops::record_post_message("overview::user_close_start_anim", hwnd);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_OVERVIEW_START_ANIM, WPARAM(0), LPARAM(0));
            }
        }
    } else if had_non_animatable && !any_already_closing {
        send_event(OverviewEvent::Dismissed { cycle });
    }
}

/// Unregister every live thumbnail for `hwnd` (each `ThumbnailHandle` drop
/// calls `unregister_raw`). DWM calls happen outside the state lock.
fn drop_all_thumbnails(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let handles = std::mem::take(&mut shared.lock().unwrap_or_else(|p| p.into_inner()).thumbnails);
    drop(handles);
}

impl Drop for OverviewOverlay {
    fn drop(&mut self) {
        release_input();
        // Unregister thumbnails BEFORE destroying their destination windows
        // so DwmUnregisterThumbnail releases valid handles.
        for hwnd in self.all_hwnds() {
            drop_all_thumbnails(hwnd);
            free_chrome_steps(hwnd);
            drop_hover_cache(hwnd);
            drop_pending_hover_cache(hwnd);
        }
        // PostThreadMessageW wakes the UI thread if posting to its window fails.
        crate::window_ops::record_post_message("overview::drop_quit", self.hwnd);
        let posted_via_window = unsafe {
            PostMessageW(
                Some(self.hwnd),
                WM_QUIT_OVERVIEW_THREAD,
                WPARAM(0),
                LPARAM(0),
            )
            .is_ok()
        };
        if !posted_via_window {
            let _ = unsafe {
                PostThreadMessageW(
                    self.thread_id,
                    WM_QUIT_OVERVIEW_THREAD,
                    WPARAM(0),
                    LPARAM(0),
                )
            };
        }
        if let Some(thread) = self._thread.take() {
            let _ = thread.join();
        }
        EVENT_TX.lock().unwrap_or_else(|p| p.into_inner()).take();
    }
}

// DWM thumbnails composite above painted content. Body previews leave
// the title strip and outside selection ring visible. UpdateLayeredWindow
// destinations do not reliably composite thumbnails, so AlphaDim uses
// placeholder bodies instead.

/// The thumbnail dest rect for a card: the body below the title strip,
/// inset by [`THUMB_INSET`]. `None` for compact (untitled) cards — a
/// thumbnail there would cover the card's only title/icon row.
fn thumb_body(card_rect: &Rect) -> Option<Rect> {
    if !card_is_titled(card_rect) {
        return None;
    }
    let body = Rect::new(
        card_rect.x + THUMB_INSET,
        card_rect.y + CARD_TITLE_H + THUMB_INSET,
        card_rect.width - 2 * THUMB_INSET,
        card_rect.height - CARD_TITLE_H - 2 * THUMB_INSET,
    );
    (body.width > 0 && body.height > 0).then_some(body)
}

fn card_can_glide(card: &OverviewCard) -> bool {
    card.live && card.from_rect.is_some() && thumb_body(&card.rect).is_some()
}

/// Diff the registered thumbnails against the current model: register
/// new live cards, retarget surviving ones via `update`, drop removed
/// ones. All DWM calls happen outside the state lock.
///
/// Animation-aware: while a zoom animation runs, every card with a
/// `from_rect` gets its dest rect interpolated between the window's
/// would-be rect and its card body at the animation's current `k` (so a
/// model refresh mid-flight re-registers/retargets without snapping).
/// Rows other than the anim row additionally register at
/// [`inactive_row_opacity`]`(k)` so they fade on top of the glide;
/// cards without a `from_rect` keep static dest rects (and the same
/// fade when inactive). The painted chrome fades separately through the
/// pre-rendered step frames, see [`AnimPhase`].
fn sync_thumbnails(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let (mode, targets) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let anim = s.anim;
        let k = anim.map(|a| sync_k(&a));
        let targets: Vec<(u64, Rect, u8)> = s
            .model
            .rows
            .iter()
            .enumerate()
            .flat_map(|(ri, row)| row.cards.iter().map(move |c| (ri, c)))
            .filter(|(_, c)| c.live)
            .filter_map(|(ri, c)| {
                // Fill the whole body: DWM stretches the source to
                // rcDestination, and a filled card reads better than a
                // letterboxed one even when the aspect ratio is off.
                let body = thumb_body(&c.rect)?;
                let (dest, opacity) = match (anim, k) {
                    (Some(a), Some(k)) => {
                        let dest = match c.from_rect {
                            Some(from) => lerp_rect(&from, &body, k),
                            None => body,
                        };
                        let opacity = if a.row == ri {
                            OPAQUE
                        } else {
                            inactive_row_opacity(k)
                        };
                        (dest, opacity)
                    }
                    _ => (body, OPAQUE),
                };
                Some((c.window_id, dest, opacity))
            })
            .collect();
        (s.backdrop, targets)
    };
    let mut existing =
        std::mem::take(&mut shared.lock().unwrap_or_else(|p| p.into_inner()).thumbnails);
    if mode == BackdropMode::AlphaDim {
        drop(existing); // layered fallback: no thumbnails, placeholder bodies
        return;
    }
    let mut next: HashMap<u64, ThumbnailHandle> = HashMap::with_capacity(targets.len());
    for (wid, dest, opacity) in targets {
        let handle = match existing.remove(&wid) {
            Some(h) => h,
            None => match thumbnail::register_for_window(hwnd.0 as isize, wid) {
                Ok(h) => h,
                Err(e) => {
                    tracing::warn!("overview thumbnail register({wid}) failed: {e}");
                    continue;
                }
            },
        };
        if let Err(e) = thumbnail::update(handle.as_isize(), dest, opacity, true) {
            tracing::warn!("overview thumbnail update({wid}) failed: {e}");
            continue; // handle drops here -> unregistered
        }
        next.insert(wid, handle);
    }
    drop(existing); // windows gone from the model: unregister
    shared.lock().unwrap_or_else(|p| p.into_inner()).thumbnails = next;
}

/// Retarget thumbnails at timer cadence and blit pre-rendered chrome
/// steps without repeating the expensive full-monitor SDF render.
/// On completion, settle thumbnails on card bodies or hide the window;
/// overlay-initiated closes send `Dismissed` only after hiding.
fn on_anim_tick(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        unsafe {
            let _ = KillTimer(Some(hwnd), ANIM_TIMER_ID);
        }
        return;
    };
    let gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
    let (anim, cycle, updates) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let anim = match s.anim.as_mut() {
            Some(a) => {
                // Restart the opening clock after show-time rendering and queued
                // WM_PAINT work so neither consumes the glide duration. Closes retain
                // their back-dated start to keep an interrupted open's `k` continuous.
                if a.ticks == 0 && a.phase == AnimPhase::Opening {
                    a.started = std::time::Instant::now();
                }
                a.ticks += 1;
                *a
            }
            None => {
                drop(s);
                tracing::debug!("overview zoom cancelled: timer stopped");
                unsafe {
                    let _ = KillTimer(Some(hwnd), ANIM_TIMER_ID);
                }
                return;
            }
        };
        let k = anim_k(&anim);
        // Staged chrome fade: blit the pre-rendered step for this k when
        // it changes. Done under the state lock so a concurrent hide()'s
        // free_chrome_steps (which also takes the lock) can never delete
        // the DIB mid-blit.
        let step = chrome_step_for_k(k);
        if s.chrome_last_step != Some(step) {
            if let Some(dc) = s.chrome_steps.get(step).map(|cs| cs.mem_dc) {
                s.chrome_last_step = Some(step);
                unsafe {
                    let hdc = GetDC(Some(hwnd));
                    let _ = BitBlt(
                        hdc,
                        0,
                        0,
                        s.window_rect.width,
                        s.window_rect.height,
                        Some(HDC(dc as *mut c_void)),
                        0,
                        0,
                        SRCCOPY,
                    );
                    ReleaseDC(Some(hwnd), hdc);
                }
            }
        }
        let fade = inactive_row_opacity(k);
        let updates: Vec<(isize, Rect, u8)> = s
            .model
            .rows
            .iter()
            .enumerate()
            .flat_map(|(ri, row)| row.cards.iter().map(move |c| (ri, c)))
            .filter_map(|(ri, c)| {
                let body = thumb_body(&c.rect)?;
                let handle = s.thumbnails.get(&c.window_id)?.as_isize();
                let dest = match c.from_rect {
                    Some(from) => lerp_rect(&from, &body, k),
                    None => body,
                };
                let opacity = if ri == anim.row { OPAQUE } else { fade };
                Some((handle, dest, opacity))
            })
            .collect();
        (anim, s.cycle, updates)
    };
    // DWM calls outside the state lock.
    for (handle, dest, opacity) in updates {
        let _ = thumbnail::update(handle, dest, opacity, true);
    }
    if anim_progress(&anim) < 1.0 {
        return;
    }
    match anim.phase {
        AnimPhase::Opening => {
            if !complete_open(&shared, cycle) {
                return;
            }
            unsafe {
                let _ = KillTimer(Some(hwnd), ANIM_TIMER_ID);
            }
            tracing::debug!(
                "overview zoom finished: {:?} after {} ticks",
                anim.phase,
                anim.ticks
            );
            sync_thumbnails(hwnd);
            if !adopt_pending_hover_cache(hwnd) {
                render_overlay(hwnd);
            }
            demote_chrome_steps_to_full(hwnd);
            sync_mask(hwnd);
        }
        AnimPhase::Closing => {
            complete_close_if_current(&shared, &gate, cycle, || {
                unsafe {
                    let _ = KillTimer(Some(hwnd), ANIM_TIMER_ID);
                }
                tracing::debug!(
                    "overview zoom finished: {:?} after {} ticks",
                    anim.phase,
                    anim.ticks
                );
                release_input();
                // Hide before unregistering: tearing thumbnails down while visible
                // makes DWM briefly composite bare map chrome, causing a close flash.
                complete_close(&shared, || unsafe {
                    crate::window_ops::record_show_window("overview::close_anim_hide", hwnd);
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    let _ = ValidateRect(Some(hwnd), None);
                });
                drop_all_thumbnails(hwnd);
                free_chrome_steps(hwnd);
                drop_hover_cache(hwnd);
                drop_pending_hover_cache(hwnd);
                sync_mask(hwnd);
                send_event(close_finished_event(anim.notify, cycle));
            });
        }
    }
}

fn complete_open(shared: &Mutex<OverviewState>, cycle: u64) -> bool {
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    if s.cycle != cycle || !matches!(s.anim, Some(a) if a.phase == AnimPhase::Opening) {
        return false;
    }
    s.anim = None;
    s.chrome_last_step = None;
    true
}

fn complete_close_if_current(
    shared: &Mutex<OverviewState>,
    _gate: &MutexGuard<'_, ()>,
    cycle: u64,
    finish: impl FnOnce(),
) -> bool {
    {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        if s.cycle != cycle || !matches!(s.anim, Some(a) if a.phase == AnimPhase::Closing) {
            return false;
        }
    }
    finish();
    true
}

/// Finish a close: hide the native window first, then clear the animation and
/// the visible flag under ONE lock. Until the hide has completed the state
/// still reads "visible or closing", so the daemon keeps floats demoted under
/// an overlay that is still on screen. Clearing both together also keeps a
/// daemon refresh from seeing "open, settled" and snapping the full map back
/// right before the hide. A WM_KILLFOCUS raised by the hide finds the close
/// still in flight and is ignored.
fn complete_close(shared: &Mutex<OverviewState>, hide: impl FnOnce()) {
    hide();
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.anim = None;
    s.visible = false;
}

/// Every finished close reports back: overlay-initiated ones as a dismissal,
/// daemon-requested ones as a bare wake-up.
fn close_finished_event(notify: bool, cycle: u64) -> OverviewEvent {
    if notify {
        OverviewEvent::Dismissed { cycle }
    } else {
        OverviewEvent::CloseFinished
    }
}

#[derive(Debug, PartialEq, Eq)]
enum OverviewInputResult {
    Pass,
    Consumed,
    Repaint,
    Close,
    Event(OverviewEvent),
}

impl OverviewState {
    fn supersede_accent_frame(&mut self) {
        self.accent_render_generation = self.accent_render_generation.wrapping_add(1);
    }

    fn invalidate_accent_frame(&mut self) {
        self.needs_full_render = true;
        self.supersede_accent_frame();
    }

    fn begin_accent_frame(&mut self) -> AccentFrame {
        self.supersede_accent_frame();
        AccentFrame {
            model: self.model.clone(),
            selected: self.selected,
            rect: self.window_rect,
            mode: self.backdrop,
            thumb_wids: self.thumbnails.keys().copied().collect(),
            cycle: self.cycle,
            generation: self.accent_render_generation,
        }
    }

    fn accept_accent_frame(&mut self, frame: &AccentFrame) -> bool {
        let current = self.visible
            && self.cycle == frame.cycle
            && self.accent_render_generation == frame.generation
            && self.model == frame.model
            && self.selected == frame.selected
            && self.window_rect == frame.rect
            && self.backdrop == frame.mode
            && self.thumbnails.len() == frame.thumb_wids.len()
            && self
                .thumbnails
                .keys()
                .all(|wid| frame.thumb_wids.contains(wid))
            && !(self.anim.is_some() && !self.chrome_steps.is_empty());
        if !current && self.visible {
            self.needs_full_render = true;
        }
        current
    }

    fn queue_snapshot_repaint(&mut self, snapshot_only: bool) -> Option<u64> {
        if is_closing_state(self)
            || (snapshot_only
                && !self
                    .model
                    .rows
                    .iter()
                    .any(|row| row.cards.iter().any(|card| card.snapshot)))
            || self.snapshot_repaint_pending == Some(self.cycle)
        {
            return None;
        }
        self.snapshot_repaint_pending = Some(self.cycle);
        Some(self.cycle)
    }

    fn take_snapshot_repaint(&mut self, cycle: u64) -> bool {
        if self.snapshot_repaint_pending != Some(cycle) {
            return false;
        }
        self.snapshot_repaint_pending = None;
        self.is_current_cycle(cycle) && !is_closing_state(self)
    }

    fn alpha_render_superseded(
        &self,
        cycle: u64,
        generation: u64,
        snapshot_generation: u64,
        rendered_snapshot: bool,
    ) -> bool {
        self.visible
            && (self.cycle != cycle || self.alpha_render_generation != generation)
            && (rendered_snapshot || self.alpha_snapshot_generation != snapshot_generation)
    }

    fn is_current_cycle(&self, cycle: u64) -> bool {
        self.cycle == cycle
    }

    fn dismisses_on_focus_loss(&self) -> bool {
        !is_closing_state(self)
    }

    fn cancel_pending_input(&mut self) {
        self.input_generation = None;
        self.pending_move = false;
        self.deferred_keys.clear();
    }

    fn cancel_window_move(&mut self, generation: u32) {
        if self.input_generation == Some(generation) && self.pending_move {
            self.pending_move = false;
            self.deferred_keys.clear();
        }
    }

    fn move_window_event(
        &mut self,
        forward: bool,
        binding_generation: Option<u64>,
    ) -> Option<OverviewEvent> {
        if is_closing_state(self) {
            return None;
        }
        let generation = self.input_generation?;
        let window_id = self.selection_window_id()?;
        self.pending_move = true;
        Some(OverviewEvent::MoveWindow {
            window_id,
            forward,
            generation,
            binding_generation,
        })
    }

    fn activation_event(&self) -> Option<OverviewEvent> {
        self.selection_window_id()
            .map(OverviewEvent::ActivateWindow)
    }

    fn complete_window_move(
        &mut self,
        model: OverviewModel,
        wid: u64,
        generation: u32,
    ) -> Option<bool> {
        if self.input_generation != Some(generation) || is_closing_state(self) || !self.pending_move
        {
            return None;
        }
        let previous_selection = self.selected;
        let model_changed = apply_model_update(self, model);
        self.selected = locate_card(&self.model, wid).or(self.selected);
        let selection_changed = self.selected != previous_selection;
        if selection_changed && !model_changed {
            self.invalidate_accent_frame();
        }
        self.pending_move = false;
        Some(model_changed || selection_changed)
    }

    fn handle_input(&mut self, input: impl Into<InputKey>) -> OverviewInputResult {
        let InputKey { key: vk, binding } = input.into();
        if is_closing_state(self) || self.input_generation.is_none() {
            return OverviewInputResult::Consumed;
        }
        if matches!(self.anim, Some(a) if a.phase == AnimPhase::Opening) && vk != VK_ESCAPE.0 {
            return OverviewInputResult::Consumed;
        }
        if vk == VK_ESCAPE.0 {
            self.cancel_pending_input();
            return OverviewInputResult::Close;
        }
        let supported = matches!(vk, OVERVIEW_MOVE_UP | OVERVIEW_MOVE_DOWN | OVERVIEW_NOOP | 0x0D | 0x25..=0x28 | 0x31..=0x39);
        if !supported {
            return OverviewInputResult::Pass;
        }
        // A mapped action whose binds a reload has replaced is dropped, whether
        // it is fresh from the hook or replayed after a pending move.
        if binding.is_some_and(|generation| {
            generation != crate::keyboard_hook::current_binding_generation()
        }) {
            return OverviewInputResult::Consumed;
        }
        if self.pending_move {
            self.deferred_keys.push_back(InputKey { key: vk, binding });
            return OverviewInputResult::Consumed;
        }
        let event = if vk == OVERVIEW_MOVE_UP || vk == OVERVIEW_MOVE_DOWN {
            self.move_window_event(vk == OVERVIEW_MOVE_DOWN, binding)
        } else if vk == VK_RETURN.0 {
            self.activation_event()
        } else if (0x31..=0x39).contains(&vk) {
            Some(OverviewEvent::SwitchWorkspace {
                monitor_id: self.monitor_id,
                workspace_index: (vk - 0x31) as usize,
            })
        } else if vk == OVERVIEW_NOOP {
            None
        } else {
            return if self.move_selection(vk) {
                OverviewInputResult::Repaint
            } else {
                OverviewInputResult::Consumed
            };
        };
        event.map_or(OverviewInputResult::Consumed, OverviewInputResult::Event)
    }

    fn next_input(&mut self, input: &mut Option<InputKey>) -> Option<OverviewInputResult> {
        if input.is_some_and(|input| input.key == VK_ESCAPE.0) {
            return input.take().map(|key| self.handle_input(key));
        }
        self.next_deferred_input()
            .or_else(|| input.take().map(|key| self.handle_input(key)))
    }

    fn next_deferred_input(&mut self) -> Option<OverviewInputResult> {
        if self.pending_move {
            return None;
        }
        self.deferred_keys
            .pop_front()
            .map(|key| self.handle_input(key))
    }

    fn selection_window_id(&self) -> Option<u64> {
        let (ri, ci) = self.selected?;
        self.model
            .rows
            .get(ri)
            .and_then(|r| r.cards.get(ci))
            .map(|c| c.window_id)
    }

    fn card_at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        for (ri, row) in self.model.rows.iter().enumerate() {
            for (ci, card) in row.cards.iter().enumerate() {
                if rect_contains(&card.rect, x, y) {
                    return Some((ri, ci));
                }
            }
        }
        None
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        self.model
            .rows
            .iter()
            .position(|r| rect_contains(&r.panel, x, y))
    }

    fn move_selection(&mut self, key: u16) -> bool {
        let Some((ri, ci)) = self.selected else {
            self.selected = selection_from_model(&self.model);
            return self.selected.is_some();
        };
        match next_selection(&self.model, ri, ci, key) {
            Some(new) if new != (ri, ci) => {
                self.selected = Some(new);
                true
            }
            _ => false,
        }
    }
}

fn next_selection(model: &OverviewModel, ri: usize, ci: usize, key: u16) -> Option<(usize, usize)> {
    let rows = &model.rows;
    let cur = rows.get(ri)?.cards.get(ci)?;
    let cur_cx = cur.rect.x + cur.rect.width / 2;
    if key == VK_LEFT.0 || key == VK_RIGHT.0 {
        let row = &rows[ri];
        let mut order: Vec<usize> = (0..row.cards.len()).collect();
        order.sort_by_key(|&i| row.cards[i].rect.x);
        let pos = order.iter().position(|&i| i == ci)?;
        let next = if key == VK_LEFT.0 {
            pos.checked_sub(1)?
        } else {
            pos + 1
        };
        order.get(next).map(|&i| (ri, i))
    } else {
        let mut candidates: Box<dyn Iterator<Item = usize>> = if key == VK_UP.0 {
            Box::new((0..ri).rev())
        } else {
            Box::new(ri + 1..rows.len())
        };
        let target_row = candidates.find(|&i| !rows[i].cards.is_empty())?;
        let best = rows[target_row]
            .cards
            .iter()
            .enumerate()
            .min_by_key(|(_, c)| (c.rect.x + c.rect.width / 2 - cur_cx).abs())?
            .0;
        Some((target_row, best))
    }
}

fn handle_key_down(hwnd: HWND, key: InputKey) -> bool {
    dispatch_pending_input(hwnd, Some(key))
}

fn dispatch_pending_input(hwnd: HWND, mut input: Option<InputKey>) -> bool {
    let Some(shared) = state_arc(hwnd) else {
        return false;
    };
    let mut consumed = true;
    loop {
        let result = shared
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .next_input(&mut input);
        let Some(result) = result else {
            break;
        };
        consumed = dispatch_input_result(hwnd, result);
    }
    consumed
}

fn dispatch_input_result(hwnd: HWND, result: OverviewInputResult) -> bool {
    match result {
        OverviewInputResult::Pass => return false,
        OverviewInputResult::Consumed => {}
        OverviewInputResult::Close => user_close_all(None),
        OverviewInputResult::Event(event) => send_event(event),
        OverviewInputResult::Repaint => {
            render_overlay(hwnd);
            sync_mask(hwnd);
        }
    }
    true
}

fn handle_mouse_button(hwnd: HWND, x: i32, y: i32, middle: bool) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let (card_hit, row_hit, monitor_id) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        // Mid-animation clicks are ignored: the thumbnails are still in
        // flight (open) or the close is already committed.
        if !s.visible || s.anim.is_some() {
            return;
        }
        (
            s.card_at(x, y)
                .and_then(|(ri, ci)| s.model.rows.get(ri).and_then(|r| r.cards.get(ci)))
                .map(|c| c.window_id),
            s.row_at(x, y)
                .and_then(|ri| s.model.rows.get(ri))
                .map(|r| r.workspace_index),
            s.monitor_id,
        )
    };
    if middle {
        if let Some(wid) = card_hit {
            send_event(OverviewEvent::CloseWindow(wid));
        }
        return;
    }
    match (card_hit, row_hit) {
        (Some(wid), _) => send_event(OverviewEvent::ActivateWindow(wid)),
        (None, Some(ws_idx)) => send_event(OverviewEvent::SwitchWorkspace {
            monitor_id,
            workspace_index: ws_idx,
        }),
        (None, None) => user_close_all(None),
    }
}

/// Hover guard: the `(old, new)` card pair to repaint for a hit-test
/// result, or `None` when the hovered card did not change — plain mouse
/// movement inside (or outside) the same card must repaint nothing.
type CardIdx = Option<(usize, usize)>;
fn hover_transition(prev: CardIdx, hit: CardIdx) -> Option<(CardIdx, CardIdx)> {
    (hit != prev).then_some((prev, hit))
}

fn handle_mouse_move(hwnd: HWND, x: i32, y: i32) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let (old, new) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        if !s.visible || s.anim.is_some() {
            return;
        }
        if !s.mouse_tracking_armed {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            if unsafe { TrackMouseEvent(&mut tme) }.is_ok() {
                s.mouse_tracking_armed = true;
            }
        }
        let hit = s.card_at(x, y);
        let Some(transition) = hover_transition(s.hovered, hit) else {
            return;
        };
        s.hovered = hit;
        transition
    };
    // Cached-base repaint of just the two affected cards; the full
    // render only happens when the cache isn't available (AlphaDim).
    if !hover_repaint(hwnd, old, new) {
        render_overlay(hwnd);
    }
}

unsafe extern "system" fn overview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ACTIVATE => {
            // Pull keyboard focus to the overlay when it becomes the
            // foreground window (SetFocus is same-thread-legal here), then
            // post the gated input claim so a synchronous WM_ACTIVATE during
            // on_anim_tick's ShowWindow(SW_HIDE) cannot re-enter OPEN_CLOSE_GATE.
            if wparam.0 & 0xFFFF != WA_INACTIVE as usize {
                let _ = SetFocus(Some(hwnd));
                crate::window_ops::record_post_message("overview::claim_input", hwnd);
                if let Err(error) =
                    PostMessageW(Some(hwnd), WM_OVERVIEW_CLAIM_INPUT, WPARAM(0), LPARAM(0))
                {
                    tracing::warn!("Failed to post overview input claim: {error}");
                }
            }
            LRESULT(0)
        }
        WM_OVERVIEW_CLAIM_INPUT => {
            if unsafe { GetActiveWindow() } == hwnd {
                if let Some(shared) = state_arc(hwnd) {
                    let _gate = OPEN_CLOSE_GATE.lock().unwrap_or_else(|p| p.into_inner());
                    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                    let visible = s.visible && !is_closing_state(&s) && is_cycle_open(s.cycle);
                    let took = visible && INPUT_SESSION.acquire_if_changed(hwnd.0 as isize);
                    if visible {
                        s.input_generation = INPUT_SESSION.target().map(|target| target.generation);
                    }
                    drop(s);
                    // Cancel pending input on the previous owner while still
                    // holding the gate so a third monitor claiming input in
                    // between cannot lose its new generation and queued keys.
                    if took {
                        cancel_pending_input_except(hwnd.0 as isize);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            // Focus moving to another monitor's overview overlay keeps the
            // multi-monitor overview open.
            if is_overview_hwnd(wparam.0 as isize) {
                return LRESULT(0);
            }
            let Some(cycle) = state_arc(hwnd).and_then(|shared| {
                let s = shared.lock().unwrap_or_else(|p| p.into_inner());
                s.dismisses_on_focus_loss().then_some(s.cycle)
            }) else {
                return LRESULT(0);
            };
            release_input();
            // Post the group close with this window's cycle so a synchronous
            // WM_KILLFOCUS cannot re-enter OPEN_CLOSE_GATE and a stale focus
            // loss cannot dismiss a reopened overview.
            crate::window_ops::record_post_message("overview::user_close", hwnd);
            if let Err(error) = PostMessageW(
                Some(hwnd),
                WM_OVERVIEW_USER_CLOSE,
                WPARAM(0),
                LPARAM(cycle as isize),
            ) {
                tracing::warn!("Failed to post overview user close: {error}");
            }
            LRESULT(0)
        }
        WM_OVERVIEW_USER_CLOSE => {
            user_close_all(Some(lparam.0 as u64));
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1), // double-buffered WM_PAINT, no erase
        WM_OVERVIEW_START_ANIM => {
            // SetTimer on the overlay's own thread so WM_TIMER lands here.
            unsafe {
                SetTimer(Some(hwnd), ANIM_TIMER_ID, ANIM_TICK_MS, None);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == ANIM_TIMER_ID {
                on_anim_tick(hwnd);
            }
            LRESULT(0)
        }
        WM_PAINT => {
            paint_frame(hwnd);
            LRESULT(0)
        }
        WM_OVERVIEW_SNAPSHOT_READY => {
            if state_arc(hwnd).is_some_and(|shared| {
                shared
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .take_snapshot_repaint(lparam.0 as u64)
            }) {
                render_overlay(hwnd);
            }
            LRESULT(0)
        }
        WM_OVERVIEW_REPLAY_INPUT => {
            let generation = lparam.0 as u32;
            if !is_input_session_current(generation) {
                return LRESULT(0);
            }
            dispatch_pending_input(hwnd, None);
            LRESULT(0)
        }
        WM_OVERVIEW_NAVIGATE => {
            let (target, key) = decode_input(hwnd, wparam, lparam);
            let visible = state_arc(hwnd)
                .is_some_and(|shared| shared.lock().unwrap_or_else(|p| p.into_inner()).visible);
            if let Some(key) = INPUT_SESSION.posted_key(visible, target, key) {
                handle_key_down(hwnd, key);
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if handle_key_down(hwnd, InputKey::from(wparam.0 as u16)) {
                LRESULT(0)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_LBUTTONDOWN | WM_MBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            handle_mouse_button(hwnd, x, y, msg == WM_MBUTTONDOWN);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            handle_mouse_move(hwnd, x, y);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            let old = state_arc(hwnd).and_then(|shared| {
                let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
                s.mouse_tracking_armed = false;
                s.hovered.take()
            });
            if old.is_some() && !hover_repaint(hwnd, old, None) {
                render_overlay(hwnd);
            }
            LRESULT(0)
        }
        WM_WINDOWPOSCHANGING => {
            // Pin the overlay to the monitor rect it was shown at: a third-party
            // Alt-drag tool (e.g. AltSnap) can otherwise move this interactive
            // overlay. Override the requested move/size back to `window_rect`
            // while visible. `try_lock` avoids any chance of a re-entrant
            // deadlock if a SetWindowPos on this window fires while the state
            // lock is held; SWP_NOMOVE/NOSIZE callers (the topmost re-assert)
            // are unaffected because the system ignores the coords then.
            let rect = OVERLAY_STATES
                .try_lock()
                .ok()
                .and_then(|map| map.get(&(hwnd.0 as isize)).cloned())
                .and_then(|shared| {
                    shared
                        .try_lock()
                        .ok()
                        .filter(|s| s.visible)
                        .map(|s| s.window_rect)
                });
            if let (Some(r), Some(wp)) = (rect, (lparam.0 as *mut WINDOWPOS).as_mut()) {
                wp.x = r.x;
                wp.y = r.y;
                wp.cx = r.width;
                wp.cy = r.height;
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// Re-render the current state. Accent modes invalidate the window so the
/// UI thread repaints through WM_PAINT; the layered fallback re-renders
/// the DIB and pushes it with `UpdateLayeredWindow` directly (safe from
/// any thread, same contract as `BorderFrame::render_and_update`). No-op
/// while hidden.
fn render_overlay(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let (mode, visible) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        (s.backdrop, s.visible)
    };
    if !visible {
        return;
    }
    if mode != BackdropMode::AlphaDim {
        // Model/selection changed: the cached working frame is stale —
        // the next WM_PAINT must re-render (and rebuild the cache)
        // instead of re-blitting it.
        {
            let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
            s.invalidate_accent_frame();
        }
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        return;
    }
    let (model, hovered, selected, rect, cycle, generation, snapshot_generation, rendered_snapshot) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        if !s.visible {
            return;
        }
        s.alpha_render_generation = s.alpha_render_generation.wrapping_add(1);
        let rendered_snapshot = s
            .model
            .rows
            .iter()
            .any(|row| row.cards.iter().any(|card| card.snapshot));
        if rendered_snapshot {
            s.alpha_snapshot_generation = s.alpha_snapshot_generation.wrapping_add(1);
        }
        (
            s.model.clone(),
            s.hovered,
            s.selected,
            s.window_rect,
            s.cycle,
            s.alpha_render_generation,
            s.alpha_snapshot_generation,
            rendered_snapshot,
        )
    };
    if rect.width <= 0 || rect.height <= 0 {
        return;
    }
    unsafe { render_and_update(hwnd, rect, &model, hovered, selected) }
    let needs_redraw = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.alpha_render_superseded(cycle, generation, snapshot_generation, rendered_snapshot)
    };
    if needs_redraw {
        post_snapshot_repaint(hwnd, &shared, false);
    }
}

/// A frame rendered into a premultiplied 32bpp top-down DIB, selected
/// into a memory DC and ready to push (`UpdateLayeredWindow` or `BitBlt`).
struct FrameDib {
    hdc_screen: HDC,
    mem_dc: HDC,
    hbitmap: HBITMAP,
    old_bmp: HGDIOBJ,
    /// Raw DIB bits (`w*h` u32 pixels), valid while `hbitmap` lives.
    /// Lets [`build_chrome_steps`] derive the faded step copies from the
    /// rendered frame without another SDF pass.
    bits: *mut u32,
}

struct FrameInput<'a> {
    model: &'a OverviewModel,
    hovered: Option<(usize, usize)>,
    selected: Option<(usize, usize)>,
    mode: BackdropMode,
    thumb_wids: &'a HashSet<u64>,
}

/// Render the frame up to (but not including) the premultiply: shapes
/// and GDI content settled in the DIB (straight color), region alpha in
/// the returned plane. Snapshot bodies get their bottom corners masked
/// back to the card rounding (a square `StretchDIBits` would overflow
/// it). Callers finish with [`finish_alpha`] and release with
/// [`release_frame_dib`].
unsafe fn render_frame_straight(w: i32, h: i32, input: &FrameInput) -> Option<(FrameDib, Vec<u8>)> {
    let bmi = top_down_bmi(w, h);
    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;

    let hdc_screen = GetDC(None);
    let mem_dc = CreateCompatibleDC(Some(hdc_screen));
    let old_bmp = SelectObject(mem_dc, hbitmap.into());

    // Flush GDI before the direct-bit shape pass.
    fill(mem_dc, &Rect::new(0, 0, w, h), BACKDROP_BG);
    let _ = GdiFlush();

    let backdrop_alpha = backdrop_alpha(input.mode, input.model.background_opacity);
    let mut alpha = vec![backdrop_alpha; (w * h) as usize];

    // Rounded shapes write directly into the DIB bits.
    let saves = {
        let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
        draw_shapes(pixels, &mut alpha, w, h, input);
        // Save the pixels a square snapshot blit is about to overflow.
        save_snapshot_corners(pixels, w, h, input)
    };

    // Flush GDI text and icons before the direct-bit masking pass.
    draw_content(mem_dc, input.model, input.thumb_wids);
    let _ = GdiFlush();

    let pixels = std::slice::from_raw_parts_mut(bits as *mut u32, (w * h) as usize);
    mask_snapshot_corners(pixels, w, h, &saves);

    Some((
        FrameDib {
            hdc_screen,
            mem_dc,
            hbitmap,
            old_bmp,
            bits: bits as *mut u32,
        },
        alpha,
    ))
}

/// Render the frame into a top-down 32bpp DIB: SDF-anti-aliased shapes
/// straight into the bits (color plane + region-alpha plane), GDI for
/// text and icons only, then premultiply. Caller must pass the result to
/// [`release_frame_dib`] after use.
unsafe fn build_frame_dib(w: i32, h: i32, input: &FrameInput) -> Option<FrameDib> {
    let (dib, mut alpha) = render_frame_straight(w, h, input)?;
    let pixels = std::slice::from_raw_parts_mut(dib.bits, (w * h) as usize);
    finish_alpha(pixels, &mut alpha, w, h, input.model);
    Some(dib)
}

/// Saved straight-color pixels under one snapshot card's bottom-corner
/// squares, captured before the GDI pass draws the (square) snapshot.
struct CornerSave {
    body: Rect,
    /// Body rounding radius: card radius minus the body inset, so the
    /// mask follows the inner edge of the card frame.
    radius: f32,
    squares: [Rect; 2],
    saved: [Vec<u32>; 2],
}

/// Copy the bottom-corner pixels of every snapshot card out of the
/// frame before the GDI snapshot blits overwrite them. Targets mirror
/// [`draw_content`]'s snapshot condition, minus the cache-hit check —
/// saving a corner that ends up untouched restores identical pixels.
fn save_snapshot_corners(pixels: &[u32], w: i32, h: i32, input: &FrameInput) -> Vec<CornerSave> {
    let mut saves = Vec::new();
    let cards = input
        .model
        .rows
        .iter()
        .flat_map(|r| r.cards.iter())
        .filter(|c| c.snapshot && !input.thumb_wids.contains(&c.window_id));
    for card in cards {
        let Some(body) = thumb_body(&card.rect) else {
            continue;
        };
        let radius = (card_radius(&card.rect) - THUMB_INSET as f32).max(0.0);
        let squares = bottom_corner_squares(&body, radius);
        let saved = squares.map(|sq| {
            let (x0, x1, y0, y1) = clip_rect(&sq, w, h);
            let mut buf = Vec::with_capacity(((x1 - x0).max(0) * (y1 - y0).max(0)) as usize);
            for y in y0..y1 {
                let row = (y * w) as usize;
                buf.extend_from_slice(&pixels[row + x0 as usize..row + x1 as usize]);
            }
            buf
        });
        saves.push(CornerSave {
            body,
            radius,
            squares,
            saved,
        });
    }
    saves
}

/// Blend the snapshot corners back toward the saved pixels outside the
/// body's bottom rounding: `pixel = lerp(saved, snapshot, coverage)` —
/// the square overflow disappears, anti-aliased along the arc.
fn mask_snapshot_corners(pixels: &mut [u32], w: i32, h: i32, saves: &[CornerSave]) {
    for save in saves {
        for (sq, saved) in save.squares.iter().zip(&save.saved) {
            let (x0, x1, y0, y1) = clip_rect(sq, w, h);
            let mut s = saved.iter();
            for y in y0..y1 {
                let row = (y * w) as usize;
                for x in x0..x1 {
                    let &base = s.next().expect("saved buffer matches clip");
                    let cov = bottom_round_cov(x, y, &save.body, save.radius);
                    if cov < 1.0 {
                        let i = row + x as usize;
                        pixels[i] = lerp_color(base, pixels[i], cov);
                    }
                }
            }
        }
    }
}

fn top_down_bmi(w: i32, h: i32) -> BITMAPINFO {
    BITMAPINFO {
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
    }
}

unsafe fn release_frame_dib(dib: FrameDib) {
    SelectObject(dib.mem_dc, dib.old_bmp);
    let _ = DeleteDC(dib.mem_dc);
    ReleaseDC(None, dib.hdc_screen);
    let _ = DeleteObject(dib.hbitmap.into());
}

/// Scale a PREMULTIPLIED frame by a global fade factor: all four
/// channels multiply by the same factor, which uniformly dims every
/// region's contribution to the DWM composition (translucent backdrop
/// tint and panels included). No-op at `fade >= 1.0`.
fn apply_frame_fade(pixels: &mut [u32], fade: f32) {
    let f = (fade.clamp(0.0, 1.0) * 256.0).round() as u32;
    if f >= 256 {
        return;
    }
    for px in pixels.iter_mut() {
        let a = ((*px >> 24) * f) >> 8;
        let r = (((*px >> 16) & 0xFF) * f) >> 8;
        let g = (((*px >> 8) & 0xFF) * f) >> 8;
        let b = ((*px & 0xFF) * f) >> 8;
        *px = a << 24 | r << 16 | g << 8 | b;
    }
}

/// Pre-render the staged chrome-fade DIBs, one per
/// [`CHROME_FADE_FACTORS`] entry, from the current state. Called from
/// `show()` BEFORE the window shows and the animation clock starts.
/// The expensive full-monitor SDF render (~40-50ms at 5120x1440 in
/// debug) runs exactly ONCE — the full-strength last step; every other
/// step is a copy of that premultiplied frame scaled by its fade factor
/// ([`apply_frame_fade`]), built on parallel threads. The copies are
/// memory-bandwidth bound (a few ms for ~28MB each), so the whole
/// pre-render adds roughly one SDF pass to time-to-first-frame.
/// All-or-nothing: a failed step frees the built ones and the open
/// falls back to full-strength chrome at once. Memory: w*h*4 bytes per
/// step (~28MB at 5120x1440); the faded copies live only while the
/// open glide runs (freed at settle, rebuilt at close-start), the full
/// frame and the primed hover cache persist until hide.
///
/// The same render also primes the hover cache ([`PendingHoverCache`]):
/// the straight pixel/alpha buffers are kept and a copy of the
/// premultiplied frame becomes the cache's working DIB, so the
/// open-settle needs no second SDF pass when the model is unchanged.
fn build_chrome_steps(hwnd: HWND, w: i32, h: i32) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    free_chrome_steps(hwnd); // defensive: a re-show without hide would leak
    drop_pending_hover_cache(hwnd);
    if w <= 0 || h <= 0 {
        return;
    }
    let begun = std::time::Instant::now();
    let (model, selected, mode, thumb_wids) = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        (
            s.model.clone(),
            s.selected,
            s.backdrop,
            s.thumbnails.keys().copied().collect::<HashSet<u64>>(),
        )
    };
    let input = FrameInput {
        model: &model,
        hovered: None,
        selected,
        mode,
        thumb_wids: &thumb_wids,
    };
    let Some((full, mut alpha)) = (unsafe { render_frame_straight(w, h, &input) }) else {
        tracing::warn!(
            "overview chrome fade: step pre-render failed, falling back to chrome-at-once"
        );
        return;
    };
    let len = w as usize * h as usize;
    // Keep the straight buffers (pre-premultiply pixels + region alpha):
    // the hover cache adopts them at open-settle, eliminating the second
    // full-monitor SDF render per open.
    let pixels = unsafe { std::slice::from_raw_parts_mut(full.bits, len) };
    let base_pixels = pixels.to_vec();
    let base_alpha = alpha.clone();
    finish_alpha(pixels, &mut alpha, w, h, &model);
    // Keep the DIB selected into its memory DC for the tick blits; only
    // the screen DC is released.
    unsafe { ReleaseDC(None, full.hdc_screen) };
    let rendered = begun.elapsed();
    // GdiFlush already ran in render_frame_straight: the bits are settled.
    let src: &[u32] = unsafe { std::slice::from_raw_parts(full.bits, len) };

    // The last factor is 1.0 (test-enforced) — that's `full` itself;
    // every earlier factor gets a blank DIB filled by copy + fade below.
    let (_, faded_factors) = CHROME_FADE_FACTORS
        .split_last()
        .expect("CHROME_FADE_FACTORS is non-empty");
    let full_step = ChromeStep {
        mem_dc: full.mem_dc.0 as isize,
        hbitmap: full.hbitmap.0 as isize,
        old_bmp: full.old_bmp.0 as isize,
        bits: full.bits as isize,
    };
    let mut steps = Vec::with_capacity(CHROME_FADE_FACTORS.len());
    for _ in faded_factors {
        match unsafe { create_step_dib(w, h) } {
            Some(st) => steps.push(st),
            None => {
                steps.push(full_step);
                for st in steps {
                    unsafe { free_chrome_step(st) };
                }
                tracing::warn!(
                    "overview chrome fade: step pre-render failed, falling back to chrome-at-once"
                );
                return;
            }
        }
    }
    // One more copy of the full premultiplied frame: the hover cache's
    // working DIB (mutated by hover repaints once settled — it can't
    // share the full step, which must stay pristine for close blits).
    let pending_dib = unsafe { create_step_dib(w, h) };
    // Each thread owns one destination slice; the source is shared
    // read-only. Bandwidth-bound, so this is a few ms even in debug.
    std::thread::scope(|scope| {
        let copies = steps
            .iter()
            .zip(faded_factors.iter().copied())
            .chain(pending_dib.iter().map(|st| (st, 1.0)));
        for (st, fade) in copies {
            let buf = unsafe { std::slice::from_raw_parts_mut(st.bits as *mut u32, len) };
            scope.spawn(move || {
                buf.copy_from_slice(src);
                apply_frame_fade(buf, fade);
            });
        }
    });
    steps.push(full_step);
    let pending = pending_dib.map(|st| PendingHoverCache {
        cache: HoverCache {
            work_dc: st.mem_dc,
            work_bmp: st.hbitmap,
            work_old: st.old_bmp,
            work_bits: st.bits,
            work_alpha: alpha,
            base_pixels,
            base_alpha,
            w,
            h,
        },
        model,
        selected,
        thumb_wids,
    });
    tracing::debug!(
        "overview chrome fade: {} steps pre-rendered in {:?} (SDF render {:?}, faded copies {:?}, hover cache primed: {})",
        steps.len(),
        begun.elapsed(),
        rendered,
        begun.elapsed() - rendered,
        pending.is_some()
    );
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    s.chrome_last_step = Some(0); // step 0 is what the first WM_PAINT blits
    s.chrome_steps = steps;
    s.pending_hover_cache = pending;
}

unsafe fn create_step_dib(w: i32, h: i32) -> Option<ChromeStep> {
    let bmi = top_down_bmi(w, h);
    let mut bits: *mut c_void = std::ptr::null_mut();
    let hbitmap = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    let mem_dc = CreateCompatibleDC(None);
    let old_bmp = SelectObject(mem_dc, hbitmap.into());
    Some(ChromeStep {
        mem_dc: mem_dc.0 as isize,
        hbitmap: hbitmap.0 as isize,
        old_bmp: old_bmp.0 as isize,
        bits: bits as isize,
    })
}

unsafe fn free_chrome_step(st: ChromeStep) {
    let dc = HDC(st.mem_dc as *mut c_void);
    SelectObject(dc, HGDIOBJ(st.old_bmp as *mut c_void));
    let _ = DeleteDC(dc);
    let _ = DeleteObject(HGDIOBJ(st.hbitmap as *mut c_void));
}

/// Free every pre-rendered fade step, the retained full-strength frame
/// included (hide, close finish, overlay drop). Everything is taken
/// under the state lock and every blit also runs under it, so the GDI
/// deletes can never race an in-flight blit.
fn free_chrome_steps(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let (steps, full) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        s.chrome_last_step = None;
        (std::mem::take(&mut s.chrome_steps), s.chrome_full.take())
    };
    for st in steps.into_iter().chain(full) {
        unsafe { free_chrome_step(st) };
    }
}

/// Retain only the full frame at open-settle, saving three w*h*4-byte
/// faded copies (~85MB at 5120x1440) until the close rebuilds them.
/// Returns frames for the caller to free; no-op without a full step set.
fn take_faded_steps(s: &mut OverviewState) -> Vec<ChromeStep> {
    if s.chrome_steps.len() != CHROME_FADE_FACTORS.len() {
        return Vec::new();
    }
    let mut steps = std::mem::take(&mut s.chrome_steps);
    let full = steps.pop().expect("step set is non-empty");
    if let Some(old) = s.chrome_full.replace(full) {
        steps.push(old); // defensive: free a stale retained frame too
    }
    steps
}

fn demote_chrome_steps_to_full(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let faded = take_faded_steps(&mut shared.lock().unwrap_or_else(|p| p.into_inner()));
    for st in faded {
        unsafe { free_chrome_step(st) };
    }
}

/// Regenerate the faded step DIBs from the full-strength frame retained
/// at open-settle so the close can run its staged fade-down: the same
/// parallel memcpy+fade as the show-time pre-render (a few ms,
/// bandwidth-bound). All-or-nothing — on failure everything is freed
/// and the close keeps full-strength chrome (mirrors the open's
/// chrome-at-once fallback). No-op when the show-time set is still
/// alive (Esc-mid-open) or nothing was retained. Runs entirely under
/// the state lock, so blits and frees can never race it.
fn rebuild_faded_chrome_steps(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    if !s.chrome_steps.is_empty() {
        return;
    }
    let Some(full) = s.chrome_full.take() else {
        return;
    };
    let len = s.window_rect.width as usize * s.window_rect.height as usize;
    if full.bits == 0 || len == 0 {
        s.chrome_full = Some(full);
        return;
    }
    let (w, h) = (s.window_rect.width, s.window_rect.height);
    let src: &[u32] = unsafe { std::slice::from_raw_parts(full.bits as *const u32, len) };
    let (_, faded_factors) = CHROME_FADE_FACTORS
        .split_last()
        .expect("CHROME_FADE_FACTORS is non-empty");
    let mut steps = Vec::with_capacity(CHROME_FADE_FACTORS.len());
    for _ in faded_factors {
        match unsafe { create_step_dib(w, h) } {
            Some(st) => steps.push(st),
            None => {
                steps.push(full);
                for st in steps {
                    unsafe { free_chrome_step(st) };
                }
                tracing::warn!(
                    "overview chrome fade: close-start step rebuild failed, chrome stays at full strength"
                );
                return;
            }
        }
    }
    std::thread::scope(|scope| {
        for (st, &fade) in steps.iter().zip(faded_factors) {
            let buf = unsafe { std::slice::from_raw_parts_mut(st.bits as *mut u32, len) };
            scope.spawn(move || {
                buf.copy_from_slice(src);
                apply_frame_fade(buf, fade);
            });
        }
    });
    steps.push(full);
    s.chrome_steps = steps;
}

/// WM_PAINT for the accent (blur) modes: double-buffer the frame in the
/// DIB and `BitBlt` it to the window DC — SRCCOPY carries the alpha
/// bytes, so DWM composites the chrome over the blurred backdrop.
/// While a zoom runs with pre-rendered fade steps, the paint blits the
/// step for the current `k` instead — a stray WM_PAINT mid-glide (model
/// refresh, occlusion) must not flash full-strength chrome.
unsafe fn paint_frame(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let Some(shared) = state_arc(hwnd) else {
        let _ = EndPaint(hwnd, &ps);
        return;
    };
    // Staged path first. The blit runs under the state lock so a
    // concurrent free_chrome_steps can't delete the DIB mid-blit.
    let staged = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let step_dc = match s.anim {
            Some(a) if s.visible && !s.chrome_steps.is_empty() => {
                let step = chrome_step_for_k(sync_k(&a));
                s.chrome_steps.get(step).map(|cs| (step, cs.mem_dc))
            }
            _ => None,
        };
        if let Some((step, dc)) = step_dc {
            let _ = BitBlt(
                hdc,
                0,
                0,
                s.window_rect.width,
                s.window_rect.height,
                Some(HDC(dc as *mut c_void)),
                0,
                0,
                SRCCOPY,
            );
            s.chrome_last_step = Some(step);
            true
        } else {
            false
        }
    };
    if staged {
        let _ = EndPaint(hwnd, &ps);
        return;
    }
    // Settled fast path: the cached working frame mirrors the window
    // content — a stray WM_PAINT (occlusion, z churn) re-blits it
    // instead of re-running the SDF render.
    let reblitted = {
        let s = shared.lock().unwrap_or_else(|p| p.into_inner());
        match &s.hover_cache {
            Some(c)
                if s.visible
                    && !s.needs_full_render
                    && c.w == s.window_rect.width
                    && c.h == s.window_rect.height =>
            {
                let _ = BitBlt(
                    hdc,
                    0,
                    0,
                    c.w,
                    c.h,
                    Some(HDC(c.work_dc as *mut c_void)),
                    0,
                    0,
                    SRCCOPY,
                );
                true
            }
            _ => false,
        }
    };
    if reblitted {
        let _ = EndPaint(hwnd, &ps);
        return;
    }
    let (frame, visible) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        (s.begin_accent_frame(), s.visible)
    };
    let mut repaint = false;
    if visible
        && frame.mode != BackdropMode::AlphaDim
        && frame.rect.width > 0
        && frame.rect.height > 0
    {
        // The cache base must be hover-free: the live hover is re-applied
        // as a card repaint inside install_hover_cache_and_blit.
        let input = FrameInput {
            model: &frame.model,
            hovered: None,
            selected: frame.selected,
            mode: frame.mode,
            thumb_wids: &frame.thumb_wids,
        };
        if let Some(cache) = build_hover_cache(frame.rect.width, frame.rect.height, &input) {
            repaint = install_hover_cache_and_blit(&shared, hdc, cache, &frame);
        }
    }
    let _ = EndPaint(hwnd, &ps);
    if repaint {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

/// Install a freshly-built hover cache, re-apply the live hover state
/// (the cache base is hover-free), and blit the working frame — all
/// under one state lock so a concurrent hide can't free it mid-blit.
unsafe fn install_hover_cache_and_blit(
    shared: &Mutex<OverviewState>,
    hdc: HDC,
    cache: HoverCache,
    frame: &AccentFrame,
) -> bool {
    let (stale, repaint) = install_hover_cache_locked(
        &mut shared.lock().unwrap_or_else(|p| p.into_inner()),
        hdc,
        cache,
        frame,
    );
    if let Some(old) = stale {
        free_hover_cache(old);
    }
    repaint
}

unsafe fn install_hover_cache_locked(
    s: &mut OverviewState,
    hdc: HDC,
    mut cache: HoverCache,
    frame: &AccentFrame,
) -> (Option<HoverCache>, bool) {
    if s.accept_accent_frame(frame) {
        if let Some(card) = s
            .hovered
            .and_then(|(ri, ci)| s.model.rows.get(ri)?.cards.get(ci))
        {
            let covered = body_is_covered(card, &s.thumbnails);
            repaint_card_in_cache(&mut cache, card, true, covered, s.model.accent_bgr);
        }
        let _ = BitBlt(
            hdc,
            0,
            0,
            cache.w,
            cache.h,
            Some(HDC(cache.work_dc as *mut c_void)),
            0,
            0,
            SRCCOPY,
        );
        s.needs_full_render = false;
        (s.hover_cache.replace(cache), false)
    } else {
        (Some(cache), s.visible)
    }
}

/// Build the hover cache from one full render: base = the hover-free
/// straight frame, working DIB = its premultiplied copy. The DIB stays
/// selected into its memory DC for the rect blits; only the screen DC
/// is released here.
unsafe fn build_hover_cache(w: i32, h: i32, input: &FrameInput) -> Option<HoverCache> {
    debug_assert!(input.hovered.is_none(), "cache base must be hover-free");
    let (dib, mut alpha) = render_frame_straight(w, h, input)?;
    let len = (w * h) as usize;
    let pixels = std::slice::from_raw_parts_mut(dib.bits, len);
    let base_pixels = pixels.to_vec();
    let base_alpha = alpha.clone();
    finish_alpha(pixels, &mut alpha, w, h, input.model);
    ReleaseDC(None, dib.hdc_screen);
    Some(HoverCache {
        work_dc: dib.mem_dc.0 as isize,
        work_bmp: dib.hbitmap.0 as isize,
        work_old: dib.old_bmp.0 as isize,
        work_bits: dib.bits as isize,
        work_alpha: alpha,
        base_pixels,
        base_alpha,
        w,
        h,
    })
}

unsafe fn free_hover_cache(cache: HoverCache) {
    free_chrome_step(ChromeStep {
        mem_dc: cache.work_dc,
        hbitmap: cache.work_bmp,
        old_bmp: cache.work_old,
        bits: cache.work_bits,
    });
}

/// Take and free the cached frame (hide, close finish, overlay drop).
/// Taken under the state lock — every blit also runs under it, so the
/// GDI deletes can never race an in-flight blit.
fn drop_hover_cache(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let cache = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .hover_cache
        .take();
    if let Some(c) = cache {
        unsafe { free_hover_cache(c) };
    }
}

fn drop_pending_hover_cache(hwnd: HWND) {
    let Some(shared) = state_arc(hwnd) else {
        return;
    };
    let pending = shared
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .pending_hover_cache
        .take();
    if let Some(p) = pending {
        unsafe { free_hover_cache(p.cache) };
    }
}

/// A pending cache is reusable only for the same model, selection,
/// thumbnail set, and size. Hover must remain absent: mouse moves are
/// blocked during animation, so no hover is baked into these frames.
fn pending_matches_state(p: &PendingHoverCache, s: &OverviewState) -> bool {
    let wids: HashSet<u64> = s.thumbnails.keys().copied().collect();
    s.visible
        && s.hovered.is_none()
        && p.model == s.model
        && p.selected == s.selected
        && p.thumb_wids == wids
        && p.cache.w == s.window_rect.width
        && p.cache.h == s.window_rect.height
}

/// Install the show-time hover cache at open-settle when it still
/// matches the live state: the settled full-strength frame is already
/// on screen (the final tick blitted the top chrome step, whose pixels
/// the cache duplicates), so no re-render OR blit is needed. Returns
/// false — pending freed, nothing installed — when the snapshot went
/// stale (mid-open refresh); the caller re-renders.
fn adopt_pending_hover_cache(hwnd: HWND) -> bool {
    let Some(shared) = state_arc(hwnd) else {
        return false;
    };
    let (stale, adopted) = {
        let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
        let Some(p) = s.pending_hover_cache.take() else {
            return false;
        };
        if pending_matches_state(&p, &s) {
            s.supersede_accent_frame();
            s.needs_full_render = false;
            (s.hover_cache.replace(p.cache), true)
        } else {
            (Some(p.cache), false)
        }
    };
    if let Some(c) = stale {
        unsafe { free_hover_cache(c) };
    }
    adopted
}

/// Whether something composites over (live DWM thumbnail) or fills
/// (cached snapshot) the card body, making a body repaint moot.
fn body_is_covered(card: &OverviewCard, thumbnails: &HashMap<u64, ThumbnailHandle>) -> bool {
    thumbnails.contains_key(&card.window_id)
        || (card.snapshot && crate::snapshot::snapshot_get(card.window_id).is_some())
}

/// Repaint one card in the cached working frame: reset its rect from the
/// hover-free base (bits + alpha), redo the card chrome at `hovered`,
/// redraw its GDI content, re-premultiply the rect. Returns the dirty
/// rect to blit, `None` when the card is fully clipped.
unsafe fn repaint_card_in_cache(
    cache: &mut HoverCache,
    card: &OverviewCard,
    hovered: bool,
    body_covered: bool,
    accent_bgr: u32,
) -> Option<Rect> {
    let (w, h) = (cache.w, cache.h);
    let (x0, x1, y0, y1) = clip_rect(&card.rect, w, h);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    // Settle any pending GDI writes before touching the bits directly.
    let _ = GdiFlush();
    let len = (w * h) as usize;
    let pixels = std::slice::from_raw_parts_mut(cache.work_bits as *mut u32, len);
    for y in y0..y1 {
        let row = (y * w) as usize;
        let (a, b) = (row + x0 as usize, row + x1 as usize);
        pixels[a..b].copy_from_slice(&cache.base_pixels[a..b]);
        cache.work_alpha[a..b].copy_from_slice(&cache.base_alpha[a..b]);
    }
    let refill_body = !body_covered;
    draw_card_chrome(
        pixels,
        &mut cache.work_alpha,
        w,
        h,
        card,
        hovered,
        refill_body,
    );
    let hdc = HDC(cache.work_dc as *mut c_void);
    SetBkMode(hdc, TRANSPARENT);
    let card_font = make_font(13, FW_NORMAL.0 as i32);
    let pill_font = make_font(11, FW_SEMIBOLD.0 as i32);
    if card_is_titled(&card.rect) {
        draw_card_title_strip(hdc, card, card_font, pill_font, accent_bgr);
        if refill_body {
            draw_card_body_icon(hdc, card);
        }
    } else {
        draw_card_compact(hdc, card, card_font, pill_font, accent_bgr);
    }
    let _ = DeleteObject(card_font.into());
    let _ = DeleteObject(pill_font.into());
    let _ = GdiFlush();
    premultiply_rect(pixels, &cache.work_alpha, w, h, &card.rect);
    Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

/// Fast path for a hover change: repaint only the affected cards (old +
/// new) in the cached working frame and blit just those dirty rects —
/// no full SDF re-render on mouse movement. Returns false when the
/// cache isn't usable (no cache, stale size, full render pending,
/// AlphaDim fallback) and the caller must fall back to a full render.
fn hover_repaint(hwnd: HWND, old: Option<(usize, usize)>, new: Option<(usize, usize)>) -> bool {
    let Some(shared) = state_arc(hwnd) else {
        return false;
    };
    let mut s = shared.lock().unwrap_or_else(|p| p.into_inner());
    let s = &mut *s;
    if s.needs_full_render || s.backdrop == BackdropMode::AlphaDim {
        return false;
    }
    let Some(cache) = s.hover_cache.as_mut() else {
        return false;
    };
    if cache.w != s.window_rect.width || cache.h != s.window_rect.height {
        return false;
    }
    let mut dirty = Vec::new();
    for (idx, hov) in [(old, false), (new, true)] {
        let Some(card) = idx.and_then(|(ri, ci)| s.model.rows.get(ri)?.cards.get(ci)) else {
            continue;
        };
        let covered = body_is_covered(card, &s.thumbnails);
        if let Some(r) =
            unsafe { repaint_card_in_cache(cache, card, hov, covered, s.model.accent_bgr) }
        {
            dirty.push(r);
        }
    }
    // Blit under the lock: a concurrent drop_hover_cache (which also
    // takes the lock) can never delete the DIB mid-blit.
    if !dirty.is_empty() {
        unsafe {
            let hdc = GetDC(Some(hwnd));
            for r in &dirty {
                let _ = BitBlt(
                    hdc,
                    r.x,
                    r.y,
                    r.width,
                    r.height,
                    Some(HDC(cache.work_dc as *mut c_void)),
                    r.x,
                    r.y,
                    SRCCOPY,
                );
            }
            ReleaseDC(Some(hwnd), hdc);
        }
    }
    true
}

unsafe fn render_and_update(
    hwnd: HWND,
    rect: Rect,
    model: &OverviewModel,
    hovered: Option<(usize, usize)>,
    selected: Option<(usize, usize)>,
) {
    let (w, h) = (rect.width, rect.height);
    // AlphaDim never registers thumbnails: pass an empty set so every
    // card keeps its placeholder body icon.
    let no_thumbs = HashSet::new();
    let input = FrameInput {
        model,
        hovered,
        selected,
        mode: BackdropMode::AlphaDim,
        thumb_wids: &no_thumbs,
    };
    let Some(dib) = build_frame_dib(w, h, &input) else {
        return;
    };
    let pt_dst = POINT {
        x: rect.x,
        y: rect.y,
    };
    let sz = SIZE { cx: w, cy: h };
    let pt_src = POINT { x: 0, y: 0 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    crate::window_ops::record_update_layered_window("overview::frame_paint", hwnd);
    let _ = UpdateLayeredWindow(
        hwnd,
        Some(dib.hdc_screen),
        Some(&pt_dst),
        Some(&sz),
        Some(dib.mem_dc),
        Some(&pt_src),
        COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );
    release_frame_dib(dib);
}

// GDI RoundRect is hard-edged, so rounded shapes use the border overlay's
// anti-aliased SDF directly in the DIB. Straight-color pixels are
// 0x00RRGGBB (BGRA in memory), unlike COLORREF's 0x00BBGGRR; colored
// values must pass through bgr_to_pixel. A parallel alpha plane tracks
// coverage-weighted region alpha; GDI supplies text and icons.

/// COLORREF (0x00BBGGRR) to DIB pixel order (0x00RRGGBB).
fn bgr_to_pixel(color: u32) -> u32 {
    (color & 0x0000_FF00) | ((color & 0xFF) << 16) | ((color >> 16) & 0xFF)
}

/// Clip `rect` to the bitmap; returns `(x0, x1, y0, y1)` half-open bounds.
fn clip_rect(rect: &Rect, w: i32, h: i32) -> (i32, i32, i32, i32) {
    (
        rect.x.clamp(0, w),
        (rect.x + rect.width).clamp(0, w),
        rect.y.clamp(0, h),
        (rect.y + rect.height).clamp(0, h),
    )
}

/// Composite `color` over one pixel at `cov` coverage: the color plane
/// lerps toward `color`, the alpha plane source-overs `region_alpha`.
fn blend_pixel(
    pixels: &mut [u32],
    alpha: &mut [u8],
    i: usize,
    color: u32,
    region_alpha: u8,
    cov: f32,
) {
    if cov >= 1.0 {
        pixels[i] = color;
        alpha[i] = region_alpha;
        return;
    }
    let dst = pixels[i];
    let lerp = |s: u32, d: u32| ((s as f32) * cov + (d as f32) * (1.0 - cov)).round() as u32;
    let r = lerp((color >> 16) & 0xFF, (dst >> 16) & 0xFF);
    let g = lerp((color >> 8) & 0xFF, (dst >> 8) & 0xFF);
    let b = lerp(color & 0xFF, dst & 0xFF);
    pixels[i] = r << 16 | g << 8 | b;
    alpha[i] = (f32::from(region_alpha) * cov + f32::from(alpha[i]) * (1.0 - cov)).round() as u8;
}

/// Fill a rounded rect with anti-aliased corners. `round_top` /
/// `round_bottom` square off that edge's corner pair by extending the SDF
/// rect past the squared edge (iteration stays clipped to `rect`), so
/// inner strips clipped by an outer rounding stay flush — card title bars
/// and panel label strips round on top, sit square on the bottom.
#[allow(clippy::too_many_arguments)] // flat pixel-pipeline params
fn sdf_fill_round(
    pixels: &mut [u32],
    alpha: &mut [u8],
    w: i32,
    h: i32,
    rect: &Rect,
    radius: f32,
    round_top: bool,
    round_bottom: bool,
    color: u32,
    region_alpha: u8,
) {
    let (x0, x1, y0, y1) = clip_rect(rect, w, h);
    if x0 >= x1 || y0 >= y1 {
        return;
    }
    // A squared edge extends the SDF rect past itself (see `ry`/`rh`
    // below), so only edges that actually round constrain the radius:
    // with one squared edge the effective height is ~2x the rect's.
    let max_rad_y = if round_top && round_bottom {
        rect.height as f32 / 2.0
    } else {
        rect.height as f32
    };
    let rad = radius.min(rect.width as f32 / 2.0).min(max_rad_y).max(0.0);
    let ext = rad.ceil() + 1.0;
    let ry = if round_top {
        rect.y as f32
    } else {
        rect.y as f32 - ext
    };
    let rh = rect.height as f32
        + if round_top { 0.0 } else { ext }
        + if round_bottom { 0.0 } else { ext };
    // Rows beyond the corner reach are exact (integer-aligned straight
    // edges have full or zero coverage); only corner rows need the SDF.
    let band = rad.ceil() as i32 + 1;
    for y in y0..y1 {
        let row = (y * w) as usize;
        let in_top = round_top && y < rect.y + band;
        let in_bottom = round_bottom && y >= rect.y + rect.height - band;
        if !in_top && !in_bottom {
            for i in row + x0 as usize..row + x1 as usize {
                pixels[i] = color;
                alpha[i] = region_alpha;
            }
            continue;
        }
        let pyf = y as f32 + 0.5;
        for x in x0..x1 {
            let sdf = rounded_rect_sdf(
                x as f32 + 0.5,
                pyf,
                rect.x as f32,
                ry,
                rect.width as f32,
                rh,
                rad,
            );
            let cov = clamp(0.5 - sdf, 0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(pixels, alpha, row + x as usize, color, region_alpha, cov);
            }
        }
    }
}

/// Stroke a rounded-rect outline `stroke` px thick, anti-aliased on both
/// edges, kept inside `rect` (PS_INSIDEFRAME semantics).
#[allow(clippy::too_many_arguments)] // flat pixel-pipeline params
fn sdf_stroke_round(
    pixels: &mut [u32],
    alpha: &mut [u8],
    w: i32,
    h: i32,
    rect: &Rect,
    radius: f32,
    stroke: f32,
    color: u32,
    region_alpha: u8,
) {
    let (x0, x1, y0, y1) = clip_rect(rect, w, h);
    if x0 >= x1 || y0 >= y1 || stroke <= 0.0 {
        return;
    }
    let rad = radius
        .min(rect.width as f32 / 2.0)
        .min(rect.height as f32 / 2.0)
        .max(0.0);
    let inner_rad = (rad - stroke).max(0.0);
    let (rxf, ryf) = (rect.x as f32, rect.y as f32);
    let (rwf, rhf) = (rect.width as f32, rect.height as f32);
    let band = (stroke + rad).ceil() as i32 + 1;
    for y in y0..y1 {
        let row = (y * w) as usize;
        let pyf = y as f32 + 0.5;
        let edge_row = y < rect.y + band || y >= rect.y + rect.height - band;
        for x in x0..x1 {
            if !edge_row && x >= rect.x + band && x < rect.x + rect.width - band {
                continue;
            }
            let pxf = x as f32 + 0.5;
            let sdf_outer = rounded_rect_sdf(pxf, pyf, rxf, ryf, rwf, rhf, rad);
            let sdf_inner = rounded_rect_sdf(
                pxf,
                pyf,
                rxf + stroke,
                ryf + stroke,
                rwf - 2.0 * stroke,
                rhf - 2.0 * stroke,
                inner_rad,
            );
            let cov = clamp(0.5 - sdf_outer, 0.0, 1.0) * clamp(sdf_inner + 0.5, 0.0, 1.0);
            if cov > 0.0 {
                blend_pixel(pixels, alpha, row + x as usize, color, region_alpha, cov);
            }
        }
    }
}

fn card_is_titled(r: &Rect) -> bool {
    r.height >= TITLED_MIN_H && r.width >= TITLED_MIN_W
}

fn card_radius(r: &Rect) -> f32 {
    (CARD_RADIUS as f32)
        .min(r.width as f32 / 2.0)
        .min(r.height as f32 / 2.0)
}

/// The two bottom-corner squares of `rect` that a square preview
/// overflows when the bottom corners round at `radius`: one SDF band
/// (radius + 1px AA) per side, clamped to the rect.
fn bottom_corner_squares(rect: &Rect, radius: f32) -> [Rect; 2] {
    let span = (radius.ceil() as i32 + 1)
        .min(rect.width.max(0))
        .min(rect.height.max(0));
    let y = rect.y + rect.height - span;
    [
        Rect::new(rect.x, y, span, span),
        Rect::new(rect.x + rect.width - span, y, span, span),
    ]
}

/// SDF coverage of pixel `(px, py)` inside `rect` rounded at the BOTTOM
/// corners by `radius` (top corners square — mirrors the squared-edge
/// trick in [`sdf_fill_round`]). 1 inside, 0 outside, anti-aliased
/// along the bottom arcs.
fn bottom_round_cov(px: i32, py: i32, rect: &Rect, radius: f32) -> f32 {
    let rad = radius
        .min(rect.width as f32 / 2.0)
        .min(rect.height as f32 / 2.0)
        .max(0.0);
    let ext = rad.ceil() + 1.0;
    let sdf = rounded_rect_sdf(
        px as f32 + 0.5,
        py as f32 + 0.5,
        rect.x as f32,
        rect.y as f32 - ext,
        rect.width as f32,
        rect.height as f32 + ext,
        rad,
    );
    clamp(0.5 - sdf, 0.0, 1.0)
}

/// Lerp two straight 0x00RRGGBB pixels: `b` at weight `t` over `a`.
fn lerp_color(a: u32, b: u32, t: f32) -> u32 {
    let lerp = |ac: u32, bc: u32| ((bc as f32) * t + (ac as f32) * (1.0 - t)).round() as u32;
    lerp((a >> 16) & 0xFF, (b >> 16) & 0xFF) << 16
        | lerp((a >> 8) & 0xFF, (b >> 8) & 0xFF) << 8
        | lerp(a & 0xFF, b & 0xFF)
}

/// Card chrome: rounded two-tone fill (title strip squared at its bottom
/// so the card's rounding clips only the top corners) and a 1px frame.
fn draw_card_shape(
    pixels: &mut [u32],
    alpha: &mut [u8],
    w: i32,
    h: i32,
    card: &OverviewCard,
    hovered: bool,
) {
    draw_card_chrome(pixels, alpha, w, h, card, hovered, true);
}

/// [`draw_card_shape`] with control over the body refill: hover repaints
/// skip it when a live thumbnail or snapshot occupies the body (the
/// cached base copy already carries those pixels).
fn draw_card_chrome(
    pixels: &mut [u32],
    alpha: &mut [u8],
    w: i32,
    h: i32,
    card: &OverviewCard,
    hovered: bool,
    refill_body: bool,
) {
    let r = &card.rect;
    let radius = card_radius(r);
    let body_bg = if hovered { CARD_HOVER_BG } else { CARD_BG };
    // The hover highlight must also lighten the title strip: a live
    // thumbnail composites over the body, hiding the body highlight.
    let title_bg = if hovered {
        CARD_TITLE_HOVER_BG
    } else {
        CARD_TITLE_BG
    };
    if card_is_titled(r) {
        let title = Rect::new(r.x, r.y, r.width, CARD_TITLE_H);
        sdf_fill_round(
            pixels, alpha, w, h, &title, radius, true, false, title_bg, OPAQUE,
        );
        if refill_body {
            let body = Rect::new(r.x, r.y + CARD_TITLE_H, r.width, r.height - CARD_TITLE_H);
            sdf_fill_round(
                pixels, alpha, w, h, &body, radius, false, true, body_bg, OPAQUE,
            );
        }
    } else {
        sdf_fill_round(pixels, alpha, w, h, r, radius, true, true, body_bg, OPAQUE);
    }
    sdf_stroke_round(pixels, alpha, w, h, r, radius, 1.0, CARD_BORDER, OPAQUE);
}

fn draw_shapes(pixels: &mut [u32], alpha: &mut [u8], w: i32, h: i32, input: &FrameInput) {
    let model = input.model;
    let (hovered, selected) = (input.hovered, input.selected);
    let panel_a = PANEL_ALPHA;
    let chrome_a = OPAQUE;
    // The SDF path writes the pixel plane directly: convert the COLORREF
    // accent to DIB pixel order (GDI passes below keep the raw BGR).
    let accent = bgr_to_pixel(model.accent_bgr);
    let accent_w = model.accent_width.max(1) as f32;
    let panel_rad = PANEL_RADIUS as f32;
    for row in &model.rows {
        let (panel_bg, strip_bg) = if row.is_active {
            (PANEL_ACTIVE_BG, LABEL_STRIP_ACTIVE_BG)
        } else {
            (PANEL_BG, LABEL_STRIP_BG)
        };
        sdf_fill_round(
            pixels, alpha, w, h, &row.panel, panel_rad, true, true, panel_bg, panel_a,
        );
        sdf_fill_round(
            pixels,
            alpha,
            w,
            h,
            &row.label_strip,
            panel_rad,
            true,
            false,
            strip_bg,
            panel_a,
        );
        // Every panel gets the neutral 1px frame; the active panel is
        // marked by an accent ring SELECT_PAD px OUTSIDE it (below),
        // mirroring the selected-card ring, so the indicator gets the
        // same breathing room instead of stroking the panel's own edge.
        sdf_stroke_round(
            pixels,
            alpha,
            w,
            h,
            &row.panel,
            panel_rad,
            1.0,
            PANEL_BORDER,
            panel_a,
        );
        if row.is_active {
            let ring = Rect::new(
                row.panel.x - SELECT_PAD,
                row.panel.y - SELECT_PAD,
                row.panel.width + 2 * SELECT_PAD,
                row.panel.height + 2 * SELECT_PAD,
            );
            sdf_stroke_round(
                pixels,
                alpha,
                w,
                h,
                &ring,
                (PANEL_RADIUS + SELECT_PAD) as f32,
                accent_w,
                accent,
                chrome_a,
            );
        }
        // Viewport ring: rounded neutral border around the in-viewport
        // cards (the daemon pre-inflates the rect by VIEWPORT_RING_PAD);
        // radius = card radius + pad so the curves feel concentric with
        // the cards inside. Drawn before the cards so partially scrolled
        // cards ride over it.
        if row.viewport.width > 0 && row.viewport.height > 0 {
            sdf_stroke_round(
                pixels,
                alpha,
                w,
                h,
                &row.viewport,
                (CARD_RADIUS + VIEWPORT_RING_PAD) as f32,
                accent_w,
                VIEWPORT_RING_COLOR,
                panel_a,
            );
        }
    }
    for (ri, row) in model.rows.iter().enumerate() {
        for (ci, card) in row.cards.iter().enumerate() {
            draw_card_shape(pixels, alpha, w, h, card, hovered == Some((ri, ci)));
        }
    }
    // Selection outline last so it rides over neighboring card edges:
    // an accent ring SELECT_PAD px outside the card at the configured
    // focus-border width, its radius enlarged by the same pad so the
    // curves stay concentric.
    if let Some(card) = selected.and_then(|(ri, ci)| model.rows.get(ri)?.cards.get(ci)) {
        let r = &card.rect;
        let outline = Rect::new(
            r.x - SELECT_PAD,
            r.y - SELECT_PAD,
            r.width + 2 * SELECT_PAD,
            r.height + 2 * SELECT_PAD,
        );
        sdf_stroke_round(
            pixels,
            alpha,
            w,
            h,
            &outline,
            card_radius(r) + SELECT_PAD as f32,
            accent_w,
            accent,
            chrome_a,
        );
    }
}

/// Force label-strip text pixels opaque (they'd dim with the panel
/// otherwise), then premultiply every pixel for the alpha-aware
/// composition (`AC_SRC_ALPHA` / DWM accent).
fn finish_alpha(pixels: &mut [u32], alpha: &mut [u8], w: i32, h: i32, model: &OverviewModel) {
    let strip_a = PANEL_ALPHA;
    let text_a = OPAQUE;
    for row in &model.rows {
        let bg = if row.is_active {
            LABEL_STRIP_ACTIVE_BG
        } else {
            LABEL_STRIP_BG
        };
        let (x0, x1, y0, y1) = clip_rect(&row.label_strip, w, h);
        for y in y0..y1 {
            for x in x0..x1 {
                let i = (y * w + x) as usize;
                // The exact-strip-alpha guard skips anti-aliased corner
                // and edge pixels so they aren't mistaken for text.
                if alpha[i] == strip_a && pixels[i] & 0x00FF_FFFF != bg {
                    alpha[i] = text_a;
                }
            }
        }
    }
    premultiply_rect(pixels, alpha, w, h, &Rect::new(0, 0, w, h));
}

/// Premultiply one rect of straight pixels with the region-alpha plane
/// (the whole-frame case is [`finish_alpha`]'s tail; hover repaints
/// re-premultiply only the repainted card rect).
fn premultiply_rect(pixels: &mut [u32], alpha: &[u8], w: i32, h: i32, rect: &Rect) {
    let (x0, x1, y0, y1) = clip_rect(rect, w, h);
    for y in y0..y1 {
        let row = (y * w) as usize;
        for i in row + x0 as usize..row + x1 as usize {
            let a32 = u32::from(alpha[i]);
            let px = pixels[i];
            let r = (px >> 16) & 0xFF;
            let g = (px >> 8) & 0xFF;
            let b = px & 0xFF;
            pixels[i] = a32 << 24 | (r * a32 / 255) << 16 | (g * a32 / 255) << 8 | (b * a32 / 255);
        }
    }
}

fn to_win_rect(r: &Rect) -> windows::Win32::Foundation::RECT {
    windows::Win32::Foundation::RECT {
        left: r.x,
        top: r.y,
        right: r.x + r.width,
        bottom: r.y + r.height,
    }
}

unsafe fn fill(hdc: HDC, r: &Rect, color: u32) {
    let brush = CreateSolidBrush(COLORREF(color));
    let _ = FillRect(hdc, &to_win_rect(r), brush);
    let _ = DeleteObject(brush.into());
}

unsafe fn make_font(height_px: i32, weight: i32) -> HFONT {
    let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    CreateFontW(
        -height_px.max(8),
        0,
        0,
        0,
        weight,
        0,
        0,
        0,
        DEFAULT_CHARSET,
        OUT_DEFAULT_PRECIS,
        CLIP_DEFAULT_PRECIS,
        CLEARTYPE_QUALITY,
        crate::tab_strip::FONT_PIPELINE_DEFAULT_PITCH_AND_FAMILY,
        windows::core::PCWSTR(face.as_ptr()),
    )
}

unsafe fn draw_text_in(hdc: HDC, text: &str, r: &Rect, color: u32, format: DRAW_TEXT_FORMAT) {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    if wide.is_empty() {
        wide.push(0);
    }
    SetTextColor(hdc, COLORREF(color));
    let mut win_rect = to_win_rect(r);
    let _ = DrawTextW(hdc, &mut wide, &mut win_rect, format);
}

/// GDI content follows the shape pass; its pixels use the existing
/// region-alpha plane when the frame is premultiplied.
unsafe fn draw_content(hdc: HDC, model: &OverviewModel, thumb_wids: &HashSet<u64>) {
    SetBkMode(hdc, TRANSPARENT);
    let accent = model.accent_bgr;
    let label_font = make_font(14, FW_SEMIBOLD.0 as i32);
    let card_font = make_font(13, FW_NORMAL.0 as i32);
    let pill_font = make_font(11, FW_SEMIBOLD.0 as i32);

    for row in &model.rows {
        draw_row_label(hdc, row, label_font);
        for card in &row.cards {
            if card_is_titled(&card.rect) {
                draw_card_title_strip(hdc, card, card_font, pill_font, accent);
                // A live thumbnail composites over the body: the painted
                // placeholder icon would bleed around its letterboxing.
                if !thumb_wids.contains(&card.window_id) {
                    let drew_snapshot = card.snapshot && draw_card_snapshot(hdc, card);
                    if !drew_snapshot {
                        draw_card_body_icon(hdc, card);
                    }
                }
            } else {
                draw_card_compact(hdc, card, card_font, pill_font, accent);
            }
        }
    }

    let _ = DeleteObject(label_font.into());
    let _ = DeleteObject(card_font.into());
    let _ = DeleteObject(pill_font.into());
}

unsafe fn draw_row_label(hdc: HDC, row: &OverviewRow, label_font: HFONT) {
    let old_font = SelectObject(hdc, label_font.into());
    let text_color = if row.is_active {
        TEXT_PRIMARY
    } else {
        TEXT_SECONDARY
    };
    let inset = Rect::new(
        row.label_strip.x + 12,
        row.label_strip.y,
        (row.label_strip.width - 16).max(1),
        row.label_strip.height,
    );
    draw_text_in(
        hdc,
        &row.label,
        &inset,
        text_color,
        DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
    SelectObject(hdc, old_font);
}

unsafe fn draw_tab_pill(hdc: HDC, pill: &Rect, n: usize, pill_font: HFONT, accent: u32) {
    fill(hdc, pill, accent);
    let old_font = SelectObject(hdc, pill_font.into());
    draw_text_in(
        hdc,
        &n.to_string(),
        pill,
        PILL_TEXT,
        DT_SINGLELINE | DT_CENTER | DT_VCENTER | DT_NOPREFIX,
    );
    SelectObject(hdc, old_font);
}

unsafe fn draw_card_title_strip(
    hdc: HDC,
    card: &OverviewCard,
    font: HFONT,
    pill_font: HFONT,
    accent: u32,
) {
    let r = &card.rect;
    let pad = 8;
    let mut text_left = r.x + pad;
    if let Some(icon_raw) = card.icon {
        if icon_raw != 0 {
            let hicon = HICON(icon_raw as *mut c_void);
            let _ = DrawIconEx(
                hdc,
                text_left,
                r.y + (CARD_TITLE_H - TITLE_ICON) / 2,
                hicon,
                TITLE_ICON,
                TITLE_ICON,
                0,
                None,
                DI_NORMAL,
            );
            text_left += TITLE_ICON + 6;
        }
    }
    let mut text_right = r.x + r.width - pad;
    if let Some(n) = card.tab_count {
        let pill_w = if n >= 10 { 24 } else { 18 };
        let pill_h = 14;
        let pill = Rect::new(
            r.x + r.width - pill_w - 6,
            r.y + (CARD_TITLE_H - pill_h) / 2,
            pill_w,
            pill_h,
        );
        draw_tab_pill(hdc, &pill, n, pill_font, accent);
        text_right = pill.x - 4;
    }
    let text_w = text_right - text_left;
    if text_w > 16 {
        let old_font = SelectObject(hdc, font.into());
        let text_rect = Rect::new(text_left, r.y, text_w, CARD_TITLE_H);
        draw_text_in(
            hdc,
            &card.title,
            &text_rect,
            TEXT_PRIMARY,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }
}

/// Card body in snapshot mode: stretch the cached capture-on-hide bitmap
/// into the body (same dest rect as a live thumbnail). The pixels land in
/// the GDI pass, so the region-alpha plane (already card-opaque from the
/// shape pass) carries them through the premultiply. Returns false when
/// nothing is cached.
unsafe fn draw_card_snapshot(hdc: HDC, card: &OverviewCard) -> bool {
    let Some(body) = thumb_body(&card.rect) else {
        return false;
    };
    let Some(snap) = crate::snapshot::snapshot_get(card.window_id) else {
        return false;
    };
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: snap.width,
            biHeight: snap.height, // bottom-up, matching the cached bits
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    SetStretchBltMode(hdc, HALFTONE);
    let _ = SetBrushOrgEx(hdc, 0, 0, None);
    // Fill the whole body (like the live thumbnails): DWM-less stretch,
    // a filled card reads better than a letterboxed one.
    let copied = StretchDIBits(
        hdc,
        body.x,
        body.y,
        body.width,
        body.height,
        0,
        0,
        snap.width,
        snap.height,
        Some(snap.bits.as_ptr().cast()),
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );
    copied > 0
}

/// Card body placeholder: a larger centered app icon. Only drawn when no
/// live thumbnail is registered for the card (the thumbnail composites
/// over this area).
unsafe fn draw_card_body_icon(hdc: HDC, card: &OverviewCard) {
    let r = &card.rect;
    let body = Rect::new(r.x, r.y + CARD_TITLE_H, r.width, r.height - CARD_TITLE_H);
    let Some(icon_raw) = card.icon else { return };
    if icon_raw == 0 {
        return;
    }
    let size = (body.height * 3 / 5).min(48).min(body.width - 8);
    if size < 16 {
        return;
    }
    let hicon = HICON(icon_raw as *mut c_void);
    let _ = DrawIconEx(
        hdc,
        body.x + (body.width - size) / 2,
        body.y + (body.height - size) / 2,
        hicon,
        size,
        size,
        0,
        None,
        DI_NORMAL,
    );
}

/// Compact cards share one vertically centered icon/title row because
/// they cannot fit separate title and body regions.
unsafe fn draw_card_compact(
    hdc: HDC,
    card: &OverviewCard,
    font: HFONT,
    pill_font: HFONT,
    accent: u32,
) {
    let r = &card.rect;
    let pad = 6;
    let inner_h = r.height - 2 * pad;
    let mut text_left = r.x + pad;

    if let Some(icon_raw) = card.icon {
        let icon_size = (inner_h * 3 / 5).clamp(0, 32);
        if icon_raw != 0 && icon_size >= 10 {
            let hicon = HICON(icon_raw as *mut c_void);
            let icon_top = r.y + (r.height - icon_size) / 2;
            let _ = DrawIconEx(
                hdc, text_left, icon_top, hicon, icon_size, icon_size, 0, None, DI_NORMAL,
            );
            text_left += icon_size + pad;
        }
    }

    let text_w = r.x + r.width - pad - text_left;
    if text_w > 24 && r.height >= 18 {
        let old_font = SelectObject(hdc, font.into());
        let text_rect = Rect::new(text_left, r.y, text_w, r.height);
        draw_text_in(
            hdc,
            &card.title,
            &text_rect,
            TEXT_PRIMARY,
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX,
        );
        SelectObject(hdc, old_font);
    }

    if let Some(n) = card.tab_count {
        let pill_w = if n >= 10 { 24 } else { 18 };
        let pill_h = 14;
        if r.width >= pill_w + 12 && r.height >= pill_h + 8 {
            let pill = Rect::new(r.x + r.width - pill_w - 4, r.y + 4, pill_w, pill_h);
            draw_tab_pill(hdc, &pill, n, pill_font, accent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_overview_controls_expire_on_release_and_reopen() {
        let session = OverviewInputSession::new();
        let mut s = overlay_state(glide_model(0));
        session.acquire(42);
        let queued_target = session.target().unwrap();
        let inputs = [
            (OverviewInput::Key(VK_RETURN.0), VK_RETURN.0),
            (OverviewInput::Key(0x31), 0x31),
            (
                OverviewInput::Action(OverviewAction::Navigate(OverviewDirection::Right), 9),
                VK_RIGHT.0,
            ),
            (
                OverviewInput::Action(OverviewAction::MoveUp, 9),
                OVERVIEW_MOVE_UP,
            ),
            (
                OverviewInput::Action(OverviewAction::MoveDown, (1 << 40) + 3),
                OVERVIEW_MOVE_DOWN,
            ),
            (
                OverviewInput::Action(OverviewAction::Noop, 9),
                OVERVIEW_NOOP,
            ),
        ];
        let round_trip = |target: OverviewInputTarget, input| {
            let (wparam, lparam) = encode_input(target, input);
            let (decoded, key) = decode_input(HWND(target.hwnd as *mut c_void), wparam, lparam);
            assert_eq!(decoded, target);
            (decoded, key)
        };
        for (input, expected) in inputs {
            let (target, key) = round_trip(queued_target, input);
            assert_eq!(key.key, expected);
            assert_eq!(
                key.binding,
                input.binding_generation(),
                "the binding generation rides with the key; native keys carry none"
            );
            assert_eq!(session.posted_key(s.visible, target, key), Some(key));
            round_trip(
                OverviewInputTarget {
                    hwnd: 42,
                    generation: u32::MAX,
                },
                input,
            );
        }

        session.release();
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::NotAnimatable
        ));
        assert!(s.visible);
        for (input, _) in inputs {
            let (target, key) = round_trip(queued_target, input);
            assert_eq!(session.posted_key(s.visible, target, key), None);
        }

        session.acquire(42);
        let reopened_target = session.target().unwrap();
        for (input, _) in inputs {
            let (target, key) = round_trip(queued_target, input);
            assert_eq!(session.posted_key(s.visible, target, key), None);
            let (target, key) = round_trip(reopened_target, input);
            assert_eq!(session.posted_key(s.visible, target, key), Some(key));
            assert_eq!(session.posted_key(false, target, key), None);
        }
    }

    #[test]
    fn alpha_snapshot_repaints_after_an_older_render_finishes_last() {
        let mut model = glide_model(0);
        model.rows[0].cards[0].snapshot = true;
        let mut s = overlay_state(model);
        s.backdrop = BackdropMode::AlphaDim;
        s.alpha_render_generation = 2;
        s.alpha_snapshot_generation = 1;
        assert!(!s.alpha_render_superseded(0, 2, 1, true));
        assert!(s.alpha_render_superseded(0, 1, 1, true));
        assert_eq!(s.queue_snapshot_repaint(true), Some(0));
        assert!(s.take_snapshot_repaint(0));
        s.visible = false;
        assert!(!s.alpha_render_superseded(0, 1, 1, true));
        s.visible = true;
        s.cycle = 1;
        s.model.rows[0].cards[0].snapshot = false;
        assert!(s.alpha_render_superseded(0, 2, 1, true));
        assert_eq!(s.queue_snapshot_repaint(true), None);
        assert_eq!(s.queue_snapshot_repaint(false), Some(1));
        assert!(s.take_snapshot_repaint(1));
        assert!(!s.alpha_render_superseded(1, 1, 1, false));
        assert!(s.alpha_render_superseded(1, 1, 0, false));
    }

    #[test]
    fn snapshot_repaints_coalesce_and_do_not_cross_cycles() {
        let mut model = glide_model(0);
        model.rows[0].cards[0].snapshot = true;
        let mut s = overlay_state(model);
        assert_eq!(s.queue_snapshot_repaint(true), Some(0));
        assert_eq!(s.queue_snapshot_repaint(true), None);
        assert!(s.take_snapshot_repaint(0));
        assert_eq!(s.queue_snapshot_repaint(true), Some(0));
        s.visible = false;
        assert!(!s.take_snapshot_repaint(0));
        assert_eq!(s.queue_snapshot_repaint(true), None);
        s.cycle = 1;
        s.visible = true;
        assert_eq!(s.queue_snapshot_repaint(true), Some(1));
        assert!(!s.take_snapshot_repaint(0));
        assert!(s.take_snapshot_repaint(1));
        assert_eq!(s.queue_snapshot_repaint(true), Some(1));
    }

    #[test]
    fn directional_navigation_uses_arrow_selection_rules() {
        let mut model = glide_model(0);
        model.rows[0].cards[0].rect = Rect::new(0, 0, 100, 100);
        let mut right = model.rows[0].cards[0].clone();
        right.window_id = 8;
        right.rect.x = 200;
        model.rows[0].cards.push(right);
        let mut row = model.rows[0].clone();
        row.workspace_index = 2;
        row.is_active = false;
        for card in &mut row.cards {
            card.window_id += 10;
            card.rect.y = 200;
        }
        model.rows.push(row);
        for translated in [false, true] {
            let mut s = overlay_state(model.clone());
            s.selected = Some((0, 0));
            for (direction, arrow, expected) in [
                (OverviewDirection::Right, VK_RIGHT.0, 8),
                (OverviewDirection::Down, VK_DOWN.0, 18),
                (OverviewDirection::Left, VK_LEFT.0, 17),
                (OverviewDirection::Up, VK_UP.0, 7),
            ] {
                assert!(s.move_selection(if translated { direction.key() } else { arrow }));
                assert_eq!(s.selection_window_id(), Some(expected));
                assert_eq!(
                    s.activation_event(),
                    Some(OverviewEvent::ActivateWindow(expected))
                );
                assert!(s.visible);
            }
            assert!(!s.move_selection(VK_LEFT.0));
            assert!(!s.move_selection(VK_UP.0));
            assert_eq!(s.selection_window_id(), Some(7));
        }
    }

    #[test]
    fn move_event_targets_selection_and_rebuild_keeps_it_across_rows() {
        for forward in [false, true] {
            let mut model = glide_model(0);
            let mut row = model.rows[0].clone();
            row.workspace_index = 2;
            row.is_active = false;
            row.cards[0].window_id = 17;
            row.cards[0].selected = false;
            model.rows.push(row);
            let mut s = overlay_state(model);
            s.selected = Some((0, 0));
            assert!(s.move_selection(VK_DOWN.0));
            assert_eq!(
                s.move_window_event(forward, None),
                Some(OverviewEvent::MoveWindow {
                    window_id: 17,
                    forward,
                    generation: 1,
                    binding_generation: None,
                })
            );
            let mut refreshed = s.model.clone();
            refreshed.rows[1].workspace_index = if forward { 3 } else { 1 };
            refreshed.rows[1].cards[0].rect.y += 50;
            assert!(apply_model_update(&mut s, refreshed.clone()));
            assert_eq!(s.selection_window_id(), Some(17));
            refreshed.rows.remove(0);
            assert!(apply_model_update(&mut s, refreshed.clone()));
            assert_eq!(s.selected, Some((0, 0)));
            assert_eq!(s.selection_window_id(), Some(17));
            assert!(s.visible);
            refreshed.rows[0].cards.clear();
            assert!(apply_model_update(&mut s, refreshed));
            assert_eq!(s.selection_window_id(), None);
            assert_eq!(s.move_window_event(forward, None), None);
            s.visible = false;
            assert_eq!(s.move_window_event(forward, None), None);
        }
    }

    #[test]
    fn enter_waits_for_authoritative_move_completion_and_cancellation_wins() {
        for cancel in [false, true] {
            let mut s = overlay_state(glide_model(0));
            s.selected = Some((0, 0));
            assert_eq!(
                s.handle_input(OVERVIEW_MOVE_DOWN),
                OverviewInputResult::Event(OverviewEvent::MoveWindow {
                    window_id: 7,
                    forward: true,
                    generation: 1,
                    binding_generation: None
                })
            );
            assert_eq!(s.handle_input(VK_RETURN.0), OverviewInputResult::Consumed);
            assert_eq!(s.next_deferred_input(), None);
            let mut model = s.model.clone();
            model.rows[0].workspace_index = 1;
            let mut other = model.rows[0].cards[0].clone();
            other.window_id = 8;
            model.rows[0].cards.insert(0, other);
            if cancel {
                let mut escape = Some(VK_ESCAPE.0.into());
                assert_eq!(s.next_input(&mut escape), Some(OverviewInputResult::Close));
            }
            assert_eq!(s.complete_window_move(model, 7, 1).is_some(), !cancel);
            assert_eq!(
                s.next_deferred_input(),
                if cancel {
                    None
                } else {
                    Some(OverviewInputResult::Event(OverviewEvent::ActivateWindow(7)))
                }
            );
            assert_eq!(s.next_deferred_input(), None);
            assert!(!s.complete_window_move(s.model.clone(), 7, 1).is_some());
        }
    }

    fn three_card_state() -> OverviewState {
        let mut model = glide_model(0);
        for (wid, offset) in [(8, 200), (9, 400)] {
            let mut card = model.rows[0].cards[0].clone();
            card.window_id = wid;
            card.rect.x += offset;
            card.selected = false;
            model.rows[0].cards.push(card);
        }
        let mut s = overlay_state(model);
        s.selected = Some((0, 0));
        s
    }

    #[test]
    fn model_and_move_publication_dirty_cache_and_reject_old_frame() {
        unsafe fn build(frame: &AccentFrame, w: i32, h: i32) -> HoverCache {
            let input = FrameInput {
                model: &frame.model,
                hovered: None,
                selected: frame.selected,
                mode: frame.mode,
                thumb_wids: &frame.thumb_wids,
            };
            build_hover_cache(w, h, &input).unwrap()
        }

        unsafe fn sentinel(target: HDC, source: HDC) -> COLORREF {
            let source_pixel = GetPixel(source, 0, 0);
            assert_ne!(source_pixel, COLORREF(u32::MAX));
            let rop = if source_pixel == COLORREF(0) {
                WHITENESS
            } else {
                BLACKNESS
            };
            assert!(PatBlt(target, 0, 0, 16, 16, rop).as_bool());
            let pixel = GetPixel(target, 0, 0);
            assert_ne!(pixel, source_pixel);
            pixel
        }

        unsafe {
            for (model_update, selection_change) in [(true, false), (false, false), (false, true)] {
                let mut s = three_card_state();
                s.window_rect = Rect::new(0, 0, 640, 480);
                let old_frame = s.begin_accent_frame();
                let existing = build(&old_frame, 640, 480);
                let old_dc = existing.work_dc;
                s.hover_cache = Some(existing);
                s.needs_full_render = false;
                let old_generation = s.accent_render_generation;
                let stale = build(&old_frame, 640, 480);
                let target = build(&old_frame, 16, 16);
                let target_dc = HDC(target.work_dc as *mut c_void);
                let before = sentinel(target_dc, HDC(stale.work_dc as *mut c_void));

                if model_update {
                    let mut model = s.model.clone();
                    model.rows[0].cards[0].title = "Updated title".into();
                    assert!(apply_model_update(&mut s, model));
                } else {
                    assert!(matches!(
                        s.handle_input(OVERVIEW_MOVE_UP),
                        OverviewInputResult::Event(_)
                    ));
                    let mut model = s.model.clone();
                    if !selection_change {
                        model.rows[0].cards[0].title = "Updated title".into();
                    }
                    assert_eq!(
                        s.complete_window_move(model, if selection_change { 8 } else { 7 }, 1),
                        Some(true)
                    );
                }
                assert!(
                    s.needs_full_render,
                    "publication must dirty the settled cache before render_overlay"
                );
                assert_ne!(s.accent_render_generation, old_generation);
                let (discard, repaint) =
                    install_hover_cache_locked(&mut s, target_dc, stale, &old_frame);
                assert!(
                    repaint,
                    "a rejected visible frame must request another paint"
                );
                assert_eq!(s.hover_cache.as_ref().unwrap().work_dc, old_dc);
                assert!(s.needs_full_render);
                assert_eq!(GetPixel(target_dc, 0, 0), before);
                free_hover_cache(discard.unwrap());

                let current = s.begin_accent_frame();
                let replacement = build(&current, 640, 480);
                let replacement_dc = replacement.work_dc;
                let expected = GetPixel(HDC(replacement_dc as *mut c_void), 0, 0);
                assert_ne!(expected, before);
                let (discard, repaint) =
                    install_hover_cache_locked(&mut s, target_dc, replacement, &current);
                assert!(!repaint);
                assert!(!s.needs_full_render);
                assert_eq!(s.hover_cache.as_ref().unwrap().work_dc, replacement_dc);
                assert_eq!(GetPixel(target_dc, 0, 0), expected);
                free_hover_cache(discard.unwrap());

                for (visible, newer_frame, reopen) in [
                    (true, true, false),
                    (false, false, false),
                    (true, false, true),
                ] {
                    s.visible = true;
                    let late_frame = s.begin_accent_frame();
                    let late = build(&late_frame, 640, 480);
                    let before = sentinel(target_dc, HDC(late.work_dc as *mut c_void));
                    if newer_frame {
                        s.begin_accent_frame();
                    }
                    if reopen {
                        s.cycle += 1;
                    }
                    s.visible = visible;
                    let (discard, repaint) =
                        install_hover_cache_locked(&mut s, target_dc, late, &late_frame);
                    assert_eq!(repaint, visible);
                    assert_eq!(s.hover_cache.as_ref().unwrap().work_dc, replacement_dc);
                    assert_eq!(GetPixel(target_dc, 0, 0), before);
                    free_hover_cache(discard.unwrap());
                }
                free_hover_cache(s.hover_cache.take().unwrap());
                free_hover_cache(target);
            }
        }
    }

    #[test]
    fn unchanged_model_and_move_leave_accent_cache_valid() {
        let mut s = three_card_state();
        s.needs_full_render = false;
        let generation = s.accent_render_generation;
        let model = s.model.clone();
        assert!(!apply_model_update(&mut s, model.clone()));
        assert!(matches!(
            s.handle_input(OVERVIEW_MOVE_UP),
            OverviewInputResult::Event(_)
        ));
        assert_eq!(s.complete_window_move(model, 7, 1), Some(false));
        assert!(!s.needs_full_render);
        assert_eq!(s.accent_render_generation, generation);
    }

    #[test]
    fn move_completion_repaints_only_model_or_selection_changes() {
        for (model_changed, selection_changed, repaint) in [
            (false, false, false),
            (true, false, true),
            (false, true, true),
        ] {
            let mut s = three_card_state();
            assert!(matches!(
                s.handle_input(OVERVIEW_MOVE_UP),
                OverviewInputResult::Event(_)
            ));
            if selection_changed {
                s.selected = Some((0, 1));
            }
            let mut completion = s.model.clone();
            if model_changed {
                completion.rows[0].cards[0].title = "Updated title".into();
            }
            assert_eq!(s.complete_window_move(completion, 7, 1), Some(repaint));
            assert!(!s.pending_move);
            assert_eq!(s.selection_window_id(), Some(7));
            assert_eq!(
                s.handle_input(VK_RETURN.0),
                OverviewInputResult::Event(OverviewEvent::ActivateWindow(7))
            );
        }
    }

    #[test]
    fn completion_replay_uses_newer_model_membership() {
        let mut s = three_card_state();
        assert!(matches!(
            s.handle_input(OVERVIEW_MOVE_DOWN),
            OverviewInputResult::Event(_)
        ));
        assert_eq!(s.handle_input(VK_RIGHT.0), OverviewInputResult::Consumed);
        assert_eq!(s.handle_input(VK_RETURN.0), OverviewInputResult::Consumed);
        let mut completion = s.model.clone();
        completion.rows[0].workspace_index = 1;
        assert!(s.complete_window_move(completion.clone(), 7, 1).is_some());
        let mut newer = completion;
        newer.rows[0].cards.remove(1);
        assert!(apply_model_update(&mut s, newer));
        let mut input = None;
        let mut replayed = Vec::new();
        while let Some(result) = s.next_input(&mut input) {
            replayed.push(result);
        }
        assert_eq!(
            s.model.rows[0]
                .cards
                .iter()
                .map(|card| card.window_id)
                .collect::<Vec<_>>(),
            [7, 9]
        );
        assert_eq!(
            replayed,
            [
                OverviewInputResult::Repaint,
                OverviewInputResult::Event(OverviewEvent::ActivateWindow(9))
            ]
        );
        assert_eq!(s.selection_window_id(), Some(9));
    }

    #[test]
    fn next_key_drains_deferred_input_when_replay_wakeup_is_undelivered() {
        for further_move in [false, true] {
            let mut s = three_card_state();
            assert!(matches!(
                s.handle_input(OVERVIEW_MOVE_UP),
                OverviewInputResult::Event(_)
            ));
            assert_eq!(s.handle_input(VK_RIGHT.0), OverviewInputResult::Consumed);
            if further_move {
                assert_eq!(
                    s.handle_input(OVERVIEW_MOVE_DOWN),
                    OverviewInputResult::Consumed
                );
            }
            assert_eq!(s.handle_input(VK_RETURN.0), OverviewInputResult::Consumed);
            assert!(s.complete_window_move(s.model.clone(), 7, 1).is_some());
            let mut input = Some(VK_LEFT.0.into());
            let mut replayed = Vec::new();
            while let Some(result) = s.next_input(&mut input) {
                replayed.push(result);
            }
            if further_move {
                assert_eq!(
                    replayed,
                    [
                        OverviewInputResult::Repaint,
                        OverviewInputResult::Event(OverviewEvent::MoveWindow {
                            window_id: 8,
                            forward: true,
                            generation: 1,
                            binding_generation: None
                        }),
                        OverviewInputResult::Consumed
                    ]
                );
                assert!(s.complete_window_move(s.model.clone(), 8, 1).is_some());
                while let Some(result) = s.next_input(&mut input) {
                    replayed.push(result);
                }
                assert_eq!(
                    &replayed[3..],
                    [
                        OverviewInputResult::Event(OverviewEvent::ActivateWindow(8)),
                        OverviewInputResult::Repaint
                    ]
                );
            } else {
                assert_eq!(
                    replayed,
                    [
                        OverviewInputResult::Repaint,
                        OverviewInputResult::Event(OverviewEvent::ActivateWindow(8)),
                        OverviewInputResult::Repaint
                    ]
                );
            }
            assert_eq!(s.selection_window_id(), Some(7));
            assert!(!s.pending_move);
            assert_eq!(s.next_input(&mut input), None);
        }
    }

    #[test]
    fn move_ack_replays_navigation_before_enter_on_refreshed_model() {
        for real_move in [false, true] {
            let mut model = glide_model(0);
            let mut b = model.rows[0].cards[0].clone();
            b.window_id = 8;
            b.rect.x += 200;
            b.selected = false;
            model.rows[0].cards.push(b.clone());
            let mut destination = model.rows[0].clone();
            destination.workspace_index = 1;
            destination.is_active = false;
            b.window_id = 9;
            destination.cards = vec![b];
            model.rows.push(destination);
            let mut s = overlay_state(model);
            s.selected = Some((0, 0));
            let key = if real_move {
                OVERVIEW_MOVE_DOWN
            } else {
                OVERVIEW_MOVE_UP
            };
            assert_eq!(
                s.handle_input(key),
                OverviewInputResult::Event(OverviewEvent::MoveWindow {
                    window_id: 7,
                    forward: real_move,
                    generation: 1,
                    binding_generation: None,
                })
            );
            assert_eq!(s.handle_input(VK_RIGHT.0), OverviewInputResult::Consumed);
            assert_eq!(s.handle_input(VK_RETURN.0), OverviewInputResult::Consumed);
            assert_eq!(s.selection_window_id(), Some(7));
            let mut refreshed = s.model.clone();
            if real_move {
                let moved = refreshed.rows[0].cards.remove(0);
                refreshed.rows[1].cards.insert(0, moved);
            }
            assert!(s.complete_window_move(refreshed, 7, 1).is_some());
            assert_eq!(s.next_deferred_input(), Some(OverviewInputResult::Repaint));
            assert_eq!(
                s.next_deferred_input(),
                Some(OverviewInputResult::Event(OverviewEvent::ActivateWindow(
                    if real_move { 9 } else { 8 }
                )))
            );
            assert_eq!(s.next_deferred_input(), None);
        }
    }

    #[test]
    fn close_start_invalidates_move_delivery_and_completion() {
        let session = OverviewInputSession::new();
        session.acquire(42);
        let generation = session.target().unwrap().generation;
        let mut s = overlay_state(glide_model(0));
        s.input_generation = Some(generation);
        s.selected = Some((0, 0));
        assert_eq!(
            s.handle_input(OVERVIEW_MOVE_DOWN),
            OverviewInputResult::Event(OverviewEvent::MoveWindow {
                window_id: 7,
                forward: true,
                generation,
                binding_generation: None
            })
        );
        assert_eq!(s.handle_input(VK_RETURN.0), OverviewInputResult::Consumed);
        let before = s.model.clone();
        session.release();
        assert_eq!(s.handle_input(VK_ESCAPE.0), OverviewInputResult::Close);
        assert!(!session.is_current(generation));
        assert!(!s
            .complete_window_move(glide_model(1), 7, generation)
            .is_some());
        assert_eq!(s.model, before);
        assert_eq!(s.selection_window_id(), Some(7));
        assert_eq!(s.next_deferred_input(), None);
        assert!(
            s.visible,
            "close start precedes daemon Dismissed bookkeeping"
        );
    }

    #[test]
    fn old_move_completion_cannot_acknowledge_reopened_session() {
        let session = OverviewInputSession::new();
        session.acquire(42);
        let old = session.target().unwrap().generation;
        let mut s = overlay_state(glide_model(0));
        s.input_generation = Some(old);
        s.selected = Some((0, 0));
        assert!(matches!(
            s.handle_input(OVERVIEW_MOVE_DOWN),
            OverviewInputResult::Event(_)
        ));
        session.release();
        s.cancel_pending_input();
        session.acquire(42);
        let new = session.target().unwrap().generation;
        s.input_generation = Some(new);
        s.model.rows[0].cards[0].window_id = 8;
        assert_eq!(
            s.handle_input(OVERVIEW_MOVE_DOWN),
            OverviewInputResult::Event(OverviewEvent::MoveWindow {
                window_id: 8,
                forward: true,
                generation: new,
                binding_generation: None
            })
        );
        assert_eq!(s.handle_input(VK_RETURN.0), OverviewInputResult::Consumed);
        let before = s.model.clone();
        assert!(!session.is_current(old));
        assert!(session.is_current(new));
        assert!(!s.complete_window_move(glide_model(1), 7, old).is_some());
        assert_eq!(s.model, before);
        assert_eq!(s.selection_window_id(), Some(8));
        assert_eq!(s.next_deferred_input(), None);
        assert!(s.complete_window_move(before, 8, new).is_some());
        assert_eq!(
            s.next_deferred_input(),
            Some(OverviewInputResult::Event(OverviewEvent::ActivateWindow(8)))
        );
    }

    #[test]
    fn deferred_moves_and_workspace_switch_replay_in_order() {
        let mut model = glide_model(0);
        let mut b = model.rows[0].cards[0].clone();
        b.window_id = 8;
        b.selected = false;
        b.rect.x += 200;
        model.rows[0].cards.push(b);
        let mut s = overlay_state(model);
        s.selected = Some((0, 0));
        assert!(matches!(
            s.handle_input(OVERVIEW_MOVE_UP),
            OverviewInputResult::Event(_)
        ));
        for key in [
            VK_RIGHT.0,
            OVERVIEW_MOVE_DOWN,
            VK_RETURN.0,
            0x33,
            OVERVIEW_NOOP,
        ] {
            assert_eq!(s.handle_input(key), OverviewInputResult::Consumed);
        }
        assert!(s.complete_window_move(s.model.clone(), 7, 1).is_some());
        assert_eq!(s.next_deferred_input(), Some(OverviewInputResult::Repaint));
        assert_eq!(
            s.next_deferred_input(),
            Some(OverviewInputResult::Event(OverviewEvent::MoveWindow {
                window_id: 8,
                forward: true,
                generation: 1,
                binding_generation: None,
            }))
        );
        assert_eq!(s.next_deferred_input(), None);
        assert!(s.complete_window_move(s.model.clone(), 8, 1).is_some());
        assert_eq!(
            s.next_deferred_input(),
            Some(OverviewInputResult::Event(OverviewEvent::ActivateWindow(8)))
        );
        assert_eq!(
            s.next_deferred_input(),
            Some(OverviewInputResult::Event(OverviewEvent::SwitchWorkspace {
                monitor_id: None,
                workspace_index: 2,
            }))
        );
        assert_eq!(s.next_deferred_input(), Some(OverviewInputResult::Consumed));
        assert_eq!(s.next_deferred_input(), None);
    }

    /// A keyboard hook with a live binding generation. Hook state is
    /// process-global, so it holds both hook test locks for the whole test.
    struct LiveHook {
        handle: crate::keyboard_hook::KeyboardHookHandle,
        _events: mpsc::Receiver<crate::keyboard_hook::KeyboardHookEvent>,
        _press_counts: MutexGuard<'static, ()>,
        _hook_state: MutexGuard<'static, ()>,
    }

    impl LiveHook {
        fn install() -> Self {
            let hook_state = crate::keyboard_hook::HOOK_STATE_TEST_LOCK
                .lock()
                .unwrap_or_else(crate::recover_poisoned_mutex);
            let press_counts = crate::user_press::PRESS_COUNT_TEST_LOCK
                .lock()
                .unwrap_or_else(crate::recover_poisoned_mutex);
            let (handle, events) = crate::keyboard_hook::install_idle_hook(Vec::new()).unwrap();
            Self {
                handle,
                _events: events,
                _press_counts: press_counts,
                _hook_state: hook_state,
            }
        }

        /// A successful reload: the binds are replaced under a new generation.
        fn rebind(&self) -> u64 {
            self.handle
                .rebind(Vec::new())
                .expect("the hook still owns the keyboard")
        }
    }

    /// An input as the window procedure receives it: posted, decoded, and
    /// admitted by the session check.
    fn posted(session: &OverviewInputSession, input: OverviewInput) -> InputKey {
        let target = session.target().unwrap();
        let (wparam, lparam) = encode_input(target, input);
        let (target, key) = decode_input(HWND(target.hwnd as *mut c_void), wparam, lparam);
        session
            .posted_key(true, target, key)
            .expect("the input session is current")
    }

    #[test]
    fn mapped_actions_decided_under_replaced_binds_are_dropped_when_posted_input_is_handled() {
        let hook = LiveHook::install();
        let session = OverviewInputSession::new();
        session.acquire(42);
        let session_generation = session.target().unwrap().generation;
        // (case, reload replaces the binds before the input is handled, the
        // press was decided under the replaced binds, the action still runs)
        for (case, reloads, decided_before_reload, runs) in [
            ("decided before a successful reload", true, true, false),
            ("failed reload keeps the binds", false, true, true),
            ("decided after the reload", true, false, true),
        ] {
            for action in [
                OverviewAction::Navigate(OverviewDirection::Right),
                OverviewAction::MoveUp,
                OverviewAction::MoveDown,
            ] {
                let mut s = three_card_state();
                s.input_generation = Some(session_generation);
                let mut stamp = crate::keyboard_hook::current_binding_generation();
                if reloads {
                    let reloaded = hook.rebind();
                    assert_ne!(reloaded, stamp);
                    if !decided_before_reload {
                        stamp = reloaded;
                    }
                }
                let result = s.handle_input(posted(&session, OverviewInput::Action(action, stamp)));
                if runs {
                    match action {
                        OverviewAction::Navigate(_) => {
                            assert_eq!(result, OverviewInputResult::Repaint, "{case}");
                            assert_eq!(s.selection_window_id(), Some(8), "{case}");
                        }
                        _ => {
                            assert_eq!(
                                result,
                                OverviewInputResult::Event(OverviewEvent::MoveWindow {
                                    window_id: 7,
                                    forward: action == OverviewAction::MoveDown,
                                    generation: session_generation,
                                    binding_generation: Some(stamp),
                                }),
                                "{case}"
                            );
                            assert!(s.pending_move, "{case}");
                        }
                    }
                    continue;
                }
                assert_eq!(result, OverviewInputResult::Consumed, "{case}: {action:?}");
                assert!(
                    !s.pending_move,
                    "{case}: {action:?} must not wait on a move"
                );
                assert_eq!(s.selection_window_id(), Some(7), "{case}: {action:?}");
                assert_eq!(
                    s.handle_input(posted(&session, OverviewInput::Key(VK_RETURN.0))),
                    OverviewInputResult::Event(OverviewEvent::ActivateWindow(7)),
                    "{case}: a native key is not tied to the binds and still runs"
                );
            }
        }
    }

    #[test]
    fn deferred_mapped_actions_are_rechecked_when_replayed_and_do_not_block_later_input() {
        let hook = LiveHook::install();
        for reloads in [false, true] {
            let mut s = three_card_state();
            assert!(matches!(
                s.handle_input(OVERVIEW_MOVE_UP),
                OverviewInputResult::Event(_)
            ));
            let stamp = crate::keyboard_hook::current_binding_generation();
            let deferred = InputKey {
                key: OVERVIEW_MOVE_DOWN,
                binding: Some(stamp),
            };
            assert_eq!(s.handle_input(deferred), OverviewInputResult::Consumed);
            assert_eq!(s.handle_input(VK_RIGHT.0), OverviewInputResult::Consumed);
            assert_eq!(s.handle_input(VK_RETURN.0), OverviewInputResult::Consumed);
            let current = if reloads { hook.rebind() } else { stamp };
            assert!(s.complete_window_move(s.model.clone(), 7, 1).is_some());

            if !reloads {
                assert_eq!(
                    s.next_deferred_input(),
                    Some(OverviewInputResult::Event(OverviewEvent::MoveWindow {
                        window_id: 7,
                        forward: true,
                        generation: 1,
                        binding_generation: Some(stamp),
                    })),
                    "a failed reload leaves the queued move alone"
                );
                assert!(s.pending_move);
                assert_eq!(s.next_deferred_input(), None);
                continue;
            }
            assert_eq!(
                s.next_deferred_input(),
                Some(OverviewInputResult::Consumed),
                "the stale move is dropped where it stood in the queue"
            );
            assert!(
                !s.pending_move,
                "a dropped move must not wait for a completion"
            );
            assert_eq!(s.next_deferred_input(), Some(OverviewInputResult::Repaint));
            assert_eq!(
                s.next_deferred_input(),
                Some(OverviewInputResult::Event(OverviewEvent::ActivateWindow(8)))
            );
            assert_eq!(s.next_deferred_input(), None);
            assert_eq!(
                s.handle_input(InputKey {
                    key: OVERVIEW_MOVE_DOWN,
                    binding: Some(current),
                }),
                OverviewInputResult::Event(OverviewEvent::MoveWindow {
                    window_id: 8,
                    forward: true,
                    generation: 1,
                    binding_generation: Some(current),
                })
            );
        }
    }

    #[test]
    fn test_thumb_body_titled_card_insets_below_title_strip() {
        let card = Rect::new(100, 50, 200, 150); // titled: >= 72x56
        let body = thumb_body(&card).expect("titled card gets a thumb body");
        assert_eq!(body.x, 100 + THUMB_INSET);
        assert_eq!(body.y, 50 + CARD_TITLE_H + THUMB_INSET);
        assert_eq!(body.width, 200 - 2 * THUMB_INSET);
        assert_eq!(body.height, 150 - CARD_TITLE_H - 2 * THUMB_INSET);
    }

    #[test]
    fn test_thumb_body_compact_card_gets_none() {
        assert!(thumb_body(&Rect::new(0, 0, 200, 40)).is_none());
        assert!(thumb_body(&Rect::new(0, 0, 60, 200)).is_none());
    }

    fn glide_card(live: bool) -> OverviewCard {
        OverviewCard {
            window_id: 7,
            title: "win".into(),
            icon: None,
            rect: Rect::new(100, 100, 200, 150), // titled-size card
            from_rect: Some(Rect::new(0, 0, 960, 1080)),
            tab_count: None,
            selected: false,
            live,
            snapshot: false,
        }
    }

    fn glide_model(anim_ms: u32) -> OverviewModel {
        OverviewModel {
            backdrop: Rect::new(0, 0, 1920, 1080),
            anim_ms,
            rows: vec![OverviewRow {
                workspace_index: 0,
                label: "1".into(),
                is_active: true,
                panel: Rect::new(50, 50, 800, 300),
                label_strip: Rect::new(50, 50, 800, 24),
                viewport: Rect::new(0, 0, 0, 0),
                cards: vec![glide_card(true)],
            }],
            ..Default::default()
        }
    }

    fn overlay_state(model: OverviewModel) -> OverviewState {
        OverviewState {
            monitor_id: None,
            model,
            visible: true,
            cycle: 0,
            snapshot_repaint_pending: None,
            alpha_render_generation: 0,
            alpha_snapshot_generation: 0,
            accent_render_generation: 0,
            window_rect: Rect::new(0, 0, 1920, 1080),
            hovered: None,
            selected: None,
            input_generation: Some(1),
            pending_move: false,
            deferred_keys: VecDeque::new(),
            mouse_tracking_armed: false,
            backdrop: BackdropMode::Acrylic,
            thumbnails: HashMap::new(),
            anim: None,
            chrome_steps: Vec::new(),
            chrome_full: None,
            pending_hover_cache: None,
            chrome_last_step: None,
            hover_cache: None,
            needs_full_render: true,
            mask_hwnd: 0,
            mask_pushed: (Rect::new(0, 0, 0, 0), Vec::new()),
        }
    }

    fn fake_step() -> ChromeStep {
        ChromeStep {
            mem_dc: 0,
            hbitmap: 0,
            old_bmp: 0,
            bits: 0,
        }
    }

    /// `CHROME_FADE_FACTORS.len()` fake steps (null GDI handles): fine
    /// for the pure bookkeeping under test, which never blits them.
    fn fake_chrome_steps() -> Vec<ChromeStep> {
        (0..CHROME_FADE_FACTORS.len())
            .map(|_| fake_step())
            .collect()
    }

    /// Fake hover cache (null GDI handles, empty planes) for the pure
    /// pending-cache match logic, which never blits or frees it.
    fn fake_hover_cache(w: i32, h: i32) -> HoverCache {
        HoverCache {
            work_dc: 0,
            work_bmp: 0,
            work_old: 0,
            work_bits: 0,
            work_alpha: Vec::new(),
            base_pixels: Vec::new(),
            base_alpha: Vec::new(),
            w,
            h,
        }
    }

    #[test]
    fn test_card_can_glide_requires_live_from_rect_and_titled_size() {
        assert!(card_can_glide(&glide_card(true)));
        assert!(
            !card_can_glide(&glide_card(false)),
            "placeholder cards never glide"
        );
        let mut no_from = glide_card(true);
        no_from.from_rect = None;
        assert!(!card_can_glide(&no_from));
        let mut compact = glide_card(true);
        compact.rect = Rect::new(100, 100, 60, 40); // below TITLED_MIN
        assert!(!card_can_glide(&compact));
    }

    #[test]
    fn test_start_close_not_animatable_when_anim_ms_zero() {
        let mut s = overlay_state(glide_model(0));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::NotAnimatable
        ));
        assert!(s.anim.is_none());
    }

    #[test]
    fn test_start_close_not_animatable_without_registered_thumbnails() {
        // anim_ms > 0 but no thumbnail registered (AlphaDim fallback,
        // placeholder/snapshot mode): nothing can glide.
        let mut s = overlay_state(glide_model(150));
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::NotAnimatable
        ));
        assert!(s.anim.is_none());
    }

    #[test]
    fn reveal_handoff_cannot_start_a_second_close_on_focus_loss() {
        for (ms, live) in [(0, true), (150, false), (150, true)] {
            let mut s = overlay_state(glide_model(ms));
            if live {
                s.thumbnails.insert(7, ThumbnailHandle::fake());
            }
            let shared = Mutex::new(s);
            let mut transferred = false;
            let start = begin_daemon_close(&shared, Some(0), |_| {
                // WM_KILLFOCUS can run synchronously during the handoff.
                let mut s = shared
                    .try_lock()
                    .expect("handoff must not hold the state lock");
                if s.visible {
                    assert!(matches!(
                        start_close(&mut s, None, true),
                        CloseStart::AlreadyClosing
                    ));
                }
                transferred = true;
            });
            assert!(transferred);
            assert_eq!(matches!(start, CloseStart::Started), ms > 0 && live);
            begin_daemon_close(&shared, Some(0), |_| panic!("duplicate handoff"));
        }
    }

    #[test]
    fn test_start_close_starts_and_guards_double_close() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::Started
        ));
        let anim = s.anim.expect("closing anim installed");
        assert_eq!(anim.phase, AnimPhase::Closing);
        assert!(anim.notify, "overlay-initiated close must report Dismissed");
        assert!(matches!(
            start_close(&mut s, None, false),
            CloseStart::AlreadyClosing
        ));
        assert!(
            s.anim.expect("anim kept").notify,
            "in-flight close must not be re-armed"
        );
    }

    #[test]
    fn test_sync_k_unticked_open_pins_to_start() {
        // Show-time paint can burn the whole duration before the first
        // tick (which restarts the clock): sync must register at k=0.
        let open = AnimState {
            phase: AnimPhase::Opening,
            started: std::time::Instant::now() - std::time::Duration::from_millis(500),
            duration_ms: 150,
            easing: Easing::default(),
            row: 0,
            ticks: 0,
            notify: false,
        };
        assert_eq!(sync_k(&open), 0.0);
        let ticked = AnimState { ticks: 1, ..open };
        assert!((sync_k(&ticked) - anim_k(&ticked)).abs() < f32::EPSILON);
        // Closes never restart the clock: sync follows the real k even
        // before the first tick (back-dated Esc-mid-open handover).
        let closing = AnimState {
            phase: AnimPhase::Closing,
            started: std::time::Instant::now() - std::time::Duration::from_millis(75),
            duration_ms: 150,
            easing: Easing::default(),
            row: 0,
            ticks: 0,
            notify: true,
        };
        assert!((sync_k(&closing) - anim_k(&closing)).abs() < 0.05);
        assert!(
            sync_k(&closing) < 0.6,
            "mid-flight close must not pin to an endpoint"
        );
    }

    #[test]
    fn test_inactive_row_opacity_rides_k() {
        assert_eq!(inactive_row_opacity(0.0), 0);
        assert_eq!(inactive_row_opacity(1.0), 255);
        assert_eq!(inactive_row_opacity(0.5), 128);
        assert_eq!(inactive_row_opacity(-0.2), 0);
        assert_eq!(inactive_row_opacity(1.7), 255);
    }

    #[test]
    fn overview_background_opacity_preserves_defaults_and_handles_extremes() {
        assert_eq!(acrylic_tint(None), ACRYLIC_TINT);
        assert_eq!(acrylic_tint(Some(0)), 0x001A_1A1A);
        assert_eq!(acrylic_tint(Some(255)), 0xFF1A_1A1A);
        assert_eq!(backdrop_alpha(BackdropMode::Acrylic, Some(120)), 0);
        assert_eq!(backdrop_alpha(BackdropMode::Blur, None), BLUR_TINT_ALPHA);
        assert_eq!(backdrop_alpha(BackdropMode::AlphaDim, None), BACKDROP_ALPHA);
        assert_eq!(backdrop_alpha(BackdropMode::Blur, Some(0)), 0);
        assert_eq!(backdrop_alpha(BackdropMode::AlphaDim, Some(0)), 1);
        assert_eq!(backdrop_alpha(BackdropMode::AlphaDim, Some(255)), 255);
    }

    #[test]
    fn selection_is_only_exposed_during_an_open_session() {
        let mut closing = overlay_state(glide_model(150));
        closing.selected = Some((0, 0));
        closing.thumbnails.insert(7, ThumbnailHandle::fake());
        assert_eq!(selected_window_id(&closing), Some(7));
        assert!(matches!(
            start_close(&mut closing, None, false),
            CloseStart::Started
        ));

        let mut hidden = overlay_state(glide_model(0));
        hidden.selected = Some((0, 0));
        assert_eq!(selected_window_id(&hidden), Some(7));
        hidden.visible = false;

        assert_eq!(
            [selected_window_id(&closing), selected_window_id(&hidden)],
            [None, None]
        );
    }

    #[test]
    fn test_apply_model_update_noop_while_closing() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::Started
        ));
        assert!(is_closing_state(&s));
        let mut refreshed = glide_model(150);
        refreshed.rows[0].label = "renamed".into();
        assert!(!apply_model_update(&mut s, refreshed));
        assert_eq!(s.model.rows[0].label, "1", "model untouched during close");
        assert!(
            matches!(s.anim, Some(a) if a.phase == AnimPhase::Closing),
            "closing anim kept"
        );
    }

    #[test]
    fn test_apply_model_update_noop_while_hidden() {
        // Close finished and the window hid itself, but the daemon's
        // Dismissed bookkeeping hasn't run yet: refreshes still arrive.
        let mut s = overlay_state(glide_model(150));
        s.visible = false;
        assert!(is_closing_state(&s));
        assert!(!apply_model_update(&mut s, glide_model(0)));
        assert_eq!(s.model.anim_ms, 150, "model untouched while hidden");
    }

    #[test]
    fn test_close_finished_event_reports_daemon_requested_closes() {
        // Protects the daemon re-deriving overlay suppression when a close it
        // requested ends; overlay-initiated closes keep reporting a dismissal.
        assert_eq!(
            close_finished_event(true, 7),
            OverviewEvent::Dismissed { cycle: 7 }
        );
        assert_eq!(close_finished_event(false, 7), OverviewEvent::CloseFinished);
    }

    #[test]
    fn dismissal_is_current_only_until_reopened() {
        let mut s = overlay_state(glide_model(0));
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::NotAnimatable
        ));
        let instant_cycle = s.cycle;
        assert!(s.is_current_cycle(instant_cycle));

        let OverviewEvent::Dismissed { cycle: old_cycle } = close_finished_event(true, s.cycle)
        else {
            panic!("expected dismissal");
        };
        s.cycle += 1;
        assert!(!s.is_current_cycle(old_cycle));
        assert!(s.is_current_cycle(s.cycle));
    }

    #[test]
    fn test_visible_or_closing_holds_until_the_native_hide_completes() {
        // Protects floats staying demoted until the overlay is off screen:
        // the state must still read closing while the native hide runs.
        let shared = Mutex::new(overlay_state(glide_model(150)));
        {
            let mut s = shared.lock().unwrap();
            s.thumbnails.insert(7, ThumbnailHandle::fake());
            assert!(is_visible_or_closing_state(&s));
            assert!(matches!(
                start_close(&mut s, None, false),
                CloseStart::Started
            ));
            assert!(is_visible_or_closing_state(&s));
        }
        let mut hid = false;
        complete_close(&shared, || {
            assert!(is_visible_or_closing_state(&shared.lock().unwrap()));
            hid = true;
        });
        assert!(hid);
        let s = shared.lock().unwrap();
        assert!(!is_visible_or_closing_state(&s));
        assert!(s.anim.is_none());
    }

    #[test]
    fn stale_close_does_not_hide_or_teardown_reopened_overview() {
        for phase in [AnimPhase::Opening, AnimPhase::Closing] {
            let mut s = overlay_state(glide_model(150));
            s.thumbnails.insert(7, ThumbnailHandle::fake());
            assert!(matches!(
                start_close(&mut s, None, false),
                CloseStart::Started
            ));
            let captured_cycle = s.cycle;
            s.cycle += 1;
            s.anim.as_mut().unwrap().phase = phase;
            let shared = Mutex::new(s);
            let gate = Mutex::new(());
            let guard = gate.lock().unwrap();
            let mut hid = false;
            assert!(!complete_close_if_current(
                &shared,
                &guard,
                captured_cycle,
                || {
                    complete_close(&shared, || hid = true);
                    shared.lock().unwrap().thumbnails.clear();
                }
            ));
            assert!(!hid);
            let s = shared.lock().unwrap();
            assert!(s.visible);
            assert!(matches!(s.anim, Some(a) if a.phase == phase));
            assert!(s.thumbnails.contains_key(&7));
        }
    }

    #[test]
    fn close_holds_reopen_gate_until_native_hide_finishes() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        assert!(matches!(
            start_close(&mut s, None, false),
            CloseStart::Started
        ));
        let cycle = s.cycle;
        let shared = Mutex::new(s);
        let gate = Mutex::new(());
        let guard = gate.lock().unwrap();
        assert!(complete_close_if_current(&shared, &guard, cycle, || {
            complete_close(&shared, || {
                assert!(gate.try_lock().is_err());
                assert!(is_visible_or_closing_state(&shared.lock().unwrap()));
            });
        }));
        assert!(!is_visible_or_closing_state(&shared.lock().unwrap()));
        drop(guard);
        assert!(gate.try_lock().is_ok());
    }

    #[test]
    fn stale_open_settle_preserves_replacement_close() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        let opening = AnimState {
            phase: AnimPhase::Opening,
            started: std::time::Instant::now(),
            duration_ms: 150,
            easing: Easing::default(),
            row: 0,
            ticks: 1,
            notify: false,
        };
        s.anim = Some(opening);
        let cycle = s.cycle;
        assert!(matches!(
            start_close(&mut s, None, false),
            CloseStart::Started
        ));
        s.chrome_last_step = Some(1);
        let shared = Mutex::new(s);
        assert!(!complete_open(&shared, cycle));
        let s = shared.lock().unwrap();
        assert!(matches!(s.anim, Some(a) if a.phase == AnimPhase::Closing));
        assert_eq!(s.chrome_last_step, Some(1));
    }

    #[test]
    fn test_apply_model_update_carries_opening_anim() {
        let mut s = overlay_state(glide_model(150));
        s.anim = Some(AnimState {
            phase: AnimPhase::Opening,
            started: std::time::Instant::now(),
            duration_ms: 150,
            easing: Easing::default(),
            row: 0,
            ticks: 1,
            notify: false,
        });
        assert!(!is_closing_state(&s));
        let mut refreshed = glide_model(150);
        refreshed.rows[0].label = "renamed".into();
        assert!(apply_model_update(&mut s, refreshed));
        assert!(
            matches!(s.anim, Some(a) if a.phase == AnimPhase::Opening),
            "opening anim carried across the refresh"
        );
    }

    #[test]
    fn test_apply_model_update_identical_model_is_noop() {
        // Repeated window events must not repaint identical models: resetting
        // hover or re-pushing the mask causes stationary-cursor flicker.
        let mut s = overlay_state(glide_model(150));
        s.hovered = Some((0, 0));
        assert!(!apply_model_update(&mut s, glide_model(150)));
        assert_eq!(s.hovered, Some((0, 0)), "no-op refresh keeps the hover");
    }

    #[test]
    fn test_apply_model_update_preserves_hover_by_window_id() {
        // A genuine refresh with a stationary mouse must carry the hover
        // to the hovered window's card in the new model — the repaint it
        // triggers rebuilds the frame from `hovered`.
        let mut s = overlay_state(glide_model(150));
        let mut other = glide_card(true);
        other.window_id = 8;
        s.model.rows[0].cards.push(other);
        s.hovered = Some((0, 0)); // card window_id 7
        let mut refreshed = s.model.clone();
        refreshed.rows[0].cards.swap(0, 1);
        refreshed.rows[0].label = "renamed".into();
        assert!(apply_model_update(&mut s, refreshed));
        assert_eq!(s.model.rows[0].label, "renamed");
        assert_eq!(s.hovered, Some((0, 1)), "hover relocated by window id");
        // Hovered window gone: hover clears instead of pointing at a
        // different window's card.
        let mut gone = s.model.clone();
        gone.rows[0].label = "renamed twice".into();
        gone.rows[0].cards.remove(1);
        assert!(apply_model_update(&mut s, gone));
        assert_eq!(s.hovered, None, "hover dropped with its window");
    }

    #[test]
    fn test_start_close_mid_open_hands_over_motion_parameter() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        // An open ~half way through its 150ms.
        let open = AnimState {
            phase: AnimPhase::Opening,
            started: std::time::Instant::now() - std::time::Duration::from_millis(75),
            duration_ms: 150,
            easing: Easing::default(),
            row: 0,
            ticks: 9,
            notify: false,
        };
        let k_open = anim_k(&open);
        s.anim = Some(open);
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::Started
        ));
        let k_close = anim_k(&s.anim.expect("closing anim"));
        assert!(
            (k_open - k_close).abs() < 0.05,
            "close must take over at the open's k: open {k_open} vs close {k_close}"
        );
    }

    #[test]
    fn test_chrome_step_for_k_thresholds() {
        assert_eq!(chrome_step_for_k(0.0), 0);
        assert_eq!(chrome_step_for_k(0.24), 0);
        assert_eq!(chrome_step_for_k(0.25), 1);
        assert_eq!(chrome_step_for_k(0.49), 1);
        assert_eq!(chrome_step_for_k(0.5), 2);
        assert_eq!(chrome_step_for_k(0.74), 2);
        assert_eq!(chrome_step_for_k(0.75), 3);
        assert_eq!(chrome_step_for_k(1.0), 3);
        assert_eq!(chrome_step_for_k(-0.5), 0);
        assert_eq!(chrome_step_for_k(1.5), 3);
        let ks = [1.0, 0.8, 0.6, 0.4, 0.2, 0.0];
        let steps: Vec<usize> = ks.iter().map(|&k| chrome_step_for_k(k)).collect();
        assert_eq!(steps, vec![3, 3, 2, 1, 0, 0]);
    }

    #[test]
    fn test_chrome_fade_factors_ascend_to_full() {
        assert!(CHROME_FADE_FACTORS.windows(2).all(|w| w[0] < w[1]));
        let last = *CHROME_FADE_FACTORS.last().unwrap();
        assert!(
            (last - 1.0).abs() < f32::EPSILON,
            "settled frame must be full strength"
        );
        assert!(chrome_step_for_k(f32::MAX) < CHROME_FADE_FACTORS.len());
    }

    #[test]
    fn test_apply_frame_fade_scales_premultiplied_channels() {
        let mut px = vec![0xFF_FF_FF_FF_u32, 0x80_40_20_10, 0x0000_0000];
        apply_frame_fade(&mut px, 0.5);
        assert_eq!(px[0], 0x7F_7F_7F_7F);
        assert_eq!(px[1], 0x40_20_10_08);
        assert_eq!(px[2], 0);
        let mut noop = vec![0x80_40_20_10_u32];
        apply_frame_fade(&mut noop, 1.0);
        assert_eq!(noop[0], 0x80_40_20_10);
    }

    #[test]
    fn test_start_close_from_settled_map_starts_at_top_step() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        s.chrome_steps = fake_chrome_steps();
        s.chrome_last_step = None; // settled: the live full frame is on screen
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::Started
        ));
        assert_eq!(
            s.chrome_last_step,
            Some(CHROME_FADE_FACTORS.len() - 1),
            "first close blit must wait until k drops below the top threshold"
        );
    }

    #[test]
    fn test_start_close_mid_open_keeps_current_step() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        s.chrome_steps = fake_chrome_steps();
        s.chrome_last_step = Some(1);
        s.anim = Some(AnimState {
            phase: AnimPhase::Opening,
            started: std::time::Instant::now() - std::time::Duration::from_millis(75),
            duration_ms: 150,
            easing: Easing::default(),
            row: 0,
            ticks: 9,
            notify: false,
        });
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::Started
        ));
        assert_eq!(
            s.chrome_last_step,
            Some(1),
            "Esc-mid-open handover keeps the open's step (same picker, continuous k)"
        );
    }

    #[test]
    fn test_ease_inverse_roundtrips_every_curve() {
        for easing in [
            Easing::Linear,
            Easing::EaseOut,
            Easing::EaseIn,
            Easing::EaseInOut,
        ] {
            for i in 0..=10 {
                let y = i as f32 / 10.0;
                let t = ease_inverse(easing, y);
                assert!(
                    (0.0..=1.0).contains(&t),
                    "{easing:?}: inverse({y}) = {t} out of range"
                );
                let back = apply_easing(easing, t);
                assert!(
                    (back - y).abs() < 1e-3,
                    "{easing:?}: ease(inverse({y})) = {back}"
                );
            }
        }
    }

    #[test]
    fn test_eased_k_uses_configured_easing() {
        assert!((eased_k(AnimPhase::Opening, Easing::Linear, 0.5) - 0.5).abs() < 1e-6);
        assert!((eased_k(AnimPhase::Closing, Easing::Linear, 0.25) - 0.75).abs() < 1e-6);
        // EaseOut: 1 - (1-t)^3.
        assert!((eased_k(AnimPhase::Opening, Easing::EaseOut, 0.5) - 0.875).abs() < 1e-6);
        // EaseInOut differs from EaseOut mid-flight: the curve is wired
        // through, not hardcoded.
        assert!(
            (eased_k(AnimPhase::Opening, Easing::EaseInOut, 0.25)
                - eased_k(AnimPhase::Opening, Easing::EaseOut, 0.25))
            .abs()
                > 0.1
        );
    }

    #[test]
    fn test_start_close_mid_open_hands_over_with_ease_in_out() {
        let mut model = glide_model(150);
        model.easing = Easing::EaseInOut;
        let mut s = overlay_state(model);
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        let open = AnimState {
            phase: AnimPhase::Opening,
            started: std::time::Instant::now() - std::time::Duration::from_millis(60),
            duration_ms: 150,
            easing: Easing::EaseInOut,
            row: 0,
            ticks: 9,
            notify: false,
        };
        let k_open = anim_k(&open);
        s.anim = Some(open);
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::Started
        ));
        let close = s.anim.expect("closing anim");
        assert_eq!(close.easing, Easing::EaseInOut);
        let k_close = anim_k(&close);
        assert!(
            (k_open - k_close).abs() < 0.05,
            "non-default easing must still hand over: open {k_open} vs close {k_close}"
        );
    }

    #[test]
    fn test_hover_transition_repaints_only_on_change() {
        assert_eq!(hover_transition(None, None), None);
        assert_eq!(hover_transition(Some((0, 1)), Some((0, 1))), None);
        assert_eq!(
            hover_transition(None, Some((1, 2))),
            Some((None, Some((1, 2))))
        );
        assert_eq!(
            hover_transition(Some((0, 0)), None),
            Some((Some((0, 0)), None))
        );
        assert_eq!(
            hover_transition(Some((0, 0)), Some((1, 1))),
            Some((Some((0, 0)), Some((1, 1))))
        );
    }

    #[test]
    fn test_bottom_corner_squares_geometry() {
        let rect = Rect::new(100, 100, 200, 150);
        let [bl, br] = bottom_corner_squares(&rect, 8.0);
        // One SDF band per corner: radius + 1px AA.
        assert_eq!(bl, Rect::new(100, 241, 9, 9));
        assert_eq!(br, Rect::new(291, 241, 9, 9));
        assert_eq!(bl.y + bl.height, rect.y + rect.height);
        assert_eq!(br.x + br.width, rect.x + rect.width);
        // Tiny rects clamp the span instead of escaping the rect.
        let [tl, tr] = bottom_corner_squares(&Rect::new(0, 0, 6, 4), 8.0);
        assert!(tl.width <= 4 && tl.height <= 4);
        assert!(tr.x + tr.width <= 6);
    }

    #[test]
    fn test_bottom_round_cov_masks_outside_bottom_corners_only() {
        let rect = Rect::new(0, 0, 100, 100);
        assert!((bottom_round_cov(50, 50, &rect, 8.0) - 1.0).abs() < f32::EPSILON);
        // Outermost bottom-corner pixels: outside the rounding.
        assert!(bottom_round_cov(0, 99, &rect, 8.0) < 0.01);
        assert!(bottom_round_cov(99, 99, &rect, 8.0) < 0.01);
        // Top corners square off (they sit under the title strip).
        assert!((bottom_round_cov(0, 0, &rect, 8.0) - 1.0).abs() < f32::EPSILON);
        assert!((bottom_round_cov(99, 0, &rect, 8.0) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn test_corner_caps_only_for_thumbnail_carrying_cards() {
        let model = glide_model(150);
        assert!(corner_caps(&model, &HashSet::new(), None).is_empty());
        // Registered: two caps (bottom-left + bottom-right), panel-bg
        // colored for the active row, squares at the THUMBNAIL body's
        // bottom corners (not the card's — off-by-THUMB_INSET otherwise).
        let wids: HashSet<u64> = [7].into_iter().collect();
        let caps = corner_caps(&model, &wids, None);
        assert_eq!(caps.len(), 2);
        let card = model.rows[0].cards[0].rect;
        let body = thumb_body(&card).expect("titled card has a thumb body");
        let inner_rad = card_radius(&card) - THUMB_INSET as f32;
        let expected = bottom_corner_squares(&body, inner_rad);
        for (cap, square) in caps.iter().zip(expected) {
            assert_eq!(cap.square, square);
            assert_eq!(cap.card, card);
            assert_eq!(cap.body, body);
            assert_eq!(
                cap.color, PANEL_ACTIVE_BG,
                "active row uses the active panel bg"
            );
            assert_eq!(cap.ring, None, "unselected card gets no ring");
        }
    }

    #[test]
    fn test_corner_caps_selected_card_carries_the_accent_ring() {
        // Changed caps must compare unequal so sync_mask's dedup still
        // pushes when the keyboard selection moves.
        let model = glide_model(150);
        let wids: HashSet<u64> = [7].into_iter().collect();
        let plain = corner_caps(&model, &wids, None);
        let selected = corner_caps(&model, &wids, Some((0, 0)));
        assert_ne!(
            selected, plain,
            "selection change must produce different caps"
        );
        for cap in &selected {
            assert_eq!(
                cap.ring,
                Some((model.accent_bgr, model.accent_width.max(1)))
            );
        }
        let stale = corner_caps(&model, &wids, Some((5, 5)));
        assert_eq!(stale, plain);
    }

    /// Paint one bottom-left cap for a 100x100 card at the origin into a
    /// 100x100 DIB and return the pixel buffer. `card_radius` = 8, inner
    /// rounding = 7 at the thumb body (1, 27, 98, 72); the inner arc's
    /// corner center is (8, 92).
    fn painted_cap(ring: Option<(u32, u32)>) -> Vec<u32> {
        let card = Rect::new(0, 0, 100, 100);
        let body = thumb_body(&card).expect("titled");
        let inner_rad = card_radius(&card) - THUMB_INSET as f32;
        let span_rad = inner_rad + ring.map_or(0.0, |(_, w)| w as f32);
        let [bl, _] = bottom_corner_squares(&body, span_rad);
        let cap = CornerCap {
            square: bl,
            card,
            body,
            radius_px: card_radius(&card).round() as i32,
            color: 0x00112233, // BGR: R=0x33 G=0x22 B=0x11
            ring,
        };
        let mut pixels = vec![0u32; 100 * 100];
        paint_corner_cap(&mut pixels, 100, 100, &cap);
        pixels
    }

    #[test]
    fn test_paint_corner_cap_layers_panel_frame_and_interior() {
        let pixels = painted_cap(None);
        // Body corner pixel (1, 98): outside the card rounding entirely —
        // opaque panel bg, channels in DIB (RGB) order.
        assert_eq!(pixels[98 * 100 + 1], 0xFF33_2211);
        assert_eq!(
            pixels[92 * 100 + 7],
            0,
            "cap must not cover the preview interior"
        );
        assert_eq!(pixels[98 * 100 + 20], 0);
        // Frame arc pixel (3, 97): distance ~7.1 from the corner center,
        // i.e. between the inner (7) and card (8) roundings — the cap
        // restores the 1px CARD_BORDER arc there (partial alpha, pure
        // border color).
        let px = pixels[97 * 100 + 3];
        let a = px >> 24;
        assert!(
            a > 0 && a < 255,
            "frame arc pixel must be anti-aliased, got alpha {a}"
        );
        let border = bgr_to_pixel(CARD_BORDER);
        for shift in [16, 8, 0] {
            assert_eq!(
                (px >> shift) & 0xFF,
                ((border >> shift) & 0xFF) * a / 255,
                "frame arc pixel must be premultiplied CARD_BORDER"
            );
        }
    }

    #[test]
    fn test_paint_corner_cap_draws_the_accent_ring_arc_when_selected() {
        // Accent 0x000000FF (red COLORREF), stroke 4: the ring band
        // reaches 8..12 px from the corner-arc center, so the body corner
        // pixel (1, 98) at distance ~9.2 sits fully inside it.
        let pixels = painted_cap(Some((0x0000_00FF, 4)));
        assert_eq!(
            pixels[98 * 100 + 1],
            0xFFFF_0000,
            "ring arc must override the panel fill on the selected card"
        );
        // Without the ring the same pixel is panel bg (see the layering
        // test); a thin default ring (stroke 2, band 10..12) never
        // reaches the preview, so the pixel stays panel bg.
        let thin = painted_cap(Some((0x0000_00FF, 2)));
        assert_eq!(thin[98 * 100 + 1], 0xFF33_2211);
    }

    #[test]
    fn test_lerp_color_endpoints_and_midpoint() {
        let a = 0x0020_4060;
        let b = 0x00A0_80FF;
        assert_eq!(lerp_color(a, b, 0.0), a);
        assert_eq!(lerp_color(a, b, 1.0), b);
        assert_eq!(lerp_color(a, b, 0.5), 0x0060_60B0);
    }

    #[test]
    fn test_take_faded_steps_keeps_only_the_full_frame() {
        let mut s = overlay_state(glide_model(150));
        s.chrome_steps = [11, 22, 33, 44]
            .into_iter()
            .map(|hbitmap| ChromeStep {
                hbitmap,
                ..fake_step()
            })
            .collect();
        let faded = take_faded_steps(&mut s);
        assert_eq!(
            faded.iter().map(|step| step.hbitmap).collect::<Vec<_>>(),
            [11, 22, 33]
        );
        assert!(s.chrome_steps.is_empty(), "faded steps leave the live set");
        assert_eq!(s.chrome_full.as_ref().unwrap().hbitmap, 44);
    }

    #[test]
    fn test_take_faded_steps_noop_without_full_set() {
        let mut s = overlay_state(glide_model(150));
        assert!(take_faded_steps(&mut s).is_empty());
        assert!(s.chrome_full.is_none());
        s.chrome_full = Some(fake_step());
        s.chrome_steps = Vec::new();
        assert!(take_faded_steps(&mut s).is_empty());
        assert!(s.chrome_full.is_some(), "retained frame untouched");
    }

    #[test]
    fn test_start_close_from_settled_retained_full_frame_starts_at_top_step() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        s.chrome_full = Some(fake_step());
        s.chrome_last_step = None;
        assert!(matches!(
            start_close(&mut s, None, true),
            CloseStart::Started
        ));
        assert_eq!(
            s.chrome_last_step,
            Some(CHROME_FADE_FACTORS.len() - 1),
            "settled close must wait for k to drop below the top threshold"
        );
    }

    fn pending_for(s: &OverviewState) -> PendingHoverCache {
        PendingHoverCache {
            cache: fake_hover_cache(s.window_rect.width, s.window_rect.height),
            model: s.model.clone(),
            selected: s.selected,
            thumb_wids: s.thumbnails.keys().copied().collect(),
        }
    }

    #[test]
    fn test_pending_hover_cache_matches_unchanged_state() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        s.selected = Some((0, 0));
        let p = pending_for(&s);
        assert!(pending_matches_state(&p, &s));
    }

    #[test]
    fn test_pending_hover_cache_stale_on_any_drift() {
        let mut s = overlay_state(glide_model(150));
        s.thumbnails.insert(7, ThumbnailHandle::fake());
        s.selected = Some((0, 0));
        let p = pending_for(&s);

        s.hovered = Some((0, 0));
        assert!(!pending_matches_state(&p, &s));
        s.hovered = None;
        s.window_rect.width = 1921;
        assert!(!pending_matches_state(&p, &s));
        s.window_rect.width = 1920;
        s.window_rect.height = 1081;
        assert!(!pending_matches_state(&p, &s));
        s.window_rect.height = 1080;

        let mut model_drift = overlay_state(glide_model(150));
        model_drift.model.rows[0].label = "renamed".into();
        model_drift.thumbnails.insert(7, ThumbnailHandle::fake());
        model_drift.selected = Some((0, 0));
        assert!(!pending_matches_state(&p, &model_drift));

        // Thumbnail set drifted (a registration failed at settle).
        let mut thumb_drift = overlay_state(glide_model(150));
        thumb_drift.selected = Some((0, 0));
        assert!(!pending_matches_state(&p, &thumb_drift));

        let mut sel_drift = overlay_state(glide_model(150));
        sel_drift.thumbnails.insert(7, ThumbnailHandle::fake());
        sel_drift.selected = None;
        assert!(!pending_matches_state(&p, &sel_drift));

        // Hidden mid-settle: never resurrect the cache.
        let mut hidden = overlay_state(glide_model(150));
        hidden.thumbnails.insert(7, ThumbnailHandle::fake());
        hidden.selected = Some((0, 0));
        hidden.visible = false;
        assert!(!pending_matches_state(&p, &hidden));
    }

    #[test]
    fn test_caps_bounds_union_pads_and_clips() {
        let cap = |x: i32, y: i32| CornerCap {
            square: Rect::new(x, y, 9, 9),
            card: Rect::new(0, 0, 100, 100),
            body: Rect::new(1, 27, 98, 72),
            radius_px: 8,
            color: PANEL_BG,
            ring: None,
        };
        assert_eq!(caps_bounds(&[], 1920, 1080), None);
        let b = caps_bounds(&[cap(100, 200)], 1920, 1080).expect("bounds");
        assert_eq!(b, Rect::new(99, 199, 11, 11));
        let b = caps_bounds(&[cap(100, 200), cap(400, 200)], 1920, 1080).expect("bounds");
        assert_eq!(b, Rect::new(99, 199, 311, 11));
        let b = caps_bounds(&[cap(0, 0)], 1920, 1080).expect("bounds");
        assert_eq!(b, Rect::new(0, 0, 10, 10), "pad must clip at the origin");
        assert_eq!(caps_bounds(&[cap(-50, -50)], 30, 30), None);
    }

    #[test]
    fn test_paint_corner_cap_translation_invariant() {
        // Painting an offset cap into a sub-rect DIB must produce the
        // same pixels as painting the original into a full-size DIB —
        // the mask layer's sub-rect allocation relies on it.
        let card = Rect::new(40, 30, 100, 100);
        let body = thumb_body(&card).expect("titled");
        let inner_rad = card_radius(&card) - THUMB_INSET as f32;
        let [bl, _] = bottom_corner_squares(&body, inner_rad + 4.0);
        let cap = CornerCap {
            square: bl,
            card,
            body,
            radius_px: card_radius(&card).round() as i32,
            color: 0x00112233,
            ring: Some((0x0000_00FF, 4)),
        };
        let (fw, fh) = (200, 200);
        let mut full = vec![0u32; (fw * fh) as usize];
        paint_corner_cap(&mut full, fw, fh, &cap);

        let bounds = caps_bounds(std::slice::from_ref(&cap), fw, fh).expect("bounds");
        let mut sub = vec![0u32; (bounds.width * bounds.height) as usize];
        let local = cap.offset(-bounds.x, -bounds.y);
        paint_corner_cap(&mut sub, bounds.width, bounds.height, &local);

        for y in 0..bounds.height {
            for x in 0..bounds.width {
                let full_px = full[((bounds.y + y) * fw + bounds.x + x) as usize];
                let sub_px = sub[(y * bounds.width + x) as usize];
                assert_eq!(sub_px, full_px, "pixel ({x},{y}) differs after translation");
            }
        }
    }

    #[test]
    fn test_premultiply_rect_touches_only_the_rect() {
        let (w, h) = (4, 4);
        let mut pixels = vec![0x00FF_FFFF_u32; (w * h) as usize];
        let alpha = vec![128_u8; (w * h) as usize];
        premultiply_rect(&mut pixels, &alpha, w, h, &Rect::new(1, 1, 2, 2));
        let inside =
            128 << 24 | (255 * 128 / 255) << 16 | (255 * 128 / 255) << 8 | (255 * 128 / 255);
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) as usize;
                if (1..3).contains(&x) && (1..3).contains(&y) {
                    assert_eq!(pixels[i], inside, "({x},{y}) premultiplied");
                } else {
                    assert_eq!(pixels[i], 0x00FF_FFFF, "({x},{y}) untouched");
                }
            }
        }
    }

    #[test]
    fn test_switch_workspace_input_carries_monitor_id() {
        let mut s = overlay_state(OverviewModel::default());
        s.monitor_id = Some(42);
        assert_eq!(
            s.handle_input(0x32),
            OverviewInputResult::Event(OverviewEvent::SwitchWorkspace {
                monitor_id: Some(42),
                workspace_index: 1,
            })
        );
    }

    #[test]
    fn extra_window_is_claimed_even_if_reply_was_not_read() {
        let (tx, _rx) = mpsc::channel();
        let mut requests = HashMap::from([(1, CreateWindowRequest::Waiting(tx))]);
        assert_eq!(publish_created_window(&mut requests, 1, Ok(42)), None);
        assert!(matches!(
            requests.remove(&1),
            Some(CreateWindowRequest::Ready(42))
        ));

        let (tx, _rx) = mpsc::channel();
        requests.insert(2, CreateWindowRequest::Waiting(tx));
        requests.remove(&2);
        assert_eq!(publish_created_window(&mut requests, 2, Ok(43)), Some(43));
    }

    #[test]
    fn retiring_focused_overlay_ignores_focus_loss_but_survivor_dismisses() {
        let mut retiring = overlay_state(glide_model(0));
        let mut remaining = overlay_state(glide_model(0));
        // hide_single_window clears visibility before ShowWindow can trigger
        // WM_KILLFOCUS and before the caller gives input to the next overlay.
        retiring.visible = false;
        assert!(!retiring.dismisses_on_focus_loss());
        remaining.input_generation = Some(2);
        remaining.selected = Some((0, 0));
        assert!(remaining.visible);
        assert!(matches!(
            remaining.handle_input(VK_RETURN.0),
            OverviewInputResult::Event(OverviewEvent::ActivateWindow(_))
        ));
        // A real click outside the remaining, visible overlay still closes it.
        assert!(remaining.dismisses_on_focus_loss());
    }

    #[test]
    fn vanished_card_cancels_queued_input_without_retiring_the_overlay() {
        let mut state = overlay_state(glide_model(0));
        let generation = state.input_generation.unwrap();
        state.pending_move = true;
        state.deferred_keys.push_back(VK_RETURN.0.into());
        state.cancel_window_move(generation.wrapping_add(1));
        assert!(state.pending_move);
        state.cancel_window_move(generation);
        assert!(state.deferred_keys.is_empty());
        assert!(!state.pending_move);
        assert_eq!(state.input_generation, Some(generation));
        assert!(matches!(
            state.handle_input(VK_ESCAPE.0),
            OverviewInputResult::Close
        ));
    }

    #[test]
    fn close_target_keeps_workspace_in_single_overlay_mode() {
        // Single-overlay mode (`show`) never assigns a monitor id.
        let single = overlay_state(glide_model(0));
        assert_eq!(single.monitor_id, None);
        // Activating a card on another workspace with `all_monitors` off must
        // still zoom the lone overlay toward that workspace, not the old row.
        assert_eq!(close_target_workspace(&single, Some(42), Some(3)), Some(3));

        let mut multi = overlay_state(glide_model(0));
        multi.monitor_id = Some(42);
        assert_eq!(close_target_workspace(&multi, Some(42), Some(3)), Some(3));
        assert_eq!(close_target_workspace(&multi, Some(7), Some(3)), None);
        assert_eq!(close_target_workspace(&multi, None, Some(3)), Some(3));
    }

    #[test]
    fn update_plan_hides_removed_updates_existing_and_creates_new_monitors() {
        let mut mapped = HashMap::new();
        mapped.insert(1, HWND(100 as *mut c_void));
        mapped.insert(2, HWND(200 as *mut c_void));
        let plan = plan_overlay_update(&mapped, &[1, 3]);
        assert_eq!(plan.hide, vec![HWND(200 as *mut c_void)]);
        assert_eq!(plan.update, vec![(HWND(100 as *mut c_void), 1)]);
        // Monitor 3 was empty when the overview opened; its first window must
        // still get an overlay on refresh.
        assert_eq!(plan.create, vec![3]);
    }

    #[test]
    fn acquire_if_changed_preserves_generation_for_same_target() {
        let session = OverviewInputSession::new();
        assert!(session.acquire_if_changed(100));
        let first = session.target().unwrap();
        // Re-showing the same overlay keeps the generation so an in-flight
        // move reply is not invalidated.
        assert!(!session.acquire_if_changed(100));
        assert_eq!(session.target().unwrap(), first);
        // Transferring to another overlay starts a new generation.
        assert!(session.acquire_if_changed(200));
        let second = session.target().unwrap();
        assert_ne!(second.generation, first.generation);
        assert_eq!(second.hwnd, 200);
    }

    #[test]
    fn closing_wins_over_in_flight_refresh_retire() {
        let mut state = overlay_state(glide_model(0));
        state.anim = Some(AnimState {
            phase: AnimPhase::Closing,
            started: std::time::Instant::now(),
            duration_ms: 150,
            easing: state.model.easing,
            row: 0,
            ticks: 0,
            notify: true,
        });
        // An in-flight refresh must not clear the closing animation or its
        // `notify` flag (which delivers `Dismissed` to the daemon).
        assert!(!try_retire_state_for_refresh(&mut state, true));
        assert!(state.visible);
        assert!(matches!(
            state.anim,
            Some(AnimState {
                phase: AnimPhase::Closing,
                notify: true,
                ..
            })
        ));

        // Even before an individual overlay's anim is installed, once the
        // group cycle is closing, refresh must abort without hiding it.
        let mut open_state = overlay_state(glide_model(0));
        assert!(!try_retire_state_for_refresh(&mut open_state, false));
        assert!(open_state.visible);

        // When the cycle is open and the overlay is not closing, retiring
        // clears visibility so WM_KILLFOCUS ignores the hide.
        assert!(try_retire_state_for_refresh(&mut open_state, true));
        assert!(!open_state.visible);
        assert!(open_state.anim.is_none());
    }

    #[test]
    fn transfer_if_unchanged_refuses_to_steal_focus_after_close_or_monitor_switch() {
        let session = OverviewInputSession::new();
        assert!(session.acquire_if_changed(100));
        let initial = session.target().unwrap();

        // User picks monitor 300 while a refresh is retiring monitor 100:
        // the refresh must not take focus back to monitor 200.
        assert!(session.acquire_if_changed(300));
        let user_picked = session.target().unwrap();
        assert_eq!(session.transfer_if_unchanged(initial, 200), None);
        assert_eq!(session.target(), Some(user_picked));

        // User closes Overview (releases input): refresh must not re-acquire.
        session.release();
        assert_eq!(session.transfer_if_unchanged(user_picked, 200), None);
        assert_eq!(session.target(), None);

        // Normal case: retiring monitor still owns input -> transfer succeeds.
        assert!(session.acquire_if_changed(100));
        let active = session.target().unwrap();
        let next_gen = session
            .transfer_if_unchanged(active, 200)
            .expect("transfer should succeed when target is unchanged");
        assert_eq!(
            session.target(),
            Some(OverviewInputTarget {
                hwnd: 200,
                generation: next_gen,
            })
        );
    }
}

#[cfg(test)]
mod lifecycle_tests;
