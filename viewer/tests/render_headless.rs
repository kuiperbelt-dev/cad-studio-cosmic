//! Headless render gate: drives the pure-wgpu core (`MeshPipeline`) surfaceless
//! — no iced, no window. The pipeline lifecycle mirrors iced's Storage: one
//! `MeshPipeline` per test, then per frame `prepare_parts` (camera uniform +
//! upload-once part residency, depth-texture realloc on size change) and
//! `render` into a viewer-owned target. Every later viewer test renders
//! through `render_frame`.

use std::path::PathBuf;

use engine::parsing::threemf::parse_3mf;
use viewer::render::camera;
use viewer::render::gpu;
use viewer::render::grid;
use viewer::render::lights;
use viewer::render::markers;
use viewer::render::{
    Camera, Frame, MeshPipeline, NEUTRAL, Options, PartAppearance, PartPose, PartScene, SceneAxis,
    SectionPlane, default_camera, srgb_to_linear,
};

fn fixture(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../fixtures/golden")
        .join(rel)
}

/// The golden model's parts through the production parse path: model.3mf
/// is two parts (base + lid) of 12 triangles each.
fn golden_parts() -> Vec<engine::parsing::Part> {
    let bytes = std::fs::read(fixture("model.3mf"))
        .unwrap_or_else(|e| panic!("read fixture model.3mf: {e}"));
    parse_3mf(&bytes).expect("golden model.3mf parses")
}

fn golden_scene() -> PartScene {
    PartScene::from_parts(&golden_parts(), NEUTRAL)
}

/// Identity poses for every slot of `scene` — the assembled default every
/// non-pose-specific entry renders with.
fn identity_poses(scene: &PartScene) -> Vec<PartPose> {
    vec![Some(glam::Mat4::IDENTITY.to_cols_array_2d()); scene.parts.len()]
}

/// Opaque default appearances for every slot of `scene`.
fn default_appearances(scene: &PartScene) -> Vec<PartAppearance> {
    vec![PartAppearance::default(); scene.parts.len()]
}

/// One frame at `w` x `h`: `prepare_parts` the pipeline, clear the target to
/// the app background, render the part pass on top, read the pixels back
/// tightly packed (`w * h * 4` RGBA). `queue.write_buffer` calls from
/// `prepare_parts` are ordered before the submitted encoder's commands.
/// No overlay, solid mode — the common case; [`render_frame_opts`] carries
/// the grid and render options.
fn render_frame(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    scene: &PartScene,
    camera: &Camera,
    w: u32,
    h: u32,
) -> Vec<u8> {
    render_frame_opts(
        device,
        queue,
        pipeline,
        scene,
        camera,
        w,
        h,
        None,
        &Options::default(),
    )
}

/// [`render_frame`] with the overlay and render mode: `grid` (when `Some`)
/// is prepared and drawn after the parts, `options` picks e.g. wireframe.
/// Poses are identity — the pose-carrying entry is [`render_frame_poses`].
fn render_frame_opts(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    scene: &PartScene,
    camera: &Camera,
    w: u32,
    h: u32,
    grid: Option<&grid::GridMesh>,
    options: &Options,
) -> Vec<u8> {
    let poses = identity_poses(scene);
    let appearances = default_appearances(scene);
    render_frame_with_poses(
        device,
        queue,
        pipeline,
        scene,
        camera,
        w,
        h,
        grid,
        None,
        None,
        options,
        &poses,
        &appearances,
    )
}

/// The harness core: [`render_frame_opts`] plus the per-part poses and
/// appearance flags, the staged measure markers, and the compare ghost
/// threaded into the `Frame` — every pose-path test renders through here.
fn render_frame_with_poses(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    scene: &PartScene,
    camera: &Camera,
    w: u32,
    h: u32,
    grid: Option<&grid::GridMesh>,
    markers: Option<&markers::MarkerMesh>,
    ghost: Option<&PartScene>,
    options: &Options,
    poses: &[PartPose],
    appearances: &[PartAppearance],
) -> Vec<u8> {
    render_frame_with_poses_format(
        device,
        queue,
        pipeline,
        scene,
        camera,
        w,
        h,
        grid,
        markers,
        ghost,
        options,
        poses,
        appearances,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    )
}

