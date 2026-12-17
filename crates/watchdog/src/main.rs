#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! Supervises the daemon, restores hidden windows after abnormal exits, and bounds crash restarts.

use anyhow::{Context, Result};
use leopardwm_ipc::log_text;
use std::fs::File;
use std::io;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tracing::{error, info, warn};
use windows::core::BOOL;
use windows::Win32::System::Console::{
    SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT, CTRL_LOGOFF_EVENT,
    CTRL_SHUTDOWN_EVENT,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows::Win32::System::Threading::GetCurrentProcess;

/// AppUserModelID for the watchdog's recovery toasts (distinct from the
/// daemon's so the two register independently).
const TOAST_AUMID: &str = "jcardama.LeopardWM.Watchdog";
const TOAST_APP_NAME: &str = "LeopardWM";

const DAEMON_BIN_NAME: &str = "leopardwm.exe";
const DAEMON_ERROR_LOG_NAME: &str = "leopardwm-daemon.err.log";
const WATCHDOG_ERROR_LOG_NAME: &str = "leopardwm-watchdog.err.log";
const RECOVER_WINDOWS_FLAG: &str = "--leopardwm-recover-windows";

struct WatchdogLogPaths {
    dir: PathBuf,
    daemon_error: PathBuf,
    watchdog_error: PathBuf,
}

impl WatchdogLogPaths {
    fn new() -> Self {
        let dir = leopardwm_ipc::log_dir();
        Self {
            daemon_error: dir.join(DAEMON_ERROR_LOG_NAME),
            watchdog_error: dir.join(WATCHDOG_ERROR_LOG_NAME),
            dir,
        }
    }
}

/// Set by the console control handler so the supervise loop exits instead of
/// restarting the daemon after a console-close / Ctrl+C kill mid-cleanup.
static CONSOLE_CTRL_RECEIVED: AtomicBool = AtomicBool::new(false);

/// Bound crash restarts so deterministic startup failures cannot loop indefinitely.
const CRASH_WINDOW: Duration = Duration::from_secs(60);
const MAX_CRASHES_PER_WINDOW: usize = 3;

fn init_tracing(log_dir: &Path) -> Result<()> {
    use tracing_subscriber::prelude::*;

    let file_appender = std::sync::Mutex::new(
        leopardwm_ipc::bounded_log::BoundedLogFile::open(
            log_dir,
            "leopardwm-watchdog.log",
            leopardwm_ipc::bounded_log::LOG_FILE_MAX_BYTES,
        )
        .context("Failed to open watchdog log")?,
    );
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout))
        .with(log_text::file_layer(
            file_appender,
            tracing_subscriber::filter::LevelFilter::TRACE,
        ))
        .try_init()
        .map_err(|err| anyhow::anyhow!("Failed to set tracing subscriber: {err}"))
}

fn error_file(path: &Path, truncate: bool) -> io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing log directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing log file name"))?;
    let directory = leopardwm_ipc::anchored_fs::AnchoredDir::for_path(parent)?;
    if truncate {
        let file = directory.open_write_shared(name)?;
        file.set_len(0)?;
        Ok(file)
    } else {
        directory.open_append(name)
    }
}

fn append_error(path: &Path, record: &str) -> io::Result<()> {
    let mut file = error_file(path, false)?;
    file.write_all(record.as_bytes())
}

fn install_panic_hook(error_log_path: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        let record =
            log_text::panic_record(info.location(), log_text::panic_payload(info.payload()));
        if let Err(error) = append_error(&error_log_path, &record) {
            eprintln!(
                "[leopardwm-watchdog] Cannot write error log: {}",
                log_text::text(error)
            );
        }
        eprint!("{record}");
    }));
}

fn report_fatal_error(path: &Path, err: &anyhow::Error) {
    let record = log_text::error_record(format_args!(
        "Watchdog fatal error: {}",
        log_text::text(format_args!("{err:#}"))
    ));
    if let Err(error) = append_error(path, &record) {
        eprintln!(
            "[leopardwm-watchdog] Cannot write error log: {}",
            log_text::text(error)
        );
    }
    eprint!("{record}");
}

