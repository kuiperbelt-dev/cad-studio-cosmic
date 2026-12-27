//! model.py as a turn found it, held until the turn ends, so that a stopped
//! or cut-off turn leaves the part as it was.
//!
//! ```text
//! .cadstudio/turn/held.json  what the copy belongs to
//! .cadstudio/turn/model.py   the copy (absent when the turn found none)
//! .cadstudio/turn/written    hash of model.py as the turn last wrote it
//! .cadstudio/turn/output/    output/ as the turn found it
//! .cadstudio/replaced/       scripts and outputs that were replaced
//! ```
//!
//! `turn/` appears complete or not at all. At a later open the copy is put
//! back only over the script it was taken from or the one the turn wrote,
//! and only while no version is newer.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::project::folder::{self, OUTPUT_DIR};
use crate::project::{store, versions};
use crate::storage::{atomic_write, sync_dir};

#[derive(Serialize, Deserialize)]
struct Held {
    /// Hash of the copy; `None` when there was no model.py.
    script: Option<String>,
    /// The version the project was at, and the newest one it had.
    version: Option<i64>,
    newest: Option<i64>,
}

/// What opening a project did about a turn that never ended.
#[derive(Debug, PartialEq)]
pub enum Recovery {
    /// No turn was left behind, or there was nothing to change.
    Nothing,
    /// The part is as the turn found it.
    PutBack,
    /// model.py was left as it is; the copy went to this file.
    Left(PathBuf),
    /// The put-back failed; the copy stays.
    Failed,
}

fn held_dir(root: &Path) -> PathBuf {
    folder::support_dir(root).join("turn")
}

fn replaced_dir(root: &Path) -> PathBuf {
    folder::support_dir(root).join("replaced")
}

fn stamp() -> i128 {
    time::OffsetDateTime::now_utc().unix_timestamp_nanos()
}

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// A file's content, `None` when there is no file.
fn read(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn state(script: Option<&str>) -> &str {
    script.unwrap_or("none")
}

fn newest_version(root: &Path) -> Option<i64> {
    versions::load_versions(root).last().map(|v| v.number)
}

fn sync_tree(dir: &Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            sync_tree(&entry.path())?;
        } else {
            std::fs::File::open(entry.path())?.sync_all()?;
        }
    }
    sync_dir(dir)
}

/// A turn is about to run. A copy still held from before moves to
/// `replaced/`.
pub fn begin(root: &Path) -> std::io::Result<()> {
    set_aside_held(root)?;
    let new = folder::support_dir(root).join("turn.new");
    if new.is_dir() {
        std::fs::remove_dir_all(&new)?;
    }
    std::fs::create_dir_all(&new)?;
    let script = read(&folder::model_script(root))?;
    if let Some(script) = &script {
        atomic_write(&folder::model_script(&new), script)?;
    }
    let output = new.join(OUTPUT_DIR);
    std::fs::create_dir_all(&output)?;
    if folder::output_dir(root).is_dir() {
        versions::copy_tree(&folder::output_dir(root), &output)?;
        sync_tree(&output)?;
    }
    let version = store::load_metadata_or_new(root).current_version;
    let held = Held {
        script: script.as_deref().map(hash),
        version,
        newest: newest_version(root),
    };
    atomic_write(
        &new.join("written"),
        state(held.script.as_deref()).as_bytes(),
    )?;
    atomic_write(&new.join("held.json"), &serde_json::to_vec(&held)?)?;
    sync_dir(&new)?;
    std::fs::rename(&new, held_dir(root))?;
    sync_dir(&folder::support_dir(root))
}

/// The running turn may have written model.py: remember what it holds now.
pub fn note_written(root: &Path) -> std::io::Result<()> {
    let dir = held_dir(root);
    if !dir.is_dir() {
        return Ok(());
    }
    let now = read(&folder::model_script(root))?.as_deref().map(hash);
    let now = state(now.as_deref());
    if read(&dir.join("written"))?.as_deref() != Some(now.as_bytes()) {
        atomic_write(&dir.join("written"), now.as_bytes())?;
    }
    Ok(())
}

/// Drop the held copy: what the turn wrote stays.
pub fn discard(root: &Path) -> std::io::Result<()> {
    let dir = held_dir(root);
    if !dir.is_dir() {
        return Ok(());
    }
    // renamed first, so that a half-removed folder never counts as a copy
    let old = folder::support_dir(root).join("turn.old");
    if old.is_dir() {
        std::fs::remove_dir_all(&old)?;
    }
    std::fs::rename(&dir, &old)?;
    std::fs::remove_dir_all(old)
}

/// Keep a script that is about to be replaced.
pub(super) fn set_aside(root: &Path, script: &[u8]) -> std::io::Result<PathBuf> {
    let path = replaced_dir(root).join(format!("model-{}.py", stamp()));
    atomic_write(&path, script)?;
    Ok(path)
}

