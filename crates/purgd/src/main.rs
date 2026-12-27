use std::process::ExitCode;

use clap::{Parser, Subcommand};
use purgd_core::platform::{Distro, MountKind, OpenFiles, PlatformError, current_mounts};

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
}

fn main() -> ExitCode {
    let result = match Cli::parse().command {
        Command::Debug(Debug::Platform) => debug_platform(),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn debug_platform() -> Result<(), PlatformError> {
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
        if mount.kind == MountKind::Root && !mount.disks_known {
            print!("  (disk unknown)");
        }
        match mount.duplicate_of {
            Some(original) => println!("  (same files as {})", original.display()),
            None => println!(),
        }
    }

    let open = OpenFiles::current()?;
    println!("\nFiles in use:");
    println!("  {} files", open.files.len());
    println!("  {} working folders", open.working_folders.len());
    println!("  {} files and folders by identity", open.by_id.len());
    let sizes: Vec<u64> = open.deleted.iter().filter_map(|file| file.size).collect();
    println!(
        "  {} deleted but still in use ({} bytes, plus {} files of unknown size)",
        open.deleted.len(),
        sizes.iter().sum::<u64>(),
        open.deleted.len() - sizes.len()
    );
    println!(
        "  {} programs read, {} not readable, {} in another mount namespace not identified",
        open.read, open.unreadable, open.other_namespace
    );
    Ok(())
}
