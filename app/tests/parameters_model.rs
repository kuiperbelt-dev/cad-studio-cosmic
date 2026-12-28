//! parameters model tests: the upstream range heuristic, commit
//! rounding, no-op commits, external sync, and panel state.

use app::parameters::SliderState;

#[test]
fn range_heuristic_matches_upstream() {
    assert_eq!(SliderState::range_around(5.0), (0.0, 10.0)); // 2v
    assert_eq!(SliderState::range_around(0.3), (0.0, 1.0)); // max(2v, 1)
    assert_eq!(SliderState::range_around(-2.0), (-4.0, 4.0));
    assert_eq!(SliderState::range_around(-0.2), (-0.4, 1.0)); // max(-2v, 1)
    assert_eq!(SliderState::range_around(0.0), (-10.0, 10.0));
}

#[test]
fn commit_rounds_integers_and_three_decimals() {
    // The integer rule keys on the parameter's COMMITTED value (upstream
    // isInteger reads parameter.value, ParametersOverlay.swift:134-136) and
    // is applied to the slider's LIVE value.
    let s = SliderState::new(4.4); // parameter at 3 → integer rule
    assert_eq!(s.commit_value(3.0), 4.0);
    assert_eq!(s.commit(3.0), Some(4.0));
    let s = SliderState::new(4.0004); // committed 3.5 → 3-decimal rule
    assert_eq!(s.commit_value(3.5), 4.0);
    let s = SliderState::new(0.12345); // committed 0.5 → 3-decimal rule
    assert_eq!(s.commit_value(0.5), 0.123);
    let s = SliderState::new(-1.6); // committed -3 → integer rule
    assert_eq!(s.commit_value(-3.0), -2.0);
}

#[test]
fn commit_equal_to_current_is_noop() {
    let s = SliderState::new(4.0);
    assert_eq!(s.commit(4.0), None);
    let s = SliderState::new(6.0); // drag to 6 with the parameter at 5
    assert_eq!(s.commit(5.0), Some(6.0));
}

#[test]
fn sync_follows_external_value_only_when_not_editing() {
    // outside the current range → re-fit (0.3's range is 0..=1; 9 escapes it)
    let mut s = SliderState::new(0.3);
    s.sync_from(9.0);
    assert_eq!(s.value, 9.0);
    assert_eq!((s.min, s.max), (0.0, 18.0)); // re-fit around 9
    // contained → range untouched (upstream refits only on escape)
    let mut c = SliderState::new(5.0); // range 0..=10
    c.sync_from(9.0);
    assert_eq!((c.value, c.min, c.max), (9.0, 0.0, 10.0));
    c.editing = true;
    c.value = 1.0; // user dragging
    c.sync_from(9.0);
    assert_eq!(c.value, 1.0); // untouched mid-edit
}
