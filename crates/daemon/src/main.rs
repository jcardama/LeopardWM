#![windows_subsystem = "windows"]

mod animation_worker;
mod command_handler;
mod config;
mod daemon_log;
mod diagnostic_snapshot;
#[cfg(test)]
mod diagnostics_validation;
mod drag;
mod event_handler;
mod events;
mod floating_topmost;
mod gesture_diagnostics;
mod glazewm_compat;
mod helpers;
mod hotkey_resolution;
mod ipc_server;
mod keep_awake;
#[cfg(test)]
mod late_title_rule_tests;
mod layout_apply;
mod locale;
mod managed_lifetime;
#[cfg(test)]
mod managed_lifetime_tests;
mod monitors;
mod notify;
mod overview;
mod overview_strip;
mod persistence;
mod physical_placement;
mod quit_fallback;
mod recording;
mod recreated_window_slot;
#[cfg(test)]
mod recreated_window_slot_tests;
mod release;
#[cfg(test)]
mod release_tests;
mod scratchpad;
mod settings;
mod startup;
mod state;
mod sticky;
mod temporary_ignore;
#[cfg(test)]
mod temporary_ignore_tests;
#[cfg(test)]
mod tests;
mod transitions;
mod tray;
mod ui_sync;
mod update_check;
mod window_rules;
mod workspace_ipc;
#[cfg(test)]
mod workspace_ipc_tests;

use ipc_server::*;
use leopardwm_ipc::log_text;
use startup::*;
use state::*;

use anyhow::Result;
use clap::Parser;
use config::Config;
use layout_apply::AnimationPlacementResult;
use leopardwm_core_layout::Rect;
use leopardwm_ipc::{pipe_name_candidates, preferred_pipe_name, IpcCommand, IpcResponse};
use leopardwm_platform_win32::{
    enumerate_monitors, enumerate_windows, format_hotkey, install_event_hooks,
    install_keyboard_hook, install_mouse_hook, overlay::OverlayWindow,
    register_gestures_with_raw_input, register_system_events, restore_windows_moved_offscreen,
    set_display_change_sender, set_dpi_awareness, set_power_state_sender, set_recording,
    set_session_end_handler, uncloak_all_visible_windows, wait_for_window_style_requests,
    GestureEvent, HotkeyBind, HotkeyId, KeyboardHookEvent, KeyboardHookHandle, Modifiers,
    MonitorId, MonitorInfo, MouseHookHandle, WindowEvent,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex};
use tracing::{debug, error, info, warn, Level};

/// Command-line arguments for the daemon binary.
#[derive(Parser, Debug, Clone)]
#[command(name = "leopardwm", about = "LeopardWM tiling window manager daemon")]
pub struct Args {
    /// Disable global hotkey registration
    #[arg(long)]
    pub no_hotkeys: bool,
    /// Safe mode: disables global hotkey registration
    #[arg(long)]
    pub safe_mode: bool,
}

impl Args {
    pub fn skip_hotkeys(&self) -> bool {
        self.no_hotkeys || self.safe_mode
    }
}

pub(crate) use events::DaemonEvent;

/// Retry count for shutdown visibility recovery when an apply worker fails to exit in time.
const SHUTDOWN_RECOVERY_RETRY_ATTEMPTS: usize = 3;
/// Delay between additional shutdown visibility recovery attempts.
const SHUTDOWN_RECOVERY_RETRY_DELAY: Duration = Duration::from_millis(250);
/// Final bounded wait per lingering apply worker before daemon exit.
const SHUTDOWN_FINAL_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Time the shutdown path gives topmost demotion before style and geometry recovery.
const SHUTDOWN_TOPMOST_BUDGET: Duration = Duration::from_millis(200);
/// Maximum session-end wait for an in-flight animation frame to finish queuing placements.
const SESSION_END_ANIMATION_BARRIER_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShutdownMode {
    Graceful,
    PanicRevert,
}

impl ShutdownMode {
    fn should_save_state(self) -> bool {
        matches!(self, Self::Graceful)
    }

    fn label(self) -> &'static str {
        match self {
            Self::Graceful => "graceful",
            Self::PanicRevert => "panic_revert",
        }
    }
}

fn shutdown_mode_for_command(cmd: &IpcCommand) -> Option<ShutdownMode> {
    match cmd {
        IpcCommand::Stop => Some(ShutdownMode::Graceful),
        IpcCommand::PanicRevert => Some(ShutdownMode::PanicRevert),
        _ => None,
    }
}

fn restore_windows_for_session_end<DemoteTopmost, WaitAnimation, RestoreSnap, RestoreVisibility>(
    event_tx: &mpsc::Sender<DaemonEvent>,
    apply_worker_cancelled: &std::sync::atomic::AtomicBool,
    apply_epoch: &std::sync::atomic::AtomicU64,
    demote_topmost: DemoteTopmost,
    wait_animation: WaitAnimation,
    restore_snap: RestoreSnap,
    restore_visibility: RestoreVisibility,
) where
    DemoteTopmost: FnOnce(),
    WaitAnimation: FnOnce(),
    RestoreSnap: FnOnce(),
    RestoreVisibility: FnOnce(),
{
    apply_worker_cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
    apply_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    // Floats come down before any style or geometry recovery touches them.
    demote_topmost();
    wait_animation();
    restore_snap();
    restore_visibility();
    let _ = event_tx.try_send(DaemonEvent::Shutdown);
}

async fn setup_daemon_runtime(
    state: &Arc<Mutex<AppState>>,
) -> (
    mpsc::Sender<DaemonEvent>,
    mpsc::Receiver<DaemonEvent>,
    animation_worker::AnimationWorkerHandle,
) {
    let (event_tx, event_rx) = mpsc::channel::<DaemonEvent>(100);
    let (apply_worker_cancelled, apply_epoch) = {
        let state = state.lock().await;
        (
            state.apply_worker_cancelled.clone(),
            state.apply_epoch.clone(),
        )
    };
    let animation_worker = animation_worker::AnimationWorkerHandle::spawn(
        event_tx.clone(),
        apply_worker_cancelled.clone(),
    )
    .expect("Failed to spawn animation worker");
    let animation_worker_control = animation_worker.control();
    state.lock().await.animation_worker_control = Some(animation_worker_control.clone());

    let session_end_event_tx = event_tx.clone();
    if let Err(e) = set_session_end_handler(Arc::new(move || {
        leopardwm_platform_win32::floating_topmost::begin_recovery();
        leopardwm_platform_win32::stop_modifier_drag();
        restore_windows_for_session_end(
            &session_end_event_tx,
            &apply_worker_cancelled,
            &apply_epoch,
            || {
                leopardwm_platform_win32::floating_topmost::recover(
                    leopardwm_platform_win32::floating_topmost::Scope::Desktop,
                    None,
                )
            },
            || {
                if !animation_worker_control.wait_for_barrier(SESSION_END_ANIMATION_BARRIER_TIMEOUT)
                {
                    warn!("Animation worker did not reach the session-end barrier before recovery");
                }
            },
            leopardwm_platform_win32::restore_maximizebox_panic_recovery,
            uncloak_all_visible_windows,
        );
    })) {
        warn!(
            "Failed to register session-end recovery: {}. Windows may remain off-screen after sign-out or shutdown.",
            e
        );
    }
    (event_tx, event_rx, animation_worker)
}

/// Restore synchronously without the AppState lock before sending Shutdown; a
/// wedged worker must not consume the OS console-close budget. Keep listening
/// so repeated signals repeat the idempotent recovery instead of falling through
/// to default handlers.
///
/// Logoff/shutdown console signals reach services only. Interactive session end
/// uses the hidden system-event window's synchronous WM_ENDSESSION handler.
fn install_console_control_signal_handlers(
    event_tx: mpsc::Sender<DaemonEvent>,
    apply_worker_cancelled: Arc<std::sync::atomic::AtomicBool>,
    apply_epoch: Arc<std::sync::atomic::AtomicU64>,
) {
    tokio::spawn(async move {
        let mut close = match tokio::signal::windows::ctrl_close() {
            Ok(s) => Some(s),
            Err(e) => {
                warn!("Failed to install ctrl_close handler: {}", e);
                None
            }
        };
        let mut brk = match tokio::signal::windows::ctrl_break() {
            Ok(s) => Some(s),
            Err(e) => {
                warn!("Failed to install ctrl_break handler: {}", e);
                None
            }
        };
        let mut logoff = match tokio::signal::windows::ctrl_logoff() {
            Ok(s) => Some(s),
            Err(e) => {
                warn!("Failed to install ctrl_logoff handler: {}", e);
                None
            }
        };
        let mut shutdown_sig = match tokio::signal::windows::ctrl_shutdown() {
            Ok(s) => Some(s),
            Err(e) => {
                warn!("Failed to install ctrl_shutdown handler: {}", e);
                None
            }
        };
        let mut ctrlc = match tokio::signal::windows::ctrl_c() {
            Ok(s) => Some(s),
            Err(e) => {
                warn!("Failed to install ctrl_c handler: {}", e);
                None
            }
        };

        if close.is_none()
            && brk.is_none()
            && logoff.is_none()
            && shutdown_sig.is_none()
            && ctrlc.is_none()
        {
            warn!("No console control signal handlers installed");
            return;
        }

        loop {
            let source = tokio::select! {
                _ = async {
                    match close.as_mut() {
                        Some(s) => s.recv().await,
                        None => std::future::pending().await,
                    }
                } => "ctrl_close",
                _ = async {
                    match brk.as_mut() {
                        Some(s) => s.recv().await,
                        None => std::future::pending().await,
                    }
                } => "ctrl_break",
                _ = async {
                    match logoff.as_mut() {
                        Some(s) => s.recv().await,
                        None => std::future::pending().await,
                    }
                } => "ctrl_logoff",
                _ = async {
                    match shutdown_sig.as_mut() {
                        Some(s) => s.recv().await,
                        None => std::future::pending().await,
                    }
                } => "ctrl_shutdown",
                _ = async {
                    match ctrlc.as_mut() {
                        Some(s) => s.recv().await,
                        None => std::future::pending().await,
                    }
                } => "ctrl_c",
            };

            // Latch cancellation before restore. uncloak drains the cloaked
            // sets that suppress LOCATIONCHANGE, and nothing arms
            // moved_or_resized_suppression here — so restore's own
            // SetWindowPos would otherwise re-enter apply_layout via
            // on_window_moved_or_resized and re-park windows at the sentinel.
            // Do not lock AppState: a wedged apply worker could burn the OS budget.
            leopardwm_platform_win32::floating_topmost::begin_recovery();
            leopardwm_platform_win32::stop_modifier_drag();
            apply_worker_cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
            apply_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            leopardwm_platform_win32::floating_topmost::recover(
                leopardwm_platform_win32::floating_topmost::Scope::Desktop,
                None,
            );
            uncloak_all_visible_windows();
            if source == "ctrl_c" {
                info!("Ctrl+C received; restored off-screen windows, initiating shutdown...");
            } else {
                info!(
                    "Console control signal ({}) received; restored off-screen windows, initiating shutdown...",
                    source
                );
            }
            let _ = event_tx.send(DaemonEvent::Shutdown).await;
        }
    });
}
struct HotkeyState {
    /// System-event window (display/work-area/power/session-end); kept alive for
    /// its message pump. Independent of hotkeys.
    handle: Option<leopardwm_platform_win32::SystemEventHandle>,
    /// Low-level keyboard hook: LeopardWM's sole hotkey matcher. `None` only
    /// when installation failed.
    hook: Option<KeyboardHookHandle>,
    mapping: HashMap<HotkeyId, IpcCommand>,
    /// Binding generation of the binds `mapping` was built from. The hook
    /// stamps it on every hotkey it emits, so a press queued before a reload
    /// is told apart from one matched against the new binds.
    generation: u64,
    requested_count: usize,
    /// Number of hotkeys the hook is matching (equals `requested_count` when
    /// the hook installed, 0 when it failed).
    registered_count: usize,
    /// Binds Windows reserves below the hook (e.g. Win+L), in display form.
    /// Shown as a warning in the Settings hotkeys tab.
    failed_binds: Vec<String>,
    /// True while hotkey matching is suspended for the Settings recorder.
    recording: bool,
}

fn quick_toggle_state(config: &Config) -> tray::QuickToggleState {
    tray::QuickToggleState {
        language: config.appearance.language.clone(),
        active_border: config.appearance.active_border,
        focus_new_windows: config.behavior.focus_new_windows,
        focus_follows_mouse: config.behavior.focus_follows_mouse,
        keep_awake: config.behavior.keep_awake,
        taskbar_buttons: match config.behavior.taskbar_buttons {
            config::TaskbarButtons::HideOffscreen => tray::TASKBAR_HIDE_OFFSCREEN,
            config::TaskbarButtons::HideInactiveWorkspaces => {
                tray::TASKBAR_HIDE_INACTIVE_WORKSPACES
            }
            config::TaskbarButtons::ShowAll => tray::TASKBAR_SHOW_ALL,
        },
        auto_start: leopardwm_platform_win32::autostart::get_autostart().unwrap_or(false),
        centering_mode: match config.layout.centering_mode {
            config::CenteringModeConfig::Center => tray::CENTERING_CENTER,
            config::CenteringModeConfig::JustInView => tray::CENTERING_JUST_IN_VIEW,
            config::CenteringModeConfig::OnOverflow => tray::CENTERING_ON_OVERFLOW,
        },
        center_columns: match config.layout.center_columns.center_columns {
            config::CenterColumnsConfig::Off => tray::CENTER_COLUMNS_OFF,
            config::CenterColumnsConfig::Single => tray::CENTER_COLUMNS_SINGLE,
            config::CenterColumnsConfig::Fit => tray::CENTER_COLUMNS_FIT,
        },
        placement_mode: match config.behavior.new_window_placement {
            config::NewWindowPlacement::NewColumn => tray::PLACEMENT_NEW_COLUMN,
            config::NewWindowPlacement::InColumn => tray::PLACEMENT_IN_COLUMN,
        },
    }
}

fn sync_tray_toggles(tray_manager: &Option<tray::TrayManager>, config: &Config) {
    if let Some(ref mgr) = tray_manager {
        mgr.update_quick_toggles(&quick_toggle_state(config));
    }
}

fn sync_tray_after_quick_toggle(tray_manager: &Option<tray::TrayManager>, state: &mut AppState) {
    sync_tray_toggles(tray_manager, &state.config);
    settings::push_tray_config(&state.config);
    // Tray saves rewrite the config file, which can clear unknown keys and rejections.
    state.settings_health_dirty = true;
}

async fn reload_config_and_hotkeys(ctx: &mut EventLoopCtx<'_>) {
    let state = ctx.state;
    let hotkey_state = &mut *ctx.hotkey_state;
    let event_tx = ctx.event_tx;
    let tray_manager = ctx.tray_manager;
    let snap_hint_overlay = ctx.snap_hint_overlay;
    let mouse_hook_handle = &mut *ctx.mouse_hook_handle;
    let keep_awake = ctx.keep_awake;
    let glazewm_compat = &mut *ctx.glazewm_compat;
    let new_config = {
        let state = state.lock().await;
        state.config.clone()
    };
    keep_awake.set(new_config.behavior.keep_awake);
    glazewm_compat
        .configure(&new_config.glazewm_compat, event_tx.clone())
        .await;
    apply_hotkey_config(hotkey_state, &new_config, event_tx);
    sync_mouse_hook(
        new_config.behavior.focus_follows_mouse,
        mouse_hook_handle,
        event_tx,
    );
    // Refresh the rejected-hotkey warning in an open settings window so it
    // reflects the new registration instead of the snapshot taken at open.
    settings::push_failed_binds(&hotkey_state.failed_binds);
    {
        let mut state = state.lock().await;
        state.settings_failed_binds = hotkey_state.failed_binds.clone();
        state.keyboard_hook_unavailable = hotkey_state.hook.is_none();
        state.settings_health_dirty = true;
    }
    sync_tray_toggles(tray_manager, &new_config);
    if let Some(manager) = tray_manager {
        let state = state.lock().await;
        manager.update_tooltip(
            state.all_managed_window_ids().len(),
            state.monitors.len(),
            state.paused,
            Some((hotkey_state.registered_count, hotkey_state.requested_count)),
            (state.active_workspace_idx(state.focused_monitor) + 1) as u8,
        );
    }
    settings::push_locale(&new_config.appearance.language);
    if let Some(ref overlay) = snap_hint_overlay {
        overlay.set_opacity(new_config.snap_hints.opacity);
    }
}

async fn finish_successful_config_reload(ctx: &mut EventLoopCtx<'_>) {
    reload_config_and_hotkeys(ctx).await;
    settings::push_reload_config(&ctx.state.lock().await.config);
    info!("Hotkeys reloaded after config reload");
}

/// Point the daemon at `config`'s hotkeys. The installed hook is rebound in
/// place, which keeps the key state it tracks across the reload: a hook
/// reinstall would lose any key release that lands between the old hook and
/// the new one. Only a missing hook, or one that no longer owns the keyboard,
/// is rebuilt from scratch.
fn apply_hotkey_config(
    hotkey_state: &mut HotkeyState,
    config: &Config,
    event_tx: &mpsc::Sender<DaemonEvent>,
) {
    let resolved = resolve_hotkey_binds(config);
    let rebound = hotkey_state
        .hook
        .as_ref()
        .and_then(|hook| hook.rebind(resolved.binds.clone()));
    let Some(generation) = rebound else {
        let was_recording = hotkey_state.recording;
        // Drop both handles BEFORE install_hotkeys rebuilds them: assignment drops
        // the old HotkeyState last, so an unhook-then-reinstall must happen here
        // or the keyboard hook's double-install guard would reject the new one.
        hotkey_state.handle = None;
        hotkey_state.hook = None;
        *hotkey_state = install_hotkeys(resolved, event_tx.clone());
        if was_recording {
            set_recording(true);
            hotkey_state.recording = true;
        }
        return;
    };
    // A reload used to recreate this window, so one that failed to open earlier
    // is retried here.
    if hotkey_state.handle.is_none() {
        hotkey_state.handle = setup_system_event_handle();
    }
    let requested_count = resolved.binds.len();
    log_hook_outcome(true, requested_count);
    hotkey_state.mapping = resolved.mapping;
    hotkey_state.generation = generation;
    hotkey_state.requested_count = requested_count;
    hotkey_state.registered_count = requested_count;
    hotkey_state.failed_binds = resolved.failed_binds;
}

/// A parsed binding: its id, display string, modifiers, and virtual key.
type BindInfo = (HotkeyId, String, Modifiers, u32);

/// Combos Windows reserves below the user-mode keyboard hook (handled on the
/// secure desktop / by the shell), so we can never intercept them: `Win+L`
/// (lock) and `Ctrl+Alt+Del`. Best-effort, not exhaustive — the InfoBar copy
/// says "likely unsupported," not authoritative.
fn is_os_protected(m: Modifiers, vk: u32) -> bool {
    use leopardwm_platform_win32::vk as keys;
    const VK_DELETE: u32 = 0x2E;
    let win_only = m.win && !m.ctrl && !m.alt && !m.shift;
    let ctrl_alt = m.ctrl && m.alt && !m.win && !m.shift;
    (win_only && vk == keys::L) || (ctrl_alt && vk == VK_DELETE)
}

fn protected_binds(bind_labels: &[BindInfo]) -> Vec<String> {
    bind_labels
        .iter()
        .filter(|(_, _, m, vk)| is_os_protected(*m, *vk))
        .map(|(_, label, _, _)| label.clone())
        .collect()
}

fn forward_keyboard_event(event: KeyboardHookEvent) -> DaemonEvent {
    match event {
        KeyboardHookEvent::Hotkey(event, foreground, generation) => {
            DaemonEvent::Hotkey(event, foreground, generation)
        }
        KeyboardHookEvent::Recorded { modifiers, vk } => {
            DaemonEvent::RecordedHotkey { modifiers, vk }
        }
    }
}

fn install_hotkey_hook(
    binds: Vec<HotkeyBind>,
    event_tx: mpsc::Sender<DaemonEvent>,
) -> Option<KeyboardHookHandle> {
    match install_keyboard_hook(binds) {
        Ok((handle, rx)) => {
            if let Err(e) = std::thread::Builder::new()
                .name("hotkey-fwd".to_string())
                .spawn(move || {
                    while let Ok(event) = rx.recv() {
                        let event = forward_keyboard_event(event);
                        if event_tx.blocking_send(event).is_err() {
                            break;
                        }
                    }
                })
            {
                // Dropping the handle unhooks: a hook whose events nobody forwards
                // must not stay installed, so a reload reinstalls it.
                warn!("Failed to spawn hotkey-fwd thread: {}", e);
                return None;
            }
            Some(handle)
        }
        Err(e) => {
            warn!("Failed to install keyboard hook: {}", e);
            None
        }
    }
}

fn setup_input_hooks(
    config: &Config,
    event_tx: mpsc::Sender<DaemonEvent>,
    skip_hotkeys: bool,
) -> (
    HotkeyState,
    Option<leopardwm_platform_win32::MousePressHookHandle>,
) {
    let hotkeys = if skip_hotkeys {
        info!("Hotkeys disabled by command-line flag");
        HotkeyState {
            handle: setup_system_event_handle(),
            hook: None,
            mapping: HashMap::new(),
            generation: 0,
            requested_count: 0,
            registered_count: 0,
            failed_binds: Vec::new(),
            recording: false,
        }
    } else {
        install_hotkeys(resolve_hotkey_binds(config), event_tx)
    };
    let mouse_presses = match leopardwm_platform_win32::install_mouse_press_hook() {
        Ok(handle) => Some(handle),
        Err(error) => {
            warn!(
                "Mouse press hook unavailable; post-admission maximize restores are disabled: {}",
                error
            );
            None
        }
    };
    (hotkeys, mouse_presses)
}

fn setup_system_event_handle() -> Option<leopardwm_platform_win32::SystemEventHandle> {
    match register_system_events() {
        Ok(handle) => Some(handle),
        Err(e) => {
            warn!("Failed to create system-event window: {}", e);
            None
        }
    }
}

