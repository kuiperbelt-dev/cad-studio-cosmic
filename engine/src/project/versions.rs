//! Version history (upstream VersionHistory.swift): immutable snapshots
//! under `<root>/.cadstudio/versions/<n>/` holding `model.py`, a recursive
//! copy of `output/`, `chat.json`, and `version.json`. Restore swaps those
//! files back and empties `output/` first; metadata (`session_id`,
//! `current_version`) belongs to the caller. Comparison parameters come
//! from the version's stored model.py copy, not its output manifest — a
//! slider rewrite of model.py never regenerates the manifest, so the model
//! source is the only value that stays truthful.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;

use crate::project::folder::{self, CHAT_FILE, MODEL_SCRIPT, OUTPUT_DIR, version_dir};
use crate::storage::atomic_write;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectVersion {
    pub number: i64,
    #[serde(with = "crate::project::store::iso8601_utc")]
    pub created_at: OffsetDateTime,
    pub prompt: String,
    pub session_id: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum VersionError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

/// Every `versions/<n>/version.json` that parses, ascending by number
/// (upstream compactMap + sort). Unparseable or absent entries are skipped,
/// an absent versions root is simply no versions.
pub fn load_versions(project_root: &Path) -> Vec<ProjectVersion> {
    let Ok(entries) = std::fs::read_dir(folder::versions_dir(project_root)) else {
        return Vec::new();
    };
    let mut versions: Vec<ProjectVersion> = entries
        .flatten()
        .filter_map(|entry| {
            let json = std::fs::read_to_string(entry.path().join("version.json")).ok()?;
            serde_json::from_str(&json).ok()
        })
        .collect();
    versions.sort_by_key(|version| version.number);
    versions
}

/// `last.number + 1`, `1` when the history is empty.
pub fn next_number(versions: &[ProjectVersion]) -> i64 {
    versions.last().map_or(1, |version| version.number + 1)
}

/// Whether model.py drifted from the current version's copy. Unknown or
/// absent `current` means changed; both sides missing compares equal
/// (upstream `try? Data` nils, VersionHistory.swift:37-42).
pub fn has_changes(project_root: &Path, versions: &[ProjectVersion], current: Option<i64>) -> bool {
    let Some(version) = versions.iter().find(|v| Some(v.number) == current) else {
        return true;
    };
    let saved = std::fs::read(folder::model_script(&version_dir(
        project_root,
        version.number,
    )))
    .ok();
    let live = std::fs::read(folder::model_script(project_root)).ok();
    saved != live
}

/// Snapshot the project as the next version: copy-if-present `model.py`,
/// `output/` (recursive), and `.cadstudio/chat.json`, then write
/// `version.json`. Absent sources are skipped — a version can legitimately
/// hold no model or chat. On success the version is appended and returned.
pub fn record(
    project_root: &Path,
    versions: &mut Vec<ProjectVersion>,
    prompt: &str,
    session_id: Option<&str>,
    now: OffsetDateTime,
) -> Result<ProjectVersion, VersionError> {
    let version = ProjectVersion {
        number: next_number(versions),
        created_at: now,
        prompt: prompt.to_owned(),
        session_id: session_id.map(str::to_owned),
    };
    let dir = version_dir(project_root, version.number);
    std::fs::create_dir_all(&dir)?;
    copy_if_present(&project_root.join(MODEL_SCRIPT), &dir.join(MODEL_SCRIPT))?;
    copy_tree_if_present(&project_root.join(OUTPUT_DIR), &dir.join(OUTPUT_DIR))?;
    copy_if_present(&folder::chat_path(project_root), &dir.join(CHAT_FILE))?;
    let json = serde_json::to_string_pretty(&version)?;
    atomic_write(&dir.join("version.json"), json.as_bytes())?;
    versions.push(version.clone());
    Ok(version)
}

/// Swap a version back in: `model.py` takes the version's script (a version
/// recorded without one restores to its absence) and `output/` its outputs.
/// Whatever cannot be read fails before anything changes. The conversation
/// stays as it is, and a script no version holds is kept in
/// `.cadstudio/replaced/`. Metadata is the caller's business.
pub fn restore(project_root: &Path, version: &ProjectVersion) -> Result<(), VersionError> {
    let dir = version_dir(project_root, version.number);
    let script = match std::fs::read(dir.join(MODEL_SCRIPT)) {
        Ok(script) => Some(script),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && dir.is_dir() => None,
        Err(e) => return Err(e.into()),
    };
    keep_unrecorded_script(project_root)?;
    replace_outputs(project_root, &dir.join(OUTPUT_DIR))?;
    let model = project_root.join(MODEL_SCRIPT);
    match script {
        Some(script) => atomic_write(&model, &script)?,
        None => remove_path(&model)?,
    }
    Ok(())
}

/// Make `output/` hold what `source` holds; no `source` leaves it empty. The
/// copy is made beside it first, so a failure leaves `output/` as it was.
fn replace_outputs(project_root: &Path, source: &Path) -> std::io::Result<()> {
    let support = folder::support_dir(project_root);
    let new = support.join("output.new");
    remove_path(&new)?;
    std::fs::create_dir_all(&new)?;
    if source.is_dir() {
        copy_tree(source, &new)?;
    }
    // the entries move, not the folder: it is the one being watched
    let output = project_root.join(OUTPUT_DIR);
    std::fs::create_dir_all(&output)?;
    for entry in std::fs::read_dir(&output)? {
        remove_path(&entry?.path())?;
    }
    for entry in std::fs::read_dir(&new)? {
        let entry = entry?;
        std::fs::rename(entry.path(), output.join(entry.file_name()))?;
    }
    std::fs::remove_dir(new)
}

/// Which files of output/ [`restore_outputs`] makes equal to its source.
#[derive(Clone, Copy, PartialEq)]
pub enum Replace {
    /// Every file: for undoing a turn that built.
    Everything,
    /// The files a build writes under the app's own names; anything else is
    /// the person's and stays.
    BuildFiles,
}

/// Whether a path under output/ is one of the files a build writes.
fn is_build_file(path: &Path) -> bool {
    let Some(name) = path.to_str() else {
        return false;
    };
    [
        folder::MODEL_3MF,
        folder::MODEL_STL,
        folder::MODEL_STEP,
        folder::MANIFEST,
        folder::ANIMATION,
    ]
    .contains(&name)
        || folder::plate_number(name).is_some()
        || (name.starts_with("schematic") && !name.contains('/'))
}

/// Every file under `dir`, as a path relative to it. No `dir`, no files.
fn files_under(dir: &Path) -> std::io::Result<BTreeSet<PathBuf>> {
    fn walk(dir: &Path, under: &Path, found: &mut BTreeSet<PathBuf>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir.join(under))? {
            let entry = entry?;
            let path = under.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                walk(dir, &path, found)?;
            } else {
                found.insert(path);
            }
        }
        Ok(())
    }
    let mut found = BTreeSet::new();
    if dir.is_dir() {
        walk(dir, Path::new(""), &mut found)?;
    }
    Ok(found)
}

