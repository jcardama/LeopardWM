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
const WATCHDOG_LOG_NAME: &str = "leopardwm-watchdog.log";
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

fn write_stderr_best_effort(record: &str) {
    let _ = io::stderr().write_all(record.as_bytes());
}

fn open_watchdog_log(
    log_dir: &Path,
) -> Option<std::sync::Mutex<leopardwm_ipc::bounded_log::BoundedLogFile>> {
    let path = log_dir.join(WATCHDOG_LOG_NAME);
    match leopardwm_ipc::bounded_log::BoundedLogFile::open(
        log_dir,
        WATCHDOG_LOG_NAME,
        leopardwm_ipc::bounded_log::LOG_FILE_MAX_BYTES,
    ) {
        Ok(file) => Some(std::sync::Mutex::new(file)),
        Err(error) => {
            write_stderr_best_effort(&log_text::error_record(format_args!(
                "Cannot open watchdog log {}: {}",
                log_text::path(path.display()),
                log_text::text(error)
            )));
            None
        }
    }
}

fn init_tracing(log_dir: &Path) -> Result<()> {
    use tracing_subscriber::prelude::*;

    let file_appender = open_watchdog_log(log_dir);
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with(tracing_subscriber::fmt::layer().with_writer(std::io::stdout))
        .with(file_appender.map(|writer| {
            log_text::file_layer(writer, tracing_subscriber::filter::LevelFilter::TRACE)
        }))
        .try_init()
        .map_err(|err| anyhow::anyhow!("Failed to set tracing subscriber: {err}"))
}

fn init_logging(log_paths: &WatchdogLogPaths) -> Result<()> {
    init_tracing(&log_paths.dir)?;
    reset_daemon_error_log(&log_paths.daemon_error);
    Ok(())
}

fn reset_daemon_error_log(path: &Path) {
    if let Err(error) = error_file(path, true) {
        warn!(
            path = %log_text::path(path.display()),
            error = %log_text::text(&error),
            "Cannot reset daemon error log"
        );
        write_stderr_best_effort(&log_text::error_record(format_args!(
            "Cannot reset daemon error log {}: {}",
            log_text::path(path.display()),
            log_text::text(&error)
        )));
    }
}

fn open_daemon_stderr(path: &Path) -> Stdio {
    match error_file(path, false) {
        Ok(file) => Stdio::from(file),
        Err(error) => {
            warn!(
                path = %log_text::path(path.display()),
                error = %log_text::text(&error),
                "Cannot open daemon error log; discarding daemon stderr"
            );
            write_stderr_best_effort(&log_text::error_record(format_args!(
                "Cannot open daemon error log {}: {}",
                log_text::path(path.display()),
                log_text::text(&error)
            )));
            Stdio::null()
        }
    }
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
        let _owner = match leopardwm_platform_win32::window_owner_lock::acquire(
            Duration::from_millis(500),
        ) {
            Ok(guard) => guard,
            Err(leopardwm_platform_win32::window_owner_lock::AcquireError::TimedOut) => {
                std::process::exit(3)
            }
            Err(_) => std::process::exit(2),
        };
        let deadline = Instant::now() + Duration::from_millis(1300);
        leopardwm_platform_win32::floating_topmost::demote_marked_async();
        let result = leopardwm_platform_win32::restore_parked_windows_before_exit(deadline);
        std::process::exit(match result {
            leopardwm_platform_win32::ParkedRestore::Complete => 0,
            leopardwm_platform_win32::ParkedRestore::Incomplete => 2,
        });
    }
    let log_paths = WatchdogLogPaths::new();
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
    init_logging(log_paths)?;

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

    supervise(&mut RealSupervisor {
        daemon_path: &daemon_path,
        daemon_args: &daemon_args,
        error_log: &log_paths.daemon_error,
    })
}

trait Supervisor {
    fn spawn_and_wait(&mut self, attempt: Option<usize>) -> Result<ExitStatus>;
    fn recover(&mut self) -> RecoveryReport;
    fn console_stop(&mut self) -> bool;
    fn notify(&mut self, title: &str, body: &str, blocking: bool);
    fn now(&mut self) -> Instant;
}

