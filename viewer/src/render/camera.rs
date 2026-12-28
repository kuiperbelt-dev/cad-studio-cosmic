//! Parity camera math, transcribed from ModelViewer.swift (facts §1).
//! Pure — no GPU types — so the formulas are testable headless. The pose
//! is one [`Orbit`] value; [`crate::camera_input::CameraInput`] owns the
//! live one and the adapter draws whatever it is handed.

use super::{Box3, PartScene};

/// Vertical FOV (ModelViewer.swift:144) with near and far planes
/// (:142-143) — absolute, never radius-relative.
pub const FOV: f32 = 35.0_f32.to_radians();
pub const NEAR: f32 = 1.0;
pub const FAR: f32 = 100_000.0;
/// Upstream's exact pitch clamp (ModelViewer.swift:95), π/2 minus
/// ~0.01 — not a value this crate invents.
pub const MAX_PITCH: f32 = 1.5607;
/// Drag-to-orbit sensitivity, radians per point (ModelViewer.swift:302-303).
pub const ORBIT_SENSITIVITY: f32 = 0.008;

/// Upstream's named views (ModelViewer.swift:4-33).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Iso,
    Front,
    Top,
    Right,
}

impl Preset {
    pub fn yaw_pitch(self) -> (f32, f32) {
        match self {
            Preset::Iso => (std::f32::consts::FRAC_PI_4, 0.6),
            Preset::Front => (0.0, 0.0),
            // top looks straight down at the same maximumPitch constant
            Preset::Top => (0.0, MAX_PITCH),
            Preset::Right => (std::f32::consts::FRAC_PI_2, 0.0),
        }
    }
}

/// placeCamera's eye offset (ModelViewer.swift:339-342): the unit
/// direction from the look-at target toward an orbit camera at
/// `(yaw, pitch)` — yaw about scene +Y from +Z toward +X, pitch up
/// from the floor plane. The one definition every pose derivation
/// ([`Orbit`]'s view, pan, and pick ray; `lights::to_eye`) builds on.
pub fn eye_dir(yaw: f32, pitch: f32) -> glam::Vec3 {
    glam::Vec3::new(
        pitch.cos() * yaw.sin(),
        pitch.sin(),
        pitch.cos() * yaw.cos(),
    )
}

/// Framing radius: half the aabb DIAGONAL, floored at 1
/// (ModelViewer.swift:330) — a long-thin part frames by its diagonal,
/// not its longest extent.
pub fn framing_radius(aabb: Box3) -> f32 {
    (aabb.diagonal() / 2.0).max(1.0)
}

/// frame() (ModelViewer.swift:328-337), aspect-free by construction:
/// the target is half the scene height above the pinned floor, the
/// distance fits the radius through the FOV with 15% headroom. The
/// x/z zeros assume the PartScene's floor pin already centered the
/// model horizontally.
pub fn frame(aabb: Box3) -> ([f32; 3], f32) {
    let target = [0.0, aabb.size()[1] / 2.0, 0.0];
    let distance = framing_radius(aabb) / (FOV / 2.0).sin() * 1.15;
    (target, distance)
}

/// pan's units-per-point (ModelViewer.swift:312-320): the view-plane
/// height covered by one point at `distance`.
pub fn pan_units_per_point(distance: f32, view_height: f32) -> f32 {
    2.0 * distance * (FOV / 2.0).tan() / view_height
}

/// An orbit camera pose: `yaw` about scene +Y from +Z toward +X, `pitch`
/// up from the floor plane (kept within ±[`MAX_PITCH`]), `distance` from
/// the look-at `target`. The one pose value the adapter, the input state
/// machine, and the pick ray share — the formulas below read it by name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Orbit {
    pub yaw: f32,
    pub pitch: f32,
    pub distance: f32,
    pub target: [f32; 3],
}

impl Orbit {
    /// `preset`'s angles at [`frame`]'s target and distance for `aabb`
    /// (upstream's preset re-frame, ModelViewer.swift:322-337).
    pub fn framed(aabb: Box3, preset: Preset) -> Orbit {
        let (target, distance) = frame(aabb);
        let (yaw, pitch) = preset.yaw_pitch();
        Orbit {
            yaw,
            pitch,
            distance,
            target,
        }
    }

    /// The eye position: `target + eye_dir(yaw, pitch)·distance`.
    pub fn eye(&self) -> glam::Vec3 {
        glam::Vec3::from_array(self.target) + eye_dir(self.yaw, self.pitch) * self.distance
    }

