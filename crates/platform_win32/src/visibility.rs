//! Off-screen sentinel parking, restore/uncloak recovery, and window positioning.

use crate::enumeration::{collect_all_top_level_window_ids, get_primary_monitor};
use crate::placement::apply_placements;
use crate::types::{PlatformConfig, Win32Error};
use crate::window_identity::{capture_window_identity, window_identity_matches, WindowIdentity};
use crate::MOVE_OFFSCREEN_SENTINEL_COORD;
use crate::{combine_operation_failures, is_benign_side_effect_error, window_id_to_hwnd};
use leopardwm_core_layout::{Rect, Visibility, WindowId, WindowPlacement};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::{mpsc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::HiDpi::{
    SetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsIconic, IsWindow, SetWindowPos, ShowWindow, HWND_TOP, SET_WINDOW_POS_FLAGS,
    SWP_ASYNCWINDOWPOS, SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SW_RESTORE,
};

/// Check whether coordinates indicate MoveOffScreen sentinel placement.
pub fn is_move_offscreen_sentinel_position(x: i32, y: i32) -> bool {
    x <= MOVE_OFFSCREEN_SENTINEL_COORD && y <= MOVE_OFFSCREEN_SENTINEL_COORD
}

/// Check whether a rectangle indicates MoveOffScreen sentinel placement.
pub fn is_move_offscreen_sentinel_rect(rect: &Rect) -> bool {
    is_move_offscreen_sentinel_position(rect.x, rect.y)
}

/// Move a single window to the off-screen sentinel position.
/// Used by workspace switching to hide inactive workspace windows.
pub fn move_window_offscreen(window_id: WindowId) -> Result<(), Win32Error> {
    move_window_offscreen_with_flags(window_id, SET_WINDOW_POS_FLAGS(0)).map(|_| ())
}

pub fn queue_window_offscreen(window_id: WindowId) -> Result<(), Win32Error> {
    let origin = crate::placement::observed_async_position(window_id_to_hwnd(window_id)?);
    if !move_window_offscreen_with_flags(window_id, SWP_ASYNCWINDOWPOS)? {
        crate::placement::record_queued_owner_position(
            window_id,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            origin,
        );
    }
    Ok(())
}

fn move_window_offscreen_with_flags(
    window_id: WindowId,
    extra_flags: SET_WINDOW_POS_FLAGS,
) -> Result<bool, Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    if crate::placement::seal_marked_position(
        hwnd,
        window_id,
        MOVE_OFFSCREEN_SENTINEL_COORD,
        MOVE_OFFSCREEN_SENTINEL_COORD,
        SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
    ) {
        return Ok(true);
    }
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | extra_flags;
    crate::window_ops::record_set_window_pos("visibility::move_window_offscreen", hwnd, flags);
    unsafe {
        if let Err(e) = SetWindowPos(
            hwnd,
            None,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            0,
            0,
            flags,
        ) {
            return Err(Win32Error::SetPositionFailed(format!(
                "Failed to move window {} offscreen: {}",
                window_id, e
            )));
        }
    }
    Ok(false)
}

/// Outcome of [`position_window_with_identity`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionOutcome {
    Positioned,
    DeferredAlreadyMarked,
    DeferredUnresponsive,
    SkippedIdentity,
}

fn submit_offscreen_move_with_identity(
    window_id: WindowId,
    hwnd: HWND,
    identity: WindowIdentity,
    marked: bool,
) -> Result<(bool, bool), Win32Error> {
    if !window_identity_matches(hwnd, identity) {
        return Ok((false, false));
    }
    let flags = SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
    if marked {
        let sealed = crate::placement::seal_marked_position_with_identity(
            hwnd,
            window_id,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            flags,
            Some(identity),
        );
        return Ok((true, sealed));
    }
    crate::window_ops::record_set_window_pos("visibility::move_window_offscreen", hwnd, flags);
    if !window_identity_matches(hwnd, identity) {
        return Ok((false, false));
    }
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            0,
            0,
            flags,
        )
        .map_err(|e| {
            Win32Error::SetPositionFailed(format!(
                "Failed to move window {} offscreen: {}",
                window_id, e
            ))
        })?;
    }
    Ok((true, false))
}

/// Move a window to the off-screen sentinel position only when its handle still
/// matches `expected_token`. Unresponsive owners are marked and sealed on the
/// placement mover instead of blocking the caller. Returns `Ok(false)` when
/// skipped due to an identity mismatch.
pub fn move_window_offscreen_with_identity(
    window_id: WindowId,
    expected_token: Option<u64>,
) -> Result<bool, Win32Error> {
    let check = crate::placement::check_and_mark_placement_owner(window_id, expected_token)?;
    let (identity, marked) = match check {
        crate::placement::PlacementOwnerCheck::IdentityMismatch => return Ok(false),
        crate::placement::PlacementOwnerCheck::AlreadyMarked(identity)
        | crate::placement::PlacementOwnerCheck::JustMarked(identity) => (identity, true),
        crate::placement::PlacementOwnerCheck::Responsive(identity) => (identity, false),
    };
    let hwnd = window_id_to_hwnd(window_id)?;
    submit_offscreen_move_with_identity(window_id, hwnd, identity, marked)
        .map(|(matched, _)| matched)
}

/// Move a batch of windows to the off-screen sentinel position without
/// changing placement-parked or cloak membership, probing each unmarked owner
/// GUI thread at most once via `owner_answers`. Unresponsive owners are marked
/// for the placement mover and sealed with their captured identity instead of
/// blocking the caller. Returns the window IDs deferred to the placement mover.
pub fn move_windows_offscreen_with_identity(
    windows: &[(WindowId, Option<u64>)],
    owner_answers: &mut HashMap<u32, bool>,
) -> Vec<WindowId> {
    let captured = crate::placement::capture_batch_identities(windows);
    let mut deferred = Vec::new();
    for (window_id, identity) in captured {
        let Ok(hwnd) = window_id_to_hwnd(window_id) else {
            continue;
        };
        let Some(marked) = crate::placement::prepare_batch_placement_owner(
            window_id,
            hwnd,
            identity,
            owner_answers,
        ) else {
            continue;
        };
        match submit_offscreen_move_with_identity(window_id, hwnd, identity, marked) {
            Ok((true, true)) => deferred.push(window_id),
            Ok(_) => {}
            Err(e) => tracing::warn!("{}", e),
        }
    }
    deferred
}

/// Move and resize a window to `rect` AND raise it to the top of the normal
/// (non-topmost) window band without activation.
///
/// Raising matters for a freshly-summoned scratchpad: the focus border tracks
/// the window at its own z-level, so the window must be above the
/// previously-focused window for the border to be visible. Responsive owners
/// move synchronously; unresponsive owners are marked and sealed on the
/// placement mover so the caller does not block.
pub fn position_window_with_identity(
    window_id: WindowId,
    rect: Rect,
    expected_token: Option<u64>,
) -> Result<PositionOutcome, Win32Error> {
    let check = crate::placement::check_and_mark_placement_owner(window_id, expected_token)?;
    let (identity, outcome) = match check {
        crate::placement::PlacementOwnerCheck::IdentityMismatch => {
            return Ok(PositionOutcome::SkippedIdentity);
        }
        crate::placement::PlacementOwnerCheck::AlreadyMarked(identity) => {
            (identity, PositionOutcome::DeferredAlreadyMarked)
        }
        crate::placement::PlacementOwnerCheck::JustMarked(identity) => {
            (identity, PositionOutcome::DeferredUnresponsive)
        }
        crate::placement::PlacementOwnerCheck::Responsive(identity) => {
            (identity, PositionOutcome::Positioned)
        }
    };
    let hwnd = window_id_to_hwnd(window_id)?;
    if !window_identity_matches(hwnd, identity) {
        return Ok(PositionOutcome::SkippedIdentity);
    }
    let frame_refresh = crate::window_style::frame_refresh(window_id, hwnd);
    let flags = SWP_NOACTIVATE
        | if frame_refresh.is_some() {
            SWP_FRAMECHANGED
        } else {
            SET_WINDOW_POS_FLAGS(0)
        };
    if outcome != PositionOutcome::Positioned {
        crate::placement::seal_marked_rect(
            hwnd,
            window_id,
            rect,
            flags,
            frame_refresh,
            Some(identity),
        );
        return Ok(outcome);
    }
    crate::placement::note_synchronous_move(window_id);
    crate::window_ops::record_set_window_pos("visibility::position_window", hwnd, flags);
    if !window_identity_matches(hwnd, identity) {
        return Ok(PositionOutcome::SkippedIdentity);
    }
    unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            flags,
        )
        .map_err(|e| {
            Win32Error::SetPositionFailed(format!("Failed to position window {}: {}", window_id, e))
        })?;
    }
    if let Some(mark) = frame_refresh {
        crate::placement::clear_frame_refresh_at_target(window_id, hwnd, mark, rect, flags);
    }
    Ok(PositionOutcome::Positioned)
}

/// Move and resize a window to `rect` AND raise it to the top of the normal
/// (non-topmost) window band without activation. Unresponsive owners are
/// marked and sealed on the placement mover.
pub fn position_window(window_id: WindowId, rect: Rect) -> Result<(), Win32Error> {
    position_window_with_identity(window_id, rect, None).map(|_| ())
}

pub fn compute_restore_rect_from_offscreen(current_rect: &Rect, work_area: &Rect) -> Rect {
    let max_width = work_area.width.max(1);
    let max_height = work_area.height.max(1);
    let width = current_rect.width.max(1).min(max_width);
    let height = current_rect.height.max(1).min(max_height);
    Rect::new(work_area.x, work_area.y, width, height)
}

