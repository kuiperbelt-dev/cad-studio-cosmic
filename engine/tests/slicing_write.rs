//! Projects written from plates, read back with the slicer project reader
//! and opened as archives.

use engine::parsing::slicer::{Plate, parse_slicer_project};
use engine::parsing::{Part, TriangleColor};
use engine::printers::Slicer;
use engine::slicing::presets::{Preset, Target};
use engine::slicing::write::{WriteError, slot_colors, write_project};
use serde_json::{Value, json};
use std::io::Read as _;

mod orca_split;

const RED: TriangleColor = Some([0xff, 0x00, 0x00]);
const BLUE: TriangleColor = Some([0x00, 0x00, 0xff]);
const GRAY: TriangleColor = Some([0x80, 0x80, 0x80]);

fn preset(name: &str, settings: Value) -> Preset {
    Preset {
        name: name.into(),
        settings: settings.as_object().unwrap().clone(),
        filament_id: None,
        inherits: None,
        overrides: Vec::new(),
    }
}

fn target() -> Target {
    Target {
        slicer: Slicer::BambuStudio,
        printer: preset(
            "Printer 0.4 nozzle",
            // its tower is planned by the estimate alone, as Bambu's
            json!({"printable_area": ["0x0", "200x0", "200x100", "0x100"],
                   "nozzle_diameter": ["0.4"], "wipe_tower_type": "type1",
                   "shared": "printer"}),
        ),
        process: preset("Fine", json!({"layer_height": "0.2", "shared": "process"})),
        filament: Preset {
            filament_id: Some("GF1".into()),
            ..preset(
                "PLA",
                json!({"filament_extruder_variant": ["Standard", "High"],
                       "nozzle_temperature": ["220", "230"], "filament_type": ["PLA"],
                       "filament_contact_safe": "1"}),
            )
        },
        filaments: Default::default(),
        missing: Vec::new(),
        bed: [200.0, 100.0],
        origin: [0.0, 0.0],
        reach: [[0.0, 0.0], [200.0, 100.0]],
        bed_type: "Textured PEI Plate".into(),
    }
}

/// One triangle per color given, each 10 mm further along x.
fn part(name: &str, at: [f32; 3], colors: &[TriangleColor]) -> Part {
    let positions = (0..colors.len())
        .flat_map(|i| {
            let x = at[0] + 10.0 * i as f32;
            [
                [x, at[1], at[2]],
                [x + 5.0, at[1], at[2]],
                [x, at[1] + 5.0, at[2] + 2.5],
            ]
        })
        .collect();
    Part {
        name: name.into(),
        positions,
        triangle_colors: colors.to_vec(),
    }
}

fn plate(name: &str, parts: Vec<Part>) -> Plate {
    Plate {
        name: name.into(),
        parts,
    }
}

fn entry(bytes: &[u8], name: &str) -> String {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut text = String::new();
    zip.by_name(name)
        .unwrap()
        .read_to_string(&mut text)
        .unwrap();
    text
}

fn settings(bytes: &[u8]) -> Value {
    serde_json::from_str(&entry(bytes, "Metadata/project_settings.config")).unwrap()
}

#[test]
fn plates_read_back_as_they_were_written() {
    for count in [1usize, 2, 3, 5] {
        let plates: Vec<Plate> = (0..count)
            .map(|i| {
                let i_mm = i as f32;
                plate(
                    &format!("plate {i}"),
                    vec![
                        part("red", [-40.0 + i_mm, -20.0, 0.0], &[RED]),
                        part("two-tone", [-3.25, 7.5 + i_mm, 0.0], &[BLUE, RED]),
                    ],
                )
            })
            .collect();
        let bytes = write_project(&plates, &target()).unwrap();
        let read = parse_slicer_project(&bytes).unwrap().unwrap();
        assert_eq!(read.bed, Some([200.0, 100.0]));
        assert_eq!(read.plates.len(), count);
        for (wrote, read) in plates.iter().zip(&read.plates) {
            assert_eq!(read.name, wrote.name);
            assert_eq!(read.parts.len(), 2, "{count} plates");
            for (wrote, read) in wrote.parts.iter().zip(&read.parts) {
                assert_eq!(read.name, wrote.name);
                assert_eq!(read.triangle_colors, wrote.triangle_colors);
                assert_eq!(read.positions.len(), wrote.positions.len());
                for (a, b) in wrote.positions.iter().zip(&read.positions) {
                    for axis in 0..3 {
                        assert!(
                            (a[axis] - b[axis]).abs() < 1e-3,
                            "{count} plates: {a:?} {b:?}"
                        );
                    }
                }
            }
        }
    }
}

