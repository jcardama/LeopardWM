//! DWM thumbnails for ghost-animation of swap-chain-sensitive windows.
//!
//! Chromium/Electron/Mozilla/Cascadia renderers can desync under per-frame
//! `SetWindowPos`. Animate a cloaked source HWND's thumbnail destination
//! instead of moving the live window.
//!
//! Registration is in `crates/daemon/src/transitions.rs`; per-frame updates
//! are in `crates/daemon/src/animation_worker.rs`.

use crate::{window_id_to_hwnd, Win32Error};
use leopardwm_core_layout::{Rect, WindowId};
use std::ffi::c_void;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use tracing::warn;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties, DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY,
    DWM_TNP_RECTDESTINATION, DWM_TNP_RECTSOURCE, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS,
    HBITMAP, HDC,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, GetSystemMetrics,
    RegisterClassW, SetWindowPos, UpdateLayeredWindow, CW_USEDEFAULT, HWND_NOTOPMOST, HWND_TOPMOST,
    MSG, SET_WINDOW_POS_FLAGS, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN,
    SM_YVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, ULW_ALPHA, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};

/// Class name for the singleton thumbnail host window. Listed in
/// `enumeration::should_skip_window_by_class` so we don't try to manage
/// our own overlay.
pub(crate) const THUMBNAIL_HOST_CLASS: &str = "LeopardWMThumbnailHost";

/// Lock-free mirror of `Z_ORDER_STATE.balance` for the health metric.
static REGISTER_BALANCE: AtomicI64 = AtomicI64::new(0);

/// Serializes register/unregister z-order side effects so concurrent
/// register/unregister can't interleave between the atomic balance update
/// and the `set_topmost` side effect.
///
/// Without this, the bad interleaving is:
///   T1 unregister: balance=1→0, about to call set_topmost(false)
///   T2 register:   balance=0→1, calls set_topmost(true) first
///   T1 unregister: calls set_topmost(false)  ← host left non-topmost with a live thumbnail
struct ZOrderState {
    /// Every handle we own, wherever it is composited (health metric).
    balance: i64,
    /// Handles composited on the singleton HOST only — drives the host's
    /// topmost promotion/demotion. Overview-overlay registrations are
    /// excluded: shuffling the host's z-order around the (itself topmost)
    /// overview window caused visible z churn at overview open/close.
    host_balance: i64,
}
static Z_ORDER_STATE: Mutex<ZOrderState> = Mutex::new(ZOrderState {
    balance: 0,
    host_balance: 0,
});

/// Outstanding owned thumbnail registrations, including overview thumbnails.
/// Returns to zero when all owners release their handles.
pub fn current_register_balance() -> i64 {
    REGISTER_BALANCE.load(Ordering::Relaxed)
}

/// RAII wrapper around an `HTHUMBNAIL`. Unregisters on drop unless the
/// handle has been transferred out via [`ThumbnailHandle::into_isize`].
///
/// `Send` + `Sync` safety: `HTHUMBNAIL` is a kernel-level handle managed
/// by `dwm.exe`; it has no thread affinity post-registration. Cross-thread
/// `DwmUpdateThumbnailProperties` is supported by design (Aero Flip 3D
/// used the same pattern from worker threads).
pub struct ThumbnailHandle {
    /// Raw `HTHUMBNAIL` value. Set to 0 by `into_isize` to suppress Drop.
    handle: isize,
    /// Whether this registration participates in the HOST z-order
    /// accounting (true only for host-destined thumbnails).
    host_z: bool,
}

// SAFETY: HTHUMBNAIL is a process-wide DWM handle; updates have no HWND-owner
// thread or COM apartment affinity after registration.
unsafe impl Send for ThumbnailHandle {}
unsafe impl Sync for ThumbnailHandle {}

impl Drop for ThumbnailHandle {
    fn drop(&mut self) {
        if self.handle != 0 {
            unregister_impl(self.handle, self.host_z);
        }
    }
}