fn recovery_monitor_bounds(
    context: &str,
    select: impl Fn(crate::types::MonitorInfo) -> Rect,
) -> Option<Vec<Rect>> {
    match crate::enumeration::enumerate_monitors() {
        Ok(monitors) if !monitors.is_empty() => Some(monitors.into_iter().map(select).collect()),
        Ok(_) => {
            tracing::warn!(
                "Skipping non-sentinel {context}: monitor enumeration returned no monitors"
            );
            None
        }
        Err(error) => {
            tracing::warn!(%error, "Skipping non-sentinel {context}: monitor enumeration failed");
            None
        }
    }
}

fn recovery_work_areas() -> Option<Vec<Rect>> {
    recovery_monitor_bounds("queued owner recovery", |monitor| monitor.work_area)
}

fn queued_target_is_offscreen(target: &Rect, work_areas: Option<&[Rect]>) -> bool {
    is_move_offscreen_sentinel_rect(target)
        || work_areas.is_some_and(|areas| areas.iter().all(|area| !target.intersects(area)))
}

fn restore_window_if_offscreen_to_work_area(
    window_id: WindowId,
    work_area: &Rect,
    work_areas: Option<&[Rect]>,
) -> Result<bool, Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;

    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() {
            return Err(Win32Error::WindowNotFound(window_id));
        }

        let mut current_rect = RECT::default();
        GetWindowRect(hwnd, &mut current_rect).map_err(|e| {
            Win32Error::SetPositionFailed(format!(
                "GetWindowRect failed for window {}: {}",
                window_id, e
            ))
        })?;

        let current_rect = Rect::new(
            current_rect.left,
            current_rect.top,
            current_rect.right - current_rect.left,
            current_rect.bottom - current_rect.top,
        );

        let owner_target = crate::placement::owner_wait_target(window_id, &current_rect);
        let owner_wait = owner_target.is_some();
        let restore_needed = owner_target.as_ref().map_or_else(
            || is_move_offscreen_sentinel_rect(&current_rect),
            |target| queued_target_is_offscreen(target, work_areas),
        );
        if !restore_needed {
            return Ok(false);
        }

        let restore_rect = compute_restore_rect_from_offscreen(&current_rect, work_area);
        let async_flag = if owner_wait {
            SWP_ASYNCWINDOWPOS
        } else {
            SET_WINDOW_POS_FLAGS(0)
        };

        if !crate::placement::can_recover_placement_owner(window_id, hwnd, None) {
            return Ok(false);
        }
        if !async_flag.contains(SWP_ASYNCWINDOWPOS) {
            crate::placement::note_synchronous_move(window_id);
        }
        let frame_refresh = crate::window_style::frame_refresh(window_id, hwnd);
        let flags = SWP_NOZORDER
            | SWP_NOACTIVATE
            | async_flag
            | if frame_refresh.is_some() {
                SWP_FRAMECHANGED
            } else {
                SET_WINDOW_POS_FLAGS(0)
            };
        crate::window_ops::record_set_window_pos("visibility::restore_offscreen", hwnd, flags);
        if let Err(e) = SetWindowPos(
            hwnd,
            None,
            restore_rect.x,
            restore_rect.y,
            restore_rect.width,
            restore_rect.height,
            flags,
        ) {
            if !IsWindow(Some(hwnd)).as_bool() {
                return Err(Win32Error::WindowNotFound(window_id));
            }
            return Err(Win32Error::SetPositionFailed(format!(
                "Failed to restore off-screen window {}: {}",
                window_id, e
            )));
        }
        if let Some(mark) = frame_refresh {
            crate::placement::clear_frame_refresh_at_target(
                window_id,
                hwnd,
                mark,
                restore_rect,
                flags,
            );
        }
        if owner_wait {
            crate::placement::record_queued_owner_rect(
                window_id,
                &restore_rect,
                Some((current_rect.x, current_rect.y)),
            );
        }
    }

    Ok(true)
}

// Recovery also runs in DPI-unaware CLI/watchdog threads. Keep monitor and window
// coordinates physical for the entire operation, then restore the caller's context.
// Per-monitor v1 is sufficient here and also works on Windows 10 before v2 support.
struct RecoveryDpiContext(DPI_AWARENESS_CONTEXT);

impl RecoveryDpiContext {
    fn enter() -> Result<Self, Win32Error> {
        let previous =
            unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE) };
        if previous.0.is_null() {
            return Err(Win32Error::SetPositionFailed(format!(
                "Failed to establish physical recovery coordinates: {}",
                windows::core::Error::from_thread()
            )));
        }
        Ok(Self(previous))
    }
}

impl Drop for RecoveryDpiContext {
    fn drop(&mut self) {
        unsafe { SetThreadDpiAwarenessContext(self.0) };
    }
}

// A timed-out native move stays in flight across recovery passes until its owner returns.
static RECOVERY_MOVES: LazyLock<Mutex<HashSet<WindowId>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

struct RecoveryMove(WindowId);

impl Drop for RecoveryMove {
    fn drop(&mut self) {
        RECOVERY_MOVES
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex)
            .remove(&self.0);
    }
}

fn emergency_marked_move_with_identity(
    id: WindowId,
    restored: Rect,
    origin: Option<(i32, i32)>,
    deadline: Instant,
    identity: WindowIdentity,
) -> bool {
    emergency_move_with_identity(
        id,
        RecoveryTarget::Fixed(restored),
        origin,
        deadline,
        identity,
    )
}

enum RecoveryTarget {
    Fixed(Rect),
    Parked(Rect),
}

fn recovery_target_rect(hwnd: HWND, target: RecoveryTarget) -> Option<Rect> {
    match target {
        RecoveryTarget::Fixed(rect) => Some(rect),
        RecoveryTarget::Parked(work_area) => parked_rect(hwnd)
            .map(|current| compute_restore_rect_from_offscreen(&current, &work_area)),
    }
}

fn emergency_move_with_identity(
    id: WindowId,
    target: RecoveryTarget,
    origin: Option<(i32, i32)>,
    deadline: Instant,
    identity: WindowIdentity,
) -> bool {
    if Instant::now() >= deadline
        || !RECOVERY_MOVES
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex)
            .insert(id)
    {
        return false;
    }
    let in_flight = RecoveryMove(id);
    let wait_for_move = matches!(target, RecoveryTarget::Fixed(_));
    let (done_tx, done_rx) = mpsc::channel();
    let helper = std::thread::Builder::new()
        .name("window-recovery-move".into())
        .spawn(move || {
            let in_flight = in_flight;
            let Ok(_dpi) = RecoveryDpiContext::enter() else {
                return;
            };
            let Ok(hwnd) = window_id_to_hwnd(id) else {
                return;
            };
            if Instant::now() < deadline && window_identity_matches(hwnd, identity) {
                let frame_refresh = crate::window_style::frame_refresh(id, hwnd);
                let flags = SWP_NOZORDER
                    | SWP_NOACTIVATE
                    | if frame_refresh.is_some() {
                        SWP_FRAMECHANGED
                    } else {
                        SET_WINDOW_POS_FLAGS(0)
                    };
                // The recorder can block, so keep it before the parked read-to-move gap.
                crate::window_ops::record_set_window_pos(
                    "visibility::emergency_marked_move",
                    hwnd,
                    flags,
                );
                if !window_identity_matches(hwnd, identity) {
                    return;
                }
                let Some(restored) = recovery_target_rect(hwnd, target) else {
                    return;
                };
                let result = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        restored.x,
                        restored.y,
                        restored.width,
                        restored.height,
                        flags,
                    )
                };
                if result.is_ok() {
                    if let Some(mark) = frame_refresh {
                        crate::placement::clear_frame_refresh_at_target(
                            id, hwnd, mark, restored, flags,
                        );
                    }
                    if origin.is_some() {
                        crate::placement::record_queued_owner_rect(id, &restored, origin);
                    }
                }
            }
            drop(in_flight);
            let _ = done_tx.send(());
        });
    if helper.is_ok() && wait_for_move {
        let budget =
            Duration::from_millis(100).min(deadline.saturating_duration_since(Instant::now()));
        let _ = done_rx.recv_timeout(budget);
    }
    helper.is_ok()
}

fn parked_rect(hwnd: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut rect) }.ok()?;
    let rect = Rect::new(
        rect.left,
        rect.top,
        rect.right - rect.left,
        rect.bottom - rect.top,
    );
    is_move_offscreen_sentinel_rect(&rect).then_some(rect)
}

fn is_current_parked_candidate(hwnd: HWND, identity: WindowIdentity) -> bool {
    window_identity_matches(hwnd, identity) && parked_rect(hwnd).is_some()
}

fn restore_parked_candidate(
    id: WindowId,
    identity: WindowIdentity,
    work_area: &Rect,
    deadline: Instant,
) {
    let Ok(hwnd) = window_id_to_hwnd(id) else {
        return;
    };
    if !is_current_parked_candidate(hwnd, identity) {
        return;
    }
    emergency_move_with_identity(
        id,
        RecoveryTarget::Parked(*work_area),
        None,
        deadline,
        identity,
    );
}

/// The outcome of a disposable-process parked-window recovery pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParkedRestore {
    Complete,
    Incomplete,
}

