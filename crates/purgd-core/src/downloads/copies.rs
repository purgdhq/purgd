//! Downloads that are in Documents, Pictures or Videos too, or twice in Downloads. A scan only
//! reads parts of them, which is enough to ask. Nothing is called the same before every byte was
//! compared.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};

use super::{Download, Search, is_synced, is_unfinished};
use crate::assess::{About, Finding};
use crate::catalog::Catalog;
use crate::clean::shares_all;
use crate::failure::Failure;
use crate::platform::{FileId, FileState, id_of};
use crate::walker::Scan;

/// Smaller ones aren't worth a question.
const SMALLEST: u64 = 1_000_000;
/// A hard disk needs up to 30 ms for each.
const MOST_FILES: usize = 1000;
const PART: usize = 4096;

#[derive(Default)]
pub(super) struct Copies {
    /// For each download, the file that it may be a copy of.
    pub found: HashMap<PathBuf, PathBuf>,
    /// Some file has the same size, but was not looked at.
    pub not_compared: BTreeSet<PathBuf>,
}

pub(super) fn find(
    search: &Search,
    downloads: &[Download],
    outer: &Finding,
    findings: &[Finding],
) -> Copies {
    let mut by_size = BySize::new();
    for download in downloads {
        let meta = &download.meta;
        if meta.len() >= SMALLEST && meta.blocks() > 0 && !is_hidden(&download.path) {
            by_size.entry(meta.len()).or_default().push(download);
        }
    }
    if by_size.is_empty() {
        return Copies::default();
    }
    let folders = folders(outer, findings, search.scan, &search.catalog.home);
    let Some(elsewhere) = same_size_in(&folders, &by_size, search) else {
        return Copies::default();
    };
    let mut copies = Copies::default();
    let mut reader = Reader {
        files_left: MOST_FILES,
        seen: HashMap::new(),
    };
    // Largest first, as those matter most.
    for (size, downloads) in by_size.iter().rev() {
        reader.seen.clear();
        let outside = elsewhere.get(size).into_iter().flatten();
        let named = by_original_name(downloads);
        for download in downloads {
            if search.stop.load(Ordering::Relaxed) {
                return Copies::default();
            }
            // One outside of Downloads is the better one to keep.
            let inside = originals(&download.path, &named);
            let others: Vec<_> = outside.clone().chain(inside).collect();
            if others.is_empty() || shares_all(&download.path, &download.meta) {
                continue;
            }
            let (same, is_complete) = reader.first_same(&download.path, &others);
            let path = download.path.clone();
            if let Some(other) = same {
                copies.found.insert(path, other.to_owned());
            } else if !is_complete {
                copies.not_compared.insert(path);
            }
        }
    }
    copies
}

type BySize<'d> = BTreeMap<u64, Vec<&'d Download>>;

/// The files in these folders that are as large as one of the downloads. `None` if stopped.
fn same_size_in(
    folders: &[Folder],
    by_size: &BySize,
    search: &Search,
) -> Option<BTreeMap<u64, Vec<PathBuf>>> {
    let Search {
        catalog,
        open,
        stop,
        ..
    } = *search;
    let is_wanted = |meta: &Metadata| {
        let same_size = by_size.get(&meta.len()).into_iter().flatten();
        let mut same_owner = same_size.filter(|download| download.meta.uid() == meta.uid());
        same_owner.next().is_some() && !open.in_use.contains_key(&id_of(meta))
    };
    let mut found: BTreeMap<u64, Vec<PathBuf>> = BTreeMap::new();
    for folder in folders {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let is_scanned = |meta: Metadata| meta.is_dir() && id_of(&meta) == folder.id;
        if !fs::symlink_metadata(&folder.path).is_ok_and(is_scanned) {
            continue;
        }
        let entries = fs::read_dir(&folder.path).into_iter().flatten().flatten();
        let files = entries.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()));
        let files = files.filter_map(|entry| Some((entry.path(), entry.metadata().ok()?)));
        let files = files.filter(|(path, meta)| {
            let is_fine = meta.is_file() && meta.dev() == folder.id.0 && is_wanted(meta);
            is_fine && !is_hidden(path) && !is_unfinished(path) && never_offers(path, catalog)
        });
        let files: Vec<_> = files.collect();
        if files.is_empty() || is_synced(&folder.path, &catalog.home) {
            continue;
        }
        for (path, meta) in files {
            found.entry(meta.len()).or_default().push(path);
        }
    }
    found.values_mut().for_each(|paths| paths.sort());
    Some(found)
}

