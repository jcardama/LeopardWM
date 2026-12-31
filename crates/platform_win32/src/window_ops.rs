//! Cross-process Win32 window-operation telemetry.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, OnceLock};
use windows::Win32::Foundation::{GetLastError, SetLastError, HWND};
use windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, GWL_EXSTYLE, GWL_STYLE, SET_WINDOW_POS_FLAGS, SWP_FRAMECHANGED,
    SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_LONG_PTR_INDEX,
};

const DWMWA_CLOAK_ATTR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(13i32);

static OWN_PID: OnceLock<u32> = OnceLock::new();
static RECORDER: LazyLock<Mutex<Recorder>> = LazyLock::new(|| Mutex::new(Recorder::default()));

type SiteKey = (&'static str, &'static str, bool);

#[derive(Default)]
struct Recorder {
    foreign: WindowOpCounters,
    self_ops: WindowOpCounters,
    invalid_hwnd_calls: u64,
    defer_batch_commits: u64,
    shell_taskbar_ops: u64,
    dwm_thumbnail_ops: u64,
    snapshot_captures: u64,
    sites: HashMap<SiteKey, WindowOpCounters>,
    #[cfg(test)]
    dwm_thumbnail_log: Vec<DwmThumbnailOp>,
    #[cfg(test)]
    thread_filter: Option<std::thread::ThreadId>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DwmThumbnailOp {
    Register {
        dest: isize,
        source: isize,
        handle: isize,
    },
    Update {
        handle: isize,
        visible: bool,
        opacity: Option<u8>,
    },
    Unregister {
        handle: isize,
    },
}

/// Aggregated Win32 window-operation counters partitioned by target process ownership.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowOpCounters {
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

impl WindowOpCounters {
    fn add(&mut self, delta: Self) {
        self.raw_api_calls += delta.raw_api_calls;
        self.move_resize += delta.move_resize;
        self.z_order += delta.z_order;
        self.style += delta.style;
        self.show_hide += delta.show_hide;
        self.cloak += delta.cloak;
        self.focus_activate += delta.focus_activate;
        self.cross_process_msgs += delta.cross_process_msgs;
        self.window_props += delta.window_props;
    }

    pub fn primary_ops_sum(&self) -> u64 {
        self.move_resize + self.z_order + self.style + self.show_hide + self.cloak
    }

    pub fn total_ops_including_focus(&self) -> u64 {
        self.primary_ops_sum() + self.focus_activate
    }

    pub fn total_all_xproc(&self) -> u64 {
        self.raw_api_calls + self.cross_process_msgs + self.window_props
    }
}

/// Breakdown by static call site, API and process ownership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteCount {
    pub site: &'static str,
    pub api: &'static str,
    pub foreign: bool,
    pub counters: WindowOpCounters,
}

/// Point-in-time snapshot of recorded window operations.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowOpsSnapshot {
    pub foreign: WindowOpCounters,
    pub self_ops: WindowOpCounters,
    pub invalid_hwnd_calls: u64,
    pub defer_batch_commits: u64,
    pub shell_taskbar_ops: u64,
    pub dwm_thumbnail_ops: u64,
    pub snapshot_captures: u64,
    pub sites: Vec<SiteCount>,
}

fn recorder() -> std::sync::MutexGuard<'static, Recorder> {
    RECORDER
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
}

/// Read process-lifetime totals and unordered call sites.
pub fn snapshot() -> WindowOpsSnapshot {
    let state = recorder();
    WindowOpsSnapshot {
        foreign: state.foreign,
        self_ops: state.self_ops,
        invalid_hwnd_calls: state.invalid_hwnd_calls,
        defer_batch_commits: state.defer_batch_commits,
        shell_taskbar_ops: state.shell_taskbar_ops,
        dwm_thumbnail_ops: state.dwm_thumbnail_ops,
        snapshot_captures: state.snapshot_captures,
        sites: state
            .sites
            .iter()
            .map(|(&(site, api, foreign), &counters)| SiteCount {
                site,
                api,
                foreign,
                counters,
            })
            .collect(),
    }
}

