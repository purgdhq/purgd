use std::cmp::Reverse;
use std::collections::{BTreeSet, HashSet};
use std::env;
use std::error::Error;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{self, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use clap::{Parser, Subcommand};
use purgd_core::assess::{Finding, assess};
use purgd_core::catalog::{Catalog, Verdict};
use purgd_core::clean::{Step, apply, plan};
use purgd_core::platform::{Distro, Home, MountKind, OpenFiles, PlatformError, current_mounts};
use purgd_core::store::Store;
use purgd_core::trash::Trash;
use purgd_core::walker::{Scan, Walk, user_homes};

#[derive(Parser)]
#[command(version, about, arg_required_else_help = true)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what purgd sees, for troubleshooting
    #[command(hide = true, subcommand)]
    Debug(Debug),
}

#[derive(Subcommand)]
enum Debug {
    /// Show the distro, mounted filesystems and open files
    Platform,
    /// Measure a folder, or the whole system
    Walk { path: Option<PathBuf> },
    /// Measure the whole system and save the result
    Store,
    /// Measure the whole system and show what may be cleaned
    Assess,
    /// Check the user's rules, and show what purgd knows about paths
    Rules {
        /// Read rules from this file instead
        #[arg(long)]
        rules: Option<PathBuf>,
        paths: Vec<PathBuf>,
    },
    /// Try cleaning in the temp folder
    Clean {
        /// Only show the plan
        #[arg(long)]
        dry_run: bool,
        /// Also clean what needs a look first
        #[arg(long)]
        review: bool,
        /// Also accept paths inside this folder
        #[arg(long)]
        allow: Option<PathBuf>,
        #[arg(required = true)]
        paths: Vec<PathBuf>,
    },
    /// Try the Trash
    #[command(subcommand)]
    Trash(DebugTrash),
}