/// [`render_frame_with_poses`] at an explicit target format — the
/// output-space tests' seam: the app's iced surface is a PLAIN format
/// (libcosmic's web-colors build picks a non-sRGB one), where the shader
/// must carry the sRGB encode itself. Readback bytes are in the format's
/// own channel order (BGRA for Bgra8Unorm).
#[allow(clippy::too_many_arguments)]
fn render_frame_with_poses_format(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    scene: &PartScene,
    camera: &Camera,
    w: u32,
    h: u32,
    grid: Option<&grid::GridMesh>,
    markers: Option<&markers::MarkerMesh>,
    ghost: Option<&PartScene>,
    options: &Options,
    poses: &[PartPose],
    appearances: &[PartAppearance],
    format: wgpu::TextureFormat,
) -> Vec<u8> {
    let frame = Frame {
        camera,
        scene,
        poses,
        appearances,
        section: None,
        grid,
        markers,
        ghost,
        options: *options,
    };
    render_frame_struct(device, queue, pipeline, &frame, w, h, format)
}

/// One `Frame` at `w` x `h` in `format`: `prepare_parts`, then
/// [`draw_and_read`] with the pipeline's own render pass.
fn render_frame_struct(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    frame: &Frame<'_>,
    w: u32,
    h: u32,
    format: wgpu::TextureFormat,
) -> Vec<u8> {
    pipeline.prepare_parts(device, queue, (w, h), frame);
    draw_and_read(device, queue, w, h, format, |encoder, view| {
        pipeline.render(encoder, view, [0.0, 0.0, w as f32, h as f32]);
    })
}

/// A section plane on scene `axis` at `pos`, capped over `scene`'s own box.
fn plane(scene: &PartScene, axis: SceneAxis, pos: f32) -> SectionPlane {
    SectionPlane {
        axis,
        pos,
        cap: scene.aabb(),
    }
}

/// [`render_frame`] with a section plane: identity poses, default options.
fn render_sectioned(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    scene: &PartScene,
    camera: &Camera,
    section: SectionPlane,
    options: Options,
    w: u32,
    h: u32,
) -> Vec<u8> {
    let poses = identity_poses(scene);
    let appearances = default_appearances(scene);
    let frame = Frame {
        camera,
        scene,
        poses: &poses,
        appearances: &appearances,
        section: Some(section),
        grid: None,
        markers: None,
        ghost: None,
        options,
    };
    render_frame_struct(
        device,
        queue,
        pipeline,
        &frame,
        w,
        h,
        wgpu::TextureFormat::Rgba8UnormSrgb,
    )
}

/// A `w` x `h` target in `format`, cleared to the app background, `draw`
/// recorded on top, read back tightly packed (`w * h * 4` bytes in the
/// format's channel order). `queue.write_buffer` calls made before this
/// are ordered ahead of the submitted encoder's commands.
fn draw_and_read(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    w: u32,
    h: u32,
    format: wgpu::TextureFormat,
    draw: impl FnOnce(&mut wgpu::CommandEncoder, &wgpu::TextureView),
) -> Vec<u8> {
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("headless target"),
        size: wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut encoder = device.create_command_encoder(&Default::default());
    // clear to the app background first, then viewer pass loads on top
    // (mirrors iced underlay)
    {
        let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color {
                        r: 0.1,
                        g: 0.1,
                        b: 0.12,
                        a: 1.0,
                    }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        drop(pass);
    }
    draw(&mut encoder, &view);
    // buffer copies require bytes_per_row 256-aligned; 800 * 4 = 3200 is not,
    // so pad the rows and strip the padding on readback
    let stride = (w * 4).next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("headless readback"),
        size: (stride * h) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &target,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &readback,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(Some(encoder.finish()));
    let slice = readback.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        tx.send(r).unwrap();
    });
    device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    rx.recv().unwrap().unwrap();
    let padded = slice.get_mapped_range().to_vec();
    readback.unmap();
    padded
        .chunks(stride as usize)
        .take(h as usize)
        .flat_map(|row| row[..w as usize * 4].iter().copied())
        .collect()
}

/// The pose path's render entry — the common case with explicit per-part
/// poses: default camera for the viewport, no overlay, solid mode, opaque
/// appearances. (The upload-count half of the pose law is asserted
/// in-crate, where the counter accessors are visible.)
fn render_frame_poses(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    scene: &PartScene,
    poses: &[PartPose],
    w: u32,
    h: u32,
) -> Vec<u8> {
    let appearances = default_appearances(scene);
    render_frame_appearances(device, queue, pipeline, scene, poses, &appearances, w, h)
}

/// The appearance path's render entry — [`render_frame_poses`] plus the
/// per-part motion appearance flags threaded into the `Frame`: default
/// camera for the viewport, no overlay, solid mode.
fn render_frame_appearances(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    scene: &PartScene,
    poses: &[PartPose],
    appearances: &[PartAppearance],
    w: u32,
    h: u32,
) -> Vec<u8> {
    let camera = default_camera(scene, w as f32 / h as f32);
    render_frame_with_poses(
        device,
        queue,
        pipeline,
        scene,
        &camera,
        w,
        h,
        None,
        None,
        None,
        &Options::default(),
        poses,
        appearances,
    )
}

