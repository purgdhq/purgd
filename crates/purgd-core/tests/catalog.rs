use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use purgd_core::catalog::{Catalog, Clean, Match, Size, Verdict};
use purgd_core::platform::{Family, Home};
use purgd_fixtures::Fixture;

const FAMILIES: [Family; 4] = [Family::Apt, Family::Dnf, Family::Pacman, Family::Unknown];

const VARIABLES: [&str; 15] = [
    "HF_HOME",
    "HF_HUB_CACHE",
    "HUGGINGFACE_HUB_CACHE",
    "OLLAMA_MODELS",
    "NVM_DIR",
    "PYENV_ROOT",
    "RBENV_ROOT",
    "SDKMAN_DIR",
    "MISE_DATA_DIR",
    "ASDF_DATA_DIR",
    "TORCH_HOME",
    "MAMBA_ROOT_PREFIX",
    "CONDA_PKGS_DIRS",
    "CONDA_ENVS_PATH",
    "CONDA_ENVS_DIRS",
];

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

fn holds_protected(catalog: &Catalog, path: &str) -> bool {
    let found = find(catalog, path);
    !catalog.kept_inside(&found.folder, found.entry).is_empty()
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
    // Without the variable, those have no place.
    let has_place = |entry: &toml::Table| !entry.contains_key("variable");
    for entry in tables("entry").into_iter().filter(has_place) {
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
                assert!(kept || !holds_protected(catalog, &path), "{pattern}");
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
        let has_root = roots.iter().any(|root| path.starts_with(root));
        assert!(has_root != entry.contains_key("variable"), "{path}");
        assert!(verdict != "protected" || !path.contains("**"), "{path}");
        let is_new = paths.insert((path.to_owned(), format!("{:?}", entry.get("known"))));
        assert!(is_new, "{path} is listed twice");
    }
}