#[derive(Subcommand)]
enum DebugTrash {
    /// Show what is in the Trash
    List,
    /// Move something in the temp folder to the Trash
    Put {
        path: PathBuf,
        /// Also accept paths inside this folder
        #[arg(long)]
        allow: Option<PathBuf>,
    },
    /// Move something back to where it was
    Restore { name: OsString },
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Debug(Debug::Platform) => debug_platform(),
        Command::Debug(Debug::Walk { path }) => debug_walk(path),
        Command::Debug(Debug::Store) => debug_store(),
        Command::Debug(Debug::Assess) => debug_assess(),
        Command::Debug(Debug::Rules { rules, paths }) => debug_rules(rules, &paths),
        Command::Debug(Debug::Clean {
            dry_run,
            review,
            allow,
            paths,
        }) => debug_clean(dry_run, review, allow, &paths),
        Command::Debug(Debug::Trash(command)) => debug_trash(command),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn debug_platform() -> Result<(), Box<dyn Error>> {
    let distro = Distro::current()?;
    println!("Distro: {} ({:?})", distro.pretty_name, distro.family);

    println!("\nMounts:");
    for mount in current_mounts()? {
        print!(
            "  {:<10} {:<16} {}",
            format!("{:?}", mount.kind),
            mount.fs_type,
            mount.mount_point.display()
        );
        match mount.duplicate_of {
            Some(original) => println!("  (same files as {})", original.display()),
            None => println!(),
        }
    }

    let open = OpenFiles::current()?;
    println!("\nFiles in use:");
    println!("  {} files and folders", open.in_use.len());
    let sizes: Vec<u64> = open.deleted.values().filter_map(|file| file.size).collect();
    println!(
        "  {} deleted but still in use ({} bytes, plus {} files of unknown size)",
        open.deleted.len(),
        sizes.iter().sum::<u64>(),
        open.deleted.len() - sizes.len()
    );
    println!(
        "  {} programs read in full, {} not",
        open.read, open.incomplete
    );
    Ok(())
}

fn debug_rules(rules: Option<PathBuf>, paths: &[PathBuf]) -> Result<(), Box<dyn Error>> {
    let home = Home::current().ok_or("Can't find your home folder. Set HOME and try again.")?;
    let rules = rules.unwrap_or_else(|| home.config().join("purgd/rules.toml"));
    let mut catalog = Catalog::new(&home, Distro::current()?.family);
    catalog.load_rules(&rules);
    match catalog.rules_error() {
        Some(error) => println!("Rules: {error}"),
        None if rules.exists() => println!("Rules: {} is fine", rules.display()),
        None => println!("Rules: none, there is no {}", rules.display()),
    }
    for path in paths {
        let path = path::absolute(path)?;
        println!("\n{}", path.display());
        let Some(found) = catalog.find(&path) else {
            println!("  Not known, so never offered for cleaning");
            continue;
        };
        let (entry, verdict) = (found.entry, found.entry.verdict());
        let source = if found.is_user_rule {
            "your rule"
        } else {
            "built in"
        };
        let by = if verdict == Verdict::Protected {
            "protected by"
        } else {
            "from"
        };
        println!("  {verdict:?}, {by} {:?} ({source})", entry.name);
        println!("  Folder: {}", found.folder.display());
        println!("  What it is: {}", entry.what);
        println!("  If removed: {}", entry.if_removed);
        if let Some(condition) = &entry.condition {
            println!("  Condition: {condition}");
        }
        if let Some(command) = &entry.tool_command {
            println!("  Clean it yourself with: {command}");
        }
        if found.user_override {
            println!("  Your rule calls this safe, but purgd doesn't");
        }
        if found.holds_protected && verdict != Verdict::Protected {
            println!("  Something inside is protected");
        }
    }
    Ok(())
}

fn debug_assess() -> Result<(), Box<dyn Error>> {
    let home = Home::current().ok_or("Can't find your home folder. Set HOME and try again.")?;
    let mut catalog = Catalog::new(&home, Distro::current()?.family);
    catalog.load_rules(&home.config().join("purgd/rules.toml"));
    if let Some(error) = catalog.rules_error() {
        println!("Rules: {error}");
    }
    let scan = walk(None)?;
    let start = Instant::now();
    let open = OpenFiles::current()?;
    let read = start.elapsed();
    let assessment = assess(&scan, &catalog, &open);
    println!(
        "\rOpen files: {read:.2?}, assessment: {:.2?}",
        start.elapsed() - read
    );

    let findings = &assessment.findings;
    let mut largest: Vec<_> = findings.iter().enumerate().collect();
    largest.sort_by_key(|(_, finding)| Reverse(finding.freed));
    for verdict in [
        Verdict::Safe,
        Verdict::SafeIf,
        Verdict::Review,
        Verdict::Keep,
        Verdict::Protected,
    ] {
        let group = largest.iter().filter(|(_, f)| f.verdict == verdict);
        let group: Vec<_> = group.collect();
        let bytes = assessment.freed(group.iter().map(|(i, _)| *i));
        println!("\n{verdict:?}: {} findings, {bytes} bytes", group.len());
        // An unknown size can be a large one.
        let shown = |(place, (_, finding)): &(usize, &&(usize, &Finding))| {
            *place < 15 || finding.size_incomplete
        };
        for (_, (i, finding)) in group.iter().enumerate().filter(shown) {
            let idle = (scan.finished - finding.newest) / (24 * 60 * 60);
            let (path, name) = (finding.path.display(), &finding.entry.name);
            println!("  {:>15}  {path}", finding.freed);
            if finding.shared > 0 {
                let others = assessment.shared_with(*i);
                let name = |other: &Option<usize>| match other {
                    Some(other) => findings[*other].path.display().to_string(),
                    None => "other folders".to_owned(),
                };
                let mut names: Vec<_> = others.iter().take(3).map(name).collect();
                if others.len() > 3 {
                    names.push(format!("{} more", others.len() - 3));
                }
                let names = names.join(", ");
                println!(
                    "{:19}{} bytes are shared with {names} and stay",
                    "", finding.shared
                );
            }
            if finding.size_incomplete {
                println!("{:19}size unknown (needs root)", "");
            }
            println!(
                "{:19}{name} ({:?}), idle for {idle} days",
                "", finding.source
            );
            let condition = finding
                .entry
                .condition
                .iter()
                .filter(|_| finding.clean.is_some());
            for text in condition.chain(&finding.reason) {
                println!("{:19}{text}", "");
            }
            if !finding.in_use.is_empty() {
                println!("{:19}In use by {:?}", "", finding.in_use);
            }
        }
    }
    println!("\n{} findings", findings.len());
    if open.incomplete > 0 {
        println!("{} programs could not be checked", open.incomplete);
    }
    Ok(())
}

/// These commands are for trying things, so they don't touch anything else.
fn check_allowed(path: &Path, allow: Option<PathBuf>) -> Result<(), &'static str> {
    let mut allowed = [Some(env::temp_dir()), allow].into_iter().flatten();
    if allowed.any(|folder| path.starts_with(folder)) {
        return Ok(());
    }
    Err("Only for the temp folder. Use --allow for another one.")
}