fn main() -> ExitCode {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new(RECOVER_WINDOWS_FLAG)) {
        let result = leopardwm_platform_win32::restore_parked_windows_before_exit(
            Instant::now() + Duration::from_millis(1000),
        );
        std::process::exit(match result {
            leopardwm_platform_win32::ParkedRestore::Complete => 0,
            leopardwm_platform_win32::ParkedRestore::Incomplete => 2,
        });
    }
    let log_paths = WatchdogLogPaths::new();
    if let Err(err) = leopardwm_ipc::anchored_fs::AnchoredDir::for_path(&log_paths.dir)
        .context("Failed to create log directory")
    {
        report_fatal_error(&log_paths.watchdog_error, &err);
        return ExitCode::FAILURE;
    }

    install_panic_hook(log_paths.watchdog_error.clone());

    match run(&log_paths) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            error!(error = %log_text::text(format_args!("{err:#}")), "Watchdog fatal error");
            report_fatal_error(&log_paths.watchdog_error, &err);
            ExitCode::FAILURE
        }
    }
}

fn run(log_paths: &WatchdogLogPaths) -> Result<()> {
    error_file(&log_paths.daemon_error, true).context("Failed to reset daemon error log")?;
    init_tracing(&log_paths.dir)?;

    info!("leopardwm-watchdog starting");

    // Release builds use the Windows GUI subsystem and allocate no console.
    // Keep this fallback for console-attached debug or manual launches so the
    // watchdog survives long enough for the daemon's restore-first cleanup.
    if let Err(err) = install_console_ctrl_handler() {
        warn!(%err, "Console control fallback not installed — console close may kill daemon before cleanup");
    }

    // Kill daemon children with the watchdog to avoid leaving an unsupervised daemon.
    if let Err(err) = install_kill_on_close_job() {
        warn!(%err, "Job Object kill-on-close not installed — daemon may orphan if watchdog dies");
    }

    // Toast setup must not prevent daemon supervision.
    if let Err(err) = leopardwm_platform_win32::toast::init(TOAST_AUMID, TOAST_APP_NAME) {
        warn!(%err, "Toast notifications disabled (AUMID setup failed)");
    }

    let daemon_path = find_daemon_binary()?;
    info!(path = %log_text::path(daemon_path.display()), "Resolved daemon binary");

    let daemon_args: Vec<String> = std::env::args().skip(1).collect();

    let mut crashes: Vec<Instant> = Vec::new();
    let mut restart_attempt = None;

    loop {
        let status = spawn_daemon(
            &daemon_path,
            &daemon_args,
            &log_paths.daemon_error,
            restart_attempt,
        )?;

        match exit_action(
            status.success(),
            CONSOLE_CTRL_RECEIVED.load(Ordering::SeqCst),
        ) {
            ExitAction::StopConsole => {
                info!(
                    ?status,
                    "Daemon exited after console control — watchdog stopping without restart"
                );
                return Ok(());
            }
            ExitAction::StopClean => {
                info!(?status, "Daemon exited cleanly — watchdog stopping");
                return Ok(());
            }
            ExitAction::Recover => {}
        }

        warn!(?status, "Daemon exited abnormally — running recovery");
        let report = recover_from_crash();
        let decision = record_crash_and_decide(
            &mut crashes,
            Instant::now(),
            CRASH_WINDOW,
            MAX_CRASHES_PER_WINDOW,
        );
        let (title, body) = recovery_notice(&decision, report);
        match decision {
            CrashDecision::Restart { attempt } => {
                leopardwm_platform_win32::toast::show_toast(title, &body);
                info!(attempt, "Restarting daemon after crash");
                restart_attempt = Some(attempt);
            }
            CrashDecision::GiveUp { count } => {
                leopardwm_platform_win32::toast::show_toast_blocking(title, &body);
                return Err(anyhow::anyhow!(
                    "{} daemon crashes within {}s — watchdog refusing to restart further",
                    count,
                    CRASH_WINDOW.as_secs()
                ));
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ExitAction {
    StopConsole,
    StopClean,
    Recover,
}

fn exit_action(success: bool, console_ctrl: bool) -> ExitAction {
    if console_ctrl {
        ExitAction::StopConsole
    } else if success {
        ExitAction::StopClean
    } else {
        ExitAction::Recover
    }
}

#[derive(Debug, PartialEq, Eq)]
enum CrashDecision {
    Restart { attempt: usize },
    GiveUp { count: usize },
}

/// A crash exactly one window old is excluded from the restart budget.
fn record_crash_and_decide(
    crashes: &mut Vec<Instant>,
    now: Instant,
    window: Duration,
    max_per_window: usize,
) -> CrashDecision {
    crashes.retain(|t| now.duration_since(*t) < window);
    crashes.push(now);
    if crashes.len() >= max_per_window {
        CrashDecision::GiveUp {
            count: crashes.len(),
        }
    } else {
        CrashDecision::Restart {
            attempt: crashes.len(),
        }
    }
}

fn find_daemon_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("current_exe failed")?;
    let dir = exe
        .parent()
        .context("watchdog binary has no parent directory")?;
    let candidate = dir.join(DAEMON_BIN_NAME);
    if !candidate.exists() {
        anyhow::bail!(
            "daemon binary not found alongside watchdog at {}",
            candidate.display()
        );
    }
    Ok(candidate)
}

fn daemon_command(path: &Path, args: &[String], restart_attempt: Option<usize>) -> Command {
    let mut command = Command::new(path);
    command.args(args);
    match restart_attempt {
        Some(attempt) => {
            command.env("LEOPARDWM_WATCHDOG_RESTARTS", attempt.to_string());
        }
        None => {
            command.env_remove("LEOPARDWM_WATCHDOG_RESTARTS");
        }
    }
    command
}

fn spawn_daemon(
    path: &Path,
    args: &[String],
    error_log_path: &Path,
    restart_attempt: Option<usize>,
) -> Result<ExitStatus> {
    let stderr = error_file(error_log_path, false).context("failed to open daemon error log")?;
    let mut child = daemon_command(path, args, restart_attempt)
        // The daemon writes its own tracing log. Keep stdout nulled and retain
        // bootstrap stderr and early panics across every supervised restart.
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr))
        .spawn()
        .with_context(|| format!("failed to spawn {}", path.display()))?;
    child.wait().context("failed to wait on daemon child")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryReport {
    Complete,
    Incomplete,
}

fn recovery_notice(decision: &CrashDecision, report: RecoveryReport) -> (&'static str, String) {
    let (title, body) = match decision {
        CrashDecision::Restart { .. } => (
            "LeopardWM is restarting",
            "The daemon stopped unexpectedly. LeopardWM is starting it again.",
        ),
        CrashDecision::GiveUp { .. } => (
            "LeopardWM disabled",
            "Repeated crashes detected. Run `lwm collect-logs` for details.",
        ),
    };
    let mut body = body.to_owned();
    if report == RecoveryReport::Incomplete {
        body.push_str(" A window whose app is not responding may stay hidden.");
    }
    (title, body)
}

fn wait_for_child(
    child: &mut std::process::Child,
    deadline: Instant,
) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(
            Duration::from_millis(10).min(deadline.saturating_duration_since(Instant::now())),
        );
    }
}