fn same_content(a: &Path, b: &Path) -> std::io::Result<bool> {
    Ok(a.is_file() && b.is_file() && std::fs::read(a)? == std::fs::read(b)?)
}

/// Whether any file a build writes differs between output/ and `source`.
pub(super) fn build_files_differ(project_root: &Path, source: &Path) -> std::io::Result<bool> {
    let output = folder::output_dir(project_root);
    for path in files_under(&output)?.union(&files_under(source)?) {
        if is_build_file(path) && !same_content(&output.join(path), &source.join(path))? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Make output/ match `source` for the files `replace` names. Nothing is
/// deleted: a file that is extra or different moves to
/// `.cadstudio/replaced/output-<time>/` under its own name.
pub fn restore_outputs(
    project_root: &Path,
    source: &Path,
    replace: Replace,
) -> std::io::Result<()> {
    let output = folder::output_dir(project_root);
    let stamp = OffsetDateTime::now_utc().unix_timestamp_nanos();
    let aside = folder::support_dir(project_root).join(format!("replaced/output-{stamp}"));
    let wanted = files_under(source)?;
    for path in files_under(&output)?.union(&wanted) {
        if replace == Replace::BuildFiles && !is_build_file(path) {
            continue;
        }
        let now = output.join(path);
        if same_content(&now, &source.join(path))? {
            continue;
        }
        if now.is_file() {
            let kept = aside.join(path);
            std::fs::create_dir_all(kept.parent().unwrap_or(&aside))?;
            std::fs::rename(&now, kept)?;
        }
        if wanted.contains(path) {
            atomic_write(&now, &std::fs::read(source.join(path))?)?;
        }
    }
    super::turn_backup::prune_replaced(project_root);
    Ok(())
}

fn keep_unrecorded_script(project_root: &Path) -> std::io::Result<()> {
    let Ok(script) = std::fs::read(folder::model_script(project_root)) else {
        return Ok(());
    };
    let recorded = load_versions(project_root).iter().any(|version| {
        let copy = folder::model_script(&version_dir(project_root, version.number));
        std::fs::read(copy).is_ok_and(|copy| copy == script)
    });
    if recorded {
        return Ok(());
    }
    super::turn_backup::set_aside(project_root, &script).map(drop)
}

/// The parameter values a version was recorded with, keyed for the
/// comparison picker: the version's stored model.py copy parsed by
/// [`crate::project::parameters::scan`]. Empty when `number` is None,
/// names no stored model, or the copy is unreadable.
pub fn comparison_parameters(project_root: &Path, number: Option<i64>) -> BTreeMap<String, f64> {
    let Some(number) = number else {
        return BTreeMap::new();
    };
    let model = std::fs::read_to_string(folder::model_script(&version_dir(project_root, number)))
        .unwrap_or_default();
    crate::project::parameters::scan(&model)
}

fn copy_if_present(source: &Path, destination: &Path) -> std::io::Result<()> {
    if source.exists() {
        std::fs::copy(source, destination)?;
    }
    Ok(())
}

/// Recursive directory copy (upstream `copyItem` on a directory).
pub(super) fn copy_tree(source: &Path, destination: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(destination)?;
    copy_entries(
        std::fs::read_dir(source)?.collect::<std::io::Result<Vec<_>>>()?,
        destination,
    )
}

/// Copy each entry into `destination` under its own name, recursing into
/// directories.
fn copy_entries(
    entries: impl IntoIterator<Item = std::fs::DirEntry>,
    destination: &Path,
) -> std::io::Result<()> {
    for entry in entries {
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

fn copy_tree_if_present(source: &Path, destination: &Path) -> std::io::Result<()> {
    if source.is_dir() {
        copy_tree(source, destination)?;
    }
    Ok(())
}

fn remove_path(path: &Path) -> std::io::Result<()> {
    if path.is_dir() {
        std::fs::remove_dir_all(path)?;
    } else if path.exists() {
        std::fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn a_restore_that_cannot_read_the_version_changes_nothing() {
        for unreadable in ["model.py", "output/model.stl"] {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path();
            std::fs::create_dir_all(root.join("output")).unwrap();
            std::fs::write(root.join("model.py"), "old\n").unwrap();
            std::fs::write(root.join("output/model.stl"), "old").unwrap();
            let mut history = Vec::new();
            let now = OffsetDateTime::now_utc();
            let version = record(root, &mut history, "one", None, now).unwrap();
            std::fs::write(root.join("model.py"), "newer\n").unwrap();
            std::fs::write(root.join("output/model.stl"), "newer").unwrap();
            let copy = version_dir(root, 1).join(unreadable);
            std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o000)).unwrap();
            assert!(restore(root, &version).is_err(), "{unreadable}");
            let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
            assert_eq!(read("model.py"), "newer\n");
            assert_eq!(read("output/model.stl"), "newer");
        }
    }
}
