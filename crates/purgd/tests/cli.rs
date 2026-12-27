use std::process::Command;

use purgd_fixtures::Fixture;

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

#[test]
fn rules_are_read_from_the_config_folder() {
    let home = Fixture::new().dir("moved");
    let moved = home.root().join("moved");
    for (config, folder) in [
        (None, ".config"),
        (Some("not/absolute"), ".config"),
        (moved.to_str(), "moved"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_purgd"));
        command.args(["debug", "rules"]).env("HOME", home.root());
        command.env_remove("XDG_CONFIG_HOME");
        command.envs(config.map(|config| ("XDG_CONFIG_HOME", config)));
        let output = String::from_utf8(command.output().unwrap().stdout).unwrap();
        let expected = home.root().join(folder).join("purgd/rules.toml");
        assert!(output.contains(expected.to_str().unwrap()), "{output}");
    }
}
