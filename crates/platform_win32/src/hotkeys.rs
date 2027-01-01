//! System-event window: forwards display-configuration, work-area, power, and
//! session-end notifications to the daemon. Hotkey matching lives in
//! `keyboard_hook.rs`.
//!
//! This module also owns the shared hotkey vocabulary (`Modifiers`, `Hotkey`,
//! `HotkeyEvent`, `parse_hotkey_string`) used by the keyboard hook and daemon.

use crate::{recover_poisoned_mutex, Win32Error, WindowEvent};
use leopardwm_ipc::log_text;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostThreadMessageW, RegisterClassW, UnregisterClassW, MSG, WM_USER, WM_WTSSESSION_CHANGE,
    WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP, WTS_CONSOLE_CONNECT,
    WTS_REMOTE_CONNECT, WTS_SESSION_LOCK, WTS_SESSION_UNLOCK,
};

/// Window message asking whether an interactive session may end.
const WM_QUERYENDSESSION: u32 = 0x0011;

/// Window message confirming or cancelling an interactive session end.
const WM_ENDSESSION: u32 = 0x0016;

/// Window message for display configuration changes.
const WM_DISPLAYCHANGE: u32 = 0x007E;

/// Window message for system-wide setting changes (work area, theme, etc.).
const WM_SETTINGCHANGE: u32 = 0x001A;

/// `SystemParametersInfo` action signalling the desktop work area changed
/// (wparam of `WM_SETTINGCHANGE`). Fired when the taskbar toggles between
/// auto-hide and always-on, which resizes `rcWork` without a display change.
const SPI_SETWORKAREA: usize = 0x002F;

/// Window message for power state changes.
const WM_POWERBROADCAST: u32 = 0x0218;

/// Power setting change notification (wparam for WM_POWERBROADCAST).
const PBT_POWERSETTINGCHANGE: usize = 0x8013;
const PBT_APMSUSPEND: usize = 0x4;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
const PBT_APMRESUMESUSPEND: usize = 0x7;

const GUID_ACDC_POWER_SOURCE: windows::core::GUID =
    windows::core::GUID::from_u128(0x5d3e9a59_e9d5_4b00_a6bd_ff34ff516548);
const GUID_POWER_SAVING_STATUS: windows::core::GUID =
    windows::core::GUID::from_u128(0xe00958c0_c213_4ace_ac77_fecced2eeea5);
/// Session display power state (`0 = off`, `1 = on`, `2 = dimmed`).
///
/// Tracks the display associated with the current user session (both local
/// console and RDP sessions), unlike `GUID_CONSOLE_DISPLAY_STATE` which only
/// tracks the physical console.
const GUID_SESSION_DISPLAY_STATUS: windows::core::GUID =
    windows::core::GUID::from_u128(0x2b84c20e_ad23_4ddf_93db_05ffbd7efca5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SuspendResumeEvent {
    Suspend,
    Resume,
    /// Interactive wake (`PBT_APMRESUMESUSPEND`) triggered by user activity.
    ResumeInteractive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayPowerEvent {
    Off,
    On,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionLockEvent {
    Locked,
    Unlocked,
    ConsoleConnect,
    RemoteConnect,
}

thread_local! {
    static SUSPEND_RESUME_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

static SUSPEND_RESUME_SENDER: std::sync::Mutex<Option<mpsc::Sender<SuspendResumeEvent>>> =
    std::sync::Mutex::new(None);

static DISPLAY_POWER_SENDER: std::sync::Mutex<Option<mpsc::Sender<DisplayPowerEvent>>> =
    std::sync::Mutex::new(None);

static SESSION_LOCK_SENDER: std::sync::Mutex<Option<mpsc::Sender<SessionLockEvent>>> =
    std::sync::Mutex::new(None);

/// Unique identifier for a registered hotkey.
pub type HotkeyId = i32;

/// Side constraints for standard modifier keys on a hotkey binding pattern.
///
/// For Ctrl, Shift, and Win: neither bit set means either side matches; setting
/// left or right restricts to that side alone; setting both requires both sides.
/// For Alt: `Alt` and `LAlt` both normalize to `alt = true` with neither Alt
/// side bit set (left Alt only, preserving existing stable IDs); `ralt` alone
/// means right Alt only; both `lalt` and `ralt` requires both Alt keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ModifierSides {
    pub lctrl: bool,
    pub rctrl: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub lshift: bool,
    pub rshift: bool,
    pub lwin: bool,
    pub rwin: bool,
}

impl ModifierSides {
    /// Pack the 8 side flags into a byte for stable IDs and deterministic ordering.
    pub fn bits(self) -> u8 {
        (self.lctrl as u8)
            | (self.rctrl as u8) << 1
            | (self.lalt as u8) << 2
            | (self.ralt as u8) << 3
            | (self.lshift as u8) << 4
            | (self.rshift as u8) << 5
            | (self.lwin as u8) << 6
            | (self.rwin as u8) << 7
    }

    pub fn is_empty(self) -> bool {
        self.bits() == 0
    }

    fn from_bits(bits: u8) -> Self {
        let has = |bit: u8| bits & (1 << bit) != 0;
        Self {
            lctrl: has(0),
            rctrl: has(1),
            lalt: has(2),
            ralt: has(3),
            lshift: has(4),
            rshift: has(5),
            lwin: has(6),
            rwin: has(7),
        }
    }
}

/// Physical modifier keys currently held down, sampled independently per side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct HeldModifiers {
    pub lctrl: bool,
    pub rctrl: bool,
    pub lalt: bool,
    pub ralt: bool,
    pub lshift: bool,
    pub rshift: bool,
    pub lwin: bool,
    pub rwin: bool,
    /// F13–F24 held as modifiers. Bit `i` (0..=11) is F13+`i` (vk 0x7C..=0x87).
    pub fn_mods: u16,
}

impl HeldModifiers {
    /// Return a copy with left Ctrl cleared, used for the AltGr retry pass.
    pub fn without_lctrl(self) -> Self {
        Self {
            lctrl: false,
            ..self
        }
    }

    /// Collapse held keys into the generic recorder representation.
    /// Alt records left Alt only; side-specific constraints are never emitted.
    pub fn to_generic_modifiers(self) -> Modifiers {
        Modifiers {
            ctrl: self.lctrl || self.rctrl,
            alt: self.lalt,
            shift: self.lshift || self.rshift,
            win: self.lwin || self.rwin,
            fn_mods: self.fn_mods,
            sides: ModifierSides::default(),
        }
    }
}

/// Keyboard modifiers for hotkeys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    /// F13–F24 held as modifiers. Bit `i` (0..=11) is F13+`i` (vk 0x7C..=0x87).
    pub fn_mods: u16,
    /// Side-specific constraints (`LCtrl`, `RCtrl`, `RAlt`, `LShift`, `RShift`,
    /// `LWin`, `RWin`, or `LAlt+RAlt`). Empty for generic bindings and `Alt`/`LAlt`.
    pub sides: ModifierSides,
}

fn group_matches(present: bool, req_left: bool, req_right: bool, left: bool, right: bool) -> bool {
    if !present {
        return !left && !right;
    }
    match (req_left, req_right) {
        (false, false) => left || right,
        (true, false) => left && !right,
        (false, true) => right && !left,
        (true, true) => left && right,
    }
}

fn group_overlaps(a_left: bool, a_right: bool, b_left: bool, b_right: bool) -> bool {
    (!a_left && !a_right) || (!b_left && !b_right) || (a_left == b_left && a_right == b_right)
}

/// Map a virtual key in the F13–F24 range (0x7C..=0x87) to its [`Modifiers::fn_mods`]
/// bit, or `None` for any other key. F1–F12 are deliberately excluded: they are
/// common application shortcuts and unsafe to repurpose as modifiers.
pub fn fn_mod_bit(vk: u32) -> Option<u16> {
    (0x7C..=0x87).contains(&vk).then(|| 1u16 << (vk - 0x7C))
}

impl Modifiers {
    /// Create modifiers with Win + Shift.
    pub fn win_shift() -> Self {
        Self {
            win: true,
            shift: true,
            ..Default::default()
        }
    }

    /// Pack Ctrl/Alt/Shift/Win into bits 0–3, F13–F24 into bits 4–15, and
    /// side constraints into bits 16–23 to derive hotkey IDs independent of
    /// config iteration order.
    pub fn bits(&self) -> i32 {
        (self.ctrl as i32)
            | (self.alt as i32) << 1
            | (self.shift as i32) << 2
            | (self.win as i32) << 3
            | (self.fn_mods as i32) << 4
            | (self.sides.bits() as i32) << 16
    }

    /// Inverse of [`Modifiers::bits`].
    pub fn from_bits(bits: i32) -> Self {
        Self {
            ctrl: bits & 1 != 0,
            alt: bits & 2 != 0,
            shift: bits & 4 != 0,
            win: bits & 8 != 0,
            fn_mods: (bits >> 4) as u16 & 0x0FFF,
            sides: ModifierSides::from_bits((bits >> 16) as u8),
        }
    }

    /// True if this binding pattern uses any side-specific constraint beyond
    /// generic Ctrl/Shift/Win and left-only Alt/LAlt.
    pub fn has_side_specific(&self) -> bool {
        !self.sides.is_empty()
    }

    /// True if this binding requires right Alt (`RAlt` or `Alt+RAlt`/`LAlt+RAlt`).
    pub fn requires_ralt(&self) -> bool {
        self.alt && self.sides.ralt
    }

    /// Number of side-constrained modifier groups (higher wins when overlapping
    /// bindings match the same held keys).
    pub fn specificity(&self) -> u8 {
        u8::from(self.ctrl && (self.sides.lctrl || self.sides.rctrl))
            + u8::from(self.alt && (self.sides.lalt || self.sides.ralt))
            + u8::from(self.shift && (self.sides.lshift || self.sides.rshift))
            + u8::from(self.win && (self.sides.lwin || self.sides.rwin))
    }

    /// True if `held` satisfies this binding's exact modifier and side pattern.
    /// Generic Ctrl/Shift/Win match either or both sides; Alt/LAlt matches left
    /// Alt only.
    pub fn matches(&self, held: HeldModifiers) -> bool {
        if self.fn_mods != held.fn_mods {
            return false;
        }
        let alt_matches = if !self.alt {
            !held.lalt && !held.ralt
        } else if self.sides.lalt && self.sides.ralt {
            held.lalt && held.ralt
        } else if self.sides.ralt {
            held.ralt && !held.lalt
        } else {
            held.lalt && !held.ralt
        };
        alt_matches
            && group_matches(
                self.ctrl,
                self.sides.lctrl,
                self.sides.rctrl,
                held.lctrl,
                held.rctrl,
            )
            && group_matches(
                self.shift,
                self.sides.lshift,
                self.sides.rshift,
                held.lshift,
                held.rshift,
            )
            && group_matches(
                self.win,
                self.sides.lwin,
                self.sides.rwin,
                held.lwin,
                held.rwin,
            )
    }

    /// True if some physical held-modifier state satisfies both binding patterns.
    pub fn overlaps(&self, other: &Modifiers) -> bool {
        if self.fn_mods != other.fn_mods
            || self.ctrl != other.ctrl
            || self.alt != other.alt
            || self.shift != other.shift
            || self.win != other.win
        {
            return false;
        }
        let alt_overlaps = if !self.alt {
            true
        } else {
            (self.sides.lalt, self.sides.ralt) == (other.sides.lalt, other.sides.ralt)
        };
        alt_overlaps
            && (!self.ctrl
                || group_overlaps(
                    self.sides.lctrl,
                    self.sides.rctrl,
                    other.sides.lctrl,
                    other.sides.rctrl,
                ))
            && (!self.shift
                || group_overlaps(
                    self.sides.lshift,
                    self.sides.rshift,
                    other.sides.lshift,
                    other.sides.rshift,
                ))
            && (!self.win
                || group_overlaps(
                    self.sides.lwin,
                    self.sides.rwin,
                    other.sides.lwin,
                    other.sides.rwin,
                ))
    }
}

/// A hotkey definition with modifiers and virtual key code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    /// The unique ID for this hotkey.
    pub id: HotkeyId,
    /// Standard and F13–F24 modifier keys.
    pub modifiers: Modifiers,
    /// Virtual key code (e.g., 'H' = 0x48).
    pub vk: u32,
}

