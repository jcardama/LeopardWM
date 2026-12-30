use crate::window_identity::WindowIdentity;
use crate::{recover_poisoned_mutex, HeldModifiers, Modifiers, Win32Error, WM_QUIT_LLHOOK_THREAD};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetAncestor, GetMessageW, GetSystemMetrics, GetWindowRect,
    GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindowVisible, IsZoomed, PeekMessageW,
    PostThreadMessageW, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx, WindowFromPoint,
    GA_ROOT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SM_CXDRAG, SM_CYDRAG, SM_SWAPBUTTON,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WH_MOUSE_LL, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN,
};

pub(crate) const SELF_INJECTED_INPUT_TAG: usize = 0x4C57_4D49;

static USER_PRESS_COUNT: AtomicU64 = AtomicU64::new(0);
static NEXT_OBSERVER_GENERATION: AtomicU64 = AtomicU64::new(1);
static KEYBOARD_OBSERVER_GENERATION: AtomicU64 = AtomicU64::new(0);
static MOUSE_OBSERVER_GENERATION: AtomicU64 = AtomicU64::new(0);
static DRAG_FLOAT_ARMED: AtomicU64 = AtomicU64::new(0);
static DRAG_FLOAT_ARMED_GENERATION: AtomicU64 = AtomicU64::new(0);
static SWALLOW_SECONDARY_UP: AtomicBool = AtomicBool::new(false);
static PRIMARY_BUTTON_HELD: AtomicBool = AtomicBool::new(false);
static PRIMARY_PRESS_GENERATION: AtomicU64 = AtomicU64::new(0);

/// [`Modifiers::bits`] of the keys that, held with the primary mouse button,
/// drag the window under the cursor. Zero disables it.
static DRAG_MODIFIER: AtomicI32 = AtomicI32::new(0);

/// Active modifier-drag state. Updated in the low-level mouse hook and consumed
/// by a dedicated worker thread so `WH_MOUSE_LL` never blocks on `SetWindowPos`.
static MODIFIER_DRAG_HWND: AtomicU64 = AtomicU64::new(0);
/// Latest dragged cursor position, packed `(x as u32) | ((y as u32) << 32)` so
/// coalesced moves never tear.
static MODIFIER_DRAG_TARGET_CURSOR: AtomicU64 = AtomicU64::new(0);
/// Cursor position of the swallowed press, packed like the target cursor.
static MODIFIER_DRAG_START_CURSOR: AtomicU64 = AtomicU64::new(0);
/// Set once the cursor leaves the system drag rectangle; until then the press
/// is a click and the window stays put.
static MODIFIER_DRAG_PAST_THRESHOLD: AtomicBool = AtomicBool::new(false);
static MODIFIER_DRAG_SHIFT: AtomicBool = AtomicBool::new(false);
static MODIFIER_DRAG_GENERATION: AtomicU64 = AtomicU64::new(0);
static MODIFIER_DRAG_MOVE_PENDING: AtomicBool = AtomicBool::new(false);
/// Tracks ownership of a swallowed primary button-down separately from the
/// active drag hwnd so an early worker abort (e.g. UIPI failure) still swallows
/// the matching button-up instead of leaking it to the target window.
static SWALLOW_MODIFIER_PRIMARY_UP: AtomicBool = AtomicBool::new(false);

static MODIFIER_DRAG_SENDER: Mutex<Option<std::sync::mpsc::Sender<ModifierDragCmd>>> =
    Mutex::new(None);

/// Latched by [`stop_modifier_drag`]; no drag starts or moves a window afterwards.
static MODIFIER_DRAG_SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);
/// Held by the worker while it handles one command.
static MODIFIER_DRAG_STEP: Mutex<()> = Mutex::new(());
/// How long [`stop_modifier_drag`] waits for the command being handled.
const MODIFIER_DRAG_STOP_WAIT: Duration = Duration::from_millis(100);

/// Whether [`stop_modifier_drag`] has run.
#[doc(hidden)]
pub fn modifier_drag_stopped() -> bool {
    MODIFIER_DRAG_SHUTTING_DOWN.load(Ordering::SeqCst)
}

#[inline]
fn pack_pos(x: i32, y: i32) -> u64 {
    (x as u32 as u64) | ((y as u32 as u64) << 32)
}

#[inline]
fn unpack_pos(packed: u64) -> (i32, i32) {
    (packed as u32 as i32, (packed >> 32) as u32 as i32)
}

enum ModifierDragCmd {
    Start {
        hwnd: u64,
        identity: WindowIdentity,
        held: HeldModifiers,
        generation: u64,
        start_pos: (i32, i32),
        press: (i32, i32),
        capture: Option<crate::event_hooks::MoveStartCapture>,
    },
    Move(u64),
    End {
        hwnd: u64,
        endpoint: DragEndpoint,
    },
}

const MODIFIER_DRAG_POS_TOLERANCE: i32 = 2;
/// How long an unconfirmed move holds back the next one. Some apps clamp or
/// snap their own position and never report the requested one.
const MODIFIER_DRAG_SETTLE_BOUND: Duration = Duration::from_millis(50);
/// Spacing between autonomous retries after a skipped move.
const MODIFIER_DRAG_RETRY_INTERVAL: Duration = Duration::from_millis(16);