impl ThumbnailHandle {
    /// Transfer ownership as a raw `isize` without unregistering on drop.
    /// Only host-destined registrations may be transferred this way, because
    /// [`unregister_raw`] uses host z-order accounting. The caller must
    /// eventually unregister the returned handle or transfer it to an owner
    /// that does.
    pub fn into_isize(mut self) -> isize {
        // unregister_raw assumes host z-order accounting; only
        // host-destined handles may be transferred raw.
        debug_assert!(self.host_z, "into_isize on a non-host thumbnail handle");
        let raw = self.handle;
        self.handle = 0;
        std::mem::forget(self);
        raw
    }

    /// Raw `HTHUMBNAIL` for cross-thread `update` calls. Does NOT transfer
    /// ownership — Drop still fires when `self` is dropped.
    pub fn as_isize(&self) -> isize {
        self.handle
    }

    #[cfg(test)]
    pub(crate) fn fake() -> Self {
        Self {
            handle: 0,
            host_z: false,
        }
    }
}

/// Register a DWM thumbnail of `wid` against the singleton host window.
/// Returns an owning handle whose `Drop` unregisters it.
pub fn register(wid: WindowId) -> Result<ThumbnailHandle, Win32Error> {
    let host_hwnd = host().hwnd();
    if host_hwnd.0.is_null() {
        return Err(Win32Error::SetPositionFailed(
            "thumbnail host unavailable".into(),
        ));
    }
    register_to(host_hwnd, wid, true)
}

/// Register a DWM thumbnail of `source_wid` against an arbitrary top-level
/// window of THIS process (e.g. the overview overlay). Shares the
/// `REGISTER_BALANCE` accounting with [`register`] (the balance counts
/// every handle we own, wherever it is composited) but does NOT touch the
/// host's z-order: the destination window manages its own z, and shuffling
/// the host around it caused visible z churn (overview open/close flash).
pub fn register_for_window(
    dest_hwnd_raw: isize,
    source_wid: WindowId,
) -> Result<ThumbnailHandle, Win32Error> {
    if dest_hwnd_raw == 0 {
        return Err(Win32Error::SetPositionFailed(
            "thumbnail destination hwnd is null".into(),
        ));
    }
    register_to(HWND(dest_hwnd_raw as *mut c_void), source_wid, false)
}

fn register_to(dest: HWND, wid: WindowId, host_z: bool) -> Result<ThumbnailHandle, Win32Error> {
    let source = window_id_to_hwnd(wid)?;
    crate::window_ops::record_dwm_thumbnail_op();
    let raw = unsafe { DwmRegisterThumbnail(dest, source) }.map_err(|e| {
        Win32Error::SetPositionFailed(format!("DwmRegisterThumbnail({:?}): {}", source.0, e))
    })?;
    if raw == 0 {
        return Err(Win32Error::SetPositionFailed(
            "DwmRegisterThumbnail returned null handle".into(),
        ));
    }
    #[cfg(test)]
    crate::window_ops::record_dwm_thumbnail_event(crate::window_ops::DwmThumbnailOp::Register {
        dest: dest.0 as isize,
        source: source.0 as isize,
        handle: raw,
    });
    // Serialize the balance update with the z-order side effect so a
    // concurrent unregister can't sneak its set_topmost(false) in
    // between our increment and our set_topmost(true).
    {
        let mut z = Z_ORDER_STATE
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex);
        z.balance += 1;
        REGISTER_BALANCE.store(z.balance, Ordering::Relaxed);
        // First active HOST thumbnail: promote the host to HWND_TOPMOST so
        // the composition sits above ordinary windows. While idle the host
        // stays non-topmost so the Windows taskbar (also topmost) can
        // animate without z-order interference. Non-host registrations
        // (overview overlay) never move the host.
        if host_z {
            z.host_balance += 1;
            if z.host_balance == 1 {
                host().set_topmost(true);
            }
        }
    }
    Ok(ThumbnailHandle {
        handle: raw,
        host_z,
    })
}