/// Stop holding the copy without putting it back. It is kept in `replaced/`
/// when it differs from model.py; the path says where.
pub fn set_aside_held(root: &Path) -> std::io::Result<Option<PathBuf>> {
    let dir = held_dir(root);
    if !dir.is_dir() {
        return Ok(None);
    }
    let copy = read(&folder::model_script(&dir))?;
    let kept = match &copy {
        Some(copy) if read(&folder::model_script(root))?.as_ref() != Some(copy) => {
            Some(set_aside(root, copy)?)
        }
        _ => None,
    };
    discard(root)?;
    Ok(kept)
}

/// The held record and the copy it describes, `None` when either is missing
/// or incomplete.
fn complete(dir: &Path) -> std::io::Result<Option<(Held, Option<Vec<u8>>)>> {
    let Some(json) = read(&dir.join("held.json"))? else {
        return Ok(None);
    };
    let Ok(held) = serde_json::from_slice::<Held>(&json) else {
        return Ok(None);
    };
    let copy = read(&folder::model_script(dir))?;
    Ok((copy.as_deref().map(hash) == held.script).then_some((held, copy)))
}

/// Put model.py and output/ back as the turn that just ended found them,
/// keeping whatever is replaced. `false` when no copy is held. The copy goes
/// only once everything is back.
///
/// Only for a turn that is running, or from [`recover`]: it does not ask
/// whether anyone has worked on the project since.
pub fn put_back(root: &Path) -> std::io::Result<bool> {
    let dir = held_dir(root);
    if !dir.is_dir() {
        return Ok(false);
    }
    let Some((_, copy)) = complete(&dir)? else {
        return Err(std::io::Error::other("the held copy is incomplete"));
    };
    let script = folder::model_script(root);
    let now = read(&script)?;
    if now != copy {
        if let Some(now) = &now {
            set_aside(root, now)?;
        }
        match &copy {
            Some(copy) => atomic_write(&script, copy)?,
            None => std::fs::remove_file(&script)?,
        }
        sync_dir(root)?;
        if read(&script)? != copy {
            return Err(std::io::Error::other("model.py did not take the copy"));
        }
    }
    // a turn that built nothing leaves output/ alone, whatever is in it
    let output = dir.join(OUTPUT_DIR);
    if versions::build_files_differ(root, &output)? {
        versions::restore_outputs(root, &output, versions::Replace::Everything)?;
    }
    discard(root)?;
    Ok(true)
}

/// Settle a turn that never ended, when a project opens.
pub fn recover(root: &Path) -> Recovery {
    recover_held(root).unwrap_or(Recovery::Failed)
}

