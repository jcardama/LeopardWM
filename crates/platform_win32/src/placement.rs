//! Window placement application via SetWindowPos / DeferWindowPos.

mod mover;
mod surface_child;

use crate::types::{PlatformConfig, Win32Error};
use crate::window_id_to_hwnd;
use crate::window_identity::{capture_window_identity, window_identity_matches, WindowIdentity};
use leopardwm_core_layout::{Rect, Visibility, WindowId, WindowPlacement};
use leopardwm_ipc::log_text;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Mutex, OnceLock};
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmFlush, DwmGetWindowAttribute, DwmSetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS,
    DWMWINDOWATTRIBUTE,
};
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, DeferWindowPos, EndDeferWindowPos, GetClassNameW, GetWindowRect,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsZoomed, SendMessageTimeoutW, SetWindowPos,
    SET_WINDOW_POS_FLAGS, SMTO_ABORTIFHUNG, SMTO_BLOCK, SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOSENDCHANGING, SWP_NOSIZE, SWP_NOZORDER, WM_NULL,
};

static OWN_PID: OnceLock<u32> = OnceLock::new();

#[inline]
fn own_pid() -> u32 {
    *OWN_PID.get_or_init(|| unsafe { GetCurrentProcessId() })
}

/// Undocumented but well-known DWM attribute for cloaking windows.
/// Cloaked windows remain composed by DWM (surface stays alive) but are
/// invisible to the user. Used by the Windows shell for virtual desktops.
const DWMWA_CLOAK: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(13i32);

/// Disable DWM-managed visual transitions (minimize/maximize fade,
/// position interpolation between SetWindowPos calls, etc.) on a
/// specific window. Tiling WMs want instant snap behavior, not DWM
/// smoothing — without this, dragging a window into a tabbed column
/// makes the dropped window visibly "slide" from the drop point to
/// its layout slot.
const DWMWA_TRANSITIONS_FORCEDISABLED: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(3i32);

/// Set or clear the DWM cloak on a window. Bypasses both `GLOBAL_CLOAKED`
/// and `GHOST_CLOAKED` — only callers that have already evaluated the
/// OR-cloak invariant (or recovery paths that want to force-uncloak
/// regardless) should call this directly.
unsafe fn dwm_set_cloak(hwnd: HWND, cloaked: bool) {
    // DWMWA_CLOAK only succeeds on windows owned by the calling process.
    // External windows remain hidden by off-screen sentinel parking instead.
    let mut pid = 0;
    let tid = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if tid == 0 || pid != own_pid() {
        return;
    }
    let value = BOOL::from(cloaked);
    crate::window_ops::record_dwm_set_window_attribute(
        "placement::dwm_set_cloak",
        hwnd,
        DWMWA_CLOAK,
    );
    let _ = DwmSetWindowAttribute(
        hwnd,
        DWMWA_CLOAK,
        &value as *const _ as _,
        std::mem::size_of::<BOOL>() as u32,
    );
}

/// OR-cloak helper. Applies the logical OR of `GLOBAL_CLOAKED` and
/// `GHOST_CLOAKED` membership for `wid` to the underlying DWM cloak
/// state. Callers mutate one of the two sets, then call this to commit
/// the resulting effective state.
///
/// Validates that the HWND is still live (`IsWindow`) before calling
/// `dwm_set_cloak`. `WindowId → HWND` is a raw cast (`lib.rs:89-93`),
/// so without this guard we could cloak/uncloak a recycled HWND.
pub fn apply_cloak_state(wid: WindowId) {
    let should_cloak = ghost_cloaked_contains(wid) || global_cloaked_contains(wid);
    let Ok(hwnd) = window_id_to_hwnd(wid) else {
        return;
    };
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return;
    }
    unsafe { dwm_set_cloak(hwnd, should_cloak) };
}

fn global_cloaked_contains(wid: WindowId) -> bool {
    let guard = lock_cloaked();
    guard.as_ref().is_some_and(|set| set.contains(&wid))
}

// Ghost-animation cloaks combine with placement cloaks via `apply_cloak_state`.

static GHOST_CLOAKED: Mutex<Option<HashSet<WindowId>>> = Mutex::new(None);

fn lock_ghost_cloaked() -> std::sync::MutexGuard<'static, Option<HashSet<WindowId>>> {
    GHOST_CLOAKED
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

fn ghost_cloaked_contains(wid: WindowId) -> bool {
    let guard = lock_ghost_cloaked();
    guard.as_ref().is_some_and(|set| set.contains(&wid))
}

/// Mark a window as cloaked by the ghost-animation system. Caller must
/// follow with `apply_cloak_state(wid)` to commit the DWM state.
pub fn mark_ghost_cloaked(wid: WindowId) {
    let mut guard = lock_ghost_cloaked();
    let set = guard.get_or_insert_with(HashSet::new);
    set.insert(wid);
}

/// Remove a window from the ghost-cloak set. Caller must follow with
/// `apply_cloak_state(wid)` to commit the DWM state (which will uncloak
/// the window unless it's still in `GLOBAL_CLOAKED`).
pub fn unmark_ghost_cloaked(wid: WindowId) {
    let mut guard = lock_ghost_cloaked();
    if let Some(ref mut set) = *guard {
        set.remove(&wid);
    }
}

/// Drain the entire `GHOST_CLOAKED` set, returning the wids that were
/// being held. Recovery paths (panic hook, abort_active_ghost_transition)
/// use this to clear all ghost cloaks at once. Caller is responsible for
/// calling `apply_cloak_state(wid)` (or `dwm_set_cloak` directly for
/// force-uncloak) on each returned wid.
pub fn drain_ghost_cloaked() -> Vec<WindowId> {
    let mut guard = lock_ghost_cloaked();
    match guard.as_mut() {
        Some(set) => set.drain().collect(),
        None => Vec::new(),
    }
}

// Direct cloaks are outside layout management and must survive normal placement.
// Recovery drains this set so stashed scratchpad windows cannot remain invisible.

static DIRECT_CLOAKED: Mutex<Option<HashSet<WindowId>>> = Mutex::new(None);

fn lock_direct_cloaked() -> std::sync::MutexGuard<'static, Option<HashSet<WindowId>>> {
    DIRECT_CLOAKED
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

/// Disable (or re-enable) DWM-managed visual transitions on a window.
/// Pass `true` to make subsequent `SetWindowPos` calls land instantly
/// without DWM's automatic position-interpolation smoothing.
pub fn set_dwm_transitions_disabled(window_id: WindowId, disabled: bool) {
    let Ok(hwnd) = window_id_to_hwnd(window_id) else {
        return;
    };
    unsafe {
        let value = BOOL::from(disabled);
        crate::window_ops::record_dwm_set_window_attribute(
            "placement::set_dwm_transitions_disabled",
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &value as *const _ as _,
            std::mem::size_of::<BOOL>() as u32,
        );
    }
}

/// Lock GLOBAL_CLOAKED, recovering from poison (a prior panic while holding
/// the lock). All access to the cloaked set goes through this helper so that
/// shutdown/panic cleanup paths never silently give up.
fn lock_cloaked() -> std::sync::MutexGuard<'static, Option<HashSet<WindowId>>> {
    GLOBAL_CLOAKED
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

/// Force-cloak a window outside normal layout management (e.g. a stashed
/// scratchpad). Track it in `DIRECT_CLOAKED` for shutdown/panic recovery,
/// without changing placement or ghost-cloak membership.
pub fn dwm_cloak_window(window_id: WindowId) {
    {
        let mut guard = lock_direct_cloaked();
        guard.get_or_insert_with(HashSet::new).insert(window_id);
    }
    if let Ok(hwnd) = window_id_to_hwnd(window_id) {
        unsafe { dwm_set_cloak(hwnd, true) };
    }
}

/// Force-uncloak a window regardless of placement, ghost, or direct-cloak
/// membership. Removes it from all three sets for shutdown/panic cleanup,
/// bypassing `apply_cloak_state`'s OR-check.
pub fn dwm_uncloak_window(window_id: WindowId) {
    forget_offscreen_placement(window_id);
    {
        let mut guard = lock_cloaked();
        if let Some(ref mut set) = *guard {
            set.remove(&window_id);
        }
    }
    {
        let mut guard = lock_ghost_cloaked();
        if let Some(ref mut set) = *guard {
            set.remove(&window_id);
        }
    }
    {
        let mut guard = lock_direct_cloaked();
        if let Some(ref mut set) = *guard {
            set.remove(&window_id);
        }
    }
    if let Ok(hwnd) = window_id_to_hwnd(window_id) {
        unsafe { dwm_set_cloak(hwnd, false) };
    }
}

pub(crate) fn emergency_uncloak_tracked(window_ids: &[WindowId]) {
    for tracked in [&GLOBAL_CLOAKED, &GHOST_CLOAKED, &DIRECT_CLOAKED] {
        let ids: Vec<_> = match tracked.try_lock() {
            Ok(mut guard) => guard
                .as_mut()
                .map(|set| {
                    let ids: Vec<_> = set
                        .iter()
                        .copied()
                        .filter(|id| window_ids.contains(id))
                        .collect();
                    for id in &ids {
                        set.remove(id);
                    }
                    ids
                })
                .unwrap_or_default(),
            Err(_) => continue,
        };
        for id in ids {
            if let Ok(hwnd) = window_id_to_hwnd(id) {
                unsafe {
                    dwm_set_cloak(hwnd, false);
                }
            }
        }
    }
}

pub fn cancel_window_placement_moves(window_ids: &[WindowId]) {
    mover::cancel(Some(window_ids));
}

/// Cancel queued-move fallback before visibility recovery, with a bounded in-flight wait.
pub fn stop_placement_mover() {
    mover::cancel(None);
}

/// Force-uncloak every window tracked by placement, ghost animation, or direct
/// cloaking during shutdown/panic recovery. Bypasses `apply_cloak_state`.
pub fn dwm_uncloak_all() {
    stop_placement_mover();
    if let Ok(mut records) = OFFSCREEN_PLACEMENTS.lock() {
        records.clear();
    }
    let global_ids: Vec<WindowId> = {
        let mut guard = lock_cloaked();
        match guard.as_mut() {
            Some(set) => set.drain().collect(),
            None => Vec::new(),
        }
    };
    let ghost_ids: Vec<WindowId> = {
        let mut guard = lock_ghost_cloaked();
        match guard.as_mut() {
            Some(set) => set.drain().collect(),
            None => Vec::new(),
        }
    };
    let direct_ids: Vec<WindowId> = {
        let mut guard = lock_direct_cloaked();
        match guard.as_mut() {
            Some(set) => set.drain().collect(),
            None => Vec::new(),
        }
    };
    // Use a set union so we don't issue redundant DWM calls for windows
    // present in more than one set. dwm_set_cloak is idempotent.
    let mut seen: HashSet<WindowId> =
        HashSet::with_capacity(global_ids.len() + ghost_ids.len() + direct_ids.len());
    for wid in global_ids.into_iter().chain(ghost_ids).chain(direct_ids) {
        if seen.insert(wid) {
            if let Ok(hwnd) = window_id_to_hwnd(wid) {
                unsafe { dwm_set_cloak(hwnd, false) };
            }
        }
    }
}

fn mark_placement_parked(window_id: WindowId) {
    let mut cloaked = lock_cloaked();
    cloaked.get_or_insert_with(HashSet::new).insert(window_id);
}

/// Park a window at the placement sentinel and record that placement owns its
/// return-to-layout recovery. Marked owners are parked through the mover.
/// Unmarked parks roll back on physical failure; visible maximized recovery
/// never infers ownership from raw coordinates.
pub fn park_window_for_placement(window_id: WindowId) -> Result<(), Win32Error> {
    park_window_for_placement_with_identity(window_id, None)
}

fn park_window_for_placement_with_identity(
    window_id: WindowId,
    identity: Option<WindowIdentity>,
) -> Result<(), Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    mark_placement_parked(window_id);
    apply_cloak_state(window_id);
    let sentinel = crate::MOVE_OFFSCREEN_SENTINEL_COORD;
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    if seal_marked_position_with_identity(hwnd, window_id, sentinel, sentinel, flags, identity) {
        return Ok(());
    }
    let pre_park_rect = crate::get_window_chrome_rect(window_id);
    let pre_park_submission = lock_async_positions()
        .as_ref()
        .and_then(|submissions| submissions.get(&window_id))
        .copied();
    crate::window_ops::record_set_window_pos("placement::park_window_for_placement", hwnd, flags);
    let moved = unsafe {
        SetWindowPos(
            hwnd,
            None,
            crate::MOVE_OFFSCREEN_SENTINEL_COORD,
            crate::MOVE_OFFSCREEN_SENTINEL_COORD,
            0,
            0,
            flags,
        )
    };
    if let Err(error) = moved {
        {
            let mut cloaked = lock_cloaked();
            if let Some(set) = cloaked.as_mut() {
                set.remove(&window_id);
            }
        }
        apply_cloak_state(window_id);
        return Err(Win32Error::SetPositionFailed(format!(
            "Failed to park window {} for placement: {}",
            window_id, error
        )));
    }
    if let Some(snapshot) = pre_park_submission {
        // Retire only full-rect (`size: Some`) exit-slide submissions that had
        // already drained to a distinct origin before parking. Keep `SWP_NOSIZE`
        // bleed moves, `wait_for_owner` deferrals, same-origin resizes,
        // and any undrained submissions intact for deferred landing rechecks and
        // the 10 s expiry path.
        if !snapshot.wait_for_owner
            && snapshot
                .origin
                .is_some_and(|origin| origin != (snapshot.x, snapshot.y))
            && snapshot.size.is_some_and(|(w, h)| {
                pre_park_rect == Some(Rect::new(snapshot.x, snapshot.y, w, h))
            })
        {
            let mut guard = lock_async_positions();
            if let Some(submissions) = guard.as_mut() {
                if submissions.get(&window_id) == Some(&snapshot) {
                    credit_applied_queued_move(window_id, snapshot);
                    submissions.remove(&window_id);
                }
            }
        }
    }
    Ok(())
}

pub(crate) fn capture_batch_identities(
    windows: &[(WindowId, Option<u64>)],
) -> Vec<(WindowId, WindowIdentity)> {
    let mut captured = Vec::with_capacity(windows.len());
    for &(window_id, expected_token) in windows {
        let Ok(hwnd) = window_id_to_hwnd(window_id) else {
            continue;
        };
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            continue;
        }
        let Some(identity) = capture_window_identity(hwnd) else {
            continue;
        };
        if expected_token.is_some_and(|token| identity.managed_lifetime_token != Some(token)) {
            continue;
        }
        captured.push((window_id, identity));
    }
    captured
}

pub(crate) fn prepare_batch_placement_owner(
    window_id: WindowId,
    hwnd: HWND,
    identity: WindowIdentity,
    owner_answers: &mut HashMap<u32, bool>,
) -> Option<bool> {
    if !window_identity_matches(hwnd, identity) {
        return None;
    }
    let marked = if mover::is_marked(window_id) {
        true
    } else {
        let answered = match owner_answers.get(&identity.thread_id).copied() {
            Some(answered) => answered,
            None => {
                let answered = placement_owner_answers(hwnd, 50);
                if !window_identity_matches(hwnd, identity) {
                    return None;
                }
                owner_answers.insert(identity.thread_id, answered);
                answered
            }
        };
        if !window_identity_matches(hwnd, identity) {
            return None;
        }
        if !answered {
            mover::mark(window_id);
            true
        } else {
            false
        }
    };
    window_identity_matches(hwnd, identity).then_some(marked)
}

/// Park a batch of windows at the placement sentinel after probing each
/// unmarked owner GUI thread at most once. Owners that miss the probe are
/// marked for the placement mover and sealed instead of blocking the caller.
pub fn park_windows_for_placement(windows: &[(WindowId, Option<u64>)]) {
    let captured = capture_batch_identities(windows);
    let mut owner_answers: HashMap<u32, bool> = HashMap::new();
    for (window_id, identity) in captured {
        let Ok(hwnd) = window_id_to_hwnd(window_id) else {
            continue;
        };
        if prepare_batch_placement_owner(window_id, hwnd, identity, &mut owner_answers).is_none() {
            continue;
        }
        let _ = park_window_for_placement_with_identity(window_id, Some(identity));
    }
}

pub(crate) fn seal_marked_position(
    hwnd: HWND,
    window_id: WindowId,
    x: i32,
    y: i32,
    flags: SET_WINDOW_POS_FLAGS,
) -> bool {
    seal_marked_position_with_identity(hwnd, window_id, x, y, flags, None)
}

pub(crate) fn seal_marked_position_with_identity(
    hwnd: HWND,
    window_id: WindowId,
    x: i32,
    y: i32,
    flags: SET_WINDOW_POS_FLAGS,
    identity: Option<WindowIdentity>,
) -> bool {
    if !mover::is_marked(window_id) {
        return false;
    }
    let mut entry = DeferEntry::position_only(hwnd, window_id, x, y, flags);
    entry.identity = identity;
    mover::seal(&entry);
    true
}

pub(crate) fn seal_marked_rect(
    hwnd: HWND,
    window_id: WindowId,
    rect: Rect,
    flags: SET_WINDOW_POS_FLAGS,
    frame_refresh: Option<u64>,
    identity: Option<WindowIdentity>,
) -> bool {
    if !mover::is_marked(window_id) {
        return false;
    }
    let entry = DeferEntry {
        hwnd,
        window_id,
        x: rect.x,
        y: rect.y,
        w: rect.width,
        h: rect.height,
        layout_w: rect.width,
        layout_h: rect.height,
        layout_y: rect.y,
        insets: (0, 0, 0, 0),
        inset_source: InsetSource::Fresh,
        inset_generation: 0,
        visibility: Visibility::Visible,
        flags: flags & !SWP_NOSIZE,
        column_index: usize::MAX,
        offscreen_rect: None,
        frame_refresh,
        identity,
    };
    mover::seal(&entry);
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PlacementOwnerCheck {
    Responsive(WindowIdentity),
    AlreadyMarked(WindowIdentity),
    JustMarked(WindowIdentity),
    IdentityMismatch,
}

pub(crate) fn check_and_mark_placement_owner(
    window_id: WindowId,
    expected_token: Option<u64>,
) -> Result<PlacementOwnerCheck, Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return Err(Win32Error::WindowNotFound(window_id));
    }
    let Some(identity) = capture_window_identity(hwnd) else {
        return Ok(PlacementOwnerCheck::IdentityMismatch);
    };
    if expected_token.is_some_and(|token| identity.managed_lifetime_token != Some(token)) {
        return Ok(PlacementOwnerCheck::IdentityMismatch);
    }
    if mover::is_marked(window_id) {
        return Ok(PlacementOwnerCheck::AlreadyMarked(identity));
    }
    let answered = placement_owner_answers(hwnd, 50);
    if !window_identity_matches(hwnd, identity) {
        return Ok(PlacementOwnerCheck::IdentityMismatch);
    }
    if !answered {
        mover::mark(window_id);
        if !window_identity_matches(hwnd, identity) {
            return Ok(PlacementOwnerCheck::IdentityMismatch);
        }
        return Ok(PlacementOwnerCheck::JustMarked(identity));
    }
    Ok(PlacementOwnerCheck::Responsive(identity))
}

/// Check a window's identity and mark its owner for the placement mover if it
/// does not answer the 50 ms responsiveness probe. Returns `Ok(true)` when the
/// window matches `expected_token` and is marked (already or just now).
pub fn mark_placement_owner_if_unresponsive(
    window_id: WindowId,
    expected_token: Option<u64>,
) -> Result<bool, Win32Error> {
    Ok(matches!(
        check_and_mark_placement_owner(window_id, expected_token)?,
        PlacementOwnerCheck::AlreadyMarked(_) | PlacementOwnerCheck::JustMarked(_)
    ))
}

pub fn is_marked_placement_owner(window_id: WindowId) -> bool {
    mover::is_marked(window_id)
}

pub(crate) fn can_recover_placement_owner(
    window_id: WindowId,
    hwnd: HWND,
    deadline: Option<std::time::Instant>,
) -> bool {
    if !mover::is_marked(window_id) {
        return true;
    }
    if deadline.is_some_and(|deadline| std::time::Instant::now() >= deadline) {
        return false;
    }
    if !placement_owner_answers(hwnd, 50) {
        tracing::warn!(
            window_id,
            "Marked placement owner did not answer the recovery probe"
        );
        return false;
    }
    deadline.is_none_or(|deadline| std::time::Instant::now() < deadline)
}

/// Whether placement, rather than ghost animation, owns an off-screen park.
pub fn is_placement_parked(window_id: WindowId) -> bool {
    global_cloaked_contains(window_id)
}

/// Check if a window is currently cloaked by the placement system OR the
/// ghost-animation system. Used by the event hook to suppress spurious
/// SHOW/LOCATIONCHANGE events fired by DWM when we cloak/uncloak windows
/// during placement or ghost transitions.
///
/// Returns the logical OR of `GLOBAL_CLOAKED` (off-screen parking) and
/// `GHOST_CLOAKED` (ghost-animation in flight) membership.
pub fn is_placement_cloaked(window_id: WindowId) -> bool {
    global_cloaked_contains(window_id) || ghost_cloaked_contains(window_id)
}

/// Release all placement-owned cloaks and recompute each window's effective
/// cloak state. An empty animation frame can contain only ghost-managed windows,
/// which must remain cloaked until their ghost transition finishes.
fn uncloak_all_tracked() {
    let ids: Vec<WindowId> = {
        let mut guard = lock_cloaked();
        match guard.as_mut() {
            Some(set) => set.drain().collect(),
            None => return,
        }
    };
    for wid in ids {
        apply_cloak_state(wid);
    }
}

static GLOBAL_CLOAKED: Mutex<Option<HashSet<WindowId>>> = Mutex::new(None);

/// Tests that insert into or drain `GLOBAL_CLOAKED`, `GHOST_CLOAKED`, or
/// `DIRECT_CLOAKED` share those process-global sets. Per-set mutexes only
/// cover a single operation, so a multi-step parked-recovery sequence can
/// lose membership when an empty apply or shutdown uncloak runs in parallel.
#[cfg(test)]
pub(crate) fn lock_cloak_set_tests() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(crate::recover_poisoned_mutex)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CachedPosition {
    rect: Rect,
    visibility: Visibility,
    /// Outer rect observed at synchronous landing (`sync_landed`). Requires live
    /// native validation before skipping so post-landing app self-moves or
    /// resizes are restored on the first animation frame.
    verify_outer_rect: Option<Rect>,
}

/// Cache of last-applied window placements and border insets.
///
/// The position cache skips redundant SetWindowPos calls during animations.
/// The inset cache preserves known-good invisible border insets so that windows
/// returning from off-screen (where DWM may lose track of extended frame bounds)
/// are positioned correctly.
pub struct PlacementCache {
    positions: HashMap<WindowId, CachedPosition>,
    tracked_offscreen: HashSet<WindowId>,
    insets: HashMap<WindowId, (i32, i32, i32, i32)>,
    mover_generations: HashMap<WindowId, u64>,
    frame_prepared: bool,
}

impl Default for PlacementCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PlacementCache {
    pub fn new() -> Self {
        Self {
            positions: HashMap::new(),
            tracked_offscreen: HashSet::new(),
            insets: HashMap::new(),
            mover_generations: mover::generations(),
            frame_prepared: false,
        }
    }

    /// Sample the landing fence before the caller checks whether its frame is stale.
    pub fn prepare_frame(&mut self) {
        let generations = mover::generations();
        for (&id, &generation) in &self.mover_generations {
            if generations.get(&id) != Some(&generation) {
                self.positions.remove(&id);
            }
        }
        self.mover_generations = generations;
        self.frame_prepared = true;
    }

    /// Seed the position cache from confirmed synchronous landings.
    ///
    /// Replaces prior worker positions so a reverse animation cannot hit a
    /// stale penultimate frame, while keeping insets and `OFFSCREEN_PLACEMENTS`
    /// intact. Seeded entries require live native outer-rect validation on hit.
    pub fn sync_landed(
        &mut self,
        landings: &[PlacementLanding],
        skipped_window_ids: &[WindowId],
        submitted_outer_rects: &HashMap<WindowId, Rect>,
    ) {
        self.positions.clear();
        self.mover_generations = mover::generations();
        for landing in landings {
            if landing.failed
                || landing.unreadable
                || landing.measurement_deferred
                || landing.requested_visibility != Visibility::Visible
                || skipped_window_ids.contains(&landing.window_id)
                || mover::is_marked(landing.window_id)
            {
                continue;
            }
            let (Some(actual_vis), Some(actual_outer)) =
                (landing.actual_visible_rect, landing.actual_outer_rect)
            else {
                continue;
            };
            let req = landing.requested_rect;
            if submitted_outer_rects.get(&landing.window_id) == Some(&actual_outer)
                && (actual_vis.x - req.x).abs() <= VISIBLE_SIZE_TOLERANCE
                && (actual_vis.y - req.y).abs() <= VISIBLE_SIZE_TOLERANCE
                && (actual_vis.width - req.width).abs() <= VISIBLE_SIZE_TOLERANCE
                && (actual_vis.height - req.height).abs() <= VISIBLE_SIZE_TOLERANCE
            {
                self.positions.insert(
                    landing.window_id,
                    CachedPosition {
                        rect: req,
                        visibility: Visibility::Visible,
                        verify_outer_rect: Some(actual_outer),
                    },
                );
            }
        }
    }

    pub fn clear(&mut self) {
        for id in self.positions.keys() {
            forget_offscreen_placement(*id);
        }
        for id in self.tracked_offscreen.drain() {
            forget_offscreen_placement(id);
        }
        self.positions.clear();
        // Keep inset cache — insets are a window property, not position-dependent
    }

    /// Clear the cached border insets. Call when system theme or DWM metrics
    /// change (e.g., high contrast toggle) so that stale invisible-border
    /// values don't cause incorrect window sizing.
    pub fn clear_insets(&mut self) {
        for id in self.insets.keys() {
            forget_offscreen_placement(*id);
        }
        self.insets.clear();
    }
}

/// A window whose actual visible width exceeds the requested placement width,
/// indicating it enforces a minimum size. The `min_width` is in layout
/// pixels (matches what the layout engine would allocate).
#[derive(Debug, Clone)]
pub struct WidthViolation {
    pub window_id: WindowId,
    /// Minimum width in layout coordinates.
    pub min_width: i32,
}

/// A window whose actual visible height exceeds the requested placement height.
/// Symmetric to `WidthViolation`. The `min_height` is in layout pixels.
#[derive(Debug, Clone)]
pub struct HeightViolation {
    pub window_id: WindowId,
    /// Minimum height in layout coordinates.
    pub min_height: i32,
}

/// Actual native geometry after a placement landing action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacementLanding {
    pub window_id: WindowId,
    pub requested_rect: Rect,
    pub requested_visibility: Visibility,
    pub actual_visible_rect: Option<Rect>,
    pub actual_outer_rect: Option<Rect>,
    pub actual_visible_from_dwm: bool,
    pub submitted_outer_rect: Option<Rect>,
    pub used_frame_insets: Option<(i32, i32, i32, i32)>,
    pub failed: bool,
    pub unreadable: bool,
    /// Left unmeasured on purpose because earlier async frames may still be
    /// queued; the landing stays unconfirmed and is re-checked on a later pass.
    pub measurement_deferred: bool,
}

/// Result of apply_placements, including any detected size violations.
#[derive(Debug, Clone, Default)]
pub struct ApplyPlacementsResult {
    /// Width violations detected after positioning (windows wider than requested).
    pub width_violations: Vec<WidthViolation>,
    /// Height violations detected after positioning (windows taller than requested).
    pub height_violations: Vec<HeightViolation>,
    /// Visible tiled windows omitted because they were maximized at execution time.
    pub maximized_skipped_window_ids: Vec<WindowId>,
    /// Per-window native readback after landing actions, including compositor nudges.
    /// Animation (async) passes leave this empty; containment is a sync-landing concern.
    pub landings: Vec<PlacementLanding>,
    /// Native rectangles submitted by the synchronous landing pass.
    pub submitted_outer_rects: HashMap<WindowId, Rect>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InsetSource {
    LocalCache,
    GlobalCache,
    Fresh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedInsets {
    insets: (i32, i32, i32, i32),
    source: InsetSource,
    generation: u64,
}

#[derive(Clone)]
struct DeferEntry {
    hwnd: HWND,
    window_id: u64,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    /// Layout-coordinate width requested by the layout engine (pre-insets).
    /// Used for size-violation detection, which compares DWM visible bounds
    /// directly and is immune to stale cached border insets.
    layout_w: i32,
    layout_h: i32,
    layout_y: i32,
    insets: (i32, i32, i32, i32),
    inset_source: InsetSource,
    /// Global-inset-cache generation `insets` was resolved under; publication
    /// is skipped when it no longer matches (see `INSET_CACHE_GENERATION`).
    inset_generation: u64,
    visibility: Visibility,
    flags: windows::Win32::UI::WindowsAndMessaging::SET_WINDOW_POS_FLAGS,
    column_index: usize,
    offscreen_rect: Option<Rect>,
    frame_refresh: Option<u64>,
    identity: Option<WindowIdentity>,
}

impl DeferEntry {
    fn clear_frame_refresh(&self) {
        if let Some(generation) = self.frame_refresh {
            clear_frame_refresh_at_target(
                self.window_id,
                self.hwnd,
                generation,
                Rect::new(self.x, self.y, self.w, self.h),
                self.flags,
            );
        }
    }

    fn position_only(
        hwnd: HWND,
        window_id: WindowId,
        x: i32,
        y: i32,
        flags: SET_WINDOW_POS_FLAGS,
    ) -> Self {
        Self {
            hwnd,
            window_id,
            x,
            y,
            w: 0,
            h: 0,
            layout_w: 0,
            layout_h: 0,
            layout_y: y,
            insets: (0, 0, 0, 0),
            inset_source: InsetSource::Fresh,
            inset_generation: 0,
            visibility: Visibility::Visible,
            flags: flags | SWP_NOSIZE,
            column_index: usize::MAX,
            offscreen_rect: None,
            frame_refresh: None,
            identity: None,
        }
    }
}

pub(crate) fn clear_frame_refresh_at_target(
    window_id: WindowId,
    hwnd: HWND,
    generation: u64,
    mut target: Rect,
    flags: SET_WINDOW_POS_FLAGS,
) {
    use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};
    if !flags.contains(SWP_FRAMECHANGED) || flags.contains(SWP_ASYNCWINDOWPOS) {
        return;
    }
    if flags.contains(SWP_NOSIZE) {
        let mut current = RECT::default();
        if unsafe { GetWindowRect(hwnd, &mut current) }.is_err() {
            return;
        }
        target.width = current.right - current.left;
        target.height = current.bottom - current.top;
    }
    let rect = RECT {
        left: target.x,
        top: target.y,
        right: target.x.saturating_add(target.width),
        bottom: target.y.saturating_add(target.height),
    };
    if !unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).0.is_null() } {
        crate::window_style::clear_frame_refresh(window_id, generation);
    }
}

/// Apply window placements from the layout engine.
///
/// Unmarked visible windows are positioned immediately via SetWindowPos.
/// Off-screen windows are moved to sentinel coordinates far off-screen.
///
/// When `cache` is provided, placements whose rect and visibility match the
/// cached values are skipped, avoiding redundant Win32 calls during animations
/// where most windows haven't moved.
pub fn apply_placements(
    placements: &[WindowPlacement],
    config: &PlatformConfig,
    mut cache: Option<&mut PlacementCache>,
    post_animation_landing: bool,
) -> Result<ApplyPlacementsResult, Win32Error> {
    if let Some(cache) = cache.as_deref_mut() {
        if !cache.frame_prepared {
            cache.prepare_frame();
        }
        cache.frame_prepared = false;
    }
    let mut retry_state = LandingRetryState::default();
    let owner_deferrals = probe_placement_owners(placements, cache.is_none());
    let no_inert = HashSet::new();
    apply_placements_inner(
        placements,
        config,
        &mut cache,
        post_animation_landing,
        true,
        true,
        &no_inert,
        &mut retry_state,
        &owner_deferrals,
    )
}

/// Apply an animation frame with an optional set of zero-owner-pixel entrants
/// whose native moves may be skipped while keeping cloak and cache membership.
pub fn apply_animation_placements(
    placements: &[WindowPlacement],
    config: &PlatformConfig,
    cache: &mut PlacementCache,
    inert_entrants: &HashSet<WindowId>,
) -> Result<ApplyPlacementsResult, Win32Error> {
    if !cache.frame_prepared {
        cache.prepare_frame();
    }
    cache.frame_prepared = false;
    let mut retry_state = LandingRetryState::default();
    let owner_deferrals = probe_placement_owners(placements, false);
    let mut cache_opt = Some(cache);
    apply_placements_inner(
        placements,
        config,
        &mut cache_opt,
        false,
        true,
        true,
        inert_entrants,
        &mut retry_state,
        &owner_deferrals,
    )
}

pub fn apply_display_change_placements(
    placements: &[WindowPlacement],
    config: &PlatformConfig,
    post_animation_landing: bool,
) -> Result<(ApplyPlacementsResult, HashSet<WindowId>), Win32Error> {
    let mut retry_state = LandingRetryState::default();
    let owner_deferrals = probe_placement_owners(placements, true);
    let no_inert = HashSet::new();
    apply_placements_inner(
        placements,
        config,
        &mut None,
        post_animation_landing,
        true,
        false,
        &no_inert,
        &mut retry_state,
        &owner_deferrals,
    )
    .map(|result| (result, owner_deferrals.unresponsive))
}

#[derive(Default)]
struct LandingRetryState {
    queued_endpoints: HashMap<WindowId, (i32, i32, i32, i32)>,
    pre_move_windows: HashMap<WindowId, PreMoveWindow>,
}