/// The app background, measured: render a frame with an empty scene (the
/// pipeline's nothing-prepared path draws nothing) and take a corner pixel.
/// The 0.1/0.1/0.12 clear lands in the Rgba8UnormSrgb target sRGB-encoded —
/// measured (89, 89, 97), not the raw (26, 26, 31) — so the reference is
/// measured rather than hardcoded: against a wrong constant every background
/// pixel counts as ink and the ink threshold passes with nothing drawn.
fn background_reference(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pipeline: &mut MeshPipeline,
    camera: &Camera,
    w: u32,
    h: u32,
) -> [u8; 4] {
    let empty = PartScene::from_parts(&[], NEUTRAL);
    let frame = render_frame(device, queue, pipeline, &empty, camera, w, h);
    frame[0..4].try_into().unwrap()
}

/// Is this pixel ink (differs from the app background by more than 30)?
fn is_ink(c: &[u8], bg: [u8; 4]) -> bool {
    (c[0] as i32 - bg[0] as i32).abs()
        + (c[1] as i32 - bg[1] as i32).abs()
        + (c[2] as i32 - bg[2] as i32).abs()
        > 30
}

/// Pixels that differ from the app background by more than 30 across RGB.
fn ink_pixels(px: &[u8], bg: [u8; 4]) -> usize {
    px.chunks(4).filter(|c| is_ink(c, bg)).count()
}

/// Linear decode of an sRGB-encoded readback pixel — the same EOTF the
/// staging applies, run on the stored byte. Readback is sRGB-encoded
/// (Rgba8UnormSrgb target), so classification happens in linear space.
fn decode_linear(c: &[u8]) -> [f32; 3] {
    [
        srgb_to_linear(c[0]),
        srgb_to_linear(c[1]),
        srgb_to_linear(c[2]),
    ]
}

/// Chromaticity: the linear color scaled so its max component is 1.
/// mesh.wgsl multiplies a per-face constant (`lit`) into the vertex color,
/// and that scalar divides out here — so every face of a part, whatever its
/// orientation, classifies against the same normalized expected color.
fn chroma(c: [f32; 3]) -> [f32; 3] {
    let m = c[0].max(c[1]).max(c[2]).max(1e-6);
    [c[0] / m, c[1] / m, c[2] / m]
}

fn chroma_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt()
}

/// The default iso camera's view axis: the direction toward the eye that
/// mesh.wgsl derives from the view-projection, as its Rust twin reads it.
fn iso_to_eye() -> [f32; 3] {
    let (yaw, pitch) = camera::Preset::Iso.yaw_pitch();
    lights::to_eye(yaw, pitch)
}

/// The six axis-aligned face normals of the golden boxes.
fn axis_normals() -> Vec<[f32; 3]> {
    let mut normals = Vec::new();
    for a in 0..3 {
        for s in [-1.0, 1.0] {
            let mut n = [0.0; 3];
            n[a] = s;
            normals.push(n);
        }
    }
    normals
}

/// The axis normals the iso camera sees (`n · to_eye > 0`): +X, +Y, +Z.
/// A solid render shows no other face, so a classifier built on these
/// fails when specular or the shoulder stop reaching the lit faces —
/// the hidden faces' ambient-only chroma is the undesaturated base.
fn iso_visible_normals() -> Vec<[f32; 3]> {
    let to_eye = glam::Vec3::from_array(iso_to_eye());
    axis_normals()
        .into_iter()
        .filter(|&n| glam::Vec3::from_array(n).dot(to_eye) > 0.0)
        .collect()
}

/// The chromaticities a part of linear color `base` takes on faces with
/// `normals` under the default iso camera — `lights::shade` of each
/// normal, normalized. The key's white specular and the highlight
/// shoulder desaturate lit faces, so a part has one chroma per face
/// rather than one overall; a flat face still renders a single value.
fn face_chromas(base: [f32; 3], normals: &[[f32; 3]]) -> Vec<[f32; 3]> {
    let to_eye = iso_to_eye();
    normals
        .iter()
        .map(|&n| chroma(lights::shade(base, n, to_eye)))
        .collect()
}

/// Distance from chroma `x` to the nearest of `set`.
fn chroma_gap(x: [f32; 3], set: &[[f32; 3]]) -> f32 {
    set.iter()
        .map(|&c| chroma_dist(x, c))
        .fold(f32::MAX, f32::min)
}

