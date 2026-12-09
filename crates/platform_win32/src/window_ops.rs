//! Cross-process Win32 window-operation telemetry.
//!
//! Zero-cost when disabled: every `record_*` helper checks a single relaxed
//! `AtomicBool` before touching `GetWindowThreadProcessId`, counters, or locks.
//! Active recording is scoped through [`WindowOpsScope`], which serializes
//! concurrent scopes and disables recording on drop (including unwinds).

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowThreadProcessId, GWL_EXSTYLE, GWL_STYLE, SET_WINDOW_POS_FLAGS, SWP_FRAMECHANGED,
    SWP_HIDEWINDOW, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, WINDOW_LONG_PTR_INDEX,
};

const DWMWA_CLOAK_ATTR: DWMWINDOWATTRIBUTE = DWMWINDOWATTRIBUTE(13i32);

static ENABLED: AtomicBool = AtomicBool::new(false);
static TRACE_SITES: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
static TEST_THREAD_FILTER: AtomicU64 = AtomicU64::new(0);
static OWN_PID: OnceLock<u32> = OnceLock::new();
static SCOPE_LOCK: Mutex<()> = Mutex::new(());

static FOREIGN: AtomicWindowOpCounters = AtomicWindowOpCounters::new();
static SELF_OPS: AtomicWindowOpCounters = AtomicWindowOpCounters::new();
static INVALID_HWND_CALLS: AtomicU64 = AtomicU64::new(0);
static DEFER_BATCH_COMMITS: AtomicU64 = AtomicU64::new(0);
static SHELL_TASKBAR_OPS: AtomicU64 = AtomicU64::new(0);
static DWM_THUMBNAIL_OPS: AtomicU64 = AtomicU64::new(0);
static SNAPSHOT_CAPTURES: AtomicU64 = AtomicU64::new(0);

type SiteKey = (&'static str, &'static str, bool);

#[derive(Debug, Clone, Copy, Default)]
struct SiteTotals {
    count: u64,
    move_resize: u64,
    z_order: u64,
    style: u64,
    show_hide: u64,
    cloak: u64,
    focus_activate: u64,
    cross_process_msgs: u64,
    window_props: u64,
}

static SITES: LazyLock<Mutex<HashMap<SiteKey, SiteTotals>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

struct AtomicWindowOpCounters {
    raw_api_calls: AtomicU64,
    move_resize: AtomicU64,
    z_order: AtomicU64,
    style: AtomicU64,
    show_hide: AtomicU64,
    cloak: AtomicU64,
    focus_activate: AtomicU64,
    cross_process_msgs: AtomicU64,
    window_props: AtomicU64,
}

impl AtomicWindowOpCounters {
    const fn new() -> Self {
        Self {
            raw_api_calls: AtomicU64::new(0),
            move_resize: AtomicU64::new(0),
            z_order: AtomicU64::new(0),
            style: AtomicU64::new(0),
            show_hide: AtomicU64::new(0),
            cloak: AtomicU64::new(0),
            focus_activate: AtomicU64::new(0),
            cross_process_msgs: AtomicU64::new(0),
            window_props: AtomicU64::new(0),
        }
    }

    fn reset(&self) {
        self.raw_api_calls.store(0, Ordering::Relaxed);
        self.move_resize.store(0, Ordering::Relaxed);
        self.z_order.store(0, Ordering::Relaxed);
        self.style.store(0, Ordering::Relaxed);
        self.show_hide.store(0, Ordering::Relaxed);
        self.cloak.store(0, Ordering::Relaxed);
        self.focus_activate.store(0, Ordering::Relaxed);
        self.cross_process_msgs.store(0, Ordering::Relaxed);
        self.window_props.store(0, Ordering::Relaxed);
    }

