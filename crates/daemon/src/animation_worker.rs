//! DwmFlush aligns worker frames with compositor vsync; the worker blocks on
//! its command channel while idle.

use leopardwm_core_layout::{Rect, WindowPlacement};
use leopardwm_platform_win32::{PlacementCache, PlatformConfig};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::debug;

pub struct FrameRequest {
    /// Placements driven via per-frame `SetWindowPos` on the live HWND.
    /// Excludes any windows being driven via DWM thumbnail (those are in
    /// `ghost_updates`).
    pub placements: Vec<WindowPlacement>,
    /// Thumbnail destination-rect updates for windows being ghost-animated
    /// this frame. The worker calls `DwmUpdateThumbnailProperties` for
    /// each before `DwmFlush`, so live and ghost windows arrive on the
    /// same vsync.
    pub ghost_updates: Vec<GhostFrame>,
    /// Entrant windows whose transition start rect and current frame rect have
    /// zero pixels intersecting their owner (or any) monitor. Retained in
    /// `placements` for cloak/cache membership while skipping inert native moves.
    pub inert_entrant_ids: HashSet<u64>,
    pub platform_config: PlatformConfig,
    pub physical_request_id: u64,
    pub physical_invalidation_id: u64,
    pub physical_dispatch_request_id: Arc<AtomicU64>,
    pub physical_invalidation: Arc<AtomicU64>,
}

/// Per-frame thumbnail update payload. `handle_isize` is a raw
/// `HTHUMBNAIL` value (sender owns the registration; worker only updates).
pub struct GhostFrame {
    pub handle_isize: isize,
    /// Destination rect in client coordinates of the thumbnail host.
    pub dest_client_rect: Rect,
    pub opacity: u8,
    pub visible: bool,
}

pub struct FrameResult {
    pub apply_result: Result<(), String>,
    /// How long the frame took (apply + vsync + bounded move-drain wait).
    #[allow(dead_code)]
    pub frame_time: Duration,
    /// Width violations detected (windows enforcing a minimum width).
    pub width_violations: Vec<leopardwm_platform_win32::WidthViolation>,
    /// Height violations detected (windows enforcing a minimum height).
    pub height_violations: Vec<leopardwm_platform_win32::HeightViolation>,
    /// Visible tiled windows omitted because they maximized after dispatch.
    pub maximized_skipped_window_ids: Vec<u64>,
    pub physical_request_id: u64,
    pub physical_invalidation_id: u64,
    pub landings: Vec<leopardwm_platform_win32::PlacementLanding>,
}

impl FrameResult {
    pub(crate) fn from_platform(
        result: leopardwm_platform_win32::ApplyPlacementsResult,
        frame_time: Duration,
    ) -> Self {
        Self {
            apply_result: Ok(()),
            frame_time,
            width_violations: result.width_violations,
            height_violations: result.height_violations,
            maximized_skipped_window_ids: result.maximized_skipped_window_ids,
            physical_request_id: 0,
            physical_invalidation_id: 0,
            landings: result.landings,
        }
    }
}

enum WorkerCommand {
    /// Apply a frame of animation.
    Frame(FrameRequest),
    /// Wait one compositor vsync (`DwmFlush`) without applying any placements so
    /// a fresh scroll animation can advance by real measured elapsed time.
    PaceFirstFrame { generation: u64 },
    /// Worker owns the thumbnails until the fade completes or is preempted.
    /// Drop unregisters them before `CrossfadeComplete` releases the daemon barrier.
    Crossfade {
        epoch: u64,
        entries: Vec<CrossfadeEntry>,
        frames: u32,
        physical_invalidation: Option<(Arc<AtomicU64>, u64)>,
    },
    /// Tell the worker to break out of an in-flight fade for this epoch.
    /// Mismatching-epoch aborts are discarded. Cooperative: worker only
    /// checks between fade iterations via `try_recv`.
    AbortCrossfade {
        epoch: u64,
        #[cfg(test)]
        acknowledged: Option<std_mpsc::Sender<()>>,
    },
    /// Remove one target from a shared in-flight crossfade without stopping
    /// the remaining targets in the epoch.
    DropCrossfadeTarget { epoch: u64, window_id: u64 },
    /// Seed the placement cache from confirmed synchronous landings so the
    /// first animation frame skips stationary windows whose live outer rect
    /// still matches, and reverse animations cannot hit stale midpoints.
    SyncLanded {
        landings: Vec<leopardwm_platform_win32::PlacementLanding>,
        skipped_window_ids: Vec<u64>,
        submitted_outer_rects: std::collections::HashMap<u64, Rect>,
        physical_invalidation: Arc<AtomicU64>,
        physical_invalidation_id: u64,
    },
    /// Invalidate the placement cache (e.g., after a theme/display change
    /// so stale inset-expanded positions don't survive as cache hits).
    ClearCache,
    /// Acknowledge after all commands queued before this one have completed.
    Barrier(std_mpsc::Sender<()>),
    #[cfg(test)]
    TestBlock(std_mpsc::Receiver<()>),
    /// Shut down the worker thread.
    Shutdown,
}