impl Hotkey {
    /// Create a new hotkey definition.
    pub fn new(id: HotkeyId, modifiers: Modifiers, vk: u32) -> Self {
        Self { id, modifiers, vk }
    }

    /// Stable ID intrinsic to the `(modifiers, vk)` combo, independent of
    /// config iteration order. Packs modifier bits above the low 8 bits of `vk`.
    /// These IDs are internal map keys, not Win32 atoms or serialized values,
    /// so F13–F24 modifiers may exceed the RegisterHotKey ID range.
    /// A queued event must retain the same key identity across config reloads.
    pub fn stable_id(modifiers: Modifiers, vk: u32) -> HotkeyId {
        (modifiers.bits() << 8) | (vk as i32 & 0xFF)
    }
}

/// Event emitted when a hotkey is matched by the keyboard hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyEvent {
    /// The ID of the hotkey that was pressed.
    pub id: HotkeyId,
}

/// Display-change forwarding sender, owned by the daemon for the session.
/// System-event windows are recreated on config reload; clearing the sender
/// on window drop would disconnect display and power notifications.
static DISPLAY_CHANGE_SENDER: std::sync::Mutex<Option<mpsc::Sender<WindowEvent>>> =
    std::sync::Mutex::new(None);

/// Global sender for power state change events. Same lifetime as
/// [`DISPLAY_CHANGE_SENDER`]: set once at startup, survives window recreation.
static POWER_STATE_SENDER: std::sync::Mutex<Option<mpsc::Sender<bool>>> =
    std::sync::Mutex::new(None);

/// Process-lifetime callback for committed interactive session end. Like the
/// forwarding senders, it survives system-event window recreation.
static SESSION_END_HANDLER: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync + 'static>>> =
    std::sync::Mutex::new(None);

/// Ensures duplicate committed WM_ENDSESSION messages run recovery only once.
static SESSION_END_LATCHED: AtomicBool = AtomicBool::new(false);

/// Custom message to signal the system-event thread to stop.
const WM_QUIT_SYSEVENT_THREAD: u32 = WM_USER + 1;

fn request_sysevent_thread_shutdown(hwnd: HWND, thread_id: u32) -> bool {
    crate::window_ops::record_post_message("hotkeys::sysevent_shutdown", hwnd);
    let mut shutdown_signal_sent = unsafe {
        PostMessageW(
            Some(hwnd),
            WM_QUIT_SYSEVENT_THREAD,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        )
        .is_ok()
    };

    if !shutdown_signal_sent {
        tracing::warn!(
            "PostMessageW quit signal failed for system-event window {:?}; attempting thread message fallback",
            hwnd
        );
        shutdown_signal_sent = unsafe {
            PostThreadMessageW(
                thread_id,
                WM_QUIT_SYSEVENT_THREAD,
                windows::Win32::Foundation::WPARAM(0),
                windows::Win32::Foundation::LPARAM(0),
            )
            .is_ok()
        };
        if !shutdown_signal_sent {
            tracing::warn!(
                "PostThreadMessageW quit signal failed for system-event thread {}; proceeding without blocking join",
                thread_id
            );
        }
    }

    shutdown_signal_sent
}

/// Handle for the system-event message window and thread.
///
/// Dropping this handle stops the message loop and tears the window down.
pub struct SystemEventHandle {
    hwnd: HWND,
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for SystemEventHandle {
    fn drop(&mut self) {
        let shutdown_signal_sent = request_sysevent_thread_shutdown(self.hwnd, self.thread_id);

        // Join if finished; otherwise detach to avoid hanging shutdown.
        if let Some(thread) = self.thread.take() {
            if shutdown_signal_sent {
                const HOTKEY_THREAD_WAIT_POLLS: usize = 30;
                const HOTKEY_THREAD_WAIT_MS: u64 = 10;
                for _ in 0..HOTKEY_THREAD_WAIT_POLLS {
                    if thread.is_finished() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(HOTKEY_THREAD_WAIT_MS));
                }
            }

            if thread.is_finished() {
                let _ = thread.join();
            } else {
                tracing::warn!(
                    "System-event thread did not exit promptly after shutdown signal; detaching to avoid hang"
                );
            }
        }

        // The display/power forwarding senders are intentionally left intact:
        // they belong to the daemon for the whole session, and this window is
        // recreated on every config reload. Clearing them here would stop
        // display-change and power events from reconciling after one reload.
    }
}

/// Register a sender for display change events.
///
/// The system-event window forwards WM_DISPLAYCHANGE messages through this
/// sender. Call this before `register_system_events`.
pub fn set_display_change_sender(sender: mpsc::Sender<WindowEvent>) -> Result<(), Win32Error> {
    let mut guard = DISPLAY_CHANGE_SENDER.lock().map_err(|_| {
        Win32Error::HookInstallFailed("Display change sender mutex poisoned".to_string())
    })?;
    *guard = Some(sender);
    Ok(())
}

/// Register a sender for power state change events.
///
/// The system-event window forwards `WM_POWERBROADCAST` notifications through
/// this sender. Call this before `register_system_events`.
pub fn set_power_state_sender(sender: mpsc::Sender<bool>) -> Result<(), Win32Error> {
    let mut guard = POWER_STATE_SENDER.lock().map_err(|_| {
        Win32Error::HookInstallFailed("Power state sender mutex poisoned".to_string())
    })?;
    *guard = Some(sender);
    Ok(())
}

pub fn set_suspend_resume_sender(
    sender: mpsc::Sender<SuspendResumeEvent>,
) -> Result<(), Win32Error> {
    let mut guard = SUSPEND_RESUME_SENDER.lock().map_err(|_| {
        Win32Error::HookInstallFailed("Suspend/resume sender mutex poisoned".to_string())
    })?;
    *guard = Some(sender);
    Ok(())
}

/// Register a sender for console display power-state notifications
/// (`GUID_CONSOLE_DISPLAY_STATE`).
///
/// The system-event window forwards display off/on transitions through this
/// sender. Call this before `register_system_events`.
pub fn set_display_power_sender(sender: mpsc::Sender<DisplayPowerEvent>) -> Result<(), Win32Error> {
    let mut guard = DISPLAY_POWER_SENDER.lock().map_err(|_| {
        Win32Error::HookInstallFailed("Display power sender mutex poisoned".to_string())
    })?;
    *guard = Some(sender);
    Ok(())
}

/// Register a sender for interactive session lock/unlock events.
///
/// The system-event window forwards `WM_WTSSESSION_CHANGE` lock/unlock
/// notifications through this sender. Call this before `register_system_events`.
pub fn set_session_lock_sender(sender: mpsc::Sender<SessionLockEvent>) -> Result<(), Win32Error> {
    let mut guard = SESSION_LOCK_SENDER.lock().map_err(|_| {
        Win32Error::HookInstallFailed("Session lock sender mutex poisoned".to_string())
    })?;
    *guard = Some(sender);
    Ok(())
}

/// Close daemon-owned forwarding channels only at final shutdown, not window recreation.
pub fn clear_system_event_senders() {
    DISPLAY_CHANGE_SENDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    SUSPEND_RESUME_SENDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    DISPLAY_POWER_SENDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    SESSION_LOCK_SENDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    POWER_STATE_SENDER
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
}