/// The golden model's part colors, linear — fixture bytes (base
/// #1F78B5, lid #D62629; model.3mf basematerials) through the same EOTF
/// the staging applies.
fn fixture_colors() -> ([f32; 3], [f32; 3]) {
    (
        [31, 120, 181].map(srgb_to_linear),
        [214, 38, 41].map(srgb_to_linear),
    )
}

/// The golden model's two parts' chromas on the faces a solid iso render
/// shows ([`iso_visible_normals`]), as (base, lid).
fn fixture_chromas() -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let (base, lid) = fixture_colors();
    let normals = iso_visible_normals();
    (face_chromas(base, &normals), face_chromas(lid, &normals))
}

#[test]
fn mesh_renders_with_ink_and_is_frame_stable() {
    let (device, queue) = gpu::device_queue();
    let scene = golden_scene();
    let camera = default_camera(&scene, 800.0 / 600.0);
    // one pipeline across both frames (as iced's Storage holds it for the
    // app's lifetime): per-frame depth/stencil state that fails to clear
    // leaks into the second frame — and the second frame re-uploads
    // nothing, so any geometry difference would surface here too
    let mut pipeline = MeshPipeline::new(device, queue, wgpu::TextureFormat::Rgba8UnormSrgb);
    let bg = background_reference(device, queue, &mut pipeline, &camera, 800, 600);
    let a = render_frame(device, queue, &mut pipeline, &scene, &camera, 800, 600);
    assert!(
        ink_pixels(&a, bg) > 5_000,
        "mesh should cover a healthy area, got {}",
        ink_pixels(&a, bg)
    );
    let b = render_frame(device, queue, &mut pipeline, &scene, &camera, 800, 600);
    assert_eq!(
        a, b,
        "second frame must be identical — uncleared stencil/depth leaks state (Review Focus 3)"
    );
}

/// Pixels in the section-cap red band. The target is Rgba8UnormSrgb, so
/// readback values are sRGB-ENCODED, not linear: the cap fragment's linear
/// CUT_FACE_LINEAR (0.692, 0.032, 0.022) reads back as (217, 50, 41) — a
/// brief's linear-g `g < 90` band would misfire on exactly that. Calibrated
/// from a measured histogram (per-part colors under two-light shading):
/// cap (217,50,41) — the cap shader is unlit, so it alone is
/// shading-invariant; blue base faces (11,61,95), (13,67,103), (16,75,115);
/// red lid faces (113,15,16), (123,17,19), (137,21,23); background
/// (89,89,97). The reddest lit face tops out at r=137, so r > 180
/// separates the cap from every measured mesh/background value with >40 of
/// headroom; b < 120 clears the brightest blue face's 115 by 5; the g cap
/// excludes any future bright-but-not-red surface. The blended red is
/// DARKER than the spike-era (246,108,89): r headroom over the 180 bound
/// drops 66 -> 37 (still 80 clear of the reddest lit face's 137), while g
/// and b headroom grow.
fn cap_red_pixels(px: &[u8]) -> usize {
    px.chunks(4)
        .filter(|c| c[0] > 180 && c[1] < 150 && c[2] < 120)
        .count()
}

/// Section cap: cutting the fixture along the model's Z stack must draw the
/// red cap face where the mesh pass left winding parity, and only there.
/// The fixture is two disjoint boxes — base 60x60 MODEL z∈[-4,4], lid 40x40
/// MODEL z∈[12,22] — with 8mm of air between, so "mid-plane" means the
/// middle of a box and "toward the edge" means the smaller lid and the
/// empty gap above the base. MODEL z maps to SCENE y (the remap in
/// `from_parts`), so the cut axis in scene space is 1; the floor pin then
/// puts the pinned aabb at y∈[0,26] with base y∈[0,8], lid y∈[16,26], gap
/// (8,16).
#[test]
fn section_cap_appears_and_shrinks_toward_the_edge() {
    let (device, queue) = gpu::device_queue();
    let scene = golden_scene();
    // one pipeline across every cut (iced Storage lifetime): stencil state
    // must not leak between frames
    let mut pipeline = MeshPipeline::new(device, queue, wgpu::TextureFormat::Rgba8UnormSrgb);
    let cam = default_camera(&scene, 800.0 / 600.0);
    let span = scene.aabb_max[1] - scene.aabb_min[1];
    let mut cap_at = |frac: f32| {
        // SCENE y — the MODEL z stack after the remap
        let cut = plane(&scene, SceneAxis::Y, scene.aabb_min[1] + span * frac);
        cap_red_pixels(&render_sectioned(
            device,
            queue,
            &mut pipeline,
            &scene,
            &cam,
            cut,
            Options::default(),
            800,
            600,
        ))
    };
    let base = cap_at(4.0 / 26.0); // pinned y=4: middle of the 60mm base box
    let lid = cap_at(21.0 / 26.0); // pinned y=21: middle of the 40mm lid box
    let gap = cap_at(0.5); // pinned y=13: the air gap between the two parts
    // The bounds are generous lower bounds and ratios, justified by the
    // geometry rather than a measured constant: a mid-base cut paints the
    // 60mm box's whole cross-section (thousands of red px at this framing),
    // the 40mm lid's cross-section is (40/60)² ≈ 4/9 of the base's, and a
    // plane through the air gap leaves the stencil empty everywhere — the
    // cap has no solid to open.
    assert!(
        base > 2_000,
        "cap must be visible at mid-plane, got {base} red px"
    );
    assert!(
        lid < base * 3 / 4,
        "cap must shrink on the smaller lid cross-section: base {base} vs lid {lid}"
    );
    assert!(
        gap < base / 100,
        "plane through the gap must paint no cap: {gap} red px"
    );
}