/// Reads parts of files to compare them.
struct Reader<'p> {
    files_left: usize,
    /// Each is read only once, however many have the same size.
    seen: HashMap<&'p Path, Option<Vec<u8>>>,
}

impl<'p> Reader<'p> {
    /// `None` if it can't be read, or if there were too many before it.
    fn parts(&mut self, path: &'p Path) -> Option<Vec<u8>> {
        let read = || {
            self.files_left = self.files_left.checked_sub(1)?;
            parts(path).ok()
        };
        self.seen.entry(path).or_insert_with(read).clone()
    }

    /// The first one with the same parts, and whether all until then could be compared.
    fn first_same(&mut self, path: &'p Path, others: &[&'p PathBuf]) -> (Option<&'p Path>, bool) {
        let Some(own) = self.parts(path) else {
            return (None, false);
        };
        let mut is_complete = true;
        for other in others {
            match self.parts(other) {
                Some(parts) if parts == own => return (Some(other), is_complete),
                parts => is_complete &= parts.is_some(),
            }
        }
        (None, is_complete)
    }
}

/// By the names that a numbered one can come from.
type ByName<'d> = HashMap<String, Vec<&'d PathBuf>>;

fn by_original_name<'d>(downloads: &[&'d Download]) -> ByName<'d> {
    let mut named = ByName::new();
    for download in downloads {
        if let Some(Numbered { name, whole, .. }) = Numbered::of(&download.path) {
            if name != whole {
                named.entry(whole).or_default().push(&download.path);
            }
            named.entry(name).or_default().push(&download.path);
        }
    }
    named
}

/// The downloads that this one may be a numbered copy of, the best one to keep first.
fn originals<'d>(path: &Path, named: &ByName<'d>) -> Vec<&'d PathBuf> {
    let same_name = Numbered::of(path).and_then(|own| named.get(&own.name));
    let originals = same_name.into_iter().flatten().copied();
    let mut originals: Vec<_> = originals
        .filter(|other| is_numbered_copy(path, other))
        .collect();
    originals.sort_by_cached_key(|other| Numbered::of(other));
    originals
}

/// How a browser names a file if there is one with that name: `a (1).deb` or `a(1).deb`.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Numbered {
    /// Without the number.
    name: String,
    /// The lowest stays. `None` is the one without.
    number: Option<u16>,
    whole: String,
}

impl Numbered {
    /// `None` if the name isn't text.
    fn of(path: &Path) -> Option<Self> {
        let whole = path.file_name()?.to_str()?;
        let (name, number) = Self::split(whole).unzip();
        Some(Self {
            name: name.unwrap_or_else(|| whole.to_owned()),
            number,
            whole: whole.to_owned(),
        })
    }

    fn split(whole: &str) -> Option<(String, u16)> {
        let (start, rest) = whole.rsplit_once('(')?;
        let (digits, end) = rest.split_once(')')?;
        // Four digits are more likely a year.
        let is_number = (1..=3).contains(&digits.len())
            && digits.bytes().all(|digit| digit.is_ascii_digit())
            && !digits.starts_with('0');
        let start = start.strip_suffix(' ').unwrap_or(start);
        let is_name = !start.is_empty() && (end.is_empty() || end.starts_with('.'));
        (is_number && is_name).then_some((format!("{start}{end}"), digits.parse().ok()?))
    }
}

/// Whether both are in one folder with the same name apart from the number, and `other` is the
/// one to keep.
fn is_numbered_copy(copy: &Path, other: &Path) -> bool {
    let names = Numbered::of(copy).zip(Numbered::of(other));
    copy.parent() == other.parent()
        && names.is_some_and(|(copy, other)| {
            // `a (1) (1).deb` was made from `a (1).deb`.
            let is_first = copy.number.is_some() && copy.name == other.whole;
            is_first || copy.name == other.name && other < copy
        })
}

struct Folder {
    path: PathBuf,
    id: FileId,
}

/// Those that the scan listed in Documents, Pictures and Videos, so nothing private, behind a link
/// or on another drive.
fn folders(outer: &Finding, findings: &[Finding], scan: &Scan, home: &Path) -> Vec<Folder> {
    let tops = findings.iter().filter_map(|found| match found.about {
        Some(About::Folder(folder)) => {
            let inside = found.path.strip_prefix(home).ok()?;
            let is_fine = found.entry.is_own_files()
                && !inside.iter().any(|name| is_hidden(name.as_ref()))
                && !found.path.starts_with(&outer.path);
            is_fine.then_some(folder)
        }
        _ => None,
    });
    let tops: HashSet<_> = tops.collect();
    let projects: HashSet<_> = scan.projects.iter().map(|project| project.folder).collect();
    let mut is_in: Vec<bool> = Vec::with_capacity(scan.folders.len());
    let mut folders = Vec::new();
    for (i, folder) in (0..).zip(&scan.folders) {
        let is_inside = folder.parent.is_some_and(|parent| is_in[parent as usize]);
        let is_fine = !folder.sensitive && !projects.contains(&i) && folder.id.0 == outer.id.0;
        let is_listed = tops.contains(&i) || is_inside && !is_hidden(folder.name.as_ref().as_ref());
        is_in.push(is_listed && is_fine);
        if is_listed && is_fine {
            let (path, id) = (scan.path(i), folder.id);
            folders.push(Folder { path, id });
        }
    }
    folders
}

