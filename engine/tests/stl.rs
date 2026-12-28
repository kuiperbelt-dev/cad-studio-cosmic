use engine::parsing::stl::parse_stl;
use std::path::PathBuf;

fn fixture(p: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures")
        .join(p)
}

#[test]
fn binary_golden_parses_with_known_geometry() {
    let bytes = std::fs::read(fixture("golden/model.stl")).unwrap();
    let part = parse_stl(&bytes).unwrap();
    assert_eq!(part.triangle_count(), 24);
    assert_eq!(part.positions.len(), 24 * 3);
    let (mn, mx) = part.aabb().unwrap().pair();
    assert_eq!(mn, [-30.0, -30.0, -4.0]);
    assert_eq!(mx, [30.0, 30.0, 22.0]);
    assert!(part.triangle_colors.iter().all(|c| c.is_none()));
    assert_eq!(part.name, "model"); // fixed name: STL carries none; callers rename per display need
}

#[test]
fn ascii_fixture_parses_one_triangle() {
    let bytes = std::fs::read(fixture("handmade/ascii.stl")).unwrap();
    let part = parse_stl(&bytes).unwrap();
    assert_eq!(part.triangle_count(), 1);
    assert_eq!(part.positions[0], [0.0, 0.0, 0.0]);
    assert_eq!(part.positions[1], [1.0, 0.0, 0.0]);
    assert_eq!(part.positions[2], [0.0, 1.0, 0.0]);
}

#[test]
fn truncated_binary_is_an_error_not_a_panic() {
    let golden = std::fs::read(fixture("golden/model.stl")).unwrap();
    assert!(parse_stl(&golden[..golden.len() - 20]).is_err());
}
