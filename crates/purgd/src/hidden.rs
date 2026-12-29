use purgd_core::engine::{Engine, Report, quote};
use purgd_core::hidden::{Disk, Hidden};
use serde_json::json;

use crate::Outcome;
use crate::explain::{fact, head, more, section, stays_row};
use crate::scan::{SMALL, last_scan};
use crate::screen::{FEW, Line, Screen, dim, next, plain};
use crate::text::{count, names, size};

/// The part of `purgd explain`, if it is worth showing.
pub fn part(report: &Report, screen: &Screen) -> Vec<Line> {
    let hidden = report.hidden;
    let row = |bytes: String, name: &str, note: String| stays_row(bytes, name, note, screen);
    let mut rows = Vec::new();
    for disk in &hidden.disks {
        let place = match hidden.disks.len() {
            1 => None,
            _ => disk.places.first().map(|place| format!("on {place}")),
        };
        let note = |text: Option<String>| {
            let texts: Vec<_> = place.clone().into_iter().chain(text).collect();
            texts.join(", ")
        };
        if disk.is_worth_showing() {
            let rest = disk.not_visible_bytes.filter(|rest| *rest >= SMALL);
            if let Some(rest) = rest {
                rows.extend(row(size(rest), "Only root can look", note(refused(disk))));
            }
            if disk.deleted_bytes >= SMALL {
                let programs = note(Some(names(&disk.programs, FEW, ", ")));
                rows.extend(row(
                    size(disk.deleted_bytes),
                    "Deleted, still open",
                    programs,
                ));
            }
            for swap in disk.swap_files.iter().filter(|swap| !swap.is_scanned) {
                let path = note(Some(swap.path.clone()));
                rows.extend(row(size(swap.bytes), "Swap file", path));
            }
        }
        if disk.has_little_left() {
            let kept = size(disk.kept_free_bytes);
            rows.extend(row(
                kept,
                "Kept free",
                note(Some("only for root".to_owned())),
            ));
        }
    }
    if rows.is_empty() {
        return rows;
    }
    let is_btrfs = hidden.disks.iter().any(|disk| disk.fs_type == "btrfs");
    if is_btrfs && hidden.snapshots.iter().any(needs_root) {
        let note = "size unknown without root".to_owned();
        rows.extend(row(String::new(), "Snapshots", note));
    }
    let title = section("Hidden", "In no file that purgd can see.");
    [vec![title], rows].concat()
}

pub fn explain(engine: &Engine, screen: &mut Screen) -> Outcome {
    let found = last_scan(engine, screen, None, false)?;
    let hidden = found.report().hidden;
    if screen.options.json {
        screen.json(&json!(hidden));
        return Ok(true);
    }
    // Always at least one, so that there is an answer.
    let is_shown = |(i, disk): (usize, &Disk)| {
        let is_unknown = disk.not_visible_bytes.is_none();
        let is_worth = disk.is_worth_showing() || disk.has_little_left() || is_unknown;
        i == 0 || is_worth || screen.options.verbose
    };
    let disks = hidden.disks.iter().enumerate();
    let (shown, others): (Vec<_>, Vec<_>) = disks.partition(|disk| is_shown(*disk));
    let shown: Vec<_> = shown.into_iter().map(|(_, disk)| disk).collect();
    let state = dim("●  System");
    let parts = match screen.options.verbose {
        true => {
            let total = hidden.disks.iter().map(Disk::hidden_bytes).sum();
            let mut parts = vec![vec![head("Hidden space", state, total, screen)]];
            parts.extend(shown.iter().map(|disk| about(disk)));
            let others = others.into_iter().map(|(_, disk)| &*disk.places[0]);
            parts.push(general(hidden, others.collect()));
            parts
        }
        false => {
            let rest = hidden
                .disks
                .iter()
                .filter_map(|disk| disk.not_visible_bytes);
            let head = head("Hidden space", state, rest.sum(), screen);
            vec![vec![head], in_short(hidden)]
        }
    };
    let lines = screen.page(&parts);
    screen.print_all(lines);

    // These go into a command that people paste.
    let folders = shown.iter().flat_map(|disk| &disk.need_root);
    let folders = folders.filter(|path| quote(path) == **path).take(3);
    let folders: Vec<_> = folders.map(String::as_str).collect();
    if hidden.disks.is_empty() {
        screen.end([plain(
            "   purgd can't tell what is hidden on this filesystem.",
        )]);
    } else if !folders.is_empty() {
        let command = format!("sudo du -xsh {}", folders.join(" "));
        // People should know that before they run it as root.
        let title = next("Want the sizes of these folders? The command only reads.");
        screen.advise(title, &command);
    } else if let Some(snapshots) = hidden.snapshots.first() {
        screen.advise(next("Want to see the snapshots?"), &snapshots.command);
    } else if shown.iter().any(|disk| disk.is_worth_showing()) {
        screen.end([plain("   That is all purgd can see.")]);
    } else {
        screen.end([plain("   Everything adds up.")]);
    }
    Ok(true)
}