#[cfg(test)]
pub(crate) struct TestThreadFilter {
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl Drop for TestThreadFilter {
    fn drop(&mut self) {
        recorder().thread_filter = None;
    }
}

#[cfg(test)]
pub(crate) fn isolate_current_thread() -> TestThreadFilter {
    isolate_test_recording(Some(std::thread::current().id()))
}

#[cfg(test)]
fn isolate_test_recording(thread_filter: Option<std::thread::ThreadId>) -> TestThreadFilter {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    let guard = TEST_LOCK
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex);
    *recorder() = Recorder {
        thread_filter,
        ..Recorder::default()
    };
    TestThreadFilter { _guard: guard }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetOwner {
    Foreign,
    SelfProc,
    Invalid,
}

#[inline]
fn own_pid() -> u32 {
    *OWN_PID.get_or_init(|| unsafe { GetCurrentProcessId() })
}

#[inline]
fn classify_pid(pid: u32, own: u32) -> TargetOwner {
    if pid == 0 {
        TargetOwner::Invalid
    } else if pid == own {
        TargetOwner::SelfProc
    } else {
        TargetOwner::Foreign
    }
}

fn classify_hwnd(hwnd: HWND) -> TargetOwner {
    if hwnd.0.is_null() {
        return TargetOwner::Invalid;
    }
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if tid == 0 {
        return TargetOwner::Invalid;
    }
    classify_pid(pid, own_pid())
}

fn decode_swp_flags(flags: SET_WINDOW_POS_FLAGS) -> WindowOpCounters {
    let move_resize =
        u64::from((flags.0 & (SWP_NOMOVE.0 | SWP_NOSIZE.0)) != (SWP_NOMOVE.0 | SWP_NOSIZE.0));
    let z_order = u64::from((flags.0 & SWP_NOZORDER.0) == 0);
    let style = u64::from((flags.0 & SWP_FRAMECHANGED.0) != 0);
    let show_hide = u64::from((flags.0 & (SWP_SHOWWINDOW.0 | SWP_HIDEWINDOW.0)) != 0);
    WindowOpCounters {
        raw_api_calls: 1,
        move_resize,
        z_order,
        style,
        show_hide,
        ..Default::default()
    }
}

fn with_recorder(record: impl FnOnce(&mut Recorder)) {
    #[cfg(test)]
    let thread = std::thread::current().id();
    let mut state = recorder();
    #[cfg(test)]
    if state.thread_filter.is_some_and(|id| id != thread) {
        return;
    }
    record(&mut state);
}

fn record_for_owner(
    site: &'static str,
    api: &'static str,
    owner: TargetOwner,
    delta: WindowOpCounters,
) {
    with_recorder(|state| {
        let foreign = match owner {
            TargetOwner::Foreign => {
                state.foreign.add(delta);
                true
            }
            TargetOwner::SelfProc => {
                state.self_ops.add(delta);
                false
            }
            TargetOwner::Invalid => {
                state.invalid_hwnd_calls += 1;
                return;
            }
        };
        state
            .sites
            .entry((site, api, foreign))
            .or_default()
            .add(delta);
    });
}

fn record_hwnd_op(site: &'static str, api: &'static str, hwnd: HWND, delta: WindowOpCounters) {
    let last_error = unsafe { GetLastError() };
    let owner = classify_hwnd(hwnd);
    record_for_owner(site, api, owner, delta);
    unsafe { SetLastError(last_error) };
}

#[inline]
pub(crate) fn record_set_window_pos(site: &'static str, hwnd: HWND, flags: SET_WINDOW_POS_FLAGS) {
    record_hwnd_op(site, "SetWindowPos", hwnd, decode_swp_flags(flags));
}

#[inline]
pub(crate) fn record_defer_window_pos(site: &'static str, hwnd: HWND, flags: SET_WINDOW_POS_FLAGS) {
    record_hwnd_op(site, "DeferWindowPos", hwnd, decode_swp_flags(flags));
}

#[inline]
pub(crate) fn record_end_defer_window_pos() {
    with_recorder(|state| state.defer_batch_commits += 1);
}

#[allow(dead_code)]
#[inline]
pub(crate) fn record_move_window(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "MoveWindow",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            move_resize: 1,
            ..Default::default()
        },
    );
}

