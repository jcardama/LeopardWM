use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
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

fn user_object_name(object: *mut c_void) -> Vec<u16> {
    assert!(!object.is_null(), "user object handle is null");
    let mut needed = 0;
    unsafe {
        GetUserObjectInformationW(object, 2, std::ptr::null_mut(), 0, &mut needed);
    }
    assert!(
        needed > 0,
        "GetUserObjectInformationW size query failed: {}",
        std::io::Error::last_os_error()
    );
    let mut name = vec![0u16; (needed as usize).div_ceil(2)];
    assert_ne!(
        unsafe {
            GetUserObjectInformationW(object, 2, name.as_mut_ptr().cast(), needed, &mut needed)
        },
        0,
        "GetUserObjectInformationW failed: {}",
        std::io::Error::last_os_error()
    );
    name.truncate(
        name.iter()
            .position(|&c| c == 0)
            .expect("user object name is not terminated"),
    );
    name
}

#[used]
#[link_section = ".CRT$XCU"]
static TEST_PROCESS_DESKTOP: extern "C" fn() = {
    extern "C" fn isolate_test_process() {
        if let Some(marker) = std::env::var_os(DESKTOP_ENV) {
            let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
            if !marker.to_string_lossy().eq_ignore_ascii_case("Default")
                && marker.encode_wide().eq(user_object_name(desktop))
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
            let desktop = CreateDesktopW(
                desktop_name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                0x10000000,
                std::ptr::null(),
            );
            assert!(
                !desktop.is_null(),
                "CreateDesktopW failed for test desktop: {}",
                std::io::Error::last_os_error()
            );
            std::env::set_var(DESKTOP_ENV, &name);
            let mut startup = STARTUPINFOW {
                cb: std::mem::size_of::<STARTUPINFOW>() as u32,
                dwFlags: STARTF_USESTDHANDLES,
                hStdInput: GetStdHandle(STD_INPUT_HANDLE).unwrap_or_default(),
                hStdOutput: GetStdHandle(STD_OUTPUT_HANDLE).unwrap_or_default(),
                hStdError: GetStdHandle(STD_ERROR_HANDLE).unwrap_or_default(),
                ..Default::default()
            };
            let mut desktop_path = user_object_name(GetProcessWindowStation());
            desktop_path.push(u16::from(b'\\'));
            desktop_path.extend_from_slice(&desktop_name);
            startup.lpDesktop = PWSTR(desktop_path.as_mut_ptr());
            let executable = wide(
                std::env::current_exe()
                    .expect("test executable path unavailable")
                    .as_os_str(),
            );
            let mut command_line = PCWSTR(GetCommandLineW()).as_wide().to_vec();
            command_line.push(0);
            let mut process = PROCESS_INFORMATION::default();
            CreateProcessW(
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
            )
            .expect("CreateProcessW failed for isolated test process");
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

#[test]
fn test_process_uses_private_desktop() {
    let expected = std::env::var(DESKTOP_ENV).expect("test desktop marker missing");
    let desktop = unsafe { GetThreadDesktop(GetCurrentThreadId()) };
    let actual = String::from_utf16(&user_object_name(desktop)).unwrap();
    assert_ne!(actual, "Default");
    assert_eq!(actual, expected);
}