fn recover_from_crash() -> RecoveryReport {
    info!("Running emergency topmost demotion and parked-window recovery");
    leopardwm_platform_win32::floating_topmost::demote_marked_async();
    let mut child = match std::env::current_exe().and_then(|exe| {
        Command::new(exe)
            .arg(RECOVER_WINDOWS_FLAG)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
    }) {
        Ok(child) => child,
        Err(err) => {
            error!(error = %log_text::text(err), "Failed to spawn window recovery child");
            return RecoveryReport::Incomplete;
        }
    };
    match wait_for_child(&mut child, Instant::now() + Duration::from_secs(2)) {
        Ok(Some(status)) => {
            if status.success() {
                info!(?status, "Window recovery child completed");
                return RecoveryReport::Complete;
            }
            warn!(
                ?status,
                "Window recovery child reported incomplete recovery"
            );
            return RecoveryReport::Incomplete;
        }
        Ok(None) => warn!("Window recovery child timed out; terminating it"),
        Err(err) => {
            error!(error = %log_text::text(err), "Failed to wait for window recovery child; terminating it")
        }
    }
    if let Err(err) = child.kill() {
        warn!(error = %log_text::text(err), "Could not terminate window recovery child");
    }
    match wait_for_child(&mut child, Instant::now() + Duration::from_secs(1)) {
        Ok(Some(status)) => warn!(?status, "Window recovery child exited after termination"),
        Ok(None) => {
            error!("Could not confirm window recovery child exited; proceeding with restart")
        }
        Err(err) => {
            error!(error = %log_text::text(err), "Could not confirm window recovery child exited; proceeding with restart")
        }
    }
    RecoveryReport::Incomplete
}