/// What a config asks the keyboard hook to match.
struct ResolvedHotkeys {
    binds: Vec<HotkeyBind>,
    mapping: HashMap<HotkeyId, IpcCommand>,
    /// Binds Windows reserves below the hook, in display form.
    failed_binds: Vec<String>,
}

fn resolve_hotkey_binds(config: &Config) -> ResolvedHotkeys {
    let resolved = hotkey_resolution::resolve_hotkeys(&config.hotkeys);
    let mut binds: Vec<HotkeyBind> = Vec::new();
    let mut mapping = HashMap::new();
    let mut bind_labels: Vec<BindInfo> = Vec::new();

    for issue in &resolved.issues {
        warn!(
            "Hotkey {} -> {}: {}",
            log_text::text(&issue.binding),
            log_text::text(&issue.action_id),
            log_text::text(&issue.message)
        );
    }
    for overlap in &resolved.overlaps {
        info!("Hotkey overlap: {}", log_text::text(overlap));
    }
    // Include blocked F-key triggers to preserve the hook's modifier mask.
    // Resolution already deduplicated physical IDs, including across aliases.
    for entry in resolved.bindings {
        let HotkeyBind {
            modifiers, vk, id, ..
        } = entry.hook_binding;
        debug!(
            "Configured hotkey {}: {} -> {:?}",
            id,
            log_text::text(&entry.binding),
            entry.command
        );
        binds.push(entry.hook_binding);
        mapping.insert(id, entry.command);
        bind_labels.push((id, entry.binding, modifiers, vk));
    }

    let failed_binds = protected_binds(&bind_labels);
    if !failed_binds.is_empty() {
        warn!(
            "These hotkeys are reserved by Windows and can't be intercepted: {}",
            log_text::text(failed_binds.join(", "))
        );
    }
    ResolvedHotkeys {
        binds,
        mapping,
        failed_binds,
    }
}

fn log_hook_outcome(installed: bool, requested_count: usize) {
    if installed && requested_count == 0 {
        info!("Keyboard hook installed in pass-through mode for Settings recording");
    } else if installed {
        info!(
            "Matching {} global hotkeys via the keyboard hook",
            requested_count
        );
    } else {
        warn!("Keyboard hook unavailable; global shortcuts are disabled.");
    }
}

fn install_hotkeys(resolved: ResolvedHotkeys, event_tx: mpsc::Sender<DaemonEvent>) -> HotkeyState {
    let ResolvedHotkeys {
        binds,
        mapping,
        failed_binds,
    } = resolved;
    let requested_count = binds.len();

    // The system-event window (display/work-area/power/session-end) is
    // independent of hotkeys; create it regardless so notifications arrive.
    let handle = setup_system_event_handle();

    if binds.is_empty() {
        info!(
            "No hotkeys configured; installing pass-through keyboard hook for Settings recording"
        );
    }

    let hook = install_hotkey_hook(binds, event_tx);
    log_hook_outcome(hook.is_some(), requested_count);
    let generation = hook
        .as_ref()
        .map_or(0, KeyboardHookHandle::initial_binding_generation);
    let registered_count = if hook.is_some() { requested_count } else { 0 };

    HotkeyState {
        handle,
        hook,
        mapping,
        generation,
        requested_count,
        registered_count,
        failed_binds,
        recording: false,
    }
}

async fn run_shutdown_cleanup(
    state: &Arc<Mutex<AppState>>,
    mode: ShutdownMode,
    quit_fallback: &quit_fallback::QuitFallback,
) {
    recording::stop_on_exit();
    quit_fallback.started();
    info!("Running {} shutdown cleanup", mode.label());

    // Terminal: every caller ends the process. Demote first, bounded, and never
    // reconcile again; the latch keeps the writer from promoting after this.
    leopardwm_platform_win32::floating_topmost::begin_recovery();
    leopardwm_platform_win32::stop_modifier_drag();
    leopardwm_platform_win32::floating_topmost::recover(
        leopardwm_platform_win32::floating_topmost::Scope::Desktop,
        Some(std::time::Instant::now() + SHUTDOWN_TOPMOST_BUDGET),
    );
    state.lock().await.topmost_memo = None;

    let (managed_window_ids, pending_apply_workers, apply_timeout) = {
        let mut state = state.lock().await;
        state.skip_orderly_quit_recovery = mode == ShutdownMode::PanicRevert;
        // Restore WS_MAXIMIZEBOX before visibility recovery so Windows allows resize
        state.restore_snap_for_all_windows();
        let pending_apply_workers = state.begin_shutdown_or_revert();
        if mode.should_save_state() {
            if let Err(e) = state.save_state() {
                warn!("Failed to save workspace state: {}", log_text::text(e));
            }
        }
        (
            state.all_managed_window_ids(),
            pending_apply_workers,
            state.layout_apply_timeout,
        )
    };

    let mut pending_workers = pending_apply_workers
        .into_iter()
        .map(Some)
        .collect::<Vec<_>>();

    let mut timed_out_workers = 0usize;
    for worker in &mut pending_workers {
        if !join_with_timeout(worker, apply_timeout) {
            warn!(
                "Timed-out apply worker did not exit before {} cleanup; continuing with best effort",
                mode.label()
            );
            timed_out_workers += 1;
        }
    }
    pending_workers.retain(Option::is_some);

    if !wait_for_window_style_requests(apply_timeout) {
        warn!(
            "Timed out waiting for window style restores before {} visibility recovery; continuing",
            mode.label()
        );
        leopardwm_platform_win32::restore_maximizebox_panic_recovery();
    }
    let run_recovery = async |label: &str| {
        if mode == ShutdownMode::Graceful {
            let (current_managed, stale_managed) =
                state.lock().await.managed_window_ids_for_orderly_quit();
            run_orderly_quit_visibility_recovery(&current_managed, &stale_managed, label);
        } else {
            run_visibility_recovery_pass(&managed_window_ids, label);
        }
    };
    run_recovery(mode.label()).await;

    if !pending_workers.is_empty() {
        for attempt in 1..=SHUTDOWN_RECOVERY_RETRY_ATTEMPTS {
            tokio::time::sleep(SHUTDOWN_RECOVERY_RETRY_DELAY).await;
            for worker in &mut pending_workers {
                let _ = join_with_timeout(worker, SHUTDOWN_RECOVERY_RETRY_DELAY);
            }
            pending_workers.retain(Option::is_some);
            info!(
                "Running additional {} cleanup visibility recovery pass {}/{} after {} timed-out apply worker(s)",
                mode.label(),
                attempt,
                SHUTDOWN_RECOVERY_RETRY_ATTEMPTS,
                timed_out_workers.max(pending_workers.len())
            );
            run_recovery(mode.label()).await;
            if pending_workers.is_empty() {
                break;
            }
        }
    }

    if !pending_workers.is_empty() {
        warn!(
            "{} timed-out apply worker(s) still running after {} cleanup retries; running final bounded joins before exit",
            pending_workers.len(),
            mode.label()
        );
        for worker in &mut pending_workers {
            let _ = join_with_timeout(worker, SHUTDOWN_FINAL_JOIN_TIMEOUT);
        }
        pending_workers.retain(Option::is_some);
        run_recovery(mode.label()).await;
        if !pending_workers.is_empty() {
            warn!(
                "{} timed-out apply worker(s) still running after final {} bounded joins ({} ms each); exiting without detached recovery threads",
                pending_workers.len(),
                mode.label(),
                SHUTDOWN_FINAL_JOIN_TIMEOUT.as_millis()
            );
        }
    }
}

async fn stop_animation_worker_and_run_recovery(
    animation_worker: animation_worker::AnimationWorkerHandle,
    state: &Arc<Mutex<AppState>>,
    event_rx: mpsc::Receiver<DaemonEvent>,
) {
    // Alive-but-undrained event_rx lets a full channel wedge the worker on
    // blocking_send, so it never observes Shutdown and Drop's join hangs.
    // Closing first makes those sends fail promptly.
    drop(event_rx);

    let mut thread = animation_worker.into_shutdown_join_handle();
    if !join_with_timeout(&mut thread, SHUTDOWN_FINAL_JOIN_TIMEOUT) {
        warn!(
            "Animation worker did not exit within {} ms; continuing post-animation recovery",
            SHUTDOWN_FINAL_JOIN_TIMEOUT.as_millis()
        );
    }

    // On join timeout the worker is detached, not stopped, so it can still
    // dequeue buffered frames — those are no-ops only because
    // begin_shutdown_or_revert latched apply_worker_cancelled. Async
    // SWP_ASYNCWINDOWPOS work and timed-out apply workers may still complete.
    let state = state.lock().await;
    if !state.skip_orderly_quit_recovery {
        let (managed_windows, stale_managed_ids) = state.managed_window_ids_for_orderly_quit();
        drop(state);
        run_orderly_quit_visibility_recovery(
            &managed_windows,
            &stale_managed_ids,
            "post-animation-worker",
        );
    } else {
        let managed_window_ids = state.all_managed_window_ids();
        drop(state);
        run_visibility_recovery_pass(&managed_window_ids, "post-animation-worker");
    }
}

/// Reposition the resize overlay directly on a DwmFlush-aligned thread to avoid
/// a channel round-trip on each preview frame.
fn resize_preview_animation_loop(
    overlay_hwnd: isize,
    start: leopardwm_core_layout::Rect,
    target: leopardwm_core_layout::Rect,
    cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    active: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    use windows::Win32::Graphics::Dwm::DwmFlush;

    active.store(true, Ordering::Release);
    let start_time = std::time::Instant::now();
    let duration_ms = crate::state::RESIZE_PREVIEW_DURATION_MS;

    loop {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let elapsed = start_time.elapsed().as_millis() as u64;
        let done = elapsed >= duration_ms;
        let t = (elapsed as f64 / duration_ms as f64).clamp(0.0, 1.0);
        let t = 1.0 - (1.0 - t).powi(3);
        let rect = leopardwm_core_layout::Rect::new(
            crate::state::lerp_i32(start.x, target.x, t),
            crate::state::lerp_i32(start.y, target.y, t),
            crate::state::lerp_i32(start.width, target.width, t),
            crate::state::lerp_i32(start.height, target.height, t),
        );
        leopardwm_platform_win32::overlay::reposition_overlay(overlay_hwnd, rect);
        if done {
            break;
        }
        // Wait for next vsync — smooth timing without busy-spinning.
        let _ = unsafe { DwmFlush() };
    }

    active.store(false, Ordering::Release);
}

struct EventLoopCtx<'a> {
    quit_fallback: &'a quit_fallback::QuitFallback,
    state: &'a Arc<Mutex<AppState>>,
    event_tx: &'a mpsc::Sender<DaemonEvent>,
    hotkey_state: &'a mut HotkeyState,
    tray_manager: &'a Option<tray::TrayManager>,
    snap_hint_overlay: &'a Option<OverlayWindow>,
    settings_sync_tx: &'a Arc<std::sync::mpsc::Sender<settings::SettingsEvent>>,
    settings_handle: &'a mut Option<settings::SettingsWindowHandle>,
    animation_worker: &'a animation_worker::AnimationWorkerHandle,
    animation_active: &'a mut bool,
    last_frame_instant: &'a mut Option<std::time::Instant>,
    snap_hint_timer_handle: &'a mut Option<tokio::task::JoinHandle<()>>,
    focus_follows_mouse_timer: &'a mut Option<tokio::task::JoinHandle<()>>,
    display_change_timer: &'a mut Option<tokio::task::JoinHandle<()>>,
    idle_layout_reapply_timer: &'a mut Option<tokio::task::JoinHandle<()>>,
    display_change_apply_retry_timer: &'a mut Option<(u64, tokio::task::JoinHandle<()>)>,
    mouse_hook_handle: &'a mut Option<MouseHookHandle>,
    keep_awake: &'a keep_awake::KeepAwake,
    gestures: &'a mut GestureRuntime,
    glazewm_compat: &'a mut glazewm_compat::Server,
}

async fn sync_pending_layout_apply_timeout_ui(
    state: &Arc<Mutex<AppState>>,
    tray_manager: &Option<tray::TrayManager>,
    hotkey_state: &HotkeyState,
) {
    let pending = {
        let mut state = state.lock().await;
        state.take_layout_apply_timeout_report().map(|report| {
            let window_count = state.all_managed_window_ids().len();
            let monitor_count = state.monitors.len();
            let active_workspace = (state.active_workspace_idx(state.focused_monitor) + 1) as u8;
            (
                report,
                state.paused,
                window_count,
                monitor_count,
                active_workspace,
            )
        })
    };
    let Some((report, paused, window_count, monitor_count, active_workspace)) = pending else {
        return;
    };
    if !paused {
        return;
    }

    if let Some(manager) = tray_manager {
        manager.update_pause_text(true);
        manager.update_tooltip(
            window_count,
            monitor_count,
            true,
            Some((hotkey_state.registered_count, hotkey_state.requested_count)),
            active_workspace,
        );
    }

    let language = state.lock().await.config.appearance.language.clone();
    notify::show_toast(
        &locale::text(&language, "notification.tiling_paused.title"),
        &locale::format(
            &language,
            "notification.tiling_paused.body",
            &[("seconds", &report.timeout.as_secs().to_string())],
        ),
    );
}

fn prepare_initial_layout(state: &mut AppState) {
    state.prepare_inactive_workspace_windows();
}

async fn apply_initial_layout(
    state: &Arc<Mutex<AppState>>,
    tray_manager: &Option<tray::TrayManager>,
    hotkey_state: &HotkeyState,
) {
    {
        let mut state = state.lock().await;
        // Startup runs after duplicate-instance detection, so any record left
        // behind belongs to a daemon that is gone.
        state.adopt_orphaned_floating_topmost();
        prepare_initial_layout(&mut state);
        if let Err(e) = state.apply_layout() {
            warn!("Failed to apply initial layout: {}", e);
        }
        for wid in state.all_managed_window_ids() {
            leopardwm_platform_win32::taskbar::taskbar_restore(wid);
        }
        state.sync_taskbar_buttons();
        state.sync_foreground_window();
        state.reconcile_floating_topmost(true);
    }
    sync_pending_layout_apply_timeout_ui(state, tray_manager, hotkey_state).await;
}

struct LoggingState {
    health: daemon_log::LogHealth,
    _recording_guard: recording::Guard,
}

fn bootstrap_config() -> Result<(
    Config,
    Vec<config::ConfigWarning>,
    Option<gesture_diagnostics::GestureCaptureHandle>,
    LoggingState,
)> {
    // Set DPI awareness before any window/GDI operations
    if set_dpi_awareness() {
        eprintln!("[leopardwm] DPI awareness set to Per-Monitor Aware V2");
    } else {
        eprintln!("[leopardwm] Warning: Failed to set DPI awareness (may already be set)");
    }

    match config::ensure_config_on_disk() {
        Ok(Some(path)) => eprintln!(
            "[leopardwm] Created default config: {}",
            log_text::path(path.display())
        ),
        Ok(None) => {}
        Err(e) => eprint!(
            "{}",
            log_text::error_record(format_args!(
                "Could not create config file: {}",
                log_text::text(format_args!("{e:#}"))
            ))
        ),
    }

    // Load configuration first (needed for log level)
    let mut config = Config::load().unwrap_or_else(|e| {
        // Can't use tracing yet, fall back to eprintln
        eprint!(
            "{}",
            log_text::error_record(format_args!(
                "Failed to load configuration: {}. Using defaults.",
                log_text::text(format_args!("{e:#}"))
            ))
        );
        Config::default()
    });

    let log_level = match config.behavior.log_level.to_lowercase().as_str() {
        "trace" => Level::TRACE,
        "debug" => Level::DEBUG,
        "info" => Level::INFO,
        "warn" => Level::WARN,
        "error" => Level::ERROR,
        _ => Level::INFO,
    };
    // Clamp capture duration before logging init; validate() repeats the same
    // bound for the in-memory config. Zero does not open or truncate a file.
    let capture_secs =
        config::clamp_diagnostic_capture_secs(config.gestures.diagnostic_capture_secs);
    let (capture_handle, log_health, recording_guard) =
        init_logging(log_level, &config, capture_secs)?;

    let config_warnings = config.validate();
    for w in &config_warnings {
        warn!("Config: {} - {}", w.field, log_text::text(&w.message));
    }

    Ok((
        config,
        config_warnings,
        capture_handle,
        LoggingState {
            health: log_health,
            _recording_guard: recording_guard,
        },
    ))
}

/// Install stdout + daemon-log layers at the configured level, and optionally a
/// dedicated gesture-capture layer that can record TRACE on
/// `leopardwm::gesture_diag` while general logging stays at INFO.
fn init_logging(
    log_level: Level,
    config: &Config,
    capture_secs: u64,
) -> Result<(
    Option<gesture_diagnostics::GestureCaptureHandle>,
    daemon_log::LogHealth,
    recording::Guard,
)> {
    use tracing_subscriber::prelude::*;
    let log_dir = leopardwm_ipc::log_dir();
    let (file_appender, log_health) = daemon_log::open(&log_dir, log_level);
    let capture_handle = if capture_secs > 0 {
        gesture_diagnostics::start_capture(
            &log_dir,
            gesture_diagnostics::CaptureHeader {
                version: env!("CARGO_PKG_VERSION").to_string(),
                gestures_enabled_config: config.gestures.enabled,
                capture_limit_secs: capture_secs,
                daemon_integrity: gesture_diagnostics::format_integrity(
                    leopardwm_platform_win32::current_process_integrity(),
                ),
            },
            gesture_diagnostics::CaptureLimits::from_secs(capture_secs),
        )
    } else {
        None
    };

    let (recording_filter, filter_handle) =
        tracing_subscriber::reload::Layer::new(tracing_subscriber::filter::LevelFilter::OFF);
    let recording = recording::Recording::new(filter_handle, leopardwm_ipc::recordings_dir());
    let writer = recording.clone();
    tracing_subscriber::registry()
        .with(log_text::file_layer(
            move || writer.writer(),
            recording_filter,
        ))
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stdout)
                .with_filter(tracing_subscriber::filter::LevelFilter::from_level(
                    log_level,
                )),
        )
        .with(file_appender.map(|writer| {
            log_text::file_layer(
                writer,
                tracing_subscriber::filter::LevelFilter::from_level(log_level),
            )
        }))
        .with(
            capture_handle
                .as_ref()
                .map(|handle| handle.layer().with_filter(handle.filter())),
        )
        .try_init()
        .map_err(|e| anyhow::anyhow!("Failed to set tracing subscriber: {}", e))?;

    if capture_secs > 0 {
        if capture_handle.is_some() {
            info!(
                capture_secs,
                path = %log_text::path(gesture_diagnostics::capture_log_path(&log_dir).display()),
                "Gesture diagnostic capture started for this process (startup-only; reload does not start a new capture)"
            );
        } else {
            warn!(
                capture_secs,
                "Gesture diagnostic capture was requested but did not start"
            );
        }
    }

    Ok((capture_handle, log_health, recording::install(recording)))
}

fn write_crash_report(
    dir: &std::path::Path,
    name: &std::ffi::OsStr,
    report: &str,
) -> std::io::Result<()> {
    use std::io::Write;
    let directory = leopardwm_ipc::anchored_fs::AnchoredDir::for_path(dir)?;
    directory.create_new(name)?.write_all(report.as_bytes())
}

fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        eprint!(
            "{}",
            log_text::panic_record(info.location(), log_text::panic_payload(info.payload()))
        );
        eprintln!("[leopardwm] PANIC detected — emergency uncloaking all windows");
        // No drag move may land on a window after recovery has placed it.
        leopardwm_platform_win32::stop_modifier_drag();
        // Floats come down before any style or geometry recovery touches them.
        leopardwm_platform_win32::floating_topmost::recover(
            leopardwm_platform_win32::floating_topmost::Scope::Desktop,
            None,
        );
        leopardwm_platform_win32::restore_maximizebox_panic_recovery();
        uncloak_all_visible_windows();
        match enumerate_windows() {
            Ok(windows) => {
                let window_ids: Vec<u64> = windows.into_iter().map(|w| w.hwnd).collect();
                match restore_windows_moved_offscreen(&window_ids) {
                    Ok(restored) => {
                        if restored > 0 {
                            eprintln!(
                                "[leopardwm] Restored {} MoveOffScreen window(s) in panic recovery",
                                restored
                            );
                        }
                    }
                    Err(e) => {
                        eprintln!("[leopardwm] MoveOffScreen panic recovery failed: {}", e);
                    }
                }
            }
            Err(e) => {
                eprintln!(
                    "[leopardwm] Failed to enumerate windows for MoveOffScreen recovery: {}",
                    e
                );
            }
        }

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let temp_dir = std::env::temp_dir();
        let crash_name = format!("leopardwm-crash-{}.txt", ts);
        let crash_path = temp_dir.join(&crash_name);
        let report = format_crash_report(info);
        if let Err(e) = write_crash_report(&temp_dir, crash_name.as_ref(), &report) {
            eprintln!("[leopardwm] Failed to write crash report: {}", e);
        } else {
            eprintln!(
                "[leopardwm] Crash report written to: {}",
                crash_path.display()
            );
        }
    }));
}

fn detect_monitors() -> Vec<MonitorInfo> {
    match enumerate_monitors() {
        Ok(monitors) if !monitors.is_empty() => {
            info!("Detected {} monitor(s):", monitors.len());
            for m in &monitors {
                info!(
                    "  Monitor {}: {}x{} (work area: {}x{} at {},{}) DPI {:.0}%{} \"{}\"",
                    m.id,
                    m.rect.width,
                    m.rect.height,
                    m.work_area.width,
                    m.work_area.height,
                    m.work_area.x,
                    m.work_area.y,
                    m.scale_factor * 100.0,
                    if m.is_primary { " [PRIMARY]" } else { "" },
                    log_text::name(&m.device_name)
                );
            }
            monitors
        }
        Ok(_) | Err(_) => {
            warn!(
                "Failed to detect monitors, using fallback {}x{}",
                FALLBACK_VIEWPORT_WIDTH, FALLBACK_VIEWPORT_HEIGHT
            );
            vec![MonitorInfo {
                monitor_path: None,
                id: 1,
                rect: Rect::new(0, 0, FALLBACK_VIEWPORT_WIDTH, FALLBACK_VIEWPORT_HEIGHT),
                work_area: Rect::new(0, 0, FALLBACK_VIEWPORT_WIDTH, FALLBACK_WORK_AREA_HEIGHT),
                is_primary: true,
                device_name: "Fallback".to_string(),
                scale_factor: 1.0,
            }]
        }
    }
}