#[inline]
fn positions_within_tolerance(a: (i32, i32), b: (i32, i32)) -> bool {
    (a.0 - b.0).abs() <= MODIFIER_DRAG_POS_TOLERANCE
        && (a.1 - b.1).abs() <= MODIFIER_DRAG_POS_TOLERANCE
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LandingState {
    /// Observed within tolerance of the requested target.
    Matched,
    /// Timed out, but the window moved away from its starting position and
    /// settled somewhere else (e.g. an app clamping or adjusting its own rect).
    SettledElsewhere,
    /// The window disappeared or never left its starting position, or
    /// shutdown stopped the drag.
    Abandoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DragEndpoint {
    cursor: (i32, i32),
    /// False for a click: the cursor never left the system drag rectangle.
    past_threshold: bool,
    shift_held: bool,
}

/// Window origin for `cursor`, holding it `offset` from the cursor but never so
/// far that the cursor leaves a window of `size`. A window can shrink mid-drag,
/// for example when it crosses to a lower-DPI monitor.
fn drag_window_origin(cursor: (i32, i32), offset: (i32, i32), size: (i32, i32)) -> (i32, i32) {
    let inside = |offset: i32, size: i32| offset.clamp(-(size - 1).max(0), 0);
    (
        cursor.0 + inside(offset.0, size.0),
        cursor.1 + inside(offset.1, size.1),
    )
}

fn apply_modifier_drag_pos(hwnd: u64, identity: WindowIdentity, x: i32, y: i32) -> bool {
    let raw = HWND(hwnd as usize as *mut std::ffi::c_void);
    // SWP_ASYNCWINDOWPOS posts the move without waiting on the target's UI
    // thread, so a slow or hung target cannot block drag teardown or future drags.
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    unsafe {
        if !crate::window_identity::window_identity_matches(raw, identity)
            || IsHungAppWindow(raw).as_bool()
        {
            return false;
        }
        if modifier_drag_stopped() {
            return false;
        }
        crate::window_ops::record_set_window_pos("user_press::modifier_drag_move", raw, flags);
        SetWindowPos(raw, None, x, y, 0, 0, flags).is_ok()
    }
}

fn publish_modifier_drag_end(hwnd: u64, drop: Option<crate::ModifierDragDrop>) {
    if let Some(sender) = crate::event_hooks::clone_event_sender() {
        let _ = sender.send(crate::WindowEvent::ModifierDragEnd(hwnd, drop));
    }
}

/// State owned by the modifier-drag worker thread.
struct ModifierDragWorker {
    queued: Option<(i32, i32)>,
    active: (u64, u64),
    /// The window admitted for this drag; its handle can be reused.
    identity: Option<WindowIdentity>,
    start_pos: (i32, i32),
    /// Window origin relative to the cursor at the press.
    offset: (i32, i32),
    moved_from_start: bool,
    last_move_at: Instant,
    retry_at: Option<Instant>,
}

impl ModifierDragWorker {
    fn new() -> Self {
        Self {
            queued: None,
            active: (0, 0),
            identity: None,
            start_pos: (0, 0),
            offset: (0, 0),
            moved_from_start: false,
            last_move_at: Instant::now(),
            retry_at: None,
        }
    }

    fn handle(&mut self, cmd: ModifierDragCmd) {
        let _step = MODIFIER_DRAG_STEP
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        match cmd {
            ModifierDragCmd::Start {
                hwnd,
                identity,
                held,
                generation,
                start_pos,
                press,
                capture,
            } => {
                self.active = (hwnd, generation);
                self.identity = Some(identity);
                self.start_pos = start_pos;
                self.offset = (start_pos.0 - press.0, start_pos.1 - press.1);
                self.moved_from_start = false;
                self.queued = None;
                self.retry_at = None;
                crate::keyboard_hook::mask_modifier_key(held);
                if !self.owns(hwnd) {
                    self.abort(hwnd, generation);
                    return;
                }
                if modifier_drag_stopped()
                    || overview_blocks_modifier_drag()
                    || MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) != generation
                {
                    self.abort(hwnd, generation);
                    return;
                }
                let _ = crate::focus::set_foreground_window_checked(hwnd, Some(identity));
                if let Some(sender) = crate::event_hooks::clone_event_sender() {
                    let _ = sender.send(crate::event_hooks::WindowEvent::MoveSizeStart(
                        hwnd, capture,
                    ));
                }
            }
            ModifierDragCmd::Move(generation) => self.follow_cursor(generation, false),
            ModifierDragCmd::End { hwnd, endpoint } => {
                self.retry_at = None;
                publish_modifier_drag_end(hwnd, self.complete(hwnd, endpoint));
            }
        }
    }

    fn retry_deferred_move(&mut self) {
        let _step = MODIFIER_DRAG_STEP
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        if self.retry_at.is_none() {
            return;
        }
        let generation = self.active.1;
        self.follow_cursor(generation, true);
    }

    /// Whether `hwnd` is still the window admitted for this drag.
    fn owns(&self, hwnd: u64) -> bool {
        self.identity.is_some_and(|identity| {
            crate::window_identity::window_identity_matches(HWND(hwnd as usize as *mut _), identity)
        })
    }

    /// Close this drag early without moving or confirming anything.
    fn abort(&mut self, hwnd: u64, generation: u64) {
        self.queued = None;
        self.retry_at = None;
        if MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) == generation
            && MODIFIER_DRAG_HWND
                .compare_exchange(hwnd, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            publish_modifier_drag_end(hwnd, None);
        }
    }

    /// Where `hwnd`, at its current size, belongs for `cursor`.
    fn window_origin(&self, hwnd: u64, cursor: (i32, i32)) -> Option<(i32, i32)> {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(HWND(hwnd as usize as *mut _), &mut rect) }.ok()?;
        Some(drag_window_origin(
            cursor,
            self.offset,
            (rect.right - rect.left, rect.bottom - rect.top),
        ))
    }

    fn drag_still_active(&self, hwnd: u64, generation: u64) -> bool {
        !modifier_drag_stopped()
            && MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) == generation
            && MODIFIER_DRAG_HWND.load(Ordering::Acquire) == hwnd
    }

    fn follow_cursor(&mut self, generation: u64, from_retry: bool) {
        self.retry_at = None;
        let min_interval = Duration::from_millis(6);
        let elapsed = self.last_move_at.elapsed();
        if elapsed < min_interval {
            std::thread::sleep(min_interval - elapsed);
        }
        if modifier_drag_stopped() || MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) != generation
        {
            return;
        }
        if !from_retry {
            MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::SeqCst);
        }
        let hwnd = MODIFIER_DRAG_HWND.load(Ordering::Acquire);
        if hwnd == 0 || self.active != (hwnd, generation) {
            return;
        }
        // Snapshot the target before rechecking generation/HWND so a newly
        // admitted drag cannot feed the old drag a different target.
        let mut cursor = unpack_pos(MODIFIER_DRAG_TARGET_CURSOR.load(Ordering::Acquire));
        if !self.drag_still_active(hwnd, generation) {
            return;
        }
        if !self.owns(hwnd) {
            self.abort(hwnd, generation);
            return;
        }
        let raw = HWND(hwnd as usize as *mut _);
        let mut actual = crate::placement::observed_async_position(raw);
        if actual.is_some_and(|a| a != self.start_pos) {
            self.moved_from_start = true;
        }
        // Keep at most one asynchronous move outstanding. Past the settle
        // bound, an owner that answers has handled it wherever it landed.
        let mut settled_elsewhere_at = None;
        if let Some(previous) = self.queued {
            let matched = actual.is_some_and(|a| positions_within_tolerance(a, previous));
            let mut probed = false;
            let answered_elsewhere = !matched
                && actual.is_some()
                && self.last_move_at.elapsed() >= MODIFIER_DRAG_SETTLE_BOUND
                && {
                    probed = true;
                    crate::placement::placement_owner_answers(raw, 5)
                };
            if !matched {
                cursor = unpack_pos(MODIFIER_DRAG_TARGET_CURSOR.load(Ordering::Acquire));
                if !self.drag_still_active(hwnd, generation) {
                    return;
                }
                if probed && !self.owns(hwnd) {
                    self.abort(hwnd, generation);
                    return;
                }
            }
            if !matched && !answered_elsewhere {
                if self
                    .window_origin(hwnd, cursor)
                    .is_some_and(|position| position != previous)
                {
                    self.retry_at = Some(Instant::now() + MODIFIER_DRAG_RETRY_INTERVAL);
                }
                return;
            }
            if answered_elsewhere {
                settled_elsewhere_at = Some(previous);
                actual = crate::placement::observed_async_position(raw);
                if actual.is_some_and(|a| a != self.start_pos) {
                    self.moved_from_start = true;
                }
            }
        }
        self.queued = None;
        let position = self.window_origin(hwnd, cursor);
        if position.is_some() && (actual == position || settled_elsewhere_at == position) {
            return;
        }
        if !self.drag_still_active(hwnd, generation) {
            return;
        }
        self.last_move_at = Instant::now();
        match position.zip(self.identity) {
            Some(((x, y), identity)) if apply_modifier_drag_pos(hwnd, identity, x, y) => {
                self.queued = position
            }
            _ => self.abort(hwnd, generation),
        }
    }

    fn wait_for_landing(
        &mut self,
        hwnd: u64,
        position: (i32, i32),
        deadline: Instant,
    ) -> LandingState {
        let raw = HWND(hwnd as usize as *mut _);
        loop {
            if modifier_drag_stopped() || !self.owns(hwnd) {
                return LandingState::Abandoned;
            }
            let Some(actual) = crate::placement::observed_async_position(raw) else {
                return LandingState::Abandoned;
            };
            if actual != self.start_pos {
                self.moved_from_start = true;
            }
            if (self.moved_from_start || position == self.start_pos)
                && positions_within_tolerance(actual, position)
            {
                return LandingState::Matched;
            }
            if Instant::now() >= deadline {
                return if self.moved_from_start {
                    LandingState::SettledElsewhere
                } else {
                    LandingState::Abandoned
                };
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Finish the drag of `hwnd`, returning the drop for the daemon, or `None`
    /// to restore the layout.
    fn complete(&mut self, hwnd: u64, endpoint: DragEndpoint) -> Option<crate::ModifierDragDrop> {
        let mut queued = self.queued.take();
        // A click must not be treated as a drop, so the layout stays intact
        // (preserving custom stack heights and tab order).
        let drop = if endpoint.past_threshold {
            self.land(hwnd, endpoint, &mut queued)
        } else {
            None
        };
        if let Some((x, y)) = queued.filter(|_| self.owns(hwnd)) {
            // Keep the daemon's drop or cancel placement ordered behind the
            // outstanding native drag move.
            crate::placement::record_queued_owner_position(hwnd, x, y, Some(self.start_pos));
        }
        drop
    }

    /// Put `hwnd` at the release point, leaving in `queued` any move still
    /// outstanding.
    fn land(
        &mut self,
        hwnd: u64,
        endpoint: DragEndpoint,
        queued: &mut Option<(i32, i32)>,
    ) -> Option<crate::ModifierDragDrop> {
        let deadline = Instant::now() + Duration::from_millis(250);
        // Drain the previous move first. A window already at the release point
        // can otherwise appear confirmed while another move is still queued.
        if let Some(position) = *queued {
            // A timeout leaves the move recorded as outstanding. Stop early
            // enough to still apply and confirm the release point.
            match self.wait_for_landing(hwnd, position, deadline - MODIFIER_DRAG_SETTLE_BOUND) {
                LandingState::Matched => *queued = None,
                LandingState::SettledElsewhere => {}
                LandingState::Abandoned => return None,
            }
        }
        if !self.owns(hwnd) {
            return None;
        }
        let raw = HWND(hwnd as usize as *mut _);
        let actual = crate::placement::observed_async_position(raw)?;
        if actual != self.start_pos {
            self.moved_from_start = true;
        }
        let target = self.window_origin(hwnd, endpoint.cursor)?;
        if !self.moved_from_start || !positions_within_tolerance(actual, target) {
            self.move_and_wait(hwnd, target, deadline, queued)?;
            // That move can itself shrink the window, e.g. onto a lower-DPI
            // monitor. Let the owner finish handling it before measuring.
            let _ = crate::placement::placement_owner_answers(raw, 5);
            let resized = self.window_origin(hwnd, endpoint.cursor)?;
            if resized != target {
                let deadline = deadline.max(Instant::now() + MODIFIER_DRAG_SETTLE_BOUND);
                self.move_and_wait(hwnd, resized, deadline, queued)?;
            }
        }
        if !self.owns(hwnd) {
            return None;
        }
        Some(crate::ModifierDragDrop {
            rect: crate::get_window_visible_rect(hwnd)?,
            cursor: endpoint.cursor,
            shift_held: endpoint.shift_held,
        })
    }

    fn move_and_wait(
        &mut self,
        hwnd: u64,
        position: (i32, i32),
        deadline: Instant,
        queued: &mut Option<(i32, i32)>,
    ) -> Option<()> {
        if !apply_modifier_drag_pos(hwnd, self.identity?, position.0, position.1) {
            return None;
        }
        *queued = Some(position);
        match self.wait_for_landing(hwnd, position, deadline) {
            LandingState::Matched => *queued = None,
            LandingState::SettledElsewhere => {}
            LandingState::Abandoned => return None,
        }
        Some(())
    }
}

fn ensure_modifier_drag_worker() -> bool {
    let mut guard = MODIFIER_DRAG_SENDER
        .lock()
        .unwrap_or_else(recover_poisoned_mutex);
    if guard.is_some() {
        return true;
    }
    let (tx, rx) = std::sync::mpsc::channel::<ModifierDragCmd>();
    match std::thread::Builder::new()
        .name("modifier-drag-worker".into())
        .spawn(move || {
            let mut worker = ModifierDragWorker::new();
            loop {
                let next = match worker.retry_at {
                    Some(deadline) => {
                        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                            Ok(cmd) => Some(cmd),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    None => match rx.recv() {
                        Ok(cmd) => Some(cmd),
                        Err(_) => break,
                    },
                };
                match next {
                    Some(cmd) => worker.handle(cmd),
                    None => worker.retry_deferred_move(),
                }
            }
        }) {
        Ok(_) => {
            *guard = Some(tx);
            true
        }
        Err(error) => {
            tracing::warn!("Failed to spawn modifier-drag worker thread: {error}");
            false
        }
    }
}

fn send_modifier_drag_cmd(cmd: ModifierDragCmd) -> bool {
    let mut guard = MODIFIER_DRAG_SENDER
        .lock()
        .unwrap_or_else(recover_poisoned_mutex);
    let Some(tx) = guard.as_ref() else {
        return false;
    };
    if tx.send(cmd).is_ok() {
        true
    } else {
        *guard = None;
        false
    }
}

/// True while any modifier-initiated drag is in progress.
pub(crate) fn is_any_modifier_drag_active() -> bool {
    MODIFIER_DRAG_HWND.load(Ordering::Acquire) != 0
}

/// Set the modifier combination (for example "Win" or "Alt+RShift") that drags
/// the window under the cursor when held with the primary mouse button.
/// "none", empty, and unrecognised values disable it.
pub fn set_drag_modifier(modifier: &str) {
    let bits = crate::parse_drag_modifier_string(modifier)
        .flatten()
        .map_or(0, |modifiers| modifiers.bits());
    DRAG_MODIFIER.store(bits, Ordering::Relaxed);
    if bits != 0 {
        let _ = ensure_modifier_drag_worker();
    }
    tracing::debug!(
        "Drag modifier set to: {} (bits=0x{bits:x})",
        leopardwm_ipc::log_text::text(modifier)
    );
}

fn configured_drag_modifier() -> Option<Modifiers> {
    match DRAG_MODIFIER.load(Ordering::Relaxed) {
        0 => None,
        bits => Some(Modifiers::from_bits(bits)),
    }
}

/// Stop modifier dragging for good, before shutdown recovery places windows.
/// No drag move is issued once this returns; the command being handled gets
/// [`MODIFIER_DRAG_STOP_WAIT`] to finish.
pub fn stop_modifier_drag() {
    MODIFIER_DRAG_SHUTTING_DOWN.store(true, Ordering::SeqCst);
    MODIFIER_DRAG_GENERATION.fetch_add(1, Ordering::AcqRel);
    MODIFIER_DRAG_HWND.store(0, Ordering::Release);
    SWALLOW_MODIFIER_PRIMARY_UP.store(false, Ordering::Release);
    let deadline = Instant::now() + MODIFIER_DRAG_STOP_WAIT;
    while matches!(
        MODIFIER_DRAG_STEP.try_lock(),
        Err(std::sync::TryLockError::WouldBlock)
    ) {
        if Instant::now() >= deadline {
            tracing::warn!("Modifier drag did not finish before shutdown recovery");
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn overview_blocks_modifier_drag() -> bool {
    crate::overview_strip::takes_wheel() || crate::overview::INPUT_SESSION.target().is_some()
}

/// End a drag whose release will not be seen, as after a locked session,
/// sleep, or opening the overview, without treating it as a drop or stopping
/// future drags.
pub fn cancel_active_modifier_drag() {
    MODIFIER_DRAG_GENERATION.fetch_add(1, Ordering::AcqRel);
    MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::Release);
    SWALLOW_MODIFIER_PRIMARY_UP.store(false, Ordering::Release);
    let hwnd = MODIFIER_DRAG_HWND.swap(0, Ordering::AcqRel);
    if hwnd != 0 {
        end_modifier_drag(
            hwnd,
            DragEndpoint {
                past_threshold: false,
                ..drag_endpoint(None)
            },
        );
    }
}

/// True when exactly the configured modifiers are down, so other chords such
/// as Win+Shift+click are left alone. As for hotkeys, the left Ctrl that AltGr
/// synthesizes is ignored when right Alt is asked for.
fn drag_modifier_held(configured: Modifiers, held: HeldModifiers) -> bool {
    configured.matches(held)
        || (configured.requires_ralt()
            && held.lctrl
            && held.ralt
            && configured.matches(held.without_lctrl()))
}

/// The top-level window to drag for a press at `pt`, if it is a manageable,
/// non-minimized, non-maximized app window.
fn drag_target_window(
    pt: windows::Win32::Foundation::POINT,
) -> Option<windows::Win32::Foundation::HWND> {
    unsafe {
        let hit = WindowFromPoint(pt);
        if hit.0.is_null() {
            return None;
        }
        let root = GetAncestor(hit, GA_ROOT);
        if root.0.is_null()
            || !IsWindowVisible(root).as_bool()
            || IsIconic(root).as_bool()
            || IsZoomed(root).as_bool()
        {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(root, Some(&mut pid));
        if pid == std::process::id() {
            return None;
        }
        // Never grab a borderless-fullscreen window (typically a game): dragging
        // it would pull it out of fullscreen and strand it mid-screen.
        if crate::is_borderless_fullscreen_window(root.0 as usize as u64) {
            return None;
        }
        crate::should_emit_window_event(root).then_some(root)
    }
}

/// Start dragging the window under the cursor directly from the mouse hook.
/// Returns true when the press should be swallowed; subsequent mouse moves
/// reposition the window on a worker thread until the primary button is released.
fn try_start_modifier_drag(pt: POINT) -> bool {
    if overview_blocks_modifier_drag() {
        return false;
    }
    let Some(configured) = configured_drag_modifier() else {
        return false;
    };
    let held = crate::keyboard_hook::held_modifiers();
    if !drag_modifier_held(configured, held) {
        return false;
    }
    let Some(hwnd) = drag_target_window(pt) else {
        return false;
    };
    let Some(identity) = crate::window_identity::capture_window_identity(hwnd) else {
        return false;
    };
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return false;
    }
    if MODIFIER_DRAG_HWND.load(Ordering::Acquire) != 0 {
        let _ = finish_modifier_drag(None);
    }
    let hwnd_id = hwnd.0 as usize as u64;
    let capture = capture_move_size_start(hwnd_id)
        .map(|mut c| {
            c.modifier_drag = true;
            c
        })
        .or_else(|| {
            Some(crate::event_hooks::MoveStartCapture {
                rect: leopardwm_core_layout::Rect::new(
                    rect.left,
                    rect.top,
                    (rect.right - rect.left).max(0),
                    (rect.bottom - rect.top).max(0),
                ),
                generation: PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst),
                modifier_drag: true,
            })
        });
    begin_modifier_drag(hwnd_id, identity, pt, (rect.left, rect.top), held, capture)
}

/// Publish the state of a drag of `hwnd`, whose outer rect starts at
/// `window_pos`, and take ownership of the press at `pt`.
fn begin_modifier_drag(
    hwnd: u64,
    identity: WindowIdentity,
    pt: POINT,
    window_pos: (i32, i32),
    held: HeldModifiers,
    capture: Option<crate::event_hooks::MoveStartCapture>,
) -> bool {
    if modifier_drag_stopped() || overview_blocks_modifier_drag() {
        return false;
    }
    let generation = MODIFIER_DRAG_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    MODIFIER_DRAG_TARGET_CURSOR.store(pack_pos(pt.x, pt.y), Ordering::Release);
    MODIFIER_DRAG_START_CURSOR.store(pack_pos(pt.x, pt.y), Ordering::Relaxed);
    MODIFIER_DRAG_PAST_THRESHOLD.store(false, Ordering::Relaxed);
    MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::Relaxed);
    MODIFIER_DRAG_SHIFT.store(crate::is_shift_key_pressed(), Ordering::Relaxed);
    MODIFIER_DRAG_HWND.store(hwnd, Ordering::Release);
    if !send_modifier_drag_cmd(ModifierDragCmd::Start {
        hwnd,
        identity,
        held,
        generation,
        start_pos: window_pos,
        press: (pt.x, pt.y),
        capture,
    }) {
        let _ = MODIFIER_DRAG_HWND.compare_exchange(hwnd, 0, Ordering::AcqRel, Ordering::Acquire);
        return false;
    }
    SWALLOW_MODIFIER_PRIMARY_UP.store(true, Ordering::Release);
    true
}

/// `threshold` is the distance the cursor may travel on each axis and still
/// count as a click.
fn exceeds_drag_threshold(start: (i32, i32), now: (i32, i32), threshold: (i32, i32)) -> bool {
    (now.0 - start.0).abs() > threshold.0.max(1) || (now.1 - start.1).abs() > threshold.1.max(1)
}

fn system_drag_threshold() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) }
}

