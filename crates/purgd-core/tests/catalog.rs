use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use purgd_core::catalog::{Catalog, Clean, Match, Size, Verdict};
use purgd_core::platform::{Family, Home};
use purgd_fixtures::Fixture;

const FAMILIES: [Family; 4] = [Family::Apt, Family::Dnf, Family::Pacman, Family::Unknown];

fn home() -> PathBuf {
    "/home/me".into()
}

fn built_in(family: Family) -> Catalog {
    Catalog::new(&Home::new(home()), family)
}

fn moved(variable: &str, folder: &Path) -> Home {
    let folder = |name: &str| (name == variable).then(|| folder.into());
    Home::with_variables(home(), folder)
}

fn with_rules(rules: &str) -> Result<Catalog, String> {
    let fixture = Fixture::new();
    let path = fixture.root().join("rules.toml");
    fs::write(&path, rules).unwrap();
    let mut catalog = built_in(Family::Apt);
    catalog.load_rules(&path);
    match catalog.rules_error() {
        Some(error) => Err(error.to_string()),
        None => Ok(catalog),
    }
}

/// A rule on lines 2 to 4 of the file.
fn rule(path: &str, rest: &str) -> String {
    format!("\n[[entry]]\npath = \"{path}\"\n{rest}\n")
}

fn refused(path: &str, rest: &str, reason: &str) {
    let error = with_rules(&rule(path, rest)).err();
    let error = error.unwrap_or_else(|| panic!("{path} was accepted"));
    assert!(error.contains(reason), "{path}: {error}");
    assert!(error.contains("rules.toml, line "), "{error}");
}

fn find<'a>(catalog: &'a Catalog, path: &str) -> Match<'a> {
    let path = path.replace('~', "/home/me");
    let found = catalog.find(Path::new(&path));
    found.unwrap_or_else(|| panic!("{path} is not known"))
}

fn verdict(catalog: &Catalog, path: &str) -> Verdict {
    find(catalog, path).entry.verdict()
}

fn tables(kind: &str) -> Vec<toml::Table> {
    let file: toml::Table = include_str!("../catalog.toml").parse().unwrap();
    file[kind].clone().try_into().unwrap()
}

#[test]
fn every_built_in_entry_matches_its_own_path() {
    let catalogs = FAMILIES.map(|family| (family, built_in(family)));
    for entry in tables("entry") {
        let text = |key: &str| entry[key].as_str().unwrap().to_owned();
        let pattern = text("path");
        let names = pattern.split('/').map(|name| match name {
            "~" => "/home/me",
            "*" => "x",
            "**" => "a/b",
            name => name,
        });
        let path = names.collect::<Vec<_>>().join("/");
        let families = entry.get("families").map(|f| format!("{f:?}"));
        for (family, catalog) in &catalogs {
            let applies = format!("{family:?}").to_lowercase();
            if families.as_ref().is_some_and(|f| !f.contains(&applies)) {
                let found = catalog.find(Path::new(&path));
                assert!(found.is_none(), "{pattern} on {family:?}");
                continue;
            }
            for inside in ["", "/some/file"] {
                let found = find(catalog, &format!("{path}{inside}"));
                assert_eq!(found.folder, Path::new(&path), "{pattern}");
                assert_eq!(found.entry.name, text("name"), "{pattern}");
                assert!(!found.is_user_rule);
                let kept = matches!(found.entry.verdict(), Verdict::Keep | Verdict::Protected);
                assert!(kept || !found.holds_protected, "{pattern}");
            }
        }
    }
}