fn is_hidden(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default();
    name.as_encoded_bytes().starts_with(b".")
}

/// Whether purgd never offers this file itself. A rule of the user can only be stricter, and then
/// it isn't opened.
fn never_offers(path: &Path, catalog: &Catalog) -> bool {
    let found = catalog.find(path);
    found.is_some_and(|found| !found.is_user_rule && found.entry.is_own_files())
}

/// Fails if there is a symlink anywhere in the path.
fn open_in_place(path: &Path) -> io::Result<File> {
    let open = |flags: OFlags| {
        let flags = flags | OFlags::NONBLOCK | OFlags::CLOEXEC;
        openat2(CWD, path, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS)
    };
    // Not everywhere it is allowed to leave alone when it was last read.
    let file = open(OFlags::NOATIME).or_else(|_| open(OFlags::empty()))?;
    let file = File::from(file);
    match file.metadata()?.is_file() {
        true => Ok(file),
        false => Err(io::Error::other("not a file")),
    }
}

/// The start, the middle and the end.
fn parts(path: &Path) -> io::Result<Vec<u8>> {
    let file = open_in_place(path)?;
    let last = file.metadata()?.len().saturating_sub(PART as u64);
    let mut parts = vec![0; 3 * PART];
    for (part, at) in parts.chunks_mut(PART).zip([0, last / 2, last]) {
        file.read_exact_at(part, at)?;
    }
    Ok(parts)
}

/// Of the copy and of the other one.
pub(crate) fn states(copy: &Path, other: &Path) -> io::Result<[FileState; 2]> {
    let state = |path| io::Result::Ok(FileState::of(&fs::symlink_metadata(path)?));
    Ok([state(copy)?, state(other)?])
}

/// Compares every byte. Fails if they aren't the same, or if that isn't certain. `progress` gets
/// how many bytes of the copy are done.
pub(crate) fn compare(
    copy: &Path,
    other: &Path,
    catalog: &Catalog,
    stop: &AtomicBool,
    progress: &dyn Fn(u64),
) -> Result<[FileState; 2], Failure> {
    let shown = other.display();
    let fail = |text: String| Failure::new(text, "");
    let unsure = |error: io::Error| match error.kind() {
        io::ErrorKind::NotFound => fail(format!("The other one is gone: {shown}")),
        _ => fail(format!("It can't be compared with {shown}: {error}.")),
    };
    let is_download = || {
        let found = catalog.find(other);
        let is_known = found.is_some_and(|found| found.entry.is_downloads());
        is_known && is_numbered_copy(copy, other)
    };
    if !never_offers(other, catalog) && !is_download() {
        let text = format!("purgd no longer knows that the other one stays: {shown}");
        return Err(fail(text));
    }
    let before = states(copy, other).map_err(unsure)?;
    let differs = || fail(format!("It isn't the same as {shown}, so it stays."));
    let [own, kept] = &before;
    if own.id == kept.id || own.length != kept.length {
        return Err(differs());
    }
    let files = [
        open_in_place(copy).map_err(unsure)?,
        open_in_place(other).map_err(unsure)?,
    ];
    let mut buffers = [vec![0; 1 << 20], vec![0; 1 << 20]];
    let (size, mut done) = (own.length, 0);
    while done < size {
        if stop.load(Ordering::Relaxed) {
            return Err(fail("Stopped. Nothing was changed.".to_owned()));
        }
        let length = (size - done).min(1 << 20) as usize;
        for (file, buffer) in files.iter().zip(&mut buffers) {
            let buffer = &mut buffer[..length];
            file.read_exact_at(buffer, done).map_err(unsure)?;
        }
        if buffers[0][..length] != buffers[1][..length] {
            return Err(differs());
        }
        done += length as u64;
        progress(done);
    }
    match states(copy, other).map_err(unsure)? == before {
        true => Ok(before),
        false => Err(changed()),
    }
}

pub(crate) fn changed() -> Failure {
    Failure::new("One of the two files changed just now.", "")
}