/// Restore parked windows before terminating the calling process.
///
/// The caller must exit immediately afterwards, including on an incomplete
/// result. This operation never uses `SWP_ASYNCWINDOWPOS`.
pub fn restore_parked_windows_before_exit(deadline: Instant) -> ParkedRestore {
    let Ok(_dpi) = RecoveryDpiContext::enter() else {
        return ParkedRestore::Incomplete;
    };
    let Some(work_area) = emergency_primary_work_area() else {
        return ParkedRestore::Incomplete;
    };
    let collection = collect_all_top_level_window_ids();
    let mut incomplete = collection.error.is_some();
    let mut candidates = Vec::new();
    for id in collection.window_ids {
        let Ok(hwnd) = window_id_to_hwnd(id) else {
            continue;
        };
        if parked_rect(hwnd).is_some() {
            if let Some(identity) = capture_window_identity(hwnd) {
                candidates.push((id, identity));
            } else {
                incomplete = true;
            }
        }
    }
    let cutoff = deadline
        .checked_sub(Duration::from_millis(200))
        .unwrap_or(deadline);
    let mut owners: HashMap<u32, VecDeque<_>> = HashMap::new();
    let mut pending = VecDeque::new();
    for &(id, identity) in &candidates {
        let windows = owners.entry(identity.thread_id).or_insert_with(|| {
            pending.push_back(identity.thread_id);
            VecDeque::new()
        });
        windows.push_back((id, identity));
    }
    let mut answered = HashSet::new();
    let mut moving = HashMap::new();
    let mut probes: HashMap<u32, mpsc::Receiver<bool>> = HashMap::new();
    let mut retry_at = HashMap::new();
    while !pending.is_empty() && Instant::now() < cutoff {
        let mut progressed = false;
        for _ in 0..pending.len() {
            if Instant::now() >= cutoff {
                break;
            }
            let thread_id = pending.pop_front().unwrap();
            let &(id, identity) = owners[&thread_id].front().unwrap();
            if let Some(&previous) = moving.get(&thread_id) {
                if RECOVERY_MOVES
                    .lock()
                    .unwrap_or_else(crate::recover_poisoned_mutex)
                    .contains(&previous)
                {
                    pending.push_back(thread_id);
                    continue;
                }
                moving.remove(&thread_id);
            }
            let Some(_hwnd) = window_id_to_hwnd(id)
                .ok()
                .filter(|&hwnd| is_current_parked_candidate(hwnd, identity))
            else {
                owners.get_mut(&thread_id).unwrap().pop_front();
                if !owners[&thread_id].is_empty() {
                    pending.push_back(thread_id);
                }
                progressed = true;
                continue;
            };
            if !answered.contains(&thread_id) {
                if let Some(probe) = probes.get(&thread_id) {
                    match probe.try_recv() {
                        Ok(true) => {
                            answered.insert(thread_id);
                        }
                        Ok(false) | Err(mpsc::TryRecvError::Disconnected) => {
                            retry_at.insert(thread_id, Instant::now() + Duration::from_millis(25));
                        }
                        Err(mpsc::TryRecvError::Empty) => {
                            pending.push_back(thread_id);
                            continue;
                        }
                    }
                    probes.remove(&thread_id);
                    progressed = true;
                } else if retry_at
                    .get(&thread_id)
                    .is_none_or(|&at| Instant::now() >= at)
                {
                    let timeout = cutoff
                        .saturating_duration_since(Instant::now())
                        .as_millis()
                        .min(50) as u32;
                    if timeout > 0 {
                        let (tx, rx) = mpsc::channel();
                        if std::thread::Builder::new()
                            .name("window-recovery-probe".into())
                            .spawn(move || {
                                let hwnd = HWND(id as usize as *mut c_void);
                                let _ = tx
                                    .send(crate::placement::placement_owner_answers(hwnd, timeout));
                            })
                            .is_ok()
                        {
                            probes.insert(thread_id, rx);
                        } else {
                            retry_at.insert(thread_id, Instant::now() + Duration::from_millis(25));
                        }
                        progressed = true;
                    }
                }
                pending.push_back(thread_id);
                continue;
            }
            owners.get_mut(&thread_id).unwrap().pop_front();
            restore_parked_candidate(id, identity, &work_area, cutoff);
            moving.insert(thread_id, id);
            if !owners[&thread_id].is_empty() {
                pending.push_back(thread_id);
            }
            progressed = true;
        }
        if !progressed {
            std::thread::sleep(
                Duration::from_millis(1).min(cutoff.saturating_duration_since(Instant::now())),
            );
        }
    }
    while Instant::now() < deadline {
        if RECOVERY_MOVES
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex)
            .is_empty()
        {
            break;
        }
        std::thread::sleep(
            Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
    incomplete |= candidates.iter().any(|&(id, identity)| {
        window_id_to_hwnd(id).ok().is_some_and(|hwnd| {
            window_identity_matches(hwnd, identity) && parked_rect(hwnd).is_some()
        })
    });
    incomplete |= !RECOVERY_MOVES
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
        .is_empty();
    if incomplete {
        ParkedRestore::Incomplete
    } else {
        ParkedRestore::Complete
    }
}

fn emergency_sentinel_pass(
    window_ids: &[WindowId],
    work_area: &Rect,
    work_areas: Option<&[Rect]>,
    deadline: std::time::Instant,
) -> HashSet<WindowId> {
    let mut started = HashSet::new();
    for &id in window_ids {
        if crate::placement::is_marked_placement_owner(id) && std::time::Instant::now() >= deadline
        {
            break;
        }
        let Ok(hwnd) = window_id_to_hwnd(id) else {
            continue;
        };
        let Some(identity) = capture_window_identity(hwnd) else {
            continue;
        };
        unsafe {
            let mut rect = RECT::default();
            if GetWindowRect(hwnd, &mut rect).is_err() {
                continue;
            }
            let current = Rect::new(
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top,
            );
            let owner_target = crate::placement::owner_wait_target(id, &current);
            let owner_wait = owner_target.is_some();
            let restore_needed = owner_target.as_ref().map_or_else(
                || is_move_offscreen_sentinel_rect(&current),
                |target| queued_target_is_offscreen(target, work_areas),
            );
            if !restore_needed {
                continue;
            }
            let restored = compute_restore_rect_from_offscreen(&current, work_area);
            if crate::placement::is_marked_placement_owner(id)
                && RECOVERY_MOVES
                    .lock()
                    .unwrap_or_else(crate::recover_poisoned_mutex)
                    .contains(&id)
            {
                continue;
            }
            if !crate::placement::can_recover_placement_owner(id, hwnd, Some(deadline)) {
                continue;
            }
            if crate::placement::is_marked_placement_owner(id) {
                if emergency_marked_move_with_identity(
                    id,
                    restored,
                    owner_wait.then_some((current.x, current.y)),
                    deadline,
                    identity,
                ) {
                    started.insert(id);
                }
                continue;
            }
            let frame_refresh = crate::window_style::frame_refresh(id, hwnd);
            let flags = SWP_NOZORDER
                | SWP_NOACTIVATE
                | SWP_ASYNCWINDOWPOS
                | if frame_refresh.is_some() {
                    SWP_FRAMECHANGED
                } else {
                    SET_WINDOW_POS_FLAGS(0)
                };
            crate::window_ops::record_set_window_pos(
                "visibility::emergency_sentinel_restore",
                hwnd,
                flags,
            );
            if !window_identity_matches(hwnd, identity) {
                continue;
            }
            if SetWindowPos(
                hwnd,
                None,
                restored.x,
                restored.y,
                restored.width,
                restored.height,
                flags,
            )
            .is_ok()
            {
                if let Some(mark) = frame_refresh {
                    crate::placement::clear_frame_refresh_at_target(
                        id, hwnd, mark, restored, flags,
                    );
                }
                if owner_wait {
                    crate::placement::record_queued_owner_rect(
                        id,
                        &restored,
                        Some((current.x, current.y)),
                    );
                }
            }
        }
    }
    started
}

fn emergency_primary_work_area() -> Option<Rect> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
    };
    unsafe {
        let monitor = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        let work = info.rcWork;
        Some(Rect::new(
            work.left,
            work.top,
            work.right - work.left,
            work.bottom - work.top,
        ))
    }
}

fn record_maximizebox_outcome(
    outcome: crate::window_style::EmergencyMaximizeboxOutcome,
    pending: &HashSet<WindowId>,
    skipped: &mut HashSet<WindowId>,
    probed: &mut Vec<(WindowId, Instant, Duration)>,
    previous_backoff: Option<Duration>,
) {
    for id in outcome.skipped {
        if !pending.contains(&id) {
            probed.retain(|entry| entry.0 != id);
            skipped.insert(id);
        }
    }
    for id in outcome.probe_failed {
        if pending.contains(&id) || skipped.contains(&id) {
            continue;
        }
        let old = probed
            .iter()
            .position(|entry| entry.0 == id)
            .map(|index| probed.remove(index).2);
        let backoff = old
            .or(previous_backoff)
            .map(|delay| (delay * 2).min(Duration::from_millis(1000)))
            .unwrap_or(Duration::from_millis(150));
        probed.push((id, Instant::now() + backoff, backoff));
    }
}