#[test]
fn built_in_entries_are_complete() {
    let mut paths = HashSet::new();
    for entry in tables("entry") {
        let path = entry["path"].as_str().unwrap();
        for key in ["name", "what", "if-removed"] {
            assert!(!entry[key].as_str().unwrap().is_empty(), "{path}: {key}");
        }
        assert!(entry["comes-back"].is_bool(), "{path}");
        let verdict = entry["verdict"].as_str().unwrap();
        let is_safe_if = verdict == "safe-if";
        let is_asking = verdict == "review" && entry.contains_key("condition");
        assert_eq!(
            entry.contains_key("condition"),
            is_safe_if || is_asking,
            "{path}"
        );
        let start = if is_asking {
            "Only you know whether "
        } else {
            "Only when "
        };
        let condition = entry.get("condition").and_then(|text| text.as_str());
        assert!(
            condition.is_none_or(|text| text.starts_with(start)),
            "{path}"
        );
        let is_tool = entry.get("clean") == Some(&"tool".into());
        assert_eq!(entry.contains_key("tool-command"), is_tool, "{path}");
        // purgd can only move things to the Trash inside a home.
        let needs_tool = !path.starts_with('~') && verdict.starts_with("safe");
        assert!(is_tool || !needs_tool, "{path}");
        for key in ["protect", "older-than-days", "larger-than"] {
            assert!(!entry.contains_key(key), "{path}: {key} is for user rules");
        }
        let roots = ["~/", "/var/", "/usr", "/boot", "/etc", "/opt", "/swap"];
        assert!(roots.iter().any(|root| path.starts_with(root)), "{path}");
        assert!(verdict != "protected" || !path.contains("**"), "{path}");
        assert!(paths.insert(path.to_owned()), "{path} is listed twice");
    }
}

#[test]
fn every_sensitive_folder_is_protected() {
    let catalog = built_in(Family::Unknown);
    for group in tables("sensitive") {
        let texts = |key: &str| -> Vec<String> { group[key].clone().try_into().unwrap() };
        for place in texts("in") {
            for name in texts("names") {
                let path = format!("{}/{name}/inside", place.replace('*', "x"));
                assert_eq!(verdict(&catalog, &path), Verdict::Protected, "{path}");
            }
        }
    }
    assert_eq!(verdict(&catalog, "~/.cache/mozilla"), Verdict::SafeIf);
    assert!(catalog.find(Path::new("/home/me/mozilla")).is_none());
}

#[test]
fn the_most_specific_entry_wins() {
    let rules = [
        rule("~/a/*/c", "verdict = 'keep'\nname = 'star'"),
        rule("~/a/**", "verdict = 'keep'\nname = 'a'"),
        rule("~/a/**/c", "verdict = 'keep'\nname = 'stars'"),
        rule("~/a/b/*", "verdict = 'keep'\nname = 'second'"),
        rule("/home/me/a/b/c", "verdict = 'keep'\nname = 'exact'"),
    ];
    let catalog = with_rules(&rules.concat()).unwrap();
    for (path, name, folder) in [
        // Most names.
        ("~/a/b/c/d", "exact", "~/a/b/c"),
        // As many names, but no `**`.
        ("~/a/x/c", "star", "~/a/x/c"),
        // The outermost folder that matches.
        ("~/a/x/y/c/z/c", "stars", "~/a/x/y/c"),
        ("~/a/x/y", "a", "~/a"),
        ("~/a/b/x", "second", "~/a/b/x"),
    ] {
        let found = find(&catalog, path);
        let folder = PathBuf::from(folder.replace('~', "/home/me"));
        assert_eq!((&*found.entry.name, found.folder), (name, folder), "{path}");
    }
    // Then the first in the file.
    let same = ["~/a/*/c", "~/a/b/*"].map(|path| rule(path, "verdict = 'keep'"));
    let first = with_rules(&same.concat()).unwrap();
    let folder = |path: &str| find(&first, path).entry.path.clone();
    assert_eq!(folder("~/a/b/c"), folder("~/a/x/c"));
    // A folder that is really called `*`, and a way out.
    assert!(catalog.find(Path::new("/home/me/*/b/c")).is_none());
    assert!(catalog.find(Path::new("/home/me/a/../b")).is_none());
}

