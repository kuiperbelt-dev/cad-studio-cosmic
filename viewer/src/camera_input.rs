//! Camera input state machine — the port of upstream `CameraInputView.swift`
//! over the parity camera formulas ([`crate::render::camera`], facts §1).
//! Owns the pose (one [`Orbit`]) plus the gesture
//! bookkeeping: press/release with the click-vs-drag accumulator, drag decode
//! (orbit vs pan), scroll decode (precise `/12` steps, `y`-then-`x` fallback),
//! pinch magnify, presets with re-frame, fit, and the re-frame-on->50 %-diagonal
//! mesh-change rule (ModelViewerState.swift:127-135).
//!
//! Pure: no iced types, no I/O — inputs arrive as plain numbers in
//! iced's conventions, and any convention crossing happens HERE, at the
//! boundary, so the pane never re-derives it:
//! - cursor-derived drag `dy` passes through UNCHANGED — NSEvent's drag
//!   `deltaY` grows downward, the same top-down sense as iced's cursor;
//! - scroll deltas pass through UNCHANGED — iced's wheel conversion forwards
//!   winit's deltas, which carry AppKit's `scrollingDelta` sign.
//!
//! Pinch/magnify (facts #116): the
//! formula is `zoom(1 / max(1 + magnification, 0.1))` through the same
//! radius-relative clamp as scroll. The iced fork at the workspace's pin
//! translates no magnify event (winit's `PinchGesture` is dropped in
//! `iced_winit`'s conversion), so no platform event reaches
//! [`CameraInput::magnify`] today — the state machine and the pane message
//! exist so the wiring is one match arm when the runtime grows the event.

use engine::parsing::Box3;

use crate::render::camera::{self, Orbit, Preset};

/// Click-vs-drag threshold in px (CameraInputView.swift:37,40-52): a press
/// whose accumulated `|dx| + |dy|` stays strictly under this counts as a
/// click on release.
pub const CLICK_THRESHOLD: f32 = 4.0;
/// Zoom per scroll step (CameraInputView.swift:69): `pow(0.9, steps)`.
pub const ZOOM_STEP_BASE: f32 = 0.9;
/// Pixels per zoom step for precise (trackpad) deltas
/// (CameraInputView.swift:68).
pub const PRECISE_STEP_PIXELS: f32 = 12.0;
/// The pinch denominator floor (CameraInputView.swift:75):
/// `1 / max(1 + magnification, 0.1)`.
pub const MAGNIFY_FLOOR: f32 = 0.1;
/// The re-frame threshold: a new mesh reframes only when its diagonal
/// moved more than this fraction of the framed one
/// (ModelViewerState.swift:127-135).
pub const REFRAME_DIAGONAL_FRACTION: f32 = 0.5;

/// One scroll event's zoom steps (facts #20): `y` is the wheel and `x` the
/// fallback when `y` is zero; precise (trackpad pixel) deltas count
/// [`PRECISE_STEP_PIXELS`] px per step, notched line deltas are steps
/// already.
pub fn scroll_steps(x: f32, y: f32, precise: bool) -> f32 {
    let d = if y != 0.0 { y } else { x };
    if precise { d / PRECISE_STEP_PIXELS } else { d }
}

/// The pinch zoom factor (CameraInputView.swift:73-75):
/// `1 / max(1 + magnification, 0.1)` — a spread (positive magnification)
/// shrinks the distance (zoom in), a pinch does the reverse, and the floor
/// keeps a near −1 magnification from dividing by ~0.
pub fn magnify_factor(magnification: f32) -> f32 {
    1.0 / (1.0 + magnification).max(MAGNIFY_FLOOR)
}

/// The orbit/pan camera pose plus gesture state. The owner constructs it
/// against the scene aabb (iso preset, parity framing), feeds it iced's
/// raw numbers, and hands the settled [`CameraInput::orbit`] to the
/// `ModelScene` after every event.
pub struct CameraInput {
    /// The pose. Scroll and pinch zoom `distance` within
    /// [0.1·radius, 200·radius]; drags orbit or pan it.
    pub orbit: Orbit,
    /// The scene aabb presets and fit re-frame against.
    aabb: Box3,
    /// Framing radius of the current scene — the zoom clamp scales it.
    radius: f32,
    /// Diagonal of the aabb the camera last framed against; the > 50 %
    /// diagonal rule compares new meshes to it. Set at construction (the
    /// initial frame) and by every re-frame.
    framed_diagonal: f32,
    /// Accumulated `|dx| + |dy|` since the press (click-vs-drag).
    drag_distance: f32,
    /// The open drag pans instead of orbiting (right/middle button or a
    /// shift/option modifier).
    drag_pan: bool,
    pressed: bool,
    /// Last cursor position in iced's top-down coordinates.
    last: Option<(f32, f32)>,
    /// Viewport height in px — the pan formula's world-per-pixel scale.
    view_height: f32,
}

