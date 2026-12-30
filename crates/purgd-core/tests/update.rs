//! With a program that stands in for `curl`: nothing here uses the network.

mod common;

use std::fs;

use common::engine;
use purgd_core::engine::Version;
use purgd_fixtures::Fixture;

const RELEASE: &str = "https://github.com/purgdhq/purgd/releases/tag/v";

#[test]
fn only_plain_numbers_are_a_version() {
    let version = |text| Version::parse(text).unwrap();
    assert!(version("0.10.0") > version("0.9.12") && version("1.0.0") > version("0.10.0"));
    for text in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "v1.2.3",
        "1.2.3-rc1",
        "1.2.x",
        "+1.2.3",
        "01.2.3",
        "1.2.3 ",
        " 1.2.3",
        "1..3",
        "1.2.3\n",
        "1.2.-3",
        "1.2.4294967296",
        "1.2.3\x1b[31m",
        "１.2.3",
    ] {
        assert_eq!(Version::parse(text), None, "{text:?}");
    }
}

#[test]
fn news_stay_until_something_else_is_found() {
    let fixture = Fixture::new().with_tool("curl");
    let root = fixture.root();
    let engine = engine(&fixture);
    assert_eq!(engine.news(), None);
    assert!(engine.look_for_update().is_err());

    fs::write(root.join("release"), format!("{RELEASE}99.0.1")).unwrap();
    let found = engine.look_for_update().unwrap();
    assert!(found.is_some() && engine.news() == found);
    // Nothing about the user goes along, also not from their own settings for curl.
    let asked = fs::read_to_string(root.join("asked")).unwrap();
    let words = "-q --silent --head --proto =https --max-time 10 --user-agent purgd --output \
                 /dev/null --write-out %{redirect_url} \
                 https://github.com/purgdhq/purgd/releases/latest";
    assert!(asked.lines().all(|line| line == words), "{asked}");

    // Without a connection, what was found stays.
    fs::remove_file(root.join("release")).unwrap();
    assert!(engine.look_for_update().is_err() && engine.news() == found);

    fs::write(root.join("release"), format!("{RELEASE}0.0.1")).unwrap();
    assert_eq!(engine.look_for_update().unwrap(), None);
    assert_eq!(engine.news(), None);
}