/// Whether this drag's cursor, now at `pt`, has ever left the drag rectangle.
fn drag_past_threshold(pt: POINT) -> bool {
    if MODIFIER_DRAG_PAST_THRESHOLD.load(Ordering::Relaxed) {
        return true;
    }
    let start = unpack_pos(MODIFIER_DRAG_START_CURSOR.load(Ordering::Relaxed));
    let past = exceeds_drag_threshold(start, (pt.x, pt.y), system_drag_threshold());
    if past {
        MODIFIER_DRAG_PAST_THRESHOLD.store(true, Ordering::Relaxed);
    }
    past
}

fn update_modifier_drag(pt: POINT) {
    if !drag_past_threshold(pt) {
        return;
    }
    MODIFIER_DRAG_TARGET_CURSOR.store(pack_pos(pt.x, pt.y), Ordering::Release);
    MODIFIER_DRAG_SHIFT.store(crate::is_shift_key_pressed(), Ordering::Relaxed);
    if !MODIFIER_DRAG_MOVE_PENDING.swap(true, Ordering::SeqCst) {
        let _ = send_modifier_drag_cmd(ModifierDragCmd::Move(
            MODIFIER_DRAG_GENERATION.load(Ordering::Acquire),
        ));
    }
}

fn finish_modifier_drag(release_pt: Option<POINT>) -> bool {
    let hwnd = MODIFIER_DRAG_HWND.swap(0, Ordering::AcqRel);
    if hwnd == 0 {
        return false;
    }
    end_modifier_drag(hwnd, drag_endpoint(release_pt));
    true
}

fn end_modifier_drag(hwnd: u64, endpoint: DragEndpoint) {
    if !send_modifier_drag_cmd(ModifierDragCmd::End { hwnd, endpoint }) {
        // The worker is gone; the daemon must still close the drag it opened.
        publish_modifier_drag_end(hwnd, None);
    }
}

fn drag_endpoint(release_pt: Option<POINT>) -> DragEndpoint {
    match release_pt {
        Some(pt) => DragEndpoint {
            cursor: (pt.x, pt.y),
            past_threshold: drag_past_threshold(pt),
            shift_held: crate::is_shift_key_pressed(),
        },
        None => DragEndpoint {
            cursor: unpack_pos(MODIFIER_DRAG_TARGET_CURSOR.load(Ordering::Acquire)),
            past_threshold: MODIFIER_DRAG_PAST_THRESHOLD.load(Ordering::Relaxed),
            shift_held: MODIFIER_DRAG_SHIFT.load(Ordering::Relaxed),
        },
    }
}

fn finish_modifier_drag_release(release_pt: POINT) -> bool {
    let ended = finish_modifier_drag(Some(release_pt));
    let swallowed = SWALLOW_MODIFIER_PRIMARY_UP.swap(false, Ordering::AcqRel);
    ended || swallowed
}

/// Retire a drag whose release the hook missed before forwarding a new primary
/// press. Otherwise the old drag still owns its swallow flag and the app gets
/// a button-down whose matching button-up would be swallowed.
fn retire_stale_modifier_drag_before_press() {
    if MODIFIER_DRAG_HWND.load(Ordering::Acquire) != 0
        || SWALLOW_MODIFIER_PRIMARY_UP.load(Ordering::Acquire)
    {
        let _ = finish_modifier_drag(None);
        SWALLOW_MODIFIER_PRIMARY_UP.store(false, Ordering::Release);
    }
}

pub(crate) fn capture_move_size_start(hwnd: u64) -> Option<crate::event_hooks::MoveStartCapture> {
    // Read the generation before the held flag: a release and new press between
    // the two reads then changes the generation and fails the recheck below.
    let generation = PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst);
    if !PRIMARY_BUTTON_HELD.load(Ordering::SeqCst) {
        return None;
    }
    let rect = crate::get_window_visible_rect(hwnd)?;
    if !PRIMARY_BUTTON_HELD.load(Ordering::SeqCst)
        || PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst) != generation
    {
        return None;
    }
    Some(crate::event_hooks::MoveStartCapture {
        rect,
        generation,
        modifier_drag: false,
    })
}

pub fn arm_drag_float(hwnd: u64, generation: u64) {
    disarm_drag_float();
    DRAG_FLOAT_ARMED_GENERATION.store(generation, Ordering::SeqCst);
    DRAG_FLOAT_ARMED.store(hwnd, Ordering::SeqCst);
    if !PRIMARY_BUTTON_HELD.load(Ordering::SeqCst)
        || PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst) != generation
    {
        let _ = DRAG_FLOAT_ARMED.compare_exchange(hwnd, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}

pub fn disarm_drag_float() {
    DRAG_FLOAT_ARMED.store(0, Ordering::SeqCst);
}

#[derive(Debug, PartialEq, Eq)]
enum DragFloatDecision {
    Pass,
    Request(u64),
    ClearSwallow,
    SwallowUp,
    PrimaryDown,
    PrimaryUp,
}

fn drag_float_decision(
    ncode: i32,
    message: u32,
    self_injected: bool,
    swapped: bool,
    armed: u64,
    swallow_up: bool,
    primary_held: bool,
) -> DragFloatDecision {
    if ncode < 0 || self_injected {
        return DragFloatDecision::Pass;
    }
    let (secondary_down, secondary_up, primary_down, primary_up) = if swapped {
        (WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN, WM_RBUTTONUP)
    } else {
        (WM_RBUTTONDOWN, WM_RBUTTONUP, WM_LBUTTONDOWN, WM_LBUTTONUP)
    };
    if message == secondary_down {
        if armed == 0 || !primary_held {
            DragFloatDecision::ClearSwallow
        } else {
            DragFloatDecision::Request(armed)
        }
    } else if message == secondary_up && swallow_up {
        DragFloatDecision::SwallowUp
    } else if message == primary_down {
        DragFloatDecision::PrimaryDown
    } else if message == primary_up {
        DragFloatDecision::PrimaryUp
    } else {
        DragFloatDecision::Pass
    }
}

fn handle_drag_float_mouse(ncode: i32, message: u32, self_injected: bool, swapped: bool) -> bool {
    let armed = DRAG_FLOAT_ARMED.load(Ordering::SeqCst);
    match drag_float_decision(
        ncode,
        message,
        self_injected,
        swapped,
        armed,
        SWALLOW_SECONDARY_UP.load(Ordering::SeqCst),
        PRIMARY_BUTTON_HELD.load(Ordering::SeqCst),
    ) {
        DragFloatDecision::Request(hwnd) => {
            if DRAG_FLOAT_ARMED_GENERATION.load(Ordering::SeqCst)
                != PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst)
                || DRAG_FLOAT_ARMED.load(Ordering::SeqCst) != hwnd
            {
                let _ =
                    DRAG_FLOAT_ARMED.compare_exchange(hwnd, 0, Ordering::SeqCst, Ordering::SeqCst);
                SWALLOW_SECONDARY_UP.store(false, Ordering::SeqCst);
                return false;
            }
            if let Some(sender) = crate::event_hooks::clone_event_sender() {
                let _ = sender.send(crate::event_hooks::WindowEvent::DragDropToggled(hwnd));
            }
            SWALLOW_SECONDARY_UP.store(true, Ordering::SeqCst);
            true
        }
        DragFloatDecision::ClearSwallow => {
            if armed != 0 {
                let _ =
                    DRAG_FLOAT_ARMED.compare_exchange(armed, 0, Ordering::SeqCst, Ordering::SeqCst);
            }
            SWALLOW_SECONDARY_UP.store(false, Ordering::SeqCst);
            false
        }
        DragFloatDecision::SwallowUp => {
            SWALLOW_SECONDARY_UP.store(false, Ordering::SeqCst);
            true
        }
        DragFloatDecision::PrimaryDown => {
            PRIMARY_BUTTON_HELD.store(true, Ordering::SeqCst);
            PRIMARY_PRESS_GENERATION.fetch_add(1, Ordering::SeqCst);
            disarm_drag_float();
            false
        }
        DragFloatDecision::PrimaryUp => {
            PRIMARY_BUTTON_HELD.store(false, Ordering::SeqCst);
            disarm_drag_float();
            false
        }
        DragFloatDecision::Pass => false,
    }
}