/// Per-part colors reach pixels. The golden model paints
/// base #1F78B5 and lid #D62629; every ink pixel of a 1x frame (no blends —
/// the pipeline writes unblended, single-sample) must classify, by
/// chromaticity-normalized nearest of the two expected linear colors, as
/// one of them. The SPATIAL anchor catches what nearest-only cannot —
/// swapped assignments: the lid (red) is the upper box in the fixture's
/// z-stack (MODEL z 12..22 over base z -4..4; scene y after the remap), so
/// the upper third of the ink bbox must classify red and the lower third
/// blue.
#[test]
fn two_parts_two_colors() {
    let (device, queue) = gpu::device_queue();
    let scene = golden_scene();
    let camera = default_camera(&scene, 800.0 / 600.0);
    let mut pipeline = MeshPipeline::new(device, queue, wgpu::TextureFormat::Rgba8UnormSrgb);
    let bg = background_reference(device, queue, &mut pipeline, &camera, 800, 600);
    let px = render_frame(device, queue, &mut pipeline, &scene, &camera, 800, 600);
    let n_ink = ink_pixels(&px, bg);
    assert!(n_ink > 5_000, "model must cover a healthy area: {n_ink}");
    let (blue, red) = fixture_chromas();
    // Measured on Metal (two-light shading): a 1x frame has exactly 6
    // distinct ink values — three blue faces and three red faces, each
    // within 0.0074 of its part's chroma (u8 quantization noise), the
    // nearest WRONG color 1.42 away. TOL 0.05 holds ~7x noise headroom and
    // 28x wrong-color margin.
    const TOL: f32 = 0.05;
    let mut classified = 0usize;
    let (mut min_row, mut max_row) = (usize::MAX, 0usize);
    for (i, c) in px.chunks(4).enumerate() {
        if !is_ink(c, bg) {
            continue;
        }
        let row = i / 800;
        min_row = min_row.min(row);
        max_row = max_row.max(row);
        let x = chroma(decode_linear(c));
        if chroma_gap(x, &blue) < TOL || chroma_gap(x, &red) < TOL {
            classified += 1;
        }
    }
    assert!(
        classified as f64 >= 0.95 * n_ink as f64,
        "only {classified}/{n_ink} ink pixels classify as base-blue or lid-red"
    );
    // spatial anchor: thirds of the ink bbox's row span
    let span = max_row - min_row + 1;
    let (mut top_red, mut top_any) = (0usize, 0usize);
    let (mut bot_blue, mut bot_any) = (0usize, 0usize);
    for (i, c) in px.chunks(4).enumerate() {
        if !is_ink(c, bg) {
            continue;
        }
        let row = i / 800;
        let x = chroma(decode_linear(c));
        let (d_blue, d_red) = (chroma_gap(x, &blue), chroma_gap(x, &red));
        let near = |d: f32| d < TOL;
        if row - min_row < span / 3 {
            if near(d_blue) || near(d_red) {
                top_any += 1;
                if near(d_red) {
                    top_red += 1;
                }
            }
        } else if max_row - row < span / 3 {
            if near(d_blue) || near(d_red) {
                bot_any += 1;
                if near(d_blue) {
                    bot_blue += 1;
                }
            }
        }
    }
    assert!(
        top_any > 500 && top_red * 100 >= top_any * 90,
        "upper third of the ink bbox must be the red lid: {top_red}/{top_any}"
    );
    assert!(
        bot_any > 500 && bot_blue * 100 >= bot_any * 90,
        "lower third of the ink bbox must be the blue base: {bot_blue}/{bot_any}"
    );
    // measured: 100% on both (28182/28182 red upper, 19862/19862 blue
    // lower) — the 90% bars leave room for driver raster drift
}

