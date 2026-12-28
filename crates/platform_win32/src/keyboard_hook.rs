//! Global hotkey matching via a low-level keyboard hook.
//!
//! A `WH_KEYBOARD_LL` hook inspects key-downs, swallows configured chords, and
//! emits hotkey or Settings-recorder events. Matching here rather than with
//! `RegisterHotKey` distinguishes left/right modifiers, so AltGr (Left Ctrl +
//! Right Alt on international layouts) does not fire Ctrl+Alt binds.

use crate::{
    fn_mod_bit, recover_poisoned_mutex, HeldModifiers, HotkeyEvent, HotkeyId, Modifiers,
    Win32Error, WM_QUIT_LLHOOK_THREAD,
};
use std::cell::Cell;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc, Mutex, MutexGuard,
};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW,
    SetWindowsHookExW, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PM_NOREMOVE,
    WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// A hotkey bind the hook matches: its modifiers, virtual-key code, and the
/// hotkey id to emit when it fires.
#[derive(Debug, Clone, Copy)]
pub struct HotkeyBind {
    pub modifiers: Modifiers,
    pub vk: u32,
    pub id: HotkeyId,
    pub overview_action: Option<crate::overview::OverviewAction>,
}

/// Event produced by the global keyboard hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardHookEvent {
    /// A configured hotkey matched. The last field is the binding generation
    /// of the binds that matched it, which a later `rebind` supersedes.
    Hotkey(HotkeyEvent, Option<u64>, u64),
    /// A Settings recorder captured a chord.
    Recorded { modifiers: Modifiers, vk: u32 },
}

/// How long a new hook thread has to report its install result.
pub(crate) const HOOK_STARTUP_TIMEOUT: Duration = Duration::from_secs(2);
/// How long dropping a handle waits for its hook thread to stop.
const HOOK_STOP_TIMEOUT: Duration = Duration::from_millis(300);

thread_local! {
    static HOOK_THREAD_GENERATION: Cell<u64> = const { Cell::new(0) };
}

/// Make the calling hook thread's callbacks act for the owner `generation`.
pub(crate) fn bind_hook_thread(generation: u64) {
    HOOK_THREAD_GENERATION.set(generation);
}

/// Which instance of a low-level hook may touch that hook's process-global state.
///
/// A handle retires its generation before it waits for the hook thread, so a
/// replacement can claim at once and a predecessor that is still hung can no
/// longer reach the state: its callbacks fail `commit` and `run_if_current`.
/// `commit` holds the lock across the check and the Rust-only commit, so
/// neither `retire` nor `claim` can interleave with it. Never hold that lock
/// across an OS call; `run_if_current` checks immediately before one instead.
pub(crate) struct HookOwner {
    current: Mutex<u64>,
}

impl HookOwner {
    pub(crate) const fn new() -> Self {
        Self {
            current: Mutex::new(0),
        }
    }

    fn lock(&self) -> MutexGuard<'_, u64> {
        self.current.lock().unwrap_or_else(recover_poisoned_mutex)
    }

    /// Become the owner and publish its state, or return `None` if another
    /// owner is installed. `publish` runs before any callback can commit.
    pub(crate) fn claim(&self, publish: impl FnOnce()) -> Option<u64> {
        let mut current = self.lock();
        if *current != 0 {
            return None;
        }
        publish();
        let generation = crate::user_press::next_observer_generation();
        *current = generation;
        Some(generation)
    }

    /// Give up `generation` and clear its state. A generation that is no
    /// longer current leaves its replacement's state alone.
    pub(crate) fn retire(&self, generation: u64, clear: impl FnOnce()) {
        let mut current = self.lock();
        if *current == generation {
            *current = 0;
            clear();
        }
    }

    /// Run a Rust-only commit if the calling hook thread still owns the state.
    /// `commit` must not call back into this owner or block: `retire` waits for it.
    pub(crate) fn commit<R>(&self, commit: impl FnOnce() -> R) -> Option<R> {
        self.commit_for(HOOK_THREAD_GENERATION.get(), commit)
    }

    /// `commit` for a caller that is not the hook thread but knows its generation.
    pub(crate) fn commit_for<R>(&self, generation: u64, commit: impl FnOnce() -> R) -> Option<R> {
        let current = self.lock();
        (generation != 0 && *current == generation).then(commit)
    }

    pub(crate) fn is_current(&self) -> bool {
        self.commit(|| ()).is_some()
    }

    /// Run an OS effect if the calling hook thread still owns the state. The
    /// check is not held across the effect, which cannot be revoked once made.
    pub(crate) fn run_if_current(&self, effect: impl FnOnce()) -> bool {
        let current = self.is_current();
        if current {
            effect();
        }
        current
    }
}

/// Where a new hook thread reports its install result.
pub(crate) struct HookStartup(mpsc::SyncSender<Result<u32, Win32Error>>);

impl HookStartup {
    /// Returns `false` when the installer already gave up. The thread must then
    /// undo its install and exit without publishing anything.
    pub(crate) fn report(self, result: Result<u32, Win32Error>) -> bool {
        self.0.send(result).is_ok()
    }
}

/// Start a hook thread and wait a bounded time for it to report its thread id.
/// The report is a rendezvous, so a thread that reports after this returns an
/// error is told so and cancels itself.
pub(crate) fn start_hook_thread(
    name: &str,
    timeout: Duration,
    spawn: impl FnOnce(HookStartup) -> Result<JoinHandle<()>, Win32Error>,
) -> Result<(u32, JoinHandle<()>), Win32Error> {
    let (tx, rx) = mpsc::sync_channel(0);
    let thread = spawn(HookStartup(tx))?;
    match rx.recv_timeout(timeout) {
        Ok(Ok(thread_id)) => Ok((thread_id, thread)),
        Ok(Err(error)) => Err(error),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(Win32Error::HookInstallFailed(format!(
            "{name} thread did not start within {timeout:?}"
        ))),
        Err(mpsc::RecvTimeoutError::Disconnected) => Err(Win32Error::HookInstallFailed(format!(
            "{name} thread exited before it started"
        ))),
    }
}

/// Ask a hook thread to unhook, then wait up to `HOOK_STOP_TIMEOUT` for it to
/// finish. The thread is never joined: that would also wait for its
/// thread-local destructors, which are not bounded. A thread still running
/// afterwards is left behind; its owner is retired.
pub(crate) fn stop_hook_thread(thread_id: u32, thread: Option<JoinHandle<()>>) {
    unsafe {
        let _ = PostThreadMessageW(thread_id, WM_QUIT_LLHOOK_THREAD, WPARAM(0), LPARAM(0));
    }
    let Some(thread) = thread else {
        return;
    };
    let deadline = Instant::now() + HOOK_STOP_TIMEOUT;
    while !thread.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
}

static KEYBOARD_OWNER: HookOwner = HookOwner::new();
static HOOK_SENDER: std::sync::Mutex<Option<mpsc::Sender<KeyboardHookEvent>>> =
    std::sync::Mutex::new(None);

/// The binds the hook matches, with the generation that stamps whatever they
/// match. A decision reads both under one lock, so a hotkey is always stamped
/// with the generation of the binds that matched it.
struct HookBindings {
    binds: Vec<HotkeyBind>,
    generation: u64,
}

/// Advanced by every claim and every `rebind`, so no binding generation is
/// ever reused. 0 stays free for "no hook".
static NEXT_BINDING_GENERATION: AtomicU64 = AtomicU64::new(1);

impl HookBindings {
    const EMPTY: Self = Self {
        binds: Vec::new(),
        generation: 0,
    };

    fn next(binds: Vec<HotkeyBind>) -> Self {
        Self {
            binds,
            generation: NEXT_BINDING_GENERATION.fetch_add(1, Ordering::Relaxed),
        }
    }
}

static HOOK_BINDS: std::sync::Mutex<HookBindings> = std::sync::Mutex::new(HookBindings::EMPTY);
#[derive(Default)]
struct HeldKeys {
    physical: Vec<i32>,
    injected: Vec<i32>,
}

impl HeldKeys {
    fn source(&mut self, injected: bool) -> &mut Vec<i32> {
        if injected {
            &mut self.injected
        } else {
            &mut self.physical
        }
    }

    fn press(&mut self, vk: i32, injected: bool) -> bool {
        let held = self.source(injected);
        if held.contains(&vk) {
            false
        } else {
            held.push(vk);
            true
        }
    }

    fn release(&mut self, vk: i32, injected: bool) {
        self.source(injected).retain(|&key| key != vk);
    }

    fn clear(&mut self) {
        self.physical.clear();
        self.injected.clear();
    }
}

/// Track matched and unmatched keys per source. Hardware repeat is never
/// injected, so a remapper's injected press is distinct from the physical one;
/// repeats from the same source remain guarded even if modifiers change.
static HOOK_HELD: std::sync::Mutex<HeldKeys> = std::sync::Mutex::new(HeldKeys {
    physical: Vec::new(),
    injected: Vec::new(),
});
// A hotkey consumed over the overview owns its repeats until key-up, even
// if modifiers change and the next repeat would otherwise reach WM_KEYDOWN.
static HOOK_OVERVIEW_HELD: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
/// Which F13–F24 keys any bind uses as a modifier (union of `fn_mods` across
/// all binds). Keys in this mask are swallowed and tracked rather than passed
/// through, so they act purely as modifiers and never reach the foreground app.
static HOOK_FN_MOD_MASK: std::sync::Mutex<u16> = std::sync::Mutex::new(0);
/// Which masked F13–F24 modifiers are currently held. Maintained from the hook's
/// own key-down/up events (a swallowed key never updates `GetAsyncKeyState`).
pub(crate) static HOOK_FN_HELD: std::sync::Mutex<u16> = std::sync::Mutex::new(0);
/// F13–F24 keys held while Settings recording is active, including keys that
/// are not configured as normal hotkey modifiers.
pub(crate) static HOOK_RECORDING_FN_HELD: std::sync::Mutex<u16> = std::sync::Mutex::new(0);
static HOOK_RECORDING: AtomicBool = AtomicBool::new(false);
/// Recorded key whose auto-repeat remains swallowed until its key-up arrives.
static HOOK_RECORDED_PENDING: std::sync::Mutex<Option<u32>> = std::sync::Mutex::new(None);

pub(crate) fn focus_lock_held(vk: u32) -> bool {
    if vk == 0 {
        return false;
    }
    if vk == VK_LWIN as u32 {
        return unsafe { GetAsyncKeyState(VK_LWIN) < 0 || GetAsyncKeyState(VK_RWIN) < 0 };
    }
    if let Some(bit) = fn_mod_bit(vk) {
        let mask = HOOK_FN_MOD_MASK
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        if *mask & bit != 0 {
            return *HOOK_FN_HELD.lock().unwrap_or_else(recover_poisoned_mutex) & bit != 0;
        }
    }
    unsafe { GetAsyncKeyState(vk as i32) < 0 }
}

const VK_SHIFT: i32 = 0x10;
const VK_CONTROL: i32 = 0x11;
const VK_MENU: i32 = 0x12; // Alt
const VK_LWIN: i32 = 0x5B;
const VK_RWIN: i32 = 0x5C;
const VK_LSHIFT: i32 = 0xA0;
const VK_RSHIFT: i32 = 0xA1;
const VK_LCONTROL: i32 = 0xA2;
const VK_RCONTROL: i32 = 0xA3;
const VK_LMENU: i32 = 0xA4;
const VK_RMENU: i32 = 0xA5;

const VK_TAB: u32 = 0x09;
const VK_BACK: u32 = 0x08;
const VK_ESCAPE: u32 = 0x1B;
const VK_DELETE: u32 = 0x2E;
const VK_MENU_MASK: u16 = 0xE8;

fn is_modifier_vk(vk: i32) -> bool {
    matches!(
        vk,
        VK_SHIFT
            | VK_CONTROL
            | VK_MENU
            | VK_LWIN
            | VK_RWIN
            | VK_LSHIFT
            | VK_RSHIFT
            | VK_LCONTROL
            | VK_RCONTROL
            | VK_LMENU
            | VK_RMENU
    )
}

fn find_bind_where(
    binds: &[HotkeyBind],
    held: HeldModifiers,
    vk: u32,
    predicate: impl Fn(&HotkeyBind) -> bool,
) -> Option<HotkeyBind> {
    binds
        .iter()
        .filter(|b| b.vk == vk && predicate(b) && b.modifiers.matches(held))
        .max_by_key(|b| (b.modifiers.specificity(), b.modifiers.sides.bits()))
        .copied()
}