/// Best-effort tray Quit recovery. The caller must independently enforce `deadline`:
/// shell, DWM, tracing, and style calls can block.
pub fn emergency_restore_windows(window_ids: &[WindowId], deadline: std::time::Instant) {
    crate::floating_topmost::recover(
        crate::floating_topmost::Scope::Only(window_ids),
        Some(deadline),
    );
    crate::placement::stop_placement_mover();
    let Ok(_dpi) = RecoveryDpiContext::enter() else {
        return;
    };
    let Some(work_area) = emergency_primary_work_area() else {
        return;
    };
    let work_areas = recovery_work_areas();
    let (marked, unmarked): (Vec<_>, Vec<_>) = window_ids
        .iter()
        .copied()
        .partition(|&id| crate::placement::is_marked_placement_owner(id));
    emergency_sentinel_pass(&unmarked, &work_area, work_areas.as_deref(), deadline);
    tracing::warn!("Tray Quit fallback fired: shutdown did not complete before its deadline");
    crate::placement::emergency_uncloak_tracked(window_ids);
    if let Some(stopped) = crate::taskbar::emergency_disconnect() {
        while !stopped.load(std::sync::atomic::Ordering::Acquire)
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    crate::window_style::emergency_restore_maximizebox(&unmarked, deadline);
    emergency_sentinel_pass(&unmarked, &work_area, work_areas.as_deref(), deadline);
    emergency_sentinel_pass(&marked, &work_area, work_areas.as_deref(), deadline);
    let (immediate, pending): (Vec<_>, Vec<_>) = {
        let moves = RECOVERY_MOVES
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        marked.iter().copied().partition(|id| !moves.contains(id))
    };
    let mut pending_maximizebox: HashSet<_> = pending.into_iter().collect();
    let mut retry_skipped = HashSet::new();
    let mut retry_probed = Vec::new();
    if !immediate.is_empty() {
        record_maximizebox_outcome(
            crate::window_style::emergency_restore_maximizebox(&immediate, deadline),
            &pending_maximizebox,
            &mut retry_skipped,
            &mut retry_probed,
            None,
        );
    }
    pending_maximizebox.extend(emergency_sentinel_pass(
        &marked,
        &work_area,
        work_areas.as_deref(),
        deadline,
    ));
    const DISCRETIONARY_RETRY_RESERVE: Duration = Duration::from_millis(120);
    while Instant::now() < deadline {
        let (ready, moving) = {
            let moves = RECOVERY_MOVES
                .lock()
                .unwrap_or_else(crate::recover_poisoned_mutex);
            pending_maximizebox.extend(marked.iter().copied().filter(|id| moves.contains(id)));
            retry_skipped.retain(|id| !pending_maximizebox.contains(id));
            retry_probed.retain(|entry| !pending_maximizebox.contains(&entry.0));
            let mut ready = Vec::new();
            pending_maximizebox.retain(|id| {
                if moves.contains(id) {
                    true
                } else {
                    ready.push(*id);
                    false
                }
            });
            retry_skipped.retain(|id| {
                if moves.contains(id) {
                    true
                } else {
                    ready.push(*id);
                    false
                }
            });
            (ready, marked.iter().any(|id| moves.contains(id)))
        };
        let ran_work = if ready.is_empty() {
            false
        } else {
            let outcome = crate::window_style::emergency_restore_maximizebox(&ready, deadline);
            let ran_work = outcome.skipped.len() < ready.len();
            record_maximizebox_outcome(
                outcome,
                &pending_maximizebox,
                &mut retry_skipped,
                &mut retry_probed,
                None,
            );
            ran_work
        };
        if !ran_work && moving {
            let now = Instant::now();
            if let Some(index) = retry_probed
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    deadline.saturating_duration_since(now) >= DISCRETIONARY_RETRY_RESERVE
                        && entry.1 <= now
                })
                .min_by_key(|(_, entry)| (entry.2, entry.1))
                .map(|(index, _)| index)
            {
                let (id, _, backoff) = retry_probed.remove(index);
                record_maximizebox_outcome(
                    crate::window_style::emergency_restore_maximizebox(&[id], deadline),
                    &pending_maximizebox,
                    &mut retry_skipped,
                    &mut retry_probed,
                    Some(backoff),
                );
            }
        }
        if !moving && !retry_probed.is_empty() {
            retry_probed.sort_by_key(|entry| (entry.2, entry.1));
            for (id, _, _) in retry_probed.drain(..) {
                if deadline.saturating_duration_since(Instant::now()) < DISCRETIONARY_RETRY_RESERVE
                {
                    break;
                }
                let outcome = crate::window_style::emergency_restore_maximizebox(&[id], deadline);
                for skipped_id in outcome.skipped {
                    if !pending_maximizebox.contains(&skipped_id) {
                        retry_skipped.insert(skipped_id);
                    }
                }
            }
        }
        if !moving && retry_skipped.is_empty() {
            break;
        }
        std::thread::sleep(
            Duration::from_millis(5).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

pub(crate) fn recover_after_placement_mover(
    window_id: WindowId,
    before: Option<RECT>,
    is_current: impl Fn() -> bool,
) {
    let Ok(_dpi) = RecoveryDpiContext::enter() else {
        return;
    };
    let Ok(primary) = get_primary_monitor() else {
        return;
    };
    let Ok(hwnd) = window_id_to_hwnd(window_id) else {
        return;
    };
    let work_areas = recovery_work_areas().unwrap_or_else(|| vec![primary.work_area]);
    let before = before.map(|r| Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top));
    let restored =
        if let Some(before) = before.filter(|r| work_areas.iter().any(|area| r.intersects(area))) {
            before
        } else {
            let mut current = RECT::default();
            if unsafe { GetWindowRect(hwnd, &mut current) }.is_err() {
                return;
            }
            compute_restore_rect_from_offscreen(
                &Rect::new(
                    current.left,
                    current.top,
                    current.right - current.left,
                    current.bottom - current.top,
                ),
                &primary.work_area,
            )
        };
    if !is_current() {
        return;
    }
    crate::placement::dwm_uncloak_window(window_id);
    if !is_current() {
        return;
    }
    let frame_refresh = crate::window_style::frame_refresh(window_id, hwnd);
    let flags = SWP_NOZORDER
        | SWP_NOACTIVATE
        | if frame_refresh.is_some() {
            SWP_FRAMECHANGED
        } else {
            SET_WINDOW_POS_FLAGS(0)
        };
    crate::window_ops::record_set_window_pos("visibility::recover_after_mover", hwnd, flags);
    match unsafe {
        SetWindowPos(
            hwnd,
            None,
            restored.x,
            restored.y,
            restored.width,
            restored.height,
            flags,
        )
    } {
        Ok(()) => {
            if let Some(mark) = frame_refresh {
                crate::placement::clear_frame_refresh_at_target(
                    window_id, hwnd, mark, restored, flags,
                );
            }
        }
        Err(error) => {
            tracing::warn!(window_id, %error, "Could not recover a late placement mover call")
        }
    }
}

/// Restore a window parked at sentinel coordinates or queued off-screen to the
/// primary monitor.
///
/// Returns `Ok(true)` for a completed or queued restore, `Ok(false)` if recovery
/// is unnecessary or the placement owner cannot be recovered, and `Err` on failure.
pub fn restore_window_moved_offscreen(window_id: WindowId) -> Result<bool, Win32Error> {
    let _dpi = RecoveryDpiContext::enter()?;
    let primary = get_primary_monitor()?;
    let work_areas = recovery_work_areas();
    restore_window_if_offscreen_to_work_area(window_id, &primary.work_area, work_areas.as_deref())
}

pub(crate) fn restore_windows_moved_offscreen_with_work_area<F>(
    window_ids: &[WindowId],
    work_area: &Rect,
    work_areas: Option<&[Rect]>,
    mut restore_one: F,
) -> (usize, Vec<String>)
where
    F: FnMut(WindowId, &Rect, Option<&[Rect]>) -> Result<bool, Win32Error>,
{
    let mut restored_count: usize = 0;
    let mut failures: Vec<String> = Vec::new();

    let mut window_ids = window_ids.to_vec();
    window_ids.sort_by_key(|&id| crate::placement::is_marked_placement_owner(id));
    for window_id in window_ids {
        match restore_one(window_id, work_area, work_areas) {
            Ok(true) => restored_count += 1,
            Ok(false) => {}
            Err(e) if is_benign_side_effect_error(&e) => {
                tracing::debug!(
                    "Ignoring benign race during MoveOffScreen restore for {}: {}",
                    window_id,
                    e
                );
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to restore off-screen window {} during shutdown recovery: {}",
                    window_id,
                    e
                );
                failures.push(format!("window {}: {}", window_id, e));
            }
        }
    }

    (restored_count, failures)
}

/// Restore windows parked at MoveOffScreen sentinel coordinates or queued off-screen.
///
/// Returns the number of restored windows or queued restores. If any window restore
/// fails, this returns an aggregated error after attempting all windows.
pub fn restore_windows_moved_offscreen(window_ids: &[WindowId]) -> Result<usize, Win32Error> {
    restore_offscreen_windows(window_ids, false)
}

/// Restore unmarked windows, uncloak, then restore marked windows.
/// Counts and aggregated errors follow `restore_windows_moved_offscreen`.
pub fn restore_windows_moved_offscreen_and_uncloak(
    window_ids: &[WindowId],
) -> Result<usize, Win32Error> {
    restore_offscreen_windows(window_ids, true)
}

fn restore_offscreen_windows(window_ids: &[WindowId], uncloak: bool) -> Result<usize, Win32Error> {
    let mut pending_uncloak = uncloak;
    crate::placement::stop_placement_mover();
    if window_ids.is_empty() {
        return Ok(0);
    }

    let _dpi = RecoveryDpiContext::enter()?;
    let primary = get_primary_monitor()?;
    let work_areas = recovery_work_areas();
    let (restored_count, failures) = restore_windows_moved_offscreen_with_work_area(
        window_ids,
        &primary.work_area,
        work_areas.as_deref(),
        |window_id, work_area, work_areas| {
            if crate::placement::is_marked_placement_owner(window_id) && pending_uncloak {
                pending_uncloak = false;
                crate::dwm_uncloak_all();
            }
            restore_window_if_offscreen_to_work_area(window_id, work_area, work_areas)
        },
    );
    if pending_uncloak {
        crate::dwm_uncloak_all();
    }

    if !failures.is_empty() {
        return Err(combine_operation_failures(
            "Failed to restore one or more MoveOffScreen windows",
            failures,
        ));
    }

    Ok(restored_count)
}