#[test]
fn rules_stay_inside_the_home() {
    let safe = "verdict = 'safe'";
    refused("~/../you/x", safe, "must not contain ..");
    refused("/home/me/../you", safe, "must not contain ..");
    refused("/home/you/x", safe, "inside your home");
    refused("/home/*/x", safe, "inside your home");
    refused("/**", "protect = true", "inside your home");
    refused("~you/x", safe, "must start with");
    assert!(with_rules("[[entry]]\nverdict = 'safe'").is_err());
}

#[test]
fn rules_cannot_reach_what_is_protected() {
    let paths = "~/.ssh ~/.ssh/old ~ ~/* ~/** ~/.config/** ~/.config/* ~/.local ~/.var/app/* \
        ~/snap/firefox ~/.mozilla ~/.config/chromium/Default ~/Documents ~/Documents/old \
        ~/*/keyrings ~/**/.ssh ~/**/* ~/.ss* ~/.config/*mium ~/**/*.ssh ~/.local/share/flatpak";
    for path in paths.split_whitespace() {
        for verdict in ["safe", "review", "keep"] {
            refused(path, &format!("verdict = '{verdict}'"), "always protected");
        }
        assert!(with_rules(&rule(path, "protect = true")).is_ok(), "{path}");
    }
    // This only might be inside of something protected, and then doesn't count.
    let catalog = with_rules(&rule("~/**/node_modules", "verdict = 'safe'")).unwrap();
    assert!(find(&catalog, "~/work/x/node_modules").is_user_rule);
    let inside = verdict(&catalog, "~/.mozilla/x/node_modules");
    assert_eq!(inside, Verdict::Protected);
    assert!(find(&catalog, "~/snap/node_modules").holds_protected);
}

#[test]
fn rules_with_other_mistakes() {
    for (rest, reason) in [
        ("verdict = 'safe'\ntool-command = 'rm'", "can't have clean"),
        ("verdict = 'safe'\nclean = 'tool'", "can't have clean"),
        ("verdict = 'safe'\nuser-dir = 'X'", "can't have clean"),
        (
            "verdict = 'safe'\ncolour = 'red'",
            "line 5: unknown field `colour`",
        ),
        (
            "verdict = 'safe'\nprotect = true",
            "either a verdict or protect",
        ),
        ("name = 'x'", "either a verdict or protect"),
        ("verdict = 'safe-if'", "needs a condition"),
        ("verdict = 'fine'", "unknown variant `fine`"),
    ] {
        refused("~/x", rest, reason);
    }
    for size in ["500", "MB", "0 MB", "-1 MB", "99999999999 GB"] {
        let rest = format!("verdict = 'safe'\nlarger-than = '{size}'");
        refused("~/x", &rest, "size like 500 MB");
    }
    let extra = "verdict = 'safe'\nolder-than-days = 90\nlarger-than = '500 MB'";
    let catalog = with_rules(&rule("~/x", extra)).unwrap();
    let entry = find(&catalog, "~/x").entry;
    let limits = entry.older_than_days.zip(entry.larger_than);
    assert_eq!(limits, Some((90, Size(500_000_000))));
    assert_eq!(entry.clean, Clean::Trash);
}

#[test]
fn a_broken_file_leaves_the_built_in_catalog() {
    let fixture = Fixture::new();
    let path = fixture.root().join("rules.toml");
    let mut catalog = built_in(Family::Apt);
    catalog.load_rules(&path);
    assert!(catalog.rules_error().is_none(), "a missing file is fine");
    let good = rule("~/good", "verdict = 'safe'");
    let not_allowed = rule("~/.ssh", "verdict = 'safe'");
    for broken in ["[[entry]\n", "[[sensitive]]\n", &not_allowed] {
        fs::write(&path, format!("{good}{broken}")).unwrap();
        catalog.load_rules(&path);
        let error = catalog.rules_error().unwrap().to_string();
        assert!(error.contains("rules.toml, line "), "{error}");
        assert_eq!(verdict(&catalog, "~/.cache/pip"), Verdict::Safe);
        assert!(catalog.find(&home().join("good")).is_none());
    }
    fs::write(&path, good).unwrap();
    catalog.load_rules(&path);
    assert!(catalog.rules_error().is_none() && find(&catalog, "~/good").is_user_rule);
}