fn init_workspace_state(state: &mut AppState) {
    // Restore saved slots before enumeration so surviving windows keep their
    // grouping and geometry. Enumeration skips managed windows; restored slots
    // must also bypass startup width normalization and scroll reset.
    let snapshot = AppState::load_state();
    let restored_slots = if let Some(ref snap) = snapshot {
        state.restore_workspace_structure(snap)
    } else {
        HashSet::new()
    };

    match state.enumerate_and_add_windows() {
        Ok(count) => {
            info!("Found and added {} manageable windows", count);
        }
        Err(e) => {
            error!("Failed to enumerate windows: {}", e);
        }
    }

    let total_windows: usize = state
        .workspaces
        .values()
        .flat_map(|ws_vec| ws_vec.iter())
        .map(|w| w.window_count())
        .sum();
    let total_columns: usize = state
        .workspaces
        .values()
        .flat_map(|ws_vec| ws_vec.iter())
        .map(|w| w.rows().iter().map(|r| r.column_count()).sum::<usize>())
        .sum();
    info!(
        "Workspaces initialized across {} monitors: {} total columns, {} total windows",
        state.workspaces.len(),
        total_columns,
        total_windows
    );

    // Restore scroll only after enumeration so empty workspaces do not clamp it.
    let _restored_monitors = if let Some(ref snapshot) = snapshot {
        let restored = state.restore_state(snapshot);
        info!("Restored workspace state from previous session");
        restored
    } else {
        HashSet::new()
    };

    let monitor_widths: HashMap<MonitorId, i32> = state
        .monitors
        .iter()
        .map(|(id, m)| (*id, m.work_area.width))
        .collect();

    // Reconcile focus visibility only for workspaces without restored slots.
    for (&monitor_id, ws_vec) in state.workspaces.iter_mut() {
        for (ws_idx, workspace) in ws_vec.iter_mut().enumerate() {
            // Restored slots keep their exact saved scroll offset.
            if restored_slots.contains(&(monitor_id, ws_idx)) {
                continue;
            }
            if !workspace.is_empty() {
                let width = monitor_widths
                    .get(&monitor_id)
                    .copied()
                    .unwrap_or(FALLBACK_VIEWPORT_WIDTH);
                workspace.ensure_focused_visible(width);
            }
        }
    }

    // Freshly enumerated workspaces use the configured default width preset
    // rather than the windows' arbitrary pre-tiling widths.
    let monitor_widths_for_default: HashMap<_, _> = state
        .monitors
        .iter()
        .map(|(&id, m)| {
            let vw = m.work_area.width;
            (
                id,
                state
                    .config
                    .layout
                    .default_column_width_px_for(vw, m.is_primary),
            )
        })
        .collect();
    // Restored slots keep their saved per-column widths; only freshly-enumerated
    // (non-restored) workspaces are normalized to the default width.
    for (&monitor_id, ws_vec) in state.workspaces.iter_mut() {
        let default_width = monitor_widths_for_default
            .get(&monitor_id)
            .copied()
            .unwrap_or(800);
        for (ws_idx, workspace) in ws_vec.iter_mut().enumerate() {
            if restored_slots.contains(&(monitor_id, ws_idx)) {
                continue;
            }
            workspace.set_all_column_widths(default_width);
        }
    }

    // Fresh workspaces start at the left edge, overriding any centering above.
    // Restored slots retain their saved scroll offsets.
    for (&monitor_id, ws_vec) in state.workspaces.iter_mut() {
        for (ws_idx, workspace) in ws_vec.iter_mut().enumerate() {
            if restored_slots.contains(&(monitor_id, ws_idx)) {
                continue;
            }
            for r in 0..workspace.row_count() {
                workspace.set_scroll_offset_for_row(r, 0.0);
            }
        }
    }
}

async fn spawn_tab_forwarders(
    state: &Arc<Mutex<AppState>>,
    event_tx: &mpsc::Sender<DaemonEvent>,
    thread_handles: &mut Vec<std::thread::JoinHandle<()>>,
) {
    // Tab strip overlay action channel. The overlay's WndProc posts a
    // `TabActionEvent` on WM_LBUTTONDOWN / WM_MBUTTONUP / WM_RBUTTONUP /
    // close-X; the forwarder thread below dispatches a `DaemonEvent::TabAction`
    // carrying the captured column identity through the main event queue.
    let (tab_action_tx, tab_action_rx) =
        std::sync::mpsc::channel::<leopardwm_platform_win32::tab_strip::TabActionEvent>();
    {
        let mut state_guard = state.lock().await;
        state_guard.install_tab_strip(tab_action_tx);
    }
    {
        let event_tx_for_actions = event_tx.clone();
        match std::thread::Builder::new()
            .name("tab-action-forwarder".into())
            .spawn(move || {
                while let Ok(action_event) = tab_action_rx.recv() {
                    if event_tx_for_actions
                        .blocking_send(DaemonEvent::TabAction {
                            monitor: action_event.monitor,
                            workspace_idx: action_event.workspace_idx,
                            row_idx: action_event.row_idx,
                            column_idx: action_event.column_idx,
                            tab_idx: action_event.tab_idx,
                            action: action_event.action,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }) {
            Ok(handle) => thread_handles.push(handle),
            Err(e) => warn!("Failed to spawn tab-action forwarder thread: {}", e),
        }
    }

    // The modal rename dialog runs on its own thread. Route results through
    // the main event loop so overrides are written under its serial AppState lock.
    let (rename_result_tx, rename_result_rx) =
        std::sync::mpsc::channel::<crate::events::TabRenameResult>();
    {
        let mut state_guard = state.lock().await;
        state_guard.rename_result_tx = Some(Arc::new(rename_result_tx));
    }
    {
        let event_tx_for_rename = event_tx.clone();
        match std::thread::Builder::new()
            .name("tab-rename-forwarder".into())
            .spawn(move || {
                while let Ok(result) = rename_result_rx.recv() {
                    if event_tx_for_rename
                        .blocking_send(DaemonEvent::TabRenameSubmitted {
                            monitor: result.monitor,
                            workspace_idx: result.workspace_idx,
                            row_idx: result.row_idx,
                            column_idx: result.column_idx,
                            tab_idx: result.tab_idx,
                            target_hwnd: result.target_hwnd,
                            new_title: result.new_title,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }) {
            Ok(handle) => thread_handles.push(handle),
            Err(e) => warn!("Failed to spawn tab-rename forwarder thread: {}", e),
        }
    }
}

/// Install the overview sender before the lazily created overlay needs it.
async fn spawn_overview_forwarder(
    state: &Arc<Mutex<AppState>>,
    event_tx: &mpsc::Sender<DaemonEvent>,
    thread_handles: &mut Vec<std::thread::JoinHandle<()>>,
) {
    let (overview_tx, overview_rx) =
        std::sync::mpsc::channel::<leopardwm_platform_win32::overview::OverviewEvent>();
    {
        let mut state_guard = state.lock().await;
        state_guard.install_overview(overview_tx);
    }
    match spawn_forwarding_thread(
        "overview-fwd",
        overview_rx,
        event_tx.clone(),
        DaemonEvent::Overview,
    ) {
        Ok(handle) => thread_handles.push(handle),
        Err(e) => warn!("{}", e),
    }
}

fn setup_window_hooks(
    config: &Config,
    event_tx: &mpsc::Sender<DaemonEvent>,
    thread_handles: &mut Vec<std::thread::JoinHandle<()>>,
) -> Option<leopardwm_platform_win32::EventHookHandle> {
    let hook_handle = if config.behavior.track_focus_changes {
        match install_event_hooks() {
            Ok((handle, event_receiver)) => {
                info!("WinEvent hooks installed");

                match spawn_forwarding_thread(
                    "winevent-fwd",
                    event_receiver,
                    event_tx.clone(),
                    DaemonEvent::WindowEvent,
                ) {
                    Ok(handle) => thread_handles.push(handle),
                    Err(e) => warn!("{}", e),
                }

                Some(handle)
            }
            Err(e) => {
                warn!(
                    "Failed to install WinEvent hooks: {}. Window tracking disabled.",
                    e
                );
                None
            }
        }
    } else {
        info!("WinEvent hooks disabled by config (track_focus_changes = false)");
        None
    };

    // The system-event window forwards WM_DISPLAYCHANGE independently of hotkeys.
    {
        let (display_tx, display_rx) = std::sync::mpsc::channel::<WindowEvent>();
        if let Err(e) = set_display_change_sender(display_tx) {
            warn!("Failed to register display change sender: {}. Display changes may not be detected.", e);
        } else {
            match spawn_forwarding_thread(
                "display-fwd",
                display_rx,
                event_tx.clone(),
                DaemonEvent::WindowEvent,
            ) {
                Ok(handle) => thread_handles.push(handle),
                Err(e) => warn!("{}", e),
            }
            info!("Display change detection enabled");
        }
    }

    {
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(error) = leopardwm_platform_win32::set_system_lifecycle_sender(tx) {
            warn!("Failed to register system lifecycle sender: {}", error);
        } else {
            match spawn_forwarding_thread(
                "system-lifecycle-fwd",
                rx,
                event_tx.clone(),
                DaemonEvent::SystemLifecycle,
            ) {
                Ok(handle) => thread_handles.push(handle),
                Err(error) => warn!("{}", error),
            }
        }
    }

    {
        let (power_tx, power_rx) = std::sync::mpsc::channel::<bool>();
        if let Err(e) = set_power_state_sender(power_tx) {
            warn!("Failed to register power state sender: {}. Power state changes may not be detected.", e);
        } else {
            match spawn_forwarding_thread(
                "power-fwd",
                power_rx,
                event_tx.clone(),
                |on_battery_or_saver| DaemonEvent::PowerStateChanged {
                    on_battery_or_saver,
                },
            ) {
                Ok(handle) => thread_handles.push(handle),
                Err(e) => warn!("{}", e),
            }
            info!("Power state detection enabled");
        }
    }

    hook_handle
}

/// Dropping the hook closes the channel and lets its forwarder exit. Startup
/// tracks the thread for a shutdown join; live toggles pass `None`.
fn install_ffm_hook(
    event_tx: &mpsc::Sender<DaemonEvent>,
    thread_handles: Option<&mut Vec<std::thread::JoinHandle<()>>>,
) -> Option<MouseHookHandle> {
    let (mouse_tx, mouse_rx) = std::sync::mpsc::channel::<WindowEvent>();
    match install_mouse_hook(mouse_tx) {
        Ok(handle) => {
            info!("Focus-follows-mouse enabled");
            match spawn_forwarding_thread(
                "mouse-fwd",
                mouse_rx,
                event_tx.clone(),
                DaemonEvent::WindowEvent,
            ) {
                Ok(fwd) => {
                    if let Some(handles) = thread_handles {
                        handles.push(fwd);
                    }
                }
                Err(e) => warn!("{}", e),
            }
            Some(handle)
        }
        Err(e) => {
            warn!(
                "Failed to install mouse hook: {}. Focus-follows-mouse disabled.",
                e
            );
            None
        }
    }
}

fn setup_mouse_hook(
    config: &Config,
    event_tx: &mpsc::Sender<DaemonEvent>,
    thread_handles: &mut Vec<std::thread::JoinHandle<()>>,
) -> Option<MouseHookHandle> {
    leopardwm_platform_win32::set_focus_lock_modifier(&config.behavior.focus_lock_modifier);
    if config.behavior.focus_follows_mouse {
        install_ffm_hook(event_tx, Some(thread_handles))
    } else {
        info!("Focus-follows-mouse disabled by config (focus_follows_mouse = false)");
        None
    }
}

fn sync_mouse_hook(
    enabled: bool,
    handle: &mut Option<MouseHookHandle>,
    event_tx: &mpsc::Sender<DaemonEvent>,
) {
    match (enabled, handle.is_some()) {
        (true, false) => *handle = install_ffm_hook(event_tx, None),
        (false, true) => {
            *handle = None;
            info!("Focus-follows-mouse disabled");
        }
        _ => {}
    }
}

#[derive(Debug, PartialEq, Eq)]
enum GestureHookChange {
    Install,
    Stop,
    None,
}

fn gesture_hook_change(installed: bool, enabled: bool, retry_install: bool) -> GestureHookChange {
    match (installed, enabled, retry_install) {
        (false, true, true) => GestureHookChange::Install,
        (true, false, _) => GestureHookChange::Stop,
        _ => GestureHookChange::None,
    }
}

fn forward_gestures(
    receiver: std::sync::mpsc::Receiver<leopardwm_platform_win32::GestureInput>,
    sender: mpsc::Sender<DaemonEvent>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    while let Ok((event, foreground)) = receiver.recv() {
        let mut event = DaemonEvent::Gesture(event, foreground);
        let mut backpressured = false;
        loop {
            if cancel.load(Ordering::Acquire) {
                return;
            }
            match sender.try_send(event) {
                Ok(()) => break,
                Err(mpsc::error::TrySendError::Closed(_)) => return,
                Err(mpsc::error::TrySendError::Full(pending)) => {
                    if !backpressured {
                        debug!(target: "leopardwm::gesture_forwarding", "Gesture forwarding waiting for daemon channel capacity");
                        backpressured = true;
                    }
                    event = pending;
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }
}

fn install_gesture_detection(
    raw_input: bool,
    sender: mpsc::Sender<DaemonEvent>,
    cancel: Arc<std::sync::atomic::AtomicBool>,
) -> Result<(leopardwm_platform_win32::GestureHandle, Option<String>)> {
    let (handle, receiver, raw_input_error) = register_gestures_with_raw_input(raw_input)?;
    std::thread::Builder::new()
        .name("gesture-fwd".into())
        .spawn(move || forward_gestures(receiver, sender, cancel))?;
    Ok((handle, raw_input_error))
}

struct GestureRuntime {
    startup_raw_input: bool,
    handle: Option<leopardwm_platform_win32::GestureHandle>,
    cancel: Option<Arc<std::sync::atomic::AtomicBool>>,
    retry_install: bool,
}

impl GestureRuntime {
    fn sync(
        &mut self,
        enabled: bool,
        event_tx: &mpsc::Sender<DaemonEvent>,
    ) -> Option<leopardwm_ipc::NativeSwipeStatus> {
        let change = gesture_hook_change(self.handle.is_some(), enabled, self.retry_install);
        if !enabled {
            self.retry_install = true;
        }
        match change {
            GestureHookChange::Install => {
                if !leopardwm_platform_win32::GestureHandle::finish_retired_shutdown() {
                    return Some(self.status(
                        true,
                        Some("previous gesture detection is stopping; registration deferred"),
                        None,
                    ));
                }
                self.retry_install = false;
                let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
                match install_gesture_detection(
                    self.startup_raw_input,
                    event_tx.clone(),
                    cancel.clone(),
                ) {
                    Ok((handle, raw_input_error)) => {
                        self.handle = Some(handle);
                        self.cancel = Some(cancel);
                        info!("Gesture detection enabled");
                        leopardwm_platform_win32::emit_gesture_registration("registered");
                        Some(self.status(true, None, raw_input_error.as_deref()))
                    }
                    Err(error) => {
                        warn!(%error, "Failed to register gestures; gesture support disabled");
                        leopardwm_platform_win32::emit_gesture_registration("failed");
                        Some(self.status(true, Some(&error.to_string()), None))
                    }
                }
            }
            GestureHookChange::Stop => {
                self.stop();
                info!("Gesture detection disabled by config (gestures.enabled = false)");
                leopardwm_platform_win32::emit_gesture_registration("disabled");
                Some(self.status(false, None, None))
            }
            GestureHookChange::None => {
                leopardwm_platform_win32::GestureHandle::finish_retired_shutdown();
                (!enabled).then(|| self.status(false, None, None))
            }
        }
    }

    fn status(
        &self,
        enabled: bool,
        registration_error: Option<&str>,
        raw_input_error: Option<&str>,
    ) -> leopardwm_ipc::NativeSwipeStatus {
        crate::state::derive_native_swipe_status(
            self.startup_raw_input,
            enabled,
            registration_error,
            raw_input_error,
        )
    }

    fn stop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        self.handle = None;
    }
}

impl Drop for GestureRuntime {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn setup_gestures(
    config: &Config,
    event_tx: &mpsc::Sender<DaemonEvent>,
    state: &Arc<Mutex<AppState>>,
) -> GestureRuntime {
    let mut gestures = GestureRuntime {
        startup_raw_input: config.gestures.raw_input,
        handle: None,
        cancel: None,
        retry_install: true,
    };
    leopardwm_platform_win32::set_scroll_modifier(&config.hotkeys.scroll_modifier);
    leopardwm_platform_win32::set_wheel_swipes(config.gestures.wheel_swipes);
    leopardwm_platform_win32::set_drag_modifier(&config.behavior.drag_modifier);
    if !config.gestures.enabled {
        info!("Gesture detection disabled by config (gestures.enabled = false)");
        leopardwm_platform_win32::emit_gesture_registration("disabled");
    }
    let status = gestures
        .sync(config.gestures.enabled, event_tx)
        .expect("initial gesture reconciliation reports native swipe status");
    state.lock().await.native_swipes = status;
    gestures
}

async fn setup_tray(
    state: &Arc<Mutex<AppState>>,
    config: &Config,
    event_tx: &mpsc::Sender<DaemonEvent>,
    thread_handles: &mut Vec<std::thread::JoinHandle<()>>,
) -> (Option<tray::TrayManager>, Arc<quit_fallback::QuitFallback>) {
    let (quit_cancelled, quit_epoch) = {
        let state = state.lock().await;
        (
            state.apply_worker_cancelled.clone(),
            state.apply_epoch.clone(),
        )
    };
    let quit_thread_id = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let quit_stop_thread_id = quit_thread_id.clone();
    let quit_fallback = Arc::new(quit_fallback::QuitFallback::new(
        quit_cancelled,
        quit_epoch,
        move || tray::post_quit(quit_stop_thread_id.load(std::sync::atomic::Ordering::SeqCst)),
        |deadline| {
            let ids = leopardwm_platform_win32::collect_all_top_level_window_ids();
            leopardwm_platform_win32::emergency_restore_windows(&ids.window_ids, deadline);
        },
        |code| std::process::exit(code),
        quit_fallback::QuitTiming::default(),
    ));
    let (tray_sync_tx, tray_sync_rx) = std::sync::mpsc::channel();

    match spawn_forwarding_thread(
        "tray-fwd",
        tray_sync_rx,
        event_tx.clone(),
        DaemonEvent::Tray,
    ) {
        Ok(handle) => thread_handles.push(handle),
        Err(e) => warn!("{}", e),
    }

    let initial_toggles = quick_toggle_state(config);
    let manager = match tray::TrayManager::new(
        tray_sync_tx,
        initial_toggles,
        quit_fallback.clone(),
        quit_thread_id,
    ) {
        Ok(manager) => {
            info!("System tray icon initialized");
            Some(manager)
        }
        Err(e) => {
            warn!("Failed to create system tray icon: {}. Tray disabled.", e);
            None
        }
    };
    (manager, quit_fallback)
}

async fn print_banner(
    state: &Arc<Mutex<AppState>>,
    config_warnings: &[config::ConfigWarning],
    hotkey_state: &HotkeyState,
    args: &Args,
) {
    let state = state.lock().await;
    let monitors_ordered: Vec<_> = state.monitors.values().collect();
    let monitor_names: Vec<String> = monitors_ordered
        .iter()
        .map(|m| m.device_name.clone())
        .collect();
    let monitor_dpi: Vec<f64> = monitors_ordered.iter().map(|m| m.scale_factor).collect();
    let window_count: usize = state
        .workspaces
        .values()
        .flat_map(|ws_vec| ws_vec.iter())
        .map(|w| w.window_count())
        .sum();
    let config_path = config::config_paths()
        .into_iter()
        .find(|p| p.exists())
        .map(|p| p.display().to_string());
    let log_path = leopardwm_ipc::log_dir()
        .join("leopardwm-daemon.log")
        .display()
        .to_string();
    print_startup_banner(&StartupInfo {
        version: env!("CARGO_PKG_VERSION").to_string(),
        monitor_names,
        monitor_dpi,
        window_count,
        hotkeys_registered: hotkey_state.registered_count,
        hotkeys_requested: hotkey_state.requested_count,
        config_path,
        config_warnings: config_warnings
            .iter()
            .map(|w| format!("{}: {}", w.field, log_text::text(&w.message)))
            .collect(),
        log_path,
        safe_mode: args.safe_mode,
        no_hotkeys: args.skip_hotkeys(),
        reduce_motion: state.reduce_motion,
        on_battery_or_saver: state.on_battery_or_saver,
        high_contrast: state.high_contrast,
    });
}

async fn handle_ipc_subscribe(
    state: &Arc<Mutex<AppState>>,
    events: std::collections::BTreeSet<leopardwm_ipc::EventKind>,
    responder: tokio::sync::oneshot::Sender<events::SubscribeStartup>,
) {
    // Build the (ack + snapshot + receiver) bundle atomically
    // under the AppState mutex so any event emitted after the
    // receiver is created is guaranteed to land in `rx`, and
    // the snapshot reflects exactly that instant. See
    // `events::SubscribeStartup` for the contract.
    use leopardwm_ipc::EventKind;
    use leopardwm_platform_win32::get_process_executable;
    let mut s = state.lock().await;
    let receiver = if events.contains(&EventKind::WorkspaceState) {
        s.publish_workspace_state_if_changed();
        s.workspace_event_broadcaster.subscribe()
    } else {
        s.event_broadcaster.subscribe()
    };
    let mut snapshot = Vec::new();

    if events.contains(&EventKind::Workspace) {
        for (monitor, &idx) in &s.active_workspace {
            snapshot.push(leopardwm_ipc::IpcEvent::WorkspaceChanged {
                monitor: *monitor as i64,
                old_index: idx as u8,
                new_index: idx as u8,
                name: s.config.workspaces.name_for(idx),
            });
        }
    }
    if events.contains(&EventKind::FocusedWindow) {
        let hwnd = s.previous_focused_hwnd;
        let monitor = s.focused_monitor as i64;
        let (title, class_name, executable) = if let Some(h) = hwnd {
            match s.lookup_window_info(h) {
                Some(i) => (
                    Some(i.title.clone()),
                    Some(i.class_name.clone()),
                    Some(get_process_executable(i.process_id).unwrap_or_default()),
                ),
                None => (None, None, None),
            }
        } else {
            (None, None, None)
        };
        snapshot.push(leopardwm_ipc::IpcEvent::FocusedWindowChanged {
            monitor,
            hwnd,
            title,
            class_name,
            executable,
        });
    }
    if events.contains(&EventKind::Layout) {
        let monitor = s.focused_monitor;
        let workspace_index = s.active_workspace_idx(monitor);
        let (focused_column, focused_row) = s
            .workspaces
            .get(&monitor)
            .and_then(|list| list.get(workspace_index))
            .map(|ws| (Some(ws.focused_column_index()), ws.focused_row()))
            .unwrap_or((None, 0));
        snapshot.push(leopardwm_ipc::IpcEvent::LayoutChanged {
            monitor: monitor as i64,
            workspace_index: workspace_index as u8,
            focused_column,
            columns: s.focused_layout_columns(),
            focused_row,
            rows: s.focused_layout_rows(),
        });
    }

    if events.contains(&EventKind::WorkspaceState) {
        snapshot.extend(s.workspace_snapshot_events());
    }

    let ack = leopardwm_ipc::IpcResponse::Subscribed {
        events: events.clone(),
    };
    drop(s);

    let _ = responder.send(crate::events::SubscribeStartup {
        ack,
        snapshot,
        receiver,
    });
}

/// Handle an IPC command; returns true when the daemon should shut down.
async fn handle_ipc_command(
    ctx: &mut EventLoopCtx<'_>,
    cmd: IpcCommand,
    responder: tokio::sync::oneshot::Sender<IpcResponse>,
) -> bool {
    if let IpcCommand::Record {
        action,
        timeout_secs,
    } = cmd
    {
        use leopardwm_ipc::RecordAction;
        let recording = recording::global();
        let result = match action {
            RecordAction::Start => recording.start(timeout_secs).map(|info| Some(info.path)),
            RecordAction::Stop => Ok(recording
                .stop(recording::StopReason::Stopped)
                .map(|info| info.path)
                .or_else(|| recording.last_recording_path())),
            RecordAction::Status => Ok(recording
                .status()
                .map(|info| info.path)
                .or_else(|| recording.last_recording_path())),
        };
        let response = match result {
            Ok(path) => IpcResponse::Recording {
                active: Some(recording.status().is_some()),
                path: path.map(|path| path.to_string_lossy().into_owned()),
            },
            Err(message) => {
                warn!("Cannot start recording: {}", log_text::text(&message));
                IpcResponse::error(message)
            }
        };
        let _ = responder.send(response);
        return false;
    }
    if let Some(mode) = shutdown_mode_for_command(&cmd) {
        if mode == ShutdownMode::PanicRevert {
            warn!("IPC: panic_revert requested");
        } else {
            info!("IPC: stop requested");
        }
        if responder.send(IpcResponse::Ok).is_err() {
            debug!(
                "Client disconnected before receiving {} response",
                mode.label()
            );
        }
        run_shutdown_cleanup(ctx.state, mode, ctx.quit_fallback).await;
        return true;
    }

    let is_reload = matches!(&cmd, IpcCommand::Reload);
    let is_resize = matches!(&cmd, IpcCommand::Resize { .. });
    let is_pause_state_command = matches!(
        &cmd,
        IpcCommand::TogglePause | IpcCommand::ReleaseAllWindows
    );

    let (response, should_animate, column_rect, hint_duration) = {
        let mut state = ctx.state.lock().await;
        let response = state.handle_command(cmd);
        let animating = state.is_animating();

        let rect = is_resize.then(|| state.resize_hint_rect()).flatten();
        let duration = state.config.snap_hints.duration_ms;

        (response, animating, rect, duration)
    };

    if is_reload && matches!(response, IpcResponse::Ok) {
        finish_successful_config_reload(ctx).await;
    }

    if responder.send(response).is_err() {
        debug!("Client disconnected before receiving IPC response");
    }

    if is_pause_state_command {
        let state = ctx.state.lock().await;
        if let Some(ref mgr) = ctx.tray_manager {
            mgr.update_pause_text(state.paused);
            let wc = state.all_managed_window_ids().len();
            let mc = state.monitors.len();
            let aws = (state.active_workspace_idx(state.focused_monitor) + 1) as u8;
            mgr.update_tooltip(
                wc,
                mc,
                state.paused,
                Some((
                    ctx.hotkey_state.registered_count,
                    ctx.hotkey_state.requested_count,
                )),
                aws,
            );
        }
    }

    if is_resize {
        if let (Some(ref overlay), Some(rect)) = (ctx.snap_hint_overlay, column_rect) {
            if let Some(handle) = ctx.snap_hint_timer_handle.take() {
                handle.abort();
            }

            overlay.show_snap_target(rect);

            let hide_tx = ctx.event_tx.clone();
            let duration = hint_duration;
            *ctx.snap_hint_timer_handle = Some(tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(duration as u64)).await;
                let _ = hide_tx.send(DaemonEvent::HideSnapHint).await;
            }));
        }
    }

    if should_animate && !*ctx.animation_active {
        let mut state = ctx.state.lock().await;
        kick_animation_locked(
            &mut state,
            ctx.animation_worker,
            ctx.animation_active,
            ctx.last_frame_instant,
        );
    }

    false
}

fn schedule_mouse_focus(
    timer: &mut Option<tokio::task::JoinHandle<()>>,
    event_tx: &tokio::sync::mpsc::Sender<DaemonEvent>,
    target: events::FocusFollowsMouseTarget,
    delay_ms: u32,
    locked: bool,
    generation: u64,
    held: impl FnOnce() -> bool + Send + 'static,
) {
    if let Some(handle) = timer.take() {
        handle.abort();
    }
    if locked {
        return;
    }
    let focus_tx = event_tx.clone();
    *timer = Some(tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms as u64)).await;
        if held() {
            return;
        }
        let _ = focus_tx
            .send(DaemonEvent::FocusFollowsMouse(
                events::FocusFollowsMouseRequest { target, generation },
            ))
            .await;
    }));
}

fn flush_drag_hint(state: &mut AppState, overlay: &Option<OverlayWindow>) {
    if let Some(hint) = state.pending_drag_hint.take() {
        if let Some(overlay) = overlay {
            match hint {
                // It would lie above the strip overview, at desktop zoom.
                crate::state::DragHintAction::ShowGhost { rect } if state.open_strip.is_none() => {
                    overlay.show_snap_target(rect);
                }
                crate::state::DragHintAction::ShowGhost { .. }
                | crate::state::DragHintAction::Hide => overlay.hide(),
            }
        }
    }
}

async fn process_window_event(ctx: &mut EventLoopCtx<'_>, win_event: WindowEvent) {
    // Debounce DisplayChange / WorkAreaChanged into a single reconcile.
    // Contrast/DPI changes fire multiple WM_DISPLAYCHANGE messages with
    // intermediate work areas, so they need a longer quiet window; a taskbar
    // work-area toggle settles quickly (a couple of SPI_SETWORKAREA events
    // ~130ms apart) and the OS shoves windows flush immediately, so it gets a
    // shorter debounce to re-fit promptly without the slow two-step. Both
    // route through the same DisplayChangeSettled reconcile.
    if matches!(
        win_event,
        WindowEvent::DisplayChange | WindowEvent::WorkAreaChanged
    ) {
        leopardwm_platform_win32::clear_inset_cache();
        let (deferred, needs_full, settle_generation) = {
            let mut state = ctx.state.lock().await;
            state.refresh_high_contrast();
            state.invalidate_physical_display_change();
            state.display_change_pending = true;
            // A real topology/DPI change needs the full reconcile; a
            // work-area-only change (taskbar) does not. Sticky-true if a
            // DisplayChange occurs anywhere in the debounce window.
            if matches!(win_event, WindowEvent::DisplayChange) {
                state.display_change_needs_full = true;
            }
            state.display_change_settle_generation =
                state.display_change_settle_generation.wrapping_add(1);
            let generation = state.display_change_settle_generation;
            if state.display_reconcile_deferred() {
                state.display_change_deferred = true;
                (true, state.display_change_needs_full, generation)
            } else {
                (false, state.display_change_needs_full, generation)
            }
        };
        if let Some(handle) = ctx.display_change_timer.take() {
            handle.abort();
        }
        if deferred {
            return;
        }
        // A work-area change coalesces fast; a topology/DPI change (or a
        // post-wake full reconcile) needs to settle. Preserve the longer
        // debounce whenever a full reconcile is already pending.
        let debounce_ms = if needs_full { 500 } else { 180 };
        let dc_tx = ctx.event_tx.clone();
        *ctx.display_change_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(debounce_ms)).await;
            let _ = dc_tx
                .send(DaemonEvent::DisplayChangeSettled(settle_generation))
                .await;
        }));
        return;
    }
    if let WindowEvent::MouseEnterWindow(hwnd, locked, hover_id) = win_event {
        let (enabled, delay_ms, generation) = {
            let mut state = ctx.state.lock().await;
            state.focus_follows_mouse_generation =
                state.focus_follows_mouse_generation.wrapping_add(1);
            (
                state.config.behavior.focus_follows_mouse && !state.display_reconcile_deferred(),
                state.config.behavior.focus_follows_mouse_delay_ms,
                state.focus_follows_mouse_generation,
            )
        };

        if enabled {
            schedule_mouse_focus(
                ctx.focus_follows_mouse_timer,
                ctx.event_tx,
                events::FocusFollowsMouseTarget::Window(hwnd, hover_id),
                delay_ms,
                locked,
                generation,
                leopardwm_platform_win32::focus_lock_blocks_focus,
            );
        }
    } else if let WindowEvent::MouseEnterEmptyMonitor(monitor_id, locked) = win_event {
        let (enabled, delay_ms, generation) = {
            let mut state = ctx.state.lock().await;
            state.focus_follows_mouse_generation =
                state.focus_follows_mouse_generation.wrapping_add(1);
            (
                state.config.behavior.focus_follows_mouse && !state.display_reconcile_deferred(),
                state.config.behavior.focus_follows_mouse_delay_ms,
                state.focus_follows_mouse_generation,
            )
        };

        if enabled {
            schedule_mouse_focus(
                ctx.focus_follows_mouse_timer,
                ctx.event_tx,
                events::FocusFollowsMouseTarget::EmptyMonitor(monitor_id),
                delay_ms,
                locked,
                generation,
                leopardwm_platform_win32::focus_lock_blocks_focus,
            );
        }
    } else if let WindowEvent::MouseLeftManaged = win_event {
        {
            let mut state = ctx.state.lock().await;
            state.focus_follows_mouse_generation =
                state.focus_follows_mouse_generation.wrapping_add(1);
        }
        // The cursor left a managed window for the taskbar/a popup. Drop any
        // pending focus so the debounce doesn't foreground the window we just
        // left (which makes Windows flash that window's taskbar button).
        if let Some(handle) = ctx.focus_follows_mouse_timer.take() {
            handle.abort();
        }
    } else {
        {
            let mut state = ctx.state.lock().await;
            if let WindowEvent::Uncloaked(hwnd, _) = win_event {
                if !state.has_pending_uncloak_retry(hwnd) {
                    state.handle_window_event(win_event);
                    return;
                }
            }
            state.with_icon_refresh_scope(|state| {
                state.handle_window_event(win_event);

                // Keep an open overview in sync with window lifecycle changes
                // (e.g. a card middle-click close completing asynchronously).
                if state.overview_open {
                    state.refresh_overview_model();
                }
            });

            if state.is_animating() && !*ctx.animation_active && !state.display_placement_deferred()
            {
                kick_animation_locked(
                    &mut state,
                    ctx.animation_worker,
                    ctx.animation_active,
                    ctx.last_frame_instant,
                );
            }

            flush_drag_hint(&mut state, ctx.snap_hint_overlay);

            if let Some(ref mgr) = ctx.tray_manager {
                let wc = state.all_managed_window_ids().len();
                let mc = state.monitors.len();
                let aws = (state.active_workspace_idx(state.focused_monitor) + 1) as u8;
                mgr.update_tooltip(
                    wc,
                    mc,
                    state.paused,
                    Some((
                        ctx.hotkey_state.registered_count,
                        ctx.hotkey_state.requested_count,
                    )),
                    aws,
                );
            }
            if let Some(req) = state.pending_resize_animation.take() {
                if let Some(ref overlay) = ctx.snap_hint_overlay {
                    state
                        .resize_preview_cancel
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                    state.resize_preview_cancel = cancel.clone();
                    let active = state.resize_animation_active.clone();
                    let overlay_hwnd = overlay.hwnd_raw();
                    std::thread::spawn(move || {
                        resize_preview_animation_loop(
                            overlay_hwnd,
                            req.start_rect,
                            req.target_rect,
                            cancel,
                            active,
                        );
                    });
                }
            }

            if state.is_animating() && !*ctx.animation_active && !state.display_placement_deferred()
            {
                kick_animation_locked(
                    &mut state,
                    ctx.animation_worker,
                    ctx.animation_active,
                    ctx.last_frame_instant,
                );
            }
        }
    }
}

