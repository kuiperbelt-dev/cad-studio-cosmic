//! Which print plate the Plate view shows: the plate files found in
//! `output/`, the user's pick among them, and the parsed meshes of the one
//! file in view. Parsing is the caller's: [`Plates::advance`] names the file to
//! read and [`Plates::loaded`] takes the answer.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use engine::parsing::Part;
use engine::parsing::slicer::{Plate, parse_slicer_project};
use engine::parsing::threemf::parse_3mf;
use engine::project::folder;
use engine::project::plates::{Listing, PlateFile, PlateKind};
use engine::slicing::check::{Problem, check_plates};

use crate::fl;

/// One plate: a file and the plate's index in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlateChoice {
    pub path: PathBuf,
    pub plate: usize,
}

/// A file as it stood when it was read, and what it was checked against.
#[derive(Debug, Clone, PartialEq)]
pub struct Stamp {
    path: PathBuf,
    modified: SystemTime,
    /// The bed for a file that names none.
    bed: Option<[f64; 2]>,
}

/// The meshes of one plate file.
#[derive(Debug)]
pub struct Contents {
    /// One entry per plate.
    pub plates: Vec<Vec<Part>>,
    /// The bed a slicer project was saved for.
    pub bed: Option<[f64; 2]>,
    /// What keeps each of the plates from printing as drawn.
    pub problems: Vec<Problem>,
}

/// Read a plate file's meshes; `None` when it cannot be read. Slow for a
/// large slicer project, so call it off the UI thread.
pub fn load(stamp: &Stamp, kind: PlateKind) -> Option<Arc<Contents>> {
    let bytes = std::fs::read(&stamp.path).ok()?;
    let unnamed = |parts| Plate {
        name: String::new(),
        parts,
    };
    let (plates, bed) = match kind {
        PlateKind::Plain => (vec![unnamed(parse_3mf(&bytes).ok()?)], None),
        PlateKind::SlicerProject => {
            let project = parse_slicer_project(&bytes).ok()??;
            (project.plates, project.bed)
        }
    };
    let problems = check_plates(&plates, bed.or(stamp.bed));
    let contents = Contents {
        plates: plates.into_iter().map(|plate| plate.parts).collect(),
        bed,
        problems,
    };
    Some(Arc::new(contents))
}

/// What the view has to do to show the chosen plate.
#[derive(Debug)]
pub enum Step {
    /// Read this file, then call [`Plates::loaded`].
    Load(Stamp, PlateKind),
    /// Draw this plate. `changed` says it is another plate than the one
    /// drawn before, rather than new content of the same one.
    Show {
        parts: Vec<Part>,
        bed: Option<[f64; 2]>,
        /// The problems of this plate alone.
        problems: Vec<Problem>,
        changed: bool,
    },
}

/// The pickers' rows, each with the plate it stands for. A list is empty
/// when there is nothing to choose with it.
#[derive(Debug, Default, PartialEq)]
pub struct PlateMenu {
    pub plates: Vec<(String, PlateChoice)>,
    pub plate: Option<usize>,
    pub files: Vec<(String, PlateChoice)>,
    pub file: Option<usize>,
}

/// A plate's name, or its number when it has none.
pub fn title(name: &str, number: usize) -> String {
    if name.is_empty() {
        fl!("plate-number", number = number)
    } else {
        name.to_string()
    }
}

fn plain_title(file: &PlateFile) -> String {
    let number = folder::plate_number(file.file_name()).unwrap_or(1);
    title(
        file.plates.first().map_or("", String::as_str),
        number as usize,
    )
}

#[derive(Default)]
pub struct Plates {
    files: Vec<PlateFile>,
    /// The number of the last listing asked for, and whether it is out.
    scans: u64,
    scanning: bool,
    /// The user's own choice; kept while its file is away.
    picked: Option<PlateChoice>,
    /// The last file read; `None` contents for one that could not be read.
    cache: Option<(Stamp, Option<Arc<Contents>>)>,
    /// The read that is wanted and not yet answered.
    pending: Option<Stamp>,
    shown: Option<(Stamp, PlateChoice)>,
    /// The bed a plate is checked against when its file names none.
    bed: Option<[f64; 2]>,
}

impl Plates {
    /// Ask for the files to be listed again: the caller reads them and
    /// answers [`Plates::listed`] with the number returned.
    pub fn begin_scan(&mut self) -> u64 {
        self.scans += 1;
        self.scanning = true;
        self.scans
    }