    /// placeCamera (ModelViewer.swift:339-342): look at `target` from
    /// [`Orbit::eye`] with Y up, projected at `aspect` — the viewport's
    /// width/height, required, so the projection always matches the window
    /// it renders into.
    pub fn view_proj(&self, aspect: f32) -> [[f32; 4]; 4] {
        let view = glam::camera::rh::view::look_at_mat4(
            self.eye(),
            glam::Vec3::from_array(self.target),
            glam::Vec3::Y,
        );
        // directx = WebGPU NDC (Z in [0,1], Y-up)
        let proj = glam::camera::rh::proj::directx::perspective(FOV, aspect, NEAR, FAR);
        (proj * view).to_cols_array_2d()
    }

    /// [`Orbit::view_proj`] as the frame's camera.
    pub fn camera(&self, aspect: f32) -> Camera {
        Camera {
            view_proj: self.view_proj(aspect),
        }
    }

    /// The camera's right and up axes in scene space — the look-at basis
    /// [`Orbit::view_proj`] builds (right degenerates only at ±90° pitch,
    /// which [`MAX_PITCH`] keeps unreachable).
    fn basis(&self) -> (glam::Vec3, glam::Vec3) {
        let back = eye_dir(self.yaw, self.pitch);
        let right = glam::Vec3::Y.cross(back).normalize_or_zero();
        (right, back.cross(right))
    }

    /// orbit(by:) (ModelViewer.swift:301-305): drag deltas in points to
    /// yaw/pitch — yaw decreases with dx, pitch increases with dy, both
    /// scaled [`ORBIT_SENSITIVITY`], pitch clamped to ±[`MAX_PITCH`].
    /// `dx`/`dy` are drag deltas with dy growing downward (NSEvent's
    /// drag `deltaY` and iced's cursor agree).
    pub fn dragged(self, dx: f32, dy: f32) -> Orbit {
        Orbit {
            yaw: self.yaw - dx * ORBIT_SENSITIVITY,
            pitch: (self.pitch + dy * ORBIT_SENSITIVITY).clamp(-MAX_PITCH, MAX_PITCH),
            ..self
        }
    }

    /// zoom (ModelViewer.swift:307-310): distance × `factor` clamped to
    /// [0.1·radius, 200·radius].
    pub fn zoomed(self, factor: f32, radius: f32) -> Orbit {
        Orbit {
            distance: (self.distance * factor).clamp(radius * 0.1, radius * 200.0),
            ..self
        }
    }

    /// pan(by:viewHeight:) (ModelViewer.swift:312-320): the target shifted
    /// by `(-right·dx + up·dy)·units_per_point` over the camera's own
    /// axes. `dx`/`dy` are deltas with dy growing downward; a
    /// non-positive view height leaves the pose alone, as upstream's
    /// guard does.
    pub fn panned(self, view_height: f32, dx: f32, dy: f32) -> Orbit {
        if view_height <= 0.0 {
            return self;
        }
        let (right, up) = self.basis();
        let t = glam::Vec3::from_array(self.target)
            + (right * -dx + up * dy) * pan_units_per_point(self.distance, view_height);
        Orbit {
            target: t.to_array(),
            ..self
        }
    }

    /// pick(at:in:on:)'s ray half (ModelViewer.swift:291-299, facts #29):
    /// the scene-space (origin, direction) a click at `cursor` casts for a
    /// `view`-sized viewport. Upstream unprojects through RealityKit, which
    /// in pure math is `normalize(x·r + y·u + f)` over the look-at basis.
    /// `cursor` is iced's top-down point and crosses to AppKit's bottom-up
    /// `h − cy` BEFORE the NDC mapping (facts #29) or every vertical click
    /// aims mirrored; `x` scales by the view's aspect and both by the
    /// half-FOV tangent, exactly upstream's unprojection terms.
    pub fn pick_ray(&self, cursor: (f32, f32), view: (f32, f32)) -> ([f32; 3], [f32; 3]) {
        let (right, up) = self.basis();
        let forward = -eye_dir(self.yaw, self.pitch);
        let tangent = (FOV / 2.0).tan();
        let (w, h) = view;
        let x = (2.0 * cursor.0 / w - 1.0) * tangent * (w / h);
        // iced's cursor is top-down; AppKit's point is bottom-up (facts #29)
        let y = (2.0 * (h - cursor.1) / h - 1.0) * tangent;
        let dir = (right * x + up * y + forward).normalize_or_zero();
        (self.eye().to_array(), dir.to_array())
    }
}

/// The frame's view-projection (column-major, glam `to_cols_array_2d`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    pub view_proj: [[f32; 4]; 4],
}

/// The camera for `preset` framing `scene` (upstream's preset-change
/// reframe, ModelViewer.swift:322-337).
pub fn preset_camera(scene: &PartScene, preset: Preset, aspect: f32) -> Camera {
    Orbit::framed(scene.aabb(), preset).camera(aspect)
}

