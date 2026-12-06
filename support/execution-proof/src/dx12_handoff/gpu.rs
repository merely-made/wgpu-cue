// SPDX-License-Identifier: MPL-2.0
use super::*;

/// Hardware-only device. The child must select the parent's exact adapter LUID.
pub fn gpu() -> io::Result<(wgpu::Adapter, GpuHost, grafting::HostWgpuContext)> {
    gpu_for(None)
}
pub fn gpu_with_instance() -> io::Result<(
    wgpu::Instance,
    wgpu::Adapter,
    GpuHost,
    grafting::HostWgpuContext,
)> {
    gpu_for_instance(None)
}
pub(super) fn gpu_for(
    luid: Option<u64>,
) -> io::Result<(wgpu::Adapter, GpuHost, grafting::HostWgpuContext)> {
    let (_, adapter, host, native) = gpu_for_instance(luid)?;
    Ok((adapter, host, native))
}
fn gpu_for_instance(
    luid: Option<u64>,
) -> io::Result<(
    wgpu::Instance,
    wgpu::Adapter,
    GpuHost,
    grafting::HostWgpuContext,
)> {
    validation::enable()?;
    static INSTANCE: std::sync::OnceLock<wgpu::Instance> = std::sync::OnceLock::new();
    let instance = INSTANCE.get_or_init(|| {
        wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::DX12,
            flags: wgpu::InstanceFlags::VALIDATION,
            memory_budget_thresholds: Default::default(),
            backend_options: Default::default(),
            display: None,
        })
    });
    let selected = std::env::var("CUE_DX12_ADAPTER_NAME").ok();
    for adapter in pollster::block_on(instance.enumerate_adapters(wgpu::Backends::DX12)) {
        if selected
            .as_ref()
            .is_some_and(|name| !adapter.get_info().name.contains(name))
        {
            continue;
        }
        if !matches!(
            adapter.get_info().device_type,
            wgpu::DeviceType::IntegratedGpu | wgpu::DeviceType::DiscreteGpu
        ) {
            continue;
        }
        let (device, queue) =
            pollster::block_on(adapter.request_device(&Default::default())).map_err(bad)?;
        let native = grafting::HostWgpuContext::new(device.clone(), queue.clone());
        let actual = grafting::dx12_surface::adapter_luid(&native).map_err(bad)?;
        if luid.is_some_and(|wanted| wanted != actual) {
            continue;
        }
        validation::check(&native)?;
        eprintln!(
            "DX12 pid={} LUID={actual:016x} adapter={:?}; debug layer required",
            std::process::id(),
            adapter.get_info()
        );
        return Ok((
            instance.clone(),
            adapter,
            GpuHost::new(device, queue).map_err(bad)?,
            native,
        ));
    }
    Err(bad("matching hardware DX12 adapter required"))
}