    /// Give up on the listing that is out.
    pub fn abandon_scan(&mut self) {
        self.scanning = false;
    }

    /// Take a listing; `false` drops one a later request has overtaken. A
    /// listed file that cannot be read right now (half written) stays listed.
    pub fn listed(&mut self, scan: u64, listing: Listing) -> bool {
        if scan != self.scans {
            return false;
        }
        self.scanning = false;
        let mut found = listing.files;
        for old in std::mem::take(&mut self.files) {
            if listing.unreadable.contains(&old.path) {
                found.push(old);
            }
        }
        found.sort_by_cached_key(|file| {
            let number = folder::plate_number(file.file_name());
            (number.is_none(), number, file.path.clone())
        });
        self.files = found;
        true
    }

    fn file(&self, path: &Path) -> Option<&PlateFile> {
        self.files.iter().find(|file| file.path == path)
    }

    /// The file name and title of each plain plate when there are several,
    /// which is when they can have printers of their own.
    pub fn several(&self) -> Vec<(String, String)> {
        let plates: Vec<_> = (self.files.iter())
            .filter(|file| file.kind == PlateKind::Plain)
            .map(|file| (file.file_name().to_string(), plain_title(file)))
            .collect();
        if plates.len() > 1 { plates } else { Vec::new() }
    }

    /// Whether the plate in view is of a project saved by a slicer.
    pub fn shows_slicer_project(&self) -> bool {
        self.chosen()
            .and_then(|choice| self.file(&choice.path))
            .is_some_and(|file| file.kind == PlateKind::SlicerProject)
    }

    /// The plate in view: the user's pick while its file is listed, else the
    /// first slicer project's first plate, else the first plain plate.
    pub fn chosen(&self) -> Option<PlateChoice> {
        if let Some(picked) = &self.picked
            && let Some(file) = self.file(&picked.path)
        {
            return Some(PlateChoice {
                path: picked.path.clone(),
                plate: if picked.plate < file.plates.len() {
                    picked.plate
                } else {
                    0
                },
            });
        }
        self.files
            .iter()
            .find(|file| file.kind == PlateKind::SlicerProject)
            .or(self.files.first())
            .map(|file| PlateChoice {
                path: file.path.clone(),
                plate: 0,
            })
    }

    /// Set the bed for files that name none; a change reads the file in view
    /// again, to check it.
    pub fn set_bed(&mut self, bed: Option<[f64; 2]>) {
        self.bed = bed;
    }

    pub fn pick(&mut self, choice: PlateChoice) {
        self.picked = Some(choice);
    }

    /// Whether a listing or a read is wanted and not yet answered.
    pub fn is_loading(&self) -> bool {
        self.scanning || self.pending.is_some()
    }

    /// The next thing to do, `None` when the view is up to date (or the
    /// chosen file cannot be read, which leaves the last plate drawn).
    pub fn advance(&mut self) -> Option<Step> {
        let choice = self.chosen()?;
        let kind = self.file(&choice.path)?.kind;
        let stamp = Stamp {
            modified: std::fs::metadata(&choice.path).ok()?.modified().ok()?,
            path: choice.path.clone(),
            bed: self.bed,
        };
        let Some((_, contents)) = self.cache.as_ref().filter(|(read, _)| *read == stamp) else {
            if self.pending.as_ref() == Some(&stamp) {
                return None;
            }
            self.pending = Some(stamp.clone());
            return Some(Step::Load(stamp, kind));
        };
        // the answer is already here: whatever is being read is not wanted
        self.pending = None;
        let contents = contents.as_ref()?;
        let shown = Some((stamp, choice.clone()));
        if self.shown == shown {
            return None;
        }
        let changed = self.shown.as_ref().map(|(_, at)| at) != Some(&choice);
        self.shown = shown;
        Some(Step::Show {
            parts: contents
                .plates
                .get(choice.plate)
                .cloned()
                .unwrap_or_default(),
            bed: contents.bed,
            problems: contents
                .problems
                .iter()
                .filter(|problem| problem.plate() == choice.plate)
                .cloned()
                .collect(),
            changed,
        })
    }

    /// Take the answer to a [`Step::Load`]; `false` drops one that is no
    /// longer wanted.
    pub fn loaded(&mut self, stamp: Stamp, contents: Option<Arc<Contents>>) -> bool {
        if self.pending.as_ref() != Some(&stamp) {
            return false;
        }
        self.pending = None;
        self.cache = Some((stamp, contents));
        true
    }

