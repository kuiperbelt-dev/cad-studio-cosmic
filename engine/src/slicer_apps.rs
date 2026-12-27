//! The installed applications that open 3MF files, read from the desktop
//! entries of the user's machine (the host's, inside a Flatpak), and how to
//! open a file with one of them.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::host::{self, HostCommand};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlicerApp {
    /// The desktop file id, as `orca-slicer.desktop`.
    pub id: String,
    pub name: String,
}

/// Prints every desktop entry under each argument's `applications/` as
/// `relative path NUL contents NUL`.
const LIST_SCRIPT: &str = r#"for dir do
  [ -d "$dir/applications" ] || continue
  find -L "$dir/applications" -type f -name '*.desktop' -exec sh -c '
    root=$1; shift
    for file do printf "%s\0" "${file#"$root"/}"; cat "$file"; printf "\0"; done
  ' sh "$dir/applications" {} +
done"#;

/// The applications installed on this machine that open 3MF files. Reads the
/// disk (through the host inside a Flatpak), so call it off the UI thread.
pub fn installed() -> Vec<SlicerApp> {
    discover(&data_dirs(&host::base_env()))
}

/// The XDG data directories in precedence order, the Flatpak exports of the
/// user and of the system among them.
pub fn data_dirs(env: &HashMap<String, String>) -> Vec<PathBuf> {
    let value = |key: &str| env.get(key).filter(|value| !value.is_empty());
    let home = value("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| value("HOME").map(|home| Path::new(home).join(".local/share")));
    let system = value("XDG_DATA_DIRS")
        .map(String::as_str)
        .unwrap_or("/usr/local/share:/usr/share");
    let mut dirs: Vec<PathBuf> = Vec::new();
    let exports = home.as_ref().map(|home| home.join("flatpak/exports/share"));
    let listed = home
        .into_iter()
        .chain(exports)
        .chain(std::env::split_paths(system))
        .chain([PathBuf::from("/var/lib/flatpak/exports/share")]);
    for dir in listed {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The 3MF applications under `dirs`, by name. An entry in an earlier
/// directory replaces one with the same id in a later one.
pub fn discover(dirs: &[PathBuf]) -> Vec<SlicerApp> {
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    // one directory at a time: precedence is the order of `dirs`
    for dir in dirs {
        let Ok(output) = HostCommand::new("sh")
            .args(["-c", LIST_SCRIPT, "sh"])
            .arg(dir)
            .into_std()
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        else {
            continue;
        };
        let mut fields = output.stdout.split(|&byte| byte == 0);
        while let (Some(path), Some(body)) = (fields.next(), fields.next()) {
            let id = String::from_utf8_lossy(path).replace('/', "-");
            if seen.insert(id.clone())
                && let Some(name) = slicer_name(&String::from_utf8_lossy(body))
            {
                apps.push(SlicerApp { id, name });
            }
        }
    }
    apps.sort_by_cached_key(|app| (app.name.to_lowercase(), app.id.clone()));
    apps
}

/// The entry's name when it is a visible application that opens 3MF files.
fn slicer_name(entry: &str) -> Option<String> {
    let keys: HashMap<&str, &str> = entry
        .lines()
        .map(str::trim)
        .skip_while(|line| *line != "[Desktop Entry]")
        .skip(1)
        .take_while(|line| !line.starts_with('['))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .collect();
    let set = |key: &str| keys.get(key) == Some(&"true");
    let opens_3mf = keys.get("MimeType")?.split(';').any(|mime| {
        let mime = mime.to_ascii_lowercase();
        mime.contains("3mf") || mime.contains("3dmanufacturing")
    });
    if !opens_3mf || set("Hidden") || set("NoDisplay") {
        return None;
    }
    keys.get("Name")
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string())
}

/// The application the stored setting names, if it is still installed.
/// `None` means the system default.
pub fn stored<'a>(setting: Option<&str>, apps: &'a [SlicerApp]) -> Option<&'a SlicerApp> {
    apps.iter().find(|app| Some(app.id.as_str()) == setting)
}

/// Desktop ids of slicers contain one of these; other programs that open 3MF
/// files (previewers, CAD tools) do not.
const SLICERS: [&str; 16] = [
    "orca",
    "bambu",
    "prusa",
    "cura",
    "slic3r",
    "superslicer",
    "anycubic",
    "creality",
    "lychee",
    "chitubox",
    "qidi",
    "ideamaker",
    "elegoo",
    "flashprint",
    "luban",
    "simplify3d",
];

fn is_slicer(app: &SlicerApp) -> bool {
    let id = app.id.to_ascii_lowercase();
    SLICERS.iter().any(|name| id.contains(name))
}

/// What "Open in Slicer" opens with: the application the settings name, else
/// the system's default for 3MF files when that is a slicer, else the first
/// slicer installed. `None` when there is no slicer.
pub fn slicer_for<'a>(
    setting: Option<&str>,
    default: Option<&str>,
    apps: &'a [SlicerApp],
) -> Option<&'a SlicerApp> {
    stored(setting, apps)
        .or_else(|| stored(default, apps).filter(|app| is_slicer(app)))
        .or_else(|| apps.iter().find(|app| is_slicer(app)))
}

/// The desktop id the system opens 3MF files with. Call it off the UI thread.
pub fn system_default() -> Option<String> {
    let output = HostCommand::new("xdg-mime")
        .args(["query", "default", "model/3mf"])
        .into_std()
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let id = String::from_utf8_lossy(&output.stdout).trim().to_string();
    (!id.is_empty()).then_some(id)
}

/// Opens `file` with the application `id`, on the user's machine; the program
/// keeps running after the app quits.
pub fn launch_command(id: &str, file: &Path) -> HostCommand {
    HostCommand::new("gtk-launch").arg(id).arg(file).detached()
}