/// Pixels within TOL of the bed accent's chromaticity — the overlay is
/// unlit and opaque, so an unoccluded bed pixel is the pure accent and
/// u8 storage noise is the only deviation.
fn accent_pixels(px: &[u8]) -> usize {
    let accent = chroma(grid::ACCENT);
    px.chunks(4)
        .filter(|c| chroma_dist(chroma(decode_linear(c)), accent) < 0.05)
        .count()
}

/// The bed rectangle (facts #37): with `bed = Some` the accent-colored
/// outline draws around the model's footprint; with `None` no accent pixel
/// exists. Border, not a filled plate: the outline covers ~perimeter x
/// line-width while a filled quad would cover the bed's whole area — an
/// order of magnitude apart — and the accent bbox stays centered on the
/// model it surrounds.
#[test]
fn bed_rectangle_present() {
    let (device, queue) = gpu::device_queue();
    let scene = golden_scene();
    let camera = default_camera(&scene, 800.0 / 600.0);
    let mut pipeline = MeshPipeline::new(device, queue, wgpu::TextureFormat::Rgba8UnormSrgb);
    let bg = background_reference(device, queue, &mut pipeline, &camera, 800, 600);
    let aabb = (scene.aabb_min, scene.aabb_max);
    // 80mm bed around the fixture's 60mm footprint: wide enough to clear
    // the model, small enough to stay inside the framing
    let with_bed = render_frame_opts(
        device,
        queue,
        &mut pipeline,
        &scene,
        &camera,
        800,
        600,
        Some(&grid::geometry(aabb, Some([80.0, 80.0]))),
        &Options::default(),
    );
    let sans_bed = render_frame_opts(
        device,
        queue,
        &mut pipeline,
        &scene,
        &camera,
        800,
        600,
        Some(&grid::geometry(aabb, None)),
        &Options::default(),
    );
    assert_eq!(accent_pixels(&sans_bed), 0, "bed None must draw no accent");
    let n = accent_pixels(&with_bed);
    // measured on Metal: 1520 accent px for the 80mm outline (perimeter
    // x ~2px line width); a FILLED bed would read ~1.3e5 (bed area minus
    // the model base), so the 8_000 ceiling sits 5x above the outline and
    // 16x below a filled plate
    assert!(
        n > 500,
        "bed Some must draw a visible outline: {n} accent px"
    );
    assert!(
        n < 8_000,
        "the bed is an outline, not a filled plate: {n} accent px"
    );
    // centered on the model: the accent bbox midpoint sits within 10% of
    // the frame width of the solid ink bbox midpoint
    let bbox_mid = |px: &[u8], pred: &dyn Fn(&[u8]) -> bool| -> (f64, f64) {
        let (mut mn_x, mut mx_x, mut mn_y, mut mx_y) = (usize::MAX, 0usize, usize::MAX, 0usize);
        for (i, c) in px.chunks(4).enumerate() {
            if pred(c) {
                let (x, y) = (i % 800, i / 800);
                mn_x = mn_x.min(x);
                mx_x = mx_x.max(x);
                mn_y = mn_y.min(y);
                mx_y = mx_y.max(y);
            }
        }
        assert!(mn_x <= mx_x, "predicate matched no pixels");
        ((mn_x + mx_x) as f64 / 2.0, (mn_y + mx_y) as f64 / 2.0)
    };
    let is_accent = |c: &[u8]| chroma_dist(chroma(decode_linear(c)), chroma(grid::ACCENT)) < 0.05;
    let (bed_x, bed_y) = bbox_mid(&with_bed, &is_accent);
    let ink_of_bg = |c: &[u8]| is_ink(c, bg);
    let (ink_x, ink_y) = bbox_mid(&with_bed, &ink_of_bg);
    // horizontally centered on the model, and at its floor: screen y grows
    // downward, so the rectangle's mid sits below the ink mid (the stacked
    // lid pulls the model's mid up), but still under the model — measured
    // 123px below on Metal
    assert!(
        (bed_x - ink_x).abs() < 40.0,
        "accent bbox mid x {bed_x:.0} must center on the model's {ink_x:.0}"
    );
    assert!(
        (0.0..200.0).contains(&(bed_y - ink_y)),
        "accent bbox mid y {bed_y:.0} must sit at the model's floor, below mid {ink_y:.0}"
    );
}

// --- blit orientation: CPU-rasterized ground truth (pure; no GPU) ---