/// Default iso camera framing `scene` (upstream presets: yaw π/4, pitch 0.6).
pub fn default_camera(scene: &PartScene, aspect: f32) -> Camera {
    preset_camera(scene, Preset::Iso, aspect)
}

#[cfg(test)]
mod tests {
    use crate::render::camera;
    use crate::render::test_support::golden_3mf_parts;
    use crate::render::{NEUTRAL, PartScene};
    use camera::Orbit;

    fn pose(yaw: f32, pitch: f32, distance: f32, target: [f32; 3]) -> Orbit {
        Orbit {
            yaw,
            pitch,
            distance,
            target,
        }
    }

    /// The pick ray aims where the clicked pixel looks: center exactly along
    /// the view axis at the target, the screen edges tilting with the
    /// camera's own right/up axes. The y-flip (facts #29) is the load-bearing
    /// convention here — iced's cursor is top-down, upstream's AppKit point
    /// is bottom-up, so `h − cy` must happen BEFORE the NDC mapping or every
    /// vertical drag picks mirrored.
    #[test]
    fn pick_ray_center_points_at_the_target() {
        // yaw 0, pitch 0: eye = target + dist*(0,0,1); center pixel aims at f
        let front = pose(0.0, 0.0, 100.0, [0.0, 5.0, 0.0]);
        let (o, d) = front.pick_ray((400.0, 300.0), (800.0, 600.0));
        assert!(
            (o[0] - 0.0).abs() < 1e-4 && (o[1] - 5.0).abs() < 1e-4 && (o[2] - 100.0).abs() < 1e-4
        );
        let dot = glam::Vec3::from_array(d).dot(glam::Vec3::new(0.0, 0.0, -1.0));
        assert!(dot > 0.999, "center ray along the view axis: {d:?}");
        // right edge (x=799) tilts toward +x; BOTTOM-left corner tilts -x -y
        // (iced y is top-down: cursor y 599 flips to AppKit y 1 = bottom,
        // which aims DOWN in any bottom-up convention)
        let (_, d2) = front.pick_ray((799.0, 300.0), (800.0, 600.0));
        assert!(d2[0] > 0.1, "right edge aims right: {d2:?}");
        let (_, d3) = front.pick_ray((0.0, 599.0), (800.0, 600.0));
        assert!(
            d3[0] < 0.0 && d3[1] < 0.0,
            "bottom-left aims left and DOWN (iced bottom = AppKit bottom after the flip): {d3:?}"
        );
    }

    #[test]
    fn framed_iso_model_fills_the_pane() {
        // The pane-fill contract of frame() (ModelViewer.swift:328-337):
        // the framed distance puts the scene's bounding sphere at
        // sin(half-FOV)/1.15 of the camera — 86.6 % of the half-view — and
        // the golden fixture's box (scene 60×26×60, radius √7876/2) fills
        // ~two thirds of the viewport height at the iso preset, at ANY
        // aspect (the projection's y extent is aspect-free). If the 1.15
        // headroom, the half-diagonal radius, or the target rule changes,
        // these ratios move and the fill visibly changes with them.
        let scene = PartScene::from_parts(&golden_3mf_parts(), NEUTRAL);
        let iso = Orbit::framed(scene.aabb(), camera::Preset::Iso);
        let distance = iso.distance;
        let radius = camera::framing_radius(scene.aabb());
        let half_fov = camera::FOV / 2.0;
        let angular_fill = (radius / distance).asin() / half_fov;
        assert!(
            (angular_fill - 0.866).abs() < 0.005,
            "sphere fills {angular_fill:.3} of the half-view, not 86.6 %"
        );
        let corners = |a: f32| {
            let view_proj = glam::Mat4::from_cols_array_2d(&iso.view_proj(a));
            let mut span = (f32::MAX, f32::MIN);
            for i in 0..8 {
                let p = [
                    [scene.aabb_min[0], scene.aabb_max[0]][i & 1],
                    [scene.aabb_min[1], scene.aabb_max[1]][i >> 1 & 1],
                    [scene.aabb_min[2], scene.aabb_max[2]][i >> 2 & 1],
                    1.0,
                ];
                let clip = view_proj * glam::Vec4::from_array(p);
                let ndc_y = clip.y / clip.w;
                span.0 = span.0.min(ndc_y);
                span.1 = span.1.max(ndc_y);
            }
            (span.1 - span.0) / 2.0 // fraction of the viewport height
        };
        let (square, wide) = (corners(1.0), corners(2.16));
        for (aspect, fill) in [(1.0, square), (2.16, wide)] {
            assert!(
                (0.60..=0.75).contains(&fill),
                "aspect {aspect}: the framed box fills {fill:.2} of the viewport height"
            );
        }
        assert!(
            (square - wide).abs() < 0.005,
            "the y fill is aspect-free: {square:.4} vs {wide:.4}"
        );
    }
}
