use engine::project::layout::{Axis, LayoutNode, PaneKind};

#[test]
fn decodes_a_project_json_written_by_the_mac_app() {
    let json = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../fixtures/matched-state/project.json"
    ))
    .unwrap();
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    let layout: LayoutNode = serde_json::from_value(value["layout"].clone()).unwrap();
    let LayoutNode::Split {
        axis,
        first,
        fraction,
        ..
    } = layout
    else {
        panic!("root is a split");
    };
    assert_eq!(axis, Axis::Row);
    assert_eq!(*first, LayoutNode::Pane(PaneKind::Chat));
    assert!((fraction - 0.340_151_515).abs() < 1e-6);
}
