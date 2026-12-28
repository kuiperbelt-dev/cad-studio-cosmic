use engine::parsing::threemf::{ThreemfError, parse_3mf};
use std::path::PathBuf;

fn fixture(p: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures")
        .join(p)
}
fn parse(p: &str) -> Vec<engine::parsing::Part> {
    parse_3mf(&std::fs::read(fixture(p)).unwrap()).unwrap()
}

#[test]
fn golden_two_named_colored_parts() {
    let parts = parse("golden/model.3mf");
    assert_eq!(parts.len(), 2, "one Part per build item");
    let by_name: std::collections::BTreeMap<&str, &engine::parsing::Part> =
        parts.iter().map(|p| (p.name.as_str(), p)).collect();
    let base = by_name.get("base").expect("name survived export");
    assert_eq!(base.triangle_count(), 12);
    assert!(base.triangle_colors.iter().all(|c| c.is_some()));
    assert_eq!(base.triangle_colors[0], Some([0x1F, 0x78, 0xB5]));
    let lid = by_name.get("lid").unwrap();
    assert_eq!(lid.triangle_count(), 12);
    assert_eq!(lid.triangle_colors[0], Some([0xD6, 0x26, 0x29]));
}

#[test]
fn component_transform_spec_order() {
    let parts = parse("handmade/component.3mf");
    assert_eq!(parts.len(), 1);
    let (_, mx) = parts[0].aabb().unwrap().pair();
    assert!(
        (mx[0] - 11.0).abs() < 1e-4,
        "+10mm x translate at tokens 9-11"
    );
}

#[test]
fn unit_centimeter_scales_x10() {
    let parts = parse("handmade/units.3mf");
    assert_eq!(parts.len(), 1);
    let (_, mx) = parts[0].aabb().unwrap().pair();
    assert!((mx[0] - 10.0).abs() < 1e-4, "1cm cube -> 10mm");
}

#[test]
fn component_cycle_errors_not_stack_overflows() {
    // A→B→A has no bottom; the depth cap is what bounds that walk, so the
    // parse returns TooDeep rather than recursing forever.
    let bytes = std::fs::read(fixture("handmade/cycle.3mf")).unwrap();
    let err = parse_3mf(&bytes).unwrap_err();
    assert!(
        matches!(err, ThreemfError::TooDeep),
        "cycle -> TooDeep, got {err}"
    );
}

/// An archive holding only the model entry.
fn model_only(model: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("3D/3dmodel.model", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(&mut zip, model.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

/// `levels` objects above a leaf, each made of twenty of the one below.
fn tree(leaf: &str, levels: u32) -> Vec<u8> {
    let mut model = format!(r#"<model><resources><object id="1">{leaf}</object>"#);
    for id in 2..=levels + 1 {
        let below = format!(r#"<component objectid="{}"/>"#, id - 1).repeat(20);
        model += &format!(r#"<object id="{id}"><components>{below}</components></object>"#);
    }
    model += &format!(
        r#"</resources><build><item objectid="{}"/></build></model>"#,
        levels + 1
    );
    model_only(&model)
}

#[test]
fn a_component_tree_that_multiplies_without_end_is_refused() {
    let triangles = format!(
        r#"<mesh><vertices><vertex x="0" y="0" z="0"/><vertex x="1" y="0" z="0"/><vertex x="0" y="1" z="0"/></vertices><triangles>{}</triangles></mesh>"#,
        r#"<triangle v1="0" v2="1" v3="2"/>"#.repeat(100)
    );
    // 800 thousand triangles are read, 16 million from as few objects are not
    assert_eq!(
        parse_3mf(&tree(&triangles, 3)).unwrap()[0].triangle_count(),
        800_000
    );
    let denser = triangles.replace(
        "<triangles>",
        &format!(
            "<triangles>{}",
            r#"<triangle v1="0" v2="1" v3="2"/>"#.repeat(1900)
        ),
    );
    assert!(matches!(
        parse_3mf(&tree(&denser, 3)),
        Err(ThreemfError::TooMuchGeometry)
    ));
    // components that hold nothing cost time all the same
    assert!(matches!(
        parse_3mf(&tree("<mesh/>", 4)),
        Err(ThreemfError::TooMuchGeometry)
    ));
}
