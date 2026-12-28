//! Suite-global headless GPU context.
//!
//! `cargo test` runs tests in parallel by default, and GPU tests that each
//! construct their own wgpu `Instance` deadlock inside instance creation on
//! some driver stacks (NVIDIA's proprietary Vulkan ICD among them). Every
//! GPU test — the in-crate suite and the integration binaries alike —
//! obtains its device and queue from the one process-wide context here, so
//! instance creation happens exactly once per test binary however many
//! threads run. The in-crate suite and each integration binary are separate
//! processes and hold separate contexts; within one binary there is exactly
//! one.

use std::sync::{
    OnceLock,
    atomic::{AtomicUsize, Ordering},
};

/// Instance, adapter, device and queue created together, surfaceless.
pub struct GpuContext {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

/// The one context per process (see the module docs).
static CONTEXT: OnceLock<GpuContext> = OnceLock::new();

/// Constructions of the suite context this process has begun.
static CREATIONS: AtomicUsize = AtomicUsize::new(0);

async fn create() -> GpuContext {
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor::default());
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: None,
            ..Default::default()
        })
        .await
        .expect(
            "surfaceless wgpu adapter (Metal on macOS, Vulkan on Linux; \
             if none: check WGPU_BACKEND / Vulkan ICDs in this session)",
        );
    let info = adapter.get_info();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64());
    eprintln!(
        "[{now:.3}] headless gpu adapter: name={:?} backend={:?} device_type={:?}",
        info.name, info.backend, info.device_type
    );
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
        .unwrap_or_else(|e| panic!("surfaceless wgpu device: {e}"));
    GpuContext {
        instance,
        adapter,
        device,
        queue,
    }
}

/// The shared headless context, created on first use. Creation failure
/// panics with the underlying error — loud, never a hang.
pub fn context() -> &'static GpuContext {
    CONTEXT.get_or_init(|| {
        CREATIONS.fetch_add(1, Ordering::SeqCst);
        pollster::block_on(create())
    })
}

/// The shared context's device and queue: the pair every GPU test drives
/// the pipeline with.
pub fn device_queue() -> (&'static wgpu::Device, &'static wgpu::Queue) {
    let ctx = context();
    (&ctx.device, &ctx.queue)
}

#[cfg(test)]
mod tests {}