fn restore_managed_window_for_orderly_quit(
    window_id: WindowId,
    identity: WindowIdentity,
    work_area: &Rect,
    monitor_rects: Option<&[Rect]>,
    owner_answers: &mut HashMap<u32, bool>,
) -> Result<bool, Win32Error> {
    let hwnd = window_id_to_hwnd(window_id)?;
    unsafe {
        if !window_identity_matches(hwnd, identity) || IsIconic(hwnd).as_bool() {
            return Ok(false);
        }
        let answered = match owner_answers.get(&identity.thread_id).copied() {
            Some(answered) => answered,
            None => {
                let answered = crate::placement::placement_owner_answers(hwnd, 50);
                if !window_identity_matches(hwnd, identity) {
                    return Ok(false);
                }
                owner_answers.insert(identity.thread_id, answered);
                answered
            }
        };
        if !window_identity_matches(hwnd, identity) || IsIconic(hwnd).as_bool() {
            return Ok(false);
        }
        // Measure after the probe so geometry changes during the wait do not produce a stale rect.
        let mut raw_rect = RECT::default();
        GetWindowRect(hwnd, &mut raw_rect).map_err(|e| {
            Win32Error::SetPositionFailed(format!(
                "GetWindowRect failed for window {}: {}",
                window_id, e
            ))
        })?;
        let current_rect = Rect::new(
            raw_rect.left,
            raw_rect.top,
            raw_rect.right - raw_rect.left,
            raw_rect.bottom - raw_rect.top,
        );
        let current_offscreen = queued_target_is_offscreen(&current_rect, monitor_rects);
        let owner_wait = crate::placement::owner_wait_target(window_id, &current_rect)
            .is_some_and(|target| queued_target_is_offscreen(&target, monitor_rects));
        let pending_offscreen = owner_wait
            || crate::placement::pending_async_target_rect(window_id, &current_rect)
                .is_some_and(|target| queued_target_is_offscreen(&target, monitor_rects));
        let is_marked = crate::placement::is_marked_placement_owner(window_id);
        let is_parked = crate::placement::is_placement_parked(window_id);
        let needs_async_guard = pending_offscreen || is_marked || is_parked;

        let (restore_rect, preserve_size, use_async) = if current_offscreen {
            (
                compute_restore_rect_from_offscreen(&current_rect, work_area),
                false,
                !answered,
            )
        } else if !answered || needs_async_guard {
            // Preserve current location with SWP_NOSIZE behind any pending off-screen
            // frame even when async submission or park tracking has already cleared.
            (current_rect, true, true)
        } else {
            return Ok(false);
        };

        if !use_async {
            crate::placement::note_synchronous_move(window_id);
        }
        let frame_refresh = crate::window_style::frame_refresh(window_id, hwnd);
        let flags = SWP_NOZORDER
            | SWP_NOACTIVATE
            | if use_async {
                SWP_ASYNCWINDOWPOS
            } else {
                SET_WINDOW_POS_FLAGS(0)
            }
            | if preserve_size {
                SWP_NOSIZE
            } else {
                SET_WINDOW_POS_FLAGS(0)
            }
            | if frame_refresh.is_some() {
                SWP_FRAMECHANGED
            } else {
                SET_WINDOW_POS_FLAGS(0)
            };
        crate::window_ops::record_set_window_pos("visibility::orderly_quit_restore", hwnd, flags);
        if let Err(e) = SetWindowPos(
            hwnd,
            None,
            restore_rect.x,
            restore_rect.y,
            restore_rect.width,
            restore_rect.height,
            flags,
        ) {
            if !IsWindow(Some(hwnd)).as_bool() {
                return Err(Win32Error::WindowNotFound(window_id));
            }
            return Err(Win32Error::SetPositionFailed(format!(
                "Failed to restore managed window {} during orderly quit: {}",
                window_id, e
            )));
        }
        if let Some(mark) = frame_refresh {
            crate::placement::clear_frame_refresh_at_target(
                window_id,
                hwnd,
                mark,
                restore_rect,
                flags,
            );
        }
        // WM_NULL does not prove older posted frames drained; queue the same final
        // position after a direct restore when the owner may still apply one.
        if !use_async && needs_async_guard && window_identity_matches(hwnd, identity) {
            let guard_flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE | SWP_ASYNCWINDOWPOS;
            crate::window_ops::record_set_window_pos(
                "visibility::orderly_quit_restore_guard",
                hwnd,
                guard_flags,
            );
            let _ = SetWindowPos(
                hwnd,
                None,
                restore_rect.x,
                restore_rect.y,
                0,
                0,
                guard_flags,
            );
            if owner_wait {
                crate::placement::record_queued_owner_position(
                    window_id,
                    restore_rect.x,
                    restore_rect.y,
                    Some((restore_rect.x, restore_rect.y)),
                );
            }
        } else if use_async && owner_wait {
            if preserve_size {
                crate::placement::record_queued_owner_position(
                    window_id,
                    restore_rect.x,
                    restore_rect.y,
                    Some((current_rect.x, current_rect.y)),
                );
            } else {
                crate::placement::record_queued_owner_rect(
                    window_id,
                    &restore_rect,
                    Some((current_rect.x, current_rect.y)),
                );
            }
        }
        if window_identity_matches(hwnd, identity) {
            crate::placement::dwm_uncloak_window(window_id);
        }
    }
    Ok(true)
}

/// Restore managed windows during orderly quit.
///
/// Captures admission-checked identities before stopping the mover or probing
/// owners (at most once per GUI thread per batch). Responsive off-screen
/// windows are restored directly and, when an older off-screen move may still
/// be pending, receive a queued guard to the same position. Unresponsive
/// off-screen windows receive a queued restore only. Visible windows that may
/// still have a pending off-screen move preserve their position behind it.
pub fn restore_managed_windows_for_orderly_quit(
    windows: &[(WindowId, Option<u64>)],
) -> Result<usize, Win32Error> {
    let captured = crate::placement::capture_batch_identities(windows);
    crate::placement::stop_placement_mover();
    if captured.is_empty() {
        return Ok(0);
    }

    let _dpi = RecoveryDpiContext::enter()?;
    let primary = get_primary_monitor()?;
    let monitor_rects = recovery_monitor_bounds("orderly-quit restore", |monitor| monitor.rect);
    let mut owner_answers: HashMap<u32, bool> = HashMap::new();
    let mut restored_count = 0usize;
    let mut failures = Vec::new();
    for (window_id, identity) in captured {
        match restore_managed_window_for_orderly_quit(
            window_id,
            identity,
            &primary.work_area,
            monitor_rects.as_deref(),
            &mut owner_answers,
        ) {
            Ok(true) => restored_count += 1,
            Ok(false) => {}
            Err(e) if is_benign_side_effect_error(&e) => {
                tracing::debug!(
                    "Ignoring benign race during orderly-quit restore for {}: {}",
                    window_id,
                    e
                );
            }
            Err(e) => {
                tracing::warn!(
                    "Failed to restore managed window {} during orderly quit: {}",
                    window_id,
                    e
                );
                failures.push(format!("window {}: {}", window_id, e));
            }
        }
    }

    if !failures.is_empty() {
        return Err(combine_operation_failures(
            "Failed to restore one or more managed windows during orderly quit",
            failures,
        ));
    }

    Ok(restored_count)
}

/// Uncloak managed windows and recover sentinel or queued
/// off-screen placements to the primary monitor, best-effort.
///
/// Restore errors are logged rather than returned.
pub fn uncloak_all_managed_windows(window_ids: &[WindowId]) {
    crate::dwm_uncloak_all();
    if let Err(e) = restore_windows_moved_offscreen(window_ids) {
        tracing::warn!(
            "MoveOffScreen shutdown recovery had one or more failures: {}",
            e
        );
    }

    tracing::info!(
        "Restored {} managed windows during shutdown",
        window_ids.len()
    );
}

struct OffscreenRecovery {
    restored_count: usize,
    error: Option<Win32Error>,
}

fn restore_all_windows_moved_offscreen(include_marked: bool) -> OffscreenRecovery {
    let _dpi = match RecoveryDpiContext::enter() {
        Ok(context) => context,
        Err(error) => {
            return OffscreenRecovery {
                restored_count: 0,
                error: Some(error),
            }
        }
    };
    let primary = match get_primary_monitor() {
        Ok(primary) => primary,
        Err(error) => {
            return OffscreenRecovery {
                restored_count: 0,
                error: Some(error),
            }
        }
    };
    let mut collection = collect_all_top_level_window_ids();
    if !include_marked {
        collection
            .window_ids
            .retain(|&id| !crate::placement::is_marked_placement_owner(id));
    }
    let work_areas = recovery_work_areas();
    let (restored_count, mut failures) = restore_windows_moved_offscreen_with_work_area(
        &collection.window_ids,
        &primary.work_area,
        work_areas.as_deref(),
        restore_window_if_offscreen_to_work_area,
    );
    if let Some(error) = collection.error {
        failures.push(format!("top-level window enumeration: {error}"));
    }
    let error = (!failures.is_empty()).then(|| {
        combine_operation_failures(
            "Failed to restore one or more MoveOffScreen windows",
            failures,
        )
    });
    OffscreenRecovery {
        restored_count,
        error,
    }
}

/// Recover top-level windows parked at sentinel coordinates or queued off-screen,
/// best-effort. Returns the number of completed or queued restores.
///
/// Does not require daemon state, so it can run from panic hooks when that state
/// is unavailable or poisoned.
pub fn restore_all_windows_moved_offscreen_best_effort() -> usize {
    crate::placement::stop_placement_mover();
    let recovery = restore_all_windows_moved_offscreen(true);
    if let Some(error) = recovery.error {
        eprintln!(
            "[leopardwm] Emergency MoveOffScreen restore had a failure: {}",
            error
        );
    }
    if recovery.restored_count > 0 {
        eprintln!(
            "[leopardwm] Emergency MoveOffScreen restore recovered {} window(s)",
            recovery.restored_count
        );
    }
    recovery.restored_count
}

pub(crate) fn uncloak_unmarked_windows_for_recovery() {
    crate::placement::stop_placement_mover();
    crate::dwm_uncloak_all();
    let recovery = restore_all_windows_moved_offscreen(false);
    if let Some(error) = recovery.error {
        eprintln!("[leopardwm] Unmarked window recovery had a failure: {error}");
    }
}

/// Uncloak tracked windows and recover top-level sentinel or queued off-screen
/// placements, best-effort.
///
/// Does not require daemon state, so it can run from panic hooks when that state
/// is unavailable or poisoned.
pub fn uncloak_all_visible_windows() {
    crate::dwm_uncloak_all();
    let _ = restore_all_windows_moved_offscreen_best_effort();
    // eprintln because tracing may not work in a panic hook
    eprintln!("[leopardwm] Emergency window restore complete");
}