    fn add(&self, delta: OpDelta) {
        if delta.raw_api_calls != 0 {
            self.raw_api_calls
                .fetch_add(delta.raw_api_calls, Ordering::Relaxed);
        }
        if delta.move_resize != 0 {
            self.move_resize
                .fetch_add(delta.move_resize, Ordering::Relaxed);
        }
        if delta.z_order != 0 {
            self.z_order.fetch_add(delta.z_order, Ordering::Relaxed);
        }
        if delta.style != 0 {
            self.style.fetch_add(delta.style, Ordering::Relaxed);
        }
        if delta.show_hide != 0 {
            self.show_hide.fetch_add(delta.show_hide, Ordering::Relaxed);
        }
        if delta.cloak != 0 {
            self.cloak.fetch_add(delta.cloak, Ordering::Relaxed);
        }
        if delta.focus_activate != 0 {
            self.focus_activate
                .fetch_add(delta.focus_activate, Ordering::Relaxed);
        }
        if delta.cross_process_msgs != 0 {
            self.cross_process_msgs
                .fetch_add(delta.cross_process_msgs, Ordering::Relaxed);
        }
        if delta.window_props != 0 {
            self.window_props
                .fetch_add(delta.window_props, Ordering::Relaxed);
        }
    }

    fn load(&self) -> WindowOpCounters {
        WindowOpCounters {
            raw_api_calls: self.raw_api_calls.load(Ordering::Relaxed),
            move_resize: self.move_resize.load(Ordering::Relaxed),
            z_order: self.z_order.load(Ordering::Relaxed),
            style: self.style.load(Ordering::Relaxed),
            show_hide: self.show_hide.load(Ordering::Relaxed),
            cloak: self.cloak.load(Ordering::Relaxed),
            focus_activate: self.focus_activate.load(Ordering::Relaxed),
            cross_process_msgs: self.cross_process_msgs.load(Ordering::Relaxed),
            window_props: self.window_props.load(Ordering::Relaxed),
        }
    }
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

/// Per-call-site breakdown emitted when `trace_sites` is enabled on [`WindowOpsScope`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteCount {
    pub site: &'static str,
    pub api: &'static str,
    pub foreign: bool,
    pub count: u64,
    pub move_resize: u64,
    pub z_order: u64,
    pub style: u64,
    pub show_hide: u64,
    pub cloak: u64,
    pub focus_activate: u64,
    pub cross_process_msgs: u64,
    pub window_props: u64,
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

/// Exclusive process-global recording scope. Disables telemetry cleanly on drop.
pub struct WindowOpsScope {
    _guard: MutexGuard<'static, ()>,
}

impl WindowOpsScope {
    /// Start a new recording scope, clearing all previous counters.
    /// Blocks until any active scope finishes.
    pub fn start(trace_sites: bool) -> Self {
        let guard = SCOPE_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        reset_all_counters();
        #[cfg(test)]
        TEST_THREAD_FILTER.store(0, Ordering::Release);
        TRACE_SITES.store(trace_sites, Ordering::Release);
        ENABLED.store(true, Ordering::Release);
        Self { _guard: guard }
    }

    #[cfg(test)]
    fn start_for_current_thread_test(trace_sites: bool) -> Self {
        let guard = SCOPE_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        reset_all_counters();
        TEST_THREAD_FILTER.store(current_thread_token(), Ordering::Release);
        TRACE_SITES.store(trace_sites, Ordering::Release);
        ENABLED.store(true, Ordering::Release);
        Self { _guard: guard }
    }

    /// Capture the current counters without ending the recording scope.
    pub fn snapshot(&self) -> WindowOpsSnapshot {
        read_snapshot()
    }