fn handle_recorded_hotkey(hotkey_state: &mut HotkeyState, modifiers: Modifiers, vk: u32) {
    if !hotkey_state.recording {
        debug!("Dropping recorded hotkey after Settings recording ended");
    } else if let Some(chord) = format_hotkey(modifiers, vk) {
        settings::push_recorded_chord(&chord);
        hotkey_state.recording = false;
    } else {
        debug!(
            "Dropping recorded hotkey with unsupported virtual key {:#X}",
            vk
        );
    }
}

fn input_targets_focused_window(cmd: &IpcCommand) -> bool {
    use IpcCommand::*;
    matches!(
        cmd,
        MoveColumnLeft
            | MoveColumnRight
            | MoveColumnToStart
            | MoveColumnToEnd
            | MoveWindowLeft
            | MoveWindowRight
            | ExpelToLeft
            | ExpelToRight
            | ConsumeFromLeft
            | ConsumeFromRight
            | MoveWindowUp
            | MoveWindowDown
            | MoveWindowToRowUp
            | MoveWindowToRowDown
            | MoveWindowToMonitorLeft
            | MoveWindowToMonitorRight
            | MoveWindowToMonitorUp
            | MoveWindowToMonitorDown
            | Resize { .. }
            | NudgeLeft
            | NudgeRight
            | CloseWindow
            | ToggleFloating
            | Float
            | Tile
            | ToggleFullscreen
            | ScratchpadStash
            | ToggleSticky
            | SetColumnWidth { .. }
            | CenterColumn
            | AlignColumnLeft
            | AlignColumnRight
            | MaximizeColumn
            | CycleWidth
            | CycleWidthUp
            | CycleWidthDown
            | CycleHeight
            | CycleHeightUp
            | CycleHeightDown
            | EqualizeColumnHeights
            | MoveToWorkspace { .. }
            | MoveToWorkspacePrev
            | MoveToWorkspaceNext
            | ToggleTabbed
    )
}

fn input_command_allowed(state: &AppState, cmd: &IpcCommand, captured: Option<u64>) -> bool {
    if !input_targets_focused_window(cmd)
        || (matches!(cmd, IpcCommand::NudgeLeft | IpcCommand::NudgeRight)
            && state.focused_floating_window().is_none())
    {
        return true;
    }
    #[cfg(test)]
    let current = state.injected_foreground_hwnd.flatten();
    #[cfg(not(test))]
    let current = leopardwm_platform_win32::get_foreground_window();
    // The strip overview holds the foreground for the focused window it marks.
    if state.open_strip.is_some() && captured.is_some() && captured == state.strip_window_id() {
        return captured == current && !state.focus_is_minimized();
    }
    if matches!(
        cmd,
        IpcCommand::MoveToWorkspace { .. }
            | IpcCommand::MoveToWorkspacePrev
            | IpcCommand::MoveToWorkspaceNext
    ) {
        if let Some(drag) = state.detached_float_preview() {
            return captured == Some(drag.hwnd) && current == Some(drag.hwnd);
        }
    }
    let target = state.focused_command_target();
    let workspace_move_target = if matches!(
        cmd,
        IpcCommand::MoveToWorkspace { .. }
            | IpcCommand::MoveToWorkspacePrev
            | IpcCommand::MoveToWorkspaceNext
            | IpcCommand::MoveWindowUp
            | IpcCommand::MoveWindowDown
            | IpcCommand::MoveWindowToMonitorLeft
            | IpcCommand::MoveWindowToMonitorRight
            | IpcCommand::MoveWindowToMonitorUp
            | IpcCommand::MoveWindowToMonitorDown
    ) {
        state.workspace_move_target()
    } else {
        target
    };
    captured.is_some()
        && captured == current
        && captured == target
        && captured == workspace_move_target
        && (!matches!(cmd, IpcCommand::ToggleSticky)
            || state
                .previous_focused_hwnd
                .is_none_or(|hwnd| Some(hwnd) == captured))
}

fn handle_input_command(
    state: &mut AppState,
    cmd: IpcCommand,
    captured: Option<u64>,
) -> Option<IpcResponse> {
    if matches!(cmd, IpcCommand::ToggleIgnore) {
        let (Some(current), true) = state.departing_foreground_evidence()? else {
            return None;
        };
        if captured != Some(current)
            || (state.find_window_workspace(current).is_some()
                && state.focused_command_target() != Some(current))
        {
            return None;
        }
        return Some(state.with_icon_refresh_scope(|state| state.toggle_ignore_hwnd(current)));
    }
    input_command_allowed(state, &cmd, captured).then(|| state.handle_command(cmd))
}

/// Handle a global hotkey press; returns true when the daemon should shut down.
async fn handle_hotkey_event(
    ctx: &mut EventLoopCtx<'_>,
    hotkey_event: leopardwm_platform_win32::HotkeyEvent,
    foreground: Option<u64>,
    generation: u64,
) -> bool {
    if generation != ctx.hotkey_state.generation {
        debug!("Discarding hotkey from an old hook installation");
        return false;
    }
    let mut requested_shutdown: Option<ShutdownMode> = None;
    let (should_animate, is_resize, column_rect, hint_duration) =
        if let Some(cmd) = ctx.hotkey_state.mapping.get(&hotkey_event.id).cloned() {
            debug!("Hotkey {} triggered, executing {:?}", hotkey_event.id, cmd);
            if let Some(mode) = shutdown_mode_for_command(&cmd) {
                requested_shutdown = Some(mode);
                (false, false, None, 200)
            } else {
                let is_resize = matches!(cmd, IpcCommand::Resize { .. });
                let is_reload = matches!(cmd, IpcCommand::Reload);
                let (animating, rect, duration, reloaded) = {
                    let mut state = ctx.state.lock().await;
                    let Some(response) = handle_input_command(&mut state, cmd, foreground) else {
                        return false;
                    };
                    let reloaded = is_reload && matches!(response, IpcResponse::Ok);
                    if let IpcResponse::Error { message } = response {
                        warn!("Hotkey command failed: {}", log_text::text(message));
                    }
                    let animating = state.is_animating();
                    let rect = is_resize.then(|| state.resize_hint_rect()).flatten();
                    let duration = state.config.snap_hints.duration_ms;
                    (animating, rect, duration, reloaded)
                };
                if reloaded {
                    finish_successful_config_reload(ctx).await;
                }

                (animating, is_resize, rect, duration)
            }
        } else {
            warn!("Unknown hotkey ID: {}", hotkey_event.id);
            (false, false, None, 200)
        };

    if let Some(mode) = requested_shutdown {
        warn!(
            "Hotkey {} requested {}; running shutdown cleanup",
            hotkey_event.id,
            mode.label()
        );
        run_shutdown_cleanup(ctx.state, mode, ctx.quit_fallback).await;
        return true;
    }

    if is_resize {
        if let (Some(ref overlay), Some(rect)) = (ctx.snap_hint_overlay, column_rect) {
            if let Some(handle) = ctx.snap_hint_timer_handle.take() {
                handle.abort();
            }

            overlay.show_snap_target(rect);

            let hide_tx = ctx.event_tx.clone();
            let duration = hint_duration;
            *ctx.snap_hint_timer_handle = Some(tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(duration as u64)).await;
                let _ = hide_tx.send(DaemonEvent::HideSnapHint).await;
            }));
        }
    }

    if should_animate && !*ctx.animation_active {
        let mut state = ctx.state.lock().await;
        kick_animation_locked(
            &mut state,
            ctx.animation_worker,
            ctx.animation_active,
            ctx.last_frame_instant,
        );
    }

    false
}

enum GestureCommand<'a> {
    NoAction,
    Known(IpcCommand),
    Unknown(&'a str),
}

fn classify_gesture_command(cmd: &str) -> GestureCommand<'_> {
    if cmd.is_empty() {
        GestureCommand::NoAction
    } else if let Some(cmd) = config::parse_command(cmd) {
        GestureCommand::Known(cmd)
    } else {
        GestureCommand::Unknown(cmd)
    }
}

fn diagnose_gesture_dispatch(event: GestureEvent, command: &str) -> GestureCommand<'_> {
    let classified = classify_gesture_command(command);
    match &classified {
        GestureCommand::NoAction => gesture_diagnostics::emit_dispatch(event, "no_action", None),
        GestureCommand::Known(_) => {
            let canonical = config::canonical_action_id(command);
            gesture_diagnostics::emit_dispatch(event, "known", Some(&canonical));
        }
        GestureCommand::Unknown(_) => gesture_diagnostics::emit_dispatch(event, "unknown", None),
    }
    classified
}