#[test]
fn protect_beats_the_user_and_the_user_beats_the_built_in() {
    let safe = "~/.cache/pip ~/Downloads ~/.cargo ~/.local/share/zed".split(' ');
    let safe: String = safe.map(|path| rule(path, "verdict = 'safe'")).collect();
    let protect = ["~/.cache", "~/go/pkg/mod/mine"].map(|path| rule(path, "protect = true"));
    let rules = safe + &protect.concat() + &rule("~/.npm/_cacache", "verdict = 'review'");
    let catalog = with_rules(&rules).unwrap();
    for (path, verdict) in [
        ("~/.cache/pip", Verdict::Protected),
        ("~/Downloads/x", Verdict::Safe),
        ("~/.npm/_cacache", Verdict::Review),
        ("~/.cargo", Verdict::Safe),
        ("~/.local/share/zed", Verdict::Safe),
    ] {
        let found = find(&catalog, path);
        assert_eq!(found.entry.verdict(), verdict, "{path}");
        assert!(found.is_user_rule, "{path}");
    }
    assert_eq!(verdict(&catalog, "~/go/pkg/mod"), Verdict::Safe);
    assert!(find(&catalog, "~/go/pkg/mod").holds_protected);
}

#[test]
fn a_star_can_be_part_of_a_name() {
    let fits = "*.iso=a.iso *.iso=.iso a*=a a*b*c=a-b-b-c *ä*=xäx";
    let others = "*.iso=a.iso.part a*b*c=a-c a*bc*c=abc ab*ba=aba";
    for (pairs, fits) in [(fits, true), (others, false)] {
        for (pattern, name) in pairs.split(' ').map(|pair| pair.split_once('=').unwrap()) {
            let rules = rule(&format!("~/Downloads/{pattern}"), "verdict = 'safe'");
            let catalog = with_rules(&rules).unwrap();
            let found = find(&catalog, &format!("~/Downloads/{name}"));
            assert_eq!(found.is_user_rule, fits, "{pattern} {name}");
        }
    }
    let rules = ["*", "a*", "ab"].map(|name| rule(&format!("~/x/{name}"), "verdict = 'keep'"));
    let catalog = with_rules(&rules.concat()).unwrap();
    let folder = |path: &str| find(&catalog, path).entry.path.clone();
    assert!(folder("~/x/ab") != folder("~/x/ac") && folder("~/x/ac") != folder("~/x/b"));
}

#[test]
fn user_folders_are_found_in_any_language() {
    let text = r#"
# XDG_MUSIC_DIR="$HOME/Kommentar"
XDG_DESKTOP_DIR="$HOME/Schreibtisch"
XDG_DOWNLOAD_DIR="$HOME/Meine \"Downloads\"/"
XDG_DOCUMENTS_DIR="$HOME/Dokumente"
XDG_PICTURES_DIR="/daten/Bilder"
XDG_TEMPLATES_DIR="$HOME/"
XDG_PUBLICSHARE_DIR="/"
"#;
    let config = Fixture::new();
    fs::write(config.root().join("user-dirs.dirs"), text).unwrap();
    let home_of_me = moved("XDG_CONFIG_HOME", &config.root());
    let catalog = Catalog::new(&home_of_me, Family::Apt);
    for (path, name) in [
        ("~/Schreibtisch/x", "Desktop"),
        ("~/Dokumente", "Documents"),
        ("/daten/Bilder/x", "Pictures"),
    ] {
        let found = find(&catalog, path);
        let result = (&*found.entry.name, found.entry.verdict());
        assert_eq!(result, (name, Verdict::Protected), "{path}");
    }
    let downloads = r#"~/Meine "Downloads"/x"#;
    assert_eq!(verdict(&catalog, downloads), Verdict::Review);
    // Moved elsewhere, turned off, not in the file, and never known.
    for name in ["Documents", "Templates", "Public", "Music", "dev/x", ""] {
        assert!(catalog.find(&home().join(name)).is_none(), "{name}");
    }
}