impl CameraInput {
    /// The iso preset framing `aabb` (upstream's initial camera:
    /// ModelViewer.swift:19-33, 328-337).
    pub fn new(aabb: Box3) -> Self {
        let mut input = Self {
            orbit: Orbit::framed(aabb, Preset::Iso),
            aabb,
            radius: 0.0,
            framed_diagonal: 0.0,
            drag_distance: 0.0,
            drag_pan: false,
            pressed: false,
            last: None,
            view_height: 0.0,
        };
        input.reframe_to(aabb, true);
        input
    }

    /// A press started — `pan` is true for right/middle buttons or a
    /// shift/option modifier on the primary one (CameraInputView.swift:
    /// 40-52,55-61). Resets the click-vs-drag accumulator.
    pub fn press(&mut self, pan: bool) {
        self.pressed = true;
        self.drag_pan = pan;
        self.drag_distance = 0.0;
        self.last = None;
    }

    /// The cursor moved to iced-convention `(x, y)` (top-down). Hover moves
    /// (no press) are ignored; the first move after a press only anchors
    /// the reference point.
    pub fn move_to(&mut self, x: f32, y: f32) {
        if !self.pressed {
            return;
        }
        if let Some((lx, ly)) = self.last {
            let (dx, dy) = (x - lx, y - ly);
            self.drag_distance += dx.abs() + dy.abs();
            // NSEvent's drag deltaY grows downward, the same top-down
            // sense as iced's cursor, so the parity formulas take iced's
            // deltas as they are
            if self.drag_pan {
                self.pan(dx, dy);
            } else {
                self.orbit = self.orbit.dragged(dx, dy);
            }
        }
        self.last = Some((x, y));
    }

    /// The button went up: true when the press was a CLICK — accumulated
    /// travel strictly under [`CLICK_THRESHOLD`] (CameraInputView.swift:40-52).
    /// A release with no press open is not one.
    pub fn release(&mut self) -> bool {
        let was_click = self.pressed && self.drag_distance < CLICK_THRESHOLD;
        self.pressed = false;
        self.last = None;
        was_click
    }

    /// A scroll wheel/trackpad event: decoded `(x, y)` delta and whether it
    /// was precise (pixel) mode. `pan` routes it through the pan formula
    /// instead of zoom (CameraInputView.swift:63-71).
    pub fn scroll(&mut self, x: f32, y: f32, precise: bool, pan: bool) {
        if pan {
            // scroll deltas carry AppKit's scrollingDelta sign already, so
            // they pass through unflipped
            self.pan(x, y);
        } else {
            self.zoom(ZOOM_STEP_BASE.powf(scroll_steps(x, y, precise)));
        }
    }

    /// A pinch magnify delta (CameraInputView.swift:73-75) — zooms through
    /// the same radius-relative clamp as scroll.
    pub fn magnify(&mut self, magnification: f32) {
        self.zoom(magnify_factor(magnification));
    }

    /// Switch to `preset` and re-frame (upstream's preset change bumps
    /// `cameraID`, ModelViewer.swift:322-326).
    pub fn preset(&mut self, preset: Preset) {
        self.reframe_to(self.aabb, true);
        (self.orbit.yaw, self.orbit.pitch) = preset.yaw_pitch();
    }

    /// Re-frame the current scene, keeping the angles (upstream's fit).
    pub fn fit(&mut self) {
        self.reframe_to(self.aabb, true);
    }

    /// The scene became `aabb` (an output reload): stores the framing
    /// reference, always refreshes the zoom-clamp radius, and re-frames
    /// (target + distance from [`camera::frame`], angles kept) only when
    /// the diagonal moved more than [`REFRAME_DIAGONAL_FRACTION`] of the
    /// last-framed one — returns whether that happened
    /// (ModelViewerState.swift:127-135). The construction frame counts as
    /// the first framed size, so a reload is always measured against the
    /// scene on screen.
    pub fn mesh_changed(&mut self, aabb: Box3) -> bool {
        let previous = self.framed_diagonal.max(0.001);
        let reframe = (aabb.diagonal() - previous).abs() / previous > REFRAME_DIAGONAL_FRACTION;
        self.reframe_to(aabb, reframe);
        reframe
    }

    /// Adopt `aabb` as the framing reference OUTRIGHT — the pane's
    /// layout-change seam (upstream's cameraID bump re-frames against the
    /// ARRANGED mesh unconditionally, ModelViewerState.swift:42-43): unlike
    /// [`CameraInput::mesh_changed`] there is no >50 % diagonal gate. The
    /// camera pose itself is held here; the next
    /// [`CameraInput::preset`]/[`CameraInput::fit`] frames against `aabb`,
    /// and the zoom clamp follows its radius immediately.
    pub fn set_framing_reference(&mut self, aabb: Box3) {
        self.reframe_to(aabb, false);
    }