/// Four plates of a 200 x 100 bed: two columns 240 apart, rows 120 apart.
#[test]
fn items_stand_on_the_slicers_grid() {
    let plates: Vec<Plate> = (0..4)
        .map(|_| plate("", vec![part("p", [0.0; 3], &[RED])]))
        .collect();
    let model = entry(
        &write_project(&plates, &target()).unwrap(),
        "3D/3dmodel.model",
    );
    for spot in ["100 50 0", "340 50 0", "100 -70 0", "340 -70 0"] {
        assert!(
            model.contains(&format!(r#"transform="1 0 0 0 1 0 0 0 1 {spot}""#)),
            "{spot}"
        );
    }
    assert!(model.contains(r#"<metadata name="Application">BambuStudio-02.09.01.70</metadata>"#));
}

/// A closed tetrahedron of one color beside `x`, its sides `size` mm long.
fn solid(x: f32, size: f32, color: TriangleColor) -> Part {
    let corner = |i: usize| {
        [
            [x, 0.0, 0.0],
            [x + size, 0.0, 0.0],
            [x, size, 0.0],
            [x, 0.0, size],
        ][i]
    };
    Part {
        name: "solid".into(),
        positions: [[0, 2, 1], [0, 1, 3], [1, 2, 3], [0, 3, 2]]
            .iter()
            .flat_map(|face| face.map(corner))
            .collect(),
        triangle_colors: vec![color; 4],
    }
}

/// The parts' triangles in one part.
fn joined(parts: &[Part]) -> Part {
    let mut all = parts[0].clone();
    for part in &parts[1..] {
        all.positions.extend(&part.positions);
        all.triangle_colors.extend(&part.triangle_colors);
    }
    all
}

#[test]
fn a_part_of_solid_colors_is_one_object_with_a_mesh_each() {
    let part = joined(&[solid(0.0, 5.0, RED), solid(20.0, 5.0, BLUE)]);
    let bytes = write_project(&[plate("", vec![part])], &target()).unwrap();
    let model = entry(&bytes, "3D/3dmodel.model");
    assert_eq!(model.matches("<item ").count(), 1);
    assert_eq!(model.matches("<mesh>").count(), 2);
    assert_eq!(model.matches("<component ").count(), 2);
    assert!(!model.contains("paint_color"));
    let config = entry(&bytes, "Metadata/model_settings.config");
    assert_eq!(config.matches("<object ").count(), 1);
    assert!(config.contains(r#"<part id="1""#) && config.contains(r#"<part id="2""#));
    assert!(config.contains(r#"<metadata key="extruder" value="2"/></part>"#));
}

/// A closed solid with some faces in another color has no solid per color.
#[test]
fn colors_that_are_not_solids_are_painted_on_one_mesh() {
    let mut part = solid(0.0, 10.0, RED);
    // the slanted face, the largest, in a second color and another in a third
    part.triangle_colors = vec![RED, RED, BLUE, GRAY];
    let bytes = write_project(&[plate("", vec![part.clone()])], &target()).unwrap();
    let model = entry(&bytes, "3D/3dmodel.model");
    assert_eq!(model.matches("<mesh>").count(), 1);
    assert_eq!(model.matches("<vertex ").count(), 4);
    let paint: Vec<Option<&str>> = model
        .lines()
        .filter(|line| line.starts_with("<triangle "))
        .map(|line| {
            let (_, rest) = line.split_once(r#"paint_color=""#)?;
            rest.split('"').next()
        })
        .collect();
    // red covers the most, so the mesh prints in slot 1 and carries the rest
    assert_eq!(paint, [None, None, Some("8"), Some("0C")]);
    let config = entry(&bytes, "Metadata/model_settings.config");
    assert!(config.contains(r#"<metadata key="extruder" value="1"/></part>"#));
    let read = parse_slicer_project(&bytes).unwrap().unwrap();
    assert_eq!(
        read.plates[0].parts[0].triangle_colors,
        part.triangle_colors
    );
    assert_eq!(
        read.plates[0].parts[0].positions.len(),
        part.positions.len()
    );
}

#[test]
fn slots_follow_first_use_with_uncolored_first() {
    let colored = [plate(
        "",
        vec![
            part("a", [0.0; 3], &[BLUE]),
            part("b", [0.0; 3], &[RED, BLUE]),
        ],
    )];
    assert_eq!(slot_colors(&colored), [[0, 0, 255], [255, 0, 0]]);
    let mixed = [plate(
        "",
        vec![
            part("a", [0.0; 3], &[RED]),
            part("b", [0.0, 20.0, 0.0], &[None, BLUE]),
        ],
    )];
    assert_eq!(
        slot_colors(&mixed),
        [[128, 128, 128], [255, 0, 0], [0, 0, 255]]
    );
    let bytes = write_project(&mixed, &target()).unwrap();
    assert_eq!(
        settings(&bytes)["filament_colour"],
        json!(["#808080", "#FF0000", "#0000FF"])
    );
    let read = parse_slicer_project(&bytes).unwrap().unwrap();
    assert_eq!(read.plates[0].parts[0].triangle_colors, [RED]);
    assert_eq!(read.plates[0].parts[1].triangle_colors, [GRAY, BLUE]);
}

#[test]
fn settings_hold_the_presets_with_the_filament_once_per_slot() {
    let plates = [
        plate("", vec![part("a", [0.0; 3], &[RED])]),
        plate("", vec![part("b", [0.0; 3], &[BLUE])]),
        plate("", vec![part("c", [0.0; 3], &[RED])]),
    ];
    let bytes = write_project(&plates, &target()).unwrap();
    let text = entry(&bytes, "Metadata/project_settings.config");
    assert!(text.lines().count() > 20, "one long line is not readable");
    let settings = settings(&bytes);
    for (key, value) in [
        ("layer_height", json!("0.2")),
        ("shared", json!("process")),
        ("nozzle_temperature", json!(["220", "230", "220", "230"])),
        ("filament_type", json!(["PLA", "PLA"])),
        ("filament_contact_safe", json!(["1", "1"])),
        ("filament_settings_id", json!(["PLA", "PLA"])),
        ("filament_ids", json!(["GF1", "GF1"])),
        ("filament_self_index", json!(["1", "1", "2", "2"])),
        ("flush_volumes_matrix", json!(["0", "140", "140", "0"])),
        ("flush_volumes_vector", json!(["140", "140", "140", "140"])),
        ("inherits_group", json!(["", "", "", ""])),
        ("printer_settings_id", json!("Printer 0.4 nozzle")),
        ("print_settings_id", json!("Fine")),
        ("curr_bed_type", json!("Textured PEI Plate")),
        ("wipe_tower_x", json!(["25", "25", "25"])),
        ("from", json!("project")),
        ("version", json!("02.09.01.70")),
    ] {
        assert_eq!(settings[key], value, "{key}");
    }
}

/// On a 200 x 100 bed the tower's corners are x 25 or 109, y 12 or 42.
#[test]
fn each_plates_prime_tower_takes_a_corner_its_parts_leave_free() {
    // a part over the given rectangle, measured from the bed's middle
    let over = |x: [f32; 2], y: [f32; 2]| Part {
        name: "p".into(),
        positions: vec![[x[0], y[0], 0.0], [x[1], y[0], 0.0], [x[1], y[1], 0.0]],
        triangle_colors: vec![RED],
    };
    let front_left = over([-80.0, -70.0], [-40.0, -30.0]);
    let back_left = over([-80.0, -70.0], [30.0, 40.0]);
    let front_right = over([70.0, 80.0], [-40.0, -30.0]);
    let everywhere = over([-90.0, 90.0], [-45.0, 45.0]);
    let plates = [
        plate("", vec![over([-5.0, 5.0], [-5.0, 5.0])]),
        plate("", vec![front_left.clone()]),
        plate("", vec![front_left.clone(), back_left.clone()]),
        plate("", vec![front_left, back_left, front_right]),
        plate("", vec![everywhere]),
    ];
    let settings = settings(&write_project(&plates, &target()).unwrap());
    assert_eq!(
        settings["wipe_tower_x"],
        json!(["25", "25", "109", "109", "25"])
    );
    assert_eq!(
        settings["wipe_tower_y"],
        json!(["12", "42", "12", "42", "12"])
    );
}

#[test]
fn names_survive_whatever_they_hold() {
    let name = r#"Lid & "pin" <2> 'x' Ünïcode 蓋"#;
    let plates = [plate(name, vec![part(name, [0.0; 3], &[RED])])];
    let bytes = write_project(&plates, &target()).unwrap();
    let read = parse_slicer_project(&bytes).unwrap().unwrap();
    assert_eq!(read.plates[0].name, name);
    assert_eq!(read.plates[0].parts[0].name, name);

    let plates = [plate("", vec![part("a\u{1}b", [0.0; 3], &[RED])])];
    let bytes = write_project(&plates, &target()).unwrap();
    let read = parse_slicer_project(&bytes).unwrap().unwrap();
    assert_eq!(read.plates[0].parts[0].name, "a b");
}

#[test]
fn what_cannot_be_printed_is_refused() {
    let write = |plates: &[Plate]| write_project(plates, &target()).unwrap_err();
    let ok = || part("ok", [0.0; 3], &[RED]);
    assert!(matches!(write(&[]), WriteError::NoPlates));
    assert!(matches!(
        write(&[plate("", vec![ok()]), plate("", vec![])]),
        WriteError::EmptyPlate(2)
    ));
    let line = Part {
        name: "line".into(),
        positions: vec![[0.0; 3]; 3],
        triangle_colors: vec![None],
    };
    assert!(matches!(
        write(&[plate("", vec![ok(), line])]),
        WriteError::EmptyPart(name) if name == "line"
    ));
    let lost = part("lost", [f32::NAN, 0.0, 0.0], &[RED]);
    assert!(matches!(
        write(&[plate("", vec![lost])]),
        WriteError::NotANumber(name) if name == "lost"
    ));
}

/// One triangle over `x` and `y`, rising from height `z[0]` to `z[1]`.
fn sheet(name: &str, x: [f32; 2], y: [f32; 2], z: [f32; 2], color: TriangleColor) -> Part {
    Part {
        name: name.into(),
        positions: vec![[x[0], y[0], z[0]], [x[1], y[0], z[0]], [x[0], y[1], z[1]]],
        triangle_colors: vec![color],
    }
}

/// The names of the objects, in order, with the names of their volumes.
fn objects(bytes: &[u8]) -> Vec<(String, Vec<String>)> {
    let config = entry(bytes, "Metadata/model_settings.config");
    let name = |line: &str| {
        let (_, rest) = line.split_once(r#"key="name" value=""#).unwrap();
        rest.split_once('"').unwrap().0.to_string()
    };
    config
        .split("<object ")
        .skip(1)
        .map(|object| {
            let object = object.split("</object>").next().unwrap();
            let own = name(object.split("<part ").next().unwrap());
            (own, object.split("<part ").skip(1).map(name).collect())
        })
        .collect()
}

#[test]
fn the_parts_of_a_print_are_one_object_named_after_the_largest() {
    let parts = vec![
        sheet("letter", [0.0, 10.0], [0.0, 10.0], [1.6, 3.0], BLUE),
        sheet("alone", [60.0, 70.0], [0.0, 10.0], [0.0, 1.0], RED),
        sheet("backing", [-20.0, 40.0], [-10.0, 20.0], [0.0, 1.6], RED),
    ];
    let bytes = write_project(&[plate("", parts.clone())], &target()).unwrap();
    let names = |parts: &[&str]| parts.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(
        objects(&bytes),
        [
            ("backing".into(), names(&["letter", "backing"])),
            ("alone".into(), names(&["alone"])),
        ]
    );
    assert_eq!(
        entry(&bytes, "3D/3dmodel.model").matches("<item ").count(),
        2
    );

    // every part keeps its place and color
    let read = parse_slicer_project(&bytes).unwrap().unwrap();
    let read: Vec<([f32; 3], TriangleColor)> = read.plates[0]
        .parts
        .iter()
        .flat_map(|part| {
            let corners = part.positions.chunks_exact(3);
            corners
                .zip(&part.triangle_colors)
                .flat_map(|(corners, &color)| corners.iter().map(move |&p| (p, color)))
        })
        .collect();
    let wrote = [&parts[0], &parts[2], &parts[1]];
    let wrote: Vec<([f32; 3], TriangleColor)> = wrote
        .iter()
        .flat_map(|part| {
            let color = part.triangle_colors[0];
            part.positions.iter().map(move |&p| (p, color))
        })
        .collect();
    assert_eq!(read.len(), wrote.len());
    for ((a, a_color), (b, b_color)) in read.iter().zip(&wrote) {
        assert_eq!(a_color, b_color);
        assert!((0..3).all(|i| (a[i] - b[i]).abs() < 1e-3), "{a:?} {b:?}");
    }
}

/// A bed outline starting off zero moves every plate with it.
#[test]
fn a_bed_that_does_not_start_at_zero_is_centered_where_it_lies() {
    let mut target = Target {
        origin: [-100.0, -50.0],
        reach: [[-100.0, -50.0], [100.0, 50.0]],
        ..target()
    };
    let area = json!(["-100x-50", "100x-50", "100x50", "-100x50"]);
    target
        .printer
        .settings
        .insert("printable_area".into(), area);
    let plates = [plate("", vec![part("p", [-20.0, 10.0, 0.0], &[RED])])];
    let bytes = write_project(&plates, &target).unwrap();
    assert!(entry(&bytes, "3D/3dmodel.model").contains(r#"transform="1 0 0 0 1 0 0 0 1 0 0 0""#));
    let settings = settings(&bytes);
    assert_eq!(settings["wipe_tower_x"], json!(["-75"]));
    assert_eq!(settings["wipe_tower_y"], json!(["-38"]));
}

#[test]
fn two_nozzles_each_get_their_purge_volumes() {
    let mut target = target();
    target
        .printer
        .settings
        .insert("nozzle_diameter".into(), json!(["0.4", "0.4"]));
    let plates = [plate("", vec![part("a", [0.0; 3], &[RED, BLUE])])];
    let settings = settings(&write_project(&plates, &target).unwrap());
    assert_eq!(
        settings["flush_volumes_matrix"],
        json!(["0", "140", "140", "0", "0", "140", "140", "0"])
    );
    assert_eq!(settings["flush_multiplier"], json!(["1", "1"]));
}

/// Where the prime tower of one plate of three colors goes, with `process`
/// and `printer` settings added.
fn tower_at(plate_parts: Vec<Part>, printer: Value, process: Value) -> [f64; 2] {
    let mut target = target();
    for (preset, more) in [
        (&mut target.printer, printer),
        (&mut target.process, process),
    ] {
        for (key, value) in more.as_object().unwrap() {
            preset.settings.insert(key.clone(), value.clone());
        }
    }
    let written = settings(&write_project(&[plate("", plate_parts)], &target).unwrap());
    ["wipe_tower_x", "wipe_tower_y"].map(|key| written[key][0].as_str().unwrap().parse().unwrap())
}

fn three_colors() -> Vec<Part> {
    vec![part("p", [0.0; 3], &[RED, BLUE, GRAY])]
}

#[test]
fn the_tower_keeps_off_the_excluded_area() {
    let at = tower_at(
        three_colors(),
        json!({"bed_exclude_area": ["0x0", "60x0", "60x30", "0x30"]}),
        json!({}),
    );
    assert_eq!(at, [25.0, 42.0]);

    // a part ends 1 mm short of the usual corner, the brim reaches 3 mm out
    let slab = |x0: f32, x1: f32, color| Part {
        name: "p".into(),
        positions: vec![[x0, -36.0, 0.0], [x1, -36.0, 0.0], [x1, -30.0, 20.0]],
        triangle_colors: vec![color],
    };
    let parts = vec![slab(-96.0, -88.0, RED), slab(-84.0, -76.0, BLUE)];
    let [x, y] = tower_at(parts, json!({}), json!({}));
    assert!(x - 3.0 >= 24.0 || y - 3.0 >= 20.0, "{x} {y}");
}

/// An OrcaSlicer target whose filament has `variants` values where Orca keeps
/// one per variant, as many different ones as the lists hold.
fn orca_target(variants: usize, nozzles: usize) -> Target {
    let numbered =
        |from: usize, count: usize| Value::from_iter((0..count).map(|at| (from + at).to_string()));
    let mut target = target();
    target.slicer = Slicer::OrcaSlicer;
    target
        .printer
        .settings
        .insert("nozzle_diameter".into(), Value::from(vec!["0.4"; nozzles]));
    target.filament.settings = json!({
        "filament_extruder_variant": vec!["Direct Drive Standard"; variants],
        "nozzle_temperature": numbered(200, variants),
        "filament_max_volumetric_speed": numbered(10, variants),
        // fewer values than variants, and more: Orca's own loading of a
        // preset fills up and cuts such a list
        "fan_max_speed": ["25"],
        "filament_flow_ratio": numbered(1, variants + 1),
        "filament_type": ["PLA"],
        "filament_cost": ["20", "30"],
        "filament_contact_safe": "1",
        "compatible_printers": ["Printer 0.4 nozzle", "Printer 0.6 nozzle"],
    })
    .as_object()
    .unwrap()
    .clone();
    target
}

#[test]
fn every_slot_of_orca_gets_back_its_presets_values() {
    for (variants, nozzles) in [(6, 1), (1, 1), (4, 2), (1, 2)] {
        for colors in [&[RED][..], &[RED, BLUE, GRAY]] {
            let mut target = orca_target(variants, nozzles);
            if colors.len() == 1 {
                // one slot takes the lists as they stand
                target.filament.settings.remove("compatible_printers");
            }
            let plates = [plate("", vec![part("a", [0.0; 3], colors)])];
            let project = settings(&write_project(&plates, &target).unwrap());
            let case = format!(
                "{variants} variants, {nozzles} nozzles, {} slots",
                colors.len()
            );
            assert_eq!(
                orca_split::wrong(&project, &target.filament.settings),
                Vec::<String>::new(),
                "{case}"
            );
            assert_eq!(
                project["extruder_variant_list"],
                Value::from(vec!["Direct Drive Standard"; nozzles]),
                "{case}"
            );
        }
    }
}

#[test]
fn an_orca_printer_with_absolute_extrusion_gets_no_tower() {
    let mut target = orca_target(1, 1);
    target
        .printer
        .settings
        .insert("use_relative_e_distances".into(), json!("0"));
    let written = |colors: &[TriangleColor], target: &Target| {
        let plates = [plate("", vec![part("a", [0.0; 3], colors)])];
        settings(&write_project(&plates, target).unwrap())
    };
    let project = written(&[RED, BLUE], &target);
    assert_eq!(project["enable_prime_tower"], "0");
    assert_eq!(
        project["different_settings_to_system"][0],
        "enable_prime_tower"
    );
    assert_eq!(project["use_relative_e_distances"], "0");
    // one color takes no tower anyway
    assert_eq!(written(&[RED], &target).get("enable_prime_tower"), None);
    target
        .printer
        .settings
        .insert("use_relative_e_distances".into(), json!("1"));
    assert_eq!(
        written(&[RED, BLUE], &target).get("enable_prime_tower"),
        None
    );
}

#[test]
fn each_color_prints_in_its_own_filament() {
    let mut target = target();
    let petg = Preset {
        filament_id: Some("GF2".into()),
        ..preset(
            "PETG",
            json!({"filament_extruder_variant": ["Standard"], "nozzle_temperature": ["250"],
                   "filament_type": ["PETG"], "made_up_setting": ["50"]}),
        )
    };
    target.filaments.insert([0, 0, 255], petg);
    let plates = [plate(
        "",
        vec![
            part("a", [0.0; 3], &[RED]),
            part("b", [20.0, 0.0, 0.0], &[Some([0, 0, 255])]),
        ],
    )];
    let settings = settings(&write_project(&plates, &target).unwrap());
    assert_eq!(settings["filament_settings_id"], json!(["PLA", "PETG"]));
    assert_eq!(settings["filament_ids"], json!(["GF1", "GF2"]));
    assert_eq!(settings["filament_type"], json!(["PLA", "PETG"]));
    assert_eq!(settings["nozzle_temperature"], json!(["220", "230", "250"]));
    assert_eq!(settings["filament_self_index"], json!(["1", "1", "2"]));
    // a value for one alone would be read as the other's
    assert_eq!(settings.get("made_up_setting"), None);
}
