//! Capture-on-hide window snapshots for the overview's `snapshot` render
//! mode: a best-effort `PrintWindow(PW_RENDERFULLCONTENT)` grab requested
//! before a window leaves the screen (workspace switch, move-to-workspace),
//! kept in a process-global cache and stretched into overview card bodies
//! instead of registering live DWM thumbnails.
//!
//! HALFTONE downscaling caps the longest side at [`MAX_SIDE`] px. At 480 x 480
//! pixels and four bytes per pixel, 40 entries hold about 35.2 MiB of pixel data.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Once};

#[cfg(test)]
use tests::print_window as PrintWindow;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GdiFlush, GetDC, MonitorFromRect,
    ReleaseDC, SelectObject, SetBrushOrgEx, SetStretchBltMode, StretchBlt, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HGDIOBJ,
    MONITOR_DEFAULTTONULL, SRCCOPY,
};
#[cfg(not(test))]
use windows::Win32::Storage::Xps::PrintWindow;
use windows::Win32::Storage::Xps::PRINT_WINDOW_FLAGS;
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

use crate::window_id_to_hwnd;
use leopardwm_core_layout::WindowId;

/// `PW_RENDERFULLCONTENT` (Win 8.1+): asks DWM to render the window's
/// full composed content (DirectComposition / swap-chain surfaces
/// included) instead of just its GDI redirection surface. Not exposed by
/// the `windows` crate's constants.
const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

/// Longest snapshot side, px. Card bodies are far smaller; 480 keeps the
/// downscale crisp without caching megapixels per window.
const MAX_SIDE: i32 = 480;

const MAX_ENTRIES: usize = 40;
const MAX_PENDING: usize = 40;
const CAPTURE_WORKERS: usize = 2;
const MAX_CAPTURE_PIXELS: i64 = 16_777_216;

/// One cached window snapshot: bottom-up 32bpp BGRX rows (bottom-up so
/// `StretchDIBits` consumes it without source-rect flipping quirks).
pub struct Snapshot {
    pub width: i32,
    pub height: i32,
    pub bits: Vec<u8>,
}

#[derive(Clone, Copy)]
struct CaptureJob {
    wid: WindowId,
    identity: crate::window_identity::WindowIdentity,
    ticket: u64,
}

struct SnapshotCache {
    entries: HashMap<u64, (u64, Arc<Snapshot>, crate::window_identity::WindowIdentity)>,
    next_stamp: u64,
}

impl SnapshotCache {
    fn new() -> Self {
        Self {
            entries: HashMap::new(),
            next_stamp: 0,
        }
    }

    fn insert(
        &mut self,
        wid: u64,
        snap: Snapshot,
        identity: crate::window_identity::WindowIdentity,
    ) {
        let stamp = self.next_stamp;
        self.next_stamp += 1;
        self.entries.insert(wid, (stamp, Arc::new(snap), identity));
        while self.entries.len() > MAX_ENTRIES {
            let Some(&oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, (stamp, _, _))| *stamp)
                .map(|(wid, _)| wid)
            else {
                break;
            };
            self.entries.remove(&oldest);
        }
    }

    fn remove(&mut self, wid: u64) {
        self.entries.remove(&wid);
    }
}

struct Scheduler {
    cache: SnapshotCache,
    queue: VecDeque<CaptureJob>,
    running: HashSet<WindowId>,
    pending: HashMap<WindowId, u64>,
    next_ticket: u64,
}

impl Scheduler {
    fn new() -> Self {
        Self {
            cache: SnapshotCache::new(),
            queue: VecDeque::new(),
            running: HashSet::new(),
            pending: HashMap::new(),
            next_ticket: 0,
        }
    }

    fn enqueue(&mut self, wid: WindowId, identity: crate::window_identity::WindowIdentity) -> bool {
        if let Some(index) = self.queue.iter().position(|job| job.wid == wid) {
            self.queue.remove(index);
        } else if self.queue.len() >= MAX_PENDING {
            return false;
        }
        self.next_ticket = self.next_ticket.wrapping_add(1);
        let ticket = self.next_ticket;
        self.pending.insert(wid, ticket);
        self.queue.push_back(CaptureJob {
            wid,
            identity,
            ticket,
        });
        true
    }

