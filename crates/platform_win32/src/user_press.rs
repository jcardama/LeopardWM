use crate::{recover_poisoned_mutex, Win32Error, WM_QUIT_LLHOOK_THREAD};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetAncestor, GetMessageW, GetSystemMetrics, GetWindowRect,
    GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
    PeekMessageW, PostThreadMessageW, SetWindowPos, SetWindowsHookExW, UnhookWindowsHookEx,
    WindowFromPoint, GA_ROOT, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, SM_SWAPBUTTON, SWP_ASYNCWINDOWPOS,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDOWN,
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

/// Modifier keys that, held with the primary mouse button, drag the window under
/// the cursor. Bit 0 = Ctrl, 1 = Alt, 2 = Shift, 3 = Win. Zero disables it.
static DRAG_MODIFIER_FLAGS: AtomicU8 = AtomicU8::new(0);

/// Active modifier-drag state. Updated in the low-level mouse hook and consumed
/// by a dedicated worker thread so `WH_MOUSE_LL` never blocks on `SetWindowPos`.
static MODIFIER_DRAG_HWND: AtomicU64 = AtomicU64::new(0);
static MODIFIER_DRAG_OFFSET_X: AtomicI32 = AtomicI32::new(0);
static MODIFIER_DRAG_OFFSET_Y: AtomicI32 = AtomicI32::new(0);
/// Packed `(x as u32) | ((y as u32) << 32)` so coalesced moves never tear.
static MODIFIER_DRAG_TARGET_POS: AtomicU64 = AtomicU64::new(0);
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
        flags: u8,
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
    deadline: std::time::Instant,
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
                if std::time::Instant::now() >= deadline {
                    return if *moved_from_start {
                        LandingState::SettledElsewhere
                    } else {
                        LandingState::UnmovedOrGone
                    };
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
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
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(250);
    // Drain the previous move first. A window already at the release point
    // can otherwise appear confirmed while another move is still queued.
    let landed = (|| {
        if let Some(position) = queued {
            match wait_for_modifier_drag_landing(
                hwnd,
                position,
                start_pos,
                &mut moved_from_start,
                deadline,
            ) {
                LandingState::Matched => {
                    queued = None;
                }
                LandingState::SettledElsewhere => {
                    queued = None;
                    return Some(crate::ModifierDragDrop {
                        rect: crate::get_window_visible_rect(hwnd)?,
                        cursor: endpoint.cursor,
                        shift_held: endpoint.shift_held,
                    });
                }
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
                LandingState::Matched | LandingState::SettledElsewhere => {
                    queued = None;
                }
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
        // Cancellation restores the layout through the normal placement path.
        // Keep its recovery ordered behind the outstanding native drag move.
        crate::placement::record_queued_owner_position(hwnd, x, y, None);
    }
    landed
}

fn publish_modifier_drag_end(hwnd: u64, drop: Option<crate::ModifierDragDrop>) {
    if let Some(sender) = crate::event_hooks::clone_event_sender() {
        let _ = sender.send(crate::WindowEvent::ModifierDragEnd(hwnd, drop));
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
            let mut queued = None;
            let mut active = (0, 0);
            let mut start_pos = (0, 0);
            let mut moved_from_start = false;
            let mut last_move_at = std::time::Instant::now();
            let min_interval = std::time::Duration::from_millis(6);
            while let Ok(cmd) = rx.recv() {
                match cmd {
                    ModifierDragCmd::Start {
                        hwnd,
                        flags,
                        generation,
                        start_pos: pos,
                        capture,
                    } => {
                        active = (hwnd, generation);
                        start_pos = pos;
                        moved_from_start = false;
                        queued = None;
                        if flags & 0x08 != 0 {
                            crate::keyboard_hook::mask_modifier_key(0x5B);
                        } else if flags & 0x02 != 0 {
                            crate::keyboard_hook::mask_modifier_key(0x12);
                        }
                        let _ = crate::focus::set_foreground_window(hwnd);
                        if let Some(sender) = crate::event_hooks::clone_event_sender() {
                            let _ = sender.send(crate::event_hooks::WindowEvent::MoveSizeStart(
                                hwnd, capture,
                            ));
                        }
                    }
                    ModifierDragCmd::Move(generation) => {
                        let elapsed = last_move_at.elapsed();
                        if elapsed < min_interval {
                            std::thread::sleep(min_interval - elapsed);
                        }
                        if MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) != generation {
                            continue;
                        }
                        MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::SeqCst);
                        let hwnd = MODIFIER_DRAG_HWND.load(Ordering::Acquire);
                        if hwnd == 0 || active != (hwnd, generation) {
                            continue;
                        }
                        let position = unpack_pos(MODIFIER_DRAG_TARGET_POS.load(Ordering::Acquire));
                        // A newly admitted drag can publish a different target
                        // while this command is waking from its pacing sleep.
                        if MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) != generation {
                            continue;
                        }
                        let actual = crate::placement::observed_async_position(HWND(
                            hwnd as usize as *mut _,
                        ));
                        if actual.is_some_and(|a| a != start_pos) {
                            moved_from_start = true;
                        }
                        // Keep at most one asynchronous move outstanding.
                        if queued.is_some_and(|previous| {
                            actual.is_none_or(|a| !positions_within_tolerance(a, previous))
                        }) {
                            continue;
                        }
                        queued = None;
                        if actual == Some(position) {
                            continue;
                        }
                        last_move_at = std::time::Instant::now();
                        if apply_modifier_drag_pos(hwnd, position.0, position.1) {
                            queued = Some(position);
                        } else if MODIFIER_DRAG_GENERATION.load(Ordering::Acquire) == generation
                            && MODIFIER_DRAG_HWND
                                .compare_exchange(hwnd, 0, Ordering::AcqRel, Ordering::Acquire)
                                .is_ok()
                        {
                            publish_modifier_drag_end(hwnd, None);
                        }
                    }
                    ModifierDragCmd::End { hwnd, endpoint } => {
                        publish_modifier_drag_end(
                            hwnd,
                            complete_modifier_drag(
                                hwnd,
                                start_pos,
                                moved_from_start,
                                queued.take(),
                                endpoint,
                            ),
                        );
                    }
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

/// Set the modifier combination (for example "Win" or "Alt+Shift") that drags
/// the window under the cursor when held with the primary mouse button.
/// "none", empty, and unrecognised values disable it.
pub fn set_drag_modifier(modifier: &str) {
    let flags = parse_drag_modifier(modifier);
    DRAG_MODIFIER_FLAGS.store(flags, Ordering::Relaxed);
    if flags != 0 {
        let _ = ensure_modifier_drag_worker();
    }
    tracing::debug!(
        "Drag modifier set to: {} (flags=0x{flags:02x})",
        leopardwm_ipc::log_text::text(modifier)
    );
}

fn parse_drag_modifier(modifier: &str) -> u8 {
    let trimmed = modifier.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return 0;
    }
    let mut flags = 0;
    for part in trimmed.split('+') {
        match part.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => flags |= 0x01,
            "alt" | "menu" => flags |= 0x02,
            "shift" => flags |= 0x04,
            "win" | "super" => flags |= 0x08,
            // An unknown or empty token would silently widen the trigger, so reject all.
            _ => return 0,
        }
    }
    flags
}

/// True when exactly the configured modifiers are down, so other chords such
/// as Win+Shift+click are left alone.
fn drag_modifier_exactly_held(flags: u8) -> bool {
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) } < 0;
    flags != 0
        && down(0x11) == (flags & 0x01 != 0)
        && down(0x12) == (flags & 0x02 != 0)
        && down(0x10) == (flags & 0x04 != 0)
        && (down(0x5B) || down(0x5C)) == (flags & 0x08 != 0)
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
    let flags = DRAG_MODIFIER_FLAGS.load(Ordering::Relaxed);
    if !drag_modifier_exactly_held(flags) {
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
    let generation = MODIFIER_DRAG_GENERATION.fetch_add(1, Ordering::AcqRel) + 1;
    MODIFIER_DRAG_OFFSET_X.store(rect.left - pt.x, Ordering::Relaxed);
    MODIFIER_DRAG_OFFSET_Y.store(rect.top - pt.y, Ordering::Relaxed);
    MODIFIER_DRAG_TARGET_POS.store(pack_pos(rect.left, rect.top), Ordering::Release);
    MODIFIER_DRAG_MOVE_PENDING.store(false, Ordering::Relaxed);
    MODIFIER_DRAG_SHIFT.store(crate::is_shift_key_pressed(), Ordering::Relaxed);
    MODIFIER_DRAG_HWND.store(hwnd_id, Ordering::Release);
    if !send_modifier_drag_cmd(ModifierDragCmd::Start {
        hwnd: hwnd_id,
        flags,
        generation,
        start_pos: (rect.left, rect.top),
        capture,
    }) {
        let _ =
            MODIFIER_DRAG_HWND.compare_exchange(hwnd_id, 0, Ordering::AcqRel, Ordering::Acquire);
        return false;
    }
    SWALLOW_MODIFIER_PRIMARY_UP.store(true, Ordering::Release);
    true
}

fn update_modifier_drag(pt: POINT) {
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
    let _ = send_modifier_drag_cmd(ModifierDragCmd::End { hwnd, endpoint });
    true
}

fn drag_endpoint(release_pt: Option<POINT>) -> DragEndpoint {
    let offset_x = MODIFIER_DRAG_OFFSET_X.load(Ordering::Relaxed);
    let offset_y = MODIFIER_DRAG_OFFSET_Y.load(Ordering::Relaxed);
    if let Some(pt) = release_pt {
        return DragEndpoint {
            position: (pt.x + offset_x, pt.y + offset_y),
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
    if DRAG_MODIFIER_FLAGS.load(Ordering::Relaxed) != 0 {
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

    #[test]
    fn drag_modifier_parsing_rejects_unknown_tokens() {
        for (value, expected) in [
            ("none", 0),
            ("", 0),
            ("Win", 0x08),
            ("super", 0x08),
            ("Alt", 0x02),
            ("Ctrl+Alt", 0x03),
            ("alt + shift", 0x06),
            ("Win+none", 0),
            ("Ctrl+", 0),
            ("Win+Banana", 0),
            ("banana", 0),
        ] {
            assert_eq!(parse_drag_modifier(value), expected, "{value:?}");
        }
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