/// The golden model with its lid translated through the pose path (the
/// group-1 model binding the mesh shader multiplies in — a per-frame
/// uniform since the GPU-first split). Two offset boxes make an L:
/// asymmetric left-right AND top-bottom on screen, so a horizontal mirror,
/// a vertical flip, or a 180° all move ink the CPU grid did not expect.
fn l_shaped() -> (PartScene, Vec<PartPose>) {
    let scene = golden_scene();
    assert_eq!(scene.parts.len(), 2);
    assert_eq!(scene.parts[1].name, "lid");
    // SCENE +x by 60: the lid (staged x in [-20, 20]) moves to [40, 60],
    // clear of the base's footprint (x in [-30, 30]) — an overhang to
    // screen-right at the iso yaw, still inside the framing headroom
    let poses = vec![
        Some(glam::Mat4::IDENTITY.to_cols_array_2d()),
        Some(glam::Mat4::from_translation(glam::Vec3::new(60.0, 0.0, 0.0)).to_cols_array_2d()),
    ];
    (scene, poses)
}

/// Project a scene-space point through `vp` to pixel coordinates, row 0 at
/// the top — NDC y-up flipped to texture rows top-down, the same mapping
/// the GPU's viewport transform and the readback share (so agreement
/// between this and the readback is the orientation check itself).
/// `None` behind the near plane.
fn project_px(vp: [[f32; 4]; 4], p: [f32; 3], w: f32, h: f32) -> Option<(f32, f32)> {
    let clip = glam::Mat4::from_cols_array_2d(&vp) * glam::Vec4::new(p[0], p[1], p[2], 1.0);
    if clip.w <= f32::EPSILON {
        return None;
    }
    let (nx, ny) = (clip.x / clip.w, clip.y / clip.w);
    Some(((nx * 0.5 + 0.5) * w, (0.5 - ny * 0.5) * h))
}

/// Does triangle `t` overlap the axis-aligned rect [x0, x1] x [y0, y1]?
/// SAT over the rect's two axes and the triangle's three edge normals —
/// exact area overlap, so the grid marks a cell even when only a corner
/// of the triangle reaches into it.
fn tri_overlaps_rect(t: [(f32, f32); 3], x0: f32, y0: f32, x1: f32, y1: f32) -> bool {
    let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    let (hw, hh) = ((x1 - x0) / 2.0, (y1 - y0) / 2.0);
    for i in 0..3 {
        let (a, b) = (t[i], t[(i + 1) % 3]);
        let (nx, ny) = (-(b.1 - a.1), b.0 - a.0);
        let len = (nx * nx + ny * ny).sqrt();
        if len == 0.0 {
            continue; // degenerate edge projects to a point
        }
        let (nx, ny) = (nx / len, ny / len);
        let rect_r = hw * nx.abs() + hh * ny.abs();
        let rect_c = cx * nx + cy * ny;
        let (mut mn, mut mx) = (f32::MAX, f32::MIN);
        for p in t {
            let d = p.0 * nx + p.1 * ny;
            mn = mn.min(d);
            mx = mx.max(d);
        }
        if mx < rect_c - rect_r || mn > rect_c + rect_r {
            return false;
        }
    }
    !(t.iter().all(|p| p.0 < x0)
        || t.iter().all(|p| p.0 > x1)
        || t.iter().all(|p| p.1 < y0)
        || t.iter().all(|p| p.1 > y1))
}

/// Coarse occupancy grid of `scene` under `vp`: cell (x, y) is set when any
/// staged triangle — carried through its part's pose, exactly as the mesh
/// shader's group-1 multiply does — overlaps the cell's pixel rect. `None`
/// poses skip their part, as the draw path does. Returns the grid width
/// and the row-major cells. Pure CPU geometry: the same triangles the GPU
/// rasterizes, projected by the same view_proj, so agreement between this
/// grid and the readback cannot be a re-implementation accident.
fn occupancy_grid(
    scene: &PartScene,
    poses: &[PartPose],
    vp: [[f32; 4]; 4],
    w: u32,
    h: u32,
    cell: u32,
) -> (usize, Vec<bool>) {
    let (gw, gh) = ((w / cell) as usize, (h / cell) as usize);
    let mut grid = vec![false; gw * gh];
    for (part, pose) in scene.parts.iter().zip(poses) {
        let model = match pose {
            Some(m) => glam::Mat4::from_cols_array_2d(m),
            None => continue,
        };
        for tri in part.vertices.chunks_exact(3) {
            let projected: Option<Vec<(f32, f32)>> = tri
                .iter()
                .map(|v| {
                    let world = model * glam::Vec4::new(v.pos[0], v.pos[1], v.pos[2], 1.0);
                    project_px(vp, [world.x, world.y, world.z], w as f32, h as f32)
                })
                .collect();
            // a triangle crossing the near plane has no sane 2D projection;
            // the fixture camera keeps everything in front
            let Some(pts) = projected else { continue };
            let t = [pts[0], pts[1], pts[2]];
            let xs = [t[0].0, t[1].0, t[2].0];
            let ys = [t[0].1, t[1].1, t[2].1];
            let c0x = (xs.iter().cloned().fold(f32::MAX, f32::min) / cell as f32).floor() as i32;
            let c1x = (xs.iter().cloned().fold(f32::MIN, f32::max) / cell as f32).floor() as i32;
            let c0y = (ys.iter().cloned().fold(f32::MAX, f32::min) / cell as f32).floor() as i32;
            let c1y = (ys.iter().cloned().fold(f32::MIN, f32::max) / cell as f32).floor() as i32;
            for cy in c0y.max(0)..=c1y.min(gh as i32 - 1) {
                for cx in c0x.max(0)..=c1x.min(gw as i32 - 1) {
                    let (x0, y0) = (cx as f32 * cell as f32, cy as f32 * cell as f32);
                    if tri_overlaps_rect(t, x0, y0, x0 + cell as f32, y0 + cell as f32) {
                        grid[cy as usize * gw + cx as usize] = true;
                    }
                }
            }
        }
    }
    (gw, grid)
}