    fn take_next(&mut self) -> Option<CaptureJob> {
        let index = self
            .queue
            .iter()
            .position(|job| !self.running.contains(&job.wid))?;
        let job = self.queue.remove(index)?;
        self.running.insert(job.wid);
        Some(job)
    }

    fn cancel_pending(&mut self, wid: WindowId) {
        self.pending.remove(&wid);
        self.queue.retain(|job| job.wid != wid);
    }

    fn remove(&mut self, wid: WindowId) {
        self.cancel_pending(wid);
        self.cache.remove(wid);
    }

    fn finish(&mut self, job: CaptureJob, snap: Option<Snapshot>) -> bool {
        self.running.remove(&job.wid);
        if self.pending.get(&job.wid) != Some(&job.ticket) {
            return false;
        }
        self.pending.remove(&job.wid);
        if let Some(snap) = snap {
            self.cache.insert(job.wid, snap, job.identity);
            true
        } else {
            false
        }
    }
}

static SCHEDULER: LazyLock<(Mutex<Scheduler>, Condvar)> =
    LazyLock::new(|| (Mutex::new(Scheduler::new()), Condvar::new()));
static START_WORKERS: Once = Once::new();

fn capture_eligible(hwnd: windows::Win32::Foundation::HWND, wid: WindowId) -> bool {
    if crate::is_placement_parked(wid) {
        return false;
    }
    let mut rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut rect).is_ok()
            && rect.right > rect.left
            && rect.bottom > rect.top
            && !MonitorFromRect(&rect, MONITOR_DEFAULTTONULL).0.is_null()
    }
}

fn capture_worker() {
    loop {
        let job = {
            let mut scheduler = SCHEDULER.0.lock().unwrap_or_else(|p| p.into_inner());
            loop {
                if let Some(job) = scheduler.take_next() {
                    break job;
                }
                scheduler = SCHEDULER
                    .1
                    .wait(scheduler)
                    .unwrap_or_else(|p| p.into_inner());
            }
        };
        let snap = window_id_to_hwnd(job.wid).ok().and_then(|hwnd| {
            let current = || {
                crate::window_identity::window_identity_matches(hwnd, job.identity)
                    && capture_eligible(hwnd, job.wid)
            };
            let snap = if current() {
                unsafe { capture_window(hwnd, job) }
            } else {
                None
            };
            if current() {
                snap
            } else {
                None
            }
        });
        let committed = SCHEDULER
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .finish(job, snap);
        SCHEDULER.1.notify_all();
        if committed {
            crate::overview::snapshot_completed();
        }
    }
}

/// Queue a best-effort capture for the daemon-recorded managed lifetime.
/// A full queue leaves the previous snapshot intact; newer requests supersede pending ones.
pub fn snapshot_capture(wid: WindowId, lifetime: u64) -> bool {
    let Ok(hwnd) = window_id_to_hwnd(wid) else {
        return false;
    };
    let Some(identity) = crate::window_identity::capture_window_identity(hwnd) else {
        return false;
    };
    if identity.managed_lifetime_token != Some(lifetime) {
        return false;
    }
    START_WORKERS.call_once(|| {
        for index in 0..CAPTURE_WORKERS {
            let _ = std::thread::Builder::new()
                .name(format!("snapshot-{index}"))
                .spawn(capture_worker);
        }
    });
    let accepted = SCHEDULER
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .enqueue(wid, identity);
    if accepted {
        SCHEDULER.1.notify_one();
    }
    accepted
}

/// Fetch the cached snapshot only while its managed lifetime still matches.
pub fn snapshot_get(wid: WindowId) -> Option<Arc<Snapshot>> {
    let (snap, identity) = {
        let scheduler = SCHEDULER.0.lock().unwrap_or_else(|p| p.into_inner());
        let (_, snap, identity) = scheduler.cache.entries.get(&wid)?;
        (Arc::clone(snap), *identity)
    };
    let hwnd = window_id_to_hwnd(wid).ok()?;
    crate::window_identity::window_identity_matches(hwnd, identity).then_some(snap)
}

/// Invalidate pending captures without discarding the last valid image.
pub fn snapshot_cancel_pending(wid: WindowId) {
    SCHEDULER
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .cancel_pending(wid);
}

/// Invalidate queued and in-flight captures as well as the cached image.
pub fn snapshot_remove(wid: WindowId) {
    SCHEDULER
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(wid);
}

