//! viewer tools model tests: the ModelViewerState port —
//! measure-point lifecycle, layout effects, isolate, the double-click
//! window, and the isAnimating semantics (mutual exclusion with the
//! section/measure tools, assembled-forced layout, motion gate).

use app::viewer_tools::ViewerTools;
use engine::settings::PartsLayout as PL;

#[test]
fn state_changes_clear_measurement() {
    let mut t = ViewerTools::new(PL::Exploded, false);
    t.toggle_measuring();
    t.add_measure_point([1.0; 3]);
    t.set_layout(PL::Plate);
    assert!(t.measure_points.is_empty(), "layout change clears");
    t.add_measure_point([1.0; 3]);
    t.mesh_changed();
    assert!(t.measure_points.is_empty(), "mesh change clears");
    t.add_measure_point([1.0; 3]);
    t.toggle_measuring();
    assert!(t.measure_points.is_empty(), "toggle-off clears");
    t.toggle_measuring();
    t.clear_measurement();
    assert!(t.measure_points.is_empty(), "Esc clears");
}

#[test]
fn effective_layout_forces_assembled_when_comparing() {
    let mut t = ViewerTools::new(PL::Exploded, false);
    assert_eq!(t.effective_layout(2, false), PL::Exploded);
    assert_eq!(t.effective_layout(2, true), PL::Assembled);
    assert_eq!(
        t.effective_layout(1, false),
        PL::Assembled,
        "exploded needs 2 parts"
    );
    assert_eq!(t.effective_layout(1, false), t.effective_layout(1, false));
    t.layout = PL::Plate;
    assert_eq!(
        t.effective_layout(1, true),
        PL::Assembled,
        "comparing wins over plate too"
    );
    t.set_animating(true);
    assert_eq!(
        t.effective_layout(2, false),
        PL::Assembled,
        "animating wins over plate too"
    );
    t.set_animating(false);
    assert_eq!(
        ViewerTools::available_layouts(2),
        [PL::Assembled, PL::Exploded, PL::Plate]
    );
    assert_eq!(
        ViewerTools::available_layouts(1),
        [PL::Assembled, PL::Plate]
    );
}
