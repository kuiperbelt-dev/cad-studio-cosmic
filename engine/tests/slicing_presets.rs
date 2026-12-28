//! Installed slicer presets, over small preset trees built here.

use engine::project::materials::Materials;
use engine::slicing::presets::{PresetError, PresetLibrary, copy_profiles};
use serde_json::{Value, json};
use std::path::Path;

fn put(profiles: &Path, kind: &str, preset: Value) {
    let folder = profiles.join("BBL").join(kind);
    std::fs::create_dir_all(&folder).unwrap();
    let name = preset["name"].as_str().unwrap();
    std::fs::write(folder.join(format!("{name}.json")), preset.to_string()).unwrap();
}

fn printer(profiles: &Path, model: &str, nozzle: &str) {
    put(
        profiles,
        "machine",
        json!({"type": "machine", "name": format!("{model} {nozzle} nozzle"), "instantiation": "true",
               "printer_model": model, "nozzle_diameter": [nozzle]}),
    );
}

fn tree(build: impl FnOnce(&Path)) -> (tempfile::TempDir, Result<PresetLibrary, PresetError>) {
    let dir = tempfile::tempdir().unwrap();
    for kind in ["machine", "process", "filament"] {
        std::fs::create_dir_all(dir.path().join("BBL").join(kind)).unwrap();
    }
    build(dir.path());
    let library = PresetLibrary::open(dir.path());
    (dir, library)
}

fn library(build: impl FnOnce(&Path)) -> (tempfile::TempDir, PresetLibrary) {
    let (dir, library) = tree(build);
    (dir, library.unwrap())
}

#[test]
fn a_preset_is_its_parent_then_its_templates_then_itself() {
    let (_dir, library) = library(|at| {
        put(
            at,
            "filament",
            json!({"name": "base", "instantiation": "false", "filament_id": "F1",
                   "a": "base", "b": "base", "c": "base", "d": "base"}),
        );
        put(
            at,
            "filament",
            json!({"name": "middle", "inherits": "base", "b": "middle", "c": "middle", "d": "middle"}),
        );
        put(
            at,
            "filament",
            json!({"name": "one", "instantiation": "false", "c": "one", "d": "one", "e": "one"}),
        );
        put(at, "filament", json!({"name": "two", "e": "two"}));
        put(
            at,
            "filament",
            json!({"name": "leaf", "inherits": "middle", "include": ["one", "two"], "d": "leaf",
                   "type": "filament", "from": "system", "setting_id": "S",
                   "compatible_printers": ["x"]}),
        );
    });
    let leaf = library.filament("leaf").unwrap();
    assert_eq!(leaf.name, "leaf");
    assert_eq!(leaf.filament_id.as_deref(), Some("F1"));
    assert_eq!(
        Value::Object(leaf.settings),
        json!({"a": "base", "b": "middle", "c": "one", "d": "leaf", "e": "two"})
    );
}

#[test]
fn a_preset_built_from_itself_is_an_error() {
    let (_dir, library) = library(|at| {
        put(at, "process", json!({"name": "a", "inherits": "b"}));
        put(at, "process", json!({"name": "b", "include": ["a"]}));
    });
    assert!(matches!(library.process("a"), Err(PresetError::Cycle(_))));
}

#[test]
fn a_missing_parent_is_an_error_and_a_missing_template_is_skipped() {
    let (_dir, library) = library(|at| {
        put(at, "process", json!({"name": "orphan", "inherits": "gone"}));
        put(at, "process", json!({"name": "t", "kept": "v"}));
        put(
            at,
            "process",
            json!({"name": "short", "include": ["lost", "t"], "own": "o"}),
        );
    });
    match library.process("orphan") {
        Err(PresetError::Missing { name, .. }) => assert_eq!(name, "gone"),
        other => panic!("{other:?}"),
    }
    assert_eq!(
        Value::Object(library.process("short").unwrap().settings),
        json!({"kept": "v", "own": "o"})
    );
}