/// Register the synchronous recovery callback for committed session end.
///
/// Call this before `register_system_events`. The callback survives system-event
/// window recreation and is invoked at most once after registration.
pub fn set_session_end_handler(
    handler: Arc<dyn Fn() + Send + Sync + 'static>,
) -> Result<(), Win32Error> {
    let mut guard = SESSION_END_HANDLER.lock().map_err(|_| {
        Win32Error::HookInstallFailed("Session end handler mutex poisoned".to_string())
    })?;
    SESSION_END_LATCHED.store(false, Ordering::SeqCst);
    *guard = Some(handler);
    Ok(())
}

#[cfg(test)]
use power_setting_test_api::{register_power_setting, unregister_power_setting};
#[cfg(not(test))]
use windows::Win32::System::Power::{
    RegisterPowerSettingNotification as register_power_setting,
    UnregisterPowerSettingNotification as unregister_power_setting,
};

struct PowerSettingRegistrations {
    handles: [Option<windows::Win32::System::Power::HPOWERNOTIFY>; 3],
}

impl PowerSettingRegistrations {
    unsafe fn register(hwnd: HWND) -> Self {
        use windows::Win32::UI::WindowsAndMessaging::REGISTER_NOTIFICATION_FLAGS;

        let recipient = windows::Win32::Foundation::HANDLE(hwnd.0);
        let register = |guid: &windows::core::GUID, name: &str| match register_power_setting(
            recipient,
            guid,
            REGISTER_NOTIFICATION_FLAGS(0),
        ) {
            Ok(handle) => Some(handle),
            Err(error) => {
                tracing::warn!("Failed to register {} notification: {}", name, error);
                None
            }
        };
        Self {
            handles: [
                register(&GUID_ACDC_POWER_SOURCE, "GUID_ACDC_POWER_SOURCE"),
                register(&GUID_POWER_SAVING_STATUS, "GUID_POWER_SAVING_STATUS"),
                register(&GUID_SESSION_DISPLAY_STATUS, "GUID_SESSION_DISPLAY_STATUS"),
            ],
        }
    }
}

impl Drop for PowerSettingRegistrations {
    fn drop(&mut self) {
        for handle in self.handles.iter_mut().filter_map(Option::take) {
            let _ = unsafe { unregister_power_setting(handle) };
        }
    }
}

#[cfg(test)]
mod power_setting_test_api {
    use std::cell::RefCell;
    use windows::core::{Error, GUID, HRESULT};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Power::{
        RegisterPowerSettingNotification, UnregisterPowerSettingNotification, HPOWERNOTIFY,
    };
    use windows::Win32::UI::WindowsAndMessaging::REGISTER_NOTIFICATION_FLAGS;

    const SOURCE: GUID = super::GUID_ACDC_POWER_SOURCE;
    const SAVER: GUID = super::GUID_POWER_SAVING_STATUS;
    const DISPLAY_STATE: GUID = super::GUID_SESSION_DISPLAY_STATUS;

    struct Fixture {
        success: [bool; 3],
        handles: [isize; 3],
        requested: Vec<GUID>,
        unregistered: Vec<isize>,
    }

    thread_local! {
        static FIXTURE: RefCell<Option<Fixture>> = const { RefCell::new(None) };
    }

    pub(super) unsafe fn register_power_setting(
        recipient: HANDLE,
        guid: *const GUID,
        flags: REGISTER_NOTIFICATION_FLAGS,
    ) -> windows::core::Result<HPOWERNOTIFY> {
        FIXTURE.with_borrow_mut(|fixture| {
            let Some(fixture) = fixture.as_mut() else {
                return RegisterPowerSettingNotification(recipient, guid, flags);
            };
            let guid = *guid;
            fixture.requested.push(guid);
            let index = if guid == SOURCE {
                0
            } else if guid == SAVER {
                1
            } else {
                assert_eq!(guid, DISPLAY_STATE);
                2
            };
            if fixture.success[index] {
                Ok(HPOWERNOTIFY(fixture.handles[index]))
            } else {
                Err(Error::from_hresult(HRESULT(0x80004005u32 as i32)))
            }
        })
    }

    pub(super) unsafe fn unregister_power_setting(
        handle: HPOWERNOTIFY,
    ) -> windows::core::Result<()> {
        FIXTURE.with_borrow_mut(|fixture| {
            if let Some(fixture) = fixture.as_mut() {
                fixture.unregistered.push(handle.0);
                Ok(())
            } else {
                UnregisterPowerSettingNotification(handle)
            }
        })
    }

    #[test]
    fn power_notification_registrations_release_each_success_once() {
        for (cycle, success) in [
            [true, false, false],
            [false, true, false],
            [false, false, true],
            [true, true, true],
            [false, false, false],
            [true, true, false],
            [true, false, true],
            [false, true, true],
        ]
        .into_iter()
        .enumerate()
        {
            let handles = [
                cycle as isize * 3 + 1,
                cycle as isize * 3 + 2,
                cycle as isize * 3 + 3,
            ];
            FIXTURE.with_borrow_mut(|fixture| {
                *fixture = Some(Fixture {
                    success,
                    handles,
                    requested: Vec::new(),
                    unregistered: Vec::new(),
                });
            });

            let registrations =
                unsafe { super::PowerSettingRegistrations::register(super::HWND::default()) };
            FIXTURE.with_borrow(|fixture| {
                assert!(fixture.as_ref().unwrap().unregistered.is_empty());
            });
            drop(registrations);

            let fixture = FIXTURE.with_borrow_mut(|fixture| fixture.take().unwrap());
            assert_eq!(fixture.requested.len(), 3, "cycle {cycle}");
            assert!(fixture.requested.contains(&SOURCE), "cycle {cycle}");
            assert!(fixture.requested.contains(&SAVER), "cycle {cycle}");
            assert!(fixture.requested.contains(&DISPLAY_STATE), "cycle {cycle}");
            let expected: Vec<_> = handles
                .into_iter()
                .zip(success)
                .filter_map(|(handle, succeeded)| succeeded.then_some(handle))
                .collect();
            let mut actual = fixture.unregistered;
            actual.sort_unstable();
            assert_eq!(actual, expected, "cycle {cycle}: {success:?}");
        }
    }
}

/// Create the hidden system-event window and start its message loop.
///
/// The window receives display, work-area, power, and interactive session-end
/// messages. It forwards notifications through the registered senders/callback;
/// hotkeys are matched separately by the keyboard hook (`keyboard_hook.rs`).
///
/// # Returns
/// * Handle to keep the window alive (drop to tear it down)
pub fn register_system_events() -> Result<SystemEventHandle, Win32Error> {
    // Create the message window on a separate thread.
    // We send isize (raw pointer value) instead of HWND because HWND is !Send
    let (init_tx, init_rx) = std::sync::mpsc::channel::<Result<(isize, u32), Win32Error>>();

    let thread = std::thread::spawn(move || {
        unsafe {
            let thread_id = GetCurrentThreadId();

            let class_name: Vec<u16> = "LeopardWMSysEventClass\0".encode_utf16().collect();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(sysevent_window_proc),
                lpszClassName: windows::core::PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&wc);

            // Create a hidden top-level window. Broadcast messages such as
            // WM_DISPLAYCHANGE and WM_QUERYENDSESSION skip message-only windows.
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                windows::core::PCWSTR(class_name.as_ptr()),
                None,
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                None,
                None,
            );

            if hwnd.is_err() {
                let _ = init_tx.send(Err(Win32Error::HotkeyRegistrationFailed(
                    "Failed to create message window".to_string(),
                )));
                return;
            }

            let hwnd = hwnd.unwrap();
            let session_registered =
                match windows::Win32::System::RemoteDesktop::WTSRegisterSessionNotification(
                    hwnd,
                    windows::Win32::System::RemoteDesktop::NOTIFY_FOR_THIS_SESSION,
                ) {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!("Failed to register session notifications: {}", error);
                        false
                    }
                };
            let suspend_resume_registration = {
                use windows::Win32::System::Power::RegisterSuspendResumeNotification;
                use windows::Win32::UI::WindowsAndMessaging::DEVICE_NOTIFY_WINDOW_HANDLE;
                match RegisterSuspendResumeNotification(
                    windows::Win32::Foundation::HANDLE(hwnd.0),
                    DEVICE_NOTIFY_WINDOW_HANDLE,
                ) {
                    Ok(registration) => {
                        SUSPEND_RESUME_REGISTERED.set(true);
                        Some(registration)
                    }
                    Err(error) => {
                        tracing::warn!("Failed to register suspend/resume notifications: {}. Recreated-window slots are inactive.", error);
                        None
                    }
                }
            };

            let power_registrations = PowerSettingRegistrations::register(hwnd);

            // Send initialization result (hwnd as isize for Send safety)
            let hwnd_raw = hwnd.0 as isize;
            let _ = init_tx.send(Ok((hwnd_raw, thread_id)));

            let mut msg = MSG::default();
            loop {
                let get_message_result = GetMessageW(&mut msg, None, 0, 0).0;
                if get_message_result <= 0 {
                    break;
                }
                if msg.message == WM_QUIT_SYSEVENT_THREAD {
                    break;
                }
                let _ = DispatchMessageW(&msg);
            }

            SUSPEND_RESUME_REGISTERED.set(false);
            if session_registered {
                let _ =
                    windows::Win32::System::RemoteDesktop::WTSUnRegisterSessionNotification(hwnd);
            }
            if let Some(registration) = suspend_resume_registration {
                let _ = windows::Win32::System::Power::UnregisterSuspendResumeNotification(
                    registration,
                );
            }
            drop(power_registrations);
            let _ = DestroyWindow(hwnd);
            let _ = UnregisterClassW(windows::core::PCWSTR(class_name.as_ptr()), None);
        }
    });

    let init_result = init_rx.recv().map_err(|_| {
        Win32Error::HotkeyRegistrationFailed("Thread initialization failed".to_string())
    })?;
    let (hwnd_raw, thread_id) = match init_result {
        Ok(v) => v,
        Err(e) => {
            if thread.is_finished() {
                let _ = thread.join();
            }
            return Err(e);
        }
    };

    let hwnd = HWND(hwnd_raw as *mut c_void);

    Ok(SystemEventHandle {
        hwnd,
        thread_id,
        thread: Some(thread),
    })
}

