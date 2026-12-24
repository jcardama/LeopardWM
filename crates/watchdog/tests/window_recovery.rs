#![cfg(windows)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::{w, BOOL, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, ResumeThread, SuspendThread,
    TerminateProcess, WaitForSingleObject, CREATE_SUSPENDED, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, GetPropW,
    GetWindowLongW, GetWindowRect, PeekMessageW, PostMessageW, PostThreadMessageW, SetPropW,
    SetWindowLongPtrW, SetWindowPos, GWLP_WNDPROC, GWL_EXSTYLE, HWND_TOPMOST, MSG,
    PEEK_MESSAGE_REMOVE_TYPE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WM_APP,
    WM_NULL, WM_QUIT, WM_WINDOWPOSCHANGED, WM_WINDOWPOSCHANGING, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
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
    fn CloseDesktop(desktop: *mut c_void) -> i32;
    fn EnumDesktopWindows(
        desktop: *mut c_void,
        callback: Option<unsafe extern "system" fn(HWND, LPARAM) -> BOOL>,
        data: LPARAM,
    ) -> BOOL;
    fn GetThreadDesktop(thread: u32) -> *mut c_void;
    fn SetThreadDesktop(desktop: *mut c_void) -> i32;
    fn GetProcessWindowStation() -> *mut c_void;
    fn GetUserObjectInformationW(
        object: *mut c_void,
        index: i32,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

fn object_name(object: *mut c_void) -> String {
    assert!(!object.is_null());
    let mut needed = 0;
    unsafe {
        GetUserObjectInformationW(object, 2, std::ptr::null_mut(), 0, &mut needed);
    }
    assert!(needed > 0);
    let mut value = vec![0u16; (needed as usize).div_ceil(2)];
    assert_ne!(
        unsafe {
            GetUserObjectInformationW(object, 2, value.as_mut_ptr().cast(), needed, &mut needed)
        },
        0
    );
    value.truncate(value.iter().position(|&ch| ch == 0).unwrap());
    String::from_utf16(&value).unwrap()
}

struct Desktop {
    handle: usize,
    name: String,
    path: String,
}
impl Desktop {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let name = format!(
            "LeopardWM-recovery-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let handle = unsafe {
            CreateDesktopW(
                wide.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0x1000_0000,
                std::ptr::null(),
            )
        };
        assert!(
            !handle.is_null(),
            "CreateDesktopW failed: {}",
            std::io::Error::last_os_error()
        );
        let path = format!(
            "{}\\{}",
            object_name(unsafe { GetProcessWindowStation() }),
            name
        );
        Self {
            handle: handle as usize,
            name,
            path,
        }
    }
    fn spawn_child(&self) -> RecoveryChild {
        self.spawn_child_with_flags(PROCESS_CREATION_FLAGS(0))
    }
    fn spawn_child_with_flags(&self, flags: PROCESS_CREATION_FLAGS) -> RecoveryChild {
        let exe = env!("CARGO_BIN_EXE_leopardwm-watchdog");
        let executable: Vec<u16> = exe.encode_utf16().chain(Some(0)).collect();
        let mut command: Vec<u16> = format!("\"{exe}\" --leopardwm-recover-windows")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut desktop: Vec<u16> = self.path.encode_utf16().chain(Some(0)).collect();
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop.as_mut_ptr()),
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR(executable.as_ptr()),
                Some(PWSTR(command.as_mut_ptr())),
                None,
                None,
                false,
                flags,
                None,
                PCWSTR::null(),
                &startup,
                &mut process,
            )
            .expect("launch private recovery child");
        }
        RecoveryChild(process)
    }
    fn window_order(&self) -> Vec<u64> {
        unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> BOOL {
            let ids = &mut *(data.0 as *mut Vec<u64>);
            ids.push(hwnd.0 as usize as u64);
            BOOL(1)
        }
        let mut ids = Vec::new();
        assert!(unsafe {
            EnumDesktopWindows(
                self.handle as *mut c_void,
                Some(collect),
                LPARAM((&mut ids as *mut Vec<u64>) as isize),
            )
        }
        .as_bool());
        ids
    }
    fn run_child(&self) -> (u32, Duration) {
        let start = Instant::now();
        let child = self.spawn_child();
        (child.wait(), start.elapsed())
    }
}
struct RecoveryChild(PROCESS_INFORMATION);
impl RecoveryChild {
    fn wait(&self) -> u32 {
        let wait = unsafe { WaitForSingleObject(self.0.hProcess, 5000) };
        assert_eq!(wait, WAIT_OBJECT_0, "recovery child exceeded test cap");
        let mut code = 0;
        unsafe { GetExitCodeProcess(self.0.hProcess, &mut code) }.unwrap();
        code
    }
    fn terminate(&self) {
        unsafe { TerminateProcess(self.0.hProcess, 99) }.expect("terminate recovery child");
        assert_eq!(self.wait(), 99);
    }
}
impl Drop for RecoveryChild {
    fn drop(&mut self) {
        unsafe {
            if WaitForSingleObject(self.0.hProcess, 0) != WAIT_OBJECT_0 {
                let _ = TerminateProcess(self.0.hProcess, 99);
                let _ = WaitForSingleObject(self.0.hProcess, 5000);
            }
            let _ = CloseHandle(self.0.hThread);
            let _ = CloseHandle(self.0.hProcess);
        }
    }
}
impl Drop for Desktop {
    fn drop(&mut self) {
        assert_ne!(unsafe { CloseDesktop(self.handle as *mut c_void) }, 0);
    }
}

