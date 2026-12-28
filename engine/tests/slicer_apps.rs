//! Installed slicers read from desktop files in throwaway data directories.

use engine::slicer_apps::{SlicerApp, discover, launch_command};
use std::path::{Path, PathBuf};

fn data_dir(entries: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cad apps {}", uuid::Uuid::new_v4()));
    for (name, body) in entries {
        let path = dir.join("applications").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }
    dir
}

fn entry(name: &str, mime: &str, extra: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName={name}\nName[de]=Anders\nMimeType={mime}\n{extra}\n[Desktop Action new]\nName=Not this one\n"
    )
}

fn app(id: &str, name: &str) -> SlicerApp {
    SlicerApp {
        id: id.into(),
        name: name.into(),
    }
}

#[test]
fn applications_that_open_3mf_are_listed_by_name() {
    let orca = entry("Orca", "model/stl;model/3mf;", "");
    let bambu = entry("Bambu", "application/vnd.ms-3mfdocument;", "");
    let text = entry("Editor", "text/plain;", "");
    let hidden = entry("Gone", "model/3mf;", "Hidden=true");
    let quiet = entry("Handler", "model/3mf;", "NoDisplay=true");
    let dir = data_dir(&[
        ("orca.desktop", &orca),
        ("com.bambulab.Studio.desktop", &bambu),
        ("editor.desktop", &text),
        ("hidden.desktop", &hidden),
        ("handler.desktop", &quiet),
        ("vendor/nested.desktop", &entry("Zed", "model/3mf;", "")),
        ("notes.txt", &orca),
    ]);
    assert_eq!(
        discover(&[dir, PathBuf::from("/nonexistent")]),
        [
            app("com.bambulab.Studio.desktop", "Bambu"),
            app("orca.desktop", "Orca"),
            app("vendor-nested.desktop", "Zed"),
        ]
    );
}

#[test]
fn launching_names_the_desktop_id_and_the_file() {
    let command = launch_command("orca.desktop", Path::new("/p/a b.3mf")).into_std();
    assert_eq!(command.get_program(), "gtk-launch");
    assert_eq!(
        command.get_args().collect::<Vec<_>>(),
        ["orca.desktop", "/p/a b.3mf"]
    );
}

#[test]
fn only_a_slicer_is_opened_unasked() {
    use engine::slicer_apps::{SlicerApp, slicer_for};
    let app = |id: &str| SlicerApp {
        id: id.into(),
        name: id.into(),
    };
    let previewer = "org.example.Preview.desktop";
    let apps = [
        app(previewer),
        app("com.bambulab.BambuStudio.desktop"),
        app("orca-slicer.desktop"),
    ];
    let pick = |setting, default| slicer_for(setting, default, &apps).map(|a| a.id.as_str());
    assert_eq!(
        pick(None, Some(previewer)),
        Some("com.bambulab.BambuStudio.desktop")
    );
    assert_eq!(
        pick(None, Some("orca-slicer.desktop")),
        Some("orca-slicer.desktop")
    );
    // a program chosen in Settings is taken at its word
    assert_eq!(pick(Some(previewer), None), Some(previewer));
    assert!(slicer_for(None, Some(previewer), &apps[..1]).is_none());
}