/// Window procedure for the system-event window.
///
/// Wrapped with catch_unwind to prevent panics from crashing the application.
unsafe extern "system" fn sysevent_window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sysevent_window_proc_inner(hwnd, msg, wparam, lparam)
    }));

    match result {
        Ok(lresult) => lresult,
        Err(e) => {
            tracing::error!(
                "Panic in sysevent_window_proc: {}",
                log_text::text(log_text::panic_payload(&*e))
            );
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }
}

/// Keys and buttons released while the session was locked or asleep are never
/// seen, so drop the state that waits for them.
fn forget_missed_releases() {
    crate::keyboard_hook::reset_focus_lock_state();
    crate::user_press::cancel_active_modifier_drag();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerSettingAction {
    DisplayPower(DisplayPowerEvent),
    Ignore,
    BatteryOrSaver,
}

/// Classify a `PBT_POWERSETTINGCHANGE` `lparam` pointing to a
/// `POWERBROADCAST_SETTING` struct.
fn parse_power_setting(lparam: windows::Win32::Foundation::LPARAM) -> PowerSettingAction {
    if lparam.0 == 0 {
        return PowerSettingAction::Ignore;
    }
    let setting =
        unsafe { &*(lparam.0 as *const windows::Win32::System::Power::POWERBROADCAST_SETTING) };
    if setting.PowerSetting != GUID_SESSION_DISPLAY_STATUS {
        return PowerSettingAction::BatteryOrSaver;
    }
    if (setting.DataLength as usize) < std::mem::size_of::<u32>() {
        return PowerSettingAction::Ignore;
    }
    let state = unsafe { std::ptr::read_unaligned(setting.Data.as_ptr().cast::<u32>()) };
    match state {
        0 => PowerSettingAction::DisplayPower(DisplayPowerEvent::Off),
        1 | 2 => PowerSettingAction::DisplayPower(DisplayPowerEvent::On),
        _ => PowerSettingAction::Ignore,
    }
}

pub(crate) fn sysevent_window_proc_inner(
    hwnd: HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    match msg {
        WM_QUERYENDSESSION => windows::Win32::Foundation::LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0
                && SESSION_END_LATCHED
                    .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                    .is_ok()
            {
                let handler = SESSION_END_HANDLER
                    .lock()
                    .unwrap_or_else(recover_poisoned_mutex)
                    .clone();
                if let Some(handler) = handler {
                    handler();
                }
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            tracing::info!("Display configuration changed (WM_DISPLAYCHANGE)");

            let sender_guard = DISPLAY_CHANGE_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            if let Some(sender) = sender_guard.as_ref() {
                let _ = sender.send(WindowEvent::DisplayChange);
            }

            windows::Win32::Foundation::LRESULT(0)
        }
        WM_SETTINGCHANGE if wparam.0 == SPI_SETWORKAREA => {
            // The work area changed without a topology change (e.g. the
            // taskbar toggled between auto-hide and always-on). Route it
            // through a shorter-debounced reconcile than a display change so
            // tiled windows re-fit promptly (the OS shoves them flush against
            // the new taskbar immediately; a slow reconcile makes that a
            // visible two-step).
            let sender_guard = DISPLAY_CHANGE_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            if let Some(sender) = sender_guard.as_ref() {
                let _ = sender.send(WindowEvent::WorkAreaChanged);
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_WTSSESSION_CHANGE if wparam.0 == WTS_SESSION_LOCK as usize => {
            tracing::info!("Session locked (WTS_SESSION_LOCK)");
            let guard = SESSION_LOCK_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            if let Some(sender) = guard.as_ref() {
                let _ = sender.send(SessionLockEvent::Locked);
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_WTSSESSION_CHANGE
            if wparam.0 == WTS_SESSION_UNLOCK as usize
                || wparam.0 == WTS_CONSOLE_CONNECT as usize
                || wparam.0 == WTS_REMOTE_CONNECT as usize =>
        {
            let event = if wparam.0 == WTS_SESSION_UNLOCK as usize {
                SessionLockEvent::Unlocked
            } else if wparam.0 == WTS_CONSOLE_CONNECT as usize {
                SessionLockEvent::ConsoleConnect
            } else {
                SessionLockEvent::RemoteConnect
            };
            tracing::info!(
                "Session state changed: {:?} (WM_WTSSESSION_CHANGE={})",
                event,
                wparam.0
            );
            forget_missed_releases();
            let guard = SESSION_LOCK_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            if let Some(sender) = guard.as_ref() {
                let _ = sender.send(event);
            }
            windows::Win32::Foundation::LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if matches!(wparam.0, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND) {
                forget_missed_releases();
            }
            let lifecycle = match wparam.0 {
                PBT_APMSUSPEND => Some(SuspendResumeEvent::Suspend),
                PBT_APMRESUMEAUTOMATIC => Some(SuspendResumeEvent::Resume),
                PBT_APMRESUMESUSPEND => Some(SuspendResumeEvent::ResumeInteractive),
                _ => None,
            };
            if let Some(event) = lifecycle {
                if SUSPEND_RESUME_REGISTERED.get() {
                    let guard = SUSPEND_RESUME_SENDER
                        .lock()
                        .unwrap_or_else(recover_poisoned_mutex);
                    if let Some(sender) = guard.as_ref() {
                        let _ = sender.send(event);
                    }
                }
                windows::Win32::Foundation::LRESULT(1)
            } else if wparam.0 == PBT_POWERSETTINGCHANGE {
                match parse_power_setting(lparam) {
                    PowerSettingAction::DisplayPower(display_event) => {
                        tracing::info!(
                            "Session display power state changed: {:?}",
                            display_event
                        );
                        let guard = DISPLAY_POWER_SENDER
                            .lock()
                            .unwrap_or_else(recover_poisoned_mutex);
                        if let Some(sender) = guard.as_ref() {
                            let _ = sender.send(display_event);
                        }
                        return windows::Win32::Foundation::LRESULT(1);
                    }
                    PowerSettingAction::Ignore => {
                        return windows::Win32::Foundation::LRESULT(1);
                    }
                    PowerSettingAction::BatteryOrSaver => {}
                }

                let on_battery_or_saver = crate::system::is_on_battery_or_power_saver();
                tracing::debug!(
                    "Power state changed: on_battery_or_saver={}",
                    on_battery_or_saver
                );

                let sender_guard = POWER_STATE_SENDER
                    .lock()
                    .unwrap_or_else(recover_poisoned_mutex);
                if let Some(sender) = sender_guard.as_ref() {
                    let _ = sender.send(on_battery_or_saver);
                }

                windows::Win32::Foundation::LRESULT(1) // TRUE = processed
            } else {
                unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
            }
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Common virtual key codes for hotkey registration.
pub mod vk {
    pub const A: u32 = 0x41;
    pub const B: u32 = 0x42;
    pub const C: u32 = 0x43;
    pub const D: u32 = 0x44;
    pub const E: u32 = 0x45;
    pub const F: u32 = 0x46;
    pub const G: u32 = 0x47;
    pub const H: u32 = 0x48;
    pub const I: u32 = 0x49;
    pub const J: u32 = 0x4A;
    pub const K: u32 = 0x4B;
    pub const L: u32 = 0x4C;
    pub const M: u32 = 0x4D;
    pub const N: u32 = 0x4E;
    pub const O: u32 = 0x4F;
    pub const P: u32 = 0x50;
    pub const Q: u32 = 0x51;
    pub const R: u32 = 0x52;
    pub const S: u32 = 0x53;
    pub const T: u32 = 0x54;
    pub const U: u32 = 0x55;
    pub const V: u32 = 0x56;
    pub const W: u32 = 0x57;
    pub const X: u32 = 0x58;
    pub const Y: u32 = 0x59;
    pub const Z: u32 = 0x5A;

    pub const N0: u32 = 0x30;
    pub const N1: u32 = 0x31;
    pub const N2: u32 = 0x32;
    pub const N3: u32 = 0x33;
    pub const N4: u32 = 0x34;
    pub const N5: u32 = 0x35;
    pub const N6: u32 = 0x36;
    pub const N7: u32 = 0x37;
    pub const N8: u32 = 0x38;
    pub const N9: u32 = 0x39;

    pub const F1: u32 = 0x70;
    pub const F2: u32 = 0x71;
    pub const F3: u32 = 0x72;
    pub const F4: u32 = 0x73;
    pub const F5: u32 = 0x74;
    pub const F6: u32 = 0x75;
    pub const F7: u32 = 0x76;
    pub const F8: u32 = 0x77;
    pub const F9: u32 = 0x78;
    pub const F10: u32 = 0x79;
    pub const F11: u32 = 0x7A;
    pub const F12: u32 = 0x7B;

    pub const LEFT: u32 = 0x25;
    pub const UP: u32 = 0x26;
    pub const RIGHT: u32 = 0x27;
    pub const DOWN: u32 = 0x28;
    pub const HOME: u32 = 0x24;
    pub const END: u32 = 0x23;
    pub const PAGE_UP: u32 = 0x21; // VK_PRIOR
    pub const PAGE_DOWN: u32 = 0x22; // VK_NEXT

    // Numpad (fire only with NumLock on; NumLock-off sends nav VKs instead)
    pub const NUMPAD0: u32 = 0x60;
    pub const NUMPAD_MULTIPLY: u32 = 0x6A;
    pub const NUMPAD_ADD: u32 = 0x6B;
    pub const NUMPAD_SUBTRACT: u32 = 0x6D;
    pub const NUMPAD_DECIMAL: u32 = 0x6E;
    pub const NUMPAD_DIVIDE: u32 = 0x6F;

    pub const TAB: u32 = 0x09;
    pub const SPACE: u32 = 0x20;
    pub const ENTER: u32 = 0x0D;
    pub const ESCAPE: u32 = 0x1B;

    pub const MINUS: u32 = 0xBD; // '-'
    pub const EQUALS: u32 = 0xBB; // '='
    pub const BRACKET_LEFT: u32 = 0xDB; // '['
    pub const BRACKET_RIGHT: u32 = 0xDD; // ']'
    pub const COMMA: u32 = 0xBC; // ','
    pub const PERIOD: u32 = 0xBE; // '.'
    pub const SEMICOLON: u32 = 0xBA;
    pub const SLASH: u32 = 0xBF;
    pub const BACKTICK: u32 = 0xC0;
    pub const BACKSLASH: u32 = 0xDC;
    pub const APOSTROPHE: u32 = 0xDE;
}

/// Parse a virtual key code from a key name string.
///
/// Supports single letters (A-Z), numbers (0-9), function keys (F1-F24),
/// numpad keys (Numpad0-Numpad9, NumpadAdd/Subtract/Multiply/Divide/Decimal),
/// and special keys (Left, Right, Up, Down, Home, End, PageUp, PageDown, Tab,
/// Space, Enter, Escape), and punctuation (Minus, Equals, Comma, Period,
/// Bracket_Left, Bracket_Right, Semicolon, Slash, Backtick, Backslash, Apostrophe)
/// with their symbol aliases.
pub fn parse_vk(key: &str) -> Option<u32> {
    let key = key.trim().to_uppercase();

    if key.len() == 1 {
        let c = key.chars().next()?;
        if c.is_ascii_uppercase() {
            return Some(c as u32);
        }
        if c.is_ascii_digit() {
            return Some(c as u32);
        }
    }

    if key.starts_with('F') && key.len() <= 3 {
        if let Ok(n) = key[1..].parse::<u32>() {
            if (1..=24).contains(&n) {
                return Some(0x6F + n); // F1=0x70 .. F24=0x87
            }
        }
    }

    // Numpad keys. The trailing operator token can't reach here as "Numpad+"
    // (the '+' is the chord separator), so word/symbol aliases are accepted.
    if let Some(rest) = key.strip_prefix("NUMPAD") {
        if let Ok(n) = rest.parse::<u32>() {
            if n <= 9 {
                return Some(vk::NUMPAD0 + n); // Numpad0=0x60 .. Numpad9=0x69
            }
        }
        return match rest {
            "ADD" | "PLUS" | "+" => Some(vk::NUMPAD_ADD),
            "SUBTRACT" | "MINUS" | "-" => Some(vk::NUMPAD_SUBTRACT),
            "MULTIPLY" | "STAR" | "*" => Some(vk::NUMPAD_MULTIPLY),
            "DIVIDE" | "SLASH" | "/" => Some(vk::NUMPAD_DIVIDE),
            "DECIMAL" | "DOT" | "." => Some(vk::NUMPAD_DECIMAL),
            _ => None,
        };
    }

    match key.as_str() {
        "LEFT" => Some(vk::LEFT),
        "RIGHT" => Some(vk::RIGHT),
        "UP" => Some(vk::UP),
        "DOWN" => Some(vk::DOWN),
        "HOME" => Some(vk::HOME),
        "END" => Some(vk::END),
        "PAGEUP" | "PGUP" => Some(vk::PAGE_UP),
        "PAGEDOWN" | "PGDN" => Some(vk::PAGE_DOWN),
        "TAB" => Some(vk::TAB),
        "SPACE" => Some(vk::SPACE),
        "ENTER" | "RETURN" => Some(vk::ENTER),
        "ESCAPE" | "ESC" => Some(vk::ESCAPE),
        "MINUS" | "-" => Some(vk::MINUS),
        "EQUALS" | "PLUS" | "=" => Some(vk::EQUALS),
        "COMMA" | "," => Some(vk::COMMA),
        "PERIOD" | "." => Some(vk::PERIOD),
        "BRACKET_LEFT" | "[" => Some(vk::BRACKET_LEFT),
        "BRACKET_RIGHT" | "]" => Some(vk::BRACKET_RIGHT),
        "SEMICOLON" | ";" => Some(vk::SEMICOLON),
        "SLASH" | "/" => Some(vk::SLASH),
        "BACKTICK" | "`" => Some(vk::BACKTICK),
        "BACKSLASH" | "\\" => Some(vk::BACKSLASH),
        "APOSTROPHE" | "'" => Some(vk::APOSTROPHE),
        _ => None,
    }
}

/// Add the Ctrl/Alt/Shift/Win modifier named by the upper-case `token`.
/// Returns false, leaving `modifiers` unchanged, for any other token.
fn apply_modifier_token(modifiers: &mut Modifiers, token: &str) -> bool {
    match token {
        "CTRL" | "CONTROL" => modifiers.ctrl = true,
        "LCTRL" => {
            modifiers.ctrl = true;
            modifiers.sides.lctrl = true;
        }
        "RCTRL" => {
            modifiers.ctrl = true;
            modifiers.sides.rctrl = true;
        }
        "ALT" | "LALT" => {
            modifiers.alt = true;
            modifiers.sides.lalt = true;
        }
        "RALT" => {
            modifiers.alt = true;
            modifiers.sides.ralt = true;
        }
        "SHIFT" => modifiers.shift = true,
        "LSHIFT" => {
            modifiers.shift = true;
            modifiers.sides.lshift = true;
        }
        "RSHIFT" => {
            modifiers.shift = true;
            modifiers.sides.rshift = true;
        }
        "WIN" | "SUPER" | "META" => modifiers.win = true,
        "LWIN" => {
            modifiers.win = true;
            modifiers.sides.lwin = true;
        }
        "RWIN" => {
            modifiers.win = true;
            modifiers.sides.rwin = true;
        }
        _ => return false,
    }
    true
}

/// Alt and LAlt are identical (left only) and keep existing stable IDs by
/// leaving both Alt side bits cleared unless RAlt is also required.
fn normalize_left_alt(modifiers: &mut Modifiers) {
    if modifiers.sides.lalt && !modifiers.sides.ralt {
        modifiers.sides.lalt = false;
    }
}

/// Parse a drag modifier such as "Win" or "Alt+RShift": the hotkey modifier
/// names (plus "Menu" for Alt) joined by `+`, without a key.
///
/// Returns `Some(None)` for "none" or an empty string (disabled), and `None`
/// when any part is not a modifier. F13–F24 are not drag modifiers.
pub fn parse_drag_modifier_string(s: &str) -> Option<Option<Modifiers>> {
    let trimmed = s.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return Some(None);
    }
    let mut modifiers = Modifiers::default();
    for part in trimmed.split('+') {
        let token = part.trim().to_ascii_uppercase();
        let token = if token == "MENU" { "ALT" } else { &token };
        if !apply_modifier_token(&mut modifiers, token) {
            return None;
        }
    }
    normalize_left_alt(&mut modifiers);
    Some(Some(modifiers))
}

/// Format Ctrl/Alt/Shift/Win modifiers and their sides in the canonical form
/// accepted by [`parse_drag_modifier_string`]. Empty modifiers format as "".
pub fn format_modifiers(modifiers: Modifiers) -> String {
    let sides = modifiers.sides;
    let mut parts = Vec::new();
    let mut push = |held: bool, left: bool, right: bool, names: [&'static str; 3]| {
        if !held {
            return;
        }
        if left {
            parts.push(names[1]);
        }
        if right {
            parts.push(names[2]);
        }
        if !left && !right {
            parts.push(names[0]);
        }
    };
    push(
        modifiers.ctrl,
        sides.lctrl,
        sides.rctrl,
        ["Ctrl", "LCtrl", "RCtrl"],
    );
    // Plain "Alt" already means left Alt, so both sides read "Alt+RAlt".
    push(
        modifiers.alt,
        sides.lalt,
        sides.ralt,
        ["Alt", "Alt", "RAlt"],
    );
    push(
        modifiers.shift,
        sides.lshift,
        sides.rshift,
        ["Shift", "LShift", "RShift"],
    );
    push(
        modifiers.win,
        sides.lwin,
        sides.rwin,
        ["Win", "LWin", "RWin"],
    );
    parts.join("+")
}

/// Parse a hotkey string like "Win+Shift+H" into modifiers and virtual key code.
///
/// Modifier tokens are Ctrl/Alt/Shift/Win, side-specific LCtrl/RCtrl/LAlt/RAlt/
/// LShift/RShift/LWin/RWin (case-insensitive), plus F13–F24 (e.g. "F13+H");
/// F1–F12 are keys only, never modifiers. `Alt` and `LAlt` both normalize to
/// left Alt only. The final token is always the key.
///
/// Returns modifiers and virtual key code if valid.
pub fn parse_hotkey_string(s: &str) -> Option<(Modifiers, u32)> {
    let parts: Vec<&str> = s.split('+').map(|p| p.trim()).collect();
    if parts.is_empty() {
        return None;
    }

    let mut modifiers = Modifiers::default();

    for part in &parts[..parts.len() - 1] {
        let token = part.to_uppercase();
        if !apply_modifier_token(&mut modifiers, &token) {
            modifiers.fn_mods |= parse_vk(&token).and_then(fn_mod_bit)?;
        }
    }
    normalize_left_alt(&mut modifiers);

    let key = parts.last()?;
    let vk = parse_vk(key)?;

    Some((modifiers, vk))
}

/// Format a hotkey in the canonical generic form accepted by [`parse_hotkey_string`].
/// Returns `None` for side-specific modifiers so the recorder stays generic.
pub fn format_hotkey(modifiers: Modifiers, vk: u32) -> Option<String> {
    if modifiers.fn_mods & !0x0FFF != 0 || modifiers.has_side_specific() {
        return None;
    }

    let key = match vk {
        0x41..=0x5A => char::from_u32(vk)?.to_string(),
        0x30..=0x39 => char::from_u32(vk)?.to_string(),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0x60..=0x69 => format!("Numpad{}", vk - vk::NUMPAD0),
        vk::NUMPAD_ADD => "NumpadAdd".to_string(),
        vk::NUMPAD_SUBTRACT => "NumpadSubtract".to_string(),
        vk::NUMPAD_MULTIPLY => "NumpadMultiply".to_string(),
        vk::NUMPAD_DIVIDE => "NumpadDivide".to_string(),
        vk::NUMPAD_DECIMAL => "NumpadDecimal".to_string(),
        vk::LEFT => "Left".to_string(),
        vk::RIGHT => "Right".to_string(),
        vk::UP => "Up".to_string(),
        vk::DOWN => "Down".to_string(),
        vk::HOME => "Home".to_string(),
        vk::END => "End".to_string(),
        vk::PAGE_UP => "PageUp".to_string(),
        vk::PAGE_DOWN => "PageDown".to_string(),
        vk::TAB => "Tab".to_string(),
        vk::SPACE => "Space".to_string(),
        vk::ENTER => "Enter".to_string(),
        vk::ESCAPE => "Escape".to_string(),
        vk::MINUS => "-".to_string(),
        vk::EQUALS => "=".to_string(),
        vk::COMMA => ",".to_string(),
        vk::PERIOD => ".".to_string(),
        vk::BRACKET_LEFT => "[".to_string(),
        vk::BRACKET_RIGHT => "]".to_string(),
        vk::SEMICOLON => ";".to_string(),
        vk::SLASH => "/".to_string(),
        vk::BACKTICK => "`".to_string(),
        vk::BACKSLASH => "\\".to_string(),
        vk::APOSTROPHE => "'".to_string(),
        _ => return None,
    };

    let mut parts = Vec::new();
    if modifiers.ctrl {
        parts.push("Ctrl".to_string());
    }
    if modifiers.alt {
        parts.push("Alt".to_string());
    }
    if modifiers.win {
        parts.push("Win".to_string());
    }
    if modifiers.shift {
        parts.push("Shift".to_string());
    }
    for offset in 0..12 {
        if modifiers.fn_mods & (1 << offset) != 0 {
            parts.push(format!("F{}", 13 + offset));
        }
    }
    parts.push(key);
    Some(parts.join("+"))
}

#[cfg(test)]
mod tests {
    use super::*;

    static HOTKEY_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn shutdown_disconnects_system_event_channels() {
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let display_previous = DISPLAY_CHANGE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let suspend_previous = SUSPEND_RESUME_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let display_power_previous = DISPLAY_POWER_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let session_lock_previous = SESSION_LOCK_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let power_previous = POWER_STATE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let (display_tx, display_rx) = mpsc::channel();
        let (suspend_tx, suspend_rx) = mpsc::channel();
        let (display_power_tx, display_power_rx) = mpsc::channel();
        let (session_lock_tx, session_lock_rx) = mpsc::channel();
        let (power_tx, power_rx) = mpsc::channel();
        set_display_change_sender(display_tx).unwrap();
        set_suspend_resume_sender(suspend_tx).unwrap();
        set_display_power_sender(display_power_tx).unwrap();
        set_session_lock_sender(session_lock_tx).unwrap();
        set_power_state_sender(power_tx).unwrap();

        clear_system_event_senders();

        let bound = std::time::Duration::from_secs(1);
        let display = display_rx.recv_timeout(bound);
        let suspend = suspend_rx.recv_timeout(bound);
        let display_power = display_power_rx.recv_timeout(bound);
        let session_lock = session_lock_rx.recv_timeout(bound);
        let power = power_rx.recv_timeout(bound);
        *DISPLAY_CHANGE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = display_previous;
        *SUSPEND_RESUME_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = suspend_previous;
        *DISPLAY_POWER_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = display_power_previous;
        *SESSION_LOCK_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = session_lock_previous;
        *POWER_STATE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = power_previous;
        assert_eq!(display.unwrap_err(), mpsc::RecvTimeoutError::Disconnected);
        assert_eq!(suspend.unwrap_err(), mpsc::RecvTimeoutError::Disconnected);
        assert_eq!(
            display_power.unwrap_err(),
            mpsc::RecvTimeoutError::Disconnected
        );
        assert_eq!(
            session_lock.unwrap_err(),
            mpsc::RecvTimeoutError::Disconnected
        );
        assert_eq!(power.unwrap_err(), mpsc::RecvTimeoutError::Disconnected);
    }

    #[test]
    fn display_power_setting_change_forwards_off_on_and_dimmed() {
        #[repr(C)]
        struct SettingPayload {
            power_setting: windows::core::GUID,
            data_length: u32,
            data: [u8; 4],
        }
        assert_eq!(std::mem::offset_of!(SettingPayload, data), 20);
        assert_eq!(
            std::mem::offset_of!(
                windows::Win32::System::Power::POWERBROADCAST_SETTING,
                Data
            ),
            20
        );

        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let display_power_previous = DISPLAY_POWER_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let power_previous = POWER_STATE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let (display_tx, display_rx) = mpsc::channel();
        let (power_tx, power_rx) = mpsc::channel();
        set_display_power_sender(display_tx).unwrap();
        set_power_state_sender(power_tx).unwrap();

        let send_setting = |guid: windows::core::GUID, value: u32, data_len: u32| {
            let payload = SettingPayload {
                power_setting: guid,
                data_length: data_len,
                data: value.to_ne_bytes(),
            };
            sysevent_window_proc_inner(
                HWND::default(),
                WM_POWERBROADCAST,
                windows::Win32::Foundation::WPARAM(PBT_POWERSETTINGCHANGE),
                windows::Win32::Foundation::LPARAM(&payload as *const SettingPayload as isize),
            );
        };

        send_setting(GUID_SESSION_DISPLAY_STATUS, 0, 4);
        send_setting(GUID_SESSION_DISPLAY_STATUS, 1, 4);
        send_setting(GUID_SESSION_DISPLAY_STATUS, 2, 4);
        assert_eq!(display_rx.try_recv().unwrap(), DisplayPowerEvent::Off);
        assert_eq!(display_rx.try_recv().unwrap(), DisplayPowerEvent::On);
        assert_eq!(display_rx.try_recv().unwrap(), DisplayPowerEvent::On);
        assert!(display_rx.try_recv().is_err());
        assert!(power_rx.try_recv().is_err());

        // Null pointer, short payload, and unknown display state values are ignored
        // without forwarding to either sender.
        sysevent_window_proc_inner(
            HWND::default(),
            WM_POWERBROADCAST,
            windows::Win32::Foundation::WPARAM(PBT_POWERSETTINGCHANGE),
            windows::Win32::Foundation::LPARAM(0),
        );
        send_setting(GUID_SESSION_DISPLAY_STATUS, 0, 0);
        send_setting(GUID_SESSION_DISPLAY_STATUS, 1, 3);
        send_setting(GUID_SESSION_DISPLAY_STATUS, 3, 4);
        assert!(display_rx.try_recv().is_err());
        assert!(power_rx.try_recv().is_err());

        // Other power settings still route to the battery/power-saver sender.
        send_setting(GUID_ACDC_POWER_SOURCE, 0, 4);
        assert!(display_rx.try_recv().is_err());
        assert!(power_rx.try_recv().is_ok());

        *DISPLAY_POWER_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = display_power_previous;
        *POWER_STATE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = power_previous;
    }

    #[test]
    fn session_lock_messages_forward_distinct_events() {
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let previous = SESSION_LOCK_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let (tx, rx) = mpsc::channel();
        set_session_lock_sender(tx).unwrap();

        for kind in [
            WTS_SESSION_LOCK as usize,
            WTS_SESSION_UNLOCK as usize,
            WTS_CONSOLE_CONNECT as usize,
            WTS_REMOTE_CONNECT as usize,
        ] {
            sysevent_window_proc_inner(
                HWND::default(),
                WM_WTSSESSION_CHANGE,
                windows::Win32::Foundation::WPARAM(kind),
                windows::Win32::Foundation::LPARAM(0),
            );
        }

        assert_eq!(rx.try_recv().unwrap(), SessionLockEvent::Locked);
        assert_eq!(rx.try_recv().unwrap(), SessionLockEvent::Unlocked);
        assert_eq!(rx.try_recv().unwrap(), SessionLockEvent::ConsoleConnect);
        assert_eq!(rx.try_recv().unwrap(), SessionLockEvent::RemoteConnect);
        assert!(rx.try_recv().is_err());

        *SESSION_LOCK_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = previous;
    }

    #[test]
    fn session_and_resume_messages_clear_stale_function_keys() {
        use crate::keyboard_hook::{HOOK_FN_HELD, HOOK_RECORDING_FN_HELD, HOOK_STATE_TEST_LOCK};
        let _hook_guard = HOOK_STATE_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        // These messages also cancel a modifier drag another test may be running.
        let _drag_guard = crate::user_press::PRESS_COUNT_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        for (message, kind) in [
            (WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK as usize),
            (WM_WTSSESSION_CHANGE, WTS_CONSOLE_CONNECT as usize),
            (WM_WTSSESSION_CHANGE, WTS_REMOTE_CONNECT as usize),
            (WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC),
            (WM_POWERBROADCAST, PBT_APMRESUMESUSPEND),
        ] {
            *HOOK_FN_HELD.lock().unwrap() = 1;
            *HOOK_RECORDING_FN_HELD.lock().unwrap() = 2;
            sysevent_window_proc_inner(
                HWND::default(),
                message,
                windows::Win32::Foundation::WPARAM(kind),
                windows::Win32::Foundation::LPARAM(0),
            );
            assert_eq!(
                *HOOK_FN_HELD.lock().unwrap(),
                0,
                "message={message} kind={kind}"
            );
            assert_eq!(
                *HOOK_RECORDING_FN_HELD.lock().unwrap(),
                0,
                "message={message} kind={kind}"
            );
        }
    }

    #[test]
    fn suspend_resume_messages_forward_only_after_registration() {
        let _hook_guard = crate::keyboard_hook::HOOK_STATE_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let _drag_guard = crate::user_press::PRESS_COUNT_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        let previous = SUSPEND_RESUME_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .take();
        let (tx, rx) = mpsc::channel();
        set_suspend_resume_sender(tx).unwrap();
        let registered = SUSPEND_RESUME_REGISTERED.replace(false);
        let dispatch = |kind| {
            sysevent_window_proc_inner(
                HWND::default(),
                WM_POWERBROADCAST,
                windows::Win32::Foundation::WPARAM(kind),
                windows::Win32::Foundation::LPARAM(0),
            )
        };
        dispatch(PBT_APMSUSPEND);
        assert!(rx.try_recv().is_err());
        SUSPEND_RESUME_REGISTERED.set(true);
        dispatch(PBT_APMSUSPEND);
        dispatch(PBT_APMRESUMEAUTOMATIC);
        dispatch(PBT_APMRESUMESUSPEND);
        assert!(matches!(
            rx.try_recv().unwrap(),
            SuspendResumeEvent::Suspend
        ));
        assert!(matches!(rx.try_recv().unwrap(), SuspendResumeEvent::Resume));
        assert!(matches!(
            rx.try_recv().unwrap(),
            SuspendResumeEvent::ResumeInteractive
        ));
        assert!(rx.try_recv().is_err());
        SUSPEND_RESUME_REGISTERED.set(registered);
        *SUSPEND_RESUME_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = previous;
    }

    #[test]
    fn test_stable_id_is_deterministic_and_unique_per_combo() {
        let ctrl_alt = Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        assert_eq!(Hotkey::stable_id(ctrl_alt, 0xBC), 0x03BC);
        assert_eq!(Hotkey::stable_id(ctrl_alt, 0xBE), 0x03BE);
        assert_eq!(Hotkey::stable_id(ctrl_alt, 0x1B), 0x031B);
        assert_ne!(
            Hotkey::stable_id(ctrl_alt, 0xBC),
            Hotkey::stable_id(ctrl_alt, 0xBE)
        );
        let win = Modifiers {
            win: true,
            ..Default::default()
        };
        assert_eq!(Hotkey::stable_id(win, 0x1B), 0x081B);
        assert_ne!(
            Hotkey::stable_id(ctrl_alt, 0x1B),
            Hotkey::stable_id(win, 0x1B)
        );
        let all_mods = Modifiers {
            ctrl: true,
            alt: true,
            shift: true,
            win: true,
            ..Default::default()
        };
        assert_eq!(Hotkey::stable_id(all_mods, 0xFF), 0x0FFF);

        // F13–F24 modifier bits remain disjoint from the standard modifiers.
        let f13 = Modifiers {
            fn_mods: fn_mod_bit(0x7C).unwrap(),
            ..Default::default()
        };
        let f14 = Modifiers {
            fn_mods: fn_mod_bit(0x7D).unwrap(),
            ..Default::default()
        };
        assert_eq!(Hotkey::stable_id(f13, 0x48), 0x1048);
        assert_eq!(Hotkey::stable_id(f14, 0x48), 0x2048);
        assert_ne!(Hotkey::stable_id(f13, 0x48), Hotkey::stable_id(f14, 0x48));
        assert_ne!(
            Hotkey::stable_id(f13, 0x48),
            Hotkey::stable_id(ctrl_alt, 0x48)
        );
        assert_ne!(Hotkey::stable_id(f13, 0x48), Hotkey::stable_id(win, 0x48));
    }

    #[test]
    fn test_sysevent_handle_drop_preserves_forwarding_senders() {
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);

        let (display_tx, _display_rx) = mpsc::channel::<WindowEvent>();
        let (power_tx, _power_rx) = mpsc::channel::<bool>();
        {
            let mut g = DISPLAY_CHANGE_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            *g = Some(display_tx);
        }
        {
            let mut g = POWER_STATE_SENDER
                .lock()
                .unwrap_or_else(recover_poisoned_mutex);
            *g = Some(power_tx);
        }
        set_session_end_handler(Arc::new(|| {})).unwrap();

        // Dropping the system-event window happens on every config reload. It
        // must NOT clear the daemon's forwarding senders, or display-change and
        // power events stop reaching the daemon after the first reload.
        let finished = std::thread::spawn(|| {});
        for _ in 0..100 {
            if finished.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        drop(SystemEventHandle {
            hwnd: HWND(std::ptr::null_mut()),
            thread_id: 0,
            thread: Some(finished),
        });

        let display_sender = DISPLAY_CHANGE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        assert!(
            display_sender.is_some(),
            "display sender must survive window drop"
        );
        drop(display_sender);
        let power_sender = POWER_STATE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        assert!(
            power_sender.is_some(),
            "power sender must survive window drop"
        );
        drop(power_sender);
        let session_end_handler = SESSION_END_HANDLER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        assert!(
            session_end_handler.is_some(),
            "session-end handler must survive window drop"
        );
        drop(session_end_handler);

        *DISPLAY_CHANGE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = None;
        *POWER_STATE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = None;
        *SESSION_END_HANDLER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = None;
        SESSION_END_LATCHED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn test_sysevent_window_proc_handles_committed_session_end_once() {
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);

        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let handler_calls = calls.clone();
        set_session_end_handler(Arc::new(move || {
            handler_calls.fetch_add(1, Ordering::SeqCst);
        }))
        .unwrap();

        let hwnd = HWND(std::ptr::null_mut());
        let lparam = windows::Win32::Foundation::LPARAM(0);

        let query_result = sysevent_window_proc_inner(
            hwnd,
            WM_QUERYENDSESSION,
            windows::Win32::Foundation::WPARAM(0),
            lparam,
        );
        assert_eq!(query_result.0, 1);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(!SESSION_END_LATCHED.load(Ordering::SeqCst));

        let cancelled_result = sysevent_window_proc_inner(
            hwnd,
            WM_ENDSESSION,
            windows::Win32::Foundation::WPARAM(0),
            lparam,
        );
        assert_eq!(cancelled_result.0, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(!SESSION_END_LATCHED.load(Ordering::SeqCst));

        let committed_result = sysevent_window_proc_inner(
            hwnd,
            WM_ENDSESSION,
            windows::Win32::Foundation::WPARAM(1),
            lparam,
        );
        assert_eq!(committed_result.0, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(SESSION_END_LATCHED.load(Ordering::SeqCst));

        let duplicate_result = sysevent_window_proc_inner(
            hwnd,
            WM_ENDSESSION,
            windows::Win32::Foundation::WPARAM(1),
            lparam,
        );
        assert_eq!(duplicate_result.0, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        *SESSION_END_HANDLER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex) = None;
        SESSION_END_LATCHED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn test_sysevent_window_proc_forwards_display_change_events() {
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);

        let (tx, rx) = mpsc::channel::<WindowEvent>();
        set_display_change_sender(tx).unwrap();

        let lresult = sysevent_window_proc_inner(
            HWND(std::ptr::null_mut()),
            WM_DISPLAYCHANGE,
            windows::Win32::Foundation::WPARAM(0),
            windows::Win32::Foundation::LPARAM(0),
        );
        assert_eq!(lresult.0, 0);

        let event = rx
            .recv_timeout(std::time::Duration::from_millis(100))
            .expect("display change event should be forwarded");
        assert!(matches!(event, WindowEvent::DisplayChange));

        let mut sender_guard = DISPLAY_CHANGE_SENDER
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        *sender_guard = None;
    }

    #[test]
    fn test_sysevent_handle_drop_does_not_block_when_quit_post_fails() {
        let _guard = HOTKEY_TEST_LOCK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);

        let sleeping_thread = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(1));
        });

        let start = std::time::Instant::now();
        drop(SystemEventHandle {
            hwnd: HWND(std::ptr::null_mut()),
            thread_id: 0,
            thread: Some(sleeping_thread),
        });
        assert!(start.elapsed() < std::time::Duration::from_millis(500));
    }

    #[test]
    fn test_parse_vk() {
        assert_eq!(parse_vk("H"), Some(vk::H));
        assert_eq!(parse_vk("h"), Some(vk::H));
        assert_eq!(parse_vk("L"), Some(vk::L));

        assert_eq!(parse_vk("1"), Some(vk::N1));
        assert_eq!(parse_vk("0"), Some(vk::N0));

        assert_eq!(parse_vk("F1"), Some(vk::F1));
        assert_eq!(parse_vk("F12"), Some(vk::F12));
        assert_eq!(parse_vk("f5"), Some(vk::F5));
        assert_eq!(parse_vk("F13"), Some(0x7C));
        assert_eq!(parse_vk("F24"), Some(0x87));

        assert_eq!(parse_vk("Left"), Some(vk::LEFT));
        assert_eq!(parse_vk("RIGHT"), Some(vk::RIGHT));
        assert_eq!(parse_vk("Home"), Some(vk::HOME));
        assert_eq!(parse_vk("end"), Some(vk::END));

        assert_eq!(parse_vk("Tab"), Some(vk::TAB));
        assert_eq!(parse_vk("Space"), Some(vk::SPACE));
        assert_eq!(parse_vk("Enter"), Some(vk::ENTER));
        assert_eq!(parse_vk("Escape"), Some(vk::ESCAPE));

        assert_eq!(parse_vk("PageUp"), Some(vk::PAGE_UP));
        assert_eq!(parse_vk("pgup"), Some(vk::PAGE_UP));
        assert_eq!(parse_vk("PageDown"), Some(vk::PAGE_DOWN));
        assert_eq!(parse_vk("PGDN"), Some(vk::PAGE_DOWN));

        assert_eq!(parse_vk("Numpad0"), Some(vk::NUMPAD0));
        assert_eq!(parse_vk("numpad9"), Some(0x69));
        assert_eq!(parse_vk("NumpadAdd"), Some(vk::NUMPAD_ADD));
        assert_eq!(parse_vk("Numpad-"), Some(vk::NUMPAD_SUBTRACT));
        assert_eq!(parse_vk("NumpadMultiply"), Some(vk::NUMPAD_MULTIPLY));
        assert_eq!(parse_vk("Numpad/"), Some(vk::NUMPAD_DIVIDE));
        assert_eq!(parse_vk("NumpadDecimal"), Some(vk::NUMPAD_DECIMAL));
        assert_eq!(parse_vk("Numpad10"), None);

        assert_eq!(parse_vk("Invalid"), None);
        assert_eq!(parse_vk("F25"), None);
    }

    #[test]
    fn test_parse_hotkey_string() {
        let (mods, vk) = parse_hotkey_string("Win+H").unwrap();
        assert!(mods.win);
        assert!(!mods.ctrl);
        assert!(!mods.alt);
        assert!(!mods.shift);
        assert_eq!(vk, super::vk::H);

        let (mods, vk) = parse_hotkey_string("Ctrl+Alt+Left").unwrap();
        assert!(mods.ctrl);
        assert!(mods.alt);
        assert!(!mods.win);
        assert_eq!(vk, super::vk::LEFT);

        let (mods, vk) = parse_hotkey_string("Win+Shift+L").unwrap();
        assert!(mods.win);
        assert!(mods.shift);
        assert_eq!(vk, super::vk::L);

        let (mods, _) = parse_hotkey_string("win+shift+h").unwrap();
        assert!(mods.win);
        assert!(mods.shift);

        let (mods, vk) = parse_hotkey_string("Ctrl+Alt+PageDown").unwrap();
        assert!(mods.ctrl && mods.alt);
        assert_eq!(vk, super::vk::PAGE_DOWN);
        let (_, vk) = parse_hotkey_string("Ctrl+NumpadAdd").unwrap();
        assert_eq!(vk, super::vk::NUMPAD_ADD);
        let (_, vk) = parse_hotkey_string("Alt+Numpad5").unwrap();
        assert_eq!(vk, 0x65);

        for (symbol, token, expected_vk) in [
            ("Alt+;", "Alt+Semicolon", 0xBA),
            ("Alt+/", "Alt+Slash", 0xBF),
            ("Alt+`", "Alt+Backtick", 0xC0),
            ("Alt+\\", "Alt+Backslash", 0xDC),
            ("Alt+'", "Alt+Apostrophe", 0xDE),
            ("Alt+Numpad/", "Alt+NumpadSlash", super::vk::NUMPAD_DIVIDE),
        ] {
            for chord in [symbol, token] {
                assert_eq!(
                    parse_hotkey_string(chord),
                    Some((
                        Modifiers {
                            alt: true,
                            ..Modifiers::default()
                        },
                        expected_vk
                    )),
                    "{chord}"
                );
            }
        }

        assert!(parse_hotkey_string("Foo+H").is_none());

        assert!(parse_hotkey_string("Win+InvalidKey").is_none());

        let (mods, vk) = parse_hotkey_string("F13+H").unwrap();
        assert_eq!(mods.fn_mods, 1);
        assert!(!mods.ctrl && !mods.alt && !mods.shift && !mods.win);
        assert_eq!(vk, super::vk::H);

        let (mods, vk) = parse_hotkey_string("F13+F14+H").unwrap();
        assert_eq!(mods.fn_mods, 3);
        assert_eq!(vk, super::vk::H);

        let (mods, _) = parse_hotkey_string("Ctrl+F13+H").unwrap();
        assert!(mods.ctrl);
        assert_eq!(mods.fn_mods, 1);

        assert!(parse_hotkey_string("F12+H").is_none());

        let (mods, vk) = parse_hotkey_string("F13").unwrap();
        assert_eq!(mods.fn_mods, 0);
        assert_eq!(vk, 0x7C);

        // Side-specific tokens (case-insensitive) and Alt/LAlt equivalence.
        assert_eq!(parse_hotkey_string("Alt+H"), parse_hotkey_string("lalt+h"));
        assert_eq!(
            parse_hotkey_string("Alt+H"),
            parse_hotkey_string("Alt+LAlt+H")
        );
        assert_eq!(
            parse_hotkey_string("Alt+RAlt+H"),
            parse_hotkey_string("lalt+ralt+h")
        );
        assert_ne!(parse_hotkey_string("Alt+H"), parse_hotkey_string("RAlt+H"));
        assert_ne!(
            parse_hotkey_string("RAlt+H"),
            parse_hotkey_string("Alt+RAlt+H")
        );
        assert_eq!(
            parse_hotkey_string("Ctrl+LCtrl+H"),
            parse_hotkey_string("lctrl+h")
        );
        assert_eq!(
            parse_hotkey_string("Ctrl+LCtrl+RCtrl+H"),
            parse_hotkey_string("lctrl+rctrl+h")
        );
        let side_bindings = [
            "lctrl+H",
            "RCtrl+H",
            "lctrl+rctrl+H",
            "ralt+H",
            "lalt+ralt+H",
            "LShift+H",
            "rshift+H",
            "lwin+H",
            "RWin+H",
        ];
        let mut ids = std::collections::HashSet::new();
        ids.insert(Hotkey::stable_id(
            parse_hotkey_string("Ctrl+H").unwrap().0,
            super::vk::H,
        ));
        ids.insert(Hotkey::stable_id(
            parse_hotkey_string("Alt+H").unwrap().0,
            super::vk::H,
        ));
        ids.insert(Hotkey::stable_id(
            parse_hotkey_string("Shift+H").unwrap().0,
            super::vk::H,
        ));
        ids.insert(Hotkey::stable_id(
            parse_hotkey_string("Win+H").unwrap().0,
            super::vk::H,
        ));
        for chord in side_bindings {
            let (parsed, parsed_vk) = parse_hotkey_string(chord).unwrap();
            assert_eq!(parsed_vk, super::vk::H, "{chord}");
            assert!(parsed.has_side_specific(), "{chord}");
            assert!(format_hotkey(parsed, parsed_vk).is_none(), "{chord}");
            assert!(
                ids.insert(Hotkey::stable_id(parsed, parsed_vk)),
                "collision for {chord}"
            );
        }
        assert!(format_hotkey(parse_hotkey_string("LAlt+H").unwrap().0, super::vk::H).is_some());
        for rejected in [
            "LControl+H",
            "RControl+H",
            "LMeta+H",
            "RMeta+H",
            "LSuper+H",
            "RSuper+H",
            "LAlt",
            "RCtrl",
        ] {
            assert!(parse_hotkey_string(rejected).is_none(), "{rejected}");
        }
    }

    #[test]
    fn drag_modifier_names_parse_format_and_round_trip() {
        for (input, canonical) in [
            ("ctrl", "Ctrl"),
            ("Control", "Ctrl"),
            ("LCtrl", "LCtrl"),
            ("rctrl", "RCtrl"),
            ("lctrl+RCtrl", "LCtrl+RCtrl"),
            ("Ctrl+LCtrl", "LCtrl"),
            ("Alt", "Alt"),
            ("LAlt", "Alt"),
            ("menu", "Alt"),
            ("RAlt", "RAlt"),
            ("RAlt+LAlt", "Alt+RAlt"),
            ("Shift", "Shift"),
            ("LShift", "LShift"),
            ("RSHIFT", "RShift"),
            ("win", "Win"),
            ("Super", "Win"),
            ("Meta", "Win"),
            ("LWin", "LWin"),
            ("RWin", "RWin"),
            (" shift + alt ", "Alt+Shift"),
            ("rwin+rshift+ralt+rctrl", "RCtrl+RAlt+RShift+RWin"),
        ] {
            let modifiers = parse_drag_modifier_string(input)
                .flatten()
                .unwrap_or_else(|| panic!("rejected {input:?}"));
            assert_eq!(format_modifiers(modifiers), canonical, "{input:?}");
            assert_eq!(parse_drag_modifier_string(canonical), Some(Some(modifiers)));
            assert_eq!(Modifiers::from_bits(modifiers.bits()), modifiers);
            assert_ne!(modifiers.bits(), 0, "zero is reserved for disabled");
        }
        for disabled in ["", "  ", "none", "NONE"] {
            assert_eq!(parse_drag_modifier_string(disabled), Some(None));
        }
        for invalid in [
            "F1", "F13", "F24", "Win+F13", "Win+H", "Banana", "Ctrl+", "+Win", "Win++Alt",
            "Win+none", "LMenu",
        ] {
            assert_eq!(parse_drag_modifier_string(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn format_hotkey_round_trips_all_supported_keys() {
        let mut keys: Vec<u32> = (0x41..=0x5A).chain(0x30..=0x39).collect();
        keys.extend(0x70..=0x87);
        keys.extend(0x60..=0x69);
        keys.extend([
            vk::NUMPAD_ADD,
            vk::NUMPAD_SUBTRACT,
            vk::NUMPAD_MULTIPLY,
            vk::NUMPAD_DIVIDE,
            vk::NUMPAD_DECIMAL,
            vk::LEFT,
            vk::RIGHT,
            vk::UP,
            vk::DOWN,
            vk::HOME,
            vk::END,
            vk::PAGE_UP,
            vk::PAGE_DOWN,
            vk::TAB,
            vk::SPACE,
            vk::ENTER,
            vk::ESCAPE,
            vk::MINUS,
            vk::EQUALS,
            vk::COMMA,
            vk::PERIOD,
            vk::BRACKET_LEFT,
            vk::BRACKET_RIGHT,
            vk::SEMICOLON,
            vk::SLASH,
            vk::BACKTICK,
            vk::BACKSLASH,
            vk::APOSTROPHE,
        ]);
        let modifiers = [
            Modifiers::default(),
            Modifiers {
                ctrl: true,
                alt: true,
                ..Default::default()
            },
            Modifiers {
                win: true,
                shift: true,
                fn_mods: fn_mod_bit(0x7C).unwrap() | fn_mod_bit(0x7F).unwrap(),
                ..Default::default()
            },
        ];

        for modifiers in modifiers {
            for &key in &keys {
                let formatted = format_hotkey(modifiers, key).unwrap();
                assert_eq!(parse_hotkey_string(&formatted), Some((modifiers, key)));
            }
        }
    }
}