fn printers(at: &Path) {
    printer(at, "Bambu Lab H3C", "0.4");
    printer(at, "Bambu Lab H3C", "0.6");
    printer(at, "Bambu Lab P1S", "0.4");
    printer(at, "Bambu Lab A1", "0.4");
    printer(at, "Bambu Lab A1 mini", "0.4");
    printer(at, "Bambu Lab X1", "0.4");
    printer(at, "Bambu Lab X1 Carbon", "0.4");
    printer(at, "Bambu Lab Q9", "0.6");
    // the same model under two spellings of the brand
    printer(at, "Bambu Lab Z1", "0.4");
    printer(at, "Bambu Z1", "0.4");
    put(
        at,
        "machine",
        json!({"type": "machine", "name": "common", "instantiation": "false",
               "printer_model": "Bambu Lab P1S", "nozzle_diameter": ["0.4"]}),
    );
    put(
        at,
        "machine",
        json!({"type": "machine_model", "name": "Bambu Lab P1S"}),
    );
}

#[test]
fn a_printer_is_found_from_the_words_people_write() {
    let (_dir, library) = library(printers);
    for (wanted, found) in [
        ("H3C", "Bambu Lab H3C 0.4 nozzle"),
        (" bambu lab h3c ", "Bambu Lab H3C 0.4 nozzle"),
        ("Bambu H3C", "Bambu Lab H3C 0.4 nozzle"),
        ("H3C 0.6 nozzle", "Bambu Lab H3C 0.6 nozzle"),
        ("H3C, 0.6mm", "Bambu Lab H3C 0.6 nozzle"),
        ("Bambu Lab P1S", "Bambu Lab P1S 0.4 nozzle"),
        ("X1", "Bambu Lab X1 0.4 nozzle"),
        ("X1 Carbon", "Bambu Lab X1 Carbon 0.4 nozzle"),
        ("Q9 0.6", "Bambu Lab Q9 0.6 nozzle"),
        ("bambu z1 0.4 nozzle", "Bambu Z1 0.4 nozzle"),
        ("X1C", "Bambu Lab X1 Carbon 0.4 nozzle"),
        ("Bambu X1C", "Bambu Lab X1 Carbon 0.4 nozzle"),
        ("X1-Carbon", "Bambu Lab X1 Carbon 0.4 nozzle"),
        ("BambuLab P1S", "Bambu Lab P1S 0.4 nozzle"),
        ("A1mini", "Bambu Lab A1 mini 0.4 nozzle"),
        ("A1 Mini Combo", "Bambu Lab A1 mini 0.4 nozzle"),
        ("Bambu Lab P1S with AMS", "Bambu Lab P1S 0.4 nozzle"),
        ("P1S + AMS", "Bambu Lab P1S 0.4 nozzle"),
        ("H3C with 0.6 nozzle", "Bambu Lab H3C 0.6 nozzle"),
        ("H3C 0,6", "Bambu Lab H3C 0.6 nozzle"),
        ("P1S with AMS 2 Pro", "Bambu Lab P1S 0.4 nozzle"),
        ("P1S AMS 2 Pro Combo", "Bambu Lab P1S 0.4 nozzle"),
        ("P1S AMS lite", "Bambu Lab P1S 0.4 nozzle"),
        ("P1S 0.4, 0.4mm", "Bambu Lab P1S 0.4 nozzle"),
        ("H3C with a spare hotend, 0.6", "Bambu Lab H3C 0.6 nozzle"),
    ] {
        assert_eq!(library.find_printer(wanted), Some(found), "{wanted:?}");
    }
}

#[test]
fn an_ambiguous_or_unknown_printer_is_not_guessed() {
    let (_dir, library) = library(printers);
    for wanted in [
        "Z1", // two presets fit
        "",
        "Bambu Lab",
        "H3",
        "Carbon",
        "Prusa MK4",
        "H3C 0.8 nozzle",
        "Q9", // no 0.4 nozzle
        "P1S or H3C",
        "P1S 0.4, 0.6",
        "H3C 0.6, 0.4",
        "X1 Combo Carbon Pro",
        "H3C Combo Pro",
        "H3C AMS Combo Pro",
        "printer not specified",
    ] {
        assert_eq!(library.find_printer(wanted), None, "{wanted:?}");
    }
}

