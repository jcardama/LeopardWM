//! LeopardWM IPC Protocol
//!
//! Shared types for daemon-CLI communication over Windows named pipes.

pub mod anchored_fs;
pub mod bounded_log;
pub mod config_template;
pub mod diagnostic_snapshot;
pub mod hotkeys;
pub mod log_text;
pub mod workspace_state;

pub use workspace_state::{WorkspaceStateRecord, WorkspaceStateSnapshot};

use serde::{Deserialize, Serialize};

fn default_active_workspace() -> u8 {
    1
}

/// Named pipe path for IPC communication.
pub const PIPE_NAME: &str = r"\\.\pipe\leopardwm";
const MAX_PIPE_SCOPE_SEGMENT_LEN: usize = 64;

/// IPC protocol version for lightweight compatibility checks.
///
/// History:
/// - v1: initial (workspace ops, focus ops, queries, pub/sub Subscribe).
/// - v2: tabbed columns — `ColumnSummary.mode` extension on `LayoutChanged`,
///   new `ToggleTabbed` and `SetActiveTab` commands. Wire is additive;
///   subscribers using `serde(default)` parse v1 payloads cleanly.
/// - v3: effective hotkey query — `QueryHotkeys`, `HotkeyList`, and the
///   associated binding/diagnostic records.
/// - v4: complete workspace-state snapshots and monitor-targeted
///   workspace switching. `ReleaseAllWindows` and `ToggleIgnore` are
///   additive and retain v4 compatibility. Multi-row commands and optional row
///   fields and the recording command/response are also additive v4 extensions.
pub const IPC_PROTOCOL_VERSION: u32 = 4;
/// Minimum protocol version this crate supports.
pub const IPC_MIN_SUPPORTED_PROTOCOL_VERSION: u32 = 1;

/// Maximum IPC message size (64 KiB). Messages larger than this are rejected.
pub const MAX_IPC_MESSAGE_SIZE: usize = 64 * 1024;

fn sanitize_pipe_scope_segment(scope: &str) -> String {
    let mut sanitized = String::with_capacity(scope.len());
    for ch in scope.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' || ch == '.' {
            sanitized.push(ch.to_ascii_lowercase());
        } else {
            sanitized.push('_');
        }
        if sanitized.len() >= MAX_PIPE_SCOPE_SEGMENT_LEN {
            break;
        }
    }
    sanitized.trim_matches('_').to_string()
}

/// Log directory: `%LOCALAPPDATA%\leopardwm\logs`, falling back to `leopardwm\logs`
/// under the temp directory.
pub fn log_dir() -> std::path::PathBuf {
    directories::BaseDirs::new()
        .map(|d| d.data_local_dir().join("leopardwm").join("logs"))
        .unwrap_or_else(|| std::env::temp_dir().join("leopardwm").join("logs"))
}

/// Diagnostic snapshot directory alongside [`log_dir`].
pub fn diagnostics_dir() -> std::path::PathBuf {
    leopardwm_data_dir("diagnostics")
}

/// Debug recording directory alongside [`log_dir`]. Recordings are not redacted,
/// so they stay out of [`diagnostics_dir`], which Settings opens for attaching.
pub fn recordings_dir() -> std::path::PathBuf {
    leopardwm_data_dir("recordings")
}

fn leopardwm_data_dir(name: &str) -> std::path::PathBuf {
    directories::BaseDirs::new()
        .map(|d| d.data_local_dir().join("leopardwm").join(name))
        .unwrap_or_else(|| std::env::temp_dir().join("leopardwm").join(name))
}

/// Dedicated opt-in gesture diagnostic capture file inside [`log_dir`].
/// Written only when `[gestures] diagnostic_capture_secs` is non-zero at
/// daemon startup. Default-off does not create or truncate this file.
pub const GESTURE_CAPTURE_LOG_FILE: &str = "leopardwm-gesture-capture.log";

/// Build a user-scoped pipe name from an arbitrary user/domain scope string.
pub fn scoped_pipe_name_for_user(scope: &str) -> String {
    let segment = sanitize_pipe_scope_segment(scope);
    if segment.is_empty() {
        PIPE_NAME.to_string()
    } else {
        format!("{PIPE_NAME}_{segment}")
    }
}

/// Preferred pipe name for this process/user with legacy fallback available.
///
/// Resolution order:
/// 1. `LEOPARDWM_PIPE_SCOPE` environment override
/// 2. `USERDOMAIN\\USERNAME`
/// 3. legacy global `PIPE_NAME`
pub fn preferred_pipe_name() -> String {
    if let Ok(scope) = std::env::var("LEOPARDWM_PIPE_SCOPE") {
        let scoped = scoped_pipe_name_for_user(&scope);
        if scoped != PIPE_NAME {
            return scoped;
        }
    }

    let domain = std::env::var("USERDOMAIN").ok();
    let user = std::env::var("USERNAME").ok();
    match (domain, user) {
        (Some(domain), Some(user)) if !domain.trim().is_empty() && !user.trim().is_empty() => {
            scoped_pipe_name_for_user(&format!("{domain}\\{user}"))
        }
        _ => PIPE_NAME.to_string(),
    }
}

/// Candidate pipe names in preference order with legacy compatibility fallback.
pub fn pipe_name_candidates() -> Vec<String> {
    let preferred = preferred_pipe_name();
    if preferred == PIPE_NAME {
        vec![preferred]
    } else {
        vec![preferred, PIPE_NAME.to_string()]
    }
}

/// Whether a remote protocol version is supported by this crate.
pub fn is_protocol_version_supported(version: u32) -> bool {
    (IPC_MIN_SUPPORTED_PROTOCOL_VERSION..=IPC_PROTOCOL_VERSION).contains(&version)
}

/// Rectangle for IPC serialization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl IpcRect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

/// Detailed information about a window for IPC queries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowInfo {
    /// The window handle as a unique identifier.
    pub window_id: u64,
    /// The window's current title.
    pub title: String,
    /// The window's class name.
    pub class_name: String,
    /// The process ID that owns this window.
    pub process_id: u32,
    /// The executable name (e.g., "notepad.exe").
    pub executable: String,
    /// The window's current rectangle (position and size).
    pub rect: IpcRect,
    /// The row index (0-based) in a multi-row workspace, None if floating or single-row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub row_index: Option<usize>,
    /// The column index if tiled, None if floating.
    pub column_index: Option<usize>,
    /// The window index within its column, None if floating.
    pub window_index: Option<usize>,
    /// The monitor ID this window is on.
    pub monitor_id: i64,
    /// Whether this window is floating (not tiled).
    pub is_floating: bool,
    /// Whether this window currently has focus.
    pub is_focused: bool,
}

/// One catalog action and its effective, executable keyboard bindings.
///
/// Records are returned in [`hotkeys::hotkey_catalog`] order. Bindings within
/// a record are sorted for deterministic consumers such as manifest exporters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBindingInfo {
    /// Stable action identifier used by LeopardWM configuration.
    pub action_id: String,
    /// Human-readable action label.
    pub label: String,
    /// Display section used by settings and shortcut guides.
    pub group: String,
    /// Valid configured chords that execute this action.
    pub bindings: Vec<String>,
    /// Whether at least one valid configured chord executes this action.
    pub enabled: bool,
}

/// A hotkey configuration entry that could not become an executable binding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyIssue {
    /// Original chord spelling in the loaded configuration.
    pub binding: String,
    /// Action identifier as present in the loaded configuration, before query
    /// normalization. Config-file migrations may already have renamed it.
    pub action_id: String,
    /// Human-readable validation failure.
    pub message: String,
}

