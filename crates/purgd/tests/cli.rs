//! The command itself, with every folder it could use in a temp folder. Only commands
//! that don't scan, as that would read the whole computer.

use std::process::{Command, Output};

use purgd_fixtures::Fixture;

fn purgd(home: &Fixture, words: &[&str], config: Option<&str>) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_purgd"));
    let command = command.args(words).env_clear();
    command.env("HOME", home.root()).env("TMPDIR", home.root());
    command.envs(config.map(|config| ("XDG_CONFIG_HOME", config)));
    command.output().unwrap()
}

#[test]
fn rules_are_read_from_the_config_folder() {
    let home = Fixture::new().dir("moved");
    let moved = home.root().join("moved");
    for (config, folder) in [
        (None, "~/.config"),
        (Some("not/absolute"), "~/.config"),
        (moved.to_str(), "~/moved"),
    ] {
        let output = purgd(&home, &["rules", "check"], config);
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(
            text,
            format!("✓ No mistakes in {folder}/purgd/rules.toml\n")
        );
    }
}

#[test]
fn failures_have_an_exit_code() {
    let home = Fixture::new();
    let output = purgd(&home, &["nonsense", "--json"], None);
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        !output.status.success() && json["next"].is_string(),
        "{json}"
    );
    let output = purgd(&home, &["scan", "/"], None);
    let text = String::from_utf8(output.stderr).unwrap();
    assert!(
        !output.status.success() && text.contains("purgd always scans"),
        "{text}"
    );
    assert!(purgd(&home, &["--help"], None).status.success());
}