#[allow(dead_code)]
#[inline]
pub(crate) fn record_set_window_placement(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "SetWindowPlacement",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            move_resize: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_bring_window_to_top(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "BringWindowToTop",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            z_order: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_foreground_window(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "SetForegroundWindow",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            focus_activate: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_show_window(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "ShowWindow",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            show_hide: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_show_window_async(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "ShowWindowAsync",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            show_hide: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_window_long(site: &'static str, hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) {
    if index != GWL_STYLE && index != GWL_EXSTYLE {
        return;
    }
    record_hwnd_op(
        site,
        "SetWindowLongW",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_window_long_ptr(
    site: &'static str,
    hwnd: HWND,
    index: WINDOW_LONG_PTR_INDEX,
) {
    if index != GWL_STYLE && index != GWL_EXSTYLE {
        return;
    }
    record_hwnd_op(
        site,
        "SetWindowLongPtrW",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_dwm_set_window_attribute(
    site: &'static str,
    hwnd: HWND,
    attr: DWMWINDOWATTRIBUTE,
) {
    let delta = if attr == DWMWA_CLOAK_ATTR {
        WindowOpCounters {
            raw_api_calls: 1,
            cloak: 1,
            ..Default::default()
        }
    } else {
        WindowOpCounters {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        }
    };
    record_hwnd_op(site, "DwmSetWindowAttribute", hwnd, delta);
}

#[inline]
pub(crate) fn record_update_layered_window(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "UpdateLayeredWindow",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_window_composition_attribute(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "SetWindowCompositionAttribute",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_layered_window_attributes(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "SetLayeredWindowAttributes",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        },
    );
}

#[allow(dead_code)]
#[inline]
pub(crate) fn record_set_window_rgn(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "SetWindowRgn",
        hwnd,
        WindowOpCounters {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_send_message_timeout(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "SendMessageTimeoutW",
        hwnd,
        WindowOpCounters {
            cross_process_msgs: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_post_message(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "PostMessageW",
        hwnd,
        WindowOpCounters {
            cross_process_msgs: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_prop(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "SetPropW",
        hwnd,
        WindowOpCounters {
            window_props: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_remove_prop(site: &'static str, hwnd: HWND) {
    record_hwnd_op(
        site,
        "RemovePropW",
        hwnd,
        WindowOpCounters {
            window_props: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_shell_taskbar_op() {
    with_recorder(|state| state.shell_taskbar_ops += 1);
}

#[inline]
pub(crate) fn record_dwm_thumbnail_op() {
    with_recorder(|state| state.dwm_thumbnail_ops += 1);
}

#[cfg(test)]
pub(crate) fn record_dwm_thumbnail_event(event: DwmThumbnailOp) {
    with_recorder(|state| state.dwm_thumbnail_log.push(event));
}

#[cfg(test)]
pub(crate) fn dwm_thumbnail_ops_log() -> Vec<DwmThumbnailOp> {
    recorder().dwm_thumbnail_log.clone()
}

#[inline]
pub(crate) fn record_snapshot_capture() {
    with_recorder(|state| state.snapshot_captures += 1);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use windows::core::w;
    use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GWLP_USERDATA, GWLP_WNDPROC, SET_WINDOW_POS_FLAGS,
        SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, WINDOW_EX_STYLE, WS_POPUP,
    };

    struct DummyWindow(HWND);

    impl DummyWindow {
        fn new() -> Self {
            let hwnd = unsafe {
                CreateWindowExW(
                    WINDOW_EX_STYLE(0),
                    w!("STATIC"),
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
                .expect("create dummy STATIC window")
            };
            Self(hwnd)
        }
    }

    impl Drop for DummyWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    #[test]
    fn swp_flag_decoding_covers_all_categories_combined_and_noop() {
        // No-op SetWindowPos: raw_api_calls = 1, all categories = 0.
        let noop = decode_swp_flags(SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        assert_eq!(
            noop,
            WindowOpCounters {
                raw_api_calls: 1,
                ..Default::default()
            }
        );

        // Move only (SWP_NOSIZE set, SWP_NOMOVE clear).
        let move_only = decode_swp_flags(SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        assert_eq!(move_only.move_resize, 1);
        assert_eq!(move_only.z_order, 0);
        assert_eq!(move_only.style, 0);
        assert_eq!(move_only.show_hide, 0);

        // Resize only (SWP_NOMOVE set, SWP_NOSIZE clear).
        let resize_only = decode_swp_flags(SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        assert_eq!(resize_only.move_resize, 1);
        assert_eq!(resize_only.z_order, 0);

        // Z-order only.
        let z_only = decode_swp_flags(SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        assert_eq!(z_only.move_resize, 0);
        assert_eq!(z_only.z_order, 1);

        // Frame change (style) only.
        let frame_only = decode_swp_flags(
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
        assert_eq!(frame_only.style, 1);
        assert_eq!(frame_only.move_resize, 0);
        assert_eq!(frame_only.z_order, 0);

        // Show / Hide flags.
        let show_only = decode_swp_flags(
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_SHOWWINDOW | SWP_NOACTIVATE,
        );
        assert_eq!(show_only.show_hide, 1);
        let hide_only = decode_swp_flags(
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_HIDEWINDOW | SWP_NOACTIVATE,
        );
        assert_eq!(hide_only.show_hide, 1);

        // Combined flags: move+resize, z-order, style, show_hide all simultaneously active.
        let combined = decode_swp_flags(SWP_FRAMECHANGED | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS);
        assert_eq!(
            combined,
            WindowOpCounters {
                raw_api_calls: 1,
                move_resize: 1,
                z_order: 1,
                style: 1,
                show_hide: 1,
                ..Default::default()
            }
        );

        // Zero flags: move+resize and z-order active.
        let zero = decode_swp_flags(SET_WINDOW_POS_FLAGS(0));
        assert_eq!(zero.raw_api_calls, 1);
        assert_eq!(zero.move_resize, 1);
        assert_eq!(zero.z_order, 1);
        assert_eq!(zero.style, 0);
        assert_eq!(zero.show_hide, 0);
    }

    #[test]
    fn self_window_and_all_api_categories_recorded_accurately() {
        let dummy = DummyWindow::new();
        let _filter = isolate_current_thread();

        // SetWindowPos / DeferWindowPos + EndDeferWindowPos
        record_set_window_pos(
            "t::swp_noop",
            dummy.0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER,
        );
        record_set_window_pos("t::swp_combo", dummy.0, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        record_defer_window_pos("t::defer", dummy.0, SWP_NOZORDER | SWP_NOACTIVATE);
        record_end_defer_window_pos();

        // MoveWindow / SetWindowPlacement
        record_move_window("t::move", dummy.0);
        record_set_window_placement("t::placement", dummy.0);

        // BringWindowToTop / SetForegroundWindow
        record_bring_window_to_top("t::top", dummy.0);
        record_set_foreground_window("t::fg", dummy.0);

        // ShowWindow / ShowWindowAsync
        record_show_window("t::show", dummy.0);
        record_show_window_async("t::show_async", dummy.0);

        // SetWindowLongW / SetWindowLongPtrW: style & exstyle count, non-style ignored
        record_set_window_long("t::gwl_style", dummy.0, GWL_STYLE);
        record_set_window_long("t::gwl_userdata_ignored", dummy.0, GWLP_USERDATA);
        record_set_window_long_ptr("t::gwlp_exstyle", dummy.0, GWL_EXSTYLE);
        record_set_window_long_ptr("t::gwlp_wndproc_ignored", dummy.0, GWLP_WNDPROC);

        // DwmSetWindowAttribute: cloak vs non-cloak
        record_dwm_set_window_attribute("t::dwm_cloak", dummy.0, DWMWA_CLOAK_ATTR);
        record_dwm_set_window_attribute("t::dwm_border", dummy.0, DWMWA_BORDER_COLOR);
        record_dwm_set_window_attribute("t::dwm_corner", dummy.0, DWMWA_WINDOW_CORNER_PREFERENCE);

        // SetLayeredWindowAttributes / SetWindowRgn
        record_set_layered_window_attributes("t::layered", dummy.0);
        record_set_window_rgn("t::rgn", dummy.0);

        record_update_layered_window("t::paint", dummy.0);
        record_update_layered_window("t::paint", dummy.0);
        record_set_window_composition_attribute("t::accent", dummy.0);

        // Cross-process messages (NOT raw_api_calls)
        record_send_message_timeout("t::smto", dummy.0);
        record_post_message("t::post", dummy.0);

        // Window properties (NOT raw_api_calls)
        record_set_prop("t::set_prop", dummy.0);
        record_remove_prop("t::rem_prop", dummy.0);

        // Subsystem counters
        record_shell_taskbar_op();
        record_dwm_thumbnail_op();
        record_dwm_thumbnail_op();
        record_snapshot_capture();

        let snap = snapshot();

        assert_eq!(snap.foreign, WindowOpCounters::default());
        assert_eq!(snap.invalid_hwnd_calls, 0);
        assert_eq!(snap.defer_batch_commits, 1);
        assert_eq!(snap.shell_taskbar_ops, 1);
        assert_eq!(snap.dwm_thumbnail_ops, 2);
        assert_eq!(snap.snapshot_captures, 1);

        let s = snap.self_ops;
        assert_eq!(s.raw_api_calls, 19);
        assert_eq!(s.move_resize, 4); // swp_combo + defer + move + placement
        assert_eq!(s.z_order, 2); // swp_combo + bring_to_top
        assert_eq!(s.style, 7); // swp_combo + gwl_style + gwlp_exstyle + dwm_border + dwm_corner + layered + rgn
        assert_eq!(s.show_hide, 3); // swp_combo + show + show_async
        assert_eq!(s.cloak, 1); // dwm_cloak
        assert_eq!(s.focus_activate, 1); // fg
        assert_eq!(s.cross_process_msgs, 2); // smto + post
        assert_eq!(s.window_props, 2); // set_prop + rem_prop

        assert_eq!(s.primary_ops_sum(), 4 + 2 + 7 + 3 + 1);
        assert_eq!(s.total_ops_including_focus(), 4 + 2 + 7 + 3 + 1 + 1);
        assert_eq!(s.total_all_xproc(), 19 + 2 + 2);
        for (site, api, count) in [
            ("t::paint", "UpdateLayeredWindow", 2),
            ("t::accent", "SetWindowCompositionAttribute", 1),
        ] {
            let entry = snap.sites.iter().find(|entry| entry.site == site).unwrap();
            assert_eq!(entry.api, api);
            assert!(!entry.foreign);
            assert_eq!(
                entry.counters,
                WindowOpCounters {
                    raw_api_calls: count,
                    ..Default::default()
                }
            );
        }

        // Non-style SetWindowLong/Ptr calls must not appear in sites.
        assert!(
            !snap
                .sites
                .iter()
                .any(|sc| sc.site == "t::gwl_userdata_ignored"
                    || sc.site == "t::gwlp_wndproc_ignored")
        );
        assert!(snap.sites.iter().all(|sc| !sc.foreign));
        assert_eq!(
            snap.sites
                .iter()
                .map(|sc| sc.counters.total_all_xproc())
                .sum::<u64>(),
            s.total_all_xproc()
        );
    }

    #[test]
    fn recording_an_invalid_window_preserves_the_callers_last_error() {
        use windows::Win32::Foundation::{GetLastError, SetLastError, ERROR_ACCESS_DENIED};
        use windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;

        let _filter = isolate_current_thread();
        // HWND_MESSAGE is a reserved pseudo-handle, not a window with an owner.
        for hwnd in [HWND::default(), HWND_MESSAGE] {
            unsafe { SetLastError(ERROR_ACCESS_DENIED) };
            record_post_message("t::invalid_last_error", hwnd);
            assert_eq!(unsafe { GetLastError() }, ERROR_ACCESS_DENIED, "{hwnd:?}");
            record_update_layered_window("t::invalid_paint", hwnd);
            assert_eq!(unsafe { GetLastError() }, ERROR_ACCESS_DENIED, "{hwnd:?}");
            record_set_window_composition_attribute("t::invalid_accent", hwnd);
            assert_eq!(unsafe { GetLastError() }, ERROR_ACCESS_DENIED, "{hwnd:?}");
        }
    }

    #[test]
    fn null_hwnd_counts_as_invalid_without_probing_destroyed_handles() {
        let _filter = isolate_current_thread();
        let null_hwnd = HWND(std::ptr::null_mut());

        record_set_window_pos("t::null_swp", null_hwnd, SWP_NOACTIVATE);
        record_send_message_timeout("t::null_smto", null_hwnd);
        record_set_prop("t::null_prop", null_hwnd);
        record_dwm_set_window_attribute("t::null_dwm", null_hwnd, DWMWA_CLOAK_ATTR);
        // Non-style SetWindowLongW still short-circuits before PID lookup.
        record_set_window_long("t::null_ignored", null_hwnd, GWLP_USERDATA);
        record_set_window_long("t::null_style", null_hwnd, GWL_STYLE);

        let snap = snapshot();
        assert_eq!(snap.invalid_hwnd_calls, 5);
        assert_eq!(snap.foreign, WindowOpCounters::default());
        assert_eq!(snap.self_ops, WindowOpCounters::default());
        assert!(snap.sites.is_empty());
    }

    #[test]
    fn snapshot_includes_operations_from_other_threads() {
        let _filter = isolate_test_recording(None);
        std::thread::spawn(|| {
            let dummy = DummyWindow::new();
            record_set_window_pos(
                "t::cross_thread_swp",
                dummy.0,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        })
        .join()
        .expect("join recorder thread");
        let snap = snapshot();
        let site = snap
            .sites
            .iter()
            .find(|sc| sc.site == "t::cross_thread_swp")
            .expect("the snapshot must include the other thread's operation");
        assert_eq!(site.api, "SetWindowPos");
        assert!(!site.foreign);
        assert_eq!(site.counters.raw_api_calls, 1);
        assert_eq!(site.counters.move_resize, 1);
        assert!(snap.self_ops.raw_api_calls >= 1);
    }

    #[test]
    fn source_audit_masker_handles_statement_and_module_cfg_test() {
        let sample = r#"
#[cfg_attr(test, allow(unused_variables))]
fn prod_with_cfg_test_panic() {
    #[cfg(test)]
    panic!("blocked in tests");
    crate::window_ops::record_set_window_pos("s", h, f);
    SetWindowPos(h, None, 0, 0, 0, 0, f);
}

#[cfg(test)]
mod tests {
    fn helper() {
        SetWindowPos(h, None, 0, 0, 0, 0, f);
    }
}
"#;
        let masked = mask_cfg_test_sections(&strip_comments_and_strings(sample));
        let calls: Vec<_> = masked
            .lines()
            .enumerate()
            .filter_map(|(i, l)| line_audited_api_call(l).map(|api| (i + 1, api)))
            .collect();
        assert_eq!(
            calls,
            vec![(7, "SetWindowPos")],
            "must audit prod code after #[cfg(test)] statement and ignore #[cfg(test)] mod tests"
        );
        let lines: Vec<_> = masked.lines().collect();
        assert!(has_matching_recorder(&lines, 6, "SetWindowPos"));
        let wrong = [
            "crate::window_ops::record_show_window(h);",
            "SetWindowPos(h); ",
        ];
        assert!(!has_matching_recorder(&wrong, 1, "SetWindowPos"));
    }

    #[test]
    fn source_audit_detects_paint_and_accent_invocations_not_lookups() {
        let sample = r#"
let address = GetProcAddress(user32, s!("SetWindowCompositionAttribute"));
let set_window_composition_attribute = transmute(address);
UpdateLayeredWindow(hwnd);
set_window_composition_attribute(hwnd, data);
crate::window_ops::record_update_layered_window("paint", hwnd);
UpdateLayeredWindow(hwnd);
crate::window_ops::record_set_window_composition_attribute("accent", hwnd);
set_window_composition_attribute(hwnd, data);
// UpdateLayeredWindow(hwnd);
#[cfg(test)]
fn excluded() { UpdateLayeredWindow(hwnd); }
"#;
        let masked = mask_cfg_test_sections(&strip_comments_and_strings(sample));
        let lines: Vec<_> = masked.lines().collect();
        let calls: Vec<_> = lines
            .iter()
            .enumerate()
            .filter_map(|(index, line)| {
                line_audited_api_call(line)
                    .map(|api| (api, has_matching_recorder(&lines, index, api)))
            })
            .collect();
        assert_eq!(
            calls,
            vec![
                ("UpdateLayeredWindow", false),
                ("set_window_composition_attribute", false),
                ("UpdateLayeredWindow", true),
                ("set_window_composition_attribute", true),
            ]
        );
    }

    // -------------------------------------------------------------------------
    // Source-audit regression test: guarantees every production Win32 window-op
    // call in `crates/platform_win32/src/` has an adjacent `window_ops::record_*`.
    // -------------------------------------------------------------------------

    const AUDITED_APIS: &[&str] = &[
        "SetWindowPos",
        "DeferWindowPos",
        "EndDeferWindowPos",
        "MoveWindow",
        "SetWindowPlacement",
        "BringWindowToTop",
        "SetForegroundWindow",
        "ShowWindow",
        "ShowWindowAsync",
        "SetWindowLongW",
        "SetWindowLongPtrW",
        "DwmSetWindowAttribute",
        "SetLayeredWindowAttributes",
        "UpdateLayeredWindow",
        "set_window_composition_attribute",
        "SetWindowRgn",
        "SendMessageTimeoutW",
        "PostMessageW",
        "SetPropW",
        "RemovePropW",
        "DwmRegisterThumbnail",
        "DwmUpdateThumbnailProperties",
        "DwmUnregisterThumbnail",
        "PrintWindow",
        "AddTab",
        "DeleteTab",
    ];

    fn matching_recorder(api: &str) -> &'static str {
        match api {
            "SetWindowPos" => "window_ops::record_set_window_pos(",
            "DeferWindowPos" => "window_ops::record_defer_window_pos(",
            "EndDeferWindowPos" => "window_ops::record_end_defer_window_pos(",
            "MoveWindow" => "window_ops::record_move_window(",
            "SetWindowPlacement" => "window_ops::record_set_window_placement(",
            "BringWindowToTop" => "window_ops::record_bring_window_to_top(",
            "SetForegroundWindow" => "window_ops::record_set_foreground_window(",
            "ShowWindow" => "window_ops::record_show_window(",
            "ShowWindowAsync" => "window_ops::record_show_window_async(",
            "SetWindowLongW" => "window_ops::record_set_window_long(",
            "SetWindowLongPtrW" => "window_ops::record_set_window_long_ptr(",
            "DwmSetWindowAttribute" => "window_ops::record_dwm_set_window_attribute(",
            "SetLayeredWindowAttributes" => "window_ops::record_set_layered_window_attributes(",
            "UpdateLayeredWindow" => "window_ops::record_update_layered_window(",
            "set_window_composition_attribute" => {
                "window_ops::record_set_window_composition_attribute("
            }
            "SetWindowRgn" => "window_ops::record_set_window_rgn(",
            "SendMessageTimeoutW" => "window_ops::record_send_message_timeout(",
            "PostMessageW" => "window_ops::record_post_message(",
            "SetPropW" => "window_ops::record_set_prop(",
            "RemovePropW" => "window_ops::record_remove_prop(",
            "DwmRegisterThumbnail" | "DwmUpdateThumbnailProperties" | "DwmUnregisterThumbnail" => {
                "window_ops::record_dwm_thumbnail_op("
            }
            "PrintWindow" => "window_ops::record_snapshot_capture(",
            "AddTab" | "DeleteTab" => "window_ops::record_shell_taskbar_op(",
            _ => unreachable!("unknown audited API"),
        }
    }

    fn is_ident_byte(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_'
    }

    fn strip_comments_and_strings(src: &str) -> String {
        let bytes = src.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            // Line comment
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                while i < bytes.len() && bytes[i] != b'\n' {
                    out.push(b' ');
                    i += 1;
                }
                continue;
            }
            // Nested block comment
            if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                let mut depth = 1usize;
                out.extend_from_slice(b"  ");
                i += 2;
                while i < bytes.len() && depth > 0 {
                    if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                        depth += 1;
                        out.extend_from_slice(b"  ");
                        i += 2;
                    } else if bytes[i] == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                        depth -= 1;
                        out.extend_from_slice(b"  ");
                        i += 2;
                    } else {
                        out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                        i += 1;
                    }
                }
                continue;
            }
            // Raw string literal: r#"..."#, br#"..."#, cr#"..."#
            if let Some((prefix_len, hashes)) = detect_raw_string(bytes, i) {
                out.resize(out.len() + prefix_len, b' ');
                i += prefix_len;
                while i < bytes.len() {
                    if bytes[i] == b'"'
                        && i + 1 + hashes <= bytes.len()
                        && bytes[i + 1..i + 1 + hashes].iter().all(|&b| b == b'#')
                    {
                        out.resize(out.len() + 1 + hashes, b' ');
                        i += 1 + hashes;
                        break;
                    }
                    out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                    i += 1;
                }
                continue;
            }
            // Normal string literal
            if bytes[i] == b'"' {
                out.push(b' ');
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' && i + 1 < bytes.len() {
                        out.push(b' ');
                        out.push(if bytes[i + 1] == b'\n' { b'\n' } else { b' ' });
                        i += 2;
                    } else if bytes[i] == b'"' {
                        out.push(b' ');
                        i += 1;
                        break;
                    } else {
                        out.push(if bytes[i] == b'\n' { b'\n' } else { b' ' });
                        i += 1;
                    }
                }
                continue;
            }
            // Char literal (distinguished from Rust lifetimes like `'static`)
            if bytes[i] == b'\'' {
                if let Some(char_len) = detect_char_literal(bytes, i) {
                    out.resize(out.len() + char_len, b' ');
                    i += char_len;
                    continue;
                }
            }
            out.push(bytes[i]);
            i += 1;
        }
        String::from_utf8(out).expect("ASCII-preserving strip remains valid UTF-8")
    }

    fn detect_raw_string(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
        if i > 0 && is_ident_byte(bytes[i - 1]) {
            return None;
        }
        let r_pos = if bytes[i] == b'r' {
            i
        } else if (bytes[i] == b'b' || bytes[i] == b'c')
            && i + 1 < bytes.len()
            && bytes[i + 1] == b'r'
        {
            i + 1
        } else {
            return None;
        };
        let mut j = r_pos + 1;
        let mut hashes = 0;
        while j < bytes.len() && bytes[j] == b'#' {
            hashes += 1;
            j += 1;
        }
        if j < bytes.len() && bytes[j] == b'"' {
            Some((j + 1 - i, hashes))
        } else {
            None
        }
    }

    fn detect_char_literal(bytes: &[u8], i: usize) -> Option<usize> {
        if i + 2 >= bytes.len() {
            return None;
        }
        if bytes[i + 1] == b'\\' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b'\n' {
                if bytes[j] == b'\'' {
                    return Some(j + 1 - i);
                }
                j += 1;
            }
            None
        } else if bytes[i + 1] != b'\n' && bytes[i + 2] == b'\'' {
            Some(3)
        } else {
            None
        }
    }

    fn mask_cfg_test_sections(stripped: &str) -> String {
        let mut out = stripped.as_bytes().to_vec();
        let bytes = stripped.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if let Some(attr_end) = match_cfg_test_attr(bytes, i) {
                let block_end = find_guarded_item_end(bytes, attr_end);
                for b in &mut out[i..block_end] {
                    if *b != b'\n' {
                        *b = b' ';
                    }
                }
                i = block_end;
            } else {
                i += 1;
            }
        }
        String::from_utf8(out).expect("masked source remains valid UTF-8")
    }

    fn match_cfg_test_attr(bytes: &[u8], start: usize) -> Option<usize> {
        if bytes.get(start) != Some(&b'#') || bytes.get(start + 1) != Some(&b'[') {
            return None;
        }
        let mut j = start + 2;
        let mut depth = 1usize;
        while j < bytes.len() && depth > 0 {
            match bytes[j] {
                b'[' => depth += 1,
                b']' => depth -= 1,
                _ => {}
            }
            j += 1;
        }
        if depth != 0 {
            return None;
        }
        let inner: String = bytes[start + 2..j - 1]
            .iter()
            .filter(|b| !b.is_ascii_whitespace())
            .map(|&b| b as char)
            .collect();
        (inner == "cfg(test)").then_some(j)
    }

    fn find_guarded_item_end(bytes: &[u8], start: usize) -> usize {
        let mut i = start;
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        let mut brace_depth = 0usize;
        let mut saw_brace = false;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => paren_depth += 1,
                b')' => paren_depth = paren_depth.saturating_sub(1),
                b'[' => bracket_depth += 1,
                b']' => bracket_depth = bracket_depth.saturating_sub(1),
                b'{' => {
                    brace_depth += 1;
                    saw_brace = true;
                }
                b'}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    if saw_brace && brace_depth == 0 {
                        return i + 1;
                    }
                }
                b';' if brace_depth == 0 && paren_depth == 0 && bracket_depth == 0 => {
                    return i + 1;
                }
                _ => {}
            }
            i += 1;
        }
        bytes.len()
    }

    fn line_audited_api_call(line: &str) -> Option<&'static str> {
        let bytes = line.as_bytes();
        for &api in AUDITED_APIS {
            let mut search_from = 0;
            while let Some(rel) = line[search_from..].find(api) {
                let start = search_from + rel;
                let end = start + api.len();
                search_from = end;
                let before_ok = start == 0 || !is_ident_byte(bytes[start - 1]);
                let after = line[end..].trim_start();
                let is_call = after.starts_with('(');
                let preceded_by_fn =
                    line[..start]
                        .trim_end()
                        .strip_suffix("fn")
                        .is_some_and(|prefix| {
                            prefix.is_empty() || !is_ident_byte(*prefix.as_bytes().last().unwrap())
                        });
                if before_ok && is_call && !preceded_by_fn {
                    return Some(api);
                }
            }
        }
        None
    }

    fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir).expect("read platform_win32 src dir");
        for entry in entries {
            let path = entry.expect("dir entry").path();
            if path.is_dir() {
                collect_rs_files(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn has_matching_recorder(lines: &[&str], idx: usize, api: &str) -> bool {
        for prev in (idx.saturating_sub(12)..=idx).rev() {
            if lines[prev].contains(matching_recorder(api)) {
                return true;
            }
            if prev < idx && line_audited_api_call(lines[prev]).is_some() {
                break;
            }
        }
        false
    }

    #[test]
    fn source_audit_all_production_win32_window_ops_are_instrumented() {
        let src_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        collect_rs_files(&src_root, &mut files);
        files.sort();

        let mut audited_files = 0usize;
        let mut audited_calls = 0usize;
        let mut violations = Vec::new();

        for path in files {
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(
                file_name,
                "window_ops.rs" | "clipping_proof.rs" | "lifecycle_tests.rs"
            ) {
                continue;
            }
            audited_files += 1;
            let raw = std::fs::read_to_string(&path).expect("read source file");
            let stripped = strip_comments_and_strings(&raw);
            let masked = mask_cfg_test_sections(&stripped);
            let lines: Vec<&str> = masked.lines().collect();

            for (idx, line) in lines.iter().enumerate() {
                let Some(api) = line_audited_api_call(line) else {
                    continue;
                };
                audited_calls += 1;
                if !has_matching_recorder(&lines, idx, api) {
                    let rel = path.strip_prefix(&src_root).unwrap_or(&path);
                    violations.push(format!(
                        "{}:{}: uninstrumented {} call",
                        rel.display(),
                        idx + 1,
                        api
                    ));
                }
            }
        }

        assert!(
            audited_files >= 20,
            "expected to scan >=20 source files, scanned {audited_files}"
        );
        assert!(
            audited_calls >= 60,
            "expected to audit >=60 Win32 calls, audited {audited_calls}"
        );
        assert!(
            violations.is_empty(),
            "Found uninstrumented production Win32 window-op calls:\n{}",
            violations.join("\n")
        );
    }
}