/// Event kinds accepted by the `Subscribe` filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    /// Workspace switches (`WorkspaceChanged`).
    Workspace,
    /// Focused window changes (`FocusedWindowChanged`).
    FocusedWindow,
    /// Layout structure changes (`LayoutChanged`). Also fires once on
    /// subscribe as part of the initial snapshot.
    Layout,
    /// Configuration reloads (`ConfigReloaded`).
    Config,
    /// Periodic liveness heartbeats (`Heartbeat`). Subscribers receive
    /// one every 30s of silence so they can detect dead daemon pipes.
    Heartbeat,
    /// Complete multi-monitor workspace-state snapshots.
    WorkspaceState,
}

impl EventKind {
    /// All event kinds known to this protocol version.
    pub fn all() -> std::collections::BTreeSet<EventKind> {
        let mut kinds = Self::legacy_default();
        kinds.insert(EventKind::WorkspaceState);
        kinds
    }

    /// Event kinds delivered for an empty legacy subscription filter.
    pub fn legacy_default() -> std::collections::BTreeSet<EventKind> {
        [
            EventKind::Workspace,
            EventKind::FocusedWindow,
            EventKind::Layout,
            EventKind::Config,
            EventKind::Heartbeat,
        ]
        .into_iter()
        .collect()
    }
}

/// Display mode for a column in a `LayoutChanged` event payload.
///
/// Mirrors `core_layout::ColumnMode`. Vertical (default) renders all
/// non-minimized windows stacked top-to-bottom. Tabbed renders only the
/// window at `active_idx` filling the column rect; bars should render a
/// tab strip listing all `window_ids`.
///
/// Wire: tagged `{"type": "vertical"}` or `{"type": "tabbed", "active_idx": N}`.
/// `#[serde(default)]` on the parent `ColumnSummary.mode` field means v1
/// payloads (no `mode` key) deserialize as `Vertical`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ColumnSummaryMode {
    #[default]
    Vertical,
    Tabbed {
        active_idx: usize,
    },
}

/// One column entry in a `LayoutChanged` event payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnSummary {
    /// Window IDs in the column, top to bottom (or tab order, in Tabbed mode).
    pub window_ids: Vec<u64>,
    /// Column width in pixels (intrinsic strip width, monitor-independent).
    pub width_px: i32,
    /// Per-window height weights parallel to `window_ids`, summing to ~1.0;
    /// empty means equal distribution, and Tabbed mode ignores them.
    #[serde(default)]
    pub height_weights: Vec<f64>,
    /// Column display mode; defaults to `Vertical` when absent from v1 payloads.
    #[serde(default)]
    pub mode: ColumnSummaryMode,
}

/// One row entry in a `LayoutChanged` or `WorkspaceState` payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RowSummary {
    /// Columns in the row, left to right.
    #[serde(default)]
    pub columns: Vec<ColumnSummary>,
    /// Index of the focused column in this row, or `None` if no column is focused.
    #[serde(default)]
    pub focused_column: Option<usize>,
    /// Scroll offset of this row's strip.
    #[serde(default)]
    pub scroll_offset: f64,
}

/// Newline-delimited JSON events after `IpcResponse::Subscribed`; subsequent frames
/// use `IpcEvent`'s `type` tag rather than `IpcResponse`'s `status` tag.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcEvent {
    /// The active workspace on a monitor changed.
    WorkspaceChanged {
        /// Monitor ID where the workspace switch happened.
        monitor: i64,
        /// Previous workspace index (0-based; CLI displays 1-based).
        old_index: u8,
        /// New workspace index (0-based).
        new_index: u8,
        /// Display name of the new workspace, or `None` if unnamed.
        #[serde(default)]
        name: Option<String>,
    },
    /// The focused window changed (or was cleared). Title/class/exec
    /// fields are best-effort enrichment and may be `None` if the window
    /// died between the focus event and the lookup.
    FocusedWindowChanged {
        /// Monitor ID of the focused window (or where focus was last seen).
        monitor: i64,
        /// HWND of the focused window, or `None` if focus was cleared.
        hwnd: Option<u64>,
        /// Window title, if obtainable.
        title: Option<String>,
        /// Window class name, if obtainable.
        class_name: Option<String>,
        /// Executable file name such as `notepad.exe`; empty when it cannot be read.
        executable: Option<String>,
    },
    /// Structurally distinct settled layout for the focused workspace,
    /// including columns so clients need no follow-up query.
    LayoutChanged {
        /// Monitor ID whose layout settled.
        monitor: i64,
        /// Workspace index that settled.
        workspace_index: u8,
        /// Index of the focused column, or `None` if no column is focused.
        focused_column: Option<usize>,
        /// Columns in left-to-right order (in the focused row).
        columns: Vec<ColumnSummary>,
        /// Index of the focused row (0-based). An additive v4 extension.
        #[serde(default)]
        focused_row: usize,
        /// All rows in the workspace. An additive v4 extension.
        #[serde(default)]
        rows: Vec<RowSummary>,
    },
    /// Start of an atomic workspace-state snapshot transaction.
    WorkspaceSnapshotBegin {
        /// Protocol version used by this snapshot transaction.
        protocol_version: u32,
        /// Opaque daemon-instance identifier.
        session_id: String,
        /// Monotonic semantic-state revision.
        revision: u64,
        /// Device name of the globally focused monitor, if known.
        focused_monitor_device_name: Option<String>,
    },
    /// A contiguous group of records within a workspace-state snapshot.
    WorkspaceSnapshotChunk {
        /// Revision shared with the enclosing begin/end frames.
        revision: u64,
        /// Contiguous state records in deterministic snapshot order.
        records: Vec<WorkspaceStateRecord>,
    },
    /// Successful end of a workspace-state snapshot transaction.
    WorkspaceSnapshotEnd {
        /// Revision shared with the preceding begin/chunk frames.
        revision: u64,
    },
    /// Workspace-state snapshot generation failed.
    WorkspaceSnapshotError {
        /// Bounded description of the encoding failure.
        message: String,
    },
    /// `lwm reload` completed (config reread, rules recompiled, layout reapplied).
    ConfigReloaded,
    /// Periodic liveness signal. Sent after ~30s of silence on a stream
    /// so clients can detect dead daemon pipes via missing heartbeats.
    Heartbeat {
        /// Seconds since this subscription stream started.
        uptime_seconds: u64,
    },
    /// The daemon's broadcast buffer overflowed for this subscriber and
    /// some events were dropped. Recommended recovery: reconnect with a
    /// fresh `Subscribe` to receive a new snapshot.
    Lagged {
        /// Number of events the broadcast layer dropped before delivery.
        skipped: u64,
    },
}

impl IpcEvent {
    /// Event kind used to filter this event against a subscriber's chosen set.
    pub fn kind(&self) -> EventKind {
        match self {
            IpcEvent::WorkspaceChanged { .. } => EventKind::Workspace,
            IpcEvent::FocusedWindowChanged { .. } => EventKind::FocusedWindow,
            IpcEvent::LayoutChanged { .. } => EventKind::Layout,
            IpcEvent::WorkspaceSnapshotBegin { .. }
            | IpcEvent::WorkspaceSnapshotChunk { .. }
            | IpcEvent::WorkspaceSnapshotEnd { .. }
            | IpcEvent::WorkspaceSnapshotError { .. } => EventKind::WorkspaceState,
            IpcEvent::ConfigReloaded => EventKind::Config,
            IpcEvent::Heartbeat { .. } => EventKind::Heartbeat,
            // Lagged bypasses subscription filters; this classification does not control
            // its delivery.
            IpcEvent::Lagged { .. } => EventKind::Heartbeat,
        }
    }
}

/// Recording operation for the additive v4 recording command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecordAction {
    Start,
    Stop,
    Status,
}