/// Cascade windows from the primary monitor work area's origin.
///
/// Each window uses 50% of the work-area height with approximately 4:3 width
/// and 30px offsets. Off-screen windows are first restored, then cascaded.
pub fn cascade_windows(window_ids: &[WindowId]) -> Result<(), Win32Error> {
    crate::placement::cancel_window_placement_moves(window_ids);
    let work_area =
        get_primary_monitor().map_or(Rect::new(0, 0, 1920, 1080), |monitor| monitor.work_area);
    cascade_windows_with(
        window_ids,
        work_area,
        || {
            for &window_id in window_ids {
                crate::placement::dwm_uncloak_window(window_id);
            }
            let recovery = restore_all_windows_moved_offscreen(true);
            tracing::info!(
                restored_count = recovery.restored_count,
                partial = recovery.error.is_some(),
                "Release MoveOffScreen recovery completed"
            );
            recovery.error.map_or(Ok(()), Err)
        },
        restore_minimized_window,
        |placements| apply_placements(placements, &PlatformConfig::default(), None, true),
        crate::is_window_valid,
    )
}

fn restore_minimized_window(window_id: WindowId) -> Result<(), Win32Error> {
    restore_minimized_window_with(
        window_id,
        |window_id| unsafe { IsIconic(HWND(window_id as *mut c_void)).as_bool() },
        |window_id| unsafe {
            let hwnd = HWND(window_id as *mut c_void);
            crate::window_ops::record_show_window("visibility::restore_minimized", hwnd);
            let _ = ShowWindow(hwnd, SW_RESTORE);
        },
        crate::is_window_valid,
    )
}

fn restore_minimized_window_with<I, R, L>(
    window_id: WindowId,
    mut is_iconic: I,
    mut restore: R,
    mut is_live: L,
) -> Result<(), Win32Error>
where
    I: FnMut(WindowId) -> bool,
    R: FnMut(WindowId),
    L: FnMut(WindowId) -> bool,
{
    if !is_iconic(window_id) {
        return Ok(());
    }

    restore(window_id);
    if !is_iconic(window_id) || !is_live(window_id) {
        return Ok(());
    }

    Err(Win32Error::SetPositionFailed(format!(
        "Window {window_id} remained minimized after restore"
    )))
}