#[test]
fn a_target_takes_the_printers_defaults_bed_and_build_plate() {
    let (_dir, library) = library(|at| {
        put(
            at,
            "machine",
            json!({"name": "common", "printable_area": ["0x0", "330x0", "330x320", "0x320"]}),
        );
        put(
            at,
            "machine",
            json!({"type": "machine", "name": "P 0.4 nozzle", "instantiation": "true",
                   "inherits": "common", "printer_model": "P",
                   "default_print_profile": "fine", "default_filament_profile": ["pla"]}),
        );
        put(
            at,
            "machine",
            json!({"type": "machine_model", "name": "P", "default_bed_type": "Cool Plate"}),
        );
        put(
            at,
            "process",
            json!({"name": "fine", "layer_height": "0.1"}),
        );
        put(
            at,
            "filament",
            json!({"name": "pla", "filament_type": ["PLA"]}),
        );
    });
    let target = library.target("P 0.4 nozzle").unwrap();
    assert_eq!(target.bed, [330.0, 320.0]);
    assert_eq!(target.bed_type, "Cool Plate");
    assert_eq!(target.process.name, "fine");
    assert_eq!(target.filament.name, "pla");
}

#[test]
fn the_first_installed_presets_are_copied_where_the_app_can_read_them() {
    let dir = tempfile::tempdir().unwrap();
    let (absent, first, second) = (
        dir.path().join("absent"),
        dir.path().join("first"),
        dir.path().join("second"),
    );
    for (at, model) in [(&first, "One"), (&second, "Two")] {
        for kind in ["process", "filament"] {
            std::fs::create_dir_all(at.join("BBL").join(kind)).unwrap();
        }
        printer(at, model, "0.4");
    }
    let into = dir.path().join("copy");
    // what an earlier copy left behind
    printer(&into, "Old", "0.4");
    assert!(copy_profiles(&[absent.clone(), first, second], &into));
    assert_eq!(
        PresetLibrary::open(&into).unwrap().printers(),
        ["One 0.4 nozzle"]
    );
    assert!(!copy_profiles(&[absent], &into));
    // the earlier copy is still there, and nothing else
    assert_eq!(
        PresetLibrary::open(&into).unwrap().printers(),
        ["One 0.4 nozzle"]
    );
    let mut left: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    left.sort();
    assert_eq!(left, ["copy", "first", "second"]);
}

#[test]
fn a_filament_type_asked_for_finds_the_preset_that_fits_the_printer() {
    let (_dir, library) = library(|at| {
        put(
            at,
            "machine",
            json!({"type": "machine", "name": "P 0.4 nozzle", "instantiation": "true",
                   "printer_model": "P", "printable_area": ["0x0", "100x100"],
                   "default_print_profile": "fine", "default_filament_profile": ["Basic PLA"]}),
        );
        put(
            at,
            "machine",
            json!({"type": "machine_model", "name": "P", "default_materials": "Basic PLA;Zed PETG"}),
        );
        put(at, "process", json!({"name": "fine"}));
        for (name, kind, printer) in [
            ("Basic PLA", "PLA", "P 0.4 nozzle"),
            ("Another PETG", "PETG", "P 0.4 nozzle"),
            ("Generic PETG", "PETG", "P 0.4 nozzle"),
            ("Zed PETG", "PETG", "P 0.4 nozzle"),
            ("Another TPU", "TPU", "P 0.4 nozzle"),
            ("Generic TPU", "TPU", "P 0.4 nozzle"),
            ("Generic ABS", "ABS", "Q 0.4 nozzle"),
        ] {
            put(
                at,
                "filament",
                json!({"name": name, "filament_type": [kind], "compatible_printers": [printer]}),
            );
        }
    });
    let target = |default: Option<&str>, colors: &[&str]| {
        let materials = Materials {
            default: default.map(String::from),
            colors: (0u8..)
                .zip(colors)
                .map(|(at, kind)| ([at; 3], kind.to_string()))
                .collect(),
        };
        let target = library.target_in("P 0.4 nozzle", &materials).unwrap();
        let of = |at| target.filaments.get(&[at; 3]).map(|one| one.name.clone());
        (target.filament.name.clone(), of(0), of(1), target.missing)
    };
    let some = |name: &str| Some(name.to_string());
    assert_eq!(target(None, &[]), ("Basic PLA".into(), None, None, vec![]));
    assert_eq!(
        target(Some("petg"), &["TPU", "PLA"]),
        (
            "Zed PETG".into(),
            some("Generic TPU"),
            some("Basic PLA"),
            vec![]
        )
    );
    assert_eq!(
        target(Some("TPU"), &["ABS"]),
        (
            "Generic TPU".into(),
            some("Basic PLA"),
            None,
            vec!["ABS".into()]
        ),
        "the printer's own filament stands in"
    );
}