/// Commands that can be sent from the CLI to the daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcCommand {
    /// Control a temporary debug recording.
    Record {
        action: RecordAction,
        #[serde(default)]
        timeout_secs: Option<u64>,
    },
    /// Focus the column to the left.
    FocusLeft,
    /// Focus the column to the right.
    FocusRight,
    /// Focus the window above (in stacked columns).
    FocusUp,
    /// Focus the window below (in stacked columns).
    FocusDown,
    /// Focus the next window in linear order (across columns).
    FocusNext,
    /// Focus the previous window in linear order (across columns).
    FocusPrev,
    /// Focus the first (leftmost) column of the strip.
    FocusStart,
    /// Focus the last (rightmost) column of the strip.
    FocusEnd,
    /// Focus a floating window on the current workspace.
    FocusFloating,
    /// Focus the tiled layer on the current workspace.
    FocusTiling,
    /// Switch focus between the floating and tiled layers.
    SwitchFocusFloatingTiling,
    /// Focus the row above. An additive v4 extension.
    FocusRowUp,
    /// Focus the row below. An additive v4 extension.
    FocusRowDown,
    /// Focus a specific row by 0-based index (0..4). An additive v4 extension.
    FocusRow { index: usize },

    /// Move the focused column left.
    MoveColumnLeft,
    /// Move the focused column right.
    MoveColumnRight,
    /// Move the focused column to the start (leftmost) of the strip.
    MoveColumnToStart,
    /// Move the focused column to the end (rightmost) of the strip.
    MoveColumnToEnd,

    /// Move the focused window to the column on the left.
    MoveWindowLeft,
    /// Move the focused window to the column on the right.
    MoveWindowRight,
    /// Expel the focused window to a new column on the left.
    ExpelToLeft,
    /// Expel the focused window to a new column on the right.
    ExpelToRight,
    /// Pull the top window of the column to the left into the focused column.
    ConsumeFromLeft,
    /// Pull the top window of the column to the right into the focused column.
    ConsumeFromRight,
    /// Move the focused window up within the column.
    MoveWindowUp,
    /// Move the focused window down within the column.
    MoveWindowDown,
    /// Move the focused window to the row above. An additive v4 extension.
    MoveWindowToRowUp,
    /// Move the focused window to the row below. An additive v4 extension.
    MoveWindowToRowDown,

    /// Focus the monitor to the left.
    FocusMonitorLeft,
    /// Focus the monitor to the right.
    FocusMonitorRight,
    /// Focus the monitor above.
    FocusMonitorUp,
    /// Focus the monitor below.
    FocusMonitorDown,
    /// Focus the next monitor in position order, wrapping around. An additive v4 extension.
    FocusMonitorNext,
    /// Move the focused window to the monitor on the left.
    MoveWindowToMonitorLeft,
    /// Move the focused window to the monitor on the right.
    MoveWindowToMonitorRight,
    /// Move the focused window to the monitor above.
    MoveWindowToMonitorUp,
    /// Move the focused window to the monitor below.
    MoveWindowToMonitorDown,

    /// Resize the focused column.
    Resize {
        /// Width delta in pixels (positive to grow, negative to shrink).
        delta: i32,
    },

    /// Nudge the focused window left by the configured step.
    NudgeLeft,
    /// Nudge the focused window right by the configured step.
    NudgeRight,

    /// Scroll the viewport.
    Scroll {
        /// Scroll delta (positive = right, negative = left).
        delta: f64,
    },

    /// Query the current focused workspace layout.
    QueryWorkspace,
    /// Query the complete multi-monitor workspace state as snapshot frames.
    QueryWorkspaceState,
    /// Query the focused window.
    QueryFocused,
    /// Query the effective hotkey catalog and configuration diagnostics.
    QueryHotkeys,

    /// Re-enumerate windows and add new ones.
    Refresh,
    /// Apply the current layout to windows.
    Apply,
    /// Reload configuration from file.
    Reload,
    /// Stop the daemon.
    Stop,
    /// Emergency recovery command to revert managed windows to a safe state.
    PanicRevert,
    /// Toggle paused state for tiling operations.
    TogglePause,
    /// Pause tiling and cascade every managed window without removing membership.
    ReleaseAllWindows,
    /// Toggle session-only ignore for the actual OS foreground window.
    ToggleIgnore,
    /// Toggle the swap-chain ghost-animation feature at runtime.
    /// `None` queries current state; `Some(b)` sets it. Returns
    /// `BoolValue` with the new (or current) state.
    SetGhostAnimation { enabled: Option<bool> },

    /// Query detailed information about all managed windows.
    QueryAllWindows,

    /// Close the focused window.
    CloseWindow,
    /// Toggle floating state for the focused window.
    ToggleFloating,
    /// Float the focused window if it is tiled.
    Float,
    /// Tile the focused window if it is floating.
    Tile,
    /// Toggle fullscreen for the focused window.
    ToggleFullscreen,
    /// Designate the focused window as the scratchpad and hide it.
    ScratchpadStash,
    /// Show the scratchpad window (floating, centered) if hidden, or hide
    /// it if shown.
    ScratchpadToggle,
    /// Toggle "sticky" (pinned visible on every workspace) for the focused
    /// window.
    ToggleSticky,
    /// Toggle where new windows open: their own new column or stacked into
    /// the focused column.
    ToggleNewWindowPlacement,
    /// Set the focused column width as a fraction of the viewport.
    SetColumnWidth {
        /// Fraction of viewport width (e.g., 0.333, 0.5, 0.667).
        fraction: f64,
    },
    /// Center the focused column in the viewport.
    CenterColumn,
    /// Align the focused column with the left edge.
    AlignColumnLeft,
    /// Align the focused column with the right edge.
    AlignColumnRight,
    /// Toggle the focused column to fill the viewport width.
    MaximizeColumn,
    /// Equalize all column widths.
    EqualizeColumnWidths,
    /// Cycle focused column width through presets, wrapping at the end.
    CycleWidth,
    /// Cycle focused column width up through presets.
    CycleWidthUp,
    /// Cycle focused column width down through presets.
    CycleWidthDown,
    /// Cycle focused window height through presets, wrapping at the end.
    CycleHeight,
    /// Cycle focused window height up through presets.
    CycleHeightUp,
    /// Cycle focused window height down through presets.
    CycleHeightDown,
    /// Equalize height weights in the focused column.
    EqualizeColumnHeights,
    /// Query daemon status information.
    QueryStatus,
    /// Health check — returns uptime, window count, and error count.
    HealthCheck,
    /// Write a diagnostic snapshot, an additive v4 command.
    WriteDiagnosticSnapshot {
        #[serde(default)]
        requester_version: String,
        #[serde(default)]
        requester_integrity: Option<u32>,
    },

    /// Switch to workspace N (1-9) on the focused monitor.
    SwitchWorkspace {
        /// Workspace number (1-9).
        index: u8,
    },
    /// Switch to workspace N (1-9) on the explicitly named monitor.
    SwitchWorkspaceOnMonitor {
        /// Current Win32 display device name (for example `\\.\DISPLAY2`).
        monitor_device_name: String,
        /// Workspace number (1-9).
        index: u8,
    },
    /// Move the focused window to workspace N (1-9) on the focused monitor.
    MoveToWorkspace {
        /// Workspace number (1-9).
        index: u8,
    },
    /// Switch to the previous workspace (cycles 1 → 9 on wrap).
    WorkspacePrev,
    /// Switch to the next workspace (cycles 9 → 1 on wrap).
    WorkspaceNext,
    /// Switch to the last active workspace on the focused monitor.
    WorkspaceLast,
    /// Move the focused window to the previous workspace (cycles 1 → 9 on wrap).
    MoveToWorkspacePrev,
    /// Move the focused window to the next workspace (cycles 9 → 1 on wrap).
    MoveToWorkspaceNext,
    /// Toggle the workspace overview overlay (a map of the focused
    /// monitor's non-empty workspaces).
    ToggleOverview,

    /// Query whether the daemon is configured to auto-start with Windows.
    GetAutoStart,
    /// Enable or disable auto-start with Windows (writes the HKCU Run key).
    SetAutoStart {
        /// Whether auto-start should be enabled.
        enabled: bool,
    },

    /// Switch the connection into stream mode and start receiving
    /// `IpcEvent` frames as state changes occur. After the daemon
    /// responds with `IpcResponse::Subscribed`, the pipe stays open and
    /// each subsequent frame is an `IpcEvent` (not an `IpcResponse`). The
    /// pipe cannot be used for further commands; clients open a second
    /// pipe for ad-hoc queries while subscribed.
    Subscribe {
        /// Event kinds to receive. An empty set expands to `EventKind::legacy_default()`.
        events: std::collections::BTreeSet<EventKind>,
    },

    /// Toggle the focused column between Vertical (stacked) and Tabbed
    /// display modes. Entering Tabbed seeds `active_idx` with the focused
    /// window. No-op if the focused column has fewer than 2 windows.
    /// Added in protocol v2.
    ToggleTabbed,

    /// Set a Tabbed column's active_idx; also update focused_window_in_column when that column
    /// is focused to preserve focus invariants (protocol v2).
    SetActiveTab {
        /// Column index (0-based).
        column: usize,
        /// Tab index within the column (0-based).
        tab: usize,
    },
}

