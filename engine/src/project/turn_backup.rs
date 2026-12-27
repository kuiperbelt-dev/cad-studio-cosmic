//! model.py as a turn found it, kept until the turn ends, so that a stopped
//! or cut-off turn leaves the part as it was. What the turn had written is
//! kept in `.cadstudio/replaced/`.

use std::path::{Path, PathBuf};

use crate::project::folder::{self, OUTPUT_DIR};

fn held(root: &Path) -> PathBuf {
    folder::support_dir(root).join("turn")
}

/// A turn is about to run. A project without a model.py is recorded as such.
pub fn begin(root: &Path) -> std::io::Result<()> {
    let dir = held(root);
    end(root)?;
    std::fs::create_dir_all(&dir)?;
    let script = folder::model_script(root);
    if script.exists() {
        std::fs::copy(script, folder::model_script(&dir))?;
    }
    Ok(())
}

/// The turn ran to its own end: what it wrote stays.
pub fn end(root: &Path) -> std::io::Result<()> {
    let dir = held(root);
    if dir.is_dir() {
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

/// Keep a script that is about to be replaced.
pub(super) fn set_aside(root: &Path, script: &[u8]) -> std::io::Result<()> {
    let replaced = folder::support_dir(root).join("replaced");
    std::fs::create_dir_all(&replaced)?;
    let stamp = time::OffsetDateTime::now_utc().unix_timestamp_nanos();
    std::fs::write(replaced.join(format!("model-{stamp}.py")), script)
}

/// Put model.py back as the unfinished turn found it, and output/ too when
/// `version` (a version's folder) was recorded from that same script.
/// `false` when no turn was left unfinished. The record stays until [`end`].
pub fn roll_back(root: &Path, version: Option<&Path>) -> std::io::Result<bool> {
    let dir = held(root);
    if !dir.is_dir() {
        return Ok(false);
    }
    let script = folder::model_script(root);
    let before = std::fs::read(folder::model_script(&dir)).ok();
    let now = std::fs::read(&script).ok();
    if before == now {
        return Ok(true);
    }
    if let Some(now) = now {
        set_aside(root, &now)?;
    }
    match &before {
        Some(before) => crate::storage::atomic_write(&script, before)?,
        None => std::fs::remove_file(&script)?,
    }
    if let Some(version) = version
        && before.is_some()
        && std::fs::read(folder::model_script(version)).ok() == before
    {
        for entry in std::fs::read_dir(version.join(OUTPUT_DIR))? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                std::fs::copy(
                    entry.path(),
                    folder::output_dir(root).join(entry.file_name()),
                )?;
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_turn_leaves_the_script_and_outputs_as_they_were() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let version = root.join("v1");
        for (base, stl) in [(root.to_path_buf(), "new"), (version.clone(), "old")] {
            std::fs::create_dir_all(base.join("output")).unwrap();
            std::fs::write(base.join("model.py"), "leg = 57\n").unwrap();
            std::fs::write(base.join("output/model.stl"), stl).unwrap();
        }
        assert!(!roll_back(root, Some(&version)).unwrap(), "no turn");
        begin(root).unwrap();
        std::fs::write(root.join("model.py"), "leg = 77\n").unwrap();
        assert!(roll_back(root, Some(&version)).unwrap());
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        assert_eq!(read("model.py"), "leg = 57\n");
        assert_eq!(read("output/model.stl"), "old");
        let kept = std::fs::read_dir(root.join(".cadstudio/replaced")).unwrap();
        let kept: Vec<_> = kept
            .map(|e| std::fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        assert_eq!(kept, ["leg = 77\n"], "what was written is not lost");
        end(root).unwrap();
        assert!(!roll_back(root, None).unwrap());
    }

    #[test]
    fn a_script_the_turn_created_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();
        begin(dir.path()).unwrap();
        std::fs::write(dir.path().join("model.py"), "half\n").unwrap();
        roll_back(dir.path(), None).unwrap();
        assert!(!dir.path().join("model.py").exists());
    }
}
