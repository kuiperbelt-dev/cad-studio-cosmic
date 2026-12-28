//! The seven upstream `missingRequirements` branches (vendored
//! Project.swift:221-243), each with its precondition actually engineered
//! on disk. The notes are exact strings the agent-facing prompt shows.

use engine::project::manifest::Manifest;
use engine::project::outputs::{MissingCtx, expected_outputs, missing_requirements};
use std::path::PathBuf;

fn golden() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/golden")
}

/// The two directories every project holds (upstream `ProjectFolder`: the
/// root and its `output` subdir), borrowed into each [`MissingCtx`].
struct Project {
    root: PathBuf,
    output: PathBuf,
}

/// A project with the real on-disk layout (contract §85): `model.py` at the
/// project root, everything the script produces under `output/` — here all
/// seven expected outputs, the plate and two drawing pages (schematic.svg +
/// schematic-2.svg), the state in which `missing_requirements` reports
/// nothing.
fn complete_project() -> Project {
    let root = std::env::temp_dir().join(format!("cad-outputs-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(root.join("output")).unwrap();
    std::fs::write(root.join("model.py"), "# model\n").unwrap();
    for f in [
        "model.3mf",
        "model.stl",
        "model.step",
        "schematic.svg",
        "schematic.png",
        "schematic.pdf",
        "manifest.json",
        "schematic-2.svg",
        "plate.3mf",
    ] {
        std::fs::copy(golden().join(f), root.join("output").join(f)).unwrap();
    }
    Project {
        output: root.join("output"),
        root,
    }
}

fn manifest_at(p: &Project) -> Manifest {
    Manifest::load(&p.output.join("manifest.json")).unwrap()
}

fn ctx<'a>(
    p: &'a Project,
    parts: usize,
    printer: Option<&'a str>,
    man: Option<&'a Manifest>,
) -> MissingCtx<'a> {
    MissingCtx {
        project_root: &p.root,
        output_dir: &p.output,
        parts_count: parts,
        printer_model: printer,
        manifest: man,
    }
}

#[test]
fn expected_outputs_list_matches_contract() {
    assert_eq!(
        expected_outputs(),
        [
            "model.3mf",
            "model.stl",
            "model.step",
            "schematic.svg",
            "schematic.png",
            "schematic.pdf",
            "manifest.json",
        ]
    );
}

#[test]
fn missing_expected_outputs_and_plate_are_bare_names() {
    let p = complete_project();
    std::fs::remove_file(p.output.join("model.step")).unwrap();
    std::fs::remove_file(p.output.join("plate.3mf")).unwrap();
    let man = manifest_at(&p);
    let missing = missing_requirements(&ctx(&p, 2, Some("P1S"), Some(&man)));
    assert_eq!(
        missing,
        [
            "model.step".to_string(),
            "plate.3mf (print plate)".to_string()
        ]
    );
}