/// Worker-owned thumbnail handle during a crossfade. Drop unregisters,
/// so panic-unwind and normal end-of-fade both unregister cleanly.
pub struct CrossfadeEntry {
    pub window_id: u64,
    pub handle_isize: isize,
    pub dest_client_rect: Rect,
    #[cfg(test)]
    pub dropped: Option<std_mpsc::Sender<u64>>,
}

impl Drop for CrossfadeEntry {
    fn drop(&mut self) {
        if self.handle_isize != 0 {
            leopardwm_platform_win32::thumbnail::unregister_raw(self.handle_isize);
            self.handle_isize = 0;
        }
        #[cfg(test)]
        if let Some(dropped) = self.dropped.take() {
            let _ = dropped.send(self.window_id);
        }
    }
}

pub struct AnimationWorkerHandle {
    command_tx: std_mpsc::Sender<WorkerCommand>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Cloneable remote control for an `AnimationWorkerHandle`. Distributed
/// across the daemon so any code path can send `AbortCrossfade` without
/// holding the owning handle.
///
/// Only exposes commands safe for arbitrary callers; full lifecycle (e.g.
/// `Shutdown`) stays gated to the owner.
#[derive(Clone)]
pub struct AnimationWorkerControl {
    command_tx: std_mpsc::Sender<WorkerCommand>,
    #[cfg(test)]
    abort_acknowledged: Option<std_mpsc::Sender<()>>,
}

impl AnimationWorkerControl {
    /// Signal the worker to abort an in-flight crossfade for `epoch`.
    /// Cooperative — the worker only checks between fade iterations.
    pub fn send_abort_crossfade(&self, epoch: u64) {
        let _ = self.command_tx.send(WorkerCommand::AbortCrossfade {
            epoch,
            #[cfg(test)]
            acknowledged: self.abort_acknowledged.clone(),
        });
    }

    /// Drop one target from a shared in-flight crossfade.
    pub fn send_drop_crossfade_target(&self, epoch: u64, window_id: u64) {
        let _ = self
            .command_tx
            .send(WorkerCommand::DropCrossfadeTarget { epoch, window_id });
    }

    /// Seed the worker's placement cache from a confirmed synchronous landing.
    pub fn send_sync_landed(
        &self,
        landings: Vec<leopardwm_platform_win32::PlacementLanding>,
        skipped_window_ids: Vec<u64>,
        submitted_outer_rects: std::collections::HashMap<u64, Rect>,
        physical_invalidation: Arc<AtomicU64>,
        physical_invalidation_id: u64,
    ) {
        let _ = self.command_tx.send(WorkerCommand::SyncLanded {
            landings,
            skipped_window_ids,
            submitted_outer_rects,
            physical_invalidation,
            physical_invalidation_id,
        });
    }

    #[cfg(test)]
    pub fn with_abort_acknowledged(mut self, acknowledged: std_mpsc::Sender<()>) -> Self {
        self.abort_acknowledged = Some(acknowledged);
        self
    }

    /// Wait until commands already queued on the worker have completed.
    ///
    /// Returns `true` when the barrier was acknowledged or the worker had
    /// already exited, and `false` when the bounded wait expired.
    ///
    /// Each call creates a fresh ack receiver and drops it on timeout. A
    /// timeout is not idle proof: the worker may still be busy, and the
    /// dropped receipt cannot be observed later. Production idle checks use
    /// a 1ms probe; the 16ms idle-reapply timer retries with a new barrier.
    /// Because each timeout discards its receipt, repeated scheduling delays
    /// longer than the probe can keep recovery waiting. There is no scheduler
    /// deadline or progress guarantee.
    pub fn wait_for_barrier(&self, timeout: Duration) -> bool {
        let (ack_tx, ack_rx) = std_mpsc::channel();
        if self
            .command_tx
            .send(WorkerCommand::Barrier(ack_tx))
            .is_err()
        {
            return true;
        }
        ack_rx.recv_timeout(timeout).is_ok()
    }
}

impl AnimationWorkerHandle {
    /// Spawn the animation worker thread.
    ///
    /// The worker blocks on channel recv when idle, consuming no CPU.
    /// `event_tx` is used to send `FrameResult` back to the main event loop.
    /// `apply_worker_cancelled` gates Frame application so a frame already in
    /// the channel cannot re-park windows after console-signal restore.
    pub fn spawn(
        event_tx: tokio::sync::mpsc::Sender<super::DaemonEvent>,
        apply_worker_cancelled: Arc<AtomicBool>,
    ) -> Result<Self, std::io::Error> {
        let (command_tx, command_rx) = std_mpsc::channel::<WorkerCommand>();

        let thread = std::thread::Builder::new()
            .name("leopardwm-animation-worker".to_string())
            .spawn(move || {
                worker_loop(command_rx, event_tx, apply_worker_cancelled);
            })?;

        Ok(Self {
            command_tx,
            thread: Some(thread),
        })
    }