/// Find the best bind matching the held modifiers and key. Exact observed
/// chord runs first (most specific side pattern wins regardless of order). Only
/// when unmatched and both RAlt and LCtrl are held, retry after dropping ONLY
/// LCtrl and only against bindings that explicitly require RAlt, so AltGr
/// synthetic LCtrl never triggers non-RAlt bindings.
fn find_bind(binds: &[HotkeyBind], held: HeldModifiers, vk: u32) -> Option<HotkeyBind> {
    if let Some(bind) = find_bind_where(binds, held, vk, |_| true) {
        return Some(bind);
    }
    if held.ralt && held.lctrl {
        return find_bind_where(binds, held.without_lctrl(), vk, |b| {
            b.modifiers.requires_ralt()
        });
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyMsg {
    Down,
    Up,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Pass,
    SwallowOverview {
        input: crate::overview::OverviewInput,
        mask: Option<u16>,
    },
    RecordingControl,
    Swallow,
    /// `generation` and `overview_action` come from the bind that matched, read
    /// at decision time. A `rebind` before the action is routed or sent must
    /// not change what this key press does.
    SwallowHotkey {
        event: HotkeyEvent,
        emit: bool,
        mask: Option<u16>,
        generation: u64,
        overview_action: Option<crate::overview::OverviewAction>,
    },
    SwallowRecorded {
        modifiers: Modifiers,
        vk: u32,
        mask: Option<u16>,
    },
    PassRecorded {
        modifiers: Modifiers,
        vk: u32,
    },
}

// Bare Esc/Tab/Backspace/Delete must remain usable as Settings recording controls.
fn is_recording_control(vk: u32, modifiers: Modifiers) -> bool {
    modifiers == Modifiers::default() && matches!(vk, VK_ESCAPE | VK_TAB | VK_BACK | VK_DELETE)
}

/// Mask an Alt or Win focus lock with the same rules as a swallowed hotkey, so the
/// injected key never completes another chord the user is holding.
fn focus_lock_mask(vk: u32, held: bool, mut live: Modifiers) -> Option<u16> {
    if !held {
        return None;
    }
    match vk as i32 {
        VK_MENU => live.alt = true,
        VK_LWIN => live.win = true,
        _ => return None,
    }
    menu_mask(live)
}

/// Read the live modifier state and return the key that masks the focus lock
/// `vk`, if one is needed. Only queries; the caller injects it.
pub(crate) fn pending_focus_lock_mask(vk: u32) -> Option<u16> {
    if vk != VK_MENU as u32 && vk != VK_LWIN as u32 {
        return None;
    }
    let held = focus_lock_held(vk);
    let down = |key: i32| unsafe { GetAsyncKeyState(key) < 0 };
    let live = Modifiers {
        ctrl: down(VK_CONTROL),
        alt: down(VK_MENU),
        shift: down(VK_SHIFT),
        win: down(VK_LWIN) || down(VK_RWIN),
        fn_mods: 0,
        ..Default::default()
    };
    focus_lock_mask(vk, held, live)
}

pub(crate) fn mask_focus_lock(vk: u32) {
    if let Some(mask) = pending_focus_lock_mask(vk) {
        unsafe { send_menu_mask(mask) };
    }
}

/// Mask a held Win or Alt key so releasing it after a swallowed mouse chord
/// does not open the Start menu or activate a window's menu bar.
pub(crate) fn mask_modifier_key(vk: u32) {
    if vk != VK_MENU as u32 && vk != VK_LWIN as u32 {
        return;
    }
    let down = |key: i32| unsafe { GetAsyncKeyState(key) < 0 };
    let live = Modifiers {
        ctrl: down(VK_CONTROL),
        alt: down(VK_MENU),
        shift: down(VK_SHIFT),
        win: down(VK_LWIN) || down(VK_RWIN),
        fn_mods: 0,
        ..Default::default()
    };
    if let Some(mask) = focus_lock_mask(vk, true, live) {
        unsafe { send_menu_mask(mask) };
    }
}

fn menu_mask_flags(ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<u16> {
    if win && !ctrl && !alt && !shift {
        Some(VK_CONTROL as u16)
    } else if alt && !ctrl {
        Some(VK_MENU_MASK)
    } else {
        None
    }
}

fn menu_mask(modifiers: Modifiers) -> Option<u16> {
    menu_mask_flags(
        modifiers.ctrl,
        modifiers.alt,
        modifiers.shift,
        modifiers.win,
    )
}

fn menu_mask_for_held(held: HeldModifiers) -> Option<u16> {
    menu_mask_flags(
        held.lctrl || held.rctrl,
        held.lalt || held.ralt,
        held.lshift || held.rshift,
        held.lwin || held.rwin,
    )
}

#[allow(clippy::too_many_arguments)]
fn decide(
    msg: KeyMsg,
    vk: u32,
    held: HeldModifiers,
    recording: bool,
    bindings: &HookBindings,
    fn_mask: u16,
    fn_held: u16,
    recording_fn_held: u16,
    is_new_press: bool,
    pending_recorded_vk: Option<u32>,
) -> Action {
    if msg == KeyMsg::Up {
        if pending_recorded_vk == Some(vk) {
            return Action::Pass;
        }
        if recording && fn_mod_bit(vk).is_some_and(|bit| recording_fn_held & bit != 0) {
            return Action::PassRecorded {
                modifiers: Modifiers::default(),
                vk,
            };
        }
        return if fn_mod_bit(vk).is_some_and(|bit| fn_held & bit != 0) {
            Action::Swallow
        } else {
            Action::Pass
        };
    }

    if msg != KeyMsg::Down {
        return Action::Pass;
    }

    if is_modifier_vk(vk as i32) {
        return Action::Pass;
    }

    if pending_recorded_vk == Some(vk) {
        return Action::Swallow;
    }

    if recording {
        if fn_mod_bit(vk).is_some() {
            return Action::Swallow;
        }
        let generic = held.to_generic_modifiers();
        if is_recording_control(vk, generic) {
            return Action::RecordingControl;
        }
        return if is_new_press && crate::format_hotkey(generic, vk).is_some() {
            Action::SwallowRecorded {
                modifiers: generic,
                vk,
                mask: menu_mask_for_held(held),
            }
        } else {
            Action::Swallow
        };
    }

    if fn_mod_bit(vk).is_some_and(|bit| fn_mask & bit != 0) {
        return Action::Swallow;
    }

    // A rebind can end a held F-key's modifier role. Its press was swallowed and
    // so is its release, so its repeats are too: the app must never see a down
    // without its up.
    if !is_new_press && fn_mod_bit(vk).is_some_and(|bit| fn_held & bit != 0) {
        return Action::Swallow;
    }

    if let Some(bind) = find_bind(&bindings.binds, held, vk) {
        return Action::SwallowHotkey {
            event: HotkeyEvent { id: bind.id },
            emit: is_new_press,
            mask: if is_new_press {
                menu_mask_for_held(held)
            } else {
                None
            },
            generation: bindings.generation,
            overview_action: bind.overview_action,
        };
    }

    Action::Pass
}

fn retain_overview_press(
    msg: KeyMsg,
    vk: u32,
    action: Action,
    overview_visible: bool,
    owned_keys: &mut Vec<u32>,
) -> Action {
    if !overview_visible {
        owned_keys.clear();
    }
    if msg == KeyMsg::Up {
        owned_keys.retain(|&key| key != vk);
    } else if msg == KeyMsg::Down {
        if owned_keys.contains(&vk) {
            return Action::Swallow;
        }
        if overview_visible
            && matches!(
                action,
                Action::SwallowHotkey { .. }
                    | Action::SwallowOverview {
                        input: crate::overview::OverviewInput::Action(..),
                        ..
                    }
            )
        {
            owned_keys.push(vk);
        }
    }
    action
}

pub(crate) fn clear_overview_press_ownership() {
    HOOK_OVERVIEW_HELD
        .lock()
        .unwrap_or_else(recover_poisoned_mutex)
        .clear();
}

fn route_overview_action(
    native_key_down: bool,
    vk: u32,
    action: Action,
    overview_active: bool,
) -> Action {
    use crate::overview::OverviewInput;

    if !overview_active {
        return action;
    }
    match action {
        Action::SwallowHotkey {
            emit: true,
            mask,
            generation,
            overview_action: Some(overview_action),
            ..
        } => {
            return Action::SwallowOverview {
                input: OverviewInput::Action(overview_action, generation),
                mask,
            };
        }
        Action::Pass
            if native_key_down && matches!(vk, 0x1B | 0x0D | 0x25..=0x28 | 0x31..=0x39) =>
        {
            return Action::SwallowOverview {
                input: OverviewInput::Key(vk as u16),
                mask: None,
            };
        }
        _ => {}
    }
    action
}

/// Set whether the installed hook captures a single Settings recorder chord.
pub fn set_recording(enabled: bool) {
    HOOK_RECORDING.store(enabled, Ordering::SeqCst);
    if !enabled {
        let mut held = HOOK_RECORDING_FN_HELD
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        *held = 0;
        let mut pending = HOOK_RECORDED_PENDING
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        *pending = None;
    }
}

/// Handle for the keyboard hook. Dropping it signals the dedicated thread to
/// unhook and exit, then clears the global state.
pub struct KeyboardHookHandle {
    thread_id: u32,
    generation: u64,
    binding_generation: u64,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl KeyboardHookHandle {
    /// The binding generation the install published. `rebind` returns the
    /// later ones.
    pub fn initial_binding_generation(&self) -> u64 {
        self.binding_generation
    }

    /// Replace the running hook's binds in place and return their new binding
    /// generation, or `None` if this handle no longer owns the hook, in which
    /// case nothing changed and the caller must install a new hook.
    ///
    /// Nothing else changes: held keys, overview press ownership, held
    /// F13-F24 modifiers, recording state and the event channel follow the
    /// physical keyboard, not the binds. Reinstalling resets them and loses any
    /// key release that lands between the old hook and the new one. A hotkey
    /// decided before this call keeps the generation it was stamped with.
    pub fn rebind(&self, binds: Vec<HotkeyBind>) -> Option<u64> {
        KEYBOARD_OWNER.commit_for(self.generation, || publish_bindings(binds))
    }
}

impl Drop for KeyboardHookHandle {
    fn drop(&mut self) {
        retire_keyboard_owner(self.generation);
        stop_hook_thread(self.thread_id, self.thread.take());
        tracing::debug!("Keyboard hook stopped");
    }
}

pub(crate) fn reset_focus_lock_state() {
    *HOOK_FN_HELD.lock().unwrap_or_else(recover_poisoned_mutex) = 0;
    *HOOK_RECORDING_FN_HELD
        .lock()
        .unwrap_or_else(recover_poisoned_mutex) = 0;
}

fn reset_held_keys() {
    HOOK_HELD
        .lock()
        .unwrap_or_else(recover_poisoned_mutex)
        .clear();
    reset_focus_lock_state();
    *HOOK_RECORDED_PENDING
        .lock()
        .unwrap_or_else(recover_poisoned_mutex) = None;
    HOOK_OVERVIEW_HELD
        .lock()
        .unwrap_or_else(recover_poisoned_mutex)
        .clear();
    HOOK_RECORDING.store(false, Ordering::SeqCst);
}

/// The binding generation of the binds the hook matches now, 0 when no hook is
/// installed. A mapped overview action decided under another generation is
/// stale: a `rebind` has replaced the binds that produced it.
pub(crate) fn current_binding_generation() -> u64 {
    HOOK_BINDS
        .lock()
        .unwrap_or_else(recover_poisoned_mutex)
        .generation
}

/// Replace the binds and the F13-F24 modifier mask they imply, and return the
/// binding generation that now stamps what they match. Rust-only: callers hold
/// the owner lock.
fn publish_bindings(binds: Vec<HotkeyBind>) -> u64 {
    let fn_mod_mask = binds
        .iter()
        .fold(0u16, |mask, b| mask | b.modifiers.fn_mods);
    let bindings = HookBindings::next(binds);
    let generation = bindings.generation;
    *HOOK_BINDS.lock().unwrap_or_else(recover_poisoned_mutex) = bindings;
    *HOOK_FN_MOD_MASK
        .lock()
        .unwrap_or_else(recover_poisoned_mutex) = fn_mod_mask;
    generation
}

/// Become the keyboard hook's owner with a fresh state, or `None` if a hook is
/// already installed. Returns the owner generation and the binding generation.
fn claim_keyboard_owner(
    binds: Vec<HotkeyBind>,
    sender: mpsc::Sender<KeyboardHookEvent>,
) -> Option<(u64, u64)> {
    let mut binding_generation = 0;
    KEYBOARD_OWNER
        .claim(|| {
            *HOOK_SENDER.lock().unwrap_or_else(recover_poisoned_mutex) = Some(sender);
            binding_generation = publish_bindings(binds);
            reset_held_keys();
        })
        .map(|owner| (owner, binding_generation))
}

fn clear_keyboard_state() {
    *HOOK_SENDER.lock().unwrap_or_else(recover_poisoned_mutex) = None;
    *HOOK_BINDS.lock().unwrap_or_else(recover_poisoned_mutex) = HookBindings::EMPTY;
    *HOOK_FN_MOD_MASK
        .lock()
        .unwrap_or_else(recover_poisoned_mutex) = 0;
    reset_held_keys();
}

/// Give up the keyboard hook's ownership and its observer together. The
/// observer is published and cleared only under the owner lock, so a hook that
/// retires while its install is still starting can never leave one published.
fn retire_keyboard_owner(generation: u64) {
    KEYBOARD_OWNER.retire(generation, || {
        crate::user_press::set_keyboard_observer_installed(generation, false);
        clear_keyboard_state();
    });
}

/// Install the keyboard hook for the given binds. Spawns a dedicated thread
/// with a message pump (required for `WH_KEYBOARD_LL`). Returns a handle that
/// must be kept alive and a receiver for hotkey and recorder events.
pub fn install_keyboard_hook(
    binds: Vec<HotkeyBind>,
) -> Result<(KeyboardHookHandle, mpsc::Receiver<KeyboardHookEvent>), Win32Error> {
    install_keyboard_hook_with(binds, HOOK_STARTUP_TIMEOUT, spawn_keyboard_hook_thread)
}

fn install_keyboard_hook_with(
    binds: Vec<HotkeyBind>,
    startup_timeout: Duration,
    spawn: impl FnOnce(u64, HookStartup) -> Result<JoinHandle<()>, Win32Error>,
) -> Result<(KeyboardHookHandle, mpsc::Receiver<KeyboardHookEvent>), Win32Error> {
    let count = binds.len();
    let (tx, rx) = mpsc::channel();
    let (generation, binding_generation) = claim_keyboard_owner(binds, tx).ok_or_else(|| {
        Win32Error::HookInstallFailed(
            "Keyboard hook already installed - drop existing handle first".to_string(),
        )
    })?;
    let (thread_id, thread) = start_hook_thread("Keyboard hook", startup_timeout, |startup| {
        spawn(generation, startup)
    })
    .inspect_err(|_| retire_keyboard_owner(generation))?;
    // The pump may already have exited and retired this owner; publishing then
    // would leave an observer for a hook that no longer exists.
    if KEYBOARD_OWNER
        .commit_for(generation, || {
            crate::user_press::set_keyboard_observer_installed(generation, true)
        })
        .is_none()
    {
        return Err(Win32Error::HookInstallFailed(
            "Keyboard hook thread stopped during startup".to_string(),
        ));
    }

    tracing::info!("Keyboard hook installed ({} hotkeys)", count);

    Ok((
        KeyboardHookHandle {
            thread_id,
            generation,
            binding_generation,
            thread: Some(thread),
        },
        rx,
    ))
}

fn spawn_keyboard_hook_thread(
    generation: u64,
    startup: HookStartup,
) -> Result<JoinHandle<()>, Win32Error> {
    std::thread::Builder::new()
        .name("hotkey-hook".into())
        .spawn(move || unsafe {
            bind_hook_thread(generation);
            let thread_id = GetCurrentThreadId();

            // Ensure the message queue exists before signalling init.
            let mut msg = MSG::default();
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);

            let hook = match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_ll_hook_proc), None, 0)
            {
                Ok(h) => h,
                Err(e) => {
                    startup.report(Err(Win32Error::HookInstallFailed(format!(
                        "SetWindowsHookExW for keyboard hook failed: {}",
                        e
                    ))));
                    return;
                }
            };

            if !startup.report(Ok(thread_id)) {
                let _ = UnhookWindowsHookEx(hook);
                return;
            }

            // Message pump — required for WH_KEYBOARD_LL callbacks.
            loop {
                let ret = GetMessageW(&mut msg, None, 0, 0).0;
                if ret <= 0 {
                    break;
                }
                if msg.message == WM_QUIT_LLHOOK_THREAD {
                    break;
                }
                let _ = DispatchMessageW(&msg);
            }

            retire_keyboard_owner(generation);
            let _ = UnhookWindowsHookEx(hook);
        })
        .map_err(|e| {
            Win32Error::HookInstallFailed(format!("Failed to spawn hotkey hook thread: {}", e))
        })
}

/// Low-level keyboard hook callback. Wrapped in `catch_unwind` so a panic can't
/// unwind across the FFI boundary.
unsafe extern "system" fn keyboard_ll_hook_proc(
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        keyboard_ll_hook_inner(ncode, wparam, lparam)
    }));
    match result {
        Ok(r) => r,
        Err(_) => {
            tracing::error!("Panic in keyboard_ll_hook_proc");
            CallNextHookEx(None, ncode, wparam, lparam)
        }
    }
}