/// Handle a touchpad/scroll gesture; returns true when the daemon should shut down.
async fn handle_gesture_event(
    ctx: &mut EventLoopCtx<'_>,
    gesture_event: GestureEvent,
    foreground: Option<u64>,
) -> bool {
    let gesture_config = {
        let state = ctx.state.lock().await;
        state.config.gestures.clone()
    };

    if !gesture_config.enabled {
        return false;
    }

    let cmd_str = match gesture_event {
        GestureEvent::SwipeLeft => &gesture_config.swipe_left,
        GestureEvent::SwipeRight => &gesture_config.swipe_right,
        GestureEvent::SwipeUp => &gesture_config.swipe_up,
        GestureEvent::SwipeDown => &gesture_config.swipe_down,
        GestureEvent::ScrollUp => &gesture_config.scroll_up,
        GestureEvent::ScrollDown => &gesture_config.scroll_down,
    };

    match diagnose_gesture_dispatch(gesture_event, cmd_str) {
        GestureCommand::NoAction => {}
        GestureCommand::Known(cmd) => {
            debug!("Gesture {:?} triggered, executing {:?}", gesture_event, cmd);
            if let Some(mode) = shutdown_mode_for_command(&cmd) {
                warn!(
                    "Gesture {:?} requested {}; running shutdown cleanup",
                    gesture_event,
                    mode.label()
                );
                run_shutdown_cleanup(ctx.state, mode, ctx.quit_fallback).await;
                return true;
            }
            {
                let mut state = ctx.state.lock().await;
                let Some(response) = handle_input_command(&mut state, cmd, foreground) else {
                    return false;
                };
                if let IpcResponse::Error { message } = response {
                    warn!("Gesture command failed: {}", log_text::text(message));
                }
                if state.is_animating() && !*ctx.animation_active {
                    kick_animation_locked(
                        &mut state,
                        ctx.animation_worker,
                        ctx.animation_active,
                        ctx.last_frame_instant,
                    );
                }
            }
        }
        GestureCommand::Unknown(cmd) => {
            warn!("Unknown command for gesture: {}", log_text::text(cmd));
        }
    }

    false
}

#[cfg(test)]
mod gesture_dispatch_tests {
    use super::*;

    #[test]
    fn configured_wheel_nudges_resolve_for_gesture_dispatch() {
        let config: config::Config = toml::from_str(
            "[gestures]\nscroll_up = \"nudge_left\"\nscroll_down = \"nudge_right\"\n",
        )
        .unwrap();
        assert!(matches!(
            classify_gesture_command(&config.gestures.scroll_up),
            GestureCommand::Known(IpcCommand::NudgeLeft)
        ));
        assert!(matches!(
            classify_gesture_command(&config.gestures.scroll_down),
            GestureCommand::Known(IpcCommand::NudgeRight)
        ));
    }

    #[test]
    fn classify_empty_known_and_unknown_commands() {
        assert!(matches!(
            classify_gesture_command(""),
            GestureCommand::NoAction
        ));
        assert!(matches!(
            classify_gesture_command("focus_left"),
            GestureCommand::Known(IpcCommand::FocusLeft)
        ));
        assert!(matches!(
            classify_gesture_command("not a real command"),
            GestureCommand::Unknown("not a real command")
        ));
    }
}

/// Open the config file in the user's editor and arm the "Edit Config" pull, so
/// a single-instance editor that raises an existing window on another workspace
/// gets pulled to the active workspace (see `try_edit_config_pull`).
///
/// The pull is armed optimistically before the shell dispatch: `shell::open` is
/// fire-and-forget so the event loop is never stalled on association resolution.
/// A failed launch leaves a stale arming that self-expires via
/// `EDIT_CONFIG_PULL_TTL` without false pulls (only title-matched editors fire).
async fn launch_config_editor(ctx: &mut EventLoopCtx<'_>) {
    let Some(path) = config::config_paths()
        .into_iter()
        .find(|p| p.exists())
        .or_else(|| config::config_paths().into_iter().next())
    else {
        return;
    };
    let filename = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if !filename.is_empty() {
        ctx.state.lock().await.pending_edit_config_pull =
            Some((std::time::Instant::now(), filename));
    }
    leopardwm_platform_win32::shell::open(&path);
}

async fn handle_release_all_windows(ctx: &mut EventLoopCtx<'_>) {
    warn!("Tray: Release all windows requested");
    let release_error = {
        let mut state = ctx.state.lock().await;
        state.release_all_windows().err().map(|error| {
            warn!("Tray release all windows failed: {}", error);
            error.to_string()
        })
    };
    if let Some(ref mgr) = ctx.tray_manager {
        let state = ctx.state.lock().await;
        mgr.update_pause_text(state.paused);
        mgr.update_tooltip(
            state.all_managed_window_ids().len(),
            state.monitors.len(),
            state.paused,
            Some((
                ctx.hotkey_state.registered_count,
                ctx.hotkey_state.requested_count,
            )),
            (state.active_workspace_idx(state.focused_monitor) + 1) as u8,
        );
    }
    let language = ctx.state.lock().await.config.appearance.language.clone();
    if let Some(error) = release_error {
        std::thread::spawn(move || {
            use windows::core::{w, HSTRING};
            use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
            let message = HSTRING::from(locale::format(
                &language,
                "dialog.release_failed",
                &[("error", &error)],
            ));
            unsafe {
                let _ = MessageBoxW(None, &message, w!("LeopardWM"), MB_OK | MB_ICONERROR);
            }
        });
    } else {
        let event_tx_clone = ctx.event_tx.clone();
        std::thread::spawn(move || {
            use windows::core::{w, HSTRING};
            use windows::Win32::UI::WindowsAndMessaging::{
                MessageBoxW, IDYES, MB_ICONQUESTION, MB_YESNO,
            };
            let result = unsafe {
                MessageBoxW(
                    None,
                    &HSTRING::from(locale::text(&language, "dialog.release_complete")),
                    w!("LeopardWM"),
                    MB_YESNO | MB_ICONQUESTION,
                )
            };
            if result == IDYES {
                let _ =
                    event_tx_clone.blocking_send(DaemonEvent::Tray(tray::TrayEvent::TogglePause));
            }
        });
    }
}

async fn set_tray_center_columns(
    ctx: &mut EventLoopCtx<'_>,
    mode: config::CenterColumnsConfig,
    label: &str,
) {
    let mut state = ctx.state.lock().await;
    if state.config.layout.center_columns.center_columns != mode {
        state.config.layout.center_columns.center_columns = mode;
        info!("Tray: Center columns set to {label}");
        let cfg = state.config.clone();
        state.with_icon_refresh_scope(|state| {
            state.apply_config(cfg);
            if let Err(e) = state.apply_layout() {
                warn!("Layout apply after center columns change failed: {}", e);
            }
        });
        let _ = state.config.save();
    }
    sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
}