fn debug_clean(
    dry_run: bool,
    review: bool,
    allow: Option<PathBuf>,
    paths: &[PathBuf],
) -> Result<(), Box<dyn Error>> {
    for path in paths {
        check_allowed(path, allow.clone())?;
    }
    let home = Home::current().ok_or("Can't find your home folder. Set HOME and try again.")?;
    let mut catalog = Catalog::new(&home, Distro::current()?.family);
    catalog.load_rules(&home.config().join("purgd/rules.toml"));
    let scan = walk(Some(home.path.clone()))?;
    let assessment = assess(&scan, &catalog, &OpenFiles::current()?);
    let mut selection = HashSet::new();
    for path in paths {
        let found = assessment.findings.iter().position(|f| f.path == *path);
        selection.insert(found.ok_or_else(|| format!("Nothing known at {}.", path.display()))?);
    }
    let confirmed = if review {
        selection.clone()
    } else {
        HashSet::new()
    };
    let plan = plan(&assessment, &catalog, &selection, &confirmed);
    println!();
    for item in &plan.items {
        println!("{:>15}  {}", item.bytes, item.path.display());
        println!("{:17}{:?}", "", item.step);
        if let Some(condition) = &item.entry.condition {
            println!("{:17}{condition}", "");
        }
    }
    let ready = plan.items.iter().filter(|item| item.step == Step::Ready);
    let ready = ready.count();
    if plan.may_free_more {
        println!("Some of this shares space with other files; more may be freed.");
    }
    if !plan.unchecked.is_empty() {
        let names = Vec::from_iter(plan.unchecked.iter().map(String::as_str));
        println!("Not checked whether these use it: {}.", names.join(", "));
    }
    if dry_run || ready == 0 {
        println!("{ready} items ready, {} bytes", plan.bytes);
        return Ok(());
    }
    print!(
        "Move {ready} items ({} bytes) to the Trash? [y/N] ",
        plan.bytes
    );
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if answer.trim() != "y" {
        return Ok(());
    }
    let mounts = current_mounts()?;
    let store = Store::open(&Store::default_path()?, &mounts)?;
    let trash = Trash::new(&home, &mounts);
    apply(&plan, &catalog, &trash, &store, &mut |item, result| {
        let path = item.path.display();
        match result {
            Ok(action) => println!("Moved {} bytes: {path}", action.bytes),
            Err(error) => println!("Stays: {path}. {error}"),
        }
    });
    Ok(())
}

fn debug_trash(command: DebugTrash) -> Result<(), Box<dyn Error>> {
    let home = Home::current().ok_or("Can't find your home folder. Set HOME and try again.")?;
    let mounts = current_mounts()?;
    let store = Store::open(&Store::default_path()?, &mounts)?;
    let trash = Trash::new(&home, &mounts);
    match command {
        DebugTrash::List => {
            for item in trash.list()? {
                let (name, bytes) = (item.name.display(), item.bytes);
                let deleted = item.deleted.as_deref().unwrap_or("unknown time");
                match (&item.original, item.id) {
                    (Some(path), Some(_)) => {
                        println!("{bytes:>15}  {deleted}  {name}, was {}", path.display());
                    }
                    (_, None) => println!("{:>15}  {name}: its files are gone", ""),
                    (None, _) => println!("{bytes:>15}  {name}: nobody knows where it was"),
                }
            }
        }
        DebugTrash::Put { path, allow } => {
            let path = path::absolute(path)?;
            check_allowed(&path, allow)?;
            let meta = fs::symlink_metadata(&path)?;
            let moved = trash.trash(&store, &path, (meta.dev(), meta.ino()))?;
            let name = moved.name.unwrap_or_default();
            println!("Moved {} bytes, as {}", moved.bytes, name.display());
        }
        DebugTrash::Restore { name } => {
            let items = trash.list()?;
            let found: Vec<_> = items.iter().filter(|item| item.name == name).collect();
            let [item] = found[..] else {
                return Err(format!("{} items have this name.", found.len()).into());
            };
            trash.restore(&store, item)?;
        }
    }
    Ok(())
}