unsafe fn keyboard_ll_hook_inner(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode < 0 {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }

    let msg = match wparam.0 as u32 {
        WM_KEYDOWN | WM_SYSKEYDOWN => KeyMsg::Down,
        WM_KEYUP | WM_SYSKEYUP => KeyMsg::Up,
        _ => KeyMsg::Other,
    };
    let foreground = (msg == KeyMsg::Down)
        .then(crate::get_foreground_window)
        .flatten();
    if !KEYBOARD_OWNER.is_current() {
        return CallNextHookEx(None, ncode, wparam, lparam);
    }
    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    // Only decides whether stale overview press ownership is dropped. Routing
    // looks the overview up again once matching is done.
    let overview_open_at_match = crate::overview::input_target().is_some();
    let held = if msg == KeyMsg::Down {
        HeldModifiers {
            lctrl: GetAsyncKeyState(VK_LCONTROL) < 0,
            rctrl: GetAsyncKeyState(VK_RCONTROL) < 0,
            lalt: GetAsyncKeyState(VK_LMENU) < 0,
            ralt: GetAsyncKeyState(VK_RMENU) < 0,
            lshift: GetAsyncKeyState(VK_LSHIFT) < 0,
            rshift: GetAsyncKeyState(VK_RSHIFT) < 0,
            lwin: GetAsyncKeyState(VK_LWIN) < 0,
            rwin: GetAsyncKeyState(VK_RWIN) < 0,
            fn_mods: 0,
        }
    } else {
        HeldModifiers::default()
    };
    let mut overview_target = None;
    let routed = decide_key_if_owner(msg, kb, held, overview_open_at_match).and_then(|matched| {
        route_key_if_owner(
            msg,
            kb.vkCode,
            wparam.0 as u32 == WM_KEYDOWN,
            matched,
            || {
                overview_target = crate::overview::input_target();
                overview_target.is_some()
            },
        )
    });
    match routed {
        Some(action) => {
            // Logging can block on I/O, so never under the owner lock `retire` waits for.
            if matches!(action, Action::SwallowHotkey { emit: false, .. }) {
                tracing::debug!(
                    vk = format_args!("{:#x}", kb.vkCode),
                    source = if kb.flags.contains(LLKHF_INJECTED) {
                        "injected"
                    } else {
                        "physical"
                    },
                    "Hotkey dropped as repeat"
                );
            }
            apply_action(action, foreground, overview_target, ncode, wparam, lparam)
        }
        None => CallNextHookEx(None, ncode, wparam, lparam),
    }
}

/// Match one key event and commit its held-key state, but only while this hook
/// thread still owns that state. `overview_open` is the overview as it was when
/// matching began. `None` means the hook was replaced and the key must pass
/// untouched.
fn decide_key_if_owner(
    msg: KeyMsg,
    kb: &KBDLLHOOKSTRUCT,
    held: HeldModifiers,
    overview_open: bool,
) -> Option<Action> {
    KEYBOARD_OWNER.commit(|| decide_key(msg, kb, held, overview_open))
}

fn decide_key(
    msg: KeyMsg,
    kb: &KBDLLHOOKSTRUCT,
    held: HeldModifiers,
    overview_open: bool,
) -> Action {
    let recording = HOOK_RECORDING.load(Ordering::SeqCst);
    if !overview_open {
        clear_overview_press_ownership();
    }
    match msg {
        KeyMsg::Up => decide_key_up(kb, recording),
        KeyMsg::Down => decide_key_down(kb, recording, held),
        KeyMsg::Other => Action::Pass,
    }
}

/// Route a matched `action` through the overview as it is now, not as it was
/// when matching began: a hotkey whose overview closed meanwhile must still
/// emit, and one whose overview opened meanwhile must route to it. The lookup
/// is an OS call, so it runs before the owner lock, and the owner is checked
/// again under that lock before overview press ownership changes.
fn route_key_if_owner(
    msg: KeyMsg,
    vk: u32,
    native_key_down: bool,
    action: Action,
    overview_open: impl FnOnce() -> bool,
) -> Option<Action> {
    if msg == KeyMsg::Other {
        return Some(action);
    }
    let overview_open = overview_open();
    KEYBOARD_OWNER.commit(|| route_key(msg, vk, native_key_down, action, overview_open))
}

fn route_key(
    msg: KeyMsg,
    vk: u32,
    native_key_down: bool,
    action: Action,
    overview_open: bool,
) -> Action {
    let overview_active = overview_open && !HOOK_RECORDING.load(Ordering::SeqCst);
    let action = route_overview_action(native_key_down, vk, action, overview_active);
    retain_overview_press(
        msg,
        vk,
        action,
        overview_active,
        &mut HOOK_OVERVIEW_HELD
            .lock()
            .unwrap_or_else(recover_poisoned_mutex),
    )
}

fn decide_key_up(kb: &KBDLLHOOKSTRUCT, recording: bool) -> Action {
    let vk = kb.vkCode;
    let fn_held = *HOOK_FN_HELD.lock().unwrap_or_else(recover_poisoned_mutex);
    let recording_fn_held = *HOOK_RECORDING_FN_HELD
        .lock()
        .unwrap_or_else(recover_poisoned_mutex);
    let pending_recorded_vk = *HOOK_RECORDED_PENDING
        .lock()
        .unwrap_or_else(recover_poisoned_mutex);
    let action = decide(
        KeyMsg::Up,
        vk,
        HeldModifiers::default(),
        recording,
        &HookBindings::EMPTY,
        0,
        fn_held,
        recording_fn_held,
        false,
        pending_recorded_vk,
    );
    if pending_recorded_vk == Some(vk) {
        let mut pending = HOOK_RECORDED_PENDING
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        *pending = None;
    }
    if let Some(bit) = fn_mod_bit(vk) {
        let mut held = HOOK_FN_HELD.lock().unwrap_or_else(recover_poisoned_mutex);
        *held &= !bit;
        drop(held);
        let mut recording_held = HOOK_RECORDING_FN_HELD
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        *recording_held &= !bit;
    }
    let mut held = HOOK_HELD.lock().unwrap_or_else(recover_poisoned_mutex);
    held.release(vk as i32, kb.flags.contains(LLKHF_INJECTED));
    action
}

fn decide_key_down(kb: &KBDLLHOOKSTRUCT, recording: bool, mut held: HeldModifiers) -> Action {
    let vk = kb.vkCode;
    let injected = kb.flags.contains(LLKHF_INJECTED);
    let fn_mask = *HOOK_FN_MOD_MASK
        .lock()
        .unwrap_or_else(recover_poisoned_mutex);
    let acts_as_fn_modifier = fn_mod_bit(vk).is_some_and(|bit| recording || fn_mask & bit != 0);
    // A held F13-F24 modifier is tracked too, though it never counts as a press:
    // if a `rebind` turns it into a trigger, its repeat must not be a new press.
    let is_new_press = !is_modifier_vk(vk as i32)
        && HOOK_HELD
            .lock()
            .unwrap_or_else(recover_poisoned_mutex)
            .press(vk as i32, injected)
        && !acts_as_fn_modifier;

    if is_new_press && kb.dwExtraInfo != crate::user_press::SELF_INJECTED_INPUT_TAG {
        crate::user_press::record_user_press();
    }

    if recording && fn_mod_bit(vk).is_some() {
        let bit = fn_mod_bit(vk).unwrap();
        let mut recording_held = HOOK_RECORDING_FN_HELD
            .lock()
            .unwrap_or_else(recover_poisoned_mutex);
        *recording_held |= bit;
        drop(recording_held);
        if fn_mask & bit != 0 {
            let mut fn_held = HOOK_FN_HELD.lock().unwrap_or_else(recover_poisoned_mutex);
            *fn_held |= bit;
        }
    } else if !recording && fn_mod_bit(vk).is_some_and(|bit| fn_mask & bit != 0) {
        let bit = fn_mod_bit(vk).unwrap();
        let mut fn_held = HOOK_FN_HELD.lock().unwrap_or_else(recover_poisoned_mutex);
        *fn_held |= bit;
    }

    let fn_held = *HOOK_FN_HELD.lock().unwrap_or_else(recover_poisoned_mutex);
    let recording_fn_held = *HOOK_RECORDING_FN_HELD
        .lock()
        .unwrap_or_else(recover_poisoned_mutex);
    held.fn_mods = fn_held | recording_fn_held;
    let bindings = HOOK_BINDS.lock().unwrap_or_else(recover_poisoned_mutex);
    let pending_recorded_vk = *HOOK_RECORDED_PENDING
        .lock()
        .unwrap_or_else(recover_poisoned_mutex);
    let action = decide(
        KeyMsg::Down,
        vk,
        held,
        recording,
        &bindings,
        fn_mask,
        fn_held,
        recording_fn_held,
        is_new_press,
        pending_recorded_vk,
    );
    drop(bindings);
    action
}

/// Commit the Rust-only effects of `action` (events to the receiver, recorder
/// state), but only while this hook thread still owns that state. `false`
/// means the hook was replaced: the key must pass and nothing may be sent.
fn commit_action_if_owner(action: Action, foreground: Option<u64>) -> bool {
    KEYBOARD_OWNER
        .commit(|| match action {
            Action::SwallowHotkey {
                event,
                emit: true,
                generation,
                ..
            } => send_event(KeyboardHookEvent::Hotkey(event, foreground, generation)),
            Action::SwallowRecorded { modifiers, vk, .. } => {
                send_event(KeyboardHookEvent::Recorded { modifiers, vk });
                // One-shot capture closes the swallow window before JS posts its stop event.
                set_recording(false);
                *HOOK_RECORDED_PENDING
                    .lock()
                    .unwrap_or_else(recover_poisoned_mutex) = Some(vk);
            }
            Action::PassRecorded { modifiers, vk } => {
                send_event(KeyboardHookEvent::Recorded { modifiers, vk });
                set_recording(false);
            }
            _ => {}
        })
        .is_some()
}

/// What a hook callback returns for a key once its action is decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    Chain,
    Swallow,
}

/// Commit `action` and run its OS effects through `post_overview` and
/// `send_mask`, but only while this hook thread still owns the hook. A replaced
/// hook chains the key and sends nothing.
fn resolve_action(
    action: Action,
    foreground: Option<u64>,
    post_overview: impl FnOnce(crate::overview::OverviewInput),
    send_mask: impl FnOnce(u16),
) -> Verdict {
    if commit_action_if_owner(action, foreground) {
        perform_action(action, post_overview, send_mask)
    } else {
        Verdict::Chain
    }
}

/// The OS effects of an already committed `action`. Each is checked against the
/// owner just before it runs. A key whose overview post was skipped chains: an
/// effect that never happened must not be swallowed.
fn perform_action(
    action: Action,
    post_overview: impl FnOnce(crate::overview::OverviewInput),
    send_mask: impl FnOnce(u16),
) -> Verdict {
    match action {
        Action::SwallowOverview { input, mask } => {
            if !KEYBOARD_OWNER.run_if_current(|| post_overview(input)) {
                return Verdict::Chain;
            }
            send_mask_if_current(mask, send_mask);
            Verdict::Swallow
        }
        Action::Pass | Action::RecordingControl | Action::PassRecorded { .. } => Verdict::Chain,
        Action::Swallow => Verdict::Swallow,
        Action::SwallowHotkey { mask, .. } | Action::SwallowRecorded { mask, .. } => {
            send_mask_if_current(mask, send_mask);
            Verdict::Swallow
        }
    }
}

fn send_mask_if_current(mask: Option<u16>, send_mask: impl FnOnce(u16)) {
    if let Some(vk) = mask {
        KEYBOARD_OWNER.run_if_current(|| send_mask(vk));
    }
}

unsafe fn apply_action(
    action: Action,
    foreground: Option<u64>,
    overview_target: Option<crate::overview::OverviewInputTarget>,
    ncode: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let verdict = resolve_action(
        action,
        foreground,
        |input| {
            if let Some(target) = overview_target {
                crate::overview::post_input(target, input);
            }
        },
        |vk| send_menu_mask(vk),
    );
    match verdict {
        Verdict::Chain => CallNextHookEx(None, ncode, wparam, lparam),
        Verdict::Swallow => LRESULT(1),
    }
}