#[test]
fn moved_folders_are_known_as_well() {
    let usual = built_in(Family::Apt);
    for line in [
        "XDG_CONFIG_HOME /data/c ~/.config /chromium/x",
        "XDG_CONFIG_HOME /data/c ~/.config /slack/Cache",
        "XDG_DATA_HOME /home/me/d ~/.local/share /keyrings",
        "XDG_CACHE_HOME /data/cache ~/.cache /pip",
        "HF_HOME /data/ai ~/.cache/huggingface /hub",
        // Settings right in the home: only what is protected counts.
        "XDG_CONFIG_HOME /home/me ~/.config /chromium",
    ] {
        let [variable, folder, usual_folder, inside] = Vec::from_iter(line.split(' '))[..] else {
            panic!("{line}");
        };
        let catalog = Catalog::new(&moved(variable, Path::new(folder)), Family::Apt);
        let expected = verdict(&usual, &format!("{usual_folder}{inside}"));
        for folder in [folder, usual_folder] {
            let found = verdict(&catalog, &format!("{folder}{inside}"));
            assert_eq!(found, expected, "{line}");
        }
        assert!(catalog.find(&home().join("work/logs")).is_none(), "{line}");
    }
}

#[test]
fn models_and_environments_need_a_look() {
    let catalog = built_in(Family::Unknown);
    for (path, expected) in [
        ("~/.cache/huggingface/hub/models--a", Verdict::Review),
        ("~/.cache/huggingface/datasets/a", Verdict::Review),
        ("~/.cache/huggingface/xet/a/staging", Verdict::SafeIf),
        ("~/.local/share/nomic.ai/GPT4All/a.gguf", Verdict::Review),
        ("~/.cache/gpt4all/a.gguf", Verdict::Review),
        ("~/.cache/torch/hub/checkpoints/a.pth", Verdict::SafeIf),
        ("~/.local/share/mamba/pkgs/a", Verdict::SafeIf),
        ("~/.local/share/mamba/envs/a", Verdict::Review),
        ("~/micromamba/pkgs/a", Verdict::SafeIf),
        ("~/micromamba/envs/a", Verdict::Review),
    ] {
        assert_eq!(verdict(&catalog, path), expected, "{path}");
    }
    let moved = Catalog::new(&moved("HF_HOME", Path::new("/data/ai")), Family::Unknown);
    // A login, chats and what the user made are never offered.
    for path in [
        "~/.cache/huggingface/token",
        "/data/ai/token",
        "~/.local/share/nomic.ai/GPT4All/gpt4all-1.chat",
        "~/.local/share/nomic.ai/GPT4All/localdocs_v3.db",
        "~/micromamba/bin",
    ] {
        let path = path.replace('~', "/home/me");
        assert!(moved.find(Path::new(&path)).is_none(), "{path}");
    }
}

#[test]
fn podman_storage_is_only_for_its_own_command() {
    const STORAGE: &str = "~/.local/share/containers/storage";
    let rules = with_rules(&rule("~/.local/**/diff", "verdict = 'safe'")).unwrap();
    for inside in ["", "/overlay/a/diff", "/volumes/b"] {
        let found = find(&rules, &format!("{STORAGE}{inside}"));
        assert_eq!(found.entry.verdict(), Verdict::Review, "{inside}");
        assert_eq!(found.entry.clean, Clean::Tool, "{inside}");
        let path = format!("{STORAGE}{inside}");
        refused(&path, "verdict = 'safe'", "Podman data");
    }
    let machine = "~/.local/share/containers/podman/machine";
    assert_eq!(verdict(&rules, machine), Verdict::Protected);
}