/// Update the destination rect, opacity, and visibility of a registered
/// thumbnail. Safe to call from any thread (the worker thread does this
/// per animation frame). Destination-agnostic: only the `HTHUMBNAIL` is
/// needed, whatever window the registration targeted.
///
/// `dest_client_rect` is in CLIENT coordinates of the thumbnail's
/// DESTINATION window, NOT screen coordinates. For host-bound thumbnails
/// convert via [`screen_to_host_client`] first; overview thumbnails pass
/// overlay client coordinates directly.
pub fn update(
    handle: isize,
    dest_client_rect: Rect,
    opacity: u8,
    visible: bool,
) -> Result<(), Win32Error> {
    update_cropped(handle, dest_client_rect, None, opacity, visible)
}

/// [`update`], showing only the `source` part of the source window, in the
/// pixels [`source_size`] counts. `None` keeps whatever crop was set before.
pub fn update_cropped(
    handle: isize,
    dest_client_rect: Rect,
    source: Option<Rect>,
    opacity: u8,
    visible: bool,
) -> Result<(), Win32Error> {
    if handle == 0 {
        return Err(Win32Error::SetPositionFailed(
            "thumbnail::update called with null handle".into(),
        ));
    }
    let edges = |rect: Rect| RECT {
        left: rect.x,
        top: rect.y,
        right: rect.x + rect.width,
        bottom: rect.y + rect.height,
    };
    let mut flags = DWM_TNP_RECTDESTINATION | DWM_TNP_OPACITY | DWM_TNP_VISIBLE;
    if source.is_some() {
        flags |= DWM_TNP_RECTSOURCE;
    }
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: flags,
        rcDestination: edges(dest_client_rect),
        rcSource: source.map(edges).unwrap_or_default(),
        opacity,
        fVisible: BOOL::from(visible),
        fSourceClientAreaOnly: BOOL::from(false),
    };
    crate::window_ops::record_dwm_thumbnail_op();
    #[cfg(test)]
    crate::window_ops::record_dwm_thumbnail_event(crate::window_ops::DwmThumbnailOp::Update {
        handle,
        visible,
        opacity: Some(opacity),
    });
    let result = unsafe { DwmUpdateThumbnailProperties(handle, &props) };
    if let Err(e) = result {
        return Err(Win32Error::SetPositionFailed(format!(
            "DwmUpdateThumbnailProperties: {}",
            e
        )));
    }
    Ok(())
}

/// Hide a registered thumbnail without changing its destination rect, crop, or
/// opacity.
pub fn hide(handle: isize) -> Result<(), Win32Error> {
    if handle == 0 {
        return Err(Win32Error::SetPositionFailed(
            "thumbnail::hide called with null handle".into(),
        ));
    }
    let props = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_VISIBLE,
        fVisible: BOOL::from(false),
        ..Default::default()
    };
    crate::window_ops::record_dwm_thumbnail_op();
    #[cfg(test)]
    crate::window_ops::record_dwm_thumbnail_event(crate::window_ops::DwmThumbnailOp::Update {
        handle,
        visible: false,
        opacity: None,
    });
    let result = unsafe { DwmUpdateThumbnailProperties(handle, &props) };
    if let Err(e) = result {
        return Err(Win32Error::SetPositionFailed(format!(
            "DwmUpdateThumbnailProperties: {}",
            e
        )));
    }
    Ok(())
}

/// Source window's true size for a registered thumbnail, used for
/// aspect-fit destination rects. `None` on null handles or DWM failure.
pub fn source_size(handle: isize) -> Option<(i32, i32)> {
    if handle == 0 {
        return None;
    }
    let size = unsafe { DwmQueryThumbnailSourceSize(handle) }.ok()?;
    if size.cx <= 0 || size.cy <= 0 {
        return None;
    }
    Some((size.cx, size.cy))
}

/// Unregister a thumbnail by raw `HTHUMBNAIL` value. Used by the worker
/// thread when consuming `CrossfadeEntry` values (whose Drop calls this).
/// Raw transfers exist only on the HOST path, so this keeps the host
/// z-order accounting; non-host handles unregister through their Drop.
///
/// Idempotent on null/zero handles — does nothing.
pub fn unregister_raw(handle: isize) {
    unregister_impl(handle, true);
}