struct RealSupervisor<'a> {
    daemon_path: &'a Path,
    daemon_args: &'a [String],
    error_log: &'a Path,
}

impl Supervisor for RealSupervisor<'_> {
    fn spawn_and_wait(&mut self, attempt: Option<usize>) -> Result<ExitStatus> {
        spawn_daemon(self.daemon_path, self.daemon_args, self.error_log, attempt)
    }

    fn recover(&mut self) -> RecoveryReport {
        recover_from_crash()
    }

    fn console_stop(&mut self) -> bool {
        CONSOLE_CTRL_RECEIVED.load(Ordering::SeqCst)
    }

    fn notify(&mut self, title: &str, body: &str, blocking: bool) {
        if blocking {
            leopardwm_platform_win32::toast::show_toast_blocking(title, body);
        } else {
            leopardwm_platform_win32::toast::show_toast(title, body);
        }
    }

    fn now(&mut self) -> Instant {
        Instant::now()
    }
}

fn supervise(supervisor: &mut impl Supervisor) -> Result<()> {
    let mut crashes: Vec<Instant> = Vec::new();
    let mut restart_attempt = None;

    loop {
        if restart_attempt.is_some() && supervisor.console_stop() {
            info!("Console control received before restart — watchdog stopping without restart");
            return Ok(());
        }
        let status = supervisor.spawn_and_wait(restart_attempt)?;

        match exit_action(status.success(), supervisor.console_stop()) {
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
        let report = supervisor.recover();
        if supervisor.console_stop() {
            info!("Console control received during recovery — watchdog stopping without restart");
            return Ok(());
        }
        if report == RecoveryReport::Skipped {
            info!("Desktop already owned — watchdog stopping without restart");
            return Ok(());
        }
        if report == RecoveryReport::Unconfirmed {
            supervisor.notify(
                "LeopardWM disabled",
                "Recovery did not finish. LeopardWM has stopped without restarting.",
                true,
            );
            anyhow::bail!("window recovery child could not be confirmed stopped");
        }
        let decision = record_crash_and_decide(
            &mut crashes,
            supervisor.now(),
            CRASH_WINDOW,
            MAX_CRASHES_PER_WINDOW,
        );
        let (title, body) = recovery_notice(&decision, report);
        match decision {
            CrashDecision::Restart { attempt } => {
                supervisor.notify(title, &body, false);
                info!(attempt, "Restarting daemon after crash");
                restart_attempt = Some(attempt);
            }
            CrashDecision::GiveUp { count } => {
                supervisor.notify(title, &body, true);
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

fn find_daemon_binary_in(dir: &Path) -> Result<PathBuf> {
    let candidate = dir.join(DAEMON_BIN_NAME);
    if !candidate.exists() {
        anyhow::bail!(
            "daemon binary not found alongside watchdog at {}",
            candidate.display()
        );
    }
    Ok(candidate)
}

fn find_daemon_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("current_exe failed")?;
    let dir = exe
        .parent()
        .context("watchdog binary has no parent directory")?;
    find_daemon_binary_in(dir)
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
    let stderr = open_daemon_stderr(error_log_path);
    let mut child = daemon_command(path, args, restart_attempt)
        // The daemon writes its own tracing log. Keep stdout nulled and retain
        // bootstrap stderr and early panics across every supervised restart.
        .stdout(Stdio::null())
        .stderr(stderr)
        .spawn()
        .with_context(|| format!("failed to spawn {}", path.display()))?;
    child.wait().context("failed to wait on daemon child")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RecoveryReport {
    Complete,
    Incomplete,
    Skipped,
    Unconfirmed,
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
        body.push_str(" Some hidden windows may not have been restored.");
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

fn classify_post_kill_wait(result: &io::Result<Option<ExitStatus>>) -> RecoveryReport {
    match result {
        Ok(Some(_)) => RecoveryReport::Incomplete,
        Ok(None) | Err(_) => RecoveryReport::Unconfirmed,
    }
}

fn recover_from_crash() -> RecoveryReport {
    info!("Starting window recovery child for topmost demotion and parked-window recovery");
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
            if status.code() == Some(3) {
                info!(
                    ?status,
                    "Window recovery skipped because the desktop is owned"
                );
                return RecoveryReport::Skipped;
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
    let result = wait_for_child(&mut child, Instant::now() + Duration::from_secs(1));
    match &result {
        Ok(Some(status)) => warn!(?status, "Window recovery child exited after termination"),
        Ok(None) => error!("Could not confirm window recovery child exited"),
        Err(err) => {
            error!(error = %log_text::text(err), "Could not confirm window recovery child exited")
        }
    }
    classify_post_kill_wait(&result)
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

    #[derive(Debug, PartialEq, Eq)]
    enum Effect {
        Spawn(Option<usize>),
        RecoveryStarted,
        RecoveryFinished,
        Notice(&'static str, String, bool),
    }

    struct FakeSupervisor {
        exits: std::collections::VecDeque<bool>,
        reports: std::collections::VecDeque<RecoveryReport>,
        stop: bool,
        stop_during_recovery: bool,
        stop_during_notice: bool,
        effects: Vec<Effect>,
    }

    impl FakeSupervisor {
        fn new(exits: &[bool], reports: &[RecoveryReport]) -> Self {
            Self {
                exits: exits.iter().copied().collect(),
                reports: reports.iter().copied().collect(),
                stop: false,
                stop_during_recovery: false,
                stop_during_notice: false,
                effects: Vec::new(),
            }
        }
    }

    impl Supervisor for FakeSupervisor {
        fn spawn_and_wait(&mut self, attempt: Option<usize>) -> Result<ExitStatus> {
            use std::os::windows::process::ExitStatusExt;
            self.effects.push(Effect::Spawn(attempt));
            Ok(ExitStatus::from_raw(
                if self.exits.pop_front().expect("unexpected spawn") {
                    0
                } else {
                    1
                },
            ))
        }
        fn recover(&mut self) -> RecoveryReport {
            self.effects.push(Effect::RecoveryStarted);
            let report = self.reports.pop_front().expect("unexpected recovery");
            self.stop |= self.stop_during_recovery;
            self.effects.push(Effect::RecoveryFinished);
            report
        }
        fn console_stop(&mut self) -> bool {
            self.stop
        }
        fn notify(&mut self, title: &str, body: &str, blocking: bool) {
            let title = match title {
                "LeopardWM is restarting" => "LeopardWM is restarting",
                "LeopardWM disabled" => "LeopardWM disabled",
                _ => panic!("unexpected notice title: {title}"),
            };
            self.effects
                .push(Effect::Notice(title, body.to_owned(), blocking));
            self.stop |= self.stop_during_notice;
        }
        fn now(&mut self) -> Instant {
            t(0)
        }
    }

    fn restart_notice(incomplete: bool) -> Effect {
        let mut body =
            "The daemon stopped unexpectedly. LeopardWM is starting it again.".to_owned();
        if incomplete {
            body.push_str(" Some hidden windows may not have been restored.");
        }
        Effect::Notice("LeopardWM is restarting", body, false)
    }

    #[test]
    fn recovery_finishes_before_restart_and_passes_attempt() {
        let mut fake = FakeSupervisor::new(&[false, true], &[RecoveryReport::Complete]);
        assert!(supervise(&mut fake).is_ok());
        assert_eq!(
            fake.effects,
            vec![
                Effect::Spawn(None),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished,
                restart_notice(false),
                Effect::Spawn(Some(1))
            ]
        );
    }

    #[test]
    fn repeated_crashes_give_up_with_blocking_notice() {
        let mut fake = FakeSupervisor::new(&[false, false, false], &[RecoveryReport::Complete; 3]);
        assert!(supervise(&mut fake).is_err());
        assert_eq!(
            fake.effects,
            vec![
                Effect::Spawn(None),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished,
                restart_notice(false),
                Effect::Spawn(Some(1)),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished,
                restart_notice(false),
                Effect::Spawn(Some(2)),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished,
                Effect::Notice(
                    "LeopardWM disabled",
                    "Repeated crashes detected. Run `lwm collect-logs` for details.".into(),
                    true
                )
            ]
        );
    }

    #[test]
    fn console_stop_during_recovery_prevents_restart_and_notice() {
        let mut fake = FakeSupervisor::new(&[false], &[RecoveryReport::Complete]);
        fake.stop_during_recovery = true;
        assert!(supervise(&mut fake).is_ok());
        assert_eq!(
            fake.effects,
            vec![
                Effect::Spawn(None),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished
            ]
        );
    }

    #[test]
    fn post_kill_wait_classification_requires_confirmed_exit() {
        use std::os::windows::process::ExitStatusExt;
        assert_eq!(
            classify_post_kill_wait(&Ok(Some(ExitStatus::from_raw(1)))),
            RecoveryReport::Incomplete
        );
        assert_eq!(
            classify_post_kill_wait(&Ok(None)),
            RecoveryReport::Unconfirmed
        );
        assert_eq!(
            classify_post_kill_wait(&Err(io::Error::other("wait failed"))),
            RecoveryReport::Unconfirmed
        );
    }

    #[test]
    fn unconfirmed_recovery_stops_with_cause_neutral_blocking_notice() {
        let mut fake = FakeSupervisor::new(&[false], &[RecoveryReport::Unconfirmed]);
        assert!(supervise(&mut fake).is_err());
        assert_eq!(
            fake.effects,
            vec![
                Effect::Spawn(None),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished,
                Effect::Notice(
                    "LeopardWM disabled",
                    "Recovery did not finish. LeopardWM has stopped without restarting.".into(),
                    true
                )
            ]
        );
    }

    #[test]
    fn skipped_recovery_stops_without_restart_or_notice() {
        let mut fake = FakeSupervisor::new(&[false, true], &[RecoveryReport::Skipped]);
        assert!(supervise(&mut fake).is_ok());
        assert_eq!(
            fake.effects,
            vec![
                Effect::Spawn(None),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished
            ]
        );
    }

    #[test]
    fn console_stop_during_restart_notice_prevents_spawn() {
        let mut fake = FakeSupervisor::new(&[false, true], &[RecoveryReport::Complete]);
        fake.stop_during_notice = true;
        assert!(supervise(&mut fake).is_ok());
        assert_eq!(
            fake.effects,
            vec![
                Effect::Spawn(None),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished,
                restart_notice(false)
            ]
        );
    }

    #[test]
    fn incomplete_recovery_restart_warns_hidden_windows_may_remain() {
        let mut fake = FakeSupervisor::new(&[false, true], &[RecoveryReport::Incomplete]);
        assert!(supervise(&mut fake).is_ok());
        assert_eq!(
            fake.effects,
            vec![
                Effect::Spawn(None),
                Effect::RecoveryStarted,
                Effect::RecoveryFinished,
                restart_notice(true),
                Effect::Spawn(Some(1))
            ]
        );
    }

    #[test]
    fn clean_exit_or_console_stop_before_recovery_does_not_recover() {
        for (success, stop) in [(true, false), (true, true), (false, true)] {
            let mut fake = FakeSupervisor::new(&[success], &[]);
            fake.stop = stop;
            assert!(supervise(&mut fake).is_ok());
            assert_eq!(fake.effects, vec![Effect::Spawn(None)]);
        }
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

    struct TestRoot {
        root: PathBuf,
        junction: Option<PathBuf>,
    }

    impl TestRoot {
        fn new(label: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir()
                .join(format!("lwm-watchdog-{label}-{}-{id}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            Self {
                root,
                junction: None,
            }
        }

        fn create_junction(&mut self, link_name: &str, target: &Path) -> PathBuf {
            let link = self.root.join(link_name);
            let output = Command::new("cmd")
                .args(["/D", "/C", "mklink", "/J"])
                .arg(&link)
                .arg(target)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "mklink failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            self.junction = Some(link.clone());
            link
        }
    }

    impl Drop for TestRoot {
        fn drop(&mut self) {
            if let Some(link) = self.junction.take() {
                let _ = std::fs::remove_dir(&link);
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn crash_child_args() -> Vec<String> {
        [
            "/D",
            "/C",
            "echo",
            "stderr-marker",
            "1>&2",
            "&",
            "exit",
            "/B",
            "1",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    }

    struct RealSpawnSupervisor<'a> {
        daemon_path: &'a Path,
        daemon_args: &'a [String],
        error_log: &'a Path,
        attempts: Vec<Option<usize>>,
    }

    impl Supervisor for RealSpawnSupervisor<'_> {
        fn spawn_and_wait(&mut self, attempt: Option<usize>) -> Result<ExitStatus> {
            self.attempts.push(attempt);
            spawn_daemon(self.daemon_path, self.daemon_args, self.error_log, attempt)
        }

        fn recover(&mut self) -> RecoveryReport {
            RecoveryReport::Complete
        }

        fn console_stop(&mut self) -> bool {
            false
        }

        fn notify(&mut self, _title: &str, _body: &str, _blocking: bool) {}

        fn now(&mut self) -> Instant {
            t(0)
        }
    }

    static LOGGING_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn refused_log_folder_still_starts_restarts_and_stops_at_crash_limit() {
        let _guard = LOGGING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        leopardwm_ipc::anchored_fs::force_refuse_for_tests();
        let mut temp = TestRoot::new("junction-supervise");
        let target = temp.root.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let link = temp.create_junction("logs", &target);
        let log_paths = WatchdogLogPaths {
            daemon_error: link.join(DAEMON_ERROR_LOG_NAME),
            watchdog_error: link.join(WATCHDOG_ERROR_LOG_NAME),
            dir: link,
        };

        init_logging(&log_paths).expect("refused log folder must not prevent watchdog startup");

        let args = crash_child_args();
        let mut supervisor = RealSpawnSupervisor {
            daemon_path: Path::new("cmd"),
            daemon_args: &args,
            error_log: &log_paths.daemon_error,
            attempts: Vec::new(),
        };
        let err = supervise(&mut supervisor).expect_err("crash limit must stop supervision");
        assert_eq!(supervisor.attempts, vec![None, Some(1), Some(2)]);
        assert!(
            err.to_string().contains(&format!(
                "{MAX_CRASHES_PER_WINDOW} daemon crashes within {}s",
                CRASH_WINDOW.as_secs()
            )),
            "unexpected error: {err:#}"
        );
        assert_eq!(
            std::fs::read_dir(&target).unwrap().count(),
            0,
            "junction target must stay untouched"
        );
    }

    #[test]
    fn hard_linked_daemon_error_log_keeps_watchdog_log_working() {
        use tracing_subscriber::prelude::*;

        let _guard = LOGGING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        leopardwm_ipc::anchored_fs::force_refuse_for_tests();
        let temp = TestRoot::new("partial-daemon-err");
        let dir = temp.root.join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = temp.root.join("outside");
        std::fs::write(&outside, b"preserve").unwrap();
        let daemon_error = dir.join(DAEMON_ERROR_LOG_NAME);
        std::fs::hard_link(&outside, &daemon_error).unwrap();

        let file = open_watchdog_log(&dir).expect("watchdog log should remain writable");
        let subscriber = tracing_subscriber::registry().with(log_text::file_layer(
            file,
            tracing_subscriber::filter::LevelFilter::TRACE,
        ));
        let args = crash_child_args();
        let status = tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            reset_daemon_error_log(&daemon_error);
            spawn_daemon(Path::new("cmd"), &args, &daemon_error, None)
        })
        .expect("daemon should still launch when daemon error log is refused");
        assert_eq!(status.code(), Some(1));
        assert_eq!(std::fs::read(&outside).unwrap(), b"preserve");

        let watchdog_log = std::fs::read_to_string(dir.join(WATCHDOG_LOG_NAME)).unwrap();
        assert!(
            watchdog_log.contains("Cannot reset daemon error log"),
            "watchdog log missing reset warning: {watchdog_log}"
        );
        assert!(
            watchdog_log.contains("Cannot open daemon error log"),
            "watchdog log missing spawn warning: {watchdog_log}"
        );
    }

    #[test]
    fn hard_linked_watchdog_log_keeps_daemon_error_log_working() {
        let _guard = LOGGING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        leopardwm_ipc::anchored_fs::force_refuse_for_tests();
        let temp = TestRoot::new("partial-watchdog-log");
        let dir = temp.root.join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        let outside = temp.root.join("outside");
        std::fs::write(&outside, b"preserve").unwrap();
        let watchdog_log = dir.join(WATCHDOG_LOG_NAME);
        std::fs::hard_link(&outside, &watchdog_log).unwrap();

        let daemon_error = dir.join(DAEMON_ERROR_LOG_NAME);
        std::fs::write(&daemon_error, b"stale stderr\n").unwrap();

        assert!(open_watchdog_log(&dir).is_none());
        reset_daemon_error_log(&daemon_error);
        assert_eq!(std::fs::metadata(&daemon_error).unwrap().len(), 0);

        let args = crash_child_args();
        let status = spawn_daemon(Path::new("cmd"), &args, &daemon_error, None)
            .expect("daemon should launch with working daemon error log");
        assert_eq!(status.code(), Some(1));
        assert_eq!(std::fs::read(&outside).unwrap(), b"preserve");

        let stderr_contents = std::fs::read_to_string(&daemon_error).unwrap();
        assert!(
            stderr_contents.contains("stderr-marker"),
            "daemon stderr not captured: {stderr_contents}"
        );
    }

    #[test]
    fn normal_log_folder_creates_and_populates_watchdog_and_daemon_logs() {
        use tracing_subscriber::prelude::*;

        let _guard = LOGGING_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let temp = TestRoot::new("normal-logs");
        let dir = temp.root.join("logs");
        std::fs::create_dir_all(&dir).unwrap();
        let daemon_error = dir.join(DAEMON_ERROR_LOG_NAME);
        std::fs::write(&daemon_error, b"stale previous run\n").unwrap();

        let file = open_watchdog_log(&dir).expect("watchdog log should open");
        let subscriber = tracing_subscriber::registry().with(log_text::file_layer(
            file,
            tracing_subscriber::filter::LevelFilter::TRACE,
        ));
        tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            reset_daemon_error_log(&daemon_error);
            info!("leopardwm-watchdog starting");
        });

        let args = crash_child_args();
        assert_eq!(
            spawn_daemon(Path::new("cmd"), &args, &daemon_error, None)
                .unwrap()
                .code(),
            Some(1)
        );
        assert_eq!(
            spawn_daemon(Path::new("cmd"), &args, &daemon_error, Some(1))
                .unwrap()
                .code(),
            Some(1)
        );

        let watchdog_log = std::fs::read_to_string(dir.join(WATCHDOG_LOG_NAME)).unwrap();
        assert!(watchdog_log.contains("[lwm-log-v1] "));
        assert!(watchdog_log.contains("leopardwm-watchdog starting"));

        let stderr_contents = std::fs::read_to_string(&daemon_error).unwrap();
        assert!(!stderr_contents.contains("stale previous run"));
        assert_eq!(
            stderr_contents.matches("stderr-marker").count(),
            2,
            "daemon stderr must be appended across restarts: {stderr_contents}"
        );
    }

    #[test]
    fn missing_daemon_binary_reports_expected_fatal_error() {
        let temp = TestRoot::new("missing-daemon");
        let expected = format!(
            "daemon binary not found alongside watchdog at {}",
            temp.root.join(DAEMON_BIN_NAME).display()
        );
        let err = find_daemon_binary_in(&temp.root).expect_err("missing daemon must be fatal");
        assert_eq!(err.to_string(), expected);
    }
}