    /// Send a frame request to the worker.
    ///
    /// Returns `Ok(())` if the request was queued, `Err` if the worker has exited.
    pub fn send_frame(&self, request: FrameRequest) -> Result<(), String> {
        self.command_tx
            .send(WorkerCommand::Frame(request))
            .map_err(|_| "Animation worker thread has exited".to_string())
    }

    /// Wait one compositor vsync on the worker before dispatching the first
    /// moving frame of a fresh scroll animation.
    pub fn send_pace_first_frame(&self, generation: u64) -> Result<(), String> {
        self.command_tx
            .send(WorkerCommand::PaceFirstFrame { generation })
            .map_err(|_| "Animation worker thread has exited".to_string())
    }

    #[cfg(test)]
    pub(crate) fn block_for_test(&self) -> std_mpsc::Sender<()> {
        let (release_tx, release_rx) = std_mpsc::channel();
        self.command_tx
            .send(WorkerCommand::TestBlock(release_rx))
            .unwrap();
        release_tx
    }

    /// Return a cloneable remote-control handle usable from AppState
    /// helpers that don't have direct access to this owner.
    pub fn control(&self) -> AnimationWorkerControl {
        AnimationWorkerControl {
            command_tx: self.command_tx.clone(),
            #[cfg(test)]
            abort_acknowledged: None,
        }
    }

    /// Invalidate the worker's placement cache. Call after theme/display changes
    /// so that stale inset-expanded positions don't survive as cache hits.
    pub fn clear_cache(&self) {
        let _ = self.command_tx.send(WorkerCommand::ClearCache);
    }

    /// Send a crossfade command to the worker. The worker takes ownership
    /// of `entries` for the duration of the fade and unregisters each
    /// thumbnail on completion (via `CrossfadeEntry::Drop`).
    #[cfg(test)]
    pub fn send_crossfade(
        &self,
        epoch: u64,
        entries: Vec<CrossfadeEntry>,
        frames: u32,
    ) -> Result<(), String> {
        self.send_crossfade_with_physical_invalidation(epoch, entries, frames, None)
    }

    pub fn send_crossfade_with_physical_invalidation(
        &self,
        epoch: u64,
        entries: Vec<CrossfadeEntry>,
        frames: u32,
        physical_invalidation: Option<(Arc<AtomicU64>, u64)>,
    ) -> Result<(), String> {
        self.command_tx
            .send(WorkerCommand::Crossfade {
                epoch,
                entries,
                frames,
                physical_invalidation,
            })
            .map_err(|_| "Animation worker thread has exited".to_string())
    }