/// Why a window was left unmanaged at admission.
///
/// Unknown covers missing metadata and any future reason a newer daemon may
/// send; clients must not treat it as higher-integrity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ElevationBlockReason {
    HigherIntegrity,
    Protected,
    #[default]
    Unknown,
}

impl Serialize for ElevationBlockReason {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(match self {
            Self::HigherIntegrity => "higher_integrity",
            Self::Protected => "protected",
            Self::Unknown => "unknown",
        })
    }
}

impl<'de> Deserialize<'de> for ElevationBlockReason {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(match value.as_str() {
            "higher_integrity" => Self::HigherIntegrity,
            "protected" => Self::Protected,
            _ => Self::Unknown,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DaemonLogStatus {
    Writing {
        path: String,
    },
    OpenFailed {
        path: String,
        error: String,
    },
    WriteFailed {
        path: String,
        error: String,
    },
    #[serde(other)]
    Unknown,
}

/// Status of native three-finger swipe detection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum NativeSwipeStatus {
    /// Native Raw Input is not enabled.
    Off,
    /// The Raw Input backend registered; this does not guarantee device support.
    Active,
    /// Native swipes were requested but could not be activated.
    Inactive { reason: String },
    /// The daemon reported a state this client does not recognize.
    #[serde(other)]
    Unknown,
}

/// Applied motion policy inputs and resulting reduced-motion state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MotionStatus {
    /// Windows animation effects setting as last applied by the daemon.
    pub windows_animations_enabled: bool,
    /// Whether the system is on battery power or power saver mode.
    pub on_battery_or_saver: bool,
    /// Configured `animation.reduce_motion_on_battery` preference.
    pub reduce_motion_on_battery: bool,
    /// Resulting effective reduced-motion flag.
    pub reduced: bool,
}

/// Admission-time snapshot of a privilege-blocked window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElevationBlockedWindow {
    pub hwnd: u64,
    pub title: String,
    #[serde(default)]
    pub reason: ElevationBlockReason,
}

/// Daemon-lifetime window operation counts. Categories can overlap within one call.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowOpCounts {
    pub raw_api_calls: u64,
    pub move_resize: u64,
    pub z_order: u64,
    pub style: u64,
    pub show_hide: u64,
    pub cloak: u64,
    pub focus_activate: u64,
    pub cross_process_msgs: u64,
    pub window_props: u64,
}

impl WindowOpCounts {
    pub fn primary_ops(&self) -> u64 {
        self.move_resize + self.z_order + self.style + self.show_hide + self.cloak
    }

    pub fn primary_ops_per_minute(&self, uptime_seconds: u64) -> Option<f64> {
        (uptime_seconds != 0).then(|| self.primary_ops() as f64 * 60.0 / uptime_seconds as f64)
    }

