use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use clap::{Parser, Subcommand};
use purgd_core::platform::{Distro, MountKind, OpenFiles, PlatformError, current_mounts};
use purgd_core::store::Store;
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
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Debug(Debug::Platform) => debug_platform(),
        Command::Debug(Debug::Walk { path }) => debug_walk(path),
        Command::Debug(Debug::Store) => debug_store(),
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
