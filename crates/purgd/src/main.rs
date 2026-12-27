use std::process::ExitCode;

use clap::{Parser, Subcommand};
use purgd_core::platform::{Distro, OpenFiles, PlatformError, current_mounts};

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
        match mount.duplicate_of {
            Some(original) => println!("  (same files as {})", original.display()),
            None => println!(),
        }
    }

    let open = OpenFiles::current()?;
    println!("\nOpen files:");
    println!("  {} files", open.files.len());
    println!("  {} working folders", open.working_folders.len());
    println!(
        "  {} deleted but still open ({} bytes)",
        open.deleted.len(),
        open.deleted.iter().map(|file| file.size).sum::<u64>()
    );
    println!(
        "  {} programs read, {} not readable",
        open.read, open.unreadable
    );
    Ok(())
}
