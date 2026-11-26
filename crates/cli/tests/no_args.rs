use std::process::Command;

#[test]
fn no_arguments_prints_help_and_succeeds() {
    let output = Command::new(env!("CARGO_BIN_EXE_lwm"))
        .output()
        .expect("failed to run lwm");

    assert_eq!(output.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&output.stdout).contains("Usage:"));
    assert!(output.stderr.is_empty());
}

#[test]
fn unknown_subcommand_is_a_usage_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_lwm"))
        .arg("definitely-not-a-command")
        .output()
        .expect("failed to run lwm");

    assert_eq!(output.status.code(), Some(2));
}