fn unregister_impl(handle: isize, host_z: bool) {
    if handle == 0 {
        return;
    }
    // A failed DwmUnregisterThumbnail leaks the DWM handle (the caller
    // already gave up its owning reference, so we can't retry). Decrement
    // anyway: the balance tracks handles WE account for, and pinning it
    // above zero on a transient failure would strand the host topmost for
    // the rest of the session and make the health metric lie. Clamp at
    // zero so a double-unregister or failure run can't go negative.
    crate::window_ops::record_dwm_thumbnail_op();
    #[cfg(test)]
    crate::window_ops::record_dwm_thumbnail_event(crate::window_ops::DwmThumbnailOp::Unregister {
        handle,
    });
    if let Err(e) = unsafe { DwmUnregisterThumbnail(handle) } {
        warn!(
            "DwmUnregisterThumbnail({}) failed (handle leaked): {}",
            handle, e
        );
    }
    // Serialize the balance update with the z-order side effect.
    let mut z = Z_ORDER_STATE
        .lock()
        .unwrap_or_else(crate::recover_poisoned_mutex);
    z.balance = (z.balance - 1).max(0);
    REGISTER_BALANCE.store(z.balance, Ordering::Relaxed);
    // Last accounted HOST thumbnail just went away: drop the host back to
    // non-topmost so it stops interfering with the taskbar's auto-hide
    // z-order. Guard on prev >= 1 so a clamped underflow can't skip it.
    if host_z {
        let prev = z.host_balance;
        z.host_balance = (z.host_balance - 1).max(0);
        if prev >= 1 && z.host_balance == 0 {
            host().set_topmost(false);
        }
    }
}

/// Convert a screen rect to host-client coordinates by subtracting `host_origin`.
///
/// The virtual-screen origin can be negative when monitors extend left of or
/// above the primary; preserve the sign when converting coordinates.
pub fn screen_to_host_client(screen: Rect, host_origin: (i32, i32)) -> Rect {
    Rect {
        x: screen.x - host_origin.0,
        y: screen.y - host_origin.1,
        width: screen.width,
        height: screen.height,
    }
}

/// Predicate: does this window's class belong to a family that renders poorly
/// under per-frame `SetWindowPos` during layout moves, so it should be animated
/// via a cloaked DWM thumbnail (the "ghost" path) instead?
///
/// Matches:
/// - `Chrome_WidgetWin_*` — Chromium / Electron (Chrome, Edge, Slack,
///   Discord, Beeper, Spotify, VS Code, Cursor, Notion, ...)
/// - `MozillaWindowClass` — Firefox, Zen
/// - `CASCADIA_HOSTING_WINDOW_CLASS` — Windows Terminal Preview
/// - `WindowsForms10.*` — .NET Framework WinForms
/// - `HwndWrapper*` — .NET WPF top-level windows
pub fn is_ghost_animation_class(wid: WindowId) -> bool {
    is_ghost_animation_class_str(&class_name(wid))
}

/// String variant of [`is_ghost_animation_class`] for callers that have
/// already read the class name (avoids a redundant `GetClassNameW` call).
pub fn is_ghost_animation_class_str(class: &str) -> bool {
    class.starts_with("Chrome_WidgetWin_")
        || class == "MozillaWindowClass"
        || class == "CASCADIA_HOSTING_WINDOW_CLASS"
        || class.starts_with("WindowsForms10.")
        || class.starts_with("HwndWrapper")
}

/// Read the class name of a window. Returns empty string on failure
/// (unknown class, dead HWND, or invalid window ID).
pub fn class_name(wid: WindowId) -> String {
    let Ok(hwnd) = window_id_to_hwnd(wid) else {
        return String::new();
    };
    class_name_hwnd(hwnd)
}

fn class_name_hwnd(hwnd: HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buf: [u16; 256] = [0; 256];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    if len <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..len as usize])
}