#[allow(clippy::too_many_arguments)]
fn apply_placements_inner(
    placements: &[WindowPlacement],
    config: &PlatformConfig,
    cache: &mut Option<&mut PlacementCache>,
    post_animation_landing: bool,
    allow_landing_measurement_retry: bool,
    allow_offscreen_pin: bool,
    inert_entrants: &HashSet<WindowId>,
    retry_state: &mut LandingRetryState,
    owner_deferrals: &OwnerDeferrals,
) -> Result<ApplyPlacementsResult, Win32Error> {
    let frame_generations = cache
        .as_ref()
        .map_or_else(mover::generations, |cache| cache.mover_generations.clone());
    if let Ok(mut records) = OFFSCREEN_PLACEMENTS.lock() {
        for p in placements {
            if p.visibility == Visibility::Visible && !inert_entrants.contains(&p.window_id) {
                records.remove(&p.window_id);
            }
        }
    }
    let empty_result = ApplyPlacementsResult::default();
    if placements.is_empty() {
        if let Some(cache) = cache.as_deref_mut() {
            cache.clear();
        }
        if let Ok(mut records) = OFFSCREEN_PLACEMENTS.lock() {
            records.clear();
        }
        uncloak_all_tracked();
        return Ok(empty_result);
    }

    // Unmarked frames use async positioning; unmarked landings stay synchronous.
    // Marked owners receive both through the mover so they cannot stall either pass.
    let async_flag = if cache.is_some() {
        SWP_ASYNCWINDOWPOS
    } else {
        SET_WINDOW_POS_FLAGS(0)
    };

    // Off-screen placement uses position-only parking, since DWM cloaking
    // cannot hide windows owned by other processes.
    let offscreen_count = placements
        .iter()
        .filter(|p| p.visibility != Visibility::Visible)
        .count();

    // In high contrast mode, DWM paints a visible border in the normally-invisible
    // frame area. If we expand by the usual insets, adjacent windows' visible borders
    // overlap and the layout gaps disappear. Zero the insets to keep correct spacing.
    let high_contrast = crate::is_high_contrast_enabled();
    let force_positioning = !allow_landing_measurement_retry;
    let BuiltDeferEntries {
        entries,
        skipped,
        maximized_skipped_window_ids,
        async_recovery_window_ids,
        failed_recovery_window_ids,
        pinned_offscreen_window_ids,
        inert_skipped_window_ids,
        inert_offscreen_window_ids,
    } = build_defer_entries(
        placements,
        cache,
        async_flag,
        high_contrast,
        allow_offscreen_pin,
        force_positioning,
        owner_deferrals,
        config,
        inert_entrants,
    );
    // Uncloak before positioning so DWM composites returning windows at their
    // new rect before the landing measurement. The retry can repeat this safely.
    uncloak_becoming_visible(&entries);
    let mut async_deferrals =
        pending_async_entries(&entries, async_flag == SET_WINDOW_POS_FLAGS(0));
    async_deferrals
        .pending
        .extend(owner_deferrals.pending.iter().copied());
    if async_flag == SET_WINDOW_POS_FLAGS(0) && post_animation_landing {
        capture_pre_move_windows(&entries, &mut retry_state.pre_move_windows);
    }
    let (applied, mut failed_window_ids, submitted_window_ids) = position_entries_for_pending(
        &entries,
        cache.is_none() && post_animation_landing,
        &async_deferrals,
        &mut retry_state.queued_endpoints,
        &frame_generations,
        async_flag == SET_WINDOW_POS_FLAGS(0),
    );
    if let Ok(mut records) = OFFSCREEN_PLACEMENTS.lock() {
        for entry in &entries {
            if entry.visibility != Visibility::Visible {
                records.remove(&entry.window_id);
                if !failed_window_ids.contains(&entry.window_id) {
                    if let Some(rect) = entry.offscreen_rect {
                        records.insert(
                            entry.window_id,
                            OffscreenRecord {
                                rect,
                                visibility: entry.visibility,
                                insets: entry.insets,
                                high_contrast,
                            },
                        );
                    }
                }
            }
        }
    }
    failed_window_ids.extend(failed_recovery_window_ids.iter().copied());
    let mut guard = lock_async_positions();
    if let Some(submissions) = guard.as_mut() {
        for window_id in &owner_deferrals.wait_for_owner {
            if !failed_window_ids.contains(window_id) {
                if let Some(submission) = submissions.get_mut(window_id) {
                    submission.wait_for_owner = true;
                }
            }
        }
    }
    drop(guard);

    // On the synchronous landing pass, compare the DWM visible measurement to
    // both the layout request and the expanded SetWindowPos frame request. A
    // visible rect between them is a stale-inset artifact, not a window minimum:
    // Slack/Spotify can change their client frame at runtime, and Chromium can
    // briefly become frameless after app fullscreen. Retry the complete batch
    // once after evicting affected inset tuples or confirming suspect oversize
    // measurements; first-pass suspect marks may carry, but first-pass
    // violation/cache/nudge finalization does not.
    let detection = if async_flag == SET_WINDOW_POS_FLAGS(0) {
        // Recovering a parked maximized window can move it outside the batch.
        if !maximized_skipped_window_ids.is_empty()
            || entries
                .iter()
                .any(|entry| !async_deferrals.pending.contains(&entry.window_id))
        {
            // Wait for composition, not for an owner thread's queued moves.
            unsafe {
                let _ = DwmFlush();
            }
        }
        detect_size_violations(
            &entries,
            &failed_window_ids,
            &async_deferrals.pending,
            allow_landing_measurement_retry,
            high_contrast,
        )
    } else {
        SizeViolationDetection::default()
    };
    if should_retry_landing_measurement(allow_landing_measurement_retry, &detection) {
        tracing::debug!(
            "Retrying placement batch after {} stale inset artifact(s) and {} suspect oversize measurement(s)",
            detection.inset_artifact_windows.len(),
            detection.suspect_confirmation_windows.len(),
        );
        evict_cached_border_insets(&detection.inset_artifact_windows, cache);
        return apply_placements_inner(
            placements,
            config,
            cache,
            post_animation_landing,
            false,
            allow_offscreen_pin,
            inert_entrants,
            retry_state,
            owner_deferrals,
        );
    }

    finalize_cached_border_insets(&entries, &detection.inset_artifact_windows, cache);
    evict_cached_border_insets(&detection.violating_windows, cache);

    if let Some(cache) = cache.as_deref_mut() {
        let current_ids: std::collections::HashSet<u64> =
            placements.iter().map(|p| p.window_id).collect();
        cache.positions.retain(|id, _| {
            if !current_ids.contains(id) {
                forget_offscreen_placement(*id);
                return false;
            }
            true
        });
        cache.tracked_offscreen.retain(|id| {
            if !current_ids.contains(id) {
                forget_offscreen_placement(*id);
                return false;
            }
            true
        });
        cache
            .tracked_offscreen
            .extend(pinned_offscreen_window_ids.iter().copied());
        cache.insets.retain(|id, _| current_ids.contains(id));
        for id in &inert_skipped_window_ids {
            cache.positions.remove(id);
        }
        let positioned: std::collections::HashSet<u64> = entries
            .iter()
            .filter(|e| !failed_window_ids.contains(&e.window_id))
            .map(|e| e.window_id)
            .collect();
        for p in placements {
            if positioned.contains(&p.window_id) {
                cache.positions.insert(
                    p.window_id,
                    CachedPosition {
                        rect: p.rect,
                        visibility: p.visibility,
                        verify_outer_rect: None,
                    },
                );
                if p.visibility == Visibility::Visible {
                    cache.tracked_offscreen.remove(&p.window_id);
                }
            }
        }
    }

    // Cloak after positioning to keep DWM composition surfaces alive without
    // peeking through outer gaps where same-process cloaking is supported.
    // Event hooks filter cloak events through is_placement_cloaked().
    // Preserve the OR with GHOST_CLOAKED when pruning placement membership.
    sync_cloak_state(
        &entries,
        &inert_offscreen_window_ids,
        placements,
        &failed_window_ids,
    );

    // DirectComposition swap-chain repair.
    //
    // On the synchronous landing pass, nudge windows whose compositor rebuilds
    // its swap chain only on observed size deltas. During rapid scroll the
    // intermediate async frames coalesce on the app's UI thread, leaving the
    // internal render target stuck at an interim size; the landing SetWindowPos
    // arrives with the same rect as the last async frame, so the compositor
    // sees "no size change" and never rebuilds. A brief (w-1 -> w) resize pair
    // forces a real delta through. Scoped to known-affected classes to avoid a
    // universal flicker tax.
    if async_flag == SET_WINDOW_POS_FLAGS(0) && post_animation_landing {
        let landed: Vec<&DeferEntry> = entries
            .iter()
            .filter(|e| {
                !failed_window_ids.contains(&e.window_id)
                    && lands_synchronously(e, &async_deferrals.pending)
            })
            .collect();
        let nudge_targets: Vec<NudgeTarget> = landed
            .iter()
            .filter(|e| e.w > 1)
            .map(|e| NudgeTarget {
                window_id: e.window_id,
                hwnd: e.hwnd,
                x: e.x,
                y: e.y,
                w: e.w,
                h: e.h,
                min_size_flags: e.flags & SWP_NOSENDCHANGING,
            })
            .collect();
        let nudge_rejected =
            nudge_sticky_compositor_windows(&nudge_targets, &retry_state.pre_move_windows);
        surface_child::reseat_offset_surface_children(surface_reseat_parents(
            &landed,
            &retry_state.pre_move_windows,
            &nudge_rejected,
        ));
    }

    let submitted_outer_rects = if async_flag == SET_WINDOW_POS_FLAGS(0) {
        entries
            .iter()
            .filter(|entry| entry.visibility == Visibility::Visible)
            .map(|entry| {
                (
                    entry.window_id,
                    Rect::new(entry.x, entry.y, entry.w, entry.h),
                )
            })
            .collect()
    } else {
        HashMap::new()
    };
    let submitted_geometry: HashMap<_, _> = if async_flag == SET_WINDOW_POS_FLAGS(0) {
        entries
            .iter()
            .filter(|entry| {
                entry.visibility == Visibility::Visible
                    && submitted_window_ids.contains(&entry.window_id)
            })
            .map(|entry| {
                (
                    entry.window_id,
                    (Rect::new(entry.x, entry.y, entry.w, entry.h), entry.insets),
                )
            })
            .collect()
    } else {
        HashMap::new()
    };
    let landings = if async_flag == SET_WINDOW_POS_FLAGS(0) {
        let mut queued_recoveries = lock_queued_recoveries();
        let submissions = queued_recoveries.get_or_insert_with(HashMap::new);
        collect_placement_landings_with_recoveries(
            placements,
            LandingAttempt {
                submitted_geometry: &submitted_geometry,
                window_ids: &failed_window_ids,
                recovery_window_ids: &failed_recovery_window_ids,
            },
            &async_deferrals.pending,
            &async_recovery_window_ids,
            submissions,
            |window_id| {
                window_id_to_hwnd(window_id).ok().and_then(|hwnd| {
                    let mut rect = RECT::default();
                    unsafe { GetWindowRect(hwnd, &mut rect).ok() }.map(|_| (rect.left, rect.top))
                })
            },
            landing_readback,
        )
    } else {
        Vec::new()
    };
    if let Some(cache) = cache.as_deref_mut() {
        for landing in &landings {
            if landing.failed || landing.unreadable {
                cache.positions.remove(&landing.window_id);
            }
        }
    }

    tracing::debug!(
        "Applied {} placements ({} skipped unchanged), {} off-screen total",
        applied,
        skipped,
        offscreen_count,
    );

    Ok(ApplyPlacementsResult {
        width_violations: detection.width_violations,
        height_violations: detection.height_violations,
        maximized_skipped_window_ids,
        landings,
        submitted_outer_rects,
    })
}

#[derive(Default)]
struct LandingReadback {
    actual_visible_rect: Option<Rect>,
    actual_outer_rect: Option<Rect>,
    actual_visible_from_dwm: bool,
}

fn landing_readback(window_id: WindowId) -> LandingReadback {
    let visible = crate::window_query::get_window_visible_rect_with_source(window_id);
    let actual_outer_rect = crate::window_query::get_window_chrome_rect(window_id);
    LandingReadback {
        actual_visible_rect: visible.map(|(rect, _)| rect),
        actual_outer_rect,
        actual_visible_from_dwm: visible.is_some_and(|(_, from_dwm)| from_dwm),
    }
}

#[derive(Clone, Copy)]
struct LandingAttempt<'a> {
    submitted_geometry: &'a SubmittedGeometry,
    window_ids: &'a HashSet<u64>,
    recovery_window_ids: &'a HashSet<WindowId>,
}

type SubmittedGeometry = HashMap<WindowId, (Rect, (i32, i32, i32, i32))>;

fn collect_placement_landings_with_recoveries(
    placements: &[WindowPlacement],
    failures: LandingAttempt<'_>,
    pending_window_ids: &HashSet<WindowId>,
    unmeasured_window_ids: &HashSet<WindowId>,
    recoveries: &mut HashMap<WindowId, AsyncPositionSubmission>,
    mut current_position: impl FnMut(WindowId) -> Option<(i32, i32)>,
    mut measure: impl FnMut(WindowId) -> LandingReadback,
) -> Vec<PlacementLanding> {
    let now = std::time::Instant::now();
    let mut unmeasured_window_ids = unmeasured_window_ids.clone();
    unmeasured_window_ids.extend(failures.recovery_window_ids.iter().copied());
    for placement in placements {
        if !recoveries.contains_key(&placement.window_id) {
            continue;
        }
        if retain_pending_queued_recovery(
            recoveries,
            placement.window_id,
            current_position(placement.window_id),
            now,
        ) {
            unmeasured_window_ids.insert(placement.window_id);
        }
    }

    placements
        .iter()
        .map(|placement| {
            let queued_recovery = unmeasured_window_ids.contains(&placement.window_id);
            let unmeasured = pending_window_ids.contains(&placement.window_id) || queued_recovery;
            let LandingReadback {
                actual_visible_rect,
                actual_outer_rect,
                actual_visible_from_dwm,
            } = if unmeasured {
                LandingReadback::default()
            } else {
                measure(placement.window_id)
            };
            PlacementLanding {
                window_id: placement.window_id,
                requested_rect: placement.rect,
                requested_visibility: placement.visibility,
                failed: failures.recovery_window_ids.contains(&placement.window_id)
                    || (!queued_recovery && failures.window_ids.contains(&placement.window_id)),
                unreadable: unmeasured
                    || (actual_visible_rect.is_none() && actual_outer_rect.is_none()),
                measurement_deferred: unmeasured,
                actual_visible_rect,
                actual_outer_rect,
                actual_visible_from_dwm,
                submitted_outer_rect: failures
                    .submitted_geometry
                    .get(&placement.window_id)
                    .map(|(rect, _)| *rect),
                used_frame_insets: failures
                    .submitted_geometry
                    .get(&placement.window_id)
                    .map(|(_, insets)| *insets),
            }
        })
        .collect()
}

/// Read GWL_STYLE for a managed HWND. Used as physical-observation context, not
/// as a placement policy.
pub fn get_window_style_bits(window_id: WindowId) -> Option<u32> {
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongW, GWL_STYLE};
    let hwnd = window_id_to_hwnd(window_id).ok()?;
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return None;
        }
        Some(GetWindowLongW(hwnd, GWL_STYLE) as u32)
    }
}

fn recovery_flags(async_flag: SET_WINDOW_POS_FLAGS, pending: bool) -> SET_WINDOW_POS_FLAGS {
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | async_flag;
    if async_flag == SET_WINDOW_POS_FLAGS(0) && pending {
        flags | SWP_ASYNCWINDOWPOS
    } else {
        flags
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParkedRecoveryOutcome {
    NotAttempted,
    Succeeded,
    Failed,
}

fn recover_placement_parked<F>(
    window_id: WindowId,
    async_flag: SET_WINDOW_POS_FLAGS,
    pending: bool,
    position: F,
) -> ParkedRecoveryOutcome
where
    F: FnOnce(SET_WINDOW_POS_FLAGS) -> bool,
{
    if !is_placement_parked(window_id) {
        return ParkedRecoveryOutcome::NotAttempted;
    }
    let flags = recovery_flags(async_flag, pending);
    if !position(flags) {
        return ParkedRecoveryOutcome::Failed;
    }
    let released = {
        let mut cloaked = lock_cloaked();
        cloaked.as_mut().is_some_and(|set| set.remove(&window_id))
    };
    if released {
        apply_cloak_state(window_id);
        ParkedRecoveryOutcome::Succeeded
    } else {
        ParkedRecoveryOutcome::NotAttempted
    }
}

fn skip_visible_tiled_maximized(
    placement: &WindowPlacement,
    is_zoomed: bool,
    cache: Option<&mut PlacementCache>,
    async_flag: SET_WINDOW_POS_FLAGS,
    owner_pending: bool,
    async_recovery: &mut bool,
    failed_recovery: &mut bool,
) -> bool {
    let skip = placement.visibility == Visibility::Visible
        && placement.column_index != usize::MAX
        && is_zoomed;
    if skip {
        let generation = cache
            .as_ref()
            .and_then(|cache| cache.mover_generations.get(&placement.window_id).copied());
        if let Some(cache) = cache {
            cache.positions.remove(&placement.window_id);
        }
        // Skipped entries never reach `uncloak_becoming_visible` or
        // `sync_cloak_state`, so a window held in `GLOBAL_CLOAKED` from an
        // earlier off-screen placement would stay cloaked while visible in
        // the layout. Return a placement-parked maximized HWND before
        // releasing that cloak. SWP_NOSIZE deliberately preserves maximized
        // dimensions and does not restore ordinary visible maximized windows.
        let pending = is_placement_parked(placement.window_id)
            && (mover::is_marked(placement.window_id)
                || owner_pending
                || (async_flag == SET_WINDOW_POS_FLAGS(0)
                    && pending_async_position(placement.window_id)));
        let mut origin = None;
        let recovery =
            recover_placement_parked(placement.window_id, async_flag, pending, |flags| {
                let Ok(hwnd) = window_id_to_hwnd(placement.window_id) else {
                    return false;
                };
                let frame_refresh = crate::window_style::frame_refresh(placement.window_id, hwnd);
                let flags = if frame_refresh.is_some() {
                    flags | SWP_FRAMECHANGED
                } else {
                    flags
                };
                if mover::is_marked(placement.window_id) {
                    let mut entry = DeferEntry::position_only(
                        hwnd,
                        placement.window_id,
                        placement.rect.x,
                        placement.rect.y,
                        flags,
                    );
                    entry.frame_refresh = frame_refresh;
                    if async_flag.contains(SWP_ASYNCWINDOWPOS) {
                        mover::submit(&entry, generation);
                        return true;
                    }
                    return mover::seal(&entry);
                }
                origin = observed_async_position(hwnd);
                crate::window_ops::record_set_window_pos("placement::recover_parked", hwnd, flags);
                let success = unsafe {
                    SetWindowPos(hwnd, None, placement.rect.x, placement.rect.y, 0, 0, flags)
                        .is_ok()
                };
                if success {
                    if let Some(mark) = frame_refresh {
                        clear_frame_refresh_at_target(
                            placement.window_id,
                            hwnd,
                            mark,
                            Rect::new(placement.rect.x, placement.rect.y, 0, 0),
                            flags,
                        );
                    }
                }
                success
            });
        *async_recovery = recovery == ParkedRecoveryOutcome::Succeeded && pending;
        *failed_recovery = recovery == ParkedRecoveryOutcome::Failed;
        if *async_recovery && !mover::is_marked(placement.window_id) {
            record_queued_recovery(placement.window_id, placement.rect.x, placement.rect.y);
            if owner_pending {
                record_async_coordinates(
                    placement.window_id,
                    placement.rect.x,
                    placement.rect.y,
                    None,
                    false,
                    origin,
                );
            }
        }
    }
    skip
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OffscreenRecord {
    rect: Rect,
    visibility: Visibility,
    insets: (i32, i32, i32, i32),
    high_contrast: bool,
}

static OFFSCREEN_PLACEMENTS: std::sync::LazyLock<Mutex<HashMap<WindowId, OffscreenRecord>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn forget_offscreen_placement(window_id: WindowId) {
    if let Ok(mut records) = OFFSCREEN_PLACEMENTS.lock() {
        records.remove(&window_id);
    }
}

pub fn offscreen_placement_matches(window_id: WindowId) -> Option<bool> {
    let expected = OFFSCREEN_PLACEMENTS.lock().ok()?.get(&window_id)?.rect;
    crate::get_window_chrome_rect(window_id).map(|actual| actual == expected)
}

fn cached_insets_without_query(
    window_id: WindowId,
    local_cache: Option<&PlacementCache>,
) -> Option<(i32, i32, i32, i32)> {
    if let Some(cached) = local_cache.and_then(|cache| cache.insets.get(&window_id).copied()) {
        return Some(cached);
    }
    GLOBAL_INSET_CACHE
        .lock()
        .ok()
        .and_then(|global| global.as_ref().and_then(|map| map.get(&window_id).copied()))
}

fn can_pin_existing_offscreen_position(
    placement: &WindowPlacement,
    cache: Option<&PlacementCache>,
    high_contrast: bool,
    allow_offscreen_pin: bool,
    force_positioning: bool,
    owner_deferrals: &OwnerDeferrals,
    monitor_rects: &[Rect],
) -> bool {
    if !allow_offscreen_pin
        || force_positioning
        || placement.visibility == Visibility::Visible
        || placement.rect.width <= 0
        || placement.rect.height <= 0
        || crate::is_move_offscreen_sentinel_rect(&placement.rect)
        || monitor_rects.is_empty()
        || !is_placement_parked(placement.window_id)
        || mover::is_marked(placement.window_id)
        || owner_deferrals.pending.contains(&placement.window_id)
    {
        return false;
    }
    let Some(recorded) = OFFSCREEN_PLACEMENTS
        .lock()
        .ok()
        .and_then(|records| records.get(&placement.window_id).copied())
    else {
        return false;
    };
    if recorded.visibility != placement.visibility
        || recorded.high_contrast != high_contrast
        || crate::is_move_offscreen_sentinel_rect(&recorded.rect)
    {
        return false;
    }
    if !high_contrast {
        let cached_insets = cached_insets_without_query(placement.window_id, cache);
        if cached_insets.is_some_and(|insets| insets != recorded.insets) {
            return false;
        }
        // A missing cache entry may mean the recorded insets came from a failed query.
        if cached_insets.is_none()
            && get_window_frame_insets(placement.window_id) != Some(recorded.insets)
        {
            return false;
        }
    }
    let target_frame_rect =
        visible_rect_to_frame_rect(placement.rect, recorded.insets, high_contrast);
    if recorded.rect.y != target_frame_rect.y {
        return false;
    }
    if crate::get_window_chrome_rect(placement.window_id) != Some(recorded.rect) {
        return false;
    }
    let visible_actual = frame_rect_to_visible_rect(recorded.rect, recorded.insets, high_contrast);
    let clearance_rect = if visible_actual.width > 0 && visible_actual.height > 0 {
        visible_actual
    } else {
        recorded.rect
    };
    if monitor_rects
        .iter()
        .any(|monitor| clearance_rect.intersects(monitor))
    {
        return false;
    }
    let async_guard = lock_async_positions();
    let submission = async_guard
        .as_ref()
        .and_then(|submissions| submissions.get(&placement.window_id))
        .copied();
    drop(async_guard);
    match (cache.is_some(), submission) {
        (_, None) => true,
        (true, Some(sub)) => {
            !sub.wait_for_owner
                && sub.size.is_none()
                && (sub.x, sub.y) == (recorded.rect.x, recorded.rect.y)
        }
        (false, Some(_)) => false,
    }
}

/// Resolve a position-only placement without exposing extra app-owned width
/// on a monitor that the requested slot did not already overlap.
fn offscreen_frame_origin(
    placement: &WindowPlacement,
    frame_rect: Rect,
    actual_size: (i32, i32),
    monitor_rects: &[Rect],
) -> (i32, i32) {
    if placement.visibility != Visibility::Visible
        && ((placement.rect.width == 0 && placement.rect.height == 0)
            || crate::is_move_offscreen_sentinel_rect(&placement.rect))
    {
        // Sentinel parking is already in outer-frame space, not visible-frame space.
        return (placement.rect.x, placement.rect.y);
    }
    if placement.visibility != Visibility::OffScreenLeft || actual_size.0 <= frame_rect.width {
        return (frame_rect.x, frame_rect.y);
    }
    let x = frame_rect
        .x
        .saturating_sub(actual_size.0 - frame_rect.width);
    let footprint = Rect::new(x, frame_rect.y, actual_size.0, actual_size.1);
    if monitor_rects.is_empty()
        || monitor_rects
            .iter()
            .any(|monitor| footprint.intersects(monitor) && !frame_rect.intersects(monitor))
    {
        let sentinel = crate::MOVE_OFFSCREEN_SENTINEL_COORD;
        let park_x = monitor_rects
            .iter()
            .map(|monitor| monitor.x.saturating_sub(actual_size.0))
            .min()
            .unwrap_or(sentinel)
            .min(sentinel);
        let park_y = monitor_rects
            .iter()
            .map(|monitor| monitor.y.saturating_sub(actual_size.1))
            .min()
            .unwrap_or(sentinel)
            .min(sentinel);
        (park_x, park_y)
    } else {
        (x, frame_rect.y)
    }
}

fn has_async_position(window_id: WindowId) -> bool {
    lock_async_positions()
        .as_ref()
        .is_some_and(|submissions| submissions.contains_key(&window_id))
}

fn cached_position_matches(
    cache: &PlacementCache,
    placement: &WindowPlacement,
    is_zoomed: bool,
    owner_deferrals: &OwnerDeferrals,
) -> bool {
    let Some(cached) = cache.positions.get(&placement.window_id).copied() else {
        return false;
    };
    if cached.rect != placement.rect || cached.visibility != placement.visibility {
        return false;
    }
    match cached.verify_outer_rect {
        None => true,
        Some(expected_outer) => {
            placement.visibility == Visibility::Visible
                && !is_zoomed
                && !is_placement_parked(placement.window_id)
                && !mover::is_marked(placement.window_id)
                && !owner_deferrals.pending.contains(&placement.window_id)
                && !has_async_position(placement.window_id)
                && crate::get_window_chrome_rect(placement.window_id) == Some(expected_outer)
        }
    }
}

struct BuiltDeferEntries {
    entries: Vec<DeferEntry>,
    skipped: u32,
    maximized_skipped_window_ids: Vec<WindowId>,
    async_recovery_window_ids: HashSet<WindowId>,
    failed_recovery_window_ids: HashSet<WindowId>,
    pinned_offscreen_window_ids: HashSet<WindowId>,
    inert_skipped_window_ids: HashSet<WindowId>,
    inert_offscreen_window_ids: HashSet<WindowId>,
}

#[allow(clippy::too_many_arguments)]
fn can_skip_inert_entrant(
    placement: &WindowPlacement,
    is_zoomed: bool,
    cache: Option<&PlacementCache>,
    high_contrast: bool,
    force_positioning: bool,
    owner_deferrals: &OwnerDeferrals,
    monitor_rects: &[Rect],
    inert_entrants: &HashSet<WindowId>,
) -> bool {
    if force_positioning
        || cache.is_none()
        || !inert_entrants.contains(&placement.window_id)
        || monitor_rects.is_empty()
        || mover::is_marked(placement.window_id)
        || owner_deferrals.pending.contains(&placement.window_id)
        || is_zoomed
    {
        return false;
    }
    let Some(actual) = crate::get_window_chrome_rect(placement.window_id) else {
        return false;
    };
    let insets = cached_insets_without_query(placement.window_id, cache).unwrap_or((0, 0, 0, 0));
    let visible_actual = frame_rect_to_visible_rect(actual, insets, high_contrast);
    let clearance_rect = if visible_actual.width > 0 && visible_actual.height > 0 {
        visible_actual
    } else {
        actual
    };
    !monitor_rects
        .iter()
        .any(|monitor| clearance_rect.intersects(monitor))
}

#[allow(clippy::too_many_arguments)]
fn build_defer_entries(
    placements: &[WindowPlacement],
    cache: &mut Option<&mut PlacementCache>,
    async_flag: SET_WINDOW_POS_FLAGS,
    high_contrast: bool,
    allow_offscreen_pin: bool,
    force_positioning: bool,
    owner_deferrals: &OwnerDeferrals,
    config: &PlatformConfig,
    inert_entrants: &HashSet<WindowId>,
) -> BuiltDeferEntries {
    let monitor_rects = config.monitor_rects.as_slice();
    let mut skipped = 0u32;
    let mut entries: Vec<DeferEntry> = Vec::with_capacity(placements.len());
    let mut maximized_skipped_window_ids = Vec::new();
    let mut async_recovery_window_ids = HashSet::new();
    let mut failed_recovery_window_ids = HashSet::new();
    let mut pinned_offscreen_window_ids = HashSet::new();
    let mut inert_skipped_window_ids = HashSet::new();
    let mut inert_offscreen_window_ids = HashSet::new();

    for placement in placements {
        let Ok(hwnd) = window_id_to_hwnd(placement.window_id) else {
            continue;
        };
        let is_zoomed = unsafe {
            if !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() {
                continue;
            }
            IsZoomed(hwnd).as_bool()
        };
        if can_skip_inert_entrant(
            placement,
            is_zoomed,
            cache.as_deref(),
            high_contrast,
            force_positioning,
            owner_deferrals,
            monitor_rects,
            inert_entrants,
        ) {
            skipped += 1;
            inert_skipped_window_ids.insert(placement.window_id);
            if placement.visibility != Visibility::Visible {
                inert_offscreen_window_ids.insert(placement.window_id);
            }
            continue;
        }
        let mut async_recovery = false;
        let mut failed_recovery = false;
        if skip_visible_tiled_maximized(
            placement,
            is_zoomed,
            cache.as_deref_mut(),
            async_flag,
            owner_deferrals.pending.contains(&placement.window_id),
            &mut async_recovery,
            &mut failed_recovery,
        ) {
            maximized_skipped_window_ids.push(placement.window_id);
            if async_recovery {
                async_recovery_window_ids.insert(placement.window_id);
            }
            if failed_recovery {
                failed_recovery_window_ids.insert(placement.window_id);
            }
            continue;
        }
        let frame_refresh = (placement.visibility == Visibility::Visible)
            .then(|| crate::window_style::frame_refresh(placement.window_id, hwnd))
            .flatten();
        if !force_positioning
            && frame_refresh.is_none()
            && cache.as_deref().is_some_and(|cache| {
                cached_position_matches(cache, placement, is_zoomed, owner_deferrals)
            })
        {
            skipped += 1;
            continue;
        }
        if can_pin_existing_offscreen_position(
            placement,
            cache.as_deref(),
            high_contrast,
            allow_offscreen_pin,
            force_positioning,
            owner_deferrals,
            monitor_rects,
        ) {
            skipped += 1;
            pinned_offscreen_window_ids.insert(placement.window_id);
            continue;
        }

        let resolved = if high_contrast {
            ResolvedInsets {
                insets: (0, 0, 0, 0),
                source: InsetSource::Fresh,
                generation: inset_cache_generation(),
            }
        } else {
            cached_border_insets(hwnd, placement.window_id, cache.as_deref())
        };
        let ResolvedInsets {
            insets,
            source: inset_source,
            generation: inset_generation,
        } = resolved;
        let frame_rect = visible_rect_to_frame_rect(placement.rect, insets, high_contrast);

        if placement.visibility == Visibility::Visible {
            let mut flags = SWP_NOZORDER | SWP_NOACTIVATE | async_flag;
            // Only send SWP_FRAMECHANGED (expensive WM_NCCALCSIZE) on first
            // frame or landing pass — not every animation frame.
            let needs_frame_changed = cache
                .as_ref()
                .is_none_or(|cache| !cache.positions.contains_key(&placement.window_id));
            if needs_frame_changed || frame_refresh.is_some() {
                flags |= SWP_FRAMECHANGED;
            }
            // Without WM_WINDOWPOSCHANGING the app cannot clamp the size to its minimum.
            if config.ignore_min_size.contains(&placement.window_id) {
                flags |= SWP_NOSENDCHANGING;
            }
            entries.push(DeferEntry {
                hwnd,
                window_id: placement.window_id,
                x: frame_rect.x,
                y: frame_rect.y,
                w: frame_rect.width,
                h: frame_rect.height,
                layout_w: placement.rect.width,
                layout_h: placement.rect.height,
                layout_y: placement.rect.y,
                insets,
                inset_source,
                inset_generation,
                visibility: placement.visibility,
                flags,
                column_index: placement.column_index,
                offscreen_rect: None,
                frame_refresh,
                identity: None,
            });
        } else {
            // SWP_NOSIZE avoids resize side-effects; SetWindowPos ignores w/h.
            // Zero-size hidden-tab placeholders are outer-frame origins, not
            // visible-rect requests: applying insets would make the parked
            // position depend on whether the inset cache is warm after restart.
            let zero_size_hidden_tab = placement.rect.width == 0 && placement.rect.height == 0;
            let actual_rect = crate::get_window_chrome_rect(placement.window_id);
            let actual_size = actual_rect
                .map(|rect| (rect.width, rect.height))
                .unwrap_or((frame_rect.width, frame_rect.height));
            let (mut x, y) =
                offscreen_frame_origin(placement, frame_rect, actual_size, monitor_rects);
            if zero_size_hidden_tab
                && !crate::is_move_offscreen_sentinel_rect(&placement.rect)
                && crate::is_window_maximized(placement.window_id)
            {
                x = x.saturating_sub(actual_size.0);
            }
            let w = if zero_size_hidden_tab {
                0
            } else {
                frame_rect.width
            };
            entries.push(DeferEntry {
                hwnd,
                window_id: placement.window_id,
                x,
                y,
                w,
                h: 0,
                layout_w: placement.rect.width,
                layout_h: placement.rect.height,
                layout_y: placement.rect.y,
                insets,
                inset_source,
                inset_generation,
                visibility: placement.visibility,
                flags: SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | async_flag,
                column_index: placement.column_index,
                offscreen_rect: actual_rect.map(|rect| Rect::new(x, y, rect.width, rect.height)),
                frame_refresh: None,
                identity: None,
            });
        }
    }

    BuiltDeferEntries {
        entries,
        skipped,
        maximized_skipped_window_ids,
        async_recovery_window_ids,
        failed_recovery_window_ids,
        pinned_offscreen_window_ids,
        inert_skipped_window_ids,
        inert_offscreen_window_ids,
    }
}

fn uncloak_becoming_visible(entries: &[DeferEntry]) {
    let to_consider: Vec<WindowId> = {
        let mut cloaked = lock_cloaked();
        if let Some(ref mut set) = *cloaked {
            entries
                .iter()
                .filter(|e| e.visibility == Visibility::Visible && set.remove(&e.window_id))
                .map(|e| e.window_id)
                .collect()
        } else {
            Vec::new()
        }
    };
    for wid in to_consider {
        apply_cloak_state(wid);
    }
}

#[derive(Default)]
struct OwnerDeferrals {
    pending: HashSet<WindowId>,
    wait_for_owner: HashSet<WindowId>,
    unresponsive: HashSet<WindowId>,
}

/// Give the submitted visible animation moves one shared two-60-Hz-frame budget.
/// Observation only: the normal pending filter must still handle timeouts and
/// retire submissions, preserving owner-wait and never-applied-move detection.
pub fn wait_for_animation_positions(
    placements: &[WindowPlacement],
    should_cancel: impl Fn() -> bool,
) {
    use std::time::{Duration, Instant};

    let deadline = Instant::now() + Duration::from_millis(33);
    if should_cancel() {
        return;
    }
    let owner_deferrals = probe_placement_owners(placements, false);
    loop {
        if should_cancel() || Instant::now() >= deadline {
            return;
        }
        let snapshots: Vec<_> = {
            let guard = lock_async_positions();
            placements
                .iter()
                .filter(|placement| placement.visibility == Visibility::Visible)
                .filter_map(|placement| {
                    let id = placement.window_id;
                    let submission = guard.as_ref()?.get(&id).copied()?;
                    (!submission.wait_for_owner
                        && !owner_deferrals.pending.contains(&id)
                        && !owner_deferrals.unresponsive.contains(&id))
                    .then_some((id, submission))
                })
                .collect()
        };
        let pending = snapshots.into_iter().any(|(id, submission)| {
            if should_cancel()
                || Instant::now() >= deadline
                || mover::is_marked(id)
                || is_placement_parked(id)
                || crate::is_move_offscreen_sentinel_position(submission.x, submission.y)
            {
                return false;
            }
            let Ok(hwnd) = window_id_to_hwnd(id) else {
                return false;
            };
            if unsafe { !IsWindow(Some(hwnd)).as_bool() || IsIconic(hwnd).as_bool() } {
                return false;
            }
            let owner_thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
            let owner_deferred = PLACEMENT_OWNER_ANSWERS
                .lock()
                .unwrap_or_else(crate::recover_poisoned_mutex)
                .as_ref()
                .and_then(|answers| answers.get(&owner_thread))
                .is_some_and(|answer| {
                    answer.probed_at.elapsed() < RESPONSIVE_OWNER_DRAIN_WAIT
                        && answer.answered != Some(true)
                });
            if owner_deferred {
                return false;
            }
            // Never run the potentially 50-ms WM_NULL probe inside this budget.
            async_position_state(submission, observed_async_position(hwnd), Instant::now())
                == AsyncPositionState::Pending
        });
        if !pending {
            return;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
}

pub(crate) fn placement_owner_answers(hwnd: HWND, timeout_ms: u32) -> bool {
    crate::window_ops::record_send_message_timeout("placement::owner_answers_probe", hwnd);
    unsafe {
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            timeout_ms,
            None,
        )
        .0 != 0
    }
}

#[derive(Clone, Copy)]
struct PlacementOwnerAnswer {
    probed_at: std::time::Instant,
    answered: Option<bool>,
}

static PLACEMENT_OWNER_ANSWERS: Mutex<Option<HashMap<u32, PlacementOwnerAnswer>>> =
    Mutex::new(None);

fn cached_placement_owner_answer(hwnd: HWND) -> bool {
    let owner_thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
    let now = std::time::Instant::now();
    {
        let mut guard = PLACEMENT_OWNER_ANSWERS
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let answers = guard.get_or_insert_with(HashMap::new);
        answers.retain(|_, answer| {
            now.saturating_duration_since(answer.probed_at) < RESPONSIVE_OWNER_DRAIN_WAIT
        });
        if let Some(answer) = answers.get(&owner_thread) {
            return answer.answered.unwrap_or(false);
        }
        answers.insert(
            owner_thread,
            PlacementOwnerAnswer {
                probed_at: now,
                answered: None,
            },
        );
    }
    let answered = placement_owner_answers(hwnd, 50);
    if let Some(answer) = PLACEMENT_OWNER_ANSWERS
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
        .as_mut()
        .and_then(|answers| answers.get_mut(&owner_thread))
        .filter(|answer| answer.probed_at == now)
    {
        answer.answered = Some(answered);
    }
    answered
}

fn clear_owner_wait(submission: &mut AsyncPositionSubmission, now: std::time::Instant) {
    submission.wait_for_owner = false;
    submission.first_submitted = now;
    submission.last_submitted = now;
}

fn probe_placement_owners(placements: &[WindowPlacement], probe_owners: bool) -> OwnerDeferrals {
    let marked: HashSet<_> = lock_async_positions()
        .as_ref()
        .map(|submissions| {
            submissions
                .iter()
                .filter_map(|(&window_id, submission)| {
                    submission.wait_for_owner.then_some(window_id)
                })
                .collect()
        })
        .unwrap_or_default();
    let mut deferrals = OwnerDeferrals::default();
    let mut owner_answers = HashMap::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let placed: HashSet<_> = placements
        .iter()
        .map(|placement| placement.window_id)
        .collect();
    let omitted = marked
        .iter()
        .copied()
        .filter(|window_id| probe_owners && !placed.contains(window_id));
    for window_id in placements
        .iter()
        .map(|placement| placement.window_id)
        .chain(omitted)
    {
        if mover::is_marked(window_id) {
            continue;
        }
        let was_marked = marked.contains(&window_id);
        if was_marked {
            deferrals.pending.insert(window_id);
        }
        if !probe_owners {
            continue;
        }
        let Ok(hwnd) = window_id_to_hwnd(window_id) else {
            continue;
        };
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            clear_async_position(window_id);
            deferrals.pending.remove(&window_id);
            continue;
        }
        if unsafe { IsIconic(hwnd).as_bool() } {
            continue;
        }
        let owner_thread = unsafe { GetWindowThreadProcessId(hwnd, None) };
        let answered = *owner_answers.entry(owner_thread).or_insert_with(|| {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let timeout_ms = remaining.as_millis().min(100) as u32;
            if timeout_ms == 0 {
                return None;
            }
            Some(placement_owner_answers(hwnd, timeout_ms))
        });
        if answered == Some(true) {
            if was_marked {
                if let Some(submission) = lock_async_positions()
                    .as_mut()
                    .and_then(|submissions| submissions.get_mut(&window_id))
                {
                    clear_owner_wait(submission, std::time::Instant::now());
                }
            }
        } else {
            deferrals.pending.insert(window_id);
            deferrals.wait_for_owner.insert(window_id);
            // Set wait_for_owner now so pending_async_entries won't probe the same
            // pre-existing animation record a second time in this pass.
            if let Some(submission) = lock_async_positions()
                .as_mut()
                .and_then(|submissions| submissions.get_mut(&window_id))
            {
                submission.wait_for_owner = true;
            }
            if answered == Some(false) {
                deferrals.unresponsive.insert(window_id);
            }
        }
    }
    deferrals
}

#[cfg(test)]
fn position_entries(entries: &[DeferEntry], post_animation_landing: bool) -> (u32, HashSet<u64>) {
    let pending = pending_async_entries(
        entries,
        entries
            .iter()
            .all(|entry| !entry.flags.contains(SWP_ASYNCWINDOWPOS)),
    );
    let mut queued_endpoints = HashMap::new();
    let (applied, failures, _) = position_entries_for_pending(
        entries,
        post_animation_landing,
        &pending,
        &mut queued_endpoints,
        &mover::generations(),
        true,
    );
    (applied, failures)
}

fn position_entries_for_pending(
    entries: &[DeferEntry],
    post_animation_landing: bool,
    pending: &AsyncPositionDeferrals,
    queued_endpoints: &mut HashMap<WindowId, (i32, i32, i32, i32)>,
    frame_generations: &HashMap<WindowId, u64>,
    track_submissions: bool,
) -> (u32, HashSet<u64>, HashSet<WindowId>) {
    position_entries_with_pending(
        entries,
        post_animation_landing,
        pending,
        queued_endpoints,
        frame_generations,
        track_submissions,
        |entry| unsafe {
            let flags = (if entry.frame_refresh.is_some() {
                entry.flags
            } else {
                entry.flags & !SWP_FRAMECHANGED
            }) | SWP_ASYNCWINDOWPOS;
            crate::window_ops::record_set_window_pos(
                "placement::queue_endpoint",
                entry.hwnd,
                flags,
            );
            SetWindowPos(entry.hwnd, None, entry.x, entry.y, entry.w, entry.h, flags)
        },
        position_entries_batch,
    )
}

#[cfg(test)]
fn position_entries_with<Q, P>(
    entries: &[DeferEntry],
    post_animation_landing: bool,
    queue_endpoint: Q,
    position_batch: P,
) -> (u32, HashSet<u64>)
where
    Q: FnMut(&DeferEntry) -> windows::core::Result<()>,
    P: FnOnce(&[DeferEntry]) -> HashSet<u64>,
{
    let mut queued_endpoints = HashMap::new();
    let (applied, failures, _) = position_entries_with_pending(
        entries,
        post_animation_landing,
        &AsyncPositionDeferrals::default(),
        &mut queued_endpoints,
        &mover::generations(),
        true,
        queue_endpoint,
        position_batch,
    );
    (applied, failures)
}

#[allow(clippy::too_many_arguments)]
fn position_entries_with_pending<Q, P>(
    entries: &[DeferEntry],
    post_animation_landing: bool,
    deferrals: &AsyncPositionDeferrals,
    queued_endpoints: &mut HashMap<WindowId, (i32, i32, i32, i32)>,
    frame_generations: &HashMap<WindowId, u64>,
    track_submissions: bool,
    mut queue_endpoint: Q,
    position_batch: P,
) -> (u32, HashSet<u64>, HashSet<WindowId>)
where
    Q: FnMut(&DeferEntry) -> windows::core::Result<()>,
    P: FnOnce(&[DeferEntry]) -> HashSet<u64>,
{
    let mut failures = HashSet::new();
    let mut submitted_window_ids = HashSet::new();
    for entry in entries {
        if mover::is_marked(entry.window_id) {
            if entry.flags.contains(SWP_ASYNCWINDOWPOS) {
                mover::submit(entry, frame_generations.get(&entry.window_id).copied());
            }
            continue;
        }
        let endpoint_target = (entry.x, entry.y, entry.w, entry.h);
        if !(post_animation_landing
            || deferrals.pending.contains(&entry.window_id)
            || deferrals.probe_expired.contains(&entry.window_id))
            || (entry.frame_refresh.is_none()
                && queued_endpoints.get(&entry.window_id) == Some(&endpoint_target))
        {
            continue;
        }
        let origin = observed_async_position(entry.hwnd);
        if let Err(error) = queue_endpoint(entry) {
            tracing::warn!(window_id = entry.window_id, %error, "Could not queue animation endpoint");
            failures.insert(entry.window_id);
        } else {
            if track_submissions {
                submitted_window_ids.insert(entry.window_id);
            }
            queued_endpoints.insert(entry.window_id, endpoint_target);
            record_async_position(entry, origin);
        }
    }

    // A pending owner-thread move must not be overtaken by this pass's synchronous batch.
    let synchronous_entries: Vec<_> = entries
        .iter()
        .filter(|entry| {
            !deferrals.pending.contains(&entry.window_id) && !mover::is_marked(entry.window_id)
        })
        .cloned()
        .collect();
    let origins: Vec<_> = synchronous_entries
        .iter()
        .map(|entry| {
            if entry.flags.contains(SWP_ASYNCWINDOWPOS) {
                observed_async_position(entry.hwnd)
            } else {
                None
            }
        })
        .collect();
    for entry in &synchronous_entries {
        if !entry.flags.contains(SWP_ASYNCWINDOWPOS)
            && (post_animation_landing || deferrals.probe_expired.contains(&entry.window_id))
        {
            note_synchronous_move(entry.window_id);
        }
    }
    if track_submissions {
        submitted_window_ids.extend(synchronous_entries.iter().map(|entry| entry.window_id));
    }
    let batch_failures = position_batch(&synchronous_entries);
    for (entry, origin) in synchronous_entries.iter().zip(origins) {
        if batch_failures.contains(&entry.window_id) {
            continue;
        }
        entry.clear_frame_refresh();
        if entry.flags.contains(SWP_ASYNCWINDOWPOS) {
            record_async_position(entry, origin);
        } else if !post_animation_landing && !deferrals.probe_expired.contains(&entry.window_id) {
            clear_async_position(entry.window_id);
        }
    }
    failures.extend(batch_failures);
    (
        (entries.len() - failures.len()) as u32,
        failures,
        submitted_window_ids,
    )
}

#[derive(Default)]
struct AsyncPositionDeferrals {
    pending: HashSet<WindowId>,
    probe_expired: HashSet<WindowId>,
}

fn pending_async_entries(entries: &[DeferEntry], probe_owners: bool) -> AsyncPositionDeferrals {
    let mut deferrals = AsyncPositionDeferrals::default();
    let snapshots: Vec<_> = {
        let guard = lock_async_positions();
        entries
            .iter()
            .map(|entry| {
                let submission = guard
                    .as_ref()
                    .and_then(|submissions| submissions.get(&entry.window_id))
                    .copied();
                (entry.window_id, entry.hwnd, submission)
            })
            .collect()
    };
    let states: Vec<_> = snapshots
        .into_iter()
        .map(|(window_id, hwnd, submission)| {
            let state = submission.map_or(AsyncPositionState::Pending, |submission| {
                let observed = observed_async_position(hwnd);
                if mover::is_marked(window_id) {
                    AsyncPositionState::ProbeExpired {
                        never_applied: true,
                    }
                } else {
                    async_position_state_with_owner_probe(
                        submission,
                        observed,
                        std::time::Instant::now(),
                        probe_owners.then_some(hwnd),
                    )
                }
            });
            (window_id, submission, state)
        })
        .collect();
    let mut guard = lock_async_positions();
    if let Some(submissions) = guard.as_mut() {
        for (window_id, snapshot, state) in states {
            let Some(current) = submissions.get(&window_id) else {
                continue;
            };
            if Some(*current) != snapshot {
                deferrals.pending.insert(window_id);
                continue;
            }
            match state {
                AsyncPositionState::Drained => {
                    credit_applied_queued_move(window_id, *current);
                    submissions.remove(&window_id);
                }
                AsyncPositionState::Pending => {
                    deferrals.pending.insert(window_id);
                }
                AsyncPositionState::ProbeExpired { never_applied } => {
                    if never_applied && !take_applied_queued_move(window_id) {
                        mover::mark(window_id);
                    }
                    submissions.remove(&window_id);
                    deferrals.probe_expired.insert(window_id);
                }
                AsyncPositionState::Expired => {
                    submissions.remove(&window_id);
                }
            }
        }
    }
    drop(guard);
    // The records went under the lock; clearing positions here could drop a newer queued move.
    for window_id in &deferrals.probe_expired {
        clear_queued_recovery(*window_id);
    }
    for entry in entries {
        if !entry.flags.contains(SWP_ASYNCWINDOWPOS) && mover::seal(entry) {
            deferrals.pending.insert(entry.window_id);
        }
    }
    deferrals
}

pub(crate) fn observed_async_position(hwnd: HWND) -> Option<(i32, i32)> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect).ok()? };
    Some((rect.left, rect.top))
}