/// The occupancy floor the orientation assertions share: the grid must
/// describe a real render, not a sliver.
fn occupied_cells(grid: &[bool]) -> usize {
    grid.iter().filter(|c| **c).count()
}

/// The orientation check: the readback's occupied-cell
/// pattern must match a CPU rasterization of the SAME triangles through
/// the SAME view_proj — a flipped projection, viewport, or readback row
/// order lands the L where the CPU grid says nothing is. Agreement is
/// measured over OCCUPIED cells (raw cell agreement is dominated by empty
/// cells and passes vacuously), with a minimum-occupancy floor and an
/// extra-ink bound so a render that invents coverage cannot sneak through
/// the occupied-side denominator. Checked at 1x and through the 4x
/// resolve+blit path — a UV flip in the blit would mirror only the
/// composited frame, so the 1x leg alone cannot catch it.
#[test]
fn orientation_pattern_matches_projection() {
    let (device, queue) = gpu::device_queue();
    let (scene, poses) = l_shaped();
    let camera = default_camera(&scene, 800.0 / 600.0);
    let mut pipeline = MeshPipeline::new(device, queue, wgpu::TextureFormat::Rgba8UnormSrgb);
    let bg = background_reference(device, queue, &mut pipeline, &camera, 800, 600);
    let px = render_frame_poses(device, queue, &mut pipeline, &scene, &poses, 800, 600);
    assert!(
        ink_pixels(&px, bg) > 5_000,
        "the L must cover a healthy area: {}",
        ink_pixels(&px, bg)
    );
    const CELL: u32 = 25;
    let (gw, cpu) = occupancy_grid(&scene, &poses, camera.view_proj, 800, 600, CELL);
    let gh = cpu.len() / gw;
    let n = occupied_cells(&cpu);
    assert!(
        n >= gw * gh / 8,
        "minimum-occupancy floor: the CPU grid must describe a real render ({n} cells)"
    );
    let assert_grid_agrees = |px: &[u8], label: &str| {
        let mut gpu = vec![false; cpu.len()];
        for (i, c) in px.chunks(4).enumerate() {
            if is_ink(c, bg) {
                let (x, y) = (i % 800, i / 800);
                gpu[y / CELL as usize * gw + x / CELL as usize] = true;
            }
        }
        let agree = cpu.iter().zip(&gpu).filter(|(c, g)| **c && **g).count();
        assert!(
            agree as f64 >= 0.85 * n as f64,
            "{label}: only {agree}/{n} CPU-occupied cells are ink in the readback — an orientation flip somewhere in the render path"
        );
        let gpu_n = occupied_cells(&gpu);
        assert!(
            gpu_n as f64 <= 1.25 * n as f64,
            "{label}: readback invents coverage: {gpu_n} GPU cells vs {n} CPU cells"
        );
    };
    assert_grid_agrees(&px, "1x");
    // and through the resolve+blit path, where a UV flip in the blit would
    // mirror the composited frame — the orientation check's actual subject
    let mut p4 = MeshPipeline::with_msaa(device, queue, wgpu::TextureFormat::Rgba8UnormSrgb, 4);
    let px4 = render_frame_with_poses(
        device,
        queue,
        &mut p4,
        &scene,
        &camera,
        800,
        600,
        None,
        None,
        None,
        &Options {
            msaa: 4,
            ..Options::default()
        },
        &poses,
        &default_appearances(&scene),
    );
    assert!(
        ink_pixels(&px4, bg) > 5_000,
        "the L must cover a healthy area at 4x: {}",
        ink_pixels(&px4, bg)
    );
    assert_grid_agrees(&px4, "4x blit");
}
