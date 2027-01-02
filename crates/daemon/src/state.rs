use crate::config::{self, Config};
use crate::physical_placement::PhysicalPresentation;
use leopardwm_core_layout::{Rect, Visibility, Workspace};
use leopardwm_ipc::NativeSwipeStatus;
use leopardwm_platform_win32::{MonitorId, MonitorInfo, PlatformConfig};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::Arc;
use std::time::Duration;
use tracing::info;

#[derive(Debug, Clone, Copy)]
pub(crate) struct LeftInsertFocusRevealGuard {
    pub(crate) admitted_at: std::time::Instant,
    pub(crate) admitted_at_event_ms: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingUnresponsiveFocus {
    pub(crate) window_id: u64,
    pub(crate) token: Option<u64>,
    pub(crate) scratchpad_summon: bool,
    pub(crate) observed_foreground: Option<u64>,
    pub(crate) probe_hwnd: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragPreviewMode {
    None,
    Body,
    SafeBand,
}

#[derive(Clone)]
pub(crate) struct DragState {
    pub(crate) hwnd: u64,
    pub(crate) is_tiled: bool,
    pub(crate) drop_toggled: bool,
    pub(crate) start_visible_rect: Option<Rect>,
    pub(crate) source_monitor: MonitorId,
    pub(crate) source_workspace_idx: usize,
    /// Original row index at drag start.
    pub(crate) source_row: usize,
    /// Original slot within the source column at drag start.
    pub(crate) source_window_slot: usize,
    /// Current row index (initialized to source, changes as cursor crosses rows).
    pub(crate) current_row_index: usize,
    /// Current column index (initialized to source, changes as we live-reorder during drag).
    pub(crate) current_column_index: usize,
    pub(crate) last_drop_target: Option<DropTarget>,
    pub(crate) last_hint_update: Option<std::time::Instant>,
    pub(crate) preview_reorders: Option<bool>,
    /// Whether the tiled window was detached from its source during drag.
    pub(crate) removed_from_source: bool,
    pub(crate) preview_mode: DragPreviewMode,
    /// Other windows sharing the target column at the last computed drop
    /// preview. Lets drop resolve the surviving target column by membership
    /// (robust to a peer Hidden/Destroyed shifting or removing columns)
    /// instead of trusting `last_drop_target`'s cached numeric index —
    /// mirrors `ScratchpadState.origin_sibling`.
    pub(crate) target_column_peers: Vec<u64>,
    /// Other windows sharing the source column at the moment the dragged
    /// window was removed from it. Lets a Shift restore find the surviving
    /// source column by membership instead of trusting `current_column_index`
    /// verbatim — mirrors `MoveOrigin.sibling`.
    pub(crate) source_column_peers: Vec<u64>,
    pub(crate) source_column_snapshot: Option<leopardwm_core_layout::Column>,
    pub(crate) source_fallback_tab: Option<u64>,
    pub(crate) source_maximized_column: Option<(leopardwm_core_layout::MaximizedColumnState, i32)>,
    pub(crate) source_single_column_manual: bool,
    /// Left neighbor of a detached single-window source column.
    pub(crate) source_left_neighbor: Option<u64>,
    /// Column width of the dragged window at drag start, used to preserve
    /// column width when moving across rows or creating new columns.
    pub(crate) source_column_width: Option<i32>,
    pub(crate) source_manual_width: bool,
    pub(crate) reorder_highlight_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DropTarget {
    pub(crate) monitor: MonitorId,
    pub(crate) target_row: usize,
    pub(crate) insert_index: usize,
    /// For window-merge mode: insertion position within the target column.
    pub(crate) window_slot: Option<usize>,
}

/// The single designated scratchpad window and whether it is currently
/// summoned. When hidden, the window is removed from all workspaces and
/// cloaked; when shown, it lives as a floating window on whichever
/// workspace was active at summon time. Session-scoped (HWND-keyed, not
/// persisted across daemon restart).
#[derive(Debug, Clone, Copy)]
pub(crate) struct ScratchpadState {
    pub(crate) window_id: u64,
    pub(crate) shown: bool,
    pub(crate) saved_rect: Option<Rect>,
    pub(crate) frame_insets: Option<(i32, i32, i32, i32)>,
    /// Row index the window occupied before being stashed.
    pub(crate) origin_row: usize,
    /// Column index the window occupied before being stashed. Used as the
    /// fallback insert position when the original column no longer exists.
    pub(crate) origin_column: usize,
    /// A window that shared the original column, if any. On release the window
    /// rejoins this sibling's current column (robust to index shifts from
    /// columns added/removed while stashed); `None` means it was alone in its
    /// column, so it returns as its own column at `origin_column`.
    pub(crate) origin_sibling: Option<u64>,
}

/// Where a tiled window sat before it was moved off a workspace, so that
/// moving it back lands it on its original column instead of right of focus.
/// Mirrors the scratchpad's `origin_column`/`origin_sibling` restore.
#[derive(Debug, Clone, Copy)]
pub(crate) struct MoveOrigin {
    pub(crate) monitor: MonitorId,
    pub(crate) ws_idx: usize,
    /// Row index occupied before the move.
    pub(crate) row: usize,
    /// Column index occupied before the move; the clamped fallback position.
    pub(crate) column: usize,
    /// A window that shared the original column, if any. On return the window
    /// rejoins this sibling's current column (robust to index shifts); `None`
    /// means it was alone, so it returns as its own column at `column`.
    pub(crate) sibling: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) enum DragHintAction {
    ShowGhost { rect: Rect },
    Hide,
}

pub(crate) const FALLBACK_VIEWPORT_WIDTH: i32 = 1920;
pub(crate) const FALLBACK_VIEWPORT_HEIGHT: i32 = 1080;
pub(crate) const FALLBACK_WORK_AREA_HEIGHT: i32 = 1040;
pub(crate) const MIN_SET_WIDTH_FRACTION: f64 = 0.1;
pub(crate) const MAX_SET_WIDTH_FRACTION: f64 = 1.0;
/// Sentinel window ID used as a placeholder during drag to reserve space in the
/// target column without moving the real window.
pub(crate) const DRAG_PLACEHOLDER_HWND: u64 = leopardwm_core_layout::PREVIEW_WINDOW_ID;

/// Allow transient all-core CPU pressure without pausing tiling; 5s also matches
/// Windows' approximate hung-app timeout.
pub(crate) const APPLY_LAYOUT_TIMEOUT: Duration = Duration::from_millis(5000);
pub(crate) const DISPLAY_CHANGE_APPLY_RETRY_DELAY: Duration = Duration::from_secs(3);
/// Suppress MovedOrResized events after placements are applied, so the
/// target window's own WM_SIZE-driven EVENT_OBJECT_LOCATIONCHANGE (which is
/// our own feedback) is not re-interpreted as a user-initiated move.
///
/// Kept at 250ms so drag-hint and resize-preview updates stay snappy — they
/// route through the same MovedOrResized handler and a larger suppression
/// window would delay the ghost/highlight feedback on drag start by that
/// much. The real defense against false-positive snap-back cascades under
/// CPU pressure is the position-based filter in `WindowEvent::MovedOrResized`
/// (it compares actual-vs-expected rect and short-circuits when they match
/// within a small epsilon), which operates independently of this suppression.
pub(crate) const MOVED_OR_RESIZED_SUPPRESSION_WINDOW: Duration = Duration::from_millis(250);
pub(crate) const PERIODIC_CHECK_INTERVAL: Duration = Duration::from_millis(500);
/// Two suppression windows plus one tick cover placement feedback and replay scheduling.
pub(crate) const WINDOW_MOVE_RECHECK_FIGHT_WINDOW: Duration = MOVED_OR_RESIZED_SUPPRESSION_WINDOW
    .saturating_add(MOVED_OR_RESIZED_SUPPRESSION_WINDOW)
    .saturating_add(PERIODIC_CHECK_INTERVAL);
/// Corrections a window that ignores its app's minimum gets for growing past one
/// target, and how long it must go without reporting oversized to get more.
pub(crate) const OVERSIZE_CORRECTION_LIMIT: u8 = 3;
pub(crate) const OVERSIZE_CORRECTION_RESET: Duration = Duration::from_secs(10);
/// Max age for a `crossfade_sources` re-registration barrier entry. A
/// crossfade runs ~130ms (8 frames); 2s is a generous bound. An entry
/// older than this means its `CrossfadeComplete` never arrived (worker
/// died/stuck), so the barrier is swept to avoid stranding those wids.
pub(crate) const CROSSFADE_BARRIER_MAX_AGE: Duration = Duration::from_secs(2);
/// Windows managed for less than this duration before hiding are considered
/// transient (e.g., Electron notification popups) and suppressed on re-creation.
/// Windows managed longer (e.g., close-to-tray apps) are allowed to re-tile.
pub(crate) const TRANSIENT_WINDOW_THRESHOLD: Duration = Duration::from_secs(30);
/// Window after automatic admission during which a title change may apply a
/// late `match_title` rule action.
pub(crate) const LATE_TITLE_RULE_WINDOW: Duration = Duration::from_secs(5);
/// How long transient window HWNDs stay in the suppression list before expiring.
pub(crate) const RECENTLY_HIDDEN_TTL: Duration = Duration::from_secs(300);
// Startup cloaks are brief; older records can be revealed by a desktop switch.
pub(crate) const SHELL_CLOAK_RETRY_TTL: Duration = Duration::from_secs(10);
/// Keep restore placement exemptions brief to avoid affecting unrelated follows.
pub(crate) const RECENTLY_RESTORED_MANAGED_WINDOW_TTL: Duration = Duration::from_millis(1500);

/// A short-lived Hidden of a managed window.
///
/// `managed_token` is the live property, or the departing recorded token when
/// that read cannot supply one. `None` means this session never recorded a
/// token. A real Destroyed does not create an entry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct RecentlyHiddenEntry {
    pub(crate) hidden_at: std::time::Instant,
    pub(crate) managed_token: Option<u64>,
}

/// Column width remembered at Hidden, with the same token as
/// [`RecentlyHiddenEntry`].
///
/// `None` means this session never recorded a token.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HiddenColumnWidth {
    pub(crate) manual_width: bool,
    pub(crate) hidden_at: std::time::Instant,
    pub(crate) width: i32,
    pub(crate) managed_token: Option<u64>,
}
/// After "Edit Config" is clicked, how long to watch for the editor window (a
/// single-instance editor like VS Code may raise an existing window on another
/// workspace) so it can be pulled to the active workspace. Generous because a
/// cold editor start can take several seconds to raise its window.
pub(crate) const EDIT_CONFIG_PULL_TTL: Duration = Duration::from_secs(10);

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) enum TestApplyPlacementsBehavior {
    SleepAndSucceed(Duration),
    SleepAndFail(Duration),
    SucceedWithMaximizedSkip(u64),
    SucceedWithSizeViolations(
        Vec<leopardwm_platform_win32::WidthViolation>,
        Vec<leopardwm_platform_win32::HeightViolation>,
    ),
    Scripted(Vec<TestApplyPlacementsStep>),
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) struct TestApplyPlacementsStep {
    pub(crate) delay: Duration,
    pub(crate) outcome: TestApplyPlacementsOutcome,
}

