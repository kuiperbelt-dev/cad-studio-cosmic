//! What goes by the app's ID, taken over from the ID up to version 1.4.1:
//! the recent projects and window state, and in a Flatpak the settings too.
//! The old folders are only read, so the earlier version still works with
//! them. Folders named `cad-studio` do not go by the ID and are not touched.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use cosmic::Application;

use crate::app::CadStudio;

/// The ID up to version 1.4.1.
pub const BEFORE: &str = engine::python::env::ID_BEFORE;

/// Call before anything reads the settings or the recents.
pub fn take_over() {
    for (old, new) in folders(|name| std::env::var_os(name), dirs::config_dir()) {
        if let Err(error) = carry(&old, &new) {
            eprintln!(
                "{} cad-studio: the data of the earlier version was not taken over: {error}",
                time::OffsetDateTime::now_utc()
            );
        }
    }
}

/// Old and new place of each folder. `config` is the user's config folder as
/// this process sees it, which in a Flatpak is the sandbox's own.
fn folders(
    var: impl Fn(&str) -> Option<OsString>,
    config: Option<PathBuf>,
) -> Vec<(PathBuf, PathBuf)> {
    let home = var("HOME").map(PathBuf::from);
    let flatpak = var("FLATPAK_ID").is_some();
    let mut folders = Vec::new();
    // cosmic-config keeps a Flatpak's settings in the host's config folder.
    let cosmic = if flatpak {
        var("HOST_XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(home.as_ref()?.join(".config")))
    } else {
        config.clone()
    };
    if let Some(cosmic) = cosmic.map(|c| c.join("cosmic")) {
        folders.push((cosmic.join(BEFORE), cosmic.join(CadStudio::APP_ID)));
    }
    // A Flatpak's own folders are below its ID. The settings are read from
    // there; the Python environment is used where it lies (`env::venv_dir`).
    if let (true, Some(home), Some(config)) = (flatpak, home, config) {
        let old = home.join(".var/app").join(BEFORE).join("config");
        folders.push((old.join("cad-studio"), config.join("cad-studio")));
    }
    folders
}

/// Copy `old` to `new`, unless `new` is there already. The copy gets its name
/// only when it is complete.
fn carry(old: &Path, new: &Path) -> io::Result<()> {
    if !old.is_dir() || new.symlink_metadata().is_ok() {
        return Ok(());
    }
    let mut part = OsString::from(".");
    part.push(new.file_name().unwrap_or_default());
    part.push(format!(".{}.part", std::process::id()));
    let part = new.with_file_name(part);
    if let Some(parent) = new.parent() {
        fs::create_dir_all(parent)?;
    }
    let done = copy(old, &part).and_then(|()| fs::rename(&part, new));
    if done.is_err() {
        let _ = fs::remove_dir_all(&part);
        // another launch has done it in the meantime
        if new.is_dir() {
            return Ok(());
        }
    }
    done
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn take(home: &Path, flatpak: bool) {
        let sandbox = home.join(".var/app/dev.kuiperbelt.CadStudio/config");
        let (config, vars) = if flatpak {
            (sandbox, vec![("FLATPAK_ID", "dev.kuiperbelt.CadStudio")])
        } else {
            (home.join(".config"), Vec::new())
        };
        let var = |name: &str| match name {
            "HOME" => Some(home.as_os_str().to_owned()),
            _ => vars
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| OsString::from(value)),
        };
        for (old, new) in folders(var, Some(config)) {
            carry(&old, &new).unwrap();
        }
    }

    #[test]
    fn the_recents_are_copied_once_and_the_old_ones_stay() {
        let home = tempfile::tempdir().unwrap();
        let cosmic = home.path().join(".config/cosmic");
        let old = cosmic.join("net.brownhouse.CadStudio/v1/recents");
        let new = cosmic.join("dev.kuiperbelt.CadStudio/v1/recents");
        write(&old, "[\"/made/up\"]");
        take(home.path(), false);
        assert_eq!(fs::read_to_string(&new).unwrap(), "[\"/made/up\"]");
        assert_eq!(fs::read_to_string(&old).unwrap(), "[\"/made/up\"]");

        fs::write(&new, "[]").unwrap();
        take(home.path(), false);
        assert_eq!(
            fs::read_to_string(&new).unwrap(),
            "[]",
            "not over the newer"
        );
        assert_eq!(fs::read_dir(&cosmic).unwrap().count(), 2, "no part left");
    }

    #[test]
    fn a_first_install_makes_nothing() {
        let home = tempfile::tempdir().unwrap();
        take(home.path(), false);
        take(home.path(), true);
        assert_eq!(fs::read_dir(home.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_flatpak_takes_the_host_recents_and_the_old_sandbox_settings() {
        let home = tempfile::tempdir().unwrap();
        let apps = home.path().join(".var/app");
        write(
            &home
                .path()
                .join(".config/cosmic/net.brownhouse.CadStudio/v1/recents"),
            "[]",
        );
        write(
            &apps.join("net.brownhouse.CadStudio/config/cad-studio/settings.json"),
            "{}",
        );
        take(home.path(), true);
        assert!(
            home.path()
                .join(".config/cosmic/dev.kuiperbelt.CadStudio/v1/recents")
                .is_file()
        );
        assert!(
            apps.join("dev.kuiperbelt.CadStudio/config/cad-studio/settings.json")
                .is_file()
        );
    }
}
