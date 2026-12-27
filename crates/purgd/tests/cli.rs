use std::process::Command;

#[test]
fn debug_command_is_hidden_from_help() {
    let output = Command::new(env!("CARGO_BIN_EXE_purgd"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    assert!(help.contains("Usage: purgd"), "{help}");
    assert!(!help.to_lowercase().contains("debug"), "{help}");
}