#[cfg(test)]
#[derive(Debug, Clone)]
pub(crate) enum TestApplyPlacementsOutcome {
    Succeed {
        landings: Vec<leopardwm_platform_win32::PlacementLanding>,
    },
    SucceedWithFeedback {
        width_violations: Vec<leopardwm_platform_win32::WidthViolation>,
        height_violations: Vec<leopardwm_platform_win32::HeightViolation>,
        landings: Vec<leopardwm_platform_win32::PlacementLanding>,
    },
    Fail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayoutApplyTimeoutCandidate {
    pub(crate) hwnd: u64,
    pub(crate) class_name: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) executable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LayoutApplyTimeoutReport {
    pub(crate) timeout: Duration,
    pub(crate) candidates: Vec<LayoutApplyTimeoutCandidate>,
}

#[derive(Debug)]
pub(crate) struct DisplayChangeApplyRetry {
    pub(crate) generation: u64,
    pub(crate) timeout: Duration,
    pub(crate) candidate_window_ids: Vec<u64>,
}

pub(crate) fn derive_native_swipe_status(
    raw_input: bool,
    gestures_enabled: bool,
    registration_error: Option<&str>,
    raw_input_error: Option<&str>,
) -> NativeSwipeStatus {
    if !raw_input {
        NativeSwipeStatus::Off
    } else if !gestures_enabled {
        NativeSwipeStatus::Inactive {
            reason: "gesture detection is disabled (gestures.enabled = false)".to_string(),
        }
    } else if let Some(error) = registration_error {
        NativeSwipeStatus::Inactive {
            reason: error.to_string(),
        }
    } else if let Some(error) = raw_input_error {
        NativeSwipeStatus::Inactive {
            reason: format!("{error}; wheel-based swipes remain active"),
        }
    } else {
        NativeSwipeStatus::Active
    }
}

#[derive(Debug, Clone)]
pub(crate) struct LateTitleRuleWindow {
    pub(crate) title: String,
    pub(crate) action: config::WindowAction,
    pub(crate) opening_rect: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ElevationBlockedRecord {
    pub title: String,
    pub reason: leopardwm_platform_win32::ManageBlock,
}

pub(crate) struct WindowMoveRecheckAttempt {
    pub(crate) target: (Rect, Visibility),
    pub(crate) issued_at: std::time::Instant,
    pub(crate) gave_up: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct OversizeCorrections {
    pub(crate) target: Rect,
    pub(crate) issued: u8,
    /// Last oversize report for `target`, refused ones included.
    pub(crate) last_seen: std::time::Instant,
    pub(crate) gave_up: bool,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorWarpTarget {
    Point(i32, i32),
    Window { hwnd: u64, bounds: Option<Rect> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ApplicationFullscreenState {
    pub(crate) monitor_id: MonitorId,
    pub(crate) rect: Rect,
}

/// Request for the main loop to spawn a resize preview animation thread.
pub(crate) struct ResizeAnimationRequest {
    pub(crate) start_rect: Rect,
    pub(crate) target_rect: Rect,
}

pub(crate) const RESIZE_PREVIEW_DURATION_MS: u64 = 100;

pub(crate) fn lerp_i32(a: i32, b: i32, t: f64) -> i32 {
    (a as f64 + (b as f64 - a as f64) * t).round() as i32
}

pub(crate) struct ExitProjectionProvenance {
    pub(crate) owner: MonitorId,
    pub(crate) eligible: bool,
}

pub(crate) struct LayoutTransition {
    pub(crate) start_rects: HashMap<u64, Rect>,
    /// Exit-window targets are offscreen; starting rects live in `start_rects`.
    /// They remain in animation frames until completion parks them.
    pub(crate) exit_rects: HashMap<u64, Rect>,
    /// Pre-mutation owner and projection eligibility for synthetic exit placements.
    pub(crate) exit_provenance: HashMap<u64, ExitProjectionProvenance>,
    pub(crate) elapsed_ms: u64,
    pub(crate) duration_ms: u64,
    pub(crate) easing: leopardwm_core_layout::Easing,
    /// Window IDs being driven via a DWM thumbnail "ghost" rather than
    /// per-frame `SetWindowPos` on the live HWND. Pure data — the owning
    /// `ThumbnailHandle`s live in `AppState.ghost_handles`, which decouples
    /// their lifetime from the transition's so they can survive into a
    /// post-landing crossfade. `partition_for_animation` uses this set to
    /// split frame placements into live + ghost streams.
    pub(crate) ghosted_wids: HashSet<u64>,
    /// One-shot: skip the post-animation `sync_foreground_window` when this
    /// transition lands. Bound here so a departing window that already
    /// declined recovery cannot steal a valid replacement at landing, and so
    /// a later unrelated transition cannot inherit the skip.
    pub(crate) suppress_landing_focus_resync: bool,
    /// Explicit workspace-switch commands hide the focus border until the
    /// slide completes. Focus-follow switches leave this false so adoption
    /// can show the replacement immediately and later frames can track it.
    pub(crate) defer_focus_border: bool,
    /// Start rect for the live column-reorder highlight when switching from a
    /// merge preview, so a stacked source column does not stretch the union
    /// across source and target columns on the first frame.
    pub(crate) reorder_highlight_start: Option<Rect>,
}

/// Owns a registered DWM thumbnail handle for a single window across a
/// ghost-animated layout transition. Dropping the entry unregisters the
/// thumbnail via the platform-layer `unregister_raw` helper, so removal
/// from `AppState.ghost_handles` (or `AppState::drop`-like cleanup) is
/// always leak-free.
///
/// At landing, the handle is transferred to the animation worker via
/// `take_isize` for the crossfade phase. After that point the entry is
/// gone from `ghost_handles` and worker-owned `CrossfadeEntry` values
/// own the registration until fade-complete.
pub(crate) struct GhostEntry {
    /// Raw `HTHUMBNAIL` value. `0` after `take_isize` consumes it, so
    /// Drop becomes a no-op.
    handle_isize: isize,
    /// Class name captured at registration. Used as an HWND-recycling
    /// guard at landing — if `GetClassNameW(hwnd)` no longer matches,
    /// the source has died and we drop the entry without uncloaking
    /// (we don't know what HWND we'd be uncloaking).
    pub(crate) class_at_register: String,
    /// Final on-screen rect (host-client coordinates) where the
    /// thumbnail will rest during the post-landing crossfade.
    #[allow(dead_code)] // Consumed in the crossfade phase.
    pub(crate) final_dest_client_rect: Rect,
}

impl Drop for GhostEntry {
    fn drop(&mut self) {
        if self.handle_isize != 0 {
            leopardwm_platform_win32::thumbnail::unregister_raw(self.handle_isize);
        }
    }
}

impl GhostEntry {
    pub(crate) fn new(
        handle_isize: isize,
        class_at_register: String,
        final_dest_client_rect: Rect,
    ) -> Self {
        Self {
            handle_isize,
            class_at_register,
            final_dest_client_rect,
        }
    }

    /// Raw handle for cross-thread updates from the animation worker.
    /// Read-only access — does not transfer ownership.
    pub(crate) fn handle(&self) -> isize {
        self.handle_isize
    }

    /// Consume this entry without firing Drop, returning the raw handle.
    /// Caller takes responsibility for eventual unregistration. Used at
    /// landing to transfer ownership into `WorkerCommand::Crossfade`
    /// entries owned by the worker thread.
    #[allow(dead_code)] // Consumed in the crossfade phase.
    pub(crate) fn take_isize(mut self) -> isize {
        let raw = self.handle_isize;
        self.handle_isize = 0;
        std::mem::forget(self);
        raw
    }
}

/// Marker for an in-flight crossfade. Held by `AppState.active_crossfade`
/// between the start of the worker's `Crossfade` command and the matching
/// `DaemonEvent::CrossfadeComplete { epoch }`. Stale completions (from
/// fades aborted by a newer transition) are ignored by checking the
/// epoch.
#[allow(dead_code)] // Read in the CrossfadeComplete handler.
pub(crate) struct CrossfadeState {
    pub(crate) epoch: u64,
}

impl LayoutTransition {
    pub(crate) fn progress(&self) -> f64 {
        if self.duration_ms == 0 {
            return 1.0;
        }
        (self.elapsed_ms as f64 / self.duration_ms as f64).clamp(0.0, 1.0)
    }

    pub(crate) fn is_complete(&self) -> bool {
        self.elapsed_ms >= self.duration_ms
    }

    pub(crate) fn eased_progress(&self) -> f64 {
        self.easing.apply(self.progress())
    }

    pub(crate) fn tick(&mut self, delta_ms: u64) -> bool {
        self.elapsed_ms = self.elapsed_ms.saturating_add(delta_ms);
        !self.is_complete()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StashedMonitorLayout {
    #[serde(default)]
    pub(crate) device_name: Option<String>,
    #[serde(default)]
    pub(crate) monitor_path: Option<String>,
    pub(crate) workspaces: Vec<Workspace>,
    pub(crate) active_workspace: usize,
    pub(crate) source_viewport_width: i32,
}

pub(crate) struct AppState {
    pub(crate) workspaces: HashMap<MonitorId, Vec<Workspace>>,
    /// Active workspace index (0-based) per monitor.
    pub(crate) active_workspace: HashMap<MonitorId, usize>,
    pub(crate) previous_workspace: HashMap<MonitorId, usize>,
    /// Last-focused floating window per workspace. Tiled focus is already
    /// restored by the workspace's column state on switch, but floating
    /// focus is not, so we remember it here and re-focus it on return.
    pub(crate) floating_focus: HashMap<(MonitorId, usize), u64>,
    pub(crate) monitors: HashMap<MonitorId, MonitorInfo>,
    pub(crate) focused_monitor: MonitorId,
    pub(crate) platform_config: PlatformConfig,
    pub(crate) config: Config,
    pub(crate) compiled_rules: Vec<config::CompiledWindowRule>,
    pub(crate) scratchpad: Option<ScratchpadState>,
    /// Hidden scratchpad window whose off-screen park was deferred and has not
    /// yet been confirmed at the sentinel position.
    pub(crate) pending_hidden_scratchpad_park: Option<u64>,
    /// Inactive-workspace windows whose off-screen park was deferred to the
    /// placement mover and has not yet been confirmed at the sentinel position.
    pub(crate) pending_inactive_workspace_parks: HashSet<u64>,
    /// Windows pinned visible on every workspace. A sticky window is kept
    /// floating and re-homed to the active workspace on each switch.
    /// Session-scoped (HWND-keyed, not persisted across restart).
    pub(crate) sticky_windows: HashSet<u64>,
    /// One-shot: sticky window to re-focus at the workspace-switch
    /// animation landing pass. Spurious foreground events from the
    /// destination's windows mid-slide can clobber `previous_focused_hwnd`,
    /// so the landing re-sync must re-assert the pinned window's focus.
    pub(crate) pending_sticky_refocus: Option<u64>,
    /// One-shot hoisted from a completed layout transition whose landing
    /// should not re-sync OS foreground. Survives `layout_transition`
    /// clearing so the extra post-complete frame can still consume it.
    /// Cleared on consume, abort, or a newer transition start.
    pub(crate) pending_suppress_landing_focus_resync: bool,
    pub(crate) previous_focused_hwnd: Option<u64>,
    pub(crate) focus_follows_mouse_generation: u64,
    /// Suppresses delayed focus notifications for the exact window left by a
    /// successful workspace switch whose destination has no visible focus.
    pub(crate) pending_workspace_switch_focus: Option<PendingWorkspaceSwitchFocus>,
    /// Single deferred focus target skipped while its owner did not answer.
    pub(crate) pending_unresponsive_focus: Option<PendingUnresponsiveFocus>,
    /// Suppresses an attributable replacement activation after the focused
    /// monitor's selected workspace becomes genuinely empty. Distinct from
    /// `pending_workspace_switch_focus`.
    pub(crate) pending_last_window_departure: Option<PendingLastWindowDeparture>,
    pub(crate) recently_restored_managed_windows: HashMap<u64, std::time::Instant>,
    /// `(monitor, hwnd)` of the most-recently-broadcast
    /// `FocusedWindowChanged` event. Independent from
    /// `previous_focused_hwnd`: command-driven focus paths
    /// (sync_foreground_window) proactively update `previous_focused_hwnd`
    /// to the intended target before Windows fires EVENT_SYSTEM_FOREGROUND,
    /// which would mask the OS-side broadcast dedup. Tracking monitor too
    /// keeps cross-monitor moves of the same HWND from being suppressed —
    /// the IPC event carries `monitor`, and a subscriber that only sees
    /// `hwnd`-keyed dedup would think the window stayed on its old monitor.
    pub(crate) last_broadcast_focused: Option<(i64, Option<u64>)>,
    /// Timestamp of the last Focused event that changed `previous_focused_hwnd`.
    /// Used to debounce rapid same-column focus switches (e.g., from scroll events).
    pub(crate) last_focus_change_at: Option<std::time::Instant>,
    /// Last time stale-window pruning ran (throttled to 1/sec).
    pub(crate) last_prune_at: Option<std::time::Instant>,
    pub(crate) border_frame: Option<leopardwm_platform_win32::border::BorderFrame>,
    pub(crate) focus_placeholder:
        Option<leopardwm_platform_win32::focus_placeholder::FocusPlaceholder>,
    /// Only an Overview reveal borrows the placeholder until animation landing.
    pub(crate) overview_focus_pending: bool,
    #[cfg(test)]
    pub(crate) border_hide_count: AtomicUsize,
    #[cfg(test)]
    pub(crate) border_show_count: AtomicUsize,
    #[cfg(test)]
    pub(crate) last_border_show_hwnd: AtomicU64,
    #[cfg(test)]
    pub(crate) last_border_decision: std::sync::Mutex<Option<crate::ui_sync::BorderDecision>>,
    #[cfg(test)]
    pub(crate) injected_high_contrast: Option<bool>,
    #[cfg(test)]
    pub(crate) resize_complete_count: AtomicUsize,
    #[cfg(test)]
    pub(crate) tab_strip_hide_count: AtomicUsize,
    #[cfg(test)]
    pub(crate) tab_strip_update_count: AtomicUsize,
    pub(crate) tab_icon_cache: std::collections::HashMap<u64, Option<isize>>,
    /// Transient icon observations scoped to a single synchronous refresh turn
    /// (`with_icon_refresh_scope`). Never persists across turns so separate
    /// refreshes always observe live icon changes.
    pub(crate) refresh_icon_observations: Option<std::collections::HashMap<u64, Option<isize>>>,
    /// Tab strip overlays — one per tabbed column across all visible
    /// workspaces. Keyed by `(monitor, workspace_idx, row_idx, column_idx)`.
    /// `helpers.rs::update_tab_strip` reconciles this map against the
    /// current set of tabbed columns on every relayout / focus change:
    /// new tabbed columns get a fresh overlay, columns that became
    /// non-tabbed (or disappeared) have their overlay dropped.
    pub(crate) tab_strip_overlays: std::collections::HashMap<
        (isize, usize, usize, usize),
        leopardwm_platform_win32::tab_strip::TabStripOverlay,
    >,
    /// Shared action sender for lazily created tab strips, installed by
    /// `install_tab_strip` during startup.
    pub(crate) tab_strip_action_tx:
        Option<std::sync::mpsc::Sender<leopardwm_platform_win32::tab_strip::TabActionEvent>>,
    pub(crate) overview_open: bool,
    /// The open strip overview; `None` as soon as it starts to close. The grid
    /// only uses `overview_open`.
    pub(crate) open_strip: Option<crate::overview_strip::OpenStrip>,
    /// Monitor the strip overlay covers, until it has finished closing.
    pub(crate) covered_monitor: Option<MonitorId>,
    /// Whether the active `drag_state` began as a `#233` modifier drag.
    /// Meaningful only while `drag_state` is `Some`.
    pub(crate) active_drag_is_modifier: bool,
    /// The set last handed to the platform's topmost writer, so an unchanged
    /// set costs no call. `None` until the first request and after a full demotion.
    pub(crate) topmost_memo: Option<Vec<leopardwm_platform_win32::floating_topmost::FloatTarget>>,
    /// Whether the periodic check must keep verifying floating topmost.
    pub(crate) topmost_recheck: bool,
    /// Latest look at the foreground window, reused until the foreground
    /// changes, the window moves or the periodic check fires.
    pub(crate) topmost_foreground: Option<crate::floating_topmost::ForegroundObservation>,
    /// Fullscreen windows with no recorded session (ignored or unmanaged apps)
    /// and the monitor each covers, so a click elsewhere keeps their suppression.
    pub(crate) topmost_unrecorded_fullscreen: HashMap<u64, MonitorId>,
    #[cfg(test)]
    pub(crate) injected_topmost_foreground: Option<crate::floating_topmost::ForegroundProbe>,
    #[cfg(test)]
    pub(crate) injected_topmost_hidden_windows: HashSet<u64>,
    #[cfg(test)]
    pub(crate) injected_topmost_probes: HashMap<u64, crate::floating_topmost::ForegroundProbe>,
    /// Overview overlay. NOT constructed in `new` — lazily created on the
    /// first `show_overview` so tests (and headless runs) never spawn the
    /// interactive top-level window.
    pub(crate) overview_overlay: Option<crate::overview_strip::Overlay>,
    /// Sender cloned into the overlay at lazy-init. Installed once during
    /// daemon startup (parallel to `tab_strip_action_tx`).
    pub(crate) overview_event_tx:
        Option<std::sync::mpsc::Sender<leopardwm_platform_win32::overview::OverviewEvent>>,
    /// Per-window `get_window_icon` results (raw shared HICONs as
    /// `isize`) reused across overview model rebuilds: a miss costs up
    /// to two 50ms `SendMessageTimeoutW` probes against a hung app, on
    /// the state lock. HICONs are app-owned shared handles — never
    /// destroyed here. Evicted on real window destroy.
    pub(crate) overview_icon_cache: HashMap<u64, Option<isize>>,
    pub(crate) paused: bool,
    pub(crate) applying_layout: bool,
    /// Guard flag: prevents recursive re-apply after a size-violation
    /// propagation. The first apply_layout call may detect fresh min-width
    /// /min-height constraints and widen columns or shift distribution; we
    /// trigger a single immediate re-apply so the current frame reflects the
    /// correction. This flag ensures the recursive call cannot itself trigger
    /// another recursive call.
    pub(crate) reapplying_after_violation: bool,
    /// Suppress MovedOrResized snap-backs while a display change is being debounced.
    /// Set on WM_DISPLAYCHANGE, cleared after the debounced handler runs.
    pub(crate) display_change_pending: bool,
    pub(crate) display_change_apply_in_progress: bool,
    pub(crate) display_change_apply_retry: Option<DisplayChangeApplyRetry>,
    pub(crate) display_change_apply_retry_generation: u64,
    pub(crate) display_change_apply_retry_used: bool,
    /// Whether the pending debounced change needs the full topology/DPI
    /// reconcile (clearing stale min-size constraints, resizing the thumbnail
    /// host) vs a lightweight work-area-only refit. A real display change sets
    /// this; a taskbar work-area toggle leaves it false so it doesn't recompute
    /// column widths and shift partially-visible windows. Reset after the
    /// settle handler runs.
    pub(crate) display_change_needs_full: bool,
    /// True while the session's display is powered off (`GUID_SESSION_DISPLAY_STATUS == 0`).
    /// Display-change reconciliation is deferred until the display powers back on so
    /// transient DisplayPort/HDMI disconnects during standby do not migrate or reset layouts.
    pub(crate) display_powered_off: bool,
    /// True while the interactive Windows session is locked (`WTS_SESSION_LOCK`).
    /// Display-change reconciliation is deferred until unlock.
    pub(crate) session_locked: bool,
    /// Set when a display or work-area change arrived (or was pending) while
    /// `display_reconcile_deferred()` was true.
    pub(crate) display_change_deferred: bool,
    /// True after waking/unlocking while the 500 ms post-wake `DisplayChangeSettled`
    /// reconciliation has been scheduled but has not yet settled. Keeps direct
    /// layout placement and animations blocked until monitors are reconciled.
    pub(crate) display_wake_reconcile_pending: bool,
    /// Monotonic generation for `DaemonEvent::DisplayChangeSettled`. Bumped on
    /// every reschedule and on deferral entry so stale queued settle events
    /// cannot bypass a later debounce window.
    pub(crate) display_change_settle_generation: u64,
    pub(crate) drag_state: Option<DragState>,
    /// HWND being actively resized via border drag (not title bar move).
    /// Set on MoveSizeStart when cursor is on resize border, cleared on MoveSizeEnd.
    /// While set, layout snap-back is suppressed to prevent jitter.
    pub(crate) resize_hwnd: Option<u64>,
    pub(crate) last_resize_hint_update: Option<std::time::Instant>,
    pub(crate) resize_preview_target: Option<Rect>,
    pub(crate) resize_preview_display_rect: Option<Rect>,
    /// Pending animation request (consumed by main loop to spawn DwmFlush thread).
    pub(crate) pending_resize_animation: Option<ResizeAnimationRequest>,
    /// Cancel flag for running resize preview animation thread.
    pub(crate) resize_preview_cancel: Arc<AtomicBool>,
    /// Whether a resize preview animation thread is currently running.
    pub(crate) resize_animation_active: Arc<AtomicBool>,
    /// Pending overlay action from drag event handler (consumed by main loop).
    pub(crate) pending_drag_hint: Option<DragHintAction>,
    pub(crate) moved_or_resized_suppression: HashMap<u64, std::time::Instant>,
    pub(crate) deferred_moved_or_resized: HashSet<u64>,
    pub(crate) deferred_physical_landings: HashSet<u64>,
    pub(crate) skip_orderly_quit_recovery: bool,
    pub(crate) size_ignored_windows: HashSet<u64>,
    pub(crate) shell_cloaked_at_admission: HashMap<u64, std::time::Instant>,
    pub(crate) window_move_recheck_attempts: HashMap<u64, WindowMoveRecheckAttempt>,
    /// Tiled windows sized below their app's minimum by an `ignore_min_size`
    /// rule, each with its snap-back budget for growing past its current slot.
    pub(crate) ignored_min_size_windows: HashMap<u64, Option<OversizeCorrections>>,
    /// Last-placed layout rect per managed window (in layout coordinates, the
    /// rect the layout engine asked for — not the OS-level window rect with
    /// invisible borders). Updated on every successful apply_layout. Used by
    /// the MovedOrResized handler to short-circuit false-positive snap-backs
    /// when Windows fires EVENT_OBJECT_LOCATIONCHANGE for reasons that aren't
    /// actual position changes (Z-order, DWM composition, focus shuffle, DPI,
    /// etc.). If the window's current visible bounds match the last-placed
    /// rect within a few pixels, the layout is already correct and we skip
    /// the expensive full-retile snap-back.
    pub(crate) last_placed_layout_rects: HashMap<u64, leopardwm_core_layout::Rect>,
    pub(crate) last_physical_presentations: HashMap<u64, PhysicalPresentation>,
    pub(crate) pending_physical_presentations: HashMap<u64, PhysicalPresentation>,
    pub(crate) inflight_origins: HashMap<u64, HashMap<u64, PhysicalPresentation>>,
    pub(crate) physical_request_seq: u64,
    pub(crate) physical_dispatch_request_id: Arc<AtomicU64>,
    pub(crate) physical_invalidation_id: Arc<AtomicU64>,
    pub(crate) inflight_request_id: Option<u64>,
    /// The one physical request that can still produce an asynchronous animation completion.
    pub(crate) animation_inflight_request_id: Option<u64>,
    pub(crate) animation_pace_counter: u64,
    pub(crate) pending_animation_pace: Option<u64>,
    pub(crate) pending_physical_request_id: u64,
    pub(crate) pending_physical_invalidation_id: u64,
    pub(crate) last_applied_physical_invalidation: u64,
    pub(crate) last_topology_signature: Vec<(MonitorId, i32, i32, i32, i32, u32)>,
    pub(crate) application_fullscreen: HashMap<u64, ApplicationFullscreenState>,
    /// Cooperative cancellation flag for placement workers during shutdown/revert.
    pub(crate) apply_worker_cancelled: Arc<AtomicBool>,
    /// Monotonic token to invalidate stale workers when shutdown starts.
    pub(crate) apply_epoch: Arc<AtomicU64>,
    /// Timed-out placement workers retained for join during shutdown/revert.
    pub(crate) pending_apply_workers: Vec<std::thread::JoinHandle<()>>,
    /// Workers whose late visibility recovery is deferred to a replacement apply.
    pub(crate) suppressed_late_recovery_workers: HashMap<std::thread::ThreadId, Arc<AtomicBool>>,
    pub(crate) layout_apply_timeout: Duration,
    pub(crate) pending_layout_apply_timeout_report: Option<LayoutApplyTimeoutReport>,
    pub(crate) native_swipes: NativeSwipeStatus,
    pub(crate) daemon_log: Option<crate::daemon_log::LogHealth>,
    pub(crate) config_warnings: Vec<crate::config::ConfigWarning>,
    pub(crate) settings_failed_binds: Vec<String>,
    pub(crate) keyboard_hook_unavailable: bool,
    pub(crate) watchdog_restarts: usize,
    pub(crate) available_update: Option<String>,
    pub(crate) settings_health_dirty: bool,
    pub(crate) start_time: std::time::Instant,
    /// HWNDs hidden while managed only briefly, used to suppress re-creation of
    /// Electron popup windows that show and hide the same HWND. The stored token
    /// distinguishes that window from a later occupant of the handle. Entries
    /// older than 5 minutes are lazily evicted.
    pub(crate) recently_hidden_hwnds: HashMap<u64, RecentlyHiddenEntry>,
    /// Armed when "Edit Config" is clicked in the tray: `(armed_at, filename)`.
    /// A single-instance editor may raise an existing window on another
    /// workspace; within `EDIT_CONFIG_PULL_TTL` a window whose title contains
    /// the config `filename` is identified as the editor and pulled to the
    /// active workspace instead of following focus to it. Never persisted.
    pub(crate) pending_edit_config_pull: Option<(std::time::Instant, String)>,
    /// Windows skipped this session because UIPI blocks the non-elevated daemon
    /// from managing them (higher-integrity or protected). HWND-keyed admission
    /// snapshot (title + reason) for `lwm doctor`. Kept until the window dies so
    /// it's never re-tiled and the user is notified only once. Session-only,
    /// never persisted.
    pub(crate) elevation_blocked: HashMap<u64, ElevationBlockedRecord>,
    /// Session-only temporary ignore set. Keyed by HWND with a lifetime token
    /// that distinguishes recycled handles. Never persisted.
    pub(crate) temporary_ignores: HashMap<u64, crate::temporary_ignore::TemporaryIgnoreEntry>,
    /// Session-only managed-lifetime tokens, keyed by HWND. Stamped when a
    /// window enters management so a recycled handle is not treated as the
    /// lifetime that was admitted. Never persisted.
    pub(crate) managed_lifetime_tokens: HashMap<u64, u64>,
    pub(crate) recreated_window_slots: crate::recreated_window_slot::RecreatedWindowSlots,
    /// Create/Show WinEvent time for the lifetime in `managed_lifetime_tokens`.
    /// Absent for admissions that had no window event. A Hidden strictly earlier
    /// than this time belongs to an older lifetime.
    pub(crate) managed_lifetime_admitted_at_event_ms: HashMap<u64, u32>,
    /// Column width a tiled window had when it was hidden, keyed by HWND, so a
    /// window that disappears and reappears (e.g. a third-party virtual-desktop
    /// tool hiding/showing windows on switch) re-tiles at its prior width
    /// instead of resetting to default. The stored token keeps a recycled handle
    /// from inheriting that width. Entries expire after RECENTLY_HIDDEN_TTL.
    pub(crate) hidden_column_widths: HashMap<u64, HiddenColumnWidth>,
    /// Where each tiled window last sat before being moved to another workspace,
    /// keyed by HWND. Moving the window back to that workspace restores it to the
    /// original column instead of right of focus. Cleared when consumed or when
    /// the window dies. Session-only, never persisted.
    pub(crate) move_origins: HashMap<u64, MoveOrigin>,
    /// Disconnected-monitor layouts are keyed by usable monitor path, or device
    /// name otherwise. Windows migrate to primary while disconnected and return
    /// with their saved layout when the device reconnects.
    pub(crate) stashed_monitor_layouts: HashMap<String, StashedMonitorLayout>,
    /// Tracks when each managed window was added to a workspace. Used to
    /// distinguish transient popups (managed briefly) from real windows
    /// (managed for a long time, e.g., close-to-tray apps).
    pub(crate) window_managed_at: HashMap<u64, std::time::Instant>,
    pub(crate) late_title_rule_windows: HashMap<u64, LateTitleRuleWindow>,
    pub(crate) left_insert_focus_reveal_guards: HashMap<u64, LeftInsertFocusRevealGuard>,
    pub(crate) pending_maximized_admission_restores: HashSet<u64>,
    pub(crate) defocused_maximized_restore_attempts: HashSet<u64>,
    pub(crate) defocused_maximized_restore_intents:
        HashMap<u64, std::sync::Arc<leopardwm_platform_win32::DefocusRestoreIntent>>,
    pub(crate) deferred_maximized_placements: HashSet<u64>,
    /// Admission input baseline and restores issued for this lifetime, including the admission restore.
    pub(crate) post_admission_maximize_restore_eligible: HashMap<u64, (u64, u8)>,
    /// Last time each tiled window was seen maximized. Lets a window that opens
    /// maximized and momentarily restores itself mid-burst (an app opening
    /// several windows/tabs at once) re-assert maximize instead of being snapped
    /// to a narrow tile. Keyed by HWND; one entry per live window, evicted with
    /// `window_managed_at`.
    pub(crate) window_last_maximized_at: HashMap<u64, std::time::Instant>,
    /// HWNDs whose WS_MAXIMIZEBOX was removed to suppress Snap Layouts.
    /// Lightweight daemon-side mirror — the platform-layer global static is
    /// the authoritative recovery set.
    pub(crate) snap_disabled_hwnds: HashSet<u64>,
    /// Windows animation effects setting as last applied by `refresh_reduce_motion`.
    pub(crate) windows_animations_enabled: bool,
    pub(crate) on_battery_or_saver: bool,
    /// Skip animations when accessibility disables them, or on battery/power
    /// saver when `animation.reduce_motion_on_battery` is enabled.
    pub(crate) reduce_motion: bool,
    /// Windows High Contrast mode is active — override border color with system highlight.
    pub(crate) high_contrast: bool,
    pub(crate) layout_transition: Option<LayoutTransition>,
    /// DWM thumbnail handles owned across a ghost-animated transition.
    /// Survives `LayoutTransition` clearing (so the landing pass can drain
    /// them into the worker for crossfade). Each `GhostEntry::Drop` calls
    /// `thumbnail::unregister_raw`, so every removal path is leak-safe.
    pub(crate) ghost_handles: HashMap<u64, GhostEntry>,
    /// Ghost sources kept cloaked after their thumbnail is revoked until a
    /// current synchronous physical landing proves their live HWND is safe.
    /// Pausing tiling releases them all, because no landing follows.
    pub(crate) ghost_sources_pending_safe_landing: HashSet<u64>,
    /// Set when a crossfade is in flight on the animation worker. The
    /// `epoch` lets us discriminate stale `CrossfadeComplete` events
    /// (from fades aborted by a newer transition).
    pub(crate) active_crossfade: Option<CrossfadeState>,
    /// Per-epoch source HWNDs in worker-side crossfades, including aborted fades
    /// awaiting acknowledgement. `register_ghosts_for_transition` refuses sources
    /// present in any epoch: Microsoft Q&A 3229922 documents that registering a
    /// second thumbnail for the same source can break the first on Win10 1903.
    /// Per-epoch tracking prevents one completion from releasing another fade
    /// that still owns the source.
    ///
    /// Dispatch timestamps let registration sweep barriers older than
    /// `CROSSFADE_BARRIER_MAX_AGE` if a worker fails to acknowledge completion.
    pub(crate) crossfade_sources:
        std::collections::HashMap<u64, (HashSet<u64>, std::time::Instant)>,
    /// Monotonic counter minted at each new crossfade. Used to tag
    /// `WorkerCommand::Crossfade` and `DaemonEvent::CrossfadeComplete`
    /// so daemon-side can ignore stale completions from aborted fades.
    pub(crate) crossfade_epoch_counter: u64,
    /// Cloneable handle for sending `AbortCrossfade` to the animation
    /// worker from `abort_active_crossfade` (which is called by many
    /// paths that don't have direct access to the owning worker).
    /// Installed once at daemon startup via `install_animation_worker_control`.
    pub(crate) animation_worker_control: Option<crate::animation_worker::AnimationWorkerControl>,
    /// True when the next sync `apply_layout` is the landing pass after an
    /// animation (scroll or layout transition) and therefore needs the
    /// `(w-1 → w)` nudge to repair sticky-compositor swap-chain desyncs.
    /// Routine `apply_layout` calls (focus shifts in the already-visible
    /// range, event-handler refreshes, drag finalizations) do not run after
    /// an async-frame burst, so nudging them just produces a visible 1 px
    /// resize on every Chromium / Firefox / Cascadia window with no benefit.
    pub(crate) post_animation_nudge_pending: bool,
    /// Set when toggle-ignore aborts in-flight placement and must not start a
    /// concurrent apply. `try_consume_idle_layout_reapply` applies once both
    /// apply workers and the animation worker are idle. The event loop arms a
    /// short timer to retry while this stays pending and tiling is not paused.
    pub(crate) pending_idle_layout_reapply: bool,
    /// Consecutive failed automatic recovery attempts. The pending request is
    /// retained after the bounded retry budget is exhausted so a later normal
    /// layout apply can still complete it.
    pub(crate) idle_layout_reapply_failures: u8,
    #[cfg(test)]
    pub(crate) injected_window_info: HashMap<u64, leopardwm_platform_win32::WindowInfo>,
    #[cfg(test)]
    pub(crate) injected_visible_hwnds: HashSet<u64>,
    #[cfg(test)]
    pub(crate) injected_foreground_hwnd: Option<Option<u64>>,
    #[cfg(test)]
    pub(crate) layout_apply_count: usize,
    #[cfg(test)]
    pub(crate) foreground_sync_targets: Vec<Option<u64>>,
    #[cfg(test)]
    pub(crate) cursor_warp_targets: Vec<CursorWarpTarget>,
    #[cfg(test)]
    pub(crate) foreground_release_requests: Vec<(u64, Rect)>,
    #[cfg(test)]
    pub(crate) injected_foreground_is_valid: Option<bool>,
    #[cfg(test)]
    pub(crate) injected_next_foreground_hwnd: Option<Option<u64>>,
    #[cfg(test)]
    pub(crate) injected_lifetime_tokens: HashMap<u64, u64>,
    #[cfg(test)]
    pub(crate) injected_managed_tokens: HashMap<u64, u64>,
    #[cfg(test)]
    pub(crate) injected_managed_gone_after_reads: std::cell::Cell<Option<(u64, usize)>>,
    #[cfg(test)]
    pub(crate) injected_live_hwnds: HashSet<u64>,
    #[cfg(test)]
    pub(crate) next_injected_lifetime_token: u64,
    #[cfg(test)]
    pub(crate) injected_identity_stamp_error: Option<String>,
    #[cfg(test)]
    pub(crate) injected_identity_read_error: Option<crate::temporary_ignore::IdentityReadError>,
    #[cfg(test)]
    pub(crate) injected_identity_read_override:
        Option<Result<Option<u64>, crate::temporary_ignore::IdentityReadError>>,
    #[cfg(test)]
    pub(crate) injected_identity_clear_error: Option<String>,
    #[cfg(test)]
    pub(crate) injected_identity_read_count: AtomicUsize,
    #[cfg(test)]
    pub(crate) injected_manage_block: HashMap<u64, leopardwm_platform_win32::ManageBlock>,
    #[cfg(test)]
    pub(crate) injected_shell_cloaked_hwnds: HashSet<u64>,
    #[cfg(test)]
    pub(crate) injected_off_current_desktop_hwnds: HashSet<u64>,
    #[cfg(test)]
    pub(crate) injected_enumerated_windows: Option<Vec<leopardwm_platform_win32::WindowInfo>>,
    #[cfg(test)]
    pub(crate) injected_native_restore_error: Option<String>,
    #[cfg(test)]
    pub(crate) injected_native_uncloak_count: AtomicUsize,
    #[cfg(test)]
    pub(crate) injected_snap_disable_override: Option<Result<bool, String>>,
    /// Snap-disable attempts that passed pause, config, and tracking guards.
    #[cfg(test)]
    pub(crate) injected_snap_disable_attempt_count: AtomicUsize,
    #[cfg(test)]
    pub(crate) injected_window_maximized: HashMap<u64, bool>,
    /// Overrides the resize-border probe for `MoveSizeStart` classification
    /// tests so a press near a window edge can be scripted without a cursor.
    #[cfg(test)]
    pub(crate) injected_cursor_on_resize_border: HashMap<u64, bool>,
    #[cfg(test)]
    pub(crate) injected_press_count: Option<u64>,
    #[cfg(test)]
    pub(crate) departing_foreground_evidence_reads: usize,
    #[cfg(test)]
    pub(crate) injected_event_time_ms: Option<u32>,
    #[cfg(test)]
    pub(crate) injected_focus_user_initiated: Option<bool>,
    /// Lets a test park real probe windows. Default tests leave this off so a
    /// synthetic HWND never reaches `SetWindowPos`.
    #[cfg(test)]
    pub(crate) injected_native_offscreen_enabled: bool,
    #[cfg(test)]
    pub(crate) inactive_workspace_park_requests: Vec<u64>,
    /// Stale HWNDs consumed by the next prune that actually runs. Empty is a
    /// no-op; a throttled or same-HWND focus leaves the list pending.
    #[cfg(test)]
    pub(crate) injected_stale_hwnds: Vec<u64>,
    #[cfg(test)]
    pub(crate) injected_iconic_hwnds: HashSet<u64>,
    #[cfg(test)]
    pub(crate) injected_apply_placements_behavior: Option<TestApplyPlacementsBehavior>,
    #[cfg(test)]
    pub(crate) injected_apply_placements_call_count: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(crate) injected_apply_placements_batches: Arc<std::sync::Mutex<Vec<Vec<u64>>>>,
    #[cfg(test)]
    pub(crate) injected_release_cascade_result: Option<std::result::Result<(), String>>,
    #[cfg(test)]
    pub(crate) released_window_id_batches: Vec<Vec<u64>>,
    #[cfg(test)]
    pub(crate) late_worker_recovery_count: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(crate) paused_display_retry_recovery_count: Arc<AtomicUsize>,
    #[cfg(test)]
    pub(crate) late_apply_worker_reap_recovery_count: Arc<AtomicUsize>,
    /// Test-only display-change topology so `on_display_change` does not
    /// enumerate the physical desktop.
    #[cfg(test)]
    pub(crate) injected_display_monitors: Option<Vec<MonitorInfo>>,
    /// Recorded `sync_taskbar_buttons` intents (`true` = show, `false` = hide).
    /// Production still calls the platform helpers, which no-op without a live
    /// taskbar thread.
    #[cfg(test)]
    pub(crate) recorded_taskbar_commands: std::sync::Mutex<Vec<(u64, bool)>>,
    /// Fanout for legacy-only IPC subscriptions. Workspace snapshot traffic
    /// must never consume this buffer's capacity.
    pub(crate) event_broadcaster: tokio::sync::broadcast::Sender<leopardwm_ipc::IpcEvent>,
    /// Fanout for workspace-enabled subscriptions, including mixed filters.
    /// Carries legacy events too so snapshot transactions remain contiguous.
    pub(crate) workspace_event_broadcaster: tokio::sync::broadcast::Sender<leopardwm_ipc::IpcEvent>,
    /// Hash of the last `IpcEvent::LayoutChanged` payload we emitted —
    /// used to dedup repeat emissions when the layout signature is
    /// unchanged (e.g. animation frames between settled positions).
    pub(crate) last_emitted_layout_sig: Option<u64>,
    pub(crate) workspace_ipc_state: crate::workspace_ipc::WorkspaceIpcState,
    /// Sender for debounced workspace-state saves. Installed at startup
    /// via `install_save_channel`; left `None` under cfg(test) and before
    /// wiring so `request_save_if_changed` is a no-op then.
    pub(crate) save_request_tx: Option<tokio::sync::mpsc::Sender<()>>,
    /// Hash of the persisted state at the last save request, used to skip
    /// redundant save requests (e.g. animation frames that don't change
    /// any persisted field).
    pub(crate) last_persisted_sig: Option<u64>,
    /// One-shot intent flag set by tab-click / tab-cycle commands so the
    /// resulting `WindowEvent::Focused` bypasses same-column suppression.
    /// `(monitor_id, ws_idx, col_idx, tab_idx, set_at)` — `set_at` is a
    /// monotonic timestamp used to TTL the flag (~500ms) so a missed
    /// Focused event doesn't permanently disable suppression.
    pub(crate) pending_tab_focus: Option<PendingTabFocus>,
    /// User-supplied tab title overrides, keyed globally by `WindowId`
    /// (HWND). Survives workspace moves and column membership changes —
    /// re-entering a Tabbed column anywhere restores the preferred name.
    /// Cleared when the window is destroyed/hidden (see event_handler).
    pub(crate) tab_title_overrides: HashMap<u64, String>,
    /// Guard preventing concurrent rename dialogs. Set to `true` by the
    /// handler before spawning the dialog thread; cleared by that thread
    /// on exit. `Arc` so the spawned thread can clear it after the main
    /// event loop has moved on.
    pub(crate) rename_dialog_active: Arc<AtomicBool>,
    /// Sender for rename-dialog results. Installed once during daemon
    /// startup (parallel to `install_tab_strip`); the spawned dialog
    /// thread posts a `TabRenameResult` here, which a forwarder thread
    /// translates to `DaemonEvent::TabRenameSubmitted`.
    pub(crate) rename_result_tx:
        Option<Arc<std::sync::mpsc::Sender<crate::events::TabRenameResult>>>,
}

/// Suppresses stale focus notifications from the exact HWND left behind by a
/// successful workspace switch until either a newer focus event or the short
/// session-only deadline resolves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingWorkspaceSwitchFocus {
    pub(crate) monitor: MonitorId,
    pub(crate) source_workspace: usize,
    pub(crate) destination_workspace: usize,
    pub(crate) source_hwnd: u64,
    pub(crate) set_at: std::time::Instant,
    pub(crate) armed_at_event_time_ms: u32,
}

impl PendingWorkspaceSwitchFocus {
    pub(crate) const TTL: std::time::Duration = std::time::Duration::from_millis(1500);

    pub(crate) fn is_fresh(&self) -> bool {
        self.set_at.elapsed() < Self::TTL
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LastWindowDepartureOrigin {
    DirectDestroyedOrHidden,
    Minimized,
    EventlessPrune,
}

/// Evidence that the focused monitor's selected workspace lost its tracked
/// focus because the window departed or was minimized.
///
/// A Focused event for the exact replacement HWND is attributable auto-activation
/// while this guard is fresh and through 500 ms after the arm tick. Direct
/// Destroyed/Hidden inference requires an event no later than the arm tick.
/// A real Minimized event uses its OS event time and accepts handoff events
/// through 500 ms after that tick; reconciliation-sourced Minimized calls use
/// handler time. If the departing window still appears live or pruning is
/// throttled, follow-focus cannot attribute the sequence.
///
/// A prune reached from `Focused(X, t)` stamps `t`. It samples a replacement
/// only when the tracked focus HWND was stale and was removed from the
/// workspace that became empty. Otherwise it arms `EventlessPrune` with
/// replacement `None`, which does not infer, so that activation follows. A
/// tracked window that vanishes with no event is rechecked about every 500 ms
/// and, if gone, cleared by standalone pruning at execution time. If it
/// vanishes silently and a deliberate activation arrives before the next
/// check, that activation can still be treated as auto-activation.
///
/// DirectDestroyedOrHidden and Minimized with no sampled replacement bind the
/// first eligible managed Focused on another workspace of the same monitor,
/// then use that exact HWND. Same-workspace activations are not inferred.
/// EventlessPrune does not infer from None. Unmanaged samples are not rewritten.
/// A managed restore clears a Minimized-origin guard only when it is unbound
/// or bound to that restored HWND.
///
/// Distinct from `PendingWorkspaceSwitchFocus`; the two guards are not shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PendingLastWindowDeparture {
    pub(crate) monitor: MonitorId,
    pub(crate) workspace: usize,
    pub(crate) replacement_hwnd: Option<u64>,
    pub(crate) set_at: std::time::Instant,
    pub(crate) armed_at_event_time_ms: u32,
    pub(crate) origin: LastWindowDepartureOrigin,
}

impl PendingLastWindowDeparture {
    pub(crate) const TTL: std::time::Duration = std::time::Duration::from_millis(1500);

    pub(crate) fn is_fresh(&self) -> bool {
        self.set_at.elapsed() < Self::TTL
    }
}

/// Tracks an in-flight tab focus change synthesized by the tab strip
/// overlay's click handler or `Ctrl+Alt+J/K` cycle. Consumed by
/// `event_handler.rs`'s same-column suppression bypass when the matching
/// `WindowEvent::Focused` arrives.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PendingTabFocus {
    pub(crate) monitor: MonitorId,
    pub(crate) workspace_idx: usize,
    pub(crate) row_idx: usize,
    pub(crate) column_idx: usize,
    pub(crate) tab_idx: usize,
    pub(crate) set_at: std::time::Instant,
}

impl PendingTabFocus {
    pub(crate) const TTL: std::time::Duration = std::time::Duration::from_millis(500);

    pub(crate) fn is_fresh(&self) -> bool {
        self.set_at.elapsed() < Self::TTL
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct WorkspaceSnapshot {
    /// Monitor device name (stable across restarts, unlike MonitorId/HMONITOR).
    pub(crate) monitor_device_name: String,
    /// Workspace index within the monitor's workspace list (0-based).
    /// Defaults to 0 for backward compatibility with old snapshots.
    #[serde(default)]
    pub(crate) workspace_index: usize,
    pub(crate) workspace: Workspace,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct StateSnapshot {
    pub(crate) saved_at: String,
    pub(crate) workspaces: Vec<WorkspaceSnapshot>,
    pub(crate) focused_monitor_name: String,
    /// Active workspace index per monitor (by device name).
    /// Defaults to empty for backward compatibility.
    #[serde(default)]
    pub(crate) active_workspace: HashMap<String, usize>,
    /// User-supplied tab title overrides keyed by HWND. Defaults to
    /// empty so older snapshots without this field load cleanly.
    #[serde(default)]
    pub(crate) tab_title_overrides: HashMap<u64, String>,
    #[serde(default)]
    pub(crate) stashed_monitor_layouts: HashMap<String, StashedMonitorLayout>,
}

impl AppState {
    /// Whether display-change reconciliation is currently deferred because the
    /// displays are powered off or the Windows session is locked.
    pub(crate) fn display_reconcile_deferred(&self) -> bool {
        self.display_powered_off || self.session_locked
    }

    /// Whether window placement and animations are currently deferred — either
    /// while displays are off / session is locked, or during the post-wake
    /// debounce window before `DisplayChangeSettled` reconciles monitors.
    pub(crate) fn display_placement_deferred(&self) -> bool {
        self.display_reconcile_deferred() || self.display_wake_reconcile_pending
    }

    pub(crate) fn placement_platform_config(&self) -> PlatformConfig {
        let mut config = self.platform_config.clone();
        config.monitor_rects = self.monitors.values().map(|monitor| monitor.rect).collect();
        config.ignore_min_size = self.ignored_min_size_windows.keys().copied().collect();
        config
    }

    fn build_initial_workspace(
        config: &Config,
        monitor: &MonitorInfo,
        initial_reduce_motion: bool,
    ) -> Workspace {
        use crate::helpers::ScaledLayoutParams;

        let params = ScaledLayoutParams::from_config(
            &config.layout,
            &config.appearance,
            monitor.scale_factor,
            monitor.work_area.width,
            monitor.is_primary,
        );
        let mut workspace = Workspace::with_directional_gaps(
            params.gap,
            params.outer_gap_left,
            params.outer_gap_right,
            params.outer_gap_top,
            params.outer_gap_bottom,
        );
        params.apply_to(&mut workspace, 0);
        workspace.set_centering_mode(config.layout.centering_mode.into());
        workspace.set_center_past_edges(config.layout.center_past_edges);
        workspace.set_fit_unfocused(config.layout.fit_unfocused);
        workspace.set_single_column_full_width(config.layout.single_column_full_width);
        workspace.set_center_columns(config.layout.center_columns.center_columns.into());
        workspace.set_reduce_motion(initial_reduce_motion);
        workspace
            .set_scroll_animation(config.animation.scroll_duration_ms, config.animation.easing);
        workspace
    }

    pub(crate) fn new_with_config(config: Config, monitors: Vec<MonitorInfo>) -> Self {
        let animations_enabled = leopardwm_platform_win32::are_animations_enabled();
        let on_battery_or_saver = leopardwm_platform_win32::is_on_battery_or_power_saver();
        let initial_reduce_motion = crate::transitions::reduce_motion_enabled(
            animations_enabled,
            on_battery_or_saver,
            config.animation.reduce_motion_on_battery,
        );
        let mut workspaces = HashMap::new();
        let mut active_workspace_map = HashMap::new();
        let mut monitor_map = HashMap::new();
        let mut focused_monitor = 0;

        for monitor in monitors {
            let workspace = Self::build_initial_workspace(&config, &monitor, initial_reduce_motion);

            if monitor.is_primary {
                focused_monitor = monitor.id;
            }

            workspaces.insert(monitor.id, vec![workspace]);
            active_workspace_map.insert(monitor.id, 0usize);
            monitor_map.insert(monitor.id, monitor);
        }

        if focused_monitor == 0 {
            focused_monitor = monitor_map.keys().next().copied().unwrap_or(0);
        }

        let compiled_rules = config.compile_window_rules();

        Self {
            workspaces,
            active_workspace: active_workspace_map,
            previous_workspace: HashMap::new(),
            floating_focus: HashMap::new(),
            monitors: monitor_map,
            focused_monitor,
            platform_config: PlatformConfig::default(),
            config,
            compiled_rules,
            scratchpad: None,
            pending_hidden_scratchpad_park: None,
            pending_inactive_workspace_parks: HashSet::new(),
            sticky_windows: HashSet::new(),
            pending_sticky_refocus: None,
            pending_suppress_landing_focus_resync: false,
            previous_focused_hwnd: None,
            focus_follows_mouse_generation: 0,
            pending_workspace_switch_focus: None,
            pending_unresponsive_focus: None,
            pending_last_window_departure: None,
            recently_restored_managed_windows: HashMap::new(),
            last_broadcast_focused: None,
            last_focus_change_at: None,
            last_prune_at: None,
            // Skipped under cfg(test): the layered DWM window would lag the mouse.
            border_frame: if cfg!(test) {
                None
            } else {
                leopardwm_platform_win32::border::BorderFrame::new().ok()
            },
            focus_placeholder: None,
            overview_focus_pending: false,
            #[cfg(test)]
            border_hide_count: AtomicUsize::new(0),
            #[cfg(test)]
            border_show_count: AtomicUsize::new(0),
            #[cfg(test)]
            last_border_show_hwnd: AtomicU64::new(0),
            #[cfg(test)]
            last_border_decision: std::sync::Mutex::new(None),
            #[cfg(test)]
            injected_high_contrast: None,
            #[cfg(test)]
            resize_complete_count: AtomicUsize::new(0),
            #[cfg(test)]
            tab_strip_hide_count: AtomicUsize::new(0),
            #[cfg(test)]
            tab_strip_update_count: AtomicUsize::new(0),
            tab_icon_cache: std::collections::HashMap::new(),
            refresh_icon_observations: None,
            tab_strip_overlays: std::collections::HashMap::new(),
            tab_strip_action_tx: None,
            overview_open: false,
            open_strip: None,
            covered_monitor: None,
            active_drag_is_modifier: false,
            topmost_memo: None,
            topmost_recheck: false,
            topmost_foreground: None,
            topmost_unrecorded_fullscreen: HashMap::new(),
            #[cfg(test)]
            injected_topmost_foreground: None,
            #[cfg(test)]
            injected_topmost_hidden_windows: HashSet::new(),
            #[cfg(test)]
            injected_topmost_probes: HashMap::new(),
            overview_overlay: None,
            overview_event_tx: None,
            overview_icon_cache: HashMap::new(),
            // Paused under cfg(test): placeholder hwnds collide with real
            // HWNDs and lag the mouse via DWM. Tests opt out as needed.
            paused: cfg!(test),
            applying_layout: false,
            reapplying_after_violation: false,
            display_change_pending: false,
            display_change_apply_in_progress: false,
            display_change_apply_retry: None,
            display_change_apply_retry_generation: 0,
            display_change_apply_retry_used: false,
            display_change_needs_full: false,
            display_powered_off: false,
            session_locked: false,
            display_change_deferred: false,
            display_wake_reconcile_pending: false,
            display_change_settle_generation: 0,
            drag_state: None,
            resize_hwnd: None,
            last_resize_hint_update: None,
            resize_preview_target: None,
            resize_preview_display_rect: None,
            pending_resize_animation: None,
            resize_preview_cancel: Arc::new(AtomicBool::new(false)),
            resize_animation_active: Arc::new(AtomicBool::new(false)),
            pending_drag_hint: None,
            moved_or_resized_suppression: HashMap::new(),
            deferred_moved_or_resized: HashSet::new(),
            deferred_physical_landings: HashSet::new(),
            skip_orderly_quit_recovery: false,
            size_ignored_windows: HashSet::new(),
            shell_cloaked_at_admission: HashMap::new(),
            window_move_recheck_attempts: HashMap::new(),
            ignored_min_size_windows: HashMap::new(),
            last_placed_layout_rects: HashMap::new(),
            last_physical_presentations: HashMap::new(),
            pending_physical_presentations: HashMap::new(),
            inflight_origins: HashMap::new(),
            physical_request_seq: 0,
            physical_dispatch_request_id: Arc::new(AtomicU64::new(0)),
            physical_invalidation_id: Arc::new(AtomicU64::new(0)),
            inflight_request_id: None,
            animation_inflight_request_id: None,
            animation_pace_counter: 0,
            pending_animation_pace: None,
            pending_physical_request_id: 0,
            pending_physical_invalidation_id: 0,
            last_applied_physical_invalidation: 0,
            last_topology_signature: Vec::new(),
            application_fullscreen: HashMap::new(),
            apply_worker_cancelled: Arc::new(AtomicBool::new(false)),
            apply_epoch: Arc::new(AtomicU64::new(0)),
            pending_apply_workers: Vec::new(),
            suppressed_late_recovery_workers: HashMap::new(),
            layout_apply_timeout: APPLY_LAYOUT_TIMEOUT,
            pending_layout_apply_timeout_report: None,
            native_swipes: NativeSwipeStatus::Off,
            daemon_log: None,
            config_warnings: Vec::new(),
            settings_failed_binds: Vec::new(),
            keyboard_hook_unavailable: false,
            watchdog_restarts: 0,
            available_update: None,
            settings_health_dirty: false,
            start_time: std::time::Instant::now(),
            recently_hidden_hwnds: HashMap::new(),
            pending_edit_config_pull: None,
            elevation_blocked: HashMap::new(),
            temporary_ignores: HashMap::new(),
            managed_lifetime_tokens: HashMap::new(),
            recreated_window_slots: Default::default(),
            managed_lifetime_admitted_at_event_ms: HashMap::new(),
            hidden_column_widths: HashMap::new(),
            move_origins: HashMap::new(),
            stashed_monitor_layouts: HashMap::new(),
            window_managed_at: HashMap::new(),
            late_title_rule_windows: HashMap::new(),
            left_insert_focus_reveal_guards: HashMap::new(),
            pending_maximized_admission_restores: HashSet::new(),
            defocused_maximized_restore_attempts: HashSet::new(),
            defocused_maximized_restore_intents: HashMap::new(),
            deferred_maximized_placements: HashSet::new(),
            post_admission_maximize_restore_eligible: HashMap::new(),
            window_last_maximized_at: HashMap::new(),
            snap_disabled_hwnds: HashSet::new(),
            windows_animations_enabled: animations_enabled,
            on_battery_or_saver,
            reduce_motion: initial_reduce_motion,
            high_contrast: leopardwm_platform_win32::is_high_contrast_enabled(),
            layout_transition: None,
            ghost_handles: HashMap::new(),
            ghost_sources_pending_safe_landing: HashSet::new(),
            active_crossfade: None,
            crossfade_sources: std::collections::HashMap::new(),
            crossfade_epoch_counter: 0,
            animation_worker_control: None,
            post_animation_nudge_pending: false,
            pending_idle_layout_reapply: false,
            idle_layout_reapply_failures: 0,
            #[cfg(test)]
            injected_window_info: HashMap::new(),
            #[cfg(test)]
            injected_visible_hwnds: HashSet::new(),
            #[cfg(test)]
            injected_foreground_hwnd: None,
            #[cfg(test)]
            layout_apply_count: 0,
            #[cfg(test)]
            foreground_sync_targets: Vec::new(),
            #[cfg(test)]
            cursor_warp_targets: Vec::new(),
            #[cfg(test)]
            foreground_release_requests: Vec::new(),
            #[cfg(test)]
            injected_foreground_is_valid: None,
            #[cfg(test)]
            injected_next_foreground_hwnd: None,
            #[cfg(test)]
            injected_lifetime_tokens: HashMap::new(),
            #[cfg(test)]
            injected_managed_tokens: HashMap::new(),
            #[cfg(test)]
            injected_managed_gone_after_reads: std::cell::Cell::new(None),
            #[cfg(test)]
            injected_live_hwnds: HashSet::new(),
            #[cfg(test)]
            next_injected_lifetime_token: 1,
            #[cfg(test)]
            injected_identity_stamp_error: None,
            #[cfg(test)]
            injected_identity_read_error: None,
            #[cfg(test)]
            injected_identity_read_override: None,
            #[cfg(test)]
            injected_identity_clear_error: None,
            #[cfg(test)]
            injected_identity_read_count: AtomicUsize::new(0),
            #[cfg(test)]
            injected_manage_block: HashMap::new(),
            #[cfg(test)]
            injected_shell_cloaked_hwnds: HashSet::new(),
            #[cfg(test)]
            injected_off_current_desktop_hwnds: HashSet::new(),
            #[cfg(test)]
            injected_enumerated_windows: None,
            #[cfg(test)]
            injected_native_restore_error: None,
            #[cfg(test)]
            injected_native_uncloak_count: AtomicUsize::new(0),
            #[cfg(test)]
            injected_snap_disable_override: None,
            #[cfg(test)]
            injected_snap_disable_attempt_count: AtomicUsize::new(0),
            #[cfg(test)]
            injected_window_maximized: HashMap::new(),
            #[cfg(test)]
            injected_cursor_on_resize_border: HashMap::new(),
            #[cfg(test)]
            injected_press_count: None,
            #[cfg(test)]
            departing_foreground_evidence_reads: 0,
            #[cfg(test)]
            injected_event_time_ms: None,
            #[cfg(test)]
            injected_focus_user_initiated: None,
            #[cfg(test)]
            injected_native_offscreen_enabled: false,
            #[cfg(test)]
            inactive_workspace_park_requests: Vec::new(),
            #[cfg(test)]
            injected_stale_hwnds: Vec::new(),
            #[cfg(test)]
            injected_iconic_hwnds: HashSet::new(),
            #[cfg(test)]
            injected_apply_placements_behavior: None,
            #[cfg(test)]
            injected_apply_placements_call_count: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            injected_apply_placements_batches: Arc::new(std::sync::Mutex::new(Vec::new())),
            #[cfg(test)]
            injected_release_cascade_result: Some(Ok(())),
            #[cfg(test)]
            released_window_id_batches: Vec::new(),
            #[cfg(test)]
            late_worker_recovery_count: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            paused_display_retry_recovery_count: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            late_apply_worker_reap_recovery_count: Arc::new(AtomicUsize::new(0)),
            #[cfg(test)]
            injected_display_monitors: None,
            #[cfg(test)]
            recorded_taskbar_commands: std::sync::Mutex::new(Vec::new()),
            // Capacity 256 is comfortable for human-rate events. A
            // subscriber that lags >256 events behind receives `Lagged`
            // and is expected to reconnect with a fresh Subscribe.
            event_broadcaster: tokio::sync::broadcast::channel(256).0,
            workspace_event_broadcaster: tokio::sync::broadcast::channel(256).0,
            last_emitted_layout_sig: None,
            workspace_ipc_state: Default::default(),
            save_request_tx: None,
            last_persisted_sig: None,
            pending_tab_focus: None,
            tab_title_overrides: HashMap::new(),
            rename_dialog_active: Arc::new(AtomicBool::new(false)),
            rename_result_tx: None,
        }
    }

    pub(crate) fn take_layout_apply_timeout_report(&mut self) -> Option<LayoutApplyTimeoutReport> {
        self.pending_layout_apply_timeout_report.take()
    }

    pub(crate) fn is_application_fullscreen(&self, hwnd: u64) -> bool {
        self.application_fullscreen.contains_key(&hwnd)
    }

    pub(crate) fn acknowledge_crossfade_target_drop(&mut self, epoch: u64, window_id: u64) {
        if let Some((sources, _)) = self.crossfade_sources.get_mut(&epoch) {
            sources.remove(&window_id);
        }
    }

    pub(crate) fn filter_application_fullscreen_placements(
        &self,
        placements: Vec<leopardwm_core_layout::WindowPlacement>,
    ) -> Vec<leopardwm_core_layout::WindowPlacement> {
        placements
            .into_iter()
            .filter(|placement| !self.is_application_fullscreen(placement.window_id))
            .collect()
    }

    pub(crate) fn retain_application_fullscreen_sessions(&mut self) {
        let managed = self.all_managed_window_ids();
        self.application_fullscreen
            .retain(|hwnd, _| managed.contains(hwnd));
    }

    pub(crate) fn active_workspace_idx(&self, monitor_id: MonitorId) -> usize {
        self.active_workspace.get(&monitor_id).copied().unwrap_or(0)
    }

    pub(crate) fn set_active_workspace_with_history(&mut self, monitor_id: MonitorId, idx: usize) {
        let current = self.active_workspace_idx(monitor_id);
        if current != idx {
            self.previous_workspace.insert(monitor_id, current);
            self.active_workspace.insert(monitor_id, idx);
        }
    }

    /// Current time in the WinEvent GetTickCount domain. Tests may inject it.
    /// This is handler-execution time, not a window-departure timestamp.
    pub(crate) fn event_time_now_ms(&self) -> u32 {
        #[cfg(test)]
        if let Some(event_time_ms) = self.injected_event_time_ms {
            return event_time_ms;
        }
        leopardwm_platform_win32::current_event_time_ms()
    }

    /// Send an event to all IPC subscribers. `broadcast::Sender::send` is
    /// sync (no .await), so this is safe to call while holding any tokio
    /// mutex. Err on zero-receivers is ignored — that just means nobody
    /// is subscribed yet.
    pub(crate) fn broadcast_event(&self, event: leopardwm_ipc::IpcEvent) {
        if event.kind() != leopardwm_ipc::EventKind::WorkspaceState {
            let _ = self.event_broadcaster.send(event.clone());
        }
        let _ = self.workspace_event_broadcaster.send(event);
    }

    /// Deduplicate OS-driven and command-driven focus broadcasts by both monitor
    /// and HWND; moving the same window across monitors must still emit an event.
    pub(crate) fn broadcast_focused_window_if_changed(&mut self, monitor: i64, hwnd: Option<u64>) {
        if self.last_broadcast_focused == Some((monitor, hwnd)) {
            return;
        }
        let (title, class_name, executable) = match hwnd.and_then(|h| self.lookup_window_info(h)) {
            Some(info) => (
                Some(info.title.clone()),
                Some(info.class_name.clone()),
                Some(
                    leopardwm_platform_win32::get_process_executable(info.process_id)
                        .unwrap_or_default(),
                ),
            ),
            None => (None, None, None),
        };
        self.broadcast_event(leopardwm_ipc::IpcEvent::FocusedWindowChanged {
            monitor,
            hwnd,
            title,
            class_name,
            executable,
        });
        self.last_broadcast_focused = Some((monitor, hwnd));
    }

    /// Compute a cheap signature of the focused workspace's column
    /// structure for `LayoutChanged` dedup. Animation frames between two
    /// settled layouts produce the same signature, so the sender-side
    /// dedup suppresses all but the structurally-distinct emission.
    pub(crate) fn focused_layout_signature(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        self.focused_monitor.hash(&mut hasher);
        let ws_idx = self.active_workspace_idx(self.focused_monitor);
        let viewport_width = self.viewport_width_for(self.focused_monitor);
        ws_idx.hash(&mut hasher);
        if let Some(ws) = self
            .workspaces
            .get(&self.focused_monitor)
            .and_then(|list| list.get(ws_idx))
        {
            ws.focused_row().hash(&mut hasher);
            ws.rows().len().hash(&mut hasher);
            for (row_idx, row) in ws.rows().iter().enumerate() {
                row_idx.hash(&mut hasher);
                row.focused_column().hash(&mut hasher);
                row.columns().len().hash(&mut hasher);
                for col in row.columns() {
                    ws.effective_column_width(row_idx, col, viewport_width)
                        .hash(&mut hasher);
                    col.windows().len().hash(&mut hasher);
                    for &w in col.windows() {
                        w.hash(&mut hasher);
                    }
                    // Include height weights so vertical-split changes
                    // (cycle-height, equalize-heights, resize) emit a fresh
                    // LayoutChanged. Hash the bit pattern; weights are f64
                    // so plain Hash isn't implemented.
                    for w in col.height_weights() {
                        w.to_bits().hash(&mut hasher);
                    }
                    // Fold the column's display mode + active tab into the
                    // signature so tab switches (Tabbed -> different active_idx)
                    // and toggling Vertical<->Tabbed produce a fresh
                    // `LayoutChanged` event for IPC subscribers.
                    match col.mode() {
                        leopardwm_core_layout::ColumnMode::Vertical => 0u8.hash(&mut hasher),
                        leopardwm_core_layout::ColumnMode::Tabbed { active_idx } => {
                            1u8.hash(&mut hasher);
                            active_idx.hash(&mut hasher);
                        }
                    }
                }
            }
        }
        hasher.finish()
    }

    /// Build the row summary list for a `LayoutChanged` event or `WorkspaceState` query payload.
    pub(crate) fn focused_layout_rows(&self) -> Vec<leopardwm_ipc::RowSummary> {
        let ws_idx = self.active_workspace_idx(self.focused_monitor);
        let viewport_width = self.viewport_width_for(self.focused_monitor);
        self.workspaces
            .get(&self.focused_monitor)
            .and_then(|list| list.get(ws_idx))
            .map(|ws| {
                ws.rows()
                    .iter()
                    .enumerate()
                    .map(|(row_idx, row)| leopardwm_ipc::RowSummary {
                        focused_column: if row.is_empty() {
                            None
                        } else {
                            Some(row.focused_column())
                        },
                        scroll_offset: row.scroll_offset(),
                        columns: row
                            .columns()
                            .iter()
                            .map(|col| leopardwm_ipc::ColumnSummary {
                                window_ids: col.windows().to_vec(),
                                width_px: ws.effective_column_width(row_idx, col, viewport_width),
                                height_weights: col.height_weights().to_vec(),
                                mode: match col.mode() {
                                    leopardwm_core_layout::ColumnMode::Vertical => {
                                        leopardwm_ipc::ColumnSummaryMode::Vertical
                                    }
                                    leopardwm_core_layout::ColumnMode::Tabbed { active_idx } => {
                                        leopardwm_ipc::ColumnSummaryMode::Tabbed {
                                            active_idx: *active_idx,
                                        }
                                    }
                                },
                            })
                            .collect(),
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Build the column summary list for a `LayoutChanged` event payload.
    pub(crate) fn focused_layout_columns(&self) -> Vec<leopardwm_ipc::ColumnSummary> {
        let ws_idx = self.active_workspace_idx(self.focused_monitor);
        let viewport_width = self.viewport_width_for(self.focused_monitor);
        self.workspaces
            .get(&self.focused_monitor)
            .and_then(|list| list.get(ws_idx))
            .map(|ws| {
                ws.columns()
                    .iter()
                    .map(|col| leopardwm_ipc::ColumnSummary {
                        window_ids: col.windows().to_vec(),
                        width_px: ws.effective_column_width(ws.focused_row(), col, viewport_width),
                        height_weights: col.height_weights().to_vec(),
                        mode: match col.mode() {
                            leopardwm_core_layout::ColumnMode::Vertical => {
                                leopardwm_ipc::ColumnSummaryMode::Vertical
                            }
                            leopardwm_core_layout::ColumnMode::Tabbed { active_idx } => {
                                leopardwm_ipc::ColumnSummaryMode::Tabbed {
                                    active_idx: *active_idx,
                                }
                            }
                        },
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(crate) fn focused_workspace(&self) -> Option<&Workspace> {
        let idx = self.active_workspace_idx(self.focused_monitor);
        self.workspaces.get(&self.focused_monitor)?.get(idx)
    }

    pub(crate) fn focused_workspace_mut(&mut self) -> Option<&mut Workspace> {
        let idx = self.active_workspace_idx(self.focused_monitor);
        self.workspaces.get_mut(&self.focused_monitor)?.get_mut(idx)
    }

    /// Resolve the displayed title for the tab at the given strip-relative
    /// identity. Single source of truth for both strip rendering AND the
    /// rename dialog seed: override wins, then live window title, then "".
    /// An absent override always falls back to the live title — never an
    /// empty cleared string — so re-opening the dialog after an
    /// empty-submit clear seeds with the real title.
    pub(crate) fn tab_title_for(
        &self,
        monitor: MonitorId,
        workspace_idx: usize,
        row_idx: usize,
        column_idx: usize,
        tab_idx: usize,
    ) -> String {
        let hwnd = self
            .workspaces
            .get(&monitor)
            .and_then(|wss| wss.get(workspace_idx))
            .and_then(|ws| ws.column_for_row(row_idx, column_idx))
            .and_then(|col| col.get(tab_idx));
        match hwnd {
            Some(h) => self
                .tab_title_overrides
                .get(&h)
                .cloned()
                .or_else(|| self.lookup_window_info(h).map(|i| i.title))
                .unwrap_or_default(),
            None => String::new(),
        }
    }

    pub(crate) fn install_tab_strip(
        &mut self,
        tab_action_tx: std::sync::mpsc::Sender<leopardwm_platform_win32::tab_strip::TabActionEvent>,
    ) {
        self.tab_strip_action_tx = Some(tab_action_tx);
    }

    pub(crate) fn install_overview(
        &mut self,
        event_tx: std::sync::mpsc::Sender<leopardwm_platform_win32::overview::OverviewEvent>,
    ) {
        self.overview_event_tx = Some(event_tx);
    }

    pub(crate) fn close_forwarding_channels(&mut self) {
        self.tab_strip_overlays.clear();
        self.tab_strip_action_tx.take();
        self.overview_overlay.take();
        self.overview_event_tx.take();
        self.rename_result_tx.take();
    }

    /// Install the debounced save-request sender. Stashed at startup; the
    /// background save task owns the matching receiver. `None` until this
    /// is called (and under cfg(test)), so saves are simply not requested.
    pub(crate) fn install_save_channel(&mut self, tx: tokio::sync::mpsc::Sender<()>) {
        self.save_request_tx = Some(tx);
    }

    #[cfg(test)]
    pub(crate) fn take_recorded_taskbar_commands(&self) -> Vec<(u64, bool)> {
        std::mem::take(
            &mut *self
                .recorded_taskbar_commands
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }

    /// Try to consume `pending_tab_focus` if it matches the given event
    /// (same monitor + workspace, and `hwnd` resolves to the expected tab
    /// in the expected column). Returns `true` if the flag was consumed
    /// and the caller should bypass same-column suppression.
    ///
    /// Stale flags (older than `PendingTabFocus::TTL`) are dropped
    /// silently as a safety net for cases where the synthetic
    /// SetForegroundWindow never produced an event.
    pub(crate) fn consume_pending_tab_focus_for(
        &mut self,
        monitor: MonitorId,
        workspace_idx: usize,
        hwnd: u64,
    ) -> bool {
        let Some(pending) = self.pending_tab_focus else {
            return false;
        };
        if !pending.is_fresh() {
            self.pending_tab_focus = None;
            return false;
        }
        if pending.monitor != monitor || pending.workspace_idx != workspace_idx {
            return false;
        }
        // Verify the event's hwnd matches the expected (row, column, tab) in
        // the workspace state. If it doesn't, leave the flag in place so a
        // later matching event can still consume it.
        let matches = self
            .workspaces
            .get(&monitor)
            .and_then(|list| list.get(workspace_idx))
            .and_then(|ws| ws.column_for_row(pending.row_idx, pending.column_idx))
            .and_then(|col| col.get(pending.tab_idx))
            .is_some_and(|w| w == hwnd);
        if matches {
            self.pending_tab_focus = None;
            true
        } else {
            false
        }
    }

    pub(crate) fn ensure_workspace_exists(
        &mut self,
        monitor_id: MonitorId,
        idx: usize,
    ) -> Option<&mut Workspace> {
        use crate::helpers::ScaledLayoutParams;

        let scale = self
            .monitors
            .get(&monitor_id)
            .map(|m| m.scale_factor)
            .unwrap_or(1.0);
        let vw = self
            .monitors
            .get(&monitor_id)
            .map(|m| m.work_area.width)
            .unwrap_or(FALLBACK_VIEWPORT_WIDTH);
        let params = ScaledLayoutParams::from_config(
            &self.config.layout,
            &self.config.appearance,
            scale,
            vw,
            self.monitors.get(&monitor_id).is_none_or(|m| m.is_primary),
        );

        let reduce_motion = !self.desktop_may_animate();
        let config = &self.config;
        let ws_vec = self.workspaces.get_mut(&monitor_id)?;
        while ws_vec.len() <= idx {
            let cur_idx = ws_vec.len();
            let mut ws = Workspace::with_directional_gaps(
                params.gap,
                params.outer_gap_left,
                params.outer_gap_right,
                params.outer_gap_top,
                params.outer_gap_bottom,
            );
            params.apply_to(&mut ws, cur_idx);
            ws.set_centering_mode(config.layout.centering_mode.into());
            ws.set_center_past_edges(config.layout.center_past_edges);
            ws.set_fit_unfocused(config.layout.fit_unfocused);
            ws.set_single_column_full_width(config.layout.single_column_full_width);
            ws.set_center_columns(config.layout.center_columns.center_columns.into());
            ws.set_reduce_motion(reduce_motion);
            ws.set_scroll_animation(config.animation.scroll_duration_ms, config.animation.easing);
            ws_vec.push(ws);
        }
        ws_vec.get_mut(idx)
    }

    /// Partition window IDs into still-current `(hwnd, expected_token)` entries
    /// and already-replaced IDs using recorded admission tokens.
    pub(crate) fn partition_managed_window_admissions(
        &self,
        window_ids: &[u64],
    ) -> (Vec<(u64, Option<u64>)>, Vec<u64>) {
        let mut current = Vec::new();
        let mut stale = Vec::new();
        for &wid in window_ids {
            if self.managed_lifetime_replaced(wid) {
                stale.push(wid);
            } else {
                current.push((wid, self.managed_lifetime_tokens.get(&wid).copied()));
            }
        }
        (current, stale)
    }

    /// Partition managed windows into still-current `(hwnd, expected_token)`
    /// entries and already-replaced IDs using recorded admission tokens.
    pub(crate) fn managed_window_ids_for_orderly_quit(
        &self,
    ) -> (Vec<(u64, Option<u64>)>, Vec<u64>) {
        use std::collections::HashSet;

        let mut ids = self.all_managed_window_ids();
        let mut seen: HashSet<u64> = ids.iter().copied().collect();
        if let Some(pad) = self.scratchpad {
            if seen.insert(pad.window_id) {
                ids.push(pad.window_id);
            }
        }
        if let Some(drag) = &self.drag_state {
            if drag.is_tiled && seen.insert(drag.hwnd) {
                ids.push(drag.hwnd);
            }
        }
        let mut stash_keys: Vec<_> = self.stashed_monitor_layouts.keys().collect();
        stash_keys.sort();
        for key in stash_keys {
            for workspace in &self.stashed_monitor_layouts[key].workspaces {
                for wid in workspace.all_window_ids() {
                    if self.managed_lifetime_tokens.contains_key(&wid) && seen.insert(wid) {
                        ids.push(wid);
                    }
                }
            }
        }
        self.partition_managed_window_admissions(&ids)
    }

    pub(crate) fn invalidate_display_change_constraints(&mut self, needs_full: bool) {
        self.clear_min_size_constraints(|workspace| {
            if needs_full {
                workspace.clear_all_min_widths();
            }
            workspace.clear_all_min_heights();
        });
    }

    pub(crate) fn focused_viewport(&self) -> Rect {
        self.monitors
            .get(&self.focused_monitor)
            .map(|m| m.work_area)
            .unwrap_or_else(|| Rect::new(0, 0, FALLBACK_VIEWPORT_WIDTH, FALLBACK_VIEWPORT_HEIGHT))
    }

    pub(crate) fn viewport_width_for(&self, monitor_id: MonitorId) -> i32 {
        self.monitors
            .get(&monitor_id)
            .map(|m| m.work_area.width)
            .unwrap_or(FALLBACK_VIEWPORT_WIDTH)
    }
}

pub(crate) fn validate_set_width_fraction(fraction: f64) -> std::result::Result<(), String> {
    if !fraction.is_finite() {
        return Err("Invalid set-width fraction: value must be finite".to_string());
    }
    if !(MIN_SET_WIDTH_FRACTION..=MAX_SET_WIDTH_FRACTION).contains(&fraction) {
        return Err(format!(
            "Invalid set-width fraction ({}): expected value in [{:.1}, {:.1}]",
            fraction, MIN_SET_WIDTH_FRACTION, MAX_SET_WIDTH_FRACTION
        ));
    }
    Ok(())
}

pub(crate) fn layout_apply_timeout_message(timeout: Duration) -> String {
    format!(
        "Layout application timed out after {} ms; tiling auto-paused to keep the daemon responsive. Resolve blocked Win32 placement, then use tray 'Pause/Resume Tiling' to resume. If desktop control degrades, run `leopardwm-cli panic-revert`.",
        timeout.as_millis()
    )
}

pub(crate) fn merged_cleanup_window_ids(
    managed_window_ids: &[u64],
    discovered_window_ids: &[u64],
) -> Vec<u64> {
    let mut merged = Vec::with_capacity(managed_window_ids.len() + discovered_window_ids.len());
    merged.extend_from_slice(managed_window_ids);
    merged.extend_from_slice(discovered_window_ids);
    merged.sort_unstable();
    merged.dedup();
    merged
}

fn enumerate_recovery_window_ids(context_label: &str) -> Vec<u64> {
    match leopardwm_platform_win32::enumerate_windows() {
        Ok(windows) => windows.into_iter().map(|w| w.hwnd).collect(),
        Err(e) => {
            tracing::warn!(
                "Failed to enumerate windows during {} recovery: {}",
                context_label,
                e
            );
            Vec::new()
        }
    }
}

fn restore_offscreen_and_uncloak_logged(window_ids: &[u64]) {
    match leopardwm_platform_win32::restore_windows_moved_offscreen_and_uncloak(window_ids) {
        Ok(restored) if restored > 0 => {
            info!(
                "Restored or queued restoration for {} off-screen windows",
                restored
            );
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("MoveOffScreen recovery failed: {}", e),
    }
}

pub(crate) fn run_visibility_recovery_pass(managed_window_ids: &[u64], context_label: &str) {
    leopardwm_platform_win32::stop_placement_mover();
    let discovered_window_ids = enumerate_recovery_window_ids(context_label);
    let recovery_window_ids = merged_cleanup_window_ids(managed_window_ids, &discovered_window_ids);
    restore_offscreen_and_uncloak_logged(&recovery_window_ids);

    // Uncloak only managed windows. The panic-grade `uncloak_all_visible_windows()`
    // sweep — which yanks every top-level sentinel-parked window on the desktop
    // back onto the primary monitor — is deliberately NOT called here. Transient
    // apply timeouts (e.g. from CPU pressure during a heavy rebuild) should not
    // drag off-workspace windows onto the active one. Panic hooks still call
    // `uncloak_all_visible_windows()` directly for real crash recovery.
    leopardwm_platform_win32::uncloak_all_managed_windows(managed_window_ids);
}

/// Visibility recovery for orderly quit.
///
/// Captures admission tokens for managed windows before stopping the mover or
/// enumerating the desktop. Known replaced managed handles are excluded from
/// both managed restore and unmanaged discovery. Uncloaking runs even if the
/// unmanaged pass fails early.
pub(crate) fn run_orderly_quit_visibility_recovery(
    managed_windows: &[(u64, Option<u64>)],
    stale_managed_ids: &[u64],
    context_label: &str,
) {
    use std::collections::HashSet;

    match leopardwm_platform_win32::restore_managed_windows_for_orderly_quit(managed_windows) {
        Ok(restored) if restored > 0 => {
            info!(
                "Restored or queued orderly-quit restoration for {} managed window(s)",
                restored
            );
        }
        Ok(_) => {}
        Err(e) => tracing::warn!("Orderly-quit managed window recovery failed: {}", e),
    }

    let excluded: HashSet<u64> = managed_windows
        .iter()
        .map(|&(id, _)| id)
        .chain(stale_managed_ids.iter().copied())
        .collect();
    let mut unmanaged_window_ids: Vec<u64> = enumerate_recovery_window_ids(context_label)
        .into_iter()
        .filter(|id| !excluded.contains(id))
        .collect();
    unmanaged_window_ids.sort_unstable();
    unmanaged_window_ids.dedup();

    restore_offscreen_and_uncloak_logged(&unmanaged_window_ids);
    leopardwm_platform_win32::dwm_uncloak_all();
}