pub(crate) fn note_synchronous_move(window_id: WindowId) {
    if let Some(submission) = lock_async_positions()
        .as_mut()
        .and_then(|submissions| submissions.get_mut(&window_id))
    {
        // Flag before moving: an observer can retire the record as soon as the window lands.
        submission.synchronous = true;
    }
}

fn record_async_position(entry: &DeferEntry, origin: Option<(i32, i32)>) {
    let size = (!entry.flags.contains(SWP_NOSIZE)).then_some((entry.w, entry.h));
    record_async_coordinates(entry.window_id, entry.x, entry.y, size, false, origin);
}

pub(crate) fn record_queued_owner_position(
    window_id: WindowId,
    x: i32,
    y: i32,
    origin: Option<(i32, i32)>,
) {
    record_async_coordinates(window_id, x, y, None, true, origin);
}

pub(crate) fn record_queued_owner_rect(
    window_id: WindowId,
    rect: &Rect,
    origin: Option<(i32, i32)>,
) {
    record_async_coordinates(
        window_id,
        rect.x,
        rect.y,
        Some((rect.width, rect.height)),
        true,
        origin,
    );
}

fn record_async_coordinates(
    window_id: WindowId,
    x: i32,
    y: i32,
    size: Option<(i32, i32)>,
    wait_for_owner: bool,
    origin: Option<(i32, i32)>,
) {
    if mover::is_marked(window_id) {
        return;
    }
    let now = std::time::Instant::now();
    let mut guard = lock_async_positions();
    let submissions = guard.get_or_insert_with(HashMap::new);
    let previous = submissions.get(&window_id).copied().filter(|previous| {
        if previous.wait_for_owner
            || now.saturating_duration_since(previous.first_submitted)
                < ASYNC_POSITION_PENDING_LIMIT
        {
            return true;
        }
        if origin == Some((previous.x, previous.y)) {
            credit_applied_queued_move(window_id, *previous);
        }
        false
    });
    let mut next = async_position_submission(previous, (x, y), now);
    if previous.is_none() {
        next.origin = origin;
    }
    next.size = size.or(next.size);
    next.wait_for_owner |= wait_for_owner;
    submissions.insert(window_id, next);
}