#[test]
fn every_sensitive_folder_is_protected() {
    let catalog = built_in(Family::Unknown);
    for group in tables("sensitive") {
        let texts = |key: &str| -> Vec<String> {
            let texts = group.get(key).cloned();
            texts.map_or_else(Vec::new, |texts| texts.try_into().unwrap())
        };
        for place in texts("in") {
            for name in [texts("names"), texts("browsers")].concat() {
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
    assert!(holds_protected(&catalog, "~/snap/node_modules"));
}

#[test]
fn rules_with_other_mistakes() {
    for (rest, reason) in [
        ("verdict = 'safe'\ntool-command = 'rm'", "can't have clean"),
        ("verdict = 'safe'\nfamilies = ['apt']", "can't have clean"),
        ("verdict = 'safe'\nclean = 'tool'", "can't have clean"),
        ("verdict = 'safe'\nuser-dir = 'X'", "can't have clean"),
        ("verdict = 'safe'\nvariable = 'X'", "can't have clean"),
        ("verdict = 'safe'\nknown = ['/x']", "can't have clean"),
        ("verdict = 'safe'\nkind = 'App caches'", "can't have clean"),
        ("verdict = 'safe'\nof-desktop = true", "can't have clean"),
        ("protect = true\ntick-in-list = false", "unknown field"),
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
    let limits = entry
        .older_than_days
        .map(|days| days.0)
        .zip(entry.larger_than);
    assert_eq!(limits, Some((90, Size(500_000_000))));
    assert_eq!(entry.clean, Clean::Trash);
}

#[test]
fn the_examples_in_the_docs_are_right() {
    let examples = |text: &'static str| {
        let parts = text.split("```toml\n").skip(1);
        parts.map(|part| part.split_once("```").unwrap().0)
    };
    let rules: String = examples(include_str!("../../../README.md")).collect();
    let catalog = with_rules(&rules).unwrap();
    assert_eq!(verdict(&catalog, "~/dev/my-app/target"), Verdict::Protected);
    let old = find(&catalog, "~/exports").entry;
    assert_eq!(
        (old.verdict(), old.older_than_days.map(|days| days.0)),
        (Verdict::Safe, Some(30))
    );

    let samples = Vec::from_iter(examples(include_str!("../../../CONTRIBUTING.md")));
    assert_eq!(samples.len(), 1);
    assert!(include_str!("../catalog.toml").contains(samples[0]));

    let safe_if = "verdict = 'safe-if'\ncondition = 'Only when it is closed'";
    let catalog = with_rules(&rule("~/x", safe_if)).unwrap();
    assert_eq!(verdict(&catalog, "~/x"), Verdict::Review);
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
    let protect = ["~/.cache", "~/.npm/_npx/mine"].map(|path| rule(path, "protect = true"));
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
    assert_eq!(verdict(&catalog, "~/.npm/_npx"), Verdict::Safe);
    assert!(holds_protected(&catalog, "~/.npm/_npx"));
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
    // Without a line, the usual place never goes whole.
    assert_eq!(verdict(&catalog, "~/Music/x"), Verdict::Protected);
    // Moved elsewhere, turned off, and never known.
    for name in ["Documents", "Templates", "Public", "dev/x", ""] {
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
        "OLLAMA_MODELS /data/ai ~/.ollama/models /blobs",
        "NVM_DIR /data/nvm ~/.nvm /versions",
        "NVM_DIR /data/nvm ~/.nvm /.cache",
        "PYENV_ROOT /data/pyenv ~/.pyenv /versions",
        "RBENV_ROOT /data/rbenv ~/.rbenv /versions",
        "SDKMAN_DIR /data/sdkman ~/.sdkman /candidates",
        "MISE_DATA_DIR /data/mise ~/.local/share/mise /installs",
        "ASDF_DATA_DIR /data/asdf ~/.asdf /installs",
        "HF_HUB_CACHE /data/hub ~/.cache/huggingface/hub /models--a--b",
        "HF_HUB_CACHE /data/hub ~/.cache/huggingface/hub /datasets--a",
        "HUGGINGFACE_HUB_CACHE /data/hub ~/.cache/huggingface/hub /spaces--a",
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
fn only_the_search_index_of_vicinae_can_go() {
    let catalog = built_in(Family::Unknown);
    let find = |name| catalog.find(&home().join(".cache/vicinae").join(name));
    let index = find("file-indexer").unwrap().entry;
    assert_eq!(index.verdict(), Verdict::Safe);
    // It can have what the user copied.
    assert!(find("clipboard-1").is_none());
}

/// `clean --yes` moves what is Safe without asking.
#[test]
fn what_the_user_chose_or_made_needs_a_look() {
    let catalog = built_in(Family::Unknown);
    let paths = "/usr/share/ollama/.ollama/models ~/.ollama/models ~/.lmstudio/models \
        ~/.cache/lm-studio/models ~/.cache/huggingface/hub ~/.cache/huggingface/datasets \
        ~/.local/share/nomic.ai/GPT4All/a.gguf ~/.cache/gpt4all \
        ~/.var/app/io.gpt4all.gpt4all/data/nomic.ai/GPT4All/a.gguf \
        ~/miniconda3/envs ~/anaconda3/envs ~/miniforge3/envs ~/mambaforge/envs ~/.conda/envs \
        ~/.local/share/mamba/envs ~/micromamba/envs ~/.cache/pypoetry \
        ~/.local/share/containers/storage ~/.m2/repository ~/.cache/spotify ~/Downloads \
        ~/.claude/projects ~/.codex/sessions ~/.config/Code/User/workspaceStorage \
        ~/.vscode/extensions ~/.vscode-oss/extensions ~/.local/share/zed/extensions \
        ~/.android/avd ~/Android/Sdk ~/.vagrant.d/boxes ~/.cache/winetricks \
        ~/.cache/JetBrains ~/.cache/Google/AndroidStudio2026.1 \
        ~/.cache/whisper ~/.cache/llama.cpp ~/.cache/ms-playwright ~/.cache/puppeteer \
        ~/.cache/Cypress ~/.yarn/berry/cache ~/.pub-cache/hosted ~/Games/Heroic/Prefixes \
        ~/.local/share/gnome-boxes/images ~/.cache/pre-commit ~/.cache/lutris \
        ~/.config/hexchat/logs ~/.config/Slack/Crashpad ~/.cache/bazel ~/.cache/torch/hub \
        ~/.codex/.tmp ~/.cache/codex-runtimes ~/.gradle/wrapper/dists ~/.m2/wrapper/dists \
        ~/.local/share/pnpm/store ~/.var/app/net.lutris.Lutris/cache/lutris \
        ~/.var/app/org.telegram.desktop/cache \
        ~/.var/app/org.telegram.desktop/data/TelegramDesktop/tdata/temp_data \
        ~/.cargo/git ~/go/pkg/mod \
        ~/.gradle/caches ~/.cache/coursier/v1 ~/.cache/deno/remote ~/.cache/composer \
        ~/.composer/cache ~/.cache/node/corepack ~/.config/Slack/Cache ~/.config/Slack/CachedData \
        ~/.local/share/Steam/steamapps/shadercache";
    for path in paths.split_whitespace() {
        for path in [path, &format!("{path}/a")] {
            assert_eq!(verdict(&catalog, path), Verdict::Review, "{path}");
        }
    }
}

#[test]
fn what_is_next_to_a_known_place_is_never_offered() {
    let catalog = Catalog::new(&moved("HF_HOME", Path::new("/data/ai")), Family::Unknown);
    // A login, chats, programs and the logs in use now.
    for path in [
        "~/.cache/huggingface/token",
        "/data/ai/token",
        "~/.local/share/nomic.ai/GPT4All/gpt4all-1.chat",
        "~/.local/share/nomic.ai/GPT4All/localdocs_v3.db",
        "~/micromamba/bin",
        "~/.cache/deno/location_data",
        "~/.gem/credentials",
        "~/.local/share/gem/credentials",
        "~/SteamLibrary/steamapps/compatdata",
        "~/.local/share/Steam/steamapps/compatdata",
        "~/.var/app/io.gpt4all.gpt4all/data/nomic.ai/GPT4All/localdocs_v3.db",
        "/var/log/syslog",
        "/var/log/btmp",
        "/var/log/messages",
    ] {
        let path = path.replace('~', "/home/me");
        assert!(catalog.find(Path::new(&path)).is_none(), "{path}");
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

/// All that a variable could name, with everything known that could be in it.
#[test]
fn a_variable_makes_nothing_cleanable_that_was_not() {
    let bad = OsStr::from_bytes(b"/data/\xff").to_owned();
    let folders = "|.|models|../me|/|/home|/home/me|/home/me/|/home/me/.|/home/me/x/..|\
        /home/me/x/../.ssh|/home/me/.ssh|/home/me/.gnupg/x|/home/me/.config/chromium|\
        /home/me/.local/share/keyrings|/home/me/Documents|/home/me/Documents/ai|\
        /home/me/Downloads|/home/me/.rustup/toolchains|/home/me/.ollama|/home/me/.lmstudio/models|\
        /home/me/.cache/huggingface/hub|/usr|/usr/share/ollama/.ollama/models|/opt|\
        /opt/miniconda3|/etc|/var/lib/docker|pkgs|../envs|/home/me/x/../.ssh/pkgs|\
        /home/me/.ssh/pkgs|/home/me/.gnupg/envs|/home/me/Documents/pkgs|/home/me/Documents/envs|\
        /home/me/Downloads/pkgs|/home/me/.rustup/toolchains/envs|/home/me/miniconda3/pkgs|\
        /home/me/miniconda3/envs|/opt/miniconda3/pkgs|/opt/miniconda3/envs|/usr/pkgs|/etc/envs";
    let folders = folders.split('|').map(OsString::from);
    let inside = "|hub|hub/a|blobs|pkgs|envs|models--a|datasets--a|spaces--a|datasets|xet|a|token";
    let level = |catalog: &Catalog, path: &Path| match catalog.find(path) {
        Some(found) if found.entry.clean == Clean::Trash => match found.entry.verdict() {
            Verdict::Safe | Verdict::SafeIf => 2,
            Verdict::Review => 1,
            _ => 0,
        },
        _ => 0,
    };
    let usual = built_in(Family::Unknown);
    for folder in folders {
        let text = folder.to_str().unwrap();
        // In a list, at each place.
        let single = VARIABLES
            .iter()
            .map(|variable| (*variable, text.to_owned()));
        let lists = [
            ("CONDA_PKGS_DIRS", ","),
            ("CONDA_ENVS_PATH", ":"),
            ("CONDA_ENVS_DIRS", ":"),
        ];
        let lists = lists.into_iter().flat_map(|(variable, between)| {
            let all = ["/data/pkgs", text, "/data/envs", text];
            [&all[..2], &all[1..3], &all[..]].map(|list| (variable, list.join(between)))
        });
        for (variable, value) in single.chain(lists) {
            let catalog = Catalog::new(&moved(variable, Path::new(&value)), Family::Unknown);
            for inside in inside.split('|') {
                for around in [
                    Path::new(&folder),
                    &home().join(&folder),
                    Path::new("/home/me"),
                ] {
                    let path = around.join(inside);
                    // Only what is right for this variable, and in a folder of its own.
                    let is_own = folder == "/home/me/.ollama" && around == Path::new(&folder);
                    let (now, before) = (level(&catalog, &path), level(&usual, &path));
                    assert!(now <= before || is_own, "{variable}={folder:?}: {path:?}");
                }
            }
            for path in ["~/.ollama/models", "~/.cache/pip", "/opt/miniconda3/pkgs"] {
                assert_eq!(verdict(&catalog, path), verdict(&usual, path), "{folder:?}");
            }
        }
    }
    // It doesn't have to be readable text.
    let catalog = Catalog::new(&moved("OLLAMA_MODELS", Path::new(&bad)), Family::Unknown);
    let found = catalog.find(&Path::new(&bad).join("blobs")).unwrap();
    assert_eq!(found.entry.verdict(), Verdict::Review);
    // The folder itself can hold anything.
    for variable in VARIABLES {
        let catalog = Catalog::new(&moved(variable, Path::new("/data/x")), Family::Unknown);
        for path in ["/data/x", "/data/x/mine", "/data", "/data/x/blobs2"] {
            assert!(
                catalog.find(Path::new(path)).is_none(),
                "{variable}: {path}"
            );
        }
    }
}

#[test]
fn of_two_variables_for_one_folder_the_stricter_counts() {
    for (torch, hugging_face) in [
        ("/data/ai", "HF_HOME /data/ai"),
        ("/data/ai/hub", "HF_HOME /data/ai"),
        ("/data/hub/models--a", "HF_HUB_CACHE /data/hub"),
    ] {
        let (name, folder) = hugging_face.split_once(' ').unwrap();
        let home = Home::with_variables(home(), |variable| match variable {
            "TORCH_HOME" => Some(torch.into()),
            _ => (variable == name).then(|| folder.into()),
        });
        let catalog = Catalog::new(&home, Family::Unknown);
        let path = format!("{torch}/hub");
        assert_eq!(verdict(&catalog, &path), Verdict::Review, "{path}");
    }
}

#[test]
fn moved_mamba_pytorch_and_hugging_face_need_a_look() {
    let usual = built_in(Family::Unknown);
    for (variable, inside) in [
        ("MAMBA_ROOT_PREFIX", "pkgs"),
        ("MAMBA_ROOT_PREFIX", "envs"),
        ("TORCH_HOME", "hub"),
        ("HF_HOME", "xet"),
    ] {
        for folder in ["~/dev", "/data/a:b,c"] {
            let at = folder.replace('~', "/home/me");
            let catalog = Catalog::new(&moved(variable, Path::new(&at)), Family::Unknown);
            let found = find(&catalog, &format!("{folder}/{inside}/a"));
            assert_eq!(found.entry.verdict(), Verdict::Review, "{folder}");
            assert!(
                found
                    .entry
                    .condition
                    .as_ref()
                    .unwrap()
                    .contains("a setting chose")
            );
        }
        // The usual rule holds for a usual place.
        for folder in [
            "~/.local/share/mamba",
            "~/micromamba",
            "~/miniforge3",
            "~/.cache/torch",
            "~/.cache/huggingface",
        ] {
            let at = folder.replace('~', "/home/me");
            let catalog = Catalog::new(&moved(variable, Path::new(&at)), Family::Unknown);
            let path = PathBuf::from(at).join(inside);
            if let Some(known) = usual.find(&path) {
                assert_eq!(catalog.find(&path).unwrap().entry, known.entry, "{path:?}");
            }
        }
    }
}

#[test]
fn of_a_list_only_folders_named_by_conda_count_and_they_need_a_look() {
    for (variable, between, name) in [
        ("CONDA_PKGS_DIRS", ',', "pkgs"),
        ("CONDA_ENVS_PATH", ':', "envs"),
        ("CONDA_ENVS_DIRS", ':', "envs"),
    ] {
        let bad = [b"/data/\xff/", name.as_bytes()].concat();
        let list = "/a/N| /b/N/ |/home/me/N|/data/mine|/a/N2|/a/x.N|/home/me/my-N||N|/home/me/miniconda3/N"
            .replace('N', name)
            .replace('|', &between.to_string());
        let list = [list.as_bytes(), &[between as u8], &bad].concat();
        let home = Home::with_variables(home(), |asked| match asked {
            // Two variables for one folder.
            "MAMBA_ROOT_PREFIX" => Some("/a".into()),
            "CONDA_ENVS_PATH" | "CONDA_ENVS_DIRS" if name == "envs" => {
                Some(OsStr::from_bytes(&list).into())
            }
            _ => (asked == variable).then(|| OsStr::from_bytes(&list).into()),
        });
        let catalog = Catalog::new(&home, Family::Unknown);
        let folders = ["/a", "/b", "/home/me"].map(|around| Path::new(around).join(name));
        for folder in folders
            .iter()
            .map(|f| &**f)
            .chain([Path::new(OsStr::from_bytes(&bad))])
        {
            let found = catalog.find(&folder.join("a")).unwrap();
            assert_eq!(found.entry.verdict(), Verdict::Review, "{folder:?}");
            assert!(
                found
                    .entry
                    .condition
                    .as_ref()
                    .unwrap()
                    .contains("a setting chose")
            );
            assert_eq!(found.folder, folder);
        }
        for other in ["/data/mine", "/a/N2", "/a/x.N", "/home/me/my-N", "/a/other"] {
            let other = other.replace('N', name);
            assert!(catalog.find(Path::new(&other)).is_none(), "{other}");
        }
        // The usual rule holds for a usual place.
        let path = format!("~/miniconda3/{name}");
        let usual = built_in(Family::Unknown);
        assert_eq!(
            find(&catalog, &path).entry.name,
            find(&usual, &path).entry.name
        );
    }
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
        let is_exception = [OLLAMA, PODMAN].contains(&&*path) || path.starts_with("/opt/");
        assert_eq!(is_inside, is_exception, "{path}");
    }
    assert_eq!(verdict(&catalog, &format!("{OLLAMA}/x")), Verdict::Review);
    for path in [
        "/usr/share/ollama/.ollama",
        "/usr/share/ollama/.ollama/models2",
        "/opt/miniconda3",
        "/opt/miniconda3/bin",
        "/opt/miniconda3/envs/a",
        "/opt/other/pkgs",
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