fn send_event(event: KeyboardHookEvent) {
    let sender = HOOK_SENDER.lock().unwrap_or_else(recover_poisoned_mutex);
    if let Some(sender) = sender.as_ref() {
        let _ = sender.send(event);
    }
}

/// Tap a key after swallowing a bind: Ctrl masks bare Win so Start stays closed,
/// and the unassigned VK 0xE8 masks bare Alt so the app's menu bar stays inactive.
/// Alt uses an unused key rather than Ctrl because Ctrl+Alt acts as AltGr on some layouts.
pub(crate) unsafe fn send_menu_mask(vk: u16) {
    let key = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: crate::user_press::SELF_INJECTED_INPUT_TAG,
            },
        },
    };
    let inputs = [key(Default::default()), key(KEYEVENTF_KEYUP)];
    SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
}

#[cfg(test)]
pub(crate) static HOOK_STATE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Bounds every blocking wait in the ownership tests.
#[cfg(test)]
pub(crate) const HOOK_TEST_WAIT: Duration = Duration::from_secs(5);

/// Stand-in for a hook thread: binds its owner generation like the real ones,
/// reports a started hook (thread id 0, which `stop_hook_thread` cannot post
/// to), then runs `callbacks`. No OS hook is installed.
#[cfg(test)]
pub(crate) fn fake_hook_thread(
    generation: u64,
    startup: HookStartup,
    callbacks: impl FnOnce() + Send + 'static,
) -> Result<JoinHandle<()>, Win32Error> {
    Ok(std::thread::spawn(move || {
        bind_hook_thread(generation);
        if startup.report(Ok(0)) {
            callbacks();
        }
    }))
}

/// Makes the calling test thread act as the hook thread of `generation`.
#[cfg(test)]
pub(crate) struct BoundThread;

#[cfg(test)]
impl BoundThread {
    pub(crate) fn new(generation: u64) -> Self {
        bind_hook_thread(generation);
        Self
    }
}

#[cfg(test)]
impl Drop for BoundThread {
    fn drop(&mut self) {
        bind_hook_thread(0);
    }
}

