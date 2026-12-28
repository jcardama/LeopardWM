use crate::{recover_poisoned_mutex, HeldModifiers, Modifiers, Win32Error, WM_QUIT_LLHOOK_THREAD};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetAncestor, GetMessageW, GetSystemMetrics, GetWindowRect,
    GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PeekMessageW, PostThreadMessageW, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx,
    WindowFromPoint, GA_ROOT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SM_CXDRAG, SM_CYDRAG,
    SM_SWAPBUTTON, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WH_MOUSE_LL,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_XBUTTONDOWN,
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
static MODIFIER_DRAG_OFFSET_X: AtomicI32 = AtomicI32::new(0);
static MODIFIER_DRAG_OFFSET_Y: AtomicI32 = AtomicI32::new(0);
/// Packed `(x as u32) | ((y as u32) << 32)` so coalesced moves never tear.
static MODIFIER_DRAG_TARGET_POS: AtomicU64 = AtomicU64::new(0);
/// Cursor position of the swallowed press, packed like the target position.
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
        held: HeldModifiers,
        generation: u64,
        start_pos: (i32, i32),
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
    /// Window disappeared or never moved from its starting position.
    UnmovedOrGone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DragEndpoint {
    position: (i32, i32),
    cursor: (i32, i32),
    shift_held: bool,
}

fn apply_modifier_drag_pos(hwnd: u64, x: i32, y: i32) -> bool {
    let raw = HWND(hwnd as usize as *mut std::ffi::c_void);
    // SWP_ASYNCWINDOWPOS posts the move without waiting on the target's UI
    // thread, so a slow or hung target cannot block drag teardown or future drags.
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS;
    unsafe {
        if !IsWindow(Some(raw)).as_bool() || IsHungAppWindow(raw).as_bool() {
            return false;
        }
        crate::window_ops::record_set_window_pos("user_press::modifier_drag_move", raw, flags);
        SetWindowPos(raw, None, x, y, 0, 0, flags).is_ok()
    }
}