fn recover_held(root: &Path) -> std::io::Result<Recovery> {
    let dir = held_dir(root);
    if !dir.is_dir() {
        return Ok(Recovery::Nothing);
    }
    let Some((held, _)) = complete(&dir)? else {
        // not a copy to trust: out of the way, with whatever it holds
        std::fs::create_dir_all(replaced_dir(root))?;
        std::fs::rename(&dir, replaced_dir(root).join(format!("turn-{}", stamp())))?;
        return Ok(Recovery::Nothing);
    };
    let newer = store::load_metadata_or_new(root).current_version != held.version
        || newest_version(root) > held.newest;
    let now = read(&folder::model_script(root))?.as_deref().map(hash);
    let written = read(&dir.join("written"))?;
    let written_is = |script: Option<&str>| written.as_deref() == Some(state(script).as_bytes());
    let untouched = now == held.script;
    if untouched && (newer || written_is(held.script.as_deref())) {
        discard(root)?;
        Ok(Recovery::Nothing)
    } else if !newer && (untouched || written_is(now.as_deref())) {
        put_back(root)?;
        Ok(Recovery::PutBack)
    } else {
        Ok(set_aside_held(root)?.map_or(Recovery::Nothing, Recovery::Left))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BEFORE: &str = "leg = 57\n";

    fn project() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("output")).unwrap();
        std::fs::write(dir.path().join("model.py"), BEFORE).unwrap();
        std::fs::write(dir.path().join("output/model.stl"), "old").unwrap();
        dir
    }

    fn text(root: &Path, path: &str) -> Option<String> {
        std::fs::read_to_string(root.join(path)).ok()
    }

    fn turn_writes(root: &Path, script: &str) {
        std::fs::write(root.join("model.py"), script).unwrap();
        note_written(root).unwrap();
    }

    fn replaced(root: &Path) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(replaced_dir(root)) else {
            return Vec::new();
        };
        entries
            .map(|e| e.unwrap().path())
            .filter(|path| path.is_file())
            .map(|path| std::fs::read_to_string(path).unwrap())
            .collect()
    }

    #[test]
    fn a_stopped_turn_leaves_the_script_and_outputs_as_they_were() {
        let dir = project();
        let root = dir.path();
        assert!(!put_back(root).unwrap(), "no turn");
        begin(root).unwrap();
        turn_writes(root, "leg = 77\n");
        std::fs::write(root.join("output/model.stl"), "new").unwrap();
        std::fs::write(root.join("output/plate-2.3mf"), "new").unwrap();
        assert!(put_back(root).unwrap());
        assert_eq!(text(root, "model.py").as_deref(), Some(BEFORE));
        assert_eq!(text(root, "output/model.stl").as_deref(), Some("old"));
        assert!(!root.join("output/plate-2.3mf").exists());
        assert_eq!(replaced(root), ["leg = 77\n"]);
        assert!(!held_dir(root).exists());
    }

    #[test]
    fn what_a_stop_replaces_in_output_is_kept_under_its_name() {
        let dir = project();
        let root = dir.path();
        std::fs::write(root.join("output/notes.3mf"), "mine").unwrap();
        begin(root).unwrap();
        std::fs::write(root.join("output/model.stl"), "new").unwrap();
        std::fs::write(root.join("output/notes.3mf"), "changed").unwrap();
        std::fs::write(root.join("output/extra.3mf"), "added").unwrap();
        put_back(root).unwrap();
        assert_eq!(text(root, "output/notes.3mf").as_deref(), Some("mine"));
        assert!(!root.join("output/extra.3mf").exists());
        let aside = std::fs::read_dir(replaced_dir(root))
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|path| path.is_dir())
            .unwrap();
        for (name, content) in [
            ("model.stl", "new"),
            ("notes.3mf", "changed"),
            ("extra.3mf", "added"),
        ] {
            assert_eq!(std::fs::read_to_string(aside.join(name)).unwrap(), content);
        }
    }

    #[test]
    fn a_script_and_part_the_first_turn_created_are_removed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("output")).unwrap();
        begin(root).unwrap();
        turn_writes(root, "half\n");
        std::fs::write(root.join("output/model.3mf"), "half").unwrap();
        put_back(root).unwrap();
        assert!(!root.join("model.py").exists());
        assert!(!root.join("output/model.3mf").exists());
        assert_eq!(replaced(root), ["half\n"]);
    }

    #[test]
    fn a_cut_off_turn_is_put_back_when_the_script_is_what_it_wrote() {
        let dir = project();
        let root = dir.path();
        begin(root).unwrap();
        turn_writes(root, "leg = 77\n");
        assert_eq!(recover(root), Recovery::PutBack);
        assert_eq!(text(root, "model.py").as_deref(), Some(BEFORE));
        assert_eq!(recover(root), Recovery::Nothing);
    }

    #[test]
    fn a_script_changed_after_the_turn_stays_and_the_copy_is_kept() {
        let dir = project();
        let root = dir.path();
        begin(root).unwrap();
        turn_writes(root, "leg = 77\n");
        std::fs::write(root.join("model.py"), "leg = 90\n").unwrap();
        assert!(matches!(recover(root), Recovery::Left(_)));
        assert_eq!(text(root, "model.py").as_deref(), Some("leg = 90\n"));
        assert_eq!(replaced(root), [BEFORE]);
    }

    #[test]
    fn a_newer_version_keeps_the_script() {
        let dir = project();
        let root = dir.path();
        begin(root).unwrap();
        turn_writes(root, "leg = 77\n");
        let mut history = Vec::new();
        let now = time::OffsetDateTime::now_utc();
        versions::record(root, &mut history, "elsewhere", None, now).unwrap();
        assert!(matches!(recover(root), Recovery::Left(_)));
        assert_eq!(text(root, "model.py").as_deref(), Some("leg = 77\n"));
    }

    #[test]
    fn an_incomplete_copy_changes_nothing() {
        for with_record in [false, true] {
            let dir = project();
            let root = dir.path();
            if with_record {
                begin(root).unwrap();
                std::fs::write(held_dir(root).join("model.py"), "le").unwrap();
                turn_writes(root, "leg = 77\n");
            } else {
                std::fs::create_dir_all(held_dir(root)).unwrap();
                std::fs::write(root.join("model.py"), "leg = 77\n").unwrap();
            }
            assert_eq!(recover(root), Recovery::Nothing);
            assert_eq!(text(root, "model.py").as_deref(), Some("leg = 77\n"));
            assert!(!held_dir(root).exists());
        }
    }

    #[test]
    fn a_put_back_that_fails_keeps_the_copy() {
        let dir = project();
        let root = dir.path();
        begin(root).unwrap();
        turn_writes(root, "half\n");
        std::fs::write(replaced_dir(root), "in the way").unwrap();
        assert!(put_back(root).is_err());
        assert_eq!(recover(root), Recovery::Failed);
        assert_eq!(
            text(root, ".cadstudio/turn/model.py").as_deref(),
            Some(BEFORE)
        );
    }
}