    /// Send Shutdown and release the thread for a caller-owned join.
    /// After this returns, `Drop` will not join (thread already taken).
    pub fn into_shutdown_join_handle(mut self) -> Option<std::thread::JoinHandle<()>> {
        let _ = self.command_tx.send(WorkerCommand::Shutdown);
        self.thread.take()
    }
}

impl Drop for AnimationWorkerHandle {
    fn drop(&mut self) {
        let _ = self.command_tx.send(WorkerCommand::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn worker_loop(
    command_rx: std_mpsc::Receiver<WorkerCommand>,
    event_tx: tokio::sync::mpsc::Sender<super::DaemonEvent>,
    apply_worker_cancelled: Arc<AtomicBool>,
) {
    debug!("Animation worker thread started");
    let mut placement_cache = PlacementCache::new();
    // Single-slot buffer for commands preempting an in-flight crossfade.
    // Always consumed before next channel `recv()`.
    let mut pending: Option<WorkerCommand> = None;

    loop {
        let command = match pending.take() {
            Some(cmd) => cmd,
            None => match command_rx.recv() {
                Ok(cmd) => cmd,
                Err(_) => {
                    debug!("Animation worker: command channel closed, exiting");
                    break;
                }
            },
        };

        match command {
            WorkerCommand::Shutdown => {
                debug!("Animation worker: shutdown requested");
                break;
            }
            WorkerCommand::SyncLanded {
                landings,
                skipped_window_ids,
                submitted_outer_rects,
                physical_invalidation,
                physical_invalidation_id,
            } => {
                if physical_invalidation.load(Ordering::SeqCst) == physical_invalidation_id {
                    placement_cache.sync_landed(
                        &landings,
                        &skipped_window_ids,
                        &submitted_outer_rects,
                    );
                }
                continue;
            }
            WorkerCommand::ClearCache => {
                placement_cache.clear();
                placement_cache.clear_insets();
                debug!("Animation worker: placement cache cleared");
                continue;
            }
            WorkerCommand::Barrier(ack_tx) => {
                let _ = ack_tx.send(());
                continue;
            }
            #[cfg(test)]
            WorkerCommand::TestBlock(release_rx) => {
                let _ = release_rx.recv();
                continue;
            }
            WorkerCommand::Crossfade {
                epoch,
                entries,
                frames,
                physical_invalidation,
            } => {
                run_crossfade(
                    &command_rx,
                    &event_tx,
                    &mut placement_cache,
                    epoch,
                    entries,
                    frames,
                    physical_invalidation,
                    &mut pending,
                );
                continue;
            }
            WorkerCommand::AbortCrossfade {
                epoch: _,
                #[cfg(test)]
                acknowledged,
            } => {
                #[cfg(test)]
                if let Some(acknowledged) = acknowledged {
                    let _ = acknowledged.send(());
                }
                // No fade in flight at the outer-loop level. Discard.
                continue;
            }
            WorkerCommand::DropCrossfadeTarget { .. } => {
                // No fade in flight at the outer-loop level. Discard.
                continue;
            }
            WorkerCommand::PaceFirstFrame { generation } => {
                if !apply_worker_cancelled.load(Ordering::SeqCst) {
                    dwm_flush_or_fallback();
                }
                if event_tx
                    .blocking_send(super::DaemonEvent::AnimationPaceReady { generation })
                    .is_err()
                {
                    debug!("Animation worker: event channel closed, exiting");
                    break;
                }
            }
            WorkerCommand::Frame(request) => {
                let frame_start = Instant::now();
                placement_cache.prepare_frame();

                // A queued frame must not place windows or update ghost thumbnails
                // after either physical invalidation or a newer physical dispatch.
                // `apply_worker_cancelled` remains shutdown/revert-only.
                let frame_cancelled = || {
                    apply_worker_cancelled.load(Ordering::SeqCst)
                        || request.physical_dispatch_request_id.load(Ordering::SeqCst)
                            != request.physical_request_id
                        || request.physical_invalidation.load(Ordering::SeqCst)
                            != request.physical_invalidation_id
                };
                if frame_cancelled() {
                    let result = FrameResult {
                        apply_result: Ok(()),
                        frame_time: frame_start.elapsed(),
                        width_violations: Vec::new(),
                        height_violations: Vec::new(),
                        maximized_skipped_window_ids: Vec::new(),
                        physical_request_id: request.physical_request_id,
                        physical_invalidation_id: request.physical_invalidation_id,
                        landings: Vec::new(),
                    };
                    if event_tx
                        .blocking_send(super::DaemonEvent::AnimationFrameApplied(result))
                        .is_err()
                    {
                        debug!("Animation worker: event channel closed, exiting");
                        break;
                    }
                    continue;
                }

                // Animation frames use SWP_ASYNCWINDOWPOS, so the sticky-compositor
                // nudge in `apply_placements` is a no-op; keep it disabled here.
                let apply_result = leopardwm_platform_win32::apply_animation_placements(
                    &request.placements,
                    &request.platform_config,
                    &mut placement_cache,
                    &request.inert_entrant_ids,
                );

                // Apply per-frame thumbnail updates for ghost-animated windows.
                // Failures are logged but don't fail the frame — a ghost that
                // misses a single frame is better than a stalled animation.
                for g in &request.ghost_updates {
                    if let Err(e) = leopardwm_platform_win32::thumbnail::update(
                        g.handle_isize,
                        g.dest_client_rect,
                        g.opacity,
                        g.visible,
                    ) {
                        debug!("thumbnail::update failed: {}", e);
                    }
                }

                dwm_flush_or_fallback();

                // Hold the acknowledgement, not the next frame's application:
                // the main loop advances decorations when it dispatches that frame.
                leopardwm_platform_win32::wait_for_animation_positions(
                    &request.placements,
                    frame_cancelled,
                );

                let frame_time = frame_start.elapsed();

                let mut result = match apply_result {
                    Ok(result) => FrameResult::from_platform(result, frame_time),
                    Err(e) => FrameResult {
                        apply_result: Err(e.to_string()),
                        frame_time,
                        width_violations: Vec::new(),
                        height_violations: Vec::new(),
                        maximized_skipped_window_ids: Vec::new(),
                        physical_request_id: 0,
                        physical_invalidation_id: 0,
                        landings: Vec::new(),
                    },
                };
                result.physical_request_id = request.physical_request_id;
                result.physical_invalidation_id = request.physical_invalidation_id;

                if event_tx
                    .blocking_send(super::DaemonEvent::AnimationFrameApplied(result))
                    .is_err()
                {
                    debug!("Animation worker: event channel closed, exiting");
                    break;
                }
            }
        }
    }

    debug!("Animation worker thread exiting");
}

fn drop_crossfade_target(entries: &mut Vec<CrossfadeEntry>, window_id: u64) -> bool {
    let count_before = entries.len();
    entries.retain(|entry| entry.window_id != window_id);
    entries.len() != count_before
}

/// Check preemption between fade iterations, not during DwmFlush. Matching
/// target drops leave the other entries running; stale epoch commands are ignored.
/// Other commands preempt the fade and run next in the outer loop.
///
/// Unregister entries before `CrossfadeComplete` releases the daemon
/// same-source re-registration barrier. Unwinding also unregisters via Drop.
#[allow(clippy::too_many_arguments)]
fn run_crossfade(
    command_rx: &std_mpsc::Receiver<WorkerCommand>,
    event_tx: &tokio::sync::mpsc::Sender<super::DaemonEvent>,
    placement_cache: &mut PlacementCache,
    epoch: u64,
    entries: Vec<CrossfadeEntry>,
    frames: u32,
    physical_invalidation: Option<(Arc<AtomicU64>, u64)>,
    pending: &mut Option<WorkerCommand>,
) {
    use std::sync::mpsc::TryRecvError;

    let mut entries = entries;
    let mut aborted = false;
    for i in 0..frames {
        if physical_invalidation
            .as_ref()
            .is_some_and(|(token, expected)| token.load(Ordering::SeqCst) != *expected)
        {
            aborted = true;
            break;
        }
        match command_rx.try_recv() {
            Ok(WorkerCommand::DropCrossfadeTarget {
                epoch: e,
                window_id,
            }) if e == epoch => {
                if drop_crossfade_target(&mut entries, window_id) {
                    let _ = event_tx.blocking_send(super::DaemonEvent::CrossfadeTargetDropped {
                        epoch,
                        window_id,
                    });
                }
            }
            Ok(WorkerCommand::DropCrossfadeTarget { .. }) => {}
            Ok(WorkerCommand::SyncLanded {
                landings,
                skipped_window_ids,
                submitted_outer_rects,
                physical_invalidation: sync_invalidation,
                physical_invalidation_id,
            }) => {
                if sync_invalidation.load(Ordering::SeqCst) == physical_invalidation_id {
                    placement_cache.sync_landed(
                        &landings,
                        &skipped_window_ids,
                        &submitted_outer_rects,
                    );
                }
            }
            Ok(WorkerCommand::AbortCrossfade {
                epoch: e,
                #[cfg(test)]
                acknowledged,
            }) if e == epoch => {
                #[cfg(test)]
                if let Some(acknowledged) = acknowledged {
                    let _ = acknowledged.send(());
                }
                aborted = true;
                break;
            }
            Ok(WorkerCommand::AbortCrossfade {
                epoch: _,
                #[cfg(test)]
                acknowledged,
            }) => {
                #[cfg(test)]
                if let Some(acknowledged) = acknowledged {
                    let _ = acknowledged.send(());
                }
                // Mismatched epoch — discard (stale).
            }
            Ok(other) => {
                // Preserve channel order: run this after entries drop and
                // CrossfadeComplete releases the re-registration barrier.
                *pending = Some(other);
                break;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                aborted = true;
                break;
            }
        }

        let t = (i + 1) as f64 / frames as f64;
        let opacity = ((1.0 - t.powi(3)) * 255.0).round().clamp(0.0, 255.0) as u8;
        for entry in &entries {
            if let Err(e) = leopardwm_platform_win32::thumbnail::update(
                entry.handle_isize,
                entry.dest_client_rect,
                opacity,
                opacity > 0,
            ) {
                debug!("crossfade thumbnail::update failed: {}", e);
            }
        }
        dwm_flush_or_fallback();
    }

    // Drop entries here — each CrossfadeEntry::Drop calls unregister_raw,
    // regardless of normal completion or early abort.
    drop(entries);

    if aborted {
        debug!("Animation worker: crossfade epoch {} aborted", epoch);
    }
    let _ = event_tx.blocking_send(super::DaemonEvent::CrossfadeComplete { epoch });
}

/// Call DwmFlush to wait for the next compositor vsync.
/// Falls back to a 1ms sleep if DWM is unavailable (e.g. Remote Desktop, basic theme).
fn dwm_flush_or_fallback() {
    use windows::Win32::Graphics::Dwm::DwmFlush;

    let result = unsafe { DwmFlush() };
    if result.is_err() {
        // DWM not available — sleep briefly so we don't spin
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_one_crossfade_target_keeps_its_peer_epoch_running() {
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(4);
        let worker = AnimationWorkerHandle::spawn(event_tx, Arc::new(AtomicBool::new(false)))
            .expect("spawn animation worker");
        let (abort_tx, abort_rx) = std_mpsc::channel();
        let (drop_tx, drop_rx) = std_mpsc::channel();
        let control = worker.control().with_abort_acknowledged(abort_tx);
        worker
            .send_crossfade(
                7,
                vec![
                    CrossfadeEntry {
                        window_id: 100,
                        handle_isize: 0,
                        dest_client_rect: Rect::new(0, 0, 1, 1),
                        dropped: Some(drop_tx.clone()),
                    },
                    CrossfadeEntry {
                        window_id: 200,
                        handle_isize: 0,
                        dest_client_rect: Rect::new(1, 0, 1, 1),
                        dropped: Some(drop_tx),
                    },
                ],
                100_000,
            )
            .expect("queue crossfade");
        control.send_drop_crossfade_target(7, 100);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let timeout = Duration::from_secs(5);
        assert!(matches!(
            runtime.block_on(async { tokio::time::timeout(timeout, event_rx.recv()).await }),
            Ok(Some(super::super::DaemonEvent::CrossfadeTargetDropped {
                epoch: 7,
                window_id: 100
            }))
        ));
        assert_eq!(
            drop_rx.recv_timeout(timeout).unwrap(),
            100,
            "target barrier must not release before its owned entry drops"
        );
        assert!(matches!(
            drop_rx.recv_timeout(Duration::from_millis(50)),
            Err(std_mpsc::RecvTimeoutError::Timeout)
        ));

        control.send_abort_crossfade(7);
        assert!(abort_rx.recv_timeout(timeout).is_ok());
        assert!(matches!(
            runtime.block_on(async { tokio::time::timeout(timeout, event_rx.recv()).await }),
            Ok(Some(super::super::DaemonEvent::CrossfadeComplete {
                epoch: 7
            }))
        ));
        assert_eq!(
            drop_rx.recv_timeout(timeout).unwrap(),
            200,
            "peer must remain owned until the epoch ends"
        );
    }

    struct PumpingWindow {
        window_id: u64,
        settle: Option<std_mpsc::Sender<std_mpsc::Sender<()>>>,
        join: Option<std::thread::JoinHandle<()>>,
    }

    impl PumpingWindow {
        fn new() -> Self {
            use windows::core::w;
            use windows::Win32::Foundation::RECT;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, DestroyWindow, DispatchMessageW, GetQueueStatus, GetWindowRect,
                PeekMessageW, MSG, PM_REMOVE, QS_ALLINPUT, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
                WS_POPUP,
            };

            let (ready_tx, ready_rx) = std_mpsc::channel();
            let (settle_tx, settle_rx) = std_mpsc::channel::<std_mpsc::Sender<()>>();
            let join = std::thread::spawn(move || unsafe {
                let hwnd = CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    w!("STATIC"),
                    w!(""),
                    WS_POPUP,
                    100,
                    100,
                    300,
                    200,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                let mut message = MSG::default();
                let pump = |message: &mut MSG| {
                    while PeekMessageW(message, None, 0, 0, PM_REMOVE).as_bool() {
                        DispatchMessageW(message);
                    }
                };
                pump(&mut message);
                ready_tx.send(hwnd.0 as usize as u64).unwrap();
                loop {
                    pump(&mut message);
                    match settle_rx.recv_timeout(Duration::from_millis(1)) {
                        Ok(ack) => {
                            // Queued async moves land in the owner's own pump, so wait
                            // until the queue is empty and the rect stops changing.
                            let mut last = RECT::default();
                            let mut stable_since = Instant::now();
                            let deadline = Instant::now() + Duration::from_secs(5);
                            while stable_since.elapsed() < Duration::from_millis(50)
                                && Instant::now() < deadline
                            {
                                pump(&mut message);
                                let mut current = RECT::default();
                                GetWindowRect(hwnd, &mut current).unwrap();
                                if current != last || GetQueueStatus(QS_ALLINPUT) >> 16 != 0 {
                                    last = current;
                                    stable_since = Instant::now();
                                }
                                std::thread::sleep(Duration::from_millis(1));
                            }
                            let _ = ack.send(());
                        }
                        Err(std_mpsc::RecvTimeoutError::Timeout) => {}
                        Err(std_mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                DestroyWindow(hwnd).unwrap();
            });
            Self {
                window_id: ready_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
                settle: Some(settle_tx),
                join: Some(join),
            }
        }

        fn settled_position(&self) -> (i32, i32) {
            let (ack_tx, ack_rx) = std_mpsc::channel();
            self.settle.as_ref().unwrap().send(ack_tx).unwrap();
            ack_rx.recv_timeout(Duration::from_secs(6)).unwrap();
            let rect = leopardwm_platform_win32::get_window_chrome_rect(self.window_id).unwrap();
            (rect.x, rect.y)
        }
    }

    impl Drop for PumpingWindow {
        fn drop(&mut self) {
            leopardwm_platform_win32::clear_suspected_oversize(self.window_id);
            self.settle.take();
            if let Some(join) = self.join.take() {
                join.join().unwrap();
            }
        }
    }

    #[test]
    fn stale_physical_frame_skips_native_dispatch() {
        let window = PumpingWindow::new();
        let home = window.settled_position();
        let target = Rect::new(home.0 + 400, home.1, 300, 200);
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(1);
        let worker = AnimationWorkerHandle::spawn(event_tx, Arc::new(AtomicBool::new(false)))
            .expect("spawn animation worker");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut run_frame = |dispatch_request: u64, invalidation: u64| {
            worker
                .send_frame(FrameRequest {
                    placements: vec![WindowPlacement {
                        window_id: window.window_id,
                        rect: target,
                        visibility: leopardwm_core_layout::Visibility::Visible,
                        column_index: 0,
                        row_index: 0,
                    }],
                    ghost_updates: Vec::new(),
                    inert_entrant_ids: HashSet::new(),
                    platform_config: PlatformConfig::default(),
                    physical_request_id: 1,
                    physical_invalidation_id: 4,
                    physical_dispatch_request_id: Arc::new(AtomicU64::new(dispatch_request)),
                    physical_invalidation: Arc::new(AtomicU64::new(invalidation)),
                })
                .expect("queue frame");
            let event = runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(2), event_rx.recv()).await
            });
            let Ok(Some(super::super::DaemonEvent::AnimationFrameApplied(result))) = event else {
                panic!("the worker must report every queued frame");
            };
            assert!(result.apply_result.is_ok());
            assert_eq!(result.physical_request_id, 1);
            assert_eq!(result.physical_invalidation_id, 4);
            result
        };

        for (name, dispatch_request, invalidation) in [
            ("superseded dispatch request", 2, 4),
            ("stale invalidation", 1, 5),
        ] {
            let result = run_frame(dispatch_request, invalidation);
            assert!(result.width_violations.is_empty(), "{name}");
            assert!(result.height_violations.is_empty(), "{name}");
            assert!(result.maximized_skipped_window_ids.is_empty(), "{name}");
            assert!(result.landings.is_empty(), "{name}");
            assert_eq!(
                window.settled_position(),
                home,
                "{name} must not reach the native window"
            );
        }

        run_frame(1, 4);
        assert_eq!(
            window.settled_position(),
            (target.x, target.y),
            "a current frame must move the same window"
        );
    }

    #[test]
    fn barrier_waits_for_prior_worker_command() {
        let (command_tx, command_rx) = std_mpsc::channel();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(1);
        let worker_thread = std::thread::spawn(move || {
            worker_loop(command_rx, event_tx, Arc::new(AtomicBool::new(false)));
        });
        let control = AnimationWorkerControl {
            command_tx: command_tx.clone(),
            abort_acknowledged: None,
        };
        let (release_tx, release_rx) = std_mpsc::channel();
        command_tx
            .send(WorkerCommand::TestBlock(release_rx))
            .unwrap();
        let (wait_done_tx, wait_done_rx) = std_mpsc::channel();

        let wait_thread = std::thread::spawn(move || {
            let acknowledged = control.wait_for_barrier(Duration::from_secs(2));
            wait_done_tx.send(acknowledged).unwrap();
        });

        assert!(matches!(
            wait_done_rx.recv_timeout(Duration::from_millis(100)),
            Err(std_mpsc::RecvTimeoutError::Timeout)
        ));
        release_tx.send(()).unwrap();
        assert!(wait_done_rx.recv_timeout(Duration::from_secs(2)).unwrap());

        wait_thread.join().unwrap();
        command_tx.send(WorkerCommand::Shutdown).unwrap();
        worker_thread.join().unwrap();
    }

    #[test]
    fn delayed_barrier_ack_progresses_on_later_probe() {
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(1);
        let worker = AnimationWorkerHandle::spawn(event_tx, Arc::new(AtomicBool::new(false)))
            .expect("spawn animation worker");
        let unblock = worker.block_for_test();
        let control = worker.control();

        assert!(
            !control.wait_for_barrier(Duration::from_millis(1)),
            "a production 1ms probe must time out while prior work is blocked"
        );

        unblock.send(()).unwrap();
        // Production recovery also uses 1ms probes. A later 1ms probe is not
        // guaranteed to observe idle: each timeout drops its receipt, so
        // scheduling delays longer than 1ms can keep recovery waiting. Retry
        // with fresh 1ms probes the same way the idle-reapply timer does.
        // The attempt cap is a test hang bound, not a scheduler deadline.
        let mut observed_idle = false;
        for _ in 0..2_000 {
            if control.wait_for_barrier(Duration::from_millis(1)) {
                observed_idle = true;
                break;
            }
        }
        assert!(
            observed_idle,
            "fresh 1ms probes can observe idle after prior work finishes; this is retry evidence, not a progress guarantee"
        );
    }

    #[test]
    fn sync_landed_skips_unchanged_frame_and_recovers_after_app_move() {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER};

        if crate::tests::run_in_placement_test_process(
            "animation_worker::tests::sync_landed_skips_unchanged_frame_and_recovers_after_app_move",
        ) {
            return;
        }
        let window = PumpingWindow::new();
        let home = window.settled_position();
        let target = Rect::new(home.0 + 320, home.1, 300, 200);
        let placement = WindowPlacement {
            window_id: window.window_id,
            rect: target,
            visibility: leopardwm_core_layout::Visibility::Visible,
            column_index: 0,
            row_index: 0,
        };
        let config = PlatformConfig::default();
        let landed = leopardwm_platform_win32::apply_placements(
            std::slice::from_ref(&placement),
            &config,
            None,
            false,
        )
        .expect("synchronous landing");
        assert_eq!(window.settled_position(), (target.x, target.y));

        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(4);
        let worker = AnimationWorkerHandle::spawn(event_tx, Arc::new(AtomicBool::new(false)))
            .expect("spawn animation worker");
        let control = worker.control();
        let invalidation = Arc::new(AtomicU64::new(7));
        control.send_sync_landed(
            landed.landings,
            landed.maximized_skipped_window_ids,
            landed.submitted_outer_rects,
            Arc::clone(&invalidation),
            7,
        );
        // Hang guards: the worker only has to finish, however long a busy machine takes.
        assert!(control.wait_for_barrier(Duration::from_secs(10)));

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let dispatch = Arc::new(AtomicU64::new(1));
        let mut run_frame = |req_id: u64| {
            dispatch.store(req_id, Ordering::SeqCst);
            worker
                .send_frame(FrameRequest {
                    placements: vec![placement.clone()],
                    ghost_updates: Vec::new(),
                    inert_entrant_ids: HashSet::new(),
                    platform_config: config.clone(),
                    physical_request_id: req_id,
                    physical_invalidation_id: 7,
                    physical_dispatch_request_id: Arc::clone(&dispatch),
                    physical_invalidation: Arc::clone(&invalidation),
                })
                .expect("queue frame");
            let event = runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(10), event_rx.recv()).await
            });
            let Ok(Some(super::super::DaemonEvent::AnimationFrameApplied(result))) = event else {
                panic!("worker must report frame");
            };
            assert!(result.apply_result.is_ok());
        };

        let before_hit = leopardwm_platform_win32::window_ops::snapshot();
        run_frame(1);
        let after_hit = leopardwm_platform_win32::window_ops::snapshot();
        assert_eq!(
            after_hit.self_ops.move_resize - before_hit.self_ops.move_resize,
            0,
            "SyncLanded must skip Frame 0 SetWindowPos when live outer rect matches"
        );

        unsafe {
            SetWindowPos(
                HWND(window.window_id as *mut _),
                None,
                target.x + 80,
                target.y,
                target.width,
                target.height,
                SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .unwrap();
        }
        assert_eq!(window.settled_position(), (target.x + 80, target.y));

        let before_restore = leopardwm_platform_win32::window_ops::snapshot();
        run_frame(2);
        let after_restore = leopardwm_platform_win32::window_ops::snapshot();
        assert_eq!(
            after_restore.self_ops.move_resize - before_restore.self_ops.move_resize,
            1,
            "app self-move after landing must miss live validation and restore target"
        );
        assert_eq!(window.settled_position(), (target.x, target.y));
    }
}