#[test]
fn old_system_logs_have_a_command() {
    let catalog = built_in(Family::Unknown);
    for (name, command) in [
        ("syslog.2.gz", "sudo rm /var/log/*.gz"),
        ("syslog.1", "sudo rm /var/log/*.1"),
        ("messages-20261220", "sudo rm /var/log/*-20*"),
        ("messages-20261220.gz", "sudo rm /var/log/*.gz"),
    ] {
        let found = find(&catalog, &format!("/var/log/{name}"));
        assert_eq!(found.entry.verdict(), Verdict::Review, "{name}");
        assert_eq!(found.entry.tool_command.as_deref(), Some(command));
    }
    for name in ["syslog", "messages", "btmp"] {
        assert!(catalog.find(&Path::new("/var/log").join(name)).is_none());
    }
}

#[test]
fn a_variable_does_not_open_a_protected_folder() {
    for (variable, folder, inside) in [
        ("HF_HOME", "/home/me/Documents", "datasets"),
        ("HF_HOME", "/home/me/Documents/ai", "hub"),
        ("XDG_CACHE_HOME", "/home/me/Pictures", "pip"),
    ] {
        let catalog = Catalog::new(&moved(variable, Path::new(folder)), Family::Apt);
        let path = format!("{folder}/{inside}");
        assert_eq!(verdict(&catalog, &path), Verdict::Protected, "{path}");
        assert_eq!(verdict(&catalog, "~/.cache/pip"), Verdict::Safe);
    }
    let catalog = Catalog::new(&moved("XDG_DATA_HOME", Path::new("/data/d")), Family::Apt);
    let podman = verdict(&catalog, "/data/d/containers/storage");
    assert_eq!(podman, Verdict::Review);
}

#[test]
fn only_known_entries_are_exceptions_inside_protected_folders() {
    const OLLAMA: &str = "/usr/share/ollama/.ollama/models";
    const PODMAN: &str = "~/.local/share/containers/storage";
    let catalog = built_in(Family::Unknown);
    for entry in tables("entry") {
        let path = entry["path"].as_str().unwrap().replace('*', "x");
        let is_kept = matches!(entry["verdict"].as_str(), Some("keep" | "protected"));
        if is_kept || entry.contains_key("families") {
            continue;
        }
        let around = Path::new(&path).parent().unwrap().to_str().unwrap();
        let around = catalog.find(Path::new(&around.replace('~', "/home/me")));
        let is_inside = around.is_some_and(|m| m.entry.verdict() == Verdict::Protected);
        assert_eq!(is_inside, [OLLAMA, PODMAN].contains(&&*path), "{path}");
    }
    assert_eq!(verdict(&catalog, &format!("{OLLAMA}/x")), Verdict::Review);
    for path in [
        "/usr/share/ollama/.ollama",
        "/usr/share/ollama/.ollama/models2",
        "/usr/bin",
    ] {
        assert_eq!(verdict(&catalog, path), Verdict::Protected, "{path}");
    }
    // Patterns that only happen to fit are not exceptions.
    for path in [
        "chromium/Cache",
        "chromium/Service Worker/CacheStorage",
        "opera/logs",
    ] {
        let path = format!("~/.config/{path}");
        assert_eq!(verdict(&catalog, &path), Verdict::Protected, "{path}");
    }
    // What the user protects has no exceptions.
    let home = Home::new("/usr/share/ollama".into());
    let mut catalog = Catalog::new(&home, Family::Unknown);
    let fixture = Fixture::new();
    let rules = fixture.root().join("rules.toml");
    fs::write(&rules, rule("~/.ollama", "protect = true")).unwrap();
    catalog.load_rules(&rules);
    assert_eq!(verdict(&catalog, OLLAMA), Verdict::Protected);
}