/// Lazily created, transparent thumbnail destination covering the virtual screen.
/// Lives until process exit.
///
/// A layered, click-through, non-activating tool window with transparent
/// UpdateLayeredWindow backing gives DWM a valid surface for composition.
pub struct ThumbnailHost {
    hwnd_raw: isize,
    /// Virtual-screen origin captured at host creation, updated by
    /// `resize_to_virtual_screen` on display change. Wrapped in a Mutex
    /// for cross-thread reads (animation worker reads on every frame).
    origin: std::sync::Mutex<(i32, i32)>,
    _thread: Option<std::thread::JoinHandle<()>>,
}

static HOST: OnceLock<ThumbnailHost> = OnceLock::new();

/// Get (or lazily create) the global thumbnail host.
pub fn host() -> &'static ThumbnailHost {
    HOST.get_or_init(|| match ThumbnailHost::new() {
        Ok(h) => h,
        Err(e) => {
            // Keep a null-HWND host so callers can detect failure and fall back
            // to live-window animation.
            warn!(
                "ThumbnailHost::new failed: {} — ghost animation disabled",
                e
            );
            ThumbnailHost {
                hwnd_raw: 0,
                origin: std::sync::Mutex::new(virtual_screen_origin()),
                _thread: None,
            }
        }
    })
}

impl ThumbnailHost {
    fn new() -> Result<Self, Win32Error> {
        #[cfg(test)]
        panic!("ThumbnailHost::new spawns a DWM host window; gate the call behind cfg(test)");
        #[allow(unreachable_code)]
        {
            let origin = virtual_screen_origin();
            let (vw, vh) = virtual_screen_size();
            let (tx, rx) = mpsc::channel::<Result<isize, Win32Error>>();

            let thread = std::thread::Builder::new()
                .name("leopardwm-thumbnail-host".into())
                .spawn(move || unsafe {
                    let class_name: Vec<u16> = format!("{}\0", THUMBNAIL_HOST_CLASS)
                        .encode_utf16()
                        .collect();
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(thumbnail_host_proc),
                        lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
                        ..Default::default()
                    };
                    RegisterClassW(&wc);

                    let ex_style =
                        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT;

                    match CreateWindowExW(
                        ex_style,
                        windows::core::PCWSTR(class_name.as_ptr()),
                        None,
                        WS_POPUP | WS_VISIBLE,
                        origin.0,
                        origin.1,
                        vw,
                        vh,
                        None,
                        None,
                        None,
                        None,
                    ) {
                        Ok(h) => {
                            // Initialize layered window with a 1×1 fully-transparent
                            // bitmap so DWM treats it as a valid layered surface.
                            // Without this, the host has no backing and DWM
                            // composition of the thumbnail behaves inconsistently.
                            init_layered_transparent(h);
                            // Idle z-order: non-topmost so the Windows taskbar
                            // (also topmost) can show in front during auto-hide
                            // animation. `register` promotes us to topmost when
                            // at least one thumbnail is alive.
                            crate::window_ops::record_set_window_pos(
                                "thumbnail::host_init",
                                h,
                                SWP_NOACTIVATE,
                            );
                            let _ = SetWindowPos(
                                h,
                                Some(HWND_NOTOPMOST),
                                origin.0,
                                origin.1,
                                vw,
                                vh,
                                SWP_NOACTIVATE,
                            );
                            let _ = tx.send(Ok(h.0 as isize));
                            let mut msg = MSG::default();
                            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                                let _ = DispatchMessageW(&msg);
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Err(Win32Error::HookInstallFailed(format!(
                                "ThumbnailHost: {}",
                                e
                            ))));
                        }
                    }
                })
                .map_err(|e| {
                    Win32Error::HookInstallFailed(format!("ThumbnailHost thread: {}", e))
                })?;

            let hwnd_raw = match rx.recv() {
                Ok(Ok(raw)) => raw,
                Ok(Err(e)) => return Err(e),
                Err(_) => {
                    return Err(Win32Error::HookInstallFailed(
                        "ThumbnailHost init failed".into(),
                    ))
                }
            };