fn install_kill_on_close_job() -> Result<()> {
    unsafe {
        let job = CreateJobObjectW(None, None).context("CreateJobObjectW failed")?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .context("SetInformationJobObject failed")?;
        AssignProcessToJobObject(job, GetCurrentProcess())
            .context("AssignProcessToJobObject failed")?;
        // HANDLE has no Drop, so the job stays open until process exit,
        // when kill-on-close should fire.
        let _ = job;
    }
    Ok(())
}

fn install_console_ctrl_handler() -> Result<()> {
    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl_handler), true)
            .context("SetConsoleCtrlHandler failed")?;
    }
    Ok(())
}

/// Park on console close/logoff/shutdown to preserve the OS cleanup grace period.
/// Swallow Ctrl+C/Ctrl+Break so the default handler cannot terminate supervision early.
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> BOOL {
    match ctrl_type {
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => {
            CONSOLE_CTRL_RECEIVED.store(true, Ordering::SeqCst);
            loop {
                std::thread::park();
            }
        }
        CTRL_C_EVENT | CTRL_BREAK_EVENT => {
            CONSOLE_CTRL_RECEIVED.store(true, Ordering::SeqCst);
            BOOL(1)
        }
        _ => BOOL(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(secs: u64) -> Instant {
        thread_local! {
            static BASE: Instant = Instant::now();
        }
        BASE.with(|b| *b + Duration::from_secs(secs))
    }

    #[test]
    fn error_log_refuses_hard_link_on_reset_and_append() {
        leopardwm_ipc::anchored_fs::force_refuse_for_tests();
        let root =
            std::env::temp_dir().join(format!("lwm-watchdog-hardlink-{}", std::process::id()));
        let dir = root.join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = root.join("outside");
        std::fs::write(&outside, b"preserve").unwrap();
        let path = dir.join(DAEMON_ERROR_LOG_NAME);
        std::fs::hard_link(&outside, &path).unwrap();
        let reset = error_file(&path, true);
        let reset_refused = reset.is_err();
        drop(reset);
        let after_reset = std::fs::read(&outside).unwrap();
        let append_refused = append_error(&path, "record").is_err();
        let after_append = std::fs::read(&outside).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert!(
            reset_refused && append_refused && after_reset == b"preserve" && after_append == b"preserve",
            "reset refused={reset_refused}, append refused={append_refused}, after reset={after_reset:?}, after append={after_append:?}"
        );
    }

    #[test]
    fn daemon_error_reset_succeeds_while_another_writer_is_open() {
        let dir =
            std::env::temp_dir().join(format!("leopardwm-watchdog-reset-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join(DAEMON_ERROR_LOG_NAME);
        let mut held = File::create(&path).unwrap();
        held.write_all(b"old stderr").unwrap();
        let result = error_file(&path, true);
        let length = std::fs::metadata(&path).unwrap().len();
        let error = result.err();
        drop(held);
        std::fs::remove_dir_all(dir).unwrap();
        assert!(error.is_none(), "reset failed: {error:?}");
        assert_eq!(length, 0);
    }

    #[test]
    fn daemon_command_sets_restart_signal_only_for_restarts() {
        let key = std::ffi::OsStr::new("LEOPARDWM_WATCHDOG_RESTARTS");
        for (attempt, expected) in [(None, None), (Some(2), Some("2"))] {
            let command = daemon_command(Path::new("leopardwm.exe"), &[], attempt);
            let value = command
                .get_envs()
                .find(|(name, _)| *name == key)
                .expect("restart signal must override inherited environment")
                .1;
            assert_eq!(value, expected.map(std::ffi::OsStr::new));
        }
    }

    #[test]
    fn notices_do_not_promise_restart_or_hidden_window_recovery() {
        for decision in [
            CrashDecision::Restart { attempt: 1 },
            CrashDecision::GiveUp { count: 3 },
        ] {
            for report in [RecoveryReport::Complete, RecoveryReport::Incomplete] {
                let (title, body) = recovery_notice(&decision, report);
                assert!(!body.contains("was restarted"));
                assert!(!body.contains("windows are visible"));
                assert_eq!(
                    body.contains("may stay hidden"),
                    report == RecoveryReport::Incomplete
                );
                match decision {
                    CrashDecision::Restart { .. } => {
                        assert!(title.contains("restarting"));
                        assert!(body.contains("starting it again"));
                    }
                    CrashDecision::GiveUp { .. } => {
                        assert!(title.contains("disabled"));
                        assert!(body.contains("collect-logs"));
                    }
                }
            }
        }
    }

    #[test]
    fn normal_and_console_shutdown_do_not_recover() {
        for (success, console_ctrl, expected) in [
            (true, false, ExitAction::StopClean),
            (true, true, ExitAction::StopConsole),
            (false, true, ExitAction::StopConsole),
            (false, false, ExitAction::Recover),
        ] {
            assert_eq!(exit_action(success, console_ctrl), expected);
        }
    }

    #[test]
    fn first_crash_returns_restart() {
        let mut crashes = Vec::new();
        let decision = record_crash_and_decide(&mut crashes, t(0), Duration::from_secs(60), 3);
        assert_eq!(decision, CrashDecision::Restart { attempt: 1 });
    }

    #[test]
    fn third_crash_in_window_gives_up() {
        let mut crashes = Vec::new();
        record_crash_and_decide(&mut crashes, t(0), Duration::from_secs(60), 3);
        record_crash_and_decide(&mut crashes, t(10), Duration::from_secs(60), 3);
        let decision = record_crash_and_decide(&mut crashes, t(20), Duration::from_secs(60), 3);
        assert_eq!(decision, CrashDecision::GiveUp { count: 3 });
    }

    #[test]
    fn crashes_outside_window_dont_count() {
        let mut crashes = Vec::new();
        record_crash_and_decide(&mut crashes, t(0), Duration::from_secs(60), 3);
        record_crash_and_decide(&mut crashes, t(30), Duration::from_secs(60), 3);
        // At t=85: t=0 is 85s old (evicted, > 60s window); t=30 is 55s old (kept).
        let decision = record_crash_and_decide(&mut crashes, t(85), Duration::from_secs(60), 3);
        assert_eq!(decision, CrashDecision::Restart { attempt: 2 });
    }

    #[test]
    fn well_separated_crashes_always_restart() {
        let mut crashes = Vec::new();
        for i in 0..10 {
            let decision =
                record_crash_and_decide(&mut crashes, t(i * 120), Duration::from_secs(60), 3);
            assert_eq!(decision, CrashDecision::Restart { attempt: 1 });
        }
    }
}