/// Walks a folder, or all roots.
fn walk(path: Option<PathBuf>) -> Result<Scan, PlatformError> {
    let mounts = current_mounts()?;
    let roots = match path {
        Some(path) => vec![path.canonicalize().unwrap_or(path)],
        // A set, as mounts can be stacked on one mount point.
        None => BTreeSet::from_iter(
            mounts
                .iter()
                .filter(|m| m.kind == MountKind::Root && m.duplicate_of.is_none())
                .map(|m| m.mount_point.clone()),
        )
        .into_iter()
        .collect(),
    };
    let scan = Walk {
        roots: &roots,
        mounts: &mounts,
        homes: &user_homes(&mounts),
        stop: &AtomicBool::new(false),
        progress: &|totals| eprint!("\r{} files", totals.files),
    }
    .run();
    Ok(scan)
}

fn debug_store() -> Result<(), Box<dyn Error>> {
    let path = Store::default_path()?;
    let mut store = Store::open(&path, &current_mounts()?)?;
    let scan = walk(None)?;
    let start = Instant::now();
    let saved = store.save(&scan)?;
    println!("\rSaved in {:.2?}", start.elapsed());
    if let Err(error) = saved.pruned {
        println!("Old scans could not be removed: {error}");
    }
    let size = fs::metadata(&path)?.len();
    println!("{}: {size} bytes", path.display());
    let latest = store.latest()?.ok_or("There is no finished scan.")?;
    println!("Scan {latest}: {:#?}", store.summary(latest)?);

    let roots = store.children(latest, None)?;
    let (top, _) = roots
        .iter()
        .find(|(_, root)| *root.name == *"/")
        .ok_or("/ was not scanned.")?;
    println!("Largest folders in /:");
    for (i, folder) in store.children(latest, Some(*top))?.iter().take(10) {
        println!(
            "  {:>15}  {}",
            folder.totals.disk,
            store.path(latest, *i)?.display()
        );
    }
    Ok(())
}

fn debug_walk(path: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let start = Instant::now();
    let scan = walk(path)?;
    let time = start.elapsed();
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let memory = status.lines().find_map(|line| line.strip_prefix("VmHWM:"));

    println!(
        "\rTime: {time:.2?}, peak memory: {}",
        memory.unwrap_or("?").trim()
    );
    for (root, folder) in (0..).zip(&scan.folders).filter(|(_, f)| f.parent.is_none()) {
        let totals = folder.totals;
        println!(
            "{}: {} bytes on disk, {} apparent, {} files",
            scan.path(root).display(),
            totals.disk,
            totals.apparent,
            totals.files
        );
    }
    println!(
        "{} folders, {} large files, {} projects, {} unreadable, {} unreadable in sensitive folders",
        scan.folders.len(),
        scan.large_files.len(),
        scan.projects.len(),
        scan.unreadable.len(),
        scan.unreadable_sensitive
    );
    println!("\nLargest folders:");
    let mut largest: Vec<_> = (0..).zip(&scan.folders).collect();
    largest.sort_by_key(|(_, folder)| Reverse(folder.totals.disk));
    for (i, folder) in largest.iter().take(10) {
        println!("  {:>15}  {}", folder.totals.disk, scan.path(*i).display());
    }
    println!("\nNot entered:");
    for boundary in &scan.boundaries {
        println!("  {}", boundary.display());
    }
    println!("\nBtrfs subvolumes that are not mounted, so not counted:");
    for subvolume in &scan.subvolumes {
        println!("  {}", subvolume.display());
    }
    Ok(())
}
