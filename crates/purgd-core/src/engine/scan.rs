//! Looks at everything once.

use std::path::Path;
use std::time::Instant;

use super::{Engine, Failure, Found, Result, quote};
use crate::assess::assess;
use crate::downloads::{self, Search};
use crate::leftovers::{self, Places};
use crate::platform::{MountKind, OpenFiles, mount_holding};
use crate::walker::{Scan, Walk, user_homes};
use crate::{dpkg, hidden};

#[derive(Clone, Copy, Debug)]
pub enum Progress {
    /// How many programs were checked.
    Programs(usize),
    Scanning {
        bytes: u64,
        files: u64,
    },
    /// With what was scanned.
    Explaining {
        bytes: u64,
        seconds: f64,
    },
}

impl Engine {
    /// Why purgd doesn't scan just this path.
    pub fn not_scanned(&self, path: &Path) -> Failure {
        let shown = path.display();
        let kind = match mount_holding(&self.mounts, path).map(|mount| mount.kind) {
            Some(MountKind::External) => "a separate drive",
            Some(MountKind::Network) => "a network drive",
            _ => {
                return Failure::with_command(
                    "purgd always scans everything, not one folder.",
                    "See what is known about it.",
                    format!("purgd explain {}", quote(&path.to_string_lossy())),
                );
            }
        };
        Failure::new(
            format!("{shown} is on {kind} that purgd doesn't scan."),
            "It only scans the drives that your system and your home folder are on.",
        )
    }

    /// If this was stopped early, sizes are too low.
    pub fn scan(&self, progress: &(dyn Fn(Progress) + Sync)) -> Result<Found<'_>> {
        let home = mount_holding(&self.mounts, &self.home.path);
        if home.is_some_and(|mount| mount.kind == MountKind::Network) {
            return Err(self.not_scanned(&self.home.path));
        }
        let mut roots: Vec<_> = self.roots().iter().map(|m| m.mount_point.clone()).collect();
        if home.is_none_or(|mount| mount.kind != MountKind::Root) {
            roots.push(self.home.path.clone());
        }
        let open = OpenFiles::current()?;
        progress(Progress::Programs(open.read + open.incomplete));
        let start = Instant::now();
        let mut homes = user_homes(&self.mounts);
        homes.push(self.home.clone());
        let scan = Walk {
            roots: &roots,
            mounts: &self.mounts,
            homes: &homes,
            stop: &self.stop,
            progress: &|totals| {
                let (bytes, files) = (totals.disk, totals.files);
                progress(Progress::Scanning { bytes, files });
            },
        }
        .run();
        let hidden = hidden::explain(&scan, &open, &self.mounts, &self.root, self.space);
        let seconds = start.elapsed().as_secs_f64();
        progress(Progress::Explaining {
            bytes: scanned_bytes(&scan),
            seconds,
        });

        let mut assessment = assess(&scan, &self.catalog, &open);
        // In tests, never the real ones.
        homes.retain(|home| home.path.starts_with(&self.root));
        let places = Places {
            root: &self.root,
            home: &self.home,
            homes: &homes,
            mounts: &self.mounts,
        };
        let dpkg = dpkg::Status::read(&self.root);
        let snaps = leftovers::old_snaps(&places, &scan, &self.catalog, &open);
        let runtimes = leftovers::unused_runtimes(&places, &scan, &self.catalog);
        let kernels = leftovers::old_kernels(&places, &scan, &self.catalog, &dpkg);
        let all = [snaps, runtimes, kernels].into_iter().flatten();
        assessment.findings.extend(all);
        let search = Search {
            places: &places,
            scan: &scan,
            catalog: &self.catalog,
            open: &open,
            dpkg: &dpkg,
            now: (self.now)(),
            stop: &self.stop,
        };
        let left_out = downloads::add(&search, &mut assessment.findings);
        let not_compared = left_out
            .not_compared
            .iter()
            .map(|path| path.to_string_lossy().into_owned());
        let not_compared = not_compared.collect();
        Ok(Found {
            engine: self,
            scan,
            assessment,
            open,
            hidden,
            not_compared,
            downloads_in_use: left_out.in_use,
            seconds,
        })
    }
}

pub(super) fn scanned_bytes(scan: &Scan) -> u64 {
    let tops = scan.folders.iter();
    let tops = tops.filter(|folder| folder.parent.is_none());
    tops.map(|folder| folder.totals.disk).sum()
}
