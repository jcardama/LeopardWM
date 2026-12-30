use crate::enumeration::TopLevelWindowIdCollection;
use crate::window_identity::{capture_window_identity, window_identity_matches, WindowIdentity};
use leopardwm_core_layout::WindowId;
use std::collections::HashSet;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex, TryLockError};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::WindowsAndMessaging::{
    GetPropW, GetTopWindow, GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, RemovePropW, SetPropW, SetWindowPos, GWL_EXSTYLE, GW_HWNDNEXT,
    GW_OWNER, HWND_NOTOPMOST, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, WS_EX_TOPMOST,
};

const RECORD: windows::core::PCWSTR = w!("LeopardWMFloatingTopmost");
/// The part of recover()'s budget kept for issuing demotions after the gate poll.
const ISSUE_WAIT: Duration = Duration::from_millis(50);
static RECOVERING: AtomicBool = AtomicBool::new(false);
static GATE: Mutex<Registry> = Mutex::new(Registry { owned: Vec::new() });

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloatTarget {
    pub id: WindowId,
    pub lifetime: u64,
}

#[derive(Debug, Default)]
pub struct Report {
    pub set: Vec<WindowId>,
    pub cleared: Vec<WindowId>,
    pub skipped: Vec<(WindowId, &'static str)>,
    pub owned: usize,
    pub retry: bool,
}

struct Owned {
    id: WindowId,
    restore: Vec<(WindowId, WindowIdentity)>,
    clearing: bool,
}

struct Registry {
    owned: Vec<Owned>,
}

#[derive(Clone, Copy)]
enum Band {
    Top,
    NotTop,
}

fn hwnd(id: WindowId) -> Option<HWND> {
    let window = crate::window_id_to_hwnd(id).ok()?;
    unsafe { IsWindow(Some(window)).as_bool() }.then_some(window)
}

fn marked(window: HWND) -> bool {
    !unsafe { GetPropW(window, RECORD) }.0.is_null()
}

pub(crate) fn is_topmost(window: HWND) -> bool {
    unsafe { GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

fn has_topmost_owner(window: HWND) -> bool {
    let mut owner = unsafe { GetWindow(window, GW_OWNER).ok() };
    while let Some(current) = owner.filter(|w| !w.is_invalid()) {
        if is_topmost(current) {
            return true;
        }
        owner = unsafe { GetWindow(current, GW_OWNER).ok() };
    }
    false
}

fn is_owned_by(window: HWND, ancestor: HWND) -> bool {
    crate::window_query::is_owned_by(window, ancestor)
}

fn visible(window: HWND) -> bool {
    let mut cloaked = 0u32;
    unsafe {
        IsWindowVisible(window).as_bool()
            && !IsIconic(window).as_bool()
            && DwmGetWindowAttribute(
                window,
                DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut c_void,
                std::mem::size_of::<u32>() as u32,
            )
            .is_ok()
            && cloaked == 0
    }
}

fn position(window: HWND, band: Band, asynchronous: bool) -> bool {
    let after = match band {
        Band::Top => HWND_TOPMOST,
        Band::NotTop => HWND_NOTOPMOST,
    };
    let mut flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
    if asynchronous {
        flags |= SWP_ASYNCWINDOWPOS;
    }
    let site = if asynchronous {
        "floating_topmost::emergency_demote"
    } else {
        "floating_topmost::set_band"
    };
    crate::window_ops::record_set_window_pos(site, window, flags);
    unsafe { SetWindowPos(window, Some(after), 0, 0, 0, 0, flags).is_ok() }
}

fn set_band(_registry: &mut Registry, window: HWND, band: Band) -> bool {
    if hwnd(window.0 as usize as u64).is_none() || has_topmost_owner(window) {
        return false;
    }
    position(window, band, false)
}

/// Reuse only failed GUI-thread probes within a reconcile phase. A band change
/// reaches owned windows synchronously, so one stuck thread can block the write.
fn tree_answers(
    window: HWND,
    all: &TopLevelWindowIdCollection,
    probed_threads: &mut HashSet<u32>,
) -> bool {
    all.error.is_none()
        && std::iter::once(window)
            .chain(
                all.window_ids
                    .iter()
                    .copied()
                    .filter_map(hwnd)
                    .filter(|candidate| is_owned_by(*candidate, window)),
            )
            .all(|member| {
                let thread = unsafe { GetWindowThreadProcessId(member, None) };
                if thread == 0 || probed_threads.contains(&thread) {
                    return false;
                }
                if crate::placement::placement_owner_answers(member, 50) {
                    true
                } else {
                    probed_threads.insert(thread);
                    false
                }
            })
}

fn emergency_demote(id: WindowId) {
    let Some(window) = hwnd(id) else {
        tracing::debug!(
            hwnd = id,
            reason = "window gone",
            "floating topmost demotion not requested"
        );
        return;
    };
    // The record is read last: one removed since the band was read cancels the write.
    let skipped = if !is_topmost(window) {
        Some("not topmost")
    } else if has_topmost_owner(window) {
        Some("topmost owner")
    } else if !marked(window) {
        Some("no record")
    } else {
        None
    };
    if let Some(reason) = skipped {
        tracing::debug!(hwnd = id, reason, "floating topmost demotion not requested");
    } else if position(window, Band::NotTop, true) {
        // Queued only: the owner applies it when it next pumps messages.
        tracing::debug!(hwnd = id, "floating topmost demotion queued");
    } else {
        tracing::debug!(hwnd = id, "floating topmost demotion request failed");
    }
}

/// Every top-level window, front to back.
pub fn z_order() -> Vec<WindowId> {
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    let mut next = unsafe { GetTopWindow(None).ok() };
    while let Some(window) = next.filter(|w| !w.is_invalid()) {
        let id = window.0 as usize as u64;
        if !seen.insert(id) {
            break;
        }
        result.push(id);
        next = unsafe { GetWindow(window, GW_HWNDNEXT).ok() };
    }
    result
}

fn order_clears(ids: impl IntoIterator<Item = WindowId>, z: &[WindowId]) -> Vec<WindowId> {
    let mut remaining: HashSet<_> = ids.into_iter().filter(|id| *id != 0).collect();
    let mut result: Vec<_> = z
        .iter()
        .rev()
        .copied()
        .filter(|id| remaining.remove(id))
        .collect();
    let mut missing: Vec<_> = remaining.into_iter().collect();
    missing.sort_unstable();
    result.extend(missing);
    result
}

fn promotion_valid(target: FloatTarget, expected_mark: bool) -> Option<HWND> {
    let window = hwnd(target.id)?;
    (crate::read_managed_lifetime_token(target.id).ok().flatten() == Some(target.lifetime)
        && visible(window)
        && marked(window) == expected_mark
        && !has_topmost_owner(window)
        && !RECOVERING.load(Ordering::SeqCst))
    .then_some(window)
}

/// Makes a window the writer does not own yet topmost. The record and the registry entry are
/// written before the window is touched, and withdrawn again if the promotion aborts while the
/// window is not topmost: a stale record would let a later clear demote topmost the app set
/// itself. A record on a window that did become topmost stays, so a clear can still demote it.
fn promote_unowned(
    registry: &mut Registry,
    id: WindowId,
    window: HWND,
    restore: Vec<(WindowId, WindowIdentity)>,
    still_valid: impl FnOnce() -> bool,
    write: impl FnOnce(&mut Registry) -> bool,
) -> bool {
    if is_topmost(window) {
        return false;
    }
    crate::window_ops::record_set_prop("floating_topmost::mark_prop", window);
    if unsafe {
        SetPropW(
            window,
            RECORD,
            Some(HANDLE(std::ptr::without_provenance_mut(1))),
        )
    }
    .is_err()
    {
        return false;
    }
    registry.owned.push(Owned {
        id,
        restore,
        clearing: false,
    });
    // Without a write, any topmost now is the app's own; with one, topmost may be ours.
    let wrote = still_valid();
    let promoted = wrote && write(registry);
    if !promoted && !(wrote && is_topmost(window)) {
        crate::window_ops::record_remove_prop("floating_topmost::rollback_prop", window);
        let _ = unsafe { RemovePropW(window, RECORD) };
        registry.owned.retain(|entry| entry.id != id);
    }
    promoted
}

fn clear_one(
    registry: &mut Registry,
    id: WindowId,
    report: &mut Report,
    reason: &str,
    snapshot: &mut Option<TopLevelWindowIdCollection>,
    probed_threads: &mut HashSet<u32>,
) {
    let Some(index) = registry.owned.iter().position(|entry| entry.id == id) else {
        return;
    };
    let Some(window) = hwnd(id) else {
        registry.owned.remove(index);
        return;
    };
    if !marked(window) {
        registry.owned.remove(index);
        return;
    }
    if !is_topmost(window) {
        crate::window_ops::record_remove_prop("floating_topmost::clear_stale_prop", window);
        let _ = unsafe { RemovePropW(window, RECORD) };
        registry.owned.remove(index);
        report.cleared.push(id);
        return;
    }
    if has_topmost_owner(window) {
        report.retry = true;
        return;
    }
    let answers = tree_answers(
        window,
        snapshot.get_or_insert_with(crate::collect_all_top_level_window_ids),
        probed_threads,
    );
    if hwnd(id).is_none() || !marked(window) || has_topmost_owner(window) {
        report.retry = true;
        return;
    }
    if !answers {
        // Nothing is written while any thread in the tree is stuck; a later pass tries again.
        registry.owned[index].clearing = true;
        report.retry = true;
        return;
    }
    if set_band(registry, window, Band::NotTop) {
        for (child, identity) in registry.owned[index].restore.clone() {
            let Some(child) = hwnd(child) else { continue };
            // Each popup is restored on its own merits: one that is stuck is left alone.
            if !crate::placement::placement_owner_answers(child, 50) {
                continue;
            }
            if !RECOVERING.load(Ordering::SeqCst)
                && window_identity_matches(child, identity)
                && is_owned_by(child, window)
                && !marked(child)
                && !has_topmost_owner(child)
            {
                let _ = set_band(registry, child, Band::Top);
            }
        }
    }
    if hwnd(id).is_some() && marked(window) && !is_topmost(window) {
        crate::window_ops::record_remove_prop("floating_topmost::clear_prop", window);
        let _ = unsafe { RemovePropW(window, RECORD) };
        registry.owned.remove(index);
        report.cleared.push(id);
        tracing::debug!(hwnd = id, reason, "floating topmost cleared");
    } else {
        registry.owned[index].clearing = true;
        report.retry = true;
    }
}

/// Reconciles daemon-owned floating windows, ordered by their current z-order.
pub fn reconcile(desired: &[FloatTarget], verify: bool, reason: &str) -> Report {
    let mut registry = GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut report = Report::default();
    let wanted: HashSet<_> = desired.iter().map(|target| target.id).collect();
    registry.owned.retain(|entry| hwnd(entry.id).is_some());
    let mut clear = Vec::new();
    for entry in &mut registry.owned {
        let Some(window) = hwnd(entry.id) else {
            continue;
        };
        if !marked(window) {
            continue;
        }
        if entry.clearing
            || RECOVERING.load(Ordering::SeqCst)
            || !wanted.contains(&entry.id)
            || (verify && !visible(window))
        {
            clear.push(entry.id);
        }
    }
    registry
        .owned
        .retain(|entry| hwnd(entry.id).is_some_and(marked));
    if !clear.is_empty() {
        let mut snapshot = None;
        let mut clear_probed_threads = HashSet::new();
        for id in order_clears(clear, &z_order()) {
            clear_one(
                &mut registry,
                id,
                &mut report,
                reason,
                &mut snapshot,
                &mut clear_probed_threads,
            );
        }
    }
    if !RECOVERING.load(Ordering::SeqCst) {
        let mut needs_write = false;
        for target in desired {
            let owned = registry.owned.iter().find(|entry| entry.id == target.id);
            if owned.is_some_and(|entry| entry.clearing) {
                report.retry = true;
                continue;
            }
            if let Some(window) = promotion_valid(*target, owned.is_some()) {
                if owned.is_none() && !is_topmost(window)
                    || verify && owned.is_some() && !is_topmost(window)
                {
                    needs_write = true;
                }
            }
        }
        if needs_write {
            let all = crate::collect_all_top_level_window_ids();
            if all.error.is_some() {
                report.retry = true;
            } else {
                let ids = order_clears(desired.iter().map(|target| target.id), &z_order());
                let mut promote_probed_threads = HashSet::new();
                for id in ids {
                    let Some(target) = desired.iter().find(|target| target.id == id).copied()
                    else {
                        continue;
                    };
                    let owned = registry.owned.iter().position(|entry| entry.id == id);
                    if owned.is_some_and(|index| registry.owned[index].clearing) {
                        continue;
                    }
                    let Some(window) = promotion_valid(target, owned.is_some()) else {
                        report.skipped.push((id, "invalid or ineligible"));
                        continue;
                    };
                    if owned.is_none() && is_topmost(window) {
                        report.skipped.push((id, "already topmost"));
                        continue;
                    }
                    if !tree_answers(window, &all, &mut promote_probed_threads) {
                        report.retry = true;
                        report.skipped.push((id, "unresponsive owner"));
                        continue;
                    }
                    let restore = if owned.is_none() {
                        all.window_ids
                            .iter()
                            .filter_map(|child| {
                                let child_window = hwnd(*child)?;
                                (is_owned_by(child_window, window) && is_topmost(child_window))
                                    .then(|| {
                                        capture_window_identity(child_window)
                                            .map(|identity| (*child, identity))
                                    })
                                    .flatten()
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let Some(window) = promotion_valid(target, owned.is_some()) else {
                        report.skipped.push((id, "invalid or ineligible"));
                        continue;
                    };
                    let still_valid = || promotion_valid(target, true).is_some();
                    let write = |registry: &mut Registry| set_band(registry, window, Band::Top);
                    let promoted = if owned.is_none() {
                        promote_unowned(&mut registry, id, window, restore, still_valid, write)
                    } else {
                        still_valid() && write(&mut registry)
                    };
                    if promoted {
                        report.set.push(id);
                        tracing::debug!(hwnd = id, reason, "floating topmost set");
                    } else {
                        report.retry = true;
                    }
                }
            }
        }
    }
    if RECOVERING.load(Ordering::SeqCst) {
        let mut snapshot = None;
        let mut recover_probed_threads = HashSet::new();
        let ids = order_clears(registry.owned.iter().map(|entry| entry.id), &z_order());
        for id in ids {
            clear_one(
                &mut registry,
                id,
                &mut report,
                reason,
                &mut snapshot,
                &mut recover_probed_threads,
            );
        }
    }
    report.owned = registry.owned.len();
    report
}

pub enum Scope<'a> {
    Desktop,
    Only(&'a [WindowId]),
}

/// Permanently prevents further promotion in this process.
pub fn begin_recovery() {
    RECOVERING.store(true, Ordering::SeqCst);
}

fn marked_in_scope(scope: Scope<'_>) -> Vec<WindowId> {
    let supplied = match scope {
        Scope::Desktop => None,
        Scope::Only(ids) => Some(ids.iter().copied().collect::<HashSet<_>>()),
    };
    let all = crate::collect_all_top_level_window_ids();
    let ids = all.window_ids.into_iter().filter(|id| {
        supplied.as_ref().is_none_or(|set| set.contains(id)) && hwnd(*id).is_some_and(marked)
    });
    order_clears(ids, &z_order())
}

fn issue_async(ids: Vec<WindowId>, deadline: Instant) {
    if ids.is_empty() {
        return;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let fallback = ids.clone();
    let started = std::thread::Builder::new()
        .name("floating-topmost-recovery".into())
        .spawn(move || {
            for id in ids {
                emergency_demote(id);
            }
            let _ = tx.send(());
        });
    if started.is_err() {
        // If a thread cannot be created, the caller's input queue may make this block.
        for id in fallback {
            emergency_demote(id);
        }
    } else {
        let _ = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

/// Terminal recovery. Requests only asynchronous demotions and never waits for the gate indefinitely.
pub fn recover(scope: Scope<'_>, outer: Option<Instant>) {
    begin_recovery();
    let now = Instant::now();
    let deadline = outer
        .unwrap_or(now + Duration::from_millis(200))
        .min(now + Duration::from_millis(200));
    // The gate poll stops early enough to leave the issuer its share of the budget.
    let poll_until = deadline.checked_sub(ISSUE_WAIT).unwrap_or(now);
    let mut gate = loop {
        match GATE.try_lock() {
            Ok(guard) => break Some(guard),
            Err(TryLockError::Poisoned(error)) => break Some(error.into_inner()),
            Err(TryLockError::WouldBlock) => {
                let remaining = poll_until.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break None;
                }
                std::thread::sleep(remaining.min(Duration::from_millis(5)));
            }
        }
    };
    let ids = marked_in_scope(scope);
    issue_async(ids.clone(), deadline);
    if let Some(registry) = gate.as_mut() {
        for id in &ids {
            if let Some(window) = hwnd(*id) {
                if marked(window) && !is_topmost(window) {
                    crate::window_ops::record_remove_prop(
                        "floating_topmost::recover_remove_prop",
                        window,
                    );
                    let _ = unsafe { RemovePropW(window, RECORD) };
                }
            }
        }
        registry
            .owned
            .retain(|entry| !ids.contains(&entry.id) || hwnd(entry.id).is_some_and(marked));
        for entry in &mut registry.owned {
            if ids.contains(&entry.id) {
                entry.clearing = true;
            }
        }
    }
}

/// Adopt records left by an earlier daemon after duplicate-instance detection.
/// Writes nothing: reconcile demotes the adopted windows synchronously once their owners answer.
pub fn adopt_orphans() {
    let mut registry = GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let ids = marked_in_scope(Scope::Desktop);
    for id in &ids {
        if let Some(entry) = registry.owned.iter_mut().find(|entry| entry.id == *id) {
            entry.clearing = true;
        } else {
            registry.owned.push(Owned {
                id: *id,
                restore: Vec::new(),
                clearing: true,
            });
        }
    }
}

/// Request demotion without changing records; suitable for a separate recovery process.
pub fn demote_marked_async() {
    let ids = marked_in_scope(Scope::Desktop);
    issue_async(ids, Instant::now() + Duration::from_millis(150));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{MutexGuard, RwLockReadGuard};
    use windows::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetWindowRect, PeekMessageW, PostMessageW, PostThreadMessageW, RegisterClassW, ShowWindow,
        MSG, PM_NOREMOVE, PM_REMOVE, SWP_NOZORDER, SW_HIDE, SW_SHOW, WM_APP, WM_NULL, WM_QUIT,
        WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WNDCLASSW, WS_POPUP, WS_VISIBLE,
    };

    #[link(name = "user32")]
    unsafe extern "system" {
        fn CreateDesktopW(
            name: *const u16,
            device: *const u16,
            mode: *const c_void,
            flags: u32,
            access: u32,
            attributes: *const c_void,
        ) -> *mut c_void;
        fn OpenDesktopW(name: *const u16, flags: u32, inherit: i32, access: u32) -> *mut c_void;
        fn GetThreadDesktop(thread: u32) -> *mut c_void;
        fn SetThreadDesktop(desktop: *mut c_void) -> i32;
        fn CloseDesktop(desktop: *mut c_void) -> i32;
    }

    #[link(name = "imm32")]
    unsafe extern "system" {
        fn ImmDisableIME(thread: u32) -> i32;
    }

    static TEST_GATE: Mutex<()> = Mutex::new(());
    const MARGIN: Duration = Duration::from_millis(400);
    const DESKTOP_ACCESS: u32 = 0x1000_0000;

    struct Fixture {
        _owner_sweep: RwLockReadGuard<'static, ()>,
        _guard: MutexGuard<'static, ()>,
        original: usize,
        desktop: usize,
        desktop_name: String,
        windows: Vec<HWND>,
    }

    impl Fixture {
        fn enter() -> Self {
            let sweep = crate::placement::tests::OWNER_SWEEP
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let guard = TEST_GATE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            // With an IME, Windows loads its Text Services UI into this process on a private
            // desktop, and a topmost write made while that loads succeeds without taking effect.
            // The call covers every thread, so it needs the fixture's own child process.
            assert_ne!(unsafe { ImmDisableIME(u32::MAX) }, 0);
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let desktop_name = format!(
                "LeopardWM-topmost-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            );
            let name: Vec<u16> = desktop_name.encode_utf16().chain(Some(0)).collect();
            let original = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
            let desktop = unsafe {
                CreateDesktopW(
                    name.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    DESKTOP_ACCESS,
                    std::ptr::null(),
                )
            };
            assert!(!desktop.is_null());
            assert_ne!(unsafe { SetThreadDesktop(desktop) }, 0);
            Self {
                _owner_sweep: sweep,
                _guard: guard,
                original: original as usize,
                desktop: desktop as usize,
                desktop_name,
                windows: Vec::new(),
            }
        }

        fn window(&mut self, owner: Option<HWND>) -> FloatTarget {
            let window = unsafe {
                CreateWindowExW(
                    Default::default(),
                    w!("STATIC"),
                    None,
                    WS_POPUP | WS_VISIBLE,
                    0,
                    0,
                    100,
                    100,
                    owner,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            self.windows.push(window);
            let id = window.0 as usize as u64;
            FloatTarget {
                id,
                lifetime: crate::stamp_managed_lifetime_token(id).unwrap(),
            }
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            GATE.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .owned
                .clear();
            RECOVERING.store(false, Ordering::SeqCst);
            for window in self.windows.drain(..).rev() {
                unsafe { DestroyWindow(window).unwrap() };
            }
            // A thread that cannot leave the desktop (ERROR_BUSY, seen intermittently and never
            // cleared by pumping) cannot close it either. Every fixture runs in a child process
            // that exits right after its test, which releases the desktop.
            if unsafe { SetThreadDesktop(self.original as *mut c_void) } != 0 {
                assert_ne!(
                    unsafe { CloseDesktop(self.desktop as *mut c_void) },
                    0,
                    "CloseDesktop failed: {:?}, original={:#x}, desktop={:#x}, current={:?}",
                    unsafe { windows::Win32::Foundation::GetLastError() },
                    self.original,
                    self.desktop,
                    unsafe { GetThreadDesktop(GetCurrentThreadId()) }
                );
            }
        }
    }

    fn window(target: FloatTarget) -> HWND {
        hwnd(target.id).unwrap()
    }

    fn app_position(window: HWND, band: Band) -> bool {
        let after = match band {
            Band::Top => HWND_TOPMOST,
            Band::NotTop => HWND_NOTOPMOST,
        };
        unsafe {
            SetWindowPos(
                window,
                Some(after),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .is_ok()
        }
    }

    const CHILD: &str = "LEOPARDWM_TOPMOST_FIXTURE_CHILD";
    const CASE: &str = "LEOPARDWM_TOPMOST_FIXTURE_CASE";

    fn run_isolated(name: &str, test: impl FnOnce()) {
        if std::env::var_os(CHILD).is_some() {
            test();
            return;
        }
        run_child(name, None);
    }

    /// Runs each case of a table in its own fixture process; a process holds one fixture desktop.
    fn run_isolated_cases(name: &str, cases: usize, test: impl Fn(usize)) {
        if let Some(case) = std::env::var_os(CASE) {
            test(case.to_str().unwrap().parse().unwrap());
            return;
        }
        for case in 0..cases {
            run_child(name, Some(case));
        }
    }

    fn run_child(name: &str, case: Option<usize>) {
        const LIMIT: Duration = Duration::from_secs(30);
        // Pipes are drained on their own threads so a chatty child cannot fill them and stall.
        fn drain(mut pipe: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
            let (sender, receiver) = mpsc::channel();
            std::thread::spawn(move || {
                let mut bytes = Vec::new();
                let _ = pipe.read_to_end(&mut bytes);
                let _ = sender.send(String::from_utf8_lossy(&bytes).into_owned());
            });
            receiver
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .arg("--exact")
            .arg(format!("floating_topmost::tests::{name}"))
            .arg("--nocapture")
            .env(CHILD, "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(case) = case {
            command.env(CASE, case.to_string());
        }
        let mut child = command.spawn().unwrap();
        let stdout = drain(child.stdout.take().unwrap());
        let stderr = drain(child.stderr.take().unwrap());
        let started = Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if started.elapsed() >= LIMIT {
                child.kill().unwrap();
                child.wait().unwrap();
                break None;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let settle = Duration::from_secs(2);
        let (stdout, stderr) = (
            stdout.recv_timeout(settle).unwrap_or_default(),
            stderr.recv_timeout(settle).unwrap_or_default(),
        );
        assert!(
            status.is_some_and(|status| status.success()),
            "fixture child {name} {case:?} {} ({status:?}): {stderr}\n{stdout}",
            if status.is_none() {
                "timed out"
            } else {
                "failed"
            },
        );
    }

    fn pump_until(mut condition: impl FnMut() -> bool) {
        let started = Instant::now();
        let deadline = started + Duration::from_secs(10);
        while !condition() && Instant::now() < deadline {
            let mut message = MSG::default();
            unsafe {
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
            }
            std::thread::yield_now();
        }
        assert!(
            condition(),
            "fixture messages did not settle after {:?}",
            started.elapsed()
        );
    }

    // Each fixture child process runs one test, so these owner controls are private to it.
    const HANG: u32 = WM_APP;
    const CHECK_POSITION: u32 = WM_APP + 1;
    static CHECKED_POSITION: Mutex<Option<(i32, i32)>> = Mutex::new(None);
    static HOLD_WINDOW: AtomicUsize = AtomicUsize::new(0);
    static MISS_PROBE: AtomicUsize = AtomicUsize::new(0);
    static HELD: AtomicBool = AtomicBool::new(false);
    static HELD_COUNT: AtomicUsize = AtomicUsize::new(0);
    static RESUMED: AtomicBool = AtomicBool::new(false);
    static RELEASE: AtomicBool = AtomicBool::new(false);
    // How many demotions the app answers by making the window topmost again.
    static REASSERT: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn owner_proc(
        window: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if message == WM_NULL
            && MISS_PROBE
                .compare_exchange(window.0 as usize, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            std::thread::sleep(Duration::from_millis(80));
        }
        if message == CHECK_POSITION {
            let mut rect = RECT::default();
            if unsafe { GetWindowRect(window, &mut rect) }.is_ok() {
                *CHECKED_POSITION.lock().unwrap() = Some((rect.left, rect.top));
            }
        }
        if message == WM_WINDOWPOSCHANGED
            && REASSERT.load(Ordering::SeqCst) > 0
            && !is_topmost(window)
        {
            REASSERT.fetch_sub(1, Ordering::SeqCst);
            app_position(window, Band::Top);
        }
        let hold = match message {
            HANG => true,
            WM_WINDOWPOSCHANGING => HOLD_WINDOW
                .compare_exchange(window.0 as usize, 0, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok(),
            _ => false,
        };
        if hold {
            HELD.store(true, Ordering::SeqCst);
            HELD_COUNT.fetch_add(1, Ordering::SeqCst);
            while !RELEASE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            RESUMED.store(true, Ordering::SeqCst);
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }

    /// A window on its own pumping thread that can be made slow or hung.
    struct Owner {
        target: FloatTarget,
        thread_id: u32,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl Owner {
        fn spawn(fixture: &Fixture) -> Self {
            Self::spawn_with(fixture, None)
        }

        /// A window owned by `parent`, which may live on another thread.
        fn spawn_with(fixture: &Fixture, parent: Option<WindowId>) -> Self {
            let desktop = fixture.desktop;
            let (ready, created) = mpsc::channel();
            let thread = std::thread::spawn(move || unsafe {
                assert_ne!(SetThreadDesktop(desktop as *mut c_void), 0);
                let instance = GetModuleHandleW(None).unwrap();
                let class = w!("LeopardWMTopmostFixtureOwner");
                RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(owner_proc),
                    hInstance: instance.into(),
                    lpszClassName: class,
                    ..Default::default()
                });
                let window = CreateWindowExW(
                    Default::default(),
                    class,
                    None,
                    WS_POPUP | WS_VISIBLE,
                    0,
                    0,
                    100,
                    100,
                    parent.map(|id| HWND(id as *mut c_void)),
                    None,
                    Some(instance.into()),
                    None,
                )
                .unwrap();
                let id = window.0 as usize as u64;
                let lifetime = crate::stamp_managed_lifetime_token(id).unwrap();
                ready
                    .send((FloatTarget { id, lifetime }, GetCurrentThreadId()))
                    .unwrap();
                let mut message = MSG::default();
                while GetMessageW(&mut message, None, 0, 0).as_bool() {
                    DispatchMessageW(&message);
                }
                let _ = DestroyWindow(window);
            });
            let (target, thread_id) = created.recv_timeout(Duration::from_secs(2)).unwrap();
            Self {
                target,
                thread_id,
                thread: Some(thread),
            }
        }

        fn hold_next_reposition(&self) {
            HOLD_WINDOW.store(self.target.id as usize, Ordering::SeqCst);
        }

        fn miss_next_probe(&self) {
            MISS_PROBE.store(self.target.id as usize, Ordering::SeqCst);
        }

        fn hang(&self) {
            unsafe { PostMessageW(Some(window(self.target)), HANG, WPARAM(0), LPARAM(0)) }.unwrap();
        }
    }

    impl Drop for Owner {
        fn drop(&mut self) {
            RELEASE.store(true, Ordering::SeqCst);
            let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    /// Threads that call the module on the fixture desktop; teardown releases any hung owner first.
    #[derive(Default)]
    struct Helpers(Vec<std::thread::JoinHandle<()>>);

    impl Helpers {
        fn spawn<R: Send + 'static>(
            &mut self,
            fixture: &Fixture,
            work: impl FnOnce() -> R + Send + 'static,
        ) -> mpsc::Receiver<R> {
            let desktop = fixture.desktop;
            let (sender, receiver) = mpsc::channel();
            self.0.push(std::thread::spawn(move || {
                assert_ne!(unsafe { SetThreadDesktop(desktop as *mut c_void) }, 0);
                let _ = sender.send(work());
            }));
            receiver
        }

        /// How long recover() took on a fresh thread, optionally attached to an owner's input queue.
        fn timed_recover(
            &mut self,
            fixture: &Fixture,
            ids: Vec<WindowId>,
            budget: Duration,
            attach_to: Option<u32>,
        ) -> Duration {
            self.spawn(fixture, move || {
                if let Some(owner_thread) = attach_to {
                    let mut message = MSG::default();
                    unsafe {
                        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
                        assert!(
                            AttachThreadInput(GetCurrentThreadId(), owner_thread, true).as_bool()
                        );
                    }
                }
                let started = Instant::now();
                recover(Scope::Only(&ids), Some(started + budget));
                started.elapsed()
            })
            .recv_timeout(budget + MARGIN)
            .expect("recover did not return within its budget")
        }
    }

    impl Drop for Helpers {
        fn drop(&mut self) {
            RELEASE.store(true, Ordering::SeqCst);
            for helper in self.0.drain(..) {
                let _ = helper.join();
            }
        }
    }

    #[test]
    fn fullscreen_foreground_reassertion_checks_same_band_occlusion() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindow, GW_HWNDNEXT, GW_HWNDPREV, HWND_TOP, WS_CHILD,
        };

        run_isolated(
            "fullscreen_foreground_reassertion_checks_same_band_occlusion",
            || {
                let mut fixture = Fixture::enter();
                let peer = window(fixture.window(None));
                let target = fixture.window(None);
                let target_hwnd = window(target);
                let raise = |hwnd, after| unsafe {
                    crate::window_ops::record_set_window_pos(
                        "focus_test::order",
                        hwnd,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                    SetWindowPos(
                        hwnd,
                        Some(after),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    )
                    .unwrap();
                };

                let _ = crate::set_foreground_window(target.id);
                if crate::get_foreground_window() == Some(target.id) {
                    raise(peer, HWND_TOP);
                    assert_eq!(
                        unsafe { GetWindow(target_hwnd, GW_HWNDPREV) }.unwrap(),
                        peer
                    );
                    assert_eq!(crate::get_foreground_window(), Some(target.id));
                    assert!(crate::set_foreground_window(target.id).unwrap());
                    assert_eq!(
                        unsafe { GetWindow(target_hwnd, GW_HWNDNEXT) }.unwrap(),
                        peer
                    );
                } else {
                    eprintln!("Private desktop denied foreground; checking sibling z-order only");
                    let child = || unsafe {
                        CreateWindowExW(
                            Default::default(),
                            w!("STATIC"),
                            None,
                            WS_CHILD | WS_VISIBLE,
                            0,
                            0,
                            20,
                            20,
                            Some(target_hwnd),
                            None,
                            None,
                            None,
                        )
                        .unwrap()
                    };
                    let first = child();
                    let second = child();
                    raise(first, HWND_TOP);
                    assert!(crate::focus::is_first_in_z_order_band(first));
                    raise(second, HWND_TOP);
                    assert!(!crate::focus::is_first_in_z_order_band(first));
                }

                // Ownership keeps the popup above the target without foreground access.
                raise(target_hwnd, HWND_TOPMOST);
                let popup = window(fixture.window(Some(target_hwnd)));
                raise(popup, HWND_TOPMOST);
                assert!(is_topmost(popup) && is_topmost(target_hwnd));
                assert_eq!(
                    unsafe { GetWindow(target_hwnd, GW_HWNDPREV) }.unwrap(),
                    popup
                );
                assert!(!crate::focus::is_first_in_z_order_band(target_hwnd));
            },
        );
    }

    // A queued park must still land after an in-flight app move, even when the
    // window is already at the sentinel at the time of submission.
    #[test]
    fn queued_park_wins_over_an_in_flight_app_move() {
        use crate::MOVE_OFFSCREEN_SENTINEL_COORD;

        run_isolated("queued_park_wins_over_an_in_flight_app_move", || {
            let fixture = Fixture::enter();
            let owner = Owner::spawn(&fixture);
            let hwnd = window(owner.target);
            let id = owner.target.id;
            crate::move_window_offscreen(id).unwrap();
            owner.hold_next_reposition();
            unsafe {
                SetWindowPos(
                    hwnd,
                    None,
                    120,
                    120,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS | SWP_NOZORDER,
                )
                .unwrap();
            }
            pump_until(|| HELD.load(Ordering::SeqCst));
            crate::queue_window_offscreen(id).unwrap();
            // Sample after the owner has dispatched both position requests.
            unsafe { PostMessageW(Some(hwnd), CHECK_POSITION, WPARAM(0), LPARAM(0)) }.unwrap();
            RELEASE.store(true, Ordering::SeqCst);
            pump_until(|| CHECKED_POSITION.lock().unwrap().is_some());
            assert_eq!(
                *CHECKED_POSITION.lock().unwrap(),
                Some((MOVE_OFFSCREEN_SENTINEL_COORD, MOVE_OFFSCREEN_SENTINEL_COORD))
            );
            crate::placement::cancel_window_placement_moves(&[id]);
        });
    }

    // Dropping one target clears only its own recorded topmost state.
    #[test]
    fn drop_one_of_two() {
        run_isolated("drop_one_of_two", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            let b = fixture.window(None);
            reconcile(&[a, b], false, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            assert!(is_topmost(window(b)) && marked(window(b)));
            reconcile(&[b], false, "test");
            assert!(!is_topmost(window(a)) && !marked(window(a)));
            assert!(is_topmost(window(b)) && marked(window(b)));
        });
    }

    // A window already made topmost independently is skipped by the promotion walk, which still promotes its neighbour.
    #[test]
    fn preexisting_topmost_is_not_claimed() {
        run_isolated("preexisting_topmost_is_not_claimed", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            let b = fixture.window(None);
            reconcile(&[a], false, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            reconcile(&[], false, "test");
            assert!(app_position(window(a), Band::Top));
            assert!(is_topmost(window(a)));
            let report = reconcile(&[a, b], true, "test");
            assert_eq!(report.set, [b.id]);
            assert!(report.skipped.contains(&(a.id, "already topmost")));
            assert!(is_topmost(window(a)));
            assert!(!marked(window(a)));
            assert!(is_topmost(window(b)) && marked(window(b)));
            reconcile(&[], false, "test");
            assert!(is_topmost(window(a)));
            assert!(!is_topmost(window(b)) && !marked(window(b)));
        });
    }

    // A promotion that aborts after its record is set withdraws the record unless the window really is topmost, so a later app topmost is never demoted by a clear.
    #[test]
    fn aborted_promotion_retires_its_record() {
        run_isolated("aborted_promotion_retires_its_record", || {
            let mut fixture = Fixture::enter();
            let invalid = fixture.window(None);
            let failed = fixture.window(None);
            let landed = fixture.window(None);
            let raced = fixture.window(None);
            {
                let mut registry = GATE.lock().unwrap();
                assert!(!promote_unowned(
                    &mut registry,
                    invalid.id,
                    window(invalid),
                    Vec::new(),
                    || false,
                    |_| unreachable!("an invalid promotion is never written"),
                ));
                // The app turns topmost itself after the record is set and the
                // check then fails: nothing was written, so the topmost is the app's.
                assert!(!promote_unowned(
                    &mut registry,
                    raced.id,
                    window(raced),
                    Vec::new(),
                    || app_position(window(raced), Band::Top) && false,
                    |_| unreachable!("an invalid promotion is never written"),
                ));
                assert!(!promote_unowned(
                    &mut registry,
                    failed.id,
                    window(failed),
                    Vec::new(),
                    || true,
                    |_| false,
                ));
                assert!(registry.owned.is_empty());
                // The write reports failure but the window did become topmost: the record must stay.
                assert!(!promote_unowned(
                    &mut registry,
                    landed.id,
                    window(landed),
                    Vec::new(),
                    || true,
                    |_| app_position(window(landed), Band::Top) && false,
                ));
                assert_eq!(registry.owned.len(), 1);
            }
            assert!(!marked(window(invalid)) && !marked(window(failed)));
            assert!(is_topmost(window(raced)) && !marked(window(raced)));
            assert!(is_topmost(window(landed)) && marked(window(landed)));

            // The apps later make both topmost themselves; only the record we kept may be cleared.
            assert!(app_position(window(invalid), Band::Top));
            assert!(app_position(window(failed), Band::Top));
            reconcile(&[], false, "test");
            assert!(is_topmost(window(invalid)) && is_topmost(window(failed)));
            assert!(is_topmost(window(raced)));
            assert!(!is_topmost(window(landed)) && !marked(window(landed)));
        });
    }

    // Emergency demotion is logged at debug as a queued request or a skip, never as a confirmed clear.
    #[test]
    fn emergency_demotion_is_logged_as_a_request() {
        run_isolated("emergency_demotion_is_logged_as_a_request", || {
            use tracing_subscriber::layer::SubscriberExt;
            static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
            struct Capture;
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.push_str(&format!("{}={value:?} ", field.name()));
                }
            }
            impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
                fn on_event(
                    &self,
                    event: &tracing::Event<'_>,
                    _context: tracing_subscriber::layer::Context<'_, S>,
                ) {
                    let mut fields = Fields(format!("{} ", event.metadata().level()));
                    event.record(&mut fields);
                    EVENTS.lock().unwrap().push(fields.0);
                }
            }
            // The issuer threads of recover() and demote_marked_async() log too, so the default is global.
            tracing::subscriber::set_global_default(tracing_subscriber::registry().with(Capture))
                .unwrap();

            let mut fixture = Fixture::enter();
            let marked_float = fixture.window(None);
            let plain = fixture.window(None);
            reconcile(&[marked_float], false, "test");
            assert!(is_topmost(window(marked_float)) && marked(window(marked_float)));
            EVENTS.lock().unwrap().clear();

            emergency_demote(plain.id);
            emergency_demote(0);
            recover(Scope::Only(&[marked_float.id]), None);
            // The issuer may log after the band changes; wait for both.
            let queued = format!("hwnd={} ", marked_float.id);
            pump_until(|| {
                !is_topmost(window(marked_float))
                    && EVENTS
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|event| event.contains(&queued) && event.contains("demotion queued"))
            });

            let events = EVENTS.lock().unwrap().clone();
            let for_window = |id: WindowId, text: &str| {
                events
                    .iter()
                    .any(|event| event.contains(&format!("hwnd={id} ")) && event.contains(text))
            };
            assert!(for_window(marked_float.id, "DEBUG"), "{events:?}");
            assert!(for_window(marked_float.id, "demotion queued"), "{events:?}");
            assert!(for_window(plain.id, "demotion not requested"), "{events:?}");
            assert!(for_window(plain.id, "not topmost"), "{events:?}");
            assert!(for_window(0, "window gone"), "{events:?}");
            assert!(
                !events.iter().any(|event| event.contains("cleared")),
                "{events:?}"
            );
        });
    }

    // Promotion preserves the original z-order independently of desired input order.
    #[test]
    fn promotion_preserves_both_input_orders() {
        run_isolated("promotion_preserves_both_input_orders", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            let b = fixture.window(None);
            for targets in [[a, b], [b, a]] {
                let before: Vec<_> = z_order()
                    .into_iter()
                    .filter(|id| *id == a.id || *id == b.id)
                    .collect();
                reconcile(&targets, false, "test");
                assert!(is_topmost(window(a)) && is_topmost(window(b)));
                let after: Vec<_> = z_order()
                    .into_iter()
                    .filter(|id| *id == a.id || *id == b.id)
                    .collect();
                assert_eq!(after, before);
                reconcile(&[], false, "test");
                assert!(!is_topmost(window(a)) && !is_topmost(window(b)));
            }
        });
    }

    // Adding a float preserves the managed floats' relative order and raises
    // both above an unrelated window already in the topmost band.
    #[test]
    fn adding_a_float_restores_owned_floats_above_an_unrelated_topmost_window() {
        run_isolated(
            "adding_a_float_restores_owned_floats_above_an_unrelated_topmost_window",
            || {
                let mut fixture = Fixture::enter();
                let existing = fixture.window(None);
                let added = fixture.window(None);
                let unrelated = fixture.window(None);
                reconcile(&[existing], false, "test");
                assert!(app_position(window(unrelated), Band::Top));
                let order = || {
                    z_order()
                        .into_iter()
                        .filter(|id| [existing.id, added.id, unrelated.id].contains(id))
                        .collect::<Vec<_>>()
                };
                assert_eq!(order(), [unrelated.id, existing.id, added.id]);

                reconcile(&[existing, added], false, "test");

                assert_eq!(order(), [existing.id, added.id, unrelated.id]);
                assert!(is_topmost(window(existing)) && is_topmost(window(added)));
            },
        );
    }

    #[test]
    fn promotion_probes_a_float_and_its_same_thread_popup() {
        run_isolated("promotion_probes_a_float_and_its_same_thread_popup", || {
            let mut fixture = Fixture::enter();
            let root = fixture.window(None);
            let popup = fixture.window(Some(window(root)));
            let _ops = crate::window_ops::isolate_current_thread();
            let all = crate::collect_all_top_level_window_ids();
            assert!(all.error.is_none());
            assert!(all.window_ids.contains(&popup.id));
            let expected_probes = 1 + all
                .window_ids
                .iter()
                .copied()
                .filter_map(hwnd)
                .filter(|candidate| is_owned_by(*candidate, window(root)))
                .count() as u64;

            reconcile(&[root], false, "test");

            assert!(is_topmost(window(root)) && is_topmost(window(popup)));
            assert!(is_owned_by(window(popup), window(root)));
            let probes = crate::window_ops::snapshot()
                .sites
                .iter()
                .filter(|site| site.site == "placement::owner_answers_probe")
                .map(|site| site.counters.cross_process_msgs)
                .sum::<u64>();
            assert_eq!(
                probes, expected_probes,
                "each tree member must be probed once"
            );
        });
    }

    // A replaced managed lifetime cannot promote the same HWND using an old target.
    #[test]
    fn stale_lifetime_is_not_promoted() {
        run_isolated("stale_lifetime_is_not_promoted", || {
            let mut fixture = Fixture::enter();
            let old = fixture.window(None);
            reconcile(&[old], false, "test");
            assert!(is_topmost(window(old)) && marked(window(old)));
            reconcile(&[], false, "test");
            assert!(!is_topmost(window(old)) && !marked(window(old)));
            let current = crate::stamp_managed_lifetime_token(old.id).unwrap();
            assert_ne!(old.lifetime, current);
            reconcile(&[old], true, "test");
            assert!(!is_topmost(window(old)) && !marked(window(old)));
        });
    }

    // Verification repairs band drift and clears hidden floats until they are shown again.
    #[test]
    fn verify_repairs_drift_and_hidden_window() {
        run_isolated("verify_repairs_drift_and_hidden_window", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            reconcile(&[a], false, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            assert!(app_position(window(a), Band::NotTop));
            assert!(!is_topmost(window(a)));
            reconcile(&[a], true, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            unsafe {
                let _ = ShowWindow(window(a), SW_HIDE);
            }
            reconcile(&[a], true, "test");
            assert!(!is_topmost(window(a)) && !marked(window(a)));
            unsafe {
                let _ = ShowWindow(window(a), SW_SHOW);
            }
            reconcile(&[a], true, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
        });
    }

    // A hidden recorded float remains eligible for demotion without a verify pass.
    #[test]
    fn hidden_owned_float_can_be_demoted() {
        run_isolated("hidden_owned_float_can_be_demoted", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            reconcile(&[a], false, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            unsafe {
                let _ = ShowWindow(window(a), SW_HIDE);
            }
            reconcile(&[], false, "test");
            assert!(!is_topmost(window(a)) && !marked(window(a)));
        });
    }

    // Scoped recovery demotes marked targets only, ignoring duplicate and zero IDs.
    #[test]
    fn recovery_respects_supplied_scope() {
        run_isolated("recovery_respects_supplied_scope", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            let b = fixture.window(None);
            let c = fixture.window(None);
            reconcile(&[a, b, c], false, "test");
            for target in [a, b, c] {
                assert!(is_topmost(window(target)) && marked(window(target)));
            }
            recover(Scope::Only(&[0, b.id, a.id, a.id]), None);
            pump_until(|| !is_topmost(window(a)) && !is_topmost(window(b)));
            assert!(!is_topmost(window(a)) && !is_topmost(window(b)));
            assert!(is_topmost(window(c)) && marked(window(c)));
        });
    }

    // Recovery leaves a marked popup alone when its owner independently becomes topmost.
    #[test]
    fn recovery_preserves_topmost_owner() {
        run_isolated("recovery_preserves_topmost_owner", || {
            let mut fixture = Fixture::enter();
            let owner = fixture.window(None);
            let popup = fixture.window(Some(window(owner)));
            reconcile(&[popup], false, "test");
            assert!(is_topmost(window(popup)) && marked(window(popup)));
            assert!(app_position(window(owner), Band::Top));
            assert!(is_topmost(window(owner)));
            recover(Scope::Only(&[popup.id]), None);
            assert!(is_topmost(window(owner)));
            assert!(is_topmost(window(popup)) && marked(window(popup)));
        });
    }

    // A busy gate causes recovery that returns inside its outer budget, with the demotion still requested and the record left for gated cleanup.
    #[test]
    fn recovery_bypasses_a_busy_gate() {
        run_isolated("recovery_bypasses_a_busy_gate", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            reconcile(&[a], false, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            // Recovery runs on this thread, which holds the gate, so a recover that waited for the
            // gate would never return.
            let gate = GATE.lock().unwrap();
            let budget = Duration::from_millis(100);
            recover(Scope::Only(&[a.id]), Some(Instant::now() + budget));
            pump_until(|| !is_topmost(window(a)));
            assert!(!is_topmost(window(a)) && marked(window(a)));
            // The gate poll ends ISSUE_WAIT before the outer deadline, so a poll through the whole
            // budget never returns inside it. With nothing in scope no issuer thread starts, and
            // the time is the gate poll alone. Load only delays an attempt, so retry until one
            // returns inside the budget.
            let mut elapsed = Vec::new();
            let retry_until = Instant::now() + Duration::from_secs(10);
            while elapsed.last().is_none_or(|last| *last >= budget) && Instant::now() < retry_until
            {
                let started = Instant::now();
                recover(Scope::Only(&[]), Some(started + budget));
                elapsed.push(started.elapsed());
            }
            assert!(
                elapsed.last().unwrap() < &budget,
                "recover polled the gate through its whole budget: fastest {:?} of {} attempts",
                elapsed.iter().min().unwrap(),
                elapsed.len()
            );
            drop(gate);
            reconcile(&[], true, "test");
            assert!(!marked(window(a)));
        });
    }

    // Once recovery begins, a previously promoted float cannot be promoted again.
    #[test]
    fn recovery_latch_prevents_later_promotion() {
        run_isolated("recovery_latch_prevents_later_promotion", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            reconcile(&[a], false, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            recover(Scope::Only(&[a.id]), None);
            pump_until(|| !is_topmost(window(a)));
            reconcile(&[a], true, "test");
            assert!(!is_topmost(window(a)) && !marked(window(a)));
            reconcile(&[a], true, "test");
            assert!(!is_topmost(window(a)) && !marked(window(a)));
        });
    }

    // Adoption only registers the orphan; the next reconcile demotes it synchronously, then promotes the desired float again.
    #[test]
    fn adoption_eventually_repromotes() {
        run_isolated("adoption_eventually_repromotes", || {
            let mut fixture = Fixture::enter();
            let a = fixture.window(None);
            reconcile(&[a], false, "test");
            assert!(is_topmost(window(a)) && marked(window(a)));
            GATE.lock().unwrap().owned.clear();
            adopt_orphans();
            // Adoption writes nothing: a queued demotion would land while these messages are pumped.
            let until = Instant::now() + Duration::from_millis(50);
            pump_until(|| Instant::now() >= until);
            assert!(is_topmost(window(a)) && marked(window(a)));
            assert!(GATE
                .lock()
                .unwrap()
                .owned
                .iter()
                .all(|entry| entry.clearing));
            let report = reconcile(&[a], true, "test");
            assert!(report.cleared.contains(&a.id) && report.set.contains(&a.id));
            assert!(is_topmost(window(a)) && marked(window(a)));
        });
    }

    // A responsive float demotion restores independently topmost grandchildren.
    #[test]
    fn restores_two_level_owned_popup() {
        run_isolated("restores_two_level_owned_popup", || {
            let mut fixture = Fixture::enter();
            let parent = fixture.window(None);
            let child = fixture.window(Some(window(parent)));
            let grandchild = fixture.window(Some(window(child)));
            assert!(app_position(window(grandchild), Band::Top));
            assert!(is_topmost(window(grandchild)));
            reconcile(&[parent], false, "test");
            assert!(is_topmost(window(parent)) && marked(window(parent)));
            reconcile(&[], false, "test");
            assert!(!is_topmost(window(parent)) && !marked(window(parent)));
            assert!(is_topmost(window(grandchild)));
        });
    }

    // A clearing entry whose window the app made topmost again is demoted by later reconciles, withholding promotion until its record is retired.
    #[test]
    fn demotion_is_retried_after_the_app_reasserts_topmost() {
        run_isolated(
            "demotion_is_retried_after_the_app_reasserts_topmost",
            || {
                let fixture = Fixture::enter();
                let owner = Owner::spawn(&fixture);
                let a = owner.target;
                promote(a);
                REASSERT.store(2, Ordering::SeqCst);
                owner.miss_next_probe();
                let mut reasserted_once = false;
                pump_until(|| {
                    if reasserted_once {
                        return true;
                    }
                    let report = reconcile(&[], false, "test");
                    assert!(report.retry && report.cleared.is_empty());
                    assert!(is_topmost(window(a)) && marked(window(a)));
                    reasserted_once = REASSERT.load(Ordering::SeqCst) == 1;
                    reasserted_once
                });
                let mut reasserted_twice = false;
                pump_until(|| {
                    if reasserted_twice {
                        return true;
                    }
                    let report = reconcile(&[a], false, "test");
                    assert!(report.retry && report.set.is_empty() && report.cleared.is_empty());
                    assert!(is_topmost(window(a)) && marked(window(a)));
                    reasserted_twice = REASSERT.load(Ordering::SeqCst) == 0;
                    reasserted_twice
                });
                let (mut cleared, mut set) = (false, false);
                pump_until(|| {
                    if cleared && set {
                        return true;
                    }
                    let report = reconcile(&[a], false, "test");
                    cleared |= report.cleared.contains(&a.id);
                    set |= report.set.contains(&a.id);
                    if !cleared {
                        assert!(report.retry && report.set.is_empty());
                    }
                    assert!(set || report.retry);
                    cleared && set
                });
                assert!(is_topmost(window(a)) && marked(window(a)));
                assert!(GATE
                    .lock()
                    .unwrap()
                    .owned
                    .iter()
                    .all(|entry| !entry.clearing));
            },
        );
    }

    /// Promotes a float, repeating verify passes until it is observed topmost and recorded. A probe can
    /// time out right after a thread starts; verify tries again, as it does in the daemon.
    fn promote(target: FloatTarget) {
        pump_until(|| {
            reconcile(&[target], true, "test");
            is_topmost(window(target)) && marked(window(target))
        });
    }

    /// Retries promotion until `target` is set, `reconcile` stops asking for a retry, or recovery starts.
    fn promote_until_held(desired: &[FloatTarget], target: WindowId) -> Report {
        loop {
            let report = reconcile(desired, false, "test");
            if report.set.contains(&target) || !report.retry || RECOVERING.load(Ordering::SeqCst) {
                return report;
            }
            std::thread::yield_now();
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Thread {
        Responsive,
        Hung,
    }

    /// A window owned by the float; `captured` means the app made it topmost before the float was promoted.
    #[derive(Clone, Copy)]
    struct Popup {
        thread: Thread,
        captured: bool,
    }

    macro_rules! check {
        ($case:expr, $condition:expr) => {
            assert!($condition, "{}: {}", $case, stringify!($condition))
        };
    }

    fn run_stuck_tree_case(name: &str, owner_thread: Thread, popups: &[Popup]) {
        use Thread::Hung;
        eprintln!("case: {name}");
        let fixture = Fixture::enter();
        let float = Owner::spawn(&fixture);
        let f = float.target;
        let owned: Vec<_> = popups
            .iter()
            .map(|_| Owner::spawn_with(&fixture, Some(f.id)))
            .collect();
        let mut helpers = Helpers::default();
        for (popup, owner) in popups.iter().zip(&owned) {
            if popup.captured {
                check!(name, app_position(window(owner.target), Band::Top));
                check!(name, is_topmost(window(owner.target)));
            }
        }
        promote(f);
        let hung: Vec<_> = (owner_thread == Hung)
            .then_some(&float)
            .into_iter()
            .chain(
                popups
                    .iter()
                    .zip(&owned)
                    .filter(|(popup, _)| popup.thread == Hung)
                    .map(|(_, owner)| owner),
            )
            .collect();
        for owner in &hung {
            owner.hang();
        }
        pump_until(|| HELD_COUNT.load(Ordering::SeqCst) == hung.len());

        // (a) and (b): nothing is written while any thread in the tree is stuck, and promotion is withheld.
        let bound = Duration::from_millis(50) + MARGIN;
        let mut pass = |desired: Vec<FloatTarget>| {
            helpers
                .spawn(&fixture, move || reconcile(&desired, false, "test"))
                .recv_timeout(bound)
                .unwrap_or_else(|_| panic!("{name}: reconcile blocked on a stuck thread"))
        };
        let first = {
            if hung.is_empty() {
                float.miss_next_probe();
            }
            pass(Vec::new())
        };
        let mut retired = first.cleared.contains(&f.id);
        if hung.is_empty() {
            check!(name, retired || (first.retry && first.cleared.is_empty()));
        } else {
            check!(name, !retired && first.retry && first.cleared.is_empty());
            let wanted = pass(vec![f]);
            check!(
                name,
                wanted.retry && wanted.set.is_empty() && wanted.cleared.is_empty()
            );
            check!(name, is_topmost(window(f)) && marked(window(f)));
            let registry = GATE.lock().unwrap();
            check!(
                name,
                registry
                    .owned
                    .iter()
                    .any(|entry| entry.id == f.id && entry.clearing)
            );
        }

        // (a) again: a queued async demotion would land the moment the stuck threads resume.
        RELEASE.store(true, Ordering::SeqCst);
        if !hung.is_empty() {
            pump_until(|| RESUMED.load(Ordering::SeqCst));
            std::thread::sleep(Duration::from_millis(100));
            check!(name, is_topmost(window(f)) && marked(window(f)));
        }

        // (c): after release the float is demoted synchronously and its captured popups are restored.
        pump_until(|| {
            retired |= reconcile(&[], false, "test").cleared.contains(&f.id);
            retired
        });
        check!(name, !is_topmost(window(f)) && !marked(window(f)));
        check!(name, GATE.lock().unwrap().owned.is_empty());
        for (popup, owner) in popups.iter().zip(&owned) {
            check!(name, !popup.captured || is_topmost(window(owner.target)));
        }

        // (d): the float stays put after a re-promotion, so no stale demotion is pending.
        promote(f);
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(20));
            let report = reconcile(&[f], false, "test");
            check!(name, report.set.is_empty() && !report.retry);
            check!(name, is_topmost(window(f)) && marked(window(f)));
        }
    }

    // Whole class: a stuck thread anywhere in a float's owner tree is never written to, the float stays recorded and is retried, and nothing stale undoes a later promotion.
    #[test]
    fn stuck_owner_tree_is_never_written_to() {
        use Thread::{Hung, Responsive};
        let popup = |thread, captured| Popup { thread, captured };
        let sets: [(&str, Vec<Popup>); 6] = [
            ("no popup", vec![]),
            ("captured responsive popup", vec![popup(Responsive, true)]),
            (
                "uncaptured responsive popup",
                vec![popup(Responsive, false)],
            ),
            ("captured hung popup", vec![popup(Hung, true)]),
            ("uncaptured hung popup", vec![popup(Hung, false)]),
            (
                "captured hung and responsive popups",
                vec![popup(Hung, true), popup(Responsive, true)],
            ),
        ];
        let mut cases = Vec::new();
        for (owner_thread, owner_label) in [(Responsive, "responsive"), (Hung, "hung")] {
            for (label, popups) in &sets {
                cases.push((
                    format!("{owner_label} owner, {label}"),
                    owner_thread,
                    popups,
                ));
            }
        }
        run_isolated_cases(
            "stuck_owner_tree_is_never_written_to",
            cases.len(),
            |index| {
                let (name, owner_thread, popups) = &cases[index];
                run_stuck_tree_case(name, *owner_thread, popups);
            },
        );
    }

    // A float with a stuck owned window is not promoted, since the band change would block on it, and is promoted once that thread resumes.
    #[test]
    fn stuck_owned_window_defers_promotion() {
        run_isolated("stuck_owned_window_defers_promotion", || {
            let fixture = Fixture::enter();
            let float = Owner::spawn(&fixture);
            let popup = Owner::spawn_with(&fixture, Some(float.target.id));
            let mut helpers = Helpers::default();
            let f = float.target;
            promote(f);
            pump_until(|| {
                reconcile(&[], false, "test");
                !is_topmost(window(f)) && !marked(window(f))
            });
            popup.hang();
            pump_until(|| HELD.load(Ordering::SeqCst));
            let report = helpers
                .spawn(&fixture, move || reconcile(&[f], false, "test"))
                .recv_timeout(Duration::from_millis(50) + MARGIN)
                .expect("promotion blocked on the stuck popup");
            assert!(report.set.is_empty() && report.retry);
            assert!(report.skipped.contains(&(f.id, "unresponsive owner")));
            assert!(!is_topmost(window(f)) && !marked(window(f)));
            RELEASE.store(true, Ordering::SeqCst);
            let mut promoted = false;
            pump_until(|| {
                promoted |= reconcile(&[f], false, "test").set.contains(&f.id);
                promoted
            });
            assert!(is_topmost(window(f)) && marked(window(f)));
        });
    }

    // A slow owner that keeps the gate busy through a promotion cannot stall recovery, and the promotion that lands late is still undone.
    #[test]
    fn slow_owner_cannot_stall_recovery() {
        run_isolated("slow_owner_cannot_stall_recovery", || {
            let fixture = Fixture::enter();
            let owner = Owner::spawn(&fixture);
            let mut helpers = Helpers::default();
            let a = owner.target;
            // The owner holds the promotion's band change until RELEASE, so a recover that
            // waited for the gate or for the owner could not return before it.
            owner.hold_next_reposition();
            owner.miss_next_probe();
            let promoted = helpers.spawn(&fixture, move || promote_until_held(&[a], a.id));
            pump_until(|| HELD.load(Ordering::SeqCst));
            assert!(marked(window(a)));
            let ids = [a.id];
            helpers
                .spawn(&fixture, move || {
                    recover(
                        Scope::Only(&ids),
                        Some(Instant::now() + Duration::from_millis(100)),
                    )
                })
                .recv_timeout(Duration::from_secs(10))
                .expect("recover did not return while the owner was held");
            assert!(
                !RESUMED.load(Ordering::SeqCst),
                "recover waited for the owner"
            );
            owner.miss_next_probe();
            RELEASE.store(true, Ordering::SeqCst);
            let report = promoted.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(report.set.contains(&a.id));
            let mut cleared = report.cleared.contains(&a.id);
            assert!(cleared || report.retry);
            if !cleared {
                pump_until(|| {
                    if cleared {
                        return true;
                    }
                    let r = reconcile(&[], false, "test");
                    cleared = r.cleared.contains(&a.id);
                    assert!(cleared || r.retry);
                    cleared
                });
            }
            assert!(!is_topmost(window(a)) && !marked(window(a)));
            assert!(GATE.lock().unwrap().owned.is_empty());
        });
    }

    // A hung owner cannot stall recovery or the demotion of another marked float, and keeps its record.
    #[test]
    fn hung_owner_cannot_stall_recovery() {
        run_isolated("hung_owner_cannot_stall_recovery", || {
            let fixture = Fixture::enter();
            let hung = Owner::spawn(&fixture);
            let responsive = Owner::spawn(&fixture);
            let mut helpers = Helpers::default();
            let (a, b) = (hung.target, responsive.target);
            responsive.miss_next_probe();
            promote(b);
            hung.hold_next_reposition();
            hung.miss_next_probe();
            let _promoting = helpers.spawn(&fixture, move || promote_until_held(&[a, b], a.id));
            pump_until(|| HELD.load(Ordering::SeqCst));
            assert!(marked(window(a)));
            let budget = Duration::from_millis(100);
            let elapsed = helpers.timed_recover(&fixture, vec![a.id, b.id], budget, None);
            assert!(elapsed < budget + MARGIN);
            pump_until(|| !is_topmost(window(b)));
            assert!(marked(window(a)));
        });
    }

    // Demotions are issued from a fresh thread, so a caller sharing a hung owner's input queue cannot block recovery.
    #[test]
    fn recovery_ignores_a_caller_sharing_the_owners_input_queue() {
        run_isolated(
            "recovery_ignores_a_caller_sharing_the_owners_input_queue",
            || {
                let fixture = Fixture::enter();
                let owner = Owner::spawn(&fixture);
                let mut helpers = Helpers::default();
                let a = owner.target;
                owner.miss_next_probe();
                promote(a);
                owner.hang();
                pump_until(|| HELD.load(Ordering::SeqCst));
                let budget = Duration::from_millis(100);
                let elapsed =
                    helpers.timed_recover(&fixture, vec![a.id], budget, Some(owner.thread_id));
                assert!(elapsed < budget + MARGIN);
                assert!(is_topmost(window(a)) && marked(window(a)));
                RELEASE.store(true, Ordering::SeqCst);
                pump_until(|| !is_topmost(window(a)));
            },
        );
    }

    // An orphan on a hung owner is left alone; once the owner resumes, reconcile demotes it synchronously and promotes it again, and it stays promoted.
    #[test]
    fn late_orphan_demotion_is_repromoted() {
        run_isolated("late_orphan_demotion_is_repromoted", || {
            let fixture = Fixture::enter();
            let owner = Owner::spawn(&fixture);
            let a = owner.target;
            owner.miss_next_probe();
            promote(a);
            GATE.lock().unwrap().owned.clear();
            owner.hang();
            pump_until(|| HELD.load(Ordering::SeqCst));
            let started = Instant::now();
            adopt_orphans();
            assert!(started.elapsed() < MARGIN);
            let report = reconcile(&[a], true, "test");
            assert!(report.retry && report.set.is_empty());
            assert!(is_topmost(window(a)) && marked(window(a)));
            RELEASE.store(true, Ordering::SeqCst);
            let mut promoted = false;
            pump_until(|| {
                promoted |= reconcile(&[a], true, "test").set.contains(&a.id);
                promoted
            });
            for _ in 0..5 {
                std::thread::sleep(Duration::from_millis(20));
                let report = reconcile(&[a], false, "test");
                assert!(report.set.is_empty() && !report.retry);
                assert!(is_topmost(window(a)) && marked(window(a)));
            }
        });
    }

    // A panic hook that recovers on the thread holding the gate returns, and the float is demoted without removing its record.
    #[test]
    fn panic_hook_recovers_while_holding_the_gate() {
        const CHILD: &str = "LEOPARDWM_TOPMOST_PANIC_CHILD";
        const DESKTOP: &str = "LEOPARDWM_TOPMOST_PANIC_DESKTOP";
        const NAME: &str = "floating_topmost::tests::panic_hook_recovers_while_holding_the_gate";
        const RECOVERED: &str = "panic hook recovered";
        const HANG_GUARD: Duration = Duration::from_secs(10);
        if let Ok(id) = std::env::var(CHILD) {
            let id: u64 = id.parse().unwrap();
            let name: Vec<u16> = std::env::var(DESKTOP)
                .unwrap()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            let desktop = unsafe { OpenDesktopW(name.as_ptr(), 0, 0, DESKTOP_ACCESS) };
            assert!(!desktop.is_null());
            assert_ne!(unsafe { SetThreadDesktop(desktop) }, 0);
            std::panic::set_hook(Box::new(move |_| {
                recover(Scope::Only(&[id]), None);
                // The demotion is requested from a thread recover() does not wait past its
                // deadline. Stay alive until the parent closes stdin, so a busy machine cannot
                // end this process before that thread runs.
                println!("{RECOVERED}");
                let _ = std::io::Write::flush(&mut std::io::stdout());
                let _ = std::io::stdin().read_line(&mut String::new());
            }));
            let _gate = GATE.lock().unwrap();
            panic!("simulated panic while holding the topmost gate");
        }
        run_isolated("panic_hook_recovers_while_holding_the_gate", || {
            let fixture = Fixture::enter();
            let owner = Owner::spawn(&fixture);
            let a = owner.target;
            owner.miss_next_probe();
            promote(a);
            owner.hang();
            pump_until(|| HELD.load(Ordering::SeqCst));
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", NAME, "--nocapture"])
                .env(CHILD, a.id.to_string())
                .env(DESKTOP, &fixture.desktop_name)
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let (lines_tx, lines) = mpsc::channel();
            let stdout = child.stdout.take().unwrap();
            std::thread::spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(stdout)
                    .lines()
                    .map_while(Result::ok)
                {
                    let _ = lines_tx.send(line);
                }
            });
            // A hook that waited for the gate its own thread holds would never print.
            let deadline = Instant::now() + HANG_GUARD;
            while lines
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok()
                // libtest can print its unterminated "test ... " line before the hook runs.
                .filter(|line| line.ends_with(RECOVERED))
                .is_none()
            {
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("panic hook did not return from recovery while holding the gate");
                }
            }
            RELEASE.store(true, Ordering::SeqCst);
            pump_until(|| !is_topmost(window(a)));
            assert!(marked(window(a)));
            drop(child.stdin.take());
            let started = Instant::now();
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if started.elapsed() >= HANG_GUARD {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("panic-hook child did not exit after its hook returned");
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            assert_eq!(status.code(), Some(101), "child did not panic normally");
        });
    }

    #[test]
    fn reconcile_reprobes_answering_threads_for_each_float() {
        run_isolated(
            "reconcile_reprobes_answering_threads_for_each_float",
            || {
                let mut fixture = Fixture::enter();
                let a = fixture.window(None);
                let b = fixture.window(None);
                let probe_count = || -> u64 {
                    crate::window_ops::snapshot()
                        .sites
                        .iter()
                        .filter(|s| s.site == "placement::owner_answers_probe")
                        .map(|s| s.counters.cross_process_msgs)
                        .sum()
                };

                let before_single = probe_count();
                assert_eq!(reconcile(&[a], false, "test").set, [a.id]);
                let single_promote = probe_count() - before_single;
                let before_single_clear = probe_count();
                assert_eq!(reconcile(&[], false, "test").cleared, [a.id]);
                let single_clear = probe_count() - before_single_clear;
                assert!(single_promote > 0 && single_clear > 0);

                let before_promote = probe_count();
                let promoted = reconcile(&[a, b], false, "test");
                let after_promote = probe_count();
                assert_eq!(promoted.set.len(), 2);
                assert!(is_topmost(window(a)) && is_topmost(window(b)));
                assert!(
                    after_promote - before_promote >= 2 * single_promote,
                    "promoting two same-thread floats must re-probe the answering thread"
                );

                let before_clear = probe_count();
                let cleared = reconcile(&[], false, "test");
                let after_clear = probe_count();
                assert_eq!(cleared.cleared.len(), 2);
                assert!(!is_topmost(window(a)) && !is_topmost(window(b)));
                assert!(
                    after_clear - before_clear >= 2 * single_clear,
                    "clearing two same-thread floats must re-probe the answering thread"
                );
            },
        );
    }
}