            Ok(Self {
                hwnd_raw,
                origin: std::sync::Mutex::new(origin),
                _thread: Some(thread),
            })
        }
    }

    /// Host HWND, or a null HWND if construction failed.
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd_raw as *mut c_void)
    }

    /// Origin of the host's client area in screen coordinates (matches
    /// `(SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN)` at the most recent
    /// `resize_to_virtual_screen` call, or host creation if no resize
    /// has happened).
    pub fn origin(&self) -> (i32, i32) {
        *self
            .origin
            .lock()
            .unwrap_or_else(crate::recover_poisoned_mutex)
    }

    /// `true` if the host construction succeeded. Callers should check
    /// this before attempting registration.
    pub fn is_available(&self) -> bool {
        self.hwnd_raw != 0
    }

    /// Resize and reposition the host to the current virtual-screen geometry
    /// during display-change recovery. Subsequent [`Self::origin`] calls
    /// return the updated coordinate origin.
    pub fn resize_to_virtual_screen(&self) {
        if self.hwnd_raw == 0 {
            return;
        }
        let new_origin = virtual_screen_origin();
        let (vw, vh) = virtual_screen_size();
        {
            let mut g = self
                .origin
                .lock()
                .unwrap_or_else(crate::recover_poisoned_mutex);
            *g = new_origin;
        }
        let hwnd = self.hwnd();
        // Preserve current z-order: if thumbnails are live we're topmost,
        // otherwise non-topmost. Pass SWP_NOZORDER to leave it untouched.
        let flags = SWP_NOACTIVATE | SWP_NOZORDER;
        crate::window_ops::record_set_window_pos("thumbnail::host_resize", hwnd, flags);
        unsafe {
            let _ = SetWindowPos(hwnd, None, new_origin.0, new_origin.1, vw, vh, flags);
        }
    }

    /// Toggle the host's z-order between topmost (while thumbnails are
    /// active) and non-topmost (idle). Idle non-topmost lets the taskbar
    /// auto-hide animation appear correctly in front of windows; topmost
    /// during animation ensures the thumbnail composites above the live
    /// HWNDs that may be cloaked underneath.
    fn set_topmost(&self, topmost: bool) {
        if self.hwnd_raw == 0 {
            return;
        }
        let hwnd = self.hwnd();
        let z = if topmost {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
        crate::window_ops::record_set_window_pos("thumbnail::host_set_topmost", hwnd, flags);
        unsafe {
            let _ = SetWindowPos(hwnd, Some(z), 0, 0, 0, 0, flags);
        }
    }
}

extern "system" fn thumbnail_host_proc(
    hwnd: HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Set up the layered host with a 1×1 fully-transparent backing so DWM
/// composes its layered surface correctly. Without this step,
/// `WS_EX_LAYERED` windows that never call `UpdateLayeredWindow` may not
/// composite thumbnails reliably on all GPUs.
unsafe fn init_layered_transparent(hwnd: HWND) {
    let screen_dc: HDC = GetDC(None);
    let mem_dc = CreateCompatibleDC(Some(screen_dc));

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: 1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut c_void = std::ptr::null_mut();
    let bmp_result = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0);
    let bmp: HBITMAP = match bmp_result {
        Ok(h) => h,
        Err(_) => {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return;
        }
    };
    if !bits.is_null() {
        std::ptr::write_bytes(bits as *mut u8, 0, 4);
    }
    let old = SelectObject(mem_dc, bmp.into());

    let src_pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
    let size = windows::Win32::Foundation::SIZE { cx: 1, cy: 1 };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    crate::window_ops::record_update_layered_window("thumbnail::init_layered_backing", hwnd);
    let _ = UpdateLayeredWindow(
        hwnd,
        None,
        None,
        Some(&size),
        Some(mem_dc),
        Some(&src_pt),
        windows::Win32::Foundation::COLORREF(0),
        Some(&blend),
        ULW_ALPHA,
    );

    SelectObject(mem_dc, old);
    let _ = DeleteObject(bmp.into());
    let _ = DeleteDC(mem_dc);
    ReleaseDC(None, screen_dc);
}