/// All disks together.
fn in_short(hidden: &Hidden) -> Vec<Line> {
    let disks = || hidden.disks.iter();
    let what = "Space in use that is in no file purgd can see.";
    let mut lines = vec![fact("What it is", what.to_owned())];
    if let Some(place) = disks().find_map(|disk| disk.need_root.first()) {
        let folders = count(disks().map(Disk::need_root).sum(), "folder");
        let text = format!("{folders} only open for root, such as {place}.");
        lines.push(fact("Why", text));
    }
    let deleted: u64 = disks().map(|disk| disk.deleted_bytes).sum();
    if deleted > 0 {
        let programs: Vec<_> = disks().flat_map(|disk| disk.programs.clone()).collect();
        let restart = if programs.len() == 1 {
            "restarts"
        } else {
            "restart"
        };
        let programs = names(&programs, FEW, " and ");
        let text = format!(
            "{} in deleted files is free again when {programs} {restart}.",
            size(deleted)
        );
        lines.push(fact("Deleted", text));
    }
    for swap in disks().flat_map(|disk| &disk.swap_files) {
        if !swap.is_scanned {
            let text = format!("{}, {}.", swap.path, size(swap.bytes));
            lines.push(fact("Swap file", text));
        }
    }
    let kept = disks().filter(|disk| disk.has_little_left());
    for disk in kept {
        lines.push(fact(
            "Kept free",
            format!("{}, only for root.", size(disk.kept_free_bytes)),
        ));
    }
    for snapshots in &hidden.snapshots {
        lines.push(fact("Snapshots", snapshots.about.clone()));
    }
    lines.push(fact("Each disk", "To see it: -v".to_owned()));
    lines
}

fn about(disk: &Disk) -> Vec<Line> {
    let places = names(&disk.places, FEW, " and ");
    let mut seen = size(disk.scanned_bytes);
    for swap in disk.swap_files.iter().filter(|swap| swap.is_scanned) {
        let (path, bytes) = (&swap.path, size(swap.bytes));
        seen += &format!(", with the swap file {path}, {bytes}");
    }
    let mut lines = vec![
        fact("Where", format!("{places}, {}", disk.fs_type)),
        fact("Used", size(disk.used_bytes)),
        fact("In the scan", seen),
    ];
    if disk.deleted_bytes > 0 {
        let (bytes, programs) = (
            size(disk.deleted_bytes),
            names(&disk.programs, FEW, " and "),
        );
        lines.push(fact(
            "Deleted",
            format!("{bytes}, still open in {programs}"),
        ));
        let them = if disk.programs.len() == 1 {
            "it"
        } else {
            "them"
        };
        lines.push(more(format!("Restarting {them} frees this space.")));
    }
    for swap in disk.swap_files.iter().filter(|swap| !swap.is_scanned) {
        let (path, bytes) = (&swap.path, size(swap.bytes));
        let text = format!("{bytes}, {path}. The scan couldn't see it.");
        lines.push(fact("Swap file", text));
    }
    let Some(rest) = disk.not_visible_bytes else {
        let text = "Unknown. The scan saw more than is used, as copies can share space and \
            files can be compressed.";
        lines.push(fact("Not visible", text.to_owned()));
        return with_kept(lines, disk);
    };
    lines.push(fact("Not visible", size(rest)));
    if let Some(folders) = refused(disk) {
        let shown = names(&disk.need_root, FEW, ", ");
        let text = match disk.need_root.len() {
            0 => format!("{folders}."),
            _ => format!("{folders}: {shown}."),
        };
        lines.push(more(text));
    }
    if disk.is_partly_mounted {
        lines.push(more("Only a part of this disk is mounted.".to_owned()));
    }
    if matches!(&*disk.fs_type, "btrfs" | "xfs" | "bcachefs" | "f2fs") {
        lines.push(more(format!(
            "{} needs some of this space for itself.",
            disk.fs_type
        )));
    }
    if disk.is_worth_showing() {
        let text = "Files can also be below a folder where another disk is mounted.";
        lines.push(more(text.to_owned()));
    }
    with_kept(lines, disk)
}

fn with_kept(mut lines: Vec<Line>, disk: &Disk) -> Vec<Line> {
    if disk.kept_free_bytes > 0 {
        let kept = size(disk.kept_free_bytes);
        let text = "for root and the system. It counts as free, but only they can use it.";
        lines.push(fact("Kept free", format!("{kept}, {text}")));
    }
    lines
}

/// What isn't about one disk.
fn general(hidden: &Hidden, others: Vec<&str>) -> Vec<Line> {
    let mut lines = Vec::new();
    for snapshots in &hidden.snapshots {
        let (about, command) = (&snapshots.about, &snapshots.command);
        let text = format!("{about} To see them: {command}");
        lines.push(fact("Snapshots", text));
    }
    for swap in &hidden.other_swap {
        let place = match swap.is_memory {
            true => "is in memory and takes nothing from a disk.",
            false => "is a partition of its own and takes nothing from these.",
        };
        lines.push(fact("Swap", format!("{} {place}", swap.path)));
    }
    if hidden.unchecked_programs > 0 {
        let programs = count(hidden.unchecked_programs, "program");
        let text = format!("{programs} can hold deleted files too. Linux keeps them private.");
        lines.push(fact("Not checked", text));
    }
    if !others.is_empty() {
        let text = format!("{} hide little. To see them: -v", others.join(", "));
        lines.push(fact("Others", text));
    }
    lines
}

fn refused(disk: &Disk) -> Option<String> {
    match disk.need_root() {
        0 => None,
        1 => Some("1 folder needs root".to_owned()),
        many => Some(format!("{many} folders need root")),
    }
}

fn needs_root(snapshots: &purgd_core::hidden::Snapshots) -> bool {
    snapshots.command.starts_with("sudo ")
}
