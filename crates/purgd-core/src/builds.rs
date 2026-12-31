//! What build tools make in projects: by the project around it, or by what only the tool writes
//! into it, which also holds after the project moved away.

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsStr;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use serde::Deserialize;

use crate::catalog::{BUILT_IN, Catalog, Entry, is_like};
use crate::clean::open_quietly;
use crate::leftovers::versions::ENVIRONMENT;
use crate::platform::is_hidden;
use crate::unknown::is_of_app;

/// These make a folder a project too, but purgd knows no build output for them.
const OTHER_MARKERS: [&str; 4] = [".git", "go.mod", "requirements.txt", "setup.py"];

const CACHE_TAG: &str = "CACHEDIR.TAG";

/// See <https://bford.info/cachedir/>.
const SIGNATURE: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// What a tool makes in a project that has one of the `markers`. `.` is the folder that has it.
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct Build {
    pub markers: Vec<String>,
    folders: Vec<String>,
    proofs: Vec<Proof>,
    pub entry: Entry,
}

/// Something that only the tool writes into what it makes.
#[derive(Deserialize)]
#[serde(from = "String")]
struct Proof {
    /// Without one it counts in every folder.
    folder: Option<String>,
    file: String,
}

struct Marks {
    markers: BTreeSet<&'static str>,
    /// By their file.
    proofs: HashMap<&'static str, Vec<&'static Proof>>,
}

static MARKS: LazyLock<Marks> = LazyLock::new(|| {
    let markers = BUILT_IN.build.iter().flat_map(|build| &build.markers);
    let pins = BUILT_IN.version.iter().flat_map(|tool| &tool.pins);
    let markers = markers.chain(pins).map(|marker| &**marker);
    let mut proofs = HashMap::<_, Vec<_>>::new();
    for proof in BUILT_IN.build.iter().flat_map(|build| &build.proofs) {
        proofs.entry(&*proof.file).or_default().push(proof);
    }
    Marks {
        markers: markers.chain(OTHER_MARKERS).collect(),
        proofs,
    }
});

impl From<String> for Proof {
    fn from(text: String) -> Self {
        let (folder, file) = match text.split_once('/') {
            Some((folder, file)) => (Some(folder.to_owned()), file.to_owned()),
            None => (None, text),
        };
        Self { folder, file }
    }
}

impl Proof {
    fn counts_in(&self, name: &OsStr) -> bool {
        self.folder
            .as_ref()
            .is_none_or(|folder| match folder.contains('*') {
                true => is_like(&name.to_string_lossy(), folder),
                false => name == &**folder,
            })
    }
}

impl Build {
    /// Whether the tool makes folders with this name.
    fn has_folder(&self, name: &OsStr) -> bool {
        let mut proofs = self.proofs.iter().filter(|proof| proof.folder.is_some());
        self.folders.iter().any(|folder| name == &**folder) || proofs.any(|one| one.counts_in(name))
    }

    /// Whether it can have made this, if only the name of the folder is left.
    pub fn can_be(&self, name: &OsStr) -> bool {
        self.has_folder(name) || self.proofs.iter().any(|proof| proof.folder.is_none())
    }
}

/// Whether a build tool makes folders with this name.
pub(crate) fn is_built(name: &OsStr) -> bool {
    BUILT_IN.build.iter().any(|build| build.has_folder(name))
}

/// What `name` says about the `folder` that it is in: that it is a project, or what a tool made.
pub(crate) fn mark(folder: &Path, name: &OsStr, is_file: bool) -> Option<&'static str> {
    let name = name.to_str()?;
    if let Some(marker) = MARKS.markers.get(name) {
        return Some(marker);
    }
    let (file, proofs) = MARKS.proofs.get_key_value(name)?;
    let within = folder.file_name()?;
    let counts = proofs.iter().any(|proof| proof.counts_in(within))
        && (*file != CACHE_TAG || is_file && is_signed(&folder.join(name)));
    counts.then_some(file)
}

fn is_signed(tag: &Path) -> bool {
    let mut start = [0; SIGNATURE.len()];
    let file = open_quietly(tag);
    file.is_ok_and(|mut file| file.read_exact(&mut start).is_ok()) && start == SIGNATURE
}

/// What a tool made in this folder. `own` are the marks in it, `around` those in the folder that it
/// is in.
pub(crate) fn made(
    name: &OsStr,
    own: &[&str],
    around: &[&str],
    path: impl FnOnce() -> PathBuf,
    catalog: &Catalog,
) -> Option<&'static Entry> {
    let builds = || BUILT_IN.build.iter();
    let beside = |name: &OsStr, marks: &[&str]| {
        builds().find(|build| {
            let mut markers = build.markers.iter();
            build.folders.iter().any(|folder| name == &**folder)
                && markers.any(|marker| marks.contains(&&**marker))
        })
    };
    // Such as with `python -m venv .`, a project can be the output itself.
    let is_output = !own.is_empty() && !own.iter().any(|mark| is_of_project(mark, name));
    if let Some(build) = beside(OsStr::new("."), own).filter(|_| is_output) {
        return path().starts_with(&catalog.home).then_some(&build.entry);
    }
    let with_project = beside(name, around);
    let is_proof = |proof: &Proof| proof.counts_in(name) && own.contains(&&*proof.file);
    let proven = || builds().find(|build| build.proofs.iter().any(is_proof));
    let build = with_project.or_else(|| proven().filter(|_| is_output))?;

    // Programs that are installed in the home look like projects too, but break without it. They
    // are where apps keep their data or in the `node_modules` of a package manager.
    let path = path();
    let parent = path.parent()?;
    let inside = parent.strip_prefix(&catalog.home).ok()?;
    let is_installed = is_of_app(parent, inside, catalog)
        || inside.iter().any(|name| name == "node_modules")
        // Without its project, what is hidden right in the home can be of any app.
        || with_project.is_none() && inside.as_os_str().is_empty() && is_hidden(name);
    (!is_installed).then_some(&build.entry)
}

/// The same from what is on the disk now.
pub(crate) fn made_now(path: &Path, catalog: &Catalog) -> Option<&'static Entry> {
    let marks_in = |folder: &Path| -> Vec<_> {
        let names = MARKS.markers.iter().chain(MARKS.proofs.keys());
        let marks = names.filter_map(|name| {
            let meta = fs::symlink_metadata(folder.join(name)).ok()?;
            mark(folder, OsStr::new(name), meta.is_file())
        });
        marks.collect()
    };
    let (own, around) = (marks_in(path), marks_in(path.parent()?));
    made(path.file_name()?, &own, &around, || path.into(), catalog)
}

/// Whether a folder with this mark is a project, and not what a tool made.
fn is_of_project(mark: &str, folder: &OsStr) -> bool {
    let mut markers = BUILT_IN.build.iter().flat_map(|build| &build.markers);
    // Next.js writes a package.json into its output.
    let is_of_tool = mark == ENVIRONMENT || mark == "package.json" && folder == ".next";
    !is_of_tool && (OTHER_MARKERS.contains(&mark) || markers.any(|marker| marker == mark))
}