/// An installed hook with no OS hook behind it, for tests that need a live
/// binding generation. Hold `HOOK_STATE_TEST_LOCK` while it exists.
#[cfg(test)]
pub(crate) fn install_idle_hook(
    binds: Vec<HotkeyBind>,
) -> Result<(KeyboardHookHandle, mpsc::Receiver<KeyboardHookEvent>), Win32Error> {
    install_keyboard_hook_with(binds, HOOK_TEST_WAIT, |generation, startup| {
        fake_hook_thread(generation, startup, || {})
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_WAIT: Duration = HOOK_TEST_WAIT;

    fn ctrl_alt() -> Modifiers {
        Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        }
    }

    /// Owns the keyboard hook state on the calling thread, as a hook thread does.
    struct OwnedHook {
        generation: u64,
        _bound: BoundThread,
    }

    impl OwnedHook {
        fn claim() -> Self {
            let (sender, _receiver) = mpsc::channel();
            let (generation, _) =
                claim_keyboard_owner(Vec::new(), sender).expect("keyboard hook slot is free");
            Self {
                generation,
                _bound: BoundThread::new(generation),
            }
        }
    }

    /// Swap the binds the claimed hook matches, keeping its binding generation.
    fn set_binds(binds: Vec<HotkeyBind>) {
        HOOK_BINDS.lock().unwrap().binds = binds;
    }

    fn binding_generation() -> u64 {
        HOOK_BINDS.lock().unwrap().generation
    }

    impl Drop for OwnedHook {
        fn drop(&mut self) {
            retire_keyboard_owner(self.generation);
        }
    }

    /// A replacement hook installed while its predecessor's thread is still
    /// hung inside a callback that has not yet reached its owner check.
    struct ReplacedOwner<T> {
        replacement: KeyboardHookHandle,
        events: mpsc::Receiver<KeyboardHookEvent>,
        resume: mpsc::Sender<()>,
        stale: mpsc::Receiver<T>,
    }

    impl<T> ReplacedOwner<T> {
        /// Let the hung predecessor run `stale_callback` now and return its result.
        fn resume_predecessor(&self) -> T {
            self.resume.send(()).unwrap();
            self.stale.recv_timeout(TEST_WAIT).unwrap()
        }
    }

    /// Drop a hook whose thread never stops, which gives up on the thread after
    /// the bounded stop wait, then install a replacement.
    fn replace_hung_owner<T: Send + 'static>(
        replacement_binds: Vec<HotkeyBind>,
        stale_callback: impl FnOnce() -> T + Send + 'static,
    ) -> ReplacedOwner<T> {
        let (resume, resume_rx) = mpsc::channel();
        let (finished_tx, stale) = mpsc::channel();
        let (hung, _events) =
            install_keyboard_hook_with(Vec::new(), TEST_WAIT, |generation, startup| {
                fake_hook_thread(generation, startup, move || {
                    let _ = resume_rx.recv_timeout(TEST_WAIT);
                    let _ = finished_tx.send(stale_callback());
                })
            })
            .unwrap();
        drop(hung);
        let (replacement, events) = install_idle_hook(replacement_binds).unwrap();
        ReplacedOwner {
            replacement,
            events,
            resume,
            stale,
        }
    }

    fn self_injected_key(vk: u32) -> KBDLLHOOKSTRUCT {
        let mut key = test_key(vk, false);
        key.dwExtraInfo = crate::user_press::SELF_INJECTED_INPUT_TAG;
        key
    }

    #[test]
    fn hook_owner_admits_only_the_threads_of_its_current_generation() {
        fn on_hook_thread<R: Send>(generation: u64, f: impl FnOnce() -> R + Send) -> R {
            std::thread::scope(|scope| {
                scope
                    .spawn(move || {
                        bind_hook_thread(generation);
                        f()
                    })
                    .join()
                    .unwrap()
            })
        }

        let owner = HookOwner::new();
        let probe = |generation| {
            on_hook_thread(generation, || {
                let effect_ran = AtomicBool::new(false);
                (
                    owner.commit(|| ()).is_some(),
                    owner.run_if_current(|| effect_ran.store(true, Ordering::SeqCst)),
                    effect_ran.load(Ordering::SeqCst),
                )
            })
        };
        let first = owner.claim(|| ()).unwrap();
        assert_eq!(probe(first), (true, true, true));
        assert_eq!(
            probe(0),
            (false, false, false),
            "unbound threads own nothing"
        );
        assert_eq!(probe(first + 1000), (false, false, false));

        let mut cleared = false;
        owner.retire(first, || cleared = true);
        assert!(cleared);
        assert_eq!(
            probe(first),
            (false, false, false),
            "a retired owner is inert"
        );

        let second = owner.claim(|| ()).unwrap();
        assert_ne!(second, first);
        assert_eq!(
            probe(first),
            (false, false, false),
            "a replacement does not revive its predecessor"
        );
        assert_eq!(probe(second), (true, true, true));
    }

    #[test]
    fn timed_out_keyboard_owner_cannot_mark_replacement_press_as_repeat() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let modifiers = ctrl_alt();
        let replacement_bind = bind(modifiers, 0x48);
        let replaced = replace_hung_owner(vec![replacement_bind], move || {
            decide_key_if_owner(
                KeyMsg::Down,
                &self_injected_key(0x48),
                held_from(modifiers),
                false,
            )
        });

        let stale = replaced.resume_predecessor();
        let _bound = BoundThread::new(replaced.replacement.generation);
        let first_press = decide_key_if_owner(
            KeyMsg::Down,
            &self_injected_key(0x48),
            held_from(modifiers),
            false,
        );

        assert_eq!(
            stale, None,
            "a replaced hook must let the key pass untouched"
        );
        assert_eq!(
            first_press,
            Some(Action::SwallowHotkey {
                event: HotkeyEvent {
                    id: replacement_bind.id,
                },
                emit: true,
                mask: None,
                generation: replaced.replacement.initial_binding_generation(),
                overview_action: None,
            }),
            "a stale key-down must not consume the replacement's first press"
        );
    }

    fn hotkey_action() -> Action {
        Action::SwallowHotkey {
            event: HotkeyEvent { id: 7 },
            emit: true,
            mask: Some(VK_MENU_MASK),
            generation: 5,
            overview_action: None,
        }
    }

    fn recorded_action() -> Action {
        Action::SwallowRecorded {
            modifiers: Modifiers::default(),
            vk: 0x48,
            mask: Some(VK_CONTROL as u16),
        }
    }

    fn overview_action() -> Action {
        Action::SwallowOverview {
            input: crate::overview::OverviewInput::Key(0x0D),
            mask: Some(VK_CONTROL as u16),
        }
    }

    /// The verdict for `action` and how many OS effects (overview post, mask)
    /// it ran, without making any live call.
    fn resolve_counting_effects(action: Action) -> (Verdict, usize) {
        let effects = std::sync::atomic::AtomicUsize::new(0);
        let verdict = resolve_action(
            action,
            Some(123),
            |_| {
                effects.fetch_add(1, Ordering::SeqCst);
            },
            |_| {
                effects.fetch_add(1, Ordering::SeqCst);
            },
        );
        (verdict, effects.load(Ordering::SeqCst))
    }

    #[test]
    fn timed_out_keyboard_owner_cannot_send_swallow_or_end_replacement_recording() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let replaced = replace_hung_owner(Vec::new(), || {
            [
                hotkey_action(),
                recorded_action(),
                overview_action(),
                Action::Swallow,
            ]
            .map(resolve_counting_effects)
        });
        set_recording(true);

        let stale = replaced.resume_predecessor();
        let replacement_recording = HOOK_RECORDING.load(Ordering::SeqCst);
        let replacement_pending = *HOOK_RECORDED_PENDING.lock().unwrap();
        let stale_events = replaced.events.try_recv();
        let _bound = BoundThread::new(replaced.replacement.generation);
        let replacement = [hotkey_action(), overview_action()].map(resolve_counting_effects);

        assert_eq!(
            stale,
            [(Verdict::Chain, 0); 4],
            "a replaced hook chains every key and runs no effect"
        );
        assert!(
            stale_events.is_err(),
            "a replaced hook must not send events"
        );
        assert!(
            replacement_recording && replacement_pending.is_none(),
            "a stale recorded chord must not end the replacement's recording"
        );
        assert_eq!(
            replacement,
            [(Verdict::Swallow, 1), (Verdict::Swallow, 2)],
            "the replacement swallows and masks its own keys"
        );
        assert!(matches!(
            replaced.events.try_recv(),
            Ok(KeyboardHookEvent::Hotkey(
                HotkeyEvent { id: 7 },
                Some(123),
                5
            ))
        ));
    }

    #[test]
    fn hook_retired_after_its_commit_chains_overview_input_and_sends_no_mask() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();

        // Retired between the commit and the overview post: the input never
        // reached the overview, so the key must not be swallowed.
        let owner = OwnedHook::claim();
        assert!(commit_action_if_owner(overview_action(), None));
        retire_keyboard_owner(owner.generation);
        let effects = std::sync::atomic::AtomicUsize::new(0);
        let skipped_post = perform_action(
            overview_action(),
            |_| {
                effects.fetch_add(1, Ordering::SeqCst);
            },
            |_| {
                effects.fetch_add(1, Ordering::SeqCst);
            },
        );
        let skipped_effects = effects.load(Ordering::SeqCst);

        // Retired while posting: the post happened and is not revocable, but
        // the mask that follows it is not sent.
        let owner = OwnedHook::claim();
        assert!(commit_action_if_owner(overview_action(), None));
        let masks = std::sync::atomic::AtomicUsize::new(0);
        let retired_in_post = perform_action(
            overview_action(),
            |_| retire_keyboard_owner(owner.generation),
            |_| {
                masks.fetch_add(1, Ordering::SeqCst);
            },
        );

        assert_eq!((skipped_post, skipped_effects), (Verdict::Chain, 0));
        assert_eq!(retired_in_post, Verdict::Swallow);
        assert_eq!(masks.load(Ordering::SeqCst), 0);
    }

    fn overview_mapped_bind(modifiers: Modifiers) -> (HotkeyBind, crate::overview::OverviewAction) {
        let navigate =
            crate::overview::OverviewAction::Navigate(crate::overview::OverviewDirection::Right);
        let mapped = HotkeyBind {
            overview_action: Some(navigate),
            ..bind(modifiers, 0x48)
        };
        (mapped, navigate)
    }

    #[test]
    fn overview_routing_follows_the_overview_at_routing_time_not_at_match_time() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let _owner = OwnedHook::claim();
        let modifiers = ctrl_alt();
        let (mapped, navigate) = overview_mapped_bind(modifiers);
        for (open_at_match, open_at_routing, expected) in [
            // The overview closed after matching began: the hotkey still runs.
            (
                true,
                false,
                Action::SwallowHotkey {
                    event: HotkeyEvent { id: mapped.id },
                    emit: true,
                    mask: None,
                    generation: binding_generation(),
                    overview_action: Some(navigate),
                },
            ),
            // The overview opened after matching began: the key goes to it.
            (
                false,
                true,
                Action::SwallowOverview {
                    input: crate::overview::OverviewInput::Action(navigate, binding_generation()),
                    mask: None,
                },
            ),
        ] {
            reset_held_keys();
            set_binds(vec![mapped]);
            HOOK_OVERVIEW_HELD.lock().unwrap().push(0x50);

            let matched = decide_key_if_owner(
                KeyMsg::Down,
                &self_injected_key(0x48),
                held_from(modifiers),
                open_at_match,
            )
            .unwrap();
            let ownership_kept = HOOK_OVERVIEW_HELD.lock().unwrap().contains(&0x50);
            let routed = route_key_if_owner(KeyMsg::Down, 0x48, true, matched, || open_at_routing);

            assert_eq!(
                ownership_kept, open_at_match,
                "stale overview press ownership is dropped only when no overview was open at match time"
            );
            assert_eq!(
                routed,
                Some(expected),
                "open_at_match={open_at_match}, open_at_routing={open_at_routing}"
            );
        }
    }

    #[test]
    fn overview_lookup_runs_outside_the_owner_lock_and_routing_revalidates_ownership() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let owner = OwnedHook::claim();
        let modifiers = ctrl_alt();
        let (mapped, _) = overview_mapped_bind(modifiers);
        set_binds(vec![mapped]);
        let matched = decide_key_if_owner(
            KeyMsg::Down,
            &self_injected_key(0x48),
            held_from(modifiers),
            true,
        )
        .unwrap();

        let lookup_was_unlocked = std::cell::Cell::new(false);
        let routed = route_key_if_owner(KeyMsg::Down, 0x48, true, matched, || {
            let unlocked = KEYBOARD_OWNER.current.try_lock().is_ok();
            lookup_was_unlocked.set(unlocked);
            if unlocked {
                // The hook is replaced while the lookup is in flight.
                retire_keyboard_owner(owner.generation);
            }
            true
        });

        assert!(
            lookup_was_unlocked.get(),
            "the overview lookup is an OS call and must not run under the owner lock"
        );
        assert_eq!(
            routed, None,
            "a hook replaced during the lookup must not route"
        );
        assert!(
            HOOK_OVERVIEW_HELD.lock().unwrap().is_empty(),
            "a replaced hook must not claim overview press ownership"
        );
    }

    #[test]
    fn early_pump_exit_never_leaves_a_phantom_keyboard_observer() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        // The press count is available only with both observers published.
        let mouse_generation = crate::user_press::next_observer_generation();
        crate::user_press::set_mouse_observer_installed(mouse_generation, true);

        // The hook thread has already given up when the installer goes to
        // publish: the install fails and nothing is published.
        let early = install_keyboard_hook_with(Vec::new(), TEST_WAIT, |generation, startup| {
            Ok(std::thread::spawn(move || {
                bind_hook_thread(generation);
                retire_keyboard_owner(generation);
                let _ = startup.report(Ok(0));
            }))
        });
        let early_failed = early.is_err();
        let after_early_exit = crate::user_press_count();

        // The pump exits after the installer published: the observer goes too.
        let (exit, exit_rx) = mpsc::channel();
        let (exited_tx, exited) = mpsc::channel();
        let late = install_keyboard_hook_with(Vec::new(), TEST_WAIT, |generation, startup| {
            Ok(std::thread::spawn(move || {
                bind_hook_thread(generation);
                if startup.report(Ok(0)) {
                    let _ = exit_rx.recv_timeout(TEST_WAIT);
                    retire_keyboard_owner(generation);
                    let _ = exited_tx.send(());
                }
            }))
        });
        let late_installed = late.is_ok();
        let while_running = crate::user_press_count();
        exit.send(()).unwrap();
        exited.recv_timeout(TEST_WAIT).unwrap();
        let after_late_exit = crate::user_press_count();
        drop(late);
        crate::user_press::set_mouse_observer_installed(mouse_generation, false);

        assert!(
            early_failed,
            "a hook that stopped during startup must fail the install"
        );
        assert_eq!(after_early_exit, None, "no observer for a retired startup");
        assert!(late_installed && while_running.is_some());
        assert_eq!(after_late_exit, None, "the observer ends with the pump");
    }

    #[test]
    fn stopping_a_hook_thread_does_not_wait_for_its_exit_destructors() {
        struct StallOnExit {
            release: mpsc::Receiver<()>,
            finished: std::sync::Arc<AtomicBool>,
        }

        impl Drop for StallOnExit {
            fn drop(&mut self) {
                let _ = self.release.recv_timeout(TEST_WAIT);
                self.finished.store(true, Ordering::SeqCst);
            }
        }

        thread_local! {
            static STALL: std::cell::RefCell<Option<StallOnExit>> =
                const { std::cell::RefCell::new(None) };
        }

        let (release, release_rx) = mpsc::channel();
        let finished = std::sync::Arc::new(AtomicBool::new(false));
        let thread = std::thread::spawn({
            let finished = finished.clone();
            move || {
                STALL.with(|stall| {
                    *stall.borrow_mut() = Some(StallOnExit {
                        release: release_rx,
                        finished,
                    });
                });
            }
        });

        stop_hook_thread(0, Some(thread));
        let waited_for_destructor = finished.load(Ordering::SeqCst);
        release.send(()).unwrap();

        assert!(
            !waited_for_destructor,
            "joining the thread would block teardown on its destructors"
        );
    }

    #[test]
    fn repeat_press_decision_logs_nothing_under_the_owner_lock() {
        struct EventCounter(std::sync::Arc<std::sync::atomic::AtomicUsize>);

        impl tracing::Subscriber for EventCounter {
            fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
            fn event(&self, _: &tracing::Event<'_>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
            fn enter(&self, _: &tracing::span::Id) {}
            fn exit(&self, _: &tracing::span::Id) {}
        }

        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let _owner = OwnedHook::claim();
        let modifiers = ctrl_alt();
        set_binds(vec![bind(modifiers, 0x48)]);
        let events = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let press = || {
            decide_key_if_owner(
                KeyMsg::Down,
                &self_injected_key(0x48),
                held_from(modifiers),
                false,
            )
        };

        let (first, repeat) =
            tracing::subscriber::with_default(EventCounter(events.clone()), || (press(), press()));

        assert!(matches!(
            first,
            Some(Action::SwallowHotkey { emit: true, .. })
        ));
        assert!(matches!(
            repeat,
            Some(Action::SwallowHotkey { emit: false, .. })
        ));
        assert_eq!(
            events.load(Ordering::SeqCst),
            0,
            "a slow log sink under the owner lock would stall retirement"
        );
    }

    #[test]
    fn keyboard_hook_rejects_a_second_install_and_reinstalls_after_drop() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let modifiers = ctrl_alt();
        let (first, _first_events) = install_idle_hook(vec![bind(modifiers, 0x48)]).unwrap();

        let second = install_keyboard_hook_with(Vec::new(), TEST_WAIT, |_, _| {
            panic!("a rejected install must not start a thread")
        });
        assert!(matches!(second, Err(Win32Error::HookInstallFailed(_))));
        {
            let _bound = BoundThread::new(first.generation);
            assert!(
                KEYBOARD_OWNER.is_current(),
                "a rejected install must not displace the installed hook"
            );
        }
        drop(first);

        let replacement_bind = bind(modifiers, 0x49);
        let (replacement, _events) = install_idle_hook(vec![replacement_bind]).unwrap();
        let _bound = BoundThread::new(replacement.generation);
        let decide = |vk| {
            decide_key_if_owner(
                KeyMsg::Down,
                &self_injected_key(vk),
                held_from(modifiers),
                false,
            )
        };
        assert_eq!(decide(0x48), Some(Action::Pass), "the old binds are gone");
        assert_eq!(
            decide(0x49),
            Some(Action::SwallowHotkey {
                event: HotkeyEvent {
                    id: replacement_bind.id,
                },
                emit: true,
                mask: None,
                generation: replacement.initial_binding_generation(),
                overview_action: None,
            })
        );
    }

    #[test]
    fn late_keyboard_startup_is_cancelled_and_publishes_no_observer() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        // The press count is available only with both observers published, so a
        // late keyboard publication would turn this `None` into `Some`.
        let mouse_generation = crate::user_press::next_observer_generation();
        crate::user_press::set_mouse_observer_installed(mouse_generation, true);
        let (go, go_rx) = mpsc::channel();
        let (reported, reported_rx) = mpsc::channel();

        let late = install_keyboard_hook_with(
            vec![bind(ctrl_alt(), 0x48)],
            Duration::from_millis(50),
            |generation, startup| {
                Ok(std::thread::spawn(move || {
                    bind_hook_thread(generation);
                    let _ = go_rx.recv_timeout(TEST_WAIT);
                    let _ = reported.send(startup.report(Ok(0)));
                }))
            },
        );
        let late_install_failed = matches!(late, Err(Win32Error::HookInstallFailed(_)));
        go.send(()).unwrap();
        let late_report_accepted = reported_rx.recv_timeout(TEST_WAIT).unwrap();
        let observed = crate::user_press_count();
        let sender_left_behind = HOOK_SENDER.lock().unwrap().is_some();
        let replacement = install_idle_hook(Vec::new());
        crate::user_press::set_mouse_observer_installed(mouse_generation, false);

        assert!(
            late_install_failed,
            "an unresponsive hook thread must time out"
        );
        assert!(!late_report_accepted, "a late report must be refused");
        assert_eq!(
            observed, None,
            "a cancelled startup must not publish an observer"
        );
        assert!(
            !sender_left_behind,
            "a cancelled startup must release the hook state"
        );
        assert!(
            replacement.is_ok(),
            "a cancelled startup must not block a reinstall"
        );
    }

    #[test]
    fn failed_keyboard_install_releases_ownership_and_state() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        type Spawn = Box<dyn FnOnce(u64, HookStartup) -> Result<JoinHandle<()>, Win32Error>>;
        let failures: [Spawn; 2] = [
            Box::new(|_, _| Err(Win32Error::HookInstallFailed("spawn failed".into()))),
            Box::new(|generation, startup| {
                Ok(std::thread::spawn(move || {
                    bind_hook_thread(generation);
                    let _ =
                        startup.report(Err(Win32Error::HookInstallFailed("hook refused".into())));
                }))
            }),
        ];
        for spawn in failures {
            let result = install_keyboard_hook_with(vec![bind(ctrl_alt(), 0x48)], TEST_WAIT, spawn);
            assert!(matches!(result, Err(Win32Error::HookInstallFailed(_))));
            assert!(HOOK_SENDER.lock().unwrap().is_none());
            assert!(HOOK_BINDS.lock().unwrap().binds.is_empty());
        }
        assert!(
            install_idle_hook(Vec::new()).is_ok(),
            "a failed install must not leave the hook looking installed"
        );
    }

    #[test]
    fn keyboard_hook_counts_only_new_non_modifier_presses() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        reset_held_keys();
        let _owner = OwnedHook::claim();
        let keyboard_generation = crate::user_press::next_observer_generation();
        let mouse_generation = crate::user_press::next_observer_generation();
        crate::user_press::set_keyboard_observer_installed(keyboard_generation, true);
        crate::user_press::set_mouse_observer_installed(mouse_generation, true);
        let mut expected = crate::user_press_count().unwrap();
        for (message, vk, flags, extra_info, counts) in [
            (WM_KEYUP, 0x41, Default::default(), 0, false),
            (WM_KEYDOWN, 0x41, Default::default(), 0, true),
            (WM_KEYDOWN, 0x41, Default::default(), 0, false),
            (WM_KEYUP, 0x41, Default::default(), 0, false),
            (WM_SYSKEYDOWN, 0x41, Default::default(), 0, true),
            (WM_SYSKEYUP, 0x41, Default::default(), 0, false),
            (WM_KEYDOWN, VK_LSHIFT as u32, Default::default(), 0, false),
            (WM_KEYUP, VK_LSHIFT as u32, Default::default(), 0, false),
            (
                WM_KEYDOWN,
                0xE8,
                LLKHF_INJECTED,
                crate::user_press::SELF_INJECTED_INPUT_TAG,
                false,
            ),
            (WM_KEYDOWN, 0x42, LLKHF_INJECTED, 0, true),
            (WM_KEYDOWN, 0x43, LLKHF_INJECTED, 123, true),
        ] {
            let kb = KBDLLHOOKSTRUCT {
                vkCode: vk,
                flags,
                dwExtraInfo: extra_info,
                ..Default::default()
            };
            unsafe {
                keyboard_ll_hook_inner(
                    0,
                    WPARAM(message as usize),
                    LPARAM(&kb as *const _ as isize),
                )
            };
            expected += u64::from(counts);
            assert_eq!(
                crate::user_press_count(),
                Some(expected),
                "message={message}, vk={vk}, flags={flags:?}, extra_info={extra_info}"
            );
        }
        reset_held_keys();
        crate::user_press::set_keyboard_observer_installed(keyboard_generation, false);
        crate::user_press::set_mouse_observer_installed(mouse_generation, false);
    }

    fn bind(modifiers: Modifiers, vk: u32) -> HotkeyBind {
        HotkeyBind {
            modifiers,
            vk,
            id: crate::Hotkey::stable_id(modifiers, vk),
            overview_action: None,
        }
    }

    fn test_key(vk: u32, injected: bool) -> KBDLLHOOKSTRUCT {
        KBDLLHOOKSTRUCT {
            vkCode: vk,
            flags: if injected {
                LLKHF_INJECTED
            } else {
                Default::default()
            },
            ..Default::default()
        }
    }

    fn release_key(kb: &KBDLLHOOKSTRUCT) {
        let action = decide_key_if_owner(KeyMsg::Up, kb, HeldModifiers::default(), false);
        assert!(action.is_some(), "the test thread must own the hook");
    }

    /// Convert a generic `Modifiers` test fixture to left-side `HeldModifiers`.
    fn held_from(m: Modifiers) -> HeldModifiers {
        HeldModifiers {
            lctrl: m.ctrl,
            lalt: m.alt && !m.sides.ralt,
            ralt: m.alt && m.sides.ralt,
            lshift: m.shift,
            lwin: m.win,
            fn_mods: m.fn_mods,
            ..Default::default()
        }
    }

    #[test]
    fn physical_hold_does_not_block_injected_chord() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        reset_held_keys();
        let _owner = OwnedHook::claim();
        let modifiers = Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        let held = held_from(modifiers);
        let bind = bind(modifiers, 0x48);
        set_binds(vec![bind]);
        let physical = test_key(0x48, false);
        let injected = test_key(0x48, true);
        assert_eq!(
            decide_key_down(&physical, false, HeldModifiers::default()),
            Action::Pass
        );
        assert_eq!(
            decide_key_down(&injected, false, held),
            Action::SwallowHotkey {
                event: HotkeyEvent { id: bind.id },
                emit: true,
                mask: None,
                generation: binding_generation(),
                overview_action: None,
            }
        );
        release_key(&physical);
        assert!(matches!(
            decide_key_down(&injected, false, held),
            Action::SwallowHotkey { emit: false, .. }
        ));
        release_key(&injected);
        assert!(matches!(
            decide_key_down(&injected, false, held),
            Action::SwallowHotkey { emit: true, .. }
        ));
        release_key(&injected);
        assert_eq!(
            decide_key_down(&injected, false, HeldModifiers::default()),
            Action::Pass
        );
        assert!(matches!(
            decide_key_down(&injected, false, held),
            Action::SwallowHotkey { emit: false, .. }
        ));
        set_binds(Vec::new());
        reset_held_keys();
    }

    #[test]
    fn physical_repeat_fires_only_after_its_own_release() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        reset_held_keys();
        let _owner = OwnedHook::claim();
        let modifiers = Modifiers {
            ctrl: true,
            alt: true,
            ..Default::default()
        };
        let held = held_from(modifiers);
        set_binds(vec![bind(modifiers, 0x48)]);
        let physical = test_key(0x48, false);
        let injected = test_key(0x48, true);
        assert!(matches!(
            decide_key_down(&physical, false, held),
            Action::SwallowHotkey { emit: true, .. }
        ));
        for _ in 0..2 {
            assert!(matches!(
                decide_key_down(&physical, false, held),
                Action::SwallowHotkey { emit: false, .. }
            ));
        }
        release_key(&injected);
        assert!(matches!(
            decide_key_down(&physical, false, held),
            Action::SwallowHotkey { emit: false, .. }
        ));
        release_key(&physical);
        assert!(matches!(
            decide_key_down(&physical, false, held),
            Action::SwallowHotkey { emit: true, .. }
        ));
        set_binds(Vec::new());
        reset_held_keys();
    }

    /// Binds as `decide` reads them, stamped with generation 0.
    fn bindings(binds: &[HotkeyBind]) -> HookBindings {
        HookBindings {
            binds: binds.to_vec(),
            generation: 0,
        }
    }

    fn win_ctrl() -> Modifiers {
        Modifiers {
            ctrl: true,
            win: true,
            ..Default::default()
        }
    }

    fn win() -> Modifiers {
        Modifiers {
            win: true,
            ..Default::default()
        }
    }

    fn alt() -> Modifiers {
        Modifiers {
            alt: true,
            ..Default::default()
        }
    }

    #[test]
    fn overview_release_preserves_held_key_until_key_up() {
        let mut owned = vec![0x48];
        assert_eq!(
            retain_overview_press(KeyMsg::Down, 0x48, Action::Pass, false, &mut owned),
            Action::Pass
        );
        assert!(owned.is_empty());

        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        reset_held_keys();
        HOOK_HELD.lock().unwrap().physical.extend([0x48, 0x49]);
        HOOK_OVERVIEW_HELD.lock().unwrap().push(0x48);
        clear_overview_press_ownership();
        assert_eq!(HOOK_HELD.lock().unwrap().physical, [0x48, 0x49]);
        assert!(HOOK_OVERVIEW_HELD.lock().unwrap().is_empty());

        let modifiers = win_ctrl();
        let (mapped, navigate) = overview_mapped_bind(modifiers);
        let binds = [mapped];
        for expected_emit in [false, true] {
            let is_new_press = !HOOK_HELD.lock().unwrap().physical.contains(&0x48);
            let action = decide(
                KeyMsg::Down,
                0x48,
                held_from(modifiers),
                false,
                &bindings(&binds),
                0,
                0,
                0,
                is_new_press,
                None,
            );
            let routed = route_overview_action(true, 0x48, action, false);
            assert_eq!(
                retain_overview_press(
                    KeyMsg::Down,
                    0x48,
                    routed,
                    false,
                    &mut HOOK_OVERVIEW_HELD.lock().unwrap(),
                ),
                Action::SwallowHotkey {
                    event: HotkeyEvent { id: binds[0].id },
                    emit: expected_emit,
                    mask: None,
                    generation: 0,
                    overview_action: Some(navigate),
                }
            );
            assert_eq!(
                retain_overview_press(
                    KeyMsg::Up,
                    0x48,
                    Action::Pass,
                    false,
                    &mut HOOK_OVERVIEW_HELD.lock().unwrap(),
                ),
                Action::Pass
            );
            HOOK_HELD.lock().unwrap().release(0x48, false);
        }
        reset_held_keys();
    }

    #[test]
    fn navigation_and_enter_share_ordered_overview_ingress() {
        use crate::overview::{OverviewAction, OverviewDirection, OverviewInput};
        let navigate = OverviewAction::Navigate(OverviewDirection::Right);
        let hotkey = |overview_action| Action::SwallowHotkey {
            event: HotkeyEvent { id: 123 },
            emit: true,
            mask: None,
            generation: 7,
            overview_action,
        };
        for mapped in [
            navigate,
            OverviewAction::MoveUp,
            OverviewAction::MoveDown,
            OverviewAction::Noop,
        ] {
            let mut queued = Vec::new();
            for (vk, action) in [(0x48, hotkey(Some(mapped))), (0x0D, Action::Pass)] {
                match route_overview_action(true, vk, action, true) {
                    Action::SwallowOverview { input, .. } => queued.push(input),
                    other => panic!("overview input escaped the ordered queue: {other:?}"),
                }
            }
            assert_eq!(
                queued,
                [OverviewInput::Action(mapped, 7), OverviewInput::Key(0x0D)],
                "a mapped action keeps the binding generation the hook stamped on it"
            );
            assert_eq!(
                route_overview_action(true, 0x48, hotkey(Some(mapped)), false),
                hotkey(Some(mapped)),
                "hidden, closing, or non-foreground overview keeps normal command dispatch"
            );
        }
        assert_eq!(OverviewInput::Action(navigate, 7).key(), 0x27);
        assert_eq!(
            route_overview_action(true, 0x48, hotkey(None), true),
            hotkey(None)
        );
        assert_eq!(
            route_overview_action(false, 0x0D, Action::Pass, true),
            Action::Pass
        );
    }

    #[test]
    fn native_overview_keys_pass_without_visible_foreground_overlay() {
        for (hwnd, foreground, expected_active) in [(0, 99, false), (42, 99, false), (42, 42, true)]
        {
            let active = crate::overview::foreground_input_target(hwnd, foreground).is_some();
            assert_eq!(active, expected_active);
            for vk in [0x0D, 0x1B, 0x25, 0x28, 0x31] {
                let routed = route_overview_action(true, vk, Action::Pass, active);
                if expected_active {
                    assert!(matches!(routed, Action::SwallowOverview { .. }));
                } else {
                    assert_eq!(routed, Action::Pass);
                }
            }
        }
    }

    #[test]
    fn focus_lock_mask_respects_held_keys() {
        let mods = |ctrl, alt, shift, win| Modifiers {
            ctrl,
            alt,
            shift,
            win,
            fn_mods: 0,
            ..Default::default()
        };
        let none = mods(false, false, false, false);
        for (vk, held, live, expected) in [
            (VK_MENU as u32, true, none, Some(VK_MENU_MASK)),
            (VK_MENU as u32, false, none, None),
            (VK_MENU as u32, true, mods(true, false, false, false), None),
            (VK_LWIN as u32, true, none, Some(VK_CONTROL as u16)),
            (VK_LWIN as u32, true, mods(true, false, false, false), None),
            // A Ctrl tap would complete Ctrl+Shift or Ctrl+Alt+Shift+Win chords.
            (VK_LWIN as u32, true, mods(false, false, true, false), None),
            (
                VK_LWIN as u32,
                true,
                mods(false, true, true, false),
                Some(VK_MENU_MASK),
            ),
            (VK_LWIN as u32, false, none, None),
            (VK_CONTROL as u32, true, none, None),
            (VK_SHIFT as u32, true, none, None),
            (0x7c, true, none, None),
        ] {
            assert_eq!(
                focus_lock_mask(vk, held, live),
                expected,
                "vk={vk:#x} held={held} live={live:?}"
            );
        }
    }

    #[test]
    fn focus_lock_reads_swallowed_function_modifier_from_hook() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let bit = fn_mod_bit(crate::parse_vk("F13").unwrap()).unwrap();
        *HOOK_FN_MOD_MASK.lock().unwrap() = bit;
        *HOOK_FN_HELD.lock().unwrap() = bit;
        assert!(focus_lock_held(0x7c));
        *HOOK_FN_HELD.lock().unwrap() = 0;
        assert!(!focus_lock_held(0x7c));
        *HOOK_FN_MOD_MASK.lock().unwrap() = 0;
    }

    /// Put every tracker a hook replacement resets into a non-default state.
    fn set_transient_hook_state() {
        HOOK_HELD.lock().unwrap().press(0x48, false);
        HOOK_HELD.lock().unwrap().press(0x49, true);
        HOOK_OVERVIEW_HELD.lock().unwrap().push(0x48);
        *HOOK_FN_HELD.lock().unwrap() = 1;
        *HOOK_RECORDING_FN_HELD.lock().unwrap() = 2;
        *HOOK_RECORDED_PENDING.lock().unwrap() = Some(0x49);
        HOOK_RECORDING.store(true, Ordering::SeqCst);
    }

    fn assert_hook_state_clear() {
        assert!(HOOK_HELD.lock().unwrap().physical.is_empty());
        assert!(HOOK_HELD.lock().unwrap().injected.is_empty());
        assert!(HOOK_OVERVIEW_HELD.lock().unwrap().is_empty());
        assert_eq!(*HOOK_FN_HELD.lock().unwrap(), 0);
        assert_eq!(*HOOK_RECORDING_FN_HELD.lock().unwrap(), 0);
        assert_eq!(*HOOK_RECORDED_PENDING.lock().unwrap(), None);
        assert!(!HOOK_RECORDING.load(Ordering::SeqCst));
    }

    #[test]
    fn hook_install_reset_clears_every_held_key_tracker() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        reset_held_keys();
        set_transient_hook_state();
        reset_held_keys();
        assert_hook_state_clear();
    }

    #[test]
    fn claim_and_retire_clear_all_hook_state_and_binding_generations_only_grow() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        reset_held_keys();
        let (first, _first_events) = install_idle_hook(vec![bind(ctrl_alt(), 0x48)]).unwrap();
        let installed = first.initial_binding_generation();
        let rebound = first.rebind(vec![bind(ctrl_alt(), 0x49)]).unwrap();
        set_transient_hook_state();

        drop(first);
        assert_hook_state_clear();
        assert!(HOOK_BINDS.lock().unwrap().binds.is_empty());

        // State left behind while no hook owns the keyboard must not reach the next hook.
        set_transient_hook_state();
        let (second, _second_events) = install_idle_hook(vec![bind(ctrl_alt(), 0x4A)]).unwrap();
        assert_hook_state_clear();
        assert!(
            installed < rebound && rebound < second.initial_binding_generation(),
            "a fresh install must never reuse a binding generation: {installed}, {rebound}, {}",
            second.initial_binding_generation()
        );
    }

    #[test]
    fn rebind_from_a_handle_that_lost_the_hook_changes_nothing() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        // The pump exits after startup, so the handle outlives its ownership.
        let (exit, exit_rx) = mpsc::channel();
        let (exited_tx, exited) = mpsc::channel();
        let (lost, _lost_events) =
            install_keyboard_hook_with(Vec::new(), TEST_WAIT, |generation, startup| {
                Ok(std::thread::spawn(move || {
                    bind_hook_thread(generation);
                    if startup.report(Ok(0)) {
                        let _ = exit_rx.recv_timeout(TEST_WAIT);
                        retire_keyboard_owner(generation);
                        let _ = exited_tx.send(());
                    }
                }))
            })
            .unwrap();
        exit.send(()).unwrap();
        exited.recv_timeout(TEST_WAIT).unwrap();
        let replacement_bind = bind(ctrl_alt(), 0x49);
        let (replacement, _events) = install_idle_hook(vec![replacement_bind]).unwrap();

        let rebound = lost.rebind(vec![bind(ctrl_alt(), 0x4A)]);

        assert_eq!(rebound, None);
        let bindings = HOOK_BINDS.lock().unwrap();
        assert_eq!(
            bindings.generation,
            replacement.initial_binding_generation(),
            "a stale rebind must not advance the replacement's binding generation"
        );
        assert_eq!(
            bindings.binds.iter().map(|b| b.id).collect::<Vec<_>>(),
            [replacement_bind.id],
            "a stale rebind must not replace the replacement's binds"
        );
    }

    /// An installed hook, with the calling thread acting as its hook thread.
    struct BoundHook {
        handle: KeyboardHookHandle,
        events: mpsc::Receiver<KeyboardHookEvent>,
        _bound: BoundThread,
    }

    impl BoundHook {
        fn install(binds: Vec<HotkeyBind>) -> Self {
            let (handle, events) = install_idle_hook(binds).unwrap();
            let bound = BoundThread::new(handle.generation);
            Self {
                handle,
                events,
                _bound: bound,
            }
        }
    }

    fn f13() -> Modifiers {
        Modifiers {
            fn_mods: fn_mod_bit(0x7C).unwrap(),
            ..Default::default()
        }
    }

    /// A physical key-down as the hook decides it, with the overview closed.
    fn key_down(vk: u32, held: Modifiers) -> Action {
        decide_key_if_owner(KeyMsg::Down, &test_key(vk, false), held_from(held), false)
            .expect("the test thread must own the hook")
    }

    fn key_up(vk: u32) {
        release_key(&test_key(vk, false));
    }

    /// The action a hook stamped with `generation` decides when `bind` matches.
    fn matched(bind: HotkeyBind, emit: bool, generation: u64) -> Action {
        Action::SwallowHotkey {
            event: HotkeyEvent { id: bind.id },
            emit,
            mask: None,
            generation,
            overview_action: bind.overview_action,
        }
    }

    #[test]
    fn rebind_keeps_a_held_function_modifier_so_the_next_key_still_matches_its_chord() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let with_f13 = bind(f13(), 0x4A);
        let bare = bind(Modifiers::default(), 0x4A);
        let hook = BoundHook::install(vec![with_f13, bare]);

        let modifier_press = key_down(0x7C, Modifiers::default());
        let generation = hook.handle.rebind(vec![with_f13, bare]).unwrap();
        let chord = key_down(0x4A, Modifiers::default());
        key_up(0x4A);
        key_up(0x7C);
        let after_release = key_down(0x4A, Modifiers::default());

        assert_eq!(modifier_press, Action::Swallow);
        assert_eq!(
            chord,
            matched(with_f13, true, generation),
            "F13 is still held, so J must match F13+J and not bare J"
        );
        assert_eq!(
            after_release,
            matched(bare, true, generation),
            "once F13 is released J is bare again"
        );
    }

    #[test]
    fn rebind_turning_a_held_modifier_into_a_trigger_does_not_treat_its_repeat_as_a_press() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        // The press count is available only with both observers published.
        let mouse_generation = crate::user_press::next_observer_generation();
        crate::user_press::set_mouse_observer_installed(mouse_generation, true);
        let trigger = bind(Modifiers::default(), 0x7C);
        let hook = BoundHook::install(vec![bind(f13(), 0x4A)]);
        let presses = || crate::user_press_count().unwrap();

        let before = presses();
        let modifier_press = key_down(0x7C, Modifiers::default());
        let after_modifier_press = presses();
        let generation = hook.handle.rebind(vec![trigger]).unwrap();
        let repeat = key_down(0x7C, Modifiers::default());
        let after_repeat = presses();
        let release = decide_key_if_owner(
            KeyMsg::Up,
            &test_key(0x7C, false),
            HeldModifiers::default(),
            false,
        );
        let fresh = key_down(0x7C, Modifiers::default());
        let fresh_repeat = key_down(0x7C, Modifiers::default());
        let after_fresh = presses();
        crate::user_press::set_mouse_observer_installed(mouse_generation, false);

        assert_eq!(modifier_press, Action::Swallow);
        assert_eq!(after_modifier_press, before, "a modifier is not a press");
        assert_eq!(
            repeat,
            Action::Swallow,
            "the held key's repeat is swallowed like its press and release, and does not run the new trigger"
        );
        assert_eq!(
            after_repeat, after_modifier_press,
            "the held key's repeat is not a new press"
        );
        assert_eq!(
            release,
            Some(Action::Swallow),
            "the app never saw the press, so it must not see the release"
        );
        assert_eq!(fresh, matched(trigger, true, generation));
        assert!(matches!(
            fresh_repeat,
            Action::SwallowHotkey { emit: false, .. }
        ));
        assert_eq!(
            after_fresh,
            after_repeat + 1,
            "a fresh press after the release counts once"
        );
    }

    #[test]
    fn rebind_keeps_overview_press_ownership_so_a_held_key_is_not_routed_as_native_input() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let ctrl = Modifiers {
            ctrl: true,
            ..Default::default()
        };
        let hook = BoundHook::install(vec![bind(ctrl, 0x0D)]);
        let enter = test_key(0x0D, false);
        // Match and route Enter as the hook callback does with the overview open.
        let route = |msg: KeyMsg, held: Modifiers| {
            let decided = decide_key_if_owner(msg, &enter, held_from(held), true).unwrap();
            route_key_if_owner(msg, 0x0D, msg == KeyMsg::Down, decided, || true).unwrap()
        };

        let first = route(KeyMsg::Down, ctrl);
        hook.handle.rebind(Vec::new()).unwrap();
        let repeat = route(KeyMsg::Down, ctrl);
        route(KeyMsg::Up, Modifiers::default());
        let fresh = route(KeyMsg::Down, ctrl);

        assert!(matches!(first, Action::SwallowHotkey { emit: true, .. }));
        assert_eq!(
            repeat,
            Action::Swallow,
            "the repeat of a press the overview owns must not reach it as native Enter"
        );
        assert_eq!(
            fresh,
            Action::SwallowOverview {
                input: crate::overview::OverviewInput::Key(0x0D),
                mask: None,
            },
            "after release the removed binding is gone, so Enter is native input again"
        );
    }

    #[test]
    fn rebind_keeps_a_held_trigger_so_its_repeat_does_not_run_the_new_binding() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let modifiers = ctrl_alt();
        let old = HotkeyBind {
            id: 11,
            ..bind(modifiers, 0x48)
        };
        let new = HotkeyBind { id: 12, ..old };
        let hook = BoundHook::install(vec![old]);

        let first = key_down(0x48, modifiers);
        let generation = hook.handle.rebind(vec![new]).unwrap();
        let repeat = key_down(0x48, modifiers);
        key_up(0x48);
        let fresh = key_down(0x48, modifiers);
        let fresh_repeat = key_down(0x48, modifiers);

        assert_eq!(
            first,
            matched(old, true, hook.handle.initial_binding_generation())
        );
        assert_eq!(
            repeat,
            matched(new, false, generation),
            "the key is still held, so the new binding must not run on its repeat"
        );
        assert_eq!(fresh, matched(new, true, generation));
        assert_eq!(fresh_repeat, matched(new, false, generation));
    }

    #[test]
    fn a_hotkey_decided_before_a_rebind_keeps_its_generation_and_overview_action() {
        let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
        let _counter_guard = crate::user_press::PRESS_COUNT_TEST_LOCK.lock().unwrap();
        let modifiers = ctrl_alt();
        let (mapped, navigate) = overview_mapped_bind(modifiers);
        let hook = BoundHook::install(vec![mapped]);
        let old_generation = hook.handle.initial_binding_generation();

        let decided = key_down(0x48, modifiers);
        // The reload lands after matching and before routing: the chord is unmapped now.
        let new_generation = hook.handle.rebind(vec![bind(modifiers, 0x48)]).unwrap();
        let to_overview = route_key_if_owner(KeyMsg::Down, 0x48, true, decided, || true);
        let to_daemon = route_key_if_owner(KeyMsg::Down, 0x48, true, decided, || false).unwrap();
        let sent = commit_action_if_owner(to_daemon, Some(99)).then(|| hook.events.try_recv());

        assert_ne!(old_generation, new_generation);
        assert_eq!(decided, matched(mapped, true, old_generation));
        assert_eq!(
            to_overview,
            Some(Action::SwallowOverview {
                input: crate::overview::OverviewInput::Action(navigate, old_generation),
                mask: None,
            }),
            "routing must use the overview action and binding generation captured at decision time"
        );
        assert_eq!(
            sent,
            Some(Ok(KeyboardHookEvent::Hotkey(
                HotkeyEvent { id: mapped.id },
                Some(99),
                old_generation
            ))),
            "the event must carry the generation of the binds that matched it"
        );
    }

    #[test]
    fn overview_hotkey_press_owns_repeats_until_release() {
        let modifiers = win_ctrl();
        let binds = [bind(modifiers, 0x25), bind(alt(), 0x25)];
        let mut owned = Vec::new();
        let first = decide(
            KeyMsg::Down,
            0x25,
            held_from(modifiers),
            false,
            &bindings(&binds),
            0,
            0,
            0,
            true,
            None,
        );
        assert!(matches!(
            retain_overview_press(KeyMsg::Down, 0x25, first, true, &mut owned),
            Action::SwallowHotkey { emit: true, .. }
        ));
        for held in [modifiers, Modifiers::default(), alt()] {
            let repeat = decide(
                KeyMsg::Down,
                0x25,
                held_from(held),
                false,
                &bindings(&binds),
                0,
                0,
                0,
                false,
                None,
            );
            assert!(matches!(
                retain_overview_press(KeyMsg::Down, 0x25, repeat, true, &mut owned),
                Action::Swallow
                    | Action::SwallowHotkey {
                        emit: false,
                        mask: None,
                        ..
                    }
            ));
        }
        assert_eq!(
            retain_overview_press(KeyMsg::Down, 0x25, Action::Pass, false, &mut owned),
            Action::Pass,
            "closing the overview releases ownership even if key-up was missed"
        );
        assert_eq!(
            retain_overview_press(KeyMsg::Down, 0x27, Action::Pass, true, &mut owned),
            Action::Pass,
            "unrelated arrows still reach the window"
        );
        assert_eq!(
            retain_overview_press(KeyMsg::Up, 0x25, Action::Pass, true, &mut owned),
            Action::Pass
        );
        assert_eq!(
            retain_overview_press(KeyMsg::Down, 0x25, Action::Pass, true, &mut owned),
            Action::Pass,
            "a fresh bare arrow works after release"
        );
        assert!(matches!(
            retain_overview_press(KeyMsg::Down, 0x25, first, true, &mut owned),
            Action::SwallowHotkey { emit: true, .. }
        ));
    }

    #[test]
    fn closed_overview_does_not_change_hotkey_repeat_policy() {
        let mut owned = Vec::new();
        let action = Action::SwallowHotkey {
            event: HotkeyEvent { id: 123 },
            emit: true,
            mask: None,
            generation: 0,
            overview_action: None,
        };
        assert_eq!(
            retain_overview_press(KeyMsg::Down, 0x25, action, false, &mut owned),
            action
        );
        assert_eq!(
            retain_overview_press(KeyMsg::Down, 0x25, Action::Pass, false, &mut owned),
            Action::Pass
        );
        assert_eq!(
            retain_overview_press(KeyMsg::Down, 0x25, Action::Pass, true, &mut owned),
            Action::Pass,
            "unmatched input is never claimed on open"
        );
    }

    #[test]
    fn exact_match_fires() {
        let binds = vec![bind(win_ctrl(), 0x25)]; // Win+Ctrl+Left
        let found = find_bind(&binds, held_from(win_ctrl()), 0x25);
        assert!(found.is_some());
        assert_eq!(
            found.unwrap().id,
            crate::Hotkey::stable_id(win_ctrl(), 0x25)
        );
    }

    #[test]
    fn superset_modifiers_do_not_match() {
        let binds = vec![bind(win_ctrl(), 0x25)];
        let held = Modifiers {
            ctrl: true,
            win: true,
            shift: true, // extra modifier held
            ..Default::default()
        };
        assert!(find_bind(&binds, held_from(held), 0x25).is_none());
    }

    #[test]
    fn wrong_key_or_mods_does_not_match() {
        let binds = vec![bind(win_ctrl(), 0x25)];
        assert!(find_bind(&binds, held_from(win_ctrl()), 0x27).is_none()); // Right, not Left
        assert!(find_bind(
            &binds,
            held_from(Modifiers {
                ctrl: true,
                ..Default::default()
            }),
            0x25
        )
        .is_none());
    }

    #[test]
    fn modifier_vks_are_recognized() {
        assert!(is_modifier_vk(VK_CONTROL));
        assert!(is_modifier_vk(VK_LWIN));
        assert!(is_modifier_vk(VK_RMENU));
        assert!(!is_modifier_vk(0x25)); // Left arrow
        assert!(!is_modifier_vk(0x41)); // 'A'
    }

    #[test]
    fn fn_modifier_matches_exactly() {
        let f13 = Modifiers {
            fn_mods: fn_mod_bit(0x7C).unwrap(),
            ..Default::default()
        };
        let binds = vec![bind(f13, 0x48)]; // F13+H
                                           // Exact F-modifier held -> fires.
        assert!(find_bind(&binds, held_from(f13), 0x48).is_some());
        assert!(find_bind(&binds, HeldModifiers::default(), 0x48).is_none());
        // A superset F-modifier (F13+F14) does not fire an F13-only bind.
        let f13_f14 = Modifiers {
            fn_mods: fn_mod_bit(0x7C).unwrap() | fn_mod_bit(0x7D).unwrap(),
            ..Default::default()
        };
        assert!(find_bind(&binds, held_from(f13_f14), 0x48).is_none());
        // A standard modifier held instead of the F-key does not fire.
        assert!(find_bind(
            &binds,
            held_from(Modifiers {
                ctrl: true,
                ..Default::default()
            }),
            0x48
        )
        .is_none());
    }

    #[test]
    fn recording_swallows_once_and_never_matches_binds() {
        let binds = vec![bind(win_ctrl(), 0x48)];
        let held = win_ctrl();
        assert_eq!(
            decide(
                KeyMsg::Down,
                0x48,
                held_from(held),
                true,
                &bindings(&binds),
                0,
                0,
                0,
                true,
                None,
            ),
            Action::SwallowRecorded {
                modifiers: held,
                vk: 0x48,
                mask: None,
            }
        );
        assert_eq!(
            decide(
                KeyMsg::Down,
                0x48,
                held_from(held),
                true,
                &bindings(&binds),
                0,
                0,
                0,
                false,
                None,
            ),
            Action::Swallow
        );
    }

    #[test]
    fn recording_passes_modifiers_and_bare_controls() {
        let empty = HeldModifiers::default();
        assert_eq!(
            decide(
                KeyMsg::Down,
                VK_LWIN as u32,
                empty,
                true,
                &HookBindings::EMPTY,
                0,
                0,
                0,
                false,
                None
            ),
            Action::Pass
        );
        for vk in [VK_ESCAPE, VK_TAB, VK_BACK, VK_DELETE] {
            assert_eq!(
                decide(
                    KeyMsg::Down,
                    vk,
                    empty,
                    true,
                    &HookBindings::EMPTY,
                    0,
                    0,
                    0,
                    true,
                    None,
                ),
                Action::RecordingControl
            );
        }
        let shift = HeldModifiers {
            lshift: true,
            ..Default::default()
        };
        assert!(matches!(
            decide(
                KeyMsg::Down,
                VK_TAB,
                shift,
                true,
                &HookBindings::EMPTY,
                0,
                0,
                0,
                true,
                None,
            ),
            Action::SwallowRecorded { .. }
        ));
        let ctrl = HeldModifiers {
            lctrl: true,
            ..Default::default()
        };
        assert!(matches!(
            decide(
                KeyMsg::Down,
                VK_BACK,
                ctrl,
                true,
                &HookBindings::EMPTY,
                0,
                0,
                0,
                true,
                None,
            ),
            Action::Swallow
        ));
    }

    #[test]
    fn recording_chords_mask_start_and_alt_menus() {
        let ralt = HeldModifiers {
            ralt: true,
            ..Default::default()
        };
        let altgr = HeldModifiers {
            lctrl: true,
            ralt: true,
            ..Default::default()
        };
        let rwin = HeldModifiers {
            rwin: true,
            ..Default::default()
        };
        for (held, expected_mods, vk, mask) in [
            (held_from(win()), win(), 0x24, Some(0x11)),
            (
                HeldModifiers {
                    lalt: true,
                    ralt: true,
                    ..Default::default()
                },
                alt(),
                0x4A,
                Some(0xE8),
            ),
            (ralt, Modifiers::default(), 0x4A, Some(0xE8)),
            (
                altgr,
                Modifiers {
                    ctrl: true,
                    ..Default::default()
                },
                0x4A,
                None,
            ),
            (rwin, win(), 0x4A, Some(0x11)),
        ] {
            assert_eq!(
                decide(
                    KeyMsg::Down,
                    vk,
                    held,
                    true,
                    &HookBindings::EMPTY,
                    0,
                    0,
                    0,
                    true,
                    None,
                ),
                Action::SwallowRecorded {
                    modifiers: expected_mods,
                    vk,
                    mask,
                }
            );
            assert!(!expected_mods.has_side_specific());
        }
    }

    #[test]
    fn hotkeys_mask_menus_only_on_new_presses_without_ctrl() {
        for (modifiers, mask) in [
            (alt(), Some(0xE8)),
            (
                Modifiers {
                    shift: true,
                    ..alt()
                },
                Some(0xE8),
            ),
            (Modifiers { win: true, ..alt() }, Some(0xE8)),
            (
                Modifiers {
                    fn_mods: fn_mod_bit(0x7C).unwrap(),
                    ..alt()
                },
                Some(0xE8),
            ),
            (
                Modifiers {
                    ctrl: true,
                    ..alt()
                },
                None,
            ),
            (win(), Some(0x11)),
            (win_ctrl(), None),
            (
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
                None,
            ),
            (Modifiers::default(), None),
        ] {
            let binds = [bind(modifiers, 0x4A)];
            for is_new_press in [true, false] {
                assert_eq!(
                    decide(
                        KeyMsg::Down,
                        0x4A,
                        held_from(modifiers),
                        false,
                        &bindings(&binds),
                        0,
                        0,
                        0,
                        is_new_press,
                        None,
                    ),
                    Action::SwallowHotkey {
                        event: HotkeyEvent { id: binds[0].id },
                        emit: is_new_press,
                        mask: if is_new_press { mask } else { None },
                        generation: 0,
                        overview_action: None,
                    },
                    "modifiers={modifiers:?}, is_new_press={is_new_press}"
                );
            }
        }
    }

    #[test]
    fn recording_fn_chords_and_bare_key_are_emitted() {
        let f13 = fn_mod_bit(0x7C).unwrap();
        let held = Modifiers {
            fn_mods: f13,
            ..Default::default()
        };
        assert_eq!(
            decide(
                KeyMsg::Down,
                0x48,
                held_from(held),
                true,
                &HookBindings::EMPTY,
                0,
                0,
                f13,
                true,
                None,
            ),
            Action::SwallowRecorded {
                modifiers: held,
                vk: 0x48,
                mask: None,
            }
        );
        assert_eq!(
            decide(
                KeyMsg::Up,
                0x7C,
                held_from(held),
                true,
                &HookBindings::EMPTY,
                0,
                0,
                f13,
                false,
                None,
            ),
            Action::PassRecorded {
                modifiers: Modifiers::default(),
                vk: 0x7C,
            }
        );
    }

    #[test]
    fn recorded_key_repeat_stays_swallowed_until_key_up() {
        let held = held_from(win());
        assert_eq!(
            decide(
                KeyMsg::Down,
                0x24,
                held,
                false,
                &HookBindings::EMPTY,
                0,
                0,
                0,
                false,
                Some(0x24),
            ),
            Action::Swallow
        );
        assert_eq!(
            decide(
                KeyMsg::Down,
                0x23,
                held,
                false,
                &HookBindings::EMPTY,
                0,
                0,
                0,
                true,
                Some(0x24),
            ),
            Action::Pass
        );
        assert_eq!(
            decide(
                KeyMsg::Up,
                0x24,
                HeldModifiers::default(),
                false,
                &HookBindings::EMPTY,
                0,
                0,
                0,
                false,
                Some(0x24),
            ),
            Action::Pass
        );
        assert_eq!(
            decide(
                KeyMsg::Down,
                0x24,
                held,
                false,
                &HookBindings::EMPTY,
                0,
                0,
                0,
                true,
                None,
            ),
            Action::Pass
        );
    }

    #[test]
    fn non_recording_altgr_and_bind_behavior_is_unchanged() {
        let binds = vec![bind(win_ctrl(), 0x48)];
        assert_eq!(
            decide(
                KeyMsg::Down,
                0x48,
                HeldModifiers {
                    ralt: true,
                    ..held_from(win_ctrl())
                },
                false,
                &bindings(&binds),
                0,
                0,
                0,
                true,
                None
            ),
            Action::Pass
        );
        assert!(matches!(
            decide(
                KeyMsg::Down,
                0x48,
                held_from(win_ctrl()),
                false,
                &bindings(&binds),
                0,
                0,
                0,
                true,
                None
            ),
            Action::SwallowHotkey { .. }
        ));
    }

    fn parse_bind(chord: &str) -> HotkeyBind {
        let (mods, vk) = crate::parse_hotkey_string(chord).unwrap();
        bind(mods, vk)
    }

    fn decide_h(binds: &[HotkeyBind], held: HeldModifiers, is_new_press: bool) -> Action {
        decide(
            KeyMsg::Down,
            0x48,
            held,
            false,
            &bindings(binds),
            0,
            0,
            0,
            is_new_press,
            None,
        )
    }

    fn swallow_h(id: HotkeyId, emit: bool, mask: Option<u16>) -> Action {
        Action::SwallowHotkey {
            event: HotkeyEvent { id },
            emit,
            mask,
            generation: 0,
            overview_action: None,
        }
    }

    #[test]
    fn side_specific_modifiers_match_their_side_and_beat_general() {
        let held = HeldModifiers::default();
        let lctrl = HeldModifiers {
            lctrl: true,
            ..held
        };
        let rctrl = HeldModifiers {
            rctrl: true,
            ..held
        };
        let lalt = HeldModifiers { lalt: true, ..held };
        let ralt = HeldModifiers { ralt: true, ..held };
        let lshift = HeldModifiers {
            lshift: true,
            ..held
        };
        let rshift = HeldModifiers {
            rshift: true,
            ..held
        };
        let lwin = HeldModifiers { lwin: true, ..held };
        let rwin = HeldModifiers { rwin: true, ..held };
        let lalt_ralt = HeldModifiers {
            lalt: true,
            ralt: true,
            ..held
        };

        for (general, specific, match_held, other_held, mask) in [
            ("Ctrl+H", "LCtrl+H", lctrl, rctrl, None),
            ("Ctrl+H", "RCtrl+H", rctrl, lctrl, None),
            ("Shift+H", "LShift+H", lshift, rshift, None),
            ("Shift+H", "RShift+H", rshift, lshift, None),
            ("Win+H", "LWin+H", lwin, rwin, Some(VK_CONTROL as u16)),
            ("Win+H", "RWin+H", rwin, lwin, Some(VK_CONTROL as u16)),
        ] {
            let (gen_b, spec_b) = (parse_bind(general), parse_bind(specific));
            for order in [[gen_b, spec_b], [spec_b, gen_b]] {
                assert_eq!(
                    decide_h(&order, match_held, true),
                    swallow_h(spec_b.id, true, mask),
                    "{general} vs {specific} matching side"
                );
                assert_eq!(
                    decide_h(&order, other_held, true),
                    swallow_h(gen_b.id, true, mask),
                    "{general} vs {specific} other side"
                );
            }
        }

        let (alt_b, lalt_b) = (parse_bind("Alt+H"), parse_bind("LAlt+H"));
        let (ralt_b, both_alt_b) = (parse_bind("RAlt+H"), parse_bind("LAlt+RAlt+H"));
        assert_eq!(alt_b.id, lalt_b.id);
        let alt_binds = [alt_b, ralt_b, both_alt_b];
        for (alt_held, id) in [
            (lalt, alt_b.id),
            (ralt, ralt_b.id),
            (lalt_ralt, both_alt_b.id),
        ] {
            assert_eq!(
                decide_h(&alt_binds, alt_held, true),
                swallow_h(id, true, Some(VK_MENU_MASK))
            );
        }
    }

    #[test]
    fn ralt_and_rwin_mask_once_and_pass_on_release() {
        let base = HeldModifiers::default();
        let cases = [
            (
                "RAlt+H",
                HeldModifiers { ralt: true, ..base },
                Some(VK_MENU_MASK),
            ),
            (
                "RWin+H",
                HeldModifiers { rwin: true, ..base },
                Some(VK_CONTROL as u16),
            ),
        ];
        for (chord, held, first_mask) in cases {
            let b = parse_bind(chord);
            let first = decide_h(&[b], held, true);
            let repeat = decide_h(&[b], held, false);
            assert_eq!(first, swallow_h(b.id, true, first_mask), "first {chord}");
            assert_eq!(repeat, swallow_h(b.id, false, None), "repeat {chord}");
            {
                let _guard = HOOK_STATE_TEST_LOCK.lock().unwrap();
                let _owner = OwnedHook::claim();
                let (mut first_sent, mut repeat_sent) = (None, None);
                assert_eq!(
                    resolve_action(first, None, |_| {}, |m| first_sent = Some(m)),
                    Verdict::Swallow
                );
                assert_eq!(
                    resolve_action(repeat, None, |_| {}, |m| repeat_sent = Some(m)),
                    Verdict::Swallow
                );
                assert_eq!(first_sent, first_mask, "delivered mask {chord}");
                assert_eq!(repeat_sent, None, "repeat mask {chord}");
            }
            assert_eq!(
                decide(
                    KeyMsg::Up,
                    0x48,
                    base,
                    false,
                    &bindings(&[b]),
                    0,
                    0,
                    0,
                    false,
                    None
                ),
                Action::Pass,
                "release {chord}"
            );
        }
    }

    #[test]
    fn altgr_retry_matches_only_ralt_bindings() {
        struct Case<'a> {
            label: &'a str,
            binds: &'a [HotkeyBind],
            held: HeldModifiers,
            expected: Option<HotkeyId>,
        }

        let base = HeldModifiers::default();
        let ralt = HeldModifiers { ralt: true, ..base };
        let altgr = HeldModifiers {
            lctrl: true,
            ralt: true,
            ..base
        };
        let us_ralt_shift = HeldModifiers {
            ralt: true,
            lshift: true,
            ..base
        };
        let altgr_shift = HeldModifiers {
            lshift: true,
            ..altgr
        };
        let lalt_ralt = HeldModifiers { lalt: true, ..ralt };
        let altgr_lalt = HeldModifiers {
            lalt: true,
            ..altgr
        };
        let lctrl_rctrl_ralt = HeldModifiers {
            rctrl: true,
            ..altgr
        };

        let ralt_b = parse_bind("RAlt+H");
        let ralt_shift_b = parse_bind("RAlt+Shift+H");
        let rctrl_ralt_b = parse_bind("RCtrl+RAlt+H");
        let ctrl_ralt_b = parse_bind("Ctrl+RAlt+H");
        let ralt_only = [ralt_b];
        let ralt_and_shift = [ralt_b, ralt_shift_b];
        let ralt_and_rctrl = [ralt_b, rctrl_ralt_b];
        let ralt_and_ctrl = [ralt_b, ctrl_ralt_b];
        let non_ralt = [
            parse_bind("Ctrl+H"),
            parse_bind("LCtrl+H"),
            parse_bind("Ctrl+Alt+H"),
            parse_bind("Ctrl+Shift+H"),
            parse_bind("Alt+H"),
        ];

        let cases = [
            Case {
                label: "non-RAlt pass on US RAlt",
                binds: &non_ralt,
                held: ralt,
                expected: None,
            },
            Case {
                label: "non-RAlt pass on AltGr",
                binds: &non_ralt,
                held: altgr,
                expected: None,
            },
            Case {
                label: "non-RAlt pass on US RAlt+Shift",
                binds: &non_ralt,
                held: us_ralt_shift,
                expected: None,
            },
            Case {
                label: "non-RAlt pass on AltGr+Shift",
                binds: &non_ralt,
                held: altgr_shift,
                expected: None,
            },
            Case {
                label: "non-RAlt pass on LAlt+RAlt",
                binds: &non_ralt,
                held: lalt_ralt,
                expected: None,
            },
            Case {
                label: "non-RAlt pass on AltGr+LAlt",
                binds: &non_ralt,
                held: altgr_lalt,
                expected: None,
            },
            Case {
                label: "RAlt+Shift works with synthetic LCtrl",
                binds: &ralt_and_shift,
                held: altgr_shift,
                expected: Some(ralt_shift_b.id),
            },
            Case {
                label: "RAlt alone rejects US RAlt+Shift",
                binds: &ralt_only,
                held: us_ralt_shift,
                expected: None,
            },
            Case {
                label: "RAlt alone rejects AltGr+Shift",
                binds: &ralt_only,
                held: altgr_shift,
                expected: None,
            },
            Case {
                label: "RAlt alone works with synthetic LCtrl without mask",
                binds: &ralt_only,
                held: altgr,
                expected: Some(ralt_b.id),
            },
            Case {
                label: "LCtrl+RCtrl+RAlt matches RCtrl+RAlt via retry",
                binds: &ralt_and_rctrl,
                held: lctrl_rctrl_ralt,
                expected: Some(rctrl_ralt_b.id),
            },
            Case {
                label: "LCtrl+RCtrl+RAlt rejects RAlt alone",
                binds: &ralt_only,
                held: lctrl_rctrl_ralt,
                expected: None,
            },
            Case {
                label: "Ctrl+RAlt beats RAlt when synthetic LCtrl observed",
                binds: &ralt_and_ctrl,
                held: altgr,
                expected: Some(ctrl_ralt_b.id),
            },
        ];

        for case in cases {
            let expected = case
                .expected
                .map_or(Action::Pass, |id| swallow_h(id, true, None));
            assert_eq!(
                decide_h(case.binds, case.held, true),
                expected,
                "{}",
                case.label
            );
        }
    }
}