    /// Stop recording and return the final snapshot.
    pub fn finish(self) -> WindowOpsSnapshot {
        ENABLED.store(false, Ordering::Release);
        TRACE_SITES.store(false, Ordering::Release);
        #[cfg(test)]
        TEST_THREAD_FILTER.store(0, Ordering::Release);
        read_snapshot()
    }
}

impl Drop for WindowOpsScope {
    fn drop(&mut self) {
        ENABLED.store(false, Ordering::Release);
        TRACE_SITES.store(false, Ordering::Release);
        #[cfg(test)]
        TEST_THREAD_FILTER.store(0, Ordering::Release);
    }
}

fn reset_all_counters() {
    FOREIGN.reset();
    SELF_OPS.reset();
    INVALID_HWND_CALLS.store(0, Ordering::Relaxed);
    DEFER_BATCH_COMMITS.store(0, Ordering::Relaxed);
    SHELL_TASKBAR_OPS.store(0, Ordering::Relaxed);
    DWM_THUMBNAIL_OPS.store(0, Ordering::Relaxed);
    SNAPSHOT_CAPTURES.store(0, Ordering::Relaxed);
    SITES
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
        .clear();
}

fn read_snapshot() -> WindowOpsSnapshot {
    let mut sites: Vec<SiteCount> = SITES
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex)
        .iter()
        .map(|(&(site, api, foreign), totals)| SiteCount {
            site,
            api,
            foreign,
            count: totals.count,
            move_resize: totals.move_resize,
            z_order: totals.z_order,
            style: totals.style,
            show_hide: totals.show_hide,
            cloak: totals.cloak,
            focus_activate: totals.focus_activate,
            cross_process_msgs: totals.cross_process_msgs,
            window_props: totals.window_props,
        })
        .collect();
    sites.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| a.site.cmp(b.site))
            .then_with(|| a.api.cmp(b.api))
            .then_with(|| b.foreign.cmp(&a.foreign))
    });
    WindowOpsSnapshot {
        foreign: FOREIGN.load(),
        self_ops: SELF_OPS.load(),
        invalid_hwnd_calls: INVALID_HWND_CALLS.load(Ordering::Relaxed),
        defer_batch_commits: DEFER_BATCH_COMMITS.load(Ordering::Relaxed),
        shell_taskbar_ops: SHELL_TASKBAR_OPS.load(Ordering::Relaxed),
        dwm_thumbnail_ops: DWM_THUMBNAIL_OPS.load(Ordering::Relaxed),
        snapshot_captures: SNAPSHOT_CAPTURES.load(Ordering::Relaxed),
        sites,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct OpDelta {
    raw_api_calls: u64,
    move_resize: u64,
    z_order: u64,
    style: u64,
    show_hide: u64,
    cloak: u64,
    focus_activate: u64,
    cross_process_msgs: u64,
    window_props: u64,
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

fn decode_swp_flags(flags: SET_WINDOW_POS_FLAGS) -> OpDelta {
    let move_resize =
        u64::from((flags.0 & (SWP_NOMOVE.0 | SWP_NOSIZE.0)) != (SWP_NOMOVE.0 | SWP_NOSIZE.0));
    let z_order = u64::from((flags.0 & SWP_NOZORDER.0) == 0);
    let style = u64::from((flags.0 & SWP_FRAMECHANGED.0) != 0);
    let show_hide = u64::from((flags.0 & (SWP_SHOWWINDOW.0 | SWP_HIDEWINDOW.0)) != 0);
    OpDelta {
        raw_api_calls: 1,
        move_resize,
        z_order,
        style,
        show_hide,
        ..Default::default()
    }
}

#[cfg(test)]
fn current_thread_token() -> u64 {
    unsafe { windows::Win32::System::Threading::GetCurrentThreadId() as u64 }
}

#[inline]
fn passes_test_thread_filter() -> bool {
    #[cfg(test)]
    {
        let filter = TEST_THREAD_FILTER.load(Ordering::Relaxed);
        filter == 0 || filter == current_thread_token()
    }
    #[cfg(not(test))]
    {
        true
    }
}

fn record_for_owner(site: &'static str, api: &'static str, owner: TargetOwner, delta: OpDelta) {
    if !passes_test_thread_filter() {
        return;
    }
    let foreign = match owner {
        TargetOwner::Foreign => {
            FOREIGN.add(delta);
            true
        }
        TargetOwner::SelfProc => {
            SELF_OPS.add(delta);
            false
        }
        TargetOwner::Invalid => {
            INVALID_HWND_CALLS.fetch_add(1, Ordering::Relaxed);
            return;
        }
    };
    if TRACE_SITES.load(Ordering::Relaxed) {
        let mut map = SITES.lock().unwrap_or_else(crate::recover_poisoned_mutex);
        let entry = map.entry((site, api, foreign)).or_default();
        entry.count += 1;
        entry.move_resize += delta.move_resize;
        entry.z_order += delta.z_order;
        entry.style += delta.style;
        entry.show_hide += delta.show_hide;
        entry.cloak += delta.cloak;
        entry.focus_activate += delta.focus_activate;
        entry.cross_process_msgs += delta.cross_process_msgs;
        entry.window_props += delta.window_props;
    }
}

#[cold]
#[inline(never)]
fn record_hwnd_op_slow(site: &'static str, api: &'static str, hwnd: HWND, delta: OpDelta) {
    let owner = classify_hwnd(hwnd);
    record_for_owner(site, api, owner, delta);
}

#[cold]
#[inline(never)]
fn record_swp_slow(site: &'static str, api: &'static str, hwnd: HWND, flags: SET_WINDOW_POS_FLAGS) {
    let owner = classify_hwnd(hwnd);
    let delta = decode_swp_flags(flags);
    record_for_owner(site, api, owner, delta);
}

#[inline]
pub(crate) fn record_set_window_pos(site: &'static str, hwnd: HWND, flags: SET_WINDOW_POS_FLAGS) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_swp_slow(site, "SetWindowPos", hwnd, flags);
}

#[inline]
pub(crate) fn record_defer_window_pos(site: &'static str, hwnd: HWND, flags: SET_WINDOW_POS_FLAGS) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_swp_slow(site, "DeferWindowPos", hwnd, flags);
}

#[inline]
pub(crate) fn record_end_defer_window_pos() {
    if !ENABLED.load(Ordering::Relaxed) || !passes_test_thread_filter() {
        return;
    }
    DEFER_BATCH_COMMITS.fetch_add(1, Ordering::Relaxed);
}

#[allow(dead_code)]
#[inline]
pub(crate) fn record_move_window(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "MoveWindow",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            move_resize: 1,
            ..Default::default()
        },
    );
}