    /// The viewport's pixel height — the pan formula's scale
    /// (ModelViewer.swift:312-320). Reported from layout.
    pub fn set_view_height(&mut self, height: f32) {
        self.view_height = height;
    }

    /// Whether a drag is open (the cursor interaction to display).
    pub fn is_pressed(&self) -> bool {
        self.pressed
    }

    /// distance × `factor`, clamped to [0.1·radius, 200·radius]
    /// (ModelViewer.swift:307-310).
    fn zoom(&mut self, factor: f32) {
        self.orbit = self.orbit.zoomed(factor, self.radius);
    }

    /// target += (-right·dx + up·dy)·units_per_point over the camera's own
    /// scene axes, `dx`/`dy` drag deltas with dy growing downward.
    fn pan(&mut self, dx: f32, dy: f32) {
        self.orbit = self.orbit.panned(self.view_height, dx, dy);
    }

    /// Adopt `aabb` as the framing reference: recompute radius, store the
    /// diagonal, and (when `frame_too`) reset target/distance from
    /// [`camera::frame`]. The diagonal is the same in MODEL and SCENE (the
    /// remap permutes extents).
    fn reframe_to(&mut self, aabb: Box3, frame_too: bool) {
        self.aabb = aabb;
        self.radius = camera::framing_radius(aabb);
        self.framed_diagonal = aabb.diagonal();
        if frame_too {
            let (target, distance) = camera::frame(aabb);
            self.orbit.target = target;
            self.orbit.distance = distance;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The golden-rule aabb: a 30×40×0 plate has diagonal 50, radius 25.
    fn plate_aabb() -> Box3 {
        Box3::new([0.0; 3], [30.0, 40.0, 0.0])
    }

    fn input() -> CameraInput {
        CameraInput::new(plate_aabb())
    }

    fn approx(actual: f32, expected: f32) {
        assert!(
            (actual - expected).abs() < 1e-4,
            "approx: {actual} vs {expected}"
        );
    }

    fn approx3(actual: [f32; 3], expected: [f32; 3]) {
        for (a, e) in actual.iter().zip(expected) {
            approx(*a, e);
        }
    }

    #[test]
    fn orbit_drag_matches_sensitivity_formula() {
        // yaw -= dx*0.008, pitch += dy*0.008 with NSEvent's downward-growing
        // drag deltaY: dragging DOWN 50 raises the pitch by 0.4 (the camera
        // climbs, the model's top tips toward the viewer), dragging UP
        // lowers it.
        let mut cam = input();
        cam.press(false);
        cam.move_to(100.0, 100.0);
        cam.move_to(180.0, 150.0); // dx = 80, dy = +50 (down)
        let (yaw, pitch) = (cam.orbit.yaw, cam.orbit.pitch);
        approx(yaw, std::f32::consts::FRAC_PI_4 - 80.0 * 0.008);
        approx(pitch, 0.6 + 50.0 * 0.008);
    }

    #[test]
    fn release_click_threshold_is_strict() {
        // facts #27: click iff accumulated |dx|+|dy| < 4 px, summed over the
        // whole drag path, and strictly less.
        let mut cam = input();
        cam.press(false);
        cam.move_to(0.0, 0.0);
        cam.move_to(2.0, 1.0); // travel 3
        cam.move_to(4.0, 1.5); // + 2.5 more -> 5.5 total
        assert!(!cam.release());

        let mut cam = input();
        cam.press(false);
        cam.move_to(0.0, 0.0);
        cam.move_to(3.5, 0.0); // exactly 3.5 < 4
        assert!(cam.release());

        // exactly 4.0 is NOT a click (strict <)
        cam.press(false);
        cam.move_to(0.0, 0.0);
        cam.move_to(4.0, 0.0);
        assert!(!cam.release());

        // release without a press is not a click
        let mut cam = input();
        assert!(!cam.release());
    }

    #[test]
    fn mesh_change_over_half_diagonal_reframes() {
        // ModelViewerState.swift:127-135: |diag(new) - diag(prev)|/prev > 0.5
        let mut cam = input();
        // drag the camera off the framed pose so a re-frame is observable
        cam.preset(Preset::Front);
        cam.scroll(0.0, 24.0, true, false);
        let (target_before, distance_before) = (cam.orbit.target, cam.orbit.distance);

        // diagonal 50 -> 60: |60-50|/50 = 0.2, under threshold
        assert!(!cam.mesh_changed(Box3::new([0.0; 3], [30.0, 48.0, 0.0])));
        approx3(cam.orbit.target, target_before);
        approx(cam.orbit.distance, distance_before);

        // diagonal 60 -> 120: ratio 1.0, over threshold
        assert!(cam.mesh_changed(Box3::new([0.0; 3], [96.0, 48.0, 0.0])));
        let (_, distance) = camera::frame(Box3::new([0.0; 3], [96.0, 48.0, 0.0]));
        approx(cam.orbit.distance, distance);
        approx3(cam.orbit.target, [0.0, 24.0, 0.0]);
    }
}