#[derive(Default)]
struct Control {
    hold: AtomicBool,
    entered: AtomicBool,
    released: Mutex<bool>,
    wake: Condvar,
    barrier: AtomicBool,
    delay_ms: AtomicU64,
    delay_each_ms: AtomicU64,
    sent_only: AtomicBool,
    sent_entered: AtomicBool,
    watch_late: AtomicBool,
    placing_newer: AtomicBool,
    late_move: AtomicBool,
    suspend_on_position: AtomicBool,
    child_thread: AtomicUsize,
    suspended: AtomicBool,
    position_calls: AtomicU64,
    probe_delay_ms: AtomicU64,
    probes: AtomicUsize,
    probes_at_landing: AtomicUsize,
    landings: Arc<AtomicUsize>,
    observed_landings: Mutex<Option<Arc<AtomicUsize>>>,
    observed_at_landing: AtomicUsize,
    destroyed: AtomicBool,
}
impl Control {
    fn release(&self) {
        *self.released.lock().unwrap() = true;
        self.wake.notify_all();
    }
}
const HANG: u32 = WM_APP + 92;
const BARRIER: u32 = WM_APP + 93;
const SENT_ONLY: u32 = WM_APP + 94;
const PLACE_NEWER: u32 = WM_APP + 95;
const DESTROY_FIXTURE: u32 = WM_APP + 96;
unsafe extern "system" fn owner_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = GetPropW(hwnd, w!("LeopardWMRecoveryTestControl")).0;
    if !ptr.is_null() {
        let control = &*(ptr as *const Control);
        if msg == WM_NULL && control.probe_delay_ms.load(Ordering::SeqCst) > 0 {
            if control.probes.fetch_add(1, Ordering::SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(
                    control.probe_delay_ms.load(Ordering::SeqCst),
                ));
            }
            return LRESULT(0);
        }
        if msg == WM_WINDOWPOSCHANGING {
            control.position_calls.fetch_add(1, Ordering::SeqCst);
            if control.suspend_on_position.swap(false, Ordering::SeqCst) {
                let thread = HANDLE(control.child_thread.load(Ordering::SeqCst) as *mut c_void);
                control
                    .suspended
                    .store(SuspendThread(thread) != u32::MAX, Ordering::SeqCst);
            }
        }
        if msg == HANG || msg == WM_WINDOWPOSCHANGING && control.hold.swap(false, Ordering::SeqCst)
        {
            control.entered.store(true, Ordering::SeqCst);
            let release = control.released.lock().unwrap_or_else(|e| e.into_inner());
            let _ = control
                .wake
                .wait_timeout_while(release, Duration::from_secs(10), |released| !*released)
                .unwrap_or_else(|e| e.into_inner());
        } else if msg == WM_WINDOWPOSCHANGING {
            let delay = control
                .delay_ms
                .swap(0, Ordering::SeqCst)
                .max(control.delay_each_ms.load(Ordering::SeqCst));
            if delay > 0 {
                control.entered.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(delay));
            }
        } else if msg == SENT_ONLY {
            control.sent_entered.store(true, Ordering::SeqCst);
            while control.sent_only.load(Ordering::SeqCst) {
                let mut message = MSG::default();
                let _ = PeekMessageW(
                    &mut message,
                    None,
                    0,
                    0,
                    PEEK_MESSAGE_REMOVE_TYPE(0x0040_0000),
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        } else if msg == PLACE_NEWER {
            control.placing_newer.store(true, Ordering::SeqCst);
            SetWindowPos(
                hwnd,
                None,
                333,
                333,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .expect("place newer window");
            control.placing_newer.store(false, Ordering::SeqCst);
            return LRESULT(0);
        } else if msg == WM_WINDOWPOSCHANGED {
            control
                .probes_at_landing
                .store(control.probes.load(Ordering::SeqCst), Ordering::SeqCst);
            control.landings.fetch_add(1, Ordering::SeqCst);
            if let Some(observed) = control.observed_landings.lock().unwrap().as_ref() {
                let count = observed.load(Ordering::SeqCst) + 1;
                let _ = control.observed_at_landing.compare_exchange(
                    0,
                    count,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                );
            }
            if control.watch_late.load(Ordering::SeqCst)
                && !control.placing_newer.load(Ordering::SeqCst)
            {
                control.late_move.store(true, Ordering::SeqCst);
            }
        } else if msg == BARRIER {
            control.barrier.store(true, Ordering::SeqCst);
            return LRESULT(0);
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
struct Owner {
    id: u64,
    other_ids: Vec<u64>,
    thread_id: u32,
    control: Arc<Control>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Owner {
    fn new(desktop: &Desktop) -> Self {
        Self::with_windows(desktop, 1)
    }
    fn with_windows(desktop: &Desktop, count: usize) -> Self {
        let handle = desktop.handle;
        let name = desktop.name.clone();
        let control = Arc::new(Control::default());
        let own_control = Arc::clone(&control);
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || unsafe {
            assert_ne!(
                SetThreadDesktop(handle as *mut c_void),
                0,
                "SetThreadDesktop failed"
            );
            assert_eq!(object_name(GetThreadDesktop(GetCurrentThreadId())), name);
            let mut windows = Vec::new();
            for _ in 0..count {
                let hwnd = CreateWindowExW(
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
                .unwrap();
                let id = hwnd.0 as usize as u64;
                leopardwm_platform_win32::move_window_offscreen(id).unwrap();
                SetPropW(
                    hwnd,
                    w!("LeopardWMRecoveryTestControl"),
                    Some(HANDLE(Arc::as_ptr(&own_control) as *mut c_void)),
                )
                .unwrap();
                SetWindowLongPtrW(hwnd, GWLP_WNDPROC, owner_proc as *const () as isize);
                windows.push(hwnd);
            }
            let ids: Vec<_> = windows.iter().map(|hwnd| hwnd.0 as usize as u64).collect();
            tx.send((ids, GetCurrentThreadId())).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == DESTROY_FIXTURE {
                    let index = windows
                        .iter()
                        .position(|hwnd| hwnd.0 as usize == msg.wParam.0)
                        .unwrap();
                    DestroyWindow(windows.remove(index)).unwrap();
                    own_control.destroyed.store(true, Ordering::SeqCst);
                } else {
                    DispatchMessageW(&msg);
                }
            }
            for hwnd in windows {
                let _ = DestroyWindow(hwnd);
            }
        });
        let (ids, thread_id) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let owner = Self {
            id: ids[0],
            other_ids: ids[1..].to_vec(),
            thread_id,
            control,
            thread: Some(thread),
        };
        assert!(owner.parked(), "fixture window was not parked");
        for &id in &owner.other_ids {
            assert!(is_parked(id), "fixture window was not parked");
        }
        owner
    }
    fn hwnd(&self) -> HWND {
        HWND(self.id as usize as *mut c_void)
    }
    fn position(&self) -> (i32, i32) {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(self.hwnd(), &mut rect) }.unwrap();
        (rect.left, rect.top)
    }
    fn parked(&self) -> bool {
        let (x, y) = self.position();
        leopardwm_platform_win32::is_move_offscreen_sentinel_position(x, y)
    }
    fn place_newer(&self) {
        unsafe {
            SetWindowPos(
                self.hwnd(),
                None,
                333,
                333,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
        }
        .unwrap();
    }
    fn topmost(&self) -> bool {
        unsafe { GetWindowLongW(self.hwnd(), GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
    }
    fn make_marked_topmost_float(&self) {
        unsafe {
            SetWindowPos(
                self.hwnd(),
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .unwrap();
            SetPropW(
                self.hwnd(),
                w!("LeopardWMFloatingTopmost"),
                Some(HANDLE(std::ptr::dangling_mut::<c_void>())),
            )
            .unwrap();
        }
        assert!(self.topmost(), "fixture window was not made topmost");
        assert!(self.parked(), "fixture window left its parked position");
    }
    fn post(&self, message: u32) {
        unsafe { PostMessageW(Some(self.hwnd()), message, WPARAM(0), LPARAM(0)) }.unwrap();
    }
    fn drain(&self) {
        self.control.barrier.store(false, Ordering::SeqCst);
        unsafe { PostMessageW(Some(self.hwnd()), BARRIER, WPARAM(0), LPARAM(0)) }.unwrap();
        assert!(wait_until(|| self.control.barrier.load(Ordering::SeqCst)));
    }
}
impl Drop for Owner {
    fn drop(&mut self) {
        self.control.release();
        self.control.sent_only.store(false, Ordering::SeqCst);
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}
fn is_parked(id: u64) -> bool {
    let mut rect = RECT::default();
    unsafe { GetWindowRect(HWND(id as usize as *mut c_void), &mut rect) }.unwrap();
    leopardwm_platform_win32::is_move_offscreen_sentinel_position(rect.left, rect.top)
}
fn wait_until(condition: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !condition() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

fn acquire_on_desktop(desktop: &Desktop, timeout: Duration) -> bool {
    let handle = desktop.handle;
    std::thread::spawn(move || {
        assert_ne!(unsafe { SetThreadDesktop(handle as *mut c_void) }, 0);
        match leopardwm_platform_win32::window_owner_lock::acquire(timeout) {
            Ok(_guard) => true,
            Err(leopardwm_platform_win32::window_owner_lock::AcquireError::TimedOut) => false,
            Err(error) => panic!("lock acquisition failed: {error}"),
        }
    })
    .join()
    .unwrap()
}

#[test]
fn recovery_demotes_marked_topmost_floats_after_taking_the_desktop() {
    let desktop = Desktop::new();
    let owner = Owner::new(&desktop);
    owner.make_marked_topmost_float();
    let (code, _) = desktop.run_child();
    assert_eq!(code, 0);
    assert!(!owner.parked(), "parked window was not restored");
    assert!(
        wait_until(|| !owner.topmost()),
        "recovery child left a marked floating window topmost"
    );
}

#[test]
fn recovery_skips_desktop_owned_by_another_thread() {
    let desktop = Desktop::new();
    let owner = Owner::new(&desktop);
    owner.make_marked_topmost_float();
    let handle = desktop.handle;
    let (ready_tx, ready_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let holder = std::thread::spawn(move || {
        assert_ne!(unsafe { SetThreadDesktop(handle as *mut c_void) }, 0);
        let _guard =
            leopardwm_platform_win32::window_owner_lock::acquire(Duration::from_secs(1)).unwrap();
        ready_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let (code, _) = desktop.run_child();
    assert_eq!(code, 3);
    owner.drain();
    assert!(owner.parked());
    assert!(
        owner.topmost(),
        "recovery demoted a floating window on a desktop another thread owns"
    );
    release_tx.send(()).unwrap();
    holder.join().unwrap();
}

#[test]
fn recovery_acquires_abandoned_desktop_lock() {
    let desktop = Desktop::new();
    let owner = Owner::new(&desktop);
    let handle = desktop.handle;
    std::thread::spawn(move || {
        assert_ne!(unsafe { SetThreadDesktop(handle as *mut c_void) }, 0);
        let guard =
            leopardwm_platform_win32::window_owner_lock::acquire(Duration::from_secs(1)).unwrap();
        std::mem::forget(guard);
    })
    .join()
    .unwrap();
    let (code, _) = desktop.run_child();
    assert_eq!(code, 0);
    assert!(!owner.parked());
}

#[test]
fn recovery_holds_desktop_lock_until_blocked_move_finishes() {
    let desktop = Desktop::new();
    let owner = Owner::new(&desktop);
    owner.control.hold.store(true, Ordering::SeqCst);
    let child = desktop.spawn_child();
    assert!(wait_until(|| owner.control.entered.load(Ordering::SeqCst)));
    assert!(!acquire_on_desktop(&desktop, Duration::from_millis(100)));
    owner.control.release();
    assert_eq!(child.wait(), 0);
    assert!(!owner.parked());
    assert!(acquire_on_desktop(&desktop, Duration::from_secs(1)));
}

#[test]
fn terminated_child_cannot_land_a_blocked_synchronous_move() {
    let desktop = Desktop::new();
    let blocked = Owner::new(&desktop);
    let canary = Owner::new(&desktop);
    blocked.control.hold.store(true, Ordering::SeqCst);
    let child = desktop.spawn_child();
    assert!(
        wait_until(|| blocked.control.entered.load(Ordering::SeqCst) && !canary.parked()),
        "fixture did not enter positioning or private desktop canary was not restored"
    );
    child.terminate();
    blocked.control.watch_late.store(true, Ordering::SeqCst);
    blocked.post(PLACE_NEWER);
    blocked.control.release();
    blocked.drain();
    assert!(
        !blocked.control.late_move.load(Ordering::SeqCst),
        "blocked synchronous recovery move landed after child termination"
    );
    assert_eq!(blocked.position(), (333, 333));
}

fn stale_owner_head_does_not_block_sibling() {
    let desktop = Desktop::new();
    let owner = Owner::with_windows(&desktop, 2);
    let canary = Owner::new(&desktop);
    let order = desktop.window_order();
    let canary_index = order.iter().position(|&id| id == canary.id).unwrap();
    let a_index = order.iter().position(|&id| id == owner.id).unwrap();
    let b_index = order
        .iter()
        .position(|&id| id == owner.other_ids[0])
        .unwrap();
    assert!(
        canary_index < a_index && canary_index < b_index,
        "fixture canary must precede the owner windows"
    );
    let (stale, survivor) = if a_index < b_index {
        (owner.id, owner.other_ids[0])
    } else {
        (owner.other_ids[0], owner.id)
    };
    owner.post(HANG);
    assert!(wait_until(|| owner.control.entered.load(Ordering::SeqCst)));
    canary.control.hold.store(true, Ordering::SeqCst);
    canary
        .control
        .suspend_on_position
        .store(true, Ordering::SeqCst);
    let child = desktop.spawn_child_with_flags(CREATE_SUSPENDED);
    canary
        .control
        .child_thread
        .store(child.0.hThread.0 as usize, Ordering::SeqCst);
    assert_ne!(unsafe { ResumeThread(child.0.hThread) }, u32::MAX);
    assert!(
        wait_until(|| canary.control.entered.load(Ordering::SeqCst)),
        "canary positioning did not start"
    );
    assert!(
        canary.control.suspended.load(Ordering::SeqCst),
        "could not suspend recovery child"
    );
    assert_eq!(
        owner.control.position_calls.load(Ordering::SeqCst),
        0,
        "owner was reached before the capture barrier"
    );
    assert!(is_parked(survivor));
    owner.control.release();
    unsafe {
        PostThreadMessageW(
            owner.thread_id,
            DESTROY_FIXTURE,
            WPARAM(stale as usize),
            LPARAM(0),
        )
    }
    .unwrap();
    assert!(
        wait_until(|| owner.control.destroyed.load(Ordering::SeqCst)),
        "fixture window was not destroyed"
    );
    canary.control.release();
    assert_ne!(unsafe { ResumeThread(child.0.hThread) }, u32::MAX);
    let code = child.wait();
    assert!(!canary.parked(), "private desktop canary was not restored");
    assert_eq!(code, 0, "destroyed queue head blocked its live sibling");
    assert!(!is_parked(survivor), "live sibling stayed parked");
}

#[test]
fn recovery_handles_owner_states() {
    #[derive(Clone, Copy, Debug)]
    enum Case {
        HungWithManyResponsive,
        StaleHead,
        BusyThenResponsive,
        Responsive,
        Hung,
        SlowMoveWithSecondWindow,
        BlockedMove,
    }
    for case in [
        Case::HungWithManyResponsive,
        Case::StaleHead,
        Case::BusyThenResponsive,
        Case::Responsive,
        Case::Hung,
        Case::SlowMoveWithSecondWindow,
        Case::BlockedMove,
    ] {
        if matches!(case, Case::StaleHead) {
            stale_owner_head_does_not_block_sibling();
            continue;
        }
        let desktop = Desktop::new();
        let canary = Owner::new(&desktop);
        let owner = Owner::with_windows(
            &desktop,
            match case {
                Case::SlowMoveWithSecondWindow => 2,
                Case::HungWithManyResponsive => 16,
                _ => 1,
            },
        );
        let hung = if matches!(case, Case::HungWithManyResponsive) {
            let hung = Owner::new(&desktop);
            hung.post(HANG);
            assert!(wait_until(|| hung.control.entered.load(Ordering::SeqCst)));
            Some(hung)
        } else {
            None
        };
        match case {
            Case::BusyThenResponsive | Case::Hung => {
                owner.post(HANG);
                assert!(wait_until(|| owner.control.entered.load(Ordering::SeqCst)));
            }
            Case::SlowMoveWithSecondWindow => owner.control.delay_ms.store(150, Ordering::SeqCst),
            Case::BlockedMove => owner.control.hold.store(true, Ordering::SeqCst),
            Case::Responsive | Case::HungWithManyResponsive => {}
            Case::StaleHead => unreachable!(),
        }
        let start = Instant::now();
        let child = desktop.spawn_child();
        if matches!(case, Case::BusyThenResponsive) {
            assert!(
                wait_until(|| !canary.parked()),
                "{case:?}: canary was not restored"
            );
            std::thread::sleep(Duration::from_millis(150));
            owner.control.release();
        }
        let code = child.wait();
        assert!(
            start.elapsed() < Duration::from_secs(4),
            "{case:?}: recovery exceeded cap"
        );
        assert!(
            !canary.parked(),
            "{case:?}: private desktop canary was not restored"
        );
        match case {
            Case::StaleHead => unreachable!(),
            Case::HungWithManyResponsive => {
                assert_eq!(code, 2);
                assert!(!owner.parked(), "{case:?}: responsive owner stayed parked");
                for &id in &owner.other_ids {
                    assert!(!is_parked(id), "{case:?}: responsive sibling stayed parked");
                }
                let hung = hung.as_ref().unwrap();
                assert!(hung.parked());
                hung.control.release();
                hung.drain();
                assert!(hung.parked(), "hung owner received a late restore");
            }
            Case::Responsive | Case::BusyThenResponsive | Case::SlowMoveWithSecondWindow => {
                assert_eq!(code, 0, "{case:?}: responsive owner was not restored");
                assert!(!owner.parked(), "{case:?}: owner stayed parked");
                for &id in &owner.other_ids {
                    assert!(!is_parked(id), "{case:?}: second window stayed parked");
                }
                if matches!(case, Case::SlowMoveWithSecondWindow) {
                    assert!(owner.control.entered.load(Ordering::SeqCst));
                }
            }
            Case::Hung | Case::BlockedMove => {
                assert!(owner.control.entered.load(Ordering::SeqCst));
                assert_eq!(code, 2, "{case:?}: blocked owner should be incomplete");
                assert!(owner.parked(), "{case:?}: blocked owner moved prematurely");
                owner.control.release();
                owner.drain();
                assert!(
                    owner.parked(),
                    "{case:?}: a recovery move landed after child exit"
                );
                owner.place_newer();
                owner.drain();
                assert_eq!(owner.position(), (333, 333));
            }
        }
    }
}

#[test]
fn fair_slow_owner_does_not_starve_a_due_retry() {
    let desktop = Desktop::new();
    let canary = Owner::new(&desktop);
    let busy = Owner::new(&desktop);
    let slow = Owner::with_windows(&desktop, 16);
    slow.control.delay_each_ms.store(55, Ordering::SeqCst);
    busy.control.probe_delay_ms.store(150, Ordering::SeqCst);
    let order = desktop.window_order();
    let slow_last = std::iter::once(slow.id)
        .chain(slow.other_ids.iter().copied())
        .map(|id| order.iter().position(|&entry| entry == id).unwrap())
        .max()
        .unwrap();
    assert!(slow_last < order.iter().position(|&id| id == busy.id).unwrap());
    assert!(slow_last < order.iter().position(|&id| id == canary.id).unwrap());
    for control in [&canary.control, &busy.control] {
        *control.observed_landings.lock().unwrap() = Some(Arc::clone(&slow.control.landings));
    }

    let child = desktop.spawn_child();
    let code = child.wait();
    assert!(!busy.parked(), "retried owner stayed parked");
    assert!(
        busy.control.probes_at_landing.load(Ordering::SeqCst) >= 2,
        "retried owner landed without receiving a second probe"
    );
    assert!(!canary.parked(), "responsive canary stayed parked");
    for (name, control) in [("responsive", &canary.control), ("retried", &busy.control)] {
        let observed = control.observed_at_landing.load(Ordering::SeqCst);
        assert_ne!(observed, 0, "{name} owner did not land");
        let count = observed - 1;
        assert!(count <= 8, "{name} owner landed after {count} slow moves");
    }
    assert!(
        matches!(code, 0 | 2),
        "unexpected recovery child exit {code}"
    );
}

#[test]
fn slow_move_finishing_after_deadline_cannot_land_late() {
    let desktop = Desktop::new();
    let canary = Owner::new(&desktop);
    let slow = Owner::new(&desktop);
    slow.control.delay_ms.store(1600, Ordering::SeqCst);
    let (code, _) = desktop.run_child();
    assert!(slow.control.entered.load(Ordering::SeqCst));
    assert_eq!(code, 2);
    assert!(!canary.parked(), "private desktop canary was not restored");
    slow.drain();
    let after_release = slow.position();
    assert!(
        slow.parked(),
        "slow recovery move landed after child exited: {after_release:?}"
    );
    slow.place_newer();
    slow.drain();
    assert_eq!(slow.position(), (333, 333));
}

#[test]
fn sent_only_pump_cannot_receive_a_stale_posted_restore() {
    let desktop = Desktop::new();
    let canary = Owner::new(&desktop);
    let owner = Owner::new(&desktop);
    owner.control.sent_only.store(true, Ordering::SeqCst);
    owner.post(SENT_ONLY);
    assert!(wait_until(|| owner
        .control
        .sent_entered
        .load(Ordering::SeqCst)));
    let (code, _) = desktop.run_child();
    assert_eq!(code, 0);
    assert!(!canary.parked(), "private desktop canary was not restored");
    assert!(
        !owner.parked(),
        "restore must finish without the owner draining posted messages"
    );
    std::thread::sleep(Duration::from_millis(250));
    owner.place_newer();
    owner.control.sent_only.store(false, Ordering::SeqCst);
    owner.drain();
    assert_eq!(owner.position(), (333, 333));
}
