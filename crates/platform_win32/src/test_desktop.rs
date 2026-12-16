use std::ffi::c_void;
use std::io::Write;
use std::os::windows::ffi::OsStrExt;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
use windows::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentThreadId, GetExitCodeProcess, WaitForSingleObject, INFINITE,
    PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

const DESKTOP_ENV: &str = "LEOPARDWM_TEST_DESKTOP";
const FORCE_FAILURE_ENV: &str = "LEOPARDWM_TEST_DESKTOP_FAIL";
static DESKTOP_FALLBACK: AtomicBool = AtomicBool::new(false);

fn fallback(step: &str, error: impl std::fmt::Display) {
    DESKTOP_FALLBACK.store(true, Ordering::Relaxed);
    let _ = writeln!(std::io::stderr(), "[leopardwm-test] private test desktop unavailable ({step}: {error}); running on the current desktop");
}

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
    fn GetProcessWindowStation() -> *mut c_void;
    fn GetThreadDesktop(thread: u32) -> *mut c_void;
    fn GetUserObjectInformationW(
        object: *mut c_void,
        index: i32,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCommandLineW() -> *const u16;
}

fn wide(value: &std::ffi::OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}

fn user_object_name(object: *mut c_void) -> std::io::Result<Vec<u16>> {
    if object.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    let mut needed = 0;
    unsafe {
        GetUserObjectInformationW(object, 2, std::ptr::null_mut(), 0, &mut needed);
    }
    if needed == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut name = vec![0u16; (needed as usize).div_ceil(2)];
    if unsafe {
        GetUserObjectInformationW(object, 2, name.as_mut_ptr().cast(), needed, &mut needed)
    } == 0
    {
        return Err(std::io::Error::last_os_error());
    }
    let end = name
        .iter()
        .position(|&c| c == 0)
        .ok_or_else(|| std::io::Error::other("user object name is not terminated"))?;
    name.truncate(end);
    Ok(name)
}

#[used]
#[link_section = ".CRT$XCU"]
static TEST_PROCESS_DESKTOP: extern "C" fn() = {
    extern "C" fn isolate_test_process() {
        let original_marker = std::env::var_os(DESKTOP_ENV);
        if let Some(marker) = &original_marker {
            let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
            let current_name = match user_object_name(desktop) {
                Ok(name) => name,
                Err(error) => {
                    fallback("thread desktop name", error);
                    return;
                }
            };
            if !marker.to_string_lossy().eq_ignore_ascii_case("Default")
                && marker.encode_wide().eq(current_name)
            {
                return;
            }
        }
        let name = format!(
            "LeopardWM-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let desktop_name = wide(name.as_ref());
        unsafe {
            let desktop = if std::env::var(FORCE_FAILURE_ENV).as_deref() == Ok("1") {
                std::ptr::null_mut()
            } else {
                CreateDesktopW(
                    desktop_name.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    0x10000000,
                    std::ptr::null(),
                )
            };
            if desktop.is_null() {
                fallback("CreateDesktopW", std::io::Error::last_os_error());
                return;
            }
            let mut startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: GetStdHandle(STD_INPUT_HANDLE).unwrap_or_default(),
                hStdOutput: GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or_default(),
                hStdError: GetStdHandle(STD_ERROR_HANDLE).unwrap_or_default(),
                ..Default::default()
            };
            let mut desktop_path = match user_object_name(GetProcessWindowStation()) {
                Ok(name) => name,
                Err(error) => {
                    let _ = CloseDesktop(desktop);
                    fallback("window station name", error);
                    return;
                }
            };
            desktop_path.push(u16::from(b'\\'));
            desktop_path.extend_from_slice(&desktop_name);
            startup.lpDesktop = PWSTR(desktop_path.as_mut_ptr());
            let executable = match std::env::current_exe() {
                Ok(path) => wide(path.as_os_str()),
                Err(error) => {
                    let _ = CloseDesktop(desktop);
                    fallback("test executable path", error);
                    return;
                }
            };
            let mut command_line = PCWSTR(GetCommandLineW()).as_wide().to_vec();
            command_line.push(0);
            let mut process = PROCESS_INFORMATION::default();
            std::env::set_var(DESKTOP_ENV, &name);
            if let Err(error) = CreateProcessW(
                PCWSTR(executable.as_ptr()),
                Some(PWSTR(command_line.as_mut_ptr())),
                None,
                None,
                true,
                PROCESS_CREATION_FLAGS(0),
                None,
                PCWSTR::null(),
                &startup,
                &mut process,
            ) {
                match original_marker {
                    Some(marker) => std::env::set_var(DESKTOP_ENV, marker),
                    None => std::env::remove_var(DESKTOP_ENV),
                }
                let _ = CloseDesktop(desktop);
                fallback("CreateProcessW", error);
                return;
            }
            assert_eq!(
                WaitForSingleObject(process.hProcess, INFINITE),
                WAIT_OBJECT_0,
                "waiting for isolated test process failed"
            );
            let mut exit_code = 0;
            GetExitCodeProcess(process.hProcess, &mut exit_code)
                .expect("GetExitCodeProcess failed for isolated test process");
            CloseHandle(process.hThread).expect("closing test thread handle failed");
            CloseHandle(process.hProcess).expect("closing test process handle failed");
            assert_ne!(CloseDesktop(desktop), 0, "closing test desktop failed");
            std::process::exit(exit_code as i32);
        }
    }
    isolate_test_process
};

pub(super) fn on_private_desktop() -> bool {
    if DESKTOP_FALLBACK.load(Ordering::Relaxed) {
        return false;
    }
    let expected = std::env::var(DESKTOP_ENV).expect("test desktop marker missing");
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    let actual = String::from_utf16(&user_object_name(desktop).unwrap()).unwrap();
    !actual.eq_ignore_ascii_case("Default") && actual == expected
}

#[test]
fn test_process_uses_private_desktop() {
    assert!(DESKTOP_FALLBACK.load(Ordering::Relaxed) || on_private_desktop());
}

#[test]
fn test_unavailable_desktop_falls_back() {
    let module = module_path!().split_once("::").unwrap().1;
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("{module}::test_process_uses_private_desktop"),
            "--nocapture",
        ])
        .env_remove(DESKTOP_ENV)
        .env(FORCE_FAILURE_ENV, "1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(output.status.success(), "child failed: {stderr}\n{stdout}");
    assert!(
        stderr.lines().any(|line| {
            line.starts_with("[leopardwm-test] private test desktop unavailable (CreateDesktopW:")
                && line.ends_with("); running on the current desktop")
        }),
        "{stderr}"
    );
    assert!(stdout.contains("1 passed"), "{stdout}");
}