fn wait_for_modifier_drag_landing(
    hwnd: u64,
    position: (i32, i32),
    start_pos: (i32, i32),
    moved_from_start: &mut bool,
    deadline: Instant,
) -> LandingState {
    let raw = HWND(hwnd as usize as *mut _);
    loop {
        match crate::placement::observed_async_position(raw) {
            Some(actual) => {
                if actual != start_pos {
                    *moved_from_start = true;
                }
                if (*moved_from_start || position == start_pos)
                    && positions_within_tolerance(actual, position)
                {
                    return LandingState::Matched;
                }
                if Instant::now() >= deadline {
                    return if *moved_from_start {
                        LandingState::SettledElsewhere
                    } else {
                        LandingState::UnmovedOrGone
                    };
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            None => return LandingState::UnmovedOrGone,
        }
    }
}

fn complete_modifier_drag(
    hwnd: u64,
    start_pos: (i32, i32),
    mut moved_from_start: bool,
    mut queued: Option<(i32, i32)>,
    endpoint: DragEndpoint,
) -> Option<crate::ModifierDragDrop> {
    // Modifier+click without moving the window must not be treated as a drop;
    // returning None sends ModifierDragEnd(hwnd, None) which restores the layout
    // intact (preserving custom stack heights and tab order).
    if endpoint.position == start_pos {
        if let Some((x, y)) = queued {
            crate::placement::record_queued_owner_position(hwnd, x, y, None);
        }
        return None;
    }
    let deadline = Instant::now() + Duration::from_millis(250);
    // Drain the previous move first. A window already at the release point
    // can otherwise appear confirmed while another move is still queued.
    let landed = (|| {
        if let Some(position) = queued {
            // A timeout leaves the move recorded as outstanding. Stop early
            // enough to still apply and confirm the release point.
            match wait_for_modifier_drag_landing(
                hwnd,
                position,
                start_pos,
                &mut moved_from_start,
                deadline - MODIFIER_DRAG_SETTLE_BOUND,
            ) {
                LandingState::Matched => queued = None,
                LandingState::SettledElsewhere => {}
                LandingState::UnmovedOrGone => return None,
            }
        }
        let raw = HWND(hwnd as usize as *mut _);
        let actual = crate::placement::observed_async_position(raw)?;
        if actual != start_pos {
            moved_from_start = true;
        }
        if !moved_from_start || !positions_within_tolerance(actual, endpoint.position) {
            let (x, y) = endpoint.position;
            if !apply_modifier_drag_pos(hwnd, x, y) {
                return None;
            }
            queued = Some(endpoint.position);
            match wait_for_modifier_drag_landing(
                hwnd,
                endpoint.position,
                start_pos,
                &mut moved_from_start,
                deadline,
            ) {
                LandingState::Matched => queued = None,
                LandingState::SettledElsewhere => {}
                LandingState::UnmovedOrGone => return None,
            }
        }
        Some(crate::ModifierDragDrop {
            rect: crate::get_window_visible_rect(hwnd)?,
            cursor: endpoint.cursor,
            shift_held: endpoint.shift_held,
        })
    })();
    if let Some((x, y)) = queued {
        // Keep the daemon's drop or cancel placement ordered behind the
        // outstanding native drag move.
        crate::placement::record_queued_owner_position(hwnd, x, y, None);
    }
    landed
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
    start_pos: (i32, i32),
    moved_from_start: bool,
    last_move_at: Instant,
}

impl ModifierDragWorker {
    fn new() -> Self {
        Self {
            queued: None,
            active: (0, 0),
            start_pos: (0, 0),
            moved_from_start: false,
            last_move_at: Instant::now(),
        }
    }

    fn handle(&mut self, cmd: ModifierDragCmd) {
        match cmd {
            ModifierDragCmd::Start {
                hwnd,
                held,
                generation,
                start_pos,
                capture,
            } => {
                self.active = (hwnd, generation);
                self.start_pos = start_pos;
                self.moved_from_start = false;
                self.queued = None;
                crate::keyboard_hook::mask_modifier_key(held);
                let _ = crate::focus::set_foreground_window(hwnd);
                if let Some(sender) = crate::event_hooks::clone_event_sender() {
                    let _ = sender.send(crate::event_hooks::WindowEvent::MoveSizeStart(
                        hwnd, capture,
                    ));
                }
            }
            ModifierDragCmd::Move(generation) => self.follow_cursor(generation),
            ModifierDragCmd::End { hwnd, endpoint } => {
                publish_modifier_drag_end(
                    hwnd,
                    complete_modifier_drag(
                        hwnd,
                        self.start_pos,
                        self.moved_from_start,
                        self.queued.take(),
                        endpoint,
                    ),
                );
            }
        }
    }

    fn follow_cursor(&mut self, generation: u64) {
        let min_interval = Duration::from_millis(6);
        let elapsed = self.last_move_at.elapsed();
        if elapsed < min_interval {
            std::thread::sleep(min_interval - elapsed);
        }
        if MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) != generation {
            return;
        }
        MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::SeqCst);
        let hwnd = MODIFIER_DRAG_HWND.load(Ordering::Acquire);
        if hwnd == 0 || self.active != (hwnd, generation) {
            return;
        }
        let position = unpack_pos(MODIFIER_DRAG_TARGET_POS.load(Ordering::Acquire));
        // A newly admitted drag can publish a different target while this
        // command is waking from its pacing sleep.
        if MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) != generation {
            return;
        }
        let raw = HWND(hwnd as usize as *mut _);
        let actual = crate::placement::observed_async_position(raw);
        if actual.is_some_and(|a| a != self.start_pos) {
            self.moved_from_start = true;
        }
        // Keep at most one asynchronous move outstanding. Past the settle
        // bound, an owner that answers has handled it wherever it landed.
        if self.queued.is_some_and(|previous| {
            actual.is_none_or(|a| {
                !positions_within_tolerance(a, previous)
                    && (self.last_move_at.elapsed() < MODIFIER_DRAG_SETTLE_BOUND
                        || !crate::placement::placement_owner_answers(raw, 5))
            })
        }) {
            return;
        }
        self.queued = None;
        if actual == Some(position) {
            return;
        }
        self.last_move_at = Instant::now();
        if apply_modifier_drag_pos(hwnd, position.0, position.1) {
            self.queued = Some(position);
        } else if MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) == generation
            && MODIFIER_DRAG_HWND
                .compare_exchange(hwnd, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            publish_modifier_drag_end(hwnd, None);
        }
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
            while let Ok(cmd) = rx.recv() {
                worker.handle(cmd);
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

/// True when exactly the configured modifiers are down, so other chords such
/// as Win+Shift+click are left alone. As for hotkeys, the left Ctrl that AltGr
/// synthesizes is ignored when right Alt is asked for without Ctrl.
fn drag_modifier_held(configured: Modifiers, held: HeldModifiers) -> bool {
    configured.matches(held)
        || (configured.requires_ralt()
            && !configured.ctrl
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
    begin_modifier_drag(hwnd_id, pt, (rect.left, rect.top), held, capture)
}

/// Publish the state of a drag of `hwnd`, whose outer rect starts at
/// `window_pos`, and take ownership of the press at `pt`.
fn begin_modifier_drag(
    hwnd: u64,
    pt: POINT,
    window_pos: (i32, i32),
    held: HeldModifiers,
    capture: Option<crate::event_hooks::MoveStartCapture>,
) -> bool {
    let generation = MODIFIER_DRAG_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    MODIFIER_DRAG_OFFSET_X.store(window_pos.0 - pt.x, Ordering::Relaxed);
    MODIFIER_DRAG_OFFSET_Y.store(window_pos.1 - pt.y, Ordering::Relaxed);
    MODIFIER_DRAG_TARGET_POS.store(pack_pos(window_pos.0, window_pos.1), Ordering::Release);
    MODIFIER_DRAG_START_CURSOR.store(pack_pos(pt.x, pt.y), Ordering::Relaxed);
    MODIFIER_DRAG_PAST_THRESHOLD.store(false, Ordering::Relaxed);
    MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::Relaxed);
    MODIFIER_DRAG_SHIFT.store(crate::is_shift_key_pressed(), Ordering::Relaxed);
    MODIFIER_DRAG_HWND.store(hwnd, Ordering::Release);
    if !send_modifier_drag_cmd(ModifierDragCmd::Start {
        hwnd,
        held,
        generation,
        start_pos: window_pos,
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
    let x = pt.x + MODIFIER_DRAG_OFFSET_X.load(Ordering::Relaxed);
    let y = pt.y + MODIFIER_DRAG_OFFSET_Y.load(Ordering::Relaxed);
    MODIFIER_DRAG_TARGET_POS.store(pack_pos(x, y), Ordering::Release);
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
    let endpoint = drag_endpoint(release_pt);
    if !send_modifier_drag_cmd(ModifierDragCmd::End { hwnd, endpoint }) {
        // The worker is gone; the daemon must still close the drag it opened.
        publish_modifier_drag_end(hwnd, None);
    }
    true
}

fn drag_endpoint(release_pt: Option<POINT>) -> DragEndpoint {
    let offset_x = MODIFIER_DRAG_OFFSET_X.load(Ordering::Relaxed);
    let offset_y = MODIFIER_DRAG_OFFSET_Y.load(Ordering::Relaxed);
    if let Some(pt) = release_pt {
        // A click ends on the start position, which restores instead of dropping.
        let (x, y) = if drag_past_threshold(pt) {
            (pt.x, pt.y)
        } else {
            unpack_pos(MODIFIER_DRAG_START_CURSOR.load(Ordering::Relaxed))
        };
        return DragEndpoint {
            position: (x + offset_x, y + offset_y),
            cursor: (pt.x, pt.y),
            shift_held: crate::is_shift_key_pressed(),
        };
    }
    let (x, y) = unpack_pos(MODIFIER_DRAG_TARGET_POS.load(Ordering::Acquire));
    DragEndpoint {
        position: (x, y),
        cursor: (x - offset_x, y - offset_y),
        shift_held: MODIFIER_DRAG_SHIFT.load(Ordering::Relaxed),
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
    use windows::Win32::UI::WindowsAndMessaging::{LLMHF_INJECTED, WM_MOUSEHWHEEL, WM_MOUSEWHEEL};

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
            match self.events.try_recv() {
                Ok(crate::WindowEvent::ModifierDragEnd(hwnd, drop)) => (hwnd, drop),
                other => panic!("expected a modifier drag end, got {other:?}"),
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

    /// A hidden popup at (100, 100) that clamps its own horizontal position.
    struct ClampingWindow(HWND);

    impl ClampingWindow {
        fn new() -> Self {
            use windows::core::w;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, RegisterClassW, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_POPUP,
            };
            let class = w!("LeopardWMClampingDragTest");
            unsafe {
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(clamping_proc),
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

    /// A hidden popup at (100, 100) whose thread never pumps messages.
    struct FrozenWindow {
        id: u64,
        release: Option<std::sync::mpsc::Sender<()>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl FrozenWindow {
        fn new() -> Self {
            let (ready, created) = std::sync::mpsc::channel();
            let (release, released) = std::sync::mpsc::channel::<()>();
            let thread = std::thread::spawn(move || {
                let window = ClampingWindow::new();
                ready.send(window.id()).unwrap();
                let _ = released.recv();
            });
            Self {
                id: created.recv().unwrap(),
                release: Some(release),
                thread: Some(thread),
            }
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

    /// Ask a worker that is dragging `hwnd` from (100, 100) to follow to `target`.
    fn follow(worker: &mut ModifierDragWorker, hwnd: u64, target: (i32, i32)) {
        let generation = MODIFIER_DRAG_GENERATION.load(Ordering::SeqCst);
        worker.active = (hwnd, generation);
        worker.start_pos = (100, 100);
        MODIFIER_DRAG_HWND.store(hwnd, Ordering::SeqCst);
        MODIFIER_DRAG_TARGET_POS.store(pack_pos(target.0, target.1), Ordering::SeqCst);
        worker.handle(ModifierDragCmd::Move(generation));
    }

    fn endpoint_at(position: (i32, i32)) -> DragEndpoint {
        DragEndpoint {
            position,
            cursor: position,
            shift_held: false,
        }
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
        assert!(begin_modifier_drag(
            99,
            press,
            (100, 100),
            HeldModifiers::default(),
            None
        ));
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
        for (move_to, release, expected) in [
            (Some((cx, cy)), (cx, cy), (100, 100)),
            (Some((-cx, -cy)), (0, 0), (100, 100)),
            (Some((cx + 1, 0)), (cx + 1, 0), (101 + cx, 100)),
            // Once dragging, coming back within the rectangle still follows.
            (Some((0, cy + 1)), (1, 0), (101, 100)),
            (None, (0, cy + 1), (100, 101 + cy)),
        ] {
            assert!(begin_modifier_drag(
                99,
                POINT { x: 500, y: 500 },
                (100, 100),
                HeldModifiers::default(),
                None
            ));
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
            assert_eq!(endpoint.position, expected, "{move_to:?} {release:?}");
            if expected == (100, 100) {
                // The worker reports this as ModifierDragEnd(hwnd, None).
                assert!(complete_modifier_drag(0, (100, 100), false, None, endpoint).is_none());
            }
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
        let mut worker = ModifierDragWorker::new();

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
        ] {
            let window = ClampingWindow::new();
            if let Some((x, y)) = queued {
                assert!(apply_modifier_drag_pos(window.id(), x, y));
            }
            let before = drag_moves_posted();

            let drop = complete_modifier_drag(
                window.id(),
                (100, 100),
                queued.is_some(),
                queued,
                endpoint_at(release),
            )
            .expect("a moved window is dropped");

            assert_eq!(drop.rect.x, landed_x, "{release:?}");
            assert_eq!(window.position(), (landed_x, 100), "{release:?}");
            assert_eq!(drag_moves_posted() - before, 1, "{release:?}");
            assert_eq!(queued_owner_target(window.id()), recorded, "{release:?}");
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
        let mut worker = ModifierDragWorker::new();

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
        MODIFIER_DRAG_TARGET_POS.store(pack_pos(100, 200), Ordering::Relaxed);
        MODIFIER_DRAG_OFFSET_X.store(-10, Ordering::Relaxed);
        MODIFIER_DRAG_OFFSET_Y.store(-20, Ordering::Relaxed);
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
                position: (100, 200),
                cursor: (110, 220),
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
        let mut moved = false;
        assert_eq!(
            wait_for_modifier_drag_landing(
                0,
                (10, 20),
                (0, 0),
                &mut moved,
                started + std::time::Duration::from_millis(250)
            ),
            LandingState::UnmovedOrGone
        );
        assert!(
            started.elapsed() < std::time::Duration::from_millis(100),
            "missing window should return immediately"
        );
    }

    #[test]
    fn modifier_drag_click_without_move_returns_none() {
        let endpoint = DragEndpoint {
            position: (100, 200),
            cursor: (120, 230),
            shift_held: false,
        };
        assert!(complete_modifier_drag(0, (100, 200), false, None, endpoint).is_none());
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
        let _sender_guard = crate::event_hooks::GLOBAL_SENDER_TEST_LOCK.lock().unwrap();
        let previous_sender = crate::event_hooks::clone_event_sender();
        crate::event_hooks::clear_event_sender();
        let (sender, receiver) = std::sync::mpsc::channel();
        crate::event_hooks::set_event_sender(sender).unwrap();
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
        assert!(receiver.try_recv().is_err());
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        let current_generation = PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst);
        arm_drag_float(42, current_generation);
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONDOWN, false, false));
        assert_eq!(DRAG_FLOAT_ARMED.load(Ordering::SeqCst), 0);
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        assert!(receiver.try_recv().is_err());
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        arm_drag_float(42, PRIMARY_PRESS_GENERATION.load(Ordering::SeqCst));
        assert!(handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        assert!(matches!(
            receiver.try_recv(),
            Ok(crate::WindowEvent::DragDropToggled(42))
        ));
        assert!(handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        assert!(handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        assert!(matches!(
            receiver.try_recv(),
            Ok(crate::WindowEvent::DragDropToggled(42))
        ));
        assert!(handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONUP, false, false));
        disarm_drag_float();
        crate::event_hooks::clear_event_sender();
        if let Some(sender) = previous_sender {
            crate::event_hooks::set_event_sender(sender).unwrap();
        }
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
        let _sender_guard = crate::event_hooks::GLOBAL_SENDER_TEST_LOCK.lock().unwrap();
        let previous_sender = crate::event_hooks::clone_event_sender();
        crate::event_hooks::clear_event_sender();
        let (sender, receiver) = std::sync::mpsc::channel();
        crate::event_hooks::set_event_sender(sender).unwrap();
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
        assert!(receiver.try_recv().is_err());
        assert!(!handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        arm_drag_float(hwnd, capture_b.generation);
        assert!(handle_drag_float_mouse(0, WM_RBUTTONDOWN, false, false));
        assert!(matches!(receiver.try_recv(), Ok(WindowEvent::DragDropToggled(id)) if id == hwnd));
        assert!(handle_drag_float_mouse(0, WM_RBUTTONUP, false, false));
        assert!(!handle_drag_float_mouse(0, WM_LBUTTONUP, false, false));
        crate::event_hooks::clear_event_sender();
        if let Some(sender) = previous_sender {
            crate::event_hooks::set_event_sender(sender).unwrap();
        }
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
}