pub fn user_press_count() -> Option<u64> {
    let count = USER_PRESS_COUNT.load(Ordering::SeqCst);
    if KEYBOARD_OBSERVER_GENERATION.load(Ordering::SeqCst) == 0
        || MOUSE_OBSERVER_GENERATION.load(Ordering::SeqCst) == 0
    {
        return None;
    }
    // Reject a snapshot spanning an observer gap, even if both hooks are back by now.
    (USER_PRESS_COUNT.load(Ordering::SeqCst) == count).then_some(count)
}

pub(crate) fn next_observer_generation() -> u64 {
    NEXT_OBSERVER_GENERATION.fetch_add(1, Ordering::SeqCst)
}

pub(crate) fn set_keyboard_observer_installed(generation: u64, installed: bool) {
    set_observer_installed(&KEYBOARD_OBSERVER_GENERATION, generation, installed);
}

pub(crate) fn set_mouse_observer_installed(generation: u64, installed: bool) {
    set_observer_installed(&MOUSE_OBSERVER_GENERATION, generation, installed);
}

fn set_observer_installed(observer: &AtomicU64, generation: u64, installed: bool) {
    if installed {
        record_user_press();
        observer.store(generation, Ordering::SeqCst);
    } else if observer
        .compare_exchange(generation, 0, Ordering::SeqCst, Ordering::SeqCst)
        .is_ok()
    {
        record_user_press();
    }
}

pub(crate) fn record_user_press() {
    USER_PRESS_COUNT.fetch_add(1, Ordering::SeqCst);
}

pub struct MousePressHookHandle {
    thread_id: u32,
    generation: u64,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MousePressHookHandle {
    fn drop(&mut self) {
        SWALLOW_MODIFIER_PRIMARY_UP.store(false, Ordering::Release);
        let _ = finish_modifier_drag(None);
        set_mouse_observer_installed(self.generation, false);
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT_LLHOOK_THREAD, WPARAM(0), LPARAM(0));
        }
        if let Some(thread) = self.thread.take() {
            for _ in 0..30 {
                if thread.is_finished() {
                    let _ = thread.join();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
}

pub fn install_mouse_press_hook() -> Result<MousePressHookHandle, Win32Error> {
    if DRAG_MODIFIER.load(Ordering::Relaxed) != 0 {
        let _ = ensure_modifier_drag_worker();
    }
    let (init_tx, init_rx) = std::sync::mpsc::channel();
    let generation = next_observer_generation();
    let thread = std::thread::Builder::new()
        .name("mouse-press-hook".into())
        .spawn(move || unsafe {
            let thread_id = GetCurrentThreadId();
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            let hook = match SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_press_hook_proc), None, 0) {
                Ok(hook) => hook,
                Err(error) => {
                    let _ = init_tx.send(Err(Win32Error::HookInstallFailed(format!(
                        "SetWindowsHookExW for mouse presses failed: {error}"
                    ))));
                    return;
                }
            };
            set_mouse_observer_installed(generation, true);
            let _ = init_tx.send(Ok(thread_id));
            loop {
                let ret = GetMessageW(&mut msg, None, 0, 0).0;
                if ret <= 0 || msg.message == WM_QUIT_LLHOOK_THREAD {
                    break;
                }
                let _ = DispatchMessageW(&msg);
            }
            set_mouse_observer_installed(generation, false);
            let _ = UnhookWindowsHookEx(hook);
        })
        .map_err(|error| {
            Win32Error::HookInstallFailed(format!(
                "Failed to spawn mouse press hook thread: {error}"
            ))
        })?;
    let thread_id = init_rx.recv().map_err(|_| {
        Win32Error::HookInstallFailed("Mouse press hook thread initialization failed".into())
    })??;
    Ok(MousePressHookHandle {
        thread_id,
        generation,
        thread: Some(thread),
    })
}

unsafe extern "system" fn mouse_press_hook_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if ncode >= 0 && wparam.0 as u32 == WM_MOUSEMOVE {
        if MODIFIER_DRAG_HWND.load(Ordering::Relaxed) != 0 {
            let mouse = &*(lparam.0 as *const MSLLHOOKSTRUCT);
            if mouse.dwExtraInfo != SELF_INJECTED_INPUT_TAG {
                // The press that started this drag was swallowed by this hook, so
                // GetAsyncKeyState never sees the button as down on some Windows
                // builds. Rely on the swallowed button-up to end the drag instead.
                update_modifier_drag(mouse.pt);
            }
        }
        return CallNextHookEx(None, ncode, wparam, lparam);
    }
    if ncode >= 0
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
        )
    {
        let mouse = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        if mouse.dwExtraInfo != SELF_INJECTED_INPUT_TAG {
            record_user_press();
        }
    }
    if ncode >= 0
        && matches!(
            wparam.0 as u32,
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP
        )
    {
        let mouse = &*(lparam.0 as *const MSLLHOOKSTRUCT);
        let self_injected = mouse.dwExtraInfo == SELF_INJECTED_INPUT_TAG;
        let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
        let message = wparam.0 as u32;
        if handle_drag_float_mouse(ncode, message, self_injected, swapped) {
            return LRESULT(1);
        }
        let (primary_down, primary_up) = if swapped {
            (WM_RBUTTONDOWN, WM_RBUTTONUP)
        } else {
            (WM_LBUTTONDOWN, WM_LBUTTONUP)
        };
        if message == primary_down && !self_injected {
            // Retire a drag whose release was missed before forwarding this
            // press, so the app never receives a button-down without its match.
            retire_stale_modifier_drag_before_press();
            if try_start_modifier_drag(mouse.pt) {
                return LRESULT(1);
            }
        }
        if message == primary_up && !self_injected && finish_modifier_drag_release(mouse.pt) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, ncode, wparam, lparam)
}