    /// Calls counted once, including messages and property calls (not in `raw_api_calls`).
    pub fn total_calls(&self) -> u64 {
        self.raw_api_calls + self.cross_process_msgs + self.window_props
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowOpSite {
    pub site: String,
    pub api: String,
    pub counts: WindowOpCounts,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowOpsReport {
    pub foreign: WindowOpCounts,
    pub own_process: WindowOpCounts,
    pub invalid_hwnd_calls: u64,
    pub defer_batch_commits: u64,
    pub shell_taskbar_ops: u64,
    pub dwm_thumbnail_ops: u64,
    pub snapshot_captures: u64,
    /// At most ten foreign site/API pairs, ranked by descending call count.
    pub top_foreign_sites: Vec<WindowOpSite>,
}

/// Responses from the daemon to the CLI.
#[expect(
    clippy::large_enum_variant,
    reason = "HealthInfo carries inline window operation counter sets"
)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum IpcResponse {
    /// Current recording state and most recent recording path.
    Recording {
        #[serde(default)]
        active: Option<bool>,
        #[serde(default)]
        path: Option<String>,
    },
    /// Command executed successfully.
    Ok,
    /// Command failed with an error.
    Error {
        /// Error message describing what went wrong.
        message: String,
    },
    /// Apply was accepted but its recovery landing remains pending.
    ApplyPending {
        /// Message describing the pending recovery landing.
        message: String,
    },
    /// Workspace state query response.
    WorkspaceState {
        /// Number of columns in the workspace.
        columns: usize,
        /// Total number of windows.
        windows: usize,
        /// Index of the currently focused column.
        focused_column: usize,
        /// Index of the focused window within its column.
        focused_window: usize,
        /// Current scroll offset.
        scroll_offset: f64,
        /// Total width of all columns.
        total_width: i32,
        /// Active workspace number (1-based).
        #[serde(default = "default_active_workspace")]
        active_workspace: u8,
        /// Display name of the active workspace, or `None` if unnamed.
        #[serde(default)]
        active_workspace_name: Option<String>,
        /// Index of the focused row (0-based). An additive v4 extension.
        #[serde(default)]
        focused_row: usize,
        /// All rows in the workspace. An additive v4 extension.
        #[serde(default)]
        rows: Vec<RowSummary>,
    },
    /// Focused window query response.
    FocusedWindow {
        /// Window ID of the focused window, if any.
        window_id: Option<u64>,
        /// Row index of the focused tiled window in a multi-row workspace (0-based).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        row_index: Option<usize>,
        /// Column index of the focused tiled window. When `is_floating` is
        /// true, this still refers to the tiled focus, not `window_id`.
        column_index: usize,
        /// Window index within the column of the focused tiled window. When
        /// `is_floating` is true, this still refers to the tiled focus.
        window_index: usize,
        /// Whether `window_id` is a floating window.
        #[serde(default)]
        is_floating: bool,
    },

    /// Response containing information about all windows.
    WindowList {
        /// List of all managed windows.
        windows: Vec<WindowInfo>,
    },

    /// Response containing detailed info about the focused window.
    FocusedWindowInfo {
        /// The focused window's info, if any.
        window: Option<WindowInfo>,
    },

    /// Effective configured hotkeys plus non-executable config entries.
    HotkeyList {
        /// Every bindable action in catalog display order.
        hotkeys: Vec<HotkeyBindingInfo>,
        /// Modifier chord required for mouse-wheel workspace scrolling.
        scroll_modifier: String,
        /// Invalid entries, duplicate physical chords, and F-key modifier
        /// conflicts, sorted stably.
        issues: Vec<HotkeyIssue>,
    },

    /// The diagnostic snapshot was written at this path.
    DiagnosticSnapshotWritten { path: String },
    /// Daemon status information.
    StatusInfo {
        /// Daemon version.
        version: String,
        /// Number of monitors.
        monitors: usize,
        /// Total managed windows across all workspaces.
        total_windows: usize,
        /// Daemon uptime in seconds.
        uptime_seconds: u64,
    },
    /// Auto-start state response.
    AutoStartState {
        /// Whether auto-start is currently enabled.
        enabled: bool,
    },
    /// Generic boolean state response (e.g., `SetGhostAnimation`).
    BoolValue {
        /// The state being reported.
        value: bool,
    },
    /// Acknowledgment for `IpcCommand::Subscribe`. After the client reads
    /// this response, it must switch its frame parser from `IpcResponse`
    /// to `IpcEvent` for all subsequent reads on this pipe.
    Subscribed {
        /// Echoed event-kind set the daemon will deliver (matches the
        /// requested set after defaulting and validation).
        events: std::collections::BTreeSet<EventKind>,
    },
    /// Acknowledgment for `IpcCommand::QueryWorkspaceState`. Snapshot event
    /// frames follow on the same connection before EOF.
    WorkspaceStateReady {
        /// Protocol version used by the following snapshot frames.
        protocol_version: u32,
    },
    /// Health check response.
    HealthInfo {
        /// Whether the daemon considers itself healthy.
        healthy: bool,
        /// Daemon uptime in seconds.
        uptime_seconds: u64,
        /// Total managed windows.
        total_windows: usize,
        /// Number of monitors detected.
        monitors: usize,
        /// Whether tiling is paused.
        paused: bool,
        /// Live DWM thumbnail registrations for the swap-chain ghost
        /// animation. Should be 0 at rest; a non-zero value while no
        /// animation is in flight indicates a handle leak.
        #[serde(default)]
        thumbnail_register_balance: i64,
        /// Windows skipped this session because Windows UIPI blocks the
        /// non-elevated daemon from managing them (higher-integrity/protected).
        /// `(hwnd, title)` per window — hwnd disambiguates duplicate titles.
        /// Empty in the normal case. Surfaced by `lwm doctor`.
        #[serde(default)]
        elevation_blocked_windows: Vec<(u64, String)>,
        /// Observed daemon process integrity RID, or `None` if unread/unavailable.
        /// Missing on older daemons; never a synthesized Medium fallback.
        #[serde(default)]
        daemon_integrity: Option<u32>,
        /// Admission-time blocked-window records. `None` means an older daemon
        /// omitted the field; `Some` (including empty) is the current snapshot.
        #[serde(default)]
        elevation_blocked_records: Option<Vec<ElevationBlockedWindow>>,
        /// Startup snapshot of native three-finger swipe status. `None` means
        /// an older daemon did not report this field.
        #[serde(default)]
        native_swipes: Option<NativeSwipeStatus>,
        /// File-log status, including the first observed write failure.
        /// None means an older daemon did not report this field.
        #[serde(default)]
        daemon_log: Option<DaemonLogStatus>,
        /// Unknown config key paths. `None` means an older daemon omitted this field.
        #[serde(default)]
        unknown_config_keys: Option<Vec<String>>,
        /// Process-lifetime window operation counts. Older daemons omit this field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window_ops: Option<WindowOpsReport>,
        /// Applied motion policy inputs and result. Older daemons omit this field.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        motion: Option<MotionStatus>,
    },
    /// Forward-compatibility fallback for newer daemon responses unknown to this client.
    #[serde(other)]
    Unknown,
}

impl IpcResponse {
    pub fn error(message: impl Into<String>) -> Self {
        Self::Error {
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod compatibility_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_command_serialization() {
        let cmd = IpcCommand::FocusLeft;
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("focus_left"));

        let cmd2: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn test_resize_command_serialization() {
        let cmd = IpcCommand::Resize { delta: -50 };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("resize"));
        assert!(json.contains("-50"));

        let cmd2: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn test_panic_revert_wire_name_is_stable() {
        let cmd = IpcCommand::PanicRevert;
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(json, r#"{"type":"panic_revert"}"#);

        let parsed: IpcCommand = serde_json::from_str(r#"{"type":"panic_revert"}"#).unwrap();
        assert_eq!(parsed, IpcCommand::PanicRevert);
    }

    #[test]
    fn test_toggle_ignore_wire_name_is_stable() {
        let cmd = IpcCommand::ToggleIgnore;
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(json, r#"{"type":"toggle_ignore"}"#);

        let parsed: IpcCommand = serde_json::from_str(r#"{"type":"toggle_ignore"}"#).unwrap();
        assert_eq!(parsed, IpcCommand::ToggleIgnore);
    }

    #[test]
    fn test_response_serialization() {
        let resp = IpcResponse::Ok;
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("ok"));

        let resp2: IpcResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(resp, resp2);
    }

    #[test]
    fn test_workspace_state_serialization() {
        let resp = IpcResponse::WorkspaceState {
            columns: 3,
            windows: 5,
            focused_column: 1,
            focused_window: 0,
            scroll_offset: 100.5,
            total_width: 2400,
            active_workspace: 1,
            active_workspace_name: None,
            focused_row: 0,
            rows: vec![],
        };
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("workspace_state"));
        assert!(json.contains("\"columns\":3"));

        let resp2: IpcResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(resp, resp2);
    }

    #[test]
    fn test_error_response() {
        let resp = IpcResponse::error("Something went wrong");
        if let IpcResponse::Error { message } = resp {
            assert_eq!(message, "Something went wrong");
        } else {
            panic!("Expected Error response");
        }
    }

    #[test]
    fn test_apply_pending_response_roundtrip() {
        let response = IpcResponse::ApplyPending {
            message: "Recovery placement is still pending".to_string(),
        };
        let json = serde_json::to_string(&response).unwrap();
        assert_eq!(
            json,
            r#"{"status":"apply_pending","message":"Recovery placement is still pending"}"#
        );
        assert_eq!(
            serde_json::from_str::<IpcResponse>(&json).unwrap(),
            response
        );
    }

    #[derive(Debug, Deserialize, PartialEq)]
    #[serde(tag = "status", rename_all = "snake_case")]
    enum LegacyIpcResponse {
        Ok,
        Error {
            message: String,
        },
        #[serde(other)]
        Unknown,
    }

    #[test]
    fn test_legacy_response_decoder_maps_apply_pending_to_unknown() {
        let response = IpcResponse::ApplyPending {
            message: "Recovery placement is still pending".to_string(),
        };
        let json = serde_json::to_string(&response).unwrap();
        assert_eq!(
            serde_json::from_str::<LegacyIpcResponse>(&json).unwrap(),
            LegacyIpcResponse::Unknown
        );
    }

    #[test]
    fn test_legacy_response_decoder_preserves_ok_and_error() {
        assert_eq!(
            serde_json::from_str::<LegacyIpcResponse>(
                &serde_json::to_string(&IpcResponse::Ok).unwrap()
            )
            .unwrap(),
            LegacyIpcResponse::Ok
        );
        assert_eq!(
            serde_json::from_str::<LegacyIpcResponse>(
                &serde_json::to_string(&IpcResponse::error("Test error")).unwrap()
            )
            .unwrap(),
            LegacyIpcResponse::Error {
                message: "Test error".to_string(),
            }
        );
    }

    #[test]
    fn test_all_command_types_roundtrip() {
        let commands = vec![
            IpcCommand::FocusLeft,
            IpcCommand::FocusRight,
            IpcCommand::FocusUp,
            IpcCommand::FocusDown,
            IpcCommand::FocusFloating,
            IpcCommand::FocusTiling,
            IpcCommand::SwitchFocusFloatingTiling,
            IpcCommand::FocusRowUp,
            IpcCommand::FocusRowDown,
            IpcCommand::FocusRow { index: 2 },
            IpcCommand::MoveColumnLeft,
            IpcCommand::MoveColumnRight,
            IpcCommand::MoveWindowLeft,
            IpcCommand::MoveWindowRight,
            IpcCommand::ExpelToLeft,
            IpcCommand::ExpelToRight,
            IpcCommand::ConsumeFromLeft,
            IpcCommand::ConsumeFromRight,
            IpcCommand::MoveWindowUp,
            IpcCommand::MoveWindowDown,
            IpcCommand::MoveWindowToRowUp,
            IpcCommand::MoveWindowToRowDown,
            IpcCommand::FocusMonitorLeft,
            IpcCommand::FocusMonitorRight,
            IpcCommand::FocusMonitorNext,
            IpcCommand::MoveWindowToMonitorLeft,
            IpcCommand::MoveWindowToMonitorRight,
            IpcCommand::Resize { delta: 100 },
            IpcCommand::Resize { delta: -50 },
            IpcCommand::Scroll { delta: 150.5 },
            IpcCommand::Scroll { delta: -75.0 },
            IpcCommand::QueryWorkspace,
            IpcCommand::QueryFocused,
            IpcCommand::QueryAllWindows,
            IpcCommand::Refresh,
            IpcCommand::Apply,
            IpcCommand::Reload,
            IpcCommand::Stop,
            IpcCommand::PanicRevert,
            IpcCommand::TogglePause,
            IpcCommand::ReleaseAllWindows,
            IpcCommand::ToggleIgnore,
            IpcCommand::CloseWindow,
            IpcCommand::ToggleFloating,
            IpcCommand::Float,
            IpcCommand::Tile,
            IpcCommand::ToggleFullscreen,
            IpcCommand::ScratchpadStash,
            IpcCommand::ScratchpadToggle,
            IpcCommand::ToggleSticky,
            IpcCommand::ToggleOverview,
            IpcCommand::ToggleNewWindowPlacement,
            IpcCommand::SetColumnWidth { fraction: 0.5 },
            IpcCommand::SetColumnWidth { fraction: 0.333 },
            IpcCommand::EqualizeColumnWidths,
            IpcCommand::CycleWidth,
            IpcCommand::CycleHeight,
            IpcCommand::CycleWidthUp,
            IpcCommand::CycleWidthDown,
            IpcCommand::CycleHeightUp,
            IpcCommand::CycleHeightDown,
            IpcCommand::EqualizeColumnHeights,
            IpcCommand::QueryStatus,
            IpcCommand::HealthCheck,
            IpcCommand::WriteDiagnosticSnapshot {
                requester_version: "1".into(),
                requester_integrity: Some(0x2000),
            },
            IpcCommand::MaximizeColumn,
            IpcCommand::SwitchWorkspace { index: 1 },
            IpcCommand::SwitchWorkspace { index: 9 },
            IpcCommand::WorkspaceLast,
            IpcCommand::MoveToWorkspace { index: 1 },
            IpcCommand::MoveToWorkspace { index: 5 },
        ];

        for cmd in commands {
            let json = serde_json::to_string(&cmd).expect("Failed to serialize command");
            let roundtrip: IpcCommand =
                serde_json::from_str(&json).expect("Failed to deserialize command");
            assert_eq!(cmd, roundtrip, "Roundtrip failed for {:?}", cmd);
        }
    }

    #[test]
    fn test_all_response_types_roundtrip() {
        let responses = vec![
            IpcResponse::Ok,
            IpcResponse::Error {
                message: "Test error".to_string(),
            },
            IpcResponse::ApplyPending {
                message: "Recovery placement is still pending".to_string(),
            },
            IpcResponse::DiagnosticSnapshotWritten {
                path: "snapshot.txt".into(),
            },
            IpcResponse::WorkspaceState {
                columns: 5,
                windows: 10,
                focused_column: 2,
                focused_window: 1,
                scroll_offset: 200.0,
                total_width: 4000,
                active_workspace: 1,
                active_workspace_name: None,
                focused_row: 1,
                rows: vec![RowSummary {
                    columns: vec![],
                    focused_column: None,
                    scroll_offset: 0.0,
                }],
            },
            IpcResponse::FocusedWindow {
                window_id: Some(12345),
                row_index: Some(1),
                column_index: 1,
                window_index: 0,
                is_floating: false,
            },
            IpcResponse::FocusedWindow {
                window_id: Some(67890),
                row_index: None,
                column_index: 1,
                window_index: 0,
                is_floating: true,
            },
            IpcResponse::FocusedWindow {
                window_id: None,
                row_index: None,
                column_index: 0,
                window_index: 0,
                is_floating: false,
            },
            IpcResponse::WindowList {
                windows: vec![WindowInfo {
                    window_id: 1,
                    title: "Test Window".to_string(),
                    class_name: "TestClass".to_string(),
                    process_id: 100,
                    executable: "test.exe".to_string(),
                    rect: IpcRect::new(0, 0, 800, 600),
                    row_index: Some(0),
                    column_index: Some(0),
                    window_index: Some(0),
                    monitor_id: 1,
                    is_floating: false,
                    is_focused: true,
                }],
            },
            IpcResponse::WindowList { windows: vec![] },
            IpcResponse::FocusedWindowInfo {
                window: Some(WindowInfo {
                    window_id: 42,
                    title: "Focused".to_string(),
                    class_name: "FocusedClass".to_string(),
                    process_id: 200,
                    executable: "focused.exe".to_string(),
                    rect: IpcRect::new(100, 100, 1024, 768),
                    row_index: Some(1),
                    column_index: Some(1),
                    window_index: Some(0),
                    monitor_id: 2,
                    is_floating: false,
                    is_focused: true,
                }),
            },
            IpcResponse::FocusedWindowInfo { window: None },
            IpcResponse::StatusInfo {
                version: "0.1.0".to_string(),
                monitors: 2,
                total_windows: 5,
                uptime_seconds: 3600,
            },
            IpcResponse::HealthInfo {
                healthy: true,
                uptime_seconds: 120,
                total_windows: 3,
                monitors: 1,
                paused: false,
                thumbnail_register_balance: 0,
                elevation_blocked_windows: vec![],
                daemon_integrity: None,
                elevation_blocked_records: Some(vec![]),
                native_swipes: None,
                daemon_log: Some(DaemonLogStatus::Writing {
                    path: "daemon.log".into(),
                }),
                unknown_config_keys: Some(vec!["layout.typo".into()]),
                window_ops: Some(WindowOpsReport {
                    foreign: WindowOpCounts {
                        raw_api_calls: 6,
                        move_resize: 4,
                        ..Default::default()
                    },
                    top_foreign_sites: vec![WindowOpSite {
                        site: "test::move".into(),
                        api: "SetWindowPos".into(),
                        counts: WindowOpCounts {
                            raw_api_calls: 4,
                            move_resize: 4,
                            ..Default::default()
                        },
                    }],
                    ..Default::default()
                }),
                motion: None,
            },
        ];

        for resp in responses {
            let json = serde_json::to_string(&resp).expect("Failed to serialize response");
            let roundtrip: IpcResponse =
                serde_json::from_str(&json).expect("Failed to deserialize response");
            assert_eq!(resp, roundtrip, "Roundtrip failed for {:?}", resp);
        }
    }

    #[test]
    fn test_query_all_windows_command() {
        let cmd = IpcCommand::QueryAllWindows;
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("query_all_windows"));

        let roundtrip: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, roundtrip);
    }

    #[test]
    fn test_window_list_response() {
        let resp = IpcResponse::WindowList {
            windows: vec![WindowInfo {
                window_id: 1,
                title: "Window 1".to_string(),
                class_name: "Class1".to_string(),
                process_id: 100,
                executable: "app.exe".to_string(),
                rect: IpcRect::new(0, 0, 800, 600),
                row_index: Some(0),
                column_index: Some(0),
                window_index: Some(0),
                monitor_id: 1,
                is_floating: false,
                is_focused: true,
            }],
        };

        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("window_list"));

        let roundtrip: IpcResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(resp, roundtrip);
    }

    #[test]
    fn test_invalid_json_handling() {
        let result: Result<IpcCommand, _> = serde_json::from_str("not valid json");
        assert!(result.is_err());

        let result: Result<IpcCommand, _> = serde_json::from_str("{\"type\": \"unknown_command\"}");
        assert!(result.is_err());

        let result: Result<IpcResponse, _> = serde_json::from_str("{\"status\": \"invalid\"}");
        assert!(matches!(result, Ok(IpcResponse::Unknown)));
    }

    #[test]
    fn test_pipe_name_format() {
        assert!(PIPE_NAME.starts_with(r"\\.\pipe\"));
        assert_eq!(PIPE_NAME, r"\\.\pipe\leopardwm");
    }

    #[test]
    fn test_log_dir_is_leopardwm_logs() {
        let dir = log_dir();
        assert!(dir.ends_with("logs"), "log dir ends with logs: {dir:?}");
        assert!(
            dir.to_string_lossy().contains("leopardwm"),
            "log dir is under a leopardwm folder: {dir:?}"
        );
    }

    #[test]
    fn test_scoped_pipe_name_for_user_sanitizes_and_scopes() {
        let scoped = scoped_pipe_name_for_user("ACME\\Alice Example!");
        assert!(scoped.starts_with(PIPE_NAME));
        assert_ne!(scoped, PIPE_NAME);
        assert!(scoped.ends_with("acme_alice_example"));
    }

    #[test]
    fn test_pipe_name_candidates_include_legacy_fallback() {
        let candidates = pipe_name_candidates();
        assert!(!candidates.is_empty());
        assert_eq!(candidates.last().unwrap(), PIPE_NAME);
    }

    #[test]
    fn test_protocol_version_helpers() {
        assert!(is_protocol_version_supported(IPC_PROTOCOL_VERSION));
        assert!(!is_protocol_version_supported(0));
        assert!(!is_protocol_version_supported(IPC_PROTOCOL_VERSION + 1));
    }

    #[test]
    fn test_max_message_size_is_64_kib() {
        assert_eq!(MAX_IPC_MESSAGE_SIZE, 64 * 1024);
    }

    #[test]
    fn test_subscribe_command_round_trip() {
        let mut events = std::collections::BTreeSet::new();
        events.insert(EventKind::Workspace);
        events.insert(EventKind::FocusedWindow);
        let cmd = IpcCommand::Subscribe { events };
        let json = serde_json::to_string(&cmd).unwrap();
        assert!(json.contains("subscribe"));
        assert!(json.contains("workspace"));
        assert!(json.contains("focused_window"));
        let cmd2: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn test_subscribed_response_round_trip() {
        let resp = IpcResponse::Subscribed {
            events: EventKind::all(),
        };
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("subscribed"));
        let resp2: IpcResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(resp, resp2);
    }

    #[test]
    fn test_event_workspace_changed_round_trip() {
        let ev = IpcEvent::WorkspaceChanged {
            monitor: 12345,
            old_index: 0,
            new_index: 4,
            name: None,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("workspace_changed"));
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);
    }

    #[test]
    fn test_event_focused_window_changed_round_trip() {
        let ev = IpcEvent::FocusedWindowChanged {
            monitor: 1,
            hwnd: Some(0xABCD),
            title: Some("Notepad".to_string()),
            class_name: Some("Notepad".to_string()),
            executable: Some("C:\\Windows\\notepad.exe".to_string()),
        };
        let json = serde_json::to_string(&ev).unwrap();
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);

        let cleared = IpcEvent::FocusedWindowChanged {
            monitor: 1,
            hwnd: None,
            title: None,
            class_name: None,
            executable: None,
        };
        let json = serde_json::to_string(&cleared).unwrap();
        let cleared2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(cleared, cleared2);
    }

    #[test]
    fn test_event_layout_changed_round_trip() {
        let ev = IpcEvent::LayoutChanged {
            monitor: 1,
            workspace_index: 2,
            focused_column: Some(1),
            columns: vec![
                ColumnSummary {
                    window_ids: vec![100, 200],
                    width_px: 800,
                    height_weights: vec![0.6, 0.4],
                    mode: ColumnSummaryMode::default(),
                },
                ColumnSummary {
                    window_ids: vec![300],
                    width_px: 600,
                    height_weights: vec![1.0],
                    mode: ColumnSummaryMode::default(),
                },
            ],
            focused_row: 0,
            rows: vec![],
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("layout_changed"));
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);
    }

    #[test]
    fn test_event_layout_changed_with_tabbed_column_round_trip() {
        let ev = IpcEvent::LayoutChanged {
            monitor: 1,
            workspace_index: 2,
            focused_column: Some(0),
            columns: vec![ColumnSummary {
                window_ids: vec![100, 200, 300],
                width_px: 800,
                height_weights: Vec::new(),
                mode: ColumnSummaryMode::Tabbed { active_idx: 1 },
            }],
            focused_row: 0,
            rows: vec![],
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"mode\":{\"type\":\"tabbed\""));
        assert!(json.contains("\"active_idx\":1"));
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);
    }