fn cascade_windows_with<R, M, A, L>(
    window_ids: &[WindowId],
    work_area: Rect,
    mut recover: R,
    mut restore_minimized: M,
    mut apply: A,
    mut is_live: L,
) -> Result<(), Win32Error>
where
    R: FnMut() -> Result<(), Win32Error>,
    M: FnMut(WindowId) -> Result<(), Win32Error>,
    A: FnMut(&[WindowPlacement]) -> Result<crate::placement::ApplyPlacementsResult, Win32Error>,
    L: FnMut(WindowId) -> bool,
{
    let recovery_error = recover().err();
    // Use height as the base so windows look reasonable on ultrawide monitors.
    let cascade_h = (work_area.height as f64 * 0.5) as i32;
    let cascade_w = (cascade_h as f64 * 1.33) as i32; // Approximately 4:3.
    let placements: Vec<WindowPlacement> = window_ids
        .iter()
        .enumerate()
        .map(|(index, &window_id)| {
            let offset = index as i32 * 30;
            WindowPlacement {
                window_id,
                rect: Rect::new(
                    work_area.x + offset,
                    work_area.y + offset,
                    cascade_w,
                    cascade_h,
                ),
                visibility: Visibility::Visible,
                column_index: 0,
                row_index: 0,
            }
        })
        .collect();

    let mut failures = Vec::new();
    if let Some(error) = recovery_error {
        failures.push(format!("MoveOffScreen recovery: {error}"));
    }
    for &window_id in window_ids {
        if let Err(error) = restore_minimized(window_id) {
            if is_benign_side_effect_error(&error) || !is_live(window_id) {
                tracing::debug!(
                    "Ignoring vanished window {} during cascade restore: {}",
                    window_id,
                    error
                );
            } else {
                failures.push(format!("restore minimized window {window_id}: {error}"));
            }
        }
    }
    match apply(&placements) {
        Ok(result) => {
            for window_id in result.maximized_skipped_window_ids {
                if is_live(window_id) {
                    failures.push(format!(
                        "window {window_id} was skipped because it remained maximized"
                    ));
                }
            }
            for landing in result.landings {
                if (landing.failed || (landing.unreadable && !landing.measurement_deferred))
                    && is_live(landing.window_id)
                {
                    failures.push(format!(
                        "window {} could not be {} after cascade",
                        landing.window_id,
                        if landing.failed {
                            "positioned"
                        } else {
                            "verified"
                        }
                    ));
                }
            }
        }
        Err(error) => failures.push(format!("apply cascade placements: {error}")),
    }

    if failures.is_empty() {
        Ok(())
    } else {
        Err(combine_operation_failures(
            "Failed to cascade one or more windows",
            failures,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::HiDpi::{
        AreDpiAwarenessContextsEqual, GetThreadDpiAwarenessContext, DPI_AWARENESS_CONTEXT_UNAWARE,
    };

    #[test]
    fn cascade_continues_after_enumeration_failure_and_reports_it() {
        let window_ids = [10, 20];
        let mut restored = Vec::new();
        let mut applied = Vec::new();
        let error = cascade_windows_with(
            &window_ids,
            Rect::new(0, 0, 1920, 1080),
            || {
                Err(Win32Error::EnumerationFailed(
                    "EnumWindows failed".to_string(),
                ))
            },
            |window_id| {
                restored.push(window_id);
                Ok(())
            },
            |placements| {
                applied.extend(placements.iter().map(|placement| placement.window_id));
                Ok(Default::default())
            },
            |_| true,
        )
        .unwrap_err();

        assert_eq!(restored, window_ids);
        assert_eq!(applied, window_ids);
        assert!(error.to_string().contains("EnumWindows failed"));
    }

    #[test]
    fn cascade_reports_live_failed_and_unreadable_landings_without_size_mismatch() {
        let result = cascade_windows_with(
            &[10, 20, 30],
            Rect::new(0, 0, 1920, 1080),
            || Ok(()),
            |_| Ok(()),
            |placements| {
                Ok(crate::placement::ApplyPlacementsResult {
                    landings: vec![
                        crate::placement::PlacementLanding {
                            window_id: 10,
                            requested_rect: placements[0].rect,
                            requested_visibility: Visibility::Visible,
                            actual_visible_rect: None,
                            actual_outer_rect: None,
                            failed: true,
                            unreadable: false,
                            measurement_deferred: false,
                            submitted_outer_rect: None,
                            used_frame_insets: None,
                            actual_visible_from_dwm: false,
                        },
                        crate::placement::PlacementLanding {
                            window_id: 20,
                            requested_rect: placements[1].rect,
                            requested_visibility: Visibility::Visible,
                            actual_visible_rect: None,
                            actual_outer_rect: None,
                            failed: false,
                            unreadable: true,
                            measurement_deferred: false,
                            submitted_outer_rect: None,
                            used_frame_insets: None,
                            actual_visible_from_dwm: false,
                        },
                    ],
                    ..Default::default()
                })
            },
            |_| true,
        )
        .unwrap_err();
        assert!(result.to_string().contains("10"));
        assert!(result.to_string().contains("20"));
    }

    #[test]
    fn cascade_accepts_successful_landings_with_size_mismatches() {
        assert!(cascade_windows_with(
            &[10],
            Rect::new(0, 0, 1920, 1080),
            || Ok(()),
            |_| Ok(()),
            |placements| {
                Ok(crate::placement::ApplyPlacementsResult {
                    landings: vec![crate::placement::PlacementLanding {
                        window_id: 10,
                        requested_rect: placements[0].rect,
                        requested_visibility: Visibility::Visible,
                        actual_visible_rect: Some(Rect::new(0, 0, 800, 600)),
                        actual_outer_rect: Some(Rect::new(0, 0, 804, 604)),
                        failed: false,
                        unreadable: false,
                        measurement_deferred: false,
                        submitted_outer_rect: None,
                        used_frame_insets: None,
                        actual_visible_from_dwm: false,
                    }],
                    ..Default::default()
                })
            },
            |_| true,
        )
        .is_ok());
    }

    #[test]
    fn cascade_reports_outer_apply_error_after_attempting_every_restore() {
        let mut restored = Vec::new();
        let error = cascade_windows_with(
            &[10, 20],
            Rect::new(0, 0, 1920, 1080),
            || Ok(()),
            |window_id| {
                restored.push(window_id);
                Ok(())
            },
            |_| Err(Win32Error::SetPositionFailed("apply failed".to_string())),
            |_| true,
        )
        .unwrap_err();
        assert_eq!(restored, [10, 20]);
        assert!(error.to_string().contains("apply failed"));
    }

    #[test]
    fn cascade_ignores_vanished_windows_but_reports_live_skipped_outcomes() {
        let error = cascade_windows_with(
            &[10, 20, 30, 40, 50],
            Rect::new(0, 0, 1920, 1080),
            || Ok(()),
            |window_id| {
                if window_id == 10 {
                    Err(Win32Error::SetPositionFailed(
                        "destroyed during restore".to_string(),
                    ))
                } else {
                    Ok(())
                }
            },
            |placements| {
                Ok(crate::placement::ApplyPlacementsResult {
                    maximized_skipped_window_ids: vec![20, 30],
                    landings: vec![
                        crate::placement::PlacementLanding {
                            window_id: 40,
                            requested_rect: placements[3].rect,
                            requested_visibility: Visibility::Visible,
                            actual_visible_rect: None,
                            actual_outer_rect: None,
                            failed: true,
                            unreadable: false,
                            measurement_deferred: false,
                            submitted_outer_rect: None,
                            used_frame_insets: None,
                            actual_visible_from_dwm: false,
                        },
                        crate::placement::PlacementLanding {
                            window_id: 50,
                            requested_rect: placements[4].rect,
                            requested_visibility: Visibility::Visible,
                            actual_visible_rect: None,
                            actual_outer_rect: None,
                            failed: false,
                            unreadable: true,
                            measurement_deferred: false,
                            submitted_outer_rect: None,
                            used_frame_insets: None,
                            actual_visible_from_dwm: false,
                        },
                    ],
                    ..Default::default()
                })
            },
            |window_id| !matches!(window_id, 10 | 30 | 40),
        )
        .unwrap_err();

        let message = error.to_string();
        assert!(message.contains("20"));
        assert!(message.contains("50"));
        assert!(!message.contains("destroyed during restore"));
        assert!(!message.contains("window 30"));
        assert!(!message.contains("window 40"));
    }

    #[test]
    fn cascade_rechecks_liveness_after_real_minimized_restore_failure() {
        for live_at_caller in [false, true] {
            let liveness_reads = std::cell::Cell::new(0);
            let is_live = |_| {
                let read = liveness_reads.get();
                liveness_reads.set(read + 1);
                read == 0 || live_at_caller
            };
            let result = cascade_windows_with(
                &[10],
                Rect::new(0, 0, 1920, 1080),
                || Ok(()),
                |window_id| restore_minimized_window_with(window_id, |_| true, |_| {}, is_live),
                |_| Ok(Default::default()),
                is_live,
            );
            assert_eq!(liveness_reads.get(), 2);
            if live_at_caller {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("remained minimized"));
            } else {
                result.unwrap();
            }
        }
    }

    #[test]
    fn restore_minimized_window_reports_a_live_window_that_stays_iconic() {
        let mut iconic_states = [true, true].into_iter();
        let error = restore_minimized_window_with(
            10,
            |_| iconic_states.next().unwrap_or(true),
            |_| {},
            |_| true,
        )
        .unwrap_err();
        assert!(error.to_string().contains("remained minimized"));
    }

    #[test]
    fn restore_minimized_window_ignores_a_window_that_vanishes_during_restore() {
        let mut iconic_states = [true, true].into_iter();
        assert!(restore_minimized_window_with(
            10,
            |_| iconic_states.next().unwrap_or(true),
            |_| {},
            |_| false,
        )
        .is_ok());
    }

    #[test]
    fn cascade_empty_input_applies_empty_placements() {
        let mut applied = false;
        assert!(cascade_windows_with(
            &[],
            Rect::new(0, 0, 1920, 1080),
            || Ok(()),
            |_| unreachable!("no windows should be restored"),
            |placements| {
                assert!(placements.is_empty());
                applied = true;
                Ok(Default::default())
            },
            |_| true,
        )
        .is_ok());
        assert!(applied);
    }

    fn set_test_dpi_context(context: DPI_AWARENESS_CONTEXT) -> RecoveryDpiContext {
        let previous = unsafe { SetThreadDpiAwarenessContext(context) };
        assert!(!previous.0.is_null());
        RecoveryDpiContext(previous)
    }

    fn assert_dpi_context(context: DPI_AWARENESS_CONTEXT) {
        assert!(unsafe {
            AreDpiAwarenessContextsEqual(GetThreadDpiAwarenessContext(), context).as_bool()
        });
    }

    #[test]
    fn test_recovery_dpi_context_restores_caller_on_all_exits() {
        let _caller = set_test_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);
        {
            let _dpi = RecoveryDpiContext::enter().unwrap();
            assert_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
        }
        assert_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);

        let result = (|| -> Result<(), Win32Error> {
            let _dpi = RecoveryDpiContext::enter()?;
            assert_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            Err(Win32Error::WindowNotFound(0))
        })();
        assert!(result.is_err());
        assert_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);

        let result = std::panic::catch_unwind(|| {
            let _dpi = RecoveryDpiContext::enter().unwrap();
            assert_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            panic!("test recovery context unwinding");
        });
        assert!(result.is_err());
        assert_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);
    }

    #[test]
    fn test_is_benign_side_effect_error_only_for_nonzero_not_found() {
        assert!(is_benign_side_effect_error(&Win32Error::WindowNotFound(
            123
        )));
        assert!(!is_benign_side_effect_error(&Win32Error::WindowNotFound(0)));
        assert!(!is_benign_side_effect_error(
            &Win32Error::SetPositionFailed("hard failure".to_string())
        ));
    }

    #[test]
    fn test_restore_windows_moved_offscreen_with_work_area_ignores_benign_races() {
        let window_ids = [10, 20, 30];
        let work_area = Rect::new(0, 0, 1920, 1080);
        let mut seen: Vec<WindowId> = Vec::new();
        let (restored, failures) = restore_windows_moved_offscreen_with_work_area(
            &window_ids,
            &work_area,
            None,
            |window_id, _, _| {
                seen.push(window_id);
                match window_id {
                    10 => Ok(true),
                    20 => Err(Win32Error::WindowNotFound(20)),
                    30 => Ok(false),
                    _ => unreachable!(),
                }
            },
        );

        assert_eq!(seen, window_ids);
        assert_eq!(restored, 1);
        assert!(failures.is_empty());
    }

    #[test]
    fn test_restore_windows_moved_offscreen_with_work_area_reports_hard_failures() {
        let window_ids = [7, 8];
        let work_area = Rect::new(0, 0, 1920, 1080);
        let (restored, failures) = restore_windows_moved_offscreen_with_work_area(
            &window_ids,
            &work_area,
            None,
            |window_id, _, _| match window_id {
                7 => Ok(true),
                8 => Err(Win32Error::SetPositionFailed("boom".to_string())),
                _ => unreachable!(),
            },
        );

        assert_eq!(restored, 1);
        assert_eq!(failures.len(), 1);
        assert!(failures[0].contains("window 8"));
        assert!(failures[0].contains("boom"));
    }

    #[test]
    fn test_move_offscreen_sentinel_detection() {
        assert!(is_move_offscreen_sentinel_position(
            MOVE_OFFSCREEN_SENTINEL_COORD,
            MOVE_OFFSCREEN_SENTINEL_COORD
        ));
        assert!(is_move_offscreen_sentinel_position(
            MOVE_OFFSCREEN_SENTINEL_COORD - 1,
            MOVE_OFFSCREEN_SENTINEL_COORD - 500
        ));
        assert!(!is_move_offscreen_sentinel_position(
            MOVE_OFFSCREEN_SENTINEL_COORD + 1,
            MOVE_OFFSCREEN_SENTINEL_COORD
        ));
        assert!(!is_move_offscreen_sentinel_position(
            MOVE_OFFSCREEN_SENTINEL_COORD,
            MOVE_OFFSCREEN_SENTINEL_COORD + 1
        ));
    }

    #[test]
    fn test_move_offscreen_sentinel_does_not_match_minimized_coordinates() {
        // Windows commonly reports minimized windows around (-32000, -32000).
        assert!(!is_move_offscreen_sentinel_position(-32_000, -32_000));
    }

    #[test]
    fn test_move_offscreen_native_parking_is_recoverable() {
        let _serialize = crate::placement::lock_cloak_set_tests();
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, IsWindowVisible, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
            WS_POPUP,
        };

        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        unsafe {
            let _dpi = set_test_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            let window = OwnedWindow(
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!("LeopardWM hidden parking test"),
                    WS_POPUP,
                    100,
                    100,
                    640,
                    480,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap(),
            );
            let window_id = window.0 .0 as usize as WindowId;
            move_window_offscreen(window_id).unwrap();

            let mut parked = RECT::default();
            GetWindowRect(window.0, &mut parked).unwrap();
            assert!(
                is_move_offscreen_sentinel_position(parked.left, parked.top),
                "native parking ({}, {}) must be recognized for recovery",
                parked.left,
                parked.top
            );
            assert_eq!(
                (parked.right - parked.left, parked.bottom - parked.top),
                (640, 480)
            );
            assert!(!IsWindowVisible(window.0).as_bool());

            let work_area = Rect::new(100, 100, 1920, 1080);
            assert!(restore_window_if_offscreen_to_work_area(window_id, &work_area, None).unwrap());
            let mut restored = RECT::default();
            GetWindowRect(window.0, &mut restored).unwrap();
            assert_eq!(
                (restored.left, restored.top, restored.right, restored.bottom),
                (100, 100, 740, 580)
            );
            assert!(!IsWindowVisible(window.0).as_bool());
            assert!(
                !restore_window_if_offscreen_to_work_area(window_id, &work_area, None).unwrap()
            );

            let primary = get_primary_monitor().unwrap();
            let work = primary.work_area;
            let restore_functions: [fn(WindowId) -> Result<bool, Win32Error>; 2] =
                [restore_window_moved_offscreen, |id| {
                    restore_windows_moved_offscreen(&[id]).map(|count| count == 1)
                }];
            for restore in restore_functions {
                move_window_offscreen(window_id).unwrap();
                {
                    let _caller = set_test_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);
                    assert!(restore(window_id).unwrap());
                    assert_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);
                    assert!(!restore(window_id).unwrap());
                    assert_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);
                    assert!(restore(0).is_err());
                    assert_dpi_context(DPI_AWARENESS_CONTEXT_UNAWARE);
                }
                GetWindowRect(window.0, &mut restored).unwrap();
                assert_eq!(
                    (restored.left, restored.top, restored.right, restored.bottom),
                    (
                        work.x,
                        work.y,
                        work.x + 640.min(work.width.max(1)),
                        work.y + 480.min(work.height.max(1)),
                    )
                );
                assert!(!IsWindowVisible(window.0).as_bool());
                assert_dpi_context(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
            }
        }
    }

    #[test]
    fn parked_candidate_skips_changed_position_identity_and_null_handle() {
        assert!(
            crate::test_desktop::on_private_desktop(),
            "private desktop is required"
        );
        let _owner_sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };
        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }
        fn finish_move(id: WindowId, deadline: Instant) {
            while RECOVERY_MOVES.lock().unwrap().contains(&id) {
                assert!(Instant::now() < deadline, "recovery helper did not finish");
                unsafe {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&message);
                    }
                }
                std::thread::yield_now();
            }
        }
        let window = OwnedWindow(unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                None,
                WS_POPUP,
                100,
                100,
                160,
                120,
                None,
                None,
                None,
                None,
            )
            .unwrap()
        });
        let id = window.0 .0 as usize as WindowId;
        move_window_offscreen(id).unwrap();
        let identity = capture_window_identity(window.0).unwrap();
        let target = Rect::new(200, 200, 160, 120);
        let deadline = Instant::now() + Duration::from_secs(5);
        position_window(id, Rect::new(333, 333, 160, 120)).unwrap();
        restore_parked_candidate(id, identity, &target, deadline);
        finish_move(id, deadline);
        emergency_move_with_identity(id, RecoveryTarget::Parked(target), None, deadline, identity);
        finish_move(id, deadline);
        let mut rect = RECT::default();
        unsafe { GetWindowRect(window.0, &mut rect) }.unwrap();
        assert_eq!((rect.left, rect.top), (333, 333));

        move_window_offscreen(id).unwrap();
        let mismatched = WindowIdentity {
            thread_id: identity.thread_id.wrapping_add(1),
            ..identity
        };
        restore_parked_candidate(id, mismatched, &target, deadline);
        emergency_marked_move_with_identity(id, target, None, deadline, mismatched);
        finish_move(id, deadline);
        assert!(parked_rect(window.0).is_some());
        restore_parked_candidate(0, identity, &target, deadline);
        assert!(!RECOVERY_MOVES.lock().unwrap().contains(&0));
    }

    #[test]
    fn emergency_marked_move_rejects_changed_lifetime_and_moves_matching_identity() {
        assert!(
            crate::test_desktop::on_private_desktop(),
            "private desktop is required"
        );
        let _owner_sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use crate::window_identity::stamp_managed_lifetime_token;
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, DispatchMessageW, PeekMessageW, MSG, PM_REMOVE,
            WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                crate::placement::cancel_window_placement_moves(&[self.0 .0 as usize as WindowId]);
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let _dpi = RecoveryDpiContext::enter().unwrap();
        for changed_lifetime in [true, false] {
            let window = OwnedWindow(unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    None,
                    WS_POPUP,
                    100,
                    100,
                    640,
                    480,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            });
            let id = window.0 .0 as usize as WindowId;
            let token = stamp_managed_lifetime_token(id).unwrap();
            let identity = capture_window_identity(window.0).unwrap();
            let mut before = RECT::default();
            unsafe { GetWindowRect(window.0, &mut before) }.unwrap();
            let current = Rect::new(
                before.left,
                before.top,
                before.right - before.left,
                before.bottom - before.top,
            );
            let restored = Rect::new(200, 220, 320, 240);
            assert_ne!(current, restored);
            assert_eq!(crate::placement::owner_wait_target(id, &current), None);
            if changed_lifetime {
                assert_ne!(stamp_managed_lifetime_token(id).unwrap(), token);
            }
            let deadline = Instant::now() + Duration::from_secs(5);
            let caller = std::thread::spawn(move || {
                if changed_lifetime {
                    emergency_marked_move_with_identity(
                        id,
                        restored,
                        Some((current.x, current.y)),
                        deadline,
                        identity,
                    );
                } else {
                    let hwnd = window_id_to_hwnd(id).unwrap();
                    let identity = capture_window_identity(hwnd).unwrap();
                    emergency_marked_move_with_identity(
                        id,
                        restored,
                        Some((current.x, current.y)),
                        deadline,
                        identity,
                    );
                }
            });
            while !caller.is_finished() || RECOVERY_MOVES.lock().unwrap().contains(&id) {
                assert!(Instant::now() < deadline, "recovery helper did not finish");
                unsafe {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&message);
                    }
                }
                std::thread::yield_now();
            }
            caller.join().unwrap();
            let mut after = RECT::default();
            unsafe { GetWindowRect(window.0, &mut after) }.unwrap();
            let actual = Rect::new(
                after.left,
                after.top,
                after.right - after.left,
                after.bottom - after.top,
            );
            if changed_lifetime {
                assert_eq!(actual, current, "stale identity must not move the window");
                assert_eq!(crate::placement::owner_wait_target(id, &actual), None);
            } else {
                assert_eq!(actual, restored, "matching identity must move the window");
                assert_eq!(
                    crate::placement::owner_wait_target(id, &actual),
                    Some(restored)
                );
            }
        }
    }

    #[test]
    fn emergency_sentinel_pass_rejects_lifetime_changed_during_owner_probe() {
        assert!(
            crate::test_desktop::on_private_desktop(),
            "private desktop is required"
        );
        let _owner_sweep = crate::placement::tests::OWNER_SWEEP
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        use std::cell::Cell;
        use std::sync::OnceLock;
        use windows::core::w;
        use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, PeekMessageW,
            RegisterClassW, MSG, PM_REMOVE, SWP_NOMOVE, WINDOWPOS, WM_NULL, WM_WINDOWPOSCHANGING,
            WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
        };

        thread_local! {
            static REJECT_MOVE: Cell<bool> = const { Cell::new(false) };
            static RESTAMP: Cell<bool> = const { Cell::new(false) };
            static RESTAMPED: Cell<bool> = const { Cell::new(false) };
        }
        unsafe extern "system" fn proc(
            hwnd: HWND,
            message: u32,
            wparam: WPARAM,
            lparam: LPARAM,
        ) -> LRESULT {
            if message == WM_WINDOWPOSCHANGING && REJECT_MOVE.get() {
                let position = &mut *(lparam.0 as *mut WINDOWPOS);
                position.flags |= SWP_NOMOVE | SWP_NOSIZE;
            }
            if message == WM_NULL && RESTAMP.replace(false) {
                RESTAMPED.set(
                    crate::window_identity::stamp_managed_lifetime_token(hwnd.0 as usize as u64)
                        .is_ok(),
                );
            }
            DefWindowProcW(hwnd, message, wparam, lparam)
        }
        static CLASS: OnceLock<()> = OnceLock::new();
        CLASS.get_or_init(|| {
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc),
                lpszClassName: w!("LeopardWMSentinelLifetimeTest"),
                ..Default::default()
            };
            assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        });
        struct OwnedWindow(HWND);
        impl Drop for OwnedWindow {
            fn drop(&mut self) {
                let id = self.0 .0 as usize as WindowId;
                crate::placement::cancel_window_placement_moves(&[id]);
                crate::placement::clear_suspected_oversize(id);
                let _ = unsafe { DestroyWindow(self.0) };
            }
        }

        let _dpi = RecoveryDpiContext::enter().unwrap();
        for changed_lifetime in [false, true] {
            let window = OwnedWindow(unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("LeopardWMSentinelLifetimeTest"),
                    None,
                    WS_POPUP,
                    100,
                    100,
                    160,
                    120,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            });
            let id = window.0 .0 as usize as WindowId;
            move_window_offscreen(id).unwrap();
            assert!(parked_rect(window.0).is_some());
            let placement =
                WindowPlacement::new(id, Rect::new(300, 300, 160, 120), Visibility::Visible, 0, 0);
            for _ in 0..3 {
                REJECT_MOVE.set(true);
                let mut cache = crate::placement::PlacementCache::new();
                crate::placement::apply_animation_placements(
                    std::slice::from_ref(&placement),
                    &PlatformConfig::default(),
                    &mut cache,
                    &HashSet::new(),
                )
                .unwrap();
                REJECT_MOVE.set(false);
                while crate::placement::pending_async_position(id) {
                    std::thread::yield_now();
                }
                if crate::placement::is_marked_placement_owner(id) {
                    break;
                }
            }
            assert!(crate::placement::is_marked_placement_owner(id));
            assert!(parked_rect(window.0).is_some());
            crate::window_identity::stamp_managed_lifetime_token(id).unwrap();
            RESTAMPED.set(false);
            RESTAMP.set(changed_lifetime);
            let work_area = Rect::new(200, 220, 800, 600);
            let deadline = Instant::now() + Duration::from_secs(5);
            emergency_sentinel_pass(&[id], &work_area, None, deadline);
            while RECOVERY_MOVES.lock().unwrap().contains(&id) {
                assert!(Instant::now() < deadline, "recovery helper did not finish");
                unsafe {
                    let mut message = MSG::default();
                    while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(&message);
                    }
                }
                std::thread::yield_now();
            }
            if changed_lifetime {
                assert!(RESTAMPED.get(), "owner probe must change the lifetime");
                assert!(
                    parked_rect(window.0).is_some(),
                    "a changed lifetime must remain parked"
                );
            } else {
                assert!(
                    parked_rect(window.0).is_none(),
                    "the same window must be restored"
                );
            }
        }
    }

    #[test]
    fn test_move_offscreen_restore_rect_clamps_size() {
        let offscreen = Rect::new(
            MOVE_OFFSCREEN_SENTINEL_COORD,
            MOVE_OFFSCREEN_SENTINEL_COORD,
            5000,
            0,
        );
        let work_area = Rect::new(100, 200, 1920, 1080);
        let restored = compute_restore_rect_from_offscreen(&offscreen, &work_area);

        assert_eq!(restored.x, 100);
        assert_eq!(restored.y, 200);
        assert_eq!(restored.width, 1920);
        assert_eq!(restored.height, 1);
        assert!(is_move_offscreen_sentinel_rect(&offscreen));
        assert!(!is_move_offscreen_sentinel_rect(&restored));
    }

    #[test]
    fn test_restore_windows_moved_offscreen_empty_list() {
        let result = restore_windows_moved_offscreen(&[]);
        assert_eq!(result.unwrap(), 0);
    }
}
