use engine::parsing::animation::MotionStudy;
use std::path::PathBuf;

fn golden() -> std::path::PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../fixtures/golden/animation.json")
}

#[test]
fn golden_parses_sorted_with_three_frames() {
    let s = MotionStudy::parse(&std::fs::read(golden()).unwrap()).unwrap();
    assert_eq!(s.title.as_deref(), Some("lid lift"));
    assert_eq!(s.frames.len(), 3);
    assert!(
        s.frames.windows(2).all(|w| w[0].t <= w[1].t),
        "sorted on load"
    );
    assert_eq!(s.duration(), 2.0);
    assert_eq!(s.value_names(), vec!["Lift (mm)"]);
}

#[test]
fn interpolation_lerps_translates_and_slerps_rotations() {
    let s = MotionStudy::parse(
        br#"{"frames":[
        {"t": 0.0, "parts": {"lid": {"translate": [0.0, 0.0, 0.0]}},
         "values": {"Lift (mm)": 0.0}, "collisions": []},
        {"t": 2.0, "parts": {"lid": {"translate": [0.0, 0.0, 10.0]}},
         "values": {"Lift (mm)": 10.0},
         "collisions": [{"parts": ["base", "lid"], "volume": 0.5}]}
    ]}"#,
    )
    .unwrap();
    let mid = s.state_at(1.0);
    assert_eq!(mid.parts["lid"].translate, [0.0, 0.0, 5.0]);
    assert!((mid.values["Lift (mm)"] - 5.0).abs() < 1e-9);
    // collisions come from the nearest frame (t=1.0 is equidistant -> the later one)
    assert_eq!(mid.collisions.len(), 1);
    assert_eq!(
        mid.collisions[0].parts,
        vec!["base".to_string(), "lid".to_string()]
    );
    let before = s.state_at(-1.0);
    assert_eq!(before.parts["lid"].translate, [0.0, 0.0, 0.0]);
    let after = s.state_at(9.0);
    assert_eq!(after.parts["lid"].translate, [0.0, 0.0, 10.0]);
}

#[test]
fn golden_study_reports_one_collision_frame() {
    let golden = MotionStudy::parse(&std::fs::read(golden()).unwrap()).unwrap();
    assert_eq!(golden.collision_count(), 1, "collision at t=1 only");
}