async fn handle_tray_event(ctx: &mut EventLoopCtx<'_>, tray_event: tray::TrayEvent) {
    match tray_event {
        tray::TrayEvent::Refresh => {
            info!("Tray: Refresh requested");
            let mut state = ctx.state.lock().await;
            let response = state.handle_command(IpcCommand::Refresh);
            if let IpcResponse::Error { message } = response {
                warn!("Refresh failed: {}", log_text::text(message));
            }
        }
        tray::TrayEvent::Reload => {
            info!("Tray: Reload config requested");
            let response = {
                let mut state = ctx.state.lock().await;
                state.handle_command(IpcCommand::Reload)
            };

            if matches!(response, IpcResponse::Ok) {
                finish_successful_config_reload(ctx).await;
            } else if let IpcResponse::Error { message } = response {
                warn!("Reload failed: {}", log_text::text(message));
            }
        }
        tray::TrayEvent::Exit => {
            info!("Tray: Exit requested");
            // Route tray exit through the unified shutdown path so all
            // cleanup (save_state + uncloak/reset) stays consistent.
            let _ = ctx.event_tx.send(DaemonEvent::Shutdown).await;
        }
        tray::TrayEvent::TogglePause => {
            let mut state = ctx.state.lock().await;
            if let Err(e) = state.toggle_pause("tray toggle") {
                warn!("Tray toggle pause failed: {}", e);
            }
            if let Some(ref mgr) = ctx.tray_manager {
                mgr.update_pause_text(state.paused);
                let wc = state.all_managed_window_ids().len();
                let mc = state.monitors.len();
                let aws = (state.active_workspace_idx(state.focused_monitor) + 1) as u8;
                mgr.update_tooltip(
                    wc,
                    mc,
                    state.paused,
                    Some((
                        ctx.hotkey_state.registered_count,
                        ctx.hotkey_state.requested_count,
                    )),
                    aws,
                );
            }
        }
        tray::TrayEvent::OpenConfig => {
            info!("Tray: Settings requested");
            let (config_snapshot, hc) = {
                let mut st = ctx.state.lock().await;
                st.refresh_high_contrast();
                (st.config.clone(), st.high_contrast)
            };
            *ctx.settings_handle = settings::SettingsWindowHandle::open(
                config_snapshot,
                Arc::downgrade(ctx.settings_sync_tx),
                None,
                hc,
                ctx.hotkey_state.failed_binds.clone(),
            );
        }
        tray::TrayEvent::OpenAbout => {
            info!("Tray: About requested");
            let (config_snapshot, hc) = {
                let mut st = ctx.state.lock().await;
                st.refresh_high_contrast();
                (st.config.clone(), st.high_contrast)
            };
            *ctx.settings_handle = settings::SettingsWindowHandle::open(
                config_snapshot,
                Arc::downgrade(ctx.settings_sync_tx),
                Some("about"),
                hc,
                ctx.hotkey_state.failed_binds.clone(),
            );
        }
        tray::TrayEvent::EditConfig => {
            info!("Tray: Edit config requested");
            launch_config_editor(ctx).await;
        }
        tray::TrayEvent::ViewLogs => {
            info!("Tray: View logs requested");
            let log_dir = leopardwm_ipc::log_dir();
            if let Err(e) = leopardwm_ipc::anchored_fs::AnchoredDir::for_path(&log_dir) {
                warn!(
                    "Failed to create log directory {}: {}",
                    log_text::path(log_dir.display()),
                    e
                );
                return;
            }
            leopardwm_platform_win32::shell::open(&log_dir);
        }
        tray::TrayEvent::ReleaseAllWindows => handle_release_all_windows(ctx).await,
        tray::TrayEvent::ToggleActiveBorder => {
            let mut state = ctx.state.lock().await;
            state.config.appearance.active_border = !state.config.appearance.active_border;
            let on = state.config.appearance.active_border;
            info!("Tray: Active border toggled to {}", on);
            if on {
                if let Some(hwnd) = state.previous_focused_hwnd {
                    state.show_border(hwnd);
                }
            } else {
                state.hide_border();
            }
            let _ = state.config.save();
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::ToggleFocusNewWindows => {
            let mut state = ctx.state.lock().await;
            state.config.behavior.focus_new_windows = !state.config.behavior.focus_new_windows;
            info!(
                "Tray: Focus new windows toggled to {}",
                state.config.behavior.focus_new_windows
            );
            let _ = state.config.save();
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::ToggleFocusFollowsMouse => {
            let enabled = {
                let mut state = ctx.state.lock().await;
                state.config.behavior.focus_follows_mouse =
                    !state.config.behavior.focus_follows_mouse;
                if !state.config.behavior.focus_follows_mouse {
                    state.focus_follows_mouse_generation =
                        state.focus_follows_mouse_generation.wrapping_add(1);
                }
                info!(
                    "Tray: Focus follows mouse toggled to {}",
                    state.config.behavior.focus_follows_mouse
                );
                let _ = state.config.save();
                sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
                state.config.behavior.focus_follows_mouse
            };
            sync_mouse_hook(enabled, ctx.mouse_hook_handle, ctx.event_tx);
            if !enabled {
                if let Some(handle) = ctx.focus_follows_mouse_timer.take() {
                    handle.abort();
                }
            }
        }
        tray::TrayEvent::ToggleKeepAwake => {
            let mut state = ctx.state.lock().await;
            state.config.behavior.keep_awake = !state.config.behavior.keep_awake;
            let on = state.config.behavior.keep_awake;
            info!("Tray: Keep awake toggled to {}", on);
            let _ = state.config.save();
            ctx.keep_awake.set(on);
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::SetTaskbarButtons(mode) => {
            let mut state = ctx.state.lock().await;
            state.config.behavior.taskbar_buttons = mode;
            info!("Tray: Taskbar buttons set to {:?}", mode);
            let _ = state.config.save();
            state.sync_taskbar_buttons();
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::ToggleAutoStart => {
            use leopardwm_platform_win32::autostart;
            let current = autostart::get_autostart().unwrap_or(false);
            let target = !current;
            let result = if target {
                std::env::current_exe()
                    .map_err(anyhow::Error::from)
                    .and_then(|exe| autostart::enable_autostart(&exe))
            } else {
                autostart::disable_autostart()
            };
            match result {
                Ok(()) => info!(
                    "Tray: Auto-start {}",
                    if target { "enabled" } else { "disabled" }
                ),
                Err(e) => warn!("Tray: failed to update auto-start: {}", log_text::text(e)),
            }
            let state_guard = ctx.state.lock().await;
            sync_tray_toggles(ctx.tray_manager, &state_guard.config);
        }
        tray::TrayEvent::SetCenteringCenter => {
            let mut state = ctx.state.lock().await;
            if state.config.layout.centering_mode != config::CenteringModeConfig::Center {
                state.config.layout.centering_mode = config::CenteringModeConfig::Center;
                info!("Tray: Centering mode set to Center");
                let cfg = state.config.clone();
                state.apply_config(cfg);
                if let Err(e) = state.apply_layout() {
                    warn!("Layout apply after centering change failed: {}", e);
                }
                let _ = state.config.save();
            }
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::OpenReleasesPage => {
            info!("Tray: opening releases page");
            leopardwm_platform_win32::shell::open(update_check::RELEASES_PAGE_URL);
        }
        tray::TrayEvent::SetCenteringJustInView => {
            let mut state = ctx.state.lock().await;
            if state.config.layout.centering_mode != config::CenteringModeConfig::JustInView {
                state.config.layout.centering_mode = config::CenteringModeConfig::JustInView;
                info!("Tray: Centering mode set to JustInView");
                let cfg = state.config.clone();
                state.apply_config(cfg);
                if let Err(e) = state.apply_layout() {
                    warn!("Layout apply after centering change failed: {}", e);
                }
                let _ = state.config.save();
            }
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::SetCenteringOnOverflow => {
            let mut state = ctx.state.lock().await;
            if state.config.layout.centering_mode != config::CenteringModeConfig::OnOverflow {
                state.config.layout.centering_mode = config::CenteringModeConfig::OnOverflow;
                info!("Tray: Centering mode set to OnOverflow");
                let cfg = state.config.clone();
                state.apply_config(cfg);
                if let Err(e) = state.apply_layout() {
                    warn!("Layout apply after centering change failed: {}", e);
                }
                let _ = state.config.save();
            }
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::SetCenterColumnsOff => {
            set_tray_center_columns(ctx, config::CenterColumnsConfig::Off, "Off").await;
        }
        tray::TrayEvent::SetCenterColumnsSingle => {
            set_tray_center_columns(ctx, config::CenterColumnsConfig::Single, "Single").await;
        }
        tray::TrayEvent::SetCenterColumnsFit => {
            set_tray_center_columns(ctx, config::CenterColumnsConfig::Fit, "Fit").await;
        }
        tray::TrayEvent::SetPlacementNewColumn => {
            let mut state = ctx.state.lock().await;
            if state.config.behavior.new_window_placement != config::NewWindowPlacement::NewColumn {
                state.config.behavior.new_window_placement = config::NewWindowPlacement::NewColumn;
                info!("Tray: New-window placement set to NewColumn");
                let _ = state.config.save();
            }
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
        tray::TrayEvent::SetPlacementInColumn => {
            let mut state = ctx.state.lock().await;
            if state.config.behavior.new_window_placement != config::NewWindowPlacement::InColumn {
                state.config.behavior.new_window_placement = config::NewWindowPlacement::InColumn;
                info!("Tray: New-window placement set to InColumn");
                let _ = state.config.save();
            }
            sync_tray_after_quick_toggle(ctx.tray_manager, &mut state);
        }
    }
}

fn spawn_periodic_ticker(event_tx: &mpsc::Sender<DaemonEvent>) {
    let tx = event_tx.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(crate::state::PERIODIC_CHECK_INTERVAL);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if tx.send(DaemonEvent::PeriodicCheck).await.is_err() {
                break;
            }
        }
    });
}

fn run_periodic_checks(state: &mut AppState) -> bool {
    if state.topmost_recheck {
        state.reconcile_floating_topmost(true);
    }
    state.retry_pending_unresponsive_focus();
    let focus_changed = state.check_tracked_focus_liveness();
    let moves_checked = state.recheck_deferred_window_moves();
    let scratchpad_rechecked = state.recheck_hidden_scratchpad_park();
    let inactive_rechecked = state.recheck_inactive_workspace_parks();
    focus_changed || moves_checked || scratchpad_rechecked || inactive_rechecked
}

async fn handle_periodic_check(ctx: &mut EventLoopCtx<'_>) {
    let mut state = ctx.state.lock().await;
    if !run_periodic_checks(&mut state) {
        return;
    }
    if state.overview_open {
        state.refresh_overview_model();
    }
    if state.is_animating() && !*ctx.animation_active {
        kick_animation_locked(
            &mut state,
            ctx.animation_worker,
            ctx.animation_active,
            ctx.last_frame_instant,
        );
    }
}

async fn handle_tab_strip_icon_poll(state: &Arc<Mutex<AppState>>) {
    // Single lock: check-and-refresh atomically so the state
    // we gated on (overlay present, workspace not fullscreen,
    // a Tabbed column exists, not paused) can't shift between
    // the check and the refresh call.
    let mut s = state.lock().await;
    let needs_refresh = !s.tab_strip_overlays.is_empty()
        && !s.paused
        && s.focused_workspace().is_some_and(|ws| {
            !ws.is_fullscreen()
                && ws
                    .rows()
                    .iter()
                    .any(|r| r.columns().iter().any(|c| c.is_tabbed()))
        });
    if needs_refresh {
        s.update_tab_strip();
    }
}

/// Persist the current workspace state to disk. The JSON snapshot is
/// built under the `AppState` lock (held only for the build), then the
/// filesystem write is dispatched to a blocking thread so the main event
/// loop is never blocked on I/O.
async fn handle_persist_state_now(state: &Arc<Mutex<AppState>>) {
    let json = {
        let s = state.lock().await;
        s.build_state_json()
    };
    match json {
        Ok(s) => {
            tokio::task::spawn_blocking(move || {
                if let Err(e) = AppState::write_state_file(&s) {
                    warn!("debounced save failed: {}", log_text::text(e));
                }
            });
        }
        Err(e) => warn!("debounced save serialize failed: {}", log_text::text(e)),
    }
}

/// Install the debounced save channel and spawn the coalescing task.
///
/// `request_save_if_changed` posts a `()` request when its persisted-field
/// signature changes; the task coalesces a burst into at most ~one
/// persist/second. The task itself never touches `AppState` (which is
/// not `Send`): after the quiet period it asks the main loop to persist
/// via `DaemonEvent::PersistStateNow`, which builds the snapshot under
/// the lock and writes it off-loop. The task exits when the daemon drops
/// its sender at shutdown, or when the event channel closes.
async fn spawn_debounced_save(state: &Arc<Mutex<AppState>>, event_tx: &mpsc::Sender<DaemonEvent>) {
    let (save_tx, mut save_rx) = mpsc::channel::<()>(8);
    {
        let mut g = state.lock().await;
        g.install_save_channel(save_tx);
    }
    let persist_tx = event_tx.clone();
    tokio::spawn(async move {
        const DEBOUNCE: Duration = Duration::from_millis(1000);
        loop {
            if save_rx.recv().await.is_none() {
                break;
            }
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(DEBOUNCE) => break,
                    r = save_rx.recv() => {
                        if r.is_none() {
                            return;
                        }
                    }
                }
            }
            if persist_tx.send(DaemonEvent::PersistStateNow).await.is_err() {
                break;
            }
        }
    });
}

async fn handle_tab_action(
    state: &Arc<Mutex<AppState>>,
    monitor: isize,
    workspace_idx: usize,
    row_idx: usize,
    column_idx: usize,
    tab_idx: usize,
    action: leopardwm_platform_win32::tab_strip::TabAction,
) {
    handle_tab_action_with_restore(
        state,
        monitor,
        workspace_idx,
        row_idx,
        column_idx,
        tab_idx,
        action,
        leopardwm_platform_win32::restore_window_no_activate,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn handle_tab_action_with_restore(
    state: &Arc<Mutex<AppState>>,
    monitor: isize,
    workspace_idx: usize,
    row_idx: usize,
    column_idx: usize,
    tab_idx: usize,
    action: leopardwm_platform_win32::tab_strip::TabAction,
    restore: impl FnOnce(u64) -> Result<(), leopardwm_platform_win32::Win32Error>,
) {
    use leopardwm_platform_win32::tab_strip::TabAction;
    match action {
        TabAction::Activate => {
            let mut s = state.lock().await;
            if let Some(IpcResponse::Error { message }) = s
                .handle_tab_action_activation_with_restore(
                    monitor,
                    workspace_idx,
                    row_idx,
                    column_idx,
                    tab_idx,
                    restore,
                )
            {
                warn!(
                    "SetActiveTab from tab click failed: {}",
                    log_text::text(message)
                );
            }
        }
        TabAction::Close => {
            let s = state.lock().await;
            let target_hwnd = s
                .workspaces
                .get(&monitor)
                .and_then(|wss| wss.get(workspace_idx))
                .and_then(|ws| ws.column_for_row(row_idx, column_idx))
                .and_then(|col| col.get(tab_idx));
            drop(s);
            match target_hwnd {
                Some(hwnd) => {
                    if let Err(e) = leopardwm_platform_win32::close_window(hwnd) {
                        warn!("close_window from tab strip failed: {}", e);
                    }
                }
                None => debug!(
                    "TabAction::Close target missing (monitor={}, ws={}, row={}, col={}, tab={})",
                    monitor, workspace_idx, row_idx, column_idx, tab_idx
                ),
            }
        }
        TabAction::Untab => {
            let mut s = state.lock().await;
            if s.focused_monitor != monitor {
                s.focused_monitor = monitor;
            }
            s.pending_tab_focus = Some(crate::state::PendingTabFocus {
                monitor,
                workspace_idx,
                row_idx,
                column_idx,
                tab_idx,
                set_at: std::time::Instant::now(),
            });
            let proceed = match s.focused_workspace_mut() {
                None => false,
                Some(ws) => {
                    if ws.set_focus_in_row(row_idx, column_idx, 0).is_err() {
                        false
                    } else if let Err(e) = ws.set_active_tab_in_row(row_idx, column_idx, tab_idx) {
                        warn!("Untab set_active_tab_in_row failed: {}", e);
                        false
                    } else {
                        let col_len = ws
                            .column_for_row(row_idx, column_idx)
                            .map_or(0, |c| c.windows().len());
                        col_len > 1
                    }
                }
            };
            if proceed {
                let resp = s.untab_tiled_focus();
                if let IpcResponse::Error { message } = resp {
                    warn!(
                        "ExpelToRight from untab failed: {}",
                        log_text::text(message)
                    );
                    s.pending_tab_focus = None;
                }
            } else {
                s.pending_tab_focus = None;
            }
        }
        TabAction::Rename => {
            let s = state.lock().await;
            // Only one rename popup in flight at a time.
            if s.rename_dialog_active
                .swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                debug!("Rename popup already active, ignoring duplicate request");
            } else {
                let initial = s.tab_title_for(monitor, workspace_idx, row_idx, column_idx, tab_idx);
                let (tab_rect, colors) =
                    match s
                        .tab_strip_overlays
                        .get(&(monitor, workspace_idx, row_idx, column_idx))
                    {
                        Some(strip) => (strip.tab_screen_rect(tab_idx), strip.current_colors()),
                        None => (None, None),
                    };
                // Capture the HWND before opening the popup: column closes, reorders,
                // or untabs during the dialog must not retarget the title override.
                let target_hwnd_opt = s
                    .workspaces
                    .get(&monitor)
                    .and_then(|wss| wss.get(workspace_idx))
                    .and_then(|ws| ws.column_for_row(row_idx, column_idx))
                    .and_then(|col| col.get(tab_idx));
                let icon = target_hwnd_opt.and_then(leopardwm_platform_win32::get_window_icon);
                let tx = s.rename_result_tx.as_ref().map(Arc::downgrade);
                let guard = s.rename_dialog_active.clone();
                let guard_for_spawn_failure = guard.clone();
                drop(s);
                match (tab_rect, colors, target_hwnd_opt) {
                    (Some(rect), Some(c), Some(target_hwnd)) => {
                        let spawn_res = std::thread::Builder::new()
                            .name("tab-rename-popup".into())
                            .spawn(move || {
                                let result =
                                    leopardwm_platform_win32::dialog::show_rename_inline_popup(
                                        initial,
                                        rect,
                                        c.active_bg,
                                        c.active_text,
                                        icon,
                                    )
                                    .unwrap_or_else(|e| {
                                        warn!("Rename popup failed to open: {}", e);
                                        None
                                    });
                                if let Some(sender) = tx.and_then(|tx| tx.upgrade()) {
                                    let _ = sender.send(crate::events::TabRenameResult {
                                        monitor,
                                        workspace_idx,
                                        row_idx,
                                        column_idx,
                                        tab_idx,
                                        target_hwnd,
                                        new_title: result,
                                    });
                                }
                                guard.store(false, std::sync::atomic::Ordering::SeqCst);
                            });
                        // A failed spawn never runs the closure that clears the flag; reset
                        // it here or all later rename requests would be suppressed.
                        if let Err(e) = spawn_res {
                            warn!("Failed to spawn rename popup thread: {}", e);
                            guard_for_spawn_failure
                                .store(false, std::sync::atomic::Ordering::SeqCst);
                        }
                    }
                    _ => {
                        debug!(
                            "TabAction::Rename: strip not visible, tab idx out of range, or HWND missing"
                        );
                        guard.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                }
            }
        }
    }
}

// AppState is !Send/!Sync in every build: overlay fields store HWND
// (BorderFrame, TabStripOverlay, OverviewOverlay). These tests still wrap
// it in Arc<tokio::Mutex<AppState>> because handle_tab_action's production
// signature requires that shape; Rc would change the event-loop API.
#[allow(clippy::arc_with_non_send_sync)]
#[cfg(test)]
mod tab_action_tests {
    use super::*;
    use crate::state::PendingTabFocus;
    use leopardwm_platform_win32::{TabAction, Win32Error};
    use std::time::Instant;

    fn monitor(id: isize, primary: bool) -> MonitorInfo {
        MonitorInfo {
            monitor_path: None,
            id,
            rect: Rect::new((id - 1) as i32 * 1920, 0, 1920, 1080),
            work_area: Rect::new((id - 1) as i32 * 1920, 0, 1920, 1040),
            is_primary: primary,
            device_name: format!("DISPLAY{id}"),
            scale_factor: 1.0,
        }
    }

    #[tokio::test]
    async fn tab_activation_drops_stale_captured_workspace() {
        let mut app = AppState::new_with_config(Config::default(), vec![monitor(1, true)]);
        app.ensure_workspace_exists(1, 1);
        let state = Arc::new(Mutex::new(app));

        handle_tab_action(&state, 1, 1, 0, 0, 0, TabAction::Activate).await;

        let app = state.lock().await;
        assert_eq!(app.focused_monitor, 1);
        assert_eq!(app.active_workspace_idx(1), 0);
        assert!(app.pending_tab_focus.is_none());
    }

    #[tokio::test]
    async fn tab_activation_applies_valid_captured_monitor_and_column() {
        let mut app =
            AppState::new_with_config(Config::default(), vec![monitor(1, true), monitor(2, false)]);
        let workspace = app.workspaces.get_mut(&2).unwrap().first_mut().unwrap();
        workspace.insert_window(100, None).unwrap();
        workspace.insert_window_in_column(200, 0).unwrap();
        workspace.set_focus(0, 0).unwrap();
        workspace.toggle_focused_column_tabbed_mode();
        let state = Arc::new(Mutex::new(app));

        handle_tab_action_with_restore(&state, 2, 0, 0, 0, 1, TabAction::Activate, |_| Ok(()))
            .await;

        let app = state.lock().await;
        assert_eq!(app.focused_monitor, 2);
        let workspace = &app.workspaces[&2][0];
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(1));
        assert_eq!(workspace.focused_window(), Some(200));
    }

    #[tokio::test]
    async fn tab_activation_in_second_row_switches_row_and_activates_tab() {
        let mut app = AppState::new_with_config(Config::default(), vec![monitor(1, true)]);
        {
            let workspace = app.workspaces.get_mut(&1).unwrap().first_mut().unwrap();
            workspace.set_row_layout(&[0.5, 0.5]);
            workspace.insert_window_in_row(100, 0, None).unwrap();
            workspace.insert_window_in_row(200, 1, None).unwrap();
            workspace
                .insert_window_in_row_column_at(201, 1, 0, 1)
                .unwrap();
            workspace.set_focus_in_row(1, 0, 0).unwrap();
            workspace.toggle_focused_column_tabbed_mode();
            workspace.set_focus_in_row(0, 0, 0).unwrap();
        }
        let state = Arc::new(Mutex::new(app));

        handle_tab_action_with_restore(&state, 1, 0, 1, 0, 1, TabAction::Activate, |_| Ok(()))
            .await;

        let app = state.lock().await;
        let workspace = &app.workspaces[&1][0];
        assert_eq!(workspace.focused_row(), 1);
        assert_eq!(
            workspace.column_for_row(1, 0).unwrap().active_tab_idx(),
            Some(1)
        );
        assert_eq!(workspace.focused_window(), Some(201));
    }

    #[tokio::test]
    async fn tab_activation_restore_failure_preserves_routing_state() {
        let mut app =
            AppState::new_with_config(Config::default(), vec![monitor(1, true), monitor(2, false)]);
        let workspace = app.workspaces.get_mut(&2).unwrap().first_mut().unwrap();
        workspace.insert_window(100, None).unwrap();
        workspace.insert_window_in_column(200, 0).unwrap();
        workspace.set_focus(0, 0).unwrap();
        workspace.toggle_focused_column_tabbed_mode();
        workspace.insert_window(300, None).unwrap();
        workspace.set_focus(1, 0).unwrap();
        workspace.mark_minimized(200);
        app.previous_focused_hwnd = Some(100);
        app.last_placed_layout_rects
            .insert(100, Rect::new(1, 2, 3, 4));
        app.pending_tab_focus = Some(PendingTabFocus {
            monitor: 1,
            workspace_idx: 0,
            row_idx: 0,
            column_idx: 0,
            tab_idx: 0,
            set_at: Instant::now(),
        });
        let state = Arc::new(Mutex::new(app));

        handle_tab_action_with_restore(&state, 2, 0, 0, 0, 1, TabAction::Activate, |_| {
            Err(Win32Error::WindowNotFound(200))
        })
        .await;

        let app = state.lock().await;
        assert_eq!(app.focused_monitor, 1);
        assert_eq!(app.previous_focused_hwnd, Some(100));
        assert_eq!(
            app.last_placed_layout_rects.get(&100),
            Some(&Rect::new(1, 2, 3, 4))
        );
        let pending = app.pending_tab_focus.unwrap();
        assert_eq!(
            (
                pending.monitor,
                pending.workspace_idx,
                pending.row_idx,
                pending.column_idx,
                pending.tab_idx
            ),
            (1, 0, 0, 0, 0)
        );
        let workspace = &app.workspaces[&2][0];
        assert!(workspace.is_minimized(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(0));
        assert_eq!(workspace.focused_column_index(), 1);
        assert_eq!(workspace.focused_window(), Some(300));
    }

    #[tokio::test]
    async fn untab_expels_clicked_tab_while_floating_window_has_focus() {
        const FLOATING: u64 = 900;
        let mut app = AppState::new_with_config(Config::default(), vec![monitor(1, true)]);
        let workspace = app.focused_workspace_mut().unwrap();
        workspace.insert_window(100, None).unwrap();
        workspace.insert_window_in_column(200, 0).unwrap();
        workspace.set_focus(0, 0).unwrap();
        workspace.toggle_focused_column_tabbed_mode();
        workspace.insert_window(300, None).unwrap();
        workspace.set_focus(1, 0).unwrap();
        workspace
            .add_floating(FLOATING, Rect::new(100, 100, 500, 400))
            .unwrap();
        app.previous_focused_hwnd = Some(FLOATING);
        let state = Arc::new(Mutex::new(app));

        handle_tab_action(&state, 1, 0, 0, 0, 1, TabAction::Untab).await;

        let app = state.lock().await;
        let workspace = app.focused_workspace().unwrap();
        let columns: Vec<_> = workspace
            .columns()
            .iter()
            .map(|c| c.windows().to_vec())
            .collect();
        assert_eq!(columns, vec![vec![100], vec![200], vec![300]]);
        assert_eq!(workspace.focused_window(), Some(200));
        assert_eq!(app.focused_floating_window(), Some(FLOATING));
    }

    #[tokio::test]
    async fn tab_activation_drops_invalid_captured_column() {
        let mut app =
            AppState::new_with_config(Config::default(), vec![monitor(1, true), monitor(2, false)]);
        let workspace = app.workspaces.get_mut(&2).unwrap().first_mut().unwrap();
        workspace.insert_window(100, None).unwrap();
        workspace.insert_window_in_column(200, 0).unwrap();
        workspace.set_focus(0, 1).unwrap();
        workspace.toggle_focused_column_tabbed_mode();
        let state = Arc::new(Mutex::new(app));

        handle_tab_action(&state, 2, 0, 0, 1, 0, TabAction::Activate).await;

        let app = state.lock().await;
        assert_eq!(app.focused_monitor, 1);
        let workspace = &app.workspaces[&2][0];
        assert_eq!(workspace.focused_window(), Some(200));
        assert_eq!(workspace.column(0).unwrap().active_tab_idx(), Some(1));
        assert!(app.pending_tab_focus.is_none());
    }
}

async fn handle_overview_event(
    ctx: &mut EventLoopCtx<'_>,
    event: leopardwm_platform_win32::overview::OverviewEvent,
) {
    use leopardwm_platform_win32::overview::OverviewEvent;
    let bindings = ctx.hotkey_state.generation;
    let handled_by_strip = ctx.state.lock().await.with_icon_refresh_scope(|s| {
        s.handle_strip_event(
            event,
            bindings,
            leopardwm_platform_win32::overview::is_input_session_current,
        )
    });
    if handled_by_strip {
        return;
    }
    match event {
        OverviewEvent::ActivateWindow(wid) => {
            let mut s = ctx.state.lock().await;
            s.activate_overview_window(wid);
        }
        OverviewEvent::SwitchWorkspace {
            monitor_id,
            workspace_index: idx,
        } => {
            let mut s = ctx.state.lock().await;
            let resp = s.with_icon_refresh_scope(|s| {
                s.hide_overview_animated_for(monitor_id, Some(idx));
                if let Some(monitor) = monitor_id {
                    s.switch_workspace_on_monitor(monitor, (idx + 1) as u8, None, true, None)
                } else {
                    s.handle_command(IpcCommand::SwitchWorkspace {
                        index: (idx + 1) as u8,
                    })
                }
            });
            if let IpcResponse::Error { message } = resp {
                warn!(
                    "Overview workspace switch failed: {}",
                    log_text::text(message)
                );
            }
        }
        OverviewEvent::MoveWindow {
            window_id,
            forward,
            generation,
            binding_generation,
        } => {
            let binding_current =
                binding_generation.is_none_or(|bound| bound == ctx.hotkey_state.generation);
            let mut s = ctx.state.lock().await;
            if let IpcResponse::Error { message } =
                s.move_overview_window(window_id, forward, generation, binding_current)
            {
                warn!("Overview window move failed: {}", log_text::text(message));
            }
        }
        OverviewEvent::CloseWindow(wid) => {
            if let Err(e) = leopardwm_platform_win32::close_window(wid) {
                warn!("close_window from overview failed: {}", e);
            }
            // WM_CLOSE completes asynchronously — the Destroyed event
            // refreshes the model again. The overview stays open.
            let mut s = ctx.state.lock().await;
            s.refresh_overview_model();
        }
        OverviewEvent::Dismissed { cycle } => {
            let mut s = ctx.state.lock().await;
            if s.is_open_overview_cycle(cycle) && !s.dismiss_strip() {
                // The overlay already played its zoom-out and hid itself
                // before sending Dismissed (or had nothing to animate):
                // pure bookkeeping (open flag + foreground sync) over an
                // idempotent hide.
                s.hide_overview();
            }
        }
        OverviewEvent::Close { cycle } => {
            let mut s = ctx.state.lock().await;
            if s.is_open_overview_cycle(cycle) {
                s.hide_overview_animated(None);
            }
        }
        // Carries no action: the after-event reconcile releases overlay suppression.
        OverviewEvent::CloseFinished => {}
        // Only the strip sends these; see `handle_strip_event`.
        OverviewEvent::Navigate { .. }
        | OverviewEvent::FocusWorkspace(_)
        | OverviewEvent::StepWorkspace { .. } => {}
    }
    let mut state = ctx.state.lock().await;
    if state.is_animating() && !*ctx.animation_active {
        kick_animation_locked(
            &mut state,
            ctx.animation_worker,
            ctx.animation_active,
            ctx.last_frame_instant,
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_tab_rename_submitted(
    state: &Arc<Mutex<AppState>>,
    monitor: isize,
    workspace_idx: usize,
    row_idx: usize,
    column_idx: usize,
    tab_idx: usize,
    target_hwnd: u64,
    new_title: Option<String>,
) {
    let Some(title) = new_title else {
        return;
    };
    let mut s = state.lock().await;
    // Use the HWND captured at spawn time — column mutation
    // during the popup's lifetime would otherwise retarget
    // the override to a different window.
    let hwnd = target_hwnd;
    if !leopardwm_platform_win32::is_window_valid(hwnd) {
        debug!(
            "TabRenameSubmitted: target window gone (monitor={}, ws={}, row={}, col={}, tab={}, hwnd={})",
            monitor, workspace_idx, row_idx, column_idx, tab_idx, hwnd
        );
        return;
    }
    if title.is_empty() {
        s.tab_title_overrides.remove(&hwnd);
    } else if title.len() > leopardwm_platform_win32::dialog::TAB_TITLE_MAX_BYTES {
        // Enforce the title-size limit at the event boundary as well as in the dialog.
        warn!(
            "Rejecting tab title override ({} bytes > {} max)",
            title.len(),
            leopardwm_platform_win32::dialog::TAB_TITLE_MAX_BYTES
        );
        return;
    } else {
        s.tab_title_overrides.insert(hwnd, title);
    }
    s.update_tab_strip();
    let _ = s.save_state();
}

async fn handle_settings_event(
    ctx: &mut EventLoopCtx<'_>,
    settings_event: settings::SettingsEvent,
) {
    match settings_event {
        settings::SettingsEvent::ReportIssue {
            url,
            truncated,
            copied,
        } => {
            use std::os::windows::process::CommandExt;
            let snapshot = {
                let state = ctx.state.lock().await;
                crate::diagnostic_snapshot::create_diagnostic_snapshot(
                    &state,
                    "Settings",
                    env!("CARGO_PKG_VERSION").to_owned(),
                    leopardwm_platform_win32::current_process_integrity(),
                )
            };
            let (file, error) = match snapshot {
                Ok(path) => {
                    let mut argument = std::ffi::OsString::from("/select,\"");
                    argument.push(&path);
                    argument.push("\"");
                    let error = std::process::Command::new("explorer.exe")
                        .raw_arg(argument)
                        .spawn()
                        .err();
                    if let Some(ref error) = error {
                        warn!(
                            "Settings: cannot reveal diagnostic snapshot: {}",
                            log_text::text(error)
                        );
                    }
                    (
                        Some(
                            path.file_name()
                                .unwrap_or_default()
                                .to_string_lossy()
                                .into_owned(),
                        ),
                        error.map(|e| e.to_string()),
                    )
                }
                Err(error) => {
                    warn!(
                        "Settings: cannot create diagnostic snapshot: {}",
                        log_text::text(&error)
                    );
                    (None, Some(error.to_string()))
                }
            };
            leopardwm_platform_win32::shell::open_labeled(&url, "GitHub issue form");
            settings::push_report_status(file, error, truncated, copied);
        }
        settings::SettingsEvent::Saved => {
            info!("Settings: config saved, triggering reload");
            let response = {
                let mut state = ctx.state.lock().await;
                // Settings already logged validation warnings before saving the clamped config.
                state.reload_config(false)
            };
            if matches!(response, IpcResponse::Ok) {
                reload_config_and_hotkeys(ctx).await;
                info!("Hotkeys reloaded after settings save");
            } else if let IpcResponse::Error { message } = response {
                warn!(
                    "Reload after settings save failed: {}",
                    log_text::text(message)
                );
            }
        }
        settings::SettingsEvent::RequestHealth | settings::SettingsEvent::LogFailure => {
            let state = ctx.state.lock().await;
            settings::push_health(&settings::troubleshooting::health(&state));
        }
        settings::SettingsEvent::CreateSnapshot(id) => {
            let state = ctx.state.lock().await;
            let result = diagnostic_snapshot::create_diagnostic_snapshot(
                &state,
                "Settings",
                env!("CARGO_PKG_VERSION").to_string(),
                leopardwm_platform_win32::current_process_integrity(),
            );
            if let Err(error) = &result {
                warn!(
                    "Settings: cannot create diagnostic snapshot: {}",
                    log_text::text(error)
                );
            }
            settings::push_snapshot_result(id, result);
        }
        settings::SettingsEvent::SetRecording(true) => {
            debug!("Settings: recording started, capturing hotkeys");
            set_recording(true);
            ctx.hotkey_state.recording = true;
        }
        settings::SettingsEvent::SetRecording(false) | settings::SettingsEvent::Closed => {
            set_recording(false);
            if ctx.hotkey_state.recording {
                debug!("Settings: recording ended, resuming hotkey matching");
                ctx.hotkey_state.recording = false;
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InterruptedAnimationFrameAction {
    LeaveNewerFrame,
    Resume,
    ReapplyThenResume,
}

pub(crate) fn interrupted_animation_frame_action(
    result: AnimationPlacementResult,
    outstanding_animation_request_id: Option<u64>,
) -> Option<InterruptedAnimationFrameAction> {
    match result {
        AnimationPlacementResult::Stale if outstanding_animation_request_id.is_some() => {
            Some(InterruptedAnimationFrameAction::LeaveNewerFrame)
        }
        AnimationPlacementResult::Stale => Some(InterruptedAnimationFrameAction::Resume),
        AnimationPlacementResult::InvalidatedCurrent => {
            Some(InterruptedAnimationFrameAction::ReapplyThenResume)
        }
        AnimationPlacementResult::Current => None,
    }
}

fn resume_after_interrupted_animation_frame(
    state: &mut AppState,
    animation_worker: &animation_worker::AnimationWorkerHandle,
    action: InterruptedAnimationFrameAction,
) -> bool {
    let can_resume = if action == InterruptedAnimationFrameAction::ReapplyThenResume {
        match state.apply_layout() {
            Ok(crate::layout_apply::LayoutApplyOutcome::Completed) => true,
            Ok(crate::layout_apply::LayoutApplyOutcome::DeferredByRecoveryBarrier) => false,
            Err(error) => {
                warn!(
                    "Current layout landing after invalidated animation frame failed: {}",
                    error
                );
                false
            }
        }
    } else {
        true
    };
    if can_resume && state.is_animating() {
        state.tick_animations(0);
        matches!(state.send_animation_frame(animation_worker), Ok(true))
    } else {
        false
    }
}

fn kick_animation_locked(
    state: &mut AppState,
    animation_worker: &animation_worker::AnimationWorkerHandle,
    animation_active: &mut bool,
    last_frame_instant: &mut Option<std::time::Instant>,
) {
    if !state.is_animating() || *animation_active {
        return;
    }
    if state.should_pace_first_scroll_frame() {
        state.animation_pace_counter = state.animation_pace_counter.saturating_add(1);
        let generation = state.animation_pace_counter;
        if animation_worker.send_pace_first_frame(generation).is_ok() {
            state.pending_animation_pace = Some(generation);
            *animation_active = true;
            *last_frame_instant = Some(std::time::Instant::now());
            return;
        }
    }
    state.pending_animation_pace = None;
    state.tick_animations(0);
    if let Ok(true) = state.send_animation_frame(animation_worker) {
        *animation_active = true;
        *last_frame_instant = Some(std::time::Instant::now());
    }
}

async fn handle_animation_pace_ready(ctx: &mut EventLoopCtx<'_>, generation: u64) {
    {
        let mut state = ctx.state.lock().await;
        if state.pending_animation_pace != Some(generation) {
            return;
        }
        state.pending_animation_pace = None;
        if state.paused
            || state
                .apply_worker_cancelled
                .load(std::sync::atomic::Ordering::SeqCst)
            || state.animation_inflight_request_id.is_some()
            || !state.is_animating()
        {
            *ctx.animation_active = state.animation_inflight_request_id.is_some();
            if !*ctx.animation_active {
                *ctx.last_frame_instant = None;
            }
            return;
        }
    }
    // Use real compositor-paced elapsed time (at least 1ms so sub-millisecond
    // vsync alignment still advances past t = 0.0 without skipping frames on
    // high-refresh displays).
    let delta_ms = ctx
        .last_frame_instant
        .map(|t| t.elapsed().as_millis().clamp(1, 100) as u64)
        .unwrap_or(1);
    *ctx.last_frame_instant = Some(std::time::Instant::now());
    advance_and_dispatch_animation_frame(ctx, delta_ms).await;
}

async fn handle_animation_frame_applied(
    ctx: &mut EventLoopCtx<'_>,
    frame_result: animation_worker::FrameResult,
) {
    let (current_result, outstanding_animation_request_id) = {
        let mut state = ctx.state.lock().await;
        let result = state.handle_animation_placement_result(&frame_result);
        (result, state.animation_inflight_request_id)
    };
    if let Some(action) =
        interrupted_animation_frame_action(current_result, outstanding_animation_request_id)
    {
        if action == InterruptedAnimationFrameAction::LeaveNewerFrame {
            return;
        }
        let resumed = {
            let mut state = ctx.state.lock().await;
            resume_after_interrupted_animation_frame(&mut state, ctx.animation_worker, action)
        };
        *ctx.animation_active = resumed;
        *ctx.last_frame_instant = resumed.then(std::time::Instant::now);
        return;
    }
    if let Err(ref e) = frame_result.apply_result {
        warn!("Animation frame failed: {}", e);
    }
    // Measure real elapsed time (cap at 100ms to prevent jump from stalls)
    let delta_ms = ctx
        .last_frame_instant
        .map(|t| t.elapsed().as_millis().min(100) as u64)
        .unwrap_or(16);
    *ctx.last_frame_instant = Some(std::time::Instant::now());
    advance_and_dispatch_animation_frame(ctx, delta_ms).await;
}

async fn advance_and_dispatch_animation_frame(ctx: &mut EventLoopCtx<'_>, delta_ms: u64) {
    let deferred = {
        let mut state = ctx.state.lock().await;
        if state.display_placement_deferred() {
            if state.display_reconcile_deferred() {
                state.display_change_deferred = true;
            }
            state.display_change_needs_full = true;
            true
        } else {
            false
        }
    };
    if deferred {
        *ctx.animation_active = false;
        *ctx.last_frame_instant = None;
        return;
    }
    let still_animating = {
        let mut state = ctx.state.lock().await;
        let running = state.tick_animations(delta_ms);
        // Update the border after ticking so it uses the windows' interpolated
        // geometry for the same vsync, rather than lagging by one frame.
        // send_animation_frame updates it for continuing frames.
        if !running && !state.is_animating() {
            if let Some(hwnd) = state.previous_focused_hwnd {
                if state.config.appearance.active_border {
                    state.show_border(hwnd);
                }
            }
            state.refresh_live_reorder_drag_hint();
        }
        let still_animating = if running || state.is_animating() {
            matches!(state.send_animation_frame(ctx.animation_worker), Ok(true))
        } else {
            false
        };
        flush_drag_hint(&mut state, ctx.snap_hint_overlay);
        still_animating
    };
    if !still_animating {
        *ctx.animation_active = false;
        *ctx.last_frame_instant = None;
        // Final landing pass: apply exact resting positions.
        // The last animation frame was at an interpolated offset
        // slightly before the target; this pass uses the exact
        // scroll_offset (set to target by tick_animation) and
        // bypasses the worker cache to reposition every window.
        {
            let mut state = ctx.state.lock().await;

            // HWND-recycling guard for ghosted wids: if the
            // source class changed since registration, the HWND
            // was recycled or the window died — drop the entry
            // (GhostEntry::Drop unregisters) without uncloaking.
            let ghost_wids: Vec<u64> = state.ghost_handles.keys().copied().collect();
            let mut surviving: Vec<u64> = Vec::with_capacity(ghost_wids.len());
            for wid in ghost_wids {
                let still_valid = {
                    let class_now = leopardwm_platform_win32::thumbnail::class_name(wid);
                    state
                        .ghost_handles
                        .get(&wid)
                        .map(|e| e.class_at_register == class_now)
                        .unwrap_or(false)
                };
                if still_valid {
                    surviving.push(wid);
                } else {
                    leopardwm_platform_win32::unmark_ghost_cloaked(wid);
                    state.ghost_handles.remove(&wid);
                    // Don't apply_cloak_state — we don't know
                    // what HWND we'd be uncloaking.
                }
            }

            // Keep surviving sources cloaked through the synchronous landing.
            // A thumbnail revocation must never expose the stale source before
            // a current, confirmed non-parked landing.

            // Only this landing pass follows an async frame burst,
            // so it is the only `apply_layout` that needs to fire
            // the sticky-compositor `(w-1 → w)` nudge. Routine
            // applies (focus shifts within view, event refreshes,
            // drag finalizations) skip the nudge to avoid a
            // visible 1 px wobble on every Chromium / Firefox
            // window every time the layout is re-applied.
            state.post_animation_nudge_pending = true;
            let landing_suppress_focus_resync = state.pending_suppress_landing_focus_resync;
            state.with_icon_refresh_scope(|state| {
                let landing_ok = matches!(
                    state.apply_layout(),
                    Ok(crate::layout_apply::LayoutApplyOutcome::Completed)
                );
                if !landing_ok {
                    warn!(
                        "Final landing layout was not completed; dropping any active ghosts \
                         without crossfade"
                    );
                }

                // Expose a source only after a successful current landing. A
                // failed, parked, or invalidated landing remains blocked rather
                // than briefly revealing the stale live HWND when its thumbnail
                // is removed. A landing that timed out has paused tiling, which
                // already released every source, so none is blocked again.
                let mut exposed_ghosts = Vec::with_capacity(surviving.len());
                if landing_ok {
                    for wid in &surviving {
                        if state.physical_landing_is_safe_to_expose(*wid) {
                            leopardwm_platform_win32::unmark_ghost_cloaked(*wid);
                            leopardwm_platform_win32::apply_cloak_state(*wid);
                            exposed_ghosts.push(*wid);
                        } else {
                            warn!(
                                "Ghost source {} remains blocked after an unconfirmed physical landing",
                                wid
                            );
                            state.ghost_sources_pending_safe_landing.insert(*wid);
                        }
                    }
                    let pending: Vec<u64> = state
                        .ghost_sources_pending_safe_landing
                        .iter()
                        .copied()
                        .collect();
                    for wid in pending {
                        if state.physical_landing_is_safe_to_expose(wid) {
                            leopardwm_platform_win32::unmark_ghost_cloaked(wid);
                            leopardwm_platform_win32::apply_cloak_state(wid);
                            state.ghost_sources_pending_safe_landing.remove(&wid);
                        }
                    }
                } else if !state.paused {
                    state
                        .ghost_sources_pending_safe_landing
                        .extend(surviving.iter().copied());
                }

                // Crossfade only a current, confirmed physical destination. Stored
                // logical thumbnail destinations are not reused after projection.
                if landing_ok && !exposed_ghosts.is_empty() {
                    state.crossfade_epoch_counter =
                        state.crossfade_epoch_counter.saturating_add(1);
                    let epoch = state.crossfade_epoch_counter;
                    let mut entries: Vec<animation_worker::CrossfadeEntry> =
                        Vec::with_capacity(exposed_ghosts.len());
                    let mut sources: std::collections::HashSet<u64> =
                        std::collections::HashSet::with_capacity(exposed_ghosts.len());
                    let host_origin = leopardwm_platform_win32::thumbnail::host().origin();
                    for wid in &exposed_ghosts {
                        if let Some(entry) = state.ghost_handles.remove(wid) {
                            let dest = state
                                .expected_physical_rect(*wid)
                                .map(|rect| {
                                    leopardwm_platform_win32::thumbnail::screen_to_host_client(
                                        rect,
                                        host_origin,
                                    )
                                })
                                .unwrap_or(entry.final_dest_client_rect);
                            entries.push(animation_worker::CrossfadeEntry {
                                window_id: *wid,
                                handle_isize: entry.take_isize(),
                                dest_client_rect: dest,
                                #[cfg(test)]
                                dropped: None,
                            });
                            sources.insert(*wid);
                        }
                    }
                    state.ghost_handles.clear();
                    let entry_count = entries.len();
                    state
                        .crossfade_sources
                        .insert(epoch, (sources, std::time::Instant::now()));
                    state.active_crossfade = Some(crate::state::CrossfadeState { epoch });
                    debug!(
                        "ghost: crossfade epoch {} dispatched for {} source(s)",
                        epoch, entry_count
                    );
                    let physical_invalidation_id = state
                        .physical_invalidation_id
                        .load(std::sync::atomic::Ordering::SeqCst);
                    if let Err(e) = ctx
                        .animation_worker
                        .send_crossfade_with_physical_invalidation(
                            epoch,
                            entries,
                            8,
                            Some((
                                state.physical_invalidation_id.clone(),
                                physical_invalidation_id,
                            )),
                        )
                    {
                        warn!("Failed to send crossfade to worker: {}", e);
                        // No worker: clear state so next transition
                        // isn't stuck waiting for a CrossfadeComplete
                        // that will never arrive.
                        state.active_crossfade = None;
                        state.crossfade_sources.remove(&epoch);
                    }
                } else {
                    // Hard cut: drop handles immediately. Each
                    // GhostEntry::Drop calls unregister_raw.
                    state.ghost_handles.clear();
                }

                state.finish_sticky_animation_landing(landing_suppress_focus_resync);
            });
        }
        debug!("All animations complete");
    }
}

async fn handle_focus_follows_mouse(
    ctx: &mut EventLoopCtx<'_>,
    request: events::FocusFollowsMouseRequest,
) {
    let mut state = ctx.state.lock().await;
    if request.generation != state.focus_follows_mouse_generation {
        return;
    }
    if state.config.behavior.focus_follows_mouse
        && !leopardwm_platform_win32::focus_lock_blocks_focus()
    {
        #[cfg(not(test))]
        let foreground_hwnd = leopardwm_platform_win32::get_foreground_window();
        #[cfg(test)]
        let foreground_hwnd = None;
        // System popups can dismiss on focus loss without an owner link.
        if let Some(fg) = foreground_hwnd {
            if state.find_window_workspace(fg).is_none()
                && leopardwm_platform_win32::is_transient_system_popup(fg)
            {
                return;
            }
        }
        match request.target {
            events::FocusFollowsMouseTarget::Window(window_id, hover_id) => {
                // Last gate before forcing foreground: the debounce may have elapsed
                // after the cursor moved off this window without a cancel reaching us
                // (window closed mid-delay, or an event we never got). Skip unless the
                // cursor is still over it, so we never flash a stale window's taskbar
                // button.
                #[cfg(not(test))]
                if !leopardwm_platform_win32::cursor_is_over_window(window_id) {
                    return;
                }
                // An unmanaged dialog/popup that belongs to this window (e.g. a modal
                // save or confirm dialog) currently has focus. Foregrounding its parent
                // would bury the dialog and re-scroll the layout, so leave focus alone.
                // Skip when the foreground window is managed by LeopardWM so a managed
                // dialog-like window (or a tiled window with WS_MAXIMIZEBOX stripped)
                // never blocks hovering sibling windows of the same app.
                if let Some(fg) = foreground_hwnd {
                    if state.find_window_workspace(fg).is_none()
                        && leopardwm_platform_win32::is_popup_of(fg, window_id)
                    {
                        return;
                    }
                }
                let applied = state.apply_focus_follows_mouse_for_hover(window_id, hover_id);
                if applied && state.is_animating() && !*ctx.animation_active {
                    kick_animation_locked(
                        &mut state,
                        ctx.animation_worker,
                        ctx.animation_active,
                        ctx.last_frame_instant,
                    );
                }
            }
            events::FocusFollowsMouseTarget::EmptyMonitor(monitor_id) => {
                #[cfg(not(test))]
                if !leopardwm_platform_win32::cursor_is_over_monitor_desktop(monitor_id) {
                    return;
                }
                if state.apply_focus_follows_mouse_monitor(monitor_id, foreground_hwnd) {
                    if let Some(ref mgr) = ctx.tray_manager {
                        let wc = state.all_managed_window_ids().len();
                        let mc = state.monitors.len();
                        let aws = (state.active_workspace_idx(state.focused_monitor) + 1) as u8;
                        mgr.update_tooltip(
                            wc,
                            mc,
                            state.paused,
                            Some((
                                ctx.hotkey_state.registered_count,
                                ctx.hotkey_state.requested_count,
                            )),
                            aws,
                        );
                    }
                }
            }
        }
    }
}

async fn begin_display_deferral(
    ctx: &mut EventLoopCtx<'_>,
    set_flag: impl FnOnce(&mut AppState),
    reason: &str,
) {
    let had_timer = ctx.display_change_timer.take().is_some_and(|handle| {
        handle.abort();
        true
    });
    abort_join_handle(ctx.focus_follows_mouse_timer.take());
    abort_join_handle(ctx.idle_layout_reapply_timer.take());
    if let Some((_, handle)) = ctx.display_change_apply_retry_timer.take() {
        handle.abort();
    }
    let mut state = ctx.state.lock().await;
    set_flag(&mut state);
    state.display_change_settle_generation = state.display_change_settle_generation.wrapping_add(1);
    let had_retry = state.display_change_apply_retry.take().is_some();
    let had_wake_pending = std::mem::take(&mut state.display_wake_reconcile_pending);
    state.display_change_pending = true;
    if had_timer || had_retry || had_wake_pending {
        state.display_change_deferred = true;
        state.display_change_needs_full = true;
    }
    info!("{reason} — deferring display reconciliation until displays return");
}

async fn end_display_deferral(
    ctx: &mut EventLoopCtx<'_>,
    clear_flag: impl FnOnce(&mut AppState),
    reason: &str,
) {
    let settle_generation = {
        let mut state = ctx.state.lock().await;
        let was_deferred = state.display_reconcile_deferred();
        clear_flag(&mut state);
        if state.display_reconcile_deferred() {
            None
        } else if was_deferred || state.display_change_deferred {
            state.display_change_deferred = false;
            state.display_wake_reconcile_pending = true;
            state.display_change_pending = true;
            state.display_change_needs_full = true;
            state.display_change_settle_generation =
                state.display_change_settle_generation.wrapping_add(1);
            Some(state.display_change_settle_generation)
        } else {
            None
        }
    };
    if let Some(generation) = settle_generation {
        info!("{reason} — scheduling post-wake monitor reconciliation");
        if let Some(handle) = ctx.display_change_timer.take() {
            handle.abort();
        }
        let dc_tx = ctx.event_tx.clone();
        *ctx.display_change_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
            let _ = dc_tx
                .send(DaemonEvent::DisplayChangeSettled(generation))
                .await;
        }));
    }
}

async fn handle_display_power_event(
    ctx: &mut EventLoopCtx<'_>,
    event: leopardwm_platform_win32::DisplayPowerEvent,
) {
    match event {
        leopardwm_platform_win32::DisplayPowerEvent::Off => {
            begin_display_deferral(ctx, |s| s.display_powered_off = true, "Display powered off")
                .await;
        }
        leopardwm_platform_win32::DisplayPowerEvent::On => {
            end_display_deferral(ctx, |s| s.display_powered_off = false, "Display powered on")
                .await;
        }
    }
}

async fn handle_session_lock_event(
    ctx: &mut EventLoopCtx<'_>,
    event: leopardwm_platform_win32::SessionLockEvent,
) {
    match event {
        leopardwm_platform_win32::SessionLockEvent::Locked => {
            begin_display_deferral(ctx, |s| s.session_locked = true, "Session locked").await;
        }
        leopardwm_platform_win32::SessionLockEvent::Unlocked => {
            end_display_deferral(ctx, |s| s.session_locked = false, "Session unlocked").await;
        }
        leopardwm_platform_win32::SessionLockEvent::RemoteConnect => {
            // An RDP session has its own virtual display even if the physical
            // console monitor stayed off. Clear `display_powered_off` without
            // clearing `session_locked` (which clears only on `Unlocked`).
            end_display_deferral(
                ctx,
                |s| s.display_powered_off = false,
                "Remote session connected",
            )
            .await;
        }
        leopardwm_platform_win32::SessionLockEvent::ConsoleConnect => {
            // Console attach can occur before authentication completes, so keep
            // `session_locked` and `display_powered_off` untouched; reconcile
            // only if neither deferral flag is active and work was deferred.
            end_display_deferral(ctx, |_| {}, "Console session connected").await;
        }
    }
}

async fn handle_suspend_resume(
    ctx: &mut EventLoopCtx<'_>,
    event: leopardwm_platform_win32::SuspendResumeEvent,
) {
    ctx.state.lock().await.handle_suspend_resume(event);
    if matches!(
        event,
        leopardwm_platform_win32::SuspendResumeEvent::ResumeInteractive
    ) {
        // Recover from a missed display-on notification across S3/S4 sleep
        // while keeping `session_locked` intact until `WTS_SESSION_UNLOCK`.
        end_display_deferral(
            ctx,
            |s| s.display_powered_off = false,
            "System resumed interactively",
        )
        .await;
    }
}

async fn handle_display_change_settled(ctx: &mut EventLoopCtx<'_>, generation: u64) {
    {
        let mut state = ctx.state.lock().await;
        if state.display_change_settle_generation != generation {
            return;
        }
        if state.display_reconcile_deferred() {
            state.display_change_deferred = true;
            state.display_change_needs_full = true;
            return;
        }
        state.display_wake_reconcile_pending = false;
        state.display_change_deferred = false;
        state.display_change_apply_retry = None;
    }
    if let Some((_, handle)) = ctx.display_change_apply_retry_timer.take() {
        handle.abort();
    }
    // Clear insets again: MovedOrResized events during the WM_DISPLAYCHANGE
    // transition may have repopulated the cache with stale border metrics.
    leopardwm_platform_win32::clear_inset_cache();
    ctx.animation_worker.clear_cache();
    let needs_full = {
        let state = ctx.state.lock().await;
        state.display_change_needs_full
    };
    // Resize the DWM thumbnail host to the new virtual-screen geometry so
    // subsequent ghost-animation registrations use correct coordinates. Only
    // needed for a real topology/DPI change — a work-area (taskbar) toggle
    // leaves the virtual screen unchanged. Safe no-op when host construction
    // failed earlier (returns Ok with hwnd_raw == 0).
    if needs_full {
        leopardwm_platform_win32::thumbnail::host().resize_to_virtual_screen();
    }
    let mut state = ctx.state.lock().await;
    // Cancel any in-flight ghost animation — its rects were
    // computed under the old geometry.
    state.abort_active_ghost_transition();
    // The overview's geometry is stale too — hide instead of rebuilding.
    state.hide_overview();
    state.display_change_pending = false;
    // Width constraints remain stable through taskbar-only refits, avoiding
    // a horizontal recompute that shifts partially-visible windows. Height
    // constraints are invalidated for every settled work-area change.
    state.invalidate_display_change_constraints(needs_full);
    state.display_change_needs_full = false;
    state.handle_window_event(WindowEvent::DisplayChange);
    flush_drag_hint(&mut state, ctx.snap_hint_overlay);
    state.refresh_reduce_motion();

    if state.is_animating() && !*ctx.animation_active {
        kick_animation_locked(
            &mut state,
            ctx.animation_worker,
            ctx.animation_active,
            ctx.last_frame_instant,
        );
    }
}

fn abort_join_handle(handle: Option<tokio::task::JoinHandle<()>>) {
    if let Some(handle) = handle {
        handle.abort();
    }
}

fn abort_event_timers(ctx: &mut EventLoopCtx<'_>) {
    abort_join_handle(ctx.snap_hint_timer_handle.take());
    abort_join_handle(ctx.focus_follows_mouse_timer.take());
    abort_join_handle(ctx.display_change_timer.take());
    abort_join_handle(ctx.idle_layout_reapply_timer.take());
    if let Some((_, handle)) = ctx.display_change_apply_retry_timer.take() {
        handle.abort();
    }
}

fn arm_idle_layout_reapply_timer(ctx: &mut EventLoopCtx<'_>) {
    if ctx.idle_layout_reapply_timer.is_some() {
        return;
    }
    let tx = ctx.event_tx.clone();
    *ctx.idle_layout_reapply_timer = Some(tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(16)).await;
        let _ = tx.send(DaemonEvent::IdleLayoutReapply).await;
    }));
}

async fn handle_idle_layout_reapply(ctx: &mut EventLoopCtx<'_>) {
    if let Some(handle) = ctx.idle_layout_reapply_timer.take() {
        handle.abort();
    }
    let outcome = {
        let mut state = ctx.state.lock().await;
        if state.display_reconcile_deferred() || state.display_change_pending {
            return;
        }
        state.try_consume_idle_layout_reapply()
    };
    if matches!(outcome, crate::temporary_ignore::IdleLayoutReapply::Waiting) {
        arm_idle_layout_reapply_timer(ctx);
    }
}

fn arm_display_change_apply_retry_timer(ctx: &mut EventLoopCtx<'_>, generation: u64) {
    if ctx
        .display_change_apply_retry_timer
        .as_ref()
        .is_some_and(|(timer_generation, _)| *timer_generation == generation)
    {
        return;
    }
    if let Some((_, handle)) = ctx.display_change_apply_retry_timer.take() {
        handle.abort();
    }
    let tx = ctx.event_tx.clone();
    let handle = tokio::spawn(async move {
        tokio::time::sleep(crate::state::DISPLAY_CHANGE_APPLY_RETRY_DELAY).await;
        let _ = tx
            .send(DaemonEvent::DisplayChangeApplyRetry(generation))
            .await;
    });
    *ctx.display_change_apply_retry_timer = Some((generation, handle));
}

async fn handle_display_change_apply_retry(ctx: &mut EventLoopCtx<'_>, generation: u64) {
    let result = {
        let mut state = ctx.state.lock().await;
        if state.display_reconcile_deferred() {
            state.display_change_deferred = true;
            state.display_change_needs_full = true;
            state.display_change_apply_retry = None;
            if let Some((_, handle)) = ctx.display_change_apply_retry_timer.take() {
                handle.abort();
            }
            return;
        }
        if !state
            .display_change_apply_retry
            .as_ref()
            .is_some_and(|retry| retry.generation == generation)
        {
            return;
        }
        if ctx
            .display_change_apply_retry_timer
            .as_ref()
            .is_some_and(|(timer_generation, _)| *timer_generation == generation)
        {
            if let Some((_, handle)) = ctx.display_change_apply_retry_timer.take() {
                handle.abort();
            }
        }
        state.run_display_change_apply_retry(generation)
    };
    if let Err(error) = result {
        warn!("Display-change layout retry failed: {}", error);
    }
}

async fn finish_daemon_event(ctx: &mut EventLoopCtx<'_>, topmost: floating_topmost::AfterEvent) {
    sync_pending_layout_apply_timeout_ui(ctx.state, ctx.tray_manager, &*ctx.hotkey_state).await;
    let enabled = ctx.state.lock().await.config.gestures.enabled;
    if let Some(status) = ctx.gestures.sync(enabled, ctx.event_tx) {
        ctx.state.lock().await.native_swipes = status;
    }
    let (should_arm_idle_reapply, display_retry_generation) = {
        let mut state = ctx.state.lock().await;
        let placement_deferred = state.display_placement_deferred();
        if !placement_deferred && topmost.reconciles(*ctx.animation_active) {
            state.settle_strip_after_event();
            state.reconcile_floating_topmost(false);
        }
        let timer_needed = !placement_deferred
            && !state.display_change_pending
            && state.idle_layout_reapply_timer_needed();
        let retry_generation = (!placement_deferred)
            .then(|| {
                state
                    .display_change_apply_retry
                    .as_ref()
                    .map(|retry| retry.generation)
            })
            .flatten();
        state.publish_workspace_state_if_subscribed();
        if std::mem::take(&mut state.settings_health_dirty) {
            settings::push_health(&settings::troubleshooting::health(&state));
        }
        (timer_needed, retry_generation)
    };
    if should_arm_idle_reapply {
        arm_idle_layout_reapply_timer(ctx);
    } else if let Some(handle) = ctx.idle_layout_reapply_timer.take() {
        handle.abort();
    }
    if let Some(generation) = display_retry_generation {
        arm_display_change_apply_retry_timer(ctx, generation);
    } else if let Some((_, handle)) = ctx.display_change_apply_retry_timer.take() {
        handle.abort();
    }
}

async fn initialize_state(
    config: Config,
    monitors: Vec<MonitorInfo>,
    log_health: daemon_log::LogHealth,
) -> Arc<Mutex<AppState>> {
    let mut app = AppState::new_with_config(config, monitors);
    app.daemon_log = Some(log_health);
    #[allow(clippy::arc_with_non_send_sync)]
    let state = Arc::new(Mutex::new(app));
    match leopardwm_platform_win32::focus_placeholder::FocusPlaceholder::new() {
        Ok(placeholder) => state.lock().await.focus_placeholder = Some(placeholder),
        Err(error) => warn!("Focus placeholder unavailable: {error}"),
    }
    state
}

async fn handle_update_available(
    state: &Arc<Mutex<AppState>>,
    tray: &Option<tray::TrayManager>,
    tag: String,
) {
    {
        let mut state = state.lock().await;
        state.available_update = Some(tag.clone());
        state.settings_health_dirty = true;
    }
    if let Some(manager) = tray {
        manager.set_available_update(Some(tag));
    }
}

fn start_update_check(
    config: &Config,
    event_tx: &mpsc::Sender<DaemonEvent>,
) -> Arc<std::sync::atomic::AtomicBool> {
    let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if config.behavior.check_for_updates {
        let tx = event_tx.clone();
        update_check::spawn_update_checker(cancel.clone(), move |tag| {
            let _ = tx.blocking_send(DaemonEvent::UpdateAvailable(tag));
        });
    }
    cancel
}

async fn initialize_settings_health(
    state: &Arc<Mutex<AppState>>,
    warnings: &[config::ConfigWarning],
    hotkeys: &HotkeyState,
    hotkeys_enabled: bool,
    sender: &Arc<std::sync::mpsc::Sender<settings::SettingsEvent>>,
) {
    let mut state = state.lock().await;
    state.config_warnings = warnings.to_vec();
    state.watchdog_restarts = std::env::var("LEOPARDWM_WATCHDOG_RESTARTS")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    // Processes the daemon starts (Explorer, browsers) must not inherit the restart count.
    std::env::remove_var("LEOPARDWM_WATCHDOG_RESTARTS");
    state.settings_failed_binds = hotkeys.failed_binds.clone();
    state.keyboard_hook_unavailable = hotkeys_enabled && hotkeys.hook.is_none();
    if let Some(log) = &state.daemon_log {
        log.set_settings_events(Arc::downgrade(sender));
    }
}

async fn start_glazewm_compat(
    state: &Arc<Mutex<AppState>>,
    events: mpsc::Sender<DaemonEvent>,
) -> glazewm_compat::Server {
    let config = state.lock().await.config.glazewm_compat.clone();
    let mut server = glazewm_compat::Server::default();
    server.configure(&config, events).await;
    server
}

fn spawn_tab_icon_poll(event_tx: &mpsc::Sender<DaemonEvent>) {
    let tx = event_tx.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(2000));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            if tx.send(DaemonEvent::TabStripIconPoll).await.is_err() {
                break;
            }
        }
    });
}

fn notify_rejected_config() {
    for key in config::unknown_config_keys() {
        warn!("Unknown config key: {}", log_text::text(&key));
    }
    if let Some(rejection) = config::config_rejection() {
        let location = rejection
            .location
            .map(|(line, column)| format!(" at line {line}, column {column}"))
            .unwrap_or_default();
        let mut backup = rejection.path.as_os_str().to_owned();
        backup.push(".corrupt");
        if rejection.recovered_fields.is_empty() {
            warn!(
                "Configuration rejected: {}",
                log_text::text(&rejection.reason)
            );
            notify::show_toast(
                "Configuration rejected",
                &format!("LeopardWM is using defaults. Configuration was rejected{location}. Before saving, LeopardWM will try to keep a copy at {} (or .corrupt.1 if occupied); saving is blocked if it cannot.", std::path::PathBuf::from(backup).display()),
            );
        } else {
            for field in &rejection.recovered_fields {
                warn!(
                    "Config: {} reset to default: {}",
                    log_text::path(&field.path),
                    log_text::text(&field.reason)
                );
            }
            let fields = &rejection.recovered_fields;
            let mut names = fields
                .iter()
                .take(3)
                .map(|field| field.path.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            if fields.len() > 3 {
                names.push_str(&format!(" and {} more", fields.len() - 3));
            }
            notify::show_toast(
                "Configuration recovered",
                &format!("Settings reset to defaults: {names}{location}. Before saving, LeopardWM will try to keep the original at {} (or .corrupt.1 if occupied); saving is blocked if it cannot.", std::path::PathBuf::from(backup).display()),
            );
        }
    }
}

fn acquire_window_ownership(timeout: std::time::Duration) -> Result<()> {
    // The mutex guard is thread-bound, so keep its owner parked until process exit.
    let (owner_tx, owner_rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        match leopardwm_platform_win32::window_owner_lock::acquire(timeout) {
            Ok(guard) => {
                if owner_tx.send(Ok(())).is_ok() {
                    loop {
                        std::thread::park();
                    }
                }
                drop(guard);
            }
            Err(err) => {
                let _ = owner_tx.send(Err(err));
            }
        }
    });
    match owner_rx.recv()? {
        Ok(()) => {}
        Err(leopardwm_platform_win32::window_owner_lock::AcquireError::TimedOut) => {
            anyhow::bail!("window recovery is still running");
        }
        Err(err) => return Err(err.into()),
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();

    // Reject a duplicate before bootstrap opens the opt-in capture artifact.
    let ipc_pipe_names = pipe_name_candidates();
    if check_already_running().await {
        eprintln!("Error: Another leopardwm-daemon instance is already running.");
        eprintln!("Use 'leopardwm-cli status' to check the running instance.");
        eprintln!(
            "[leopardwm] Another instance is already running (active pipe candidates: {})",
            ipc_pipe_names.join(", ")
        );
        std::process::exit(1);
    }

    acquire_window_ownership(std::time::Duration::from_secs(5))?;

    // `logging` keeps the recording guard alive until main returns.
    let (config, config_warnings, _gesture_capture, logging) = bootstrap_config()?;

    install_panic_hook();

    info!("LeopardWM daemon starting...");
    info!("Version: {}", env!("CARGO_PKG_VERSION"));
    leopardwm_platform_win32::warm_virtual_desktop_queries();

    // Register the toast AppUserModelID so notify::show_toast can surface
    // user-facing notices (e.g. "can't tile this elevated window"). Non-fatal.
    if let Err(e) = notify::init() {
        warn!("Toast notification setup failed (notifications disabled): {e:#}");
    }
    notify_rejected_config();

    info!(
        "Configuration loaded: gap={}, outer_gaps=[{},{},{},{}], width_presets={:?}, log_level={}",
        config.layout.gap,
        config.layout.outer_gap_left,
        config.layout.outer_gap_right,
        config.layout.outer_gap_top,
        config.layout.outer_gap_bottom,
        config.layout.width_presets,
        config.behavior.log_level
    );

    let monitors = detect_monitors();

    let state = initialize_state(config.clone(), monitors, logging.health).await;

    info!("Enumerating windows...");
    {
        let mut state = state.lock().await;
        init_workspace_state(&mut state);
    }

    // Create the event channel/animation worker before the system-event window.
    let (event_tx, mut event_rx, animation_worker) = setup_daemon_runtime(&state).await;

    let mut thread_handles: Vec<std::thread::JoinHandle<()>> = Vec::new();

    spawn_tab_forwarders(&state, &event_tx, &mut thread_handles).await;
    spawn_overview_forwarder(&state, &event_tx, &mut thread_handles).await;

    spawn_debounced_save(&state, &event_tx).await;

    let _hook_handle = setup_window_hooks(&config, &event_tx, &mut thread_handles);

    let (mut hotkey_state, _mouse_press_hook) =
        setup_input_hooks(&config, event_tx.clone(), args.skip_hotkeys());

    let keep_awake = keep_awake::KeepAwake::new(leopardwm_platform_win32::set_keep_awake);
    keep_awake.set(config.behavior.keep_awake);
    let mut mouse_hook_handle = setup_mouse_hook(&config, &event_tx, &mut thread_handles);

    let mut gestures = setup_gestures(&config, &event_tx, &state).await;

    // Create the overlay even with resize hints disabled: drag previews share it.
    let snap_hint_overlay: Option<OverlayWindow> = match OverlayWindow::new() {
        Ok(overlay) => {
            overlay.set_opacity(config.snap_hints.opacity);
            info!(
                "Overlay initialized (snap hints {}, opacity {})",
                if config.snap_hints.enabled {
                    "enabled"
                } else {
                    "disabled"
                },
                config.snap_hints.opacity
            );
            Some(overlay)
        }
        Err(e) => {
            warn!(
                "Failed to create overlay: {}. Snap hints and drag ghost disabled.",
                e
            );
            None
        }
    };

    let (tray_manager, quit_fallback) =
        setup_tray(&state, &config, &event_tx, &mut thread_handles).await;

    let update_check_cancel = start_update_check(&config, &event_tx);

    // Tab-strip icon poll: Windows has no MSAA event for icon-only
    // changes (e.g., Discord/Slack swapping in a notification-badge
    // icon without touching the window title), so a low-frequency tick
    // is the pragmatic way to keep background tab icons fresh. 2s is
    // slow enough that the periodic GDI work is negligible and fast
    // enough that badge updates feel responsive.
    spawn_tab_icon_poll(&event_tx);

    spawn_periodic_ticker(&event_tx);

    let (settings_sync_tx, settings_sync_rx) = std::sync::mpsc::channel();
    let settings_sync_tx = Arc::new(settings_sync_tx);
    initialize_settings_health(
        &state,
        &config_warnings,
        &hotkey_state,
        !args.skip_hotkeys(),
        &settings_sync_tx,
    )
    .await;
    match spawn_forwarding_thread(
        "settings-fwd",
        settings_sync_rx,
        event_tx.clone(),
        DaemonEvent::Settings,
    ) {
        Ok(handle) => thread_handles.push(handle),
        Err(e) => warn!("{}", e),
    }
    let mut _settings_handle: Option<settings::SettingsWindowHandle> = None;

    // Spawn IPC server. Subscribe is handled via a dedicated
    // DaemonEvent variant routed through this channel, so the per-client
    // task itself doesn't need direct AppState access.
    let ipc_tx = event_tx.clone();
    tokio::spawn(async move {
        run_ipc_server(ipc_tx).await;
    });

    let mut glazewm_compat = start_glazewm_compat(&state, event_tx.clone()).await;

    info!(
        "IPC server listening on {}",
        log_text::path(preferred_pipe_name())
    );

    {
        let s = state.lock().await;
        install_console_control_signal_handlers(
            event_tx.clone(),
            s.apply_worker_cancelled.clone(),
            s.apply_epoch.clone(),
        );
    }

    print_banner(&state, &config_warnings, &hotkey_state, &args).await;

    // Taskbar-button controller (ITaskbarList). Held for the whole session;
    // dropping it on shutdown restores every hidden window's taskbar button.
    let _taskbar_handle = leopardwm_platform_win32::taskbar::init_taskbar();

    apply_initial_layout(&state, &tray_manager, &hotkey_state).await;

    info!("Ready. Use leopardwm-cli to send commands.");

    let mut animation_active = false;
    let mut last_frame_instant: Option<std::time::Instant> = None;

    let mut snap_hint_timer_handle: Option<tokio::task::JoinHandle<()>> = None;

    let mut focus_follows_mouse_timer: Option<tokio::task::JoinHandle<()>> = None;

    // Display change debounce timer — contrast theme switches fire multiple
    // WM_DISPLAYCHANGE messages with intermediate work areas. We delay
    // processing until the changes settle to avoid sizing windows to a
    // transient work area.
    let mut display_change_timer: Option<tokio::task::JoinHandle<()>> = None;
    let mut idle_layout_reapply_timer: Option<tokio::task::JoinHandle<()>> = None;
    let mut display_change_apply_retry_timer: Option<(u64, tokio::task::JoinHandle<()>)> = None;

    let mut ctx = EventLoopCtx {
        quit_fallback: &quit_fallback,
        state: &state,
        event_tx: &event_tx,
        hotkey_state: &mut hotkey_state,
        tray_manager: &tray_manager,
        snap_hint_overlay: &snap_hint_overlay,
        settings_sync_tx: &settings_sync_tx,
        settings_handle: &mut _settings_handle,
        animation_worker: &animation_worker,
        animation_active: &mut animation_active,
        last_frame_instant: &mut last_frame_instant,
        snap_hint_timer_handle: &mut snap_hint_timer_handle,
        focus_follows_mouse_timer: &mut focus_follows_mouse_timer,
        display_change_timer: &mut display_change_timer,
        idle_layout_reapply_timer: &mut idle_layout_reapply_timer,
        display_change_apply_retry_timer: &mut display_change_apply_retry_timer,
        mouse_hook_handle: &mut mouse_hook_handle,
        keep_awake: &keep_awake,
        gestures: &mut gestures,
        glazewm_compat: &mut glazewm_compat,
    };

    loop {
        let Some(event) = event_rx.recv().await else {
            state.lock().await.skip_orderly_quit_recovery = true;
            break;
        };
        let topmost = floating_topmost::AfterEvent::before(&event, *ctx.animation_active);

        match event {
            DaemonEvent::IpcSubscribe { events, responder } => {
                handle_ipc_subscribe(&state, events, responder).await;
            }
            DaemonEvent::IpcCommand { cmd, responder } => {
                if handle_ipc_command(&mut ctx, cmd, responder).await {
                    break;
                }
            }
            DaemonEvent::WindowEvent(win_event) => process_window_event(&mut ctx, win_event).await,
            DaemonEvent::Hotkey(hotkey_event, foreground, generation) => {
                if handle_hotkey_event(&mut ctx, hotkey_event, foreground, generation).await {
                    break;
                }
            }
            DaemonEvent::RecordedHotkey { modifiers, vk } => {
                handle_recorded_hotkey(ctx.hotkey_state, modifiers, vk);
            }
            DaemonEvent::Gesture(gesture_event, foreground) => {
                if handle_gesture_event(&mut ctx, gesture_event, foreground).await {
                    break;
                }
            }
            DaemonEvent::Tray(tray_event) => handle_tray_event(&mut ctx, tray_event).await,
            DaemonEvent::UpdateAvailable(tag) => {
                handle_update_available(&state, &tray_manager, tag).await
            }
            DaemonEvent::TabStripIconPoll => handle_tab_strip_icon_poll(&state).await,
            DaemonEvent::PeriodicCheck => handle_periodic_check(&mut ctx).await,
            DaemonEvent::PersistStateNow => handle_persist_state_now(&state).await,
            DaemonEvent::Overview(overview_event) => {
                handle_overview_event(&mut ctx, overview_event).await
            }
            DaemonEvent::TabAction {
                monitor,
                workspace_idx,
                row_idx,
                column_idx,
                tab_idx,
                action,
            } => {
                handle_tab_action(
                    &state,
                    monitor,
                    workspace_idx,
                    row_idx,
                    column_idx,
                    tab_idx,
                    action,
                )
                .await
            }
            DaemonEvent::TabRenameSubmitted {
                monitor,
                workspace_idx,
                row_idx,
                column_idx,
                tab_idx,
                target_hwnd,
                new_title,
            } => {
                handle_tab_rename_submitted(
                    &state,
                    monitor,
                    workspace_idx,
                    row_idx,
                    column_idx,
                    tab_idx,
                    target_hwnd,
                    new_title,
                )
                .await
            }
            DaemonEvent::Settings(settings_event) => {
                handle_settings_event(&mut ctx, settings_event).await
            }
            DaemonEvent::AnimationFrameApplied(frame_result) => {
                handle_animation_frame_applied(&mut ctx, frame_result).await
            }
            DaemonEvent::AnimationPaceReady { generation } => {
                handle_animation_pace_ready(&mut ctx, generation).await
            }
            DaemonEvent::CrossfadeTargetDropped { epoch, window_id } => state
                .lock()
                .await
                .acknowledge_crossfade_target_drop(epoch, window_id),
            DaemonEvent::CrossfadeComplete { epoch } => {
                state.lock().await.acknowledge_crossfade_complete(epoch)
            }
            DaemonEvent::HideSnapHint => {
                if let Some(ref overlay) = snap_hint_overlay {
                    overlay.hide();
                    debug!("Snap hint hidden");
                }
            }
            DaemonEvent::FocusFollowsMouse(request) => {
                handle_focus_follows_mouse(&mut ctx, request).await
            }
            DaemonEvent::SystemLifecycle(event) => match event {
                leopardwm_platform_win32::SystemLifecycleEvent::SuspendResume(event) => {
                    handle_suspend_resume(&mut ctx, event).await
                }
                leopardwm_platform_win32::SystemLifecycleEvent::DisplayPower(event) => {
                    handle_display_power_event(&mut ctx, event).await
                }
                leopardwm_platform_win32::SystemLifecycleEvent::SessionLock(event) => {
                    handle_session_lock_event(&mut ctx, event).await
                }
            },
            DaemonEvent::PowerStateChanged {
                on_battery_or_saver,
            } => {
                let mut state = state.lock().await;
                state.on_battery_or_saver = on_battery_or_saver;
                state.refresh_reduce_motion();
            }
            DaemonEvent::DisplayChangeSettled(generation) => {
                handle_display_change_settled(&mut ctx, generation).await;
            }
            DaemonEvent::IdleLayoutReapply => handle_idle_layout_reapply(&mut ctx).await,
            DaemonEvent::DisplayChangeApplyRetry(generation) => {
                handle_display_change_apply_retry(&mut ctx, generation).await
            }
            DaemonEvent::Shutdown => {
                info!("Shutdown signal received");
                run_shutdown_cleanup(&state, ShutdownMode::Graceful, &quit_fallback).await;
                break;
            }
        }

        finish_daemon_event(&mut ctx, topmost).await;
    }

    ctx.keep_awake.set(false);
    ctx.glazewm_compat.stop().await;
    update_check_cancel.store(true, std::sync::atomic::Ordering::SeqCst);
    abort_event_timers(&mut ctx);
    ctx.gestures.stop();
    stop_animation_worker_and_run_recovery(animation_worker, &state, event_rx).await;
    quit_fallback.complete();

    state.lock().await.close_forwarding_channels();
    leopardwm_platform_win32::clear_system_event_senders();
    drop(_hook_handle);
    drop(mouse_hook_handle);
    drop(tray_manager);
    drop(_settings_handle);
    drop(settings_sync_tx);

    info!("Waiting for forwarding threads to exit...");
    let shutdown_deadline = std::time::Instant::now() + Duration::from_secs(5);
    for handle in thread_handles {
        let remaining = shutdown_deadline.saturating_duration_since(std::time::Instant::now());
        let per_thread = remaining.min(Duration::from_secs(3));
        let mut handle = Some(handle);
        if !join_with_timeout(&mut handle, per_thread) {
            warn!("A forwarding thread did not exit within timeout, continuing shutdown");
        }
    }

    info!("LeopardWM daemon shutting down.");
    Ok(())
}