    /// The pickers. Plain plate files together make one set of plates; each
    /// slicer project is a set of its own.
    pub fn menu(&self) -> PlateMenu {
        let mut menu = PlateMenu::default();
        let Some(chosen) = self.chosen() else {
            return menu;
        };
        let plain = || self.files.iter().filter(|f| f.kind == PlateKind::Plain);
        let projects = || {
            self.files
                .iter()
                .filter(|f| f.kind == PlateKind::SlicerProject)
        };
        let start = |file: &PlateFile| PlateChoice {
            path: file.path.clone(),
            plate: 0,
        };
        let in_plain = plain().any(|file| file.path == chosen.path);

        if self.files.iter().map(|f| f.plates.len()).sum::<usize>() > 1 {
            menu.plates = if in_plain {
                plain()
                    .map(|file| (plain_title(file), start(file)))
                    .collect()
            } else {
                self.file(&chosen.path)
                    .into_iter()
                    .flat_map(|file| {
                        file.plates.iter().enumerate().map(|(index, name)| {
                            let choice = PlateChoice {
                                path: file.path.clone(),
                                plate: index,
                            };
                            (title(name, index + 1), choice)
                        })
                    })
                    .collect()
            };
            menu.plate = menu.plates.iter().position(|(_, at)| *at == chosen);
        }

        let set = plain().next().map(|first| {
            let target = if in_plain {
                chosen.clone()
            } else {
                start(first)
            };
            (first.file_name().to_string(), target)
        });
        let files: Vec<_> = set
            .into_iter()
            .chain(projects().map(|file| (file.file_name().to_string(), start(file))))
            .collect();
        if files.len() > 1 {
            menu.file = files.iter().position(|(_, at)| {
                at.path == chosen.path || (in_plain && plain().any(|f| f.path == at.path))
            });
            menu.files = files;
        }
        menu
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, plates: &[&str]) -> PlateFile {
        PlateFile {
            path: PathBuf::from("/o").join(name),
            kind: if folder::plate_number(name).is_some() {
                PlateKind::Plain
            } else {
                PlateKind::SlicerProject
            },
            plates: plates.iter().map(|p| p.to_string()).collect(),
        }
    }

    fn choice(name: &str, plate: usize) -> PlateChoice {
        PlateChoice {
            path: PathBuf::from("/o").join(name),
            plate,
        }
    }

    fn plates(files: Vec<PlateFile>) -> Plates {
        Plates {
            files,
            ..Plates::default()
        }
    }

    #[test]
    fn the_default_is_the_first_project_else_the_first_plain_plate() {
        let both = plates(vec![
            file("plate.3mf", &[""]),
            file("a.3mf", &["", ""]),
            file("b.3mf", &[""]),
        ]);
        assert_eq!(both.chosen(), Some(choice("a.3mf", 0)));
        let plain = plates(vec![file("plate.3mf", &[""]), file("plate-2.3mf", &[""])]);
        assert_eq!(plain.chosen(), Some(choice("plate.3mf", 0)));
        assert_eq!(plates(Vec::new()).chosen(), None);
    }

    #[test]
    fn an_answer_no_longer_wanted_is_dropped() {
        let dir = std::env::temp_dir().join(format!("cad-choice-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut files = Vec::new();
        for name in ["a.3mf", "b.3mf"] {
            std::fs::write(dir.join(name), b"x").unwrap();
            files.push(PlateFile {
                path: dir.join(name),
                kind: PlateKind::SlicerProject,
                plates: vec![String::new()],
            });
        }
        let second = files[1].path.clone();
        let mut p = plates(files);
        let Some(Step::Load(first, _)) = p.advance() else {
            panic!("the first file is read");
        };
        assert!(p.advance().is_none(), "one read is enough");
        p.pick(PlateChoice {
            path: second,
            plate: 0,
        });
        let Some(Step::Load(wanted, _)) = p.advance() else {
            panic!("the picked file is read");
        };
        let contents = || {
            Some(Arc::new(Contents {
                plates: vec![Vec::new()],
                bed: None,
                problems: Vec::new(),
            }))
        };
        assert!(!p.loaded(first, contents()));
        assert!(p.is_loading());
        assert!(p.loaded(wanted, contents()));
        assert!(matches!(
            p.advance(),
            Some(Step::Show { changed: true, .. })
        ));
        assert!(p.advance().is_none(), "already drawn");
    }
}
