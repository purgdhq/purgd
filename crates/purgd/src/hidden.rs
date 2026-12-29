use purgd_core::engine::{Engine, Report};
use purgd_core::hidden::{Disk, Hidden};
use serde_json::json;

use crate::Outcome;
use crate::explain::{fact, head};
use crate::scan::{SMALL, look};
use crate::screen::{Line, Screen, count, dim, label, look_first, next, plain, quote, size};
use crate::steps::keep;

/// The part of `purgd scan`, if it is worth showing.
pub fn part(report: &Report, screen: &Screen) -> Vec<Line> {
    let hidden = report.hidden;
    let row = |bytes: String, name: &str, note: String| {
        let line = vec![
            plain(bytes).right(8),
            plain("  "),
            plain(name).tab(screen.name(10)),
        ];
        screen.beside(line, 10, dim(note))
    };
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
                rows.extend(row(size(rest), "Not visible to purgd", note(refused(disk))));
            }
            if disk.deleted_bytes >= SMALL {
                let programs = note(Some(few(&disk.programs, ", ")));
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
    let about = "  In no file that purgd can see.";
    let more = "To see more: purgd explain hidden";
    let title = vec![label("Hidden space"), dim(about)];
    let more = vec![plain(" ".repeat(10)), dim(more)];
    [vec![title], rows, vec![more]].concat()
}

pub fn explain(engine: &Engine, screen: &mut Screen) -> Outcome {
    let (found, _) = look(engine, screen)?;
    keep(screen);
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
    let total = hidden.disks.iter().map(Disk::hidden_bytes).sum();
    let mut parts = vec![vec![head("Hidden space", dim("●  System"), total, screen)]];
    parts.extend(shown.iter().map(|disk| about(disk)));
    let others = others.into_iter().map(|(_, disk)| &*disk.places[0]);
    parts.push(general(hidden, others.collect()));
    screen.show(&parts);

    // These go into a command that people paste.
    let folders = shown.iter().flat_map(|disk| &disk.need_root);
    let folders = folders.filter(|path| quote(path) == **path).take(3);
    let folders: Vec<_> = folders.map(String::as_str).collect();
    if hidden.disks.is_empty() {
        screen.suggest_scan("purgd can't tell on this filesystem.");
    } else if !folders.is_empty() {
        let command = format!("sudo du -xsh {}", folders.join(" "));
        let title = next("Want to see how large they are?");
        screen.advise(title, &command, "It only reads. Run it yourself.");
    } else if let Some(snapshots) = hidden.snapshots.first() {
        let title = next("Want to see the snapshots?");
        screen.advise(title, &snapshots.command, "Run it yourself.");
    } else if shown.iter().any(|disk| disk.is_worth_showing()) {
        let title = look_first("That is all purgd can see.");
        screen.advise(title, "purgd scan", "See what can go.");
    } else {
        screen.suggest_scan("Everything adds up.");
    }
    Ok(true)
}

fn about(disk: &Disk) -> Vec<Line> {
    let places = few(&disk.places, " and ");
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
    let more = |text: String| vec![dim("").left(17), dim(text)];
    if disk.deleted_bytes > 0 {
        let (bytes, programs) = (size(disk.deleted_bytes), few(&disk.programs, " and "));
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
        let shown = few(&disk.need_root, ", ");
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
            "{} needs some of it for itself.",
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

/// Such as `firefox, code, 2 more`.
fn few(names: &[String], and: &str) -> String {
    let mut texts: Vec<_> = names.iter().take(3).cloned().collect();
    if names.len() > 3 {
        texts.push(format!("{} more", names.len() - 3));
        return texts.join(", ");
    }
    let last = texts.pop().unwrap_or_default();
    match texts.is_empty() {
        true => last,
        false => format!("{}{and}{last}", texts.join(", ")),
    }
}