fn async_position_submission(
    previous: Option<AsyncPositionSubmission>,
    position: (i32, i32),
    now: std::time::Instant,
) -> AsyncPositionSubmission {
    match previous {
        Some(previous) => AsyncPositionSubmission {
            x: position.0,
            y: position.1,
            first_submitted: previous.first_submitted,
            last_submitted: now,
            size: previous.size,
            wait_for_owner: previous.wait_for_owner,
            origin: previous.origin,
            synchronous: previous.synchronous,
        },
        None => AsyncPositionSubmission {
            x: position.0,
            y: position.1,
            first_submitted: now,
            last_submitted: now,
            size: None,
            wait_for_owner: false,
            origin: None,
            synchronous: false,
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AsyncPositionState {
    Drained,
    Pending,
    Expired,
    ProbeExpired { never_applied: bool },
}

fn async_position_state(
    submission: AsyncPositionSubmission,
    current_position: Option<(i32, i32)>,
    now: std::time::Instant,
) -> AsyncPositionState {
    if submission.wait_for_owner {
        AsyncPositionState::Pending
    } else if current_position == Some((submission.x, submission.y)) {
        AsyncPositionState::Drained
    } else if now.saturating_duration_since(submission.first_submitted)
        < ASYNC_POSITION_PENDING_LIMIT
    {
        AsyncPositionState::Pending
    } else {
        AsyncPositionState::Expired
    }
}

fn async_position_state_with_owner_probe(
    submission: AsyncPositionSubmission,
    current_position: Option<(i32, i32)>,
    now: std::time::Instant,
    hwnd: Option<HWND>,
) -> AsyncPositionState {
    let state = async_position_state(submission, current_position, now);
    if state != AsyncPositionState::Pending
        || submission.wait_for_owner
        || now.saturating_duration_since(submission.last_submitted) < RESPONSIVE_OWNER_DRAIN_WAIT
    {
        return state;
    }
    let Some(hwnd) = hwnd else {
        return state;
    };
    if cached_placement_owner_answer(hwnd) {
        AsyncPositionState::ProbeExpired {
            never_applied: submission.origin.is_none()
                || current_position.is_none()
                || current_position == submission.origin,
        }
    } else {
        state
    }
}

pub fn pending_async_position(window_id: WindowId) -> bool {
    if mover::pending(window_id) {
        return true;
    }
    let snapshot = lock_async_positions()
        .as_ref()
        .and_then(|submissions| submissions.get(&window_id))
        .copied();
    let Some(snapshot) = snapshot else {
        return false;
    };
    let hwnd = window_id_to_hwnd(window_id).ok();
    let now = std::time::Instant::now();
    if !mover::is_marked(window_id)
        && snapshot.wait_for_owner
        && now.saturating_duration_since(snapshot.last_submitted) >= RESPONSIVE_OWNER_DRAIN_WAIT
    {
        let answered = hwnd.is_some_and(|hwnd| placement_owner_answers(hwnd, 5));
        let mut guard = lock_async_positions();
        let Some(submissions) = guard.as_mut() else {
            return false;
        };
        let Some(current) = submissions.get_mut(&window_id) else {
            return false;
        };
        if *current != snapshot {
            return true;
        }
        if answered {
            clear_owner_wait(current, std::time::Instant::now());
        }
        return true;
    }
    let current = hwnd.and_then(observed_async_position);
    let state = if mover::is_marked(window_id) {
        AsyncPositionState::ProbeExpired {
            never_applied: true,
        }
    } else {
        async_position_state_with_owner_probe(snapshot, current, now, hwnd)
    };
    let mut guard = lock_async_positions();
    let Some(submissions) = guard.as_mut() else {
        return false;
    };
    let Some(current) = submissions.get(&window_id) else {
        return false;
    };
    if *current != snapshot {
        return true;
    }
    match state {
        AsyncPositionState::Drained => {
            credit_applied_queued_move(window_id, snapshot);
            submissions.remove(&window_id);
            false
        }
        AsyncPositionState::Pending => true,
        AsyncPositionState::ProbeExpired { never_applied } => {
            if never_applied && !take_applied_queued_move(window_id) {
                mover::mark(window_id);
            }
            // Remove under the lock so a concurrent check of this expiry cannot spend the credit twice.
            submissions.remove(&window_id);
            drop(guard);
            // Clearing positions here could drop a move queued after the lock was released.
            clear_queued_recovery(window_id);
            false
        }
        AsyncPositionState::Expired => {
            submissions.remove(&window_id);
            false
        }
    }
}

fn async_position_target(
    window_id: WindowId,
    current: &Rect,
    require_wait_for_owner: bool,
) -> Option<Rect> {
    if require_wait_for_owner && mover::is_marked(window_id) {
        return None;
    }
    let submission = lock_async_positions()
        .as_ref()
        .and_then(|submissions| submissions.get(&window_id))
        .copied()?;
    if require_wait_for_owner && !submission.wait_for_owner {
        return None;
    }
    let (width, height) = submission.size.unwrap_or((current.width, current.height));
    Some(Rect::new(submission.x, submission.y, width, height))
}

pub(crate) fn owner_wait_target(window_id: WindowId, current: &Rect) -> Option<Rect> {
    async_position_target(window_id, current, true)
}

pub(crate) fn pending_async_target_rect(window_id: WindowId, current: &Rect) -> Option<Rect> {
    async_position_target(window_id, current, false)
}

fn clear_async_position(window_id: WindowId) {
    if let Some(positions) = lock_async_positions().as_mut() {
        positions.remove(&window_id);
    }
    clear_queued_recovery(window_id);
}

fn clear_queued_recovery(window_id: WindowId) {
    if let Some(recoveries) = lock_queued_recoveries().as_mut() {
        recoveries.remove(&window_id);
    }
}

fn position_entries_async(entries: &[DeferEntry], failed_window_ids: &mut HashSet<u64>) {
    for entry in entries {
        crate::window_ops::record_set_window_pos(
            "placement::position_entries_async",
            entry.hwnd,
            entry.flags,
        );
        if unsafe {
            SetWindowPos(
                entry.hwnd,
                None,
                entry.x,
                entry.y,
                entry.w,
                entry.h,
                entry.flags,
            )
        }
        .is_err()
        {
            failed_window_ids.insert(entry.window_id);
        }
    }
}

fn position_entries_batch(entries: &[DeferEntry]) -> HashSet<u64> {
    let mut failed_window_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();

    if !entries.is_empty() {
        // DeferWindowPos rejects SWP_ASYNCWINDOWPOS. For an all-async batch,
        // the base fallback sends every entry directly in the same order.
        if entries
            .iter()
            .all(|entry| entry.flags.contains(SWP_ASYNCWINDOWPOS))
        {
            position_entries_async(entries, &mut failed_window_ids);
            return failed_window_ids;
        }
        unsafe {
            match BeginDeferWindowPos(entries.len() as i32) {
                Err(_) => {
                    for entry in entries {
                        crate::window_ops::record_set_window_pos(
                            "placement::position_entries_batch_begin_fallback",
                            entry.hwnd,
                            entry.flags,
                        );
                        if SetWindowPos(
                            entry.hwnd,
                            None,
                            entry.x,
                            entry.y,
                            entry.w,
                            entry.h,
                            entry.flags,
                        )
                        .is_err()
                        {
                            failed_window_ids.insert(entry.window_id);
                        }
                    }
                }
                Ok(initial_hdwp) => {
                    let mut hdwp = initial_hdwp;
                    let mut batch_ok = true;
                    let mut failed_index = 0;
                    for (index, entry) in entries.iter().enumerate() {
                        crate::window_ops::record_defer_window_pos(
                            "placement::position_entries_batch",
                            entry.hwnd,
                            entry.flags,
                        );
                        match DeferWindowPos(
                            hdwp,
                            entry.hwnd,
                            None,
                            entry.x,
                            entry.y,
                            entry.w,
                            entry.h,
                            entry.flags,
                        ) {
                            Ok(new_hdwp) => hdwp = new_hdwp,
                            Err(_) => {
                                batch_ok = false;
                                failed_index = index;
                                break;
                            }
                        }
                    }
                    if batch_ok {
                        crate::window_ops::record_end_defer_window_pos();
                        if EndDeferWindowPos(hdwp).is_err() {
                            for entry in entries {
                                crate::window_ops::record_set_window_pos(
                                    "placement::position_entries_batch_end_fallback",
                                    entry.hwnd,
                                    entry.flags,
                                );
                                if SetWindowPos(
                                    entry.hwnd,
                                    None,
                                    entry.x,
                                    entry.y,
                                    entry.w,
                                    entry.h,
                                    entry.flags,
                                )
                                .is_err()
                                {
                                    failed_window_ids.insert(entry.window_id);
                                }
                            }
                        }
                    } else {
                        // Win32 says to abandon a failed batch, but a rejected window left its HDWP
                        // allocated: 100 abandoned batches leaked 100 USER objects; ending them leaked
                        // none. A live daemon held 1628 of 1718 USER objects as HDWPs (#180).
                        // Ending applies prior entries; if End fails, every entry falls back.
                        crate::window_ops::record_end_defer_window_pos();
                        let fallback = if EndDeferWindowPos(hdwp).is_ok() {
                            &entries[failed_index..]
                        } else {
                            entries
                        };
                        for entry in fallback {
                            crate::window_ops::record_set_window_pos(
                                "placement::position_entries_batch_partial_fallback",
                                entry.hwnd,
                                entry.flags,
                            );
                            if SetWindowPos(
                                entry.hwnd,
                                None,
                                entry.x,
                                entry.y,
                                entry.w,
                                entry.h,
                                entry.flags,
                            )
                            .is_err()
                            {
                                failed_window_ids.insert(entry.window_id);
                            }
                        }
                    }
                }
            }
        }
    }

    failed_window_ids
}

type SuspectedSizes = (Option<i32>, Option<i32>);

#[derive(Clone, Copy, PartialEq, Eq)]
struct AsyncPositionSubmission {
    x: i32,
    y: i32,
    size: Option<(i32, i32)>,
    first_submitted: std::time::Instant,
    last_submitted: std::time::Instant,
    // Owner-wait deferrals must not expire into a synchronous call while the owner is hung.
    wait_for_owner: bool,
    origin: Option<(i32, i32)>,
    synchronous: bool,
}

// Expire pending work so windows that clamp or reject placement resume normal handling.
const ASYNC_POSITION_PENDING_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
const RESPONSIVE_OWNER_DRAIN_WAIT: std::time::Duration = std::time::Duration::from_millis(250);
static ASYNC_POSITIONS: Mutex<Option<HashMap<WindowId, AsyncPositionSubmission>>> =
    Mutex::new(None);
static QUEUED_RECOVERIES: Mutex<Option<HashMap<WindowId, AsyncPositionSubmission>>> =
    Mutex::new(None);
static APPLIED_QUEUED_MOVES: Mutex<Option<HashSet<WindowId>>> = Mutex::new(None);

fn lock_applied_queued_moves() -> std::sync::MutexGuard<'static, Option<HashSet<WindowId>>> {
    APPLIED_QUEUED_MOVES
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

fn credit_applied_queued_move(window_id: WindowId, submission: AsyncPositionSubmission) {
    // Only a real queued move proves that a later stalled burst is not a permanent rejection.
    if !submission.synchronous
        && submission
            .origin
            .is_some_and(|origin| origin != (submission.x, submission.y))
        && !crate::is_move_offscreen_sentinel_position(submission.x, submission.y)
    {
        lock_applied_queued_moves()
            .get_or_insert_with(HashSet::new)
            .insert(window_id);
    }
}

fn take_applied_queued_move(window_id: WindowId) -> bool {
    // Forgive one stalled burst per real drain; an owner that stops applying moves is marked next time.
    lock_applied_queued_moves()
        .as_mut()
        .is_some_and(|windows| windows.remove(&window_id))
}

fn lock_queued_recoveries(
) -> std::sync::MutexGuard<'static, Option<HashMap<WindowId, AsyncPositionSubmission>>> {
    QUEUED_RECOVERIES
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

fn record_queued_recovery(window_id: WindowId, x: i32, y: i32) {
    let now = std::time::Instant::now();
    let submission = AsyncPositionSubmission {
        x,
        y,
        first_submitted: now,
        last_submitted: now,
        size: None,
        wait_for_owner: false,
        origin: None,
        synchronous: false,
    };
    lock_queued_recoveries()
        .get_or_insert_with(HashMap::new)
        .insert(window_id, submission);
}

fn retain_pending_queued_recovery(
    submissions: &mut HashMap<WindowId, AsyncPositionSubmission>,
    window_id: WindowId,
    current_position: Option<(i32, i32)>,
    now: std::time::Instant,
) -> bool {
    let Some(submission) = submissions.get(&window_id).copied() else {
        return false;
    };
    match async_position_state(submission, current_position, now) {
        AsyncPositionState::Drained
        | AsyncPositionState::Expired
        | AsyncPositionState::ProbeExpired { .. } => {
            submissions.remove(&window_id);
            false
        }
        AsyncPositionState::Pending => true,
    }
}

fn lock_async_positions(
) -> std::sync::MutexGuard<'static, Option<HashMap<WindowId, AsyncPositionSubmission>>> {
    ASYNC_POSITIONS
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

/// Keep measured width/height candidates across the bounded landing retry.
/// Two changing oversize samples must not become a native minimum. Destroy
/// cleanup prevents a recycled HWND from inheriting another window's candidate.
static SUSPECTED_OVERSIZE: Mutex<Option<HashMap<WindowId, SuspectedSizes>>> = Mutex::new(None);

fn lock_suspected_oversize(
) -> std::sync::MutexGuard<'static, Option<HashMap<WindowId, SuspectedSizes>>> {
    SUSPECTED_OVERSIZE
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

/// Drop a window's suspect state. Called when a window is destroyed/unmanaged so
/// the set stays bounded and a recycled HWND starts fresh.
pub fn clear_suspected_oversize(window_id: WindowId) {
    let mut guard = lock_suspected_oversize();
    if let Some(map) = guard.as_mut() {
        map.remove(&window_id);
    }
    clear_async_position(window_id);
    if let Some(windows) = lock_applied_queued_moves().as_mut() {
        windows.remove(&window_id);
    }
    mover::forget(window_id);
}

const VISIBLE_SIZE_TOLERANCE: i32 = 2;
const ABSURD_BOUNDS_RATIO: i32 = 4;

#[derive(Debug, PartialEq, Eq)]
enum AxisSizeClassification {
    Fits,
    InsetArtifact,
    Violation { record: bool, suspect: bool },
}

#[derive(Clone, Copy)]
struct SizeMeasurement {
    hwnd: HWND,
    window_id: WindowId,
    layout_size: i32,
    frame_size: i32,
    visible_size: i32,
}

#[derive(Clone, Copy)]
struct WindowSizeMeasurement {
    hwnd: HWND,
    window_id: WindowId,
    layout_w: i32,
    layout_h: i32,
    layout_y: i32,
    frame_w: i32,
    frame_h: i32,
    visible_w: i32,
    visible_h: i32,
    visible_top: i32,
    visible_bottom: i32,
    used_insets: (i32, i32, i32, i32),
    landed_insets: Option<(i32, i32, i32, i32)>,
}

struct ClassifiedSizeMeasurement {
    measurement: WindowSizeMeasurement,
    width: AxisSizeClassification,
    height: AxisSizeClassification,
}

#[derive(Default)]
struct SizeViolationDetection {
    width_violations: Vec<WidthViolation>,
    height_violations: Vec<HeightViolation>,
    inset_artifact_windows: HashSet<WindowId>,
    suspect_confirmation_windows: HashSet<WindowId>,
    violating_windows: HashSet<WindowId>,
}

/// Decide whether one visible measurement fits, proves the cached insets stale,
/// or is a real minimum-size candidate. The retry-eligible first pass treats a
/// measurement inside the frame request as an inset artifact. The authoritative
/// retry-disabled pass instead records that stable residual as a real minimum.
fn classify_size_axis(
    layout_size: i32,
    frame_size: i32,
    visible_size: i32,
    allow_landing_measurement_retry: bool,
    suspected_size: Option<i32>,
) -> AxisSizeClassification {
    if visible_size <= layout_size + VISIBLE_SIZE_TOLERANCE {
        return AxisSizeClassification::Fits;
    }
    if allow_landing_measurement_retry && visible_size <= frame_size + VISIBLE_SIZE_TOLERANCE {
        return AxisSizeClassification::InsetArtifact;
    }

    // Even a small excess can be an animation frame that has not settled yet.
    // Use the existing bounded retry before promoting it to a native minimum.
    let absurd = layout_size > 0 && visible_size > layout_size * ABSURD_BOUNDS_RATIO;
    let confirmed = suspected_size == Some(visible_size) && !allow_landing_measurement_retry;
    AxisSizeClassification::Violation {
        record: !absurd && confirmed,
        suspect: !absurd && !confirmed,
    }
}

fn is_inset_artifact(layout_size: i32, frame_size: i32, visible_size: i32) -> bool {
    visible_size > layout_size + VISIBLE_SIZE_TOLERANCE
        && visible_size <= frame_size + VISIBLE_SIZE_TOLERANCE
}

fn should_retry_landing_measurement(
    allow_landing_measurement_retry: bool,
    detection: &SizeViolationDetection,
) -> bool {
    allow_landing_measurement_retry
        && (!detection.inset_artifact_windows.is_empty()
            || !detection.suspect_confirmation_windows.is_empty())
}

fn classification_outcome(classification: &AxisSizeClassification) -> (bool, bool) {
    match classification {
        AxisSizeClassification::Violation { record, suspect } => (*record, *suspect),
        AxisSizeClassification::Fits | AxisSizeClassification::InsetArtifact => (false, false),
    }
}

fn classify_measurements_and_update_suspects(
    measurements: &[WindowSizeMeasurement],
    allow_landing_measurement_retry: bool,
    suspects: &mut HashMap<WindowId, SuspectedSizes>,
) -> Vec<ClassifiedSizeMeasurement> {
    measurements
        .iter()
        .map(|measurement| {
            let (was_w, was_h) = suspects
                .get(&measurement.window_id)
                .copied()
                .unwrap_or((None, None));
            let width = classify_size_axis(
                measurement.layout_w,
                measurement.frame_w,
                measurement.visible_w,
                allow_landing_measurement_retry,
                was_w,
            );
            let raw_height = classify_size_axis(
                measurement.layout_h,
                measurement.frame_h,
                measurement.visible_h,
                allow_landing_measurement_retry,
                was_h,
            );
            // A genuine minimum that moves the top up while keeping the bottom is
            // indistinguishable; WM_GETMINMAXINFO normally keeps the requested origin.
            let top_overhang = i64::from(measurement.layout_y) - i64::from(measurement.visible_top)
                > i64::from(VISIBLE_SIZE_TOLERANCE)
                && (i64::from(measurement.visible_bottom)
                    - i64::from(measurement.layout_y)
                    - i64::from(measurement.layout_h))
                .abs()
                    <= i64::from(VISIBLE_SIZE_TOLERANCE);
            let height =
                if top_overhang && matches!(raw_height, AxisSizeClassification::Violation { .. }) {
                    AxisSizeClassification::Fits
                } else {
                    raw_height
                };
            let suspect_w = matches!(
                width,
                AxisSizeClassification::InsetArtifact
                    | AxisSizeClassification::Violation { suspect: true, .. }
            );
            let suspect_h = !top_overhang
                && matches!(
                    height,
                    AxisSizeClassification::InsetArtifact
                        | AxisSizeClassification::Violation { suspect: true, .. }
                );
            if suspect_w || suspect_h {
                suspects.insert(
                    measurement.window_id,
                    (
                        suspect_w.then_some(measurement.visible_w),
                        suspect_h.then_some(measurement.visible_h),
                    ),
                );
            } else {
                suspects.remove(&measurement.window_id);
            }
            ClassifiedSizeMeasurement {
                measurement: *measurement,
                width,
                height,
            }
        })
        .collect()
}

fn detect_size_violations(
    entries: &[DeferEntry],
    failed_window_ids: &HashSet<u64>,
    pending_window_ids: &HashSet<WindowId>,
    allow_landing_measurement_retry: bool,
    high_contrast: bool,
) -> SizeViolationDetection {
    let mut measurements = Vec::new();
    for entry in entries {
        if entry.column_index == usize::MAX
            || entry.visibility != Visibility::Visible
            || failed_window_ids.contains(&entry.window_id)
            || pending_window_ids.contains(&entry.window_id)
        {
            continue;
        }
        // Query DWM for the current visible bounds. This ignores any
        // invisible-border metrics and reports what the user actually sees.
        let (visible_w, visible_h, visible_top, visible_bottom) = unsafe {
            let mut ext = RECT::default();
            if DwmGetWindowAttribute(
                entry.hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                &mut ext as *mut RECT as *mut _,
                std::mem::size_of::<RECT>() as u32,
            )
            .is_err()
            {
                continue;
            }
            (
                ext.right - ext.left,
                ext.bottom - ext.top,
                ext.top,
                ext.bottom,
            )
        };
        measurements.push(WindowSizeMeasurement {
            hwnd: entry.hwnd,
            window_id: entry.window_id,
            layout_w: entry.layout_w,
            layout_h: entry.layout_h,
            layout_y: entry.layout_y,
            frame_w: entry.w,
            frame_h: entry.h,
            visible_w,
            visible_h,
            visible_top,
            visible_bottom,
            used_insets: entry.insets,
            landed_insets: (allow_landing_measurement_retry && !high_contrast)
                .then(|| query_window_frame_insets(entry.hwnd))
                .flatten(),
        });
    }

    let mut guard = lock_suspected_oversize();
    let suspects = guard.get_or_insert_with(HashMap::new);
    detect_size_violations_from_measurements(
        &measurements,
        allow_landing_measurement_retry,
        suspects,
    )
}

fn detect_size_violations_from_measurements(
    measurements: &[WindowSizeMeasurement],
    allow_landing_measurement_retry: bool,
    suspects: &mut HashMap<WindowId, SuspectedSizes>,
) -> SizeViolationDetection {
    let classified = classify_measurements_and_update_suspects(
        measurements,
        allow_landing_measurement_retry,
        suspects,
    );

    let mut detection = SizeViolationDetection::default();
    for classified in classified {
        let undersized_with_changed_insets =
            classified.measurement.landed_insets.is_some_and(|landed| {
                landed != classified.measurement.used_insets
                    && (classified
                        .measurement
                        .visible_w
                        .saturating_add(VISIBLE_SIZE_TOLERANCE)
                        < classified.measurement.layout_w
                        || classified
                            .measurement
                            .visible_h
                            .saturating_add(VISIBLE_SIZE_TOLERANCE)
                            < classified.measurement.layout_h)
            });
        if allow_landing_measurement_retry
            && (undersized_with_changed_insets
                || is_inset_artifact(
                    classified.measurement.layout_w,
                    classified.measurement.frame_w,
                    classified.measurement.visible_w,
                )
                || is_inset_artifact(
                    classified.measurement.layout_h,
                    classified.measurement.frame_h,
                    classified.measurement.visible_h,
                ))
        {
            detection
                .inset_artifact_windows
                .insert(classified.measurement.window_id);
        }
        let width = SizeMeasurement {
            hwnd: classified.measurement.hwnd,
            window_id: classified.measurement.window_id,
            layout_size: classified.measurement.layout_w,
            frame_size: classified.measurement.frame_w,
            visible_size: classified.measurement.visible_w,
        };
        let height = SizeMeasurement {
            hwnd: classified.measurement.hwnd,
            window_id: classified.measurement.window_id,
            layout_size: classified.measurement.layout_h,
            frame_size: classified.measurement.frame_h,
            visible_size: classified.measurement.visible_h,
        };
        report_axis_size_outcome(&mut detection, width, &classified.width, true);
        report_axis_size_outcome(&mut detection, height, &classified.height, false);
    }
    detection
}

fn report_axis_size_outcome(
    detection: &mut SizeViolationDetection,
    measurement: SizeMeasurement,
    classification: &AxisSizeClassification,
    is_width: bool,
) {
    let (record, suspect) = classification_outcome(classification);
    if record {
        let axis = if is_width { "Width" } else { "Height" };
        tracing::debug!(
            "{} violation: {:?} layout request {}px, frame request {}px, visible measurement {}px",
            axis,
            measurement.hwnd,
            measurement.layout_size,
            measurement.frame_size,
            measurement.visible_size,
        );
        detection.violating_windows.insert(measurement.window_id);
        if is_width {
            detection.width_violations.push(WidthViolation {
                window_id: measurement.window_id,
                min_width: measurement.visible_size,
            });
        } else {
            detection.height_violations.push(HeightViolation {
                window_id: measurement.window_id,
                min_height: measurement.visible_size,
            });
        }
    } else if suspect {
        let axis = if is_width { "width" } else { "height" };
        detection
            .suspect_confirmation_windows
            .insert(measurement.window_id);
        tracing::debug!(
            "Deferring suspect {} until next landing confirms: {:?} layout request {}px, frame request {}px, visible measurement {}px",
            axis,
            measurement.hwnd,
            measurement.layout_size,
            measurement.frame_size,
            measurement.visible_size,
        );
    }
}

fn sync_cloak_state(
    entries: &[DeferEntry],
    inert_offscreen_window_ids: &HashSet<WindowId>,
    placements: &[WindowPlacement],
    failed_window_ids: &HashSet<u64>,
) {
    let (to_cloak, to_uncloak): (Vec<WindowId>, Vec<WindowId>) = {
        let mut cloaked = lock_cloaked();
        let set = cloaked.get_or_insert_with(HashSet::new);

        let mut cloak: Vec<WindowId> = entries
            .iter()
            .filter(|e| {
                !failed_window_ids.contains(&e.window_id)
                    && e.visibility != Visibility::Visible
                    && set.insert(e.window_id)
            })
            .map(|e| e.window_id)
            .collect();
        for &wid in inert_offscreen_window_ids {
            if !failed_window_ids.contains(&wid) && set.insert(wid) {
                cloak.push(wid);
            }
        }

        let current_ids: HashSet<u64> = placements.iter().map(|p| p.window_id).collect();
        let uncloak: Vec<WindowId> = set
            .iter()
            .filter(|id| !current_ids.contains(id))
            .copied()
            .collect();
        set.retain(|id| current_ids.contains(id));

        (cloak, uncloak)
    };
    for wid in to_cloak {
        apply_cloak_state(wid);
    }
    for wid in to_uncloak {
        apply_cloak_state(wid);
    }
}

/// Window classes whose compositor (DirectComposition / swap-chain based)
/// fails to rebuild after rapid async SetWindowPos during animation. A real
/// size delta must reach the window for the render target to re-sync.
const STICKY_COMPOSITOR_CLASSES: &[&str] = &[
    "Chrome_WidgetWin_1", // Electron / Chromium (Slack, Beeper, Spotify, TradingView)
    "MozillaWindowClass", // Firefox / Zen
    "CASCADIA_HOSTING_WINDOW_CLASS", // Windows Terminal
    "CabinetWClass",      // File Explorer
];

fn is_sticky_compositor_class(class: &str) -> bool {
    STICKY_COMPOSITOR_CLASSES.contains(&class)
}

fn lands_synchronously(entry: &DeferEntry, pending: &HashSet<WindowId>) -> bool {
    entry.visibility == Visibility::Visible
        && !pending.contains(&entry.window_id)
        && !mover::is_marked(entry.window_id)
}

struct PreMoveWindow {
    class: String,
    identity: Option<WindowIdentity>,
}

fn capture_pre_move_windows(
    entries: &[DeferEntry],
    captured: &mut HashMap<WindowId, PreMoveWindow>,
) {
    for entry in entries
        .iter()
        .filter(|e| e.visibility == Visibility::Visible)
    {
        captured
            .entry(entry.window_id)
            .or_insert_with(|| PreMoveWindow {
                class: window_class_name(entry.hwnd),
                identity: capture_window_identity(entry.hwnd),
            });
    }
}

impl PreMoveWindow {
    fn matches(&self, hwnd: HWND) -> bool {
        self.identity
            .is_some_and(|identity| window_identity_matches(hwnd, identity))
            && window_class_name(hwnd) == self.class
    }
}

fn surface_reseat_parents<'a>(
    landed: &[&DeferEntry],
    pre_move_windows: &'a HashMap<WindowId, PreMoveWindow>,
    nudge_rejected: &HashSet<WindowId>,
) -> Vec<(HWND, &'a PreMoveWindow)> {
    landed
        .iter()
        .filter_map(|entry| {
            let expected = pre_move_windows.get(&entry.window_id)?;
            (!nudge_rejected.contains(&entry.window_id) && expected.matches(entry.hwnd))
                .then_some((entry.hwnd, expected))
        })
        .collect()
}

fn window_class_name(hwnd: HWND) -> String {
    let mut buf: [u16; 256] = [0; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len > 0 {
        String::from_utf16_lossy(&buf[..len as usize])
    } else {
        String::new()
    }
}

struct NudgeTarget {
    window_id: WindowId,
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    min_size_flags: SET_WINDOW_POS_FLAGS,
}

/// Send a (w-1 -> w) synchronous SetWindowPos pair to each entry whose window
/// class matches a known sticky-compositor class. The 1px shrink forces a real
/// size delta through the message pump; the immediate restore returns the rect
/// to the layout-requested size. The compositor sees two size-changes and
/// rebuilds the swap chain, resolving the stuck-interim-size bug.
/// Returns the targets whose identity changed before or during their nudge.
fn nudge_sticky_compositor_windows(
    targets: &[NudgeTarget],
    pre_move_windows: &HashMap<WindowId, PreMoveWindow>,
) -> HashSet<WindowId> {
    let mut rejected = HashSet::new();
    for t in targets {
        let Some(expected) = pre_move_windows.get(&t.window_id) else {
            rejected.insert(t.window_id);
            continue;
        };
        if !expected.matches(t.hwnd) {
            rejected.insert(t.window_id);
            continue;
        }
        let class = &expected.class;
        if !is_sticky_compositor_class(class) {
            continue;
        }
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | t.min_size_flags;
        unsafe {
            crate::window_ops::record_set_window_pos(
                "placement::nudge_sticky_w_minus_1",
                t.hwnd,
                flags,
            );
            if SetWindowPos(t.hwnd, None, t.x, t.y, t.w - 1, t.h, flags).is_err() {
                continue;
            }
            // Re-validate the HWND between the pair: the first SetWindowPos
            // pumps messages on the target thread and can cause the window to
            // be destroyed; the handle could be recycled for an unrelated
            // window before the restore call lands. If the identity or class
            // changed, leave the target at w-1 rather than resize another window.
            if !expected.matches(t.hwnd) {
                rejected.insert(t.window_id);
                continue;
            }
            crate::window_ops::record_set_window_pos(
                "placement::nudge_sticky_restore",
                t.hwnd,
                flags,
            );
            if let Err(e) = SetWindowPos(t.hwnd, None, t.x, t.y, t.w, t.h, flags) {
                // Restore failed — window is stranded at w-1 (1px narrower)
                // until the next apply_layout re-places it. Log so the state
                // is diagnosable; the next apply will correct geometry.
                tracing::warn!(
                    "Nudge restore SetWindowPos failed for hwnd={:?} class={} — window left at w-1 until next apply: {:?}",
                    t.hwnd, log_text::name(class), e
                );
                continue;
            }
        }
        tracing::debug!(
            "Nudged sticky-compositor window (class={}, hwnd={:?})",
            log_text::name(class),
            t.hwnd
        );
    }
    rejected
}

type InsetMap = HashMap<WindowId, (i32, i32, i32, i32)>;

/// Global inset cache for the `apply_layout` path (which passes `cache: None`).
/// Ensures windows returning from off-screen get correct insets even without
/// a per-worker PlacementCache.
static GLOBAL_INSET_CACHE: Mutex<Option<InsetMap>> = Mutex::new(None);

/// Monotonic generation of the global inset cache, bumped by every
/// `clear_inset_cache` call while the cache lock is held.
///
/// Inset tuples are resolved in `build_defer_entries` but published only after
/// positioning and the landing `DwmFlush`, so an invalidation can land in
/// between. Each resolved tuple carries the generation it was resolved under;
/// publication compares it against the generation observed while holding the
/// cache lock, so a tuple measured before an invalidation can never be promoted
/// afterwards.
static INSET_CACHE_GENERATION: AtomicU64 = AtomicU64::new(0);

fn inset_cache_generation() -> u64 {
    INSET_CACHE_GENERATION.load(AtomicOrdering::SeqCst)
}

/// Clear the global inset cache. Must be called when system theme or DWM
/// metrics change (e.g., high contrast toggle, display change) so that stale
/// invisible-border values don't cause incorrect window sizing.
pub fn clear_inset_cache() {
    if let Ok(mut records) = OFFSCREEN_PLACEMENTS.lock() {
        records.clear();
    }
    if let Ok(mut global) = GLOBAL_INSET_CACHE.lock() {
        *global = None;
        // Bump under the cache lock so a concurrent publication either observes
        // the pre-clear generation before we clear, or the post-clear one.
        INSET_CACHE_GENERATION.fetch_add(1, AtomicOrdering::SeqCst);
    }
}

/// Look up border insets for a window, using a sticky cache to protect against
/// stale DWM data for windows that were parked off-screen.
///
/// The caller finalizes a freshly queried tuple only after the batch's visible
/// measurements are accepted. This lets a stale cached Slack/Spotify or
/// transient Chromium client frame be evicted and re-queried without leaking
/// the first pass into either cache.
fn cached_border_insets(
    hwnd: HWND,
    window_id: WindowId,
    local_cache: Option<&PlacementCache>,
) -> ResolvedInsets {
    // Sampled before any lookup or DWM query so that an invalidation racing
    // either one is guaranteed to produce a mismatch at publication time.
    let generation = inset_cache_generation();
    if let Some(cached) = local_cache.and_then(|cache| cache.insets.get(&window_id).copied()) {
        return ResolvedInsets {
            insets: cached,
            source: InsetSource::LocalCache,
            generation,
        };
    }
    if let Ok(global) = GLOBAL_INSET_CACHE.lock() {
        if let Some(cached) = global.as_ref().and_then(|map| map.get(&window_id).copied()) {
            return ResolvedInsets {
                insets: cached,
                source: InsetSource::GlobalCache,
                generation,
            };
        }
    }
    ResolvedInsets {
        insets: invisible_border_insets(hwnd),
        source: InsetSource::Fresh,
        generation,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InsetFinalization {
    local: bool,
    global: bool,
}

fn inset_finalization(
    source: InsetSource,
    insets: (i32, i32, i32, i32),
    is_artifact: bool,
    generation_matches: bool,
) -> InsetFinalization {
    if insets == (0, 0, 0, 0) || is_artifact || !generation_matches {
        return InsetFinalization {
            local: false,
            global: false,
        };
    }
    match source {
        InsetSource::LocalCache => InsetFinalization {
            local: false,
            global: false,
        },
        InsetSource::GlobalCache => InsetFinalization {
            local: true,
            global: false,
        },
        InsetSource::Fresh => InsetFinalization {
            local: true,
            global: true,
        },
    }
}

fn finalize_cached_border_insets(
    entries: &[DeferEntry],
    inset_artifact_windows: &HashSet<WindowId>,
    cache: &mut Option<&mut PlacementCache>,
) {
    if let Some(cache) = cache.as_deref_mut() {
        let generation = inset_cache_generation();
        for entry in entries {
            if inset_finalization(
                entry.inset_source,
                entry.insets,
                inset_artifact_windows.contains(&entry.window_id),
                entry.inset_generation == generation,
            )
            .local
            {
                cache.insets.insert(entry.window_id, entry.insets);
            }
        }
    }
    if let Ok(mut global) = GLOBAL_INSET_CACHE.lock() {
        // Read under the cache lock: `clear_inset_cache` bumps the generation
        // while holding it, so a clear cannot slip between this read and the
        // inserts below.
        let generation = inset_cache_generation();
        let global = global.get_or_insert_with(HashMap::new);
        for entry in entries {
            if inset_finalization(
                entry.inset_source,
                entry.insets,
                inset_artifact_windows.contains(&entry.window_id),
                entry.inset_generation == generation,
            )
            .global
            {
                global.insert(entry.window_id, entry.insets);
            }
        }
    }
}

fn evict_cached_border_insets(
    window_ids: &HashSet<WindowId>,
    cache: &mut Option<&mut PlacementCache>,
) {
    if window_ids.is_empty() {
        return;
    }
    if let Some(cache) = cache.as_deref_mut() {
        for window_id in window_ids {
            cache.insets.remove(window_id);
        }
    }
    if let Ok(mut global) = GLOBAL_INSET_CACHE.lock() {
        if let Some(global) = global.as_mut() {
            for window_id in window_ids {
                global.remove(window_id);
            }
        }
    }
}

pub fn visible_rect_to_frame_rect(
    visible_rect: Rect,
    insets: (i32, i32, i32, i32),
    high_contrast: bool,
) -> Rect {
    let (left, top, right, bottom) = if high_contrast { (0, 0, 0, 0) } else { insets };
    Rect::new(
        visible_rect.x.saturating_sub(left),
        visible_rect.y.saturating_sub(top),
        visible_rect
            .width
            .saturating_add(left)
            .saturating_add(right),
        visible_rect
            .height
            .saturating_add(top)
            .saturating_add(bottom),
    )
}

pub(crate) fn frame_rect_to_visible_rect(
    frame_rect: Rect,
    insets: (i32, i32, i32, i32),
    high_contrast: bool,
) -> Rect {
    let (left, top, right, bottom) = if high_contrast { (0, 0, 0, 0) } else { insets };
    Rect::new(
        frame_rect.x.saturating_add(left),
        frame_rect.y.saturating_add(top),
        frame_rect.width.saturating_sub(left).saturating_sub(right),
        frame_rect.height.saturating_sub(top).saturating_sub(bottom),
    )
}

const MAX_INVISIBLE_FRAME_INSET: i64 = 64;

fn frame_insets_from_rects(frame_rect: Rect, visible_rect: Rect) -> Option<(i32, i32, i32, i32)> {
    if frame_rect.width <= 0
        || frame_rect.height <= 0
        || visible_rect.width <= 0
        || visible_rect.height <= 0
    {
        return None;
    }

    let left = i64::from(visible_rect.x) - i64::from(frame_rect.x);
    let top = i64::from(visible_rect.y) - i64::from(frame_rect.y);
    let right = i64::from(frame_rect.x) + i64::from(frame_rect.width)
        - i64::from(visible_rect.x)
        - i64::from(visible_rect.width);
    let bottom = i64::from(frame_rect.y) + i64::from(frame_rect.height)
        - i64::from(visible_rect.y)
        - i64::from(visible_rect.height);
    let insets = [left, top, right, bottom];
    if insets
        .iter()
        .any(|inset| !(0..=MAX_INVISIBLE_FRAME_INSET).contains(inset))
    {
        return None;
    }

    Some((left as i32, top as i32, right as i32, bottom as i32))
}

fn query_window_frame_insets(hwnd: HWND) -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut frame_rect = RECT::default();
        GetWindowRect(hwnd, &mut frame_rect).ok()?;

        let mut visible_rect = RECT::default();
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut visible_rect as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .ok()?;

        frame_insets_from_rects(
            Rect::new(
                frame_rect.left,
                frame_rect.top,
                frame_rect.right - frame_rect.left,
                frame_rect.bottom - frame_rect.top,
            ),
            Rect::new(
                visible_rect.left,
                visible_rect.top,
                visible_rect.right - visible_rect.left,
                visible_rect.bottom - visible_rect.top,
            ),
        )
    }
}

pub fn get_window_frame_insets(window_id: WindowId) -> Option<(i32, i32, i32, i32)> {
    let Ok(hwnd) = window_id_to_hwnd(window_id) else {
        return None;
    };
    query_window_frame_insets(hwnd)
}

/// Public wrapper over `invisible_border_insets` that takes a `WindowId`.
/// Returns `(left, top, right, bottom)` insets, or `(0, 0, 0, 0)` if the
/// window has no DWM bounds available. Used by callers that need to
/// translate between chrome (`GetWindowRect`) coordinates and visible-
/// content (layout) coordinates without reaching into placement internals.
pub fn get_window_invisible_insets(window_id: WindowId) -> (i32, i32, i32, i32) {
    let Ok(hwnd) = window_id_to_hwnd(window_id) else {
        return (0, 0, 0, 0);
    };
    invisible_border_insets(hwnd)
}

/// Compute invisible border insets for a window.
///
/// Windows 10/11 windows have invisible borders (typically ~7px on left, right,
/// bottom and 0px on top). `SetWindowPos` operates on the full frame rect
/// including these borders. To make the *visible* area fill our target rect,
/// we expand the frame rect by the invisible border amount.
///
/// Returns (left, top, right, bottom) insets to subtract/add to the target rect.
pub(crate) fn invisible_border_insets(hwnd: HWND) -> (i32, i32, i32, i32) {
    query_window_frame_insets(hwnd).unwrap_or((0, 0, 0, 0))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // Owner probes sweep the process-global async-position map; the exclusive test
    // leaves a marked window whose owner thread does not pump messages.
    pub(crate) static OWNER_SWEEP: std::sync::RwLock<()> = std::sync::RwLock::new(());

    #[test]
    fn test_uncloak_all_managed_with_invalid_ids() {
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        let _owner_sweep = OWNER_SWEEP.read().unwrap_or_else(|e| e.into_inner());
        let _serialize = lock_cloak_set_tests();
        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let create = || {
            OwnedWindow(unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("LeopardWM hidden managed recovery test"),
                    WS_POPUP,
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                    100,
                    100,
                    None,
                    None,
                    None,
                    None,
                )
                .expect("create hidden recovery window")
            })
        };
        let owned = create();
        let mut before = RECT::default();
        unsafe { GetWindowRect(owned.0, &mut before) }.unwrap();
        assert!(crate::visibility::is_move_offscreen_sentinel_rect(
            &Rect::new(
                before.left,
                before.top,
                before.right - before.left,
                before.bottom - before.top,
            )
        ));
        crate::visibility::uncloak_all_managed_windows(&[0, owned.0 .0 as WindowId]);
        let mut restored = RECT::default();
        unsafe { GetWindowRect(owned.0, &mut restored) }.unwrap();
        let work = crate::get_primary_monitor().unwrap().work_area;
        assert!(restored.left >= work.x && restored.top >= work.y);
        assert!(restored.right <= work.x + work.width);
        assert!(restored.bottom <= work.y + work.height);
        assert!(restored.right > restored.left && restored.bottom > restored.top);
    }

    #[test]
    fn uncloak_all_managed_preserves_app_border_color() {
        use windows::core::w;
        use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
        };

        let _owner_sweep = OWNER_SWEEP.read().unwrap_or_else(|e| e.into_inner());
        let _serialize = lock_cloak_set_tests();
        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        let owned = OwnedWindow(unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("LeopardWM border color recovery test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                100,
                100,
                None,
                None,
                None,
                None,
            )
            .expect("create recovery window")
        });
        let color = 0x0012_3456u32;
        let unsupported = |error: &windows::core::Error| {
            matches!(error.code().0 as u32, 0x8007_0057 | 0x8000_4001)
        };
        let set_result = unsafe {
            DwmSetWindowAttribute(
                owned.0,
                DWMWA_BORDER_COLOR,
                &color as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            )
        };
        if let Err(error) = &set_result {
            assert!(unsupported(error), "set app border color: {error}");
        }
        let mut actual = 0u32;
        let read_color = |actual: &mut u32| unsafe {
            DwmGetWindowAttribute(
                owned.0,
                DWMWA_BORDER_COLOR,
                actual as *mut u32 as *mut _,
                std::mem::size_of::<u32>() as u32,
            )
        };
        let can_read_color = if set_result.is_ok() {
            match read_color(&mut actual) {
                Ok(()) => {
                    assert_eq!(actual, color);
                    true
                }
                Err(error) => {
                    assert!(unsupported(&error), "read app border color: {error}");
                    false
                }
            }
        } else {
            false
        };
        let _recording = crate::window_ops::isolate_current_thread();
        let ids = [owned.0 .0 as WindowId];
        for restore in [false, true] {
            if restore {
                crate::visibility::restore_windows_moved_offscreen_and_uncloak(&ids)
                    .expect("restore offscreen windows and uncloak");
            } else {
                crate::visibility::uncloak_all_managed_windows(&ids);
            }
            if can_read_color {
                read_color(&mut actual).expect("read app border color after recovery");
                assert_eq!(actual, color, "recovery changed the app border color");
            } else {
                let snapshot = crate::window_ops::snapshot();
                assert!(
                    snapshot.sites.iter().all(|site| site.foreign
                        || site.api != "DwmSetWindowAttribute"
                        || site.counters.style == 0),
                    "recovery wrote a non-cloak DWM attribute: {:?}",
                    snapshot.sites
                );
            }
        }
    }

    #[test]
    fn sticky_compositor_nudge_includes_explorer_and_existing_classes_only() {
        for class in [
            "CabinetWClass",
            "Chrome_WidgetWin_1",
            "MozillaWindowClass",
            "CASCADIA_HOSTING_WINDOW_CLASS",
        ] {
            assert!(is_sticky_compositor_class(class), "{class}");
        }
        assert!(!is_sticky_compositor_class("Notepad"));
    }

    #[test]
    fn async_position_pending_expires_and_preserves_first_submission_time() {
        use std::time::{Duration, Instant};

        let submitted = Instant::now();
        let position = (400, 100);
        let recent = submitted + Duration::from_secs(1);
        let expired = submitted + ASYNC_POSITION_PENDING_LIMIT + Duration::from_millis(1);

        let submission = AsyncPositionSubmission {
            x: position.0,
            y: position.1,
            first_submitted: submitted,
            last_submitted: submitted,
            size: None,
            wait_for_owner: false,
            origin: None,
            synchronous: false,
        };
        assert_eq!(
            async_position_state(submission, Some(position), recent),
            AsyncPositionState::Drained,
        );
        assert_eq!(
            async_position_state(submission, Some((100, 100)), recent),
            AsyncPositionState::Pending,
        );
        assert_eq!(
            async_position_state(submission, None, recent),
            AsyncPositionState::Pending,
        );
        assert_eq!(
            async_position_state(submission, Some((100, 100)), expired),
            AsyncPositionState::Expired,
        );
        assert_eq!(
            async_position_state(submission, None, expired),
            AsyncPositionState::Expired,
        );

        let updated_position = (300, 100);
        let updated = async_position_submission(
            Some(AsyncPositionSubmission {
                x: position.0,
                y: position.1,
                first_submitted: submitted,
                last_submitted: submitted,
                size: None,
                wait_for_owner: false,
                origin: None,
                synchronous: false,
            }),
            updated_position,
            recent,
        );
        assert_eq!((updated.x, updated.y), updated_position);
        assert_eq!(updated.first_submitted, submitted);
        assert_eq!(
            async_position_state(updated, Some(updated_position), recent),
            AsyncPositionState::Drained,
        );
    }

    #[test]
    fn landing_carries_only_its_attempts_submitted_geometry() {
        let placements: Vec<_> = [1, 2]
            .into_iter()
            .map(|window_id| WindowPlacement {
                window_id,
                rect: Rect::new(0, 0, 100, 100),
                visibility: Visibility::Visible,
                column_index: 0,
                row_index: 0,
            })
            .collect();
        let first = (Rect::new(-8, 0, 116, 108), (8, 0, 8, 8));
        let retry = (Rect::new(-4, -2, 108, 106), (4, 2, 4, 4));
        for geometry in [first, retry] {
            let landings = collect_placement_landings_with_recoveries(
                &placements,
                LandingAttempt {
                    submitted_geometry: &HashMap::from([(1, geometry)]),
                    window_ids: &HashSet::new(),
                    recovery_window_ids: &HashSet::new(),
                },
                &HashSet::new(),
                &HashSet::new(),
                &mut HashMap::new(),
                |_| None,
                |_| LandingReadback::default(),
            );
            assert_eq!(landings[0].submitted_outer_rect, Some(geometry.0));
            assert_eq!(landings[0].used_frame_insets, Some(geometry.1));
            assert_eq!(landings[1].submitted_outer_rect, None);
            assert_eq!(landings[1].used_frame_insets, None);
        }
    }

    #[test]
    fn queued_recovery_remains_unmeasured_until_drained_or_expired() {
        use std::time::{Duration, Instant};

        let window_id = 0x7FFF_FF31;
        let destination = (400, 100);
        let submission_time = Instant::now();
        let expired_submission_time =
            submission_time - ASYNC_POSITION_PENDING_LIMIT - Duration::from_millis(1);
        let placement = WindowPlacement {
            window_id,
            rect: Rect::new(destination.0, destination.1, 800, 600),
            visibility: Visibility::Visible,
            column_index: 0,
            row_index: 0,
        };
        let placements = [placement];
        let measured = Rect::new(100, 100, 800, 600);
        let mut submissions = HashMap::from([(
            window_id,
            AsyncPositionSubmission {
                x: destination.0,
                y: destination.1,
                first_submitted: submission_time,
                last_submitted: submission_time,
                size: None,
                wait_for_owner: false,
                origin: None,
                synchronous: false,
            },
        )]);

        let landings = collect_placement_landings_with_recoveries(
            &placements,
            LandingAttempt {
                submitted_geometry: &HashMap::new(),
                window_ids: &HashSet::from([window_id]),
                recovery_window_ids: &HashSet::new(),
            },
            &HashSet::new(),
            &HashSet::new(),
            &mut submissions,
            |_| Some((100, 100)),
            |_| LandingReadback {
                actual_visible_rect: Some(measured),
                actual_outer_rect: Some(measured),
                ..Default::default()
            },
        );
        assert!(landings[0].unreadable);
        assert!(landings[0].measurement_deferred);
        assert!(!landings[0].failed);
        assert_eq!(landings[0].actual_visible_rect, None);
        assert_eq!(landings[0].actual_outer_rect, None);
        assert!(submissions.contains_key(&window_id));

        let landings = collect_placement_landings_with_recoveries(
            &placements,
            LandingAttempt {
                submitted_geometry: &HashMap::new(),
                window_ids: &HashSet::new(),
                recovery_window_ids: &HashSet::new(),
            },
            &HashSet::new(),
            &HashSet::new(),
            &mut submissions,
            |_| Some(destination),
            |_| LandingReadback {
                actual_visible_rect: Some(measured),
                actual_outer_rect: Some(measured),
                actual_visible_from_dwm: true,
            },
        );
        assert!(!submissions.contains_key(&window_id));
        assert!(!landings[0].unreadable);
        assert!(!landings[0].measurement_deferred);
        assert_eq!(landings[0].actual_visible_rect, Some(measured));
        assert_eq!(landings[0].actual_outer_rect, Some(measured));
        assert!(landings[0].actual_visible_from_dwm);

        submissions.insert(
            window_id,
            AsyncPositionSubmission {
                x: destination.0,
                y: destination.1,
                first_submitted: expired_submission_time,
                last_submitted: expired_submission_time,
                size: None,
                wait_for_owner: false,
                origin: None,
                synchronous: false,
            },
        );
        let landings = collect_placement_landings_with_recoveries(
            &placements,
            LandingAttempt {
                submitted_geometry: &HashMap::new(),
                window_ids: &HashSet::new(),
                recovery_window_ids: &HashSet::new(),
            },
            &HashSet::new(),
            &HashSet::new(),
            &mut submissions,
            |_| Some((100, 100)),
            |_| LandingReadback {
                actual_visible_rect: Some(measured),
                actual_outer_rect: Some(measured),
                ..Default::default()
            },
        );
        assert!(!submissions.contains_key(&window_id));
        assert!(!landings[0].unreadable);
        assert_eq!(landings[0].actual_visible_rect, Some(measured));
    }

    #[test]
    fn failed_parked_recovery_reports_unmeasured_failed_landing() {
        let _serialize = lock_cloak_set_tests();
        let window_id = 0x7FFF_FF32;
        let _membership = CloakMembershipGuard::claim(window_id);
        mark_placement_parked(window_id);
        let outcome =
            recover_placement_parked(window_id, SET_WINDOW_POS_FLAGS(0), false, |_| false);
        assert_eq!(outcome, ParkedRecoveryOutcome::Failed);
        assert!(is_placement_parked(window_id));

        let failed_recovery_window_ids = HashSet::from([window_id]);
        let failed_window_ids = HashSet::from([window_id]);
        let placements = [WindowPlacement {
            window_id,
            rect: Rect::new(400, 100, 800, 600),
            visibility: Visibility::Visible,
            column_index: 0,
            row_index: 0,
        }];
        let landings = collect_placement_landings_with_recoveries(
            &placements,
            LandingAttempt {
                submitted_geometry: &HashMap::new(),
                window_ids: &failed_window_ids,
                recovery_window_ids: &failed_recovery_window_ids,
            },
            &HashSet::new(),
            &HashSet::new(),
            &mut HashMap::new(),
            |_| Some((i32::MIN, i32::MIN)),
            |_| panic!("failed parked recovery must not be measured"),
        );

        assert!(landings[0].failed);
        assert_eq!(landings[0].actual_visible_rect, None);
        assert_eq!(landings[0].actual_outer_rect, None);
    }

    #[test]
    fn recovery_adds_async_only_for_pending_synchronous_moves() {
        let synchronous = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        assert_eq!(
            recovery_flags(SET_WINDOW_POS_FLAGS(0), true),
            synchronous | SWP_ASYNCWINDOWPOS,
        );
        assert_eq!(recovery_flags(SET_WINDOW_POS_FLAGS(0), false), synchronous);
        assert_eq!(
            recovery_flags(SWP_ASYNCWINDOWPOS, true),
            synchronous | SWP_ASYNCWINDOWPOS,
        );
    }

    #[test]
    fn test_landing_outlasts_queued_animation_positions() {
        assert_eq!(queued_landing_rect(false), (10, 100, 200, 200));
    }

    #[test]
    fn test_landing_stays_after_queued_frames_while_owner_waits_for_sent_messages() {
        let trajectory = queued_landing_while_owner_waits(QueuedLandingScenario::MovingFrames);
        let first_endpoint = trajectory
            .iter()
            .position(|x| *x == 10)
            .expect("landing endpoint was never applied; trajectory: {trajectory:?}");
        assert!(
            trajectory[first_endpoint..].iter().all(|x| *x == 10),
            "window departed from landing endpoint; trajectory: {trajectory:?}"
        );
        assert_eq!(trajectory.last(), Some(&10), "trajectory: {trajectory:?}");
    }

    #[test]
    fn test_synchronous_correction_after_landing() {
        assert_eq!(queued_landing_rect(true), (20, 100, 200, 200));
    }

    #[test]
    fn reentry_after_parking_outlasts_queued_resize_at_the_same_origin() {
        if run_in_placement_test_process(
            "placement::tests::reentry_after_parking_outlasts_queued_resize_at_the_same_origin",
            |_| {},
        ) {
            return;
        }
        queued_landing_while_owner_waits(QueuedLandingScenario::SameOriginResizeBeforePark);
    }

    #[test]
    fn animation_landing_outlasts_queued_resize_at_the_same_origin() {
        if run_in_placement_test_process(
            "placement::tests::animation_landing_outlasts_queued_resize_at_the_same_origin",
            |_| {},
        ) {
            return;
        }
        queued_landing_while_owner_waits(QueuedLandingScenario::SameOriginResize);
    }

    #[derive(Clone, Copy)]
    enum QueuedLandingScenario {
        MovingFrames,
        SameOriginResize,
        SameOriginResizeBeforePark,
    }

    fn queued_landing_while_owner_waits(scenario: QueuedLandingScenario) -> Vec<i32> {
        use std::sync::{mpsc, Condvar, Mutex, OnceLock};
        use std::time::{Duration, Instant};
        use windows::core::w;
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
            GetQueueStatus, GetWindowRect, PeekMessageW, PostThreadMessageW, RegisterClassW,
            SendMessageTimeoutW, MSG, PM_REMOVE, QS_ALLINPUT, SEND_MESSAGE_TIMEOUT_FLAGS,
            SMTO_ABORTIFHUNG, WM_APP, WM_WINDOWPOSCHANGED, WNDCLASSW, WS_POPUP,
        };

        static TRAJECTORY: Mutex<Vec<i32>> = Mutex::new(Vec::new());
        static HELPER_WAIT: OnceLock<(Mutex<(bool, bool)>, Condvar)> = OnceLock::new();
        const HELPER_ENTER: u32 = WM_APP + 41;
        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak =
            (!matches!(scenario, QueuedLandingScenario::MovingFrames)).then(lock_cloak_set_tests);
        let helper_wait = HELPER_WAIT.get_or_init(|| (Mutex::new((false, false)), Condvar::new()));
        *helper_wait.0.lock().unwrap() = (false, false);
        TRAJECTORY.lock().unwrap().clear();

        unsafe extern "system" fn owner_proc(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            let result = DefWindowProcW(hwnd, message, wparam, lparam);
            if message == WM_WINDOWPOSCHANGED {
                let mut rect = RECT::default();
                if GetWindowRect(hwnd, &mut rect).is_ok() {
                    TRAJECTORY.lock().unwrap().push(rect.left);
                }
            }
            result
        }

        unsafe extern "system" fn helper_proc(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if message == HELPER_ENTER {
                let (state, changed) = HELPER_WAIT.get().unwrap();
                let mut state = state.lock().unwrap();
                state.0 = true;
                changed.notify_all();
                let deadline = Instant::now() + Duration::from_secs(8);
                while !state.1 {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        break;
                    }
                    let (next, timeout) = changed.wait_timeout(state, remaining).unwrap();
                    state = next;
                    if timeout.timed_out() {
                        break;
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }

        fn register_test_class(
            name: windows::core::PCWSTR,
            proc: windows::Win32::UI::WindowsAndMessaging::WNDPROC,
        ) {
            let class = WNDCLASSW {
                lpfnWndProc: proc,
                lpszClassName: name,
                ..Default::default()
            };
            assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        }

        let (helper_tx, helper_rx) = mpsc::channel();
        let helper_thread = std::thread::spawn(move || unsafe {
            register_test_class(w!("LeopardWMLandingWaitHelper"), Some(helper_proc));
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("LeopardWMLandingWaitHelper"),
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
            .unwrap();
            helper_tx
                .send((hwnd.0 as usize, GetCurrentThreadId()))
                .unwrap();
            let mut message = MSG::default();
            while GetMessageW(&mut message, None, 0, 0).as_bool() {
                DispatchMessageW(&message);
            }
            DestroyWindow(hwnd).unwrap();
        });
        let (helper_hwnd, helper_thread_id) =
            helper_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        struct HelperReleaseGuard(u32);
        impl Drop for HelperReleaseGuard {
            fn drop(&mut self) {
                if let Some((state, changed)) = HELPER_WAIT.get() {
                    state.lock().unwrap().1 = true;
                    changed.notify_all();
                }
                unsafe {
                    let _ = PostThreadMessageW(self.0, 0x0012, WPARAM(0), LPARAM(0));
                }
            }
        }
        let _helper_release_guard = HelperReleaseGuard(helper_thread_id);
        let helper_hwnd_value = helper_hwnd;

        let (owner_tx, owner_rx) = mpsc::channel();
        let owner = std::thread::spawn(move || unsafe {
            let helper_hwnd = HWND(helper_hwnd_value as *mut _);
            register_test_class(w!("LeopardWMLandingWaitOwner"), Some(owner_proc));
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("LeopardWMLandingWaitOwner"),
                None,
                WS_POPUP,
                100,
                100,
                200,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            owner_tx.send(hwnd.0 as usize as u64).unwrap();
            let mut result = 0usize;
            let _ = SendMessageTimeoutW(
                helper_hwnd,
                HELPER_ENTER,
                WPARAM(0),
                LPARAM(0),
                SEND_MESSAGE_TIMEOUT_FLAGS(SMTO_ABORTIFHUNG.0),
                8_000,
                Some(&mut result),
            );
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut settled_since = None;
            let mut rect = RECT::default();
            loop {
                assert!(
                    Instant::now() < deadline,
                    "owner did not drain queued positions"
                );
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                GetWindowRect(hwnd, &mut rect).unwrap();
                let queue_empty = GetQueueStatus(QS_ALLINPUT) >> 16 & QS_ALLINPUT.0 == 0;
                if (!matches!(scenario, QueuedLandingScenario::MovingFrames) || rect.left == 10)
                    && queue_empty
                {
                    let since = settled_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_millis(50) {
                        break;
                    }
                } else {
                    settled_since = None;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            DestroyWindow(hwnd).unwrap();
            Rect::new(
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            )
        });
        let window_id = owner_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let release = || {
            let mut state = helper_wait.0.lock().unwrap();
            state.1 = true;
            helper_wait.1.notify_all();
        };
        let result = std::panic::catch_unwind(|| {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut state = helper_wait.0.lock().unwrap();
            while !state.0 {
                let remaining = deadline.saturating_duration_since(Instant::now());
                assert!(!remaining.is_zero(), "helper did not enter its wait");
                let (next, timeout) = helper_wait.1.wait_timeout(state, remaining).unwrap();
                state = next;
                assert!(!timeout.timed_out(), "helper did not enter its wait");
            }
            drop(state);

            if !matches!(scenario, QueuedLandingScenario::MovingFrames) {
                let _cleanup = ClearPlacementOnDrop(window_id);
                let _membership = CloakMembershipGuard::claim(window_id);
                let config = PlatformConfig::default();
                let resize = offscreen_placement(
                    window_id,
                    Rect::new(100, 100, 240, 200),
                    Visibility::Visible,
                );
                apply_placements(&[resize], &config, Some(&mut PlacementCache::new()), false)
                    .unwrap();
                assert_eq!(
                    crate::get_window_chrome_rect(window_id),
                    Some(Rect::new(100, 100, 200, 200))
                );
                let park = matches!(scenario, QueuedLandingScenario::SameOriginResizeBeforePark);
                if park {
                    park_window_for_placement(window_id).unwrap();
                }
                let landing = offscreen_placement(
                    window_id,
                    Rect::new(10, 100, 200, 200),
                    Visibility::Visible,
                );
                apply_placements(&[landing], &config, None, !park).unwrap();
                return;
            }

            let position = |x, flags, landing| {
                let entry = DeferEntry {
                    hwnd: window_id_to_hwnd(window_id).unwrap(),
                    window_id,
                    x,
                    y: 100,
                    w: 200,
                    h: 200,
                    layout_w: 200,
                    layout_h: 200,
                    layout_y: 100,
                    insets: (0, 0, 0, 0),
                    inset_source: InsetSource::Fresh,
                    inset_generation: 0,
                    visibility: Visibility::Visible,
                    flags,
                    column_index: 0,
                    offscreen_rect: None,
                    frame_refresh: None,
                    identity: None,
                };
                position_entries(&[entry], landing)
            };
            let flags = SWP_NOACTIVATE | SWP_NOZORDER;
            assert_eq!(
                position(400, flags | SWP_ASYNCWINDOWPOS, false),
                (1, HashSet::new())
            );
            assert_eq!(
                position(300, flags | SWP_ASYNCWINDOWPOS, false),
                (1, HashSet::new())
            );
            assert_eq!(position(10, flags, true), (1, HashSet::new()));
        });

        release();
        let _ = unsafe { PostThreadMessageW(helper_thread_id, 0x0012, WPARAM(0), LPARAM(0)) };
        let owner_result = owner.join();
        let helper_result = helper_thread.join();
        if let Err(panic) = result {
            let _ = owner_result;
            let _ = helper_result;
            std::panic::resume_unwind(panic);
        }
        assert_eq!(owner_result.unwrap(), Rect::new(10, 100, 200, 200));
        helper_result.unwrap();
        TRAJECTORY.lock().unwrap().clone()
    }

    fn queued_landing_rect(correct_after_landing: bool) -> (i32, i32, i32, i32) {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use windows::core::w;
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetQueueStatus, PeekMessageW,
            PostThreadMessageW, MSG, PM_REMOVE, QS_SENDMESSAGE, WINDOW_EX_STYLE, WM_APP, WS_POPUP,
        };

        let (ready_tx, ready_rx) = mpsc::channel();
        let owner = std::thread::spawn(move || unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("LeopardWM hidden placement test"),
                WS_POPUP,
                100,
                100,
                200,
                200,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            struct OwnedWindow(HWND);
            impl Drop for OwnedWindow {
                fn drop(&mut self) {
                    let _ = unsafe { DestroyWindow(self.0) };
                }
            }
            let window = OwnedWindow(hwnd);
            ready_tx
                .send((hwnd.0 as usize as u64, GetCurrentThreadId()))
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            // Hold posted animation moves until the synchronous landing is waiting.
            while GetQueueStatus(QS_SENDMESSAGE) >> 16 & QS_SENDMESSAGE.0 == 0 {
                assert!(Instant::now() < deadline, "landing never reached the owner");
                std::thread::sleep(Duration::from_millis(1));
            }
            let mut message = MSG::default();
            loop {
                assert!(Instant::now() < deadline, "placement queue did not finish");
                if PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    if message.message == WM_APP {
                        // Windows may apply queued async moves after a later posted message,
                        // so measure only once the window stops moving.
                        let mut rect = RECT::default();
                        GetWindowRect(hwnd, &mut rect).unwrap();
                        let mut stable_since = Instant::now();
                        while stable_since.elapsed() < Duration::from_millis(50) {
                            assert!(Instant::now() < deadline, "placement queue did not settle");
                            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                                DispatchMessageW(&message);
                            }
                            let mut current = RECT::default();
                            GetWindowRect(hwnd, &mut current).unwrap();
                            if current != rect {
                                rect = current;
                                stable_since = Instant::now();
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        }
                        DestroyWindow(window.0).unwrap();
                        std::mem::forget(window);
                        return (
                            rect.left,
                            rect.top,
                            rect.right - rect.left,
                            rect.bottom - rect.top,
                        );
                    }
                    DispatchMessageW(&message);
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        });
        let (window_id, thread_id) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let position = |x, flags, landing| {
            std::thread::spawn(move || {
                let entry = DeferEntry {
                    hwnd: window_id_to_hwnd(window_id).unwrap(),
                    window_id,
                    x,
                    y: 100,
                    w: 200,
                    h: 200,
                    layout_w: 200,
                    layout_h: 200,
                    layout_y: 100,
                    insets: (0, 0, 0, 0),
                    inset_source: InsetSource::Fresh,
                    inset_generation: 0,
                    visibility: Visibility::Visible,
                    flags,
                    column_index: 0,
                    offscreen_rect: None,
                    frame_refresh: None,
                    identity: None,
                };
                position_entries(&[entry], landing)
            })
            .join()
            .unwrap()
        };
        let flags = SWP_NOACTIVATE | SWP_NOZORDER;
        let intermediate = position(400, flags | SWP_ASYNCWINDOWPOS, false);
        let landing = position(10, flags, true);
        // A later synchronous correction remains authoritative after the landing queue drains.
        let correction = correct_after_landing.then(|| position(20, flags, false));
        unsafe { PostThreadMessageW(thread_id, WM_APP, WPARAM(0), LPARAM(0)).unwrap() };
        let observed = owner.join().unwrap();
        for result in [intermediate, landing].into_iter().chain(correction) {
            assert_eq!(result, (1, HashSet::new()));
        }
        observed
    }

    #[test]
    fn test_visible_and_frame_rects_round_trip_with_insets() {
        let visible = Rect::new(120, 100, 1000, 700);
        let insets = (7, 1, 7, 8);
        let frame = visible_rect_to_frame_rect(visible, insets, false);
        assert_eq!(frame, Rect::new(113, 99, 1014, 709));
        assert_eq!(frame_rect_to_visible_rect(frame, insets, false), visible);
    }

    #[test]
    fn test_offscreen_sentinel_origin_ignores_frame_insets() {
        let sentinel = crate::MOVE_OFFSCREEN_SENTINEL_COORD;
        let monitors = [Rect::new(0, 0, 5120, 1440), Rect::new(5120, 0, 800, 600)];
        for (x, y) in [(sentinel, sentinel), (-100_000, -100_000)] {
            for visibility in [Visibility::OffScreenLeft, Visibility::OffScreenRight] {
                let park = Rect::new(x, y, 2545, 1372);
                let placement = offscreen_placement(1, park, visibility);
                for (insets, high_contrast) in [
                    ((7, 0, 7, 7), false),
                    ((0, 0, 0, 0), false),
                    ((7, 1, 7, 8), true),
                ] {
                    let frame = visible_rect_to_frame_rect(park, insets, high_contrast);
                    assert_eq!(
                        offscreen_frame_origin(&placement, frame, (2559, 1379), &monitors),
                        (x, y),
                        "sentinel parking already supplies an outer-frame origin"
                    );
                }
            }
        }
    }

    #[test]
    fn test_visible_and_frame_rects_ignore_insets_in_high_contrast() {
        let visible = Rect::new(120, 100, 1000, 700);
        let insets = (7, 1, 7, 8);
        assert_eq!(visible_rect_to_frame_rect(visible, insets, true), visible);
        assert_eq!(frame_rect_to_visible_rect(visible, insets, true), visible);
    }

    #[test]
    fn test_frame_insets_reject_stale_or_misaligned_samples() {
        let frame = Rect::new(100, 100, 914, 709);
        assert_eq!(
            frame_insets_from_rects(frame, Rect::new(107, 101, 900, 700)),
            Some((7, 1, 7, 8))
        );
        for visible in [Rect::new(117, 101, 900, 700), Rect::new(93, 101, 900, 700)] {
            assert_eq!(frame_insets_from_rects(frame, visible), None);
        }
    }

    #[test]
    fn test_frame_insets_enforce_maximum_delta() {
        assert_eq!(
            frame_insets_from_rects(
                Rect::new(100, 100, 1100, 900),
                Rect::new(200, 200, 900, 700),
            ),
            None
        );
        let maximum = MAX_INVISIBLE_FRAME_INSET as i32;
        let visible = Rect::new(100 + maximum, 100 + maximum, 800, 700);
        let frame = Rect::new(100, 100, 800 + maximum * 2, 700 + maximum * 2);
        assert_eq!(
            frame_insets_from_rects(frame, visible),
            Some((maximum, maximum, maximum, maximum))
        );

        let above_maximum = maximum + 1;
        let visible = Rect::new(100 + above_maximum, 100 + above_maximum, 800, 700);
        let frame = Rect::new(100, 100, 800 + above_maximum * 2, 700 + above_maximum * 2);
        assert_eq!(frame_insets_from_rects(frame, visible), None);
    }

    #[test]
    fn test_classify_size_axis_distinguishes_insets_from_minimums() {
        let cases = [
            (
                1323,
                1337,
                1337,
                true,
                false,
                AxisSizeClassification::InsetArtifact,
            ),
            (
                1372,
                1379,
                1379,
                true,
                false,
                AxisSizeClassification::InsetArtifact,
            ),
            (400, 400, 400, true, false, AxisSizeClassification::Fits),
            (400, 400, 402, true, false, AxisSizeClassification::Fits),
            (
                400,
                400,
                403,
                true,
                false,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: true,
                },
            ),
            (
                400,
                400,
                700,
                true,
                false,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: true,
                },
            ),
            (
                400,
                400,
                700,
                true,
                true,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: true,
                },
            ),
            (
                400,
                400,
                1601,
                true,
                true,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: false,
                },
            ),
            (
                400,
                414,
                403,
                false,
                false,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: true,
                },
            ),
            (
                400,
                414,
                605,
                false,
                false,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: true,
                },
            ),
            (
                400,
                414,
                605,
                true,
                false,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: true,
                },
            ),
            // Nor may they widen the >4x absurdity guard: 1700 > 4 * 400
            // (layout) but 1700 < 4 * 500 (frame), so a frame-judged absurdity
            // test would promote this implausible read to a real minimum on the
            // confirming pass.
            (
                400,
                500,
                1700,
                false,
                true,
                AxisSizeClassification::Violation {
                    record: false,
                    suspect: false,
                },
            ),
        ];

        for (layout, frame, visible, allow_retry, was_suspected, expected) in cases {
            assert_eq!(
                classify_size_axis(
                    layout,
                    frame,
                    visible,
                    allow_retry,
                    was_suspected.then_some(visible),
                ),
                expected,
                "layout={layout}, frame={frame}, visible={visible}, allow_retry={allow_retry}"
            );
        }
    }

    fn width_measurement(
        window_id: WindowId,
        layout_w: i32,
        frame_w: i32,
        visible_w: i32,
    ) -> WindowSizeMeasurement {
        WindowSizeMeasurement {
            hwnd: HWND::default(),
            window_id,
            layout_w,
            layout_h: 400,
            layout_y: 0,
            frame_w,
            frame_h: 400,
            visible_w,
            visible_h: 400,
            visible_top: 0,
            visible_bottom: 400,
            used_insets: (0, 0, 0, 0),
            landed_insets: None,
        }
    }

    #[test]
    fn undersize_with_changed_landed_insets_retries_only_on_first_pass() {
        let measurement = WindowSizeMeasurement {
            layout_h: 1334,
            visible_w: 1253,
            visible_h: 1327,
            landed_insets: Some((7, 0, 7, 7)),
            ..width_measurement(21, 1267, 1267, 1253)
        };
        let mut suspects = HashMap::new();
        let detection =
            detect_size_violations_from_measurements(&[measurement], true, &mut suspects);
        assert_eq!(detection.inset_artifact_windows, HashSet::from([21]));

        let unchanged = WindowSizeMeasurement {
            landed_insets: Some(measurement.used_insets),
            ..measurement
        };
        let detection =
            detect_size_violations_from_measurements(&[unchanged], true, &mut HashMap::new());
        assert!(detection.inset_artifact_windows.is_empty());

        let detection =
            detect_size_violations_from_measurements(&[measurement], false, &mut HashMap::new());
        assert!(detection.inset_artifact_windows.is_empty());

        let unreadable = WindowSizeMeasurement {
            landed_insets: None,
            ..measurement
        };
        let detection =
            detect_size_violations_from_measurements(&[unreadable], true, &mut HashMap::new());
        assert!(detection.inset_artifact_windows.is_empty());
    }

    #[test]
    fn top_overhang_does_not_create_height_suspects_or_minimums() {
        let overhang = WindowSizeMeasurement {
            layout_y: -100,
            frame_h: 414,
            visible_top: -109,
            visible_bottom: 300,
            visible_h: 409,
            ..width_measurement(7, 400, 400, 520)
        };
        let bottom_control = WindowSizeMeasurement {
            layout_y: -100,
            visible_top: -100,
            visible_bottom: 309,
            visible_h: 409,
            ..width_measurement(8, 400, 400, 400)
        };
        let batch = [overhang, bottom_control];
        let mut suspects = HashMap::from([(7, (None, Some(409)))]);
        let first = detect_size_violations_from_measurements(&batch, true, &mut suspects);
        assert!(first.width_violations.is_empty());
        assert!(first.height_violations.is_empty());
        assert_eq!(first.inset_artifact_windows, HashSet::from([7]));
        assert_eq!(first.suspect_confirmation_windows, HashSet::from([7, 8]));
        assert_eq!(
            suspects,
            HashMap::from([(7, (Some(520), None)), (8, (None, Some(409)))])
        );
        let second = detect_size_violations_from_measurements(&batch, false, &mut suspects);
        let widths: Vec<_> = second
            .width_violations
            .iter()
            .map(|v| (v.window_id, v.min_width))
            .collect();
        let heights: Vec<_> = second
            .height_violations
            .iter()
            .map(|v| (v.window_id, v.min_height))
            .collect();
        assert_eq!(widths, vec![(7, 520)]);
        assert_eq!(heights, vec![(8, 409)]);
        assert!(suspects.is_empty());
    }

    #[test]
    fn top_overhang_boundary_distinguishes_top_and_bottom_offsets() {
        let (layout_y, layout_h) = (-100, 400);
        let cases = [
            ("top_2_bottom_plus_2", 2, 2, false),
            ("top_3_bottom_0", 3, 0, true),
            ("top_3_bottom_plus_2", 3, 2, true),
            ("top_3_bottom_plus_3", 3, 3, false),
            ("top_5_bottom_minus_2", 5, -2, true),
            ("top_6_bottom_minus_3", 6, -3, false),
            ("bottom_only", 0, 9, false),
            ("both_edges", 9, 9, false),
        ];
        for (label, top_above, bottom_delta, expect_ignored) in cases {
            let visible_top = layout_y - top_above;
            let visible_bottom = layout_y + layout_h + bottom_delta;
            let visible_h = visible_bottom - visible_top;
            assert!(visible_h > layout_h + VISIBLE_SIZE_TOLERANCE, "{label}");
            let measurement = WindowSizeMeasurement {
                layout_y,
                visible_top,
                visible_bottom,
                visible_h,
                ..width_measurement(7, 400, 400, 400)
            };
            let mut suspects = HashMap::new();
            let first =
                detect_size_violations_from_measurements(&[measurement], true, &mut suspects);
            assert!(first.height_violations.is_empty(), "{label}");
            assert_eq!(
                should_retry_landing_measurement(true, &first),
                !expect_ignored,
                "{label}"
            );
            let confirmed =
                detect_size_violations_from_measurements(&[measurement], false, &mut suspects);
            let heights: Vec<_> = confirmed
                .height_violations
                .iter()
                .map(|v| (v.window_id, v.min_height))
                .collect();
            assert_eq!(
                heights,
                if expect_ignored {
                    vec![]
                } else {
                    vec![(7, visible_h)]
                },
                "{label}"
            );
            assert!(suspects.is_empty(), "{label}");
        }
    }

    #[test]
    fn stacked_top_overhang_does_not_ratchet_recorded_minimum_or_neighbor() {
        use leopardwm_core_layout::Workspace;

        let viewport = Rect::new(0, 0, 1200, 810);
        let mut ws = Workspace::with_gaps(10, 0);
        ws.insert_window(1, Some(600)).unwrap();
        ws.insert_window_in_column(2, 0).unwrap();
        let initial = ws.compute_placements(viewport);
        let rect_of =
            |ps: &[WindowPlacement], id| ps.iter().find(|p| p.window_id == id).unwrap().rect;
        let (init_n, init_d) = (rect_of(&initial, 1), rect_of(&initial, 2));
        let expected = (None, init_d.y, init_d.height, init_n.y, init_n.height);
        let mut suspects = HashMap::new();
        let mut passes = Vec::new();
        for _ in 0..4 {
            let d = rect_of(&ws.compute_placements(viewport), 2);
            let (visible_top, visible_bottom) = (d.y - 9, d.y + d.height);
            let m = WindowSizeMeasurement {
                layout_h: d.height,
                layout_y: d.y,
                frame_h: d.height,
                visible_h: visible_bottom - visible_top,
                visible_top,
                visible_bottom,
                ..width_measurement(2, d.width, d.width, d.width)
            };
            let first = detect_size_violations_from_measurements(&[m], true, &mut suspects);
            let detection = if should_retry_landing_measurement(true, &first) {
                detect_size_violations_from_measurements(&[m], false, &mut suspects)
            } else {
                first
            };
            for v in &detection.height_violations {
                if ws
                    .window_column_available_height(v.window_id, viewport)
                    .is_some_and(|a| v.min_height < a)
                {
                    ws.set_window_min_height(v.window_id, v.min_height);
                }
            }
            let updated = ws.compute_placements(viewport);
            let (n, d) = (rect_of(&updated, 1), rect_of(&updated, 2));
            passes.push((ws.window_min_height(2), d.y, d.height, n.y, n.height));
        }
        assert_eq!(passes, vec![expected; 4]);
        assert!(suspects.is_empty());
    }

    #[test]
    fn test_landing_confirms_oversize_before_recording_minimums() {
        let width = width_measurement(7, 2545, 2559, 3789);
        let height = WindowSizeMeasurement {
            layout_h: 681,
            frame_h: 688,
            visible_h: 880,
            ..width_measurement(8, 2840, 2854, 2840)
        };
        let larger_oversize = width_measurement(9, 1267, 1281, 3186);
        for measurement in [width, height, larger_oversize] {
            for fits_after_retry in [true, false] {
                let mut suspects = HashMap::new();
                let first =
                    detect_size_violations_from_measurements(&[measurement], true, &mut suspects);
                assert!(first.width_violations.is_empty());
                assert!(first.height_violations.is_empty());
                assert!(should_retry_landing_measurement(true, &first));

                let confirmed = if fits_after_retry {
                    WindowSizeMeasurement {
                        visible_w: measurement.layout_w,
                        visible_h: measurement.layout_h,
                        ..measurement
                    }
                } else {
                    measurement
                };
                let second =
                    detect_size_violations_from_measurements(&[confirmed], false, &mut suspects);
                if fits_after_retry {
                    assert!(second.width_violations.is_empty());
                    assert!(second.height_violations.is_empty());
                } else if measurement.window_id == width.window_id {
                    assert_eq!(second.width_violations.len(), 1);
                    assert_eq!(second.width_violations[0].min_width, 3789);
                    assert!(second.height_violations.is_empty());
                } else if measurement.window_id == larger_oversize.window_id {
                    assert_eq!(second.width_violations.len(), 1);
                    assert_eq!(second.width_violations[0].min_width, 3186);
                    assert!(second.height_violations.is_empty());
                } else {
                    assert!(second.width_violations.is_empty());
                    assert_eq!(second.height_violations.len(), 1);
                    assert_eq!(second.height_violations[0].min_height, 880);
                }
                assert!(suspects.is_empty());
                assert!(!should_retry_landing_measurement(false, &second));
            }
        }
    }

    #[test]
    fn test_changing_oversize_is_not_a_confirmed_minimum() {
        let first_measurement = WindowSizeMeasurement {
            layout_h: 681,
            frame_h: 688,
            visible_h: 821,
            ..width_measurement(7, 2545, 2559, 3789)
        };
        let second_measurement = WindowSizeMeasurement {
            visible_w: 2978,
            visible_h: 740,
            ..first_measurement
        };
        let mut suspects = HashMap::new();
        detect_size_violations_from_measurements(&[first_measurement], true, &mut suspects);
        let second =
            detect_size_violations_from_measurements(&[second_measurement], false, &mut suspects);
        assert!(second.width_violations.is_empty());
        assert!(second.height_violations.is_empty());
        assert!(!should_retry_landing_measurement(false, &second));

        let mut settled_suspects = suspects.clone();
        let settled_measurement = WindowSizeMeasurement {
            visible_w: first_measurement.layout_w,
            visible_h: first_measurement.layout_h,
            ..first_measurement
        };
        let settled = detect_size_violations_from_measurements(
            &[settled_measurement],
            true,
            &mut settled_suspects,
        );
        assert!(settled.width_violations.is_empty());
        assert!(settled.height_violations.is_empty());
        assert!(!should_retry_landing_measurement(true, &settled));
        assert!(settled_suspects.is_empty());

        detect_size_violations_from_measurements(&[second_measurement], true, &mut suspects);
        let stable =
            detect_size_violations_from_measurements(&[second_measurement], false, &mut suspects);
        assert_eq!(stable.width_violations[0].min_width, 2978);
        assert_eq!(stable.height_violations[0].min_height, 740);
        assert!(suspects.is_empty());
    }

    #[test]
    fn test_fitting_sample_clears_suspects_even_when_another_axis_retries() {
        let oversize = WindowSizeMeasurement {
            visible_h: 700,
            ..width_measurement(7, 400, 414, 700)
        };
        for fits_height in [false, true] {
            let mut suspects = HashMap::new();
            detect_size_violations_from_measurements(&[oversize], true, &mut suspects);
            let fitting = WindowSizeMeasurement {
                visible_w: 400,
                visible_h: if fits_height { 400 } else { 700 },
                ..oversize
            };
            let peer = width_measurement(8, 400, 414, 500);
            let first =
                detect_size_violations_from_measurements(&[fitting, peer], true, &mut suspects);
            assert!(should_retry_landing_measurement(true, &first));
            let second =
                detect_size_violations_from_measurements(&[oversize], false, &mut suspects);
            assert!(second.width_violations.is_empty());
            assert_eq!(second.height_violations.is_empty(), fits_height);
            assert!(!should_retry_landing_measurement(false, &second));
        }
    }

    #[test]
    fn test_new_retry_oversize_requires_its_own_confirmation() {
        for first_width in [400, 403] {
            let mut suspects = HashMap::new();
            let first = width_measurement(7, 400, 414, first_width);
            let peer = width_measurement(8, 400, 414, 500);
            detect_size_violations_from_measurements(&[first, peer], true, &mut suspects);
            let oversize = width_measurement(7, 400, 414, 450);
            let second =
                detect_size_violations_from_measurements(&[oversize], false, &mut suspects);
            assert!(second.width_violations.is_empty());
            assert!(!should_retry_landing_measurement(false, &second));
            detect_size_violations_from_measurements(&[oversize], true, &mut suspects);
            let stable =
                detect_size_violations_from_measurements(&[oversize], false, &mut suspects);
            assert_eq!(stable.width_violations[0].min_width, 450);
        }
    }

    #[test]
    fn test_unmeasured_retry_requires_fresh_landing_confirmation() {
        let measurement = WindowSizeMeasurement {
            layout_h: 681,
            frame_h: 688,
            visible_h: 880,
            ..width_measurement(7, 2545, 2559, 3789)
        };
        let mut suspects = HashMap::new();
        let first = detect_size_violations_from_measurements(&[measurement], true, &mut suspects);
        assert!(should_retry_landing_measurement(true, &first));
        detect_size_violations_from_measurements(&[], false, &mut suspects);

        let next = detect_size_violations_from_measurements(&[measurement], true, &mut suspects);
        assert!(next.width_violations.is_empty());
        assert!(next.height_violations.is_empty());
        assert!(should_retry_landing_measurement(true, &next));
        let fitting = WindowSizeMeasurement {
            visible_w: measurement.layout_w,
            visible_h: measurement.layout_h,
            ..measurement
        };
        let confirmed = detect_size_violations_from_measurements(&[fitting], false, &mut suspects);
        assert!(confirmed.width_violations.is_empty());
        assert!(confirmed.height_violations.is_empty());
        assert!(suspects.is_empty());
    }

    #[test]
    fn test_suspect_oversize_retries_and_confirms_stable_native_minimum() {
        let measurement = width_measurement(7, 1267, 1281, 3186);
        let mut suspects = HashMap::new();

        let first = detect_size_violations_from_measurements(&[measurement], true, &mut suspects);
        assert_eq!(first.suspect_confirmation_windows, HashSet::from([7]));
        assert!(should_retry_landing_measurement(true, &first));
        assert_eq!(suspects.get(&7), Some(&(Some(measurement.visible_w), None)));

        let second = detect_size_violations_from_measurements(&[measurement], false, &mut suspects);
        assert_eq!(second.width_violations.len(), 1);
        assert_eq!(second.width_violations[0].min_width, 3186);
        assert!(suspects.is_empty());
    }

    #[test]
    fn test_suspect_oversize_rejects_absurd_second_measurement() {
        let first_measurement = width_measurement(7, 1267, 1281, 3186);
        let second_measurement = width_measurement(7, 1267, 1281, 5069);
        let mut suspects = HashMap::new();

        detect_size_violations_from_measurements(&[first_measurement], true, &mut suspects);
        let second =
            detect_size_violations_from_measurements(&[second_measurement], false, &mut suspects);
        assert!(second.width_violations.is_empty());
        assert!(suspects.is_empty());
    }

    #[test]
    fn test_mixed_measurements_share_one_retry_and_discard_first_pass_violations() {
        let mut height_violation = width_measurement(4, 400, 400, 400);
        height_violation.visible_h = 500;
        let measurements = [
            width_measurement(1, 400, 414, 403),
            width_measurement(2, 1267, 1281, 3186),
            width_measurement(3, 400, 400, 500),
            height_violation,
        ];
        let mut suspects = HashMap::new();

        let first = detect_size_violations_from_measurements(&measurements, true, &mut suspects);
        assert_eq!(first.inset_artifact_windows, HashSet::from([1]));
        assert_eq!(first.suspect_confirmation_windows, HashSet::from([2, 3, 4]));
        assert!(first.width_violations.is_empty());
        assert!(first.height_violations.is_empty());
        assert!(should_retry_landing_measurement(true, &first));

        let second = detect_size_violations_from_measurements(&measurements, false, &mut suspects);
        assert_eq!(second.width_violations.len(), 3);
        assert_eq!(
            second
                .width_violations
                .iter()
                .map(|violation| violation.window_id)
                .collect::<HashSet<_>>(),
            HashSet::from([1, 2, 3])
        );
        assert_eq!(second.height_violations.len(), 1);
        assert_eq!(second.height_violations[0].window_id, 4);
        assert_eq!(second.height_violations[0].min_height, 500);
        assert!(suspects.is_empty());
        assert!(!should_retry_landing_measurement(false, &second));
    }

    #[test]
    fn test_discarded_retry_preserves_existing_suspect_for_authoritative_confirmation() {
        let a = width_measurement(1, 1267, 1281, 3186);
        let b = width_measurement(2, 400, 414, 403);
        let mut suspects = HashMap::from([(1, (Some(a.visible_w), None))]);

        let first = detect_size_violations_from_measurements(&[a, b], true, &mut suspects);
        assert_eq!(first.inset_artifact_windows, HashSet::from([2]));
        assert!(first.width_violations.is_empty());
        assert_eq!(first.suspect_confirmation_windows, HashSet::from([1]));
        assert!(should_retry_landing_measurement(true, &first));
        assert_eq!(suspects.get(&1), Some(&(Some(a.visible_w), None)));

        let second = detect_size_violations_from_measurements(&[a, b], false, &mut suspects);
        assert!(second
            .width_violations
            .iter()
            .any(|violation| violation.window_id == 1 && violation.min_width == 3186));
        assert!(!should_retry_landing_measurement(false, &second));
        assert!(suspects.is_empty());
    }

    #[test]
    fn test_retry_disabled_suspect_is_saved_without_recursing() {
        let measurement = width_measurement(7, 1267, 1281, 3186);
        let mut suspects = HashMap::new();

        let detection =
            detect_size_violations_from_measurements(&[measurement], false, &mut suspects);
        assert_eq!(detection.suspect_confirmation_windows, HashSet::from([7]));
        assert_eq!(suspects.get(&7), Some(&(Some(measurement.visible_w), None)));
        assert!(!should_retry_landing_measurement(false, &detection));
    }

    #[test]
    fn test_inset_finalization_preserves_cache_provenance() {
        let insets = (7, 0, 7, 7);
        assert_eq!(
            inset_finalization(InsetSource::LocalCache, insets, false, true),
            InsetFinalization {
                local: false,
                global: false,
            },
            "a worker-local tuple cannot resurrect a globally-cleared DPI cache"
        );
        assert_eq!(
            inset_finalization(InsetSource::GlobalCache, insets, false, true),
            InsetFinalization {
                local: true,
                global: false,
            }
        );
        assert_eq!(
            inset_finalization(InsetSource::Fresh, insets, false, true),
            InsetFinalization {
                local: true,
                global: true,
            }
        );
        assert_eq!(
            inset_finalization(InsetSource::Fresh, insets, true, true),
            InsetFinalization {
                local: false,
                global: false,
            }
        );
    }

    #[test]
    fn test_inset_finalization_requires_a_matching_generation() {
        let insets = (7, 0, 7, 7);
        for source in [
            InsetSource::Fresh,
            InsetSource::GlobalCache,
            InsetSource::LocalCache,
        ] {
            assert_eq!(
                inset_finalization(source, insets, false, false),
                InsetFinalization {
                    local: false,
                    global: false,
                },
                "a tuple resolved before an invalidation must not be published ({source:?})"
            );
        }
    }

    /// The two generation tests below both observe the process-global
    /// `INSET_CACHE_GENERATION`, and one of them bumps it. Serialize them so the
    /// match case cannot be invalidated by the mismatch case running in parallel.
    static GENERATION_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn fresh_inset_entry(window_id: u64, generation: u64) -> DeferEntry {
        DeferEntry {
            hwnd: HWND::default(),
            window_id,
            x: 0,
            y: 0,
            w: 414,
            h: 400,
            layout_w: 400,
            layout_h: 400,
            layout_y: 0,
            insets: (7, 0, 7, 0),
            inset_source: InsetSource::Fresh,
            inset_generation: generation,
            visibility: Visibility::Visible,
            flags: SET_WINDOW_POS_FLAGS(0),
            column_index: 0,
            offscreen_rect: None,
            frame_refresh: None,
            identity: None,
        }
    }

    struct ClearPlacementOnDrop(WindowId);
    impl Drop for ClearPlacementOnDrop {
        fn drop(&mut self) {
            clear_suspected_oversize(self.0);
        }
    }

    #[test]
    fn animation_position_wait_drains_all_visible_moves() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let windows = [
            HiddenPopup::new(48, 48, 160, 120),
            HiddenPopup::new(90, 90, 160, 120),
        ];
        let _cleanup = windows
            .each_ref()
            .map(|window| ClearPlacementOnDrop(window.id));
        let move_to = |window: &HiddenPopup, x, y| unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
        };
        let mut conclusive = false;
        let mut attempts = Vec::new();
        // The first window lands before the wait starts and the second after, so a wait that
        // returns once any or the first submission lands fails, and only one move has to fit in
        // the wait's 33 ms budget on a busy machine.
        let budget = std::time::Duration::from_millis(33);
        for _ in 0..50 {
            for (window, (x, y)) in windows.iter().zip([(48, 48), (90, 90)]) {
                clear_suspected_oversize(window.id);
                move_to(window, x, y);
            }
            let placements = windows.each_ref().map(|window| {
                let entry = DeferEntry {
                    x: 300,
                    y: 100,
                    ..fresh_inset_entry(window.id, 0)
                };
                record_async_position(&entry, observed_async_position(window.hwnd));
                offscreen_placement(
                    window.id,
                    Rect::new(400, 100, 160, 120),
                    Visibility::Visible,
                )
            });
            move_to(&windows[0], 300, 100);
            let (started, second_move, issued, returned, observed) = std::thread::scope(|scope| {
                let (ready_tx, ready_rx) = std::sync::mpsc::channel();
                let waiter = scope.spawn(move || {
                    ready_tx.send(std::time::Instant::now()).unwrap();
                    wait_for_animation_positions(&placements, || false);
                    let returned = std::time::Instant::now();
                    let observed = placements.map(|placement| {
                        observed_async_position(window_id_to_hwnd(placement.window_id).unwrap())
                    });
                    (returned, observed)
                });
                let started = ready_rx.recv().unwrap();
                // Leave an early-returning wait time to return before the move begins.
                while started.elapsed() < std::time::Duration::from_millis(5) {
                    std::hint::spin_loop();
                }
                let second_move = std::time::Instant::now();
                move_to(&windows[1], 300, 100);
                let issued = std::time::Instant::now();
                let (returned, observed) = waiter.join().unwrap();
                (started, second_move, issued, returned, observed)
            });
            let issued_after_start = issued.duration_since(started);
            attempts.push((
                second_move.checked_duration_since(started),
                issued_after_start,
            ));
            // The wait cannot time out before the move begins inside its budget.
            if second_move.duration_since(started) < budget {
                assert!(
                    returned >= second_move,
                    "the wait returned before the second move was issued"
                );
            }
            // A delayed producer can legitimately miss the shared 33 ms cap.
            if issued_after_start > std::time::Duration::from_millis(20) {
                continue;
            }
            eprintln!(
                "animation drain: inconclusive_retries={}",
                attempts.len() - 1
            );
            assert_eq!(observed, [Some((300, 100)); 2]);
            conclusive = true;
            break;
        }
        assert!(
            conclusive,
            "every attempt was inconclusive: (second-move delay, second-move completion delay) {attempts:?}"
        );
        // Waiting must not retire evidence needed by later owner/self-move probes.
        for window in &windows {
            assert!(lock_async_positions()
                .as_ref()
                .unwrap()
                .contains_key(&window.id));
        }
    }

    #[test]
    fn animation_position_wait_has_one_budget_and_preserves_pending_filter() {
        use std::time::{Duration, Instant};

        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let windows: Vec<_> = (0..12)
            .map(|_| HiddenPopup::new(48, 48, 160, 120))
            .collect();
        let _cleanup: Vec<_> = windows
            .iter()
            .map(|window| ClearPlacementOnDrop(window.id))
            .collect();
        let entries: Vec<_> = windows
            .iter()
            .map(|window| {
                let entry = DeferEntry {
                    x: 300,
                    y: 100,
                    flags: SWP_ASYNCWINDOWPOS,
                    ..fresh_inset_entry(window.id, 0)
                };
                record_async_position(&entry, Some((48, 48)));
                entry
            })
            .collect();
        let placements: Vec<_> = windows
            .iter()
            .map(|window| {
                offscreen_placement(
                    window.id,
                    Rect::new(400, 100, 160, 120),
                    Visibility::Visible,
                )
            })
            .collect();
        let before = lock_async_positions().clone();
        let start = Instant::now();
        wait_for_animation_positions(&placements, || false);
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(33), "{elapsed:?}");
        assert!(
            elapsed < Duration::from_millis(250),
            "per-window waits: {elapsed:?}"
        );
        for window in &windows {
            assert!(
                lock_async_positions().as_ref().unwrap()[&window.id]
                    == before.as_ref().unwrap()[&window.id]
            );
            assert!(!mover::is_marked(window.id));
        }
        let pending = pending_async_entries(&entries, false);
        assert!(windows
            .iter()
            .all(|window| pending.pending.contains(&window.id)));
    }

    #[test]
    fn animation_position_wait_excludes_deferred_and_nonvisible_moves() {
        use std::cell::Cell;
        use std::time::Instant;

        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = lock_cloak_set_tests();
        for excluded in [
            "offscreen",
            "parked",
            "sentinel",
            "mover",
            "owner_wait",
            "unresponsive",
            "drained",
            "expired",
            "absent",
        ] {
            let window = HiddenPopup::new(48, 48, 160, 120);
            let _cleanup = ClearPlacementOnDrop(window.id);
            let _membership = CloakMembershipGuard::claim(window.id);
            let entry = DeferEntry {
                x: if excluded == "drained" { 48 } else { 300 },
                y: if excluded == "drained" { 48 } else { 100 },
                ..fresh_inset_entry(window.id, 0)
            };
            if excluded != "absent" {
                record_async_position(&entry, Some((48, 48)));
            }
            let mut placement = offscreen_placement(
                window.id,
                Rect::new(400, 100, 160, 120),
                Visibility::Visible,
            );
            let owner_thread = unsafe { GetWindowThreadProcessId(window.hwnd, None) };
            match excluded {
                "offscreen" => placement.visibility = Visibility::OffScreenLeft,
                "parked" => mark_placement_parked(window.id),
                "mover" => mover::mark(window.id),
                "owner_wait" | "expired" | "sentinel" => {
                    let mut guard = lock_async_positions();
                    let submission = guard.as_mut().unwrap().get_mut(&window.id).unwrap();
                    match excluded {
                        "owner_wait" => submission.wait_for_owner = true,
                        "expired" => {
                            submission.first_submitted =
                                Instant::now() - ASYNC_POSITION_PENDING_LIMIT
                        }
                        _ => {
                            submission.x = crate::MOVE_OFFSCREEN_SENTINEL_COORD;
                            submission.y = crate::MOVE_OFFSCREEN_SENTINEL_COORD;
                        }
                    }
                }
                "unresponsive" => {
                    PLACEMENT_OWNER_ANSWERS
                        .lock()
                        .unwrap_or_else(crate::recover_poisoned_mutex)
                        .get_or_insert_with(HashMap::new)
                        .insert(
                            owner_thread,
                            PlacementOwnerAnswer {
                                probed_at: Instant::now(),
                                answered: Some(false),
                            },
                        );
                }
                _ => {}
            }
            let polls = Cell::new(0);
            wait_for_animation_positions(&[placement], || {
                polls.set(polls.get() + 1);
                false
            });
            if excluded == "unresponsive" {
                PLACEMENT_OWNER_ANSWERS
                    .lock()
                    .unwrap_or_else(crate::recover_poisoned_mutex)
                    .as_mut()
                    .unwrap()
                    .remove(&owner_thread);
            }
            assert!(
                polls.get() <= 3,
                "waited for {excluded}: {} polls",
                polls.get()
            );
        }
    }

    #[test]
    fn animation_position_wait_observes_cancellation() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        record_async_position(&fresh_inset_entry(window.id, 0), Some((48, 48)));
        let placement = offscreen_placement(
            window.id,
            Rect::new(400, 100, 160, 120),
            Visibility::Visible,
        );
        let polls = std::cell::Cell::new(0);
        wait_for_animation_positions(&[placement], || {
            polls.set(polls.get() + 1);
            polls.get() >= 4
        });
        assert_eq!(polls.get(), 4);
        assert!(pending_async_position(window.id));
    }

    fn prepare_self_move_owner_probe(window: &HiddenPopup) {
        assert!(!mover::pending(window.id));
        let submission = lock_async_positions().as_ref().unwrap()[&window.id];
        assert!(!submission.wait_for_owner);
        assert!(submission.last_submitted.elapsed() >= RESPONSIVE_OWNER_DRAIN_WAIT);
        assert!(placement_owner_answers(window.hwnd, 50));
        let owner_thread = unsafe { GetWindowThreadProcessId(window.hwnd, None) };
        // A previous test can leave an unanswered probe cached under a reused owner thread ID.
        if let Some(answers) = PLACEMENT_OWNER_ANSWERS
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex)
            .as_mut()
        {
            answers.remove(&owner_thread);
        }
    }

    #[test]
    fn expired_queued_move_is_removed_by_pending_position() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let entry = DeferEntry {
            hwnd: window.hwnd,
            x: 300,
            y: 100,
            flags: SWP_ASYNCWINDOWPOS,
            ..fresh_inset_entry(window.id, 0)
        };
        record_async_position(&entry, Some((48, 48)));
        lock_async_positions()
            .as_mut()
            .unwrap()
            .get_mut(&window.id)
            .unwrap()
            .first_submitted = std::time::Instant::now()
            - ASYNC_POSITION_PENDING_LIMIT
            - std::time::Duration::from_millis(1);

        assert!(!pending_async_position(window.id));
        assert!(
            !lock_async_positions()
                .as_ref()
                .unwrap()
                .contains_key(&window.id),
            "expired queued move survived the public checker"
        );
        assert!(!mover::is_marked(window.id));
    }

    #[test]
    fn expired_queued_move_is_removed_by_pending_entries() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let entry = DeferEntry {
            hwnd: window.hwnd,
            x: 300,
            y: 100,
            flags: SWP_ASYNCWINDOWPOS,
            ..fresh_inset_entry(window.id, 0)
        };
        record_async_position(&entry, Some((48, 48)));
        lock_async_positions()
            .as_mut()
            .unwrap()
            .get_mut(&window.id)
            .unwrap()
            .first_submitted = std::time::Instant::now()
            - ASYNC_POSITION_PENDING_LIMIT
            - std::time::Duration::from_millis(1);

        let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
        assert!(deferrals.pending.is_empty());
        assert!(deferrals.probe_expired.is_empty());
        assert!(
            !lock_async_positions()
                .as_ref()
                .unwrap()
                .contains_key(&window.id),
            "expired queued move survived the batch checker"
        );
        assert!(!mover::is_marked(window.id));
    }

    #[test]
    fn expired_queued_move_resubmission_marks_never_applying_owner() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for probe_via_entries in [false, true] {
            let window = HiddenPopup::new(48, 48, 160, 120);
            let _cleanup = ClearPlacementOnDrop(window.id);
            let mut entry = DeferEntry {
                hwnd: window.hwnd,
                x: 300,
                y: 100,
                flags: SWP_ASYNCWINDOWPOS,
                ..fresh_inset_entry(window.id, 0)
            };
            record_async_position(&entry, Some((90, 90)));
            {
                let mut guard = lock_async_positions();
                let previous = guard.as_mut().unwrap().get_mut(&window.id).unwrap();
                previous.first_submitted = std::time::Instant::now()
                    - ASYNC_POSITION_PENDING_LIMIT
                    - std::time::Duration::from_millis(1);
                previous.synchronous = true;
            }
            entry.x = 500;
            entry.flags |= SWP_NOSIZE;
            let before = std::time::Instant::now();
            record_async_position(&entry, observed_async_position(window.hwnd));
            let fresh = lock_async_positions().as_ref().unwrap()[&window.id];
            std::thread::sleep(RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10));
            prepare_self_move_owner_probe(&window);
            if probe_via_entries {
                let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
                assert!(deferrals.pending.is_empty());
                assert!(deferrals.probe_expired.contains(&window.id));
            } else {
                assert!(!pending_async_position(window.id));
            }
            assert!(
                mover::is_marked(window.id),
                "an expired predecessor prevented marking a never-applying owner"
            );
            assert!(fresh.first_submitted >= before);
            assert_eq!(fresh.origin, Some((48, 48)));
            assert!(!fresh.synchronous);
            assert_eq!(fresh.size, None);
        }
    }

    #[test]
    fn expired_queued_move_replacement_credits_observed_drain_once() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let mut entry = DeferEntry {
            hwnd: window.hwnd,
            x: 300,
            y: 100,
            flags: SWP_ASYNCWINDOWPOS | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            ..fresh_inset_entry(window.id, 0)
        };
        record_async_position(&entry, observed_async_position(window.hwnd));
        unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                entry.x,
                entry.y,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
        }
        assert_eq!(observed_async_position(window.hwnd), Some((300, 100)));
        lock_async_positions()
            .as_mut()
            .unwrap()
            .get_mut(&window.id)
            .unwrap()
            .first_submitted = std::time::Instant::now()
            - ASYNC_POSITION_PENDING_LIMIT
            - std::time::Duration::from_millis(1);

        for (target, should_mark) in [(500, false), (700, true)] {
            entry.x = target;
            record_async_position(&entry, observed_async_position(window.hwnd));
            std::thread::sleep(RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10));
            prepare_self_move_owner_probe(&window);
            let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
            assert!(deferrals.probe_expired.contains(&window.id));
            assert!(deferrals.pending.is_empty());
            assert_eq!(
                mover::is_marked(window.id),
                should_mark,
                "replacement did not preserve single-use drain credit"
            );
        }
    }

    #[test]
    fn queued_move_credit_forgives_one_stall_per_drain_and_resets_on_unmanage() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        #[derive(Clone, Copy, Debug)]
        enum AfterDrain {
            StallTwice,
            RecoverBetweenStalls,
            EndLifetime,
        }
        for drain_via_entries in [false, true] {
            for scenario in [
                AfterDrain::StallTwice,
                AfterDrain::RecoverBetweenStalls,
                AfterDrain::EndLifetime,
            ] {
                let window = HiddenPopup::new(48, 48, 160, 120);
                let _cleanup = ClearPlacementOnDrop(window.id);
                let mut entry = DeferEntry {
                    hwnd: window.hwnd,
                    x: 300,
                    y: 100,
                    w: 160,
                    h: 120,
                    flags: SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER,
                    ..fresh_inset_entry(window.id, 0)
                };
                let apply_and_drain = |entry: &DeferEntry| {
                    record_async_position(entry, observed_async_position(window.hwnd));
                    unsafe {
                        SetWindowPos(
                            window.hwnd,
                            None,
                            entry.x,
                            entry.y,
                            0,
                            0,
                            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                        )
                        .unwrap();
                    }
                    assert_eq!(
                        observed_async_position(window.hwnd),
                        Some((entry.x, entry.y))
                    );
                    if drain_via_entries {
                        let deferrals = pending_async_entries(std::slice::from_ref(entry), true);
                        assert!(deferrals.pending.is_empty());
                        assert!(deferrals.probe_expired.is_empty());
                    } else {
                        assert!(!pending_async_position(window.id));
                    }
                    assert!(!lock_async_positions()
                        .as_ref()
                        .unwrap()
                        .contains_key(&window.id));
                };
                let stall = |entry: &DeferEntry| {
                    record_async_position(entry, observed_async_position(window.hwnd));
                    std::thread::sleep(
                        RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10),
                    );
                    prepare_self_move_owner_probe(&window);
                    if drain_via_entries {
                        assert!(!pending_async_position(window.id));
                    } else {
                        let deferrals = pending_async_entries(std::slice::from_ref(entry), true);
                        assert!(deferrals.probe_expired.contains(&window.id));
                        assert!(deferrals.pending.is_empty());
                    }
                    assert!(!lock_async_positions()
                        .as_ref()
                        .unwrap()
                        .contains_key(&window.id));
                };
                apply_and_drain(&entry);
                entry.x = 500;
                if matches!(scenario, AfterDrain::EndLifetime) {
                    clear_suspected_oversize(window.id);
                    stall(&entry);
                    assert!(
                        mover::is_marked(window.id),
                        "unspent credit survived unmanagement"
                    );
                    continue;
                }

                stall(&entry);
                assert!(
                    !mover::is_marked(window.id),
                    "the first stalled burst was not forgiven"
                );
                if matches!(scenario, AfterDrain::RecoverBetweenStalls) {
                    apply_and_drain(&entry);
                    entry.x = 700;
                }
                stall(&entry);
                assert_eq!(
                    mover::is_marked(window.id),
                    matches!(scenario, AfterDrain::StallTwice),
                    "unexpected marking after the second stall ({scenario:?}, drain_via_entries={drain_via_entries})",
                );
            }
        }
    }

    #[test]
    fn queued_move_noop_drain_does_not_credit_never_applying_owner() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for drain_via_entries in [false, true] {
            let window = HiddenPopup::new(48, 48, 160, 120);
            let _cleanup = ClearPlacementOnDrop(window.id);
            let mut entry = DeferEntry {
                hwnd: window.hwnd,
                x: 48,
                y: 48,
                flags: SWP_ASYNCWINDOWPOS | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                ..fresh_inset_entry(window.id, 0)
            };
            record_async_position(&entry, Some((48, 48)));
            if drain_via_entries {
                let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
                assert!(deferrals.pending.is_empty());
                assert!(deferrals.probe_expired.is_empty());
            } else {
                assert!(!pending_async_position(window.id));
            }
            assert!(!lock_async_positions()
                .as_ref()
                .unwrap()
                .contains_key(&window.id));

            entry.x = 300;
            record_async_position(&entry, observed_async_position(window.hwnd));
            std::thread::sleep(RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10));
            prepare_self_move_owner_probe(&window);
            let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
            assert!(deferrals.probe_expired.contains(&window.id));
            assert!(
                mover::is_marked(window.id),
                "a no-op earned queued-move credit"
            );
        }
    }

    pub(super) fn run_in_placement_test_process(
        test_name: &str,
        configure: impl FnOnce(&mut std::process::Command),
    ) -> bool {
        const CHILD_ENV: &str = "LEOPARDWM_TEST_PLACEMENT_CHILD";
        if std::env::var(CHILD_ENV).as_deref() == Ok(test_name) {
            return false;
        }
        fn drain(
            mut pipe: impl std::io::Read + Send + 'static,
        ) -> std::sync::mpsc::Receiver<String> {
            let (sender, receiver) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
            });
            receiver
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD_ENV, test_name)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        configure(&mut command);
        let mut child = command.spawn().unwrap();
        let stdout = drain(child.stdout.take().unwrap());
        let stderr = drain(child.stderr.take().unwrap());
        let started = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if started.elapsed() >= std::time::Duration::from_secs(30) {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        let stdout = stdout
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or_default();
        let stderr = stderr
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or_default();
        match status {
            None => panic!(
                "placement test child exceeded its deadline: {test_name}:\n{stderr}\n{stdout}"
            ),
            Some(status) => assert!(
                status.success(),
                "placement test child failed: {test_name}: {status}\n{stderr}\n{stdout}"
            ),
        }
        true
    }

    #[test]
    fn window_ops_records_a_live_foreign_window() {
        use crate::window_ops::{self, WindowOpCounters};

        const FIXTURE_ENV: &str = "LEOPARDWM_TEST_WINDOW_OPS_FOREIGN_FIXTURE";
        let mut fixture = None;
        if run_in_placement_test_process(
            "placement::tests::window_ops_records_a_live_foreign_window",
            |command| {
                let window = fixture.insert(HiddenPopup::new(48, 48, 160, 120));
                command.env(FIXTURE_ENV, window.id.to_string());
            },
        ) {
            return;
        }

        let _filter = window_ops::isolate_current_thread();
        let foreign =
            window_id_to_hwnd(std::env::var(FIXTURE_ENV).unwrap().parse().unwrap()).unwrap();
        window_ops::record_set_window_pos("t::foreign_swp", foreign, SWP_NOZORDER | SWP_NOACTIVATE);
        window_ops::record_post_message("t::foreign_post", foreign);

        let snapshot = window_ops::snapshot();
        assert_eq!(
            snapshot.foreign,
            WindowOpCounters {
                raw_api_calls: 1,
                move_resize: 1,
                cross_process_msgs: 1,
                ..Default::default()
            }
        );
        assert_eq!(snapshot.self_ops, WindowOpCounters::default());
        assert_eq!(snapshot.invalid_hwnd_calls, 0);
        assert_eq!(snapshot.sites.len(), 2);
        assert!(snapshot.sites.iter().all(|site| site.foreign));
        assert!(snapshot.sites.iter().any(|site| {
            site.site == "t::foreign_swp"
                && site.api == "SetWindowPos"
                && site.counters.move_resize == 1
        }));
        assert!(snapshot.sites.iter().any(|site| {
            site.site == "t::foreign_post"
                && site.api == "PostMessageW"
                && site.counters.cross_process_msgs == 1
        }));
    }

    #[test]
    fn async_position_batch_moves_valid_windows_without_committing_a_deferred_batch() {
        let _filter = crate::window_ops::isolate_current_thread();
        if run_in_placement_test_process(
            "placement::tests::async_position_batch_moves_valid_windows_without_committing_a_deferred_batch",
            |_| {},
        ) {
            return;
        }
        let first = HiddenPopup::new(48, 48, 160, 120);
        let second = HiddenPopup::new(60, 60, 160, 120);
        let flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER;
        let entries = [
            DeferEntry {
                hwnd: first.hwnd,
                x: 240,
                y: 120,
                flags: flags | SWP_NOSIZE,
                ..fresh_inset_entry(first.id, 0)
            },
            DeferEntry {
                flags,
                ..fresh_inset_entry(0, 0)
            },
            DeferEntry {
                hwnd: second.hwnd,
                x: 340,
                y: 160,
                w: 200,
                h: 140,
                flags: flags | SWP_FRAMECHANGED,
                ..fresh_inset_entry(second.id, 0)
            },
        ];

        let failures = position_entries_batch(&entries);
        let snap = crate::window_ops::snapshot();

        assert_eq!(failures, HashSet::from([0]));
        assert_eq!(first.rect(), Rect::new(240, 120, 160, 120));
        assert_eq!(second.rect(), Rect::new(340, 160, 200, 140));
        assert_eq!(snap.defer_batch_commits, 0);
        assert!(snap.sites.iter().all(|site| site.api != "DeferWindowPos"));
    }

    #[test]
    fn dwm_cloak_skips_foreign_and_invalid_windows_but_preserves_own_cloak() {
        use windows::Win32::Graphics::Dwm::DWMWA_CLOAKED;

        const FOREIGN_FIXTURE: &str = "LEOPARDWM_TEST_FOREIGN_CLOAK_FIXTURE";
        let _filter = crate::window_ops::isolate_current_thread();
        let own = HiddenPopup::new(48, 48, 160, 120);
        if run_in_placement_test_process(
            "placement::tests::dwm_cloak_skips_foreign_and_invalid_windows_but_preserves_own_cloak",
            |command| {
                command.env(FOREIGN_FIXTURE, own.id.to_string());
            },
        ) {
            return;
        }
        let foreign =
            window_id_to_hwnd(std::env::var(FOREIGN_FIXTURE).unwrap().parse().unwrap()).unwrap();
        let mut foreign_pid = 0;
        assert_ne!(
            unsafe { GetWindowThreadProcessId(foreign, Some(&mut foreign_pid)) },
            0
        );
        assert_ne!(foreign_pid, std::process::id());
        let app_cloaked = |hwnd| {
            let mut flags = 0u32;
            unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&mut flags as *mut u32).cast(),
                    std::mem::size_of_val(&flags) as u32,
                )
                .unwrap();
            }
            flags & 1 != 0
        };

        unsafe {
            for cloaked in [true, false] {
                dwm_set_cloak(HWND(std::ptr::null_mut()), cloaked);
                dwm_set_cloak(foreign, cloaked);
            }
            dwm_set_cloak(own.hwnd, true);
        }
        assert!(app_cloaked(own.hwnd));
        assert!(!app_cloaked(foreign));
        unsafe { dwm_set_cloak(own.hwnd, false) };
        assert!(!app_cloaked(own.hwnd));
        let snap = crate::window_ops::snapshot();

        assert_eq!(snap.foreign.cloak, 0);
        assert_eq!(snap.invalid_hwnd_calls, 0);
        assert_eq!(snap.self_ops.cloak, 2);
    }

    #[test]
    fn landing_reseats_foreign_surface_without_live_animation_frames() {
        use std::time::{Duration, Instant};
        use windows::core::w;
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
            PostMessageW, PostQuitMessage, RegisterClassW, MSG, WM_CLOSE, WNDCLASSW, WS_CHILD,
            WS_POPUP,
        };

        const HANDLES: &str = "LEOPARDWM_TEST_RESEAT_HANDLES";
        if let Ok(handles) = std::env::var(HANDLES) {
            let _owner_sweep = OWNER_SWEEP.read().unwrap();
            let _cloak = lock_cloak_set_tests();
            let (parent, child) = handles.split_once(',').unwrap();
            let parent = parent.parse().unwrap();
            let child = child.parse().unwrap();
            let offset = || {
                let parent = crate::get_window_chrome_rect(parent).unwrap();
                let child = crate::get_window_chrome_rect(child).unwrap();
                (child.x - parent.x, child.y - parent.y)
            };
            assert_eq!(offset(), (12, 17));
            let placement = offscreen_placement(
                parent,
                Rect::new(-9000, -9000, 240, 180),
                Visibility::Visible,
            );
            apply_placements(&[placement], &PlatformConfig::default(), None, true).unwrap();
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let current = offset();
                if current == (0, 0) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "surface remains offset: {current:?}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        unsafe extern "system" fn fixture_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_CLOSE {
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let owner = std::thread::spawn(move || unsafe {
            let parent_class = w!("Chrome_WidgetWin_LeopardWMSurfaceFixture");
            let child_class = w!("Intermediate D3D Window");
            for class in [parent_class, child_class] {
                assert_ne!(
                    RegisterClassW(&WNDCLASSW {
                        lpfnWndProc: Some(fixture_proc),
                        lpszClassName: class,
                        ..Default::default()
                    }),
                    0
                );
            }
            let parent = CreateWindowExW(
                Default::default(),
                parent_class,
                None,
                WS_POPUP,
                -10000,
                -10000,
                240,
                180,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let child = CreateWindowExW(
                Default::default(),
                child_class,
                None,
                WS_CHILD,
                12,
                17,
                100,
                80,
                Some(parent),
                None,
                None,
                None,
            )
            .unwrap();
            tx.send((parent.0 as usize, child.0 as usize)).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                DispatchMessageW(&msg);
            }
            DestroyWindow(parent).unwrap();
        });
        let (parent, child) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let result =
            std::panic::catch_unwind(|| {
                run_in_placement_test_process(
                "placement::tests::landing_reseats_foreign_surface_without_live_animation_frames",
                |cmd| { cmd.env(HANDLES, format!("{parent},{child}")); },
            );
            });
        let hwnd = HWND(parent as *mut _);
        crate::window_ops::record_post_message("test::surface_reseat_fixture", hwnd);
        unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
        owner.join().unwrap();
        if let Err(panic) = result {
            std::panic::resume_unwind(panic);
        }
    }

    #[test]
    fn failed_deferred_batch_does_not_leak_user_objects() {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetGuiResources, GR_USEROBJECTS,
        };

        if run_in_placement_test_process(
            "placement::tests::failed_deferred_batch_does_not_leak_user_objects",
            |_| {},
        ) {
            return;
        }
        let window = HiddenPopup::new(48, 48, 160, 120);
        let suffix_window = HiddenPopup::new(60, 60, 160, 120);
        let entries = [
            DeferEntry {
                hwnd: window.hwnd,
                x: 300,
                y: 100,
                flags: SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                ..fresh_inset_entry(window.id, 0)
            },
            fresh_inset_entry(0, 0),
            DeferEntry {
                hwnd: suffix_window.hwnd,
                x: 500,
                y: 200,
                flags: SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                ..fresh_inset_entry(suffix_window.id, 0)
            },
        ];
        let user_objects = || unsafe { GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS) };
        let before = user_objects();
        for _ in 0..256 {
            let failures = position_entries_batch(&entries);
            assert_eq!(failures, HashSet::from([0]));
        }
        let after = user_objects();
        let growth = i64::from(after) - i64::from(before);
        println!("USER objects: before={before}, after={after}, growth={growth}");
        assert_eq!(growth, 0, "failed batches leaked USER objects");
        assert_eq!(observed_async_position(window.hwnd), Some((300, 100)));
        assert_eq!(
            observed_async_position(suffix_window.hwnd),
            Some((500, 200))
        );
    }

    #[test]
    fn queued_move_synchronous_landing_does_not_credit_never_applying_owner() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (drain_via_entries, observe_during_batch) in
            [(false, false), (true, false), (false, true)]
        {
            let window = HiddenPopup::new(48, 48, 160, 120);
            let _cleanup = ClearPlacementOnDrop(window.id);
            let mut entry = DeferEntry {
                hwnd: window.hwnd,
                x: 300,
                y: 100,
                flags: SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                ..fresh_inset_entry(window.id, 0)
            };
            let (applied, failures, _) = position_entries_with_pending(
                std::slice::from_ref(&entry),
                true,
                &AsyncPositionDeferrals::default(),
                &mut HashMap::new(),
                &HashMap::new(),
                true,
                |_| Ok(()),
                |entries| {
                    assert_eq!(entries.len(), 1);
                    let failures = position_entries_batch(entries);
                    if observe_during_batch {
                        assert!(!pending_async_position(window.id));
                    }
                    failures
                },
            );
            assert_eq!(applied, 1);
            assert!(failures.is_empty());
            assert_eq!(observed_async_position(window.hwnd), Some((300, 100)));
            // Repeated endpoint bookkeeping must retain the synchronous landing's ambiguity.
            record_async_position(&entry, observed_async_position(window.hwnd));
            if drain_via_entries {
                let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
                assert!(deferrals.pending.is_empty());
                assert!(deferrals.probe_expired.is_empty());
            } else {
                assert!(!pending_async_position(window.id));
            }
            assert!(!lock_async_positions()
                .as_ref()
                .unwrap()
                .contains_key(&window.id));

            entry.x = 500;
            entry.flags |= SWP_ASYNCWINDOWPOS;
            record_async_position(&entry, observed_async_position(window.hwnd));
            std::thread::sleep(RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10));
            prepare_self_move_owner_probe(&window);
            let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
            assert!(deferrals.probe_expired.contains(&window.id));
            assert!(
                mover::is_marked(window.id),
                "a synchronous landing earned queued-move credit"
            );
        }
    }

    #[test]
    fn queued_move_direct_position_does_not_credit_never_applying_owner() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let target = Rect::new(300, 100, 160, 120);
        let mut entry = DeferEntry {
            hwnd: window.hwnd,
            x: target.x,
            y: target.y,
            w: target.width,
            h: target.height,
            flags: SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER,
            ..fresh_inset_entry(window.id, 0)
        };
        record_async_position(&entry, observed_async_position(window.hwnd));
        crate::visibility::position_window(window.id, target).unwrap();
        assert_eq!(window.rect(), target);
        assert!(!pending_async_position(window.id));
        assert!(!lock_async_positions()
            .as_ref()
            .unwrap()
            .contains_key(&window.id));

        entry.x = 500;
        record_async_position(&entry, observed_async_position(window.hwnd));
        std::thread::sleep(RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10));
        prepare_self_move_owner_probe(&window);
        let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
        assert!(deferrals.probe_expired.contains(&window.id));
        assert!(
            mover::is_marked(window.id),
            "direct synchronous positioning earned queued-move credit"
        );
    }

    #[test]
    fn owner_self_move_before_async_bookkeeping_does_not_mark() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (endpoint, retire_submission) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let window = HiddenPopup::new(48, 48, 160, 120);
            let _cleanup = ClearPlacementOnDrop(window.id);
            let entry = DeferEntry {
                hwnd: window.hwnd,
                window_id: window.id,
                x: 300,
                y: 100,
                w: 160,
                h: 120,
                flags: SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER,
                ..fresh_inset_entry(window.id, 0)
            };
            if retire_submission {
                record_async_position(&entry, Some((48, 48)));
            }
            let apply_then_move = |entry: &DeferEntry| unsafe {
                SetWindowPos(
                    entry.hwnd,
                    None,
                    entry.x,
                    entry.y,
                    entry.w,
                    entry.h,
                    entry.flags,
                )
                .unwrap();
                assert_eq!(observed_async_position(entry.hwnd), Some((300, 100)));
                if retire_submission {
                    assert!(!pending_async_position(entry.window_id));
                }
                SetWindowPos(
                    entry.hwnd,
                    None,
                    90,
                    90,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .unwrap();
            };
            let deferrals = AsyncPositionDeferrals {
                pending: if endpoint {
                    HashSet::from([window.id])
                } else {
                    HashSet::new()
                },
                ..Default::default()
            };
            let (_, failures, _) = position_entries_with_pending(
                std::slice::from_ref(&entry),
                false,
                &deferrals,
                &mut HashMap::new(),
                &HashMap::new(),
                true,
                |entry| {
                    assert!(endpoint);
                    apply_then_move(entry);
                    Ok(())
                },
                |entries| {
                    assert_eq!(entries.len(), usize::from(!endpoint));
                    for entry in entries {
                        apply_then_move(entry);
                    }
                    HashSet::new()
                },
            );
            assert!(failures.is_empty());
            assert_eq!(observed_async_position(window.hwnd), Some((90, 90)));
            std::thread::sleep(RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10));
            prepare_self_move_owner_probe(&window);
            let deferrals = pending_async_entries(std::slice::from_ref(&entry), true);
            assert!(deferrals.probe_expired.contains(&window.id));
            assert!(
                !mover::is_marked(window.id),
                "owner that applied a move and self-moved before bookkeeping was marked (endpoint={endpoint}, retire_submission={retire_submission})"
            );
        }
    }

    #[test]
    fn queued_owner_self_move_after_owner_wait_does_not_mark() {
        let _owner_sweep = OWNER_SWEEP
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        crate::visibility::queue_window_offscreen(window.id).unwrap();
        assert_eq!(
            observed_async_position(window.hwnd),
            Some((
                crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                crate::MOVE_OFFSCREEN_SENTINEL_COORD
            )),
        );
        unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                90,
                90,
                0,
                0,
                SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
            )
            .unwrap();
        }
        let deferrals = probe_placement_owners(&[], true);
        assert!(deferrals.unresponsive.is_empty());
        assert!(deferrals.wait_for_owner.is_empty());
        assert!(!lock_async_positions().as_ref().unwrap()[&window.id].wait_for_owner);
        std::thread::sleep(RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(10));
        prepare_self_move_owner_probe(&window);
        assert!(!pending_async_position(window.id));
        assert!(
            !mover::is_marked(window.id),
            "queued owner that applied its move and self-moved was marked after owner wait cleared",
        );
    }

    #[test]
    fn retry_preserves_first_capture_and_captures_new_landing() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let first = HiddenPopup::new(48, 48, 160, 120);
        let later = HiddenPopup::new(60, 60, 160, 120);
        let new_landing = HiddenPopup::new(72, 72, 160, 120);
        let other_class = unsafe {
            use windows::core::w;
            use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, WS_POPUP};
            let hwnd = CreateWindowExW(
                Default::default(),
                w!("BUTTON"),
                None,
                WS_POPUP,
                0,
                0,
                160,
                120,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            HiddenPopup {
                hwnd,
                id: hwnd.0 as usize as u64,
            }
        };
        let original_class = window_class_name(first.hwnd);
        assert_ne!(original_class, window_class_name(other_class.hwnd));
        crate::window_identity::stamp_managed_lifetime_token(first.id).unwrap();
        crate::window_identity::stamp_managed_lifetime_token(later.id).unwrap();
        let entries = [first.hwnd, later.hwnd].map(|hwnd| DeferEntry {
            hwnd,
            ..fresh_inset_entry(hwnd.0 as usize as u64, 0)
        });
        let mut captured = HashMap::new();
        assert!(!lands_synchronously(
            &entries[1],
            &HashSet::from([later.id])
        ));
        capture_pre_move_windows(&entries, &mut captured);
        assert!(!captured.contains_key(&new_landing.id));
        assert!(captured[&first.id].matches(first.hwnd));
        assert!(captured
            .get(&later.id)
            .is_some_and(|saved| saved.matches(later.hwnd)));
        crate::window_identity::stamp_managed_lifetime_token(first.id).unwrap();
        crate::window_identity::stamp_managed_lifetime_token(later.id).unwrap();
        let retry_entries = [
            DeferEntry {
                hwnd: other_class.hwnd,
                ..fresh_inset_entry(first.id, 0)
            },
            DeferEntry {
                hwnd: later.hwnd,
                ..fresh_inset_entry(later.id, 0)
            },
            DeferEntry {
                hwnd: new_landing.hwnd,
                ..fresh_inset_entry(new_landing.id, 0)
            },
        ];
        assert!(lands_synchronously(&retry_entries[1], &HashSet::new()));
        capture_pre_move_windows(&retry_entries, &mut captured);
        assert_eq!(captured[&first.id].class, original_class);
        assert!(!captured[&first.id].matches(first.hwnd));
        assert!(!captured[&later.id].matches(later.hwnd));
        assert!(captured[&new_landing.id].matches(new_landing.hwnd));
    }

    #[test]
    fn nudge_rejects_changed_identity_before_or_between_resizes() {
        use std::cell::Cell;
        use std::sync::OnceLock;
        use windows::core::w;
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, RegisterClassW, WM_WINDOWPOSCHANGED, WNDCLASSW,
            WS_POPUP,
        };

        thread_local! {
            static TRACK: Cell<bool> = const { Cell::new(false) };
            static RESTAMP: Cell<bool> = const { Cell::new(false) };
            static RESIZES: Cell<u32> = const { Cell::new(0) };
        }
        unsafe extern "system" fn proc(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if message == WM_WINDOWPOSCHANGED && TRACK.get() {
                RESIZES.set(RESIZES.get() + 1);
                if RESTAMP.replace(false) {
                    let _ = crate::window_identity::stamp_managed_lifetime_token(
                        hwnd.0 as usize as u64,
                    );
                }
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        static CLASS: OnceLock<()> = OnceLock::new();
        CLASS.get_or_init(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: w!("Chrome_WidgetWin_1"),
                ..Default::default()
            };
            assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        });
        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                w!("Chrome_WidgetWin_1"),
                None,
                WS_POPUP,
                0,
                0,
                160,
                120,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        };
        let window = HiddenPopup {
            hwnd,
            id: hwnd.0 as usize as u64,
        };
        let target = NudgeTarget {
            window_id: window.id,
            hwnd,
            x: 0,
            y: 0,
            w: 160,
            h: 120,
            min_size_flags: SET_WINDOW_POS_FLAGS(0),
        };
        for (stale_before, stale_during, expected_resizes, expected_width, rejected) in [
            (true, false, 0, 160, true),
            (false, true, 1, 159, true),
            (false, false, 2, 160, false),
        ] {
            unsafe {
                SetWindowPos(hwnd, None, 0, 0, 160, 120, SWP_NOZORDER | SWP_NOACTIVATE).unwrap()
            };
            crate::window_identity::stamp_managed_lifetime_token(window.id).unwrap();
            let expected = PreMoveWindow {
                class: window_class_name(hwnd),
                identity: capture_window_identity(hwnd),
            };
            if stale_before {
                crate::window_identity::stamp_managed_lifetime_token(window.id).unwrap();
            }
            RESIZES.set(0);
            RESTAMP.set(stale_during);
            TRACK.set(true);
            let result = nudge_sticky_compositor_windows(
                std::slice::from_ref(&target),
                &HashMap::from([(window.id, expected)]),
            );
            TRACK.set(false);
            assert_eq!(result.contains(&window.id), rejected);
            assert_eq!(RESIZES.get(), expected_resizes);
            assert_eq!(window.rect().width, expected_width);
        }
    }

    #[test]
    fn surface_reseat_skips_rejected_reclassed_or_replaced_parents() {
        let unchanged = HiddenPopup::new(48, 48, 160, 120);
        let rejected = HiddenPopup::new(60, 60, 160, 120);
        let reclassed = HiddenPopup::new(72, 72, 160, 120);
        let replaced = HiddenPopup::new(84, 84, 160, 120);
        crate::window_identity::stamp_managed_lifetime_token(replaced.id).unwrap();
        let entry = |hwnd, window_id| DeferEntry {
            hwnd,
            ..fresh_inset_entry(window_id, 0)
        };
        let landed = [
            entry(unchanged.hwnd, unchanged.id),
            entry(rejected.hwnd, rejected.id),
            entry(reclassed.hwnd, reclassed.id),
            entry(replaced.hwnd, replaced.id),
            entry(HWND::default(), 0),
        ];
        let capture = |hwnd| PreMoveWindow {
            class: window_class_name(hwnd),
            identity: capture_window_identity(hwnd),
        };
        let mut pre_move_windows = HashMap::from([
            (unchanged.id, capture(unchanged.hwnd)),
            (rejected.id, capture(rejected.hwnd)),
            (reclassed.id, capture(reclassed.hwnd)),
            (replaced.id, capture(replaced.hwnd)),
            (0, capture(HWND::default())),
        ]);
        pre_move_windows.get_mut(&reclassed.id).unwrap().class = "Chrome_WidgetWin_1".to_owned();
        crate::window_identity::stamp_managed_lifetime_token(replaced.id).unwrap();
        let parents = surface_reseat_parents(
            &landed.iter().collect::<Vec<_>>(),
            &pre_move_windows,
            &HashSet::from([rejected.id]),
        );
        assert_eq!(
            parents.iter().map(|(hwnd, _)| *hwnd).collect::<Vec<_>>(),
            [unchanged.hwnd]
        );
    }

    #[test]
    fn endpoint_failure_survives_successful_batch_or_fallback() {
        let entries = [fresh_inset_entry(10, 0), fresh_inset_entry(20, 0)];
        for batch_failures in [HashSet::new(), HashSet::from([20]), HashSet::from([10])] {
            let mut queued = Vec::new();
            let (applied, failed) = position_entries_with(
                &entries,
                true,
                |entry| {
                    queued.push(entry.window_id);
                    if entry.window_id == 10 {
                        Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                            -1,
                        )))
                    } else {
                        Ok(())
                    }
                },
                |_| batch_failures.clone(),
            );
            assert_eq!(queued, [10, 20]);
            let mut expected = batch_failures;
            expected.insert(10);
            assert_eq!(applied, (2 - expected.len()) as u32);
            assert_eq!(failed, expected);
        }
    }

    #[test]
    fn landing_submissions_exclude_synchronous_mover_marked_entries() {
        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let marked = u64::MAX - 101;
        let normal = u64::MAX - 102;
        mover::mark(marked);
        let entries = [fresh_inset_entry(marked, 0), fresh_inset_entry(normal, 0)];
        let (_, _, submitted) = position_entries_with_pending(
            &entries,
            false,
            &AsyncPositionDeferrals::default(),
            &mut HashMap::new(),
            &mover::generations(),
            true,
            |_| panic!("ordinary positioning must not queue an endpoint"),
            |_| HashSet::new(),
        );
        assert_eq!(submitted, HashSet::from([normal]));
        let (_, _, untracked) = position_entries_with_pending(
            &entries,
            false,
            &AsyncPositionDeferrals::default(),
            &mut HashMap::new(),
            &mover::generations(),
            false,
            |_| panic!("ordinary positioning must not queue an endpoint"),
            |_| HashSet::new(),
        );
        assert!(untracked.is_empty());
        assert_eq!(untracked.capacity(), 0);
        let deferrals = AsyncPositionDeferrals {
            pending: HashSet::from([normal]),
            ..Default::default()
        };
        for (track, expected) in [(true, HashSet::from([normal])), (false, HashSet::new())] {
            let (_, _, submitted) = position_entries_with_pending(
                &entries,
                false,
                &deferrals,
                &mut HashMap::new(),
                &mover::generations(),
                track,
                |_| Ok(()),
                |_| HashSet::new(),
            );
            assert_eq!(submitted, expected);
            if !track {
                assert_eq!(submitted.capacity(), 0);
            }
        }
        clear_async_position(normal);
        mover::forget(marked);
    }

    #[test]
    fn ordered_retry_skips_queued_endpoints_and_retries_failures() {
        let entries = [fresh_inset_entry(10, 0), fresh_inset_entry(20, 0)];
        let mut queued_endpoints = HashMap::new();
        let mut queued = Vec::new();
        let (applied, failed, _) = position_entries_with_pending(
            &entries,
            true,
            &AsyncPositionDeferrals::default(),
            &mut queued_endpoints,
            &mover::generations(),
            true,
            |entry| {
                queued.push(entry.window_id);
                if entry.window_id == 10 {
                    Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                        -1,
                    )))
                } else {
                    Ok(())
                }
            },
            |_| HashSet::new(),
        );
        assert_eq!(queued, [10, 20]);
        assert_eq!(applied, 1);
        assert_eq!(failed, HashSet::from([10]));

        let (applied, failed, _) = position_entries_with_pending(
            &entries,
            true,
            &AsyncPositionDeferrals::default(),
            &mut queued_endpoints,
            &mover::generations(),
            true,
            |entry| {
                queued.push(entry.window_id);
                Ok(())
            },
            |_| HashSet::new(),
        );
        assert_eq!(queued, [10, 20, 10]);
        assert_eq!(applied, 2);
        assert!(failed.is_empty());

        let mut changed_entry = entries[1].clone();
        changed_entry.x += 1;
        let changed_entries = [changed_entry];
        let (applied, failed, _) = position_entries_with_pending(
            &changed_entries,
            true,
            &AsyncPositionDeferrals::default(),
            &mut queued_endpoints,
            &mover::generations(),
            true,
            |entry| {
                queued.push(entry.window_id);
                Ok(())
            },
            |_| HashSet::new(),
        );
        assert_eq!(queued, [10, 20, 10, 20]);
        assert_eq!(applied, 1);
        assert!(failed.is_empty());

        let (applied, failed) = position_entries_with(
            &entries,
            false,
            |_| panic!("ordinary positioning must not queue an endpoint"),
            |_| HashSet::new(),
        );
        assert_eq!(applied, 2);
        assert!(failed.is_empty());
    }

    fn global_cached_insets(window_id: WindowId) -> Option<(i32, i32, i32, i32)> {
        GLOBAL_INSET_CACHE
            .lock()
            .ok()
            .and_then(|global| global.as_ref().and_then(|map| map.get(&window_id).copied()))
    }

    fn forget_global_insets(window_id: WindowId) {
        if let Ok(mut global) = GLOBAL_INSET_CACHE.lock() {
            if let Some(map) = global.as_mut() {
                map.remove(&window_id);
            }
        }
    }

    fn seed_global_insets(window_id: WindowId, insets: (i32, i32, i32, i32)) {
        if let Ok(mut global) = GLOBAL_INSET_CACHE.lock() {
            global
                .get_or_insert_with(HashMap::new)
                .insert(window_id, insets);
        }
    }

    struct ForgetGlobalInsetsOnDrop(WindowId);

    impl Drop for ForgetGlobalInsetsOnDrop {
        fn drop(&mut self) {
            forget_global_insets(self.0);
        }
    }

    #[test]
    fn test_fresh_insets_publish_when_the_generation_still_matches() {
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let wid: WindowId = 0x7FFF_FF11;
        forget_global_insets(wid);
        let entry = fresh_inset_entry(wid, inset_cache_generation());

        let mut local = PlacementCache::new();
        finalize_cached_border_insets(&[entry], &HashSet::new(), &mut Some(&mut local));

        assert_eq!(local.insets.get(&wid), Some(&(7, 0, 7, 0)));
        assert_eq!(global_cached_insets(wid), Some((7, 0, 7, 0)));
        forget_global_insets(wid);
    }

    #[test]
    fn test_clear_between_lookup_and_publication_blocks_the_stale_fresh_tuple() {
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let wid: WindowId = 0x7FFF_FF12;
        forget_global_insets(wid);
        // Invalidate between resolution and publication to exercise the generation fence.
        let entry = fresh_inset_entry(wid, inset_cache_generation());
        clear_inset_cache();
        assert_ne!(entry.inset_generation, inset_cache_generation());

        let mut local = PlacementCache::new();
        finalize_cached_border_insets(&[entry], &HashSet::new(), &mut Some(&mut local));

        assert_eq!(
            global_cached_insets(wid),
            None,
            "a pre-clear fresh tuple must not repopulate the cleared global cache"
        );
        assert_eq!(local.insets.get(&wid), None);
    }

    #[test]
    fn test_suspect_updates_merge_current_state_per_measurement() {
        let mut suspects = HashMap::from([(8, (Some(820), None))]);
        let measurement = WindowSizeMeasurement {
            hwnd: HWND::default(),
            window_id: 7,
            layout_w: 400,
            layout_h: 400,
            layout_y: 0,
            frame_w: 400,
            frame_h: 400,
            visible_w: 700,
            visible_h: 400,
            visible_top: 0,
            visible_bottom: 400,
            used_insets: (0, 0, 0, 0),
            landed_insets: None,
        };
        let classified =
            classify_measurements_and_update_suspects(&[measurement], true, &mut suspects);
        assert_eq!(
            classified[0].width,
            AxisSizeClassification::Violation {
                record: false,
                suspect: true,
            }
        );
        assert_eq!(suspects.get(&7), Some(&(Some(measurement.visible_w), None)));
        assert_eq!(suspects.get(&8), Some(&(Some(820), None)));
    }

    struct CloakMembershipGuard {
        window_id: WindowId,
        had_global: bool,
        had_ghost: bool,
        had_direct: bool,
    }

    impl CloakMembershipGuard {
        fn claim(window_id: WindowId) -> Self {
            let this = Self {
                window_id,
                had_global: global_cloaked_contains(window_id),
                had_ghost: ghost_cloaked_contains(window_id),
                had_direct: lock_direct_cloaked()
                    .as_ref()
                    .is_some_and(|set| set.contains(&window_id)),
            };
            restore_cloak_membership(window_id, false, lock_cloaked);
            restore_cloak_membership(window_id, false, lock_ghost_cloaked);
            restore_cloak_membership(window_id, false, lock_direct_cloaked);
            this
        }
    }

    impl Drop for CloakMembershipGuard {
        fn drop(&mut self) {
            restore_cloak_membership(self.window_id, self.had_global, lock_cloaked);
            restore_cloak_membership(self.window_id, self.had_ghost, lock_ghost_cloaked);
            restore_cloak_membership(self.window_id, self.had_direct, lock_direct_cloaked);
        }
    }

    fn restore_cloak_membership(
        window_id: WindowId,
        present: bool,
        lock: impl FnOnce() -> std::sync::MutexGuard<'static, Option<HashSet<WindowId>>>,
    ) {
        let mut guard = lock();
        if present {
            guard.get_or_insert_with(HashSet::new).insert(window_id);
        } else if let Some(set) = guard.as_mut() {
            set.remove(&window_id);
        }
    }

    #[test]
    fn test_direct_cloak_is_tracked_for_recovery() {
        // A directly-cloaked window (e.g. a stashed scratchpad) must be
        // tracked in DIRECT_CLOAKED so shutdown/panic recovery can restore
        // it; otherwise it would be permanently invisible. Uses a unique
        // wid so it won't collide with parallel tests touching the set.
        let _serialize = lock_cloak_set_tests();
        let wid: WindowId = 0x7FFF_FF01;
        let _membership = CloakMembershipGuard::claim(wid);
        dwm_cloak_window(wid);
        assert!(
            lock_direct_cloaked()
                .as_ref()
                .is_some_and(|s| s.contains(&wid)),
            "dwm_cloak_window must record the wid for recovery"
        );
        dwm_uncloak_window(wid);
        assert!(
            !lock_direct_cloaked()
                .as_ref()
                .is_some_and(|s| s.contains(&wid)),
            "dwm_uncloak_window must clear the recovery record"
        );
    }

    #[test]
    fn dwm_uncloak_window_clears_placement_park_and_ghost_cloak() {
        let _serialize = lock_cloak_set_tests();
        let wid: WindowId = 0xFFFF_FFFF_FFFF_FF22;
        let _membership = CloakMembershipGuard::claim(wid);
        mark_placement_parked(wid);
        mark_ghost_cloaked(wid);
        assert!(
            is_placement_parked(wid),
            "mark_placement_parked must record GLOBAL_CLOAKED ownership"
        );
        assert!(
            is_placement_cloaked(wid),
            "ghost cloak must make the window placement-cloaked"
        );
        dwm_uncloak_window(wid);
        assert!(
            !is_placement_parked(wid),
            "dwm_uncloak_window must clear placement park ownership"
        );
        assert!(
            !is_placement_cloaked(wid),
            "dwm_uncloak_window must clear ghost cloak"
        );
    }

    #[test]
    fn test_apply_placements_skips_invalid_windows() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = lock_cloak_set_tests();
        let config = PlatformConfig::default();
        let placements = vec![WindowPlacement {
            window_id: 0,
            rect: Rect::new(0, 0, 800, 600),
            visibility: Visibility::OffScreenLeft,
            column_index: 0,
            row_index: 0,
        }];

        let result = apply_placements(&placements, &config, None, false).unwrap();
        assert!(result.width_violations.is_empty());
        assert!(result.height_violations.is_empty());
        assert!(result.maximized_skipped_window_ids.is_empty());
        assert_eq!(result.landings.len(), 1);
        let landing = &result.landings[0];
        assert_eq!(landing.window_id, 0);
        assert_eq!(landing.requested_rect, Rect::new(0, 0, 800, 600));
        assert_eq!(landing.requested_visibility, Visibility::OffScreenLeft);
        assert_eq!(landing.actual_visible_rect, None);
        assert_eq!(landing.actual_outer_rect, None);
        assert!(landing.unreadable);
        assert!(!landing.failed);
        assert!(!landing.measurement_deferred);
        assert!(!is_placement_parked(0));
        assert_eq!(offscreen_placement_matches(0), None);
    }

    /// Synthetic high-bit WindowId avoids collisions with live HWNDs in the
    /// process-global cloak sets.
    #[test]
    fn test_or_cloak_invariant() {
        let _serialize = lock_cloak_set_tests();
        let wid: WindowId = 0xFFFF_FFFF_FFFF_FF00;
        let _membership = CloakMembershipGuard::claim(wid);

        assert!(!is_placement_cloaked(wid), "neither set should give false");

        {
            let mut g = lock_cloaked();
            let s = g.get_or_insert_with(HashSet::new);
            s.insert(wid);
        }
        assert!(is_placement_cloaked(wid), "global only should give true");

        mark_ghost_cloaked(wid);
        assert!(is_placement_cloaked(wid), "both sets should give true");

        {
            let mut g = lock_cloaked();
            if let Some(ref mut s) = *g {
                s.remove(&wid);
            }
        }
        assert!(is_placement_cloaked(wid), "ghost only should give true");

        unmark_ghost_cloaked(wid);
        assert!(
            !is_placement_cloaked(wid),
            "neither again should give false"
        );
    }

    #[test]
    fn test_empty_apply_and_managed_uncloak_clear_foreign_parked_cloaks() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = lock_cloak_set_tests();
        let parked: WindowId = 0xFFFF_FFFF_FFFF_FF13;
        let direct: WindowId = 0xFFFF_FFFF_FFFF_FF14;
        let _parked_membership = CloakMembershipGuard::claim(parked);
        let _direct_membership = CloakMembershipGuard::claim(direct);
        let visible_tiled = WindowPlacement {
            window_id: parked,
            rect: Rect::new(0, 0, 800, 600),
            visibility: Visibility::Visible,
            column_index: 0,
            row_index: 0,
        };
        let mut cache = PlacementCache::new();
        cache.positions.insert(
            parked,
            CachedPosition {
                rect: visible_tiled.rect,
                visibility: Visibility::Visible,
                verify_outer_rect: None,
            },
        );

        mark_placement_parked(parked);
        apply_placements(&[], &PlatformConfig::default(), None, false)
            .expect("empty apply should succeed");
        let mut async_recovery = false;
        let mut failed_recovery = false;
        assert!(skip_visible_tiled_maximized(
            &visible_tiled,
            true,
            Some(&mut cache),
            SET_WINDOW_POS_FLAGS(0),
            false,
            &mut async_recovery,
            &mut failed_recovery,
        ));
        assert!(
            !is_placement_parked(parked),
            "empty apply_placements drains GLOBAL_CLOAKED, so invalid maximized recovery cannot retain placement ownership"
        );

        mark_placement_parked(parked);
        mark_ghost_cloaked(parked);
        dwm_cloak_window(direct);
        crate::uncloak_all_managed_windows(&[]);
        assert!(
            !is_placement_cloaked(parked),
            "uncloak_all_managed_windows drains GLOBAL and GHOST via dwm_uncloak_all"
        );
        assert!(
            !lock_direct_cloaked()
                .as_ref()
                .is_some_and(|set| set.contains(&direct)),
            "uncloak_all_managed_windows drains DIRECT_CLOAKED via dwm_uncloak_all"
        );
    }

    /// Regression: a visible tiled placement skipped because the HWND is
    /// maximized retains placement ownership if position-only recovery fails,
    /// then releases exactly that ownership after a successful recovery.
    #[test]
    fn test_skip_visible_tiled_maximized_recovers_only_after_position_succeeds() {
        let _serialize = lock_cloak_set_tests();
        let wid: WindowId = 0xFFFF_FFFF_FFFF_FF10;
        let _membership = CloakMembershipGuard::claim(wid);
        let visible_tiled = WindowPlacement {
            window_id: wid,
            rect: Rect::new(0, 0, 800, 600),
            visibility: Visibility::Visible,
            column_index: 0,
            row_index: 0,
        };
        let landing_flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;

        let mut cache = PlacementCache::new();
        let mut async_recovery = false;
        let mut failed_recovery = false;
        assert!(!skip_visible_tiled_maximized(
            &visible_tiled,
            false,
            Some(&mut cache),
            SET_WINDOW_POS_FLAGS(0),
            false,
            &mut async_recovery,
            &mut failed_recovery,
        ));
        let offscreen = WindowPlacement {
            visibility: Visibility::OffScreenLeft,
            ..visible_tiled
        };
        assert!(!skip_visible_tiled_maximized(
            &offscreen,
            true,
            None,
            SET_WINDOW_POS_FLAGS(0),
            false,
            &mut async_recovery,
            &mut failed_recovery,
        ));

        cache.positions.insert(
            wid,
            CachedPosition {
                rect: visible_tiled.rect,
                visibility: Visibility::Visible,
                verify_outer_rect: None,
            },
        );
        mark_placement_parked(wid);
        assert!(skip_visible_tiled_maximized(
            &visible_tiled,
            true,
            Some(&mut cache),
            SET_WINDOW_POS_FLAGS(0),
            false,
            &mut async_recovery,
            &mut failed_recovery,
        ));
        assert!(
            is_placement_parked(wid) && is_placement_cloaked(wid),
            "invalid recovery must retain placement ownership and its effective cloak"
        );
        assert!(
            !cache.positions.contains_key(&wid),
            "failed recovery may invalidate the position cache"
        );
        assert_eq!(
            recover_placement_parked(wid, SET_WINDOW_POS_FLAGS(0), false, |_| false),
            ParkedRecoveryOutcome::Failed,
        );
        assert!(
            is_placement_parked(wid) && is_placement_cloaked(wid),
            "failed positioning must preserve placement ownership and its effective cloak"
        );

        assert_eq!(
            recover_placement_parked(wid, SET_WINDOW_POS_FLAGS(0), false, |flags| flags
                == landing_flags),
            ParkedRecoveryOutcome::Succeeded,
        );
        assert!(
            !is_placement_parked(wid),
            "successful landing recovery releases placement ownership exactly once"
        );
        assert_eq!(
            recover_placement_parked(wid, SET_WINDOW_POS_FLAGS(0), false, |_| true),
            ParkedRecoveryOutcome::NotAttempted,
        );

        mark_placement_parked(wid);
        mark_ghost_cloaked(wid);
        assert_eq!(
            recover_placement_parked(wid, SWP_ASYNCWINDOWPOS, false, |flags| {
                flags == (landing_flags | SWP_ASYNCWINDOWPOS)
            },),
            ParkedRecoveryOutcome::Succeeded,
        );
        assert!(!is_placement_parked(wid));
        assert!(
            is_placement_cloaked(wid),
            "successful recovery must retain a ghost-owned effective cloak"
        );
        unmark_ghost_cloaked(wid);
    }

    struct HiddenPopup {
        hwnd: HWND,
        id: WindowId,
    }

    impl HiddenPopup {
        fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
            use windows::core::w;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
            };
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("LeopardWM hidden tab park test"),
                    WS_POPUP,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            Self {
                hwnd,
                id: hwnd.0 as usize as u64,
            }
        }

        fn new_framed(x: i32, y: i32, w: i32, h: i32) -> Self {
            use windows::core::w;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, ShowWindow, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_OVERLAPPEDWINDOW,
            };
            let hwnd = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("LeopardWM framed landing test"),
                    WS_OVERLAPPEDWINDOW,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            Self {
                hwnd,
                id: hwnd.0 as usize as u64,
            }
        }

        fn rect(&self) -> Rect {
            let mut rect = RECT::default();
            unsafe { GetWindowRect(self.hwnd, &mut rect).unwrap() };
            Rect::new(
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            )
        }
    }

    impl Drop for HiddenPopup {
        fn drop(&mut self) {
            use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }

    #[test]
    fn maximized_park_recovery_is_measured_at_the_recovered_origin() {
        use windows::Win32::UI::WindowsAndMessaging::{
            SetWindowLongPtrW, ShowWindow, GWL_STYLE, SW_SHOWNOACTIVATE, WS_MAXIMIZE, WS_POPUP,
            WS_VISIBLE,
        };

        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        crate::window_ops::record_show_window("test::maximized_recovery_fixture", window.hwnd);
        unsafe {
            let _ = ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
        }
        park_window_for_placement(window.id).unwrap();
        crate::window_ops::record_set_window_long_ptr(
            "test::maximized_recovery_fixture",
            window.hwnd,
            GWL_STYLE,
        );
        unsafe {
            SetWindowLongPtrW(
                window.hwnd,
                GWL_STYLE,
                (WS_POPUP | WS_VISIBLE | WS_MAXIMIZE).0 as isize,
            )
        };
        assert!(unsafe { IsZoomed(window.hwnd).as_bool() });

        let target = Rect::new(-9000, -9000, 240, 180);
        let _filter = crate::window_ops::isolate_current_thread();
        let result = apply_placements(
            &[offscreen_placement(window.id, target, Visibility::Visible)],
            &PlatformConfig::default(),
            None,
            false,
        )
        .unwrap();

        assert_eq!(result.maximized_skipped_window_ids, [window.id]);
        assert!(!is_placement_parked(window.id));
        assert_eq!(result.landings[0].actual_visible_rect, Some(target));
        let mut frame = RECT::default();
        unsafe {
            DwmGetWindowAttribute(
                window.hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&mut frame as *mut RECT).cast(),
                std::mem::size_of::<RECT>() as u32,
            )
            .unwrap();
        }
        assert_eq!(
            frame,
            RECT {
                left: -9000,
                top: -9000,
                right: -8760,
                bottom: -8820
            }
        );
        assert!(!crate::window_ops::snapshot()
            .sites
            .iter()
            .any(|site| site.api == "DeferWindowPos"));
    }

    #[test]
    fn reentry_after_a_drained_exit_move_corrects_the_owners_first_return_position() {
        shifted_return_after_a_drained_exit_move(
            Rect::new(-9000, -9000, 240, 180),
            Visibility::Visible,
            std::time::Duration::from_millis(300),
            0,
        );
    }

    #[test]
    fn bleed_return_after_a_drained_exit_move_corrects_the_owners_first_position() {
        shifted_return_after_a_drained_exit_move(
            Rect::new(1000, 160, 240, 180),
            Visibility::OffScreenRight,
            std::time::Duration::from_millis(300),
            0,
        );
    }

    #[test]
    fn reentry_after_the_exit_endpoint_expires_preserves_the_owners_adjustment() {
        shifted_return_after_a_drained_exit_move(
            Rect::new(-9000, -9000, 240, 180),
            Visibility::Visible,
            std::time::Duration::from_secs(11),
            8,
        );
    }

    fn shifted_return_after_a_drained_exit_move(
        target: Rect,
        visibility: Visibility,
        submission_age: std::time::Duration,
        expected_x_shift: i32,
    ) {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WINDOWPOS, WM_WINDOWPOSCHANGING,
        };

        thread_local! {
            static ADJUST_ORIGIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        unsafe extern "system" fn window_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_WINDOWPOSCHANGING && ADJUST_ORIGIN.replace(false) {
                let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                pos.x += 8;
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let config = PlatformConfig {
            monitor_rects: vec![Rect::new(0, 0, 1000, 720)],
            ..Default::default()
        };
        let bleed = Rect::new(1000, 8, 240, 180);
        apply_placements(
            &[offscreen_placement(
                window.id,
                bleed,
                Visibility::OffScreenRight,
            )],
            &config,
            Some(&mut PlacementCache::new()),
            false,
        )
        .unwrap();
        assert_eq!(window.rect(), bleed);
        park_window_for_placement(window.id).unwrap();
        assert!(crate::is_move_offscreen_sentinel_rect(&window.rect()));

        let submitted = std::time::Instant::now() - submission_age;
        {
            let mut guard = lock_async_positions();
            let submission = guard.as_mut().unwrap().get_mut(&window.id).unwrap();
            submission.first_submitted = submitted;
            submission.last_submitted = submitted;
        }
        crate::window_ops::record_set_window_long_ptr(
            "test::return_fixture",
            window.hwnd,
            GWLP_WNDPROC,
        );
        unsafe { SetWindowLongPtrW(window.hwnd, GWLP_WNDPROC, window_proc as *const () as isize) };
        ADJUST_ORIGIN.set(true);
        let result = apply_placements(
            &[offscreen_placement(window.id, target, visibility)],
            &config,
            None,
            false,
        )
        .unwrap();
        assert!(
            !ADJUST_ORIGIN.get(),
            "the owner must handle the return move"
        );
        let expected = Rect {
            x: target.x + expected_x_shift,
            ..target
        };
        assert!(!result.landings[0].measurement_deferred);
        assert_eq!(result.landings[0].actual_outer_rect, Some(expected));
        assert_eq!(window.rect(), expected);
    }

    #[test]
    fn landing_refreshes_changed_client_frame_at_same_outer_rect() {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, GetClientRect, SetWindowLongPtrW, ShowWindow, GWLP_WNDPROC,
            NCCALCSIZE_PARAMS, SW_SHOWNOACTIVATE, WM_NCCALCSIZE,
        };

        thread_local! {
            static CLIENT_TOP: std::cell::Cell<i32> = const { std::cell::Cell::new(0) };
        }
        unsafe extern "system" fn window_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_NCCALCSIZE && wp.0 != 0 {
                let params = unsafe { &mut *(lp.0 as *mut NCCALCSIZE_PARAMS) };
                params.rgrc[0].top += CLIENT_TOP.get();
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let outer = window.rect();
        let client_height = || {
            let mut rect = RECT::default();
            unsafe { GetClientRect(window.hwnd, &mut rect).unwrap() };
            rect.bottom - rect.top
        };
        unsafe {
            crate::window_ops::record_set_window_long_ptr(
                "test::frame_refresh_fixture",
                window.hwnd,
                GWLP_WNDPROC,
            );
            SetWindowLongPtrW(window.hwnd, GWLP_WNDPROC, window_proc as *const () as isize);
            crate::window_ops::record_show_window("test::frame_refresh_fixture", window.hwnd);
            let _ = ShowWindow(window.hwnd, SW_SHOWNOACTIVATE);
        }
        assert_eq!(client_height(), outer.height);
        CLIENT_TOP.set(20);
        apply_placements(
            &[offscreen_placement(window.id, outer, Visibility::Visible)],
            &PlatformConfig::default(),
            None,
            false,
        )
        .unwrap();
        assert_eq!(window.rect(), outer);
        assert_eq!(client_height(), outer.height - 20);
    }

    #[test]
    fn placement_repark_honors_the_apps_pending_size_change() {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WINDOWPOS, WM_WINDOWPOSCHANGING,
        };

        unsafe extern "system" fn window_proc(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_WINDOWPOSCHANGING {
                let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                pos.flags &= !SWP_NOSIZE;
                pos.cx = 260;
                pos.cy = 180;
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak = lock_cloak_set_tests();
        let sentinel = crate::MOVE_OFFSCREEN_SENTINEL_COORD;
        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        park_window_for_placement(window.id).unwrap();
        assert!(is_placement_parked(window.id));
        assert_eq!(window.rect(), Rect::new(sentinel, sentinel, 240, 180));
        crate::window_ops::record_set_window_long_ptr(
            "test::repark_fixture",
            window.hwnd,
            GWLP_WNDPROC,
        );
        unsafe { SetWindowLongPtrW(window.hwnd, GWLP_WNDPROC, window_proc as *const () as isize) };
        park_window_for_placement(window.id).unwrap();
        assert_eq!(window.rect(), Rect::new(sentinel, sentinel, 260, 180));
    }

    #[test]
    fn landing_retry_corrects_a_second_windows_initial_origin_adjustment() {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WINDOWPOS, WM_WINDOWPOSCHANGING,
        };

        thread_local! {
            static ADJUST_ORIGIN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        unsafe extern "system" fn min_size(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_WINDOWPOSCHANGING {
                let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                if !pos.flags.contains(SWP_NOSIZE) {
                    pos.cx = pos.cx.max(320);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        unsafe extern "system" fn adjust_origin(
            hwnd: HWND,
            msg: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if msg == WM_WINDOWPOSCHANGING && ADJUST_ORIGIN.replace(false) {
                let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                pos.x += 24;
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }

        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak = lock_cloak_set_tests();
        let first = HiddenPopup::new(-10000, -10000, 320, 180);
        let second = HiddenPopup::new(-10000, -9800, 240, 180);
        let _first_insets = ForgetGlobalInsetsOnDrop(first.id);
        let _second_insets = ForgetGlobalInsetsOnDrop(second.id);
        let _first_cleanup = ClearPlacementOnDrop(first.id);
        let _second_cleanup = ClearPlacementOnDrop(second.id);
        unsafe {
            crate::window_ops::record_set_window_long_ptr(
                "test::landing_retry_fixture",
                first.hwnd,
                GWLP_WNDPROC,
            );
            SetWindowLongPtrW(first.hwnd, GWLP_WNDPROC, min_size as *const () as isize);
            crate::window_ops::record_set_window_long_ptr(
                "test::landing_retry_fixture",
                second.hwnd,
                GWLP_WNDPROC,
            );
            SetWindowLongPtrW(
                second.hwnd,
                GWLP_WNDPROC,
                adjust_origin as *const () as isize,
            );
        }
        let target = Rect::new(-9000, -9800, 240, 180);
        ADJUST_ORIGIN.set(true);
        let result = apply_placements(
            &[
                offscreen_placement(
                    first.id,
                    Rect::new(-9000, -10000, 240, 180),
                    Visibility::Visible,
                ),
                offscreen_placement(second.id, target, Visibility::Visible),
            ],
            &PlatformConfig::default(),
            None,
            false,
        )
        .unwrap();
        assert!(result
            .width_violations
            .iter()
            .any(|v| v.window_id == first.id && v.min_width == 320));
        assert_eq!(second.rect(), target);
    }

    #[test]
    fn animation_translation_restores_size_after_the_app_resizes() {
        use windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE;

        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak = lock_cloak_set_tests();
        let mut cache = PlacementCache::new();
        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let config = PlatformConfig::default();
        apply_placements(
            &[offscreen_placement(
                window.id,
                Rect::new(-9000, -10000, 240, 180),
                Visibility::Visible,
            )],
            &config,
            Some(&mut cache),
            false,
        )
        .unwrap();
        let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOMOVE;
        crate::window_ops::record_set_window_pos(
            "test::animation_translation_fixture",
            window.hwnd,
            flags,
        );
        unsafe {
            SetWindowPos(window.hwnd, None, 0, 0, 300, 210, flags).unwrap();
        }
        assert_eq!(window.rect(), Rect::new(-9000, -10000, 300, 210));
        let target = Rect::new(-8500, -10000, 240, 180);
        apply_placements(
            &[offscreen_placement(window.id, target, Visibility::Visible)],
            &config,
            Some(&mut cache),
            false,
        )
        .unwrap();
        assert_eq!(window.rect(), target);
    }

    #[test]
    fn first_animation_frame_restores_position_after_the_app_moves() {
        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let config = PlatformConfig::default();
        let target = Rect::new(-9000, -10000, 240, 180);
        let request = [offscreen_placement(window.id, target, Visibility::Visible)];
        let landing = apply_placements(&request, &config, None, false).unwrap();
        assert_eq!(landing.landings[0].actual_visible_rect, Some(target));

        let moved = target.x + 96;
        let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE;
        crate::window_ops::record_set_window_pos("test::landing_then_app_move", window.hwnd, flags);
        unsafe { SetWindowPos(window.hwnd, None, moved, target.y, 0, 0, flags).unwrap() };
        assert_eq!(window.rect().x, moved);

        let mut cache = PlacementCache::new();
        apply_placements(&request, &config, Some(&mut cache), false).unwrap();
        assert_eq!(window.rect(), target);
    }

    #[test]
    fn exact_sentinel_park_allows_the_app_to_adjust_its_position() {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            DefWindowProcW, SetWindowLongPtrW, GWLP_WNDPROC, WINDOWPOS, WM_WINDOWPOSCHANGING,
        };

        unsafe extern "system" fn constrain_origin(
            hwnd: HWND,
            message: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            if message == WM_WINDOWPOSCHANGING {
                let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                pos.x = pos.x.max(crate::MOVE_OFFSCREEN_SENTINEL_COORD + 24);
            }
            unsafe { DefWindowProcW(hwnd, message, wp, lp) }
        }

        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        for cached in [false, true] {
            let window = HiddenPopup::new(-10000, -10000, 240, 180);
            let _cleanup = ClearPlacementOnDrop(window.id);
            let _membership = CloakMembershipGuard::claim(window.id);
            let _insets = ForgetGlobalInsetsOnDrop(window.id);
            let config = PlatformConfig::default();
            park_window_for_placement(window.id).unwrap();
            let target = window.rect();
            assert!(crate::is_move_offscreen_sentinel_rect(&target));
            let request = [offscreen_placement(
                window.id,
                target,
                Visibility::OffScreenRight,
            )];
            apply_placements(&request, &config, None, false).unwrap();
            assert_eq!(offscreen_placement_matches(window.id), Some(true));

            crate::window_ops::record_set_window_long_ptr(
                "test::sentinel_window_constrains_origin",
                window.hwnd,
                GWLP_WNDPROC,
            );
            unsafe {
                SetWindowLongPtrW(
                    window.hwnd,
                    GWLP_WNDPROC,
                    constrain_origin as *const () as isize,
                );
            }
            let mut cache = PlacementCache::new();
            apply_placements(&request, &config, cached.then_some(&mut cache), false).unwrap();
            assert_eq!(window.rect().x, target.x + 24, "cached={cached}");
            assert_eq!(offscreen_placement_matches(window.id), Some(false));
        }
    }

    #[test]
    fn bleed_projection_repositions_a_sentinel_parked_window() {
        let _owner_sweep = OWNER_SWEEP.read().unwrap();
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let config = PlatformConfig {
            monitor_rects: vec![Rect::new(0, 0, 1000, 720)],
            ..Default::default()
        };
        park_window_for_placement(window.id).unwrap();
        let target = Rect::new(1000, 8, 240, 180);
        apply_placements(
            &[offscreen_placement(
                window.id,
                target,
                Visibility::OffScreenRight,
            )],
            &config,
            Some(&mut PlacementCache::new()),
            false,
        )
        .unwrap();
        assert_eq!(window.rect(), target);
        assert_eq!(offscreen_placement_matches(window.id), Some(true));
    }

    fn offscreen_placement(
        window_id: WindowId,
        rect: Rect,
        visibility: Visibility,
    ) -> WindowPlacement {
        WindowPlacement {
            window_id,
            rect,
            visibility,
            column_index: 0,
            row_index: 0,
        }
    }

    fn defer_origin(
        placement: WindowPlacement,
        insets: (i32, i32, i32, i32),
        high_contrast: bool,
    ) -> (i32, i32, i32, i32) {
        let mut cache = PlacementCache::new();
        cache.insets.insert(placement.window_id, insets);
        let mut cache_opt = Some(&mut cache);
        let built = build_defer_entries(
            &[placement],
            &mut cache_opt,
            SET_WINDOW_POS_FLAGS(0),
            high_contrast,
            true,
            true,
            &OwnerDeferrals::default(),
            &PlatformConfig {
                monitor_rects: vec![Rect::new(0, 0, 800, 600)],
                ..Default::default()
            },
            &HashSet::new(),
        );
        assert_eq!(built.skipped, 0);
        let entry = built
            .entries
            .first()
            .expect("hidden HWND fixture must produce a defer entry");
        (entry.x, entry.y, entry.w, entry.h)
    }

    #[test]
    fn test_zero_size_hidden_tab_origin_ignores_inset_cache() {
        let window = HiddenPopup::new(100, 100, 684, 408);
        let logical = Rect::new(-5120, 0, 0, 0);
        let placement = offscreen_placement(window.id, logical, Visibility::OffScreenLeft);
        let warm = defer_origin(placement.clone(), (7, 1, 7, 8), false);
        let cold = defer_origin(placement.clone(), (0, 0, 0, 0), false);
        let high_contrast = defer_origin(placement, (7, 1, 7, 8), true);
        assert_eq!(warm, (logical.x, logical.y, 0, 0));
        assert_eq!(cold, warm);
        assert_eq!(high_contrast, warm);
    }

    #[test]
    fn test_nonzero_offscreen_origin_still_applies_insets() {
        let window = HiddenPopup::new(120, 80, 400, 300);
        let logical = Rect::new(-5120, 40, 1600, 900);
        let placement = offscreen_placement(window.id, logical, Visibility::OffScreenLeft);
        let insets = (7, 1, 7, 8);
        assert_eq!(
            defer_origin(placement.clone(), insets, false),
            (-5127, 39, 1614, 0)
        );
        assert_eq!(defer_origin(placement, insets, true), (-5120, 40, 1600, 0));
    }

    #[test]
    fn test_offscreen_frame_origin_avoids_new_monitor_overlap() {
        let slot = Rect::new(-300, 0, 300, 560);
        let placement = offscreen_placement(1, slot, Visibility::OffScreenLeft);
        let owner = Rect::new(0, 0, 800, 560);
        let neighbor = Rect::new(-1110, 0, 800, 560);
        let origin = offscreen_frame_origin(&placement, slot, (315, 560), &[owner, neighbor]);
        let footprint = Rect::new(origin.0, origin.1, 315, 560);
        assert!(!footprint.intersects(&owner) && !footprint.intersects(&neighbor));
        assert_eq!(
            offscreen_frame_origin(&placement, slot, (315, 560), &[owner]),
            (-315, 0)
        );
        let overlapping_neighbor = Rect::new(-1920, 0, 1920, 560);
        assert_eq!(
            offscreen_frame_origin(&placement, slot, (315, 560), &[owner, overlapping_neighbor]),
            (-315, 0),
            "a monitor already overlapped by the slot must not trigger parking"
        );
        let bordered_frame = Rect::new(-307, -1, 314, 569);
        assert_eq!(
            offscreen_frame_origin(&placement, bordered_frame, (330, 569), &[owner]),
            (-323, -1),
            "invisible borders already overlapping the owner are not new monitor overlap"
        );
        let slot = Rect::new(-300, 10, 300, 560);
        let frame = Rect::new(-307, 9, 314, 569);
        let monitors = [Rect::new(-1920, 0, 1920, 1080)];
        for (visibility, size) in [
            (Visibility::OffScreenLeft, (300, 600)),
            (Visibility::OffScreenLeft, (314, 600)),
            (Visibility::OffScreenRight, (500, 600)),
            (Visibility::Visible, (500, 600)),
        ] {
            let placement = offscreen_placement(1, slot, visibility);
            assert_eq!(
                offscreen_frame_origin(&placement, frame, size, &monitors),
                (-307, 9)
            );
        }
        let placeholder =
            offscreen_placement(1, Rect::new(-800, 0, 0, 0), Visibility::OffScreenLeft);
        assert_eq!(
            offscreen_frame_origin(
                &placeholder,
                Rect::new(-807, -1, 14, 9),
                (500, 600),
                &monitors
            ),
            (-800, 0)
        );
    }

    #[test]
    fn test_offscreen_record_uses_cached_insets_and_retained_frame_size() {
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(-300, 0, 315, 560);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _forget_insets = ForgetGlobalInsetsOnDrop(window.id);
        let mut cache = PlacementCache::new();
        cache.insets.insert(window.id, (7, 1, 7, 8));
        assert_eq!(get_window_invisible_insets(window.id), (0, 0, 0, 0));
        let config = PlatformConfig {
            monitor_rects: vec![Rect::new(0, 0, 800, 600)],
            ..Default::default()
        };
        let placement = offscreen_placement(
            window.id,
            Rect::new(-300, 0, 300, 560),
            Visibility::OffScreenLeft,
        );
        apply_placements(
            std::slice::from_ref(&placement),
            &config,
            Some(&mut cache),
            false,
        )
        .unwrap();
        let landed = window.rect();
        assert_eq!(
            (landed.x, landed.y),
            if crate::is_high_contrast_enabled() {
                (-315, 0)
            } else {
                (-308, -1)
            }
        );
        assert_eq!(offscreen_placement_matches(window.id), Some(true));
        unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                landed.x,
                landed.y,
                315,
                570,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert_eq!(
            offscreen_placement_matches(window.id),
            Some(false),
            "size drift at the same origin must be detected"
        );
        cache.clear();
        assert_eq!(offscreen_placement_matches(window.id), None);
        apply_placements(
            std::slice::from_ref(&placement),
            &config,
            Some(&mut cache),
            false,
        )
        .unwrap();
        assert_eq!(offscreen_placement_matches(window.id), Some(true));
        forget_offscreen_placement(window.id);
        assert_eq!(offscreen_placement_matches(window.id), None);
        cache.clear();
        apply_placements(
            std::slice::from_ref(&placement),
            &config,
            Some(&mut cache),
            false,
        )
        .unwrap();
        let visible = offscreen_placement(
            window.id,
            Rect::new(-30000, -1000, 300, 560),
            Visibility::Visible,
        );
        apply_placements(&[visible], &config, Some(&mut cache), false).unwrap();
        assert_eq!(offscreen_placement_matches(window.id), None);
    }

    #[test]
    fn test_offscreen_batch_uses_passed_topology_and_parks_without_it() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(-300, 0, 315, 560);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _forget_insets = ForgetGlobalInsetsOnDrop(window.id);
        let placement = offscreen_placement(
            window.id,
            Rect::new(-300, 0, 300, 560),
            Visibility::OffScreenLeft,
        );
        let owner = Rect::new(0, 0, 800, 600);
        let neighbor = Rect::new(-1110, 0, 800, 600);
        for (monitors, expected) in [
            (vec![owner], (-315, 0)),
            (
                vec![owner, neighbor],
                (
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                ),
            ),
            (
                vec![],
                (
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                ),
            ),
        ] {
            let config = PlatformConfig {
                monitor_rects: monitors,
                ..Default::default()
            };
            apply_placements(std::slice::from_ref(&placement), &config, None, false).unwrap();
            let actual = window.rect();
            assert_eq!((actual.x, actual.y), expected);
            assert_eq!((actual.width, actual.height), (315, 560));
            assert_eq!(offscreen_placement_matches(window.id), Some(true));
        }
    }

    #[test]
    fn test_offscreen_left_window_wider_than_column_stays_off_screen() {
        let window = HiddenPopup::new(120, 80, 700, 300);
        let logical = Rect::new(-1000, 40, 600, 900);
        let insets = (7, 1, 7, 8);
        let (left_x, _, _, _) = defer_origin(
            offscreen_placement(window.id, logical, Visibility::OffScreenLeft),
            insets,
            false,
        );
        assert_eq!(
            left_x + 700 - insets.2,
            logical.x + logical.width,
            "the window's visible right edge must stay at its column's right edge"
        );
        let (right_x, _, _, _) = defer_origin(
            offscreen_placement(window.id, logical, Visibility::OffScreenRight),
            insets,
            false,
        );
        assert_eq!(right_x, -1007);
    }

    #[test]
    fn apply_placements_retries_tab_landing_after_wrong_zero_insets() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if crate::is_high_contrast_enabled() {
            return;
        }

        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let virtual_left = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_XVIRTUALSCREEN,
            )
        };
        assert!(
            -5120 + 684 < virtual_left,
            "hidden-tab parking must remain outside every monitor (virtual left={virtual_left})"
        );
        let window = HiddenPopup::new_framed(-30000, -1000, 684, 408);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _forget_insets = ForgetGlobalInsetsOnDrop(window.id);
        let real_insets = query_window_frame_insets(window.hwnd)
            .expect("shown framed fixture must expose DWM frame bounds");
        assert_ne!(
            real_insets,
            (0, 0, 0, 0),
            "fixture needs genuine resize borders"
        );
        forget_global_insets(window.id);
        let config = PlatformConfig::default();
        let hidden = offscreen_placement(
            window.id,
            Rect::new(-5120, 0, 0, 0),
            Visibility::OffScreenLeft,
        );
        apply_placements(std::slice::from_ref(&hidden), &config, None, false).unwrap();

        // Windows caps resizable windows near the desktop size, which is 1024x768 on CI runners.
        let requested = Rect::new(-30000, -1000, 900, 700);
        assert!(
            requested.x + requested.width < virtual_left,
            "test target must remain left of every monitor (virtual left={virtual_left})"
        );
        let visible = offscreen_placement(window.id, requested, Visibility::Visible);
        seed_global_insets(window.id, (0, 0, 0, 0));
        let result =
            apply_placements(std::slice::from_ref(&visible), &config, None, false).unwrap();
        let landing = result
            .landings
            .iter()
            .find(|landing| landing.window_id == window.id)
            .expect("visible fixture must have a landing");
        assert_eq!(landing.used_frame_insets, Some(real_insets));
        assert_eq!(
            landing.submitted_outer_rect,
            Some(Rect::new(
                requested.x - real_insets.0,
                requested.y - real_insets.1,
                requested.width + real_insets.0 + real_insets.2,
                requested.height + real_insets.1 + real_insets.3,
            )),
        );

        let actual = crate::get_window_visible_rect(window.id)
            .expect("visible fixture must expose DWM frame bounds");
        assert!(
            (actual.x - requested.x).abs() <= VISIBLE_SIZE_TOLERANCE
                && (actual.y - requested.y).abs() <= VISIBLE_SIZE_TOLERANCE
                && (actual.width - requested.width).abs() <= VISIBLE_SIZE_TOLERANCE
                && (actual.height - requested.height).abs() <= VISIBLE_SIZE_TOLERANCE,
            "DWM visible rect {actual:?} did not land at requested rect {requested:?}"
        );
    }

    #[test]
    fn offscreen_park_rechecks_uncached_recorded_insets() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if crate::is_high_contrast_enabled() {
            return;
        }
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let virtual_left = unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(
                windows::Win32::UI::WindowsAndMessaging::SM_XVIRTUALSCREEN,
            )
        };
        let requested = Rect::new(virtual_left - 1253, 10, 253, 540);
        assert!(
            requested.x > -30000,
            "fixture must fit within Win32 coordinates"
        );
        let window = HiddenPopup::new_framed(-30000, -1000, 320, 240);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _forget_insets = ForgetGlobalInsetsOnDrop(window.id);
        let insets = query_window_frame_insets(window.hwnd).expect("framed fixture has DWM bounds");
        assert!(
            insets.2 > 1,
            "fixture requires a nonzero right inset: {insets:?}"
        );
        forget_global_insets(window.id);
        let config = PlatformConfig {
            monitor_rects: vec![Rect::new(virtual_left, 0, 800, 600)],
            ..Default::default()
        };
        let placement = offscreen_placement(window.id, requested, Visibility::OffScreenLeft);
        let mut cache = PlacementCache::new();
        cache.insets.insert(window.id, (0, 0, 0, 0));
        apply_placements(
            std::slice::from_ref(&placement),
            &config,
            Some(&mut cache),
            false,
        )
        .unwrap();
        let first = window.rect();
        assert_eq!(first.x + first.width, requested.x + requested.width);
        assert!(is_placement_parked(window.id));
        assert_eq!(offscreen_placement_matches(window.id), Some(true));
        forget_global_insets(window.id);
        assert_eq!(cached_insets_without_query(window.id, None), None);
        // The completed first move must no longer have an outstanding async submission.
        clear_async_position(window.id);

        apply_placements(std::slice::from_ref(&placement), &config, None, false).unwrap();
        let actual = window.rect();
        let visible_right = actual.x + actual.width - insets.2;
        let requested_right = requested.x + requested.width;
        forget_offscreen_placement(window.id);
        assert!(
            (visible_right - requested_right).abs() <= 1,
            "visible right edge {visible_right} did not reach requested edge {requested_right}; frame {actual:?}, insets {insets:?}"
        );
    }

    #[test]
    fn test_zero_size_hidden_tab_native_park_is_stable_across_inset_cache() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let window = HiddenPopup::new(100, 100, 684, 408);
        let _membership = CloakMembershipGuard::claim(window.id);
        forget_global_insets(window.id);
        clear_inset_cache();
        let original = window.rect();
        assert_eq!((original.width, original.height), (684, 408));
        let logical = Rect::new(-5120, 0, 0, 0);
        let placement = offscreen_placement(window.id, logical, Visibility::OffScreenLeft);
        let config = PlatformConfig::default();

        apply_placements(std::slice::from_ref(&placement), &config, None, false).unwrap();
        let cold = window.rect();

        seed_global_insets(window.id, (7, 1, 7, 8));
        apply_placements(std::slice::from_ref(&placement), &config, None, false).unwrap();
        let warm = window.rect();

        clear_inset_cache();
        apply_placements(std::slice::from_ref(&placement), &config, None, false).unwrap();
        let after_restart = window.rect();

        for observed in [cold, warm, after_restart] {
            assert_eq!(observed.x, logical.x);
            assert_eq!(observed.y, logical.y);
            assert_eq!((observed.width, observed.height), (684, 408));
        }
        forget_global_insets(window.id);
    }

    #[test]
    fn pinned_offscreen_column_skips_scroll_moves_and_rechecks_drift_and_topology() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let _ops = crate::window_ops::isolate_current_thread();

        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let owner = Rect::new(0, 0, 1000, 720);
        let config = PlatformConfig {
            monitor_rects: vec![owner],
            ..Default::default()
        };

        let initial = Rect::new(1000, 8, 240, 180);
        apply_placements(
            &[offscreen_placement(
                window.id,
                initial,
                Visibility::OffScreenRight,
            )],
            &config,
            None,
            false,
        )
        .unwrap();
        assert_eq!(window.rect(), initial);
        assert_eq!(offscreen_placement_matches(window.id), Some(true));
        assert!(is_placement_parked(window.id));

        let before = crate::window_ops::snapshot();
        let mut cache = PlacementCache::new();
        for x in [1100, 1200, 1300, 1400, 1500] {
            let placement = offscreen_placement(
                window.id,
                Rect::new(x, 8, 240, 180),
                Visibility::OffScreenRight,
            );
            apply_placements(&[placement], &config, Some(&mut cache), false).unwrap();
        }
        let landed_target = offscreen_placement(
            window.id,
            Rect::new(1500, 8, 240, 180),
            Visibility::OffScreenRight,
        );
        apply_placements(&[landed_target], &config, None, false).unwrap();
        let after = crate::window_ops::snapshot();

        assert_eq!(
            after.self_ops.move_resize - before.self_ops.move_resize,
            0,
            "already-offscreen bleed column must skip animation and landing moves while scrolling"
        );
        assert_eq!(
            after.self_ops.raw_api_calls - before.self_ops.raw_api_calls,
            0
        );
        assert_eq!(window.rect(), initial);
        assert_eq!(offscreen_placement_matches(window.id), Some(true));
        assert!(is_placement_parked(window.id));

        // Vertical row shift must not stay pinned.
        let shifted_y = offscreen_placement(
            window.id,
            Rect::new(1500, 48, 240, 180),
            Visibility::OffScreenRight,
        );
        apply_placements(&[shifted_y], &config, None, false).unwrap();
        assert_eq!(window.rect(), Rect::new(1500, 48, 240, 180));
        assert_eq!(offscreen_placement_matches(window.id), Some(true));

        // App self-resize off-screen must invalidate pinning and re-record.
        unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                1500,
                48,
                260,
                180,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert_eq!(offscreen_placement_matches(window.id), Some(false));
        let after_resize = offscreen_placement(
            window.id,
            Rect::new(1600, 48, 240, 180),
            Visibility::OffScreenRight,
        );
        apply_placements(&[after_resize], &config, None, false).unwrap();
        assert_eq!(window.rect(), Rect::new(1600, 48, 260, 180));
        assert_eq!(offscreen_placement_matches(window.id), Some(true));

        // Adding a neighbor monitor over the pinned coordinate must stop pinning.
        let neighbor_config = PlatformConfig {
            monitor_rects: vec![owner, Rect::new(1500, 0, 1000, 720)],
            ..Default::default()
        };
        let past_neighbor = offscreen_placement(
            window.id,
            Rect::new(2600, 48, 240, 180),
            Visibility::OffScreenRight,
        );
        apply_placements(&[past_neighbor], &neighbor_config, None, false).unwrap();
        assert_eq!(window.rect(), Rect::new(2600, 48, 260, 180));
        assert_eq!(offscreen_placement_matches(window.id), Some(true));

        // Clearing the animation cache still forgets the pinned off-screen record.
        cache.clear();
        assert_eq!(offscreen_placement_matches(window.id), None);
    }

    #[test]
    fn sync_landed_skips_unchanged_first_frame_and_restores_self_moved_or_resized_window() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let _ops = crate::window_ops::isolate_current_thread();

        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let target = Rect::new(-9800, -10000, 240, 180);
        let request = [WindowPlacement {
            window_id: window.id,
            rect: target,
            visibility: Visibility::Visible,
            column_index: 0,
            row_index: 0,
        }];
        let config = PlatformConfig::default();

        let landed = apply_placements(&request, &config, None, false).unwrap();
        assert_eq!(window.rect(), target);

        let mut cache = PlacementCache::new();
        cache.sync_landed(
            &landed.landings,
            &landed.maximized_skipped_window_ids,
            &landed.submitted_outer_rects,
        );

        // Live-validated hit skips Frame 0 completely when the window stayed put.
        let before_hit = crate::window_ops::snapshot();
        apply_placements(&request, &config, Some(&mut cache), false).unwrap();
        let after_hit = crate::window_ops::snapshot();
        assert_eq!(
            after_hit.self_ops.move_resize - before_hit.self_ops.move_resize,
            0,
            "live-validated SyncLanded entry must skip redundant Frame 0 SetWindowPos"
        );
        assert_eq!(window.rect(), target);

        // If the app moves itself after landing, live validation detects it and restores target.
        unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                target.x + 96,
                target.y,
                target.width,
                target.height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert_eq!(window.rect().x, target.x + 96);
        let before_move_restore = crate::window_ops::snapshot();
        apply_placements(&request, &config, Some(&mut cache), false).unwrap();
        let after_move_restore = crate::window_ops::snapshot();
        assert_eq!(
            after_move_restore.self_ops.move_resize - before_move_restore.self_ops.move_resize,
            1
        );
        assert_eq!(window.rect(), target);

        // Re-sync after another landing, then verify self-resize also misses and restores size.
        let landed_again = apply_placements(&request, &config, None, false).unwrap();
        cache.sync_landed(
            &landed_again.landings,
            &landed_again.maximized_skipped_window_ids,
            &landed_again.submitted_outer_rects,
        );
        unsafe {
            SetWindowPos(
                window.hwnd,
                None,
                target.x,
                target.y,
                target.width + 40,
                target.height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert_eq!(window.rect().width, target.width + 40);
        apply_placements(&request, &config, Some(&mut cache), false).unwrap();
        assert_eq!(window.rect(), target);
    }

    #[test]
    fn sync_landed_rejects_outer_rect_changed_during_measurement() {
        let requested = Rect::new(100, 100, 400, 300);
        let submitted = Rect::new(92, 100, 416, 308);
        let mut landing = PlacementLanding {
            window_id: 0,
            requested_rect: requested,
            requested_visibility: Visibility::Visible,
            actual_visible_rect: Some(requested),
            actual_outer_rect: Some(Rect::new(192, 100, 416, 308)),
            failed: false,
            unreadable: false,
            measurement_deferred: false,
            submitted_outer_rect: None,
            used_frame_insets: None,
            actual_visible_from_dwm: false,
        };
        let submitted_outer_rects = HashMap::from([(0, submitted)]);
        let mut cache = PlacementCache::new();
        cache.sync_landed(&[landing.clone()], &[], &submitted_outer_rects);
        assert!(
            !cache.positions.contains_key(&0),
            "inconsistent landing must not seed the cache"
        );

        landing.actual_outer_rect = Some(submitted);
        cache.sync_landed(&[landing], &[], &submitted_outer_rects);
        assert!(
            cache.positions.contains_key(&0),
            "matching landing should seed the cache"
        );
    }

    fn park_maximized_fixture(window: &HiddenPopup) {
        use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_MAXIMIZE};

        unsafe {
            let _ = ShowWindow(window.hwnd, SW_MAXIMIZE);
            assert!(IsZoomed(window.hwnd).as_bool());
        }
        park_window_for_placement(window.id).unwrap();
        assert!(is_placement_parked(window.id));
    }

    #[test]
    fn parked_maximized_inert_entrant_recovers_before_tile_reaches_monitor() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let _ops = crate::window_ops::isolate_current_thread();

        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        park_maximized_fixture(&window);

        let config = PlatformConfig {
            monitor_rects: vec![Rect::new(0, 0, 1000, 720)],
            ..Default::default()
        };
        let placement = WindowPlacement {
            window_id: window.id,
            rect: Rect::new(-240, 40, 240, 180),
            visibility: Visibility::Visible,
            column_index: 0,
            row_index: 0,
        };
        let mut cache = PlacementCache::new();
        let result = apply_animation_placements(
            &[placement],
            &config,
            &mut cache,
            &HashSet::from([window.id]),
        )
        .unwrap();

        assert_eq!(result.maximized_skipped_window_ids, [window.id]);
        assert!(!is_placement_parked(window.id));
        assert!(!crate::is_move_offscreen_sentinel_rect(&window.rect()));
    }

    #[test]
    fn inert_zero_owner_pixel_entrants_skip_moves_and_preserve_cloak_membership() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let _ops = crate::window_ops::isolate_current_thread();

        let entrant_visible = HiddenPopup::new(-10000, -10000, 240, 180);
        let entrant_maximized = HiddenPopup::new(-10000, -10000, 240, 180);
        let entrant_offscreen = HiddenPopup::new(-10000, -10000, 240, 180);
        let _c1 = ClearPlacementOnDrop(entrant_visible.id);
        let _c2 = ClearPlacementOnDrop(entrant_maximized.id);
        let _c3 = ClearPlacementOnDrop(entrant_offscreen.id);
        let _m1 = CloakMembershipGuard::claim(entrant_visible.id);
        let _m2 = CloakMembershipGuard::claim(entrant_maximized.id);
        let _m3 = CloakMembershipGuard::claim(entrant_offscreen.id);
        let _i1 = ForgetGlobalInsetsOnDrop(entrant_visible.id);
        let _i2 = ForgetGlobalInsetsOnDrop(entrant_maximized.id);
        let _i3 = ForgetGlobalInsetsOnDrop(entrant_offscreen.id);

        park_window_for_placement(entrant_visible.id).unwrap();
        park_maximized_fixture(&entrant_maximized);
        park_window_for_placement(entrant_offscreen.id).unwrap();
        assert!(is_placement_parked(entrant_visible.id));
        assert!(is_placement_parked(entrant_maximized.id));
        assert!(is_placement_parked(entrant_offscreen.id));

        let config = PlatformConfig {
            monitor_rects: vec![Rect::new(0, 0, 1000, 720)],
            ..Default::default()
        };
        let mut cache = PlacementCache::new();
        let inert = HashSet::from([
            entrant_visible.id,
            entrant_maximized.id,
            entrant_offscreen.id,
        ]);
        let off_monitor_frame = [
            WindowPlacement {
                window_id: entrant_visible.id,
                rect: Rect::new(0, 900, 240, 180),
                visibility: Visibility::Visible,
                column_index: 0,
                row_index: 0,
            },
            WindowPlacement {
                window_id: entrant_maximized.id,
                rect: Rect::new(300, 900, 240, 180),
                visibility: Visibility::Visible,
                column_index: 1,
                row_index: 0,
            },
            WindowPlacement {
                window_id: entrant_offscreen.id,
                rect: Rect::new(1200, 900, 240, 180),
                visibility: Visibility::OffScreenRight,
                column_index: 2,
                row_index: 0,
            },
        ];

        let before = crate::window_ops::snapshot();
        apply_animation_placements(&off_monitor_frame, &config, &mut cache, &inert).unwrap();
        let after = crate::window_ops::snapshot();

        assert_eq!(
            after.self_ops.move_resize - before.self_ops.move_resize,
            1,
            "only the maximized entrant needs a SetWindowPos call"
        );
        assert!(
            is_placement_parked(entrant_visible.id),
            "visible inert entrant must keep parked/cloak membership until entering the monitor"
        );
        assert!(
            !is_placement_parked(entrant_maximized.id),
            "maximized inert entrant must recover before its tile reaches the monitor"
        );
        assert!(
            is_placement_parked(entrant_offscreen.id),
            "off-screen inert entrant must keep parked/cloak membership"
        );
        assert!(!cache.positions.contains_key(&entrant_visible.id));
        assert!(!cache.positions.contains_key(&entrant_maximized.id));
        assert!(!cache.positions.contains_key(&entrant_offscreen.id));

        // Next frame: visible and maximized entrants reach the monitor and leave the inert set.
        let visible_target = Rect::new(20, 40, 240, 180);
        let on_monitor_frame = [
            WindowPlacement {
                window_id: entrant_visible.id,
                rect: visible_target,
                visibility: Visibility::Visible,
                column_index: 0,
                row_index: 0,
            },
            WindowPlacement {
                window_id: entrant_maximized.id,
                rect: Rect::new(300, 40, 240, 180),
                visibility: Visibility::Visible,
                column_index: 1,
                row_index: 0,
            },
            WindowPlacement {
                window_id: entrant_offscreen.id,
                rect: Rect::new(1200, 40, 240, 180),
                visibility: Visibility::OffScreenRight,
                column_index: 2,
                row_index: 0,
            },
        ];
        let still_inert = HashSet::from([entrant_offscreen.id]);
        apply_animation_placements(&on_monitor_frame, &config, &mut cache, &still_inert).unwrap();

        assert!(!is_placement_parked(entrant_visible.id));
        assert_eq!(entrant_visible.rect(), visible_target);
        assert!(
            !is_placement_parked(entrant_maximized.id),
            "maximized entrant must remain recovered when its tile enters the monitor"
        );
        assert!(!crate::is_move_offscreen_sentinel_rect(
            &entrant_maximized.rect()
        ));
        assert!(is_placement_parked(entrant_offscreen.id));
    }

    #[test]
    fn drained_full_rect_exit_submission_retires_on_park_without_reprobe_or_queue_endpoint() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let _ops = crate::window_ops::isolate_current_thread();

        let window = HiddenPopup::new(-10000, -10000, 240, 180);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let _membership = CloakMembershipGuard::claim(window.id);
        let _insets = ForgetGlobalInsetsOnDrop(window.id);
        let config = PlatformConfig::default();

        // Simulate a workspace-switch exit slide: async full-rect Visible move
        // to a distinct origin that drains before park_window_for_placement runs.
        let exit_rect = Rect::new(-10000, -10800, 240, 180);
        let mut cache = PlacementCache::new();
        apply_placements(
            &[WindowPlacement {
                window_id: window.id,
                rect: exit_rect,
                visibility: Visibility::Visible,
                column_index: 0,
                row_index: 0,
            }],
            &config,
            Some(&mut cache),
            false,
        )
        .unwrap();
        assert_eq!(window.rect(), exit_rect);
        assert!(lock_async_positions()
            .as_ref()
            .is_some_and(|m| m.contains_key(&window.id)));

        park_window_for_placement(window.id).unwrap();
        assert!(
            lock_async_positions()
                .as_ref()
                .is_none_or(|m| !m.contains_key(&window.id)),
            "drained full-rect exit submission must retire when parked"
        );

        let before = crate::window_ops::snapshot();
        let target = Rect::new(-9000, -9000, 240, 180);
        let result = apply_placements(
            &[WindowPlacement {
                window_id: window.id,
                rect: target,
                visibility: Visibility::Visible,
                column_index: 0,
                row_index: 0,
            }],
            &config,
            None,
            false,
        )
        .unwrap();
        let after = crate::window_ops::snapshot();

        let site_calls = |snap: &crate::window_ops::WindowOpsSnapshot, name: &str| -> u64 {
            snap.sites
                .iter()
                .filter(|s| s.site == name)
                .map(|s| s.counters.raw_api_calls + s.counters.cross_process_msgs)
                .sum()
        };
        assert_eq!(
            site_calls(&after, "placement::queue_endpoint")
                - site_calls(&before, "placement::queue_endpoint"),
            0,
            "retired drained exit must not issue a redundant queue_endpoint SetWindowPos"
        );
        assert_eq!(
            site_calls(&after, "placement::owner_answers_probe")
                - site_calls(&before, "placement::owner_answers_probe"),
            1,
            "retired drained exit must not cause a second owner probe beyond the pass's own"
        );
        assert!(!result.landings[0].measurement_deferred);
        assert_eq!(window.rect(), target);
    }

    #[test]
    fn park_windows_for_placement_carries_captured_lifetime_to_prevent_moving_replacement() {
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::sync::{mpsc, Arc};
        use std::thread;
        use std::time::{Duration, Instant};
        use windows::core::w;
        use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
        use windows::Win32::System::Threading::GetCurrentThreadId;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetPropW,
            PeekMessageW, PostThreadMessageW, SetPropW, SetWindowLongPtrW, GWLP_WNDPROC, MSG,
            PM_REMOVE, WM_NULL, WM_QUIT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetThreadDesktop(thread: u32) -> *mut std::ffi::c_void;
            fn SetThreadDesktop(desktop: *mut std::ffi::c_void) -> i32;
        }

        struct Control {
            null_probes: AtomicUsize,
            null_delay_ms: AtomicU64,
            pause_pump: AtomicBool,
            pump_paused: AtomicBool,
            quit: AtomicBool,
        }

        unsafe extern "system" fn proc_fn(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if message == WM_NULL {
                let ptr = GetPropW(hwnd, w!("LeopardWMParkLifetimeControl")).0;
                if !ptr.is_null() {
                    let control = &*(ptr as *const Control);
                    control.null_probes.fetch_add(1, Ordering::SeqCst);
                    let delay = control.null_delay_ms.load(Ordering::SeqCst);
                    if delay > 0 {
                        thread::sleep(Duration::from_millis(delay));
                    }
                }
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }

        struct Owner {
            id: WindowId,
            token: u64,
            thread_id: u32,
            control: Arc<Control>,
            join: Option<thread::JoinHandle<()>>,
        }

        impl Owner {
            fn spawn(rect: Rect, null_delay_ms: u64, paused: bool) -> Self {
                let control = Arc::new(Control {
                    null_probes: AtomicUsize::new(0),
                    null_delay_ms: AtomicU64::new(null_delay_ms),
                    pause_pump: AtomicBool::new(paused),
                    pump_paused: AtomicBool::new(false),
                    quit: AtomicBool::new(false),
                });
                let thread_control = Arc::clone(&control);
                let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) } as usize;
                let (ready_tx, ready_rx) = mpsc::channel();
                let join = thread::spawn(move || unsafe {
                    if desktop != 0 {
                        let _ = SetThreadDesktop(desktop as *mut _);
                    }
                    let hwnd = CreateWindowExW(
                        WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                        w!("STATIC"),
                        w!("park lifetime regression fixture"),
                        WS_POPUP,
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height,
                        None,
                        None,
                        None,
                        None,
                    )
                    .unwrap();
                    SetPropW(
                        hwnd,
                        w!("LeopardWMParkLifetimeControl"),
                        Some(HANDLE(Arc::as_ptr(&thread_control) as *mut _)),
                    )
                    .unwrap();
                    SetWindowLongPtrW(hwnd, GWLP_WNDPROC, proc_fn as *const () as isize);
                    ready_tx
                        .send((hwnd.0 as usize as WindowId, GetCurrentThreadId()))
                        .unwrap();
                    let mut message = MSG::default();
                    loop {
                        if thread_control.quit.load(Ordering::SeqCst) {
                            let _ = DestroyWindow(hwnd);
                            return;
                        }
                        if thread_control.pause_pump.load(Ordering::SeqCst) {
                            thread_control.pump_paused.store(true, Ordering::SeqCst);
                            thread::sleep(Duration::from_millis(1));
                            continue;
                        }
                        thread_control.pump_paused.store(false, Ordering::SeqCst);
                        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                            if message.message == WM_QUIT {
                                let _ = DestroyWindow(hwnd);
                                return;
                            }
                            DispatchMessageW(&message);
                            if thread_control.pause_pump.load(Ordering::SeqCst)
                                || thread_control.quit.load(Ordering::SeqCst)
                            {
                                break;
                            }
                        }
                        thread::sleep(Duration::from_millis(1));
                    }
                });
                let (id, thread_id) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                let token = crate::window_identity::stamp_managed_lifetime_token(id).unwrap();
                if paused {
                    let deadline = Instant::now() + Duration::from_secs(3);
                    while !control.pump_paused.load(Ordering::SeqCst) {
                        assert!(Instant::now() < deadline, "owner pump did not pause");
                        thread::sleep(Duration::from_millis(1));
                    }
                }
                Self {
                    id,
                    token,
                    thread_id,
                    control,
                    join: Some(join),
                }
            }

            fn resume(&self) {
                self.control.pause_pump.store(false, Ordering::SeqCst);
                let deadline = Instant::now() + Duration::from_secs(3);
                while self.control.pump_paused.load(Ordering::SeqCst) {
                    assert!(Instant::now() < deadline, "owner pump did not resume");
                    thread::sleep(Duration::from_millis(1));
                }
            }
        }

        impl Drop for Owner {
            fn drop(&mut self) {
                mover::forget(self.id);
                let _ = crate::window_identity::clear_window_lifetime_token(self.id);
                self.control.quit.store(true, Ordering::SeqCst);
                self.control.pause_pump.store(false, Ordering::SeqCst);
                unsafe {
                    let _ = PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0));
                }
                if let Some(join) = self.join.take() {
                    join.join().unwrap();
                }
            }
        }

        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let _ops = crate::window_ops::isolate_current_thread();

        let frozen_origin = Rect::new(110, 90, 220, 160);
        let slow_origin = Rect::new(360, 90, 220, 160);
        let frozen = Owner::spawn(frozen_origin, 0, true);
        let slow = Owner::spawn(slow_origin, 5, false);
        let _frozen_cleanup = ClearPlacementOnDrop(frozen.id);
        let _slow_cleanup = ClearPlacementOnDrop(slow.id);
        let _frozen_membership = CloakMembershipGuard::claim(frozen.id);
        let _slow_membership = CloakMembershipGuard::claim(slow.id);

        park_windows_for_placement(&[(frozen.id, Some(frozen.token)), (slow.id, Some(slow.token))]);

        assert!(
            mover::is_marked(frozen.id),
            "unresponsive owner must be marked by park_windows_for_placement"
        );
        assert!(
            frozen.control.pump_paused.load(Ordering::SeqCst),
            "frozen owner was released before park_windows_for_placement returned"
        );
        assert_eq!(
            crate::get_window_chrome_rect(frozen.id),
            Some(frozen_origin),
            "frozen owner must remain at its original rect while deferred"
        );
        assert!(
            !mover::is_marked(slow.id),
            "slow responsive control must not be marked"
        );
        assert!(
            slow.control.null_probes.load(Ordering::SeqCst) >= 1,
            "slow responsive control must be probed by park_windows_for_placement"
        );
        assert!(
            crate::get_window_chrome_rect(slow.id)
                .is_some_and(|r| crate::is_move_offscreen_sentinel_rect(&r)),
            "slow responsive control must park synchronously at the sentinel"
        );

        // Simulate handle replacement before the mover drains the deferred park.
        let new_token = crate::window_identity::stamp_managed_lifetime_token(frozen.id).unwrap();
        assert_ne!(new_token, frozen.token);

        frozen.resume();
        let deadline = Instant::now() + Duration::from_secs(3);
        while pending_async_position(frozen.id) {
            assert!(
                Instant::now() < deadline,
                "mover did not finish processing identity-mismatched deferred park"
            );
            thread::sleep(Duration::from_millis(1));
        }

        assert_eq!(
            crate::get_window_chrome_rect(frozen.id),
            Some(frozen_origin),
            "mover moved a replaced handle on deferred park_windows_for_placement"
        );
    }

    // An unanswered probe on a pre-existing animation record must set wait_for_owner
    // immediately so pending_async_entries does not re-probe and mark a slow owner.
    #[test]
    fn probe_sets_wait_for_owner_on_existing_async_record() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{mpsc, Arc};
        use std::thread;
        use std::time::Duration;
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, GetMessageW, PostThreadMessageW, MSG,
            WM_QUIT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        let paused = Arc::new(AtomicBool::new(true));
        let quit = Arc::new(AtomicBool::new(false));
        let paused_t = Arc::clone(&paused);
        let quit_t = Arc::clone(&quit);
        let (tx, rx) = mpsc::channel();
        let join = thread::spawn(move || unsafe {
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("slow async record fixture"),
                WS_POPUP,
                48,
                48,
                160,
                120,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            tx.send((
                hwnd.0 as usize as u64,
                windows::Win32::System::Threading::GetCurrentThreadId(),
            ))
            .unwrap();
            while paused_t.load(Ordering::SeqCst) && !quit_t.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(1));
            }
            let mut msg = MSG::default();
            while !quit_t.load(Ordering::SeqCst) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
        });
        let (frozen_id, frozen_tid) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let _frozen_cleanup = ClearPlacementOnDrop(frozen_id);
        let frozen_hwnd = window_id_to_hwnd(frozen_id).unwrap();
        let frozen_entry = DeferEntry {
            hwnd: frozen_hwnd,
            window_id: frozen_id,
            x: 300,
            y: 100,
            w: 160,
            h: 120,
            flags: SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER,
            ..fresh_inset_entry(frozen_id, 0)
        };
        record_async_position(&frozen_entry, Some((48, 48)));
        {
            let mut guard = lock_async_positions();
            let submission = guard.as_mut().unwrap().get_mut(&frozen_id).unwrap();
            let stale = std::time::Instant::now()
                - (RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(100));
            submission.first_submitted = stale;
            submission.last_submitted = stale;
        }
        let placement = offscreen_placement(
            frozen_id,
            Rect::new(300, 100, 160, 120),
            Visibility::Visible,
        );
        let deferrals = probe_placement_owners(&[placement], true);
        assert!(deferrals.wait_for_owner.contains(&frozen_id));
        assert!(deferrals.unresponsive.contains(&frozen_id));
        assert!(lock_async_positions().as_ref().unwrap()[&frozen_id].wait_for_owner);

        // Resume owner so pending_async_entries would answer true if it re-probed.
        paused.store(false, Ordering::SeqCst);
        let owner_thread = unsafe { GetWindowThreadProcessId(frozen_hwnd, None) };
        if let Some(answers) = PLACEMENT_OWNER_ANSWERS
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex)
            .as_mut()
        {
            answers.remove(&owner_thread);
        }
        assert!(placement_owner_answers(frozen_hwnd, 50));
        let async_deferrals = pending_async_entries(std::slice::from_ref(&frozen_entry), true);
        assert!(async_deferrals.pending.contains(&frozen_id));
        assert!(async_deferrals.probe_expired.is_empty());
        assert!(!mover::is_marked(frozen_id));

        quit.store(true, Ordering::SeqCst);
        unsafe {
            let _ = PostThreadMessageW(frozen_tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        join.join().unwrap();
    }

    // Clearing wait_for_owner after an owner answers must reset both first_submitted
    // and last_submitted so the queued move gets a full drain wait before probing again.
    #[test]
    fn owner_wait_clear_resets_both_timestamps() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let entry = DeferEntry {
            hwnd: window.hwnd,
            window_id: window.id,
            x: 300,
            y: 100,
            w: 160,
            h: 120,
            flags: SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER,
            ..fresh_inset_entry(window.id, 0)
        };
        record_async_position(&entry, Some((48, 48)));
        {
            let mut guard = lock_async_positions();
            let submission = guard.as_mut().unwrap().get_mut(&window.id).unwrap();
            let stale = std::time::Instant::now() - std::time::Duration::from_secs(1);
            submission.wait_for_owner = true;
            submission.first_submitted = stale;
            submission.last_submitted = stale;
        }
        let placement = offscreen_placement(
            window.id,
            Rect::new(300, 100, 160, 120),
            Visibility::Visible,
        );
        let deferrals = probe_placement_owners(&[placement], true);
        assert!(deferrals.unresponsive.is_empty());
        let cleared = lock_async_positions().as_ref().unwrap()[&window.id];
        assert!(!cleared.wait_for_owner);
        assert!(cleared.first_submitted.elapsed() < RESPONSIVE_OWNER_DRAIN_WAIT);
        assert!(cleared.last_submitted.elapsed() < RESPONSIVE_OWNER_DRAIN_WAIT);

        // Immediately checking pending_async_position must stay pending, not expire and mark.
        assert!(pending_async_position(window.id));
        assert!(!mover::is_marked(window.id));
    }

    // pending_async_position must resolve wait_for_owner once RESPONSIVE_OWNER_DRAIN_WAIT
    // has elapsed, returning true on the resolving call and classifying on the next call.
    #[test]
    fn pending_async_position_resolves_owner_wait_after_drain_wait() {
        let _owner_sweep = OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let window = HiddenPopup::new(48, 48, 160, 120);
        let _cleanup = ClearPlacementOnDrop(window.id);
        let entry = DeferEntry {
            hwnd: window.hwnd,
            window_id: window.id,
            x: 48,
            y: 48,
            w: 160,
            h: 120,
            flags: SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER,
            ..fresh_inset_entry(window.id, 0)
        };
        record_async_position(&entry, Some((48, 48)));
        {
            let mut guard = lock_async_positions();
            let submission = guard.as_mut().unwrap().get_mut(&window.id).unwrap();
            submission.wait_for_owner = true;
            // Fresh wait_for_owner must not resolve before RESPONSIVE_OWNER_DRAIN_WAIT.
            submission.first_submitted = std::time::Instant::now();
            submission.last_submitted = std::time::Instant::now();
        }
        assert!(pending_async_position(window.id));
        assert!(lock_async_positions().as_ref().unwrap()[&window.id].wait_for_owner);

        {
            let mut guard = lock_async_positions();
            let submission = guard.as_mut().unwrap().get_mut(&window.id).unwrap();
            let stale = std::time::Instant::now()
                - (RESPONSIVE_OWNER_DRAIN_WAIT + std::time::Duration::from_millis(50));
            submission.first_submitted = stale;
            submission.last_submitted = stale;
        }
        // Resolving call probes, clears wait_for_owner, resets timestamps, and returns true.
        assert!(pending_async_position(window.id));
        let cleared = lock_async_positions().as_ref().unwrap()[&window.id];
        assert!(!cleared.wait_for_owner);
        assert!(cleared.first_submitted.elapsed() < RESPONSIVE_OWNER_DRAIN_WAIT);
        assert!(cleared.last_submitted.elapsed() < RESPONSIVE_OWNER_DRAIN_WAIT);

        // Next call classifies normally (position already matches target -> drained).
        assert!(!pending_async_position(window.id));
        assert!(!mover::is_marked(window.id));
    }

    // Behavior: a member window is sized below its app's minimum on every path
    // that resizes it, while parking still asks the app.
    // Regression: a path that builds its own flags (nudge, mover, queued
    // endpoint) drops SWP_NOSENDCHANGING and the app clamps the size back.
    #[test]
    fn ignore_min_size_reaches_every_resize_path_but_not_parking() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use windows::core::w;
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
            RegisterClassW, ShowWindow, MINMAXINFO, MSG, PM_REMOVE, SW_SHOWNOACTIVATE,
            WM_GETMINMAXINFO, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WNDCLASSW,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW,
        };

        const MIN_WIDTH: i32 = 400;
        static WIDTHS: Mutex<Vec<i32>> = Mutex::new(Vec::new());
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        static PAUSE: AtomicBool = AtomicBool::new(false);
        static PAUSED: AtomicBool = AtomicBool::new(false);
        static STOP: AtomicBool = AtomicBool::new(false);

        unsafe extern "system" fn window_proc(
            hwnd: HWND,
            message: u32,
            wp: WPARAM,
            lp: LPARAM,
        ) -> LRESULT {
            match message {
                WM_GETMINMAXINFO => {
                    (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize.x = MIN_WIDTH;
                    return LRESULT(0);
                }
                WM_WINDOWPOSCHANGING => {
                    ASKED.fetch_add(1, Ordering::SeqCst);
                }
                WM_WINDOWPOSCHANGED => {
                    let position =
                        &*(lp.0 as *const windows::Win32::UI::WindowsAndMessaging::WINDOWPOS);
                    if !position.flags.contains(SWP_NOSIZE) {
                        WIDTHS.lock().unwrap().push(position.cx);
                    }
                }
                _ => {}
            }
            DefWindowProcW(hwnd, message, wp, lp)
        }

        fn wait_for(mut ready: impl FnMut() -> bool) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !ready() {
                assert!(std::time::Instant::now() < deadline, "fixture timed out");
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }

        struct App {
            id: WindowId,
            join: Option<std::thread::JoinHandle<()>>,
        }
        impl Drop for App {
            fn drop(&mut self) {
                STOP.store(true, Ordering::SeqCst);
                self.join.take().unwrap().join().unwrap();
            }
        }

        let _owner_sweep = OWNER_SWEEP.read().unwrap_or_else(|e| e.into_inner());
        let _serialize = GENERATION_TEST_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        let _cloak = lock_cloak_set_tests();
        let (ready, receiver) = std::sync::mpsc::channel();
        let join = std::thread::spawn(move || unsafe {
            // A sticky-compositor class, so landings also nudge it.
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                lpszClassName: w!("CASCADIA_HOSTING_WINDOW_CLASS"),
                ..Default::default()
            };
            assert_ne!(RegisterClassW(&class), 0);
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class.lpszClassName,
                None,
                WS_OVERLAPPEDWINDOW,
                -9000,
                -10000,
                500,
                240,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            ready.send(hwnd.0 as usize as u64).unwrap();
            while !STOP.load(Ordering::SeqCst) {
                let paused = PAUSE.load(Ordering::SeqCst);
                PAUSED.store(paused, Ordering::SeqCst);
                if !paused {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&message);
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            DestroyWindow(hwnd).unwrap();
        });
        let app = App {
            id: receiver.recv().unwrap(),
            join: Some(join),
        };
        let id = app.id;
        let _cleanup = ClearPlacementOnDrop(id);
        let _membership = CloakMembershipGuard::claim(id);
        let _insets = ForgetGlobalInsetsOnDrop(id);
        let outer_width = || {
            let mut rect = RECT::default();
            unsafe { GetWindowRect(HWND(id as usize as *mut _), &mut rect).unwrap() };
            rect.right - rect.left
        };
        let visible = |x, width| {
            [offscreen_placement(
                id,
                Rect::new(x, -10000, width, 240),
                Visibility::Visible,
            )]
        };
        let plain = PlatformConfig::default();
        let ignoring = PlatformConfig {
            ignore_min_size: HashSet::from([id]),
            ..Default::default()
        };

        ASKED.store(0, Ordering::SeqCst);
        apply_placements(&visible(-9000, 200), &plain, None, false).unwrap();
        assert_eq!(outer_width(), MIN_WIDTH, "outside the set the minimum wins");
        assert!(ASKED.load(Ordering::SeqCst) > 0);

        ASKED.store(0, Ordering::SeqCst);
        WIDTHS.lock().unwrap().clear();
        apply_placements(&visible(-9000, 200), &ignoring, None, false).unwrap();
        let borders = outer_width() - 200;
        assert!(200 + borders < MIN_WIDTH, "synchronous landing clamped");

        let mut cache = PlacementCache::new();
        apply_placements(&visible(-8900, 220), &ignoring, Some(&mut cache), false).unwrap();
        wait_for(|| outer_width() == 220 + borders && !pending_async_position(id));

        PAUSE.store(true, Ordering::SeqCst);
        wait_for(|| PAUSED.load(Ordering::SeqCst));
        apply_placements(&visible(-8800, 240), &ignoring, None, false).unwrap();
        assert_eq!(
            outer_width(),
            220 + borders,
            "a busy owner only gets a queued endpoint"
        );
        PAUSE.store(false, Ordering::SeqCst);
        wait_for(|| outer_width() == 240 + borders && !pending_async_position(id));

        mover::mark(id);
        apply_placements(&visible(-8700, 260), &ignoring, None, false).unwrap();
        wait_for(|| outer_width() == 260 + borders && !mover::pending(id));
        mover::forget(id);

        WIDTHS.lock().unwrap().clear();
        apply_placements(&visible(-8600, 280), &ignoring, None, true).unwrap();
        wait_for(|| !pending_async_position(id));
        let widths = WIDTHS.lock().unwrap().clone();
        assert!(widths.contains(&(279 + borders)), "no nudge: {widths:?}");
        assert!(widths.iter().all(|w| *w < MIN_WIDTH), "{widths:?}");
        assert_eq!(outer_width(), 280 + borders);
        assert_eq!(ASKED.load(Ordering::SeqCst), 0, "a resize asked the app");

        apply_placements(
            &[offscreen_placement(
                id,
                Rect::new(-9000, -10000, 280, 240),
                Visibility::OffScreenLeft,
            )],
            &ignoring,
            None,
            false,
        )
        .unwrap();
        wait_for(|| is_placement_parked(id) && ASKED.load(Ordering::SeqCst) > 0);
        clear_suspected_oversize(id);
    }
}