    #[test]
    fn test_event_layout_changed_multi_row_round_trip() {
        let ev = IpcEvent::LayoutChanged {
            monitor: 1,
            workspace_index: 0,
            focused_column: Some(1),
            columns: vec![ColumnSummary {
                window_ids: vec![10],
                width_px: 800,
                height_weights: vec![],
                mode: ColumnSummaryMode::Vertical,
            }],
            focused_row: 1,
            rows: vec![
                RowSummary {
                    columns: vec![ColumnSummary {
                        window_ids: vec![1, 2],
                        width_px: 600,
                        height_weights: vec![],
                        mode: ColumnSummaryMode::Vertical,
                    }],
                    focused_column: Some(0),
                    scroll_offset: 0.0,
                },
                RowSummary {
                    columns: vec![ColumnSummary {
                        window_ids: vec![10],
                        width_px: 800,
                        height_weights: vec![],
                        mode: ColumnSummaryMode::Vertical,
                    }],
                    focused_column: Some(0),
                    scroll_offset: 50.0,
                },
            ],
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"focused_row\":1"));
        assert!(json.contains("\"rows\":["));
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);
    }

    #[test]
    fn test_layout_changed_v1_payload_backward_compat() {
        // Missing column mode in v1 payloads must deserialize as Vertical.
        let v1 = r#"{
            "type": "layout_changed",
            "monitor": 1,
            "workspace_index": 0,
            "focused_column": 0,
            "columns": [
                {"window_ids": [100, 200], "width_px": 800, "height_weights": [0.5, 0.5]}
            ]
        }"#;
        let ev: IpcEvent = serde_json::from_str(v1).unwrap();
        if let IpcEvent::LayoutChanged {
            columns,
            focused_row,
            rows,
            ..
        } = ev
        {
            assert_eq!(columns.len(), 1);
            assert!(matches!(columns[0].mode, ColumnSummaryMode::Vertical));
            assert_eq!(focused_row, 0);
            assert!(rows.is_empty());
        } else {
            panic!("expected LayoutChanged");
        }
    }

    #[test]
    fn test_toggle_tabbed_command_round_trip() {
        let cmd = IpcCommand::ToggleTabbed;
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(json, r#"{"type":"toggle_tabbed"}"#);
        let cmd2: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn test_set_active_tab_command_round_trip() {
        let cmd = IpcCommand::SetActiveTab { column: 2, tab: 1 };
        let json = serde_json::to_string(&cmd).unwrap();
        let cmd2: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(cmd, cmd2);
    }

    #[test]
    fn test_protocol_version_remains_v4_for_additive_rows() {
        assert_eq!(IPC_PROTOCOL_VERSION, 4);
        assert!(is_protocol_version_supported(1));
        assert!(is_protocol_version_supported(2));
        assert!(is_protocol_version_supported(3));
        assert!(is_protocol_version_supported(4));
        assert!(!is_protocol_version_supported(5));
    }

    #[test]
    fn release_all_windows_command_uses_the_stable_wire_name() {
        let command = IpcCommand::ReleaseAllWindows;
        assert_eq!(
            serde_json::to_string(&command).unwrap(),
            r#"{"type":"release_all_windows"}"#
        );
        assert_eq!(
            serde_json::from_str::<IpcCommand>(r#"{"type":"release_all_windows"}"#).unwrap(),
            command
        );
    }

    #[test]
    fn test_query_hotkeys_command_round_trip() {
        let cmd = IpcCommand::QueryHotkeys;
        let json = serde_json::to_string(&cmd).unwrap();
        assert_eq!(json, r#"{"type":"query_hotkeys"}"#);
        let decoded: IpcCommand = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, cmd);
    }

    #[test]
    fn test_hotkey_list_response_round_trip() {
        let response = IpcResponse::HotkeyList {
            hotkeys: vec![HotkeyBindingInfo {
                action_id: "focus_left".to_string(),
                label: "Focus left".to_string(),
                group: "Focus".to_string(),
                bindings: vec!["Ctrl+Alt+H".to_string()],
                enabled: true,
            }],
            scroll_modifier: "Ctrl+Alt".to_string(),
            issues: vec![HotkeyIssue {
                binding: "Ctrl+Nope".to_string(),
                action_id: "focus_left".to_string(),
                message: "invalid key chord".to_string(),
            }],
        };
        let json = serde_json::to_string(&response).unwrap();
        let decoded: IpcResponse = serde_json::from_str(&json).unwrap();
        assert_eq!(decoded, response);
    }

    #[test]
    fn test_event_config_reloaded_round_trip() {
        let ev = IpcEvent::ConfigReloaded;
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(json, r#"{"type":"config_reloaded"}"#);
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);
    }

    #[test]
    fn test_event_heartbeat_round_trip() {
        let ev = IpcEvent::Heartbeat {
            uptime_seconds: 12345,
        };
        let json = serde_json::to_string(&ev).unwrap();
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);
    }

    #[test]
    fn test_event_lagged_round_trip() {
        let ev = IpcEvent::Lagged { skipped: 42 };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("lagged"));
        let ev2: IpcEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(ev, ev2);
    }

    #[test]
    fn test_event_kind_filtering() {
        assert_eq!(
            IpcEvent::WorkspaceChanged {
                monitor: 1,
                old_index: 0,
                new_index: 1,
                name: None
            }
            .kind(),
            EventKind::Workspace
        );
        assert_eq!(IpcEvent::ConfigReloaded.kind(), EventKind::Config);
        assert_eq!(
            IpcEvent::Heartbeat { uptime_seconds: 0 }.kind(),
            EventKind::Heartbeat
        );
    }

    #[test]
    fn test_event_kind_all_contains_every_variant() {
        let all = EventKind::all();
        assert!(all.contains(&EventKind::Workspace));
        assert!(all.contains(&EventKind::FocusedWindow));
        assert!(all.contains(&EventKind::Layout));
        assert!(all.contains(&EventKind::Config));
        assert!(all.contains(&EventKind::Heartbeat));
        assert!(all.contains(&EventKind::WorkspaceState));
        assert_eq!(all.len(), 6);

        let legacy = EventKind::legacy_default();
        assert_eq!(legacy.len(), 5);
        assert!(!legacy.contains(&EventKind::WorkspaceState));
    }

    #[test]
    fn workspace_state_wire_commands_and_filter_deserialize() {
        let query = serde_json::from_str::<IpcCommand>(r#"{"type":"query_workspace_state"}"#);
        assert_eq!(query.unwrap(), IpcCommand::QueryWorkspaceState);

        let targeted = serde_json::from_str::<IpcCommand>(
            r#"{"type":"switch_workspace_on_monitor","monitor_device_name":"\\\\.\\DISPLAY2","index":2}"#,
        );
        assert_eq!(
            targeted.unwrap(),
            IpcCommand::SwitchWorkspaceOnMonitor {
                monitor_device_name: r"\\.\DISPLAY2".to_string(),
                index: 2,
            }
        );

        let subscribe = serde_json::from_str::<IpcCommand>(
            r#"{"type":"subscribe","events":["workspace_state"]}"#,
        );
        assert_eq!(
            subscribe.unwrap(),
            IpcCommand::Subscribe {
                events: [EventKind::WorkspaceState].into_iter().collect(),
            }
        );
    }

    #[test]
    fn old_focused_window_parses_without_is_floating() {
        let json = r#"{"status":"focused_window","window_id":7,"column_index":2,"window_index":1}"#;
        match serde_json::from_str::<IpcResponse>(json).unwrap() {
            IpcResponse::FocusedWindow {
                window_id,
                row_index,
                column_index,
                window_index,
                is_floating,
            } => {
                assert_eq!(window_id, Some(7));
                assert_eq!(row_index, None);
                assert_eq!(column_index, 2);
                assert_eq!(window_index, 1);
                assert!(!is_floating);
            }
            other => panic!("expected FocusedWindow, got {other:?}"),
        }
    }

    #[test]
    fn native_swipe_status_round_trips_inactive_reason_and_unknown_state() {
        let inactive = NativeSwipeStatus::Inactive {
            reason: "device capability check failed".to_string(),
        };
        let json = serde_json::to_string(&inactive).unwrap();
        assert_eq!(
            serde_json::from_str::<NativeSwipeStatus>(&json).unwrap(),
            inactive
        );

        let unknown: NativeSwipeStatus =
            serde_json::from_str(r#"{"state":"future_state"}"#).unwrap();
        assert_eq!(unknown, NativeSwipeStatus::Unknown);
    }

    #[test]
    fn daemon_log_status_round_trips_failures_and_unknown_state() {
        for (status, state) in [
            (
                DaemonLogStatus::OpenFailed {
                    path: "daemon.log".into(),
                    error: "access denied".into(),
                },
                "open_failed",
            ),
            (
                DaemonLogStatus::WriteFailed {
                    path: "daemon.log".into(),
                    error: "disk full".into(),
                },
                "write_failed",
            ),
        ] {
            let json = serde_json::to_value(&status).unwrap();
            assert_eq!(json["state"], state);
            assert_eq!(
                serde_json::from_value::<DaemonLogStatus>(json).unwrap(),
                status
            );
        }
        assert_eq!(
            serde_json::from_str::<DaemonLogStatus>(r#"{"state":"future_state"}"#).unwrap(),
            DaemonLogStatus::Unknown
        );
    }

    #[test]
    fn unknown_elevation_block_reason_deserializes_as_unknown() {
        let rec: ElevationBlockedWindow =
            serde_json::from_str(r#"{"hwnd":1,"title":"X","reason":"system"}"#).unwrap();
        assert_eq!(rec.reason, ElevationBlockReason::Unknown);
        let missing: ElevationBlockedWindow =
            serde_json::from_str(r#"{"hwnd":2,"title":"Y"}"#).unwrap();
        assert_eq!(missing.reason, ElevationBlockReason::Unknown);
    }

    #[test]
    fn empty_records_are_distinct_from_missing_records() {
        let with_empty = r#"{"status":"health_info","healthy":true,"uptime_seconds":1,"total_windows":0,"monitors":1,"paused":false,"elevation_blocked_records":[]}"#;
        match serde_json::from_str::<IpcResponse>(with_empty).unwrap() {
            IpcResponse::HealthInfo {
                elevation_blocked_records,
                ..
            } => assert_eq!(elevation_blocked_records, Some(vec![])),
            other => panic!("expected HealthInfo, got {other:?}"),
        }
    }
}
