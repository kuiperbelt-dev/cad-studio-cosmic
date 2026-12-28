use app::motion_controls::collision_text;
use engine::parsing::animation::Collision;

#[test]
fn collision_text_pairs_volumes_and_joins() {
    let one = Collision {
        parts: vec!["base".into(), "lid".into()],
        volume: Some(0.5),
    };
    assert_eq!(collision_text(&[one.clone()]), "base ↔ lid 0.5 mm³");
    let unmeasured = Collision {
        parts: vec!["cam".into(), "lid".into()],
        volume: None,
    };
    assert_eq!(
        collision_text(&[unmeasured.clone()]),
        "cam ↔ lid",
        "no volume: the pair alone"
    );
    assert_eq!(
        collision_text(&[one, unmeasured]),
        "base ↔ lid 0.5 mm³, cam ↔ lid"
    );
}