#[cfg(test)]
pub(crate) static PRESS_COUNT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        LLMHF_INJECTED, PM_REMOVE, WM_MOUSEHWHEEL, WM_MOUSEWHEEL,
    };

    /// Records the commands the hook would send to the drag worker.
    struct FakeDragWorker {
        commands: std::sync::mpsc::Receiver<ModifierDragCmd>,
        previous: Option<std::sync::mpsc::Sender<ModifierDragCmd>>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl FakeDragWorker {
        fn install() -> Self {
            let lock = PRESS_COUNT_TEST_LOCK
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            let (sender, commands) = std::sync::mpsc::channel();
            let previous = MODIFIER_DRAG_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex)
                .replace(sender);
            Self {
                commands,
                previous,
                _lock: lock,
            }
        }
    }

    impl Drop for FakeDragWorker {
        fn drop(&mut self) {
            DRAG_MODIFIER.store(0, Ordering::SeqCst);
            MODIFIER_DRAG_SHUTTING_DOWN.store(false, Ordering::SeqCst);
            MODIFIER_DRAG_HWND.store(0, Ordering::SeqCst);
            SWALLOW_MODIFIER_PRIMARY_UP.store(false, Ordering::SeqCst);
            *MODIFIER_DRAG_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex) = self.previous.take();
        }
    }

    struct EventCapture {
        events: std::sync::mpsc::Receiver<crate::WindowEvent>,
        previous: Option<std::sync::mpsc::Sender<crate::WindowEvent>>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl EventCapture {
        fn install() -> Self {
            let lock = crate::event_hooks::GLOBAL_SENDER_TEST_LOCK
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            let previous = crate::event_hooks::clone_event_sender();
            crate::event_hooks::clear_event_sender();
            let (sender, events) = std::sync::mpsc::channel();
            crate::event_hooks::set_event_sender(sender).unwrap();
            Self {
                events,
                previous,
                _lock: lock,
            }
        }

        fn drag_end(&self) -> (u64, Option<crate::ModifierDragDrop>) {
            let mut skipped = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                match event {
                    crate::WindowEvent::ModifierDragEnd(hwnd, drop) => return (hwnd, drop),
                    other => skipped.push(other),
                }
            }
            panic!("expected a modifier drag end, skipped unrelated events: {skipped:?}");
        }

        fn wait_for<T>(
            &self,
            label: &str,
            timeout: Duration,
            mut accept: impl FnMut(crate::WindowEvent) -> Result<T, crate::WindowEvent>,
        ) -> T {
            let deadline = Instant::now() + timeout;
            let mut skipped = Vec::new();
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                match self.events.recv_timeout(remaining) {
                    Ok(event) => match accept(event) {
                        Ok(value) => return value,
                        Err(other) => skipped.push(other),
                    },
                    Err(error) => panic!(
                        "expected {label} within {timeout:?} ({error:?}), skipped: {skipped:?}"
                    ),
                }
            }
        }

        fn drag_drop_toggled(&self) -> u64 {
            let mut skipped = Vec::new();
            while let Ok(event) = self.events.try_recv() {
                match event {
                    crate::WindowEvent::DragDropToggled(hwnd) => return hwnd,
                    other => skipped.push(other),
                }
            }
            panic!("expected a drag-drop toggle, skipped unrelated events: {skipped:?}");
        }

        fn assert_no_drag_drop_toggled(&self) {
            while let Ok(event) = self.events.try_recv() {
                assert!(
                    !matches!(event, crate::WindowEvent::DragDropToggled(_)),
                    "unexpected drag-drop toggle: {event:?}"
                );
            }
        }
    }

    impl Drop for EventCapture {
        fn drop(&mut self) {
            crate::event_hooks::clear_event_sender();
            if let Some(sender) = self.previous.take() {
                crate::event_hooks::set_event_sender(sender).unwrap();
            }
        }
    }

    /// Right-most x that [`clamping_proc`] lets its window move to.
    const CLAMP_X: i32 = 150;

    unsafe extern "system" fn clamping_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, WINDOWPOS, WM_WINDOWPOSCHANGING,
        };
        let result = DefWindowProcW(hwnd, message, wparam, lparam);
        if message == WM_WINDOWPOSCHANGING {
            let position = &mut *(lparam.0 as *mut WINDOWPOS);
            position.x = position.x.min(CLAMP_X);
        }
        result
    }

    /// Left edge from which [`shrinking_proc`] shrinks its window.
    const SHRINK_X: i32 = 600;

    /// Shrinks its window on reaching `SHRINK_X`, as an app does on a
    /// lower-DPI monitor.
    unsafe extern "system" fn shrinking_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, SWP_NOMOVE, WM_MOVE};
        let result = DefWindowProcW(hwnd, message, wparam, lparam);
        let x = i32::from(lparam.0 as u32 as u16 as i16);
        if message == WM_MOVE && x >= SHRINK_X {
            let flags = SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = SetWindowPos(hwnd, None, 0, 0, 150, 100, flags);
        }
        result
    }

    /// A hidden 300x200 popup at (100, 100), by default one that clamps its own
    /// horizontal position.
    struct ClampingWindow(HWND);

    impl ClampingWindow {
        fn new() -> Self {
            Self::with_proc(
                windows::core::w!("LeopardWMClampingDragTest"),
                clamping_proc,
            )
        }

        fn shrinking() -> Self {
            Self::with_proc(
                windows::core::w!("LeopardWMShrinkingDragTest"),
                shrinking_proc,
            )
        }

        fn with_proc(
            class: windows::core::PCWSTR,
            proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
        ) -> Self {
            use windows::core::w;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, RegisterClassW, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_POPUP,
            };
            unsafe {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    lpszClassName: class,
                    ..Default::default()
                });
                Self(
                    CreateWindowExW(
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                        class,
                        w!(""),
                        WS_POPUP,
                        100,
                        100,
                        300,
                        200,
                        None,
                        None,
                        None,
                        None,
                    )
                    .unwrap(),
                )
            }
        }

        fn id(&self) -> u64 {
            self.0 .0 as usize as u64
        }

        fn position(&self) -> (i32, i32) {
            crate::placement::observed_async_position(self.0).unwrap()
        }
    }

    impl Drop for ClampingWindow {
        fn drop(&mut self) {
            crate::placement::clear_suspected_oversize(self.id());
            let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyWindow(self.0) };
        }
    }

    thread_local! {
        static RECORDED_MOVES: std::cell::RefCell<Option<Vec<(i32, i32)>>> =
            const { std::cell::RefCell::new(None) };
    }

    unsafe extern "system" fn recording_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, SWP_NOMOVE, WINDOWPOS, WM_WINDOWPOSCHANGING,
        };
        let result = DefWindowProcW(hwnd, message, wparam, lparam);
        if message == WM_WINDOWPOSCHANGING {
            let position = &*(lparam.0 as *const WINDOWPOS);
            if !position.flags.contains(SWP_NOMOVE) {
                RECORDED_MOVES.with(|slot| {
                    if let Some(moves) = slot.borrow_mut().as_mut() {
                        moves.push((position.x, position.y));
                    }
                });
            }
        }
        result
    }

    /// A hidden popup at (100, 100) whose thread pumps no messages until
    /// resumed.
    struct FrozenWindow {
        id: u64,
        release: Option<std::sync::mpsc::Sender<()>>,
        drained: std::sync::mpsc::Receiver<Vec<(i32, i32)>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl FrozenWindow {
        fn new() -> Self {
            Self::spawn(false)
        }

        fn recording() -> Self {
            Self::spawn(true)
        }

        fn spawn(record: bool) -> Self {
            let (ready, created) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let (drain_tx, drained) = std::sync::mpsc::channel();
            let thread = std::thread::spawn(move || {
                let window = if record {
                    let window = ClampingWindow::with_proc(
                        windows::core::w!("LeopardWMRecordingFrozenDragTest"),
                        recording_proc,
                    );
                    RECORDED_MOVES.with(|slot| *slot.borrow_mut() = Some(Vec::new()));
                    window
                } else {
                    ClampingWindow::new()
                };
                ready.send(window.id()).unwrap();
                if released.recv().is_err() {
                    return;
                }
                let mut msg = MSG::default();
                let mut signaled = false;
                while released.try_recv() != Err(std::sync::mpsc::TryRecvError::Disconnected) {
                    while unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        unsafe { DispatchMessageW(&msg) };
                    }
                    if !signaled {
                        let moves = RECORDED_MOVES
                            .with(|slot| slot.borrow_mut().take())
                            .unwrap_or_default();
                        let _ = drain_tx.send(moves);
                        signaled = true;
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            Self {
                id: created.recv().unwrap(),
                release: Some(release),
                drained,
                thread: Some(thread),
            }
        }

        /// Start handling messages, including any already queued.
        fn resume(&self) {
            self.release.as_ref().unwrap().send(()).unwrap();
        }

        fn resume_and_drain(&self, expected: (i32, i32), timeout: Duration) -> Vec<(i32, i32)> {
            let raw = HWND(self.id as usize as *mut _);
            self.resume();
            wait_until(timeout, &format!("position {expected:?}"), || {
                crate::placement::observed_async_position(raw) == Some(expected)
            });
            self.drained
                .recv_timeout(timeout)
                .expect("frozen window did not drain its message queue")
        }
    }

    impl Drop for FrozenWindow {
        fn drop(&mut self) {
            self.release.take();
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    const DRAG_TEST_BOUND: Duration = Duration::from_secs(5);

    fn worker_idle() -> bool {
        !matches!(
            MODIFIER_DRAG_STEP.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        )
    }

    fn wait_until(timeout: Duration, what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if done() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        panic!("timed out waiting for {what} within {timeout:?}");
    }

    /// Drives the real modifier-drag worker with a frozen window. Lock order
    /// matches the other drag tests: OWNER_SWEEP -> PRESS_COUNT -> GLOBAL_SENDER.
    struct RealDragFixture {
        window: FrozenWindow,
        events: EventCapture,
        _lock: std::sync::MutexGuard<'static, ()>,
        _sweep: std::sync::RwLockReadGuard<'static, ()>,
    }

    impl RealDragFixture {
        fn start_with_skipped_move(record: bool) -> (Self, (i32, i32), (i32, i32)) {
            let sweep = crate::placement::tests::OWNER_SWEEP
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let lock = PRESS_COUNT_TEST_LOCK
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            MODIFIER_DRAG_SHUTTING_DOWN.store(false, Ordering::SeqCst);
            assert!(ensure_modifier_drag_worker());
            let events = EventCapture::install();
            let window = if record {
                FrozenWindow::recording()
            } else {
                FrozenWindow::new()
            };
            let fixture = Self {
                window,
                events,
                _lock: lock,
                _sweep: sweep,
            };
            let id = fixture.window.id;
            let raw = HWND(id as usize as *mut _);
            let step = system_drag_threshold().1.max(1) + 10;
            let first = (100, 100 + step);
            let second = (100, first.1 + 20);
            assert!(begin_modifier_drag(
                id,
                identity_of(id).unwrap(),
                POINT { x: 100, y: 100 },
                (100, 100),
                HeldModifiers::default(),
                None,
            ));
            fixture
                .events
                .wait_for("MoveSizeStart", DRAG_TEST_BOUND, |e| match e {
                    crate::WindowEvent::MoveSizeStart(hwnd, _) if hwnd == id => Ok(()),
                    other => Err(other),
                });
            for target in [first, second] {
                update_modifier_drag(POINT {
                    x: target.0,
                    y: target.1,
                });
                wait_until(DRAG_TEST_BOUND, "pending move clear", || {
                    !MODIFIER_DRAG_MOVE_PENDING.load(Ordering::SeqCst)
                });
                wait_until(DRAG_TEST_BOUND, "worker idle", worker_idle);
                assert_eq!(
                    crate::placement::observed_async_position(raw),
                    Some((100, 100))
                );
            }
            (fixture, first, second)
        }

        fn end_at(&self, pt: (i32, i32)) -> Option<crate::ModifierDragDrop> {
            let id = self.window.id;
            assert!(finish_modifier_drag_release(POINT { x: pt.0, y: pt.1 }));
            self.events
                .wait_for("ModifierDragEnd", DRAG_TEST_BOUND, |e| match e {
                    crate::WindowEvent::ModifierDragEnd(hwnd, drop) if hwnd == id => Ok(drop),
                    other => Err(other),
                })
        }
    }

    impl Drop for RealDragFixture {
        fn drop(&mut self) {
            if MODIFIER_DRAG_HWND.load(Ordering::Acquire) != 0 {
                cancel_active_modifier_drag();
                let deadline = Instant::now() + DRAG_TEST_BOUND;
                while Instant::now() < deadline && !worker_idle() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            DRAG_MODIFIER.store(0, Ordering::SeqCst);
            MODIFIER_DRAG_SHUTTING_DOWN.store(false, Ordering::SeqCst);
            MODIFIER_DRAG_HWND.store(0, Ordering::SeqCst);
            MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::SeqCst);
            SWALLOW_MODIFIER_PRIMARY_UP.store(false, Ordering::SeqCst);
        }
    }

    fn queued_owner_target(hwnd: u64) -> Option<(i32, i32)> {
        crate::placement::owner_wait_target(hwnd, &leopardwm_core_layout::Rect::new(0, 0, 0, 0))
            .map(|rect| (rect.x, rect.y))
    }

    fn drag_moves_posted() -> u64 {
        crate::window_ops::snapshot()
            .sites
            .iter()
            .filter(|site| site.site == "user_press::modifier_drag_move")
            .map(|site| site.counters.raw_api_calls)
            .sum()
    }

    fn identity_of(hwnd: u64) -> Option<WindowIdentity> {
        crate::window_identity::capture_window_identity(HWND(hwnd as usize as *mut _))
    }

    /// A worker dragging `hwnd` from (100, 100), gripped at its top-left corner
    /// so that a cursor position is also the wanted window position.
    fn worker_for(hwnd: u64) -> ModifierDragWorker {
        let mut worker = ModifierDragWorker::new();
        worker.identity = identity_of(hwnd);
        worker.start_pos = (100, 100);
        worker
    }

    /// Ask `worker` to follow its drag of `hwnd` to `cursor`.
    fn follow(worker: &mut ModifierDragWorker, hwnd: u64, cursor: (i32, i32)) {
        let generation = MODIFIER_DRAG_GENERATION.load(Ordering::SeqCst);
        worker.active = (hwnd, generation);
        MODIFIER_DRAG_HWND.store(hwnd, Ordering::SeqCst);
        MODIFIER_DRAG_TARGET_CURSOR.store(pack_pos(cursor.0, cursor.1), Ordering::SeqCst);
        worker.handle(ModifierDragCmd::Move(generation));
    }

    fn endpoint_at(cursor: (i32, i32)) -> DragEndpoint {
        DragEndpoint {
            cursor,
            past_threshold: true,
            shift_held: false,
        }
    }

    const NO_IDENTITY: WindowIdentity = WindowIdentity {
        process_id: 0,
        thread_id: 0,
        managed_lifetime_token: None,
    };

    fn begin(hwnd: u64, press: POINT) -> bool {
        begin_modifier_drag(
            hwnd,
            NO_IDENTITY,
            press,
            (100, 100),
            HeldModifiers::default(),
            None,
        )
    }

    #[test]
    fn drag_modifier_matches_only_the_configured_keys_and_sides() {
        let none = HeldModifiers::default();
        let lalt = HeldModifiers { lalt: true, ..none };
        let ralt = HeldModifiers { ralt: true, ..none };
        let altgr = HeldModifiers {
            lctrl: true,
            ..ralt
        };
        let lwin = HeldModifiers { lwin: true, ..none };
        let rwin = HeldModifiers { rwin: true, ..none };
        let lctrl = HeldModifiers {
            lctrl: true,
            ..none
        };
        let rctrl = HeldModifiers {
            rctrl: true,
            ..none
        };
        let lshift = HeldModifiers {
            lshift: true,
            ..none
        };
        let rshift = HeldModifiers {
            rshift: true,
            ..none
        };
        let win_shift = HeldModifiers {
            lshift: true,
            ..lwin
        };
        for (configured, held, expected) in [
            ("Alt", lalt, true),
            ("LAlt", lalt, true),
            ("Alt", ralt, false),
            ("Alt", altgr, false),
            ("RAlt", ralt, true),
            ("RAlt", altgr, true),
            ("RAlt", lalt, false),
            ("Ctrl+Alt", altgr, false),
            ("LCtrl+RAlt", altgr, true),
            (
                "RCtrl+RAlt",
                HeldModifiers {
                    rctrl: true,
                    ..altgr
                },
                true,
            ),
            ("RCtrl+RAlt", altgr, false),
            ("Win", lwin, true),
            ("Win", rwin, true),
            ("Win", win_shift, false),
            ("Win", none, false),
            ("LWin", lwin, true),
            ("LWin", rwin, false),
            ("RWin", rwin, true),
            ("RWin", lwin, false),
            ("LCtrl", lctrl, true),
            ("LCtrl", rctrl, false),
            ("RCtrl", rctrl, true),
            ("RCtrl", lctrl, false),
            ("LShift", lshift, true),
            ("LShift", rshift, false),
            ("RShift", rshift, true),
            ("RShift", lshift, false),
        ] {
            let parsed = crate::parse_drag_modifier_string(configured)
                .flatten()
                .unwrap();
            assert_eq!(
                drag_modifier_held(parsed, held),
                expected,
                "{configured} with {held:?}"
            );
        }
    }

    #[test]
    fn drag_modifier_can_be_switched_off_and_on_even_during_a_drag() {
        let fake = FakeDragWorker::install();
        for (value, expected) in [
            ("Win", Some("Win")),
            ("none", None),
            ("RAlt+LShift", Some("RAlt+LShift")),
            ("banana", None),
            ("", None),
            ("alt", Some("Alt")),
        ] {
            set_drag_modifier(value);
            assert_eq!(
                configured_drag_modifier().map(crate::format_modifiers),
                expected.map(str::to_string),
                "{value:?}"
            );
        }

        let press = POINT { x: 500, y: 500 };
        assert!(begin(99, press));
        set_drag_modifier("none");
        assert!(finish_modifier_drag_release(press));
        assert!(!SWALLOW_MODIFIER_PRIMARY_UP.load(Ordering::SeqCst));
        assert!(!finish_modifier_drag_release(press));
        assert!(matches!(
            fake.commands.try_recv(),
            Ok(ModifierDragCmd::Start { hwnd: 99, .. })
        ));
        assert!(matches!(
            fake.commands.try_recv(),
            Ok(ModifierDragCmd::End { hwnd: 99, .. })
        ));
        set_drag_modifier("Win");
        assert!(configured_drag_modifier().is_some());
    }

    #[test]
    fn drag_threshold_is_exceeded_only_past_it_on_either_axis() {
        for (now, threshold, expected) in [
            ((10, 10), (4, 4), false),
            ((13, 7), (4, 4), false),
            ((14, 6), (4, 4), false),
            ((15, 10), (4, 4), true),
            ((10, 5), (4, 4), true),
            ((11, 9), (0, 0), false),
            ((12, 10), (0, 0), true),
        ] {
            assert_eq!(
                exceeds_drag_threshold((10, 10), now, threshold),
                expected,
                "{now:?} {threshold:?}"
            );
        }
    }

    #[test]
    fn press_within_the_system_drag_threshold_is_a_click() {
        let fake = FakeDragWorker::install();
        let (cx, cy) = system_drag_threshold();
        let (cx, cy) = (cx.max(1), cy.max(1));
        for (move_to, release, dragged_end) in [
            (Some((cx, cy)), (cx, cy), false),
            (Some((-cx, -cy)), (0, 0), false),
            (Some((cx + 1, 0)), (cx + 1, 0), true),
            // Once dragging, coming back within the rectangle still follows.
            (Some((0, cy + 1)), (1, 0), true),
            (Some((0, cy + 1)), (0, 0), true),
            (None, (0, cy + 1), true),
        ] {
            assert!(begin(99, POINT { x: 500, y: 500 }));
            assert!(matches!(
                fake.commands.try_recv(),
                Ok(ModifierDragCmd::Start { .. })
            ));
            if let Some((dx, dy)) = move_to {
                update_modifier_drag(POINT {
                    x: 500 + dx,
                    y: 500 + dy,
                });
                let dragged = dx.abs() > cx || dy.abs() > cy;
                assert_eq!(
                    matches!(fake.commands.try_recv(), Ok(ModifierDragCmd::Move(_))),
                    dragged,
                    "move to {move_to:?}"
                );
            }
            assert!(finish_modifier_drag_release(POINT {
                x: 500 + release.0,
                y: 500 + release.1,
            }));
            let Ok(ModifierDragCmd::End { endpoint, .. }) = fake.commands.try_recv() else {
                panic!("expected the drag to end");
            };
            assert_eq!(
                (endpoint.past_threshold, endpoint.cursor),
                (dragged_end, (500 + release.0, 500 + release.1)),
                "{move_to:?} {release:?}"
            );
        }
    }

    #[test]
    fn drag_end_without_a_worker_still_closes_the_daemon_drag() {
        let _fake = FakeDragWorker::install();
        let events = EventCapture::install();
        for disconnected in [false, true] {
            *MODIFIER_DRAG_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex) =
                disconnected.then(|| std::sync::mpsc::channel().0);
            MODIFIER_DRAG_HWND.store(99, Ordering::SeqCst);
            assert!(finish_modifier_drag_release(POINT { x: 1, y: 2 }));
            assert_eq!(events.drag_end(), (99, None), "{disconnected}");
        }
    }

    #[test]
    fn drag_keeps_following_a_window_that_settles_elsewhere() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let window = ClampingWindow::new();
        let mut worker = worker_for(window.id());

        follow(&mut worker, window.id(), (200, 100));
        assert_eq!(window.position(), (CLAMP_X, 100));
        std::thread::sleep(MODIFIER_DRAG_SETTLE_BOUND + Duration::from_millis(10));
        follow(&mut worker, window.id(), (120, 100));

        assert_eq!(window.position(), (120, 100));
    }

    #[test]
    fn release_applies_the_final_position_once_and_keeps_an_unconfirmed_move() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _lock = PRESS_COUNT_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let _recording = crate::window_ops::isolate_current_thread();
        for (queued, release, landed_x, recorded) in [
            // An earlier move the window clamped must not stand in for the release.
            (Some((200, 100)), (120, 100), 120, None),
            // A release the window clamps times out and stays recorded.
            (None, (200, 100), CLAMP_X, Some((200, 100))),
            // Dragged away and released back where it started.
            (Some((140, 100)), (100, 100), 100, None),
        ] {
            let window = ClampingWindow::new();
            if let Some((x, y)) = queued {
                let identity = identity_of(window.id()).unwrap();
                assert!(apply_modifier_drag_pos(window.id(), identity, x, y));
            }
            let before = drag_moves_posted();
            let mut worker = worker_for(window.id());
            worker.moved_from_start = queued.is_some();
            worker.queued = queued;

            let drop = worker
                .complete(window.id(), endpoint_at(release))
                .expect("a moved window is dropped");

            assert_eq!(drop.rect.x, landed_x, "{release:?}");
            assert_eq!(window.position(), (landed_x, 100), "{release:?}");
            assert_eq!(drag_moves_posted() - before, 1, "{release:?}");
            assert_eq!(queued_owner_target(window.id()), recorded, "{release:?}");
        }
    }

    #[test]
    fn a_clamped_drag_move_does_not_mark_the_owner_as_ignoring_moves() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _lock = PRESS_COUNT_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let window = ClampingWindow::new();
        let mut worker = worker_for(window.id());
        assert!(worker
            .complete(window.id(), endpoint_at((200, 100)))
            .is_some());
        assert_eq!(queued_owner_target(window.id()), Some((200, 100)));

        // Stay strictly below ASYNC_POSITION_PENDING_LIMIT (10 s) so the owner probe clears it.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while crate::placement::pending_async_position(window.id())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(25));
        }

        assert!(!crate::placement::pending_async_position(window.id()));
        assert!(!crate::placement::is_marked_placement_owner(window.id()));
    }

    #[test]
    fn window_origin_keeps_the_cursor_inside_the_window() {
        for (offset, size, expected) in [
            ((-20, -10), (300, 200), (980, 490)),
            ((-250, -150), (150, 100), (851, 401)),
            ((-299, -199), (300, 200), (701, 301)),
            ((5, 5), (300, 200), (1000, 500)),
            ((-20, -10), (0, 0), (1000, 500)),
        ] {
            assert_eq!(
                drag_window_origin((1000, 500), offset, size),
                expected,
                "{offset:?} {size:?}"
            );
        }
    }

    #[test]
    fn a_window_that_shrinks_mid_drag_stays_under_the_cursor() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let cursor = (850, 250);
        // Shrunk by a move during the drag, or only by the release itself.
        for moves_first in [true, false] {
            let window = ClampingWindow::shrinking();
            let mut worker = worker_for(window.id());
            worker.offset = (-250, -150);
            if moves_first {
                follow(&mut worker, window.id(), cursor);
                assert_eq!(window.position(), (600, 100));
            }

            let drop = worker
                .complete(window.id(), endpoint_at(cursor))
                .expect("a moved window is dropped");

            let mut rect = RECT::default();
            unsafe { GetWindowRect(window.0, &mut rect) }.unwrap();
            assert_eq!(
                (rect.left, rect.top, rect.right, rect.bottom),
                (701, 151, 851, 251),
                "moves_first={moves_first}"
            );
            assert_eq!((drop.rect.x, drop.rect.y), (701, 151));
        }
    }

    #[test]
    fn a_reused_window_handle_is_neither_moved_nor_confirmed() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let events = EventCapture::install();
        let _recording = crate::window_ops::isolate_current_thread();
        let window = ClampingWindow::new();
        let stale = identity_of(window.id()).map(|identity| WindowIdentity {
            thread_id: identity.thread_id + 1,
            ..identity
        });

        MODIFIER_DRAG_HWND.store(window.id(), Ordering::SeqCst);
        let generation = MODIFIER_DRAG_GENERATION.load(Ordering::SeqCst);
        let mut worker = ModifierDragWorker::new();
        worker.handle(ModifierDragCmd::Start {
            hwnd: window.id(),
            identity: stale.unwrap(),
            held: HeldModifiers::default(),
            generation,
            start_pos: (100, 100),
            press: (100, 100),
            capture: None,
        });
        assert_eq!(events.drag_end(), (window.id(), None));
        assert!(!is_any_modifier_drag_active());

        follow(&mut worker, window.id(), (120, 100));
        assert_eq!(events.drag_end(), (window.id(), None));
        assert!(!is_any_modifier_drag_active());

        worker.queued = Some((140, 100));
        worker.handle(ModifierDragCmd::End {
            hwnd: window.id(),
            endpoint: endpoint_at((130, 100)),
        });
        assert_eq!(events.drag_end(), (window.id(), None));
        assert_eq!(drag_moves_posted(), 0);
        assert_eq!(queued_owner_target(window.id()), None);
    }

    #[test]
    fn a_drag_move_refuses_a_window_of_another_identity() {
        let _fake = FakeDragWorker::install();
        let window = ClampingWindow::new();
        let identity = identity_of(window.id()).unwrap();
        let other = WindowIdentity {
            thread_id: identity.thread_id + 1,
            ..identity
        };

        assert!(!apply_modifier_drag_pos(window.id(), other, 120, 100));
        assert_eq!(window.position(), (100, 100));
        assert!(apply_modifier_drag_pos(window.id(), identity, 120, 100));
        assert_eq!(window.position(), (120, 100));
    }

    #[test]
    fn shutdown_stop_returns_on_a_thread_already_handling_a_command() {
        let _fake = FakeDragWorker::install();
        let (done, stopped) = std::sync::mpsc::channel();
        // As in a panic hook running on a drag worker that panicked mid-command.
        std::thread::spawn(move || {
            let _step = MODIFIER_DRAG_STEP
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            stop_modifier_drag();
            done.send(()).unwrap();
        });
        stopped
            .recv_timeout(MODIFIER_DRAG_STOP_WAIT + Duration::from_secs(2))
            .expect("the stop waited on its own thread's command");
    }

    #[test]
    fn no_move_is_issued_once_shutdown_has_stopped_the_drag() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let events = EventCapture::install();
        let _recording = crate::window_ops::isolate_current_thread();
        // A hung owner, then a slow one that applies its queued move late.
        for resumes in [false, true] {
            MODIFIER_DRAG_SHUTTING_DOWN.store(false, Ordering::SeqCst);
            let window = FrozenWindow::new();
            let mut worker = worker_for(window.id);
            let before = drag_moves_posted();
            follow(&mut worker, window.id, (120, 100));

            stop_modifier_drag();
            assert!(!is_any_modifier_drag_active());
            assert!(!begin(window.id, POINT { x: 500, y: 500 }));
            assert!(!SWALLOW_MODIFIER_PRIMARY_UP.load(Ordering::SeqCst));

            let raw = HWND(window.id as usize as *mut _);
            let position = || crate::placement::observed_async_position(raw).unwrap();
            if resumes {
                window.resume();
                let deadline = Instant::now() + Duration::from_secs(5);
                while position() != (120, 100) {
                    assert!(Instant::now() < deadline, "the queued move never landed");
                    std::thread::sleep(Duration::from_millis(2));
                }
                // Stand in for shutdown recovery placing the window.
                let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                unsafe { SetWindowPos(raw, None, 40, 40, 0, 0, flags) }.unwrap();
            }
            std::thread::sleep(MODIFIER_DRAG_SETTLE_BOUND + Duration::from_millis(10));
            follow(&mut worker, window.id, (130, 100));
            worker.handle(ModifierDragCmd::End {
                hwnd: window.id,
                endpoint: endpoint_at((140, 100)),
            });

            assert_eq!(drag_moves_posted() - before, 1, "resumes={resumes}");
            assert_eq!(
                position(),
                if resumes { (40, 40) } else { (100, 100) },
                "resumes={resumes}"
            );
            while let Ok(event) = events.events.try_recv() {
                if matches!(event, crate::WindowEvent::ModifierDragEnd(_, _)) {
                    assert_eq!(
                        format!("{event:?}"),
                        format!("{:?}", crate::WindowEvent::ModifierDragEnd(window.id, None))
                    );
                }
            }
            crate::placement::clear_suspected_oversize(window.id);
        }
    }

    #[test]
    fn shutdown_stop_waits_for_the_release_being_handled() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let events = EventCapture::install();
        let window = FrozenWindow::new();
        let hwnd = window.id;
        let mut worker = worker_for(hwnd);
        follow(&mut worker, hwnd, (120, 100));
        let release = std::thread::spawn(move || {
            worker.handle(ModifierDragCmd::End {
                hwnd,
                endpoint: endpoint_at((140, 100)),
            });
        });
        while !release.is_finished() && MODIFIER_DRAG_STEP.try_lock().is_ok() {
            std::thread::yield_now();
        }

        stop_modifier_drag();

        assert_eq!(events.drag_end(), (hwnd, None));
        release.join().unwrap();
        window.resume();
        let raw = HWND(hwnd as usize as *mut _);
        let deadline = Instant::now() + Duration::from_secs(5);
        while crate::placement::observed_async_position(raw) != Some((120, 100)) {
            assert!(Instant::now() < deadline, "the queued move never landed");
            std::thread::sleep(Duration::from_millis(2));
        }
        crate::placement::clear_suspected_oversize(hwnd);
    }

    #[test]
    fn session_return_and_resume_cancel_a_drag_whose_release_was_missed() {
        use windows::Win32::UI::WindowsAndMessaging::{
            PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, WM_POWERBROADCAST, WM_WTSSESSION_CHANGE,
            WTS_CONSOLE_CONNECT, WTS_REMOTE_CONNECT, WTS_SESSION_UNLOCK,
        };
        let _hook_guard = crate::keyboard_hook::HOOK_STATE_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let fake = FakeDragWorker::install();
        for (message, kind) in [
            (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK),
            (WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT),
            (WM_WTSSESSION_CHANGE, WTS_REMOTE_CONNECT),
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
        ] {
            assert!(begin(99, POINT { x: 500, y: 500 }));
            update_modifier_drag(POINT { x: 900, y: 500 });

            crate::hotkeys::sysevent_window_proc_inner(
                HWND::default(),
                message,
                WPARAM(kind as usize),
                LPARAM(0),
            );

            assert!(!is_any_modifier_drag_active(), "{message} {kind}");
            assert!(!finish_modifier_drag_release(POINT { x: 900, y: 500 }));
            let end = fake
                .commands
                .try_iter()
                .find_map(|command| match command {
                    ModifierDragCmd::End { hwnd, endpoint } => Some((hwnd, endpoint)),
                    _ => None,
                })
                .expect("the drag is ended");
            assert_eq!((end.0, end.1.past_threshold), (99, false));
        }
    }

    #[test]
    fn frozen_window_gets_one_move_and_release_does_not_wait_for_it() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let events = EventCapture::install();
        let _recording = crate::window_ops::isolate_current_thread();
        let window = FrozenWindow::new();
        let mut worker = worker_for(window.id);

        follow(&mut worker, window.id, (120, 100));
        std::thread::sleep(MODIFIER_DRAG_SETTLE_BOUND + Duration::from_millis(10));
        follow(&mut worker, window.id, (130, 100));
        assert_eq!(drag_moves_posted(), 1);

        let started = Instant::now();
        worker.handle(ModifierDragCmd::End {
            hwnd: window.id,
            endpoint: endpoint_at((140, 100)),
        });
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(events.drag_end(), (window.id, None));
        assert_eq!(queued_owner_target(window.id), Some((120, 100)));
        crate::placement::clear_suspected_oversize(window.id);
    }

    #[test]
    fn skipped_modifier_drag_move_catches_up_after_slow_owner_resumes() {
        let (fixture, _first, second) = RealDragFixture::start_with_skipped_move(false);
        let raw = HWND(fixture.window.id as usize as *mut _);

        fixture.window.resume();
        wait_until(
            DRAG_TEST_BOUND,
            "skipped modifier-drag move to catch up autonomously before End",
            || crate::placement::observed_async_position(raw) == Some(second),
        );

        let drop = fixture
            .end_at(second)
            .expect("caught-up drag should drop at the pointer");
        assert_eq!((drop.rect.x, drop.rect.y), second);
        assert_eq!(queued_owner_target(fixture.window.id), None);
    }

    #[test]
    fn frozen_modifier_drag_owner_does_not_pile_up_moves_and_allows_end_without_thaw() {
        let (fixture, first, second) = RealDragFixture::start_with_skipped_move(true);
        let raw = HWND(fixture.window.id as usize as *mut _);

        std::thread::sleep(MODIFIER_DRAG_SETTLE_BOUND + Duration::from_millis(100));
        assert_eq!(
            crate::placement::observed_async_position(raw),
            Some((100, 100))
        );

        assert_eq!(fixture.end_at((second.0, second.1 + 20)), None);
        assert_eq!(queued_owner_target(fixture.window.id), Some(first));
        assert_eq!(
            fixture.window.resume_and_drain(first, DRAG_TEST_BOUND),
            vec![first]
        );
    }

    #[test]
    fn skipped_move_schedules_spaced_retry_and_timeout_keeps_pending_flag() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let _recording = crate::window_ops::isolate_current_thread();
        let window = FrozenWindow::new();
        let mut worker = worker_for(window.id);

        follow(&mut worker, window.id, (120, 100));
        assert_eq!(worker.retry_at, None);
        assert_eq!(drag_moves_posted(), 1);

        let before_skip = Instant::now();
        follow(&mut worker, window.id, (130, 100));
        let first_retry = worker.retry_at.expect("skipped move should schedule retry");
        assert!(first_retry >= before_skip + MODIFIER_DRAG_RETRY_INTERVAL);
        assert_eq!(drag_moves_posted(), 1);

        // A timeout racing with a newly queued real Move preserves the pending
        // flag, posts no extra move, and reschedules another spaced retry.
        MODIFIER_DRAG_TARGET_CURSOR.store(pack_pos(140, 100), Ordering::SeqCst);
        MODIFIER_DRAG_MOVE_PENDING.store(true, Ordering::SeqCst);
        let before_retry = Instant::now();
        worker.retry_deferred_move();
        assert!(MODIFIER_DRAG_MOVE_PENDING.load(Ordering::SeqCst));
        let next_retry = worker
            .retry_at
            .expect("still-frozen retry should reschedule");
        assert!(next_retry >= before_retry + MODIFIER_DRAG_RETRY_INTERVAL);
        assert_eq!(drag_moves_posted(), 1);
        MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::SeqCst);

        // Repeating the same queued target clears retries without extra moves.
        follow(&mut worker, window.id, (120, 100));
        assert_eq!(worker.retry_at, None);
        assert_eq!(drag_moves_posted(), 1);
    }

    #[test]
    fn move_landing_during_owner_probe_still_follows_pointer_back_to_start() {
        thread_local! {
            static MOVE_ON_PROBE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        unsafe extern "system" fn move_on_null_probe_proc(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            use windows::Win32::UI::WindowsAndMessaging::{DefWindowProcW, WM_NULL};
            if message == WM_NULL && MOVE_ON_PROBE.replace(false) {
                let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
                let _ = SetWindowPos(hwnd, None, 120, 100, 0, 0, flags);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }

        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _fake = FakeDragWorker::install();
        let _recording = crate::window_ops::isolate_current_thread();
        let window = ClampingWindow::with_proc(
            windows::core::w!("LeopardWMMoveOnProbeDragTest"),
            move_on_null_probe_proc,
        );
        let mut worker = worker_for(window.id());
        // Earlier move lands during the WM_NULL probe while the pointer has
        // returned to the pre-probe starting position.
        worker.queued = Some((120, 100));
        worker.last_move_at = Instant::now() - MODIFIER_DRAG_SETTLE_BOUND;
        MOVE_ON_PROBE.set(true);

        follow(&mut worker, window.id(), (100, 100));

        assert!(!MOVE_ON_PROBE.get(), "expected WM_NULL probe to run");
        assert!(worker.moved_from_start);
        assert_eq!(drag_moves_posted(), 1);
        assert_eq!(window.position(), (100, 100));
    }

    #[test]
    fn modifier_drag_swallowed_release_survives_early_abort() {
        let _guard = PRESS_COUNT_TEST_LOCK.lock().unwrap();
        // Simulate a press swallowed by modifier-drag whose worker then aborted
        // (clearing MODIFIER_DRAG_HWND) before the user released the button.
        MODIFIER_DRAG_HWND.store(0, Ordering::SeqCst);
        SWALLOW_MODIFIER_PRIMARY_UP.store(true, Ordering::SeqCst);
        assert!(finish_modifier_drag_release(POINT { x: 10, y: 20 }));
        // Subsequent releases are not swallowed once consumed.
        assert!(!finish_modifier_drag_release(POINT { x: 10, y: 20 }));
    }

    #[test]
    fn stale_modifier_drag_is_retired_before_next_press() {
        let _guard = PRESS_COUNT_TEST_LOCK.lock().unwrap();
        // Missed release: the drag hwnd and swallow flag outlive the button.
        MODIFIER_DRAG_HWND.store(99, Ordering::SeqCst);
        SWALLOW_MODIFIER_PRIMARY_UP.store(true, Ordering::SeqCst);
        MODIFIER_DRAG_TARGET_CURSOR.store(pack_pos(110, 220), Ordering::Relaxed);
        MODIFIER_DRAG_PAST_THRESHOLD.store(true, Ordering::Relaxed);
        MODIFIER_DRAG_SHIFT.store(true, Ordering::Relaxed);
        let (tx, rx) = std::sync::mpsc::channel();
        let original = MODIFIER_DRAG_SENDER.lock().unwrap().replace(tx);
        // The next press is at (5, 6), with no intervening move.
        retire_stale_modifier_drag_before_press();
        *MODIFIER_DRAG_SENDER.lock().unwrap() = original;
        let ModifierDragCmd::End { hwnd, endpoint } = rx.try_recv().unwrap() else {
            panic!("expected the old drag endpoint");
        };
        assert_eq!(hwnd, 99);
        assert_eq!(
            endpoint,
            DragEndpoint {
                cursor: (110, 220),
                past_threshold: true,
                shift_held: true,
            }
        );
        assert_eq!(MODIFIER_DRAG_HWND.load(Ordering::SeqCst), 0);
        assert!(!SWALLOW_MODIFIER_PRIMARY_UP.load(Ordering::SeqCst));
        // A following release is no longer swallowed by the stale drag.
        assert!(!finish_modifier_drag_release(POINT { x: 5, y: 6 }));
    }

    #[test]
    fn modifier_drag_landing_wait_is_false_for_missing_window() {
        // Waiting on a window that does not exist must bail, not poll to the deadline.
        let started = std::time::Instant::now();
        assert_eq!(
            worker_for(0).wait_for_landing(
                0,
                (10, 20),
                started + std::time::Duration::from_millis(250)
            ),
            LandingState::Abandoned
        );
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "missing window should return immediately"
        );
    }

    #[test]
    fn modifier_drag_click_without_move_returns_none() {
        let endpoint = DragEndpoint {
            cursor: (120, 230),
            past_threshold: false,
            shift_held: false,
        };
        assert!(worker_for(0).complete(0, endpoint).is_none());
    }

    #[test]
    fn modifier_drag_position_tolerance_allows_two_pixels() {
        assert!(positions_within_tolerance((100, 200), (102, 198)));
        assert!(positions_within_tolerance((100, 200), (98, 202)));
        assert!(!positions_within_tolerance((100, 200), (103, 200)));
        assert!(!positions_within_tolerance((100, 200), (100, 197)));
    }

    #[test]
    fn drag_float_mouse_decisions_respect_buttons_and_hook_boundaries() {
        use DragFloatDecision::*;
        for (ncode, message, injected, swapped, armed, swallow, held, expected) in [
            (
                0,
                WM_RBUTTONDOWN,
                false,
                false,
                42,
                false,
                true,
                Request(42),
            ),
            (
                0,
                WM_RBUTTONDOWN,
                false,
                false,
                42,
                true,
                false,
                ClearSwallow,
            ),
            (0, WM_RBUTTONUP, false, false, 42, true, true, SwallowUp),
            (0, WM_RBUTTONUP, false, false, 42, false, true, Pass),
            (0, WM_RBUTTONDOWN, false, false, 0, true, true, ClearSwallow),
            (
                0,
                WM_LBUTTONDOWN,
                false,
                false,
                0,
                false,
                false,
                PrimaryDown,
            ),
            (0, WM_LBUTTONUP, false, false, 42, false, true, PrimaryUp),
            (0, WM_LBUTTONDOWN, false, true, 42, false, true, Request(42)),
            (
                0,
                WM_LBUTTONDOWN,
                false,
                true,
                42,
                true,
                false,
                ClearSwallow,
            ),
            (0, WM_LBUTTONUP, false, true, 42, true, true, SwallowUp),
            (0, WM_RBUTTONDOWN, false, true, 0, false, false, PrimaryDown),
            (0, WM_RBUTTONUP, false, true, 42, false, true, PrimaryUp),
            (0, WM_RBUTTONDOWN, true, false, 42, false, true, Pass),
            (-1, WM_RBUTTONDOWN, false, false, 42, false, true, Pass),
        ] {
            assert_eq!(
                drag_float_decision(ncode, message, injected, swapped, armed, swallow, held),
                expected
            );
        }
    }

    #[test]
    fn late_arming_after_primary_release_does_not_request_or_swallow() {
        let _guard = PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let events = EventCapture::install();
        disarm_drag_float();
        PRIMARY_BUTTON_HELD.store(false, Ordering::SeqCst);
        SWALLOW_SECONDARY_UP.store(false, Ordering::SeqCst);
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONDOWN, false, false));
        let original_generation = PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst);
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONUP, false, false));
        arm_drag_float(42, original_generation);
        assert_eq!(DRAG_FLOAT_ARMED.load(Ordering::SeqCst), 0);
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONDOWN, false, false));
        arm_drag_float(42, original_generation);
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        events.assert_no_drag_drop_toggled();
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        let current_generation = PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst);
        arm_drag_float(42, current_generation);
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONDOWN, false, false));
        assert_eq!(DRAG_FLOAT_ARMED.load(Ordering::SeqCst), 0);
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        events.assert_no_drag_drop_toggled();
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        arm_drag_float(42, PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst));
        assert!(handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        assert_eq!(events.drag_drop_toggled(), 42);
        assert!(handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        assert!(handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        assert_eq!(events.drag_drop_toggled(), 42);
        assert!(handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONUP, false, false));
        disarm_drag_float();
    }

    #[test]
    fn same_hwnd_drag_start_keeps_its_own_press() {
        use crate::WindowEvent;
        use windows::core::w;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let _guard = PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let events = EventCapture::install();
        let window = OwnedWindow(unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!(""),
                WS_POPUP,
                100,
                100,
                300,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        });
        let hwnd = window.0 .0 as usize as u64;
        disarm_drag_float();
        PRIMARY_BUTTON_HELD.store(false, Ordering::SeqCst);
        SWALLOW_SECONDARY_UP.store(false, Ordering::SeqCst);
        assert!(capture_move_size_start(hwnd).is_none());
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONDOWN, false, false));
        let event_a = WindowEvent::MoveSizeStart(hwnd, capture_move_size_start(hwnd));
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONUP, false, false));
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONDOWN, false, false));
        let event_b = WindowEvent::MoveSizeStart(hwnd, capture_move_size_start(hwnd));
        let WindowEvent::MoveSizeStart(_, Some(capture_a)) = event_a else {
            panic!("missing first drag capture");
        };
        let WindowEvent::MoveSizeStart(_, Some(capture_b)) = event_b else {
            panic!("missing second drag capture");
        };
        assert_ne!(capture_a.generation, capture_b.generation);
        arm_drag_float(hwnd, capture_a.generation);
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        events.assert_no_drag_drop_toggled();
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        arm_drag_float(hwnd, capture_b.generation);
        assert!(handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        assert_eq!(events.drag_drop_toggled(), hwnd);
        assert!(handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONUP, false, false));
    }

    #[test]
    fn press_count_requires_both_observers_and_invalidates_observation_gaps() {
        let _guard = PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let mut keyboard_generation = next_observer_generation();
        let mut mouse_generation = next_observer_generation();
        assert_eq!(user_press_count(), None);
        for (keyboard, installed, available) in [
            (true, true, false),
            (false, true, true),
            (true, false, false),
            (true, true, true),
            (false, false, false),
            (false, true, true),
            (true, false, false),
            (false, false, false),
        ] {
            let before = USER_PRESS_COUNT.load(Ordering::SeqCst);
            if keyboard {
                if installed {
                    keyboard_generation = next_observer_generation();
                }
                set_keyboard_observer_installed(keyboard_generation, installed);
            } else {
                if installed {
                    mouse_generation = next_observer_generation();
                }
                set_mouse_observer_installed(mouse_generation, installed);
            }
            let after = USER_PRESS_COUNT.load(Ordering::SeqCst);
            assert_eq!(after, before + 1);
            assert_eq!(user_press_count(), available.then_some(after));
        }
    }

    #[test]
    fn stale_observer_clear_preserves_replacement_availability() {
        let _guard = PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let setters: [fn(u64, bool); 2] = [
            set_keyboard_observer_installed,
            set_mouse_observer_installed,
        ];
        for (index, set_observer) in setters.into_iter().enumerate() {
            let set_other = setters[1 - index];
            let other_generation = next_observer_generation();
            let old_generation = next_observer_generation();
            let current_generation = next_observer_generation();
            set_other(other_generation, true);
            set_observer(old_generation, true);
            set_observer(old_generation, false);
            set_observer(current_generation, true);
            let count = user_press_count().unwrap();
            set_observer(old_generation, false);
            assert_eq!(user_press_count(), Some(count));
            set_observer(current_generation, false);
            assert_eq!(user_press_count(), None);
            assert_eq!(USER_PRESS_COUNT.load(Ordering::SeqCst), count + 1);
            set_other(other_generation, false);
        }
    }

    #[test]
    fn mouse_hook_counts_button_downs_but_not_motion_wheel_or_release() {
        let _guard = PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let keyboard_generation = next_observer_generation();
        let mouse_generation = next_observer_generation();
        set_keyboard_observer_installed(keyboard_generation, true);
        set_mouse_observer_installed(mouse_generation, true);
        let mut expected = user_press_count().unwrap();
        for (ncode, message, flags, extra_info, counts) in [
            (0, WM_MOUSEMOVE, 0, 0, false),
            (0, WM_MOUSEWHEEL, 0, 0, false),
            (0, WM_MOUSEHWHEEL, 0, 0, false),
            (0, WM_LBUTTONUP, 0, 0, false),
            (-1, WM_LBUTTONDOWN, 0, 0, false),
            (0, WM_LBUTTONDOWN, 0, 0, true),
            (0, WM_RBUTTONDOWN, 0, 0, true),
            (0, WM_MBUTTONDOWN, 0, 0, true),
            (0, WM_XBUTTONDOWN, 0, 0, true),
            (
                0,
                WM_LBUTTONDOWN,
                LLMHF_INJECTED,
                SELF_INJECTED_INPUT_TAG,
                false,
            ),
            (0, WM_LBUTTONDOWN, LLMHF_INJECTED, 0, true),
            (0, WM_LBUTTONDOWN, LLMHF_INJECTED, 123, true),
        ] {
            let mouse = MSLLHOOKSTRUCT {
                flags,
                dwExtraInfo: extra_info,
                ..Default::default()
            };
            unsafe {
                mouse_press_hook_proc(
                    ncode,
                    WPARAM(message as usize),
                    LPARAM(&mouse as *const _ as isize),
                )
            };
            expected += u64::from(counts);
            assert_eq!(
                user_press_count(),
                Some(expected),
                "message={message}, ncode={ncode}, flags={flags}, extra_info={extra_info}"
            );
        }
        set_keyboard_observer_installed(keyboard_generation, false);
        set_mouse_observer_installed(mouse_generation, false);
    }

    #[test]
    fn strip_overview_blocks_modifier_drag_start_and_cancels_active_drag() {
        let _sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let fake = FakeDragWorker::install();
        let events = EventCapture::install();
        let _recording = crate::window_ops::isolate_current_thread();
        let window = ClampingWindow::new();
        let identity = identity_of(window.id()).unwrap();
        struct ResetOpen;
        impl Drop for ResetOpen {
            fn drop(&mut self) {
                crate::overview_strip::set_open_for_test(false);
            }
        }
        let _reset = ResetOpen;
        set_drag_modifier("Win");
        assert!(begin_modifier_drag(
            window.id(),
            identity,
            POINT { x: 10, y: 20 },
            (0, 0),
            HeldModifiers::default(),
            None,
        ));
        let Ok(ModifierDragCmd::Start { hwnd, .. }) = fake.commands.try_recv() else {
            panic!("expected Start");
        };
        assert_eq!(hwnd, window.id());
        assert!(is_any_modifier_drag_active());

        cancel_active_modifier_drag();
        assert!(!is_any_modifier_drag_active());
        assert!(!modifier_drag_stopped());
        assert!(matches!(
            fake.commands.try_recv(),
            Ok(ModifierDragCmd::End {
                hwnd,
                endpoint: DragEndpoint {
                    past_threshold: false,
                    ..
                },
            }) if hwnd == window.id()
        ));

        crate::overview_strip::set_open_for_test(true);
        assert!(!try_start_modifier_drag(POINT { x: 10, y: 20 }));
        assert!(!begin_modifier_drag(
            window.id(),
            identity,
            POINT { x: 10, y: 20 },
            (0, 0),
            HeldModifiers::default(),
            None,
        ));

        // Simulate a Start already queued for a live owned window before the strip opened.
        let generation = MODIFIER_DRAG_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
        MODIFIER_DRAG_HWND.store(window.id(), Ordering::Release);
        let mut worker = ModifierDragWorker::new();
        worker.handle(ModifierDragCmd::Start {
            hwnd: window.id(),
            identity,
            held: HeldModifiers::default(),
            generation,
            start_pos: (0, 0),
            press: (10, 20),
            capture: None,
        });
        assert!(!is_any_modifier_drag_active());
        assert_eq!(events.drag_end(), (window.id(), None));

        // After the strip closes, modifier drags work again.
        crate::overview_strip::set_open_for_test(false);
        assert!(begin_modifier_drag(
            window.id(),
            identity,
            POINT { x: 10, y: 20 },
            (0, 0),
            HeldModifiers::default(),
            None,
        ));
        assert!(is_any_modifier_drag_active());
    }
}