#[allow(dead_code)]
#[inline]
pub(crate) fn record_set_window_placement(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SetWindowPlacement",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            move_resize: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_bring_window_to_top(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "BringWindowToTop",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            z_order: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_foreground_window(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SetForegroundWindow",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            focus_activate: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_show_window(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "ShowWindow",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            show_hide: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_show_window_async(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "ShowWindowAsync",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            show_hide: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_window_long(site: &'static str, hwnd: HWND, index: WINDOW_LONG_PTR_INDEX) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if index != GWL_STYLE && index != GWL_EXSTYLE {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SetWindowLongW",
        hwnd,
        OpDelta {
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
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    if index != GWL_STYLE && index != GWL_EXSTYLE {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SetWindowLongPtrW",
        hwnd,
        OpDelta {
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
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let delta = if attr == DWMWA_CLOAK_ATTR {
        OpDelta {
            raw_api_calls: 1,
            cloak: 1,
            ..Default::default()
        }
    } else {
        OpDelta {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        }
    };
    record_hwnd_op_slow(site, "DwmSetWindowAttribute", hwnd, delta);
}

#[inline]
pub(crate) fn record_set_layered_window_attributes(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SetLayeredWindowAttributes",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        },
    );
}

#[allow(dead_code)]
#[inline]
pub(crate) fn record_set_window_rgn(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SetWindowRgn",
        hwnd,
        OpDelta {
            raw_api_calls: 1,
            style: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_send_message_timeout(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SendMessageTimeoutW",
        hwnd,
        OpDelta {
            cross_process_msgs: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_post_message(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "PostMessageW",
        hwnd,
        OpDelta {
            cross_process_msgs: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_set_prop(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "SetPropW",
        hwnd,
        OpDelta {
            window_props: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_remove_prop(site: &'static str, hwnd: HWND) {
    if !ENABLED.load(Ordering::Relaxed) {
        return;
    }
    record_hwnd_op_slow(
        site,
        "RemovePropW",
        hwnd,
        OpDelta {
            window_props: 1,
            ..Default::default()
        },
    );
}

#[inline]
pub(crate) fn record_shell_taskbar_op() {
    if !ENABLED.load(Ordering::Relaxed) || !passes_test_thread_filter() {
        return;
    }
    SHELL_TASKBAR_OPS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn record_dwm_thumbnail_op() {
    if !ENABLED.load(Ordering::Relaxed) || !passes_test_thread_filter() {
        return;
    }
    DWM_THUMBNAIL_OPS.fetch_add(1, Ordering::Relaxed);
}

#[inline]
pub(crate) fn record_snapshot_capture() {
    if !ENABLED.load(Ordering::Relaxed) || !passes_test_thread_filter() {
        return;
    }
    SNAPSHOT_CAPTURES.fetch_add(1, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use windows::core::w;
    use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetShellWindow, GWLP_USERDATA, GWLP_WNDPROC,
        SET_WINDOW_POS_FLAGS, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, WINDOW_EX_STYLE, WS_POPUP,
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
    fn disabled_fast_path_records_nothing() {
        let _guard = SCOPE_LOCK
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        ENABLED.store(false, Ordering::Release);
        TRACE_SITES.store(false, Ordering::Release);
        reset_all_counters();

        let dummy = DummyWindow::new();
        let null_hwnd = HWND(std::ptr::null_mut());

        record_set_window_pos("test::disabled", dummy.0, SWP_FRAMECHANGED | SWP_SHOWWINDOW);
        record_set_window_pos("test::disabled_null", null_hwnd, SWP_NOACTIVATE);
        record_defer_window_pos("test::disabled_defer", dummy.0, SWP_NOACTIVATE);
        record_end_defer_window_pos();
        record_move_window("test::disabled_move", dummy.0);
        record_set_window_placement("test::disabled_place", dummy.0);
        record_bring_window_to_top("test::disabled_top", dummy.0);
        record_set_foreground_window("test::disabled_fg", dummy.0);
        record_show_window("test::disabled_show", dummy.0);
        record_show_window_async("test::disabled_show_async", dummy.0);
        record_set_window_long("test::disabled_style", dummy.0, GWL_STYLE);
        record_set_window_long_ptr("test::disabled_exstyle", dummy.0, GWL_EXSTYLE);
        record_dwm_set_window_attribute("test::disabled_cloak", dummy.0, DWMWA_CLOAK_ATTR);
        record_dwm_set_window_attribute("test::disabled_dwm", dummy.0, DWMWA_BORDER_COLOR);
        record_set_layered_window_attributes("test::disabled_layered", dummy.0);
        record_set_window_rgn("test::disabled_rgn", dummy.0);
        record_send_message_timeout("test::disabled_smto", dummy.0);
        record_post_message("test::disabled_post", dummy.0);
        record_set_prop("test::disabled_set_prop", dummy.0);
        record_remove_prop("test::disabled_rem_prop", dummy.0);
        record_shell_taskbar_op();
        record_dwm_thumbnail_op();
        record_snapshot_capture();

        assert_eq!(read_snapshot(), WindowOpsSnapshot::default());
    }

    #[test]
    fn swp_flag_decoding_covers_all_categories_combined_and_noop() {
        // No-op SetWindowPos: raw_api_calls = 1, all categories = 0.
        let noop = decode_swp_flags(SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        assert_eq!(
            noop,
            OpDelta {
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
            OpDelta {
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
        let scope = WindowOpsScope::start_for_current_thread_test(true);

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

        let mid = scope.snapshot();
        let snap = scope.finish();
        assert_eq!(mid, snap);

        assert_eq!(snap.foreign, WindowOpCounters::default());
        assert_eq!(snap.invalid_hwnd_calls, 0);
        assert_eq!(snap.defer_batch_commits, 1);
        assert_eq!(snap.shell_taskbar_ops, 1);
        assert_eq!(snap.dwm_thumbnail_ops, 2);
        assert_eq!(snap.snapshot_captures, 1);

        let s = snap.self_ops;
        assert_eq!(s.raw_api_calls, 16);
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
        assert_eq!(s.total_all_xproc(), 16 + 2 + 2);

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
            snap.sites.iter().map(|sc| sc.count).sum::<u64>(),
            s.total_all_xproc()
        );
    }

    #[test]
    fn null_hwnd_counts_as_invalid_without_probing_destroyed_handles() {
        let scope = WindowOpsScope::start_for_current_thread_test(true);
        let null_hwnd = HWND(std::ptr::null_mut());

        record_set_window_pos("t::null_swp", null_hwnd, SWP_NOACTIVATE);
        record_send_message_timeout("t::null_smto", null_hwnd);
        record_set_prop("t::null_prop", null_hwnd);
        record_dwm_set_window_attribute("t::null_dwm", null_hwnd, DWMWA_CLOAK_ATTR);
        // Non-style SetWindowLongW still short-circuits before PID lookup.
        record_set_window_long("t::null_ignored", null_hwnd, GWLP_USERDATA);
        record_set_window_long("t::null_style", null_hwnd, GWL_STYLE);

        let snap = scope.finish();
        assert_eq!(snap.invalid_hwnd_calls, 5);
        assert_eq!(snap.foreign, WindowOpCounters::default());
        assert_eq!(snap.self_ops, WindowOpCounters::default());
        assert!(snap.sites.is_empty());
    }

    #[test]
    fn process_classification_distinguishes_foreign_self_and_invalid() {
        let own = own_pid();
        let synthetic_foreign = if own == u32::MAX { 1 } else { own + 1 };

        assert_eq!(classify_pid(0, own), TargetOwner::Invalid);
        assert_eq!(classify_pid(own, own), TargetOwner::SelfProc);
        assert_eq!(classify_pid(synthetic_foreign, own), TargetOwner::Foreign);

        let dummy = DummyWindow::new();
        assert_eq!(classify_hwnd(dummy.0), TargetOwner::SelfProc);
        assert_eq!(
            classify_hwnd(HWND(std::ptr::null_mut())),
            TargetOwner::Invalid
        );

        // Read-only GetWindowThreadProcessId check on shell window if present (never mutates it).
        let shell = unsafe { GetShellWindow() };
        if !shell.0.is_null() {
            assert_eq!(classify_hwnd(shell), TargetOwner::Foreign);
        }

        // Verify foreign counter & site accumulation via owner classification without mutating any foreign HWND.
        let scope = WindowOpsScope::start_for_current_thread_test(true);
        record_for_owner(
            "t::foreign_swp",
            "SetWindowPos",
            classify_pid(synthetic_foreign, own),
            decode_swp_flags(SWP_NOZORDER | SWP_NOACTIVATE),
        );
        record_for_owner(
            "t::foreign_msg",
            "SendMessageTimeoutW",
            classify_pid(synthetic_foreign, own),
            OpDelta {
                cross_process_msgs: 1,
                ..Default::default()
            },
        );
        let snap = scope.finish();
        assert_eq!(snap.foreign.raw_api_calls, 1);
        assert_eq!(snap.foreign.move_resize, 1);
        assert_eq!(snap.foreign.cross_process_msgs, 1);
        assert_eq!(snap.foreign.total_all_xproc(), 2);
        assert_eq!(snap.self_ops, WindowOpCounters::default());
        assert_eq!(snap.sites.len(), 2);
        assert!(snap.sites.iter().all(|sc| sc.foreign));
    }

    #[test]
    fn scope_drop_disables_recording_on_panic_and_respects_trace_sites_false() {
        let dummy = DummyWindow::new();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _scope = WindowOpsScope::start(true);
            record_set_window_pos("t::before_panic", dummy.0, SWP_NOACTIVATE);
            panic!("simulated panic inside WindowOpsScope");
        }));
        assert!(panicked.is_err());
        {
            let _guard = SCOPE_LOCK
                .lock()
                .unwrap_or_else(crate::recover_poisoned_mutex);
            assert!(!ENABLED.load(Ordering::Acquire));
            assert!(!TRACE_SITES.load(Ordering::Acquire));
        }

        let scope = WindowOpsScope::start_for_current_thread_test(false);
        record_set_window_pos("t::no_trace", dummy.0, SWP_NOZORDER | SWP_NOACTIVATE);
        let snap = scope.finish();
        assert_eq!(snap.self_ops.raw_api_calls, 1);
        assert_eq!(snap.self_ops.move_resize, 1);
        assert!(snap.sites.is_empty());
    }

    #[test]
    fn public_scope_records_across_threads() {
        let dummy = DummyWindow::new();
        let hwnd_raw = dummy.0 .0 as usize;
        let scope = WindowOpsScope::start(true);
        std::thread::spawn(move || {
            let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
            record_set_window_pos("t::cross_thread_swp", hwnd, SWP_NOZORDER | SWP_NOACTIVATE);
        })
        .join()
        .expect("join recorder thread");
        let snap = scope.finish();
        let site = snap
            .sites
            .iter()
            .find(|sc| sc.site == "t::cross_thread_swp")
            .expect("cross-thread call must be recorded by public WindowOpsScope::start");
        assert_eq!(site.api, "SetWindowPos");
        assert!(!site.foreign);
        assert_eq!(site.count, 1);
        assert_eq!(site.move_resize, 1);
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
            if matches!(file_name, "window_ops.rs" | "clipping_proof.rs") {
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