struct Dib {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut core::ffi::c_void,
}

unsafe fn make_dib(screen_dc: HDC, w: i32, h: i32) -> Option<Dib> {
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: h, // positive = bottom-up
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    let bmp = CreateDIBSection(Some(screen_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
    let dc = CreateCompatibleDC(Some(screen_dc));
    let old = SelectObject(dc, bmp.into());
    Some(Dib { dc, bmp, old, bits })
}

unsafe fn release_dib(dib: Dib) {
    SelectObject(dib.dc, dib.old);
    let _ = DeleteDC(dib.dc);
    let _ = DeleteObject(dib.bmp.into());
}

fn scaled_dims(w: i32, h: i32) -> (i32, i32) {
    let longest = w.max(h);
    if longest <= MAX_SIDE {
        return (w, h);
    }
    let scale = f64::from(MAX_SIDE) / f64::from(longest);
    (
        ((f64::from(w) * scale).round() as i32).max(1),
        ((f64::from(h) * scale).round() as i32).max(1),
    )
}

unsafe fn capture_window(
    hwnd: windows::Win32::Foundation::HWND,
    job: CaptureJob,
) -> Option<Snapshot> {
    let mut rect = RECT::default();
    GetWindowRect(hwnd, &mut rect).ok()?;
    let w = i64::from(rect.right) - i64::from(rect.left);
    let h = i64::from(rect.bottom) - i64::from(rect.top);
    if w <= 0
        || h <= 0
        || w.checked_mul(h)
            .is_none_or(|pixels| pixels > MAX_CAPTURE_PIXELS)
    {
        return None;
    }
    let (w, h) = (w as i32, h as i32);

    let screen_dc = GetDC(None);
    let result = capture_into_dibs(screen_dc, hwnd, w, h, job);
    ReleaseDC(None, screen_dc);
    result
}

unsafe fn capture_into_dibs(
    screen_dc: HDC,
    hwnd: windows::Win32::Foundation::HWND,
    w: i32,
    h: i32,
    job: CaptureJob,
) -> Option<Snapshot> {
    let full = make_dib(screen_dc, w, h)?;
    let current = SCHEDULER
        .0
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .pending
        .get(&job.wid)
        == Some(&job.ticket);
    if !current {
        release_dib(full);
        return None;
    }
    crate::window_ops::record_snapshot_capture();
    if !PrintWindow(hwnd, full.dc, PW_RENDERFULLCONTENT).as_bool() {
        release_dib(full);
        return None;
    }
    let (dw, dh) = scaled_dims(w, h);
    let snap = if (dw, dh) == (w, h) {
        let _ = GdiFlush();
        copy_bits(&full, w, h)
    } else {
        let scaled = match make_dib(screen_dc, dw, dh) {
            Some(d) => d,
            None => {
                release_dib(full);
                return None;
            }
        };
        SetStretchBltMode(scaled.dc, HALFTONE);
        let _ = SetBrushOrgEx(scaled.dc, 0, 0, None);
        let blit = StretchBlt(scaled.dc, 0, 0, dw, dh, Some(full.dc), 0, 0, w, h, SRCCOPY);
        let _ = GdiFlush();
        let snap = blit.as_bool().then(|| copy_bits(&scaled, dw, dh)).flatten();
        release_dib(scaled);
        snap
    };
    release_dib(full);
    snap
}

unsafe fn copy_bits(dib: &Dib, w: i32, h: i32) -> Option<Snapshot> {
    if dib.bits.is_null() {
        return None;
    }
    let len = (w as usize) * (h as usize) * 4;
    let src = std::slice::from_raw_parts(dib.bits as *const u8, len);
    Some(Snapshot {
        width: w,
        height: h,
        bits: src.to_vec(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Condvar;

    #[derive(Default)]
    struct PrintGate {
        entered: usize,
        released: bool,
    }
    type PrintHook = (u64, u64, Arc<(Mutex<PrintGate>, Condvar)>);
    static PRINT_HOOK: Mutex<Option<PrintHook>> = Mutex::new(None);
    static PRINT_HOOK_TEST_LOCK: Mutex<()> = Mutex::new(());

    pub(super) unsafe fn print_window(
        hwnd: windows::Win32::Foundation::HWND,
        dc: HDC,
        flags: PRINT_WINDOW_FLAGS,
    ) -> windows::core::BOOL {
        let hook = PRINT_HOOK.lock().unwrap().clone();
        if let Some((blocked, other, gate)) = hook {
            let wid = hwnd.0 as usize as u64;
            if wid == blocked {
                let mut state = gate.0.lock().unwrap();
                state.entered += 1;
                gate.1.notify_all();
                while !state.released {
                    state = gate.1.wait(state).unwrap();
                }
                return windows::core::BOOL(1);
            }
            if wid == other {
                return windows::core::BOOL(1);
            }
        }
        windows::Win32::Storage::Xps::PrintWindow(hwnd, dc, flags)
    }

    fn private_desktop_available() -> bool {
        use windows::Win32::System::Threading::GetCurrentThreadId;
        #[link(name = "user32")]
        unsafe extern "system" {
            fn GetThreadDesktop(thread: u32) -> *mut std::ffi::c_void;
            fn GetUserObjectInformationW(
                handle: *mut std::ffi::c_void,
                index: i32,
                info: *mut std::ffi::c_void,
                length: u32,
                needed: *mut u32,
            ) -> i32;
        }
        let Ok(expected) = std::env::var("LEOPARDWM_TEST_DESKTOP") else {
            return false;
        };
        if !expected.starts_with("LeopardWM-test-") {
            return false;
        }
        let mut name = [0u16; 256];
        let mut needed = 0;
        let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
        if desktop.is_null()
            || unsafe {
                GetUserObjectInformationW(desktop, 2, name.as_mut_ptr().cast(), 512, &mut needed)
            } == 0
        {
            return false;
        }
        let Some(end) = name.iter().position(|&c| c == 0) else {
            return false;
        };
        String::from_utf16_lossy(&name[..end]) == expected
    }

    fn identity(token: u64) -> crate::window_identity::WindowIdentity {
        crate::window_identity::WindowIdentity {
            process_id: 1,
            thread_id: 2,
            managed_lifetime_token: Some(token),
        }
    }

    fn dummy(w: i32, h: i32) -> Snapshot {
        Snapshot {
            width: w,
            height: h,
            bits: vec![0; (w * h * 4) as usize],
        }
    }

    #[test]
    fn test_cache_evicts_oldest_beyond_capacity() {
        let mut cache = SnapshotCache::new();
        for wid in 0..(MAX_ENTRIES as u64 + 5) {
            cache.insert(wid, dummy(4, 4), identity(wid));
        }
        assert_eq!(cache.entries.len(), MAX_ENTRIES);
        for wid in 0..5 {
            assert!(
                !cache.entries.contains_key(&wid),
                "oldest entry {wid} must be evicted"
            );
        }
        assert!(
            cache.entries.contains_key(&(MAX_ENTRIES as u64 + 4)),
            "newest entry stays"
        );
    }

    #[test]
    fn test_cache_reinsert_refreshes_stamp() {
        let mut cache = SnapshotCache::new();
        for wid in 0..MAX_ENTRIES as u64 {
            cache.insert(wid, dummy(4, 4), identity(wid));
        }
        // Refresh wid 0, then overflow by one: wid 1 (now oldest) goes.
        cache.insert(0, dummy(8, 8), identity(0));
        cache.insert(999, dummy(4, 4), identity(999));
        assert!(cache.entries.contains_key(&0), "refreshed entry survives");
        assert!(!cache.entries.contains_key(&1), "stale entry evicted");
        assert_eq!(
            cache.entries.get(&0).unwrap().1.width,
            8,
            "refresh replaced the snapshot"
        );
    }

    #[test]
    fn test_cache_remove() {
        let mut cache = SnapshotCache::new();
        cache.insert(7, dummy(4, 4), identity(7));
        cache.remove(7);
        assert!(!cache.entries.contains_key(&7));
    }

    #[test]
    fn test_scaled_dims_caps_longest_side() {
        assert_eq!(scaled_dims(1920, 1080), (480, 270));
        assert_eq!(scaled_dims(1080, 1920), (270, 480));
        assert_eq!(
            scaled_dims(400, 300),
            (400, 300),
            "small windows keep their size"
        );
        assert_eq!(
            scaled_dims(5000, 10),
            (480, 1),
            "extreme aspect clamps to 1px"
        );
    }

    #[test]
    fn scheduler_bounds_and_invalidates_captures() {
        let mut scheduler = Scheduler::new();
        assert!(scheduler.enqueue(1, identity(1)));
        let old = scheduler.take_next().unwrap();
        assert!(scheduler.enqueue(1, identity(1)));
        assert!(scheduler.take_next().is_none());
        assert!(scheduler.enqueue(2, identity(2)));
        let other = scheduler.take_next().unwrap();
        assert_eq!(other.wid, 2);
        assert!(!scheduler.finish(other, None));
        assert!(!scheduler.finish(old, Some(dummy(8, 8))));
        let superseded = scheduler.take_next().unwrap();
        scheduler.cache.insert(1, dummy(4, 4), identity(1));
        scheduler.remove(1);
        assert!(scheduler.enqueue(1, identity(2)));
        assert!(!scheduler.finish(superseded, Some(dummy(8, 8))));
        assert!(!scheduler.cache.entries.contains_key(&1));
        let replacement = scheduler.take_next().unwrap();
        assert!(scheduler.finish(replacement, Some(dummy(3, 3))));
        assert!(scheduler.enqueue(1, identity(2)));
        let failed = scheduler.take_next().unwrap();
        assert!(!scheduler.finish(failed, None));
        assert_eq!(scheduler.cache.entries[&1].1.width, 3);
        assert!(scheduler.enqueue(1, identity(2)));
        let running = scheduler.take_next().unwrap();
        for wid in 2..(MAX_PENDING as u64 + 2) {
            assert!(scheduler.enqueue(wid, identity(wid)));
        }
        assert!(!scheduler.enqueue(999, identity(999)));
        assert!(!scheduler.enqueue(1, identity(2)));
        assert_eq!(scheduler.queue.len(), MAX_PENDING);
        assert!(scheduler.finish(running, Some(dummy(5, 5))));
        assert_eq!(scheduler.cache.entries[&1].1.width, 5);
    }

    #[test]
    fn retirement_invalidates_queued_and_dequeued_jobs_across_readmission() {
        let mut scheduler = Scheduler::new();
        scheduler.cache.insert(1, dummy(4, 4), identity(1));
        assert!(scheduler.enqueue(1, identity(1)));
        scheduler.remove(1);
        assert!(scheduler.take_next().is_none());
        assert!(!scheduler.cache.entries.contains_key(&1));

        assert!(scheduler.enqueue(1, identity(1)));
        let retired = scheduler.take_next().unwrap();
        scheduler.remove(1);
        assert_ne!(scheduler.pending.get(&1), Some(&retired.ticket));
        assert!(scheduler.enqueue(1, identity(2)));
        assert!(!scheduler.finish(retired, Some(dummy(8, 8))));
        assert!(!scheduler.cache.entries.contains_key(&1));
        let replacement = scheduler.take_next().unwrap();
        assert!(scheduler.finish(replacement, Some(dummy(3, 3))));
        assert_eq!(scheduler.cache.entries[&1].1.width, 3);
    }

    #[test]
    fn return_invalidates_pending_capture_without_evicting_cached_image() {
        let mut scheduler = Scheduler::new();
        scheduler.cache.insert(1, dummy(4, 4), identity(1));
        let prior = Arc::clone(&scheduler.cache.entries[&1].1);

        assert!(scheduler.enqueue(1, identity(1)));
        scheduler.cancel_pending(1);
        assert!(scheduler.take_next().is_none());
        assert!(Arc::ptr_eq(&scheduler.cache.entries[&1].1, &prior));

        assert!(scheduler.enqueue(1, identity(1)));
        let in_flight = scheduler.take_next().unwrap();
        scheduler.cancel_pending(1);
        assert!(scheduler.enqueue(1, identity(1)));
        assert!(!scheduler.finish(in_flight, Some(dummy(8, 8))));
        assert!(Arc::ptr_eq(&scheduler.cache.entries[&1].1, &prior));
        let next_departure = scheduler.take_next().unwrap();
        assert!(scheduler.finish(next_departure, Some(dummy(3, 3))));
        assert_eq!(scheduler.cache.entries[&1].1.width, 3);
    }

    #[test]
    fn blocked_snapshot_does_not_block_requests_or_other_windows() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        if !private_desktop_available() {
            eprintln!("snapshot fixture skipped: private test desktop unavailable");
            return;
        }
        let _serial = PRINT_HOOK_TEST_LOCK.lock().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel();
        let owner = std::thread::spawn(move || unsafe {
            let make_window = || {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    w!("STATIC"),
                    w!("fixture"),
                    WINDOW_STYLE::default(),
                    0,
                    0,
                    320,
                    240,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap()
            };
            let first = make_window();
            let second = make_window();
            ready_tx
                .send((first.0 as usize as u64, second.0 as usize as u64))
                .unwrap();
            if stop_rx.recv().is_ok() {
                DestroyWindow(first).unwrap();
                DestroyWindow(second).unwrap();
            } else {
                // Keep both HWNDs alive if capture completion could not be confirmed.
                loop {
                    std::thread::park();
                }
            }
        });
        let (wid, other) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let lifetime = crate::stamp_managed_lifetime_token(wid).unwrap();
        let other_lifetime = crate::stamp_managed_lifetime_token(other).unwrap();
        let gate = Arc::new((Mutex::new(PrintGate::default()), Condvar::new()));
        *PRINT_HOOK.lock().unwrap() = Some((wid, other, Arc::clone(&gate)));
        let rescue_gate = Arc::clone(&gate);
        let rescue = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(8);
            let mut state = rescue_gate.0.lock().unwrap();
            while !state.released {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    break;
                }
                state = rescue_gate.1.wait_timeout(state, remaining).unwrap().0;
            }
            state.released = true;
            rescue_gate.1.notify_all();
        });
        let accepted = snapshot_capture(wid, lifetime);
        let returned_before_release = !gate.0.lock().unwrap().released;
        let entered = {
            let state = gate.0.lock().unwrap();
            let (state, _) = gate
                .1
                .wait_timeout_while(state, Duration::from_secs(3), |s| s.entered == 0)
                .unwrap();
            state.entered > 0
        };
        let repeats_accepted = (0..5).all(|_| snapshot_capture(wid, lifetime));
        let other_accepted = snapshot_capture(other, other_lifetime);
        let deadline = Instant::now() + Duration::from_secs(3);
        while snapshot_get(other).is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let other_before_release =
            snapshot_get(other).is_some() && !gate.0.lock().unwrap().released;
        {
            let mut state = gate.0.lock().unwrap();
            state.released = true;
            gate.1.notify_all();
        }
        rescue.join().unwrap();
        let deadline = Instant::now() + Duration::from_secs(3);
        while snapshot_get(wid).is_none() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let captured = snapshot_get(wid).is_some();
        let entries = gate.0.lock().unwrap().entered;
        if captured && snapshot_get(other).is_some() {
            snapshot_remove(wid);
            snapshot_remove(other);
            *PRINT_HOOK.lock().unwrap() = None;
            stop_tx.send(()).unwrap();
            owner.join().unwrap();
        }
        assert!(accepted && returned_before_release && entered && repeats_accepted
            && other_accepted && other_before_release && captured && entries == 2,
            "accepted={accepted}, returned_before_release={returned_before_release}, entered={entered}, repeats_accepted={repeats_accepted}, other_accepted={other_accepted}, other_before_release={other_before_release}, captured={captured}, entries={entries}");
    }

    #[test]
    fn snapshot_keeps_cached_frame_when_window_is_parked_during_capture() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        use windows::core::w;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SetWindowPos, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
            WINDOW_EX_STYLE, WINDOW_STYLE,
        };
        if !private_desktop_available() {
            eprintln!("snapshot fixture skipped: private test desktop unavailable");
            return;
        }
        let _serial = PRINT_HOOK_TEST_LOCK.lock().unwrap();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (command_tx, command_rx) = mpsc::channel::<bool>();
        let (parked_tx, parked_rx) = mpsc::channel();
        let owner = std::thread::spawn(move || unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("fixture"),
                WINDOW_STYLE::default(),
                48,
                48,
                320,
                240,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            ready_tx.send(hwnd.0 as usize as u64).unwrap();
            while let Ok(park) = command_rx.recv() {
                if !park {
                    DestroyWindow(hwnd).unwrap();
                    return;
                }
                SetWindowPos(
                    hwnd,
                    None,
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                    crate::MOVE_OFFSCREEN_SENTINEL_COORD,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
                )
                .unwrap();
                parked_tx.send(()).unwrap();
            }
            loop {
                std::thread::park();
            }
        });
        let wid = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let lifetime = crate::stamp_managed_lifetime_token(wid).unwrap();
        let hwnd = window_id_to_hwnd(wid).unwrap();
        let identity = crate::window_identity::capture_window_identity(hwnd).unwrap();
        SCHEDULER
            .0
            .lock()
            .unwrap()
            .cache
            .insert(wid, dummy(4, 4), identity);
        let prior = snapshot_get(wid).unwrap();
        let gate = Arc::new((Mutex::new(PrintGate::default()), Condvar::new()));
        *PRINT_HOOK.lock().unwrap() = Some((wid, 0, Arc::clone(&gate)));
        let rescue_gate = Arc::clone(&gate);
        let rescue = std::thread::spawn(move || {
            let state = rescue_gate.0.lock().unwrap();
            let (mut state, _) = rescue_gate
                .1
                .wait_timeout_while(state, Duration::from_secs(8), |s| !s.released)
                .unwrap();
            state.released = true;
            rescue_gate.1.notify_all();
        });
        let accepted = snapshot_capture(wid, lifetime);
        let entered = {
            let state = gate.0.lock().unwrap();
            let (state, _) = gate
                .1
                .wait_timeout_while(state, Duration::from_secs(3), |s| s.entered == 0)
                .unwrap();
            state.entered == 1 && !state.released
        };
        command_tx.send(true).unwrap();
        let parked = parked_rx.recv_timeout(Duration::from_secs(3)).is_ok();
        {
            let mut state = gate.0.lock().unwrap();
            state.released = true;
            gate.1.notify_all();
        }
        rescue.join().unwrap();
        let pending = || {
            let scheduler = SCHEDULER.0.lock().unwrap();
            scheduler.pending.contains_key(&wid) || scheduler.running.contains(&wid)
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        while pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let first_drained = !pending();
        let preserved_after = snapshot_get(wid).is_some_and(|snap| Arc::ptr_eq(&snap, &prior));
        let accepted_again = snapshot_capture(wid, lifetime);
        let deadline = Instant::now() + Duration::from_secs(3);
        while pending() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let second_drained = !pending();
        let preserved_before = snapshot_get(wid).is_some_and(|snap| Arc::ptr_eq(&snap, &prior));
        let entries = gate.0.lock().unwrap().entered;
        if first_drained && second_drained {
            snapshot_remove(wid);
            *PRINT_HOOK.lock().unwrap() = None;
            command_tx.send(false).unwrap();
            owner.join().unwrap();
        }
        assert!(accepted && entered && parked && first_drained && preserved_after
            && accepted_again && second_drained && preserved_before && entries == 1,
            "accepted={accepted} entered={entered} parked={parked} first_drained={first_drained} preserved_after={preserved_after} accepted_again={accepted_again} second_drained={second_drained} preserved_before={preserved_before} entries={entries}");
    }

    #[test]
    fn snapshot_cache_rejects_a_changed_managed_lifetime() {
        if !private_desktop_available() {
            eprintln!("snapshot fixture skipped: private test desktop unavailable");
            return;
        }
        unsafe {
            use windows::core::w;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WINDOW_STYLE,
            };
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("fixture"),
                WINDOW_STYLE::default(),
                0,
                0,
                10,
                10,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let wid = hwnd.0 as usize as u64;
            crate::stamp_managed_lifetime_token(wid).unwrap();
            let original_identity = crate::window_identity::capture_window_identity(hwnd).unwrap();
            SCHEDULER
                .0
                .lock()
                .unwrap()
                .cache
                .insert(wid, dummy(4, 4), original_identity);
            assert!(snapshot_get(wid).is_some());
            crate::stamp_managed_lifetime_token(wid).unwrap();
            assert!(snapshot_get(wid).is_none());
            snapshot_remove(wid);
            DestroyWindow(hwnd).unwrap();
        }
    }

    #[test]
    fn test_capture_invalid_window_returns_false() {
        use windows::Win32::Foundation::HWND;

        assert!(!snapshot_capture(0, 1));
        assert!(snapshot_get(0).is_none());
        let job = CaptureJob {
            wid: 0,
            identity: identity(1),
            ticket: 1,
        };
        assert!(unsafe { capture_window(HWND::default(), job) }.is_none());
    }
}