pub(crate) fn virtual_screen_origin() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}

fn virtual_screen_size() -> (i32, i32) {
    unsafe {
        (
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    }
}

#[allow(dead_code)]
const _UNUSED_IMPORTS: (SET_WINDOW_POS_FLAGS, i32) = (SWP_NOZORDER, CW_USEDEFAULT);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layered_backing_attempts_are_recorded_for_own_window() {
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_LAYERED,
                windows::core::w!("STATIC"),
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
            .expect("create layered fixture")
        };
        let _ops = crate::window_ops::isolate_current_thread();
        unsafe {
            init_layered_transparent(hwnd);
            init_layered_transparent(hwnd);
            init_layered_transparent(HWND::default());
        }
        let snapshot = crate::window_ops::snapshot();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        }
        assert_eq!(snapshot.foreign, Default::default());
        assert_eq!(snapshot.invalid_hwnd_calls, 1);
        assert_eq!(
            snapshot.self_ops,
            crate::window_ops::WindowOpCounters {
                raw_api_calls: 2,
                ..Default::default()
            }
        );
        assert_eq!(snapshot.sites.len(), 1);
        let site = &snapshot.sites[0];
        assert_eq!(site.site, "thumbnail::init_layered_backing");
        assert_eq!(site.api, "UpdateLayeredWindow");
        assert!(!site.foreign);
        assert_eq!(site.counters, snapshot.self_ops);
    }

    #[test]
    fn test_screen_to_host_client_zero_origin() {
        let screen = Rect {
            x: 100,
            y: 200,
            width: 800,
            height: 600,
        };
        let client = screen_to_host_client(screen, (0, 0));
        assert_eq!(client.x, 100);
        assert_eq!(client.y, 200);
        assert_eq!(client.width, 800);
        assert_eq!(client.height, 600);
    }

    #[test]
    fn test_screen_to_host_client_negative_origin() {
        // Secondary monitor LEFT of primary: SM_XVIRTUALSCREEN is negative.
        // A window at screen x=-1000 should map to client x=0 when the host
        // origin is also -1000.
        let screen = Rect {
            x: -1000,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let client = screen_to_host_client(screen, (-1000, 0));
        assert_eq!(client.x, 0);
        assert_eq!(client.y, 0);
        assert_eq!(client.width, 1920);
        assert_eq!(client.height, 1080);

        // A window on the primary (at screen x=0) with the host at x=-1000
        // should map to client x=1000.
        let primary = Rect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let client2 = screen_to_host_client(primary, (-1000, 0));
        assert_eq!(client2.x, 1000);
        assert_eq!(client2.y, 0);
    }

    #[test]
    fn test_is_ghost_animation_class_str() {
        assert!(is_ghost_animation_class_str("Chrome_WidgetWin_1"));
        assert!(is_ghost_animation_class_str("Chrome_WidgetWin_2"));
        assert!(is_ghost_animation_class_str("Chrome_WidgetWin_100"));
        assert!(is_ghost_animation_class_str("MozillaWindowClass"));
        assert!(is_ghost_animation_class_str(
            "CASCADIA_HOSTING_WINDOW_CLASS"
        ));
        // .NET Framework: WinForms and WPF top-level windows.
        assert!(is_ghost_animation_class_str(
            "WindowsForms10.Window.8.app.0.1a2b3c"
        ));
        assert!(is_ghost_animation_class_str(
            "HwndWrapper[MyApp.exe;;abc-123]"
        ));

        assert!(!is_ghost_animation_class_str("Notepad"));
        assert!(!is_ghost_animation_class_str(""));
        assert!(!is_ghost_animation_class_str("Chrome_RenderWidgetHostHWND")); // internal widget; skipped earlier
        assert!(!is_ghost_animation_class_str("Chrome_Widget")); // prefix-only match avoided
        assert!(!is_ghost_animation_class_str("CASCADIA")); // partial match avoided
        assert!(!is_ghost_animation_class_str("WindowsForms")); // needs the version + dot
    }
}
